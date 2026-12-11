mod app;
mod config;
mod cover_art;
mod input;
mod keys;
mod log_buffer;
#[cfg(test)]
mod test_support;
mod ui;

use std::io::Write as _;
use std::time::{Duration, Instant};

use app::App;
use blackbird_client_shared::cover_art_cache;
use blackbird_core as bc;
use config::Config;
use log_buffer::{LogBuffer, LogBufferLayer};

use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event},
    execute,
    terminal::{
        EnterAlternateScreen, LeaveAlternateScreen, SetTitle, disable_raw_mode, enable_raw_mode,
    },
};
use ratatui::{Terminal, backend::CrosstermBackend};
use ratatui_image::picker::{Capability, Picker, ProtocolType};
use tracing_subscriber::{layer::SubscriberExt as _, util::SubscriberInitExt as _};

fn main() -> anyhow::Result<()> {
    // Create log buffer for TUI display instead of stdout.
    let log_buffer = LogBuffer::new();

    // Also log to a file for debugging (especially shutdown issues).
    let log_dir = blackbird_shared::paths::data_dir();
    std::fs::create_dir_all(&log_dir)?;
    let log_file = std::fs::File::create(log_dir.join("blackbird.log"))?;
    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::sync::Mutex::new(log_file))
        .with_ansi(false);

    tracing_subscriber::registry()
        .with(LogBufferLayer::new(log_buffer.clone()))
        .with(file_layer)
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("blackbird=info")),
        )
        .init();

    let config_path = blackbird_shared::config::path();
    let config: Config = blackbird_shared::config::load_from(&config_path)
        .map_err(|e| anyhow::anyhow!("failed to {e}"))?;

    let (logic, receivers) = bc::Logic::new(bc::LogicArgs {
        server: config.shared.server.clone(),
        audio: config.audio_settings(),
        sort_order: config.shared.last_playback.sort_order,
        playback_mode: config.shared.last_playback.playback_mode,
        last_playback: config.shared.last_playback.as_track_and_position(),
        library_cache_dir: Some(blackbird_shared::paths::library_cache_dir()),
    });

    // Initialize media controls (MPRIS on Linux, SMTC on Windows) for global playback keys.
    #[cfg(feature = "media-controls")]
    let mut media_controls = blackbird_client_shared::controls::Controls::new(
        logic.subscribe_to_playback_events(),
        logic.request_handle(),
    )
    .map_err(|e| tracing::warn!("Failed to initialize media controls: {e}"))
    .ok();

    // Without a disk cache, cover art is still shown; it is just fetched
    // again in each session.
    let cover_art_cache_dir =
        cover_art_cache::create_disk_cache_dir(blackbird_shared::paths::album_art_cache_dir())
            .map_err(|e| tracing::error!("failed to {e}; cover art isn't cached on disk"))
            .ok();
    let mut app = App::new(
        config,
        config_path,
        logic,
        receivers,
        cover_art_cache_dir,
        log_buffer,
    );

    // Setup terminal
    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // Query the terminal for graphics protocol support (Kitty/iTerm2/Sixel).
    // This must happen after entering the alternate screen but before reading
    // terminal events. `from_query_stdio()` writes escape sequences to stdout
    // and reads the terminal response from stdin with an internal timeout.
    //
    // When `AlbumArtProtocol::Halfblock` is configured, skip the query entirely
    // and leave the picker unset — all three art sites use the existing
    // hand-rolled half-block rendering.
    let picker = match app.config.layout().album_art_protocol {
        config::AlbumArtProtocol::Halfblock => {
            tracing::info!("album_art_protocol = halfblock, skipping graphics protocol query");
            None
        }
        config::AlbumArtProtocol::Auto => {
            // Only enable protocol rendering when a real graphics protocol is
            // detected. If detection falls back to halfblocks, leave the picker
            // unset so callers use the existing hand-rolled half-block rendering.
            match Picker::from_query_stdio() {
                Ok(p) if p.protocol_type() != ProtocolType::Halfblocks => {
                    tracing::info!(
                        "detected terminal graphics protocol: {:?}",
                        p.protocol_type()
                    );
                    Some(p)
                }
                Ok(_) => {
                    tracing::info!(
                        "terminal supports only halfblocks, using existing half-block rendering"
                    );
                    None
                }
                Err(e) => {
                    tracing::info!(
                        "no terminal graphics protocol detected ({e}), using half-blocks"
                    );
                    None
                }
            }
        }
        config::AlbumArtProtocol::Image => {
            // Always use ratatui-image. If no real protocol is detected, fall
            // back to the halfblocks backend (higher fidelity than the quantized
            // 4×4 / 16-row grids).
            match Picker::from_query_stdio() {
                Ok(p) => {
                    tracing::info!(
                        "detected terminal graphics protocol: {:?}",
                        p.protocol_type()
                    );
                    Some(p)
                }
                Err(e) => {
                    tracing::info!(
                        "no terminal graphics protocol detected ({e}), using halfblocks backend"
                    );
                    Some(Picker::halfblocks())
                }
            }
        }
    };
    app.cover_art_cache
        .set_picker(picker.map(correct_picker_font_size));

    // Set the initial terminal title on startup.
    execute!(terminal.backend_mut(), SetTitle(app.terminal_title()))?;

    let result = run_app(
        &mut terminal,
        &mut app,
        #[cfg(feature = "media-controls")]
        &mut media_controls,
    );

    // Restore terminal
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    // Save state on exit.
    app.save_state();

    // Drop app first to shut down playback before media controls cleanup.
    drop(app);

    // Controls cleanup can block when the GLib main context is not being iterated.
    // Let process exit handle it instead.
    #[cfg(feature = "media-controls")]
    std::mem::forget(media_controls);

    result
}

/// Corrects the picker's font size using the terminal's reported window size
/// when the capability query did not return a cell size.
/// `Picker::from_query_stdio()` silently falls back to a guessed 10×20 font in
/// that case; images are pre-resized to `cells × font size` pixels before
/// transmission, so a wrong guess makes Kitty and iTerm2 render album art over
/// the wrong number of cells (typically far too few on HiDPI displays).
fn correct_picker_font_size(picker: Picker) -> Picker {
    let cell_size_queried = picker
        .capabilities()
        .iter()
        .any(|c| matches!(c, Capability::CellSize(Some(_))));
    if cell_size_queried {
        return picker;
    }
    let Some((cell_width, cell_height)) = ui::layout::cell_pixel_size() else {
        tracing::warn!(
            "the terminal did not report a cell size; album art may render at the wrong scale \
             with the guessed font size {:?}",
            picker.font_size()
        );
        return picker;
    };
    tracing::info!(
        "the cell size query was not answered; correcting the picker font size from {:?} to \
         {cell_width}×{cell_height} using the reported window size",
        picker.font_size()
    );
    // `from_fontsize` is deprecated in favour of `from_query_stdio`, but the
    // query is exactly what failed to produce a cell size here, and it is the
    // only constructor that both accepts an explicit font size and performs
    // tmux detection.
    #[allow(deprecated)]
    let mut corrected = Picker::from_fontsize((cell_width, cell_height).into());
    corrected.set_protocol_type(picker.protocol_type());
    corrected
}

fn run_app(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
    #[cfg(feature = "media-controls")] media_controls: &mut Option<
        blackbird_client_shared::controls::Controls,
    >,
) -> anyhow::Result<()> {
    let mut last_tick = Instant::now();
    let mut last_full_redraw = Instant::now();

    /// Interval between full terminal redraws to repair damage from
    /// rogue library output (e.g. glib warnings written to stderr).
    const FULL_REDRAW_INTERVAL: Duration = Duration::from_secs(5);

    loop {
        if app.needs_redraw {
            // Periodically invalidate the diff buffer so the next draw
            // rewrites every cell, repairing any terminal corruption
            // caused by external library output (e.g. glib warnings).
            // Unlike `terminal.clear()`, this doesn't send a clear
            // escape sequence, so there's no visible flicker.
            //
            // When using the terminal's native background, swap every frame
            // to force full redraws. Without this, ratatui's diff skips cells
            // that haven't changed from the default state, causing artifacts
            // during rapid scrolling.
            if app.config.layout().use_terminal_background
                || last_full_redraw.elapsed() >= FULL_REDRAW_INTERVAL
            {
                terminal.swap_buffers();
                last_full_redraw = Instant::now();
            }
            app.cover_art_cache.begin_frame();
            app.begin_render();
            terminal.draw(|frame| ui::draw(frame, app))?;

            // Update the terminal window title with the currently playing track.
            // Placed after draw() and before the next event poll keeps the OSC
            // escape sequence out of the input stream.
            execute!(terminal.backend_mut(), SetTitle(app.terminal_title()))?;
        }
        // Run at the shortest interval anything currently animating asked for,
        // falling back to the configured tick rate when nothing is animating.
        let frame_interval = app.frame_interval();
        let timeout = frame_interval.saturating_sub(last_tick.elapsed());
        let mut input_arrived = false;
        if event::poll(timeout)? {
            input_arrived = true;
            // Drain the queued events in one go, coalescing runs of wheel
            // events so a fast spin scrolls once rather than per notch.
            let mut wheel = input::Wheel::default();
            let mut next = Some(event::read()?);
            while let Some(evt) = next {
                match evt {
                    Event::Mouse(mouse) => wheel.handle(app, &mouse),
                    Event::Key(key) if key.kind == event::KeyEventKind::Press => {
                        wheel.flush(app);
                        input::handle_key(app, &key);
                    }
                    _ => wheel.flush(app),
                }
                app.needs_redraw = true;
                next = if event::poll(Duration::ZERO)? {
                    Some(event::read()?)
                } else {
                    None
                };
            }
            wheel.flush(app);
        }

        // Tick on input as well as on the interval. Input can start an
        // animation — a scroll fling begins on mouse release — and a tick is
        // where an animation states the frame interval it wants, so a slow
        // configured tick rate would otherwise delay the animation's first
        // frame by up to that interval. A burst of events is drained into a
        // single tick above, so this costs at most one tick per iteration.
        if input_arrived || last_tick.elapsed() >= frame_interval {
            app.tick();
            // Delete the terminal images for cover art evicted during the
            // tick, so a graphics-protocol terminal's image store stays
            // bounded to what is on screen. Written after the tick (and thus
            // after the most recent draw stopped placing that art), and
            // harmless if the terminal already dropped the image.
            if let Some(deletes) = app.cover_art_cache.take_pending_deletes() {
                let backend = terminal.backend_mut();
                if let Err(e) = backend
                    .write_all(deletes.as_bytes())
                    .and_then(|()| backend.flush())
                {
                    tracing::warn!("failed to delete evicted cover art images: {e}");
                }
            }
            #[cfg(feature = "media-controls")]
            if let Some(mc) = media_controls.as_mut() {
                mc.update(&app.logic);
            }
            last_tick = Instant::now();
        }

        if app.should_quit {
            return Ok(());
        }
    }
}

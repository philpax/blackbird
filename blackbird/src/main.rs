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
#[cfg(unix)]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use app::App;
use blackbird_client_shared::cover_art_cache;
use blackbird_core as bc;
use config::{AlbumArtProtocol, Config};
use log_buffer::{LogBuffer, LogBufferLayer};

use crossterm::{
    cursor::Show,
    event::{self, DisableMouseCapture, EnableMouseCapture, Event},
    execute,
    terminal::{
        EnterAlternateScreen, LeaveAlternateScreen, SetTitle, disable_raw_mode, enable_raw_mode,
    },
};
use ratatui::{Terminal, backend::CrosstermBackend};
use ratatui_image::picker::{Capability, Picker, ProtocolType};
#[cfg(unix)]
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    flag,
};
use tracing_subscriber::{layer::SubscriberExt as _, util::SubscriberInitExt as _};

fn main() -> anyhow::Result<()> {
    // Logs go to a buffer the log panel shows, rather than to stdout.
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
        audio: config.shared.audio_settings(config.general.volume),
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
    .map_err(|e| tracing::warn!("failed to initialize media controls: {e}"))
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

    let _terminal_guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
    let quit_signal = QuitSignal::register();

    // The query writes escape sequences to stdout and reads the terminal's
    // response from stdin, so it must happen on the alternate screen and
    // before terminal events are read.
    let picker = detect_picker(app.config.layout().album_art_protocol);
    app.cover_art_cache
        .set_picker(picker.map(correct_picker_font_size));

    let result = run_app(
        &mut terminal,
        &mut app,
        &quit_signal,
        #[cfg(feature = "media-controls")]
        &mut media_controls,
    );

    app.save();

    // Drop app first to shut down playback before media controls cleanup.
    drop(app);

    // Controls cleanup can block when the GLib main context is not being iterated.
    // Let process exit handle it instead.
    #[cfg(feature = "media-controls")]
    std::mem::forget(media_controls);

    result
}

/// The terminal in raw mode on the alternate screen with mouse capture,
/// restored when the guard is dropped: on a normal exit, an early return
/// with an error, or a panic unwinding out of `main`. A panic on the main
/// thread also restores the terminal before the panic message is printed,
/// so the message is readable.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> std::io::Result<Self> {
        enable_raw_mode()?;
        // Created before anything else can fail, so a failure below still
        // leaves raw mode.
        let guard = Self;
        let main_thread = std::thread::current().id();
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // A panic on another thread doesn't end the session, so the
            // terminal stays as the UI needs it.
            if std::thread::current().id() == main_thread {
                restore_terminal();
            }
            previous_hook(info);
        }));
        execute!(std::io::stdout(), EnterAlternateScreen, EnableMouseCapture)?;
        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

/// Leaves raw mode, the alternate screen, and mouse capture, and shows the
/// cursor. Each step is attempted whether or not the ones before it failed,
/// and restoring twice is harmless.
fn restore_terminal() {
    if let Err(e) = disable_raw_mode() {
        tracing::error!("failed to leave raw mode: {e}");
    }
    if let Err(e) = execute!(
        std::io::stdout(),
        LeaveAlternateScreen,
        DisableMouseCapture,
        Show
    ) {
        tracing::error!("failed to restore the terminal: {e}");
    }
}

/// Whether the process was asked to quit by a signal (`SIGINT`, `SIGTERM`,
/// or `SIGHUP`), which the event loop answers by quitting as the quit key
/// does: the state is saved and the terminal restored. In raw mode Ctrl-C
/// is a key press rather than a signal, so this covers signals sent from
/// elsewhere, such as `kill` or a closed terminal.
struct QuitSignal {
    #[cfg(unix)]
    requested: Arc<AtomicBool>,
}

impl QuitSignal {
    #[cfg(unix)]
    fn register() -> Self {
        let requested = Arc::new(AtomicBool::new(false));
        for signal in [SIGINT, SIGTERM, SIGHUP] {
            // A second signal, sent while the first is still being handled
            // (as when quitting hangs), ends the process at once. It is
            // registered first, so it sees the flag the first signal set.
            let registered = flag::register_conditional_shutdown(signal, 1, Arc::clone(&requested))
                .and_then(|_| flag::register(signal, Arc::clone(&requested)));
            if let Err(e) = registered {
                tracing::warn!("failed to handle signal {signal}: {e}");
            }
        }
        Self { requested }
    }

    /// Windows has no signals to quit on; a closed console ends the process.
    #[cfg(not(unix))]
    fn register() -> Self {
        Self {}
    }

    #[cfg(unix)]
    fn requested(&self) -> bool {
        self.requested.load(Ordering::Relaxed)
    }

    #[cfg(not(unix))]
    fn requested(&self) -> bool {
        false
    }
}

/// Queries the terminal for a graphics protocol (Kitty, iTerm2, or Sixel)
/// as `protocol` asks, returning the picker that draws cover art through
/// it. Without a picker, art is drawn as blackbird's half blocks of each
/// image's colour grid.
fn detect_picker(protocol: AlbumArtProtocol) -> Option<Picker> {
    if protocol == AlbumArtProtocol::Halfblock {
        tracing::info!("album_art_protocol = halfblock, skipping the graphics protocol query");
        return None;
    }
    let queried = Picker::from_query_stdio();
    match &queried {
        Ok(picker) => tracing::info!(
            "detected terminal graphics protocol: {:?}",
            picker.protocol_type()
        ),
        Err(e) => tracing::info!("no terminal graphics protocol detected ({e})"),
    }
    match protocol {
        // Only a real graphics protocol replaces blackbird's half blocks.
        AlbumArtProtocol::Auto => queried
            .ok()
            .filter(|p| p.protocol_type() != ProtocolType::Halfblocks),
        // ratatui-image always draws the art, in its own half blocks (from
        // the full image rather than a colour grid) without a protocol.
        AlbumArtProtocol::Image => Some(queried.unwrap_or_else(|_| Picker::halfblocks())),
        AlbumArtProtocol::Halfblock => None,
    }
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
    let Some((cell_width, cell_height)) = ui::layout::CellMetrics::measure().cell_pixel_size else {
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
    quit_signal: &QuitSignal,
    #[cfg(feature = "media-controls")] media_controls: &mut Option<
        blackbird_client_shared::controls::Controls,
    >,
) -> anyhow::Result<()> {
    let mut last_tick = Instant::now();
    let mut last_full_redraw = Instant::now();
    // The title the terminal shows, which is only rewritten when it changes.
    let mut title = None;

    /// Interval between full terminal redraws to repair damage from
    /// rogue library output (e.g. glib warnings written to stderr).
    const FULL_REDRAW_INTERVAL: Duration = Duration::from_secs(5);

    loop {
        if app.needs_redraw {
            // Periodically invalidate the diff buffer so the next draw
            // rewrites every cell, repairing any terminal corruption
            // caused by external library output (e.g. glib warnings).
            // Unlike `terminal.clear()`, this doesn't send a clear
            // escape sequence, so there's no visible flicker. Some
            // configurations need every frame redrawn in full (see
            // `ui::needs_full_redraw`).
            if ui::needs_full_redraw(&app.config)
                || last_full_redraw.elapsed() >= FULL_REDRAW_INTERVAL
            {
                terminal.swap_buffers();
                last_full_redraw = Instant::now();
            }
            app.cover_art_cache.begin_frame();
            app.begin_render();
            terminal.draw(|frame| ui::draw(frame, app))?;

            // Written after the draw and before the next event poll, which
            // keeps the OSC escape sequence out of the input stream.
            let new_title = app.terminal_title();
            if title.as_ref() != Some(&new_title) {
                execute!(terminal.backend_mut(), SetTitle(&new_title))?;
                title = Some(new_title);
            }
        }
        // Run at the shortest interval anything currently animating asked for,
        // falling back to the configured tick rate when nothing is animating.
        let frame_interval = app.frame_interval();
        let timeout = frame_interval.saturating_sub(last_tick.elapsed());
        let mut input_arrived = false;
        if poll(timeout)? {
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
                next = if poll(Duration::ZERO)? {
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

        if app.should_quit || quit_signal.requested() {
            return Ok(());
        }
    }
}

/// Waits up to `timeout` for an input event, returning whether one is
/// ready. A wait cut short by a signal is a wait with no event, so the loop
/// goes on to notice the signal.
fn poll(timeout: Duration) -> std::io::Result<bool> {
    match event::poll(timeout) {
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Ok(false),
        result => result,
    }
}

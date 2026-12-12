//! The TUI's drawing: each frame of the screen, drawn from the app's state
//! into the rects of the frame layout.

pub mod album_art_overlay;
pub(crate) mod art;
pub(crate) mod flat_library;
pub(crate) mod frame_layout;
pub(crate) mod help_bar;
pub(crate) mod layout;
pub(crate) mod library;
pub(crate) mod list_view;
pub(crate) mod loading;
pub(crate) mod logs;
pub(crate) mod lyrics;
pub(crate) mod now_playing;
pub(crate) mod palette;
pub(crate) mod queue;
pub(crate) mod scroll;
pub(crate) mod scrub_bar;
pub(crate) mod search;
pub(crate) mod settings;
pub(crate) mod sidebar;
pub(crate) mod similar_songs;
pub(crate) mod text_input;
pub(crate) mod track_line;
pub(crate) mod view;
pub(crate) mod widgets;

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::{app::App, config::Config, keys};

use frame_layout::{FrameLayout, MainContent};
use layout::CellMetrics;
use palette::Palette;
use view::{FocusedPanel, ViewId};
use widgets::framed_block;

/// Whether every frame must be drawn in full rather than as a diff from the
/// last. With the terminal's own background (`Color::Reset`), cells the
/// draw leaves blank are indistinguishable from the previous frame's blank
/// cells, so rapid scrolling leaves artifacts unless every cell is rewritten.
pub(crate) fn needs_full_redraw(config: &Config) -> bool {
    config.layout().use_terminal_background
}

/// Draws the UI. Called through [`App::draw`], which prepares the app for
/// the frame first.
pub(crate) fn draw(frame: &mut Frame, app: &mut App) {
    let size = frame.area();
    app.palette = Palette::new(&app.config);
    app.layout = FrameLayout::compute(app, size, CellMetrics::measure());

    // A frame drawn in full (see `needs_full_redraw`) gets a non-default
    // foreground on the background fill: every cell is a space, so it is
    // invisible, but it makes every cell differ from the default buffer
    // state, so ratatui's diff writes them all.
    let bg_color = app.palette.colors.general.background;
    let fill_style = if needs_full_redraw(&app.config) {
        Style::default().bg(bg_color).fg(Color::DarkGray)
    } else {
        Style::default().bg(bg_color)
    };
    frame.render_widget(Block::default().style(fill_style), size);

    let main = app.layout.main;
    // The now-playing header and scrub bar are hidden while the loading
    // animation is active, so only the centered flock animation is visible.
    if let Some(scrub) = app.layout.scrub.clone() {
        let now_playing = app.layout.now_playing;
        now_playing::draw(frame, app, main.now_playing, now_playing.as_ref());
        scrub_bar::draw(frame, app, &scrub);
    }

    let panel = app.layout.panel;
    if let Some(view) = app.layout.main_view {
        draw_view(
            frame,
            app,
            view.id,
            view.framed.then_some(panel),
            view.inner,
            true,
        );
    }
    match app.layout.content {
        MainContent::Loading => draw_loading(frame, app, panel),
        MainContent::EmptySidebar => sidebar::draw_empty(frame, &app.palette, panel),
        MainContent::Sidebar => sidebar::draw_components(frame, app, true),
        MainContent::View => {}
    }

    if let Some(settings) = app.layout.settings {
        settings::draw(
            frame,
            &mut app.settings,
            &app.config,
            &app.palette,
            settings.rect,
        );
    }
    if let Some(column) = app.layout.sidebar {
        if column.empty {
            sidebar::draw_empty(frame, &app.palette, column.area);
        } else {
            let focused = app.focus() == FocusedPanel::Sidebar;
            sidebar::draw_components(frame, app, focused);
        }
    }
    if let Some(inline_area) = app.layout.inline_lyrics {
        draw_inline_lyrics(frame, app, inline_area);
    }

    frame.render_widget(
        Paragraph::new(app.layout.help_bar.line.clone()).style(Style::default().bg(bg_color)),
        main.help_bar,
    );

    if let Some(dropdown) = app.layout.dropdown {
        now_playing::draw_playback_mode_dropdown(frame, app, dropdown);
    }
    if let Some(rect) = app.layout.overlay {
        album_art_overlay::draw(frame, app, rect);
    }
    if let Some(rect) = app.layout.quit_dialog {
        let text_style = Style::default().fg(app.palette.colors.general.text);
        frame.render_widget(Block::default().style(Style::default().bg(bg_color)), rect);
        frame.render_widget(
            Paragraph::new(format!(" {}", keys::quit_prompt()))
                .block(Block::bordered().style(text_style))
                .style(text_style),
            rect,
        );
    }
}

/// Draws view `id` into `inner`, inside a frame drawn over `framed` with
/// the view's title and border colour if it is given. `focused` shows the
/// view's selection.
pub(crate) fn draw_view(
    frame: &mut Frame,
    app: &mut App,
    id: ViewId,
    framed: Option<Rect>,
    inner: Rect,
    focused: bool,
) {
    app.with_view(id, |view, cx| {
        if let Some(rect) = framed {
            let block = framed_block(&view.title(cx), view.border_color(&cx.palette.colors));
            frame.render_widget(block, rect);
        }
        if !inner.is_empty() {
            view.draw(frame, cx, inner, focused);
        }
    });
}

/// Draws the loading screen at `area`, or the error that stopped the
/// library from loading.
fn draw_loading(frame: &mut Frame, app: &mut App, area: Rect) {
    if let Some(error) = app.logic.library_load_error() {
        loading::draw_connection_error(frame, &app.palette, &error, app.config_path(), area);
        return;
    }
    // The loading screen animates, so it asks to be redrawn for as long as
    // it is on screen; nothing else changes during the initial fetch.
    app.request_render_animation(loading::FRAME_INTERVAL);
    let track_count = app.logic.library().track_count();
    loading::draw(frame, app.elapsed(), &app.palette, track_count, area);
}

/// The quit dialog, centred in a terminal of `size`.
pub(crate) fn quit_dialog_rect(size: Rect) -> Rect {
    // The prompt is padded by a space on each side, inside the border.
    let width = (keys::quit_prompt().width() as u16 + 4).min(size.width);
    let height = 3_u16.min(size.height);
    let x = size.x + (size.width - width) / 2;
    let y = size.y + (size.height - height) / 2;
    Rect::new(x, y, width, height)
}

fn draw_inline_lyrics(frame: &mut Frame, app: &App, area: Rect) {
    let colors = &app.palette.colors;
    let position = app.logic.get_playing_position();
    let playing = app.logic.get_playing_track_id();
    let lyrics_line = app.lyrics.current_inline_line(playing.as_ref(), position);

    let line = if let Some(lyrics_line) = lyrics_line {
        let mut spans = Vec::new();
        if let Some(start) = lyrics_line.start {
            spans.push(Span::styled(
                format!(" {} ", lyrics::lyric_timestamp(start)),
                Style::default().fg(colors.general.accent),
            ));
        } else {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(
            &lyrics_line.text,
            Style::default().fg(colors.sidebar.lyrics_text),
        ));
        Line::from(spans)
    } else {
        Line::from(Span::styled(
            " [no lyrics]",
            Style::default().fg(colors.general.dim),
        ))
    };

    let paragraph = Paragraph::new(line).style(
        Style::default()
            .bg(colors.general.background)
            .fg(colors.general.dim),
    );
    let block = Block::default()
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(Style::default().fg(colors.sidebar.lyrics_border));
    frame.render_widget(Clear, area);
    frame.render_widget(paragraph.block(block), area);
}

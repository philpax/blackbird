//! The now-playing bar: album art, track and album info, and the transport
//! controls with the playback mode. While a requested track takes a while to
//! load, the bar says so.

use std::time::Duration;

use blackbird_client_shared::{cover_art_cache::Resolution, style::HeartState};
use blackbird_core::{PlaybackMode, PlaybackState};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};
use ratatui_image::Image;
use unicode_width::UnicodeWidthStr;

use crate::app::App;

use super::{ToColor, frame_layout::Target, heart_to_tui, string_to_color};

/// The frames of the loading spinner.
const SPINNER_FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
/// How long each frame of the loading spinner shows.
const SPINNER_INTERVAL: Duration = Duration::from_millis(80);

const TRACK_INFO_MIN_WIDTH: u16 = 20;
const TRANSPORT_WIDTH: u16 = 24;

/// A transport control button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransportButton {
    Previous,
    PlayPause,
    Stop,
    Next,
}

/// The transport buttons, left to right.
const TRANSPORT_BUTTONS: [TransportButton; 4] = [
    TransportButton::Previous,
    TransportButton::PlayPause,
    TransportButton::Stop,
    TransportButton::Next,
];

/// The space between transport buttons.
const TRANSPORT_GAP: &str = "  ";

impl TransportButton {
    /// The glyph drawn for the button. The play button shows the action it
    /// performs: pause while playing, play otherwise. All glyphs come from
    /// blocks every monospace font covers (Latin-1, box drawing, geometric
    /// shapes), so no font fallback occurs.
    fn glyph(self, is_playing: bool) -> &'static str {
        match self {
            TransportButton::Previous => "\u{00AB}",
            TransportButton::PlayPause if is_playing => "\u{2551}",
            TransportButton::PlayPause => "\u{25B6}",
            TransportButton::Stop => "\u{25A0}",
            TransportButton::Next => "\u{00BB}",
        }
    }
}

/// The geometry of the now-playing bar while a track is playing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NowPlayingLayout {
    pub album_art: Rect,
    pub track_info: Rect,
    pub transport: Rect,
    /// The cells of the transport buttons, which are right-aligned on the
    /// first row of `transport`.
    pub buttons: [(Rect, TransportButton); 4],
    /// The playback mode label row, which opens the mode dropdown.
    pub mode_label: Rect,
}

impl NowPlayingLayout {
    /// Lays out the bar in `area`. The play button's glyph depends on
    /// `is_playing`, so the button cells do too.
    pub fn new(area: Rect, is_playing: bool) -> Self {
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(super::layout::art_cols() + 2),
                Constraint::Min(TRACK_INFO_MIN_WIDTH),
                Constraint::Length(TRANSPORT_WIDTH),
            ])
            .split(area);
        let transport = chunks[2];

        let widths = TRANSPORT_BUTTONS.map(|b| b.glyph(is_playing).width() as u16);
        let gaps = TRANSPORT_GAP.width() as u16 * (TRANSPORT_BUTTONS.len() as u16 - 1);
        let total = widths.iter().sum::<u16>() + gaps;
        // A right-aligned line starts `total` columns before the right edge,
        // or at the left edge when it doesn't fit.
        let mut x = transport.right().saturating_sub(total).max(transport.x);
        let buttons = std::array::from_fn(|i| {
            if i > 0 {
                x += TRANSPORT_GAP.width() as u16;
            }
            let rect = Rect::new(x, transport.y, widths[i], 1).intersection(transport);
            x += widths[i];
            (rect, TRANSPORT_BUTTONS[i])
        });
        let mode_label = Rect {
            y: transport.y + 1,
            height: 1,
            ..transport
        }
        .intersection(transport);

        Self {
            album_art: chunks[0],
            track_info: chunks[1],
            transport,
            buttons,
            mode_label,
        }
    }
}

/// Draws the now-playing bar. `layout` is `None` when nothing is playing,
/// which shows the idle bar instead.
pub fn draw(frame: &mut Frame, app: &mut App, area: Rect, layout: Option<&NowPlayingLayout>) {
    // Extract style colors upfront to avoid borrow conflicts.
    let text_color = app.config.shared.style.general.text().to_color();
    let album_color = app.config.shared.style.library.album().to_color();
    let track_name_playing_color = app
        .config
        .shared
        .style
        .library
        .track_name_playing()
        .to_color();
    let track_duration_color = app.config.shared.style.library.track_duration().to_color();

    let loading = loading_indicator(app);
    if loading.is_some() {
        app.request_render_animation(SPINNER_INTERVAL);
    }

    let (Some(tdd), Some(np)) = (app.logic.get_track_display_details(), layout) else {
        draw_idle(frame, app, area, loading);
        return;
    };

    // -- Album art as 4 coloured quadrants --
    draw_album_art(frame, app, np.album_art, tdd.cover_art_id.as_ref());

    // -- Track info --
    let album_starred = app
        .logic
        .library()
        .album(&tdd.album_id)
        .is_some_and(|a| a.starred);

    let hovered = app.hovered_target();
    let track_heart_hovered = hovered == Some(Target::TrackHeart);
    let album_heart_hovered = hovered == Some(Target::AlbumHeart);

    let (track_heart, track_heart_style) = heart_to_tui(
        HeartState::from_interaction(tdd.starred, track_heart_hovered),
        track_duration_color,
    );
    let (album_heart, album_heart_style) = heart_to_tui(
        HeartState::from_interaction(album_starred, album_heart_hovered),
        track_duration_color,
    );

    let artist_display = if let Some(ref track_artist) = tdd.track_artist {
        if track_artist.as_str() != tdd.album_artist.as_str() {
            format!("{} ", track_artist)
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    let artist_color = tdd
        .track_artist
        .as_ref()
        .filter(|a| a.as_str() != tdd.album_artist.as_str())
        .map(|a| string_to_color(a))
        .unwrap_or(text_color);

    // Line 1: heart [track artist -] track title
    let mut track_spans = vec![Span::styled(track_heart, track_heart_style), Span::raw(" ")];
    if !artist_display.is_empty() {
        track_spans.push(Span::styled(
            artist_display,
            Style::default().fg(artist_color),
        ));
    }
    track_spans.push(Span::styled(
        tdd.track_title.to_string(),
        Style::default()
            .fg(track_name_playing_color)
            .add_modifier(Modifier::BOLD),
    ));

    if let Some(play_count) = tdd.play_count {
        track_spans.push(Span::styled(
            format!(" {play_count}"),
            Style::default().fg(app.config.shared.style.library.track_number().to_color()),
        ));
    }

    // Line 2: heart album by artist
    let album_spans = vec![
        Span::styled(album_heart, album_heart_style),
        Span::raw(" "),
        Span::styled(tdd.album_name.to_string(), Style::default().fg(album_color)),
        Span::styled(" by ", Style::default().fg(track_duration_color)),
        Span::styled(
            tdd.album_artist.to_string(),
            Style::default().fg(string_to_color(&tdd.album_artist)),
        ),
    ];

    let info_lines = vec![Line::from(track_spans), Line::from(album_spans)];

    let info = Paragraph::new(info_lines);
    frame.render_widget(info, np.track_info);

    draw_transport(frame, app, np, loading);
}

/// The loading indicator, a spinner and "loading" in the dim colour, while a
/// requested track has been loading long enough to say so.
fn loading_indicator(app: &App) -> Option<Span<'static>> {
    if !app.logic.should_show_loading_indicator() {
        return None;
    }
    let frame = (app.elapsed().as_millis() / SPINNER_INTERVAL.as_millis()) as usize;
    let spinner = SPINNER_FRAMES[frame % SPINNER_FRAMES.len()];
    Some(Span::styled(
        format!("{spinner} loading"),
        Style::default().fg(app.config.shared.style.library.track_duration().to_color()),
    ))
}

/// Draws the bar while nothing is loaded: the name, the library's status,
/// and the loading indicator while the first track loads.
fn draw_idle(frame: &mut Frame, app: &App, area: Rect, loading: Option<Span<'static>>) {
    let style = &app.config.shared.style;
    let track_count = app.logic.library().track_count();
    let has_loaded = app.logic.has_loaded_all_tracks();

    let mut title = vec![Span::styled(
        " blackbird",
        Style::default()
            .fg(style.library.track_name_playing().to_color())
            .add_modifier(Modifier::BOLD),
    )];
    if let Some(loading) = loading {
        title.push(Span::raw("  "));
        title.push(loading);
    }
    let mut lines = vec![Line::from(title)];

    // Only show the status line once we have track information.
    if has_loaded {
        lines.push(Line::from(Span::styled(
            format!(" {track_count} tracks loaded"),
            Style::default().fg(style.library.track_duration().to_color()),
        )));
    } else if track_count > 0 {
        lines.push(Line::from(Span::styled(
            format!(" {track_count} tracks loaded, scanning..."),
            Style::default().fg(style.library.track_duration().to_color()),
        )));
    }
    let paragraph = Paragraph::new(lines);
    frame.render_widget(paragraph, area);
}

fn draw_album_art(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    cover_art_id: Option<&blackbird_core::blackbird_state::CoverArtId>,
) {
    let thumbnail = super::layout::ArtColumn::thumbnail();
    // Center vertically.
    let top_y = area.y + (area.height.saturating_sub(thumbnail.rows)) / 2;

    if area.height < 1 || area.width < 6 {
        return;
    }

    let protocol =
        app.cover_art_cache
            .protocol(cover_art_id, Resolution::Library, thumbnail.size());

    if let Some(ref protocol) = protocol {
        // Graphics protocol available — render the actual image.
        let art_rect = thumbnail.rect(area, top_y);
        frame.render_widget(Clear, art_rect);
        frame.render_widget(Image::new(protocol), art_rect);
        return;
    }

    // Fall back to the existing 4×4 half-block rendering.
    let left_x = area.x + thumbnail.left_margin;
    let art = app.cover_art_cache.thumbnail_colors(cover_art_id);
    for term_row in 0..thumbnail.rows.min(area.height) {
        let top = (term_row * 2) as usize;
        let spans = super::art_row_spans(&art, top, top + 1);
        let row_rect = Rect::new(left_x, top_y + term_row, thumbnail.cols, 1);
        frame.render_widget(Paragraph::new(Line::from(spans)), row_rect);
    }
}

/// Draws the transport buttons, with the playback mode below them, and the
/// loading indicator beside it if it shows.
fn draw_transport(
    frame: &mut Frame,
    app: &App,
    np: &NowPlayingLayout,
    loading: Option<Span<'static>>,
) {
    let style = &app.config.shared.style;
    let is_playing = app.logic.get_playback_state() == PlaybackState::Playing;
    let mode = app.logic.get_playback_mode();
    let text = Style::default().fg(style.general.text().to_color());
    let play = Style::default()
        .fg(if is_playing {
            style.library.track_name_playing().to_color()
        } else {
            style.library.track_name_hovered().to_color()
        })
        .add_modifier(Modifier::BOLD);

    let mut spans = Vec::with_capacity(TRANSPORT_BUTTONS.len() * 2);
    for (i, button) in TRANSPORT_BUTTONS.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(TRANSPORT_GAP));
        }
        let style = if *button == TransportButton::PlayPause {
            play
        } else {
            text
        };
        spans.push(Span::styled(button.glyph(is_playing), style));
    }
    let mut mode_spans = Vec::with_capacity(3);
    if let Some(loading) = loading {
        mode_spans.push(loading);
        mode_spans.push(Span::raw(" "));
    }
    mode_spans.push(Span::styled(
        format!("[{mode}]"),
        Style::default().fg(style.library.track_duration().to_color()),
    ));
    let mode_line = Line::from(mode_spans);

    let widget = Paragraph::new(vec![Line::from(spans), mode_line]).alignment(Alignment::Right);
    frame.render_widget(widget, np.transport);
}

/// The marker prefix for the current mode in the dropdown (" > ").
const DROPDOWN_MARKER_CURRENT: &str = " > ";
/// The marker prefix for non-current modes in the dropdown ("   ").
const DROPDOWN_MARKER_OTHER: &str = "   ";

/// Computes the dropdown rect for the playback mode selector, anchored below
/// the now-playing bar and right-aligned to the transport area.
pub fn playback_mode_dropdown_rect(transport: Rect, now_playing: Rect) -> Rect {
    let marker_width = DROPDOWN_MARKER_CURRENT.width() as u16;

    // Width: marker + widest mode label + 1 trailing space + border (2).
    let max_label_width = PlaybackMode::ALL
        .iter()
        .map(|m| m.as_str().width())
        .max()
        .unwrap_or(0) as u16;
    let width = marker_width + max_label_width + 1 + 2;

    // Height: one row per mode + border (2).
    let height = PlaybackMode::ALL.len() as u16 + 2;

    // Anchor: right-aligned to transport area, just below the now-playing row.
    let x = transport.right().saturating_sub(width);
    let y = now_playing.bottom();

    Rect::new(x, y, width, height)
}

/// Draws the playback mode dropdown overlay.
pub fn draw_playback_mode_dropdown(frame: &mut Frame, app: &App, rect: Rect) {
    let style = &app.config.shared.style;
    let hovered_target = app.hovered_target();
    let current_mode = app.logic.get_playback_mode();

    frame.render_widget(Clear, rect);

    let block = Block::bordered().style(
        Style::default()
            .fg(style.general.text().to_color())
            .bg(super::effective_bg(&app.config)),
    );
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    for (i, mode) in PlaybackMode::ALL.iter().enumerate() {
        if i as u16 >= inner.height {
            break;
        }
        let is_current = *mode == current_mode;
        let marker = if is_current {
            DROPDOWN_MARKER_CURRENT
        } else {
            DROPDOWN_MARKER_OTHER
        };
        let label = format!("{marker}{}", mode.as_str());

        // Determine row color: current mode is highlighted, hovered rows
        // turn white (text color), others use the subdued duration color.
        let row_rect = Rect::new(inner.x, inner.y + i as u16, inner.width, 1);
        let hovered = hovered_target == Some(Target::DropdownItem(i));

        let fg = if is_current {
            style.library.track_name_playing().to_color()
        } else if hovered {
            style.general.text().to_color()
        } else {
            style.library.track_duration().to_color()
        };

        frame.render_widget(
            Paragraph::new(label)
                .style(Style::default().fg(fg).bg(super::effective_bg(&app.config))),
            row_rect,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, widgets::Widget};

    use super::*;
    use crate::test_support::test_app;

    /// The text of the now-playing bar's rows after drawing `app`.
    fn bar_text(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        app.begin_render();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        let area = app.layout.main.now_playing;
        let buffer = terminal.backend().buffer();
        (area.y..area.bottom())
            .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
            .map(|(x, y)| buffer[(x, y)].symbol().to_string())
            .collect()
    }

    /// A track that has been loading for a while is reported in the bar,
    /// which keeps animating while it shows.
    #[test]
    fn a_slow_load_shows_the_loading_indicator() {
        let mut app = test_app();
        assert!(!bar_text(&mut app).contains("loading"));

        app.logic
            .set_started_loading_track(Some(Instant::now() - Duration::from_secs(1)));
        assert!(bar_text(&mut app).contains("loading"));
        assert!(app.needs_redraw);

        app.logic.set_started_loading_track(None);
        assert!(!bar_text(&mut app).contains("loading"));
    }

    /// The button rects are where the drawn line puts each glyph.
    #[test]
    fn transport_buttons_match_the_drawn_glyphs() {
        for is_playing in [false, true] {
            let area = Rect::new(0, 0, 80, 2);
            let np = NowPlayingLayout::new(area, is_playing);
            let mut buf = Buffer::empty(area);
            let mut spans = Vec::new();
            for (i, button) in TRANSPORT_BUTTONS.iter().enumerate() {
                if i > 0 {
                    spans.push(Span::raw(TRANSPORT_GAP));
                }
                spans.push(Span::raw(button.glyph(is_playing)));
            }
            Paragraph::new(Line::from(spans))
                .alignment(Alignment::Right)
                .render(np.transport, &mut buf);
            for (rect, button) in np.buttons {
                assert_eq!(rect.width, 1);
                assert_eq!(
                    buf[(rect.x, rect.y)].symbol(),
                    button.glyph(is_playing),
                    "{button:?} while playing={is_playing}"
                );
            }
        }
    }
}

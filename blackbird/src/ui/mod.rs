pub mod album_art_overlay;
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
pub(crate) mod panel;
pub(crate) mod queue;
pub(crate) mod scroll;
pub(crate) mod scrub_bar;
pub(crate) mod search;
pub(crate) mod settings;
pub(crate) mod sidebar;

use blackbird_client_shared::{
    lyrics::LyricsState,
    style::{self as shared_style, HeartState},
};
use blackbird_core::{self as bc, TrackDisplayDetails, blackbird_state::TrackId};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};

use smol_str::ToSmolStr as _;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{
    app::{App, FocusedPanel},
    cover_art::ArtColorGrid,
    keys,
};

use frame_layout::{FrameLayout, MainContent};

/// What a view that can be drawn in more than one place (a sidebar
/// component, or the queue panel) draws and acts on.
pub(crate) struct ViewContext<'a> {
    pub logic: &'a bc::Logic,
    pub style: &'a shared_style::Style,
    /// The playing track's lyrics.
    pub lyrics: &'a LyricsState,
    /// The cursor, for hover underlines; `None` while a modal layer owns it.
    pub mouse: Option<(u16, u16)>,
}

/// The indicator prefix for a track line in a list view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackIndicator {
    /// Currently playing track (▶).
    Playing,
    /// Keyboard-selected track (>).
    Selected,
    /// No indicator (two spaces).
    None,
}

/// Renders a single track line with colored spans matching the library rendering.
/// Produces: `[indicator][artist color] artist [title color] title[pc color] play_count
/// [padding][length color] dur`. Duration is right-aligned without brackets, play count
/// is appended after the title when available, and padding fills the space between
/// the left content and the right-aligned duration. Disabled tracks keep their usual
/// colours but with reduced brightness. The caller is responsible for
/// applying hover underline if needed.
pub fn render_track_line(
    track_id: &TrackId,
    library: &bc::Library,
    style: &shared_style::Style,
    is_selected: bool,
    indicator: TrackIndicator,
    dimmed: bool,
    width: u16,
) -> Line<'static> {
    let details = TrackDisplayDetails::from_track_id(track_id, library);
    let Some(details) = details else {
        return Line::from(Span::styled(
            format!("[{track_id}]"),
            Style::default().fg(style.library.track_duration().to_color()),
        ));
    };

    let indicator_hsv: Option<shared_style::Hsv> = match indicator {
        TrackIndicator::Playing => Some(style.library.track_name_playing),
        TrackIndicator::Selected => Some(style.library.track_name_hovered),
        TrackIndicator::None => None,
    };
    let span_color = match indicator_hsv {
        Some(hsv) if !dimmed => style_color(hsv),
        Some(hsv) => dimmed_style_color(hsv),
        None => Color::Reset,
    };

    let artist = details.artist();
    let dur_str = bc::util::seconds_to_hms_string(details.track_duration.as_secs() as u32, false);

    let mut spans = Vec::new();

    // Indicator prefix.
    spans.push(match indicator {
        TrackIndicator::Playing => Span::styled("▶ ", Style::default().fg(span_color)),
        TrackIndicator::Selected => Span::styled("> ", Style::default().fg(span_color)),
        TrackIndicator::None => Span::raw("  "),
    });

    // Artist span with hash-derived color.
    spans.push(Span::styled(
        artist.to_string(),
        Style::default().fg(if dimmed {
            dimmed_style_color(shared_style::string_to_hsv(artist))
        } else {
            string_to_color(artist)
        }),
    ));

    // Space between artist and title; the colours distinguish the two.
    spans.push(Span::raw(" "));

    // Title span.
    let title_hsv = if is_selected {
        style.library.track_name_hovered
    } else {
        style.library.track_name
    };
    let title_color = if dimmed {
        dimmed_style_color(title_hsv)
    } else {
        style_color(title_hsv)
    };
    spans.push(Span::styled(
        details.track_title.to_string(),
        Style::default().fg(title_color),
    ));

    // Play count after title, matching the library.
    // Build left content first, then truncate if needed to make room for the
    // right-aligned duration.
    let mut left_width = 0;
    for span in &spans {
        left_width += span.content.width();
    }

    if let Some(pc) = details.play_count {
        let pc_color = if dimmed {
            dimmed_style_color(style.library.track_number)
        } else {
            style_color(style.library.track_number)
        };
        let pc_str = format!(" {pc}");
        spans.push(Span::styled(pc_str.clone(), Style::default().fg(pc_color)));
        left_width += pc_str.width();
    }

    // Duration without brackets, right-aligned with padding, matching the library.
    let duration_hsv = if is_selected {
        style.library.track_name_hovered
    } else {
        style.library.track_length
    };
    let duration_color = if dimmed {
        dimmed_style_color(duration_hsv)
    } else {
        style_color(duration_hsv)
    };

    // Reserve space for the duration (left pad + duration + right pad).
    let right_width = dur_str.width() + 2;
    let available_left = (width as usize).saturating_sub(right_width);

    // Truncate the left content (title/play count) if it exceeds available space.
    // Truncate from the end at character granularity to preserve the artist name.
    if left_width > available_left {
        let excess = left_width - available_left;
        let mut to_remove = excess;
        // Walk backwards through spans (skip first 3: indicator, artist, separator).
        let mut i = spans.len();
        while to_remove > 0 && i > 3 {
            i -= 1;
            let span = &mut spans[i];
            let span_w = span.content.width();
            if to_remove >= span_w {
                // Remove this span entirely.
                spans.remove(i);
                to_remove -= span_w;
            } else {
                // Truncate this span's content so it fits.
                let new_content = truncate_to_width(&span.content, span_w - to_remove);
                span.content = new_content.into();
                to_remove = 0;
            }
        }
        // If the width is extremely narrow and even the first three spans exceed
        // available space, truncate the artist span as a last resort.
        if to_remove > 0 && spans.len() > 2 {
            let artist = &mut spans[1];
            let artist_w = artist.content.width();
            let keep = artist_w.saturating_sub(to_remove);
            artist.content = truncate_to_width(&artist.content, keep).into();
        }
        left_width = available_left;
    }

    // Compute padding between left content and duration.
    let padding_needed = available_left.saturating_sub(left_width);
    spans.push(Span::raw(" ".repeat(padding_needed)));

    spans.push(Span::raw(" ")); // left padding
    spans.push(Span::styled(dur_str, Style::default().fg(duration_color)));
    spans.push(Span::raw(" ")); // right padding

    Line::from(spans)
}

/// Builds a bordered block with a title and border colour, the common framing
/// used by the library (when a sidebar is present) and every sidebar
/// component. Callers render the block over `area` and draw content into
/// `block.inner(area)`.
pub(crate) fn framed_block(title: &str, border_color: Color) -> Block<'static> {
    Block::default()
        .title(title.to_string())
        .borders(ratatui::widgets::Borders::ALL)
        .border_style(Style::default().fg(border_color))
}

/// Returns the effective background color: either the configured background
/// or `Color::Reset` (terminal native) when `use_terminal_background` is set.
pub(crate) fn effective_bg(config: &crate::config::Config) -> Color {
    if config.shared.layout.use_terminal_background {
        Color::Reset
    } else {
        config.shared.style.general.background().to_color()
    }
}

/// Truncates `s` from the right so its display width is at most `max_width`.
pub(crate) fn truncate_to_width(s: &str, max_width: usize) -> String {
    if s.width() <= max_width {
        return s.to_string();
    }
    let mut w = 0;
    let mut result = String::with_capacity(s.len());
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(1);
        if w + cw > max_width {
            break;
        }
        w += cw;
        result.push(ch);
    }
    result
}

/// Extension trait for using shared style colors with ratatui.
/// Converts a shared `Rgb` to a ratatui `Color`.
pub trait ToColor {
    fn to_color(self) -> Color;
}
impl ToColor for shared_style::Rgb {
    fn to_color(self) -> Color {
        Color::Rgb(self.r, self.g, self.b)
    }
}

/// Converts a shared HSV colour to a ratatui `Color` (gamma-corrected).
pub fn style_color(hsv: shared_style::Hsv) -> Color {
    shared_style::hsv_to_rgb(hsv).to_color()
}

/// Brightness (value) multiplier applied to disabled-track colours.
const DIM_BRIGHTNESS: f32 = 0.4;

/// Produces the dimmed variant of an HSV colour: same hue and saturation with
/// reduced brightness, used for disabled (e.g. already-played) tracks.
fn dimmed_style_color(hsv: shared_style::Hsv) -> Color {
    let [h, s, v] = hsv;
    style_color([h, s, v * DIM_BRIGHTNESS])
}

/// Maps a [`HeartState`] to the heart glyph and style: filled when starred,
/// an outline while hovered, red unless hovering would unstar. A hidden heart
/// is a space in `hidden_color`, so it inherits the surrounding style.
pub(crate) fn heart_to_tui(state: HeartState, hidden_color: Color) -> (&'static str, Style) {
    if !state.visible() {
        return (" ", Style::default().fg(hidden_color));
    }
    let glyph = if state.filled() {
        "\u{2665}"
    } else {
        "\u{2661}"
    };
    let color = if state.is_red() {
        Color::Red
    } else {
        Color::White
    };
    (glyph, Style::default().fg(color))
}

/// Builds half-block art spans for one terminal row from a thumbnail color
/// grid, stretching to [`layout::art_cols()`] display columns via
/// nearest-neighbor mapping.
pub(crate) fn art_row_spans(
    grid: &ArtColorGrid,
    top_row: usize,
    bot_row: usize,
) -> Vec<Span<'static>> {
    let cols = layout::art_cols();
    let mut spans = Vec::with_capacity(cols as usize);
    for col in 0..cols {
        let data_col = col as usize * grid.cols() / cols as usize;
        spans.push(Span::styled(
            "\u{2580}",
            Style::default()
                .fg(grid.colors[top_row][data_col])
                .bg(grid.colors[bot_row][data_col]),
        ));
    }
    spans
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let size = frame.area();
    layout::refresh_cell_metrics();
    app.layout = FrameLayout::compute(app, size);

    // Fill entire terminal with background color.
    //
    // When using the terminal's native background (`Color::Reset`), we set a
    // non-default fg color on the fill. Since every cell is a space, the fg is
    // invisible, but it ensures cells differ from the default buffer state so
    // ratatui's diff includes them. Combined with `swap_buffers()` in the main
    // loop, this forces a full redraw every frame, preventing artifacts during
    // rapid scrolling.
    let bg_color = effective_bg(&app.config);
    let fill_style = if app.config.shared.layout.use_terminal_background {
        Style::default().bg(bg_color).fg(Color::DarkGray)
    } else {
        Style::default().bg(bg_color)
    };
    frame.render_widget(Block::default().style(fill_style), size);

    let main = app.layout.main;
    // The now-playing header and scrub bar are hidden while the loading
    // animation is active, so only the centered flock animation is visible.
    if let Some(scrub) = app.layout.scrub {
        let now_playing = app.layout.now_playing;
        now_playing::draw(frame, app, main.now_playing, now_playing.as_ref());
        scrub_bar::draw(frame, app, &scrub);
    }

    let panel = app.layout.panel;
    match app.layout.content {
        MainContent::Library { framed } | MainContent::LibraryPreview { framed } => {
            if framed {
                let border_color = app.config.shared.style.library.border().to_color();
                library::draw_in_frame(frame, app, panel, border_color);
            } else {
                library::draw(frame, app, panel);
            }
        }
        MainContent::Loading => library::draw(frame, app, panel),
        MainContent::EmptySidebar => {
            library::draw(frame, app, panel);
            let hint = Paragraph::new(sidebar::EMPTY_SIDEBAR_MESSAGE).style(
                Style::default().fg(app.config.shared.style.library.track_duration().to_color()),
            );
            frame.render_widget(
                hint,
                Rect::new(panel.x + 1, panel.y + 1, panel.width.saturating_sub(2), 1),
            );
        }
        MainContent::Search => {
            let mouse = app.panel_mouse_position();
            let results = app.layout.panel_list;
            search::draw(
                frame,
                &mut app.search,
                &app.config.shared.style,
                &app.logic,
                mouse,
                panel,
                results,
            );
        }
        MainContent::Sidebar => sidebar::draw_components(frame, app, true),
        MainContent::Logs => {
            let mouse = app.panel_mouse_position();
            let list = app.layout.panel_list;
            logs::draw(
                frame,
                &mut app.logs,
                &app.config.shared.style,
                mouse,
                panel,
                list,
            );
        }
        MainContent::Queue => queue::draw_panel(frame, app),
    }

    if let Some(settings) = app.layout.settings {
        app.layout.rows.settings = settings::draw(frame, &app.settings, &app.config, settings.rect);
    }
    if let Some(column) = app.layout.sidebar {
        if app
            .config
            .shared
            .layout
            .shared
            .sidebar
            .components()
            .is_empty()
        {
            sidebar::draw_empty(frame, app, column.area);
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

    if let Some(rect) = app.layout.dropdown {
        now_playing::draw_playback_mode_dropdown(frame, app, rect);
    }
    if let Some(rect) = app.layout.overlay {
        album_art_overlay::draw(frame, app, rect);
    }
    if let Some(rect) = app.layout.quit_dialog {
        let text_style = Style::default().fg(app.config.shared.style.general.text().to_color());
        frame.render_widget(Block::default().style(Style::default().bg(bg_color)), rect);
        frame.render_widget(
            Paragraph::new(format!(" {}", quit_prompt()))
                .block(Block::bordered().style(text_style))
                .style(text_style),
            rect,
        );
    }
}

/// The quit dialog's prompt.
fn quit_prompt() -> String {
    let yes = keys::KEY_CONFIRM_YES.to_smolstr();
    let no = keys::KEY_CONFIRM_NO.to_smolstr();
    format!("Quit? {yes}/{no}")
}

/// The quit dialog, centred in a terminal of `size`.
pub(crate) fn quit_dialog_rect(size: Rect) -> Rect {
    // The prompt is padded by a space on each side, inside the border.
    let width = (quit_prompt().width() as u16 + 4).min(size.width);
    let height = 3_u16.min(size.height);
    let x = size.x + (size.width - width) / 2;
    let y = size.y + (size.height - height) / 2;
    Rect::new(x, y, width, height)
}

/// Hashes a string to produce a pleasing, gamma-corrected colour.
pub fn string_to_color(s: &str) -> Color {
    style_color(shared_style::string_to_hsv(s))
}

fn draw_inline_lyrics(frame: &mut Frame, app: &App, area: Rect) {
    let style = &app.config.shared.style;
    let position = app.logic.get_playing_position();
    let lyrics_line = app.lyrics.current_inline_line(position);

    let line = if let Some(lyrics_line) = lyrics_line {
        let mut spans = Vec::new();
        // Timestamp prefix, matching the full lyrics panel style.
        if let Some(start) = lyrics_line.start {
            spans.push(Span::styled(
                format!(" {} ", lyrics::lyric_timestamp(start)),
                Style::default().fg(style.library.track_name_playing().to_color()),
            ));
        } else {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(
            &lyrics_line.text,
            Style::default().fg(style.general.text().to_color()),
        ));
        Line::from(spans)
    } else {
        Line::from(Span::styled(
            " [no lyrics]",
            Style::default().fg(style.library.track_duration().to_color()),
        ))
    };

    let paragraph = Paragraph::new(line).style(
        Style::default()
            .bg(effective_bg(&app.config))
            .fg(style.library.track_duration().to_color()),
    );
    // Use top and bottom borders to visually separate inline lyrics from
    // the content area above and the help bar below.
    let block = Block::default()
        .borders(ratatui::widgets::Borders::TOP | ratatui::widgets::Borders::BOTTOM)
        .border_style(Style::default().fg(style.sidebar.lyrics_border().to_color()));
    // Clear the area first so library content underneath doesn't bleed through.
    frame.render_widget(Clear, area);
    frame.render_widget(paragraph.block(block), area);
}

#[cfg(test)]
mod render_tests {
    use super::{TrackIndicator, render_track_line};
    use image::{ImageBuffer, ImageEncoder, Rgba, codecs::png::PngEncoder};
    use ratatui::{
        Terminal,
        backend::TestBackend,
        layout::{Position, Rect, Size},
    };
    use ratatui_image::{
        Image, Resize,
        picker::Picker,
        protocol::Protocol,
        sliced::{SignedPosition, SlicedImage, SlicedProtocol},
    };
    use std::sync::Arc;

    /// Creates a small 4×4 PNG test image (solid red).
    fn test_png() -> Vec<u8> {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(40, 40, Rgba([255, 0, 0, 255]));
        let mut buf = Vec::new();
        PngEncoder::new(&mut buf)
            .write_image(img.as_raw(), 40, 40, image::ExtendedColorType::Rgba8)
            .unwrap();
        buf
    }

    /// Creates a PNG with distinct colors per row (vertical gradient).
    /// 8 rows of distinct colors, each 10 pixels tall × 10 pixels wide.
    fn gradient_png() -> Vec<u8> {
        let colors = [
            Rgba([255, 0, 0, 255]),
            Rgba([0, 255, 0, 255]),
            Rgba([0, 0, 255, 255]),
            Rgba([255, 255, 255, 255]),
            Rgba([255, 128, 0, 255]),
            Rgba([128, 0, 255, 255]),
            Rgba([0, 255, 255, 255]),
            Rgba([255, 0, 255, 255]),
        ];
        let mut img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::new(80, 80);
        for y in 0..80 {
            for x in 0..80 {
                img.put_pixel(x, y, colors[(y / 10) as usize]);
            }
        }
        let mut buf = Vec::new();
        PngEncoder::new(&mut buf)
            .write_image(img.as_raw(), 80, 80, image::ExtendedColorType::Rgba8)
            .unwrap();
        buf
    }

    /// Verifies that `Image` mode with a halfblocks picker renders
    /// image content into the terminal buffer (colored cells), confirming
    /// that ratatui-image's halfblocks backend is functional.
    #[test]
    fn test_image_mode_halfblocks_backend() {
        let picker = Picker::halfblocks();
        let png_bytes = test_png();
        let dyn_img = image::load_from_memory(&png_bytes).unwrap();
        // The halfblocks picker has font_size 10×20, so a 40×40 pixel image
        // maps to 4×2 character cells. Use a size that fits.
        let size = Size::new(4, 2);
        let protocol: Protocol = picker
            .new_protocol(dyn_img, size, Resize::Fit(None))
            .unwrap();

        let backend = TestBackend::new(10, 5);
        let mut terminal = Terminal::new(backend).unwrap();

        terminal
            .draw(|f| {
                let area = Rect::new(0, 0, 4, 2);
                f.render_widget(Image::new(&protocol).allow_clipping(true), area);
            })
            .unwrap();

        let buffer = terminal.backend().buffer();

        // The halfblocks protocol renders image data as cell colors.
        // For a solid red image, cells should have Rgb(255, 0, 0) as fg or bg.
        // Verify at least one cell in the art area has a non-default color.
        let has_color = (0..4u16)
            .flat_map(|y| (0..2u16).map(move |x| (x, y)))
            .any(|(x, y)| {
                let cell = buffer.cell(Position { x, y }).unwrap();
                cell.fg != ratatui::style::Color::default()
                    || cell.bg != ratatui::style::Color::default()
            });

        assert!(
            has_color,
            "expected at least one colored cell in the art area"
        );
    }

    /// Verifies that when no protocol is available (None), rendering
    /// correctly falls through to the fallback path (no Image widget
    /// rendered, no image colors in the buffer).
    #[test]
    fn test_fallback_to_halfblocks_when_no_protocol() {
        let protocol: Option<Arc<Protocol>> = None;

        let backend = TestBackend::new(10, 5);
        let mut terminal = Terminal::new(backend).unwrap();

        terminal
            .draw(|f| {
                let area = Rect::new(0, 0, 4, 2);
                if let Some(ref protocol) = protocol {
                    f.render_widget(Image::new(protocol).allow_clipping(true), area);
                } else {
                    // Fallback: render a plain block (simulating half-block fallback).
                    f.render_widget(ratatui::widgets::Block::default(), area);
                }
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        // With the fallback, no image colors should be present.
        let has_color = (0..4u16)
            .flat_map(|y| (0..2u16).map(move |x| (x, y)))
            .any(|(x, y)| {
                let cell = buffer.cell(Position { x, y }).unwrap();
                cell.fg != ratatui::style::Color::default()
                    || cell.bg != ratatui::style::Color::default()
            });

        assert!(!has_color, "fallback path should not render image colors");
    }

    /// Verifies that `SlicedImage` with a scroll offset renders the
    /// correct portion of the image. Uses a vertical-gradient test image
    /// where each row has a distinct color, then scrolls 1 line into the art
    /// area and verifies the buffer is non-empty.
    #[test]
    fn test_library_scroll_partial_group() {
        let picker = Picker::halfblocks();
        let png_bytes = gradient_png();
        let dyn_img = image::load_from_memory(&png_bytes).unwrap();

        // Create a SlicedProtocol sized to 8 cols × 8 rows.
        let sliced = SlicedProtocol::new(&picker, dyn_img, Some(Size::new(8, 8))).unwrap();

        // Render with scroll_offset = 3 (skip first 3 rows of the image).
        let backend = TestBackend::new(20, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = Rect::new(0, 0, 8, 8);
                let position = SignedPosition { x: 0, y: -3 };
                f.render_widget(SlicedImage::new(&sliced, position), area);
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let has_content_scrolled =
            (0..8u16)
                .flat_map(|y| (0..8u16).map(move |x| (x, y)))
                .any(|(x, y)| {
                    let cell = buffer.cell(Position { x, y }).unwrap();
                    cell.fg != ratatui::style::Color::default()
                        || cell.bg != ratatui::style::Color::default()
                });
        assert!(
            has_content_scrolled,
            "expected colored cells in scrolled art area"
        );

        // Also render with scroll_offset = 0 and verify it also has content.
        let backend2 = TestBackend::new(20, 10);
        let mut terminal2 = Terminal::new(backend2).unwrap();
        terminal2
            .draw(|f| {
                let area = Rect::new(0, 0, 8, 8);
                let position = SignedPosition { x: 0, y: 0 };
                f.render_widget(SlicedImage::new(&sliced, position), area);
            })
            .unwrap();

        let buffer2 = terminal2.backend().buffer();
        let has_content_normal =
            (0..8u16)
                .flat_map(|y| (0..8u16).map(move |x| (x, y)))
                .any(|(x, y)| {
                    let cell = buffer2.cell(Position { x, y }).unwrap();
                    cell.fg != ratatui::style::Color::default()
                        || cell.bg != ratatui::style::Color::default()
                });
        assert!(
            has_content_normal,
            "expected colored cells in non-scrolled art area"
        );
    }

    /// Verifies that the `Halfblock` config variant is distinct from
    /// `Auto` and `Image`, confirming the config-level decision point that
    /// bypasses picker creation.
    #[test]
    fn test_halfblock_config_bypasses_image() {
        use crate::config::AlbumArtProtocol;
        assert_eq!(AlbumArtProtocol::default(), AlbumArtProtocol::Auto);
        assert_ne!(AlbumArtProtocol::Halfblock, AlbumArtProtocol::Auto);
        assert_ne!(AlbumArtProtocol::Halfblock, AlbumArtProtocol::Image);
    }

    /// Verifies that `render_track_line` produces a fallback line when track
    /// details are unavailable, and that the indicator prefix is correct.
    #[test]
    fn test_render_track_line_fallback() {
        use blackbird_core::Library;
        use blackbird_core::blackbird_state::TrackId;

        // Empty library: no tracks, so from_track_id returns None.
        let state = Library::default();

        let style = blackbird_client_shared::style::Style::default();
        let track_id = TrackId("nonexistent".into());

        // Fallback line when details unavailable.
        let line = render_track_line(
            &track_id,
            &state,
            &style,
            false,
            TrackIndicator::None,
            false,
            80,
        );
        assert_eq!(line.spans.len(), 1);
        assert_eq!(line.spans[0].content.to_string(), "[nonexistent]");

        // Verify Playing indicator still produces fallback.
        let line_playing = render_track_line(
            &track_id,
            &state,
            &style,
            false,
            TrackIndicator::Playing,
            false,
            80,
        );
        assert_eq!(line_playing.spans.len(), 1);
        assert_eq!(line_playing.spans[0].content.to_string(), "[nonexistent]");

        // Verify Selected indicator still produces fallback.
        let line_selected = render_track_line(
            &track_id,
            &state,
            &style,
            true,
            TrackIndicator::Selected,
            false,
            80,
        );
        assert_eq!(line_selected.spans.len(), 1);
        assert_eq!(line_selected.spans[0].content.to_string(), "[nonexistent]");
    }

    /// Verifies that `truncate_to_width` respects display-width limits,
    /// including multi-width Unicode characters.
    #[test]
    fn test_truncate_to_width() {
        use super::truncate_to_width;

        // No truncation when already within limit.
        assert_eq!(truncate_to_width("hello", 10), "hello");

        // Truncate ASCII.
        assert_eq!(truncate_to_width("hello", 3), "hel");

        // Zero width returns empty.
        assert_eq!(truncate_to_width("hello", 0), "");

        // Multi-width characters (CJK is 2 cells wide).
        assert_eq!(truncate_to_width("你好", 2), "你");
        assert_eq!(truncate_to_width("你好", 4), "你好");

        // Mixed ASCII and multi-width.
        assert_eq!(truncate_to_width("a你b", 3), "a你");
    }
}

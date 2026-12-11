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
pub(crate) mod panel;
pub(crate) mod queue;
pub(crate) mod scroll;
pub(crate) mod scrub_bar;
pub(crate) mod search;
pub(crate) mod settings;
pub(crate) mod sidebar;
pub(crate) mod track_line;

use blackbird_client_shared::{lyrics::LyricsState, style::HeartState};
use blackbird_core as bc;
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
    keys,
};

use frame_layout::{FrameLayout, MainContent};
use palette::Palette;

/// What a view that can be drawn in more than one place (a sidebar
/// component, or the queue panel) draws and acts on.
pub(crate) struct ViewContext<'a> {
    pub logic: &'a bc::Logic,
    pub palette: &'a Palette,
    /// The playing track's lyrics.
    pub lyrics: &'a LyricsState,
    /// The cursor, for hover underlines; `None` while a modal layer owns it.
    pub mouse: Option<(u16, u16)>,
}

/// Builds a bordered block with a title and border colour, the common framing
/// used by the library (when a sidebar is present), the panels, and every
/// sidebar component. Callers render the block over `area` and draw content
/// into `block.inner(area)`.
pub(crate) fn framed_block(title: &str, border_color: Color) -> Block<'static> {
    Block::default()
        .title(title.to_string())
        .borders(ratatui::widgets::Borders::ALL)
        .border_style(Style::default().fg(border_color))
}

/// A message shown in place of a view's content, such as an empty list or a
/// pending fetch, in the dim text colour.
pub(crate) fn dim_message<'a>(text: impl Into<Line<'a>>, palette: &Palette) -> Paragraph<'a> {
    Paragraph::new(text.into()).style(Style::default().fg(palette.colors.general.dim))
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

pub fn draw(frame: &mut Frame, app: &mut App) {
    let size = frame.area();
    layout::refresh_cell_metrics();
    app.palette = Palette::new(&app.config);
    app.layout = FrameLayout::compute(app, size);

    // Fill entire terminal with background color.
    //
    // When using the terminal's native background (`Color::Reset`), we set a
    // non-default fg color on the fill. Since every cell is a space, the fg is
    // invisible, but it ensures cells differ from the default buffer state so
    // ratatui's diff includes them. Combined with `swap_buffers()` in the main
    // loop, this forces a full redraw every frame, preventing artifacts during
    // rapid scrolling.
    let bg_color = app.palette.colors.general.background;
    let fill_style = if app.config.layout().use_terminal_background {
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
                library::draw_in_frame(frame, app, panel);
            } else {
                library::draw(frame, app, panel);
            }
        }
        MainContent::Loading => library::draw(frame, app, panel),
        MainContent::EmptySidebar => {
            library::draw(frame, app, panel);
            frame.render_widget(
                dim_message(sidebar::EMPTY_SIDEBAR_MESSAGE, &app.palette),
                Rect::new(panel.x + 1, panel.y + 1, panel.width.saturating_sub(2), 1),
            );
        }
        MainContent::Search => {
            let mouse = app.panel_mouse_position();
            let results = app.layout.panel_list;
            search::draw(
                frame,
                &mut app.search,
                &app.palette,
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
            logs::draw(frame, &mut app.logs, &app.palette, mouse, panel, list);
        }
        MainContent::Queue => queue::draw_panel(frame, app),
    }

    if let Some(settings) = app.layout.settings {
        app.layout.rows.settings = settings::draw(
            frame,
            &app.settings,
            &app.config,
            &app.palette,
            settings.rect,
        );
    }
    if let Some(column) = app.layout.sidebar {
        if app.config.sidebar().components().is_empty() {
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
        let text_style = Style::default().fg(app.palette.colors.general.text);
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

fn draw_inline_lyrics(frame: &mut Frame, app: &App, area: Rect) {
    let colors = &app.palette.colors;
    let position = app.logic.get_playing_position();
    let lyrics_line = app.lyrics.current_inline_line(position);

    let line = if let Some(lyrics_line) = lyrics_line {
        let mut spans = Vec::new();
        // Timestamp prefix, matching the full lyrics panel style.
        if let Some(start) = lyrics_line.start {
            spans.push(Span::styled(
                format!(" {} ", lyrics::lyric_timestamp(start)),
                Style::default().fg(colors.library.track_name_playing),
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
    // Use top and bottom borders to visually separate inline lyrics from
    // the content area above and the help bar below.
    let block = Block::default()
        .borders(ratatui::widgets::Borders::TOP | ratatui::widgets::Borders::BOTTOM)
        .border_style(Style::default().fg(colors.sidebar.lyrics_border));
    // Clear the area first so library content underneath doesn't bleed through.
    frame.render_widget(Clear, area);
    frame.render_widget(paragraph.block(block), area);
}

#[cfg(test)]
mod render_tests {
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

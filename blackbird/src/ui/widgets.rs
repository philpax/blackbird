//! The small drawing helpers that the views share.

use blackbird_client_shared::style::HeartState;
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::palette::Palette;

/// Underlines `spans`, as for the row under the cursor.
pub(crate) fn underline(spans: &mut [Span]) {
    for span in spans {
        span.style = span.style.add_modifier(Modifier::UNDERLINED);
    }
}

/// Builds a bordered block with a title and border colour, the common framing
/// used by the library (when a sidebar is present), the panels, and every
/// sidebar component. Callers render the block over `area` and draw content
/// into `block.inner(area)`.
pub(crate) fn framed_block(title: &str, border_color: Color) -> Block<'static> {
    Block::default()
        .title(title.to_string())
        .borders(Borders::ALL)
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
/// an outline while hovered, in the heart colour unless hovering would
/// unstar. A hidden heart is a space in the dim colour, so it inherits the
/// surrounding style.
pub(crate) fn heart_to_tui(state: HeartState, palette: &Palette) -> (&'static str, Style) {
    let colors = &palette.colors.general;
    if !state.visible() {
        return (" ", Style::default().fg(colors.dim));
    }
    let glyph = if state.filled() {
        "\u{2665}"
    } else {
        "\u{2661}"
    };
    let color = if state.is_accented() {
        colors.heart
    } else {
        colors.heart_hovered
    };
    (glyph, Style::default().fg(color))
}

#[cfg(test)]
mod tests {
    use super::truncate_to_width;

    #[test]
    fn truncation_counts_display_width() {
        assert_eq!(truncate_to_width("hello", 10), "hello");
        assert_eq!(truncate_to_width("hello", 3), "hel");
        assert_eq!(truncate_to_width("hello", 0), "");
        assert_eq!(truncate_to_width("你好", 2), "你");
        assert_eq!(truncate_to_width("你好", 4), "你好");
        assert_eq!(truncate_to_width("a你b", 3), "a你");
    }

    #[test]
    fn a_wide_character_that_would_straddle_the_limit_is_dropped() {
        assert_eq!(truncate_to_width("你好", 3), "你");
        assert_eq!(truncate_to_width("a你b", 2), "a");
    }
}

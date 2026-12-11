//! Shared UI behaviour for scrollable panels: mouse-hover row detection.
//!
//! Every list underlines the row under the cursor (except the keyboard-
//! selected row). Panels compute their hovered row with [`hovered_row`], then
//! apply `Modifier::UNDERLINED` to that row's spans.

use ratatui::layout::Rect;

/// Computes the hovered content row for a scrollable list.
///
/// `results` is the inner rect of the list (the area rows are rendered into),
/// `scroll_line` is the first visible row (the scroller's `line`), and
/// `mouse` is the cursor position. Returns the row index the cursor is over,
/// or `None` when the cursor is outside the list or the position is unknown.
pub fn hovered_row(mouse: Option<(u16, u16)>, results: Rect, scroll_line: usize) -> Option<usize> {
    let (mx, my) = mouse?;
    if mx < results.x
        || mx >= results.x + results.width
        || my < results.y
        || my >= results.y + results.height
    {
        return None;
    }
    Some(scroll_line + (my - results.y) as usize)
}

//! The logs panel: the log entries of this session, newest last.

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::log_buffer::LogBuffer;

use super::{
    dim_message, framed_block,
    list_view::{ListLook, ListView},
    palette::Palette,
    view::{ListBacked, ViewContext},
};

/// The display width of the log target column.
const LOG_TARGET_WIDTH: usize = 24;
/// The ellipsis that marks a shortened target.
const LOG_TARGET_ELLIPSIS: &str = "...";

pub struct LogsState {
    pub log_buffer: LogBuffer,
    pub list: ListView,
}

impl LogsState {
    pub fn new(log_buffer: LogBuffer) -> Self {
        Self {
            log_buffer,
            list: ListView::new(),
        }
    }

    /// Selects the newest entry.
    pub fn scroll_to_end(&mut self) {
        let len = self.log_buffer.len();
        self.list.select(len.saturating_sub(1), len);
    }
}

/// Draws the logs panel at `area`, with the entries inside its frame.
pub fn draw(
    frame: &mut Frame,
    logs: &mut LogsState,
    palette: &Palette,
    mouse: Option<(u16, u16)>,
    area: Rect,
) {
    let entries = logs.log_buffer.entries();

    let colors = &palette.colors;
    let block = framed_block(&format!(" Logs ({}) ", entries.len()), colors.panels.border);
    let list = block.inner(area);
    frame.render_widget(block, area);

    if entries.is_empty() {
        frame.render_widget(dim_message("No log entries", palette), list);
        return;
    }

    let text_color = colors.general.text;
    let dim = colors.general.dim;
    let selected_style = Style::default()
        .bg(colors.library.track_name_hovered)
        .add_modifier(Modifier::BOLD);
    let look = ListLook::new(palette, mouse, true);

    logs.list.draw(frame, list, entries.len(), look, |row| {
        let entry = &entries[row.index];
        // Log levels keep their conventional colours.
        let (level_str, level_color) = match entry.level {
            tracing::Level::ERROR => ("ERR", Color::Red),
            tracing::Level::WARN => ("WRN", Color::Yellow),
            tracing::Level::INFO => ("INF", Color::Cyan),
            tracing::Level::DEBUG => ("DBG", Color::Green),
            tracing::Level::TRACE => ("TRC", dim),
        };
        let line = Line::from(vec![
            Span::styled(
                level_str,
                Style::default()
                    .fg(level_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(shorten_target(entry.target), Style::default().fg(dim)),
            Span::raw(" "),
            Span::styled(entry.message.clone(), Style::default().fg(text_color)),
        ]);
        if row.selected {
            line.style(selected_style)
        } else {
            line
        }
    });
}

/// The target padded or shortened to exactly [`LOG_TARGET_WIDTH`] columns.
/// A long target keeps its end, which names the most specific module.
fn shorten_target(target: &str) -> String {
    let width = target.width();
    if width <= LOG_TARGET_WIDTH {
        return format!("{target}{}", " ".repeat(LOG_TARGET_WIDTH - width));
    }
    let budget = LOG_TARGET_WIDTH - LOG_TARGET_ELLIPSIS.width();
    let mut used = 0;
    let start = target
        .char_indices()
        .rev()
        .take_while(|(_, c)| {
            used += c.width().unwrap_or(0);
            used <= budget
        })
        .last()
        .map_or(target.len(), |(i, _)| i);
    let tail = &target[start..];
    let pad = budget - tail.width();
    format!("{LOG_TARGET_ELLIPSIS}{tail}{}", " ".repeat(pad))
}

impl ListBacked for LogsState {
    fn list(&self) -> &ListView {
        &self.list
    }

    fn list_mut(&mut self) -> &mut ListView {
        &mut self.list
    }

    fn len(&self, _cx: &ViewContext) -> usize {
        self.log_buffer.len()
    }

    /// Log entries do nothing when activated; they are only read.
    fn activate(&mut self, _cx: &mut ViewContext, _index: usize) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_fill_the_column_by_display_width() {
        assert_eq!(shorten_target("blackbird").width(), LOG_TARGET_WIDTH);
        let long = "blackbird_core::some::deeply::nested::module";
        let shortened = shorten_target(long);
        assert_eq!(shortened.width(), LOG_TARGET_WIDTH);
        assert!(shortened.starts_with(LOG_TARGET_ELLIPSIS));
        assert!(long.ends_with(shortened.trim_start_matches(LOG_TARGET_ELLIPSIS)));
        // Wide characters are measured by their display width, not bytes.
        let wide = "ブラックバードの非常に長いモジュール名";
        assert_eq!(shorten_target(wide).width(), LOG_TARGET_WIDTH);
    }
}

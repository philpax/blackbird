use blackbird_client_shared::style as shared_style;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{app::App, input::Handled, keys::Action, log_buffer::LogBuffer};

use super::{
    ToColor,
    list_view::{ListLook, ListView, ScrollbarColors},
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

pub fn draw(
    frame: &mut Frame,
    logs: &mut LogsState,
    style: &shared_style::Style,
    mouse: Option<(u16, u16)>,
    area: Rect,
    list: Rect,
) {
    let entries = logs.log_buffer.entries();

    let block = Block::default()
        .title(format!(" Logs ({}) ", entries.len()))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(style.panels.border().to_color()));
    frame.render_widget(block, area);

    if entries.is_empty() {
        let empty = ratatui::widgets::Paragraph::new("No log entries")
            .style(Style::default().fg(style.library.track_duration().to_color()));
        frame.render_widget(empty, list);
        return;
    }

    let text_color = style.general.text().to_color();
    let track_duration_color = style.library.track_duration().to_color();
    let selected_style = Style::default()
        .bg(style.library.track_name_hovered().to_color())
        .add_modifier(Modifier::BOLD);
    let look = ListLook {
        mouse,
        focused: true,
        scrollbar: ScrollbarColors::from_style(style),
    };

    logs.list.draw(frame, list, entries.len(), look, |row| {
        let entry = &entries[row.index];
        // Log levels keep their conventional colours.
        let (level_str, level_color) = match entry.level {
            tracing::Level::ERROR => ("ERR", Color::Red),
            tracing::Level::WARN => ("WRN", Color::Yellow),
            tracing::Level::INFO => ("INF", Color::Cyan),
            tracing::Level::DEBUG => ("DBG", Color::Green),
            tracing::Level::TRACE => ("TRC", track_duration_color),
        };
        let line = Line::from(vec![
            Span::styled(
                level_str,
                Style::default()
                    .fg(level_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(
                shorten_target(&entry.target),
                Style::default().fg(track_duration_color),
            ),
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

/// Handles `action` with the logs panel focused.
pub(crate) fn handle_action(app: &mut App, action: Action) -> Handled {
    let len = app.logs.log_buffer.len();
    if app.logs.list.navigate(action, len) {
        Handled::Yes
    } else {
        Handled::No
    }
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

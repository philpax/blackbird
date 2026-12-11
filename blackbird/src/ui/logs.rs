use blackbird_client_shared::style as shared_style;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState},
};

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{app::App, input::Handled, keys::Action, log_buffer::LogBuffer};

use super::ToColor;

/// The display width of the log target column.
const LOG_TARGET_WIDTH: usize = 24;
/// The ellipsis that marks a shortened target.
const LOG_TARGET_ELLIPSIS: &str = "...";

pub struct LogsState {
    pub log_buffer: LogBuffer,
    pub scroll_offset: usize,
}

impl LogsState {
    pub fn new(log_buffer: LogBuffer) -> Self {
        Self {
            log_buffer,
            scroll_offset: 0,
        }
    }

    pub fn scroll_to_end(&mut self) {
        let len = self.log_buffer.len();
        self.scroll_offset = len.saturating_sub(1);
    }
}

pub fn draw(frame: &mut Frame, logs: &mut LogsState, style: &shared_style::Style, area: Rect) {
    let entries = logs.log_buffer.entries();

    let block = Block::default()
        .title(format!(" Logs ({}) ", entries.len()))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(style.panels.border().to_color()));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if entries.is_empty() {
        let empty = ratatui::widgets::Paragraph::new("No log entries")
            .style(Style::default().fg(style.library.track_duration().to_color()));
        frame.render_widget(empty, inner);
        return;
    }

    // Pre-compute style colors.
    let text_color = style.general.text().to_color();
    let track_duration_color = style.library.track_duration().to_color();
    let track_name_hovered_color = style.library.track_name_hovered().to_color();

    let items: Vec<ListItem> = entries
        .iter()
        .map(|entry| {
            // Keep semantic colors for log levels.
            let level_color = match entry.level {
                tracing::Level::ERROR => Color::Red,
                tracing::Level::WARN => Color::Yellow,
                tracing::Level::INFO => Color::Cyan,
                tracing::Level::DEBUG => Color::Green,
                tracing::Level::TRACE => track_duration_color,
            };

            let level_str = match entry.level {
                tracing::Level::ERROR => "ERR",
                tracing::Level::WARN => "WRN",
                tracing::Level::INFO => "INF",
                tracing::Level::DEBUG => "DBG",
                tracing::Level::TRACE => "TRC",
            };

            let target = shorten_target(&entry.target);

            let line = Line::from(vec![
                Span::styled(
                    level_str,
                    Style::default()
                        .fg(level_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(" "),
                Span::styled(target, Style::default().fg(track_duration_color)),
                Span::raw(" "),
                Span::styled(&entry.message, Style::default().fg(text_color)),
            ]);

            ListItem::new(line)
        })
        .collect();

    let list = List::new(items).highlight_style(
        Style::default()
            .bg(track_name_hovered_color)
            .add_modifier(Modifier::BOLD),
    );

    // Use a ListState to manage scrolling.
    let mut state = ListState::default();

    // Clamp scroll offset to valid range.
    let max_offset = entries.len().saturating_sub(1);
    let offset = logs.scroll_offset.min(max_offset);
    logs.scroll_offset = offset;

    state.select(Some(offset));

    frame.render_stateful_widget(list, inner, &mut state);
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

/// Moves the selected log entry by `delta`, clamped to the entries.
pub fn scroll_by(logs: &mut LogsState, delta: isize) {
    let last = logs.log_buffer.len().saturating_sub(1);
    logs.scroll_offset = logs.scroll_offset.saturating_add_signed(delta).min(last);
}

/// Handles `action` with the logs panel focused.
pub(crate) fn handle_action(app: &mut App, action: Action) -> Handled {
    let page = super::layout::PAGE_SCROLL_SIZE as isize;
    let logs = &mut app.logs;
    match action {
        Action::MoveUp => scroll_by(logs, -1),
        Action::MoveDown => scroll_by(logs, 1),
        Action::PageUp => scroll_by(logs, -page),
        Action::PageDown => scroll_by(logs, page),
        Action::GotoTop => logs.scroll_offset = 0,
        Action::GotoBottom => logs.scroll_to_end(),
        _ => return Handled::No,
    }
    Handled::Yes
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

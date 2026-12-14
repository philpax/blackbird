//! The logs panel: the log entries of this session, newest last.

use std::borrow::Cow;

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use tracing::Level;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::log_buffer::LogBuffer;

use super::{
    list_view::{ListLook, ListView},
    palette::Colors,
    view::{ListBacked, ViewContext},
    widgets::dim_message,
};

/// The display width of the log target column.
const LOG_TARGET_WIDTH: usize = 24;
/// The ellipsis that marks a shortened target.
const LOG_TARGET_ELLIPSIS: &str = "...";

pub struct LogsState {
    pub log_buffer: LogBuffer,
    pub list: ListView,
    /// How many entries the buffer had evicted when the list was last
    /// drawn, which tells how far the entries have moved since.
    evicted: usize,
}

impl LogsState {
    pub fn new(log_buffer: LogBuffer) -> Self {
        Self {
            log_buffer,
            list: ListView::default(),
            evicted: 0,
        }
    }

    /// Selects the newest entry.
    pub fn scroll_to_end(&mut self) {
        let len = self.log_buffer.len();
        self.list.select(len.saturating_sub(1), len);
    }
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
    fn title(&self, _cx: &ViewContext) -> Cow<'static, str> {
        format!(" Logs ({}) ", self.log_buffer.len()).into()
    }

    fn border_color(&self, colors: &Colors) -> Color {
        colors.panels.border
    }

    /// Draws the entries into `area`. The buffer evicts its oldest entries
    /// once it is full, so the selection and the viewport are first moved
    /// back by the entries evicted since the last draw, to stay on the
    /// entries they were on.
    fn draw(&mut self, frame: &mut Frame, cx: &mut ViewContext, area: Rect, focused: bool) {
        let log = self.log_buffer.lock();
        let entries = &log.entries;
        self.list
            .remove_front(log.evicted - self.evicted, entries.len());
        self.evicted = log.evicted;

        if entries.is_empty() {
            frame.render_widget(dim_message("No log entries.", cx.palette), area);
            return;
        }

        let colors = &cx.palette.colors;
        let text_color = colors.general.text;
        let dim = colors.general.dim;
        let selected_style = Style::default()
            .bg(colors.library.track_name_hovered)
            .add_modifier(Modifier::BOLD);
        let look = ListLook::new(cx.palette, cx.mouse, focused);

        self.list.draw(frame, area, entries.len(), look, |row| {
            let entry = &entries[row.index];
            // Log levels keep their conventional colours.
            let (level_str, level_color) = match entry.level {
                Level::ERROR => ("ERR", Color::Red),
                Level::WARN => ("WRN", Color::Yellow),
                Level::INFO => ("INF", Color::Cyan),
                Level::DEBUG => ("DBG", Color::Green),
                Level::TRACE => ("TRC", dim),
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
    use std::ops::Range;

    use tracing::{Dispatch, dispatcher};
    use tracing_subscriber::{layer::SubscriberExt as _, registry};

    use super::*;
    use crate::{
        log_buffer::{LogBufferLayer, MAX_LOG_ENTRIES},
        test_support::test_app,
        ui::view::FocusedPanel,
    };

    /// Once the buffer is full, new entries evict the oldest ones; the
    /// selection stays on the entry it was on rather than drifting to newer
    /// ones.
    #[test]
    fn the_selection_stays_on_its_entry_as_old_entries_are_evicted() {
        let mut app = test_app();
        let layer = LogBufferLayer::new(app.logs.log_buffer.clone());
        let dispatch = Dispatch::new(registry().with(layer));
        let log = |range: Range<usize>| {
            dispatcher::with_default(&dispatch, || {
                for i in range {
                    tracing::info!("entry {i}");
                }
            })
        };
        log(0..MAX_LOG_ENTRIES);
        app.set_focus(FocusedPanel::Logs);
        app.render(80, 24);
        app.logs.list.select(500, MAX_LOG_ENTRIES);
        app.render(80, 24);

        log(MAX_LOG_ENTRIES..MAX_LOG_ENTRIES + 10);
        app.render(80, 24);
        let log = app.logs.log_buffer.lock();
        assert_eq!(log.entries[app.logs.list.selected()].message, "entry 500");
    }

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

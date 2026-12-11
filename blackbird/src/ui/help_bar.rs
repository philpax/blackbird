//! The help bar: the key bindings of the focused context, each clickable.
//!
//! The bar is built once per frame as part of the
//! [`FrameLayout`](super::frame_layout::FrameLayout), so the line that is drawn
//! and the click targets come from the same spans. A click dispatches the
//! entry's [`Action`] exactly as its key would.

use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

use crate::{
    app::App,
    keys::{self, Action, HelpEntry},
};

use super::ToColor;

/// The help bar's line and the click target of each entry.
#[derive(Debug, Clone, Default)]
pub(crate) struct HelpBar {
    /// The line drawn in the help bar.
    pub line: Line<'static>,
    /// The cells of each clickable key, with the action it dispatches.
    pub items: Vec<(Rect, Action)>,
}

/// Accumulates spans left to right, tracking the column of the next span by
/// display width so click targets line up with what is drawn.
struct Builder {
    spans: Vec<Span<'static>>,
    items: Vec<(Rect, Action)>,
    x: u16,
    y: u16,
    highlight: Style,
}

impl Builder {
    fn push(&mut self, text: String, style: Style, action: Option<Action>) {
        let width = u16::try_from(text.width()).unwrap_or(u16::MAX);
        if let Some(action) = action {
            self.items
                .push((Rect::new(self.x, self.y, width, 1), action));
        }
        self.x = self.x.saturating_add(width);
        self.spans.push(Span::styled(text, style));
    }

    /// An entry whose key and description are both one click target.
    fn entry(&mut self, key: &str, desc: &str, action: Action) {
        let key_start = self.x;
        self.push(key.to_string(), self.highlight, None);
        self.push(format!(":{desc} "), Style::default(), None);
        let width = self.x - key_start;
        self.items
            .push((Rect::new(key_start, self.y, width, 1), action));
    }
}

/// Builds the help bar for the focused context into `area`.
pub(crate) fn build(app: &App, area: Rect) -> HelpBar {
    let highlight = Style::default().fg(app
        .config
        .shared
        .style
        .library
        .track_name_playing()
        .to_color());
    let mut b = Builder {
        spans: Vec::new(),
        items: Vec::new(),
        x: area.x,
        y: area.y,
        highlight,
    };
    b.push(" ".to_string(), Style::default(), None);

    for entry in keys::help_entries(app.focus_key_context()) {
        // The queue panel can't be opened while the queue is a sidebar
        // component, so its binding is hidden.
        if app.sidebar.queue_enabled() && matches!(entry, HelpEntry::Single(Action::Queue)) {
            continue;
        }
        match *entry {
            HelpEntry::Single(action) => {
                if let Some((key, desc)) = action.help_label(&app.logic) {
                    b.entry(&key, &desc, action);
                }
            }
            HelpEntry::Custom(action, desc) => {
                if let Some((key, _)) = action.help_label(&app.logic) {
                    b.entry(&key, desc, action);
                }
            }
            HelpEntry::Pair(first, second, desc) => {
                match (first.help_label(&app.logic), second.help_label(&app.logic)) {
                    (Some((key_a, _)), Some((key_b, _))) => {
                        b.push(key_a.to_string(), highlight, Some(first));
                        b.push("/".to_string(), highlight, None);
                        b.push(key_b.to_string(), highlight, Some(second));
                        b.push(format!(":{desc} "), Style::default(), None);
                    }
                    // With only one of the pair available, it is shown as a
                    // single entry with its own description.
                    (Some((key, own_desc)), None) => b.entry(&key, &own_desc, first),
                    (None, Some((key, own_desc))) => b.entry(&key, &own_desc, second),
                    (None, None) => {}
                }
            }
        }
    }

    HelpBar {
        line: Line::from(b.spans),
        items: b.items,
    }
}

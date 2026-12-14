//! The help bar: the key bindings of the open modal layer or the focused
//! panel, each clickable.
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

/// The help bar's line and the click target of each entry.
#[derive(Debug, Clone, Default)]
pub(crate) struct HelpBar {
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
    let highlight = Style::default().fg(app.palette.colors.general.accent);
    let mut b = Builder {
        spans: Vec::new(),
        items: Vec::new(),
        x: area.x,
        y: area.y,
        highlight,
    };
    b.push(" ".to_string(), Style::default(), None);

    let context = app.key_context();
    let map = keys::key_map(context);
    let label = |action: Action| {
        let key = map.key_for(action)?;
        let desc = action.description(&app.logic)?;
        Some((key.label(), desc))
    };

    for entry in keys::help_entries(context) {
        match *entry {
            HelpEntry::Single(action) => {
                if let Some((key, desc)) = label(action) {
                    b.entry(&key, &desc, action);
                }
            }
            HelpEntry::Custom(action, desc) => {
                if let Some((key, _)) = label(action) {
                    b.entry(&key, desc, action);
                }
            }
            HelpEntry::Pair(first, second, desc) => match (label(first), label(second)) {
                (Some((key_a, desc_a)), Some((key_b, _))) => {
                    b.push(key_a.to_string(), highlight, Some(first));
                    b.push("/".to_string(), highlight, None);
                    b.push(key_b.to_string(), highlight, Some(second));
                    b.push(
                        format!(":{} ", desc.unwrap_or(&desc_a)),
                        Style::default(),
                        None,
                    );
                }
                (Some((key, own_desc)), None) => b.entry(&key, &own_desc, first),
                (None, Some((key, own_desc))) => b.entry(&key, &own_desc, second),
                (None, None) => {}
            },
        }
    }

    HelpBar {
        line: Line::from(b.spans),
        items: b.items,
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::{screen_text, test_app};

    /// The library's help bar is cut off at the terminal's width, and on a
    /// common one, it must reach the keys that open each panel.
    #[test]
    fn the_library_help_reaches_the_queue_key_at_120_columns() {
        let screen = screen_text(&test_app().render(120, 24));
        let bar = screen.lines().last().unwrap();
        assert!(bar.contains("u:queue"), "{bar}");
    }
}

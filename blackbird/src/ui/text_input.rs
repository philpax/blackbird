//! A single-line text field: the text typed so far, with the cursor after
//! it. The search query and the settings panel's typed fields are both one,
//! so they are edited by the same keys and drawn the same way.

use ratatui::{style::Style, text::Span};

use crate::keys::Action;

/// The cursor drawn after the text.
const CURSOR: &str = "\u{2588}";

/// A text field. See the module documentation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TextInput {
    text: String,
}

impl TextInput {
    /// A field holding `text`, as when editing starts from a current value.
    pub fn new(text: String) -> Self {
        Self { text }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn clear(&mut self) {
        self.text.clear();
    }

    /// Applies `action` if it edits text (typing a character, deleting the
    /// last one, or clearing the line), returning whether it did.
    pub fn edit(&mut self, action: Action) -> bool {
        match action {
            Action::Char(c) => self.text.push(c),
            Action::DeleteChar => {
                self.text.pop();
            }
            Action::ClearLine => self.text.clear(),
            _ => return false,
        }
        true
    }

    /// The text in `text`, followed by the cursor in `cursor`.
    pub fn spans(&self, text: Style, cursor: Style) -> [Span<'static>; 2] {
        [
            Span::styled(self.text.clone(), text),
            Span::styled(CURSOR, cursor),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_actions_edit_and_others_do_not() {
        let mut input = TextInput::default();
        for action in [Action::Char('a'), Action::Char('b'), Action::DeleteChar] {
            assert!(input.edit(action));
        }
        assert_eq!(input.text(), "a");
        assert!(!input.edit(Action::Select));
        assert!(input.edit(Action::ClearLine));
        assert_eq!(input.text(), "");
    }
}

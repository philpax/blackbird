//! The search panel: a query line over the matching tracks.

use blackbird_core::{self as bc, blackbird_state::TrackId};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::Block,
};

use crate::{app::FocusedPanel, input::Handled, keys::Action};

use super::{
    dim_message, framed_block,
    list_view::{ListLook, ListView},
    palette::Palette,
    text_input::TextInput,
    track_line::{RowSource, TrackRows},
    view::{ListBacked, ViewContext, ViewRequest},
};

/// The shortest query that is searched for, in characters.
const MIN_QUERY_CHARS: usize = 3;

#[derive(Default)]
pub struct SearchState {
    pub query: TextInput,
    pub results: Vec<TrackId>,
    pub list: ListView,
}

impl SearchState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.query.clear();
        self.results.clear();
        self.list.reset();
    }

    /// Whether the query is long enough to be searched for.
    fn query_is_searchable(&self) -> bool {
        self.query.text().chars().count() >= MIN_QUERY_CHARS
    }

    pub fn update(&mut self, logic: &bc::Logic) {
        if self.query_is_searchable() {
            self.results = logic.library().search(self.query.text());
        } else {
            self.results.clear();
        }
        self.list.reset();
    }

    /// Re-runs the search after the library changed, keeping the selected
    /// result selected if it is still among the results.
    pub fn refresh(&mut self, logic: &bc::Logic) {
        if !self.query_is_searchable() {
            return;
        }
        let selected = self.results.get(self.list.selected()).cloned();
        self.results = logic.library().search(self.query.text());
        match selected.and_then(|selected| self.results.iter().position(|id| *id == selected)) {
            Some(index) => self.list.select(index, self.results.len()),
            None => self.list.clamp_selection(self.results.len()),
        }
    }
}

impl ListBacked for SearchState {
    fn list(&self) -> &ListView {
        &self.list
    }

    fn list_mut(&mut self) -> &mut ListView {
        &mut self.list
    }

    fn len(&self, _cx: &ViewContext) -> usize {
        self.results.len()
    }

    /// Plays the result and closes search.
    fn activate(&mut self, cx: &mut ViewContext, index: usize) {
        if let Some(track_id) = self.results.get(index) {
            cx.logic.request_play_track(track_id, bc::PlayPick::Anchor);
            cx.requests.push(ViewRequest::Focus(FocusedPanel::Library));
        }
    }

    /// `GotoSelected` shows the selected result in the library and closes
    /// search; text edits the query.
    fn handle_other(&mut self, cx: &mut ViewContext, action: Action) -> Handled {
        match action {
            Action::GotoSelected => {
                if let Some(track_id) = self.results.get(self.list.selected()) {
                    cx.logic.set_scroll_target(track_id);
                    cx.requests.push(ViewRequest::Focus(FocusedPanel::Library));
                }
            }
            _ if self.query.edit(action) => self.update(cx.logic),
            _ => return Handled::No,
        }
        Handled::Yes
    }
}

/// Draws the search panel at `area`, with its results in `results` (see
/// [`results_rect`]).
pub fn draw(
    frame: &mut Frame,
    search: &mut SearchState,
    palette: &Palette,
    logic: &bc::Logic,
    mouse: Option<(u16, u16)>,
    area: Rect,
    results: Rect,
) {
    let colors = &palette.colors;
    frame.render_widget(framed_block(" Search ", colors.panels.border), area);
    let [query_line, _] = split(area);

    let highlight = Style::default().fg(colors.panels.search_highlight);
    let mut input = vec![Span::styled("> ", highlight)];
    input.extend(
        search
            .query
            .spans(Style::default().fg(colors.general.text), highlight),
    );
    frame.render_widget(Line::from(input), query_line);

    let hint = if search.query.text().is_empty() {
        Some("Type to search...".to_string())
    } else if !search.query_is_searchable() {
        Some(format!("Enter at least {MIN_QUERY_CHARS} characters..."))
    } else if search.results.is_empty() {
        Some("No results found.".to_string())
    } else {
        None
    };
    if let Some(hint) = hint {
        frame.render_widget(dim_message(hint, palette), results);
        return;
    }

    let library = logic.library();
    let rows = TrackRows {
        tracks: RowSource::Library(&search.results),
        current: None,
        library: &library,
        palette,
        title: |colors| colors.library.track_name,
    };
    search.list.draw(
        frame,
        results,
        search.results.len(),
        ListLook::new(palette, mouse, true),
        |row| rows.line(row),
    );
}

/// The query line and the results list of the search panel at `area`.
fn split(area: Rect) -> [Rect; 2] {
    let inner = Block::bordered().inner(area);
    Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner)
}

/// The results list of the search panel at `area`.
pub(crate) fn results_rect(area: Rect) -> Rect {
    split(area)[1]
}

#[cfg(test)]
mod tests {
    use blackbird_core::test_support::raw_library;

    use super::*;
    use crate::test_support::test_app;

    #[test]
    fn refresh_keeps_the_selected_result() {
        // Reborrowed, so that the app's fields can be borrowed separately.
        let mut test_app = test_app();
        let app = &mut *test_app;
        app.logic
            .replace_library(raw_library(&[("A", &["a1", "a2", "a3"])]));
        app.search.query = TextInput::new("track".into());
        app.search.update(&app.logic);
        app.search.list.select(2, app.search.results.len());
        assert_eq!(app.search.results[2], TrackId("a3".into()));

        // A track before the selected result is removed.
        app.logic
            .replace_library(raw_library(&[("A", &["a2", "a3"])]));
        app.search.refresh(&app.logic);
        assert_eq!(
            app.search.results,
            [TrackId("a2".into()), TrackId("a3".into())]
        );
        assert_eq!(app.search.list.selected(), 1);
    }

    #[test]
    fn the_minimum_query_counts_characters_not_bytes() {
        let mut search = SearchState::new();
        search.query = TextInput::new("ab".into());
        assert!(!search.query_is_searchable());
        // Two characters, though six bytes.
        search.query = TextInput::new("日本".into());
        assert!(!search.query_is_searchable());
        search.query = TextInput::new("日本語".into());
        assert!(search.query_is_searchable());
    }
}

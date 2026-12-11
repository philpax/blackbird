//! The search panel: a query line over the matching tracks.

use blackbird_client_shared::style as shared_style;
use blackbird_core::{self as bc, blackbird_state::TrackId};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

use crate::{
    app::{App, FocusedPanel},
    input::Handled,
    keys::Action,
};

use super::{
    ToColor,
    list_view::{ListView, TrackRows},
};

/// The shortest query that is searched for, in characters.
const MIN_QUERY_CHARS: usize = 3;

pub struct SearchState {
    pub query: String,
    pub results: Vec<TrackId>,
    pub list: ListView,
}

impl SearchState {
    pub fn new() -> Self {
        Self {
            query: String::new(),
            results: Vec::new(),
            list: ListView::new(),
        }
    }

    pub fn reset(&mut self) {
        self.query.clear();
        self.results.clear();
        self.list.reset();
    }

    /// Whether the query is long enough to be searched for.
    fn query_is_searchable(&self) -> bool {
        self.query.chars().count() >= MIN_QUERY_CHARS
    }

    pub fn update(&mut self, logic: &bc::Logic) {
        if self.query_is_searchable() {
            self.results = logic.library().search(&self.query);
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
        self.results = logic.library().search(&self.query);
        match selected.and_then(|selected| self.results.iter().position(|id| *id == selected)) {
            Some(index) => self.list.select(index, self.results.len()),
            None => self.list.clamp_selection(self.results.len()),
        }
    }

    /// The selected result.
    fn selected(&self) -> Option<&TrackId> {
        self.results.get(self.list.selected())
    }

    /// Edits the query. Returns `false` for actions that aren't edits.
    fn edit(&mut self, logic: &bc::Logic, action: Action) -> bool {
        match action {
            Action::DeleteChar => {
                self.query.pop();
            }
            Action::ClearLine => self.query.clear(),
            Action::Char(c) => self.query.push(c),
            _ => return false,
        }
        self.update(logic);
        true
    }
}

/// Handles `action` with search focused. `Select` plays the selected result
/// and `GotoSelected` shows it in the library; both close search.
pub(crate) fn handle_action(app: &mut App, action: Action) -> Handled {
    let selected = app.search.selected().cloned();
    match action {
        Action::Select => {
            if let Some(track_id) = selected {
                play(app, &track_id);
            }
        }
        Action::GotoSelected => {
            if let Some(track_id) = selected {
                app.logic.set_scroll_target(&track_id);
                app.set_focus(FocusedPanel::Library);
            }
        }
        Action::MoveUp | Action::MoveDown => {
            let len = app.search.results.len();
            app.search.list.navigate(action, len);
        }
        _ if app.search.edit(&app.logic, action) => {}
        _ => return Handled::No,
    }
    Handled::Yes
}

/// Plays `track_id` and closes search.
fn play(app: &mut App, track_id: &TrackId) {
    app.logic.request_play_track(track_id, bc::PlayPick::Anchor);
    app.set_focus(FocusedPanel::Library);
}

/// Handles the release of a press on the results: a click plays the result.
pub(crate) fn release(app: &mut App) {
    if let Some(track_id) = app
        .search
        .list
        .release()
        .and_then(|index| app.search.results.get(index))
        .cloned()
    {
        play(app, &track_id);
    }
}

/// Draws the search panel at `area`, with its results in `results` (see
/// [`results_rect`]).
pub fn draw(
    frame: &mut Frame,
    search: &mut SearchState,
    style: &shared_style::Style,
    logic: &bc::Logic,
    mouse: Option<(u16, u16)>,
    area: Rect,
    results: Rect,
) {
    let block = Block::default()
        .title(" Search ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(style.panels.border().to_color()));
    frame.render_widget(block, area);
    let [query_line, _] = split(area);

    let input = Paragraph::new(Line::from(vec![
        Span::styled("> ", Style::default().fg(style.panels.border().to_color())),
        Span::styled(
            &search.query,
            Style::default().fg(style.general.text().to_color()),
        ),
        Span::styled(
            "\u{2588}",
            Style::default().fg(style.panels.border().to_color()),
        ),
    ]));
    frame.render_widget(input, query_line);

    let hint = if search.query.is_empty() {
        Some("Type to search...")
    } else if !search.query_is_searchable() {
        Some("Enter at least 3 characters...")
    } else if search.results.is_empty() {
        Some("No results found.")
    } else {
        None
    };
    if let Some(hint) = hint {
        let hint = Paragraph::new(hint)
            .style(Style::default().fg(style.library.track_duration().to_color()));
        frame.render_widget(hint, results);
        return;
    }

    let library = logic.library();
    search.list.draw_tracks(
        frame,
        results,
        TrackRows {
            tracks: &search.results,
            current: None,
            library: &library,
            style,
        },
        mouse,
        true,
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
        app.search.query = "track".into();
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
        search.query = "ab".into();
        assert!(!search.query_is_searchable());
        // Two characters, though six bytes.
        search.query = "日本".into();
        assert!(!search.query_is_searchable());
        search.query = "日本語".into();
        assert!(search.query_is_searchable());
    }
}

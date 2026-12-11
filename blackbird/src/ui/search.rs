//! The search panel: a query line over the matching tracks.

use std::borrow::Cow;

use blackbird_core::{self as bc, blackbird_state::TrackId};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
};

use crate::{app::FocusedPanel, input::Handled, keys::Action};

use super::{
    dim_message,
    list_view::{ListLook, ListView},
    palette::Colors,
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
    fn title(&self, _cx: &ViewContext) -> Cow<'static, str> {
        " Search ".into()
    }

    fn border_color(&self, colors: &Colors) -> Color {
        colors.panels.border
    }

    /// Draws the results into `area`, with the query on the row above it
    /// (see [`results_area`]).
    fn draw(&mut self, frame: &mut Frame, cx: &mut ViewContext, area: Rect, focused: bool) {
        let colors = &cx.palette.colors;
        if area.y > 0 {
            let query_line = Rect {
                y: area.y - 1,
                height: 1,
                ..area
            };
            let highlight = Style::default().fg(colors.panels.search_highlight);
            let mut input = vec![Span::styled("> ", highlight)];
            input.extend(
                self.query
                    .spans(Style::default().fg(colors.general.text), highlight),
            );
            frame.render_widget(Line::from(input), query_line);
        }

        let hint = if self.query.text().is_empty() {
            Some("Type to search...".to_string())
        } else if !self.query_is_searchable() {
            Some(format!("Enter at least {MIN_QUERY_CHARS} characters..."))
        } else if self.results.is_empty() {
            Some("No results found.".to_string())
        } else {
            None
        };
        if let Some(hint) = hint {
            frame.render_widget(dim_message(hint, cx.palette), area);
            return;
        }

        let library = cx.logic.library();
        let rows = TrackRows {
            tracks: RowSource::Library(&self.results),
            current: None,
            library: &library,
            palette: cx.palette,
            title: |colors| colors.library.track_name,
        };
        self.list.draw(
            frame,
            area,
            self.results.len(),
            ListLook::new(cx.palette, cx.mouse, focused),
            |row| rows.line(row),
        );
    }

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

/// The results list of the search panel, given the inside of its frame:
/// everything below the query line.
pub(crate) fn results_area(inner: Rect) -> Rect {
    let query_rows = inner.height.min(1);
    Rect {
        y: inner.y + query_rows,
        height: inner.height - query_rows,
        ..inner
    }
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
        let mut search = SearchState {
            query: TextInput::new("ab".into()),
            ..Default::default()
        };
        assert!(!search.query_is_searchable());
        // Two characters, though six bytes.
        search.query = TextInput::new("日本".into());
        assert!(!search.query_is_searchable());
        search.query = TextInput::new("日本語".into());
        assert!(search.query_is_searchable());
    }
}

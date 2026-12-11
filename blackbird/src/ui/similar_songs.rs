//! The similar songs view: tracks like the playing one, as the server
//! suggests them. The suggestions need not be in the library.

use blackbird_core::{
    self as bc,
    blackbird_state::{Track, TrackId},
};
use ratatui::{Frame, layout::Rect, style::Color};

use super::{
    dim_message,
    list_view::{ListLook, ListView},
    palette::Colors,
    sidebar::SidebarView,
    track_line::{RowSource, TrackRows},
    view::{ListBacked, ViewContext},
};

/// What the view has for the playing track.
#[derive(Debug, Default)]
enum Results {
    /// Nothing has been fetched for the playing track.
    #[default]
    Idle,
    /// The similar songs to the track are being fetched.
    Loading(TrackId),
    /// The similar songs to the track, which may be none.
    Loaded {
        track_id: TrackId,
        tracks: Vec<Track>,
    },
}

/// The similar songs to the playing track.
#[derive(Debug, Default)]
pub(crate) struct SimilarSongsView {
    results: Results,
    list: ListView,
}

impl SimilarSongsView {
    pub fn new() -> Self {
        Self::default()
    }

    /// The track the results are for, or are being fetched for.
    pub fn track_id(&self) -> Option<&TrackId> {
        match &self.results {
            Results::Idle => None,
            Results::Loading(track_id) | Results::Loaded { track_id, .. } => Some(track_id),
        }
    }

    /// Marks a fetch for `track_id` as in flight.
    pub fn on_fetch_started(&mut self, track_id: &TrackId) {
        self.results = Results::Loading(track_id.clone());
        self.list.reset();
    }

    /// Takes the results of a fetch, if they are for the track being
    /// fetched for; a stale response for an earlier track is ignored.
    pub fn on_loaded(&mut self, data: &bc::SimilarSongsData) {
        if !matches!(&self.results, Results::Loading(track_id) if *track_id == data.track_id) {
            return;
        }
        self.results = Results::Loaded {
            track_id: data.track_id.clone(),
            tracks: data.similar.clone(),
        };
        self.list.reset();
    }

    fn tracks(&self) -> &[Track] {
        match &self.results {
            Results::Loaded { tracks, .. } => tracks,
            Results::Idle | Results::Loading(_) => &[],
        }
    }
}

impl ListBacked for SimilarSongsView {
    fn list(&self) -> &ListView {
        &self.list
    }

    fn list_mut(&mut self) -> &mut ListView {
        &mut self.list
    }

    fn len(&self, _cx: &ViewContext) -> usize {
        self.tracks().len()
    }

    /// Plays result `index`, a fresh pick from outside the queue, so it
    /// re-anchors the queue.
    fn activate(&mut self, cx: &mut ViewContext, index: usize) {
        if let Some(track) = self.tracks().get(index) {
            cx.logic.request_play_track(&track.id, bc::PlayPick::Anchor);
        }
    }
}

impl SidebarView for SimilarSongsView {
    fn title(&self) -> &'static str {
        " Similar songs "
    }

    fn border_color(&self, colors: &Colors) -> Color {
        colors.sidebar.similar_border
    }

    fn draw(&mut self, frame: &mut Frame, cx: &ViewContext, area: Rect, focused: bool) {
        let message = match &self.results {
            Results::Idle => Some("No track is playing."),
            Results::Loading(_) => Some("Loading similar songs..."),
            Results::Loaded { tracks, .. } if tracks.is_empty() => {
                Some("No similar songs available for this track.")
            }
            Results::Loaded { .. } => None,
        };
        if let Some(message) = message {
            frame.render_widget(dim_message(message, cx.palette), area);
            return;
        }
        let library = cx.logic.library();
        let tracks = match &self.results {
            Results::Loaded { tracks, .. } => tracks.as_slice(),
            Results::Idle | Results::Loading(_) => &[],
        };
        let rows = TrackRows {
            tracks: RowSource::Fetched(tracks),
            current: None,
            library: &library,
            palette: cx.palette,
            title: |colors| colors.sidebar.similar_text,
        };
        let len = tracks.len();
        self.list.draw(
            frame,
            area,
            len,
            ListLook::new(cx.palette, cx.mouse, focused),
            |row| rows.line(row),
        );
    }

    fn on_track_started(&mut self, _cx: &ViewContext) {
        self.results = Results::Idle;
        self.list.reset();
    }
}

#[cfg(test)]
mod tests {
    use blackbird_core::test_support::track;
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::test_support::test_app;

    fn data(track_id: &str, similar: &[&str]) -> bc::SimilarSongsData {
        bc::SimilarSongsData {
            track_id: TrackId(track_id.into()),
            similar: similar.iter().map(|id| track(id)).collect(),
        }
    }

    #[test]
    fn similar_songs_are_kept_until_the_next_track() {
        let app = test_app();
        let cx = app.view_context();
        let mut view = SimilarSongsView::new();
        view.on_fetch_started(&TrackId("current".into()));
        assert!(matches!(view.results, Results::Loading(_)));
        // A response for an earlier track is ignored.
        view.on_loaded(&data("earlier", &["a", "b"]));
        assert!(matches!(view.results, Results::Loading(_)));
        view.on_loaded(&data("current", &["a"]));
        assert_eq!(view.track_id(), Some(&TrackId("current".into())));
        assert_eq!(view.tracks().len(), 1);

        view.on_track_started(&cx);
        assert_eq!(view.track_id(), None);
        assert!(view.tracks().is_empty());
    }

    /// Suggestions the library doesn't have are drawn with their own
    /// details, not their IDs.
    #[test]
    fn suggestions_outside_the_library_are_drawn() {
        let app = test_app();
        let cx = app.view_context();
        let mut view = SimilarSongsView::new();
        view.on_fetch_started(&TrackId("current".into()));
        view.on_loaded(&data("current", &["elsewhere"]));

        let mut terminal = Terminal::new(TestBackend::new(40, 3)).unwrap();
        terminal
            .draw(|frame| view.draw(frame, &cx, frame.area(), false))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("Track elsewhere"), "{screen}");
        assert!(!screen.contains("[elsewhere]"), "{screen}");
    }
}

//! The similar songs view: tracks like the playing one, as the server
//! suggests them. The suggestions need not be in the library.

use std::borrow::Cow;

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

/// What the view has fetched.
#[derive(Debug, Default)]
enum Results {
    /// Nothing has been fetched since the last track started.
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

impl Results {
    /// The tracks fetched, if any.
    fn tracks(&self) -> &[Track] {
        match self {
            Results::Loaded { tracks, .. } => tracks,
            Results::Idle | Results::Loading(_) => &[],
        }
    }
}

/// The similar songs to the playing track.
#[derive(Debug, Default)]
pub(crate) struct SimilarSongsView {
    results: Results,
    list: ListView,
}

impl SimilarSongsView {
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
}

impl ListBacked for SimilarSongsView {
    fn title(&self, _cx: &ViewContext) -> Cow<'static, str> {
        " Similar songs ".into()
    }

    fn border_color(&self, colors: &Colors) -> Color {
        colors.sidebar.similar_border
    }

    /// Draws the results for the playing track. Results for another track
    /// are never drawn: until the playing track's are fetched, it shows as
    /// loading.
    fn draw(&mut self, frame: &mut Frame, cx: &mut ViewContext, area: Rect, focused: bool) {
        let playing = cx.logic.get_playing_track_id();
        let message = match (&self.results, &playing) {
            (_, None) => Some("No track is playing."),
            (Results::Loaded { track_id, tracks }, Some(playing)) if track_id == playing => tracks
                .is_empty()
                .then_some("No similar songs available for this track."),
            _ => Some("Loading similar songs..."),
        };
        if let Some(message) = message {
            frame.render_widget(dim_message(message, cx.palette), area);
            return;
        }
        let library = cx.logic.library();
        let tracks = self.results.tracks();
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

    fn list(&self) -> &ListView {
        &self.list
    }

    fn list_mut(&mut self) -> &mut ListView {
        &mut self.list
    }

    fn len(&self, _cx: &ViewContext) -> usize {
        self.results.tracks().len()
    }

    /// Plays result `index`, a fresh pick from outside the queue, so it
    /// re-anchors the queue.
    fn activate(&mut self, cx: &mut ViewContext, index: usize) {
        if let Some(track) = self.results.tracks().get(index) {
            cx.logic.request_play_track(&track.id, bc::PlayPick::Anchor);
        }
    }
}

impl SidebarView for SimilarSongsView {
    fn on_track_started(&mut self, _logic: &bc::Logic) {
        self.results = Results::Idle;
        self.list.reset();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use blackbird_client_shared::config::SidebarComponent;
    use blackbird_core::test_support::track;

    use super::*;
    use crate::test_support::{TestApp, screen_text, test_app};

    fn data(track_id: &str, similar: &[&str]) -> bc::SimilarSongsData {
        bc::SimilarSongsData {
            track_id: TrackId(track_id.into()),
            similar: similar.iter().map(|id| track(id)).collect(),
        }
    }

    /// An app playing "current", with a wide sidebar of the similar songs
    /// alone.
    fn app_showing_similar_songs() -> TestApp {
        let mut app = test_app();
        app.logic
            .set_playing(TrackId("current".into()), Duration::ZERO);
        let sidebar = app.config.sidebar_mut();
        sidebar.enabled = true;
        sidebar.set_components(vec![SidebarComponent::SimilarSongs]);
        app.config.layout_mut().sidebar_width = 60;
        app
    }

    fn screen(app: &mut TestApp) -> String {
        screen_text(&app.render(120, 20))
    }

    /// The results of a fetch are drawn only if they are for the track
    /// fetched for, and are dropped when the next track starts.
    #[test]
    fn similar_songs_are_kept_until_the_next_track() {
        const LOADING: &str = "Loading similar songs...";
        let mut app = app_showing_similar_songs();
        let current = TrackId("current".into());
        app.sidebar.similar_songs.on_fetch_started(&current);
        assert!(screen(&mut app).contains(LOADING));

        app.sidebar
            .similar_songs
            .on_loaded(&data("earlier", &["stale"]));
        assert_eq!(app.sidebar.similar_songs.track_id(), Some(&current));
        let shown = screen(&mut app);
        assert!(shown.contains(LOADING), "{shown}");
        assert!(!shown.contains("Track stale"), "{shown}");

        app.sidebar
            .similar_songs
            .on_loaded(&data("current", &["a"]));
        let shown = screen(&mut app);
        assert!(shown.contains("Track a"), "{shown}");

        let inner = &mut *app;
        inner.sidebar.similar_songs.on_track_started(&inner.logic);
        let shown = screen(&mut app);
        assert!(shown.contains(LOADING), "{shown}");
        assert!(!shown.contains("Track a"), "{shown}");
    }

    /// Suggestions the library doesn't have are drawn with their own
    /// details, not their IDs.
    #[test]
    fn suggestions_outside_the_library_are_drawn() {
        let mut app = app_showing_similar_songs();
        app.sidebar
            .similar_songs
            .on_fetch_started(&TrackId("current".into()));
        app.sidebar
            .similar_songs
            .on_loaded(&data("current", &["elsewhere"]));

        let screen = screen(&mut app);
        assert!(screen.contains("Track elsewhere"), "{screen}");
        assert!(!screen.contains("[elsewhere]"), "{screen}");
    }
}

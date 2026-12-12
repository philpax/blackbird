//! The similar songs view: tracks like the playing one, as the server
//! suggests them. The suggestions need not be in the library.

use std::borrow::Cow;

use blackbird_client_shared::per_track::{ForTrack, PerTrack};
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

/// The similar songs to the playing track.
#[derive(Debug, Default)]
pub(crate) struct SimilarSongsView {
    results: PerTrack<Vec<Track>>,
    list: ListView,
}

impl SimilarSongsView {
    /// Returns whether the similar songs to `playing` should be fetched; see
    /// [`PerTrack::wants_fetch`].
    pub fn wants_fetch(&mut self, playing: &TrackId) -> bool {
        let wants = self.results.wants_fetch(playing);
        if wants {
            self.list.reset();
        }
        wants
    }

    /// The track the results are for, or are being fetched for.
    #[cfg(test)]
    pub fn track_id(&self) -> Option<&TrackId> {
        self.results.track_id()
    }

    /// Takes the results of a fetch, if they are for the track being
    /// fetched for; a stale response for an earlier track is ignored.
    pub fn on_loaded(&mut self, data: &bc::SimilarSongsData) {
        if self.results.on_loaded(&data.track_id, data.similar.clone()) {
            self.list.reset();
        }
    }

    /// The results for the playing track, empty until they are fetched.
    fn tracks<'a>(&'a self, logic: &bc::Logic) -> &'a [Track] {
        match self.results.get(logic.get_playing_track_id().as_ref()) {
            ForTrack::Loaded(tracks) => tracks,
            ForTrack::Loading | ForTrack::NoTrack => &[],
        }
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
        let tracks = match self.results.get(cx.logic.get_playing_track_id().as_ref()) {
            ForTrack::Loaded(tracks) if !tracks.is_empty() => tracks,
            shown => {
                let message = match shown {
                    ForTrack::Loaded(_) => "No similar songs available for this track.",
                    ForTrack::Loading => "Loading similar songs...",
                    ForTrack::NoTrack => "No track is playing.",
                };
                frame.render_widget(dim_message(message, cx.palette), area);
                return;
            }
        };
        let library = cx.logic.library();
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

    fn len(&self, cx: &ViewContext) -> usize {
        self.tracks(cx.logic).len()
    }

    /// Plays result `index`, a fresh pick from outside the queue, so it
    /// re-anchors the queue.
    fn activate(&mut self, cx: &mut ViewContext, index: usize) {
        if let Some(track) = self.tracks(cx.logic).get(index) {
            cx.logic.request_play_track(&track.id, bc::PlayPick::Anchor);
        }
    }
}

impl SidebarView for SimilarSongsView {
    /// Resets the list; the results are kept, so a track that starts again
    /// isn't fetched again.
    fn start_afresh(&mut self, _logic: &bc::Logic) {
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

    /// The results of a fetch are drawn only if they are for the playing
    /// track; a track starting again keeps them.
    #[test]
    fn similar_songs_are_shown_only_for_the_playing_track() {
        const LOADING: &str = "Loading similar songs...";
        let mut app = app_showing_similar_songs();
        let current = TrackId("current".into());
        assert!(app.sidebar.similar_songs.wants_fetch(&current));
        assert!(screen(&mut app).contains(LOADING));

        app.sidebar
            .similar_songs
            .on_loaded(&data("earlier", &["stale"]));
        let shown = screen(&mut app);
        assert!(shown.contains(LOADING), "{shown}");
        assert!(!shown.contains("Track stale"), "{shown}");

        app.sidebar
            .similar_songs
            .on_loaded(&data("current", &["a"]));
        assert!(screen(&mut app).contains("Track a"));

        let inner = &mut *app;
        inner.sidebar.similar_songs.start_afresh(&inner.logic);
        assert!(!app.sidebar.similar_songs.wants_fetch(&current));
        assert!(screen(&mut app).contains("Track a"));

        app.logic
            .set_playing(TrackId("next".into()), Duration::ZERO);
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
            .wants_fetch(&TrackId("current".into()));
        app.sidebar
            .similar_songs
            .on_loaded(&data("current", &["elsewhere"]));

        let screen = screen(&mut app);
        assert!(screen.contains("Track elsewhere"), "{screen}");
        assert!(!screen.contains("[elsewhere]"), "{screen}");
    }
}

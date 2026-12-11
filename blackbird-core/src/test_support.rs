//! Test helpers for building a [`Logic`] and the domain data it works on, for
//! tests in this crate and, with the `test-support` feature, in dependent
//! crates.

use std::sync::mpsc::{Receiver, channel};

pub use blackbird_state::test_support::*;
use blackbird_state::{RawLibrary, TrackId};

use crate::{
    AppStateError, AudioSettings, CoverArt, Logic, LogicArgs, LyricsData, PlaybackMode,
    ServerSettings, SimilarSongsData, SortOrder,
};

/// The receiving ends of the channels a [`Logic`](crate::Logic) built from
/// [`LogicArgs::for_test`] delivers to.
pub struct LogicReceivers {
    pub cover_art_loaded_rx: Receiver<CoverArt>,
    pub lyrics_loaded_rx: Receiver<LyricsData>,
    pub similar_songs_loaded_rx: Receiver<SimilarSongsData>,
    pub library_populated_rx: Receiver<()>,
    pub track_updated_rx: Receiver<()>,
    pub error_rx: Receiver<AppStateError>,
}

impl LogicArgs {
    /// Arguments for a logic that talks to the server at `base_url`, with
    /// default settings, no library cache, and no playback to restore. The
    /// receivers for its channels are returned alongside; dropping one makes
    /// the logic's sends on that channel fail, as they would once a client
    /// stops listening.
    pub fn for_test(base_url: &str) -> (Self, LogicReceivers) {
        let (cover_art_loaded_tx, cover_art_loaded_rx) = channel();
        let (lyrics_loaded_tx, lyrics_loaded_rx) = channel();
        let (similar_songs_loaded_tx, similar_songs_loaded_rx) = channel();
        let (library_populated_tx, library_populated_rx) = channel();
        let (track_updated_tx, track_updated_rx) = channel();
        let (error_tx, error_rx) = channel();
        let args = LogicArgs {
            server: ServerSettings {
                base_url: base_url.to_string(),
                username: "user".to_string(),
                password: "password".to_string(),
                transcode: false,
            },
            audio: AudioSettings::default(),
            sort_order: SortOrder::default(),
            playback_mode: PlaybackMode::default(),
            last_playback: None,
            library_cache_dir: None,
            cover_art_loaded_tx,
            lyrics_loaded_tx,
            similar_songs_loaded_tx,
            library_populated_tx,
            track_updated_tx,
            error_tx,
        };
        let receivers = LogicReceivers {
            cover_art_loaded_rx,
            lyrics_loaded_rx,
            similar_songs_loaded_rx,
            library_populated_rx,
            track_updated_rx,
            error_rx,
        };
        (args, receivers)
    }
}

/// Setters for tests that need the logic in a particular state.
impl Logic {
    /// Marks the library loaded (or not), whatever it holds.
    pub fn set_has_loaded_all_tracks(&self, loaded: bool) {
        self.write_state().library.set_has_loaded_all_tracks(loaded);
    }

    /// Replaces the library with `raw`.
    pub fn replace_library(&self, raw: RawLibrary) {
        let mut st = self.write_state();
        let sort_order = st.sort_order;
        st.library.replace(raw.build(), sort_order, None);
    }

    /// Replaces the queue's ordering and position.
    pub fn set_queue_order(&self, tracks: Vec<TrackId>, current_index: usize) {
        self.write_state().queue.set_order(tracks, current_index);
    }
}

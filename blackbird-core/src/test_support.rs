//! Test helpers for building a [`Logic`] and the domain data it works on, for
//! tests in this crate and, with the `test-support` feature, in dependent
//! crates.

use std::sync::mpsc::{Receiver, channel};

pub use blackbird_state::test_support::*;

use crate::{
    AudioSettings, CoverArt, LogicArgs, LyricsData, PlaybackMode, ServerSettings, SimilarSongsData,
    SortOrder,
};

/// The receiving ends of the channels a [`Logic`](crate::Logic) built from
/// [`LogicArgs::for_test`] delivers to.
pub struct LogicReceivers {
    pub cover_art_loaded_rx: Receiver<CoverArt>,
    pub lyrics_loaded_rx: Receiver<LyricsData>,
    pub similar_songs_loaded_rx: Receiver<SimilarSongsData>,
    pub library_populated_rx: Receiver<()>,
    pub track_updated_rx: Receiver<()>,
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
        };
        let receivers = LogicReceivers {
            cover_art_loaded_rx,
            lyrics_loaded_rx,
            similar_songs_loaded_rx,
            library_populated_rx,
            track_updated_rx,
        };
        (args, receivers)
    }
}

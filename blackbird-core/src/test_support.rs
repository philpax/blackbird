//! Test helpers for building a [`Logic`] and the domain data it works on, for
//! tests in this crate and, with the `test-support` feature, in dependent
//! crates.

use std::time::{Duration, Instant};

pub use blackbird_state::test_support::*;
use blackbird_state::{RawLibrary, TrackId};

use crate::{AudioSettings, Logic, LogicArgs, PlaybackMode, Server, SortOrder, TrackAndPosition};

impl LogicArgs {
    /// Arguments for a logic that talks to the server at `base_url`, with
    /// default settings, no library cache, and no playback to restore.
    pub fn for_test(base_url: &str) -> Self {
        LogicArgs {
            server: Server {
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
        }
    }
}

/// Setters for tests that need the logic in a particular state.
impl Logic {
    /// Marks the library loaded (or not), whatever it holds.
    pub fn set_library_loaded(&self, loaded: bool) {
        self.write_state().library.set_loaded(loaded);
    }

    /// Replaces the library with `raw`.
    pub fn replace_library(&self, raw: RawLibrary) {
        self.write_state().library.replace(raw.build(), None);
    }

    /// Marks a requested play as pending since `since`, or nothing as
    /// pending.
    pub fn set_play_pending_since(&self, since: Option<Instant>) {
        self.write_state().queue.set_play_pending_since(since);
    }

    /// Makes `track_id` the playing track, at `position`, as the playback
    /// thread reports it.
    pub fn set_playing(&self, track_id: TrackId, position: Duration) {
        self.write_state().current_track_and_position =
            Some(TrackAndPosition { track_id, position });
    }

    /// Replaces the queue's ordering and position.
    pub fn set_queue_order(&self, tracks: Vec<TrackId>, current_index: usize) {
        self.write_state().queue.set_order(tracks, current_index);
    }
}

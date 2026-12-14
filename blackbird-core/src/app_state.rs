//! The state shared between the logic and its tasks.
use blackbird_state::TrackId;

use crate::{
    Library, PlaybackState,
    audio::AudioSettings,
    queue::QueueState,
    scrobble::ScrobbleState,
    types::{PlaybackMode, SortOrder, TrackAndPosition},
};

/// The settings, library, queue, and playback, shared with the logic's tasks
/// behind a lock. Frontends read it through the accessors on
/// [`Logic`](crate::Logic). What belongs to the connection to a server lives
/// in its [`Session`](crate::session::Session) instead.
pub(crate) struct AppState {
    pub library: Library,

    pub current_track_and_position: Option<TrackAndPosition>,
    /// The track the frontend's library view should scroll to; see
    /// [`Logic::scroll_target`](crate::Logic::scroll_target).
    pub scroll_target: Option<TrackId>,
    pub playback_state: PlaybackState,
    pub playback_mode: PlaybackMode,
    pub queue: QueueState,
    pub audio: AudioSettings,

    pub scrobble_state: ScrobbleState,
}

#[cfg(test)]
impl Default for AppState {
    fn default() -> Self {
        Self::new(
            AudioSettings::default(),
            SortOrder::default(),
            PlaybackMode::default(),
        )
    }
}

impl AppState {
    /// The state before anything has been loaded from a server, with the
    /// given settings. Used both at startup and when the server changes, so
    /// that nothing from the previous server survives a switch.
    pub(crate) fn new(
        audio: AudioSettings,
        sort_order: SortOrder,
        playback_mode: PlaybackMode,
    ) -> Self {
        Self {
            library: Library::new(sort_order),
            current_track_and_position: None,
            scroll_target: None,
            playback_state: PlaybackState::Stopped,
            playback_mode,
            queue: QueueState::new(),
            audio,
            scrobble_state: ScrobbleState::default(),
        }
    }

    /// The same settings, with everything loaded from the server dropped.
    pub(crate) fn for_new_server(&self) -> Self {
        Self::new(self.audio, self.library.sort_order(), self.playback_mode)
    }
}

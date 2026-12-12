//! The state shared between the logic and its tasks, and the user-facing
//! settings it holds (the sort order and the playback mode).
use std::time::Duration;

use blackbird_state::TrackId;
use serde::{Deserialize, Serialize};

use crate::{
    Library, PlaybackState, audio::AudioSettings, queue::QueueState, scrobble::ScrobbleState,
};

/// The sort order for displaying albums in the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SortOrder {
    /// Sort albums alphabetically by artist name.
    #[default]
    Alphabetical,
    /// Sort albums by year, newest first.
    NewestFirst,
    /// Sort albums by when they were added to the library, most recent first.
    RecentlyAdded,
    /// Sort albums by average playcount per listened track, most played first.
    MostPlayed,
}

impl SortOrder {
    /// All sort orders in cycle order.
    pub const ALL: [SortOrder; 4] = [
        SortOrder::Alphabetical,
        SortOrder::NewestFirst,
        SortOrder::RecentlyAdded,
        SortOrder::MostPlayed,
    ];

    /// Returns a short human-readable label for the sort order.
    pub fn as_str(&self) -> &'static str {
        match self {
            SortOrder::Alphabetical => "a-z",
            SortOrder::NewestFirst => "newest",
            SortOrder::RecentlyAdded => "recent",
            SortOrder::MostPlayed => "most played",
        }
    }
}

impl std::fmt::Display for SortOrder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// The playback mode for the player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PlaybackMode {
    /// Plays tracks sequentially.
    #[default]
    Sequential,
    /// Repeats the current track.
    RepeatOne,
    /// Repeats the current group.
    GroupRepeat,
    /// Shuffles all tracks.
    Shuffle,
    /// Shuffles only liked tracks.
    LikedShuffle,
    /// Shuffles groups and plays them in order.
    GroupShuffle,
    /// Shuffles groups with liked tracks and plays them in order.
    LikedGroupShuffle,
}

impl PlaybackMode {
    /// All playback modes in cycle order.
    pub const ALL: [PlaybackMode; 7] = [
        PlaybackMode::Sequential,
        PlaybackMode::RepeatOne,
        PlaybackMode::GroupRepeat,
        PlaybackMode::Shuffle,
        PlaybackMode::LikedShuffle,
        PlaybackMode::GroupShuffle,
        PlaybackMode::LikedGroupShuffle,
    ];

    /// Returns whether the queue for this mode depends on which tracks and
    /// albums are starred, so that it must be rebuilt when that changes.
    pub fn depends_on_starred(&self) -> bool {
        matches!(
            self,
            PlaybackMode::LikedShuffle | PlaybackMode::LikedGroupShuffle
        )
    }

    /// Returns whether the queue has a meaningful group structure that
    /// supports skipping between groups (albums). This includes sequential
    /// mode (which follows the library's album ordering) and all group modes.
    pub fn has_group_structure(&self) -> bool {
        matches!(
            self,
            PlaybackMode::Sequential
                | PlaybackMode::GroupRepeat
                | PlaybackMode::GroupShuffle
                | PlaybackMode::LikedGroupShuffle
        )
    }

    /// Returns a human-readable name for the mode.
    pub fn as_str(&self) -> &'static str {
        match self {
            PlaybackMode::Sequential => "sequential",
            PlaybackMode::RepeatOne => "repeat one",
            PlaybackMode::GroupRepeat => "group repeat",
            PlaybackMode::Shuffle => "shuffle",
            PlaybackMode::LikedShuffle => "liked shuffle",
            PlaybackMode::GroupShuffle => "group shuffle",
            PlaybackMode::LikedGroupShuffle => "liked group shuffle",
        }
    }
}

impl std::fmt::Display for PlaybackMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackAndPosition {
    pub track_id: TrackId,
    pub position: Duration,
}

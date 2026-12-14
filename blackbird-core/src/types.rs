//! The plain types that the rest of the crate, and its frontends, share: the
//! sort order, the playback mode, and a track with a position in it. They
//! depend on nothing else in the crate.
use std::time::Duration;

use blackbird_state::TrackId;
use serde::{Deserialize, Serialize};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackAndPosition {
    pub track_id: TrackId,
    pub position: Duration,
}

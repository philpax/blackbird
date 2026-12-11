use std::time::Duration;

use blackbird_state::{AlbumId, CoverArtId, TrackId};
use serde::{Deserialize, Serialize};

use crate::{
    Library, PlaybackState, TrackDisplayDetails, audio::AudioSettings, bs::OpenSubsonicExtension,
    queue::QueueState,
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

    /// Returns whether this mode organizes playback by groups (albums).
    pub fn is_group_mode(&self) -> bool {
        matches!(
            self,
            PlaybackMode::GroupRepeat
                | PlaybackMode::GroupShuffle
                | PlaybackMode::LikedGroupShuffle
        )
    }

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

pub struct AppState {
    pub library: Library,

    pub current_track_and_position: Option<TrackAndPosition>,
    pub started_loading_track: Option<std::time::Instant>,
    // bit ugly but cbf plumbing it better
    pub last_requested_track_for_ui_scroll: Option<TrackId>,
    pub playback_state: PlaybackState,
    pub playback_mode: PlaybackMode,
    pub sort_order: SortOrder,
    pub queue: QueueState,
    pub audio: AudioSettings,

    pub(crate) scrobble_state: ScrobbleState,

    pub error: Option<AppStateError>,

    /// The OpenSubsonic extensions advertised by the server, fetched at
    /// library load/reload. Empty for servers that don't support the
    /// `getOpenSubsonicExtensions` endpoint.
    pub open_subsonic_extensions: Vec<OpenSubsonicExtension>,

    /// Why the server couldn't be reached, if it couldn't. The library may
    /// still be shown from the cache, but tracks can't be played.
    pub server_unreachable: Option<String>,
}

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
            library: Library::default(),
            current_track_and_position: None,
            started_loading_track: None,
            last_requested_track_for_ui_scroll: None,
            playback_state: PlaybackState::Stopped,
            playback_mode,
            sort_order,
            queue: QueueState::new(),
            audio,
            scrobble_state: ScrobbleState::default(),
            error: None,
            open_subsonic_extensions: Vec::new(),
            server_unreachable: None,
        }
    }

    /// The same settings, with everything loaded from the server dropped.
    pub(crate) fn for_new_server(&self) -> Self {
        Self::new(self.audio, self.sort_order, self.playback_mode)
    }
}

/// Tracks scrobbling state for the currently playing track.
#[derive(Debug, Default, Clone)]
pub(crate) struct ScrobbleState {
    /// The track we're tracking scrobble state for
    pub track_id: Option<TrackId>,
    /// Whether we've already scrobbled this track in the current listening session
    pub has_scrobbled: bool,
    /// Total accumulated listening time for this track (handles pauses and seeks)
    pub accumulated_listening_time: Duration,
    /// The last position we observed (to detect seeks backward)
    pub last_position: Duration,
}

impl ScrobbleState {
    /// The start of a new listening session of `track_id`.
    pub fn for_track(track_id: TrackId) -> Self {
        Self {
            track_id: Some(track_id),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppStateError {
    InitialFetchFailed {
        error: String,
    },
    /// The library was shown from the cache, but re-fetching it from the
    /// server failed, so it may be out of date.
    LibraryRefreshFailed {
        error: String,
    },
    /// A track couldn't be played because the server is unreachable.
    PlaybackUnavailable {
        error: String,
    },
    CoverArtFetchFailed {
        cover_art_id: CoverArtId,
        error: String,
    },
    LoadTrackFailed {
        track_id: TrackId,
        error: String,
    },
    DecodeTrackFailed {
        track_id: TrackId,
        error: String,
    },
    StarTrackFailed {
        track_id: TrackId,
        error: String,
    },
    UnstarTrackFailed {
        track_id: TrackId,
        error: String,
    },
    StarAlbumFailed {
        album_id: AlbumId,
        error: String,
    },
    UnstarAlbumFailed {
        album_id: AlbumId,
        error: String,
    },
    SimilarSongsFetchFailed {
        track_id: TrackId,
        error: String,
    },
    OpenSubsonicExtensionsFetchFailed {
        error: String,
    },
    /// Audio can't be played on this machine, either because no audio
    /// device could be opened or because audio support wasn't compiled in.
    AudioUnavailable {
        error: String,
    },
}
impl AppStateError {
    /// Whether this error is a similar-songs or OpenSubsonic-extensions fetch
    /// failure. Used to clear only those variants (e.g. on a new track start)
    /// without clobbering unrelated errors in the single error slot.
    pub fn is_similar_related(&self) -> bool {
        matches!(
            self,
            AppStateError::SimilarSongsFetchFailed { .. }
                | AppStateError::OpenSubsonicExtensionsFetchFailed { .. }
        )
    }

    /// Should be paired with [`Self::display_message`]
    pub fn display_name(&self) -> &'static str {
        match self {
            AppStateError::InitialFetchFailed { .. } => "Failed to complete initial data fetch",
            AppStateError::LibraryRefreshFailed { .. } => "Failed to refresh library",
            AppStateError::PlaybackUnavailable { .. } => "Failed to play track",
            AppStateError::CoverArtFetchFailed { .. } => "Failed to fetch cover art",
            AppStateError::LoadTrackFailed { .. } => "Failed to load track",
            AppStateError::DecodeTrackFailed { .. } => "Failed to decode track",
            AppStateError::StarTrackFailed { .. } => "Failed to star track",
            AppStateError::UnstarTrackFailed { .. } => "Failed to unstar track",
            AppStateError::StarAlbumFailed { .. } => "Failed to star album",
            AppStateError::UnstarAlbumFailed { .. } => "Failed to unstar album",
            AppStateError::SimilarSongsFetchFailed { .. } => "Failed to fetch similar songs",
            AppStateError::OpenSubsonicExtensionsFetchFailed { .. } => {
                "Failed to fetch OpenSubsonic extensions"
            }
            AppStateError::AudioUnavailable { .. } => "Failed to play audio",
        }
    }

    /// Should be paired with [`Self::display_name`]
    pub fn display_message(&self, state: &AppState) -> String {
        match self {
            AppStateError::InitialFetchFailed { error } => error.clone(),
            AppStateError::LibraryRefreshFailed { error } => {
                format!("Showing the cached library, which may be out of date: {error}")
            }
            AppStateError::PlaybackUnavailable { error } => {
                format!("The server is unreachable: {error}")
            }
            AppStateError::CoverArtFetchFailed {
                cover_art_id,
                error,
            } => format!("Cover art failed to load: {cover_art_id}: {error}"),
            AppStateError::LoadTrackFailed { track_id, error } => {
                format!(
                    "Track `{}` failed to load: {error}",
                    TrackDisplayDetails::string_report_without_time(track_id, state)
                )
            }
            AppStateError::DecodeTrackFailed { track_id, error } => {
                format!(
                    "Track `{}` failed to decode: {error}",
                    TrackDisplayDetails::string_report_without_time(track_id, state)
                )
            }
            AppStateError::StarTrackFailed { track_id, error } => {
                format!(
                    "Failed to star track `{}`: {error}",
                    TrackDisplayDetails::string_report_without_time(track_id, state)
                )
            }
            AppStateError::UnstarTrackFailed { track_id, error } => {
                format!(
                    "Failed to unstar track `{}`: {error}",
                    TrackDisplayDetails::string_report_without_time(track_id, state)
                )
            }
            AppStateError::StarAlbumFailed { album_id, error } => {
                format!("Failed to star album `{}`: {error}", album_id,)
            }
            AppStateError::UnstarAlbumFailed { album_id, error } => {
                format!("Failed to unstar album `{}`: {error}", album_id,)
            }
            AppStateError::SimilarSongsFetchFailed { track_id, error } => {
                format!(
                    "Failed to fetch similar songs for track `{}`: {error}",
                    TrackDisplayDetails::string_report_without_time(track_id, state)
                )
            }
            AppStateError::OpenSubsonicExtensionsFetchFailed { error } => {
                format!("Failed to fetch OpenSubsonic extensions: {error}")
            }
            AppStateError::AudioUnavailable { error } => {
                format!("Audio playback is unavailable: {error}")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackAndPosition {
    pub track_id: TrackId,
    pub position: Duration,
}

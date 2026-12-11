//! Errors reported to frontends as they happen.
//!
//! Failures that a frontend should tell the user about, but that don't change
//! what it shows, are delivered as [`AppStateError`] events rather than kept
//! in the state. The one failure that does change what is shown, the library
//! failing to load at all, is also kept as state (see
//! [`Logic::library_load_error`](crate::Logic::library_load_error)).
use std::sync::mpsc::Sender;

use blackbird_state::{AlbumId, CoverArtId, TrackId};

use crate::{Library, TrackDisplayDetails, deliver};

/// A failure that a frontend should tell the user about, delivered on
/// [`LogicReceivers::error_rx`](crate::LogicReceivers::error_rx) as it happens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppStateError {
    /// The library couldn't be loaded, from either the cache or the server.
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
    /// A short summary of what failed. Paired with
    /// [`Self::display_message`], they read as `"{name}: {message}"`.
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

    /// What failed and why, naming tracks as they appear in `library`. See
    /// [`Self::display_name`].
    pub fn display_message(&self, library: &Library) -> String {
        let track = |track_id| TrackDisplayDetails::string_report_without_time(track_id, library);
        match self {
            AppStateError::InitialFetchFailed { error } => error.clone(),
            AppStateError::LibraryRefreshFailed { error } => {
                format!("showing the cached library, which may be out of date: {error}")
            }
            AppStateError::PlaybackUnavailable { error } => {
                format!("the server is unreachable: {error}")
            }
            AppStateError::CoverArtFetchFailed {
                cover_art_id,
                error,
            } => format!("`{cover_art_id}`: {error}"),
            AppStateError::LoadTrackFailed { track_id, error }
            | AppStateError::DecodeTrackFailed { track_id, error }
            | AppStateError::StarTrackFailed { track_id, error }
            | AppStateError::UnstarTrackFailed { track_id, error }
            | AppStateError::SimilarSongsFetchFailed { track_id, error } => {
                format!("`{}`: {error}", track(track_id))
            }
            AppStateError::StarAlbumFailed { album_id, error }
            | AppStateError::UnstarAlbumFailed { album_id, error } => {
                let album = library
                    .album(album_id)
                    .map(|album| format!("{} - {}", album.artist, album.name))
                    .unwrap_or_else(|| format!("unknown album {album_id}"));
                format!("`{album}`: {error}")
            }
            AppStateError::OpenSubsonicExtensionsFetchFailed { error }
            | AppStateError::AudioUnavailable { error } => error.clone(),
        }
    }
}

/// Where errors are reported, for delivery to the frontend.
#[derive(Clone)]
pub(crate) struct ErrorReporter(Sender<AppStateError>);

impl ErrorReporter {
    pub fn new(tx: Sender<AppStateError>) -> Self {
        Self(tx)
    }

    pub fn report(&self, error: AppStateError) {
        deliver(&self.0, error, "an error");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SortOrder, test_support::raw_library};

    fn library() -> Library {
        let mut library = Library::default();
        library.replace(
            raw_library(&[("a1", &["t1"])]).build(),
            SortOrder::Alphabetical,
            None,
        );
        library
    }

    #[test]
    fn messages_name_tracks_and_albums_as_they_appear_in_the_library() {
        let library = library();
        let track = AppStateError::StarTrackFailed {
            track_id: TrackId("t1".into()),
            error: "boom".into(),
        };
        assert_eq!(track.display_message(&library), "`Artist - Track t1`: boom");
        let album = AppStateError::UnstarAlbumFailed {
            album_id: AlbumId("a1".into()),
            error: "boom".into(),
        };
        assert_eq!(album.display_message(&library), "`Artist - Album a1`: boom");
    }

    #[test]
    fn messages_fall_back_to_ids_for_unknown_items() {
        let library = library();
        let track = AppStateError::LoadTrackFailed {
            track_id: TrackId("gone".into()),
            error: "boom".into(),
        };
        assert_eq!(
            track.display_message(&library),
            "`unknown track gone`: boom"
        );
        let album = AppStateError::StarAlbumFailed {
            album_id: AlbumId("gone".into()),
            error: "boom".into(),
        };
        assert_eq!(
            album.display_message(&library),
            "`unknown album gone`: boom"
        );
    }
}

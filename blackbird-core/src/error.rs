//! Errors reported to frontends as they happen.
//!
//! Failures that a frontend should tell the user about, but that don't change
//! what it shows, are delivered as [`LogicError`] events rather than kept in
//! the state. The one failure that does change what is shown, the library
//! failing to load at all, is also kept as state (see
//! [`Logic::library_load_error`](crate::Logic::library_load_error)).
//!
//! Tracks and albums are named as they appeared in the library when the error
//! was reported, so that an error can be shown without the library at hand.
use std::{fmt, sync::mpsc::Sender};

use blackbird_state::{AlbumId, CoverArtId, TrackId};

use crate::{Library, TrackDisplayDetails, deliver};

/// A failure that a frontend should tell the user about, delivered on
/// [`LogicReceivers::error_rx`](crate::LogicReceivers::error_rx) as it happens.
///
/// The [`Display`](fmt::Display) output reads correctly after "failed to",
/// e.g. "failed to load track `Artist - Title`: not found".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogicError {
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
        track: Named<TrackId>,
        error: String,
    },
    DecodeTrackFailed {
        track: Named<TrackId>,
        error: String,
    },
    /// Starring or unstarring an item failed, so the change was rolled back.
    SetStarredFailed {
        item: StarredItem,
        starred: bool,
        error: String,
    },
    SimilarSongsFetchFailed {
        track: Named<TrackId>,
        error: String,
    },
    LyricsFetchFailed {
        track: Named<TrackId>,
        error: String,
    },
    ScrobbleFailed {
        track: Named<TrackId>,
        error: String,
    },
    /// A track's details (e.g. its play count after a scrobble) couldn't be
    /// re-fetched, so they may be out of date.
    TrackRefreshFailed {
        track: Named<TrackId>,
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

impl fmt::Display for LogicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LogicError::InitialFetchFailed { error } => write!(f, "load the library: {error}"),
            LogicError::LibraryRefreshFailed { error } => write!(
                f,
                "refresh the library, so the cached library shown may be out of date: {error}"
            ),
            LogicError::PlaybackUnavailable { error } => {
                write!(f, "play a track, as the server is unreachable: {error}")
            }
            LogicError::CoverArtFetchFailed {
                cover_art_id,
                error,
            } => write!(f, "fetch cover art `{cover_art_id}`: {error}"),
            LogicError::LoadTrackFailed { track, error } => {
                write!(f, "load track {track}: {error}")
            }
            LogicError::DecodeTrackFailed { track, error } => {
                write!(f, "decode track {track}: {error}")
            }
            LogicError::SetStarredFailed {
                item,
                starred,
                error,
            } => {
                let verb = if *starred { "star" } else { "unstar" };
                write!(f, "{verb} {item}: {error}")
            }
            LogicError::SimilarSongsFetchFailed { track, error } => {
                write!(f, "fetch similar songs for {track}: {error}")
            }
            LogicError::LyricsFetchFailed { track, error } => {
                write!(f, "fetch lyrics for {track}: {error}")
            }
            LogicError::ScrobbleFailed { track, error } => write!(f, "scrobble {track}: {error}"),
            LogicError::TrackRefreshFailed { track, error } => {
                write!(f, "refresh the details of {track}: {error}")
            }
            LogicError::OpenSubsonicExtensionsFetchFailed { error } => {
                write!(f, "fetch the server's OpenSubsonic extensions: {error}")
            }
            LogicError::AudioUnavailable { error } => write!(f, "play audio: {error}"),
        }
    }
}

impl std::error::Error for LogicError {}

/// A track or album named in a [`LogicError`]: its ID, and how it appeared in
/// the library when the error was reported, if it was there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named<Id> {
    pub id: Id,
    pub name: Option<String>,
}

impl Named<TrackId> {
    /// Names `track_id` as it appears in `library`.
    pub(crate) fn track(track_id: &TrackId, library: &Library) -> Self {
        Self {
            id: track_id.clone(),
            name: TrackDisplayDetails::from_track_id(track_id, library)
                .map(|details| details.to_string()),
        }
    }
}

impl Named<AlbumId> {
    /// Names `album_id` as it appears in `library`.
    pub(crate) fn album(album_id: &AlbumId, library: &Library) -> Self {
        Self {
            id: album_id.clone(),
            name: library
                .album(album_id)
                .map(|album| format!("{} - {}", album.artist, album.name)),
        }
    }
}

impl<Id: fmt::Display> fmt::Display for Named<Id> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.name {
            Some(name) => write!(f, "`{name}`"),
            None => write!(f, "`{}`", self.id),
        }
    }
}

/// Something that can be starred, named in a [`LogicError::SetStarredFailed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StarredItem {
    Track(Named<TrackId>),
    Album(Named<AlbumId>),
}

impl fmt::Display for StarredItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StarredItem::Track(track) => write!(f, "track {track}"),
            StarredItem::Album(album) => write!(f, "album {album}"),
        }
    }
}

/// Where errors are reported, for delivery to the frontend.
#[derive(Clone)]
pub(crate) struct ErrorReporter(Sender<LogicError>);

impl ErrorReporter {
    pub fn new(tx: Sender<LogicError>) -> Self {
        Self(tx)
    }

    pub fn report(&self, error: LogicError) {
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
    fn errors_name_tracks_and_albums_as_they_appear_in_the_library() {
        let library = library();
        let track = LogicError::SetStarredFailed {
            item: StarredItem::Track(Named::track(&TrackId("t1".into()), &library)),
            starred: true,
            error: "boom".into(),
        };
        assert_eq!(track.to_string(), "star track `Artist - Track t1`: boom");
        let album = LogicError::SetStarredFailed {
            item: StarredItem::Album(Named::album(&AlbumId("a1".into()), &library)),
            starred: false,
            error: "boom".into(),
        };
        assert_eq!(album.to_string(), "unstar album `Artist - Album a1`: boom");
    }

    #[test]
    fn errors_fall_back_to_ids_for_unknown_items() {
        let library = library();
        let track = LogicError::LoadTrackFailed {
            track: Named::track(&TrackId("gone".into()), &library),
            error: "boom".into(),
        };
        assert_eq!(track.to_string(), "load track `gone`: boom");
        let album = Named::album(&AlbumId("gone".into()), &library);
        assert_eq!(album.to_string(), "`gone`");
    }
}

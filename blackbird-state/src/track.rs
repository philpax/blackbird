use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

use crate::{AlbumId, bs};

/// A track ID
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TrackId(pub SmolStr);
impl std::fmt::Display for TrackId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A track, as `blackbird` cares about it.
///
/// Tracks are ordered by year, disc number, and track number, with the track
/// ID as the final tiebreak. Equality agrees with that order, so two tracks
/// are only equal if they have the same ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Track {
    /// The track ID
    pub id: TrackId,
    /// The track title
    pub title: SmolStr,
    /// The track artist
    pub artist: Option<SmolStr>,
    /// The track number
    pub track: Option<u32>,
    /// The release year
    pub year: Option<i32>,
    /// The genre
    pub _genre: Option<String>,
    /// The duration in seconds
    pub duration: Option<u32>,
    /// The disc number
    pub disc_number: Option<u32>,
    /// The album ID
    pub album_id: Option<AlbumId>,
    /// Whether the track is starred
    pub starred: bool,
    /// The number of times this track has been played
    pub play_count: Option<u64>,
    /// ReplayGain metadata, if provided by the server.
    pub replay_gain: Option<bs::ReplayGain>,
}
impl From<bs::Child> for Track {
    fn from(child: bs::Child) -> Self {
        Track {
            id: TrackId(child.id.into()),
            title: child.title.into(),
            artist: child
                .artist
                .filter(|a| a != "[Unknown Artist]")
                .map(|a| a.into()),
            track: child.track,
            year: child.year,
            _genre: child.genre,
            duration: child.duration,
            disc_number: child.disc_number,
            album_id: child.album_id.map(|id| AlbumId(id.into())),
            starred: child.starred.is_some(),
            play_count: child.play_count,
            replay_gain: child.replay_gain,
        }
    }
}
impl Track {
    fn sort_key(&self) -> (Option<i32>, Option<u32>, Option<u32>, &TrackId) {
        (self.year, self.disc_number, self.track, &self.id)
    }
}
impl PartialEq for Track {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Track {}
impl PartialOrd for Track {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Track {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.sort_key().cmp(&other.sort_key())
    }
}

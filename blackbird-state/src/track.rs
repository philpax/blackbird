use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

use crate::{AlbumId, SERVER_UNKNOWN_ARTIST, bs};

id_type! {
    /// A track ID.
    TrackId
}

/// A track, as `blackbird` cares about it.
///
/// Two tracks are equal if they have the same ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Track {
    /// The server's ID for the track, which alone determines equality.
    pub id: TrackId,
    /// The track title.
    pub title: SmolStr,
    /// The track artist, absent if the server reports it as unknown.
    pub artist: Option<SmolStr>,
    /// The track number within its disc.
    pub track: Option<u32>,
    /// The release year.
    pub year: Option<i32>,
    /// The genre.
    pub _genre: Option<String>,
    /// The duration in seconds.
    pub duration: Option<u32>,
    /// The disc number.
    pub disc_number: Option<u32>,
    /// The ID of the album that the track belongs to, if any.
    pub album_id: Option<AlbumId>,
    /// Whether the track is starred.
    pub starred: bool,
    /// The number of times the track has been played, as reported by the
    /// server.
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
                .filter(|a| a != SERVER_UNKNOWN_ARTIST)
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
impl PartialEq for Track {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for Track {}

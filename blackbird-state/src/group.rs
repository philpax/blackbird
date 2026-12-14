use smol_str::SmolStr;

use crate::{AlbumId, CoverArtId, TrackId};

/// A group of tracks shown together in the library: usually one album, but
/// possibly several album entries on the server that share an artist, a name,
/// and a year.
#[derive(Debug, Clone)]
pub struct Group {
    /// The album artist, shown as the group's heading.
    pub artist: SmolStr,
    /// The name that the group sorts by: the artist's sort name on the server
    /// if it has one, or the lowercased album artist otherwise.
    pub sort_artist: SmolStr,
    /// The album name, shown as the group's subheading.
    pub album: SmolStr,
    /// The release year of the group, if the server knows it.
    pub year: Option<i32>,
    /// The total duration of the group's albums in seconds.
    pub duration: u32,
    /// The tracks in the group, in disc and track order.
    pub tracks: Vec<TrackId>,
    /// The cover art ID of [`Self::album_id`]'s album.
    pub cover_art_id: Option<CoverArtId>,
    /// The ID of the album that the group takes its details from: the album of
    /// its first track.
    pub album_id: AlbumId,
    /// Whether the group is starred.
    pub starred: bool,
}

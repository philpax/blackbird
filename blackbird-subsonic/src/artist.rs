use serde::{Deserialize, Serialize};

/// An artist with ID3 metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistID3 {
    /// The id of the artist.
    pub id: String,
    /// The name of the artist.
    pub name: String,
    /// The ID to fetch the artist's cover art with, via `getCoverArt`.
    pub cover_art: Option<String>,
    /// The URL of an image of the artist.
    pub artist_image_url: Option<String>,
    /// The album count of the artist. Optional in the OpenSubsonic
    /// specification, so servers may omit it.
    #[serde(default)]
    pub album_count: Option<u32>,
    /// When the user starred the artist, as an ISO 8601 timestamp. Absent if
    /// the artist isn't starred.
    pub starred: Option<String>,
    /// The artist's MusicBrainz ID.
    #[serde(default)]
    pub music_brainz_id: Option<String>,
    /// The artist sort name.
    #[serde(default)]
    pub sort_name: Option<String>,
    /// The roles this artist has anywhere in the library (OpenSubsonic), e.g.
    /// `albumartist` or `composer`. Empty if the server doesn't report them.
    #[serde(default)]
    pub roles: Vec<String>,
}

use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

use crate::{ArtistId, CoverArtId, SERVER_UNKNOWN_ARTIST, UNKNOWN_ARTIST, bs};

/// The number of albums requested per `getAlbumList2` page, which is the
/// maximum the endpoint allows.
const ALBUM_LIST_PAGE_SIZE: usize = 500;

id_type! {
    /// An album ID.
    AlbumId
}

/// An album, as `blackbird` cares about it.
///
/// Two albums are equal if they have the same ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Album {
    /// The server's ID for the album, which alone determines equality.
    pub id: AlbumId,
    /// The album name.
    pub name: SmolStr,
    /// The album artist name, or [`UNKNOWN_ARTIST`] if the server omits it.
    pub artist: SmolStr,
    /// The ID of the album artist, if the server provides one.
    pub artist_id: Option<ArtistId>,
    /// The ID of the album's cover art, if it has any.
    pub cover_art_id: Option<CoverArtId>,
    /// The number of tracks in the album.
    pub track_count: u32,
    /// The total duration of the album in seconds.
    pub duration: u32,
    /// The release year of the album, if the server knows it.
    pub year: Option<i32>,
    /// The genre of the album, if the server provides one.
    pub _genre: Option<String>,
    /// Whether the album is starred.
    pub starred: bool,
    /// The date the album was added to the library (ISO 8601 format).
    pub created: SmolStr,
    /// The number of times the album's tracks have been played, as reported
    /// by the server.
    pub play_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[doc = "The last-played timestamp reported by the server, if present."]
    pub played: Option<SmolStr>,
}
impl From<bs::AlbumID3> for Album {
    fn from(album: bs::AlbumID3) -> Self {
        Album {
            id: AlbumId(album.id.into()),
            name: album.name.into(),
            artist: album
                .artist
                .filter(|a| a != SERVER_UNKNOWN_ARTIST)
                .map_or(UNKNOWN_ARTIST.into(), SmolStr::from),
            artist_id: album.artist_id.map(|id| ArtistId(id.into())),
            cover_art_id: album.cover_art.map(|id| CoverArtId(id.into())),
            track_count: album.song_count,
            duration: album.duration,
            year: album.year,
            _genre: album.genre,
            starred: album.starred.is_some(),
            created: album.created.into(),
            play_count: album.play_count,
            played: album.played.map(SmolStr::from),
        }
    }
}
impl PartialEq for Album {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for Album {}
impl Album {
    /// Fetches all albums from the server by paging through `getAlbumList2`.
    /// The albums do not include their tracks.
    pub async fn fetch_all(client: &bs::Client) -> bs::ClientResult<Vec<Album>> {
        let mut all_albums = vec![];
        let mut offset = 0;
        loop {
            let albums = client
                .get_album_list_2(
                    bs::AlbumListType::AlphabeticalByArtist,
                    Some(ALBUM_LIST_PAGE_SIZE),
                    Some(offset),
                )
                .await?;
            let album_count = albums.len();

            offset += album_count;
            all_albums.extend(albums.into_iter().map(|a| a.into()));
            if album_count < ALBUM_LIST_PAGE_SIZE {
                break;
            }
        }
        Ok(all_albums)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An album without an artist shows the same name for it, whether the
    /// server omits the artist or gives its own placeholder.
    #[test]
    fn a_missing_artist_is_unknown_however_the_server_says_so() {
        for (artist, expected) in [
            (None, UNKNOWN_ARTIST),
            (Some("[Unknown Artist]"), UNKNOWN_ARTIST),
            (Some("Someone"), "Someone"),
        ] {
            let album = Album::from(bs::AlbumID3 {
                id: "a".into(),
                name: "Album".into(),
                artist: artist.map(Into::into),
                artist_id: None,
                cover_art: None,
                song_count: 1,
                duration: 180,
                play_count: None,
                played: None,
                created: "2024-01-01T00:00:00Z".into(),
                starred: None,
                year: None,
                genre: None,
            });
            assert_eq!(album.artist, expected);
        }
    }
}

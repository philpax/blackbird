use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

use crate::{ArtistId, CoverArtId, bs};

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
    /// The album artist name, or "Unknown Artist" if the server omits it.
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
}
impl From<bs::AlbumID3> for Album {
    fn from(album: bs::AlbumID3) -> Self {
        Album {
            id: AlbumId(album.id.into()),
            name: album.name.into(),
            artist: album
                .artist
                .unwrap_or_else(|| "Unknown Artist".to_string())
                .into(),
            artist_id: album.artist_id.map(|id| ArtistId(id.into())),
            cover_art_id: album.cover_art.map(|id| CoverArtId(id.into())),
            track_count: album.song_count,
            duration: album.duration,
            year: album.year,
            _genre: album.genre,
            starred: album.starred.is_some(),
            created: album.created.into(),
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

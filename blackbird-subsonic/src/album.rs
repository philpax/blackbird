use serde::{Deserialize, Serialize};

use crate::{Client, ClientResult, song::Child};

/// An album as organised by its ID3 tags (the Subsonic `AlbumID3` type).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumID3 {
    /// The album ID.
    pub id: String,
    /// The album name.
    pub name: String,
    /// The album artist's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    /// The album artist's ID3 artist ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
    /// The ID to fetch the album's cover art with, via `getCoverArt`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_art: Option<String>,
    /// The number of songs in the album.
    pub song_count: u32,
    /// The total duration of the album in seconds.
    pub duration: u32,
    /// The number of times the album has been played.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub play_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[doc = "The last-played timestamp, in ISO 8601 format."]
    pub played: Option<String>,
    /// When the album was added to the library, as an ISO 8601 timestamp.
    pub created: String,
    /// When the user starred the album, as an ISO 8601 timestamp. Absent if
    /// the album isn't starred.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starred: Option<String>,
    /// The release year of the album.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
    /// The genre of the album.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
}

/// An album with its songs, as returned by `getAlbum`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumWithSongsID3 {
    /// The album metadata.
    #[serde(flatten)]
    pub album: AlbumID3,
    /// The songs in the album.
    pub song: Vec<Child>,
}

/// The albums, and their order, that [`Client::get_album_list_2`] lists.
#[derive(Debug, Clone, Copy)]
pub enum AlbumListType {
    /// A random list of albums.
    Random,
    /// The newest albums.
    Newest,
    /// The most frequently played albums.
    Frequent,
    /// The most recently played albums.
    Recent,
    /// The starred albums.
    Starred,
    /// The albums sorted alphabetically by name.
    AlphabeticalByName,
    /// The albums sorted alphabetically by artist.
    AlphabeticalByArtist,
}
impl AlbumListType {
    fn as_str(&self) -> &'static str {
        match self {
            AlbumListType::Random => "random",
            AlbumListType::Newest => "newest",
            AlbumListType::Frequent => "frequent",
            AlbumListType::Recent => "recent",
            AlbumListType::Starred => "starred",
            AlbumListType::AlphabeticalByName => "alphabeticalByName",
            AlbumListType::AlphabeticalByArtist => "alphabeticalByArtist",
        }
    }
}

impl Client {
    /// Get a list of albums, organised by ID3 tags.
    ///
    /// The server caps `size` at 500.
    pub async fn get_album_list_2(
        &self,
        ty: AlbumListType,
        size: Option<usize>,
        offset: Option<usize>,
    ) -> ClientResult<Vec<AlbumID3>> {
        let mut parameters = vec![("type", ty.as_str().to_string())];
        if let Some(size) = size {
            parameters.push(("size", size.to_string()));
        }
        if let Some(offset) = offset {
            parameters.push(("offset", offset.to_string()));
        }

        #[derive(Deserialize)]
        struct AlbumList2 {
            album: Vec<AlbumID3>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct AlbumList2Response {
            album_list_2: AlbumList2,
        }

        Ok(self
            .request::<AlbumList2Response>("getAlbumList2", &parameters)
            .await?
            .album_list_2
            .album)
    }

    /// Get a specific album with its songs.
    pub async fn get_album_with_songs(
        &self,
        id: impl Into<String>,
    ) -> ClientResult<AlbumWithSongsID3> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct AlbumResponse {
            album: AlbumWithSongsID3,
        }

        Ok(self
            .request::<AlbumResponse>("getAlbum", &[("id", id.into())])
            .await?
            .album)
    }
}

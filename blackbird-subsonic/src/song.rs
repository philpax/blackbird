use serde::{Deserialize, Serialize};

use crate::{ByteStream, Client, ClientResult};

/// Per-track ReplayGain metadata, as returned by OpenSubsonic-compatible
/// servers. All fields are optional because servers may return any subset.
/// Gains are in decibels; peaks are sample magnitudes in the range `[0.0, 1.0+]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReplayGain {
    /// Track-level gain adjustment, in dB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_gain: Option<f32>,
    /// Album-level gain adjustment, in dB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_gain: Option<f32>,
    /// Peak sample magnitude for the track.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_peak: Option<f32>,
    /// Peak sample magnitude for the album.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_peak: Option<f32>,
    /// Server-side base gain to apply on top of track/album gain, in dB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_gain: Option<f32>,
    /// Gain to use when neither track nor album gain is available, in dB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_gain: Option<f32>,
}

/// A file or directory in the server's library (the Subsonic `Child` type),
/// which is also how songs are returned.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Child {
    /// The unique identifier.
    pub id: String,
    /// The ID of the parent directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Whether this is a directory.
    pub is_dir: bool,
    /// The title of the item.
    pub title: String,
    /// The album name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// The artist name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    /// The track number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<u32>,
    /// The release year.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
    /// The genre.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    /// The ID to fetch the item's cover art with, via `getCoverArt`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_art: Option<String>,
    /// The file size in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// The content type (MIME).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// The file suffix (extension).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    /// The transcoded content type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcoded_content_type: Option<String>,
    /// The transcoded suffix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcoded_suffix: Option<String>,
    /// The duration in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<u32>,
    /// The bitrate in kbps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bit_rate: Option<u32>,
    /// The path of the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Whether this is a video.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_video: Option<bool>,
    /// The user's rating (1-5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_rating: Option<u32>,
    /// The average rating (1-5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_rating: Option<f32>,
    /// The number of times the item has been played.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub play_count: Option<u64>,
    /// The disc number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disc_number: Option<u32>,
    /// When the item was added to the library, as an ISO 8601 timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    /// When the user starred the item, as an ISO 8601 timestamp. Absent if
    /// the item isn't starred.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starred: Option<String>,
    /// The ID3 album ID of the item's album.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_id: Option<String>,
    /// The ID3 artist ID of the item's artist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
    /// The media type: `music`, `podcast`, `audiobook`, or `video`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_: Option<String>,
    /// The bookmark position in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bookmark_position: Option<i64>,
    /// The original width of a video, in pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_width: Option<u32>,
    /// The original height of a video, in pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_height: Option<u32>,
    /// ReplayGain metadata (OpenSubsonic extension).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replay_gain: Option<ReplayGain>,
}

impl Client {
    /// Download a file from the server, as stored, without transcoding.
    pub async fn download(&self, id: impl Into<String>) -> ClientResult<Vec<u8>> {
        self.request_binary("download", &[("id", id.into())]).await
    }

    /// Download a media file for playback, optionally transcoded.
    ///
    /// Unlike [`Self::download`], the server may transcode the file: `format`
    /// requests a target format (e.g. `mp3`, or `raw` for no transcoding), and
    /// `max_bitrate_kbps` caps the bitrate, with `0` meaning no limit. `None`
    /// leaves either choice to the server. This returns once the file starts to
    /// arrive, so that it can be played before all of it has.
    pub async fn stream(
        &self,
        id: impl Into<String>,
        format: impl Into<Option<String>>,
        max_bitrate_kbps: impl Into<Option<u32>>,
    ) -> ClientResult<ByteStream> {
        let mut parameters = vec![("id", id.into())];
        if let Some(format) = format.into() {
            parameters.push(("format", format));
        }
        if let Some(max_bitrate_kbps) = max_bitrate_kbps.into() {
            parameters.push(("maxBitRate", max_bitrate_kbps.to_string()));
        }

        self.open_binary("stream", &parameters).await
    }

    /// Get a song by ID.
    pub async fn get_song(&self, id: impl Into<String>) -> ClientResult<Child> {
        #[derive(Deserialize)]
        struct GetSongResponse {
            song: Child,
        }
        Ok(self
            .request::<GetSongResponse>("getSong", &[("id", id.into())])
            .await?
            .song)
    }
}

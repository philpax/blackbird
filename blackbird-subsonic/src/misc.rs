use serde::Deserialize;

use crate::{AlbumID3, ArtistID3, Child, Client, ClientResult};

/// An item that can be starred or unstarred.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum StarTarget {
    /// A track (or other file), by ID.
    Track(String),
    /// An album, by ID3 album ID.
    Album(String),
    /// An artist, by ID3 artist ID.
    Artist(String),
}
impl StarTarget {
    fn into_parameter(self) -> (&'static str, String) {
        match self {
            StarTarget::Track(id) => ("id", id),
            StarTarget::Album(id) => ("albumId", id),
            StarTarget::Artist(id) => ("artistId", id),
        }
    }
}

/// Where the server's scans of its media files stand.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanStatus {
    /// Whether a scan is running.
    pub scanning: bool,
    /// The number of items scanned so far, or in total if no scan is running.
    #[serde(default)]
    pub count: Option<u64>,
    /// When the last scan finished, as an ISO 8601 timestamp. This isn't part
    /// of the Subsonic API, but Navidrome reports it.
    #[serde(default)]
    pub last_scan: Option<String>,
}

/// Everything the user has starred, organised by ID3 tags.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Starred2 {
    /// The starred artists.
    #[serde(default)]
    pub artist: Vec<ArtistID3>,
    /// The starred albums.
    #[serde(default)]
    pub album: Vec<AlbumID3>,
    /// The starred songs.
    #[serde(default)]
    pub song: Vec<Child>,
}

impl Client {
    /// Ping the server and verify the connection.
    pub async fn ping(&self) -> ClientResult<()> {
        self.request::<()>("ping", &[]).await?;
        Ok(())
    }

    /// Get the status of the server's scans of its media files.
    pub async fn get_scan_status(&self) -> ClientResult<ScanStatus> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ScanStatusResponse {
            scan_status: ScanStatus,
        }

        Ok(self
            .request::<ScanStatusResponse>("getScanStatus", &[])
            .await?
            .scan_status)
    }

    /// Get everything the user has starred.
    pub async fn get_starred_2(&self) -> ClientResult<Starred2> {
        #[derive(Deserialize)]
        struct Starred2Response {
            starred2: Starred2,
        }

        Ok(self
            .request::<Starred2Response>("getStarred2", &[])
            .await?
            .starred2)
    }

    /// Get the cover art image with the given ID. `size` asks the server to
    /// scale the image to that size, in pixels.
    pub async fn get_cover_art(
        &self,
        id: impl Into<String>,
        size: Option<usize>,
    ) -> ClientResult<Vec<u8>> {
        let mut parameters = vec![("id", id.into())];
        if let Some(size) = size {
            parameters.push(("size", size.to_string()));
        }

        self.request_binary("getCoverArt", &parameters).await
    }

    /// Star the given items. Starring nothing does not contact the server.
    pub async fn star(&self, targets: impl IntoIterator<Item = StarTarget>) -> ClientResult<()> {
        self.set_starred("star", targets).await
    }

    /// Unstar the given items. Unstarring nothing does not contact the server.
    pub async fn unstar(&self, targets: impl IntoIterator<Item = StarTarget>) -> ClientResult<()> {
        self.set_starred("unstar", targets).await
    }

    async fn set_starred(
        &self,
        endpoint: &str,
        targets: impl IntoIterator<Item = StarTarget>,
    ) -> ClientResult<()> {
        let parameters: Vec<(&str, String)> = targets
            .into_iter()
            .map(StarTarget::into_parameter)
            .collect();
        if parameters.is_empty() {
            return Ok(());
        }
        self.request::<()>(endpoint, &parameters).await
    }

    /// Register the local playback of a track.
    ///
    /// Depending on the server's configuration, a submission updates the
    /// track's play count and last-played time and forwards the scrobble to
    /// external services such as Last.fm. A "now playing" notification only
    /// updates what the server reports as currently playing.
    ///
    /// # Arguments
    ///
    /// * `time` - When the track was played, in milliseconds since the Unix
    ///   epoch. `None` lets the server use the time of the request.
    /// * `submission` - `Some(true)` registers a scrobble, and `Some(false)`
    ///   only sends a "now playing" notification. `None` leaves the choice to
    ///   the server, which defaults to a submission.
    pub async fn scrobble(
        &self,
        id: impl Into<String>,
        time: Option<u64>,
        submission: Option<bool>,
    ) -> ClientResult<()> {
        let mut parameters = vec![("id", id.into())];

        if let Some(time) = time {
            parameters.push(("time", time.to_string()));
        }

        if let Some(submission) = submission {
            parameters.push(("submission", submission.to_string()));
        }

        self.request::<()>("scrobble", &parameters).await
    }
}

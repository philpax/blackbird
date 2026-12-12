use std::{collections::HashMap, path::Path};

use crate::common::Albums;

mod library {
    use std::{collections::HashMap, path::Path};

    use serde::Deserialize;

    use crate::common;

    /// A saved track or album; both carry the album's artist and name.
    #[derive(Debug, Deserialize)]
    struct Entry {
        artist: String,
        album: String,
    }
    impl From<Entry> for common::AlbumId {
        fn from(entry: Entry) -> Self {
            common::AlbumId {
                artist: entry.artist,
                album: entry.album,
            }
        }
    }

    #[derive(Debug, Deserialize)]
    struct Library {
        tracks: Vec<Entry>,
        albums: Vec<Entry>,
    }

    pub fn parse_and_collate(
        data_path: &Path,
        albums: &mut HashMap<common::AlbumId, common::Album>,
    ) -> anyhow::Result<()> {
        let library: Library = serde_json::from_str(&std::fs::read_to_string(
            data_path.join("YourLibrary.json"),
        )?)?;

        for entry in library.albums.into_iter().chain(library.tracks) {
            let album_id = common::AlbumId::from(entry);
            albums.entry(album_id.clone()).or_insert(common::Album {
                album_id,
                play_count: 0,
            });
        }

        Ok(())
    }
}

mod history {
    use std::{collections::HashMap, path::Path};

    use serde::Deserialize;

    use crate::common;

    /// A play in the streaming history. Only track plays name an album;
    /// podcast episodes, audiobooks, and plays of tracks that Spotify no
    /// longer has metadata for leave these empty.
    #[derive(Debug, Deserialize)]
    struct Record {
        master_metadata_album_artist_name: Option<String>,
        master_metadata_album_album_name: Option<String>,
    }

    pub fn parse_and_collate(
        data_path: &Path,
        albums: &mut HashMap<common::AlbumId, common::Album>,
    ) -> anyhow::Result<()> {
        for file in data_path
            .join("Spotify Extended Streaming History")
            .read_dir()?
        {
            let file = file?;
            let file = file.path();
            let is_audio_history = file
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("Streaming_History_Audio"));
            if !is_audio_history {
                continue;
            }

            tracing::info!("Processing {}", file.display());
            let history: Vec<Record> = serde_json::from_str(&std::fs::read_to_string(file)?)?;

            for record in history {
                let (Some(artist), Some(album)) = (
                    record.master_metadata_album_artist_name,
                    record.master_metadata_album_album_name,
                ) else {
                    continue;
                };

                let album_id = common::AlbumId { artist, album };
                albums
                    .entry(album_id.clone())
                    .or_insert(common::Album {
                        album_id,
                        play_count: 0,
                    })
                    .play_count += 1;
            }
        }

        Ok(())
    }
}

/// Collects the albums in the library and listening history of the Spotify
/// data export at `data_path`, with how often each was played.
pub fn parse_and_collate_data(data_path: &Path) -> anyhow::Result<Albums> {
    let mut albums = HashMap::new();

    library::parse_and_collate(data_path, &mut albums)?;
    history::parse_and_collate(data_path, &mut albums)?;

    Ok(Albums(albums))
}

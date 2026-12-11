use std::{
    collections::HashMap,
    io::{BufRead as _, Write as _},
    path::Path,
};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlbumId {
    pub artist: String,
    pub album: String,
}
impl PartialEq for AlbumId {
    fn eq(&self, other: &Self) -> bool {
        self.artist.eq_ignore_ascii_case(&other.artist)
            && self.album.eq_ignore_ascii_case(&other.album)
    }
}
impl Eq for AlbumId {}
impl std::hash::Hash for AlbumId {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.artist.to_lowercase().hash(state);
        self.album.to_lowercase().hash(state);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Album {
    pub album_id: AlbumId,
    pub play_count: u32,
}

/// The albums from the Spotify data, kept on disk as newline-delimited JSON
/// with one album per line.
#[derive(Debug, Clone, Default)]
pub struct Albums(pub HashMap<AlbumId, Album>);
impl Albums {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let reader = std::io::BufReader::new(std::fs::File::open(path)?);
        let mut albums = HashMap::new();
        for line in reader.lines() {
            let album: Album = serde_json::from_str(&line?)?;
            albums.insert(album.album_id.clone(), album);
        }
        Ok(Self(albums))
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let mut writer = std::io::BufWriter::new(std::fs::File::create(path)?);
        for album in self.0.values() {
            serde_json::to_writer(&mut writer, album)?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        Ok(())
    }
}

//! Fixture builders for the domain types, for tests in this crate and, with
//! the `test-support` feature, in dependent crates.
//!
//! Each builder fills in every field with a neutral value, so that a test
//! spells out only the fields it cares about (with struct update syntax) and
//! a new field only has to be added here.

use crate::{Album, AlbumId, Group, RawLibrary, Track, TrackId};

/// A track titled `Track {id}`, three minutes long, on no album, with no
/// other metadata.
pub fn track(id: &str) -> Track {
    Track {
        id: TrackId(id.into()),
        title: format!("Track {id}").into(),
        artist: None,
        track: None,
        year: None,
        _genre: None,
        duration: Some(180),
        disc_number: None,
        album_id: None,
        starred: false,
        play_count: None,
        replay_gain: None,
    }
}

/// An album named `Album {id}` by `Artist`, with one three-minute track, and
/// no year or cover art.
pub fn album(id: &str) -> Album {
    Album {
        id: AlbumId(id.into()),
        name: format!("Album {id}").into(),
        artist: "Artist".into(),
        artist_id: None,
        cover_art_id: None,
        track_count: 1,
        duration: 180,
        year: None,
        _genre: None,
        starred: false,
        created: "2024-01-01T00:00:00Z".into(),
        play_count: None,
        played: None,
    }
}

/// A group for the album `Album {album_id}` by `Artist`, with no tracks.
pub fn group(album_id: &str) -> Group {
    Group {
        artist: "Artist".into(),
        sort_artist: "artist".into(),
        album: format!("Album {album_id}").into(),
        year: None,
        duration: 0,
        tracks: vec![],
        cover_art_id: None,
        album_id: AlbumId(album_id.into()),
        starred: false,
    }
}

/// A library of the given albums, each an album ID and the IDs of its tracks.
/// The albums are built with [`album`] and the tracks with [`track`],
/// numbered from 1 within their album.
pub fn raw_library(albums: &[(&str, &[&str])]) -> RawLibrary {
    let mut raw = RawLibrary::default();
    for (album_id, track_ids) in albums {
        let album = Album {
            track_count: track_ids.len() as u32,
            ..album(album_id)
        };
        for (index, track_id) in track_ids.iter().enumerate() {
            let track = Track {
                track: Some(index as u32 + 1),
                album_id: Some(album.id.clone()),
                ..track(track_id)
            };
            raw.tracks.insert(track.id.clone(), track);
        }
        raw.albums.insert(album.id.clone(), album);
    }
    raw
}

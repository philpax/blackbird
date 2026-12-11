//! End-to-end tests for the OpenSubsonic-specific endpoints, exercised
//! against the [`blackbird_test_support::MockServer`].
#![cfg(feature = "opensubsonic")]

mod common;

use blackbird_subsonic::{OpenSubsonicExtension, Search3Request};
use blackbird_test_support::{MockServer, block_on, envelope};
use common::client;

/// Parses `getOpenSubsonicExtensions` responses, which list the extensions as
/// a bare array, into the extension list.
#[test]
fn test_get_open_subsonic_extensions_parses() {
    let server = MockServer::spawn();
    server.respond(
        "getOpenSubsonicExtensions",
        &envelope::open_subsonic_extensions(&[("sonicSimilarity", &[1]), ("songLyrics", &[1, 2])]),
    );

    let extensions = block_on(client(&server).get_open_subsonic_extensions()).unwrap();

    assert_eq!(
        extensions,
        vec![
            OpenSubsonicExtension {
                name: "sonicSimilarity".to_string(),
                versions: vec![1],
            },
            OpenSubsonicExtension {
                name: "songLyrics".to_string(),
                versions: vec![1, 2],
            },
        ]
    );
    assert_eq!(server.hit_endpoints(), vec!["getOpenSubsonicExtensions"]);
}

/// A server that returns an empty extension list yields an empty vec.
#[test]
fn test_get_open_subsonic_extensions_empty() {
    let server = MockServer::spawn();
    server.respond(
        "getOpenSubsonicExtensions",
        &envelope::open_subsonic_extensions(&[]),
    );

    let extensions = block_on(client(&server).get_open_subsonic_extensions()).unwrap();
    assert!(extensions.is_empty());
}

/// A server that omits the extension list entirely also yields an empty vec.
#[test]
fn test_get_open_subsonic_extensions_missing_field_ok() {
    let server = MockServer::spawn();
    server.respond("getOpenSubsonicExtensions", "");

    let extensions = block_on(client(&server).get_open_subsonic_extensions()).unwrap();
    assert!(extensions.is_empty());
}

/// `getSonicSimilarTracks` is only invoked when the server advertises the
/// `sonicSimilarity` extension; this pins the documented response shape.
#[test]
fn test_get_sonic_similar_tracks_parses() {
    let server = MockServer::spawn();
    server.respond(
        "getSonicSimilarTracks",
        r#""sonicSimilarTracks":{"track":[{"id":"a","isDir":false,"title":"Alpha","duration":180,"artist":"Some Artist"}]}"#,
    );

    let tracks = block_on(client(&server).get_sonic_similar_tracks("seed-id", Some(5))).unwrap();

    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].id, "a");
    assert_eq!(tracks[0].title, "Alpha");
    assert_eq!(tracks[0].artist.as_deref(), Some("Some Artist"));
}

/// Artists without the optional `albumCount` still parse.
#[test]
fn test_search3_parses_artists_without_album_count() {
    let server = MockServer::spawn();
    server.respond(
        "search3",
        r#""searchResult3":{"artist":[{"id":"ar1","name":"Artist","sortName":"artist"}]}"#,
    );

    let response = block_on(client(&server).search3(&Search3Request {
        artist_count: Some(1),
        ..Default::default()
    }))
    .unwrap();

    assert_eq!(response.artist.len(), 1);
    assert_eq!(response.artist[0].album_count, None);
    assert_eq!(response.artist[0].sort_name.as_deref(), Some("artist"));
}

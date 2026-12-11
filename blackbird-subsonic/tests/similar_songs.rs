//! End-to-end tests for `getSimilarSongs` and `getSimilarSongs2`, exercised
//! against the [`blackbird_test_support::MockServer`].

mod common;

use blackbird_subsonic::ClientError;
use blackbird_test_support::{MockServer, Request, block_on};
use common::client;

/// Parses `getSimilarSongs` responses, which are keyed differently from
/// `getSimilarSongs2` ones.
#[test]
fn test_get_similar_songs_parses() {
    let server = MockServer::spawn();
    server.respond(
        "getSimilarSongs",
        r#""similarSongs":{"song":[{"id":"1","isDir":false,"title":"First"}]}"#,
    );

    let songs = block_on(client(&server).get_similar_songs("song-id", Some(10))).unwrap();

    assert_eq!(server.hit_endpoints(), vec!["getSimilarSongs"]);
    assert_eq!(songs.len(), 1);
    assert_eq!(songs[0].id, "1");
}

/// Parses `getSimilarSongs2` responses.
#[test]
fn test_get_similar_songs2_parses() {
    let server = MockServer::spawn();
    server.respond(
        "getSimilarSongs2",
        r#""similarSongs2":{"song":[{"id":"1","isDir":false,"title":"First"},{"id":"2","isDir":false,"title":"Second"}]}"#,
    );

    let songs = block_on(client(&server).get_similar_songs2("seed-id", Some(10))).unwrap();

    assert_eq!(songs.len(), 2);
    assert_eq!(songs[0].id, "1");
    assert_eq!(songs[0].title, "First");
    assert_eq!(songs[1].id, "2");
    assert_eq!(songs[1].title, "Second");
}

/// `count` is included in the query string when provided.
#[test]
fn test_similar_songs_count_parameter() {
    let server = MockServer::spawn();
    server.respond("getSimilarSongs2", r#""similarSongs2":{"song":[]}"#);

    let _ = block_on(client(&server).get_similar_songs2("seed-id", Some(17))).unwrap();

    let Request { endpoint, query } = server.requests().remove(0);
    assert_eq!(endpoint, "getSimilarSongs2");
    assert!(query.contains("id=seed-id"), "query: {query}");
    assert!(query.contains("count=17"), "query: {query}");
}

/// A failed Subsonic response surfaces as `ClientError::SubsonicError`.
#[test]
fn test_similar_songs_error_is_subsonic_error() {
    let server = MockServer::spawn();
    // No canned response: the harness returns a "failed" Subsonic response.
    let result = block_on(client(&server).get_similar_songs2("seed-id", None));
    assert_eq!(server.hit_endpoints(), vec!["getSimilarSongs2"]);

    assert!(
        matches!(result, Err(ClientError::SubsonicError { .. })),
        "expected a SubsonicError, got: {result:?}"
    );
}

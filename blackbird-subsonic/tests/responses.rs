//! How responses that aren't the requested data are told apart from it:
//! HTTP error statuses, Subsonic errors, and pages that aren't the requested
//! JSON or binary data.

mod common;

use std::io::Write as _;

use blackbird_subsonic::{Client, ClientError};
use blackbird_test_support::{MockServer, block_on, envelope, unreachable_base_url};
use common::client;
use flate2::{Compression, write::GzEncoder};

const HTML_PAGE: &[u8] = b"<html><body>Bad Gateway</body></html>";

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn a_metadata_request_negotiates_and_decodes_gzip() {
    let server = MockServer::spawn();
    let body = envelope::ok(r#""song":{"id":"t","isDir":false,"title":"Track","playCount":12}"#);
    server.respond_gzip("getSong", "application/json", &gzip(body.as_bytes()));

    let song = block_on(client(&server).get_song("t")).unwrap();
    assert_eq!(song.play_count, Some(12));
}

#[test]
fn audio_streaming_preserves_the_uncompressed_content_length() {
    let server = MockServer::spawn();
    let audio = b"audio bytes";
    server.respond_raw("stream", "200 OK", "audio/mpeg", audio);
    server.respond_gzip("stream", "audio/mpeg", &gzip(audio));

    block_on(async {
        let stream = client(&server).stream("t", None, None).await.unwrap();
        assert_eq!(stream.announced_len(), Some(audio.len() as u64));
        assert_eq!(stream.read().await.unwrap(), audio);
    });
}

/// A JSON endpoint behind a wrong base URL or a failing proxy reports the
/// HTTP status, not a parse failure of the page it got.
#[test]
fn an_http_error_status_is_reported_for_a_json_endpoint() {
    let server = MockServer::spawn();
    server.respond_raw("ping", "404 Not Found", "text/html", HTML_PAGE);

    let error = block_on(client(&server).ping()).unwrap_err();

    assert!(
        matches!(&error, ClientError::HttpStatus(status) if status.as_u16() == 404),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "complete the request: the server responded with HTTP 404 Not Found"
    );
}

/// A Subsonic error sent with an HTTP error status is reported as the
/// Subsonic error, which says more.
#[test]
fn a_subsonic_error_with_an_http_error_status_is_reported_as_the_subsonic_error() {
    let server = MockServer::spawn();
    server.respond_raw(
        "ping",
        "401 Unauthorized",
        "application/json",
        envelope::error(40, "Wrong username or password").as_bytes(),
    );

    let error = block_on(client(&server).ping()).unwrap_err();

    assert!(
        matches!(error, ClientError::SubsonicError { code: 40, .. }),
        "{error:?}"
    );
}

/// A failed response is reported as the Subsonic error it carries, rather
/// than as the endpoint's fields missing from it.
#[test]
fn a_subsonic_error_is_reported_for_a_json_endpoint() {
    let server = MockServer::spawn();
    server.respond_raw(
        "getSimilarSongs2",
        "200 OK",
        "application/json",
        envelope::error(70, "Song not found").as_bytes(),
    );

    let error = block_on(client(&server).get_similar_songs2("seed-id", None)).unwrap_err();

    assert!(
        matches!(&error, ClientError::SubsonicError { code: 70, message: Some(message) } if message == "Song not found"),
        "{error:?}"
    );
}

#[test]
fn binary_data_is_returned_as_is() {
    let server = MockServer::spawn();
    server.respond_raw("stream", "200 OK", "audio/mpeg", &[1, 2, 3]);
    server.respond_raw("getCoverArt", "200 OK", "image/jpeg", &[4, 5]);
    server.respond_raw("download", "200 OK", "application/octet-stream", &[6]);

    let client = client(&server);
    let stream = block_on(async { client.stream("t", None, None).await?.read().await });
    assert_eq!(stream.unwrap(), [1, 2, 3]);
    assert_eq!(block_on(client.get_cover_art("c", None)).unwrap(), [4, 5]);
    assert_eq!(block_on(client.download("t")).unwrap(), [6]);
}

/// A server that only implements the Subsonic API doesn't say when it last
/// scanned.
#[test]
fn the_time_of_the_last_scan_is_optional() {
    let server = MockServer::spawn();
    let client = client(&server);

    server.respond(
        "getScanStatus",
        r#""scanStatus":{"scanning":true,"count":3}"#,
    );
    let status = block_on(client.get_scan_status()).unwrap();
    assert!(status.scanning);
    assert_eq!((status.count, status.last_scan), (Some(3), None));

    server.respond(
        "getScanStatus",
        r#""scanStatus":{"scanning":false,"count":3,"lastScan":"2026-01-01T00:00:00Z"}"#,
    );
    let status = block_on(client.get_scan_status()).unwrap();
    assert!(!status.scanning);
    assert_eq!(status.last_scan.as_deref(), Some("2026-01-01T00:00:00Z"));
}

/// The kinds of item that nothing is starred of are left out.
#[test]
fn starred_items_of_each_kind_are_optional() {
    let server = MockServer::spawn();
    server.respond(
        "getStarred2",
        r#""starred2":{"song":[{"id":"t","isDir":false,"title":"Track"}]}"#,
    );

    let starred = block_on(client(&server).get_starred_2()).unwrap();

    assert_eq!(starred.song[0].id, "t");
    assert!(starred.album.is_empty());
    assert!(starred.artist.is_empty());
}

/// Audio can be read as it arrives, rather than once all of it has.
#[test]
fn a_stream_is_returned_before_all_of_it_has_arrived() {
    let server = MockServer::spawn();
    server.respond_stalling("stream", "audio/mpeg", &[1, 2, 3], 2);

    block_on(async {
        let mut stream = client(&server).stream("t", None, None).await.unwrap();
        assert_eq!(stream.announced_len(), Some(3));
        let mut received = vec![];
        while received.len() < 2 {
            received.extend_from_slice(stream.chunk().await.unwrap().unwrap().as_ref());
        }
        assert_eq!(received, [1, 2]);
        // The URL of the response carries the authentication token.
        assert!(!format!("{stream:?}").contains("t="));
    });
}

/// Binary data that happens to parse as JSON is still binary data, as the
/// content type says so.
#[test]
fn binary_data_that_looks_like_an_envelope_is_returned_as_is() {
    let server = MockServer::spawn();
    let lookalike = envelope::error(70, "not found");
    server.respond_raw("getCoverArt", "200 OK", "image/png", lookalike.as_bytes());

    let data = block_on(client(&server).get_cover_art("c", None)).unwrap();

    assert_eq!(data, lookalike.as_bytes());
}

#[test]
fn a_subsonic_error_is_reported_for_a_binary_endpoint() {
    let server = MockServer::spawn();
    // Unregistered endpoints answer with a Subsonic error.

    let error = block_on(client(&server).stream("t", None, None)).unwrap_err();

    assert!(
        matches!(error, ClientError::SubsonicError { .. }),
        "{error:?}"
    );
}

/// An HTML page is never taken for audio or an image, whatever its status.
#[test]
fn an_html_page_is_not_taken_for_binary_data() {
    let server = MockServer::spawn();
    server.respond_raw("stream", "200 OK", "text/html; charset=utf-8", HTML_PAGE);
    server.respond_raw("getCoverArt", "502 Bad Gateway", "text/html", HTML_PAGE);

    let client = client(&server);
    let stream_error = block_on(client.stream("t", None, None)).unwrap_err();
    assert!(
        matches!(&stream_error, ClientError::UnexpectedContentType(content_type) if content_type == "text/html"),
        "{stream_error:?}"
    );
    let cover_art_error = block_on(client.get_cover_art("c", None)).unwrap_err();
    assert!(
        matches!(&cover_art_error, ClientError::HttpStatus(status) if status.as_u16() == 502),
        "{cover_art_error:?}"
    );
}

/// A login page from a proxy in front of the server, sent with a success
/// status, is reported as such rather than as a JSON parse failure.
#[test]
fn an_html_page_is_not_parsed_as_a_json_response() {
    let server = MockServer::spawn();
    server.respond_raw("ping", "200 OK", "text/html; charset=utf-8", HTML_PAGE);

    let error = block_on(client(&server).ping()).unwrap_err();

    assert!(
        matches!(&error, ClientError::UnexpectedContentType(content_type) if content_type == "text/html"),
        "{error:?}"
    );
}

/// Request URLs carry the authentication token as query parameters, so a
/// connection error must not repeat the URL, which `Debug` output and logs
/// would otherwise show.
#[test]
fn a_connection_error_does_not_reveal_the_auth_token() {
    let client = Client::new(unreachable_base_url(), "user", "password", "test");

    let error = block_on(client.ping()).unwrap_err();

    let debug = format!("{error:?}");
    assert!(!debug.contains("t="), "{debug}");
    assert!(!debug.contains("s="), "{debug}");
}

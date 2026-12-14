//! How responses that aren't the requested data are told apart from it:
//! HTTP error statuses, Subsonic errors, and pages that aren't the requested
//! JSON or binary data.

mod common;

use blackbird_subsonic::{Client, ClientError};
use blackbird_test_support::{MockServer, block_on, envelope, unreachable_base_url};
use common::client;

const HTML_PAGE: &[u8] = b"<html><body>Bad Gateway</body></html>";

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
    assert_eq!(block_on(client.stream("t", None, None)).unwrap(), [1, 2, 3]);
    assert_eq!(block_on(client.get_cover_art("c", None)).unwrap(), [4, 5]);
    assert_eq!(block_on(client.download("t")).unwrap(), [6]);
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

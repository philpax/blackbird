//! Regression tests for response parsing against servers that add extra
//! envelope fields (Navidrome adds `type`, `serverVersion`, `openSubsonic`).

mod common;

use blackbird_test_support::{MockServer, block_on};
use common::client;

/// `ping` must succeed even when the `subsonic-response` envelope carries
/// extra top-level fields (Navidrome-style), because `ping` uses the unit type
/// for its body.
#[test]
fn ping_with_extra_server_fields_succeeds() {
    let server = MockServer::spawn();
    server.respond(
        "ping",
        r#""type":"navidrome","serverVersion":"0.53.0","openSubsonic":true"#,
    );

    let result = block_on(client(&server).ping());
    assert!(
        result.is_ok(),
        "ping failed against an envelope with extra fields: {result:?}"
    );
    assert_eq!(server.hit_endpoints(), vec!["ping"]);
}

/// A plain ping (no extra fields) must also succeed.
#[test]
fn ping_with_plain_envelope_succeeds() {
    let server = MockServer::spawn();
    server.respond("ping", "");

    let result = block_on(client(&server).ping());
    assert!(result.is_ok(), "ping failed: {result:?}");
    assert_eq!(server.hit_endpoints(), vec!["ping"]);
}

/// The mock responses report the API version the client speaks. The test
/// support crate can't depend on this crate (which depends on it for its
/// tests), so the two constants are pinned together here.
#[test]
fn mock_responses_report_the_client_api_version() {
    assert_eq!(
        blackbird_test_support::envelope::API_VERSION,
        blackbird_subsonic::Client::API_VERSION
    );
}

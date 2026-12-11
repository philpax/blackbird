//! End-to-end tests for `star` and `unstar`, exercised against the
//! [`blackbird_test_support::MockServer`].

mod common;

use blackbird_subsonic::StarTarget;
use blackbird_test_support::{MockServer, Request, block_on};
use common::client;

/// Each target kind is sent with its own query parameter.
#[test]
fn test_star_sends_one_parameter_per_target() {
    let server = MockServer::spawn();
    server.respond("star", "");

    block_on(client(&server).star([
        StarTarget::Track("t1".to_string()),
        StarTarget::Album("al1".to_string()),
        StarTarget::Artist("ar1".to_string()),
    ]))
    .unwrap();

    let Request { endpoint, query } = server.requests().remove(0);
    assert_eq!(endpoint, "star");
    let parameters: Vec<&str> = query.split('&').collect();
    for expected in ["id=t1", "albumId=al1", "artistId=ar1"] {
        assert!(parameters.contains(&expected), "query: {query}");
    }
}

/// Unstarring nothing succeeds without contacting the server.
#[test]
fn test_unstar_nothing_sends_no_request() {
    let server = MockServer::spawn();

    block_on(client(&server).unstar([])).unwrap();

    assert!(server.hit_endpoints().is_empty());
}

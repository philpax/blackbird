//! End-to-end tests for `star` and `unstar`, exercised against the
//! [`common::mock_server`] harness.

mod common;

use blackbird_subsonic::StarTarget;
use common::{block_on, mock_server::MockServer};

/// Each target kind is sent with its own query parameter.
#[test]
fn test_star_sends_one_parameter_per_target() {
    let server = MockServer::spawn();
    server.respond("star", "");

    block_on(server.client().star([
        StarTarget::Track("t1".to_string()),
        StarTarget::Album("al1".to_string()),
        StarTarget::Artist("ar1".to_string()),
    ]))
    .unwrap();

    let (endpoint, query) = server.requests.lock().unwrap().first().unwrap().clone();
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

    block_on(server.client().unstar([])).unwrap();

    assert!(server.hit_endpoints().is_empty());
}

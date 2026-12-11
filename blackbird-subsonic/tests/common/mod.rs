//! Shared helpers for the integration tests in this crate.

use blackbird_subsonic::Client;
use blackbird_test_support::MockServer;

/// Returns a client pointed at the given server.
pub fn client(server: &MockServer) -> Client {
    Client::new(
        server.base_url().to_string(),
        "user".to_string(),
        "password".to_string(),
        "test".to_string(),
    )
}

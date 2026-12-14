//! Shared test infrastructure for the blackbird workspace.
//!
//! This crate holds the pieces that tests in several crates need and that
//! don't depend on any blackbird crate: a mock Subsonic HTTP server, the
//! Subsonic response envelopes it serves, temporary directories that clean up
//! after themselves, and a way to run a future to completion. It depends on
//! nothing internal, so even `blackbird-subsonic` can use it without a
//! dependency cycle.

mod mock_server;
pub use mock_server::{MockServer, Request};

pub mod envelope;

mod test_dir;
pub use test_dir::TestDir;

use std::net::TcpListener;

/// Runs a future to completion on a fresh current-thread runtime.
pub fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build the test runtime")
        .block_on(future)
}

/// Returns a base URL on which nothing listens, so that every connection to
/// it is refused.
pub fn unreachable_base_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("failed to bind a test listener");
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    base_url
}

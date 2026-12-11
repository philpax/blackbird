//! Test helpers for building an [`App`].

use std::ops::{Deref, DerefMut};

use blackbird_core::{self as bc, test_support::LogicReceivers};
use blackbird_test_support::{MockServer, TestDir};

use crate::{app::App, config::Config, cover_art::CoverArtCache, log_buffer::LogBuffer};

/// An [`App`] for tests, along with the resources it uses that must outlive
/// it. Dereferences to the app.
pub(crate) struct TestApp {
    app: App,
    /// The server the app's logic talks to, which never responds, so that
    /// the logic's requests (starting with its initial fetch) stay in flight
    /// rather than failing and reporting errors partway through a test.
    _server: MockServer,
    /// Holds the cover art cache and the config file, so that tests don't
    /// touch the user's real cache or config.
    _dir: TestDir,
}

impl Deref for TestApp {
    type Target = App;

    fn deref(&self) -> &App {
        &self.app
    }
}

impl DerefMut for TestApp {
    fn deref_mut(&mut self) -> &mut App {
        &mut self.app
    }
}

/// Builds an `App` with the default config, except that the sidebar is
/// disabled, so that layout tests start from the plain library geometry.
/// The library is marked loaded, so that the loading screen isn't drawn.
pub(crate) fn test_app() -> TestApp {
    let server = MockServer::never_responding();
    let dir = TestDir::new();

    let (args, receivers) = bc::LogicArgs::for_test(server.base_url());
    let LogicReceivers {
        cover_art_loaded_rx,
        lyrics_loaded_rx,
        similar_songs_loaded_rx,
        library_populated_rx,
        track_updated_rx,
    } = receivers;
    let logic = bc::Logic::new(args);
    let playback_to_logic_rx = logic.subscribe_to_playback_events();
    let mut app = App::new(
        Config::default(),
        dir.join("config.toml"),
        logic,
        playback_to_logic_rx,
        CoverArtCache::new(cover_art_loaded_rx, dir.join("album-art-cache")),
        lyrics_loaded_rx,
        similar_songs_loaded_rx,
        library_populated_rx,
        track_updated_rx,
        LogBuffer::new(),
    );
    app.logic
        .get_state()
        .write()
        .unwrap()
        .library
        .has_loaded_all_tracks = true;
    app.config.layout.base.sidebar.enabled = false;

    TestApp {
        app,
        _server: server,
        _dir: dir,
    }
}

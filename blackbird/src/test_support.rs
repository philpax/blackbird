//! Test helpers for building an [`App`] and drawing it.

use std::ops::{Deref, DerefMut};

use blackbird_client_shared::cover_art_cache;
use blackbird_core as bc;
use blackbird_test_support::{MockServer, TestDir};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

use crate::{app::App, config::Config, log_buffer::LogBuffer};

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

impl TestApp {
    /// Draws a frame `width` by `height` cells the way the event loop does,
    /// and returns what was drawn.
    pub fn render(&mut self, width: u16, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| self.app.draw(frame)).unwrap();
        terminal.backend().buffer().clone()
    }
}

/// The text drawn in `buffer`, a line per row.
pub(crate) fn screen_text(buffer: &Buffer) -> String {
    let width = usize::from(buffer.area.width.max(1));
    buffer
        .content()
        .chunks(width)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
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

    let (logic, receivers) = bc::Logic::new(bc::LogicArgs::for_test(server.base_url()));
    let mut app = App::new(
        Config::default(),
        dir.join("config.toml"),
        logic,
        receivers,
        Some(cover_art_cache::create_disk_cache_dir(dir.join("album-art-cache")).unwrap()),
        LogBuffer::new(),
    );
    app.logic.set_library_loaded(true);
    app.config.sidebar_mut().enabled = false;

    TestApp {
        app,
        _server: server,
        _dir: dir,
    }
}

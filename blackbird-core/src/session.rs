//! The connection to one server, and what the tasks working for it share.
//!
//! A [`Session`] is replaced as a whole when the server settings change.
//! Replacing it retires the old one: its tasks stop writing to the state (they
//! check [`TaskContext::write_state`] under the state lock), and the events
//! they send to the main thread go nowhere, as the receiver went with the
//! session.
use std::{
    path::Path,
    sync::{
        Arc, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
};

use blackbird_shared::config::Server;
use blackbird_state::TrackId;
use blackbird_subsonic as bs;

use crate::{
    AppState, deliver, error::ErrorReporter, in_flight::InFlight, library_cache::LibraryCache,
    playback_thread::PlaybackThread, queue::LoadFailure,
};

/// The name blackbird identifies itself to the server with.
const CLIENT_NAME: &str = "blackbird";

/// What a session's tasks tell the main thread, which handles it on the next
/// [`Logic::update`](crate::Logic::update).
pub(crate) enum Internal {
    /// The server was reached and the playback thread started.
    PlaybackReady(PlaybackThread),
    /// The library was replaced, which may have changed the queue.
    LibraryReplaced,
    /// The queue target failed to load, and should be skipped if it still is
    /// the target.
    LoadFailed(LoadFailure),
    /// A track's audio was added to the cache.
    TrackCached,
}

/// Everything that belongs to the connection to one server. Replaced as a
/// whole when the server settings change, so that nothing carries over.
pub(crate) struct Session {
    pub tasks: TaskContext,
    pub events: Receiver<Internal>,
    /// The playback thread, once the server has been reached.
    pub playback_thread: Option<PlaybackThread>,
    pub library_cache: Option<LibraryCache>,
    pub lyrics_requests: InFlight<TrackId>,
    pub similar_requests: InFlight<TrackId>,
}

impl Session {
    pub fn new(
        server: Server,
        library_cache_dir: Option<&Path>,
        state: Arc<RwLock<AppState>>,
        errors: ErrorReporter,
    ) -> Self {
        let library_cache =
            library_cache_dir.map(|dir| LibraryCache::new(dir, &server.base_url, &server.username));
        let client = bs::Client::new(
            server.base_url,
            server.username,
            server.password,
            CLIENT_NAME.to_string(),
        );
        let (tasks, events) = TaskContext::new(client, server.transcode, state, errors);
        Self {
            tasks,
            events,
            playback_thread: None,
            library_cache,
            lyrics_requests: InFlight::default(),
            similar_requests: InFlight::default(),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.tasks.retire();
    }
}

/// What the tasks of a session share.
#[derive(Clone)]
pub(crate) struct TaskContext {
    pub client: Arc<bs::Client>,
    /// Whether to have the server transcode tracks before streaming them.
    pub transcode: bool,
    state: Arc<RwLock<AppState>>,
    pub errors: ErrorReporter,
    events: Sender<Internal>,
    current: Arc<AtomicBool>,
}

impl TaskContext {
    /// Creates the context of a new session, with the receiver of the events
    /// its tasks send.
    pub fn new(
        client: bs::Client,
        transcode: bool,
        state: Arc<RwLock<AppState>>,
        errors: ErrorReporter,
    ) -> (Self, Receiver<Internal>) {
        let (events, events_rx) = mpsc::channel();
        let tasks = Self {
            client: Arc::new(client),
            transcode,
            state,
            errors,
            events,
            current: Arc::new(AtomicBool::new(true)),
        };
        (tasks, events_rx)
    }

    /// Locks the state for writing, unless the session has been retired, in
    /// which case its tasks must leave the state alone. The check is made
    /// under the lock, so that a replacement of the session can't interleave
    /// between the check and the write.
    pub fn write_state(&self) -> Option<RwLockWriteGuard<'_, AppState>> {
        let st = self.state.write().unwrap();
        self.current.load(Ordering::SeqCst).then_some(st)
    }

    /// Reads the state. Unlike writes, reads are fine from a retired session.
    pub fn read_state(&self) -> RwLockReadGuard<'_, AppState> {
        self.state.read().unwrap()
    }

    /// Tells the main thread about `event`.
    pub fn notify(&self, event: Internal) {
        deliver(&self.events, event, "an internal event");
    }

    /// Whether the session has been retired. Only for skipping work early:
    /// the session can be retired right after this returns `false`, so writes
    /// must go through [`Self::write_state`].
    pub fn is_retired(&self) -> bool {
        !self.current.load(Ordering::SeqCst)
    }

    /// Stops the session's tasks from writing to the state.
    pub fn retire(&self) {
        self.current.store(false, Ordering::SeqCst);
    }
}

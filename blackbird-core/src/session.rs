//! The connection to one server, and what the tasks working for it share.
//!
//! Everything that is a fact about the server (whether it could be reached,
//! the playback thread started once it was, its OpenSubsonic extensions, and
//! why its library couldn't be loaded) lives here rather than in the shared
//! [`AppState`], so that it goes with the session.
//!
//! A [`Session`] is replaced as a whole when the server settings change.
//! Replacing it retires the old one: its tasks stop writing to the state (they
//! check [`TaskContext::write_state`] under the state lock) and answering
//! frontends (see [`TaskContext::deliver`]), and the events that they and the
//! playback thread send to the main thread go nowhere, as the receivers went
//! with the session.
use std::{
    path::Path,
    sync::{
        Arc, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
};

use blackbird_shared::config::Server;
use blackbird_state::TrackId;
use blackbird_subsonic as bs;

use crate::{
    AppState, deliver,
    error::{ErrorReporter, LogicError},
    in_flight::InFlight,
    library_cache::LibraryCache,
    playback_thread::{PlaybackThread, PlaybackToLogicMessage, PlaybackToLogicTx},
    queue::LoadFailure,
    scrobble::{PlayCountRefresh, PlayCountRefreshSchedule},
};

/// The name blackbird identifies itself to the server with.
const CLIENT_NAME: &str = "blackbird";

/// What a session's tasks tell the main thread, which handles it on the next
/// [`Logic::update`](crate::Logic::update).
pub(crate) enum Internal {
    /// The server was reached and the playback thread started.
    PlaybackReady(PlaybackThread),
    /// The server couldn't be reached, for this reason.
    Unreachable(String),
    /// The library couldn't be loaded from either the cache or the server,
    /// for this reason.
    LibraryLoadFailed(String),
    /// The library was replaced, which may have changed the queue.
    LibraryReplaced,
    InitialFetchFinished,
    PlayCountsChanged,
    PlayCountRefreshFinished {
        refresh: PlayCountRefresh,
        succeeded: bool,
    },
    /// The queue target failed to load, and should be skipped if it still is
    /// the target.
    LoadFailed(LoadFailure),
    /// A track's audio was added to the cache, so that the next download can
    /// begin.
    TrackCached,
}

/// Where the connection to the server stands.
pub(crate) enum Connection {
    /// The server hasn't been reached yet. Plays wait for it.
    Connecting,
    /// The server was reached, and the playback thread started.
    Ready(PlaybackThread),
    /// The server couldn't be reached, for this reason. The library may still
    /// be shown from the cache, but nothing can be played.
    Unreachable(String),
}

/// Everything that belongs to the connection to one server. Replaced as a
/// whole when the server settings change, so that nothing carries over.
pub(crate) struct Session {
    pub tasks: TaskContext,
    pub events: Receiver<Internal>,
    pub playback_events: Receiver<PlaybackToLogicMessage>,
    pub connection: Connection,
    /// Why the library couldn't be loaded, from either the cache or the
    /// server, if it couldn't.
    pub library_load_error: Option<String>,
    pub library_cache: Option<LibraryCache>,
    pub lyrics_requests: InFlight<TrackId>,
    pub similar_requests: InFlight<TrackId>,
    pub play_count_refresh: PlayCountRefreshSchedule,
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
        let (tasks, events, playback_events) =
            TaskContext::new(client, server.transcode, state, errors);
        Self {
            tasks,
            events,
            playback_events,
            connection: Connection::Connecting,
            library_load_error: None,
            library_cache,
            lyrics_requests: InFlight::default(),
            similar_requests: InFlight::default(),
            play_count_refresh: PlayCountRefreshSchedule::default(),
        }
    }
}

impl Session {
    /// The playback thread, once the server has been reached.
    pub fn playback_thread(&self) -> Option<&PlaybackThread> {
        match &self.connection {
            Connection::Ready(playback_thread) => Some(playback_thread),
            Connection::Connecting | Connection::Unreachable(_) => None,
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
    /// The server's OpenSubsonic extensions, once fetched.
    pub extensions: Arc<ServerExtensions>,
    state: Arc<RwLock<AppState>>,
    pub errors: ErrorReporter,
    events: Sender<Internal>,
    /// Where the session's playback thread sends its events.
    pub playback_events: PlaybackToLogicTx,
    current: Arc<AtomicBool>,
}

impl TaskContext {
    /// Creates the context of a new session, with the receivers of the events
    /// that its tasks and its playback thread send.
    pub fn new(
        client: bs::Client,
        transcode: bool,
        state: Arc<RwLock<AppState>>,
        errors: ErrorReporter,
    ) -> (Self, Receiver<Internal>, Receiver<PlaybackToLogicMessage>) {
        let (events, events_rx) = mpsc::channel();
        let (playback_events, playback_events_rx) = mpsc::channel();
        let tasks = Self {
            client: Arc::new(client),
            transcode,
            extensions: Arc::default(),
            state,
            errors,
            events,
            playback_events,
            current: Arc::new(AtomicBool::new(true)),
        };
        (tasks, events_rx, playback_events_rx)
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

    pub fn notify(&self, event: Internal) {
        deliver(&self.events, event, "an internal event");
    }

    /// Delivers `value`, the answer to a frontend's request, over `tx`,
    /// unless the session has been retired: the new server's same id may name
    /// something else.
    pub fn deliver<T>(&self, tx: &Sender<T>, value: T, what: &str) {
        if self.is_retired() {
            tracing::debug!("Dropping {what}: the server changed");
            return;
        }
        deliver(tx, value, what);
    }

    /// Reports the failure of a frontend's request, unless the session has
    /// been retired, as its answer isn't delivered either.
    pub fn report_unanswered(&self, error: LogicError) {
        if !self.is_retired() {
            self.errors.report(error);
        }
    }

    /// Whether the session has been retired. Only for skipping work: the
    /// session can be retired right after this returns `false`, so writes
    /// must go through [`Self::write_state`].
    pub fn is_retired(&self) -> bool {
        !self.current.load(Ordering::SeqCst)
    }

    /// Stops the session's tasks from writing to the state.
    pub fn retire(&self) {
        self.current.store(false, Ordering::SeqCst);
    }
}

/// The OpenSubsonic extension that provides `getLyricsBySongId`.
pub(crate) const LYRICS_EXTENSION: &str = "songLyrics";

/// The OpenSubsonic extension that provides `getSonicSimilarTracks`.
pub(crate) const SONIC_SIMILARITY_EXTENSION: &str = "sonicSimilarity";

/// The OpenSubsonic extensions a server advertises. They are fetched once per
/// session, and read without the state lock.
#[derive(Default)]
pub(crate) struct ServerExtensions(OnceLock<Vec<bs::OpenSubsonicExtension>>);

impl ServerExtensions {
    /// Records the extensions the server advertises. Only the first call has
    /// an effect.
    pub fn set(&self, extensions: Vec<bs::OpenSubsonicExtension>) {
        if self.0.set(extensions).is_err() {
            tracing::warn!("Ignoring a second list of OpenSubsonic extensions");
        }
    }

    /// Whether the server is known to advertise the extension `name`.
    pub fn supports(&self, name: &str) -> bool {
        self.0
            .get()
            .is_some_and(|extensions| advertises(extensions, name))
    }

    /// Whether the server may support the extension `name`: it does if it
    /// advertises it, and it may while its extensions aren't known yet.
    pub fn may_support(&self, name: &str) -> bool {
        self.0
            .get()
            .is_none_or(|extensions| advertises(extensions, name))
    }
}

fn advertises(extensions: &[bs::OpenSubsonicExtension], name: &str) -> bool {
    extensions.iter().any(|extension| extension.name == name)
}

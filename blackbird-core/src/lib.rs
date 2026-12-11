pub mod util;

pub use blackbird_state;
use blackbird_state::{AlbumId, CoverArtId, Track, TrackId};
use blackbird_subsonic as bs;
use smol_str::SmolStr;

use std::{
    ops::Deref,
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::Duration,
};

mod audio;
pub use audio::{AudioSettings, ReplayGainSettings};

#[cfg(feature = "audio")]
mod playback_source;
mod playback_thread;
use playback_thread::{LogicToPlaybackMessage, PlaybackThread, PlaybackThreadSendHandle};
pub use playback_thread::{PlaybackState, PlaybackToLogicMessage, PlaybackToLogicRx};

mod tokio_thread;
use tokio_thread::TokioThread;

mod in_flight;
use in_flight::InFlight;

pub(crate) mod queue;
pub use queue::QueueWindow;
use queue::{GroupDirection, LoadFailure};

mod app_state;
use app_state::{AppState, ScrobbleState};
pub use app_state::{PlaybackMode, SortOrder, TrackAndPosition};

mod error;
pub use error::AppStateError;
use error::ErrorReporter;

mod lyrics;
pub use lyrics::{LyricLine, Lyrics};

mod library;
pub use library::{Library, LibraryGeneration};

mod initial_fetch;
use initial_fetch::{Generation, InitialFetch};

mod library_cache;
use library_cache::LibraryCache;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub struct Logic {
    // N.B. `playback_thread` must be declared before `tokio_thread` so that it
    // drops first. `TokioThread` drop blocks while spawned tasks (which hold
    // `PlaybackThreadSendHandle` clones) complete; if that runs before
    // `PlaybackThread::Drop` sends `Shutdown`, audio keeps playing until the
    // runtime finishes shutting down.
    playback_thread: Option<PlaybackThread>,
    tokio_thread: TokioThread,

    /// Broadcast channel for playback events. Owned by `Logic` so that
    /// subscribers (media controls, TUI event loop) can be created before the
    /// playback thread exists, and survive across thread restarts.
    playback_event_tx: tokio::sync::broadcast::Sender<PlaybackToLogicMessage>,
    playback_to_logic_rx: PlaybackToLogicRx,

    /// Slot where the async `initial_fetch` task deposits a newly created
    /// `PlaybackThread` once the server connection succeeds. `update()` moves
    /// it into `self.playback_thread` on the main thread.
    playback_thread_slot: Arc<std::sync::Mutex<Option<PlaybackThread>>>,
    /// Set by the async `initial_fetch` task whenever it replaces the library.
    /// A restored track may start loading before the queue exists, and a
    /// refreshed library may change the queue, so `update()` re-establishes
    /// what depends on the queue on the main thread.
    library_replaced: Arc<AtomicBool>,
    /// Bumped whenever the server settings change, so that a stale
    /// `initial_fetch` run (or track load) stops touching the state.
    library_generation: Arc<AtomicU64>,
    /// Where the library cache is kept, if caching is enabled.
    library_cache_dir: Option<PathBuf>,

    logic_request_tx: LogicRequestHandle,
    logic_request_rx: Receiver<LogicRequestMessage>,
    /// Track loads that failed for the queue target, which the target is
    /// skipped past on the main thread.
    load_failed_tx: Sender<LoadFailure>,
    load_failed_rx: Receiver<LoadFailure>,

    cover_art_loaded_tx: Sender<CoverArt>,
    lyrics_loaded_tx: Sender<LyricsData>,
    similar_songs_loaded_tx: Sender<SimilarSongsData>,
    library_populated_tx: Sender<()>,
    track_updated_tx: Sender<()>,
    errors: ErrorReporter,

    state: Arc<RwLock<AppState>>,
    session: Session,
}

/// The name blackbird identifies itself to the server with.
const CLIENT_NAME: &str = "blackbird";

/// How to reach a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSettings {
    pub base_url: String,
    pub username: String,
    pub password: String,
    /// Whether to have the server transcode tracks before streaming them.
    pub transcode: bool,
}

/// Everything that belongs to the connection to one server. Replaced as a
/// whole when the server settings change, so that nothing carries over.
struct Session {
    client: Arc<bs::Client>,
    transcode: bool,
    library_cache: Option<LibraryCache>,
    lyrics_requests: InFlight<TrackId>,
    similar_requests: InFlight<TrackId>,
}

impl Session {
    fn new(server: ServerSettings, library_cache_dir: Option<&Path>) -> Self {
        let library_cache =
            library_cache_dir.map(|dir| LibraryCache::new(dir, &server.base_url, &server.username));
        let client = Arc::new(bs::Client::new(
            server.base_url,
            server.username,
            server.password,
            CLIENT_NAME.to_string(),
        ));
        Self {
            client,
            transcode: server.transcode,
            library_cache,
            lyrics_requests: InFlight::default(),
            similar_requests: InFlight::default(),
        }
    }
}

/// Delivers `value` to a client over `tx`. The client may stop listening
/// while tasks are still running (e.g. during shutdown), in which case
/// nothing needs the value any more.
pub(crate) fn deliver<T>(tx: &Sender<T>, value: T, what: &str) {
    if tx.send(value).is_err() {
        tracing::debug!("Dropping {what}: the client stopped listening");
    }
}

/// A transport request: what a frontend asks of playback. Handled by
/// [`Logic::handle`] directly, or sent from another thread (e.g. by media
/// controls) through a [`LogicRequestHandle`] and handled on the next
/// [`Logic::update`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicRequestMessage {
    PlayCurrent,
    PauseCurrent,
    ToggleCurrent,
    StopCurrent,
    /// Seek to a position in the current track. Rapid seeks are debounced.
    Seek(Duration),
    /// Seek to a position without debouncing, so that it is applied however
    /// soon after the previous seek it comes (e.g. on releasing a scrub bar).
    SeekImmediate(Duration),
    /// Seek forwards (positive) or backwards (negative) from the current
    /// position.
    SeekBy {
        seconds: i64,
    },
    Next,
    /// Go to the previous track, or restart the current one if it has been
    /// playing for a few seconds.
    Previous,
    NextGroup,
    PreviousGroup,
}

/// Sends transport requests to a [`Logic`] from another thread.
#[derive(Clone)]
pub struct LogicRequestHandle(Sender<LogicRequestMessage>);
impl LogicRequestHandle {
    /// Sends a request to the `Logic`. Requests sent after it has been
    /// dropped (e.g. by media controls during shutdown) are discarded.
    pub fn send(&self, message: LogicRequestMessage) {
        if self.0.send(message).is_err() {
            tracing::debug!("Dropping a request for a logic that has shut down");
        }
    }
}

#[derive(Debug, Clone)]
pub struct CoverArt {
    pub cover_art_id: CoverArtId,
    pub cover_art: Vec<u8>,
    /// The size that was requested from the server, or `None` for full resolution.
    pub requested_size: Option<usize>,
}

/// How many albums either side of the next track's album have their cover
/// art kept warm, approximating a page of albums.
pub(crate) const NEXT_TRACK_SURROUNDING_GROUPS: usize = 3;

#[derive(Debug, Clone)]
pub struct LyricsData {
    pub track_id: TrackId,
    /// `None` if the track has no lyrics, or they couldn't be fetched.
    pub lyrics: Option<Lyrics>,
}

#[derive(Debug, Clone)]
pub struct SimilarSongsData {
    pub track_id: TrackId,
    /// The similar tracks, which need not be in the library. Empty if the
    /// fetch failed, which is reported as an [`AppStateError`].
    pub similar: Vec<Track>,
}

#[derive(Debug, Clone)]
pub struct TrackDisplayDetails {
    pub album_id: AlbumId,
    pub album_name: SmolStr,
    pub album_artist: SmolStr,
    pub cover_art_id: Option<CoverArtId>,
    pub track_id: TrackId,
    pub track_title: SmolStr,
    pub track_artist: Option<SmolStr>,
    pub track_duration: Duration,
    pub track_position: Duration,
    pub show_time: bool,
    pub starred: bool,
    pub play_count: Option<u64>,
}
impl TrackDisplayDetails {
    pub fn from_track_and_position(
        track_and_position: &TrackAndPosition,
        library: &Library,
    ) -> Option<TrackDisplayDetails> {
        let track = library.track(&track_and_position.track_id)?;
        let album = library.album(track.album_id.as_ref()?)?;
        Some(TrackDisplayDetails {
            album_id: album.id.clone(),
            album_name: album.name.clone(),
            album_artist: album.artist.clone(),
            cover_art_id: album.cover_art_id.clone(),
            track_id: track.id.clone(),
            track_title: track.title.clone(),
            track_artist: track.artist.clone(),
            track_duration: Duration::from_secs(track.duration.unwrap_or(1) as u64),
            track_position: track_and_position.position,
            show_time: true,
            starred: track.starred,
            play_count: track.play_count,
        })
    }

    /// Returns the artist name, or the album artist if the track artist is not set.
    pub fn artist(&self) -> &str {
        self.track_artist.as_deref().unwrap_or(&self.album_artist)
    }

    /// Sets whether to show the time in the string report.
    pub fn set_show_time(mut self, show_time: bool) -> Self {
        self.show_time = show_time;
        self
    }

    /// Assumes a position of 0
    pub fn from_track_id(track_id: &TrackId, library: &Library) -> Option<TrackDisplayDetails> {
        TrackDisplayDetails::from_track_and_position(
            &TrackAndPosition {
                track_id: track_id.clone(),
                position: Duration::from_secs(0),
            },
            library,
        )
    }

    /// Returns a string representation of the track, including the album artist, track title, and duration,
    /// or the track ID if no information is available.
    pub fn string_report_without_time(track_id: &TrackId, library: &Library) -> String {
        TrackDisplayDetails::from_track_id(track_id, library)
            .map(|i| i.set_show_time(false).to_string())
            .unwrap_or_else(|| format!("unknown track {track_id}"))
    }
}
impl std::fmt::Display for TrackDisplayDetails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let artist = self.artist();
        write!(f, "{} - {}", artist, self.track_title)?;
        if artist != self.album_artist {
            write!(f, " ({})", self.album_artist)?;
        }
        if self.show_time {
            write!(
                f,
                " [{}/{}]",
                util::seconds_to_hms_string(self.track_position.as_secs() as u32, false),
                util::seconds_to_hms_string(self.track_duration.as_secs() as u32, false)
            )?;
        }
        Ok(())
    }
}

pub struct LogicArgs {
    pub server: ServerSettings,
    pub audio: AudioSettings,
    pub sort_order: SortOrder,
    pub playback_mode: PlaybackMode,
    pub last_playback: Option<(TrackId, Duration)>,
    /// The directory to keep the library cache in, or `None` to always fetch
    /// the library from the server before showing it.
    pub library_cache_dir: Option<PathBuf>,
}

/// The receiving ends of the channels a [`Logic`] delivers to, returned by
/// [`Logic::new`]. Dropping one makes the logic's sends on that channel fail
/// quietly, as they do once a client stops listening.
pub struct LogicReceivers {
    /// Cover art as it is fetched.
    pub cover_art_loaded_rx: Receiver<CoverArt>,
    /// Lyrics as they are fetched.
    pub lyrics_loaded_rx: Receiver<LyricsData>,
    /// Similar songs as they are fetched.
    pub similar_songs_loaded_rx: Receiver<SimilarSongsData>,
    /// A notification each time the library has been (re)populated.
    pub library_populated_rx: Receiver<()>,
    /// A notification each time track details changed (e.g. a play count).
    pub track_updated_rx: Receiver<()>,
    /// Failures, as they happen.
    pub error_rx: Receiver<AppStateError>,
}

impl Logic {
    /// Starts the logic, returning it with the receivers for what it
    /// delivers (cover art, lyrics, similar songs, notifications, and
    /// errors), which the client drains.
    pub fn new(
        LogicArgs {
            server,
            audio,
            sort_order,
            playback_mode,
            last_playback,
            library_cache_dir,
        }: LogicArgs,
    ) -> (Self, LogicReceivers) {
        let (cover_art_loaded_tx, cover_art_loaded_rx) = mpsc::channel();
        let (lyrics_loaded_tx, lyrics_loaded_rx) = mpsc::channel();
        let (similar_songs_loaded_tx, similar_songs_loaded_rx) = mpsc::channel();
        let (library_populated_tx, library_populated_rx) = mpsc::channel();
        let (track_updated_tx, track_updated_rx) = mpsc::channel();
        let (error_tx, error_rx) = mpsc::channel();
        let receivers = LogicReceivers {
            cover_art_loaded_rx,
            lyrics_loaded_rx,
            similar_songs_loaded_rx,
            library_populated_rx,
            track_updated_rx,
            error_rx,
        };

        let mut state = AppState::new(audio, sort_order, playback_mode);
        // Scroll the UI to the last played track.
        if let Some((track_id, _)) = &last_playback {
            state.scroll_target = Some(track_id.clone());
        }
        let state = Arc::new(RwLock::new(state));
        let session = Session::new(server, library_cache_dir.as_deref());

        let tokio_thread = TokioThread::new();

        // Create the broadcast channel for playback events. The playback thread
        // is created later (after a successful server connection), but
        // subscribers need to exist from startup.
        let (playback_event_tx, playback_to_logic_rx) =
            tokio::sync::broadcast::channel::<PlaybackToLogicMessage>(100);

        let (logic_request_tx, logic_request_rx) =
            std::sync::mpsc::channel::<LogicRequestMessage>();
        let (load_failed_tx, load_failed_rx) = std::sync::mpsc::channel();

        let logic = Logic {
            tokio_thread,

            playback_thread: None,
            playback_event_tx,
            playback_to_logic_rx,
            playback_thread_slot: Arc::new(std::sync::Mutex::new(None)),
            library_replaced: Arc::new(AtomicBool::new(false)),
            library_generation: Arc::new(AtomicU64::new(0)),
            library_cache_dir,

            logic_request_tx: LogicRequestHandle(logic_request_tx),
            logic_request_rx,
            load_failed_tx,
            load_failed_rx,

            cover_art_loaded_tx,
            lyrics_loaded_tx,
            similar_songs_loaded_tx,
            library_populated_tx,
            track_updated_tx,
            errors: ErrorReporter::new(error_tx),

            state,
            session,
        };
        logic.initial_fetch(last_playback);
        (logic, receivers)
    }

    /// Processes pending events from the playback thread and logic request
    /// channels. Returns `true` if any events were processed (i.e. state may
    /// have changed).
    pub fn update(&mut self) -> bool {
        let mut changed = false;

        // Check if the async initial_fetch deposited a playback thread.
        if self.playback_thread.is_none()
            && let Some(pt) = self.playback_thread_slot.lock().unwrap().take()
        {
            self.playback_thread = Some(pt);
            changed = true;
            self.load_pending_target();
        }

        if self.library_replaced.swap(false, Ordering::SeqCst) {
            self.refresh_after_library_replaced();
            changed = true;
        }

        while let Ok(event) = self.playback_to_logic_rx.try_recv() {
            changed = true;
            match event {
                PlaybackToLogicMessage::TrackStarted(track_and_position) => {
                    tracing::debug!(
                        "TrackStarted: {}",
                        TrackDisplayDetails::string_report_without_time(
                            &track_and_position.track_id,
                            &self.library(),
                        )
                    );
                    {
                        let mut st = self.write_state();
                        st.started_loading_track = None;
                        st.queue.track_started(&track_and_position.track_id);
                        st.scrobble_state =
                            ScrobbleState::for_track(track_and_position.track_id.clone());
                        st.current_track_and_position = Some(track_and_position);
                    }
                    self.ensure_cache_window();
                }
                PlaybackToLogicMessage::PositionChanged(track_and_duration) => {
                    self.write_state().current_track_and_position =
                        Some(track_and_duration.clone());
                    self.update_scrobble_state(&track_and_duration);
                }
                PlaybackToLogicMessage::TrackEnded => {
                    tracing::debug!("TrackEnded: scheduling advance to next track");
                    self.handle_track_end_advance();
                }
                PlaybackToLogicMessage::FailedToPlayTrack(track_id, error) => {
                    self.errors
                        .report(AppStateError::DecodeTrackFailed { track_id, error });
                    self.schedule_next_track();
                }
                PlaybackToLogicMessage::FailedToQueueNextTrack(track_id, error) => {
                    self.errors
                        .report(AppStateError::DecodeTrackFailed { track_id, error });
                }
                PlaybackToLogicMessage::PlaybackUnavailable(error) => {
                    self.write_state().started_loading_track = None;
                    self.errors
                        .report(AppStateError::AudioUnavailable { error });
                }
                PlaybackToLogicMessage::PlaybackStateChanged(s) => {
                    self.write_state().playback_state = s;
                }
            }
        }

        while let Ok(failure) = self.load_failed_rx.try_recv() {
            changed = true;
            self.skip_failed_target(failure);
        }

        while let Ok(request) = self.logic_request_rx.try_recv() {
            changed = true;
            self.handle(request);
        }

        self.append_gapless_next();

        changed
    }
}
impl Logic {
    /// Carries out a transport request.
    pub fn handle(&self, request: LogicRequestMessage) {
        tracing::debug!("Handling {request:?}");
        match request {
            LogicRequestMessage::PlayCurrent => self.play_current(),
            LogicRequestMessage::PauseCurrent => self.pause_current(),
            LogicRequestMessage::ToggleCurrent => self.toggle_current(),
            LogicRequestMessage::StopCurrent => self.stop_current(),
            LogicRequestMessage::Seek(position) => self.seek_current(position),
            LogicRequestMessage::SeekImmediate(position) => self.seek_current_immediate(position),
            LogicRequestMessage::SeekBy { seconds } => self.seek_by(seconds),
            LogicRequestMessage::Next => self.schedule_next_track(),
            LogicRequestMessage::Previous => self.previous(),
            LogicRequestMessage::NextGroup => self.schedule_group(GroupDirection::Next),
            LogicRequestMessage::PreviousGroup => self.schedule_group(GroupDirection::Previous),
        }
    }

    fn play_current(&self) {
        if self.resume_after_stop() {
            return;
        }
        self.send_to_playback(LogicToPlaybackMessage::Play);
    }

    fn pause_current(&self) {
        self.send_to_playback(LogicToPlaybackMessage::Pause);
    }

    fn toggle_current(&self) {
        if self.resume_after_stop() {
            return;
        }
        self.send_to_playback(LogicToPlaybackMessage::TogglePlayback);
    }

    /// `stop()` drops the loaded track on the playback thread, so play or
    /// toggle while stopped has nothing to unpause and stays silent.
    /// Reschedule the queued current track so it plays again. Returns `true`
    /// when a resume was scheduled.
    fn resume_after_stop(&self) -> bool {
        if self.get_playback_state() != PlaybackState::Stopped {
            return false;
        }
        let Some(target) = self.read_state().queue.current_target().cloned() else {
            return false;
        };
        self.schedule_play_track(&target);
        true
    }

    fn stop_current(&self) {
        self.send_to_playback(LogicToPlaybackMessage::StopPlayback);
    }

    fn seek_current(&self, position: Duration) {
        self.apply_seek_to_state(position);
        self.send_to_playback(LogicToPlaybackMessage::Seek(position));
    }

    fn seek_current_immediate(&self, position: Duration) {
        self.apply_seek_to_state(position);
        self.send_to_playback(LogicToPlaybackMessage::SeekImmediate(position));
    }

    /// Optimistically updates the displayed position so the UI reflects the
    /// seek target immediately, even if the playback thread's debounce delays
    /// the actual hardware seek.
    ///
    /// A seek back to the very start is treated as a restart of the track,
    /// which begins a new listening session for scrobbling purposes. Without
    /// this, a rewound track that had already scrobbled would never scrobble
    /// again, as the seek does not go through `TrackStarted`.
    fn apply_seek_to_state(&self, position: Duration) {
        let mut st = self.write_state();
        let Some(tap) = &mut st.current_track_and_position else {
            return;
        };
        tap.position = position;
        let track_id = tap.track_id.clone();
        if position == Duration::ZERO {
            st.scrobble_state = ScrobbleState::for_track(track_id);
        }
    }

    fn seek_by(&self, seconds: i64) {
        let Some(position) = self.get_playing_position() else {
            return;
        };
        let delta = Duration::from_secs(seconds.unsigned_abs());
        self.seek_current(if seconds > 0 {
            position + delta
        } else {
            position.saturating_sub(delta)
        });
    }

    fn previous(&self) {
        // If we're past 5 seconds of the track, seek to the start instead of going to previous track
        // I bristle a little at pulling in unnecessary information just to get the position / duration,
        // but this is getting called once every few minutes, so I'll get over it.
        if let Some(details) = self.get_track_display_details()
            && details.track_position > Duration::from_secs(5)
        {
            self.seek_current(Duration::from_secs(0));
            return;
        }
        self.schedule_previous_track();
    }
}
impl Logic {
    pub fn request_handle(&self) -> LogicRequestHandle {
        self.logic_request_tx.clone()
    }
    pub fn subscribe_to_playback_events(&self) -> PlaybackToLogicRx {
        self.playback_event_tx.subscribe()
    }
}
impl Logic {
    pub fn request_cover_art(&self, cover_art_id: &CoverArtId, size: Option<usize>) {
        let client = self.session.client.clone();
        let errors = self.errors.clone();
        let cover_art_id = cover_art_id.clone();
        let cover_art_loaded_tx = self.cover_art_loaded_tx.clone();
        self.tokio_thread.spawn(async move {
            match client.get_cover_art(cover_art_id.0.as_str(), size).await {
                Ok(cover_art) => {
                    deliver(
                        &cover_art_loaded_tx,
                        CoverArt {
                            cover_art_id,
                            cover_art,
                            requested_size: size,
                        },
                        "cover art",
                    );
                }
                Err(e) => errors.report(AppStateError::CoverArtFetchFailed {
                    cover_art_id,
                    error: e.to_string(),
                }),
            }
        });
    }

    pub fn set_track_starred(&self, track_id: &TrackId, starred: bool) {
        self.set_starred(StarItem::Track(track_id.clone()), starred);
    }

    pub fn set_album_starred(&self, album_id: &AlbumId, starred: bool) {
        self.set_starred(StarItem::Album(album_id.clone()), starred);
    }

    /// Stars or unstars `item` on the server. The library is updated
    /// immediately to avoid latency, assuming that the server will confirm
    /// the change, and rolled back if it doesn't.
    fn set_starred(&self, item: StarItem, starred: bool) {
        let client = self.session.client.clone();
        let state = self.state.clone();
        let generation = Generation::current(&self.library_generation);
        let track_updated_tx = self.track_updated_tx.clone();
        let errors = self.errors.clone();
        let playback_tx = self.playback_thread.as_ref().map(|pt| pt.send_handle());

        self.tokio_thread.spawn(async move {
            let Ok(previous) = item.apply(&state, &generation, starred, playback_tx.as_ref())
            else {
                return;
            };
            // Notify clients that the optimistic update landed. Without this, a
            // render that ran between this spawn and the state write above
            // rebuilt the library cache from stale data and marked it clean,
            // leaving the heart stuck on the old value until an unrelated event
            // dirtied it again.
            deliver(&track_updated_tx, (), "a track update");

            let result = if starred {
                client.star([item.target()]).await
            } else {
                client.unstar([item.target()]).await
            };
            let Err(e) = result else {
                return;
            };

            let rollback = match previous {
                Some(previous) => item.apply(&state, &generation, previous, playback_tx.as_ref()),
                None => Ok(None),
            };
            // A failure for a previous server's library is of no interest.
            if rollback.is_err() {
                return;
            }
            errors.report(item.failure(starred, e.to_string()));
            // The optimistic update was just rolled back; notify clients so they
            // show the reverted state.
            deliver(&track_updated_tx, (), "a track update");
        });
    }

    /// Fetches the lyrics of `track_id`, delivering them on
    /// `lyrics_loaded_tx`. `None` is delivered if the track has no lyrics or
    /// the fetch fails. A request for a track whose lyrics are already being
    /// fetched is skipped.
    pub fn request_lyrics(&self, track_id: &TrackId) {
        let Some(in_flight) = self.session.lyrics_requests.begin(track_id.clone()) else {
            return;
        };
        let client = self.session.client.clone();
        let track_id = track_id.clone();
        let lyrics_loaded_tx = self.lyrics_loaded_tx.clone();

        self.tokio_thread.spawn(async move {
            let lyrics = match client.get_lyrics_by_song_id(track_id.0.as_str()).await {
                Ok(lyrics_list) => Lyrics::choose(lyrics_list),
                Err(e) => {
                    tracing::debug!("Failed to fetch lyrics for track {track_id}: {e}");
                    None
                }
            };
            drop(in_flight);
            deliver(&lyrics_loaded_tx, LyricsData { track_id, lyrics }, "lyrics");
        });
    }

    /// Fetch similar songs for the given track, delivering the result on
    /// `similar_songs_loaded_tx`.
    ///
    /// The endpoint is chosen from the server's advertised capabilities:
    /// `getSonicSimilarTracks` when it advertises the `sonicSimilarity`
    /// extension, falling back to `getSimilarSongs` otherwise. Directories
    /// in the response are left out.
    ///
    /// On failure an empty list is delivered (so the UI clears any stale
    /// results) and `AppStateError::SimilarSongsFetchFailed` is reported.
    ///
    /// A request for a track whose similar songs are already being fetched
    /// is skipped.
    pub fn request_similar_songs(&self, track_id: &TrackId, count: usize) {
        // A hand-edited config must not bypass the settings UI's 1..=100 clamp.
        let count = count.clamp(1, 100);
        let Some(in_flight) = self.session.similar_requests.begin(track_id.clone()) else {
            return;
        };

        let client = self.session.client.clone();
        let state = self.state.clone();
        let errors = self.errors.clone();
        let track_id = track_id.clone();
        let similar_songs_loaded_tx = self.similar_songs_loaded_tx.clone();

        self.tokio_thread.spawn(async move {
            let endpoint = similar_endpoint_for(&state.read().unwrap().open_subsonic_extensions);
            let result = match endpoint {
                SimilarEndpoint::SonicSimilarTracks => {
                    client
                        .get_sonic_similar_tracks(track_id.0.as_str(), Some(count))
                        .await
                }
                SimilarEndpoint::SimilarSongs => {
                    client
                        .get_similar_songs(track_id.0.as_str(), Some(count))
                        .await
                }
            };

            let similar = match result {
                Ok(similar) => similar
                    .into_iter()
                    .filter(|child| !child.is_dir)
                    .map(Track::from)
                    .collect(),
                Err(e) => {
                    errors.report(AppStateError::SimilarSongsFetchFailed {
                        track_id: track_id.clone(),
                        error: e.to_string(),
                    });
                    vec![]
                }
            };
            drop(in_flight);
            deliver(
                &similar_songs_loaded_tx,
                SimilarSongsData { track_id, similar },
                "similar songs",
            );
        });
    }
}

/// The server settings changed since a task started, so its result no
/// longer applies.
struct StaleGeneration;

/// Something that can be starred.
enum StarItem {
    Track(TrackId),
    Album(AlbumId),
}

impl StarItem {
    /// Sets whether the item is starred in the library, returning whether it
    /// was starred before, or `None` if it isn't in the library. A queue that
    /// depends on starred items is rebuilt. Fails, changing nothing, if the
    /// library belongs to a later `generation` of the server settings.
    fn apply(
        &self,
        state: &RwLock<AppState>,
        generation: &Generation,
        starred: bool,
        playback_tx: Option<&PlaybackThreadSendHandle>,
    ) -> Result<Option<bool>, StaleGeneration> {
        let (previous, clear_next) = {
            let mut st = state.write().unwrap();
            if !generation.is_current() {
                return Err(StaleGeneration);
            }
            let previous = match self {
                StarItem::Track(track_id) => st.library.set_track_starred(track_id, starred),
                StarItem::Album(album_id) => st.library.set_album_starred(album_id, starred),
            };
            let clear_next = st.playback_mode.depends_on_starred().then(|| {
                queue::recompute_queue_on_state(&mut st, None);
                st.queue.invalidate_next()
            });
            (previous, clear_next)
        };
        if let (Some(playback_tx), Some(clear_next)) = (playback_tx, clear_next) {
            playback_tx.send(clear_next);
        }
        Ok(previous)
    }

    fn target(&self) -> bs::StarTarget {
        match self {
            StarItem::Track(track_id) => bs::StarTarget::Track(track_id.0.to_string()),
            StarItem::Album(album_id) => bs::StarTarget::Album(album_id.0.to_string()),
        }
    }

    /// The error for a failure to set whether the item is starred.
    fn failure(&self, starred: bool, error: String) -> AppStateError {
        match (self, starred) {
            (StarItem::Track(track_id), true) => AppStateError::StarTrackFailed {
                track_id: track_id.clone(),
                error,
            },
            (StarItem::Track(track_id), false) => AppStateError::UnstarTrackFailed {
                track_id: track_id.clone(),
                error,
            },
            (StarItem::Album(album_id), true) => AppStateError::StarAlbumFailed {
                album_id: album_id.clone(),
                error,
            },
            (StarItem::Album(album_id), false) => AppStateError::UnstarAlbumFailed {
                album_id: album_id.clone(),
                error,
            },
        }
    }
}

/// Which server endpoint similar songs are fetched from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SimilarEndpoint {
    /// The OpenSubsonic `getSonicSimilarTracks` extension endpoint, preferred
    /// when the server advertises `sonicSimilarity`.
    SonicSimilarTracks,
    /// The classic `getSimilarSongs` endpoint, which takes a song ID (unlike
    /// `getSimilarSongs2`, which takes an artist ID).
    SimilarSongs,
}

/// Selects the similar-songs endpoint based on the server's advertised
/// OpenSubsonic extensions: `getSonicSimilarTracks` when `sonicSimilarity` is
/// advertised, `getSimilarSongs` otherwise.
pub(crate) fn similar_endpoint_for(extensions: &[bs::OpenSubsonicExtension]) -> SimilarEndpoint {
    if extensions.iter().any(|e| e.name == "sonicSimilarity") {
        SimilarEndpoint::SonicSimilarTracks
    } else {
        SimilarEndpoint::SimilarSongs
    }
}

impl Logic {
    pub fn get_playing_track_and_position(&self) -> Option<TrackAndPosition> {
        self.read_state().current_track_and_position.clone()
    }

    pub fn get_playing_track_id(&self) -> Option<TrackId> {
        self.read_state()
            .current_track_and_position
            .as_ref()
            .map(|tp| tp.track_id.clone())
    }

    pub fn get_playing_position(&self) -> Option<Duration> {
        self.read_state()
            .current_track_and_position
            .as_ref()
            .map(|tp| tp.position)
    }

    /// Whether a track is loaded for playback (playing, paused, or
    /// stopped at a position).
    pub fn is_track_loaded(&self) -> bool {
        self.read_state().current_track_and_position.is_some()
    }

    /// Whether a requested track has been loading long enough that the
    /// frontend should say so. Loads that finish quickly never show it.
    pub fn should_show_loading_indicator(&self) -> bool {
        self.read_state()
            .started_loading_track
            .is_some_and(|t| t.elapsed() > Duration::from_millis(100))
    }

    pub fn has_loaded_all_tracks(&self) -> bool {
        self.read_state().library.has_loaded_all_tracks()
    }

    /// Why the library couldn't be loaded, from either the cache or the
    /// server, if it couldn't. Frontends show this in place of the library.
    pub fn library_load_error(&self) -> Option<String> {
        self.read_state().library_load_error.clone()
    }

    /// Read access to the library. The logic can't change the library while
    /// this is held, so hold it only as long as needed, and don't call other
    /// methods of the logic meanwhile.
    pub fn library(&self) -> LibraryRef<'_> {
        LibraryRef(self.read_state())
    }

    pub fn get_track_display_details(&self) -> Option<TrackDisplayDetails> {
        let st = self.read_state();
        TrackDisplayDetails::from_track_and_position(
            st.current_track_and_position.as_ref()?,
            &st.library,
        )
    }

    pub fn get_playback_state(&self) -> PlaybackState {
        self.read_state().playback_state
    }

    pub fn get_playback_mode(&self) -> PlaybackMode {
        self.read_state().playback_mode
    }

    pub fn set_sort_order(&self, order: SortOrder) {
        tracing::debug!("Sort order set to {order:?}");
        let current_track = {
            let mut st = self.write_state();
            st.sort_order = order;
            st.library.resort(order);
            st.current_track_and_position
                .as_ref()
                .map(|t| t.track_id.clone())
        };
        self.recompute_queue(current_track.as_ref());
    }

    pub fn get_sort_order(&self) -> SortOrder {
        self.read_state().sort_order
    }

    pub fn get_volume(&self) -> f32 {
        self.read_state().audio.volume
    }

    pub fn set_volume(&self, volume: f32) {
        self.write_state().audio.volume = volume;
        self.send_to_playback(LogicToPlaybackMessage::SetVolume(volume));
    }

    /// Returns whether ReplayGain is currently being applied.
    pub fn get_apply_replaygain(&self) -> bool {
        self.read_state().audio.replaygain.enabled
    }

    /// Enables or disables ReplayGain application. Takes effect immediately
    /// for every queued source, including the one playing right now. No-op
    /// if the value is unchanged.
    pub fn set_apply_replaygain(&self, enabled: bool) {
        let changed = {
            let mut st = self.write_state();
            let changed = st.audio.replaygain.enabled != enabled;
            st.audio.replaygain.enabled = enabled;
            changed
        };
        if changed {
            self.send_to_playback(LogicToPlaybackMessage::SetApplyReplayGain(enabled));
        }
    }

    /// Returns the current ReplayGain preamp, in dB.
    pub fn get_replaygain_preamp_db(&self) -> f32 {
        self.read_state().audio.replaygain.preamp_db
    }

    /// Sets the ReplayGain preamp in dB. Takes effect immediately for every
    /// queued source. No-op if the value is unchanged.
    pub fn set_replaygain_preamp_db(&self, preamp_db: f32) {
        let changed = {
            let mut st = self.write_state();
            let changed = st.audio.replaygain.preamp_db != preamp_db;
            st.audio.replaygain.preamp_db = preamp_db;
            changed
        };
        if changed {
            self.send_to_playback(LogicToPlaybackMessage::SetReplayGainPreamp(preamp_db));
        }
    }

    /// The cover art ID for the album containing the next track in the
    /// queue. Returns `None` if there is no next track or if the library is
    /// not populated.
    ///
    /// See also [`get_next_track_surrounding_cover_art_ids`](Self::get_next_track_surrounding_cover_art_ids).
    pub fn get_next_track_cover_art_id(&self) -> Option<CoverArtId> {
        let st = self.read_state();
        let next_group_idx = st.library.group_index_of(st.queue.next_track()?)?;
        st.library.groups[next_group_idx].cover_art_id.clone()
    }

    /// Get cover art IDs for the albums within a few albums either side of
    /// the next track's album, excluding that album itself (which
    /// [`get_next_track_cover_art_id`](Self::get_next_track_cover_art_id)
    /// covers). Returns an empty vector if there is no next track or if the
    /// library is not populated.
    pub fn get_next_track_surrounding_cover_art_ids(&self) -> Vec<CoverArtId> {
        let st = self.read_state();
        let Some(next_group_idx) = st
            .queue
            .next_track()
            .and_then(|next| st.library.group_index_of(next))
        else {
            return vec![];
        };

        let groups = &st.library.groups;
        let start = next_group_idx.saturating_sub(NEXT_TRACK_SURROUNDING_GROUPS);
        let end = (next_group_idx + NEXT_TRACK_SURROUNDING_GROUPS + 1).min(groups.len());
        (start..end)
            .filter(|&idx| idx != next_group_idx)
            .filter_map(|idx| groups[idx].cover_art_id.clone())
            .collect()
    }

    /// Asks the frontend's library view to scroll to `track_id`; see
    /// [`Self::scroll_target`].
    pub fn set_scroll_target(&self, track_id: &TrackId) {
        self.write_state().scroll_target = Some(track_id.clone());
    }

    /// The track the frontend's library view should scroll to, if one was
    /// requested: by [`Self::set_scroll_target`], by a request to play a
    /// track, or by the playback restored at startup. It stays until the
    /// frontend clears it with [`Self::clear_scroll_target`], so a frontend
    /// can wait for the track to appear in the library before scrolling.
    pub fn scroll_target(&self) -> Option<TrackId> {
        self.read_state().scroll_target.clone()
    }

    /// Clears the scroll target once the frontend has scrolled to
    /// `track_id` (or given up on it). A newer target requested in the
    /// meantime is kept.
    pub fn clear_scroll_target(&self, track_id: &TrackId) {
        let mut st = self.write_state();
        if st.scroll_target.as_ref() == Some(track_id) {
            st.scroll_target = None;
        }
    }

    pub fn should_shutdown(&self) -> bool {
        self.tokio_thread.should_shutdown()
    }
}

/// Read access to the library of a [`Logic`], from [`Logic::library`].
pub struct LibraryRef<'a>(RwLockReadGuard<'a, AppState>);

impl Deref for LibraryRef<'_> {
    type Target = Library;

    fn deref(&self) -> &Library {
        &self.0.library
    }
}

/// How a [`Logic::request_play_track`] pick relates to the current queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayPick {
    /// A fresh pick from outside the queue (library, search, similar songs):
    /// re-anchor the queue on this track and rotate the shuffle seed.
    Anchor,
    /// Navigation within the existing queue (queue sidebar / queue panel):
    /// preserve `ordered_tracks` and move to the track's current position.
    Navigate,
}

impl Logic {
    /// Updates the scrobble state based on current playback position.
    /// Scrobbles the track when criteria are met:
    /// - Minimum 10 seconds of listening time
    /// - Either 30 seconds OR 50% of track duration (whichever comes first)
    fn update_scrobble_state(&self, track_and_position: &TrackAndPosition) {
        let mut state = self.write_state();

        // Get track duration first (before taking mutable borrow)
        let Some(track_duration) = state
            .library
            .track_map
            .get(&track_and_position.track_id)
            .and_then(|track| track.duration)
            .map(|duration| Duration::from_secs(duration as u64))
        else {
            return;
        };

        let scrobble_state = &mut state.scrobble_state;

        // Ensure we're tracking the correct track
        if scrobble_state.track_id.as_ref() != Some(&track_and_position.track_id) {
            tracing::debug!(
                "Scrobble state track mismatch: expected {:?}, got {}",
                scrobble_state.track_id,
                track_and_position.track_id
            );
            return;
        }

        // If already scrobbled, nothing to do
        if scrobble_state.has_scrobbled {
            return;
        }

        let current_position = track_and_position.position;
        let last_position = scrobble_state.last_position;

        // Update accumulated listening time
        // If the position moved forward naturally (not a seek backward), add the difference
        if current_position >= last_position {
            let delta = current_position - last_position;
            scrobble_state.accumulated_listening_time += delta;
            tracing::trace!(
                "Scrobble: position advanced +{:.1}s, accumulated: {:.1}s",
                delta.as_secs_f32(),
                scrobble_state.accumulated_listening_time.as_secs_f32()
            );
        } else {
            tracing::debug!(
                "Scrobble: seek backward detected ({:.1}s -> {:.1}s), accumulated time unchanged: {:.1}s",
                last_position.as_secs_f32(),
                current_position.as_secs_f32(),
                scrobble_state.accumulated_listening_time.as_secs_f32()
            );
        }
        scrobble_state.last_position = current_position;

        let accumulated_time = scrobble_state.accumulated_listening_time;

        // Check scrobble criteria:
        // 1. Minimum 10 seconds of listening
        const MIN_LISTENING_TIME: Duration = Duration::from_secs(10);
        if accumulated_time < MIN_LISTENING_TIME {
            tracing::trace!(
                "Scrobble: minimum listening time not met ({:.1}s / {:.1}s)",
                accumulated_time.as_secs_f32(),
                MIN_LISTENING_TIME.as_secs_f32()
            );
            return;
        }

        // 2. Either 30 seconds OR 50% of track (whichever comes first)
        const SCROBBLE_TIME_THRESHOLD: Duration = Duration::from_secs(30);
        let half_duration = track_duration / 2;
        let scrobble_threshold = SCROBBLE_TIME_THRESHOLD.min(half_duration);

        tracing::debug!(
            "Scrobble: checking threshold - accumulated: {:.1}s, threshold: {:.1}s (50% of {:.1}s)",
            accumulated_time.as_secs_f32(),
            scrobble_threshold.as_secs_f32(),
            track_duration.as_secs_f32()
        );

        if accumulated_time >= scrobble_threshold {
            // Mark as scrobbled immediately to prevent duplicate scrobbles
            scrobble_state.has_scrobbled = true;

            // Get current timestamp in milliseconds since epoch
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;

            tracing::info!(
                "Scrobbling track: {} (listened: {:.1}s / {:.1}s)",
                track_and_position.track_id,
                accumulated_time.as_secs_f32(),
                track_duration.as_secs_f32()
            );

            // Make async API call.
            self.tokio_thread.spawn({
                let client = self.session.client.clone();
                let state = self.state.clone();
                let generation = Generation::current(&self.library_generation);
                let track_id = track_and_position.track_id.clone();
                let track_updated_tx = self.track_updated_tx.clone();

                async move {
                    if let Err(e) = client
                        .scrobble(track_id.0.as_str(), Some(timestamp), Some(true))
                        .await
                    {
                        tracing::error!("Failed to scrobble track {}: {}", track_id, e);
                        // Note: We don't update the UI error state for scrobble failures
                        // as they're not critical to the user experience
                    }

                    // Reload track from API to update play count
                    match client.get_song(track_id.0.as_str()).await {
                        Ok(child) => {
                            {
                                let mut st = state.write().unwrap();
                                if !generation.is_current() {
                                    return;
                                }
                                st.library.update_track(child.into());
                            }
                            tracing::debug!("Updated track {track_id} from API after scrobble");
                            deliver(&track_updated_tx, (), "a track update");
                        }
                        Err(e) => {
                            tracing::warn!(
                                "Failed to reload track {} to update play count: {}",
                                track_id,
                                e
                            );
                        }
                    }
                }
            });
        }
    }
}
impl Logic {
    /// Reloads the library from a different server. Stops playback, drops
    /// everything that belonged to the previous server, and re-fetches.
    pub fn reload_library(&mut self, server: ServerSettings) {
        // Shut down the playback thread (closes the audio device).
        self.playback_thread = None;

        // Stop any run of the initial fetch, and any track load, for the old
        // server from touching the state from here on.
        self.library_generation.fetch_add(1, Ordering::SeqCst);
        // A playback thread for the old server may have been deposited but not
        // yet picked up.
        self.playback_thread_slot.lock().unwrap().take();

        self.session = Session::new(server, self.library_cache_dir.as_deref());
        {
            let mut st = self.write_state();
            *st = st.for_new_server();
        }

        // Re-fetch the library without restoring a track.
        self.initial_fetch(None);
    }

    fn initial_fetch(&self, restore_track: Option<(TrackId, Duration)>) {
        let run = InitialFetch {
            client: self.session.client.clone(),
            state: self.state.clone(),
            errors: self.errors.clone(),
            load_failed_tx: self.load_failed_tx.clone(),
            cache: self.session.library_cache.clone(),
            generation: Generation::current(&self.library_generation),
            transcode: self.session.transcode,
            library_populated_tx: self.library_populated_tx.clone(),
            playback_event_tx: self.playback_event_tx.clone(),
            new_playback_thread: PlaybackThread::new,
            playback_thread_slot: self.playback_thread_slot.clone(),
            library_replaced: self.library_replaced.clone(),
        };
        self.tokio_thread.spawn(run.run(restore_track));
    }

    /// Sends a message to the playback thread, if it is running.
    fn send_to_playback(&self, message: LogicToPlaybackMessage) {
        if let Some(ref pt) = self.playback_thread {
            pt.send(message);
        }
    }

    fn write_state(&'_ self) -> RwLockWriteGuard<'_, AppState> {
        self.state.write().unwrap()
    }

    fn read_state(&'_ self) -> RwLockReadGuard<'_, AppState> {
        self.state.read().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use blackbird_test_support::MockServer;

    use super::*;

    /// What a quiet logic needs kept alive: the server it talks to, and the
    /// receivers of what it delivers.
    struct Quiet {
        _server: MockServer,
        receivers: LogicReceivers,
    }

    impl Quiet {
        /// The errors reported since the last call.
        fn errors(&self) -> Vec<AppStateError> {
            self.receivers.error_rx.try_iter().collect()
        }
    }

    /// Builds a `Logic` whose initial fetch is stale from the start, so that
    /// it never touches the state, against a server that never responds (so
    /// that requests stay in flight). The returned `Quiet` must be kept alive
    /// for the duration of the test.
    fn quiet_logic() -> (Logic, Quiet) {
        let server = MockServer::never_responding();
        let (logic, receivers) = Logic::new(LogicArgs::for_test(server.base_url()));
        logic.library_generation.fetch_add(1, Ordering::SeqCst);
        // Anything the initial fetch did before it went stale is undone; it
        // can't write again once the generation has moved on.
        *logic.write_state() = AppState::default();
        (
            logic,
            Quiet {
                _server: server,
                receivers,
            },
        )
    }

    #[test]
    fn play_requested_before_the_playback_thread_is_loaded_once_it_arrives() {
        let (mut logic, _server) = quiet_logic();
        let track_id = TrackId("t".into());
        let request_id = {
            let mut st = logic.write_state();
            st.started_loading_track = Some(std::time::Instant::now());
            st.queue.claim_target(track_id.clone())
        };
        deposit_playback_thread(&logic);

        logic.update();

        assert!(logic.playback_thread.is_some());
        assert_eq!(
            logic.read_state().queue.pending_request(&track_id),
            Some(request_id)
        );
    }

    #[test]
    fn play_is_refused_while_the_server_is_unreachable() {
        let (logic, quiet) = quiet_logic();
        logic.write_state().server_unreachable = Some("connection refused".into());

        logic.schedule_play_track(&TrackId("t".into()));

        let st = logic.read_state();
        assert!(matches!(
            quiet.errors().as_slice(),
            [AppStateError::PlaybackUnavailable { .. }]
        ));
        assert!(st.started_loading_track.is_none());
        assert!(st.queue.current_target().is_none());
    }

    /// A frontend clears the target it resolved, but not one requested
    /// since, which it hasn't resolved yet.
    #[test]
    fn clearing_the_scroll_target_keeps_a_newer_one() {
        let (logic, _quiet) = quiet_logic();
        let (first, second) = (TrackId("first".into()), TrackId("second".into()));
        logic.set_scroll_target(&first);
        logic.set_scroll_target(&second);
        logic.clear_scroll_target(&first);
        assert_eq!(logic.scroll_target(), Some(second.clone()));
        logic.clear_scroll_target(&second);
        assert_eq!(logic.scroll_target(), None);
    }

    /// A request to play a track asks frontends to show it.
    #[test]
    fn playing_a_track_sets_the_scroll_target() {
        let (logic, _quiet) = quiet_logic();
        let track_id = TrackId("t".into());
        logic.schedule_play_track(&track_id);
        assert_eq!(logic.scroll_target(), Some(track_id));
    }

    /// Deposits a stand-in playback thread, as the initial fetch would once
    /// it connected.
    fn deposit_playback_thread(logic: &Logic) {
        let (playback_event_tx, _) = tokio::sync::broadcast::channel(16);
        *logic.playback_thread_slot.lock().unwrap() = Some(PlaybackThread::for_test(
            AudioSettings::default(),
            playback_event_tx,
        ));
    }

    /// Sets up a logic with a playback thread whose current track is `track_id`,
    /// in `playback_state`, and returns the request id that claimed it.
    fn logic_playing(
        track_id: &TrackId,
        playback_state: PlaybackState,
    ) -> (Logic, Quiet, queue::RequestId) {
        let (mut logic, server) = quiet_logic();
        let request_id = {
            let mut st = logic.write_state();
            st.playback_state = playback_state;
            st.current_track_and_position = Some(TrackAndPosition {
                track_id: track_id.clone(),
                position: Duration::from_secs(12),
            });
            st.queue.claim_target(track_id.clone())
        };
        deposit_playback_thread(&logic);
        logic.update();
        (logic, server, request_id)
    }

    #[test]
    fn toggle_after_stop_reschedules_the_current_target() {
        let track_id = TrackId("t".into());
        let (logic, _server, stopped) = logic_playing(&track_id, PlaybackState::Stopped);

        logic.toggle_current();

        let st = logic.read_state();
        // A fresh load of the stopped track was scheduled rather than
        // toggling the (empty) playback pipeline.
        assert_eq!(st.queue.current_target(), Some(&track_id));
        let request_id = st.queue.target_request_id().unwrap();
        assert_ne!(request_id, stopped);
        assert!(st.started_loading_track.is_some());
        assert_eq!(st.queue.pending_request(&track_id), Some(request_id));
    }

    #[test]
    fn play_after_stop_reschedules_the_current_target() {
        let track_id = TrackId("t".into());
        let (logic, _server, stopped) = logic_playing(&track_id, PlaybackState::Stopped);

        logic.play_current();

        let st = logic.read_state();
        let request_id = st.queue.target_request_id().unwrap();
        assert_ne!(request_id, stopped);
        assert_eq!(st.queue.pending_request(&track_id), Some(request_id));
    }

    #[test]
    fn toggle_while_paused_does_not_reschedule() {
        let track_id = TrackId("t".into());
        let (logic, _server, paused) = logic_playing(&track_id, PlaybackState::Paused);

        logic.toggle_current();

        // Paused keeps the loaded track, so toggle still goes to the
        // playback thread and nothing new is scheduled.
        let st = logic.read_state();
        assert_eq!(st.queue.target_request_id(), Some(paused));
        assert!(st.started_loading_track.is_none());
        assert!(!st.queue.has_pending_requests());
    }

    #[test]
    fn library_replacement_drops_the_gapless_next_track() {
        let (mut logic, _server) = quiet_logic();
        logic
            .write_state()
            .queue
            .set_next_track_appended(TrackId("next".into()));
        logic.library_replaced.store(true, Ordering::SeqCst);

        logic.update();

        assert!(logic.read_state().queue.next_track_appended().is_none());
        assert!(!logic.library_replaced.load(Ordering::SeqCst));
    }

    #[test]
    fn unavailable_playback_is_reported_and_stops_the_loading_indicator() {
        let (mut logic, quiet) = quiet_logic();
        logic.write_state().started_loading_track = Some(std::time::Instant::now());
        logic
            .playback_event_tx
            .send(PlaybackToLogicMessage::PlaybackUnavailable(
                "no audio device".into(),
            ))
            .unwrap();

        logic.update();

        assert!(logic.read_state().started_loading_track.is_none());
        assert!(matches!(
            quiet.errors().as_slice(),
            [AppStateError::AudioUnavailable { error }] if error == "no audio device"
        ));
    }

    #[test]
    fn reloading_drops_everything_from_the_previous_server() {
        let (mut logic, _server) = quiet_logic();
        let new_server = MockServer::never_responding();
        {
            let mut st = logic.write_state();
            st.open_subsonic_extensions = vec![extension("sonicSimilarity")];
            st.server_unreachable = Some("offline".into());
            st.library_load_error = Some("offline".into());
            st.playback_mode = PlaybackMode::Shuffle;
        }

        logic.reload_library(ServerSettings {
            base_url: new_server.base_url().to_string(),
            username: "other".into(),
            password: "password".into(),
            transcode: true,
        });

        let st = logic.read_state();
        assert!(st.open_subsonic_extensions.is_empty());
        assert!(st.server_unreachable.is_none());
        assert!(st.library_load_error.is_none());
        // Settings survive the switch.
        assert_eq!(st.playback_mode, PlaybackMode::Shuffle);
        assert!(logic.session.transcode);
    }

    #[test]
    fn a_failed_lyrics_fetch_can_be_retried() {
        let server = MockServer::spawn();
        let (logic, receivers) = Logic::new(LogicArgs::for_test(server.base_url()));
        let track_id = TrackId("t".into());

        // `getLyricsBySongId` isn't stubbed, so both fetches fail.
        for _ in 0..2 {
            logic.request_lyrics(&track_id);
            let delivered = receivers
                .lyrics_loaded_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the lyrics delivery should arrive");
            assert!(delivered.lyrics.is_none());
        }
        let fetches = server
            .hit_endpoints()
            .iter()
            .filter(|e| *e == "getLyricsBySongId")
            .count();
        assert_eq!(fetches, 2);
    }

    fn extension(name: &str) -> bs::OpenSubsonicExtension {
        bs::OpenSubsonicExtension {
            name: name.to_string(),
            versions: vec![1],
        }
    }

    #[test]
    fn test_similar_endpoint_selection_by_capability() {
        // No extensions → fall back to getSimilarSongs.
        assert_eq!(similar_endpoint_for(&[]), SimilarEndpoint::SimilarSongs);

        // Unrelated extensions → still getSimilarSongs.
        let unrelated = [extension("lyrics"), extension("artwork")];
        assert_eq!(
            similar_endpoint_for(&unrelated),
            SimilarEndpoint::SimilarSongs
        );

        // Advertising sonicSimilarity → getSonicSimilarTracks.
        let sonic = [extension("lyrics"), extension("sonicSimilarity")];
        assert_eq!(
            similar_endpoint_for(&sonic),
            SimilarEndpoint::SonicSimilarTracks
        );
    }

    // ── Similar-songs dispatch through Logic ──────────────────────────────
    //
    // Belt-and-braces: the endpoint *selection* is already pinned by
    // `test_similar_endpoint_selection_by_capability` and the client *parse*
    // paths by the subsonic integration tests. These tests additionally drive
    // the full `Logic::request_similar_songs` dispatch against a mock server
    // and assert that the endpoint that actually gets hit matches the
    // extension advertised in state.
    //
    // The Logic's initial fetch also hits the server; `ping` isn't stubbed,
    // so the fetch fails at its first request without touching the injected
    // extensions.

    /// Builds a Logic against a mock server that answers only `endpoint`,
    /// with `fields`, injects the given extensions into state, and returns
    /// (logic, similar-songs receiver, server).
    fn logic_with_extensions(
        extensions: Vec<bs::OpenSubsonicExtension>,
        endpoint: &str,
        fields: &str,
    ) -> (
        Logic,
        std::sync::mpsc::Receiver<SimilarSongsData>,
        MockServer,
    ) {
        let server = MockServer::spawn();
        server.respond(endpoint, fields);
        let (logic, receivers) = Logic::new(LogicArgs::for_test(server.base_url()));
        logic.write_state().open_subsonic_extensions = extensions;
        (logic, receivers.similar_songs_loaded_rx, server)
    }

    #[test]
    fn test_request_similar_songs_dispatches_to_advertised_endpoint() {
        // sonicSimilarity advertised → getSonicSimilarTracks.
        let (logic, rx, server) = logic_with_extensions(
            vec![extension("sonicSimilarity")],
            "getSonicSimilarTracks",
            r#""sonicSimilarTracks":{"track":[]}"#,
        );
        logic.request_similar_songs(&TrackId("seed".into()), 5);
        let delivered = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("similar-songs delivery should arrive");
        assert_eq!(delivered.similar.len(), 0);
        let hits = server.hit_endpoints();
        assert!(
            hits.iter().any(|e| e == "getSonicSimilarTracks"),
            "expected getSonicSimilarTracks to be hit, got {hits:?}"
        );
    }

    #[test]
    fn test_request_similar_songs_falls_back_without_extension() {
        // No sonicSimilarity → getSimilarSongs, which takes the song's ID.
        let (logic, rx, server) = logic_with_extensions(
            vec![],
            "getSimilarSongs",
            r#""similarSongs":{"song":[{"id":"song","isDir":false,"title":"Song"},{"id":"dir","isDir":true,"title":"Folder"}]}"#,
        );
        logic.request_similar_songs(&TrackId("seed".into()), 5);
        let delivered = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("similar-songs delivery should arrive");
        // Directories are left out.
        let ids: Vec<&str> = delivered.similar.iter().map(|t| t.id.0.as_str()).collect();
        assert_eq!(ids, ["song"]);
        assert_eq!(delivered.similar[0].title, "Song");
        let request = server
            .requests()
            .into_iter()
            .find(|r| r.endpoint == "getSimilarSongs")
            .expect("getSimilarSongs should be hit");
        assert!(request.query.contains("id=seed"), "{}", request.query);
    }

    #[test]
    fn a_failed_similar_songs_fetch_delivers_nothing_and_reports_the_error() {
        // Nothing is stubbed, so the fetch fails.
        let server = MockServer::spawn();
        let (logic, receivers) = Logic::new(LogicArgs::for_test(server.base_url()));
        logic.request_similar_songs(&TrackId("seed".into()), 5);

        let delivered = receivers
            .similar_songs_loaded_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("similar-songs delivery should arrive");
        assert!(delivered.similar.is_empty());
        // The initial fetch also fails against this server, so look for the
        // similar-songs error among the others.
        let reported = receivers
            .error_rx
            .try_iter()
            .any(|e| matches!(e, AppStateError::SimilarSongsFetchFailed { track_id, .. } if track_id.0 == "seed"));
        assert!(reported);
    }

    #[test]
    fn transport_requests_from_other_threads_are_handled_on_update() {
        let (mut logic, _quiet) = quiet_logic();
        logic.set_queue_order(vec![TrackId("t1".into()), TrackId("t2".into())], 0);

        logic.request_handle().send(LogicRequestMessage::Next);
        assert!(logic.read_state().queue.current_target().is_none());
        assert!(logic.update());

        assert_eq!(
            logic.read_state().queue.current_target(),
            Some(&TrackId("t2".into()))
        );
    }

    #[test]
    fn a_failed_load_skips_only_if_its_track_is_still_the_target() {
        let (mut logic, _quiet) = quiet_logic();
        let tracks: Vec<TrackId> = ["t1", "t2", "t3"].map(|t| TrackId(t.into())).into();
        logic.set_queue_order(tracks.clone(), 0);
        let failed = logic.write_state().queue.claim_target(tracks[0].clone());

        // Superseded by a later pick of the same track: no skip.
        logic.write_state().queue.claim_target(tracks[0].clone());
        logic
            .load_failed_tx
            .send(LoadFailure {
                track_id: tracks[0].clone(),
                request_id: failed,
            })
            .unwrap();
        logic.update();
        assert_eq!(logic.read_state().queue.current_target(), Some(&tracks[0]));

        // Still the target: skip to the next track.
        let failed = logic.write_state().queue.claim_target(tracks[0].clone());
        logic
            .load_failed_tx
            .send(LoadFailure {
                track_id: tracks[0].clone(),
                request_id: failed,
            })
            .unwrap();
        logic.update();
        assert_eq!(logic.read_state().queue.current_target(), Some(&tracks[1]));
    }

    #[test]
    fn a_staged_track_that_fails_to_decode_is_reported_without_skipping() {
        let track_id = TrackId("t".into());
        let (mut logic, quiet, request_id) = logic_playing(&track_id, PlaybackState::Playing);
        logic
            .playback_event_tx
            .send(PlaybackToLogicMessage::FailedToQueueNextTrack(
                TrackId("next".into()),
                "bad data".into(),
            ))
            .unwrap();

        logic.update();

        assert_eq!(
            logic.read_state().queue.target_request_id(),
            Some(request_id)
        );
        assert!(matches!(
            quiet.errors().as_slice(),
            [AppStateError::DecodeTrackFailed { track_id, .. }] if track_id.0 == "next"
        ));
    }
}

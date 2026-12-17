//! The frontend-agnostic core of blackbird: the [`Logic`] that frontends
//! drive. It connects to a Subsonic server, loads the library (from a cache
//! first), keeps the playback queue, plays tracks on a playback thread, and
//! fetches what frontends show on request (cover art, lyrics, and similar
//! songs), delivering results and errors over channels.
pub mod util;

pub use blackbird_state;
use blackbird_state::{AlbumId, CoverArtId, Track, TrackId};
use blackbird_subsonic as bs;
use smol_str::SmolStr;

use std::{
    ops::{Deref, RangeInclusive},
    path::PathBuf,
    sync::{
        Arc, RwLock, RwLockReadGuard, RwLockWriteGuard,
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

mod audio;
mod audio_buffer;
pub use audio::{AudioSettings, ReplayGainSettings};

#[cfg(feature = "audio")]
mod playback_source;
mod playback_thread;
use playback_thread::{LogicToPlaybackMessage, PlaybackThread, PlaybackThreadSendHandle};
pub use playback_thread::{PlaybackState, PlaybackToLogicMessage, PlaybackToLogicRx};

mod types;
pub use types::{PlaybackMode, SortOrder, TrackAndPosition};

mod in_flight;

mod profile;
use profile::PROFILE_TARGET;
pub use profile::PROFILE_TARGETS;

pub(crate) mod queue;
use queue::GroupDirection;
pub use queue::QueueWindow;

mod app_state;
use app_state::AppState;

mod error;
use error::ErrorReporter;
pub use error::{LogicError, Named, StarredItem};

mod lyrics;
pub use lyrics::{LyricLine, Lyrics};

mod library;
pub use library::{Library, LibraryGeneration};

mod initial_fetch;
use initial_fetch::InitialFetch;

mod library_cache;

mod scrobble;
use scrobble::ScrobbleState;

mod session;
use session::{
    Connection, Internal, LYRICS_EXTENSION, SONIC_SIMILARITY_EXTENSION, Session, TaskContext,
};

/// How to reach a server.
pub use blackbird_shared::config::Server;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub struct Logic {
    // N.B. `session` must be declared before `runtime` so that it drops
    // first. Dropping the runtime waits for its worker threads to finish
    // what they are running; if that ran before the session's playback
    // thread was told to shut down, audio would keep playing meanwhile.
    session: Session,
    runtime: tokio::runtime::Runtime,

    /// Broadcasts the session's playback events to subscribers (media
    /// controls, TUI event loop) once they are handled. Owned by `Logic` so
    /// that subscribers can be created before the playback thread exists, and
    /// survive across sessions.
    playback_event_tx: tokio::sync::broadcast::Sender<PlaybackToLogicMessage>,

    /// Where the library cache is kept, if caching is enabled.
    library_cache_dir: Option<PathBuf>,

    logic_request_tx: LogicRequestHandle,
    logic_request_rx: Receiver<LogicRequestMessage>,

    cover_art_loaded_tx: Sender<CoverArt>,
    lyrics_loaded_tx: Sender<LyricsData>,
    similar_songs_loaded_tx: Sender<SimilarSongsData>,
    library_populated_tx: Sender<()>,
    errors: ErrorReporter,

    state: Arc<RwLock<AppState>>,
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
    /// Seek to a position in the current track.
    Seek(Duration),
    /// Seek forwards (positive) or backwards (negative) from the current
    /// position.
    SeekBy {
        seconds: i64,
    },
    Next,
    /// Go to the previous track, or restart the current one if it has been
    /// playing for longer than [`RESTART_THRESHOLD`].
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

/// The answer to a [`Logic::request_cover_art`].
#[derive(Debug, Clone)]
pub struct CoverArt {
    pub cover_art_id: CoverArtId,
    /// The image, or `None` if the fetch failed (which is reported as a
    /// [`LogicError`]), so that the requester can try again later.
    pub cover_art: Option<Vec<u8>>,
    /// The size that was requested from the server, or `None` for full resolution.
    pub requested_size: Option<usize>,
}

/// How long a requested track must have been loading before frontends say
/// so; see [`Logic::should_show_loading_indicator`].
const LOADING_INDICATOR_DELAY: Duration = Duration::from_millis(100);

/// How long a track must have played for [`LogicRequestMessage::Previous`]
/// to restart it rather than go to the previous track.
pub const RESTART_THRESHOLD: Duration = Duration::from_secs(5);

/// The numbers of similar songs that can be requested; see
/// [`Logic::request_similar_songs`].
pub const SIMILAR_SONGS_COUNT: RangeInclusive<usize> = 1..=100;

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
    /// fetch failed, which is reported as a [`LogicError`].
    pub similar: Vec<Track>,
}

/// What frontends show about a track. Its [`Display`](std::fmt::Display)
/// output is the line identifying it: "artist - title", followed by the album
/// artist in parentheses if it differs from the track artist.
#[derive(Debug, Clone)]
pub struct TrackDisplayDetails {
    pub album_id: AlbumId,
    pub album_name: SmolStr,
    pub album_artist: SmolStr,
    pub cover_art_id: Option<CoverArtId>,
    pub track_id: TrackId,
    pub track_title: SmolStr,
    pub track_artist: Option<SmolStr>,
    /// `None` if the server didn't give the track's duration.
    pub track_duration: Option<Duration>,
    pub track_position: Duration,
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
            track_duration: track.duration.map(|secs| Duration::from_secs(secs.into())),
            track_position: track_and_position.position,
            starred: track.starred,
            play_count: track.play_count,
        })
    }

    /// The details of `track_id`, at a position of zero.
    pub fn from_track_id(track_id: &TrackId, library: &Library) -> Option<TrackDisplayDetails> {
        TrackDisplayDetails::from_track_and_position(
            &TrackAndPosition {
                track_id: track_id.clone(),
                position: Duration::ZERO,
            },
            library,
        )
    }

    /// Returns the artist name, or the album artist if the track artist is not set.
    pub fn artist(&self) -> &str {
        self.track_artist.as_deref().unwrap_or(&self.album_artist)
    }

    /// The track artist, when it isn't the album artist (see
    /// [`distinct_artist`]).
    pub fn distinct_track_artist(&self) -> Option<&str> {
        distinct_artist(self.track_artist.as_deref(), &self.album_artist)
    }
}
impl std::fmt::Display for TrackDisplayDetails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.distinct_track_artist() {
            Some(artist) => write!(f, "{artist} - {} ({})", self.track_title, self.album_artist),
            None => write!(f, "{} - {}", self.album_artist, self.track_title),
        }
    }
}

/// The track artist worth showing beside a track's title: `track_artist`
/// when it is set and differs from `album_artist`, which is shown with the
/// album already.
pub fn distinct_artist<'a>(track_artist: Option<&'a str>, album_artist: &str) -> Option<&'a str> {
    track_artist.filter(|artist| *artist != album_artist)
}

pub struct LogicArgs {
    pub server: Server,
    pub audio: AudioSettings,
    pub sort_order: SortOrder,
    pub playback_mode: PlaybackMode,
    pub last_playback: Option<TrackAndPosition>,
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
    /// Failures, as they happen.
    pub error_rx: Receiver<LogicError>,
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
        let (error_tx, error_rx) = mpsc::channel();
        let receivers = LogicReceivers {
            cover_art_loaded_rx,
            lyrics_loaded_rx,
            similar_songs_loaded_rx,
            library_populated_rx,
            error_rx,
        };

        let mut state = AppState::new(audio, sort_order, playback_mode);
        if let Some(last_playback) = &last_playback {
            state.scroll_target = Some(last_playback.track_id.clone());
        }
        let state = Arc::new(RwLock::new(state));
        let errors = ErrorReporter::new(error_tx);
        let session = Session::new(
            server,
            library_cache_dir.as_deref(),
            state.clone(),
            errors.clone(),
        );

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("the async runtime should start");

        let (playback_event_tx, _) = tokio::sync::broadcast::channel(100);

        let (logic_request_tx, logic_request_rx) = mpsc::channel::<LogicRequestMessage>();

        let logic = Logic {
            session,
            runtime,

            playback_event_tx,
            library_cache_dir,

            logic_request_tx: LogicRequestHandle(logic_request_tx),
            logic_request_rx,

            cover_art_loaded_tx,
            lyrics_loaded_tx,
            similar_songs_loaded_tx,
            library_populated_tx,
            errors,

            state,
        };
        logic.initial_fetch(last_playback);
        (logic, receivers)
    }

    /// Processes pending events from the playback thread and logic request
    /// channels. Returns `true` if any events were processed (i.e. state may
    /// have changed).
    pub fn update(&mut self) -> bool {
        let mut changed = false;

        let events: Vec<Internal> = self.session.events.try_iter().collect();
        for event in events {
            changed = true;
            match event {
                Internal::PlaybackReady(playback_thread) => {
                    self.session.connection = Connection::Ready(playback_thread);
                    self.load_pending_target();
                }
                Internal::Unreachable(error) => {
                    self.session.connection = Connection::Unreachable(error);
                    self.release_pending_play();
                }
                Internal::LibraryLoadFailed(error) => {
                    self.session.library_load_error = Some(error);
                }
                Internal::LibraryReplaced => self.refresh_after_library_replaced(),
                Internal::InitialFetchFinished => {
                    self.session.play_count_refresh.ready(Instant::now())
                }
                Internal::PlayCountsChanged => {}
                Internal::PlayCountRefreshFinished { refresh, succeeded } => {
                    self.session
                        .play_count_refresh
                        .finished(refresh, succeeded, Instant::now());
                }
                Internal::LoadFailed(failure) => self.skip_failed_target(failure),
                Internal::TrackCached => self.ensure_cache_window(),
            }
        }

        for event in self.session.playback_events.try_iter() {
            changed = true;
            self.handle_playback_event(event.clone());
            // This only fails while there are no subscribers.
            let _ = self.playback_event_tx.send(event);
        }

        while let Ok(request) = self.logic_request_rx.try_recv() {
            changed = true;
            self.handle(request);
        }

        self.poll_play_counts();

        // Whether the next track can be staged only changes along with
        // something handled above; while playing, position updates arrive
        // regularly, so a change made directly through the API (e.g. of the
        // playback mode) is picked up soon after.
        if changed {
            self.append_gapless_next();
        }

        changed
    }

    fn handle_playback_event(&self, event: PlaybackToLogicMessage) {
        match event {
            PlaybackToLogicMessage::TrackStarted(track_and_position) => {
                {
                    let mut st = self.write_state();
                    tracing::debug!(
                        "TrackStarted: {}",
                        Named::track(&track_and_position.track_id, &st.library)
                    );
                    let waited = st
                        .queue
                        .pending_play(&track_and_position.track_id)
                        .and(st.queue.play_pending_since())
                        .map(|since| since.elapsed());
                    tracing::debug!(
                        target: PROFILE_TARGET,
                        track = %track_and_position.track_id,
                        ?waited,
                        "track started"
                    );
                    st.queue.track_started(&track_and_position.track_id);
                    st.scrobble_state = ScrobbleState::for_track(
                        track_and_position.track_id.clone(),
                        track_and_position.position,
                    );
                    st.current_track_and_position = Some(track_and_position);
                }
                self.ensure_cache_window();
            }
            PlaybackToLogicMessage::TrackBeganPlaying(track_id) => {
                self.refresh_playing_track_count(track_id);
            }
            PlaybackToLogicMessage::PositionChanged(track_and_position) => {
                self.write_state().current_track_and_position = Some(track_and_position.clone());
                self.update_scrobble_state(&track_and_position);
            }
            PlaybackToLogicMessage::Seeked(track_and_position) => {
                let mut st = self.write_state();
                st.scrobble_state
                    .seeked(&track_and_position.track_id, track_and_position.position);
                st.current_track_and_position = Some(track_and_position);
            }
            PlaybackToLogicMessage::TrackEnded => {
                if self.target_was_picked_since_playing() {
                    tracing::debug!("TrackEnded: waiting for the picked track to load");
                    return;
                }
                tracing::debug!("TrackEnded: scheduling advance to next track");
                self.schedule_next_track();
            }
            PlaybackToLogicMessage::FailedToPlayTrack(track_id, error) => {
                self.report_decode_failure(&track_id, error);
                let skip = queue::target_failed(&mut self.write_state(), &track_id);
                if let Some(failure) = skip {
                    self.skip_failed_target(failure);
                }
            }
            PlaybackToLogicMessage::FailedToQueueNextTrack(track_id, error) => {
                self.report_decode_failure(&track_id, error);
            }
            PlaybackToLogicMessage::AudioUnavailable(error) => {
                self.write_state().queue.cancel_pending_play();
                self.errors.report(LogicError::AudioUnavailable { error });
            }
            PlaybackToLogicMessage::PlaybackStateChanged(s) => {
                self.write_state().playback_state = s;
            }
        }
    }

    /// Whether another track was picked while the playing one kept playing
    /// as it loads. The end of the playing track then mustn't advance the
    /// queue, which is positioned at the pick: the pick starts once it has
    /// loaded.
    fn target_was_picked_since_playing(&self) -> bool {
        let st = self.read_state();
        let playing = st.current_track_and_position.as_ref().map(|t| &t.track_id);
        st.queue
            .current_target()
            .is_some_and(|target| Some(target) != playing)
    }

    fn report_decode_failure(&self, track_id: &TrackId, error: String) {
        let track = Named::track(track_id, &self.read_state().library);
        self.errors
            .report(LogicError::DecodeTrackFailed { track, error });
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

    /// Reschedules the queued current track if playback is stopped. Stopping
    /// drops the loaded track on the playback thread, so a play or toggle
    /// while stopped would have nothing to unpause. Returns `true` if the
    /// request was handled here.
    fn resume_after_stop(&self) -> bool {
        if self.get_playback_state() != PlaybackState::Stopped {
            return false;
        }
        let Some(target) = self.read_state().queue.current_target().cloned() else {
            return false;
        };
        if self.can_play() {
            self.schedule_play_track(&target);
        }
        true
    }

    fn stop_current(&self) {
        self.send_to_playback(LogicToPlaybackMessage::StopPlayback);
    }

    /// Seeks to `position`, which is shown right away rather than once the
    /// playback thread has seeked. The scrobble state learns of the seek from
    /// the playback thread's [`PlaybackToLogicMessage::Seeked`] instead, which
    /// arrives in order with the positions reported before it.
    fn seek_current(&self, position: Duration) {
        if let Some(tap) = &mut self.write_state().current_track_and_position {
            tap.position = position;
        }
        self.send_to_playback(LogicToPlaybackMessage::Seek(position));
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
        if self
            .get_playing_position()
            .is_some_and(|position| position > RESTART_THRESHOLD)
        {
            self.seek_current(Duration::ZERO);
        } else {
            self.schedule_previous_track();
        }
    }
}
impl Logic {
    pub fn request_handle(&self) -> LogicRequestHandle {
        self.logic_request_tx.clone()
    }
    /// Subscribes to playback events, which are broadcast by [`Self::update`]
    /// once it has handled them.
    pub fn subscribe_to_playback_events(&self) -> PlaybackToLogicRx {
        self.playback_event_tx.subscribe()
    }
}
impl Logic {
    /// Fetches the cover art `cover_art_id` at `size` (or full resolution),
    /// delivering it on `cover_art_loaded_rx`. A failed fetch is reported as
    /// a [`LogicError`], and delivered without an image.
    ///
    /// Like lyrics and similar songs, art that arrives after the server
    /// changed is dropped, as the new server's same id may name different
    /// art.
    pub fn request_cover_art(&self, cover_art_id: &CoverArtId, size: Option<usize>) {
        let tasks = self.session.tasks.clone();
        let cover_art_id = cover_art_id.clone();
        let cover_art_loaded_tx = self.cover_art_loaded_tx.clone();
        self.spawn(async move {
            let response = tasks
                .client
                .get_cover_art(cover_art_id.0.as_str(), size)
                .await;
            let cover_art = match response {
                Ok(cover_art) => Some(cover_art),
                Err(e) => {
                    tasks.report_unanswered(LogicError::CoverArtFetchFailed {
                        cover_art_id: cover_art_id.clone(),
                        error: e.to_string(),
                    });
                    None
                }
            };
            tasks.deliver(
                &cover_art_loaded_tx,
                CoverArt {
                    cover_art_id,
                    cover_art,
                    requested_size: size,
                },
                "cover art",
            );
        });
    }

    pub fn set_track_starred(&self, track_id: &TrackId, starred: bool) {
        self.set_starred(StarItem::Track(track_id.clone()), starred);
    }

    pub fn set_album_starred(&self, album_id: &AlbumId, starred: bool) {
        self.set_starred(StarItem::Album(album_id.clone()), starred);
    }

    /// Stars a track, or unstars it if it is starred.
    pub fn toggle_track_starred(&self, track_id: &TrackId) {
        let starred = self.library().track(track_id).is_some_and(|t| t.starred);
        self.set_track_starred(track_id, !starred);
    }

    /// Stars an album, or unstars it if it is starred.
    pub fn toggle_album_starred(&self, album_id: &AlbumId) {
        let starred = self.library().album(album_id).is_some_and(|a| a.starred);
        self.set_album_starred(album_id, !starred);
    }

    /// Stars or unstars `item` on the server. The library is updated
    /// immediately to avoid latency, assuming that the server will confirm
    /// the change, and rolled back if it doesn't.
    fn set_starred(&self, item: StarItem, starred: bool) {
        let tasks = self.session.tasks.clone();
        let playback_tx = self.session.playback_thread().map(|pt| pt.send_handle());

        self.spawn(async move {
            let Ok(previous) = item.apply(&tasks, starred, playback_tx.as_ref()) else {
                return;
            };

            let result = if starred {
                tasks.client.star([item.target()]).await
            } else {
                tasks.client.unstar([item.target()]).await
            };
            let Err(e) = result else {
                return;
            };

            let rollback = match previous {
                Some(previous) => item.apply(&tasks, previous, playback_tx.as_ref()),
                None => Ok(None),
            };
            // A failure for a previous server's library is of no interest.
            if rollback.is_err() {
                return;
            }
            let item = item.named(&tasks.read_state().library);
            tasks.errors.report(LogicError::SetStarredFailed {
                item,
                starred,
                error: e.to_string(),
            });
        });
    }

    /// Fetches the lyrics of `track_id`, delivering them on
    /// `lyrics_loaded_tx`. `None` is delivered if the track has no lyrics or
    /// the fetch fails, which is reported as a [`LogicError`]. A request for
    /// a track whose lyrics are already being fetched is skipped.
    ///
    /// Lyrics come from the OpenSubsonic `songLyrics` extension. Once the
    /// server's extensions are known not to include it, `None` is delivered
    /// without a request, so a server without lyrics doesn't report a
    /// failure for every track.
    pub fn request_lyrics(&self, track_id: &TrackId) {
        if !self.session.tasks.extensions.may_support(LYRICS_EXTENSION) {
            self.session.tasks.deliver(
                &self.lyrics_loaded_tx,
                LyricsData {
                    track_id: track_id.clone(),
                    lyrics: None,
                },
                "lyrics",
            );
            return;
        }
        let Some(in_flight) = self.session.lyrics_requests.begin(track_id.clone()) else {
            return;
        };
        let tasks = self.session.tasks.clone();
        let track_id = track_id.clone();
        let lyrics_loaded_tx = self.lyrics_loaded_tx.clone();

        self.spawn(async move {
            let lyrics = match tasks
                .client
                .get_lyrics_by_song_id(track_id.0.as_str())
                .await
            {
                Ok(lyrics_list) => Lyrics::choose(lyrics_list),
                Err(e) => {
                    let track = Named::track(&track_id, &tasks.read_state().library);
                    tasks.report_unanswered(LogicError::LyricsFetchFailed {
                        track,
                        error: e.to_string(),
                    });
                    None
                }
            };
            drop(in_flight);
            tasks.deliver(&lyrics_loaded_tx, LyricsData { track_id, lyrics }, "lyrics");
        });
    }

    /// Fetch up to `count` similar songs for the given track, delivering the
    /// result on `similar_songs_loaded_tx`. `count` is clamped to
    /// [`SIMILAR_SONGS_COUNT`].
    ///
    /// The endpoint is chosen from the server's advertised capabilities:
    /// `getSonicSimilarTracks` when it advertises the `sonicSimilarity`
    /// extension, falling back to `getSimilarSongs` otherwise. Directories
    /// in the response are left out.
    ///
    /// On failure an empty list is delivered (so the UI clears any stale
    /// results) and `LogicError::SimilarSongsFetchFailed` is reported.
    ///
    /// A request for a track whose similar songs are already being fetched
    /// is skipped.
    pub fn request_similar_songs(&self, track_id: &TrackId, count: usize) {
        let count = count.clamp(*SIMILAR_SONGS_COUNT.start(), *SIMILAR_SONGS_COUNT.end());
        let Some(in_flight) = self.session.similar_requests.begin(track_id.clone()) else {
            return;
        };

        let tasks = self.session.tasks.clone();
        let track_id = track_id.clone();
        let similar_songs_loaded_tx = self.similar_songs_loaded_tx.clone();

        self.spawn(async move {
            let client = &tasks.client;
            let result = if tasks.extensions.supports(SONIC_SIMILARITY_EXTENSION) {
                client
                    .get_sonic_similar_tracks(track_id.0.as_str(), Some(count))
                    .await
            } else {
                client
                    .get_similar_songs(track_id.0.as_str(), Some(count))
                    .await
            };

            let similar = match result {
                Ok(similar) => similar
                    .into_iter()
                    .filter(|child| !child.is_dir)
                    .map(Track::from)
                    .collect(),
                Err(e) => {
                    let track = Named::track(&track_id, &tasks.read_state().library);
                    tasks.report_unanswered(LogicError::SimilarSongsFetchFailed {
                        track,
                        error: e.to_string(),
                    });
                    vec![]
                }
            };
            drop(in_flight);
            tasks.deliver(
                &similar_songs_loaded_tx,
                SimilarSongsData { track_id, similar },
                "similar songs",
            );
        });
    }
}

/// The server settings changed since a task started, so its result no
/// longer applies.
struct StaleSession;

/// Something that can be starred.
enum StarItem {
    Track(TrackId),
    Album(AlbumId),
}

impl StarItem {
    /// Sets whether the item is starred in the library, returning whether it
    /// was starred before, or `None` if it isn't in the library. A queue that
    /// depends on starred items is rebuilt. Fails, changing nothing, if the
    /// session the task belongs to has been replaced.
    fn apply(
        &self,
        tasks: &TaskContext,
        starred: bool,
        playback_tx: Option<&PlaybackThreadSendHandle>,
    ) -> Result<Option<bool>, StaleSession> {
        let (previous, clear_next) = {
            let mut st = tasks.write_state().ok_or(StaleSession)?;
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

    /// Names the item as it appears in `library`, for an error.
    fn named(&self, library: &Library) -> StarredItem {
        match self {
            StarItem::Track(track_id) => StarredItem::Track(Named::track(track_id, library)),
            StarItem::Album(album_id) => StarredItem::Album(Named::album(album_id, library)),
        }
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

    /// Whether a requested track has been loading long enough that the
    /// frontend should say so. Loads that finish quickly never show it.
    pub fn should_show_loading_indicator(&self) -> bool {
        self.read_state()
            .queue
            .play_pending_since()
            .is_some_and(|since| since.elapsed() > LOADING_INDICATOR_DELAY)
    }

    /// Whether the library has been loaded, from the cache or the server.
    pub fn is_library_loaded(&self) -> bool {
        self.read_state().library.is_loaded()
    }

    /// Why the library couldn't be loaded, from either the cache or the
    /// server, if it couldn't. Frontends show this in place of the library.
    pub fn library_load_error(&self) -> Option<String> {
        self.session.library_load_error.clone()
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
            st.library.set_sort_order(order);
            st.current_track_and_position
                .as_ref()
                .map(|t| t.track_id.clone())
        };
        self.recompute_queue(current_track.as_ref());
    }

    pub fn get_sort_order(&self) -> SortOrder {
        self.read_state().library.sort_order()
    }

    pub fn get_volume(&self) -> f32 {
        self.read_state().audio.volume
    }

    pub fn set_volume(&self, volume: f32) {
        self.write_state().audio.volume = volume;
        self.send_to_playback(LogicToPlaybackMessage::SetVolume(volume));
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

    /// Returns the cover art IDs of the albums within a few albums either side
    /// of the next track's album, excluding that album itself (which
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
    /// Reloads the library from a different server. Stops playback, drops
    /// everything that belonged to the previous server, and re-fetches.
    pub fn reload_library(&mut self, server: Server) {
        // Replacing the session retires it, so that none of its tasks touch
        // the state from here on, shuts down its playback thread, and drops
        // what it knew about the server.
        self.session = Session::new(
            server,
            self.library_cache_dir.as_deref(),
            self.state.clone(),
            self.errors.clone(),
        );
        {
            let mut st = self.write_state();
            *st = st.for_new_server();
        }

        self.initial_fetch(None);
    }

    fn initial_fetch(&self, restore: Option<TrackAndPosition>) {
        let run = InitialFetch {
            tasks: self.session.tasks.clone(),
            cache: self.session.library_cache.clone(),
            library_populated_tx: self.library_populated_tx.clone(),
            new_playback_thread: PlaybackThread::new,
        };
        self.spawn(run.run(restore));
    }

    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        drop(self.runtime.spawn(task));
    }

    /// Sends a message to the playback thread, if it is running.
    fn send_to_playback(&self, message: LogicToPlaybackMessage) {
        if let Some(pt) = self.session.playback_thread() {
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
    use std::time::Instant;

    use blackbird_test_support::MockServer;

    use super::*;
    use crate::{
        playback_thread::TrackLoadMode,
        queue::{LoadFailure, RequestId},
        test_support::raw_library,
    };

    /// What a quiet logic needs kept alive: the server it talks to, and the
    /// receivers of what it delivers.
    struct Quiet {
        _server: MockServer,
        receivers: LogicReceivers,
    }

    impl Quiet {
        /// The errors reported since the last call.
        fn errors(&self) -> Vec<LogicError> {
            self.receivers.error_rx.try_iter().collect()
        }
    }

    /// Builds a `Logic` against a server that never responds, so that its
    /// initial fetch never gets past `ping` to touch the state, and requests
    /// stay in flight. The returned `Quiet` must be kept alive for the
    /// duration of the test.
    fn quiet_logic() -> (Logic, Quiet) {
        let server = MockServer::never_responding();
        let (logic, receivers) = Logic::new(LogicArgs::for_test(server.base_url()));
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
        logic.schedule_play_track(&track_id);
        assert!(!logic.read_state().queue.is_loading(&track_id));
        deposit_playback_thread(&logic);

        logic.update();

        assert!(logic.session.playback_thread().is_some());
        assert!(logic.read_state().queue.is_loading(&track_id));
    }

    /// A refused play leaves the queue where it was, rather than moving it to
    /// a track that never plays.
    #[test]
    fn play_is_refused_without_moving_the_queue_while_the_server_is_unreachable() {
        let (mut logic, quiet) = quiet_logic();
        let tracks: Vec<TrackId> = ["t1", "t2", "t3"].map(|t| TrackId(t.into())).into();
        logic.set_queue_order(tracks.clone(), 1);
        logic.session.connection = Connection::Unreachable("connection refused".into());

        logic.handle(LogicRequestMessage::Next);
        logic.handle(LogicRequestMessage::Previous);
        logic.handle(LogicRequestMessage::NextGroup);
        logic.request_play_track(&tracks[2], PlayPick::Anchor);

        let st = logic.read_state();
        assert_eq!(st.queue.ordered_tracks(), tracks);
        assert_eq!(st.queue.current_index(), 1);
        assert!(st.queue.current_target().is_none());
        assert!(!st.queue.has_pending_play());
        let errors = quiet.errors();
        assert_eq!(errors.len(), 4);
        assert!(
            errors
                .iter()
                .all(|e| matches!(e, LogicError::ServerUnreachable { .. }))
        );
    }

    /// A play requested while connecting waits for the connection, and is
    /// cancelled if the server turns out to be unreachable.
    #[test]
    fn an_unreachable_server_cancels_a_pending_play() {
        let (mut logic, _quiet) = quiet_logic();
        logic.schedule_play_track(&TrackId("t".into()));
        assert!(logic.read_state().queue.has_pending_play());

        logic
            .session
            .tasks
            .notify(Internal::Unreachable("offline".into()));
        logic.update();

        assert!(matches!(
            logic.session.connection,
            Connection::Unreachable(_)
        ));
        let st = logic.read_state();
        assert!(!st.queue.has_pending_play());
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
        logic
            .session
            .tasks
            .notify(Internal::PlaybackReady(PlaybackThread::for_test(
                AudioSettings::default(),
                logic.session.tasks.playback_events.clone(),
            )));
    }

    /// Sets up a logic with a playback thread whose current track is `track_id`,
    /// in `playback_state`, and returns the request id that claimed it.
    fn logic_playing(
        track_id: &TrackId,
        playback_state: PlaybackState,
    ) -> (Logic, Quiet, RequestId) {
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
        assert!(st.queue.play_pending_since().is_some());
        assert!(st.queue.is_loading(&track_id));
    }

    #[test]
    fn play_after_stop_reschedules_the_current_target() {
        let track_id = TrackId("t".into());
        let (logic, _server, stopped) = logic_playing(&track_id, PlaybackState::Stopped);

        logic.play_current();

        let st = logic.read_state();
        let request_id = st.queue.target_request_id().unwrap();
        assert_ne!(request_id, stopped);
        assert!(st.queue.is_loading(&track_id));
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
        assert!(!st.queue.has_pending_play());
        assert!(!st.queue.is_loading(&track_id));
    }

    #[test]
    fn library_replacement_drops_the_gapless_next_track() {
        let (mut logic, _server) = quiet_logic();
        logic
            .write_state()
            .queue
            .set_next_track_appended(TrackId("next".into()));
        logic.session.tasks.notify(Internal::LibraryReplaced);

        logic.update();

        assert!(logic.read_state().queue.next_track_appended().is_none());
    }

    #[test]
    fn unavailable_playback_is_reported_and_stops_the_loading_indicator() {
        let (mut logic, quiet) = quiet_logic();
        logic.write_state().queue.play_target(TrackLoadMode::Play);
        logic
            .session
            .tasks
            .playback_events
            .send(PlaybackToLogicMessage::AudioUnavailable(
                "no audio device".into(),
            ))
            .unwrap();

        logic.update();

        assert!(!logic.read_state().queue.has_pending_play());
        assert!(matches!(
            quiet.errors().as_slice(),
            [LogicError::AudioUnavailable { error }] if error == "no audio device"
        ));
    }

    #[test]
    fn reloading_drops_everything_from_the_previous_server() {
        let (mut logic, _server) = quiet_logic();
        let new_server = MockServer::never_responding();
        logic
            .session
            .tasks
            .extensions
            .set(vec![extension(SONIC_SIMILARITY_EXTENSION)]);
        logic.session.connection = Connection::Unreachable("offline".into());
        logic.session.library_load_error = Some("offline".into());
        logic.write_state().playback_mode = PlaybackMode::Shuffle;

        logic.reload_library(other_server(&new_server));

        assert!(
            !logic
                .session
                .tasks
                .extensions
                .supports(SONIC_SIMILARITY_EXTENSION)
        );
        assert!(matches!(logic.session.connection, Connection::Connecting));
        assert!(logic.library_load_error().is_none());
        // Settings survive the switch.
        assert_eq!(logic.get_playback_mode(), PlaybackMode::Shuffle);
        assert!(logic.session.tasks.transcode);
    }

    fn other_server(server: &MockServer) -> Server {
        Server {
            base_url: server.base_url().to_string(),
            username: "other".into(),
            password: "password".into(),
            transcode: true,
        }
    }

    /// The previous server's playback thread can send events until it sees
    /// that it is to shut down; they are about tracks the new server doesn't
    /// have.
    #[test]
    fn playback_events_from_the_previous_server_are_dropped() {
        let (mut logic, _quiet) = quiet_logic();
        let new_server = MockServer::never_responding();
        let mut subscriber = logic.subscribe_to_playback_events();
        let old_events = logic.session.tasks.playback_events.clone();
        let position = || {
            PlaybackToLogicMessage::PositionChanged(TrackAndPosition {
                track_id: TrackId("t".into()),
                position: Duration::from_secs(3),
            })
        };

        old_events.send(position()).unwrap();
        logic.update();
        assert_eq!(logic.get_playing_track_id(), Some(TrackId("t".into())));
        assert!(subscriber.try_recv().is_ok());

        old_events.send(position()).unwrap();
        logic.reload_library(other_server(&new_server));
        // The session is gone, so this has nowhere to go.
        assert!(old_events.send(position()).is_err());
        logic.update();
        assert_eq!(logic.get_playing_track_id(), None);
        assert!(subscriber.try_recv().is_err());
    }

    /// The new server's same ids may name other tracks and art, so what the
    /// previous server answers isn't delivered for them.
    #[test]
    fn answers_from_the_previous_server_are_dropped() {
        let (mut logic, quiet) = quiet_logic();
        let new_server = MockServer::never_responding();
        let track_id = TrackId("t".into());
        logic.request_cover_art(&CoverArtId("c".into()), None);
        logic.request_lyrics(&track_id);
        logic.request_similar_songs(&track_id, 5);

        let client = Arc::downgrade(&logic.session.tasks.client);
        logic.reload_library(other_server(&new_server));
        // Dropping the server closes its connections, which fails the
        // requests. Their tasks are done once the last of them lets go of
        // the client.
        let Quiet { _server, receivers } = quiet;
        drop(_server);
        let deadline = Instant::now() + Duration::from_secs(5);
        while client.strong_count() > 0 {
            assert!(Instant::now() < deadline, "the requests should fail");
            std::thread::sleep(Duration::from_millis(1));
        }

        assert!(receivers.cover_art_loaded_rx.try_recv().is_err());
        assert!(receivers.lyrics_loaded_rx.try_recv().is_err());
        assert!(receivers.similar_songs_loaded_rx.try_recv().is_err());
        assert!(receivers.error_rx.try_recv().is_err());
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

    /// A failed fetch is answered too, so that the requester knows it can
    /// try again.
    #[test]
    fn a_failed_cover_art_fetch_is_delivered_without_an_image() {
        // `getCoverArt` isn't stubbed, so the fetch fails.
        let server = MockServer::spawn();
        let (logic, receivers) = Logic::new(LogicArgs::for_test(server.base_url()));
        let cover_art_id = CoverArtId("c".into());

        logic.request_cover_art(&cover_art_id, Some(64));

        let delivered = receivers
            .cover_art_loaded_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the cover art delivery should arrive");
        assert_eq!(delivered.cover_art_id, cover_art_id);
        assert_eq!(delivered.requested_size, Some(64));
        assert!(delivered.cover_art.is_none());
        assert!(receivers.error_rx.try_iter().any(
            |e| matches!(e, LogicError::CoverArtFetchFailed { cover_art_id, .. } if cover_art_id.0 == "c")
        ));
    }

    /// A server whose extensions don't include lyrics isn't asked for them,
    /// so it doesn't report a failure for every track played.
    #[test]
    fn lyrics_are_not_fetched_from_a_server_without_the_extension() {
        let server = MockServer::spawn();
        let (logic, receivers) = Logic::new(LogicArgs::for_test(server.base_url()));
        logic
            .session
            .tasks
            .extensions
            .set(vec![extension(SONIC_SIMILARITY_EXTENSION)]);

        logic.request_lyrics(&TrackId("t".into()));
        let delivered = receivers
            .lyrics_loaded_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the lyrics delivery should arrive");
        assert!(delivered.lyrics.is_none());
        assert!(
            !server
                .hit_endpoints()
                .iter()
                .any(|e| e == "getLyricsBySongId")
        );
    }

    fn extension(name: &str) -> bs::OpenSubsonicExtension {
        bs::OpenSubsonicExtension {
            name: name.to_string(),
            versions: vec![1],
        }
    }

    /// Builds a `Logic` against a mock server that answers only `endpoint`,
    /// with `fields`, and injects the given extensions into its session. The
    /// initial fetch fails at `ping`, which isn't stubbed, so it never
    /// overwrites the injected extensions.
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
        logic.session.tasks.extensions.set(extensions);
        (logic, receivers.similar_songs_loaded_rx, server)
    }

    #[test]
    fn similar_songs_come_from_sonic_similarity_when_the_server_advertises_it() {
        let (logic, rx, _server) = logic_with_extensions(
            vec![
                extension(LYRICS_EXTENSION),
                extension(SONIC_SIMILARITY_EXTENSION),
            ],
            "getSonicSimilarTracks",
            r#""sonicSimilarTracks":{"track":[{"id":"sonic","isDir":false,"title":"Sonic"}]}"#,
        );
        logic.request_similar_songs(&TrackId("seed".into()), 5);
        let delivered = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("similar-songs delivery should arrive");
        let ids: Vec<&str> = delivered.similar.iter().map(|t| t.id.0.as_str()).collect();
        assert_eq!(ids, ["sonic"]);
    }

    #[test]
    fn similar_songs_fall_back_to_get_similar_songs_without_sonic_similarity() {
        // `getSimilarSongs` takes the song's ID, rather than the artist's.
        let (logic, rx, server) = logic_with_extensions(
            vec![extension(LYRICS_EXTENSION)],
            "getSimilarSongs",
            r#""similarSongs":{"song":[{"id":"song","isDir":false,"title":"Song"},{"id":"dir","isDir":true,"title":"Folder"}]}"#,
        );
        logic.request_similar_songs(&TrackId("seed".into()), 5);
        let delivered = rx
            .recv_timeout(Duration::from_secs(5))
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
            .any(|e| matches!(e, LogicError::SimilarSongsFetchFailed { track, .. } if track.id.0 == "seed"));
        assert!(reported);
    }

    /// Entering a shuffle mode plays a fresh permutation, rather than the one
    /// left from the last time it was entered, while choosing the mode that is
    /// already set keeps the order.
    #[test]
    fn entering_a_shuffle_mode_reshuffles_the_queue() {
        let (logic, _quiet) = quiet_logic();
        // Enough albums and tracks that a fresh permutation is all but
        // certain to differ.
        logic.replace_library(raw_library(&[
            ("a0", &["t00", "t01"]),
            ("a1", &["t10", "t11"]),
            ("a2", &["t20", "t21"]),
            ("a3", &["t30", "t31"]),
            ("a4", &["t40", "t41"]),
            ("a5", &["t50", "t51"]),
            ("a6", &["t60", "t61"]),
            ("a7", &["t70", "t71"]),
            ("a8", &["t80", "t81"]),
            ("a9", &["t90", "t91"]),
        ]));
        let order = || logic.read_state().queue.ordered_tracks().to_vec();

        for mode in [PlaybackMode::Shuffle, PlaybackMode::GroupShuffle] {
            logic.set_playback_mode(mode);
            let first = order();
            logic.set_playback_mode(mode);
            assert_eq!(order(), first, "{mode:?} chosen again");
            logic.set_playback_mode(PlaybackMode::Sequential);
            logic.set_playback_mode(mode);
            assert_ne!(order(), first, "{mode:?} entered again");
        }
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
            .session
            .tasks
            .notify(Internal::LoadFailed(LoadFailure {
                track_id: tracks[0].clone(),
                request_id: failed,
            }));
        logic.update();
        assert_eq!(logic.read_state().queue.current_target(), Some(&tracks[0]));

        // Still the target: skip to the next track.
        let failed = logic.write_state().queue.claim_target(tracks[0].clone());
        logic
            .session
            .tasks
            .notify(Internal::LoadFailed(LoadFailure {
                track_id: tracks[0].clone(),
                request_id: failed,
            }));
        logic.update();
        assert_eq!(logic.read_state().queue.current_target(), Some(&tracks[1]));
    }

    #[test]
    fn a_staged_track_that_fails_to_decode_is_reported_without_skipping() {
        let track_id = TrackId("t".into());
        let (mut logic, quiet, request_id) = logic_playing(&track_id, PlaybackState::Playing);
        logic
            .session
            .tasks
            .playback_events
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
            [LogicError::DecodeTrackFailed { track, .. }] if track.id.0 == "next"
        ));
    }

    /// Repeating one track needs no special handling at the end of the
    /// track: its queue is the track alone, so advancing replays it.
    #[test]
    fn repeat_one_replays_the_track_when_it_ends() {
        let track_id = TrackId("t2".into());
        let (mut logic, _quiet, request_id) = logic_playing(&track_id, PlaybackState::Playing);
        logic.replace_library(raw_library(&[("a1", &["t1", "t2", "t3"])]));
        logic.set_playback_mode(PlaybackMode::RepeatOne);
        logic
            .session
            .tasks
            .playback_events
            .send(PlaybackToLogicMessage::TrackEnded)
            .unwrap();

        logic.update();

        let st = logic.read_state();
        assert_eq!(st.queue.current_target(), Some(&track_id));
        assert_ne!(st.queue.target_request_id(), Some(request_id));
        assert!(st.queue.is_loading(&track_id));
    }

    /// A track picked near the end of the playing one keeps loading while
    /// the playing one finishes; its end mustn't advance past the pick.
    #[test]
    fn the_end_of_the_playing_track_does_not_skip_a_loading_pick() {
        let (mut logic, _quiet, _) = logic_playing(&TrackId("t1".into()), PlaybackState::Playing);
        logic.replace_library(raw_library(&[("a1", &["t1", "t2", "t3"])]));
        let pick = TrackId("t2".into());
        logic.request_play_track(&pick, PlayPick::Navigate);
        logic
            .session
            .tasks
            .playback_events
            .send(PlaybackToLogicMessage::TrackEnded)
            .unwrap();

        logic.update();

        assert_eq!(logic.read_state().queue.current_target(), Some(&pick));
    }

    /// A track can start just as another is picked, in which case the main
    /// thread only learns of it after the pick. The pick must still play.
    #[test]
    fn a_track_that_starts_late_does_not_replace_a_newer_pick() {
        let (mut logic, _quiet, _) = logic_playing(&TrackId("t1".into()), PlaybackState::Playing);
        logic.replace_library(raw_library(&[("a1", &["t1", "t2", "t3"])]));
        let pick = TrackId("t3".into());
        logic.request_play_track(&pick, PlayPick::Anchor);
        let late = TrackAndPosition {
            track_id: TrackId("t2".into()),
            position: Duration::ZERO,
        };
        logic
            .session
            .tasks
            .playback_events
            .send(PlaybackToLogicMessage::TrackStarted(late.clone()))
            .unwrap();

        logic.update();

        let st = logic.read_state();
        assert_eq!(st.queue.current_target(), Some(&pick));
        assert_eq!(st.queue.current(), Some(&pick));
        assert!(st.queue.has_pending_play());
        // What is heard is still shown until then.
        assert_eq!(st.current_track_and_position, Some(late));
    }

    /// The tracks around the target are only downloaded once it has been, one
    /// after the other.
    #[test]
    fn the_next_track_is_downloaded_once_the_target_is_cached() {
        let target = TrackId("t1".into());
        let (mut logic, _quiet, _) = logic_playing(&target, PlaybackState::Playing);
        logic.replace_library(raw_library(&[("a1", &["t1", "t2", "t3"])]));
        logic.request_play_track(&target, PlayPick::Anchor);
        assert!(logic.read_state().queue.is_loading(&target));

        {
            let mut st = logic.write_state();
            let download = st.queue.begin_load(target.clone());
            download.audio.complete();
            assert!(st.queue.finish_load(&download));
        }
        logic.session.tasks.notify(Internal::TrackCached);
        logic.update();

        assert!(logic.read_state().queue.is_loading(&TrackId("t2".into())));
    }

    #[test]
    fn a_decode_failure_of_a_track_no_longer_the_target_does_not_skip() {
        let (mut logic, quiet, _) = logic_playing(&TrackId("t1".into()), PlaybackState::Playing);
        logic.replace_library(raw_library(&[("a1", &["t1", "t2", "t3"])]));
        let pick = TrackId("t2".into());
        logic.request_play_track(&pick, PlayPick::Navigate);
        logic
            .session
            .tasks
            .playback_events
            .send(PlaybackToLogicMessage::FailedToPlayTrack(
                TrackId("t1".into()),
                "bad data".into(),
            ))
            .unwrap();

        logic.update();

        assert_eq!(logic.read_state().queue.current_target(), Some(&pick));
        assert!(matches!(
            quiet.errors().as_slice(),
            [LogicError::DecodeTrackFailed { track, .. }] if track.id.0 == "t1"
        ));
    }

    /// The track a decode failure leaves as the target, out of "t1" to "t3",
    /// when "t1" is the target and was to start in `mode`.
    fn target_after_a_decode_failure(mode: TrackLoadMode) -> Option<TrackId> {
        let (mut logic, _quiet) = quiet_logic();
        let tracks = ["t1", "t2", "t3"].map(|t| TrackId(t.into()));
        logic.set_queue_order(tracks.to_vec(), 0);
        {
            let mut st = logic.write_state();
            st.queue.claim_target(tracks[0].clone());
            st.queue.play_target(mode);
            st.queue.cache(tracks[0].clone(), &[1, 2, 3]);
            assert!(matches!(
                queue::start_pending_play(&mut st, true),
                queue::TargetStart::Send(_)
            ));
        }
        logic
            .session
            .tasks
            .playback_events
            .send(PlaybackToLogicMessage::FailedToPlayTrack(
                tracks[0].clone(),
                "bad data".into(),
            ))
            .unwrap();

        logic.update();

        logic.read_state().queue.current_target().cloned()
    }

    /// The last session's track is restored paused, so if it can't be
    /// decoded, nothing is played in its place, unlike for a track the user
    /// asked to play.
    #[test]
    fn only_a_played_track_is_skipped_when_it_fails_to_decode() {
        assert_eq!(
            target_after_a_decode_failure(TrackLoadMode::Play),
            Some(TrackId("t2".into()))
        );
        assert_eq!(
            target_after_a_decode_failure(TrackLoadMode::Paused(Duration::from_secs(30))),
            None
        );
    }

    /// Picking a track whose audio is already being fetched (e.g. by the
    /// prefetch) waits for that download instead of starting another, and
    /// plays the track once it arrives.
    #[test]
    fn playing_a_track_that_is_loading_waits_for_its_download() {
        let (logic, _quiet, _) = logic_playing(&TrackId("t".into()), PlaybackState::Playing);
        let next = TrackId("next".into());
        let download = logic.write_state().queue.begin_load(next.clone());

        logic.schedule_play_track(&next);
        let mut st = logic.write_state();
        assert!(matches!(
            queue::start_pending_play(&mut st, true),
            queue::TargetStart::Wait
        ));

        download.audio.append(&[1, 2, 3]);
        download.audio.complete();
        assert!(st.queue.finish_load(&download));
        assert!(matches!(
            queue::start_pending_play(&mut st, true),
            queue::TargetStart::Send(LogicToPlaybackMessage::LoadTrack { track, mode: TrackLoadMode::Play })
                if track.track_id == next
        ));
        // Handed over once only.
        assert!(matches!(
            queue::start_pending_play(&mut st, true),
            queue::TargetStart::Wait
        ));
    }
}

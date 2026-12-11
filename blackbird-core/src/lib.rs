pub mod util;

pub use blackbird_state;
use blackbird_state::{AlbumId, CoverArtId, Track, TrackId};
pub use blackbird_subsonic as bs;
use smol_str::SmolStr;

use std::{
    path::PathBuf,
    sync::{
        Arc, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

mod render;
pub use render::VisibleGroupSet;

#[cfg(feature = "audio")]
mod playback_source;
mod playback_thread;
use playback_thread::{LogicToPlaybackMessage, PlaybackThread, TrackLoadMode, TrackPlayback};
pub use playback_thread::{PlaybackState, PlaybackToLogicMessage, PlaybackToLogicRx};

mod tokio_thread;
use tokio_thread::TokioThread;

pub(crate) mod queue;

mod app_state;
pub use app_state::{
    AppState, AppStateError, PlaybackMode, ScrobbleState, SortOrder, TrackAndPosition,
};

mod library;
pub use library::Library;

mod initial_fetch;
use initial_fetch::{Generation, InitialFetch};

mod library_cache;
use library_cache::LibraryCache;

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
    /// `initial_fetch` run stops touching the state.
    library_generation: Arc<AtomicU64>,
    /// Where the library cache is kept, if caching is enabled.
    library_cache_dir: Option<PathBuf>,

    logic_request_tx: LogicRequestHandle,
    logic_request_rx: std::sync::mpsc::Receiver<LogicRequestMessage>,

    cover_art_loaded_tx: std::sync::mpsc::Sender<CoverArt>,
    lyrics_loaded_tx: std::sync::mpsc::Sender<LyricsData>,
    similar_songs_loaded_tx: std::sync::mpsc::Sender<SimilarSongsData>,
    library_populated_tx: std::sync::mpsc::Sender<()>,
    track_updated_tx: std::sync::mpsc::Sender<()>,

    /// Guards against duplicate in-flight lyrics requests for the same track.
    last_requested_lyrics_track: std::sync::Mutex<Option<TrackId>>,
    /// Guards against duplicate in-flight similar-songs requests for the same track.
    last_requested_similar_track: std::sync::Mutex<Option<TrackId>>,

    state: Arc<RwLock<AppState>>,
    client: Arc<bs::Client>,
    transcode: bool,
}
#[derive(Debug, Clone)]
pub enum LogicRequestMessage {
    PlayCurrent,
    PauseCurrent,
    ToggleCurrent,
    StopCurrent,
    Seek(Duration),
    SeekBy { seconds: i64 },
    Next,
    Previous,
    NextGroup,
    PreviousGroup,
}
#[derive(Clone)]
pub struct LogicRequestHandle(std::sync::mpsc::Sender<LogicRequestMessage>);
impl LogicRequestHandle {
    pub fn send(&self, message: LogicRequestMessage) {
        self.0.send(message).unwrap();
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
/// art kept warm, approximating a page of albums in either client.
pub const NEXT_TRACK_SURROUNDING_GROUPS: usize = 3;

#[derive(Debug, Clone)]
pub struct LyricsData {
    pub track_id: TrackId,
    pub lyrics: Option<bs::StructuredLyrics>,
}

#[derive(Debug, Clone)]
pub struct SimilarSongsData {
    pub track_id: TrackId,
    pub similar: Vec<bs::Child>,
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
        state: &AppState,
    ) -> Option<TrackDisplayDetails> {
        let track = state.library.track_map.get(&track_and_position.track_id)?;
        let album = state.library.albums.get(track.album_id.as_ref()?)?;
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
    pub fn from_track_id(track_id: &TrackId, state: &AppState) -> Option<TrackDisplayDetails> {
        TrackDisplayDetails::from_track_and_position(
            &TrackAndPosition {
                track_id: track_id.clone(),
                position: Duration::from_secs(0),
            },
            state,
        )
    }

    /// Returns a string representation of the track, including the album artist, track title, and duration,
    /// or the track ID if no information is available.
    pub fn string_report_without_time(track_id: &TrackId, state: &AppState) -> String {
        TrackDisplayDetails::from_track_id(track_id, state)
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
    pub base_url: String,
    pub username: String,
    pub password: String,
    pub transcode: bool,
    pub volume: f32,
    pub apply_replaygain: bool,
    pub replaygain_preamp_db: f32,
    pub sort_order: SortOrder,
    pub playback_mode: PlaybackMode,
    pub last_playback: Option<(TrackId, Duration)>,
    /// The directory to keep the library cache in, or `None` to always fetch
    /// the library from the server before showing it.
    pub library_cache_dir: Option<PathBuf>,
    pub cover_art_loaded_tx: std::sync::mpsc::Sender<CoverArt>,
    pub lyrics_loaded_tx: std::sync::mpsc::Sender<LyricsData>,
    pub similar_songs_loaded_tx: std::sync::mpsc::Sender<SimilarSongsData>,
    pub library_populated_tx: std::sync::mpsc::Sender<()>,
    pub track_updated_tx: std::sync::mpsc::Sender<()>,
}

impl Logic {
    pub fn new(
        LogicArgs {
            base_url,
            username,
            password,
            transcode,
            volume,
            apply_replaygain,
            replaygain_preamp_db,
            sort_order,
            playback_mode,
            last_playback,
            library_cache_dir,
            cover_art_loaded_tx,
            lyrics_loaded_tx,
            similar_songs_loaded_tx,
            library_populated_tx,
            track_updated_tx,
        }: LogicArgs,
    ) -> Self {
        let state = Arc::new(RwLock::new(AppState {
            volume,
            apply_replaygain,
            replaygain_preamp_db,
            sort_order,
            playback_mode,
            ..AppState::default()
        }));
        let library_cache = library_cache_dir
            .as_deref()
            .map(|dir| LibraryCache::new(dir, &base_url, &username));
        let client = Arc::new(bs::Client::new(
            base_url,
            username,
            password,
            "blackbird".to_string(),
        ));

        let tokio_thread = TokioThread::new();

        // Create the broadcast channel for playback events. The playback thread
        // is created later (after a successful server connection), but
        // subscribers need to exist from startup.
        let (playback_event_tx, playback_to_logic_rx) =
            tokio::sync::broadcast::channel::<PlaybackToLogicMessage>(100);

        let (logic_request_tx, logic_request_rx) =
            std::sync::mpsc::channel::<LogicRequestMessage>();

        // Set the scroll target to the last played track so the UI scrolls to it.
        if let Some((ref track_id, _)) = last_playback {
            state.write().unwrap().last_requested_track_for_ui_scroll = Some(track_id.clone());
        }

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

            cover_art_loaded_tx,
            lyrics_loaded_tx,
            similar_songs_loaded_tx,
            library_populated_tx,
            track_updated_tx,

            last_requested_lyrics_track: std::sync::Mutex::new(None),
            last_requested_similar_track: std::sync::Mutex::new(None),

            state,
            client,
            transcode,
        };
        logic.initial_fetch(library_cache, last_playback);
        logic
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
            // The next track may differ in the new queue, so drop any
            // gapless-queued track, as when the playback mode changes.
            self.write_state().queue.next_track_appended = None;
            self.send_to_playback(LogicToPlaybackMessage::ClearQueuedNextTracks);
            if self.read_state().queue.current_target.is_some() {
                self.ensure_cache_window();
            }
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
                            &self.state.read().unwrap(),
                        )
                    );
                    self.ensure_cache_window();

                    let mut st = self.write_state();
                    st.current_track_and_position = Some(track_and_position.clone());
                    st.started_loading_track = None;

                    // Sync current_target with the actual current track.
                    // This is important for detecting pending track changes in gapless logic.
                    st.queue.current_target = Some(track_and_position.track_id.clone());

                    // Advance current_index if this was a gapless transition (the
                    // playback thread moved to the next track without going through
                    // schedule_next_track, so the index is stale).
                    let ordered = &st.queue.ordered_tracks;
                    if !ordered.is_empty() {
                        let next_index = (st.queue.current_index + 1) % ordered.len();
                        if ordered[next_index] == track_and_position.track_id {
                            st.queue.current_index = next_index;
                        }
                    }

                    // Reset next track append tracking for gapless playback.
                    st.queue.next_track_appended = None;

                    // Reset scrobble state for new track
                    st.scrobble_state = ScrobbleState {
                        track_id: Some(track_and_position.track_id.clone()),
                        has_scrobbled: false,
                        accumulated_listening_time: Duration::ZERO,
                        last_position: Duration::ZERO,
                    };
                    tracing::debug!(
                        "Scrobble state reset for track: {}",
                        track_and_position.track_id
                    );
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
                    tracing::error!(
                        "Failed to play track `{}`: {error}",
                        TrackDisplayDetails::string_report_without_time(
                            &track_id,
                            &self.state.read().unwrap()
                        )
                    );
                    self.write_state().error =
                        Some(AppStateError::DecodeTrackFailed { track_id, error });
                    self.schedule_next_track();
                }
                PlaybackToLogicMessage::PlaybackStateChanged(s) => {
                    self.write_state().playback_state = s;
                }
            }
        }

        // Handle deferred auto-skip after load error.
        let should_skip = self.read_state().queue.pending_skip_after_error;
        if should_skip {
            self.schedule_next_track();
            self.write_state().queue.pending_skip_after_error = false;
            changed = true;
        }

        while let Ok(event) = self.logic_request_rx.try_recv() {
            changed = true;
            match event {
                LogicRequestMessage::PlayCurrent => self.play_current(),
                LogicRequestMessage::PauseCurrent => self.pause_current(),
                LogicRequestMessage::ToggleCurrent => self.toggle_current(),
                LogicRequestMessage::StopCurrent => self.stop_current(),
                LogicRequestMessage::Seek(duration) => self.seek_current(duration),
                LogicRequestMessage::SeekBy { seconds } => {
                    let Some(playing_info) = self.get_track_display_details() else {
                        continue;
                    };
                    let current_position = playing_info.track_position;
                    let duration = Duration::from_secs(seconds.unsigned_abs());
                    self.seek_current(if seconds > 0 {
                        current_position + duration
                    } else {
                        current_position.saturating_sub(duration)
                    });
                }
                LogicRequestMessage::Next => {
                    tracing::debug!("User requested Next");
                    self.next()
                }
                LogicRequestMessage::Previous => {
                    tracing::debug!("User requested Previous");
                    self.previous()
                }
                LogicRequestMessage::NextGroup => {
                    tracing::debug!("User requested NextGroup");
                    self.next_group()
                }
                LogicRequestMessage::PreviousGroup => {
                    tracing::debug!("User requested PreviousGroup");
                    self.previous_group()
                }
            }
        }

        // Gapless playback: Try to append next track if available
        // Only do this if there's no pending track change (i.e., current_target matches current track)
        if let Some(current_id) = self.get_playing_track_id() {
            let pending_track_change = {
                let st = self.read_state();
                st.queue.current_target.as_ref() != Some(&current_id)
            };

            // Don't append if we're in the middle of changing tracks
            if !pending_track_change && let Some(next_id) = self.compute_next_track_id() {
                let (already_appended, audio_data, replaygain) = {
                    let st = self.read_state();
                    (
                        st.queue.next_track_appended.as_ref() == Some(&next_id),
                        st.queue.audio_cache.get(&next_id).cloned(),
                        queue::replaygain_for_track(&st, &next_id),
                    )
                };

                if !already_appended && let Some(data) = audio_data {
                    tracing::debug!("Appending next track for gapless playback: {}", next_id);
                    self.send_to_playback(LogicToPlaybackMessage::AppendNextTrack(TrackPlayback {
                        track_id: next_id.clone(),
                        data,
                        replaygain,
                    }));
                    self.write_state().queue.next_track_appended = Some(next_id);
                }
            }
        }

        changed
    }
}
impl Logic {
    pub fn play_current(&self) {
        if self.resume_after_stop() {
            return;
        }
        self.send_to_playback(LogicToPlaybackMessage::Play);
    }

    pub fn pause_current(&self) {
        self.send_to_playback(LogicToPlaybackMessage::Pause);
    }

    pub fn toggle_current(&self) {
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
        let Some(target) = self.read_state().queue.current_target.clone() else {
            return false;
        };
        self.schedule_play_track(&target);
        true
    }

    pub fn stop_current(&self) {
        self.send_to_playback(LogicToPlaybackMessage::StopPlayback);
    }

    pub fn seek_current(&self, position: Duration) {
        self.apply_seek_to_state(position);
        self.send_to_playback(LogicToPlaybackMessage::Seek(position));
    }

    /// Seek without debouncing. Used on scrub bar release to ensure the
    /// final position is always applied.
    pub fn seek_current_immediate(&self, position: Duration) {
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
            st.scrobble_state = ScrobbleState {
                track_id: Some(track_id),
                ..Default::default()
            };
        }
    }

    pub fn next(&self) {
        self.schedule_next_track();
    }

    pub fn previous(&self) {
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

    pub fn next_group(&self) {
        self.schedule_next_group();
    }

    pub fn previous_group(&self) {
        self.schedule_previous_group();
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
        let client = self.client.clone();
        let state = self.state.clone();
        let cover_art_id = cover_art_id.clone();
        let cover_art_loaded_tx = self.cover_art_loaded_tx.clone();
        self.tokio_thread.spawn(async move {
            match client.get_cover_art(cover_art_id.0.as_str(), size).await {
                Ok(cover_art) => {
                    cover_art_loaded_tx
                        .send(CoverArt {
                            cover_art_id: cover_art_id.clone(),
                            cover_art,
                            requested_size: size,
                        })
                        .unwrap();
                }
                Err(e) => {
                    let mut state = state.write().unwrap();
                    state.error = Some(AppStateError::CoverArtFetchFailed {
                        cover_art_id: cover_art_id.clone(),
                        error: e.to_string(),
                    });
                }
            }
        });
    }

    pub fn set_track_starred(&self, track_id: &TrackId, starred: bool) {
        let client = self.client.clone();
        let state = self.state.clone();
        let track_id = track_id.clone();
        let track_updated_tx = self.track_updated_tx.clone();

        self.tokio_thread.spawn(async move {
            // Immediately update the track in the UI to avoid latency, and assume
            // the server will confirm the operation.
            let old_starred = {
                let mut st = state.write().unwrap();
                let old = st.library.set_track_starred(&track_id, starred);
                // Recompute the queue if the current mode depends on liked status.
                if matches!(
                    st.playback_mode,
                    PlaybackMode::LikedShuffle | PlaybackMode::LikedGroupShuffle
                ) {
                    queue::recompute_queue_on_state(&mut st, None);
                }
                old
            };

            // Notify clients that the optimistic update landed. Without this, a
            // render that ran between this spawn and the state write above
            // rebuilt the library cache from stale data and marked it clean,
            // leaving the heart stuck on the old value until an unrelated event
            // dirtied it again.
            let _ = track_updated_tx.send(());

            let operation = if starred {
                client
                    .star([bs::StarTarget::Track(track_id.0.to_string())])
                    .await
            } else {
                client
                    .unstar([bs::StarTarget::Track(track_id.0.to_string())])
                    .await
            };

            let Err(e) = operation else {
                return;
            };

            let track_id = track_id.clone();
            let error = e.to_string();

            if let Some(old_starred) = old_starred {
                state
                    .write()
                    .unwrap()
                    .library
                    .set_track_starred(&track_id, old_starred);
            }

            state.write().unwrap().error = Some(if starred {
                AppStateError::StarTrackFailed { track_id, error }
            } else {
                AppStateError::UnstarTrackFailed { track_id, error }
            });

            // The optimistic update was just rolled back; notify clients so they
            // show the reverted state.
            let _ = track_updated_tx.send(());
        });
    }

    pub fn set_album_starred(&self, album_id: &AlbumId, starred: bool) {
        let client = self.client.clone();
        let state = self.state.clone();
        let album_id = album_id.clone();
        let track_updated_tx = self.track_updated_tx.clone();

        self.tokio_thread.spawn(async move {
            // Immediately update the album in the UI to avoid latency, and assume
            // the server will confirm the operation.
            let old_starred = {
                let mut st = state.write().unwrap();
                let old = st.library.set_album_starred(&album_id, starred);
                // Recompute the queue if the current mode depends on liked status.
                if matches!(
                    st.playback_mode,
                    PlaybackMode::LikedShuffle | PlaybackMode::LikedGroupShuffle
                ) {
                    queue::recompute_queue_on_state(&mut st, None);
                }
                old
            };

            // Notify clients that the optimistic update landed; see
            // `set_track_starred` for why this is necessary.
            let _ = track_updated_tx.send(());

            let operation = if starred {
                client
                    .star([bs::StarTarget::Album(album_id.0.to_string())])
                    .await
            } else {
                client
                    .unstar([bs::StarTarget::Album(album_id.0.to_string())])
                    .await
            };

            let Err(e) = operation else {
                return;
            };

            let album_id = album_id.clone();
            let error = e.to_string();

            if let Some(old_starred) = old_starred {
                state
                    .write()
                    .unwrap()
                    .library
                    .set_album_starred(&album_id, old_starred);
            }

            state.write().unwrap().error = Some(if starred {
                AppStateError::StarAlbumFailed { album_id, error }
            } else {
                AppStateError::UnstarAlbumFailed { album_id, error }
            });

            // The optimistic update was just rolled back; notify clients so they
            // show the reverted state.
            let _ = track_updated_tx.send(());
        });
    }

    pub fn request_lyrics(&self, track_id: &TrackId) {
        // Skip if we already have an in-flight request for this track.
        {
            let mut last = self.last_requested_lyrics_track.lock().unwrap();
            if last.as_ref() == Some(track_id) {
                return;
            }
            *last = Some(track_id.clone());
        }

        let client = self.client.clone();
        let track_id = track_id.clone();
        let lyrics_loaded_tx = self.lyrics_loaded_tx.clone();

        self.tokio_thread.spawn(async move {
            match client.get_lyrics_by_song_id(track_id.0.as_str()).await {
                Ok(mut lyrics_list) => {
                    // Get the first synced lyrics if available, otherwise first lyrics
                    let lyrics = {
                        let synced_idx =
                            lyrics_list.structured_lyrics.iter().position(|l| l.synced);

                        if let Some(idx) = synced_idx {
                            Some(lyrics_list.structured_lyrics.swap_remove(idx))
                        } else {
                            lyrics_list.structured_lyrics.into_iter().next()
                        }
                    };

                    lyrics_loaded_tx
                        .send(LyricsData {
                            track_id: track_id.clone(),
                            lyrics,
                        })
                        .unwrap();
                }
                Err(e) => {
                    tracing::debug!("Failed to fetch lyrics for track {}: {}", track_id, e);
                    // Send None to indicate no lyrics available
                    lyrics_loaded_tx
                        .send(LyricsData {
                            track_id: track_id.clone(),
                            lyrics: None,
                        })
                        .unwrap();
                }
            }
        });
    }

    /// Fetch similar songs for the given track, delivering the result on
    /// `similar_songs_loaded_tx`.
    ///
    /// The endpoint is chosen from the server's advertised capabilities:
    /// `getSonicSimilarTracks` when it advertises the `sonicSimilarity`
    /// extension, falling back to `getSimilarSongs2` otherwise.
    ///
    /// On failure an empty list is delivered (so the UI clears any stale
    /// results) and `AppStateError::SimilarSongsFetchFailed` is set.
    ///
    /// `last_requested_similar_track` stays set after completion (mirroring
    /// `last_requested_lyrics_track`), so a second request for the same track
    /// is skipped until a different track is requested.
    pub fn request_similar_songs(&self, track_id: &TrackId, count: usize) {
        // A hand-edited config must not bypass the settings UI's 1..=100 clamp.
        let count = count.clamp(1, 100);
        // Skip if we already have an in-flight request for this track.
        {
            let mut last = self.last_requested_similar_track.lock().unwrap();
            if last.as_ref() == Some(track_id) {
                return;
            }
            *last = Some(track_id.clone());
        }

        let client = self.client.clone();
        let state = self.state.clone();
        let track_id = track_id.clone();
        let similar_songs_loaded_tx = self.similar_songs_loaded_tx.clone();

        self.tokio_thread.spawn(async move {
            let endpoint = {
                let loaded = state.read().unwrap().open_subsonic_extensions.clone();
                similar_endpoint_for(&loaded)
            };
            let result = match endpoint {
                SimilarEndpoint::SonicSimilarTracks => {
                    client
                        .get_sonic_similar_tracks(track_id.0.as_str(), Some(count))
                        .await
                }
                SimilarEndpoint::SimilarSongs2 => {
                    client
                        .get_similar_songs2(track_id.0.as_str(), Some(count))
                        .await
                }
            };

            match result {
                Ok(similar) => {
                    similar_songs_loaded_tx
                        .send(SimilarSongsData {
                            track_id: track_id.clone(),
                            similar,
                        })
                        .unwrap();
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to fetch similar songs for track {}: {}",
                        track_id,
                        e
                    );
                    // Deliver an empty list so the UI clears stale results.
                    similar_songs_loaded_tx
                        .send(SimilarSongsData {
                            track_id: track_id.clone(),
                            similar: vec![],
                        })
                        .unwrap();
                    state.write().unwrap().error = Some(AppStateError::SimilarSongsFetchFailed {
                        track_id: track_id.clone(),
                        error: e.to_string(),
                    });
                }
            }
        });
    }
}

/// Which server endpoint similar songs are fetched from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimilarEndpoint {
    /// The OpenSubsonic `getSonicSimilarTracks` extension endpoint, preferred
    /// when the server advertises `sonicSimilarity`.
    SonicSimilarTracks,
    /// The classic `getSimilarSongs2` endpoint.
    SimilarSongs2,
}

/// Selects the similar-songs endpoint based on the server's advertised
/// OpenSubsonic extensions: `getSonicSimilarTracks` when `sonicSimilarity` is
/// advertised, `getSimilarSongs2` otherwise.
pub fn similar_endpoint_for(extensions: &[bs::OpenSubsonicExtension]) -> SimilarEndpoint {
    if extensions.iter().any(|e| e.name == "sonicSimilarity") {
        SimilarEndpoint::SonicSimilarTracks
    } else {
        SimilarEndpoint::SimilarSongs2
    }
}

/// Fetches the server's OpenSubsonic extensions and stores them in
/// `AppState.open_subsonic_extensions`.
///
/// Non-fatal: an error (or empty list) leaves the previous set (or empty) in
/// place and surfaces `AppStateError::OpenSubsonicExtensionsFetchFailed`
/// without propagating. This deliberately does not use `?` so a server that
/// errors on `getOpenSubsonicExtensions` cannot fail a surrounding load.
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

    pub fn is_track_loaded(&self) -> bool {
        self.read_state().current_track_and_position.is_some()
    }
    pub fn should_show_loading_indicator(&self) -> bool {
        self.read_state()
            .started_loading_track
            .is_some_and(|t| t.elapsed() > Duration::from_millis(100))
    }
    pub fn has_loaded_all_tracks(&self) -> bool {
        self.read_state().library.has_loaded_all_tracks
    }

    pub fn get_track_display_details(&self) -> Option<TrackDisplayDetails> {
        let track_and_position = self.read_state().current_track_and_position.clone()?;
        TrackDisplayDetails::from_track_and_position(
            &track_and_position,
            &self.state.read().unwrap(),
        )
    }

    pub fn get_error(&self) -> Option<AppStateError> {
        self.read_state().error.clone()
    }
    pub fn clear_error(&self) {
        self.write_state().error = None;
    }

    /// Clears a pending similar-songs or OpenSubsonic-extensions error, leaving
    /// unrelated errors (e.g. `InitialFetchFailed`) intact. Called on a new
    /// track start and on a successful similar-songs delivery so a stale fetch
    /// failure doesn't linger in the single error slot.
    pub fn clear_similar_errors(&self) {
        let mut state = self.write_state();
        if state.error.as_ref().is_some_and(|e| e.is_similar_related()) {
            state.error = None;
        }
    }

    pub fn get_state(&self) -> Arc<RwLock<AppState>> {
        self.state.clone()
    }

    pub fn set_playback_mode(&self, mode: PlaybackMode) {
        tracing::debug!("Playback mode set to {mode:?}");
        let current_track_id = {
            let mut st = self.write_state();
            let mode_changed = st.playback_mode != mode;
            st.playback_mode = mode;

            // Reset gapless playback state since the next track may be different in the new mode
            st.queue.next_track_appended = None;

            // Entering a shuffle mode rotates the corresponding seed, so each
            // shuffle session starts from a fresh permutation rather than the
            // one left behind by the previous visit.
            if mode_changed {
                st.queue.bump_shuffle_seed_for_mode(mode);
            }

            st.current_track_and_position
                .as_ref()
                .map(|t| t.track_id.clone())
        };

        // Tell the playback thread to skip any gapless-queued tracks when the
        // current track finishes, so the new mode's next track is used instead.
        self.send_to_playback(LogicToPlaybackMessage::ClearQueuedNextTracks);

        self.recompute_queue(current_track_id.as_ref());

        if current_track_id.is_some() {
            self.ensure_cache_window();
        }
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
        self.read_state().volume
    }

    pub fn set_volume(&self, volume: f32) {
        self.write_state().volume = volume;
        self.send_to_playback(LogicToPlaybackMessage::SetVolume(volume));
    }

    /// Returns whether ReplayGain is currently being applied.
    pub fn get_apply_replaygain(&self) -> bool {
        self.read_state().apply_replaygain
    }

    /// Enables or disables ReplayGain application. Takes effect immediately
    /// for every queued source, including the one playing right now. No-op
    /// if the value is unchanged.
    pub fn set_apply_replaygain(&self, enabled: bool) {
        let changed = {
            let mut st = self.write_state();
            let changed = st.apply_replaygain != enabled;
            st.apply_replaygain = enabled;
            changed
        };
        if changed {
            self.send_to_playback(LogicToPlaybackMessage::SetApplyReplayGain(enabled));
        }
    }

    /// Returns the current ReplayGain preamp, in dB.
    pub fn get_replaygain_preamp_db(&self) -> f32 {
        self.read_state().replaygain_preamp_db
    }

    /// Sets the ReplayGain preamp in dB. Takes effect immediately for every
    /// queued source. No-op if the value is unchanged.
    pub fn set_replaygain_preamp_db(&self, preamp_db: f32) {
        let changed = {
            let mut st = self.write_state();
            let changed = st.replaygain_preamp_db != preamp_db;
            st.replaygain_preamp_db = preamp_db;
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
        let next_track_id = self.compute_next_track_id()?;
        let next_group_idx = st.library.group_index_of(&next_track_id)?;
        st.library.groups[next_group_idx].cover_art_id.clone()
    }

    /// Get cover art IDs for the albums within
    /// [`NEXT_TRACK_SURROUNDING_GROUPS`] either side of the next track's
    /// album, excluding that album itself (which
    /// [`get_next_track_cover_art_id`](Self::get_next_track_cover_art_id)
    /// covers). Returns an empty vector if there is no next track or if the
    /// library is not populated.
    pub fn get_next_track_surrounding_cover_art_ids(&self) -> Vec<CoverArtId> {
        let st = self.read_state();

        let Some(next_track_id) = self.compute_next_track_id() else {
            return vec![];
        };
        let Some(next_group_idx) = st.library.group_index_of(&next_track_id) else {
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

    pub fn set_scroll_target(&self, track_id: &TrackId) {
        self.write_state().last_requested_track_for_ui_scroll = Some(track_id.clone());
    }

    pub fn should_shutdown(&self) -> bool {
        self.tokio_thread.should_shutdown()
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
    /// Play `track_id`, optionally re-anchoring the queue on it.
    ///
    /// `pick` selects how the request relates to the current queue:
    ///
    /// - [`PlayPick::Anchor`] — a fresh pick from outside the queue (library,
    ///   search, similar songs). The queue is recomputed around this track and,
    ///   for shuffle modes, the seed is rotated so the surrounding order is
    ///   reshuffled rather than continuing the previous permutation.
    ///
    /// - [`PlayPick::Navigate`] — navigation within the existing queue (queue
    ///   sidebar component / full queue panel). Preserves `ordered_tracks` and
    ///   only moves `current_index` to the track's current position, so
    ///   next/previous still reach the tracks around it. Picking another track
    ///   in shuffle mode this way does not strand the previously-playing track.
    ///   Falls back to [`PlayPick::Anchor`] if the track is not in the current
    ///   ordering (e.g. the queue changed between press and release).
    pub fn request_play_track(&self, track_id: &TrackId, pick: PlayPick) {
        if pick == PlayPick::Navigate {
            let pos = self
                .read_state()
                .queue
                .ordered_tracks
                .iter()
                .position(|t| t == track_id);
            if let Some(pos) = pos {
                self.write_state().queue.current_index = pos;
                self.schedule_play_track(track_id);
                return;
            }
            // Not in the current ordering; fall through to a fresh anchor.
        }

        // Anchor: keep current playing until the new track is ready, then
        // re-anchor the queue on it.
        self.schedule_play_track(track_id);

        // A purposeful fresh pick rotates the shuffle seed for the current
        // mode, so the rest of the queue around the new anchor is reshuffled
        // rather than continuing the previous permutation.
        let mode = self.read_state().playback_mode;
        self.write_state().queue.bump_shuffle_seed_for_mode(mode);

        self.recompute_queue(Some(track_id));
    }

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
                let client = self.client.clone();
                let state = self.state.clone();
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
                            let updated_track: Track = child.into();
                            if let Ok(mut state) = state.write() {
                                state.library.update_track(updated_track);
                                tracing::debug!(
                                    "Updated track {} from API after scrobble",
                                    track_id
                                );
                            }
                            let _ = track_updated_tx.send(());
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
    /// Reloads the library with new server credentials. Stops playback,
    /// replaces the client, clears the library and queue, and re-fetches.
    pub fn reload_library(
        &mut self,
        base_url: String,
        username: String,
        password: String,
        transcode: bool,
    ) {
        // Shut down the playback thread (closes the audio device).
        self.playback_thread = None;

        // Stop any run of the initial fetch for the old server from touching
        // the state from here on.
        self.library_generation.fetch_add(1, Ordering::SeqCst);
        // A playback thread for the old server may have been deposited but not
        // yet picked up.
        self.playback_thread_slot.lock().unwrap().take();

        let library_cache = self
            .library_cache_dir
            .as_deref()
            .map(|dir| LibraryCache::new(dir, &base_url, &username));

        // Create a new client with the new credentials.
        self.client = Arc::new(bs::Client::new(
            base_url,
            username,
            password,
            "blackbird".to_string(),
        ));
        self.transcode = transcode;

        // Clear the library, queue, and any previous connection error.
        {
            let mut st = self.write_state();
            st.library = Default::default();
            st.queue = Default::default();
            st.current_track_and_position = None;
            st.started_loading_track = None;
            st.scrobble_state = Default::default();
            st.error = None;
            st.server_unreachable = None;
        }

        // Re-fetch the library without restoring a track.
        self.initial_fetch(library_cache, None);
    }

    fn initial_fetch(
        &self,
        cache: Option<LibraryCache>,
        restore_track: Option<(TrackId, Duration)>,
    ) {
        let run = InitialFetch {
            client: self.client.clone(),
            state: self.state.clone(),
            cache,
            generation: Generation::current(&self.library_generation),
            transcode: self.transcode,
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
    use super::*;

    /// Builds a `Logic` whose initial fetch is stale from the start, so that
    /// it never touches the state, against a server that accepts connections
    /// but never responds (so that requests stay in flight). The listener
    /// must be kept alive for the duration of the test.
    fn quiet_logic() -> (Logic, std::net::TcpListener) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (cover_art_loaded_tx, _) = std::sync::mpsc::channel::<CoverArt>();
        let (lyrics_loaded_tx, _) = std::sync::mpsc::channel::<LyricsData>();
        let (similar_songs_loaded_tx, _) = std::sync::mpsc::channel::<SimilarSongsData>();
        let (library_populated_tx, _) = std::sync::mpsc::channel::<()>();
        let (track_updated_tx, _) = std::sync::mpsc::channel::<()>();
        let logic = Logic::new(LogicArgs {
            base_url: format!("http://{}", listener.local_addr().unwrap()),
            username: String::new(),
            password: String::new(),
            transcode: false,
            volume: 0.0,
            apply_replaygain: false,
            replaygain_preamp_db: 0.0,
            sort_order: SortOrder::default(),
            playback_mode: PlaybackMode::default(),
            last_playback: None,
            library_cache_dir: None,
            cover_art_loaded_tx,
            lyrics_loaded_tx,
            similar_songs_loaded_tx,
            library_populated_tx,
            track_updated_tx,
        });
        logic.library_generation.fetch_add(1, Ordering::SeqCst);
        // Anything the initial fetch did before it went stale is undone; it
        // can't write again once the generation has moved on.
        *logic.write_state() = AppState::default();
        (logic, listener)
    }

    #[test]
    fn play_requested_before_the_playback_thread_is_loaded_once_it_arrives() {
        let (mut logic, _listener) = quiet_logic();
        let track_id = TrackId("t".into());
        {
            let mut st = logic.write_state();
            st.started_loading_track = Some(std::time::Instant::now());
            st.queue.current_target = Some(track_id.clone());
            st.queue.current_target_request_id = Some(5);
        }
        let (playback_event_tx, _) = tokio::sync::broadcast::channel(16);
        *logic.playback_thread_slot.lock().unwrap() =
            Some(PlaybackThread::for_test(0.0, false, 0.0, playback_event_tx));

        logic.update();

        assert!(logic.playback_thread.is_some());
        assert_eq!(
            logic
                .read_state()
                .queue
                .pending_audio_requests
                .get(&track_id),
            Some(&5)
        );
    }

    #[test]
    fn play_is_refused_while_the_server_is_unreachable() {
        let (logic, _listener) = quiet_logic();
        logic.write_state().server_unreachable = Some("connection refused".into());

        logic.schedule_play_track(&TrackId("t".into()));

        let st = logic.read_state();
        assert!(matches!(
            st.error,
            Some(AppStateError::PlaybackUnavailable { .. })
        ));
        assert!(st.started_loading_track.is_none());
        assert!(st.queue.current_target.is_none());
    }

    #[test]
    fn toggle_after_stop_reschedules_the_current_target() {
        let (mut logic, _listener) = quiet_logic();
        let track_id = TrackId("t".into());
        {
            let mut st = logic.write_state();
            st.server_unreachable = None;
            st.playback_state = PlaybackState::Stopped;
            st.current_track_and_position = Some(TrackAndPosition {
                track_id: track_id.clone(),
                position: Duration::ZERO,
            });
            st.queue.current_target = Some(track_id.clone());
            st.queue.request_counter = 5;
            st.queue.current_target_request_id = Some(5);
        }
        let (playback_event_tx, _) = tokio::sync::broadcast::channel(16);
        *logic.playback_thread_slot.lock().unwrap() =
            Some(PlaybackThread::for_test(0.0, false, 0.0, playback_event_tx));
        logic.update();

        logic.toggle_current();

        let st = logic.read_state();
        // A fresh load of the stopped track was scheduled rather than
        // toggling the (empty) playback pipeline.
        assert_eq!(st.queue.current_target.as_ref(), Some(&track_id));
        assert_eq!(st.queue.current_target_request_id, Some(6));
        assert!(st.started_loading_track.is_some());
        assert_eq!(st.queue.pending_audio_requests.get(&track_id), Some(&6));
    }

    #[test]
    fn play_after_stop_reschedules_the_current_target() {
        let (mut logic, _listener) = quiet_logic();
        let track_id = TrackId("t".into());
        {
            let mut st = logic.write_state();
            st.server_unreachable = None;
            st.playback_state = PlaybackState::Stopped;
            st.current_track_and_position = Some(TrackAndPosition {
                track_id: track_id.clone(),
                position: Duration::ZERO,
            });
            st.queue.current_target = Some(track_id.clone());
            st.queue.request_counter = 3;
            st.queue.current_target_request_id = Some(3);
        }
        let (playback_event_tx, _) = tokio::sync::broadcast::channel(16);
        *logic.playback_thread_slot.lock().unwrap() =
            Some(PlaybackThread::for_test(0.0, false, 0.0, playback_event_tx));
        logic.update();

        logic.play_current();

        let st = logic.read_state();
        assert_eq!(st.queue.current_target_request_id, Some(4));
        assert_eq!(st.queue.pending_audio_requests.get(&track_id), Some(&4));
    }

    #[test]
    fn toggle_while_paused_does_not_reschedule() {
        let (mut logic, _listener) = quiet_logic();
        let track_id = TrackId("t".into());
        {
            let mut st = logic.write_state();
            st.server_unreachable = None;
            st.playback_state = PlaybackState::Paused;
            st.current_track_and_position = Some(TrackAndPosition {
                track_id: track_id.clone(),
                position: Duration::from_secs(12),
            });
            st.queue.current_target = Some(track_id.clone());
            st.queue.current_target_request_id = Some(7);
        }
        let (playback_event_tx, _) = tokio::sync::broadcast::channel(16);
        *logic.playback_thread_slot.lock().unwrap() =
            Some(PlaybackThread::for_test(0.0, false, 0.0, playback_event_tx));
        logic.update();

        logic.toggle_current();

        // Paused keeps the loaded track, so toggle still goes to the
        // playback thread and nothing new is scheduled.
        let st = logic.read_state();
        assert_eq!(st.queue.current_target_request_id, Some(7));
        assert!(st.started_loading_track.is_none());
        assert!(st.queue.pending_audio_requests.is_empty());
    }

    #[test]
    fn library_replacement_drops_the_gapless_next_track() {
        let (mut logic, _listener) = quiet_logic();
        logic.write_state().queue.next_track_appended = Some(TrackId("next".into()));
        logic.library_replaced.store(true, Ordering::SeqCst);

        logic.update();

        assert!(logic.read_state().queue.next_track_appended.is_none());
        assert!(!logic.library_replaced.load(Ordering::SeqCst));
    }

    fn extension(name: &str) -> bs::OpenSubsonicExtension {
        bs::OpenSubsonicExtension {
            name: name.to_string(),
            versions: vec![1],
        }
    }

    #[test]
    fn test_similar_endpoint_selection_by_capability() {
        // No extensions → fall back to getSimilarSongs2.
        assert_eq!(similar_endpoint_for(&[]), SimilarEndpoint::SimilarSongs2);

        // Unrelated extensions → still getSimilarSongs2.
        let unrelated = [extension("lyrics"), extension("artwork")];
        assert_eq!(
            similar_endpoint_for(&unrelated),
            SimilarEndpoint::SimilarSongs2
        );

        // Advertising sonicSimilarity → getSonicSimilarTracks.
        let sonic = [extension("lyrics"), extension("sonicSimilarity")];
        assert_eq!(
            similar_endpoint_for(&sonic),
            SimilarEndpoint::SonicSimilarTracks
        );
    }

    #[test]
    fn test_similar_error_variant_clearing() {
        use blackbird_state::TrackId;

        // The two similar-related variants are recognized...
        let similar = AppStateError::SimilarSongsFetchFailed {
            track_id: TrackId("1".into()),
            error: "boom".into(),
        };
        let extensions = AppStateError::OpenSubsonicExtensionsFetchFailed {
            error: "boom".into(),
        };
        assert!(similar.is_similar_related());
        assert!(extensions.is_similar_related());

        // ...while an unrelated pending error (e.g. the initial fetch) is not,
        // so variant-scoped clearing never clobbers it.
        let initial = AppStateError::InitialFetchFailed {
            error: "offline".into(),
        };
        assert!(!initial.is_similar_related());

        // Clearing on success must leave the unrelated error intact: the
        // `is_similar_related` predicate never matches a non-similar variant.
        let state = AppState {
            error: Some(initial.clone()),
            ..AppState::default()
        };
        assert!(!state.error.as_ref().unwrap().is_similar_related());
    }

    // ── Similar-songs dispatch through Logic ──────────────────────────────
    //
    // Belt-and-braces: the endpoint *selection* is already pinned by
    // `test_similar_endpoint_selection_by_capability` and the client *parse*
    // paths by the opensubsonic integration tests. This test additionally
    // drives the full `Logic::request_similar_songs` dispatch against a local
    // HTTP server and asserts the endpoint that actually gets hit matches the
    // extension advertised in state.
    //
    // The Logic's `initial_fetch` also hits the server (ping, extensions,
    // fetch-all); the server returns error bodies for those so they fail
    // non-fatally, and we wait on the delivered similar-songs channel for the
    // request to complete.

    /// Minimal canned-HTTP server recording the endpoints hit, mirroring the
    /// subsonic crate's mock server. Serves a canned body for the given
    /// endpoint and a Subsonic error for everything else.
    struct TestServer {
        hits: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        base_url: String,
    }

    impl TestServer {
        fn spawn(similar_endpoint: &str) -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let base_url = format!("http://{}", listener.local_addr().unwrap());
            let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let hits_thread = hits.clone();
            // The inner list key differs per endpoint: getSonicSimilarTracks
            // uses `track`, getSimilarSongs2 uses `song`. Only the dispatched
            // endpoint matters here; the parse shapes are pinned elsewhere.
            let (inner_key, expected_endpoint) = if similar_endpoint == "sonicSimilarTracks" {
                ("track", "getSonicSimilarTracks")
            } else {
                ("song", "getSimilarSongs2")
            };
            let similar_body = format!(
                r#"{{"subsonic-response":{{"status":"ok","version":"1.16.1","{similar_endpoint}":{{"{inner_key}":[]}}}}}}"#
            );
            let expected_endpoint = expected_endpoint.to_string();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else {
                        break;
                    };
                    let hits = hits_thread.clone();
                    let similar_body = similar_body.clone();
                    let expected_endpoint = expected_endpoint.clone();
                    std::thread::spawn(move || {
                        use std::io::{BufRead, BufReader, Write};
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut request_line = String::new();
                        if reader.read_line(&mut request_line).is_err() {
                            return;
                        }
                        let Some(path) = request_line.split_whitespace().nth(1) else {
                            return;
                        };
                        let path = path.trim_start_matches('/');
                        let path = path.strip_prefix("rest/").unwrap_or(path);
                        let (endpoint, _query) = match path.split_once('?') {
                            Some((e, q)) => (e.to_string(), q.to_string()),
                            None => (path.to_string(), String::new()),
                        };
                        let mut line = String::new();
                        loop {
                            line.clear();
                            if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                                break;
                            }
                        }
                        hits.lock().unwrap().push(endpoint.clone());
                        let body = if endpoint == expected_endpoint {
                            similar_body.clone()
                        } else {
                            r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":0,"message":"not stubbed"}}}"#.to_string()
                        };
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(response.as_bytes());
                    });
                }
            });
            Self { hits, base_url }
        }
    }

    /// Builds a Logic with a test server, injects the given extensions into
    /// state, and returns (logic, similar-songs receiver, server).
    fn logic_with_extensions(
        extensions: Vec<bs::OpenSubsonicExtension>,
        similar_endpoint: &str,
    ) -> (
        Logic,
        std::sync::mpsc::Receiver<SimilarSongsData>,
        TestServer,
    ) {
        let server = TestServer::spawn(similar_endpoint);
        let (cover_art_loaded_tx, _) = std::sync::mpsc::channel::<CoverArt>();
        let (lyrics_loaded_tx, _) = std::sync::mpsc::channel::<LyricsData>();
        let (similar_songs_loaded_tx, similar_songs_loaded_rx) =
            std::sync::mpsc::channel::<SimilarSongsData>();
        let (library_populated_tx, _) = std::sync::mpsc::channel::<()>();
        let (track_updated_tx, _) = std::sync::mpsc::channel::<()>();
        let logic = Logic::new(LogicArgs {
            base_url: server.base_url.clone(),
            username: String::new(),
            password: String::new(),
            transcode: false,
            volume: 0.0,
            apply_replaygain: false,
            replaygain_preamp_db: 0.0,
            sort_order: SortOrder::default(),
            playback_mode: PlaybackMode::default(),
            last_playback: None,
            library_cache_dir: None,
            cover_art_loaded_tx,
            lyrics_loaded_tx,
            similar_songs_loaded_tx,
            library_populated_tx,
            track_updated_tx,
        });
        // Inject the advertised extensions directly into state.
        logic.get_state().write().unwrap().open_subsonic_extensions = extensions;
        (logic, similar_songs_loaded_rx, server)
    }

    #[test]
    fn test_request_similar_songs_dispatches_to_advertised_endpoint() {
        use blackbird_state::TrackId;

        // sonicSimilarity advertised → getSonicSimilarTracks (canned response
        // uses the sonic shape `song` for the empty list; the parse is pinned
        // elsewhere, this only checks the dispatched endpoint).
        let (logic, rx, server) =
            logic_with_extensions(vec![extension("sonicSimilarity")], "sonicSimilarTracks");
        logic.request_similar_songs(&TrackId("seed".into()), 5);
        let delivered = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("similar-songs delivery should arrive");
        assert_eq!(delivered.similar.len(), 0);
        assert!(
            server
                .hits
                .lock()
                .unwrap()
                .contains(&"getSonicSimilarTracks".to_string()),
            "expected getSonicSimilarTracks to be hit, got {:?}",
            server.hits.lock().unwrap()
        );
    }

    #[test]
    fn test_request_similar_songs_falls_back_without_extension() {
        use blackbird_state::TrackId;

        // No sonicSimilarity → getSimilarSongs2.
        let (logic, rx, server) = logic_with_extensions(vec![], "similarSongs2");
        logic.request_similar_songs(&TrackId("seed".into()), 5);
        let delivered = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("similar-songs delivery should arrive");
        assert_eq!(delivered.similar.len(), 0);
        assert!(
            server
                .hits
                .lock()
                .unwrap()
                .contains(&"getSimilarSongs2".to_string()),
            "expected getSimilarSongs2 to be hit, got {:?}",
            server.hits.lock().unwrap()
        );
    }
}

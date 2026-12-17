//! Connecting to the server and loading the library on startup (or after the
//! server settings change).
//!
//! The sequence is:
//!
//! 1. If a track is being restored, claim it as the queue target, so that the
//!    queue is built around it however the rest of the sequence interleaves.
//! 2. Load the library from the on-disk cache, if there is one, and show it.
//! 3. Ping the server, then start the playback thread and restore the track.
//! 4. Bring the library up to date with the server, fetching no more than may
//!    have changed (see [`blackbird_state::sync()`]). If it differs from the
//!    cache, replace the library with it and update the cache.
//!
//! Each run belongs to a [`Session`](crate::session::Session). If the server
//! settings change mid-run (see
//! [`Logic::reload_library`](crate::Logic::reload_library)), the session is
//! replaced, and the stale run stops touching the shared state.
use std::{sync::mpsc::Sender, time::Duration};

use blackbird_state::{BuiltLibrary, RawLibrary, TrackId};
use blackbird_subsonic as bs;
use smol_str::SmolStr;

use crate::{
    Library, LogicError, TrackAndPosition,
    audio::AudioSettings,
    deliver,
    library_cache::{self, CachedLibrary, LibraryCache},
    playback_thread::{PlaybackThread, PlaybackThreadSendHandle, PlaybackToLogicTx, TrackLoadMode},
    queue::{self, RequestId, TrackLoader},
    session::{Internal, TaskContext},
};

/// Creates a playback thread from the initial audio settings and the channel
/// for playback events.
pub(crate) type NewPlaybackThread = fn(AudioSettings, PlaybackToLogicTx) -> PlaybackThread;

/// Everything a run of the initial fetch needs.
pub(crate) struct InitialFetch {
    /// The session this run belongs to; the run stops touching the state
    /// once the session is retired.
    pub tasks: TaskContext,
    pub cache: Option<LibraryCache>,
    pub library_populated_tx: Sender<()>,
    pub new_playback_thread: NewPlaybackThread,
}

/// A track restore whose queue target has been claimed.
struct ClaimedRestore {
    track_id: TrackId,
    position: Duration,
    request_id: RequestId,
}

impl InitialFetch {
    pub async fn run(self, restore: Option<TrackAndPosition>) {
        let restore = restore.and_then(|restore| self.claim_restore(restore));

        let cached = self.load_cache().await;
        let has_library = cached.is_some();

        if let Err(error) = self.tasks.client.ping().await {
            if let Some(restore) = &restore {
                self.release_restore(restore);
            }
            self.report_unreachable(error, has_library);
            self.notify_finished();
            return;
        }
        // Not needed for correctness, as a retired session's tasks leave the
        // state alone, but it saves opening the audio device and walking the
        // library for nothing.
        if self.tasks.is_retired() {
            return;
        }

        let loader = TrackLoader {
            tasks: self.tasks.clone(),
            playback_tx: self.start_playback_thread(),
        };
        let restore = async {
            if let Some(restore) = restore {
                restore_last_track(loader, restore).await;
            }
        };

        let refresh = async {
            if let Err(error) = self.refresh_library(cached).await {
                self.report_failure(error, has_library);
            }
            self.notify_finished();
        };
        tokio::join!(restore, self.fetch_extensions(), refresh);
    }

    fn notify_finished(&self) {
        if !self.tasks.is_retired() {
            self.tasks.notify(Internal::InitialFetchFinished);
        }
    }

    fn claim_restore(&self, restore: TrackAndPosition) -> Option<ClaimedRestore> {
        let request_id = self
            .tasks
            .write_state()?
            .queue
            .claim_target(restore.track_id.clone());
        Some(ClaimedRestore {
            track_id: restore.track_id,
            position: restore.position,
            request_id,
        })
    }

    fn release_restore(&self, restore: &ClaimedRestore) {
        if let Some(mut st) = self.tasks.write_state() {
            queue::release_target(&mut st, &restore.track_id, restore.request_id);
        }
    }

    /// Loads the library from the cache and shows it. Returns what was loaded,
    /// if anything, to be brought up to date.
    async fn load_cache(&self) -> Option<CachedLibrary> {
        let cache = self.cache.clone()?;
        let (fetched, cached) = run_blocking(move || match cache.load() {
            Ok(Some(cached)) => Some((cached.library.clone().build(), cached)),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!("Ignoring the library cache: failed to {e}");
                None
            }
        })
        .await?;

        log_orphans(&fetched, "the library cache");
        let track_count = fetched.track_map.len();
        if !self.apply(fetched).await {
            return None;
        }
        tracing::info!("Loaded {track_count} tracks from the library cache");
        Some(cached)
    }

    /// Fetches the server's OpenSubsonic extensions. This deliberately does
    /// not return an error: a server that errors on `getOpenSubsonicExtensions`
    /// must not turn into a failed library fetch — the extensions are an
    /// enhancement, and the error is surfaced non-fatally instead.
    async fn fetch_extensions(&self) {
        let result = self.tasks.client.get_open_subsonic_extensions().await;
        if self.tasks.is_retired() {
            return;
        }
        // A server that can't list its extensions is taken to have none, so
        // extension endpoints aren't tried against it.
        self.tasks.extensions.set(result.unwrap_or_else(|e| {
            self.tasks
                .errors
                .report(LogicError::OpenSubsonicExtensionsFetchFailed {
                    error: e.to_string(),
                });
            Vec::new()
        }));
    }

    /// Brings the library up to date with the server and, if it differs from
    /// `cached`, replaces the library with it and updates the cache.
    async fn refresh_library(&self, cached: Option<CachedLibrary>) -> bs::ClientResult<()> {
        if let Some(mut st) = self.tasks.write_state() {
            st.library.begin_refresh();
        }

        let (previous, cached) = match cached {
            Some(CachedLibrary { library, encoded }) => {
                let last_scan = library.last_scan.clone();
                (Some(library), Some((encoded, last_scan)))
            }
            None => (None, None),
        };
        let raw =
            blackbird_state::sync(&self.tasks.client, previous, |batch_count, total_count| {
                tracing::info!("Fetched {batch_count} tracks, total {total_count} tracks");
            })
            .await?;

        let cache = self.cache.clone();
        let Some(fetched) = run_blocking(move || rebuild_if_changed(raw, cached, cache)).await
        else {
            tracing::info!("The library is unchanged since it was cached");
            return Ok(());
        };

        log_orphans(&fetched, "the server");
        let track_count = fetched.track_map.len();
        if self.apply(fetched).await {
            tracing::info!("Loaded {track_count} tracks from the server");
        }
        Ok(())
    }

    /// Replaces the library with `fetched`, rebuilding the queue around the
    /// current track. Returns `false` if this run is stale.
    async fn apply(&self, fetched: BuiltLibrary) -> bool {
        // Build the library without holding the lock, as it takes a while;
        // only carrying over the old library's state (including a sort order
        // changed meanwhile) has to happen under it.
        let sort_order = self.tasks.read_state().library.sort_order();
        let mut library = run_blocking(move || {
            let mut library = Library::new(sort_order);
            library.populate(fetched);
            library
        })
        .await;

        let previous = {
            let Some(mut st) = self.tasks.write_state() else {
                return false;
            };
            let playing = st
                .current_track_and_position
                .as_ref()
                .map(|t| t.track_id.clone());
            // A track that is being restored hasn't started playing yet, but
            // its details (fetched by the restore) should be kept too.
            let anchor = st.queue.current_target().cloned().or(playing);
            library.carry_over_from(&st.library, anchor.as_ref());
            let previous = std::mem::replace(&mut st.library, library);

            queue::recompute_queue_on_state(&mut st, anchor.as_ref());
            previous
        };
        // Dropping a large library takes a moment, so do it outside the lock.
        drop(previous);

        self.tasks.notify(Internal::LibraryReplaced);
        deliver(&self.library_populated_tx, (), "a library update");
        true
    }

    /// Starts the playback thread (opening the audio device) and hands it to
    /// the main thread, returning a handle to send it messages.
    fn start_playback_thread(&self) -> PlaybackThreadSendHandle {
        let audio = self.tasks.read_state().audio;
        let playback_thread = (self.new_playback_thread)(audio, self.tasks.playback_events.clone());
        let playback_tx = playback_thread.send_handle();
        // If the session has been retired, nothing receives the thread, which
        // then shuts down as it is dropped.
        self.tasks.notify(Internal::PlaybackReady(playback_thread));
        playback_tx
    }

    /// Reports that the server couldn't be reached at all. The main thread
    /// then refuses plays, and cancels any made before the connection failed.
    fn report_unreachable(&self, error: bs::ClientError, has_library: bool) {
        if self.tasks.is_retired() {
            return;
        }
        self.tasks.notify(Internal::Unreachable(error.to_string()));
        self.report_failure(error, has_library);
    }

    fn report_failure(&self, error: bs::ClientError, has_library: bool) {
        if self.tasks.is_retired() {
            return;
        }
        let error = error.to_string();
        if has_library {
            self.tasks
                .errors
                .report(LogicError::LibraryRefreshFailed { error });
        } else {
            self.tasks
                .notify(Internal::LibraryLoadFailed(error.clone()));
            self.tasks
                .errors
                .report(LogicError::InitialFetchFailed { error });
        }
    }
}

/// Builds `raw` into a library, unless it is the one in the cache, in which
/// case there is nothing to do and `None` is returned. `cached` is what the
/// cache holds, encoded, along with its `last_scan`. Anything new is written
/// to `cache`.
fn rebuild_if_changed(
    mut raw: RawLibrary,
    cached: Option<(Vec<u8>, Option<SmolStr>)>,
    cache: Option<LibraryCache>,
) -> Option<BuiltLibrary> {
    let is_cached =
        |encoded: &[u8]| matches!(&cached, Some((cached, _)) if cached.as_slice() == encoded);
    let encoded = library_cache::encode(&raw);
    if is_cached(&encoded) {
        return None;
    }
    if let Some(cache) = cache
        && let Err(e) = cache.store(&encoded)
    {
        tracing::warn!("Failed to {e}");
    }
    // A scan that found nothing new is remembered, so that the library isn't
    // fetched again on its account, but the library shown is still the same.
    if let Some((_, last_scan)) = &cached
        && raw.last_scan != *last_scan
    {
        raw.last_scan = last_scan.clone();
        if is_cached(&library_cache::encode(&raw)) {
            return None;
        }
    }
    Some(raw.build())
}

/// Logs the tracks that `build` dropped for lacking a known album.
fn log_orphans(fetched: &BuiltLibrary, source: &str) {
    const SHOWN: usize = 10;
    let orphans = &fetched.orphaned_track_ids;
    if !orphans.is_empty() {
        tracing::warn!(
            "Ignoring {} tracks from {source} without a known album, including {:?}",
            orphans.len(),
            &orphans[..orphans.len().min(SHOWN)]
        );
    }
}

/// Restores the last played track, loading it paused at its last position.
///
/// This runs independently of the library fetch. The track's metadata is
/// fetched directly so that the now-playing display and ReplayGain work before
/// the library has loaded; this also confirms that the track still exists on
/// the server.
async fn restore_last_track(loader: TrackLoader, restore: ClaimedRestore) {
    let ClaimedRestore {
        track_id,
        position,
        request_id,
    } = restore;

    let song = loader.tasks.client.get_song(track_id.0.as_str()).await;
    let start = {
        let Some(mut st) = loader.tasks.write_state() else {
            return;
        };
        // The user may have picked another track meanwhile.
        if !st.queue.holds(&track_id, request_id) {
            return;
        }
        match song {
            Ok(child) => {
                st.library.insert_track_details(child.into());
                st.queue.play_target(TrackLoadMode::Paused(position));
                queue::start_pending_play(&mut st, true)
            }
            Err(e) => {
                tracing::warn!("Not restoring last track {track_id}: {e}");
                queue::release_target(&mut st, &track_id, request_id);
                return;
            }
        }
    };

    tracing::info!(
        "Restoring last track {track_id} at {:.1}s",
        position.as_secs_f64()
    );
    loader.start(start).await;
}

/// Runs CPU- or disk-bound work off the async worker threads.
async fn run_blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(f).await {
        Ok(value) => value,
        // Propagate panics as if the work had run inline. The task can
        // otherwise only fail by being cancelled, which only happens when the
        // runtime shuts down, taking this task with it.
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, RwLock, mpsc};

    use blackbird_test_support::{MockServer, TestDir, block_on, envelope, unreachable_base_url};

    use super::*;
    use crate::{AppState, error::ErrorReporter, test_support::raw_library};

    /// Spawns a server holding a library of the given tracks, all on one
    /// album. Every other endpoint returns a Subsonic error.
    fn library_server(track_ids: &[&str]) -> MockServer {
        let songs: Vec<String> = track_ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                format!(
                    r#"{{"id":"{id}","isDir":false,"title":"Track {id}","track":{},"albumId":"a1","duration":180}}"#,
                    i + 1
                )
            })
            .collect();
        let server = MockServer::spawn();
        server.respond("ping", "");
        server.respond(
            "getOpenSubsonicExtensions",
            &envelope::open_subsonic_extensions(&[]),
        );
        server.respond(
            "getAlbumList2",
            r#""albumList2":{"album":[{"id":"a1","name":"Album","artist":"Artist","songCount":1,"duration":180,"created":"2024-01-01T00:00:00Z"}]}"#,
        );
        // The songs are walked a page at a time until a page comes back empty.
        server.respond("search3", r#""searchResult3":{}"#);
        server.respond_when(
            "search3",
            "songOffset=0",
            &format!(r#""searchResult3":{{"song":[{}]}}"#, songs.join(",")),
        );
        server
    }

    struct Harness {
        run: InitialFetch,
        state: Arc<RwLock<AppState>>,
        populated_rx: mpsc::Receiver<()>,
        errors_rx: mpsc::Receiver<LogicError>,
        events: mpsc::Receiver<Internal>,
    }

    /// Whether a run reported on `events` that it replaced the library.
    fn library_replaced(events: &mpsc::Receiver<Internal>) -> bool {
        events
            .try_iter()
            .any(|event| matches!(event, Internal::LibraryReplaced))
    }

    /// The errors reported on `errors_rx` since the last call.
    fn errors(errors_rx: &mpsc::Receiver<LogicError>) -> Vec<LogicError> {
        errors_rx.try_iter().collect()
    }

    fn harness(base_url: &str, cache_dir: &std::path::Path) -> Harness {
        let state = Arc::new(RwLock::new(AppState::default()));
        let (library_populated_tx, populated_rx) = mpsc::channel();
        let (error_tx, errors_rx) = mpsc::channel();
        let (tasks, events, _) = TaskContext::new(
            bs::Client::new(
                base_url.to_string(),
                "user".to_string(),
                "password".to_string(),
                "blackbird-test".to_string(),
            ),
            false,
            state.clone(),
            ErrorReporter::new(error_tx),
        );
        let run = InitialFetch {
            tasks,
            cache: Some(LibraryCache::new(cache_dir, base_url, "user")),
            library_populated_tx,
            new_playback_thread: PlaybackThread::for_test,
        };
        Harness {
            run,
            state,
            populated_rx,
            errors_rx,
            events,
        }
    }

    fn library_track_ids(state: &RwLock<AppState>) -> Vec<String> {
        let st = state.read().unwrap();
        let mut ids: Vec<String> = st
            .library
            .track_ids
            .iter()
            .map(|id| id.0.to_string())
            .collect();
        ids.sort();
        ids
    }

    /// Fetches the library from `server` into the cache in `cache_dir`.
    fn warm_cache(server: &MockServer, cache_dir: &std::path::Path) {
        let h = harness(server.base_url(), cache_dir);
        block_on(h.run.run(None));
        assert_eq!(library_track_ids(&h.state), ["t1", "t2"]);
    }

    #[test]
    fn first_run_fetches_the_library_and_caches_it() {
        let dir = TestDir::new();
        let server = library_server(&["t1", "t2"]);
        let h = harness(server.base_url(), &dir);
        let cache = h.run.cache.clone().unwrap();

        block_on(h.run.run(None));

        assert_eq!(library_track_ids(&h.state), ["t1", "t2"]);
        assert_eq!(errors(&h.errors_rx), []);
        assert_eq!(h.populated_rx.try_iter().count(), 1);
        assert!(library_replaced(&h.events));
        let cached = cache.load().unwrap().expect("the library was cached");
        assert_eq!(cached.library.tracks.len(), 2);
    }

    #[test]
    fn polling_is_ready_while_extension_fetch_is_stalled() {
        let dir = TestDir::new();
        let server = library_server(&["t1", "t2"]);
        server.respond_stalling("getOpenSubsonicExtensions", "application/json", b"{}", 1);
        let h = harness(server.base_url(), &dir);

        block_on(async {
            let wait_for_finished = async {
                while !h
                    .events
                    .try_iter()
                    .any(|event| matches!(event, Internal::InitialFetchFinished))
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::select! {
                biased;
                () = h.run.run(None) => panic!("startup completed despite the stalled request"),
                result = tokio::time::timeout(Duration::from_secs(5), wait_for_finished) => {
                    result.expect("the library refresh did not signal polling readiness");
                }
            }
        });

        assert_eq!(library_track_ids(&h.state), ["t1", "t2"]);
        assert_eq!(h.populated_rx.try_iter().count(), 1);
        assert!(
            server
                .hit_endpoints()
                .iter()
                .any(|e| e == "getOpenSubsonicExtensions")
        );
    }

    #[test]
    fn cached_library_is_shown_when_the_server_is_unreachable() {
        let dir = TestDir::new();
        let server = library_server(&["t1", "t2"]);
        warm_cache(&server, &dir);

        // The cache is keyed by server, so point the unreachable client at it.
        let mut h = harness(&unreachable_base_url(), &dir);
        h.run.cache = Some(LibraryCache::new(&dir, server.base_url(), "user"));
        block_on(h.run.run(None));

        assert_eq!(library_track_ids(&h.state), ["t1", "t2"]);
        assert!(matches!(
            errors(&h.errors_rx).as_slice(),
            [LogicError::LibraryRefreshFailed { .. }]
        ));
        let events: Vec<Internal> = h.events.try_iter().collect();
        assert!(matches!(
            events.last(),
            Some(Internal::InitialFetchFinished)
        ));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Internal::Unreachable(_)))
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Internal::LibraryLoadFailed(_)))
        );
        assert_eq!(h.populated_rx.try_iter().count(), 1);
    }

    #[test]
    fn unreachable_server_without_a_cache_fails_the_initial_fetch() {
        let dir = TestDir::new();
        let h = harness(&unreachable_base_url(), &dir);
        block_on(h.run.run(None));

        assert!(!h.state.read().unwrap().library.is_loaded());
        assert!(
            h.events
                .try_iter()
                .any(|event| matches!(event, Internal::LibraryLoadFailed(_)))
        );
        assert!(matches!(
            errors(&h.errors_rx).as_slice(),
            [LogicError::InitialFetchFailed { .. }]
        ));
        assert_eq!(h.populated_rx.try_iter().count(), 0);
    }

    #[test]
    fn changed_library_replaces_the_cached_one() {
        let dir = TestDir::new();
        let old_server = library_server(&["t1", "t2"]);
        warm_cache(&old_server, &dir);

        // The same cache, but the server now has a track added and one removed.
        let new_server = library_server(&["t1", "t3", "t4"]);
        let mut h = harness(new_server.base_url(), &dir);
        let cache = LibraryCache::new(&dir, old_server.base_url(), "user");
        h.run.cache = Some(cache.clone());
        block_on(h.run.run(None));

        assert_eq!(library_track_ids(&h.state), ["t1", "t3", "t4"]);
        // Once for the cache, once for the refresh.
        assert_eq!(h.populated_rx.try_iter().count(), 2);
        let cached = cache.load().unwrap().unwrap();
        let cached_ids: Vec<&str> = cached
            .library
            .tracks
            .keys()
            .map(|id| id.0.as_str())
            .collect();
        assert_eq!(cached_ids, ["t1", "t3", "t4"]);
    }

    #[test]
    fn unchanged_library_is_not_replaced() {
        let dir = TestDir::new();
        let server = library_server(&["t1", "t2"]);
        warm_cache(&server, &dir);

        let h = harness(server.base_url(), &dir);
        block_on(h.run.run(None));

        assert_eq!(library_track_ids(&h.state), ["t1", "t2"]);
        // Only the cache load populated the library.
        assert_eq!(h.populated_rx.try_iter().count(), 1);
        assert_eq!(errors(&h.errors_rx), []);
    }

    /// Makes `server` report when it last scanned.
    fn respond_with_last_scan(server: &MockServer, last_scan: &str) {
        server.respond(
            "getScanStatus",
            &format!(r#""scanStatus":{{"scanning":false,"count":2,"lastScan":"{last_scan}"}}"#),
        );
    }

    /// Without a scan since the library was cached, what the user did
    /// elsewhere is picked up without fetching the library again.
    #[test]
    fn stars_are_updated_without_fetching_the_library_again() {
        let dir = TestDir::new();
        let server = library_server(&["t1", "t2"]);
        respond_with_last_scan(&server, "scan 1");
        warm_cache(&server, &dir);
        let start = server.hit_endpoints().len();
        server.respond(
            "getStarred2",
            r#""starred2":{"song":[{"id":"t2","isDir":false,"title":"Track t2"}]}"#,
        );

        let h = harness(server.base_url(), &dir);
        let cache = h.run.cache.clone().unwrap();
        block_on(h.run.run(None));

        assert!(!server.hit_endpoints()[start..].contains(&"search3".to_string()));
        assert_eq!(library_track_ids(&h.state), ["t1", "t2"]);
        let is_starred =
            |tracks: &dyn Fn(&TrackId) -> bool| ["t1", "t2"].map(|id| tracks(&TrackId(id.into())));
        let st = h.state.read().unwrap();
        assert_eq!(
            is_starred(&|id| st.library.track(id).unwrap().starred),
            [false, true]
        );
        let cached = cache.load().unwrap().unwrap().library;
        assert_eq!(is_starred(&|id| cached.tracks[id].starred), [false, true]);
        assert_eq!(errors(&h.errors_rx), []);
    }

    /// The scan is remembered, so that the next launch doesn't fetch the
    /// library again on its account.
    #[test]
    fn a_scan_that_changed_nothing_is_remembered_without_replacing_the_library() {
        let dir = TestDir::new();
        let server = library_server(&["t1", "t2"]);
        respond_with_last_scan(&server, "scan 1");
        warm_cache(&server, &dir);
        respond_with_last_scan(&server, "scan 2");

        let h = harness(server.base_url(), &dir);
        let cache = h.run.cache.clone().unwrap();
        block_on(h.run.run(None));

        // Only the cache load populated the library.
        assert_eq!(h.populated_rx.try_iter().count(), 1);
        let cached = cache.load().unwrap().unwrap().library;
        assert_eq!(cached.last_scan.as_deref(), Some("scan 2"));
    }

    #[test]
    fn stale_run_leaves_the_state_alone() {
        let dir = TestDir::new();
        let server = library_server(&["t1", "t2"]);
        let h = harness(server.base_url(), &dir);
        // The server settings changed before the run got going.
        h.run.tasks.retire();
        block_on(h.run.run(None));

        assert!(!h.state.read().unwrap().library.is_loaded());
        assert_eq!(errors(&h.errors_rx), []);
        assert_eq!(h.populated_rx.try_iter().count(), 0);
        assert_eq!(h.events.try_iter().count(), 0);
    }

    #[test]
    fn restore_of_a_track_missing_from_the_cache_releases_the_queue() {
        let dir = TestDir::new();
        let server = library_server(&["t1", "t2"]);
        warm_cache(&server, &dir);

        let h = harness(server.base_url(), &dir);
        let state = h.state.clone();
        let run = h.run;
        // `getSong` isn't stubbed, so the restore finds the track missing.
        // The run finishes only once the restore has.
        block_on(run.run(Some(TrackAndPosition {
            track_id: TrackId("gone".into()),
            position: Duration::from_secs(5),
        })));

        let st = state.read().unwrap();
        assert_eq!(st.queue.current_target(), None);
        let queue: Vec<&str> = st
            .queue
            .ordered_tracks()
            .iter()
            .map(|id| id.0.as_str())
            .collect();
        assert!(
            !queue.contains(&"gone"),
            "queue still has the missing track: {queue:?}"
        );
    }

    /// Builds the output of a fetch of the given tracks, all on one album.
    fn fetched(track_ids: &[&str]) -> BuiltLibrary {
        raw_library(&[("a1", track_ids)]).build()
    }

    #[test]
    fn swap_keeps_the_playing_track_after_its_removal() {
        let dir = TestDir::new();
        let old_server = library_server(&["t1", "t2"]);
        warm_cache(&old_server, &dir);

        // The track playing from the cached library is gone from the server.
        let new_server = library_server(&["t1"]);
        let mut h = harness(new_server.base_url(), &dir);
        h.run.cache = Some(LibraryCache::new(&dir, old_server.base_url(), "user"));
        h.state.write().unwrap().current_track_and_position = Some(TrackAndPosition {
            track_id: TrackId("t2".into()),
            position: Duration::from_secs(10),
        });
        block_on(h.run.run(None));

        let st = h.state.read().unwrap();
        assert_eq!(st.library.track_ids, [TrackId("t1".into())]);
        // Its details are kept for the now-playing display...
        assert!(st.library.track_map.contains_key(&TrackId("t2".into())));
        // ...and the queue is still anchored on it.
        assert_eq!(
            st.queue.ordered_tracks().get(st.queue.current_index()),
            Some(&TrackId("t2".into()))
        );
    }

    #[test]
    fn stale_apply_leaves_the_library_alone() {
        let dir = TestDir::new();
        let h = harness(&unreachable_base_url(), &dir);
        h.run.tasks.retire();

        assert!(!block_on(h.run.apply(fetched(&["t1"]))));

        assert!(!h.state.read().unwrap().library.is_loaded());
        assert_eq!(h.populated_rx.try_iter().count(), 0);
        assert!(!library_replaced(&h.events));
    }

    #[test]
    fn apply_keeps_edits_made_during_the_refresh() {
        let dir = TestDir::new();
        let h = harness(&unreachable_base_url(), &dir);
        assert!(block_on(h.run.apply(fetched(&["t1", "t2"]))));

        {
            let mut st = h.state.write().unwrap();
            st.library.begin_refresh();
            st.library.set_track_starred(&TrackId("t1".into()), true);
        }
        // The refresh read the server before the star landed.
        assert!(block_on(h.run.apply(fetched(&["t1", "t2"]))));

        let st = h.state.read().unwrap();
        assert!(st.library.track_map[&TrackId("t1".into())].starred);
        assert!(!st.library.track_map[&TrackId("t2".into())].starred);
    }
}

//! The playback queue: the precomputed ordering for the current playback
//! mode, the position within it, the track being loaded, and the audio
//! cache around it.
//!
//! [`QueueState`] (in [`state`]) keeps the rules tying its parts together;
//! this module schedules plays and loads through it.
use std::sync::Arc;

use blackbird_state::TrackId;
use blackbird_subsonic::ClientResult;
use rand::{SeedableRng, rngs::StdRng, seq::SliceRandom};

mod state;
pub use state::QueueWindow;
pub(crate) use state::{QueueState, RequestId, ShuffleSeeds, TargetStart};

use crate::{
    AppState, Logic, PlayPick, PlaybackMode,
    audio::replaygain_for_track,
    error::{LogicError, Named},
    library::Library,
    playback_thread::{
        LogicToPlaybackMessage, PlaybackThreadSendHandle, TrackLoadMode, TrackPlayback,
    },
    session::{Connection, Internal, TaskContext},
};

/// How many tracks either side of the current one have their audio kept in
/// the cache.
const CACHE_RADIUS: usize = 2;

/// The format tracks are transcoded to when transcoding is enabled.
const TRANSCODE_FORMAT: &str = "mp3";

/// Which way to move between groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GroupDirection {
    Next,
    Previous,
}

/// Builds the playback payload for `track_id`, attaching its ReplayGain.
fn playback_for(library: &Library, track_id: TrackId, data: Arc<[u8]>) -> TrackPlayback {
    let replaygain = replaygain_for_track(library, &track_id);
    TrackPlayback {
        track_id,
        data,
        replaygain,
    }
}

/// Works out how to get the target's pending play going; see
/// [`QueueState::start_pending_play`].
pub(crate) fn start_pending_play(st: &mut AppState, can_load: bool) -> TargetStart {
    st.queue.start_pending_play(&st.library, can_load)
}

/// A track that failed to load while it was the queue target, which the
/// queue should skip past if it still is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoadFailure {
    pub track_id: TrackId,
    pub request_id: RequestId,
}

/// Downloads tracks and hands the responses to the queue. Shared by the
/// queue's own loads and the restore of the last session's track.
#[derive(Clone)]
pub(crate) struct TrackLoader {
    pub tasks: TaskContext,
    pub playback_tx: PlaybackThreadSendHandle,
}

impl TrackLoader {
    /// Carries out `start` from a task.
    pub async fn start(self, start: TargetStart) {
        match start {
            TargetStart::Send(message) => self.playback_tx.send(message),
            TargetStart::Load(track_id) => self.load(track_id).await,
            TargetStart::Wait => {}
        }
    }

    /// Downloads `track_id`, which must already be registered as loading,
    /// and applies the response.
    pub async fn load(self, track_id: TrackId) {
        tracing::debug!("Loading {track_id}");
        let format = self.tasks.transcode.then(|| TRANSCODE_FORMAT.to_string());
        let response = self
            .tasks
            .client
            .stream(track_id.0.as_str(), format, None)
            .await
            .map(Arc::from);
        let outcome = {
            let Some(mut st) = self.tasks.write_state() else {
                return;
            };
            apply_load_response(&mut st, response, &track_id)
        };
        match outcome {
            LoadOutcome::Cached(message) => {
                if let Some(message) = message {
                    self.playback_tx.send(message);
                }
                self.tasks.notify(Internal::TrackCached);
            }
            LoadOutcome::Ignored => {}
            LoadOutcome::Failed { error, skip } => {
                self.tasks.errors.report(error);
                if let Some(failure) = skip {
                    self.tasks.notify(Internal::LoadFailed(failure));
                }
            }
        }
    }
}

/// What remains to be done after a load response has been applied.
#[derive(Debug)]
enum LoadOutcome {
    /// The track was cached; if it is the target, send the message to the
    /// playback thread.
    Cached(Option<LogicToPlaybackMessage>),
    /// The load failed, but nothing was waiting for it.
    Ignored,
    /// The target failed to load. Report the error and, if a failure is
    /// given, skip past it.
    Failed {
        error: LogicError,
        skip: Option<LoadFailure>,
    },
}

/// Applies the response to a load of `track_id`.
fn apply_load_response(
    st: &mut AppState,
    response: ClientResult<Arc<[u8]>>,
    track_id: &TrackId,
) -> LoadOutcome {
    let is_target = st.queue.current_target() == Some(track_id);
    match response {
        Ok(data) => {
            st.queue.finish_load(track_id, Some(data));
            let start = is_target.then(|| start_pending_play(st, false));
            LoadOutcome::Cached(match start {
                Some(TargetStart::Send(message)) => Some(message),
                _ => None,
            })
        }
        Err(e) => {
            st.queue.finish_load(track_id, None);
            let Some((mode, request_id)) = st.queue.waiting_play(track_id) else {
                tracing::debug!("Load of {track_id}, which nothing is waiting for, failed: {e}");
                return LoadOutcome::Ignored;
            };
            tracing::debug!("Load of the target {track_id} failed: {e}");
            let skip = match mode {
                // A paused load is a restore of the last session's track.
                // Skipping ahead would start playing a track the user never
                // picked, so leave nothing loaded instead.
                TrackLoadMode::Paused(_) => {
                    release(st);
                    None
                }
                TrackLoadMode::Play => Some(LoadFailure {
                    track_id: track_id.clone(),
                    request_id,
                }),
            };
            LoadOutcome::Failed {
                error: LogicError::LoadTrackFailed {
                    track: Named::track(track_id, &st.library),
                    error: e.to_string(),
                },
                skip,
            }
        }
    }
}

/// Releases the queue target `track_id`, claimed by `request_id`, unless
/// something else has claimed the target since.
pub(crate) fn release_target(st: &mut AppState, track_id: &TrackId, request_id: RequestId) {
    if st.queue.holds(track_id, request_id) {
        release(st);
    }
}

/// Releases the queue target, whoever claimed it.
pub(crate) fn release(st: &mut AppState) {
    let Some(track_id) = st.queue.current_target().cloned() else {
        return;
    };
    st.queue.release();

    // If the queue was built around the track while it wasn't in the library
    // (e.g. a stale cache), the track was prepended to the queue; rebuild the
    // queue without it.
    if st.library.is_loaded() && st.library.group_index_of(&track_id).is_none() {
        recompute_queue_on_state(st, None);
    }
}

/// Recomputes the queue ordering on a mutable `AppState` reference.
/// Useful when the state write lock is already held (e.g. during `initial_fetch`).
///
/// The gapless next track may no longer follow the current one afterwards;
/// callers that have a playback thread must invalidate it.
pub(crate) fn recompute_queue_on_state(st: &mut AppState, current_track: Option<&TrackId>) {
    let tracks = compute_full_ordering(
        &st.library,
        st.playback_mode,
        st.queue.seeds(),
        current_track,
    );
    let current = current_track.or(st.current_track_and_position.as_ref().map(|t| &t.track_id));
    st.queue.set_order_around(tracks, current);

    tracing::debug!(
        "Queue recomputed: {} tracks, current_index={}",
        st.queue.len(),
        st.queue.current_index(),
    );
}

/// Rotates the shuffle seed for the current mode and recomputes the queue
/// around `anchor`, so that a shuffle mode plays a fresh permutation.
fn reshuffle_on_state(st: &mut AppState, anchor: Option<&TrackId>) {
    let mode = st.playback_mode;
    st.queue.bump_shuffle_seed_for_mode(mode);
    recompute_queue_on_state(st, anchor);
}

impl Logic {
    /// Whether a track can be played, i.e. the server hasn't been found
    /// unreachable. If it can't, the refusal is reported. Checked before
    /// anything moves the queue, so that a refused play leaves it alone.
    ///
    /// The library can be browsed from the cache without a server, but
    /// nothing can be played; saying so is better than loading forever.
    pub(super) fn can_play(&self) -> bool {
        let Connection::Unreachable(error) = &self.session.connection else {
            return true;
        };
        self.errors.report(LogicError::ServerUnreachable {
            error: error.clone(),
        });
        false
    }

    /// Moves on from a track that ended. Repeating one track needs nothing
    /// special: its queue is that track alone, which wraps to itself.
    pub(super) fn schedule_next_track(&self) {
        if !self.can_play() {
            return;
        }
        let next = {
            let mut st = self.write_state();
            // If advancing would wrap the queue back to the start, reshuffle
            // so that the next pass plays a fresh order rather than replaying
            // the previous permutation verbatim. The recompute anchors on the
            // current track, leaving the index pointing at it.
            if st.queue.advance_wraps() {
                let current = st.queue.current().cloned();
                reshuffle_on_state(&mut st, current.as_ref());
            }
            st.queue.next_index().map(|index| st.queue.move_to(index))
        };
        match next {
            Some(next) => {
                tracing::debug!("Advancing to next track {next}");
                self.schedule_play_track(&next);
            }
            None => tracing::warn!("No next track available to advance to"),
        }
    }

    pub(super) fn schedule_previous_track(&self) {
        if !self.can_play() {
            return;
        }
        let previous = {
            let mut st = self.write_state();
            st.queue
                .previous_index()
                .map(|index| st.queue.move_to(index))
        };
        match previous {
            Some(previous) => {
                tracing::debug!("Advancing to previous track {previous}");
                self.schedule_play_track(&previous);
            }
            None => tracing::warn!("No previous track available to advance to"),
        }
    }

    pub(super) fn schedule_group(&self, direction: GroupDirection) {
        if !self.can_play() {
            return;
        }
        let target = {
            let mut st = self.write_state();
            let index = match direction {
                GroupDirection::Next => find_next_group_start(&st),
                GroupDirection::Previous => find_previous_group_start(&st),
            };
            index.map(|index| st.queue.move_to(index))
        };
        if let Some(track_id) = target {
            tracing::debug!("Advancing to {direction:?} group, track {track_id}");
            self.schedule_play_track(&track_id);
        }
    }

    /// Claims `track_id` as the target and plays it once it has loaded.
    /// Callers check [`Self::can_play`] first.
    pub(super) fn schedule_play_track(&self, track_id: &TrackId) {
        let can_load = self.session.playback_thread().is_some();
        let (start, clear_next) = {
            let mut st = self.write_state();
            st.scroll_target = Some(track_id.clone());
            let request_id = st.queue.claim_target(track_id.clone());
            st.queue.play_target(TrackLoadMode::Play);
            tracing::debug!("Scheduling track {track_id} (req_id={request_id})");
            let clear_next = st.queue.invalidate_next();
            (start_pending_play(&mut st, can_load), clear_next)
        };
        self.send_to_playback(clear_next);
        self.start_target(start);
        self.ensure_cache_window();
    }

    /// Carries out `start` on the main thread.
    fn start_target(&self, start: TargetStart) {
        match start {
            TargetStart::Send(message) => self.send_to_playback(message),
            TargetStart::Load(track_id) => {
                if let Some(loader) = self.track_loader() {
                    self.spawn(loader.load(track_id));
                }
            }
            TargetStart::Wait => {}
        }
    }

    /// Starts the target's pending play, if it was requested before the
    /// playback thread existed and so couldn't be loaded. Called once the
    /// playback thread is available.
    pub(super) fn load_pending_target(&self) {
        let start = start_pending_play(&mut self.write_state(), true);
        self.start_target(start);
    }

    /// Forgets a pending play, releasing its target, as the server couldn't
    /// be reached to load it.
    pub(super) fn release_pending_play(&self) {
        let mut st = self.write_state();
        if st.queue.has_pending_play() {
            release(&mut st);
        }
    }

    /// The loader for this session, or `None` if there is no playback thread
    /// to load tracks for yet.
    fn track_loader(&self) -> Option<TrackLoader> {
        Some(TrackLoader {
            tasks: self.session.tasks.clone(),
            playback_tx: self.session.playback_thread()?.send_handle(),
        })
    }

    /// Ensures that the audio cache contains the tracks surrounding the
    /// current queue position, and nothing else.
    pub(super) fn ensure_cache_window(&self) {
        let loader = self.track_loader();
        let requests = {
            let mut st = self.write_state();
            // An empty queue means that the library hasn't loaded yet (e.g. a
            // restored track started before the library walk finished). Keep
            // the cache as-is rather than evicting that track's audio; the
            // window is established once the library is populated.
            if st.queue.is_empty() {
                return;
            }
            let window = st.queue.window(CACHE_RADIUS);
            st.queue.retain_cache(&window);

            let mut requests = vec![];
            if loader.is_some() {
                for track_id in window.tracks() {
                    if !st.queue.is_cached_or_loading(track_id) {
                        st.queue.begin_load(track_id.clone());
                        requests.push(track_id.clone());
                    }
                }
            }
            tracing::debug!(
                "Cache window ensured around index {}: scheduled={}",
                st.queue.current_index(),
                requests.len()
            );
            requests
        };
        if let Some(loader) = loader {
            for track_id in requests {
                self.spawn(loader.clone().load(track_id));
            }
        }
    }

    /// Stages the next track on the playback thread for gapless playback,
    /// once its audio is cached and no track change is pending.
    pub(super) fn append_gapless_next(&self) {
        let track = {
            let mut st = self.write_state();
            let Some(playing) = st
                .current_track_and_position
                .as_ref()
                .map(|t| t.track_id.clone())
            else {
                return;
            };
            let Some((next_id, data)) = st.queue.stage_next(&playing) else {
                return;
            };
            playback_for(&st.library, next_id, data)
        };
        tracing::debug!(
            "Appending next track for gapless playback: {}",
            track.track_id
        );
        self.send_to_playback(LogicToPlaybackMessage::AppendNextTrack(track));
    }

    /// Re-establishes what depends on the queue after the library was
    /// replaced, which may have changed the queue.
    pub(super) fn refresh_after_library_replaced(&self) {
        let (clear_next, has_target) = {
            let mut st = self.write_state();
            (
                st.queue.invalidate_next(),
                st.queue.current_target().is_some(),
            )
        };
        self.send_to_playback(clear_next);
        if has_target {
            self.ensure_cache_window();
        }
    }

    /// Skips to the next track after the target failed to load, unless
    /// another track has been requested since.
    pub(super) fn skip_failed_target(&self, failure: LoadFailure) {
        let still_target = self
            .read_state()
            .queue
            .holds(&failure.track_id, failure.request_id);
        if still_target {
            self.schedule_next_track();
        }
    }

    /// Recomputes the playback queue ordering for the current mode around
    /// `current_track`, and drops the gapless next track, which may no longer
    /// follow it.
    pub(crate) fn recompute_queue(&self, current_track: Option<&TrackId>) {
        let clear_next = {
            let mut st = self.write_state();
            recompute_queue_on_state(&mut st, current_track);
            st.queue.invalidate_next()
        };
        self.send_to_playback(clear_next);
    }

    /// Returns the window of up to `radius` tracks either side of the
    /// current track.
    pub fn queue_window(&self, radius: usize) -> QueueWindow {
        self.read_state().queue.window(radius)
    }

    pub fn set_playback_mode(&self, mode: PlaybackMode) {
        tracing::debug!("Playback mode set to {mode:?}");
        let (current_track_id, clear_next) = {
            let mut st = self.write_state();
            let mode_changed = st.playback_mode != mode;
            st.playback_mode = mode;
            let current_track_id = st
                .current_track_and_position
                .as_ref()
                .map(|t| t.track_id.clone());
            // Entering a shuffle mode rotates the corresponding seed, so each
            // shuffle session starts from a fresh permutation rather than the
            // one left behind by the previous visit.
            if mode_changed {
                reshuffle_on_state(&mut st, current_track_id.as_ref());
            } else {
                recompute_queue_on_state(&mut st, current_track_id.as_ref());
            }
            (current_track_id, st.queue.invalidate_next())
        };
        self.send_to_playback(clear_next);

        if current_track_id.is_some() {
            self.ensure_cache_window();
        }
    }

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
    ///   sidebar component / full queue panel). Preserves the ordering and
    ///   only moves to the track's current position, so next/previous still
    ///   reach the tracks around it. Picking another track in shuffle mode
    ///   this way does not strand the previously-playing track. Falls back to
    ///   [`PlayPick::Anchor`] if the track is not in the current ordering
    ///   (e.g. the queue changed between press and release).
    pub fn request_play_track(&self, track_id: &TrackId, pick: PlayPick) {
        if !self.can_play() {
            return;
        }
        {
            let mut st = self.write_state();
            let position = (pick == PlayPick::Navigate)
                .then(|| st.queue.position_of(track_id))
                .flatten();
            match position {
                Some(index) => {
                    st.queue.move_to(index);
                }
                // The queue is re-anchored before the track is scheduled, so
                // that the audio prefetched is around its new position.
                None => reshuffle_on_state(&mut st, Some(track_id)),
            }
        }
        self.schedule_play_track(track_id);
    }
}

/// Computes the full playback ordering for a given mode.
fn compute_full_ordering(
    library: &Library,
    mode: PlaybackMode,
    seeds: ShuffleSeeds,
    current_track: Option<&TrackId>,
) -> Vec<TrackId> {
    match mode {
        PlaybackMode::Sequential => library.track_ids.clone(),

        PlaybackMode::RepeatOne => {
            // The current track, or an empty queue if nothing is playing.
            let track = current_track.cloned();
            match track {
                Some(t) => vec![t],
                None => vec![],
            }
        }

        PlaybackMode::GroupRepeat => {
            // All tracks in the current track's group, or empty if nothing playing.
            let Some(tid) = current_track else {
                return vec![];
            };
            let Some(group_idx) = library.group_index_of(tid) else {
                return vec![];
            };
            match library.groups.get(group_idx) {
                Some(group) => group.tracks.clone(),
                None => vec![],
            }
        }

        PlaybackMode::Shuffle => {
            let mut tracks = library.track_ids.clone();
            shuffle_with_seed(&mut tracks, seeds.tracks);
            tracks
        }

        PlaybackMode::LikedShuffle => {
            let mut tracks: Vec<TrackId> = library
                .track_ids
                .iter()
                .filter(|tid| library.track(tid).is_some_and(|t| t.starred))
                .cloned()
                .collect();
            shuffle_with_seed(&mut tracks, seeds.tracks);
            tracks
        }

        PlaybackMode::GroupShuffle => {
            // Shuffle group indices, then flatten each group's tracks in their natural order.
            let mut group_indices: Vec<usize> = (0..library.groups.len()).collect();
            shuffle_with_seed(&mut group_indices, seeds.groups);
            group_indices
                .into_iter()
                .flat_map(|idx| library.groups[idx].tracks.iter().cloned())
                .collect()
        }

        PlaybackMode::LikedGroupShuffle => {
            // Same as GroupShuffle but filtered to starred groups.
            let mut group_indices: Vec<usize> = library
                .groups
                .iter()
                .enumerate()
                .filter(|(_, g)| g.starred)
                .map(|(idx, _)| idx)
                .collect();
            shuffle_with_seed(&mut group_indices, seeds.groups);
            group_indices
                .into_iter()
                .flat_map(|idx| library.groups[idx].tracks.iter().cloned())
                .collect()
        }
    }
}

/// Returns the group index of the track at `idx` in the queue, if available.
fn group_at(st: &AppState, idx: usize) -> Option<usize> {
    st.library.group_index_of(st.queue.track_at(idx)?)
}

/// Scans from `from` in `direction`, wrapping around the queue, and returns
/// the first index whose group differs from the group at `from`. Returns
/// `None` if the entire queue is a single group.
fn scan_to_group_boundary(st: &AppState, from: usize, direction: GroupDirection) -> Option<usize> {
    let len = st.queue.len();
    if len == 0 {
        return None;
    }
    let start_group = group_at(st, from);
    (1..len)
        .map(|offset| match direction {
            GroupDirection::Next => (from + offset) % len,
            GroupDirection::Previous => (from + len - offset) % len,
        })
        .find(|&idx| group_at(st, idx) != start_group)
}

/// Scans forward from the current index to find the first track in a
/// different group. Returns `None` if the entire queue is one group.
fn find_next_group_start(st: &AppState) -> Option<usize> {
    scan_to_group_boundary(st, st.queue.current_index(), GroupDirection::Next)
}

/// Finds the first track of the previous group relative to the current
/// index. If the current position is not at the start of its group, returns
/// the start of the current group. Otherwise, returns the start of the
/// preceding group.
fn find_previous_group_start(st: &AppState) -> Option<usize> {
    let len = st.queue.len();
    let current_idx = st.queue.current_index();

    // Scan backward: the boundary is the last track of the previous group.
    // One step forward from there is the start of the current group.
    let prev_group_end = scan_to_group_boundary(st, current_idx, GroupDirection::Previous)?;
    let start_of_current = (prev_group_end + 1) % len;

    if start_of_current != current_idx {
        Some(start_of_current)
    } else {
        // Already at the start, so find where the previous group begins.
        let prev_prev_end = scan_to_group_boundary(st, prev_group_end, GroupDirection::Previous)?;
        Some((prev_prev_end + 1) % len)
    }
}

// Deterministic Fisher–Yates shuffle from a fixed seed. The same seed and
// input always produce the same permutation, so recomputing the queue
// against unchanged inputs is stable, while bumping the seed yields a fresh
// uniform permutation.
fn shuffle_with_seed<T>(slice: &mut [T], seed: u64) {
    let mut rng = StdRng::seed_from_u64(seed);
    slice.shuffle(&mut rng);
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use blackbird_state::{FetchAllOutput, Group, Track, TrackId};
    use rustc_hash::FxHashMap;
    use smol_str::SmolStr;

    use super::{state::next_seed, *};
    use crate::{Library, test_support};

    fn make_track(idx: usize) -> Track {
        Track {
            title: SmolStr::new(format!("Track {idx}")),
            starred: idx.is_multiple_of(3), // every 3rd track is starred
            ..test_support::track(&format!("t{idx}"))
        }
    }

    fn make_group(g: usize, track_ids: Vec<TrackId>) -> Arc<Group> {
        Arc::new(Group {
            album: SmolStr::new(format!("Album {g}")),
            artist: SmolStr::new(format!("Artist {g}")),
            sort_artist: SmolStr::new(format!("Artist {g}")),
            tracks: track_ids,
            starred: g.is_multiple_of(2), // every other group is starred
            ..test_support::group(&format!("album{g}"))
        })
    }

    /// Creates a minimal library with `n` tracks spread across `group_count` groups.
    fn make_library(n: usize, group_count: usize) -> Library {
        let mut library = Library::default();
        let mut track_map = FxHashMap::default();
        let mut groups = Vec::new();

        let tracks_per_group = n / group_count.max(1);
        let mut track_idx = 0;

        for g in 0..group_count {
            let mut group_tracks = Vec::new();
            let count = if g == group_count - 1 {
                n - track_idx
            } else {
                tracks_per_group
            };
            for _ in 0..count {
                let track = make_track(track_idx);
                let tid = track.id.clone();
                track_map.insert(tid.clone(), track);
                group_tracks.push(tid);
                track_idx += 1;
            }
            groups.push(make_group(g, group_tracks));
        }

        library.populate(FetchAllOutput {
            albums: FxHashMap::default(),
            track_map,
            groups,
            orphaned_track_ids: vec![],
        });
        library
    }

    const SEEDS: ShuffleSeeds = ShuffleSeeds {
        tracks: 42,
        groups: 99,
    };

    fn make_queue() -> QueueState {
        let mut q = QueueState::new();
        // Use fixed seeds for determinism.
        q.set_seeds(SEEDS);
        q
    }

    fn ids(names: &[&str]) -> Vec<TrackId> {
        names.iter().map(|name| TrackId((*name).into())).collect()
    }

    fn queue_of(names: &[&str], current_index: usize) -> QueueState {
        let mut queue = make_queue();
        queue.set_order(ids(names), current_index);
        queue
    }

    #[test]
    fn sequential_ordering_matches_library_order() {
        let library = make_library(5, 1);
        let queue = make_queue();
        let ordering =
            compute_full_ordering(&library, PlaybackMode::Sequential, queue.seeds(), None);
        assert_eq!(ordering, library.track_ids);
    }

    #[test]
    fn repeat_one_single_track() {
        let library = make_library(5, 1);
        let queue = make_queue();
        let current = library.track_ids[2].clone();
        let ordering = compute_full_ordering(
            &library,
            PlaybackMode::RepeatOne,
            queue.seeds(),
            Some(&current),
        );
        assert_eq!(ordering, vec![current]);
    }

    #[test]
    fn repeat_one_no_current_track() {
        let library = make_library(5, 1);
        let queue = make_queue();
        let ordering =
            compute_full_ordering(&library, PlaybackMode::RepeatOne, queue.seeds(), None);
        assert!(ordering.is_empty());
    }

    #[test]
    fn group_repeat_scoped_to_group() {
        let library = make_library(6, 2);
        let queue = make_queue();
        // Pick a track from the second group.
        let current = library.track_ids[4].clone();
        let ordering = compute_full_ordering(
            &library,
            PlaybackMode::GroupRepeat,
            queue.seeds(),
            Some(&current),
        );
        // Should contain only tracks from the same group.
        let group_idx = library.group_index_of(&current).unwrap();
        assert_eq!(ordering, library.groups[group_idx].tracks);
    }

    #[test]
    fn shuffle_deterministic_with_same_seed() {
        let library = make_library(10, 2);
        let queue = make_queue();
        let ord1 = compute_full_ordering(&library, PlaybackMode::Shuffle, queue.seeds(), None);
        let ord2 = compute_full_ordering(&library, PlaybackMode::Shuffle, queue.seeds(), None);
        assert_eq!(ord1, ord2);
    }

    #[test]
    fn shuffle_contains_all_tracks() {
        let library = make_library(10, 2);
        let queue = make_queue();
        let ordering = compute_full_ordering(&library, PlaybackMode::Shuffle, queue.seeds(), None);
        assert_eq!(ordering.len(), library.track_ids.len());
        for tid in &library.track_ids {
            assert!(ordering.contains(tid));
        }
    }

    #[test]
    fn liked_shuffle_filters_to_starred() {
        let library = make_library(10, 2);
        let queue = make_queue();
        let ordering =
            compute_full_ordering(&library, PlaybackMode::LikedShuffle, queue.seeds(), None);
        for tid in &ordering {
            assert!(library.track_map[tid].starred);
        }
        let expected_count = library
            .track_ids
            .iter()
            .filter(|tid| library.track_map[tid].starred)
            .count();
        assert_eq!(ordering.len(), expected_count);
    }

    #[test]
    fn liked_shuffle_empty_when_none_liked() {
        let mut library = make_library(5, 1);
        for track in library.track_map.values_mut() {
            track.starred = false;
        }
        let queue = make_queue();
        let ordering =
            compute_full_ordering(&library, PlaybackMode::LikedShuffle, queue.seeds(), None);
        assert!(ordering.is_empty());
    }

    #[test]
    fn group_shuffle_contains_all_tracks() {
        let library = make_library(10, 3);
        let queue = make_queue();
        let ordering =
            compute_full_ordering(&library, PlaybackMode::GroupShuffle, queue.seeds(), None);
        assert_eq!(ordering.len(), library.track_ids.len());
        for tid in &library.track_ids {
            assert!(ordering.contains(tid));
        }
    }

    #[test]
    fn liked_group_shuffle_filters_to_starred_groups() {
        let library = make_library(10, 4);
        let queue = make_queue();
        let ordering = compute_full_ordering(
            &library,
            PlaybackMode::LikedGroupShuffle,
            queue.seeds(),
            None,
        );
        for tid in &ordering {
            let group_idx = library.group_index_of(tid).unwrap();
            assert!(library.groups[group_idx].starred);
        }
    }

    #[test]
    fn empty_library_produces_empty_ordering() {
        let library = Library::default();
        let queue = make_queue();
        for mode in [
            PlaybackMode::Sequential,
            PlaybackMode::Shuffle,
            PlaybackMode::GroupShuffle,
            PlaybackMode::LikedShuffle,
            PlaybackMode::LikedGroupShuffle,
        ] {
            let ordering = compute_full_ordering(&library, mode, queue.seeds(), None);
            assert!(
                ordering.is_empty(),
                "mode {mode:?} should produce empty ordering"
            );
        }
    }

    #[test]
    fn single_track_library() {
        let library = make_library(1, 1);
        let queue = make_queue();
        let current = library.track_ids[0].clone();
        for mode in [
            PlaybackMode::Sequential,
            PlaybackMode::RepeatOne,
            PlaybackMode::GroupRepeat,
            PlaybackMode::Shuffle,
        ] {
            let ordering = compute_full_ordering(&library, mode, queue.seeds(), Some(&current));
            assert_eq!(ordering.len(), 1, "mode {mode:?} with single track");
            assert_eq!(ordering[0], current);
        }
    }

    #[test]
    fn next_and_previous_wrap_around() {
        let last = queue_of(&["a", "b", "c"], 2);
        assert_eq!(last.next_index(), Some(0));
        assert!(last.advance_wraps());

        let first = queue_of(&["a", "b", "c"], 0);
        assert_eq!(first.previous_index(), Some(2));
        assert!(!first.advance_wraps());

        let empty = make_queue();
        assert_eq!(empty.next_index(), None);
        assert_eq!(empty.previous_index(), None);
    }

    #[test]
    fn recompute_queue_sets_current_index() {
        let library = make_library(5, 1);
        let mut st = AppState {
            library,
            ..AppState::default()
        };
        st.queue.set_seeds(SEEDS);

        let target = st.library.track_ids[3].clone();
        recompute_queue_on_state(&mut st, Some(&target));

        assert_eq!(st.queue.current(), Some(&target));
    }

    #[test]
    fn out_of_mode_track_prepended_to_queue() {
        let library = make_library(6, 2);
        let mut st = AppState {
            library,
            playback_mode: PlaybackMode::LikedGroupShuffle,
            ..AppState::default()
        };
        st.queue.set_seeds(SEEDS);

        // Unstar all groups so LikedGroupShuffle produces an empty ordering.
        for group in &mut st.library.groups {
            Arc::make_mut(group).starred = false;
        }

        // Pretend we're playing a track that won't appear in the filtered ordering.
        let playing = st.library.track_ids[0].clone();
        recompute_queue_on_state(&mut st, Some(&playing));

        // The playing track should be prepended as the sole entry.
        assert_eq!(st.queue.ordered_tracks(), [playing]);
        assert_eq!(st.queue.current_index(), 0);
    }

    #[test]
    fn window_surrounds_the_current_track() {
        let queue = queue_of(&["a", "b", "c", "d", "e", "f"], 2);
        let window = queue.window(2);
        assert_eq!(window.tracks(), ids(&["a", "b", "c", "d", "e"]));
        assert_eq!(window.current_index(), Some(2));
        assert_eq!(window.current(), Some(&TrackId("c".into())));
    }

    #[test]
    fn window_wraps_around_the_ends() {
        let queue = queue_of(&["a", "b", "c", "d", "e"], 0);
        let window = queue.window(2);
        assert_eq!(window.tracks(), ids(&["d", "e", "a", "b", "c"]));
        assert_eq!(window.current_index(), Some(2));
    }

    #[test]
    fn window_of_a_short_queue_reaches_at_most_the_queue_length() {
        let queue = queue_of(&["a", "b"], 1);
        let window = queue.window(2);
        assert_eq!(window.tracks(), ids(&["a", "b", "a"]));
        assert_eq!(window.current_index(), Some(1));
    }

    #[test]
    fn window_of_an_empty_queue_is_empty() {
        let window = make_queue().window(2);
        assert!(window.is_empty());
        assert_eq!(window.current_index(), None);
        assert_eq!(window.current(), None);
    }

    #[test]
    fn gapless_track_start_advances_the_index() {
        let mut queue = queue_of(&["a", "b", "c"], 0);
        queue.set_next_track_appended(TrackId("b".into()));

        queue.track_started(&TrackId("b".into()));

        assert_eq!(queue.current_index(), 1);
        assert_eq!(queue.current_target(), Some(&TrackId("b".into())));
        assert_eq!(queue.next_track_appended(), None);
    }

    #[test]
    fn non_gapless_track_start_keeps_the_index() {
        let mut queue = queue_of(&["a", "b", "c"], 2);
        queue.track_started(&TrackId("c".into()));
        assert_eq!(queue.current_index(), 2);
    }

    #[test]
    fn each_claim_gets_a_fresh_request_id() {
        let mut queue = make_queue();
        let first = queue.claim_target(TrackId("a".into()));
        let second = queue.claim_target(TrackId("a".into()));
        assert_ne!(first, second);
        assert!(queue.holds(&TrackId("a".into()), second));
        assert!(!queue.holds(&TrackId("a".into()), first));
    }

    #[test]
    fn group_navigation_on_an_empty_queue_finds_nothing() {
        let st = AppState::default();
        assert_eq!(find_next_group_start(&st), None);
        assert_eq!(find_previous_group_start(&st), None);
    }

    #[test]
    fn shuffle_changes_with_different_seed() {
        let library = make_library(20, 3);
        let mut queue = make_queue();
        let ord1 = compute_full_ordering(&library, PlaybackMode::Shuffle, queue.seeds(), None);
        let seeds = queue.seeds();
        queue.set_seeds(ShuffleSeeds {
            tracks: next_seed(seeds.tracks),
            ..seeds
        });
        let ord2 = compute_full_ordering(&library, PlaybackMode::Shuffle, queue.seeds(), None);
        assert_ne!(ord1, ord2);
    }

    #[test]
    fn group_shuffle_changes_with_different_seed() {
        let library = make_library(20, 5);
        let mut queue = make_queue();
        let ord1 = compute_full_ordering(&library, PlaybackMode::GroupShuffle, queue.seeds(), None);
        let seeds = queue.seeds();
        queue.set_seeds(ShuffleSeeds {
            groups: next_seed(seeds.groups),
            ..seeds
        });
        let ord2 = compute_full_ordering(&library, PlaybackMode::GroupShuffle, queue.seeds(), None);
        assert_ne!(ord1, ord2);
    }

    #[test]
    fn bump_shuffle_seed_for_mode_rotates_track_seed_for_track_shuffles() {
        for mode in [PlaybackMode::Shuffle, PlaybackMode::LikedShuffle] {
            let mut queue = make_queue();
            let before = queue.seeds();
            queue.bump_shuffle_seed_for_mode(mode);
            assert_ne!(queue.seeds().tracks, before.tracks, "mode {mode:?}");
            assert_eq!(queue.seeds().groups, before.groups, "mode {mode:?}");
        }
    }

    #[test]
    fn bump_shuffle_seed_for_mode_rotates_group_seed_for_group_shuffles() {
        for mode in [PlaybackMode::GroupShuffle, PlaybackMode::LikedGroupShuffle] {
            let mut queue = make_queue();
            let before = queue.seeds();
            queue.bump_shuffle_seed_for_mode(mode);
            assert_eq!(queue.seeds().tracks, before.tracks, "mode {mode:?}");
            assert_ne!(queue.seeds().groups, before.groups, "mode {mode:?}");
        }
    }

    #[test]
    fn bump_shuffle_seed_for_mode_is_noop_for_non_shuffle_modes() {
        for mode in [
            PlaybackMode::Sequential,
            PlaybackMode::RepeatOne,
            PlaybackMode::GroupRepeat,
        ] {
            let mut queue = make_queue();
            let before = queue.seeds();
            queue.bump_shuffle_seed_for_mode(mode);
            assert_eq!(queue.seeds().tracks, before.tracks, "mode {mode:?}");
            assert_eq!(queue.seeds().groups, before.groups, "mode {mode:?}");
        }
    }

    /// Sets up a state where `track_id` is the current target, being loaded
    /// to be played in `mode`.
    fn state_targeting(track_id: &TrackId, mode: TrackLoadMode) -> (AppState, RequestId) {
        let mut st = AppState::default();
        let request_id = st.queue.claim_target(track_id.clone());
        st.queue.play_target(mode);
        assert!(matches!(
            start_pending_play(&mut st, true),
            TargetStart::Load(_)
        ));
        (st, request_id)
    }

    fn load_error() -> ClientResult<Arc<[u8]>> {
        Err(blackbird_subsonic::ClientError::SubsonicError {
            code: 70,
            message: Some("not found".into()),
        })
    }

    fn audio() -> ClientResult<Arc<[u8]>> {
        Ok(Arc::from([1, 2, 3]))
    }

    #[test]
    fn failed_paused_restore_clears_target_without_skipping() {
        let track_id = TrackId("gone".into());
        let paused = TrackLoadMode::Paused(Duration::from_secs(5));
        let (mut st, _) = state_targeting(&track_id, paused);

        let outcome = apply_load_response(&mut st, load_error(), &track_id);

        assert!(matches!(
            outcome,
            LoadOutcome::Failed {
                error: LogicError::LoadTrackFailed { .. },
                skip: None
            }
        ));
        assert_eq!(st.queue.claimed_target(), None);
        // The failed load is forgotten, so the track can be requested again.
        assert!(!st.queue.is_loading(&track_id));
    }

    #[test]
    fn failed_play_schedules_skip() {
        let track_id = TrackId("broken".into());
        let (mut st, request_id) = state_targeting(&track_id, TrackLoadMode::Play);

        let outcome = apply_load_response(&mut st, load_error(), &track_id);

        let expected = LoadFailure {
            track_id: track_id.clone(),
            request_id,
        };
        assert!(
            matches!(outcome, LoadOutcome::Failed { skip: Some(failure), .. } if failure == expected)
        );
        assert_eq!(st.queue.current_target(), Some(&track_id));
    }

    #[test]
    fn failed_load_of_a_track_that_is_no_longer_the_target_is_ignored() {
        let track_id = TrackId("t".into());
        let (mut st, _) = state_targeting(&track_id, TrackLoadMode::Play);
        st.queue.claim_target(TrackId("other".into()));

        let outcome = apply_load_response(&mut st, load_error(), &track_id);

        assert!(matches!(outcome, LoadOutcome::Ignored));
    }

    #[test]
    fn successful_paused_restore_loads_paused_at_position() {
        let track_id = TrackId("restored".into());
        let paused = TrackLoadMode::Paused(Duration::from_secs(5));
        let (mut st, _) = state_targeting(&track_id, paused);

        let outcome = apply_load_response(&mut st, audio(), &track_id);

        match outcome {
            LoadOutcome::Cached(Some(LogicToPlaybackMessage::LoadTrack { track, mode })) => {
                assert_eq!(track.track_id, track_id);
                assert_eq!(mode, paused);
            }
            other => panic!("expected a paused load, got {other:?}"),
        }
        assert!(st.queue.is_cached(&track_id));
        assert!(!st.queue.is_loading(&track_id));
    }

    /// A track claimed twice while its download is in flight is downloaded,
    /// and handed to the playback thread, once.
    #[test]
    fn a_target_claimed_twice_is_loaded_and_played_once() {
        let track_id = TrackId("t".into());
        let (mut st, _) = state_targeting(&track_id, TrackLoadMode::Play);
        st.queue.claim_target(track_id.clone());
        st.queue.play_target(TrackLoadMode::Play);
        assert!(matches!(
            start_pending_play(&mut st, true),
            TargetStart::Wait
        ));

        let outcome = apply_load_response(&mut st, audio(), &track_id);

        assert!(matches!(outcome, LoadOutcome::Cached(Some(_))));
        assert!(matches!(
            start_pending_play(&mut st, true),
            TargetStart::Wait
        ));
    }

    #[test]
    fn failed_prefetch_leaves_the_target_alone() {
        let target = TrackId("current".into());
        let (mut st, target_request) = state_targeting(&target, TrackLoadMode::Play);
        let next = TrackId("next".into());
        st.queue.begin_load(next.clone());

        let outcome = apply_load_response(&mut st, load_error(), &next);

        assert!(matches!(outcome, LoadOutcome::Ignored));
        assert_eq!(st.queue.claimed_target(), Some((target, target_request)));
        assert!(!st.queue.is_loading(&next));
    }

    #[test]
    fn successful_prefetch_only_fills_the_cache() {
        let target = TrackId("current".into());
        let (mut st, _) = state_targeting(&target, TrackLoadMode::Play);
        let next = TrackId("next".into());
        st.queue.begin_load(next.clone());

        let outcome = apply_load_response(&mut st, audio(), &next);

        assert!(matches!(outcome, LoadOutcome::Cached(None)));
        assert!(st.queue.is_cached(&next));
    }
}

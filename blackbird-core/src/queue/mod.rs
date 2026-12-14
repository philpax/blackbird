//! The playback queue: the precomputed ordering for the current playback
//! mode, the position within it, the track being loaded, and the audio
//! cache around it.
//!
//! [`QueueState`] (in [`state`]) keeps the rules tying its parts together;
//! this module schedules plays and loads through it.
use std::time::Instant;

use blackbird_state::TrackId;
use blackbird_subsonic::ClientResult;
use rand::{SeedableRng, rngs::StdRng, seq::SliceRandom};

mod state;
pub use state::QueueWindow;
pub(crate) use state::{Download, QueueState, RequestId, ShuffleSeeds, TargetStart};

use crate::{
    AppState, Logic, PlayPick, PlaybackMode,
    audio::replaygain_for_track,
    audio_buffer::AudioBuffer,
    error::{LogicError, Named},
    library::Library,
    playback_thread::{
        LogicToPlaybackMessage, PlaybackThreadSendHandle, TrackLoadMode, TrackPlayback,
    },
    profile::PROFILE_TARGET,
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
fn playback_for(library: &Library, track_id: TrackId, audio: AudioBuffer) -> TrackPlayback {
    let replaygain = replaygain_for_track(library, &track_id);
    TrackPlayback {
        track_id,
        audio,
        replaygain,
    }
}

/// Works out how to get the target's pending play going; see
/// [`QueueState::start_pending_play`].
pub(crate) fn start_pending_play(st: &mut AppState, has_playback_thread: bool) -> TargetStart {
    st.queue
        .start_pending_play(&st.library, has_playback_thread)
}

/// A track that failed to load or decode while it was the queue target, which
/// the queue should skip past if it still is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoadFailure {
    pub track_id: TrackId,
    pub request_id: RequestId,
}

/// Downloads tracks for the queue, and hands the target to the playback
/// thread as soon as it can be played. Shared by the queue's own loads and
/// the restore of the last session's track.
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
            TargetStart::Load(download) => self.load(download).await,
            TargetStart::Wait => {}
        }
    }

    /// Carries out `download`, until it ends or is cancelled.
    pub async fn load(self, download: Download) {
        let Download { track_id, audio } = &download;
        tracing::debug!("Loading {track_id}");
        let result = tokio::select! {
            biased;
            () = audio.cancelled() => {
                tracing::debug!(
                    target: PROFILE_TARGET,
                    track = %track_id,
                    bytes = audio.received(),
                    "download cancelled"
                );
                return;
            }
            result = self.receive(&download) => result,
        };
        match &result {
            Ok(()) => audio.complete(),
            Err(_) => audio.fail(),
        }

        let succeeded = result.is_ok();
        let ended_at = Instant::now();
        let outcome = {
            let Some(mut st) = self.tasks.write_state() else {
                return;
            };
            let lock_wait = ended_at.elapsed();
            let outcome = apply_load_result(&mut st, &download, result);
            // Sent under the lock, so that it can't arrive after the message
            // for a track that is picked meanwhile.
            if let LoadOutcome::Cached(Some(message)) = &outcome {
                self.playback_tx.send(message.clone());
            }
            tracing::debug!(
                target: PROFILE_TARGET,
                track = %track_id,
                succeeded,
                ?lock_wait,
                "download applied"
            );
            outcome
        };
        match outcome {
            LoadOutcome::Cached(_) => self.tasks.notify(Internal::TrackCached),
            LoadOutcome::Ignored => {}
            LoadOutcome::Failed { error, skip } => {
                self.tasks.errors.report(error);
                if let Some(failure) = skip {
                    self.tasks.notify(Internal::LoadFailed(failure));
                }
            }
        }
    }

    /// Fills the audio of `download` as it arrives, starting the target as
    /// soon as it can be played.
    async fn receive(&self, download: &Download) -> ClientResult<()> {
        let Download { track_id, audio } = download;
        let format = self.tasks.transcode.then(|| TRANSCODE_FORMAT.to_string());
        let mut stream = self
            .tasks
            .client
            .stream(track_id.0.as_str(), format, None)
            .await?;
        audio.expect_len(stream.announced_len());
        while let Some(chunk) = stream.chunk().await? {
            if audio.append(chunk.as_ref()) {
                tracing::debug!(
                    target: PROFILE_TARGET,
                    track = %track_id,
                    bytes = audio.received(),
                    "download playable"
                );
                self.start_target(track_id);
            }
        }
        Ok(())
    }

    /// Starts the pending play of `track_id`, whose audio has become
    /// playable, if it is the target.
    fn start_target(&self, track_id: &TrackId) {
        let Some(mut st) = self.tasks.write_state() else {
            return;
        };
        // Sent under the lock, as in `load`.
        if let Some(message) = start_if_target(&mut st, track_id) {
            self.playback_tx.send(message);
        }
    }
}

/// Starts the pending play of `track_id` if it is the target, and its audio
/// is playable, returning the message to send to the playback thread.
fn start_if_target(st: &mut AppState, track_id: &TrackId) -> Option<LogicToPlaybackMessage> {
    if st.queue.current_target() != Some(track_id) {
        return None;
    }
    // Loads only run with a playback thread.
    match start_pending_play(st, true) {
        TargetStart::Send(message) => Some(message),
        TargetStart::Load(_) | TargetStart::Wait => None,
    }
}

/// What remains to be done after the result of a load has been applied.
#[derive(Debug)]
enum LoadOutcome {
    /// The track was cached; if it is the target, and wasn't already started
    /// while it was downloading, send the message to the playback thread.
    Cached(Option<LogicToPlaybackMessage>),
    /// Another download took this one's place, or it was a prefetch that
    /// failed. Prefetching resumes when the queue next moves, rather than
    /// right away, so that a server that fails isn't asked over and over.
    Ignored,
    /// The target failed to load. Report the error and, if a failure is
    /// given, skip past it. None is given if the target has started playing:
    /// it plays what has arrived, and the queue moves on when that ends.
    Failed {
        error: LogicError,
        skip: Option<LoadFailure>,
    },
}

/// Applies the failure of `track_id` to load or decode, returning what to skip
/// past if the queue should move on. Nothing follows the failure of a track
/// that wasn't waiting to play as the target.
pub(crate) fn target_failed(st: &mut AppState, track_id: &TrackId) -> Option<LoadFailure> {
    let (mode, request_id) = st.queue.pending_play(track_id)?;
    match mode {
        // A paused play is a restore of the last session's track. Skipping
        // ahead would start playing a track the user never picked, so leave
        // nothing loaded instead.
        TrackLoadMode::Paused(_) => {
            release(st);
            None
        }
        TrackLoadMode::Play => Some(LoadFailure {
            track_id: track_id.clone(),
            request_id,
        }),
    }
}

/// Applies the result of `download`, whose audio has ended accordingly.
fn apply_load_result(
    st: &mut AppState,
    download: &Download,
    result: ClientResult<()>,
) -> LoadOutcome {
    let track_id = &download.track_id;
    if !st.queue.finish_load(download) {
        tracing::debug!("Load of {track_id} was superseded");
        return LoadOutcome::Ignored;
    }
    match result {
        Ok(()) => LoadOutcome::Cached(start_if_target(st, track_id)),
        Err(e) if st.queue.current_target() != Some(track_id) => {
            tracing::debug!("Load of {track_id}, which nothing is waiting for, failed: {e}");
            LoadOutcome::Ignored
        }
        Err(e) => {
            tracing::debug!("Load of the target {track_id} failed: {e}");
            let skip = target_failed(st, track_id);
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

/// Recomputes the queue ordering for the current mode, positioned at
/// `current_track`, or at the playing track if that is `None`.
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

    /// Moves on to the next track, e.g. when one ends. Repeating one track
    /// needs nothing special: its queue is that track alone, which wraps to
    /// itself.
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
        let has_playback_thread = self.session.playback_thread().is_some();
        let (start, clear_next) = {
            let mut st = self.write_state();
            st.scroll_target = Some(track_id.clone());
            let request_id = st.queue.claim_target(track_id.clone());
            st.queue.play_target(TrackLoadMode::Play);
            tracing::debug!("Scheduling track {track_id} (req_id={request_id})");
            let clear_next = st.queue.invalidate_next();
            (start_pending_play(&mut st, has_playback_thread), clear_next)
        };
        tracing::debug!(
            target: PROFILE_TARGET,
            track = %track_id,
            audio = match &start {
                TargetStart::Send(_) => "cached",
                TargetStart::Load(_) => "not cached",
                TargetStart::Wait if has_playback_thread => "already downloading",
                TargetStart::Wait => "waiting for the server",
            },
            "play scheduled"
        );
        self.send_to_playback(clear_next);
        self.start_target(start);
        self.ensure_cache_window();
    }

    /// Carries out `start` on the main thread.
    fn start_target(&self, start: TargetStart) {
        match start {
            TargetStart::Send(message) => self.send_to_playback(message),
            TargetStart::Load(download) => {
                if let Some(loader) = self.track_loader() {
                    self.spawn(loader.load(download));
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

    /// Works towards the audio cache containing the tracks surrounding the
    /// current queue position, and nothing else. The tracks are downloaded
    /// one after the other, so this is called again as each arrives.
    pub(super) fn ensure_cache_window(&self) {
        let Some(loader) = self.track_loader() else {
            return;
        };
        let download = {
            let mut st = self.write_state();
            // An empty queue means that the library hasn't loaded yet (e.g. a
            // restored track started before the library walk finished). Keep
            // the cache as-is rather than evicting that track's audio; the
            // window is established once the library is populated.
            if st.queue.is_empty() {
                return;
            }
            let window = st.queue.window(CACHE_RADIUS);
            st.queue.retain_window(&window);
            st.queue.begin_window_load(&window)
        };
        if let Some(download) = download {
            self.spawn(loader.load(download));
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
            let Some((next_id, audio)) = st.queue.stage_next(&playing) else {
                return;
            };
            playback_for(&st.library, next_id, audio)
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

    /// Skips to the next track after the target failed to load or decode, unless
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

    /// Plays `track_id`, optionally re-anchoring the queue on it.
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
        let requested_at = Instant::now();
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
        tracing::debug!(
            target: PROFILE_TARGET,
            track = %track_id,
            ?pick,
            queue_prepared_in = ?requested_at.elapsed(),
            "play requested"
        );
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
            let track = current_track.cloned();
            match track {
                Some(t) => vec![t],
                None => vec![],
            }
        }

        PlaybackMode::GroupRepeat => {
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
            let mut group_indices: Vec<usize> = (0..library.groups.len()).collect();
            shuffle_with_seed(&mut group_indices, seeds.groups);
            group_indices
                .into_iter()
                .flat_map(|idx| library.groups[idx].tracks.iter().cloned())
                .collect()
        }

        PlaybackMode::LikedGroupShuffle => {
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
        let prev_prev_end = scan_to_group_boundary(st, prev_group_end, GroupDirection::Previous)?;
        Some((prev_prev_end + 1) % len)
    }
}

/// Shuffles `slice` deterministically: the same seed and input always produce
/// the same permutation, so recomputing the queue against unchanged inputs is
/// stable, while bumping the seed yields a fresh permutation.
fn shuffle_with_seed<T>(slice: &mut [T], seed: u64) {
    let mut rng = StdRng::seed_from_u64(seed);
    slice.shuffle(&mut rng);
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, RwLock, mpsc},
        time::Duration,
    };

    use blackbird_state::TrackId;
    use blackbird_subsonic::Client;
    use blackbird_test_support::{MockServer, block_on};

    use super::*;
    use crate::{Library, error::ErrorReporter, test_support::raw_library};

    /// Three albums by the same artist, so that the library lists them, and
    /// their tracks, in this order.
    const ALBUMS: &[(&str, &[&str])] = &[
        ("a1", &["t1", "t2", "t3"]),
        ("a2", &["t4", "t5"]),
        ("a3", &["t6", "t7", "t8"]),
    ];

    const SEEDS: ShuffleSeeds = ShuffleSeeds {
        tracks: 42,
        groups: 99,
    };

    /// Builds a library of `albums`, with the tracks and albums whose IDs are
    /// in `starred` starred.
    fn library(albums: &[(&str, &[&str])], starred: &[&str]) -> Library {
        let mut raw = raw_library(albums);
        for track in raw.tracks.values_mut() {
            track.starred = starred.contains(&track.id.0.as_str());
        }
        for album in raw.albums.values_mut() {
            album.starred = starred.contains(&album.id.0.as_str());
        }
        let mut library = Library::default();
        library.replace(raw.build(), None);
        library
    }

    fn ids(names: &[&str]) -> Vec<TrackId> {
        names.iter().map(|name| TrackId((*name).into())).collect()
    }

    fn sorted(mut tracks: Vec<TrackId>) -> Vec<TrackId> {
        tracks.sort();
        tracks
    }

    /// Asserts that `ordering` plays whole groups of `library`, each in its
    /// own track order, and returns the groups in the order they play.
    fn played_groups(library: &Library, ordering: &[TrackId]) -> Vec<usize> {
        let mut groups = vec![];
        let mut rest = ordering;
        while let Some(first) = rest.first() {
            let group_index = library.group_index_of(first).unwrap();
            let tracks = &library.groups[group_index].tracks;
            assert!(
                rest.starts_with(tracks),
                "group {group_index} is not played whole in {ordering:?}"
            );
            groups.push(group_index);
            rest = &rest[tracks.len()..];
        }
        groups
    }

    fn queue_of(names: &[&str], current_index: usize) -> QueueState {
        let mut queue = QueueState::new();
        queue.set_order(ids(names), current_index);
        queue
    }

    #[test]
    fn repeat_one_single_track() {
        let library = library(ALBUMS, &[]);
        let current = TrackId("t3".into());
        let ordering =
            compute_full_ordering(&library, PlaybackMode::RepeatOne, SEEDS, Some(&current));
        assert_eq!(ordering, vec![current]);
    }

    #[test]
    fn repeat_one_no_current_track() {
        let library = library(ALBUMS, &[]);
        let ordering = compute_full_ordering(&library, PlaybackMode::RepeatOne, SEEDS, None);
        assert!(ordering.is_empty());
    }

    #[test]
    fn sequential_plays_the_library_in_order() {
        let library = library(ALBUMS, &[]);
        let ordering = compute_full_ordering(&library, PlaybackMode::Sequential, SEEDS, None);
        assert_eq!(
            ordering,
            ids(&["t1", "t2", "t3", "t4", "t5", "t6", "t7", "t8"])
        );
    }

    #[test]
    fn group_repeat_scoped_to_group() {
        let library = library(ALBUMS, &[]);
        let current = TrackId("t5".into());
        let ordering =
            compute_full_ordering(&library, PlaybackMode::GroupRepeat, SEEDS, Some(&current));
        assert_eq!(ordering, ids(&["t4", "t5"]));
    }

    #[test]
    fn shuffle_contains_all_tracks() {
        let library = library(ALBUMS, &[]);
        let ordering = compute_full_ordering(&library, PlaybackMode::Shuffle, SEEDS, None);
        assert_eq!(sorted(ordering), sorted(library.track_ids.clone()));
    }

    #[test]
    fn liked_shuffle_plays_only_liked_tracks() {
        let library = library(ALBUMS, &["t2", "t5", "t7", "a1"]);
        let ordering = compute_full_ordering(&library, PlaybackMode::LikedShuffle, SEEDS, None);
        assert_eq!(sorted(ordering), ids(&["t2", "t5", "t7"]));
    }

    #[test]
    fn liked_shuffle_empty_when_none_liked() {
        let library = library(ALBUMS, &["a1"]);
        let ordering = compute_full_ordering(&library, PlaybackMode::LikedShuffle, SEEDS, None);
        assert!(ordering.is_empty());
    }

    #[test]
    fn group_shuffle_plays_every_group_whole() {
        let library = library(ALBUMS, &[]);
        let ordering = compute_full_ordering(&library, PlaybackMode::GroupShuffle, SEEDS, None);
        let mut groups = played_groups(&library, &ordering);
        groups.sort();
        assert_eq!(groups, [0, 1, 2]);
    }

    #[test]
    fn liked_group_shuffle_plays_only_liked_groups_whole() {
        let library = library(ALBUMS, &["a1", "a3", "t4"]);
        let ordering =
            compute_full_ordering(&library, PlaybackMode::LikedGroupShuffle, SEEDS, None);
        let mut groups = played_groups(&library, &ordering);
        groups.sort();
        assert_eq!(groups, [0, 2]);
    }

    #[test]
    fn empty_library_produces_empty_ordering() {
        let library = Library::default();
        for mode in [
            PlaybackMode::Sequential,
            PlaybackMode::Shuffle,
            PlaybackMode::GroupShuffle,
            PlaybackMode::LikedShuffle,
            PlaybackMode::LikedGroupShuffle,
        ] {
            let ordering = compute_full_ordering(&library, mode, SEEDS, None);
            assert!(
                ordering.is_empty(),
                "mode {mode:?} should produce empty ordering"
            );
        }
    }

    #[test]
    fn single_track_library() {
        let library = library(&[("a1", &["t1"])], &[]);
        let current = TrackId("t1".into());
        for mode in [
            PlaybackMode::Sequential,
            PlaybackMode::RepeatOne,
            PlaybackMode::GroupRepeat,
            PlaybackMode::Shuffle,
        ] {
            let ordering = compute_full_ordering(&library, mode, SEEDS, Some(&current));
            assert_eq!(ordering, std::slice::from_ref(&current), "mode {mode:?}");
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

        let empty = QueueState::new();
        assert_eq!(empty.next_index(), None);
        assert_eq!(empty.previous_index(), None);
    }

    #[test]
    fn recompute_queue_sets_current_index() {
        let mut st = AppState {
            library: library(ALBUMS, &[]),
            ..AppState::default()
        };
        let target = TrackId("t4".into());

        recompute_queue_on_state(&mut st, Some(&target));

        assert_eq!(st.queue.current(), Some(&target));
    }

    #[test]
    fn out_of_mode_track_prepended_to_queue() {
        let mut st = AppState {
            library: library(ALBUMS, &[]),
            playback_mode: PlaybackMode::LikedGroupShuffle,
            ..AppState::default()
        };
        let playing = TrackId("t1".into());

        recompute_queue_on_state(&mut st, Some(&playing));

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
        let window = QueueState::new().window(2);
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
    fn group_navigation_on_an_empty_queue_finds_nothing() {
        let st = AppState::default();
        assert_eq!(find_next_group_start(&st), None);
        assert_eq!(find_previous_group_start(&st), None);
    }

    /// Cached audio is only handed over once there is a playback thread to
    /// take it; otherwise the play would be marked as started and never be.
    #[test]
    fn a_cached_target_waits_for_the_playback_thread() {
        let mut st = AppState::default();
        let track_id = TrackId("t".into());
        st.queue.claim_target(track_id.clone());
        st.queue.play_target(TrackLoadMode::Play);
        st.queue.cache(track_id.clone(), &[1, 2, 3]);

        assert!(matches!(
            start_pending_play(&mut st, false),
            TargetStart::Wait
        ));
        assert!(matches!(
            start_pending_play(&mut st, true),
            TargetStart::Send(LogicToPlaybackMessage::LoadTrack { track, .. })
                if track.track_id == track_id
        ));
    }

    /// Sets up a state where `track_id` is the current target, being loaded
    /// by the returned download to be played in `mode`.
    fn state_targeting(track_id: &TrackId, mode: TrackLoadMode) -> (AppState, RequestId, Download) {
        let mut st = AppState::default();
        let request_id = st.queue.claim_target(track_id.clone());
        st.queue.play_target(mode);
        let TargetStart::Load(download) = start_pending_play(&mut st, true) else {
            panic!("expected the target to be loaded");
        };
        (st, request_id, download)
    }

    /// Ends `download` with an error, and applies that.
    fn fail(st: &mut AppState, download: &Download) -> LoadOutcome {
        download.audio.fail();
        let error = blackbird_subsonic::ClientError::SubsonicError {
            code: 70,
            message: Some("not found".into()),
        };
        apply_load_result(st, download, Err(error))
    }

    /// Completes `download`, and applies that.
    fn complete(st: &mut AppState, download: &Download) -> LoadOutcome {
        download.audio.complete();
        apply_load_result(st, download, Ok(()))
    }

    /// A WAV file holding a second of audio, and how much of it must arrive
    /// for it to be playable.
    fn wav() -> (Vec<u8>, usize) {
        let mut data = b"RIFF\0\0\0\0WAVEdata\0\0\0\0".to_vec();
        data.resize(1024 * 1024, 0);
        (data, 600 * 1024)
    }

    #[test]
    fn failed_paused_restore_clears_target_without_skipping() {
        let track_id = TrackId("gone".into());
        let paused = TrackLoadMode::Paused(Duration::from_secs(5));
        let (mut st, _, download) = state_targeting(&track_id, paused);

        let outcome = fail(&mut st, &download);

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
        let (mut st, request_id, download) = state_targeting(&track_id, TrackLoadMode::Play);

        let outcome = fail(&mut st, &download);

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
        let (mut st, _, download) = state_targeting(&track_id, TrackLoadMode::Play);
        st.queue.claim_target(TrackId("other".into()));

        let outcome = fail(&mut st, &download);

        assert!(matches!(outcome, LoadOutcome::Ignored));
    }

    #[test]
    fn successful_paused_restore_loads_paused_at_position() {
        let track_id = TrackId("restored".into());
        let paused = TrackLoadMode::Paused(Duration::from_secs(5));
        let (mut st, _, download) = state_targeting(&track_id, paused);

        let outcome = complete(&mut st, &download);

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
        let (mut st, _, download) = state_targeting(&track_id, TrackLoadMode::Play);
        st.queue.claim_target(track_id.clone());
        st.queue.play_target(TrackLoadMode::Play);
        assert!(matches!(
            start_pending_play(&mut st, true),
            TargetStart::Wait
        ));

        let outcome = complete(&mut st, &download);

        assert!(matches!(outcome, LoadOutcome::Cached(Some(_))));
        assert!(matches!(
            start_pending_play(&mut st, true),
            TargetStart::Wait
        ));
    }

    /// Nothing is played in place of a prefetched track that fails to load,
    /// nor is the failure reported.
    #[test]
    fn failed_prefetch_leaves_the_target_alone() {
        let target = TrackId("current".into());
        let mut st = AppState::default();
        let target_request = st.queue.claim_target(target.clone());
        let next = TrackId("next".into());
        let download = st.queue.begin_load(next.clone());

        let outcome = fail(&mut st, &download);

        assert!(matches!(outcome, LoadOutcome::Ignored));
        assert_eq!(st.queue.claimed_target(), Some((target, target_request)));
        assert!(!st.queue.is_loading(&next));
    }

    #[test]
    fn successful_prefetch_only_fills_the_cache() {
        let mut st = AppState::default();
        st.queue.claim_target(TrackId("current".into()));
        let next = TrackId("next".into());
        let download = st.queue.begin_load(next.clone());

        let outcome = complete(&mut st, &download);

        assert!(matches!(outcome, LoadOutcome::Cached(None)));
        assert!(st.queue.is_cached(&next));
    }

    /// A target that started while it was downloading plays what has arrived
    /// if the download then fails, rather than being cut off.
    #[test]
    fn a_failed_load_of_a_playing_target_is_reported_without_skipping() {
        let track_id = TrackId("t".into());
        let (mut st, _, download) = state_targeting(&track_id, TrackLoadMode::Play);
        let (wav, playable_len) = wav();
        download.audio.expect_len(Some(wav.len() as u64));
        assert!(download.audio.append(&wav[..playable_len]));
        assert!(start_if_target(&mut st, &track_id).is_some());
        st.queue.track_started(&track_id);

        let outcome = fail(&mut st, &download);

        assert!(matches!(outcome, LoadOutcome::Failed { skip: None, .. }));
        assert_eq!(st.queue.current_target(), Some(&track_id));
    }

    /// The target doesn't share the connection with a prefetch.
    #[test]
    fn loading_the_target_cancels_any_other_download() {
        let mut st = AppState::default();
        let prefetched = TrackId("prefetched".into());
        let prefetch = st.queue.begin_load(prefetched.clone());
        let target = TrackId("target".into());
        st.queue.claim_target(target.clone());
        st.queue.play_target(TrackLoadMode::Play);

        assert!(matches!(
            start_pending_play(&mut st, true),
            TargetStart::Load(_)
        ));

        // The prefetch can't complete any more, and how it ends is ignored.
        let outcome = complete(&mut st, &prefetch);
        assert!(matches!(outcome, LoadOutcome::Ignored));
        assert!(!prefetch.audio.is_complete());
        assert!(!st.queue.is_cached(&prefetched));
        assert!(st.queue.is_loading(&target));
    }

    #[test]
    fn the_window_is_downloaded_one_track_at_a_time_nearest_first() {
        let mut queue = queue_of(&["a", "b", "c", "d", "e", "f"], 2);
        let window = queue.window(2);
        let mut order = vec![];
        while let Some(download) = queue.begin_window_load(&window) {
            assert!(queue.begin_window_load(&window).is_none());
            download.audio.complete();
            assert!(queue.finish_load(&download));
            order.push(download.track_id);
        }
        assert_eq!(order, ids(&["c", "d", "b", "e", "a"]));
    }

    #[test]
    fn only_downloads_outside_the_window_are_cancelled() {
        let mut queue = queue_of(&["a", "b", "c", "d", "e", "f"], 0);
        let window = queue.window(1);

        queue.begin_load(TrackId("b".into()));
        queue.retain_window(&window);
        assert!(queue.is_loading(&TrackId("b".into())));

        let outside = TrackId("d".into());
        queue.begin_load(outside.clone());
        queue.retain_window(&window);
        assert!(!queue.is_loading(&outside));

        // The target is wanted wherever it is.
        queue.claim_target(outside.clone());
        queue.begin_load(outside.clone());
        queue.retain_window(&window);
        assert!(queue.is_loading(&outside));
    }

    /// The target is sent to the playback thread while the server is still
    /// sending it, and the download is abandoned once it isn't wanted.
    #[test]
    fn a_target_plays_before_its_download_completes() {
        let server = MockServer::spawn();
        let (wav, playable_len) = wav();
        server.respond_stalling("stream", "audio/wav", &wav, playable_len);
        let track_id = TrackId("t".into());
        let (st, _, download) = state_targeting(&track_id, TrackLoadMode::Play);
        let state = Arc::new(RwLock::new(st));
        let (errors_tx, errors_rx) = mpsc::channel();
        let (tasks, events, _playback_events) = TaskContext::new(
            Client::new(server.base_url(), "user", "password", "blackbird-test"),
            false,
            state.clone(),
            ErrorReporter::new(errors_tx),
        );
        let (playback_tx, playback_rx) = PlaybackThreadSendHandle::for_test();
        let loader = TrackLoader { tasks, playback_tx };

        block_on(async {
            let loading = tokio::spawn(loader.load(download));
            let message = loop {
                match playback_rx.try_recv() {
                    Ok(message) => break message,
                    Err(_) => tokio::time::sleep(Duration::from_millis(1)).await,
                }
            };
            let LogicToPlaybackMessage::LoadTrack { track, mode } = message else {
                panic!("expected a load, got {message:?}");
            };
            assert_eq!(track.track_id, track_id);
            assert_eq!(mode, TrackLoadMode::Play);
            assert!(track.audio.is_playable());
            assert!(!track.audio.is_complete());

            state.write().unwrap().queue.begin_load(TrackId("u".into()));
            loading.await.unwrap();
        });

        assert!(events.try_recv().is_err());
        assert!(errors_rx.try_recv().is_err());
    }
}

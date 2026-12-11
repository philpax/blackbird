//! The playback queue: the precomputed ordering for the current playback
//! mode, the position within it, the track being loaded, and the audio
//! cache around it.
//!
//! [`QueueState`] keeps its fields private so that the rules tying them
//! together (request ids, wraparound, the gapless next track) live here.
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use blackbird_state::TrackId;
use blackbird_subsonic::ClientResult;
use rand::{SeedableRng, rngs::StdRng, seq::SliceRandom};

use crate::{
    AppState, Logic, PlayPick, PlaybackMode,
    audio::replaygain_for_track,
    error::{LogicError, Named},
    library::Library,
    playback_thread::{
        LogicToPlaybackMessage, PlaybackThreadSendHandle, TrackLoadMode, TrackPlayback,
    },
    session::{Internal, TaskContext},
};

/// How many tracks either side of the current one have their audio kept in
/// the cache.
const CACHE_RADIUS: usize = 2;

/// The format tracks are transcoded to when transcoding is enabled.
const TRANSCODE_FORMAT: &str = "mp3";

/// Identifies a claim of the queue target, so that something acting for the
/// claim can tell whether the target has been claimed again since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RequestId(u64);

impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Which way to move between groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GroupDirection {
    Next,
    Previous,
}

/// A play of the queue target that hasn't started yet.
#[derive(Debug, Clone, Copy)]
struct PendingPlay {
    mode: TrackLoadMode,
    /// Whether the target's audio has been handed to the playback thread,
    /// which starts it shortly.
    handed_over: bool,
    since: Instant,
}

/// What to do to get the pending play of the target going; see
/// [`start_pending_play`].
#[derive(Debug)]
pub(crate) enum TargetStart {
    /// Hand the target to the playback thread with this message.
    Send(LogicToPlaybackMessage),
    /// Download the target, which has been registered as loading.
    Load(TrackId),
    /// Nothing to do: there is no pending play, or the target is already on
    /// its way.
    Wait,
}

/// A window of the queue around the current track, in playback order. The
/// queue wraps around, so a short queue can show a track on both sides.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueWindow {
    tracks: Vec<TrackId>,
    current: Option<usize>,
}

impl QueueWindow {
    /// The tracks in the window, in playback order.
    pub fn tracks(&self) -> &[TrackId] {
        &self.tracks
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&TrackId> {
        self.tracks.get(index)
    }

    /// The position of the current track within the window, or `None` if the
    /// queue is empty.
    pub fn current_index(&self) -> Option<usize> {
        self.current
    }

    /// The current track, or `None` if the queue is empty.
    pub fn current(&self) -> Option<&TrackId> {
        self.current.map(|index| &self.tracks[index])
    }
}

/// The queue's part of the [`AppState`].
pub(crate) struct QueueState {
    shuffle_seed: u64,
    group_shuffle_seed: u64,
    audio_cache: HashMap<TrackId, Arc<[u8]>>,
    /// The tracks being downloaded. A track is only ever downloaded once at a
    /// time, whoever asked for it.
    loading: HashSet<TrackId>,
    request_counter: u64,
    /// The track that should be playing, once it has loaded.
    current_target: Option<TrackId>,
    /// The request that claimed `current_target`. A gapless transition moves
    /// the target on without a new claim.
    current_target_request_id: Option<RequestId>,
    /// The play of `current_target` that is waiting for its audio, or for the
    /// playback thread to start it.
    pending_play: Option<PendingPlay>,
    /// The track staged on the playback thread for gapless playback.
    next_track_appended: Option<TrackId>,
    /// The precomputed full playback ordering for the current mode.
    ordered_tracks: Vec<TrackId>,
    /// The index of the currently playing track within `ordered_tracks`.
    current_index: usize,
}

impl Default for QueueState {
    fn default() -> Self {
        Self::new()
    }
}

impl QueueState {
    pub fn new() -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let seed = next_seed((now.as_secs() << 32) ^ (now.subsec_nanos() as u64));
        QueueState {
            shuffle_seed: seed,
            group_shuffle_seed: next_seed(seed),
            audio_cache: HashMap::new(),
            loading: HashSet::new(),
            request_counter: 0,
            current_target: None,
            current_target_request_id: None,
            pending_play: None,
            next_track_appended: None,
            ordered_tracks: vec![],
            current_index: 0,
        }
    }

    /// The full playback ordering for the current mode.
    #[cfg(test)]
    pub fn ordered_tracks(&self) -> &[TrackId] {
        &self.ordered_tracks
    }

    /// The index of the current track within the ordering.
    #[cfg(test)]
    pub fn current_index(&self) -> usize {
        self.current_index
    }

    /// The track that should be playing, once it has loaded.
    pub fn current_target(&self) -> Option<&TrackId> {
        self.current_target.as_ref()
    }

    /// The window of up to `radius` tracks either side of the current track.
    pub fn window(&self, radius: usize) -> QueueWindow {
        let len = self.ordered_tracks.len();
        if len == 0 {
            return QueueWindow::default();
        }
        let index = self.current_index.min(len - 1);
        let reach = radius.min(len - 1);
        let first = index + len - reach;
        QueueWindow {
            tracks: (0..=2 * reach)
                .map(|offset| self.ordered_tracks[(first + offset) % len].clone())
                .collect(),
            current: Some(reach),
        }
    }

    /// Replaces the ordering, for tests that need a particular queue.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_order(&mut self, tracks: Vec<TrackId>, current_index: usize) {
        self.ordered_tracks = tracks;
        self.current_index = current_index;
    }

    /// The index after the current one, wrapping around.
    fn next_index(&self) -> Option<usize> {
        let len = self.ordered_tracks.len();
        (len > 0).then(|| (self.current_index + 1) % len)
    }

    /// The index before the current one, wrapping around.
    fn previous_index(&self) -> Option<usize> {
        let len = self.ordered_tracks.len();
        (len > 0).then(|| (self.current_index + len - 1) % len)
    }

    /// The track after the current one, wrapping around.
    pub(crate) fn next_track(&self) -> Option<&TrackId> {
        self.next_index().map(|index| &self.ordered_tracks[index])
    }

    /// Moves to the track at `index` and returns it.
    fn move_to(&mut self, index: usize) -> TrackId {
        self.current_index = index;
        self.ordered_tracks[index].clone()
    }

    /// Whether advancing would wrap back to the start of the queue.
    fn advance_wraps(&self) -> bool {
        self.next_index() == Some(0)
    }

    /// Makes `track_id` the track that should be playing, and returns the
    /// request id that whatever acts for the claim must present. Nothing is
    /// played until [`Self::play_target`] asks for it.
    pub(crate) fn claim_target(&mut self, track_id: TrackId) -> RequestId {
        self.request_counter = self.request_counter.wrapping_add(1);
        let request_id = RequestId(self.request_counter);
        self.current_target = Some(track_id);
        self.current_target_request_id = Some(request_id);
        self.pending_play = None;
        request_id
    }

    /// The claimed target and the request that claimed it.
    pub(crate) fn claimed_target(&self) -> Option<(TrackId, RequestId)> {
        Some((
            self.current_target.clone()?,
            self.current_target_request_id?,
        ))
    }

    /// Whether `track_id` is still the target that `request_id` claimed.
    pub(crate) fn holds(&self, track_id: &TrackId, request_id: RequestId) -> bool {
        self.current_target.as_ref() == Some(track_id)
            && self.current_target_request_id == Some(request_id)
    }

    /// Asks for the target to be played in `mode` once its audio is
    /// available; see [`start_pending_play`].
    pub(crate) fn play_target(&mut self, mode: TrackLoadMode) {
        self.pending_play = Some(PendingPlay {
            mode,
            handed_over: false,
            since: Instant::now(),
        });
    }

    /// Whether a play is pending, i.e. one was asked for and hasn't started.
    pub(crate) fn has_pending_play(&self) -> bool {
        self.pending_play.is_some()
    }

    /// When a play the user asked for (rather than the restore of the last
    /// session's track) started waiting, if one is waiting.
    pub(crate) fn play_pending_since(&self) -> Option<Instant> {
        self.pending_play
            .filter(|pending| pending.mode == TrackLoadMode::Play)
            .map(|pending| pending.since)
    }

    /// Forgets the pending play, if any; the target stays.
    pub(crate) fn cancel_pending_play(&mut self) {
        self.pending_play = None;
    }

    /// Marks a user-requested play as pending since `since`, or nothing as
    /// pending, for tests of how frontends show it.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_play_pending_since(&mut self, since: Option<Instant>) {
        self.pending_play = since.map(|since| PendingPlay {
            mode: TrackLoadMode::Play,
            handed_over: false,
            since,
        });
    }

    /// Whether `track_id`'s audio is cached, or being downloaded.
    pub(crate) fn is_cached_or_loading(&self, track_id: &TrackId) -> bool {
        self.audio_cache.contains_key(track_id) || self.loading.contains(track_id)
    }

    /// Records that `track_id` is being downloaded, so that nothing requests
    /// it again meanwhile.
    pub(crate) fn begin_load(&mut self, track_id: TrackId) {
        self.loading.insert(track_id);
    }

    /// Forgets the gapless next track. The returned message must be sent to
    /// the playback thread, which drops the track it staged.
    #[must_use = "the playback thread must be told to drop its staged track"]
    pub(crate) fn invalidate_next(&mut self) -> LogicToPlaybackMessage {
        self.next_track_appended = None;
        LogicToPlaybackMessage::ClearQueuedNextTracks
    }

    /// Updates the queue for `track_id` having started on the playback
    /// thread.
    pub(crate) fn track_started(&mut self, track_id: &TrackId) {
        self.current_target = Some(track_id.clone());
        self.pending_play = None;
        // A gapless transition moves to the next track without going through
        // `schedule_next_track`, so the index has to catch up.
        if let Some(next) = self.next_index()
            && self.ordered_tracks[next] == *track_id
        {
            self.current_index = next;
        }
        // The staged next track has either just become the current one or
        // been dropped by the load that started this track, so the playback
        // thread has nothing staged.
        self.next_track_appended = None;
    }

    /// Rotates the seed used by `mode`'s shuffle axis, if any.
    fn bump_shuffle_seed_for_mode(&mut self, mode: PlaybackMode) {
        match mode {
            PlaybackMode::Shuffle | PlaybackMode::LikedShuffle => {
                self.shuffle_seed = next_seed(self.shuffle_seed);
            }
            PlaybackMode::GroupShuffle | PlaybackMode::LikedGroupShuffle => {
                self.group_shuffle_seed = next_seed(self.group_shuffle_seed);
            }
            PlaybackMode::Sequential | PlaybackMode::RepeatOne | PlaybackMode::GroupRepeat => {}
        }
    }

    #[cfg(test)]
    pub(crate) fn is_loading(&self, track_id: &TrackId) -> bool {
        self.loading.contains(track_id)
    }

    #[cfg(test)]
    pub(crate) fn target_request_id(&self) -> Option<RequestId> {
        self.current_target_request_id
    }

    #[cfg(test)]
    pub(crate) fn next_track_appended(&self) -> Option<&TrackId> {
        self.next_track_appended.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn set_next_track_appended(&mut self, track_id: TrackId) {
        self.next_track_appended = Some(track_id);
    }

    #[cfg(test)]
    pub(crate) fn cache(&mut self, track_id: TrackId, data: &[u8]) {
        self.audio_cache.insert(track_id, data.into());
    }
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

/// Works out how to get the target's pending play going: hand the target to
/// the playback thread if its audio is cached, or download it if it isn't
/// being downloaded already and `can_load` (i.e. there is a playback thread
/// to hand it to once it arrives). A download is registered as loading.
pub(crate) fn start_pending_play(st: &mut AppState, can_load: bool) -> TargetStart {
    let queue = &mut st.queue;
    let (Some(track_id), Some(pending)) = (&queue.current_target, &mut queue.pending_play) else {
        return TargetStart::Wait;
    };
    if pending.handed_over {
        return TargetStart::Wait;
    }
    if let Some(data) = queue.audio_cache.get(track_id) {
        pending.handed_over = true;
        let mode = pending.mode;
        tracing::debug!("Handing {track_id} to the playback thread as {mode:?}");
        return TargetStart::Send(LogicToPlaybackMessage::LoadTrack {
            track: playback_for(&st.library, track_id.clone(), data.clone()),
            mode,
        });
    }
    if !can_load || queue.loading.contains(track_id) {
        return TargetStart::Wait;
    }
    let track_id = track_id.clone();
    queue.loading.insert(track_id.clone());
    TargetStart::Load(track_id)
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
    // Forget the load either way, so that the track can be requested again.
    st.queue.loading.remove(track_id);
    let is_target = st.queue.current_target.as_ref() == Some(track_id);
    match response {
        Ok(data) => {
            st.queue.audio_cache.insert(track_id.clone(), data);
            let start = is_target.then(|| start_pending_play(st, false));
            LoadOutcome::Cached(match start {
                Some(TargetStart::Send(message)) => Some(message),
                _ => None,
            })
        }
        Err(e) => {
            let waiting = st
                .queue
                .pending_play
                .filter(|pending| is_target && !pending.handed_over);
            let (Some(pending), Some((_, request_id))) = (waiting, st.queue.claimed_target())
            else {
                tracing::debug!("Load of {track_id}, which nothing is waiting for, failed: {e}");
                return LoadOutcome::Ignored;
            };
            tracing::debug!("Load of the target {track_id} failed: {e}");
            let skip = match pending.mode {
                // A paused load is a restore of the last session's track.
                // Skipping ahead would start playing a track the user never
                // picked, so leave nothing loaded instead.
                TrackLoadMode::Paused(_) => {
                    release_target(st, track_id, request_id);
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
    if !st.queue.holds(track_id, request_id) {
        return;
    }
    st.queue.current_target = None;
    st.queue.current_target_request_id = None;
    st.queue.pending_play = None;

    // If the queue was built around the track while it wasn't in the library
    // (e.g. a stale cache), the track was prepended to the queue; rebuild the
    // queue without it.
    if st.library.has_loaded_all_tracks() && st.library.group_index_of(track_id).is_none() {
        recompute_queue_on_state(st, None);
    }
}

/// Recomputes the queue ordering on a mutable `AppState` reference.
/// Useful when the state write lock is already held (e.g. during `initial_fetch`).
///
/// The gapless next track may no longer follow the current one afterwards;
/// callers that have a playback thread must invalidate it.
pub(crate) fn recompute_queue_on_state(st: &mut AppState, current_track: Option<&TrackId>) {
    st.queue.ordered_tracks =
        compute_full_ordering(&st.library, st.playback_mode, &st.queue, current_track);

    // If the current track isn't in the ordering (e.g. switching to LikedGroupShuffle
    // from a track not in any liked group), prepend it so that the queue accurately
    // reflects what's playing. It naturally falls behind once the user advances.
    let current = current_track.or(st.current_track_and_position.as_ref().map(|t| &t.track_id));
    if let Some(tid) = current {
        if let Some(pos) = st.queue.ordered_tracks.iter().position(|t| t == tid) {
            st.queue.current_index = pos;
        } else {
            st.queue.ordered_tracks.insert(0, tid.clone());
            st.queue.current_index = 0;
        }
    } else {
        st.queue.current_index = 0;
    }

    tracing::debug!(
        "Queue recomputed: {} tracks, current_index={}",
        st.queue.ordered_tracks.len(),
        st.queue.current_index,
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
    /// Moves on from a track that ended. Repeating one track needs nothing
    /// special: its queue is that track alone, which wraps to itself.
    pub(super) fn schedule_next_track(&self) {
        let next = {
            let mut st = self.write_state();
            // If advancing would wrap the queue back to the start, reshuffle
            // so that the next pass plays a fresh order rather than replaying
            // the previous permutation verbatim. The recompute anchors on the
            // current track, leaving the index pointing at it.
            if st.queue.advance_wraps() {
                let current = st.queue.ordered_tracks.get(st.queue.current_index).cloned();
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

    pub(super) fn schedule_play_track(&self, track_id: &TrackId) {
        let can_load = self.session.playback_thread.is_some();
        let (start, clear_next) = {
            let mut st = self.write_state();
            // The library can be browsed from the cache without a server, but
            // nothing can be played; say so rather than loading forever.
            if let Some(error) = st.server_unreachable.clone() {
                drop(st);
                self.errors
                    .report(LogicError::PlaybackUnavailable { error });
                return;
            }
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

    /// The loader for this session, or `None` if there is no playback thread
    /// to load tracks for yet.
    fn track_loader(&self) -> Option<TrackLoader> {
        Some(TrackLoader {
            tasks: self.session.tasks.clone(),
            playback_tx: self.session.playback_thread.as_ref()?.send_handle(),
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
            if st.queue.ordered_tracks.is_empty() {
                return;
            }
            let window = st.queue.window(CACHE_RADIUS);
            st.queue
                .audio_cache
                .retain(|track_id, _| window.tracks().contains(track_id));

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
                st.queue.current_index,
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
            if st.queue.current_target.as_ref() != Some(&playing) {
                return;
            }
            let Some(next_id) = st.queue.next_track().cloned() else {
                return;
            };
            if st.queue.next_track_appended.as_ref() == Some(&next_id) {
                return;
            }
            let Some(data) = st.queue.audio_cache.get(&next_id).cloned() else {
                return;
            };
            st.queue.next_track_appended = Some(next_id.clone());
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
                st.queue.current_target.is_some(),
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
        {
            let mut st = self.write_state();
            let position = (pick == PlayPick::Navigate)
                .then(|| st.queue.ordered_tracks.iter().position(|t| t == track_id))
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
    queue: &QueueState,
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
            shuffle_with_seed(&mut tracks, queue.shuffle_seed);
            tracks
        }

        PlaybackMode::LikedShuffle => {
            let mut tracks: Vec<TrackId> = library
                .track_ids
                .iter()
                .filter(|tid| library.track_map.get(tid).is_some_and(|t| t.starred))
                .cloned()
                .collect();
            shuffle_with_seed(&mut tracks, queue.shuffle_seed);
            tracks
        }

        PlaybackMode::GroupShuffle => {
            // Shuffle group indices, then flatten each group's tracks in their natural order.
            let mut group_indices: Vec<usize> = (0..library.groups.len()).collect();
            shuffle_with_seed(&mut group_indices, queue.group_shuffle_seed);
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
            shuffle_with_seed(&mut group_indices, queue.group_shuffle_seed);
            group_indices
                .into_iter()
                .flat_map(|idx| library.groups[idx].tracks.iter().cloned())
                .collect()
        }
    }
}

/// Returns the group index for the track at `idx` in `ordered_tracks`, if available.
fn group_at(st: &AppState, idx: usize) -> Option<usize> {
    st.library.group_index_of(&st.queue.ordered_tracks[idx])
}

/// Scans from `from` in `direction` (+1 forward, -1 backward), wrapping around
/// `ordered_tracks`, and returns the first index whose group differs from the
/// group at `from`. Returns `None` if the entire queue is a single group.
fn scan_to_group_boundary(st: &AppState, from: usize, direction: isize) -> Option<usize> {
    let len = st.queue.ordered_tracks.len();
    if len == 0 {
        return None;
    }
    let start_group = group_at(st, from);
    for offset in 1..len {
        let idx = (from as isize + direction * offset as isize).rem_euclid(len as isize) as usize;
        if group_at(st, idx) != start_group {
            return Some(idx);
        }
    }
    None
}

/// Scans forward from `current_index` to find the first track in a different group.
/// Returns `None` if the entire queue is one group.
fn find_next_group_start(st: &AppState) -> Option<usize> {
    scan_to_group_boundary(st, st.queue.current_index, 1)
}

/// Finds the first track of the previous group relative to `current_index`.
/// If the current position is not at the start of its group, returns the start
/// of the current group. Otherwise, returns the start of the preceding group.
fn find_previous_group_start(st: &AppState) -> Option<usize> {
    let len = st.queue.ordered_tracks.len();
    let current_idx = st.queue.current_index;

    // Scan backward: the boundary is the last track of the previous group.
    // One step forward from there is the start of the current group.
    let prev_group_end = scan_to_group_boundary(st, current_idx, -1)?;
    let start_of_current = (prev_group_end + 1) % len;

    if start_of_current != current_idx {
        // Not at the start of the current group — go there.
        Some(start_of_current)
    } else {
        // Already at the start — scan backward from the previous group's last track
        // to find where that group begins.
        let prev_prev_end = scan_to_group_boundary(st, prev_group_end, -1)?;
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

fn next_seed(seed: u64) -> u64 {
    // Use murmurhash3 finalizer for strong seed progression.
    let mut x = seed.wrapping_add(0x9e3779b97f4a7c15); // Add golden ratio to avoid trivial cycles.
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51afd7ed558ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ceb9fe1a85ec53);
    x ^= x >> 33;
    x
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use blackbird_state::{Group, Track, TrackId};
    use rustc_hash::FxHashMap;
    use smol_str::SmolStr;

    use super::*;
    use crate::{Library, SortOrder, test_support};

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

        library.populate(
            track_map,
            groups,
            FxHashMap::default(),
            SortOrder::Alphabetical,
        );
        library
    }

    fn make_queue() -> QueueState {
        let mut q = QueueState::new();
        // Use fixed seeds for determinism.
        q.shuffle_seed = 42;
        q.group_shuffle_seed = 99;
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
        let ordering = compute_full_ordering(&library, PlaybackMode::Sequential, &queue, None);
        assert_eq!(ordering, library.track_ids);
    }

    #[test]
    fn repeat_one_single_track() {
        let library = make_library(5, 1);
        let queue = make_queue();
        let current = library.track_ids[2].clone();
        let ordering =
            compute_full_ordering(&library, PlaybackMode::RepeatOne, &queue, Some(&current));
        assert_eq!(ordering, vec![current]);
    }

    #[test]
    fn repeat_one_no_current_track() {
        let library = make_library(5, 1);
        let queue = make_queue();
        let ordering = compute_full_ordering(&library, PlaybackMode::RepeatOne, &queue, None);
        assert!(ordering.is_empty());
    }

    #[test]
    fn group_repeat_scoped_to_group() {
        let library = make_library(6, 2);
        let queue = make_queue();
        // Pick a track from the second group.
        let current = library.track_ids[4].clone();
        let ordering =
            compute_full_ordering(&library, PlaybackMode::GroupRepeat, &queue, Some(&current));
        // Should contain only tracks from the same group.
        let group_idx = library.group_index_of(&current).unwrap();
        assert_eq!(ordering, library.groups[group_idx].tracks);
    }

    #[test]
    fn shuffle_deterministic_with_same_seed() {
        let library = make_library(10, 2);
        let queue = make_queue();
        let ord1 = compute_full_ordering(&library, PlaybackMode::Shuffle, &queue, None);
        let ord2 = compute_full_ordering(&library, PlaybackMode::Shuffle, &queue, None);
        assert_eq!(ord1, ord2);
    }

    #[test]
    fn shuffle_contains_all_tracks() {
        let library = make_library(10, 2);
        let queue = make_queue();
        let ordering = compute_full_ordering(&library, PlaybackMode::Shuffle, &queue, None);
        assert_eq!(ordering.len(), library.track_ids.len());
        for tid in &library.track_ids {
            assert!(ordering.contains(tid));
        }
    }

    #[test]
    fn liked_shuffle_filters_to_starred() {
        let library = make_library(10, 2);
        let queue = make_queue();
        let ordering = compute_full_ordering(&library, PlaybackMode::LikedShuffle, &queue, None);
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
        let ordering = compute_full_ordering(&library, PlaybackMode::LikedShuffle, &queue, None);
        assert!(ordering.is_empty());
    }

    #[test]
    fn group_shuffle_contains_all_tracks() {
        let library = make_library(10, 3);
        let queue = make_queue();
        let ordering = compute_full_ordering(&library, PlaybackMode::GroupShuffle, &queue, None);
        assert_eq!(ordering.len(), library.track_ids.len());
        for tid in &library.track_ids {
            assert!(ordering.contains(tid));
        }
    }

    #[test]
    fn liked_group_shuffle_filters_to_starred_groups() {
        let library = make_library(10, 4);
        let queue = make_queue();
        let ordering =
            compute_full_ordering(&library, PlaybackMode::LikedGroupShuffle, &queue, None);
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
            let ordering = compute_full_ordering(&library, mode, &queue, None);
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
            let ordering = compute_full_ordering(&library, mode, &queue, Some(&current));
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
        st.queue.shuffle_seed = 42;
        st.queue.group_shuffle_seed = 99;

        let target = st.library.track_ids[3].clone();
        recompute_queue_on_state(&mut st, Some(&target));

        assert_eq!(st.queue.ordered_tracks[st.queue.current_index], target);
    }

    #[test]
    fn out_of_mode_track_prepended_to_queue() {
        let library = make_library(6, 2);
        let mut st = AppState {
            library,
            playback_mode: PlaybackMode::LikedGroupShuffle,
            ..AppState::default()
        };
        st.queue.shuffle_seed = 42;
        st.queue.group_shuffle_seed = 99;

        // Unstar all groups so LikedGroupShuffle produces an empty ordering.
        for group in &mut st.library.groups {
            Arc::make_mut(group).starred = false;
        }

        // Pretend we're playing a track that won't appear in the filtered ordering.
        let playing = st.library.track_ids[0].clone();
        recompute_queue_on_state(&mut st, Some(&playing));

        // The playing track should be prepended as the sole entry.
        assert_eq!(st.queue.ordered_tracks.len(), 1);
        assert_eq!(st.queue.ordered_tracks[0], playing);
        assert_eq!(st.queue.current_index, 0);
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
        let ord1 = compute_full_ordering(&library, PlaybackMode::Shuffle, &queue, None);
        queue.shuffle_seed = next_seed(queue.shuffle_seed);
        let ord2 = compute_full_ordering(&library, PlaybackMode::Shuffle, &queue, None);
        assert_ne!(ord1, ord2);
    }

    #[test]
    fn group_shuffle_changes_with_different_seed() {
        let library = make_library(20, 5);
        let mut queue = make_queue();
        let ord1 = compute_full_ordering(&library, PlaybackMode::GroupShuffle, &queue, None);
        queue.group_shuffle_seed = next_seed(queue.group_shuffle_seed);
        let ord2 = compute_full_ordering(&library, PlaybackMode::GroupShuffle, &queue, None);
        assert_ne!(ord1, ord2);
    }

    #[test]
    fn bump_shuffle_seed_for_mode_rotates_track_seed_for_track_shuffles() {
        for mode in [PlaybackMode::Shuffle, PlaybackMode::LikedShuffle] {
            let mut queue = make_queue();
            let track_before = queue.shuffle_seed;
            let group_before = queue.group_shuffle_seed;
            queue.bump_shuffle_seed_for_mode(mode);
            assert_ne!(queue.shuffle_seed, track_before, "mode {mode:?}");
            assert_eq!(queue.group_shuffle_seed, group_before, "mode {mode:?}");
        }
    }

    #[test]
    fn bump_shuffle_seed_for_mode_rotates_group_seed_for_group_shuffles() {
        for mode in [PlaybackMode::GroupShuffle, PlaybackMode::LikedGroupShuffle] {
            let mut queue = make_queue();
            let track_before = queue.shuffle_seed;
            let group_before = queue.group_shuffle_seed;
            queue.bump_shuffle_seed_for_mode(mode);
            assert_eq!(queue.shuffle_seed, track_before, "mode {mode:?}");
            assert_ne!(queue.group_shuffle_seed, group_before, "mode {mode:?}");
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
            let track_before = queue.shuffle_seed;
            let group_before = queue.group_shuffle_seed;
            queue.bump_shuffle_seed_for_mode(mode);
            assert_eq!(queue.shuffle_seed, track_before, "mode {mode:?}");
            assert_eq!(queue.group_shuffle_seed, group_before, "mode {mode:?}");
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
        assert!(st.queue.audio_cache.contains_key(&track_id));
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
        assert!(st.queue.audio_cache.contains_key(&next));
    }
}

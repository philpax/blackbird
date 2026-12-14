//! The queue's part of the state: the ordering, the position within it, the
//! target and its pending play, and the audio cache.
//!
//! The fields are private to this module, so that the rules tying them
//! together (request ids, wraparound, the gapless next track, and one
//! download at a time) are kept here, whatever else shares the queue module.
use std::{
    collections::HashMap,
    iter,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use blackbird_state::TrackId;

use crate::{
    PlaybackMode,
    audio_buffer::AudioBuffer,
    library::Library,
    playback_thread::{LogicToPlaybackMessage, TrackLoadMode},
};

/// Identifies a claim of the queue target, so that something acting for the
/// claim can tell whether the target has been claimed again since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RequestId(u64);

impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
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
/// [`QueueState::start_pending_play`].
#[derive(Debug)]
pub(crate) enum TargetStart {
    /// Hand the target to the playback thread with this message.
    Send(LogicToPlaybackMessage),
    /// Carry out this download of the target.
    Load(Download),
    /// Nothing to do: there is no pending play, or the target is already on
    /// its way.
    Wait,
}

/// A download of a track's audio, which fills `audio` as it arrives.
#[derive(Debug, Clone)]
pub(crate) struct Download {
    pub track_id: TrackId,
    pub audio: AudioBuffer,
}

/// The download in progress, which is cancelled when this is dropped, unless
/// it has ended.
struct ActiveDownload(Download);

impl Drop for ActiveDownload {
    fn drop(&mut self) {
        self.0.audio.cancel();
    }
}

/// The seeds the shuffle modes order the queue with. Each shuffle axis has
/// its own, so that rotating one leaves the other's order alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ShuffleSeeds {
    /// Used by the modes that shuffle tracks.
    pub tracks: u64,
    /// Used by the modes that shuffle groups.
    pub groups: u64,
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

    /// The tracks in the order their audio is wanted: the current track, then
    /// the others by their distance from it, with the upcoming one first.
    fn by_priority(&self) -> impl Iterator<Item = &TrackId> {
        self.current.into_iter().flat_map(|current| {
            let upcoming = self.tracks[current..].iter().map(Some);
            let previous = self.tracks[..current].iter().rev().map(Some);
            // The window reaches equally far either side.
            upcoming
                .zip(iter::once(None).chain(previous))
                .flat_map(|(upcoming, previous)| [upcoming, previous])
                .flatten()
        })
    }
}

/// The queue's part of the [`AppState`](crate::AppState).
pub(crate) struct QueueState {
    seeds: ShuffleSeeds,
    /// The audio of tracks that have been downloaded completely.
    audio_cache: HashMap<TrackId, AudioBuffer>,
    /// The track being downloaded. There is one at a time, so that the target
    /// doesn't share the connection with tracks that are wanted later.
    loading: Option<ActiveDownload>,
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

/// The ordering and the position within it.
impl QueueState {
    pub fn new() -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let seed = next_seed((now.as_secs() << 32) ^ (now.subsec_nanos() as u64));
        QueueState {
            seeds: ShuffleSeeds {
                tracks: seed,
                groups: next_seed(seed),
            },
            audio_cache: HashMap::new(),
            loading: None,
            request_counter: 0,
            current_target: None,
            current_target_request_id: None,
            pending_play: None,
            next_track_appended: None,
            ordered_tracks: vec![],
            current_index: 0,
        }
    }

    #[cfg(test)]
    pub fn ordered_tracks(&self) -> &[TrackId] {
        &self.ordered_tracks
    }

    pub fn current_index(&self) -> usize {
        self.current_index
    }

    pub fn len(&self) -> usize {
        self.ordered_tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ordered_tracks.is_empty()
    }

    pub fn track_at(&self, index: usize) -> Option<&TrackId> {
        self.ordered_tracks.get(index)
    }

    /// The track at the current position, if the queue isn't empty.
    pub fn current(&self) -> Option<&TrackId> {
        self.track_at(self.current_index)
    }

    pub fn position_of(&self, track_id: &TrackId) -> Option<usize> {
        self.ordered_tracks.iter().position(|t| t == track_id)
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

    /// Replaces the ordering with `tracks`, positioned at `current`. A
    /// `current` track that isn't in `tracks` (e.g. one outside a liked
    /// shuffle) is put in front of them, so that the queue reflects what is
    /// playing; it falls behind once the user advances.
    pub fn set_order_around(&mut self, mut tracks: Vec<TrackId>, current: Option<&TrackId>) {
        self.current_index = match current {
            Some(track_id) => match tracks.iter().position(|t| t == track_id) {
                Some(index) => index,
                None => {
                    tracks.insert(0, track_id.clone());
                    0
                }
            },
            None => 0,
        };
        self.ordered_tracks = tracks;
    }

    /// Replaces the ordering, for tests that need a particular queue.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_order(&mut self, tracks: Vec<TrackId>, current_index: usize) {
        self.ordered_tracks = tracks;
        self.current_index = current_index;
    }

    /// The index after the current one, wrapping around.
    pub fn next_index(&self) -> Option<usize> {
        let len = self.ordered_tracks.len();
        (len > 0).then(|| (self.current_index + 1) % len)
    }

    /// The index before the current one, wrapping around.
    pub fn previous_index(&self) -> Option<usize> {
        let len = self.ordered_tracks.len();
        (len > 0).then(|| (self.current_index + len - 1) % len)
    }

    /// The track after the current one, wrapping around.
    pub fn next_track(&self) -> Option<&TrackId> {
        self.next_index().map(|index| &self.ordered_tracks[index])
    }

    /// Moves to the track at `index` and returns it.
    pub fn move_to(&mut self, index: usize) -> TrackId {
        self.current_index = index;
        self.ordered_tracks[index].clone()
    }

    /// Whether advancing would wrap back to the start of the queue.
    pub fn advance_wraps(&self) -> bool {
        self.next_index() == Some(0)
    }

    pub fn seeds(&self) -> ShuffleSeeds {
        self.seeds
    }

    /// Rotates the seed used by `mode`'s shuffle axis, if any.
    pub fn bump_shuffle_seed_for_mode(&mut self, mode: PlaybackMode) {
        match mode {
            PlaybackMode::Shuffle | PlaybackMode::LikedShuffle => {
                self.seeds.tracks = next_seed(self.seeds.tracks);
            }
            PlaybackMode::GroupShuffle | PlaybackMode::LikedGroupShuffle => {
                self.seeds.groups = next_seed(self.seeds.groups);
            }
            PlaybackMode::Sequential | PlaybackMode::RepeatOne | PlaybackMode::GroupRepeat => {}
        }
    }
}

/// The target, and the play of it.
impl QueueState {
    /// The track that should be playing, once it has loaded.
    pub fn current_target(&self) -> Option<&TrackId> {
        self.current_target.as_ref()
    }

    /// Makes `track_id` the track that should be playing, and returns the
    /// request id that whatever acts for the claim must present. Nothing is
    /// played until [`Self::play_target`] asks for it.
    pub fn claim_target(&mut self, track_id: TrackId) -> RequestId {
        self.request_counter = self.request_counter.wrapping_add(1);
        let request_id = RequestId(self.request_counter);
        self.current_target = Some(track_id);
        self.current_target_request_id = Some(request_id);
        self.pending_play = None;
        request_id
    }

    /// The claimed target and the request that claimed it.
    #[cfg(test)]
    pub fn claimed_target(&self) -> Option<(TrackId, RequestId)> {
        Some((
            self.current_target.clone()?,
            self.current_target_request_id?,
        ))
    }

    /// Whether `track_id` is still the target that `request_id` claimed.
    pub fn holds(&self, track_id: &TrackId, request_id: RequestId) -> bool {
        self.current_target.as_ref() == Some(track_id)
            && self.current_target_request_id == Some(request_id)
    }

    /// Lets go of the target, whoever claimed it, along with its pending
    /// play.
    pub fn release(&mut self) {
        self.current_target = None;
        self.current_target_request_id = None;
        self.pending_play = None;
    }

    /// Asks for the target to be played in `mode` once its audio is
    /// available; see [`Self::start_pending_play`].
    pub fn play_target(&mut self, mode: TrackLoadMode) {
        self.pending_play = Some(PendingPlay {
            mode,
            handed_over: false,
            since: Instant::now(),
        });
    }

    /// Whether a play is pending, i.e. one was asked for and hasn't started.
    pub fn has_pending_play(&self) -> bool {
        self.pending_play.is_some()
    }

    /// When a play the user asked for (rather than the restore of the last
    /// session's track) started waiting, if one is waiting.
    pub fn play_pending_since(&self) -> Option<Instant> {
        self.pending_play
            .filter(|pending| pending.mode == TrackLoadMode::Play)
            .map(|pending| pending.since)
    }

    /// Forgets the pending play, if any; the target stays.
    pub fn cancel_pending_play(&mut self) {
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

    /// The mode of the play pending for `track_id`, and the request that
    /// claimed it, if `track_id` is the target and hasn't started yet.
    pub fn pending_play(&self, track_id: &TrackId) -> Option<(TrackLoadMode, RequestId)> {
        if self.current_target.as_ref() != Some(track_id) {
            return None;
        }
        Some((self.pending_play?.mode, self.current_target_request_id?))
    }

    /// Works out how to get the target's pending play going: hand the target
    /// to the playback thread if enough of its audio has arrived to play, or
    /// download it if it isn't being downloaded already, in place of any
    /// other download. Without a playback thread there is nothing to hand it
    /// to, so it waits.
    pub fn start_pending_play(
        &mut self,
        library: &Library,
        has_playback_thread: bool,
    ) -> TargetStart {
        let (Some(track_id), Some(pending)) = (&self.current_target, &mut self.pending_play) else {
            return TargetStart::Wait;
        };
        if pending.handed_over || !has_playback_thread {
            return TargetStart::Wait;
        }
        let loading = self.loading.as_ref().map(|active| &active.0);
        let audio = self.audio_cache.get(track_id).or_else(|| {
            loading
                .filter(|download| download.track_id == *track_id)
                .map(|download| &download.audio)
        });
        match audio {
            Some(audio) if audio.is_playable() => {
                pending.handed_over = true;
                let mode = pending.mode;
                tracing::debug!("Handing {track_id} to the playback thread as {mode:?}");
                TargetStart::Send(LogicToPlaybackMessage::LoadTrack {
                    track: super::playback_for(library, track_id.clone(), audio.clone()),
                    mode,
                })
            }
            Some(_) => TargetStart::Wait,
            None => {
                let track_id = track_id.clone();
                TargetStart::Load(self.begin_load(track_id))
            }
        }
    }

    /// Updates the queue for `track_id` having started on the playback
    /// thread.
    pub fn track_started(&mut self, track_id: &TrackId) {
        // Another track was picked while this one was on its way. The queue is
        // positioned at the pick, which is still to start.
        if self.pending_play.is_some() && self.current_target.as_ref() != Some(track_id) {
            return;
        }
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
}

/// The audio cache, downloads, and the gapless next track.
impl QueueState {
    /// Begins a download of `track_id`, in place of any other, and returns it
    /// to be carried out.
    pub fn begin_load(&mut self, track_id: TrackId) -> Download {
        let download = Download {
            track_id,
            audio: AudioBuffer::new(),
        };
        self.loading = Some(ActiveDownload(download.clone()));
        download
    }

    /// Begins a download of the track in `window` whose audio is wanted next,
    /// if nothing is being downloaded and there is one.
    pub fn begin_window_load(&mut self, window: &QueueWindow) -> Option<Download> {
        if self.loading.is_some() {
            return None;
        }
        let track_id = window
            .by_priority()
            .find(|track_id| !self.audio_cache.contains_key(track_id))?;
        Some(self.begin_load(track_id.clone()))
    }

    /// Records that `download` has ended, caching its audio if it is
    /// complete. Either way, the track can be requested again. Returns `false`
    /// if another download has taken its place, so that its outcome no longer
    /// matters.
    pub fn finish_load(&mut self, download: &Download) -> bool {
        let is_active = self
            .loading
            .as_ref()
            .is_some_and(|active| active.0.audio.is_same(&download.audio));
        if is_active {
            self.loading = None;
            if download.audio.is_complete() {
                self.audio_cache
                    .insert(download.track_id.clone(), download.audio.clone());
            }
        }
        is_active
    }

    /// Drops the cached audio of every track outside `window`, and cancels
    /// the download of one, unless it is the target.
    pub fn retain_window(&mut self, window: &QueueWindow) {
        self.audio_cache
            .retain(|track_id, _| window.tracks().contains(track_id));
        let target = self.current_target.as_ref();
        self.loading.take_if(|active| {
            let track_id = &active.0.track_id;
            !window.tracks().contains(track_id) && target != Some(track_id)
        });
    }

    /// Stages the next track for gapless playback after `playing`, returning
    /// it and its audio, if `playing` is the target, the next track's audio
    /// is cached, and it isn't staged already.
    pub fn stage_next(&mut self, playing: &TrackId) -> Option<(TrackId, AudioBuffer)> {
        if self.current_target.as_ref() != Some(playing) {
            return None;
        }
        let next_id = self.next_track()?.clone();
        if self.next_track_appended.as_ref() == Some(&next_id) {
            return None;
        }
        let audio = self.audio_cache.get(&next_id)?.clone();
        self.next_track_appended = Some(next_id.clone());
        Some((next_id, audio))
    }

    /// Forgets the gapless next track. The returned message must be sent to
    /// the playback thread, which drops the track it staged.
    #[must_use = "the playback thread must be told to drop its staged track"]
    pub fn invalidate_next(&mut self) -> LogicToPlaybackMessage {
        self.next_track_appended = None;
        LogicToPlaybackMessage::ClearQueuedNextTracks
    }

    #[cfg(test)]
    pub fn is_loading(&self, track_id: &TrackId) -> bool {
        self.loading
            .as_ref()
            .is_some_and(|active| active.0.track_id == *track_id)
    }

    #[cfg(test)]
    pub fn is_cached(&self, track_id: &TrackId) -> bool {
        self.audio_cache.contains_key(track_id)
    }

    #[cfg(test)]
    pub fn target_request_id(&self) -> Option<RequestId> {
        self.current_target_request_id
    }

    #[cfg(test)]
    pub fn next_track_appended(&self) -> Option<&TrackId> {
        self.next_track_appended.as_ref()
    }

    #[cfg(test)]
    pub fn set_next_track_appended(&mut self, track_id: TrackId) {
        self.next_track_appended = Some(track_id);
    }

    #[cfg(test)]
    pub fn cache(&mut self, track_id: TrackId, data: &[u8]) {
        self.audio_cache.insert(track_id, data.into());
    }
}

/// The seed after `seed`, mixed with the murmurhash3 finalizer so that
/// successive seeds are unrelated.
fn next_seed(seed: u64) -> u64 {
    // The golden ratio avoids trivial cycles.
    let mut x = seed.wrapping_add(0x9e3779b97f4a7c15);
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51afd7ed558ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ceb9fe1a85ec53);
    x ^= x >> 33;
    x
}

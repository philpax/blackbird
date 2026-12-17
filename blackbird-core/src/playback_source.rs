//! Custom rodio [`Source`] that owns its own current/next slots, pause
//! state, and seek requests.
//!
//! Replaces the use of [`rodio::Player`], which exposes a leaky abstraction
//! around an internal `to_clear` / `sound_count` pair that races against
//! itself when [`clear`](rodio::Player::clear) and
//! [`skip_one`](rodio::Player::skip_one) are called in rapid succession.
//! See <https://github.com/RustAudio/rodio/issues/636> — the rodio
//! maintainers explicitly direct rich playback use cases to compose
//! primitives instead.
//!
//! [`PlaybackSource`] is attached once to the audio mixer; the playback
//! thread drives it via [`PlaybackController`]. The source always emits
//! samples (silence when nothing is loaded, when paused, or while the track
//! is waiting for its download) so that the mixer never drops it.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::time::{Duration, Instant};

use blackbird_state::TrackId;
use rodio::decoder::DecoderError;
use rodio::source::SeekError;
use rodio::{ChannelCount, SampleRate, Source};

use crate::{
    audio::{AudioSettings, ReplayGainTrackInfo, db_to_linear, volume_to_amplitude},
    audio_buffer::ReadAhead,
    playback_thread::{
        PlaybackState, PlaybackToLogicMessage, PlaybackToLogicTx, TrackLoadMode, TrackPlayback,
    },
    profile::PROFILE_TARGET,
    types::TrackAndPosition,
};

/// Number of silence samples to emit per "span" when no source is active.
/// Aligned to the channel count by the consumer; chosen large enough to
/// keep `current_span_len` queries cheap, small enough that
/// `UniformSourceIterator` rebootstraps quickly when a track is loaded.
const SILENCE_SPAN_LEN: usize = 1024;

type BoxedSource = Box<dyn Source<Item = f32> + Send>;

/// A track loaded into the audio pipeline. Wraps the decoded source in a
/// [`rodio::source::TrackPosition`] so the playback thread can query
/// playback position without sampling a separate clock.
struct LoadedTrack {
    track_id: TrackId,
    inner: rodio::source::TrackPosition<BoxedSource>,
    /// How far the track's download is ahead of `inner`.
    read_ahead: ReadAhead,
}

impl LoadedTrack {
    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }

    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }

    fn position(&self) -> Duration {
        self.inner.get_pos()
    }

    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
}

/// Shared mutable state between [`PlaybackController`] (mutated from the
/// playback thread on message handling) and [`PlaybackSource`] (read /
/// advanced from the audio thread on every sample).
struct State {
    current: Option<LoadedTrack>,
    /// Gapless next slot. Promoted to `current` when `current` exhausts.
    next: Option<LoadedTrack>,
    paused: bool,
    /// Set by [`PlaybackController::seek`] and applied at the start of the
    /// next frame, or once the track has been downloaded, as finding a
    /// position can involve reading any part of it. Coalesces multiple seeks
    /// issued until then.
    seek_request: Option<Duration>,
    /// The channel that the next sample is for. Playback only switches to or
    /// from silence, and only seeks, at the start of a frame, as the channels
    /// would otherwise be swapped from there on.
    channel: u16,
    /// Whether the current frame is silent.
    silent: bool,
    /// The amplitude multiplier derived from the user-facing volume.
    /// Applied per sample.
    amplitude: f32,
    /// Channel count and sample rate to report when no source is loaded,
    /// so `UniformSourceIterator` has plausible metadata for its silence
    /// span. Updated whenever a real source becomes current.
    silence_channels: ChannelCount,
    silence_sample_rate: SampleRate,
    /// Where `TrackStarted` / `TrackEnded` / `PlaybackStateChanged` are sent
    /// for the logic. The audio thread sends here on transitions;
    /// the playback thread sends here on direct state changes.
    event_tx: PlaybackToLogicTx,
}

/// Handle for the playback thread to drive [`PlaybackSource`]. Cheap to
/// clone — wraps an `Arc`.
#[derive(Clone)]
pub struct PlaybackController {
    state: Arc<Mutex<State>>,
    replaygain: ReplayGainControl,
}

/// The rodio [`Source`] driven by [`PlaybackController`]. Add this to a
/// mixer once at startup; do not create more than one.
pub struct PlaybackSource {
    state: Arc<Mutex<State>>,
}

impl PlaybackController {
    /// Builds a controller paired with a [`PlaybackSource`]. The source
    /// is intended to be added to a mixer once; the controller can be
    /// cloned freely.
    pub fn new(
        target_channels: ChannelCount,
        target_sample_rate: SampleRate,
        audio: AudioSettings,
        event_tx: PlaybackToLogicTx,
    ) -> (Self, PlaybackSource) {
        let state = Arc::new(Mutex::new(State {
            current: None,
            next: None,
            paused: false,
            seek_request: None,
            channel: 0,
            silent: true,
            amplitude: volume_to_amplitude(audio.volume),
            silence_channels: target_channels,
            silence_sample_rate: target_sample_rate,
            event_tx,
        }));
        let replaygain =
            ReplayGainControl::new(audio.replaygain.enabled, audio.replaygain.preamp_db);
        (
            Self {
                state: state.clone(),
                replaygain,
            },
            PlaybackSource { state },
        )
    }

    /// Loads `track` and either starts it immediately or sits paused at a
    /// saved position. Drops any prior gapless next slot. Sends
    /// `TrackStarted` and `PlaybackStateChanged` so the logic layer
    /// updates its UI.
    pub fn load_track(
        &self,
        track: TrackPlayback,
        mode: TrackLoadMode,
    ) -> Result<(), DecoderError> {
        let loaded = decode_track(track, &self.replaygain)?;
        let decoded_at = Instant::now();
        let (track_id, lock_wait) = {
            let mut state = self.state.lock().unwrap();
            let lock_wait = decoded_at.elapsed();
            state.silence_channels = loaded.channels();
            state.silence_sample_rate = loaded.sample_rate();
            let track_id = loaded.track_id.clone();
            state.current = Some(loaded);
            state.next = None;
            // The rest of the previous track's frame.
            state.silent = true;
            let (new_state, seek) = match mode {
                TrackLoadMode::Play => (PlaybackState::Playing, None),
                TrackLoadMode::Paused(pos) => (PlaybackState::Paused, Some(pos)),
            };
            state.paused = new_state == PlaybackState::Paused;
            state.seek_request = seek;
            let _ = state
                .event_tx
                .send(PlaybackToLogicMessage::TrackStarted(TrackAndPosition {
                    track_id: track_id.clone(),
                    position: seek.unwrap_or_default(),
                }));
            let _ = state
                .event_tx
                .send(PlaybackToLogicMessage::PlaybackStateChanged(new_state));
            if new_state == PlaybackState::Playing {
                let _ = state
                    .event_tx
                    .send(PlaybackToLogicMessage::TrackBeganPlaying(track_id.clone()));
            }
            (track_id, lock_wait)
        };
        tracing::debug!(
            target: PROFILE_TARGET,
            track = %track_id,
            ?mode,
            ?lock_wait,
            "track loaded"
        );
        Ok(())
    }

    /// Stages `track` as the gapless next track. Replaces any previously
    /// staged next. Has no effect on the currently playing track.
    pub fn append_next(&self, track: TrackPlayback) -> Result<(), DecoderError> {
        let loaded = decode_track(track, &self.replaygain)?;
        let mut state = self.state.lock().unwrap();
        state.next = Some(loaded);
        Ok(())
    }

    /// Drops the staged gapless next track, if any.
    pub fn clear_next(&self) {
        let mut state = self.state.lock().unwrap();
        state.next = None;
    }

    /// Begins or resumes playback. Sends `PlaybackStateChanged` if
    /// the state actually changed.
    pub fn play(&self) {
        self.set_paused(false);
    }

    /// Pauses playback. Sends `PlaybackStateChanged` if the state
    /// actually changed.
    pub fn pause(&self) {
        self.set_paused(true);
    }

    /// Toggles between playing and paused. Sends
    /// `PlaybackStateChanged` if the state actually changed.
    pub fn toggle(&self) {
        let target = {
            let state = self.state.lock().unwrap();
            !state.paused
        };
        self.set_paused(target);
    }

    fn set_paused(&self, paused: bool) {
        let mut state = self.state.lock().unwrap();
        if state.paused == paused {
            return;
        }
        state.paused = paused;
        let new_state = derive_state(state.current.is_some(), paused);
        let _ = state
            .event_tx
            .send(PlaybackToLogicMessage::PlaybackStateChanged(new_state));
        if !paused && let Some(track) = &state.current {
            let _ = state
                .event_tx
                .send(PlaybackToLogicMessage::TrackBeganPlaying(
                    track.track_id.clone(),
                ));
        }
    }

    /// Stops playback and clears both the current and next slots. The
    /// position is reported as zero, as a stopped track starts again from
    /// the beginning when it is played.
    pub fn stop(&self) {
        let (track_id, event_tx) = {
            let mut state = self.state.lock().unwrap();
            let track_id = state.current.as_ref().map(|t| t.track_id.clone());
            state.current = None;
            state.next = None;
            state.paused = true;
            state.seek_request = None;
            (track_id, state.event_tx.clone())
        };
        let _ = event_tx.send(PlaybackToLogicMessage::PlaybackStateChanged(
            PlaybackState::Stopped,
        ));
        if let Some(track_id) = track_id {
            let _ = event_tx.send(PlaybackToLogicMessage::PositionChanged(TrackAndPosition {
                track_id,
                position: Duration::ZERO,
            }));
        }
    }

    /// Records a seek to be applied by the audio thread once it can be.
    pub fn seek(&self, position: Duration) {
        let mut state = self.state.lock().unwrap();
        state.seek_request = Some(position);
    }

    /// Sets the volume on the user-facing 0..=1 scale.
    pub fn set_volume(&self, volume: f32) {
        let mut state = self.state.lock().unwrap();
        state.amplitude = volume_to_amplitude(volume);
    }

    /// Enables or disables ReplayGain for both the currently playing
    /// source and any future ones.
    pub fn set_replaygain_enabled(&self, enabled: bool) {
        self.replaygain.set_enabled(enabled);
    }

    /// Sets the ReplayGain preamp in dB for both the currently playing
    /// source and any future ones.
    pub fn set_replaygain_preamp_db(&self, preamp_db: f32) {
        self.replaygain.set_preamp_db(preamp_db);
    }

    /// Snapshots the currently playing track and its position, if any. While
    /// a seek is waiting to be applied, that is the position it is to.
    pub fn current_position(&self) -> Option<TrackAndPosition> {
        let state = self.state.lock().unwrap();
        state.current.as_ref().map(|t| TrackAndPosition {
            track_id: t.track_id.clone(),
            position: state.seek_request.unwrap_or_else(|| t.position()),
        })
    }

    pub fn current_state(&self) -> PlaybackState {
        let state = self.state.lock().unwrap();
        derive_state(state.current.is_some(), state.paused)
    }
}

fn derive_state(has_current: bool, paused: bool) -> PlaybackState {
    match (has_current, paused) {
        (false, _) => PlaybackState::Stopped,
        (true, true) => PlaybackState::Paused,
        (true, false) => PlaybackState::Playing,
    }
}

impl State {
    /// Applies a pending seek if it can be, and returns whether the frame
    /// that is about to start is silent.
    fn start_frame(&mut self) -> bool {
        let Some(track) = self.current.as_mut() else {
            self.seek_request = None;
            return true;
        };
        if let Some(pos) = self.seek_request {
            if !track.read_ahead.has_ended() {
                return true;
            }
            self.seek_request = None;
            if let Err(e) = track.inner.try_seek(pos) {
                tracing::debug!("Failed to seek {} to {pos:?}: {e}", track.track_id);
            }
        }
        self.paused || !track.read_ahead.is_ready()
    }

    /// The next sample of the current track, moving on to the next track when
    /// it ends.
    fn next_sample(&mut self) -> f32 {
        loop {
            let Some(track) = self.current.as_mut() else {
                return 0.0;
            };
            if let Some(sample) = track.inner.next() {
                return sample * self.amplitude;
            }
            self.current = None;
            let Some(next) = self.next.take() else {
                let _ = self.event_tx.send(PlaybackToLogicMessage::TrackEnded);
                let _ = self
                    .event_tx
                    .send(PlaybackToLogicMessage::PlaybackStateChanged(
                        PlaybackState::Stopped,
                    ));
                return 0.0;
            };
            let track_id = next.track_id.clone();
            let position = next.position();
            self.silence_channels = next.channels();
            self.silence_sample_rate = next.sample_rate();
            self.current = Some(next);
            let _ = self
                .event_tx
                .send(PlaybackToLogicMessage::TrackStarted(TrackAndPosition {
                    track_id: track_id.clone(),
                    position,
                }));
            let _ = self
                .event_tx
                .send(PlaybackToLogicMessage::TrackBeganPlaying(track_id));
        }
    }

    fn channels(&self) -> ChannelCount {
        self.current
            .as_ref()
            .map_or(self.silence_channels, |track| track.channels())
    }
}

impl Iterator for PlaybackSource {
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let mut state = self.state.lock().unwrap();
        if state.channel == 0 {
            state.silent = state.start_frame();
        }
        let sample = if state.silent {
            0.0
        } else {
            state.next_sample()
        };
        state.channel = (state.channel + 1) % state.channels();
        Some(sample)
    }
}

impl Source for PlaybackSource {
    #[inline]
    fn current_span_len(&self) -> Option<usize> {
        let state = self.state.lock().unwrap();
        match state.current.as_ref() {
            Some(t) => t.current_span_len(),
            None => Some(silence_span(state.silence_channels)),
        }
    }

    #[inline]
    fn channels(&self) -> ChannelCount {
        self.state.lock().unwrap().channels()
    }

    #[inline]
    fn sample_rate(&self) -> SampleRate {
        let state = self.state.lock().unwrap();
        state
            .current
            .as_ref()
            .map(|t| t.sample_rate())
            .unwrap_or(state.silence_sample_rate)
    }

    #[inline]
    fn total_duration(&self) -> Option<Duration> {
        // The stream never ends: it emits silence after every track, so that
        // the mixer doesn't drop it.
        None
    }

    #[inline]
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let mut state = self.state.lock().unwrap();
        match state.current.as_mut() {
            Some(t) => t.inner.try_seek(pos),
            None => Ok(()),
        }
    }
}

/// Returns a silence span size that is a multiple of `channels` so that
/// frame alignment is preserved when the audio thread reads silence
/// before a real source is loaded.
fn silence_span(channels: ChannelCount) -> usize {
    let n = channels.get() as usize;
    let aligned = SILENCE_SPAN_LEN - (SILENCE_SPAN_LEN % n);
    aligned.max(n)
}

fn decode_track(
    track: TrackPlayback,
    control: &ReplayGainControl,
) -> Result<LoadedTrack, DecoderError> {
    let TrackPlayback {
        track_id,
        audio,
        replaygain,
    } = track;
    let (reader, read_ahead) = audio.reader();
    let bytes = audio.byte_len();
    let started_at = Instant::now();
    let decoder = rodio::decoder::DecoderBuilder::new()
        .with_byte_len(bytes)
        .with_data(reader)
        .build()?;
    tracing::debug!(
        target: PROFILE_TARGET,
        track = %track_id,
        bytes,
        elapsed = ?started_at.elapsed(),
        "track decoded"
    );
    let boxed: BoxedSource = match replaygain {
        Some(info) => Box::new(RuntimeReplayGain {
            input: decoder,
            info,
            control: control.clone(),
        }),
        None => Box::new(decoder),
    };
    let inner = boxed.track_position();
    Ok(LoadedTrack {
        track_id,
        inner,
        read_ahead,
    })
}

/// Shared, lock-free settings read per sample by every queued
/// [`RuntimeReplayGain`] source. Owned by [`PlaybackController`] and
/// updated via its `set_replaygain_*` methods.
#[derive(Clone)]
pub struct ReplayGainControl {
    enabled: Arc<AtomicBool>,
    /// Preamp as a linear factor (i.e. `10^(preamp_db / 20)`) stored as
    /// `f32::to_bits` so the atomic load is lock-free.
    preamp_linear_bits: Arc<AtomicU32>,
}

impl ReplayGainControl {
    fn new(enabled: bool, preamp_db: f32) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
            preamp_linear_bits: Arc::new(AtomicU32::new(db_to_linear(preamp_db).to_bits())),
        }
    }

    fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    fn set_preamp_db(&self, preamp_db: f32) {
        self.preamp_linear_bits
            .store(db_to_linear(preamp_db).to_bits(), Ordering::Relaxed);
    }
}

/// A rodio [`Source`] wrapper that applies `info.factor * preamp` to each
/// sample when enabled, clamped to `info.inv_peak` to avoid clipping. The
/// enabled flag and preamp value are read per sample from a shared
/// [`ReplayGainControl`] so they can be updated live from the playback
/// thread.
struct RuntimeReplayGain<I> {
    input: I,
    info: ReplayGainTrackInfo,
    control: ReplayGainControl,
}

impl<I> Iterator for RuntimeReplayGain<I>
where
    I: Source,
{
    type Item = I::Item;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let sample = self.input.next()?;
        if self.control.enabled.load(Ordering::Relaxed) {
            let preamp = f32::from_bits(self.control.preamp_linear_bits.load(Ordering::Relaxed));
            let multiplier = (self.info.factor * preamp).min(self.info.inv_peak);
            Some(sample * multiplier)
        } else {
            Some(sample)
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.input.size_hint()
    }
}

impl<I> Source for RuntimeReplayGain<I>
where
    I: Source,
{
    #[inline]
    fn current_span_len(&self) -> Option<usize> {
        self.input.current_span_len()
    }

    #[inline]
    fn channels(&self) -> ChannelCount {
        self.input.channels()
    }

    #[inline]
    fn sample_rate(&self) -> SampleRate {
        self.input.sample_rate()
    }

    #[inline]
    fn total_duration(&self) -> Option<Duration> {
        self.input.total_duration()
    }

    #[inline]
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.input.try_seek(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_buffer::AudioBuffer;
    use rodio::buffer::SamplesBuffer;
    use rodio::math::nz;

    fn ev_channel() -> PlaybackToLogicTx {
        std::sync::mpsc::channel().0
    }

    fn loaded(track_id: &str, samples: Vec<f32>, sr: u32) -> LoadedTrack {
        let sr = SampleRate::new(sr).unwrap();
        let buf = SamplesBuffer::new(nz!(1), sr, samples);
        let boxed: BoxedSource = Box::new(buf);
        LoadedTrack {
            track_id: TrackId(track_id.into()),
            inner: boxed.track_position(),
            read_ahead: AudioBuffer::from([].as_slice()).reader().1,
        }
    }

    #[test]
    fn silence_when_no_source() {
        let (_ctrl, mut src) =
            PlaybackController::new(nz!(2), nz!(48000), AudioSettings::default(), ev_channel());
        for _ in 0..10 {
            assert_eq!(src.next(), Some(0.0));
        }
    }

    #[test]
    fn pulls_from_current_then_advances_to_next() {
        let (ctrl, mut src) =
            PlaybackController::new(nz!(1), nz!(48000), AudioSettings::default(), ev_channel());
        {
            let mut state = ctrl.state.lock().unwrap();
            state.current = Some(loaded("a", vec![1.0, 2.0], 48000));
            state.next = Some(loaded("b", vec![3.0, 4.0], 48000));
        }
        assert_eq!(src.next(), Some(1.0));
        assert_eq!(src.next(), Some(2.0));
        assert_eq!(src.next(), Some(3.0));
        assert_eq!(src.next(), Some(4.0));
        assert_eq!(src.next(), Some(0.0));
        assert_eq!(src.next(), Some(0.0));
    }

    #[test]
    fn pause_emits_silence_without_advancing_inner() {
        let (ctrl, mut src) =
            PlaybackController::new(nz!(1), nz!(48000), AudioSettings::default(), ev_channel());
        {
            let mut state = ctrl.state.lock().unwrap();
            state.current = Some(loaded("a", vec![1.0, 2.0, 3.0], 48000));
        }
        ctrl.pause();
        assert_eq!(src.next(), Some(0.0));
        assert_eq!(src.next(), Some(0.0));
        ctrl.play();
        assert_eq!(src.next(), Some(1.0));
        assert_eq!(src.next(), Some(2.0));
        assert_eq!(src.next(), Some(3.0));
    }

    #[test]
    fn metadata_reflects_new_source_after_transition() {
        let (ctrl, mut src) =
            PlaybackController::new(nz!(2), nz!(48000), AudioSettings::default(), ev_channel());
        {
            let mut state = ctrl.state.lock().unwrap();
            state.current = Some(loaded("a", vec![1.0], 44100));
            state.next = Some(loaded("b", vec![2.0], 96000));
        }
        assert_eq!(src.sample_rate().get(), 44100);
        let _ = src.next();
        let _ = src.next();
        assert_eq!(src.sample_rate().get(), 96000);
    }

    #[test]
    fn clear_next_drops_staged_track() {
        let (ctrl, mut src) =
            PlaybackController::new(nz!(1), nz!(48000), AudioSettings::default(), ev_channel());
        {
            let mut state = ctrl.state.lock().unwrap();
            state.current = Some(loaded("a", vec![1.0], 48000));
            state.next = Some(loaded("b", vec![2.0], 48000));
        }
        ctrl.clear_next();
        assert_eq!(src.next(), Some(1.0));
        assert_eq!(src.next(), Some(0.0));
    }

    /// The sample rate of [`stereo_wav`].
    const WAV_RATE: u32 = 48000;

    /// A stereo WAV file of `frames` frames, whose left channel is always
    /// positive and whose right channel is the left one negated, so that each
    /// sample tells which channel it is for. Returns its samples too.
    fn stereo_wav(frames: usize) -> (Vec<u8>, Vec<f32>) {
        let samples: Vec<i16> = (0..frames)
            .map(|frame| (frame % 1000 + 1) as i16)
            .flat_map(|left| [left, -left])
            .collect();
        let data_len = samples.len() as u32 * 2;
        let mut data = vec![];
        data.extend(b"RIFF");
        data.extend((36 + data_len).to_le_bytes());
        data.extend(b"WAVEfmt ");
        data.extend(16u32.to_le_bytes());
        data.extend(1u16.to_le_bytes());
        data.extend(2u16.to_le_bytes());
        data.extend(WAV_RATE.to_le_bytes());
        data.extend((WAV_RATE * 4).to_le_bytes());
        data.extend(4u16.to_le_bytes());
        data.extend(16u16.to_le_bytes());
        data.extend(b"data");
        data.extend(data_len.to_le_bytes());
        data.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
        let samples = samples.iter().map(|s| f32::from(*s) / 32768.0).collect();
        (data, samples)
    }

    /// Loads a track from `audio`, as the playback thread does.
    fn load(ctrl: &PlaybackController, audio: &AudioBuffer, mode: TrackLoadMode) {
        let track = TrackPlayback {
            track_id: TrackId("t".into()),
            audio: audio.clone(),
            replaygain: None,
        };
        ctrl.load_track(track, mode).unwrap();
    }

    #[test]
    fn play_load_emits_track_began_playing_once() {
        let (wav, _) = stereo_wav(10);
        let (event_tx, events) = std::sync::mpsc::channel();
        let (ctrl, _src) =
            PlaybackController::new(nz!(2), nz!(48000), AudioSettings::default(), event_tx);

        load(&ctrl, &wav.as_slice().into(), TrackLoadMode::Play);
        assert!(matches!(
            events.try_iter().collect::<Vec<_>>().as_slice(),
            [PlaybackToLogicMessage::TrackStarted(started),
             PlaybackToLogicMessage::PlaybackStateChanged(PlaybackState::Playing),
             PlaybackToLogicMessage::TrackBeganPlaying(track_id)]
                if started.track_id == *track_id && *track_id == TrackId("t".into())
        ));

        ctrl.play();
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn restored_track_emits_track_began_playing_only_on_resume() {
        let (wav, _) = stereo_wav(1000);
        let (event_tx, events) = std::sync::mpsc::channel();
        let (ctrl, _src) =
            PlaybackController::new(nz!(2), nz!(48000), AudioSettings::default(), event_tx);
        let position = Duration::from_millis(5);

        load(
            &ctrl,
            &wav.as_slice().into(),
            TrackLoadMode::Paused(position),
        );
        assert!(matches!(
            events.try_iter().collect::<Vec<_>>().as_slice(),
            [PlaybackToLogicMessage::TrackStarted(started),
             PlaybackToLogicMessage::PlaybackStateChanged(PlaybackState::Paused)]
                if started.position == position
        ));

        ctrl.play();
        assert!(matches!(
            events.try_iter().collect::<Vec<_>>().as_slice(),
            [PlaybackToLogicMessage::PlaybackStateChanged(PlaybackState::Playing),
             PlaybackToLogicMessage::TrackBeganPlaying(track_id)]
                if *track_id == TrackId("t".into())
        ));
    }

    #[test]
    fn gapless_track_emits_track_began_playing_only_on_promotion() {
        let (wav, samples) = stereo_wav(10);
        let audio = wav.as_slice().into();
        let (event_tx, events) = std::sync::mpsc::channel();
        let (ctrl, mut src) =
            PlaybackController::new(nz!(2), nz!(48000), AudioSettings::default(), event_tx);
        load(&ctrl, &audio, TrackLoadMode::Play);
        events.try_iter().for_each(drop);

        let next_id = TrackId("next".into());
        ctrl.append_next(TrackPlayback {
            track_id: next_id.clone(),
            audio,
            replaygain: None,
        })
        .unwrap();
        assert!(events.try_recv().is_err());

        assert_eq!(audible(&mut src, samples.len()), samples);
        assert!(events.try_recv().is_err());
        assert_eq!(src.next(), Some(samples[0]));
        assert!(matches!(
            events.try_iter().collect::<Vec<_>>().as_slice(),
            [PlaybackToLogicMessage::TrackStarted(started),
             PlaybackToLogicMessage::TrackBeganPlaying(track_id)]
                if started.track_id == next_id && *track_id == next_id
        ));
    }

    /// Takes `len` samples from `src`, and returns those that aren't silence,
    /// checking that each is for the channel it is played on.
    fn audible(src: &mut PlaybackSource, len: usize) -> Vec<f32> {
        assert_eq!(len % 2, 0);
        src.take(len)
            .enumerate()
            .filter(|(_, sample)| *sample != 0.0)
            .inspect(|(index, sample)| assert_eq!(*sample > 0.0, index % 2 == 0))
            .map(|(_, sample)| sample)
            .collect()
    }

    /// The playback position isn't lost, nor are the channels swapped, when a
    /// track catches up with its download.
    #[test]
    fn a_track_pauses_where_its_download_is_behind() {
        let (wav, samples) = stereo_wav(500_000);
        let half = wav.len() / 2;
        let audio = AudioBuffer::new();
        audio.expect_len(Some(wav.len() as u64));
        assert!(audio.append(&wav[..half]));
        let (ctrl, mut src) =
            PlaybackController::new(nz!(2), nz!(48000), AudioSettings::default(), ev_channel());
        load(&ctrl, &audio, TrackLoadMode::Play);

        let mut played = audible(&mut src, samples.len());
        assert!(!played.is_empty());
        // It stops before it runs out, as the audio thread would otherwise
        // have to wait for the rest.
        assert!(played.len() < half / 2);
        assert!(audible(&mut src, 1000).is_empty());

        audio.append(&wav[half..]);
        audio.complete();
        played.extend(audible(&mut src, samples.len()));
        assert!(played == samples, "the samples differ");
    }

    #[test]
    fn a_seek_waits_for_the_download() {
        let (wav, samples) = stereo_wav(500_000);
        let audio = AudioBuffer::new();
        audio.expect_len(Some(wav.len() as u64));
        audio.append(&wav[..wav.len() / 2]);
        let (ctrl, mut src) =
            PlaybackController::new(nz!(2), nz!(48000), AudioSettings::default(), ev_channel());
        let position = Duration::from_secs(5);
        load(&ctrl, &audio, TrackLoadMode::Paused(position));
        ctrl.play();

        assert!(audible(&mut src, 1000).is_empty());
        // The position is where it will play from, not where it waits.
        assert_eq!(ctrl.current_position().unwrap().position, position);

        audio.append(&wav[wav.len() / 2..]);
        audio.complete();
        let start = position.as_secs() as usize * WAV_RATE as usize * 2;
        assert_eq!(audible(&mut src, 1000), samples[start..start + 1000]);
    }

    /// A track whose download fails plays what has arrived, and then ends.
    #[test]
    fn a_track_ends_where_its_download_failed() {
        let (wav, samples) = stereo_wav(500_000);
        let half = wav.len() / 2;
        let audio = AudioBuffer::new();
        audio.expect_len(Some(wav.len() as u64));
        audio.append(&wav[..half]);
        let (event_tx, events) = std::sync::mpsc::channel();
        let (ctrl, mut src) =
            PlaybackController::new(nz!(2), nz!(48000), AudioSettings::default(), event_tx);
        load(&ctrl, &audio, TrackLoadMode::Play);
        audio.fail();

        let played = audible(&mut src, samples.len());

        // All but at most the packet that the end falls in.
        assert!(played.len() > half / 2 - 10_000);
        assert!(played == samples[..played.len()], "the samples differ");
        assert!(
            events
                .try_iter()
                .any(|event| matches!(event, PlaybackToLogicMessage::TrackEnded))
        );
    }

    /// Pausing mid-frame mustn't swap the channels of what follows.
    #[test]
    fn pausing_takes_effect_between_frames() {
        let (wav, samples) = stereo_wav(1000);
        let (ctrl, mut src) =
            PlaybackController::new(nz!(2), nz!(48000), AudioSettings::default(), ev_channel());
        load(&ctrl, &wav.as_slice().into(), TrackLoadMode::Play);

        assert_eq!(src.next(), Some(samples[0]));
        ctrl.pause();
        assert_eq!(src.next(), Some(samples[1]));
        assert_eq!(src.next(), Some(0.0));
        ctrl.play();
        assert_eq!(src.next(), Some(0.0));
        assert_eq!(src.next(), Some(samples[2]));
        assert_eq!(src.next(), Some(samples[3]));
    }

    #[test]
    fn volume_scales_samples() {
        let (ctrl, mut src) =
            PlaybackController::new(nz!(1), nz!(48000), AudioSettings::default(), ev_channel());
        {
            let mut state = ctrl.state.lock().unwrap();
            state.current = Some(loaded("a", vec![1.0, 2.0], 48000));
        }
        // The volume follows a squared curve.
        ctrl.set_volume(0.5);
        assert_eq!(src.next(), Some(0.25));
        assert_eq!(src.next(), Some(0.5));
    }
}

//! The playback thread, which plays tracks on the audio device, and the
//! messages exchanged with it: requests from the logic, and the events it
//! sends back.
use std::{
    sync::mpsc::{Receiver, Sender},
    time::Duration,
};

use blackbird_state::TrackId;

use crate::{
    audio::{AudioSettings, ReplayGainTrackInfo},
    audio_buffer::AudioBuffer,
    types::TrackAndPosition,
};

#[cfg(feature = "audio")]
use crate::{playback_source::PlaybackController, profile::PROFILE_TARGET};

/// How a track starts once it is loaded into the playback thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrackLoadMode {
    /// Start playing immediately from the beginning.
    Play,
    /// Load paused and seek to the given position (session restore).
    Paused(Duration),
}

/// A track's encoded audio as sent to the playback thread.
#[derive(Debug, Clone)]
#[cfg_attr(
    not(feature = "audio"),
    allow(dead_code, reason = "only the audio pipeline reads the payload")
)]
pub(crate) struct TrackPlayback {
    pub track_id: TrackId,
    /// Playable, but possibly still being downloaded. Shared with the audio
    /// cache, as a track's audio can be tens of megabytes.
    pub audio: AudioBuffer,
    /// ReplayGain coefficients. `None` means the track has no metadata and
    /// is played back untouched (no preamp or clipping clamp applied).
    pub replaygain: Option<ReplayGainTrackInfo>,
}

/// The playback thread. Dropping it tells the thread to shut down, without
/// waiting for it to do so.
pub(crate) struct PlaybackThread {
    logic_to_playback_tx: PlaybackThreadSendHandle,
}

#[derive(Clone)]
pub(crate) struct PlaybackThreadSendHandle(Sender<LogicToPlaybackMessage>);
impl PlaybackThreadSendHandle {
    /// A handle whose messages go to the returned receiver.
    #[cfg(test)]
    pub fn for_test() -> (Self, Receiver<LogicToPlaybackMessage>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Self(tx), rx)
    }

    /// Sends a message to the playback thread.
    ///
    /// The thread shuts down when its `PlaybackThread` is dropped (e.g. when
    /// the server settings change), but tasks that were already running may
    /// still hold a handle to it; their messages no longer have anywhere to
    /// go, so they are dropped.
    pub fn send(&self, message: LogicToPlaybackMessage) {
        if self.0.send(message).is_err() {
            tracing::debug!("Dropping a message for a playback thread that has shut down");
        }
    }
}

#[derive(Debug, Clone)]
#[cfg_attr(
    not(feature = "audio"),
    allow(dead_code, reason = "only the audio pipeline reads the payloads")
)]
pub(crate) enum LogicToPlaybackMessage {
    LoadTrack {
        track: TrackPlayback,
        mode: TrackLoadMode,
    },
    /// Append a track to the gapless next slot.
    AppendNextTrack(TrackPlayback),
    /// Drop the staged gapless next track. Sent whenever the previously
    /// selected next track is no longer valid.
    ClearQueuedNextTracks,
    TogglePlayback,
    Play,
    Pause,
    StopPlayback,
    Seek(Duration),
    /// Sets the volume on the user-facing 0..=1 scale.
    SetVolume(f32),
    /// Enables or disables ReplayGain application for the currently
    /// playing source and any future ones.
    SetApplyReplayGain(bool),
    /// Adjusts the ReplayGain preamp (in dB) for the currently playing
    /// source and any future ones.
    SetReplayGainPreamp(f32),
    /// Sent during shutdown to exit the playback loop immediately. Needed
    /// because cloned `PlaybackThreadSendHandle`s in tokio tasks keep the
    /// channel open, so disconnect alone is not reliable.
    Shutdown,
}

/// Receives the playback events that [`Logic::update`](crate::Logic::update)
/// has handled.
pub type PlaybackToLogicRx = tokio::sync::broadcast::Receiver<PlaybackToLogicMessage>;
pub(crate) type PlaybackToLogicTx = Sender<PlaybackToLogicMessage>;

/// Events sent by the playback thread to the session that started it.
///
/// Sends ignore errors throughout: a send only fails once the session has
/// been replaced or dropped, when nothing is interested in its playback.
#[derive(Debug, Clone)]
pub enum PlaybackToLogicMessage {
    TrackStarted(TrackAndPosition),
    TrackBeganPlaying(TrackId),
    PlaybackStateChanged(PlaybackState),
    PositionChanged(TrackAndPosition),
    /// The track was seeked to the position. Positions reported before it
    /// are from before the seek.
    Seeked(TrackAndPosition),
    TrackEnded,
    FailedToPlayTrack(TrackId, String),
    /// The track staged for gapless playback couldn't be decoded. The
    /// current track keeps playing, and ends as if nothing had been staged.
    FailedToQueueNextTrack(TrackId, String),
    /// Audio can't be played at all: the audio device couldn't be opened, or
    /// audio support wasn't compiled in. Sent when that is discovered, and
    /// again whenever a track is loaded.
    AudioUnavailable(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Playing,
    Paused,
    Stopped,
}

impl Drop for PlaybackThread {
    fn drop(&mut self) {
        self.logic_to_playback_tx
            .send(LogicToPlaybackMessage::Shutdown);
        // The thread isn't joined: the audio device's cleanup can block while
        // buffers drain, which would stall the main thread and keep audio
        // playing. Exiting the process kills the thread and closes the audio
        // device immediately.
    }
}

impl PlaybackThread {
    /// Creates a new playback thread with the given audio settings. Playback
    /// events are sent on `playback_to_logic_tx`.
    pub fn new(audio: AudioSettings, playback_to_logic_tx: PlaybackToLogicTx) -> Self {
        Self::spawn(move |rx| run(rx, playback_to_logic_tx, audio))
    }

    /// Creates a stand-in playback thread that discards everything sent to
    /// it, so that tests don't open the audio device. Has the same signature
    /// as [`Self::new`].
    #[cfg(test)]
    pub(crate) fn for_test(
        _audio: AudioSettings,
        _playback_to_logic_tx: PlaybackToLogicTx,
    ) -> Self {
        Self::spawn(|rx| {
            while let Ok(message) = rx.recv() {
                if matches!(message, LogicToPlaybackMessage::Shutdown) {
                    break;
                }
            }
        })
    }

    fn spawn(body: impl FnOnce(Receiver<LogicToPlaybackMessage>) + Send + 'static) -> Self {
        let (logic_to_playback_tx, logic_to_playback_rx) = std::sync::mpsc::channel();
        // Detached, as `Drop` doesn't wait for the thread to finish.
        std::thread::spawn(move || body(logic_to_playback_rx));
        Self {
            logic_to_playback_tx: PlaybackThreadSendHandle(logic_to_playback_tx),
        }
    }

    pub fn send(&self, message: LogicToPlaybackMessage) {
        self.logic_to_playback_tx.send(message);
    }

    pub fn send_handle(&self) -> PlaybackThreadSendHandle {
        self.logic_to_playback_tx.clone()
    }
}

/// Keeps the playback thread alive without audio output, so that the rest of
/// the application behaves as if a playback thread exists. Every track load
/// is answered with [`PlaybackToLogicMessage::AudioUnavailable`].
fn run_unavailable(
    playback_rx: Receiver<LogicToPlaybackMessage>,
    logic_tx: PlaybackToLogicTx,
    reason: String,
) {
    tracing::error!("Audio playback is unavailable: {reason}");
    let _ = logic_tx.send(PlaybackToLogicMessage::AudioUnavailable(reason.clone()));
    while let Ok(message) = playback_rx.recv() {
        match message {
            LogicToPlaybackMessage::LoadTrack { .. } => {
                let _ = logic_tx.send(PlaybackToLogicMessage::AudioUnavailable(reason.clone()));
            }
            LogicToPlaybackMessage::Shutdown => return,
            _ => {}
        }
    }
}

#[cfg(not(feature = "audio"))]
fn run(
    playback_rx: Receiver<LogicToPlaybackMessage>,
    logic_tx: PlaybackToLogicTx,
    _audio: AudioSettings,
) {
    run_unavailable(
        playback_rx,
        logic_tx,
        "blackbird was built without audio support".to_string(),
    );
}

#[cfg(feature = "audio")]
fn run(
    playback_rx: Receiver<LogicToPlaybackMessage>,
    logic_tx: PlaybackToLogicTx,
    audio: AudioSettings,
) {
    use std::sync::mpsc::RecvTimeoutError;

    use LogicToPlaybackMessage as LTPM;
    use PlaybackToLogicMessage as PTLM;

    const POSITION_UPDATE_INTERVAL: Duration = Duration::from_millis(250);

    let mut stream_handle = match open_audio_stream() {
        Ok(handle) => handle,
        Err(e) => {
            run_unavailable(
                playback_rx,
                logic_tx,
                format!("failed to open an audio device: {e}"),
            );
            return;
        }
    };
    stream_handle.log_on_drop(false);

    let (controller, source) = PlaybackController::new(
        stream_handle.config().channel_count(),
        stream_handle.config().sample_rate(),
        audio,
        logic_tx.clone(),
    );
    stream_handle.mixer().add(source);

    let mut next_position_update = std::time::Instant::now() + POSITION_UPDATE_INTERVAL;
    // The last track loaded to play, until it is known to be audible.
    let mut inaudible: Option<(TrackId, std::time::Instant)> = None;

    loop {
        let timeout = next_position_update.saturating_duration_since(std::time::Instant::now());
        match playback_rx.recv_timeout(timeout) {
            Ok(message) => match message {
                // The logic has moved on from a track whose download was
                // cancelled, and does so itself when one fails.
                LTPM::LoadTrack { track, .. } if track.audio.is_interrupted() => {
                    tracing::debug!("Not loading {}: its download ended early", track.track_id);
                }
                LTPM::LoadTrack { track, mode } => {
                    let track_id = track.track_id.clone();
                    let audio = track.audio.clone();
                    match controller.load_track(track, mode) {
                        Ok(()) => {
                            inaudible = (mode == TrackLoadMode::Play)
                                .then(|| (track_id, std::time::Instant::now()));
                        }
                        Err(_) if audio.is_interrupted() => {
                            tracing::debug!("Not loading {track_id}: its download ended early");
                        }
                        Err(e) => {
                            controller.stop();
                            let _ = logic_tx.send(PTLM::FailedToPlayTrack(track_id, e.to_string()));
                        }
                    }
                }
                LTPM::AppendNextTrack(track) => {
                    let track_id = track.track_id.clone();
                    match controller.append_next(track) {
                        Ok(()) => tracing::debug!("Appended next track {track_id}"),
                        Err(e) => {
                            let _ = logic_tx
                                .send(PTLM::FailedToQueueNextTrack(track_id, e.to_string()));
                        }
                    }
                }
                LTPM::ClearQueuedNextTracks => controller.clear_next(),
                LTPM::TogglePlayback => controller.toggle(),
                LTPM::Play => controller.play(),
                LTPM::Pause => controller.pause(),
                LTPM::StopPlayback => controller.stop(),
                LTPM::Seek(position) => {
                    controller.seek(position);
                    if let Some(snapshot) = controller.current_position() {
                        let _ = logic_tx.send(PTLM::Seeked(TrackAndPosition {
                            track_id: snapshot.track_id,
                            position,
                        }));
                    }
                }
                LTPM::SetVolume(volume) => controller.set_volume(volume),
                LTPM::SetApplyReplayGain(enabled) => controller.set_replaygain_enabled(enabled),
                LTPM::SetReplayGainPreamp(preamp_db) => {
                    controller.set_replaygain_preamp_db(preamp_db)
                }
                LTPM::Shutdown => return,
            },
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }

        let now = std::time::Instant::now();
        if now >= next_position_update {
            next_position_update = now + POSITION_UPDATE_INTERVAL;
            if controller.current_state() == PlaybackState::Playing
                && let Some(snapshot) = controller.current_position()
            {
                if snapshot.position > Duration::ZERO
                    && let Some((track_id, loaded_at)) = inaudible.take()
                    && track_id == snapshot.track_id
                {
                    // Derived from the position, rather than timed on the
                    // audio thread, which must not block on writing a log.
                    tracing::debug!(
                        target: PROFILE_TARGET,
                        track = %track_id,
                        delay = ?loaded_at.elapsed().saturating_sub(snapshot.position),
                        "track audible"
                    );
                }
                let _ = logic_tx.send(PTLM::PositionChanged(snapshot));
            }
        }
    }
}

/// Opens the default audio device, falling back to any other device that
/// accepts the stream configuration.
#[cfg(feature = "audio")]
fn open_audio_stream() -> Result<rodio::MixerDeviceSink, rodio::DeviceSinkError> {
    use rodio::cpal::traits::HostTrait as _;

    fn error_callback(err: rodio::cpal::Error) {
        tracing::warn!("audio stream error: {err}");
    }

    // Use a fixed buffer size to avoid underruns on machines where the
    // default ALSA buffer is too small for real-time resampling.
    let buffer_size = rodio::cpal::BufferSize::Fixed(2048);

    rodio::DeviceSinkBuilder::from_default_device()
        .and_then(|builder| {
            builder
                .with_buffer_size(buffer_size)
                .with_error_callback(error_callback as fn(_))
                .open_stream()
        })
        .or_else(|original_err| {
            let devices = rodio::cpal::default_host()
                .output_devices()
                .map_err(|_| original_err)?;
            for device in devices {
                if let Ok(builder) = rodio::DeviceSinkBuilder::from_device(device)
                    && let Ok(handle) = builder
                        .with_buffer_size(buffer_size)
                        .with_error_callback(error_callback as fn(_))
                        .open_stream()
                {
                    return Ok(handle);
                }
            }
            Err(rodio::DeviceSinkError::NoDevice)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_playback_thread_without_audio_reports_every_load() {
        let (logic_tx, logic_rx) = std::sync::mpsc::channel();
        let (playback_tx, playback_rx) = std::sync::mpsc::channel();
        playback_tx
            .send(LogicToPlaybackMessage::LoadTrack {
                track: TrackPlayback {
                    track_id: TrackId("t".into()),
                    audio: AudioBuffer::new(),
                    replaygain: None,
                },
                mode: TrackLoadMode::Play,
            })
            .unwrap();
        playback_tx.send(LogicToPlaybackMessage::Shutdown).unwrap();

        run_unavailable(playback_rx, logic_tx, "no audio".to_string());

        for _ in 0..2 {
            assert!(matches!(
                logic_rx.try_recv(),
                Ok(PlaybackToLogicMessage::AudioUnavailable(reason)) if reason == "no audio"
            ));
        }
        assert!(logic_rx.try_recv().is_err());
    }
}

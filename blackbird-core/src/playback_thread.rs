use std::{
    sync::mpsc::{Receiver, Sender},
    time::Duration,
};

use blackbird_state::TrackId;

use crate::{
    app_state::TrackAndPosition,
    audio::{AudioSettings, ReplayGainTrackInfo},
};

#[cfg(feature = "audio")]
use crate::playback_source::PlaybackController;

/// How a track starts once it is loaded into the playback thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackLoadMode {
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
pub struct TrackPlayback {
    pub track_id: TrackId,
    pub data: Vec<u8>,
    /// ReplayGain coefficients. `None` means the track has no metadata and
    /// is played back untouched (no preamp or clipping clamp applied).
    pub replaygain: Option<ReplayGainTrackInfo>,
}

pub struct PlaybackThread {
    /// Wrapped in `Option` so that `Drop` can close the channel before joining
    /// the thread.
    logic_to_playback_tx: Option<PlaybackThreadSendHandle>,
    /// Kept to prevent the thread from being detached until the struct is
    /// dropped (at which point the process is exiting anyway).
    _playback_thread_handle: Option<std::thread::JoinHandle<()>>,
}

#[derive(Clone)]
pub struct PlaybackThreadSendHandle(Sender<LogicToPlaybackMessage>);
impl PlaybackThreadSendHandle {
    /// Sends a message to the playback thread.
    ///
    /// The thread shuts down when its `PlaybackThread` is dropped (e.g. when
    /// the server settings change), but tasks that were already running may
    /// still hold a handle to it; their messages no longer have anywhere to
    /// go, so they are dropped.
    pub fn send(&self, message: LogicToPlaybackMessage) {
        if self.0.send(message).is_err() {
            // The message isn't logged, as it may contain a whole track's audio.
            tracing::debug!("Dropping a message for a playback thread that has shut down");
        }
    }

    /// Creates a handle backed by a plain channel, so that tests can observe
    /// what would be sent to the playback thread without starting it.
    #[cfg(test)]
    pub(crate) fn for_test() -> (Self, Receiver<LogicToPlaybackMessage>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Self(tx), rx)
    }
}

#[derive(Debug, Clone)]
#[cfg_attr(
    not(feature = "audio"),
    allow(dead_code, reason = "only the audio pipeline reads the payloads")
)]
pub enum LogicToPlaybackMessage {
    /// Load a track with the specified mode (play or paused at position).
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
    /// Seek without debouncing. Used on scrub bar release to ensure the
    /// final position is always applied.
    SeekImmediate(Duration),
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

pub type PlaybackToLogicRx = tokio::sync::broadcast::Receiver<PlaybackToLogicMessage>;
pub(crate) type PlaybackToLogicTx = tokio::sync::broadcast::Sender<PlaybackToLogicMessage>;

/// Events broadcast by the playback thread.
///
/// Sends on the broadcast channel ignore errors throughout: a send only
/// fails when there are no receivers, and `Logic` holds one for as long as
/// it exists, so that only happens during shutdown.
#[derive(Debug, Clone)]
pub enum PlaybackToLogicMessage {
    TrackStarted(TrackAndPosition),
    PlaybackStateChanged(PlaybackState),
    PositionChanged(TrackAndPosition),
    TrackEnded,
    FailedToPlayTrack(TrackId, String),
    /// The track staged for gapless playback couldn't be decoded. The
    /// current track keeps playing, and ends as if nothing had been staged.
    FailedToQueueNextTrack(TrackId, String),
    /// Audio can't be played at all: the audio device couldn't be opened, or
    /// audio support wasn't compiled in. Sent when that is discovered, and
    /// again whenever a track is loaded.
    PlaybackUnavailable(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Playing,
    Paused,
    Stopped,
}

impl Drop for PlaybackThread {
    fn drop(&mut self) {
        // Send an explicit shutdown message. We can't rely on channel disconnect
        // because cloned PlaybackThreadSendHandles in tokio tasks keep the
        // channel open until those tasks complete.
        if let Some(tx) = self.logic_to_playback_tx.take() {
            tx.send(LogicToPlaybackMessage::Shutdown);
        }
        // Don't join — the underlying audio device cleanup can block while
        // buffers drain, which stalls the main thread and keeps audio
        // playing. The process exit will kill the thread and close audio
        // devices immediately.
    }
}

impl PlaybackThread {
    /// Creates a new playback thread with the given audio settings. Playback
    /// events are broadcast on `playback_to_logic_tx`.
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
        let playback_thread_handle = std::thread::spawn(move || body(logic_to_playback_rx));
        Self {
            logic_to_playback_tx: Some(PlaybackThreadSendHandle(logic_to_playback_tx)),
            _playback_thread_handle: Some(playback_thread_handle),
        }
    }

    pub fn send(&self, message: LogicToPlaybackMessage) {
        if let Some(tx) = &self.logic_to_playback_tx {
            tx.send(message);
        }
    }

    pub fn send_handle(&self) -> PlaybackThreadSendHandle {
        self.logic_to_playback_tx
            .clone()
            .expect("playback thread is alive")
    }
}

/// Keeps the playback thread alive without audio output, so that the rest of
/// the application behaves as if a playback thread exists. Every track load
/// is answered with [`PlaybackToLogicMessage::PlaybackUnavailable`].
fn run_unavailable(
    playback_rx: Receiver<LogicToPlaybackMessage>,
    logic_tx: PlaybackToLogicTx,
    reason: String,
) {
    tracing::error!("Audio playback is unavailable: {reason}");
    let _ = logic_tx.send(PlaybackToLogicMessage::PlaybackUnavailable(reason.clone()));
    while let Ok(message) = playback_rx.recv() {
        match message {
            LogicToPlaybackMessage::LoadTrack { .. } => {
                let _ = logic_tx.send(PlaybackToLogicMessage::PlaybackUnavailable(reason.clone()));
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

    const SEEK_DEBOUNCE_DURATION: Duration = Duration::from_millis(250);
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

    // `None` so that the first seek is never debounced.
    let mut last_seek_time: Option<std::time::Instant> = None;
    let mut next_position_update = std::time::Instant::now() + POSITION_UPDATE_INTERVAL;

    let seek = |position: Duration| {
        controller.seek(position);
        if let Some(snapshot) = controller.current_position() {
            let _ = logic_tx.send(PTLM::PositionChanged(TrackAndPosition {
                track_id: snapshot.track_id,
                position,
            }));
        }
    };

    loop {
        let timeout = next_position_update.saturating_duration_since(std::time::Instant::now());
        match playback_rx.recv_timeout(timeout) {
            Ok(message) => match message {
                LTPM::LoadTrack { track, mode } => {
                    let track_id = track.track_id.clone();
                    if let Err(e) = controller.load_track(track, mode) {
                        controller.stop();
                        let _ = logic_tx.send(PTLM::FailedToPlayTrack(track_id, e.to_string()));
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
                    let now = std::time::Instant::now();
                    if last_seek_time
                        .is_none_or(|last| now.duration_since(last) >= SEEK_DEBOUNCE_DURATION)
                    {
                        last_seek_time = Some(now);
                        seek(position);
                    }
                }
                LTPM::SeekImmediate(position) => {
                    last_seek_time = Some(std::time::Instant::now());
                    seek(position);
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
    fn sending_to_a_shut_down_playback_thread_drops_the_message() {
        let (handle, receiver) = PlaybackThreadSendHandle::for_test();
        // The playback thread owns the receiver, and drops it when it exits.
        drop(receiver);
        handle.send(LogicToPlaybackMessage::ClearQueuedNextTracks);
    }

    #[test]
    fn a_playback_thread_without_audio_reports_every_load() {
        let (logic_tx, mut logic_rx) = tokio::sync::broadcast::channel(16);
        let (playback_tx, playback_rx) = std::sync::mpsc::channel();
        playback_tx
            .send(LogicToPlaybackMessage::LoadTrack {
                track: TrackPlayback {
                    track_id: TrackId("t".into()),
                    data: vec![],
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
                Ok(PlaybackToLogicMessage::PlaybackUnavailable(reason)) if reason == "no audio"
            ));
        }
        assert!(logic_rx.try_recv().is_err());
    }
}

//! The system media controls of Windows (SMTC) and macOS, through
//! `souvlaki`.
//!
//! It takes only the title, artist, album, and duration. It could take the
//! cover too, but has no way of removing one again, which would leave a track
//! without a cover showing the last track's.

use std::time::Duration;

use souvlaki::{
    MediaControlEvent, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig, SeekDirection,
};

#[cfg(target_os = "windows")]
use super::hidden_window::create_hidden_window;
use crate::{Command, Config, Error, Metadata, OnCommand, PlaybackStatus, PositionChange};

/// How far a seek that doesn't say how far goes.
const SEEK_STEP: Duration = Duration::from_secs(5);

pub(crate) struct MediaControls {
    controls: souvlaki::MediaControls,
    status: PlaybackStatus,
    position: Duration,
}

impl MediaControls {
    pub fn new(config: Config, on_command: OnCommand) -> Result<Self, Error> {
        // SMTC needs a window to attach to, and doesn't support those of
        // consoles.
        #[cfg(target_os = "windows")]
        let hwnd = create_hidden_window();
        #[cfg(not(target_os = "windows"))]
        let hwnd = None;
        let mut controls = souvlaki::MediaControls::new(PlatformConfig {
            dbus_name: config.name,
            display_name: config.display_name,
            hwnd,
        })
        .map_err(error)?;
        controls
            .attach(move |event| match command(&event) {
                Some(command) => on_command(command),
                None => tracing::debug!("Unhandled media control event: {event:?}"),
            })
            .map_err(error)?;
        Ok(Self {
            controls,
            status: PlaybackStatus::Stopped,
            position: Duration::ZERO,
        })
    }

    pub fn set_metadata(&mut self, metadata: Option<Metadata>) {
        let metadata = metadata.unwrap_or_default();
        // A missing field is given as empty, as souvlaki keeps the last
        // track's otherwise.
        let result = self.controls.set_metadata(MediaMetadata {
            title: Some(metadata.title.as_deref().unwrap_or_default()),
            artist: Some(metadata.artist.as_deref().unwrap_or_default()),
            album: Some(metadata.album.as_deref().unwrap_or_default()),
            duration: metadata.duration,
            cover_url: None,
        });
        log_failure(result);
    }

    pub fn set_status(&mut self, status: PlaybackStatus) {
        self.status = status;
        self.update_playback();
    }

    pub fn set_position(&mut self, position: Duration, _change: PositionChange) {
        self.position = position;
        self.update_playback();
    }

    fn update_playback(&mut self) {
        let progress = Some(MediaPosition(self.position));
        let result = self.controls.set_playback(match self.status {
            PlaybackStatus::Playing => MediaPlayback::Playing { progress },
            PlaybackStatus::Paused => MediaPlayback::Paused { progress },
            PlaybackStatus::Stopped => MediaPlayback::Stopped,
        });
        log_failure(result);
    }
}

fn command(event: &MediaControlEvent) -> Option<Command> {
    let seek = |direction: &SeekDirection, by| match direction {
        SeekDirection::Forward => Command::SeekForward(by),
        SeekDirection::Backward => Command::SeekBackward(by),
    };
    Some(match event {
        MediaControlEvent::Play => Command::Play,
        MediaControlEvent::Pause => Command::Pause,
        MediaControlEvent::Toggle => Command::PlayPause,
        MediaControlEvent::Next => Command::Next,
        MediaControlEvent::Previous => Command::Previous,
        MediaControlEvent::Stop => Command::Stop,
        MediaControlEvent::Seek(direction) => seek(direction, SEEK_STEP),
        MediaControlEvent::SeekBy(direction, by) => seek(direction, *by),
        MediaControlEvent::SetPosition(position) => Command::SeekTo(position.0),
        _ => return None,
    })
}

// souvlaki's error type differs by platform, and isn't an `Error` on all of
// them.
fn error(error: souvlaki::Error) -> Error {
    Error(format!("{error:?}").into())
}

fn log_failure(result: Result<(), souvlaki::Error>) {
    if let Err(e) = result {
        tracing::warn!("failed to update the media controls: {e:?}");
    }
}

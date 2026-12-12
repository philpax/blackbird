//! Media controls (MPRIS on Linux, SMTC on Windows) for global playback keys
//! and the system's now-playing display.
//!
//! The controls forward media keys to [`Logic`] as transport requests and
//! mirror playback events back to the system. Windows SMTC needs a window to
//! attach to; [`Controls::new`] creates a hidden one for frontends that have
//! no native window of their own, while [`Controls::with_hwnd`] attaches to an
//! existing window.
use blackbird_core::{
    Logic, LogicRequestHandle, LogicRequestMessage, PlaybackState, PlaybackToLogicMessage,
    PlaybackToLogicRx, TrackDisplayDetails,
};
use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, PlatformConfig, SeekDirection,
};

use crate::SEEK_STEP_SECS;

pub struct Controls {
    controls: MediaControls,
    playback_to_logic_rx: PlaybackToLogicRx,
    /// The last playback state reported, which a position change is
    /// reported under: a seek while paused stays paused.
    state: PlaybackState,
}

impl Controls {
    /// Creates the controls for a frontend without a native window. On
    /// Windows this creates a hidden window for SMTC to attach to, as console
    /// windows don't support SMTC.
    pub fn new(
        playback_to_logic_rx: PlaybackToLogicRx,
        logic_request: LogicRequestHandle,
    ) -> Result<Self, souvlaki::Error> {
        #[cfg(target_os = "windows")]
        let hwnd = create_hidden_window();
        #[cfg(not(target_os = "windows"))]
        let hwnd = None;
        Self::with_hwnd(hwnd, playback_to_logic_rx, logic_request)
    }

    /// Creates the controls attached to the window `hwnd`, which SMTC requires
    /// on Windows and other platforms ignore.
    pub fn with_hwnd(
        hwnd: Option<*mut std::ffi::c_void>,
        playback_to_logic_rx: PlaybackToLogicRx,
        logic_request: LogicRequestHandle,
    ) -> Result<Self, souvlaki::Error> {
        let mut controls = MediaControls::new(PlatformConfig {
            dbus_name: "blackbird",
            display_name: "Blackbird Music Player",
            hwnd,
        })?;

        controls.attach(move |event: MediaControlEvent| match event {
            MediaControlEvent::Play => {
                logic_request.send(LogicRequestMessage::PlayCurrent);
            }
            MediaControlEvent::Pause => {
                logic_request.send(LogicRequestMessage::PauseCurrent);
            }
            MediaControlEvent::Toggle => {
                logic_request.send(LogicRequestMessage::ToggleCurrent);
            }
            MediaControlEvent::Next => {
                logic_request.send(LogicRequestMessage::Next);
            }
            MediaControlEvent::Previous => {
                logic_request.send(LogicRequestMessage::Previous);
            }
            MediaControlEvent::Stop => {
                logic_request.send(LogicRequestMessage::StopCurrent);
            }
            MediaControlEvent::Seek(direction) => {
                logic_request.send(LogicRequestMessage::SeekBy {
                    seconds: SEEK_STEP_SECS * seek_direction_to_sign(direction),
                });
            }
            MediaControlEvent::SeekBy(direction, duration) => {
                logic_request.send(LogicRequestMessage::SeekBy {
                    seconds: duration.as_secs().cast_signed() * seek_direction_to_sign(direction),
                });
            }
            MediaControlEvent::SetPosition(position) => {
                logic_request.send(LogicRequestMessage::Seek(position.0));
            }
            _ => {
                tracing::debug!("Unhandled media control event: {:?}", event);
            }
        })?;

        Ok(Self {
            controls,
            playback_to_logic_rx,
            state: PlaybackState::Stopped,
        })
    }

    /// Updates the controls from the playback events since the last call,
    /// looking tracks up in `logic`'s library.
    pub fn update(&mut self, logic: &Logic) {
        while let Ok(event) = self.playback_to_logic_rx.try_recv() {
            let result = match event {
                PlaybackToLogicMessage::TrackStarted(track_and_position) => {
                    let display_details = TrackDisplayDetails::from_track_and_position(
                        &track_and_position,
                        &logic.library(),
                    );
                    if let Some(display_details) = display_details {
                        self.controls.set_metadata(MediaMetadata {
                            title: Some(&display_details.track_title),
                            artist: Some(&display_details.album_artist),
                            album: Some(&display_details.album_name),
                            duration: Some(display_details.track_duration),
                            ..Default::default()
                        })
                    } else {
                        Ok(())
                    }
                }
                PlaybackToLogicMessage::PlaybackStateChanged(state) => {
                    self.state = state;
                    if state == PlaybackState::Stopped
                        && let Err(e) = self.controls.set_metadata(MediaMetadata::default())
                    {
                        tracing::warn!("failed to clear the media controls' metadata: {e:?}");
                    }
                    self.controls.set_playback(playback(state, None))
                }
                PlaybackToLogicMessage::PositionChanged(track_and_position) => {
                    self.controls.set_playback(playback(
                        self.state,
                        Some(souvlaki::MediaPosition(track_and_position.position)),
                    ))
                }
                PlaybackToLogicMessage::TrackEnded
                | PlaybackToLogicMessage::FailedToPlayTrack(..)
                | PlaybackToLogicMessage::FailedToQueueNextTrack(..)
                | PlaybackToLogicMessage::AudioUnavailable(..) => {
                    // The state change that follows these is reported.
                    Ok(())
                }
            };
            if let Err(e) = result {
                tracing::warn!("failed to update the media controls: {e:?}");
            }
        }
    }
}

/// The system's playback status for `state`, at `progress` into the track.
/// The system has no position while stopped.
fn playback(state: PlaybackState, progress: Option<souvlaki::MediaPosition>) -> MediaPlayback {
    match state {
        PlaybackState::Playing => MediaPlayback::Playing { progress },
        PlaybackState::Paused => MediaPlayback::Paused { progress },
        PlaybackState::Stopped => MediaPlayback::Stopped,
    }
}

fn seek_direction_to_sign(direction: SeekDirection) -> i64 {
    if direction == SeekDirection::Forward {
        1
    } else {
        -1
    }
}

/// Creates a hidden Win32 window to act as a proxy for SMTC media controls.
#[cfg(target_os = "windows")]
fn create_hidden_window() -> Option<*mut std::ffi::c_void> {
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW,
        WS_OVERLAPPEDWINDOW,
    };
    use windows::core::w;

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let hinstance = HINSTANCE(instance.0);
        let class_name = w!("BlackbirdMediaHidden");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class_name,
            w!("Blackbird"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
        .ok()?;

        Some(hwnd.0)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use souvlaki::MediaPosition;

    use super::*;

    /// A seek reports the position under the last state, so seeking while
    /// paused doesn't tell the system that playback resumed.
    #[test]
    fn a_position_is_reported_under_the_playback_state() {
        let position = Some(MediaPosition(Duration::from_secs(3)));
        assert!(matches!(
            playback(PlaybackState::Paused, position),
            MediaPlayback::Paused { progress: Some(_) }
        ));
        assert!(matches!(
            playback(PlaybackState::Playing, position),
            MediaPlayback::Playing { progress: Some(_) }
        ));
        assert!(matches!(
            playback(PlaybackState::Stopped, position),
            MediaPlayback::Stopped
        ));
    }
}

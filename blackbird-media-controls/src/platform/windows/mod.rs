//! The system media transport controls (SMTC): the media overlay and the
//! media keys.
//!
//! A thread of its own holds the controls, and the window they are attached
//! to. The application's updates reach it through a channel, and a message
//! posted to the thread wakes it up to receive them, as it otherwise waits
//! for the window's messages. It also reads the cover files, so neither they
//! nor the system hold the application up.
//!
//! What to tell the system is decided by the [`Plan`].

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender, SyncSender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Media::{
        MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
        SystemMediaTransportControls, SystemMediaTransportControlsButton as Button,
        SystemMediaTransportControlsButtonPressedEventArgs,
        SystemMediaTransportControlsTimelineProperties,
    },
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference},
    Win32::{
        Foundation::{LPARAM, WPARAM},
        System::{Threading::GetCurrentThreadId, WinRT::ISystemMediaTransportControlsInterop},
        UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, WM_APP},
    },
    core::{Error as WindowsError, HSTRING, Ref, Result as WindowsResult, factory},
};

use self::{
    plan::{Plan, Timeline, Update},
    window::HiddenWindow,
};
use crate::{Command, Config, Error, Metadata, OnCommand, PlaybackStatus, PositionChange};

pub(super) mod plan;
mod window;

/// How far the fast-forward and rewind buttons go.
const SEEK_STEP: Duration = Duration::from_secs(5);

/// How long the application waits for the system to accept the controls, and
/// goes without them after.
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the application waits for the controls to be removed when it
/// drops them.
const STOP_TIMEOUT: Duration = Duration::from_secs(1);

/// The message that wakes the thread up to receive updates.
const WAKE: u32 = WM_APP;

pub(crate) struct MediaControls {
    /// `None` only while being dropped. Closing the channel ends the thread.
    updates: Option<Sender<Update>>,
    thread_id: u32,
    /// Closed when the thread has ended.
    ended: Receiver<()>,
}

impl MediaControls {
    pub fn new(config: Config, on_command: OnCommand) -> Result<Self, Error> {
        let (updates, updates_rx) = mpsc::channel();
        let (started_tx, started) = mpsc::sync_channel(1);
        let (ended_tx, ended) = mpsc::channel();
        thread::Builder::new()
            .name("media-controls".to_owned())
            .spawn(move || {
                run(&config, on_command, &updates_rx, &started_tx);
                drop(ended_tx);
            })
            .map_err(|e| Error(e.into()))?;
        let thread_id = started
            .recv_timeout(START_TIMEOUT)
            .map_err(|_| Error("the system didn't answer".into()))?
            .map_err(|e| Error(e.into()))?;
        Ok(Self {
            updates: Some(updates),
            thread_id,
            ended,
        })
    }

    pub fn set_metadata(&mut self, metadata: Option<Metadata>) {
        self.send(Update::Metadata(metadata.map(Box::new)));
    }

    pub fn set_status(&mut self, status: PlaybackStatus) {
        self.send(Update::Status(status));
    }

    pub fn set_position(&mut self, position: Duration, change: PositionChange) {
        self.send(Update::Position(position, change));
    }

    fn send(&self, update: Update) {
        let sent = self.updates.as_ref().map(|updates| updates.send(update));
        // The thread only ends early if it panicked.
        if !matches!(sent, Some(Ok(()))) {
            tracing::debug!("The media controls have stopped");
            return;
        }
        self.wake();
    }

    fn wake(&self) {
        // SAFETY: the message has no pointers in it.
        let posted = unsafe { PostThreadMessageW(self.thread_id, WAKE, WPARAM(0), LPARAM(0)) };
        if let Err(e) = posted {
            tracing::debug!("failed to wake the media controls: {e}");
        }
    }
}

impl Drop for MediaControls {
    fn drop(&mut self) {
        self.updates = None;
        self.wake();
        // Exiting before the controls are removed would leave them to the
        // system to clean up. It returns when the thread closes the channel.
        let _ = self.ended.recv_timeout(STOP_TIMEOUT);
    }
}

/// Holds the controls until the application closes `updates`. Reports its
/// thread's id once the controls are ready, or why they aren't.
fn run(
    config: &Config,
    on_command: OnCommand,
    updates: &Receiver<Update>,
    started: &SyncSender<WindowsResult<u32>>,
) {
    // The window comes first, as creating it gives the thread the message
    // queue that it is woken up through.
    let created = HiddenWindow::new(config.display_name).and_then(|window| {
        let controls = Attached::new(&window, on_command)?;
        Ok((window, controls))
    });
    // The controls are declared after the window, so they are dropped first.
    let (_window, controls) = match created {
        Ok(created) => created,
        Err(e) => {
            // The application may have given up waiting.
            let _ = started.send(Err(e));
            return;
        }
    };
    // SAFETY: this has no requirements.
    let thread_id = unsafe { GetCurrentThreadId() };
    if started.send(Ok(thread_id)).is_err() {
        return;
    }

    let mut worker = Worker {
        controls,
        plan: Plan::new(Instant::now()),
        thumbnail: None,
    };
    let mut message = MSG::default();
    while worker.update(updates) {
        // SAFETY: `message` is valid for the call to write to.
        let received = unsafe { GetMessageW(&mut message, None, 0, 0) };
        // It is negative for an error, and zero for a request to quit.
        if received.0 <= 0 {
            return;
        }
        // A message to the thread itself has no window to go to. The only
        // one is `WAKE`, which has served its purpose.
        if !message.hwnd.is_invalid() {
            // SAFETY: the message was just received.
            unsafe { DispatchMessageW(&message) };
        }
    }
}

struct Worker {
    controls: Attached,
    plan: Plan,
    /// The last cover that was read, and its file.
    thumbnail: Option<(PathBuf, RandomAccessStreamReference)>,
}

impl Worker {
    /// Brings the system up to date with the updates that have arrived.
    /// Returns `false` once the application has closed the channel.
    fn update(&mut self, updates: &Receiver<Update>) -> bool {
        loop {
            loop {
                match updates.try_recv() {
                    Ok(update) => self.plan.apply(update, Instant::now()),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return false,
                }
            }
            if let Err(e) = self.tell_system() {
                tracing::warn!("failed to update the media controls: {e}");
            }
            // The text is shown before the cover is read. More updates may
            // arrive in the meantime, so they are looked at before it is
            // shown.
            let Some(cover) = self.plan.cover_to_read() else {
                return true;
            };
            let read = read_cover(&cover)
                .map_err(|e| tracing::warn!("failed to read the cover {}: {e}", cover.display()))
                .ok();
            let successfully = read.is_some();
            self.thumbnail = read.map(|thumbnail| (cover.clone(), thumbnail));
            self.plan.cover_was_read(cover, successfully);
        }
    }

    fn tell_system(&mut self) -> WindowsResult<()> {
        let changes = self.plan.take_changes(Instant::now());
        if changes.display {
            let thumbnail = self
                .thumbnail
                .as_ref()
                .filter(|(cover, _)| self.plan.cover() == Some(cover))
                .map(|(_, thumbnail)| thumbnail);
            self.controls.display(self.plan.metadata(), thumbnail)?;
        }
        if let Some(status) = changes.status {
            self.controls.set_status(status)?;
        }
        if let Some(timeline) = changes.timeline {
            self.controls.set_timeline(timeline)?;
        }
        Ok(())
    }
}

/// Reads an image file into memory, for the system to read it from there.
fn read_cover(path: &Path) -> Result<RandomAccessStreamReference, Error> {
    let bytes = fs::read(path).map_err(|e| Error(e.into()))?;
    let stream = || {
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream.GetOutputStreamAt(0)?)?;
        writer.WriteBytes(&bytes)?;
        writer.StoreAsync()?.join()?;
        // Closing the writer would close the stream with it.
        writer.DetachStream()?;
        RandomAccessStreamReference::CreateFromStream(&stream)
    };
    stream().map_err(|e: WindowsError| Error(e.into()))
}

/// The system's controls for a window, handling their events.
struct Attached {
    controls: SystemMediaTransportControls,
    button_pressed: i64,
    position_change_requested: i64,
}

impl Attached {
    fn new(window: &HiddenWindow, on_command: OnCommand) -> WindowsResult<Self> {
        let interop =
            factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
        // SAFETY: the window exists for as long as it is borrowed.
        let controls: SystemMediaTransportControls =
            unsafe { interop.GetForWindow(window.handle()) }?;

        // Both handlers are called on threads of the system's.
        let on_command = Arc::new(on_command);
        let on_button = on_command.clone();
        let button_pressed = controls.ButtonPressed(&TypedEventHandler::new(
            move |_, event: Ref<'_, SystemMediaTransportControlsButtonPressedEventArgs>| {
                if let Some(command) = command(event.ok()?.Button()?) {
                    on_button(command);
                }
                Ok(())
            },
        ))?;
        let position_change_requested =
            controls.PlaybackPositionChangeRequested(&TypedEventHandler::new(
                move |_, event: Ref<'_, PlaybackPositionChangeRequestedEventArgs>| {
                    if let Some(position) = duration(event.ok()?.RequestedPlaybackPosition()?) {
                        on_command(Command::SeekTo(position));
                    }
                    Ok(())
                },
            ))?;
        // From here on, failing removes the handlers again.
        let attached = Self {
            controls,
            button_pressed,
            position_change_requested,
        };
        attached.enable()?;
        Ok(attached)
    }

    /// Enables the buttons that [`command`] has a command for. The others
    /// are disabled unless enabled.
    fn enable(&self) -> WindowsResult<()> {
        self.controls.SetIsPlayEnabled(true)?;
        self.controls.SetIsPauseEnabled(true)?;
        self.controls.SetIsStopEnabled(true)?;
        self.controls.SetIsNextEnabled(true)?;
        self.controls.SetIsPreviousEnabled(true)?;
        self.controls.SetIsFastForwardEnabled(true)?;
        self.controls.SetIsRewindEnabled(true)?;
        self.controls.SetIsEnabled(true)
    }

    /// Replaces everything that is displayed.
    fn display(
        &self,
        metadata: Option<&Metadata>,
        thumbnail: Option<&RandomAccessStreamReference>,
    ) -> WindowsResult<()> {
        let updater = self.controls.DisplayUpdater()?;
        updater.ClearAll()?;
        if let Some(metadata) = metadata {
            // The type is cleared too, and the music properties are only
            // there for music.
            updater.SetType(MediaPlaybackType::Music)?;
            let music = updater.MusicProperties()?;
            let text = |text: &Option<String>| HSTRING::from(text.as_deref().unwrap_or_default());
            music.SetTitle(&text(&metadata.title))?;
            music.SetArtist(&text(&metadata.artist))?;
            music.SetAlbumTitle(&text(&metadata.album))?;
            music.SetAlbumArtist(&text(&metadata.album_artist))?;
            updater.SetThumbnail(thumbnail)?;
        }
        updater.Update()
    }

    fn set_status(&self, status: PlaybackStatus) -> WindowsResult<()> {
        self.controls.SetPlaybackStatus(match status {
            PlaybackStatus::Playing => MediaPlaybackStatus::Playing,
            PlaybackStatus::Paused => MediaPlaybackStatus::Paused,
            PlaybackStatus::Stopped => MediaPlaybackStatus::Stopped,
        })
    }

    fn set_timeline(&self, timeline: Timeline) -> WindowsResult<()> {
        let properties = SystemMediaTransportControlsTimelineProperties::new()?;
        let start = TimeSpan::default();
        let end = TimeSpan::from(timeline.duration);
        properties.SetStartTime(start)?;
        properties.SetMinSeekTime(start)?;
        properties.SetEndTime(end)?;
        properties.SetMaxSeekTime(end)?;
        // The position has to be within the timeline, which is empty if the
        // duration isn't known.
        properties.SetPosition(TimeSpan::from(timeline.position.min(timeline.duration)))?;
        self.controls.UpdateTimelineProperties(&properties)
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        let results = [
            self.controls.RemoveButtonPressed(self.button_pressed),
            self.controls
                .RemovePlaybackPositionChangeRequested(self.position_change_requested),
            self.controls.SetIsEnabled(false),
        ];
        for e in results.into_iter().filter_map(Result::err) {
            tracing::debug!("failed to remove the media controls: {e}");
        }
    }
}

/// The command that `button` stands for.
fn command(button: Button) -> Option<Command> {
    Some(match button {
        Button::Play => Command::Play,
        Button::Pause => Command::Pause,
        Button::Stop => Command::Stop,
        Button::Next => Command::Next,
        Button::Previous => Command::Previous,
        Button::FastForward => Command::SeekForward(SEEK_STEP),
        Button::Rewind => Command::SeekBackward(SEEK_STEP),
        _ => return None,
    })
}

/// The system's time span, which is in units of 100 nanoseconds, unless it
/// is negative.
fn duration(span: TimeSpan) -> Option<Duration> {
    let units = u64::try_from(span.Duration).ok()?;
    Some(Duration::from_micros(units / 10) + Duration::from_nanos(units % 10 * 100))
}

#[cfg(test)]
mod tests {
    use std::{env, process};

    use windows::Win32::UI::WindowsAndMessaging::WM_NULL;

    use super::*;

    /// A PNG image of a single pixel.
    const PIXEL: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\
        \x15\xc4\x89\0\0\0\rIDATx\x9cc\xf8\xcf\xc0\xf0\x1f\0\x05\0\x01\xff\x89\x99=\x1d\0\0\0\0\
        IEND\xaeB`\x82";

    /// Attaches controls to a window, or returns `None` where the system has
    /// none, as on some servers.
    fn attached() -> Option<(HiddenWindow, Attached)> {
        let window = HiddenWindow::new("Test").unwrap();
        match Attached::new(&window, Box::new(|_| {})) {
            Ok(attached) => Some((window, attached)),
            Err(e) => {
                eprintln!("skipped: the system has no media controls: {e}");
                None
            }
        }
    }

    fn metadata() -> Metadata {
        Metadata {
            title: Some("Title".to_owned()),
            artist: Some("Guest".to_owned()),
            album: Some("Album".to_owned()),
            album_artist: Some("Artist".to_owned()),
            ..Metadata::default()
        }
    }

    #[test]
    fn the_display_is_replaced_whole() {
        let Some((_window, attached)) = attached() else {
            return;
        };
        let path = env::temp_dir().join(format!("blackbird-cover-{}.png", process::id()));
        fs::write(&path, PIXEL).unwrap();
        let cover = read_cover(&path).unwrap();
        fs::remove_file(&path).unwrap();

        attached.display(Some(&metadata()), Some(&cover)).unwrap();
        let updater = attached.controls.DisplayUpdater().unwrap();
        let music = updater.MusicProperties().unwrap();
        assert_eq!(music.Title().unwrap(), "Title");
        assert_eq!(music.Artist().unwrap(), "Guest");
        assert_eq!(music.AlbumTitle().unwrap(), "Album");
        assert_eq!(music.AlbumArtist().unwrap(), "Artist");
        assert!(updater.Thumbnail().is_ok());

        // A track without a cover or an album has none of the last one's.
        let bare = Metadata {
            title: Some("Another".to_owned()),
            ..Metadata::default()
        };
        attached.display(Some(&bare), None).unwrap();
        let music = updater.MusicProperties().unwrap();
        assert_eq!(music.Title().unwrap(), "Another");
        assert!(music.AlbumTitle().unwrap().is_empty());
        assert!(updater.Thumbnail().is_err());

        attached.display(None, None).unwrap();
        assert!(updater.Thumbnail().is_err());
    }

    #[test]
    fn a_cover_can_be_read_back() {
        let path = env::temp_dir().join(format!("blackbird-readback-{}.png", process::id()));
        fs::write(&path, PIXEL).unwrap();
        let cover = read_cover(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let size = |cover: &RandomAccessStreamReference| {
            cover.OpenReadAsync().unwrap().join().unwrap().Size()
        };
        // Whoever reads it starts from the beginning each time.
        assert_eq!(size(&cover), Ok(PIXEL.len() as u64));
        assert_eq!(size(&cover), Ok(PIXEL.len() as u64));
    }

    /// The thread takes updates, survives messages that aren't its own, and
    /// ends when the controls are dropped.
    #[test]
    fn the_thread_ends_with_the_controls() {
        let config = Config {
            name: "test_player",
            display_name: "Test Player",
        };
        let mut controls = match MediaControls::new(config, Box::new(|_| {})) {
            Ok(controls) => controls,
            Err(e) => {
                eprintln!("skipped: failed to {e}");
                return;
            }
        };
        controls.set_metadata(Some(metadata()));
        controls.set_status(PlaybackStatus::Playing);
        // SAFETY: the message has no pointers in it.
        unsafe { PostThreadMessageW(controls.thread_id, WM_NULL, WPARAM(0), LPARAM(0)) }.unwrap();
        controls.set_position(Duration::from_secs(5), PositionChange::Seeked);

        let started = Instant::now();
        drop(controls);
        assert!(started.elapsed() < STOP_TIMEOUT);
    }

    #[test]
    fn time_spans_convert_to_durations() {
        let span = |units| TimeSpan { Duration: units };
        assert_eq!(duration(span(15)), Some(Duration::from_nanos(1500)));
        assert_eq!(duration(span(-1)), None);
        let exact = Duration::from_secs(61);
        assert_eq!(duration(TimeSpan::from(exact)), Some(exact));
    }
}

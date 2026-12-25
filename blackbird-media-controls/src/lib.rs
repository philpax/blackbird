//! The operating system's media controls: the display of what is playing, and
//! the media keys and buttons that control it.
//!
//! [`MediaControls`] has the same interface on every platform. Each platform
//! shows as much of the [`Metadata`] as it has a place for: MPRIS on Linux
//! takes all of it, SMTC on Windows takes what it can display, and platforms
//! without an implementation ignore it.
//!
//! The metadata is always given whole. A field that is missing is missing
//! from the display too, rather than left over from the track before.

use std::{collections::BTreeMap, error, fmt, path::PathBuf, time::Duration};

mod platform;
#[cfg(any(target_os = "linux", target_os = "windows", test))]
mod playback;

/// How the application introduces itself to the system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The name other programs address the application by, such as
    /// `blackbird`. It may contain only ASCII letters, digits, and
    /// underscores, and must not start with a digit.
    pub name: &'static str,
    /// The name shown to the user.
    pub display_name: &'static str,
}

/// What is known about the playing track.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Metadata {
    /// An identifier for the track, by which the system tells whether the
    /// track has changed. It may contain any characters.
    pub track_id: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub duration: Option<Duration>,
    /// The image file of the cover. A different image must have a different
    /// path, as the system may keep the image it read from one.
    pub cover: Option<PathBuf>,
    pub play_count: Option<u64>,
    /// The user's rating, from 0.0 to 1.0. `None` if the user hasn't rated
    /// the track, which is different from rating it 0.0.
    pub user_rating: Option<f64>,
    /// Fields that no standard defines, for programs that know the
    /// application. Each key is a prefix naming the application, a colon, and
    /// the name of the field. Only MPRIS has a place for them.
    pub custom: BTreeMap<String, CustomValue>,
}

/// The value of a custom metadata field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomValue {
    Bool(bool),
    Map(BTreeMap<String, String>),
}

/// Whether the track is playing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlaybackStatus {
    Playing,
    Paused,
    #[default]
    Stopped,
}

/// Why the position in the track is what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionChange {
    /// The track played up to it, or started from it. The system advances the
    /// position it shows by itself, so this only keeps it accurate.
    Played,
    /// Playback jumped to it, which the system can't predict.
    Seeked,
}

/// Something the user asked of the application through the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    SeekForward(Duration),
    SeekBackward(Duration),
    SeekTo(Duration),
}

/// The application's presence in the system's media controls, which lasts
/// until this is dropped.
pub struct MediaControls(platform::MediaControls);

impl MediaControls {
    /// Registers the application with the system. `on_command` is called for
    /// each command, on a thread that belongs to the controls, and must not
    /// block.
    pub fn new(
        config: Config,
        on_command: impl Fn(Command) + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        platform::MediaControls::new(config, Box::new(on_command)).map(Self)
    }

    /// Replaces the metadata, or clears it if no track is loaded.
    pub fn set_metadata(&mut self, metadata: Option<Metadata>) {
        self.0.set_metadata(metadata);
    }

    pub fn set_status(&mut self, status: PlaybackStatus) {
        self.0.set_status(status);
    }

    pub fn set_position(&mut self, position: Duration, change: PositionChange) {
        self.0.set_position(position, change);
    }
}

/// What a platform calls with each command.
type OnCommand = Box<dyn Fn(Command) + Send + Sync>;

/// The application couldn't be registered with the system.
#[derive(Debug)]
pub struct Error(Box<dyn error::Error + Send + Sync>);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "register with the system's media controls: {}", self.0)
    }
}

impl error::Error for Error {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        Some(&*self.0)
    }
}

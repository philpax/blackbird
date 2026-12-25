//! MPRIS, the D-Bus interface that Linux desktops control media players
//! through.
//!
//! What the bus reads is kept in a [`State`] shared with the thread that
//! serves it. The application changes the state directly, and leaves telling
//! the bus about the change to the thread, so a slow bus doesn't hold the
//! application up.

use std::{
    collections::{BTreeMap, HashMap},
    os::unix::ffi::OsStrExt as _,
    path::Path,
    process,
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

use futures::{
    StreamExt as _,
    channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
};
use mpris_server::{
    LoopStatus, Metadata as MprisMetadata, PlaybackRate, PlaybackStatus as MprisStatus,
    PlayerInterface, Property, RootInterface, Server, Signal, Time, TrackId, Volume,
    zbus::{self, Connection, ObjectPath, Variant, block_on, fdo},
};

use crate::{
    Command, Config, CustomValue, Error, Metadata, OnCommand, PlaybackStatus, PositionChange,
};

/// How long the bus has to accept the application before it goes without
/// media controls, as the application waits for it.
const START_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct MediaControls {
    state: Arc<Mutex<State>>,
    /// Closing the channel ends the thread, which takes the player off the
    /// bus.
    notices: UnboundedSender<Notice>,
}

/// Something to tell the bus.
enum Notice {
    Changed(Vec<Property>),
    Seeked(Time),
}

impl MediaControls {
    pub fn new(config: Config, on_command: OnCommand) -> Result<Self, Error> {
        let state = Arc::new(Mutex::new(State::new(Instant::now())));
        let player = Player {
            state: state.clone(),
            config: config.clone(),
            on_command,
        };
        let (notices, notices_rx) = unbounded();
        let (started_tx, started_rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("media-controls".to_owned())
            .spawn(move || block_on(serve(config, player, notices_rx, started_tx)))
            .map_err(|e| Error(e.into()))?;
        started_rx
            .recv_timeout(START_TIMEOUT)
            .map_err(|_| Error("the session bus didn't answer".into()))?
            .map_err(|e| Error(e.into()))?;
        Ok(Self { state, notices })
    }

    pub fn set_metadata(&mut self, metadata: Option<Metadata>) {
        let changed = {
            let mut state = lock(&self.state);
            state.set_track(metadata, Instant::now());
            vec![
                Property::Metadata(state.metadata()),
                Property::CanSeek(state.can_seek()),
            ]
        };
        self.notify(Notice::Changed(changed));
    }

    pub fn set_status(&mut self, status: PlaybackStatus) {
        lock(&self.state).set_status(status, Instant::now());
        self.notify(Notice::Changed(vec![Property::PlaybackStatus(
            mpris_status(status),
        )]));
    }

    pub fn set_position(&mut self, position: Duration, change: PositionChange) {
        lock(&self.state).set_position(position, Instant::now());
        if change == PositionChange::Seeked {
            self.notify(Notice::Seeked(time(position)));
        }
    }

    fn notify(&self, notice: Notice) {
        // The thread only ends early if it panicked.
        if self.notices.unbounded_send(notice).is_err() {
            tracing::debug!("The media controls have stopped");
        }
    }
}

/// Serves the player until the application drops its end of `notices`.
async fn serve(
    config: Config,
    player: Player,
    mut notices: UnboundedReceiver<Notice>,
    started: mpsc::SyncSender<zbus::Result<()>>,
) {
    let server = match start(&config, player).await {
        Ok(server) => server,
        Err(e) => {
            // The application may have given up waiting.
            let _ = started.send(Err(e));
            return;
        }
    };
    let _ = started.send(Ok(()));
    while let Some(notice) = notices.next().await {
        let result = match notice {
            Notice::Changed(properties) => server.properties_changed(properties).await,
            Notice::Seeked(position) => server.emit(Signal::Seeked { position }).await,
        };
        if let Err(e) = result {
            tracing::warn!("failed to update the media controls: {e}");
        }
    }
}

/// Puts the player on the bus, under the application's name, or, if another
/// instance has it, a name of its own.
async fn start(config: &Config, player: Player) -> zbus::Result<Server<Player>> {
    let name = config.name;
    // zbus takes a name over from an owner that allows it, and allows that
    // itself, so the second instance would silently displace the first.
    let connection = Connection::session().await?;
    let taken = fdo::DBusProxy::new(&connection)
        .await?
        .name_has_owner(format!("org.mpris.MediaPlayer2.{name}").try_into()?)
        .await?;
    let suffix = if taken {
        format!("{name}.instance{}", process::id())
    } else {
        name.to_owned()
    };
    Server::new(&suffix, player).await
}

/// What the bus can ask about.
struct State {
    track: Option<Metadata>,
    status: PlaybackStatus,
    /// The position as of `position_at`, from which it advances while
    /// playing.
    position: Duration,
    position_at: Instant,
}

impl State {
    fn new(now: Instant) -> Self {
        Self {
            track: None,
            status: PlaybackStatus::Stopped,
            position: Duration::ZERO,
            position_at: now,
        }
    }

    /// Replaces the track. A different track starts from its beginning, until
    /// its position is set.
    fn set_track(&mut self, track: Option<Metadata>, now: Instant) {
        let id = |track: &Option<Metadata>| track.as_ref().map(|t| t.track_id.clone());
        if id(&track) != id(&self.track) {
            self.set_position(Duration::ZERO, now);
        }
        self.track = track;
    }

    fn set_status(&mut self, status: PlaybackStatus, now: Instant) {
        let position = match status {
            PlaybackStatus::Stopped => Duration::ZERO,
            PlaybackStatus::Playing | PlaybackStatus::Paused => self.position(now),
        };
        self.set_position(position, now);
        self.status = status;
    }

    fn set_position(&mut self, position: Duration, now: Instant) {
        self.position = position;
        self.position_at = now;
    }

    fn position(&self, now: Instant) -> Duration {
        let position = match self.status {
            PlaybackStatus::Playing => {
                self.position + now.saturating_duration_since(self.position_at)
            }
            PlaybackStatus::Paused | PlaybackStatus::Stopped => self.position,
        };
        match self.track.as_ref().and_then(|track| track.duration) {
            Some(duration) => position.min(duration),
            None => position,
        }
    }

    fn metadata(&self) -> MprisMetadata {
        self.track.as_ref().map(mpris_metadata).unwrap_or_default()
    }

    fn can_seek(&self) -> bool {
        self.track.is_some()
    }

    /// Where a request to move to `position` in the track `id` leads. The
    /// specification has a request ignored if it is outside the track, or for
    /// a track that has since ended.
    fn seek_target(&self, id: &TrackId, position: Time) -> Option<Duration> {
        let track = self.track.as_ref()?;
        let position = Duration::from_micros(position.as_micros().try_into().ok()?);
        let within = track.duration.is_none_or(|duration| position <= duration);
        (*id == track_path(&track.track_id) && within).then_some(position)
    }
}

/// Locks the state, which a panic can't leave half-changed.
fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn mpris_status(status: PlaybackStatus) -> MprisStatus {
    match status {
        PlaybackStatus::Playing => MprisStatus::Playing,
        PlaybackStatus::Paused => MprisStatus::Paused,
        PlaybackStatus::Stopped => MprisStatus::Stopped,
    }
}

fn mpris_metadata(metadata: &Metadata) -> MprisMetadata {
    let Metadata {
        track_id,
        title,
        artist,
        album,
        album_artist,
        duration,
        cover,
        play_count,
        user_rating,
        custom,
    } = metadata;
    let mut mpris = MprisMetadata::new();
    mpris.set_trackid(Some(track_path(track_id)));
    mpris.set_title(title.clone());
    mpris.set_artist(artist.clone().map(|artist| [artist]));
    mpris.set_album(album.clone());
    mpris.set_album_artist(album_artist.clone().map(|artist| [artist]));
    mpris.set_length(duration.map(time));
    mpris.set_art_url(cover.as_deref().map(file_url));
    mpris.set_use_count(play_count.map(|count| count.try_into().unwrap_or(i32::MAX)));
    mpris.set_user_rating(*user_rating);
    for (key, value) in custom {
        mpris.set_value(key, Some(variant(value)));
    }
    mpris
}

fn variant(value: &CustomValue) -> Variant<'static> {
    match value {
        CustomValue::Bool(value) => Variant::from(*value),
        CustomValue::Map(map) => Variant::from(string_map(map)),
    }
}

fn string_map(map: &BTreeMap<String, String>) -> HashMap<String, String> {
    map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn time(duration: Duration) -> Time {
    Time::from_micros(duration.as_micros().try_into().unwrap_or(i64::MAX))
}

/// The D-Bus path naming the track `id`. A path takes only letters, digits,
/// and underscores, so any other byte, and the underscore itself, is written
/// as an underscore and its two hex digits.
fn track_path(id: &str) -> TrackId {
    let mut path = String::from("/track/");
    if id.is_empty() {
        path.push('_');
    }
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() {
            path.push(char::from(byte));
        } else {
            path.push_str(&format!("_{byte:02x}"));
        }
    }
    ObjectPath::try_from(path)
        .expect("only valid characters are written")
        .into()
}

/// The `file:` URL of `path`, with what a URL can't hold percent-encoded.
fn file_url(path: &Path) -> String {
    let mut url = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        match byte {
            b'/' | b'-' | b'.' | b'_' | b'~' => url.push(char::from(byte)),
            _ if byte.is_ascii_alphanumeric() => url.push(char::from(byte)),
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    url
}

/// The player as the bus sees it.
struct Player {
    state: Arc<Mutex<State>>,
    config: Config,
    on_command: OnCommand,
}

impl Player {
    fn send(&self, command: Command) -> fdo::Result<()> {
        (self.on_command)(command);
        Ok(())
    }
}

impl RootInterface for Player {
    async fn raise(&self) -> fdo::Result<()> {
        Err(unsupported("raising the player"))
    }

    async fn quit(&self) -> fdo::Result<()> {
        Err(unsupported("quitting the player"))
    }

    async fn can_quit(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn set_fullscreen(&self, _fullscreen: bool) -> zbus::Result<()> {
        Err(unsupported("fullscreen").into())
    }

    async fn can_set_fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn can_raise(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn has_track_list(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn identity(&self) -> fdo::Result<String> {
        Ok(self.config.display_name.to_owned())
    }

    async fn desktop_entry(&self) -> fdo::Result<String> {
        Ok(self.config.name.to_owned())
    }

    async fn supported_uri_schemes(&self) -> fdo::Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn supported_mime_types(&self) -> fdo::Result<Vec<String>> {
        Ok(Vec::new())
    }
}

impl PlayerInterface for Player {
    async fn next(&self) -> fdo::Result<()> {
        self.send(Command::Next)
    }

    async fn previous(&self) -> fdo::Result<()> {
        self.send(Command::Previous)
    }

    async fn pause(&self) -> fdo::Result<()> {
        self.send(Command::Pause)
    }

    async fn play_pause(&self) -> fdo::Result<()> {
        self.send(Command::PlayPause)
    }

    async fn stop(&self) -> fdo::Result<()> {
        self.send(Command::Stop)
    }

    async fn play(&self) -> fdo::Result<()> {
        self.send(Command::Play)
    }

    async fn seek(&self, offset: Time) -> fdo::Result<()> {
        let by = Duration::from_micros(offset.as_micros().unsigned_abs());
        self.send(if offset.is_negative() {
            Command::SeekBackward(by)
        } else {
            Command::SeekForward(by)
        })
    }

    async fn set_position(&self, track_id: TrackId, position: Time) -> fdo::Result<()> {
        let target = lock(&self.state).seek_target(&track_id, position);
        match target {
            Some(position) => self.send(Command::SeekTo(position)),
            None => Ok(()),
        }
    }

    async fn open_uri(&self, _uri: String) -> fdo::Result<()> {
        Err(unsupported("opening a URI"))
    }

    async fn playback_status(&self) -> fdo::Result<MprisStatus> {
        Ok(mpris_status(lock(&self.state).status))
    }

    async fn loop_status(&self) -> fdo::Result<LoopStatus> {
        Ok(LoopStatus::None)
    }

    async fn set_loop_status(&self, _loop_status: LoopStatus) -> zbus::Result<()> {
        Err(unsupported("changing the loop status").into())
    }

    async fn rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }

    async fn set_rate(&self, _rate: PlaybackRate) -> zbus::Result<()> {
        Err(unsupported("changing the playback rate").into())
    }

    async fn shuffle(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn set_shuffle(&self, _shuffle: bool) -> zbus::Result<()> {
        Err(unsupported("changing the shuffle").into())
    }

    async fn metadata(&self) -> fdo::Result<MprisMetadata> {
        Ok(lock(&self.state).metadata())
    }

    async fn volume(&self) -> fdo::Result<Volume> {
        Ok(1.0)
    }

    async fn set_volume(&self, _volume: Volume) -> zbus::Result<()> {
        Err(unsupported("changing the volume").into())
    }

    async fn position(&self) -> fdo::Result<Time> {
        Ok(time(lock(&self.state).position(Instant::now())))
    }

    async fn minimum_rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }

    async fn maximum_rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }

    async fn can_go_next(&self) -> fdo::Result<bool> {
        Ok(true)
    }

    async fn can_go_previous(&self) -> fdo::Result<bool> {
        Ok(true)
    }

    async fn can_play(&self) -> fdo::Result<bool> {
        Ok(true)
    }

    async fn can_pause(&self) -> fdo::Result<bool> {
        Ok(true)
    }

    async fn can_seek(&self) -> fdo::Result<bool> {
        Ok(lock(&self.state).can_seek())
    }

    async fn can_control(&self) -> fdo::Result<bool> {
        Ok(true)
    }
}

fn unsupported(what: &str) -> fdo::Error {
    fdo::Error::NotSupported(format!("{what} isn't supported"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn track(id: &str) -> Metadata {
        Metadata {
            track_id: id.to_owned(),
            duration: Some(100 * SECOND),
            ..Metadata::default()
        }
    }

    fn playing(id: &str, now: Instant) -> State {
        let mut state = State::new(now);
        state.set_track(Some(track(id)), now);
        state.set_status(PlaybackStatus::Playing, now);
        state
    }

    #[test]
    fn position_advances_only_while_playing() {
        let start = Instant::now();
        let mut state = playing("a", start);
        state.set_position(10 * SECOND, start);
        assert_eq!(state.position(start + 5 * SECOND), 15 * SECOND);

        state.set_status(PlaybackStatus::Paused, start + 5 * SECOND);
        assert_eq!(state.position(start + 50 * SECOND), 15 * SECOND);

        state.set_status(PlaybackStatus::Playing, start + 50 * SECOND);
        assert_eq!(state.position(start + 51 * SECOND), 16 * SECOND);
    }

    #[test]
    fn position_stops_at_the_end_of_the_track() {
        let start = Instant::now();
        let state = playing("a", start);
        assert_eq!(state.position(start + 500 * SECOND), 100 * SECOND);
    }

    #[test]
    fn position_restarts_with_another_track_but_not_with_new_metadata() {
        let start = Instant::now();
        let mut state = playing("a", start);
        state.set_position(10 * SECOND, start);

        let starred = Metadata {
            user_rating: Some(1.0),
            ..track("a")
        };
        state.set_track(Some(starred), start);
        assert_eq!(state.position(start), 10 * SECOND);

        state.set_track(Some(track("b")), start);
        assert_eq!(state.position(start), Duration::ZERO);
    }

    #[test]
    fn requests_to_seek_must_name_the_track_and_a_position_in_it() {
        let state = playing("a", Instant::now());
        let target = |id, seconds| state.seek_target(&track_path(id), Time::from_secs(seconds));
        assert_eq!(target("a", 30), Some(30 * SECOND));
        assert_eq!(target("b", 30), None);
        assert_eq!(target("a", 101), None);
        assert_eq!(target("a", -1), None);
    }

    #[test]
    fn different_track_ids_have_different_paths() {
        let path = |id| track_path(id).to_string();
        assert_eq!(path("jWM9"), "/track/jWM9");
        assert_eq!(path("a-b"), "/track/a_2db");
        assert_eq!(path("a_2db"), "/track/a_5f2db");
        assert_eq!(path("é"), "/track/_c3_a9");
        assert_eq!(path(""), "/track/_");
    }

    #[test]
    fn file_urls_are_percent_encoded() {
        assert_eq!(
            file_url(Path::new("/home/a b/100%/é#?.jpg")),
            "file:///home/a%20b/100%25/%C3%A9%23%3F.jpg"
        );
    }
}

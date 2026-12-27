//! Publishes on a private session bus, and reads it back as another program
//! would. Skipped where there is no `dbus-daemon` to start one with.
#![cfg(target_os = "linux")]

use std::{
    collections::{BTreeMap, HashMap},
    env,
    io::{BufRead as _, BufReader, ErrorKind},
    process::{self, Child, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

use blackbird_media_controls::{
    Command, Config, CustomValue, MediaControls, Metadata, PlaybackStatus, PositionChange,
};
use mpris_server::zbus::{
    self, Connection, Message, OwnedObjectPath, OwnedVariant, Proxy, block_on, proxy,
};

const TIMEOUT: Duration = Duration::from_secs(5);
const CONFIG: Config = Config {
    name: "test_player",
    display_name: "Test Player",
};

/// A session bus of the test's own, stopped when dropped.
struct Bus(Child);

impl Bus {
    /// Starts a bus and makes it this process's session bus. Returns `None`
    /// if `dbus-daemon` isn't installed.
    fn start() -> Option<Self> {
        let spawned = process::Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address"])
            .arg(format!(
                "--address=unix:tmpdir={}",
                env::temp_dir().display()
            ))
            .stdout(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) if e.kind() == ErrorKind::NotFound => return None,
            Err(e) => panic!("failed to start dbus-daemon: {e}"),
        };
        let mut address = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let address = address.trim();
        assert!(address.starts_with("unix:"), "no address: {address:?}");
        // SAFETY: this file has a single test, which calls this before it
        // starts any thread, so nothing else reads the environment.
        unsafe { env::set_var("DBUS_SESSION_BUS_ADDRESS", address) };
        Some(Self(child))
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The player as another program sees it.
struct Client(Proxy<'static>);

impl Client {
    async fn new(name: &str) -> zbus::Result<Self> {
        let connection = Connection::session().await?;
        // Without the cache, every read asks the player.
        proxy::Builder::new(&connection)
            .destination(format!("org.mpris.MediaPlayer2.{name}"))
            .path("/org/mpris/MediaPlayer2")
            .interface("org.mpris.MediaPlayer2.Player")
            .cache_properties(proxy::CacheProperties::No)
            .build()
            .await
            .map(Self)
    }

    async fn metadata(&self) -> HashMap<String, OwnedVariant> {
        self.0.get_property("Metadata").await.unwrap()
    }

    async fn status(&self) -> String {
        self.0.get_property("PlaybackStatus").await.unwrap()
    }

    async fn position(&self) -> Duration {
        let micros: i64 = self.0.get_property("Position").await.unwrap();
        Duration::from_micros(micros.try_into().unwrap())
    }
}

fn controls() -> (MediaControls, Receiver<Command>) {
    let (tx, rx) = mpsc::channel();
    let controls = MediaControls::new(CONFIG, move |command| tx.send(command).unwrap()).unwrap();
    (controls, rx)
}

fn metadata() -> Metadata {
    Metadata {
        track_id: "a-1".to_owned(),
        title: Some("Title".to_owned()),
        artist: Some("Guest".to_owned()),
        album: Some("Album".to_owned()),
        album_artist: Some("Artist".to_owned()),
        duration: Some(Duration::from_secs(200)),
        cover: Some("/tmp/a cover.png".into()),
        play_count: Some(7),
        user_rating: Some(1.0),
        custom: BTreeMap::from([
            ("test:flag".to_owned(), CustomValue::Bool(true)),
            (
                "test:map".to_owned(),
                CustomValue::Map(BTreeMap::from([("key".to_owned(), "value".to_owned())])),
            ),
        ]),
    }
}

// One test, as the environment that names the bus belongs to the process.
#[test]
fn mpris_clients_see_and_control_the_player() {
    let Some(_bus) = Bus::start() else {
        eprintln!("skipped: dbus-daemon isn't installed");
        return;
    };
    let (mut controls, commands) = controls();

    block_on(async {
        let client = Client::new(CONFIG.name).await.unwrap();
        assert_eq!(client.status().await, "Stopped");
        assert!(client.metadata().await.is_empty());

        controls.set_metadata(Some(metadata()));
        controls.set_status(PlaybackStatus::Playing);
        controls.set_position(Duration::from_secs(50), PositionChange::Played);
        assert_eq!(client.status().await, "Playing");
        assert!(client.position().await >= Duration::from_secs(50));

        let published = client.metadata().await;
        println!("{published:#?}");
        let text = |key: &str| String::try_from(published[key].clone()).unwrap();
        let list = |key: &str| Vec::<String>::try_from(published[key].clone()).unwrap();
        assert_eq!(text("xesam:title"), "Title");
        assert_eq!(list("xesam:artist"), ["Guest"]);
        assert_eq!(list("xesam:albumArtist"), ["Artist"]);
        assert_eq!(text("xesam:album"), "Album");
        assert_eq!(text("mpris:artUrl"), "file:///tmp/a%20cover.png");
        assert_eq!(
            i64::try_from(published["mpris:length"].clone()),
            Ok(200_000_000)
        );
        assert_eq!(i32::try_from(published["xesam:useCount"].clone()), Ok(7));
        assert_eq!(
            f64::try_from(published["xesam:userRating"].clone()),
            Ok(1.0)
        );
        assert_eq!(bool::try_from(published["test:flag"].clone()), Ok(true));
        let map = HashMap::<String, String>::try_from(published["test:map"].clone()).unwrap();
        assert_eq!(map["key"], "value");

        let received = || commands.recv_timeout(TIMEOUT).unwrap();
        client.0.call_method("PlayPause", &()).await.unwrap();
        assert_eq!(received(), Command::PlayPause);
        client.0.call_method("Seek", &-2_000_000_i64).await.unwrap();
        assert_eq!(received(), Command::SeekBackward(Duration::from_secs(2)));
        let track = OwnedObjectPath::try_from(published["mpris:trackid"].clone()).unwrap();
        client
            .0
            .call_method("SetPosition", &(track, 9_000_000_i64))
            .await
            .unwrap();
        assert_eq!(received(), Command::SeekTo(Duration::from_secs(9)));

        // A track without the optional fields has none of the last one's.
        controls.set_metadata(Some(Metadata {
            track_id: "b".to_owned(),
            ..Metadata::default()
        }));
        let published = client.metadata().await;
        assert_eq!(published.keys().collect::<Vec<_>>(), ["mpris:trackid"]);
        controls.set_metadata(None);
        assert!(client.metadata().await.is_empty());
    });

    signals_follow_changes(&mut controls);
    a_second_instance_has_its_own_name(controls);
}

/// Programs that wait for changes, rather than ask, are told of them.
fn signals_follow_changes(controls: &mut MediaControls) {
    let (tx, signals) = mpsc::channel();
    let (ready_tx, ready) = mpsc::channel();
    thread::spawn(move || {
        block_on(async {
            let client = Client::new(CONFIG.name).await.unwrap();
            let rule = "type='signal',path='/org/mpris/MediaPlayer2'";
            let connection = client.0.connection().clone();
            let bus = zbus::fdo::DBusProxy::new(&connection).await.unwrap();
            bus.add_match_rule(rule.try_into().unwrap()).await.unwrap();
            let mut messages = zbus::MessageStream::from(connection);
            ready_tx.send(()).unwrap();
            loop {
                let Some(Ok(message)) = next(&mut messages).await else {
                    return;
                };
                if tx.send(describe(&message)).is_err() {
                    return;
                }
            }
        });
    });
    ready.recv_timeout(TIMEOUT).unwrap();

    let wait_for = |expected: &str| {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let signal = signals.recv_timeout(left).expect(expected);
            if signal.contains(expected) {
                return;
            }
            assert!(!signal.starts_with("Seeked"), "unexpected {signal}");
        }
    };
    controls.set_metadata(Some(metadata()));
    wait_for("xesam:title");
    controls.set_position(Duration::from_secs(60), PositionChange::Played);
    controls.set_status(PlaybackStatus::Paused);
    wait_for("Paused");
    controls.set_position(Duration::from_secs(20), PositionChange::Seeked);
    wait_for("Seeked");
}

async fn next(messages: &mut zbus::MessageStream) -> Option<zbus::Result<Message>> {
    futures::StreamExt::next(messages).await
}

/// The signal's name, and the properties that changed if it says so.
fn describe(message: &Message) -> String {
    type Changed = (String, HashMap<String, OwnedVariant>, Vec<String>);
    let member = message.header().member().map(ToString::to_string);
    let changed = message.body().deserialize::<Changed>().ok();
    format!("{} {:?}", member.unwrap_or_default(), changed.map(|c| c.1))
}

/// Two instances are both on the bus, and the first keeps its name.
fn a_second_instance_has_its_own_name(mut first: MediaControls) {
    let (mut second, _commands) = controls();
    first.set_status(PlaybackStatus::Playing);
    second.set_status(PlaybackStatus::Paused);
    block_on(async {
        let status = async |name: &str| Client::new(name).await.unwrap().status().await;
        assert_eq!(status(CONFIG.name).await, "Playing");
        let own = format!("{}.instance{}", CONFIG.name, process::id());
        assert_eq!(status(&own).await, "Paused");
    });
}

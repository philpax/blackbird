//! Bringing a library that was fetched earlier up to date, without fetching
//! all of it again if the server can tell what has changed.
//!
//! The albums, tracks, and artists themselves only change when the server
//! scans its files. Between scans, only what the user does can change: what
//! is starred, and how often tracks have been played. Both can be fetched for
//! a fraction of the cost of the library.

use std::collections::BTreeMap;

use futures::{StreamExt as _, TryStreamExt as _, stream, try_join};
use rustc_hash::FxHashSet;
use smol_str::SmolStr;

use crate::{Album, AlbumId, RawLibrary, TrackId, bs, fetch_albums, fetch_raw};

/// How many albums can have been played since the last fetch before fetching
/// the whole library is taken to be cheaper than fetching each of them.
const MAX_PLAYED_ALBUMS: usize = 200;

/// How many albums are fetched at once.
const CONCURRENT_ALBUM_REQUESTS: usize = 8;

/// Fetches the library from the server. If nothing but stars and play counts
/// can have changed since `previous` was fetched, only those are fetched, and
/// the rest is taken from it.
///
/// `on_tracks_fetched` is called as the whole library is fetched, with the
/// number of tracks that were just fetched, as well as the total number of
/// tracks fetched so far.
pub async fn sync(
    client: &bs::Client,
    previous: Option<RawLibrary>,
    on_tracks_fetched: impl Fn(u32, u32),
) -> bs::ClientResult<RawLibrary> {
    // Read before anything is fetched, so that a scan that finishes meanwhile
    // is noticed the next time.
    let last_scan = last_scan(client).await;
    if let Some(previous) = previous
        && last_scan.is_some()
        && previous.last_scan == last_scan
    {
        match update(client, previous).await {
            Ok(Some(library)) => return Ok(library),
            Ok(None) => {}
            Err(e) => tracing::warn!("Fetching the whole library, as it failed to {e}"),
        }
    }
    Ok(RawLibrary {
        last_scan,
        ..fetch_raw(client, on_tracks_fetched).await?
    })
}

/// When the server last scanned its files. Returns `None` if it doesn't say,
/// or if it is scanning them now, as they may be changing.
async fn last_scan(client: &bs::Client) -> Option<SmolStr> {
    match client.get_scan_status().await {
        Ok(status) if status.scanning => None,
        Ok(status) => status.last_scan.map(SmolStr::from),
        Err(e) => {
            tracing::debug!("Not using the server's scan status: failed to {e}");
            None
        }
    }
}

/// Updates the stars and play counts of `library`. Returns `None` if the
/// server's library turns out to differ in other ways, or if it can't be
/// told which play counts have changed.
async fn update(
    client: &bs::Client,
    mut library: RawLibrary,
) -> bs::ClientResult<Option<RawLibrary>> {
    let (albums, starred) = try_join!(fetch_albums(client), client.get_starred_2())?;

    // This can happen without a scan, e.g. if the user was given access to
    // more of the server's music.
    if !have_same_tracks(&library.albums, &albums) {
        tracing::info!("Fetching the whole library, as its albums have changed without a scan");
        return Ok(None);
    }

    let is_played = |play_count: Option<u64>| play_count.is_some_and(|count| count > 0);
    if library.tracks.values().any(|t| is_played(t.play_count))
        && !albums.values().any(|a| is_played(a.play_count))
    {
        tracing::info!("Fetching the whole library, as the server doesn't count plays of albums");
        return Ok(None);
    }

    let played: Vec<String> = albums
        .values()
        .filter(|album| album.play_count != library.albums[&album.id].play_count)
        .map(|album| album.id.0.to_string())
        .collect();
    if played.len() > MAX_PLAYED_ALBUMS {
        tracing::info!(
            "Fetching the whole library, as {} albums have been played",
            played.len()
        );
        return Ok(None);
    }
    tracing::info!(
        "Not scanned since the last fetch: updating {} played albums, and {} starred tracks",
        played.len(),
        starred.song.len()
    );

    let mut fetched = stream::iter(played)
        .map(|id| client.get_album_with_songs(id))
        .buffer_unordered(CONCURRENT_ALBUM_REQUESTS);
    while let Some(album) = fetched.try_next().await? {
        for song in album.song {
            if let Some(track) = library.tracks.get_mut(&TrackId(song.id.into())) {
                track.play_count = song.play_count;
            }
        }
    }

    let starred: FxHashSet<TrackId> = starred
        .song
        .into_iter()
        .map(|song| TrackId(song.id.into()))
        .collect();
    for (id, track) in &mut library.tracks {
        track.starred = starred.contains(id);
    }
    library.albums = albums;
    Ok(Some(library))
}

/// Whether `a` and `b` are the same albums, with the same number of tracks of
/// the same length.
fn have_same_tracks(a: &BTreeMap<AlbumId, Album>, b: &BTreeMap<AlbumId, Album>) -> bool {
    let tracks = |album: &Album| (album.track_count, album.duration);
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|((a_id, a), (b_id, b))| a_id == b_id && tracks(a) == tracks(b))
}

#[cfg(test)]
mod tests {
    use blackbird_test_support::{MockServer, block_on};

    use super::*;

    /// An album as the server lists it: its ID, track count, and play count.
    type ListedAlbum = (&'static str, u32, u32);

    fn respond_with_albums(server: &MockServer, albums: &[ListedAlbum]) {
        let albums: Vec<String> = albums
            .iter()
            .map(|(id, track_count, play_count)| {
                format!(
                    r#"{{"id":"{id}","name":"Album","songCount":{track_count},"duration":180,"created":"2024-01-01T00:00:00Z","playCount":{play_count}}}"#
                )
            })
            .collect();
        server.respond(
            "getAlbumList2",
            &format!(r#""albumList2":{{"album":[{}]}}"#, albums.join(",")),
        );
    }

    fn respond_with_last_scan(server: &MockServer, last_scan: &str) {
        server.respond(
            "getScanStatus",
            &format!(r#""scanStatus":{{"scanning":false,"count":3,"lastScan":"{last_scan}"}}"#),
        );
    }

    /// A song as the server describes it, on the album `album_id`.
    fn song(id: &str, album_id: &str, play_count: u32) -> String {
        format!(
            r#"{{"id":"{id}","isDir":false,"title":"Track","albumId":"{album_id}","playCount":{play_count}}}"#
        )
    }

    /// A server with the tracks "t1" and "t2" on the album "a1", and "t3" on
    /// "a2", which last scanned at "scan 1". Each album has been played once.
    fn server() -> MockServer {
        let server = MockServer::spawn();
        respond_with_last_scan(&server, "scan 1");
        respond_with_albums(&server, &[("a1", 2, 1), ("a2", 1, 1)]);
        server.respond("getStarred2", r#""starred2":{}"#);
        server.respond("search3", r#""searchResult3":{}"#);
        let songs = [
            song("t1", "a1", 1),
            song("t2", "a1", 0),
            song("t3", "a2", 1),
        ];
        server.respond_when(
            "search3",
            "songOffset=0",
            &format!(r#""searchResult3":{{"song":[{}]}}"#, songs.join(",")),
        );
        server
    }

    fn sync_from(server: &MockServer, previous: Option<RawLibrary>) -> RawLibrary {
        let client = bs::Client::new(server.base_url(), "user", "password", "blackbird-test");
        block_on(sync(&client, previous, |_, _| {})).unwrap()
    }

    /// Whether `server` was asked for the whole library since the request at
    /// `start`.
    fn was_walked_since(server: &MockServer, start: usize) -> bool {
        server.hit_endpoints()[start..]
            .iter()
            .any(|endpoint| endpoint == "search3")
    }

    #[test]
    fn only_stars_and_plays_are_fetched_if_there_was_no_scan() {
        let server = server();
        let previous = sync_from(&server, None);
        assert_eq!(previous.last_scan.as_deref(), Some("scan 1"));
        let start = server.hit_endpoints().len();

        // "t2" was played, and "t3" starred.
        respond_with_albums(&server, &[("a1", 2, 2), ("a2", 1, 1)]);
        let songs = [song("t1", "a1", 1), song("t2", "a1", 1)];
        server.respond_when(
            "getAlbum",
            "id=a1",
            &format!(
                r#""album":{{"id":"a1","name":"Album","songCount":2,"duration":180,"created":"2024-01-01T00:00:00Z","song":[{}]}}"#,
                songs.join(",")
            ),
        );
        let starred = song("t3", "a2", 1);
        server.respond(
            "getStarred2",
            &format!(r#""starred2":{{"song":[{starred}]}}"#),
        );

        let library = sync_from(&server, Some(previous));

        let tracks: Vec<_> = library
            .tracks
            .values()
            .map(|t| (t.id.0.as_str(), t.play_count, t.starred))
            .collect();
        assert_eq!(
            tracks,
            [
                ("t1", Some(1), false),
                ("t2", Some(1), false),
                ("t3", Some(1), true)
            ]
        );
        assert_eq!(library.albums[&AlbumId("a1".into())].play_count, Some(2));
        assert_eq!(library.last_scan.as_deref(), Some("scan 1"));
        assert!(!was_walked_since(&server, start));
        // Only the album that was played is asked for.
        let albums: Vec<_> = server
            .requests()
            .into_iter()
            .filter(|request| request.endpoint == "getAlbum")
            .collect();
        assert_eq!(albums.len(), 1);
    }

    /// A star that was removed elsewhere is removed here too.
    #[test]
    fn tracks_that_are_no_longer_starred_are_unstarred() {
        let server = server();
        let mut previous = sync_from(&server, None);
        for track in previous.tracks.values_mut() {
            track.starred = true;
        }

        let library = sync_from(&server, Some(previous));

        assert!(library.tracks.values().all(|track| !track.starred));
    }

    #[test]
    fn the_whole_library_is_fetched_if_anything_else_may_have_changed() {
        type Change = fn(&MockServer);
        let changes: [(&str, Change, Option<&str>); 7] = [
            (
                "scanned since",
                |server| respond_with_last_scan(server, "scan 2"),
                Some("scan 2"),
            ),
            (
                "being scanned",
                |server| {
                    server.respond(
                        "getScanStatus",
                        r#""scanStatus":{"scanning":true,"count":1,"lastScan":"scan 1"}"#,
                    );
                },
                None,
            ),
            (
                "scan time no longer reported",
                |server| server.respond("getScanStatus", r#""scanStatus":{"scanning":false}"#),
                None,
            ),
            (
                "an album was added",
                |server| respond_with_albums(server, &[("a1", 2, 1), ("a2", 1, 1), ("a3", 1, 0)]),
                Some("scan 1"),
            ),
            (
                "an album lost a track",
                |server| respond_with_albums(server, &[("a1", 1, 1), ("a2", 1, 1)]),
                Some("scan 1"),
            ),
            (
                "album plays not counted",
                |server| respond_with_albums(server, &[("a1", 2, 0), ("a2", 1, 0)]),
                Some("scan 1"),
            ),
            (
                "stars unavailable",
                |server| server.respond_raw("getStarred2", "404 Not Found", "text/plain", b""),
                Some("scan 1"),
            ),
        ];
        for (name, change, last_scan) in changes {
            let server = server();
            let previous = sync_from(&server, None);
            let start = server.hit_endpoints().len();
            change(&server);

            let library = sync_from(&server, Some(previous));

            assert!(was_walked_since(&server, start), "{name}");
            assert_eq!(library.tracks.len(), 3, "{name}");
            assert_eq!(library.last_scan.as_deref(), last_scan, "{name}");
        }
    }

    /// The albums are listed before the tracks; see [`fetch_raw`].
    #[test]
    fn a_play_during_a_full_fetch_is_not_missed() {
        let server = server();
        sync_from(&server, None);
        let endpoints = server.hit_endpoints();
        let position = |name: &str| endpoints.iter().position(|e| e == name).unwrap();
        assert!(position("getAlbumList2") < position("search3"));
    }
}

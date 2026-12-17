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

const MAX_CHANGED_ALBUMS: usize = 200;
const MAX_ALBUMS_PER_POLL: usize = 32;

/// How many albums are fetched at once.
const CONCURRENT_ALBUM_REQUESTS: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[doc = "The play statistics reported for an album."]
pub struct AlbumPlayStats {
    #[doc = "The reported album play count."]
    pub play_count: Option<u64>,
    #[doc = "The reported last-played timestamp."]
    pub played: Option<SmolStr>,
}

impl From<&Album> for AlbumPlayStats {
    fn from(album: &Album) -> Self {
        Self {
            play_count: album.play_count,
            played: album.played.clone(),
        }
    }
}

#[derive(Debug)]
#[doc = "The result of comparing the album listing with an earlier one."]
pub struct PlayCountChanges {
    #[doc = "The album play statistics to retain for the next comparison."]
    pub album_stats: BTreeMap<AlbumId, AlbumPlayStats>,
    #[doc = "The play counts reported for the tracks fetched in this comparison."]
    pub track_counts: BTreeMap<TrackId, Option<u64>>,
}

#[doc = "Reads track counts for known albums whose reported play statistics changed."]
pub async fn fetch_changed_play_counts(
    client: &bs::Client,
    previous: BTreeMap<AlbumId, AlbumPlayStats>,
) -> bs::ClientResult<PlayCountChanges> {
    let albums = fetch_albums(client).await?;
    let mut changed = if has_album_play_signal(&albums) {
        changed_album_ids(&albums, |id| previous.get(id).cloned())
    } else {
        Vec::new()
    };
    let mut album_stats: BTreeMap<_, _> = albums
        .into_iter()
        .map(|(id, album)| (id, AlbumPlayStats::from(&album)))
        .collect();
    if changed.len() > MAX_ALBUMS_PER_POLL {
        for id in changed.drain(MAX_ALBUMS_PER_POLL..) {
            album_stats.insert(id.clone(), previous[&id].clone());
        }
    }
    let track_counts = fetch_album_track_play_counts(client, changed).await?;
    Ok(PlayCountChanges {
        album_stats,
        track_counts,
    })
}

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

    if library
        .tracks
        .values()
        .any(|t| t.play_count.is_some_and(|count| count > 0))
        && !has_album_play_signal(&albums)
    {
        tracing::info!("Fetching the whole library, as the server provides no album play stats");
        return Ok(None);
    }

    let changed = changed_album_ids(&albums, |id| {
        library.albums.get(id).map(AlbumPlayStats::from)
    });
    if changed.len() > MAX_CHANGED_ALBUMS {
        tracing::info!(
            "Fetching the whole library, as play stats changed for {} albums",
            changed.len()
        );
        return Ok(None);
    }
    tracing::info!(
        "Not scanned since the last fetch: updating {} albums with changed play stats, and {} starred tracks",
        changed.len(),
        starred.song.len()
    );

    for (id, count) in fetch_album_track_play_counts(client, changed).await? {
        if let Some(track) = library.tracks.get_mut(&id) {
            track.play_count = count;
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

fn has_album_play_signal(albums: &BTreeMap<AlbumId, Album>) -> bool {
    albums.values().any(|album| {
        album.play_count.is_some_and(|count| count > 0)
            || album
                .played
                .as_ref()
                .is_some_and(|played| !played.trim().is_empty())
    })
}

fn changed_album_ids(
    albums: &BTreeMap<AlbumId, Album>,
    previous: impl Fn(&AlbumId) -> Option<AlbumPlayStats>,
) -> Vec<AlbumId> {
    albums
        .iter()
        .filter_map(|(id, album)| {
            let old = previous(id)?;
            (old != AlbumPlayStats::from(album)).then(|| id.clone())
        })
        .collect()
}

async fn fetch_album_track_play_counts(
    client: &bs::Client,
    albums: Vec<AlbumId>,
) -> bs::ClientResult<BTreeMap<TrackId, Option<u64>>> {
    let mut counts = BTreeMap::new();
    let mut fetched = stream::iter(albums)
        .map(|id| client.get_album_with_songs(id.to_string()))
        .buffer_unordered(CONCURRENT_ALBUM_REQUESTS);
    while let Some(album) = fetched.try_next().await? {
        counts.extend(
            album
                .song
                .into_iter()
                .map(|song| (TrackId(song.id.into()), song.play_count)),
        );
    }
    Ok(counts)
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
    use crate::fetch_track_play_counts;

    /// An album as the server lists it: its ID, track count, and play count.
    type ListedAlbum = (&'static str, u32, u32);

    fn respond_with_albums(server: &MockServer, albums: &[ListedAlbum]) {
        let albums: Vec<String> = albums
            .iter()
            .map(|(id, track_count, play_count)| {
                listed_album(id, *track_count, Some(*play_count), None)
            })
            .collect();
        respond_with_album_entries(server, &albums);
    }

    fn listed_album(
        id: &str,
        track_count: u32,
        play_count: Option<u32>,
        played: Option<&str>,
    ) -> String {
        let count =
            play_count.map_or_else(String::new, |count| format!(r#", "playCount":{count}"#));
        let played = played.map_or_else(String::new, |played| format!(r#", "played":"{played}""#));
        format!(
            r#"{{"id":"{id}","name":"Album","songCount":{track_count},"duration":180,"created":"2024-01-01T00:00:00Z"{count}{played}}}"#
        )
    }

    fn respond_with_album_entries(server: &MockServer, albums: &[String]) {
        server.respond(
            "getAlbumList2",
            &format!(r#""albumList2":{{"album":[{}]}}"#, albums.join(",")),
        );
    }

    fn respond_with_album(server: &MockServer, id: &str, songs: &[String]) {
        server.respond_when(
            "getAlbum",
            &format!("id={id}"),
            &format!(
                r#""album":{{"id":"{id}","name":"Album","songCount":{},"duration":180,"created":"2024-01-01T00:00:00Z","song":[{}]}}"#,
                songs.len(),
                songs.join(",")
            ),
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

    fn client(server: &MockServer) -> bs::Client {
        bs::Client::new(server.base_url(), "user", "password", "blackbird-test")
    }

    fn sync_from(server: &MockServer, previous: Option<RawLibrary>) -> RawLibrary {
        block_on(sync(&client(server), previous, |_, _| {})).unwrap()
    }

    fn album_stats(library: &RawLibrary) -> BTreeMap<AlbumId, AlbumPlayStats> {
        library
            .albums
            .iter()
            .map(|(id, album)| (id.clone(), AlbumPlayStats::from(album)))
            .collect()
    }

    fn respond_with_normalized_albums(server: &MockServer, played: &str) {
        respond_with_album_entries(
            server,
            &[
                listed_album("a1", 2, Some(0), Some(played)),
                listed_album("a2", 1, None, None),
            ],
        );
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
        respond_with_album(&server, "a1", &songs);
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

    #[test]
    fn direct_track_counts_ignore_unchanged_album_counts_and_page_until_empty() {
        let server = server();
        let previous = sync_from(&server, None);
        assert_eq!(previous.tracks[&TrackId("t2".into())].play_count, Some(0));
        let start = server.requests().len();
        server.respond_when(
            "search3",
            "songOffset=0",
            &format!(r#""searchResult3":{{"song":[{}]}}"#, song("t2", "a1", 2)),
        );
        server.respond_when(
            "search3",
            "songOffset=1",
            r#""searchResult3":{"song":[{"id":"t3","isDir":false,"title":"Track","albumId":"a2"}]}"#,
        );

        let counts = block_on(fetch_track_play_counts(&client(&server))).unwrap();

        assert_eq!(
            counts,
            BTreeMap::from([
                (TrackId("t2".into()), Some(2)),
                (TrackId("t3".into()), None)
            ])
        );
        let requests = server.requests();
        assert_eq!(requests.len() - start, 3);
        for (offset, request) in requests[start..].iter().enumerate() {
            assert_eq!(request.endpoint, "search3");
            let params: Vec<_> = request.query.split('&').collect();
            assert!(params.contains(&"artistCount=0"));
            assert!(params.contains(&"albumCount=0"));
            assert!(params.contains(&format!("songOffset={offset}").as_str()));
        }
    }

    #[test]
    fn startup_refreshes_an_album_with_an_unchanged_count_and_changed_played() {
        let server = server();
        respond_with_normalized_albums(&server, "2024-03-01T00:00:00Z");
        let previous = sync_from(&server, None);
        let start = server.hit_endpoints().len();
        respond_with_normalized_albums(&server, "2024-04-01T00:00:00Z");
        respond_with_album(&server, "a1", &[song("t1", "a1", 1), song("t2", "a1", 1)]);

        let library = sync_from(&server, Some(previous));

        assert_eq!(library.tracks[&TrackId("t2".into())].play_count, Some(1));
        let album = &library.albums[&AlbumId("a1".into())];
        assert_eq!(album.play_count, Some(0));
        assert_eq!(album.played.as_deref(), Some("2024-04-01T00:00:00Z"));
        assert!(!was_walked_since(&server, start));
        assert_eq!(
            server.hit_endpoints()[start..]
                .iter()
                .filter(|endpoint| *endpoint == "getAlbum")
                .count(),
            1
        );
    }

    #[test]
    fn automatic_refresh_returns_changed_track_counts_and_a_new_album_baseline() {
        let server = server();
        respond_with_normalized_albums(&server, "2024-03-01T00:00:00Z");
        let previous = album_stats(&sync_from(&server, None));
        let start = server.hit_endpoints().len();
        respond_with_album_entries(
            &server,
            &[
                listed_album("a1", 2, Some(0), Some("2024-04-01T00:00:00Z")),
                listed_album("a2", 1, None, None),
                listed_album("a3", 1, Some(1), None),
            ],
        );
        respond_with_album(&server, "a1", &[song("t1", "a1", 1), song("t2", "a1", 1)]);

        let changes = block_on(fetch_changed_play_counts(&client(&server), previous)).unwrap();

        assert_eq!(
            changes.album_stats,
            BTreeMap::from([
                (
                    AlbumId("a1".into()),
                    AlbumPlayStats {
                        play_count: Some(0),
                        played: Some("2024-04-01T00:00:00Z".into()),
                    }
                ),
                (AlbumId("a2".into()), AlbumPlayStats::default()),
                (
                    AlbumId("a3".into()),
                    AlbumPlayStats {
                        play_count: Some(1),
                        played: None,
                    }
                ),
            ])
        );
        assert_eq!(
            changes.track_counts,
            BTreeMap::from([
                (TrackId("t1".into()), Some(1)),
                (TrackId("t2".into()), Some(1)),
            ])
        );
        assert_eq!(
            server.hit_endpoints()[start..],
            ["getAlbumList2", "getAlbum"]
        );

        let changes = block_on(fetch_changed_play_counts(
            &client(&server),
            changes.album_stats,
        ))
        .unwrap();
        assert!(changes.track_counts.is_empty());
        assert_eq!(
            server.hit_endpoints()[start..],
            ["getAlbumList2", "getAlbum", "getAlbumList2"]
        );
    }

    #[test]
    fn automatic_refresh_leaves_missing_album_signals_to_direct_reconciliation() {
        let server = server();
        let previous = album_stats(&sync_from(&server, None));
        let start = server.hit_endpoints().len();
        respond_with_album_entries(
            &server,
            &[
                listed_album("a1", 2, Some(0), Some("")),
                listed_album("a2", 1, None, None),
            ],
        );

        let changes = block_on(fetch_changed_play_counts(&client(&server), previous)).unwrap();

        assert!(changes.track_counts.is_empty());
        assert_eq!(changes.album_stats.len(), 2);
        assert_eq!(
            changes.album_stats[&AlbumId("a1".into())].play_count,
            Some(0)
        );
        assert_eq!(server.hit_endpoints()[start..], ["getAlbumList2"]);
    }

    #[test]
    fn excess_changed_albums_are_deferred_to_the_next_poll_without_a_full_sweep() {
        let server = MockServer::spawn();
        let mut previous = BTreeMap::new();
        let albums: Vec<_> = (0..=MAX_ALBUMS_PER_POLL)
            .map(|index| {
                let id = format!("a{index:03}");
                previous.insert(
                    AlbumId(id.as_str().into()),
                    AlbumPlayStats {
                        play_count: Some(1),
                        played: None,
                    },
                );
                respond_with_album(&server, &id, &[song(&format!("t{index}"), &id, 2)]);
                listed_album(&id, 1, Some(2), None)
            })
            .collect();
        respond_with_album_entries(&server, &albums);
        let last_album = AlbumId(format!("a{MAX_ALBUMS_PER_POLL:03}").into());
        let last_track = TrackId(format!("t{MAX_ALBUMS_PER_POLL}").into());

        let first = block_on(fetch_changed_play_counts(&client(&server), previous)).unwrap();
        assert_eq!(first.track_counts.len(), MAX_ALBUMS_PER_POLL);
        assert_eq!(first.album_stats[&last_album].play_count, Some(1));
        assert!(!first.track_counts.contains_key(&last_track));

        let second = block_on(fetch_changed_play_counts(
            &client(&server),
            first.album_stats,
        ))
        .unwrap();
        assert_eq!(second.track_counts, BTreeMap::from([(last_track, Some(2))]));
        assert_eq!(second.album_stats[&last_album].play_count, Some(2));
        assert!(!server.hit_endpoints().iter().any(|e| e == "search3"));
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

//! Scrobbling: telling the server that a track was listened to, once enough of
//! it has been heard.
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use blackbird_state::{TrackId, fetch_changed_play_counts, fetch_track_play_counts};

use crate::{
    Logic, TrackAndPosition,
    error::{LogicError, Named},
    library::PlayCountRead,
    session::{Internal, TaskContext},
};

/// The least listening time that can count as a listen.
const MIN_LISTENING_TIME: Duration = Duration::from_secs(10);

/// The listening time after which a track is scrobbled, however long it is.
/// Shorter tracks are scrobbled after half their duration instead.
const SCROBBLE_THRESHOLD: Duration = Duration::from_secs(30);
const PLAY_COUNT_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);
const FULL_PLAY_COUNT_REFRESH_INTERVAL: Duration = Duration::from_secs(30 * 60);
const FULL_PLAY_COUNT_RETRY_INTERVAL: Duration = Duration::from_secs(15 * 60);
const PLAY_COUNT_REFRESH_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlayCountRefresh {
    Albums,
    AllTracks,
}

#[derive(Default)]
pub(crate) struct PlayCountRefreshSchedule {
    next_poll: Option<Instant>,
    next_full: Option<Instant>,
    in_flight: bool,
}

impl PlayCountRefreshSchedule {
    pub(crate) fn ready(&mut self, now: Instant) {
        self.next_poll = Some(now + PLAY_COUNT_REFRESH_INTERVAL);
        self.next_full = Some(now + FULL_PLAY_COUNT_REFRESH_INTERVAL);
    }

    fn take(&mut self, now: Instant) -> Option<PlayCountRefresh> {
        let next_poll = self.next_poll?;
        if self.in_flight || now < next_poll {
            return None;
        }
        let refresh = if self.next_full.is_some_and(|full| now >= full) {
            PlayCountRefresh::AllTracks
        } else {
            PlayCountRefresh::Albums
        };
        self.in_flight = true;
        Some(refresh)
    }

    pub(crate) fn finished(&mut self, refresh: PlayCountRefresh, succeeded: bool, now: Instant) {
        self.in_flight = false;
        self.next_poll = Some(now + PLAY_COUNT_REFRESH_INTERVAL);
        if refresh == PlayCountRefresh::AllTracks {
            let interval = if succeeded {
                FULL_PLAY_COUNT_REFRESH_INTERVAL
            } else {
                FULL_PLAY_COUNT_RETRY_INTERVAL
            };
            self.next_full = Some(now + interval);
        }
    }
}

/// How much of one listening session of a track has been heard.
#[derive(Debug, Default, Clone)]
pub(crate) struct ScrobbleState {
    /// The track being listened to.
    track_id: Option<TrackId>,
    /// Whether the track has been scrobbled in this listening session.
    has_scrobbled: bool,
    /// How long the track has been heard for, not counting pauses or the
    /// stretches skipped by seeking.
    listening_time: Duration,
    /// The position last observed, from which the next one has played.
    last_position: Duration,
}

impl ScrobbleState {
    /// The start of a new listening session of `track_id`, which starts at
    /// `start_position` (e.g. a restored track resuming where it was left).
    pub fn for_track(track_id: TrackId, start_position: Duration) -> Self {
        Self {
            track_id: Some(track_id),
            last_position: start_position,
            ..Self::default()
        }
    }

    /// Observes that `track_id` was seeked to `position`; the stretch skipped
    /// isn't heard.
    ///
    /// A seek back to the very start is a restart of the track, which begins
    /// a new listening session. Without this, a rewound track that had
    /// already scrobbled would never scrobble again, as the seek does not
    /// start the track anew.
    pub fn seeked(&mut self, track_id: &TrackId, position: Duration) {
        if position == Duration::ZERO {
            *self = Self::for_track(track_id.clone(), Duration::ZERO);
        } else if self.track_id.as_ref() == Some(track_id) {
            self.last_position = position;
        }
    }

    /// Observes that `track_id`, which lasts `duration`, is at `position`.
    /// Returns `true` once per listening session, when the track should be
    /// scrobbled: after at least [`MIN_LISTENING_TIME`] of listening, and
    /// [`SCROBBLE_THRESHOLD`] or half the track, whichever comes first.
    pub fn observe(&mut self, track_id: &TrackId, position: Duration, duration: Duration) -> bool {
        if self.track_id.as_ref() != Some(track_id) || self.has_scrobbled {
            return false;
        }
        // Moving backwards (e.g. a stop rewinding to the start) adds nothing.
        if position >= self.last_position {
            self.listening_time += position - self.last_position;
        }
        self.last_position = position;

        let threshold = SCROBBLE_THRESHOLD.min(duration / 2);
        self.has_scrobbled =
            self.listening_time >= MIN_LISTENING_TIME && self.listening_time >= threshold;
        self.has_scrobbled
    }
}

impl Logic {
    pub(crate) fn poll_play_counts(&mut self) {
        let Some(refresh) = self.session.play_count_refresh.take(Instant::now()) else {
            return;
        };
        let tasks = self.session.tasks.clone();
        let baseline = {
            let st = tasks.read_state();
            st.library.is_loaded().then(|| {
                (refresh == PlayCountRefresh::Albums).then(|| st.library.album_play_stats())
            })
        };
        let Some(baseline) = baseline else {
            self.session
                .play_count_refresh
                .finished(refresh, false, Instant::now());
            return;
        };
        let read = PlayCountRead::next();
        self.spawn(async move {
            let result = tokio::time::timeout(PLAY_COUNT_REFRESH_TIMEOUT, async {
                if let Some(baseline) = baseline {
                    fetch_changed_play_counts(&tasks.client, baseline)
                        .await
                        .map(|changes| (Some(changes.album_stats), changes.track_counts))
                } else {
                    fetch_track_play_counts(&tasks.client)
                        .await
                        .map(|counts| (None, counts))
                }
            })
            .await;
            if tasks.is_retired() {
                return;
            }
            let succeeded = matches!(result, Ok(Ok(_)));
            match result {
                Ok(Ok((albums, tracks))) => {
                    if let Some(mut st) = tasks.write_state() {
                        let before = st.library.generation();
                        st.library.apply_play_counts(read, tracks, albums);
                        if before != st.library.generation() {
                            tasks.notify(Internal::PlayCountsChanged);
                        }
                    }
                }
                Ok(Err(error)) => tracing::warn!("Failed to refresh play counts: {error}"),
                Err(_) => tracing::warn!("Failed to refresh play counts: request timed out"),
            }
            tasks.notify(Internal::PlayCountRefreshFinished { refresh, succeeded });
        });
    }

    pub(crate) fn refresh_playing_track_count(&self, track_id: TrackId) {
        let tasks = self.session.tasks.clone();
        let read = PlayCountRead::next();
        self.spawn(async move {
            refresh_track_count(&tasks, track_id, read, false).await;
        });
    }

    /// Updates the scrobble state for the playing track having reached
    /// `track_and_position`, scrobbling it if it has now been heard enough.
    pub(crate) fn update_scrobble_state(&self, track_and_position: &TrackAndPosition) {
        let TrackAndPosition { track_id, position } = track_and_position;
        let should_scrobble = {
            let mut st = self.write_state();
            let Some(duration) = st.library.track(track_id).and_then(|track| track.duration) else {
                return;
            };
            st.scrobble_state
                .observe(track_id, *position, Duration::from_secs(duration.into()))
        };
        if should_scrobble {
            self.scrobble(track_id.clone());
        }
    }

    /// Scrobbles `track_id`, then re-fetches it to pick up its new play count.
    fn scrobble(&self, track_id: TrackId) {
        tracing::info!("Scrobbling track {track_id}");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let tasks = self.session.tasks.clone();
        self.spawn(async move {
            let track = || Named::track(&track_id, &tasks.read_state().library);
            if let Err(e) = tasks
                .client
                .scrobble(track_id.0.as_str(), Some(timestamp), Some(true))
                .await
            {
                tasks.errors.report(LogicError::ScrobbleFailed {
                    track: track(),
                    error: e.to_string(),
                });
            }

            refresh_track_count(&tasks, track_id, PlayCountRead::next(), true).await;
        });
    }
}

async fn refresh_track_count(
    tasks: &TaskContext,
    track_id: TrackId,
    read: PlayCountRead,
    after_scrobble: bool,
) {
    if tasks.is_retired() {
        return;
    }
    match tasks.client.get_song(track_id.0.as_str()).await {
        Ok(song) => {
            if let Some(mut st) = tasks.write_state() {
                let before = st.library.generation();
                st.library
                    .apply_play_counts(read, [(track_id, song.play_count)], None);
                if before != st.library.generation() {
                    tasks.notify(Internal::PlayCountsChanged);
                }
            }
        }
        Err(error) if after_scrobble => {
            let track = Named::track(&track_id, &tasks.read_state().library);
            tasks.report_unanswered(LogicError::TrackRefreshFailed {
                track,
                error: error.to_string(),
            });
        }
        Err(error) => tracing::debug!("Failed to refresh the play count of {track_id}: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use blackbird_test_support::MockServer;

    use super::*;
    use crate::{LogicArgs, PlaybackToLogicMessage, SortOrder, test_support::raw_library};
    use Event::{At, SeekTo};

    #[test]
    fn automatic_refresh_retries_reconciliation_without_overlapping_requests() {
        let now = Instant::now();
        let mut schedule = PlayCountRefreshSchedule::default();
        assert_eq!(schedule.take(now), None);
        schedule.ready(now);
        assert_eq!(schedule.take(now), None);

        let first = now + PLAY_COUNT_REFRESH_INTERVAL;
        assert_eq!(schedule.take(first), Some(PlayCountRefresh::Albums));
        let reconcile = now + FULL_PLAY_COUNT_REFRESH_INTERVAL;
        assert_eq!(schedule.take(reconcile), None);
        schedule.finished(PlayCountRefresh::Albums, true, first);
        assert_eq!(schedule.take(reconcile), Some(PlayCountRefresh::AllTracks));
        schedule.finished(PlayCountRefresh::AllTracks, false, reconcile);
        assert_eq!(schedule.take(reconcile), None);
        let mut now = reconcile + PLAY_COUNT_REFRESH_INTERVAL;
        let retry = reconcile + FULL_PLAY_COUNT_RETRY_INTERVAL;
        while now < retry {
            assert_eq!(schedule.take(now), Some(PlayCountRefresh::Albums));
            schedule.finished(PlayCountRefresh::Albums, true, now);
            now += PLAY_COUNT_REFRESH_INTERVAL;
        }
        assert_eq!(schedule.take(retry), Some(PlayCountRefresh::AllTracks));
        schedule.finished(PlayCountRefresh::AllTracks, true, retry);
        assert_eq!(
            schedule.take(retry + PLAY_COUNT_REFRESH_INTERVAL),
            Some(PlayCountRefresh::Albums)
        );
    }

    fn tick_until(logic: &mut Logic, mut condition: impl FnMut(&Logic) -> bool) {
        let deadline = Instant::now() + secs(5);
        loop {
            logic.update();
            if condition(logic) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "play count refresh did not finish"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn polls_for_external_plays_and_fetches_a_fresh_count_when_playback_begins() {
        let server = MockServer::spawn();
        server.respond(
            "getAlbumList2",
            r#""albumList2":{"album":[{"id":"a1","name":"Album","songCount":1,"duration":180,"created":"2024-01-01T00:00:00Z","playCount":1}]}"#,
        );
        server.respond(
            "getAlbum",
            r#""album":{"id":"a1","name":"Album","songCount":1,"duration":180,"created":"2024-01-01T00:00:00Z","song":[{"id":"t1","isDir":false,"title":"Track","playCount":2}]}"#,
        );
        server.respond("search3", r#""searchResult3":{}"#);
        server.respond_when(
            "search3",
            "songOffset=0",
            r#""searchResult3":{"song":[{"id":"t1","isDir":false,"title":"Track","playCount":3}]}"#,
        );
        server.respond(
            "getSong",
            r#""song":{"id":"t1","isDir":false,"title":"Track","playCount":4}"#,
        );
        let (mut logic, _receivers) = Logic::new(LogicArgs::for_test(server.base_url()));
        tick_until(&mut logic, |logic| {
            logic.session.play_count_refresh.next_poll.is_some()
        });
        logic.replace_library(raw_library(&[("a1", &["t1"])]));
        let track = TrackId("t1".into());
        let count = |logic: &Logic| logic.library().track(&track).and_then(|t| t.play_count);

        logic.session.play_count_refresh.next_poll = Some(Instant::now());
        tick_until(&mut logic, |logic| {
            count(logic) == Some(2) && !logic.session.play_count_refresh.in_flight
        });

        let now = Instant::now();
        logic.session.play_count_refresh.next_poll = Some(now);
        logic.session.play_count_refresh.next_full = Some(now);
        tick_until(&mut logic, |logic| count(logic) == Some(3));

        logic
            .session
            .tasks
            .playback_events
            .send(PlaybackToLogicMessage::TrackBeganPlaying(track.clone()))
            .unwrap();
        tick_until(&mut logic, |logic| count(logic) == Some(4));
        assert!(!server.hit_endpoints().iter().any(|e| e == "scrobble"));
    }

    #[test]
    fn a_count_refresh_resorts_the_library_without_changing_the_active_queue() {
        let server = MockServer::spawn();
        server.respond("search3", r#""searchResult3":{}"#);
        server.respond_when(
            "search3",
            "songOffset=0",
            r#""searchResult3":{"song":[{"id":"t2","isDir":false,"title":"Track","playCount":4}]}"#,
        );
        let mut args = LogicArgs::for_test(server.base_url());
        args.sort_order = SortOrder::MostPlayed;
        let (mut logic, _receivers) = Logic::new(args);
        tick_until(&mut logic, |logic| {
            logic.session.play_count_refresh.next_poll.is_some()
        });
        let mut raw = raw_library(&[("a1", &["t1"]), ("a2", &["t2"]), ("a3", &["t3"])]);
        let tracks = ["t1", "t2", "t3"].map(|id| TrackId(id.into()));
        for (id, count) in tracks.iter().zip([3, 2, 1]) {
            raw.tracks.get_mut(id).unwrap().play_count = Some(count);
        }
        logic.replace_library(raw);
        logic.set_playing(tracks[0].clone(), secs(12));
        logic.set_queue_order(tracks.to_vec(), 0);
        {
            let mut st = logic.write_state();
            st.queue.claim_target(tracks[0].clone());
            st.queue.set_next_track_appended(tracks[1].clone());
        }

        let now = Instant::now();
        logic.session.play_count_refresh.next_poll = Some(now);
        logic.session.play_count_refresh.next_full = Some(now);
        tick_until(&mut logic, |logic| {
            logic.library().track(&tracks[1]).unwrap().play_count == Some(4)
                && !logic.session.play_count_refresh.in_flight
        });
        let st = logic.read_state();
        assert_eq!(
            st.library.track_ids,
            [tracks[1].clone(), tracks[0].clone(), tracks[2].clone()]
        );
        assert_eq!(st.queue.ordered_tracks(), tracks);
        assert_eq!(st.queue.current(), Some(&tracks[0]));
        assert_eq!(st.queue.next_track(), Some(&tracks[1]));
        assert_eq!(st.queue.next_track_appended(), Some(&tracks[1]));
    }

    fn secs(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[derive(Clone, Copy)]
    enum Event {
        At(u64),
        SeekTo(u64),
    }

    /// A named case: a track's duration, its start position, the events it
    /// goes through, and the events at which it scrobbles.
    type Case = (&'static str, u64, u64, &'static [Event], &'static [usize]);

    /// Plays a track lasting `duration` from `start` through `events`,
    /// returning the indices of the events at which it was scrobbled.
    fn scrobbled_at(duration: u64, start: u64, events: &[Event]) -> Vec<usize> {
        let track_id = TrackId("t".into());
        let mut state = ScrobbleState::for_track(track_id.clone(), secs(start));
        let mut scrobbled = Vec::new();
        for (index, &event) in events.iter().enumerate() {
            match event {
                At(position) => {
                    if state.observe(&track_id, secs(position), secs(duration)) {
                        scrobbled.push(index);
                    }
                }
                SeekTo(position) => state.seeked(&track_id, secs(position)),
            }
        }
        scrobbled
    }

    #[test]
    fn scrobbles_after_enough_listening() {
        let cases: [Case; 8] = [
            (
                "long tracks scrobble at 30 seconds",
                300,
                0,
                &[At(10), At(20), At(29), At(30), At(40)],
                &[3],
            ),
            (
                "short tracks scrobble at half their duration",
                40,
                0,
                &[At(10), At(19), At(20), At(30)],
                &[2],
            ),
            (
                "very short tracks need 10 seconds",
                12,
                0,
                &[At(5), At(6), At(9), At(10)],
                &[3],
            ),
            (
                "backward seeks add nothing",
                300,
                0,
                &[At(20), SeekTo(5), At(5), At(10), At(14)],
                &[],
            ),
            (
                "listening resumes after a backward seek",
                300,
                0,
                &[At(20), SeekTo(5), At(5), At(10), At(15)],
                &[4],
            ),
            (
                "a forward seek adds nothing",
                300,
                0,
                &[At(5), SeekTo(180), At(181), At(190)],
                &[],
            ),
            (
                "a restored track counts from its start position",
                300,
                120,
                &[At(121), At(149), At(150)],
                &[2],
            ),
            (
                "a seek to the start begins a new session",
                300,
                0,
                &[At(30), SeekTo(0), At(10), At(30)],
                &[0, 3],
            ),
        ];
        for (name, duration, start, events, expected) in cases {
            assert_eq!(scrobbled_at(duration, start, events), expected, "{name}");
        }
    }

    #[test]
    fn a_track_scrobbles_once_per_session() {
        let track_id = TrackId("t".into());
        let mut state = ScrobbleState::for_track(track_id.clone(), Duration::ZERO);
        assert!(state.observe(&track_id, secs(30), secs(300)));
        assert!(!state.observe(&track_id, secs(60), secs(300)));
    }

    #[test]
    fn other_tracks_are_ignored() {
        let mut state = ScrobbleState::for_track(TrackId("t".into()), Duration::ZERO);
        assert!(!state.observe(&TrackId("other".into()), secs(60), secs(300)));
    }
}

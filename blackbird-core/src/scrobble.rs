//! Scrobbling: telling the server that a track was listened to, once enough of
//! it has been heard.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use blackbird_state::TrackId;

use crate::{
    Logic, TrackAndPosition,
    error::{LogicError, Named},
};

/// The least listening time that can count as a listen.
const MIN_LISTENING_TIME: Duration = Duration::from_secs(10);

/// The listening time after which a track is scrobbled, however long it is.
/// Shorter tracks are scrobbled after half their duration instead.
const SCROBBLE_THRESHOLD: Duration = Duration::from_secs(30);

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

            match tasks.client.get_song(track_id.0.as_str()).await {
                Ok(child) => {
                    if let Some(mut st) = tasks.write_state() {
                        st.library.update_track(child.into());
                    }
                }
                Err(e) => tasks.errors.report(LogicError::TrackRefreshFailed {
                    track: track(),
                    error: e.to_string(),
                }),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Event::{At, SeekTo};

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

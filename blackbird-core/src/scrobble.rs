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
    /// The position last observed, to tell playback from backward seeks.
    last_position: Duration,
}

impl ScrobbleState {
    /// The start of a new listening session of `track_id`.
    pub fn for_track(track_id: TrackId) -> Self {
        Self {
            track_id: Some(track_id),
            ..Self::default()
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
        // Moving backwards is a seek, which adds nothing; anything else
        // counts as listening.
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

    fn secs(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    /// Observes `positions` of a track lasting `duration`, returning the
    /// observation at which it was scrobbled, if any.
    fn scrobbled_at(duration: u64, positions: &[u64]) -> Option<usize> {
        let track_id = TrackId("t".into());
        let mut state = ScrobbleState::for_track(track_id.clone());
        positions
            .iter()
            .position(|&position| state.observe(&track_id, secs(position), secs(duration)))
    }

    #[test]
    fn scrobbles_after_enough_listening() {
        let cases: [(&str, u64, &[u64], Option<usize>); 5] = [
            (
                "long tracks scrobble at 30 seconds",
                300,
                &[10, 20, 29, 30, 40],
                Some(3),
            ),
            (
                "short tracks scrobble at half their duration",
                40,
                &[10, 19, 20, 30],
                Some(2),
            ),
            (
                "very short tracks need 10 seconds",
                12,
                &[5, 6, 9, 10],
                Some(3),
            ),
            ("backward seeks add nothing", 300, &[20, 5, 10, 14], None),
            (
                "listening resumes after a backward seek",
                300,
                &[20, 5, 10, 15],
                Some(3),
            ),
        ];
        for (name, duration, positions, expected) in cases {
            assert_eq!(scrobbled_at(duration, positions), expected, "{name}");
        }
    }

    #[test]
    fn a_track_scrobbles_once_per_session() {
        let track_id = TrackId("t".into());
        let mut state = ScrobbleState::for_track(track_id.clone());
        assert!(state.observe(&track_id, secs(30), secs(300)));
        assert!(!state.observe(&track_id, secs(60), secs(300)));
    }

    #[test]
    fn other_tracks_are_ignored() {
        let mut state = ScrobbleState::for_track(TrackId("t".into()));
        assert!(!state.observe(&TrackId("other".into()), secs(60), secs(300)));
    }
}

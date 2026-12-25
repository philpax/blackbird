//! The status and position of playback, for platforms that ask for the
//! position between updates or have to be told when it is off.

use std::time::{Duration, Instant};

use crate::{Metadata, PlaybackStatus};

pub(crate) struct Playback {
    /// The track's id and duration.
    track: Option<(String, Option<Duration>)>,
    status: PlaybackStatus,
    /// The position as of `position_at`, from which it advances while
    /// playing.
    position: Duration,
    position_at: Instant,
}

impl Playback {
    pub fn new(now: Instant) -> Self {
        Self {
            track: None,
            status: PlaybackStatus::Stopped,
            position: Duration::ZERO,
            position_at: now,
        }
    }

    /// Takes the track from its metadata. A different track starts from its
    /// beginning, until its position is set.
    pub fn set_track(&mut self, track: Option<&Metadata>, now: Instant) {
        let track = track.map(|track| (track.track_id.clone(), track.duration));
        let id = |track: &Option<(String, _)>| track.as_ref().map(|(id, _)| id.clone());
        if id(&track) != id(&self.track) {
            self.set_position(Duration::ZERO, now);
        }
        self.track = track;
    }

    pub fn set_status(&mut self, status: PlaybackStatus, now: Instant) {
        let position = match status {
            PlaybackStatus::Stopped => Duration::ZERO,
            PlaybackStatus::Playing | PlaybackStatus::Paused => self.position(now),
        };
        self.set_position(position, now);
        self.status = status;
    }

    pub fn set_position(&mut self, position: Duration, now: Instant) {
        self.position = position;
        self.position_at = now;
    }

    pub fn status(&self) -> PlaybackStatus {
        self.status
    }

    pub fn position(&self, now: Instant) -> Duration {
        let position = match self.status {
            PlaybackStatus::Playing => {
                self.position + now.saturating_duration_since(self.position_at)
            }
            PlaybackStatus::Paused | PlaybackStatus::Stopped => self.position,
        };
        match self.track {
            Some((_, Some(duration))) => position.min(duration),
            _ => position,
        }
    }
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

    fn playing(id: &str, now: Instant) -> Playback {
        let mut playback = Playback::new(now);
        playback.set_track(Some(&track(id)), now);
        playback.set_status(PlaybackStatus::Playing, now);
        playback
    }

    #[test]
    fn position_advances_only_while_playing() {
        let start = Instant::now();
        let mut playback = playing("a", start);
        playback.set_position(10 * SECOND, start);
        assert_eq!(playback.position(start + 5 * SECOND), 15 * SECOND);

        playback.set_status(PlaybackStatus::Paused, start + 5 * SECOND);
        assert_eq!(playback.position(start + 50 * SECOND), 15 * SECOND);

        playback.set_status(PlaybackStatus::Playing, start + 50 * SECOND);
        assert_eq!(playback.position(start + 51 * SECOND), 16 * SECOND);
    }

    #[test]
    fn position_stops_at_the_end_of_the_track() {
        let start = Instant::now();
        let playback = playing("a", start);
        assert_eq!(playback.position(start + 500 * SECOND), 100 * SECOND);
    }

    #[test]
    fn position_restarts_with_another_track_but_not_with_new_metadata() {
        let start = Instant::now();
        let mut playback = playing("a", start);
        playback.set_position(10 * SECOND, start);

        let starred = Metadata {
            user_rating: Some(1.0),
            ..track("a")
        };
        playback.set_track(Some(&starred), start);
        assert_eq!(playback.position(start), 10 * SECOND);

        playback.set_track(Some(&track("b")), start);
        assert_eq!(playback.position(start), Duration::ZERO);
    }
}

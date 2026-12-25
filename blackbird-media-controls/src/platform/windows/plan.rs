//! What the system has to be told, and when. Nothing here is specific to
//! Windows' types, so it is tested on every platform.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{Metadata, PlaybackStatus, PositionChange, playback::Playback};

/// How often the system is told a position that it could have worked out
/// itself, as its documentation asks for.
const TIMELINE_INTERVAL: Duration = Duration::from_secs(5);

/// How far the position may be from where the system expects it before it is
/// told at once, such as after playback stalled.
const MAX_DRIFT: Duration = Duration::from_secs(1);

/// A change made by the application.
pub(super) enum Update {
    /// Boxed, as it is far larger than the others.
    Metadata(Option<Box<Metadata>>),
    Status(PlaybackStatus),
    Position(Duration, PositionChange),
}

/// What the system has to be told.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Changes {
    /// The display is to be replaced, with [`Plan::metadata`].
    pub display: bool,
    pub status: Option<PlaybackStatus>,
    pub timeline: Option<Timeline>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Timeline {
    pub position: Duration,
    /// Zero if it isn't known, which hides the timeline.
    pub duration: Duration,
}

/// Collects the application's updates into changes for the system.
pub(super) struct Plan {
    metadata: Option<Metadata>,
    playback: Playback,
    display_changed: bool,
    status_changed: bool,
    timeline_changed: bool,
    timeline_sent_at: Instant,
    /// The cover file that was last read, successfully or not.
    cover_read: Option<PathBuf>,
}

impl Plan {
    /// Starts with everything to be told, so that the system doesn't show
    /// what it had before.
    pub fn new(now: Instant) -> Self {
        Self {
            metadata: None,
            playback: Playback::new(now),
            display_changed: true,
            status_changed: true,
            timeline_changed: true,
            timeline_sent_at: now,
            cover_read: None,
        }
    }

    pub fn apply(&mut self, update: Update, now: Instant) {
        match update {
            Update::Metadata(metadata) => {
                self.display_changed |=
                    displayed(metadata.as_deref()) != displayed(self.metadata.as_ref());
                self.timeline_changed |=
                    timed(metadata.as_deref()) != timed(self.metadata.as_ref());
                self.playback.set_track(metadata.as_deref(), now);
                self.metadata = metadata.map(|metadata| *metadata);
            }
            Update::Status(status) => {
                self.playback.set_status(status, now);
                self.status_changed = true;
                self.timeline_changed = true;
            }
            Update::Position(position, change) => {
                let drift = self.playback.position(now).abs_diff(position);
                let due = now.saturating_duration_since(self.timeline_sent_at) >= TIMELINE_INTERVAL;
                self.timeline_changed |=
                    change == PositionChange::Seeked || drift > MAX_DRIFT || due;
                self.playback.set_position(position, now);
            }
        }
    }

    /// Takes the changes since the last call.
    pub fn take_changes(&mut self, now: Instant) -> Changes {
        let changes = Changes {
            display: self.display_changed,
            status: self.status_changed.then(|| self.playback.status()),
            timeline: self.timeline_changed.then(|| Timeline {
                position: self.playback.position(now),
                duration: self.duration(),
            }),
        };
        if self.timeline_changed {
            self.timeline_sent_at = now;
        }
        self.display_changed = false;
        self.status_changed = false;
        self.timeline_changed = false;
        changes
    }

    pub fn metadata(&self) -> Option<&Metadata> {
        self.metadata.as_ref()
    }

    fn duration(&self) -> Duration {
        self.metadata
            .as_ref()
            .and_then(|metadata| metadata.duration)
            .unwrap_or_default()
    }

    /// The cover file of the track.
    pub fn cover(&self) -> Option<&Path> {
        self.metadata.as_ref()?.cover.as_deref()
    }

    /// The cover file to read next. The display is shown without it until
    /// then.
    pub fn cover_to_read(&self) -> Option<PathBuf> {
        self.cover()
            .filter(|cover| self.cover_read.as_deref() != Some(cover))
            .map(Path::to_owned)
    }

    /// Notes that `cover` was read, successfully or not. It only changes the
    /// display if it is still the track's by now, and a file that couldn't be
    /// read isn't tried again until another has been.
    pub fn cover_was_read(&mut self, cover: PathBuf, successfully: bool) {
        self.display_changed |= successfully && self.cover() == Some(&cover);
        self.cover_read = Some(cover);
    }
}

/// The metadata that the system has a place for. Changes to the rest needn't
/// redraw the display.
fn displayed(metadata: Option<&Metadata>) -> Option<[Option<&str>; 5]> {
    metadata.map(|metadata| {
        [
            metadata.title.as_deref(),
            metadata.artist.as_deref(),
            metadata.album.as_deref(),
            metadata.album_artist.as_deref(),
            metadata.cover.as_deref().and_then(Path::to_str),
        ]
    })
}

/// The metadata that the timeline depends on.
fn timed(metadata: Option<&Metadata>) -> Option<(&str, Option<Duration>)> {
    metadata.map(|metadata| (metadata.track_id.as_str(), metadata.duration))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn track(id: &str) -> Metadata {
        Metadata {
            track_id: id.to_owned(),
            title: Some(format!("Track {id}")),
            duration: Some(100 * SECOND),
            ..Metadata::default()
        }
    }

    fn with_cover(id: &str, cover: &str) -> Metadata {
        Metadata {
            cover: Some(cover.into()),
            ..track(id)
        }
    }

    /// A plan playing `metadata`, with nothing left to tell the system.
    fn playing(metadata: Metadata, now: Instant) -> Plan {
        let mut plan = Plan::new(now);
        plan.apply(Update::Metadata(Some(metadata.into())), now);
        plan.apply(Update::Status(PlaybackStatus::Playing), now);
        plan.take_changes(now);
        plan
    }

    fn played(position: Duration) -> Update {
        Update::Position(position, PositionChange::Played)
    }

    #[test]
    fn the_first_changes_clear_what_was_there() {
        let now = Instant::now();
        let changes = Plan::new(now).take_changes(now);
        assert!(changes.display);
        assert_eq!(changes.status, Some(PlaybackStatus::Stopped));
        assert_eq!(
            changes.timeline,
            Some(Timeline {
                position: Duration::ZERO,
                duration: Duration::ZERO,
            })
        );
    }

    #[test]
    fn changes_are_taken_once() {
        let now = Instant::now();
        let mut plan = playing(track("a"), now);
        assert_eq!(plan.take_changes(now), Changes::default());
    }

    #[test]
    fn metadata_the_system_has_no_place_for_changes_nothing() {
        let now = Instant::now();
        let mut plan = playing(track("a"), now);
        let starred = Metadata {
            user_rating: Some(1.0),
            play_count: Some(5),
            ..track("a")
        };
        plan.apply(Update::Metadata(Some(starred.into())), now);
        assert_eq!(plan.take_changes(now), Changes::default());
    }

    #[test]
    fn pausing_keeps_the_position() {
        let start = Instant::now();
        let mut plan = playing(track("a"), start);
        let now = start + 30 * SECOND;
        plan.apply(Update::Status(PlaybackStatus::Paused), now);
        let changes = plan.take_changes(now);
        assert_eq!(changes.status, Some(PlaybackStatus::Paused));
        assert_eq!(changes.timeline.unwrap().position, 30 * SECOND);
        assert!(!changes.display);
    }

    #[test]
    fn a_position_is_sent_when_it_is_due_or_unexpected() {
        let start = Instant::now();
        let mut plan = playing(track("a"), start);
        let mut sent = |update, seconds: u32| {
            let now = start + seconds * SECOND;
            plan.apply(update, now);
            plan.take_changes(now).timeline.map(|t| t.position)
        };
        assert_eq!(sent(played(2 * SECOND), 2), None);
        assert_eq!(sent(played(5 * SECOND), 5), Some(5 * SECOND));
        // Playback stalled for two seconds.
        assert_eq!(sent(played(5 * SECOND), 7), Some(5 * SECOND));
        let seeked = Update::Position(5 * SECOND, PositionChange::Seeked);
        assert_eq!(sent(seeked, 7), Some(5 * SECOND));
    }

    #[test]
    fn a_track_without_a_duration_has_no_timeline() {
        let now = Instant::now();
        let mut plan = playing(track("a"), now);
        let endless = Metadata {
            duration: None,
            ..track("b")
        };
        plan.apply(Update::Metadata(Some(endless.into())), now);
        let timeline = plan.take_changes(now).timeline.unwrap();
        assert_eq!(timeline.duration, Duration::ZERO);
    }

    #[test]
    fn a_cover_is_shown_once_it_has_been_read() {
        let now = Instant::now();
        let mut plan = playing(with_cover("a", "a.png"), now);
        let cover = plan.cover_to_read().unwrap();
        plan.cover_was_read(cover, true);
        assert!(plan.take_changes(now).display);
        assert_eq!(plan.cover_to_read(), None);
    }

    /// The track changes while its cover is being read.
    #[test]
    fn a_cover_read_too_late_is_not_shown() {
        let now = Instant::now();
        let mut plan = playing(with_cover("a", "a.png"), now);
        let cover = plan.cover_to_read().unwrap();
        plan.apply(Update::Metadata(Some(track("b").into())), now);
        plan.take_changes(now);

        plan.cover_was_read(cover, true);
        assert_eq!(plan.take_changes(now), Changes::default());
        assert_eq!(plan.cover(), None);
        assert_eq!(plan.cover_to_read(), None);
    }

    #[test]
    fn a_cover_that_cant_be_read_is_not_retried() {
        let now = Instant::now();
        let mut plan = playing(with_cover("a", "a.png"), now);
        let cover = plan.cover_to_read().unwrap();
        plan.cover_was_read(cover, false);
        assert_eq!(plan.take_changes(now), Changes::default());
        assert_eq!(plan.cover_to_read(), None);
    }

    #[test]
    fn stopping_clears_the_display() {
        let now = Instant::now();
        let mut plan = playing(track("a"), now);
        plan.apply(Update::Metadata(None), now);
        assert!(plan.take_changes(now).display);
        assert!(plan.metadata().is_none());
    }
}

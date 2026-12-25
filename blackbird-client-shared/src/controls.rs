//! Blackbird's side of the system's media controls: global playback keys, and
//! the system's now-playing display.
//!
//! The controls forward the system's commands to [`Logic`] as transport
//! requests. What the system shows is derived from the `Logic` on each
//! [`Controls::update`], and sent when it differs from what was sent last, so
//! anything that changes about the playing track (a star, a play count, a
//! cover that has loaded, or a colour) reaches the system by itself.

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use blackbird_core::{
    Logic, LogicRequestHandle, LogicRequestMessage, PlaybackState, PlaybackToLogicMessage,
    PlaybackToLogicRx, TrackDisplayDetails,
};
use blackbird_media_controls::{
    Command, Config, CustomValue, Error, MediaControls, Metadata, PlaybackStatus, PositionChange,
};

use crate::{
    cover_file::{Cover, CoverFile},
    style::{Hsv, Style, hsv_to_rgb, string_to_hsv},
};

pub struct Controls {
    controls: MediaControls,
    playback_to_logic_rx: PlaybackToLogicRx,
    cover_file: CoverFile,
    /// What the system was last given.
    metadata: Option<Metadata>,
    status: PlaybackStatus,
}

impl Controls {
    /// Registers with the system. The playing track's cover is kept in
    /// `cover_dir`, for the system to read.
    pub fn new(
        playback_to_logic_rx: PlaybackToLogicRx,
        logic_request: LogicRequestHandle,
        cover_dir: PathBuf,
    ) -> Result<Self, Error> {
        let config = Config {
            name: "blackbird",
            display_name: "Blackbird Music Player",
        };
        let controls = MediaControls::new(config, move |command| {
            logic_request.send(request(command));
        })?;
        Ok(Self {
            controls,
            playback_to_logic_rx,
            cover_file: CoverFile::new(cover_dir),
            metadata: None,
            status: PlaybackStatus::Stopped,
        })
    }

    /// Brings the system up to date with `logic`. `cover` is the playing
    /// track's cover, once it has loaded.
    pub fn update(&mut self, logic: &Logic, style: &Style, cover: Option<Cover<'_>>) {
        let status = status(logic.get_playback_state());
        // The track stays loaded when stopped, but nothing is playing.
        let details = (status != PlaybackStatus::Stopped)
            .then(|| logic.get_track_display_details())
            .flatten();

        let metadata = details.as_ref().map(|details| {
            let album_starred = logic
                .library()
                .album(&details.album_id)
                .is_some_and(|album| album.starred);
            let cover = cover.and_then(|cover| self.cover_file.path(cover));
            metadata(details, album_starred, style, cover)
        });
        if metadata != self.metadata {
            self.controls.set_metadata(metadata.clone());
            self.metadata = metadata;
        }
        if status != self.status {
            self.controls.set_status(status);
            self.status = status;
        }

        while let Ok(event) = self.playback_to_logic_rx.try_recv() {
            let (track, change) = match event {
                // The system expects a track to start from its beginning.
                PlaybackToLogicMessage::TrackStarted(track) if track.position.is_zero() => {
                    (track, PositionChange::Played)
                }
                PlaybackToLogicMessage::PositionChanged(track) => (track, PositionChange::Played),
                PlaybackToLogicMessage::TrackStarted(track)
                | PlaybackToLogicMessage::Seeked(track) => (track, PositionChange::Seeked),
                PlaybackToLogicMessage::PlaybackStateChanged(_)
                | PlaybackToLogicMessage::TrackBeganPlaying(_)
                | PlaybackToLogicMessage::TrackEnded
                | PlaybackToLogicMessage::FailedToPlayTrack(..)
                | PlaybackToLogicMessage::FailedToQueueNextTrack(..)
                | PlaybackToLogicMessage::AudioUnavailable(..) => continue,
            };
            // An event can be about a track that has been replaced since.
            if details
                .as_ref()
                .is_some_and(|details| details.track_id == track.track_id)
            {
                self.controls.set_position(track.position, change);
            }
        }
    }
}

/// The request that carries out `command`.
fn request(command: Command) -> LogicRequestMessage {
    match command {
        Command::Play => LogicRequestMessage::PlayCurrent,
        Command::Pause => LogicRequestMessage::PauseCurrent,
        Command::PlayPause => LogicRequestMessage::ToggleCurrent,
        Command::Stop => LogicRequestMessage::StopCurrent,
        Command::Next => LogicRequestMessage::Next,
        Command::Previous => LogicRequestMessage::Previous,
        Command::SeekForward(by) => LogicRequestMessage::SeekBy {
            seconds: whole_seconds(by),
        },
        Command::SeekBackward(by) => LogicRequestMessage::SeekBy {
            seconds: -whole_seconds(by),
        },
        Command::SeekTo(position) => LogicRequestMessage::Seek(position),
    }
}

/// `duration` in the seconds that seeks are requested in, rounded up so that
/// a short seek isn't lost.
fn whole_seconds(duration: Duration) -> i64 {
    duration
        .as_millis()
        .div_ceil(1000)
        .try_into()
        .unwrap_or(i64::MAX)
}

fn status(state: PlaybackState) -> PlaybackStatus {
    match state {
        PlaybackState::Playing => PlaybackStatus::Playing,
        PlaybackState::Paused => PlaybackStatus::Paused,
        PlaybackState::Stopped => PlaybackStatus::Stopped,
    }
}

/// What the system is told about a track. The custom fields let a program
/// draw it the way the now-playing bar does.
fn metadata(
    details: &TrackDisplayDetails,
    album_starred: bool,
    style: &Style,
    cover: Option<PathBuf>,
) -> Metadata {
    let colors = [
        ("title", style.now_playing.track_name_playing),
        ("album", style.library.album),
        ("artist", string_to_hsv(details.artist())),
        ("albumArtist", string_to_hsv(&details.album_artist)),
        ("playCount", style.library.track_number),
        ("heart", style.general.heart),
        ("dim", style.general.dim),
    ];
    Metadata {
        track_id: details.track_id.0.to_string(),
        title: Some(details.track_title.to_string()),
        artist: Some(details.artist().to_owned()),
        album: Some(details.album_name.to_string()),
        album_artist: Some(details.album_artist.to_string()),
        duration: details.track_duration,
        cover,
        play_count: details.play_count,
        user_rating: details.starred.then_some(1.0),
        custom: BTreeMap::from([
            (
                "blackbird:albumStarred".to_owned(),
                CustomValue::Bool(album_starred),
            ),
            (
                "blackbird:colors".to_owned(),
                CustomValue::Map(
                    colors
                        .into_iter()
                        .map(|(role, color)| (role.to_owned(), hex(color)))
                        .collect(),
                ),
            ),
        ]),
    }
}

fn hex(color: Hsv) -> String {
    let rgb = hsv_to_rgb(color);
    format!("#{:02x}{:02x}{:02x}", rgb.r, rgb.g, rgb.b)
}

#[cfg(test)]
mod tests {
    use blackbird_core::blackbird_state::{AlbumId, TrackId};

    use super::*;

    fn details() -> TrackDisplayDetails {
        TrackDisplayDetails {
            album_id: AlbumId("album".into()),
            album_name: "Album".into(),
            album_artist: "Artist".into(),
            cover_art_id: None,
            track_id: TrackId("track".into()),
            track_title: "Title".into(),
            track_artist: Some("Guest".into()),
            track_duration: Some(Duration::from_secs(200)),
            track_position: Duration::ZERO,
            starred: true,
            play_count: Some(3),
        }
    }

    fn colors(metadata: &Metadata) -> &BTreeMap<String, String> {
        match &metadata.custom["blackbird:colors"] {
            CustomValue::Map(colors) => colors,
            other => panic!("not a map: {other:?}"),
        }
    }

    #[test]
    fn a_guest_is_the_artist_beside_the_albums() {
        let published = metadata(&details(), false, &Style::default(), None);
        assert_eq!(published.artist.as_deref(), Some("Guest"));
        assert_eq!(published.album_artist.as_deref(), Some("Artist"));
        let colors = colors(&published);
        assert_ne!(colors["artist"], colors["albumArtist"]);
    }

    #[test]
    fn a_track_without_an_artist_has_the_albums() {
        let details = TrackDisplayDetails {
            track_artist: None,
            ..details()
        };
        let published = metadata(&details, false, &Style::default(), None);
        assert_eq!(published.artist.as_deref(), Some("Artist"));
        let colors = colors(&published);
        assert_eq!(colors["artist"], colors["albumArtist"]);
    }

    /// A rating of zero would say that the user dislikes the track.
    #[test]
    fn only_a_starred_track_is_rated() {
        let rating = |starred| {
            let details = TrackDisplayDetails {
                starred,
                ..details()
            };
            metadata(&details, false, &Style::default(), None).user_rating
        };
        assert_eq!(rating(true), Some(1.0));
        assert_eq!(rating(false), None);
    }

    #[test]
    fn colors_follow_the_style() {
        let mut style = Style::default();
        style.library.album = [0.0, 1.0, 1.0];
        let published = metadata(&details(), true, &style, None);
        assert_eq!(colors(&published)["album"], "#ff0000");
        assert_eq!(
            published.custom["blackbird:albumStarred"],
            CustomValue::Bool(true)
        );
    }

    #[test]
    fn a_short_seek_moves_by_a_second() {
        assert_eq!(whole_seconds(Duration::from_millis(200)), 1);
        assert_eq!(whole_seconds(Duration::from_secs(5)), 5);
    }
}

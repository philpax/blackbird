//! The playing track's lyrics: when to fetch them, what was fetched, and
//! the line being sung.

use std::time::Duration;

use blackbird_core::{LyricLine, Lyrics, LyricsData, blackbird_state::TrackId};

use crate::per_track::{ForTrack, PerTrack};

/// Find the index of the current lyrics line based on playback position.
/// Returns 0 for unsynced lyrics or if no line matches.
pub fn find_current_lyrics_line(lyrics: &Lyrics, playback_position: Option<Duration>) -> usize {
    if !lyrics.synced {
        return 0;
    }
    let position = playback_position.unwrap_or_default();
    lyrics
        .lines
        .iter()
        .enumerate()
        .rev()
        .find(|(_, line)| line.start.unwrap_or_default() <= position)
        .map(|(idx, _)| idx)
        .unwrap_or(0)
}

/// What [`LyricsState`] has for a track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TrackLyrics<'a> {
    /// The track's lyrics are being fetched, or are about to be: the state
    /// holds another track's.
    Loading,
    /// The track's lyrics, which have at least one line.
    Loaded(&'a Lyrics),
    /// The track has no lyrics, or no track is playing.
    Unavailable,
}

/// The lyrics of one track: the playing track's once they have been
/// requested for it (`None` if it has none). A frontend asks
/// [`wants_fetch`](PerTrack::wants_fetch) for the playing track whenever it
/// shows lyrics, and reads them through [`lyrics`](PerTrack::lyrics).
pub type LyricsState = PerTrack<Option<Lyrics>>;

impl LyricsState {
    /// Takes the lyrics fetched for a track, if they are for the track
    /// being fetched for; a stale response for an earlier track is ignored.
    pub fn on_lyrics_loaded(&mut self, loaded: &LyricsData) {
        self.on_loaded(&loaded.track_id, loaded.lyrics.clone());
    }

    /// What is known of the lyrics of `track_id`, the playing track.
    pub fn lyrics(&self, track_id: Option<&TrackId>) -> TrackLyrics<'_> {
        match self.get(track_id) {
            ForTrack::Loading => TrackLyrics::Loading,
            ForTrack::Loaded(Some(lyrics)) if !lyrics.lines.is_empty() => {
                TrackLyrics::Loaded(lyrics)
            }
            ForTrack::Loaded(_) | ForTrack::NoTrack => TrackLyrics::Unavailable,
        }
    }

    /// The synced lyrics of `track_id`, if they are loaded.
    fn synced(&self, track_id: Option<&TrackId>) -> Option<&Lyrics> {
        match self.lyrics(track_id) {
            TrackLyrics::Loaded(lyrics) if lyrics.synced => Some(lyrics),
            _ => None,
        }
    }

    /// Returns `true` if the loaded lyrics of `track_id` are synced, meaning
    /// the inline lyrics block should be visible.
    pub fn has_synced_lyrics(&self, track_id: Option<&TrackId>) -> bool {
        self.synced(track_id).is_some()
    }

    /// Returns the synced line of `track_id` at `position`, or `None` if
    /// that line's text is empty (an instrumental break, etc.). Callers
    /// should check [`has_synced_lyrics`](Self::has_synced_lyrics) first to
    /// decide whether to show the inline lyrics block at all.
    pub fn current_inline_line(
        &self,
        track_id: Option<&TrackId>,
        position: Option<Duration>,
    ) -> Option<&LyricLine> {
        let lyrics = self.synced(track_id)?;
        position?;
        let line = &lyrics.lines[find_current_lyrics_line(lyrics, position)];
        (!line.text.trim().is_empty()).then_some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str) -> TrackId {
        TrackId(id.into())
    }

    fn synced(text: &str) -> Lyrics {
        Lyrics {
            synced: true,
            lines: vec![LyricLine {
                start: Some(Duration::ZERO),
                text: text.to_string(),
            }],
        }
    }

    fn load(state: &mut LyricsState, id: &str, lyrics: Option<Lyrics>) {
        state.on_lyrics_loaded(&LyricsData {
            track_id: track(id),
            lyrics,
        });
    }

    /// Lyrics held for one track are never given out for another, even
    /// before the other's fetch has started.
    #[test]
    fn another_tracks_lyrics_are_not_shown() {
        let mut state = LyricsState::default();
        state.wants_fetch(&track("a"));
        load(&mut state, "a", Some(synced("first")));
        assert!(matches!(
            state.lyrics(Some(&track("a"))),
            TrackLyrics::Loaded(_)
        ));
        assert!(state.has_synced_lyrics(Some(&track("a"))));

        assert_eq!(state.lyrics(Some(&track("b"))), TrackLyrics::Loading);
        assert!(!state.has_synced_lyrics(Some(&track("b"))));
        assert_eq!(
            state.current_inline_line(Some(&track("b")), Some(Duration::ZERO)),
            None
        );
        assert_eq!(state.lyrics(None), TrackLyrics::Unavailable);
    }

    /// A track without lyrics, or whose lyrics have no lines, has none to
    /// show.
    #[test]
    fn missing_or_empty_lyrics_are_unavailable() {
        let mut state = LyricsState::default();
        state.wants_fetch(&track("a"));
        load(&mut state, "a", None);
        assert_eq!(state.lyrics(Some(&track("a"))), TrackLyrics::Unavailable);

        state.wants_fetch(&track("b"));
        load(
            &mut state,
            "b",
            Some(Lyrics {
                synced: false,
                lines: vec![],
            }),
        );
        assert_eq!(state.lyrics(Some(&track("b"))), TrackLyrics::Unavailable);
    }
}

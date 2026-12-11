//! Lyrics as frontends show them, built from the server's structured lyrics.
use std::time::Duration;

use blackbird_subsonic as bs;

/// The lyrics of a track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lyrics {
    /// Whether the lines are timed, so that the current line can follow
    /// playback.
    pub synced: bool,
    pub lines: Vec<LyricLine>,
}

/// A line of lyrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricLine {
    /// When the line is sung, with the server's offset for the lyrics
    /// already applied. `None` for lines without timing.
    pub start: Option<Duration>,
    pub text: String,
}

impl Lyrics {
    /// Picks the lyrics to show from those the server has for a track: the
    /// first synced lyrics, or failing that the first lyrics.
    pub(crate) fn choose(mut list: bs::LyricsList) -> Option<Self> {
        let lyrics = &mut list.structured_lyrics;
        let chosen = match lyrics.iter().position(|l| l.synced) {
            Some(index) => lyrics.swap_remove(index),
            None => lyrics.drain(..).next()?,
        };
        Some(Self::from(chosen))
    }
}

impl From<bs::StructuredLyrics> for Lyrics {
    fn from(lyrics: bs::StructuredLyrics) -> Self {
        // A positive offset shows the lyrics sooner (OpenSubsonic).
        let offset_ms = lyrics.offset.unwrap_or(0);
        let lines = lyrics
            .line
            .into_iter()
            .map(|line| LyricLine {
                start: line.start.map(|start_ms| {
                    Duration::from_millis(start_ms.saturating_sub(offset_ms).max(0) as u64)
                }),
                text: line.value,
            })
            .collect();
        Self {
            synced: lyrics.synced,
            lines,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn structured(
        synced: bool,
        offset: Option<i64>,
        starts: &[Option<i64>],
    ) -> bs::StructuredLyrics {
        bs::StructuredLyrics {
            display_artist: None,
            display_title: None,
            lang: None,
            offset,
            synced,
            line: starts
                .iter()
                .enumerate()
                .map(|(i, start)| bs::LyricLine {
                    start: *start,
                    value: format!("line {i}"),
                })
                .collect(),
        }
    }

    #[test]
    fn the_offset_moves_every_line_and_clamps_at_zero() {
        let lyrics = Lyrics::from(structured(true, Some(500), &[Some(200), Some(1500), None]));
        let starts: Vec<_> = lyrics.lines.iter().map(|l| l.start).collect();
        assert_eq!(
            starts,
            [
                Some(Duration::ZERO),
                Some(Duration::from_millis(1000)),
                None
            ]
        );
        assert_eq!(lyrics.lines[1].text, "line 1");
    }

    #[test]
    fn a_negative_offset_shows_lines_later() {
        let lyrics = Lyrics::from(structured(true, Some(-250), &[Some(1000)]));
        assert_eq!(lyrics.lines[0].start, Some(Duration::from_millis(1250)));
    }

    #[test]
    fn synced_lyrics_are_preferred() {
        let list = bs::LyricsList {
            structured_lyrics: vec![
                structured(false, None, &[None]),
                structured(true, None, &[Some(0)]),
            ],
        };
        assert!(Lyrics::choose(list).unwrap().synced);
    }

    #[test]
    fn unsynced_lyrics_are_used_when_nothing_is_synced() {
        let list = bs::LyricsList {
            structured_lyrics: vec![structured(false, None, &[None])],
        };
        assert!(!Lyrics::choose(list).unwrap().synced);
        assert!(
            Lyrics::choose(bs::LyricsList {
                structured_lyrics: vec![]
            })
            .is_none()
        );
    }
}

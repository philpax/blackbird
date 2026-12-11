//! The track line: a track's details laid out on one row, used by the
//! library and by every list of tracks.
//!
//! A line has fixed spans at either end, the lead (indentation, art, the
//! track number, or an indicator) and the trail (the duration, and the
//! heart), with segments between them that share the width left over by
//! priority (see [`allocate_segments`]): a segment that doesn't fit is
//! truncated, or dropped if it may be. One segment can be right-aligned by
//! putting the line's padding before it.

use std::time::Duration;

use blackbird_core::{
    self as bc,
    blackbird_state::{Track, TrackId},
    util::seconds_to_hms_string,
};
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use smallvec::SmallVec;
use smol_str::SmolStr;
use unicode_width::UnicodeWidthStr;

use super::{
    list_view::Row,
    palette::{Colors, Palette},
    truncate_to_width,
};

/// A variable-width part of a track line.
#[derive(Debug)]
pub(crate) struct Segment {
    /// Lower numbers are given their width first.
    pub priority: u8,
    /// Whether the segment is dropped when there's no room for it, rather
    /// than truncated.
    pub droppable: bool,
    /// The spaces before the segment, which are only drawn with it.
    pub separator: usize,
    pub content: String,
    pub style: Style,
    /// Whether the line's padding goes before this segment, right-aligning
    /// it and the segments after it. Without one, the padding goes after
    /// the last segment.
    pub flex_before: bool,
}

impl Segment {
    /// A segment that is never dropped, only truncated.
    pub fn kept(priority: u8, separator: usize, content: String, style: Style) -> Self {
        Self {
            priority,
            droppable: false,
            separator,
            content,
            style,
            flex_before: false,
        }
    }

    /// A segment that is dropped when there's no room for it.
    pub fn droppable(priority: u8, separator: usize, content: String, style: Style) -> Self {
        Self {
            droppable: true,
            ..Self::kept(priority, separator, content, style)
        }
    }
}

/// A track line before it is laid out. See the module documentation.
#[derive(Debug, Default)]
pub(crate) struct TrackLine<'a> {
    pub lead: Vec<Span<'a>>,
    pub segments: SmallVec<[Segment; 3]>,
    pub trail: Vec<Span<'a>>,
}

impl<'a> TrackLine<'a> {
    /// Lays the line out in `width` columns. The lead comes first, so a
    /// caller can style the spans after it.
    pub fn into_spans(self, width: usize) -> Vec<Span<'a>> {
        let fixed: usize = self
            .lead
            .iter()
            .chain(&self.trail)
            .map(|span| span.content.width())
            .sum();
        let (allocations, padding) = allocate_segments(&self.segments, width.saturating_sub(fixed));
        let flex = self
            .segments
            .iter()
            .zip(&allocations)
            .position(|(segment, &width)| segment.flex_before && width > 0);
        let pad = |spans: &mut Vec<Span<'a>>| {
            if padding > 0 {
                spans.push(Span::raw(" ".repeat(padding)));
            }
        };

        let mut spans = self.lead;
        for (i, (segment, &width)) in self.segments.into_iter().zip(&allocations).enumerate() {
            if width == 0 {
                continue;
            }
            if flex == Some(i) {
                pad(&mut spans);
            }
            if segment.separator > 0 {
                spans.push(Span::raw(" ".repeat(segment.separator)));
            }
            spans.push(Span::styled(
                truncate_to_width(&segment.content, width),
                segment.style,
            ));
        }
        if flex.is_none() {
            pad(&mut spans);
        }
        spans.extend(self.trail);
        spans
    }
}

/// Allocates `budget` columns across `segments` by priority.
///
/// In priority order, each segment claims as much of what is left as it can
/// use, up to its content's width. A droppable segment
/// gets nothing once the budget can't pay for its separator; a kept segment
/// is truncated to whatever remains. A segment that gets no width costs
/// nothing, its separator included.
///
/// Returns the width of each segment, in the order given, and the columns
/// left over, which become padding.
pub(crate) fn allocate_segments(segments: &[Segment], budget: usize) -> (Vec<usize>, usize) {
    let mut remaining = budget;
    let mut allocations = vec![0; segments.len()];

    let mut by_priority: Vec<usize> = (0..segments.len()).collect();
    by_priority.sort_by_key(|&index| segments[index].priority);

    for index in by_priority {
        let segment = &segments[index];
        if segment.droppable && remaining < segment.separator {
            continue;
        }
        let width = segment
            .content
            .width()
            .min(remaining.saturating_sub(segment.separator));
        if width > 0 {
            allocations[index] = width;
            remaining -= width + segment.separator;
        }
    }

    (allocations, remaining)
}

/// Formats a duration in seconds as a track line shows it.
pub(crate) fn duration(seconds: u32) -> String {
    seconds_to_hms_string(seconds, false)
}

/// The indicator before the playing track.
pub(crate) const PLAYING_INDICATOR: &str = "\u{25B6} ";

/// The tracks of a [`TrackRows`].
#[derive(Clone, Copy)]
pub(crate) enum RowSource<'a> {
    /// Tracks in the library.
    Library(&'a [TrackId]),
    /// Tracks fetched from the server, which need not be in the library.
    /// One that is is shown as the library has it.
    Fetched(&'a [Track]),
}

/// What a row shows of its track.
struct RowDetails {
    artist: SmolStr,
    title: SmolStr,
    play_count: Option<u64>,
    duration: Option<Duration>,
}

impl RowDetails {
    fn of_library_track(track_id: &TrackId, library: &bc::Library) -> Option<Self> {
        let details = bc::TrackDisplayDetails::from_track_id(track_id, library)?;
        Some(Self {
            artist: details.artist().into(),
            title: details.track_title,
            play_count: details.play_count,
            duration: Some(details.track_duration),
        })
    }

    fn of_track(track: &Track) -> Self {
        Self {
            artist: track
                .artist
                .clone()
                .unwrap_or_else(|| UNKNOWN_ARTIST.into()),
            title: track.title.clone(),
            play_count: track.play_count,
            duration: track.duration.map(|secs| Duration::from_secs(secs.into())),
        }
    }
}

/// The artist shown for a track from outside the library without one.
const UNKNOWN_ARTIST: &str = "Unknown artist";

/// Tracks drawn as the rows of a [`ListView`](super::list_view::ListView):
/// the indicator, the artist, the title, and the play count, with the
/// duration at the right edge.
#[derive(Clone, Copy)]
pub(crate) struct TrackRows<'a> {
    pub tracks: RowSource<'a>,
    /// The playing track, which is marked; the tracks before it are drawn
    /// as disabled.
    pub current: Option<usize>,
    pub library: &'a bc::Library,
    pub palette: &'a Palette,
    /// The colour role of the titles.
    pub title: fn(&Colors) -> Color,
}

impl TrackRows<'_> {
    /// The line for `row`. The caller underlines a hovered row.
    pub fn line(&self, row: Row) -> Line<'static> {
        let dimmed = self.current.is_some_and(|current| row.index < current);
        let colors = self.palette.row(dimmed);

        let details = match self.tracks {
            RowSource::Library(tracks) => {
                RowDetails::of_library_track(&tracks[row.index], self.library)
            }
            RowSource::Fetched(tracks) => {
                let track = &tracks[row.index];
                Some(
                    RowDetails::of_library_track(&track.id, self.library)
                        .unwrap_or_else(|| RowDetails::of_track(track)),
                )
            }
        };
        // A library track is only missing while the library reloads.
        let Some(details) = details else {
            return Line::default();
        };

        // The playing track is marked, and the keyboard selection otherwise.
        let lead = if self.current == Some(row.index) {
            Span::styled(
                PLAYING_INDICATOR,
                Style::default().fg(colors.library.track_name_playing),
            )
        } else if row.selected {
            Span::styled("> ", Style::default().fg(colors.library.track_name_hovered))
        } else {
            Span::raw("  ")
        };
        let (title, length) = if row.selected {
            let hovered = colors.library.track_name_hovered;
            (hovered, hovered)
        } else {
            ((self.title)(colors), colors.library.track_length)
        };

        let mut segments = SmallVec::new();
        segments.push(Segment::kept(
            1,
            0,
            details.artist.to_string(),
            Style::default().fg(Palette::artist(&details.artist, dimmed)),
        ));
        segments.push(Segment::droppable(
            2,
            1,
            details.title.to_string(),
            Style::default().fg(title),
        ));
        if let Some(play_count) = details.play_count {
            segments.push(Segment::droppable(
                3,
                1,
                play_count.to_string(),
                Style::default().fg(colors.library.track_number),
            ));
        }
        let line = TrackLine {
            lead: vec![lead],
            segments,
            trail: vec![
                Span::raw(" "),
                Span::styled(
                    details
                        .duration
                        .map(|d| duration(d.as_secs() as u32))
                        .unwrap_or_default(),
                    Style::default().fg(length),
                ),
                Span::raw(" "),
            ],
        };
        Line::from(line.into_spans(row.width as usize))
    }
}

#[cfg(test)]
mod tests {
    use blackbird_core::test_support::raw_library;

    use super::*;
    use crate::test_support::test_app;

    fn seg(priority: u8, max_width: usize, droppable: bool, separator: usize) -> Segment {
        Segment {
            priority,
            droppable,
            separator,
            content: "x".repeat(max_width),
            style: Style::default(),
            flex_before: false,
        }
    }

    /// When budget is generous, all segments get their full width.
    #[test]
    fn a_wide_budget_fits_every_segment() {
        let segments = [
            seg(1, 10, false, 0),
            seg(2, 3, true, 0),
            seg(3, 12, true, 1),
        ];
        let (allocs, padding) = allocate_segments(&segments, 50);
        assert_eq!(allocs, vec![10, 3, 12]);
        assert_eq!(padding, 50 - (10 + 3 + 1 + 12));
    }

    /// The lowest priority is dropped first.
    #[test]
    fn the_lowest_priority_is_dropped_first() {
        let segments = [seg(1, 5, false, 0), seg(2, 3, true, 0), seg(3, 18, true, 1)];
        let (allocs, padding) = allocate_segments(&segments, 8);
        assert_eq!(allocs, vec![5, 3, 0]);
        assert_eq!(padding, 0);

        let segments = [seg(1, 7, false, 0), seg(2, 3, true, 0), seg(3, 10, true, 1)];
        assert_eq!(allocate_segments(&segments, 7), (vec![7, 0, 0], 0));
    }

    /// A kept segment is truncated to what is left.
    #[test]
    fn a_kept_segment_is_truncated() {
        let segments = [
            seg(1, 10, false, 0),
            seg(2, 3, true, 0),
            seg(3, 12, true, 1),
        ];
        assert_eq!(allocate_segments(&segments, 4), (vec![4, 0, 0], 0));
        assert_eq!(allocate_segments(&segments, 0).0, vec![0, 0, 0]);
    }

    /// A droppable segment with room for part of itself is truncated.
    #[test]
    fn a_droppable_segment_takes_what_fits() {
        let segments = [seg(1, 5, false, 0), seg(2, 3, true, 0), seg(3, 18, true, 1)];
        assert_eq!(allocate_segments(&segments, 15), (vec![5, 3, 6], 0));
    }

    #[test]
    fn no_segments_leave_the_budget_as_padding() {
        assert_eq!(allocate_segments(&[], 30), (vec![], 30));
    }

    /// A segment with no room after its separator costs nothing, so the
    /// padding fills the line.
    #[test]
    fn a_dropped_segment_does_not_pay_for_its_separator() {
        let segments = [seg(1, 6, false, 0), seg(3, 12, true, 1)];
        assert_eq!(allocate_segments(&segments, 6), (vec![6, 0], 0));
        assert_eq!(allocate_segments(&segments, 7), (vec![6, 0], 1));
    }

    /// Priority decides, not the order of the segments.
    #[test]
    fn priority_is_independent_of_order() {
        let segments = [
            seg(3, 12, true, 1),
            seg(2, 3, true, 0),
            seg(1, 10, false, 0),
        ];
        assert_eq!(allocate_segments(&segments, 8).0, vec![0, 0, 8]);
    }

    fn text(spans: &[Span]) -> String {
        spans.iter().map(|span| span.content.as_ref()).collect()
    }

    #[test]
    fn the_padding_right_aligns_the_flex_segment() {
        let mut artist = seg(2, 3, true, 1);
        artist.content = "art".into();
        artist.flex_before = true;
        let mut title = seg(1, 5, false, 0);
        title.content = "title".into();
        let line = TrackLine {
            lead: vec![Span::raw("> ")],
            segments: SmallVec::from_iter([title, artist]),
            trail: vec![Span::raw(" 3:00")],
        };
        assert_eq!(text(&line.into_spans(20)), "> title     art 3:00");
    }

    /// A line never overflows its width, and its trail always shows.
    #[test]
    fn a_narrow_line_keeps_its_trail() {
        let app = test_app();
        app.logic.replace_library(raw_library(&[("A", &["a1"])]));
        let library = app.logic.library();
        let palette = Palette::default();
        let tracks = [TrackId("a1".into())];
        let rows = TrackRows {
            tracks: RowSource::Library(&tracks),
            current: None,
            library: &library,
            palette: &palette,
            title: |colors| colors.library.track_name,
        };
        for width in [8, 14, 40] {
            let line = rows.line(Row {
                index: 0,
                selected: false,
                width,
            });
            assert!(line.width() <= width as usize, "width {width}: {line:?}");
            assert!(text(&line.spans).ends_with(" 3:00 "));
        }
    }

    /// A fetched track the library doesn't have, such as a similar song, is
    /// shown with its own details.
    #[test]
    fn a_fetched_track_outside_the_library_shows_its_details() {
        let app = test_app();
        let library = app.logic.library();
        let palette = Palette::default();
        let tracks = [Track {
            artist: Some("Someone".into()),
            ..bc::test_support::track("elsewhere")
        }];
        let rows = TrackRows {
            tracks: RowSource::Fetched(&tracks),
            current: None,
            library: &library,
            palette: &palette,
            title: |colors| colors.library.track_name,
        };
        let line = rows.line(Row {
            index: 0,
            selected: false,
            width: 40,
        });
        let text = text(&line.spans);
        assert!(text.starts_with("  Someone Track elsewhere"), "{text}");
        assert!(text.ends_with(" 3:00 "), "{text}");
    }
}

//! The scrub bar and the volume slider beside it.
//!
//! [`ScrubLayout`] is computed once per frame as part of the
//! [`FrameLayout`](super::frame_layout::FrameLayout); drawing and the mouse
//! mapping both read it, so the seekable range is the range that is drawn.

use std::time::Duration;

use blackbird_core::util::seconds_to_hms_string;
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};
use smol_str::{SmolStr, format_smolstr};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Modal};

const SCRUB_BAR_MIN_WIDTH: u16 = 20;
const VOLUME_SLIDER_WIDTH: u16 = 16;
/// The width of the "♪ " icon before the volume bar.
const VOLUME_ICON_WIDTH: u16 = 2;
/// The width of the " nnn%" label after the volume bar.
const VOLUME_LABEL_WIDTH: u16 = 5;

/// The geometry of the scrub bar row, and what it shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ScrubLayout {
    /// The scrub bar, including the time label at its right edge.
    pub bar: Rect,
    /// The part of the bar that maps to a playback position: the bar minus
    /// the time label.
    pub seekable: Rect,
    /// The volume slider, including its icon and label.
    pub volume: Rect,
    /// The part of the volume slider that maps to a volume.
    pub volume_bar: Rect,
    /// How much of the bar is filled: the position shown, as a fraction of
    /// the track.
    ratio: f32,
    /// The time label at the right edge of the bar.
    label: SmolStr,
}

impl ScrubLayout {
    /// Lays out the scrub bar row in `area` for the position shown.
    pub fn new(app: &App, area: Rect) -> Self {
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(SCRUB_BAR_MIN_WIDTH),
                Constraint::Length(VOLUME_SLIDER_WIDTH),
            ])
            .split(area);
        let (bar, volume) = (chunks[0], chunks[1]);
        let (ratio, label) = shown_position(app);
        let label_width = u16::try_from(label.width()).unwrap_or(u16::MAX);
        let seekable = Rect {
            width: bar.width.saturating_sub(label_width),
            ..bar
        };
        let volume_bar = Rect {
            x: volume.x + VOLUME_ICON_WIDTH.min(volume.width),
            width: volume
                .width
                .saturating_sub(VOLUME_ICON_WIDTH + VOLUME_LABEL_WIDTH),
            ..volume
        };
        Self {
            bar,
            seekable,
            volume,
            volume_bar,
            ratio,
            label,
        }
    }

    /// The playback position, as a fraction of the track, for column `x`.
    /// Columns past either end clamp to it, so a drag can overshoot.
    pub fn seek_ratio(&self, x: u16) -> Option<f32> {
        if self.seekable.width == 0 {
            return None;
        }
        let x = x.clamp(self.seekable.x, self.seekable.right() - 1);
        Some((x - self.seekable.x) as f32 / self.seekable.width as f32)
    }

    /// The volume for column `x`. Columns past either end of the bar clamp
    /// to it, so a drag can overshoot.
    pub fn volume_ratio(&self, x: u16) -> Option<f32> {
        if self.volume_bar.width <= 1 {
            return None;
        }
        let x = x.clamp(self.volume_bar.x, self.volume_bar.right() - 1);
        Some((x - self.volume_bar.x) as f32 / (self.volume_bar.width - 1) as f32)
    }
}

/// The position the scrub bar shows, as a fraction of the track, and its
/// time label (` position / duration `). While dragging, both show the
/// previewed position, which gives instant feedback.
///
/// A track whose duration isn't known shows its position alone. It has no
/// fraction to fill the bar with, and nothing to preview, as it can't be
/// seeked by fraction either.
fn shown_position(app: &App) -> (f32, SmolStr) {
    let (position, duration) = match app.logic.get_track_display_details() {
        Some(details) => (details.track_position, details.track_duration),
        None => (Duration::ZERO, Some(Duration::ZERO)),
    };
    let hms = |time: Duration| seconds_to_hms_string(time.as_secs() as u32, true);
    let Some(duration) = duration else {
        return (0.0, format_smolstr!(" {} ", hms(position)));
    };
    let (ratio, position) = match app.scrub_preview_ratio {
        Some(preview) => {
            let preview = preview.clamp(0.0, 1.0);
            (preview, duration.mul_f32(preview))
        }
        None if duration.is_zero() => (0.0, position),
        None => (position.div_duration_f32(duration).min(1.0), position),
    };
    (
        ratio,
        format_smolstr!(" {} / {} ", hms(position), hms(duration)),
    )
}

/// Draws the scrub bar and the volume slider.
pub(crate) fn draw(frame: &mut Frame, app: &App, layout: &ScrubLayout) {
    let colors = &app.palette.colors;
    let ratio = layout.ratio;

    // Each column shows empty, a left-half block, or a full block, giving
    // twice the resolution of the built-in Gauge widget.
    let bar_width = layout.seekable.width;
    let filled_half_blocks = (ratio as f64 * bar_width as f64 * 2.0).round() as u16;
    let full_cols = filled_half_blocks / 2;
    let has_half = filled_half_blocks % 2 == 1;

    let fg = colors.general.accent;
    let bg = colors.general.background;
    let buf = frame.buffer_mut();
    let y = layout.bar.y;

    for col in 0..bar_width {
        let pos = Position::new(layout.seekable.x + col, y);
        if !layout.bar.contains(pos) {
            continue;
        }
        let cell = &mut buf[pos];
        if col < full_cols {
            cell.set_char('█');
            cell.set_style(Style::default().fg(fg));
        } else if col == full_cols && has_half {
            cell.set_char('▌');
            cell.set_style(Style::default().fg(fg).bg(bg));
        } else {
            cell.set_char(' ');
            cell.set_style(Style::default().bg(bg));
        }
    }

    // The time label uses the app background, so it reads as part of the
    // surrounding chrome rather than a cut-out.
    let label_area = Rect {
        x: layout.seekable.right(),
        width: layout.bar.width - layout.seekable.width,
        ..layout.bar
    };
    frame.render_widget(
        Paragraph::new(layout.label.as_str())
            .style(Style::default().fg(colors.now_playing.duration).bg(bg)),
        label_area,
    );

    let volume = app.logic.get_volume();
    let slider_width = layout.volume_bar.width as usize;
    let filled = ((volume * slider_width as f32).round() as usize).min(slider_width);
    let empty = slider_width.saturating_sub(filled);
    let vol_active_color = if matches!(app.modal(), Some(Modal::Volume)) {
        colors.general.accent
    } else {
        colors.general.dim
    };
    let vol_line = Line::from(vec![
        Span::styled("\u{266A} ", Style::default().fg(vol_active_color)),
        Span::styled(
            "\u{2588}".repeat(filled),
            Style::default().fg(vol_active_color),
        ),
        Span::styled("\u{2591}".repeat(empty), Style::default().fg(bg)),
        Span::styled(
            format!(" {:3.0}%", volume * 100.0),
            Style::default().fg(vol_active_color),
        ),
    ]);
    frame.render_widget(Paragraph::new(vol_line), layout.volume);
}

#[cfg(test)]
mod tests {
    use blackbird_core::{
        LogicRequestMessage, blackbird_state::TrackId, test_support::raw_library,
    };

    use super::*;
    use crate::test_support::test_app;

    /// A track whose duration the server didn't give still shows how far it
    /// has played, through playback and seeks, with no total made up for it.
    #[test]
    fn a_track_without_a_duration_shows_its_position_alone() {
        let app = test_app();
        let mut library = raw_library(&[("A", &["t"])]);
        for track in library.tracks.values_mut() {
            track.duration = None;
        }
        app.logic.replace_library(library);

        app.logic
            .set_playing(TrackId("t".into()), Duration::from_secs(83));
        assert_eq!(shown_position(&app), (0.0, " 01:23 ".into()));
        assert!(app.terminal_title().ends_with("[1:23]"));

        app.logic
            .handle(LogicRequestMessage::Seek(Duration::from_secs(130)));
        assert_eq!(shown_position(&app), (0.0, " 02:10 ".into()));
    }

    #[test]
    fn seek_ratio_clamps_overshoot_to_the_seekable_range() {
        let app = test_app();
        let layout = ScrubLayout::new(&app, Rect::new(0, 3, 80, 1));
        assert_eq!(layout.seek_ratio(layout.seekable.x), Some(0.0));
        // The time label is not seekable: a column inside it clamps to the end.
        let end = layout.seek_ratio(layout.seekable.right() - 1);
        assert_eq!(layout.seek_ratio(layout.bar.right() - 1), end);
        assert!(layout.seekable.width < layout.bar.width);
    }

    #[test]
    fn volume_ratio_spans_the_drawn_bar() {
        let app = test_app();
        let layout = ScrubLayout::new(&app, Rect::new(0, 3, 80, 1));
        assert_eq!(layout.volume_ratio(layout.volume_bar.x), Some(0.0));
        assert_eq!(
            layout.volume_ratio(layout.volume_bar.right() - 1),
            Some(1.0)
        );
        // A drag past the bar clamps rather than leaving the slider.
        assert_eq!(layout.volume_ratio(layout.volume.right() + 5), Some(1.0));
        assert_eq!(layout.volume_ratio(0), Some(0.0));
    }
}

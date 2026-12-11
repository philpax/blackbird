//! The scrub bar and the volume slider beside it.
//!
//! [`ScrubLayout`] is computed once per frame as part of the
//! [`FrameLayout`](super::frame_layout::FrameLayout); drawing and the mouse
//! mapping both read it, so the seekable range is the range that is drawn.

use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthStr;

use crate::app::App;

use super::{ToColor, effective_bg};

const SCRUB_BAR_MIN_WIDTH: u16 = 20;
const VOLUME_SLIDER_WIDTH: u16 = 16;
/// The width of the "♪ " icon before the volume bar.
const VOLUME_ICON_WIDTH: u16 = 2;
/// The width of the " nnn%" label after the volume bar.
const VOLUME_LABEL_WIDTH: u16 = 5;

/// The geometry of the scrub bar row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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
}

impl ScrubLayout {
    /// Lays out the scrub bar row in `area` for the current time label.
    pub fn new(app: &App, area: Rect) -> Self {
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(SCRUB_BAR_MIN_WIDTH),
                Constraint::Length(VOLUME_SLIDER_WIDTH),
            ])
            .split(area);
        let (bar, volume) = (chunks[0], chunks[1]);
        let label_width = u16::try_from(time_label(app).width()).unwrap_or(u16::MAX);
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

/// The track position and duration in seconds, or zeroes with no track.
fn position_and_duration(app: &App) -> (f32, f32) {
    app.logic
        .get_track_display_details()
        .map(|d| {
            (
                d.track_position.as_secs_f32(),
                d.track_duration.as_secs_f32(),
            )
        })
        .unwrap_or((0.0, 0.0))
}

/// The time label at the right edge of the scrub bar: ` position / duration `.
/// While dragging it shows the previewed position, matching the fill.
fn time_label(app: &App) -> String {
    let (position_secs, duration_secs) = position_and_duration(app);
    let display_position_secs = if let Some(preview) = app.scrub_preview_ratio {
        preview.clamp(0.0, 1.0) * duration_secs
    } else if duration_secs > 0.0 {
        position_secs
    } else {
        0.0
    };
    let position_str =
        blackbird_core::util::seconds_to_hms_string(display_position_secs as u32, true);
    let duration_str = blackbird_core::util::seconds_to_hms_string(duration_secs as u32, true);
    format!(" {position_str} / {duration_str} ")
}

/// Draws the scrub bar and the volume slider.
pub(crate) fn draw(frame: &mut Frame, app: &App, layout: &ScrubLayout) {
    let style = &app.config.shared.style;
    let (position_secs, duration_secs) = position_and_duration(app);

    // The preview ratio gives instant feedback while dragging.
    let ratio = if let Some(preview) = app.scrub_preview_ratio {
        preview.clamp(0.0, 1.0)
    } else if duration_secs > 0.0 {
        (position_secs / duration_secs).clamp(0.0, 1.0)
    } else {
        0.0
    };

    // Each column shows empty, a left-half block, or a full block, giving
    // twice the resolution of the built-in Gauge widget.
    let bar_width = layout.seekable.width;
    let filled_half_blocks = (ratio as f64 * bar_width as f64 * 2.0).round() as u16;
    let full_cols = filled_half_blocks / 2;
    let has_half = filled_half_blocks % 2 == 1;

    let fg = style.library.track_name_playing().to_color();
    let bg = effective_bg(&app.config);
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

    // The time label uses the app background and the default text colour, so
    // it reads as part of the surrounding chrome rather than a cut-out.
    let label_area = Rect {
        x: layout.seekable.right(),
        width: layout.bar.width - layout.seekable.width,
        ..layout.bar
    };
    frame.render_widget(
        Paragraph::new(time_label(app))
            .style(Style::default().fg(style.general.text().to_color()).bg(bg)),
        label_area,
    );

    // The volume slider: "♪ ████░░░░ nnn%".
    let volume = app.logic.get_volume();
    let slider_width = layout.volume_bar.width as usize;
    let filled = ((volume * slider_width as f32).round() as usize).min(slider_width);
    let empty = slider_width.saturating_sub(filled);
    let vol_active_color = if app.volume_editing {
        style.library.track_name_playing().to_color()
    } else {
        style.library.track_duration().to_color()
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
    use super::*;
    use crate::test_support::test_app;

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

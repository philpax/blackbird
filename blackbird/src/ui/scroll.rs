//! Shared mouse-driven scrolling: wheel, content drag (with inertia), and
//! scrollbar drag, plus the press/drag/release bookkeeping that tells a click
//! from a drag, and the scrollbar itself. Owners pair this with their own
//! selection model and call into it from their draw and input handlers.
//!
//! The selection follows the mouse the same way everywhere: when the
//! viewport moves under the mouse (the wheel, a scrollbar press or drag, or
//! a fling or drag coming to rest), the selection moves to the line at the
//! middle of the viewport, and a content drag selects the line under the
//! cursor. The scroller reports the line to follow from each of those
//! events, and the owner selects what is on that line.
//!
//! Geometry is in *lines*. Owners with single-line items can treat lines and
//! item indices interchangeably (see [`ListView`](super::list_view::ListView));
//! owners with variable-height entries (the library) translate
//! [`Scroller::line`] into an item offset themselves.

use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Color, Style},
};
use unicode_width::UnicodeWidthStr;

use super::palette::Palette;

// Drag inertia scrolling parameters.
const INERTIA_FRICTION: f64 = 0.973;
const INERTIA_STOP_THRESHOLD: f64 = 0.1;
/// Multiplier applied to the drag velocity when seeding inertia on release.
const INERTIA_INITIAL_BOOST: f64 = 0.7;
/// Exponential smoothing factor for drag velocity (0 = no smoothing, 1 =
/// ignore new samples).
const DRAG_VELOCITY_SMOOTHING: f64 = 0.3;

#[derive(Debug, Default)]
pub struct Scroller {
    /// First visible line.
    line: usize,
    /// Rows available in the most recent layout. Handlers that move the
    /// viewport off-screen (keyboard navigation, scrolling to a track) need
    /// the size of the viewport they move.
    visible_height: usize,

    /// The item pressed by a mouse-down that has neither been released nor
    /// turned into a drag yet.
    pending: Option<usize>,
    dragging: bool,
    drag_last_y: Option<u16>,
    scrollbar_dragging: bool,

    /// Smoothed velocity tracked during a content drag, used to seed inertia
    /// on release. Positive = viewport moves down.
    drag_velocity: f64,
    /// Active inertia velocity in lines per tick.
    inertia_velocity: f64,
}

/// What a mouse drag did, from [`Scroller::drag`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragKind {
    /// The drag moved the scrollbar thumb; the selection follows the line
    /// at the middle of the viewport.
    Scrollbar { center: usize },
    /// The drag panned the content; the selection follows the line under
    /// the cursor.
    Content { line: usize },
    /// Nothing: the drag didn't start on the content or the scrollbar.
    None,
}

impl DragKind {
    /// The line the selection follows, if the drag moved anything.
    pub fn follow(self) -> Option<usize> {
        match self {
            DragKind::Scrollbar { center } => Some(center),
            DragKind::Content { line } => Some(line),
            DragKind::None => None,
        }
    }
}

/// How a mouse press ended, from [`Scroller::release`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    /// The press on item `.0` was released without a drag: a click.
    Click(usize),
    /// Nothing was pressed or dragged.
    Idle,
    /// A drag ended without inertia (a slow release or a scrollbar drag);
    /// the selection follows the line at the middle of the viewport.
    Settled { center: usize },
    /// A drag ended fast enough to start inertia.
    InertiaStarted,
}

/// Outcome of [`Scroller::end_drag`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndDragOutcome {
    /// No drag was in progress (e.g. only a click happened).
    Idle,
    /// Drag ended with enough velocity to start inertia.
    InertiaStarted,
    /// Drag ended without inertia (slow release or scrollbar drag).
    Settled,
}

/// Outcome of [`Scroller::tick_inertia`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InertiaTick {
    /// Inertia is not running.
    Inactive,
    /// Viewport line changed this tick.
    Moved,
    /// Velocity is still non-zero but didn't move pixels this tick.
    Tickless,
    /// Velocity just dropped below the stop threshold and inertia ended;
    /// the selection follows the line at the middle of the viewport.
    Stopped { center: usize },
}

impl Scroller {
    pub fn new() -> Self {
        Self::default()
    }

    /// The first visible line.
    pub fn line(&self) -> usize {
        self.line
    }

    /// Moves the viewport to `line`, clamped to `total_lines`.
    pub fn set_line(&mut self, line: usize, total_lines: usize) {
        self.line = line;
        self.clamp(total_lines);
    }

    /// The rows available in the most recent layout.
    pub fn visible_height(&self) -> usize {
        self.visible_height
    }

    /// The line at the middle of the viewport, which the selection follows
    /// when the viewport moves under the mouse.
    pub fn center(&self) -> usize {
        self.line + self.visible_height / 2
    }

    /// Lays the viewport out `height` rows tall over `total_lines` of
    /// content, keeping `line` valid.
    pub fn layout(&mut self, height: usize, total_lines: usize) {
        self.visible_height = height;
        self.clamp(total_lines);
    }

    /// Handles a press at `(x, y)` on the scrollbar `column`: a press inside
    /// it jumps the viewport there and starts a scrollbar drag. Returns the
    /// line the selection follows if the press was on the scrollbar.
    /// `column` spans the rows of the content, and is `None` while the owner
    /// shows no scrollbar.
    pub fn press_scrollbar(
        &mut self,
        column: Option<Rect>,
        total_lines: usize,
        x: u16,
        y: u16,
    ) -> Option<usize> {
        let column = column.filter(|c| c.contains(Position::new(x, y)))?;
        self.pending = None;
        self.inertia_velocity = 0.0;
        self.apply_scrollbar_drag(y, total_lines, column.y, column.height);
        Some(self.center())
    }

    /// Records a press at row `y` on item `index`, which [`Self::release`]
    /// reports as a click unless a drag intervenes.
    pub fn press_item(&mut self, index: usize, y: u16) {
        self.pending = Some(index);
        self.dragging = false;
        self.drag_last_y = Some(y);
    }

    /// Handles the cursor moving to `(x, y)` with the button held, over
    /// content drawn in `area` with the scrollbar `column` (see
    /// [`Self::press_scrollbar`]). A scrollbar drag continues wherever the
    /// cursor is across; a drag into the scrollbar column becomes one; a
    /// press on the content becomes a content drag, so the release won't
    /// click.
    pub fn drag(
        &mut self,
        area: Rect,
        column: Option<Rect>,
        total_lines: usize,
        x: u16,
        y: u16,
    ) -> DragKind {
        let in_rows = y >= area.y && y < area.bottom();
        if (self.scrollbar_dragging && in_rows)
            || column.is_some_and(|c| c.contains(Position::new(x, y)))
        {
            self.pending = None;
            self.apply_scrollbar_drag(y, total_lines, area.y, area.height);
            return DragKind::Scrollbar {
                center: self.center(),
            };
        }
        // A scrollbar drag above or below the content holds its place rather
        // than turning into a content drag.
        if self.scrollbar_dragging || (self.pending.is_none() && !self.dragging) {
            return DragKind::None;
        }
        self.pending = None;
        self.apply_content_drag(y, total_lines);
        DragKind::Content {
            line: self.line + usize::from(y.saturating_sub(area.y)),
        }
    }

    /// Handles the button's release, ending any drag.
    pub fn release(&mut self) -> Release {
        let pending = self.pending.take();
        match self.end_drag() {
            EndDragOutcome::Idle => pending.map_or(Release::Idle, Release::Click),
            EndDragOutcome::Settled => Release::Settled {
                center: self.center(),
            },
            EndDragOutcome::InertiaStarted => Release::InertiaStarted,
        }
    }

    /// Greatest valid `line` for the given total content length.
    pub fn max_line(&self, total_lines: usize) -> usize {
        total_lines.saturating_sub(self.visible_height)
    }

    /// Clamp `line` into `[0, max_line(total_lines)]`.
    fn clamp(&mut self, total_lines: usize) {
        self.line = self.line.min(self.max_line(total_lines));
    }

    /// Scrolls by `steps` lines in `direction` (-1 is up), stopping any
    /// inertia. Returns the line the selection follows.
    pub fn apply_wheel(&mut self, direction: i32, steps: usize, total_lines: usize) -> usize {
        self.inertia_velocity = 0.0;
        let max = self.max_line(total_lines) as i32;
        let delta = direction * steps as i32;
        self.line = (self.line as i32 + delta).clamp(0, max) as usize;
        self.center()
    }

    /// Apply a content drag at row `y`. Updates `line` based on the delta
    /// from the previous Y and accumulates a smoothed drag velocity.
    fn apply_content_drag(&mut self, y: u16, total_lines: usize) {
        if !self.dragging {
            self.drag_velocity = 0.0;
        }
        self.dragging = true;
        self.inertia_velocity = 0.0;

        if let Some(last_y) = self.drag_last_y {
            let delta = y as i32 - last_y as i32;
            if delta != 0 {
                let max = self.max_line(total_lines) as i32;
                self.line = (self.line as i32 - delta).clamp(0, max) as usize;
                // Drag down (positive delta) → viewport moves up. Velocity
                // convention: positive = viewport moves down → negate.
                let raw_velocity = -delta as f64;
                self.drag_velocity = self.drag_velocity * DRAG_VELOCITY_SMOOTHING
                    + raw_velocity * (1.0 - DRAG_VELOCITY_SMOOTHING);
            }
        }
        self.drag_last_y = Some(y);
    }

    /// Jump to the position pointed at by `y` within `[area_y, area_y + area_height)`,
    /// as a fraction of `total_lines`. Marks the drag as a scrollbar drag so
    /// `end_drag` won't trigger inertia.
    fn apply_scrollbar_drag(&mut self, y: u16, total_lines: usize, area_y: u16, area_height: u16) {
        if area_height == 0 {
            return;
        }
        let inner_y = y.saturating_sub(area_y);
        let ratio = inner_y as f32 / area_height as f32;
        let max = self.max_line(total_lines);
        self.line = ((total_lines as f32 * ratio) as usize).min(max);
        self.scrollbar_dragging = true;
        self.dragging = true;
    }

    /// Finalize a drag. Either seeds inertia from the recent drag velocity or
    /// reports that the viewport has settled.
    fn end_drag(&mut self) -> EndDragOutcome {
        let was_dragging = self.dragging;
        let was_scrollbar = self.scrollbar_dragging;
        self.dragging = false;
        self.drag_last_y = None;
        self.scrollbar_dragging = false;

        if !was_dragging {
            self.drag_velocity = 0.0;
            return EndDragOutcome::Idle;
        }
        if was_scrollbar {
            self.drag_velocity = 0.0;
            return EndDragOutcome::Settled;
        }

        let velocity = self.drag_velocity;
        self.drag_velocity = 0.0;
        if velocity.abs() >= INERTIA_STOP_THRESHOLD {
            self.inertia_velocity = velocity * INERTIA_INITIAL_BOOST;
            EndDragOutcome::InertiaStarted
        } else {
            EndDragOutcome::Settled
        }
    }

    /// Stops any fling, as the user takes over. Returns the line the
    /// selection follows if a fling was running.
    pub fn cancel_inertia(&mut self) -> Option<usize> {
        if self.inertia_velocity == 0.0 {
            return None;
        }
        self.inertia_velocity = 0.0;
        Some(self.center())
    }

    /// Whether inertia animation is actively running. Used to bump the redraw
    /// tick rate for smooth scrolling.
    pub fn inertia_active(&self) -> bool {
        self.inertia_velocity != 0.0 && !self.dragging
    }

    /// Whether a scrollbar should be visible — content overflows the viewport.
    pub fn needs_scrollbar(&self, total_lines: usize) -> bool {
        self.visible_height > 0 && total_lines > self.visible_height
    }

    /// Returns the thumb's row range within `[0, visible_height)`, or `None`
    /// if no scrollbar is needed (content fits the viewport).
    pub fn thumb_range(&self, total_lines: usize) -> Option<(u16, u16)> {
        if !self.needs_scrollbar(total_lines) {
            return None;
        }
        let vh = self.visible_height as f32;
        let start_frac = self.line as f32 / total_lines as f32;
        let size_frac = self.visible_height as f32 / total_lines as f32;
        let start = (start_frac * vh) as u16;
        let end = ((start_frac + size_frac) * vh).ceil() as u16;
        Some((start, end))
    }

    /// Draws the scrollbar for `total_lines` of content drawn in `area`, in
    /// its rightmost columns (see [`render_scrollbar`]).
    pub fn render_scrollbar(
        &self,
        frame: &mut Frame,
        area: Rect,
        total_lines: usize,
        look: &ScrollbarLook,
    ) {
        render_scrollbar(frame, area, self.thumb_range(total_lines), look);
    }

    /// Advance the inertia animation by one tick.
    pub fn tick_inertia(&mut self, total_lines: usize) -> InertiaTick {
        if self.dragging {
            return InertiaTick::Inactive;
        }
        if self.inertia_velocity.abs() < INERTIA_STOP_THRESHOLD {
            if self.inertia_velocity != 0.0 {
                self.inertia_velocity = 0.0;
                return InertiaTick::Stopped {
                    center: self.center(),
                };
            }
            return InertiaTick::Inactive;
        }
        let max = self.max_line(total_lines);
        let old = self.line;
        let new_v = (old as f64 + self.inertia_velocity).clamp(0.0, max as f64);
        let new_int = new_v.round() as usize;
        let moved = new_int != old;
        self.line = new_int;
        self.inertia_velocity *= INERTIA_FRICTION;
        if moved {
            InertiaTick::Moved
        } else {
            InertiaTick::Tickless
        }
    }
}

/// The colours of a scrollbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScrollbarColors {
    pub track: Color,
    pub thumb: Color,
    /// The labels beside the scrollbar.
    pub label: Color,
    /// The marker, and the label on the marker's row.
    pub marker: Color,
    /// The background, which a label on the thumb is drawn in.
    pub background: Color,
}

impl ScrollbarColors {
    pub fn new(palette: &Palette) -> Self {
        let colors = &palette.colors;
        Self {
            track: colors.general.dim,
            thumb: colors.general.text,
            label: colors.general.text,
            marker: colors.library.track_name_playing,
            background: colors.general.background,
        }
    }
}

/// How a scrollbar is drawn: its colours, the labels beside it (the
/// library's scroll indicator), and a marked row (the library's playing
/// track).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScrollbarLook<'a> {
    pub colors: ScrollbarColors,
    /// Labels, each with the row it is on, drawn right-aligned in place of
    /// the scrollbar on their rows.
    pub labels: &'a [(String, usize)],
    /// The marked row, while there is a scrollbar.
    pub marker: Option<u16>,
}

impl<'a> ScrollbarLook<'a> {
    /// A plain scrollbar, without labels or a marker.
    pub fn new(palette: &Palette) -> Self {
        Self {
            colors: ScrollbarColors::new(palette),
            labels: &[],
            marker: None,
        }
    }
}

/// The glyph of the marked row on a scrollbar.
const MARKER: char = '\u{25C6}';

/// Draws a scrollbar with its thumb on rows `thumb` (relative to `area`)
/// in the rightmost column of `area`, or nothing but the labels while there
/// is no thumb (the content fits). A label is drawn right-aligned in place
/// of the scrollbar on its row: inverted on the thumb, and in the marker
/// colour on the marked row.
pub(crate) fn render_scrollbar(
    frame: &mut Frame,
    area: Rect,
    thumb: Option<(u16, u16)>,
    look: &ScrollbarLook,
) {
    if area.is_empty() {
        return;
    }
    let colors = look.colors;
    let mut labels: Vec<Option<&str>> = vec![None; usize::from(area.height)];
    for (label, row) in look.labels {
        if let Some(slot) = labels.get_mut(*row) {
            *slot = Some(label);
        }
    }
    let buf = frame.buffer_mut();
    for (row, label) in (0..area.height).zip(labels) {
        let is_thumb = thumb.is_some_and(|(start, end)| row >= start && row < end);
        let is_marker = thumb.is_some() && look.marker == Some(row);
        let y = area.y + row;
        if let Some(label) = label {
            let fg = if is_marker {
                colors.marker
            } else {
                colors.label
            };
            let style = if is_thumb {
                Style::default().fg(colors.background).bg(fg)
            } else {
                Style::default().fg(fg)
            };
            let x = area
                .right()
                .saturating_sub(label.width() as u16)
                .max(area.x);
            buf.set_stringn(x, y, label, usize::from(area.width), style);
        } else if thumb.is_some() {
            let (ch, color) = match (is_marker, is_thumb) {
                (true, _) => (MARKER, colors.marker),
                (false, true) => ('\u{2588}', colors.thumb),
                (false, false) => ('\u{2502}', colors.track),
            };
            let cell = &mut buf[(area.right() - 1, y)];
            cell.set_char(ch);
            cell.set_style(Style::default().fg(color));
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    /// The marked row (the library's playing track) is drawn over the
    /// scrollbar in the marker colour, and a label on the thumb is drawn
    /// inverted.
    #[test]
    fn the_scrollbar_draws_its_marker_and_labels() {
        let colors = ScrollbarColors::new(&Palette::default());
        let labels = [("A".to_string(), 1)];
        let look = ScrollbarLook {
            colors,
            labels: &labels,
            marker: Some(7),
        };
        let mut terminal = Terminal::new(TestBackend::new(10, 10)).unwrap();
        terminal
            .draw(|frame| render_scrollbar(frame, frame.area(), Some((0, 2)), &look))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(9, 7)].symbol(), MARKER.to_string());
        assert_eq!(buffer[(9, 7)].fg, colors.marker);
        assert_eq!(buffer[(9, 6)].symbol(), "\u{2502}");
        assert_eq!(buffer[(9, 0)].symbol(), "\u{2588}");
        assert_eq!(buffer[(9, 1)].symbol(), "A");
        assert_eq!(buffer[(9, 1)].bg, colors.label);
    }
}

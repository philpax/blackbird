//! Shared mouse-driven scrolling: wheel, content drag (with inertia), and
//! scrollbar drag, plus the press/drag/release bookkeeping that tells a click
//! from a drag. Owners pair this with their own selection model and call
//! into it from their draw and input handlers.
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
    /// The drag moved the scrollbar thumb.
    Scrollbar,
    /// The drag panned the content.
    Content,
    /// Nothing: the drag didn't start on the content or the scrollbar.
    None,
}

/// How a mouse press ended, from [`Scroller::release`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    /// The press on item `.0` was released without a drag: a click.
    Click(usize),
    /// Nothing was pressed or dragged.
    Idle,
    /// A drag ended without inertia (a slow release or a scrollbar drag).
    Settled,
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
    /// Velocity just dropped below the stop threshold and inertia ended.
    /// Owners may snap their selection cursor in response.
    Stopped,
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

    /// Lays the viewport out `height` rows tall over `total_lines` of
    /// content, keeping `line` valid.
    pub fn layout(&mut self, height: usize, total_lines: usize) {
        self.visible_height = height;
        self.clamp(total_lines);
    }

    /// Handles a press at `(x, y)` on the scrollbar `column`: a press inside
    /// it jumps the viewport there and starts a scrollbar drag. Returns
    /// whether the press was on the scrollbar. `column` spans the rows of the
    /// content, and is `None` while the owner shows no scrollbar.
    pub fn press_scrollbar(
        &mut self,
        column: Option<Rect>,
        total_lines: usize,
        x: u16,
        y: u16,
    ) -> bool {
        let Some(column) = column.filter(|c| c.contains(Position::new(x, y))) else {
            return false;
        };
        self.pending = None;
        self.apply_scrollbar_drag(y, total_lines, column.y, column.height);
        true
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
            return DragKind::Scrollbar;
        }
        // A scrollbar drag above or below the content holds its place rather
        // than turning into a content drag.
        if self.scrollbar_dragging || (self.pending.is_none() && !self.dragging) {
            return DragKind::None;
        }
        self.pending = None;
        self.apply_content_drag(y, total_lines);
        DragKind::Content
    }

    /// Handles the button's release, ending any drag.
    pub fn release(&mut self) -> Release {
        let pending = self.pending.take();
        match self.end_drag() {
            EndDragOutcome::Idle => pending.map_or(Release::Idle, Release::Click),
            EndDragOutcome::Settled => Release::Settled,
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

    /// Apply a wheel scroll. Stops any inertia.
    pub fn apply_wheel(&mut self, direction: i32, steps: usize, total_lines: usize) {
        self.inertia_velocity = 0.0;
        let max = self.max_line(total_lines) as i32;
        let delta = direction * steps as i32;
        self.line = (self.line as i32 + delta).clamp(0, max) as usize;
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

    /// Stop any active inertia animation. Returns true if inertia was running.
    pub fn cancel_inertia(&mut self) -> bool {
        if self.inertia_velocity != 0.0 {
            self.inertia_velocity = 0.0;
            true
        } else {
            false
        }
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

    /// Render a simple scrollbar in the rightmost column of `area`. The
    /// library has its own renderer that overlays sort-order labels.
    pub fn render_scrollbar(
        &self,
        frame: &mut Frame,
        area: Rect,
        total_lines: usize,
        track_color: Color,
        thumb_color: Color,
    ) {
        let Some((start, end)) = self.thumb_range(total_lines) else {
            return;
        };

        let buf = frame.buffer_mut();
        let x = area.x + area.width.saturating_sub(1);
        for row in 0..area.height {
            let is_thumb = row >= start && row < end;
            let (ch, color) = if is_thumb {
                ('█', thumb_color)
            } else {
                ('│', track_color)
            };
            let pos = Position::new(x, area.y + row);
            if area.contains(pos) {
                let cell = &mut buf[pos];
                cell.set_char(ch);
                cell.set_style(Style::default().fg(color));
            }
        }
    }

    /// Advance the inertia animation by one tick.
    pub fn tick_inertia(&mut self, total_lines: usize) -> InertiaTick {
        if self.dragging {
            return InertiaTick::Inactive;
        }
        if self.inertia_velocity.abs() < INERTIA_STOP_THRESHOLD {
            if self.inertia_velocity != 0.0 {
                self.inertia_velocity = 0.0;
                return InertiaTick::Stopped;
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

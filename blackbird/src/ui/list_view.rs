//! A scrollable list of single-line rows: selection, mouse handling
//! (click-to-activate on release, drag scrolling with inertia, the
//! scrollbar), the wheel, the hover underline, and drawing only the rows on
//! screen.
//!
//! Every list in the TUI other than the library (whose entries vary in
//! height) is a [`ListView`] plus its data: the owner keeps the items and
//! decides what activating one does, and the view keeps everything else. The
//! rect a list is drawn into comes from the
//! [`FrameLayout`](super::frame_layout::FrameLayout), and its mouse handlers
//! are given the same rect, so a click lands on the row that was drawn there.

use blackbird_client_shared::style as shared_style;
use blackbird_core::{self as bc, blackbird_state::TrackId};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier},
    text::Line,
    widgets::{List, ListItem},
};

use crate::keys::Action;

use super::{
    ToColor, TrackIndicator, layout, panel,
    scroll::{InertiaTick, Release, Scroller},
};

/// Where the selection should be brought into view at the next layout,
/// which is when the viewport's height is known.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Reveal {
    #[default]
    None,
    /// Scroll just enough to show the selection.
    Visible,
    /// Centre the selection.
    Center,
}

/// A row being drawn, as passed to the row builder of [`ListView::draw`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Row {
    pub index: usize,
    /// Whether the row is the keyboard selection in a focused list.
    pub selected: bool,
    /// The width available to the row, which leaves the scrollbar column
    /// free.
    pub width: u16,
}

/// The selection and viewport of a list. See the module documentation.
#[derive(Debug, Default)]
pub(crate) struct ListView {
    selected: usize,
    viewport: Scroller,
    reveal: Reveal,
}

impl ListView {
    pub fn new() -> Self {
        Self::default()
    }

    /// The selected row.
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Selects row `index` of `len`, and brings it into view.
    pub fn select(&mut self, index: usize, len: usize) {
        self.selected = index.min(len.saturating_sub(1));
        self.reveal = self.reveal.max(Reveal::Visible);
    }

    /// Selects row `index` of `len`, and centres it.
    pub fn select_centered(&mut self, index: usize, len: usize) {
        self.selected = index.min(len.saturating_sub(1));
        self.reveal = Reveal::Center;
    }

    /// Keeps the selection within `len` rows, as when the items changed.
    pub fn clamp_selection(&mut self, len: usize) {
        self.selected = self.selected.min(len.saturating_sub(1));
    }

    /// Returns to the top with nothing pressed and no motion.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Moves the selection for a navigation action, returning whether
    /// `action` was one.
    pub fn navigate(&mut self, action: Action, len: usize) -> bool {
        let page = layout::PAGE_SCROLL_SIZE;
        let index = match action {
            Action::MoveUp => self.selected.saturating_sub(1),
            Action::MoveDown => self.selected + 1,
            Action::PageUp => self.selected.saturating_sub(page),
            Action::PageDown => self.selected + page,
            Action::GotoTop => 0,
            Action::GotoBottom => len.saturating_sub(1),
            _ => return false,
        };
        self.select(index, len);
        true
    }

    /// Lays the list out in `area` for `len` rows: the viewport takes the
    /// area's height, and a pending reveal of the selection happens now that
    /// the height is known.
    pub fn layout(&mut self, area: Rect, len: usize) {
        let height = area.height as usize;
        self.viewport.layout(height, len);
        if height == 0 || self.reveal == Reveal::None {
            return;
        }
        let line = self.viewport.line();
        let target = match self.reveal {
            Reveal::Center => self.selected.saturating_sub(height / 2),
            Reveal::Visible if self.selected < line => self.selected,
            Reveal::Visible if self.selected >= line + height => self.selected + 1 - height,
            Reveal::Visible | Reveal::None => line,
        };
        self.viewport.set_line(target, len);
        self.reveal = Reveal::None;
    }

    /// The scrollbar column of a list drawn in `area`, while it has one.
    fn scrollbar(&self, area: Rect, len: usize) -> Option<Rect> {
        self.viewport.needs_scrollbar(len).then(|| Rect {
            x: area.right().saturating_sub(1),
            width: area.width.min(1),
            ..area
        })
    }

    /// Handles a press at `(x, y)` on the list drawn in `area`: the
    /// scrollbar starts a scrollbar drag, and a row is selected and becomes
    /// a click if it is released without a drag.
    pub fn press(&mut self, area: Rect, len: usize, x: u16, y: u16) {
        if y < area.y || y >= area.bottom() {
            return;
        }
        self.reveal = Reveal::None;
        if self
            .viewport
            .press_scrollbar(self.scrollbar(area, len), len, x, y)
        {
            return;
        }
        let index = self.viewport.line() + (y - area.y) as usize;
        if index < len {
            self.selected = index;
            self.viewport.press_item(index, y);
        }
    }

    /// Handles the cursor moving to `(x, y)` with the button held after a
    /// press on the list drawn in `area`.
    pub fn drag(&mut self, area: Rect, len: usize, x: u16, y: u16) {
        self.reveal = Reveal::None;
        self.viewport
            .drag(area, self.scrollbar(area, len), len, x, y);
    }

    /// Handles the button's release, returning the row clicked, if the press
    /// was a click on one.
    pub fn release(&mut self) -> Option<usize> {
        match self.viewport.release() {
            Release::Click(index) => Some(index),
            Release::Idle | Release::Settled | Release::InertiaStarted => None,
        }
    }

    /// Scrolls the viewport by `steps` rows in `direction` (-1 is up).
    pub fn wheel(&mut self, direction: i32, steps: usize, len: usize) {
        self.reveal = Reveal::None;
        self.viewport.apply_wheel(direction, steps, len);
    }

    /// Advances a fling by one tick, returning whether the viewport moved.
    pub fn tick(&mut self, len: usize) -> bool {
        self.viewport.tick_inertia(len) == InertiaTick::Moved
    }

    /// Whether a fling is in progress.
    pub fn inertia_active(&self) -> bool {
        self.viewport.inertia_active()
    }

    /// Draws `len` rows into `area`, building each row on screen with `row`.
    /// The row under the cursor is underlined, unless it is the selection.
    pub fn draw<'a>(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        len: usize,
        look: ListLook,
        mut row: impl FnMut(Row) -> Line<'a>,
    ) {
        self.layout(area, len);
        let line = self.viewport.line();
        let hovered = panel::hovered_row(look.mouse, area, line).filter(|&i| i < len);
        let width = area.width.saturating_sub(1);
        let end = (line + area.height as usize).min(len);
        let items: Vec<ListItem> = (line..end)
            .map(|index| {
                let selected = look.focused && index == self.selected;
                let mut built = row(Row {
                    index,
                    selected,
                    width,
                });
                if hovered == Some(index) && !selected {
                    for span in &mut built.spans {
                        span.style = span.style.add_modifier(Modifier::UNDERLINED);
                    }
                }
                ListItem::new(built)
            })
            .collect();
        frame.render_widget(List::new(items), area);
        self.viewport.render_scrollbar(
            frame,
            area,
            len,
            look.scrollbar.track,
            look.scrollbar.thumb,
        );
    }

    /// Draws `rows` as track lines.
    pub fn draw_tracks(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        rows: TrackRows,
        mouse: Option<(u16, u16)>,
        focused: bool,
    ) {
        let TrackRows {
            tracks,
            current,
            library,
            style,
        } = rows;
        let look = ListLook {
            mouse,
            focused,
            scrollbar: ScrollbarColors::from_style(style),
        };
        self.draw(frame, area, tracks.len(), look, |row| {
            let indicator = if current == Some(row.index) {
                TrackIndicator::Playing
            } else if row.selected {
                TrackIndicator::Selected
            } else {
                TrackIndicator::None
            };
            let dimmed = current.is_some_and(|current| row.index < current);
            super::render_track_line(
                &tracks[row.index],
                library,
                style,
                row.selected,
                indicator,
                dimmed,
                row.width,
            )
        });
    }
}

/// How a list is drawn this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ListLook {
    /// The cursor, for the hover underline.
    pub mouse: Option<(u16, u16)>,
    /// Whether the list has focus, which shows its selection.
    pub focused: bool,
    pub scrollbar: ScrollbarColors,
}

/// Tracks drawn by [`ListView::draw_tracks`].
#[derive(Clone, Copy)]
pub(crate) struct TrackRows<'a> {
    pub tracks: &'a [TrackId],
    /// The playing track, which is marked; the tracks before it are dimmed.
    pub current: Option<usize>,
    pub library: &'a bc::Library,
    pub style: &'a shared_style::Style,
}

/// The colours of a list's scrollbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScrollbarColors {
    pub track: Color,
    pub thumb: Color,
}

impl ScrollbarColors {
    pub fn from_style(style: &shared_style::Style) -> Self {
        Self {
            track: style.library.track_duration().to_color(),
            thumb: style.library.track_name_playing().to_color(),
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    const AREA: Rect = Rect::new(2, 3, 20, 5);
    const LEN: usize = 30;

    /// Draws the list into [`AREA`], as a frame would, returning the text of
    /// each row.
    fn draw(list: &mut ListView, mouse: Option<(u16, u16)>) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(30, 10)).unwrap();
        terminal
            .draw(|frame| {
                list.draw(frame, AREA, LEN, look(mouse), |row| {
                    Line::from(format!("row {}", row.index))
                });
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (AREA.y..AREA.bottom())
            .map(|y| {
                (AREA.x..AREA.right() - 1)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    fn look(mouse: Option<(u16, u16)>) -> ListLook {
        ListLook {
            mouse,
            focused: true,
            scrollbar: ScrollbarColors {
                track: Color::Reset,
                thumb: Color::Reset,
            },
        }
    }

    fn row_y(row: u16) -> u16 {
        AREA.y + row
    }

    #[test]
    fn a_click_activates_its_row_on_release() {
        let mut list = ListView::new();
        draw(&mut list, None);
        list.press(AREA, LEN, AREA.x + 1, row_y(2));
        assert_eq!(list.selected(), 2);
        assert_eq!(list.release(), Some(2));
        // A release without a press activates nothing.
        assert_eq!(list.release(), None);
    }

    #[test]
    fn a_drag_scrolls_instead_of_activating() {
        let mut list = ListView::new();
        list.select(20, LEN);
        draw(&mut list, None);
        let line = list.viewport.line();
        list.press(AREA, LEN, AREA.x + 1, row_y(3));
        list.drag(AREA, LEN, AREA.x + 1, row_y(1));
        assert_eq!(list.viewport.line(), line + 2);
        assert_eq!(list.release(), None);
    }

    #[test]
    fn a_scrollbar_press_jumps_and_drags() {
        let mut list = ListView::new();
        draw(&mut list, None);
        let x = AREA.right() - 1;
        list.press(AREA, LEN, x, AREA.bottom() - 1);
        assert!(list.viewport.line() > 0);
        list.drag(AREA, LEN, x - 5, AREA.y);
        assert_eq!(list.viewport.line(), 0);
        assert_eq!(list.release(), None);
    }

    #[test]
    fn the_wheel_scrolls_the_viewport_not_the_selection() {
        let mut list = ListView::new();
        draw(&mut list, None);
        list.wheel(1, 4, LEN);
        assert_eq!(list.viewport.line(), 4);
        assert_eq!(list.selected(), 0);
        assert_eq!(draw(&mut list, None)[0], "row 4");
        // The wheel stops at the end.
        list.wheel(1, 100, LEN);
        assert_eq!(list.viewport.line(), LEN - AREA.height as usize);
    }

    #[test]
    fn keyboard_selection_comes_into_view_when_drawn() {
        let mut list = ListView::new();
        list.navigate(Action::GotoBottom, LEN);
        assert_eq!(list.selected(), LEN - 1);
        let rows = draw(&mut list, None);
        assert_eq!(rows.last().map(String::as_str), Some("row 29"));
        list.select_centered(10, LEN);
        assert_eq!(draw(&mut list, None)[2], "row 10");
    }

    #[test]
    fn only_the_hovered_row_is_underlined() {
        let mut list = ListView::new();
        let mut terminal = Terminal::new(TestBackend::new(30, 10)).unwrap();
        terminal
            .draw(|frame| {
                list.draw(
                    frame,
                    AREA,
                    LEN,
                    look(Some((AREA.x + 3, row_y(1)))),
                    |row| Line::from(format!("row {}", row.index)),
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let underlined = |row: u16| {
            buffer[(AREA.x, row_y(row))]
                .modifier
                .contains(Modifier::UNDERLINED)
        };
        assert!(underlined(1));
        assert!(!underlined(0));
        assert!(!underlined(2));
    }
}

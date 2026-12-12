//! A scrollable list of single-line rows: selection, mouse handling
//! (click-to-activate on release, drag scrolling with inertia, the
//! scrollbar), the wheel, the hover underline, and drawing only the rows on
//! screen. The selection follows the mouse as the library's does (see
//! [`scroll`](super::scroll)).
//!
//! Every list in the TUI other than the library (whose entries vary in
//! height) is a [`ListView`] plus its data: the owner keeps the items and
//! decides what activating one does, and the view keeps everything else. The
//! rect a list is drawn into comes from the
//! [`FrameLayout`](super::frame_layout::FrameLayout), and its mouse handlers
//! are given the same rect, so a click lands on the row that was drawn there.

use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::Line,
    widgets::{List, ListItem},
};

use crate::keys::Action;

use super::{
    layout,
    palette::Palette,
    scroll::{Release, ScrollbarLook, Scroller},
    underline,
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

/// The row of a list drawn in `area`, with `top` on its first row, that is
/// under `mouse`, if any.
pub(crate) fn hovered_row(mouse: Option<(u16, u16)>, area: Rect, top: usize) -> Option<usize> {
    let (x, y) = mouse?;
    area.contains(Position::new(x, y))
        .then(|| top + usize::from(y - area.y))
}

/// The selection and viewport of a list. See the module documentation.
#[derive(Debug, Default)]
pub(crate) struct ListView {
    selected: usize,
    viewport: Scroller,
    reveal: Reveal,
}

impl ListView {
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

    /// Selects the row on `line`, as the selection follows the mouse.
    fn follow(&mut self, line: Option<usize>, len: usize) {
        if let Some(line) = line {
            self.selected = line.min(len.saturating_sub(1));
        }
    }

    /// Stops a fling, as the user takes over.
    fn interrupt(&mut self, len: usize) {
        let line = self.viewport.cancel_inertia();
        self.follow(line, len);
    }

    /// Keeps the selection within `len` rows, as when the items changed.
    pub fn clamp_selection(&mut self, len: usize) {
        self.selected = self.selected.min(len.saturating_sub(1));
    }

    /// Keeps the selection and the viewport on the same items after `count`
    /// items were removed from the front of a list now `len` rows long. A
    /// selection that was removed moves to the first row.
    pub fn remove_front(&mut self, count: usize, len: usize) {
        self.selected = self.selected.saturating_sub(count);
        let line = self.viewport.line().saturating_sub(count);
        self.viewport.set_line(line, len);
    }

    /// Returns to the top with nothing pressed and no motion.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Moves the selection for a navigation action, returning whether
    /// `action` was one.
    pub fn navigate(&mut self, action: Action, len: usize) -> bool {
        if !matches!(
            action,
            Action::MoveUp
                | Action::MoveDown
                | Action::PageUp
                | Action::PageDown
                | Action::GotoTop
                | Action::GotoBottom
        ) {
            return false;
        }
        self.interrupt(len);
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
    fn layout(&mut self, area: Rect, len: usize) {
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

    /// Handles a press at `(x, y)` on the list drawn in `area`: the
    /// scrollbar starts a scrollbar drag, and a row is selected and becomes
    /// a click if it is released without a drag.
    pub fn press(&mut self, area: Rect, len: usize, x: u16, y: u16) {
        if y < area.y || y >= area.bottom() {
            return;
        }
        self.reveal = Reveal::None;
        self.interrupt(len);
        if let Some(line) =
            self.viewport
                .press_scrollbar(self.viewport.scrollbar_column(area, len), len, x, y)
        {
            self.follow(Some(line), len);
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
        let column = self.viewport.scrollbar_column(area, len);
        let line = self.viewport.drag(area, column, len, x, y);
        self.follow(line, len);
    }

    /// Handles the button's release of a list of `len` rows, returning the
    /// row clicked, if the press was a click on one.
    pub fn release(&mut self, len: usize) -> Option<usize> {
        match self.viewport.release() {
            Release::Click(index) => Some(index),
            Release::Follow(line) => {
                self.follow(line, len);
                None
            }
        }
    }

    /// Scrolls the viewport by `steps` rows in `direction` (-1 is up).
    pub fn wheel(&mut self, direction: i32, steps: usize, len: usize) {
        self.reveal = Reveal::None;
        let center = self.viewport.apply_wheel(direction, steps, len);
        self.follow(Some(center), len);
    }

    /// Advances a fling by one tick, returning whether the viewport moved.
    pub fn tick(&mut self, len: usize) -> bool {
        let tick = self.viewport.tick_inertia(len);
        self.follow(tick.follow, len);
        tick.moved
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
        let hovered = hovered_row(look.mouse, area, line).filter(|&i| i < len);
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
                    underline(&mut built.spans);
                }
                ListItem::new(built)
            })
            .collect();
        frame.render_widget(List::new(items), area);
        self.viewport
            .render_scrollbar(frame, area, len, &look.scrollbar);
    }
}

/// How a list is drawn this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ListLook {
    /// The cursor, for the hover underline.
    pub mouse: Option<(u16, u16)>,
    /// Whether the list has focus, which shows its selection.
    pub focused: bool,
    pub scrollbar: ScrollbarLook<'static>,
}

impl ListLook {
    pub fn new(palette: &Palette, mouse: Option<(u16, u16)>, focused: bool) -> Self {
        Self {
            mouse,
            focused,
            scrollbar: ScrollbarLook::new(palette),
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend, style::Modifier};

    use super::*;

    const AREA: Rect = Rect::new(2, 3, 20, 5);
    const LEN: usize = 30;

    /// Draws the list into [`AREA`], as a frame would, returning the text of
    /// each row, with the selection marked by "> ".
    fn draw(list: &mut ListView, mouse: Option<(u16, u16)>) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(30, 10)).unwrap();
        terminal
            .draw(|frame| {
                list.draw(frame, AREA, LEN, look(mouse), |row| {
                    let marker = if row.selected { "> " } else { "" };
                    Line::from(format!("{marker}row {}", row.index))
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
        ListLook::new(&Palette::default(), mouse, true)
    }

    fn row_y(row: u16) -> u16 {
        AREA.y + row
    }

    #[test]
    fn a_click_activates_its_row_on_release() {
        let mut list = ListView::default();
        draw(&mut list, None);
        list.press(AREA, LEN, AREA.x + 1, row_y(2));
        assert_eq!(list.selected(), 2);
        assert_eq!(list.release(LEN), Some(2));
        // A release without a press activates nothing.
        assert_eq!(list.release(LEN), None);
    }

    /// A content drag scrolls rather than activating, and selects the row
    /// under the cursor as it goes.
    #[test]
    fn a_drag_scrolls_and_selects_the_row_under_the_cursor() {
        let mut list = ListView::default();
        list.select(20, LEN);
        assert_eq!(draw(&mut list, None)[0], "row 16");
        list.press(AREA, LEN, AREA.x + 1, row_y(3));
        list.drag(AREA, LEN, AREA.x + 1, row_y(1));
        assert_eq!(list.release(LEN), None);
        assert_eq!(
            draw(&mut list, None),
            ["row 18", "> row 19", "row 20", "row 21", "row 22"]
        );

        // At the top, the list can't scroll with the cursor, so the cursor
        // moves onto another row, which is selected.
        let mut list = ListView::default();
        draw(&mut list, None);
        list.press(AREA, LEN, AREA.x + 1, row_y(0));
        list.drag(AREA, LEN, AREA.x + 1, row_y(3));
        assert_eq!(list.release(LEN), None);
        assert_eq!(
            draw(&mut list, None),
            ["row 0", "row 1", "row 2", "> row 3", "row 4"]
        );
    }

    /// A scrollbar press jumps there and a scrollbar drag follows the
    /// cursor, with the selection at the middle of the viewport.
    #[test]
    fn a_scrollbar_press_jumps_and_drags() {
        let mut list = ListView::default();
        draw(&mut list, None);
        let x = AREA.right() - 1;
        list.press(AREA, LEN, x, AREA.bottom() - 1);
        assert_eq!(
            draw(&mut list, None),
            ["row 24", "row 25", "> row 26", "row 27", "row 28"]
        );
        list.drag(AREA, LEN, x - 5, AREA.y);
        assert_eq!(list.release(LEN), None);
        assert_eq!(
            draw(&mut list, None),
            ["row 0", "row 1", "> row 2", "row 3", "row 4"]
        );
    }

    /// The wheel scrolls the viewport, and the selection snaps to the row
    /// at its middle, as in the library.
    #[test]
    fn the_wheel_snaps_the_selection_to_the_middle_of_the_viewport() {
        let mut list = ListView::default();
        draw(&mut list, None);
        list.wheel(1, 4, LEN);
        assert_eq!(
            draw(&mut list, None),
            ["row 4", "row 5", "> row 6", "row 7", "row 8"]
        );
        list.wheel(1, 100, LEN);
        assert_eq!(
            draw(&mut list, None),
            ["row 25", "row 26", "> row 27", "row 28", "row 29"],
            "the wheel should stop at the end"
        );
    }

    #[test]
    fn keyboard_selection_comes_into_view_when_drawn() {
        let mut list = ListView::default();
        list.navigate(Action::GotoBottom, LEN);
        let rows = draw(&mut list, None);
        assert_eq!(rows.last().map(String::as_str), Some("> row 29"));
        list.select_centered(10, LEN);
        assert_eq!(draw(&mut list, None)[2], "> row 10");
    }

    #[test]
    fn only_the_hovered_row_is_underlined() {
        let mut list = ListView::default();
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

//! Views: the parts of the screen that draw themselves into a framed area,
//! and take keys, the mouse, and the wheel when they have focus or are under
//! the cursor. The library, the search results, the logs, the queue panel,
//! and each sidebar component are all a [`View`], named by a [`ViewId`], so
//! drawing and input reach every one of them through the same path (see
//! [`App::with_view`](crate::app::App::with_view)), with the same
//! [`ViewContext`].
//!
//! Most views are lists, which only differ in what their rows are and what
//! activating one does; they implement [`ListBacked`], and the list
//! plumbing is shared.

use std::borrow::Cow;

use blackbird_client_shared::{
    config::{Layout, SidebarComponent},
    lyrics::LyricsState,
};
use blackbird_core as bc;
use ratatui::{Frame, layout::Rect, style::Color};

use crate::{cover_art::CoverArtCache, keys::Action};

use super::{
    album_art_overlay::AlbumArtOverlay,
    layout::CellMetrics,
    list_view::ListView,
    palette::{Colors, Palette},
};

/// Which panel has keyboard focus. Changed only through
/// [`App::set_focus`](crate::app::App::set_focus), which runs the panels'
/// exit and enter hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusedPanel {
    Library,
    Search,
    /// The sidebar components: in the sidebar column when it is shown, else
    /// as a full panel.
    Sidebar,
    Logs,
    Queue,
    Settings,
}

/// A view. See the module documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewId {
    Library,
    Search,
    Logs,
    /// The queue panel. The queue sidebar component is another instance of
    /// the same view (see [`QueueView`](super::queue::QueueView)).
    Queue,
    Component(SidebarComponent),
}

impl ViewId {
    /// The panel that has focus while the view does.
    pub fn panel(self) -> FocusedPanel {
        match self {
            ViewId::Library => FocusedPanel::Library,
            ViewId::Search => FocusedPanel::Search,
            ViewId::Logs => FocusedPanel::Logs,
            ViewId::Queue => FocusedPanel::Queue,
            ViewId::Component(_) => FocusedPanel::Sidebar,
        }
    }
}

/// Whether a panel handled an action, or left it to the global bindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Handled {
    Yes,
    No,
}

/// What a view asks of the app beyond itself, applied once the view is done.
#[derive(Debug, Clone)]
pub(crate) enum ViewRequest {
    Focus(FocusedPanel),
    OpenOverlay(AlbumArtOverlay),
}

/// What a view draws and acts on.
pub(crate) struct ViewContext<'a> {
    pub logic: &'a bc::Logic,
    pub palette: &'a Palette,
    /// The playing track's lyrics.
    pub lyrics: &'a LyricsState,
    pub layout: &'a Layout,
    /// The terminal's cell geometry, measured for this frame.
    pub cells: CellMetrics,
    pub cover_art: &'a mut CoverArtCache,
    /// The cursor, for hover underlines; `None` while a modal layer owns it.
    pub mouse: Option<(u16, u16)>,
    /// What the view asks of the app.
    pub requests: Vec<ViewRequest>,
}

/// A view. The areas given to a view are the ones it was drawn into, from
/// the frame layout, so the mouse lands on what was drawn.
///
/// A view is drawn inside a frame, which the app draws around it with the
/// view's [`title`](Self::title) and [`border_color`](Self::border_color).
pub(crate) trait View {
    fn title(&self, cx: &ViewContext) -> Cow<'static, str>;
    fn border_color(&self, colors: &Colors) -> Color;
    /// Draws the view into `area`; `focused` shows its selection.
    fn draw(&mut self, frame: &mut Frame, cx: &mut ViewContext, area: Rect, focused: bool);
    /// Handles `action` while the view has focus.
    fn handle_action(&mut self, cx: &mut ViewContext, action: Action) -> Handled;
    /// Scrolls by `steps` rows in `direction` (-1 is up).
    fn wheel(&mut self, cx: &mut ViewContext, direction: i32, steps: usize);
    /// Handles a press at `(x, y)` on the view drawn in `area`. Returns
    /// whether the press starts a drag, which the view then follows with
    /// [`drag`](Self::drag) until the [`release`](Self::release).
    fn press(&mut self, cx: &mut ViewContext, area: Rect, x: u16, y: u16) -> bool;
    fn drag(&mut self, _cx: &mut ViewContext, _area: Rect, _x: u16, _y: u16) {}
    fn release(&mut self, _cx: &mut ViewContext) {}
    /// Advances any animation by a tick, returning whether the view changed.
    fn tick(&mut self, _cx: &mut ViewContext) -> bool {
        false
    }
    /// Whether the view is animating, so it needs smooth frames.
    fn inertia_active(&self) -> bool {
        false
    }
}

/// A view that can be a sidebar component.
pub(crate) trait SidebarView: View {
    /// Returns the view to how it starts: for a newly started track, and when
    /// the sidebar opens as the full panel.
    fn start_afresh(&mut self, logic: &bc::Logic);
}

/// A view that is a [`ListView`] of items. See the module documentation.
pub(crate) trait ListBacked {
    fn title(&self, cx: &ViewContext) -> Cow<'static, str>;
    fn border_color(&self, colors: &Colors) -> Color;
    /// Draws the view into `area` (see [`View::draw`]), with the list in its
    /// [`list_area`](Self::list_area).
    fn draw(&mut self, frame: &mut Frame, cx: &mut ViewContext, area: Rect, focused: bool);
    /// The part of the view's `area` that the list is drawn in.
    fn list_area(&self, area: Rect) -> Rect {
        area
    }
    fn list(&self) -> &ListView;
    fn list_mut(&mut self) -> &mut ListView;
    fn len(&self, cx: &ViewContext) -> usize;
    /// Activates item `index`, as a click on it or `Select` on it does.
    fn activate(&mut self, cx: &mut ViewContext, index: usize);
    /// Handles an action other than activating or navigating.
    fn handle_other(&mut self, _cx: &mut ViewContext, _action: Action) -> Handled {
        Handled::No
    }
}

impl<T: ListBacked> View for T {
    fn title(&self, cx: &ViewContext) -> Cow<'static, str> {
        ListBacked::title(self, cx)
    }

    fn border_color(&self, colors: &Colors) -> Color {
        ListBacked::border_color(self, colors)
    }

    fn draw(&mut self, frame: &mut Frame, cx: &mut ViewContext, area: Rect, focused: bool) {
        ListBacked::draw(self, frame, cx, area, focused);
    }

    fn handle_action(&mut self, cx: &mut ViewContext, action: Action) -> Handled {
        let len = self.len(cx);
        match action {
            Action::Select if len > 0 => {
                let index = self.list().selected();
                self.activate(cx, index);
                Handled::Yes
            }
            _ if self.list_mut().navigate(action, len) => Handled::Yes,
            _ => self.handle_other(cx, action),
        }
    }

    fn wheel(&mut self, cx: &mut ViewContext, direction: i32, steps: usize) {
        let len = self.len(cx);
        self.list_mut().wheel(direction, steps, len);
    }

    fn press(&mut self, cx: &mut ViewContext, area: Rect, x: u16, y: u16) -> bool {
        let len = self.len(cx);
        let area = self.list_area(area);
        self.list_mut().press(area, len, x, y);
        true
    }

    fn drag(&mut self, cx: &mut ViewContext, area: Rect, x: u16, y: u16) {
        let len = self.len(cx);
        let area = self.list_area(area);
        self.list_mut().drag(area, len, x, y);
    }

    /// A click activates the item clicked.
    fn release(&mut self, cx: &mut ViewContext) {
        let len = self.len(cx);
        if let Some(index) = self.list_mut().release(len) {
            self.activate(cx, index);
        }
    }

    fn tick(&mut self, cx: &mut ViewContext) -> bool {
        // An idle list has nothing to tick, and its length can take work to
        // find (the queue builds its window).
        if !self.list().inertia_active() {
            return false;
        }
        let len = self.len(cx);
        self.list_mut().tick(len)
    }

    fn inertia_active(&self) -> bool {
        self.list().inertia_active()
    }
}

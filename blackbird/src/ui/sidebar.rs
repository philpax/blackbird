//! The sidebar: the components configured in the sidebar settings, stacked
//! in the sidebar column, or shown as the main panel when the column is
//! hidden.
//!
//! Each component is a [`SidebarView`], found by its config
//! [`SidebarComponent`] through [`Sidebar::view_mut`]. Every event goes
//! through the trait, so adding a component means adding its config variant
//! and its view, and nothing else.

use blackbird_client_shared::{config::SidebarComponent, style::Style as SharedStyle};
use blackbird_core::{self as bc, blackbird_state::TrackId};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    widgets::{Block, Paragraph},
};
use smallvec::SmallVec;

use crate::{app::App, input::Handled, keys::Action};

use super::{
    ToColor, ViewContext,
    list_view::{ListView, TrackRows},
    lyrics::LyricsView,
    queue::QueueView,
};

/// A view that can be a sidebar component.
///
/// The areas given to a view are the inside of the component's frame, which
/// the sidebar draws with the view's [`title`](Self::title) and
/// [`border_color`](Self::border_color).
pub(crate) trait SidebarView {
    fn title(&self) -> &'static str;
    fn border_color(&self, style: &SharedStyle) -> Color;
    /// Draws the view into `area`; `focused` shows its selection.
    fn draw(&mut self, frame: &mut Frame, cx: &ViewContext, area: Rect, focused: bool);
    /// Handles `action` while the view has focus.
    fn handle_action(&mut self, cx: &ViewContext, action: Action) -> Handled;
    /// Scrolls by `steps` rows in `direction` (-1 is up).
    fn wheel(&mut self, cx: &ViewContext, direction: i32, steps: usize);
    /// Handles a press at `(x, y)` on the view drawn in `area`. Returns
    /// whether the press starts a drag, which the view then follows with
    /// [`drag`](Self::drag) until the [`release`](Self::release).
    fn press(&mut self, cx: &ViewContext, area: Rect, x: u16, y: u16) -> bool;
    fn drag(&mut self, _cx: &ViewContext, _area: Rect, _x: u16, _y: u16) {}
    fn release(&mut self, _cx: &ViewContext) {}
    /// Advances any animation by a tick, returning whether the view changed.
    fn tick(&mut self, _cx: &ViewContext) -> bool {
        false
    }
    /// Whether the view is animating, so it needs smooth frames.
    fn inertia_active(&self) -> bool {
        false
    }
    /// Resets the view for a newly started track.
    fn on_track_started(&mut self, cx: &ViewContext);
}

/// The sidebar components' views, and which of them has focus.
pub(crate) struct Sidebar {
    /// The index of the focused component among the configured components.
    pub focused: usize,
    pub lyrics: LyricsView,
    pub similar_songs: SimilarSongsView,
    pub queue: QueueView,
}

impl Sidebar {
    pub fn new() -> Self {
        Self {
            focused: 0,
            lyrics: LyricsView::new(),
            similar_songs: SimilarSongsView::new(),
            queue: QueueView::new(),
        }
    }

    /// The view of `component`.
    pub fn view_mut(&mut self, component: SidebarComponent) -> &mut dyn SidebarView {
        match component {
            SidebarComponent::Lyrics => &mut self.lyrics,
            SidebarComponent::SimilarSongs => &mut self.similar_songs,
            SidebarComponent::Queue => &mut self.queue,
        }
    }

    /// Every component's view.
    fn views_mut(&mut self) -> impl Iterator<Item = &mut dyn SidebarView> {
        [
            &mut self.lyrics as &mut dyn SidebarView,
            &mut self.similar_songs,
            &mut self.queue,
        ]
        .into_iter()
    }

    /// Keeps the focus on one of `count` components.
    pub fn clamp_focus(&mut self, count: usize) {
        self.focused = self.focused.min(count.saturating_sub(1));
    }
}

/// The similar songs to the playing track.
pub(crate) struct SimilarSongsView {
    pub results: Vec<TrackId>,
    /// The track the results are for, or are being fetched for. `None`
    /// before the first fetch, or when the server doesn't support similar
    /// songs.
    pub track_id: Option<TrackId>,
    pub loading: bool,
    pub list: ListView,
}

impl SimilarSongsView {
    pub fn new() -> Self {
        Self {
            results: Vec::new(),
            track_id: None,
            loading: false,
            list: ListView::new(),
        }
    }

    /// Marks a fetch for `track_id` as in flight.
    pub fn on_fetch_started(&mut self, track_id: &TrackId) {
        self.track_id = Some(track_id.clone());
        self.loading = true;
        self.results.clear();
        self.list.reset();
    }

    /// Takes the results of a fetch. The caller only passes results for the
    /// track the view is for, so stale responses are already filtered.
    pub fn on_loaded(&mut self, data: &bc::SimilarSongsData) {
        self.track_id = Some(data.track_id.clone());
        self.loading = false;
        self.results = data.similar.iter().map(|track| track.id.clone()).collect();
        self.list.reset();
    }

    /// Plays result `index`, a fresh pick from outside the queue, so it
    /// re-anchors the queue.
    fn play(&self, logic: &bc::Logic, index: usize) {
        if let Some(track_id) = self.results.get(index) {
            logic.request_play_track(track_id, bc::PlayPick::Anchor);
        }
    }
}

impl SidebarView for SimilarSongsView {
    fn title(&self) -> &'static str {
        " Similar songs "
    }

    fn border_color(&self, style: &SharedStyle) -> Color {
        style.sidebar.similar_border().to_color()
    }

    fn draw(&mut self, frame: &mut Frame, cx: &ViewContext, area: Rect, focused: bool) {
        let message = if self.loading {
            Some("Loading similar songs...")
        } else if self.results.is_empty() && self.track_id.is_some() {
            Some("No similar songs available for this track.")
        } else if self.results.is_empty() {
            Some("Not supported by server.")
        } else {
            None
        };
        if let Some(message) = message {
            let message = Paragraph::new(message)
                .style(Style::default().fg(cx.style.library.track_duration().to_color()));
            frame.render_widget(message, area);
            return;
        }
        let library = cx.logic.library();
        self.list.draw_tracks(
            frame,
            area,
            TrackRows {
                tracks: &self.results,
                current: None,
                library: &library,
                style: cx.style,
            },
            cx.mouse,
            focused,
        );
    }

    fn handle_action(&mut self, cx: &ViewContext, action: Action) -> Handled {
        match action {
            Action::Select => self.play(cx.logic, self.list.selected()),
            _ if self.list.navigate(action, self.results.len()) => {}
            _ => return Handled::No,
        }
        Handled::Yes
    }

    fn wheel(&mut self, _cx: &ViewContext, direction: i32, steps: usize) {
        self.list.wheel(direction, steps, self.results.len());
    }

    fn press(&mut self, _cx: &ViewContext, area: Rect, x: u16, y: u16) -> bool {
        self.list.press(area, self.results.len(), x, y);
        true
    }

    fn drag(&mut self, _cx: &ViewContext, area: Rect, x: u16, y: u16) {
        self.list.drag(area, self.results.len(), x, y);
    }

    /// A click plays the result clicked.
    fn release(&mut self, cx: &ViewContext) {
        if let Some(index) = self.list.release() {
            self.play(cx.logic, index);
        }
    }

    fn tick(&mut self, _cx: &ViewContext) -> bool {
        self.list.tick(self.results.len())
    }

    fn inertia_active(&self) -> bool {
        self.list.inertia_active()
    }

    fn on_track_started(&mut self, _cx: &ViewContext) {
        self.results.clear();
        self.track_id = None;
        self.loading = false;
        self.list.reset();
    }
}

/// A sidebar component where the frame layout put it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SidebarSlot {
    pub component: SidebarComponent,
    /// The component with its frame.
    pub rect: Rect,
    /// The inside of the frame, where the view is drawn.
    pub inner: Rect,
}

/// Splits `area` vertically among components in proportion to `heights`,
/// one rect per height.
pub(crate) fn sidebar_layout(area: Rect, heights: &[f32]) -> SmallVec<[Rect; 4]> {
    let mut rects = SmallVec::new();
    if heights.is_empty() || area.height == 0 {
        return rects;
    }
    let sum: f32 = heights.iter().sum();
    let total = area.height as f32;
    let mut y = area.y;
    for (i, height) in heights.iter().enumerate() {
        let rows = if i == heights.len() - 1 {
            // The last component absorbs any rounding remainder.
            area.bottom() - y
        } else if sum > 0.0 {
            ((total * height / sum).round() as u16)
                .max(1)
                .min(area.bottom() - y)
        } else {
            (area.height / heights.len() as u16).max(1)
        };
        rects.push(Rect::new(area.x, y, area.width, rows));
        y += rows;
    }
    rects
}

/// The message shown in place of a sidebar with no components.
pub(crate) const EMPTY_SIDEBAR_MESSAGE: &str = "No sidebar components enabled.";

/// Draws the sidebar column at `area` when it has no components.
pub fn draw_empty(frame: &mut Frame, app: &App, area: Rect) {
    let msg = Paragraph::new(EMPTY_SIDEBAR_MESSAGE)
        .style(Style::default().fg(app.config.shared.style.library.track_duration().to_color()));
    frame.render_widget(msg, Block::bordered().inner(area));
}

/// Draws each sidebar component into its slot from the frame layout, in the
/// sidebar column or as the main panel. The focused component is drawn as
/// focused when `focused` is set.
pub fn draw_components(frame: &mut Frame, app: &mut App, focused: bool) {
    let slots = app.layout.sidebar_components.clone();
    for (index, slot) in slots.into_iter().enumerate() {
        let is_focused = focused && index == app.sidebar.focused;
        let (view, cx) = app.sidebar_view(slot.component);
        let block = super::framed_block(view.title(), view.border_color(cx.style));
        frame.render_widget(block, slot.rect);
        if slot.inner.width > 0 && slot.inner.height > 0 {
            view.draw(frame, &cx, slot.inner, is_focused);
        }
    }
}

/// Handles `action` with the sidebar focused, in its focused component.
pub(crate) fn handle_action(app: &mut App, action: Action) -> Handled {
    let Some(component) = app.focused_sidebar_component() else {
        return Handled::No;
    };
    let (view, cx) = app.sidebar_view(component);
    view.handle_action(&cx, action)
}

/// Scrolls the sidebar component in slot `index`, which takes focus.
pub(crate) fn wheel(app: &mut App, index: usize, direction: i32, steps: usize) {
    let Some(slot) = app.layout.sidebar_components.get(index).copied() else {
        return;
    };
    app.sidebar.focused = index;
    let (view, cx) = app.sidebar_view(slot.component);
    view.wheel(&cx, direction, steps);
}

/// Scrolls the focused sidebar component.
pub(crate) fn wheel_focused(app: &mut App, direction: i32, steps: usize) {
    if let Some(component) = app.focused_sidebar_component() {
        let (view, cx) = app.sidebar_view(component);
        view.wheel(&cx, direction, steps);
    }
}

/// Handles a press on the sidebar component in slot `index`, which takes
/// focus. Returns the component if the press starts a drag.
pub(crate) fn press(app: &mut App, index: usize, x: u16, y: u16) -> Option<SidebarComponent> {
    let slot = app.layout.sidebar_components.get(index).copied()?;
    app.sidebar.focused = index;
    let (view, cx) = app.sidebar_view(slot.component);
    view.press(&cx, slot.inner, x, y).then_some(slot.component)
}

/// Continues a drag that started on `component`.
pub(crate) fn drag(app: &mut App, component: SidebarComponent, x: u16, y: u16) {
    let Some(slot) = app.layout.sidebar_slot(component) else {
        return;
    };
    let (view, cx) = app.sidebar_view(component);
    view.drag(&cx, slot.inner, x, y);
}

/// Ends a drag that started on `component`.
pub(crate) fn release(app: &mut App, component: SidebarComponent) {
    let (view, cx) = app.sidebar_view(component);
    view.release(&cx);
}

/// Advances the shown components' animations by a tick. Returns whether any
/// changed, and whether any is still animating.
pub(crate) fn tick(app: &mut App) -> (bool, bool) {
    let mut changed = false;
    let mut animating = false;
    for component in app.shown_sidebar_components().to_vec() {
        let (view, cx) = app.sidebar_view(component);
        changed |= view.tick(&cx);
        animating |= view.inertia_active();
    }
    (changed, animating)
}

/// Resets every component's view for a newly started track.
pub(crate) fn on_track_started(app: &mut App) {
    let mouse = app.panel_mouse_position();
    let cx = ViewContext {
        logic: &app.logic,
        style: &app.config.shared.style,
        lyrics: &app.lyrics,
        mouse,
    };
    for view in app.sidebar.views_mut() {
        view.on_track_started(&cx);
    }
}

#[cfg(test)]
mod tests {
    use blackbird_core::test_support::track;

    use super::*;
    use crate::test_support::test_app;

    fn assert_tiles(area: Rect, rects: &[Rect]) {
        assert_eq!(rects[0].y, area.y);
        for pair in rects.windows(2) {
            assert_eq!(pair[1].y, pair[0].bottom());
        }
        assert_eq!(rects.last().unwrap().bottom(), area.bottom());
        assert!(rects.iter().all(|r| r.height >= 1));
    }

    #[test]
    fn components_tile_the_sidebar_in_proportion() {
        let area = Rect::new(0, 4, 20, 30);
        let rects = sidebar_layout(area, &[0.5, 0.5]);
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0].height, 15);
        assert_tiles(area, &rects);

        let rects = sidebar_layout(Rect::new(3, 5, 20, 12), &[1.0]);
        assert_eq!(rects[0], Rect::new(3, 5, 20, 12));
    }

    /// Fractions that don't sum to 1 (as only a hand-edited config can
    /// have) are normalised, so the rects never overflow the area.
    #[test]
    fn unnormalised_heights_still_tile_the_sidebar() {
        let area = Rect::new(0, 0, 20, 100);
        let rects = sidebar_layout(area, &[0.95, 0.95, 0.95]);
        assert_eq!(rects.len(), 3);
        assert_tiles(area, &rects);
    }

    fn data(track_id: &str, similar: &[&str]) -> bc::SimilarSongsData {
        bc::SimilarSongsData {
            track_id: TrackId(track_id.into()),
            similar: similar.iter().map(|id| track(id)).collect(),
        }
    }

    #[test]
    fn similar_songs_are_kept_until_the_next_track() {
        let app = test_app();
        let cx = ViewContext {
            logic: &app.logic,
            style: &app.config.shared.style,
            lyrics: &app.lyrics,
            mouse: None,
        };
        let mut view = SimilarSongsView::new();
        view.on_fetch_started(&TrackId("current".into()));
        assert!(view.loading);
        view.on_loaded(&data("current", &["a"]));
        assert_eq!(view.track_id, Some(TrackId("current".into())));
        assert_eq!(view.results.len(), 1);

        view.on_track_started(&cx);
        assert_eq!(view.track_id, None);
        assert!(view.results.is_empty());
    }
}

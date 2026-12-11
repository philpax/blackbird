//! The sidebar: the components configured in the sidebar settings, stacked
//! in the sidebar column, or shown as the main panel when the column is
//! hidden.
//!
//! Each component is a [`SidebarView`], found by its config
//! [`SidebarComponent`] through [`Sidebar::view_mut`]. Every event goes
//! through the trait, so adding a component means adding its config
//! variant, its view, and the view's field in [`Sidebar`] with its arms in
//! [`Sidebar::view_mut`] and `views_mut`.

use blackbird_client_shared::config::SidebarComponent;
use ratatui::{Frame, layout::Rect, style::Color, widgets::Block};
use smallvec::SmallVec;

use crate::app::App;

use super::{
    dim_message,
    lyrics::LyricsView,
    palette::Colors,
    queue::QueueView,
    similar_songs::SimilarSongsView,
    view::{View, ViewContext},
};

/// A view that can be a sidebar component.
///
/// The areas given to a view are the inside of the component's frame, which
/// the sidebar draws with the view's [`title`](Self::title) and
/// [`border_color`](Self::border_color).
pub(crate) trait SidebarView: View {
    fn title(&self) -> &'static str;
    fn border_color(&self, colors: &Colors) -> Color;
    /// Draws the view into `area`; `focused` shows its selection.
    fn draw(&mut self, frame: &mut Frame, cx: &ViewContext, area: Rect, focused: bool);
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
    frame.render_widget(
        dim_message(EMPTY_SIDEBAR_MESSAGE, &app.palette),
        Block::bordered().inner(area),
    );
}

/// Draws each sidebar component into its slot from the frame layout, in the
/// sidebar column or as the main panel. The focused component is drawn as
/// focused when `focused` is set.
pub fn draw_components(frame: &mut Frame, app: &mut App, focused: bool) {
    let slots = app.layout.sidebar_components.clone();
    for (index, slot) in slots.into_iter().enumerate() {
        let is_focused = focused && index == app.sidebar.focused;
        let (view, cx) = app.sidebar_view(slot.component);
        let block = super::framed_block(view.title(), view.border_color(&cx.palette.colors));
        frame.render_widget(block, slot.rect);
        if slot.inner.width > 0 && slot.inner.height > 0 {
            view.draw(frame, &cx, slot.inner, is_focused);
        }
    }
}

/// Resets every component's view for a newly started track.
pub(crate) fn on_track_started(app: &mut App) {
    let (sidebar, _, cx) = app.views();
    for view in sidebar.views_mut() {
        view.on_track_started(&cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}

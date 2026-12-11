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
use blackbird_core as bc;
use ratatui::{Frame, layout::Rect, widgets::Block};
use smallvec::SmallVec;

use crate::app::App;

use super::{
    dim_message, draw_view,
    lyrics::LyricsView,
    queue::QueueView,
    similar_songs::SimilarSongsView,
    view::{View, ViewId},
};

/// A view that can be a sidebar component.
pub(crate) trait SidebarView: View {
    /// Resets the view for a newly started track.
    fn on_track_started(&mut self, logic: &bc::Logic);
}

/// The sidebar components' views, and which of them has focus.
pub(crate) struct Sidebar {
    /// The index of the focused component among the configured components.
    pub focused: usize,
    pub lyrics: LyricsView,
    pub similar_songs: SimilarSongsView,
    pub queue: QueueView,
}

impl Default for Sidebar {
    fn default() -> Self {
        Self {
            focused: 0,
            lyrics: LyricsView::default(),
            similar_songs: SimilarSongsView::default(),
            queue: QueueView::component(),
        }
    }
}

impl Sidebar {
    /// The view of `component`.
    pub fn view_mut(&mut self, component: SidebarComponent) -> &mut dyn SidebarView {
        match component {
            SidebarComponent::Lyrics => &mut self.lyrics,
            SidebarComponent::SimilarSongs => &mut self.similar_songs,
            SidebarComponent::Queue => &mut self.queue,
        }
    }

    /// Every component's view.
    pub fn views_mut(&mut self) -> impl Iterator<Item = &mut dyn SidebarView> {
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
/// fractions summing to 1 (see
/// [`SidebarSettings::heights`](blackbird_client_shared::config::SidebarSettings::heights)),
/// one rect per height.
pub(crate) fn sidebar_layout(area: Rect, heights: &[f32]) -> SmallVec<[Rect; 4]> {
    let mut rects = SmallVec::new();
    if heights.is_empty() || area.height == 0 {
        return rects;
    }
    let total = area.height as f32;
    let mut y = area.y;
    for (i, height) in heights.iter().enumerate() {
        let rows = if i == heights.len() - 1 {
            // The last component absorbs any rounding remainder.
            area.bottom() - y
        } else {
            ((total * height).round() as u16)
                .max(1)
                .min(area.bottom() - y)
        };
        rects.push(Rect::new(area.x, y, area.width, rows));
        y += rows;
    }
    rects
}

/// The message shown in place of a sidebar with no components.
pub(crate) const EMPTY_SIDEBAR_MESSAGE: &str = "No sidebar components enabled.";

/// Draws the message of a sidebar with no components on the first row
/// inside `area`: the sidebar column, or the main panel over the library.
pub fn draw_empty(frame: &mut Frame, app: &App, area: Rect) {
    let inner = Block::bordered().inner(area);
    frame.render_widget(
        dim_message(EMPTY_SIDEBAR_MESSAGE, &app.palette),
        Rect {
            height: inner.height.min(1),
            ..inner
        },
    );
}

/// Draws each sidebar component into its slot from the frame layout, in the
/// sidebar column or as the main panel. The focused component is drawn as
/// focused when `focused` is set.
pub fn draw_components(frame: &mut Frame, app: &mut App, focused: bool) {
    let slots = app.layout.sidebar_components.clone();
    for (index, slot) in slots.into_iter().enumerate() {
        let is_focused = focused && index == app.sidebar.focused;
        draw_view(
            frame,
            app,
            ViewId::Component(slot.component),
            Some(slot.rect),
            slot.inner,
            is_focused,
        );
    }
}

#[cfg(test)]
mod tests {
    use blackbird_core::test_support::raw_library;

    use super::*;
    use crate::{
        app::FocusedPanel,
        test_support::{screen_text, test_app},
    };

    /// The empty sidebar panel shows its message over the library without
    /// dimming the library's rows.
    #[test]
    fn the_empty_sidebar_message_leaves_the_library_alone() {
        let mut app = test_app();
        app.logic
            .replace_library(raw_library(&[("A", &["a1", "a2", "a3", "a4"])]));
        app.config.sidebar_mut().set_components(Vec::new());
        app.set_focus(FocusedPanel::Sidebar);
        let buffer = app.render(80, 24);
        assert!(screen_text(&buffer).contains(EMPTY_SIDEBAR_MESSAGE));
        let panel = app.layout.panel;
        let dim = app.palette.colors.general.dim;
        let undimmed = (panel.y + 2..panel.bottom())
            .flat_map(|y| (panel.x..panel.right()).map(move |x| (x, y)))
            .any(|(x, y)| buffer[(x, y)].symbol() != " " && buffer[(x, y)].fg != dim);
        assert!(undimmed, "{}", screen_text(&buffer));
    }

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

    /// Rounding never makes the rects overflow the area, even when each
    /// component is given at least a row.
    #[test]
    fn small_shares_still_tile_the_sidebar() {
        let area = Rect::new(0, 0, 20, 3);
        let rects = sidebar_layout(area, &[0.05, 0.05, 0.9]);
        assert_eq!(rects.len(), 3);
        assert_tiles(area, &rects);
    }
}

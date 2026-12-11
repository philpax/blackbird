use blackbird_client_shared::config::SidebarComponent;
use blackbird_core::{self as bc, blackbird_state::TrackId};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, List, ListItem, ListState, Paragraph},
};
use smallvec::SmallVec;

use crate::{app::App, input::Handled, keys::Action};

use super::{ToColor, layout};

/// The sidebar component order/focus wrapper.
///
/// The per-component states (`LyricsViewState`, `SimilarSongsState`) live on
/// `App` (`app.lyrics`, `app.similar_songs`); this struct only holds the
/// configured order and which component has keyboard focus. To add a new
/// component: add a config variant, plus switch arms in `draw_component`,
/// `handle_action`, `handle_mouse_click`, and `handle_scroll`.
#[derive(Debug, Clone)]
pub struct SidebarState {
    /// The configured component order, mapped from the shared config.
    pub order: SmallVec<[SidebarComponentId; 4]>,
    /// Index into `order` of the focused component (when the sidebar has focus).
    pub focused_component: usize,
}

/// Runtime sidebar component IDs, mapped from the shared config enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarComponentId {
    Lyrics,
    SimilarSongs,
    Queue,
}

impl From<SidebarComponent> for SidebarComponentId {
    fn from(c: SidebarComponent) -> Self {
        match c {
            SidebarComponent::Lyrics => SidebarComponentId::Lyrics,
            SidebarComponent::SimilarSongs => SidebarComponentId::SimilarSongs,
            SidebarComponent::Queue => SidebarComponentId::Queue,
        }
    }
}

impl SidebarState {
    /// Builds the runtime order from the shared config.
    pub fn from_config(config: &crate::config::Config) -> Self {
        let order = config
            .shared
            .layout
            .shared
            .sidebar
            .components()
            .iter()
            .map(|c| SidebarComponentId::from(*c))
            .collect();
        Self {
            order,
            focused_component: 0,
        }
    }

    /// Rebuilds the order from the shared config, re-mapping the focused
    /// component to the new order so focus doesn't drift.
    pub fn update_from_config(&mut self, config: &crate::config::Config) {
        let order: SmallVec<[SidebarComponentId; 4]> = config
            .shared
            .layout
            .shared
            .sidebar
            .components()
            .iter()
            .map(|c| SidebarComponentId::from(*c))
            .collect();
        if order.is_empty() {
            self.focused_component = 0;
        } else {
            self.focused_component = self.focused_component.min(order.len() - 1);
        }
        self.order = order;
    }

    /// Whether the sidebar has any components.
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// Whether the similar-songs component is enabled in the sidebar order.
    pub fn similar_songs_enabled(&self) -> bool {
        self.order.contains(&SidebarComponentId::SimilarSongs)
    }

    /// Whether the queue component is enabled in the sidebar order.
    pub fn queue_enabled(&self) -> bool {
        self.order.contains(&SidebarComponentId::Queue)
    }
}

/// State for the similar-songs list, modeled on `SearchState`.
pub struct SimilarSongsState {
    /// Track IDs of the similar songs (filtered to non-directory entries).
    pub results: Vec<TrackId>,
    /// The track this list was fetched for. `None` before the first fetch or
    /// when the state is reset for a new track.
    pub track_id: Option<TrackId>,
    /// Keyboard-selected result index.
    pub selected_index: usize,
    /// Whether a fetch is in flight.
    pub loading: bool,
    /// Shared scroll/drag/inertia mechanism. Each result is one line.
    pub viewport: super::scroll::Scroller,
    /// Pending click at `(x, y, result_index)`. Resolved on mouse-up.
    pub click_pending: Option<(u16, u16, usize)>,
}

impl SimilarSongsState {
    pub fn new() -> Self {
        Self {
            results: Vec::new(),
            track_id: None,
            selected_index: 0,
            loading: false,
            viewport: super::scroll::Scroller::new(),
            click_pending: None,
        }
    }

    /// Resets all state for a new track.
    pub fn reset(&mut self) {
        self.results.clear();
        self.track_id = None;
        self.selected_index = 0;
        self.loading = false;
        self.viewport = super::scroll::Scroller::new();
        self.click_pending = None;
    }

    /// Marks a similar-songs fetch as in flight for `track_id`.
    pub fn on_fetch_started(&mut self, track_id: &TrackId) {
        self.track_id = Some(track_id.clone());
        self.loading = true;
        self.results.clear();
        self.selected_index = 0;
    }

    /// Clamps `selected_index` into the results range, resetting to 0 when the
    /// list is empty. Shared by `on_loaded` and the selection-movement paths so
    /// a shrinking result set never leaves the selection out of range.
    fn clamp_selection(&mut self) {
        if self.results.is_empty() {
            self.selected_index = 0;
        } else {
            self.selected_index = self.selected_index.min(self.results.len() - 1);
        }
    }

    /// Called when similar-songs data arrives. The caller only forwards data
    /// for the *current* track, so stale responses are already filtered.
    pub fn on_loaded(&mut self, data: &bc::SimilarSongsData) {
        self.track_id = Some(data.track_id.clone());
        self.loading = false;
        self.results = data.similar.iter().map(|track| track.id.clone()).collect();
        self.clamp_selection();
        self.viewport.cancel_inertia();
        self.viewport.clamp(self.results.len());
    }

    /// Ensure the selected index is within the visible window.
    fn ensure_selection_visible(&mut self) {
        let visible_height = self.viewport.visible_height;
        if visible_height == 0 {
            return;
        }
        if self.selected_index < self.viewport.line {
            self.viewport.line = self.selected_index;
        } else if self.selected_index >= self.viewport.line + visible_height {
            self.viewport.line = self.selected_index + 1 - visible_height;
        }
    }

    /// Handle a left-mouse-down inside the similar-songs results area.
    pub fn handle_mouse_click(&mut self, area: Rect, x: u16, y: u16) {
        let results = results_area(area);
        if y < results.y || y >= results.y + results.height || self.results.is_empty() {
            return;
        }

        if self.viewport.needs_scrollbar(self.results.len())
            && super::scroll::is_in_scrollbar_column(results, x, 1)
        {
            self.viewport
                .apply_scrollbar_drag(y, self.results.len(), results.y, results.height);
            self.click_pending = None;
            return;
        }

        let row_in_list = (y - results.y) as usize;
        let clicked_index = self.viewport.line + row_in_list;
        if clicked_index < self.results.len() {
            self.selected_index = clicked_index;
            self.click_pending = Some((x, y, clicked_index));
            self.viewport.drag_last_y = Some(y);
        }
    }

    /// Handle a left-mouse-drag inside the similar-songs results area.
    pub fn handle_mouse_drag(&mut self, area: Rect, x: u16, y: u16) {
        let results = results_area(area);
        let total = self.results.len();

        if self.viewport.scrollbar_dragging && y >= results.y && y < results.y + results.height {
            self.viewport
                .apply_scrollbar_drag(y, total, results.y, results.height);
            self.click_pending = None;
            return;
        }

        if self.viewport.needs_scrollbar(total)
            && super::scroll::is_in_scrollbar_column(results, x, 1)
            && y >= results.y
            && y < results.y + results.height
        {
            self.viewport
                .apply_scrollbar_drag(y, total, results.y, results.height);
            self.click_pending = None;
            return;
        }

        if self.click_pending.is_none() && !self.viewport.dragging {
            return;
        }
        self.click_pending = None;
        self.viewport.apply_content_drag(y, total);
    }

    /// Handle a left-mouse-up; returns the clicked track if a click is resolved.
    pub fn handle_mouse_up(&mut self) -> Option<TrackId> {
        let pending = self.click_pending.take();
        let outcome = self.viewport.end_drag();
        if outcome != super::scroll::EndDragOutcome::Idle {
            return None;
        }
        pending
            .and_then(|(_x, _y, index)| self.results.get(index))
            .cloned()
    }

    /// Handle a mouse-wheel scroll.
    pub fn handle_scroll(&mut self, direction: i32, steps: usize) {
        self.viewport
            .apply_wheel(direction, steps, self.results.len());
    }

    /// Advance inertia; returns true if the viewport moved.
    pub fn tick_inertia(&mut self) -> bool {
        matches!(
            self.viewport.tick_inertia(self.results.len()),
            super::scroll::InertiaTick::Moved
        )
    }

    /// Handle an action; plays the selected track on `Select`.
    pub fn handle_action(&mut self, logic: &bc::Logic, action: Action) -> Handled {
        match action {
            Action::MoveUp => {
                if self.selected_index > 0 {
                    self.selected_index -= 1;
                    self.ensure_selection_visible();
                }
            }
            Action::MoveDown => {
                if self.selected_index + 1 < self.results.len() {
                    self.selected_index += 1;
                    self.ensure_selection_visible();
                }
            }
            Action::PageUp => move_selection_by(self, -(layout::PAGE_SCROLL_SIZE as i32)),
            Action::PageDown => move_selection_by(self, layout::PAGE_SCROLL_SIZE as i32),
            Action::Select => {
                if let Some(track_id) = self.results.get(self.selected_index) {
                    logic.request_play_track(track_id, bc::PlayPick::Anchor);
                }
            }
            _ => return Handled::No,
        }
        Handled::Yes
    }
}

fn move_selection_by(state: &mut SimilarSongsState, delta: i32) {
    if state.results.is_empty() {
        return;
    }
    let new_index = (state.selected_index as i32 + delta).clamp(0, state.results.len() as i32 - 1);
    state.selected_index = new_index as usize;
    state.ensure_selection_visible();
}

/// State for the queue sidebar component. Reads live data on each draw.
pub struct QueueSidebarState {
    /// Keyboard-selected index within the queue window.
    pub selected_index: usize,
    /// Shared scroll/drag/inertia mechanism.
    pub viewport: super::scroll::Scroller,
    /// Pending click at `(x, y, track_index)`. Resolved on mouse-up.
    pub click_pending: Option<(u16, u16, usize)>,
    /// Whether the viewport needs to be centered on the current track. Set to
    /// true after a track change; cleared once the user scrolls or navigates.
    pub needs_center: bool,
}

impl QueueSidebarState {
    pub fn new() -> Self {
        Self {
            selected_index: 0,
            viewport: super::scroll::Scroller::new(),
            click_pending: None,
            needs_center: true,
        }
    }

    /// Resets all state for a new track.
    pub fn reset(&mut self) {
        self.selected_index = 0;
        self.viewport = super::scroll::Scroller::new();
        self.click_pending = None;
        self.needs_center = true;
    }

    /// Ensure the selected index is within the visible window.
    fn ensure_selection_visible(&mut self) {
        let visible_height = self.viewport.visible_height;
        if visible_height == 0 {
            return;
        }
        if self.selected_index < self.viewport.line {
            self.viewport.line = self.selected_index;
        } else if self.selected_index >= self.viewport.line + visible_height {
            self.viewport.line = self.selected_index + 1 - visible_height;
        }
    }

    /// Handle a left-mouse-down inside the queue results area.
    pub fn handle_mouse_click(&mut self, area: Rect, x: u16, y: u16, total_items: usize) {
        let results = results_area(area);
        if y < results.y || y >= results.y + results.height || total_items == 0 {
            return;
        }

        if self.viewport.needs_scrollbar(total_items)
            && super::scroll::is_in_scrollbar_column(results, x, 1)
        {
            self.viewport
                .apply_scrollbar_drag(y, total_items, results.y, results.height);
            self.click_pending = None;
            return;
        }

        let row_in_list = (y - results.y) as usize;
        let clicked_index = self.viewport.line + row_in_list;
        if clicked_index < total_items {
            self.selected_index = clicked_index;
            self.click_pending = Some((x, y, clicked_index));
            self.viewport.drag_last_y = Some(y);
        }
    }

    /// Handle a left-mouse-drag inside the queue results area.
    pub fn handle_mouse_drag(&mut self, area: Rect, x: u16, y: u16, total_items: usize) {
        let results = results_area(area);

        if self.viewport.scrollbar_dragging && y >= results.y && y < results.y + results.height {
            self.viewport
                .apply_scrollbar_drag(y, total_items, results.y, results.height);
            self.click_pending = None;
            return;
        }

        if self.viewport.needs_scrollbar(total_items)
            && super::scroll::is_in_scrollbar_column(results, x, 1)
            && y >= results.y
            && y < results.y + results.height
        {
            self.viewport
                .apply_scrollbar_drag(y, total_items, results.y, results.height);
            self.click_pending = None;
            return;
        }

        if self.click_pending.is_none() && !self.viewport.dragging {
            return;
        }
        self.click_pending = None;
        self.viewport.apply_content_drag(y, total_items);
    }

    /// Resolves a pending click by looking up the track at the clicked window
    /// index and navigating to it within the existing queue. The click is
    /// cancelled by a drag, or silently dropped if the index no longer maps to
    /// a track (the queue can change between press and release).
    pub fn handle_mouse_up(&mut self, logic: &bc::Logic) {
        let pending = self.click_pending.take();
        let outcome = self.viewport.end_drag();
        if outcome != super::scroll::EndDragOutcome::Idle {
            return;
        }
        let (_x, _y, index) = match pending {
            Some(p) => p,
            None => return,
        };
        super::queue::play_queue_index(logic, index);
    }

    /// Handle a mouse-wheel scroll.
    pub fn handle_scroll(&mut self, direction: i32, steps: usize, total_items: usize) {
        self.viewport.apply_wheel(direction, steps, total_items);
    }

    /// Advance inertia; returns true if the viewport moved.
    pub fn tick_inertia(&mut self, total_items: usize) -> bool {
        matches!(
            self.viewport.tick_inertia(total_items),
            super::scroll::InertiaTick::Moved
        )
    }

    /// Handle an action; plays the selected track on `Select`.
    pub fn handle_action(&mut self, logic: &bc::Logic, action: Action) -> Handled {
        let total_items = logic.queue_window(crate::ui::queue::QUEUE_RADIUS).len();
        let page = layout::PAGE_SCROLL_SIZE;
        match action {
            Action::MoveUp | Action::MoveDown | Action::PageUp | Action::PageDown
                if total_items == 0 => {}
            Action::MoveUp => {
                self.selected_index = self.selected_index.saturating_sub(1);
                self.ensure_selection_visible();
            }
            Action::MoveDown => {
                self.selected_index = (self.selected_index + 1).min(total_items - 1);
                self.ensure_selection_visible();
            }
            Action::PageUp => {
                self.selected_index = self.selected_index.saturating_sub(page);
                self.ensure_selection_visible();
            }
            Action::PageDown => {
                self.selected_index = (self.selected_index + page).min(total_items - 1);
                self.ensure_selection_visible();
            }
            Action::Select => super::queue::play_queue_index(logic, self.selected_index),
            _ => return Handled::No,
        }
        Handled::Yes
    }
}

/// The message shown in place of a sidebar with no components.
pub(crate) const EMPTY_SIDEBAR_MESSAGE: &str = "No sidebar components enabled.";

/// Draws the sidebar column at `area` when it has no components.
pub fn draw_empty(frame: &mut Frame, app: &App, area: Rect) {
    let msg = Paragraph::new(EMPTY_SIDEBAR_MESSAGE)
        .style(Style::default().fg(app.config.shared.style.library.track_duration().to_color()));
    frame.render_widget(msg, Block::bordered().inner(area));
}

/// Draws each sidebar component into its rect from the frame layout, in the
/// sidebar column or as the main panel. The focused component is drawn as
/// focused when `focused` is set.
pub fn draw_components(frame: &mut Frame, app: &mut App, focused: bool) {
    let components = app.layout.sidebar_components.clone();
    for (idx, (component, rect)) in components.into_iter().enumerate() {
        let is_focused = focused && idx == app.sidebar.focused_component;
        draw_component(frame, app, component, rect, is_focused);
    }
}

/// Draws a single component into `area`.
fn draw_component(
    frame: &mut Frame,
    app: &mut App,
    component: SidebarComponentId,
    area: Rect,
    focused: bool,
) {
    match component {
        SidebarComponentId::Lyrics => {
            let mouse = app.panel_mouse_position();
            super::lyrics::draw_lyrics_component(
                frame,
                &mut app.lyrics,
                &app.config.shared.style,
                app.logic.get_playing_position(),
                area,
                focused,
                mouse,
            );
        }
        SidebarComponentId::SimilarSongs => {
            draw_similar_songs(frame, app, area, focused);
        }
        SidebarComponentId::Queue => {
            draw_queue_sidebar(frame, app, area, focused);
        }
    }
}

/// Splits `area` vertically among the sidebar components by proportional
/// height. The fractions come from `config.shared.layout.shared.sidebar.heights`; when
/// they're missing or mismatched, falls back to equal shares.
pub(crate) fn sidebar_layout(area: Rect, app: &App) -> SmallVec<[Rect; 4]> {
    let order = &app.sidebar.order;
    let mut rects = SmallVec::new();
    if order.is_empty() || area.height == 0 {
        return rects;
    }
    let heights = app.config.shared.layout.shared.sidebar.heights();
    let fractions: SmallVec<[f32; 4]> = if heights.len() == order.len() {
        let sum: f32 = heights.iter().sum();
        if sum <= 0.0 {
            SmallVec::from_elem(1.0 / order.len() as f32, order.len())
        } else {
            heights.iter().map(|h| h / sum).collect()
        }
    } else {
        SmallVec::from_elem(1.0 / order.len() as f32, order.len())
    };

    let total = area.height as f32;
    let mut y = area.y;
    for (i, fraction) in fractions.iter().enumerate() {
        let height = if i == fractions.len() - 1 {
            // Last component absorbs any rounding remainder.
            area.y + area.height - y
        } else {
            ((total * fraction).round() as u16).max(1)
        };
        rects.push(Rect::new(area.x, y, area.width, height));
        y += height;
    }
    rects
}

/// Draws the similar-songs component (bordered block + result list).
pub fn draw_similar_songs(frame: &mut Frame, app: &mut App, area: Rect, focused: bool) {
    let style = &app.config.shared.style;
    let block = super::framed_block(" Similar songs ", style.sidebar.similar_border().to_color());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let mouse = app.panel_mouse_position();
    let similar = &mut app.similar_songs;

    if similar.loading {
        let loading = Paragraph::new("Loading similar songs...")
            .style(Style::default().fg(style.library.track_duration().to_color()));
        frame.render_widget(loading, inner);
        return;
    }

    if similar.results.is_empty() {
        let msg = if similar.track_id.is_some() {
            "No similar songs available for this track."
        } else {
            "Not supported by server."
        };
        let hint = Paragraph::new(msg)
            .style(Style::default().fg(style.library.track_duration().to_color()));
        frame.render_widget(hint, inner);
        return;
    }

    // Render-time viewport maintenance: `visible_height` reflects the actual
    // space this frame, and `clamp` keeps `line` valid when the available
    // height or result count changed since the last event. This is runtime
    // render state (never persisted to config), so mutating it here is safe.
    similar.viewport.visible_height = inner.height as usize;
    similar.viewport.clamp(similar.results.len());

    // Compute which result row the mouse is hovering over (for the underline).
    // The list renders into `inner` (the block's inner area), matching the
    // click handler's `results_area(area) == inner`.
    let hovered_index = if similar.results.is_empty() {
        None
    } else {
        match super::panel::hovered_row(mouse, inner, similar.viewport.line) {
            Some(idx) if idx < similar.results.len() => Some(idx),
            _ => None,
        }
    };

    let library = app.logic.library();

    let items: Vec<ListItem> = similar
        .results
        .iter()
        .enumerate()
        .map(|(i, track_id)| {
            let is_selected = focused && i == similar.selected_index;
            let is_hovered = hovered_index == Some(i);
            let line = super::render_track_line(
                track_id,
                &library,
                &app.config.shared.style,
                is_selected,
                super::TrackIndicator::None,
                false,
                inner.width.saturating_sub(1), // -1 for the scrollbar column
            );
            // Underline the hovered row (like the library), except when it is
            // the keyboard-selected row.
            let line = if is_hovered && !is_selected {
                let spans: Vec<Span> = line
                    .spans
                    .into_iter()
                    .map(|s| {
                        let mut s = s;
                        s.style = s.style.add_modifier(Modifier::UNDERLINED);
                        s
                    })
                    .collect();
                Line::from(spans)
            } else {
                line
            };
            ListItem::new(line)
        })
        .collect();

    let list = List::new(items);
    let mut list_state = ListState::default();
    *list_state.offset_mut() = similar.viewport.line;

    frame.render_stateful_widget(list, inner, &mut list_state);
    similar.viewport.render_scrollbar(
        frame,
        inner,
        similar.results.len(),
        style.library.track_duration().to_color(),
        style.library.track_name_playing().to_color(),
    );
}

/// Draws the queue sidebar component (bordered block + track list).
pub fn draw_queue_sidebar(frame: &mut Frame, app: &mut App, area: Rect, focused: bool) {
    let style = &app.config.shared.style;
    let block = super::framed_block(" Queue ", style.sidebar.queue_border().to_color());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let mouse = app.panel_mouse_position();
    let queue = &mut app.queue_sidebar;

    // Fetch the queue window.
    let window = app.logic.queue_window(crate::ui::queue::QUEUE_RADIUS);

    let Some(current_list_index) = window.current_index() else {
        let msg = Paragraph::new("No tracks in the queue.")
            .style(Style::default().fg(style.library.track_duration().to_color()));
        frame.render_widget(msg, inner);
        return;
    };

    // Render-time viewport maintenance.
    let total_items = window.len();
    queue.viewport.visible_height = inner.height as usize;
    queue.viewport.clamp(total_items);

    // Center the viewport on the current track when needed (e.g., after a track
    // change). Clear the flag so user scrolling takes precedence afterward.
    if queue.needs_center {
        queue.selected_index = current_list_index;
        let half = queue.viewport.visible_height / 2;
        queue.viewport.line = current_list_index.saturating_sub(half);
        queue.needs_center = false;
    }

    // Compute hovered index from mouse position.
    let hovered_index = match super::panel::hovered_row(mouse, inner, queue.viewport.line) {
        Some(idx) if idx < total_items => Some(idx),
        _ => None,
    };

    let library = app.logic.library();

    let items: Vec<ListItem> = window
        .tracks()
        .iter()
        .enumerate()
        .map(|(i, track_id)| {
            let is_selected = focused && i == queue.selected_index;
            let is_current = i == current_list_index;
            let is_hovered = hovered_index == Some(i);

            let indicator = if is_current {
                super::TrackIndicator::Playing
            } else if is_selected {
                super::TrackIndicator::Selected
            } else {
                super::TrackIndicator::None
            };

            // Dim past tracks (before the current track) to match the full-screen queue.
            let dimmed = i < current_list_index;

            let line = super::render_track_line(
                track_id,
                &library,
                &app.config.shared.style,
                is_selected,
                indicator,
                dimmed,
                inner.width.saturating_sub(1), // -1 for the scrollbar column
            );

            // Underline the hovered row, except when it's the keyboard-selected row.
            let line = if is_hovered && !is_selected {
                let spans: Vec<Span> = line
                    .spans
                    .into_iter()
                    .map(|s| {
                        let mut s = s;
                        s.style = s.style.add_modifier(Modifier::UNDERLINED);
                        s
                    })
                    .collect();
                Line::from(spans)
            } else {
                line
            };
            ListItem::new(line)
        })
        .collect();

    let list = List::new(items);
    let mut list_state = ListState::default();
    *list_state.offset_mut() = queue.viewport.line;

    frame.render_stateful_widget(list, inner, &mut list_state);
    queue.viewport.render_scrollbar(
        frame,
        inner,
        total_items,
        style.library.track_duration().to_color(),
        style.library.track_name_playing().to_color(),
    );
}

/// Handles `action` with the sidebar focused, in its focused component.
pub(crate) fn handle_action(app: &mut App, action: Action) -> Handled {
    let Some(component) = app
        .sidebar
        .order
        .get(app.sidebar.focused_component)
        .copied()
    else {
        return Handled::No;
    };
    match component {
        SidebarComponentId::Lyrics => {
            super::lyrics::handle_action(&mut app.lyrics, &app.logic, action)
        }
        SidebarComponentId::SimilarSongs => app.similar_songs.handle_action(&app.logic, action),
        SidebarComponentId::Queue => app.queue_sidebar.handle_action(&app.logic, action),
    }
}

/// Handle a coalesced scroll in the sidebar, dispatching to the focused
/// component.
pub fn handle_scroll(app: &mut App, direction: i32, steps: usize) {
    let Some(component) = app
        .sidebar
        .order
        .get(app.sidebar.focused_component)
        .copied()
    else {
        return;
    };
    match component {
        SidebarComponentId::Lyrics => {
            if app.lyrics.total_rows > 0 {
                app.lyrics.user_scrolled = true;
                app.lyrics
                    .scroller
                    .apply_wheel(direction, steps, app.lyrics.total_rows);
            }
        }
        SidebarComponentId::SimilarSongs => app.similar_songs.handle_scroll(direction, steps),
        SidebarComponentId::Queue => {
            let total_items = app.logic.queue_window(crate::ui::queue::QUEUE_RADIUS).len();
            app.queue_sidebar
                .handle_scroll(direction, steps, total_items);
        }
    }
}

/// Continues a drag in the similar-songs or queue component's list, using
/// the component's rect from the frame layout.
pub(crate) fn handle_list_drag(app: &mut App, id: SidebarComponentId, x: u16, y: u16) {
    let Some(rect) = app.layout.sidebar_component_rect(id) else {
        return;
    };
    match id {
        SidebarComponentId::SimilarSongs => app.similar_songs.handle_mouse_drag(rect, x, y),
        SidebarComponentId::Queue => {
            let total_items = app.logic.queue_window(crate::ui::queue::QUEUE_RADIUS).len();
            app.queue_sidebar.handle_mouse_drag(rect, x, y, total_items);
        }
        SidebarComponentId::Lyrics => {}
    }
}

/// Handles a click on sidebar component `index` (its rect from the frame
/// layout), focusing the component and passing the click to it.
pub(crate) fn handle_mouse_click(app: &mut App, index: usize, x: u16, y: u16) {
    let Some(&(component, rect)) = app.layout.sidebar_components.get(index) else {
        return;
    };
    app.sidebar.focused_component = index;
    match component {
        SidebarComponentId::Lyrics => {
            super::lyrics::handle_mouse_click(
                &mut app.lyrics,
                &app.logic,
                &app.config.shared.style,
                rect,
                y,
            );
        }
        SidebarComponentId::SimilarSongs => {
            app.similar_songs.handle_mouse_click(rect, x, y);
        }
        SidebarComponentId::Queue => {
            let total_items = app.logic.queue_window(crate::ui::queue::QUEUE_RADIUS).len();
            app.queue_sidebar
                .handle_mouse_click(rect, x, y, total_items);
        }
    }
}

/// `Rect` covering the similar-songs results list, matching `draw_similar_songs`
/// (border offset of 1).
fn results_area(area: Rect) -> Rect {
    Rect {
        x: area.x + 1,
        y: area.y + 1,
        width: area.width.saturating_sub(2),
        height: area.height.saturating_sub(2),
    }
}

#[cfg(test)]
mod tests {
    use blackbird_core::test_support::track;

    use super::*;
    use crate::test_support::test_app;

    /// The component rects from `sidebar_layout` tile `[area.y, area.y +
    /// area.height)` exactly: each rect starts where the previous ended, and
    /// the last one never exceeds the area (rounding remainder absorbed).
    #[test]
    fn sidebar_layout_rects_cover_area_exactly() {
        let area = Rect::new(0, 0, 20, 30);
        let mut app = test_app();
        app.sidebar.order = [SidebarComponentId::Lyrics, SidebarComponentId::SimilarSongs]
            .into_iter()
            .collect();

        let rects = sidebar_layout(area, &app);
        assert_eq!(rects.len(), 2);
        // First rect starts at the area top.
        assert_eq!(rects[0].y, area.y);
        // The last rect's bottom edge is exactly the area bottom (no overflow).
        assert_eq!(rects[1].y + rects[1].height, area.y + area.height);
        // Rects are contiguous: next starts where previous ended.
        assert_eq!(rects[1].y, rects[0].y + rects[0].height);
        // Neither rect exceeds the area height.
        assert!(rects.iter().all(|r| r.y + r.height <= area.y + area.height));
    }

    /// A single component spans the full area, regardless of configured
    /// heights (mismatched heights fall back to equal shares = 1/1).
    #[test]
    fn sidebar_layout_single_component_spans_area() {
        let area = Rect::new(3, 5, 20, 12);
        let mut app = test_app();
        app.sidebar.order = [SidebarComponentId::SimilarSongs].into_iter().collect();

        let rects = sidebar_layout(area, &app);
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0].y, area.y);
        assert_eq!(rects[0].height, area.height);
    }

    /// Dense fractions (heights summing to much more than 1, e.g. all values
    /// near the drag clamp of 0.95) must still produce rects that tile the
    /// area without exceeding it: the fractions are normalized first.
    #[test]
    fn sidebar_layout_dense_fractions_never_overflow() {
        let area = Rect::new(0, 0, 20, 100);
        let mut app = test_app();
        app.sidebar.order = [
            SidebarComponentId::Lyrics,
            SidebarComponentId::SimilarSongs,
            SidebarComponentId::Lyrics,
        ]
        .into_iter()
        .collect();
        // Proportions like these can only come from a hand-edited config.
        app.config.shared.layout.shared.sidebar = toml::from_str(
            r#"
components = ["lyrics", "similar_songs", "queue"]
heights = [0.95, 0.95, 0.95]
"#,
        )
        .unwrap();

        let rects = sidebar_layout(area, &app);
        assert_eq!(rects.len(), 3);
        // Normalized fractions sum to 1 (each ~1/3 ≈ 33), so heights are sane.
        assert!(rects.iter().all(|r| r.height >= 1));
        assert!(rects.iter().all(|r| r.y + r.height <= area.y + area.height));
        // Contiguity: last bottom == area bottom.
        let last = rects.last().unwrap();
        assert_eq!(last.y + last.height, area.y + area.height);
    }

    fn data(track_id: &str, similar: &[&str]) -> bc::SimilarSongsData {
        bc::SimilarSongsData {
            track_id: TrackId(track_id.into()),
            similar: similar.iter().map(|id| track(id)).collect(),
        }
    }

    /// The state resets when the track changes (AC.3 track keying).
    #[test]
    fn similar_songs_state_track_keying() {
        let mut state = SimilarSongsState::new();
        state.on_fetch_started(&TrackId("current".into()));
        state.on_loaded(&data("current", &["a"]));
        assert_eq!(
            state.track_id.as_ref().map(|t| t.0.as_str()),
            Some("current")
        );
        assert_eq!(state.results.len(), 1);

        // A new track resets and re-fetches.
        state.reset();
        assert_eq!(state.track_id, None);
        assert!(state.results.is_empty());
    }

    /// The component order is rebuilt from the config (AC.4).
    #[test]
    fn sidebar_component_order_from_config() {
        let mut config = crate::config::Config::default();
        config.shared.layout.shared.sidebar.set_components(vec![
            SidebarComponent::SimilarSongs,
            SidebarComponent::Lyrics,
        ]);
        let state = SidebarState::from_config(&config);
        assert_eq!(
            state.order.as_slice(),
            &[SidebarComponentId::SimilarSongs, SidebarComponentId::Lyrics]
        );
    }

    /// Queue enabled returns true when the queue is in the sidebar order.
    #[test]
    fn test_queue_enabled() {
        // Default config has no queue, so queue_enabled should be false.
        let config = crate::config::Config::default();
        let state = SidebarState::from_config(&config);
        assert!(!state.queue_enabled());

        // Config with queue enabled.
        let mut config_with_queue = crate::config::Config::default();
        config_with_queue
            .shared
            .layout
            .shared
            .sidebar
            .set_components(vec![
                SidebarComponent::Lyrics,
                SidebarComponent::Queue,
                SidebarComponent::SimilarSongs,
            ]);
        let state_queue = SidebarState::from_config(&config_with_queue);
        assert!(state_queue.queue_enabled());
        assert!(state_queue.similar_songs_enabled());
    }
}

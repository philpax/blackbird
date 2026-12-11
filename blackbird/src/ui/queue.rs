//! The queue view: the tracks around the playing one, in play order. The
//! same view is the queue panel and the queue sidebar component.

use blackbird_core::{self as bc, PlayPick, QueueWindow};
use ratatui::{Frame, layout::Rect, style::Color};

use crate::app::App;

use super::{
    dim_message, framed_block,
    list_view::{ListLook, ListView},
    palette::Colors,
    sidebar::SidebarView,
    track_line::{RowSource, TrackRows},
    view::{ListBacked, ViewContext},
};

/// Number of tracks to show before and after the current track in the queue window.
pub(crate) const QUEUE_RADIUS: usize = 50;

/// The queue around the playing track.
fn window(logic: &bc::Logic) -> QueueWindow {
    logic.queue_window(QUEUE_RADIUS)
}

/// A view of the queue: a list of the queue window that plays the track
/// activated in it.
#[derive(Debug, Default)]
pub(crate) struct QueueView {
    pub list: ListView,
}

impl QueueView {
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects and centres the playing track, as when the view opens or the
    /// track changes.
    pub fn reset(&mut self, logic: &bc::Logic) {
        let window = window(logic);
        self.list.reset();
        if let Some(current) = window.current_index() {
            self.list.select_centered(current, window.len());
        }
    }

    /// Navigates within the queue to the track at `index` of the window,
    /// keeping the queue's order, so that next and previous still reach the
    /// tracks around it. The queue can change between a press and its
    /// release, so an index that is no longer in the window does nothing.
    fn play(logic: &bc::Logic, index: usize) {
        if let Some(track_id) = window(logic).get(index) {
            logic.request_play_track(track_id, PlayPick::Navigate);
        }
    }
}

impl ListBacked for QueueView {
    fn list(&self) -> &ListView {
        &self.list
    }

    fn list_mut(&mut self) -> &mut ListView {
        &mut self.list
    }

    fn len(&self, cx: &ViewContext) -> usize {
        window(cx.logic).len()
    }

    fn activate(&mut self, cx: &mut ViewContext, index: usize) {
        Self::play(cx.logic, index);
    }
}

impl SidebarView for QueueView {
    fn title(&self) -> &'static str {
        " Queue "
    }

    fn border_color(&self, colors: &Colors) -> Color {
        colors.sidebar.queue_border
    }

    fn draw(&mut self, frame: &mut Frame, cx: &ViewContext, area: Rect, focused: bool) {
        let window = window(cx.logic);
        let Some(current) = window.current_index() else {
            frame.render_widget(dim_message("No tracks in the queue.", cx.palette), area);
            return;
        };
        let library = cx.logic.library();
        let rows = TrackRows {
            tracks: RowSource::Library(window.tracks()),
            current: Some(current),
            library: &library,
            palette: cx.palette,
            title: |colors| colors.library.track_name,
        };
        self.list.draw(
            frame,
            area,
            window.len(),
            ListLook::new(cx.palette, cx.mouse, focused),
            |row| rows.line(row),
        );
    }

    fn on_track_started(&mut self, cx: &ViewContext) {
        self.reset(cx.logic);
    }
}

/// Draws the queue panel: the queue view in a frame titled with the playback
/// mode.
pub(crate) fn draw_panel(frame: &mut Frame, app: &mut App) {
    let panel = app.layout.panel;
    let mode = app.logic.get_playback_mode();
    let block = framed_block(
        &format!(" Queue [{mode}] "),
        app.palette.colors.panels.border,
    );
    let list = block.inner(panel);
    frame.render_widget(block, panel);
    let (queue, cx) = app.queue_view();
    queue.draw(frame, &cx, list, true);
}

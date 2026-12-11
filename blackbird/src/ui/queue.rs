//! The queue view: the tracks around the playing one, in play order. The
//! queue panel and the queue sidebar component are two instances of the
//! view, which differ only in their frame.

use std::borrow::Cow;

use blackbird_core::{self as bc, PlayPick, QueueWindow};
use ratatui::{Frame, layout::Rect, style::Color};

use super::{
    dim_message,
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

/// Where a queue view is shown, which only changes its frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placement {
    /// The queue panel, titled with the playback mode.
    Panel,
    /// The queue sidebar component.
    Component,
}

/// A view of the queue: a list of the queue window that plays the track
/// activated in it.
#[derive(Debug)]
pub(crate) struct QueueView {
    pub list: ListView,
    placement: Placement,
}

impl QueueView {
    /// The view of the queue panel.
    pub fn panel() -> Self {
        Self {
            list: ListView::default(),
            placement: Placement::Panel,
        }
    }

    /// The view of the queue sidebar component.
    pub fn component() -> Self {
        Self {
            list: ListView::default(),
            placement: Placement::Component,
        }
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
    fn title(&self, cx: &ViewContext) -> Cow<'static, str> {
        match self.placement {
            Placement::Panel => format!(" Queue [{}] ", cx.logic.get_playback_mode()).into(),
            Placement::Component => " Queue ".into(),
        }
    }

    fn border_color(&self, colors: &Colors) -> Color {
        match self.placement {
            Placement::Panel => colors.panels.border,
            Placement::Component => colors.sidebar.queue_border,
        }
    }

    fn draw(&mut self, frame: &mut Frame, cx: &mut ViewContext, area: Rect, focused: bool) {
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
    fn on_track_started(&mut self, logic: &bc::Logic) {
        self.reset(logic);
    }
}

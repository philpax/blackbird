use blackbird_client_shared::{self, style as shared_style};
use blackbird_core::{self as bc, PlayPick, blackbird_state::TrackId};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    widgets::{Block, Borders, List, ListItem, ListState},
};

use crate::keys::Action;

use super::ToColor;

pub enum QueueAction {
    ToggleQueue,
    Quit,
}

pub struct QueueState {
    /// Keyboard-selected line index. `None` = auto-follow current track.
    pub selected_index: Option<usize>,
    pub scroll_offset: usize,
}

impl QueueState {
    pub fn new() -> Self {
        Self {
            selected_index: None,
            scroll_offset: 0,
        }
    }

    pub fn reset(&mut self) {
        self.selected_index = None;
        self.scroll_offset = 0;
    }
}

/// Number of tracks to show before and after the current track in the queue window.
pub(crate) const QUEUE_RADIUS: usize = 50;

/// Resolve a visible index in the current queue window (see
/// [`bc::Logic::queue_window`]) to its track id. Returns `None` if `index` is
/// out of range or the queue is empty.
pub fn queue_window_track_at(logic: &bc::Logic, index: usize) -> Option<TrackId> {
    logic.queue_window(QUEUE_RADIUS).get(index).cloned()
}

/// Navigate within the existing queue to the track at `index`, preserving the
/// current ordering so next/previous still reach the surrounding tracks.
/// No-op if `index` is out of range.
pub fn play_queue_index(logic: &bc::Logic, index: usize) {
    if let Some(track_id) = queue_window_track_at(logic, index) {
        logic.request_play_track(&track_id, PlayPick::Navigate);
    }
}

pub fn draw(
    frame: &mut Frame,
    queue_state: &QueueState,
    style: &shared_style::Style,
    logic: &bc::Logic,
    area: Rect,
) {
    let mode = logic.get_playback_mode();
    let block = Block::default()
        .title(format!(" Queue [{}] ", mode))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(style.panels.border().to_color()));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let window = logic.queue_window(QUEUE_RADIUS);

    let Some(current_list_index) = window.current_index() else {
        let msg = ratatui::widgets::Paragraph::new("No tracks in the queue.")
            .style(Style::default().fg(style.library.track_duration().to_color()));
        frame.render_widget(msg, inner);
        return;
    };

    let library = logic.library();

    let selected_index = queue_state.selected_index;
    let mut items: Vec<ListItem> = Vec::with_capacity(window.len());

    for (idx, track_id) in window.tracks().iter().enumerate() {
        let is_current = idx == current_list_index;
        let is_selected = selected_index == Some(idx);

        let indicator = if is_current {
            super::TrackIndicator::Playing
        } else if is_selected {
            super::TrackIndicator::Selected
        } else {
            super::TrackIndicator::None
        };

        let dimmed = idx < current_list_index;

        let line = super::render_track_line(
            track_id,
            &library,
            style,
            is_selected,
            indicator,
            dimmed,
            inner.width, // no scrollbar in fullscreen queue
        );

        items.push(ListItem::new(line));
    }

    let list = List::new(items);

    let mut list_state = ListState::default();
    let focus_line = selected_index.unwrap_or(current_list_index);
    list_state.select(Some(focus_line));
    let visible_height = inner.height as usize;
    let offset = focus_line.saturating_sub(visible_height / 2);
    *list_state.offset_mut() = offset;

    frame.render_stateful_widget(list, inner, &mut list_state);
}

pub fn handle_key(
    queue_state: &mut QueueState,
    logic: &bc::Logic,
    action: Action,
) -> Option<QueueAction> {
    match action {
        Action::Back => return Some(QueueAction::ToggleQueue),
        Action::Quit => return Some(QueueAction::Quit),
        Action::MoveUp => move_selection(queue_state, logic, -1),
        Action::MoveDown => move_selection(queue_state, logic, 1),
        Action::PageUp => {
            move_selection(
                queue_state,
                logic,
                -(super::layout::PAGE_SCROLL_SIZE as i32),
            );
        }
        Action::PageDown => {
            move_selection(queue_state, logic, super::layout::PAGE_SCROLL_SIZE as i32);
        }
        Action::Select => play_selected(queue_state, logic),
        Action::PlayPause => logic.handle(bc::LogicRequestMessage::ToggleCurrent),
        Action::Next => logic.handle(bc::LogicRequestMessage::Next),
        Action::Previous => logic.handle(bc::LogicRequestMessage::Previous),
        Action::NextGroup => logic.handle(bc::LogicRequestMessage::NextGroup),
        Action::PreviousGroup => logic.handle(bc::LogicRequestMessage::PreviousGroup),
        Action::CyclePlaybackMode(dir) => {
            let next = blackbird_client_shared::cycle(
                &bc::PlaybackMode::ALL,
                logic.get_playback_mode(),
                dir,
            );
            logic.set_playback_mode(next);
        }
        _ => {}
    }
    None
}

/// Handle a mouse click in the queue area — play the clicked track.
pub fn handle_mouse_click(
    queue_state: &mut QueueState,
    logic: &bc::Logic,
    area: Rect,
    _x: u16,
    y: u16,
) {
    let inner_y = area.y + 1;
    let inner_height = area.height.saturating_sub(2);
    if y < inner_y || y >= inner_y + inner_height {
        return;
    }

    let window = logic.queue_window(QUEUE_RADIUS);
    let Some(current_list_index) = window.current_index() else {
        return;
    };
    let visible_height = inner_height as usize;
    let focus_line = queue_state.selected_index.unwrap_or(current_list_index);
    let scroll_offset = focus_line.saturating_sub(visible_height / 2);

    let row_in_list = (y - inner_y) as usize;
    let clicked_index = scroll_offset + row_in_list;

    if clicked_index < window.len() {
        play_queue_index(logic, clicked_index);
        queue_state.selected_index = None;
    }
}

fn move_selection(queue_state: &mut QueueState, logic: &bc::Logic, delta: i32) {
    let window = logic.queue_window(QUEUE_RADIUS);
    let Some(current_list_index) = window.current_index() else {
        return;
    };
    let current_sel = queue_state.selected_index.unwrap_or(current_list_index);
    let new_index = (current_sel as i32 + delta).clamp(0, window.len() as i32 - 1) as usize;
    queue_state.selected_index = Some(new_index);
}

fn play_selected(queue_state: &mut QueueState, logic: &bc::Logic) {
    let Some(selected) = queue_state.selected_index else {
        return;
    };
    play_queue_index(logic, selected);
    queue_state.selected_index = None;
}

/// Move selection by `delta` (for scroll events).
pub fn scroll_selection(queue_state: &mut QueueState, logic: &bc::Logic, delta: i32) {
    move_selection(queue_state, logic, delta);
}

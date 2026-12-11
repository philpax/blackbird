//! Input handling: keys, mouse buttons, and the wheel, applied to the app.
//!
//! Keys take one path. An open modal layer (the album art overlay, the quit
//! dialog, the playback mode dropdown, or volume mode) takes the key;
//! otherwise the key is mapped to an [`Action`] in the focused panel's
//! [`KeyContext`] and [`dispatch`]ed. The focused panel handles the actions
//! that are its own and leaves the rest to one global layer (transport,
//! seeking, panel toggles, and so on). A help bar click dispatches its
//! action the same way, so it always does what its key does.
//!
//! Mouse events are hit-tested against the [`FrameLayout`] of the last drawn
//! frame. A mouse-down starts a [`Drag`] when it lands on something that can
//! be dragged; the drag owns the motion events until the button is released,
//! wherever the cursor goes.

use blackbird_client_shared::{Direction, SEEK_STEP_SECS, VOLUME_STEP};
use blackbird_core::{self as bc, PlaybackMode};
use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::widgets::Block;

use crate::{
    app::{App, Drag, FocusedPanel, ListId},
    keys::{Action, KeyContext, action_for},
    ui::{
        album_art_overlay::AlbumArtOverlay,
        frame_layout::{FrameLayout, MainContent, Target},
        layout, library, logs,
        now_playing::TransportButton,
        queue, search, settings,
        sidebar::{self, SidebarComponentId},
    },
};

/// The number of lines one wheel notch scrolls.
const SCROLL_WHEEL_STEPS: usize = 6;

/// Whether a panel handled an action, or left it to the global bindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Handled {
    Yes,
    No,
}

/// Handles a key press.
pub(crate) fn handle_key(app: &mut App, key: &KeyEvent) {
    if app.album_art_overlay.is_some() {
        if action_for(KeyContext::AlbumArtOverlay, key).is_some() {
            app.album_art_overlay = None;
        }
        return;
    }
    if app.quit_confirming {
        match action_for(KeyContext::QuitConfirm, key) {
            Some(Action::Select) => app.should_quit = true,
            _ => app.quit_confirming = false,
        }
        return;
    }
    if app.playback_mode_dropdown {
        match action_for(KeyContext::PlaybackModeDropdown, key) {
            Some(Action::Back | Action::Select) => app.playback_mode_dropdown = false,
            Some(Action::MoveUp) => app.cycle_playback_mode(Direction::Backward),
            Some(Action::MoveDown) => app.cycle_playback_mode(Direction::Forward),
            _ => {}
        }
        return;
    }
    if app.volume_editing {
        match action_for(KeyContext::Volume, key) {
            Some(Action::VolumeUp) => app.adjust_volume(VOLUME_STEP),
            Some(Action::VolumeDown) => app.adjust_volume(-VOLUME_STEP),
            Some(Action::Back) => app.volume_editing = false,
            _ => {}
        }
        return;
    }
    if let Some(action) = action_for(app.focus_key_context(), key) {
        dispatch(app, action);
    }
}

/// Performs `action` in the focused panel, falling back to the global
/// bindings for actions the panel doesn't handle.
pub(crate) fn dispatch(app: &mut App, action: Action) {
    let handled = match app.focus() {
        FocusedPanel::Library => library::handle_action(app, action),
        FocusedPanel::Search => search::handle_action(app, action),
        FocusedPanel::Sidebar => sidebar::handle_action(app, action),
        FocusedPanel::Logs => logs::handle_action(app, action),
        FocusedPanel::Queue => queue::handle_action(app, action),
        FocusedPanel::Settings => settings::handle_action(app, action),
    };
    if handled == Handled::No {
        global_action(app, action);
    }
}

/// The bindings shared by every panel.
fn global_action(app: &mut App, action: Action) {
    match action {
        Action::Quit => app.quit_confirming = true,
        Action::PlayPause => app.logic.handle(bc::LogicRequestMessage::ToggleCurrent),
        Action::Stop => app.logic.handle(bc::LogicRequestMessage::StopCurrent),
        Action::Next => app.logic.handle(bc::LogicRequestMessage::Next),
        Action::Previous => app.logic.handle(bc::LogicRequestMessage::Previous),
        Action::NextGroup => app.logic.handle(bc::LogicRequestMessage::NextGroup),
        Action::PreviousGroup => app.logic.handle(bc::LogicRequestMessage::PreviousGroup),
        Action::SeekForward => app.seek_relative(SEEK_STEP_SECS),
        Action::SeekBackward => app.seek_relative(-SEEK_STEP_SECS),
        Action::CyclePlaybackMode(direction) => app.cycle_playback_mode(direction),
        Action::ToggleSortOrder(direction) => app.cycle_sort_order(direction),
        Action::Star => app.toggle_star_playing(),
        Action::Search => app.toggle_focus(FocusedPanel::Search),
        Action::Lyrics => app.toggle_focus(FocusedPanel::Sidebar),
        Action::Logs => app.toggle_focus(FocusedPanel::Logs),
        Action::Queue => app.toggle_focus(FocusedPanel::Queue),
        Action::Settings => app.toggle_focus(FocusedPanel::Settings),
        Action::ToggleSidebar => app.toggle_sidebar(),
        Action::VolumeMode => app.volume_editing = true,
        Action::GotoPlaying => {
            if let Some(track_id) = app.logic.get_playing_track_id() {
                app.library.scroll_to_track = Some(track_id);
            }
        }
        Action::Back => app.set_focus(FocusedPanel::Library),
        Action::VolumeUp
        | Action::VolumeDown
        | Action::MoveUp
        | Action::MoveDown
        | Action::PageUp
        | Action::PageDown
        | Action::GotoTop
        | Action::GotoBottom
        | Action::Select
        | Action::GotoSelected
        | Action::ClearLine
        | Action::Char(_)
        | Action::DeleteChar
        | Action::MoveLeft
        | Action::MoveRight
        | Action::ResetField
        | Action::ResetSection
        | Action::AddComponent => {}
    }
}

/// Handles a mouse event other than the wheel, which goes through [`Wheel`].
pub(crate) fn handle_mouse(app: &mut App, mouse: &MouseEvent) {
    let (x, y) = (mouse.column, mouse.row);
    match mouse.kind {
        MouseEventKind::Moved => app.mouse_position = Some((x, y)),
        MouseEventKind::Down(MouseButton::Left) => {
            app.mouse_position = Some((x, y));
            if let Some(target) = app.layout.hit(x, y) {
                mouse_down(app, target, x, y);
            }
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            app.mouse_position = Some((x, y));
            if let Some(drag) = app.drag {
                continue_drag(app, drag, x, y);
            }
        }
        MouseEventKind::Up(MouseButton::Left) => {
            if let Some(drag) = app.drag.take() {
                end_drag(app, drag);
            }
        }
        MouseEventKind::ScrollUp => scroll(app, x, y, -1),
        MouseEventKind::ScrollDown => scroll(app, x, y, 1),
        _ => {}
    }
}

/// Handles a left button press on `target`.
fn mouse_down(app: &mut App, target: Target, x: u16, y: u16) {
    match target {
        Target::DismissQuit => app.quit_confirming = false,
        Target::DismissOverlay | Target::OverlayClose => app.album_art_overlay = None,
        Target::DismissDropdown => app.playback_mode_dropdown = false,
        Target::QuitDialog | Target::Overlay | Target::InlineLyrics => {}
        Target::DropdownItem(i) => {
            if let Some(mode) = PlaybackMode::ALL.get(i) {
                app.logic.set_playback_mode(*mode);
            }
            app.playback_mode_dropdown = false;
        }
        Target::AlbumArt => {
            if let Some(details) = app.logic.get_track_display_details()
                && let Some(cover_art_id) = details.cover_art_id
            {
                app.album_art_overlay = Some(AlbumArtOverlay {
                    cover_art_id,
                    title: format!("{} \u{2013} {}", details.album_artist, details.album_name),
                });
            }
        }
        Target::TrackHeart => app.toggle_star_playing(),
        Target::AlbumHeart => app.toggle_star_playing_album(),
        Target::TrackInfo => {
            if let Some(track_id) = app.logic.get_playing_track_id() {
                app.library.scroll_to_track = Some(track_id);
                app.set_focus(FocusedPanel::Library);
            }
        }
        Target::AlbumInfo => {
            if let Some(details) = app.logic.get_track_display_details() {
                app.library.scroll_to_album(&app.logic, &details.album_id);
                app.set_focus(FocusedPanel::Library);
            }
        }
        Target::Transport(button) => app.logic.handle(match button {
            TransportButton::Previous => bc::LogicRequestMessage::Previous,
            TransportButton::PlayPause => bc::LogicRequestMessage::ToggleCurrent,
            TransportButton::Stop => bc::LogicRequestMessage::StopCurrent,
            TransportButton::Next => bc::LogicRequestMessage::Next,
        }),
        Target::PlaybackModeLabel => app.playback_mode_dropdown = !app.playback_mode_dropdown,
        Target::Scrub => {
            app.drag = Some(Drag::Scrub);
            continue_drag(app, Drag::Scrub, x, y);
        }
        Target::Volume => {
            // Only a press on the bar itself sets the volume; a drag that
            // starts on the icon or label still moves it.
            app.drag = Some(Drag::Volume);
            if app
                .layout
                .scrub
                .is_some_and(|scrub| scrub.volume_bar.contains((x, y).into()))
            {
                continue_drag(app, Drag::Volume, x, y);
            }
        }
        Target::SidebarBorder => app.drag = Some(Drag::SidebarBorder),
        Target::SettingsBorder => app.drag = Some(Drag::SettingsBorder),
        Target::SidebarColumn => app.set_focus(FocusedPanel::Sidebar),
        Target::SidebarBoundary(i) => {
            app.set_focus(FocusedPanel::Sidebar);
            app.drag = Some(Drag::SidebarBoundary(i));
        }
        Target::SidebarComponent(i) => {
            app.set_focus(FocusedPanel::Sidebar);
            sidebar::handle_mouse_click(app, i, x, y);
            app.drag = match app.layout.sidebar_components.get(i) {
                Some((SidebarComponentId::SimilarSongs, _)) => {
                    Some(Drag::List(ListId::SimilarSongs))
                }
                Some((SidebarComponentId::Queue, _)) => Some(Drag::List(ListId::QueueSidebar)),
                Some((SidebarComponentId::Lyrics, _)) | None => None,
            };
        }
        Target::Settings => {
            let server_changed = settings::handle_mouse_click(
                &mut app.settings,
                &mut app.config,
                &app.layout.rows.settings,
                y,
            );
            app.apply_config_changes(server_changed);
        }
        Target::MainPanel => main_panel_down(app, x, y),
        Target::HelpItem(action) => dispatch(app, action),
    }
}

/// Handles a left button press in the main panel.
fn main_panel_down(app: &mut App, x: u16, y: u16) {
    let FrameLayout {
        content,
        panel,
        panel_inner,
        search_results,
        ..
    } = app.layout;
    match content {
        MainContent::Library { .. } | MainContent::EmptySidebar => {
            app.set_focus(FocusedPanel::Library);
            library::handle_mouse_click(app, panel_inner, x, y);
            app.drag = Some(Drag::List(ListId::Library));
        }
        MainContent::Search => {
            app.search.handle_mouse_click(search_results, x, y);
            app.drag = Some(Drag::List(ListId::Search));
        }
        MainContent::Queue => queue::handle_mouse_click(
            &mut app.queue,
            &app.logic,
            Block::bordered().inner(panel),
            app.layout.rows.queue_offset,
            y,
        ),
        // The preview beside settings is display-only, the logs take no
        // clicks, the loading screen hides the library, and the sidebar
        // panel's components are targets of their own.
        MainContent::LibraryPreview { .. }
        | MainContent::Logs
        | MainContent::Loading
        | MainContent::Sidebar => {}
    }
}

/// Continues `drag` with the cursor at `(x, y)`.
fn continue_drag(app: &mut App, drag: Drag, x: u16, y: u16) {
    match drag {
        Drag::Scrub => {
            if let Some(ratio) = app.layout.scrub.and_then(|scrub| scrub.seek_ratio(x)) {
                // Seeking waits for the release; the bar previews it.
                app.scrub_preview_ratio = Some(ratio);
            }
        }
        Drag::Volume => {
            if let Some(ratio) = app.layout.scrub.and_then(|scrub| scrub.volume_ratio(x)) {
                app.logic.set_volume(ratio);
            }
        }
        Drag::SidebarBorder => {
            if let Some(column) = app.layout.sidebar {
                app.config.shared.layout.sidebar_width =
                    layout::sidebar_width_from_drag(column.content, column.position, x);
            }
        }
        Drag::SettingsBorder => {
            if let Some(settings) = app.layout.settings {
                // The border is the panel's last column, so a border at `x`
                // makes the panel `x - column.x + 1` wide.
                let width = x.saturating_sub(settings.column.x) + 1;
                app.config.shared.layout.settings_sidebar_width =
                    layout::settings_width(settings.column.width, width);
            }
        }
        Drag::SidebarBoundary(boundary) => {
            if let Some(column) = app.layout.sidebar
                && column.area.height > 0
            {
                // On the same basis as the layout's fractions, so the
                // boundary lands on the cursor's row.
                let fraction = y.saturating_sub(column.area.y) as f32 / column.area.height as f32;
                app.config
                    .shared
                    .layout
                    .shared
                    .sidebar
                    .move_boundary(boundary, fraction);
            }
        }
        Drag::List(ListId::Library) => {
            let area = app.layout.panel_inner;
            library::handle_mouse_drag(app, area, x, y);
        }
        Drag::List(ListId::Search) => {
            let results = app.layout.search_results;
            app.search.handle_mouse_drag(results, x, y);
        }
        Drag::List(ListId::SimilarSongs) => {
            sidebar::handle_list_drag(app, SidebarComponentId::SimilarSongs, x, y);
        }
        Drag::List(ListId::QueueSidebar) => {
            sidebar::handle_list_drag(app, SidebarComponentId::Queue, x, y);
        }
    }
}

/// Resolves `drag` on release.
fn end_drag(app: &mut App, drag: Drag) {
    match drag {
        Drag::Scrub => {
            // An immediate (not debounced) seek, so the release always takes
            // effect.
            if let Some(preview) = app.scrub_preview_ratio.take()
                && let Some(details) = app.logic.get_track_display_details()
            {
                let position = details.track_duration.mul_f32(preview);
                app.logic
                    .handle(bc::LogicRequestMessage::SeekImmediate(position));
            }
        }
        Drag::Volume => {}
        Drag::SidebarBorder | Drag::SettingsBorder | Drag::SidebarBoundary(_) => {
            app.save_config();
        }
        Drag::List(ListId::Library) => library::handle_mouse_up(app),
        Drag::List(ListId::Search) => {
            if app.search.handle_mouse_up(&app.logic) {
                app.set_focus(FocusedPanel::Library);
            }
        }
        Drag::List(ListId::SimilarSongs) => {
            // A fresh pick from outside the queue, so it re-anchors the queue.
            if let Some(track_id) = app.similar_songs.handle_mouse_up() {
                app.logic
                    .request_play_track(&track_id, bc::PlayPick::Anchor);
            }
        }
        Drag::List(ListId::QueueSidebar) => app.queue_sidebar.handle_mouse_up(&app.logic),
    }
}

/// Scrolls whatever is under `(x, y)` by `delta` wheel notches (negative is
/// up), falling back to the focused panel where nothing there scrolls.
pub(crate) fn scroll(app: &mut App, x: u16, y: u16, delta: i32) {
    app.mouse_position = Some((x, y));
    let steps = delta.unsigned_abs() as usize * SCROLL_WHEEL_STEPS;
    let direction = delta.signum();
    match app.layout.hit(x, y) {
        // A modal layer owns the wheel too.
        Some(target) if target.is_modal() => {}
        // The resize handles overlap the components' edges; the wheel
        // scrolls the component beneath them.
        Some(Target::SidebarComponent(_) | Target::SidebarBoundary(_) | Target::SidebarBorder) => {
            match app
                .layout
                .sidebar_components
                .iter()
                .position(|(_, rect)| rect.contains((x, y).into()))
            {
                Some(i) => {
                    app.sidebar.focused_component = i;
                    sidebar::handle_scroll(app, direction, steps);
                }
                None => scroll_focused(app, direction, steps),
            }
        }
        Some(Target::MainPanel) => match app.layout.content {
            MainContent::Library { .. } | MainContent::EmptySidebar => {
                library::handle_scroll(app, direction, steps);
            }
            MainContent::Loading => {}
            MainContent::Search
            | MainContent::Queue
            | MainContent::Logs
            | MainContent::Sidebar
            | MainContent::LibraryPreview { .. } => scroll_focused(app, direction, steps),
        },
        _ => scroll_focused(app, direction, steps),
    }
}

/// Scrolls the focused panel.
fn scroll_focused(app: &mut App, direction: i32, steps: usize) {
    let delta = direction * steps as i32;
    match app.focus() {
        FocusedPanel::Library => library::handle_scroll(app, direction, steps),
        FocusedPanel::Sidebar => sidebar::handle_scroll(app, direction, steps),
        FocusedPanel::Queue => queue::scroll_selection(&mut app.queue, &app.logic, delta),
        FocusedPanel::Logs => logs::scroll_by(&mut app.logs, delta as isize),
        FocusedPanel::Search => app.search.handle_scroll(direction, steps),
        FocusedPanel::Settings => settings::scroll_selection(&mut app.settings, delta),
    }
}

/// Coalesces runs of wheel events, so a fast spin scrolls once per frame
/// rather than once per notch.
///
/// Only consecutive events at the same position are combined, and the
/// pending scroll is applied before any other event, so input is never
/// reordered: a click after a scroll lands on what the scroll revealed.
#[derive(Debug, Default)]
pub(crate) struct Wheel {
    pending: Option<(u16, u16, i32)>,
}

impl Wheel {
    /// Handles `event`: wheel events are accumulated, and anything else
    /// first flushes the accumulated scroll and is then handled.
    pub fn handle(&mut self, app: &mut App, mouse: &MouseEvent) {
        let delta = match mouse.kind {
            MouseEventKind::ScrollUp => -1,
            MouseEventKind::ScrollDown => 1,
            _ => {
                self.flush(app);
                handle_mouse(app, mouse);
                return;
            }
        };
        let position = (mouse.column, mouse.row);
        match &mut self.pending {
            Some((x, y, total)) if (*x, *y) == position => *total += delta,
            _ => {
                self.flush(app);
                self.pending = Some((position.0, position.1, delta));
            }
        }
    }

    /// Applies the accumulated scroll, if any.
    pub fn flush(&mut self, app: &mut App) {
        if let Some((x, y, delta)) = self.pending.take()
            && delta != 0
        {
            scroll(app, x, y, delta);
        }
    }
}

#[cfg(test)]
mod tests {
    use blackbird_client_shared::config::SidebarPosition;
    use blackbird_core::{blackbird_state::TrackId, test_support::raw_library};
    use crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend, layout::Rect};

    use super::*;
    use crate::{
        config::Config,
        test_support::test_app,
        ui::{self, library::LibraryEntry},
    };

    // Wide enough for the whole library help bar.
    const SIZE: Rect = Rect::new(0, 0, 240, 30);

    /// Draws a frame, which lays it out for hit-testing.
    fn draw(app: &mut App) {
        let mut terminal = Terminal::new(TestBackend::new(SIZE.width, SIZE.height)).unwrap();
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    }

    fn mouse(app: &mut App, kind: MouseEventKind, x: u16, y: u16) {
        handle_mouse(
            app,
            &MouseEvent {
                kind,
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            },
        );
    }

    fn click(app: &mut App, x: u16, y: u16) {
        mouse(app, MouseEventKind::Down(MouseButton::Left), x, y);
        mouse(app, MouseEventKind::Up(MouseButton::Left), x, y);
    }

    fn drag(app: &mut App, from: (u16, u16), to: (u16, u16)) {
        mouse(app, MouseEventKind::Down(MouseButton::Left), from.0, from.1);
        mouse(app, MouseEventKind::Drag(MouseButton::Left), to.0, to.1);
        mouse(app, MouseEventKind::Up(MouseButton::Left), to.0, to.1);
    }

    fn press(app: &mut App, code: KeyCode) {
        handle_key(app, &KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// Fills the library with `albums` albums of `tracks` tracks each.
    fn fill_library(app: &mut App, albums: usize, tracks: usize) {
        let ids: Vec<(String, Vec<String>)> = (0..albums)
            .map(|a| {
                (
                    format!("al{a}"),
                    (0..tracks).map(|t| format!("t{a}_{t}")).collect(),
                )
            })
            .collect();
        let refs: Vec<Vec<&str>> = ids
            .iter()
            .map(|(_, tracks)| tracks.iter().map(String::as_str).collect())
            .collect();
        let albums: Vec<(&str, &[&str])> = ids
            .iter()
            .zip(&refs)
            .map(|((album, _), tracks)| (album.as_str(), tracks.as_slice()))
            .collect();
        app.logic.replace_library(raw_library(&albums));
        app.library.rebuild_keeping_selection(&app.logic);
    }

    /// The centre of the help bar entry for `action`.
    fn help_item(app: &App, action: Action) -> (u16, u16) {
        let (rect, _) = app
            .layout
            .help_bar
            .items
            .iter()
            .find(|(_, a)| *a == action)
            .unwrap_or_else(|| panic!("{action:?} should be in the help bar"));
        (rect.x + rect.width / 2, rect.y)
    }

    #[test]
    fn clicks_during_the_quit_dialog_do_not_reach_the_ui() {
        let mut app = test_app();
        app.quit_confirming = true;
        draw(&mut app);
        let (x, y) = help_item(&app, Action::Search);
        click(&mut app, x, y);
        assert_eq!(app.focus(), FocusedPanel::Library);
        // A click outside the dialog dismisses it, like a key other than yes.
        assert!(!app.quit_confirming);
        assert!(!app.should_quit);
    }

    #[test]
    fn the_wheel_under_the_overlay_scrolls_nothing() {
        let mut app = test_app();
        fill_library(&mut app, 20, 5);
        app.album_art_overlay = Some(AlbumArtOverlay {
            cover_art_id: bc::blackbird_state::CoverArtId("art".into()),
            title: "title".into(),
        });
        draw(&mut app);
        let inner = app.layout.panel_inner;
        let line = app.library.viewport.line;
        scroll(&mut app, inner.x + 2, inner.y + 2, 3);
        assert_eq!(app.library.viewport.line, line);

        app.album_art_overlay = None;
        draw(&mut app);
        scroll(&mut app, inner.x + 2, inner.y + 2, 3);
        assert!(app.library.viewport.line > line);
    }

    #[test]
    fn a_library_click_maps_a_partly_scrolled_first_entry() {
        let mut app = test_app();
        fill_library(&mut app, 20, 5);
        // Scroll so that only the last line of an album header is on the
        // first row, with its first track on the second row.
        let flat = app.library.flat_library().to_vec();
        let track = (1..flat.len())
            .find(|&i| {
                matches!(flat[i], LibraryEntry::Track { .. })
                    && matches!(flat[i - 1], LibraryEntry::GroupHeader { .. })
                    && i > 10
            })
            .unwrap();
        let track_line: usize = flat[..track].iter().map(LibraryEntry::height).sum();
        app.library.viewport.line = track_line - 1;
        draw(&mut app);
        assert_eq!(app.layout.rows.library_top_line, track_line - 1);

        let inner = app.layout.panel_inner;
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            inner.x + 10,
            inner.y + 1,
        );
        assert_eq!(app.library.click_pending.map(|(_, _, i)| i), Some(track));
    }

    #[test]
    fn an_empty_sidebar_panel_has_an_interactive_library() {
        let mut app = test_app();
        fill_library(&mut app, 5, 5);
        app.sidebar.order.clear();
        app.set_focus(FocusedPanel::Sidebar);
        draw(&mut app);
        let inner = app.layout.panel_inner;
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            inner.x + 10,
            inner.y + 3,
        );
        assert_eq!(app.focus(), FocusedPanel::Library);
        assert!(app.library.click_pending.is_some());
    }

    #[test]
    fn the_queue_sidebar_drags_without_similar_songs() {
        let mut app = test_app();
        app.config.shared.layout.shared.sidebar.enabled = true;
        app.sidebar.order = [SidebarComponentId::Queue].into_iter().collect();
        let tracks: Vec<TrackId> = (0..60).map(|i| TrackId(format!("t{i}").into())).collect();
        app.logic.set_queue_order(tracks, 0);
        draw(&mut app);
        let rect = app.layout.sidebar_components[0].1;
        let (x, y) = (rect.x + 3, rect.y + 5);
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
        assert_eq!(app.drag, Some(Drag::List(ListId::QueueSidebar)));
        assert!(app.queue_sidebar.click_pending.is_some());
        // Dragging promotes the click to a drag, so the release plays nothing.
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x, y - 2);
        assert!(app.queue_sidebar.click_pending.is_none());
    }

    #[test]
    fn sidebar_border_drags_track_the_drawn_border() {
        for position in [SidebarPosition::Left, SidebarPosition::Right] {
            let mut app = test_app();
            app.config.shared.layout.shared.sidebar.enabled = true;
            app.config.shared.layout.shared.sidebar.position = position;
            draw(&mut app);
            let border = app.layout.sidebar.unwrap().border;
            let target = match position {
                SidebarPosition::Left => border.x + 7,
                SidebarPosition::Right => border.x - 7,
            };
            drag(&mut app, (border.x, border.y + 3), (target, border.y + 3));
            draw(&mut app);
            assert_eq!(app.layout.sidebar.unwrap().border.x, target, "{position:?}");
            assert_eq!(app.drag, None);
        }
    }

    #[test]
    fn settings_border_drags_track_the_drawn_border() {
        let mut app = test_app();
        app.set_focus(FocusedPanel::Settings);
        draw(&mut app);
        let rect = app.layout.settings.unwrap().rect;
        let border = rect.right() - 1;
        drag(&mut app, (border, rect.y + 3), (border + 9, rect.y + 3));
        draw(&mut app);
        assert_eq!(app.layout.settings.unwrap().rect.right() - 1, border + 9);
    }

    #[test]
    fn resizing_saves_the_config_on_release() {
        let mut app = test_app();
        app.config.shared.layout.shared.sidebar.enabled = true;
        app.config.shared.layout.shared.sidebar.position = SidebarPosition::Right;
        draw(&mut app);
        let border = app.layout.sidebar.unwrap().border;
        drag(
            &mut app,
            (border.x, border.y + 3),
            (border.x - 5, border.y + 3),
        );
        let saved: Config = blackbird_shared::config::load_from(app.config_path()).unwrap();
        assert_eq!(
            saved.shared.layout.sidebar_width,
            app.config.shared.layout.sidebar_width
        );
        assert_eq!(saved.shared.layout.sidebar_width, 35);
    }

    #[test]
    fn help_entries_do_what_their_keys_do() {
        let mut app = test_app();
        draw(&mut app);
        // The volume entry enters volume mode, as `v` does, rather than
        // toggling it.
        let (x, y) = help_item(&app, Action::VolumeMode);
        click(&mut app, x, y);
        click(&mut app, x, y);
        assert!(app.volume_editing);
        press(&mut app, KeyCode::Esc);
        assert!(!app.volume_editing);

        // Closing search from the help bar resets it, as Esc does.
        press(&mut app, KeyCode::Char('/'));
        for c in "abc".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert_eq!(app.search.query, "abc");
        draw(&mut app);
        let (x, y) = help_item(&app, Action::Back);
        click(&mut app, x, y);
        assert_eq!(app.focus(), FocusedPanel::Library);
        assert_eq!(app.search.query, "");

        // List navigation entries work in the panels that show them.
        fill_library(&mut app, 1, 3);
        app.logic.set_queue_order(
            (0..3).map(|i| TrackId(format!("t0_{i}").into())).collect(),
            0,
        );
        app.sidebar.order.clear();
        app.set_focus(FocusedPanel::Queue);
        draw(&mut app);
        let current = app.logic.queue_window(queue::QUEUE_RADIUS).current_index();
        let (x, y) = help_item(&app, Action::MoveDown);
        click(&mut app, x, y);
        assert_eq!(app.queue.selected_index, current.map(|i| i + 1));
    }

    #[test]
    fn leaving_settings_by_any_path_saves() {
        let mut app = test_app();
        app.set_focus(FocusedPanel::Settings);
        app.config.shared.layout.shared.album_spacing = 7;
        // Focus moves away other than through the settings panel's own Back,
        // as a click on the now-playing bar does.
        app.set_focus(FocusedPanel::Library);
        let saved: Config = blackbird_shared::config::load_from(app.config_path()).unwrap();
        assert_eq!(saved.shared.layout.shared.album_spacing, 7);
    }

    #[test]
    fn transport_buttons_dispatch_their_requests() {
        let mut app = test_app();
        let tracks = ["t1", "t2"].map(|t| TrackId(t.into()));
        app.logic.set_queue_order(tracks.to_vec(), 0);
        mouse_down(&mut app, Target::Transport(TransportButton::Next), 0, 0);
        assert_eq!(app.logic.queue_window(0).current(), Some(&tracks[1]));
        mouse_down(&mut app, Target::Transport(TransportButton::Previous), 0, 0);
        assert_eq!(app.logic.queue_window(0).current(), Some(&tracks[0]));
        mouse_down(
            &mut app,
            Target::Transport(TransportButton::PlayPause),
            0,
            0,
        );
        mouse_down(&mut app, Target::Transport(TransportButton::Stop), 0, 0);
    }

    #[test]
    fn coalesced_wheel_events_keep_their_place_among_clicks() {
        let mut app = test_app();
        app.config.shared.layout.shared.sidebar.enabled = true;
        app.sidebar.order = [SidebarComponentId::Lyrics, SidebarComponentId::Queue]
            .into_iter()
            .collect();
        draw(&mut app);
        let first = app.layout.sidebar_components[0].1;
        let second = app.layout.sidebar_components[1].1;
        let event = |kind, rect: Rect| MouseEvent {
            kind,
            column: rect.x + 3,
            row: rect.y + 3,
            modifiers: KeyModifiers::NONE,
        };

        // A scroll over the first component, then a click on the second: the
        // scroll happens first, so the click's focus wins.
        let mut wheel = Wheel::default();
        wheel.handle(&mut app, &event(MouseEventKind::ScrollDown, first));
        wheel.handle(&mut app, &event(MouseEventKind::ScrollDown, first));
        wheel.handle(
            &mut app,
            &event(MouseEventKind::Down(MouseButton::Left), second),
        );
        wheel.handle(
            &mut app,
            &event(MouseEventKind::Up(MouseButton::Left), second),
        );
        wheel.flush(&mut app);
        assert_eq!(app.sidebar.focused_component, 1);

        // Scrolls at different positions are applied separately, each to the
        // component under it.
        wheel.handle(&mut app, &event(MouseEventKind::ScrollDown, second));
        wheel.handle(&mut app, &event(MouseEventKind::ScrollDown, first));
        assert_eq!(app.sidebar.focused_component, 1);
        wheel.flush(&mut app);
        assert_eq!(app.sidebar.focused_component, 0);
    }
}

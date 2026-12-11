use std::{
    path::{Path, PathBuf},
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

use blackbird_client_shared::{
    Direction, config::SidebarComponent, cover_art_cache::DiskCacheDir, lyrics::LyricsState,
};
use blackbird_core::{
    self as bc, PlaybackToLogicMessage,
    blackbird_state::{AlbumId, TrackId},
    util,
};
use smallvec::SmallVec;

use crate::{
    config::Config,
    cover_art::CoverArtCache,
    keys::KeyContext,
    log_buffer::LogBuffer,
    ui::{
        album_art_overlay::AlbumArtOverlay,
        frame_layout::{FrameLayout, Target},
        library::LibraryState,
        logs::LogsState,
        palette::Palette,
        queue::QueueView,
        search::SearchState,
        settings::SettingsState,
        sidebar::{self, Sidebar, SidebarView},
        view::{View, ViewContext, ViewId, ViewRequest},
    },
};

/// Frame interval for smooth motion (~60 FPS), used by inertia scrolling.
pub const SMOOTH_FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// Floor on the event loop's frame interval, so a hand-edited `tick_rate_ms`
/// of zero can't turn the loop into a busy spin. Matches the lower bound the
/// settings UI enforces on the field.
const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(10);

/// The frame intervals requested by whatever is currently animating.
///
/// Animations are driven by wall-clock time (see [`App::elapsed`]), so a
/// component only has to say how often it wants to be redrawn; the event loop
/// runs at the shortest live request, or the configured tick rate when nothing
/// is animating.
///
/// Requests are tracked per producer because the two producers run at
/// different points in the event loop: `App::tick` for state-driven animation
/// (inertia scrolling) and rendering for view-driven animation (the loading
/// screen). Each producer replaces only its own request, so neither can
/// clobber or outlive the other's.
#[derive(Default)]
struct AnimationRequests {
    /// The shortest interval requested during the most recent `App::tick`.
    from_tick: Option<Duration>,
    /// The shortest interval requested during the most recent render.
    from_render: Option<Duration>,
}

impl AnimationRequests {
    /// The shortest live request, or `None` if nothing is animating.
    fn interval(&self) -> Option<Duration> {
        self.from_tick.into_iter().chain(self.from_render).min()
    }

    /// Narrows `slot` to `interval`, so the shortest request of a frame wins.
    fn request_into(slot: &mut Option<Duration>, interval: Duration) {
        *slot = Some(slot.map_or(interval, |current| current.min(interval)));
    }
}

/// Which panel has keyboard focus. Changed only through
/// [`App::set_focus`], which runs the panels' exit and enter hooks.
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

/// A mouse drag in progress, started by a mouse-down on the region it names
/// and resolved by the mouse-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drag {
    /// Seeking with the scrub bar; the seek is committed on release.
    Scrub,
    /// Setting the volume with its slider.
    Volume,
    /// Resizing the sidebar column.
    SidebarBorder,
    /// Resizing the settings panel.
    SettingsBorder,
    /// Moving the boundary between sidebar components `i` and `i + 1`.
    SidebarBoundary(usize),
    /// A press on a view, which follows the drag until the release.
    View(ViewId),
}

/// The channels the app receives the logic's deliveries on.
struct Channels {
    playback_to_logic_rx: bc::PlaybackToLogicRx,
    lyrics_loaded_rx: Receiver<bc::LyricsData>,
    similar_songs_loaded_rx: Receiver<bc::SimilarSongsData>,
    library_populated_rx: Receiver<()>,
    error_rx: Receiver<bc::LogicError>,
}

/// What a heart stars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StarTarget {
    Track(TrackId),
    Album(AlbumId),
}

pub struct App {
    pub logic: bc::Logic,
    pub config: Config,
    /// The file the config was loaded from, which it is saved to and
    /// reloaded from.
    config_path: PathBuf,
    /// The server the logic was last given, which a changed config is
    /// compared with to tell whether the library must be reloaded.
    logic_server: blackbird_shared::config::Server,
    pub cover_art_cache: CoverArtCache,
    channels: Channels,

    focused_panel: FocusedPanel,
    pub volume_editing: bool,
    pub quit_confirming: bool,
    pub should_quit: bool,
    pub needs_redraw: bool,
    pub mouse_position: Option<(u16, u16)>,
    pub album_art_overlay: Option<AlbumArtOverlay>,
    /// Whether the playback mode dropdown is open.
    pub playback_mode_dropdown: bool,
    /// Preview seek ratio while dragging the scrub bar (0.0–1.0).
    pub scrub_preview_ratio: Option<f32>,
    /// The mouse drag in progress, if any.
    pub drag: Option<Drag>,
    /// The geometry of the most recently drawn frame. Input is hit-tested
    /// against it, so a click acts on what the user saw.
    pub layout: FrameLayout,
    /// The colours of the most recently drawn frame, resolved from the
    /// config at the start of each frame.
    pub palette: Palette,

    /// The frame intervals requested by whatever is currently animating.
    animations: AnimationRequests,
    /// The zero point for time-based animations.
    started_at: Instant,

    last_config_check: Instant,
    /// The last error from reloading the config, kept so that a malformed
    /// file is reported once rather than on every check.
    last_config_reload_error: Option<String>,

    pub library: LibraryState,
    pub search: SearchState,
    /// The playing track's lyrics, shown by the lyrics view and inline.
    pub lyrics: LyricsState,
    /// The sidebar components' views.
    pub sidebar: Sidebar,
    pub logs: LogsState,
    /// The queue panel. The queue sidebar component is the same view, drawn
    /// in the sidebar.
    pub queue: QueueView,
    pub settings: SettingsState,
}

impl App {
    /// Builds the app around `logic`, receiving its deliveries on
    /// `receivers` and caching cover art in `cover_art_cache_dir` (in memory
    /// only without one).
    pub fn new(
        config: Config,
        config_path: PathBuf,
        logic: bc::Logic,
        receivers: bc::LogicReceivers,
        cover_art_cache_dir: Option<DiskCacheDir>,
        log_buffer: LogBuffer,
    ) -> Self {
        let bc::LogicReceivers {
            cover_art_loaded_rx,
            lyrics_loaded_rx,
            similar_songs_loaded_rx,
            library_populated_rx,
            error_rx,
        } = receivers;
        let channels = Channels {
            playback_to_logic_rx: logic.subscribe_to_playback_events(),
            lyrics_loaded_rx,
            similar_songs_loaded_rx,
            library_populated_rx,
            error_rx,
        };
        Self {
            palette: Palette::new(&config),
            logic_server: config.shared.server.clone(),
            logic,
            config,
            config_path,
            cover_art_cache: CoverArtCache::new(cover_art_loaded_rx, cover_art_cache_dir),
            channels,

            last_config_check: Instant::now(),
            last_config_reload_error: None,

            focused_panel: FocusedPanel::Library,
            volume_editing: false,
            quit_confirming: false,
            should_quit: false,
            needs_redraw: true,
            mouse_position: None,
            album_art_overlay: None,
            playback_mode_dropdown: false,
            scrub_preview_ratio: None,
            drag: None,
            layout: FrameLayout::default(),
            animations: AnimationRequests::default(),
            started_at: Instant::now(),

            library: LibraryState::new(),
            search: SearchState::new(),
            lyrics: LyricsState::new(),
            sidebar: Sidebar::new(),
            logs: LogsState::new(log_buffer),
            queue: QueueView::new(),
            settings: SettingsState::new(),
        }
    }

    /// The time since startup, which is the clock for time-phased animations.
    ///
    /// An animation that reads this plays at the same speed regardless of the
    /// tick rate, which varies with the configuration and with what else is
    /// animating. (Inertia scrolling does not: its velocity is in lines per
    /// tick, so its distance still follows the tick rate.)
    pub fn elapsed(&self) -> Duration {
        self.started_at.elapsed()
    }

    /// Requests, from view code during a render, that the UI keep animating at
    /// `interval` or faster for as long as the view keeps asking.
    ///
    /// This also marks the UI as needing a redraw, so an animating view
    /// sustains itself: each frame it draws re-requests the next one, and the
    /// animation stops on its own once the view stops asking.
    pub fn request_render_animation(&mut self, interval: Duration) {
        AnimationRequests::request_into(&mut self.animations.from_render, interval);
        self.needs_redraw = true;
    }

    /// Requests, from state updates during [`App::tick`], that the UI keep
    /// animating at `interval` or faster until the state stops asking.
    ///
    /// A state animation can be started by an event rather than by a tick — a
    /// scroll fling begins on mouse release — so its first request lands on
    /// the tick after that event. The event loop ticks on input for exactly
    /// this reason, which keeps `tick` the only thing that decides which
    /// viewports it is responsible for.
    fn request_tick_animation(&mut self, interval: Duration) {
        AnimationRequests::request_into(&mut self.animations.from_tick, interval);
        self.needs_redraw = true;
    }

    /// The interval the event loop should run at: the shortest live animation
    /// request, clamped to at most the configured tick rate and at least
    /// [`MIN_FRAME_INTERVAL`].
    pub fn frame_interval(&self) -> Duration {
        let tick_rate = Duration::from_millis(self.config.general.tick_rate_ms);
        let interval = match self.animations.interval() {
            Some(animation) => animation.min(tick_rate),
            None => tick_rate,
        };
        interval.max(MIN_FRAME_INTERVAL)
    }

    /// Prepares for the render that is about to happen: the redraw flag is
    /// cleared and the render-side animation requests are dropped, so the
    /// frame restates both for itself. Called by the event loop immediately
    /// before drawing, never after — a view that animates requests its next
    /// frame while drawing.
    pub fn begin_render(&mut self) {
        self.needs_redraw = false;
        self.animations.from_render = None;
    }

    pub fn tick(&mut self) {
        // Drop the tick-side animation requests; this tick restates them.
        self.animations.from_tick = None;

        let mut changed = false;

        changed |= self.logic.update();
        changed |= self.cover_art_cache.update(&self.logic);

        while let Ok(event) = self.channels.playback_to_logic_rx.try_recv() {
            changed = true;
            if let PlaybackToLogicMessage::TrackStarted(tap) = event {
                self.on_track_started(&tap.track_id);
            }
        }

        // Each delivery is handled as it arrives, so stale in-flight
        // responses can't interleave.
        while let Ok(lyrics_data) = self.channels.lyrics_loaded_rx.try_recv() {
            changed = true;
            self.lyrics.on_lyrics_loaded(&lyrics_data);
        }

        // Only results for the current track are accepted, so a stale
        // response from a previous track is ignored.
        while let Ok(similar_data) = self.channels.similar_songs_loaded_rx.try_recv() {
            changed = true;
            self.sidebar.similar_songs.on_loaded(&similar_data);
        }

        while let Ok(()) = self.channels.library_populated_rx.try_recv() {
            changed = true;
            self.search.refresh(&self.logic);

            // Queue every album's cover art for background prefetching.
            let ids: Vec<_> = self
                .logic
                .library()
                .groups()
                .iter()
                .filter_map(|g| g.cover_art_id.clone())
                .collect();
            self.cover_art_cache.populate_prefetch_queue(ids);
        }

        // Errors are shown in the log panel.
        while let Ok(error) = self.channels.error_rx.try_recv() {
            changed = true;
            log_error(&error);
        }

        // The library isn't shown until it has loaded, and it changes with
        // every batch of tracks while it loads.
        if self.logic.has_loaded_all_tracks() {
            changed |= self
                .library
                .refresh(&self.logic, self.config.shared_layout());
            changed |= self.resolve_scroll_target();
        }

        // Reload the config from disk once a second if it changed. Not while
        // settings is open or a resize drag is in progress: their in-memory
        // changes haven't been saved yet and would be overwritten.
        if self.focused_panel != FocusedPanel::Settings
            && self.drag.is_none()
            && self.last_config_check.elapsed() >= Duration::from_secs(1)
        {
            self.last_config_check = Instant::now();
            changed |= self.reload_config();
        }

        // The focused panel's view flings, and the sidebar components fling
        // whenever they are shown, not just when focused. A view is only
        // polled for its inertia when it is ticked, so a view left
        // mid-fling by a focus change can't hold the event loop at the fast
        // frame rate.
        let mut inertia_active = false;
        let panel_view = self
            .focused_view()
            .filter(|id| id.panel() != FocusedPanel::Sidebar);
        let components = self.shown_sidebar_components().iter().copied();
        let ticked: SmallVec<[ViewId; 4]> = panel_view
            .into_iter()
            .chain(components.map(ViewId::Component))
            .collect();
        for id in ticked {
            let (view_changed, animating) =
                self.with_view(id, |view, cx| (view.tick(cx), view.inertia_active()));
            changed |= view_changed;
            inertia_active |= animating;
        }
        if inertia_active {
            self.request_tick_animation(SMOOTH_FRAME_INTERVAL);
        }

        // The scrub bar advances during playback.
        if self.logic.get_playback_state() == bc::PlaybackState::Playing {
            changed = true;
        }

        if changed {
            self.needs_redraw = true;
        }
    }

    /// Selects the logic's scroll target in the library, which has loaded.
    /// A target the library doesn't have is dropped. Returns whether the
    /// selection moved.
    fn resolve_scroll_target(&mut self) -> bool {
        let Some(track_id) = self.logic.scroll_target() else {
            return false;
        };
        self.logic.clear_scroll_target(&track_id);
        self.library.select_track(&track_id)
    }

    /// Resets the per-track views for a newly started track, shows it in
    /// the library, and fetches its lyrics and similar songs if they will be
    /// shown.
    fn on_track_started(&mut self, track_id: &TrackId) {
        self.logic.set_scroll_target(track_id);
        sidebar::on_track_started(self);
        if self.focused_panel == FocusedPanel::Queue {
            self.queue.reset(&self.logic);
        }

        let shown = self.shown_sidebar_components();
        // Inline lyrics show independently of the sidebar.
        let request_lyrics =
            shown.contains(&SidebarComponent::Lyrics) || self.config.layout().show_inline_lyrics;
        let request_similar = shown.contains(&SidebarComponent::SimilarSongs);
        if self.lyrics.on_track_started(track_id, request_lyrics) {
            self.logic.request_lyrics(track_id);
        }
        if request_similar {
            self.request_similar_songs(track_id);
        }
    }

    /// The sidebar components on screen, in the sidebar column or as the
    /// main panel: all of the configured components while the sidebar is
    /// enabled or focused, else none.
    pub fn shown_sidebar_components(&self) -> &[SidebarComponent] {
        let sidebar = self.config.sidebar();
        if sidebar.enabled || self.focused_panel == FocusedPanel::Sidebar {
            sidebar.components()
        } else {
            &[]
        }
    }

    /// The focused sidebar component, if the sidebar has any.
    pub fn focused_sidebar_component(&self) -> Option<SidebarComponent> {
        let components = self.config.sidebar().components();
        components.get(self.sidebar.focused).copied()
    }

    /// What the views draw and act on, for tests that drive a view alone.
    #[cfg(test)]
    pub(crate) fn view_context(&self) -> ViewContext<'_> {
        ViewContext {
            logic: &self.logic,
            palette: &self.palette,
            lyrics: &self.lyrics,
            mouse: self.panel_mouse_position(),
            requests: Vec::new(),
        }
    }

    /// The sidebar's views and the queue panel's view, with the context
    /// they are drawn with.
    pub(crate) fn views(&mut self) -> (&mut Sidebar, &mut QueueView, ViewContext<'_>) {
        let mouse = self.panel_mouse_position();
        let cx = ViewContext {
            logic: &self.logic,
            palette: &self.palette,
            lyrics: &self.lyrics,
            mouse,
            requests: Vec::new(),
        };
        (&mut self.sidebar, &mut self.queue, cx)
    }

    /// The view of sidebar component `component`, with what it is drawn
    /// with.
    pub(crate) fn sidebar_view(
        &mut self,
        component: SidebarComponent,
    ) -> (&mut dyn SidebarView, ViewContext<'_>) {
        let (sidebar, _, cx) = self.views();
        (sidebar.view_mut(component), cx)
    }

    /// The queue panel's view, with what it is drawn with.
    pub(crate) fn queue_view(&mut self) -> (&mut QueueView, ViewContext<'_>) {
        let (_, queue, cx) = self.views();
        (queue, cx)
    }

    /// Runs `f` on view `id` with what it acts on, then does what the view
    /// asked of the app. This is the one way input reaches a view.
    pub(crate) fn with_view<R>(
        &mut self,
        id: ViewId,
        f: impl FnOnce(&mut dyn View, &mut ViewContext) -> R,
    ) -> R {
        let mouse = self.panel_mouse_position();
        let mut cx = ViewContext {
            logic: &self.logic,
            palette: &self.palette,
            lyrics: &self.lyrics,
            mouse,
            requests: Vec::new(),
        };
        let view: &mut dyn View = match id {
            ViewId::Library => &mut self.library,
            ViewId::Search => &mut self.search,
            ViewId::Logs => &mut self.logs,
            ViewId::Queue => &mut self.queue,
            ViewId::Component(component) => self.sidebar.view_mut(component),
        };
        let result = f(view, &mut cx);
        for request in cx.requests {
            match request {
                ViewRequest::Focus(panel) => self.set_focus(panel),
                ViewRequest::OpenOverlay(overlay) => self.album_art_overlay = Some(overlay),
            }
        }
        result
    }

    /// The view with keyboard focus: the focused panel's, or the focused
    /// sidebar component's. The settings panel isn't a view.
    pub(crate) fn focused_view(&self) -> Option<ViewId> {
        match self.focused_panel {
            FocusedPanel::Library => Some(ViewId::Library),
            FocusedPanel::Search => Some(ViewId::Search),
            FocusedPanel::Logs => Some(ViewId::Logs),
            FocusedPanel::Queue => Some(ViewId::Queue),
            FocusedPanel::Sidebar => self.focused_sidebar_component().map(ViewId::Component),
            FocusedPanel::Settings => None,
        }
    }

    /// Reloads the config from disk, applying it if it changed. Returns
    /// whether it changed. The file isn't written back, so the user's
    /// formatting and comments survive. A malformed file (e.g. one that is
    /// mid-edit) is reported once and left alone: the in-memory config
    /// stays in use, and isn't saved over the user's edits.
    fn reload_config(&mut self) -> bool {
        match blackbird_shared::config::load_from::<Config>(&self.config_path) {
            Ok(new_config) => {
                self.last_config_reload_error = None;
                if new_config == self.config {
                    return false;
                }
                self.config = new_config;
                self.apply_config_changes();
                true
            }
            Err(e) => {
                let message = e.to_string();
                if self.last_config_reload_error.as_ref() != Some(&message) {
                    tracing::error!("failed to {message}");
                    self.last_config_reload_error = Some(message);
                }
                false
            }
        }
    }

    /// Pushes config-derived state to where it is used, after the config
    /// changed in memory, from the settings panel or the file. A server
    /// that differs from the one the logic has reloads the library from it.
    /// Returns whether it did.
    pub fn apply_config_changes(&mut self) -> bool {
        let server_changed = self.config.shared.server != self.logic_server;
        if server_changed {
            self.logic_server = self.config.shared.server.clone();
            self.logic.reload_library(self.logic_server.clone());
        }
        self.sidebar
            .clamp_focus(self.config.sidebar().components().len());
        let playback = &self.config.shared.playback;
        self.logic.set_apply_replaygain(playback.apply_replaygain);
        self.logic
            .set_replaygain_preamp_db(playback.replaygain_preamp_db);
        server_changed
    }

    /// The panel with keyboard focus.
    pub fn focus(&self) -> FocusedPanel {
        self.focused_panel
    }

    /// The key context of the focused panel, ignoring modal layers. The help
    /// bar shows its bindings.
    pub fn focus_key_context(&self) -> KeyContext {
        match self.focused_panel {
            FocusedPanel::Library => KeyContext::Library,
            FocusedPanel::Search => KeyContext::Search,
            FocusedPanel::Sidebar => KeyContext::Sidebar,
            FocusedPanel::Logs => KeyContext::Logs,
            FocusedPanel::Queue => KeyContext::Queue,
            FocusedPanel::Settings => KeyContext::Settings(self.settings.edit_mode()),
        }
    }

    /// Moves keyboard focus to `panel`, running the exit hooks of the panel
    /// losing focus and the enter hooks of the panel gaining it. This is the
    /// only way focus changes.
    pub fn set_focus(&mut self, panel: FocusedPanel) {
        if panel == self.focused_panel {
            return;
        }
        match self.focused_panel {
            // Settings are edited live in memory and saved when the panel
            // closes.
            FocusedPanel::Settings => self.save(),
            FocusedPanel::Search => self.search.reset(),
            FocusedPanel::Library
            | FocusedPanel::Sidebar
            | FocusedPanel::Logs
            | FocusedPanel::Queue => {}
        }
        self.focused_panel = panel;
        match panel {
            FocusedPanel::Search => self.search.reset(),
            FocusedPanel::Sidebar => self.on_sidebar_focused(),
            FocusedPanel::Queue => self.queue.reset(&self.logic),
            FocusedPanel::Logs => self.logs.scroll_to_end(),
            FocusedPanel::Settings => self.settings.reset(),
            FocusedPanel::Library => {}
        }
    }

    /// Focuses `panel`, or the library if `panel` already has focus.
    pub fn toggle_focus(&mut self, panel: FocusedPanel) {
        if self.focused_panel == panel {
            self.set_focus(FocusedPanel::Library);
        } else {
            self.set_focus(panel);
        }
    }

    /// The enter hook of the sidebar: fetches the lyrics and similar songs
    /// for the playing track if they aren't loaded or loading.
    fn on_sidebar_focused(&mut self) {
        // The sidebar column keeps its scroll position, as the user may be
        // reading at a scrolled position; the full panel starts afresh.
        if !self.config.sidebar().enabled {
            self.sidebar.lyrics.reset();
        }
        let Some(track_id) = self.logic.get_playing_track_id() else {
            return;
        };
        if self.lyrics.on_panel_opened(&track_id) {
            self.logic.request_lyrics(&track_id);
        }
        if self.sidebar.similar_songs.track_id() != Some(&track_id) {
            self.request_similar_songs(&track_id);
        }
    }

    fn request_similar_songs(&mut self, track_id: &TrackId) {
        self.sidebar.similar_songs.on_fetch_started(track_id);
        self.logic
            .request_similar_songs(track_id, self.config.sidebar().similar_songs_count);
    }

    /// Toggle the sidebar's visibility (`sidebar.enabled`), saving the
    /// config. Hiding it while it has focus returns focus to the library.
    pub fn toggle_sidebar(&mut self) {
        let sidebar = self.config.sidebar_mut();
        sidebar.enabled = !sidebar.enabled;
        if !sidebar.enabled && self.focused_panel == FocusedPanel::Sidebar {
            self.set_focus(FocusedPanel::Library);
        }
        self.save();
    }

    /// The file the config is saved to and reloaded from.
    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    /// Saves the config to the file it was loaded from, with the live
    /// playback state (the volume, the playing track and its position, the
    /// playback mode, and the sort order) taken from the logic first, so
    /// that every save, not just the one at exit, keeps it.
    pub fn save(&mut self) {
        self.config.general.volume = self.logic.get_volume();
        let last_playback = &mut self.config.shared.last_playback;
        if let Some(tap) = self.logic.get_playing_track_and_position() {
            last_playback.track_id = Some(tap.track_id);
            last_playback.track_position_secs = tap.position.as_secs_f64();
        }
        last_playback.playback_mode = self.logic.get_playback_mode();
        last_playback.sort_order = self.logic.get_sort_order();
        self.config.save_to(&self.config_path);
    }

    pub fn cycle_playback_mode(&mut self, direction: Direction) {
        let next = blackbird_client_shared::cycle(
            &bc::PlaybackMode::ALL,
            self.logic.get_playback_mode(),
            direction,
        );
        self.logic.set_playback_mode(next);
    }

    /// Cycles the library's sort order. The library view keeps the selected
    /// track selected, on the same row.
    pub fn cycle_sort_order(&mut self, direction: Direction) {
        let next = blackbird_client_shared::cycle(
            &bc::SortOrder::ALL,
            self.logic.get_sort_order(),
            direction,
        );
        self.logic.set_sort_order(next);
    }

    /// Stars the playing track, or unstars it if it is starred.
    pub fn toggle_star_playing(&self) {
        if let Some(track_id) = self.logic.get_playing_track_id() {
            toggle_star(&self.logic, StarTarget::Track(track_id));
        }
    }

    /// Stars the playing track's album, or unstars it if it is starred.
    pub fn toggle_star_playing_album(&self) {
        if let Some(details) = self.logic.get_track_display_details() {
            toggle_star(&self.logic, StarTarget::Album(details.album_id));
        }
    }

    /// The region of the last frame under the cursor, if any.
    pub fn hovered_target(&self) -> Option<Target> {
        let (x, y) = self.mouse_position?;
        self.layout.hit(x, y)
    }

    /// The cursor position for the panels beneath the modal layers: `None`
    /// while the cursor is over a modal layer, which owns it. Hover
    /// underlines and cursor-targeted scrolling use this.
    pub fn panel_mouse_position(&self) -> Option<(u16, u16)> {
        if self.hovered_target().is_some_and(Target::is_modal) {
            return None;
        }
        self.mouse_position
    }

    pub fn adjust_volume(&mut self, delta: f32) {
        let vol = (self.logic.get_volume() + delta).clamp(0.0, 1.0);
        self.logic.set_volume(vol);
    }

    /// Returns the terminal title.  When a track is playing it includes the
    /// artist, title, elapsed position and total duration; otherwise just
    /// `"blackbird"`.
    pub fn terminal_title(&self) -> String {
        let Some(details) = self.logic.get_track_display_details() else {
            return "blackbird".into();
        };
        let paused = self.logic.get_playback_state() == bc::PlaybackState::Paused;
        let pos = util::seconds_to_hms_string(details.track_position.as_secs() as u32, false);
        let dur = util::seconds_to_hms_string(details.track_duration.as_secs() as u32, false);
        let mut title = format!("blackbird: {details} [{pos}/{dur}]");
        if paused {
            title.push_str(" (paused)");
        }
        title
    }

    pub fn seek_relative(&mut self, seconds: i64) {
        self.logic
            .handle(bc::LogicRequestMessage::SeekBy { seconds });
    }
}

/// Stars `target`, or unstars it if it is starred.
pub(crate) fn toggle_star(logic: &bc::Logic, target: StarTarget) {
    match target {
        StarTarget::Track(track_id) => {
            let starred = logic.library().track(&track_id).is_some_and(|t| t.starred);
            logic.set_track_starred(&track_id, !starred);
        }
        StarTarget::Album(album_id) => {
            let starred = logic.library().album(&album_id).is_some_and(|a| a.starred);
            logic.set_album_starred(&album_id, !starred);
        }
    }
}

/// The log target of errors reported by the logic, so that they can be told
/// apart from the logic's own logging.
const ERROR_LOG_TARGET: &str = "blackbird::error";

/// Logs an error reported by the logic. Failures that leave something
/// usable behind (a cached library, missing cover art or similar songs) are
/// warnings; the rest are errors.
fn log_error(error: &bc::LogicError) {
    match error {
        bc::LogicError::LibraryRefreshFailed { .. }
        | bc::LogicError::CoverArtFetchFailed { .. }
        | bc::LogicError::SimilarSongsFetchFailed { .. }
        | bc::LogicError::LyricsFetchFailed { .. }
        | bc::LogicError::ScrobbleFailed { .. }
        | bc::LogicError::TrackRefreshFailed { .. }
        | bc::LogicError::OpenSubsonicExtensionsFetchFailed { .. } => {
            tracing::warn!(target: ERROR_LOG_TARGET, "Failed to {error}");
        }
        _ => tracing::error!(target: ERROR_LOG_TARGET, "Failed to {error}"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use blackbird_core::{self as bc, blackbird_state::TrackId};
    use ratatui::{Terminal, backend::TestBackend};
    use tracing_subscriber::layer::SubscriberExt as _;

    use super::{ERROR_LOG_TARGET, MIN_FRAME_INTERVAL, SMOOTH_FRAME_INTERVAL};
    use crate::{config::Config, log_buffer::LogBufferLayer, test_support::test_app};

    /// Sets whether the library reports itself as fully loaded, which is what
    /// selects the animated loading screen over the track list.
    fn set_loaded(app: &mut crate::app::App, loaded: bool) {
        app.logic.set_has_loaded_all_tracks(loaded);
    }

    /// Renders one frame the way the event loop does, and reports whether the
    /// frame asked to be animated again.
    fn render_frame(app: &mut crate::app::App) -> Option<Duration> {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        app.begin_render();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        app.animations.from_render
    }

    #[test]
    fn frame_interval_is_the_tick_rate_when_nothing_animates() {
        let mut app = test_app();
        app.config.general.tick_rate_ms = 100;
        assert_eq!(app.frame_interval(), Duration::from_millis(100));
    }

    #[test]
    fn frame_interval_takes_the_shortest_request() {
        let mut app = test_app();
        app.config.general.tick_rate_ms = 100;

        app.request_tick_animation(SMOOTH_FRAME_INTERVAL);
        app.request_render_animation(Duration::from_millis(50));
        assert_eq!(app.frame_interval(), SMOOTH_FRAME_INTERVAL);
    }

    #[test]
    fn a_request_slower_than_the_tick_rate_does_not_slow_the_loop() {
        let mut app = test_app();
        app.config.general.tick_rate_ms = 100;

        app.request_render_animation(Duration::from_secs(1));
        assert_eq!(app.frame_interval(), Duration::from_millis(100));
    }

    #[test]
    fn frame_interval_is_floored() {
        let mut app = test_app();
        app.config.general.tick_rate_ms = 0;
        assert_eq!(app.frame_interval(), MIN_FRAME_INTERVAL);
    }

    #[test]
    fn each_producer_only_clears_its_own_request() {
        let mut app = test_app();
        app.request_tick_animation(SMOOTH_FRAME_INTERVAL);

        // A render leaves the tick-side request standing.
        app.begin_render();
        assert_eq!(app.animations.interval(), Some(SMOOTH_FRAME_INTERVAL));

        // A tick with nothing animating drops it.
        app.tick();
        assert_eq!(app.animations.interval(), None);
    }

    #[test]
    fn the_loading_screen_sustains_its_own_animation() {
        let mut app = test_app();
        // The test server never responds, so the initial fetch can't report
        // an error that the library area would draw instead of the loading
        // screen.
        assert!(app.logic.library_load_error().is_none());

        set_loaded(&mut app, false);

        // Drawing the loading screen requests the next frame, which is what
        // keeps it animating while the library loads and nothing else changes.
        assert_eq!(
            render_frame(&mut app),
            Some(crate::ui::loading::FRAME_INTERVAL)
        );
        assert!(app.needs_redraw);

        // Once the library has loaded, the request stops and the UI settles.
        set_loaded(&mut app, true);
        assert_eq!(render_frame(&mut app), None);
        assert!(!app.needs_redraw);
    }

    #[test]
    fn reported_errors_appear_in_the_log_panel() {
        let mut app = test_app();
        let (error_tx, error_rx) = std::sync::mpsc::channel();
        app.channels.error_rx = error_rx;
        error_tx
            .send(bc::LogicError::SetStarredFailed {
                item: bc::StarredItem::Track(bc::Named {
                    id: TrackId("t1".into()),
                    name: None,
                }),
                starred: true,
                error: "boom".into(),
            })
            .unwrap();
        error_tx
            .send(bc::LogicError::CoverArtFetchFailed {
                cover_art_id: bc::blackbird_state::CoverArtId("c1".into()),
                error: "gone".into(),
            })
            .unwrap();

        let subscriber =
            tracing_subscriber::registry().with(LogBufferLayer::new(app.logs.log_buffer.clone()));
        tracing::subscriber::with_default(subscriber, || app.tick());

        let logged: Vec<_> = app
            .logs
            .log_buffer
            .entries()
            .iter()
            .filter(|entry| entry.target == ERROR_LOG_TARGET)
            .map(|entry| (entry.level, entry.message.clone()))
            .collect();
        assert_eq!(
            logged,
            [
                (
                    tracing::Level::ERROR,
                    "Failed to star track `t1`: boom".to_string()
                ),
                (
                    tracing::Level::WARN,
                    "Failed to fetch cover art `c1`: gone".to_string()
                ),
            ]
        );
    }

    /// A server edited in the config file reloads the library from it, and
    /// the file isn't written back, so the user's comments survive.
    #[test]
    fn an_edited_server_in_the_file_reloads_without_saving() {
        let mut app = test_app();
        let path = app.config_path().to_path_buf();
        let mut edited = app.config.clone();
        edited.shared.server.username = "someone else".into();
        edited.save_to(&path);
        let text = format!(
            "# A comment the user wrote.\n{}",
            std::fs::read_to_string(&path).unwrap()
        );
        std::fs::write(&path, &text).unwrap();

        assert!(app.reload_config());
        assert_eq!(app.config.shared.server.username, "someone else");
        assert!(!app.logic.has_loaded_all_tracks());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    /// Any save, not just the one at exit, writes the live volume and
    /// playback mode rather than the ones the config was loaded with.
    #[test]
    fn a_save_writes_the_live_playback_state() {
        let mut app = test_app();
        app.logic.set_volume(0.25);
        app.logic.set_playback_mode(bc::PlaybackMode::Shuffle);
        app.toggle_sidebar();
        let saved: Config = blackbird_shared::config::load_from(app.config_path()).unwrap();
        assert_eq!(saved.general.volume, 0.25);
        assert_eq!(
            saved.shared.last_playback.playback_mode,
            bc::PlaybackMode::Shuffle
        );
    }
}

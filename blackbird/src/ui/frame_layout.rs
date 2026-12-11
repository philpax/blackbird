//! The geometry of one frame, shared by drawing and input.
//!
//! [`FrameLayout::compute`] plans the whole screen at the start of each draw,
//! and the result is kept on the app. Every draw function takes its rect from
//! it, and every mouse event is hit-tested against it, so a click always acts
//! on what the user saw. Geometry that is only known while drawing (how
//! tall each settings row is) is written back into [`RowMaps`] by the draw
//! that knows it; the library keeps the geometry of its last draw itself.
//!
//! The clickable parts of the screen are kept as regions in drawing order;
//! [`FrameLayout::hit`] returns the topmost region under a point, which is
//! what gives the modal layers (the quit dialog, the album art overlay, and
//! the playback mode dropdown) precedence over everything beneath them.

use blackbird_client_shared::config::{SidebarComponent, SidebarPosition};
use blackbird_core::PlaybackState;
use ratatui::{
    layout::{Position, Rect},
    widgets::Block,
};
use smallvec::SmallVec;

use crate::{
    app::{App, FocusedPanel},
    keys::Action,
};

use super::{
    album_art_overlay,
    help_bar::{self, HelpBar},
    layout::{self, ArtColumn, CellMetrics, ContentLayout, MainLayout, SIDEBAR_DRAG_TOLERANCE},
    now_playing::{Dropdown, NowPlayingLayout, TransportButton},
    scrub_bar::ScrubLayout,
    search,
    sidebar::{self, SidebarSlot},
    view::ViewId,
};

/// What the main panel shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum MainContent {
    /// The library; framed when the sidebar column is beside it.
    Library {
        framed: bool,
    },
    /// The library as a display-only preview beside the settings panel.
    LibraryPreview {
        framed: bool,
    },
    /// The library, with a hint that the sidebar has no components; shown
    /// when the sidebar has focus as a panel but has nothing to show.
    EmptySidebar,
    Search,
    Queue,
    Logs,
    /// The sidebar components as a full panel, when the sidebar column is
    /// hidden.
    Sidebar,
    /// The loading screen, which stands in for the library until the library
    /// has loaded.
    #[default]
    Loading,
}

impl MainContent {
    /// Whether the main panel shows the library (as itself or a preview).
    pub fn shows_library(self) -> bool {
        matches!(
            self,
            MainContent::Library { .. } | MainContent::LibraryPreview { .. }
        )
    }
}

/// The sidebar column beside the main panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SidebarColumn {
    /// The column the components are stacked in.
    pub area: Rect,
    /// The border between the column and the main panel.
    pub border: Rect,
    pub position: SidebarPosition,
    /// The content area the column was carved from, which the border drag
    /// measures the new width against.
    pub content: Rect,
    /// Whether the sidebar has no components, which the column says.
    pub empty: bool,
}

/// The settings panel, to the left of the library preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SettingsColumn {
    /// The settings panel.
    pub rect: Rect,
    /// The column shared by the settings panel and the preview, which the
    /// border drag measures the new width against.
    pub column: Rect,
}

/// The rows of a list as they were last drawn, for mapping a row on screen
/// back to the item drawn there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ListRows {
    /// The area the items were drawn into.
    pub area: Rect,
    /// The first item drawn.
    pub first: usize,
    /// The height of every item, drawn or not.
    pub heights: Vec<u16>,
}

impl ListRows {
    /// The item drawn at row `y`, with the line of the item that row shows.
    pub fn item_at(&self, y: u16) -> Option<(usize, u16)> {
        if y < self.area.y || y >= self.area.bottom() {
            return None;
        }
        let mut row = y - self.area.y;
        for (index, &height) in self.heights.iter().enumerate().skip(self.first) {
            if row < height {
                return Some((index, row));
            }
            row -= height;
        }
        None
    }
}

/// Geometry that is only known while drawing, written by the draw that
/// knows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RowMaps {
    /// The settings list.
    pub settings: ListRows,
}

/// A clickable part of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    /// The main panel's interactive area (see [`FrameLayout::panel_inner`]).
    MainPanel,
    /// The settings panel.
    Settings,
    /// The inline lyrics strip, which is display-only and blocks the library
    /// beneath it.
    InlineLyrics,
    /// The sidebar column, under its components.
    SidebarColumn,
    /// Sidebar component `i`, in the column or as a full panel.
    SidebarComponent(usize),
    /// The boundary between sidebar components `i` and `i + 1`.
    SidebarBoundary(usize),
    /// The border between the sidebar column and the main panel.
    SidebarBorder,
    /// The settings panel's right border.
    SettingsBorder,
    Scrub,
    Volume,
    AlbumArt,
    TrackHeart,
    AlbumHeart,
    TrackInfo,
    AlbumInfo,
    Transport(TransportButton),
    PlaybackModeLabel,
    /// A help bar entry.
    HelpItem(Action),
    /// Anywhere outside the open playback mode dropdown.
    DismissDropdown,
    /// The dropdown row for the `i`th playback mode.
    DropdownItem(usize),
    /// Anywhere outside the album art overlay.
    DismissOverlay,
    Overlay,
    OverlayClose,
    /// Anywhere outside the quit dialog.
    DismissQuit,
    QuitDialog,
}

impl Target {
    /// Whether the target belongs to a modal layer, which owns the cursor:
    /// nothing beneath it is hovered or scrolled.
    pub fn is_modal(self) -> bool {
        matches!(
            self,
            Target::DismissDropdown
                | Target::DropdownItem(_)
                | Target::DismissOverlay
                | Target::Overlay
                | Target::OverlayClose
                | Target::DismissQuit
                | Target::QuitDialog
        )
    }
}

/// The geometry of one frame. See the module documentation.
#[derive(Debug, Clone, Default)]
pub(crate) struct FrameLayout {
    pub size: Rect,
    /// The terminal's cell geometry, measured for this frame.
    pub cells: CellMetrics,
    pub main: MainLayout,
    pub content: MainContent,
    /// The main panel's outer rect.
    pub panel: Rect,
    /// The main panel's interactive area: inside the frame of a framed
    /// library, else the whole panel.
    pub panel_inner: Rect,
    /// The view the main panel shows, if it shows one, and the area the
    /// view is drawn into: the library, the search results, the queue, or
    /// the logs.
    pub main_view: Option<(ViewId, Rect)>,
    pub sidebar: Option<SidebarColumn>,
    /// The sidebar components where they are shown (in the sidebar column,
    /// or as the main panel).
    pub sidebar_components: SmallVec<[SidebarSlot; 4]>,
    pub settings: Option<SettingsColumn>,
    pub inline_lyrics: Option<Rect>,
    /// The now-playing bar, while a track is playing and the library has
    /// loaded.
    pub now_playing: Option<NowPlayingLayout>,
    /// The scrub bar row, once the library has loaded.
    pub scrub: Option<ScrubLayout>,
    /// The playback mode dropdown, when open.
    pub dropdown: Option<Dropdown>,
    /// The album art overlay, when open.
    pub overlay: Option<Rect>,
    /// The quit dialog, when open.
    pub quit_dialog: Option<Rect>,
    pub help_bar: HelpBar,
    pub rows: RowMaps,
    /// The clickable regions, bottom to top.
    regions: Vec<(Rect, Target)>,
}

impl FrameLayout {
    /// Plans the frame for the app's current state in a terminal of `size`.
    pub fn compute(app: &App, size: Rect, cells: CellMetrics) -> Self {
        let main = layout::split_main(size);
        let is_loading = !app.logic.has_loaded_all_tracks();
        let focus = app.focus();
        let sidebar_settings = app.config.sidebar();
        let empty_sidebar = sidebar_settings.components().is_empty();

        let split = if sidebar_settings.enabled && !is_loading {
            layout::split_content_with_sidebar(
                main.content,
                sidebar_settings.position,
                app.config.layout().sidebar_width,
            )
        } else {
            ContentLayout {
                main: main.content,
                sidebar: None,
                border: None,
            }
        };
        let sidebar = split
            .sidebar
            .zip(split.border)
            .map(|(area, border)| SidebarColumn {
                area,
                border,
                position: sidebar_settings.position,
                content: main.content,
                empty: empty_sidebar,
            });

        let settings = (focus == FocusedPanel::Settings).then(|| SettingsColumn {
            rect: Rect {
                width: layout::settings_width(
                    split.main.width,
                    app.config.layout().settings_sidebar_width,
                ),
                ..split.main
            },
            column: split.main,
        });
        let mut panel = match settings {
            Some(settings) => Rect {
                x: settings.rect.right(),
                width: split.main.width - settings.rect.width,
                ..split.main
            },
            None => split.main,
        };

        let framed = sidebar.is_some();
        let content = match focus {
            FocusedPanel::Library => MainContent::Library { framed },
            FocusedPanel::Settings => MainContent::LibraryPreview { framed },
            FocusedPanel::Sidebar if framed => MainContent::Library { framed },
            FocusedPanel::Sidebar if empty_sidebar => MainContent::EmptySidebar,
            FocusedPanel::Sidebar => MainContent::Sidebar,
            FocusedPanel::Search => MainContent::Search,
            FocusedPanel::Queue => MainContent::Queue,
            FocusedPanel::Logs => MainContent::Logs,
        };
        let content = match content {
            MainContent::Library { .. } | MainContent::EmptySidebar if is_loading => {
                MainContent::Loading
            }
            content => content,
        };

        // Inline lyrics cut into the bottom of the library, not over it.
        let mut inline_lyrics = None;
        if !is_loading
            && content.shows_library()
            && app.config.layout().show_inline_lyrics
            && app.lyrics.has_synced_lyrics()
        {
            let (rest, lyrics) = layout::split_inline_lyrics(panel);
            panel = rest;
            inline_lyrics = lyrics;
        }

        let panel_inner = match content {
            MainContent::Library { framed: true }
            | MainContent::LibraryPreview { framed: true } => Rect::new(
                panel.x + 1,
                panel.y + 1,
                panel.width.saturating_sub(2),
                panel.height.saturating_sub(2),
            ),
            _ => panel,
        };
        let main_view = match content {
            MainContent::Library { .. } | MainContent::EmptySidebar => {
                Some((ViewId::Library, panel_inner))
            }
            MainContent::Search => Some((ViewId::Search, search::results_rect(panel))),
            MainContent::Queue => Some((ViewId::Queue, Block::bordered().inner(panel))),
            MainContent::Logs => Some((ViewId::Logs, Block::bordered().inner(panel))),
            // The preview beside settings is display-only, the loading
            // screen hides the library, and the sidebar panel's components
            // are views of their own.
            MainContent::LibraryPreview { .. } | MainContent::Loading | MainContent::Sidebar => {
                None
            }
        };

        let components_area = match (sidebar, content) {
            (Some(column), _) => Some(column.area),
            (None, MainContent::Sidebar) => Some(panel),
            (None, _) => None,
        };
        let sidebar_components = components_area
            .map(|area| {
                sidebar_settings
                    .components()
                    .iter()
                    .zip(sidebar::sidebar_layout(area, sidebar_settings.heights()))
                    .map(|(&component, rect)| SidebarSlot {
                        component,
                        rect,
                        inner: Block::bordered().inner(rect),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let is_playing = app.logic.get_playback_state() == PlaybackState::Playing;
        let bar = NowPlayingLayout::new(main.now_playing, ArtColumn::thumbnail(cells), is_playing);
        let now_playing =
            (!is_loading && app.logic.get_track_display_details().is_some()).then_some(bar);
        let scrub = (!is_loading).then(|| ScrubLayout::new(app, main.scrub_bar));

        let dropdown = app.playback_mode_dropdown.then_some(bar.dropdown);
        let overlay = app.album_art_overlay.as_ref().map(|overlay| {
            let aspect_ratio = app
                .cover_art_cache
                .aspect_ratio(Some(&overlay.cover_art_id));
            layout::overlay_rect(main.content, aspect_ratio, cells)
        });
        let quit_dialog = app.quit_confirming.then(|| super::quit_dialog_rect(size));

        let mut frame = Self {
            size,
            cells,
            main,
            content,
            panel,
            panel_inner,
            main_view,
            sidebar,
            sidebar_components,
            settings,
            inline_lyrics,
            now_playing,
            scrub,
            dropdown,
            overlay,
            quit_dialog,
            help_bar: help_bar::build(app, main.help_bar),
            rows: RowMaps::default(),
            regions: Vec::new(),
        };
        frame.regions = frame.regions();
        frame
    }

    /// The clickable regions, bottom to top.
    fn regions(&self) -> Vec<(Rect, Target)> {
        let mut regions = vec![(self.panel_inner, Target::MainPanel)];
        if let Some(settings) = self.settings {
            regions.push((settings.rect, Target::Settings));
        }
        if let Some(inline) = self.inline_lyrics {
            regions.push((inline, Target::InlineLyrics));
        }
        if let Some(column) = self.sidebar {
            regions.push((column.area, Target::SidebarColumn));
        }
        for (i, slot) in self.sidebar_components.iter().enumerate() {
            regions.push((slot.rect, Target::SidebarComponent(i)));
        }
        if let Some(column) = self.sidebar {
            // The boundary below component `i` is the top row of component
            // `i + 1`, with a row of tolerance above it to make it easier to
            // grab.
            for (i, slot) in self.sidebar_components.iter().enumerate().skip(1) {
                let band = Rect::new(
                    column.area.x,
                    slot.rect.y.saturating_sub(1),
                    column.area.width,
                    2,
                );
                regions.push((
                    band.intersection(column.area),
                    Target::SidebarBoundary(i - 1),
                ));
            }
        }
        if let Some(settings) = self.settings {
            // The drag band is the drawn border plus the column right of it.
            let border = Rect {
                x: settings.rect.right().saturating_sub(1),
                width: 2,
                ..settings.rect
            };
            regions.push((border.intersection(settings.column), Target::SettingsBorder));
        }
        if let Some(column) = self.sidebar {
            // The tolerance extends into the sidebar, away from the library's
            // scrollbar.
            let tolerance = SIDEBAR_DRAG_TOLERANCE;
            let band = match column.position {
                SidebarPosition::Right => Rect {
                    width: column.border.width + tolerance,
                    ..column.border
                },
                SidebarPosition::Left => Rect {
                    x: column.border.x.saturating_sub(tolerance),
                    width: column.border.width + tolerance,
                    ..column.border
                },
            };
            regions.push((band.intersection(column.content), Target::SidebarBorder));
        }
        if let Some(scrub) = self.scrub {
            regions.push((scrub.bar, Target::Scrub));
            regions.push((scrub.volume, Target::Volume));
        }
        if let Some(np) = self.now_playing {
            regions.push((np.album_art, Target::AlbumArt));
            regions.push((np.track_row, Target::TrackInfo));
            regions.push((np.album_row, Target::AlbumInfo));
            regions.push((NowPlayingLayout::heart(np.track_row), Target::TrackHeart));
            regions.push((NowPlayingLayout::heart(np.album_row), Target::AlbumHeart));
            for (rect, button) in np.buttons {
                regions.push((rect, Target::Transport(button)));
            }
            regions.push((np.mode_label, Target::PlaybackModeLabel));
        }
        for &(rect, action) in &self.help_bar.items {
            regions.push((
                rect.intersection(self.main.help_bar),
                Target::HelpItem(action),
            ));
        }

        if let Some(dropdown) = self.dropdown {
            regions.push((self.size, Target::DismissDropdown));
            for (i, row) in dropdown.rows() {
                regions.push((row, Target::DropdownItem(i)));
            }
        }
        if let Some(rect) = self.overlay {
            regions.push((self.size, Target::DismissOverlay));
            regions.push((rect, Target::Overlay));
            regions.push((album_art_overlay::close_button(rect), Target::OverlayClose));
        }
        if let Some(rect) = self.quit_dialog {
            regions.push((self.size, Target::DismissQuit));
            regions.push((rect, Target::QuitDialog));
        }
        regions
    }

    /// The topmost region containing `(x, y)`, if any.
    pub fn hit(&self, x: u16, y: u16) -> Option<Target> {
        let position = Position::new(x, y);
        self.regions
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(position))
            .map(|(_, target)| *target)
    }

    /// The area view `id` was drawn into, if it is on screen.
    pub fn view_area(&self, id: ViewId) -> Option<Rect> {
        match id {
            ViewId::Component(component) => self.sidebar_slot(component).map(|slot| slot.inner),
            _ => self
                .main_view
                .filter(|(main, _)| *main == id)
                .map(|(_, area)| area),
        }
    }

    /// Where sidebar component `component` is shown, if it is.
    pub fn sidebar_slot(&self, component: SidebarComponent) -> Option<SidebarSlot> {
        self.sidebar_components
            .iter()
            .find(|slot| slot.component == component)
            .copied()
    }
}

#[cfg(test)]
mod tests {
    use blackbird_core as bc;

    use super::*;
    use crate::{
        test_support::test_app,
        ui::{album_art_overlay::AlbumArtOverlay, layout::INLINE_LYRICS_HEIGHT},
    };

    const SIZE: Rect = Rect::new(0, 0, 120, 30);

    /// Loads synced lyrics for `track_id`, so inline lyrics can show.
    fn inject_synced_lyrics(app: &mut App, track_id: &str) {
        let track_id = bc::blackbird_state::TrackId(track_id.into());
        let _ = app.lyrics.on_track_started(&track_id, true);
        app.lyrics.on_lyrics_loaded(&bc::LyricsData {
            track_id,
            lyrics: Some(bc::Lyrics {
                synced: true,
                lines: vec![bc::LyricLine {
                    start: Some(std::time::Duration::ZERO),
                    text: "First line".to_string(),
                }],
            }),
        });
    }

    fn center(rect: Rect) -> (u16, u16) {
        (rect.x + rect.width / 2, rect.y + rect.height / 2)
    }

    #[test]
    fn settings_panel_shrinks_the_library_preview() {
        let mut app = test_app();
        app.set_focus(FocusedPanel::Settings);
        let layout = FrameLayout::compute(&app, SIZE, CellMetrics::default());
        let settings = layout.settings.expect("settings should be open").rect;
        assert_eq!(settings.width, 40);
        assert_eq!(settings.x, 0);
        assert_eq!(settings.right(), layout.panel.x);
        assert_eq!(layout.panel.width, layout.main.content.width - 40);
        assert_eq!(
            layout.content,
            MainContent::LibraryPreview { framed: false }
        );
        assert_eq!(layout.panel_inner, layout.panel);
    }

    #[test]
    fn settings_and_a_left_sidebar_compose() {
        let mut app = test_app();
        app.config.sidebar_mut().enabled = true;
        app.config.sidebar_mut().position = SidebarPosition::Left;
        app.set_focus(FocusedPanel::Settings);
        let layout = FrameLayout::compute(&app, Rect::new(0, 0, 160, 30), CellMetrics::default());
        let column = layout.sidebar.expect("sidebar should be shown");
        let settings = layout.settings.expect("settings should be open").rect;
        // [sidebar][border][settings][preview].
        assert_eq!(column.area.x, 0);
        assert_eq!(column.border.x, column.area.right());
        assert_eq!(settings.x, column.border.right());
        assert_eq!(layout.panel.x, settings.right());
        assert_eq!(layout.content, MainContent::LibraryPreview { framed: true });
    }

    #[test]
    fn inline_lyrics_cut_into_the_library_and_block_it() {
        let mut app = test_app();
        app.config.layout_mut().show_inline_lyrics = true;
        inject_synced_lyrics(&mut app, "t1");
        let layout = FrameLayout::compute(&app, SIZE, CellMetrics::default());
        let inline = layout.inline_lyrics.expect("inline lyrics should show");
        assert_eq!(inline.height, INLINE_LYRICS_HEIGHT);
        assert_eq!(inline.y, layout.panel.bottom());
        assert_eq!(
            layout.hit(inline.x + 1, inline.y + 1),
            Some(Target::InlineLyrics)
        );

        // Only beside the library: not over search.
        app.set_focus(FocusedPanel::Search);
        assert_eq!(
            FrameLayout::compute(&app, SIZE, CellMetrics::default()).inline_lyrics,
            None
        );

        // Not without synced lyrics.
        let mut app = test_app();
        app.config.layout_mut().show_inline_lyrics = true;
        assert_eq!(
            FrameLayout::compute(&app, SIZE, CellMetrics::default()).inline_lyrics,
            None
        );
    }

    #[test]
    fn the_quit_dialog_owns_every_click() {
        let mut app = test_app();
        let layout = FrameLayout::compute(&app, SIZE, CellMetrics::default());
        let (x, y) = center(layout.panel_inner);
        assert_eq!(layout.hit(x, y), Some(Target::MainPanel));

        app.quit_confirming = true;
        let layout = FrameLayout::compute(&app, SIZE, CellMetrics::default());
        let dialog = layout.quit_dialog.expect("quit dialog should be open");
        assert_eq!(layout.hit(dialog.x, dialog.y), Some(Target::QuitDialog));
        // The panel, the scrub bar, and the help bar beneath it are covered.
        for (x, y) in [
            (x, layout.panel_inner.y),
            (2, layout.main.scrub_bar.y),
            (2, layout.main.help_bar.y),
        ] {
            assert_eq!(layout.hit(x, y), Some(Target::DismissQuit));
        }
    }

    #[test]
    fn the_overlay_and_dropdown_cover_the_screen() {
        let mut app = test_app();
        app.album_art_overlay = Some(AlbumArtOverlay::new(
            bc::blackbird_state::CoverArtId("art".into()),
            "artist",
            "album",
        ));
        let layout = FrameLayout::compute(&app, SIZE, CellMetrics::default());
        let overlay = layout.overlay.expect("overlay should be open");
        assert_eq!(
            layout.hit(overlay.x + 1, overlay.y + 1),
            Some(Target::Overlay)
        );
        let close = album_art_overlay::close_button(overlay);
        assert_eq!(layout.hit(close.x, close.y), Some(Target::OverlayClose));
        assert_eq!(
            layout.hit(0, layout.main.help_bar.y),
            Some(Target::DismissOverlay)
        );

        let mut app = test_app();
        app.playback_mode_dropdown = true;
        let layout = FrameLayout::compute(&app, SIZE, CellMetrics::default());
        let dropdown = layout.dropdown.expect("dropdown should be open").rect;
        assert_eq!(
            layout.hit(dropdown.x + 1, dropdown.y + 2),
            Some(Target::DropdownItem(1))
        );
        // Its border and everything outside it dismiss it.
        assert_eq!(
            layout.hit(dropdown.x, dropdown.y),
            Some(Target::DismissDropdown)
        );
        let (x, y) = center(layout.panel_inner);
        assert_eq!(layout.hit(x, y), Some(Target::DismissDropdown));
    }

    #[test]
    fn nothing_hidden_by_the_loading_screen_is_clickable() {
        let mut app = test_app();
        app.config.sidebar_mut().enabled = true;
        app.logic.set_has_loaded_all_tracks(false);
        let layout = FrameLayout::compute(&app, SIZE, CellMetrics::default());
        assert_eq!(layout.content, MainContent::Loading);
        assert_eq!(layout.sidebar, None);
        assert_eq!(layout.scrub, None);
        assert_eq!(layout.now_playing, None);
        for x in [0, SIZE.width / 2, SIZE.width - 1] {
            for y in [layout.main.now_playing.y, layout.main.scrub_bar.y] {
                assert_eq!(layout.hit(x, y), None);
            }
        }
    }

    #[test]
    fn an_empty_sidebar_panel_shows_an_interactive_library() {
        let mut app = test_app();
        app.config.sidebar_mut().set_components(Vec::new());
        app.set_focus(FocusedPanel::Sidebar);
        let layout = FrameLayout::compute(&app, SIZE, CellMetrics::default());
        assert_eq!(layout.content, MainContent::EmptySidebar);
        let (x, y) = center(layout.panel_inner);
        assert_eq!(layout.hit(x, y), Some(Target::MainPanel));
    }

    #[test]
    fn sidebar_components_and_boundaries_are_targets() {
        let mut app = test_app();
        app.config.sidebar_mut().enabled = true;
        app.config.sidebar_mut().position = SidebarPosition::Right;
        app.config
            .sidebar_mut()
            .set_components(vec![SidebarComponent::Lyrics, SidebarComponent::Queue]);
        let layout = FrameLayout::compute(&app, SIZE, CellMetrics::default());
        let column = layout.sidebar.expect("sidebar should be shown");
        let second = layout.sidebar_components[1].rect;
        let x = column.area.x + column.area.width / 2;
        assert_eq!(layout.hit(x, second.y), Some(Target::SidebarBoundary(0)));
        assert_eq!(
            layout.hit(x, second.y - 1),
            Some(Target::SidebarBoundary(0))
        );
        assert_eq!(
            layout.hit(x, second.y + 2),
            Some(Target::SidebarComponent(1))
        );
        assert_eq!(
            layout.hit(x, column.area.y + 2),
            Some(Target::SidebarComponent(0))
        );
        assert_eq!(
            layout.hit(column.border.x, column.area.y + 2),
            Some(Target::SidebarBorder)
        );
        assert_eq!(layout.content, MainContent::Library { framed: true });
        // The library's frame is not part of its interactive area.
        assert_eq!(layout.hit(layout.panel.x, layout.panel.y), None);
    }

    #[test]
    fn list_rows_map_multi_line_items() {
        let rows = ListRows {
            area: Rect::new(0, 10, 20, 6),
            first: 1,
            heights: vec![1, 1, 3, 1, 1],
        };
        assert_eq!(rows.item_at(9), None);
        assert_eq!(rows.item_at(10), Some((1, 0)));
        assert_eq!(rows.item_at(11), Some((2, 0)));
        assert_eq!(rows.item_at(13), Some((2, 2)));
        assert_eq!(rows.item_at(14), Some((3, 0)));
        assert_eq!(rows.item_at(15), Some((4, 0)));
        assert_eq!(rows.item_at(16), None);
    }
}

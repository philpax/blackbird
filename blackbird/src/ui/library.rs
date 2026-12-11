use std::{collections::HashMap, path::Path, sync::Arc};

use blackbird_client_shared::{
    config::{AlbumArtStyle, Layout},
    cover_art_cache::Resolution,
    style::HeartState,
};
use blackbird_core::{
    self as bc, SortOrder,
    blackbird_state::{AlbumId, CoverArtId, TrackId},
};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{List, ListItem, ListState, Paragraph},
};
use ratatui_image::sliced::{SignedPosition, SlicedImage, SlicedProtocol};
use smallvec::SmallVec;
use unicode_width::UnicodeWidthStr;

use crate::{
    app::{App, StarTarget},
    cover_art::{ArtColorGrid, CoverArtCache},
    input::Handled,
    keys::Action,
    ui::album_art_overlay::AlbumArtOverlay,
};

use super::{
    art::{Thumbnail, halfblock_row},
    flat_library::{BuildKey, FlatLibrary, LibraryEntry},
    heart_to_tui,
    palette::Palette,
    scroll::{DragKind, InertiaTick, Release, Scroller},
    track_line::{self, Segment, TrackLine},
};

/// Lines past the bottom of the screen whose entries are built too, so that
/// partly visible entries are drawn whole.
const VISIBLE_BUFFER_LINES: usize = 5;

/// What drawing a frame of the library knows beyond each entry: the
/// geometry, the colours, and what is selected, hovered, and playing.
struct EntryRenderContext<'a> {
    album_art_style: AlbumArtStyle,
    list_width: usize,
    /// Geometry of the large BelowAlbum art column, shared by the blank
    /// reservation spans, the half-block rendering, and the image overlay.
    large_art: super::layout::ArtColumn,
    palette: &'a Palette,
    playing_track_id: Option<&'a TrackId>,
    selected_index: usize,
    underline_index: Option<usize>,
    hovered_heart_index: Option<usize>,
    hovered_entry_index: Option<usize>,
    large_art_grids: &'a HashMap<CoverArtId, Arc<ArtColorGrid>>,
    /// When `true`, image protocols are available for the large art of
    /// visible groups: `render_library_entry` renders blank spaces in the
    /// art column instead of half-block art, reserving space for the
    /// `SlicedImage` widgets rendered on top afterward.
    has_image_protocol: bool,
}

/// Renders a single `LibraryEntry` at the given absolute index into its
/// styled lines. Callers wrap the result in a `ListItem`; the library view
/// may first clip lines that are scrolled above the viewport. Thumbnails
/// are drawn over the blank cells reserved for them afterwards.
fn render_library_entry<'a>(
    entry: &'a LibraryEntry,
    i: usize,
    ctx: &EntryRenderContext<'a>,
) -> Text<'a> {
    let colors = &ctx.palette.colors;
    let is_selected = i == ctx.selected_index;
    let is_heart_hovered = ctx.hovered_heart_index == Some(i) || ctx.hovered_entry_index == Some(i);
    match entry {
        LibraryEntry::GroupHeader {
            artist,
            album,
            year,
            created,
            duration,
            starred,
            ..
        } => {
            let (heart, heart_style) = heart_to_tui(
                HeartState::from_interaction(*starred, is_heart_hovered),
                colors.general.dim,
            );
            let year_str = year.map(|y| format!(" ({y})")).unwrap_or_default();
            let added_str = created
                .as_ref()
                .and_then(|c| c.get(..10))
                .map(|d| format!(" +{d}"))
                .unwrap_or_default();

            // A LeftOfAlbum header leaves the thumbnail's column blank for
            // the thumbnail drawn over it.
            let lead_width = match ctx.album_art_style {
                AlbumArtStyle::LeftOfAlbum => {
                    super::layout::ArtColumn::thumbnail().total_width() as usize
                }
                AlbumArtStyle::BelowAlbum => 1,
            };
            let lead = || Span::raw(" ".repeat(lead_width));
            let line1 = Line::from(vec![
                lead(),
                Span::styled(artist, Style::default().fg(Palette::artist(artist, false))),
            ]);

            let left_content_width =
                lead_width + album.width() + year_str.width() + added_str.width();
            let right_content = format!(" {} ", track_line::duration(*duration));
            let right_width = right_content.width() + 1;
            let padding_needed = ctx
                .list_width
                .saturating_sub(left_content_width + right_width);

            let year_style = Style::default().fg(colors.library.album_year);
            let mut line2_spans = vec![
                lead(),
                Span::styled(album, Style::default().fg(colors.library.album)),
                Span::styled(year_str, year_style),
                Span::styled(added_str, year_style),
                Span::raw(" ".repeat(padding_needed)),
                Span::styled(
                    right_content,
                    Style::default().fg(colors.library.album_length),
                ),
                Span::styled(heart, heart_style),
            ];
            if ctx.underline_index == Some(i) {
                underline(&mut line2_spans[1..]);
            }
            Text::from(vec![line1, Line::from(line2_spans)])
        }
        LibraryEntry::Track {
            id,
            title,
            artist,
            album_artist,
            track_number,
            disc_number,
            duration,
            starred,
            play_count,
            cover_art_id,
            track_index_in_group,
        } => {
            let is_playing = ctx.playing_track_id == Some(id);
            let (heart, heart_style) = heart_to_tui(
                HeartState::from_interaction(*starred, is_heart_hovered),
                colors.general.dim,
            );
            let playing_style = Style::default()
                .fg(colors.library.track_name_playing)
                .add_modifier(Modifier::BOLD);
            let title_style = if is_playing {
                playing_style
            } else if is_selected {
                Style::default().fg(colors.library.track_name_hovered)
            } else {
                Style::default().fg(colors.library.track_name)
            };

            // The lead: the indent (or the large art's row), the track
            // number, and the playing indicator.
            let mut lead: Vec<Span<'_>> = Vec::new();
            match ctx.album_art_style {
                AlbumArtStyle::LeftOfAlbum => {
                    lead.push(Span::raw(" ".repeat(super::layout::TRACK_INDENT)));
                }
                AlbumArtStyle::BelowAlbum => {
                    if *track_index_in_group < ctx.large_art.rows as usize {
                        large_art_row_spans(
                            &mut lead,
                            ctx,
                            cover_art_id.as_ref(),
                            *track_index_in_group,
                        );
                    } else {
                        lead.push(Span::raw(" ".repeat(ctx.large_art.total_width() as usize)));
                    }
                }
            }
            let underline_start = lead.len();
            let track_str = match disc_number {
                Some(disc) => format!("{disc}.{}", track_number.unwrap_or(0)),
                None => format!("{}", track_number.unwrap_or(0)),
            };
            lead.push(Span::styled(
                format!("{track_str:>5} "),
                Style::default().fg(colors.library.track_number),
            ));
            if is_playing {
                lead.push(Span::styled("\u{25B6} ", playing_style));
            }

            // The title is never dropped; the play count and then the track
            // artist (right-aligned, and only if it isn't the album's) give
            // way first.
            let mut segments = SmallVec::new();
            segments.push(Segment::kept(1, 0, title.clone(), title_style));
            if let Some(play_count) = play_count {
                segments.push(Segment::droppable(
                    2,
                    1,
                    play_count.to_string(),
                    Style::default().fg(colors.library.track_number),
                ));
            }
            if let Some(track_artist) = artist
                && track_artist != album_artist
            {
                segments.push(Segment {
                    flex_before: true,
                    ..Segment::droppable(
                        3,
                        1,
                        track_artist.clone(),
                        Style::default().fg(Palette::artist(track_artist, false)),
                    )
                });
            }

            let line = TrackLine {
                lead,
                segments,
                trail: vec![
                    Span::raw(" "),
                    Span::styled(
                        duration.map(track_line::duration).unwrap_or_default(),
                        Style::default().fg(colors.library.track_length),
                    ),
                    Span::raw(" "),
                    Span::styled(heart, heart_style),
                ],
            };
            let mut spans = line.into_spans(ctx.list_width);
            if ctx.underline_index == Some(i) {
                underline(&mut spans[underline_start..]);
            }
            Text::from(Line::from(spans))
        }
        LibraryEntry::GroupSpacer {
            cover_art_id,
            art_row_index,
            ..
        } => {
            let mut spans: Vec<Span<'_>> = Vec::new();

            if *art_row_index < ctx.large_art.rows as usize {
                large_art_row_spans(&mut spans, ctx, cover_art_id.as_ref(), *art_row_index);
            } else {
                spans.push(Span::raw(" ".repeat(ctx.large_art.total_width() as usize)));
            }

            Text::from(Line::from(spans))
        }
        LibraryEntry::AlbumGap => Text::from(Line::from("")),
    }
}

/// Underlines `spans`, as for the entry under the cursor.
fn underline(spans: &mut [Span]) {
    for span in spans {
        span.style = span.style.add_modifier(Modifier::UNDERLINED);
    }
}

/// The visible-entry window and target area shared by the image overlay
/// render passes drawn on top of the library `List`.
struct OverlayWindow<'a> {
    flat: &'a FlatLibrary,
    /// Index of the first visible entry.
    item_offset: usize,
    /// One past the index of the last visible entry.
    item_end: usize,
    /// The absolute line offset rendered at the top row of `inner`. The
    /// list clips the first item's lines above the scroll offset, so this
    /// is the scroll offset itself.
    origin: i32,
    /// The list area the overlays are clipped to.
    inner: Rect,
}

/// Pushes one terminal row of the large BelowAlbum art column (margins
/// included) onto `spans`.
///
/// When an image protocol is available, the art cells are blank — reserving
/// the exact cells the `SlicedImage` widget is drawn over afterwards (both
/// derive their geometry from [`EntryRenderContext::large_art`]). Otherwise
/// the row is rendered as half-block characters from the color grid.
fn large_art_row_spans<'a>(
    spans: &mut Vec<Span<'a>>,
    ctx: &EntryRenderContext<'a>,
    cover_art_id: Option<&CoverArtId>,
    term_row: usize,
) {
    let art = &ctx.large_art;
    spans.push(Span::raw(" ".repeat(art.left_margin as usize)));

    if ctx.has_image_protocol {
        // Reserve blank cells for the SlicedImage overlay.
        spans.push(Span::raw(" ".repeat(art.cols as usize)));
    } else if let Some(grid) = cover_art_id.and_then(|id| ctx.large_art_grids.get(id)) {
        spans.extend(halfblock_row(
            grid,
            term_row,
            art.cols as usize,
            ctx.palette.colors.general.background,
        ));
    } else {
        spans.push(Span::raw(" ".repeat(art.cols as usize)));
    }

    spans.push(Span::raw(" ".repeat(art.right_margin as usize)));
}

/// Returns the width of the scroll indicator based on sort order.
/// Alphabetical uses single letters (1 char), year-based modes use full years (4 chars).
/// Modes without labels still need 1 column for the scrollbar track.
fn scroll_indicator_width(sort_order: SortOrder) -> usize {
    match sort_order {
        SortOrder::Alphabetical | SortOrder::MostPlayed => 1,
        SortOrder::NewestFirst | SortOrder::RecentlyAdded => 4,
    }
}

/// The library view's state: the flat library, the selection, and the
/// viewport.
pub struct LibraryState {
    /// The selected entry, which is a track whenever the library has one.
    selected_index: usize,
    viewport: Scroller,
    /// The entry under the cursor during a content drag, which is
    /// underlined.
    drag_selected: Option<usize>,
    /// Whether the selection is to be centred once the viewport's height is
    /// known, as when a track was selected before the library was first
    /// drawn.
    center_pending: bool,
    flat: FlatLibrary,
}

impl LibraryState {
    pub fn new() -> Self {
        Self {
            selected_index: 0,
            viewport: Scroller::new(),
            drag_selected: None,
            center_pending: false,
            flat: FlatLibrary::default(),
        }
    }

    /// Returns the track ID of the currently selected entry, if it is a track.
    pub fn selected_track_id(&self) -> Option<&TrackId> {
        self.flat.get(self.selected_index)?.track_id()
    }

    /// Rebuilds the flat library if the library, the layout settings, or the
    /// sort order changed since it was built, keeping the selected track on
    /// the same screen row. Returns whether it was rebuilt.
    pub fn refresh(&mut self, logic: &bc::Logic, layout: &Layout) -> bool {
        let key = BuildKey::of(logic, layout);
        if self.flat.is_current(key) {
            return false;
        }
        self.rebuild_keeping_selection(FlatLibrary::build(logic, key));
        true
    }

    /// Replaces the flat library with `flat`, keeping the selected track on
    /// the same screen row if it still exists. Selection is otherwise by
    /// index, which would silently land on a different track once entries
    /// move. Without a track to keep, the first track is selected.
    fn rebuild_keeping_selection(&mut self, flat: FlatLibrary) {
        /// How many tracks around the selection to try as anchors if the
        /// selected track itself was removed.
        const MAX_ANCHORS: usize = 64;

        // The selected track, then its neighbours, nearest first (alternating
        // after and before), so that removing the selected track moves the
        // selection to the nearest survivor. If the selection isn't on a
        // track, this starts from the tracks around it.
        let anchors: Vec<TrackId> = {
            let entries = self.flat.entries();
            let selected = self.selected_index.min(entries.len());
            let mut anchors = Vec::with_capacity(MAX_ANCHORS);
            let after_start = match entries.get(selected).and_then(LibraryEntry::track_id) {
                Some(track_id) => {
                    anchors.push(track_id.clone());
                    selected + 1
                }
                None => selected,
            };
            let mut after = entries[after_start.min(entries.len())..]
                .iter()
                .filter_map(LibraryEntry::track_id);
            let mut before = entries[..selected]
                .iter()
                .rev()
                .filter_map(LibraryEntry::track_id);
            while anchors.len() < MAX_ANCHORS {
                let (next_after, next_before) = (after.next(), before.next());
                if next_after.is_none() && next_before.is_none() {
                    break;
                }
                anchors.extend(next_after.into_iter().chain(next_before).cloned());
            }
            anchors
        };
        let row = self.flat.line_of(self.selected_index) as isize - self.viewport.line() as isize;

        self.flat = flat;
        self.drag_selected = None;

        match anchors
            .iter()
            .find_map(|anchor| self.flat.find_track(anchor))
        {
            Some(index) => {
                self.selected_index = index;
                let line = (self.flat.line_of(index) as isize - row).max(0) as usize;
                self.viewport.set_line(line, self.flat.total_lines());
            }
            None => {
                self.selected_index = self.flat.track_at_or_after(0).unwrap_or(0);
                self.center_on_selection();
            }
        }
    }

    /// Centres the viewport on the selection, or once the viewport has a
    /// height if it has none yet.
    fn center_on_selection(&mut self) {
        if self.viewport.visible_height() == 0 {
            self.center_pending = true;
            return;
        }
        self.center_pending = false;
        let half_height = (self.viewport.visible_height() / 2).saturating_sub(1);
        let line = self.flat.line_of(self.selected_index);
        self.viewport
            .set_line(line.saturating_sub(half_height), self.flat.total_lines());
    }

    /// Centres the viewport on the selection only if the selection is off
    /// screen, avoiding jarring snaps during keyboard navigation.
    fn reveal_selection(&mut self) {
        if !self.is_index_visible(self.selected_index) {
            self.center_on_selection();
        }
    }

    /// Whether any line of entry `index` is on screen.
    fn is_index_visible(&self, index: usize) -> bool {
        let start = self.flat.line_of(index);
        let end = self.flat.line_of(index + 1);
        let top = self.viewport.line();
        end > top && start < top + self.viewport.visible_height()
    }

    /// Selects entry `index`, bringing it on screen.
    fn select(&mut self, index: usize) {
        self.selected_index = index;
        self.reveal_selection();
    }

    /// Selects `track_id` and brings it on screen. Returns whether the track
    /// is in the library.
    pub fn select_track(&mut self, track_id: &TrackId) -> bool {
        let Some(index) = self.flat.find_track(track_id) else {
            return false;
        };
        self.select(index);
        true
    }

    /// Selects and centres the first track of `album_id`.
    pub fn select_album(&mut self, album_id: &AlbumId) {
        if let Some(index) = self.flat.first_track_of_album(album_id) {
            self.selected_index = index;
            self.center_on_selection();
        }
    }

    /// Selects the track at the middle of the screen, as after the viewport
    /// moved under the mouse.
    fn snap_cursor_to_viewport_center(&mut self) {
        let center = self.viewport.line() + self.viewport.visible_height() / 2;
        if let Some(index) = self
            .flat
            .entry_at_line(center)
            .and_then(|(index, _)| self.flat.track_for(index))
        {
            self.selected_index = index;
        }
    }

    /// Advances a fling by a tick. Returns `true` if the view moved. When
    /// the fling stops, the selection snaps to the middle of the screen.
    pub fn tick_inertia(&mut self) -> bool {
        match self.viewport.tick_inertia(self.flat.total_lines()) {
            InertiaTick::Moved => true,
            InertiaTick::Stopped => {
                self.snap_cursor_to_viewport_center();
                false
            }
            InertiaTick::Tickless | InertiaTick::Inactive => false,
        }
    }

    /// Whether a fling is in progress.
    pub fn inertia_active(&self) -> bool {
        self.viewport.inertia_active()
    }

    /// Stops whatever the viewport is doing by itself, as the user takes
    /// over: a pending centre is dropped, and a fling stops, snapping the
    /// selection to the middle of the screen.
    fn interrupt(&mut self) {
        self.center_pending = false;
        if self.viewport.cancel_inertia() {
            self.snap_cursor_to_viewport_center();
        }
    }
}

#[cfg(test)]
impl LibraryState {
    pub(crate) fn flat(&self) -> &FlatLibrary {
        &self.flat
    }

    pub(crate) fn line(&self) -> usize {
        self.viewport.line()
    }

    pub(crate) fn set_line(&mut self, line: usize) {
        self.interrupt();
        self.viewport.set_line(line, self.flat.total_lines());
    }
}

/// Draws a centered error message when the server connection fails,
/// directing the user to the settings panel or config file.
fn draw_connection_error(
    frame: &mut Frame,
    palette: &Palette,
    error: &str,
    config_path: &Path,
    area: Rect,
) {
    let accent = palette.colors.library.track_name_playing;
    let dim = palette.colors.general.dim;
    let text_color = palette.colors.general.text;

    let config_path_str = config_path.display().to_string();

    let lines = vec![
        Line::from(Span::styled(
            "connection failed",
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            error.to_string(),
            Style::default().fg(text_color),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("Press ", Style::default().fg(dim)),
            Span::styled(
                "i",
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " to open settings and check your server configuration.",
                Style::default().fg(dim),
            ),
        ]),
        Line::from(Span::styled(
            format!("Config file: {config_path_str}"),
            Style::default().fg(dim),
        )),
    ];

    let text = Text::from(lines);
    let paragraph = Paragraph::new(text)
        .wrap(ratatui::widgets::Wrap { trim: false })
        .centered();
    frame.render_widget(paragraph, area);
}

/// Draws the library wrapped in a "Library" frame (used when the sidebar is
/// present, so the library matches the framed sidebar panels). `outer` is the
/// full area the frame covers; the content draws into its inner rect.
pub fn draw_in_frame(frame: &mut Frame, app: &mut App, outer: Rect) {
    let block = super::framed_block(" Library ", app.palette.colors.library.border);
    let inner = block.inner(outer);
    frame.render_widget(block, outer);
    draw(frame, app, inner);
}

pub fn draw(frame: &mut Frame, app: &mut App, inner: Rect) {
    if !app.logic.has_loaded_all_tracks() {
        // Check if the initial fetch failed (server unreachable, auth error, etc.).
        if let Some(error) = app.logic.library_load_error() {
            draw_connection_error(frame, &app.palette, &error, app.config_path(), inner);
            return;
        }

        let track_count = app.logic.library().track_count();
        // The loading screen animates, so it asks to be redrawn for as long as
        // it is on screen; nothing else changes during the initial fetch.
        app.request_render_animation(super::loading::FRAME_INTERVAL);
        let elapsed = app.elapsed();
        super::loading::draw(frame, elapsed, &app.palette, track_count, inner);
        return;
    }

    // The flat library is brought up to date before anything reads it, so a
    // change to the library or the layout shows in this frame.
    app.library.refresh(&app.logic, app.config.shared_layout());
    let album_art_style = app.config.shared_layout().album_art_style;

    if app.library.flat.is_empty() {
        frame.render_widget(super::dim_message("No tracks found", &app.palette), inner);
        return;
    }

    let total_lines = app.library.flat.total_lines();
    let indicator_width = scroll_indicator_width(app.logic.get_sort_order());
    let visible_height = inner.height as usize;
    let geo = super::layout::library_geometry(inner, total_lines, indicator_width);
    let list_width = geo.list_width;

    app.library.viewport.layout(visible_height, total_lines);
    if app.library.center_pending {
        app.library.center_on_selection();
    }
    let top_line = app.library.viewport.line();
    let item_offset = app.library.flat.first_on_screen(top_line);

    // Hover hit-testing (below) and clicks map rows through the line drawn
    // on the first row, which can be partway into the first entry.
    app.layout.rows.library_top_line = top_line;

    // Determine which entry's heart is being hovered (for hover color effect).
    let hovered_heart_index = compute_hovered_heart_index(app, inner);
    // Determine which track entry is being hovered anywhere on the row.
    let hovered_entry_index = compute_hovered_entry_index(app, inner);
    // During a content drag, keep the underline on the drag-selected row;
    // otherwise fall back to the normal hover detection.
    let underline_index = app.library.drag_selected.or(hovered_entry_index);
    let selected_index = app.library.selected_index;
    let playing_track_id = app.logic.get_playing_track_id();
    let playing_position = playing_track_id
        .as_ref()
        .and_then(|id| app.library.flat.track_position(id));

    let flat = &app.library.flat;
    let entries = flat.entries();

    // The entries on screen, plus a few partly visible ones below.
    let visible_item_end = flat
        .on_screen(top_line..top_line + visible_height + VISIBLE_BUFFER_LINES)
        .end
        .max(item_offset);

    // Demand art for one page of entries above and below the viewport at
    // `Nearby` priority, so scrolling doesn't flash placeholder art.
    let nearby =
        flat.on_screen(top_line.saturating_sub(visible_height)..top_line + 2 * visible_height);
    for entry in entries[nearby.start.min(item_offset)..item_offset]
        .iter()
        .chain(&entries[visible_item_end..nearby.end.max(visible_item_end)])
    {
        app.cover_art_cache.demand_nearby(entry.cover_art_id());
    }

    // Pre-compute large art grids for visible tracks and spacers (used in BelowAlbum mode).
    let large_art = super::layout::ArtColumn::large();
    let large_art_pixel_rows = large_art.rows as usize * 2;
    let mut large_art_grids: HashMap<CoverArtId, Arc<ArtColorGrid>> = HashMap::new();
    // Pre-fetch sliced protocols for visible groups (used in BelowAlbum mode).
    let mut sliced_protocols: HashMap<CoverArtId, Option<Arc<SlicedProtocol>>> = HashMap::new();
    let has_picker = app.cover_art_cache.has_picker();
    if album_art_style == AlbumArtStyle::BelowAlbum {
        for entry in &entries[item_offset..visible_item_end] {
            let id = match entry {
                LibraryEntry::Track {
                    cover_art_id: Some(id),
                    track_index_in_group,
                    ..
                } if *track_index_in_group < large_art.rows as usize => Some(id),
                LibraryEntry::GroupSpacer {
                    cover_art_id: Some(id),
                    ..
                } => Some(id),
                _ => None,
            };
            if let Some(id) = id {
                if !large_art_grids.contains_key(id) {
                    let (grid, _loading) = app.cover_art_cache.art_grid(
                        Some(id),
                        large_art.cols as usize,
                        large_art_pixel_rows,
                        Resolution::Library,
                    );
                    large_art_grids.insert(id.clone(), grid);
                }
                if has_picker && !sliced_protocols.contains_key(id) {
                    let proto = app
                        .cover_art_cache
                        .sliced_protocol(Some(id), large_art.size());
                    sliced_protocols.insert(id.clone(), proto);
                }
            }
        }
    }
    // When image protocols are available for the large art, the list rows
    // leave its column blank for the SlicedImage widgets rendered on top
    // afterward.
    let has_image_protocol =
        has_picker && album_art_style == AlbumArtStyle::BelowAlbum && !sliced_protocols.is_empty();

    // Build ListItems only for the visible range.
    let render_ctx = EntryRenderContext {
        album_art_style,
        list_width,
        large_art,
        palette: &app.palette,
        playing_track_id: playing_track_id.as_ref(),
        selected_index,
        underline_index,
        hovered_heart_index,
        hovered_entry_index,
        large_art_grids: &large_art_grids,
        has_image_protocol,
    };

    // The scroll offset may point into the middle of the first item (a
    // 2-line group header). The List can only render whole items, so clip
    // the lines above the viewport from the first item's text; scrolling
    // then moves with line precision instead of snapping per item, and
    // absolute-line positioning (image overlays, mouse mapping) lines up
    // with the rendered text.
    let partial_lines = top_line.saturating_sub(flat.line_of(item_offset));
    let items: Vec<ListItem> = entries[item_offset..visible_item_end]
        .iter()
        .enumerate()
        .map(|(vi, entry)| {
            let i = item_offset + vi;
            let mut text = render_library_entry(entry, i, &render_ctx);
            if vi == 0 && partial_lines > 0 {
                text.lines.drain(..partial_lines.min(text.lines.len()));
            }
            ListItem::new(text)
        })
        .collect();

    let list = List::new(items);

    // Render with offset 0 since we only built visible items starting from
    // item_offset. We intentionally don't set a selection — we handle
    // highlighting manually in item styles, and setting one would cause
    // ratatui to auto-scroll the offset to keep the selected item visible,
    // fighting our viewport positioning.
    let mut state = ListState::default();
    *state.offset_mut() = 0;

    frame.render_stateful_widget(list, inner, &mut state);

    // Art is drawn over the cells the rows left blank for it.
    let window = OverlayWindow {
        flat,
        item_offset,
        item_end: visible_item_end,
        origin: top_line as i32,
        inner,
    };
    match album_art_style {
        AlbumArtStyle::BelowAlbum if has_image_protocol => {
            render_below_album_images(frame, &window, large_art, &sliced_protocols);
        }
        AlbumArtStyle::BelowAlbum => {}
        AlbumArtStyle::LeftOfAlbum => render_left_of_album_thumbnails(
            frame,
            &window,
            &mut app.cover_art_cache,
            app.palette.colors.general.background,
        ),
    }

    // Render combined scrollbar + library indicator on the right column.
    let thumb = app.library.viewport.thumb_range(total_lines);
    let marker = thumb.and(playing_position).map(|position| {
        ((position * visible_height as f32) as u16).min(inner.height.saturating_sub(1))
    });
    let colors = &app.palette.colors;
    render_scrollbar_with_library_indicator(
        frame,
        inner,
        &LibraryIndicator {
            labels: &app.library.flat.scroll_label_rows(visible_height),
            thumb,
            marker,
            text: colors.general.text,
            background: colors.general.background,
            accent: colors.library.track_name_playing,
        },
    );
}

/// Renders `SlicedImage` widgets on top of the List for visible groups in
/// `BelowAlbum` mode.
///
/// Walks the flat library entries to find `GroupHeader` positions, computes
/// the art Rect, and renders a `SlicedImage` with a `SignedPosition` that
/// offsets the image start relative to the render area when a group is
/// partially scrolled above the viewport.
///
/// Headers *before* `item_offset` are considered too: a group whose header
/// has scrolled above the viewport can still have visible art rows beside
/// its visible tracks.
fn render_below_album_images(
    frame: &mut Frame,
    window: &OverlayWindow<'_>,
    large_art: super::layout::ArtColumn,
    sliced_protocols: &HashMap<CoverArtId, Option<Arc<SlicedProtocol>>>,
) {
    let inner = window.inner;
    let entries = window.flat.entries();

    // Only the nearest group header at or above the first visible entry can
    // have art reaching onto the screen from above: short groups are padded
    // to the art's height, so earlier groups' art ends above it.
    let first = (0..=window.item_offset.min(entries.len().saturating_sub(1)))
        .rev()
        .find(|&i| matches!(entries[i], LibraryEntry::GroupHeader { .. }))
        .unwrap_or(window.item_offset);
    for (i, entry) in entries.iter().enumerate().take(window.item_end).skip(first) {
        if let LibraryEntry::GroupHeader {
            cover_art_id: Some(id),
            ..
        } = entry
            && let Some(Some(protocol)) = sliced_protocols.get(id)
        {
            // The art area starts below the 2-line GroupHeader.
            let art_start_line = window.flat.line_of(i) as i32 + 2;

            // Screen row of the art's top relative to `inner`; negative when
            // the group is partially scrolled above the viewport.
            let screen_offset = art_start_line - window.origin;

            // Rows of the art hidden above the viewport.
            let skip_rows = (-screen_offset).max(0);
            if skip_rows < i32::from(large_art.rows) {
                let art_y = inner.y + screen_offset.max(0) as u16;
                let art_rect = large_art.rect(inner, art_y);
                if art_rect.height > 0 && art_rect.width > 0 {
                    // `SignedPosition.y` tells `SlicedImage` how many image
                    // rows to skip from the top, showing only the lower
                    // portion of a partially scrolled group's art.
                    let position = SignedPosition {
                        x: 0,
                        y: -(skip_rows as i16),
                    };
                    frame.render_widget(SlicedImage::new(protocol, position), art_rect);
                }
            }
        }
    }
}

/// Draws the thumbnails of the visible group headers in `LeftOfAlbum` mode
/// over the cells the headers left blank for them, including the visible
/// part of a header scrolled partly above the viewport.
fn render_left_of_album_thumbnails(
    frame: &mut Frame,
    window: &OverlayWindow<'_>,
    cache: &mut CoverArtCache,
    background: Color,
) {
    let inner = window.inner;
    let thumbnail = super::layout::ArtColumn::thumbnail();
    let entries = window.flat.entries();

    for (i, entry) in entries
        .iter()
        .enumerate()
        .take(window.item_end)
        .skip(window.item_offset)
    {
        let LibraryEntry::GroupHeader { cover_art_id, .. } = entry else {
            continue;
        };
        // The thumbnail sits on the 2-line header's rows; rows above the
        // viewport are hidden.
        let screen_offset = window.flat.line_of(i) as i32 - window.origin;
        let hidden_rows = (-screen_offset).max(0) as u16;
        if hidden_rows >= thumbnail.rows {
            continue;
        }
        let mut art_rect = thumbnail.rect(inner, inner.y + screen_offset.max(0) as u16);
        art_rect.height = art_rect.height.min(thumbnail.rows - hidden_rows);
        if art_rect.height == 0 || art_rect.width == 0 {
            continue;
        }
        Thumbnail::new(cache, cover_art_id.as_ref()).draw(frame, art_rect, hidden_rows, background);
    }
}

/// Returns `true` if the given mouse X position falls within the art area
/// for a track that is within the art rows in `BelowAlbum` mode.
fn is_over_below_album_art(
    album_art_style: AlbumArtStyle,
    mx: u16,
    area: Rect,
    entry: &LibraryEntry,
) -> bool {
    if album_art_style != AlbumArtStyle::BelowAlbum {
        return false;
    }
    let track_index = match entry {
        LibraryEntry::Track {
            track_index_in_group,
            ..
        } => *track_index_in_group,
        LibraryEntry::GroupSpacer { art_row_index, .. } => *art_row_index,
        _ => return false,
    };
    let large_art = super::layout::ArtColumn::large();
    if track_index >= large_art.rows as usize {
        return false;
    }
    let art_end_col = area.x as usize + large_art.total_width() as usize;
    (mx as usize) < art_end_col
}

/// The entry drawn at row `y` of a library drawn into `area` with
/// `top_line` on its first row, with the line of the entry that row shows.
fn entry_at_row(flat: &FlatLibrary, area: Rect, top_line: usize, y: u16) -> Option<(usize, usize)> {
    if y < area.y || y >= area.bottom() {
        return None;
    }
    flat.entry_at_line(top_line + (y - area.y) as usize)
}

/// Computes which library entry's heart is being hovered by the mouse, if any.
fn compute_hovered_heart_index(app: &App, area: Rect) -> Option<usize> {
    let (mx, my) = app.panel_mouse_position()?;
    if !area.contains(Position::new(mx, my)) {
        return None;
    }

    let flat = &app.library.flat;
    let indicator_width = scroll_indicator_width(app.logic.get_sort_order());
    let geo = super::layout::library_geometry(area, flat.total_lines(), indicator_width);
    let heart_col = geo.heart_col;
    if (mx as usize) < heart_col || (mx as usize) > heart_col + 1 {
        return None;
    }

    let (i, line_in_entry) = entry_at_row(flat, area, app.layout.rows.library_top_line, my)?;
    let entry = flat.get(i)?;
    // Suppress hover for entries under the art area in BelowAlbum mode.
    if is_over_below_album_art(app.config.shared_layout().album_art_style, mx, area, entry) {
        return None;
    }
    match entry {
        // For group headers, the heart is only on the second line.
        LibraryEntry::GroupHeader { .. } => (line_in_entry == 1).then_some(i),
        LibraryEntry::Track { .. } | LibraryEntry::GroupSpacer { .. } => Some(i),
        LibraryEntry::AlbumGap => None,
    }
}

/// Computes which library entry is being hovered by the mouse, if any.
/// Unlike `compute_hovered_heart_index`, this triggers on any X position within the row,
/// not just the heart column. For group headers, only the second line (album line) counts.
fn compute_hovered_entry_index(app: &App, area: Rect) -> Option<usize> {
    let (mx, my) = app.panel_mouse_position()?;
    if !area.contains(Position::new(mx, my)) {
        return None;
    }

    let flat = &app.library.flat;
    let (i, line_in_entry) = entry_at_row(flat, area, app.layout.rows.library_top_line, my)?;
    let entry = flat.get(i)?;
    // Suppress hover for entries under the art area in BelowAlbum mode.
    if is_over_below_album_art(app.config.shared_layout().album_art_style, mx, area, entry) {
        return None;
    }
    match entry {
        LibraryEntry::Track { .. } => Some(i),
        // Only the second line (album name) triggers hover.
        LibraryEntry::GroupHeader { .. } if line_in_entry == 1 => Some(i),
        _ => None,
    }
}

/// What the library's scrollbar column shows.
struct LibraryIndicator<'a> {
    /// The scroll indicator labels, each with the row it is on.
    labels: &'a [(String, usize)],
    /// The rows of the scrollbar thumb, while the library overflows.
    thumb: Option<(u16, u16)>,
    /// The row of the playing track, while the library overflows.
    marker: Option<u16>,
    text: Color,
    background: Color,
    /// The colour of the playing-track marker.
    accent: Color,
}

/// The glyph marking the playing track on the scrollbar.
const PLAYING_MARKER: char = '\u{25C6}';

/// Renders a combined scrollbar + library scroll indicator on the rightmost column.
///
/// The indicator shows different labels based on sort order:
/// - Alphabetical: first letter of artist name (A-Z)
/// - NewestFirst: release year
/// - RecentlyAdded: year from the created date
///
/// Each cell in the column shows one of:
/// - Label on thumb: inverted (background fg, text bg) — shows both thumb and label
/// - Label off thumb: normal
/// - The playing track: a marker, or its row's label in the accent colour
/// - Thumb without label: "█" block
/// - Empty track: "│" line (only when scrollbar visible)
fn render_scrollbar_with_library_indicator(
    frame: &mut Frame,
    area: Rect,
    indicator: &LibraryIndicator,
) {
    if area.height == 0 {
        return;
    }
    let mut label_at_row: HashMap<u16, &str> = HashMap::new();
    for (label, row) in indicator.labels {
        if let Ok(row) = u16::try_from(*row)
            && row < area.height
        {
            label_at_row.insert(row, label.as_str());
        }
    }

    let has_scrollbar = indicator.thumb.is_some();
    let right_edge = area.right();
    let buf = frame.buffer_mut();

    for row in 0..area.height {
        let is_thumb = indicator
            .thumb
            .is_some_and(|(start, end)| row >= start && row < end);
        let is_marker = indicator.marker == Some(row);
        let y = area.y + row;

        if let Some(label) = label_at_row.get(&row) {
            let fg = if is_marker {
                indicator.accent
            } else {
                indicator.text
            };
            let style = if is_thumb {
                Style::default().fg(indicator.background).bg(fg)
            } else {
                Style::default().fg(fg)
            };
            let label_x = right_edge.saturating_sub(label.width() as u16);
            for (ci, ch) in label.chars().enumerate() {
                let pos = Position::new(label_x + ci as u16, y);
                if area.contains(pos) {
                    let cell = &mut buf[pos];
                    cell.set_char(ch);
                    cell.set_style(style);
                }
            }
        } else if has_scrollbar {
            let (ch, color) = match (is_marker, is_thumb) {
                (true, _) => (PLAYING_MARKER, indicator.accent),
                (false, true) => ('█', indicator.text),
                (false, false) => ('│', indicator.text),
            };
            let pos = Position::new(right_edge.saturating_sub(1), y);
            if area.contains(pos) {
                let cell = &mut buf[pos];
                cell.set_char(ch);
                cell.set_style(Style::default().fg(color));
            }
        }
    }
}

/// Handles `action` with the library focused: navigation and playing the
/// selected track. Any action stops a fling first.
pub(crate) fn handle_action(app: &mut App, action: Action) -> Handled {
    let library = &mut app.library;
    library.interrupt();
    let flat = &library.flat;
    let selected = library.selected_index;
    let last = flat.len().saturating_sub(1);
    let page = super::layout::PAGE_SCROLL_SIZE;
    match action {
        Action::MoveUp => {
            if let Some(index) = selected
                .checked_sub(1)
                .and_then(|i| flat.track_at_or_before(i))
            {
                library.select(index);
            }
        }
        Action::MoveDown => {
            if let Some(index) = flat.track_at_or_after(selected + 1) {
                library.select(index);
            }
        }
        Action::PageUp => {
            if let Some(index) = flat.track_at_or_after(selected.saturating_sub(page)) {
                library.select(index);
            }
        }
        Action::PageDown => {
            if let Some(index) = flat.track_at_or_before((selected + page).min(last)) {
                library.select(index);
            }
        }
        Action::GotoTop | Action::GotoBottom => {
            let index = if action == Action::GotoTop {
                flat.track_at_or_after(0)
            } else {
                flat.track_at_or_before(last)
            };
            if let Some(index) = index {
                library.selected_index = index;
                library.center_on_selection();
            }
        }
        Action::Select => {
            if let Some(track_id) = library.selected_track_id() {
                app.logic.request_play_track(track_id, bc::PlayPick::Anchor);
            }
        }
        _ => return Handled::No,
    }
    Handled::Yes
}

/// The columns of the library drawn in `area` that act as its scrollbar:
/// the scroll indicator, labels included.
fn scrollbar_column(app: &App, area: Rect) -> Rect {
    let width = (scroll_indicator_width(app.logic.get_sort_order()) as u16).min(area.width);
    Rect {
        x: area.right() - width,
        width,
        ..area
    }
}

/// Handles a press at `(x, y)` on the library drawn in `area`: the
/// scrollbar jumps there, a heart toggles its star, art opens the art
/// overlay, and anything else is pressed, to play on release or drag.
pub fn handle_mouse_click(app: &mut App, area: Rect, x: u16, y: u16) {
    app.library.interrupt();
    let column = scrollbar_column(app, area);
    let total_lines = app.library.flat.total_lines();
    if app
        .library
        .viewport
        .press_scrollbar(Some(column), total_lines, x, y)
    {
        app.library.snap_cursor_to_viewport_center();
        return;
    }

    let flat = &app.library.flat;
    let Some((index, line_in_entry)) =
        entry_at_row(flat, area, app.layout.rows.library_top_line, y)
    else {
        return;
    };
    let Some(entry) = flat.get(index) else {
        return;
    };
    let indicator_width = scroll_indicator_width(app.logic.get_sort_order());
    let heart_col = super::layout::library_geometry(area, total_lines, indicator_width).heart_col;
    let is_heart_click = x as usize >= heart_col && x as usize <= heart_col + 1;
    let album_art_style = app.config.shared_layout().album_art_style;

    // In BelowAlbum mode, clicking the art area on a track or spacer opens the overlay.
    if is_over_below_album_art(album_art_style, x, area, entry) {
        if let Some(id) = entry.cover_art_id().cloned() {
            let (artist, album) = flat.group_names(index).unwrap_or_default();
            app.album_art_overlay = Some(AlbumArtOverlay::new(id, artist, album));
        }
        return;
    }

    match entry {
        LibraryEntry::Track { id, .. } if is_heart_click => {
            app.toggle_star(StarTarget::Track(id.clone()));
        }
        LibraryEntry::GroupHeader {
            artist,
            album,
            cover_art_id,
            ..
        } if album_art_style == AlbumArtStyle::LeftOfAlbum
            && x < area.x + super::layout::art_end_col() =>
        {
            if let Some(id) = cover_art_id {
                app.album_art_overlay = Some(AlbumArtOverlay::new(id.clone(), artist, album));
            }
        }
        LibraryEntry::GroupHeader { album_id, .. } if is_heart_click && line_in_entry == 1 => {
            app.toggle_star(StarTarget::Album(album_id.clone()));
        }
        // Only tracks play on release, but any entry can start a drag.
        LibraryEntry::Track { .. }
        | LibraryEntry::GroupHeader { .. }
        | LibraryEntry::GroupSpacer { .. }
        | LibraryEntry::AlbumGap => app.library.viewport.press_item(index, y),
    }
}

/// Handles the cursor moving to `(x, y)` with the button held after a press
/// on the library drawn in `area`. A content drag selects the track under
/// the cursor.
pub fn handle_mouse_drag(app: &mut App, area: Rect, x: u16, y: u16) {
    let column = scrollbar_column(app, area);
    let library = &mut app.library;
    let total_lines = library.flat.total_lines();
    match library.viewport.drag(area, Some(column), total_lines, x, y) {
        DragKind::Scrollbar => library.snap_cursor_to_viewport_center(),
        DragKind::Content => {
            let line = library.viewport.line() + y.saturating_sub(area.y) as usize;
            if let Some(index) = library
                .flat
                .entry_at_line(line)
                .and_then(|(index, _)| library.flat.track_for(index))
            {
                library.selected_index = index;
                library.drag_selected = Some(index);
            }
        }
        DragKind::None => {}
    }
}

/// Handles the release of a press on the library: a click on a track plays
/// it, and a drag that settles selects the track at the middle.
pub fn handle_mouse_up(app: &mut App) {
    let library = &mut app.library;
    match library.viewport.release() {
        Release::Click(index) => {
            if let Some(track_id) = library.flat.get(index).and_then(LibraryEntry::track_id) {
                library.selected_index = index;
                app.logic.request_play_track(track_id, bc::PlayPick::Anchor);
            }
        }
        Release::Settled => library.snap_cursor_to_viewport_center(),
        Release::Idle | Release::InertiaStarted => {}
    }
    library.drag_selected = None;
}

/// Handle scroll wheel in the library. `direction` is -1 for up, 1 for down.
pub fn handle_scroll(app: &mut App, direction: i32, steps: usize) {
    let library = &mut app.library;
    library.interrupt();
    library
        .viewport
        .apply_wheel(direction, steps, library.flat.total_lines());
    library.snap_cursor_to_viewport_center();
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend, layout::Position};
    use ratatui_image::picker::Picker;
    use smol_str::format_smolstr;

    use super::*;
    use blackbird_core::test_support::raw_library;

    use crate::{test_support::test_app, ui::flat_library::tests::flat};

    static PALETTE: std::sync::LazyLock<Palette> = std::sync::LazyLock::new(Palette::default);

    // -----------------------------------------------------------------------
    // Keeping the selection across library replacements
    // -----------------------------------------------------------------------

    /// Replaces the app's library with the given albums, each an album ID and
    /// its track IDs.
    fn set_library(app: &crate::app::App, albums: &[(&str, &[&str])]) {
        app.logic.replace_library(raw_library(albums));
    }

    fn refresh(app: &mut crate::app::App) -> bool {
        app.library.refresh(&app.logic, app.config.shared_layout())
    }

    fn select_track(app: &mut crate::app::App, track_id: &str) {
        refresh(app);
        assert!(app.library.select_track(&TrackId(track_id.into())));
    }

    fn selected(app: &crate::app::App) -> Option<String> {
        app.library.selected_track_id().map(|id| id.0.to_string())
    }

    /// The screen row of the selection.
    fn selected_row(app: &crate::app::App) -> isize {
        app.library.flat.line_of(app.library.selected_index) as isize
            - app.library.viewport.line() as isize
    }

    #[test]
    fn replacement_keeps_the_selected_track_on_the_same_row() {
        // Reborrowed, so that the app's fields can be borrowed separately.
        let mut test_app = test_app();
        let app = &mut *test_app;
        let b_ids: Vec<String> = (1..=40).map(|i| format!("b{i}")).collect();
        let b: Vec<&str> = b_ids.iter().map(String::as_str).collect();
        set_library(app, &[("B", &b)]);
        select_track(app, "b20");
        // Scroll so that the selection is a few rows down the screen.
        let total = app.library.flat.total_lines();
        app.library.viewport.layout(10, total);
        let line = app.library.flat.line_of(app.library.selected_index) - 3;
        app.library.viewport.set_line(line, total);
        let row = selected_row(app);

        // An album is added before the selection.
        set_library(app, &[("A", &["a1", "a2"]), ("B", &b)]);
        assert!(refresh(app));

        assert_eq!(selected(app).as_deref(), Some("b20"));
        assert_eq!(selected_row(app), row);
    }

    #[test]
    fn replacement_moves_the_selection_to_the_nearest_surviving_track() {
        // Reborrowed, so that the app's fields can be borrowed separately.
        let mut test_app = test_app();
        let app = &mut *test_app;
        set_library(app, &[("A", &["a1", "a2", "a3"]), ("B", &["b1"])]);
        select_track(app, "a2");

        set_library(app, &[("A", &["a1", "a3"]), ("B", &["b1"])]);
        refresh(app);
        assert_eq!(selected(app).as_deref(), Some("a3"));

        // With nothing after it, the track before it is next nearest.
        select_track(app, "b1");
        set_library(app, &[("A", &["a1", "a3"])]);
        refresh(app);
        assert_eq!(selected(app).as_deref(), Some("a3"));
    }

    #[test]
    fn replacement_with_an_empty_library_clamps_the_selection() {
        // Reborrowed, so that the app's fields can be borrowed separately.
        let mut test_app = test_app();
        let app = &mut *test_app;
        set_library(app, &[("A", &["a1", "a2"])]);
        select_track(app, "a2");

        set_library(app, &[]);
        refresh(app);
        assert_eq!(app.library.selected_index, 0);
        assert_eq!(selected(app), None);
    }

    #[test]
    fn the_first_build_selects_the_first_track() {
        let mut app = test_app();
        set_library(&app, &[("A", &["a1", "a2"])]);
        refresh(&mut app);
        assert_eq!(selected(&app).as_deref(), Some("a1"));
    }

    /// The flat library follows the layout settings in the frame drawn after
    /// they change, rather than one frame later.
    #[test]
    fn a_layout_change_shows_in_the_next_frame() {
        let mut app = test_app();
        set_library(&app, &[("A", &["a1"]), ("B", &["b1"])]);
        app.config.shared_layout_mut().album_art_style = AlbumArtStyle::LeftOfAlbum;
        app.config.shared_layout_mut().album_spacing = 0;
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert_eq!(app.library.flat.len(), 4);

        app.config.shared_layout_mut().album_art_style = AlbumArtStyle::BelowAlbum;
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let spacers = app
            .library
            .flat
            .entries()
            .iter()
            .filter(|entry| matches!(entry, LibraryEntry::GroupSpacer { .. }))
            .count();
        assert!(spacers > 0, "the spacers of the new style should be drawn");
    }

    /// The playing track is marked on the scrollbar, at its position in the
    /// library.
    #[test]
    fn the_playing_track_is_marked_on_the_scrollbar() {
        let labels = [];
        let mut terminal = Terminal::new(TestBackend::new(10, 10)).unwrap();
        let area = Rect::new(0, 0, 10, 10);
        terminal
            .draw(|frame| {
                render_scrollbar_with_library_indicator(
                    frame,
                    area,
                    &LibraryIndicator {
                        labels: &labels,
                        thumb: Some((0, 2)),
                        marker: Some(7),
                        text: Color::White,
                        background: Color::Black,
                        accent: Color::Red,
                    },
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let cell = &buffer[(9, 7)];
        assert_eq!(cell.symbol(), PLAYING_MARKER.to_string());
        assert_eq!(cell.fg, Color::Red);
        assert_eq!(buffer[(9, 6)].symbol(), "│");
        assert_eq!(buffer[(9, 0)].symbol(), "█");
    }

    fn test_header(id: &str) -> LibraryEntry {
        LibraryEntry::GroupHeader {
            artist: "artist".to_string(),
            album: "album".to_string(),
            year: None,
            created: None,
            duration: 0,
            starred: false,
            album_id: blackbird_core::blackbird_state::AlbumId(id.into()),
            cover_art_id: Some(CoverArtId(id.into())),
        }
    }

    fn test_track(id: &str, index: usize) -> LibraryEntry {
        LibraryEntry::Track {
            id: TrackId(format_smolstr!("{id}-{index}")),
            title: "track".to_string(),
            artist: None,
            album_artist: "artist".to_string(),
            track_number: Some(index as u32 + 1),
            disc_number: None,
            duration: None,
            starred: false,
            play_count: None,
            cover_art_id: Some(CoverArtId(id.into())),
            track_index_in_group: index,
        }
    }

    /// A header followed by enough tracks to hold a 4-row art area.
    fn test_flat(id: &str) -> FlatLibrary {
        let mut entries = vec![test_header(id)];
        entries.extend((0..6).map(|i| test_track(id, i)));
        flat(entries)
    }

    /// A red 80×80 sliced protocol filling the test art column exactly (8×4
    /// cells at the halfblocks picker's 10×20 font).
    fn test_sliced_protocols(id: &str) -> HashMap<CoverArtId, Option<Arc<SlicedProtocol>>> {
        use image::{ImageBuffer, ImageEncoder, Rgba, codecs::png::PngEncoder};
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(80, 80, Rgba([255, 0, 0, 255]));
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(img.as_raw(), 80, 80, image::ExtendedColorType::Rgba8)
            .unwrap();
        let dyn_img = image::load_from_memory(&png).unwrap();
        let sliced = SlicedProtocol::new(
            &Picker::halfblocks(),
            dyn_img,
            Some(ratatui::layout::Size::new(8, 4)),
        )
        .unwrap();

        let mut map = HashMap::new();
        map.insert(CoverArtId(id.into()), Some(Arc::new(sliced)));
        map
    }

    fn test_art_column() -> super::super::layout::ArtColumn {
        super::super::layout::ArtColumn {
            left_margin: 1,
            cols: 8,
            right_margin: 1,
            rows: 4,
        }
    }

    /// Returns which rows of the terminal have art (colored cells) in the
    /// art columns after rendering the below-album overlay.
    fn art_rows_after_render(flat: &FlatLibrary, item_offset: usize, origin: i32) -> Vec<u16> {
        let protocols = test_sliced_protocols("a");
        let backend = TestBackend::new(20, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                let window = OverlayWindow {
                    flat,
                    item_offset,
                    item_end: flat.len(),
                    origin,
                    inner: Rect::new(0, 0, 20, 10),
                };
                render_below_album_images(frame, &window, test_art_column(), &protocols);
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        (0..10u16)
            .filter(|y| {
                (1..9u16).any(|x| {
                    let cell = buffer.cell(Position { x, y: *y }).unwrap();
                    cell.fg != ratatui::style::Color::default()
                        || cell.bg != ratatui::style::Color::default()
                })
            })
            .collect()
    }

    /// The scroll offset points one line into the 2-line header: the list
    /// clips the header's first line, so its album line renders at row 0
    /// and the art must start at row 1 — aligned with the tracks, without
    /// covering the album line.
    #[test]
    fn test_below_album_art_aligns_with_partially_scrolled_header() {
        let flat = test_flat("a");

        // Scroll offset 1 is inside the header; the header item is still
        // the first rendered item (its first line clipped).
        let item_offset = flat.first_on_screen(1);
        assert_eq!(item_offset, 0);

        assert_eq!(
            art_rows_after_render(&flat, item_offset, 1),
            vec![1, 2, 3, 4]
        );
    }

    /// A group whose header has scrolled above the viewport still renders
    /// the visible lower portion of its art beside its visible tracks.
    #[test]
    fn test_below_album_art_renders_for_scrolled_off_header() {
        let flat = test_flat("a");

        // Scroll two art rows past the header: the first rendered item is
        // the third track, and the last two art rows are still visible.
        let item_offset = flat.first_on_screen(4);
        assert_eq!(item_offset, 3);

        assert_eq!(art_rows_after_render(&flat, item_offset, 4), vec![0, 1]);
    }

    /// Verifies that library track rendering uses two-pass budgeting: duration
    /// and heart are always visible, truncation follows priority (artist → play
    /// count → title), and layout never exceeds `list_width`.
    #[test]
    fn test_track_truncation_priority() {
        let entry = LibraryEntry::Track {
            id: TrackId("t".into()),
            title: "very long track title that should be truncated".to_string(),
            artist: Some("Artist Name".to_string()),
            album_artist: "Album Artist".to_string(),
            track_number: Some(1),
            disc_number: None,
            duration: Some(245),
            starred: true,
            play_count: Some(42),
            cover_art_id: None,
            track_index_in_group: 0,
        };

        fn make_ctx(list_width: usize) -> EntryRenderContext<'static> {
            static EMPTY_GRIDS: std::sync::LazyLock<HashMap<CoverArtId, Arc<ArtColorGrid>>> =
                std::sync::LazyLock::new(HashMap::new);
            EntryRenderContext {
                album_art_style: AlbumArtStyle::LeftOfAlbum,
                list_width,
                large_art: crate::ui::layout::ArtColumn::thumbnail(),
                palette: &PALETTE,
                playing_track_id: None,
                selected_index: 999,
                underline_index: None,
                hovered_heart_index: None,
                hovered_entry_index: None,
                large_art_grids: &EMPTY_GRIDS,
                has_image_protocol: false,
            }
        }

        fn has_span(text: &Text, substr: &str) -> bool {
            text.lines[0]
                .spans
                .iter()
                .any(|s| s.content.as_ref().contains(substr))
        }

        // Wide layout: all elements visible.
        let ctx_wide = make_ctx(200);
        let text = render_library_entry(&entry, 0, &ctx_wide);
        let total_width: usize = text.lines[0].spans.iter().map(|s| s.content.width()).sum();
        assert!(total_width <= 200, "wide layout should not exceed width");
        assert!(has_span(&text, "4:05"), "duration should be visible");
        assert!(has_span(&text, "♥"), "heart should be visible");
        assert!(
            has_span(&text, "Artist Name"),
            "artist should be visible in wide layout"
        );
        assert!(
            has_span(&text, "42"),
            "play count should be visible in wide layout"
        );

        // Very narrow: artist and play count dropped, title truncated, duration visible.
        let ctx_narrow = make_ctx(20);
        let text_narrow = render_library_entry(&entry, 0, &ctx_narrow);
        let narrow_width: usize = text_narrow.lines[0]
            .spans
            .iter()
            .map(|s| s.content.width())
            .sum();
        assert!(narrow_width <= 20, "narrow layout should not exceed width");
        assert!(
            has_span(&text_narrow, "4:05"),
            "duration must always be visible"
        );
        assert!(has_span(&text_narrow, "♥"), "heart must always be visible");
        assert!(
            !has_span(&text_narrow, "Artist Name"),
            "artist should be dropped in very narrow layout"
        );
        assert!(
            !has_span(&text_narrow, "42"),
            "play count should be dropped before title truncation"
        );

        // Medium: play count visible, artist truncated or dropped.
        let ctx_medium = make_ctx(30);
        let text_medium = render_library_entry(&entry, 0, &ctx_medium);
        let medium_width: usize = text_medium.lines[0]
            .spans
            .iter()
            .map(|s| s.content.width())
            .sum();
        assert!(medium_width <= 30, "medium layout should not exceed width");
        assert!(
            has_span(&text_medium, "4:05"),
            "duration must always be visible"
        );

        // Truncation priority: at a width where artist fits but play count doesn't,
        // play count should be dropped while artist remains.
        let entry_pc_artist = LibraryEntry::Track {
            id: TrackId("t".into()),
            title: "Short".to_string(),
            artist: Some("A".to_string()),
            album_artist: "B".to_string(),
            track_number: Some(1),
            disc_number: None,
            duration: Some(245),
            starred: true,
            play_count: Some(42),
            cover_art_id: None,
            track_index_in_group: 0,
        };

        // Width tight enough that play count is dropped but artist can fit.
        let ctx_tight = make_ctx(25);
        let text_tight = render_library_entry(&entry_pc_artist, 0, &ctx_tight);
        assert!(
            !has_span(&text_tight, "42"),
            "play count should be dropped in tight layout"
        );
        // Artist "A" might fit if there's enough room; check it doesn't exceed width.
        let tight_width: usize = text_tight.lines[0]
            .spans
            .iter()
            .map(|s| s.content.width())
            .sum();
        assert!(tight_width <= 25, "tight layout should not exceed width");
    }

    /// Verifies right-alignment: in a wide layout, padding exists between left
    /// content and the right-aligned duration/heart.
    #[test]
    fn test_track_right_alignment() {
        let entry = LibraryEntry::Track {
            id: TrackId("t".into()),
            title: "Short".to_string(),
            artist: Some("Feat".to_string()),
            album_artist: "Album Artist".to_string(),
            track_number: Some(1),
            disc_number: None,
            duration: Some(245),
            starred: true,
            play_count: Some(42),
            cover_art_id: None,
            track_index_in_group: 0,
        };

        let ctx = EntryRenderContext {
            album_art_style: AlbumArtStyle::LeftOfAlbum,
            list_width: 100,
            large_art: crate::ui::layout::ArtColumn::thumbnail(),
            palette: &PALETTE,
            playing_track_id: None,
            selected_index: 999,
            underline_index: None,
            hovered_heart_index: None,
            hovered_entry_index: None,
            large_art_grids: &HashMap::new(),
            has_image_protocol: false,
        };

        let text = render_library_entry(&entry, 0, &ctx);
        let spans = &text.lines[0].spans;

        // Total width should not exceed the list width.
        let total_width: usize = spans.iter().map(|s| s.content.width()).sum();
        assert!(total_width <= 100, "wide layout should not exceed width");

        // Duration and heart must be present.
        let has_duration = spans.iter().any(|s| s.content.as_ref() == "4:05");
        let has_heart = spans.iter().any(|s| s.content.as_ref() == "♥");
        assert!(has_duration, "duration should be present");
        assert!(has_heart, "heart should be present");

        // There should be a padding span (spaces) before the right side.
        let has_padding = spans.iter().any(|s| {
            let content = s.content.as_ref();
            content.len() > 1 && content.chars().all(|c| c == ' ')
        });
        assert!(has_padding, "padding span should exist for right alignment");

        // Artist should be present in this wide layout.
        let has_artist = spans.iter().any(|s| s.content.as_ref() == "Feat");
        assert!(has_artist, "artist should be visible in wide layout");
    }

    /// Edge case: no artist and no play count.
    #[test]
    fn test_track_no_artist_no_play_count() {
        let entry = LibraryEntry::Track {
            id: TrackId("t".into()),
            title: "Hello".to_string(),
            artist: None,
            album_artist: "artist".to_string(),
            track_number: Some(1),
            disc_number: None,
            duration: Some(180),
            starred: false,
            play_count: None,
            cover_art_id: None,
            track_index_in_group: 0,
        };

        let ctx = EntryRenderContext {
            album_art_style: AlbumArtStyle::LeftOfAlbum,
            list_width: 40,
            large_art: crate::ui::layout::ArtColumn::thumbnail(),
            palette: &PALETTE,
            playing_track_id: None,
            selected_index: 999,
            underline_index: None,
            hovered_heart_index: None,
            hovered_entry_index: None,
            large_art_grids: &HashMap::new(),
            has_image_protocol: false,
        };

        let text = render_library_entry(&entry, 0, &ctx);
        let total_width: usize = text.lines[0].spans.iter().map(|s| s.content.width()).sum();
        assert!(total_width <= 40, "should not exceed width");
        assert!(
            text.lines[0]
                .spans
                .iter()
                .any(|s| s.content.as_ref() == "3:00"),
            "duration should be visible"
        );
    }

    /// Verifies that `truncate_to_width` respects display-width limits.
    #[test]
    fn test_truncate_to_width_basic() {
        let s = super::super::truncate_to_width;

        // No truncation when already within limit.
        assert_eq!(s("hello", 10), "hello");

        // Truncate ASCII.
        assert_eq!(s("hello", 3), "hel");

        // Zero width returns empty.
        assert_eq!(s("hello", 0), "");

        // Multi-width characters (CJK is 2 cells wide).
        assert_eq!(s("你好", 2), "你");
        assert_eq!(s("你好", 4), "你好");

        // Mixed ASCII and multi-width.
        assert_eq!(s("a你b", 3), "a你");
    }
}

//! The library view: every album and its tracks, in the sort order, as one
//! scrollable list of entries of varying height (see
//! [`FlatLibrary`](super::flat_library::FlatLibrary)), with the albums'
//! cover art beside them and the scroll indicator in the scrollbar column.

use std::path::Path;

use blackbird_client_shared::{
    config::{AlbumArtStyle, Layout},
    style::HeartState,
};
use blackbird_core::{
    self as bc,
    blackbird_state::{AlbumId, CoverArtId, TrackId},
};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{List, ListItem, Paragraph},
};
use smallvec::SmallVec;

use crate::{
    app::{App, StarTarget, toggle_star},
    cover_art::CoverArtCache,
    input::Handled,
    keys::{self, Action},
};

use super::{
    album_art_overlay::AlbumArtOverlay,
    art::Art,
    flat_library::{BuildKey, FlatLibrary, LibraryEntry},
    heart_to_tui,
    layout::{ArtColumn, CellMetrics},
    palette::Palette,
    scroll::{InertiaTick, Release, ScrollbarLook, Scroller},
    track_line::{self, PLAYING_INDICATOR, Segment, TrackLine},
    underline,
    view::{View, ViewContext, ViewRequest},
};

/// Lines past the bottom of the screen whose entries are built too, so that
/// partly visible entries are drawn whole.
const VISIBLE_BUFFER_LINES: usize = 5;

/// The columns at the end of a heart's row that toggle its star when
/// clicked: the heart, and the space before it, which makes it easier to
/// hit.
const HEART_HIT_WIDTH: u16 = 2;

/// Where the art of an album goes beside its entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ArtLayout {
    style: AlbumArtStyle,
    /// The thumbnail column of `LeftOfAlbum` headers.
    thumbnail: ArtColumn,
    /// The large art column beside the tracks in `BelowAlbum` mode.
    large: ArtColumn,
}

impl ArtLayout {
    fn new(style: AlbumArtStyle, cells: CellMetrics) -> Self {
        Self {
            style,
            thumbnail: ArtColumn::thumbnail(cells),
            large: ArtColumn::large(cells),
        }
    }

    /// The column an album's art is drawn in, and the line of the art's top
    /// relative to the album's header.
    fn column(self) -> (ArtColumn, usize) {
        match self.style {
            AlbumArtStyle::LeftOfAlbum => (self.thumbnail, 0),
            // Below the 2-line header.
            AlbumArtStyle::BelowAlbum => (self.large, 2),
        }
    }

    /// Whether `entry` has art beside it on its line `line`, and so its
    /// first columns show art rather than text.
    fn beside(self, entry: &LibraryEntry, line: usize) -> bool {
        let rows = usize::from(self.large.rows);
        match (self.style, entry) {
            (AlbumArtStyle::LeftOfAlbum, LibraryEntry::GroupHeader { .. }) => {
                line < usize::from(self.thumbnail.rows)
            }
            (
                AlbumArtStyle::BelowAlbum,
                LibraryEntry::Track {
                    track_index_in_group: row,
                    ..
                }
                | LibraryEntry::GroupSpacer {
                    art_row_index: row, ..
                },
            ) => *row < rows,
            _ => false,
        }
    }
}

/// The geometry of the library as it was last drawn, which the mouse is
/// tested against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Drawn {
    area: Rect,
    /// The line drawn on the first row. The first entry can be partly
    /// scrolled off, so this is a line, not an entry.
    top_line: usize,
    /// The columns the entries take, left of the scrollbar column.
    list_width: u16,
    /// The scrollbar column, labels included.
    scrollbar: Rect,
    art: ArtLayout,
}

/// What is under a point of the library, from [`LibraryState::hit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    Scrollbar,
    /// The art of the album entry `.0` belongs to.
    Art(usize),
    /// The heart of entry `.0`.
    Heart(usize),
    /// Line `line` of entry `index`, anywhere else.
    Entry {
        index: usize,
        line: usize,
    },
}

impl Hit {
    /// The entry the hit underlines and lights the heart of: a track, or
    /// the album line of a header.
    fn hovered(self, flat: &FlatLibrary) -> Option<usize> {
        match self {
            Hit::Heart(index) => Some(index),
            Hit::Entry { index, line } => match flat.get(index)? {
                LibraryEntry::Track { .. } => Some(index),
                LibraryEntry::GroupHeader { .. } if line == 1 => Some(index),
                _ => None,
            },
            Hit::Scrollbar | Hit::Art(_) => None,
        }
    }
}

/// What drawing a frame of the library knows beyond each entry: the
/// geometry, the colours, and what is selected, hovered, and playing.
struct EntryRenderContext<'a> {
    list_width: usize,
    art: ArtLayout,
    palette: &'a Palette,
    playing_track_id: Option<&'a TrackId>,
    selected_index: usize,
    /// The entry under the cursor, or being dragged over, which is
    /// underlined, and whose heart lights up.
    hovered: Option<usize>,
}

impl EntryRenderContext<'_> {
    /// The blank lead of an entry's line with the art beside it, which the
    /// art is drawn over afterwards.
    fn art_lead(&self, column: ArtColumn) -> Span<'static> {
        Span::raw(" ".repeat(usize::from(column.total_width())))
    }
}

/// The heart at the end of an entry's line, with the space before it.
fn heart_trail<'a>(
    duration: String,
    duration_color: Color,
    starred: bool,
    hovered: bool,
    dim: Color,
) -> Vec<Span<'a>> {
    let (heart, heart_style) = heart_to_tui(HeartState::from_interaction(starred, hovered), dim);
    vec![
        Span::raw(" "),
        Span::styled(duration, Style::default().fg(duration_color)),
        Span::raw(" "),
        Span::styled(heart, heart_style),
    ]
}

/// Renders a single `LibraryEntry` at the given absolute index into its
/// styled lines. Callers wrap the result in a `ListItem`; the library view
/// may first clip lines that are scrolled above the viewport. Art is drawn
/// over the blank cells reserved for it afterwards.
fn render_library_entry<'a>(
    entry: &'a LibraryEntry,
    i: usize,
    ctx: &EntryRenderContext<'a>,
) -> Text<'a> {
    let colors = &ctx.palette.colors;
    let is_selected = i == ctx.selected_index;
    let is_hovered = ctx.hovered == Some(i);
    match entry {
        LibraryEntry::GroupHeader {
            artist,
            album,
            year,
            added,
            duration,
            starred,
            ..
        } => {
            // A LeftOfAlbum header leaves the thumbnail's column blank for
            // the thumbnail drawn over it.
            let lead = || match ctx.art.style {
                AlbumArtStyle::LeftOfAlbum => ctx.art_lead(ctx.art.thumbnail),
                AlbumArtStyle::BelowAlbum => Span::raw(" "),
            };
            let line1 = Line::from(vec![
                lead(),
                Span::styled(
                    artist.as_str(),
                    Style::default().fg(Palette::artist(artist, false)),
                ),
            ]);

            // The album name is never dropped; the year and then the date
            // added give way first.
            let year_style = Style::default().fg(colors.library.album_year);
            let mut segments = SmallVec::new();
            segments.push(Segment::kept(
                1,
                0,
                album.to_string(),
                Style::default().fg(colors.library.album),
            ));
            if let Some(year) = year {
                segments.push(Segment::droppable(2, 1, format!("({year})"), year_style));
            }
            if let Some(added) = added {
                segments.push(Segment::droppable(3, 1, format!("+{added}"), year_style));
            }
            let line2 = TrackLine {
                lead: vec![lead()],
                segments,
                trail: heart_trail(
                    track_line::duration(*duration),
                    colors.library.album_length,
                    *starred,
                    is_hovered,
                    colors.general.dim,
                ),
            };
            let mut line2_spans = line2.into_spans(ctx.list_width);
            if is_hovered {
                underline(&mut line2_spans[1..]);
            }
            Text::from(vec![line1, Line::from(line2_spans)])
        }
        LibraryEntry::Track {
            id,
            title,
            artist,
            track_number,
            disc_number,
            duration,
            starred,
            play_count,
            ..
        } => {
            let is_playing = ctx.playing_track_id == Some(id);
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

            // The lead: the indent (or the large art's column), the track
            // number, and the playing indicator.
            let mut lead: Vec<Span<'_>> = Vec::new();
            match ctx.art.style {
                AlbumArtStyle::LeftOfAlbum => {
                    lead.push(Span::raw(" ".repeat(super::layout::TRACK_INDENT)));
                }
                AlbumArtStyle::BelowAlbum => lead.push(ctx.art_lead(ctx.art.large)),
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
                lead.push(Span::styled(PLAYING_INDICATOR, playing_style));
            }

            // The title is never dropped; the play count and then the track
            // artist (right-aligned) give way first.
            let mut segments = SmallVec::new();
            segments.push(Segment::kept(1, 0, title.to_string(), title_style));
            if let Some(play_count) = play_count {
                segments.push(Segment::droppable(
                    2,
                    1,
                    play_count.to_string(),
                    Style::default().fg(colors.library.track_number),
                ));
            }
            if let Some(track_artist) = artist {
                segments.push(Segment {
                    flex_before: true,
                    ..Segment::droppable(
                        3,
                        1,
                        track_artist.to_string(),
                        Style::default().fg(Palette::artist(track_artist, false)),
                    )
                });
            }

            let line = TrackLine {
                lead,
                segments,
                trail: heart_trail(
                    duration.map(track_line::duration).unwrap_or_default(),
                    colors.library.track_length,
                    *starred,
                    is_hovered,
                    colors.general.dim,
                ),
            };
            let mut spans = line.into_spans(ctx.list_width);
            if is_hovered {
                underline(&mut spans[underline_start..]);
            }
            Text::from(Line::from(spans))
        }
        LibraryEntry::GroupSpacer { .. } | LibraryEntry::AlbumGap => Text::from(Line::from("")),
    }
}

/// Where an album's art goes on screen in a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ArtPlacement {
    cover_art_id: Option<CoverArtId>,
    /// The cells the art's visible rows take.
    rect: Rect,
    /// The art's rows scrolled off above `rect`.
    hidden_rows: u16,
}

/// Where the art of each album with entries in `entries` (the indices of
/// the entries drawn) goes, for a library drawn in `area` with `top_line`
/// on its first row.
///
/// Only the nearest header at or above the first entry drawn can have art
/// reaching onto the screen from above: short albums are padded to the
/// art's height, so earlier albums' art ends above it.
fn art_placements(
    flat: &FlatLibrary,
    entries: std::ops::Range<usize>,
    top_line: usize,
    area: Rect,
    art: ArtLayout,
) -> Vec<ArtPlacement> {
    let (column, offset) = art.column();
    let first = (0..=entries.start.min(flat.len().saturating_sub(1)))
        .rev()
        .find(|&i| matches!(flat.get(i), Some(LibraryEntry::GroupHeader { .. })))
        .unwrap_or(entries.start);
    (first..entries.end)
        .filter_map(|i| {
            let LibraryEntry::GroupHeader { cover_art_id, .. } = flat.get(i)? else {
                return None;
            };
            let art_top = (flat.line_of(i) + offset) as isize - top_line as isize;
            let hidden_rows = u16::try_from((-art_top).max(0)).ok()?;
            if hidden_rows >= column.rows {
                return None;
            }
            let y = area.y + u16::try_from(art_top.max(0)).ok()?;
            let mut rect = column.rect(area, y);
            rect.height = rect.height.min(column.rows - hidden_rows);
            (!rect.is_empty()).then(|| ArtPlacement {
                cover_art_id: cover_art_id.clone(),
                rect,
                hidden_rows,
            })
        })
        .collect()
}

/// Draws the art of `placements`, each through the album's image when one
/// is ready and in half blocks otherwise.
fn draw_art(
    frame: &mut Frame,
    placements: &[ArtPlacement],
    art: ArtLayout,
    cache: &mut CoverArtCache,
    background: Color,
) {
    let (column, _) = art.column();
    for placement in placements {
        let id = placement.cover_art_id.as_ref();
        let art = match art.style {
            AlbumArtStyle::LeftOfAlbum => Art::thumbnail(cache, id, column),
            AlbumArtStyle::BelowAlbum => Art::large(cache, id, column),
        };
        art.draw(frame, placement.rect, placement.hidden_rows, background);
    }
}

/// The library view's state: the flat library, the selection, and the
/// viewport.
#[derive(Default)]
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
    /// The geometry of the last draw, while it shows the flat library.
    drawn: Option<Drawn>,
}

impl LibraryState {
    pub fn new() -> Self {
        Self::default()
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
        self.drawn = None;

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

    /// Selects the track on `line`, or the nearest track after it, as the
    /// selection follows the mouse (see [`scroll`](super::scroll)).
    fn follow(&mut self, line: usize) {
        if let Some(index) = self
            .flat
            .entry_at_line(line)
            .and_then(|(index, _)| self.flat.track_for(index))
        {
            self.selected_index = index;
        }
    }

    /// Stops whatever the viewport is doing by itself, as the user takes
    /// over: a pending centre is dropped, and a fling stops, with the
    /// selection following the middle of the viewport.
    fn interrupt(&mut self) {
        self.center_pending = false;
        if let Some(center) = self.viewport.cancel_inertia() {
            self.follow(center);
        }
    }

    /// What is at `(x, y)` in the library as it was last drawn.
    fn hit(&self, x: u16, y: u16) -> Option<Hit> {
        let drawn = self.drawn?;
        let position = Position::new(x, y);
        if !drawn.area.contains(position) {
            return None;
        }
        if drawn.scrollbar.contains(position) {
            return Some(Hit::Scrollbar);
        }
        let (index, line) = self
            .flat
            .entry_at_line(drawn.top_line + usize::from(y - drawn.area.y))?;
        let entry = self.flat.get(index)?;
        let column = x - drawn.area.x;
        let art_width = match drawn.art.style {
            AlbumArtStyle::LeftOfAlbum => drawn.art.thumbnail.total_width(),
            AlbumArtStyle::BelowAlbum => drawn.art.large.total_width(),
        };
        if drawn.art.beside(entry, line) && column < art_width {
            return Some(Hit::Art(index));
        }
        // The heart ends the track's line and the header's album line.
        let has_heart = match entry {
            LibraryEntry::Track { .. } => true,
            LibraryEntry::GroupHeader { .. } => line == 1,
            LibraryEntry::GroupSpacer { .. } | LibraryEntry::AlbumGap => false,
        };
        if has_heart
            && column < drawn.list_width
            && column >= drawn.list_width.saturating_sub(HEART_HIT_WIDTH)
        {
            return Some(Hit::Heart(index));
        }
        Some(Hit::Entry { index, line })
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
                keys::settings_key().to_string(),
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
    let art = ArtLayout::new(app.config.shared_layout().album_art_style, app.layout.cells);

    if app.library.flat.is_empty() {
        app.library.drawn = None;
        frame.render_widget(super::dim_message("No tracks found", &app.palette), inner);
        return;
    }

    let total_lines = app.library.flat.total_lines();
    let visible_height = inner.height as usize;
    app.library.viewport.layout(visible_height, total_lines);
    if app.library.center_pending {
        app.library.center_on_selection();
    }
    let top_line = app.library.viewport.line();
    let item_offset = app.library.flat.first_on_screen(top_line);

    // The scrollbar column takes the widest scroll label, and the scrollbar
    // a column of its own when the labels don't cover it.
    let indicator_width = app.library.flat.indicator_width().min(inner.width);
    let scrollbar = Rect {
        x: inner.right() - indicator_width,
        width: indicator_width,
        ..inner
    };
    let reserved = indicator_width + u16::from(total_lines > visible_height);
    app.library.drawn = Some(Drawn {
        area: inner,
        top_line,
        list_width: inner.width.saturating_sub(reserved),
        scrollbar,
        art,
    });

    // During a content drag, the underline stays on the row being dragged
    // over.
    let hovered = app.library.drag_selected.or_else(|| {
        let (x, y) = app.panel_mouse_position()?;
        app.library.hit(x, y)?.hovered(&app.library.flat)
    });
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

    let render_ctx = EntryRenderContext {
        list_width: usize::from(inner.width.saturating_sub(reserved)),
        art,
        palette: &app.palette,
        playing_track_id: playing_track_id.as_ref(),
        selected_index: app.library.selected_index,
        hovered,
    };

    // The scroll offset may point into the middle of the first item (a
    // 2-line group header). The List can only render whole items, so clip
    // the lines above the viewport from the first item's text; scrolling
    // then moves with line precision instead of snapping per item, and
    // absolute-line positioning (art, mouse mapping) lines up with the
    // rendered text.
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

    // Rendered without a selection: the items are highlighted by hand, and
    // a selection would make ratatui scroll to keep it visible, fighting
    // the viewport.
    frame.render_widget(List::new(items), inner);

    // Art is drawn over the cells the rows left blank for it.
    let placements = art_placements(flat, item_offset..visible_item_end, top_line, inner, art);
    draw_art(
        frame,
        &placements,
        art,
        &mut app.cover_art_cache,
        app.palette.colors.general.background,
    );

    let marker = playing_position.map(|position| {
        ((position * visible_height as f32) as u16).min(inner.height.saturating_sub(1))
    });
    app.library.viewport.render_scrollbar(
        frame,
        scrollbar,
        total_lines,
        &ScrollbarLook {
            labels: &app.library.flat.scroll_label_rows(visible_height),
            marker,
            ..ScrollbarLook::new(&app.palette)
        },
    );
}

/// Handles `action` with the library focused: navigation and playing the
/// selected track. Any action stops a fling first.
fn handle_action(library: &mut LibraryState, logic: &bc::Logic, action: Action) -> Handled {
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
                logic.request_play_track(track_id, bc::PlayPick::Anchor);
            }
        }
        _ => return Handled::No,
    }
    Handled::Yes
}

impl View for LibraryState {
    fn handle_action(&mut self, cx: &mut ViewContext, action: Action) -> Handled {
        handle_action(self, cx.logic, action)
    }

    /// The wheel scrolls the library, and the selection follows.
    fn wheel(&mut self, _cx: &mut ViewContext, direction: i32, steps: usize) {
        self.interrupt();
        let center = self
            .viewport
            .apply_wheel(direction, steps, self.flat.total_lines());
        self.follow(center);
    }

    /// A press on the scrollbar jumps there, a heart toggles its star, art
    /// opens the art overlay, and anything else is pressed, to play on
    /// release or drag.
    fn press(&mut self, cx: &mut ViewContext, _area: Rect, x: u16, y: u16) -> bool {
        self.interrupt();
        let (Some(drawn), Some(hit)) = (self.drawn, self.hit(x, y)) else {
            return false;
        };
        match hit {
            Hit::Scrollbar => {
                let total_lines = self.flat.total_lines();
                if let Some(center) =
                    self.viewport
                        .press_scrollbar(Some(drawn.scrollbar), total_lines, x, y)
                {
                    self.follow(center);
                }
            }
            Hit::Art(index) => {
                if let Some(id) = self.flat.get(index).and_then(LibraryEntry::cover_art_id) {
                    let (artist, album) = self.flat.group_names(index).unwrap_or_default();
                    cx.requests
                        .push(ViewRequest::OpenOverlay(AlbumArtOverlay::new(
                            id.clone(),
                            artist,
                            album,
                        )));
                }
                return false;
            }
            Hit::Heart(index) => {
                match self.flat.get(index) {
                    Some(LibraryEntry::Track { id, .. }) => {
                        toggle_star(cx.logic, StarTarget::Track(id.clone()));
                    }
                    Some(LibraryEntry::GroupHeader { album_id, .. }) => {
                        toggle_star(cx.logic, StarTarget::Album(album_id.clone()));
                    }
                    _ => {}
                }
                return false;
            }
            // Only tracks play on release, but any entry can start a drag.
            Hit::Entry { index, .. } => self.viewport.press_item(index, y),
        }
        true
    }

    /// A content drag selects the track under the cursor; a scrollbar drag
    /// selects the track at the middle of the viewport.
    fn drag(&mut self, _cx: &mut ViewContext, area: Rect, x: u16, y: u16) {
        let column = self.drawn.map(|drawn| drawn.scrollbar);
        let total_lines = self.flat.total_lines();
        let drag = self.viewport.drag(area, column, total_lines, x, y);
        if let Some(line) = drag.follow() {
            self.follow(line);
            self.drag_selected = Some(self.selected_index);
        }
    }

    /// A click on a track plays it, and a drag that settles selects the
    /// track at the middle of the viewport.
    fn release(&mut self, cx: &mut ViewContext) {
        match self.viewport.release() {
            Release::Click(index) => {
                if let Some(track_id) = self.flat.get(index).and_then(LibraryEntry::track_id) {
                    self.selected_index = index;
                    cx.logic.request_play_track(track_id, bc::PlayPick::Anchor);
                }
            }
            Release::Settled { center } => self.follow(center),
            Release::Idle | Release::InertiaStarted => {}
        }
        self.drag_selected = None;
    }

    /// Advances a fling by a tick. When the fling stops, the selection
    /// follows the middle of the viewport.
    fn tick(&mut self, _cx: &mut ViewContext) -> bool {
        match self.viewport.tick_inertia(self.flat.total_lines()) {
            InertiaTick::Moved => true,
            InertiaTick::Stopped { center } => {
                self.follow(center);
                false
            }
            InertiaTick::Tickless | InertiaTick::Inactive => false,
        }
    }

    fn inertia_active(&self) -> bool {
        self.viewport.inertia_active()
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};
    use smol_str::format_smolstr;
    use unicode_width::UnicodeWidthStr;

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

    fn test_ctx(list_width: usize) -> EntryRenderContext<'static> {
        EntryRenderContext {
            list_width,
            art: ArtLayout::new(AlbumArtStyle::LeftOfAlbum, CellMetrics::default()),
            palette: &PALETTE,
            playing_track_id: None,
            selected_index: 999,
            hovered: None,
        }
    }

    fn test_header(id: &str) -> LibraryEntry {
        LibraryEntry::GroupHeader {
            artist: "artist".into(),
            album: "album".into(),
            year: None,
            added: None,
            duration: 0,
            starred: false,
            album_id: blackbird_core::blackbird_state::AlbumId(id.into()),
            cover_art_id: Some(CoverArtId(id.into())),
        }
    }

    fn test_track(id: &str, index: usize) -> LibraryEntry {
        LibraryEntry::Track {
            id: TrackId(format_smolstr!("{id}-{index}")),
            title: "track".into(),
            artist: None,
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

    fn test_art_layout() -> ArtLayout {
        let column = ArtColumn {
            left_margin: 1,
            cols: 8,
            right_margin: 1,
            rows: 4,
        };
        ArtLayout {
            style: AlbumArtStyle::BelowAlbum,
            thumbnail: column,
            large: column,
        }
    }

    /// The rows of the art drawn for a library with `top_line` on its first
    /// row, and the art's rows hidden above them.
    fn art_rows(flat: &FlatLibrary, top_line: usize) -> (Vec<u16>, u16) {
        let area = Rect::new(0, 0, 20, 10);
        let entries = flat.first_on_screen(top_line)..flat.len();
        let placements = art_placements(flat, entries, top_line, area, test_art_layout());
        assert_eq!(placements.len(), 1);
        let rect = placements[0].rect;
        assert_eq!((rect.x, rect.width), (1, 8));
        ((rect.y..rect.bottom()).collect(), placements[0].hidden_rows)
    }

    /// The scroll offset points one line into the 2-line header: the list
    /// clips the header's first line, so its album line renders at row 0
    /// and the art must start at row 1, aligned with the tracks, without
    /// covering the album line.
    #[test]
    fn test_below_album_art_aligns_with_partially_scrolled_header() {
        let flat = test_flat("a");
        assert_eq!(art_rows(&flat, 1), (vec![1, 2, 3, 4], 0));
    }

    /// A group whose header has scrolled above the viewport still renders
    /// the visible lower portion of its art beside its visible tracks.
    #[test]
    fn test_below_album_art_renders_for_scrolled_off_header() {
        let flat = test_flat("a");
        // Two art rows past the header, so the last two art rows show.
        assert_eq!(art_rows(&flat, 4), (vec![0, 1], 2));
    }

    /// Large art without a graphics protocol is drawn in half blocks from
    /// the art's colours, rather than left blank.
    #[test]
    fn large_art_without_an_image_protocol_is_drawn_in_half_blocks() {
        let mut app = test_app();
        app.config.shared_layout_mut().album_art_style = AlbumArtStyle::BelowAlbum;
        app.logic.replace_library(raw_library(&[("A", &["a1"])]));
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let drawn = app.library.drawn.expect("the library should be drawn");
        let column = drawn.art.large;
        let buffer = terminal.backend().buffer();
        // The art starts below the header, after the art column's margin.
        let (x, y) = (drawn.area.x + column.left_margin, drawn.area.y + 2);
        assert_eq!(buffer[(x, y)].symbol(), "\u{2580}");
    }

    /// Verifies that library track rendering uses two-pass budgeting: duration
    /// and heart are always visible, truncation follows priority (artist → play
    /// count → title), and layout never exceeds `list_width`.
    #[test]
    fn test_track_truncation_priority() {
        let entry = LibraryEntry::Track {
            id: TrackId("t".into()),
            title: "very long track title that should be truncated".into(),
            artist: Some("Artist Name".into()),
            track_number: Some(1),
            disc_number: None,
            duration: Some(245),
            starred: true,
            play_count: Some(42),
            cover_art_id: None,
            track_index_in_group: 0,
        };

        fn make_ctx(list_width: usize) -> EntryRenderContext<'static> {
            test_ctx(list_width)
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
            title: "Short".into(),
            artist: Some("A".into()),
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
            title: "Short".into(),
            artist: Some("Feat".into()),
            track_number: Some(1),
            disc_number: None,
            duration: Some(245),
            starred: true,
            play_count: Some(42),
            cover_art_id: None,
            track_index_in_group: 0,
        };

        let ctx = test_ctx(100);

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
            title: "Hello".into(),
            artist: None,
            track_number: Some(1),
            disc_number: None,
            duration: Some(180),
            starred: false,
            play_count: None,
            cover_art_id: None,
            track_index_in_group: 0,
        };

        let ctx = test_ctx(40);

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

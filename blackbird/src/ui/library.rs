//! The library view: every album and its tracks, in the sort order, as one
//! scrollable list of entries of varying height (see [`FlatLibrary`]), with the albums'
//! cover art beside them and the scroll indicator in the scrollbar column.

use std::{borrow::Cow, ops::Range};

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
    widgets::{List, ListItem},
};
use smallvec::SmallVec;
use unicode_width::UnicodeWidthStr;

use crate::{cover_art::CoverArtCache, keys::Action};

use super::{
    album_art_overlay::AlbumArtOverlay,
    art::Art,
    flat_library::{BuildKey, FlatLibrary, LibraryEntry},
    layout::{ArtColumn, CellMetrics, PAGE_SCROLL_SIZE, TRACK_INDENT},
    palette::{Colors, Palette},
    scroll::{Release, ScrollbarLook, Scroller},
    track_line::{self, PLAYING_INDICATOR, Segment, TrackLine},
    view::{Handled, View, ViewContext, ViewRequest},
    widgets::{dim_message, heart_to_tui, underline},
};

/// Lines past the bottom of the screen whose entries are built too, so that
/// partly visible entries are drawn whole.
const VISIBLE_BUFFER_LINES: usize = 5;

/// The width of the trail at the end of a heart's row: the space before the
/// duration, the duration, the space before the heart, and the heart. The
/// trail's columns are the heart's click target: a single glyph is too small
/// to hit reliably, and a miss to the left of the trail plays the track
/// instead of starring it.
fn heart_trail_width(entry: &LibraryEntry) -> u16 {
    trail_duration(entry).width() as u16 + 3
}

/// The duration string a heart's row shows in its trail, or the empty string
/// if the entry has no duration.
fn trail_duration(entry: &LibraryEntry) -> String {
    match entry {
        LibraryEntry::GroupHeader { duration, .. } => track_line::duration(*duration),
        LibraryEntry::Track { duration, .. } => {
            duration.map(track_line::duration).unwrap_or_default()
        }
        LibraryEntry::GroupSpacer { .. } | LibraryEntry::AlbumGap => String::new(),
    }
}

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
            AlbumArtStyle::BelowAlbum => (self.large, LibraryEntry::HEADER_HEIGHT),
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
            Hit::Entry { index, line } => {
                (flat.get(index)?.heart_line() == Some(line)).then_some(index)
            }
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

/// The end of an entry's line: the duration and the heart, each with a
/// space before it.
fn heart_trail<'a>(
    duration: String,
    duration_color: Color,
    starred: bool,
    hovered: bool,
    palette: &Palette,
) -> Vec<Span<'a>> {
    let (heart, heart_style) =
        heart_to_tui(HeartState::from_interaction(starred, hovered), palette);
    vec![
        Span::raw(" "),
        Span::styled(duration, Style::default().fg(duration_color)),
        Span::raw(" "),
        Span::styled(heart, heart_style),
    ]
}

/// Renders `entry`, at absolute index `i`, into its styled lines. Art is drawn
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
            starred,
            ..
        } => {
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
            let lead = vec![lead()];
            let underline_start = lead.len();
            let line2 = TrackLine {
                lead,
                segments,
                trail: heart_trail(
                    trail_duration(entry),
                    colors.library.album_length,
                    *starred,
                    is_hovered,
                    ctx.palette,
                ),
            };
            let mut line2_spans = line2.into_spans(ctx.list_width);
            if is_hovered {
                underline(&mut line2_spans[underline_start..]);
            }
            Text::from(vec![line1, Line::from(line2_spans)])
        }
        LibraryEntry::Track {
            id,
            title,
            artist,
            track_number,
            disc_number,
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

            let mut lead: Vec<Span<'_>> = Vec::new();
            match ctx.art.style {
                AlbumArtStyle::LeftOfAlbum => {
                    lead.push(Span::raw(" ".repeat(TRACK_INDENT)));
                }
                AlbumArtStyle::BelowAlbum => lead.push(ctx.art_lead(ctx.art.large)),
            }
            let underline_start = lead.len();
            // A track without a number leaves the column blank, so that the
            // titles still line up.
            let track_str = match (disc_number, track_number) {
                (Some(disc), Some(track)) => format!("{disc}.{track}"),
                (None, Some(track)) => track.to_string(),
                (_, None) => String::new(),
            };
            lead.push(Span::styled(
                format!("{track_str:>5} "),
                Style::default().fg(colors.library.track_number),
            ));
            if is_playing {
                lead.push(Span::styled(PLAYING_INDICATOR, playing_style));
            }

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
                    trail_duration(entry),
                    colors.library.track_length,
                    *starred,
                    is_hovered,
                    ctx.palette,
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
    entries: Range<usize>,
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
        let line = self.flat.line_of(self.selected_index);
        self.viewport.center_on(line, self.flat.total_lines());
    }

    /// Whether any line of entry `index` is on screen.
    fn is_index_visible(&self, index: usize) -> bool {
        let start = self.flat.line_of(index);
        let end = self.flat.line_of(index + 1);
        let top = self.viewport.line();
        end > top && start < top + self.viewport.visible_height()
    }

    /// Selects entry `index` with the keyboard, scrolling just far enough to
    /// show it, as lists do.
    fn select(&mut self, index: usize) {
        self.selected_index = index;
        let first_line = self.flat.line_of(index);
        let rows = self.flat.line_of(index + 1) - first_line;
        self.viewport
            .reveal(first_line, rows, self.flat.total_lines());
    }

    /// Selects `track_id`, centring it if it is off screen: a jump, unlike a
    /// keyboard step, can land anywhere. Returns whether the track is in the
    /// library.
    pub fn select_track(&mut self, track_id: &TrackId) -> bool {
        let Some(index) = self.flat.find_track(track_id) else {
            return false;
        };
        self.selected_index = index;
        if !self.is_index_visible(index) {
            self.center_on_selection();
        }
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
    fn follow(&mut self, line: Option<usize>) {
        if let Some(index) = line
            .and_then(|line| self.flat.entry_at_line(line))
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
        let line = self.viewport.cancel_inertia();
        self.follow(line);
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
        if drawn.art.beside(entry, line) && column < drawn.art.column().0.total_width() {
            return Some(Hit::Art(index));
        }
        if entry.heart_line() == Some(line)
            && column < drawn.list_width
            && column >= drawn.list_width.saturating_sub(heart_trail_width(entry))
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

impl View for LibraryState {
    fn title(&self, _cx: &ViewContext) -> Cow<'static, str> {
        " Library ".into()
    }

    fn border_color(&self, colors: &Colors) -> Color {
        colors.library.border
    }

    fn draw(&mut self, frame: &mut Frame, cx: &mut ViewContext, area: Rect, _focused: bool) {
        // The flat library is brought up to date before anything reads it,
        // so a change to the library or the layout shows in this frame.
        self.refresh(cx.logic, cx.layout);
        let art = ArtLayout::new(cx.layout.album_art_style, cx.cells);

        if self.flat.is_empty() {
            self.drawn = None;
            frame.render_widget(dim_message("No tracks found.", cx.palette), area);
            return;
        }

        let total_lines = self.flat.total_lines();
        let visible_height = area.height as usize;
        self.viewport.layout(visible_height, total_lines);
        if self.center_pending {
            self.center_on_selection();
        }
        let top_line = self.viewport.line();
        let item_offset = self.flat.first_on_screen(top_line);

        let indicator_width = self.flat.indicator_width().min(area.width);
        let scrollbar = Rect {
            x: area.right() - indicator_width,
            width: indicator_width,
            ..area
        };
        let reserved = indicator_width + u16::from(self.viewport.needs_scrollbar(total_lines));
        let drawn = Drawn {
            area,
            top_line,
            list_width: area.width.saturating_sub(reserved),
            scrollbar,
            art,
        };
        self.drawn = Some(drawn);

        let hovered = self.drag_selected.or_else(|| {
            let (x, y) = cx.mouse?;
            self.hit(x, y)?.hovered(&self.flat)
        });
        let playing_track_id = cx.logic.get_playing_track_id();
        let playing_position = playing_track_id
            .as_ref()
            .and_then(|id| self.flat.track_position(id));

        let flat = &self.flat;
        let entries = flat.entries();

        let visible_item_end = flat
            .on_screen(top_line..top_line + visible_height + VISIBLE_BUFFER_LINES)
            .end
            .max(item_offset);

        // Art is demanded for a page of entries above and below the
        // viewport, so scrolling doesn't flash placeholder art.
        let nearby =
            flat.on_screen(top_line.saturating_sub(visible_height)..top_line + 2 * visible_height);
        for entry in entries[nearby.start.min(item_offset)..item_offset]
            .iter()
            .chain(&entries[visible_item_end..nearby.end.max(visible_item_end)])
        {
            cx.cover_art.demand_nearby(entry.cover_art_id());
        }

        let render_ctx = EntryRenderContext {
            list_width: usize::from(drawn.list_width),
            art,
            palette: cx.palette,
            playing_track_id: playing_track_id.as_ref(),
            selected_index: self.selected_index,
            hovered,
        };

        // The scroll offset may point into the middle of the first item (a
        // 2-line group header). Ratatui's `List` can only render whole items,
        // so the lines above the viewport are clipped from the first item's
        // text; scrolling then moves with line precision instead of snapping
        // per item, and absolute-line positioning (the art and the mouse)
        // lines up with the rendered text.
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

        // The list is rendered without a selection: the items are
        // highlighted by hand, and a selection would make ratatui scroll to
        // keep it visible, fighting the viewport.
        frame.render_widget(List::new(items), area);

        // The art is drawn over the cells the rows left blank for it, so it
        // must come after the list.
        let placements = art_placements(flat, item_offset..visible_item_end, top_line, area, art);
        draw_art(
            frame,
            &placements,
            art,
            cx.cover_art,
            cx.palette.colors.general.background,
        );

        let marker = playing_position.map(|position| {
            ((position * visible_height as f32) as u16).min(area.height.saturating_sub(1))
        });
        self.viewport.render_scrollbar(
            frame,
            scrollbar,
            total_lines,
            &ScrollbarLook::new(cx.palette)
                .with_labels(&self.flat.scroll_label_rows(visible_height), marker),
        );
    }

    /// Handles `action` with the library focused: navigation and playing
    /// the selected track. Any action stops a fling first.
    fn handle_action(&mut self, cx: &mut ViewContext, action: Action) -> Handled {
        self.interrupt();
        let flat = &self.flat;
        let selected = self.selected_index;
        let last = flat.len().saturating_sub(1);
        let page = PAGE_SCROLL_SIZE;
        match action {
            Action::MoveUp => {
                if let Some(index) = selected
                    .checked_sub(1)
                    .and_then(|i| flat.track_at_or_before(i))
                {
                    self.select(index);
                }
            }
            Action::MoveDown => {
                if let Some(index) = flat.track_at_or_after(selected + 1) {
                    self.select(index);
                }
            }
            Action::PageUp => {
                if let Some(index) = flat.track_at_or_after(selected.saturating_sub(page)) {
                    self.select(index);
                }
            }
            Action::PageDown => {
                if let Some(index) = flat.track_at_or_before((selected + page).min(last)) {
                    self.select(index);
                }
            }
            Action::GotoTop | Action::GotoBottom => {
                let index = if action == Action::GotoTop {
                    flat.track_at_or_after(0)
                } else {
                    flat.track_at_or_before(last)
                };
                if let Some(index) = index {
                    self.selected_index = index;
                    self.center_on_selection();
                }
            }
            Action::Select => {
                if let Some(track_id) = self.selected_track_id() {
                    cx.logic.request_play_track(track_id, bc::PlayPick::Anchor);
                }
            }
            _ => return Handled::No,
        }
        Handled::Yes
    }

    /// The wheel scrolls the library, and the selection follows.
    fn wheel(&mut self, _cx: &mut ViewContext, direction: i32, steps: usize) {
        self.interrupt();
        let center = self
            .viewport
            .apply_wheel(direction, steps, self.flat.total_lines());
        self.follow(Some(center));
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
                let line = self
                    .viewport
                    .press_scrollbar(Some(drawn.scrollbar), total_lines, x, y);
                self.follow(line);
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
                        cx.logic.toggle_track_starred(id);
                    }
                    Some(LibraryEntry::GroupHeader { album_id, .. }) => {
                        cx.logic.toggle_album_starred(album_id);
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
        let line = self.viewport.drag(area, column, total_lines, x, y);
        if line.is_some() {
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
            Release::Follow(line) => self.follow(line),
        }
        self.drag_selected = None;
    }

    /// Advances a fling by a tick. When the fling stops, the selection
    /// follows the middle of the viewport.
    fn tick(&mut self, _cx: &mut ViewContext) -> bool {
        let tick = self.viewport.tick_inertia(self.flat.total_lines());
        self.follow(tick.follow);
        tick.moved
    }

    fn inertia_active(&self) -> bool {
        self.viewport.inertia_active()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use blackbird_core::test_support::raw_library;
    use smol_str::format_smolstr;
    use unicode_width::UnicodeWidthStr;

    use super::*;
    use crate::{
        app::App,
        test_support::test_app,
        ui::{flat_library::tests::flat, view::ViewId},
    };

    static PALETTE: LazyLock<Palette> = LazyLock::new(Palette::default);

    /// Replaces the app's library with the given albums, each an album ID and
    /// its track IDs.
    fn set_library(app: &App, albums: &[(&str, &[&str])]) {
        app.logic.replace_library(raw_library(albums));
    }

    fn refresh(app: &mut App) -> bool {
        app.library.refresh(&app.logic, app.config.shared_layout())
    }

    fn select_track(app: &mut App, track_id: &str) {
        refresh(app);
        assert!(app.library.select_track(&TrackId(track_id.into())));
    }

    fn selected(app: &App) -> Option<String> {
        app.library.selected_track_id().map(|id| id.0.to_string())
    }

    /// The screen row of the selection.
    fn selected_row(app: &App) -> isize {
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
        let total = app.library.flat.total_lines();
        app.library.viewport.layout(10, total);
        let line = app.library.flat.line_of(app.library.selected_index) - 3;
        app.library.viewport.set_line(line, total);
        let row = selected_row(app);

        set_library(app, &[("A", &["a1", "a2"]), ("B", &b)]);
        assert!(refresh(app));

        assert_eq!(selected(app).as_deref(), Some("b20"));
        assert_eq!(selected_row(app), row);
    }

    /// A keyboard step past the bottom row scrolls by a step, as lists do,
    /// rather than re-centring.
    #[test]
    fn a_keyboard_step_past_the_bottom_scrolls_one_row() {
        let mut test_app = test_app();
        let app = &mut *test_app;
        let ids: Vec<String> = (1..=40).map(|i| format!("a{i}")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        set_library(app, &[("A", &ids)]);
        select_track(app, "a1");
        let total = app.library.flat.total_lines();
        app.library.viewport.layout(10, total);
        app.library.viewport.set_line(0, total);
        while selected_row(app) < 9 {
            app.with_view(ViewId::Library, |view, cx| {
                view.handle_action(cx, Action::MoveDown)
            });
        }
        let line = app.library.viewport.line();

        app.with_view(ViewId::Library, |view, cx| {
            view.handle_action(cx, Action::MoveDown)
        });

        assert_eq!(selected_row(app), 9);
        assert_eq!(app.library.viewport.line(), line + 1);
    }

    /// The wheel selects the line that a jump centres on, so a step after a
    /// jump moves the selection by a step.
    #[test]
    fn a_wheel_step_after_a_jump_moves_the_selection_by_a_step() {
        let mut test_app = test_app();
        let app = &mut *test_app;
        let ids: Vec<String> = (1..=60).map(|i| format!("a{i}")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        set_library(app, &[("A", &ids)]);
        refresh(app);
        let total = app.library.flat.total_lines();
        app.library.viewport.layout(10, total);
        select_track(app, "a30");

        app.with_view(ViewId::Library, |view, cx| view.wheel(cx, 1, 1));

        assert_eq!(selected(app).as_deref(), Some("a31"));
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
        app.render(80, 24);
        assert_eq!(app.library.flat.len(), 4);

        app.config.shared_layout_mut().album_art_style = AlbumArtStyle::BelowAlbum;
        app.render(80, 24);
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
            album_id: AlbumId(id.into()),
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
        let buffer = app.render(60, 20);
        let drawn = app.library.drawn.expect("the library should be drawn");
        let column = drawn.art.large;
        // The art starts below the header, after the art column's margin.
        let (x, y) = (drawn.area.x + column.left_margin, drawn.area.y + 2);
        assert_eq!(buffer[(x, y)].symbol(), "\u{2580}");
    }

    fn track_entry(artist: Option<&str>, play_count: Option<u64>) -> LibraryEntry {
        LibraryEntry::Track {
            id: TrackId("t".into()),
            title: "Title".into(),
            artist: artist.map(Into::into),
            track_number: Some(1),
            disc_number: None,
            duration: Some(245),
            starred: true,
            play_count,
            cover_art_id: None,
            track_index_in_group: 0,
        }
    }

    fn track_text(entry: &LibraryEntry, list_width: usize) -> String {
        let text = render_library_entry(entry, 0, &test_ctx(list_width));
        let line: String = text.lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(line.width(), list_width, "the line should fill its width");
        line
    }

    /// As a track line narrows, the artist goes first, then the play count,
    /// and then the title's width, while the duration and the heart stay.
    #[test]
    fn a_narrowing_track_line_gives_up_the_artist_then_the_play_count_then_the_title() {
        let entry = track_entry(Some("Artist"), Some(42));
        let lead = "         1 ";
        for (width, middle) in [
            (33, "Title 42 Artist"),
            (30, "Title 42 Art"),
            (26, "Title 42"),
            (24, "Title "),
            (20, "Ti"),
        ] {
            assert_eq!(
                track_text(&entry, width),
                format!("{lead}{middle} 4:05 \u{2665}"),
                "at width {width}"
            );
        }
    }

    /// The artist is right-aligned against the duration, with the padding
    /// between it and the title.
    #[test]
    fn the_artist_ends_where_the_duration_begins() {
        let entry = track_entry(Some("Artist"), Some(42));
        assert_eq!(
            track_text(&entry, 40),
            "         1 Title 42        Artist 4:05 \u{2665}"
        );
    }

    /// A track the server gives no number has none made up for it, with a
    /// disc number or without, and its title still lines up.
    #[test]
    fn a_track_without_a_number_leaves_the_column_blank() {
        for (disc, track, column) in [
            (Some(1), Some(2), "  1.2 "),
            (Some(1), None, "      "),
            (None, None, "      "),
        ] {
            let mut entry = track_entry(None, None);
            if let LibraryEntry::Track {
                disc_number,
                track_number,
                ..
            } = &mut entry
            {
                (*disc_number, *track_number) = (disc, track);
            }
            assert_eq!(
                track_text(&entry, 30),
                format!("     {column}Title        4:05 \u{2665}")
            );
        }
    }

    /// Without an artist, the padding goes after the title.
    #[test]
    fn a_track_without_an_artist_or_play_count_pads_after_the_title() {
        let entry = track_entry(None, None);
        assert_eq!(
            track_text(&entry, 30),
            "         1 Title        4:05 \u{2665}"
        );
    }

    /// The heart's click target is the whole trail it is drawn on — the
    /// space, the duration, the space, and the heart — on a track's row and
    /// on a header's album line: every column of the trail stars the entry,
    /// and the column left of it plays.
    #[test]
    fn the_heart_hit_target_is_the_whole_trail_it_is_drawn_on() {
        let mut test_app = test_app();
        {
            let app = &mut *test_app;
            app.logic
                .replace_library(raw_library(&[("A", &["a1", "a2"])]));
            app.logic.toggle_track_starred(&TrackId("a1".into()));
        }
        let buffer = test_app.render(80, 24);
        let drawn = test_app.library.drawn.expect("the library should be drawn");
        let flat = test_app.library.flat();
        let row_of = |index: usize| {
            drawn.area.y + u16::try_from(flat.line_of(index) - drawn.top_line).unwrap()
        };

        let track = flat.find_track(&TrackId("a1".into())).unwrap();
        let row = row_of(track);
        let trail = " 3:00 \u{2665}";
        let text: String = (drawn.area.x..drawn.area.x + drawn.list_width)
            .map(|x| buffer[(x, row)].symbol())
            .collect();
        assert!(
            text.ends_with(trail),
            "the row should end with its trail: {text:?}"
        );
        let trail_start = drawn.list_width - trail.width() as u16;
        for column in trail_start..drawn.list_width {
            assert_eq!(
                test_app.library.hit(drawn.area.x + column, row),
                Some(Hit::Heart(track)),
                "column {column} of the trail should be the heart's target"
            );
        }
        assert_eq!(
            test_app.library.hit(drawn.area.x + trail_start - 1, row),
            Some(Hit::Entry {
                index: track,
                line: 0
            }),
            "the column left of the trail should play the track"
        );

        // The header's album line carries its heart too, on its own trail.
        let album_line = row_of(0) + 1;
        for column in trail_start..drawn.list_width {
            assert_eq!(
                test_app.library.hit(drawn.area.x + column, album_line),
                Some(Hit::Heart(0)),
                "column {column} of the album line's trail should be the heart's target"
            );
        }
        assert_eq!(
            test_app
                .library
                .hit(drawn.area.x + trail_start - 1, album_line),
            Some(Hit::Entry { index: 0, line: 1 }),
        );
    }

    /// A track without a duration shows a trail of its spaces and the heart,
    /// and those columns are the heart's target.
    #[test]
    fn a_track_without_a_duration_still_has_heart_columns() {
        let mut test_app = test_app();
        {
            let app = &mut *test_app;
            let mut raw = raw_library(&[("A", &["a1"])]);
            raw.tracks.get_mut(&TrackId("a1".into())).unwrap().duration = None;
            app.logic.replace_library(raw);
        }
        test_app.render(80, 24);
        let drawn = test_app.library.drawn.expect("the library should be drawn");
        let flat = test_app.library.flat();
        let track = flat.find_track(&TrackId("a1".into())).unwrap();
        let row = drawn.area.y + u16::try_from(flat.line_of(track) - drawn.top_line).unwrap();
        let trail_start = drawn.list_width - 3;
        for column in trail_start..drawn.list_width {
            assert_eq!(
                test_app.library.hit(drawn.area.x + column, row),
                Some(Hit::Heart(track)),
            );
        }
        assert_eq!(
            test_app.library.hit(drawn.area.x + trail_start - 1, row),
            Some(Hit::Entry {
                index: track,
                line: 0
            }),
        );
    }

    /// The trail's width is its duration's, whatever the duration's format,
    /// plus the two spaces and the heart around it.
    #[test]
    fn the_trail_width_covers_every_duration_format() {
        let mut track = track_entry(None, None);
        assert_eq!(heart_trail_width(&track), 7); // "4:05".
        if let LibraryEntry::Track { duration, .. } = &mut track {
            *duration = Some(3661);
        }
        assert_eq!(heart_trail_width(&track), 10); // "1:01:01".
        if let LibraryEntry::Track { duration, .. } = &mut track {
            *duration = None;
        }
        assert_eq!(heart_trail_width(&track), 3);
        assert_eq!(heart_trail_width(&test_header("a")), 7); // "0:00".
    }
}

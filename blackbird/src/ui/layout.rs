//! Screen geometry shared by drawing and input: the main vertical split, the
//! sidebar and settings columns, and the art, overlay, and library geometry.
//! The per-frame plan built from these lives in
//! [`frame_layout`](super::frame_layout).

use blackbird_client_shared::config::SidebarPosition;
use ratatui::layout::{Constraint, Direction, Layout, Rect, Size};

use crate::cover_art::THUMBNAIL_GRID_SIZE;

// ── Main vertical layout ────────────────────────────────────────────────────

pub const NOW_PLAYING_HEIGHT: u16 = 2;
pub const SCRUB_BAR_HEIGHT: u16 = 1;
pub const INLINE_LYRICS_HEIGHT: u16 = 3;
pub const CONTENT_MIN_HEIGHT: u16 = 3;
pub const HELP_BAR_HEIGHT: u16 = 1;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MainLayout {
    pub now_playing: Rect,
    pub scrub_bar: Rect,
    pub content: Rect,
    pub help_bar: Rect,
}

pub fn split_main(area: Rect) -> MainLayout {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(NOW_PLAYING_HEIGHT),
            Constraint::Length(SCRUB_BAR_HEIGHT),
            Constraint::Min(CONTENT_MIN_HEIGHT),
            Constraint::Length(HELP_BAR_HEIGHT),
        ])
        .split(area);
    MainLayout {
        now_playing: chunks[0],
        scrub_bar: chunks[1],
        content: chunks[2],
        help_bar: chunks[3],
    }
}

/// Computes the bottom-panel rect for inline lyrics, anchored to the bottom of
/// the content area just above the help bar. Returns `None` if the content area
/// is too small.
pub fn inline_lyrics_rect(content: Rect) -> Option<Rect> {
    if content.height < INLINE_LYRICS_HEIGHT {
        return None;
    }
    Some(Rect::new(
        content.x,
        content.y + content.height - INLINE_LYRICS_HEIGHT,
        content.width,
        INLINE_LYRICS_HEIGHT,
    ))
}

/// Splits `content` vertically into `(main, inline_lyrics)`. When inline
/// lyrics are shown they render as a panel at the bottom that cuts into the
/// main content's height (not an overlay). Returns `None` for the lyrics area
/// when the content is too small.
pub fn split_inline_lyrics(content: Rect) -> (Rect, Option<Rect>) {
    let Some(lyrics) = inline_lyrics_rect(content) else {
        return (content, None);
    };
    let main = Rect::new(content.x, content.y, content.width, lyrics.y - content.y);
    (main, Some(lyrics))
}

// ── Sidebar column ──────────────────────────────────────────────────────────

/// Minimum width of the sidebar in terminal columns.
pub const SIDEBAR_MIN_WIDTH: u16 = 10;
/// Width of the separator border between the sidebar and main content.
pub const SIDEBAR_BORDER_WIDTH: u16 = 1;
/// Extra columns beside the border, on the sidebar's side, that count as a
/// drag handle, so the 1-column border is easier to grab.
pub const SIDEBAR_DRAG_TOLERANCE: u16 = 2;

/// The result of splitting the content area with an optional sidebar.
pub struct ContentLayout {
    /// The main content area (library, search, queue, etc.).
    pub main: Rect,
    /// The sidebar rect, if a sidebar is shown.
    pub sidebar: Option<Rect>,
    /// The 1-column border between sidebar and main content, for drag hit-testing.
    pub border: Option<Rect>,
}

/// Clamps a configured sidebar width to what fits in a content area
/// `content_width` columns wide: `[SIDEBAR_MIN_WIDTH, content_width / 2]`,
/// and never so wide that the border doesn't fit. Shared by the layout and
/// the border drag, so a dragged border lands where it is drawn.
pub(crate) fn clamp_sidebar_width(content_width: u16, sidebar_width: u16) -> u16 {
    let max_width = (content_width / 2).max(SIDEBAR_MIN_WIDTH);
    sidebar_width
        .clamp(SIDEBAR_MIN_WIDTH, max_width)
        .min(content_width.saturating_sub(SIDEBAR_BORDER_WIDTH))
}

/// The sidebar width that puts the border between the sidebar and the main
/// content at column `x`, clamped as the layout clamps it.
pub(crate) fn sidebar_width_from_drag(content: Rect, position: SidebarPosition, x: u16) -> u16 {
    let raw = match position {
        // [sidebar][border][main]: the border is at `content.x + width`.
        SidebarPosition::Left => x.saturating_sub(content.x),
        // [main][border][sidebar]: the border is one column before the
        // sidebar, which ends at the right edge.
        SidebarPosition::Right => content.right().saturating_sub(x + SIDEBAR_BORDER_WIDTH),
    };
    clamp_sidebar_width(content.width, raw)
}

/// Splits the content area into a main region and an optional sidebar.
///
/// For `Left`/`Right`, carves out the sidebar and a 1-column separator border.
/// The sidebar width is clamped to `[SIDEBAR_MIN_WIDTH, content.width / 2]`.
pub fn split_content_with_sidebar(
    content: Rect,
    position: SidebarPosition,
    sidebar_width: u16,
) -> ContentLayout {
    let sidebar_w = clamp_sidebar_width(content.width, sidebar_width);

    // If there isn't enough room for sidebar + border + at least 1 column of
    // main content, skip the sidebar.
    let total_sidebar = sidebar_w + SIDEBAR_BORDER_WIDTH;
    if total_sidebar >= content.width {
        return ContentLayout {
            main: content,
            sidebar: None,
            border: None,
        };
    }

    match position {
        SidebarPosition::Left => {
            let sidebar = Rect::new(content.x, content.y, sidebar_w, content.height);
            let border = Rect::new(
                content.x + sidebar_w,
                content.y,
                SIDEBAR_BORDER_WIDTH,
                content.height,
            );
            let main = Rect::new(
                content.x + total_sidebar,
                content.y,
                content.width - total_sidebar,
                content.height,
            );
            ContentLayout {
                main,
                sidebar: Some(sidebar),
                border: Some(border),
            }
        }
        SidebarPosition::Right => {
            let main_width = content.width - total_sidebar;
            let main = Rect::new(content.x, content.y, main_width, content.height);
            let border = Rect::new(
                content.x + main_width,
                content.y,
                SIDEBAR_BORDER_WIDTH,
                content.height,
            );
            let sidebar = Rect::new(
                content.x + main_width + SIDEBAR_BORDER_WIDTH,
                content.y,
                sidebar_w,
                content.height,
            );
            ContentLayout {
                main,
                sidebar: Some(sidebar),
                border: Some(border),
            }
        }
    }
}

// ── Settings panel ──────────────────────────────────────────────────────────

/// The settings panel minimum and reserved library-preview widths.
const SETTINGS_SIDEBAR_MIN_WIDTH: u16 = 20;

/// The width of the settings panel for a given main-column width and
/// configured value. Clamps the configured width into `[20, max(20,
/// area_width - 20)]` so the panel never collapses below 20 columns and
/// always leaves at least 20 columns for the library preview to the right.
/// At terminal widths below 40 the 20-column preview minimum cannot be fully
/// met (20 settings + 19 preview = 39, and the settings panel itself must
/// stay at least 20), so the preview floor is the remainder. This single
/// clamp is shared by the layout and the border drag.
pub(crate) fn settings_width(area_width: u16, configured: u16) -> u16 {
    let max = area_width.saturating_sub(SETTINGS_SIDEBAR_MIN_WIDTH);
    configured.clamp(
        SETTINGS_SIDEBAR_MIN_WIDTH,
        max.max(SETTINGS_SIDEBAR_MIN_WIDTH),
    )
}

// ── Cell metrics ────────────────────────────────────────────────────────────

/// Default half-block pixel aspect ratio (width / height) used when the
/// terminal does not report pixel dimensions. Empirically tuned for Windows
/// Terminal with Iosevka.
const DEFAULT_HALF_BLOCK_RATIO: f64 = 10.0 / 13.0;

/// The terminal's cell geometry, which the art geometry follows so that art
/// keeps its proportions whatever the font. The draw measures it once per
/// frame into the [`FrameLayout`](super::frame_layout::FrameLayout), so the
/// art follows font and window changes without querying the terminal for
/// every use.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CellMetrics {
    /// The aspect ratio (width / height) of a half-block pixel. A half-block
    /// pixel occupies one column and half a row, so it is `cell_width ×
    /// (cell_height / 2)`; this converts between column counts and
    /// half-block row counts.
    pub half_block_ratio: f64,
    /// The size of a cell in pixels, when the terminal reports it.
    pub cell_pixel_size: Option<(u16, u16)>,
}

impl Default for CellMetrics {
    /// The metrics of a terminal that reports no pixel dimensions.
    fn default() -> Self {
        Self {
            half_block_ratio: DEFAULT_HALF_BLOCK_RATIO,
            cell_pixel_size: None,
        }
    }
}

impl CellMetrics {
    /// Measures the terminal's cells from its reported window size.
    pub fn measure() -> Self {
        let Some(ws) = crossterm::terminal::window_size()
            .ok()
            .filter(|ws| ws.width != 0 && ws.height != 0 && ws.columns != 0 && ws.rows != 0)
        else {
            return Self::default();
        };
        let char_width = f64::from(ws.width) / f64::from(ws.columns);
        let char_height = f64::from(ws.height) / f64::from(ws.rows);
        let (cell_width, cell_height) = (ws.width / ws.columns, ws.height / ws.rows);
        Self {
            half_block_ratio: 2.0 * char_width / char_height,
            cell_pixel_size: (cell_width != 0 && cell_height != 0)
                .then_some((cell_width, cell_height)),
        }
    }

    /// The columns that show `pixel_rows` rows of a square image in half
    /// blocks with correct proportions, at least `pixel_rows` and at most
    /// twice that.
    fn square_art_cols(self, pixel_rows: u16) -> u16 {
        (f64::from(pixel_rows) / self.half_block_ratio)
            .round()
            .clamp(f64::from(pixel_rows), f64::from(pixel_rows) * 2.0) as u16
    }
}

// ── Album art overlay ───────────────────────────────────────────────────────

/// Fraction of the terminal width used for the album art overlay.
pub const OVERLAY_WIDTH_FRACTION: f32 = 0.9;
pub const OVERLAY_MIN_WIDTH: u16 = 10;
/// The columns, and the rows, the overlay's border takes around the art.
pub const OVERLAY_BORDER_OVERHEAD: u16 = 2;
pub const OVERLAY_X_BUTTON_OFFSET: u16 = 4;

/// Computes the overlay rectangle within `area` (the area the overlay may
/// cover), preserving the source image's aspect ratio.
///
/// `aspect_ratio` is the source image's height / width (1.0 for square).
pub fn overlay_rect(area: Rect, aspect_ratio: f64, cells: CellMetrics) -> Rect {
    let max_height = area.height;
    if max_height < OVERLAY_BORDER_OVERHEAD + 1 || area.width < OVERLAY_MIN_WIDTH {
        return Rect::new(area.x, area.y, OVERLAY_MIN_WIDTH.min(area.width), 0);
    }

    // Combine image aspect ratio with the half-block correction so the art
    // appears with correct proportions regardless of the terminal font.
    let corrected_ratio = aspect_ratio * cells.half_block_ratio;

    // Start with the width-based sizing.
    let mut overlay_width = ((area.width as f32) * OVERLAY_WIDTH_FRACTION) as u16;
    overlay_width = overlay_width.max(OVERLAY_MIN_WIDTH).min(area.width);
    let art_cols = overlay_width.saturating_sub(OVERLAY_BORDER_OVERHEAD) as usize;

    // Derive art height from the corrected aspect ratio.
    let art_pixel_rows = ((art_cols as f64) * corrected_ratio).ceil() as usize;
    let art_term_rows = art_pixel_rows.div_ceil(2);
    let mut overlay_height = art_term_rows as u16 + OVERLAY_BORDER_OVERHEAD;

    // If too tall for the available space, constrain by height and shrink
    // the width so the aspect ratio is still correct.
    if overlay_height > max_height {
        overlay_height = max_height;
        let art_term_rows = overlay_height.saturating_sub(OVERLAY_BORDER_OVERHEAD) as usize;
        let art_pixel_rows = art_term_rows * 2;
        let art_cols = ((art_pixel_rows as f64) / corrected_ratio).floor() as usize;
        overlay_width = (art_cols as u16 + OVERLAY_BORDER_OVERHEAD)
            .max(OVERLAY_MIN_WIDTH)
            .min(area.width);
    }

    let overlay_x = area.x + (area.width.saturating_sub(overlay_width)) / 2;
    let overlay_y = area.y + (max_height.saturating_sub(overlay_height)) / 2;
    Rect::new(overlay_x, overlay_y, overlay_width, overlay_height)
}

// ── Art column geometry ─────────────────────────────────────────────────────

/// Number of terminal rows for the large art displayed beside tracks in
/// `BelowAlbum` mode. Each terminal row encodes 2 pixel rows via half-blocks.
pub const LARGE_ART_TERM_ROWS: usize = 8;

/// Horizontal and vertical geometry of an art column: a left margin, the art
/// cells themselves, a right margin, and the art height in terminal rows.
///
/// Construct one per draw and use it for every cell the art touches — the
/// blank reservation spans inside list rows, the `Rect` an image widget is
/// placed over, and mouse hit-testing — so those call sites can never
/// disagree about where the art is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtColumn {
    /// Columns of padding before the art.
    pub left_margin: u16,
    /// Columns the art itself occupies.
    pub cols: u16,
    /// Columns of padding between the art and the following text.
    pub right_margin: u16,
    /// Terminal rows the art occupies.
    pub rows: u16,
}

impl ArtColumn {
    /// The thumbnail art column, used by the now-playing bar and
    /// `LeftOfAlbum` group headers: the thumbnail's colour grid, two pixel
    /// rows to a terminal row.
    pub fn thumbnail(cells: CellMetrics) -> Self {
        let pixel_rows = THUMBNAIL_GRID_SIZE as u16;
        Self {
            left_margin: 1,
            cols: cells.square_art_cols(pixel_rows),
            right_margin: 1,
            rows: pixel_rows / 2,
        }
    }

    /// The large art column beside tracks in `BelowAlbum` mode.
    pub fn large(cells: CellMetrics) -> Self {
        Self {
            left_margin: 1,
            cols: cells.square_art_cols(LARGE_ART_TERM_ROWS as u16 * 2),
            right_margin: 1,
            rows: LARGE_ART_TERM_ROWS as u16,
        }
    }

    /// The total width of the column, margins included.
    pub fn total_width(&self) -> u16 {
        self.left_margin + self.cols + self.right_margin
    }

    /// The art dimensions in character cells, for sizing image protocols.
    pub fn size(&self) -> Size {
        Size::new(self.cols, self.rows)
    }

    /// The `Rect` the art cells occupy when the art's top row is at `y`
    /// inside `area`, clipped to `area`.
    pub fn rect(&self, area: Rect, y: u16) -> Rect {
        Rect::new(area.x + self.left_margin, y, self.cols, self.rows).intersection(area)
    }
}

// ── Library geometry ────────────────────────────────────────────────────────

pub const TRACK_INDENT: usize = 5;

// ── Interaction constants ───────────────────────────────────────────────────

pub const PAGE_SCROLL_SIZE: usize = 20;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_right_carves_sidebar_from_right() {
        let content = Rect::new(0, 0, 80, 24);
        let layout = split_content_with_sidebar(content, SidebarPosition::Right, 30);
        let sidebar = layout.sidebar.expect("sidebar should exist");
        let border = layout.border.expect("border should exist");
        // Sidebar is on the right: total = sidebar(30) + border(1) = 31.
        // main_width = 80 - 31 = 49. Border at x=49. Sidebar at x=50.
        assert_eq!(sidebar.x, 50);
        assert_eq!(sidebar.width, 30);
        assert_eq!(sidebar.height, 24);
        // Border is 1 column to the left of the sidebar.
        assert_eq!(border.x, 49);
        assert_eq!(border.width, 1);
        // Main content is narrower.
        assert_eq!(layout.main.x, 0);
        assert_eq!(layout.main.width, 49);
        assert!(layout.main.width < content.width);
    }

    #[test]
    fn split_left_carves_sidebar_from_left() {
        let content = Rect::new(0, 0, 80, 24);
        let layout = split_content_with_sidebar(content, SidebarPosition::Left, 20);
        let sidebar = layout.sidebar.expect("sidebar should exist");
        let border = layout.border.expect("border should exist");
        // Sidebar is on the left: x = 0, width = 20.
        assert_eq!(sidebar.x, 0);
        assert_eq!(sidebar.width, 20);
        // Border is 1 column to the right of the sidebar.
        assert_eq!(border.x, 20);
        assert_eq!(border.width, 1);
        // Main content starts after sidebar + border.
        assert_eq!(layout.main.x, 21);
        assert_eq!(layout.main.width, 59);
    }

    #[test]
    fn split_clamps_sidebar_width() {
        let content = Rect::new(0, 0, 80, 24);
        // Request way more than half — should clamp to content.width / 2 = 40.
        let layout = split_content_with_sidebar(content, SidebarPosition::Right, 100);
        let sidebar = layout.sidebar.expect("sidebar should exist");
        assert_eq!(sidebar.width, 40);
        // Request below minimum — should clamp to 10.
        let layout = split_content_with_sidebar(content, SidebarPosition::Right, 3);
        let sidebar = layout.sidebar.expect("sidebar should exist");
        assert_eq!(sidebar.width, SIDEBAR_MIN_WIDTH);
    }

    /// A dragged width re-lays out with the border under the cursor, for
    /// either side, as long as the width is within the clamp.
    #[test]
    fn sidebar_drag_puts_the_border_under_the_cursor() {
        let content = Rect::new(3, 0, 80, 24);
        for position in [SidebarPosition::Left, SidebarPosition::Right] {
            for x in [20_u16, 30, 50, 60] {
                let width = sidebar_width_from_drag(content, position, x);
                let border = split_content_with_sidebar(content, position, width)
                    .border
                    .expect("border should exist");
                if width > SIDEBAR_MIN_WIDTH && width < content.width / 2 {
                    assert_eq!(border.x, x, "{position:?} dragged to {x}");
                }
            }
            // Far out of range clamps to the same widths the layout uses.
            let past_main = match position {
                SidebarPosition::Left => 200,
                SidebarPosition::Right => 0,
            };
            assert_eq!(
                sidebar_width_from_drag(content, position, past_main),
                content.width / 2
            );
        }
    }

    #[test]
    fn split_skips_sidebar_when_too_narrow() {
        let content = Rect::new(0, 0, 10, 24);
        let layout = split_content_with_sidebar(content, SidebarPosition::Right, 30);
        // Not enough room for sidebar + border + at least 1 column of main.
        assert!(layout.sidebar.is_none());
        assert!(layout.border.is_none());
        assert_eq!(layout.main, content);
    }
}

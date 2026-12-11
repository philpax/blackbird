//! Cover art drawn into cells: half-block rows from a colour grid, and the
//! art widget every piece of cover art on screen is drawn with.

use std::sync::Arc;

use blackbird_client_shared::cover_art_cache::Resolution;
use blackbird_core::blackbird_state::CoverArtId;
use ratatui::{
    Frame,
    layout::{Rect, Size},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};
use ratatui_image::{
    Image,
    protocol::Protocol,
    sliced::{SignedPosition, SlicedImage, SlicedProtocol},
};

use crate::cover_art::{ArtColorGrid, CoverArtCache};

use super::layout::ArtColumn;

/// Terminal row `row` of `grid` as half blocks: the upper half shows grid
/// row `2 * row` and the lower half the row after it, with the grid's
/// columns stretched (or squeezed) to `cols` by nearest neighbour. Halves
/// past the end of the grid show `background`.
pub(crate) fn halfblock_row(
    grid: &ArtColorGrid,
    row: usize,
    cols: usize,
    background: Color,
) -> Vec<Span<'static>> {
    let color = |grid_row: usize, col: usize| {
        grid.colors
            .get(grid_row)
            .and_then(|colors| colors.get(col * grid.cols() / cols.max(1)))
            .copied()
            .unwrap_or(background)
    };
    (0..cols)
        .map(|col| {
            Span::styled(
                "\u{2580}",
                Style::default()
                    .fg(color(row * 2, col))
                    .bg(color(row * 2 + 1, col)),
            )
        })
        .collect()
}

/// The image an [`Art`] draws through a graphics protocol.
enum ArtImage {
    /// An image drawn whole, or not at all.
    Fixed(Arc<Protocol>),
    /// An image that can be drawn in part, with rows scrolled off its top.
    Sliced(Arc<SlicedProtocol>),
}

/// Cover art for one place on screen: the image through a graphics protocol
/// when one is ready for it, and its colour grid in half blocks otherwise,
/// decided per image. The library's thumbnails and large art, the
/// now-playing thumbnail, and the overlay are all drawn by it.
pub(crate) struct Art {
    image: Option<ArtImage>,
    colors: Arc<ArtColorGrid>,
}

impl Art {
    /// The thumbnail of `cover_art_id` in `column`, requesting what isn't
    /// loaded yet.
    pub fn thumbnail(
        cache: &mut CoverArtCache,
        cover_art_id: Option<&CoverArtId>,
        column: ArtColumn,
    ) -> Self {
        Self {
            image: cache
                .protocol(cover_art_id, Resolution::Library, column.size())
                .map(ArtImage::Fixed),
            colors: cache.thumbnail_colors(cover_art_id),
        }
    }

    /// The large art of `cover_art_id` in `column`, beside an album's
    /// tracks, requesting what isn't loaded yet.
    pub fn large(
        cache: &mut CoverArtCache,
        cover_art_id: Option<&CoverArtId>,
        column: ArtColumn,
    ) -> Self {
        let (colors, _loading) = cache.art_grid(
            cover_art_id,
            usize::from(column.cols),
            usize::from(column.rows) * 2,
            Resolution::Library,
        );
        Self {
            image: cache
                .sliced_protocol(cover_art_id, column.size())
                .map(ArtImage::Sliced),
            colors,
        }
    }

    /// The full-resolution art of `cover_art_id` filling `size` cells, as
    /// the album art overlay shows it, with whether the full resolution is
    /// still loading.
    pub fn full(
        cache: &mut CoverArtCache,
        cover_art_id: Option<&CoverArtId>,
        size: Size,
    ) -> (Self, bool) {
        let (colors, loading) = cache.art_grid(
            cover_art_id,
            usize::from(size.width),
            usize::from(size.height) * 2,
            Resolution::Full,
        );
        let image = cache
            .protocol(cover_art_id, Resolution::Full, size)
            .map(ArtImage::Fixed);
        (Self { image, colors }, loading)
    }

    /// Draws the art into `area`, the cells it occupies on screen, with its
    /// first `hidden_rows` rows scrolled off above `area`. An image that
    /// can't be drawn in part is drawn in half blocks while partly hidden.
    pub fn draw(&self, frame: &mut Frame, area: Rect, hidden_rows: u16, background: Color) {
        if area.is_empty() {
            return;
        }
        match &self.image {
            Some(ArtImage::Fixed(protocol)) if hidden_rows == 0 => {
                frame.render_widget(Clear, area);
                frame.render_widget(Image::new(protocol).allow_clipping(true), area);
                return;
            }
            Some(ArtImage::Sliced(protocol)) => {
                let position = SignedPosition {
                    x: 0,
                    y: -(hidden_rows as i16),
                };
                frame.render_widget(SlicedImage::new(protocol, position), area);
                return;
            }
            Some(ArtImage::Fixed(_)) | None => {}
        }
        for row in 0..area.height {
            let spans = halfblock_row(
                &self.colors,
                usize::from(hidden_rows + row),
                usize::from(area.width),
                background,
            );
            frame.render_widget(
                Paragraph::new(Line::from(spans)),
                Rect {
                    y: area.y + row,
                    height: 1,
                    ..area
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halfblocks_stack_two_grid_rows_and_stretch_the_columns() {
        let grid = ArtColorGrid {
            colors: vec![
                vec![Color::Red, Color::Green],
                vec![Color::Blue, Color::Yellow],
                vec![Color::White, Color::Black],
            ],
        };
        let row = halfblock_row(&grid, 0, 4, Color::Reset);
        let colors: Vec<_> = row.iter().map(|s| (s.style.fg, s.style.bg)).collect();
        assert_eq!(
            colors,
            [
                (Some(Color::Red), Some(Color::Blue)),
                (Some(Color::Red), Some(Color::Blue)),
                (Some(Color::Green), Some(Color::Yellow)),
                (Some(Color::Green), Some(Color::Yellow)),
            ]
        );
        // The grid's last row has no row below it.
        let row = halfblock_row(&grid, 1, 2, Color::Magenta);
        assert_eq!(row[0].style.fg, Some(Color::White));
        assert_eq!(row[0].style.bg, Some(Color::Magenta));
    }
}

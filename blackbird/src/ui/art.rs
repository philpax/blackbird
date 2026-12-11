//! Cover art drawn into cells: half-block rows from a colour grid, and the
//! thumbnail widget used by the library's group headers and the now-playing
//! bar.

use std::sync::Arc;

use blackbird_client_shared::cover_art_cache::Resolution;
use blackbird_core::blackbird_state::CoverArtId;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};
use ratatui_image::{Image, protocol::Protocol};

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

/// A cover art thumbnail: the image through a graphics protocol when one is
/// ready, and its colour grid in half blocks otherwise.
pub(crate) struct Thumbnail {
    protocol: Option<Arc<Protocol>>,
    colors: Arc<ArtColorGrid>,
}

impl Thumbnail {
    /// The thumbnail of `cover_art_id`, requesting what isn't loaded yet.
    pub fn new(cache: &mut CoverArtCache, cover_art_id: Option<&CoverArtId>) -> Self {
        Self {
            protocol: cache.protocol(
                cover_art_id,
                Resolution::Library,
                ArtColumn::thumbnail().size(),
            ),
            colors: cache.thumbnail_colors(cover_art_id),
        }
    }

    /// Draws the thumbnail into `area`, the thumbnail column's art cells
    /// (see [`ArtColumn::rect`]), with its first `hidden_rows` rows scrolled
    /// off above `area`. An image can't be drawn in part, so a partly hidden
    /// thumbnail is drawn in half blocks.
    pub fn draw(&self, frame: &mut Frame, area: Rect, hidden_rows: u16, background: Color) {
        if let Some(protocol) = self.protocol.as_ref().filter(|_| hidden_rows == 0) {
            frame.render_widget(Clear, area);
            frame.render_widget(Image::new(protocol), area);
            return;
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

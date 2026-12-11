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
fn halfblock_row(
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

/// What an [`Art`] draws.
enum ArtImage {
    /// An image drawn whole through a graphics protocol, with the colour
    /// grid drawn in half blocks in its place while the image is partly
    /// hidden. Art that is never partly hidden has no grid, and draws
    /// nothing while partly hidden.
    Fixed {
        protocol: Arc<Protocol>,
        partly_hidden: Option<Arc<ArtColorGrid>>,
    },
    /// An image drawn through a graphics protocol that can be drawn in part,
    /// with rows scrolled off its top.
    Sliced(Arc<SlicedProtocol>),
    /// The colour grid in half blocks, while no image is ready.
    HalfBlocks(Arc<ArtColorGrid>),
}

/// Cover art for one place on screen: the image through a graphics protocol
/// when one is ready for it, and its colour grid in half blocks otherwise,
/// decided per image. The colour grid is only requested where it can be
/// drawn, so a ready image doesn't queue a decode nobody sees. The library's
/// thumbnails and large art, the now-playing thumbnail, and the overlay are
/// all drawn by it.
pub(crate) struct Art(ArtImage);

impl Art {
    /// The thumbnail of `cover_art_id` in `column`, requesting what isn't
    /// loaded yet. The thumbnail's grid is always requested: it is cheap,
    /// and a thumbnail scrolled partly off the top falls back to it.
    pub fn thumbnail(
        cache: &mut CoverArtCache,
        cover_art_id: Option<&CoverArtId>,
        column: ArtColumn,
    ) -> Self {
        let colors = cache.thumbnail_colors(cover_art_id);
        Self(
            match cache.protocol(cover_art_id, Resolution::Library, column.size()) {
                Some((protocol, _)) => ArtImage::Fixed {
                    protocol,
                    partly_hidden: Some(colors),
                },
                None => ArtImage::HalfBlocks(colors),
            },
        )
    }

    /// The large art of `cover_art_id` in `column`, beside an album's
    /// tracks, requesting what isn't loaded yet.
    pub fn large(
        cache: &mut CoverArtCache,
        cover_art_id: Option<&CoverArtId>,
        column: ArtColumn,
    ) -> Self {
        Self(match cache.sliced_protocol(cover_art_id, column.size()) {
            Some((protocol, _)) => ArtImage::Sliced(protocol),
            None => {
                let (colors, _) = cache.art_grid(
                    cover_art_id,
                    usize::from(column.cols),
                    usize::from(column.rows) * 2,
                    Resolution::Library,
                );
                ArtImage::HalfBlocks(colors)
            }
        })
    }

    /// The full-resolution art of `cover_art_id` filling `size` cells, as
    /// the album art overlay shows it, with whether the full resolution of
    /// what is drawn is still loading. The art is never partly hidden.
    pub fn full(
        cache: &mut CoverArtCache,
        cover_art_id: Option<&CoverArtId>,
        size: Size,
    ) -> (Self, bool) {
        let (image, loading) = match cache.protocol(cover_art_id, Resolution::Full, size) {
            Some((protocol, loading)) => (
                ArtImage::Fixed {
                    protocol,
                    partly_hidden: None,
                },
                loading,
            ),
            None => {
                let (colors, loading) = cache.art_grid(
                    cover_art_id,
                    usize::from(size.width),
                    usize::from(size.height) * 2,
                    Resolution::Full,
                );
                (ArtImage::HalfBlocks(colors), loading)
            }
        };
        (Self(image), loading)
    }

    /// Draws the art into `area`, the cells it occupies on screen, with its
    /// first `hidden_rows` rows scrolled off above `area`. An image that
    /// can't be drawn in part is drawn in half blocks while partly hidden.
    pub fn draw(&self, frame: &mut Frame, area: Rect, hidden_rows: u16, background: Color) {
        if area.is_empty() {
            return;
        }
        let colors = match &self.0 {
            ArtImage::Fixed { protocol, .. } if hidden_rows == 0 => {
                frame.render_widget(Clear, area);
                frame.render_widget(Image::new(protocol).allow_clipping(true), area);
                return;
            }
            ArtImage::Sliced(protocol) => {
                let position = SignedPosition {
                    x: 0,
                    y: -(hidden_rows as i16),
                };
                frame.render_widget(SlicedImage::new(protocol, position), area);
                return;
            }
            ArtImage::Fixed {
                partly_hidden: None,
                ..
            } => return,
            ArtImage::Fixed {
                partly_hidden: Some(colors),
                ..
            }
            | ArtImage::HalfBlocks(colors) => colors,
        };
        for row in 0..area.height {
            let spans = halfblock_row(
                colors,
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
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    use blackbird_client_shared::cover_art_cache::LIBRARY_ART_SIZE;
    use blackbird_core::{CoverArt, Logic, LogicArgs};
    use blackbird_test_support::MockServer;
    use ratatui_image::picker::Picker;

    use crate::cover_art::test_support::red_png;

    use super::*;

    /// With an image ready to draw through a protocol, the large and
    /// full-size art request no colour grid, which they would never draw.
    #[test]
    fn a_ready_image_requests_no_colour_grid() {
        let server = MockServer::never_responding();
        let (logic, _receivers) = Logic::new(LogicArgs::for_test(server.base_url()));
        let (tx, rx) = mpsc::channel();
        let mut cache = CoverArtCache::new(rx, None);
        cache.set_picker(Some(Picker::halfblocks()));
        let id = CoverArtId("art".into());
        let column = ArtColumn {
            left_margin: 0,
            cols: 4,
            right_margin: 0,
            rows: 2,
        };
        let size = column.size();

        // Demand both resolutions so that their responses are accepted.
        cache.begin_frame();
        cache.protocol(Some(&id), Resolution::Full, size);
        cache.sliced_protocol(Some(&id), size);
        cache.update(&logic);
        for requested_size in [None, Some(LIBRARY_ART_SIZE)] {
            tx.send(CoverArt {
                cover_art_id: id.clone(),
                cover_art: Some(red_png(8, 8)),
                requested_size,
            })
            .unwrap();
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cache.update(&logic);
            let full = cache.protocol(Some(&id), Resolution::Full, size);
            let large = cache.sliced_protocol(Some(&id), size);
            if full.is_some_and(|(_, loading)| !loading) && large.is_some() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the protocols never became ready"
            );
            thread::sleep(Duration::from_millis(5));
        }

        let (_, loading) = Art::full(&mut cache, Some(&id), size);
        Art::large(&mut cache, Some(&id), column);
        assert!(!loading, "the drawn image is at full resolution");
        let (cols, rows) = (usize::from(size.width), usize::from(size.height) * 2);
        assert!(!cache.has_grid(&id, cols, rows));
    }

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

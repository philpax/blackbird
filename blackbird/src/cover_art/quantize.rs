//! Color quantization of cover art images into terminal-cell color grids,
//! used by the half-block rendering fallback.

use std::io::Cursor;

use ratatui::style::Color;

/// A grid of colours averaged from regions of album art, for half-block
/// rendering: each terminal cell shows two vertically stacked grid cells.
#[derive(Debug, Clone)]
pub struct ArtColorGrid {
    /// Colors arranged row-major: `colors[row][col]`.
    pub colors: Vec<Vec<Color>>,
}

impl ArtColorGrid {
    /// A `cols`×`rows` grid of placeholder grey, shown before the art loads.
    pub fn empty(cols: usize, rows: usize) -> Self {
        Self {
            colors: vec![vec![Color::DarkGray; cols]; rows],
        }
    }

    /// The number of columns in the grid.
    pub fn cols(&self) -> usize {
        self.colors.first().map_or(0, Vec::len)
    }
}

/// Reads the image header to extract the aspect ratio (height / width)
/// without decoding the full pixel data.
pub(super) fn image_aspect_ratio(data: &[u8]) -> Option<f64> {
    let reader = image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    if w == 0 {
        return None;
    }
    Some(h as f64 / w as f64)
}

/// Computes a variable-size grid of averaged colours from image data. Fails
/// when the data doesn't decode to a non-empty image, so that callers can
/// record the failure rather than cache a placeholder as the art.
pub fn compute_art_grid(
    image_data: &[u8],
    cols: usize,
    rows: usize,
) -> Result<ArtColorGrid, String> {
    if cols == 0 || rows == 0 {
        return Ok(ArtColorGrid::empty(cols, rows));
    }

    let img = image::load_from_memory(image_data).map_err(|e| e.to_string())?;

    let rgb = img.to_rgb8();
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);

    if w == 0 || h == 0 {
        return Err("the image is empty".to_string());
    }

    let mut grid = vec![vec![Color::DarkGray; cols]; rows];

    for (row, row_colors) in grid.iter_mut().enumerate().take(rows) {
        for (col, cell) in row_colors.iter_mut().enumerate().take(cols) {
            let x0 = col * w / cols;
            let y0 = row * h / rows;
            let x1 = ((col + 1) * w / cols).max(x0 + 1);
            let y1 = ((row + 1) * h / rows).max(y0 + 1);

            let mut r_sum: u64 = 0;
            let mut g_sum: u64 = 0;
            let mut b_sum: u64 = 0;
            let mut count: u64 = 0;

            for y in y0..y1 {
                for x in x0..x1 {
                    let pixel = rgb.get_pixel(x as u32, y as u32);
                    r_sum += pixel[0] as u64;
                    g_sum += pixel[1] as u64;
                    b_sum += pixel[2] as u64;
                    count += 1;
                }
            }

            // The bounds above guarantee x1 > x0 and y1 > y0 (both clamped via
            // `.max(+1)`), so the inner loops always iterate at least once and
            // `count` is strictly positive.
            *cell = Color::Rgb(
                (r_sum / count) as u8,
                (g_sum / count) as u8,
                (b_sum / count) as u8,
            );
        }
    }

    Ok(ArtColorGrid { colors: grid })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Undecodable bytes are an error, not a placeholder grid.
    #[test]
    fn undecodable_bytes_fail() {
        assert!(compute_art_grid(&[1, 2, 3, 4], 4, 4).is_err());
    }
}

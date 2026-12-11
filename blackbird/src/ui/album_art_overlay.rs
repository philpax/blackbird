use blackbird_client_shared::cover_art_cache::Resolution;
use blackbird_core::blackbird_state::CoverArtId;
use ratatui::{
    Frame,
    layout::{Rect, Size},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};
use ratatui_image::Image;
use unicode_width::UnicodeWidthStr;

use crate::app::App;

use super::ToColor;

/// State for the album art overlay popup.
#[derive(Debug, Clone)]
pub struct AlbumArtOverlay {
    pub cover_art_id: CoverArtId,
    pub title: String,
}

/// The width of the close button, `[X]`.
const CLOSE_BUTTON_WIDTH: u16 = 3;

/// The close button's cell range in the top border of the overlay at `rect`.
pub(crate) fn close_button(rect: Rect) -> Rect {
    Rect::new(
        (rect.x + rect.width).saturating_sub(super::layout::OVERLAY_X_BUTTON_OFFSET),
        rect.y,
        CLOSE_BUTTON_WIDTH,
        1,
    )
    .intersection(rect)
}

/// Draws the album art overlay into `overlay_rect`, which the frame layout
/// sizes from the art's aspect ratio (see [`super::layout::overlay_rect`]).
/// It shows a large view of the cover art, through a graphics protocol when
/// available and with half-block characters otherwise.
pub fn draw(frame: &mut Frame, app: &mut App, overlay_rect: Rect) {
    let Some(ref overlay) = app.album_art_overlay else {
        return;
    };
    let cover_art_id = overlay.cover_art_id.clone();
    let title_text = format!(" {} ", overlay.title);

    let background_color = super::effective_bg(&app.config);
    let text_color = app.config.shared.style.general.text().to_color();

    if overlay_rect.width < 2 || overlay_rect.height < super::layout::OVERLAY_BORDER_OVERHEAD {
        return;
    }

    // Art area inside border: subtract 2 for left/right border.
    let art_cols = (overlay_rect.width - 2) as usize;
    // Recompute actual art rows based on available height.
    let actual_art_term_rows =
        (overlay_rect.height - super::layout::OVERLAY_BORDER_OVERHEAD) as usize;
    let actual_art_pixel_rows = actual_art_term_rows * 2;

    // Clear the area behind the overlay.
    frame.render_widget(Clear, overlay_rect);

    // Draw border.
    let border_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(text_color))
        .style(Style::default().bg(background_color));
    frame.render_widget(border_block, overlay_rect);

    // Draw title bar with X button.
    // Title on left, X on right, inside the top border row.
    let title_y = overlay_rect.y;
    let title_area = Rect::new(
        overlay_rect.x + 2,
        title_y,
        overlay_rect
            .width
            .saturating_sub(super::layout::OVERLAY_X_BUTTON_OFFSET),
        1,
    );
    let title_line = Line::from(vec![Span::styled(
        &title_text,
        Style::default().fg(text_color).add_modifier(Modifier::BOLD),
    )]);
    frame.render_widget(Paragraph::new(title_line), title_area);

    let x_button_area = close_button(overlay_rect);
    let x_button = Line::from(vec![Span::styled(
        "[X]",
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
    )]);
    frame.render_widget(Paragraph::new(x_button), x_button_area);

    // Compute art color grid using full-resolution data when available.
    let (grid, loading) = app.cover_art_cache.art_grid(
        Some(&cover_art_id),
        art_cols,
        actual_art_pixel_rows,
        Resolution::Full,
    );

    // Request a graphics-protocol image (Kitty/iTerm2/Sixel/halfblocks).
    // Returns None while computing or when no picker is configured.
    let protocol = app.cover_art_cache.protocol(
        Some(&cover_art_id),
        Resolution::Full,
        Size::new(art_cols as u16, actual_art_term_rows as u16),
    );

    // Render art using half-block characters inside the border.
    let art_x = overlay_rect.x + 1; // inside left border
    let art_y = overlay_rect.y + 1; // below top border

    let art_area = Rect::new(art_x, art_y, art_cols as u16, actual_art_term_rows as u16);

    if let Some(ref protocol) = protocol {
        // Graphics protocol available — render the actual image.
        // Clear first to erase any previous half-block content.
        frame.render_widget(Clear, art_area);
        frame.render_widget(Image::new(protocol).allow_clipping(true), art_area);
    } else {
        // Fall back to half-block character rendering.
        for term_row in 0..actual_art_term_rows {
            let color_row_top = term_row * 2;
            let color_row_bot = color_row_top + 1;

            let mut spans = Vec::with_capacity(art_cols);
            for col in 0..art_cols {
                let fg = if color_row_top < grid.rows() {
                    grid.colors[color_row_top][col]
                } else {
                    background_color
                };
                let bg = if color_row_bot < grid.rows() {
                    grid.colors[color_row_bot][col]
                } else {
                    background_color
                };

                spans.push(Span::styled("\u{2580}", Style::default().fg(fg).bg(bg)));
            }

            let row_rect = Rect::new(art_x, art_y + term_row as u16, art_cols as u16, 1);
            frame.render_widget(Paragraph::new(Line::from(spans)), row_rect);
        }
    }

    // Show loading indicator centered over the art while high-res is computing.
    if loading {
        let label = " Loading\u{2026} ";
        let label_len = label.width() as u16;
        if label_len < overlay_rect.width - 2 {
            let label_x = overlay_rect.x + (overlay_rect.width - label_len) / 2;
            let label_y = overlay_rect.y + overlay_rect.height / 2;
            let label_rect = Rect::new(label_x, label_y, label_len, 1);
            let label_widget = Paragraph::new(Line::from(Span::styled(
                label,
                Style::default()
                    .fg(text_color)
                    .bg(background_color)
                    .add_modifier(Modifier::BOLD),
            )));
            frame.render_widget(label_widget, label_rect);
        }
    }
}

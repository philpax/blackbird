//! The album art overlay: a large view of an album's cover art over the
//! rest of the screen, opened from the library or the now-playing bar.

use blackbird_core::blackbird_state::CoverArtId;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Modal};

use super::{
    art::Art,
    layout::{OVERLAY_BORDER_OVERHEAD, OVERLAY_X_BUTTON_OFFSET},
};

/// State for the album art overlay popup.
#[derive(Debug, Clone)]
pub struct AlbumArtOverlay {
    pub cover_art_id: CoverArtId,
    title: String,
}

impl AlbumArtOverlay {
    /// The overlay for the cover art of `album` by `artist`.
    pub fn new(cover_art_id: CoverArtId, artist: &str, album: &str) -> Self {
        Self {
            cover_art_id,
            title: format!("{artist} \u{2013} {album}"),
        }
    }
}

/// The close button, drawn in the overlay's top border.
const CLOSE_BUTTON: &str = "[X]";

/// The close button's cell range in the top border of the overlay at `rect`.
pub(crate) fn close_button(rect: Rect) -> Rect {
    Rect::new(
        (rect.x + rect.width).saturating_sub(OVERLAY_X_BUTTON_OFFSET),
        rect.y,
        CLOSE_BUTTON.width() as u16,
        1,
    )
    .intersection(rect)
}

/// Draws the album art overlay into `overlay_rect`, which the frame layout
/// sizes from the art's aspect ratio (see [`super::layout::overlay_rect`]).
/// It shows a large view of the cover art, through a graphics protocol when
/// available and with half-block characters otherwise.
pub fn draw(frame: &mut Frame, app: &mut App, overlay_rect: Rect) {
    let Some(Modal::Overlay(overlay)) = app.modal() else {
        return;
    };
    let cover_art_id = overlay.cover_art_id.clone();
    let title_text = format!(" {} ", overlay.title);

    let background_color = app.palette.colors.general.background;
    let text_color = app.palette.colors.general.text;

    if overlay_rect.width < 2 || overlay_rect.height < OVERLAY_BORDER_OVERHEAD {
        return;
    }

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
    // Title on left, X on right, inside the top border row, with a cell
    // between them.
    let x_button_area = close_button(overlay_rect);
    let title_x = overlay_rect.x + 2;
    let title_area = Rect::new(
        title_x,
        overlay_rect.y,
        x_button_area.x.saturating_sub(title_x + 1),
        1,
    );
    let title_line = Line::from(vec![Span::styled(
        &title_text,
        Style::default().fg(text_color).add_modifier(Modifier::BOLD),
    )]);
    frame.render_widget(Paragraph::new(title_line), title_area);

    let x_button = Line::from(vec![Span::styled(
        CLOSE_BUTTON,
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
    )]);
    frame.render_widget(Paragraph::new(x_button), x_button_area);

    let art_area = Block::bordered().inner(overlay_rect);
    let (art, loading) = Art::full(
        &mut app.cover_art_cache,
        Some(&cover_art_id),
        art_area.as_size(),
    );
    art.draw(frame, art_area, 0, background_color);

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

//! The colours a frame is drawn with, resolved once per frame from the
//! style config.
//!
//! Every view reads its colours from the [`Palette`] by role (the style
//! field it draws), so a colour setting changes exactly the things that are
//! drawn in it, and no view converts colours itself.

use blackbird_client_shared::style::{self as shared_style, Hsv, palette};
use ratatui::style::Color;

use crate::config::Config;

/// Every colour of the style, converted for ratatui.
pub(crate) type Colors = palette::Colors<Color>;

/// The brightness, relative to their usual colours, of rows drawn as
/// disabled, such as the queue's played tracks.
const DIMMED_BRIGHTNESS: f32 = 0.4;
/// The brightness of lyric lines still to be sung, relative to the line
/// being sung.
const UPCOMING_LYRIC_BRIGHTNESS: f32 = 0.456;
/// The brightness of lyric lines already sung, relative to the line being
/// sung.
const PAST_LYRIC_BRIGHTNESS: f32 = 0.216;

/// The colours of a frame. See the module documentation.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Palette {
    /// The style's colours. The background is the terminal's own when the
    /// layout asks for it.
    pub colors: Colors,
    /// The style's colours at the brightness of disabled rows.
    pub dimmed: Colors,
    /// Lyric lines still to be sung: a darker shade of the lyrics text.
    pub lyrics_upcoming: Color,
    /// Lyric lines already sung: a darker shade still.
    pub lyrics_past: Color,
}

impl Palette {
    pub fn new(config: &Config) -> Self {
        let style = config.style();
        let mut colors = style.colors(hsv_color);
        if config.layout().use_terminal_background {
            colors.general.background = Color::Reset;
        }
        let lyrics_text = style.sidebar.lyrics_text;
        Self {
            colors,
            dimmed: style.colors(|hsv| hsv_color(scaled(hsv, DIMMED_BRIGHTNESS))),
            lyrics_upcoming: hsv_color(scaled(lyrics_text, UPCOMING_LYRIC_BRIGHTNESS)),
            lyrics_past: hsv_color(scaled(lyrics_text, PAST_LYRIC_BRIGHTNESS)),
        }
    }

    /// The colours of a row, dimmed if it is disabled.
    pub fn row(&self, dimmed: bool) -> &Colors {
        if dimmed { &self.dimmed } else { &self.colors }
    }

    /// The colour of an artist's name, hashed from it so that each artist
    /// keeps its colour everywhere, dimmed if the row is disabled.
    pub fn artist(name: &str, dimmed: bool) -> Color {
        let hsv = shared_style::string_to_hsv(name);
        hsv_color(if dimmed {
            scaled(hsv, DIMMED_BRIGHTNESS)
        } else {
            hsv
        })
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::new(&Config::default())
    }
}

/// Converts an HSV colour to a ratatui `Color` (gamma-corrected).
pub(crate) fn hsv_color(hsv: Hsv) -> Color {
    let rgb = shared_style::hsv_to_rgb(hsv);
    Color::Rgb(rgb.r, rgb.g, rgb.b)
}

/// `hsv` with its brightness (value) scaled by `factor`.
fn scaled([h, s, v]: Hsv, factor: f32) -> Hsv {
    [h, s, v * factor]
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, fs, time::Duration};

    use blackbird_client_shared::{config::SidebarComponent, style::Style};
    use blackbird_core::{
        LyricLine, Lyrics, LyricsData,
        blackbird_state::{Album, RawLibrary, Track, TrackId},
        test_support::{album, track},
    };
    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

    use super::*;
    use crate::{
        app::{App, FocusedPanel},
        test_support::test_app,
        ui::text_input::TextInput,
    };

    /// The frames of [`sample_frames`] with the default style, as recorded by
    /// [`write_default_frames`].
    const DEFAULT_FRAMES: &str = include_str!("testdata/default_frames.txt");

    /// A library of two albums whose tracks exercise every part of a track
    /// line: a track artist, play counts, stars, and disc numbers.
    fn sample_library() -> RawLibrary {
        let mut raw = RawLibrary::default();
        let albums = [
            ("A", "Artist", Some(1999), true, &["a1", "a2", "a3"][..]),
            ("B", "Another Artist", None, false, &["b1", "b2"][..]),
        ];
        for (album_id, artist, year, starred, tracks) in albums {
            let album = Album {
                artist: artist.into(),
                year,
                starred,
                track_count: tracks.len() as u32,
                ..album(album_id)
            };
            for (index, id) in tracks.iter().enumerate() {
                let track = Track {
                    track: Some(index as u32 + 1),
                    album_id: Some(album.id.clone()),
                    artist: (index == 1).then(|| "Guest".into()),
                    play_count: (index != 2).then_some(index as u64 * 7 + 3),
                    starred: index == 0,
                    ..track(id)
                };
                raw.tracks.insert(track.id.clone(), track);
            }
            raw.albums.insert(album.id.clone(), album);
        }
        raw
    }

    fn sample_lyrics() -> LyricsData {
        let line = |ms: u64, text: &str| LyricLine {
            start: Some(Duration::from_millis(ms)),
            text: text.to_string(),
        };
        LyricsData {
            track_id: TrackId("a2".into()),
            lyrics: Some(Lyrics {
                synced: true,
                lines: vec![
                    line(0, "the first line"),
                    line(4000, "the second line"),
                    line(9000, "the third line"),
                ],
            }),
        }
    }

    /// Draws the sample frames with the style changed by `restyle`: the
    /// library beside the lyrics and the queue (with played tracks dimmed),
    /// and the search panel with results.
    fn sample_buffers(restyle: impl FnOnce(&mut Style)) -> Vec<Buffer> {
        // Reborrowed, so that the app's fields can be borrowed separately.
        let mut test_app = test_app();
        let app = &mut *test_app;
        restyle(app.config.style_mut());
        app.logic.replace_library(sample_library());
        app.logic.set_queue_order(
            ["a1", "a2", "a3", "b1"]
                .map(|id| TrackId(id.into()))
                .to_vec(),
            1,
        );
        let sidebar = app.config.sidebar_mut();
        sidebar.enabled = true;
        sidebar.set_components(vec![SidebarComponent::Lyrics, SidebarComponent::Queue]);
        app.logic.set_playing(TrackId("a2".into()), Duration::ZERO);
        app.lyrics.wants_fetch(&TrackId("a2".into()));
        app.lyrics.on_lyrics_loaded(&sample_lyrics());
        app.sidebar.queue.reset(&app.logic);

        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let mut buffers = Vec::new();
        let mut draw = |app: &mut App| {
            // The first draw lays the views out; the second shows them settled.
            for _ in 0..2 {
                terminal.draw(|frame| app.draw(frame)).unwrap();
            }
            buffers.push(terminal.backend().buffer().clone());
        };
        draw(app);

        app.set_focus(FocusedPanel::Search);
        app.search.query = TextInput::new("Track".into());
        app.search.update(&app.logic);
        draw(app);
        buffers
    }

    /// The frames the palette must not change with the default style.
    fn sample_frames() -> String {
        sample_buffers(|_| {})
            .iter()
            .map(|buffer| format!("{buffer:?}\n"))
            .collect()
    }

    /// Whether any cell of `buffer` is drawn in `color`.
    fn draws_in(buffer: &Buffer, color: Color) -> bool {
        buffer.content().iter().any(|cell| cell.fg == color)
    }

    /// Each colour setting colours what it names: one setting per group.
    #[test]
    fn wired_colours_change_the_drawn_style() {
        const MARKER: Hsv = [0.5, 1.0, 1.0];
        let marker = hsv_color(MARKER);
        let defaults = sample_buffers(|_| {});
        assert!(defaults.iter().all(|buffer| !draws_in(buffer, marker)));

        type Restyle = fn(&mut Style);
        let cases: [(&str, usize, Restyle); 7] = [
            ("general.dim", 0, |style| style.general.dim = MARKER),
            ("general.accent", 0, |style| style.general.accent = MARKER),
            ("general.heart", 0, |style| style.general.heart = MARKER),
            ("sidebar.lyrics_text", 0, |style| {
                style.sidebar.lyrics_text = MARKER
            }),
            ("sidebar.lyrics_timestamp", 0, |style| {
                style.sidebar.lyrics_timestamp = MARKER
            }),
            ("now_playing.duration", 0, |style| {
                style.now_playing.duration = MARKER
            }),
            ("panels.search_highlight", 1, |style| {
                style.panels.search_highlight = MARKER
            }),
        ];
        for (name, frame, restyle) in cases {
            let buffers = sample_buffers(restyle);
            assert!(draws_in(&buffers[frame], marker), "{name} isn't drawn");
        }
    }

    /// The playing-track colour of the library marks the playing track in
    /// the library and the track lists, and nothing else: the chrome is
    /// coloured by the accent.
    #[test]
    fn the_library_playing_colour_only_marks_the_playing_track() {
        const MARKER: Hsv = [0.5, 1.0, 1.0];
        let marker = hsv_color(MARKER);
        let buffers = sample_buffers(|style| style.library.track_name_playing = MARKER);
        let buffer = &buffers[0];
        let rows: BTreeSet<u16> = buffer
            .content()
            .iter()
            .enumerate()
            .filter(|(_, cell)| cell.fg == marker)
            .map(|(i, _)| buffer.pos_of(i).1)
            .collect();
        assert!(!rows.is_empty());
        for row in rows {
            let text: String = (0..buffer.area.width)
                .map(|x| buffer[(x, row)].symbol())
                .collect();
            assert!(text.contains("▶") && text.contains("Track a2"), "{text}");
        }
    }

    #[test]
    #[ignore = "writes the fixture"]
    fn write_default_frames() {
        fs::write(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/ui/testdata/default_frames.txt"
            ),
            sample_frames(),
        )
        .unwrap();
    }

    /// The default style draws exactly the colours in the fixture.
    #[test]
    fn the_default_palette_draws_the_same_colours() {
        pretty_assertions::assert_eq!(sample_frames(), DEFAULT_FRAMES);
    }
}

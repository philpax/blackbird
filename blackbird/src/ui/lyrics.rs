//! The lyrics view: the playing track's lyrics, wrapped to the view's width,
//! following playback for synced lyrics. Selecting a synced line (with the
//! keyboard or a click) seeks to it.
//!
//! The lyrics themselves are the shared
//! [`LyricsState`](blackbird_client_shared::lyrics::LyricsState); this view
//! holds only how they are shown: the selection, the scroll position, and
//! the lyrics wrapped for the width they were last drawn at, which drawing,
//! hovering, and clicking all read.

use std::time::Duration;

use blackbird_client_shared::lyrics::find_current_lyrics_line;
use blackbird_core::{self as bc, Lyrics, util::seconds_to_hms_string};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{input::Handled, keys::Action};

use super::{
    dim_message, layout,
    list_view::hovered_row,
    palette::{Colors, Palette},
    scroll::{ScrollbarLook, Scroller},
    sidebar::SidebarView,
    underline,
    view::{View, ViewContext},
};

/// The width of a formatted lyric timestamp (see [`lyric_timestamp`]).
const TIMESTAMP_WIDTH: usize = 6;
/// The width of the timestamp column of synced lyrics: the timestamp and a
/// space.
const TIMESTAMP_GUTTER_WIDTH: usize = TIMESTAMP_WIDTH + 1;
/// The width of the selection indicator ("> " or "  ") before each line.
/// It is reserved whether or not the view has focus, so the lyrics don't
/// reflow when focus changes.
const SELECTION_INDICATOR_WIDTH: usize = 2;

/// Formats the start of a lyric line, right-aligned to [`TIMESTAMP_WIDTH`].
pub(crate) fn lyric_timestamp(start: Duration) -> String {
    let timestamp = seconds_to_hms_string(start.as_secs() as u32, false);
    format!("{timestamp:>TIMESTAMP_WIDTH$}")
}

/// One row of wrapped lyrics.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LyricRow {
    /// The lyric line the row belongs to.
    line: usize,
    /// Whether the row is the line's first, which carries its timestamp.
    first: bool,
    text: String,
}

/// Lyrics wrapped to a width.
#[derive(Debug)]
struct WrappedLyrics {
    lyrics: Lyrics,
    width: usize,
    rows: Vec<LyricRow>,
}

/// The view's state. See the module documentation.
#[derive(Debug, Default)]
pub(crate) struct LyricsView {
    /// The keyboard-selected line, for seeking. `None` follows playback.
    selected: Option<usize>,
    scroller: Scroller,
    /// Whether the user scrolled, which stops following playback.
    user_scrolled: bool,
    /// The lyrics as last drawn, wrapped.
    wrapped: Option<WrappedLyrics>,
}

impl LyricsView {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns to following playback from the top.
    pub fn reset(&mut self) {
        self.selected = None;
        self.scroller = Scroller::new();
        self.user_scrolled = false;
    }

    /// The rows of `lyrics` wrapped to `width`, wrapping them again only if
    /// the lyrics or the width changed since they were last wrapped.
    fn wrap(&mut self, lyrics: &Lyrics, width: usize) -> &[LyricRow] {
        let current = self
            .wrapped
            .as_ref()
            .is_some_and(|w| w.width == width && w.lyrics == *lyrics);
        if !current {
            self.wrapped = Some(WrappedLyrics {
                lyrics: lyrics.clone(),
                width,
                rows: wrap_lyrics(lyrics, width),
            });
        }
        self.wrapped.as_ref().map_or(&[], |w| &w.rows)
    }

    /// The rows of the lyrics as last drawn.
    fn rows(&self) -> &[LyricRow] {
        self.wrapped.as_ref().map_or(&[], |w| &w.rows)
    }

    /// The scrollbar column of the lyrics drawn in `area`, while they have
    /// one.
    fn scrollbar(&self, area: Rect) -> Option<Rect> {
        self.scroller
            .needs_scrollbar(self.rows().len())
            .then(|| Rect {
                x: area.right().saturating_sub(1),
                width: area.width.min(1),
                ..area
            })
    }

    /// The lyric line drawn at `(x, y)` in `area`, if any.
    fn line_at(&self, area: Rect, mouse: Option<(u16, u16)>) -> Option<usize> {
        let row = hovered_row(mouse, area, self.scroller.line())?;
        self.rows().get(row).map(|row| row.line)
    }

    /// Moves the selection by `delta` lines, starting from the playing line
    /// if nothing is selected.
    fn move_selection(&mut self, lyrics: &Lyrics, position: Option<Duration>, delta: isize) {
        if lyrics.lines.is_empty() {
            return;
        }
        let current = self
            .selected
            .unwrap_or_else(|| find_current_lyrics_line(lyrics, position));
        let last = lyrics.lines.len() - 1;
        self.selected = Some(current.saturating_add_signed(delta).min(last));
    }

    /// Seeks to the start of `line`, if it has one, returning to following
    /// playback.
    fn seek_to_line(&mut self, lyrics: &Lyrics, logic: &bc::Logic, line: usize) {
        if let Some(start) = lyrics.lines.get(line).and_then(|line| line.start) {
            logic.handle(bc::LogicRequestMessage::Seek(start));
            self.selected = None;
            self.user_scrolled = false;
        }
    }
}

/// The lyrics, if any are loaded and they have lines.
fn loaded<'a>(cx: &ViewContext<'a>) -> Option<&'a Lyrics> {
    cx.lyrics.data.as_ref().filter(|l| !l.lines.is_empty())
}

impl SidebarView for LyricsView {
    fn on_track_started(&mut self, _cx: &ViewContext) {
        self.reset();
    }

    fn title(&self) -> &'static str {
        " Lyrics "
    }

    fn border_color(&self, colors: &Colors) -> Color {
        colors.sidebar.lyrics_border
    }

    /// Draws the lyrics into `area`, following playback for synced lyrics
    /// unless the user scrolled, centring the selection if there is one.
    fn draw(&mut self, frame: &mut Frame, cx: &ViewContext, area: Rect, focused: bool) {
        if cx.lyrics.loading {
            frame.render_widget(dim_message("Loading lyrics...", cx.palette), area);
            return;
        }
        let Some(lyrics) = loaded(cx) else {
            frame.render_widget(
                dim_message("No lyrics available for this track.", cx.palette),
                area,
            );
            return;
        };

        // A column is left for the scrollbar, so it never covers the end of
        // a line that fills the width.
        let width = (area.width as usize).saturating_sub(1);
        let total_rows = self.wrap(lyrics, width).len();
        let height = area.height as usize;
        self.scroller.layout(height, total_rows);

        let current = find_current_lyrics_line(lyrics, cx.logic.get_playing_position());
        if lyrics.synced && !self.user_scrolled {
            let focus = self.selected.unwrap_or(current);
            let focus_row = self
                .rows()
                .iter()
                .position(|row| row.line == focus)
                .unwrap_or(0);
            self.scroller
                .set_line(focus_row.saturating_sub(height / 2), total_rows);
        }

        let state = LineState {
            current,
            selected: self.selected,
            show_selection: focused,
            hovered: self.line_at(area, cx.mouse),
        };
        let colors = LyricColors::new(cx.palette);
        let top = self.scroller.line();
        let lines: Vec<Line> = self
            .rows()
            .iter()
            .skip(top)
            .take(height)
            .map(|row| row_line(lyrics, row, &state, &colors))
            .collect();
        frame.render_widget(Paragraph::new(lines), area);
        self.scroller
            .render_scrollbar(frame, area, total_rows, &ScrollbarLook::new(cx.palette));
    }
}

impl View for LyricsView {
    fn handle_action(&mut self, cx: &mut ViewContext, action: Action) -> Handled {
        let Some(lyrics) = loaded(cx) else {
            return Handled::No;
        };
        let position = cx.logic.get_playing_position();
        let page = layout::PAGE_SCROLL_SIZE as isize;
        match action {
            Action::MoveUp => self.move_selection(lyrics, position, -1),
            Action::MoveDown => self.move_selection(lyrics, position, 1),
            Action::PageUp => self.move_selection(lyrics, position, -page),
            Action::PageDown => self.move_selection(lyrics, position, page),
            Action::Select => {
                if let Some(selected) = self.selected {
                    self.seek_to_line(lyrics, cx.logic, selected);
                }
            }
            _ => return Handled::No,
        }
        Handled::Yes
    }

    /// The wheel scrolls the lyrics, which stops following playback. The
    /// selection is for seeking, so it doesn't follow the wheel.
    fn wheel(&mut self, _cx: &mut ViewContext, direction: i32, steps: usize) {
        let total_rows = self.rows().len();
        if total_rows > 0 {
            self.user_scrolled = true;
            self.scroller.apply_wheel(direction, steps, total_rows);
        }
    }

    /// A press on the scrollbar scrolls there and starts a scrollbar drag,
    /// which stops following playback; a click on a line seeks to it.
    fn press(&mut self, cx: &mut ViewContext, area: Rect, x: u16, y: u16) -> bool {
        let total_rows = self.rows().len();
        if self
            .scroller
            .press_scrollbar(self.scrollbar(area), total_rows, x, y)
            .is_some()
        {
            self.user_scrolled = true;
            return true;
        }
        if let Some(lyrics) = loaded(cx)
            && let Some(line) = self.line_at(area, Some((x, y)))
        {
            self.seek_to_line(lyrics, cx.logic, line);
        }
        false
    }

    fn drag(&mut self, _cx: &mut ViewContext, area: Rect, x: u16, y: u16) {
        let total_rows = self.rows().len();
        let column = self.scrollbar(area);
        self.scroller.drag(area, column, total_rows, x, y);
    }

    fn release(&mut self, _cx: &mut ViewContext) {
        self.scroller.release();
    }
}

/// Wraps every line of `lyrics` into rows that fit `width` columns, after
/// the selection indicator and, for synced lyrics, the timestamp column.
fn wrap_lyrics(lyrics: &Lyrics, width: usize) -> Vec<LyricRow> {
    let text_width = width.saturating_sub(gutter_width(lyrics)).max(1);
    let mut rows = Vec::new();
    for (index, line) in lyrics.lines.iter().enumerate() {
        let text = if line.text.trim().is_empty() {
            "\u{266A}"
        } else {
            line.text.as_str()
        };
        rows.extend(
            wrap_lyric_line(text, text_width)
                .into_iter()
                .enumerate()
                .map(|(i, text)| LyricRow {
                    line: index,
                    first: i == 0,
                    text,
                }),
        );
    }
    rows
}

/// The columns before the text of each row: the selection indicator, and
/// for synced lyrics, the timestamp column. Unsynced lyrics have no
/// timestamps, so they don't reserve their column.
fn gutter_width(lyrics: &Lyrics) -> usize {
    SELECTION_INDICATOR_WIDTH
        + if lyrics.synced {
            TIMESTAMP_GUTTER_WIDTH
        } else {
            0
        }
}

/// Wraps `text` into rows of at most `max_width` display columns, breaking
/// between words where it can and inside a word wider than a row. A
/// character wider than a row gets a row of its own.
fn wrap_lyric_line(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 || text.width() <= max_width {
        return vec![text.to_string()];
    }

    let mut rows = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;

    for word in text.split(' ') {
        let word_width = word.width();
        if !current.is_empty() && current_width + 1 + word_width <= max_width {
            current.push(' ');
            current.push_str(word);
            current_width += 1 + word_width;
            continue;
        }
        if !current.is_empty() {
            rows.push(std::mem::take(&mut current));
        }
        // A word wider than a row is broken across rows. A row takes at
        // least one character, even one wider than the row, so the wrap
        // always advances.
        current_width = 0;
        for ch in word.chars() {
            let char_width = ch.width().unwrap_or(0);
            if current_width + char_width > max_width && !current.is_empty() {
                rows.push(std::mem::take(&mut current));
                current_width = 0;
            }
            current.push(ch);
            current_width += char_width;
        }
    }
    if !current.is_empty() {
        rows.push(current);
    }

    if rows.is_empty() {
        vec![text.to_string()]
    } else {
        rows
    }
}

/// What the lines of the lyrics look like this frame.
struct LineState {
    /// The line being sung.
    current: usize,
    selected: Option<usize>,
    /// Whether the selection indicator is shown, which it is with focus.
    show_selection: bool,
    /// The line under the cursor, which is underlined.
    hovered: Option<usize>,
}

/// The colours of the lyrics.
struct LyricColors {
    /// The line being sung.
    current: Color,
    upcoming: Color,
    past: Color,
    /// The timestamps of the lines not being sung.
    timestamp: Color,
    /// The timestamp of the line being sung.
    accent: Color,
    selected: Color,
}

impl LyricColors {
    fn new(palette: &Palette) -> Self {
        let colors = &palette.colors;
        Self {
            current: colors.sidebar.lyrics_text,
            upcoming: palette.lyrics_upcoming,
            past: palette.lyrics_past,
            timestamp: colors.sidebar.lyrics_timestamp,
            accent: colors.library.track_name_playing,
            selected: colors.library.track_name_hovered,
        }
    }
}

/// Styles `row` of `lyrics`.
fn row_line(
    lyrics: &Lyrics,
    row: &LyricRow,
    state: &LineState,
    colors: &LyricColors,
) -> Line<'static> {
    let index = row.line;
    let is_current = lyrics.synced && index == state.current;
    let is_past = lyrics.synced && index < state.current;
    let is_selected = state.selected == Some(index);

    let text_color = if is_selected {
        colors.selected
    } else if is_current {
        colors.current
    } else if is_past {
        colors.past
    } else {
        colors.upcoming
    };
    let mut text_style = Style::default().fg(text_color);
    if is_selected || is_current {
        text_style = text_style.add_modifier(Modifier::BOLD);
    }

    let mut spans = Vec::with_capacity(3);
    if row.first {
        spans.push(if is_selected && state.show_selection {
            Span::styled(
                "> ",
                Style::default()
                    .fg(colors.selected)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::raw(" ".repeat(SELECTION_INDICATOR_WIDTH))
        });
        if lyrics.synced {
            spans.push(match lyrics.lines[index].start {
                Some(start) => {
                    let color = if is_selected {
                        colors.selected
                    } else if is_current {
                        colors.accent
                    } else {
                        colors.timestamp
                    };
                    Span::styled(
                        format!("{} ", lyric_timestamp(start)),
                        Style::default().fg(color),
                    )
                }
                // A synced line without a start keeps the column, so the
                // text lines up.
                None => Span::raw(" ".repeat(TIMESTAMP_GUTTER_WIDTH)),
            });
        }
    } else {
        spans.push(Span::raw(" ".repeat(gutter_width(lyrics))));
    }
    spans.push(Span::styled(row.text.clone(), text_style));

    let mut line = Line::from(spans);
    if state.hovered == Some(index) && !is_selected {
        underline(&mut line.spans);
    }
    line
}

#[cfg(test)]
mod tests {
    use blackbird_client_shared::lyrics::LyricsState;
    use blackbird_core::{LyricLine, LyricsData, blackbird_state::TrackId};
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::test_support::test_app;

    fn make_lyrics(synced: bool, lines: &[(Option<u64>, &str)]) -> Lyrics {
        Lyrics {
            synced,
            lines: lines
                .iter()
                .map(|(start_ms, text)| LyricLine {
                    start: start_ms.map(Duration::from_millis),
                    text: text.to_string(),
                })
                .collect(),
        }
    }

    fn state(selected: Option<usize>, show_selection: bool) -> LineState {
        LineState {
            current: 0,
            selected,
            show_selection,
            hovered: None,
        }
    }

    fn colors() -> LyricColors {
        LyricColors::new(&Palette::default())
    }

    fn line_to_string(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    /// The lines of `lyrics` wrapped to `width` and styled.
    fn lines(lyrics: &Lyrics, width: usize, state: &LineState) -> Vec<String> {
        wrap_lyrics(lyrics, width)
            .iter()
            .map(|row| line_to_string(&row_line(lyrics, row, state, &colors())))
            .collect()
    }

    #[test]
    fn long_lines_wrap_at_word_boundaries() {
        let rows = wrap_lyric_line("one two three four five six", 10);
        assert!(rows.len() > 1);
        assert!(rows.iter().all(|row| row.width() <= 10));
        assert_eq!(wrap_lyric_line("hello", 20), ["hello"]);
        assert_eq!(wrap_lyric_line("", 10), [""]);
    }

    #[test]
    fn a_word_wider_than_a_row_is_broken() {
        let rows = wrap_lyric_line("abcdefghijklmnopqrstuvwxyz", 5);
        assert!(rows.len() > 1);
        assert!(rows.iter().all(|row| row.width() <= 5));
    }

    #[test]
    fn the_selection_indicator_shows_with_focus() {
        let lyrics = make_lyrics(true, &[(Some(0), "first"), (Some(5000), "second")]);
        let focused = lines(&lyrics, 80, &state(Some(1), true));
        assert!(focused[0].starts_with("  "));
        assert!(focused[1].starts_with("> "));
        let unfocused = lines(&lyrics, 80, &state(Some(1), false));
        assert!(unfocused.iter().all(|line| !line.starts_with("> ")));
    }

    #[test]
    fn the_selected_line_uses_the_hovered_colour() {
        let lyrics = make_lyrics(true, &[(Some(0), "first"), (Some(5000), "second")]);
        let rows = wrap_lyrics(&lyrics, 80);
        let line = row_line(&lyrics, &rows[1], &state(Some(1), true), &colors());
        // Indicator, timestamp, text.
        assert_eq!(line.spans.len(), 3);
        assert_eq!(line.spans[2].style.fg, Some(colors().selected));
    }

    #[test]
    fn synced_lyrics_reserve_the_timestamp_column() {
        let lyrics = make_lyrics(true, &[(Some(65_000), "first"), (None, "second")]);
        let lines = lines(&lyrics, 80, &state(None, false));
        assert_eq!(
            lines[0],
            format!("  {} first", lyric_timestamp(Duration::from_secs(65)))
        );
        assert_eq!(
            lines[1],
            format!("  {}second", " ".repeat(TIMESTAMP_GUTTER_WIDTH))
        );
    }

    #[test]
    fn unsynced_lyrics_use_the_timestamp_column_for_text() {
        let text = "a line that is long enough to wrap";
        let width = text.width() + SELECTION_INDICATOR_WIDTH;
        let unsynced = make_lyrics(false, &[(None, text)]);
        // The whole line fits beside the indicator alone.
        assert_eq!(
            lines(&unsynced, width, &state(None, false)),
            [format!("  {text}")]
        );
        // Synced, the timestamp column takes room, so it wraps, and its
        // continuation is indented past the column.
        let synced = make_lyrics(true, &[(Some(0), text)]);
        let wrapped = lines(&synced, width, &state(None, false));
        assert_eq!(wrapped.len(), 2);
        assert!(
            wrapped[1].starts_with(&" ".repeat(SELECTION_INDICATOR_WIDTH + TIMESTAMP_GUTTER_WIDTH))
        );
    }

    #[test]
    fn focus_does_not_reflow_the_lyrics() {
        let lyrics = make_lyrics(
            true,
            &[(Some(0), "first line"), (Some(5000), "second line here")],
        );
        assert_eq!(
            lines(&lyrics, 20, &state(Some(1), true)).len(),
            lines(&lyrics, 20, &state(Some(1), false)).len(),
        );
    }

    #[test]
    fn the_selection_moves_from_the_playing_line_and_stays_in_bounds() {
        let lyrics = make_lyrics(
            true,
            &[(Some(0), "a"), (Some(1000), "b"), (Some(2000), "c")],
        );
        let mut view = LyricsView::new();
        view.move_selection(&lyrics, Some(Duration::from_millis(1500)), 1);
        assert_eq!(view.selected, Some(2));
        view.move_selection(&lyrics, None, 1);
        assert_eq!(view.selected, Some(2));
        view.move_selection(&lyrics, None, -5);
        assert_eq!(view.selected, Some(0));
    }

    /// Loads `lyrics` as the shared lyrics state for a track.
    fn loaded_state(lyrics: Lyrics) -> LyricsState {
        let track_id = TrackId("t".into());
        let mut state = LyricsState::new();
        state.on_track_started(&track_id, true);
        state.on_lyrics_loaded(&LyricsData {
            track_id,
            lyrics: Some(lyrics),
        });
        state
    }

    /// Clicks map through the rows as drawn: the wrapped rows, from the
    /// scroll position of the last draw.
    #[test]
    fn a_click_seeks_to_the_line_drawn_there() {
        let app = test_app();
        let lyrics = loaded_state(make_lyrics(
            true,
            &[
                (Some(0), "a line long enough to wrap in a narrow view"),
                (Some(3000), "second"),
            ],
        ));
        let cx = ViewContext {
            lyrics: &lyrics,
            ..app.view_context()
        };
        let area = Rect::new(0, 0, 24, 10);
        let mut view = LyricsView::new();
        let mut terminal = Terminal::new(TestBackend::new(24, 10)).unwrap();
        terminal
            .draw(|frame| view.draw(frame, &cx, area, true))
            .unwrap();
        let second_row = view.rows().iter().position(|row| row.line == 1).unwrap();
        assert!(second_row > 1, "the first line should wrap");
        assert_eq!(view.line_at(area, Some((3, second_row as u16))), Some(1));
        assert_eq!(view.line_at(area, Some((3, 1))), Some(0));
        assert_eq!(view.line_at(area, Some((3, 9))), None);
    }

    /// A character wider than a row gets a row of its own, rather than
    /// wrapping forever.
    #[test]
    fn a_character_wider_than_a_row_still_wraps() {
        assert_eq!(
            wrap_lyric_line("\u{65E5}\u{672C}", 1),
            ["\u{65E5}", "\u{672C}"]
        );
        assert_eq!(wrap_lyric_line("a \u{65E5}b", 1), ["a", "\u{65E5}", "b"]);
    }

    /// The scrollbar can be dragged, which scrolls the lyrics and stops
    /// following playback.
    #[test]
    fn the_scrollbar_drags() {
        let app = test_app();
        let lines: Vec<(Option<u64>, String)> = (0..40)
            .map(|i| (Some(i * 1000), format!("line {i}")))
            .collect();
        let lines: Vec<(Option<u64>, &str)> = lines
            .iter()
            .map(|(start, text)| (*start, text.as_str()))
            .collect();
        let lyrics = loaded_state(make_lyrics(true, &lines));
        let mut cx = ViewContext {
            lyrics: &lyrics,
            ..app.view_context()
        };
        let area = Rect::new(0, 0, 24, 10);
        let mut view = LyricsView::new();
        let mut terminal = Terminal::new(TestBackend::new(24, 10)).unwrap();
        terminal
            .draw(|frame| view.draw(frame, &cx, area, true))
            .unwrap();
        let x = area.right() - 1;
        assert!(view.press(&mut cx, area, x, area.bottom() - 1));
        let line = view.scroller.line();
        assert!(line > 0);
        view.drag(&mut cx, area, x, area.y);
        assert_eq!(view.scroller.line(), 0);
        view.release(&mut cx);
        assert!(view.user_scrolled);
    }
}

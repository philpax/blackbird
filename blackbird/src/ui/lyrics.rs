//! The lyrics view: the playing track's lyrics, wrapped to the view's width,
//! following playback for synced lyrics. Selecting a synced line (with the
//! keyboard, or with a click, on release) seeks to it.
//!
//! The lyrics themselves are the shared
//! [`LyricsState`](blackbird_client_shared::lyrics::LyricsState); this view
//! holds only how they are shown: the selection, the scroll position, and
//! the lyrics wrapped for the width they were last drawn at, which drawing,
//! hovering, and clicking all read. The mouse scrolls the lyrics as it does
//! a list (see [`scroll`](super::scroll)), but the selection is for seeking,
//! so it doesn't follow the mouse.

use std::{borrow::Cow, mem, time::Duration};

use blackbird_client_shared::lyrics::{TrackLyrics, find_current_lyrics_line};
use blackbird_core::{self as bc, Lyrics, util::seconds_to_hms_string};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::keys::Action;

use super::{
    list_view::{hovered_row, step},
    palette::{Colors, Palette},
    scroll::{Release, ScrollbarLook, Scroller},
    view::{Handled, SidebarView, View, ViewContext},
    widgets::{dim_message, underline},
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
    /// Whether the selection is to be brought into view at the next draw,
    /// which is when the rows and the viewport's height are known.
    reveal: bool,
    /// The lyrics as last drawn, wrapped.
    wrapped: Option<WrappedLyrics>,
}

impl LyricsView {
    /// Returns to following playback from the top. The wrapped lyrics may be
    /// another track's, so they are dropped, which leaves the mouse nothing
    /// to scroll until the playing track's are drawn.
    pub fn reset(&mut self) {
        self.wrapped = None;
        self.selected = None;
        self.scroller = Scroller::default();
        self.user_scrolled = false;
        self.reveal = false;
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

    /// The first row of lyric line `line`, as last drawn.
    fn first_row_of(&self, line: usize) -> usize {
        self.rows()
            .iter()
            .position(|row| row.line == line)
            .unwrap_or(0)
    }

    /// The lyric line drawn under `mouse` in `area`, if any.
    fn line_at(&self, area: Rect, mouse: Option<(u16, u16)>) -> Option<usize> {
        let row = hovered_row(mouse, area, self.scroller.line())?;
        self.rows().get(row).map(|row| row.line)
    }

    /// Moves the selection for a navigation action, starting from the
    /// playing line if nothing is selected, and brings it into view, which
    /// resumes following for synced lyrics. Returns whether `action` was a
    /// navigation action.
    fn navigate(&mut self, lyrics: &Lyrics, position: Option<Duration>, action: Action) -> bool {
        let current = self
            .selected
            .unwrap_or_else(|| find_current_lyrics_line(lyrics, position));
        let Some(line) = step(action, current, lyrics.lines.len()) else {
            return false;
        };
        self.scroller.cancel_inertia();
        self.selected = Some(line);
        self.user_scrolled = false;
        self.reveal = true;
        true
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

    /// Places the viewport for this draw: centred on the selection or the
    /// playing line while following synced lyrics, and otherwise just far
    /// enough to show a selection made with the keyboard.
    fn place_viewport(&mut self, lyrics: &Lyrics, current: usize) {
        let total_rows = self.rows().len();
        let reveal = mem::take(&mut self.reveal);
        if lyrics.synced && !self.user_scrolled {
            let focus = self.first_row_of(self.selected.unwrap_or(current));
            self.scroller.center_on(focus, total_rows);
        } else if let Some(selected) = self.selected.filter(|_| reveal) {
            let first_row = self.first_row_of(selected);
            let rows = self
                .rows()
                .iter()
                .filter(|row| row.line == selected)
                .count();
            self.scroller.reveal(first_row, rows, total_rows);
        }
    }
}

/// The playing track's lyrics, if they are loaded.
fn loaded<'a>(cx: &ViewContext<'a>) -> Option<&'a Lyrics> {
    match cx.lyrics.lyrics(cx.logic.get_playing_track_id().as_ref()) {
        TrackLyrics::Loaded(lyrics) => Some(lyrics),
        TrackLyrics::Loading | TrackLyrics::Unavailable => None,
    }
}

impl SidebarView for LyricsView {
    fn start_afresh(&mut self, _logic: &bc::Logic) {
        self.reset();
    }
}

impl View for LyricsView {
    fn title(&self, _cx: &ViewContext) -> Cow<'static, str> {
        " Lyrics ".into()
    }

    fn border_color(&self, colors: &Colors) -> Color {
        colors.sidebar.lyrics_border
    }

    /// Draws the lyrics into `area`, following playback for synced lyrics
    /// unless the user scrolled, centring the selection if there is one.
    fn draw(&mut self, frame: &mut Frame, cx: &mut ViewContext, area: Rect, focused: bool) {
        let lyrics = match cx.lyrics.lyrics(cx.logic.get_playing_track_id().as_ref()) {
            TrackLyrics::Loaded(lyrics) => lyrics,
            TrackLyrics::Loading => {
                frame.render_widget(dim_message("Loading lyrics...", cx.palette), area);
                return;
            }
            TrackLyrics::Unavailable => {
                frame.render_widget(
                    dim_message("No lyrics available for this track.", cx.palette),
                    area,
                );
                return;
            }
        };

        // A column is left for the scrollbar, so it never covers the end of
        // a line that fills the width.
        let width = (area.width as usize).saturating_sub(1);
        let total_rows = self.wrap(lyrics, width).len();
        let height = area.height as usize;
        self.scroller.layout(height, total_rows);
        let current = find_current_lyrics_line(lyrics, cx.logic.get_playing_position());
        self.place_viewport(lyrics, current);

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

    fn handle_action(&mut self, cx: &mut ViewContext, action: Action) -> Handled {
        let Some(lyrics) = loaded(cx) else {
            return Handled::No;
        };
        if self.navigate(lyrics, cx.logic.get_playing_position(), action) {
            return Handled::Yes;
        }
        match action {
            Action::Select => {
                if let Some(selected) = self.selected {
                    self.seek_to_line(lyrics, cx.logic, selected);
                }
                Handled::Yes
            }
            _ => Handled::No,
        }
    }

    /// The wheel scrolls the lyrics, which stops following playback.
    fn wheel(&mut self, _cx: &mut ViewContext, direction: i32, steps: usize) {
        let total_rows = self.rows().len();
        if total_rows > 0 {
            self.user_scrolled = true;
            self.reveal = false;
            self.scroller.apply_wheel(direction, steps, total_rows);
        }
    }

    /// A press on the scrollbar scrolls there and starts a scrollbar drag,
    /// which stops following playback; a press on a line seeks to it if it
    /// is released without a drag.
    fn press(&mut self, cx: &mut ViewContext, area: Rect, x: u16, y: u16) -> bool {
        self.scroller.cancel_inertia();
        self.reveal = false;
        let total_rows = self.rows().len();
        let column = self.scroller.scrollbar_column(area, total_rows);
        if self
            .scroller
            .press_scrollbar(column, total_rows, x, y)
            .is_some()
        {
            self.user_scrolled = true;
        } else if loaded(cx).is_some()
            && let Some(line) = self.line_at(area, Some((x, y)))
        {
            self.scroller.press_item(line, y);
        }
        true
    }

    /// A drag scrolls the lyrics, which stops following playback.
    fn drag(&mut self, _cx: &mut ViewContext, area: Rect, x: u16, y: u16) {
        let total_rows = self.rows().len();
        let column = self.scroller.scrollbar_column(area, total_rows);
        if self.scroller.drag(area, column, total_rows, x, y).is_some() {
            self.user_scrolled = true;
        }
    }

    /// A click on a line seeks to it.
    fn release(&mut self, cx: &mut ViewContext) {
        if let Release::Click(line) = self.scroller.release()
            && let Some(lyrics) = loaded(cx)
        {
            self.seek_to_line(lyrics, cx.logic, line);
        }
    }

    fn tick(&mut self, _cx: &mut ViewContext) -> bool {
        self.scroller.tick_inertia(self.rows().len()).moved
    }

    fn inertia_active(&self) -> bool {
        self.scroller.inertia_active()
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
            rows.push(mem::take(&mut current));
        }
        current_width = 0;
        for ch in word.chars() {
            let char_width = ch.width().unwrap_or(0);
            // A row takes at least one character, even one wider than the
            // row, so the wrap always advances.
            if current_width + char_width > max_width && !current.is_empty() {
                rows.push(mem::take(&mut current));
                current_width = 0;
            }
            current.push(ch);
            current_width += char_width;
        }
    }
    if !current.is_empty() {
        rows.push(current);
    }
    rows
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
            accent: colors.general.accent,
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
    use blackbird_client_shared::config::SidebarComponent;
    use blackbird_core::{LyricLine, LyricsData, blackbird_state::TrackId};

    use super::*;
    use crate::{
        test_support::{TestApp, test_app},
        ui::view::{FocusedPanel, ViewId},
    };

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
        assert_eq!(
            wrap_lyric_line("one two three four five six", 10),
            ["one two", "three four", "five six"]
        );
        assert_eq!(wrap_lyric_line("hello", 20), ["hello"]);
        assert_eq!(wrap_lyric_line("", 10), [""]);
    }

    /// A word wider than a row is broken by display width, so wide
    /// characters fill fewer columns of a row.
    #[test]
    fn a_word_wider_than_a_row_is_broken() {
        assert_eq!(wrap_lyric_line("abcdefghijkl", 5), ["abcde", "fghij", "kl"]);
        assert_eq!(
            wrap_lyric_line("\u{65E5}\u{672C}\u{8A9E}", 5),
            ["\u{65E5}\u{672C}", "\u{8A9E}"]
        );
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
        let text = line
            .spans
            .iter()
            .find(|span| span.content == "second")
            .expect("the line's text should be drawn");
        assert_eq!(text.style.fg, Some(colors().selected));
    }

    #[test]
    fn synced_lyrics_reserve_the_timestamp_column() {
        let lyrics = make_lyrics(true, &[(Some(65_000), "first"), (None, "second")]);
        let lines = lines(&lyrics, 80, &state(None, false));
        assert_eq!(lines, ["    1:05 first", "         second"]);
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

    const ID: ViewId = ViewId::Component(SidebarComponent::Lyrics);

    /// An app playing a track with `lyrics`, shown in a sidebar of the
    /// lyrics alone.
    fn app_with_lyrics(lyrics: Lyrics) -> TestApp {
        let mut app = test_app();
        let track_id = TrackId("t".into());
        app.logic.set_playing(track_id.clone(), Duration::ZERO);
        app.lyrics.wants_fetch(&track_id);
        app.lyrics.on_lyrics_loaded(&LyricsData {
            track_id,
            lyrics: Some(lyrics),
        });
        let sidebar = app.config.sidebar_mut();
        sidebar.enabled = true;
        sidebar.set_components(vec![SidebarComponent::Lyrics]);
        app.set_focus(FocusedPanel::Sidebar);
        app
    }

    /// `count` lines of lyrics, synced a second apart or unsynced.
    fn numbered(synced: bool, count: u64) -> Lyrics {
        let lines: Vec<(Option<u64>, String)> = (0..count)
            .map(|i| (synced.then_some(i * 1000), format!("line {i}")))
            .collect();
        let lines: Vec<(Option<u64>, &str)> = lines
            .iter()
            .map(|(start, text)| (*start, text.as_str()))
            .collect();
        make_lyrics(synced, &lines)
    }

    /// Draws the app, returning the lyrics view's area and the text of its
    /// rows.
    fn draw(app: &mut TestApp) -> (Rect, Vec<String>) {
        let buffer = app.render(80, 24);
        let area = app
            .layout
            .view_area(ID)
            .expect("the lyrics should be shown");
        let rows = (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        (area, rows)
    }

    fn act(app: &mut TestApp, action: Action) {
        app.with_view(ID, |view, cx| view.handle_action(cx, action));
    }

    /// Whether one of `rows` is the selected line, whose text is `text`.
    fn shows_selected(rows: &[String], text: &str) -> bool {
        rows.iter()
            .any(|row| row.starts_with("> ") && row.contains(&format!("{text} ")))
    }

    /// Which rows of the view are underlined, as the line under the cursor
    /// is.
    fn underlined_rows(app: &mut TestApp, mouse: (u16, u16)) -> Vec<bool> {
        app.mouse_position = Some(mouse);
        let buffer = app.render(80, 24);
        let area = app.layout.view_area(ID).unwrap();
        (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .any(|x| buffer[(x, y)].modifier.contains(Modifier::UNDERLINED))
            })
            .collect()
    }

    /// The pointer maps to lyric lines through the rows as drawn, wrapped
    /// lines included: every row of the line under it is underlined.
    #[test]
    fn the_line_under_the_pointer_is_the_one_drawn_there() {
        let long = "a line long enough to wrap in the sidebar column ".repeat(3);
        let mut app = app_with_lyrics(make_lyrics(
            true,
            &[(Some(0), long.as_str()), (Some(3000), "second")],
        ));
        let (area, rows) = draw(&mut app);
        let first = rows
            .iter()
            .position(|row| row.contains("a line"))
            .expect("the first line should be drawn");
        let second = rows
            .iter()
            .position(|row| row.contains("second"))
            .expect("the second line should be drawn");
        assert!(second > first + 1, "the first line should wrap");
        let x = area.x + 3;

        let expected: Vec<bool> = (0..rows.len()).map(|row| row == second).collect();
        assert_eq!(
            underlined_rows(&mut app, (x, area.y + second as u16)),
            expected
        );
        let expected: Vec<bool> = (0..rows.len())
            .map(|row| (first..second).contains(&row))
            .collect();
        assert_eq!(
            underlined_rows(&mut app, (x, area.y + first as u16 + 1)),
            expected
        );
        assert!(
            !underlined_rows(&mut app, (x, area.bottom() - 1))
                .into_iter()
                .any(|underlined| underlined)
        );
    }

    /// With the keyboard, the selection moves from the playing line, and
    /// stops at either end.
    #[test]
    fn the_selection_moves_from_the_playing_line_and_stays_in_bounds() {
        let mut app = app_with_lyrics(numbered(true, 3));
        app.logic
            .set_playing(TrackId("t".into()), Duration::from_millis(1500));
        act(&mut app, Action::MoveDown);
        let (_, rows) = draw(&mut app);
        assert!(shows_selected(&rows, "line 2"), "{rows:#?}");
        act(&mut app, Action::MoveDown);
        let (_, rows) = draw(&mut app);
        assert!(shows_selected(&rows, "line 2"), "{rows:#?}");
        act(&mut app, Action::GotoTop);
        let (_, rows) = draw(&mut app);
        assert!(shows_selected(&rows, "line 0"), "{rows:#?}");
        act(&mut app, Action::GotoBottom);
        let (_, rows) = draw(&mut app);
        assert!(shows_selected(&rows, "line 2"), "{rows:#?}");
    }

    /// With the keyboard, the selection is always brought into view, even
    /// for unsynced lyrics, which don't follow playback.
    #[test]
    fn keyboard_moves_scroll_unsynced_lyrics() {
        let mut app = app_with_lyrics(numbered(false, 60));
        let (area, rows) = draw(&mut app);
        assert!(rows.iter().all(|row| !row.contains("line 40")));
        for _ in 0..40 {
            act(&mut app, Action::MoveDown);
        }
        let (_, rows) = draw(&mut app);
        assert!(shows_selected(&rows, "line 40"), "{rows:#?}");

        act(&mut app, Action::GotoTop);
        let (_, rows) = draw(&mut app);
        assert!(shows_selected(&rows, "line 0"), "{rows:#?}");
        act(&mut app, Action::GotoBottom);
        let (_, rows) = draw(&mut app);
        assert!(shows_selected(&rows, "line 59"), "{rows:#?}");
        assert!(area.height < 60);
    }

    /// After the wheel moves synced lyrics away from the playing line, a
    /// keyboard move still brings the selection into view.
    #[test]
    fn keyboard_moves_after_the_wheel_stay_on_screen() {
        let mut app = app_with_lyrics(numbered(true, 60));
        draw(&mut app);
        app.with_view(ID, |view, cx| view.wheel(cx, 1, 40));
        let (_, rows) = draw(&mut app);
        assert!(rows.iter().all(|row| !row.contains("line 1 ")));
        act(&mut app, Action::MoveDown);
        let (_, rows) = draw(&mut app);
        assert!(shows_selected(&rows, "line 1"), "{rows:#?}");
    }

    /// The wheel over a track's lyrics while they load has nothing to
    /// scroll, so they follow playback once they arrive.
    #[test]
    fn the_wheel_while_lyrics_load_does_not_stop_following() {
        let mut app = app_with_lyrics(numbered(true, 60));
        draw(&mut app);

        let next = TrackId("next".into());
        app.logic.set_playing(next.clone(), Duration::from_secs(40));
        app.lyrics.wants_fetch(&next);
        let inner = &mut *app;
        inner.sidebar.lyrics.start_afresh(&inner.logic);
        draw(&mut app);
        app.with_view(ID, |view, cx| view.wheel(cx, 1, 6));

        app.lyrics.on_lyrics_loaded(&LyricsData {
            track_id: next,
            lyrics: Some(numbered(true, 60)),
        });
        let (_, rows) = draw(&mut app);
        assert!(rows.iter().any(|row| row.contains("line 40 ")), "{rows:#?}");
    }

    /// Presses and releases the lyrics at `(x, y)`.
    fn click(app: &mut TestApp, area: Rect, x: u16, y: u16) {
        assert!(app.with_view(ID, |view, cx| view.press(cx, area, x, y)));
        app.with_view(ID, |view, cx| view.release(cx));
    }

    /// A click seeks to the start of the line drawn where it lands, through
    /// the rows as drawn, wrapped lines included.
    #[test]
    fn a_click_seeks_to_the_line_drawn_there() {
        let long = "a line long enough to wrap in the sidebar column ".repeat(3);
        let mut app = app_with_lyrics(make_lyrics(
            true,
            &[
                (Some(1000), long.as_str()),
                (Some(3000), "second"),
                (Some(5000), "third"),
            ],
        ));
        let (area, rows) = draw(&mut app);
        let row_of = |text: &str| {
            let row = rows.iter().position(|row| row.contains(text)).unwrap();
            area.y + row as u16
        };
        let (first, second) = (row_of("a line"), row_of("second"));
        assert!(second > first + 1, "the first line should wrap");
        let x = area.x + 3;

        click(&mut app, area, x, second);
        assert_eq!(
            app.logic.get_playing_position(),
            Some(Duration::from_secs(3))
        );
        let (area, rows) = draw(&mut app);
        let first = area.y + rows.iter().position(|row| row.contains("a line")).unwrap() as u16;
        click(&mut app, area, x, first + 1);
        assert_eq!(
            app.logic.get_playing_position(),
            Some(Duration::from_secs(1))
        );
    }

    /// A drag on the lyrics scrolls them, as in a list, and stops following
    /// playback, rather than seeking to the line pressed.
    #[test]
    fn a_drag_scrolls_rather_than_seeking() {
        let mut app = app_with_lyrics(numbered(true, 60));
        let (area, _) = draw(&mut app);
        let (x, y) = (area.x + 3, area.y + 10);
        assert!(app.with_view(ID, |view, cx| view.press(cx, area, x, y)));
        app.with_view(ID, |view, cx| view.drag(cx, area, x, y - 6));
        app.with_view(ID, |view, cx| view.release(cx));
        assert_eq!(app.logic.get_playing_position(), Some(Duration::ZERO));
        let (_, rows) = draw(&mut app);
        assert!(rows[0].contains("line 6 "), "{rows:#?}");
    }

    /// The scrollbar can be dragged, which scrolls the lyrics and stops
    /// following playback.
    #[test]
    fn the_scrollbar_drags() {
        let mut app = app_with_lyrics(numbered(true, 60));
        let (area, _) = draw(&mut app);
        let x = area.right() - 1;
        assert!(app.with_view(ID, |view, cx| view.press(cx, area, x, area.bottom() - 1)));
        let (_, rows) = draw(&mut app);
        assert!(rows.last().unwrap().contains("line 59 "), "{rows:#?}");
        app.with_view(ID, |view, cx| {
            view.drag(cx, area, x, area.y + area.height / 2)
        });
        app.with_view(ID, |view, cx| view.release(cx));
        let (_, rows) = draw(&mut app);
        assert!(
            !rows[0].contains("line 0 ") && !rows.last().unwrap().contains("line 59 "),
            "{rows:#?}"
        );
    }
}

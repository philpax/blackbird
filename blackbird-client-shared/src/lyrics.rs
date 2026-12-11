use std::time::Duration;

use blackbird_core::{LyricLine, Lyrics, LyricsData, blackbird_state::TrackId};

/// Find the index of the current lyrics line based on playback position.
/// Returns 0 for unsynced lyrics or if no line matches.
pub fn find_current_lyrics_line(lyrics: &Lyrics, playback_position: Option<Duration>) -> usize {
    if !lyrics.synced {
        return 0;
    }
    let position = playback_position.unwrap_or_default();
    lyrics
        .lines
        .iter()
        .enumerate()
        .rev()
        .find(|(_, line)| line.start.unwrap_or_default() <= position)
        .map(|(idx, _)| idx)
        .unwrap_or(0)
}

/// Lyrics data state for the currently playing track.
///
/// Centralizes lyrics data management and fetch-decision logic so that every
/// frontend shares the same behavior for when to request lyrics and how to
/// store the result.
#[derive(Default)]
pub struct LyricsState {
    /// The track ID for which lyrics are currently loaded or being loaded.
    pub track_id: Option<TrackId>,
    /// The loaded lyrics data, if available.
    pub data: Option<Lyrics>,
    /// Whether a lyrics fetch is currently in progress.
    pub loading: bool,
}

impl LyricsState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Called when a new track starts playing. Updates internal state and
    /// returns `true` if `Logic::request_lyrics` should be called.
    ///
    /// `request_lyrics` is a plain bool decided by the *caller*: it should be
    /// true whenever lyrics will be displayed for the track (inline overlay on,
    /// lyrics in the sidebar, or the lyrics panel open). This keeps the shared
    /// state independent of the display configuration.
    pub fn on_track_started(&mut self, track_id: &TrackId, request_lyrics: bool) -> bool {
        if request_lyrics {
            self.start_fetch(track_id);
        }
        request_lyrics
    }

    /// Marks a fetch for `track_id` as in flight, dropping the lyrics shown.
    fn start_fetch(&mut self, track_id: &TrackId) {
        self.track_id = Some(track_id.clone());
        self.loading = true;
        self.data = None;
    }

    /// Called when lyrics data has been loaded from the server.
    pub fn on_lyrics_loaded(&mut self, loaded: &LyricsData) {
        if self.track_id.as_ref() == Some(&loaded.track_id) {
            self.data = loaded.lyrics.clone();
            self.loading = false;
        }
    }

    /// Called when the lyrics panel is opened while `playing_id` plays.
    /// Returns `true` if `Logic::request_lyrics` should be called (i.e. no
    /// data is already loaded or loading for the track).
    pub fn on_panel_opened(&mut self, playing_id: &TrackId) -> bool {
        if self.track_id.as_ref() == Some(playing_id) {
            return false;
        }
        self.start_fetch(playing_id);
        true
    }

    /// Returns `true` if loaded lyrics are synced and non-empty, meaning the
    /// inline lyrics block should be visible.
    pub fn has_synced_lyrics(&self) -> bool {
        self.data
            .as_ref()
            .is_some_and(|l| l.synced && !l.lines.is_empty())
    }

    /// Returns the current synced lyric line, or `None` if the current line's
    /// text is empty (instrumental break, etc.). Callers should check
    /// [`has_synced_lyrics`](Self::has_synced_lyrics) first to decide whether
    /// to show the inline lyrics block at all.
    pub fn current_inline_line(&self, position: Option<Duration>) -> Option<&LyricLine> {
        let lyrics = self.data.as_ref()?;
        if !lyrics.synced || lyrics.lines.is_empty() {
            return None;
        }
        position?;
        let idx = find_current_lyrics_line(lyrics, position);
        let line = &lyrics.lines[idx];
        if line.text.trim().is_empty() {
            return None;
        }
        Some(line)
    }
}

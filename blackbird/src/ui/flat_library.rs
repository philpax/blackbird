//! The library flattened into the entries the library view draws: a header
//! per group, its tracks, and the spacing the layout settings ask for.
//!
//! A [`FlatLibrary`] is built from one state of the library and the layout
//! settings, and remembers what it was built from, so
//! [`FlatLibrary::is_current`] can tell when it must be rebuilt. It keeps the
//! line on which each entry starts (a
//! [`GroupLayout`](blackbird_client_shared::group_layout::GroupLayout)), so
//! that mapping between entries and lines doesn't walk the library.

use std::{borrow::Cow, collections::HashMap};

use blackbird_client_shared::{
    config::{AlbumArtStyle, Layout},
    group_layout::GroupLayout,
    library_scroll,
};
use blackbird_core::{
    self as bc, LibraryGeneration, SortOrder,
    blackbird_state::{AlbumId, CoverArtId, TrackId},
};

use super::layout::LARGE_ART_TERM_ROWS;

/// A single entry in the flat library list.
#[derive(Debug, Clone)]
pub enum LibraryEntry {
    GroupHeader {
        artist: String,
        album: String,
        year: Option<i32>,
        /// The date the album was added to the library (ISO 8601 format).
        created: Option<String>,
        duration: u32,
        starred: bool,
        album_id: AlbumId,
        cover_art_id: Option<CoverArtId>,
    },
    Track {
        id: TrackId,
        title: String,
        artist: Option<String>,
        album_artist: String,
        track_number: Option<u32>,
        disc_number: Option<u32>,
        duration: Option<u32>,
        starred: bool,
        play_count: Option<u64>,
        /// The group's cover art ID (used in `BelowAlbum` mode).
        cover_art_id: Option<CoverArtId>,
        /// 0-based index of this track within its group (used in `BelowAlbum` mode).
        track_index_in_group: usize,
    },
    /// Padding entry added after the last track in a `BelowAlbum` group when
    /// the group has fewer tracks than the art height, so the art is fully visible.
    GroupSpacer {
        /// The group's cover art ID (used to render art continuation rows).
        cover_art_id: Option<CoverArtId>,
        /// The track index within the group this spacer row corresponds to
        /// (i.e., `track_count + spacer_index`), used for art row calculation.
        art_row_index: usize,
    },
    /// Blank row between albums for visual spacing.
    AlbumGap,
}

impl LibraryEntry {
    /// Returns the track ID of the entry, if it is a track.
    pub fn track_id(&self) -> Option<&TrackId> {
        match self {
            LibraryEntry::Track { id, .. } => Some(id),
            LibraryEntry::GroupHeader { .. }
            | LibraryEntry::GroupSpacer { .. }
            | LibraryEntry::AlbumGap => None,
        }
    }

    pub fn is_track(&self) -> bool {
        self.track_id().is_some()
    }

    pub fn height(&self) -> usize {
        match self {
            LibraryEntry::GroupHeader { .. } => 2,
            LibraryEntry::Track { .. }
            | LibraryEntry::GroupSpacer { .. }
            | LibraryEntry::AlbumGap => 1,
        }
    }

    /// The cover art id of the group this entry belongs to, if any.
    pub fn cover_art_id(&self) -> Option<&CoverArtId> {
        match self {
            LibraryEntry::GroupHeader { cover_art_id, .. }
            | LibraryEntry::Track { cover_art_id, .. }
            | LibraryEntry::GroupSpacer { cover_art_id, .. } => cover_art_id.as_ref(),
            LibraryEntry::AlbumGap => None,
        }
    }
}

/// Assembles a flat list of library entries from `(header, tracks)` group
/// pairs, inserting spacer and gap entries according to the layout.
fn assemble(
    groups: impl IntoIterator<Item = (LibraryEntry, Vec<LibraryEntry>)>,
    album_art_style: AlbumArtStyle,
    album_spacing: usize,
) -> Vec<LibraryEntry> {
    let groups: Vec<_> = groups.into_iter().collect();
    let group_count = groups.len();
    let mut result = Vec::new();

    for (group_index, (header, tracks)) in groups.into_iter().enumerate() {
        let cover_art_id = header.cover_art_id().cloned();
        let track_count = tracks.len();

        result.push(header);
        result.extend(tracks);

        // In BelowAlbum mode, pad short groups so the art is fully visible.
        if album_art_style == AlbumArtStyle::BelowAlbum && track_count < LARGE_ART_TERM_ROWS {
            result.extend((track_count..LARGE_ART_TERM_ROWS).map(|art_row_index| {
                LibraryEntry::GroupSpacer {
                    cover_art_id: cover_art_id.clone(),
                    art_row_index,
                }
            }));
        }

        // Gaps go between albums, not after the last one.
        if group_index + 1 < group_count {
            result.extend((0..album_spacing).map(|_| LibraryEntry::AlbumGap));
        }
    }

    result
}

/// What a [`FlatLibrary`] was built from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BuildKey {
    pub generation: LibraryGeneration,
    pub album_art_style: AlbumArtStyle,
    pub album_spacing: usize,
    pub sort_order: SortOrder,
}

impl BuildKey {
    /// The key for the logic's library under `layout`.
    pub fn of(logic: &bc::Logic, layout: &Layout) -> Self {
        let sort_order = logic.get_sort_order();
        Self {
            generation: logic.library().generation(),
            album_art_style: layout.album_art_style,
            album_spacing: layout.album_spacing,
            sort_order,
        }
    }
}

/// The library as entries. See the module documentation.
#[derive(Debug, Default)]
pub(crate) struct FlatLibrary {
    entries: Vec<LibraryEntry>,
    lines: GroupLayout,
    /// The entry of each track.
    track_entries: HashMap<TrackId, usize>,
    /// The scroll indicator label of each group, with the lines the group
    /// takes, for [`library_scroll::compute_positions`].
    scroll_labels: Vec<(String, usize)>,
    /// The position of the playing track as a fraction of the lines, cached
    /// for the track it was computed for.
    track_position: Option<(TrackId, Option<f32>)>,
    key: Option<BuildKey>,
}

impl FlatLibrary {
    /// Builds the flat library of the logic's library under `key`.
    pub fn build(logic: &bc::Logic, key: BuildKey) -> Self {
        let library = logic.library();
        let groups = library.groups().iter().map(|group| {
            let header = LibraryEntry::GroupHeader {
                artist: group.artist.to_string(),
                album: group.album.to_string(),
                year: group.year,
                created: library
                    .album(&group.album_id)
                    .map(|a| a.created.to_string()),
                duration: group.duration,
                starred: group.starred,
                album_id: group.album_id.clone(),
                cover_art_id: group.cover_art_id.clone(),
            };
            let tracks = group
                .tracks
                .iter()
                .enumerate()
                .filter_map(|(track_index, track_id)| {
                    let track = library.track(track_id)?;
                    Some(LibraryEntry::Track {
                        id: track.id.clone(),
                        title: track.title.to_string(),
                        artist: track.artist.as_ref().map(|a| a.to_string()),
                        album_artist: group.artist.to_string(),
                        track_number: track.track,
                        disc_number: track.disc_number,
                        duration: track.duration,
                        starred: track.starred,
                        play_count: track.play_count,
                        cover_art_id: group.cover_art_id.clone(),
                        track_index_in_group: track_index,
                    })
                })
                .collect();
            (header, tracks)
        });
        let entries = assemble(groups, key.album_art_style, key.album_spacing);
        Self::from_entries(entries, Some(key))
    }

    /// Indexes `entries`, built under `key`.
    fn from_entries(entries: Vec<LibraryEntry>, key: Option<BuildKey>) -> Self {
        let lines = GroupLayout::from_items(&entries, LibraryEntry::height);
        let track_entries = entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| Some((entry.track_id()?.clone(), index)))
            .collect();
        let sort_order = key.map(|key| key.sort_order).unwrap_or_default();
        let mut scroll_labels: Vec<(String, usize)> = Vec::new();
        for entry in &entries {
            match entry {
                LibraryEntry::GroupHeader { .. } => {
                    scroll_labels.push((scroll_label(entry, sort_order), entry.height()));
                }
                LibraryEntry::Track { .. }
                | LibraryEntry::GroupSpacer { .. }
                | LibraryEntry::AlbumGap => {
                    if let Some(last) = scroll_labels.last_mut() {
                        last.1 += entry.height();
                    }
                }
            }
        }
        Self {
            entries,
            lines,
            track_entries,
            scroll_labels,
            track_position: None,
            key,
        }
    }

    /// Whether this was built from what `key` describes.
    pub fn is_current(&self, key: BuildKey) -> bool {
        self.key == Some(key)
    }

    pub fn entries(&self) -> &[LibraryEntry] {
        &self.entries
    }

    pub fn get(&self, index: usize) -> Option<&LibraryEntry> {
        self.entries.get(index)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The number of lines all the entries take.
    pub fn total_lines(&self) -> usize {
        self.lines.total_lines()
    }

    /// The line on which entry `index` starts.
    pub fn line_of(&self, index: usize) -> usize {
        self.lines.start_of(index)
    }

    /// The entry `line` belongs to, with the line of the entry it is.
    pub fn entry_at_line(&self, line: usize) -> Option<(usize, usize)> {
        self.lines.item_at(line)
    }

    /// The first entry with a line on screen when `line` is the top line:
    /// the entry containing it, or the last entry past the end.
    pub fn first_on_screen(&self, line: usize) -> usize {
        self.entry_at_line(line)
            .map_or(self.len().saturating_sub(1), |(index, _)| index)
    }

    /// The entries with a line in `lines`.
    pub fn on_screen(&self, lines: std::ops::Range<usize>) -> std::ops::Range<usize> {
        self.lines.visible(lines, 0)
    }

    /// The entry of `track_id`, if it is in the library.
    pub fn find_track(&self, track_id: &TrackId) -> Option<usize> {
        self.track_entries.get(track_id).copied()
    }

    /// The first track at or after entry `index`.
    pub fn track_at_or_after(&self, index: usize) -> Option<usize> {
        (index..self.len()).find(|&i| self.entries[i].is_track())
    }

    /// The last track at or before entry `index`.
    pub fn track_at_or_before(&self, index: usize) -> Option<usize> {
        (0..=index.min(self.len().checked_sub(1)?))
            .rev()
            .find(|&i| self.entries[i].is_track())
    }

    /// The track that stands for entry `index` when the cursor lands on it:
    /// the entry itself if it is a track, or a header's first track.
    pub fn track_for(&self, index: usize) -> Option<usize> {
        match self.entries.get(index)? {
            LibraryEntry::Track { .. } => Some(index),
            LibraryEntry::GroupHeader { .. } => self
                .get(index + 1)
                .is_some_and(LibraryEntry::is_track)
                .then_some(index + 1),
            LibraryEntry::GroupSpacer { .. } | LibraryEntry::AlbumGap => None,
        }
    }

    /// The first track of album `album_id`.
    pub fn first_track_of_album(&self, album_id: &AlbumId) -> Option<usize> {
        let header = self.entries.iter().position(|entry| {
            matches!(entry, LibraryEntry::GroupHeader { album_id: id, .. } if id == album_id)
        })?;
        self.track_for(header)
    }

    /// The overlay title ("artist – album") of the group entry `index` is in.
    pub fn group_title(&self, index: usize) -> Option<String> {
        self.entries[..=index.min(self.len().checked_sub(1)?)]
            .iter()
            .rev()
            .find_map(|entry| match entry {
                LibraryEntry::GroupHeader { artist, album, .. } => {
                    Some(format!("{artist} \u{2013} {album}"))
                }
                _ => None,
            })
    }

    /// The scroll indicator labels for an indicator `height` rows tall, each
    /// with the row it starts on.
    pub fn scroll_label_rows(&self, height: usize) -> Vec<(String, usize)> {
        library_scroll::compute_positions(
            self.scroll_labels
                .iter()
                .map(|(label, lines)| (Cow::Borrowed(label.as_str()), *lines)),
            height,
        )
    }

    /// Where `track_id` is in the library, as a fraction of its lines, or
    /// `None` if it isn't in the library.
    pub fn track_position(&mut self, track_id: &TrackId) -> Option<f32> {
        if let Some((cached, position)) = &self.track_position
            && cached == track_id
        {
            return *position;
        }
        let position = library_scroll::compute_item_position(
            self.entries
                .iter()
                .map(|entry| (entry.track_id() == Some(track_id), entry.height())),
        );
        self.track_position = Some((track_id.clone(), position));
        position
    }
}

/// The scroll indicator label of the group headed by `header` in
/// `sort_order`: its artist's initial, its year, or the year it was added.
fn scroll_label(header: &LibraryEntry, sort_order: SortOrder) -> String {
    let LibraryEntry::GroupHeader {
        artist,
        year,
        created,
        ..
    } = header
    else {
        return String::new();
    };
    match sort_order {
        SortOrder::Alphabetical => artist.chars().next().unwrap_or('?').to_string(),
        SortOrder::NewestFirst => year.map_or_else(|| "?".to_string(), |y| y.to_string()),
        SortOrder::RecentlyAdded => created
            .as_ref()
            .map(|c| c.chars().take(4).collect::<String>())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "?".to_string()),
        SortOrder::MostPlayed => String::new(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use blackbird_core::test_support::raw_library;

    use super::*;
    use crate::test_support::test_app;

    /// A flat library of `entries` with no build key.
    pub(crate) fn flat(entries: Vec<LibraryEntry>) -> FlatLibrary {
        FlatLibrary::from_entries(entries, None)
    }

    fn header(album: &str) -> LibraryEntry {
        LibraryEntry::GroupHeader {
            artist: "artist".into(),
            album: album.into(),
            year: None,
            created: None,
            duration: 0,
            starred: false,
            album_id: AlbumId(album.into()),
            cover_art_id: None,
        }
    }

    fn track(id: &str) -> LibraryEntry {
        LibraryEntry::Track {
            id: TrackId(id.into()),
            title: id.into(),
            artist: None,
            album_artist: "artist".into(),
            track_number: None,
            disc_number: None,
            duration: None,
            starred: false,
            play_count: None,
            cover_art_id: None,
            track_index_in_group: 0,
        }
    }

    fn sample() -> FlatLibrary {
        flat(vec![
            header("a"),
            track("a1"),
            track("a2"),
            LibraryEntry::AlbumGap,
            header("b"),
            track("b1"),
        ])
    }

    #[test]
    fn entries_map_to_lines_and_back() {
        let flat = sample();
        assert_eq!(flat.total_lines(), 8);
        assert_eq!(flat.line_of(1), 2);
        assert_eq!(flat.line_of(5), 7);
        assert_eq!(flat.entry_at_line(1), Some((0, 1)));
        assert_eq!(flat.entry_at_line(6), Some((4, 1)));
        assert_eq!(flat.entry_at_line(8), None);
        assert_eq!(flat.first_on_screen(100), 5);
    }

    #[test]
    fn navigation_lands_on_tracks() {
        let flat = sample();
        assert_eq!(flat.track_at_or_after(3), Some(5));
        assert_eq!(flat.track_at_or_before(4), Some(2));
        assert_eq!(flat.track_at_or_before(0), None);
        assert_eq!(flat.track_for(0), Some(1));
        assert_eq!(flat.track_for(3), None);
        assert_eq!(flat.find_track(&TrackId("b1".into())), Some(5));
        assert_eq!(flat.first_track_of_album(&AlbumId("b".into())), Some(5));
        assert_eq!(flat.group_title(2).as_deref(), Some("artist \u{2013} a"));
    }

    #[test]
    fn the_track_position_is_a_fraction_of_the_lines() {
        let mut flat = sample();
        assert_eq!(flat.track_position(&TrackId("b1".into())), Some(7.0 / 8.0));
        assert_eq!(flat.track_position(&TrackId("missing".into())), None);
    }

    #[test]
    fn the_build_key_follows_the_library_and_the_layout() {
        let app = test_app();
        app.logic
            .replace_library(raw_library(&[("A", &["a1", "a2"])]));
        let mut layout = app.config.shared.layout.shared.clone();
        let key = BuildKey::of(&app.logic, &layout);
        let flat = FlatLibrary::build(&app.logic, key);
        assert!(flat.is_current(BuildKey::of(&app.logic, &layout)));

        layout.album_art_style = match layout.album_art_style {
            AlbumArtStyle::LeftOfAlbum => AlbumArtStyle::BelowAlbum,
            AlbumArtStyle::BelowAlbum => AlbumArtStyle::LeftOfAlbum,
        };
        assert!(!flat.is_current(BuildKey::of(&app.logic, &layout)));

        let layout = app.config.shared.layout.shared.clone();
        app.logic
            .replace_library(raw_library(&[("A", &["a1", "a2"])]));
        assert!(!flat.is_current(BuildKey::of(&app.logic, &layout)));
    }

    #[test]
    fn below_album_art_pads_short_groups() {
        let entries = assemble(
            [(header("a"), vec![track("a1")])],
            AlbumArtStyle::BelowAlbum,
            1,
        );
        assert_eq!(entries.len(), 1 + LARGE_ART_TERM_ROWS);
        let entries = assemble(
            [(header("a"), vec![track("a1")]), (header("b"), vec![])],
            AlbumArtStyle::LeftOfAlbum,
            2,
        );
        assert_eq!(entries.len(), 2 + 2 + 1);
    }
}

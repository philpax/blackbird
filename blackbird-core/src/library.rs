//! The library as frontends see it: its tracks, albums, and groups in the
//! current sort order, the search index over them, and the local changes
//! (stars and play counts) kept across a refresh.
use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, VecDeque},
    ops::Bound,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering as AtomicOrdering},
    },
};

use blackbird_state::{
    Album, AlbumId, AlbumPlayStats, AlphabeticalOrder, BuiltLibrary, Group, Track, TrackId,
    YearOrder, compare_years,
};
use icu_normalizer::DecomposingNormalizer;
use icu_properties::{CodePointMapData, props::CanonicalCombiningClass};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::SortOrder;

const SEARCH_CACHE_SIZE: usize = 50;

/// Identifies one state of the library's contents. It changes whenever the
/// library does (including when it is replaced or re-sorted), so a frontend
/// can cache what it derives from the library and rebuild only when the
/// generation it built from is no longer current.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LibraryGeneration(u64);

impl LibraryGeneration {
    /// A generation no library has had before. Generations are unique across
    /// libraries, so a replaced library can't repeat its predecessor's.
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, AtomicOrdering::Relaxed))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PlayCountRead(u64);

impl PlayCountRead {
    pub(crate) fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, AtomicOrdering::Relaxed))
    }
}

impl Default for LibraryGeneration {
    fn default() -> Self {
        Self::next()
    }
}

/// The tracks, albums, and groups of the library, in the current sort order,
/// with a search index over them.
///
/// Frontends read it through [`Logic::library`](crate::Logic::library); only
/// the logic changes it.
#[derive(Default)]
pub struct Library {
    /// Every track in the library, in display order.
    pub(crate) track_ids: Vec<TrackId>,
    /// The details of every track in the library, plus those of tracks kept
    /// for playback that are not (or not yet) in the library itself.
    pub(crate) track_map: FxHashMap<TrackId, Track>,
    pub(crate) groups: Vec<Arc<Group>>,
    pub(crate) albums: FxHashMap<AlbumId, Album>,
    /// The order of `groups`.
    sort_order: SortOrder,
    is_loaded: bool,
    generation: LibraryGeneration,

    /// The index into `groups` of each album's group.
    album_to_group_index: FxHashMap<AlbumId, usize>,

    // The library's layout when it was last populated. Sorting only reorders
    // the groups, so data keyed by this layout stays valid across re-sorts,
    // and needs only the small `group_positions` to be kept up to date.
    /// The track IDs in populated order; the search index refers to tracks by
    /// their position in this list.
    populated_track_ids: Vec<TrackId>,
    /// The position in `populated_track_ids` of each populated group's first
    /// track, in populated order.
    populated_group_starts: Vec<u32>,
    /// The populated group of each track.
    track_populated_groups: FxHashMap<TrackId, u32>,
    /// The populated group of each entry of `groups`.
    group_populated_indices: Vec<u32>,
    /// The index into `groups` of each populated group.
    group_positions: Vec<u32>,

    /// Inverted search index: normalized word → track positions (into
    /// `populated_track_ids`). Each posting list is sorted and deduplicated.
    word_index: BTreeMap<SmolStr, Vec<u32>>,

    /// The results of recent searches. Behind a lock so that searching only
    /// needs a shared reference, like every other read.
    search_cache: Mutex<SearchCache>,

    /// Tracks whose starred status was changed locally since the last library
    /// refresh began. The refresh may have read them before the change, so
    /// [`Self::carry_over_from`] keeps the local values.
    locally_starred_tracks: FxHashSet<TrackId>,
    /// Tracks whose play count was updated locally since the last library
    /// refresh began; see `locally_starred_tracks`.
    play_count_reads: FxHashMap<TrackId, PlayCountRead>,
    /// Albums whose starred status was changed locally since the last library
    /// refresh began; see `locally_starred_tracks`.
    locally_starred_albums: FxHashSet<AlbumId>,
}
/// The results of the last [`SEARCH_CACHE_SIZE`] searches.
#[derive(Default)]
struct SearchCache {
    results: FxHashMap<String, Vec<TrackId>>,
    order: VecDeque<String>,
}

impl SearchCache {
    fn get(&self, key: &str) -> Option<Vec<TrackId>> {
        self.results.get(key).cloned()
    }

    fn insert(&mut self, key: String, results: Vec<TrackId>) {
        self.results.insert(key.clone(), results);
        self.order.push_back(key);
        if self.order.len() > SEARCH_CACHE_SIZE
            && let Some(oldest) = self.order.pop_front()
        {
            self.results.remove(&oldest);
        }
    }

    fn clear(&mut self) {
        self.results.clear();
        self.order.clear();
    }
}

impl Library {
    /// The details of `track_id`, if it is known. This includes tracks kept
    /// for playback that aren't in the library itself.
    pub fn track(&self, track_id: &TrackId) -> Option<&Track> {
        self.track_map.get(track_id)
    }

    pub fn album(&self, album_id: &AlbumId) -> Option<&Album> {
        self.albums.get(album_id)
    }

    /// The groups (albums) of the library, in the current sort order.
    pub fn groups(&self) -> &[Arc<Group>] {
        &self.groups
    }

    pub fn track_count(&self) -> usize {
        self.track_ids.len()
    }

    /// Whether the library has been loaded, from the cache or the server.
    pub fn is_loaded(&self) -> bool {
        self.is_loaded
    }

    /// The order of [`Self::groups`].
    pub fn sort_order(&self) -> SortOrder {
        self.sort_order
    }

    /// The current state of the library's contents; see
    /// [`LibraryGeneration`].
    pub fn generation(&self) -> LibraryGeneration {
        self.generation
    }

    /// Returns the index into [`Self::groups`] of the group containing
    /// `track_id`.
    pub fn group_index_of(&self, track_id: &TrackId) -> Option<usize> {
        let populated_group = *self.track_populated_groups.get(track_id)?;
        Some(self.group_positions[populated_group as usize] as usize)
    }

    /// The tracks matching `query`, in library order. Each word of the query
    /// must prefix a word of the track's artist, album, or title, ignoring
    /// case, diacritics, and punctuation.
    pub fn search(&self, query: &str) -> Vec<TrackId> {
        let cache_key = query.to_lowercase();
        if let Some(cached) = self.search_cache.lock().unwrap().get(&cache_key) {
            return cached;
        }
        let results = self.run_search(query);
        self.search_cache
            .lock()
            .unwrap()
            .insert(cache_key, results.clone());
        results
    }
}

/// Changing the library, which only the logic does. Every change must call
/// [`Self::changed`].
impl Library {
    /// Moves the library on to a new [`LibraryGeneration`], so that frontends
    /// rebuild what they derived from it.
    fn changed(&mut self) {
        self.generation = LibraryGeneration::next();
    }

    /// An empty library, whose groups will be in `sort_order`.
    pub(crate) fn new(sort_order: SortOrder) -> Self {
        Self {
            sort_order,
            ..Self::default()
        }
    }

    /// Fills the library with `fetched`, in the library's sort order.
    pub(crate) fn populate(&mut self, fetched: BuiltLibrary) {
        self.albums = fetched.albums;
        self.track_map = fetched.track_map;
        self.groups = fetched.groups;

        self.populated_track_ids.clear();
        self.populated_group_starts.clear();
        self.track_populated_groups.clear();
        self.track_populated_groups.reserve(self.track_map.len());
        for (group_idx, group) in self.groups.iter().enumerate() {
            self.populated_group_starts
                .push(self.populated_track_ids.len() as u32);
            for track_id in &group.tracks {
                self.populated_track_ids.push(track_id.clone());
                self.track_populated_groups
                    .insert(track_id.clone(), group_idx as u32);
            }
        }
        self.group_populated_indices = (0..self.groups.len() as u32).collect();
        self.rebuild_word_index();

        self.sort();

        self.is_loaded = true;
    }

    /// Marks the start of a library refresh, from which point local edits are
    /// tracked so that [`Self::carry_over_from`] can carry them over.
    pub(crate) fn begin_refresh(&mut self) {
        self.locally_starred_tracks.clear();
        self.play_count_reads.clear();
        self.locally_starred_albums.clear();
    }

    /// Takes over the state of `previous` that a fresh fetch doesn't capture,
    /// in preparation for replacing it with this library.
    ///
    /// Local edits made to `previous` since [`Self::begin_refresh`] are
    /// carried over, as the fetch may predate them, and so is its sort order,
    /// which may have changed while this library was built. `keep_track` (e.g. the
    /// track that is currently playing) is kept in `track_map` even if it is no
    /// longer on the server, so that its details remain available until it
    /// stops playing; it won't appear in the library itself.
    pub(crate) fn carry_over_from(&mut self, previous: &Library, keep_track: Option<&TrackId>) {
        self.changed();
        for track_id in &previous.locally_starred_tracks {
            if let (Some(local), Some(track)) = (
                previous.track_map.get(track_id),
                self.track_map.get_mut(track_id),
            ) {
                track.starred = local.starred;
            }
        }

        let mut play_counts_changed = false;
        for (track_id, &read) in &previous.play_count_reads {
            if let (Some(local), Some(track)) = (
                previous.track_map.get(track_id),
                self.track_map.get_mut(track_id),
            ) {
                self.play_count_reads.insert(track_id.clone(), read);
                play_counts_changed |= track.play_count != local.play_count;
                track.play_count = local.play_count;
            }
        }

        for album_id in &previous.locally_starred_albums {
            if let Some(local) = previous.albums.get(album_id) {
                self.apply_album_starred(album_id, local.starred);
            }
        }

        if let Some(track_id) = keep_track
            && !self.track_map.contains_key(track_id)
            && let Some(track) = previous.track_map.get(track_id)
        {
            if let Some(album_id) = &track.album_id
                && !self.albums.contains_key(album_id)
                && let Some(album) = previous.albums.get(album_id)
            {
                self.albums.insert(album_id.clone(), album.clone());
            }
            self.track_map.insert(track_id.clone(), track.clone());
        }

        if previous.sort_order != self.sort_order {
            self.set_sort_order(previous.sort_order);
        } else if play_counts_changed && self.sort_order == SortOrder::MostPlayed {
            self.sort();
        }
    }

    /// Replaces the library with a freshly fetched one; see
    /// [`Self::carry_over_from`]. Production code builds the new library
    /// outside the state lock instead (see `InitialFetch::apply`).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn replace(&mut self, fetched: BuiltLibrary, keep_track: Option<&TrackId>) {
        let mut library = Self::new(self.sort_order);
        library.populate(fetched);
        library.carry_over_from(self, keep_track);
        *self = library;
    }

    /// Adds the details of `track` without adding it to the library itself,
    /// so that it can be played (e.g. a restored track) before the library
    /// has loaded. [`Self::carry_over_from`] decides whether they survive a
    /// replacement of the library.
    pub(crate) fn insert_track_details(&mut self, track: Track) {
        self.changed();
        self.track_map.insert(track.id.clone(), track);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_loaded(&mut self, loaded: bool) {
        self.changed();
        self.is_loaded = loaded;
    }

    pub(crate) fn album_play_stats(&self) -> BTreeMap<AlbumId, AlbumPlayStats> {
        self.albums
            .iter()
            .map(|(id, album)| (id.clone(), AlbumPlayStats::from(album)))
            .collect()
    }

    pub(crate) fn apply_play_counts(
        &mut self,
        read: PlayCountRead,
        counts: impl IntoIterator<Item = (TrackId, Option<u64>)>,
        album_stats: Option<BTreeMap<AlbumId, AlbumPlayStats>>,
    ) {
        let mut changed = false;
        let mut sort = false;
        let mut conflicting_read = false;
        for (id, count) in counts {
            let Some(track) = self.track_map.get_mut(&id) else {
                continue;
            };
            if self
                .play_count_reads
                .get(&id)
                .is_some_and(|&last| last > read)
            {
                conflicting_read |= track.play_count != count;
                continue;
            }
            if track.play_count != count {
                changed = true;
                sort |= track.play_count.unwrap_or(0) != count.unwrap_or(0)
                    && self.track_populated_groups.contains_key(&id);
                track.play_count = count;
            }
            self.play_count_reads.insert(id, read);
        }
        if !conflicting_read && let Some(stats) = album_stats {
            for (id, stats) in stats {
                if let Some(album) = self.albums.get_mut(&id) {
                    changed |= album.play_count != stats.play_count || album.played != stats.played;
                    album.play_count = stats.play_count;
                    album.played = stats.played;
                }
            }
        }
        if sort && self.sort_order == SortOrder::MostPlayed {
            self.sort();
        } else if changed {
            self.changed();
        }
    }

    pub(crate) fn set_track_starred(&mut self, track_id: &TrackId, starred: bool) -> Option<bool> {
        self.changed();
        self.locally_starred_tracks.insert(track_id.clone());
        let mut old_starred = None;
        if let Some(track) = self.track_map.get_mut(track_id) {
            old_starred = Some(track.starred);
            track.starred = starred;
        }
        old_starred
    }

    pub(crate) fn set_album_starred(&mut self, album_id: &AlbumId, starred: bool) -> Option<bool> {
        self.locally_starred_albums.insert(album_id.clone());
        self.apply_album_starred(album_id, starred)
    }

    fn apply_album_starred(&mut self, album_id: &AlbumId, starred: bool) -> Option<bool> {
        self.changed();
        let mut old_starred = None;

        if let Some(album) = self.albums.get_mut(album_id) {
            old_starred = Some(album.starred);
            album.starred = starred;
        }
        if let Some(group_idx) = self.album_to_group_index.get(album_id)
            && let Some(group) = self.groups.get(*group_idx)
        {
            let group = Group {
                starred,
                ..(**group).clone()
            };
            self.groups[*group_idx] = Arc::new(group);
        }

        old_starred
    }

    fn run_search(&self, query: &str) -> Vec<TrackId> {
        let variants = normalize_variants(query);

        let mut matching_indices: BTreeSet<u32> = BTreeSet::new();

        for variant in &variants {
            let tokens: SmallVec<[&str; 4]> = variant.split_whitespace().collect();
            if tokens.is_empty() {
                continue;
            }

            let mut variant_matches: Option<BTreeSet<u32>> = None;
            for token in &tokens {
                let token_matches = self.indices_with_word_prefix(token);
                variant_matches = Some(match variant_matches {
                    None => token_matches,
                    Some(existing) => existing
                        .intersection(&token_matches)
                        .copied()
                        .collect::<BTreeSet<_>>(),
                });
                if variant_matches.as_ref().is_some_and(|m| m.is_empty()) {
                    break;
                }
            }

            if let Some(vm) = variant_matches {
                matching_indices.extend(vm);
            }
        }

        // Order the matches as they appear in the library. Positions within a
        // populated group are in track order, and whole groups are ordered by
        // their current position.
        let mut matches: Vec<(u32, u32)> = matching_indices
            .into_iter()
            .map(|idx| {
                let populated_group = self
                    .populated_group_starts
                    .partition_point(|&start| start <= idx)
                    - 1;
                (self.group_positions[populated_group], idx)
            })
            .collect();
        matches.sort_unstable();
        matches
            .into_iter()
            .map(|(_, idx)| self.populated_track_ids[idx as usize].clone())
            .collect()
    }

    /// Returns the positions in `populated_track_ids` of the tracks indexed
    /// under any word that starts with `prefix`.
    fn indices_with_word_prefix(&self, prefix: &str) -> BTreeSet<u32> {
        let mut matches = BTreeSet::new();
        for (word, indices) in self
            .word_index
            .range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
        {
            if !word.starts_with(prefix) {
                break;
            }
            matches.extend(indices.iter().copied());
        }
        matches
    }

    /// Sorts the groups in `order` from now on.
    pub(crate) fn set_sort_order(&mut self, order: SortOrder) {
        self.sort_order = order;
        self.sort();
    }

    /// Sorts the groups in the library's sort order and rebuilds the
    /// structures that depend on the order.
    fn sort(&mut self) {
        self.changed();
        let order = self.sort_order;
        let groups = &self.groups;
        let alphabetical = AlphabeticalOrder::new();
        let cmp_alphabetical = |a: usize, b: usize| alphabetical.compare(&groups[a], &groups[b]);

        let mut permutation: Vec<usize> = (0..groups.len()).collect();
        match order {
            SortOrder::Alphabetical => {
                permutation.sort_by(|&a, &b| cmp_alphabetical(a, b));
            }
            SortOrder::NewestFirst => {
                permutation.sort_by(|&a, &b| {
                    compare_years(groups[a].year, groups[b].year, YearOrder::NewestFirst)
                        .then_with(|| cmp_alphabetical(a, b))
                });
            }
            SortOrder::RecentlyAdded => {
                let created: Vec<Option<&str>> = groups
                    .iter()
                    .map(|g| {
                        self.albums
                            .get(&g.album_id)
                            .map(|album| album.created.as_str())
                    })
                    .collect();
                permutation.sort_by(|&a, &b| {
                    created[b]
                        .cmp(&created[a])
                        .then_with(|| cmp_alphabetical(a, b))
                });
            }
            SortOrder::MostPlayed => {
                let avg_playcounts: Vec<Option<f64>> = groups
                    .iter()
                    .map(|group| {
                        let mut total: u64 = 0;
                        let mut count: u64 = 0;
                        for track_id in &group.tracks {
                            if let Some(track) = self.track_map.get(track_id)
                                && let Some(pc) = track.play_count
                                && pc > 0
                            {
                                total += pc;
                                count += 1;
                            }
                        }
                        (count > 0).then_some(total as f64 / count as f64)
                    })
                    .collect();
                permutation.sort_by(|&a, &b| match (avg_playcounts[a], avg_playcounts[b]) {
                    (Some(a_val), Some(b_val)) => b_val
                        .partial_cmp(&a_val)
                        .unwrap_or(Ordering::Equal)
                        .then_with(|| cmp_alphabetical(a, b)),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => cmp_alphabetical(a, b),
                });
            }
        }
        self.groups = permutation
            .iter()
            .map(|&i| self.groups[i].clone())
            .collect();
        self.group_populated_indices = permutation
            .iter()
            .map(|&i| self.group_populated_indices[i])
            .collect();

        self.group_positions = vec![0; self.groups.len()];
        for (position, &populated_group) in self.group_populated_indices.iter().enumerate() {
            self.group_positions[populated_group as usize] = position as u32;
        }

        self.track_ids.clear();
        self.track_ids.extend(
            self.groups
                .iter()
                .flat_map(|group| group.tracks.iter().cloned()),
        );

        self.album_to_group_index.clear();
        for (group_idx, group) in self.groups.iter().enumerate() {
            self.album_to_group_index
                .insert(group.album_id.clone(), group_idx);
        }

        // Cached results are in the previous order.
        self.search_cache.get_mut().unwrap().clear();
    }

    /// Rebuilds the inverted word index over `populated_track_ids`.
    ///
    /// A track is indexed under the words of its artist, album name, and
    /// title. Normalizing each part separately yields the same words as
    /// normalizing them joined by spaces (normalization works per character,
    /// and the parts are only ever split on whitespace), which lets the artist
    /// and album words be computed once rather than for every track.
    fn rebuild_word_index(&mut self) {
        let mut postings_by_word: FxHashMap<SmolStr, Vec<u32>> = FxHashMap::default();
        let mut artist_words: FxHashMap<&str, SmallVec<[SmolStr; 4]>> = FxHashMap::default();
        let mut album_words: FxHashMap<&AlbumId, SmallVec<[SmolStr; 4]>> = FxHashMap::default();
        for (idx, track_id) in self.populated_track_ids.iter().enumerate() {
            let idx = idx as u32;
            let track = self.track_map.get(track_id).unwrap();
            let album = track.album_id.as_ref().and_then(|id| self.albums.get(id));
            let artist = track
                .artist
                .as_deref()
                .or(album.as_ref().map(|a| a.artist.as_str()));

            let mut add = |words: &[SmolStr]| {
                for word in words {
                    // Tracks are iterated in ascending order, so the posting
                    // list for a word grows monotonically. Checking `last()` is
                    // enough to avoid duplicates without a post-pass.
                    let postings = match postings_by_word.get_mut(word) {
                        Some(postings) => postings,
                        None => postings_by_word.entry(word.clone()).or_default(),
                    };
                    if postings.last() != Some(&idx) {
                        postings.push(idx);
                    }
                }
            };
            if let Some(artist) = artist {
                add(artist_words
                    .entry(artist)
                    .or_insert_with(|| index_words(artist)));
            }
            if let Some(album) = album {
                add(album_words
                    .entry(&album.id)
                    .or_insert_with(|| index_words(&album.name)));
            }
            add(&index_words(&track.title));
        }

        self.word_index = postings_by_word.into_iter().collect();
    }
}

/// Returns the distinct words that `s` is indexed under: the words of each of
/// its [normalized variants](normalize_variants).
fn index_words(s: &str) -> SmallVec<[SmolStr; 4]> {
    let mut words: SmallVec<[SmolStr; 4]> = SmallVec::new();
    for variant in normalize_variants(s) {
        for word in variant.split_whitespace() {
            if !words.iter().any(|w| w == word) {
                words.push(SmolStr::new(word));
            }
        }
    }
    words
}

/// Maps curly quotes and dashes to their ASCII equivalents.
///
/// These have no NFKD compatibility decomposition, so they would survive
/// [`fold_diacritics`] unchanged and break matching. Mapping them to ASCII
/// lets the downstream punctuation handling treat them uniformly. Other
/// lookalikes (the ellipsis, non-breaking and narrow spaces, and full-width
/// letters) do decompose, so the NFKD fold handles them.
fn fold_lookalikes(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
            '\u{2013}' | '\u{2014}' | '\u{2015}' => '-',
            _ => c,
        })
        .collect()
}

/// Folds diacritics so that e.g. `"Röyksopp"` becomes `"Royksopp"`.
///
/// Uses NFKD decomposition (breaking precomposed accented characters into a
/// base plus combining marks) and then strips anything with a non-zero
/// canonical combining class. Non-Latin scripts without combining marks
/// (Cyrillic, CJK, etc.) pass through unchanged.
///
/// This mirrors the "primary strength" collation that `blackbird-state` uses
/// for sorting — the goal is to treat `"é"` and `"e"` as the same character
/// for search, just as they compare equal for sort ordering.
fn fold_diacritics(s: &str) -> String {
    let nfkd = DecomposingNormalizer::new_nfkd();
    let ccc = CodePointMapData::<CanonicalCombiningClass>::new();
    nfkd.normalize_iter(s.chars())
        .filter(|c| ccc.get(*c) == CanonicalCombiningClass::NotReordered)
        .collect()
}

/// Returns deduplicated normalized variants of `s` for indexing or querying.
///
/// The input is first passed through [`fold_lookalikes`] (mapping typographic
/// characters to ASCII), then folded via [`fold_diacritics`], then up to two
/// further forms are emitted:
/// - `stripped`: lowercase, with ASCII punctuation removed outright.
/// - `spaced`: lowercase, with ASCII punctuation replaced by spaces and runs
///   of whitespace collapsed.
///
/// The two forms coincide when the folded input contains no punctuation (or
/// when punctuation is already adjacent to whitespace), so in the common case
/// only one variant is returned. Indexing and querying both apply this
/// function, so e.g. a query of `"ac dc"` finds a track titled `"AC/DC"` via
/// the spaced variant, while `"acdc"` finds it via the stripped variant, and
/// `"royksopp"` finds `"Röyksopp"` via the fold, and `"i'm"` finds `"i'm"`
/// (U+2019 right single quotation mark) via the lookalike fold.
fn normalize_variants(s: &str) -> SmallVec<[SmolStr; 2]> {
    // Both folds only change non-ASCII characters, so ASCII input (the common
    // case) can skip them.
    let folded = if s.is_ascii() {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(fold_diacritics(&fold_lookalikes(s)))
    };

    let stripped: String = folded
        .chars()
        .filter(|c| !c.is_ascii_punctuation())
        .flat_map(|c| c.to_lowercase())
        .collect();

    let spaced_raw: String = folded
        .chars()
        .map(|c| if c.is_ascii_punctuation() { ' ' } else { c })
        .flat_map(|c| c.to_lowercase())
        .collect();
    let mut spaced = String::with_capacity(spaced_raw.len());
    for word in spaced_raw.split_whitespace() {
        if !spaced.is_empty() {
            spaced.push(' ');
        }
        spaced.push_str(word);
    }

    let mut variants: SmallVec<[SmolStr; 2]> = SmallVec::new();
    variants.push(SmolStr::new(&stripped));
    if spaced != stripped {
        variants.push(SmolStr::new(&spaced));
    }
    variants
}

#[cfg(test)]
mod tests {
    use blackbird_state::RawLibrary;

    use super::*;
    use crate::test_support::{self, raw_library};

    fn track(id: &str, album_id: &str) -> Track {
        Track {
            album_id: Some(AlbumId(album_id.into())),
            ..test_support::track(id)
        }
    }

    /// Builds the output of a fetch of the given albums, each an album ID and
    /// the IDs of its tracks.
    fn fetched(albums: &[(&str, &[&str])]) -> BuiltLibrary {
        raw_library(albums).build()
    }

    fn library_of(raw: RawLibrary) -> Library {
        let mut library = Library::default();
        library.replace(raw.build(), None);
        library
    }

    fn tid(id: &str) -> TrackId {
        TrackId(id.into())
    }

    /// `rebuild_word_index` normalizes a track's artist, album, and title
    /// separately; this checks that it yields the same words as normalizing
    /// them joined together.
    #[test]
    fn index_words_of_parts_match_index_words_of_whole() {
        let cases = [
            ("AC/DC", "Back in Black", "Hells Bells"),
            ("Röyksopp", "Melody A.M.", "Eple"),
            ("Sigur Rós", "( )", "Untitled #1"),
            ("Mötley Crüe", "Dr. Feelgood", "Kickstart My Heart"),
            (
                "The Beatles",
                "Sgt. Pepper's Lonely Hearts Club Band",
                "A Day in the Life",
            ),
            (
                "Guns N\u{2019} Roses",
                "Use Your Illusion I",
                "Don\u{2019}t Cry",
            ),
            (
                "\u{FF21}\u{FF23}/\u{FF24}\u{FF23}",
                "rock\u{2013}n\u{2013}roll",
                "one\u{2026}two",
            ),
            ("Café\u{00A0}Tacvba", "Re", "La Ingrata"),
            ("坂本龍一", "音楽図鑑", "Tibetan Dance"),
            ("  spaced   out  ", "-dash-", "...dots..."),
        ];
        for (artist, album, title) in cases {
            let whole: BTreeSet<SmolStr> = index_words(&format!("{artist} {album} {title}"))
                .into_iter()
                .collect();
            let parts: BTreeSet<SmolStr> = [artist, album, title]
                .into_iter()
                .flat_map(index_words)
                .collect();
            assert_eq!(parts, whole, "for {artist:?} / {album:?} / {title:?}");
        }
    }

    /// Every change a frontend shows moves the generation on, so a frontend
    /// can tell that what it built from the library is out of date.
    #[test]
    fn changes_move_the_generation_on() {
        let mut library = Library::default();
        library.replace(fetched(&[("a1", &["t1"]), ("a2", &["t2"])]), None);
        let mut seen = vec![library.generation()];
        let mut assert_moved = |library: &Library, change: &str| {
            assert!(!seen.contains(&library.generation()), "{change}");
            seen.push(library.generation());
        };

        library.set_track_starred(&tid("t1"), true);
        assert_moved(&library, "starring a track");
        library.apply_album_starred(&AlbumId("a1".into()), true);
        assert_moved(&library, "starring an album");
        library.set_sort_order(SortOrder::NewestFirst);
        assert_moved(&library, "resorting");
        library.apply_play_counts(PlayCountRead::next(), [(tid("t2"), Some(1))], None);
        assert_moved(&library, "updating a track");
        library.set_loaded(true);
        assert_moved(&library, "finishing loading");

        // Reading doesn't.
        let generation = library.generation();
        let _ = library.search("track");
        assert_eq!(library.generation(), generation);
    }

    #[test]
    fn search_finds_tracks_by_artist_album_and_title() {
        let mut library = Library::default();
        let mut output = fetched(&[("a1", &["t1"]), ("a2", &["t2"])]);
        output.track_map.get_mut(&tid("t2")).unwrap().artist = Some("Röyksopp".into());
        library.replace(output, None);

        assert_eq!(library.search("royksopp"), vec![tid("t2")]);
        assert_eq!(library.search("album a1"), vec![tid("t1")]);
        assert_eq!(library.search("track t2"), vec![tid("t2")]);
        // Album artist, used for tracks without their own artist.
        assert_eq!(library.search("artist"), vec![tid("t1")]);
    }

    #[test]
    fn groups_are_ordered_for_each_sort_order() {
        // (album id, album, artist, year, created, play count of its one track)
        let specs = [
            ("g1", "a", "beta", Some(2001), "2024-03", Some(10)),
            ("g2", "y", "Alpha", Some(1999), "2024-01", Some(20)),
            ("g3", "a", "alpha", None, "2024-02", None),
            ("g4", "b", "Alpha", Some(1999), "2024-04", Some(5)),
        ];
        let mut raw = RawLibrary::default();
        for (id, name, artist, year, created, play_count) in specs {
            let album = Album {
                name: name.into(),
                artist: artist.into(),
                year,
                created: created.into(),
                ..test_support::album(id)
            };
            let track = Track {
                play_count,
                ..track(&format!("t-{id}"), id)
            };
            raw.albums.insert(album.id.clone(), album);
            raw.tracks.insert(track.id.clone(), track);
        }
        let mut library = library_of(raw);
        let order = |library: &Library| -> Vec<String> {
            library
                .groups
                .iter()
                .map(|g| g.album_id.to_string())
                .collect()
        };

        // Artist (case-insensitive), then year ascending with no year last, then album.
        assert_eq!(order(&library), ["g4", "g2", "g3", "g1"]);
        // Year descending with no year last, then artist, then album.
        library.set_sort_order(SortOrder::NewestFirst);
        assert_eq!(order(&library), ["g1", "g4", "g2", "g3"]);
        // Most recently created first.
        library.set_sort_order(SortOrder::RecentlyAdded);
        assert_eq!(order(&library), ["g4", "g1", "g3", "g2"]);
        // Highest average play count first, unplayed last.
        library.set_sort_order(SortOrder::MostPlayed);
        assert_eq!(order(&library), ["g2", "g1", "g4", "g3"]);

        // The derived structures follow the new order.
        let expected_track_ids: Vec<TrackId> = ["g2", "g1", "g4", "g3"]
            .map(|id| tid(&format!("t-{id}")))
            .into();
        assert_eq!(library.track_ids, expected_track_ids);
        assert_eq!(library.group_index_of(&tid("t-g4")).unwrap(), 2);
        assert_eq!(library.album_to_group_index[&AlbumId("g1".into())], 1);
    }

    #[test]
    fn search_results_follow_the_current_sort_order() {
        let mut output = fetched(&[("a1", &["t1"]), ("a2", &["t2"]), ("a3", &["t3"])]);
        let mut albums = std::mem::take(&mut output.albums);
        for (id, created) in [("a1", "2024-01"), ("a2", "2024-03"), ("a3", "2024-02")] {
            albums.get_mut(&AlbumId(id.into())).unwrap().created = created.into();
        }
        output.albums = albums;
        let mut library = Library::default();
        library.replace(output, None);
        assert_eq!(
            library.search("track"),
            vec![tid("t1"), tid("t2"), tid("t3")]
        );

        library.set_sort_order(SortOrder::RecentlyAdded);
        assert_eq!(
            library.search("track"),
            vec![tid("t2"), tid("t3"), tid("t1")]
        );
        assert_eq!(library.group_index_of(&tid("t1")), Some(2));
        assert_eq!(library.track_ids, vec![tid("t2"), tid("t3"), tid("t1")]);
    }

    /// A refreshed library takes the order of the library it replaces,
    /// which may have changed while it was built.
    #[test]
    fn carrying_over_takes_the_previous_sort_order() {
        let mut output = fetched(&[("a1", &["t1"]), ("a2", &["t2"]), ("a3", &["t3"])]);
        for (id, created) in [("a1", "2024-01"), ("a2", "2024-03"), ("a3", "2024-02")] {
            output.albums.get_mut(&AlbumId(id.into())).unwrap().created = created.into();
        }
        let previous = Library::new(SortOrder::RecentlyAdded);
        let mut library = Library::new(SortOrder::Alphabetical);
        library.populate(output);

        library.carry_over_from(&previous, None);

        assert_eq!(library.sort_order(), SortOrder::RecentlyAdded);
        assert_eq!(library.track_ids, vec![tid("t2"), tid("t3"), tid("t1")]);
    }

    #[test]
    fn replace_keeps_local_edits_made_during_the_refresh() {
        let mut library = Library::default();
        library.replace(fetched(&[("a1", &["t1"]), ("a2", &["t2"])]), None);

        library.begin_refresh();
        library.set_track_starred(&tid("t1"), true);
        library.apply_play_counts(PlayCountRead::next(), [(tid("t2"), Some(5))], None);
        library.set_album_starred(&AlbumId("a2".into()), true);

        // The refresh read the server before the edits landed.
        library.replace(fetched(&[("a1", &["t1"]), ("a2", &["t2"])]), None);

        assert!(library.track_map[&tid("t1")].starred);
        assert_eq!(library.track_map[&tid("t2")].play_count, Some(5));
        assert!(library.albums[&AlbumId("a2".into())].starred);
        let group = &library.groups[library.album_to_group_index[&AlbumId("a2".into())]];
        assert!(group.starred);
    }

    #[test]
    fn play_count_refresh_accepts_newer_server_values_without_overwriting_local_stars() {
        let mut library = Library::new(SortOrder::MostPlayed);
        library.replace(fetched(&[("a1", &["t1"]), ("a2", &["t2"])]), None);
        library.set_track_starred(&tid("t2"), true);

        let slow_poll = PlayCountRead::next();
        let fresh_read = PlayCountRead::next();
        library.apply_play_counts(fresh_read, [(tid("t2"), Some(5))], None);
        assert_eq!(library.track_ids, vec![tid("t2"), tid("t1")]);
        let generation = library.generation();
        library.apply_play_counts(slow_poll, [(tid("t2"), Some(1))], None);
        assert_eq!(library.generation(), generation);
        assert_eq!(library.track(&tid("t2")).unwrap().play_count, Some(5));

        library.apply_play_counts(PlayCountRead::next(), [(tid("t2"), Some(0))], None);
        assert_eq!(library.track_ids, vec![tid("t1"), tid("t2")]);
        let track = library.track(&tid("t2")).unwrap();
        assert_eq!(track.play_count, Some(0));
        assert!(track.starred);
    }

    #[test]
    fn conflicting_track_read_keeps_the_album_baseline_for_the_next_poll() {
        let mut library = Library::default();
        library.replace(fetched(&[("a1", &["t1", "t2"])]), None);
        let album = AlbumId("a1".into());
        let baseline = library.album_play_stats();
        let newer_stats = AlbumPlayStats {
            play_count: Some(5),
            ..Default::default()
        };
        let counts = || [(tid("t1"), Some(3)), (tid("t2"), Some(2))];
        let stats = || Some(BTreeMap::from([(album.clone(), newer_stats.clone())]));

        let poll = PlayCountRead::next();
        library.apply_play_counts(PlayCountRead::next(), [(tid("t1"), Some(1))], None);
        library.apply_play_counts(poll, counts(), stats());

        assert_eq!(library.track(&tid("t1")).unwrap().play_count, Some(1));
        assert_eq!(library.track(&tid("t2")).unwrap().play_count, Some(2));
        assert_eq!(library.album_play_stats(), baseline);

        library.apply_play_counts(PlayCountRead::next(), counts(), stats());
        assert_eq!(library.track(&tid("t1")).unwrap().play_count, Some(3));
        assert_eq!(library.album_play_stats()[&album], newer_stats);
    }

    #[test]
    fn replace_takes_fresh_play_counts_for_tracks_only_starred_during_the_refresh() {
        let mut library = Library::default();
        library.replace(fetched(&[("a1", &["t1"])]), None);

        library.begin_refresh();
        library.set_track_starred(&tid("t1"), true);
        let mut refreshed = fetched(&[("a1", &["t1"])]);
        refreshed.track_map.get_mut(&tid("t1")).unwrap().play_count = Some(42);
        library.replace(refreshed, None);

        let track = &library.track_map[&tid("t1")];
        assert!(track.starred);
        assert_eq!(track.play_count, Some(42));
    }

    #[test]
    fn replace_takes_server_values_for_edits_before_the_refresh() {
        let mut library = Library::default();
        library.replace(fetched(&[("a1", &["t1"])]), None);
        library.set_track_starred(&tid("t1"), true);

        // The edit predates this refresh, so the server's value wins (e.g. the
        // track was unstarred from another client since).
        library.begin_refresh();
        library.replace(fetched(&[("a1", &["t1"])]), None);

        assert!(!library.track_map[&tid("t1")].starred);
    }

    #[test]
    fn replace_keeps_the_playing_track_available_after_removal() {
        let mut library = Library::default();
        library.replace(fetched(&[("a1", &["t1"]), ("a2", &["t2"])]), None);

        library.begin_refresh();
        library.replace(fetched(&[("a1", &["t1"])]), Some(&tid("t2")));

        // Still resolvable for the now-playing display...
        assert!(library.track_map.contains_key(&tid("t2")));
        assert!(library.albums.contains_key(&AlbumId("a2".into())));
        // ...but no longer part of the library.
        assert_eq!(library.track_ids, vec![tid("t1")]);
        assert!(library.group_index_of(&tid("t2")).is_none());
    }

    #[test]
    fn replace_drops_removed_tracks_that_are_not_playing() {
        let mut library = Library::default();
        library.replace(fetched(&[("a1", &["t1"]), ("a2", &["t2"])]), None);
        assert_eq!(library.search("track"), vec![tid("t1"), tid("t2")]);

        library.begin_refresh();
        library.replace(fetched(&[("a1", &["t1"])]), Some(&tid("t1")));

        assert!(!library.track_map.contains_key(&tid("t2")));
        // Cached search results from the old library are discarded.
        assert_eq!(library.search("track"), vec![tid("t1")]);
    }

    fn variants(s: &str) -> Vec<String> {
        normalize_variants(s)
            .into_iter()
            .map(|v| v.to_string())
            .collect()
    }

    #[test]
    fn normalize_variants_collapses_when_equal() {
        assert_eq!(variants("Hello World"), vec!["hello world"]);
        assert_eq!(variants("Mr. Invisible"), vec!["mr invisible"]);
    }

    #[test]
    fn normalize_variants_handles_runs_of_punctuation() {
        // Multiple punctuation chars collapse to a single space in the spaced
        // form, matching how a user would type the query.
        assert_eq!(
            variants("J.R.R. Tolkien"),
            vec!["jrr tolkien", "j r r tolkien"]
        );
    }

    /// A single track specification for test fixtures: `(track_id, title, artist, album_id, album_name)`.
    type TrackSpec = (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    );

    fn build_library(specs: &[TrackSpec]) -> Library {
        let mut raw = RawLibrary::default();
        for (track_id, title, artist, album_id, album_name) in specs {
            let album = Album {
                name: (*album_name).into(),
                artist: (*artist).into(),
                ..test_support::album(album_id)
            };
            let track = Track {
                title: (*title).into(),
                artist: Some((*artist).into()),
                ..track(track_id, album_id)
            };
            raw.albums.entry(album.id.clone()).or_insert(album);
            raw.tracks.insert(track.id.clone(), track);
        }
        library_of(raw)
    }

    fn search_ids(library: &Library, query: &str) -> Vec<String> {
        library
            .search(query)
            .into_iter()
            .map(|id| id.0.to_string())
            .collect()
    }

    #[test]
    fn search_finds_track_with_punctuation_in_title() {
        let lib = build_library(&[
            ("t1", "Mr. Invisible", "Some Artist", "a1", "Album One"),
            ("t2", "Something Else", "Other Artist", "a2", "Album Two"),
        ]);

        assert_eq!(search_ids(&lib, "mr invisible"), vec!["t1"]);
        // Punctuation in the query itself is also normalized.
        assert_eq!(search_ids(&lib, "Mr. Invisible"), vec!["t1"]);
    }

    #[test]
    fn search_matches_both_intra_word_forms() {
        let lib = build_library(&[
            ("t1", "Thunderstruck", "AC/DC", "a1", "The Razors Edge"),
            ("t2", "Starlight", "Muse", "a2", "Black Holes"),
        ]);

        assert_eq!(search_ids(&lib, "acdc"), vec!["t1"]);
        assert_eq!(search_ids(&lib, "ac dc"), vec!["t1"]);
        assert_eq!(search_ids(&lib, "AC/DC"), vec!["t1"]);
    }

    #[test]
    fn search_intersects_tokens_regardless_of_order() {
        let lib = build_library(&[
            ("t1", "Invisible Touch", "Genesis", "a1", "Invisible Touch"),
            ("t2", "Mr. Invisible", "Genesis", "a1", "Invisible Touch"),
            (
                "t3",
                "Land of Confusion",
                "Genesis",
                "a1",
                "Invisible Touch",
            ),
        ]);

        // All three tracks are on the "Invisible Touch" album, so all three
        // index the word "invisible". Adding "mr" narrows to t2 only, and
        // order of the query tokens should not matter.
        let forward = search_ids(&lib, "mr invisible");
        let reverse = search_ids(&lib, "invisible mr");
        assert_eq!(forward, vec!["t2"]);
        assert_eq!(forward, reverse);
    }

    #[test]
    fn search_uses_prefix_matching_per_token() {
        let lib = build_library(&[
            ("t1", "Invisible Touch", "Genesis", "a1", "Invisible Touch"),
            ("t2", "Mr. Invisible", "Genesis", "a1", "Invisible Touch"),
        ]);

        let mut got = search_ids(&lib, "invis");
        got.sort();
        assert_eq!(got, vec!["t1", "t2"]);
        assert!(search_ids(&lib, "sible").is_empty());
    }

    #[test]
    fn search_folds_diacritics_both_sides() {
        let lib = build_library(&[
            ("t1", "Eple", "Röyksopp", "a1", "Melody A.M."),
            ("t2", "Starálfur", "Sigur Rós", "a2", "Takk..."),
        ]);

        assert_eq!(search_ids(&lib, "royksopp"), vec!["t1"]);
        assert_eq!(search_ids(&lib, "Röyksopp"), vec!["t1"]);
        assert_eq!(search_ids(&lib, "sigur ros"), vec!["t2"]);
        assert_eq!(search_ids(&lib, "staralfur"), vec!["t2"]);
    }

    #[test]
    fn search_folds_unicode_lookalikes() {
        let lib = build_library(&[
            ("t1", "i\u{2019}m the president", "Artist", "a1", "Album"),
            (
                "t2",
                "rock\u{2014}n\u{2014}roll",
                "Band",
                "a2",
                "Lookalikes",
            ),
            ("t3", "pop\u{2013}up", "Band", "a2", "Lookalikes"),
            ("t4", "\u{201C}quoted\u{201D}", "Band", "a2", "Lookalikes"),
            ("t5", "one\u{2026}two", "Band", "a2", "Lookalikes"),
            (
                "t6",
                "\u{FF21}\u{FF22}\u{FF22}\u{FF21}",
                "Band",
                "a2",
                "Lookalikes",
            ),
        ]);

        assert_eq!(search_ids(&lib, "i'm the president"), vec!["t1"]);
        assert_eq!(search_ids(&lib, "i\u{2019}m the president"), vec!["t1"]);
        assert_eq!(search_ids(&lib, "rock-n-roll"), vec!["t2"]);
        assert_eq!(search_ids(&lib, "rock\u{2014}n\u{2014}roll"), vec!["t2"]);
        assert_eq!(search_ids(&lib, "pop-up"), vec!["t3"]);
        assert_eq!(search_ids(&lib, "quoted"), vec!["t4"]);
        assert_eq!(search_ids(&lib, "two"), vec!["t5"]);
        assert_eq!(search_ids(&lib, "onetwo"), vec!["t5"]);
        assert_eq!(search_ids(&lib, "abba"), vec!["t6"]);
    }
}

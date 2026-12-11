//! The cover art byte cache.
//!
//! The cache is demand-driven. Each draw, the frontend starts a new demand
//! frame with [`CoverArtCache::begin_frame`] and declares the art it wants
//! via [`CoverArtCache::get`], which is a pure read plus a demand record.
//! Once per tick, [`CoverArtCache::update`] reconciles the cache against
//! the accumulated demand: it fetches demanded art that is missing, keeps
//! demanded art alive, and evicts art whose demand has lapsed. Between
//! draws the last frame's demand stays in effect, so a lazily redrawing
//! frontend keeps its visible art alive without further bookkeeping.
//!
//! Each cache entry holds up to three resolution tiers (low, library, full)
//! that load on demand and degrade when no longer demanded.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    error::Error,
    fmt::{self, Display, Formatter},
    fs,
    io::{self, Cursor},
    path::{Path, PathBuf},
    sync::{Arc, mpsc::Receiver},
    time::{Duration, Instant},
};

use blackbird_core::{CoverArt, Logic, blackbird_state::CoverArtId};
use image::{
    ImageFormat,
    imageops::{self, FilterType},
    load_from_memory,
};

use crate::thread_pool::ThreadPool;

const LOW_RES_CACHE_SIZE: u32 = 16;

/// How long a resolution's first failed fetch waits before it is retried.
/// Each further consecutive failure doubles the wait, up to
/// [`FETCH_RETRY_MAX_DELAY`].
const FETCH_RETRY_INITIAL_DELAY: Duration = Duration::from_secs(30);

/// The longest a failed fetch waits before it is retried.
const FETCH_RETRY_MAX_DELAY: Duration = Duration::from_secs(10 * 60);

/// How the cache trades memory and server requests for responsiveness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tunables {
    /// The most entries kept in memory.
    pub max_cache_size: usize,
    /// How long an entry can go undemanded before it may be evicted.
    pub cache_entry_timeout: Duration,
    /// How long a library or full-resolution slot can go undemanded before
    /// being dropped.
    pub resolution_stale_timeout: Duration,
    /// How long an id must have been demanded before a library-res fetch is
    /// issued, debouncing fetch storms while scrolling quickly.
    pub load_debounce: Duration,
}

impl Tunables {
    /// Keeps up to `max_cache_size` entries, each for `cache_entry_timeout`
    /// after it was last demanded, with the default slot timeout and fetch
    /// debounce.
    pub const fn new(max_cache_size: usize, cache_entry_timeout: Duration) -> Self {
        Self {
            max_cache_size,
            cache_entry_timeout,
            resolution_stale_timeout: Duration::from_secs(30),
            load_debounce: Duration::from_millis(100),
        }
    }
}

/// The disk-cache directory couldn't be created.
#[derive(Debug)]
pub struct CacheDirError {
    pub path: PathBuf,
    pub source: io::Error,
}

impl Display for CacheDirError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "create the cover art cache directory {}: {}",
            self.path.display(),
            self.source
        )
    }
}

impl Error for CacheDirError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

/// A directory for the cache's on-disk thumbnails that has been created,
/// which only [`create_disk_cache_dir`] produces.
#[derive(Debug, Clone)]
pub struct DiskCacheDir(PathBuf);

impl DiskCacheDir {
    /// The on-disk path for an id's low-res thumbnail, with the id sanitized
    /// into a valid filename.
    pub fn thumbnail_path(&self, cover_art_id: &CoverArtId) -> PathBuf {
        let safe_filename = cover_art_id
            .0
            .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
        self.0.join(format!("{safe_filename}.png"))
    }

    /// Reads an id's thumbnail. A missing thumbnail is a cache miss; any
    /// other failure to read it is logged and also treated as a miss.
    fn load_thumbnail(&self, cover_art_id: &CoverArtId) -> Option<Arc<[u8]>> {
        let path = self.thumbnail_path(cover_art_id);
        match fs::read(&path) {
            Ok(data) => {
                tracing::debug!("Loaded low-res cover art for {cover_art_id} from disk cache");
                Some(data.into())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "failed to read the disk-cached cover art for {cover_art_id}"
                );
                None
            }
        }
    }
}

/// Creates `path` (normally [`blackbird_shared::paths::album_art_cache_dir`])
/// for the cache's on-disk thumbnails.
pub fn create_disk_cache_dir(path: PathBuf) -> Result<DiskCacheDir, CacheDirError> {
    match fs::create_dir_all(&path) {
        Ok(()) => Ok(DiskCacheDir(path)),
        Err(source) => Err(CacheDirError { path, source }),
    }
}

/// Resolution requested from the server for library-size art (thumbnails, BelowAlbum grids).
pub const LIBRARY_ART_SIZE: usize = 128;

/// Maximum number of full-resolution images kept in memory (overlays).
pub const FULL_RES_MAX_CACHE_SIZE: usize = 5;

/// Resolution tiers for cover art, ordered from lowest to highest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Resolution {
    /// 16px — disk cache, always kept while entry exists.
    Low = 0,
    /// 128px — on-demand for rendered albums.
    Library = 1,
    /// Full resolution — on-demand for overlay viewing.
    Full = 2,
}

/// A resolution tier that is fetched from the server. The low tier is never
/// fetched; it comes from the disk cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchedResolution {
    Library,
    Full,
}

impl FetchedResolution {
    fn resolution(self) -> Resolution {
        match self {
            Self::Library => Resolution::Library,
            Self::Full => Resolution::Full,
        }
    }

    /// The edge length to request from the server, or `None` for full
    /// resolution.
    fn request_size(self) -> Option<usize> {
        match self {
            Self::Library => Some(LIBRARY_ART_SIZE),
            Self::Full => None,
        }
    }

    /// The inverse of [`Self::request_size`]: the tier a response for
    /// `size` belongs to, or `None` for a size this cache never requests.
    fn from_request_size(size: Option<usize>) -> Option<Self> {
        match size {
            None => Some(Self::Full),
            Some(LIBRARY_ART_SIZE) => Some(Self::Library),
            Some(_) => None,
        }
    }
}

/// Frontends implement this to keep their own data alongside the raw cover
/// art bytes (for example, the image dimensions). Called when image data first
/// arrives at a resolution.
pub trait ClientData: Clone {
    /// Create client data from raw image bytes at a given resolution.
    fn from_image_data(data: &Arc<[u8]>, cover_art_id: &CoverArtId, resolution: Resolution)
    -> Self;

    /// Called during resolution upgrades to carry relevant state from the
    /// previous (lower) resolution's client data into the new one.
    fn carry_over(&mut self, _previous: &Self) {}
}

/// The cache's window onto the application: how to fetch art from the
/// server, and which art the play queue is about to need. Abstracted from
/// [`Logic`] so the cache's reconciliation policy is unit-testable.
pub trait CoverArtSource {
    /// Request cover art from the server; the response arrives on the
    /// channel passed to [`CoverArtCache::new`]. `size` is the requested
    /// edge length in pixels, or `None` for full resolution.
    fn request_cover_art(&self, cover_art_id: &CoverArtId, size: Option<usize>);

    /// The cover art id for the album containing the next queued track.
    /// Demanded at library resolution and `NextTrack` priority every update
    /// so that track transitions don't flash placeholder art.
    fn next_track_cover_art_id(&self) -> Option<CoverArtId>;

    /// Cover art ids for the albums surrounding the next track's album.
    /// Demanded at library resolution and `Nearby` priority every update.
    fn next_track_surrounding_cover_art_ids(&self) -> Vec<CoverArtId>;
}

impl CoverArtSource for Logic {
    fn request_cover_art(&self, cover_art_id: &CoverArtId, size: Option<usize>) {
        Logic::request_cover_art(self, cover_art_id, size);
    }

    fn next_track_cover_art_id(&self) -> Option<CoverArtId> {
        self.get_next_track_cover_art_id()
    }

    fn next_track_surrounding_cover_art_ids(&self) -> Vec<CoverArtId> {
        self.get_next_track_surrounding_cover_art_ids()
    }
}

/// Cached cover art at one resolution tier: the encoded image bytes and the
/// frontend's data for them.
#[derive(Debug)]
pub struct CachedArt<'a, T> {
    /// The resolution tier the art came from.
    pub resolution: Resolution,
    /// The encoded image bytes, as received from the server or disk cache.
    pub bytes: &'a Arc<[u8]>,
    /// The frontend's data for these bytes.
    pub client_data: &'a T,
}

impl<T> Clone for CachedArt<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for CachedArt<'_, T> {}

/// Result of an `update()` call.
pub struct UpdateResult {
    /// IDs of entries that were fully evicted from the cache.
    pub evicted: Vec<CoverArtId>,
    /// IDs and resolutions of newly populated image data slots.
    pub upgraded: Vec<(CoverArtId, Resolution)>,
}

/// Priority levels for demanded art, from lowest to highest. Undemanded
/// entries rank below every priority for size-based eviction, and entries
/// demanded at `Visible` are never size-evicted. All entries are evicted
/// once their demand has lapsed for the configured timeout, regardless of
/// the priority they were last demanded at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CachePriority {
    /// Art near what is displayed or queued: albums about a page outside
    /// the viewport, or albums around the next queued track's album. Kept
    /// warm so scrolling and track transitions don't flash placeholder art.
    Nearby,
    /// Art for the album containing the next queued track.
    NextTrack,
    /// Art that is currently displayed.
    Visible,
}

/// The set of resolutions demanded for one id within a frame, indexed by
/// [`Resolution`] discriminant.
#[derive(Debug, Default, Clone, Copy)]
struct DemandedResolutions([bool; 3]);

impl DemandedResolutions {
    fn insert(&mut self, resolution: Resolution) {
        self.0[resolution as usize] = true;
    }

    fn contains(&self, resolution: Resolution) -> bool {
        self.0[resolution as usize]
    }

    fn max(&self) -> Option<Resolution> {
        [Resolution::Full, Resolution::Library, Resolution::Low]
            .into_iter()
            .find(|resolution| self.contains(*resolution))
    }
}

/// One id's accumulated demand: which resolutions are wanted, at what
/// priority.
#[derive(Debug, Clone, Copy)]
struct Demand {
    resolutions: DemandedResolutions,
    priority: CachePriority,
}

/// Merges a demand for `id` at `resolution` and `priority` into `demands`,
/// keeping the highest priority the id has been demanded at.
fn add_demand(
    demands: &mut HashMap<CoverArtId, Demand>,
    id: CoverArtId,
    resolution: Resolution,
    priority: CachePriority,
) {
    let demand = demands.entry(id).or_insert(Demand {
        resolutions: DemandedResolutions::default(),
        priority,
    });
    demand.resolutions.insert(resolution);
    demand.priority = demand.priority.max(priority);
}

struct ImageData<T> {
    data: Arc<[u8]>,
    client_data: T,
    /// The most recent update at which this slot was covered by a demand.
    /// A demand at resolution R covers every loaded slot at or below R,
    /// since the lower slots serve as fallbacks while R loads.
    last_demanded: Instant,
}

/// The wait before a resolution whose fetches have failed is fetched again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FetchBackoff {
    /// The number of consecutive failed fetches.
    failures: u32,
    /// The earliest time the fetch may be issued again.
    retry_after: Instant,
}

impl FetchBackoff {
    /// The backoff after a fetch fails at `now`, following `previous`, the
    /// backoff from the failures before it, if any.
    fn after_failure(previous: Option<Self>, now: Instant) -> Self {
        let failures = previous.map_or(1, |previous| previous.failures.saturating_add(1));
        Self {
            failures,
            retry_after: now + retry_delay(failures),
        }
    }
}

/// The wait before retrying after `failures` consecutive failed fetches:
/// [`FETCH_RETRY_INITIAL_DELAY`], doubled for each failure after the first,
/// capped at [`FETCH_RETRY_MAX_DELAY`].
fn retry_delay(failures: u32) -> Duration {
    let factor = 1u32
        .checked_shl(failures.saturating_sub(1))
        .unwrap_or(u32::MAX);
    FETCH_RETRY_INITIAL_DELAY
        .saturating_mul(factor)
        .min(FETCH_RETRY_MAX_DELAY)
}

struct CacheEntry<T> {
    low_res: Option<ImageData<T>>,
    library_res: Option<ImageData<T>>,
    full_res: Option<ImageData<T>>,
    /// Resolutions currently being loaded from the network.
    loading: HashSet<Resolution>,
    /// Resolutions whose most recent fetch failed, with when each may be
    /// fetched again. Cleared for a resolution once its fetch succeeds.
    backoff: HashMap<Resolution, FetchBackoff>,
    /// When this id first entered the demand set (or was created for the
    /// prefetcher). Library-res fetches are debounced against this so that
    /// scrolling quickly past an album doesn't fetch its art.
    first_demanded: Instant,
    /// The most recent update at which this id was demanded. Entries are
    /// evicted once this lapses beyond the configured timeout.
    last_demanded: Instant,
}

impl<T> CacheEntry<T> {
    fn new(now: Instant) -> Self {
        Self {
            low_res: None,
            library_res: None,
            full_res: None,
            loading: HashSet::new(),
            backoff: HashMap::new(),
            first_demanded: now,
            last_demanded: now,
        }
    }

    /// Returns the best available art up to (and including) the requested
    /// resolution.
    fn best_up_to(&self, resolution: Resolution) -> Option<CachedArt<'_, T>> {
        [Resolution::Full, Resolution::Library, Resolution::Low]
            .into_iter()
            .filter(|tier| *tier <= resolution)
            .find_map(|tier| {
                self.slot(tier).as_ref().map(|slot| CachedArt {
                    resolution: tier,
                    bytes: &slot.data,
                    client_data: &slot.client_data,
                })
            })
    }

    /// Returns a mutable reference to the slot for a given resolution.
    fn slot_mut(&mut self, resolution: Resolution) -> &mut Option<ImageData<T>> {
        match resolution {
            Resolution::Low => &mut self.low_res,
            Resolution::Library => &mut self.library_res,
            Resolution::Full => &mut self.full_res,
        }
    }

    /// Returns a reference to the slot for a given resolution.
    fn slot(&self, resolution: Resolution) -> &Option<ImageData<T>> {
        match resolution {
            Resolution::Low => &self.low_res,
            Resolution::Library => &self.library_res,
            Resolution::Full => &self.full_res,
        }
    }

    /// Requests `fetched` from `source` for this entry's `id`, unless it is
    /// already loaded or loading, or a failed fetch of it is still backing
    /// off at `now`.
    fn request_if_missing(
        &mut self,
        source: &impl CoverArtSource,
        id: &CoverArtId,
        fetched: FetchedResolution,
        now: Instant,
    ) {
        let resolution = fetched.resolution();
        let backing_off = self
            .backoff
            .get(&resolution)
            .is_some_and(|backoff| now < backoff.retry_after);
        if self.slot(resolution).is_some() || backing_off || !self.loading.insert(resolution) {
            return;
        }
        source.request_cover_art(id, fetched.request_size());
        tracing::debug!("Requesting {resolution:?} cover art for {id}");
    }
}

pub struct CoverArtCache<T: ClientData> {
    cover_art_loaded_rx: Receiver<CoverArt>,
    cache: HashMap<CoverArtId, CacheEntry<T>>,
    /// The directory of the on-disk thumbnails, or `None` when it couldn't
    /// be created, which leaves the art cached in memory only.
    cache_dir: Option<DiskCacheDir>,
    tunables: Tunables,
    /// The art demanded by the frontend's most recent frame, rebuilt by `get`
    /// calls after each `begin_frame`. Persists between frames, so a lazily
    /// redrawing frontend's visible art stays demanded while it isn't drawing.
    frame_demand: HashMap<CoverArtId, Demand>,
    prefetcher: BackgroundPrefetcher,
    /// Runs the disk-cache writes, so bursts of incoming art don't block the
    /// update or spawn a thread per write. Shared with the frontend's own
    /// background work.
    pool: ThreadPool,
    /// Ids whose disk-cache write has been issued this session. A write is
    /// issued at most once per id, so that two responses for the same id
    /// (e.g. library and full resolution) can't write the same file from two
    /// workers at once.
    disk_writes_issued: HashSet<CoverArtId>,
}

impl<T: ClientData> CoverArtCache<T> {
    /// Creates a cache that keeps its on-disk thumbnails in `cache_dir` and
    /// writes them from `pool`. Without a directory, art is cached in memory
    /// only.
    pub fn new(
        cover_art_loaded_rx: Receiver<CoverArt>,
        cache_dir: Option<DiskCacheDir>,
        tunables: Tunables,
        pool: ThreadPool,
    ) -> Self {
        Self {
            cover_art_loaded_rx,
            cache: HashMap::new(),
            cache_dir,
            tunables,
            frame_demand: HashMap::new(),
            prefetcher: BackgroundPrefetcher::new(),
            pool,
            disk_writes_issued: HashSet::new(),
        }
    }

    /// Start a new demand frame, clearing the previous frame's demand. Call
    /// at the start of each draw; the draw's `get` calls then rebuild the
    /// demand set from what is actually displayed.
    pub fn begin_frame(&mut self) {
        self.frame_demand.clear();
    }

    /// Forgets every cached entry, the responses that have arrived but not
    /// been processed, and the background prefetch queue, for when the
    /// server changes and the same ids may name different art. The current
    /// frame's demand is kept, so the next update refetches what is on
    /// screen, and the disk cache is left alone.
    ///
    /// A fetch still in flight from before the call can deliver its response
    /// after an entry for its id has been recreated, and is then accepted.
    pub fn clear(&mut self) {
        self.cache.clear();
        self.cover_art_loaded_rx.try_iter().for_each(drop);
        self.prefetcher = BackgroundPrefetcher::new();
    }

    /// Record demand for an id at a resolution and priority without
    /// reading. Used for art that should be kept warm but is not rendered
    /// this frame, such as albums just outside the viewport. Entry
    /// creation, fetching, and eviction all happen in
    /// [`update`](Self::update), reconciled against the demand accumulated
    /// here.
    pub fn demand(
        &mut self,
        id: Option<&CoverArtId>,
        resolution: Resolution,
        priority: CachePriority,
    ) {
        if let Some(id) = id {
            add_demand(&mut self.frame_demand, id.clone(), resolution, priority);
        }
    }

    /// Record demand for an id at a resolution and priority, and return the
    /// best already-loaded art at or below that resolution. A pure read plus
    /// a demand record — see [`demand`](Self::demand). Returns `None` when no
    /// image data is loaded yet.
    pub fn get(
        &mut self,
        id: Option<&CoverArtId>,
        resolution: Resolution,
        priority: CachePriority,
    ) -> Option<CachedArt<'_, T>> {
        let cover_art_id = id?;
        self.demand(id, resolution, priority);
        self.best_up_to(cover_art_id, resolution)
    }

    /// Returns the best already-loaded art at or below `resolution` without
    /// recording any demand.
    pub fn best_up_to(&self, id: &CoverArtId, resolution: Resolution) -> Option<CachedArt<'_, T>> {
        self.cache.get(id)?.best_up_to(resolution)
    }

    /// Reconcile the cache against the current demand: process incoming
    /// cover art, create entries and issue fetches for demanded art that is
    /// missing, degrade resolution slots whose demand has lapsed, evict
    /// entries that are undemanded or over budget, and advance the
    /// background prefetcher. Returns evicted entry IDs and newly populated
    /// resolution slots.
    pub fn update(&mut self, source: &impl CoverArtSource) -> UpdateResult {
        self.update_at(source, Instant::now())
    }

    /// [`update`](Self::update), taking `now` as the current time, against
    /// which every timeout and debounce is measured. `now` must not go
    /// backwards between calls.
    pub fn update_at(&mut self, source: &impl CoverArtSource, now: Instant) -> UpdateResult {
        let mut upgraded = Vec::new();

        // Process incoming cover art into resolution slots.
        for incoming in self.cover_art_loaded_rx.try_iter() {
            let CoverArt {
                cover_art_id,
                cover_art,
                requested_size,
            } = incoming;
            let Some(entry) = self.cache.get_mut(&cover_art_id) else {
                tracing::debug!(
                    "Cache entry for {cover_art_id} not found when receiving cover art"
                );
                continue;
            };

            let Some(fetched) = FetchedResolution::from_request_size(requested_size) else {
                tracing::warn!(
                    "Ignoring cover art for {cover_art_id} at a size that was never requested: {requested_size:?}"
                );
                continue;
            };
            let resolution = fetched.resolution();
            entry.loading.remove(&resolution);

            // A failed fetch backs off before it is requested again, so that
            // demanded art isn't refetched on every update.
            let Some(cover_art) = cover_art else {
                let backoff =
                    FetchBackoff::after_failure(entry.backoff.get(&resolution).copied(), now);
                tracing::debug!(
                    "Fetching {resolution:?} cover art for {cover_art_id} failed {} time(s) in a row; retrying in {:?}",
                    backoff.failures,
                    backoff.retry_after.saturating_duration_since(now)
                );
                entry.backoff.insert(resolution, backoff);
                continue;
            };
            entry.backoff.remove(&resolution);

            let data: Arc<[u8]> = cover_art.into();
            let mut client_data = T::from_image_data(&data, &cover_art_id, resolution);

            // Carry over state from the next lower resolution if available.
            let lower = match resolution {
                Resolution::Full => entry.library_res.as_ref().or(entry.low_res.as_ref()),
                Resolution::Library => entry.low_res.as_ref(),
                Resolution::Low => None,
            };
            if let Some(lower_slot) = lower {
                client_data.carry_over(&lower_slot.client_data);
            }

            *entry.slot_mut(resolution) = Some(ImageData {
                data: Arc::clone(&data),
                client_data,
                last_demanded: now,
            });

            tracing::debug!("Loaded {resolution:?} cover art for {cover_art_id}");

            upgraded.push((cover_art_id.clone(), resolution));

            // Save a low-res version to disk cache for future use.
            let Some(cache_dir) = &self.cache_dir else {
                continue;
            };
            let cache_path = cache_dir.thumbnail_path(&cover_art_id);
            if !cache_path.exists() && self.disk_writes_issued.insert(cover_art_id) {
                self.pool.spawn(move || {
                    save_to_disk_cache(&cache_path, &data);
                });
            }
        }

        // Merge the frame demand with the queue demand: the next queued
        // track's album is demanded at `NextTrack` priority and its
        // surrounding albums at `Nearby`, all at library resolution, so
        // that track transitions don't flash placeholder art.
        let mut demand: HashMap<CoverArtId, Demand> = self
            .frame_demand
            .iter()
            .map(|(id, demand)| (id.clone(), *demand))
            .collect();
        if let Some(id) = source.next_track_cover_art_id() {
            add_demand(
                &mut demand,
                id,
                Resolution::Library,
                CachePriority::NextTrack,
            );
        }
        for id in source.next_track_surrounding_cover_art_ids() {
            add_demand(&mut demand, id, Resolution::Library, CachePriority::Nearby);
        }

        // Reconcile each demanded id: ensure an entry exists, refresh its
        // liveness, and issue fetches for demanded-but-missing resolutions.
        for (id, demand) in &demand {
            let entry = self
                .cache
                .entry(id.clone())
                .or_insert_with(|| CacheEntry::new(now));
            entry.last_demanded = now;

            // Load the disk-cached low-res thumbnail if the slot is empty.
            if entry.low_res.is_none()
                && let Some(cache_dir) = &self.cache_dir
                && let Some(low_res_data) = cache_dir.load_thumbnail(id)
            {
                let client_data = T::from_image_data(&low_res_data, id, Resolution::Low);
                entry.low_res = Some(ImageData {
                    data: low_res_data,
                    client_data,
                    last_demanded: now,
                });
                upgraded.push((id.clone(), Resolution::Low));
            }

            // A demand at resolution R covers every loaded slot at or below
            // R: the lower slots serve as fallbacks while R loads, and are
            // typically still displayed elsewhere.
            if let Some(max_resolution) = demand.resolutions.max() {
                for resolution in [Resolution::Library, Resolution::Full] {
                    if resolution <= max_resolution
                        && let Some(slot) = entry.slot_mut(resolution).as_mut()
                    {
                        slot.last_demanded = now;
                    }
                }
            }

            // Issue fetches for demanded-but-missing resolutions. Low is
            // disk-only. Library and full are independent — a full-res
            // demand does not imply a library fetch, because the low-res
            // fallback is sufficient while waiting and the extra request
            // would compete with other fetches.
            if demand.resolutions.contains(Resolution::Library)
                && now.saturating_duration_since(entry.first_demanded)
                    >= self.tunables.load_debounce
            {
                entry.request_if_missing(source, id, FetchedResolution::Library, now);
            }
            if demand.resolutions.contains(Resolution::Full) {
                entry.request_if_missing(source, id, FetchedResolution::Full, now);
            }
        }

        // Degrade higher-resolution slots whose demand has lapsed.
        let stale_timeout = self.tunables.resolution_stale_timeout;
        for entry in self.cache.values_mut() {
            for resolution in [Resolution::Library, Resolution::Full] {
                let slot = entry.slot_mut(resolution);
                if slot.as_ref().is_some_and(|slot| {
                    now.saturating_duration_since(slot.last_demanded) > stale_timeout
                }) {
                    *slot = None;
                }
            }
        }

        // Limit total full_res slots to FULL_RES_MAX_CACHE_SIZE via LRU eviction.
        let mut full_res_entries: Vec<(CoverArtId, Instant)> = self
            .cache
            .iter()
            .filter_map(|(id, entry)| {
                entry
                    .full_res
                    .as_ref()
                    .map(|slot| (id.clone(), slot.last_demanded))
            })
            .collect();
        if full_res_entries.len() > FULL_RES_MAX_CACHE_SIZE {
            full_res_entries.sort_by_key(|(_, t)| *t);
            let to_evict = full_res_entries.len() - FULL_RES_MAX_CACHE_SIZE;
            for (id, _) in full_res_entries.into_iter().take(to_evict) {
                if let Some(entry) = self.cache.get_mut(&id) {
                    entry.full_res = None;
                    tracing::debug!("Evicted full-res cover art for {id}");
                }
            }
        }

        // Evict entries whose demand lapsed longer than the timeout ago.
        // Demanded entries were refreshed above, so this only ever removes
        // undemanded ones; the grace period keeps recently offscreen art
        // warm for scrolling back.
        let mut removal_candidates = HashSet::new();
        for (cover_art_id, cache_entry) in self.cache.iter() {
            if now.saturating_duration_since(cache_entry.last_demanded)
                > self.tunables.cache_entry_timeout
            {
                tracing::debug!(
                    "Forgetting cover art for {cover_art_id} from cache due to timeout"
                );
                removal_candidates.insert(cover_art_id.clone());
            }
        }

        // Evict entries beyond the size budget. Entries demanded at
        // `Visible` are never size-evicted; everything else goes
        // least-recently-demanded first, with undemanded entries before
        // demanded ones, so recently offscreen art outlives older art.
        let overage = self
            .cache
            .len()
            .saturating_sub(self.tunables.max_cache_size)
            .saturating_sub(removal_candidates.len());
        if overage > 0 {
            tracing::debug!("Cache overage: {overage} entries need to be evicted");

            let mut evictable = self
                .cache
                .iter()
                .filter_map(|(cover_art_id, cache_entry)| {
                    if removal_candidates.contains(cover_art_id) {
                        return None;
                    }
                    let priority = demand.get(cover_art_id).map(|demand| demand.priority);
                    (priority != Some(CachePriority::Visible)).then_some((
                        cover_art_id.clone(),
                        priority,
                        cache_entry.last_demanded,
                    ))
                })
                .collect::<Vec<_>>();

            // `None` (undemanded) orders before every demanded priority.
            evictable.sort_by_key(|(_, priority, last_demanded)| (*priority, *last_demanded));

            for (cover_art_id, priority, _) in evictable.into_iter().take(overage) {
                tracing::debug!(
                    "Forgetting cover art for {cover_art_id} from cache due to size limit (demand: {priority:?})"
                );
                removal_candidates.insert(cover_art_id);
            }
        }

        self.cache
            .retain(|cover_art_id, _| !removal_candidates.contains(cover_art_id));

        // Advance the background prefetcher: create an entry to receive the
        // response (so it can be disk-cached), bypassing the load debounce.
        if let Some(id) = self.prefetcher.tick(now) {
            self.cache
                .entry(id.clone())
                .or_insert_with(|| CacheEntry::new(now))
                .request_if_missing(source, &id, FetchedResolution::Library, now);
        }

        UpdateResult {
            evicted: removal_candidates.into_iter().collect(),
            upgraded,
        }
    }

    /// Populate the background prefetch queue with cover art IDs, filtering
    /// out any that already exist in the on-disk cache or in-memory cache.
    /// The prefetch fills the disk cache, so without one there is none.
    pub fn populate_prefetch_queue(&mut self, cover_art_ids: Vec<CoverArtId>) {
        let Some(cache_dir) = &self.cache_dir else {
            return;
        };
        let ids: Vec<CoverArtId> = cover_art_ids
            .into_iter()
            .filter(|id| {
                // Skip IDs already in the in-memory cache (already requested or loaded).
                if self.cache.contains_key(id) {
                    return false;
                }
                // Skip IDs already in the on-disk cache.
                !cache_dir.thumbnail_path(id).exists()
            })
            .collect();
        self.prefetcher.populate(ids);
    }
}

const PREFETCH_INTERVAL: Duration = Duration::from_millis(100);

struct BackgroundPrefetcher {
    queue: VecDeque<CoverArtId>,
    total: usize,
    /// When the last prefetch request was issued, or `None` before the
    /// first.
    last_request: Option<Instant>,
    next_milestone: usize,
    active: bool,
}

impl BackgroundPrefetcher {
    fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            total: 0,
            last_request: None,
            next_milestone: 10,
            active: false,
        }
    }

    fn populate(&mut self, ids: Vec<CoverArtId>) {
        if ids.is_empty() {
            return;
        }
        tracing::info!("Background art prefetch: starting ({} albums)", ids.len());
        self.queue = ids.into();
        self.total = self.queue.len();
        self.next_milestone = 10;
        self.active = true;
    }

    /// Returns the next ID to fetch if enough time has passed by `now`, or
    /// `None`.
    fn tick(&mut self, now: Instant) -> Option<CoverArtId> {
        if !self.active {
            return None;
        }

        if self
            .last_request
            .is_some_and(|last| now.saturating_duration_since(last) < PREFETCH_INTERVAL)
        {
            return None;
        }

        let id = match self.queue.pop_front() {
            Some(id) => id,
            None => {
                tracing::info!("Background art prefetch: complete ({} albums)", self.total);
                self.active = false;
                return None;
            }
        };

        self.last_request = Some(now);

        // Log at 10% milestones.
        let done = self.total - self.queue.len();
        let pct = done * 100 / self.total;
        if pct >= self.next_milestone {
            tracing::info!("Background art prefetch: {done}/{} ({pct}%)", self.total);
            self.next_milestone = pct / 10 * 10 + 10;
        }

        Some(id)
    }
}

fn save_to_disk_cache(cache_path: &Path, image_data: &[u8]) {
    // Decode the image.
    let Ok(img) = load_from_memory(image_data) else {
        tracing::warn!("Failed to decode image for {}", cache_path.display());
        return;
    };

    // Resize to low-res size.
    let resized = img.resize_exact(LOW_RES_CACHE_SIZE, LOW_RES_CACHE_SIZE, FilterType::Triangle);

    // Apply explicit blur to destroy high-level detail.
    let blurred = imageops::fast_blur(&resized.into_rgb8(), 1.0);

    // Encode as PNG.
    let mut buffer = Cursor::new(Vec::new());
    if let Err(e) = blurred.write_to(&mut buffer, ImageFormat::Png) {
        tracing::warn!(
            "Failed to encode resized image for {}: {}",
            cache_path.display(),
            e
        );
        return;
    }

    // Save to disk.
    if let Err(e) = fs::write(cache_path, buffer.into_inner()) {
        tracing::warn!(
            "Failed to save low-res cover art for {} to disk: {}",
            cache_path.display(),
            e
        );
    } else {
        tracing::debug!(
            "Saved low-res cover art for {} to disk cache",
            cache_path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, sync::mpsc};

    use blackbird_test_support::TestDir;

    use super::*;

    #[derive(Clone)]
    struct TestData;

    impl ClientData for TestData {
        fn from_image_data(_data: &Arc<[u8]>, _id: &CoverArtId, _resolution: Resolution) -> Self {
            TestData
        }
    }

    #[derive(Default)]
    struct MockSource {
        requests: RefCell<Vec<(CoverArtId, Option<usize>)>>,
        next_track_id: Option<CoverArtId>,
        next_track_surrounding_ids: Vec<CoverArtId>,
    }

    impl CoverArtSource for MockSource {
        fn request_cover_art(&self, cover_art_id: &CoverArtId, size: Option<usize>) {
            self.requests
                .borrow_mut()
                .push((cover_art_id.clone(), size));
        }

        fn next_track_cover_art_id(&self) -> Option<CoverArtId> {
            self.next_track_id.clone()
        }

        fn next_track_surrounding_cover_art_ids(&self) -> Vec<CoverArtId> {
            self.next_track_surrounding_ids.clone()
        }
    }

    fn id(name: &str) -> CoverArtId {
        CoverArtId(name.into())
    }

    fn response(cover_art_id: &CoverArtId, requested_size: Option<usize>) -> CoverArt {
        CoverArt {
            cover_art_id: cover_art_id.clone(),
            cover_art: Some(vec![1, 2, 3, 4]),
            requested_size,
        }
    }

    fn failed_response(cover_art_id: &CoverArtId, requested_size: Option<usize>) -> CoverArt {
        CoverArt {
            cover_art_id: cover_art_id.clone(),
            cover_art: None,
            requested_size,
        }
    }

    /// Creates a cache with a zero load debounce and its own disk-cache
    /// directory, which is removed when the returned [`TestDir`] is dropped.
    fn test_cache(
        max_cache_size: usize,
        cache_entry_timeout: Duration,
    ) -> (CoverArtCache<TestData>, mpsc::Sender<CoverArt>, TestDir) {
        test_cache_with(Tunables {
            load_debounce: Duration::ZERO,
            ..Tunables::new(max_cache_size, cache_entry_timeout)
        })
    }

    /// Creates a cache with `tunables` and its own disk-cache directory.
    fn test_cache_with(
        tunables: Tunables,
    ) -> (CoverArtCache<TestData>, mpsc::Sender<CoverArt>, TestDir) {
        let (tx, rx) = mpsc::channel();
        let dir = TestDir::new();
        let cache_dir = create_disk_cache_dir(dir.to_path_buf()).unwrap();
        let cache = CoverArtCache::new(rx, Some(cache_dir), tunables, ThreadPool::new(1));
        (cache, tx, dir)
    }

    const LONG: Duration = Duration::from_secs(3600);

    /// Whether `id`'s art is loaded at exactly `resolution`.
    fn is_loaded(cache: &CoverArtCache<TestData>, id: &CoverArtId, resolution: Resolution) -> bool {
        cache
            .best_up_to(id, resolution)
            .is_some_and(|art| art.resolution == resolution)
    }

    /// Demanding an id issues a library-res fetch on the next update, and
    /// the response becomes readable at that resolution.
    #[test]
    fn test_demand_fetches_and_loads() {
        let now = Instant::now();
        let (mut cache, tx, _dir) = test_cache(10, LONG);
        let source = MockSource::default();
        let a = id("a");

        cache.begin_frame();
        assert!(
            cache
                .get(Some(&a), Resolution::Library, CachePriority::Visible)
                .is_none()
        );
        cache.update_at(&source, now);
        assert_eq!(
            source.requests.borrow().as_slice(),
            &[(a.clone(), Some(LIBRARY_ART_SIZE))]
        );

        // The fetch is not re-issued while in flight.
        cache.update_at(&source, now);
        assert_eq!(source.requests.borrow().len(), 1);

        tx.send(response(&a, Some(LIBRARY_ART_SIZE))).unwrap();
        let result = cache.update_at(&source, now);
        assert_eq!(result.upgraded, vec![(a.clone(), Resolution::Library)]);

        let got = cache
            .get(Some(&a), Resolution::Library, CachePriority::Visible)
            .expect("art should be loaded");
        assert_eq!(got.resolution, Resolution::Library);
        assert_eq!(**got.bytes, [1, 2, 3, 4]);
    }

    /// `get` is a pure read plus demand record: it never creates cache
    /// entries or issues fetches by itself.
    #[test]
    fn test_get_never_fetches() {
        let (mut cache, _tx, _dir) = test_cache(10, LONG);
        let source = MockSource::default();

        cache.begin_frame();
        cache.get(Some(&id("a")), Resolution::Library, CachePriority::Visible);
        assert!(cache.cache.is_empty());
        assert!(source.requests.borrow().is_empty());
    }

    /// The library-res fetch is debounced: an id must have been demanded
    /// for longer than the debounce before the request is issued.
    #[test]
    fn test_library_fetch_debounced() {
        let mut now = Instant::now();
        let (mut cache, _tx, _dir) = test_cache_with(Tunables {
            load_debounce: Duration::from_millis(30),
            ..Tunables::new(10, LONG)
        });
        let source = MockSource::default();
        let a = id("a");

        cache.begin_frame();
        cache.get(Some(&a), Resolution::Library, CachePriority::Visible);
        cache.update_at(&source, now);
        assert!(
            source.requests.borrow().is_empty(),
            "the fetch should be debounced"
        );

        now += Duration::from_millis(40);
        cache.update_at(&source, now);
        assert_eq!(source.requests.borrow().len(), 1);
    }

    /// Full-res demands are fetched immediately (no debounce) and do not
    /// imply a library-res fetch.
    #[test]
    fn test_full_res_fetch_immediate_and_independent() {
        let now = Instant::now();
        let (mut cache, _tx, _dir) = test_cache_with(Tunables {
            load_debounce: Duration::from_secs(3600),
            ..Tunables::new(10, LONG)
        });
        let source = MockSource::default();
        let a = id("a");

        cache.begin_frame();
        cache.get(Some(&a), Resolution::Full, CachePriority::Visible);
        cache.update_at(&source, now);
        assert_eq!(source.requests.borrow().as_slice(), &[(a.clone(), None)]);
    }

    /// Entries are evicted once their demand has lapsed beyond the timeout,
    /// but stay warm within the grace period (recently offscreen art).
    #[test]
    fn test_undemanded_entry_evicted_after_grace() {
        let mut now = Instant::now();
        let (mut cache, _tx, _dir) = test_cache(10, Duration::from_millis(30));
        let source = MockSource::default();
        let a = id("a");

        cache.begin_frame();
        cache.get(Some(&a), Resolution::Library, CachePriority::Visible);
        cache.update_at(&source, now);
        assert!(cache.cache.contains_key(&a));

        // A new frame without the id: demand lapses, but the entry stays
        // within the grace period.
        cache.begin_frame();
        let result = cache.update_at(&source, now);
        assert!(result.evicted.is_empty());
        assert!(cache.cache.contains_key(&a));

        now += Duration::from_millis(40);
        let result = cache.update_at(&source, now);
        assert_eq!(result.evicted, vec![a.clone()]);
        assert!(!cache.cache.contains_key(&a));
    }

    /// A continuously demanded entry survives past the timeout.
    #[test]
    fn test_demanded_entry_stays_alive() {
        let mut now = Instant::now();
        let (mut cache, _tx, _dir) = test_cache(10, Duration::from_millis(30));
        let source = MockSource::default();
        let a = id("a");

        cache.begin_frame();
        cache.get(Some(&a), Resolution::Library, CachePriority::Visible);
        cache.update_at(&source, now);

        // No new frame — the previous frame's demand stays in effect, as it
        // does for a lazily redrawing client.
        now += Duration::from_millis(40);
        let result = cache.update_at(&source, now);
        assert!(result.evicted.is_empty());
        assert!(cache.cache.contains_key(&a));
    }

    /// Under size pressure, undemanded entries are evicted
    /// least-recently-demanded first, while `Visible` demand is protected.
    #[test]
    fn test_size_eviction_prefers_undemanded_lru() {
        let mut now = Instant::now();
        let (mut cache, _tx, _dir) = test_cache(2, LONG);
        let source = MockSource::default();
        let (a, b, c) = (id("a"), id("b"), id("c"));

        // Frame 1: `a` is visible.
        cache.begin_frame();
        cache.get(Some(&a), Resolution::Library, CachePriority::Visible);
        cache.update_at(&source, now);

        now += Duration::from_millis(5);

        // Frame 2: `b` and `c` are visible; `a` scrolls offscreen.
        cache.begin_frame();
        cache.get(Some(&b), Resolution::Library, CachePriority::Visible);
        cache.get(Some(&c), Resolution::Library, CachePriority::Visible);
        let result = cache.update_at(&source, now);

        // Three entries, budget of two: the undemanded `a` goes; the
        // visible `b` and `c` are protected.
        assert_eq!(result.evicted, vec![a.clone()]);
        assert!(cache.cache.contains_key(&b));
        assert!(cache.cache.contains_key(&c));
    }

    /// The next-track album and its surrounding albums are demanded
    /// automatically at library resolution, and outrank undemanded entries
    /// for size eviction.
    #[test]
    fn test_next_track_demand() {
        let now = Instant::now();
        let (mut cache, _tx, _dir) = test_cache(2, LONG);
        let n = id("next");
        let s = id("surrounding");
        let o = id("old");
        let source = MockSource {
            next_track_id: Some(n.clone()),
            next_track_surrounding_ids: vec![s.clone()],
            ..Default::default()
        };

        // Seed an entry that will become undemanded.
        cache.begin_frame();
        cache.get(Some(&o), Resolution::Library, CachePriority::Visible);
        cache.update_at(&MockSource::default(), now);

        // With no frame demand, the queue demand fetches both the
        // next-track art and its surroundings, and protects them over the
        // undemanded entry.
        cache.begin_frame();
        let result = cache.update_at(&source, now);
        let requests = source.requests.borrow();
        assert!(requests.contains(&(n.clone(), Some(LIBRARY_ART_SIZE))));
        assert!(requests.contains(&(s.clone(), Some(LIBRARY_ART_SIZE))));
        assert_eq!(result.evicted, vec![o.clone()]);
        assert!(cache.cache.contains_key(&n));
        assert!(cache.cache.contains_key(&s));
    }

    /// Under size pressure, `Nearby` demand is evicted before `NextTrack`
    /// demand.
    #[test]
    fn test_nearby_evicts_before_next_track() {
        let now = Instant::now();
        let (mut cache, _tx, _dir) = test_cache(1, LONG);
        let n = id("next");
        let s = id("surrounding");
        let source = MockSource {
            next_track_id: Some(n.clone()),
            next_track_surrounding_ids: vec![s.clone()],
            ..Default::default()
        };

        cache.begin_frame();
        let result = cache.update_at(&source, now);
        assert_eq!(result.evicted, vec![s.clone()]);
        assert!(cache.cache.contains_key(&n));
    }

    /// `demand()` records demand without reading: the art is fetched on the
    /// next update just as if it had been drawn.
    #[test]
    fn test_demand_only_fetches() {
        let now = Instant::now();
        let (mut cache, _tx, _dir) = test_cache(10, LONG);
        let source = MockSource::default();
        let a = id("a");

        cache.begin_frame();
        cache.demand(Some(&a), Resolution::Library, CachePriority::Nearby);
        cache.update_at(&source, now);
        assert_eq!(
            source.requests.borrow().as_slice(),
            &[(a.clone(), Some(LIBRARY_ART_SIZE))]
        );
    }

    /// An id demanded both `Visible` (frame) and `NextTrack` (queue) keeps
    /// the higher priority: it is never size-evicted.
    #[test]
    fn test_priorities_merge_to_max() {
        let now = Instant::now();
        let (mut cache, _tx, _dir) = test_cache(0, LONG);
        let a = id("a");
        let source = MockSource {
            next_track_id: Some(a.clone()),
            ..Default::default()
        };

        cache.begin_frame();
        cache.get(Some(&a), Resolution::Library, CachePriority::Visible);
        // A zero-size budget forces maximum pressure; the visible entry
        // must still survive.
        let result = cache.update_at(&source, now);
        assert!(result.evicted.is_empty());
        assert!(cache.cache.contains_key(&a));
    }

    /// A full-res slot is dropped once full resolution is no longer
    /// demanded, while the still-demanded entry survives.
    #[test]
    fn test_resolution_degrades_when_undemanded() {
        let mut now = Instant::now();
        let (mut cache, tx, _dir) = test_cache_with(Tunables {
            resolution_stale_timeout: Duration::from_millis(30),
            load_debounce: Duration::ZERO,
            ..Tunables::new(10, LONG)
        });
        let source = MockSource::default();
        let a = id("a");

        cache.begin_frame();
        cache.get(Some(&a), Resolution::Full, CachePriority::Visible);
        cache.update_at(&source, now);
        tx.send(response(&a, None)).unwrap();
        cache.update_at(&source, now);
        assert!(is_loaded(&cache, &a, Resolution::Full));

        // A new frame demands only library resolution; the full slot goes
        // stale and is dropped.
        cache.begin_frame();
        cache.get(Some(&a), Resolution::Library, CachePriority::Visible);
        now += Duration::from_millis(40);
        cache.update_at(&source, now);
        assert!(!is_loaded(&cache, &a, Resolution::Full));
        assert!(cache.cache.contains_key(&a));
    }

    /// A demand at full resolution keeps the loaded library slot alive as
    /// its fallback.
    #[test]
    fn test_higher_demand_covers_lower_slots() {
        let mut now = Instant::now();
        let (mut cache, tx, _dir) = test_cache_with(Tunables {
            resolution_stale_timeout: Duration::from_millis(30),
            load_debounce: Duration::ZERO,
            ..Tunables::new(10, LONG)
        });
        let source = MockSource::default();
        let a = id("a");

        cache.begin_frame();
        cache.get(Some(&a), Resolution::Library, CachePriority::Visible);
        cache.update_at(&source, now);
        tx.send(response(&a, Some(LIBRARY_ART_SIZE))).unwrap();
        cache.update_at(&source, now);

        // Switch to a full-res-only demand (e.g. the overlay): the library
        // slot must be kept alive as the fallback.
        cache.begin_frame();
        cache.get(Some(&a), Resolution::Full, CachePriority::Visible);
        now += Duration::from_millis(40);
        cache.update_at(&source, now);
        assert!(is_loaded(&cache, &a, Resolution::Library));
    }

    /// At most `FULL_RES_MAX_CACHE_SIZE` full-res slots are kept.
    #[test]
    fn test_full_res_slot_cap() {
        let now = Instant::now();
        let (mut cache, tx, _dir) = test_cache(20, LONG);
        let source = MockSource::default();
        let ids: Vec<CoverArtId> = (0..FULL_RES_MAX_CACHE_SIZE + 1)
            .map(|i| id(&format!("full-{i}")))
            .collect();

        cache.begin_frame();
        for i in &ids {
            cache.get(Some(i), Resolution::Full, CachePriority::Visible);
        }
        cache.update_at(&source, now);
        for i in &ids {
            tx.send(response(i, None)).unwrap();
        }
        cache.update_at(&source, now);

        let loaded = ids
            .iter()
            .filter(|i| is_loaded(&cache, i, Resolution::Full))
            .count();
        assert_eq!(loaded, FULL_RES_MAX_CACHE_SIZE);
    }

    /// A demanded id with a disk-cached thumbnail loads it into the low-res
    /// slot on the next update and reports it as an upgrade.
    #[test]
    fn test_disk_cache_seeds_low_res() {
        let now = Instant::now();
        let (mut cache, _tx, _dir) = test_cache(10, LONG);
        let source = MockSource::default();
        let a = id("a");
        fs::write(
            cache.cache_dir.as_ref().unwrap().thumbnail_path(&a),
            [9, 9, 9],
        )
        .unwrap();

        cache.begin_frame();
        assert!(
            cache
                .get(Some(&a), Resolution::Library, CachePriority::Visible)
                .is_none()
        );
        let result = cache.update_at(&source, now);
        assert!(result.upgraded.contains(&(a.clone(), Resolution::Low)));

        let got = cache
            .get(Some(&a), Resolution::Library, CachePriority::Visible)
            .expect("the disk thumbnail should be loaded");
        assert_eq!(got.resolution, Resolution::Low);
    }

    /// A response at a size the cache never requests fills no slot, rather
    /// than being mistaken for library-resolution art.
    #[test]
    fn test_unrequested_size_ignored() {
        let now = Instant::now();
        let (mut cache, tx, _dir) = test_cache(10, LONG);
        let source = MockSource::default();
        let a = id("a");

        cache.begin_frame();
        cache.get(Some(&a), Resolution::Library, CachePriority::Visible);
        cache.update_at(&source, now);
        tx.send(response(&a, Some(LIBRARY_ART_SIZE + 1))).unwrap();
        let result = cache.update_at(&source, now);

        assert!(result.upgraded.is_empty());
        assert!(!is_loaded(&cache, &a, Resolution::Library));
    }

    /// A failed fetch isn't requested again until its backoff has passed,
    /// and is then requested again while the art is still demanded.
    #[test]
    fn test_failed_fetch_retried_after_backoff() {
        let start = Instant::now();
        let (mut cache, tx, _dir) = test_cache(10, LONG);
        let source = MockSource::default();
        let a = id("a");

        cache.begin_frame();
        cache.get(Some(&a), Resolution::Library, CachePriority::Visible);
        cache.update_at(&source, start);
        assert_eq!(source.requests.borrow().len(), 1);

        tx.send(failed_response(&a, Some(LIBRARY_ART_SIZE)))
            .unwrap();
        cache.update_at(&source, start);
        assert_eq!(
            source.requests.borrow().len(),
            1,
            "the failed fetch must not be requested again immediately"
        );

        let before_retry = start + FETCH_RETRY_INITIAL_DELAY - Duration::from_millis(1);
        cache.update_at(&source, before_retry);
        assert_eq!(source.requests.borrow().len(), 1);

        let retry = start + FETCH_RETRY_INITIAL_DELAY;
        cache.update_at(&source, retry);
        assert_eq!(source.requests.borrow().len(), 2);

        // The retry is in flight, so it isn't requested a third time.
        cache.update_at(&source, retry);
        assert_eq!(source.requests.borrow().len(), 2);
    }

    /// Each consecutive failure doubles the backoff, and a successful fetch
    /// resets it.
    #[test]
    fn test_failed_fetch_backoff_doubles_and_resets() {
        let mut now = Instant::now();
        let (mut cache, tx, _dir) = test_cache(10, LONG);
        let source = MockSource::default();
        let a = id("a");

        cache.begin_frame();
        cache.get(Some(&a), Resolution::Full, CachePriority::Visible);
        cache.update_at(&source, now);

        tx.send(failed_response(&a, None)).unwrap();
        cache.update_at(&source, now);
        now += FETCH_RETRY_INITIAL_DELAY;
        cache.update_at(&source, now);
        assert_eq!(source.requests.borrow().len(), 2);

        // The second failure waits twice as long.
        tx.send(failed_response(&a, None)).unwrap();
        cache.update_at(&source, now);
        cache.update_at(&source, now + FETCH_RETRY_INITIAL_DELAY);
        assert_eq!(source.requests.borrow().len(), 2);
        now += FETCH_RETRY_INITIAL_DELAY * 2;
        cache.update_at(&source, now);
        assert_eq!(source.requests.borrow().len(), 3);

        tx.send(response(&a, None)).unwrap();
        cache.update_at(&source, now);
        assert!(is_loaded(&cache, &a, Resolution::Full));
        assert!(
            cache.cache[&a].backoff.is_empty(),
            "a successful fetch resets the backoff"
        );
    }

    /// The retry delay starts at the initial delay, doubles per consecutive
    /// failure, and is capped.
    #[test]
    fn test_retry_delay() {
        assert_eq!(retry_delay(1), FETCH_RETRY_INITIAL_DELAY);
        assert_eq!(retry_delay(2), FETCH_RETRY_INITIAL_DELAY * 2);
        assert_eq!(retry_delay(3), FETCH_RETRY_INITIAL_DELAY * 4);
        assert_eq!(retry_delay(6), FETCH_RETRY_MAX_DELAY);
        assert_eq!(retry_delay(u32::MAX), FETCH_RETRY_MAX_DELAY);
    }

    /// Clearing the cache forgets its entries and the responses waiting to be
    /// processed, and the still-demanded art is requested again.
    #[test]
    fn test_clear_forgets_entries_and_pending_responses() {
        let now = Instant::now();
        let (mut cache, tx, _dir) = test_cache(10, LONG);
        let source = MockSource::default();
        let a = id("a");

        cache.begin_frame();
        cache.get(Some(&a), Resolution::Library, CachePriority::Visible);
        cache.update_at(&source, now);
        tx.send(response(&a, Some(LIBRARY_ART_SIZE))).unwrap();
        cache.update_at(&source, now);
        assert!(is_loaded(&cache, &a, Resolution::Library));

        tx.send(response(&a, None)).unwrap();
        cache.clear();
        assert!(cache.cache.is_empty());

        cache.update_at(&source, now);
        assert!(!is_loaded(&cache, &a, Resolution::Library));
        assert!(
            !is_loaded(&cache, &a, Resolution::Full),
            "the response that arrived before the clear is dropped"
        );
        assert_eq!(source.requests.borrow().len(), 2);
    }
}

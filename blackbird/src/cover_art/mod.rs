//! Cover art caching and derived-artifact management for the TUI.
//!
//! Wraps the frontend-agnostic [`blackbird_client_shared::cover_art_cache`]
//! (which owns fetching, resolution tiers, and eviction) with the
//! TUI-specific artifacts derived from the raw image bytes: quantized color
//! grids for half-block rendering ([`quantize`]), and ratatui-image
//! protocols for terminals with a graphics protocol. Each artifact family
//! lives in a [`derived_cache::DerivedCache`] keyed by cover art id and
//! render size, which encodes the shared compute/upgrade/eviction
//! lifecycle. The byte cache's disk writes and the artifact computes share
//! one [`ThreadPool`].

mod derived_cache;
mod quantize;

pub use quantize::ArtColorGrid;

use std::{
    collections::{HashMap, HashSet},
    mem,
    sync::{Arc, mpsc::Receiver},
    time::Duration,
};

use blackbird_client_shared::{
    cover_art_cache::{self, CachePriority, ClientData, DiskCacheDir, Resolution, Tunables},
    thread_pool::ThreadPool,
};
use blackbird_core::{CoverArt, Logic, blackbird_state::CoverArtId};
use image::{
    DynamicImage, Rgba, RgbaImage,
    imageops::{self, FilterType},
    load_from_memory,
};
use ratatui::layout::Size;
use ratatui_image::{
    FontSize, Resize,
    picker::{Picker, ProtocolType},
    protocol::{
        Protocol,
        kitty::{Kitty, delete_image_sequence},
    },
    sliced::SlicedProtocol,
};

use derived_cache::DerivedCache;
use quantize::{compute_art_grid, image_aspect_ratio};

const POOL_SIZE: usize = 4;
/// The entry count is sized for the demand set: up to three pages of library
/// entries (the viewport plus a `Nearby` page either side) and the
/// next-track neighbourhood, with headroom for recently offscreen art.
const TUNABLES: Tunables = Tunables::new(150, Duration::from_secs(30));

/// The thumbnail colour grid's size in half-block pixels: 4 columns by 4
/// rows, which is two terminal lines of half-blocks.
pub const THUMBNAIL_GRID_SIZE: usize = 4;

/// The TUI's data for a cached image, alongside the bytes the shared cache
/// holds.
#[derive(Clone)]
pub struct TuiCoverArt {
    /// Aspect ratio (height / width) of the source image. Computed from the
    /// image header so it is available without a full decode.
    aspect_ratio: Option<f64>,
}

impl ClientData for TuiCoverArt {
    fn from_image_data(data: &Arc<[u8]>, _id: &CoverArtId, _resolution: Resolution) -> Self {
        TuiCoverArt {
            aspect_ratio: image_aspect_ratio(data),
        }
    }

    fn carry_over(&mut self, previous: &Self) {
        if self.aspect_ratio.is_none() {
            self.aspect_ratio = previous.aspect_ratio;
        }
    }
}

/// Cache key for color grids: the cover art id and the grid dimensions in
/// half-block pixels.
type GridKey = (CoverArtId, usize, usize);

/// Cache key for image protocols: the cover art id and the target render
/// size in character cells.
type ProtocolKey = (CoverArtId, u16, u16);

/// Encoded image bytes, with the resolution they came from.
type SourceBytes = (Resolution, Arc<[u8]>);

pub struct CoverArtCache {
    inner: cover_art_cache::CoverArtCache<TuiCoverArt>,
    pool: ThreadPool,
    /// Color grids for half-block rendering, keyed by `(CoverArtId, cols,
    /// rows)`: the 4×4 thumbnails, the library BelowAlbum art, and the
    /// overlay.
    grids: DerivedCache<GridKey, ArtColorGrid>,

    // ── Image protocol (graphics protocol) caches ──────────────────────────
    /// The terminal graphics protocol picker, set via [`set_picker`].
    /// `None` when `AlbumArtProtocol::Halfblock` is configured, disabling
    /// all protocol-based rendering.
    ///
    /// [`set_picker`]: CoverArtCache::set_picker
    protocol_picker: Option<Picker>,
    /// Fixed-size protocols for the now-playing thumbnail, library
    /// thumbnails, and the overlay.
    fixed: ProtocolSet<Protocol>,
    /// Sliced protocols for the library BelowAlbum art (scrollable). The art
    /// area's width derives from the terminal's cell size
    /// ([`ArtColumn::large`](crate::ui::layout::ArtColumn::large)), so a
    /// change of font size produces new keys and recomputes the art.
    sliced: ProtocolSet<SlicedProtocol>,
    /// Monotonic source of kitty image ids, shared by both protocol sets.
    /// Starts at 0 and pre-increments, so ids begin at 1 (id 0 is avoided)
    /// and never repeat within a session.
    next_image_id: u32,
    /// Kitty image-deletion escape sequences accumulated during [`update`],
    /// drained by the render loop via [`take_pending_deletes`] and written to
    /// the terminal. Deferred rather than written inline because the cache
    /// has no terminal handle.
    ///
    /// [`update`]: CoverArtCache::update
    /// [`take_pending_deletes`]: CoverArtCache::take_pending_deletes
    pending_deletes: String,
}

impl CoverArtCache {
    /// Creates a cache that keeps its on-disk thumbnails in `cache_dir`, or
    /// only in memory without one.
    pub fn new(cover_art_loaded_rx: Receiver<CoverArt>, cache_dir: Option<DiskCacheDir>) -> Self {
        let pool = ThreadPool::new(POOL_SIZE);
        Self {
            inner: cover_art_cache::CoverArtCache::new(
                cover_art_loaded_rx,
                cache_dir,
                TUNABLES,
                pool.clone(),
            ),
            pool,
            grids: DerivedCache::new("color grid"),
            protocol_picker: None,
            fixed: ProtocolSet::new("image protocol"),
            sliced: ProtocolSet::new("sliced image protocol"),
            next_image_id: 0,
            pending_deletes: String::new(),
        }
    }

    /// Sets the graphics protocol picker, enabling image-protocol rendering.
    /// Called after terminal setup in `main.rs`. Pass `None` to disable
    /// protocol-based rendering (used when `AlbumArtProtocol::Halfblock`).
    pub fn set_picker(&mut self, picker: Option<Picker>) {
        self.protocol_picker = picker;
    }

    /// Start a new demand frame in the underlying cache, and reset the set
    /// of protocols considered visible. Call once at the start of each draw;
    /// the art getters then rebuild both the demand set and the visible-
    /// protocol set from the art that is actually rendered. Between draws
    /// the last frame's demand and visibility stay in effect, keeping
    /// visible art alive while the UI is idle (e.g. while paused).
    pub fn begin_frame(&mut self) {
        self.inner.begin_frame();
        self.fixed.begin_frame();
        self.sliced.begin_frame();
    }

    /// Reconciles the underlying cache against the current demand (fetches,
    /// eviction, prefetch) and drains completed color/grid computations.
    /// Returns `true` if any visual state changed.
    pub fn update(&mut self, logic: &Logic) -> bool {
        let result = self.inner.update(logic);
        let mut changed = !result.evicted.is_empty() || !result.upgraded.is_empty();

        let is_tmux = self.protocol_picker.as_ref().is_some_and(Picker::is_tmux);
        for id in &result.evicted {
            self.grids.evict_matching(|(grid_id, _, _)| grid_id == id);
            self.fixed.evict_art(id, &mut self.pending_deletes, is_tmux);
            self.sliced
                .evict_art(id, &mut self.pending_deletes, is_tmux);
        }

        // Undrawn protocols aren't visible, so dropping them changes nothing
        // on screen — hence no `changed` update here. Color grids have no
        // terminal-side state and are left tied to the byte cache above.
        self.fixed.evict_undrawn(&mut self.pending_deletes, is_tmux);
        self.sliced
            .evict_undrawn(&mut self.pending_deletes, is_tmux);

        // Upgraded entries need no explicit invalidation: `changed` above
        // forces a redraw, and the getters compare the cached source
        // resolution against the best available bytes on every call.

        changed |= self.grids.drain();
        changed |= self.fixed.cache.drain();
        changed |= self.sliced.cache.drain();

        changed
    }

    /// Forgets all cached art and everything derived from it, queueing
    /// deletions of the protocols' terminal images, for when the server
    /// changes and the same ids may name different art. See
    /// [`cover_art_cache::CoverArtCache::clear`].
    pub fn clear(&mut self) {
        self.inner.clear();
        self.grids.evict_matching(|_| true);
        let is_tmux = self.protocol_picker.as_ref().is_some_and(Picker::is_tmux);
        self.fixed.clear(&mut self.pending_deletes, is_tmux);
        self.sliced.clear(&mut self.pending_deletes, is_tmux);
    }

    /// Takes the kitty image-deletion escape sequences accumulated since the
    /// last call, for the render loop to write to the terminal. Returns
    /// `None` when there is nothing to delete. Deleting an image the terminal
    /// no longer holds is a harmless no-op, so the exact write timing does
    /// not matter as long as it follows the frame that stopped drawing the
    /// art (which the render loop guarantees by draining after `update`).
    pub fn take_pending_deletes(&mut self) -> Option<String> {
        (!self.pending_deletes.is_empty()).then(|| mem::take(&mut self.pending_deletes))
    }

    /// Record a `Nearby` demand for library-resolution art: albums just
    /// outside the viewport, kept warm so scrolling doesn't flash
    /// placeholder art.
    pub fn demand_nearby(&mut self, cover_art_id: Option<&CoverArtId>) {
        self.inner
            .demand(cover_art_id, Resolution::Library, CachePriority::Nearby);
    }

    /// Returns the 4×4 thumbnail colour grid for LeftOfAlbum headers and the
    /// now-playing thumbnail. It always comes from the 16px low-res image,
    /// which is cheap enough to process synchronously.
    pub fn thumbnail_colors(&mut self, cover_art_id: Option<&CoverArtId>) -> Arc<ArtColorGrid> {
        self.art_grid(
            cover_art_id,
            THUMBNAIL_GRID_SIZE,
            THUMBNAIL_GRID_SIZE,
            Resolution::Low,
        )
        .0
    }

    /// Returns a `cols`×`rows` color grid computed from the best available
    /// data at or below `resolution`, demanding that resolution from the
    /// cache (which fetches it on the next `update`). Better data is
    /// processed in a background thread; until then a grid from lower
    /// resolution data, or an empty grid, is returned. The boolean is `true`
    /// while better data is loading or a recompute is in flight.
    pub fn art_grid(
        &mut self,
        cover_art_id: Option<&CoverArtId>,
        cols: usize,
        rows: usize,
        resolution: Resolution,
    ) -> (Arc<ArtColorGrid>, bool) {
        let Some(id) = cover_art_id else {
            return (Arc::new(ArtColorGrid::empty(cols, rows)), false);
        };

        let source = self
            .inner
            .get(Some(id), resolution, CachePriority::Visible)
            .map(|art| (art.resolution, art.bytes.clone()));
        let key = (id.clone(), cols, rows);

        // Seed the cache synchronously from the low-res image (16×16 pixels,
        // sub-millisecond) so the first frame shows colors instead of gray.
        if let Some(low_res) = self.inner.best_up_to(id, Resolution::Low) {
            self.grids.seed(&key, Resolution::Low, || {
                compute_art_grid(low_res.bytes, cols, rows)
            });
        }

        let loading = source
            .as_ref()
            .is_none_or(|(source_resolution, _)| *source_resolution != resolution);
        let lookup = self
            .grids
            .get_or_compute(&self.pool, &key, source, move |bytes| {
                compute_art_grid(&bytes, cols, rows)
            });
        let grid = lookup
            .value
            .unwrap_or_else(|| Arc::new(ArtColorGrid::empty(cols, rows)));
        (grid, lookup.stale || loading)
    }

    /// Populate the background prefetch queue with cover art IDs.
    pub fn populate_prefetch_queue(&mut self, cover_art_ids: Vec<CoverArtId>) {
        self.inner.populate_prefetch_queue(cover_art_ids);
    }

    /// Returns the aspect ratio (height / width) of the source image, or 1.0
    /// if the image is not in the cache or the dimensions are unknown.
    pub fn aspect_ratio(&self, cover_art_id: Option<&CoverArtId>) -> f64 {
        cover_art_id
            .and_then(|id| self.inner.best_up_to(id, Resolution::Full))
            .and_then(|art| art.client_data.aspect_ratio)
            .unwrap_or(1.0)
    }

    /// Returns a fixed-size image protocol for rendering via `ratatui_image::Image`.
    ///
    /// Used by the now-playing thumbnail, library thumbnails, and the album
    /// art overlay. `resolution` is the source resolution to request from the
    /// server (`Library` for thumbnails, `Full` for the overlay), and `size`
    /// is the render size in character cells. See [`ProtocolSet::get`] for
    /// how the protocol is built and upgraded. The boolean is `true` while
    /// better data is loading or a rebuild is in flight. Returns `None`
    /// before the first decode completes or when no picker is configured,
    /// so the caller can fall back to half-block rendering.
    pub fn protocol(
        &mut self,
        cover_art_id: Option<&CoverArtId>,
        resolution: Resolution,
        size: Size,
    ) -> Option<(Arc<Protocol>, bool)> {
        let (picker, key, source) = self.protocol_source(cover_art_id, resolution, size)?;
        self.fixed.get(
            &self.pool,
            picker,
            &mut self.next_image_id,
            key,
            resolution,
            source,
        )
    }

    /// Returns a sliced image protocol for scrollable rendering via
    /// `ratatui_image::sliced::SlicedImage`, from library-resolution art.
    ///
    /// Used by the library BelowAlbum art, where `size` is the art area in
    /// character cells. Otherwise like [`Self::protocol`].
    pub fn sliced_protocol(
        &mut self,
        cover_art_id: Option<&CoverArtId>,
        size: Size,
    ) -> Option<(Arc<SlicedProtocol>, bool)> {
        let (picker, key, source) =
            self.protocol_source(cover_art_id, Resolution::Library, size)?;
        self.sliced.get(
            &self.pool,
            picker,
            &mut self.next_image_id,
            key,
            Resolution::Library,
            source,
        )
    }

    /// Demands art for an image protocol and returns what building it needs:
    /// the picker, the protocol's key, and the best bytes available so far.
    /// Returns `None` when there is no art or no picker.
    fn protocol_source(
        &mut self,
        cover_art_id: Option<&CoverArtId>,
        resolution: Resolution,
        size: Size,
    ) -> Option<(Picker, ProtocolKey, Option<SourceBytes>)> {
        let picker = self.protocol_picker.clone()?;
        let id = cover_art_id?;
        let source = self
            .inner
            .get(Some(id), resolution, CachePriority::Visible)
            .map(|art| (art.resolution, art.bytes.clone()));
        Some((picker, (id.clone(), size.width, size.height), source))
    }
}

/// A kind of image protocol that [`ProtocolSet`] can build.
trait ProtocolKind: Sized + Send + 'static {
    /// Builds the protocol for the picker's terminal graphics protocol from
    /// an image already sized to the exact pixel area of `size`.
    ///
    /// `image_id` is a blackbird-managed kitty image id, present exactly
    /// when the picker's protocol is kitty. The kitty protocol is
    /// constructed directly with it, so its terminal image can be reused
    /// across rebuilds and deleted on eviction: kitty is the only protocol
    /// with a persistent terminal-side image store to manage. Other
    /// protocols go through the picker, which embeds their image data inline
    /// per render and has no id to manage.
    fn build(
        picker: &Picker,
        image: DynamicImage,
        size: Size,
        image_id: Option<u32>,
    ) -> Result<Self, String>;
}

impl ProtocolKind for Protocol {
    fn build(
        picker: &Picker,
        image: DynamicImage,
        size: Size,
        image_id: Option<u32>,
    ) -> Result<Self, String> {
        match image_id {
            Some(image_id) => Kitty::new(image, size, image_id, picker.is_tmux())
                .map(Protocol::Kitty)
                .map_err(|e| e.to_string()),
            None => picker
                .new_protocol(image, size, Resize::Fit(None))
                .map_err(|e| e.to_string()),
        }
    }
}

impl ProtocolKind for SlicedProtocol {
    fn build(
        picker: &Picker,
        image: DynamicImage,
        size: Size,
        image_id: Option<u32>,
    ) -> Result<Self, String> {
        match image_id {
            Some(image_id) => Kitty::new(image, size, image_id, picker.is_tmux())
                .map(SlicedProtocol::Kitty)
                .map_err(|e| e.to_string()),
            None => SlicedProtocol::new_with_resize(picker, image, size, Resize::Fit(None))
                .map_err(|e| e.to_string()),
        }
    }
}

/// The image protocols of one kind, with the bookkeeping that keeps the
/// terminal's image store bounded to what is on screen.
///
/// An image protocol transmits its image to the terminal once, then only
/// emits lightweight placeholder cells that reference it by id; the
/// transmitted image persists in the terminal's own store. Without the
/// bookkeeping here, the terminal accumulates an image per distinct (art,
/// size) ever shown until it hits its own storage limit and evicts images
/// that are still on screen, blanking them.
struct ProtocolSet<P> {
    /// The protocols, keyed by `(CoverArtId, width, height)` in character
    /// cells so that different render sizes get distinct protocols.
    cache: DerivedCache<ProtocolKey, P>,
    /// Protocol keys drawn since the last [`Self::begin_frame`]. Protocols
    /// not drawn in the most recent frame are evicted by
    /// [`Self::evict_undrawn`]. Tracked per set because a fixed-size and a
    /// sliced protocol can share a key.
    drawn: HashSet<ProtocolKey>,
    /// The kitty image id assigned to each live protocol, so its terminal
    /// image can be deleted on eviction and overwritten (rather than
    /// duplicated) when the same key is rebuilt at a higher resolution.
    /// Empty unless the picker's protocol is kitty, so no deletions are
    /// written to terminals that don't speak it.
    ids: HashMap<ProtocolKey, u32>,
}

impl<P: ProtocolKind> ProtocolSet<P> {
    fn new(name: &'static str) -> Self {
        Self {
            cache: DerivedCache::new(name),
            drawn: HashSet::new(),
            ids: HashMap::new(),
        }
    }

    fn begin_frame(&mut self) {
        self.drawn.clear();
    }

    /// Returns the protocol for `key`, marking it drawn this frame, with
    /// whether a better one is on its way: `source` is below `resolution`,
    /// the resolution the caller wants, or a rebuild is in flight. The
    /// protocol is decoded from `source` in a background thread; while
    /// better source data is loading, a protocol from the best
    /// currently-available resolution is served and replaced once the better
    /// decode completes. Returns `None` before the first decode completes.
    fn get(
        &mut self,
        pool: &ThreadPool,
        picker: Picker,
        next_image_id: &mut u32,
        key: ProtocolKey,
        resolution: Resolution,
        source: Option<SourceBytes>,
    ) -> Option<(Arc<P>, bool)> {
        self.drawn.insert(key.clone());
        let image_id = (picker.protocol_type() == ProtocolType::Kitty)
            .then(|| alloc_id(&mut self.ids, next_image_id, &key));
        let size = Size {
            width: key.1,
            height: key.2,
        };
        let loading = source
            .as_ref()
            .is_none_or(|(source_resolution, _)| *source_resolution != resolution);
        let lookup = self.cache.get_or_compute(pool, &key, source, move |bytes| {
            let image = decode_centered(&bytes, picker.font_size(), size)?;
            P::build(&picker, image, size, image_id)
        });
        let stale = lookup.stale;
        lookup.value.map(|protocol| (protocol, stale || loading))
    }

    /// Evicts every protocol for the art `id`, queueing deletions of their
    /// terminal images onto `pending`.
    fn evict_art(&mut self, id: &CoverArtId, pending: &mut String, is_tmux: bool) {
        let evicted = self.cache.evict_matching(|(key_id, _, _)| key_id == id);
        forget_protocol_images(pending, &mut self.ids, is_tmux, &evicted);
    }

    /// Evicts every protocol, queueing deletions of their terminal images
    /// onto `pending`.
    fn clear(&mut self, pending: &mut String, is_tmux: bool) {
        let evicted = self.cache.evict_matching(|_| true);
        forget_protocol_images(pending, &mut self.ids, is_tmux, &evicted);
        self.drawn.clear();
    }

    /// Evicts the protocols not drawn in the most recent frame, so
    /// re-entering the viewport rebuilds and re-transmits them, queueing
    /// deletions of their terminal images onto `pending`.
    fn evict_undrawn(&mut self, pending: &mut String, is_tmux: bool) {
        let drawn = &self.drawn;
        let evicted = self.cache.evict_matching(|key| !drawn.contains(key));
        forget_protocol_images(pending, &mut self.ids, is_tmux, &evicted);
    }
}

/// Returns the stable kitty image id for `key`, allocating the next id from
/// `next` on first use. Ids start at 1 (0 is avoided) and never repeat within
/// a session, so a rebuilt protocol reuses its id — the terminal overwrites
/// its image rather than storing a duplicate.
fn alloc_id(ids: &mut HashMap<ProtocolKey, u32>, next: &mut u32, key: &ProtocolKey) -> u32 {
    *ids.entry(key.clone()).or_insert_with(|| {
        *next = next.wrapping_add(1);
        *next
    })
}

/// Queues deletions of the terminal images for `evicted_keys`, removing their
/// ids from `ids`. A key with no assigned id (never rendered) is skipped;
/// deleting an id the terminal never received is a harmless no-op.
fn forget_protocol_images(
    pending: &mut String,
    ids: &mut HashMap<ProtocolKey, u32>,
    is_tmux: bool,
    evicted_keys: &[ProtocolKey],
) {
    for key in evicted_keys {
        if let Some(image_id) = ids.remove(key) {
            pending.push_str(&delete_image_sequence(image_id, is_tmux));
        }
    }
}

/// Decodes encoded image bytes and letterboxes them into the exact pixel
/// area of `size` character cells: scaled to fit (upscaling smaller
/// sources), centered on both axes, and padded with transparency. The
/// result matches the target area exactly, so the protocol performs no
/// further resizing and non-square art renders centered within its slot
/// rather than anchored to the top-left corner (which is where
/// ratatui-image's own resizing pads to).
fn decode_centered(bytes: &[u8], font_size: FontSize, size: Size) -> Result<DynamicImage, String> {
    let target_width = u32::from(size.width) * u32::from(font_size.width);
    let target_height = u32::from(size.height) * u32::from(font_size.height);
    if target_width == 0 || target_height == 0 {
        return Err("the target area is empty".to_string());
    }

    let image = load_from_memory(bytes).map_err(|e| e.to_string())?;
    let scaled = image.resize(target_width, target_height, FilterType::Triangle);

    let mut canvas = RgbaImage::from_pixel(target_width, target_height, Rgba([0, 0, 0, 0]));
    let x = i64::from((target_width - scaled.width()) / 2);
    let y = i64::from((target_height - scaled.height()) / 2);
    imageops::overlay(&mut canvas, &scaled, x, y);
    Ok(DynamicImage::ImageRgba8(canvas))
}

#[cfg(test)]
impl CoverArtCache {
    /// Whether a `cols`×`rows` colour grid of `id` has been asked for since
    /// it was last evicted.
    pub(crate) fn has_grid(&self, id: &CoverArtId, cols: usize, rows: usize) -> bool {
        self.grids.contains(&(id.clone(), cols, rows))
    }
}

/// Helpers for tests that need cover art.
#[cfg(test)]
pub(crate) mod test_support {
    use image::{ExtendedColorType, ImageBuffer, ImageEncoder, Rgba, codecs::png::PngEncoder};

    /// Encodes a solid red PNG of the given dimensions.
    pub(crate) fn red_png(width: u32, height: u32) -> Vec<u8> {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(width, height, Rgba([255, 0, 0, 255]));
        let mut buf = Vec::new();
        PngEncoder::new(&mut buf)
            .write_image(img.as_raw(), width, height, ExtendedColorType::Rgba8)
            .unwrap();
        buf
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, slice, sync::mpsc, thread, time::Instant};

    use blackbird_core::LogicArgs;
    use blackbird_test_support::{MockServer, TestDir};

    use super::{test_support::red_png, *};

    fn key(name: &str) -> ProtocolKey {
        (CoverArtId(name.into()), 4, 4)
    }

    /// Ids are allocated once per key, are stable across repeated lookups,
    /// start at 1 (never 0), and increase monotonically for new keys.
    #[test]
    fn test_alloc_id_stable_and_monotonic() {
        let mut ids = HashMap::new();
        let mut next = 0;
        let (a, b) = (key("a"), key("b"));

        assert_eq!(alloc_id(&mut ids, &mut next, &a), 1);
        assert_eq!(alloc_id(&mut ids, &mut next, &b), 2);
        // The same key keeps its id and allocates nothing new.
        assert_eq!(alloc_id(&mut ids, &mut next, &a), 1);
        assert_eq!(next, 2);
    }

    /// Forgetting a protocol queues a delete for its image id, removes the
    /// id from the map, and skips keys that were never assigned an id.
    #[test]
    fn test_forget_protocol_images() {
        let mut ids = HashMap::new();
        let mut next = 0;
        let k = key("a");
        let image_id = alloc_id(&mut ids, &mut next, &k);

        let mut pending = String::new();
        forget_protocol_images(&mut pending, &mut ids, false, slice::from_ref(&k));
        assert!(pending.contains(&format!("i={image_id}")));
        assert!(pending.contains("a=d,d=I"));
        assert!(!ids.contains_key(&k), "the id is released on delete");

        // A key with no assigned id produces no delete sequence.
        let mut pending = String::new();
        forget_protocol_images(&mut pending, &mut ids, false, &[key("never-rendered")]);
        assert!(pending.is_empty());
    }

    /// A picker for kitty, the protocol whose terminal images are managed.
    fn kitty_picker() -> Picker {
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Kitty);
        picker
    }

    /// Looks up `keys` in `set` through `picker`, with no source data.
    fn draw_keys<P: ProtocolKind>(
        set: &mut ProtocolSet<P>,
        picker: &Picker,
        next_image_id: &mut u32,
        keys: &[&ProtocolKey],
    ) {
        let pool = ThreadPool::new(1);
        for key in keys {
            set.get(
                &pool,
                picker.clone(),
                next_image_id,
                (*key).clone(),
                Resolution::Library,
                None,
            );
        }
    }

    /// A protocol drawn in the most recent frame survives
    /// [`ProtocolSet::evict_undrawn`]; one that wasn't drawn is evicted and
    /// its terminal image deleted. Evicting the art deletes the rest.
    #[test]
    fn test_protocol_set_evicts_undrawn_protocols() {
        let picker = kitty_picker();
        let mut set = ProtocolSet::<Protocol>::new("test protocol");
        let mut next_image_id = 0;
        let (drawn, undrawn) = (key("drawn"), key("undrawn"));
        draw_keys(&mut set, &picker, &mut next_image_id, &[&drawn, &undrawn]);
        let undrawn_id = set.ids[&undrawn];

        set.begin_frame();
        draw_keys(&mut set, &picker, &mut next_image_id, &[&drawn]);
        let mut pending = String::new();
        set.evict_undrawn(&mut pending, false);
        assert!(pending.contains(&format!("i={undrawn_id}")));
        assert!(!set.ids.contains_key(&undrawn));

        let drawn_id = set.ids[&drawn];
        let mut pending = String::new();
        set.evict_art(&drawn.0, &mut pending, false);
        assert!(pending.contains(&format!("i={drawn_id}")));
        assert!(set.ids.is_empty());
    }

    /// Protocols other than kitty are assigned no image ids, so evicting them
    /// writes no kitty deletions to a terminal that doesn't speak kitty.
    #[test]
    fn test_non_kitty_protocols_queue_no_deletes() {
        for protocol_type in [
            ProtocolType::Halfblocks,
            ProtocolType::Sixel,
            ProtocolType::Iterm2,
        ] {
            let mut picker = Picker::halfblocks();
            picker.set_protocol_type(protocol_type);
            let mut set = ProtocolSet::<SlicedProtocol>::new("test protocol");
            let mut next_image_id = 0;
            let (drawn, undrawn) = (key("drawn"), key("undrawn"));
            draw_keys(&mut set, &picker, &mut next_image_id, &[&drawn, &undrawn]);
            assert!(set.ids.is_empty(), "{protocol_type:?} has no image ids");
            assert_eq!(next_image_id, 0);

            set.begin_frame();
            draw_keys(&mut set, &picker, &mut next_image_id, &[&drawn]);
            let mut pending = String::new();
            set.evict_undrawn(&mut pending, false);
            set.evict_art(&drawn.0, &mut pending, false);
            set.clear(&mut pending, false);
            assert!(pending.is_empty(), "{protocol_type:?} queued {pending:?}");
        }
    }

    /// Clearing the cache drops its protocols and queues deletions of their
    /// kitty images.
    #[test]
    fn test_clear_deletes_protocol_images() {
        let (_tx, rx) = mpsc::channel::<CoverArt>();
        let mut cache = CoverArtCache::new(rx, None);
        cache.set_picker(Some(kitty_picker()));
        let id = CoverArtId("art".into());
        cache.protocol(Some(&id), Resolution::Library, Size::new(2, 2));
        cache.sliced_protocol(Some(&id), Size::new(2, 2));

        cache.clear();
        let pending = cache.take_pending_deletes().unwrap_or_default();
        assert!(pending.contains("i=1"));
        assert!(pending.contains("i=2"));
        assert!(cache.fixed.ids.is_empty());
        assert!(cache.sliced.ids.is_empty());
    }

    /// Verifies that the `ratatui-image` dependency can decode images with the
    /// workspace's enabled image formats (jpeg, png, webp, gif) — feature
    /// unification must provide these formats since `image-defaults` is disabled.
    #[test]
    fn test_dependency_image_format_unification() {
        let picker = Picker::halfblocks();
        let png_bytes = red_png(2, 2);
        let dyn_img = load_from_memory(&png_bytes).expect("failed to decode test PNG");
        let size = Size::new(2, 2);
        let protocol = picker
            .new_protocol(dyn_img, size, Resize::Fit(None))
            .expect("failed to create protocol from test image");
        // Just verify it was created — the variant depends on the picker's protocol type.
        let _ = protocol.size();
    }

    /// Verifies that protocol getters are disabled when no picker is
    /// configured (Halfblock mode or before `set_picker` is called).
    #[test]
    fn test_no_picker_disables_protocols() {
        let (_tx, rx) = mpsc::channel::<CoverArt>();
        let dir = TestDir::new();
        let cache_dir = cover_art_cache::create_disk_cache_dir(dir.to_path_buf()).unwrap();
        let mut cache = CoverArtCache::new(rx, Some(cache_dir));
        let id = CoverArtId("art".into());
        assert!(
            cache
                .protocol(Some(&id), Resolution::Library, Size::new(2, 2))
                .is_none()
        );
        assert!(cache.sliced_protocol(Some(&id), Size::new(2, 2)).is_none());
    }

    /// Verifies that non-square art is scaled to fit the slot and centered
    /// on both axes, with transparent letterbox padding.
    #[test]
    fn test_decode_centered_letterboxes_non_square() {
        // 4×2 cells at a 10×20 font is a 40×40 pixel target.
        let font_size = FontSize::new(10, 20);
        let size = Size::new(4, 2);

        // A wide 100×50 image scales to 40×20 and centers vertically.
        let wide = decode_centered(&red_png(100, 50), font_size, size).unwrap();
        let wide = wide.to_rgba8();
        assert_eq!((wide.width(), wide.height()), (40, 40));
        assert_eq!(wide.get_pixel(20, 20)[3], 255, "center is opaque");
        assert_eq!(wide.get_pixel(20, 20)[0], 255, "center is red");
        assert_eq!(wide.get_pixel(0, 20)[3], 255, "fills the full width");
        assert_eq!(wide.get_pixel(20, 4)[3], 0, "top letterbox is transparent");
        assert_eq!(
            wide.get_pixel(20, 36)[3],
            0,
            "bottom letterbox is transparent"
        );

        // A tall 50×100 image scales to 20×40 and centers horizontally.
        let tall = decode_centered(&red_png(50, 100), font_size, size).unwrap();
        let tall = tall.to_rgba8();
        assert_eq!((tall.width(), tall.height()), (40, 40));
        assert_eq!(tall.get_pixel(20, 20)[3], 255, "center is opaque");
        assert_eq!(tall.get_pixel(20, 0)[3], 255, "fills the full height");
        assert_eq!(tall.get_pixel(4, 20)[3], 0, "left letterbox is transparent");
        assert_eq!(
            tall.get_pixel(36, 20)[3],
            0,
            "right letterbox is transparent"
        );

        // A small square image is upscaled to fill the slot exactly.
        let small = decode_centered(&red_png(16, 16), font_size, size).unwrap();
        let small = small.to_rgba8();
        assert_eq!((small.width(), small.height()), (40, 40));
        assert_eq!(small.get_pixel(0, 0)[3], 255, "small sources are upscaled");
    }

    /// Undecodable art, whether disk-cached at low resolution or delivered at
    /// library resolution, is recorded as a failed compute: no grid is cached
    /// for it, and the placeholder returned in its place isn't marked as
    /// loading, so the failing compute isn't retried every frame.
    #[test]
    fn test_undecodable_art_records_a_failure() {
        let server = MockServer::never_responding();
        let (logic, _receivers) = Logic::new(LogicArgs::for_test(server.base_url()));
        let dir = TestDir::new();
        let cache_dir = cover_art_cache::create_disk_cache_dir(dir.to_path_buf()).unwrap();
        let id = CoverArtId("corrupt".into());
        fs::write(cache_dir.thumbnail_path(&id), [1, 2, 3, 4]).unwrap();

        let (tx, rx) = mpsc::channel();
        let mut cache = CoverArtCache::new(rx, Some(cache_dir));
        let key = (id.clone(), 8, 8);

        // The demand creates the entry, which loads the corrupt thumbnail;
        // the next frame's synchronous seed from it fails.
        cache.begin_frame();
        cache.art_grid(Some(&id), 8, 8, Resolution::Library);
        cache.update(&logic);
        cache.begin_frame();
        cache.art_grid(Some(&id), 8, 8, Resolution::Library);
        assert!(!cache.grids.has_value(&key));

        // Corrupt library-resolution art fails in the background.
        tx.send(CoverArt {
            cover_art_id: id.clone(),
            cover_art: Some(vec![5, 6, 7, 8]),
            requested_size: Some(cover_art_cache::LIBRARY_ART_SIZE),
        })
        .unwrap();
        cache.update(&logic);
        let deadline = Instant::now() + Duration::from_secs(5);
        let (grid, loading) = loop {
            cache.update(&logic);
            let (grid, loading) = cache.art_grid(Some(&id), 8, 8, Resolution::Library);
            if !loading || Instant::now() > deadline {
                break (grid, loading);
            }
            thread::sleep(Duration::from_millis(5));
        };
        assert!(!loading, "the failed compute must not be retried");
        assert!(!cache.grids.has_value(&key));
        assert_eq!(grid.colors, ArtColorGrid::empty(8, 8).colors);
    }
}

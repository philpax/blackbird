//! The shared lifecycle for artifacts derived from cover art image data.

use std::{
    collections::HashMap,
    fmt::Debug,
    hash::Hash,
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
};

use blackbird_client_shared::{cover_art_cache::Resolution, thread_pool::ThreadPool};

/// A cache of artifacts derived from encoded cover art bytes in background
/// threads, keyed by `K`.
///
/// Encodes the lifecycle shared by every derived artifact (color grids and
/// image protocols): compute once per key, serve the stale value while a
/// higher-resolution recompute is in flight, never downgrade on late
/// arrivals, remember failures per source resolution so they are not retried
/// every frame, and drop results whose entry was evicted mid-flight.
pub(super) struct DerivedCache<K, V> {
    entries: HashMap<K, DerivedEntry<V>>,
    tx: Sender<ComputeResult<K, V>>,
    rx: Receiver<ComputeResult<K, V>>,
    /// Artifact name for log messages.
    name: &'static str,
}

/// A completed background compute, sent from a worker thread back to the
/// cache to be applied during [`DerivedCache::drain`].
struct ComputeResult<K, V> {
    key: K,
    /// The resolution of the source image the compute ran on.
    source_resolution: Resolution,
    result: Result<V, String>,
}

/// The full lifecycle state of one derived artifact. The first compute often
/// runs from the 16px disk-cache image before better data has loaded, so the
/// source resolution is tracked to recompute when a higher one arrives.
struct DerivedEntry<V> {
    /// The best value computed so far, with the resolution of the source
    /// image it was computed from.
    value: Option<(Arc<V>, Resolution)>,
    /// The source resolution of the in-flight compute, if any.
    computing: Option<Resolution>,
    /// The source resolutions whose computes have failed. A compute from a
    /// failed resolution is not retried; a different resolution becoming the
    /// best available source clears the way for a retry. Tracked per
    /// resolution, so that a failed low-resolution seed and a failed
    /// higher-resolution compute can't take turns clearing each other.
    failed: FailedResolutions,
}

impl<V> Default for DerivedEntry<V> {
    fn default() -> Self {
        Self {
            value: None,
            computing: None,
            failed: FailedResolutions::default(),
        }
    }
}

/// A set of source resolutions whose computes have failed, indexed by
/// [`Resolution`] discriminant.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct FailedResolutions([bool; 3]);

impl FailedResolutions {
    fn insert(&mut self, resolution: Resolution) {
        self.0[resolution as usize] = true;
    }

    fn contains(&self, resolution: Resolution) -> bool {
        self.0[resolution as usize]
    }
}

/// The result of a [`DerivedCache`] lookup.
pub(super) struct Lookup<V> {
    /// The best value computed so far, possibly from a lower resolution than
    /// the best available source. `None` before the first compute completes.
    pub(super) value: Option<Arc<V>>,
    /// `true` while a compute is in flight or a retryable better source is
    /// available than the one the value was computed from.
    pub(super) stale: bool,
}

impl<K, V> DerivedCache<K, V>
where
    K: Clone + Eq + Hash + Debug + Send + 'static,
    V: Send + 'static,
{
    pub(super) fn new(name: &'static str) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            entries: HashMap::new(),
            tx,
            rx,
            name,
        }
    }

    /// Looks up the artifact for `key`, spawning `compute` on `pool` when no
    /// value has been computed yet or `source` is better than the one the
    /// cached value was computed from. The stale value keeps being served
    /// while the recompute runs, so the art doesn't flicker back to the
    /// caller's fallback rendering.
    pub(super) fn get_or_compute(
        &mut self,
        pool: &ThreadPool,
        key: &K,
        source: Option<(Resolution, Arc<[u8]>)>,
        compute: impl FnOnce(Arc<[u8]>) -> Result<V, String> + Send + 'static,
    ) -> Lookup<V> {
        let entry = self.entries.entry(key.clone()).or_default();

        let cached_resolution = entry.value.as_ref().map(|(_, resolution)| *resolution);
        let wants_compute = source.as_ref().is_some_and(|(source_resolution, _)| {
            let better = cached_resolution.is_none_or(|cached| *source_resolution > cached);
            better && !entry.failed.contains(*source_resolution)
        });

        if wants_compute
            && entry.computing.is_none()
            && let Some((source_resolution, bytes)) = source
        {
            entry.computing = Some(source_resolution);
            let key = key.clone();
            let tx = self.tx.clone();
            pool.spawn(move || {
                let _ = tx.send(ComputeResult {
                    key,
                    source_resolution,
                    result: compute(bytes),
                });
            });
        }

        Lookup {
            value: entry.value.as_ref().map(|(value, _)| value.clone()),
            stale: entry.computing.is_some() || wants_compute,
        }
    }

    /// Returns `true` if `key` has been looked up or seeded since it was
    /// last evicted.
    #[cfg(test)]
    pub(super) fn contains(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    /// Seeds `key` with a value computed synchronously on the calling thread
    /// from a `source_resolution` image, used for artifacts cheap enough to
    /// show on the first frame. Does nothing once a value is cached or a
    /// compute from that resolution has failed; a failure is recorded like a
    /// background one, so it is neither cached as a value nor retried.
    pub(super) fn seed(
        &mut self,
        key: &K,
        source_resolution: Resolution,
        compute: impl FnOnce() -> Result<V, String>,
    ) {
        let entry = self.entries.entry(key.clone()).or_default();
        if entry.value.is_some() || entry.failed.contains(source_resolution) {
            return;
        }
        match compute() {
            Ok(value) => entry.value = Some((Arc::new(value), source_resolution)),
            Err(e) => {
                tracing::warn!(
                    "{} compute failed for {key:?} from {source_resolution:?}: {e}",
                    self.name
                );
                entry.failed.insert(source_resolution);
            }
        }
    }

    /// Drains completed computes. Returns `true` if any cached value
    /// changed (failures don't change visual state, so they don't count).
    pub(super) fn drain(&mut self) -> bool {
        let mut changed = false;
        for ComputeResult {
            key,
            source_resolution,
            result,
        } in self.rx.try_iter()
        {
            // Drop results whose entry was evicted while the compute was in
            // flight (or superseded after an evict-and-recreate); accepting
            // them would resurrect a zombie entry.
            let Some(entry) = self.entries.get_mut(&key) else {
                continue;
            };
            if entry.computing != Some(source_resolution) {
                continue;
            }
            entry.computing = None;
            match result {
                Ok(value) => {
                    let dominated = entry
                        .value
                        .as_ref()
                        .is_some_and(|(_, cached)| *cached > source_resolution);
                    if !dominated {
                        changed = true;
                        entry.value = Some((Arc::new(value), source_resolution));
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        "{} compute failed for {key:?} from {source_resolution:?}: {e}",
                        self.name
                    );
                    entry.failed.insert(source_resolution);
                }
            }
        }
        changed
    }

    /// Removes every entry whose key matches the predicate, returning the
    /// removed keys so the caller can release any external resources keyed by
    /// them (e.g. transmitted terminal images).
    pub(super) fn evict_matching(&mut self, matches: impl Fn(&K) -> bool) -> Vec<K> {
        let mut removed = Vec::new();
        self.entries.retain(|key, _| {
            if matches(key) {
                removed.push(key.clone());
                false
            } else {
                true
            }
        });
        removed
    }
}

#[cfg(test)]
mod tests {
    use std::slice;

    use blackbird_core::blackbird_state::CoverArtId;

    use super::*;

    type TestKey = (CoverArtId, u16, u16);

    fn test_key(name: &str) -> TestKey {
        (CoverArtId(name.into()), 10, 10)
    }

    fn test_bytes() -> Arc<[u8]> {
        Arc::from(&[0u8; 4][..])
    }

    fn source(resolution: Resolution) -> Option<(Resolution, Arc<[u8]>)> {
        Some((resolution, test_bytes()))
    }

    /// Looks `key` up without offering a source, so nothing is computed.
    fn cached(cache: &mut DerivedCache<TestKey, u32>, key: &TestKey) -> Lookup<u32> {
        cache.get_or_compute(&ThreadPool::inline(), key, None, |_| {
            panic!("nothing is computed without a source")
        })
    }

    /// A compute is cached once drained, and served on later lookups without
    /// recomputing.
    #[test]
    fn a_computed_value_is_cached() {
        let pool = ThreadPool::inline();
        let mut cache: DerivedCache<TestKey, u32> = DerivedCache::new("test");
        let key = test_key("compute");

        let lookup = cache.get_or_compute(&pool, &key, source(Resolution::Library), |_| Ok(42));
        assert!(lookup.value.is_none());
        assert!(lookup.stale);

        assert!(cache.drain());
        let lookup = cache.get_or_compute(&pool, &key, source(Resolution::Library), |_| {
            panic!("a cached value is not recomputed")
        });
        assert_eq!(lookup.value.as_deref(), Some(&42));
        assert!(!lookup.stale);
    }

    /// A cached lower-resolution value keeps being served while a
    /// higher-resolution recompute runs, and is replaced when it lands.
    #[test]
    fn a_stale_value_is_served_while_upgrading() {
        let pool = ThreadPool::inline();
        let mut cache: DerivedCache<TestKey, u32> = DerivedCache::new("test");
        let key = test_key("upgrade");

        cache.seed(&key, Resolution::Low, || Ok(1));
        let lookup = cache.get_or_compute(&pool, &key, source(Resolution::Full), |_| Ok(2));
        assert_eq!(lookup.value.as_deref(), Some(&1));
        assert!(lookup.stale);

        assert!(cache.drain());
        let lookup = cache.get_or_compute(&pool, &key, source(Resolution::Full), |_| Ok(3));
        assert_eq!(lookup.value.as_deref(), Some(&2));
        assert!(!lookup.stale);
    }

    /// A lower-resolution result landing after a higher-resolution value was
    /// cached doesn't replace it.
    #[test]
    fn a_late_lower_resolution_result_does_not_downgrade() {
        let pool = ThreadPool::inline();
        let mut cache: DerivedCache<TestKey, u32> = DerivedCache::new("test");
        let key = test_key("downgrade");

        cache.get_or_compute(&pool, &key, source(Resolution::Library), |_| Ok(3));
        cache.seed(&key, Resolution::Full, || Ok(5));

        assert!(!cache.drain());
        assert_eq!(cached(&mut cache, &key).value.as_deref(), Some(&5));
    }

    /// A failed compute doesn't report a change (which would force a redraw
    /// and respawn the failing compute in a loop), and isn't retried from the
    /// same source; a better source is computed.
    #[test]
    fn a_failed_compute_is_not_retried_from_the_same_source() {
        let pool = ThreadPool::inline();
        let mut cache: DerivedCache<TestKey, u32> = DerivedCache::new("test");
        let key = test_key("failure");

        cache.get_or_compute(&pool, &key, source(Resolution::Low), |_| {
            Err("decode error".to_string())
        });
        assert!(!cache.drain());

        let lookup = cache.get_or_compute(&pool, &key, source(Resolution::Low), |_| {
            panic!("the failed compute must not be retried")
        });
        assert!(lookup.value.is_none());
        assert!(!lookup.stale);

        let lookup = cache.get_or_compute(&pool, &key, source(Resolution::Library), |_| Ok(1));
        assert!(lookup.stale);
        assert!(cache.drain());
        assert_eq!(cached(&mut cache, &key).value.as_deref(), Some(&1));
    }

    /// A result whose entry was evicted while the compute was in flight is
    /// dropped rather than resurrected.
    #[test]
    fn a_result_for_an_evicted_entry_is_dropped() {
        let pool = ThreadPool::inline();
        let mut cache: DerivedCache<TestKey, u32> = DerivedCache::new("test");
        let key = test_key("evicted");

        cache.get_or_compute(&pool, &key, source(Resolution::Full), |_| Ok(9));
        cache.evict_matching(|_| true);

        assert!(!cache.drain());
        let lookup = cached(&mut cache, &key);
        assert!(lookup.value.is_none());
        assert!(!lookup.stale);
    }

    /// Eviction removes exactly the entries whose keys match, and returns
    /// their keys.
    #[test]
    fn eviction_removes_the_matching_entries() {
        let mut cache: DerivedCache<TestKey, u32> = DerivedCache::new("test");
        let keep = test_key("keep");
        let evict = test_key("evict");
        cache.seed(&keep, Resolution::Low, || Ok(1));
        cache.seed(&evict, Resolution::Low, || Ok(2));

        let removed = cache.evict_matching(|(id, _, _)| *id == evict.0);

        assert_eq!(removed, slice::from_ref(&evict));
        assert_eq!(cached(&mut cache, &keep).value.as_deref(), Some(&1));
        assert!(cached(&mut cache, &evict).value.is_none());
    }

    /// A failed seed caches no value, and is not retried from the same
    /// source, neither synchronously nor in the background.
    #[test]
    fn a_failed_seed_is_not_retried() {
        let pool = ThreadPool::inline();
        let mut cache: DerivedCache<TestKey, u32> = DerivedCache::new("test");
        let key = test_key("seed-failure");

        cache.seed(&key, Resolution::Low, || Err("decode error".to_string()));
        cache.seed(&key, Resolution::Low, || {
            panic!("the seed must not be retried")
        });
        let lookup = cache.get_or_compute(&pool, &key, source(Resolution::Low), |_| {
            panic!("the failed seed must not be retried in the background")
        });
        assert!(lookup.value.is_none());
        assert!(!lookup.stale);
    }

    /// A seed never overwrites a cached value, nor lowers the resolution it
    /// was computed from.
    #[test]
    fn a_seed_keeps_the_cached_value() {
        let pool = ThreadPool::inline();
        let mut cache: DerivedCache<TestKey, u32> = DerivedCache::new("test");
        let key = test_key("seeded");

        cache.seed(&key, Resolution::Library, || Ok(1));
        cache.seed(&key, Resolution::Low, || Ok(2));

        let lookup = cache.get_or_compute(&pool, &key, source(Resolution::Library), |_| {
            panic!("the library-resolution value is cached")
        });
        assert_eq!(lookup.value.as_deref(), Some(&1));
        assert!(!lookup.stale);
    }
}

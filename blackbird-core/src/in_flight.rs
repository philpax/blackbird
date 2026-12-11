//! Deduplication of requests that are in flight.

use std::{
    hash::Hash,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use rustc_hash::FxHashSet;

/// The keys of the requests of one kind that are in flight.
#[derive(Clone)]
pub(crate) struct InFlight<K>(Arc<Mutex<FxHashSet<K>>>);

impl<K> Default for InFlight<K> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl<K: Eq + Hash + Clone> InFlight<K> {
    /// Marks a request for `key` as in flight, unless one already is. The
    /// returned guard should be held by the request until it completes or
    /// fails; dropping it allows the next request for `key`.
    pub fn begin(&self, key: K) -> Option<InFlightGuard<K>> {
        self.keys().insert(key.clone()).then(|| InFlightGuard {
            in_flight: self.clone(),
            key,
        })
    }
}

impl<K> InFlight<K> {
    /// Locks the keys. A poisoned lock means that another request panicked
    /// while holding it; every change to the set is a single insertion or
    /// removal, so it is still consistent, and the requests carry on.
    fn keys(&self) -> MutexGuard<'_, FxHashSet<K>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A request in flight. See [`InFlight::begin`].
pub(crate) struct InFlightGuard<K: Eq + Hash> {
    in_flight: InFlight<K>,
    key: K,
}

impl<K: Eq + Hash> Drop for InFlightGuard<K> {
    fn drop(&mut self) {
        self.in_flight.keys().remove(&self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_request_for_the_same_key_waits_for_the_first() {
        let in_flight = InFlight::default();
        let guard = in_flight.begin("a").expect("nothing is in flight");
        assert!(in_flight.begin("a").is_none());
        assert!(in_flight.begin("b").is_some());

        drop(guard);
        assert!(in_flight.begin("a").is_some());
    }
}

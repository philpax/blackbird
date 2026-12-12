//! Data fetched for the playing track, such as its lyrics or similar songs:
//! when to fetch it, and what was fetched.

use blackbird_core::blackbird_state::TrackId;

/// What a [`PerTrack`] has for a track.
#[derive(Debug, PartialEq)]
pub enum ForTrack<'a, T> {
    /// The track's data is being fetched, or is about to be: the state holds
    /// another track's.
    Loading,
    /// The track's data.
    Loaded(&'a T),
    /// No track is playing.
    NoTrack,
}

// Derived `Clone` and `Copy` would require `T: Copy`, which a reference
// doesn't need.
impl<T> Clone for ForTrack<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for ForTrack<'_, T> {}

/// The data of one track: the playing track's, once it has been requested
/// for it.
///
/// A frontend asks [`wants_fetch`](Self::wants_fetch) for the playing track
/// whenever it shows the data, and reads it through [`get`](Self::get),
/// which never returns another track's. The data is kept until another
/// track's is fetched, so a track that starts again (replayed, or repeated)
/// isn't fetched again.
#[derive(Debug)]
pub struct PerTrack<T> {
    /// The track whose data is loaded or being loaded.
    track_id: Option<TrackId>,
    /// The loaded data, or `None` while it is being fetched.
    data: Option<T>,
}

impl<T> Default for PerTrack<T> {
    fn default() -> Self {
        Self {
            track_id: None,
            data: None,
        }
    }
}

impl<T> PerTrack<T> {
    /// Returns whether the data should be fetched for `playing`, which is
    /// when none is loaded or loading for it, and if so marks the fetch as in
    /// flight, dropping the data held.
    pub fn wants_fetch(&mut self, playing: &TrackId) -> bool {
        if self.track_id.as_ref() == Some(playing) {
            return false;
        }
        self.track_id = Some(playing.clone());
        self.data = None;
        true
    }

    /// The track whose data is loaded or being fetched.
    pub fn track_id(&self) -> Option<&TrackId> {
        self.track_id.as_ref()
    }

    /// Takes `data`, fetched for `track_id`, if it is the track being
    /// fetched for; a stale response for an earlier track is ignored.
    /// Returns whether the data was taken.
    pub fn on_loaded(&mut self, track_id: &TrackId, data: T) -> bool {
        if self.track_id.as_ref() != Some(track_id) || self.data.is_some() {
            return false;
        }
        self.data = Some(data);
        true
    }

    /// What is known of the data of `track_id`, the playing track.
    pub fn get(&self, track_id: Option<&TrackId>) -> ForTrack<'_, T> {
        let Some(track_id) = track_id else {
            return ForTrack::NoTrack;
        };
        match &self.data {
            Some(data) if self.track_id.as_ref() == Some(track_id) => ForTrack::Loaded(data),
            _ => ForTrack::Loading,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str) -> TrackId {
        TrackId(id.into())
    }

    /// A track's data is fetched once, whatever asks for it, and a track
    /// starting again doesn't fetch it again.
    #[test]
    fn a_track_is_fetched_once() {
        let mut state = PerTrack::default();
        assert!(state.wants_fetch(&track("a")));
        assert!(!state.wants_fetch(&track("a")));
        assert_eq!(state.get(Some(&track("a"))), ForTrack::Loading);
        state.on_loaded(&track("a"), 1);
        assert!(!state.wants_fetch(&track("a")));
        assert_eq!(state.get(Some(&track("a"))), ForTrack::Loaded(&1));
        assert!(state.wants_fetch(&track("b")));
    }

    /// Data held for one track is never given out for another, even before
    /// the other's fetch has started.
    #[test]
    fn another_tracks_data_is_not_given_out() {
        let mut state = PerTrack::default();
        state.wants_fetch(&track("a"));
        state.on_loaded(&track("a"), 1);
        assert_eq!(state.get(Some(&track("b"))), ForTrack::Loading);
        assert_eq!(state.get(None), ForTrack::NoTrack);
    }

    /// A response for a track that is no longer being fetched for is
    /// ignored.
    #[test]
    fn a_stale_response_is_ignored() {
        let mut state = PerTrack::default();
        state.wants_fetch(&track("a"));
        state.wants_fetch(&track("b"));
        assert!(!state.on_loaded(&track("a"), 1));
        assert_eq!(state.get(Some(&track("b"))), ForTrack::Loading);
        assert!(state.on_loaded(&track("b"), 2));
        assert_eq!(state.get(Some(&track("b"))), ForTrack::Loaded(&2));
    }
}

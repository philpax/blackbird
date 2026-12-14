//! Profiling of how long tracks take to load.
//!
//! The steps between a track being requested and it playing are logged at the
//! debug level under [`PROFILE_TARGETS`], which a frontend can write to a file
//! of their own. In order, a track that isn't cached goes through:
//!
//! 1. `play requested`: the queue was prepared around the track.
//! 2. `play scheduled`: the track became the queue target, and its audio was
//!    found to be cached, or a download of it was started.
//! 3. `request sent`: the download began. Requests are logged whatever they are
//!    for, as the others compete with it.
//! 4. `download playable`: enough of the audio arrived to play the track, which
//!    was sent to the playback thread if it is the target. Not every format can
//!    be played early; see [`crate::audio_buffer`].
//! 5. `track decoded` and `track loaded`: the playback thread opened the audio
//!    and made it the current track.
//! 6. `track started`: the main thread learned of it, which ends the wait shown
//!    to the user.
//! 7. `track audible`: the audio device has consumed some of the track.
//! 8. `request finished` and `download applied`: the rest of the audio arrived,
//!    and was cached. If the track couldn't be played early, this comes before
//!    the playback thread opens it. A download that is no longer wanted ends
//!    with `download cancelled` instead.
use blackbird_subsonic as bs;

/// The log target of the steps of loading a track.
pub(crate) const PROFILE_TARGET: &str = "blackbird::profile";

/// The log targets that profiling is logged under: the steps of loading a
/// track, and the requests made to the server.
pub const PROFILE_TARGETS: [&str; 2] = [PROFILE_TARGET, bs::PROFILE_TARGET];

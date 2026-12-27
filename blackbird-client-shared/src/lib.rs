//! The frontend-agnostic layer shared by blackbird frontends: configuration,
//! styles, the cover art byte cache, the data fetched for the playing track
//! (lyrics and the like), the layout of virtualised lists, media controls,
//! and the small helpers every frontend needs.

/// How much one volume step changes the volume by, as a fraction of full
/// volume.
pub const VOLUME_STEP: f32 = 0.05;

/// Seek step in seconds, for keyboard seeks.
pub const SEEK_STEP_SECS: i64 = 5;

pub mod config;
pub mod cover_art_cache;
pub mod group_layout;
pub mod library_scroll;
pub mod lyrics;
pub mod per_track;
pub mod style;
pub mod thread_pool;

#[cfg(feature = "media-controls")]
pub mod controls;
#[cfg(feature = "media-controls")]
pub mod cover_file;

/// Direction of cycling through an ordered list of values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Backward,
}

/// Returns the value adjacent to `current` in `values`, wrapping around at
/// either end. If `current` isn't in `values`, returns the first element.
pub fn cycle<T: Copy + PartialEq>(values: &[T], current: T, direction: Direction) -> T {
    let len = values.len();
    let idx = values.iter().position(|v| *v == current).unwrap_or(0);
    let next = match direction {
        Direction::Forward => (idx + 1) % len,
        Direction::Backward => (idx + len - 1) % len,
    };
    values[next]
}

pub fn load_icon() -> image::RgbaImage {
    image::load_from_memory(include_bytes!("../assets/icon.png"))
        .expect("failed to load embedded icon")
        .to_rgba8()
}

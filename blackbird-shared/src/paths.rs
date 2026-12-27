//! Platform-specific directory resolution for blackbird.
//!
//! Uses the `etcetera` crate's app strategy: the XDG base directories on
//! Linux and macOS, and Known Folders on Windows.
use std::path::{Path, PathBuf};

use etcetera::AppStrategy as _;

use crate::hash::stable_hash;

fn app_strategy() -> impl etcetera::AppStrategy {
    etcetera::choose_app_strategy(etcetera::AppStrategyArgs {
        top_level_domain: "me".to_string(),
        author: "philpax".to_string(),
        app_name: "blackbird".to_string(),
    })
    .expect("failed to resolve home directory")
}

/// Returns the platform-specific configuration directory for the application.
///
/// - Linux and macOS: `$XDG_CONFIG_HOME/blackbird` (typically
///   `~/.config/blackbird`).
/// - Windows: `{FOLDERID_RoamingAppData}/philpax/blackbird/config`.
pub fn config_dir() -> PathBuf {
    app_strategy().config_dir()
}

/// Returns the platform-specific cache directory for the application.
///
/// - Linux and macOS: `$XDG_CACHE_HOME/blackbird` (typically
///   `~/.cache/blackbird`).
/// - Windows: `{FOLDERID_LocalAppData}/philpax/blackbird/cache`.
pub fn cache_dir() -> PathBuf {
    app_strategy().cache_dir()
}

pub fn library_cache_dir() -> PathBuf {
    cache_dir().join("library")
}

/// The directory of the cached album art, holding one directory per server;
/// see [`server_dir`].
pub fn album_art_cache_dir() -> PathBuf {
    cache_dir().join("album-art-cache")
}

/// The directory of the playing track's cover, for programs that show what is
/// playing.
pub fn now_playing_cover_dir() -> PathBuf {
    cache_dir().join("now-playing")
}

/// The directory in `root` for what is cached from the server at
/// `base_url`, for data that the server's ids name, which another server's
/// same ids may not. Named after a stable hash of the URL, so that the name
/// is always a valid file name.
pub fn server_dir(root: &Path, base_url: &str) -> PathBuf {
    root.join(format!("{:016x}", stable_hash(base_url.bytes())))
}

/// Returns the platform-specific data directory for the application (used for logs).
///
/// - Linux and macOS: `$XDG_DATA_HOME/blackbird` (typically
///   `~/.local/share/blackbird`).
/// - Windows: `{FOLDERID_RoamingAppData}/philpax/blackbird/data`.
pub fn data_dir() -> PathBuf {
    app_strategy().data_dir()
}

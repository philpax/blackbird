//! The TUI's configuration, read from `config.toml`.
//!
//! The TUI config embeds the sections every frontend shares
//! ([`blackbird_client_shared::config::Config`]) with `#[serde(flatten)]` and
//! adds the sections and fields only the TUI uses, following the convention in
//! `CONTRIBUTING.md`. The most used shared sections have accessors on
//! [`Config`] (`config.sidebar()`, `config.shared_layout()`), and the rest are
//! reached through the embedding field (`config.shared.server`). Unknown keys,
//! such as settings only another frontend uses, are preserved via `#[serde(flatten)]` catch-all fields, so saving the
//! config doesn't lose them.
use std::path::Path;

use blackbird_client_shared::{config as shared, style::Style};
use blackbird_core as bc;
use serde::{Deserialize, Serialize};

/// The TUI's configuration: the shared sections plus [`General`].
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct Config {
    pub general: General,
    /// The shared sections, with the TUI's [`Layout`] as the layout section.
    #[serde(flatten)]
    pub shared: shared::Config<Layout>,
    /// Catch-all for unknown top-level sections.
    #[serde(flatten)]
    pub extra: toml::Table,
}

/// Controls how album art is rendered in the TUI.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AlbumArtProtocol {
    /// Use a graphics protocol (Kitty/iTerm2/Sixel) if detected, otherwise
    /// fall back to the existing half-block rendering.
    #[default]
    Auto,
    /// Always use ratatui-image, which uses a graphics protocol if detected
    /// and otherwise renders full-resolution half-blocks (higher fidelity
    /// than the existing quantized 4×4 / 16-row grids).
    Image,
    /// Always use the existing hand-rolled half-block rendering.
    Halfblock,
}

/// TUI layout configuration, extending the shared [`shared::Layout`] with
/// TUI-specific fields.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Layout {
    /// Use the terminal's native background color instead of the configured one.
    pub use_terminal_background: bool,
    /// Controls how album art is rendered (graphics protocol vs. half-blocks).
    pub album_art_protocol: AlbumArtProtocol,
    /// Width of the sidebar in terminal columns, when visible. The key was
    /// renamed from `lyrics_sidebar_width`, which still parses.
    #[serde(alias = "lyrics_sidebar_width")]
    pub sidebar_width: u16,
    /// Width of the settings sidebar (the settings list) in columns.
    pub settings_sidebar_width: u16,
    /// Whether the inline lyrics overlay shows at the bottom of the content
    /// area whenever synced lyrics are available, independently of the
    /// sidebar.
    pub show_inline_lyrics: bool,
    /// Shared layout settings.
    #[serde(flatten)]
    pub shared: shared::Layout,
    /// Catch-all for unknown layout fields.
    #[serde(flatten)]
    pub extra: toml::Table,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            use_terminal_background: false,
            album_art_protocol: AlbumArtProtocol::default(),
            sidebar_width: 30,
            settings_sidebar_width: 40,
            show_inline_lyrics: false,
            shared: shared::Layout::default(),
            extra: toml::Table::new(),
        }
    }
}

/// Accessors for the sections and settings that are reached through the
/// embedded shared config, so that call sites name the setting rather than
/// the path of structs it is nested in.
impl Config {
    /// The colours used to draw the UI.
    pub fn style(&self) -> &Style {
        &self.shared.style
    }

    pub fn style_mut(&mut self) -> &mut Style {
        &mut self.shared.style
    }

    /// The TUI's layout section.
    pub fn layout(&self) -> &Layout {
        &self.shared.layout
    }

    pub fn layout_mut(&mut self) -> &mut Layout {
        &mut self.shared.layout
    }

    /// The layout settings every frontend shares.
    pub fn shared_layout(&self) -> &shared::Layout {
        &self.shared.layout.shared
    }

    #[cfg(test)]
    pub fn shared_layout_mut(&mut self) -> &mut shared::Layout {
        &mut self.shared.layout.shared
    }

    /// The sidebar settings.
    pub fn sidebar(&self) -> &shared::SidebarSettings {
        &self.shared.layout.shared.sidebar
    }

    pub fn sidebar_mut(&mut self) -> &mut shared::SidebarSettings {
        &mut self.shared.layout.shared.sidebar
    }
}

impl Config {
    /// Saves the config to `path`. A failure is logged rather than returned,
    /// as it must not interrupt the session.
    pub fn save_to(&self, path: &Path) {
        if let Err(e) = blackbird_shared::config::save_to(path, self) {
            tracing::error!("failed to {e}");
        }
    }

    /// The settings for connecting to the configured server.
    pub fn server_settings(&self) -> bc::ServerSettings {
        bc::ServerSettings {
            base_url: self.shared.server.base_url.clone(),
            username: self.shared.server.username.clone(),
            password: self.shared.server.password.clone(),
            transcode: self.shared.server.transcode,
        }
    }

    /// The configured audio settings.
    pub fn audio_settings(&self) -> bc::AudioSettings {
        bc::AudioSettings {
            volume: self.general.volume,
            replaygain: bc::ReplayGainSettings {
                enabled: self.shared.playback.apply_replaygain,
                preamp_db: self.shared.playback.replaygain_preamp_db,
            },
        }
    }
}

/// General TUI settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct General {
    pub volume: f32,
    pub tick_rate_ms: u64,
    /// Catch-all for unknown fields.
    #[serde(flatten)]
    pub extra: toml::Table,
}

impl Default for General {
    fn default() -> Self {
        Self {
            volume: 1.0,
            tick_rate_ms: 100,
            extra: toml::Table::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config with a value for every field of every section, plus unknown
    /// keys wherever a catch-all preserves them. Every float is exactly
    /// representable as an `f32`, so values survive the roundtrip unchanged.
    const FULL_CONFIG: &str = r#"
top_level_unknown = "kept"

[general]
volume = 0.75
tick_rate_ms = 50
window_width = 1280

[style.general]
background = [0.015625, 0.5, 0.25]
text = [0.03125, 0.5, 0.25]
dim = [0.40625, 0.5, 0.25]

[style.library]
album = [0.046875, 0.5, 0.25]
album_length = [0.0625, 0.5, 0.25]
album_year = [0.078125, 0.5, 0.25]
track_number = [0.09375, 0.5, 0.25]
track_length = [0.109375, 0.5, 0.25]
track_name = [0.125, 0.5, 0.25]
track_name_hovered = [0.140625, 0.5, 0.25]
track_name_playing = [0.15625, 0.5, 0.25]
track_duration = [0.171875, 0.5, 0.25]
border = [0.1875, 0.5, 0.25]

[style.sidebar]
lyrics_text = [0.203125, 0.5, 0.25]
lyrics_timestamp = [0.21875, 0.5, 0.25]
similar_text = [0.234375, 0.5, 0.25]
lyrics_border = [0.25, 0.5, 0.25]
similar_border = [0.265625, 0.5, 0.25]
queue_border = [0.28125, 0.5, 0.25]

[style.now_playing]
text = [0.296875, 0.5, 0.25]
track_name = [0.3125, 0.5, 0.25]
track_name_playing = [0.328125, 0.5, 0.25]
duration = [0.34375, 0.5, 0.25]
border = [0.359375, 0.5, 0.25]

[style.panels]
border = [0.375, 0.5, 0.25]
search_highlight = [0.390625, 0.5, 0.25]

[layout]
use_terminal_background = true
album_art_protocol = "halfblock"
sidebar_width = 42
settings_sidebar_width = 50
show_inline_lyrics = true
album_art_style = "below_album"
album_spacing = 2
scroll_multiplier = 25.0
lyrics_display = "right"

[layout.sidebar]
enabled = false
position = "left"
components = ["queue", "lyrics", "similar_songs"]
similar_songs_count = 35
heights = [0.5, 0.25, 0.25]

[server]
base_url = "https://music.example.com"
username = "listener"
password = "hunter2"
transcode = true

[last_playback]
track_id = "track-123"
track_position_secs = 93.5
playback_mode = "LikedGroupShuffle"
sort_order = "RecentlyAdded"

[playback]
apply_replaygain = false
replaygain_preamp_db = 4.5

[keybindings]
play = "space"
"#;

    /// Loading a config and saving it again writes back exactly the keys and
    /// values that were read, in the same sections, including keys only the
    /// catch-alls know about.
    #[test]
    fn loading_then_saving_preserves_every_key() {
        let config: Config = toml::from_str(FULL_CONFIG).unwrap();
        let saved = toml::to_string(&config).unwrap();

        let read: toml::Table = toml::from_str(FULL_CONFIG).unwrap();
        let written: toml::Table = toml::from_str(&saved).unwrap();
        assert_eq!(read, written, "saved config:\n{saved}");

        let reloaded: Config = toml::from_str(&saved).unwrap();
        assert_eq!(config, reloaded);
    }

    /// The fixture really does set every field: none of them is left at its
    /// default, so the roundtrip above can't pass by writing defaults back.
    #[test]
    fn full_config_sets_every_field() {
        let config: Config = toml::from_str(FULL_CONFIG).unwrap();
        let default = Config::default();
        assert_ne!(config.general.volume, default.general.volume);
        assert_ne!(config.general.tick_rate_ms, default.general.tick_rate_ms);
        assert_ne!(
            config.layout().use_terminal_background,
            default.layout().use_terminal_background
        );
        assert_ne!(
            config.layout().album_art_protocol,
            default.layout().album_art_protocol
        );
        assert_ne!(
            config.layout().sidebar_width,
            default.layout().sidebar_width
        );
        assert_ne!(
            config.layout().settings_sidebar_width,
            default.layout().settings_sidebar_width
        );
        assert_ne!(
            config.layout().show_inline_lyrics,
            default.layout().show_inline_lyrics
        );
        assert_ne!(
            config.shared_layout().album_art_style,
            default.shared_layout().album_art_style
        );
        assert_ne!(
            config.shared_layout().album_spacing,
            default.shared_layout().album_spacing
        );
        assert_ne!(
            config.shared_layout().scroll_multiplier,
            default.shared_layout().scroll_multiplier
        );
        assert_ne!(config.sidebar().enabled, default.sidebar().enabled);
        assert_ne!(config.sidebar().position, default.sidebar().position);
        assert_ne!(
            config.sidebar().components(),
            default.sidebar().components()
        );
        assert_ne!(
            config.sidebar().similar_songs_count,
            default.sidebar().similar_songs_count
        );
        assert_ne!(config.sidebar().heights(), default.sidebar().heights());
        assert_ne!(config.shared.server, default.shared.server);
        assert_ne!(
            config.shared.last_playback.track_id,
            default.shared.last_playback.track_id
        );
        assert_ne!(
            config.shared.last_playback.track_position_secs,
            default.shared.last_playback.track_position_secs
        );
        assert_ne!(
            config.shared.last_playback.playback_mode,
            default.shared.last_playback.playback_mode
        );
        assert_ne!(
            config.shared.last_playback.sort_order,
            default.shared.last_playback.sort_order
        );
        assert_ne!(
            config.shared.playback.apply_replaygain,
            default.shared.playback.apply_replaygain
        );
        assert_ne!(
            config.shared.playback.replaygain_preamp_db,
            default.shared.playback.replaygain_preamp_db
        );
        for field in blackbird_client_shared::style::GROUPS
            .iter()
            .flat_map(|group| group.fields)
        {
            assert!(
                !field.is_default(config.style()),
                "{} is left at its default",
                field.label
            );
        }
    }

    #[test]
    fn config_roundtrip() {
        let config = Config::default();
        let toml_str = toml::to_string(&config).unwrap();
        // Should not contain duplicate [layout] sections.
        assert_eq!(
            toml_str.matches("[layout]").count(),
            1,
            "expected exactly one [layout] section, got:\n{toml_str}"
        );
        // Should roundtrip cleanly.
        let parsed: Config = toml::from_str(&toml_str).unwrap();
        assert_eq!(config, parsed);
    }

    #[test]
    fn config_roundtrip_with_tui_field() {
        let mut config = Config::default();
        config.layout_mut().use_terminal_background = true;
        let toml_str = toml::to_string(&config).unwrap();
        assert!(toml_str.contains("use_terminal_background = true"));
        let parsed: Config = toml::from_str(&toml_str).unwrap();
        assert_eq!(config, parsed);
    }

    #[test]
    fn config_preserves_unknown_layout_fields() {
        let toml_str = r#"
[layout]
lyrics_display = "right"
use_terminal_background = false
another_frontends_field = 42
"#;
        let config: Config = toml::from_str(toml_str).unwrap();
        // `lyrics_display` is an obsolete key, now an unknown field that
        // must be preserved in the catch-all rather than erroring.
        assert_eq!(
            config.layout().extra.get("lyrics_display"),
            Some(&toml::Value::String("right".to_string()))
        );
        assert!(!config.layout().use_terminal_background);
        // The unknown field should be preserved in the catch-all.
        assert_eq!(
            config.layout().extra.get("another_frontends_field"),
            Some(&toml::Value::Integer(42))
        );
        // And it roundtrips.
        let re_serialized = toml::to_string(&config).unwrap();
        assert!(re_serialized.contains("another_frontends_field = 42"));
    }

    #[test]
    fn config_roundtrip_with_album_art_protocol() {
        for protocol in [
            AlbumArtProtocol::Auto,
            AlbumArtProtocol::Image,
            AlbumArtProtocol::Halfblock,
        ] {
            let mut config = Config::default();
            config.layout_mut().album_art_protocol = protocol;
            let toml_str = toml::to_string(&config).unwrap();
            let parsed: Config = toml::from_str(&toml_str).unwrap();
            assert_eq!(config, parsed, "roundtrip failed for {protocol:?}");
        }
    }

    #[test]
    fn config_preserves_album_art_protocol() {
        let toml_str = r#"
[layout]
album_art_protocol = "image"
"#;
        let config: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(config.layout().album_art_protocol, AlbumArtProtocol::Image);
    }

    #[test]
    fn config_roundtrip_sidebar_width() {
        let mut config = Config::default();
        config.layout_mut().sidebar_width = 42;
        let toml_str = toml::to_string(&config).unwrap();
        assert!(toml_str.contains("sidebar_width = 42"));
        let parsed: Config = toml::from_str(&toml_str).unwrap();
        assert_eq!(config, parsed);
    }

    #[test]
    fn config_sidebar_width_defaults_to_30() {
        let toml_str = r#"
[layout]
"#;
        let config: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(config.layout().sidebar_width, 30);
    }

    #[test]
    fn config_parses_legacy_lyrics_sidebar_width() {
        // Old configs use `lyrics_sidebar_width`; it should alias into the
        // renamed `sidebar_width` field.
        let toml_str = r#"
[layout]
lyrics_sidebar_width = 42
"#;
        let config: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(config.layout().sidebar_width, 42);
    }

    #[test]
    fn config_parses_legacy_show_inline_lyrics() {
        // `show_inline_lyrics` lives in `[layout]` next to obsolete keys; it
        // should parse into the explicit field (not the catch-all) so the TUI
        // honours it.
        let toml_str = r#"
[layout]
lyrics_display = "right"
show_inline_lyrics = true
"#;
        let config: Config = toml::from_str(toml_str).unwrap();
        // `lyrics_display` is obsolete and preserved as an unknown field.
        assert_eq!(
            config.layout().extra.get("lyrics_display"),
            Some(&toml::Value::String("right".to_string()))
        );
        assert!(config.layout().show_inline_lyrics);
        // And it roundtrips through the field, not the catch-all.
        let re_serialized = toml::to_string(&config).unwrap();
        assert!(re_serialized.contains("show_inline_lyrics = true"));
    }

    #[test]
    fn config_defaults_show_inline_lyrics_off() {
        let config = Config::default();
        assert!(!config.layout().show_inline_lyrics);
    }
}

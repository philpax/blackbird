//! Configuration sections shared by every frontend.
//!
//! All frontends read the same `config.toml`. A frontend embeds [`Config`]
//! in its own config type with `#[serde(flatten)]`, alongside the sections
//! only it uses; see `CONTRIBUTING.md` for the convention.
use std::time::Duration;

use blackbird_core::{
    AudioSettings, PlaybackMode, ReplayGainSettings, SortOrder, TrackAndPosition,
    blackbird_state::TrackId,
};
use blackbird_shared::config::Server;
use serde::{Deserialize, Serialize};

use crate::style::Style;

/// Controls how album art is displayed in the library view.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AlbumArtStyle {
    /// Small thumbnail to the left of the artist/album header.
    #[default]
    LeftOfAlbum,
    /// Large image below the header, to the left of the track list.
    BelowAlbum,
}

/// An enum with a fixed set of variants, each with a human-readable label, so
/// that settings UIs can list and cycle through its values.
pub trait EnumerableEnum: Copy + PartialEq + 'static {
    /// All variants, in display and cycle order.
    const ALL: &'static [Self];
    /// A human-readable label for the variant.
    fn as_str(&self) -> &'static str;
}

// The core's enums keep their own lists and labels, as the core can't depend
// on this crate; these impls expose them to the UI through the same trait.
impl EnumerableEnum for PlaybackMode {
    const ALL: &'static [PlaybackMode] = &PlaybackMode::ALL;

    fn as_str(&self) -> &'static str {
        PlaybackMode::as_str(self)
    }
}

impl EnumerableEnum for SortOrder {
    const ALL: &'static [SortOrder] = &SortOrder::ALL;

    fn as_str(&self) -> &'static str {
        SortOrder::as_str(self)
    }
}

impl EnumerableEnum for AlbumArtStyle {
    const ALL: &'static [AlbumArtStyle] = &[AlbumArtStyle::LeftOfAlbum, AlbumArtStyle::BelowAlbum];

    fn as_str(&self) -> &'static str {
        match self {
            AlbumArtStyle::LeftOfAlbum => "left of album",
            AlbumArtStyle::BelowAlbum => "below album",
        }
    }
}

/// A component that can be shown in the current-track sidebar.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SidebarComponent {
    /// The lyrics for the currently playing track.
    Lyrics,
    /// Songs similar to the currently playing track, from the server's
    /// OpenSubsonic surface.
    SimilarSongs,
    /// The playback queue, showing tracks before and after the current track.
    Queue,
}

impl EnumerableEnum for SidebarComponent {
    const ALL: &'static [SidebarComponent] = &[
        SidebarComponent::Lyrics,
        SidebarComponent::SimilarSongs,
        SidebarComponent::Queue,
    ];

    fn as_str(&self) -> &'static str {
        match self {
            SidebarComponent::Lyrics => "lyrics",
            SidebarComponent::SimilarSongs => "similar songs",
            SidebarComponent::Queue => "queue",
        }
    }
}

/// Which side the current-track sidebar sits on. The sidebar's *existence* is
/// controlled by `SidebarSettings::enabled`; this only records its side.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SidebarPosition {
    /// Sidebar on the left of the library.
    Left,
    /// Sidebar on the right of the library.
    #[default]
    Right,
}

impl EnumerableEnum for SidebarPosition {
    const ALL: &'static [SidebarPosition] = &[SidebarPosition::Left, SidebarPosition::Right];

    fn as_str(&self) -> &'static str {
        match self {
            SidebarPosition::Left => "left",
            SidebarPosition::Right => "right",
        }
    }
}

/// Settings for the current-track sidebar.
///
/// The sidebar's existence is controlled by [`Self::enabled`]; [`SidebarPosition`]
/// only records which side it sits on.
///
/// The component list and their proportional heights are private so that
/// they always stay in step: each component appears at most once, there is
/// exactly one height per component, and changing the number of components
/// rebalances the heights to equal shares.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(from = "SidebarSettingsFile")]
pub struct SidebarSettings {
    /// Whether the sidebar is visible.
    pub enabled: bool,
    /// Which side the sidebar sits on.
    pub position: SidebarPosition,
    /// The ordered list of components shown in the sidebar, top to bottom.
    /// An empty list renders a placeholder.
    components: Vec<SidebarComponent>,
    /// The number of similar songs to request from the server.
    pub similar_songs_count: usize,
    /// The proportional height of each component, in the same order as
    /// `components`. Values are fractions of the sidebar height summing to 1.
    heights: Vec<f32>,
}

impl Default for SidebarSettings {
    fn default() -> Self {
        let components = vec![SidebarComponent::Lyrics, SidebarComponent::SimilarSongs];
        Self {
            enabled: true,
            position: SidebarPosition::default(),
            heights: equal_shares(components.len()),
            components,
            similar_songs_count: 20,
        }
    }
}

impl SidebarSettings {
    /// The smallest share of the sidebar a component can be dragged down to.
    const MIN_HEIGHT: f32 = 0.05;

    /// The components shown in the sidebar, top to bottom.
    pub fn components(&self) -> &[SidebarComponent] {
        &self.components
    }

    /// The proportional height of each component, in the same order as
    /// [`Self::components`]. The values are positive and sum to 1.
    pub fn heights(&self) -> &[f32] {
        &self.heights
    }

    /// Replaces the component list, keeping the first of any repeated
    /// component. Reordering keeps each position's height; adding or
    /// removing components rebalances the heights to equal shares.
    pub fn set_components(&mut self, mut components: Vec<SidebarComponent>) {
        dedup_keeping_first(&mut components, |&c| c);
        if components.len() != self.components.len() {
            self.heights = equal_shares(components.len());
        }
        self.components = components;
    }

    /// Moves the boundary below component `boundary` to `fraction` of the
    /// sidebar height (0 at the top, 1 at the bottom), resizing the two
    /// components on either side of it. Each component keeps at least
    /// [`Self::MIN_HEIGHT`] of the sidebar.
    pub fn move_boundary(&mut self, boundary: usize, fraction: f32) {
        let heights = &mut self.heights;
        if boundary + 1 >= heights.len() {
            return;
        }
        let max_height = 1.0 - Self::MIN_HEIGHT;
        let current: f32 = heights[..=boundary].iter().sum();
        let delta = fraction.clamp(0.0, 1.0) - current;
        heights[boundary] = (heights[boundary] + delta).clamp(Self::MIN_HEIGHT, max_height);
        heights[boundary + 1] = (heights[boundary + 1] - delta).clamp(Self::MIN_HEIGHT, max_height);
        let sum: f32 = heights.iter().sum();
        if sum > 0.0 {
            for h in heights.iter_mut() {
                *h /= sum;
            }
        }
    }
}

/// Equal shares of the sidebar height for `count` components, summing to
/// exactly 1.
fn equal_shares(count: usize) -> Vec<f32> {
    if count == 0 {
        return Vec::new();
    }
    let share = 1.0 / count as f32;
    let mut heights = vec![share; count];
    // Fold the accumulated rounding error into the last share.
    let sum: f32 = heights.iter().sum();
    heights[count - 1] += 1.0 - sum;
    heights
}

/// [`SidebarSettings`] as written in the config file, where the heights may
/// not match the components (e.g. after a hand edit, or in configs written
/// before `heights` existed).
#[derive(Deserialize)]
#[serde(default)]
struct SidebarSettingsFile {
    enabled: bool,
    position: SidebarPosition,
    components: Vec<SidebarComponent>,
    similar_songs_count: usize,
    heights: Vec<f32>,
}

impl Default for SidebarSettingsFile {
    fn default() -> Self {
        let SidebarSettings {
            enabled,
            position,
            components,
            similar_songs_count,
            heights,
        } = SidebarSettings::default();
        Self {
            enabled,
            position,
            components,
            similar_songs_count,
            heights,
        }
    }
}

impl From<SidebarSettingsFile> for SidebarSettings {
    fn from(file: SidebarSettingsFile) -> Self {
        let heights_usable = file.heights.len() == file.components.len()
            && file
                .heights
                .iter()
                .all(|height| height.is_finite() && *height > 0.0);
        // A repeated component (as only a hand edit can write) is dropped
        // with its height, so the remaining heights stay with their
        // components. The heights are then scaled to fill the sidebar
        // exactly, whatever proportions the file stated.
        let (components, heights) = if heights_usable {
            let mut pairs: Vec<_> = file.components.into_iter().zip(file.heights).collect();
            dedup_keeping_first(&mut pairs, |&(component, _)| component);
            let (components, mut heights): (Vec<_>, Vec<f32>) = pairs.into_iter().unzip();
            let sum: f32 = heights.iter().sum();
            for height in &mut heights {
                *height /= sum;
            }
            (components, heights)
        } else {
            let mut components = file.components;
            dedup_keeping_first(&mut components, |&c| c);
            let heights = equal_shares(components.len());
            (components, heights)
        };
        Self {
            enabled: file.enabled,
            position: file.position,
            components,
            heights,
            similar_songs_count: file.similar_songs_count,
        }
    }
}

/// Removes every item of `items` whose component was already seen earlier.
fn dedup_keeping_first<T>(items: &mut Vec<T>, component: impl Fn(&T) -> SidebarComponent) {
    let mut seen = Vec::with_capacity(items.len());
    items.retain(|item| {
        let component = component(item);
        let first = !seen.contains(&component);
        seen.push(component);
        first
    });
}

/// Layout configuration for the library and player UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Layout {
    /// How album art is displayed in the library view.
    pub album_art_style: AlbumArtStyle,
    /// Number of blank rows between albums in the library view.
    pub album_spacing: usize,
    /// Scroll multiplier for mouse wheel scrolling.
    pub scroll_multiplier: f32,
    /// Settings for the current-track sidebar.
    pub sidebar: SidebarSettings,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            album_art_style: AlbumArtStyle::default(),
            album_spacing: 1,
            scroll_multiplier: 50.0,
            sidebar: SidebarSettings::default(),
        }
    }
}

/// The configuration sections every frontend reads.
///
/// A frontend embeds this in its own config with `#[serde(flatten)]`. `L` is
/// the frontend's layout section: a frontend with layout settings of its own
/// uses a wrapper that flattens [`Layout`] and adds them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, bound(deserialize = "L: Deserialize<'de> + Default"))]
pub struct Config<L = Layout> {
    /// The colours used to draw the UI.
    pub style: Style,
    /// Layout configuration for the library and player UI.
    pub layout: L,
    /// Server connection settings.
    pub server: Server,
    /// Last playback state, persisted across sessions.
    pub last_playback: LastPlayback,
    /// Playback-related settings.
    pub playback: Playback,
}

impl<L> Config<L> {
    /// The audio settings for the logic, at `volume`. The volume is the
    /// frontend's to keep, as each frontend stores it in its own section.
    pub fn audio_settings(&self, volume: f32) -> AudioSettings {
        AudioSettings {
            volume,
            replaygain: ReplayGainSettings {
                enabled: self.playback.apply_replaygain,
                preamp_db: self.playback.replaygain_preamp_db,
            },
        }
    }
}

/// Playback-related settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Playback {
    /// Whether ReplayGain volume adjustments should be applied during playback.
    pub apply_replaygain: bool,
    /// Preamp added on top of the ReplayGain-computed gain, in dB. Useful for
    /// compensating for ReplayGain's ~−18 LUFS reference level, which can feel
    /// quiet next to unprocessed modern masters. Clipping protection still
    /// applies, so tracks with high peaks may be attenuated below this value.
    pub replaygain_preamp_db: f32,
}

impl Default for Playback {
    fn default() -> Self {
        Self {
            apply_replaygain: true,
            replaygain_preamp_db: 0.0,
        }
    }
}

/// Last playback state, persisted across sessions.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LastPlayback {
    /// The track that was playing when the frontend was last closed.
    pub track_id: Option<TrackId>,
    /// The position within the track, in seconds.
    pub track_position_secs: f64,
    /// The playback mode that was active.
    pub playback_mode: PlaybackMode,
    /// The library sort order that was active.
    pub sort_order: SortOrder,
}

impl LastPlayback {
    /// Returns the track and position if a track was saved, suitable for
    /// passing to `LogicArgs::last_playback`.
    pub fn as_track_and_position(&self) -> Option<TrackAndPosition> {
        self.track_id.clone().map(|track_id| TrackAndPosition {
            track_id,
            position: Duration::from_secs_f64(self.track_position_secs),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sidebar_from_toml(toml_str: &str) -> SidebarSettings {
        toml::from_str(toml_str).unwrap()
    }

    #[test]
    fn sidebar_settings_defaults() {
        let settings = SidebarSettings::default();
        assert!(settings.enabled);
        assert_eq!(
            settings.components(),
            [SidebarComponent::Lyrics, SidebarComponent::SimilarSongs]
        );
        assert_eq!(settings.heights().len(), settings.components().len());
        assert_eq!(settings.similar_songs_count, 20);
    }

    #[test]
    fn sidebar_component_serializes_snake_case() {
        // Bare enums can't be serialized standalone by toml; verify the
        // snake_case names through the full Layout roundtrip.
        let mut layout = Layout::default();
        layout.sidebar.set_components(vec![
            SidebarComponent::SimilarSongs,
            SidebarComponent::Lyrics,
            SidebarComponent::Queue,
        ]);
        let toml_str = toml::to_string(&layout).unwrap();
        assert!(
            toml_str.contains("components = [\"similar_songs\", \"lyrics\", \"queue\"]"),
            "expected snake_case component names, got:\n{toml_str}"
        );
    }

    #[test]
    fn sidebar_config_roundtrip() {
        let mut layout = Layout::default();
        layout.sidebar.enabled = false;
        layout.sidebar.similar_songs_count = 7;
        layout
            .sidebar
            .set_components(vec![SidebarComponent::SimilarSongs]);
        let toml_str = toml::to_string(&layout).unwrap();
        let parsed: Layout = toml::from_str(&toml_str).unwrap();
        assert_eq!(layout.sidebar, parsed.sidebar);
        assert!(toml_str.contains("enabled = false"));
        assert!(toml_str.contains("similar_songs_count = 7"));
    }

    fn assert_equal_shares(heights: &[f32], count: usize) {
        assert_eq!(heights.len(), count);
        let sum: f32 = heights.iter().sum();
        assert!(
            (sum - 1.0).abs() < 1e-6,
            "heights should sum to 1, got {sum}"
        );
        for h in heights {
            assert!(
                (h - 1.0 / count as f32).abs() < 1e-3,
                "expected equal shares, got {h}"
            );
        }
    }

    #[test]
    fn changing_the_component_count_rebalances_heights() {
        let mut settings = SidebarSettings::default();
        settings.move_boundary(0, 0.8);
        settings.set_components(vec![
            SidebarComponent::Lyrics,
            SidebarComponent::SimilarSongs,
            SidebarComponent::Queue,
        ]);
        assert_equal_shares(settings.heights(), 3);

        settings.set_components(Vec::new());
        assert!(settings.heights().is_empty());
    }

    #[test]
    fn reordering_components_keeps_heights() {
        let mut settings = SidebarSettings::default();
        settings.move_boundary(0, 0.8);
        let heights = settings.heights().to_vec();
        settings.set_components(vec![
            SidebarComponent::SimilarSongs,
            SidebarComponent::Lyrics,
        ]);
        assert_eq!(settings.heights(), heights);
    }

    #[test]
    fn moving_a_boundary_resizes_its_neighbours() {
        let mut settings = SidebarSettings::default();
        settings.move_boundary(0, 0.75);
        let [top, bottom] = settings.heights() else {
            panic!("expected two heights");
        };
        assert!((top - 0.75).abs() < 1e-6, "got {top}");
        assert!((bottom - 0.25).abs() < 1e-6, "got {bottom}");

        // Neither neighbour shrinks below the minimum share.
        settings.move_boundary(0, 1.0);
        let bottom = settings.heights()[1];
        assert!(bottom >= SidebarSettings::MIN_HEIGHT - 1e-6, "got {bottom}");

        // A boundary below the last component doesn't exist.
        let before = settings.heights().to_vec();
        settings.move_boundary(1, 0.5);
        assert_eq!(settings.heights(), before);
    }

    #[test]
    fn config_without_heights_gets_equal_shares_per_component() {
        // Configs written before the `heights` field existed get equal
        // shares, whatever the number of components.
        let settings = sidebar_from_toml(
            r#"
enabled = true
components = ["lyrics", "similar_songs", "queue"]
similar_songs_count = 20
"#,
        );
        assert_equal_shares(settings.heights(), 3);
    }

    #[test]
    fn config_with_mismatched_heights_is_rebalanced() {
        let settings = sidebar_from_toml(
            r#"
components = ["lyrics"]
heights = [0.5, 0.5]
"#,
        );
        assert_equal_shares(settings.heights(), 1);

        let settings = sidebar_from_toml(
            r#"
components = ["lyrics", "queue"]
heights = [0.0, 0.0]
"#,
        );
        assert_equal_shares(settings.heights(), 2);
    }

    #[test]
    fn config_heights_matching_the_components_are_kept() {
        let settings = sidebar_from_toml(
            r#"
components = ["lyrics", "queue"]
heights = [0.7, 0.3]
"#,
        );
        assert_eq!(settings.heights(), [0.7, 0.3]);
    }

    /// Hand-edited heights that don't fill the sidebar are scaled to fill
    /// it, keeping their proportions.
    #[test]
    fn config_heights_are_scaled_to_fill_the_sidebar() {
        let settings = sidebar_from_toml(
            r#"
components = ["lyrics", "queue"]
heights = [3.0, 1.0]
"#,
        );
        assert_eq!(settings.heights(), [0.75, 0.25]);
    }

    /// A negative or non-finite height can't be drawn, so the heights fall
    /// back to equal shares rather than giving a component no room.
    #[test]
    fn config_heights_that_cannot_be_drawn_are_rebalanced() {
        for heights in ["[-0.5, 1.5]", "[0.5, nan]", "[0.5, inf]", "[1.0, 0.0]"] {
            let settings = sidebar_from_toml(&format!(
                "components = [\"lyrics\", \"queue\"]\nheights = {heights}\n"
            ));
            assert_equal_shares(settings.heights(), 2);
        }
    }

    #[test]
    fn sidebar_position_defaults_to_right() {
        assert_eq!(SidebarPosition::default(), SidebarPosition::Right);
        let settings = SidebarSettings::default();
        assert_eq!(settings.position, SidebarPosition::Right);
    }

    #[test]
    fn old_config_parses_with_sidebar_defaults() {
        // Old configs with only `lyrics_display` (no `sidebar` key) parse with
        // the sidebar enabled and lyrics + similar songs in that order.
        let toml_str = r#"
"#;
        let layout: Layout = toml::from_str(toml_str).unwrap();
        assert!(
            layout.sidebar.enabled,
            "old configs should default to the sidebar being enabled"
        );
        assert_eq!(
            layout.sidebar.components(),
            [SidebarComponent::Lyrics, SidebarComponent::SimilarSongs]
        );
    }

    /// A hand-edited repeat of a component is dropped with its height, as
    /// two slots of one component would share its view.
    #[test]
    fn repeated_components_are_dropped() {
        let settings = sidebar_from_toml(
            r#"
components = ["lyrics", "queue", "lyrics"]
heights = [0.5, 0.3, 0.2]
"#,
        );
        assert_eq!(
            settings.components(),
            [SidebarComponent::Lyrics, SidebarComponent::Queue]
        );
        // The dropped component's height is shared out in proportion.
        let heights = settings.heights();
        assert!((heights[0] - 0.625).abs() < 1e-6, "{heights:?}");
        assert!((heights[1] - 0.375).abs() < 1e-6, "{heights:?}");

        let settings = sidebar_from_toml(r#"components = ["queue", "queue"]"#);
        assert_eq!(settings.components(), [SidebarComponent::Queue]);
        assert_equal_shares(settings.heights(), 1);

        let mut settings = SidebarSettings::default();
        settings.set_components(vec![SidebarComponent::Queue, SidebarComponent::Queue]);
        assert_eq!(settings.components(), [SidebarComponent::Queue]);
        assert_equal_shares(settings.heights(), 1);
    }
}

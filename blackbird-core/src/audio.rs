//! Audio output settings and the gain maths shared by the logic layer and the
//! audio pipeline: the perceptual volume curve, decibel conversion, and the
//! per-track ReplayGain coefficients.

use blackbird_state::TrackId;
use blackbird_subsonic::ReplayGain;

use crate::Library;

/// The user-facing audio settings, applied when the playback thread starts
/// and updated live afterwards.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioSettings {
    /// The volume on the user-facing 0..=1 scale. The audio pipeline maps it
    /// to an amplitude with [`volume_to_amplitude`].
    pub volume: f32,
    pub replaygain: ReplayGainSettings,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            volume: 1.0,
            replaygain: ReplayGainSettings::default(),
        }
    }
}

/// How ReplayGain metadata is applied to tracks.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ReplayGainSettings {
    /// Whether ReplayGain adjustments are applied at all.
    pub enabled: bool,
    /// Gain added on top of the ReplayGain-computed gain, in dB.
    pub preamp_db: f32,
}

/// Maps the user-facing 0..=1 volume to a linear amplitude multiplier.
/// Squaring approximates perceived loudness, so that the lower half of the
/// control isn't almost inaudible.
#[cfg(feature = "audio")]
pub(crate) fn volume_to_amplitude(volume: f32) -> f32 {
    volume * volume
}

/// Converts a gain in decibels to a linear amplitude multiplier.
pub(crate) fn db_to_linear(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// The ReplayGain-derived coefficients for a single track. The audio
/// pipeline combines `factor` with a live preamp and clamps the product to
/// `inv_peak` to prevent clipping.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(
    not(feature = "audio"),
    allow(dead_code, reason = "only the audio pipeline applies the gain")
)]
pub(crate) struct ReplayGainTrackInfo {
    /// The linear factor computed from the track's `trackGain`/`albumGain`
    /// plus `baseGain`. Does not include the user-configurable preamp.
    pub factor: f32,
    /// `1 / peak`: the largest linear multiplier that keeps the loudest
    /// sample at or below 1.0. `f32::INFINITY` if no peak is available.
    pub inv_peak: f32,
}

/// Reads the ReplayGain metadata of `track_id` from `library` and computes
/// its coefficients. Returns `None` if the track is unknown or has no usable
/// gain data.
///
/// The coefficients are computed whether or not ReplayGain is enabled: the
/// playback thread decides whether to apply them via a shared toggle, so
/// that flipping the setting affects the currently playing source.
pub(crate) fn replaygain_for_track(
    library: &Library,
    track_id: &TrackId,
) -> Option<ReplayGainTrackInfo> {
    let track = library.track_map.get(track_id)?;
    compute_replaygain_info(track.replay_gain.as_ref())
}

/// Computes the ReplayGain factor and peak-clipping ceiling described by
/// `replay_gain`.
///
/// Returns `None` if no metadata is present or no gain value can be
/// determined. Prefers album gain over track gain (matching the default of
/// foobar2000, MPD, and similar players) so that intra-album loudness
/// relationships are preserved. `baseGain` (if present) is added to the
/// chosen gain, and `fallbackGain` is used if neither track nor album gain is
/// available.
///
/// The peak-clipping clamp is *not* applied here. It is returned alongside
/// the factor so the playback thread can recompute the effective gain when
/// the live preamp changes.
pub(crate) fn compute_replaygain_info(
    replay_gain: Option<&ReplayGain>,
) -> Option<ReplayGainTrackInfo> {
    let rg = replay_gain?;

    let (gain_db, peak) = match (rg.album_gain, rg.track_gain) {
        (Some(g), _) => (g, rg.album_peak.or(rg.track_peak)),
        (None, Some(g)) => (g, rg.track_peak.or(rg.album_peak)),
        (None, None) => (rg.fallback_gain?, rg.album_peak.or(rg.track_peak)),
    };

    let factor = db_to_linear(gain_db + rg.base_gain.unwrap_or(0.0));
    let inv_peak = peak
        .filter(|p| *p > 0.0)
        .map(|p| 1.0 / p)
        .unwrap_or(f32::INFINITY);

    Some(ReplayGainTrackInfo { factor, inv_peak })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_eq(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn replaygain_missing_metadata_returns_none() {
        assert!(compute_replaygain_info(None).is_none());
    }

    #[test]
    fn replaygain_prefers_album_gain_over_track_gain() {
        let rg = ReplayGain {
            track_gain: Some(-6.0),
            album_gain: Some(-3.0),
            ..Default::default()
        };
        let info = compute_replaygain_info(Some(&rg)).unwrap();
        // -3 dB = 10^(-0.15) ≈ 0.708.
        assert!(approx_eq(info.factor, 0.708));
        assert!(info.inv_peak.is_infinite());
    }

    #[test]
    fn replaygain_falls_back_to_track_gain_when_no_album_gain() {
        let rg = ReplayGain {
            track_gain: Some(-6.0),
            ..Default::default()
        };
        let info = compute_replaygain_info(Some(&rg)).unwrap();
        // -6 dB = 10^(-0.3) ≈ 0.501.
        assert!(approx_eq(info.factor, 0.501));
    }

    #[test]
    fn replaygain_uses_fallback_gain_when_no_track_or_album() {
        let rg = ReplayGain {
            fallback_gain: Some(-6.0),
            ..Default::default()
        };
        let info = compute_replaygain_info(Some(&rg)).unwrap();
        assert!(approx_eq(info.factor, 0.501));
    }

    #[test]
    fn replaygain_adds_base_gain() {
        let rg = ReplayGain {
            album_gain: Some(-6.0),
            base_gain: Some(-6.0),
            ..Default::default()
        };
        let info = compute_replaygain_info(Some(&rg)).unwrap();
        // -12 dB = 10^(-0.6) ≈ 0.251.
        assert!(approx_eq(info.factor, 0.251));
    }

    #[test]
    fn replaygain_reports_inv_peak_without_clamping_factor() {
        let rg = ReplayGain {
            album_gain: Some(6.0),
            album_peak: Some(0.9),
            ..Default::default()
        };
        let info = compute_replaygain_info(Some(&rg)).unwrap();
        // Factor is returned unclamped so the playback thread can combine it
        // with the live preamp before clipping protection kicks in.
        assert!(approx_eq(info.factor, 10f32.powf(0.3)));
        assert!(approx_eq(info.inv_peak, 1.0 / 0.9));
    }
}

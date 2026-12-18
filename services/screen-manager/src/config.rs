//! JSON configuration file loading for the core appliance service via the
//! layered `config` reader.
//!
//! Provides [`CoreConfig`], the strongly typed on-disk configuration storing the
//! startup [`ThemePreset`] override and the marquee scroll rate, loaded from
//! `speaker_common::diag::DEFAULT_CONFIG_PATH` (overridable via the `-c/--config` CLI flag).

use std::backtrace::Backtrace;
use std::fmt::{self, Formatter};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use config::Config as LayeredConfig;
use serde::{Deserialize, Serialize};

use crate::ui::{CoverThemeMode, ThemePreset};
use speaker_common::diag::{DEFAULT_CONFIG_PATH, FALLBACK_CONFIG_PATH};
use speaker_common::impl_canonical_error_display;

/// Production default marquee scroll rate (fps).
pub const DEFAULT_MARQUEE_FPS: u32 = 60;

/// Production default volume step per rotary encoder detent (`2%`).
pub const DEFAULT_VOLUME_STEP_PERCENT: u8 = 2;

/// Minimum allowed volume step per rotary encoder detent (`1%`).
pub const MIN_VOLUME_STEP_PERCENT: u8 = 1;

/// Maximum allowed volume step per rotary encoder detent (`25%`).
pub const MAX_VOLUME_STEP_PERCENT: u8 = 25;

/// Production default Volume HUD auto-dismiss timeout in milliseconds (`4000` ms).
pub const DEFAULT_VOLUME_HUD_TIMEOUT_MS: u32 = 4_000;

/// Minimum allowed Volume HUD auto-dismiss timeout in milliseconds (`250` ms).
pub const MIN_VOLUME_HUD_TIMEOUT_MS: u32 = 250;

/// Maximum allowed Volume HUD auto-dismiss timeout in milliseconds (`30_000` ms).
pub const MAX_VOLUME_HUD_TIMEOUT_MS: u32 = 30_000;

/// Production default Volume HUD fade-out duration in milliseconds (`200` ms).
pub const DEFAULT_VOLUME_HUD_FADE_MS: u32 = 200;

/// Minimum allowed Volume HUD fade-out duration in milliseconds (`0` ms).
pub const MIN_VOLUME_HUD_FADE_MS: u32 = 0;

/// Maximum allowed Volume HUD fade-out duration in milliseconds (`2_000` ms).
pub const MAX_VOLUME_HUD_FADE_MS: u32 = 2_000;

/// Stepper increment for the Volume HUD fade duration in milliseconds (`100` ms).
pub const VOLUME_HUD_FADE_STEP_MS: u32 = 100;

/// Production default Codec HUD auto-dismiss timeout in milliseconds (`30_000` ms).
pub const DEFAULT_CODEC_HUD_TIMEOUT_MS: u32 = 30_000;

/// Minimum allowed Codec HUD auto-dismiss timeout in milliseconds (`250` ms).
pub const MIN_CODEC_HUD_TIMEOUT_MS: u32 = 250;

/// Maximum allowed Codec HUD auto-dismiss timeout in milliseconds (`300_000` ms = 5 min).
pub const MAX_CODEC_HUD_TIMEOUT_MS: u32 = 300_000;

/// Production default touch font scale (`1.15`, stored as `115%`).
pub const DEFAULT_FONT_SCALE: f32 = 1.15;

/// Minimum allowed touch font scale (`1.0`, stored as `100%`).
pub const MIN_FONT_SCALE: f32 = 1.0;

/// Maximum allowed touch font scale (`1.35`, stored as `135%`).
pub const MAX_FONT_SCALE: f32 = 1.35;

const DEFAULT_FONT_SCALE_PCT: u16 = 115;
const MIN_FONT_SCALE_PCT: u16 = 100;
const MAX_FONT_SCALE_PCT: u16 = 135;

/// Stepper increment for the Codec HUD timeout in milliseconds (`1_000` ms).
///
/// Deliberately distinct from [`MIN_CODEC_HUD_TIMEOUT_MS`]: the step grid is
/// anchored at 250 + n*1000, not at the domain minimum.
pub const CODEC_HUD_TIMEOUT_STEP_MS: u32 = 1_000;

/// Production default visualizer auto-start delay in seconds (`5` s).
pub const DEFAULT_VISUALIZER_AUTO_START_SECS: u32 = 5;

/// Minimum allowed visualizer auto-start delay in seconds (`1` s).
pub const MIN_VISUALIZER_AUTO_START_SECS: u32 = 1;

/// Maximum allowed visualizer auto-start delay in seconds (`60` s).
pub const MAX_VISUALIZER_AUTO_START_SECS: u32 = 60;

/// Stepper increment for the visualizer auto-start delay in seconds (`1` s).
pub const VISUALIZER_AUTO_START_STEP_SECS: u32 = 1;

/// Allowed marquee scroll rates: 60 is the production default and 30 halves the
/// render load by scrolling 2 px per 33.3 ms tick at identical on-screen speed.
const MARQUEE_FPS_ALLOWED: [u32; 2] = [30, 60];

/// Strongly typed marquee scroll rate in frames per second.
///
/// The appliance display pipeline only supports `30` or `60` fps; an invalid
/// value cannot inhabit the type, so [`CoreConfig`] never carries one and no
/// post-deserialization validation pass is required. Serializes transparently
/// as its raw `u32` rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct MarqueeFps(u32);

impl MarqueeFps {
    /// Halved-rate preset (2 px per tick scrolling).
    pub const FPS_30: Self = Self::new(30);
    /// Production-default rate.
    pub const FPS_60: Self = Self::new(DEFAULT_MARQUEE_FPS);

    /// Unchecked const constructor for fixed-rate constants.
    #[must_use]
    pub const fn new(fps: u32) -> Self {
        Self(fps)
    }

    /// Returns the raw scroll rate in fps.
    #[must_use]
    pub const fn value(self) -> u32 {
        self.0
    }
}

impl Default for MarqueeFps {
    fn default() -> Self {
        Self::FPS_60
    }
}

impl TryFrom<u32> for MarqueeFps {
    type Error = ConfigError;

    fn try_from(fps: u32) -> Result<Self, Self::Error> {
        if MARQUEE_FPS_ALLOWED.contains(&fps) {
            Ok(Self::new(fps))
        } else {
            Err(ConfigError::invalid(format!(
                "invalid marquee fps '{fps}': expected 30 or 60"
            )))
        }
    }
}

impl From<MarqueeFps> for u32 {
    fn from(marquee_fps: MarqueeFps) -> Self {
        marquee_fps.0
    }
}

const _: () = {
    assert!((30 <= DEFAULT_MARQUEE_FPS) && (DEFAULT_MARQUEE_FPS <= 60));
    assert!(
        (MIN_VOLUME_STEP_PERCENT <= DEFAULT_VOLUME_STEP_PERCENT)
            && (DEFAULT_VOLUME_STEP_PERCENT <= MAX_VOLUME_STEP_PERCENT)
    );
    assert!(
        (MIN_VOLUME_HUD_TIMEOUT_MS <= DEFAULT_VOLUME_HUD_TIMEOUT_MS)
            && (DEFAULT_VOLUME_HUD_TIMEOUT_MS <= MAX_VOLUME_HUD_TIMEOUT_MS)
    );
    assert!(DEFAULT_VOLUME_HUD_FADE_MS <= MAX_VOLUME_HUD_FADE_MS);
    assert!(
        (MIN_VISUALIZER_AUTO_START_SECS <= DEFAULT_VISUALIZER_AUTO_START_SECS)
            && (DEFAULT_VISUALIZER_AUTO_START_SECS <= MAX_VISUALIZER_AUTO_START_SECS)
    );
};

macro_rules! impl_bounded_int_traits {
    ($ty:ty, $prim:ty, $field:expr, $min:expr, $max:expr) => {
        impl Default for $ty {
            fn default() -> Self {
                Self::DEFAULT
            }
        }

        impl TryFrom<$prim> for $ty {
            type Error = ConfigError;

            fn try_from(val: $prim) -> Result<Self, Self::Error> {
                if ($min..=$max).contains(&val) {
                    Ok(Self::new(val))
                } else {
                    Err(ConfigError::invalid(format!(
                        "invalid {} '{val}': expected {}..={}",
                        $field, $min, $max
                    )))
                }
            }
        }

        impl From<$ty> for $prim {
            fn from(val: $ty) -> Self {
                val.0
            }
        }
    };
}

/// Strongly typed rotary encoder volume step percentage (`1..=25`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct VolumeStepPercent(u8);

impl VolumeStepPercent {
    /// Production default step (`2%`).
    pub const DEFAULT: Self = Self::new(DEFAULT_VOLUME_STEP_PERCENT);

    /// Const constructor validated against `1..=25`.
    ///
    /// # Panics
    /// Panics if `step` is not in the range `1..=25`.
    #[must_use]
    pub const fn new(step: u8) -> Self {
        assert!(
            step >= MIN_VOLUME_STEP_PERCENT && step <= MAX_VOLUME_STEP_PERCENT,
            "volume_step_percent out of range 1..=25"
        );
        Self(step)
    }

    /// Returns the raw step percentage (`1..=25`).
    #[must_use]
    pub const fn value(self) -> u8 {
        self.0
    }
}

impl_bounded_int_traits!(
    VolumeStepPercent,
    u8,
    "volume_step_percent",
    MIN_VOLUME_STEP_PERCENT,
    MAX_VOLUME_STEP_PERCENT
);

/// Strongly typed manual brightness percentage (`0..=100`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct ManualBrightnessPercent(u8);

impl ManualBrightnessPercent {
    /// Production default manual level (`100%`).
    pub const DEFAULT: Self = Self::new(100);

    /// Const constructor validated against `0..=100`.
    ///
    /// # Panics
    /// Panics if `percent` is greater than `100`.
    #[must_use]
    pub const fn new(percent: u8) -> Self {
        assert!(
            percent <= 100,
            "brightness_manual_percent out of range 0..=100"
        );
        Self(percent)
    }

    /// Returns the raw percentage (`0..=100`).
    #[must_use]
    pub const fn value(self) -> u8 {
        self.0
    }
}

impl Default for ManualBrightnessPercent {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u8> for ManualBrightnessPercent {
    type Error = ConfigError;

    fn try_from(percent: u8) -> Result<Self, Self::Error> {
        if percent <= 100 {
            Ok(Self::new(percent))
        } else {
            Err(ConfigError::invalid(format!(
                "invalid brightness_manual_percent '{percent}': expected 0..=100"
            )))
        }
    }
}

impl From<ManualBrightnessPercent> for u8 {
    fn from(percent: ManualBrightnessPercent) -> Self {
        percent.0
    }
}

/// Strongly typed Volume HUD auto-dismiss timeout in milliseconds (`250..=30_000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct VolumeHudTimeoutMs(u32);

impl VolumeHudTimeoutMs {
    /// Production default timeout (`4000` ms).
    pub const DEFAULT: Self = Self::new(DEFAULT_VOLUME_HUD_TIMEOUT_MS);

    /// Const constructor validated against `250..=30_000`.
    ///
    /// # Panics
    /// Panics if `ms` is not in the range `250..=30_000`.
    #[must_use]
    pub const fn new(ms: u32) -> Self {
        assert!(
            ms >= MIN_VOLUME_HUD_TIMEOUT_MS && ms <= MAX_VOLUME_HUD_TIMEOUT_MS,
            "volume_hud_timeout_ms out of range 250..=30000"
        );
        Self(ms)
    }

    /// Returns the raw timeout in milliseconds.
    #[must_use]
    pub const fn value(self) -> u32 {
        self.0
    }
}

impl_bounded_int_traits!(
    VolumeHudTimeoutMs,
    u32,
    "volume_hud_timeout_ms",
    MIN_VOLUME_HUD_TIMEOUT_MS,
    MAX_VOLUME_HUD_TIMEOUT_MS
);

/// Strongly typed Volume HUD fade-out duration in milliseconds (`0..=2_000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct VolumeHudFadeMs(u32);

impl VolumeHudFadeMs {
    /// Production default fade duration (`200` ms).
    pub const DEFAULT: Self = Self::new(DEFAULT_VOLUME_HUD_FADE_MS);

    /// Const constructor validated against `0..=2_000`.
    ///
    /// # Panics
    /// Panics if `ms` exceeds `2_000`.
    #[must_use]
    pub const fn new(ms: u32) -> Self {
        assert!(
            ms <= MAX_VOLUME_HUD_FADE_MS,
            "volume_hud_fade_ms out of range 0..=2000"
        );
        Self(ms)
    }

    /// Returns the raw fade duration in milliseconds.
    #[must_use]
    pub const fn value(self) -> u32 {
        self.0
    }
}

impl Default for VolumeHudFadeMs {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u32> for VolumeHudFadeMs {
    type Error = ConfigError;

    fn try_from(ms: u32) -> Result<Self, Self::Error> {
        if ms <= MAX_VOLUME_HUD_FADE_MS {
            Ok(Self::new(ms))
        } else {
            Err(ConfigError::invalid(format!(
                "invalid volume_hud_fade_ms '{ms}': expected 0..={MAX_VOLUME_HUD_FADE_MS}"
            )))
        }
    }
}

impl From<VolumeHudFadeMs> for u32 {
    fn from(ms: VolumeHudFadeMs) -> Self {
        ms.0
    }
}

/// Strongly typed Codec HUD auto-dismiss timeout in milliseconds (`250..=300_000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct CodecHudTimeoutMs(u32);

impl CodecHudTimeoutMs {
    /// Production default timeout (`30_000` ms).
    pub const DEFAULT: Self = Self::new(DEFAULT_CODEC_HUD_TIMEOUT_MS);

    /// Const constructor validated against `250..=300_000`.
    ///
    /// # Panics
    /// Panics if `ms` is not in the range `250..=300_000`.
    #[must_use]
    pub const fn new(ms: u32) -> Self {
        assert!(
            ms >= MIN_CODEC_HUD_TIMEOUT_MS && ms <= MAX_CODEC_HUD_TIMEOUT_MS,
            "codec_hud_timeout_ms out of range 250..=300000"
        );
        Self(ms)
    }

    /// Returns the raw timeout in milliseconds.
    #[must_use]
    pub const fn value(self) -> u32 {
        self.0
    }
}

impl_bounded_int_traits!(
    CodecHudTimeoutMs,
    u32,
    "codec_hud_timeout_ms",
    MIN_CODEC_HUD_TIMEOUT_MS,
    MAX_CODEC_HUD_TIMEOUT_MS
);

/// Strongly typed touch font scale factor (`1.00..=1.35`, default `1.15`).
///
/// Stored internally as integer percentage (`100..=135`) so [`CoreConfig`]
/// preserves exact equality (`Eq`) while serializing cleanly as a JSON float.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct FontScale(u16);

impl FontScale {
    /// Production default font scale (`1.15`).
    pub const DEFAULT: Self = Self(DEFAULT_FONT_SCALE_PCT);

    /// Const constructor from integer percentage (`100..=135`).
    ///
    /// # Panics
    /// Panics if `percent` is outside `100..=135`.
    #[must_use]
    pub const fn from_percent(percent: u16) -> Self {
        assert!(
            percent >= MIN_FONT_SCALE_PCT && percent <= MAX_FONT_SCALE_PCT,
            "font_scale percent out of range 100..=135"
        );
        Self(percent)
    }

    /// Returns the scale factor as a float (`1.00..=1.35`).
    #[must_use]
    pub fn value(self) -> f32 {
        f32::from(self.0) / 100.0
    }

    /// Returns the scale factor as an integer percentage (`100..=135`).
    #[must_use]
    pub const fn percent(self) -> u16 {
        self.0
    }
}

impl Default for FontScale {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<f32> for FontScale {
    type Error = ConfigError;

    fn try_from(scale: f32) -> Result<Self, Self::Error> {
        if !scale.is_finite() || !(MIN_FONT_SCALE..=MAX_FONT_SCALE).contains(&scale) {
            return Err(ConfigError::invalid(format!(
                "invalid font_scale '{scale}': expected {MIN_FONT_SCALE}..={MAX_FONT_SCALE}"
            )));
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "scale is finite and in 1.0..=1.35 so (scale * 100.0).round() is in 100..=135"
        )]
        let pct = (scale * 100.0)
            .round()
            .clamp(f32::from(MIN_FONT_SCALE_PCT), f32::from(MAX_FONT_SCALE_PCT))
            as u16;
        Ok(Self::from_percent(pct))
    }
}

impl From<FontScale> for f32 {
    fn from(scale: FontScale) -> Self {
        scale.value()
    }
}

/// Track title presentation mode on the Now Playing screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleDisplayMode {
    /// Scroll overflowing titles horizontally in a continuous marquee.
    #[default]
    Marquee,
    /// Semantically split long titles across up to two lines.
    Split,
}

impl TitleDisplayMode {
    /// Returns the canonical config slug (`"marquee"` or `"split"`).
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Marquee => "marquee",
            Self::Split => "split",
        }
    }

    /// Returns `true` when two-line semantic splitting is active.
    #[must_use]
    pub const fn is_split(self) -> bool {
        matches!(self, Self::Split)
    }

    /// Constructs the mode from a boolean split flag (`false` = `Marquee`, `true` = `Split`).
    #[must_use]
    pub const fn from_split(split: bool) -> Self {
        if split { Self::Split } else { Self::Marquee }
    }
}

/// Strongly typed visualizer auto-start delay in seconds (`1..=60`, default `5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct VisualizerAutoStartSecs(u32);

impl VisualizerAutoStartSecs {
    /// Production default delay (`5` s).
    pub const DEFAULT: Self = Self::new(DEFAULT_VISUALIZER_AUTO_START_SECS);

    /// Const constructor validated against `1..=60`.
    ///
    /// # Panics
    /// Panics if `secs` is not in the range `1..=60`.
    #[must_use]
    pub const fn new(secs: u32) -> Self {
        assert!(
            secs >= MIN_VISUALIZER_AUTO_START_SECS && secs <= MAX_VISUALIZER_AUTO_START_SECS,
            "visualizer_auto_start_secs out of range 1..=60"
        );
        Self(secs)
    }

    /// Returns the raw delay in seconds.
    #[must_use]
    pub const fn value(self) -> u32 {
        self.0
    }
}

impl_bounded_int_traits!(
    VisualizerAutoStartSecs,
    u32,
    "visualizer_auto_start_secs",
    MIN_VISUALIZER_AUTO_START_SECS,
    MAX_VISUALIZER_AUTO_START_SECS
);

/// Active visualizer screen mode (persisted as `default_visualizer` in [`CoreConfig`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(try_from = "String", into = "&'static str")]
#[repr(i32)]
pub enum VisualizerMode {
    /// Dual-layer periodic Catmull-Rom silk ribbon around central album art.
    #[default]
    LiquidHalo = 0,
    /// Soft ambient aurora corona ring around central album art.
    NebulaRing = 1,
    /// 48-spoke radial bars (Classic rounded bars or Organic Petals) with peak markers.
    CircularBars = 2,
    /// Dual-layer Catmull-Rom mountain wave with luminous ridge and soft echo.
    SilkWave = 3,
    /// Ambient vertical aurora light curtains with slow harmonic drift.
    NorthernAurora = 4,
    /// 24/48-band rounded SDF capsule pillars with gravity peak embers.
    SpectrumBars = 5,
    /// Aligned procedural LED matrix with subtle ghost cells and reference grid.
    LedMatrix = 6,
}

impl VisualizerMode {
    /// Total number of registered visualizer screens.
    pub const COUNT: i32 = 7;

    const SLUGS: [(Self, &str); 7] = [
        (Self::LiquidHalo, "liquid_halo"),
        (Self::NebulaRing, "nebula_ring"),
        (Self::CircularBars, "circular_bars"),
        (Self::SilkWave, "silk_wave"),
        (Self::NorthernAurora, "northern_aurora"),
        (Self::SpectrumBars, "spectrum_bars"),
        (Self::LedMatrix, "led_matrix"),
    ];

    /// Returns the canonical config slug.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        let mut i = 0;
        while i < Self::SLUGS.len() {
            let (mode, slug) = Self::SLUGS[i];
            if mode as i32 == self as i32 {
                return slug;
            }
            i += 1;
        }
        "liquid_halo"
    }

    /// Parses a canonical config slug (including legacy `"radial_fft"` and `"linear_spectrum"`) into [`VisualizerMode`].
    ///
    /// # Errors
    /// Returns a human-readable error if `slug` is not a recognized mode slug.
    pub fn parse_slug(slug: &str) -> Result<Self, String> {
        if slug == "radial_fft" {
            return Ok(Self::CircularBars);
        }
        if slug == "linear_spectrum" {
            return Ok(Self::SpectrumBars);
        }
        Self::SLUGS
            .iter()
            .find(|&&(_, s)| s == slug)
            .map(|&(m, _)| m)
            .ok_or_else(|| {
                format!(
                    "invalid default_visualizer '{slug}': expected 'liquid_halo', 'nebula_ring', \
                     'circular_bars', 'radial_fft', 'silk_wave', 'northern_aurora', \
                     'spectrum_bars', 'linear_spectrum', or 'led_matrix'"
                )
            })
    }

    /// Returns the human-readable visualizer name shown in Music Visualizer settings.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::LiquidHalo => "Liquid Halo",
            Self::NebulaRing => "Nebula Ring",
            Self::CircularBars => "Circular Bars",
            Self::SilkWave => "Silk Wave",
            Self::NorthernAurora => "Northern Aurora",
            Self::SpectrumBars => "Spectrum Bars",
            Self::LedMatrix => "LED Matrix",
        }
    }

    /// Returns `true` for the three radial visualizer modes.
    #[must_use]
    pub const fn is_radial(self) -> bool {
        matches!(
            self,
            Self::LiquidHalo | Self::NebulaRing | Self::CircularBars
        )
    }

    /// Returns `true` for the four linear visualizer modes.
    #[must_use]
    pub const fn is_linear(self) -> bool {
        !self.is_radial()
    }

    /// Returns the [`RadialStyle`] corresponding to this mode and `bar_shape`, or `None` for
    /// linear modes.
    #[must_use]
    pub const fn radial_style_for(self, bar_shape: BarShape) -> Option<RadialStyle> {
        match self {
            Self::LiquidHalo => Some(RadialStyle::Wave),
            Self::NebulaRing => Some(RadialStyle::Aura),
            Self::CircularBars => Some(match bar_shape {
                BarShape::Classic => RadialStyle::Bars,
                BarShape::OrganicPetals => RadialStyle::Petals,
            }),
            Self::SilkWave | Self::NorthernAurora | Self::SpectrumBars | Self::LedMatrix => None,
        }
    }

    /// Returns the default [`RadialStyle`] for this mode, or `None` for linear modes.
    #[must_use]
    pub const fn radial_style(self) -> Option<RadialStyle> {
        self.radial_style_for(BarShape::Classic)
    }

    /// Returns the [`LinearStyle`] corresponding to this mode, or `None` for radial modes.
    #[must_use]
    pub const fn linear_style(self) -> Option<LinearStyle> {
        match self {
            Self::SilkWave => Some(LinearStyle::SilkWave),
            Self::NorthernAurora => Some(LinearStyle::Aurora),
            Self::SpectrumBars => Some(LinearStyle::Pillars),
            Self::LedMatrix => Some(LinearStyle::LedMatrix),
            Self::LiquidHalo | Self::NebulaRing | Self::CircularBars => None,
        }
    }

    /// Returns the Slint `visualizer_mode` integer index (`0..=6`).
    #[must_use]
    pub const fn as_index(self) -> i32 {
        self as i32
    }

    /// Converts an integer index (wrapping modulo `COUNT`) into a [`VisualizerMode`].
    #[must_use]
    pub const fn from_index(idx: i32) -> Self {
        match idx.rem_euclid(Self::COUNT) {
            1 => Self::NebulaRing,
            2 => Self::CircularBars,
            3 => Self::SilkWave,
            4 => Self::NorthernAurora,
            5 => Self::SpectrumBars,
            6 => Self::LedMatrix,
            _ => Self::LiquidHalo,
        }
    }

    /// Returns the next visualizer mode, wrapping around.
    #[must_use]
    pub const fn next(self) -> Self {
        Self::from_index(self as i32 + 1)
    }

    /// Returns the previous visualizer mode, wrapping around.
    #[must_use]
    pub const fn prev(self) -> Self {
        Self::from_index(self as i32 - 1)
    }
}

/// Spoke shape for [`VisualizerMode::CircularBars`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(i32)]
pub enum BarShape {
    /// 48-spoke rounded-cap bars with floating rectangular peak caps.
    #[default]
    #[serde(rename = "classic")]
    Classic = 0,
    /// 2D capsule SDF petals blended into the hub with floating circular peak embers.
    #[serde(rename = "organic_petals")]
    OrganicPetals = 1,
}

impl BarShape {
    /// Returns the human-readable display name.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Classic => "Classic",
            Self::OrganicPetals => "Organic Petals",
        }
    }

    /// Toggles between [`Self::Classic`] and [`Self::OrganicPetals`].
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Classic => Self::OrganicPetals,
            Self::OrganicPetals => Self::Classic,
        }
    }
}

/// Geometry style rendered by the single-pass radial GPU shader and CPU LUT fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(i32)]
pub enum RadialStyle {
    /// Dual-layer periodic Catmull-Rom ribbon with silk edge highlight and echo bloom.
    #[default]
    Wave = 0,
    /// Soft radial corona density with harmonic ripple.
    Aura = 1,
    /// 2D Capsule SDF petals blended into hub via `smin` + floating circular peak embers.
    Petals = 2,
    /// 48-spoke rounded-cap bars with floating peak caps and subtle glow.
    Bars = 3,
}

impl RadialStyle {
    /// Returns the integer uniform index (`0..=3`).
    #[must_use]
    pub const fn as_index(self) -> i32 {
        self as i32
    }

    /// Returns `true` when the style shows peak indicators (Petals and Bars).
    #[must_use]
    pub const fn supports_peaks(self) -> bool {
        matches!(self, Self::Petals | Self::Bars)
    }
}

/// Angular frequency-band symmetry layout for radial visualizers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(i32)]
pub enum SymmetryMode {
    /// Full-resolution 24-band bilateral mirror (bass at bottom, treble at top).
    #[default]
    #[serde(rename = "bilateral")]
    Mirror2 = 0,
    /// Continuous 360° sweep around the ring.
    #[serde(rename = "full_circle")]
    Radial360 = 1,
    /// 3-fold mirrored lotus motif repeated every 120°.
    #[serde(rename = "three_fold_lotus")]
    Lotus3 = 2,
    /// Legacy 4-quadrant even/odd butterfly symmetry.
    #[serde(rename = "four_quadrant")]
    Quad4 = 3,
}

impl SymmetryMode {
    /// Total number of symmetry modes.
    pub const COUNT: i32 = 4;

    /// Returns the integer uniform index (`0..=3`).
    #[must_use]
    pub const fn as_index(self) -> i32 {
        self as i32
    }

    /// Converts an integer index (wrapping modulo `COUNT`) into a [`SymmetryMode`].
    #[must_use]
    pub const fn from_index(idx: i32) -> Self {
        match idx.rem_euclid(Self::COUNT) {
            1 => Self::Radial360,
            2 => Self::Lotus3,
            3 => Self::Quad4,
            _ => Self::Mirror2,
        }
    }

    /// Returns the human-readable display name.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Mirror2 => "Bilateral",
            Self::Radial360 => "360° Flow",
            Self::Lotus3 => "3-Fold Lotus",
            Self::Quad4 => "4-Quadrant",
        }
    }

    /// Cycles forward through symmetry modes.
    #[must_use]
    pub const fn next(self) -> Self {
        Self::from_index(self as i32 + 1)
    }

    /// Cycles backward through symmetry modes.
    #[must_use]
    pub const fn prev(self) -> Self {
        Self::from_index(self as i32 - 1)
    }
}

/// Auto-gain envelope mode for radial visualizers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(i32)]
pub enum AgcMode {
    /// Balanced dual-envelope auto-gain (2.2 s release, 26–44 dB span).
    #[default]
    #[serde(rename = "normal")]
    Normal = 0,
    /// Lively, quick-adapting auto-gain (1.2 s release, 20–32 dB span).
    #[serde(rename = "vivid")]
    Vivid = 1,
    /// Gentle auto-gain preserving track loudness differences (5.0 s release, 32–48 dB span).
    #[serde(rename = "gentle")]
    Lazy = 2,
    /// Fixed `-60..0 dBFS` normalization (no auto-gain).
    #[serde(rename = "off")]
    Off = 3,
}

impl AgcMode {
    /// Total number of AGC modes.
    pub const COUNT: i32 = 4;

    /// Converts an integer index (wrapping modulo `COUNT`) into an [`AgcMode`].
    #[must_use]
    pub const fn from_index(idx: i32) -> Self {
        match idx.rem_euclid(Self::COUNT) {
            1 => Self::Vivid,
            2 => Self::Lazy,
            3 => Self::Off,
            _ => Self::Normal,
        }
    }

    /// Returns the human-readable display name.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Vivid => "Vivid",
            Self::Lazy => "Gentle",
            Self::Off => "Off",
        }
    }

    /// Cycles forward through AGC modes.
    #[must_use]
    pub const fn next(self) -> Self {
        Self::from_index(self as i32 + 1)
    }

    /// Cycles backward through AGC modes.
    #[must_use]
    pub const fn prev(self) -> Self {
        Self::from_index(self as i32 - 1)
    }
}

/// Minimum shared spectral tilt in dB/octave (`0.0`).
pub const MIN_VIZ_TILT_QUARTER_DB: i32 = 0;
/// Maximum shared spectral tilt in quarter-dB/octave (`24` = `6.0 dB/oct`).
pub const MAX_VIZ_TILT_QUARTER_DB: i32 = 24;
/// Default shared spectral tilt in quarter-dB/octave (`17` = `4.25 dB/oct`).
pub const DEFAULT_VIZ_TILT_QUARTER_DB: i32 = 17;

/// Minimum shared silence gate threshold in dBFS (`-80`).
pub const MIN_VIZ_SILENCE_GATE_DB: i32 = -80;
/// Maximum shared silence gate threshold in dBFS (`-45`).
pub const MAX_VIZ_SILENCE_GATE_DB: i32 = -45;
/// Default shared silence gate threshold in dBFS (`-66`).
pub const DEFAULT_VIZ_SILENCE_GATE_DB: i32 = -66;

/// Per-visualizer customization settings for a radial visualizer mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RadialVizConfig {
    /// Spoke shape (`Classic` or `OrganicPetals`, used by `CircularBars`).
    #[serde(rename = "bar_shape")]
    pub bar_shape: BarShape,
    /// Angular symmetry layout.
    pub symmetry: SymmetryMode,
    /// Auto-gain envelope mode.
    #[serde(rename = "auto_gain")]
    pub agc_mode: AgcMode,
    /// Motion reactivity in percent (`0..=100`).
    #[serde(rename = "reactivity_percent")]
    pub reactivity_pct: u8,
    /// Inter-band spatial smoothing in percent (`0..=100`).
    #[serde(rename = "smoothness_percent")]
    pub smoothness_pct: u8,
    /// OKLCH chroma vibrancy in percent (`0..=150`).
    #[serde(rename = "color_vibrancy_percent")]
    pub vibrancy_pct: u8,
    /// Single-pass analytical outer glow in percent (`0..=100`).
    #[serde(rename = "glow_intensity_percent")]
    pub glow_pct: u8,
    /// Log-spectral-flux beat accent strength in percent (`0..=100`).
    #[serde(rename = "beat_pulse_percent")]
    pub beat_accent_pct: u8,
    /// Continuous ring rotation speed in degrees/sec (`-30..=30`).
    #[serde(rename = "rotation_speed_deg_per_sec")]
    pub rotation_deg_per_sec: i8,
    /// Calm `0.25 Hz` living breath animation below the silence threshold.
    #[serde(rename = "idle_breathing")]
    pub idle_breath: bool,
    /// Render floating peak embers/caps (used by Petal Bloom and Circular Bars).
    #[serde(rename = "show_peak_markers")]
    pub show_peaks: bool,
}

impl Default for RadialVizConfig {
    fn default() -> Self {
        Self::liquid_halo_default()
    }
}

impl RadialVizConfig {
    /// Curated defaults for [`VisualizerMode::LiquidHalo`].
    #[must_use]
    pub const fn liquid_halo_default() -> Self {
        Self {
            bar_shape: BarShape::Classic,
            symmetry: SymmetryMode::Mirror2,
            agc_mode: AgcMode::Normal,
            reactivity_pct: 75,
            smoothness_pct: 65,
            vibrancy_pct: 110,
            glow_pct: 75,
            beat_accent_pct: 65,
            rotation_deg_per_sec: 3,
            idle_breath: true,
            show_peaks: false,
        }
    }

    /// Curated defaults for [`VisualizerMode::NebulaRing`].
    #[must_use]
    pub const fn nebula_ring_default() -> Self {
        Self {
            bar_shape: BarShape::Classic,
            symmetry: SymmetryMode::Lotus3,
            agc_mode: AgcMode::Normal,
            reactivity_pct: 60,
            smoothness_pct: 85,
            vibrancy_pct: 105,
            glow_pct: 90,
            beat_accent_pct: 55,
            rotation_deg_per_sec: 5,
            idle_breath: true,
            show_peaks: false,
        }
    }

    /// Curated defaults for [`VisualizerMode::CircularBars`].
    #[must_use]
    pub const fn circular_bars_default() -> Self {
        Self {
            bar_shape: BarShape::Classic,
            symmetry: SymmetryMode::Mirror2,
            agc_mode: AgcMode::Normal,
            reactivity_pct: 80,
            smoothness_pct: 35,
            vibrancy_pct: 105,
            glow_pct: 50,
            beat_accent_pct: 50,
            rotation_deg_per_sec: 0,
            idle_breath: false,
            show_peaks: true,
        }
    }

    /// Returns the curated default config for `mode`.
    #[must_use]
    pub const fn default_for(mode: VisualizerMode) -> Self {
        match mode {
            VisualizerMode::NebulaRing => Self::nebula_ring_default(),
            VisualizerMode::CircularBars => Self::circular_bars_default(),
            VisualizerMode::LiquidHalo
            | VisualizerMode::SilkWave
            | VisualizerMode::NorthernAurora
            | VisualizerMode::SpectrumBars
            | VisualizerMode::LedMatrix => Self::liquid_halo_default(),
        }
    }

    /// Validates that all numeric fields are within their allowed domain bounds.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if any percentage or rotation speed is out of range.
    pub fn validate(&self, label: &str) -> Result<(), ConfigError> {
        let checks = [
            ("reactivity_pct", i32::from(self.reactivity_pct), 0, 100),
            ("smoothness_pct", i32::from(self.smoothness_pct), 0, 100),
            ("vibrancy_pct", i32::from(self.vibrancy_pct), 0, 150),
            ("glow_pct", i32::from(self.glow_pct), 0, 100),
            ("beat_accent_pct", i32::from(self.beat_accent_pct), 0, 100),
            (
                "rotation_deg_per_sec",
                i32::from(self.rotation_deg_per_sec),
                -30,
                30,
            ),
        ];
        for (field, val, min, max) in checks {
            if !(min..=max).contains(&val) {
                return Err(ConfigError::invalid(format!(
                    "invalid visualizer.{label}.{field}: {val} (expected {min}..={max})"
                )));
            }
        }
        Ok(())
    }

    /// Clamps all numeric fields to their valid domain ranges.
    #[must_use]
    pub const fn sanitized(self) -> Self {
        Self {
            bar_shape: self.bar_shape,
            symmetry: self.symmetry,
            agc_mode: self.agc_mode,
            reactivity_pct: if self.reactivity_pct > 100 {
                100
            } else {
                self.reactivity_pct
            },
            smoothness_pct: if self.smoothness_pct > 100 {
                100
            } else {
                self.smoothness_pct
            },
            vibrancy_pct: if self.vibrancy_pct > 150 {
                150
            } else {
                self.vibrancy_pct
            },
            glow_pct: if self.glow_pct > 100 {
                100
            } else {
                self.glow_pct
            },
            beat_accent_pct: if self.beat_accent_pct > 100 {
                100
            } else {
                self.beat_accent_pct
            },
            rotation_deg_per_sec: if self.rotation_deg_per_sec < -30 {
                -30
            } else if self.rotation_deg_per_sec > 30 {
                30
            } else {
                self.rotation_deg_per_sec
            },
            idle_breath: self.idle_breath,
            show_peaks: self.show_peaks,
        }
    }

    /// Normalized reactivity (`0.0..=1.0`).
    #[must_use]
    pub fn reactivity(self) -> f32 {
        f32::from(self.reactivity_pct.min(100)) / 100.0
    }

    /// Normalized spatial smoothness (`0.0..=1.0`).
    #[must_use]
    pub fn smoothness(self) -> f32 {
        f32::from(self.smoothness_pct.min(100)) / 100.0
    }

    /// Normalized OKLCH vibrancy (`0.0..=1.5`).
    #[must_use]
    pub fn vibrancy(self) -> f32 {
        f32::from(self.vibrancy_pct.min(150)) / 100.0
    }

    /// Normalized outer glow strength (`0.0..=1.0`).
    #[must_use]
    pub fn glow(self) -> f32 {
        f32::from(self.glow_pct.min(100)) / 100.0
    }

    /// Normalized beat accent strength (`0.0..=1.0`).
    #[must_use]
    pub fn beat_accent(self) -> f32 {
        f32::from(self.beat_accent_pct.min(100)) / 100.0
    }

    /// Rotation speed in degrees per second (`-30.0..=30.0`).
    #[must_use]
    pub fn rotation_deg_s(self) -> f32 {
        f32::from(self.rotation_deg_per_sec.clamp(-30, 30))
    }
}

/// Partial JSON override helper so omitted fields inherit each mode's curated preset.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RadialVizConfigPatch {
    #[serde(rename = "bar_shape")]
    bar_shape: Option<BarShape>,
    symmetry: Option<SymmetryMode>,
    #[serde(rename = "auto_gain")]
    agc_mode: Option<AgcMode>,
    #[serde(rename = "reactivity_percent")]
    reactivity_pct: Option<u8>,
    #[serde(rename = "smoothness_percent")]
    smoothness_pct: Option<u8>,
    #[serde(rename = "color_vibrancy_percent")]
    vibrancy_pct: Option<u8>,
    #[serde(rename = "glow_intensity_percent")]
    glow_pct: Option<u8>,
    #[serde(rename = "beat_pulse_percent")]
    beat_accent_pct: Option<u8>,
    #[serde(rename = "rotation_speed_deg_per_sec")]
    rotation_deg_per_sec: Option<i8>,
    #[serde(rename = "idle_breathing")]
    idle_breath: Option<bool>,
    #[serde(rename = "show_peak_markers")]
    show_peaks: Option<bool>,
}

impl RadialVizConfigPatch {
    const fn apply_to(self, base: RadialVizConfig) -> RadialVizConfig {
        RadialVizConfig {
            bar_shape: match self.bar_shape {
                Some(v) => v,
                None => base.bar_shape,
            },
            symmetry: match self.symmetry {
                Some(v) => v,
                None => base.symmetry,
            },
            agc_mode: match self.agc_mode {
                Some(v) => v,
                None => base.agc_mode,
            },
            reactivity_pct: match self.reactivity_pct {
                Some(v) => v,
                None => base.reactivity_pct,
            },
            smoothness_pct: match self.smoothness_pct {
                Some(v) => v,
                None => base.smoothness_pct,
            },
            vibrancy_pct: match self.vibrancy_pct {
                Some(v) => v,
                None => base.vibrancy_pct,
            },
            glow_pct: match self.glow_pct {
                Some(v) => v,
                None => base.glow_pct,
            },
            beat_accent_pct: match self.beat_accent_pct {
                Some(v) => v,
                None => base.beat_accent_pct,
            },
            rotation_deg_per_sec: match self.rotation_deg_per_sec {
                Some(v) => v,
                None => base.rotation_deg_per_sec,
            },
            idle_breath: match self.idle_breath {
                Some(v) => v,
                None => base.idle_breath,
            },
            show_peaks: match self.show_peaks {
                Some(v) => v,
                None => base.show_peaks,
            },
        }
    }
}

fn deserialize_nebula_ring<'de, D>(deserializer: D) -> Result<RadialVizConfig, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let patch = RadialVizConfigPatch::deserialize(deserializer)?;
    Ok(patch.apply_to(RadialVizConfig::nebula_ring_default()))
}

fn deserialize_circular_bars<'de, D>(deserializer: D) -> Result<RadialVizConfig, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let patch = RadialVizConfigPatch::deserialize(deserializer)?;
    Ok(patch.apply_to(RadialVizConfig::circular_bars_default()))
}

fn step_in_slice<T: Copy + PartialEq>(items: &[T], current: T, delta: i32) -> T {
    let step = if delta < 0 { -1_isize } else { 1_isize };
    let idx = items.iter().position(|&v| v == current).unwrap_or(0);
    let next = (idx.cast_signed() + step).rem_euclid(items.len().cast_signed());
    items[next.cast_unsigned()]
}

/// Visual rendering style for linear visualizer modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(i32)]
pub enum LinearStyle {
    /// Dual-layer Catmull-Rom mountain wave with luminous ridge and soft echo.
    #[default]
    #[serde(rename = "silk_wave")]
    SilkWave = 0,
    /// Rounded 2D SDF capsule pillars blended into the horizon baseline.
    #[serde(rename = "pillars")]
    Pillars = 1,
    /// Ambient vertical light curtains with slow harmonic drift.
    #[serde(rename = "aurora")]
    Aurora = 2,
    /// Aligned procedural LED bricks with subtle ghost cells.
    #[serde(rename = "led_matrix")]
    LedMatrix = 3,
}

impl LinearStyle {
    /// Returns the human-readable style name.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::SilkWave => "Silk Wave",
            Self::Pillars => "Pillars",
            Self::Aurora => "Aurora",
            Self::LedMatrix => "LED Matrix",
        }
    }
}

/// Horizontal frequency mapping for linear visualizer modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(i32)]
pub enum LinearLayout {
    /// 48-slot bilateral mirror with sub-bass anchored at horizontal center.
    #[default]
    #[serde(rename = "center_bass")]
    CenterBass = 0,
    /// Traditional 24-band left-to-right `30 Hz .. 18 kHz` layout.
    #[serde(rename = "classic_lr")]
    ClassicLR = 1,
}

impl LinearLayout {
    /// Returns the human-readable layout name.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::CenterBass => "Center Bass",
            Self::ClassicLR => "Classic L-R",
        }
    }

    /// Toggles between [`Self::CenterBass`] and [`Self::ClassicLR`].
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::CenterBass => Self::ClassicLR,
            Self::ClassicLR => Self::CenterBass,
        }
    }
}

/// Vertical baseline topology for [`VisualizerMode::LinearSpectrum`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(i32)]
pub enum HorizonMode {
    /// Horizon line with downward water-like mirror reflection (`reflex_ratio_pct`).
    #[default]
    #[serde(rename = "reflex")]
    Reflex = 0,
    /// Centered 50% / 50% symmetric vertical soundwave.
    #[serde(rename = "symmetric")]
    Symmetric = 1,
    /// Full-height 100% bottom-up meter.
    #[serde(rename = "grounded")]
    Grounded = 2,
}

impl HorizonMode {
    const ALL: [Self; 3] = [Self::Reflex, Self::Symmetric, Self::Grounded];

    /// Returns the human-readable horizon mode name.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Reflex => "Reflex",
            Self::Symmetric => "Symmetric",
            Self::Grounded => "Grounded",
        }
    }

    /// Steps through horizon modes by `delta` (`+1` or `-1`).
    #[must_use]
    pub fn step(self, delta: i32) -> Self {
        step_in_slice(&Self::ALL, self, delta)
    }
}

/// Peak indicator style for [`VisualizerMode::LinearSpectrum`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(i32)]
pub enum LinearPeakStyle {
    /// Glowing floating pill ember with gravity drop and age/proximity fade.
    #[default]
    #[serde(rename = "gravity_ember")]
    GravityEmber = 0,
    /// Crisp horizontal peak cap with age/proximity fade.
    #[serde(rename = "fade_cap")]
    FadeCap = 1,
    /// Continuous glowing peak-envelope contour line.
    #[serde(rename = "peak_line")]
    PeakLine = 2,
    /// Peak indicators disabled.
    #[serde(rename = "off")]
    Off = 3,
}

impl LinearPeakStyle {
    const ALL: [Self; 4] = [Self::GravityEmber, Self::FadeCap, Self::PeakLine, Self::Off];

    /// Returns the human-readable peak style name.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::GravityEmber => "Gravity Ember",
            Self::FadeCap => "Fade Cap",
            Self::PeakLine => "Peak Line",
            Self::Off => "Off",
        }
    }

    /// Steps through peak styles by `delta` (`+1` or `-1`).
    #[must_use]
    pub fn step(self, delta: i32) -> Self {
        step_in_slice(&Self::ALL, self, delta)
    }
}

/// Integer-aligned LED cell pitch in pixels over the `424 px` bar area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum LedPitch {
    /// `8 px` pitch (`6 px` lit + `2 px` gap = `53` segments, `1 px` top/bottom margin).
    #[default]
    #[serde(rename = "8px")]
    Fine8 = 8,
    /// `10 px` pitch (`7 px` lit + `3 px` gap = `42` segments, `3.5 px` top/bottom margin).
    #[serde(rename = "10px")]
    Classic10 = 10,
    /// `12 px` pitch (`9 px` lit + `3 px` gap = `35` segments, `3.5 px` top/bottom margin).
    #[serde(rename = "12px")]
    Bold12 = 12,
}

impl LedPitch {
    const ALL: [Self; 3] = [Self::Fine8, Self::Classic10, Self::Bold12];

    /// Pitch in pixels (`8`, `10`, or `12`).
    #[must_use]
    pub const fn px(self) -> u8 {
        self as u8
    }

    /// Lit brick height in pixels (`6`, `7`, or `9`).
    #[must_use]
    pub const fn lit_px(self) -> u8 {
        match self {
            Self::Fine8 => 6,
            Self::Classic10 => 7,
            Self::Bold12 => 9,
        }
    }

    /// Number of integer-aligned segments fitting inside `424 px`.
    #[must_use]
    pub const fn segment_count(self) -> u8 {
        match self {
            Self::Fine8 => 53,
            Self::Classic10 => 42,
            Self::Bold12 => 35,
        }
    }

    /// Returns the human-readable LED pitch label.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Fine8 => "8 px",
            Self::Classic10 => "10 px",
            Self::Bold12 => "12 px",
        }
    }

    /// Steps through LED pitches by `delta` (`+1` or `-1`).
    #[must_use]
    pub fn step(self, delta: i32) -> Self {
        step_in_slice(&Self::ALL, self, delta)
    }
}

/// Per-visualizer customization settings for linear visualizer modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LinearVizConfig {
    /// Horizontal frequency mapping (`CenterBass` or `ClassicLR`).
    pub layout: LinearLayout,
    /// Vertical baseline topology (`Reflex`, `Symmetric`, `Grounded`).
    pub horizon: HorizonMode,
    /// Auto-gain envelope mode.
    #[serde(rename = "auto_gain")]
    pub agc_mode: AgcMode,
    /// Motion reactivity in percent (`0..=100`).
    #[serde(rename = "reactivity_percent")]
    pub reactivity_pct: u8,
    /// Inter-band spatial smoothing in percent (`0..=100`).
    #[serde(rename = "smoothness_percent")]
    pub smoothness_pct: u8,
    /// OKLCH chroma vibrancy in percent (`0..=150`).
    #[serde(rename = "color_vibrancy_percent")]
    pub vibrancy_pct: u8,
    /// Single-pass analytical outer glow in percent (`0..=100`).
    #[serde(rename = "glow_intensity_percent")]
    pub glow_pct: u8,
    /// Log-spectral-flux beat accent strength in percent (`0..=100`).
    #[serde(rename = "beat_pulse_percent")]
    pub beat_accent_pct: u8,
    /// Downward horizon reflection ratio in percent (`0..=45`, used when `horizon == Reflex`).
    #[serde(rename = "reflex_ratio_percent")]
    pub reflex_ratio_pct: u8,
    /// Peak-hold indicator style.
    pub peak_style: LinearPeakStyle,
    /// Procedural LED cell pitch (`8`, `10`, or `12` px).
    pub led_pitch: LedPitch,
    /// Subtle horizontal reference grid lines.
    pub show_grid: bool,
    /// Calm `0.25 Hz` living breath animation below the silence threshold.
    #[serde(rename = "idle_breathing")]
    pub idle_breath: bool,
}

impl Default for LinearVizConfig {
    fn default() -> Self {
        Self::silk_wave_default()
    }
}

impl LinearVizConfig {
    /// Curated defaults for [`VisualizerMode::SilkWave`].
    #[must_use]
    pub const fn silk_wave_default() -> Self {
        Self {
            layout: LinearLayout::CenterBass,
            horizon: HorizonMode::Reflex,
            agc_mode: AgcMode::Normal,
            reactivity_pct: 65,
            smoothness_pct: 70,
            vibrancy_pct: 105,
            glow_pct: 70,
            beat_accent_pct: 55,
            reflex_ratio_pct: 28,
            peak_style: LinearPeakStyle::Off,
            led_pitch: LedPitch::Fine8,
            show_grid: false,
            idle_breath: true,
        }
    }

    /// Curated defaults for [`VisualizerMode::NorthernAurora`].
    #[must_use]
    pub const fn northern_aurora_default() -> Self {
        Self {
            horizon: HorizonMode::Symmetric,
            agc_mode: AgcMode::Lazy,
            reactivity_pct: 50,
            smoothness_pct: 90,
            vibrancy_pct: 95,
            glow_pct: 88,
            beat_accent_pct: 45,
            ..Self::silk_wave_default()
        }
    }

    /// Curated defaults for [`VisualizerMode::SpectrumBars`].
    #[must_use]
    pub const fn spectrum_bars_default() -> Self {
        Self {
            layout: LinearLayout::ClassicLR,
            reactivity_pct: 75,
            smoothness_pct: 45,
            vibrancy_pct: 115,
            glow_pct: 65,
            reflex_ratio_pct: 22,
            peak_style: LinearPeakStyle::GravityEmber,
            ..Self::silk_wave_default()
        }
    }

    /// Curated defaults for [`VisualizerMode::LedMatrix`].
    #[must_use]
    pub const fn led_matrix_default() -> Self {
        Self {
            layout: LinearLayout::ClassicLR,
            horizon: HorizonMode::Grounded,
            agc_mode: AgcMode::Lazy,
            reactivity_pct: 70,
            smoothness_pct: 15,
            vibrancy_pct: 90,
            glow_pct: 30,
            beat_accent_pct: 35,
            reflex_ratio_pct: 0,
            peak_style: LinearPeakStyle::FadeCap,
            show_grid: true,
            idle_breath: false,
            ..Self::silk_wave_default()
        }
    }

    /// Returns the curated default config for `mode`.
    #[must_use]
    pub const fn default_for(mode: VisualizerMode) -> Self {
        match mode {
            VisualizerMode::NorthernAurora => Self::northern_aurora_default(),
            VisualizerMode::SpectrumBars => Self::spectrum_bars_default(),
            VisualizerMode::LedMatrix => Self::led_matrix_default(),
            VisualizerMode::SilkWave
            | VisualizerMode::LiquidHalo
            | VisualizerMode::NebulaRing
            | VisualizerMode::CircularBars => Self::silk_wave_default(),
        }
    }

    /// Validates all numeric fields against their allowed domain bounds.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if any percentage is out of range.
    pub fn validate(&self, label: &str) -> Result<(), ConfigError> {
        let checks = [
            ("reactivity_pct", i32::from(self.reactivity_pct), 0, 100),
            ("smoothness_pct", i32::from(self.smoothness_pct), 0, 100),
            ("vibrancy_pct", i32::from(self.vibrancy_pct), 0, 150),
            ("glow_pct", i32::from(self.glow_pct), 0, 100),
            ("beat_accent_pct", i32::from(self.beat_accent_pct), 0, 100),
            ("reflex_ratio_pct", i32::from(self.reflex_ratio_pct), 0, 45),
        ];
        for (field, val, min, max) in checks {
            if !(min..=max).contains(&val) {
                return Err(ConfigError::invalid(format!(
                    "invalid visualizer.{label}.{field}: {val} (expected {min}..={max})"
                )));
            }
        }
        Ok(())
    }

    /// Clamps all numeric fields to their valid domain ranges.
    #[must_use]
    pub const fn sanitized(self) -> Self {
        const fn clamp_u8(v: u8, max: u8) -> u8 {
            if v > max { max } else { v }
        }
        Self {
            layout: self.layout,
            horizon: self.horizon,
            agc_mode: self.agc_mode,
            reactivity_pct: clamp_u8(self.reactivity_pct, 100),
            smoothness_pct: clamp_u8(self.smoothness_pct, 100),
            vibrancy_pct: clamp_u8(self.vibrancy_pct, 150),
            glow_pct: clamp_u8(self.glow_pct, 100),
            beat_accent_pct: clamp_u8(self.beat_accent_pct, 100),
            reflex_ratio_pct: clamp_u8(self.reflex_ratio_pct, 45),
            peak_style: self.peak_style,
            led_pitch: self.led_pitch,
            show_grid: self.show_grid,
            idle_breath: self.idle_breath,
        }
    }

    /// Normalized reactivity (`0.0..=1.0`).
    #[must_use]
    pub fn reactivity(self) -> f32 {
        f32::from(self.reactivity_pct.min(100)) / 100.0
    }

    /// Normalized spatial smoothness (`0.0..=1.0`).
    #[must_use]
    pub fn smoothness(self) -> f32 {
        f32::from(self.smoothness_pct.min(100)) / 100.0
    }

    /// Normalized OKLCH vibrancy (`0.0..=1.5`).
    #[must_use]
    pub fn vibrancy(self) -> f32 {
        f32::from(self.vibrancy_pct.min(150)) / 100.0
    }

    /// Normalized outer glow strength (`0.0..=1.0`).
    #[must_use]
    pub fn glow(self) -> f32 {
        f32::from(self.glow_pct.min(100)) / 100.0
    }

    /// Normalized beat accent strength (`0.0..=1.0`).
    #[must_use]
    pub fn beat_accent(self) -> f32 {
        f32::from(self.beat_accent_pct.min(100)) / 100.0
    }

    /// Downward horizon reflection ratio (`0.0..=0.45`).
    #[must_use]
    pub fn reflex_ratio(self) -> f32 {
        f32::from(self.reflex_ratio_pct.min(45)) / 100.0
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LinearVizConfigPatch {
    layout: Option<LinearLayout>,
    horizon: Option<HorizonMode>,
    #[serde(rename = "auto_gain")]
    agc_mode: Option<AgcMode>,
    #[serde(rename = "reactivity_percent")]
    reactivity_pct: Option<u8>,
    #[serde(rename = "smoothness_percent")]
    smoothness_pct: Option<u8>,
    #[serde(rename = "color_vibrancy_percent")]
    vibrancy_pct: Option<u8>,
    #[serde(rename = "glow_intensity_percent")]
    glow_pct: Option<u8>,
    #[serde(rename = "beat_pulse_percent")]
    beat_accent_pct: Option<u8>,
    #[serde(rename = "reflex_ratio_percent")]
    reflex_ratio_pct: Option<u8>,
    peak_style: Option<LinearPeakStyle>,
    led_pitch: Option<LedPitch>,
    show_grid: Option<bool>,
    #[serde(rename = "idle_breathing")]
    idle_breath: Option<bool>,
}

impl LinearVizConfigPatch {
    const fn apply_to(self, base: LinearVizConfig) -> LinearVizConfig {
        LinearVizConfig {
            layout: match self.layout {
                Some(v) => v,
                None => base.layout,
            },
            horizon: match self.horizon {
                Some(v) => v,
                None => base.horizon,
            },
            agc_mode: match self.agc_mode {
                Some(v) => v,
                None => base.agc_mode,
            },
            reactivity_pct: match self.reactivity_pct {
                Some(v) => v,
                None => base.reactivity_pct,
            },
            smoothness_pct: match self.smoothness_pct {
                Some(v) => v,
                None => base.smoothness_pct,
            },
            vibrancy_pct: match self.vibrancy_pct {
                Some(v) => v,
                None => base.vibrancy_pct,
            },
            glow_pct: match self.glow_pct {
                Some(v) => v,
                None => base.glow_pct,
            },
            beat_accent_pct: match self.beat_accent_pct {
                Some(v) => v,
                None => base.beat_accent_pct,
            },
            reflex_ratio_pct: match self.reflex_ratio_pct {
                Some(v) => v,
                None => base.reflex_ratio_pct,
            },
            peak_style: match self.peak_style {
                Some(v) => v,
                None => base.peak_style,
            },
            led_pitch: match self.led_pitch {
                Some(v) => v,
                None => base.led_pitch,
            },
            show_grid: match self.show_grid {
                Some(v) => v,
                None => base.show_grid,
            },
            idle_breath: match self.idle_breath {
                Some(v) => v,
                None => base.idle_breath,
            },
        }
    }
}

impl<'de> Deserialize<'de> for LinearVizConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let patch = LinearVizConfigPatch::deserialize(deserializer)?;
        Ok(patch.apply_to(Self::silk_wave_default()))
    }
}

fn deserialize_northern_aurora<'de, D>(deserializer: D) -> Result<LinearVizConfig, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let patch = LinearVizConfigPatch::deserialize(deserializer)?;
    Ok(patch.apply_to(LinearVizConfig::northern_aurora_default()))
}

fn deserialize_spectrum_bars<'de, D>(deserializer: D) -> Result<LinearVizConfig, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let patch = LinearVizConfigPatch::deserialize(deserializer)?;
    Ok(patch.apply_to(LinearVizConfig::spectrum_bars_default()))
}

fn deserialize_led_matrix<'de, D>(deserializer: D) -> Result<LinearVizConfig, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let patch = LinearVizConfigPatch::deserialize(deserializer)?;
    Ok(patch.apply_to(LinearVizConfig::led_matrix_default()))
}

/// Shared DSP parameters and per-visualizer customization profiles persisted in [`CoreConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VisualizerSettings {
    /// Shared treble tilt in quarter-dB/octave (`0..=24` -> `0.0..=6.0 dB/oct`, default `17` = `4.25`).
    #[serde(
        rename = "treble_tilt_db_per_octave",
        serialize_with = "serialize_tilt_db",
        deserialize_with = "deserialize_tilt_db"
    )]
    pub tilt_quarter_db: i32,
    /// Shared silence threshold in dBFS (`-80..=-45`, default `-66`).
    #[serde(rename = "silence_threshold_dbfs")]
    pub silence_gate_db: i32,
    /// Settings for [`VisualizerMode::LiquidHalo`].
    pub liquid_halo: RadialVizConfig,
    /// Settings for [`VisualizerMode::NebulaRing`].
    #[serde(deserialize_with = "deserialize_nebula_ring")]
    pub nebula_ring: RadialVizConfig,
    /// Settings for [`VisualizerMode::CircularBars`].
    #[serde(deserialize_with = "deserialize_circular_bars")]
    pub circular_bars: RadialVizConfig,
    /// Settings for [`VisualizerMode::SilkWave`].
    pub silk_wave: LinearVizConfig,
    /// Settings for [`VisualizerMode::NorthernAurora`].
    #[serde(deserialize_with = "deserialize_northern_aurora")]
    pub northern_aurora: LinearVizConfig,
    /// Settings for [`VisualizerMode::SpectrumBars`].
    #[serde(deserialize_with = "deserialize_spectrum_bars")]
    pub spectrum_bars: LinearVizConfig,
    /// Settings for [`VisualizerMode::LedMatrix`].
    #[serde(deserialize_with = "deserialize_led_matrix")]
    pub led_matrix: LinearVizConfig,
}

impl Default for VisualizerSettings {
    fn default() -> Self {
        Self {
            tilt_quarter_db: DEFAULT_VIZ_TILT_QUARTER_DB,
            silence_gate_db: DEFAULT_VIZ_SILENCE_GATE_DB,
            liquid_halo: RadialVizConfig::liquid_halo_default(),
            nebula_ring: RadialVizConfig::nebula_ring_default(),
            circular_bars: RadialVizConfig::circular_bars_default(),
            silk_wave: LinearVizConfig::silk_wave_default(),
            northern_aurora: LinearVizConfig::northern_aurora_default(),
            spectrum_bars: LinearVizConfig::spectrum_bars_default(),
            led_matrix: LinearVizConfig::led_matrix_default(),
        }
    }
}

impl VisualizerSettings {
    /// Returns spectral tilt in dB/octave (`0.0..=6.0`).
    #[must_use]
    pub fn tilt_db_per_oct(&self) -> f32 {
        #[expect(
            clippy::cast_precision_loss,
            reason = "tilt_quarter_db is clamped to 0..=24 which is exact in f32"
        )]
        {
            self.tilt_quarter_db
                .clamp(MIN_VIZ_TILT_QUARTER_DB, MAX_VIZ_TILT_QUARTER_DB) as f32
                * 0.25
        }
    }

    /// Returns silence gate threshold in dBFS (`-80.0..=-45.0`).
    #[must_use]
    pub fn silence_gate_dbfs(&self) -> f32 {
        #[expect(
            clippy::cast_precision_loss,
            reason = "silence_gate_db is clamped to -80..=-45 which is exact in f32"
        )]
        {
            self.silence_gate_db
                .clamp(MIN_VIZ_SILENCE_GATE_DB, MAX_VIZ_SILENCE_GATE_DB) as f32
        }
    }

    /// Validates shared DSP settings and all four per-visualizer profiles.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if any field is outside its valid domain range.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !(MIN_VIZ_TILT_QUARTER_DB..=MAX_VIZ_TILT_QUARTER_DB).contains(&self.tilt_quarter_db) {
            return Err(ConfigError::invalid(format!(
                "invalid visualizer.treble_tilt_db_per_octave: {:.2} (expected 0.0..=6.0)",
                f64::from(self.tilt_quarter_db) * 0.25
            )));
        }
        if !(MIN_VIZ_SILENCE_GATE_DB..=MAX_VIZ_SILENCE_GATE_DB).contains(&self.silence_gate_db) {
            return Err(ConfigError::invalid(format!(
                "invalid visualizer.silence_threshold_dbfs: {} (expected {MIN_VIZ_SILENCE_GATE_DB}..={MAX_VIZ_SILENCE_GATE_DB})",
                self.silence_gate_db
            )));
        }
        self.liquid_halo.validate("liquid_halo")?;
        self.nebula_ring.validate("nebula_ring")?;
        self.circular_bars.validate("circular_bars")?;
        self.silk_wave.validate("silk_wave")?;
        self.northern_aurora.validate("northern_aurora")?;
        self.spectrum_bars.validate("spectrum_bars")?;
        self.led_matrix.validate("led_matrix")?;
        Ok(())
    }

    /// Returns the radial config for `mode`, or `None` for linear modes.
    #[must_use]
    pub const fn radial_config(&self, mode: VisualizerMode) -> Option<RadialVizConfig> {
        match mode {
            VisualizerMode::LiquidHalo => Some(self.liquid_halo.sanitized()),
            VisualizerMode::NebulaRing => Some(self.nebula_ring.sanitized()),
            VisualizerMode::CircularBars => Some(self.circular_bars.sanitized()),
            VisualizerMode::SilkWave
            | VisualizerMode::NorthernAurora
            | VisualizerMode::SpectrumBars
            | VisualizerMode::LedMatrix => None,
        }
    }

    /// Returns a mutable reference to the radial config for `mode` (`None` for linear modes).
    #[must_use]
    pub const fn radial_config_mut(
        &mut self,
        mode: VisualizerMode,
    ) -> Option<&mut RadialVizConfig> {
        match mode {
            VisualizerMode::LiquidHalo => Some(&mut self.liquid_halo),
            VisualizerMode::NebulaRing => Some(&mut self.nebula_ring),
            VisualizerMode::CircularBars => Some(&mut self.circular_bars),
            VisualizerMode::SilkWave
            | VisualizerMode::NorthernAurora
            | VisualizerMode::SpectrumBars
            | VisualizerMode::LedMatrix => None,
        }
    }

    /// Resets `mode`'s radial settings back to its curated defaults.
    pub fn reset_radial_mode(&mut self, mode: VisualizerMode) {
        if let Some(cfg) = self.radial_config_mut(mode) {
            *cfg = RadialVizConfig::default_for(mode);
        }
    }

    /// Returns the linear config for `mode`, or `None` for radial modes.
    #[must_use]
    pub const fn linear_config(&self, mode: VisualizerMode) -> Option<LinearVizConfig> {
        match mode {
            VisualizerMode::SilkWave => Some(self.silk_wave.sanitized()),
            VisualizerMode::NorthernAurora => Some(self.northern_aurora.sanitized()),
            VisualizerMode::SpectrumBars => Some(self.spectrum_bars.sanitized()),
            VisualizerMode::LedMatrix => Some(self.led_matrix.sanitized()),
            VisualizerMode::LiquidHalo
            | VisualizerMode::NebulaRing
            | VisualizerMode::CircularBars => None,
        }
    }

    /// Returns a mutable reference to the linear config for `mode` (`None` for radial modes).
    #[must_use]
    pub const fn linear_config_mut(
        &mut self,
        mode: VisualizerMode,
    ) -> Option<&mut LinearVizConfig> {
        match mode {
            VisualizerMode::SilkWave => Some(&mut self.silk_wave),
            VisualizerMode::NorthernAurora => Some(&mut self.northern_aurora),
            VisualizerMode::SpectrumBars => Some(&mut self.spectrum_bars),
            VisualizerMode::LedMatrix => Some(&mut self.led_matrix),
            VisualizerMode::LiquidHalo
            | VisualizerMode::NebulaRing
            | VisualizerMode::CircularBars => None,
        }
    }

    /// Resets `mode`'s linear settings back to its curated defaults.
    pub fn reset_linear_mode(&mut self, mode: VisualizerMode) {
        if let Some(cfg) = self.linear_config_mut(mode) {
            *cfg = LinearVizConfig::default_for(mode);
        }
    }
}

impl TryFrom<String> for VisualizerMode {
    type Error = String;

    fn try_from(slug: String) -> Result<Self, Self::Error> {
        Self::parse_slug(&slug)
    }
}

impl From<VisualizerMode> for &'static str {
    fn from(mode: VisualizerMode) -> Self {
        mode.slug()
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde serialize_with requires &T"
)]
fn serialize_tilt_db<S>(quarter_db: &i32, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_f64(f64::from(*quarter_db) * 0.25)
}

fn deserialize_tilt_db<'de, D>(deserializer: D) -> Result<i32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let db_per_oct = f64::deserialize(deserializer)?;
    if !db_per_oct.is_finite() || !(0.0..=6.0).contains(&db_per_oct) {
        return Err(serde::de::Error::custom(format!(
            "invalid treble_tilt_db_per_octave {db_per_oct} (expected 0.0..=6.0)"
        )));
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "db_per_oct * 4.0 is bounded to 0.0..=24.0 which fits in i32"
    )]
    Ok((db_per_oct * 4.0).round() as i32)
}

/// Strongly typed appliance configuration persisted as JSON on disk.
///
/// Missing fields deserialize to their defaults, so minimal config files
/// (e.g. `{}` or `{"theme": "peppy"}`) remain valid. Domain newtypes enforce
/// allowed bounds at the deserialization boundary, so an invalid value cannot
/// inhabit this struct.
#[expect(
    clippy::struct_excessive_bools,
    reason = "serialized configuration flags"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoreConfig {
    /// Theme preset override applied on startup; `None` keeps the built-in default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<ThemePreset>,
    /// Cover-art dynamic Material 3 theming mode (default `"subtle-tint"`).
    pub cover_theme_mode: CoverThemeMode,
    /// Marquee scroll rate in fps (`30` or `60`).
    pub marquee_fps: MarqueeFps,
    /// Track title display mode (`"marquee"` or `"split"`, default `"marquee"`).
    pub title_display_mode: TitleDisplayMode,
    /// Rotary encoder volume step percentage per detent (`1..=25`, default `2`).
    pub volume_step_percent: VolumeStepPercent,
    /// Volume HUD auto-dismiss timeout in milliseconds (`250..=30000`, default `4000`).
    pub volume_hud_timeout_ms: VolumeHudTimeoutMs,
    /// Volume HUD fade-out duration in milliseconds (`0..=2000`, default `200`).
    pub volume_hud_fade_ms: VolumeHudFadeMs,
    /// Codec HUD auto-dismiss timeout in milliseconds (`250..=300000`, default `30000`).
    pub codec_hud_timeout_ms: CodecHudTimeoutMs,
    /// Touch UI font scale factor (`1.0..=1.35`, default `1.15`).
    pub font_scale: FontScale,
    /// Whether ambient light drives screen brightness automatically.
    pub auto_brightness_enabled: bool,
    /// Whether the EC12 rotary encoder RGB status LED is enabled.
    pub rotary_led_enabled: bool,
    /// Last user-selected brightness percent while in manual mode (`0..=100`).
    pub brightness_manual_percent: ManualBrightnessPercent,
    /// Force 60 FPS on music visualizations (`false` = 33 Hz / 30 ms, `true` = 60 Hz / 16 ms).
    pub visualizer_force_60fps: bool,
    /// Whether to automatically open the visualizer after playback starts.
    pub visualizer_auto_start: bool,
    /// Delay in seconds after playback starts before auto-opening the visualizer (`1..=60`).
    pub visualizer_auto_start_secs: VisualizerAutoStartSecs,
    /// Default visualization mode (`"liquid_halo"`, `"nebula_ring"`,
    /// `"circular_bars"` / `"radial_fft"`, or `"linear_spectrum"`).
    pub default_visualizer: VisualizerMode,
    /// Shared DSP and per-visualizer customization settings.
    #[serde(default)]
    pub visualizer: VisualizerSettings,
    /// Cover-art lookup, Bluetooth upgrade, and matching settings.
    #[serde(default)]
    pub cover_art: CoverArtSettings,
}

macro_rules! bounded_u32_setting {
    (
        $(#[$meta:meta])*
        $name:ident,
        field = $field:literal,
        min = $min:expr,
        max = $max:expr,
        default = $default:expr
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(try_from = "u32", into = "u32")]
        pub struct $name(u32);

        impl $name {
            /// Minimum allowed value.
            pub const MIN: u32 = $min;
            /// Maximum allowed value.
            pub const MAX: u32 = $max;
            /// Default value.
            pub const DEFAULT: u32 = $default;

            /// Returns the raw `u32` value.
            #[must_use]
            pub const fn value(self) -> u32 {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self(Self::DEFAULT)
            }
        }

        impl TryFrom<u32> for $name {
            type Error = ConfigError;

            fn try_from(val: u32) -> Result<Self, Self::Error> {
                if (Self::MIN..=Self::MAX).contains(&val) {
                    Ok(Self(val))
                } else {
                    Err(ConfigError::invalid(format!(
                        "invalid {} '{val}': expected {}..={}",
                        $field,
                        Self::MIN,
                        Self::MAX
                    )))
                }
            }
        }

        impl From<$name> for u32 {
            fn from(v: $name) -> Self {
                v.0
            }
        }
    };
}

bounded_u32_setting!(
    /// Minimum Bluetooth cover-art dimension threshold (`100..=400` px) below
    /// which background hi-res web upgrade runs.
    BtUpgradeThresholdPx,
    field = "bt_upgrade_threshold_px",
    min = 100,
    max = 400,
    default = speaker_cover_art::DEFAULT_BT_UPGRADE_THRESHOLD_PX
);

bounded_u32_setting!(
    /// Background Bluetooth hi-res upgrade time budget (`1000..=10000` ms).
    BtUpgradeTimeoutMs,
    field = "bt_upgrade_timeout_ms",
    min = 1_000,
    max = 10_000,
    default = speaker_cover_art::DEFAULT_BT_UPGRADE_TIMEOUT_MS
);

bounded_u32_setting!(
    /// Negative cache TTL in minutes (`5..=120` min) for confirmed `NotFound` misses.
    NegativeCacheTtlMins,
    field = "negative_cache_ttl_mins",
    min = 5,
    max = 120,
    default = speaker_cover_art::DEFAULT_NEGATIVE_CACHE_TTL_MINS
);

/// Persisted cover-art retrieval, verification, and provider settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent persisted provider and feature toggles"
)]
pub struct CoverArtSettings {
    /// Enable external track artwork lookup for MPD radio streams.
    pub mpd_track_art_lookup: bool,
    /// Enable Radio-Browser station logo lookup for MPD streams and playlists.
    pub mpd_station_art_lookup: bool,
    /// Enable perceptually verified hi-res web upgrades for low-res Bluetooth BIP art.
    pub bluetooth_hires_upgrade: bool,
    /// Enable web cover-art fallback when Bluetooth provides metadata without BIP art.
    pub bluetooth_web_art_lookup: bool,
    /// Candidate scoring strictness preset (`relaxed`, `balanced`, `strict`).
    pub cover_match_strictness: speaker_cover_art::MatchStrictness,
    /// Enable Deezer Public Search API (Primary).
    pub provider_deezer: bool,
    /// Enable iTunes Search API (Secondary).
    pub provider_itunes: bool,
    /// Enable `MusicBrainz` WS/2 + Cover Art Archive (Tertiary).
    pub provider_musicbrainz: bool,
    /// Enable station homepage icon extraction (`manifest` / `apple-touch-icon` / `og:image`).
    pub homepage_icon_fallback: bool,
    /// Trigger Bluetooth hi-res upgrade when `min(width, height) <= threshold`.
    pub bt_upgrade_threshold_px: BtUpgradeThresholdPx,
    /// Time budget for background Bluetooth hi-res upgrade lookups.
    pub bt_upgrade_timeout_ms: BtUpgradeTimeoutMs,
    /// TTL in minutes for confirmed `NotFound` negative cache entries.
    pub negative_cache_ttl_mins: NegativeCacheTtlMins,
}

impl Default for CoverArtSettings {
    fn default() -> Self {
        Self {
            mpd_track_art_lookup: true,
            mpd_station_art_lookup: true,
            bluetooth_hires_upgrade: true,
            bluetooth_web_art_lookup: true,
            cover_match_strictness: speaker_cover_art::MatchStrictness::Balanced,
            provider_deezer: true,
            provider_itunes: true,
            provider_musicbrainz: true,
            homepage_icon_fallback: true,
            bt_upgrade_threshold_px: BtUpgradeThresholdPx::default(),
            bt_upgrade_timeout_ms: BtUpgradeTimeoutMs::default(),
            negative_cache_ttl_mins: NegativeCacheTtlMins::default(),
        }
    }
}

impl CoverArtSettings {
    /// Projects these persisted settings into a live [`speaker_cover_art::CoverArtConfig`].
    #[must_use]
    pub fn to_cover_art_config(&self) -> speaker_cover_art::CoverArtConfig {
        speaker_cover_art::CoverArtConfig {
            mpd_track_art_lookup: self.mpd_track_art_lookup,
            mpd_station_art_lookup: self.mpd_station_art_lookup,
            bluetooth_hires_upgrade: self.bluetooth_hires_upgrade,
            bluetooth_web_art_lookup: self.bluetooth_web_art_lookup,
            match_strictness: self.cover_match_strictness,
            provider_deezer: self.provider_deezer,
            provider_itunes: self.provider_itunes,
            provider_musicbrainz: self.provider_musicbrainz,
            homepage_icon_fallback: self.homepage_icon_fallback,
            bt_upgrade_threshold_px: self.bt_upgrade_threshold_px.value(),
            bt_upgrade_timeout_ms: self.bt_upgrade_timeout_ms.value(),
            negative_cache_ttl_mins: self.negative_cache_ttl_mins.value(),
            user_agent: Box::from(speaker_cover_art::DEFAULT_USER_AGENT),
        }
    }
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            theme: None,
            cover_theme_mode: CoverThemeMode::default(),
            marquee_fps: MarqueeFps::default(),
            title_display_mode: TitleDisplayMode::default(),
            volume_step_percent: VolumeStepPercent::default(),
            volume_hud_timeout_ms: VolumeHudTimeoutMs::default(),
            volume_hud_fade_ms: VolumeHudFadeMs::default(),
            codec_hud_timeout_ms: CodecHudTimeoutMs::default(),
            font_scale: FontScale::default(),
            auto_brightness_enabled: true,
            rotary_led_enabled: true,
            brightness_manual_percent: ManualBrightnessPercent::DEFAULT,
            visualizer_force_60fps: false,
            visualizer_auto_start: true,
            visualizer_auto_start_secs: VisualizerAutoStartSecs::default(),
            default_visualizer: VisualizerMode::default(),
            visualizer: VisualizerSettings::default(),
            cover_art: CoverArtSettings::default(),
        }
    }
}

impl CoreConfig {
    /// Loads the configuration from `path` via the layered `config` reader.
    ///
    /// A missing file is not an error: defaults are returned with a warning so a
    /// fresh appliance boots unconfigured. Any other read failure, malformed
    /// JSON, an unknown theme slug, or an out-of-range `marquee_fps` is a hard
    /// [`ConfigError`].
    ///
    /// # Errors
    /// Returns [`ConfigError`] for non-missing I/O failures, malformed or
    /// non-conforming JSON (including invalid domain values), while the file
    /// exists.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::metadata(path) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                tracing::warn!(
                    path = %path.display(),
                    "config file not found; using built-in defaults"
                );
                return Ok(Self::default());
            }
            Err(e) => {
                return Err(ConfigError::io(
                    format!("failed to read config {}", path.display()),
                    e,
                ));
            }
        }
        let settings = LayeredConfig::builder()
            .add_source(config::File::from(path).format(config::FileFormat::Json))
            .build()
            .map_err(|e| {
                ConfigError::config(format!("failed to read config {}", path.display()), e)
            })?;
        let config = settings
            .try_deserialize::<Self>()
            .map_err(|e| ConfigError::config(format!("invalid config {}", path.display()), e))?;
        config.visualizer.validate()?;
        Ok(config)
    }

    /// Persists this configuration as pretty JSON to `path`.
    ///
    /// [`MarqueeFps`] makes out-of-domain rates unrepresentable, so every
    /// persistable configuration is valid by construction and can never brick
    /// the daemon at the next boot.
    ///
    /// # Errors
    /// Returns [`ConfigError`] for serialization or file write failures.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        use std::io::Write;

        self.visualizer.validate()?;
        let mut raw = serde_json::to_string_pretty(self).map_err(|e| {
            ConfigError::config(
                format!("failed to serialize config {}", path.display()),
                config::ConfigError::Foreign(Box::new(e)),
            )
        })?;
        raw.push('\n');

        // The `tempfile` crate stages the bytes in a sibling temp file, which
        // is fsynced and then atomically renamed over the target via
        // `persist`: a power loss mid-write can never leave a truncated config
        // that would brick the daemon at the next boot (malformed JSON is a
        // hard error by contract). A failed persist consumes the temp file and
        // deletes it on drop, so no `.tmp` litter survives a failed save.
        let parent = path.parent().unwrap_or(Path::new("."));
        let tmp = tempfile::Builder::new().tempfile_in(parent).map_err(|e| {
            ConfigError::io(format!("failed to create config {}", path.display()), e)
        })?;
        let mut file = tmp.as_file();
        file.write_all(raw.as_bytes()).map_err(|e| {
            ConfigError::io(format!("failed to write config {}", path.display()), e)
        })?;
        file.set_permissions(std::fs::Permissions::from_mode(0o644))
            .map_err(|e| {
                ConfigError::io(format!("failed to chmod config {}", path.display()), e)
            })?;
        file.sync_all().map_err(|e| {
            ConfigError::io(format!("failed to flush config {}", path.display()), e)
        })?;
        tmp.persist(path).map_err(|e| {
            ConfigError::io(
                format!("failed to install config {}", path.display()),
                e.error,
            )
        })?;
        Ok(())
    }

    /// Resolves the effective CLI-independent configuration path.
    ///
    /// Checks the override path first, then checks for [`DEFAULT_CONFIG_PATH`]
    /// (`/etc/screen-manager/config.json`), falling back to [`FALLBACK_CONFIG_PATH`]
    /// (`/etc/speaker-core/config.json`) if it exists on disk.
    #[must_use]
    pub fn resolve_path(override_path: Option<&Path>) -> PathBuf {
        Self::resolve_path_with(override_path, Path::exists)
    }

    /// Resolves the configuration file path with an injectable existence predicate
    /// for hermetic testing across host environments.
    #[must_use]
    pub fn resolve_path_with<F>(override_path: Option<&Path>, exists: F) -> PathBuf
    where
        F: Fn(&Path) -> bool,
    {
        if let Some(path) = override_path {
            path.to_path_buf()
        } else {
            let primary = Path::new(DEFAULT_CONFIG_PATH);
            if exists(primary) {
                primary.to_path_buf()
            } else {
                let fallback = Path::new(FALLBACK_CONFIG_PATH);
                if exists(fallback) {
                    fallback.to_path_buf()
                } else {
                    primary.to_path_buf()
                }
            }
        }
    }
}

#[derive(Debug)]
pub(crate) enum ConfigErrorKind {
    Io {
        context: Box<str>,
        source: io::Error,
    },
    /// Failure surfaced by the layered `config` reader: file access, JSON
    /// parsing, or serde deserialization of the strongly typed [`CoreConfig`].
    /// The foreign error is boxed to keep [`ConfigError`] small by value.
    Config {
        context: Box<str>,
        source: Box<config::ConfigError>,
    },
    InvalidValue {
        message: Box<str>,
    },
}

/// Canonical configuration error wrapping its kind and a captured backtrace.
#[derive(Debug)]
pub struct ConfigError {
    kind: ConfigErrorKind,
    backtrace: Backtrace,
}

impl ConfigError {
    pub(crate) fn new(kind: ConfigErrorKind) -> Self {
        Self {
            kind,
            backtrace: Backtrace::capture(),
        }
    }

    /// Builds an I/O failure for a named config operation.
    pub fn io(context: impl Into<Box<str>>, source: io::Error) -> Self {
        Self::new(ConfigErrorKind::Io {
            context: context.into(),
            source,
        })
    }

    /// Builds a layered-reader failure for a named config operation.
    pub fn config(context: impl Into<Box<str>>, source: config::ConfigError) -> Self {
        Self::new(ConfigErrorKind::Config {
            context: context.into(),
            source: Box::new(source),
        })
    }

    /// Builds a domain validation failure for an out-of-range config value.
    pub fn invalid(message: impl Into<Box<str>>) -> Self {
        Self::new(ConfigErrorKind::InvalidValue {
            message: message.into(),
        })
    }

    /// Returns `true` when the failure was an I/O error reading/writing the file.
    #[must_use]
    pub fn is_io(&self) -> bool {
        matches!(self.kind, ConfigErrorKind::Io { .. })
    }

    /// Returns `true` when the layered `config` reader (access/parse/deserialize) failed.
    #[must_use]
    pub fn is_config(&self) -> bool {
        matches!(self.kind, ConfigErrorKind::Config { .. })
    }

    /// Returns `true` when a value violated the domain validation rules.
    #[must_use]
    pub fn is_invalid_value(&self) -> bool {
        matches!(self.kind, ConfigErrorKind::InvalidValue { .. })
    }

    /// Returns the captured backtrace at error construction time.
    #[must_use]
    pub const fn backtrace(&self) -> &Backtrace {
        &self.backtrace
    }

    fn fmt_kind(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ConfigErrorKind::Io { context, source } => {
                write!(f, "config I/O error: {context}: {source}")
            }
            ConfigErrorKind::Config { context, source } => {
                write!(f, "config error: {context}: {source}")
            }
            ConfigErrorKind::InvalidValue { message } => write!(f, "{message}"),
        }
    }
}

impl_canonical_error_display!(ConfigError);

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            ConfigErrorKind::Io { source, .. } => Some(source),
            ConfigErrorKind::Config { source, .. } => Some(source),
            ConfigErrorKind::InvalidValue { .. } => None,
        }
    }
}

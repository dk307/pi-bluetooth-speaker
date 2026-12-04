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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(try_from = "String", into = "&'static str")]
#[repr(i32)]
pub enum VisualizerMode {
    /// Bilateral 48-bar radial FFT ring around central album art.
    #[default]
    RadialFft = 0,
    /// 24-band Glasberg–Moore ERB linear bar spectrum analyzer.
    LinearSpectrum = 1,
}

impl VisualizerMode {
    /// Total number of registered visualizer screens.
    pub const COUNT: i32 = 2;

    const SLUGS: [(Self, &str); 2] = [
        (Self::RadialFft, "radial_fft"),
        (Self::LinearSpectrum, "linear_spectrum"),
    ];

    /// Returns the canonical config slug (`"radial_fft"` or `"linear_spectrum"`).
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
        "radial_fft"
    }

    /// Parses a canonical config slug back into [`VisualizerMode`].
    ///
    /// # Errors
    /// Returns a human-readable error if `slug` is not a recognized mode slug.
    pub fn parse_slug(slug: &str) -> Result<Self, String> {
        Self::SLUGS
            .iter()
            .find(|&&(_, s)| s == slug)
            .map(|&(m, _)| m)
            .ok_or_else(|| {
                format!(
                    "invalid default_visualizer '{slug}': expected 'radial_fft' or 'linear_spectrum'"
                )
            })
    }

    /// Returns the human-readable visualizer name shown in Screen Settings.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::RadialFft => "Radial FFT",
            Self::LinearSpectrum => "ERB Spectrum",
        }
    }

    /// Returns the Slint `visualizer_mode` integer index (`0` or `1`).
    #[must_use]
    pub const fn as_index(self) -> i32 {
        self as i32
    }

    /// Converts an integer index (wrapping modulo `COUNT`) into a [`VisualizerMode`].
    #[must_use]
    pub const fn from_index(idx: i32) -> Self {
        match idx.rem_euclid(Self::COUNT) {
            1 => Self::LinearSpectrum,
            _ => Self::RadialFft,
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

/// Strongly typed appliance configuration persisted as JSON on disk.
///
/// Missing fields deserialize to their defaults, so minimal config files
/// (e.g. `{}` or `{"theme": "peppy"}`) remain valid. Domain newtypes enforce
/// allowed bounds at the deserialization boundary, so an invalid value cannot
/// inhabit this struct.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent persisted boolean settings on CoreConfig"
)]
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
    /// Last user-selected brightness percent while in manual mode (`0..=100`).
    pub brightness_manual_percent: ManualBrightnessPercent,
    /// Whether the retro segmented LED slit mask overlays the 24-band spectrum.
    pub spectrum_led_mask: bool,
    /// Force 60 FPS on music visualizations (`false` = 33 Hz / 30 ms, `true` = 60 Hz / 16 ms).
    pub visualizer_force_60fps: bool,
    /// Whether to automatically open the visualizer after playback starts.
    pub visualizer_auto_start: bool,
    /// Delay in seconds after playback starts before auto-opening the visualizer (`1..=60`).
    pub visualizer_auto_start_secs: VisualizerAutoStartSecs,
    /// Default visualization mode (`"radial_fft"` or `"linear_spectrum"`).
    pub default_visualizer: VisualizerMode,
    /// Cover-art lookup, Bluetooth upgrade, and matching settings.
    #[serde(default)]
    pub cover_art: CoverArtSettings,
}

/// Minimum Bluetooth cover-art dimension threshold (`100..=400` px) below
/// which background hi-res web upgrade runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct BtUpgradeThresholdPx(u32);

impl BtUpgradeThresholdPx {
    /// Minimum allowed threshold (`100` px).
    pub const MIN: u32 = 100;
    /// Maximum allowed threshold (`400` px).
    pub const MAX: u32 = 400;
    /// Default threshold (`250` px).
    pub const DEFAULT: u32 = speaker_cover_art::config::DEFAULT_BT_UPGRADE_THRESHOLD_PX;

    /// Returns the raw threshold in pixels.
    #[must_use]
    pub const fn value(self) -> u32 {
        self.0
    }
}

impl Default for BtUpgradeThresholdPx {
    fn default() -> Self {
        Self(Self::DEFAULT)
    }
}

impl TryFrom<u32> for BtUpgradeThresholdPx {
    type Error = ConfigError;

    fn try_from(val: u32) -> Result<Self, Self::Error> {
        if (Self::MIN..=Self::MAX).contains(&val) {
            Ok(Self(val))
        } else {
            Err(ConfigError::invalid(format!(
                "invalid bt_upgrade_threshold_px '{val}': expected {}..={}",
                Self::MIN,
                Self::MAX
            )))
        }
    }
}

impl From<BtUpgradeThresholdPx> for u32 {
    fn from(v: BtUpgradeThresholdPx) -> Self {
        v.0
    }
}

/// Background Bluetooth hi-res upgrade time budget (`1000..=10000` ms).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct BtUpgradeTimeoutMs(u32);

impl BtUpgradeTimeoutMs {
    /// Minimum allowed timeout (`1000` ms).
    pub const MIN: u32 = 1_000;
    /// Maximum allowed timeout (`10000` ms).
    pub const MAX: u32 = 10_000;
    /// Default timeout (`4000` ms).
    pub const DEFAULT: u32 = speaker_cover_art::config::DEFAULT_BT_UPGRADE_TIMEOUT_MS;

    /// Returns the raw timeout in milliseconds.
    #[must_use]
    pub const fn value(self) -> u32 {
        self.0
    }
}

impl Default for BtUpgradeTimeoutMs {
    fn default() -> Self {
        Self(Self::DEFAULT)
    }
}

impl TryFrom<u32> for BtUpgradeTimeoutMs {
    type Error = ConfigError;

    fn try_from(val: u32) -> Result<Self, Self::Error> {
        if (Self::MIN..=Self::MAX).contains(&val) {
            Ok(Self(val))
        } else {
            Err(ConfigError::invalid(format!(
                "invalid bt_upgrade_timeout_ms '{val}': expected {}..={}",
                Self::MIN,
                Self::MAX
            )))
        }
    }
}

impl From<BtUpgradeTimeoutMs> for u32 {
    fn from(v: BtUpgradeTimeoutMs) -> Self {
        v.0
    }
}

/// Negative cache TTL in minutes (`5..=120` min) for confirmed `NotFound` misses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct NegativeCacheTtlMins(u32);

impl NegativeCacheTtlMins {
    /// Minimum allowed TTL (`5` min).
    pub const MIN: u32 = 5;
    /// Maximum allowed TTL (`120` min).
    pub const MAX: u32 = 120;
    /// Default TTL (`30` min).
    pub const DEFAULT: u32 = speaker_cover_art::config::DEFAULT_NEGATIVE_CACHE_TTL_MINS;

    /// Returns the raw TTL in minutes.
    #[must_use]
    pub const fn value(self) -> u32 {
        self.0
    }
}

impl Default for NegativeCacheTtlMins {
    fn default() -> Self {
        Self(Self::DEFAULT)
    }
}

impl TryFrom<u32> for NegativeCacheTtlMins {
    type Error = ConfigError;

    fn try_from(val: u32) -> Result<Self, Self::Error> {
        if (Self::MIN..=Self::MAX).contains(&val) {
            Ok(Self(val))
        } else {
            Err(ConfigError::invalid(format!(
                "invalid negative_cache_ttl_mins '{val}': expected {}..={}",
                Self::MIN,
                Self::MAX
            )))
        }
    }
}

impl From<NegativeCacheTtlMins> for u32 {
    fn from(v: NegativeCacheTtlMins) -> Self {
        v.0
    }
}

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
            user_agent: Box::from(speaker_cover_art::config::DEFAULT_USER_AGENT),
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
            brightness_manual_percent: ManualBrightnessPercent::DEFAULT,
            spectrum_led_mask: true,
            visualizer_force_60fps: false,
            visualizer_auto_start: true,
            visualizer_auto_start_secs: VisualizerAutoStartSecs::default(),
            default_visualizer: VisualizerMode::default(),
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

//! Declarative catalog of Screen Settings metadata and Basic/Advanced tiering.
//!
//! [`SETTINGS_CATALOG`] is the single source of truth for:
//! - Which settings belong to [`SettingTier::Basic`] vs [`SettingTier::Advanced`].
//! - Human-readable labels, control kinds ([`SettingControl::Stepper`] or
//!   [`SettingControl::TwoOption`]), and domain bounds/steps sourced directly
//!   from [`crate::config`].
//! - Pure [`CoreConfig`] mutation and row-state projection helpers shared by the
//!   Slint UI shell and integration tests.

use crate::config::{
    BtUpgradeThresholdPx, BtUpgradeTimeoutMs, CODEC_HUD_TIMEOUT_STEP_MS, CodecHudTimeoutMs,
    CoreConfig, MAX_CODEC_HUD_TIMEOUT_MS, MAX_VISUALIZER_AUTO_START_SECS, MAX_VIZ_SILENCE_GATE_DB,
    MAX_VIZ_TILT_QUARTER_DB, MAX_VOLUME_HUD_FADE_MS, MAX_VOLUME_HUD_TIMEOUT_MS,
    MAX_VOLUME_STEP_PERCENT, MIN_CODEC_HUD_TIMEOUT_MS, MIN_VISUALIZER_AUTO_START_SECS,
    MIN_VIZ_SILENCE_GATE_DB, MIN_VIZ_TILT_QUARTER_DB, MIN_VOLUME_HUD_FADE_MS,
    MIN_VOLUME_HUD_TIMEOUT_MS, MIN_VOLUME_STEP_PERCENT, MarqueeFps, NegativeCacheTtlMins,
    TitleDisplayMode, VISUALIZER_AUTO_START_STEP_SECS, VOLUME_HUD_FADE_STEP_MS,
    VisualizerAutoStartSecs, VisualizerMode, VolumeHudFadeMs, VolumeHudTimeoutMs,
    VolumeStepPercent,
};

/// Visibility tier for a setting on the Screen Settings UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingTier {
    /// Shown directly on the Screen Settings screen.
    Basic,
    /// Shown directly on the Cover Art Settings screen.
    CoverArt,
    /// Shown in the dedicated Cover Art Providers sub-screen.
    CoverArtProviders,
    /// Shown in the dedicated Cover Art Advanced sub-screen.
    CoverArtAdvanced,
    /// Shown in the main Music Visualizer Settings screen.
    Visualizer,
    /// Dedicated settings sub-screen for Liquid Halo.
    VizLiquidHalo,
    /// Dedicated settings sub-screen for Nebula Ring.
    VizNebulaRing,
    /// Dedicated settings sub-screen for Circular Bars.
    VizCircularBars,
    /// Dedicated settings sub-screen for Silk Wave.
    VizSilkWave,
    /// Dedicated settings sub-screen for Northern Aurora.
    VizNorthernAurora,
    /// Dedicated settings sub-screen for Spectrum Bars.
    VizSpectrumBars,
    /// Dedicated settings sub-screen for LED Matrix.
    VizLedMatrix,
    /// Hidden by default; revealed only after entering the Advanced sub-screen.
    Advanced,
}

impl SettingTier {
    /// Returns `true` when this tier is an Advanced sub-screen.
    #[must_use]
    pub const fn is_advanced(self) -> bool {
        matches!(self, Self::Advanced | Self::CoverArtAdvanced)
    }

    /// Returns the dedicated settings tier for `mode`.
    #[must_use]
    pub const fn for_visualizer(mode: VisualizerMode) -> Self {
        match mode {
            VisualizerMode::LiquidHalo => Self::VizLiquidHalo,
            VisualizerMode::NebulaRing => Self::VizNebulaRing,
            VisualizerMode::CircularBars => Self::VizCircularBars,
            VisualizerMode::SilkWave => Self::VizSilkWave,
            VisualizerMode::NorthernAurora => Self::VizNorthernAurora,
            VisualizerMode::SpectrumBars => Self::VizSpectrumBars,
            VisualizerMode::LedMatrix => Self::VizLedMatrix,
        }
    }
}

/// Customizable parameter for a per-visualizer radial settings screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadialParam {
    /// Spoke shape (`Classic` vs `Organic Petals`, Circular Bars only).
    BarShape,
    /// Angular symmetry layout (`Bilateral`, `360° Flow`, `3-Fold Lotus`, `4-Quadrant`).
    Symmetry,
    /// Adaptive Gain Control envelope mode (`Normal`, `Vivid`, `Lazy`, `Off`).
    AgcMode,
    /// Attack/decay/gravity reactivity (`0..=100 %`).
    Reactivity,
    /// Inter-band spatial smoothing (`0..=100 %`).
    Smoothness,
    /// OKLCH chroma vibrancy (`0..=150 %`).
    Vibrancy,
    /// Single-pass analytical outer glow (`0..=100 %`).
    Glow,
    /// Log-spectral-flux beat accent strength (`0..=100 %`).
    BeatAccent,
    /// Continuous ring rotation speed (`-30..=+30 °/s`).
    Rotation,
    /// Calm `0.25 Hz` idle breathing below the silence gate (`Off` vs `On`).
    IdleBreath,
    /// Floating peak embers/caps (`Off` vs `On`, Petal Bloom & Circular Bars).
    ShowPeaks,
}

/// Customizable parameter for a per-visualizer linear settings screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinearParam {
    /// Horizontal frequency layout (`Center Bass` vs `Classic L-R`).
    Layout,
    /// Vertical baseline topology (`Reflex`, `Symmetric`, `Grounded`).
    Horizon,
    /// Adaptive Gain Control envelope mode (`Normal`, `Vivid`, `Lazy`, `Off`).
    AgcMode,
    /// Attack/decay/gravity reactivity (`0..=100 %`).
    Reactivity,
    /// Inter-band spatial smoothing (`0..=100 %`).
    Smoothness,
    /// OKLCH chroma vibrancy (`0..=150 %`).
    Vibrancy,
    /// Single-pass analytical outer glow (`0..=100 %`).
    Glow,
    /// Log-spectral-flux beat accent strength (`0..=100 %`).
    BeatAccent,
    /// Downward horizon reflection ratio (`0..=45 %`).
    ReflexRatio,
    /// Peak-hold indicator style (`Gravity Ember`, `Fade Cap`, `Peak Line`, `Off`).
    PeakStyle,
    /// Procedural LED cell pitch (`8 px`, `10 px`, `12 px`, LED Matrix only).
    LedPitch,
    /// Subtle horizontal reference grid (`Off` vs `On`).
    ShowGrid,
    /// Calm `0.25 Hz` idle breathing below the silence gate (`Off` vs `On`).
    IdleBreath,
}

/// Strongly typed identifier for every catalog-driven setting row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingId {
    /// Track title display mode (`Marquee` vs `Split`).
    TitleDisplayMode,
    /// Marquee scroll rate (`30` vs `60` fps).
    MarqueeFps,
    /// Rotary encoder volume step per detent (`1..=25` %).
    VolumeStepPercent,
    /// Volume HUD auto-dismiss timeout (`250..=30000` ms).
    VolumeHudTimeoutMs,
    /// Volume HUD fade-out duration (`0..=2000` ms).
    VolumeHudFadeMs,
    /// Codec HUD auto-dismiss timeout (`250..=300000` ms).
    CodecHudTimeoutMs,
    /// Automatic ambient-light brightness control (`Manual` vs `Auto`).
    AutoBrightness,
    /// EC12 rotary encoder RGB status LED (`Off` vs `On`).
    RotaryLed,
    /// Automatically open the visualizer after playback starts (`Off` vs `On`).
    VisualizerAutoStart,
    /// Delay in seconds before auto-starting the visualizer (`1..=60` s).
    VisualizerAutoStartSecs,
    /// Default visualization mode (`Liquid Halo`, `Nebula Ring`, `Circular Bars`, `Silk Wave`, `Northern Aurora`, `Spectrum Bars`, `LED Matrix`).
    DefaultVisualizer,
    /// Force 60 FPS on music visualizations (`30` = ~33 Hz vs `60` = 60 Hz).
    VisualizerFps,
    /// Shared radial spectral tilt (`0.0..=6.0 dB/oct` in `0.25` steps).
    VisualizerTilt,
    /// Shared radial silence gate (`-80..=-45 dBFS`).
    VisualizerSilenceGate,
    /// Per-visualizer radial setting for `(mode, param)`.
    Radial(VisualizerMode, RadialParam),
    /// Per-visualizer linear setting for `(mode, param)`.
    Linear(VisualizerMode, LinearParam),
    /// Dynamic Material 3 cover-art theming mode (`Off`, `Harmonize`, `Subtle Tint`, `Auto Cover`).
    CoverThemeMode,
    /// Enable external track artwork lookup for MPD radio streams.
    MpdTrackArtLookup,
    /// Enable Radio-Browser station logo lookup for MPD streams and playlists.
    MpdStationArtLookup,
    /// Enable perceptually verified hi-res web upgrades for low-res Bluetooth BIP art.
    BluetoothHiresUpgrade,
    /// Enable web cover-art fallback when Bluetooth provides metadata without BIP art.
    BluetoothWebArtLookup,
    /// Candidate scoring strictness preset (`Relaxed`, `Balanced`, `Strict`).
    CoverMatchStrictness,
    /// Enable Deezer Public Search API.
    ProviderDeezer,
    /// Enable iTunes Search API.
    ProviderItunes,
    /// Enable `MusicBrainz` WS/2 + Cover Art Archive.
    ProviderMusicbrainz,
    /// Enable station homepage icon extraction.
    HomepageIconFallback,
    /// Trigger Bluetooth hi-res upgrade when `min(width, height) <= threshold` (`100..=400` px).
    BtUpgradeThresholdPx,
    /// Time budget for background Bluetooth hi-res upgrade lookups (`1000..=10000` ms).
    BtUpgradeTimeoutMs,
    /// TTL in minutes for confirmed `NotFound` negative cache entries (`5..=120` min).
    NegativeCacheTtlMins,
}

impl SettingId {
    /// All variants of [`SettingId`], used to prove catalog completeness at compile time.
    pub const ALL: [Self; 105] = [
        Self::CoverThemeMode,
        Self::TitleDisplayMode,
        Self::MarqueeFps,
        Self::VolumeStepPercent,
        Self::VolumeHudTimeoutMs,
        Self::VolumeHudFadeMs,
        Self::CodecHudTimeoutMs,
        Self::AutoBrightness,
        Self::RotaryLed,
        Self::VisualizerAutoStart,
        Self::VisualizerAutoStartSecs,
        Self::DefaultVisualizer,
        Self::VisualizerTilt,
        Self::VisualizerSilenceGate,
        Self::VisualizerFps,
        Self::MpdTrackArtLookup,
        Self::MpdStationArtLookup,
        Self::BluetoothHiresUpgrade,
        Self::BluetoothWebArtLookup,
        Self::CoverMatchStrictness,
        Self::ProviderDeezer,
        Self::ProviderItunes,
        Self::ProviderMusicbrainz,
        Self::HomepageIconFallback,
        Self::BtUpgradeThresholdPx,
        Self::BtUpgradeTimeoutMs,
        Self::NegativeCacheTtlMins,
        // Liquid Halo (9)
        Self::Radial(VisualizerMode::LiquidHalo, RadialParam::Symmetry),
        Self::Radial(VisualizerMode::LiquidHalo, RadialParam::AgcMode),
        Self::Radial(VisualizerMode::LiquidHalo, RadialParam::Reactivity),
        Self::Radial(VisualizerMode::LiquidHalo, RadialParam::Smoothness),
        Self::Radial(VisualizerMode::LiquidHalo, RadialParam::Vibrancy),
        Self::Radial(VisualizerMode::LiquidHalo, RadialParam::Glow),
        Self::Radial(VisualizerMode::LiquidHalo, RadialParam::BeatAccent),
        Self::Radial(VisualizerMode::LiquidHalo, RadialParam::Rotation),
        Self::Radial(VisualizerMode::LiquidHalo, RadialParam::IdleBreath),
        // Nebula Ring (9)
        Self::Radial(VisualizerMode::NebulaRing, RadialParam::Symmetry),
        Self::Radial(VisualizerMode::NebulaRing, RadialParam::AgcMode),
        Self::Radial(VisualizerMode::NebulaRing, RadialParam::Reactivity),
        Self::Radial(VisualizerMode::NebulaRing, RadialParam::Smoothness),
        Self::Radial(VisualizerMode::NebulaRing, RadialParam::Vibrancy),
        Self::Radial(VisualizerMode::NebulaRing, RadialParam::Glow),
        Self::Radial(VisualizerMode::NebulaRing, RadialParam::BeatAccent),
        Self::Radial(VisualizerMode::NebulaRing, RadialParam::Rotation),
        Self::Radial(VisualizerMode::NebulaRing, RadialParam::IdleBreath),
        // Circular Bars (11 — unified Classic + Organic Petals)
        Self::Radial(VisualizerMode::CircularBars, RadialParam::BarShape),
        Self::Radial(VisualizerMode::CircularBars, RadialParam::Symmetry),
        Self::Radial(VisualizerMode::CircularBars, RadialParam::AgcMode),
        Self::Radial(VisualizerMode::CircularBars, RadialParam::Reactivity),
        Self::Radial(VisualizerMode::CircularBars, RadialParam::Smoothness),
        Self::Radial(VisualizerMode::CircularBars, RadialParam::Vibrancy),
        Self::Radial(VisualizerMode::CircularBars, RadialParam::Glow),
        Self::Radial(VisualizerMode::CircularBars, RadialParam::BeatAccent),
        Self::Radial(VisualizerMode::CircularBars, RadialParam::Rotation),
        Self::Radial(VisualizerMode::CircularBars, RadialParam::IdleBreath),
        Self::Radial(VisualizerMode::CircularBars, RadialParam::ShowPeaks),
        // Silk Wave (12)
        Self::Linear(VisualizerMode::SilkWave, LinearParam::Layout),
        Self::Linear(VisualizerMode::SilkWave, LinearParam::Horizon),
        Self::Linear(VisualizerMode::SilkWave, LinearParam::AgcMode),
        Self::Linear(VisualizerMode::SilkWave, LinearParam::Reactivity),
        Self::Linear(VisualizerMode::SilkWave, LinearParam::Smoothness),
        Self::Linear(VisualizerMode::SilkWave, LinearParam::Vibrancy),
        Self::Linear(VisualizerMode::SilkWave, LinearParam::Glow),
        Self::Linear(VisualizerMode::SilkWave, LinearParam::BeatAccent),
        Self::Linear(VisualizerMode::SilkWave, LinearParam::ReflexRatio),
        Self::Linear(VisualizerMode::SilkWave, LinearParam::PeakStyle),
        Self::Linear(VisualizerMode::SilkWave, LinearParam::ShowGrid),
        Self::Linear(VisualizerMode::SilkWave, LinearParam::IdleBreath),
        // Northern Aurora (12)
        Self::Linear(VisualizerMode::NorthernAurora, LinearParam::Layout),
        Self::Linear(VisualizerMode::NorthernAurora, LinearParam::Horizon),
        Self::Linear(VisualizerMode::NorthernAurora, LinearParam::AgcMode),
        Self::Linear(VisualizerMode::NorthernAurora, LinearParam::Reactivity),
        Self::Linear(VisualizerMode::NorthernAurora, LinearParam::Smoothness),
        Self::Linear(VisualizerMode::NorthernAurora, LinearParam::Vibrancy),
        Self::Linear(VisualizerMode::NorthernAurora, LinearParam::Glow),
        Self::Linear(VisualizerMode::NorthernAurora, LinearParam::BeatAccent),
        Self::Linear(VisualizerMode::NorthernAurora, LinearParam::ReflexRatio),
        Self::Linear(VisualizerMode::NorthernAurora, LinearParam::PeakStyle),
        Self::Linear(VisualizerMode::NorthernAurora, LinearParam::ShowGrid),
        Self::Linear(VisualizerMode::NorthernAurora, LinearParam::IdleBreath),
        // Spectrum Bars (12)
        Self::Linear(VisualizerMode::SpectrumBars, LinearParam::Layout),
        Self::Linear(VisualizerMode::SpectrumBars, LinearParam::Horizon),
        Self::Linear(VisualizerMode::SpectrumBars, LinearParam::AgcMode),
        Self::Linear(VisualizerMode::SpectrumBars, LinearParam::Reactivity),
        Self::Linear(VisualizerMode::SpectrumBars, LinearParam::Smoothness),
        Self::Linear(VisualizerMode::SpectrumBars, LinearParam::Vibrancy),
        Self::Linear(VisualizerMode::SpectrumBars, LinearParam::Glow),
        Self::Linear(VisualizerMode::SpectrumBars, LinearParam::BeatAccent),
        Self::Linear(VisualizerMode::SpectrumBars, LinearParam::ReflexRatio),
        Self::Linear(VisualizerMode::SpectrumBars, LinearParam::PeakStyle),
        Self::Linear(VisualizerMode::SpectrumBars, LinearParam::ShowGrid),
        Self::Linear(VisualizerMode::SpectrumBars, LinearParam::IdleBreath),
        // LED Matrix (13)
        Self::Linear(VisualizerMode::LedMatrix, LinearParam::Layout),
        Self::Linear(VisualizerMode::LedMatrix, LinearParam::Horizon),
        Self::Linear(VisualizerMode::LedMatrix, LinearParam::AgcMode),
        Self::Linear(VisualizerMode::LedMatrix, LinearParam::Reactivity),
        Self::Linear(VisualizerMode::LedMatrix, LinearParam::Smoothness),
        Self::Linear(VisualizerMode::LedMatrix, LinearParam::Vibrancy),
        Self::Linear(VisualizerMode::LedMatrix, LinearParam::Glow),
        Self::Linear(VisualizerMode::LedMatrix, LinearParam::BeatAccent),
        Self::Linear(VisualizerMode::LedMatrix, LinearParam::ReflexRatio),
        Self::Linear(VisualizerMode::LedMatrix, LinearParam::PeakStyle),
        Self::Linear(VisualizerMode::LedMatrix, LinearParam::LedPitch),
        Self::Linear(VisualizerMode::LedMatrix, LinearParam::ShowGrid),
        Self::Linear(VisualizerMode::LedMatrix, LinearParam::IdleBreath),
    ];

    /// Stable slug key used to identify this setting across the Rust/Slint boundary.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::CoverThemeMode => "cover_theme_mode",
            Self::TitleDisplayMode => "title_display_mode",
            Self::MarqueeFps => "marquee_fps",
            Self::VolumeStepPercent => "volume_step_percent",
            Self::VolumeHudTimeoutMs => "volume_hud_timeout_ms",
            Self::VolumeHudFadeMs => "volume_hud_fade_ms",
            Self::CodecHudTimeoutMs => "codec_hud_timeout_ms",
            Self::AutoBrightness => "auto_brightness",
            Self::RotaryLed => "rotary_led",
            Self::VisualizerAutoStart => "visualizer_auto_start",
            Self::VisualizerAutoStartSecs => "visualizer_auto_start_secs",
            Self::DefaultVisualizer => "default_visualizer",
            Self::VisualizerTilt => "visualizer_tilt",
            Self::VisualizerSilenceGate => "visualizer_silence_gate",
            Self::VisualizerFps => "visualizer_fps",
            Self::MpdTrackArtLookup => "mpd_track_art_lookup",
            Self::MpdStationArtLookup => "mpd_station_art_lookup",
            Self::BluetoothHiresUpgrade => "bluetooth_hires_upgrade",
            Self::BluetoothWebArtLookup => "bluetooth_web_art_lookup",
            Self::CoverMatchStrictness => "cover_match_strictness",
            Self::ProviderDeezer => "provider_deezer",
            Self::ProviderItunes => "provider_itunes",
            Self::ProviderMusicbrainz => "provider_musicbrainz",
            Self::HomepageIconFallback => "homepage_icon_fallback",
            Self::BtUpgradeThresholdPx => "bt_upgrade_threshold_px",
            Self::BtUpgradeTimeoutMs => "bt_upgrade_timeout_ms",
            Self::NegativeCacheTtlMins => "negative_cache_ttl_mins",
            Self::Radial(mode, param) => radial_setting_key(mode, param),
            Self::Linear(mode, param) => linear_setting_key(mode, param),
        }
    }

    /// Parses a setting slug key back into [`SettingId`], returning `None` if unknown.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        SETTINGS_CATALOG
            .iter()
            .find(|desc| desc.key() == key)
            .map(|desc| desc.id)
    }
}

/// UI control shape and domain constraints for a catalog-driven setting row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingControl {
    /// Numeric `−` / `+` stepper bounded by `min..=max` with `step` increments.
    Stepper {
        /// Inclusive minimum value.
        min: i32,
        /// Inclusive maximum value.
        max: i32,
        /// Step increment per tap.
        step: i32,
        /// Display unit suffix (e.g. `"%"` or `"ms"`).
        unit: &'static str,
    },
    /// Two-option segmented toggle (`left_label` when `false`, `right_label` when `true`).
    TwoOption {
        /// Label for the left (`false`) option.
        left_label: &'static str,
        /// Label for the right (`true`) option.
        right_label: &'static str,
    },
    /// Cyclic `<` / `>` selector over named options (scalable to 2+ choices).
    Selector,
}

/// Metadata descriptor for a single setting row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingDescriptor {
    /// Strongly typed setting identifier.
    pub id: SettingId,
    /// User-facing row label.
    pub label: &'static str,
    /// Whether this setting is Basic or Advanced.
    pub tier: SettingTier,
    /// Control kind and domain bounds.
    pub control: SettingControl,
}

impl SettingDescriptor {
    /// Stable slug key for this setting.
    #[must_use]
    pub const fn key(&self) -> &'static str {
        self.id.key()
    }

    /// Returns `true` when this setting belongs to [`SettingTier::Advanced`].
    #[must_use]
    pub const fn is_advanced(&self) -> bool {
        self.tier.is_advanced()
    }
}

/// Ordered catalog of all list-row settings rendered in Screen Settings and Advanced Settings.
pub const SETTINGS_CATALOG: &[SettingDescriptor] = &[
    SettingDescriptor {
        id: SettingId::CoverThemeMode,
        label: "Cover Art Theming",
        tier: SettingTier::Basic,
        control: SettingControl::Selector,
    },
    SettingDescriptor {
        id: SettingId::TitleDisplayMode,
        label: "Track Title",
        tier: SettingTier::Basic,
        control: SettingControl::TwoOption {
            left_label: "Marquee",
            right_label: "Split",
        },
    },
    SettingDescriptor {
        id: SettingId::MarqueeFps,
        label: "Marquee FPS",
        tier: SettingTier::Advanced,
        control: SettingControl::TwoOption {
            left_label: "30",
            right_label: "60",
        },
    },
    SettingDescriptor {
        id: SettingId::VolumeStepPercent,
        label: "Encoder Volume Step",
        tier: SettingTier::Advanced,
        control: SettingControl::Stepper {
            min: MIN_VOLUME_STEP_PERCENT as i32,
            max: MAX_VOLUME_STEP_PERCENT as i32,
            step: 1,
            unit: "%",
        },
    },
    SettingDescriptor {
        id: SettingId::VolumeHudTimeoutMs,
        label: "Volume HUD Timeout",
        tier: SettingTier::Advanced,
        control: SettingControl::Stepper {
            min: MIN_VOLUME_HUD_TIMEOUT_MS.cast_signed(),
            max: MAX_VOLUME_HUD_TIMEOUT_MS.cast_signed(),
            step: MIN_VOLUME_HUD_TIMEOUT_MS.cast_signed(),
            unit: "ms",
        },
    },
    SettingDescriptor {
        id: SettingId::VolumeHudFadeMs,
        label: "Volume HUD Fade",
        tier: SettingTier::Advanced,
        control: SettingControl::Stepper {
            min: MIN_VOLUME_HUD_FADE_MS.cast_signed(),
            max: MAX_VOLUME_HUD_FADE_MS.cast_signed(),
            step: VOLUME_HUD_FADE_STEP_MS.cast_signed(),
            unit: "ms",
        },
    },
    SettingDescriptor {
        id: SettingId::CodecHudTimeoutMs,
        label: "Codec HUD Timeout",
        tier: SettingTier::Advanced,
        control: SettingControl::Stepper {
            min: MIN_CODEC_HUD_TIMEOUT_MS.cast_signed(),
            max: MAX_CODEC_HUD_TIMEOUT_MS.cast_signed(),
            step: CODEC_HUD_TIMEOUT_STEP_MS.cast_signed(),
            unit: "ms",
        },
    },
    SettingDescriptor {
        id: SettingId::AutoBrightness,
        label: "Auto Brightness",
        tier: SettingTier::Basic,
        control: SettingControl::TwoOption {
            left_label: "Manual",
            right_label: "Auto",
        },
    },
    SettingDescriptor {
        id: SettingId::RotaryLed,
        label: "Rotary LED",
        tier: SettingTier::Basic,
        control: SettingControl::TwoOption {
            left_label: "Off",
            right_label: "On",
        },
    },
    SettingDescriptor {
        id: SettingId::VisualizerAutoStart,
        label: "Start Automatically",
        tier: SettingTier::Visualizer,
        control: SettingControl::TwoOption {
            left_label: "Off",
            right_label: "On",
        },
    },
    SettingDescriptor {
        id: SettingId::VisualizerAutoStartSecs,
        label: "Wait Before Starting",
        tier: SettingTier::Visualizer,
        control: SettingControl::Stepper {
            min: MIN_VISUALIZER_AUTO_START_SECS.cast_signed(),
            max: MAX_VISUALIZER_AUTO_START_SECS.cast_signed(),
            step: VISUALIZER_AUTO_START_STEP_SECS.cast_signed(),
            unit: "s",
        },
    },
    SettingDescriptor {
        id: SettingId::DefaultVisualizer,
        label: "Default Visualizer",
        tier: SettingTier::Visualizer,
        control: SettingControl::Selector,
    },
    SettingDescriptor {
        id: SettingId::VisualizerTilt,
        label: "Treble Tilt",
        tier: SettingTier::Visualizer,
        control: SettingControl::Selector,
    },
    SettingDescriptor {
        id: SettingId::VisualizerSilenceGate,
        label: "Silence Threshold",
        tier: SettingTier::Visualizer,
        control: SettingControl::Stepper {
            min: MIN_VIZ_SILENCE_GATE_DB,
            max: MAX_VIZ_SILENCE_GATE_DB,
            step: 1,
            unit: "dBFS",
        },
    },
    SettingDescriptor {
        id: SettingId::VisualizerFps,
        label: "Visualizer Frame Rate",
        tier: SettingTier::Advanced,
        control: SettingControl::TwoOption {
            left_label: "30",
            right_label: "60",
        },
    },
    SettingDescriptor {
        id: SettingId::MpdTrackArtLookup,
        label: "Music Player Online Song Art",
        tier: SettingTier::CoverArt,
        control: SettingControl::TwoOption {
            left_label: "Off",
            right_label: "On",
        },
    },
    SettingDescriptor {
        id: SettingId::MpdStationArtLookup,
        label: "Music Player Online Station Logo",
        tier: SettingTier::CoverArt,
        control: SettingControl::TwoOption {
            left_label: "Off",
            right_label: "On",
        },
    },
    SettingDescriptor {
        id: SettingId::BluetoothHiresUpgrade,
        label: "Replace Blurry Bluetooth Art",
        tier: SettingTier::CoverArt,
        control: SettingControl::TwoOption {
            left_label: "Off",
            right_label: "On",
        },
    },
    SettingDescriptor {
        id: SettingId::BluetoothWebArtLookup,
        label: "Find Missing Bluetooth Art Online",
        tier: SettingTier::CoverArt,
        control: SettingControl::TwoOption {
            left_label: "Off",
            right_label: "On",
        },
    },
    SettingDescriptor {
        id: SettingId::CoverMatchStrictness,
        label: "Online Match Accuracy",
        tier: SettingTier::CoverArt,
        control: SettingControl::Selector,
    },
    SettingDescriptor {
        id: SettingId::ProviderDeezer,
        label: "Deezer",
        tier: SettingTier::CoverArtProviders,
        control: SettingControl::TwoOption {
            left_label: "Off",
            right_label: "On",
        },
    },
    SettingDescriptor {
        id: SettingId::ProviderItunes,
        label: "iTunes",
        tier: SettingTier::CoverArtProviders,
        control: SettingControl::TwoOption {
            left_label: "Off",
            right_label: "On",
        },
    },
    SettingDescriptor {
        id: SettingId::ProviderMusicbrainz,
        label: "MusicBrainz",
        tier: SettingTier::CoverArtProviders,
        control: SettingControl::TwoOption {
            left_label: "Off",
            right_label: "On",
        },
    },
    SettingDescriptor {
        id: SettingId::HomepageIconFallback,
        label: "Radio Station Website Icon",
        tier: SettingTier::CoverArtProviders,
        control: SettingControl::TwoOption {
            left_label: "Off",
            right_label: "On",
        },
    },
    SettingDescriptor {
        id: SettingId::BtUpgradeThresholdPx,
        label: "Upgrade Art Smaller Than",
        tier: SettingTier::CoverArtAdvanced,
        control: SettingControl::Stepper {
            min: BtUpgradeThresholdPx::MIN.cast_signed(),
            max: BtUpgradeThresholdPx::MAX.cast_signed(),
            step: 25,
            unit: "px",
        },
    },
    SettingDescriptor {
        id: SettingId::BtUpgradeTimeoutMs,
        label: "Bluetooth Upgrade Time Limit",
        tier: SettingTier::CoverArtAdvanced,
        control: SettingControl::Stepper {
            min: BtUpgradeTimeoutMs::MIN.cast_signed(),
            max: BtUpgradeTimeoutMs::MAX.cast_signed(),
            step: 500,
            unit: "ms",
        },
    },
    SettingDescriptor {
        id: SettingId::NegativeCacheTtlMins,
        label: "Retry Missing Art After",
        tier: SettingTier::CoverArtAdvanced,
        control: SettingControl::Stepper {
            min: NegativeCacheTtlMins::MIN.cast_signed(),
            max: NegativeCacheTtlMins::MAX.cast_signed(),
            step: 5,
            unit: "min",
        },
    },
    // Per-visualizer sub-screen descriptors: Liquid Halo
    radial_descriptor(VisualizerMode::LiquidHalo, RadialParam::Symmetry),
    radial_descriptor(VisualizerMode::LiquidHalo, RadialParam::AgcMode),
    radial_descriptor(VisualizerMode::LiquidHalo, RadialParam::Reactivity),
    radial_descriptor(VisualizerMode::LiquidHalo, RadialParam::Smoothness),
    radial_descriptor(VisualizerMode::LiquidHalo, RadialParam::Vibrancy),
    radial_descriptor(VisualizerMode::LiquidHalo, RadialParam::Glow),
    radial_descriptor(VisualizerMode::LiquidHalo, RadialParam::BeatAccent),
    radial_descriptor(VisualizerMode::LiquidHalo, RadialParam::Rotation),
    radial_descriptor(VisualizerMode::LiquidHalo, RadialParam::IdleBreath),
    // Nebula Ring
    radial_descriptor(VisualizerMode::NebulaRing, RadialParam::Symmetry),
    radial_descriptor(VisualizerMode::NebulaRing, RadialParam::AgcMode),
    radial_descriptor(VisualizerMode::NebulaRing, RadialParam::Reactivity),
    radial_descriptor(VisualizerMode::NebulaRing, RadialParam::Smoothness),
    radial_descriptor(VisualizerMode::NebulaRing, RadialParam::Vibrancy),
    radial_descriptor(VisualizerMode::NebulaRing, RadialParam::Glow),
    radial_descriptor(VisualizerMode::NebulaRing, RadialParam::BeatAccent),
    radial_descriptor(VisualizerMode::NebulaRing, RadialParam::Rotation),
    radial_descriptor(VisualizerMode::NebulaRing, RadialParam::IdleBreath),
    // Circular Bars (unified Classic + Organic Petals)
    radial_descriptor(VisualizerMode::CircularBars, RadialParam::BarShape),
    radial_descriptor(VisualizerMode::CircularBars, RadialParam::Symmetry),
    radial_descriptor(VisualizerMode::CircularBars, RadialParam::AgcMode),
    radial_descriptor(VisualizerMode::CircularBars, RadialParam::Reactivity),
    radial_descriptor(VisualizerMode::CircularBars, RadialParam::Smoothness),
    radial_descriptor(VisualizerMode::CircularBars, RadialParam::Vibrancy),
    radial_descriptor(VisualizerMode::CircularBars, RadialParam::Glow),
    radial_descriptor(VisualizerMode::CircularBars, RadialParam::BeatAccent),
    radial_descriptor(VisualizerMode::CircularBars, RadialParam::Rotation),
    radial_descriptor(VisualizerMode::CircularBars, RadialParam::IdleBreath),
    radial_descriptor(VisualizerMode::CircularBars, RadialParam::ShowPeaks),
    // Silk Wave
    linear_descriptor(VisualizerMode::SilkWave, LinearParam::Layout),
    linear_descriptor(VisualizerMode::SilkWave, LinearParam::Horizon),
    linear_descriptor(VisualizerMode::SilkWave, LinearParam::AgcMode),
    linear_descriptor(VisualizerMode::SilkWave, LinearParam::Reactivity),
    linear_descriptor(VisualizerMode::SilkWave, LinearParam::Smoothness),
    linear_descriptor(VisualizerMode::SilkWave, LinearParam::Vibrancy),
    linear_descriptor(VisualizerMode::SilkWave, LinearParam::Glow),
    linear_descriptor(VisualizerMode::SilkWave, LinearParam::BeatAccent),
    linear_descriptor(VisualizerMode::SilkWave, LinearParam::ReflexRatio),
    linear_descriptor(VisualizerMode::SilkWave, LinearParam::PeakStyle),
    linear_descriptor(VisualizerMode::SilkWave, LinearParam::ShowGrid),
    linear_descriptor(VisualizerMode::SilkWave, LinearParam::IdleBreath),
    // Northern Aurora
    linear_descriptor(VisualizerMode::NorthernAurora, LinearParam::Layout),
    linear_descriptor(VisualizerMode::NorthernAurora, LinearParam::Horizon),
    linear_descriptor(VisualizerMode::NorthernAurora, LinearParam::AgcMode),
    linear_descriptor(VisualizerMode::NorthernAurora, LinearParam::Reactivity),
    linear_descriptor(VisualizerMode::NorthernAurora, LinearParam::Smoothness),
    linear_descriptor(VisualizerMode::NorthernAurora, LinearParam::Vibrancy),
    linear_descriptor(VisualizerMode::NorthernAurora, LinearParam::Glow),
    linear_descriptor(VisualizerMode::NorthernAurora, LinearParam::BeatAccent),
    linear_descriptor(VisualizerMode::NorthernAurora, LinearParam::ReflexRatio),
    linear_descriptor(VisualizerMode::NorthernAurora, LinearParam::PeakStyle),
    linear_descriptor(VisualizerMode::NorthernAurora, LinearParam::ShowGrid),
    linear_descriptor(VisualizerMode::NorthernAurora, LinearParam::IdleBreath),
    // Spectrum Bars
    linear_descriptor(VisualizerMode::SpectrumBars, LinearParam::Layout),
    linear_descriptor(VisualizerMode::SpectrumBars, LinearParam::Horizon),
    linear_descriptor(VisualizerMode::SpectrumBars, LinearParam::AgcMode),
    linear_descriptor(VisualizerMode::SpectrumBars, LinearParam::Reactivity),
    linear_descriptor(VisualizerMode::SpectrumBars, LinearParam::Smoothness),
    linear_descriptor(VisualizerMode::SpectrumBars, LinearParam::Vibrancy),
    linear_descriptor(VisualizerMode::SpectrumBars, LinearParam::Glow),
    linear_descriptor(VisualizerMode::SpectrumBars, LinearParam::BeatAccent),
    linear_descriptor(VisualizerMode::SpectrumBars, LinearParam::ReflexRatio),
    linear_descriptor(VisualizerMode::SpectrumBars, LinearParam::PeakStyle),
    linear_descriptor(VisualizerMode::SpectrumBars, LinearParam::ShowGrid),
    linear_descriptor(VisualizerMode::SpectrumBars, LinearParam::IdleBreath),
    // LED Matrix
    linear_descriptor(VisualizerMode::LedMatrix, LinearParam::Layout),
    linear_descriptor(VisualizerMode::LedMatrix, LinearParam::Horizon),
    linear_descriptor(VisualizerMode::LedMatrix, LinearParam::AgcMode),
    linear_descriptor(VisualizerMode::LedMatrix, LinearParam::Reactivity),
    linear_descriptor(VisualizerMode::LedMatrix, LinearParam::Smoothness),
    linear_descriptor(VisualizerMode::LedMatrix, LinearParam::Vibrancy),
    linear_descriptor(VisualizerMode::LedMatrix, LinearParam::Glow),
    linear_descriptor(VisualizerMode::LedMatrix, LinearParam::BeatAccent),
    linear_descriptor(VisualizerMode::LedMatrix, LinearParam::ReflexRatio),
    linear_descriptor(VisualizerMode::LedMatrix, LinearParam::PeakStyle),
    linear_descriptor(VisualizerMode::LedMatrix, LinearParam::LedPitch),
    linear_descriptor(VisualizerMode::LedMatrix, LinearParam::ShowGrid),
    linear_descriptor(VisualizerMode::LedMatrix, LinearParam::IdleBreath),
];

const STEPPER_PCT_100: SettingControl = SettingControl::Stepper {
    min: 0,
    max: 100,
    step: 5,
    unit: "%",
};

const STEPPER_PCT_150: SettingControl = SettingControl::Stepper {
    min: 0,
    max: 150,
    step: 5,
    unit: "%",
};

const TOGGLE_OFF_ON: SettingControl = SettingControl::TwoOption {
    left_label: "Off",
    right_label: "On",
};

const RADIAL_PARAM_META: &[(RadialParam, &str, SettingControl)] = &[
    (RadialParam::BarShape, "Bar Shape", SettingControl::Selector),
    (RadialParam::Symmetry, "Symmetry", SettingControl::Selector),
    (RadialParam::AgcMode, "Auto Gain", SettingControl::Selector),
    (RadialParam::Reactivity, "Reactivity", STEPPER_PCT_100),
    (RadialParam::Smoothness, "Smoothness", STEPPER_PCT_100),
    (RadialParam::Vibrancy, "Vibrancy", STEPPER_PCT_150),
    (RadialParam::Glow, "Glow", STEPPER_PCT_100),
    (RadialParam::BeatAccent, "Beat Accent", STEPPER_PCT_100),
    (
        RadialParam::Rotation,
        "Rotation",
        SettingControl::Stepper {
            min: -30,
            max: 30,
            step: 1,
            unit: "°/s",
        },
    ),
    (RadialParam::IdleBreath, "Idle Breathing", TOGGLE_OFF_ON),
    (RadialParam::ShowPeaks, "Peak Markers", TOGGLE_OFF_ON),
];

const fn radial_descriptor(mode: VisualizerMode, param: RadialParam) -> SettingDescriptor {
    let mut i = 0;
    while i < RADIAL_PARAM_META.len() {
        let (p, label, control) = RADIAL_PARAM_META[i];
        if p as u8 == param as u8 {
            return SettingDescriptor {
                id: SettingId::Radial(mode, param),
                label,
                tier: SettingTier::for_visualizer(mode),
                control,
            };
        }
        i += 1;
    }
    unreachable!()
}

const RADIAL_SETTING_KEYS: &[(VisualizerMode, RadialParam, &str)] = &[
    (
        VisualizerMode::LiquidHalo,
        RadialParam::Symmetry,
        "viz_liquid_halo_symmetry",
    ),
    (
        VisualizerMode::LiquidHalo,
        RadialParam::AgcMode,
        "viz_liquid_halo_agc_mode",
    ),
    (
        VisualizerMode::LiquidHalo,
        RadialParam::Reactivity,
        "viz_liquid_halo_reactivity",
    ),
    (
        VisualizerMode::LiquidHalo,
        RadialParam::Smoothness,
        "viz_liquid_halo_smoothness",
    ),
    (
        VisualizerMode::LiquidHalo,
        RadialParam::Vibrancy,
        "viz_liquid_halo_vibrancy",
    ),
    (
        VisualizerMode::LiquidHalo,
        RadialParam::Glow,
        "viz_liquid_halo_glow",
    ),
    (
        VisualizerMode::LiquidHalo,
        RadialParam::BeatAccent,
        "viz_liquid_halo_beat_accent",
    ),
    (
        VisualizerMode::LiquidHalo,
        RadialParam::Rotation,
        "viz_liquid_halo_rotation",
    ),
    (
        VisualizerMode::LiquidHalo,
        RadialParam::IdleBreath,
        "viz_liquid_halo_idle_breath",
    ),
    (
        VisualizerMode::NebulaRing,
        RadialParam::Symmetry,
        "viz_nebula_ring_symmetry",
    ),
    (
        VisualizerMode::NebulaRing,
        RadialParam::AgcMode,
        "viz_nebula_ring_agc_mode",
    ),
    (
        VisualizerMode::NebulaRing,
        RadialParam::Reactivity,
        "viz_nebula_ring_reactivity",
    ),
    (
        VisualizerMode::NebulaRing,
        RadialParam::Smoothness,
        "viz_nebula_ring_smoothness",
    ),
    (
        VisualizerMode::NebulaRing,
        RadialParam::Vibrancy,
        "viz_nebula_ring_vibrancy",
    ),
    (
        VisualizerMode::NebulaRing,
        RadialParam::Glow,
        "viz_nebula_ring_glow",
    ),
    (
        VisualizerMode::NebulaRing,
        RadialParam::BeatAccent,
        "viz_nebula_ring_beat_accent",
    ),
    (
        VisualizerMode::NebulaRing,
        RadialParam::Rotation,
        "viz_nebula_ring_rotation",
    ),
    (
        VisualizerMode::NebulaRing,
        RadialParam::IdleBreath,
        "viz_nebula_ring_idle_breath",
    ),
    (
        VisualizerMode::CircularBars,
        RadialParam::BarShape,
        "viz_circular_bars_bar_shape",
    ),
    (
        VisualizerMode::CircularBars,
        RadialParam::Symmetry,
        "viz_circular_bars_symmetry",
    ),
    (
        VisualizerMode::CircularBars,
        RadialParam::AgcMode,
        "viz_circular_bars_agc_mode",
    ),
    (
        VisualizerMode::CircularBars,
        RadialParam::Reactivity,
        "viz_circular_bars_reactivity",
    ),
    (
        VisualizerMode::CircularBars,
        RadialParam::Smoothness,
        "viz_circular_bars_smoothness",
    ),
    (
        VisualizerMode::CircularBars,
        RadialParam::Vibrancy,
        "viz_circular_bars_vibrancy",
    ),
    (
        VisualizerMode::CircularBars,
        RadialParam::Glow,
        "viz_circular_bars_glow",
    ),
    (
        VisualizerMode::CircularBars,
        RadialParam::BeatAccent,
        "viz_circular_bars_beat_accent",
    ),
    (
        VisualizerMode::CircularBars,
        RadialParam::Rotation,
        "viz_circular_bars_rotation",
    ),
    (
        VisualizerMode::CircularBars,
        RadialParam::IdleBreath,
        "viz_circular_bars_idle_breath",
    ),
    (
        VisualizerMode::CircularBars,
        RadialParam::ShowPeaks,
        "viz_circular_bars_show_peaks",
    ),
];

const fn radial_setting_key(mode: VisualizerMode, param: RadialParam) -> &'static str {
    let mut i = 0;
    while i < RADIAL_SETTING_KEYS.len() {
        let (m, p, key) = RADIAL_SETTING_KEYS[i];
        if m as u8 == mode as u8 && p as u8 == param as u8 {
            return key;
        }
        i += 1;
    }
    "viz_unused"
}

const LINEAR_PARAM_META: &[(LinearParam, &str, SettingControl)] = &[
    (
        LinearParam::Layout,
        "Frequency Layout",
        SettingControl::TwoOption {
            left_label: "Center Bass",
            right_label: "Classic L-R",
        },
    ),
    (
        LinearParam::Horizon,
        "Horizon Mode",
        SettingControl::Selector,
    ),
    (LinearParam::AgcMode, "Auto Gain", SettingControl::Selector),
    (LinearParam::Reactivity, "Reactivity", STEPPER_PCT_100),
    (LinearParam::Smoothness, "Smoothness", STEPPER_PCT_100),
    (LinearParam::Vibrancy, "Vibrancy", STEPPER_PCT_150),
    (LinearParam::Glow, "Glow", STEPPER_PCT_100),
    (LinearParam::BeatAccent, "Beat Accent", STEPPER_PCT_100),
    (
        LinearParam::ReflexRatio,
        "Reflection",
        SettingControl::Stepper {
            min: 0,
            max: 45,
            step: 5,
            unit: "%",
        },
    ),
    (
        LinearParam::PeakStyle,
        "Peak Style",
        SettingControl::Selector,
    ),
    (LinearParam::LedPitch, "LED Pitch", SettingControl::Selector),
    (LinearParam::ShowGrid, "Reference Grid", TOGGLE_OFF_ON),
    (LinearParam::IdleBreath, "Idle Breathing", TOGGLE_OFF_ON),
];

const fn linear_descriptor(mode: VisualizerMode, param: LinearParam) -> SettingDescriptor {
    let mut i = 0;
    while i < LINEAR_PARAM_META.len() {
        let (p, label, control) = LINEAR_PARAM_META[i];
        if p as u8 == param as u8 {
            return SettingDescriptor {
                id: SettingId::Linear(mode, param),
                label,
                tier: SettingTier::for_visualizer(mode),
                control,
            };
        }
        i += 1;
    }
    unreachable!()
}

// Compile-time proof that `RADIAL_PARAM_META` and `LINEAR_PARAM_META` cover
// every variant of `RadialParam` and `LinearParam`.
const _: () = {
    const fn check_radial(p: RadialParam) -> usize {
        match p {
            RadialParam::BarShape
            | RadialParam::Symmetry
            | RadialParam::AgcMode
            | RadialParam::Reactivity
            | RadialParam::Smoothness
            | RadialParam::Vibrancy
            | RadialParam::Glow
            | RadialParam::BeatAccent
            | RadialParam::Rotation
            | RadialParam::IdleBreath
            | RadialParam::ShowPeaks => 11,
        }
    }
    const fn check_linear(p: LinearParam) -> usize {
        match p {
            LinearParam::Layout
            | LinearParam::Horizon
            | LinearParam::AgcMode
            | LinearParam::Reactivity
            | LinearParam::Smoothness
            | LinearParam::Vibrancy
            | LinearParam::Glow
            | LinearParam::BeatAccent
            | LinearParam::ReflexRatio
            | LinearParam::PeakStyle
            | LinearParam::LedPitch
            | LinearParam::ShowGrid
            | LinearParam::IdleBreath => 13,
        }
    }
    assert!(RADIAL_PARAM_META.len() == check_radial(RadialParam::BarShape));
    assert!(LINEAR_PARAM_META.len() == check_linear(LinearParam::Layout));
};

const LINEAR_SETTING_KEYS: &[(VisualizerMode, LinearParam, &str)] = &[
    (
        VisualizerMode::SilkWave,
        LinearParam::Layout,
        "viz_silk_wave_layout",
    ),
    (
        VisualizerMode::SilkWave,
        LinearParam::Horizon,
        "viz_silk_wave_horizon",
    ),
    (
        VisualizerMode::SilkWave,
        LinearParam::AgcMode,
        "viz_silk_wave_agc_mode",
    ),
    (
        VisualizerMode::SilkWave,
        LinearParam::Reactivity,
        "viz_silk_wave_reactivity",
    ),
    (
        VisualizerMode::SilkWave,
        LinearParam::Smoothness,
        "viz_silk_wave_smoothness",
    ),
    (
        VisualizerMode::SilkWave,
        LinearParam::Vibrancy,
        "viz_silk_wave_vibrancy",
    ),
    (
        VisualizerMode::SilkWave,
        LinearParam::Glow,
        "viz_silk_wave_glow",
    ),
    (
        VisualizerMode::SilkWave,
        LinearParam::BeatAccent,
        "viz_silk_wave_beat_accent",
    ),
    (
        VisualizerMode::SilkWave,
        LinearParam::ReflexRatio,
        "viz_silk_wave_reflex_ratio",
    ),
    (
        VisualizerMode::SilkWave,
        LinearParam::PeakStyle,
        "viz_silk_wave_peak_style",
    ),
    (
        VisualizerMode::SilkWave,
        LinearParam::ShowGrid,
        "viz_silk_wave_show_grid",
    ),
    (
        VisualizerMode::SilkWave,
        LinearParam::IdleBreath,
        "viz_silk_wave_idle_breath",
    ),
    (
        VisualizerMode::NorthernAurora,
        LinearParam::Layout,
        "viz_northern_aurora_layout",
    ),
    (
        VisualizerMode::NorthernAurora,
        LinearParam::Horizon,
        "viz_northern_aurora_horizon",
    ),
    (
        VisualizerMode::NorthernAurora,
        LinearParam::AgcMode,
        "viz_northern_aurora_agc_mode",
    ),
    (
        VisualizerMode::NorthernAurora,
        LinearParam::Reactivity,
        "viz_northern_aurora_reactivity",
    ),
    (
        VisualizerMode::NorthernAurora,
        LinearParam::Smoothness,
        "viz_northern_aurora_smoothness",
    ),
    (
        VisualizerMode::NorthernAurora,
        LinearParam::Vibrancy,
        "viz_northern_aurora_vibrancy",
    ),
    (
        VisualizerMode::NorthernAurora,
        LinearParam::Glow,
        "viz_northern_aurora_glow",
    ),
    (
        VisualizerMode::NorthernAurora,
        LinearParam::BeatAccent,
        "viz_northern_aurora_beat_accent",
    ),
    (
        VisualizerMode::NorthernAurora,
        LinearParam::ReflexRatio,
        "viz_northern_aurora_reflex_ratio",
    ),
    (
        VisualizerMode::NorthernAurora,
        LinearParam::PeakStyle,
        "viz_northern_aurora_peak_style",
    ),
    (
        VisualizerMode::NorthernAurora,
        LinearParam::ShowGrid,
        "viz_northern_aurora_show_grid",
    ),
    (
        VisualizerMode::NorthernAurora,
        LinearParam::IdleBreath,
        "viz_northern_aurora_idle_breath",
    ),
    (
        VisualizerMode::SpectrumBars,
        LinearParam::Layout,
        "viz_spectrum_bars_layout",
    ),
    (
        VisualizerMode::SpectrumBars,
        LinearParam::Horizon,
        "viz_spectrum_bars_horizon",
    ),
    (
        VisualizerMode::SpectrumBars,
        LinearParam::AgcMode,
        "viz_spectrum_bars_agc_mode",
    ),
    (
        VisualizerMode::SpectrumBars,
        LinearParam::Reactivity,
        "viz_spectrum_bars_reactivity",
    ),
    (
        VisualizerMode::SpectrumBars,
        LinearParam::Smoothness,
        "viz_spectrum_bars_smoothness",
    ),
    (
        VisualizerMode::SpectrumBars,
        LinearParam::Vibrancy,
        "viz_spectrum_bars_vibrancy",
    ),
    (
        VisualizerMode::SpectrumBars,
        LinearParam::Glow,
        "viz_spectrum_bars_glow",
    ),
    (
        VisualizerMode::SpectrumBars,
        LinearParam::BeatAccent,
        "viz_spectrum_bars_beat_accent",
    ),
    (
        VisualizerMode::SpectrumBars,
        LinearParam::ReflexRatio,
        "viz_spectrum_bars_reflex_ratio",
    ),
    (
        VisualizerMode::SpectrumBars,
        LinearParam::PeakStyle,
        "viz_spectrum_bars_peak_style",
    ),
    (
        VisualizerMode::SpectrumBars,
        LinearParam::ShowGrid,
        "viz_spectrum_bars_show_grid",
    ),
    (
        VisualizerMode::SpectrumBars,
        LinearParam::IdleBreath,
        "viz_spectrum_bars_idle_breath",
    ),
    (
        VisualizerMode::LedMatrix,
        LinearParam::Layout,
        "viz_led_matrix_layout",
    ),
    (
        VisualizerMode::LedMatrix,
        LinearParam::Horizon,
        "viz_led_matrix_horizon",
    ),
    (
        VisualizerMode::LedMatrix,
        LinearParam::AgcMode,
        "viz_led_matrix_agc_mode",
    ),
    (
        VisualizerMode::LedMatrix,
        LinearParam::Reactivity,
        "viz_led_matrix_reactivity",
    ),
    (
        VisualizerMode::LedMatrix,
        LinearParam::Smoothness,
        "viz_led_matrix_smoothness",
    ),
    (
        VisualizerMode::LedMatrix,
        LinearParam::Vibrancy,
        "viz_led_matrix_vibrancy",
    ),
    (
        VisualizerMode::LedMatrix,
        LinearParam::Glow,
        "viz_led_matrix_glow",
    ),
    (
        VisualizerMode::LedMatrix,
        LinearParam::BeatAccent,
        "viz_led_matrix_beat_accent",
    ),
    (
        VisualizerMode::LedMatrix,
        LinearParam::ReflexRatio,
        "viz_led_matrix_reflex_ratio",
    ),
    (
        VisualizerMode::LedMatrix,
        LinearParam::PeakStyle,
        "viz_led_matrix_peak_style",
    ),
    (
        VisualizerMode::LedMatrix,
        LinearParam::LedPitch,
        "viz_led_matrix_led_pitch",
    ),
    (
        VisualizerMode::LedMatrix,
        LinearParam::ShowGrid,
        "viz_led_matrix_show_grid",
    ),
    (
        VisualizerMode::LedMatrix,
        LinearParam::IdleBreath,
        "viz_led_matrix_idle_breath",
    ),
];

const fn linear_setting_key(mode: VisualizerMode, param: LinearParam) -> &'static str {
    let mut i = 0;
    while i < LINEAR_SETTING_KEYS.len() {
        let (m, p, key) = LINEAR_SETTING_KEYS[i];
        if m as u8 == mode as u8 && p as u8 == param as u8 {
            return key;
        }
        i += 1;
    }
    "viz_unused"
}

const fn const_str_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut i = 0;
    while i < ab.len() {
        if ab[i] != bb[i] {
            return false;
        }
        i += 1;
    }
    true
}

const _: () = {
    assert!(SETTINGS_CATALOG.len() == SettingId::ALL.len());

    let mut i = 0;
    while i < SETTINGS_CATALOG.len() {
        let desc = &SETTINGS_CATALOG[i];
        if let SettingControl::Stepper { min, max, step, .. } = desc.control {
            assert!(min <= max, "stepper min must not exceed max");
            assert!(step > 0, "stepper step must be positive");
        }
        i += 1;
    }

    // Prove every SettingId variant appears exactly once in SETTINGS_CATALOG.
    let mut v = 0;
    while v < SettingId::ALL.len() {
        let target = SettingId::ALL[v].key();
        let mut count = 0usize;
        let mut j = 0;
        while j < SETTINGS_CATALOG.len() {
            if const_str_eq(SETTINGS_CATALOG[j].id.key(), target) {
                count += 1;
            }
            j += 1;
        }
        assert!(
            count == 1,
            "every SettingId must appear once in SETTINGS_CATALOG"
        );
        v += 1;
    }
};

/// Looks up a setting descriptor by [`SettingId`].
///
/// # Panics
///
/// Panics if `id` is missing from [`SETTINGS_CATALOG`] (impossible when all
/// variants of [`SettingId`] are registered).
#[must_use]
pub fn find_setting(id: SettingId) -> &'static SettingDescriptor {
    SETTINGS_CATALOG
        .iter()
        .find(|d| d.id == id)
        .expect("every SettingId variant has an entry in SETTINGS_CATALOG")
}

/// Looks up a setting descriptor by its slug key.
#[must_use]
pub fn find_setting_by_key(key: &str) -> Option<&'static SettingDescriptor> {
    SettingId::from_key(key).map(find_setting)
}

/// UI-ready state snapshot for a single setting row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingRowState {
    /// Formatted current value for stepper rows (e.g. `"2 %"`).
    pub value_text: String,
    /// Whether the stepper decrease button should be enabled.
    pub can_decrease: bool,
    /// Whether the stepper increase button should be enabled.
    pub can_increase: bool,
    /// Whether the right option is selected for two-option rows.
    pub right_selected: bool,
}

/// Projects the current [`CoreConfig`] value for `desc` into a [`SettingRowState`].
#[must_use]
pub fn row_state(config: &CoreConfig, desc: &SettingDescriptor) -> SettingRowState {
    match desc.control {
        SettingControl::Stepper { min, max, unit, .. } => {
            let raw = stepper_value(config, desc.id);
            SettingRowState {
                value_text: format!("{raw} {unit}"),
                can_decrease: raw > min,
                can_increase: raw < max,
                right_selected: false,
            }
        }
        SettingControl::TwoOption { .. } => SettingRowState {
            value_text: String::new(),
            can_decrease: false,
            can_increase: false,
            right_selected: two_option_is_right(config, desc.id),
        },
        SettingControl::Selector => {
            let (can_decrease, can_increase) = if desc.id == SettingId::VisualizerTilt {
                (
                    config.visualizer.tilt_quarter_db > MIN_VIZ_TILT_QUARTER_DB,
                    config.visualizer.tilt_quarter_db < MAX_VIZ_TILT_QUARTER_DB,
                )
            } else {
                (true, true)
            };
            SettingRowState {
                value_text: selector_value_text(config, desc.id),
                can_decrease,
                can_increase,
                right_selected: false,
            }
        }
    }
}

/// Applies a relative step (`direction` = `-1` or `+1`, clamped via `signum()`)
/// to a stepper or cyclic selector setting in `config`.
///
/// Returns `true` if `id` is a stepper/selector setting and `config` was updated.
pub fn apply_step(config: &mut CoreConfig, id: SettingId, direction: i32) -> bool {
    let dir = direction.signum();
    if dir == 0 {
        return false;
    }
    let Some(desc) = SETTINGS_CATALOG.iter().find(|d| d.id == id) else {
        return false;
    };
    match desc.control {
        SettingControl::Stepper { min, max, step, .. } => {
            let current = stepper_value(config, id);
            let next = current
                .saturating_add(dir.saturating_mul(step))
                .clamp(min, max);
            set_stepper_value(config, id, next)
        }
        SettingControl::Selector => apply_selector_step(config, id, dir),
        SettingControl::TwoOption { .. } => false,
    }
}

/// Applies a two-option selection (`right_selected`) to `config`.
///
/// Returns `true` if `id` is a two-option setting and `config` was updated.
pub fn apply_toggle(config: &mut CoreConfig, id: SettingId, right_selected: bool) -> bool {
    match id {
        SettingId::TitleDisplayMode => {
            config.title_display_mode = TitleDisplayMode::from_split(right_selected);
            true
        }
        SettingId::MarqueeFps => {
            config.marquee_fps = if right_selected {
                MarqueeFps::FPS_60
            } else {
                MarqueeFps::FPS_30
            };
            true
        }
        SettingId::AutoBrightness => {
            config.auto_brightness_enabled = right_selected;
            true
        }
        SettingId::RotaryLed => {
            config.rotary_led_enabled = right_selected;
            true
        }
        SettingId::VisualizerAutoStart => {
            config.visualizer_auto_start = right_selected;
            true
        }
        SettingId::VisualizerFps => {
            config.visualizer_force_60fps = right_selected;
            true
        }
        SettingId::MpdTrackArtLookup => {
            config.cover_art.mpd_track_art_lookup = right_selected;
            true
        }
        SettingId::MpdStationArtLookup => {
            config.cover_art.mpd_station_art_lookup = right_selected;
            true
        }
        SettingId::BluetoothHiresUpgrade => {
            config.cover_art.bluetooth_hires_upgrade = right_selected;
            true
        }
        SettingId::BluetoothWebArtLookup => {
            config.cover_art.bluetooth_web_art_lookup = right_selected;
            true
        }
        SettingId::ProviderDeezer => {
            config.cover_art.provider_deezer = right_selected;
            true
        }
        SettingId::ProviderItunes => {
            config.cover_art.provider_itunes = right_selected;
            true
        }
        SettingId::ProviderMusicbrainz => {
            config.cover_art.provider_musicbrainz = right_selected;
            true
        }
        SettingId::HomepageIconFallback => {
            config.cover_art.homepage_icon_fallback = right_selected;
            true
        }
        SettingId::Radial(mode, RadialParam::IdleBreath) => {
            if let Some(cfg) = config.visualizer.radial_config_mut(mode) {
                cfg.idle_breath = right_selected;
                true
            } else {
                false
            }
        }
        SettingId::Radial(mode, RadialParam::ShowPeaks) => {
            if let Some(cfg) = config.visualizer.radial_config_mut(mode) {
                cfg.show_peaks = right_selected;
                true
            } else {
                false
            }
        }
        SettingId::Linear(mode, param) => apply_linear_toggle(config, mode, param, right_selected),
        SettingId::VolumeStepPercent
        | SettingId::VolumeHudTimeoutMs
        | SettingId::VolumeHudFadeMs
        | SettingId::CodecHudTimeoutMs
        | SettingId::VisualizerAutoStartSecs
        | SettingId::DefaultVisualizer
        | SettingId::VisualizerTilt
        | SettingId::VisualizerSilenceGate
        | SettingId::CoverThemeMode
        | SettingId::CoverMatchStrictness
        | SettingId::BtUpgradeThresholdPx
        | SettingId::BtUpgradeTimeoutMs
        | SettingId::NegativeCacheTtlMins
        | SettingId::Radial(_, _) => false,
    }
}

fn apply_linear_toggle(
    config: &mut CoreConfig,
    mode: VisualizerMode,
    param: LinearParam,
    right_selected: bool,
) -> bool {
    let Some(cfg) = config.visualizer.linear_config_mut(mode) else {
        return false;
    };
    match param {
        LinearParam::Layout => {
            cfg.layout = if right_selected {
                crate::config::LinearLayout::ClassicLR
            } else {
                crate::config::LinearLayout::CenterBass
            };
            true
        }
        LinearParam::ShowGrid => {
            cfg.show_grid = right_selected;
            true
        }
        LinearParam::IdleBreath => {
            cfg.idle_breath = right_selected;
            true
        }
        _ => false,
    }
}

fn selector_value_text(config: &CoreConfig, id: SettingId) -> String {
    match id {
        SettingId::DefaultVisualizer => config.default_visualizer.display_name().to_string(),
        SettingId::VisualizerTilt => {
            format!("+{:.2} dB/oct", config.visualizer.tilt_db_per_oct())
        }
        SettingId::CoverThemeMode => config.cover_theme_mode.display_name().to_string(),
        SettingId::CoverMatchStrictness => config
            .cover_art
            .cover_match_strictness
            .display_name()
            .to_string(),
        SettingId::Radial(mode, RadialParam::BarShape) => config
            .visualizer
            .radial_config(mode)
            .map_or_else(String::new, |c| c.bar_shape.display_name().to_string()),
        SettingId::Radial(mode, RadialParam::Symmetry) => config
            .visualizer
            .radial_config(mode)
            .map_or_else(String::new, |c| c.symmetry.display_name().to_string()),
        SettingId::Radial(mode, RadialParam::AgcMode) => config
            .visualizer
            .radial_config(mode)
            .map_or_else(String::new, |c| c.agc_mode.display_name().to_string()),
        SettingId::Linear(mode, LinearParam::Horizon) => config
            .visualizer
            .linear_config(mode)
            .map_or_else(String::new, |c| c.horizon.display_name().to_string()),
        SettingId::Linear(mode, LinearParam::AgcMode) => config
            .visualizer
            .linear_config(mode)
            .map_or_else(String::new, |c| c.agc_mode.display_name().to_string()),
        SettingId::Linear(mode, LinearParam::PeakStyle) => config
            .visualizer
            .linear_config(mode)
            .map_or_else(String::new, |c| c.peak_style.display_name().to_string()),
        SettingId::Linear(mode, LinearParam::LedPitch) => config
            .visualizer
            .linear_config(mode)
            .map_or_else(String::new, |c| c.led_pitch.display_name().to_string()),
        _ => String::new(),
    }
}

fn apply_selector_step(config: &mut CoreConfig, id: SettingId, dir: i32) -> bool {
    match id {
        SettingId::DefaultVisualizer => {
            config.default_visualizer = if dir < 0 {
                config.default_visualizer.prev()
            } else {
                config.default_visualizer.next()
            };
            true
        }
        SettingId::VisualizerTilt => {
            let next = config
                .visualizer
                .tilt_quarter_db
                .saturating_add(dir.signum())
                .clamp(MIN_VIZ_TILT_QUARTER_DB, MAX_VIZ_TILT_QUARTER_DB);
            config.visualizer.tilt_quarter_db = next;
            true
        }
        SettingId::CoverThemeMode => {
            config.cover_theme_mode = config.cover_theme_mode.step(dir);
            true
        }
        SettingId::CoverMatchStrictness => {
            config.cover_art.cover_match_strictness =
                config.cover_art.cover_match_strictness.step(dir);
            true
        }
        SettingId::Radial(mode, RadialParam::BarShape) => {
            if let Some(cfg) = config.visualizer.radial_config_mut(mode) {
                cfg.bar_shape = cfg.bar_shape.toggled();
                true
            } else {
                false
            }
        }
        SettingId::Radial(mode, RadialParam::Symmetry) => {
            if let Some(cfg) = config.visualizer.radial_config_mut(mode) {
                cfg.symmetry = if dir < 0 {
                    cfg.symmetry.prev()
                } else {
                    cfg.symmetry.next()
                };
                true
            } else {
                false
            }
        }
        SettingId::Radial(mode, RadialParam::AgcMode) => {
            if let Some(cfg) = config.visualizer.radial_config_mut(mode) {
                cfg.agc_mode = if dir < 0 {
                    cfg.agc_mode.prev()
                } else {
                    cfg.agc_mode.next()
                };
                true
            } else {
                false
            }
        }
        SettingId::Linear(mode, param) => apply_linear_selector_step(config, mode, param, dir),
        _ => false,
    }
}

fn apply_linear_selector_step(
    config: &mut CoreConfig,
    mode: VisualizerMode,
    param: LinearParam,
    dir: i32,
) -> bool {
    let Some(cfg) = config.visualizer.linear_config_mut(mode) else {
        return false;
    };
    match param {
        LinearParam::Horizon => {
            cfg.horizon = cfg.horizon.step(dir);
            true
        }
        LinearParam::AgcMode => {
            cfg.agc_mode = if dir < 0 {
                cfg.agc_mode.prev()
            } else {
                cfg.agc_mode.next()
            };
            true
        }
        LinearParam::PeakStyle => {
            cfg.peak_style = cfg.peak_style.step(dir);
            true
        }
        LinearParam::LedPitch => {
            cfg.led_pitch = cfg.led_pitch.step(dir);
            true
        }
        _ => false,
    }
}

fn stepper_value(config: &CoreConfig, id: SettingId) -> i32 {
    match id {
        SettingId::VolumeStepPercent => i32::from(config.volume_step_percent.value()),
        SettingId::VolumeHudTimeoutMs => i32::try_from(config.volume_hud_timeout_ms.value())
            .expect("validated volume_hud_timeout_ms fits in i32"),
        SettingId::VolumeHudFadeMs => i32::try_from(config.volume_hud_fade_ms.value())
            .expect("validated volume_hud_fade_ms fits in i32"),
        SettingId::CodecHudTimeoutMs => i32::try_from(config.codec_hud_timeout_ms.value())
            .expect("validated codec_hud_timeout_ms fits in i32"),
        SettingId::VisualizerAutoStartSecs => {
            i32::try_from(config.visualizer_auto_start_secs.value())
                .expect("validated visualizer_auto_start_secs fits in i32")
        }
        SettingId::VisualizerSilenceGate => config.visualizer.silence_gate_db,
        SettingId::BtUpgradeThresholdPx => {
            i32::try_from(config.cover_art.bt_upgrade_threshold_px.value())
                .expect("validated bt_upgrade_threshold_px fits in i32")
        }
        SettingId::BtUpgradeTimeoutMs => {
            i32::try_from(config.cover_art.bt_upgrade_timeout_ms.value())
                .expect("validated bt_upgrade_timeout_ms fits in i32")
        }
        SettingId::NegativeCacheTtlMins => {
            i32::try_from(config.cover_art.negative_cache_ttl_mins.value())
                .expect("validated negative_cache_ttl_mins fits in i32")
        }
        SettingId::Radial(mode, param) => {
            let Some(cfg) = config.visualizer.radial_config(mode) else {
                return 0;
            };
            match param {
                RadialParam::Reactivity => i32::from(cfg.reactivity_pct),
                RadialParam::Smoothness => i32::from(cfg.smoothness_pct),
                RadialParam::Vibrancy => i32::from(cfg.vibrancy_pct),
                RadialParam::Glow => i32::from(cfg.glow_pct),
                RadialParam::BeatAccent => i32::from(cfg.beat_accent_pct),
                RadialParam::Rotation => i32::from(cfg.rotation_deg_per_sec),
                _ => 0,
            }
        }
        SettingId::Linear(mode, param) => {
            let Some(cfg) = config.visualizer.linear_config(mode) else {
                return 0;
            };
            match param {
                LinearParam::Reactivity => i32::from(cfg.reactivity_pct),
                LinearParam::Smoothness => i32::from(cfg.smoothness_pct),
                LinearParam::Vibrancy => i32::from(cfg.vibrancy_pct),
                LinearParam::Glow => i32::from(cfg.glow_pct),
                LinearParam::BeatAccent => i32::from(cfg.beat_accent_pct),
                LinearParam::ReflexRatio => i32::from(cfg.reflex_ratio_pct),
                _ => 0,
            }
        }
        SettingId::CoverThemeMode
        | SettingId::TitleDisplayMode
        | SettingId::MarqueeFps
        | SettingId::AutoBrightness
        | SettingId::RotaryLed
        | SettingId::VisualizerAutoStart
        | SettingId::DefaultVisualizer
        | SettingId::VisualizerTilt
        | SettingId::VisualizerFps
        | SettingId::MpdTrackArtLookup
        | SettingId::MpdStationArtLookup
        | SettingId::BluetoothHiresUpgrade
        | SettingId::BluetoothWebArtLookup
        | SettingId::CoverMatchStrictness
        | SettingId::ProviderDeezer
        | SettingId::ProviderItunes
        | SettingId::ProviderMusicbrainz
        | SettingId::HomepageIconFallback => 0,
    }
}

fn set_stepper_value(config: &mut CoreConfig, id: SettingId, value: i32) -> bool {
    match id {
        SettingId::VolumeStepPercent => {
            let clamped = u8::try_from(value.clamp(
                i32::from(MIN_VOLUME_STEP_PERCENT),
                i32::from(MAX_VOLUME_STEP_PERCENT),
            ))
            .expect("clamped volume_step_percent fits in u8");
            config.volume_step_percent = VolumeStepPercent::new(clamped);
            true
        }
        SettingId::VolumeHudTimeoutMs => {
            let clamped = value
                .max(0)
                .cast_unsigned()
                .clamp(MIN_VOLUME_HUD_TIMEOUT_MS, MAX_VOLUME_HUD_TIMEOUT_MS);
            config.volume_hud_timeout_ms = VolumeHudTimeoutMs::new(clamped);
            true
        }
        SettingId::VolumeHudFadeMs => {
            let clamped = value
                .max(0)
                .cast_unsigned()
                .clamp(MIN_VOLUME_HUD_FADE_MS, MAX_VOLUME_HUD_FADE_MS);
            config.volume_hud_fade_ms = VolumeHudFadeMs::new(clamped);
            true
        }
        SettingId::CodecHudTimeoutMs => {
            let clamped = value
                .max(0)
                .cast_unsigned()
                .clamp(MIN_CODEC_HUD_TIMEOUT_MS, MAX_CODEC_HUD_TIMEOUT_MS);
            config.codec_hud_timeout_ms = CodecHudTimeoutMs::new(clamped);
            true
        }
        SettingId::VisualizerAutoStartSecs => {
            let clamped = value.max(0).cast_unsigned().clamp(
                MIN_VISUALIZER_AUTO_START_SECS,
                MAX_VISUALIZER_AUTO_START_SECS,
            );
            config.visualizer_auto_start_secs = VisualizerAutoStartSecs::new(clamped);
            true
        }
        SettingId::VisualizerSilenceGate => {
            config.visualizer.silence_gate_db =
                value.clamp(MIN_VIZ_SILENCE_GATE_DB, MAX_VIZ_SILENCE_GATE_DB);
            true
        }
        SettingId::BtUpgradeThresholdPx => {
            let clamped = value
                .max(0)
                .cast_unsigned()
                .clamp(BtUpgradeThresholdPx::MIN, BtUpgradeThresholdPx::MAX);
            config.cover_art.bt_upgrade_threshold_px =
                BtUpgradeThresholdPx::try_from(clamped).expect("clamped threshold is in range");
            true
        }
        SettingId::BtUpgradeTimeoutMs => {
            let clamped = value
                .max(0)
                .cast_unsigned()
                .clamp(BtUpgradeTimeoutMs::MIN, BtUpgradeTimeoutMs::MAX);
            config.cover_art.bt_upgrade_timeout_ms =
                BtUpgradeTimeoutMs::try_from(clamped).expect("clamped timeout is in range");
            true
        }
        SettingId::NegativeCacheTtlMins => {
            let clamped = value
                .max(0)
                .cast_unsigned()
                .clamp(NegativeCacheTtlMins::MIN, NegativeCacheTtlMins::MAX);
            config.cover_art.negative_cache_ttl_mins =
                NegativeCacheTtlMins::try_from(clamped).expect("clamped ttl is in range");
            true
        }
        SettingId::Radial(mode, param) => set_radial_stepper_value(config, mode, param, value),
        SettingId::Linear(mode, param) => set_linear_stepper_value(config, mode, param, value),
        SettingId::CoverThemeMode
        | SettingId::TitleDisplayMode
        | SettingId::MarqueeFps
        | SettingId::AutoBrightness
        | SettingId::RotaryLed
        | SettingId::VisualizerAutoStart
        | SettingId::DefaultVisualizer
        | SettingId::VisualizerTilt
        | SettingId::VisualizerFps
        | SettingId::MpdTrackArtLookup
        | SettingId::MpdStationArtLookup
        | SettingId::BluetoothHiresUpgrade
        | SettingId::BluetoothWebArtLookup
        | SettingId::CoverMatchStrictness
        | SettingId::ProviderDeezer
        | SettingId::ProviderItunes
        | SettingId::ProviderMusicbrainz
        | SettingId::HomepageIconFallback => false,
    }
}

fn set_linear_stepper_value(
    config: &mut CoreConfig,
    mode: VisualizerMode,
    param: LinearParam,
    value: i32,
) -> bool {
    let Some(cfg) = config.visualizer.linear_config_mut(mode) else {
        return false;
    };
    match param {
        LinearParam::Reactivity => {
            cfg.reactivity_pct = u8::try_from(value.clamp(0, 100)).expect("0..=100 in u8");
            true
        }
        LinearParam::Smoothness => {
            cfg.smoothness_pct = u8::try_from(value.clamp(0, 100)).expect("0..=100 in u8");
            true
        }
        LinearParam::Vibrancy => {
            cfg.vibrancy_pct = u8::try_from(value.clamp(0, 150)).expect("0..=150 in u8");
            true
        }
        LinearParam::Glow => {
            cfg.glow_pct = u8::try_from(value.clamp(0, 100)).expect("0..=100 in u8");
            true
        }
        LinearParam::BeatAccent => {
            cfg.beat_accent_pct = u8::try_from(value.clamp(0, 100)).expect("0..=100 in u8");
            true
        }
        LinearParam::ReflexRatio => {
            cfg.reflex_ratio_pct = u8::try_from(value.clamp(0, 45)).expect("0..=45 in u8");
            true
        }
        _ => false,
    }
}

fn set_radial_stepper_value(
    config: &mut CoreConfig,
    mode: VisualizerMode,
    param: RadialParam,
    value: i32,
) -> bool {
    let Some(cfg) = config.visualizer.radial_config_mut(mode) else {
        return false;
    };
    match param {
        RadialParam::Reactivity => {
            cfg.reactivity_pct = u8::try_from(value.clamp(0, 100)).expect("0..=100 in u8");
            true
        }
        RadialParam::Smoothness => {
            cfg.smoothness_pct = u8::try_from(value.clamp(0, 100)).expect("0..=100 in u8");
            true
        }
        RadialParam::Vibrancy => {
            cfg.vibrancy_pct = u8::try_from(value.clamp(0, 150)).expect("0..=150 in u8");
            true
        }
        RadialParam::Glow => {
            cfg.glow_pct = u8::try_from(value.clamp(0, 100)).expect("0..=100 in u8");
            true
        }
        RadialParam::BeatAccent => {
            cfg.beat_accent_pct = u8::try_from(value.clamp(0, 100)).expect("0..=100 in u8");
            true
        }
        RadialParam::Rotation => {
            cfg.rotation_deg_per_sec = i8::try_from(value.clamp(-30, 30)).expect("-30..=30 in i8");
            true
        }
        _ => false,
    }
}

fn two_option_is_right(config: &CoreConfig, id: SettingId) -> bool {
    match id {
        SettingId::TitleDisplayMode => config.title_display_mode.is_split(),
        SettingId::MarqueeFps => config.marquee_fps == MarqueeFps::FPS_60,
        SettingId::AutoBrightness => config.auto_brightness_enabled,
        SettingId::RotaryLed => config.rotary_led_enabled,
        SettingId::VisualizerAutoStart => config.visualizer_auto_start,
        SettingId::VisualizerFps => config.visualizer_force_60fps,
        SettingId::MpdTrackArtLookup => config.cover_art.mpd_track_art_lookup,
        SettingId::MpdStationArtLookup => config.cover_art.mpd_station_art_lookup,
        SettingId::BluetoothHiresUpgrade => config.cover_art.bluetooth_hires_upgrade,
        SettingId::BluetoothWebArtLookup => config.cover_art.bluetooth_web_art_lookup,
        SettingId::ProviderDeezer => config.cover_art.provider_deezer,
        SettingId::ProviderItunes => config.cover_art.provider_itunes,
        SettingId::ProviderMusicbrainz => config.cover_art.provider_musicbrainz,
        SettingId::HomepageIconFallback => config.cover_art.homepage_icon_fallback,
        SettingId::Radial(mode, RadialParam::IdleBreath) => config
            .visualizer
            .radial_config(mode)
            .is_some_and(|c| c.idle_breath),
        SettingId::Radial(mode, RadialParam::ShowPeaks) => config
            .visualizer
            .radial_config(mode)
            .is_some_and(|c| c.show_peaks),
        SettingId::Linear(mode, LinearParam::Layout) => config
            .visualizer
            .linear_config(mode)
            .is_some_and(|c| c.layout == crate::config::LinearLayout::ClassicLR),
        SettingId::Linear(mode, LinearParam::ShowGrid) => config
            .visualizer
            .linear_config(mode)
            .is_some_and(|c| c.show_grid),
        SettingId::Linear(mode, LinearParam::IdleBreath) => config
            .visualizer
            .linear_config(mode)
            .is_some_and(|c| c.idle_breath),
        SettingId::CoverThemeMode
        | SettingId::VolumeStepPercent
        | SettingId::VolumeHudTimeoutMs
        | SettingId::VolumeHudFadeMs
        | SettingId::CodecHudTimeoutMs
        | SettingId::VisualizerAutoStartSecs
        | SettingId::DefaultVisualizer
        | SettingId::VisualizerTilt
        | SettingId::VisualizerSilenceGate
        | SettingId::CoverMatchStrictness
        | SettingId::BtUpgradeThresholdPx
        | SettingId::BtUpgradeTimeoutMs
        | SettingId::NegativeCacheTtlMins
        | SettingId::Radial(_, _)
        | SettingId::Linear(_, _) => false,
    }
}

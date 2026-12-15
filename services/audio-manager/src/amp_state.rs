//! Amplifier state machine and domain logic.

use std::fmt;

use serde::{Deserialize, Serialize};
use speaker_hardware::{LimiterSlew, PowerModeProfile};

use crate::error::AmpResult;

/// Type alias for the percent-to-raw curve table.
type PercentToRaw = [u16; 101];

/// Curated amplifier listening profile (24 V PVDD presets + `Custom`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ListeningProfile {
    /// Unclamped dynamic presentation (`PMP2`, `-2 dBFS`, Fast/Slow, Soft-Clip Off).
    Reference,
    /// Balanced daily listening (`PMP2`, `-4 dBFS`, Normal/Normal, Soft-Clip On).
    #[default]
    Everyday,
    /// Maximum headroom (`PMP4`, `-3 dBFS`, Fast/Normal, Soft-Clip On).
    HighOutput,
    /// Reduced peak ceiling (`PMP0`, `-18 dBFS`, Normal/Slow, Soft-Clip Off).
    LateNight,
    /// User-edited Advanced parameters diverging from a named preset.
    Custom,
}

impl ListeningProfile {
    /// Canonical lowercase identifier (`"reference"`, `"everyday"`, `"high-output"`, `"late-night"`, `"custom"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reference => "reference",
            Self::Everyday => "everyday",
            Self::HighOutput => "high-output",
            Self::LateNight => "late-night",
            Self::Custom => "custom",
        }
    }

    /// Parses a listening profile from a case-insensitive label.
    ///
    /// # Errors
    /// Returns a descriptive error string for unrecognized profile names.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "reference" => Ok(Self::Reference),
            "everyday" => Ok(Self::Everyday),
            "high-output" | "high_output" => Ok(Self::HighOutput),
            "late-night" | "late_night" => Ok(Self::LateNight),
            "custom" => Ok(Self::Custom),
            _ => Err(format!(
                "invalid listening profile '{raw}': expected reference, everyday, high-output, late-night, or custom"
            )),
        }
    }
}

impl fmt::Display for ListeningProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Persisted amplifier tuning, profile, and global volume cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AmpTuning {
    pub profile: ListeningProfile,
    pub volume_cap_db: i8,
    pub pm_profile: PowerModeProfile,
    pub limiter_threshold_dbfs: i16,
    pub limiter_attack: LimiterSlew,
    pub limiter_release: LimiterSlew,
    pub soft_clip: bool,
}

impl Default for AmpTuning {
    /// Default: `Everyday` profile with `0 dB` global volume cap.
    fn default() -> Self {
        Self {
            profile: ListeningProfile::Everyday,
            volume_cap_db: 0,
            pm_profile: PowerModeProfile::Pmp2,
            limiter_threshold_dbfs: -4,
            limiter_attack: LimiterSlew::Normal,
            limiter_release: LimiterSlew::Normal,
            soft_clip: true,
        }
    }
}

impl AmpTuning {
    /// Minimum allowed global master volume cap (`-24 dB`).
    pub const MIN_VOLUME_CAP_DB: i8 = -24;
    /// Maximum allowed global master volume cap (`0 dB`, never positive gain).
    pub const MAX_VOLUME_CAP_DB: i8 = 0;
    /// Minimum allowed UI/D-Bus limiter threshold (`-24 dBFS`).
    pub const MIN_LIMITER_THRESHOLD_DBFS: i16 = -24;
    /// Maximum allowed UI/D-Bus limiter threshold (`-2 dBFS`, 24 V PVDD knee margin).
    pub const MAX_LIMITER_THRESHOLD_DBFS: i16 = -2;

    /// Returns `true` if `pm` is one of the allowed power mode profiles (`Pmp0`, `Pmp2`, `Pmp4`).
    #[must_use]
    pub const fn is_allowed_pm_profile(pm: PowerModeProfile) -> bool {
        matches!(
            pm,
            PowerModeProfile::Pmp0 | PowerModeProfile::Pmp2 | PowerModeProfile::Pmp4
        )
    }

    /// Parses an allowed power mode profile (`"pmp0"`, `"pmp2"`, `"pmp4"`).
    ///
    /// # Errors
    /// Returns an error for `Pmp1`, `Pmp3`, `Pmp5Custom`, or unrecognized names.
    pub fn parse_pm_profile(raw: &str) -> Result<PowerModeProfile, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pmp0" | "0" => Ok(PowerModeProfile::Pmp0),
            "pmp2" | "2" => Ok(PowerModeProfile::Pmp2),
            "pmp4" | "4" => Ok(PowerModeProfile::Pmp4),
            _ => Err(format!(
                "invalid power mode profile '{raw}': expected pmp0, pmp2, or pmp4"
            )),
        }
    }

    /// Canonical lowercase label for an allowed [`PowerModeProfile`].
    #[must_use]
    pub const fn pm_profile_str(pm: PowerModeProfile) -> &'static str {
        match pm {
            PowerModeProfile::Pmp0 => "pmp0",
            PowerModeProfile::Pmp1 => "pmp1",
            PowerModeProfile::Pmp2 => "pmp2",
            PowerModeProfile::Pmp3 => "pmp3",
            PowerModeProfile::Pmp4 => "pmp4",
            PowerModeProfile::Pmp5Custom => "pmp5",
        }
    }

    /// Validates all tuning bounds.
    ///
    /// # Errors
    /// Returns a descriptive error if any field is outside safe 24 V PVDD bounds.
    pub fn validate(&self) -> Result<(), String> {
        if !(Self::MIN_VOLUME_CAP_DB..=Self::MAX_VOLUME_CAP_DB).contains(&self.volume_cap_db) {
            return Err(format!(
                "volume_cap_db {} out of range {}..={}",
                self.volume_cap_db,
                Self::MIN_VOLUME_CAP_DB,
                Self::MAX_VOLUME_CAP_DB
            ));
        }
        if !Self::is_allowed_pm_profile(self.pm_profile) {
            return Err(format!(
                "power mode profile '{}' is not allowed (expected pmp0, pmp2, or pmp4)",
                Self::pm_profile_str(self.pm_profile)
            ));
        }
        if !(Self::MIN_LIMITER_THRESHOLD_DBFS..=Self::MAX_LIMITER_THRESHOLD_DBFS)
            .contains(&self.limiter_threshold_dbfs)
        {
            return Err(format!(
                "limiter_threshold_dbfs {} out of range {}..={}",
                self.limiter_threshold_dbfs,
                Self::MIN_LIMITER_THRESHOLD_DBFS,
                Self::MAX_LIMITER_THRESHOLD_DBFS
            ));
        }
        Ok(())
    }

    /// Maximum hardware raw volume (`120..=144`) permitted by `volume_cap_db`.
    #[must_use]
    pub fn max_raw_for_cap(&self) -> u16 {
        let clamped_db = self
            .volume_cap_db
            .clamp(Self::MIN_VOLUME_CAP_DB, Self::MAX_VOLUME_CAP_DB);
        u16::try_from(144_i16 + i16::from(clamped_db)).unwrap_or(144)
    }

    /// Applies a [`ListeningProfile`] preset while preserving `volume_cap_db`.
    #[must_use]
    pub const fn with_profile(self, profile: ListeningProfile) -> Self {
        match profile {
            ListeningProfile::Reference => Self {
                profile,
                volume_cap_db: self.volume_cap_db,
                pm_profile: PowerModeProfile::Pmp2,
                limiter_threshold_dbfs: -2,
                limiter_attack: LimiterSlew::Fast,
                limiter_release: LimiterSlew::Slow,
                soft_clip: false,
            },
            ListeningProfile::Everyday => Self {
                profile,
                volume_cap_db: self.volume_cap_db,
                pm_profile: PowerModeProfile::Pmp2,
                limiter_threshold_dbfs: -4,
                limiter_attack: LimiterSlew::Normal,
                limiter_release: LimiterSlew::Normal,
                soft_clip: true,
            },
            ListeningProfile::HighOutput => Self {
                profile,
                volume_cap_db: self.volume_cap_db,
                pm_profile: PowerModeProfile::Pmp4,
                limiter_threshold_dbfs: -3,
                limiter_attack: LimiterSlew::Fast,
                limiter_release: LimiterSlew::Normal,
                soft_clip: true,
            },
            ListeningProfile::LateNight => Self {
                profile,
                volume_cap_db: self.volume_cap_db,
                pm_profile: PowerModeProfile::Pmp0,
                limiter_threshold_dbfs: -18,
                limiter_attack: LimiterSlew::Normal,
                limiter_release: LimiterSlew::Slow,
                soft_clip: false,
            },
            ListeningProfile::Custom => Self { profile, ..self },
        }
    }

    /// Updates global `volume_cap_db` (`-24..=0`) without changing `profile`.
    ///
    /// # Errors
    /// Returns an error if `db` is outside `-24..=0`.
    pub fn with_volume_cap_db(self, db: i8) -> Result<Self, String> {
        if !(Self::MIN_VOLUME_CAP_DB..=Self::MAX_VOLUME_CAP_DB).contains(&db) {
            return Err(format!(
                "volume_cap_db {} out of range {}..={}",
                db,
                Self::MIN_VOLUME_CAP_DB,
                Self::MAX_VOLUME_CAP_DB
            ));
        }
        Ok(Self {
            volume_cap_db: db,
            ..self
        })
    }

    /// Updates `pm_profile` and switches `profile` to [`ListeningProfile::Custom`].
    ///
    /// # Errors
    /// Returns an error if `pm` is not `Pmp0`, `Pmp2`, or `Pmp4`.
    pub fn with_pm_profile(self, pm: PowerModeProfile) -> Result<Self, String> {
        if !Self::is_allowed_pm_profile(pm) {
            return Err(format!(
                "power mode profile '{}' is not allowed (expected pmp0, pmp2, or pmp4)",
                Self::pm_profile_str(pm)
            ));
        }
        Ok(Self {
            profile: ListeningProfile::Custom,
            pm_profile: pm,
            ..self
        })
    }

    /// Updates `limiter_threshold_dbfs` (`-24..=-2`) and switches `profile` to `Custom`.
    ///
    /// # Errors
    /// Returns an error if `dbfs` is outside `-24..=-2`.
    pub fn with_limiter_threshold_dbfs(self, dbfs: i16) -> Result<Self, String> {
        if !(Self::MIN_LIMITER_THRESHOLD_DBFS..=Self::MAX_LIMITER_THRESHOLD_DBFS).contains(&dbfs) {
            return Err(format!(
                "limiter_threshold_dbfs {} out of range {}..={}",
                dbfs,
                Self::MIN_LIMITER_THRESHOLD_DBFS,
                Self::MAX_LIMITER_THRESHOLD_DBFS
            ));
        }
        Ok(Self {
            profile: ListeningProfile::Custom,
            limiter_threshold_dbfs: dbfs,
            ..self
        })
    }

    /// Updates limiter attack/release slew and switches `profile` to `Custom`.
    #[must_use]
    pub const fn with_limiter_slew(self, attack: LimiterSlew, release: LimiterSlew) -> Self {
        Self {
            profile: ListeningProfile::Custom,
            limiter_attack: attack,
            limiter_release: release,
            ..self
        }
    }

    /// Updates soft-clipping and switches `profile` to `Custom`.
    #[must_use]
    pub const fn with_soft_clip(self, enabled: bool) -> Self {
        Self {
            profile: ListeningProfile::Custom,
            soft_clip: enabled,
            ..self
        }
    }
}

/// Internal amplifier state.
/// - `level_raw`: raw register value 0..144, always live on the mixer
/// - `muted`: serial mute register state (`0x36` bit 7); independent of level
/// - `tuning`: persisted listening profile, global volume cap, and amp settings
///
/// Mute does NOT touch the level: the MA12070P serial mute silences the
/// output while the mixer keeps its volume, so unmute is instant and no
/// pre-mute level needs to be stored or restored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmpState {
    pub level_raw: u16,
    pub muted: bool,
    #[serde(default)]
    pub tuning: AmpTuning,
}

impl Default for AmpState {
    /// Default: 50% volume (≈ -30 dB), unmuted, `Everyday` tuning.
    fn default() -> Self {
        // 50% from PERCENT_TO_RAW: index 50 = raw 114 (-30 dB).
        Self {
            level_raw: 114,
            muted: false,
            tuning: AmpTuning::default(),
        }
    }
}

impl AmpState {
    /// Maximum raw register value (0 dB).
    pub const MAX_RAW: u16 = 144;
    /// Minimum raw register value (mute, -144 dB).
    pub const MIN_RAW: u16 = 0;

    /// Create a new state with validation.
    pub fn new(level_raw: u16, muted: bool) -> AmpResult<Self> {
        if level_raw > Self::MAX_RAW {
            return Err(crate::error::AmpError::internal(format!(
                "level_raw {} exceeds MAX_RAW {}",
                level_raw,
                Self::MAX_RAW
            )));
        }
        Ok(Self {
            level_raw,
            muted,
            tuning: AmpTuning::default(),
        })
    }

    /// Get the level that is (or should be) live on the hardware mixer.
    /// The level is always kept on the mixer; mute is handled by the
    /// serial mute register only.
    #[must_use]
    pub fn hardware_level(&self) -> u16 {
        self.level_raw
    }

    /// Apply a volume percent change (0..100), returning new state.
    /// Applies to the mixer even while muted (silence is guaranteed by the
    /// serial mute bit; the level stays current for instant unmute).
    pub fn with_percent(self, percent: u8, curve: &PercentToRaw) -> Self {
        Self {
            level_raw: curve[percent as usize],
            ..self
        }
    }

    /// Apply mute on: set muted=true (level untouched).
    #[must_use]
    pub fn mute(self) -> Self {
        Self {
            muted: true,
            ..self
        }
    }

    /// Apply mute off: set muted=false (level untouched).
    #[must_use]
    pub fn unmute(self) -> Self {
        Self {
            muted: false,
            ..self
        }
    }

    /// Get the current level as percent (0..100) for D-Bus reporting.
    /// Canonical inverse of PERCENT_TO_RAW: returns the midpoint percent of
    /// the raw value's flat segment. The 1 dB register granularity makes at
    /// most two percents share a raw step, so the roundtrip error is ≤ 1 %.
    /// Falls back to the nearest raw when the level is outside the curve's
    /// range.
    pub fn level_percent(&self, curve: &PercentToRaw) -> u8 {
        Self::raw_to_percent(self.level_raw, curve)
            .unwrap_or_else(|| Self::nearest_percent(self.level_raw, curve))
    }

    /// Midpoint percent of the flat segment for `raw`; `None` when no percent
    /// maps to it.
    fn raw_to_percent(raw: u16, curve: &PercentToRaw) -> Option<u8> {
        let mut first: Option<u8> = None;
        let mut last = 0u8;
        for (p, &r) in curve.iter().enumerate() {
            if r == raw {
                if first.is_none() {
                    first = Some(u8::try_from(p).ok()?);
                }
                last = u8::try_from(p).ok()?;
            }
        }
        first.map(|f| (f + last).div_ceil(2))
    }

    /// Nearest percent when `raw` is not on the curve.
    fn nearest_percent(raw: u16, curve: &PercentToRaw) -> u8 {
        let mut best = 0u8;
        let mut best_diff = u16::MAX;
        for (p, &r) in curve.iter().enumerate() {
            let diff = r.abs_diff(raw);
            if diff < best_diff {
                best_diff = diff;
                best = u8::try_from(p).unwrap_or(best);
            }
        }
        best
    }

    /// Get the hardware level as percent (what's actually on the amp).
    /// Canonical midpoint inverse, matching [`Self::level_percent`].
    pub fn hardware_level_percent(&self, curve: &PercentToRaw) -> u8 {
        Self::raw_to_percent(self.hardware_level(), curve)
            .unwrap_or_else(|| Self::nearest_percent(self.hardware_level(), curve))
    }
}

impl fmt::Display for AmpState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hw = self.hardware_level();
        write!(
            f,
            "AmpState(level_raw={}, muted={}, hw_level={})",
            self.level_raw, self.muted, hw
        )
    }
}

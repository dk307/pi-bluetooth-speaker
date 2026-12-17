//! Infineon MERUS MA12070P Class-D amplifier hardware driver with typed domain models and inherent mocking.
//!
//! Provides strongly-typed, non-blocking interfaces for the MA12070P multi-level
//! digital audio amplifier on the Raspberry Pi I2C-1 bus (`/dev/i2c-1`) at slave address `0x20`.
//!
//! # Hardware Configuration
//! - **Bus:** I2C-1 (`/dev/i2c-1`)
//! - **SDA:** BCM GPIO 2 (Physical Pin 3)
//! - **SCL:** BCM GPIO 3 (Physical Pin 5)
//! - **Power:** 3.3V DC (Physical Pin 1)
//! - **Ground:** GND (Physical Pin 9)
//! - **I2C Address:** `0x20` (default, AD0/AD1 grounded) or `0x21`..=`0x23`
//!
//! # Architecture
//! - [`AmpDevice`] is cheaply cloneable (`Arc`-backed handle) and `Send + Sync`,
//!   providing non-blocking asynchronous APIs.
//! - Companion [`AmpDeviceMock`] enables deterministic testing without physical hardware.
//! - Strongly typed domain models [`AmpErrorFlags`], [`AmpFault`], [`PowerModeProfile`],
//!   [`DcuMonitor`], and [`AmpI2cAddress`].

use std::backtrace::Backtrace;
use std::collections::VecDeque;
use std::fmt::{self, Display, Formatter};
use std::sync::{Arc, Mutex, RwLock};

use embedded_hal::blocking::i2c::{Read, Write, WriteRead};
use rppal::i2c::I2c;
use serde::{Deserialize, Serialize};

use speaker_common::runtime::{FromJoinError, run_blocking};

use super::{BcmPin, GpioPinInfo, PhysicalPin};

/// Default 7-bit I2C slave address for the MA12070P amplifier (`0x20`).
pub const MA12070P_DEFAULT_I2C_ADDR: u8 = 0x20;

/// Minimum valid 7-bit I2C slave address for MA12070P (`0x20`).
pub const MA12070P_MIN_I2C_ADDR: u8 = 0x20;

/// Maximum valid 7-bit I2C slave address for MA12070P (`0x23`).
pub const MA12070P_MAX_I2C_ADDR: u8 = 0x23;

/// Default I2C bus device on Raspberry Pi 3.
pub const MA12070P_DEFAULT_I2C_BUS: u8 = 1;

/// MA12070P PM2 modulation configuration register address (0x1B).
///
/// Phase 2 register-model correction: this is NOT an I2S input-format
/// register (that is `0x35`). Bits (driver header, decimal addresses):
/// `usespread_pm2` bit 6 (`0x40`, PWM spread-spectrum on/off),
/// `dtsteps_pm2` bits 5:3 (`0x38`, dead time in 10 ns steps), and
/// `baltype_pm2` bits 2:0 (`0x07`, balancing sensor scheme).
pub const REG_PM2_CONFIG: u8 = 0x1B;

/// MA12070P error handling and latch clear register address.
pub const REG_EH_CLEAR: u8 = 0x2D;

/// MA12070P DCU channel 0 power-mode monitor register address (0x60,
/// READ-ONLY).
///
/// `dcu_mon0.pm_mon` bits 1:0 report the live modulation power mode
/// PM0-PM3; `freqmode_mon` bits 6:4; `pps_passed` bit 7. The user-writable
/// power mode profile PRESET lives in `REG_PM_PROFILE` (0x1D); this
/// register cannot be written to select one.
pub const REG_DCU_PM_MON: u8 = 0x60;

/// MA12070P DCU channel 0 status register address
/// (ocp / `vcfly1` / `vcfly2` / `pvdd_ok` / `vdd_ok` bit 4 / mute monitor).
pub const REG_DCU_MON0: u8 = 0x61;

/// MA12070P DCU channel 1 status register address (same layout as 0x61).
///
/// Phase 0 correction: the driver header places `dcu_mon1` status at 0x65
/// (0x62 is dcu0 `m_mon`, 0x63/0x64 dcu1 `pm_mon`/`freqmode`).
pub const REG_DCU_MON1: u8 = 0x65;

/// MA12070P latched historical error accumulation register address.
pub const REG_ERROR_ACC: u8 = 0x6D;

/// MA12070P real-time live error status register address.
pub const REG_ERROR_LIVE: u8 = 0x7C;

/// MA12070P power mode control register address (0x00).
/// Bit 6: manualPM (1 = manual power mode control)
/// Bits 5:4: `PM_man` (0-3 = Power Mode 0-3 selection)
pub const REG_PM_CTRL: u8 = 0x00;

/// MA12070P manual power mode selection (register 0x00 bits 5:4).
///
/// When `manualPM` bit (bit 6) is set, this selects the power mode.
/// 0 = PM0, 1 = PM1, 2 = PM2, 3 = PM3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum PowerModeCtrl {
    /// Dynamic power mode (`manualPM` cleared; modulation follows the
    /// `PMprofile` preset — upstream `R.Power Mode` control value `0x10`).
    ///
    /// Upstream register semantics (ma120x0p kernel driver + Infineon
    /// HAT-ZW `R.Power Mode` control): `PM_man[1:0] = 00` is *dynamic*,
    /// not a manually selectable "PM0"; PM0 only exists as a live mode
    /// ([`PowerModeMon::Pm0`]) or via the `PMprofile` preset.
    Dynamic = 0,
    /// Power Mode 1 (Low Idle Power Optimization).
    Pm1 = 1,
    /// Power Mode 2 (Default Balanced / Dynamic Power Mode).
    Pm2 = 2,
    /// Power Mode 3 (Custom).
    Pm3 = 3,
}

impl PowerModeCtrl {
    /// Decodes a power mode from an isolated field value (`0..=3`).
    ///
    /// Use this when the value already carries only the `PM_man` field
    /// (`0` = dynamic, `1`-`3` = manual PM1-PM3), e.g. a CLI argument —
    /// not a full register `0x00` byte. For full-register bytes, use
    /// [`PowerModeCtrl::from_register`], which also honors the `manualPM`
    /// gate (bit 6).
    #[must_use]
    pub const fn from_field(field: u8) -> Self {
        Self::from_raw(field << 4)
    }

    /// Decodes the power mode from the isolated `PM_man` field of register
    /// 0x00 bits `[5:4]` (`0` = dynamic, `1`-`3` = manual PM1-PM3).
    ///
    /// The input `raw` is the full register 0x00 value; bits 5:4 are
    /// extracted. Does **not** check the `manualPM` gate (bit 6) — use
    /// [`PowerModeCtrl::from_register`] for full-register reads.
    #[must_use]
    pub const fn from_raw(raw: u8) -> Self {
        match (raw >> 4) & 0x03 {
            0 => Self::Dynamic,
            1 => Self::Pm1,
            2 => Self::Pm2,
            _ => Self::Pm3,
        }
    }

    /// Decodes the power mode from the **full** register 0x00 byte,
    /// honoring the `manualPM` gate (bit 6): when `manualPM` is clear the
    /// amp is in dynamic (profile-driven) mode and the `PM_man` field is a
    /// don't-care reset value (`0x03` per the upstream register header) —
    /// decoding it as a manual mode would misreport e.g. the stock state
    /// `0x3D` as "manual PM3".
    #[must_use]
    pub const fn from_register(raw: u8) -> Self {
        if (raw >> 6) & 0x01 == 0 {
            Self::Dynamic
        } else {
            Self::from_raw(raw)
        }
    }

    /// Returns the raw 2-bit register value (0-3; 0 = dynamic).
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Returns a human-readable description.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Dynamic => "Dynamic power mode (profile-driven)",
            Self::Pm1 => "PM1 (Low Idle Power Optimization)",
            Self::Pm2 => "PM2 (Default Balanced / Dynamic Power Mode)",
            Self::Pm3 => "PM3 (Custom)",
        }
    }
}

impl Display for PowerModeCtrl {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.description())
    }
}
/// MA12070P power mode profile register address (0x1D).
/// Bits 2:0: `PMprofile` (0-4 = PMP0-PMP4 presets, 5 = custom profile).
pub const REG_PM_PROFILE: u8 = 0x1D;

/// MA12070P audio input mode register address (0x25).
///
/// Bits 7:5 (`audio_in_mode`, mask `0xE0`): input mode selection 0-5
/// (0-3 = digital serial modes, 4-5 = analog input modes). Only takes
/// effect when `audio_in_mode_ext` (register `0x27` bit 5) is set —
/// otherwise the mode comes from the fuse bank setting.
pub const REG_AUDIO_IN_MODE: u8 = 0x25;

/// MA12070P audio input mode selection (register 0x25 bits 7:5).
///
/// Values 0-3 are digital serial modes; 4-5 are analog input modes.
/// Only takes effect when `audio_in_mode_ext` (register 0x27 bit 5) is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum AudioInputMode {
    /// Digital serial mode 0: 20 dB gain.
    Digital20dB = 0,
    /// Digital serial mode 1: 26 dB gain.
    Digital26dB = 1,
    /// Digital serial mode 2: 32 dB gain.
    Digital32dB = 2,
    /// Digital serial mode 3: 0 dB gain (bypass).
    Digital0dB = 3,
    /// Analog input mode 0: 20 dB gain.
    Analog20dB = 4,
    /// Analog input mode 1: 26 dB gain.
    Analog26dB = 5,
}

impl AudioInputMode {
    /// Decodes an audio input mode from an isolated field value (`0..=5`).
    ///
    /// Use this when the value already carries only the `audio_in_mode`
    /// field, e.g. a CLI argument — not a full register `0x25` byte.
    #[must_use]
    pub const fn from_field(field: u8) -> Self {
        Self::from_raw(field << 5)
    }

    /// Decodes the audio input mode from register 0x25 bits `[7:5]`.
    ///
    /// The input `raw` is the full register 0x25 value; bits 7:5 are extracted.
    #[must_use]
    pub const fn from_raw(raw: u8) -> Self {
        #[expect(
            clippy::match_same_arms,
            reason = "0 and _ both return Digital20dB as safe default"
        )]
        match (raw >> 5) & 0x07 {
            0 => Self::Digital20dB,
            1 => Self::Digital26dB,
            2 => Self::Digital32dB,
            3 => Self::Digital0dB,
            4 => Self::Analog20dB,
            5 => Self::Analog26dB,
            _ => Self::Digital20dB,
        }
    }

    /// Returns the raw 3-bit register value (0-5).
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Tries to create an `AudioInputMode` from a full register `0x25` value.
    ///
    /// Bits 7:5 carry the mode; values 6 and 7 are reserved.
    ///
    /// # Errors
    /// Returns the invalid mode value (6 or 7) if bits 7:5 are out of range.
    pub const fn try_from_raw(raw: u8) -> Result<Self, u8> {
        let v = (raw >> 5) & 0x07;
        if v <= 5 {
            Ok(Self::from_raw(raw))
        } else {
            Err(v)
        }
    }

    /// Returns a human-readable description.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Digital20dB => "Digital 20 dB",
            Self::Digital26dB => "Digital 26 dB",
            Self::Digital32dB => "Digital 32 dB",
            Self::Digital0dB => "Digital 0 dB (Bypass)",
            Self::Analog20dB => "Analog 20 dB",
            Self::Analog26dB => "Analog 26 dB",
        }
    }
}

impl Display for AudioInputMode {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.description())
    }
}
/// MA12070P audio input mode extension register address (0x27).
/// Bit 5 (`audio_in_mode_ext`, mask `0x20`): 1 = `audio_in_mode` (0x25)
/// controls the input mode; 0 = fuse bank setting (reset default 0).
pub const REG_AUDIO_IN_MODE_EXT: u8 = 0x27;

/// `0x27` bit 5 `audio_in_mode_ext` mask.
pub const AUDIO_IN_MODE_EXT_MASK: u8 = 0x20;

/// MA12070P I2S format register address (0x35).
///
/// Bits 2:0 (`i2s_format`): PCM word format per datasheet Table 8-8 —
/// 0 = Standard I2S, 1 = Left-Justified (reset default), 2/3 = INVALID
/// (reserved), 4 = RJ-16, 5 = RJ-18, 6 = RJ-20, 7 = RJ-24.
pub const REG_I2S_FORMAT: u8 = 0x35;

/// MA12070P I2S format selection (register 0x35 bits 2:0).
///
/// Valid values: 0 (Standard I2S), 1 (Left-Justified), 4 (RJ-16),
/// 5 (RJ-18), 6 (RJ-20), 7 (RJ-24). Values 2 and 3 are reserved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum I2sFormat {
    /// Standard I2S format.
    StandardI2s = 0,
    /// Left-Justified format (reset default).
    LeftJustified = 1,
    /// Right-Justified 16-bit format.
    Rj16 = 4,
    /// Right-Justified 18-bit format.
    Rj18 = 5,
    /// Right-Justified 20-bit format.
    Rj20 = 6,
    /// Right-Justified 24-bit format.
    Rj24 = 7,
}

impl I2sFormat {
    /// Decodes the I2S format from register 0x35 bits `[2:0]`.
    ///
    /// Decodes an I2S format from an isolated field value (`0`, `1`, `4..=7`).
    ///
    /// Use this when the value already carries only the `i2s_format` field,
    /// e.g. a CLI argument — not a full register `0x35` byte.
    #[must_use]
    pub const fn from_field(field: u8) -> Self {
        Self::from_raw(field)
    }

    /// Valid values: `0`, `1`, `4`, `5`, `6`, `7`. Values `2`, `3` are reserved and map to `LeftJustified`.
    #[must_use]
    pub const fn from_raw(raw: u8) -> Self {
        #[expect(
            clippy::match_same_arms,
            reason = "1 and _ both return LeftJustified as reset default"
        )]
        match raw & 0x07 {
            0 => Self::StandardI2s,
            1 => Self::LeftJustified,
            4 => Self::Rj16,
            5 => Self::Rj18,
            6 => Self::Rj20,
            7 => Self::Rj24,
            _ => Self::LeftJustified, // Default to reset default
        }
    }

    /// Returns the raw 3-bit register value.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Tries to create an `I2sFormat` from a raw register value.
    ///
    /// Valid values are `0`, `1`, `4`, `5`, `6`, `7`; `2` and `3` are reserved.
    ///
    /// # Errors
    /// Returns the invalid format value (2 or 3) if the value is reserved.
    pub const fn try_from_raw(raw: u8) -> Result<Self, u8> {
        let v = raw & 0x07;
        if matches!(v, 0 | 1 | 4 | 5 | 6 | 7) {
            Ok(Self::from_raw(v))
        } else {
            Err(v)
        }
    }

    /// Returns a human-readable description.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::StandardI2s => "Standard I2S",
            Self::LeftJustified => "Left-Justified",
            Self::Rj16 => "Right-Justified 16-bit",
            Self::Rj18 => "Right-Justified 18-bit",
            Self::Rj20 => "Right-Justified 20-bit",
            Self::Rj24 => "Right-Justified 24-bit",
        }
    }
}

impl Display for I2sFormat {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.description())
    }
}
/// `0x35` bits 7:6 `audio_proc_attack` mask (00 slow, 01 normal, 10 fast).
pub const LIMITER_ATTACK_MASK: u8 = 0xC0;

/// `0x35` bits 5:4 `audio_proc_release` mask (00 slow, 01 normal, 10 fast).
pub const LIMITER_RELEASE_MASK: u8 = 0x30;

/// MA12070P device protection and soft-clipping register address (`0x0A`).
/// Bit 7: `lf_clamp_en` (`1` = soft-clipping enabled, `0` = disabled).
pub const REG_SOFT_CLIP: u8 = 0x0A;

/// `0x0A` bit 7 `lf_clamp_en` mask (soft-clipping enable).
pub const SOFT_CLIP_ENABLE_MASK: u8 = 0x80;

/// MA12070P DC protection shutdown register address (`0x26`).
/// Bit 2: `Eh_dcShdn` (`1` = DC shutdown protection enabled).
pub const REG_EH_DC_SHDN: u8 = 0x26;

/// `0x26` bit 2 `Eh_dcShdn` mask (DC shutdown protection enable).
pub const EH_DC_SHDN_MASK: u8 = 0x04;

/// MA12070P audio processor control register address (0x36).
/// Bit 7: `audio_proc_mute` (1 = mute, 0 = play)
pub const REG_AUDIO_PROC: u8 = 0x36;

/// MA12070P master volume integer dB register address (0x40).
/// Register value = `24 − dB` (0x18 = 0 dB, 0xA8 = −144 dB); the appliance
/// user-scale attenuation raw maps as `reg = 168 − raw` (`dB = raw − 144`).
pub const REG_VOL_DB_MASTER: u8 = 0x40;

/// MA12070P master volume fractional 0.25 dB register address (0x41).
/// Bits 1:0: fractional steps (0, 0.25, 0.5, 0.75 dB)
pub const REG_VOL_LSB_MASTER: u8 = 0x41;

/// MA12070P channel 0 volume integer dB register address (0x42).
/// Channels 0-3 at 0x42..=0x45. Raw 0..144 maps to +24..-120 dB (raw = 24 - dB).
pub const REG_VOL_DB_CH0: u8 = 0x42;

/// MA12070P channel volume fractional 0.25 dB register address (0x46).
/// Bits 1:0 per channel (0, 0.25, 0.5, 0.75 dB).
pub const REG_VOL_LSB_CH: u8 = 0x46;

/// MA12070P channel 0 DRC limiter threshold integer dB register address (0x47).
/// Channels 0-3 at 0x47..=0x4A. Raw 0..144 maps to +24..-120 dB (raw = 24 - dB).
pub const REG_THR_DB_CH0: u8 = 0x47;

/// MA12070P channel limiter threshold fractional 0.25 dB register address (0x4B).
/// Bits 1:0 per channel (0, 0.25, 0.5, 0.75 dB).
pub const REG_THR_LSB_CH: u8 = 0x4B;

/// VLP register value for the **−144 dB** (maximum attenuation) end of the
/// master volume range. Datasheet Table 8-9: `reg = 24 − dB`, so 0 dB is
/// register `0x18` = 24 and −144 dB is `0xA8` = 168.
///
/// The appliance user-scale attenuation (`dB = raw − 144`) maps `0x40`
/// to `168 − raw` (raw 0 = −144 dB, raw 144 = 0 dB); this constant is
/// that transform's anchor.
pub const VLP_NEG144_DB_REG: u16 = 168;

/// `0x35` bit 3 `audio_proc_enable` (VLP bypass mux; 1 = VLP active).
pub const AUDIO_PROC_ENABLE_MASK: u8 = 0x08;

/// `0x36` bit 6 `audio_proc_limiterEnable` (output limiter bypass mux).
pub const LIMITER_ENABLE_MASK: u8 = 0x40;

/// Pure helper: apply or clear the serial mute bit (0x36 bit 7) in a register value.
#[must_use]
pub fn apply_mute_bit(reg: u8, muted: bool) -> u8 {
    if muted {
        reg | (1 << 7)
    } else {
        reg & !(1 << 7)
    }
}

/// Pure helper: extract mute state from register 0x36 bit 7.
#[must_use]
pub const fn is_muted_bit(reg: u8) -> bool {
    reg & (1 << 7) != 0
}

/// Decodes a VLP `0x40` register value (`24 − dB` encoding) to the appliance
/// user-scale attenuation raw (`dB = raw − 144`, 0..=144).
///
/// Values below the 0 dB register (boost) clamp to 144; values above the
/// −144 dB register clamp to 0.
#[must_use]
pub const fn decode_vlp_raw(reg: u16) -> u16 {
    if reg >= VLP_NEG144_DB_REG {
        0
    } else {
        let diff = VLP_NEG144_DB_REG - reg;
        if diff > 144 { 144 } else { diff }
    }
}

/// Raw master-volume attenuation range (`0x40`): 0 = −144 dB, 144 = 0 dB.
pub const MASTER_VOLUME_RAW_MAX: u16 = 144;

/// Lowest usable attenuation, applied at 1 % (0 % is hard mute).
pub const MIN_USABLE_DB: i16 = -60;

/// Percent (`0..=100`) → master-volume raw (`0..=144`), linear in dB.
///
/// Percent 0 is a hard mute (raw 0). Percent `1..=100` is linear in dB across
/// [`MIN_USABLE_DB`]`..=0` dB, so every percent step is about 0.6 dB instead
/// of the old piecewise calibration, which spent 0–20 % on a −144 → −47 dB
/// jump and compressed 35–100 % into only ≈16 dB. The 1 dB register
/// granularity means some adjacent percents share a raw value, but the curve
/// stays monotonic and no part of the slider is compressed.
///
/// `audio-manager` maps the D-Bus `SetLevel(percent)` through this table; the
/// AVRCP side (`speaker-bluetooth`) rescales 0..127 to percent so the
/// perceptual curve is applied exactly once, here at the register boundary.
pub const PERCENT_TO_RAW: [u16; 101] = build_percent_to_raw();

/// Raw level at 1 % in tenths of a dB (`1440 + 10 · MIN_USABLE_DB`).
const RAW_AT_ONE_PERCENT_TENTHS: u16 = 840;

/// Attenuation span in tenths of a dB across 1 %..=100 % (`-10 · MIN_USABLE_DB`).
const USABLE_SPAN_TENTHS: u16 = 600;

/// Builds [`PERCENT_TO_RAW`] at compile time.
const fn build_percent_to_raw() -> [u16; 101] {
    let mut table = [0u16; 101];
    let mut p = 1u16;
    while p <= 100 {
        // Exact raw level in tenths, before rounding to the 1 dB register
        // step: raw = 144 + dB, with dB linear from -60 dB (1 %) to 0 dB.
        let raw_tenths = RAW_AT_ONE_PERCENT_TENTHS + USABLE_SPAN_TENTHS * (p - 1) / 99;
        // Round once at the end so tenth-of-dB truncation never shifts a
        // value across a register boundary (e.g. 98.5 dB must round up).
        let raw = (raw_tenths + 5) / 10;
        table[p as usize] = if raw > MASTER_VOLUME_RAW_MAX {
            MASTER_VOLUME_RAW_MAX
        } else {
            raw
        };
        p += 1;
    }
    table
}

/// Compile-time proofs for the volume curve.
const _: () = {
    // The tenths constants derive from the dB anchors they encode.
    assert!((RAW_AT_ONE_PERCENT_TENTHS as i32) == 1440 + (MIN_USABLE_DB as i32) * 10);
    assert!((USABLE_SPAN_TENTHS as i32) == -(MIN_USABLE_DB as i32) * 10);
    // Endpoints and perceptual anchors exact.
    assert!(PERCENT_TO_RAW[0] == 0); // 0 % → mute (raw 0 = −144 dB)
    assert!(PERCENT_TO_RAW[1] == 84); // 1 % → −60 dB
    assert!(PERCENT_TO_RAW[50] == 114); // 50 % → −30 dB
    assert!(PERCENT_TO_RAW[100] == 144); // 100 % → 0 dB
    // Monotonic; from 1 % upward every step spans at most one 1 dB register
    // step (the ideal step is ≈0.6 dB).
    let mut p = 2;
    while p <= 100 {
        assert!(PERCENT_TO_RAW[p] >= PERCENT_TO_RAW[p - 1]);
        assert!(PERCENT_TO_RAW[p] - PERCENT_TO_RAW[p - 1] <= 1);
        p += 1;
    }
};

/// Validated 7-bit I2C slave address for the MA12070P amplifier (`0x20..=0x23`).
///
/// # Examples
/// ```
/// use speaker_hardware::AmpI2cAddress;
///
/// let addr = AmpI2cAddress::new(0x20)?;
/// assert_eq!(addr.as_u8(), 0x20);
/// # Ok::<(), speaker_hardware::AmpError>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AmpI2cAddress(u8);

impl AmpI2cAddress {
    /// Returns the default MA12070P I2C address (`0x20`).
    #[must_use]
    pub const fn default_address() -> Self {
        Self(MA12070P_DEFAULT_I2C_ADDR)
    }

    const fn is_valid(addr: u8) -> bool {
        addr >= MA12070P_MIN_I2C_ADDR && addr <= MA12070P_MAX_I2C_ADDR
    }

    /// Creates an [`AmpI2cAddress`] validating that the address matches MA12070P hardware specs.
    ///
    /// # Errors
    /// Returns [`AmpError`] if `addr` is not in `0x20..=0x23`.
    pub fn new(addr: u8) -> Result<Self, AmpError> {
        if Self::is_valid(addr) {
            Ok(Self(addr))
        } else {
            Err(AmpError::invalid_address(addr))
        }
    }

    /// Parses a hexadecimal string (`0x20`, `0X23`, `20`) into a validated [`AmpI2cAddress`].
    ///
    /// Rejects `+` or `-` signs (both before and after the optional `0x`/`0X` prefix) as
    /// non-standard in hardware address specifications, returning a soft user-facing error
    /// message without capturing a stack backtrace.
    ///
    /// # Errors
    /// Returns a descriptive user-facing error message if `s` is signed, non-hexadecimal,
    /// or outside the valid MA12070P address range (`0x20..=0x23`).
    pub fn parse_hex(s: &str) -> Result<Self, String> {
        let clean = s.trim();
        let digits = clean
            .strip_prefix("0x")
            .or_else(|| clean.strip_prefix("0X"))
            .unwrap_or(clean);
        if clean.starts_with(['+', '-']) || digits.starts_with(['+', '-']) {
            return Err(format!(
                "invalid hex address '{s}': sign characters are not allowed"
            ));
        }
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "invalid hex address '{s}': expected hexadecimal digits"
            ));
        }
        let addr = u8::from_str_radix(digits, 16)
            .map_err(|e| format!("invalid hex address '{s}': {e}"))?;
        if Self::is_valid(addr) {
            Ok(Self(addr))
        } else {
            Err(format!(
                "invalid MA12070P I2C address '{s}' (expected 0x{MA12070P_MIN_I2C_ADDR:02X}..=0x{MA12070P_MAX_I2C_ADDR:02X})"
            ))
        }
    }

    /// Returns the raw 7-bit slave address as `u8`.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self.0
    }

    /// Returns the raw 7-bit slave address as `u16` for I2C driver APIs.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self.0 as u16
    }
}

impl TryFrom<u8> for AmpI2cAddress {
    type Error = AmpError;

    fn try_from(addr: u8) -> Result<Self, Self::Error> {
        Self::new(addr)
    }
}

impl Default for AmpI2cAddress {
    fn default() -> Self {
        Self::default_address()
    }
}

impl Display for AmpI2cAddress {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "0x{:02X}", self.0)
    }
}

/// Individual hardware fault condition tracked by MA12070P error registers.
///
/// # Examples
/// ```
/// use speaker_hardware::AmpFault;
///
/// let fault = AmpFault::OvercurrentProtect;
/// assert_eq!(fault.name(), "OVERCURRENT_PROTECT");
/// assert_eq!(fault.bit(), 1);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AmpFault {
    /// Flying capacitor voltage exceeded safe limit (bit 0).
    FlyingCapOvervoltage,
    /// Speaker overload or short circuit detected (bit 1).
    OvercurrentProtect,
    /// Audio clock missing or PLL lost sync (bit 2, normal on boot/idle).
    PllClockLoss,
    /// Main DC power supply dropped below 4V (bit 3).
    UndervoltagePvdd,
    /// Die temperature exceeded warning threshold (>125°C) (bit 4).
    HighTempWarning,
    /// Thermal overload shutdown triggered (>150°C) (bit 5).
    ThermalShutdown,
    /// Power stage output pin-to-pin short detected (bit 6).
    PinShortCircuit,
    /// DC offset voltage detected at speaker terminals (bit 7).
    DcOffsetProtect,
}

impl AmpFault {
    /// Returns the register bit index (`0..=7`) for this fault.
    #[must_use]
    pub const fn bit(self) -> u8 {
        match self {
            Self::FlyingCapOvervoltage => 0,
            Self::OvercurrentProtect => 1,
            Self::PllClockLoss => 2,
            Self::UndervoltagePvdd => 3,
            Self::HighTempWarning => 4,
            Self::ThermalShutdown => 5,
            Self::PinShortCircuit => 6,
            Self::DcOffsetProtect => 7,
        }
    }

    /// Returns the bitmask (`1 << bit`) for this fault.
    #[must_use]
    pub const fn mask(self) -> u8 {
        1 << self.bit()
    }

    /// Returns the canonical constant name string for this fault.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::FlyingCapOvervoltage => "FLYING_CAP_OVERVOLTAGE",
            Self::OvercurrentProtect => "OVERCURRENT_PROTECT",
            Self::PllClockLoss => "PLL_CLOCK_LOSS",
            Self::UndervoltagePvdd => "UNDERVOLTAGE_PVDD",
            Self::HighTempWarning => "HIGH_TEMP_WARNING",
            Self::ThermalShutdown => "THERMAL_SHUTDOWN",
            Self::PinShortCircuit => "PIN_SHORT_CIRCUIT",
            Self::DcOffsetProtect => "DC_OFFSET_PROTECT",
        }
    }

    /// Returns a human-readable description of this fault condition.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::FlyingCapOvervoltage => "Flying capacitor voltage exceeded safe limit",
            Self::OvercurrentProtect => "Speaker overload / short circuit detected",
            Self::PllClockLoss => "Audio clock missing or PLL lost sync (normal on boot/idle)",
            Self::UndervoltagePvdd => "Main DC power supply dropped below 4V",
            Self::HighTempWarning => "Die temperature high (>125°C) - cooling needed",
            Self::ThermalShutdown => "Thermal overload (>150°C) - amplifier auto-shutoff",
            Self::PinShortCircuit => "Power stage output pin-to-pin short detected",
            Self::DcOffsetProtect => "DC voltage detected at speaker terminals",
        }
    }

    /// Returns the fault corresponding to a bit index (`0..=7`), or `None` if `bit > 7`.
    #[must_use]
    pub const fn from_bit(bit: u8) -> Option<Self> {
        match bit {
            0 => Some(Self::FlyingCapOvervoltage),
            1 => Some(Self::OvercurrentProtect),
            2 => Some(Self::PllClockLoss),
            3 => Some(Self::UndervoltagePvdd),
            4 => Some(Self::HighTempWarning),
            5 => Some(Self::ThermalShutdown),
            6 => Some(Self::PinShortCircuit),
            7 => Some(Self::DcOffsetProtect),
            _ => None,
        }
    }

    /// All known fault conditions ordered by bit position.
    pub const ALL: [Self; 8] = [
        Self::FlyingCapOvervoltage,
        Self::OvercurrentProtect,
        Self::PllClockLoss,
        Self::UndervoltagePvdd,
        Self::HighTempWarning,
        Self::ThermalShutdown,
        Self::PinShortCircuit,
        Self::DcOffsetProtect,
    ];
}

impl Display for AmpFault {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name(), self.description())
    }
}

/// Bitflags representation of the MA12070P error status registers (0x6D and 0x7C).
///
/// # Examples
/// ```
/// use speaker_hardware::{AmpErrorFlags, AmpFault};
///
/// let flags = AmpErrorFlags::from_bits(0x02);
/// assert!(flags.has_fault(AmpFault::OvercurrentProtect));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
pub struct AmpErrorFlags(u8);

impl AmpErrorFlags {
    /// No error flags set (all bits zero).
    pub const NONE: Self = Self(0);

    /// Creates an [`AmpErrorFlags`] from raw register bits.
    #[must_use]
    pub const fn from_bits(raw: u8) -> Self {
        Self(raw)
    }

    /// Returns the raw 8-bit register value.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self.0
    }

    /// Returns `true` if no fault bits are set.
    #[must_use]
    pub const fn is_clear(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if the specified fault bit is set.
    #[must_use]
    pub const fn has_fault(self, fault: AmpFault) -> bool {
        (self.0 & fault.mask()) != 0
    }

    /// Returns `true` if flying capacitor overvoltage is flagged.
    #[must_use]
    pub const fn flying_cap_overvoltage(self) -> bool {
        self.has_fault(AmpFault::FlyingCapOvervoltage)
    }

    /// Returns `true` if speaker overload or short circuit protection is flagged.
    #[must_use]
    pub const fn overcurrent_protect(self) -> bool {
        self.has_fault(AmpFault::OvercurrentProtect)
    }

    /// Returns `true` if audio clock missing or PLL lock loss is flagged.
    #[must_use]
    pub const fn pll_clock_loss(self) -> bool {
        self.has_fault(AmpFault::PllClockLoss)
    }

    /// Returns `true` if main PVDD supply undervoltage (<4V) is flagged.
    #[must_use]
    pub const fn undervoltage_pvdd(self) -> bool {
        self.has_fault(AmpFault::UndervoltagePvdd)
    }

    /// Returns `true` if die high temperature warning (>125°C) is flagged.
    #[must_use]
    pub const fn high_temp_warning(self) -> bool {
        self.has_fault(AmpFault::HighTempWarning)
    }

    /// Returns `true` if thermal overload shutdown (>150°C) is flagged.
    #[must_use]
    pub const fn thermal_shutdown(self) -> bool {
        self.has_fault(AmpFault::ThermalShutdown)
    }

    /// Returns `true` if pin-to-pin short circuit is flagged.
    #[must_use]
    pub const fn pin_short_circuit(self) -> bool {
        self.has_fault(AmpFault::PinShortCircuit)
    }

    /// Returns `true` if DC offset protection at speaker terminals is flagged.
    #[must_use]
    pub const fn dc_offset_protect(self) -> bool {
        self.has_fault(AmpFault::DcOffsetProtect)
    }

    /// Returns a list of active faults represented by these flags.
    #[must_use]
    pub fn faults(self) -> Vec<AmpFault> {
        AmpFault::ALL
            .iter()
            .copied()
            .filter(|&f| self.has_fault(f))
            .collect()
    }

    /// Returns comma-separated active fault names, or `"None"` if no faults are present.
    #[must_use]
    pub fn names_joined(self) -> String {
        let faults = self.faults();
        if faults.is_empty() {
            "None".to_string()
        } else {
            faults
                .iter()
                .map(|f| f.name())
                .collect::<Vec<_>>()
                .join(", ")
        }
    }
}

impl Display for AmpErrorFlags {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.is_clear() {
            write!(f, "0x00 (No faults)")
        } else {
            write!(f, "0x{:02X} (", self.0)?;
            let active = self.faults();
            for (idx, fault) in active.iter().enumerate() {
                if idx > 0 {
                    write!(f, ", ")?;
                }
                write!(f, "{}", fault.name())?;
            }
            write!(f, ")")
        }
    }
}

/// MA12070P power mode profile preset (`PMprofile`, register 0x1D bits 2:0).
///
/// Register-model correction: these are the WRITABLE presets 0-5 (5 =
/// custom profile); the READ-ONLY live modulation mode monitor is
/// [`PowerModeMon`] (register 0x60 bits 1:0, PM0-PM3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PowerModeProfile {
    /// High audio performance / unconstrained Class D (PMP0).
    Pmp0,
    /// Low idle power optimization (PMP1).
    Pmp1,
    /// Default balanced / dynamic power mode (PMP2).
    Pmp2,
    /// Custom power mode profile (PMP3).
    Pmp3,
    /// Custom power mode profile (PMP4).
    Pmp4,
    /// Custom profile (PMP5; contents from the `pm3_man` register `0x1E`).
    Pmp5Custom,
}

impl PowerModeProfile {
    /// Decodes a power mode profile from register 0x1D bits `[2:0]`.
    ///
    /// Decodes a power mode profile from an isolated field value (`0..=5`).
    ///
    /// Use this when the value already carries only the `PMprofile` field,
    /// e.g. a CLI argument — not a full register `0x1D` byte.
    #[must_use]
    pub const fn from_field(field: u8) -> Self {
        Self::from_raw(field)
    }

    /// Values 0-4 map to PMP0-PMP4; 5 maps to `PMP5Custom`; values 6-7 also map to `PMP5Custom`.
    #[must_use]
    pub const fn from_raw(raw: u8) -> Self {
        match raw & 0x07 {
            0 => Self::Pmp0,
            1 => Self::Pmp1,
            2 => Self::Pmp2,
            3 => Self::Pmp3,
            4 => Self::Pmp4,
            _ => Self::Pmp5Custom,
        }
    }

    /// Returns the raw 3-bit register value.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Pmp0 => 0,
            Self::Pmp1 => 1,
            Self::Pmp2 => 2,
            Self::Pmp3 => 3,
            Self::Pmp4 => 4,
            Self::Pmp5Custom => 5,
        }
    }

    /// Tries to create a `PowerModeProfile` from a raw register value.
    ///
    /// Valid values are `0..=5`; `6` and `7` are reserved.
    ///
    /// # Errors
    /// Returns the invalid profile value (6 or 7) if out of range.
    pub const fn try_from_raw(raw: u8) -> Result<Self, u8> {
        if (raw & 0x07) <= 5 {
            Ok(Self::from_raw(raw))
        } else {
            Err(raw & 0x07)
        }
    }

    /// Returns the canonical lowercase identifier (`"pmp0"`..`"pmp5"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pmp0 => "pmp0",
            Self::Pmp1 => "pmp1",
            Self::Pmp2 => "pmp2",
            Self::Pmp3 => "pmp3",
            Self::Pmp4 => "pmp4",
            Self::Pmp5Custom => "pmp5",
        }
    }

    /// Parses an allowed 24 V PVDD power mode profile (`"pmp0"`, `"pmp2"`, `"pmp4"`).
    ///
    /// # Errors
    /// Returns an error for `Pmp1`, `Pmp3`, `Pmp5Custom`, or unrecognized names.
    pub fn parse_allowed(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pmp0" | "0" => Ok(Self::Pmp0),
            "pmp2" | "2" => Ok(Self::Pmp2),
            "pmp4" | "4" => Ok(Self::Pmp4),
            _ => Err(format!(
                "invalid power mode profile '{raw}': expected pmp0, pmp2, or pmp4"
            )),
        }
    }

    /// Returns the canonical UI/diagnostics human-readable label for this power profile.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pmp0 => "Low Idle (PMP0)",
            Self::Pmp1 => "Low Idle (PMP1)",
            Self::Pmp2 => "High Perf (PMP2)",
            Self::Pmp3 => "Balanced (PMP3)",
            Self::Pmp4 => "High Eff. (PMP4)",
            Self::Pmp5Custom => "Custom (PMP5)",
        }
    }

    /// Returns a human-readable description of this power profile.
    #[must_use]
    pub const fn description(self) -> &'static str {
        self.label()
    }
}

/// Hardware register preset values for a named [`ListeningProfile`] (24 V PVDD).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListeningPreset {
    /// Power mode profile (`0x1D`).
    pub pm_profile: PowerModeProfile,
    /// Limiter threshold in dBFS (`0x47..0x4A`).
    pub limiter_threshold_dbfs: i16,
    /// Limiter attack slew (`0x35` bits 7:6).
    pub limiter_attack: LimiterSlew,
    /// Limiter release slew (`0x35` bits 5:4).
    pub limiter_release: LimiterSlew,
    /// Soft-clipping enabled (`0x0A` bit 7).
    pub soft_clip: bool,
}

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
    /// User-edited tuning diverging from a named preset.
    Custom,
}

impl ListeningProfile {
    /// Returns the hardware preset values for named profiles, or `None` for [`Self::Custom`].
    #[must_use]
    pub const fn preset(self) -> Option<ListeningPreset> {
        match self {
            Self::Reference => Some(ListeningPreset {
                pm_profile: PowerModeProfile::Pmp2,
                limiter_threshold_dbfs: -2,
                limiter_attack: LimiterSlew::Fast,
                limiter_release: LimiterSlew::Slow,
                soft_clip: false,
            }),
            Self::Everyday => Some(ListeningPreset {
                pm_profile: PowerModeProfile::Pmp2,
                limiter_threshold_dbfs: -4,
                limiter_attack: LimiterSlew::Normal,
                limiter_release: LimiterSlew::Normal,
                soft_clip: true,
            }),
            Self::HighOutput => Some(ListeningPreset {
                pm_profile: PowerModeProfile::Pmp4,
                limiter_threshold_dbfs: -3,
                limiter_attack: LimiterSlew::Fast,
                limiter_release: LimiterSlew::Normal,
                soft_clip: true,
            }),
            Self::LateNight => Some(ListeningPreset {
                pm_profile: PowerModeProfile::Pmp0,
                limiter_threshold_dbfs: -18,
                limiter_attack: LimiterSlew::Normal,
                limiter_release: LimiterSlew::Slow,
                soft_clip: false,
            }),
            Self::Custom => None,
        }
    }

    /// Canonical lowercase D-Bus/serde identifier.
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

    /// Canonical human-readable UI/diagnostics label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Reference => "Reference",
            Self::Everyday => "Everyday",
            Self::HighOutput => "High-Output",
            Self::LateNight => "Late-Night",
            Self::Custom => "Custom",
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

impl Display for ListeningProfile {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Display for PowerModeProfile {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.description())
    }
}

/// Live modulation power mode monitor (`dcu_mon0.pm_mon`, register 0x60
/// bits 1:0, READ-ONLY). Values 0-3 map to modulation modes PM0-PM3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PowerModeMon {
    /// Modulation mode PM0.
    Pm0,
    /// Modulation mode PM1.
    Pm1,
    /// Modulation mode PM2.
    Pm2,
    /// Modulation mode PM3.
    Pm3,
}

impl PowerModeMon {
    /// Decodes the power mode monitor from register 0x60 bits `[1:0]`.
    #[must_use]
    pub const fn from_raw(raw: u8) -> Self {
        match raw & 0x03 {
            0 => Self::Pm0,
            1 => Self::Pm1,
            2 => Self::Pm2,
            _ => Self::Pm3,
        }
    }

    /// Returns the canonical human-readable label with mode code in parentheses.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pm0 => "Standby (PM0)",
            Self::Pm1 => "Low Power (PM1)",
            Self::Pm2 => "Mid Power (PM2)",
            Self::Pm3 => "High Power (PM3)",
        }
    }

    /// Returns the human-readable description of this modulation mode.
    #[must_use]
    pub const fn description(self) -> &'static str {
        self.label()
    }
}

impl Display for PowerModeMon {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.description())
    }
}

/// Decoded PM2 modulation configuration from register 0x1B.
///
/// Register-model correction: register 0x1B configures the PM2 modulation
/// scheme (`usespread_pm2` / `dtsteps_pm2` / `baltype_pm2`); the digital
/// serial input format lives in register 0x35 (`i2s_format`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Pm2Config {
    /// `usespread_pm2` (bit 6): PM2 PWM spread-spectrum mode on/off.
    pub usespread: bool,
    /// `dtsteps_pm2` (bits 5:3): dead time setting in 10 ns steps (reset 3).
    pub dtsteps: u8,
    /// `baltype_pm2` (bits 2:0): PM2 balancing sensor scheme (reset 1).
    pub baltype: u8,
}

impl Pm2Config {
    /// Decodes the PM2 configuration from register 0x1B.
    #[must_use]
    pub const fn from_raw(raw: u8) -> Self {
        Self {
            usespread: (raw & 0x40) != 0,
            dtsteps: (raw >> 3) & 0x07,
            baltype: raw & 0x07,
        }
    }
}

impl Display for Pm2Config {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "spread: {} | dt: {} steps | baltype: {}",
            if self.usespread { "on" } else { "off" },
            self.dtsteps,
            self.baltype
        )
    }
}

/// Operational status of an internal DCU charge pump channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DcuChannelStatus {
    /// Charge pump is active and regulated (bit 4 set).
    Active,
    /// Charge pump is in standby or idle (bit 4 clear).
    Standby,
}

impl DcuChannelStatus {
    /// Decodes DCU channel status from register bits (bit 4: 0x10).
    #[must_use]
    pub const fn from_raw(raw: u8) -> Self {
        if (raw & 0x10) != 0 {
            Self::Active
        } else {
            Self::Standby
        }
    }

    /// Returns `true` if the channel charge pump is active and regulated.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }

    /// Returns a human-readable status description.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Active => "Active / Regulated",
            Self::Standby => "Standby / Idle",
        }
    }
}

impl Display for DcuChannelStatus {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.description())
    }
}

/// Decoded status of both internal DCU charge pump channels (status
/// registers 0x61 and 0x65; `dcu_mon0`/`dcu_mon1` bitfields span 0x60-0x62
/// and 0x64-0x66 respectively in the driver header).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DcuMonitor {
    /// Channel 0 charge pump operational status.
    pub ch0: DcuChannelStatus,
    /// Channel 1 charge pump operational status.
    pub ch1: DcuChannelStatus,
}

impl DcuMonitor {
    /// Decodes DCU monitor status registers 0x61 and 0x65.
    #[must_use]
    pub const fn from_raw(dcu0: u8, dcu1: u8) -> Self {
        Self {
            ch0: DcuChannelStatus::from_raw(dcu0),
            ch1: DcuChannelStatus::from_raw(dcu1),
        }
    }
}

impl Display for DcuMonitor {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "Ch0: {} | Ch1: {}", self.ch0, self.ch1)
    }
}

/// Comprehensive register status of the MA12070P amplifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmpStatus {
    /// Live modulation power mode monitor (`dcu_mon0.pm_mon`, register
    /// 0x60, read-only; PM0-PM3). The writable preset is `0x1D`.
    pub pm_mon: PowerModeMon,
    /// PM2 modulation configuration (register 0x1B).
    pub pm2_config: Pm2Config,
    /// Internal DCU charge pump status.
    pub dcu_monitor: DcuMonitor,
    /// Real-time live error flags (register 0x7C).
    pub live_errors: AmpErrorFlags,
    /// Latched historical error accumulation flags (register 0x6D).
    pub latched_errors: AmpErrorFlags,
}

impl AmpStatus {
    /// Decodes a 6-byte register snapshot read from
    /// `[REG_ERROR_LIVE, REG_ERROR_ACC, REG_DCU_PM_MON, REG_DCU_MON0, REG_DCU_MON1, REG_PM2_CONFIG]`.
    #[must_use]
    pub const fn from_raw_registers(regs: [u8; 6]) -> Self {
        let [live_err, acc_err, pm_mon, dcu0, dcu1, pm2_cfg] = regs;
        Self {
            pm_mon: PowerModeMon::from_raw(pm_mon),
            pm2_config: Pm2Config::from_raw(pm2_cfg),
            dcu_monitor: DcuMonitor::from_raw(dcu0, dcu1),
            live_errors: AmpErrorFlags::from_bits(live_err),
            latched_errors: AmpErrorFlags::from_bits(acc_err),
        }
    }

    /// Computes the three-step rising-edge register value sequence (`low -> high -> low`)
    /// on bit 2 (`0x04`) of `REG_EH_CLEAR` (register `0x2D`) required to clear latched faults.
    #[must_use]
    pub const fn eh_clear_pulse_sequence(cur: u8) -> [u8; 3] {
        [cur & !0x04, cur | 0x04, cur & !0x04]
    }
}

impl Display for AmpStatus {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "PM Monitor (live)     : {}", self.pm_mon)?;
        writeln!(f, "PM2 Modulation Config : {}", self.pm2_config)?;
        writeln!(f, "Internal Charge Pumps : {}", self.dcu_monitor)?;
        writeln!(
            f,
            "---------------------------------------------------------"
        )?;
        writeln!(f, "Real-Time Amplifier Status:")?;
        let live_flags = self.live_errors.faults();
        if live_flags.is_empty() {
            writeln!(f, "  [OK] Normal operation (No faults detected)")?;
        } else {
            for fault in &live_flags {
                writeln!(
                    f,
                    "  [CRITICAL FAULT] {}: {}",
                    fault.name(),
                    fault.description()
                )?;
            }
        }
        writeln!(
            f,
            "---------------------------------------------------------"
        )?;
        writeln!(f, "Historical Event History (Latched Since Boot):")?;
        let latched_flags = self.latched_errors.faults();
        if latched_flags.is_empty() {
            write!(f, "  [OK] No errors logged since boot")?;
        } else {
            for (idx, fault) in latched_flags.iter().enumerate() {
                if idx > 0 {
                    writeln!(f)?;
                }
                writeln!(f, "  [HISTORICAL EVENT] {}", fault.name())?;
                write!(f, "                     ↳ Detail: {}", fault.description())?;
            }
        }
        Ok(())
    }
}

/// Phase 1.5 configuration values readable and writable on the MA12070P.
///
/// Groups the user-configurable amplifier settings: master volume, serial mute,
/// manual power mode, power mode profile, I2S format, and audio input gain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "models independent MA12070P register enable bits"
)]
pub struct AmpSettings {
    /// Master volume attenuation (`dB = raw − 144`, 0..=144; 0 is full mute, 144 is 0 dB).
    pub master_volume_raw: u16,
    /// Master volume fractional register value (0.25 dB steps, bits 1:0 of 0x41).
    pub master_volume_frac: u8,
    /// Serial mute state (register 0x36 bit 7).
    pub serial_muted: bool,
    /// Decoded manual power mode `PM_man` (bits 5:4 of register 0x00).
    pub pm_ctrl_pm: PowerModeCtrl,
    /// Power mode profile selection (bits 2:0 of register 0x1D, 0-5).
    pub pm_profile: PowerModeProfile,
    /// I2S format select (bits 2:0 of register 0x35).
    pub i2s_format: I2sFormat,
    /// Audio input mode (bits 7:5 of register 0x25, 0-5).
    pub audio_in_mode: AudioInputMode,
    /// VLP audio processor enabled (`0x35` bit 3).
    pub audio_proc_enabled: bool,
    /// VLP output limiter enabled (`0x36` bit 6).
    pub limiter_enabled: bool,
    /// Limiter threshold in dBFS (`0x47`, `dBFS = 24 - reg`).
    pub limiter_threshold_dbfs: i16,
    /// Limiter attack slew rate (`0x35` bits 7:6).
    pub limiter_attack: LimiterSlew,
    /// Limiter release slew rate (`0x35` bits 5:4).
    pub limiter_release: LimiterSlew,
    /// Soft-clipping enabled (`0x0A` bit 7 `lf_clamp_en`).
    pub soft_clip: bool,
}

impl AmpSettings {
    /// Decodes a legacy 7-byte register snapshot read from
    /// `[REG_PM_CTRL, REG_PM_PROFILE, REG_AUDIO_IN_MODE, REG_I2S_FORMAT, REG_AUDIO_PROC, REG_VOL_DB_MASTER, REG_VOL_LSB_MASTER]`.
    ///
    /// Note: `REG_SOFT_CLIP` (`0x0A`, reset value `0x0C`) and `REG_THR_DB_CH0`
    /// (`0x47`, reset value `0x18` = `0 dBFS`) are synthesized using MA12070P
    /// datasheet reset-default placeholders; prefer
    /// [`Self::from_raw_registers_extended`] when reading all 9 registers.
    #[must_use]
    pub const fn from_raw_registers(regs: [u8; 7]) -> Self {
        Self::from_raw_registers_extended([
            regs[0], regs[1], regs[2], regs[3], regs[4], regs[5], regs[6], 0x0C, 0x18,
        ])
    }

    /// Decodes a 9-byte register snapshot including `REG_SOFT_CLIP` (`0x0A`)
    /// and `REG_THR_DB_CH0` (`0x47`).
    #[must_use]
    pub const fn from_raw_registers_extended(regs: [u8; 9]) -> Self {
        let [
            pm_ctrl,
            pm_profile,
            audio_in_mode,
            i2s_format,
            audio_proc,
            vol_int,
            vol_frac,
            soft_clip_reg,
            thr_db_ch0,
        ] = regs;
        Self {
            // `as` casts required inside const blocks (From is not const fn);
            // u8 -> u16 is lossless. VLP register decode: raw = 168 − reg,
            // clamped to the user scale 0..=144 (reg < 24 = boost).
            master_volume_raw: decode_vlp_raw(vol_int as u16),
            master_volume_frac: vol_frac & 0x03,
            serial_muted: is_muted_bit(audio_proc),
            pm_ctrl_pm: PowerModeCtrl::from_register(pm_ctrl),
            pm_profile: PowerModeProfile::from_raw(pm_profile),
            i2s_format: I2sFormat::from_raw(i2s_format),
            audio_in_mode: AudioInputMode::from_raw(audio_in_mode),
            audio_proc_enabled: (i2s_format & AUDIO_PROC_ENABLE_MASK) != 0,
            limiter_enabled: (audio_proc & LIMITER_ENABLE_MASK) != 0,
            limiter_threshold_dbfs: 24_i16 - (thr_db_ch0 as i16),
            limiter_attack: LimiterSlew::decode((i2s_format & LIMITER_ATTACK_MASK) >> 6),
            limiter_release: LimiterSlew::decode((i2s_format & LIMITER_RELEASE_MASK) >> 4),
            soft_clip: (soft_clip_reg & SOFT_CLIP_ENABLE_MASK) != 0,
        }
    }
}

impl Display for AmpSettings {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        // dB = raw − 144 (user attenuation scale; raw 144 = 0 dB,
        // raw 0 = −144 dB).
        writeln!(
            f,
            "Master Volume         : {} dB (raw {}, frac {})",
            i32::from(self.master_volume_raw) - 144,
            self.master_volume_raw,
            self.master_volume_frac
        )?;
        writeln!(
            f,
            "Serial Mute           : {}",
            if self.serial_muted {
                "Muted"
            } else {
                "Unmuted"
            }
        )?;
        writeln!(f, "Power Mode            : {}", self.pm_ctrl_pm)?;
        writeln!(f, "Power Mode Profile    : {}", self.pm_profile)?;
        writeln!(f, "I2S Format Select     : {}", self.i2s_format)?;
        writeln!(f, "Audio Input Mode      : {}", self.audio_in_mode)?;
        writeln!(
            f,
            "Audio Processor (VLP) : {}",
            if self.audio_proc_enabled {
                "Enabled"
            } else {
                "Bypassed"
            }
        )?;
        writeln!(
            f,
            "Audio Limiter         : {}",
            if self.limiter_enabled {
                "Enabled"
            } else {
                "Disabled"
            }
        )?;
        writeln!(
            f,
            "Limiter Threshold     : {} dBFS",
            self.limiter_threshold_dbfs
        )?;
        writeln!(
            f,
            "Limiter Attack/Release: {} / {}",
            self.limiter_attack.label(),
            self.limiter_release.label()
        )?;
        write!(
            f,
            "Soft-Clipping         : {}",
            if self.soft_clip {
                "Enabled"
            } else {
                "Disabled"
            }
        )?;
        Ok(())
    }
}

/// Hardware connection and GPIO pinout metadata for the MA12070P amplifier.
#[derive(Debug, Clone)]
pub struct AmpHardwareInfo {
    /// Linux I2C bus number.
    pub bus: u8,
    /// I2C slave device address.
    pub address: AmpI2cAddress,
    /// Kernel device path.
    pub device_path: Box<str>,
    /// SDA data line GPIO descriptor.
    pub sda_pin: GpioPinInfo,
    /// SCL clock line GPIO descriptor.
    pub scl_pin: GpioPinInfo,
    /// Hardware 3.3V pin location on 40-pin header.
    pub vcc_pin: PhysicalPin,
    /// Hardware GND pin location on 40-pin header.
    pub gnd_pin: PhysicalPin,
}

/// Validates that `bus` corresponds to the Raspberry Pi 3 BSC1 controller (I2C-1).
fn validate_rpi3_bus(bus: u8) -> Result<(), AmpError> {
    if bus != MA12070P_DEFAULT_I2C_BUS {
        return Err(AmpError::unsupported_bus(bus));
    }
    Ok(())
}

impl AmpHardwareInfo {
    fn new_rpi3_unchecked(bus: u8, address: AmpI2cAddress) -> Self {
        const SDA_BCM: BcmPin = BcmPin::new(2);
        const SDA_PHYS: PhysicalPin = PhysicalPin::new(3);
        const SCL_BCM: BcmPin = BcmPin::new(3);
        const SCL_PHYS: PhysicalPin = PhysicalPin::new(5);
        const VCC_PHYS: PhysicalPin = PhysicalPin::new(1);
        const GND_PHYS: PhysicalPin = PhysicalPin::new(9);

        let device_path = format!("/dev/i2c-{bus}").into_boxed_str();

        Self {
            bus,
            address,
            device_path,
            sda_pin: GpioPinInfo {
                bcm_pin: SDA_BCM,
                physical_pin: SDA_PHYS,
                signal_name: "I2C-1 Data (SDA)",
                bus_protocol: "I2C (i2c-dev / Broadcom BSC1)",
                electrical_config: "Internal 1.8k pull-up to 3.3V",
            },
            scl_pin: GpioPinInfo {
                bcm_pin: SCL_BCM,
                physical_pin: SCL_PHYS,
                signal_name: "I2C-1 Clock (SCL)",
                bus_protocol: "I2C (i2c-dev / Broadcom BSC1)",
                electrical_config: "Internal 1.8k pull-up to 3.3V",
            },
            vcc_pin: VCC_PHYS,
            gnd_pin: GND_PHYS,
        }
    }

    /// Returns the standard Raspberry Pi 3 I2C-1 pinout for the MA12070P amplifier.
    #[must_use]
    pub fn rpi3_default(address: AmpI2cAddress) -> Self {
        Self::new_rpi3_unchecked(MA12070P_DEFAULT_I2C_BUS, address)
    }

    /// Returns Raspberry Pi 3 I2C pinout metadata for `bus` and `address`.
    ///
    /// # Errors
    /// Returns [`AmpError`] if `bus` is not [`MA12070P_DEFAULT_I2C_BUS`] (`1`).
    pub fn try_rpi3_with_bus_and_address(
        bus: u8,
        address: AmpI2cAddress,
    ) -> Result<Self, AmpError> {
        validate_rpi3_bus(bus)?;
        Ok(Self::new_rpi3_unchecked(bus, address))
    }
}

/// Categorized failure kinds for amplifier hardware operations.
#[derive(Debug)]
pub(crate) enum AmpErrorKind {
    I2c(rppal::i2c::Error),
    Cancelled {
        message: Box<str>,
    },
    InvalidAddress {
        address: u8,
    },
    UnsupportedBus {
        bus: u8,
    },
    MockFault {
        message: Box<str>,
    },
    /// Register write verification failed (read-back mismatch).
    Verification {
        register: u8,
        wrote: u8,
        read: u8,
    },
    /// Invalid argument value for a domain operation.
    InvalidArgument {
        param: &'static str,
        value: u16,
    },
}

/// Canonical error returned by MA12070P amplifier drivers and utilities.
#[derive(Debug)]
pub struct AmpError {
    kind: AmpErrorKind,
    backtrace: Backtrace,
}

impl AmpError {
    pub(crate) fn new(kind: AmpErrorKind) -> Self {
        Self {
            kind,
            backtrace: Backtrace::capture(),
        }
    }

    pub(crate) fn i2c(err: rppal::i2c::Error) -> Self {
        Self::new(AmpErrorKind::I2c(err))
    }

    pub(crate) fn cancelled(message: impl Into<Box<str>>) -> Self {
        Self::new(AmpErrorKind::Cancelled {
            message: message.into(),
        })
    }

    pub(crate) fn invalid_address(address: u8) -> Self {
        Self::new(AmpErrorKind::InvalidAddress { address })
    }

    pub(crate) fn unsupported_bus(bus: u8) -> Self {
        Self::new(AmpErrorKind::UnsupportedBus { bus })
    }

    pub(crate) fn mock_fault(message: impl Into<Box<str>>) -> Self {
        Self::new(AmpErrorKind::MockFault {
            message: message.into(),
        })
    }

    pub(crate) fn verification(register: u8, wrote: u8, read: u8) -> Self {
        Self::new(AmpErrorKind::Verification {
            register,
            wrote,
            read,
        })
    }

    pub(crate) fn invalid_argument(param: &'static str, value: u16) -> Self {
        Self::new(AmpErrorKind::InvalidArgument { param, value })
    }

    /// Returns `true` if this error was caused by an I2C communication or bus failure.
    #[must_use]
    pub const fn is_i2c(&self) -> bool {
        matches!(self.kind, AmpErrorKind::I2c(_))
    }

    /// Returns `true` if this error was caused by task cancellation or runtime shutdown.
    #[must_use]
    pub const fn is_cancelled(&self) -> bool {
        matches!(self.kind, AmpErrorKind::Cancelled { .. })
    }

    /// Returns `true` if this error was caused by an invalid I2C address.
    #[must_use]
    pub const fn is_invalid_address(&self) -> bool {
        matches!(self.kind, AmpErrorKind::InvalidAddress { .. })
    }

    /// Returns `true` if this error was caused by an unsupported I2C bus number.
    #[must_use]
    pub const fn is_unsupported_bus(&self) -> bool {
        matches!(self.kind, AmpErrorKind::UnsupportedBus { .. })
    }

    /// Returns `true` if this error was caused by an injected mock fault.
    #[must_use]
    pub const fn is_mock_fault(&self) -> bool {
        matches!(self.kind, AmpErrorKind::MockFault { .. })
    }

    /// Returns `true` if this error was caused by a register write verification mismatch.
    #[must_use]
    pub const fn is_verification(&self) -> bool {
        matches!(self.kind, AmpErrorKind::Verification { .. })
    }

    /// Returns `true` if this error was caused by an invalid argument value.
    #[must_use]
    pub const fn is_invalid_argument(&self) -> bool {
        matches!(self.kind, AmpErrorKind::InvalidArgument { .. })
    }

    /// Returns the captured backtrace for this error.
    #[must_use]
    pub const fn backtrace(&self) -> &Backtrace {
        &self.backtrace
    }

    fn fmt_kind(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match &self.kind {
            AmpErrorKind::I2c(err) => write!(f, "I2C bus error: {err}"),
            AmpErrorKind::Cancelled { message } => write!(f, "task cancelled: {message}"),
            AmpErrorKind::InvalidAddress { address } => {
                write!(
                    f,
                    "invalid MA12070P I2C address: 0x{address:02X} (expected 0x{MA12070P_MIN_I2C_ADDR:02X}..=0x{MA12070P_MAX_I2C_ADDR:02X})"
                )
            }
            AmpErrorKind::UnsupportedBus { bus } => {
                write!(
                    f,
                    "unsupported I2C bus {bus}: hardware driver models Raspberry Pi 3 BSC1 (i2c-{MA12070P_DEFAULT_I2C_BUS}) only"
                )
            }
            AmpErrorKind::MockFault { message } => write!(f, "injected mock fault: {message}"),
            AmpErrorKind::Verification {
                register,
                wrote,
                read,
            } => write!(
                f,
                "register 0x{register:02X} verification failed: wrote 0x{wrote:02X}, read back 0x{read:02X}"
            ),
            AmpErrorKind::InvalidArgument { param, value } => {
                write!(f, "invalid argument {param}: value {value} out of range")
            }
        }
    }
}

speaker_common::impl_canonical_error_display!(AmpError);

impl std::error::Error for AmpError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            AmpErrorKind::I2c(err) => Some(err),
            _ => None,
        }
    }
}

impl From<rppal::i2c::Error> for AmpError {
    fn from(err: rppal::i2c::Error) -> Self {
        Self::i2c(err)
    }
}

/// Test-bus seam: lets `embedded-hal` mock buses with `&'static str` errors
/// satisfy the `AmpError: From<E>` bound of [`HardwareDevice`] in integration
/// tests. Bus errors from such mocks are surfaced as mock faults.
impl From<&'static str> for AmpError {
    fn from(err: &'static str) -> Self {
        Self::mock_fault(err)
    }
}

impl FromJoinError for AmpError {
    fn from_cancelled(message: impl Into<Box<str>>) -> Self {
        Self::cancelled(message)
    }
}

/// Controllable in-memory mock for [`AmpDevice`].
#[derive(Debug, Clone)]
pub struct AmpDeviceMock {
    state: Arc<RwLock<MockState>>,
}

#[derive(Debug)]
struct MockState {
    pm_mon: PowerModeMon,
    pm2_config: Pm2Config,
    dcu_monitor: DcuMonitor,
    live_errors: AmpErrorFlags,
    /// Optional queued overrides returned one-per-call by `read_live_errors`
    /// before falling back to `live_errors`.
    live_error_queue: VecDeque<AmpErrorFlags>,
    latched_errors: AmpErrorFlags,
    fault: Option<Box<str>>,
    // Transient single-shot write failures (test seam): the next N write
    // calls on the ordering-critical writes (master volume, serial mute)
    // fail once and then recover, modeling a single NACK on a misbehaving
    // bus (unlike `fault`, which fails every operation uniformly).
    transient_write_failures: u32,
    // Write-path mock state (Phase 1.5). Stores the hardware `0x40` VLP
    // register encoding (24 − dB) to mirror `HardwareDevice` fidelity.
    mock_master_volume_reg: u16,
    mock_pm_ctrl: u8,
    mock_pm_profile: u8,
    mock_audio_in_mode: u8,
    // Full-register mock fidelity for `0x35` (I2S format bits 2:0, VLP
    // enable bit 3, limiter slew bits 7:4) and `0x36` (serial mute bit 7,
    // limiter enable bit 6): every writer performs a real read-modify-write
    // on the shared byte, exactly like `HardwareDevice`, so mask-preservation
    // interactions between writers are exercised.
    mock_reg_0x0a: u8,
    mock_reg_0x26: u8,
    mock_reg_0x35: u8,
    mock_reg_0x36: u8,
    mock_limiter_thresholds_dbfs: i16,
}

impl MockState {
    /// Consumes one armed one-shot transient write failure, if any.
    fn take_transient_write_failure(&mut self) -> bool {
        if self.transient_write_failures > 0 {
            self.transient_write_failures -= 1;
            return true;
        }
        false
    }
}

impl AmpDeviceMock {
    fn new() -> Self {
        Self {
            state: Arc::new(RwLock::new(MockState {
                pm_mon: PowerModeMon::Pm2,
                pm2_config: Pm2Config {
                    usespread: false,
                    dtsteps: 3,
                    baltype: 1,
                },
                dcu_monitor: DcuMonitor {
                    ch0: DcuChannelStatus::Active,
                    ch1: DcuChannelStatus::Active,
                },
                live_errors: AmpErrorFlags::NONE,
                live_error_queue: VecDeque::new(),
                latched_errors: AmpErrorFlags::NONE,
                fault: None,
                transient_write_failures: 0,
                // Write-path defaults
                mock_master_volume_reg: 168 - 116, // ≈ -28 dB (raw 116 ⇒ reg 52)
                // Silicon reset defaults per `ma120x0p.h`: manualPM=0
                // (auto power-mode), pm_man=3 (0x30), pmprofile=0 (0x1D).
                // After an `/ENABLE` reset pulse the chip returns to these
                // values — the mock must match.
                mock_pm_ctrl: 0x30,    // manualPM=0, PM_man=3 (auto PM)
                mock_pm_profile: 0,    // PMP0 (silicon reset default)
                mock_audio_in_mode: 0, // 20dB gain
                mock_reg_0x0a: 0x0C,   // soft-clipping disabled, OCP latch enabled (reset default)
                mock_reg_0x26: 0x04,   // Eh_dcShdn bit 2 = 1 (reset default)
                mock_reg_0x35: 0x01,   // Left-Justified (reset default per datasheet)
                mock_reg_0x36: 0x01,   // bit0 set (live reset default); unmuted
                mock_limiter_thresholds_dbfs: -15, // driver probe default
            })),
        }
    }

    /// Sets the simulated live error flags.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_live_errors(&self, flags: AmpErrorFlags) {
        let mut state = self.state.write().expect("mock lock poisoned");
        state.live_errors = flags;
    }

    /// Arms a one-shot simulated live error value for the next
    /// `read_live_errors` call only (subsequent reads return `live_errors`).
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_live_errors_one_shot(&self, flags: AmpErrorFlags) {
        self.set_live_errors_sequence([flags]);
    }

    /// Queues a sequence of simulated live error values consumed one per
    /// `read_live_errors` call before falling back to `live_errors`.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_live_errors_sequence(&self, seq: impl IntoIterator<Item = AmpErrorFlags>) {
        let mut state = self.state.write().expect("mock lock poisoned");
        state.live_error_queue = seq.into_iter().collect();
    }

    /// Sets the simulated latched historical error flags.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_latched_errors(&self, flags: AmpErrorFlags) {
        let mut state = self.state.write().expect("mock lock poisoned");
        state.latched_errors = flags;
    }

    /// Sets the simulated live power-mode monitor value.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_pm_mon(&self, mode: PowerModeMon) {
        let mut state = self.state.write().expect("mock lock poisoned");
        state.pm_mon = mode;
    }

    /// Sets the simulated PM2 modulation configuration.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_pm2_config(&self, config: Pm2Config) {
        let mut state = self.state.write().expect("mock lock poisoned");
        state.pm2_config = config;
    }

    /// Sets the simulated DCU charge pump monitor status.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_dcu_monitor(&self, dcu: DcuMonitor) {
        let mut state = self.state.write().expect("mock lock poisoned");
        state.dcu_monitor = dcu;
    }

    /// Injects or clears a simulated hardware fault.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_fault(&self, fault: Option<Box<str>>) {
        let mut state = self.state.write().expect("mock lock poisoned");
        state.fault = fault;
    }

    /// Arms N one-shot transient write failures: the next N **write** calls
    /// fail with a mock fault and subsequent calls recover. Models a single
    /// transient NACK on a misbehaving bus, unlike [`Self::set_fault`],
    /// which fails every operation (reads and writes) uniformly.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_transient_write_failures(&self, count: u32) {
        self.state
            .write()
            .expect("mock lock poisoned")
            .transient_write_failures = count;
    }

    fn read_status(&self) -> Result<AmpStatus, AmpError> {
        let state = self.state.read().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        Ok(AmpStatus {
            pm_mon: state.pm_mon,
            pm2_config: state.pm2_config,
            dcu_monitor: state.dcu_monitor,
            live_errors: state.live_errors,
            latched_errors: state.latched_errors,
        })
    }

    fn clear_latched_errors(&self) -> Result<(), AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        state.latched_errors = AmpErrorFlags::NONE;
        Ok(())
    }

    fn read_live_errors(&self) -> Result<AmpErrorFlags, AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        if let Some(next) = state.live_error_queue.pop_front() {
            return Ok(next);
        }
        Ok(state.live_errors)
    }

    fn read_latched_errors(&self) -> Result<AmpErrorFlags, AmpError> {
        let state = self.state.read().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        Ok(state.latched_errors)
    }

    // === Write-path mock methods (Phase 1.5) ===

    fn read_settings(&self) -> Result<AmpSettings, AmpError> {
        let state = self.state.read().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        Ok(AmpSettings {
            master_volume_raw: decode_vlp_raw(state.mock_master_volume_reg),
            master_volume_frac: 0,
            serial_muted: state.mock_reg_0x36 & (1 << 7) != 0,
            pm_ctrl_pm: PowerModeCtrl::from_register(state.mock_pm_ctrl),
            pm_profile: PowerModeProfile::from_raw(state.mock_pm_profile & 0x07),
            i2s_format: I2sFormat::from_raw(state.mock_reg_0x35 & 0x07),
            audio_in_mode: AudioInputMode::from_raw(state.mock_audio_in_mode),
            audio_proc_enabled: (state.mock_reg_0x35 & AUDIO_PROC_ENABLE_MASK) != 0,
            limiter_enabled: (state.mock_reg_0x36 & LIMITER_ENABLE_MASK) != 0,
            limiter_threshold_dbfs: state.mock_limiter_thresholds_dbfs,
            limiter_attack: LimiterSlew::decode((state.mock_reg_0x35 & LIMITER_ATTACK_MASK) >> 6),
            limiter_release: LimiterSlew::decode((state.mock_reg_0x35 & LIMITER_RELEASE_MASK) >> 4),
            soft_clip: (state.mock_reg_0x0a & SOFT_CLIP_ENABLE_MASK) != 0,
        })
    }

    fn write_master_volume(&self, raw: u16) -> Result<(), AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        if state.take_transient_write_failure() {
            return Err(AmpError::mock_fault(Box::from("transient write failure")));
        }
        if raw > MASTER_VOLUME_RAW_MAX {
            return Err(AmpError::invalid_argument("master_volume_raw", raw));
        }
        // Store the same encoded register value as hardware: int = 168 − raw, frac = 0
        state.mock_master_volume_reg = 168 - raw;
        Ok(())
    }

    fn write_serial_mute(&self, muted: bool) -> Result<(), AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        if state.take_transient_write_failure() {
            return Err(AmpError::mock_fault(Box::from("transient write failure")));
        }
        // Real read-modify-write on the shared 0x36 byte (serial mute is
        // bit 7; the limiter enable bit 6 and other bits are preserved).
        state.mock_reg_0x36 = apply_mute_bit(state.mock_reg_0x36, muted);
        Ok(())
    }

    fn write_power_mode_ctrl(&self, pm: PowerModeCtrl) -> Result<(), AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        if state.take_transient_write_failure() {
            return Err(AmpError::mock_fault(Box::from("transient write failure")));
        }
        // Store the same encoded register value as hardware: Dynamic clears
        // only `manualPM` (bit 6, mask 0x40), preserving bit 7 and `PM_man`;
        // PM1-PM3 set `manualPM` and `PM_man` (mask 0x70).
        state.mock_pm_ctrl = match pm {
            PowerModeCtrl::Dynamic => state.mock_pm_ctrl & !0x40,
            other => (state.mock_pm_ctrl & !0x70) | 0x40 | ((other.as_u8() & 0x03) << 4),
        };
        Ok(())
    }

    fn write_power_mode_profile(&self, profile: PowerModeProfile) -> Result<(), AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        if state.take_transient_write_failure() {
            return Err(AmpError::mock_fault(Box::from("transient write failure")));
        }
        // Store encoded value: profile & 0x07
        state.mock_pm_profile = profile.as_u8() & 0x07;
        Ok(())
    }

    fn write_i2s_format(&self, format: I2sFormat) -> Result<(), AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        if state.take_transient_write_failure() {
            return Err(AmpError::mock_fault(Box::from("transient write failure")));
        }
        // Real read-modify-write on the shared 0x35 byte (format bits 2:0;
        // VLP enable bit 3 and limiter slew bits 7:4 are preserved).
        state.mock_reg_0x35 = (state.mock_reg_0x35 & 0xF8) | (format.as_u8() & 0x07);
        Ok(())
    }

    fn write_audio_in_mode(&self, mode: AudioInputMode) -> Result<(), AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        if state.take_transient_write_failure() {
            return Err(AmpError::mock_fault(Box::from("transient write failure")));
        }
        // Store encoded value: (mode & 0x07) << 5
        state.mock_audio_in_mode = (mode.as_u8() & 0x07) << 5;
        Ok(())
    }

    fn configure_limiter_slew(
        &self,
        attack: LimiterSlew,
        release: LimiterSlew,
    ) -> Result<(), AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        if state.take_transient_write_failure() {
            return Err(AmpError::mock_fault(Box::from("transient write failure")));
        }
        state.mock_reg_0x35 = (state.mock_reg_0x35 & !(LIMITER_ATTACK_MASK | LIMITER_RELEASE_MASK))
            | (attack.encode() << 6)
            | (release.encode() << 4);
        Ok(())
    }

    fn enable_audio_processor(&self) -> Result<(), AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        if state.take_transient_write_failure() {
            return Err(AmpError::mock_fault(Box::from("transient write failure")));
        }
        state.mock_reg_0x35 |= AUDIO_PROC_ENABLE_MASK;
        Ok(())
    }

    fn enable_limiter(&self) -> Result<(), AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        if state.take_transient_write_failure() {
            return Err(AmpError::mock_fault(Box::from("transient write failure")));
        }
        state.mock_reg_0x36 |= LIMITER_ENABLE_MASK;
        Ok(())
    }

    fn write_soft_clip(&self, enabled: bool) -> Result<(), AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        if state.take_transient_write_failure() {
            return Err(AmpError::mock_fault(Box::from("transient write failure")));
        }
        if enabled {
            state.mock_reg_0x0a |= SOFT_CLIP_ENABLE_MASK;
        } else {
            state.mock_reg_0x0a &= !SOFT_CLIP_ENABLE_MASK;
        }
        Ok(())
    }

    fn enable_dc_shutdown(&self) -> Result<(), AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        if state.take_transient_write_failure() {
            return Err(AmpError::mock_fault(Box::from("transient write failure")));
        }
        state.mock_reg_0x26 |= EH_DC_SHDN_MASK;
        Ok(())
    }

    fn write_limiter_thresholds(&self, dbfs: i16) -> Result<(), AmpError> {
        let mut state = self.state.write().expect("mock lock poisoned");
        if let Some(ref fault) = state.fault {
            return Err(AmpError::mock_fault(fault.clone()));
        }
        if state.take_transient_write_failure() {
            return Err(AmpError::mock_fault(Box::from("transient write failure")));
        }
        if !(-144..=0).contains(&dbfs) {
            return Err(AmpError::invalid_argument(
                "limiter_threshold_dbfs",
                dbfs.unsigned_abs(),
            ));
        }
        state.mock_limiter_thresholds_dbfs = dbfs;
        Ok(())
    }

    // === Mock state setters for test inspection (Phase 1.5) ===

    /// Returns `true` when the mocked VLP is enabled (`0x35` bit 3).
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    #[must_use]
    pub fn mock_vlp_enabled(&self) -> bool {
        self.state.read().expect("mock lock poisoned").mock_reg_0x35 & AUDIO_PROC_ENABLE_MASK != 0
    }

    /// Returns `true` when mocked soft-clipping is enabled (`0x0A` bit 7).
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    #[must_use]
    pub fn mock_soft_clip_enabled(&self) -> bool {
        self.state.read().expect("mock lock poisoned").mock_reg_0x0a & SOFT_CLIP_ENABLE_MASK != 0
    }

    /// Returns `true` when mocked DC shutdown protection is enabled (`0x26` bit 2).
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    #[must_use]
    pub fn mock_dc_shutdown_enabled(&self) -> bool {
        self.state.read().expect("mock lock poisoned").mock_reg_0x26 & EH_DC_SHDN_MASK != 0
    }

    /// Returns `true` when the mocked limiter is enabled (`0x36` bit 6).
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    #[must_use]
    pub fn mock_limiter_enabled(&self) -> bool {
        self.state.read().expect("mock lock poisoned").mock_reg_0x36 & LIMITER_ENABLE_MASK != 0
    }

    /// Gets the mocked limiter threshold (dBFS).
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    #[must_use]
    pub fn mock_limiter_thresholds(&self) -> i16 {
        self.state
            .read()
            .expect("mock lock poisoned")
            .mock_limiter_thresholds_dbfs
    }

    /// Get the mocked master volume raw value.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    #[must_use]
    pub fn mock_master_volume_raw(&self) -> u16 {
        decode_vlp_raw(
            self.state
                .read()
                .expect("mock lock poisoned")
                .mock_master_volume_reg,
        )
    }

    /// Get the mocked serial mute state.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    #[must_use]
    pub fn mock_serial_muted(&self) -> bool {
        self.state.read().expect("mock lock poisoned").mock_reg_0x36 & (1 << 7) != 0
    }

    /// Get the mocked `PM_CTRL` decoded `PM_man` value.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    #[must_use]
    pub fn mock_pm_ctrl(&self) -> PowerModeCtrl {
        let encoded = self.state.read().expect("mock lock poisoned").mock_pm_ctrl;
        PowerModeCtrl::from_register(encoded)
    }

    /// Get the mocked `PM_PROFILE` value (0-5: 0-4 presets, 5 custom).
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    #[must_use]
    pub fn mock_pm_profile(&self) -> PowerModeProfile {
        let raw = self
            .state
            .read()
            .expect("mock lock poisoned")
            .mock_pm_profile;
        PowerModeProfile::from_raw(raw & 0x07)
    }

    /// Get the mocked I2S format value.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    #[must_use]
    pub fn mock_i2s_format(&self) -> I2sFormat {
        let raw = self.state.read().expect("mock lock poisoned").mock_reg_0x35 & 0x07;
        I2sFormat::from_raw(raw)
    }

    /// Get the mocked audio input mode value.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    #[must_use]
    pub fn mock_audio_in_mode(&self) -> AudioInputMode {
        let encoded = self
            .state
            .read()
            .expect("mock lock poisoned")
            .mock_audio_in_mode;
        AudioInputMode::from_raw(encoded)
    }

    /// Set the mocked master volume raw value directly (for test setup).
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_mock_master_volume_raw(&self, raw: u16) {
        self.state
            .write()
            .expect("mock lock poisoned")
            .mock_master_volume_reg = 168 - raw;
    }

    /// Set the mocked serial mute state directly (for test setup).
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_mock_serial_muted(&self, muted: bool) {
        let mut state = self.state.write().expect("mock lock poisoned");
        state.mock_reg_0x36 = apply_mute_bit(state.mock_reg_0x36, muted);
    }

    /// Set the mocked `PM_CTRL` value directly (for test setup).
    ///
    /// Takes the decoded manual power mode `PM_man` and encodes it
    /// exactly like [`AmpDeviceMock::write_pm_ctrl`](Self::write_pm_ctrl)
    /// (`0x40 | (pm << 4)`, manualPM=1) so getters and `read_settings()`
    /// decode the same value back.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_mock_pm_ctrl(&self, pm: PowerModeCtrl) {
        self.state.write().expect("mock lock poisoned").mock_pm_ctrl =
            0x40 | ((pm.as_u8() & 0x03) << 4);
    }

    /// Set the mocked `PM_PROFILE` value directly (for test setup).
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_mock_pm_profile(&self, profile: PowerModeProfile) {
        self.state
            .write()
            .expect("mock lock poisoned")
            .mock_pm_profile = profile.as_u8() & 0x07;
    }

    /// Set the mocked I2S format value directly (for test setup).
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_mock_i2s_format(&self, format: I2sFormat) {
        let mut state = self.state.write().expect("mock lock poisoned");
        state.mock_reg_0x35 = (state.mock_reg_0x35 & 0xF8) | (format.as_u8() & 0x07);
    }

    /// Set the mocked audio in mode value directly (for test setup).
    ///
    /// Takes the decoded input mode and encodes it exactly like the
    /// real write path (`(mode & 0x07) << 5` into register 0x25 bits 7:5)
    /// so getters and `read_settings()` decode the same value back.
    ///
    /// # Panics
    /// Panics if the mock state lock is poisoned.
    pub fn set_mock_audio_in_mode(&self, mode: AudioInputMode) {
        self.state
            .write()
            .expect("mock lock poisoned")
            .mock_audio_in_mode = (mode.as_u8() & 0x07) << 5;
    }
}

/// Internal hardware peripheral device wrapping direct I2C bus transactions.
///
/// Generic over `embedded_hal::blocking::i2c` traits to enable testing with embedded-hal mocks.
/// Production code instantiates with `rppal::hal::I2c` (enabled by `rppal` `hal` feature).
#[expect(
    missing_debug_implementations,
    reason = "Generic over I2C which may not implement Debug"
)]
pub struct HardwareDevice<I2C> {
    i2c: I2C,
    address: AmpI2cAddress,
}

impl<I2C, E> HardwareDevice<I2C>
where
    I2C: Write<Error = E> + Read<Error = E> + WriteRead<Error = E>,
    AmpError: From<E>,
{
    pub fn new(i2c: I2C, address: AmpI2cAddress) -> Self {
        // Probe is done by caller (with_bus_and_address uses set_slave_address)
        // For embedded-hal mocks, no probe needed
        Self { i2c, address }
    }

    fn read_reg(&mut self, reg: u8) -> Result<u8, AmpError> {
        let mut buf = [0u8; 1];
        self.i2c
            .write_read(self.address.as_u8(), &[reg], &mut buf)?;
        Ok(buf[0])
    }

    fn write_reg(&mut self, reg: u8, val: u8) -> Result<(), AmpError> {
        // Plain write transaction: `write_read` would clock a dummy byte out of
        // the device via repeated-start read, which is not part of the
        // MA12070P register-write protocol.
        self.i2c.write(self.address.as_u8(), &[reg, val])?;
        Ok(())
    }

    fn write_regs(&mut self, regs: &[(u8, u8)]) -> Result<(), AmpError> {
        for (reg, val) in regs {
            self.write_reg(*reg, *val)?;
        }
        Ok(())
    }

    fn read_regs<const N: usize>(&mut self, regs: [u8; N]) -> Result<[u8; N], AmpError> {
        let mut out = [0u8; N];
        for (slot, reg) in out.iter_mut().zip(regs) {
            *slot = self.read_reg(reg)?;
        }
        Ok(out)
    }

    fn read_status(&mut self) -> Result<AmpStatus, AmpError> {
        const STATUS_REGISTERS: [u8; 6] = [
            REG_ERROR_LIVE,
            REG_ERROR_ACC,
            REG_DCU_PM_MON,
            REG_DCU_MON0,
            REG_DCU_MON1,
            REG_PM2_CONFIG,
        ];
        Ok(AmpStatus::from_raw_registers(
            self.read_regs(STATUS_REGISTERS)?,
        ))
    }

    fn clear_latched_errors(&mut self) -> Result<(), AmpError> {
        let cur = self.read_reg(REG_EH_CLEAR)?;
        // Drive clear bit low first, then high, then low to guarantee a rising edge transition
        // regardless of initial bit state.
        for val in AmpStatus::eh_clear_pulse_sequence(cur) {
            self.write_reg(REG_EH_CLEAR, val)?;
        }
        Ok(())
    }

    fn read_live_errors(&mut self) -> Result<AmpErrorFlags, AmpError> {
        let live_err = self.read_reg(REG_ERROR_LIVE)?;
        Ok(AmpErrorFlags::from_bits(live_err))
    }

    fn read_latched_errors(&mut self) -> Result<AmpErrorFlags, AmpError> {
        let acc_err = self.read_reg(REG_ERROR_ACC)?;
        Ok(AmpErrorFlags::from_bits(acc_err))
    }

    /// Reads the Phase 1.5 configuration registers as a decoded [`AmpSettings`].
    ///
    /// Public so host tests (embedded-hal mock buses) can exercise the read path,
    /// mirroring the public Phase 1.5 write methods.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    pub fn read_settings(&mut self) -> Result<AmpSettings, AmpError> {
        const SETTINGS_REGISTERS: [u8; 9] = [
            REG_PM_CTRL,
            REG_PM_PROFILE,
            REG_AUDIO_IN_MODE,
            REG_I2S_FORMAT,
            REG_AUDIO_PROC,
            REG_VOL_DB_MASTER,
            REG_VOL_LSB_MASTER,
            REG_SOFT_CLIP,
            REG_THR_DB_CH0,
        ];
        Ok(AmpSettings::from_raw_registers_extended(
            self.read_regs(SETTINGS_REGISTERS)?,
        ))
    }

    // === Write operations (Phase 1.5) ===

    /// Write master volume. The appliance raw level is an attenuation:
    /// raw 0 = full mute (−144 dB), raw 144 = 0 dB (full volume).
    ///
    /// The MA12070P VLP encodes gain as `register = 24 − dB` (datasheet
    /// Table 8-9: 0x18 = 0.00 dB, 0xA8 = −144.00 dB, boost below 0x18), so
    /// the user-scale attenuation raw maps to **`reg = 168 − raw`**
    /// (`0xA8` mutes, `0x30` = −24 dB). The fractional register 0x41 stays 0
    /// ([`PERCENT_TO_RAW`] produces integer dB steps).
    ///
    /// Requires the VLP to be enabled (`0x35` bit 3 `audio_proc_enable`,
    /// see [`Self::enable_audio_processor`]) — writes have no audible effect
    /// while the VLP is bypassed.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails or `raw > 144`.
    pub fn write_master_volume(&mut self, raw: u16) -> Result<(), AmpError> {
        if raw > MASTER_VOLUME_RAW_MAX {
            return Err(AmpError::invalid_argument("master_volume_raw", raw));
        }
        let int_reg = (VLP_NEG144_DB_REG - raw) as u8;
        self.write_reg(REG_VOL_DB_MASTER, int_reg)?;
        // RMW `0x41` bits `1:0` only so factory-reserved bits `7:2` are preserved.
        let frac_cur = self.read_reg(REG_VOL_LSB_MASTER)?;
        self.write_reg(REG_VOL_LSB_MASTER, frac_cur & !0x03)
    }

    /// Enable the VLP (Volume & Limiter Processor): RMW set `0x35` bit 3
    /// (`audio_proc_enable`). The VLP must be enabled for master/channel
    /// volume and limiter settings to reach the audio path; the original
    /// kernel driver `probe()` always set this bit.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    pub fn enable_audio_processor(&mut self) -> Result<(), AmpError> {
        let reg = self.read_reg(REG_I2S_FORMAT)?;
        self.write_reg(REG_I2S_FORMAT, reg | AUDIO_PROC_ENABLE_MASK)
    }

    /// Enable the VLP output limiter: RMW set `0x36` bit 6
    /// (`audio_proc_limiterEnable`). Reduces gain when the output approaches
    /// the programmed threshold (protects the loudspeakers from clipping).
    /// The original kernel driver enabled it with −15 dBFS thresholds.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    pub fn enable_limiter(&mut self) -> Result<(), AmpError> {
        let reg = self.read_reg(REG_AUDIO_PROC)?;
        self.write_reg(REG_AUDIO_PROC, reg | LIMITER_ENABLE_MASK)
    }

    /// Write the limiter threshold for all four channels (0x47..0x4A).
    ///
    /// `dbfs` is the limiter threshold in dBFS (0 ..= −144); the register
    /// uses the same `24 − dB` VLP mapping (driver default −15 dBFS ⇒ 0x27).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails or `dbfs` is out of range.
    pub fn write_limiter_thresholds(&mut self, dbfs: i16) -> Result<(), AmpError> {
        if !(-144..=0).contains(&dbfs) {
            return Err(AmpError::invalid_argument(
                "limiter_threshold_dbfs",
                dbfs.unsigned_abs(),
            ));
        }
        #[expect(
            clippy::cast_sign_loss,
            clippy::cast_possible_truncation,
            reason = "range-checked above: 24 - dbfs is 24..=168, fits u8"
        )]
        let reg = (24 - dbfs) as u8;
        // 0x4B holds the 0.25 dB fractional threshold bits (2 per channel,
        // reset 0x00 per `ma120x0p.h` `ma_thr_lsb_chX`). Zeroed alongside
        // the integer bytes — same pattern as `write_master_volume`
        // writing `(REG_VOL_LSB_MASTER, 0)` — so a stale fractional value
        // can never offset the programmed threshold.
        self.write_regs(&[
            (REG_THR_DB_CH0, reg),
            (REG_THR_DB_CH0 + 1, reg),
            (REG_THR_DB_CH0 + 2, reg),
            (REG_THR_DB_CH0 + 3, reg),
            (REG_THR_LSB_CH, 0),
        ])
    }

    /// RMW of serial mute register 0x36 bit 7 with verify-by-re-read.
    ///
    /// The serial bit is the only software mute the appliance relies on:
    /// `/MUTE` (GPIO15) is boot-time wiring only, the kernel-era `ma120x0p`
    /// driver never rewrote `0x36`, and live verification on the Pi
    /// (2026-11) confirmed a read-modify-write of bit 7 mutes/restores
    /// playback mid-stream and persists. The bit resets to the unmuted
    /// power-on default on an amp power cycle; the next write re-applies
    /// it. The RMW preserves limiter bit 6 and all other `0x36` bits.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails or read-back verification fails.
    pub fn write_serial_mute(&mut self, muted: bool) -> Result<(), AmpError> {
        let reg = self.read_reg(REG_AUDIO_PROC)?;
        let desired = apply_mute_bit(reg, muted);
        self.write_reg(REG_AUDIO_PROC, desired)?;
        let verify = self.read_reg(REG_AUDIO_PROC)?;
        if is_muted_bit(verify) != muted {
            return Err(AmpError::verification(REG_AUDIO_PROC, desired, verify));
        }
        Ok(())
    }

    /// RMW of `PM_CTRL` (0x00): `Dynamic` clears `manualPM` (bit 6, mask `0x40`)
    /// while preserving `PM_man` and reserved bits; `Pm1`-`Pm3` set `manualPM=1`
    /// and the `PM_man` field (mask `0x70`).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    pub fn write_power_mode_ctrl(&mut self, pm: PowerModeCtrl) -> Result<(), AmpError> {
        let reg = self.read_reg(REG_PM_CTRL)?;
        // Datasheet §8.5 (`0x00` reset `0x3D`): Dynamic clears `manualPM`
        // (bit 6, mask `0x40`) while preserving reserved bit 7, `PM_man`,
        // and bits `3:0`; PM1-PM3 set `manualPM=1` and `PM_man` (mask `0x70`).
        // Never write `manualPM=1` with `PM_man=00` — undefined on silicon.
        let desired = match pm {
            PowerModeCtrl::Dynamic => reg & !0x40,
            other => (reg & !0x70) | 0x40 | ((other.as_u8() & 0x03) << 4),
        };
        self.write_reg(REG_PM_CTRL, desired)
    }

    /// Write `PM_PROFILE` (0x1D) bits 2:0 (0-5; 5 = custom profile).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    pub fn write_power_mode_profile(&mut self, profile: PowerModeProfile) -> Result<(), AmpError> {
        let reg = self.read_reg(REG_PM_PROFILE)?;
        let desired = (reg & 0xF8) | (profile.as_u8() & 0x07);
        self.write_reg(REG_PM_PROFILE, desired)
    }

    /// RMW of I2S format register 0x35 **bits 2:0 only**.
    ///
    /// Bits 7:3 of `0x35` hold limiter attack (7:6), limiter release (5:4),
    /// and `audio_proc_enable` (bit 3, the VLP bypass mux) — clearing any of
    /// them silently bypasses volume control and misconfigures the limiter.
    /// (Phase 0 live finding: the original `0xF8` mask disabled the VLP.)
    ///
    /// Valid formats per datasheet Table 8-8: 0 (Standard I2S), 1
    /// (Left-Justified), 4 (RJ-16), 5 (RJ-18), 6 (RJ-20), 7 (RJ-24);
    /// 2 and 3 are reserved/invalid.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    pub fn write_i2s_format(&mut self, format: I2sFormat) -> Result<(), AmpError> {
        let reg = self.read_reg(REG_I2S_FORMAT)?;
        let desired = (reg & 0xF8) | (format.as_u8() & 0x07);
        self.write_reg(REG_I2S_FORMAT, desired)
    }

    /// RMW of audio input mode register 0x25 bits 7:5 (`audio_in_mode`,
    /// 0-5), plus the required `audio_in_mode_ext` gate (register 0x27
    /// bit 5) so the register value — not the fuse bank — controls the
    /// input mode.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    pub fn write_audio_in_mode(&mut self, mode: AudioInputMode) -> Result<(), AmpError> {
        let reg = self.read_reg(REG_AUDIO_IN_MODE)?;
        let desired = (reg & 0x1F) | ((mode.as_u8() & 0x07) << 5);
        self.write_reg(REG_AUDIO_IN_MODE, desired)?;
        let ext = self.read_reg(REG_AUDIO_IN_MODE_EXT)?;
        self.write_reg(REG_AUDIO_IN_MODE_EXT, ext | AUDIO_IN_MODE_EXT_MASK)
    }

    /// RMW of the limiter attack/release timing in register `0x35`
    /// (`audio_proc_attack` bits 7:6, `audio_proc_release` bits 5:4;
    /// 00 slow, 01 normal, 10 fast). The original kernel driver `probe()`
    /// selected a FAST attack (`0x80`) and SLOW release (`0x00`).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    pub fn configure_limiter_slew(
        &mut self,
        attack: LimiterSlew,
        release: LimiterSlew,
    ) -> Result<(), AmpError> {
        let reg = self.read_reg(REG_I2S_FORMAT)?;
        let desired = (reg & !(LIMITER_ATTACK_MASK | LIMITER_RELEASE_MASK))
            | (attack.encode() << 6)
            | (release.encode() << 4);
        self.write_reg(REG_I2S_FORMAT, desired)
    }

    /// RMW of soft-clipping register `0x0A` bit 7 (`lf_clamp_en`), preserving
    /// bits `6:0` (such as `ocp_latch_en`).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    pub fn write_soft_clip(&mut self, enabled: bool) -> Result<(), AmpError> {
        let reg = self.read_reg(REG_SOFT_CLIP)?;
        let desired = if enabled {
            reg | SOFT_CLIP_ENABLE_MASK
        } else {
            reg & !SOFT_CLIP_ENABLE_MASK
        };
        self.write_reg(REG_SOFT_CLIP, desired)
    }

    /// RMW of DC protection shutdown register `0x26` bit 2 (`Eh_dcShdn = 1`),
    /// preserving all other bits.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    pub fn enable_dc_shutdown(&mut self) -> Result<(), AmpError> {
        let reg = self.read_reg(REG_EH_DC_SHDN)?;
        self.write_reg(REG_EH_DC_SHDN, reg | EH_DC_SHDN_MASK)
    }
}

/// Limiter attack/release slew rate (`0x35` bits 7:6 / 5:4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LimiterSlew {
    /// Slow slew (encoding `00`).
    Slow,
    /// Normal slew (encoding `01`).
    Normal,
    /// Fast slew (encoding `10`).
    Fast,
}

impl LimiterSlew {
    /// Returns the 2-bit register encoding.
    #[must_use]
    pub const fn encode(self) -> u8 {
        match self {
            Self::Slow => 0b00,
            Self::Normal => 0b01,
            Self::Fast => 0b10,
        }
    }

    /// Decodes a 2-bit register field (`00` Slow, `01` Normal, `10` Fast).
    #[must_use]
    pub const fn decode(bits: u8) -> Self {
        match bits & 0x03 {
            0b01 => Self::Normal,
            0b10 => Self::Fast,
            _ => Self::Slow,
        }
    }

    /// Returns the canonical lowercase label (`"slow"`, `"normal"`, `"fast"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Slow => "slow",
            Self::Normal => "normal",
            Self::Fast => "fast",
        }
    }

    /// Returns the canonical human-readable UI/diagnostics label (`"Slow"`, `"Normal"`, `"Fast"`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Slow => "Slow",
            Self::Normal => "Normal",
            Self::Fast => "Fast",
        }
    }

    /// Parses a slew rate from a case-insensitive label.
    ///
    /// # Errors
    /// Returns a descriptive error string for unrecognized labels.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "slow" => Ok(Self::Slow),
            "normal" => Ok(Self::Normal),
            "fast" => Ok(Self::Fast),
            _ => Err(format!(
                "invalid limiter slew '{raw}': expected 'slow', 'normal', or 'fast'"
            )),
        }
    }
}

impl Display for LimiterSlew {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `rppal::i2c::I2c` wrapper whose `embedded_hal` `WriteRead` uses
/// `I2c::write_read` (`ioctl(I2C_RDWR)` atomic Repeated START) instead of
/// `rppal`'s default `embedded_hal` impl, which splits `write_read` into a
/// separate `write()` + `STOP` and `read()` + `STOP`.
struct RppalAtomicI2c {
    i2c: I2c,
    address: u16,
}

impl RppalAtomicI2c {
    fn new(i2c: I2c, address: AmpI2cAddress) -> Self {
        Self {
            i2c,
            address: address.as_u16(),
        }
    }

    fn ensure_address(&mut self, address: u8) -> Result<(), rppal::i2c::Error> {
        let addr = u16::from(address);
        if self.address != addr {
            self.i2c.set_slave_address(addr)?;
            self.address = addr;
        }
        Ok(())
    }
}

impl Write for RppalAtomicI2c {
    type Error = rppal::i2c::Error;

    fn write(&mut self, address: u8, bytes: &[u8]) -> Result<(), Self::Error> {
        self.ensure_address(address)?;
        self.i2c.write(bytes)?;
        Ok(())
    }
}

impl Read for RppalAtomicI2c {
    type Error = rppal::i2c::Error;

    fn read(&mut self, address: u8, buffer: &mut [u8]) -> Result<(), Self::Error> {
        self.ensure_address(address)?;
        self.i2c.read(buffer)?;
        Ok(())
    }
}

impl WriteRead for RppalAtomicI2c {
    type Error = rppal::i2c::Error;

    fn write_read(
        &mut self,
        address: u8,
        bytes: &[u8],
        buffer: &mut [u8],
    ) -> Result<(), Self::Error> {
        self.ensure_address(address)?;
        self.i2c.write_read(bytes, buffer)
    }
}

/// Internal I2C / mock backend dispatch for [`AmpDevice`].
enum Backend {
    Hardware {
        device: Mutex<HardwareDevice<RppalAtomicI2c>>,
        bus: u8,
        address: AmpI2cAddress,
    },
    Mock(AmpDeviceMock),
}

impl fmt::Debug for Backend {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hardware { bus, address, .. } => f
                .debug_struct("Hardware")
                .field("bus", bus)
                .field("address", address)
                .finish_non_exhaustive(),
            Self::Mock(mock) => f.debug_tuple("Mock").field(mock).finish(),
        }
    }
}

/// Cheaply cloneable abstraction for the MA12070P amplifier.
///
/// # Examples
/// ```
/// use speaker_hardware::AmpDevice;
///
/// let (amp, mock) = AmpDevice::new_mocked();
/// let status = amp.read_status()?;
/// assert!(status.live_errors.is_clear());
/// # Ok::<(), speaker_hardware::AmpError>(())
/// ```
#[derive(Clone, Debug)]
pub struct AmpDevice {
    inner: Arc<Backend>,
}

impl AmpDevice {
    /// Creates a new [`AmpDevice`] using the default Raspberry Pi I2C-1 bus and address `0x20`.
    ///
    /// # Errors
    /// Returns [`AmpError`] if the I2C device cannot be opened or initialized.
    pub fn new() -> Result<Self, AmpError> {
        Self::with_bus_and_address(MA12070P_DEFAULT_I2C_BUS, AmpI2cAddress::default())
    }

    /// Creates a new [`AmpDevice`] with a specific I2C bus and 7-bit slave address.
    ///
    /// # Errors
    /// Returns [`AmpError`] if `bus` is not [`MA12070P_DEFAULT_I2C_BUS`] (`1`) or if the I2C bus cannot be opened.
    pub fn with_bus_and_address(bus: u8, address: AmpI2cAddress) -> Result<Self, AmpError> {
        validate_rpi3_bus(bus)?;
        let mut i2c = I2c::with_bus(bus)?;
        i2c.set_slave_address(address.as_u16())?;
        let device = HardwareDevice::new(RppalAtomicI2c::new(i2c, address), address);
        Ok(Self {
            inner: Arc::new(Backend::Hardware {
                device: Mutex::new(device),
                bus,
                address,
            }),
        })
    }

    /// Creates a mocked [`AmpDevice`] and returns its companion [`AmpDeviceMock`].
    #[must_use]
    pub fn new_mocked() -> (Self, AmpDeviceMock) {
        let mock = AmpDeviceMock::new();
        let amp = Self {
            inner: Arc::new(Backend::Mock(mock.clone())),
        };
        (amp, mock)
    }

    /// Returns the active I2C bus number.
    #[must_use]
    pub fn i2c_bus(&self) -> u8 {
        match self.inner.as_ref() {
            Backend::Hardware { bus, .. } => *bus,
            Backend::Mock(_) => MA12070P_DEFAULT_I2C_BUS,
        }
    }

    /// Returns the active I2C 7-bit slave address.
    #[must_use]
    pub fn i2c_address(&self) -> AmpI2cAddress {
        match self.inner.as_ref() {
            Backend::Hardware { address, .. } => *address,
            Backend::Mock(_) => AmpI2cAddress::default(),
        }
    }

    /// Returns hardware and GPIO pinout metadata for this amplifier.
    #[must_use]
    pub fn hardware_info(&self) -> AmpHardwareInfo {
        AmpHardwareInfo::new_rpi3_unchecked(self.i2c_bus(), self.i2c_address())
    }

    /// Reads full register status from the amplifier.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn read_status(&self) -> Result<AmpStatus, AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .read_status(),
            Backend::Mock(mock) => mock.read_status(),
        }
    }

    /// Reads the Phase 1.5 configuration values (volume, mute, power mode, I2S format, gain).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn read_settings(&self) -> Result<AmpSettings, AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .read_settings(),
            Backend::Mock(mock) => mock.read_settings(),
        }
    }

    /// Clears historical latched error logs in register 0x2D.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn clear_latched_errors(&self) -> Result<(), AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .clear_latched_errors(),
            Backend::Mock(mock) => mock.clear_latched_errors(),
        }
    }

    /// Reads live real-time error flags from register 0x7C.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn read_live_errors(&self) -> Result<AmpErrorFlags, AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .read_live_errors(),
            Backend::Mock(mock) => mock.read_live_errors(),
        }
    }

    /// Reads latched historical error flags from register 0x6D.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn read_latched_errors(&self) -> Result<AmpErrorFlags, AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .read_latched_errors(),
            Backend::Mock(mock) => mock.read_latched_errors(),
        }
    }

    /// Asynchronously reads full status from the amplifier without blocking the async runtime.
    ///
    /// # Errors
    /// Returns [`AmpError`] if reading fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn read_status_async(&self) -> Result<AmpStatus, AmpError> {
        let this = self.clone();
        run_blocking("MA12070P status read", move || this.read_status()).await
    }

    /// Asynchronously reads the Phase 1.5 configuration values without blocking the async runtime.
    ///
    /// # Errors
    /// Returns [`AmpError`] if reading fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn read_settings_async(&self) -> Result<AmpSettings, AmpError> {
        let this = self.clone();
        run_blocking("MA12070P settings read", move || this.read_settings()).await
    }

    /// Asynchronously clears historical latched error logs without blocking the async runtime.
    ///
    /// # Errors
    /// Returns [`AmpError`] if clearing fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn clear_latched_errors_async(&self) -> Result<(), AmpError> {
        let this = self.clone();
        run_blocking("MA12070P clear latches", move || {
            this.clear_latched_errors()
        })
        .await
    }

    /// Asynchronously reads live real-time error flags without blocking the async runtime.
    ///
    /// # Errors
    /// Returns [`AmpError`] if reading fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn read_live_errors_async(&self) -> Result<AmpErrorFlags, AmpError> {
        let this = self.clone();
        run_blocking("MA12070P live errors read", move || this.read_live_errors()).await
    }

    /// Asynchronously reads latched historical error flags without blocking the async runtime.
    ///
    /// # Errors
    /// Returns [`AmpError`] if reading fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn read_latched_errors_async(&self) -> Result<AmpErrorFlags, AmpError> {
        let this = self.clone();
        run_blocking("MA12070P latched errors read", move || {
            this.read_latched_errors()
        })
        .await
    }

    // === Write operations (Phase 1.5) ===

    /// Write master volume (0x40 integer dB, 0x41 fractional 0.25 dB).
    /// Raw attenuation: `dB = raw − 144` (0 = −144 dB mute, 144 = 0 dB).
    /// Caller maps percent→raw via [`PERCENT_TO_RAW`].
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails or `raw > 144`.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn write_master_volume(&self, raw: u16) -> Result<(), AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .write_master_volume(raw),
            Backend::Mock(mock) => mock.write_master_volume(raw),
        }
    }

    /// Write serial mute (0x36 bit 7) with verify-by-re-read.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails or verification mismatches.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn write_serial_mute(&self, muted: bool) -> Result<(), AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .write_serial_mute(muted),
            Backend::Mock(mock) => mock.write_serial_mute(muted),
        }
    }

    /// Write `PM_CTRL` (0x00): `Dynamic` clears `manualPM`/`PM_man`;
    /// `Pm1`-`Pm3` set `manualPM=1` and the field.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn write_power_mode_ctrl(&self, pm: PowerModeCtrl) -> Result<(), AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .write_power_mode_ctrl(pm),
            Backend::Mock(mock) => mock.write_power_mode_ctrl(pm),
        }
    }

    /// Write `PM_PROFILE` (0x1D) bits 2:0 (0-4 = PMP0-PMP4 presets, 5 = custom).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn write_power_mode_profile(&self, profile: PowerModeProfile) -> Result<(), AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .write_power_mode_profile(profile),
            Backend::Mock(mock) => mock.write_power_mode_profile(profile),
        }
    }

    /// Write I2S format (0x35) bits 2:0.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn write_i2s_format(&self, format: I2sFormat) -> Result<(), AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .write_i2s_format(format),
            Backend::Mock(mock) => mock.write_i2s_format(format),
        }
    }

    /// Write audio input mode (0x25) bits 7:5 (0..=5; 0 = 20 dB input gain).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn write_audio_in_mode(&self, mode: AudioInputMode) -> Result<(), AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .write_audio_in_mode(mode),
            Backend::Mock(mock) => mock.write_audio_in_mode(mode),
        }
    }

    /// RMW of the limiter attack/release slew in register `0x35` (see
    /// [`HardwareDevice::configure_limiter_slew`]).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn configure_limiter_slew(
        &self,
        attack: LimiterSlew,
        release: LimiterSlew,
    ) -> Result<(), AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .configure_limiter_slew(attack, release),
            Backend::Mock(mock) => mock.configure_limiter_slew(attack, release),
        }
    }

    // === Async write wrappers ===

    /// Asynchronously write master volume without blocking the async runtime.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn write_master_volume_async(&self, raw: u16) -> Result<(), AmpError> {
        let this = self.clone();
        run_blocking("MA12070P write master volume", move || {
            this.write_master_volume(raw)
        })
        .await
    }

    /// Asynchronously write serial mute without blocking the async runtime.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails or verification mismatches.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn write_serial_mute_async(&self, muted: bool) -> Result<(), AmpError> {
        let this = self.clone();
        run_blocking("MA12070P write serial mute", move || {
            this.write_serial_mute(muted)
        })
        .await
    }

    /// Asynchronously write `PM_CTRL` without blocking the async runtime.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn write_power_mode_ctrl_async(&self, pm: PowerModeCtrl) -> Result<(), AmpError> {
        let this = self.clone();
        run_blocking("MA12070P write PM_CTRL", move || {
            this.write_power_mode_ctrl(pm)
        })
        .await
    }

    /// Asynchronously write `PM_PROFILE` without blocking the async runtime.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn write_power_mode_profile_async(
        &self,
        profile: PowerModeProfile,
    ) -> Result<(), AmpError> {
        let this = self.clone();
        run_blocking("MA12070P write PM_PROFILE", move || {
            this.write_power_mode_profile(profile)
        })
        .await
    }

    /// Asynchronously write I2S format without blocking the async runtime.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn write_i2s_format_async(&self, format: I2sFormat) -> Result<(), AmpError> {
        let this = self.clone();
        run_blocking("MA12070P write I2S format", move || {
            this.write_i2s_format(format)
        })
        .await
    }

    /// Asynchronously write audio in mode without blocking the async runtime.
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn write_audio_in_mode_async(&self, mode: AudioInputMode) -> Result<(), AmpError> {
        let this = self.clone();
        run_blocking("MA12070P write audio in mode", move || {
            this.write_audio_in_mode(mode)
        })
        .await
    }

    /// Asynchronously configure the limiter attack/release slew (0x35).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn configure_limiter_slew_async(
        &self,
        attack: LimiterSlew,
        release: LimiterSlew,
    ) -> Result<(), AmpError> {
        let this = self.clone();
        run_blocking("MA12070P configure limiter slew", move || {
            this.configure_limiter_slew(attack, release)
        })
        .await
    }

    /// Asynchronously enable the VLP (`0x35` bit 3 `audio_proc_enable`).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn enable_audio_processor_async(&self) -> Result<(), AmpError> {
        let this = self.clone();
        run_blocking("MA12070P enable audio processor", move || {
            this.enable_audio_processor()
        })
        .await
    }

    /// Asynchronously enable the VLP output limiter (`0x36` bit 6).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn enable_limiter_async(&self) -> Result<(), AmpError> {
        let this = self.clone();
        run_blocking("MA12070P enable limiter", move || this.enable_limiter()).await
    }

    /// Asynchronously write limiter thresholds (all four channels).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails or `dbfs` is out of range.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn write_limiter_thresholds_async(&self, dbfs: i16) -> Result<(), AmpError> {
        let this = self.clone();
        run_blocking("MA12070P write limiter thresholds", move || {
            this.write_limiter_thresholds(dbfs)
        })
        .await
    }

    /// Enable the VLP (`0x35` bit 3 `audio_proc_enable`).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn enable_audio_processor(&self) -> Result<(), AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .enable_audio_processor(),
            Backend::Mock(mock) => mock.enable_audio_processor(),
        }
    }

    /// Enable the VLP output limiter (`0x36` bit 6).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn enable_limiter(&self) -> Result<(), AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .enable_limiter(),
            Backend::Mock(mock) => mock.enable_limiter(),
        }
    }

    /// Write limiter thresholds (all four channels).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails or `dbfs` is out of range.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn write_limiter_thresholds(&self, dbfs: i16) -> Result<(), AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .write_limiter_thresholds(dbfs),
            Backend::Mock(mock) => mock.write_limiter_thresholds(dbfs),
        }
    }

    /// RMW soft-clipping register `0x0A` bit 7 (`lf_clamp_en`).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn write_soft_clip(&self, enabled: bool) -> Result<(), AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .write_soft_clip(enabled),
            Backend::Mock(mock) => mock.write_soft_clip(enabled),
        }
    }

    /// Asynchronously write soft-clipping register `0x0A` bit 7 (`lf_clamp_en`).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn write_soft_clip_async(&self, enabled: bool) -> Result<(), AmpError> {
        let this = self.clone();
        run_blocking("MA12070P write soft clip", move || {
            this.write_soft_clip(enabled)
        })
        .await
    }

    /// RMW DC protection shutdown register `0x26` bit 2 (`Eh_dcShdn = 1`).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if an internal mutex lock is poisoned.
    pub fn enable_dc_shutdown(&self) -> Result<(), AmpError> {
        match self.inner.as_ref() {
            Backend::Hardware { device, .. } => device
                .lock()
                .expect("hardware device lock poisoned")
                .enable_dc_shutdown(),
            Backend::Mock(mock) => mock.enable_dc_shutdown(),
        }
    }

    /// Asynchronously enable DC protection shutdown (`0x26` bit 2 `Eh_dcShdn = 1`).
    ///
    /// # Errors
    /// Returns [`AmpError`] if communication fails.
    ///
    /// # Panics
    /// Panics if the underlying blocking task panics.
    pub async fn enable_dc_shutdown_async(&self) -> Result<(), AmpError> {
        let this = self.clone();
        run_blocking("MA12070P enable DC shutdown", move || {
            this.enable_dc_shutdown()
        })
        .await
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<AmpDevice>();
    assert_send_sync::<AmpDeviceMock>();
};

/// Test utilities for integration tests and unit tests.
pub mod test_helpers {
    use super::AmpError;

    /// Creates an `AmpError::invalid_address` error for testing.
    #[must_use]
    pub fn make_invalid_address_error(address: u8) -> AmpError {
        AmpError::invalid_address(address)
    }

    /// Creates an `AmpError::unsupported_bus` error for testing.
    #[must_use]
    pub fn make_unsupported_bus_error(bus: u8) -> AmpError {
        AmpError::unsupported_bus(bus)
    }

    /// Creates an `AmpError::cancelled` error for testing.
    #[must_use]
    pub fn make_cancelled_error(task: &str) -> AmpError {
        AmpError::cancelled(task)
    }

    /// Creates an `AmpError::mock_fault` error for testing.
    #[must_use]
    pub fn make_mock_fault_error(detail: &str) -> AmpError {
        AmpError::mock_fault(detail)
    }

    /// Re-export `HardwareDevice` for embedded-hal mock bus testing.
    pub use super::HardwareDevice;
}

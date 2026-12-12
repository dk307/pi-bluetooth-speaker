//! Perceptual ERB spectrum binning, pink-noise tilt, and frame-rate-independent ballistics.

use std::sync::Arc;
use std::time::Duration;

use crate::config::{AgcMode, RadialStyle, RadialVizConfig, SymmetryMode};

/// Number of perceptual ERB spectrum bands rendered in the spectrum visualizer.
pub const ERB_BAND_COUNT: usize = 24;

/// Lower frequency bound of the spectrum display in Hz.
pub const SPECTRUM_MIN_HZ: f64 = 30.0;

/// Upper frequency bound of the spectrum display in Hz.
pub const SPECTRUM_MAX_HZ: f64 = 18_000.0;

/// Minimum dBFS floor mapped to `0.0` normalized height.
pub const DISPLAY_MIN_DBFS: f32 = -60.0;

/// Maximum dBFS ceiling mapped to `1.0` normalized height.
pub const DISPLAY_MAX_DBFS: f32 = 0.0;

/// Fast spectrum attack time constant (`15 ms` per spec §3.1).
const SPECTRUM_ATTACK_TAU_SECS: f32 = 0.015;

/// Fluid spectrum decay time constant (`180 ms` per spec §3.1).
const SPECTRUM_DECAY_TAU_SECS: f32 = 0.180;

/// Peak-hold latch duration (`500 ms` per spec §3.1: 450–600 ms).
const PEAK_HOLD_DURATION: Duration = Duration::from_millis(500);

/// Linear dB-space peak-cap decay rate in normalized `0.0..=1.0` units per second
/// (`0.50 / s` = `30 dB/s` over the 60 dB display range).
const PEAK_DECAY_PER_SEC: f32 = 0.50;

/// Converts frequency in Hz to the Glasberg–Moore ERB-rate scale:
/// `ERB(f) = 21.4 * log10(0.00437 * f + 1)`.
#[must_use]
pub fn hz_to_erb(freq_hz: f64) -> f64 {
    21.4 * (0.00437 * freq_hz.max(0.0) + 1.0).log10()
}

/// Converts a Glasberg–Moore ERB-rate value back to frequency in Hz.
#[must_use]
pub fn erb_to_hz(erb: f64) -> f64 {
    (10.0_f64.powf(erb / 21.4) - 1.0) / 0.00437
}

/// Maps a dBFS value onto `0.0..=1.0` over `[DISPLAY_MIN_DBFS, DISPLAY_MAX_DBFS]`.
#[must_use]
pub fn normalize_dbfs(dbfs: f32) -> f32 {
    if !dbfs.is_finite() {
        return 0.0;
    }
    ((dbfs - DISPLAY_MIN_DBFS) / (DISPLAY_MAX_DBFS - DISPLAY_MIN_DBFS)).clamp(0.0, 1.0)
}

/// Computes frame-rate-independent exponential smoothing coefficient `1 - e^(-dt / tau)`.
#[must_use]
pub fn smoothing_coeff(dt: Duration, tau_secs: f32) -> f32 {
    if tau_secs <= 0.0 {
        return 1.0;
    }
    let dt_secs = dt.as_secs_f32().max(0.0);
    if dt_secs == 0.0 {
        return 0.0;
    }
    (1.0 - (-dt_secs / tau_secs).exp()).clamp(0.0, 1.0)
}

/// Maps `CamillaDSP`'s log-spaced spectrum bins into [`ERB_BAND_COUNT`] perceptual bands
/// with configurable pink/musical tilt (referenced to 1 kHz) applied per bin.
#[derive(Debug, Clone)]
pub struct ErbBandMapper {
    band_edges_hz: [f64; ERB_BAND_COUNT + 1],
    cached_freqs: Arc<[f32]>,
    cached_tilt_db_per_oct: f32,
    bin_tilts_db: Vec<f32>,
    bin_ranges: [(usize, usize); ERB_BAND_COUNT],
}

impl Default for ErbBandMapper {
    fn default() -> Self {
        Self::new()
    }
}

impl ErbBandMapper {
    /// Creates a new 24-band Glasberg–Moore ERB mapper spanning `30 Hz .. 18 kHz`.
    #[must_use]
    pub fn new() -> Self {
        let erb_min = hz_to_erb(SPECTRUM_MIN_HZ);
        let erb_max = hz_to_erb(SPECTRUM_MAX_HZ);
        let mut band_edges_hz = [0.0_f64; ERB_BAND_COUNT + 1];
        for (i, edge) in band_edges_hz.iter_mut().enumerate() {
            let frac = i as f64 / ERB_BAND_COUNT as f64;
            *edge = erb_to_hz(erb_min + frac * (erb_max - erb_min));
        }

        Self {
            band_edges_hz,
            cached_freqs: Arc::from([]),
            cached_tilt_db_per_oct: f32::NAN,
            bin_tilts_db: Vec::new(),
            bin_ranges: [(0, 0); ERB_BAND_COUNT],
        }
    }

    /// Returns the 24 band center frequencies in Hz.
    #[must_use]
    pub fn center_frequencies_hz(&self) -> [f64; ERB_BAND_COUNT] {
        let mut centers = [0.0_f64; ERB_BAND_COUNT];
        for (i, center) in centers.iter_mut().enumerate() {
            *center = (self.band_edges_hz[i] * self.band_edges_hz[i + 1]).sqrt();
        }
        centers
    }

    /// Maps an incoming `CamillaDSP` spectrum frame into 24 normalized `0.0..=1.0` band targets
    /// using legacy `+3.0 dB/oct` max-pooling and fixed `-60..0 dBFS` scaling (used by `LinearSpectrum`).
    ///
    /// Recomputes the bin-to-band lookup table and per-bin tilt only when `frequencies`
    /// or tilt changes. Returns all zeros when empty.
    pub fn map_to_bands(
        &mut self,
        frequencies: &Arc<[f32]>,
        magnitudes: &[f32],
    ) -> [f32; ERB_BAND_COUNT] {
        if frequencies.is_empty() || magnitudes.is_empty() {
            return [0.0; ERB_BAND_COUNT];
        }
        self.ensure_lut(frequencies, 3.0);

        let mut out = [0.0_f32; ERB_BAND_COUNT];
        let count = magnitudes.len().min(self.bin_tilts_db.len());
        for (band_idx, &(start, end)) in self.bin_ranges.iter().enumerate() {
            if start >= end || start >= count {
                continue;
            }
            let clamped_end = end.min(count);
            let mut peak_tilted_db = f32::NEG_INFINITY;
            for (mag, tilt) in magnitudes[start..clamped_end]
                .iter()
                .zip(&self.bin_tilts_db[start..clamped_end])
            {
                if mag.is_finite() {
                    let tilted = *mag + *tilt;
                    if tilted > peak_tilted_db {
                        peak_tilted_db = tilted;
                    }
                }
            }
            if peak_tilted_db.is_finite() {
                out[band_idx] = normalize_dbfs(peak_tilted_db);
            }
        }
        out
    }

    /// Maps an incoming `CamillaDSP` spectrum frame into 24 tilted dBFS band levels using
    /// hybrid **65% RMS + 35% Peak** pooling to eliminate uneven ERB bin-count bass bias
    /// while preserving narrowband tonal punch.
    ///
    /// Returns [`f32::NEG_INFINITY`] for empty or non-finite bands.
    pub fn map_to_bands_db(
        &mut self,
        frequencies: &Arc<[f32]>,
        magnitudes: &[f32],
        tilt_db_per_oct: f32,
    ) -> [f32; ERB_BAND_COUNT] {
        let mut out = [f32::NEG_INFINITY; ERB_BAND_COUNT];
        if frequencies.is_empty() || magnitudes.is_empty() {
            return out;
        }
        let tilt = if tilt_db_per_oct.is_finite() {
            tilt_db_per_oct.clamp(0.0, 6.0)
        } else {
            4.25
        };
        self.ensure_lut(frequencies, tilt);

        let count = magnitudes.len().min(self.bin_tilts_db.len());
        for (band_idx, &(start, end)) in self.bin_ranges.iter().enumerate() {
            if start >= end || start >= count {
                continue;
            }
            let clamped_end = end.min(count);
            let mut peak_db = f32::NEG_INFINITY;
            let mut power_sum = 0.0_f64;
            let mut valid_bins = 0_u32;
            for (mag, bin_tilt) in magnitudes[start..clamped_end]
                .iter()
                .zip(&self.bin_tilts_db[start..clamped_end])
            {
                if mag.is_finite() {
                    let tilted = *mag + *bin_tilt;
                    if tilted > peak_db {
                        peak_db = tilted;
                    }
                    // Linear power sum (10^(dB / 10)), clamped to avoid subnormal underflow.
                    let clamped_db = f64::from(tilted.max(-140.0));
                    power_sum += 10.0_f64.powf(clamped_db / 10.0);
                    valid_bins += 1;
                }
            }
            if valid_bins > 0 && peak_db.is_finite() {
                let mean_power = (power_sum / f64::from(valid_bins)).max(1e-14);
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "10*log10(mean_power) is bounded to roughly -140..+40 dB"
                )]
                let rms_db = (10.0 * mean_power.log10()) as f32;
                out[band_idx] = 0.65 * rms_db + 0.35 * peak_db;
            }
        }
        out
    }

    fn ensure_lut(&mut self, frequencies: &Arc<[f32]>, tilt_db_per_oct: f32) {
        let tilt_changed = (self.cached_tilt_db_per_oct - tilt_db_per_oct).abs() > 1e-4
            || !self.cached_tilt_db_per_oct.is_finite();
        let freqs_changed = !Arc::ptr_eq(&self.cached_freqs, frequencies)
            && self.cached_freqs.as_ref() != frequencies.as_ref();
        if freqs_changed || tilt_changed {
            self.rebuild_lut(frequencies, tilt_db_per_oct);
        }
    }

    fn rebuild_lut(&mut self, frequencies: &Arc<[f32]>, tilt_db_per_oct: f32) {
        self.cached_freqs = Arc::clone(frequencies);
        self.cached_tilt_db_per_oct = tilt_db_per_oct;
        let freqs = frequencies.as_ref();
        self.bin_tilts_db = freqs
            .iter()
            .map(|&f| {
                if f.is_finite() && f > 0.0 {
                    tilt_db_per_oct * (f / 1000.0).log2()
                } else {
                    0.0
                }
            })
            .collect();
        for (band_idx, range) in self.bin_ranges.iter_mut().enumerate() {
            let lo = self.band_edges_hz[band_idx] as f32;
            let hi = self.band_edges_hz[band_idx + 1] as f32;
            let start = freqs.partition_point(|&f| f < lo);
            let mut end = freqs.partition_point(|&f| f < hi);
            // Guarantee every band maps at least the nearest bin if the grid is sparse.
            if start == end && !freqs.is_empty() {
                let nearest = start.min(freqs.len() - 1);
                *range = (nearest, nearest + 1);
            } else {
                if band_idx + 1 == ERB_BAND_COUNT {
                    end = freqs.len();
                }
                *range = (start, end);
            }
        }
    }
}

/// Frame-rate-independent ballistics & peak-hold processor for 24 spectrum bands.
#[derive(Debug, Clone)]
pub struct SpectrumBallistics {
    bars: [f32; ERB_BAND_COUNT],
    peaks: [f32; ERB_BAND_COUNT],
    peak_hold_remaining: [Duration; ERB_BAND_COUNT],
}

impl Default for SpectrumBallistics {
    fn default() -> Self {
        Self::new()
    }
}

impl SpectrumBallistics {
    /// Creates a zero-initialized ballistics processor.
    #[must_use]
    pub fn new() -> Self {
        Self {
            bars: [0.0; ERB_BAND_COUNT],
            peaks: [0.0; ERB_BAND_COUNT],
            peak_hold_remaining: [Duration::ZERO; ERB_BAND_COUNT],
        }
    }

    /// Resets all bars and peak caps to zero.
    pub fn reset(&mut self) {
        self.bars = [0.0; ERB_BAND_COUNT];
        self.peaks = [0.0; ERB_BAND_COUNT];
        self.peak_hold_remaining = [Duration::ZERO; ERB_BAND_COUNT];
    }

    /// Advances bars and peak-hold caps by `dt` toward `targets`, returning `(bars, peaks)`.
    pub fn step(
        &mut self,
        targets: &[f32; ERB_BAND_COUNT],
        dt: Duration,
    ) -> ([f32; ERB_BAND_COUNT], [f32; ERB_BAND_COUNT]) {
        let attack_alpha = smoothing_coeff(dt, SPECTRUM_ATTACK_TAU_SECS);
        let decay_alpha = smoothing_coeff(dt, SPECTRUM_DECAY_TAU_SECS);

        for (i, &raw_target) in targets.iter().enumerate().take(ERB_BAND_COUNT) {
            let target = if raw_target.is_finite() {
                raw_target.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let current = self.bars[i];
            let alpha = if target >= current {
                attack_alpha
            } else {
                decay_alpha
            };
            let next_bar = (current + alpha * (target - current)).clamp(0.0, 1.0);
            self.bars[i] = next_bar;

            if next_bar >= self.peaks[i] {
                self.peaks[i] = next_bar;
                self.peak_hold_remaining[i] = PEAK_HOLD_DURATION;
            } else if let Some(rem) = self.peak_hold_remaining[i].checked_sub(dt)
                && !rem.is_zero()
            {
                self.peak_hold_remaining[i] = rem;
            } else {
                let excess_dt = dt.saturating_sub(self.peak_hold_remaining[i]);
                self.peak_hold_remaining[i] = Duration::ZERO;
                let peak_drop = PEAK_DECAY_PER_SEC * excess_dt.as_secs_f32().max(0.0);
                self.peaks[i] = (self.peaks[i] - peak_drop).max(next_bar);
            }
        }

        (self.bars, self.peaks)
    }
}

/// Squelch-gated dual-envelope Automatic Gain Control (AGC) operating natively in dBFS.
#[derive(Debug, Clone)]
pub struct AdaptiveWindowAgc {
    ceil_db: f32,
    floor_db: f32,
}

impl Default for AdaptiveWindowAgc {
    fn default() -> Self {
        Self::new()
    }
}

impl AdaptiveWindowAgc {
    const NOMINAL_CEIL_DB: f32 = -18.0;
    const NOMINAL_FLOOR_DB: f32 = -54.0;
    const CEIL_ATTACK_TAU_SECS: f32 = 0.12;
    const FLOOR_TAU_SECS: f32 = 1.5;
    const SILENCE_RELAX_TAU_SECS: f32 = 4.0;
    const SOFT_KNEE: f32 = 0.82;
    const CONTRAST_GAMMA: f32 = 1.15;

    /// Creates a new AGC initialized to nominal playback bounds (`-54 .. -18 dBFS`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ceil_db: Self::NOMINAL_CEIL_DB,
            floor_db: Self::NOMINAL_FLOOR_DB,
        }
    }

    /// Resets envelopes back to nominal playback bounds.
    pub const fn reset(&mut self) {
        self.ceil_db = Self::NOMINAL_CEIL_DB;
        self.floor_db = Self::NOMINAL_FLOOR_DB;
    }

    /// Normalizes a 24-band tilted dBFS frame into `0.0..=1.0` targets.
    ///
    /// Returns `(targets, is_silent)` where `is_silent` is `true` when the frame's
    /// 90th-percentile level falls at or below `silence_gate_db`.
    pub fn process(
        &mut self,
        bands_db: &[f32; ERB_BAND_COUNT],
        dt: Duration,
        mode: AgcMode,
        silence_gate_db: f32,
    ) -> ([f32; ERB_BAND_COUNT], bool) {
        let gate = if silence_gate_db.is_finite() {
            silence_gate_db.clamp(-80.0, -45.0)
        } else {
            -66.0
        };

        let mut sorted = [-120.0_f32; ERB_BAND_COUNT];
        for (dst, &db) in sorted.iter_mut().zip(bands_db.iter()) {
            *dst = if db.is_finite() { db } else { -120.0 };
        }
        sorted.sort_by(f32::total_cmp);

        // 20th percentile (index 4 of 0..23) and 90th percentile (index 21 of 0..23).
        let frame_lo = sorted[4];
        let frame_hi = sorted[21];
        let is_silent = frame_hi <= gate;

        if mode == AgcMode::Off {
            let mut out = [0.0_f32; ERB_BAND_COUNT];
            if !is_silent {
                for (dst, &db) in out.iter_mut().zip(bands_db.iter()) {
                    *dst = normalize_dbfs(db);
                }
            }
            return (out, is_silent);
        }

        if is_silent {
            let relax_alpha = smoothing_coeff(dt, Self::SILENCE_RELAX_TAU_SECS);
            self.ceil_db += relax_alpha * (Self::NOMINAL_CEIL_DB - self.ceil_db);
            return ([0.0; ERB_BAND_COUNT], true);
        }

        let (release_tau, min_span, max_span) = match mode {
            AgcMode::Normal => (2.2_f32, 26.0_f32, 44.0_f32),
            AgcMode::Vivid => (1.2_f32, 20.0_f32, 32.0_f32),
            AgcMode::Lazy => (5.0_f32, 32.0_f32, 48.0_f32),
            AgcMode::Off => unreachable!("AgcMode::Off returned early above"),
        };

        let target_ceil = (frame_hi + 2.0).clamp(-35.0, 0.0);
        let ceil_tau = if target_ceil >= self.ceil_db {
            Self::CEIL_ATTACK_TAU_SECS
        } else {
            release_tau
        };
        let ceil_alpha = smoothing_coeff(dt, ceil_tau);
        self.ceil_db += ceil_alpha * (target_ceil - self.ceil_db);

        let target_floor = (frame_lo - 4.0).max(gate);
        let floor_alpha = smoothing_coeff(dt, Self::FLOOR_TAU_SECS);
        self.floor_db += floor_alpha * (target_floor - self.floor_db);

        let span = (self.ceil_db - self.floor_db).clamp(min_span, max_span);
        let effective_floor = (self.ceil_db - span).max(gate);
        let effective_span = (self.ceil_db - effective_floor).max(6.0);

        let mut out = [0.0_f32; ERB_BAND_COUNT];
        for (dst, &db) in out.iter_mut().zip(bands_db.iter()) {
            if !db.is_finite() {
                continue;
            }
            let raw = ((db - effective_floor) / effective_span).clamp(0.0, 1.25);
            let soft = if raw <= Self::SOFT_KNEE {
                raw
            } else {
                let headroom = 1.0 - Self::SOFT_KNEE;
                Self::SOFT_KNEE + headroom * ((raw - Self::SOFT_KNEE) / headroom).tanh()
            };
            *dst = soft.clamp(0.0, 1.0).powf(Self::CONTRAST_GAMMA);
        }

        (out, false)
    }
}

/// Inter-band spatial smoothing kernel for [`OrganicBallistics`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpatialSmoothingKind {
    /// 5-tap Gaussian blur (`[0.06, 0.24, 0.40, 0.24, 0.06]`) for continuous waves & aurora.
    Gaussian,
    /// Monstercat envelope (`1 / 1.5^|i-j|`) preserving 100% of peak heights for pillars & bars.
    Monstercat,
}

/// Shared physics parameters for [`OrganicBallistics::step_with_params`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BallisticsParams {
    /// Motion reactivity (`0.0..=1.0`).
    pub reactivity: f32,
    /// Inter-band spatial smoothing blend (`0.0..=1.0`).
    pub smoothness: f32,
    /// Enable calm `0.25 Hz` idle-breathing envelope when silent.
    pub idle_breath: bool,
    /// Spatial smoothing kernel.
    pub smoothing_kind: SpatialSmoothingKind,
    /// Wrap smoothing across band `0` ↔ `23` (used by `SymmetryMode::Radial360`).
    pub wrap_ring: bool,
}

/// Output snapshot produced by [`OrganicBallistics::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrganicStepOutput {
    /// Spatially smoothed primary band heights (`0.0..=1.0`).
    pub bars: [f32; ERB_BAND_COUNT],
    /// Slower-decaying echo ribbon heights (`0.0..=1.0`).
    pub echo_bars: [f32; ERB_BAND_COUNT],
    /// Peak-hold cap/ember positions (`0.0..=1.0`).
    pub peaks: [f32; ERB_BAND_COUNT],
    /// Per-band peak ember opacity (`0.0..=1.0`) from age + bar-proximity fade.
    pub peak_alphas: [f32; ERB_BAND_COUNT],
    /// Low-mid percussive onset pulse (`0.0..=1.0`).
    pub beat_pulse: f32,
    /// Smooth idle-breathing mix factor (`0.0..=1.0`).
    pub idle_mix: f32,
}

/// Frequency-dependent parabolic-gravity ballistics, echo trail, spatial smoothing,
/// low-mid log-spectral-flux beat detector, and idle-breathing envelope.
#[derive(Debug, Clone)]
pub struct OrganicBallistics {
    bars: [f32; ERB_BAND_COUNT],
    fall_vel: [f32; ERB_BAND_COUNT],
    echo_bars: [f32; ERB_BAND_COUNT],
    peaks: [f32; ERB_BAND_COUNT],
    peak_vel: [f32; ERB_BAND_COUNT],
    peak_age_secs: [f32; ERB_BAND_COUNT],
    peak_alphas: [f32; ERB_BAND_COUNT],
    prev_targets: [f32; ERB_BAND_COUNT],
    flux_ema: f32,
    beat_pulse: f32,
    idle_mix: f32,
}

impl Default for OrganicBallistics {
    fn default() -> Self {
        Self::new()
    }
}

impl OrganicBallistics {
    const GRAVITY_DRAG: f32 = 1.2;
    const ECHO_DECAY_TAU_SECS: f32 = 0.42;
    const FLUX_EMA_TAU_SECS: f32 = 1.2;
    const BEAT_DECAY_TAU_SECS: f32 = 0.14;
    const IDLE_MIX_TAU_SECS: f32 = 1.0;
    /// Peak-hold latch duration (`350 ms`) before parabolic gravity drop begins.
    const PEAK_HOLD_SECS: f32 = 0.350;
    /// Parabolic downward peak acceleration (`2.6 s^-2` in normalized `0..1` height).
    const PEAK_GRAVITY: f32 = 2.6;
    /// Age fade-out window (`750 ms` after hold expiry, matching audioMotion `peakFadeTime`).
    const PEAK_FADE_TIME_SECS: f32 = 0.750;
    /// Normalized bar-proximity range (`0.03` = ~12.7 px on 424 px) over which resting caps fade out.
    const PEAK_PROXIMITY_FADE_RANGE: f32 = 0.03;

    /// Creates a zero-initialized organic ballistics processor.
    #[must_use]
    pub fn new() -> Self {
        Self {
            bars: [0.0; ERB_BAND_COUNT],
            fall_vel: [0.0; ERB_BAND_COUNT],
            echo_bars: [0.0; ERB_BAND_COUNT],
            peaks: [0.0; ERB_BAND_COUNT],
            peak_vel: [0.0; ERB_BAND_COUNT],
            peak_age_secs: [0.0; ERB_BAND_COUNT],
            peak_alphas: [0.0; ERB_BAND_COUNT],
            prev_targets: [0.0; ERB_BAND_COUNT],
            flux_ema: 0.02,
            beat_pulse: 0.0,
            idle_mix: 0.0,
        }
    }

    /// Resets all bars, velocities, echo trails, peaks, and envelopes to zero.
    pub fn reset(&mut self) {
        self.bars = [0.0; ERB_BAND_COUNT];
        self.fall_vel = [0.0; ERB_BAND_COUNT];
        self.echo_bars = [0.0; ERB_BAND_COUNT];
        self.peaks = [0.0; ERB_BAND_COUNT];
        self.peak_vel = [0.0; ERB_BAND_COUNT];
        self.peak_age_secs = [0.0; ERB_BAND_COUNT];
        self.peak_alphas = [0.0; ERB_BAND_COUNT];
        self.prev_targets = [0.0; ERB_BAND_COUNT];
        self.flux_ema = 0.02;
        self.beat_pulse = 0.0;
        self.idle_mix = 0.0;
    }

    /// Advances organic physics by `dt` toward `targets` for a radial visualizer config.
    pub fn step(
        &mut self,
        targets: &[f32; ERB_BAND_COUNT],
        dt: Duration,
        style: RadialStyle,
        cfg: &RadialVizConfig,
        is_silent: bool,
    ) -> OrganicStepOutput {
        let params = BallisticsParams {
            reactivity: cfg.reactivity(),
            smoothness: cfg.smoothness(),
            idle_breath: cfg.idle_breath,
            smoothing_kind: match style {
                RadialStyle::Wave | RadialStyle::Aura => SpatialSmoothingKind::Gaussian,
                RadialStyle::Petals | RadialStyle::Bars => SpatialSmoothingKind::Monstercat,
            },
            wrap_ring: matches!(cfg.symmetry, SymmetryMode::Radial360),
        };
        self.step_with_params(targets, dt, params, is_silent)
    }

    /// Advances organic physics by `dt` toward `targets` using explicit [`BallisticsParams`].
    pub fn step_with_params(
        &mut self,
        targets: &[f32; ERB_BAND_COUNT],
        dt: Duration,
        params: BallisticsParams,
        is_silent: bool,
    ) -> OrganicStepOutput {
        let dt_secs = dt.as_secs_f32().clamp(0.0, 0.1);
        let react = params.reactivity.clamp(0.0, 1.0);
        let smoothness = params.smoothness.clamp(0.0, 1.0);
        // Reactivity scales attack speed (0.60×..1.40×) and gravity (0.65×..2.00×).
        let attack_scale = 1.40 - 0.80 * react;
        let gravity_scale = 0.65 + 1.35 * react;

        let echo_decay_alpha = smoothing_coeff(dt, Self::ECHO_DECAY_TAU_SECS * attack_scale);

        // Low-mid (b = 0..=5, 30–521 Hz) half-wave-rectified positive spectral flux.
        let mut flux_sum = 0.0_f32;
        for (i, &raw_target) in targets.iter().enumerate().take(6) {
            let t = if raw_target.is_finite() {
                raw_target.clamp(0.0, 1.0)
            } else {
                0.0
            };
            flux_sum += (t - self.prev_targets[i]).max(0.0);
        }
        let flux = flux_sum / 6.0;
        let flux_alpha = smoothing_coeff(dt, Self::FLUX_EMA_TAU_SECS);
        self.flux_ema = (self.flux_ema + flux_alpha * (flux - self.flux_ema)).max(0.008);

        let beat_decay = (-dt_secs / Self::BEAT_DECAY_TAU_SECS).exp();
        self.beat_pulse *= beat_decay;
        if !is_silent && flux > self.flux_ema * 1.35 {
            let excess = ((flux / self.flux_ema) - 1.35) * 0.65;
            self.beat_pulse = self.beat_pulse.max(excess.clamp(0.0, 1.0));
        }

        let idle_target = if is_silent && params.idle_breath {
            1.0
        } else {
            0.0
        };
        let idle_alpha = smoothing_coeff(dt, Self::IDLE_MIX_TAU_SECS);
        self.idle_mix =
            (self.idle_mix + idle_alpha * (idle_target - self.idle_mix)).clamp(0.0, 1.0);

        for (i, &raw_target) in targets.iter().enumerate().take(ERB_BAND_COUNT) {
            let target = if raw_target.is_finite() {
                raw_target.clamp(0.0, 1.0)
            } else {
                0.0
            };
            self.prev_targets[i] = target;

            #[expect(
                clippy::cast_precision_loss,
                reason = "i is in 0..24 which is exact in f32"
            )]
            let band_frac = i as f32 / (ERB_BAND_COUNT - 1) as f32;
            // Frequency-dependent attack: 14 ms bass -> 8 ms treble.
            let attack_tau = (0.014 - 0.006 * band_frac) * attack_scale;
            // Parabolic gravity: 3.0 / s^2 bass -> 7.0 / s^2 treble.
            let gravity = (3.0 + 4.0 * band_frac) * gravity_scale;

            let current = self.bars[i];
            let next_bar = if target >= current {
                let alpha = smoothing_coeff(dt, attack_tau);
                self.fall_vel[i] = 0.0;
                (current + alpha * (target - current)).clamp(0.0, 1.0)
            } else {
                let next_vel = (self.fall_vel[i] + gravity * dt_secs)
                    * (1.0 - (Self::GRAVITY_DRAG * dt_secs).min(0.5));
                self.fall_vel[i] = next_vel;
                (current - next_vel * dt_secs).max(target).clamp(0.0, 1.0)
            };
            self.bars[i] = next_bar;

            // Slower echo trail follows rising edge quickly and decays ~2.2x slower.
            self.echo_bars[i] = if next_bar >= self.echo_bars[i] {
                let echo_attack = smoothing_coeff(dt, attack_tau * 2.0);
                (self.echo_bars[i] + echo_attack * (next_bar - self.echo_bars[i])).clamp(0.0, 1.0)
            } else {
                (self.echo_bars[i] + echo_decay_alpha * (next_bar - self.echo_bars[i]))
                    .clamp(0.0, 1.0)
            };
        }

        let smoothed_bars = apply_spatial_smoothing_kind(
            &self.bars,
            params.smoothing_kind,
            params.wrap_ring,
            smoothness,
        );
        let smoothed_echo = apply_spatial_smoothing_kind(
            &self.echo_bars,
            params.smoothing_kind,
            params.wrap_ring,
            (smoothness + 0.2).min(1.0),
        );

        self.update_gravity_peaks(&smoothed_bars, dt_secs);

        OrganicStepOutput {
            bars: smoothed_bars,
            echo_bars: smoothed_echo,
            peaks: self.peaks,
            peak_alphas: self.peak_alphas,
            beat_pulse: self.beat_pulse,
            idle_mix: self.idle_mix,
        }
    }

    /// Updates gravity-driven peak-hold embers against `smoothed_bars`.
    fn update_gravity_peaks(&mut self, smoothed_bars: &[f32; ERB_BAND_COUNT], dt_secs: f32) {
        for (i, &bar_val) in smoothed_bars.iter().enumerate() {
            if bar_val >= self.peaks[i] {
                self.peaks[i] = bar_val;
                self.peak_vel[i] = 0.0;
                self.peak_age_secs[i] = 0.0;
                self.peak_alphas[i] = 0.0;
            } else {
                self.peak_age_secs[i] += dt_secs;
                if self.peak_age_secs[i] > Self::PEAK_HOLD_SECS {
                    self.peak_vel[i] += Self::PEAK_GRAVITY * dt_secs;
                    let next_peak = (self.peaks[i] - self.peak_vel[i] * dt_secs).max(bar_val);
                    if next_peak <= bar_val {
                        self.peaks[i] = bar_val;
                        self.peak_vel[i] = 0.0;
                    } else {
                        self.peaks[i] = next_peak;
                    }
                }
                let age_excess = (self.peak_age_secs[i] - Self::PEAK_HOLD_SECS).max(0.0);
                let age_fade = (1.0 - age_excess / Self::PEAK_FADE_TIME_SECS).clamp(0.0, 1.0);
                let prox_fade =
                    ((self.peaks[i] - bar_val) / Self::PEAK_PROXIMITY_FADE_RANGE).clamp(0.0, 1.0);
                self.peak_alphas[i] = age_fade * prox_fade;
            }
        }
    }
}

/// Applies 5-tap Gaussian smoothing (Wave/Aura) or Monstercat envelope smoothing (Petals/Bars).
///
/// Under [`SymmetryMode::Radial360`], band `23` wraps continuously into band `0` at 12 o'clock;
/// mirrored/lotus layouts clamp at the band boundaries.
#[must_use]
pub fn apply_spatial_smoothing(
    raw: &[f32; ERB_BAND_COUNT],
    style: RadialStyle,
    symmetry: SymmetryMode,
    smoothness: f32,
) -> [f32; ERB_BAND_COUNT] {
    let kind = match style {
        RadialStyle::Wave | RadialStyle::Aura => SpatialSmoothingKind::Gaussian,
        RadialStyle::Petals | RadialStyle::Bars => SpatialSmoothingKind::Monstercat,
    };
    let wrap_ring = matches!(symmetry, SymmetryMode::Radial360);
    apply_spatial_smoothing_kind(raw, kind, wrap_ring, smoothness)
}

/// Applies the requested [`SpatialSmoothingKind`] with optional ring wraparound.
#[must_use]
pub fn apply_spatial_smoothing_kind(
    raw: &[f32; ERB_BAND_COUNT],
    kind: SpatialSmoothingKind,
    wrap_ring: bool,
    smoothness: f32,
) -> [f32; ERB_BAND_COUNT] {
    let s = smoothness.clamp(0.0, 1.0);
    if s <= 1e-4 {
        return *raw;
    }

    let mut filtered = [0.0_f32; ERB_BAND_COUNT];
    match kind {
        SpatialSmoothingKind::Gaussian => {
            const KERNEL: [f32; 5] = [0.06, 0.24, 0.40, 0.24, 0.06];
            let n = ERB_BAND_COUNT.cast_signed();
            for (i, dst) in filtered.iter_mut().enumerate() {
                let mut acc = 0.0_f32;
                for (k_idx, &w) in KERNEL.iter().enumerate() {
                    let offset = k_idx.cast_signed() - 2;
                    let raw_idx = i.cast_signed() + offset;
                    let idx = if wrap_ring {
                        raw_idx.rem_euclid(n).cast_unsigned()
                    } else {
                        raw_idx.clamp(0, n - 1).cast_unsigned()
                    };
                    acc += raw[idx] * w;
                }
                *dst = acc;
            }
        }
        SpatialSmoothingKind::Monstercat => {
            // Monstercat envelope: max_j(bar[j] / 1.5^|i-j|) retains 100% peak height.
            const INV_POW: [f32; 5] = [1.0, 1.0 / 1.5, 1.0 / 2.25, 1.0 / 3.375, 1.0 / 5.0625];
            for (i, dst) in filtered.iter_mut().enumerate() {
                let mut best = raw[i];
                for (dist, &decay) in INV_POW.iter().enumerate().skip(1) {
                    if i >= dist {
                        best = best.max(raw[i - dist] * decay);
                    } else if wrap_ring {
                        best = best.max(raw[i + ERB_BAND_COUNT - dist] * decay);
                    }
                    if i + dist < ERB_BAND_COUNT {
                        best = best.max(raw[i + dist] * decay);
                    } else if wrap_ring {
                        best = best.max(raw[i + dist - ERB_BAND_COUNT] * decay);
                    }
                }
                *dst = best;
            }
        }
    }

    let mut out = [0.0_f32; ERB_BAND_COUNT];
    for i in 0..ERB_BAND_COUNT {
        out[i] = (raw[i] + s * (filtered[i] - raw[i])).clamp(0.0, 1.0);
    }
    out
}

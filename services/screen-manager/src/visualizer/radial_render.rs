//! CPU-efficient 1D-Polar-Profile LUT `SharedPixelBuffer` renderer for all 4 radial visualizer
//! styles (`Wave`, `Aura`, `Petals`, `Bars`).
//!
//! Precomputes the active `228×228` annulus pixels (`~29,892` pixels) as `(byte_offset, angle_idx,
//! radius_px)` at startup, plus a static 256-entry exponential glow LUT and cached 64-entry Oklab
//! color LUT. Per-frame rendering computes a 360-entry 1D polar contour (`~5 µs`) and fills the
//! inactive ping-pong buffer with zero heap allocations (`< 1 ms` on Cortex-A72).

use slint::{Rgba8Pixel, SharedPixelBuffer};

use crate::config::{RadialStyle, SymmetryMode};

use super::dsp_math::ERB_BAND_COUNT;
use super::palette::{GradientLut, RadialPalette};

/// Width in pixels of the half-resolution Radial CPU render buffer (`400×240`),
/// upscaled 2× by the GPU texture sampler to full-screen `800×480`.
pub const RADIAL_BUF_WIDTH: u32 = 400;

/// Height in pixels of the half-resolution Radial CPU render buffer (`400×240`).
pub const RADIAL_BUF_HEIGHT: u32 = 240;

const RADIAL_BUF_W_USIZE: usize = RADIAL_BUF_WIDTH as usize;
const RADIAL_BUF_H_USIZE: usize = RADIAL_BUF_HEIGHT as usize;
const RADIAL_CENTER_X: f32 = 200.0;
const RADIAL_CENTER_Y: f32 = 120.0;
const R_INNER: f32 = 61.0;
const MAX_BAR_LEN: f32 = 48.0;
const MIN_BAR_LEN: f32 = 1.5;
const ANNULUS_MIN_R: f32 = R_INNER - 2.0;
const PROFILE_BINS: usize = 360;
const GLOW_LUT_SIZE: usize = 256;
const GLOW_LUT_MAX_PX: f32 = 48.0;

/// Complete per-frame rendering parameters shared by both the GPU shader and CPU LUT fallback.
#[derive(Debug, Clone, PartialEq)]
pub struct RadialFrameParams {
    /// Smoothed 24-band ERB heights (`0.0..=1.0`).
    pub bars: [f32; ERB_BAND_COUNT],
    /// Slower-decaying 24-band echo heights (`0.0..=1.0`).
    pub echo_bars: [f32; ERB_BAND_COUNT],
    /// 24-band peak-hold positions (`0.0..=1.0`).
    pub peaks: [f32; ERB_BAND_COUNT],
    /// Per-band peak ember opacity (`0.0..=1.0`) from age + bar-proximity fade.
    pub peak_alphas: [f32; ERB_BAND_COUNT],
    /// Theme-derived base palette before OKLCH vibrancy remapping.
    pub palette: RadialPalette,
    /// Geometry style (`Wave`, `Aura`, `Petals`, `Bars`).
    pub style: RadialStyle,
    /// Angular symmetry layout (`Mirror2`, `Radial360`, `Lotus3`, `Quad4`).
    pub symmetry: SymmetryMode,
    /// OKLCH chroma vibrancy (`0.0..=1.5`).
    pub vibrancy: f32,
    /// Single-pass analytical outer glow strength (`0.0..=1.0`).
    pub glow: f32,
    /// Beat accent pulse already scaled by `beat_accent` (`0.0..=1.0`).
    pub beat_pulse: f32,
    /// Calm idle-breathing mix (`0.0..=1.0`).
    pub idle_mix: f32,
    /// Render peak embers / caps when supported by `style`.
    pub show_peaks: bool,
    /// Continuous animation clock in seconds.
    pub elapsed_secs: f32,
    /// Accumulated ring rotation angle in radians (`0..2π`).
    pub rotation_rad: f32,
}

impl Default for RadialFrameParams {
    fn default() -> Self {
        Self {
            bars: [0.0; ERB_BAND_COUNT],
            echo_bars: [0.0; ERB_BAND_COUNT],
            peaks: [0.0; ERB_BAND_COUNT],
            peak_alphas: [1.0; ERB_BAND_COUNT],
            palette: RadialPalette::default(),
            style: RadialStyle::Wave,
            symmetry: SymmetryMode::Mirror2,
            vibrancy: 1.05,
            glow: 0.72,
            beat_pulse: 0.0,
            idle_mix: 0.0,
            show_peaks: false,
            elapsed_secs: 0.0,
            rotation_rad: 0.0,
        }
    }
}

impl RadialFrameParams {
    /// Convenience constructor for simple bars + palette rendering (used in legacy tests).
    #[must_use]
    pub fn from_bars(bars: [f32; ERB_BAND_COUNT], palette: RadialPalette) -> Self {
        Self {
            bars,
            echo_bars: bars,
            peaks: bars,
            peak_alphas: [1.0; ERB_BAND_COUNT],
            palette,
            style: RadialStyle::Bars,
            symmetry: SymmetryMode::Quad4,
            vibrancy: 0.0,
            glow: 0.0,
            beat_pulse: 0.0,
            idle_mix: 0.0,
            show_peaks: false,
            elapsed_secs: 0.0,
            rotation_rad: 0.0,
        }
    }
}

/// Maps a `0..47` spoke index (clockwise from 12 o'clock) to its `0..23` ERB band index
/// under the selected [`SymmetryMode`].
#[must_use]
pub const fn spoke_band_index_for(spoke: u32, symmetry: SymmetryMode) -> usize {
    let k = spoke % 48;
    match symmetry {
        SymmetryMode::Mirror2 => {
            // Bass (band 0) at 6 o'clock (k=23/24), treble (band 23) at 12 o'clock (k=0/47).
            if k < 24 {
                (23 - k) as usize
            } else {
                (k - 24) as usize
            }
        }
        SymmetryMode::Radial360 => (k / 2) as usize,
        SymmetryMode::Lotus3 => {
            // 3-fold mirrored lotus every 120° (16 spokes per petal: 8 rising + 8 falling).
            let m = k % 16;
            let local = if m < 8 { m } else { 15 - m };
            ((local * 23) / 7) as usize
        }
        SymmetryMode::Quad4 => {
            if k < 12 {
                (2 * k) as usize
            } else if k < 24 {
                (2 * (23 - k) + 1) as usize
            } else if k < 36 {
                (2 * (k - 24)) as usize
            } else {
                (2 * (47 - k) + 1) as usize
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct AnnulusPixel {
    byte_offset: usize,
    angle_idx: u16,
    radius_px: f32,
}

/// Precomputed 1D-Polar-Profile LUT CPU renderer for all 4 radial visualizer styles.
///
/// Uses a two-slot ping-pong `SharedPixelBuffer` pair so `make_mut_bytes()` mutates
/// the inactive buffer in place without per-frame heap reallocation.
#[derive(Debug)]
pub struct RadialFftRenderer {
    pixels: Box<[AnnulusPixel]>,
    exp_glow_lut: [f32; GLOW_LUT_SIZE],
    cached_palette: RadialPalette,
    cached_vibrancy: f32,
    grad_lut: GradientLut,
    r_front: [f32; PROFILE_BINS],
    r_echo: [f32; PROFILE_BINS],
    r_peak: [f32; PROFILE_BINS],
    peak_alpha_prof: [f32; PROFILE_BINS],
    spoke_mask: [f32; PROFILE_BINS],
    buffers: [SharedPixelBuffer<Rgba8Pixel>; 2],
    next_buf: usize,
}

impl Default for RadialFftRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl RadialFftRenderer {
    /// Precomputes the `400×240` outer-hub pixel LUT, glow LUT, and ping-pong buffers.
    #[must_use]
    pub fn new() -> Self {
        let mut pixels = Vec::with_capacity(85_000);
        for y in 0..RADIAL_BUF_H_USIZE {
            for x in 0..RADIAL_BUF_W_USIZE {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "x and y are bounded by 0..400 which is exact in f32"
                )]
                let dx = x as f32 + 0.5 - RADIAL_CENTER_X;
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "x and y are bounded by 0..240 which is exact in f32"
                )]
                let dy = y as f32 + 0.5 - RADIAL_CENTER_Y;
                let r = dx.hypot(dy);
                if r < ANNULUS_MIN_R {
                    continue;
                }
                // Clockwise angle from 12 o'clock (dx=0, dy<0) in [0, 2π).
                let mut theta = dx.atan2(-dy);
                if theta < 0.0 {
                    theta += std::f32::consts::TAU;
                }
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    clippy::cast_precision_loss,
                    reason = "mapped into 0..360 before cast"
                )]
                let angle_idx = ((theta / std::f32::consts::TAU) * PROFILE_BINS as f32).floor()
                    as usize
                    % PROFILE_BINS;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "angle_idx < 360 fits in u16"
                )]
                pixels.push(AnnulusPixel {
                    byte_offset: (y * RADIAL_BUF_W_USIZE + x) * 4,
                    angle_idx: angle_idx as u16,
                    radius_px: r,
                });
            }
        }

        let mut exp_glow_lut = [0.0_f32; GLOW_LUT_SIZE];
        for (i, slot) in exp_glow_lut.iter_mut().enumerate() {
            #[expect(
                clippy::cast_precision_loss,
                reason = "i is in 0..256 which is exact in f32"
            )]
            let dist_px = (i as f32 / (GLOW_LUT_SIZE - 1) as f32) * GLOW_LUT_MAX_PX;
            *slot = (-dist_px / 9.0).exp();
        }

        let palette = RadialPalette::default();
        let vibrancy = 1.05;
        let grad_lut = GradientLut::from_palette(palette, vibrancy);

        Self {
            pixels: pixels.into_boxed_slice(),
            exp_glow_lut,
            cached_palette: palette,
            cached_vibrancy: vibrancy,
            grad_lut,
            r_front: [R_INNER; PROFILE_BINS],
            r_echo: [R_INNER; PROFILE_BINS],
            r_peak: [R_INNER; PROFILE_BINS],
            peak_alpha_prof: [1.0; PROFILE_BINS],
            spoke_mask: [1.0; PROFILE_BINS],
            buffers: [
                SharedPixelBuffer::new(RADIAL_BUF_WIDTH, RADIAL_BUF_HEIGHT),
                SharedPixelBuffer::new(RADIAL_BUF_WIDTH, RADIAL_BUF_HEIGHT),
            ],
            next_buf: 0,
        }
    }

    /// Recomputes the Oklab gradient LUT when `palette` or `vibrancy` changes.
    pub fn set_palette(&mut self, palette: RadialPalette, vibrancy: f32) {
        let v = vibrancy.clamp(0.0, 1.5);
        if self.cached_palette == palette && (self.cached_vibrancy - v).abs() <= 1e-3 {
            return;
        }
        self.cached_palette = palette;
        self.cached_vibrancy = v;
        self.grad_lut = GradientLut::from_palette(palette, v);
    }

    /// Convenience wrapper matching legacy signature (`CircularBars` / `Quad4`).
    pub fn render(&mut self, bars: &[f32; ERB_BAND_COUNT], palette: RadialPalette) -> slint::Image {
        let params = RadialFrameParams::from_bars(*bars, palette);
        self.render_frame(&params)
    }

    /// Renders `frame` into the inactive ping-pong buffer and returns a Slint [`slint::Image`].
    pub fn render_frame(&mut self, frame: &RadialFrameParams) -> slint::Image {
        self.set_palette(frame.palette, frame.vibrancy);
        self.build_polar_profile(frame);

        let idx = self.next_buf;
        self.next_buf = 1 - idx;
        let bytes = self.buffers[idx].make_mut_bytes();

        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "rotation_rad is wrapped to [0, TAU) so rot_offset is in 0..360"
        )]
        let rot_offset = ((frame.rotation_rad.rem_euclid(std::f32::consts::TAU)
            / std::f32::consts::TAU)
            * PROFILE_BINS as f32)
            .round() as usize
            % PROFILE_BINS;

        let glow_strength = frame.glow.clamp(0.0, 1.0) * (0.65 + 0.35 * frame.beat_pulse);
        let beat_hub_boost = frame.beat_pulse * 2.5;
        let mut ang_wash_by_idx = [0.0_f32; PROFILE_BINS];
        for (a_idx, dst) in ang_wash_by_idx.iter_mut().enumerate() {
            #[expect(
                clippy::cast_precision_loss,
                reason = "a_idx is in 0..360 which is exact in f32"
            )]
            let theta = (a_idx as f32 / PROFILE_BINS as f32) * std::f32::consts::TAU;
            *dst = 0.25 * (0.5 - 0.5 * (theta * 2.0 + frame.elapsed_secs * 0.25).cos())
                + 0.12 * frame.beat_pulse;
        }

        for px in &self.pixels {
            let a_idx = (usize::from(px.angle_idx) + PROFILE_BINS - rot_offset) % PROFILE_BINS;
            let ang_wash = ang_wash_by_idx[a_idx];
            let (out_a, grad_t) = shade_pixel(
                frame,
                px.radius_px,
                self.r_front[a_idx],
                self.r_echo[a_idx],
                self.r_peak[a_idx],
                self.peak_alpha_prof[a_idx],
                self.spoke_mask[a_idx],
                &self.exp_glow_lut,
                glow_strength,
                beat_hub_boost,
                ang_wash,
            );
            let dst = &mut bytes[px.byte_offset..px.byte_offset + 4];
            if out_a <= 0.004 {
                dst.fill(0);
            } else {
                let rgb = self.grad_lut.sample_u8(grad_t);
                let alpha_u8 = unit_to_u8(out_a);
                dst.copy_from_slice(&premul_rgba(rgb, alpha_u8));
            }
        }

        slint::Image::from_rgba8_premultiplied(self.buffers[idx].clone())
    }

    fn build_polar_profile(&mut self, frame: &RadialFrameParams) {
        let mut h_front = [0.0_f32; 48];
        let mut h_echo = [0.0_f32; 48];
        let mut h_peak = [0.0_f32; 48];
        let mut h_peak_a = [0.0_f32; 48];
        for k in 0..48 {
            let band = spoke_band_index_for(k as u32, frame.symmetry);
            h_front[k] = frame.bars[band].clamp(0.0, 1.0);
            h_echo[k] = frame.echo_bars[band].clamp(0.0, 1.0);
            h_peak[k] = frame.peaks[band].clamp(0.0, 1.0);
            h_peak_a[k] = frame.peak_alphas[band].clamp(0.0, 1.0);
        }

        let breath_mod = 0.5 + 0.5 * (std::f32::consts::TAU * 0.25 * frame.elapsed_secs).sin();
        let t = frame.elapsed_secs;

        for deg in 0..PROFILE_BINS {
            #[expect(
                clippy::cast_precision_loss,
                reason = "deg is in 0..360 which is exact in f32"
            )]
            let theta = (deg as f32 / PROFILE_BINS as f32) * std::f32::consts::TAU;
            let u = (deg as f32 / PROFILE_BINS as f32) * 48.0;

            let idle_px = frame.idle_mix
                * (1.25
                    + 0.9 * (3.0 * theta + 0.6 * t).sin()
                    + 0.6 * (5.0 * theta - 0.4 * t).sin())
                * (0.65 + 0.35 * breath_mod);

            match frame.style {
                RadialStyle::Wave | RadialStyle::Aura => {
                    let ripple = if matches!(frame.style, RadialStyle::Aura) {
                        0.04 * (3.0 * theta + 0.8 * t).sin()
                    } else {
                        0.0
                    };
                    let vf = (catmull_rom_48(&h_front, u) + ripple).clamp(0.0, 1.0);
                    let ve = catmull_rom_48(&h_echo, (u + 0.5).rem_euclid(48.0)).clamp(0.0, 1.0);
                    self.r_front[deg] = R_INNER + (MAX_BAR_LEN * vf).max(MIN_BAR_LEN) + idle_px;
                    self.r_echo[deg] = R_INNER + (MAX_BAR_LEN * ve).max(MIN_BAR_LEN) + idle_px;
                    self.r_peak[deg] = self.r_front[deg];
                    self.peak_alpha_prof[deg] = 0.0;
                    self.spoke_mask[deg] = 1.0;
                }
                RadialStyle::Petals | RadialStyle::Bars => {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "u is in 0.0..48.0 so floor fits in 0..48"
                    )]
                    let k = (u.floor() as usize).min(47);
                    let local = (u - (k as f32 + 0.5)).abs();
                    // Spoke occupies ~56% of each 7.5° sector with soft edges.
                    let half_w = if matches!(frame.style, RadialStyle::Petals) {
                        0.28
                    } else {
                        0.30
                    };
                    self.spoke_mask[deg] = ((half_w + 0.08 - local) / 0.16).clamp(0.0, 1.0);
                    self.r_front[deg] =
                        R_INNER + (MAX_BAR_LEN * h_front[k]).max(MIN_BAR_LEN) + idle_px;
                    self.r_echo[deg] =
                        R_INNER + (MAX_BAR_LEN * h_echo[k]).max(MIN_BAR_LEN) + idle_px;
                    self.r_peak[deg] =
                        R_INNER + (MAX_BAR_LEN * h_peak[k]).max(MIN_BAR_LEN) + idle_px;
                    self.peak_alpha_prof[deg] = h_peak_a[k];
                }
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "pure per-pixel shading helper avoids borrowing &self while mutating pixel buffer"
)]
fn shade_pixel(
    frame: &RadialFrameParams,
    r: f32,
    r_f: f32,
    r_e: f32,
    r_p: f32,
    peak_fade: f32,
    mask: f32,
    exp_glow_lut: &[f32; GLOW_LUT_SIZE],
    glow_strength: f32,
    beat_hub_boost: f32,
    ang_wash: f32,
) -> (f32, f32) {
    let (core_alpha, glow_alpha, grad_t) = match frame.style {
        RadialStyle::Wave => {
            let (rel_t, gt) = compute_gradient_t(r, r_f, ang_wash);

            let d_front = r - r_f;
            let inside_front = if r >= R_INNER && d_front <= 0.6 {
                let edge = ((0.6 - d_front) / 1.2).clamp(0.0, 1.0);
                let silk_crest = (1.0 - (d_front.abs() / 1.6)).clamp(0.0, 1.0);
                (0.28 + 0.50 * rel_t + 0.45 * silk_crest).min(1.0) * edge
            } else {
                0.0
            };
            let d_echo = r - r_e;
            let echo_fill = if r >= R_INNER && d_echo <= 0.6 {
                0.32 * ((0.6 - d_echo) / 1.2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let outer_glow = if d_front > 0.0 {
                sample_glow_lut(exp_glow_lut, d_front) * glow_strength * 0.75
            } else if d_echo > 0.0 {
                sample_glow_lut(exp_glow_lut, d_echo * 0.7) * glow_strength * 0.45
            } else {
                0.0
            };
            let hub_glow = if r < R_INNER + 3.0 + beat_hub_boost {
                (1.0 - ((r - R_INNER).abs() / (3.0 + beat_hub_boost))).clamp(0.0, 1.0)
                    * (0.35 + 0.35 * frame.beat_pulse)
            } else {
                0.0
            };
            (
                inside_front.max(echo_fill).clamp(0.0, 1.0),
                (outer_glow + hub_glow).clamp(0.0, 1.0),
                gt,
            )
        }
        RadialStyle::Aura => {
            let env = (r_f - R_INNER).max((r_e - R_INNER) * 0.85);
            let reach = (9.0 + env * 1.40 + beat_hub_boost * 2.5).max(9.0);
            let dr = (r - R_INNER).max(0.0);
            let norm = dr / reach;
            let density = (-norm.powf(1.75)).exp();
            let ring = (1.0 - ((r - R_INNER).abs() / 2.2)).clamp(0.0, 1.0) * 0.55;
            let gt = ((dr / (MAX_BAR_LEN * 1.35)) + ang_wash).clamp(0.0, 1.0);
            let a = (density * (0.55 + 0.45 * glow_strength) + ring).clamp(0.0, 1.0);
            (0.0, a, gt)
        }
        RadialStyle::Petals | RadialStyle::Bars => {
            let (_, gt) = compute_gradient_t(r, r_f, 0.0);

            let d_tip = r - r_f;
            let bar_alpha = if r >= R_INNER && d_tip <= 0.6 {
                mask * ((0.6 - d_tip) / 1.2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let peak_alpha =
                if frame.show_peaks && peak_fade > 0.01 && r_p > R_INNER + MIN_BAR_LEN + 1.5 {
                    let d_pk = (r - r_p).abs();
                    if d_pk <= 1.6 {
                        mask * (1.0 - d_pk / 1.6).clamp(0.0, 1.0) * peak_fade
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
            let outer_glow = if d_tip > 0.0 && mask > 0.1 {
                sample_glow_lut(exp_glow_lut, d_tip) * glow_strength * 0.65 * mask
            } else {
                0.0
            };
            let hub_fillet =
                if matches!(frame.style, RadialStyle::Petals) && (r - R_INNER).abs() <= 2.2 {
                    (1.0 - (r - R_INNER).abs() / 2.2).clamp(0.0, 1.0) * 0.65
                } else {
                    0.0
                };
            (
                bar_alpha.max(peak_alpha).max(hub_fillet).clamp(0.0, 1.0),
                outer_glow.clamp(0.0, 1.0),
                if peak_alpha > bar_alpha { 1.0 } else { gt },
            )
        }
    };

    (core_alpha.max(glow_alpha).clamp(0.0, 1.0), grad_t)
}

#[inline]
fn compute_gradient_t(r: f32, r_f: f32, ang_wash: f32) -> (f32, f32) {
    let bar_len = (r_f - R_INNER).max(MIN_BAR_LEN);
    let rel_t = ((r - R_INNER) / bar_len).clamp(0.0, 1.0);
    let abs_t = ((r - R_INNER) / MAX_BAR_LEN).clamp(0.0, 1.0);
    let gt = (abs_t + 0.60 * (rel_t - abs_t) + ang_wash).clamp(0.0, 1.0);
    (rel_t, gt)
}

fn catmull_rom_48(h: &[f32; 48], u: f32) -> f32 {
    let wrapped = u.rem_euclid(48.0);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "wrapped is in 0.0..48.0"
    )]
    let i = wrapped.floor() as usize % 48;
    let t = wrapped - wrapped.floor();
    let p0 = h[(i + 47) % 48];
    let p1 = h[i];
    let p2 = h[(i + 1) % 48];
    let p3 = h[(i + 2) % 48];
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3)
}

#[inline]
fn sample_glow_lut(lut: &[f32; GLOW_LUT_SIZE], dist_px: f32) -> f32 {
    if dist_px <= 0.0 {
        return 1.0;
    }
    if dist_px >= GLOW_LUT_MAX_PX {
        return 0.0;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "dist_px / GLOW_LUT_MAX_PX is in 0.0..1.0"
    )]
    let idx = ((dist_px / GLOW_LUT_MAX_PX) * (GLOW_LUT_SIZE - 1) as f32) as usize;
    lut[idx.min(GLOW_LUT_SIZE - 1)]
}

fn unit_to_u8(v: f32) -> u8 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0.0..=255.0 before cast"
    )]
    {
        (v.clamp(0.0, 1.0) * 255.0).round() as u8
    }
}

#[inline]
fn premul_rgba(rgb: [u8; 3], alpha: u8) -> [u8; 4] {
    let a = u16::from(alpha);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "(u8 * u8 + 127) / 255 is strictly in 0..=255"
    )]
    let r = ((u16::from(rgb[0]) * a + 127) / 255) as u8;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "(u8 * u8 + 127) / 255 is strictly in 0..=255"
    )]
    let g = ((u16::from(rgb[1]) * a + 127) / 255) as u8;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "(u8 * u8 + 127) / 255 is strictly in 0..=255"
    )]
    let b = ((u16::from(rgb[2]) * a + 127) / 255) as u8;
    [r, g, b, alpha]
}

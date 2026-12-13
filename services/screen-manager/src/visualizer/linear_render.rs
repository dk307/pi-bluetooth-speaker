//! CPU-efficient column-major `SharedPixelBuffer` renderer for all 4 linear visualizer
//! styles (`SilkWave`, `Pillars`, `Aurora`, `LedMatrix`).
//!
//! Renders at half resolution (`376×212`) into ping-pong `SharedPixelBuffer<Rgba8Pixel>`
//! frames with zero per-frame heap allocations, and is upscaled 2× by Slint to `752×424`.
//! Serves as the software fallback when OpenGL ES 3.1 is unavailable and is exercised by
//! integration tests for all styles and topologies.

use slint::{Rgba8Pixel, SharedPixelBuffer};

use crate::config::{HorizonMode, LedPitch, LinearLayout, LinearPeakStyle, LinearStyle};

use super::dsp_math::ERB_BAND_COUNT;
use super::palette::{GradientLut, RadialPalette};

/// Width in pixels of the half-resolution Linear CPU render buffer (`376×212`).
pub const LINEAR_BUF_WIDTH: u32 = 376;

/// Height in pixels of the half-resolution Linear CPU render buffer (`376×212`).
pub const LINEAR_BUF_HEIGHT: u32 = 212;

const BUF_W: usize = LINEAR_BUF_WIDTH as usize;
const BUF_H: usize = LINEAR_BUF_HEIGHT as usize;
const GLOW_LUT_SIZE: usize = 256;
const GLOW_LUT_MAX_PX: f32 = 32.0;

/// Complete per-frame rendering parameters shared by both the linear GPU shader and CPU fallback.
#[derive(Debug, Clone, PartialEq)]
pub struct LinearFrameParams {
    /// Smoothed 24-band ERB heights (`0.0..=1.0`).
    pub bars: [f32; ERB_BAND_COUNT],
    /// Slower-decaying 24-band echo heights (`0.0..=1.0`).
    pub echo_bars: [f32; ERB_BAND_COUNT],
    /// 24-band peak-hold positions (`0.0..=1.0`).
    pub peaks: [f32; ERB_BAND_COUNT],
    /// Per-band peak ember opacity (`0.0..=1.0`) from age + proximity fade.
    pub peak_alphas: [f32; ERB_BAND_COUNT],
    /// Theme-derived base palette before OKLCH vibrancy remapping.
    pub palette: RadialPalette,
    /// Theme background RGB used for ghost LED cells and reference grid blending.
    pub background: [u8; 3],
    /// Theme outline/on-surface RGB used for subtle grid and ghost cell tinting.
    pub outline: [u8; 3],
    /// Geometry style (`SilkWave`, `Pillars`, `Aurora`, `LedMatrix`).
    pub style: LinearStyle,
    /// Horizontal frequency layout (`CenterBass` or `ClassicLR`).
    pub layout: LinearLayout,
    /// Vertical baseline topology (`Reflex`, `Symmetric`, `Grounded`).
    pub horizon: HorizonMode,
    /// OKLCH chroma vibrancy (`0.0..=1.5`).
    pub vibrancy: f32,
    /// Single-pass analytical outer glow strength (`0.0..=1.0`).
    pub glow: f32,
    /// Beat accent pulse already scaled by `beat_accent` (`0.0..=1.0`).
    pub beat_pulse: f32,
    /// Calm idle-breathing mix (`0.0..=1.0`).
    pub idle_mix: f32,
    /// Downward reflection ratio (`0.0..=0.45`, used when `horizon == Reflex`).
    pub reflex_ratio: f32,
    /// Peak indicator style.
    pub peak_style: LinearPeakStyle,
    /// Procedural LED cell pitch (`8`, `10`, or `12` px in `752×424` coordinates).
    pub led_pitch: LedPitch,
    /// Render subtle horizontal reference grid lines.
    pub show_grid: bool,
    /// Continuous animation clock in seconds.
    pub elapsed_secs: f32,
}

impl Default for LinearFrameParams {
    fn default() -> Self {
        Self {
            bars: [0.0; ERB_BAND_COUNT],
            echo_bars: [0.0; ERB_BAND_COUNT],
            peaks: [0.0; ERB_BAND_COUNT],
            peak_alphas: [0.0; ERB_BAND_COUNT],
            palette: RadialPalette::default(),
            background: [0x14, 0x12, 0x18],
            outline: [0x49, 0x45, 0x4F],
            style: LinearStyle::SilkWave,
            layout: LinearLayout::CenterBass,
            horizon: HorizonMode::Reflex,
            vibrancy: 1.05,
            glow: 0.70,
            beat_pulse: 0.0,
            idle_mix: 0.0,
            reflex_ratio: 0.28,
            peak_style: LinearPeakStyle::Off,
            led_pitch: LedPitch::Fine8,
            show_grid: false,
            elapsed_secs: 0.0,
        }
    }
}

struct ColumnProfiles {
    front: [f32; BUF_W],
    echo: [f32; BUF_W],
    peak: [f32; BUF_W],
    peak_alpha: [f32; BUF_W],
}

struct FrameCtx<'a> {
    baseline_y: f32,
    up_amp: f32,
    down_amp: f32,
    is_reflex: bool,
    is_symmetric: bool,
    slot_w_px: f32,
    half_bar_w: f32,
    led_pitch_px: f32,
    led_lit_px: f32,
    n_seg: f32,
    glow_k: f32,
    beat: f32,
    elapsed: f32,
    low_e: f32,
    mid_e: f32,
    high_e: f32,
    peak_style: LinearPeakStyle,
    ghost_rgb: [u8; 3],
    lut: &'a GradientLut,
    glow_lut: &'a [f32; GLOW_LUT_SIZE],
}

/// Zero-allocation CPU fallback renderer for all 4 linear visualizer styles.
#[derive(Debug)]
pub struct LinearSpectrumRenderer {
    buffers: [SharedPixelBuffer<Rgba8Pixel>; 2],
    front_idx: usize,
    glow_lut: [f32; GLOW_LUT_SIZE],
    cached_palette: Option<(RadialPalette, u16)>,
    gradient_lut: GradientLut,
}

impl Default for LinearSpectrumRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl LinearSpectrumRenderer {
    /// Allocates ping-pong `376×212` pixel buffers and precomputes the exponential glow LUT.
    #[must_use]
    pub fn new() -> Self {
        let mut glow_lut = [0.0_f32; GLOW_LUT_SIZE];
        for (i, dst) in glow_lut.iter_mut().enumerate() {
            #[expect(
                clippy::cast_precision_loss,
                reason = "i is in 0..256 which is exact in f32"
            )]
            let dist = (i as f32 / (GLOW_LUT_SIZE - 1) as f32) * GLOW_LUT_MAX_PX;
            *dst = (-dist / 6.0).exp();
        }

        let default_palette = RadialPalette::default();
        Self {
            buffers: [
                SharedPixelBuffer::new(LINEAR_BUF_WIDTH, LINEAR_BUF_HEIGHT),
                SharedPixelBuffer::new(LINEAR_BUF_WIDTH, LINEAR_BUF_HEIGHT),
            ],
            front_idx: 0,
            glow_lut,
            cached_palette: None,
            gradient_lut: GradientLut::from_palette(default_palette, 1.05),
        }
    }

    /// Renders `params` into the inactive ping-pong buffer and returns a [`slint::Image`].
    pub fn render_frame(&mut self, params: &LinearFrameParams) -> slint::Image {
        self.ensure_gradient_lut(params.palette, params.vibrancy);
        let next_idx = 1 - self.front_idx;
        self.front_idx = next_idx;

        #[expect(clippy::cast_precision_loss, reason = "BUF_H=212 is exact in f32")]
        let height_f = BUF_H as f32;
        #[expect(clippy::cast_precision_loss, reason = "BUF_W=376 is exact in f32")]
        let width_f = BUF_W as f32;
        let (baseline_y, up_amp, down_amp) =
            horizon_geometry(params.horizon, params.reflex_ratio, height_f);
        let cols = build_column_profiles(params, width_f);

        let slot_count = match params.layout {
            LinearLayout::CenterBass => 48_usize,
            LinearLayout::ClassicLR => 24_usize,
        };
        #[expect(
            clippy::cast_precision_loss,
            reason = "slot_count <= 48 is exact in f32"
        )]
        let slot_w_px = width_f / slot_count as f32;
        let gap_px = if slot_count == 48 { 1.75_f32 } else { 3.0_f32 };
        let grid_rgb = blend_rgb(params.background, params.outline, 0.22);

        let ctx = FrameCtx {
            baseline_y,
            up_amp,
            down_amp,
            is_reflex: matches!(params.horizon, HorizonMode::Reflex),
            is_symmetric: matches!(params.horizon, HorizonMode::Symmetric),
            slot_w_px,
            half_bar_w: ((slot_w_px - gap_px) * 0.5).max(1.5),
            led_pitch_px: f32::from(params.led_pitch.px()) * 0.5,
            led_lit_px: f32::from(params.led_pitch.lit_px()) * 0.5,
            n_seg: f32::from(params.led_pitch.segment_count()),
            glow_k: params.glow.clamp(0.0, 1.0),
            beat: params.beat_pulse.clamp(0.0, 1.0),
            elapsed: params.elapsed_secs,
            low_e: avg_range(&params.bars, 0, 6),
            mid_e: avg_range(&params.bars, 6, 16),
            high_e: avg_range(&params.bars, 16, ERB_BAND_COUNT),
            peak_style: params.peak_style,
            ghost_rgb: blend_rgb(params.background, params.outline, 0.14),
            lut: &self.gradient_lut,
            glow_lut: &self.glow_lut,
        };

        let pixels = self.buffers[next_idx].make_mut_slice();
        for y in 0..BUF_H {
            #[expect(clippy::cast_precision_loss, reason = "y < 212 is exact in f32")]
            let py = y as f32 + 0.5;
            let row_off = y * BUF_W;
            let is_grid_row = params.show_grid
                && [0.25_f32, 0.50, 0.75]
                    .iter()
                    .any(|&frac| (py - (baseline_y - up_amp * frac)).abs() < 0.55);

            for x in 0..BUF_W {
                #[expect(clippy::cast_precision_loss, reason = "x < 376 is exact in f32")]
                let px = x as f32 + 0.5;
                let (mut red, mut green, mut blue, mut alpha) =
                    shade_pixel(params.style, &ctx, &cols, x, px, py, width_f);

                if is_grid_row && alpha < 0.25 {
                    let ga = 0.25 * (1.0 - alpha);
                    red += f32::from(grid_rgb[0]) * ga;
                    green += f32::from(grid_rgb[1]) * ga;
                    blue += f32::from(grid_rgb[2]) * ga;
                    alpha = (alpha + ga).min(1.0);
                }
                pixels[row_off + x] = premul_pixel(red, green, blue, alpha);
            }
        }

        slint::Image::from_rgba8_premultiplied(self.buffers[next_idx].clone())
    }

    fn ensure_gradient_lut(&mut self, palette: RadialPalette, vibrancy: f32) {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to 0..=150 before cast"
        )]
        let vib_key = (vibrancy.clamp(0.0, 1.5) * 100.0).round() as u16;
        if self.cached_palette != Some((palette, vib_key)) {
            self.gradient_lut = GradientLut::from_palette(palette, vibrancy);
            self.cached_palette = Some((palette, vib_key));
        }
    }
}

fn build_column_profiles(params: &LinearFrameParams, width_f: f32) -> ColumnProfiles {
    let slot_count = match params.layout {
        LinearLayout::CenterBass => 48_usize,
        LinearLayout::ClassicLR => 24_usize,
    };
    let mut front = [0.0_f32; BUF_W];
    let mut echo = [0.0_f32; BUF_W];
    let mut peak = [0.0_f32; BUF_W];
    let mut peak_alpha = [0.0_f32; BUF_W];

    let elapsed = params.elapsed_secs;
    let idle = params.idle_mix.clamp(0.0, 1.0);

    for x in 0..BUF_W {
        #[expect(clippy::cast_precision_loss, reason = "x < 376 is exact in f32")]
        let u = (x as f32 + 0.5) / width_f;
        #[expect(
            clippy::cast_precision_loss,
            reason = "slot_count <= 48 is exact in f32"
        )]
        let s = u * (slot_count - 1) as f32;
        let breath = if idle > 0.002 {
            let wave = 0.5 + 0.5 * (u * std::f32::consts::TAU * 1.5 - elapsed * 1.57).sin();
            idle * (0.04 + 0.08 * wave)
        } else {
            0.0
        };

        match params.style {
            LinearStyle::SilkWave | LinearStyle::Aurora => {
                front[x] = (eval_catmull_rom_slot(&params.bars, params.layout, s) + breath)
                    .clamp(0.0, 1.0);
                echo[x] = (eval_catmull_rom_slot(&params.echo_bars, params.layout, s)
                    + breath * 0.7)
                    .clamp(0.0, 1.0);
                peak[x] = eval_catmull_rom_slot(&params.peaks, params.layout, s);
                peak_alpha[x] = eval_catmull_rom_slot(&params.peak_alphas, params.layout, s);
            }
            LinearStyle::Pillars | LinearStyle::LedMatrix => {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    clippy::cast_precision_loss,
                    reason = "u in 0..1 scaled by slot_count <= 48"
                )]
                let slot = ((u * slot_count as f32).floor() as usize).min(slot_count - 1);
                let band = slot_to_band(slot, params.layout);
                front[x] = (params.bars[band] + breath).clamp(0.0, 1.0);
                echo[x] = (params.echo_bars[band] + breath * 0.7).clamp(0.0, 1.0);
                if matches!(params.style, LinearStyle::Pillars)
                    && matches!(params.peak_style, LinearPeakStyle::PeakLine)
                {
                    peak[x] = eval_catmull_rom_slot(&params.peaks, params.layout, s);
                    peak_alpha[x] = eval_catmull_rom_slot(&params.peak_alphas, params.layout, s);
                } else {
                    peak[x] = params.peaks[band];
                    peak_alpha[x] = params.peak_alphas[band];
                }
            }
        }
    }

    ColumnProfiles {
        front,
        echo,
        peak,
        peak_alpha,
    }
}

#[inline]
fn shade_pixel(
    style: LinearStyle,
    ctx: &FrameCtx<'_>,
    cols: &ColumnProfiles,
    x: usize,
    px: f32,
    py: f32,
    width_f: f32,
) -> (f32, f32, f32, f32) {
    let front_v = cols.front[x];
    let echo_v = cols.echo[x];
    let peak_v = cols.peak[x];
    let peak_a = cols.peak_alpha[x];
    let u = px / width_f;
    let freq_t = if ctx.slot_w_px < 10.0 {
        (u - 0.5).abs() * 2.0
    } else {
        u
    };

    match style {
        LinearStyle::SilkWave => {
            render_silk_wave_px(ctx, py, freq_t, front_v, echo_v, peak_v, peak_a)
        }
        LinearStyle::Pillars => {
            let slot_f = (px / ctx.slot_w_px).floor();
            let dx = (px - (slot_f + 0.5) * ctx.slot_w_px).abs();
            render_pillar_px(ctx, py, dx, freq_t, front_v, peak_v, peak_a)
        }
        LinearStyle::Aurora => render_aurora_px(ctx, u, py, freq_t, front_v),
        LinearStyle::LedMatrix => {
            let slot_f = (px / ctx.slot_w_px).floor();
            let dx = (px - (slot_f + 0.5) * ctx.slot_w_px).abs();
            render_led_px(ctx, py, dx, freq_t, front_v, peak_v, peak_a)
        }
    }
}

#[inline]
fn horizon_geometry(horizon: HorizonMode, reflex_ratio: f32, height: f32) -> (f32, f32, f32) {
    match horizon {
        HorizonMode::Reflex => {
            let ratio = reflex_ratio.clamp(0.0, 0.45);
            let up_amp = height * (1.0 - ratio);
            let down_amp = height * ratio;
            (up_amp, up_amp, down_amp)
        }
        HorizonMode::Symmetric => {
            let half = height * 0.5;
            (half, half, half)
        }
        HorizonMode::Grounded => (height, height, 0.0),
    }
}

#[inline]
fn slot_to_band(slot: usize, layout: LinearLayout) -> usize {
    match layout {
        LinearLayout::ClassicLR => slot.min(ERB_BAND_COUNT - 1),
        LinearLayout::CenterBass => {
            if slot < ERB_BAND_COUNT {
                (ERB_BAND_COUNT - 1) - slot
            } else {
                (slot - ERB_BAND_COUNT).min(ERB_BAND_COUNT - 1)
            }
        }
    }
}

fn eval_catmull_rom_slot(bands: &[f32; ERB_BAND_COUNT], layout: LinearLayout, s: f32) -> f32 {
    let max_slot = match layout {
        LinearLayout::CenterBass => 47,
        LinearLayout::ClassicLR => 23,
    };
    #[expect(clippy::cast_precision_loss, reason = "max_slot <= 47 is exact in f32")]
    let sc = s.clamp(0.0, max_slot as f32);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "sc clamped to 0..=47"
    )]
    let i1 = (sc.floor() as usize).min(max_slot);
    #[expect(clippy::cast_precision_loss, reason = "i1 <= 47 is exact in f32")]
    let frac = sc - i1 as f32;
    let i0 = i1.saturating_sub(1);
    let i2 = (i1 + 1).min(max_slot);
    let i3 = (i1 + 2).min(max_slot);

    let p0 = bands[slot_to_band(i0, layout)];
    let p1 = bands[slot_to_band(i1, layout)];
    let p2 = bands[slot_to_band(i2, layout)];
    let p3 = bands[slot_to_band(i3, layout)];

    let f2 = frac * frac;
    let f3 = f2 * frac;
    let val = 0.5
        * ((2.0 * p1)
            + (-p0 + p2) * frac
            + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * f2
            + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * f3);
    val.clamp(0.0, 1.0)
}

#[inline]
fn hybrid_grad_t(elev_px: f32, bar_h_px: f32, amp_px: f32) -> f32 {
    let v_world = if amp_px > 1.0 {
        (elev_px / amp_px).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let v_rel = if bar_h_px > 1.0 {
        (elev_px / bar_h_px).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (0.65 * v_world + 0.35 * v_rel).clamp(0.0, 1.0)
}

#[inline]
fn sample_glow_lut(glow_lut: &[f32; GLOW_LUT_SIZE], dist_px: f32) -> f32 {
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
        reason = "bounded to 0..256"
    )]
    let idx = ((dist_px / GLOW_LUT_MAX_PX) * (GLOW_LUT_SIZE - 1) as f32) as usize;
    glow_lut[idx.min(GLOW_LUT_SIZE - 1)]
}

#[inline]
fn vertical_region(
    ctx: &FrameCtx<'_>,
    py: f32,
    reflex_power: f32,
    reflex_gain: f32,
) -> Option<(bool, f32, f32, f32)> {
    let below = py > ctx.baseline_y;
    if below && ctx.down_amp <= 0.5 {
        return None;
    }
    let (elev, amp, reflex_att) = if !below {
        (ctx.baseline_y - py, ctx.up_amp, 1.0_f32)
    } else if ctx.is_symmetric {
        (py - ctx.baseline_y, ctx.down_amp, 1.0_f32)
    } else {
        let dist = py - ctx.baseline_y;
        let att = if ctx.is_reflex && ctx.down_amp > 1.0 {
            reflex_gain * (1.0 - (dist / ctx.down_amp).clamp(0.0, 1.0)).powf(reflex_power)
        } else {
            0.0
        };
        (dist, ctx.down_amp, att)
    };
    Some((below, elev, amp, reflex_att))
}

fn render_silk_wave_px(
    ctx: &FrameCtx<'_>,
    py: f32,
    freq_t: f32,
    front_v: f32,
    echo_v: f32,
    peak_v: f32,
    peak_a: f32,
) -> (f32, f32, f32, f32) {
    let Some((below, elev, amp, reflex_att)) = vertical_region(ctx, py, 1.4, 0.22) else {
        return (0.0, 0.0, 0.0, 0.0);
    };

    let h_front = (front_v * amp).max(1.0);
    let h_echo = (echo_v * amp).max(1.0);
    let rgb = sample_tinted_u8(ctx.lut, hybrid_grad_t(elev, h_front, amp), freq_t);

    let mut alpha = 0.0_f32;
    let mut red = 0.0_f32;
    let mut green = 0.0_f32;
    let mut blue = 0.0_f32;

    if elev <= h_echo {
        let ea = 0.28 * reflex_att;
        let er = ctx.lut.sample_u8(hybrid_grad_t(elev, h_echo, amp));
        red += f32::from(er[0]) * ea;
        green += f32::from(er[1]) * ea;
        blue += f32::from(er[2]) * ea;
        alpha = alpha.max(ea);
    } else if ctx.glow_k > 0.01 && !below {
        let g_echo =
            sample_glow_lut(ctx.glow_lut, (elev - h_echo) * (6.0 / 8.0)) * 0.20 * ctx.glow_k;
        let er = ctx.lut.sample_u8(echo_v);
        red += f32::from(er[0]) * g_echo;
        green += f32::from(er[1]) * g_echo;
        blue += f32::from(er[2]) * g_echo;
        alpha = alpha.max(g_echo);
    }

    if elev <= h_front {
        let fill = (0.35 + 0.45 * (elev / h_front)) * reflex_att;
        let ridge = smoothstep(1.25, 0.0, (elev - h_front).abs()) * reflex_att;
        let fa = fill.max(ridge);
        red = red * (1.0 - fa) + f32::from(rgb[0]) * fa + 45.0 * ridge;
        green = green * (1.0 - fa) + f32::from(rgb[1]) * fa + 45.0 * ridge;
        blue = blue * (1.0 - fa) + f32::from(rgb[2]) * fa + 45.0 * ridge;
        alpha = alpha.max(fa);
    } else if ctx.glow_k > 0.01 && (!below || ctx.is_symmetric) {
        let glow =
            sample_glow_lut(ctx.glow_lut, elev - h_front) * (0.45 + 0.25 * ctx.beat) * ctx.glow_k;
        let tip = ctx.lut.sample_u8(front_v);
        red += f32::from(tip[0]) * glow;
        green += f32::from(tip[1]) * glow;
        blue += f32::from(tip[2]) * glow;
        alpha = alpha.max(glow);
    }

    if ctx.is_reflex || ctx.is_symmetric {
        let h_line = smoothstep(1.2, 0.0, (py - ctx.baseline_y).abs()) * (0.45 + 0.30 * ctx.beat);
        if h_line > 0.01 {
            let base_c = ctx.lut.sample_u8(0.25);
            red += f32::from(base_c[0]) * h_line;
            green += f32::from(base_c[1]) * h_line;
            blue += f32::from(base_c[2]) * h_line;
            alpha = alpha.max(h_line);
        }
    }

    if !below && !matches!(ctx.peak_style, LinearPeakStyle::Off) && peak_a > 0.01 {
        let h_peak = (peak_v * amp).max(1.0);
        let p_line = smoothstep(1.2, 0.0, (elev - h_peak).abs()) * peak_a;
        if p_line > 0.01 {
            let pc = ctx.lut.sample_u8(peak_v);
            red = red * (1.0 - p_line) + f32::from(pc[0]) * p_line;
            green = green * (1.0 - p_line) + f32::from(pc[1]) * p_line;
            blue = blue * (1.0 - p_line) + f32::from(pc[2]) * p_line;
            alpha = alpha.max(p_line);
        }
    }

    (red, green, blue, alpha.clamp(0.0, 1.0))
}

fn render_pillar_px(
    ctx: &FrameCtx<'_>,
    py: f32,
    dx: f32,
    freq_t: f32,
    front_v: f32,
    peak_v: f32,
    peak_a: f32,
) -> (f32, f32, f32, f32) {
    let Some((below, elev, amp, reflex_att)) = vertical_region(ctx, py, 1.4, 0.22) else {
        return (0.0, 0.0, 0.0, 0.0);
    };

    let bar_h = (front_v * amp).max(1.5);
    let r_cap = ctx.half_bar_w.min(bar_h * 0.5);
    let seg_top = (bar_h - r_cap).max(0.0);
    let clamped_y = elev.clamp(0.0, seg_top);
    let d_cap = dx.hypot(elev - clamped_y) - r_cap;
    let d_base = (py - ctx.baseline_y).abs() - 0.5;
    let dist = smin_poly(d_cap, d_base, 3.5);

    let mut red = 0.0_f32;
    let mut green = 0.0_f32;
    let mut blue = 0.0_f32;
    let mut alpha = 0.0_f32;

    if dist <= 0.8 {
        let cov = smoothstep(0.8, -0.6, dist) * reflex_att;
        let rgb = sample_tinted_u8(ctx.lut, hybrid_grad_t(elev, bar_h, amp), freq_t);
        red = f32::from(rgb[0]) * cov;
        green = f32::from(rgb[1]) * cov;
        blue = f32::from(rgb[2]) * cov;
        alpha = cov;
    } else if ctx.glow_k > 0.01 && (!below || ctx.is_symmetric) {
        let gl = sample_glow_lut(ctx.glow_lut, dist * (6.0 / 4.5)) * 0.42 * ctx.glow_k;
        let rgb = ctx.lut.sample_u8(front_v);
        red = f32::from(rgb[0]) * gl;
        green = f32::from(rgb[1]) * gl;
        blue = f32::from(rgb[2]) * gl;
        alpha = gl;
    }

    if !below && matches!(ctx.peak_style, LinearPeakStyle::PeakLine) && peak_a > 0.01 {
        let h_peak = (peak_v * amp).max(1.5);
        let p_line = smoothstep(1.2, 0.0, (elev - h_peak).abs()) * peak_a;
        if p_line > 0.01 {
            let pc = ctx.lut.sample_u8(peak_v);
            red = red * (1.0 - p_line) + f32::from(pc[0]) * p_line;
            green = green * (1.0 - p_line) + f32::from(pc[1]) * p_line;
            blue = blue * (1.0 - p_line) + f32::from(pc[2]) * p_line;
            alpha = alpha.max(p_line);
        }
    } else if !below && !matches!(ctx.peak_style, LinearPeakStyle::Off) && peak_a > 0.01 {
        let py_peak = (peak_v * amp).max(2.0);
        let pc = ctx.lut.sample_u8(peak_v);
        if matches!(ctx.peak_style, LinearPeakStyle::GravityEmber) {
            let cap_dist = (dx - (ctx.half_bar_w - 1.0).max(0.5))
                .max(0.0)
                .hypot(elev - py_peak)
                - 1.0;
            let p_cov = smoothstep(0.8, -0.3, cap_dist) * peak_a;
            if p_cov > 0.01 {
                red = red * (1.0 - p_cov) + (f32::from(pc[0]) + 40.0) * p_cov;
                green = green * (1.0 - p_cov) + (f32::from(pc[1]) + 40.0) * p_cov;
                blue = blue * (1.0 - p_cov) + (f32::from(pc[2]) + 40.0) * p_cov;
                alpha = alpha.max(p_cov);
            }
        } else {
            let cap_dist = (dx - ctx.half_bar_w).max((elev - py_peak).abs() - 0.7);
            let p_cov = smoothstep(0.6, -0.3, cap_dist) * peak_a;
            if p_cov > 0.01 {
                red = red * (1.0 - p_cov) + f32::from(pc[0]) * p_cov;
                green = green * (1.0 - p_cov) + f32::from(pc[1]) * p_cov;
                blue = blue * (1.0 - p_cov) + f32::from(pc[2]) * p_cov;
                alpha = alpha.max(p_cov);
            }
        }
    }

    (red, green, blue, alpha.clamp(0.0, 1.0))
}

fn render_aurora_px(
    ctx: &FrameCtx<'_>,
    u: f32,
    py: f32,
    freq_t: f32,
    front_v: f32,
) -> (f32, f32, f32, f32) {
    let Some((_, elev, amp, reflex_att)) = vertical_region(ctx, py, 1.4, 0.22) else {
        return (0.0, 0.0, 0.0, 0.0);
    };

    let c1 = 0.5 + 0.5 * (u * 7.0 + ctx.elapsed * 0.35).sin();
    let c2 = 0.5 + 0.5 * (u * 11.0 - ctx.elapsed * 0.25 + 1.3).sin();
    let c3 = 0.5 + 0.5 * (u * 17.0 + ctx.elapsed * 0.45 + 2.7).sin();

    let reach = (0.18 + 0.65 * front_v + 0.15 * ctx.beat) * amp;
    let y_norm = (elev / reach.max(4.0)).max(0.0);
    let curtain = (-(y_norm.powf(1.8))).exp()
        * (0.45
            + 0.25 * c1 * (0.4 + ctx.low_e)
            + 0.20 * c2 * (0.4 + ctx.mid_e)
            + 0.15 * c3 * (0.4 + ctx.high_e))
        * (0.65 + 0.35 * ctx.glow_k)
        * reflex_att;

    let color_t = (y_norm * 0.7 + 0.3 * c2).clamp(0.0, 1.0);
    let rgb = sample_tinted_u8(ctx.lut, color_t, freq_t);
    let alpha = curtain.clamp(0.0, 1.0);
    (
        f32::from(rgb[0]) * alpha,
        f32::from(rgb[1]) * alpha,
        f32::from(rgb[2]) * alpha,
        alpha,
    )
}

fn render_led_px(
    ctx: &FrameCtx<'_>,
    py: f32,
    dx: f32,
    freq_t: f32,
    front_v: f32,
    peak_v: f32,
    peak_a: f32,
) -> (f32, f32, f32, f32) {
    if dx > ctx.half_bar_w + 0.5 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let Some((below, elev, amp, reflex_att)) = vertical_region(ctx, py, 1.4, 0.22) else {
        return (0.0, 0.0, 0.0, 0.0);
    };

    let cell_gap = (ctx.led_pitch_px - ctx.led_lit_px).max(0.0);
    let max_cells = ((amp + cell_gap) / ctx.led_pitch_px).floor().max(1.0);
    let total_h = max_cells * ctx.led_pitch_px - cell_gap;
    let margin = ((amp - total_h) * 0.5).max(0.0);
    let local_y = elev - margin;
    if local_y < 0.0 || local_y >= total_h {
        return (0.0, 0.0, 0.0, 0.0);
    }

    let cell_idx = (local_y / ctx.led_pitch_px).floor();
    let in_cell = local_y - cell_idx * ctx.led_pitch_px;
    let r_brick = 0.75_f32.min(ctx.half_bar_w.min(ctx.led_lit_px * 0.5));
    let d_brick = sd_round_box(
        dx,
        (in_cell - ctx.led_lit_px * 0.5).abs(),
        ctx.half_bar_w,
        ctx.led_lit_px * 0.5,
        r_brick,
    );
    let cov = smoothstep(0.5, -0.4, d_brick);
    if cov <= 0.01 {
        return (0.0, 0.0, 0.0, 0.0);
    }

    let lit_cells = (front_v * max_cells).round();
    #[expect(clippy::cast_precision_loss, reason = "BUF_H=212 is exact in f32")]
    let peak_cell = (peak_v * (ctx.n_seg * (amp / BUF_H as f32)))
        .floor()
        .min(max_cells - 1.0);

    let is_peak_cell = !below
        && !matches!(ctx.peak_style, LinearPeakStyle::Off)
        && peak_a > 0.01
        && (cell_idx - peak_cell).abs() < 0.5;

    if is_peak_cell {
        let pc = sample_tinted_u8(ctx.lut, peak_v, freq_t);
        let pa = peak_a * cov;
        return (
            f32::from(pc[0]) * pa,
            f32::from(pc[1]) * pa,
            f32::from(pc[2]) * pa,
            pa,
        );
    }

    if cell_idx < lit_cells {
        let cell_t = hybrid_grad_t(
            (cell_idx + 0.5) * ctx.led_pitch_px,
            lit_cells * ctx.led_pitch_px,
            amp,
        );
        let rgb = sample_tinted_u8(ctx.lut, cell_t, freq_t);
        let la = reflex_att * cov;
        let boost = (1.0 + 0.15 * ctx.glow_k) * la;
        return (
            (f32::from(rgb[0]) * boost).min(255.0),
            (f32::from(rgb[1]) * boost).min(255.0),
            (f32::from(rgb[2]) * boost).min(255.0),
            la,
        );
    }

    if !below {
        let ga = 0.35 * cov;
        return (
            f32::from(ctx.ghost_rgb[0]) * ga,
            f32::from(ctx.ghost_rgb[1]) * ga,
            f32::from(ctx.ghost_rgb[2]) * ga,
            ga,
        );
    }

    (0.0, 0.0, 0.0, 0.0)
}

#[inline]
fn smin_poly(a: f32, b: f32, k: f32) -> f32 {
    let h = (0.5 + 0.5 * (b - a) / k).clamp(0.0, 1.0);
    b + (a - b) * h - k * h * (1.0 - h)
}

#[inline]
fn sd_round_box(px: f32, py: f32, half_w: f32, half_h: f32, r: f32) -> f32 {
    let qx = px - (half_w - r);
    let qy = py - (half_h - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline]
fn sample_tinted_u8(lut: &GradientLut, t: f32, freq_t: f32) -> [u8; 3] {
    blend_rgb(lut.sample_u8(t), lut.sample_u8(1.0), 0.15 * freq_t)
}

#[inline]
fn avg_range(vals: &[f32; ERB_BAND_COUNT], start: usize, end: usize) -> f32 {
    let mut sum = 0.0_f32;
    let count = end.saturating_sub(start).max(1);
    for &val in &vals[start..end.min(ERB_BAND_COUNT)] {
        sum += val;
    }
    #[expect(clippy::cast_precision_loss, reason = "count <= 24")]
    {
        sum / count as f32
    }
}

#[inline]
fn blend_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let tc = t.clamp(0.0, 1.0);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "blended byte channels are in 0.0..=255.0"
    )]
    [
        (f32::from(a[0]) + (f32::from(b[0]) - f32::from(a[0])) * tc).round() as u8,
        (f32::from(a[1]) + (f32::from(b[1]) - f32::from(a[1])) * tc).round() as u8,
        (f32::from(a[2]) + (f32::from(b[2]) - f32::from(a[2])) * tc).round() as u8,
    ]
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn premul_pixel(red: f32, green: f32, blue: f32, alpha: f32) -> Rgba8Pixel {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0..=255 before cast"
    )]
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    let max_rgb = f32::from(a);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0..=max_rgb <= 255 before cast"
    )]
    Rgba8Pixel {
        r: red.clamp(0.0, max_rgb).round() as u8,
        g: green.clamp(0.0, max_rgb).round() as u8,
        b: blue.clamp(0.0, max_rgb).round() as u8,
        a,
    }
}

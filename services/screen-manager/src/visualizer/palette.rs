//! Perceptual OKLCH palette vibrancy remapping and pre-baked Oklab gradient LUTs.
//!
//! Converts Material 3 dark-theme album-art accents into luminous, hue-preserving
//! jewel tones on the CPU whenever the track palette or vibrancy setting changes,
//! incurring zero per-frame GPU cost.

/// Number of entries in the CPU Oklab gradient lookup table.
pub const GRADIENT_LUT_SIZE: usize = 64;

/// Number of entries uploaded to the GLES 3.1 fragment shader (`uniform vec3 u_grad[16]`).
pub const GPU_GRADIENT_STOPS: usize = 16;

/// Theme-derived RGB color stops for the Radial visualizers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RadialPalette {
    /// Inner-most hub base color (`t = 0.0`).
    pub base: [u8; 3],
    /// Lower-mid body color (`t = 0.35`).
    pub mid: [u8; 3],
    /// Upper-high crest color (`t = 0.72`).
    pub high: [u8; 3],
    /// Outer peak / tip accent color (`t = 1.0`).
    pub tip: [u8; 3],
}

impl Default for RadialPalette {
    fn default() -> Self {
        Self {
            base: [0x07, 0x3C, 0x4D],
            mid: [0x00, 0xC8, 0xFF],
            high: [0x70, 0xE1, 0xFF],
            tip: [0xFF, 0x33, 0x44],
        }
    }
}

/// Pre-baked Oklab-interpolated gradient tables for both CPU LUT and GPU shader paths.
#[derive(Debug, Clone, PartialEq)]
pub struct GradientLut {
    /// 64-entry sRGB `u8` LUT (`0` = inner hub base, `63` = outer peak tip).
    pub cpu_rgb: [[u8; 3]; GRADIENT_LUT_SIZE],
    /// 16-entry normalized sRGB `[0.0..=1.0]` stops for `uniform vec3 u_grad[16]`.
    pub gpu_rgb: [[f32; 3]; GPU_GRADIENT_STOPS],
}

impl GradientLut {
    /// Builds a perceptual Oklab-interpolated gradient LUT from `palette` and `vibrancy`.
    #[must_use]
    pub fn from_palette(palette: RadialPalette, vibrancy: f32) -> Self {
        let remapped = remap_palette_oklch(palette, vibrancy);
        let stops: [(f32, Oklab); 4] = [
            (0.00, srgb_u8_to_oklab(remapped.base)),
            (0.35, srgb_u8_to_oklab(remapped.mid)),
            (0.72, srgb_u8_to_oklab(remapped.high)),
            (1.00, srgb_u8_to_oklab(remapped.tip)),
        ];

        let mut cpu_rgb = [[0_u8; 3]; GRADIENT_LUT_SIZE];
        for (i, dst) in cpu_rgb.iter_mut().enumerate() {
            #[expect(
                clippy::cast_precision_loss,
                reason = "i is in 0..64 which is exact in f32"
            )]
            let t = i as f32 / (GRADIENT_LUT_SIZE - 1) as f32;
            let lab = sample_oklab_stops(&stops, t);
            *dst = oklab_to_srgb_u8(lab);
        }

        let mut gpu_rgb = [[0.0_f32; 3]; GPU_GRADIENT_STOPS];
        for (i, dst) in gpu_rgb.iter_mut().enumerate() {
            #[expect(
                clippy::cast_precision_loss,
                reason = "i is in 0..16 which is exact in f32"
            )]
            let t = i as f32 / (GPU_GRADIENT_STOPS - 1) as f32;
            let lab = sample_oklab_stops(&stops, t);
            *dst = oklab_to_srgb_f32(lab);
        }

        Self { cpu_rgb, gpu_rgb }
    }

    /// Samples the 64-entry CPU RGB LUT at normalized `t` (`0.0` = base, `1.0` = tip).
    #[must_use]
    #[inline]
    pub fn sample_u8(&self, t: f32) -> [u8; 3] {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "clamped to 0..=63 before cast"
        )]
        let idx = (t.clamp(0.0, 1.0) * (GRADIENT_LUT_SIZE - 1) as f32).round() as usize;
        self.cpu_rgb[idx.min(GRADIENT_LUT_SIZE - 1)]
    }
}

/// Remaps a Material 3 dark-theme [`RadialPalette`] in OKLCH to recover vibrant, multi-hue
/// jewel tones while keeping the primary seed hue as the anchor and keeping monochrome covers neutral.
///
/// `vibrancy`: `0.0` = faithful M3 dark roles, `1.0` = luminous multi-hue jewel tones, `1.5` = vivid neon.
#[must_use]
pub fn remap_palette_oklch(palette: RadialPalette, vibrancy: f32) -> RadialPalette {
    let v = if vibrancy.is_finite() {
        vibrancy.clamp(0.0, 1.5)
    } else {
        1.0
    };
    if v <= 1e-4 {
        return palette;
    }

    // Material 3 dark schemes (SchemeTonalSpot) place base/mid/high on nearly the same hue.
    // Fan out mid (+40°), high (+95°), and tip (+155°) in OKLCH so every visualizer sweeps
    // through rich harmonic colors anchored to the album art / theme seed hue.
    RadialPalette {
        base: remap_stop_oklch(palette.base, 0.44, 0.0, v),
        mid: remap_stop_oklch(palette.mid, 0.64, 40.0_f32.to_radians(), v),
        high: remap_stop_oklch(palette.high, 0.74, 95.0_f32.to_radians(), v),
        tip: remap_stop_oklch(palette.tip, 0.82, 155.0_f32.to_radians(), v),
    }
}

fn remap_stop_oklch(rgb: [u8; 3], target_l: f32, hue_shift_rad: f32, vibrancy: f32) -> [u8; 3] {
    let lab = srgb_u8_to_oklab(rgb);
    let chroma = lab.a.hypot(lab.b);
    let l_blend = vibrancy.min(1.0);
    let l_new = lab.l + l_blend * (target_l - lab.l);

    // Preserve achromatic/grayscale album covers without injecting synthetic color.
    if chroma <= 0.015 {
        return oklab_to_srgb_u8(Oklab {
            l: l_new,
            a: lab.a,
            b: lab.b,
        });
    }

    let hue = lab.b.atan2(lab.a) + hue_shift_rad * l_blend;
    let c_desired = (chroma * (1.0 + 1.2 * vibrancy)).max(0.18 * vibrancy);
    let c_clamped = clamp_oklch_chroma_to_srgb(l_new, c_desired, hue);
    oklab_to_srgb_u8(Oklab {
        l: l_new,
        a: c_clamped * hue.cos(),
        b: c_clamped * hue.sin(),
    })
}

/// Binary-searches OKLCH chroma in 16 steps back inside the sRGB gamut at fixed `(l, hue)`
/// to guarantee zero hue shift (`ΔH = 0`).
fn clamp_oklch_chroma_to_srgb(l: f32, c_max: f32, hue: f32) -> f32 {
    let cos_h = hue.cos();
    let sin_h = hue.sin();
    if is_in_srgb_gamut(Oklab {
        l,
        a: c_max * cos_h,
        b: c_max * sin_h,
    }) {
        return c_max;
    }

    let mut lo = 0.0_f32;
    let mut hi = c_max;
    for _ in 0..16 {
        let mid = f32::midpoint(lo, hi);
        if is_in_srgb_gamut(Oklab {
            l,
            a: mid * cos_h,
            b: mid * sin_h,
        }) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

#[derive(Debug, Clone, Copy)]
struct Oklab {
    l: f32,
    a: f32,
    b: f32,
}

fn sample_oklab_stops(stops: &[(f32, Oklab); 4], t: f32) -> Oklab {
    let tc = t.clamp(0.0, 1.0);
    for pair in stops.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if tc <= t1 {
            let local = ((tc - t0) / (t1 - t0)).clamp(0.0, 1.0);
            return Oklab {
                l: c0.l + (c1.l - c0.l) * local,
                a: c0.a + (c1.a - c0.a) * local,
                b: c0.b + (c1.b - c0.b) * local,
            };
        }
    }
    stops[3].1
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_u8_to_oklab(rgb: [u8; 3]) -> Oklab {
    let red = srgb_to_linear(f32::from(rgb[0]) / 255.0);
    let green = srgb_to_linear(f32::from(rgb[1]) / 255.0);
    let blue = srgb_to_linear(f32::from(rgb[2]) / 255.0);

    let l = 0.412_221_46 * red + 0.536_332_55 * green + 0.051_445_995 * blue;
    let m = 0.211_903_5 * red + 0.680_699_5 * green + 0.107_396_96 * blue;
    let s = 0.088_302_46 * red + 0.281_718_85 * green + 0.629_978_7 * blue;

    let l_ = l.cbrt();
    let m_ = m.cbrt();
    let s_ = s.cbrt();

    Oklab {
        l: 0.210_454_26 * l_ + 0.793_617_8 * m_ - 0.004_072_047 * s_,
        a: 1.977_998_5 * l_ - 2.428_592_2 * m_ + 0.450_593_7 * s_,
        b: 0.025_904_037 * l_ + 0.782_771_77 * m_ - 0.808_675_77 * s_,
    }
}

fn oklab_to_linear_srgb(lab: Oklab) -> [f32; 3] {
    let l_ = lab.l + 0.396_337_78 * lab.a + 0.215_803_76 * lab.b;
    let m_ = lab.l - 0.105_561_346 * lab.a - 0.063_854_17 * lab.b;
    let s_ = lab.l - 0.089_484_18 * lab.a - 1.291_485_5 * lab.b;

    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;

    [
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
        -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ]
}

fn is_in_srgb_gamut(lab: Oklab) -> bool {
    let [r, g, b] = oklab_to_linear_srgb(lab);
    (-0.0005..=1.0005).contains(&r)
        && (-0.0005..=1.0005).contains(&g)
        && (-0.0005..=1.0005).contains(&b)
}

fn oklab_to_srgb_f32(lab: Oklab) -> [f32; 3] {
    let [r, g, b] = oklab_to_linear_srgb(lab);
    [linear_to_srgb(r), linear_to_srgb(g), linear_to_srgb(b)]
}

fn oklab_to_srgb_u8(lab: Oklab) -> [u8; 3] {
    let [r, g, b] = oklab_to_srgb_f32(lab);
    [unit_to_u8(r), unit_to_u8(g), unit_to_u8(b)]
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

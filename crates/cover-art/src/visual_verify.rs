//! Stage 5: Pure-Rust perceptual visual identity verifier for Bluetooth cover art.
//!
//! Verifies whether a high-resolution web candidate is the *same picture* as
//! a 200x200 Bluetooth BIP reference image using:
//! 1. Uniform letterbox/pillarbox border trimming
//! 2. Minimalist detail/entropy gate
//! 3. `0%` / `4%` symmetric framing inset + `±2 px` translation alignment
//! 4. Trimmed 8x8 patch `L`-channel SSIM + Oklab color & chroma distance (best 54/64 patches)
//! 5. Joint structure + color acceptance gate

use std::cmp::Ordering;

use image::imageops::FilterType;
use image::{DynamicImage, RgbImage};

const CANVAS_DIM: u32 = 64;
const PATCH_DIM: usize = 8;
const NUM_PATCHES: usize = 64;
const RETAINED_PATCHES: usize = 54; // Best 85% (54 of 64 patches)

const MIN_GRADIENT: f64 = 1.5;
const MIN_STD_DEV: f64 = 12.0;

const MIN_TRIM_SSIM: f64 = 0.88;
const MIN_P20_SSIM: f64 = 0.70;
const MAX_TRIM_OKLAB: f64 = 0.06;
const MAX_TRIM_CHROMA: f64 = 0.045;

/// Outcome of Stage 5 perceptual verification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VisualVerifyOutcome {
    /// Web candidate visually matches the Bluetooth reference.
    Accepted(VisualVerifyMetrics),
    /// Web candidate visually differs (recolored edition, B&W, wrong cover).
    Rejected(VisualVerifyMetrics),
    /// Bluetooth reference is too flat/minimalist to safely distinguish covers.
    SkippedLowDetail {
        /// Mean adjacent-pixel gradient on 64x64 grayscale.
        grad: f64,
        /// Intensity standard deviation on 64x64 grayscale.
        std: f64,
    },
}

impl VisualVerifyOutcome {
    /// Returns `true` if the candidate passed the joint acceptance gate.
    #[must_use]
    pub const fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted(_))
    }
}

/// Quantitative similarity metrics from the best-aligned comparison.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VisualVerifyMetrics {
    /// Mean adjacent-pixel gradient of the 64x64 grayscale BT reference.
    pub detail_grad: f64,
    /// Intensity standard deviation of the 64x64 grayscale BT reference.
    pub detail_std: f64,
    /// Mean luminance SSIM over the best 54 of 64 patches.
    pub trim_ssim: f64,
    /// 20th-percentile patch luminance SSIM across all 64 patches.
    pub p20_ssim: f64,
    /// Mean Oklab `ΔE` over the best 54 of 64 patches.
    pub trim_oklab: f64,
    /// Mean Oklab chroma `ΔE_chroma` over the best 54 of 64 patches.
    pub trim_chroma: f64,
}

/// Verifies whether `web_candidate` is visually the same cover art as `bt_reference`.
#[must_use]
pub fn verify_cover_match(
    bt_reference: &DynamicImage,
    web_candidate: &DynamicImage,
) -> VisualVerifyOutcome {
    let bt_rgb = trim_uniform_borders(&bt_reference.to_rgb8());
    let (detail_grad, detail_std) = compute_detail_metrics(&bt_rgb);
    if detail_grad < MIN_GRADIENT || detail_std < MIN_STD_DEV {
        return VisualVerifyOutcome::SkippedLowDetail {
            grad: detail_grad,
            std: detail_std,
        };
    }

    let bt_64 = image::imageops::resize(&bt_rgb, CANVAS_DIM, CANVAS_DIM, FilterType::Triangle);
    let bt_oklab = to_oklab_grid(&bt_64);

    let cand_rgb = trim_uniform_borders(&web_candidate.to_rgb8());
    let mut best: Option<VisualVerifyMetrics> = None;

    for inset_pct in [0.0_f64, 0.04_f64] {
        let inset_cand = apply_symmetric_inset(&cand_rgb, inset_pct);
        let cand_64 =
            image::imageops::resize(&inset_cand, CANVAS_DIM, CANVAS_DIM, FilterType::Triangle);
        let cand_oklab = to_oklab_grid(&cand_64);

        for dy in -2_isize..=2 {
            for dx in -2_isize..=2 {
                let metrics =
                    evaluate_patches(detail_grad, detail_std, &bt_oklab, &cand_oklab, dx, dy);

                let is_better = best.is_none_or(|b| {
                    let cur_pass = passes_gate(&metrics);
                    let best_pass = passes_gate(&b);
                    (cur_pass && !best_pass)
                        || (cur_pass == best_pass && metrics.trim_ssim > b.trim_ssim)
                });
                if is_better {
                    best = Some(metrics);
                }
            }
        }
    }

    let Some(metrics) = best else {
        unreachable!("at least one alignment evaluated")
    };
    if passes_gate(&metrics) {
        VisualVerifyOutcome::Accepted(metrics)
    } else {
        VisualVerifyOutcome::Rejected(metrics)
    }
}

const fn passes_gate(m: &VisualVerifyMetrics) -> bool {
    m.trim_ssim >= MIN_TRIM_SSIM
        && m.p20_ssim >= MIN_P20_SSIM
        && m.trim_oklab <= MAX_TRIM_OKLAB
        && m.trim_chroma <= MAX_TRIM_CHROMA
}

fn trim_uniform_borders(img: &RgbImage) -> RgbImage {
    let (w, h) = img.dimensions();
    if w < 16 || h < 16 {
        return img.clone();
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0.28 * dimension is strictly non-negative and <= dimension"
    )]
    let max_trim_x = ((f64::from(w) * 0.28) as u32).min(w / 3);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0.28 * dimension is strictly non-negative and <= dimension"
    )]
    let max_trim_y = ((f64::from(h) * 0.28) as u32).min(h / 3);

    let top_ref = row_mean(img, 0);
    let mut top = 0;
    while top < max_trim_y && is_uniform_row(img, top, top_ref) {
        top += 1;
    }

    let bot_ref = row_mean(img, h - 1);
    let mut bottom = h;
    while h - bottom < max_trim_y && bottom > top + 1 && is_uniform_row(img, bottom - 1, bot_ref) {
        bottom -= 1;
    }

    let left_ref = col_mean(img, 0);
    let mut left = 0;
    while left < max_trim_x && is_uniform_col(img, left, left_ref) {
        left += 1;
    }

    let right_ref = col_mean(img, w - 1);
    let mut right = w;
    while w - right < max_trim_x && right > left + 1 && is_uniform_col(img, right - 1, right_ref) {
        right -= 1;
    }

    let new_w = right.saturating_sub(left);
    let new_h = bottom.saturating_sub(top);
    if new_w * 10 <= w * 4 || new_h * 10 <= h * 4 || (new_w == w && new_h == h) {
        return img.clone();
    }

    image::imageops::crop_imm(img, left, top, new_w, new_h).to_image()
}

fn luma_u8(pixel: image::Rgb<u8>) -> f64 {
    0.2126 * f64::from(pixel[0]) + 0.7152 * f64::from(pixel[1]) + 0.0722 * f64::from(pixel[2])
}

fn row_mean(img: &RgbImage, y: u32) -> f64 {
    let w = img.width();
    let sum: f64 = (0..w).map(|x| luma_u8(*img.get_pixel(x, y))).sum();
    sum / f64::from(w)
}

fn col_mean(img: &RgbImage, x: u32) -> f64 {
    let h = img.height();
    let sum: f64 = (0..h).map(|y| luma_u8(*img.get_pixel(x, y))).sum();
    sum / f64::from(h)
}

fn is_uniform_row(img: &RgbImage, y: u32, edge_mean: f64) -> bool {
    let w = img.width();
    let mean = row_mean(img, y);
    if (mean - edge_mean).abs() > 10.0 {
        return false;
    }
    let var: f64 = (0..w)
        .map(|x| {
            let d = luma_u8(*img.get_pixel(x, y)) - mean;
            d * d
        })
        .sum::<f64>()
        / f64::from(w);
    var.sqrt() < 6.0
}

fn is_uniform_col(img: &RgbImage, x: u32, edge_mean: f64) -> bool {
    let h = img.height();
    let mean = col_mean(img, x);
    if (mean - edge_mean).abs() > 10.0 {
        return false;
    }
    let var: f64 = (0..h)
        .map(|y| {
            let d = luma_u8(*img.get_pixel(x, y)) - mean;
            d * d
        })
        .sum::<f64>()
        / f64::from(h);
    var.sqrt() < 6.0
}

fn compute_detail_metrics(rgb: &RgbImage) -> (f64, f64) {
    let resized = image::imageops::resize(rgb, CANVAS_DIM, CANVAS_DIM, FilterType::Triangle);
    let mut gray = vec![0.0_f64; (CANVAS_DIM * CANVAS_DIM) as usize];
    let mut sum = 0.0;
    for y in 0..CANVAS_DIM {
        for x in 0..CANVAS_DIM {
            let l = luma_u8(*resized.get_pixel(x, y));
            gray[(y * CANVAS_DIM + x) as usize] = l;
            sum += l;
        }
    }
    let n = gray.len() as f64;
    let mean = sum / n;
    let var = gray
        .iter()
        .map(|&v| {
            let d = v - mean;
            d * d
        })
        .sum::<f64>()
        / n;
    let std = var.sqrt();

    let mut edge_sum = 0.0;
    let mut edge_count = 0_usize;
    let dim = CANVAS_DIM as usize;
    for y in 0..dim {
        for x in 0..dim {
            let cur = gray[y * dim + x];
            if x + 1 < dim {
                edge_sum += (gray[y * dim + (x + 1)] - cur).abs();
                edge_count += 1;
            }
            if y + 1 < dim {
                edge_sum += (gray[(y + 1) * dim + x] - cur).abs();
                edge_count += 1;
            }
        }
    }
    let mean_gradient = if edge_count > 0 {
        edge_sum / edge_count as f64
    } else {
        0.0
    };
    (mean_gradient, std)
}

fn apply_symmetric_inset(img: &RgbImage, inset_pct: f64) -> RgbImage {
    if inset_pct <= 0.0 {
        return img.clone();
    }
    let (w, h) = img.dimensions();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "inset_pct is in [0.0, 0.04], so dx and dy are non-negative and <= w, h"
    )]
    let (dx, dy) = (
        (f64::from(w) * inset_pct).round() as u32,
        (f64::from(h) * inset_pct).round() as u32,
    );
    let new_w = w.saturating_sub(dx * 2);
    let new_h = h.saturating_sub(dy * 2);
    if new_w < 16 || new_h < 16 {
        return img.clone();
    }
    image::imageops::crop_imm(img, dx, dy, new_w, new_h).to_image()
}

#[derive(Clone, Copy, Default)]
struct OklabPixel {
    l: f64,
    a: f64,
    b: f64,
}

fn srgb_to_linear(u: u8) -> f64 {
    let c = f64::from(u) / 255.0;
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn rgb_to_oklab(pixel: image::Rgb<u8>) -> OklabPixel {
    let lin_r = srgb_to_linear(pixel[0]);
    let lin_g = srgb_to_linear(pixel[1]);
    let lin_b = srgb_to_linear(pixel[2]);

    let cone_l = 0.412_221_470_8 * lin_r + 0.536_332_536_3 * lin_g + 0.051_445_992_9 * lin_b;
    let cone_m = 0.211_903_498_2 * lin_r + 0.680_699_545_1 * lin_g + 0.107_396_956_6 * lin_b;
    let cone_s = 0.088_302_461_9 * lin_r + 0.281_718_837_6 * lin_g + 0.629_978_700_5 * lin_b;

    let cbrt_l = cone_l.cbrt();
    let cbrt_m = cone_m.cbrt();
    let cbrt_s = cone_s.cbrt();

    OklabPixel {
        l: 0.210_454_255_3 * cbrt_l + 0.793_617_785_0 * cbrt_m - 0.004_072_046_8 * cbrt_s,
        a: 1.977_998_495_1 * cbrt_l - 2.428_592_205_0 * cbrt_m + 0.450_593_709_9 * cbrt_s,
        b: 0.025_904_037_1 * cbrt_l + 0.782_771_766_2 * cbrt_m - 0.808_675_766_0 * cbrt_s,
    }
}

fn to_oklab_grid(img: &RgbImage) -> Vec<OklabPixel> {
    let mut out = Vec::with_capacity((CANVAS_DIM * CANVAS_DIM) as usize);
    for y in 0..CANVAS_DIM {
        for x in 0..CANVAS_DIM {
            out.push(rgb_to_oklab(*img.get_pixel(x, y)));
        }
    }
    out
}

fn evaluate_patches(
    detail_grad: f64,
    detail_std: f64,
    bt: &[OklabPixel],
    cand: &[OklabPixel],
    shift_x: isize,
    shift_y: isize,
) -> VisualVerifyMetrics {
    const C1: f64 = 0.01 * 0.01;
    const C2: f64 = 0.03 * 0.03;

    struct PatchMetrics {
        ssim: f64,
        oklab: f64,
        chroma: f64,
    }

    let mut patches = Vec::with_capacity(NUM_PATCHES);

    let dim = CANVAS_DIM as usize;
    let max_coord = dim.cast_signed() - 1;
    for py in 0..8_usize {
        for px in 0..8_usize {
            let mut sum_x = 0.0;
            let mut sum_y = 0.0;
            let mut oklab_err_sum = 0.0;
            let mut chroma_err_sum = 0.0;

            for dy in 0..PATCH_DIM {
                let y = py * PATCH_DIM + dy;
                let row = y * dim;
                let sy = (y.cast_signed() + shift_y)
                    .clamp(0, max_coord)
                    .cast_unsigned();
                let cand_row = sy * dim;
                for dx in 0..PATCH_DIM {
                    let x = px * PATCH_DIM + dx;
                    let sx = (x.cast_signed() + shift_x)
                        .clamp(0, max_coord)
                        .cast_unsigned();
                    let p1 = bt[row + x];
                    let p2 = cand[cand_row + sx];
                    sum_x += p1.l;
                    sum_y += p2.l;
                    let dl = p1.l - p2.l;
                    let da = p1.a - p2.a;
                    let db = p1.b - p2.b;
                    oklab_err_sum += (dl * dl + da * da + db * db).sqrt();
                    chroma_err_sum += (da * da + db * db).sqrt();
                }
            }

            let n = (PATCH_DIM * PATCH_DIM) as f64;
            let mu_x = sum_x / n;
            let mu_y = sum_y / n;

            let mut var_x = 0.0;
            let mut var_y = 0.0;
            let mut cov = 0.0;
            for dy in 0..PATCH_DIM {
                let y = py * PATCH_DIM + dy;
                let row = y * dim;
                let sy = (y.cast_signed() + shift_y)
                    .clamp(0, max_coord)
                    .cast_unsigned();
                let cand_row = sy * dim;
                for dx in 0..PATCH_DIM {
                    let x = px * PATCH_DIM + dx;
                    let sx = (x.cast_signed() + shift_x)
                        .clamp(0, max_coord)
                        .cast_unsigned();
                    let diff_x = bt[row + x].l - mu_x;
                    let diff_y = cand[cand_row + sx].l - mu_y;
                    var_x += diff_x * diff_x;
                    var_y += diff_y * diff_y;
                    cov += diff_x * diff_y;
                }
            }
            var_x /= n;
            var_y /= n;
            cov /= n;

            let num = (2.0 * mu_x * mu_y + C1) * (2.0 * cov + C2);
            let den = (mu_x * mu_x + mu_y * mu_y + C1) * (var_x + var_y + C2);
            let ssim = if den > 0.0 { num / den } else { 1.0 };

            patches.push(PatchMetrics {
                ssim,
                oklab: oklab_err_sum / n,
                chroma: chroma_err_sum / n,
            });
        }
    }

    let mut ssims_sorted: Vec<f64> = patches.iter().map(|p| p.ssim).collect();
    ssims_sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    // 20th percentile of 64 patches (ascending index 12)
    let p20_ssim = ssims_sorted[12];

    // Rank patches jointly by structure + Oklab color degradation so the worst
    // 10 patches are dropped from the *same* subset for both structure and color.
    patches.sort_by(|a, b| {
        let deg_a = (1.0 - a.ssim).max(0.0) + a.oklab / 0.06;
        let deg_b = (1.0 - b.ssim).max(0.0) + b.oklab / 0.06;
        deg_a.partial_cmp(&deg_b).unwrap_or(Ordering::Equal)
    });
    let retained = &patches[..RETAINED_PATCHES];
    let trim_ssim = retained.iter().map(|p| p.ssim).sum::<f64>() / RETAINED_PATCHES as f64;
    let trim_oklab = retained.iter().map(|p| p.oklab).sum::<f64>() / RETAINED_PATCHES as f64;
    let trim_chroma = retained.iter().map(|p| p.chroma).sum::<f64>() / RETAINED_PATCHES as f64;

    VisualVerifyMetrics {
        detail_grad,
        detail_std,
        trim_ssim,
        p20_ssim,
        trim_oklab,
        trim_chroma,
    }
}

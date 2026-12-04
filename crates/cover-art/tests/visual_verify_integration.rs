//! Integration tests for Stage 5 perceptual visual verification (200px BT vs 600px web).

use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, Rgb, RgbImage};
use speaker_cover_art::{VisualVerifyOutcome, verify_cover_match};

#[expect(
    clippy::cast_sign_loss,
    reason = "clamped synthetic test pixel values are in [0.0, 255.0]"
)]
fn make_detailed_cover(dim: u32, hue_rotate: bool, grayscale: bool, alt_pattern: bool) -> RgbImage {
    let mut img = RgbImage::new(dim, dim);
    for y in 0..dim {
        for x in 0..dim {
            let fx = f64::from(x) / f64::from(dim);
            let fy = f64::from(y) / f64::from(dim);
            let (mut r, mut g, mut b) = if alt_pattern {
                let checker = ((x / (dim / 8).max(1)) + (y / (dim / 8).max(1))).is_multiple_of(2);
                if checker {
                    (20_u8, 180_u8, 220_u8)
                } else {
                    (230_u8, 70_u8, 30_u8)
                }
            } else {
                let diag = ((fx * 3.0).sin() * 0.5 + 0.5) * 200.0 + 30.0;
                let ring = (((fx - 0.5).powi(2) + (fy - 0.5).powi(2)).sqrt() * 14.0).cos() * 60.0;
                let r = (diag + ring).clamp(0.0, 255.0) as u8;
                let g = ((1.0 - fy) * 180.0 + 30.0).clamp(0.0, 255.0) as u8;
                let b = (fx * 210.0 + 20.0).clamp(0.0, 255.0) as u8;
                (r, g, b)
            };

            if hue_rotate {
                std::mem::swap(&mut r, &mut b);
                r = r.saturating_add(30);
            }
            if grayscale {
                let l = (0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b)) as u8;
                r = l;
                g = l;
                b = l;
            }
            img.put_pixel(x, y, Rgb([r, g, b]));
        }
    }
    img
}

fn jpeg_roundtrip(img: &RgbImage, quality: u8) -> DynamicImage {
    let mut buf = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut buf, quality);
    enc.encode_image(img).expect("encode jpeg");
    image::load_from_memory(&buf).expect("decode jpeg")
}

#[test]
fn accepts_identical_warm_shift_crop_badge_and_letterbox() {
    let hi_res = make_detailed_cover(600, false, false, false);
    let bt_200 = jpeg_roundtrip(
        &image::imageops::resize(&hi_res, 200, 200, image::imageops::FilterType::Triangle),
        50,
    );
    let hi_dyn = DynamicImage::ImageRgb8(hi_res.clone());

    // 1. Identical cover (compression + resize only)
    assert!(verify_cover_match(&bt_200, &hi_dyn).is_accepted());

    // 2. Slight Display P3/sRGB warm grading shift
    let mut warm = hi_res.clone();
    for p in warm.pixels_mut() {
        p[0] = p[0].saturating_add(5);
        p[2] = p[2].saturating_sub(4);
    }
    assert!(verify_cover_match(&bt_200, &DynamicImage::ImageRgb8(warm)).is_accepted());

    // 3. 4% symmetric border crop mismatch
    let cropped = image::imageops::crop_imm(&hi_res, 24, 24, 552, 552).to_image();
    assert!(verify_cover_match(&bt_200, &DynamicImage::ImageRgb8(cropped)).is_accepted());

    // 4. Parental Advisory corner badge (~14% x 9% white box in bottom-right)
    let mut badged = hi_res.clone();
    for y in 540..595 {
        for x in 505..595 {
            badged.put_pixel(x, y, Rgb([250, 250, 250]));
        }
    }
    assert!(verify_cover_match(&bt_200, &DynamicImage::ImageRgb8(badged)).is_accepted());

    // 5. Letterbox bars on BT reference
    let mut letterboxed = RgbImage::from_pixel(200, 240, Rgb([0, 0, 0]));
    let bt_rgb = bt_200.to_rgb8();
    image::imageops::overlay(&mut letterboxed, &bt_rgb, 0, 20);
    assert!(verify_cover_match(&DynamicImage::ImageRgb8(letterboxed), &hi_dyn).is_accepted());
}

#[test]
fn rejects_recolored_monochrome_different_and_blocks_minimalist() {
    let hi_res = make_detailed_cover(600, false, false, false);
    let bt_200 = jpeg_roundtrip(
        &image::imageops::resize(&hi_res, 200, 200, image::imageops::FilterType::Triangle),
        50,
    );

    // 1. Recolored Deluxe Edition
    let recolored = DynamicImage::ImageRgb8(make_detailed_cover(600, true, false, false));
    assert!(matches!(
        verify_cover_match(&bt_200, &recolored),
        VisualVerifyOutcome::Rejected(_)
    ));

    // 2. Monochrome B&W variant vs full-color
    let mono = DynamicImage::ImageRgb8(make_detailed_cover(600, false, true, false));
    assert!(matches!(
        verify_cover_match(&bt_200, &mono),
        VisualVerifyOutcome::Rejected(_)
    ));

    // 3. Completely different album cover
    let different = DynamicImage::ImageRgb8(make_detailed_cover(600, false, false, true));
    assert!(matches!(
        verify_cover_match(&bt_200, &different),
        VisualVerifyOutcome::Rejected(_)
    ));

    // 4. Two dark minimalist covers -> blocked by detail gate
    let dark_1 = DynamicImage::ImageRgb8(RgbImage::from_pixel(200, 200, Rgb([10, 10, 12])));
    let dark_2 = DynamicImage::ImageRgb8(RgbImage::from_pixel(600, 600, Rgb([11, 11, 13])));
    let _ = Cursor::new(Vec::<u8>::new());
    assert!(matches!(
        verify_cover_match(&dark_1, &dark_2),
        VisualVerifyOutcome::SkippedLowDetail { .. }
    ));
}

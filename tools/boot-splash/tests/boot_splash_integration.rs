//! Integration tests for the `boot-splash` framebuffer renderer.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use boot_splash::{
    BG_RGB, FramebufferFormat, FramebufferInfo, is_vc4_fb, open_and_draw, pack_rgb565,
    pack_xrgb8888, render_splash,
};

struct UniqueTempDir(PathBuf);

impl UniqueTempDir {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create unique temp dir");
        Self(dir)
    }
}

impl Drop for UniqueTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn rgb565_renders_background_and_emblem() {
    let info = FramebufferInfo {
        width: 800,
        height: 480,
        stride_bytes: 1600,
        format: FramebufferFormat::Rgb565,
    };
    let mut buf = vec![0xFFu8; info.required_len()];
    render_splash(&mut buf, &info);

    let bg = pack_rgb565(BG_RGB.0, BG_RGB.1, BG_RGB.2);
    assert_eq!(&buf[0..2], &bg);

    let mut non_bg = 0usize;
    for y in 43..363 {
        for x in 240..560 {
            let off = y * 1600 + x * 2;
            if buf[off..off + 2] != bg {
                non_bg += 1;
            }
        }
    }
    assert!(
        non_bg > 5_000,
        "expected emblem pixels in 320x320 region, got {non_bg}"
    );
}

#[test]
fn xrgb8888_renders_background_and_emblem() {
    let info = FramebufferInfo {
        width: 800,
        height: 480,
        stride_bytes: 3200,
        format: FramebufferFormat::Xrgb8888,
    };
    let mut buf = vec![0u8; info.required_len()];
    render_splash(&mut buf, &info);

    let bg = pack_xrgb8888(BG_RGB.0, BG_RGB.1, BG_RGB.2);
    assert_eq!(&buf[0..4], &bg);

    let mut non_bg = 0usize;
    for y in 43..363 {
        for x in 240..560 {
            let off = y * 3200 + x * 4;
            if buf[off..off + 4] != bg {
                non_bg += 1;
            }
        }
    }
    assert!(
        non_bg > 5_000,
        "expected emblem pixels in 320x320 region, got {non_bg}"
    );
}

#[test]
fn undersized_or_zero_buffer_is_a_no_op() {
    let info = FramebufferInfo {
        width: 800,
        height: 480,
        stride_bytes: 1600,
        format: FramebufferFormat::Rgb565,
    };
    let mut tiny = [0xAAu8; 16];
    render_splash(&mut tiny, &info);
    assert_eq!(tiny, [0xAAu8; 16]);

    // Stride smaller than width * bpp must also be a safe no-op.
    let bad_stride = FramebufferInfo {
        width: 800,
        height: 480,
        stride_bytes: 800,
        format: FramebufferFormat::Rgb565,
    };
    let mut bad_buf = vec![0xBBu8; bad_stride.required_len()];
    render_splash(&mut bad_buf, &bad_stride);
    assert!(bad_buf.iter().all(|&b| b == 0xBB));
}

#[test]
fn open_and_draw_missing_device_returns_error() {
    let dir = UniqueTempDir::new("boot-splash-missing");
    let err = open_and_draw(&dir.0.join("fb-missing"), Duration::from_millis(25))
        .expect_err("missing framebuffer device must fail");
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn is_vc4_fb_detects_vc4drmfb_only() {
    let dir = UniqueTempDir::new("boot-splash-fb-name");
    let path = dir.0.join("name");

    std::fs::write(&path, "simple\n").expect("write simple");
    assert!(!is_vc4_fb(&path));

    std::fs::write(&path, "vc4drmfb\n").expect("write vc4drmfb");
    assert!(is_vc4_fb(&path));
}

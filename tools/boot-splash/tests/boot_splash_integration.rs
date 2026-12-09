//! Integration tests for the `boot-splash` framebuffer renderer.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use boot_splash::{
    BG_RGB, FbTarget, FramebufferFormat, FramebufferInfo, draw_to_target, handoff_with, is_vc4_fb,
    open_and_draw, open_and_draw_with_handoff, pack_rgb565, pack_xrgb8888, render_splash,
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

struct MockFbTarget {
    geometry: io::Result<(u32, u32, u32, u32)>,
    fail_write: bool,
    written: Vec<u8>,
}

impl FbTarget for MockFbTarget {
    fn query_geometry(&mut self) -> io::Result<(u32, u32, u32, u32)> {
        match &self.geometry {
            Ok(g) => Ok(*g),
            Err(e) => Err(io::Error::new(e.kind(), e.to_string())),
        }
    }

    fn write_frame(&mut self, buf: &[u8]) -> io::Result<(i32, i32, i32)> {
        if self.fail_write {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "mock write fail"));
        }
        self.written = buf.to_vec();
        Ok((0, 0, 0))
    }
}

#[test]
fn draw_to_target_covers_16bpp_32bpp_and_errors() {
    let mut rgb565 = MockFbTarget {
        geometry: Ok((800, 480, 1600, 16)),
        fail_write: false,
        written: Vec::new(),
    };
    let info565 = draw_to_target(&mut rgb565, "mock-fb0", 0).expect("16bpp draw succeeds");
    assert_eq!(info565.format, FramebufferFormat::Rgb565);
    assert_eq!(rgb565.written.len(), info565.required_len());

    let mut xrgb = MockFbTarget {
        geometry: Ok((800, 480, 3200, 32)),
        fail_write: false,
        written: Vec::new(),
    };
    let info32 = draw_to_target(&mut xrgb, "mock-fb0", 0).expect("32bpp draw succeeds");
    assert_eq!(info32.format, FramebufferFormat::Xrgb8888);

    let mut bad_bpp = MockFbTarget {
        geometry: Ok((800, 480, 2400, 24)),
        fail_write: false,
        written: Vec::new(),
    };
    assert_eq!(
        draw_to_target(&mut bad_bpp, "mock-fb0", 0)
            .expect_err("24bpp unsupported")
            .kind(),
        io::ErrorKind::Unsupported
    );

    let mut ioctl_err = MockFbTarget {
        geometry: Err(io::Error::new(io::ErrorKind::InvalidInput, "ioctl failed")),
        fail_write: false,
        written: Vec::new(),
    };
    assert_eq!(
        draw_to_target(&mut ioctl_err, "mock-fb0", 0)
            .expect_err("ioctl error propagates")
            .kind(),
        io::ErrorKind::InvalidInput
    );

    let mut write_err = MockFbTarget {
        geometry: Ok((800, 480, 1600, 16)),
        fail_write: true,
        written: Vec::new(),
    };
    assert_eq!(
        draw_to_target(&mut write_err, "mock-fb0", 0)
            .expect_err("write error propagates")
            .kind(),
        io::ErrorKind::BrokenPipe
    );
}

#[test]
fn handoff_with_covers_immediate_handoff_and_timeout() {
    let dir = UniqueTempDir::new("boot-splash-handoff");
    let path = dir.0.join("name");
    let dummy_info = FramebufferInfo {
        width: 800,
        height: 480,
        stride_bytes: 3200,
        format: FramebufferFormat::Xrgb8888,
    };

    // Already vc4drmfb: draws once and returns immediately.
    std::fs::write(&path, "vc4drmfb\n").expect("write vc4drmfb");
    let mut calls = 0usize;
    handoff_with(
        &path,
        Duration::from_millis(1),
        Duration::from_millis(20),
        |_| {
            calls += 1;
            Ok(dummy_info)
        },
    )
    .expect("immediate vc4drmfb succeeds");
    assert_eq!(calls, 1);

    // Switches from simple to vc4drmfb on second poll: repaints even if repaint fails.
    std::fs::write(&path, "simple\n").expect("write simple");
    let mut draws = 0usize;
    handoff_with(
        &path,
        Duration::from_millis(1),
        Duration::from_millis(50),
        |_| {
            draws += 1;
            if draws == 1 {
                std::fs::write(&path, "vc4drmfb\n").expect("switch to vc4drmfb");
                Ok(dummy_info)
            } else {
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "busy"))
            }
        },
    )
    .expect("handoff repaint error is non-fatal");
    assert_eq!(draws, 2);

    // Timeout while still simple: returns Ok after initial draw.
    std::fs::write(&path, "simple\n").expect("write simple");
    let mut timeout_draws = 0usize;
    handoff_with(
        &path,
        Duration::from_millis(2),
        Duration::from_millis(10),
        |_| {
            timeout_draws += 1;
            Ok(dummy_info)
        },
    )
    .expect("handoff timeout returns Ok");
    assert_eq!(timeout_draws, 1);
}

#[test]
fn render_splash_clips_on_small_framebuffer_and_handles_regular_file_error() {
    // 200x200 framebuffer clips the 320x320 emblem on all sides without panicking.
    let small = FramebufferInfo {
        width: 200,
        height: 200,
        stride_bytes: 400,
        format: FramebufferFormat::Rgb565,
    };
    let mut buf = vec![0u8; small.required_len()];
    render_splash(&mut buf, &small);

    let dir = UniqueTempDir::new("boot-splash-regular-file");
    let regular = dir.0.join("not-a-fb");
    std::fs::write(&regular, b"placeholder").expect("write regular file");
    let err = open_and_draw(&regular, Duration::from_millis(5))
        .expect_err("ioctl on regular file must fail");
    assert_ne!(err.kind(), io::ErrorKind::NotFound);

    let name_file = dir.0.join("name");
    let missing_fb = dir.0.join("missing-fb");
    let err2 = open_and_draw_with_handoff(
        &missing_fb,
        &name_file,
        Duration::from_millis(5),
        Duration::from_millis(5),
    )
    .expect_err("missing fb in handoff must fail");
    assert_eq!(err2.kind(), io::ErrorKind::NotFound);
}

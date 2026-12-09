//! Early Linux framebuffer boot splash renderer.
//!
//! Draws a static frame matching `SplashContent` (`splash.slint`) directly to
//! `/dev/fb0` (16 bpp RGB565 or 32 bpp XRGB8888) as soon as `vc4` DRM creates
//! the framebuffer, before `screen-manager` takes DRM master.

use std::fs::OpenOptions;
use std::io::{self, Seek, SeekFrom, Write};
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

/// Default Linux framebuffer device path.
pub const DEFAULT_FB_PATH: &str = "/dev/fb0";

/// Default sysfs framebuffer driver name path.
pub const DEFAULT_FB_NAME_PATH: &str = "/sys/class/graphics/fb0/name";

/// Default wait budget for `/dev/fb0` to appear.
pub const DEFAULT_FB_WAIT: Duration = Duration::from_secs(5);

/// Default wait budget for `simplefb` -> `vc4drmfb` handoff repaint.
pub const DEFAULT_HANDOFF_WAIT: Duration = Duration::from_secs(4);

/// Poll interval while waiting for `/dev/fb0` or `vc4drmfb` handoff.
const FB_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Splash background color (`#0B0B0B`), matching the edge of `splash_emblem`.
pub const BG_RGB: (u8, u8, u8) = (0x0B, 0x0B, 0x0B);

/// Width and height of the embedded `splash_emblem.rgb` asset in pixels.
pub const EMBLEM_DIM: u32 = 320;

const EMBLEM_RGB: &[u8] = include_bytes!("../../../assets/splash/splash_emblem.rgb");

const _: () = assert!(EMBLEM_RGB.len() == EMBLEM_DIM as usize * EMBLEM_DIM as usize * 3);

/// Pixel format supported by the framebuffer renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramebufferFormat {
    /// 16-bit little-endian RGB565 (Pi 4 `vc4` DSI default).
    Rgb565,
    /// 32-bit little-endian XRGB8888 / ARGB8888 (`B, G, R, X` in memory).
    Xrgb8888,
}

impl FramebufferFormat {
    /// Bytes per pixel for this format.
    #[must_use]
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb565 => 2,
            Self::Xrgb8888 => 4,
        }
    }
}

/// Geometry and pixel format of the target framebuffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramebufferInfo {
    /// Visible width in pixels.
    pub width: u32,
    /// Visible height in pixels.
    pub height: u32,
    /// Row stride in bytes (`line_length`).
    pub stride_bytes: u32,
    /// Pixel format.
    pub format: FramebufferFormat,
}

impl FramebufferInfo {
    /// Minimum buffer size in bytes required to hold `height` rows of `stride_bytes`.
    #[must_use]
    pub const fn required_len(&self) -> usize {
        self.height as usize * self.stride_bytes as usize
    }
}

/// Converts 8-bit `(r, g, b)` to little-endian RGB565.
#[must_use]
pub const fn pack_rgb565(r: u8, g: u8, b: u8) -> [u8; 2] {
    let r5 = (r as u16 >> 3) & 0x1F;
    let g6 = (g as u16 >> 2) & 0x3F;
    let b5 = (b as u16 >> 3) & 0x1F;
    ((r5 << 11) | (g6 << 5) | b5).to_le_bytes()
}

/// Converts 8-bit `(r, g, b)` to little-endian XRGB8888 (`[b, g, r, 0xFF]`).
#[must_use]
pub const fn pack_xrgb8888(r: u8, g: u8, b: u8) -> [u8; 4] {
    [b, g, r, 0xFF]
}

/// Renders the static splash emblem into `buf` according to `info`.
///
/// Matches the `SplashContent` (`splash.slint`) background (`#0B0B0B`) and
/// `320×320` emblem placement so the handoff to `screen-manager` is seamless.
/// Does nothing if `buf` is smaller than `info.required_len()`.
pub fn render_splash(buf: &mut [u8], info: &FramebufferInfo) {
    // Vertical space reserved at the bottom of `SplashContent` for the progress
    // bar (6 px), spacing (14 px), status row (~36 px), and padding delta.
    const SPLASH_FOOTER_RESERVED_PX: i32 = 74;

    let needed = info.required_len();
    let min_stride = info.width as usize * info.format.bytes_per_pixel();
    if buf.len() < needed
        || info.width == 0
        || info.height == 0
        || (info.stride_bytes as usize) < min_stride
    {
        return;
    }

    // Fill background.
    let stride = info.stride_bytes as usize;
    let width = info.width as usize;
    match info.format {
        FramebufferFormat::Rgb565 => {
            let px = pack_rgb565(BG_RGB.0, BG_RGB.1, BG_RGB.2);
            for y in 0..info.height as usize {
                let row = &mut buf[y * stride..y * stride + width * 2];
                for chunk in row.as_chunks_mut::<2>().0 {
                    *chunk = px;
                }
            }
        }
        FramebufferFormat::Xrgb8888 => {
            let px = pack_xrgb8888(BG_RGB.0, BG_RGB.1, BG_RGB.2);
            for y in 0..info.height as usize {
                let row = &mut buf[y * stride..y * stride + width * 4];
                for chunk in row.as_chunks_mut::<4>().0 {
                    *chunk = px;
                }
            }
        }
    }

    let Ok(fb_w) = i32::try_from(info.width) else {
        return;
    };
    let Ok(fb_h) = i32::try_from(info.height) else {
        return;
    };
    let Ok(dim) = i32::try_from(EMBLEM_DIM) else {
        return;
    };

    // Match SplashContent vertical centering above the bottom progress + status area.
    let origin_x = (fb_w - dim) / 2;
    let origin_y = ((fb_h - SPLASH_FOOTER_RESERVED_PX - dim) / 2).max(0);
    blit_emblem(buf, info, fb_w, fb_h, origin_x, origin_y);
}

fn blit_emblem(
    buf: &mut [u8],
    info: &FramebufferInfo,
    fb_w: i32,
    fb_h: i32,
    origin_x: i32,
    origin_y: i32,
) {
    let dim = EMBLEM_DIM as usize;
    if EMBLEM_RGB.len() < dim * dim * 3 {
        return;
    }
    let stride = info.stride_bytes as usize;
    let bpp = info.format.bytes_per_pixel();
    let dim_i32 = EMBLEM_DIM.cast_signed();

    for sy in 0..dim_i32 {
        let py = origin_y + sy;
        if py < 0 || py >= fb_h {
            continue;
        }
        let py_u = py.cast_unsigned() as usize;
        let src_row = sy.cast_unsigned() as usize * dim * 3;
        for sx in 0..dim_i32 {
            let px = origin_x + sx;
            if px < 0 || px >= fb_w {
                continue;
            }
            let si = src_row + sx.cast_unsigned() as usize * 3;
            let (r, g, b) = (EMBLEM_RGB[si], EMBLEM_RGB[si + 1], EMBLEM_RGB[si + 2]);
            let off = py_u * stride + px.cast_unsigned() as usize * bpp;
            match info.format {
                FramebufferFormat::Rgb565 => {
                    buf[off..off + 2].copy_from_slice(&pack_rgb565(r, g, b));
                }
                FramebufferFormat::Xrgb8888 => {
                    buf[off..off + 4].copy_from_slice(&pack_xrgb8888(r, g, b));
                }
            }
        }
    }
}

// Linux fbdev ioctl constants & structs (`<linux/fb.h>`).
const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOPUT_VSCREENINFO: libc::c_ulong = 0x4601;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;
const FBIOPAN_DISPLAY: libc::c_ulong = 0x4606;
const FBIOBLANK: libc::c_ulong = 0x4611;
const FB_BLANK_UNBLANK: libc::c_int = 0;
const FB_ACTIVATE_FORCE: u32 = 128;

#[repr(C)]
#[derive(Default)]
struct FbBitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Default)]
struct FbVarScreeninfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: FbBitfield,
    green: FbBitfield,
    blue: FbBitfield,
    transp: FbBitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

#[repr(C)]
struct FbFixScreeninfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    fb_type: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

impl Default for FbFixScreeninfo {
    fn default() -> Self {
        // SAFETY: zero-initialized C struct matching `<linux/fb.h>` POD layout.
        unsafe { std::mem::zeroed() }
    }
}

fn wait_open_fb(fb_path: &Path, wait_timeout: Duration) -> io::Result<std::fs::File> {
    let start = Instant::now();
    loop {
        match OpenOptions::new().read(true).write(true).open(fb_path) {
            Ok(file) => return Ok(file),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) && start.elapsed() < wait_timeout =>
            {
                thread::sleep(FB_POLL_INTERVAL);
            }
            Err(err) => return Err(err),
        }
    }
}

/// Raw framebuffer metadata & pixel buffer target for hermetic testing.
pub trait FbTarget {
    /// Queries `(width, height, stride_bytes, bits_per_pixel)` from the device.
    ///
    /// # Errors
    /// Returns an I/O error if querying screen geometry fails.
    fn query_geometry(&mut self) -> io::Result<(u32, u32, u32, u32)>;

    /// Unblanks, writes `buf`, and flushes/pans the display.
    ///
    /// # Errors
    /// Returns an I/O error if writing to the framebuffer fails.
    fn write_frame(&mut self, buf: &[u8]) -> io::Result<(i32, i32, i32)>;
}

struct LinuxFbTarget {
    file: std::fs::File,
    vinfo: FbVarScreeninfo,
}

impl LinuxFbTarget {
    fn open(fb_path: &Path, wait_timeout: Duration) -> io::Result<Self> {
        let file = wait_open_fb(fb_path, wait_timeout)?;
        Ok(Self {
            file,
            vinfo: FbVarScreeninfo::default(),
        })
    }
}

impl FbTarget for LinuxFbTarget {
    fn query_geometry(&mut self) -> io::Result<(u32, u32, u32, u32)> {
        let fd = self.file.as_raw_fd();
        let mut finfo = FbFixScreeninfo::default();
        // SAFETY: `self.vinfo` is a valid repr(C) `fb_var_screeninfo` struct.
        if unsafe { libc::ioctl(fd, FBIOGET_VSCREENINFO, &raw mut self.vinfo) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `finfo` is a valid repr(C) `fb_fix_screeninfo` struct.
        if unsafe { libc::ioctl(fd, FBIOGET_FSCREENINFO, &raw mut finfo) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((
            self.vinfo.xres,
            self.vinfo.yres,
            finfo.line_length,
            self.vinfo.bits_per_pixel,
        ))
    }

    fn write_frame(&mut self, buf: &[u8]) -> io::Result<(i32, i32, i32)> {
        let fd = self.file.as_raw_fd();
        self.vinfo.activate |= FB_ACTIVATE_FORCE;
        // SAFETY: `self.vinfo` is a valid repr(C) `fb_var_screeninfo` struct.
        let rc_put = unsafe { libc::ioctl(fd, FBIOPUT_VSCREENINFO, &raw mut self.vinfo) };
        // SAFETY: `FBIOBLANK` takes an integer blanking level (`FB_BLANK_UNBLANK = 0`).
        let rc_blank = unsafe { libc::ioctl(fd, FBIOBLANK, FB_BLANK_UNBLANK) };
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(buf)?;
        self.file.flush()?;
        // SAFETY: `self.vinfo` is a valid repr(C) `fb_var_screeninfo` struct.
        let rc_pan = unsafe { libc::ioctl(fd, FBIOPAN_DISPLAY, &raw mut self.vinfo) };
        Ok((rc_put, rc_blank, rc_pan))
    }
}

/// Renders the splash emblem into `target`, returning the resolved geometry.
///
/// # Errors
/// Returns an I/O error if querying geometry fails, `bpp` is unsupported, or
/// writing the frame fails.
pub fn draw_to_target(
    target: &mut impl FbTarget,
    label: &str,
    wait_ms: u128,
) -> io::Result<FramebufferInfo> {
    let start = Instant::now();
    let (width, height, stride_bytes, bpp) = target.query_geometry()?;
    let format = match bpp {
        16 => FramebufferFormat::Rgb565,
        32 => FramebufferFormat::Xrgb8888,
        other => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported framebuffer bpp: {other}"),
            ));
        }
    };
    let info = FramebufferInfo {
        width,
        height,
        stride_bytes,
        format,
    };
    let mut buf = vec![0u8; info.required_len()];
    render_splash(&mut buf, &info);
    let (rc_put, rc_blank, rc_pan) = target.write_frame(&buf)?;
    println!(
        "boot-splash: rendered {}x{} ({:?}, stride {}) to {} (wait={}ms, total={}ms, put={}, blank={}, pan={})",
        info.width,
        info.height,
        info.format,
        info.stride_bytes,
        label,
        wait_ms,
        start.elapsed().as_millis(),
        rc_put,
        rc_blank,
        rc_pan,
    );
    Ok(info)
}

/// Opens `fb_path` (polling up to `wait_timeout` if it has not yet appeared),
/// queries its `fbdev` geometry, and writes the static boot splash frame.
///
/// # Errors
/// Returns an I/O error if the framebuffer device does not appear in time,
/// `fbdev` ioctls fail, the pixel format is unsupported, or writing fails.
pub fn open_and_draw(fb_path: &Path, wait_timeout: Duration) -> io::Result<()> {
    let _info = draw_once(fb_path, wait_timeout)?;
    Ok(())
}

/// Runs `draw` immediately and repaints once `fb_name_path` reports `vc4drmfb`.
///
/// Split out of [`open_and_draw_with_handoff`] for hermetic testing.
///
/// # Errors
/// Returns an I/O error only if the initial `draw` fails.
pub fn handoff_with(
    fb_name_path: &Path,
    poll_interval: Duration,
    handoff_timeout: Duration,
    mut draw: impl FnMut(Duration) -> io::Result<FramebufferInfo>,
) -> io::Result<()> {
    let was_vc4 = is_vc4_fb(fb_name_path);
    let _initial = draw(DEFAULT_FB_WAIT)?;
    if was_vc4 {
        return Ok(());
    }

    let start = Instant::now();
    loop {
        if is_vc4_fb(fb_name_path) {
            if let Err(err) = draw(Duration::from_millis(100)) {
                eprintln!("boot-splash: vc4drmfb handoff repaint skipped: {err}");
            }
            return Ok(());
        }
        if start.elapsed() >= handoff_timeout {
            return Ok(());
        }
        thread::sleep(poll_interval);
    }
}

/// Draws immediately onto `fb_path` and repaints once `vc4drmfb` takes over.
///
/// If the active framebuffer is `simplefb`, waits up to `handoff_timeout`
/// for `vc4drmfb` to register and repaints it so there is no blank transition.
///
/// # Errors
/// Returns an I/O error only if the initial draw fails.
pub fn open_and_draw_with_handoff(
    fb_path: &Path,
    fb_name_path: &Path,
    wait_timeout: Duration,
    handoff_timeout: Duration,
) -> io::Result<()> {
    handoff_with(fb_name_path, FB_POLL_INTERVAL, handoff_timeout, |timeout| {
        draw_once(fb_path, wait_timeout.min(timeout))
    })
}

/// Returns `true` when `fb_name_path` reports `vc4drmfb`.
#[must_use]
pub fn is_vc4_fb(fb_name_path: &Path) -> bool {
    std::fs::read_to_string(fb_name_path).is_ok_and(|s| s.trim() == "vc4drmfb")
}

fn draw_once(fb_path: &Path, wait_timeout: Duration) -> io::Result<FramebufferInfo> {
    let start = Instant::now();
    let mut target = LinuxFbTarget::open(fb_path, wait_timeout)?;
    let wait_ms = start.elapsed().as_millis();
    draw_to_target(&mut target, &fb_path.display().to_string(), wait_ms)
}

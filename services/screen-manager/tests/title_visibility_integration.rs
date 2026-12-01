#![cfg(feature = "ui")]
//! Visual assertion for the status-bar title visibility rule: hidden when
//! Bluetooth is active with no device connected, visible when connected.

use screen_manager::ui::{
    AppShell, BtDeviceRow, BtDevicesUpdate, Framebuffer, MainWindow, SOURCE_ID_BLUETOOTH,
    SOURCE_ID_MPD,
};
use slint::ComponentHandle;

fn dump(
    fb: &mut Framebuffer,
    window: &slint::platform::software_renderer::MinimalSoftwareWindow,
    path: &str,
) {
    window.draw_if_needed(|_| {});
    fb.render_frame_full_redraw(window).expect("render");
    let pixels = fb.pixels();
    let mut rgba = Vec::with_capacity(pixels.len() * 4);
    for p in pixels {
        rgba.extend_from_slice(&[p.red, p.green, p.blue, 255]);
    }
    image::RgbaImage::from_raw(
        Framebuffer::DEFAULT_WIDTH,
        Framebuffer::DEFAULT_HEIGHT,
        rgba,
    )
    .expect("image")
    .save(path)
    .expect("save");
}

/// Sample the center-title region (approx 400px, 30px) for any non-background
/// pixels. The background is `MaterialPalette.background` (dark gray); any
/// white/colored pixel means the title is rendered.
fn title_is_rendered(fb: &Framebuffer) -> bool {
    let width = Framebuffer::DEFAULT_WIDTH as usize;
    let x = 400.min(width - 1);
    let y = 30;
    let w = 120.min(width - x);
    let h = 30;
    let pixels = fb.pixels();
    for row in 0..h {
        for col in 0..w {
            let idx = (y + row) * width + (x + col);
            let pixel = pixels[idx];
            // Background is dark (~#1E1E1E); the title text is `on_surface` (~white).
            // Threshold: any channel > 80 means non-background pixel.
            if pixel.red > 80 || pixel.green > 80 || pixel.blue > 80 {
                return true;
            }
        }
    }
    false
}

#[test]
fn status_bar_title_visibility_matches_bt_connection_state() {
    let mut fb = Framebuffer::new_mocked().0;
    let window = fb.init_platform().expect("platform");
    let shell = AppShell::new(MainWindow::new().expect("MainWindow"));
    shell.window().show().expect("show");
    shell
        .window()
        .set_active_source_id(SOURCE_ID_BLUETOOTH.into());

    // 1) Disconnected: placeholder title must NOT render.
    shell
        .window()
        .set_track_or_device("Waiting for Connection...".into());
    dump(&mut fb, &window, "/tmp/opencode/title_vis_disconnected.png");
    assert!(
        !title_is_rendered(&fb),
        "disconnected Bluetooth title must be hidden (no text pixels in center)"
    );

    // 2) Connected: device name MUST render.
    shell.apply_bt_devices(BtDevicesUpdate {
        rows: vec![BtDeviceRow {
            address: "AA:BB:CC:DD:EE:FF".into(),
            name: "iPhone 15 Pro".into(),
            subtitle: "Device".into(),
            status: "Active".into(),
            icon: "phone".into(),
            connected: true,
            paired: true,
        }],
        ..BtDevicesUpdate::default()
    });
    shell.window().set_track_or_device("iPhone 15 Pro".into());
    dump(&mut fb, &window, "/tmp/opencode/title_vis_connected.png");
    assert!(
        title_is_rendered(&fb),
        "connected Bluetooth title must be visible (text pixels present in center)"
    );

    // 3) MPD active: title ALWAYS renders regardless of bt_connected.
    shell.window().set_active_source_id(SOURCE_ID_MPD.into());
    shell.window().set_track_or_device("Music Player".into());
    dump(&mut fb, &window, "/tmp/opencode/title_vis_mpd.png");
    assert!(
        title_is_rendered(&fb),
        "MPD title must be visible even when Bluetooth is disconnected"
    );
}

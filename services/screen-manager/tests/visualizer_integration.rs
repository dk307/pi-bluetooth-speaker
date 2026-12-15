//! Integration tests for the `CamillaDSP` 5.0 Radial FFT & 24-band ERB visualizer:
//! - 24-band Glasberg–Moore ERB mapping & per-bin +3.0 dB/octave pink-noise tilt
//! - Frame-rate-independent spectrum ballistics & peak-hold latch/decay
//! - `VisualizerController` mock streaming lifecycle
//! - Slint `VisualizerOverlay` offscreen framebuffer rendering & navigation

use std::sync::Arc;
use std::time::{Duration, Instant};

use screen_manager::settings_catalog::{SettingId, apply_toggle};
use screen_manager::ui::{AppShell, Framebuffer, MainWindow, ThemePreset, VisualizerUiState};
use screen_manager::visualizer::dsp_math::{
    ERB_BAND_COUNT, ErbBandMapper, erb_to_hz, hz_to_erb, normalize_dbfs, smoothing_coeff,
};
use screen_manager::visualizer::{VisualizerController, VisualizerMode, VisualizerOutput};
use slint::Model;
use speaker_bluetooth::BtPlaybackState;
use speaker_dsp::DspDevice;

fn build_log_grid(min_hz: f64, max_hz: f64, n_bins: usize) -> Arc<[f32]> {
    let lmin = min_hz.ln();
    let lmax = max_hz.ln();
    let denom = (n_bins - 1) as f64;
    (0..n_bins)
        .map(|i| (lmin + (lmax - lmin) * (i as f64 / denom)).exp() as f32)
        .collect::<Vec<_>>()
        .into()
}

#[test]
fn erb_mapper_zero_empty_bands_and_pink_noise_tilt() {
    let mut mapper = ErbBandMapper::new();
    let centers = mapper.center_frequencies_hz();
    assert_eq!(centers.len(), ERB_BAND_COUNT);
    assert!(centers[0] >= 30.0 && centers[ERB_BAND_COUNT - 1] <= 18_000.0);

    for &f in &[30.0, 100.0, 1000.0, 10_000.0, 18_000.0] {
        let rt = erb_to_hz(hz_to_erb(f));
        assert!(
            (rt - f).abs() < 1e-6,
            "ERB round-trip drift at {f} Hz: {rt}"
        );
    }

    let freqs = build_log_grid(30.0, 18_000.0, 128);
    let mags: Vec<f32> = freqs
        .iter()
        .map(|&f| -24.0 - 3.0 * (f / 1000.0).log2())
        .collect();

    let bands = mapper.map_to_bands(&freqs, &mags);
    let expected = normalize_dbfs(-24.0);
    for (i, &val) in bands.iter().enumerate() {
        assert!(
            (val - expected).abs() < 0.005,
            "band {i} should be calibrated flat at {expected}, got {val}"
        );
    }

    let empty_freqs: Arc<[f32]> = Arc::from([]);
    assert_eq!(
        mapper.map_to_bands(&empty_freqs, &[]),
        [0.0; ERB_BAND_COUNT]
    );
    assert_eq!(normalize_dbfs(f32::INFINITY), 0.0);
}

#[test]
fn spectrum_math_smoothing_coeff_and_dbfs_normalization() {
    let dt30 = Duration::from_secs_f64(1.0 / 30.0);
    let dt60 = Duration::from_secs_f64(1.0 / 60.0);
    assert!((smoothing_coeff(dt30, 0.015) - 0.892).abs() < 0.01);
    assert!((smoothing_coeff(dt60, 0.015) - 0.671).abs() < 0.01);
    assert!((smoothing_coeff(dt30, 0.180) - 0.169).abs() < 0.01);
}

#[test]
fn settings_catalog_spectrum_style_and_fps_toggles() {
    use screen_manager::config::{CoreConfig, LinearLayout, VisualizerAutoStartSecs};
    use screen_manager::settings_catalog::{
        LinearParam, SettingTier, apply_step, find_setting, row_state,
    };

    let mut cfg = CoreConfig::default();
    assert_eq!(cfg.visualizer.silk_wave.layout, LinearLayout::CenterBass);
    assert_eq!(cfg.visualizer.spectrum_bars.layout, LinearLayout::ClassicLR);
    assert!(!cfg.visualizer_force_60fps);
    assert!(cfg.visualizer_auto_start);
    assert_eq!(cfg.visualizer_auto_start_secs.value(), 5);
    assert_eq!(cfg.default_visualizer, VisualizerMode::LiquidHalo);

    assert!(apply_toggle(
        &mut cfg,
        SettingId::Linear(VisualizerMode::SilkWave, LinearParam::Layout),
        true
    ));
    assert_eq!(cfg.visualizer.silk_wave.layout, LinearLayout::ClassicLR);
    assert!(apply_toggle(&mut cfg, SettingId::VisualizerFps, true));
    assert!(cfg.visualizer_force_60fps);

    assert_eq!(
        find_setting(SettingId::VisualizerAutoStart).tier,
        SettingTier::Visualizer
    );
    assert_eq!(
        find_setting(SettingId::VisualizerAutoStartSecs).tier,
        SettingTier::Visualizer
    );
    assert_eq!(
        find_setting(SettingId::DefaultVisualizer).tier,
        SettingTier::Visualizer
    );
    assert_eq!(
        find_setting(SettingId::Linear(
            VisualizerMode::SilkWave,
            LinearParam::Layout
        ))
        .tier,
        SettingTier::VizSilkWave
    );
    assert_eq!(
        find_setting(SettingId::Linear(
            VisualizerMode::NorthernAurora,
            LinearParam::Layout
        ))
        .tier,
        SettingTier::VizNorthernAurora
    );
    assert_eq!(
        find_setting(SettingId::Linear(
            VisualizerMode::SpectrumBars,
            LinearParam::Layout
        ))
        .tier,
        SettingTier::VizSpectrumBars
    );
    assert_eq!(
        find_setting(SettingId::Linear(
            VisualizerMode::LedMatrix,
            LinearParam::LedPitch
        ))
        .tier,
        SettingTier::VizLedMatrix
    );

    assert!(apply_toggle(
        &mut cfg,
        SettingId::VisualizerAutoStart,
        false
    ));
    assert!(!cfg.visualizer_auto_start);
    assert_eq!(
        row_state(&cfg, find_setting(SettingId::DefaultVisualizer)).value_text,
        "Liquid Halo"
    );
    assert!(apply_step(&mut cfg, SettingId::DefaultVisualizer, 1));
    assert_eq!(cfg.default_visualizer, VisualizerMode::NebulaRing);
    assert_eq!(
        row_state(&cfg, find_setting(SettingId::DefaultVisualizer)).value_text,
        "Nebula Ring"
    );
    assert!(apply_step(&mut cfg, SettingId::DefaultVisualizer, -1));
    assert_eq!(cfg.default_visualizer, VisualizerMode::LiquidHalo);

    assert!(apply_step(&mut cfg, SettingId::VisualizerAutoStartSecs, 1));
    assert_eq!(cfg.visualizer_auto_start_secs.value(), 6);
    assert_eq!(
        row_state(&cfg, find_setting(SettingId::VisualizerAutoStartSecs)).value_text,
        "6 s"
    );
    cfg.visualizer_auto_start_secs = VisualizerAutoStartSecs::new(1);
    assert!(apply_step(&mut cfg, SettingId::VisualizerAutoStartSecs, -1));
    assert_eq!(cfg.visualizer_auto_start_secs.value(), 1);
    cfg.visualizer_auto_start_secs = VisualizerAutoStartSecs::new(60);
    assert!(apply_step(&mut cfg, SettingId::VisualizerAutoStartSecs, 1));
    assert_eq!(cfg.visualizer_auto_start_secs.value(), 60);

    let _ = VisualizerAutoStartSecs::try_from(0).unwrap_err();
    let _ = VisualizerAutoStartSecs::try_from(61).unwrap_err();
    assert_eq!(VisualizerAutoStartSecs::try_from(15).unwrap().value(), 15);
}

#[test]
fn visualizer_mode_slug_roundtrip() {
    assert_eq!(VisualizerMode::COUNT, 7);
    assert_eq!(VisualizerMode::LiquidHalo.slug(), "liquid_halo");
    assert_eq!(VisualizerMode::NebulaRing.slug(), "nebula_ring");
    assert_eq!(VisualizerMode::CircularBars.slug(), "circular_bars");
    assert_eq!(VisualizerMode::SilkWave.slug(), "silk_wave");
    assert_eq!(VisualizerMode::NorthernAurora.slug(), "northern_aurora");
    assert_eq!(VisualizerMode::SpectrumBars.slug(), "spectrum_bars");
    assert_eq!(VisualizerMode::LedMatrix.slug(), "led_matrix");
    // Backward-compatible aliases for existing config files.
    assert_eq!(
        VisualizerMode::parse_slug("radial_fft"),
        Ok(VisualizerMode::CircularBars)
    );
    assert_eq!(
        VisualizerMode::parse_slug("linear_spectrum"),
        Ok(VisualizerMode::SpectrumBars)
    );
    assert_eq!(
        VisualizerMode::parse_slug("liquid_halo"),
        Ok(VisualizerMode::LiquidHalo)
    );
    assert_eq!(
        VisualizerMode::parse_slug("silk_wave"),
        Ok(VisualizerMode::SilkWave)
    );
    assert_eq!(
        VisualizerMode::parse_slug("northern_aurora"),
        Ok(VisualizerMode::NorthernAurora)
    );
    assert_eq!(
        VisualizerMode::parse_slug("spectrum_bars"),
        Ok(VisualizerMode::SpectrumBars)
    );
    assert_eq!(
        VisualizerMode::parse_slug("led_matrix"),
        Ok(VisualizerMode::LedMatrix)
    );
    let _ = VisualizerMode::parse_slug("invalid").unwrap_err();
}

#[test]
fn visualizer_default_mode_and_autostart_config_roundtrip() {
    use screen_manager::config::{CoreConfig, VisualizerAutoStartSecs};

    let fb = Framebuffer::new_mocked().0;
    let _fb_window = fb.init_platform().expect("init_platform");
    let window = MainWindow::new().expect("MainWindow builds");
    let shell = AppShell::new(window);
    shell.wire_visualizer(DspDevice::new_mocked().0);

    let cfg = CoreConfig {
        visualizer_auto_start: false,
        visualizer_auto_start_secs: VisualizerAutoStartSecs::new(12),
        default_visualizer: VisualizerMode::SpectrumBars,
        ..CoreConfig::default()
    };
    shell.apply_config(&cfg);

    let roundtrip = shell.current_config();
    assert!(!roundtrip.visualizer_auto_start);
    assert_eq!(roundtrip.visualizer_auto_start_secs.value(), 12);
    assert_eq!(roundtrip.default_visualizer, VisualizerMode::SpectrumBars);

    // Opening the visualizer uses the configured default mode (SpectrumBars = 5).
    shell.open_visualizer();
    assert!(shell.is_visualizer_active());
    assert_eq!(
        shell.window().get_visualizer_mode(),
        VisualizerMode::SpectrumBars.as_index()
    );
    shell.close_visualizer();

    // Auto-start playback transition with auto-start disabled does not start timer/open.
    shell.apply_bluetooth_playback(&BtPlaybackState {
        status: "playing".into(),
        ..BtPlaybackState::default()
    });
    assert!(!shell.is_visualizer_active());

    // Enabling auto-start with a 1s delay opens the visualizer when playback transitions to playing.
    shell.apply_bluetooth_playback(&BtPlaybackState {
        status: "paused".into(),
        ..BtPlaybackState::default()
    });
    shell.apply_config(&CoreConfig {
        visualizer_auto_start: true,
        visualizer_auto_start_secs: VisualizerAutoStartSecs::new(1),
        default_visualizer: VisualizerMode::SpectrumBars,
        ..CoreConfig::default()
    });
    shell.apply_bluetooth_playback(&BtPlaybackState {
        status: "playing".into(),
        ..BtPlaybackState::default()
    });
    assert!(!shell.is_visualizer_active());
    std::thread::sleep(Duration::from_millis(1050));
    slint::platform::update_timers_and_animations();
    assert!(shell.is_visualizer_active());
    assert_eq!(
        shell.window().get_visualizer_mode(),
        VisualizerMode::SpectrumBars.as_index()
    );

    shell.shutdown_visualizer();
}

fn poll_until_positive(ctrl: &mut VisualizerController, timeout: Duration) -> VisualizerOutput {
    let deadline = Instant::now() + timeout;
    loop {
        let out = ctrl.tick(Instant::now());
        if out.spectrum_bars.iter().any(|&v| v > 0.0) {
            return out;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for positive spectrum frame"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn visualizer_controller_lifecycle_and_mock_streaming() {
    let (dsp, _) = DspDevice::new_mocked();
    let mut ctrl = VisualizerController::new(dsp);
    assert_eq!(ctrl.active_mode(), None);

    ctrl.set_active_mode(Some(VisualizerMode::LiquidHalo), false);
    let radial_out = poll_until_positive(&mut ctrl, Duration::from_secs(10));
    assert!(radial_out.spectrum_bars.iter().any(|&v| v > 0.0));

    // Switching to SpectrumBars keeps the stream active seamlessly.
    ctrl.set_active_mode(Some(VisualizerMode::SpectrumBars), false);
    let linear_out = poll_until_positive(&mut ctrl, Duration::from_secs(10));
    assert!(linear_out.spectrum_bars.iter().any(|&v| v > 0.0));

    // Enabling 60 FPS restarts stream at 60 Hz cleanly.
    ctrl.set_active_mode(Some(VisualizerMode::CircularBars), true);
    let fast_out = poll_until_positive(&mut ctrl, Duration::from_secs(10));
    assert!(fast_out.spectrum_bars.iter().any(|&v| v > 0.0));

    ctrl.set_active_mode(None, false);
    assert_eq!(ctrl.active_mode(), None);
    ctrl.shutdown();
}

#[test]
fn visualizer_ui_framebuffer_rendering_and_navigation() {
    let mut fb = Framebuffer::new_mocked().0;
    let fb_window = fb.init_platform().expect("init_platform");
    let window = MainWindow::new().expect("MainWindow builds");
    let shell = AppShell::new(window);
    shell.wire_visualizer(DspDevice::new_mocked().0);

    assert!(!shell.is_visualizer_active());
    shell.open_visualizer();
    assert!(shell.is_visualizer_active());
    assert_eq!(shell.window().get_visualizer_mode(), 0);

    // Render Radial FFT mode (mode 0)
    let _ = fb.render_frame(&fb_window);

    // Switch to NebulaRing (mode 1) via swipe callback — becomes new persisted default.
    shell.window().invoke_next_visualizer();
    assert_eq!(shell.window().get_visualizer_mode(), 1);
    assert_eq!(shell.window().get_default_visualizer_mode(), 1);
    assert_eq!(
        shell.current_config().default_visualizer,
        VisualizerMode::NebulaRing
    );
    let _ = fb.render_frame(&fb_window);

    // Switch back via prev_visualizer
    shell.window().invoke_prev_visualizer();
    assert_eq!(shell.window().get_visualizer_mode(), 0);
    assert_eq!(shell.window().get_default_visualizer_mode(), 0);

    // Auto-close on playback stop transition
    shell.apply_bluetooth_playback(&BtPlaybackState {
        status: "playing".into(),
        ..BtPlaybackState::default()
    });
    assert!(shell.is_visualizer_active());
    shell.apply_bluetooth_playback(&BtPlaybackState {
        status: "paused".into(),
        ..BtPlaybackState::default()
    });
    assert!(!shell.is_visualizer_active());

    // Opening from Settings (tab 5) preserves active_tab=5 when closed or when BT devices opens
    shell.set_tab(5);
    shell.open_visualizer();
    assert!(shell.is_visualizer_active());
    shell.window().invoke_open_bt_devices();
    assert!(!shell.is_visualizer_active());
    assert_eq!(shell.current_tab(), 5);

    shell.shutdown_visualizer();
}

#[test]
fn visualizer_bridge_renders_radial_and_linear_images() {
    let fb = Framebuffer::new_mocked().0;
    let _fb_window = fb.init_platform().expect("init_platform");
    let window = MainWindow::new().expect("MainWindow builds");
    let bridge = VisualizerUiState::new();
    bridge.bind_to_window(&window);

    let out = VisualizerOutput {
        spectrum_bars: [0.6; ERB_BAND_COUNT],
        spectrum_peaks: [0.8; ERB_BAND_COUNT],
        echo_bars: [0.5; ERB_BAND_COUNT],
        ..VisualizerOutput::default()
    };

    // Radial mode renders a 400x240 SharedPixelBuffer image with non-zero pixels.
    let settings = screen_manager::config::VisualizerSettings::default();
    bridge.apply_for_mode(&window, VisualizerMode::LiquidHalo, &settings, &out);
    let radial_img = window.get_viz_radial_image();
    assert_eq!(radial_img.size().width, 400);
    assert_eq!(radial_img.size().height, 240);
    let rgba = radial_img.to_rgba8_premultiplied().expect("rgba8 buffer");
    assert!(rgba.as_bytes().iter().any(|&b| b != 0));

    // Linear mode renders a 376x212 SharedPixelBuffer image with non-zero pixels.
    bridge.apply_for_mode(&window, VisualizerMode::SpectrumBars, &settings, &out);
    let linear_img = window.get_viz_linear_image();
    assert_eq!(linear_img.size().width, 376);
    assert_eq!(linear_img.size().height, 212);
    let linear_rgba = linear_img
        .to_rgba8_premultiplied()
        .expect("linear rgba8 buffer");
    assert!(linear_rgba.as_bytes().iter().any(|&b| b != 0));
}

#[test]
fn visualizer_radial_recolors_on_theme_change() {
    let fb = Framebuffer::new_mocked().0;
    let _fb_window = fb.init_platform().expect("init_platform");
    let window = MainWindow::new().expect("MainWindow builds");
    let bridge = VisualizerUiState::new();
    bridge.bind_to_window(&window);

    let out = VisualizerOutput {
        spectrum_bars: [0.75; ERB_BAND_COUNT],
        spectrum_peaks: [0.95; ERB_BAND_COUNT],
        echo_bars: [0.70; ERB_BAND_COUNT],
        ..VisualizerOutput::default()
    };
    let settings = screen_manager::config::VisualizerSettings::default();

    ThemePreset::McIntoshBlue.apply(&window);
    bridge.apply_for_mode(&window, VisualizerMode::LiquidHalo, &settings, &out);
    let mcintosh_bytes = window
        .get_viz_radial_image()
        .to_rgba8_premultiplied()
        .expect("mcintosh buffer")
        .as_bytes()
        .to_vec();

    // Switching theme with identical spectrum values must still re-render with the new palette.
    ThemePreset::MarantzAmber.apply(&window);
    bridge.apply_for_mode(&window, VisualizerMode::LiquidHalo, &settings, &out);
    let marantz_bytes = window
        .get_viz_radial_image()
        .to_rgba8_premultiplied()
        .expect("marantz buffer")
        .as_bytes()
        .to_vec();

    assert_ne!(mcintosh_bytes, marantz_bytes);
}

#[test]
fn radial_gpu_spoke_band_mapping_matches_butterfly_symmetry() {
    use screen_manager::visualizer::{
        RADIAL_GPU_HEIGHT, RADIAL_GPU_WIDTH, RadialGpuShared, RadialPalette, spoke_band_index,
    };

    assert_eq!(RADIAL_GPU_WIDTH, 800);
    assert_eq!(RADIAL_GPU_HEIGHT, 480);

    let mut counts = [0u32; ERB_BAND_COUNT];
    for spoke in 0..48 {
        let band = spoke_band_index(spoke);
        assert!(band < ERB_BAND_COUNT);
        counts[band] += 1;
    }
    assert_eq!(counts, [2; ERB_BAND_COUNT]);

    // Quadrant symmetry: 12->3 (0..11) mirrors 6->9 (24..35); 3->6 (12..23) mirrors 9->12 (36..47).
    for offset in 0..12 {
        assert_eq!(spoke_band_index(offset), spoke_band_index(24 + offset));
        assert_eq!(spoke_band_index(12 + offset), spoke_band_index(36 + offset));
    }
    // Bass band 0 sits at 12 o'clock and 6 o'clock; band 1 sits just before 12 and 6.
    assert_eq!(spoke_band_index(0), 0);
    assert_eq!(spoke_band_index(24), 0);
    assert_eq!(spoke_band_index(23), 1);
    assert_eq!(spoke_band_index(47), 1);

    let mut gpu = RadialGpuShared::new();
    assert!(!gpu.is_ready());
    assert!(gpu.take_dirty_for_test().is_none());
    assert!(
        gpu.queue_frame(&[0.5; ERB_BAND_COUNT], RadialPalette::default())
            .is_none()
    );

    let mut b0 = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(1, 1);
    b0.make_mut_slice()[0] = slint::Rgba8Pixel {
        r: 1,
        g: 2,
        b: 3,
        a: 255,
    };
    let mut b1 = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(1, 1);
    b1.make_mut_slice()[0] = slint::Rgba8Pixel {
        r: 4,
        g: 5,
        b: 6,
        a: 255,
    };
    gpu.set_test_slot_images([slint::Image::from_rgba8(b0), slint::Image::from_rgba8(b1)]);
    assert!(gpu.is_ready());

    let palette = RadialPalette {
        base: [10, 20, 30],
        mid: [40, 50, 60],
        high: [70, 80, 90],
        tip: [100, 110, 120],
    };
    let img_a = gpu
        .queue_frame(&[0.25; ERB_BAND_COUNT], palette)
        .expect("slot 1 queued");
    let (slot_a, bars_a, pal_a) = gpu.take_dirty_for_test().expect("dirty after queue");
    assert_eq!(slot_a, 1);
    assert!((bars_a[0] - 0.25).abs() < 1e-6);
    assert_eq!(pal_a, palette);
    assert!(gpu.take_dirty_for_test().is_none());

    let img_b = gpu
        .queue_frame(&[0.75; ERB_BAND_COUNT], palette)
        .expect("slot 0 queued");
    assert_ne!(img_a, img_b);
    let (slot_b, _, _) = gpu.take_dirty_for_test().expect("dirty after second queue");
    assert_eq!(slot_b, 0);
}

struct EglApi {
    get_platform_display:
        unsafe extern "C" fn(u32, *mut core::ffi::c_void, *const isize) -> *mut core::ffi::c_void,
    initialize: unsafe extern "C" fn(*mut core::ffi::c_void, *mut i32, *mut i32) -> u32,
    bind_api: unsafe extern "C" fn(u32) -> u32,
    choose_config: unsafe extern "C" fn(
        *mut core::ffi::c_void,
        *const i32,
        *mut *mut core::ffi::c_void,
        i32,
        *mut i32,
    ) -> u32,
    create_context: unsafe extern "C" fn(
        *mut core::ffi::c_void,
        *mut core::ffi::c_void,
        *mut core::ffi::c_void,
        *const i32,
    ) -> *mut core::ffi::c_void,
    make_current: unsafe extern "C" fn(
        *mut core::ffi::c_void,
        *mut core::ffi::c_void,
        *mut core::ffi::c_void,
        *mut core::ffi::c_void,
    ) -> u32,
    get_proc: unsafe extern "C" fn(*const core::ffi::c_char) -> *const core::ffi::c_void,
    terminate: unsafe extern "C" fn(*mut core::ffi::c_void) -> u32,
}

unsafe fn load_egl_sym(
    lib: *mut core::ffi::c_void,
    name: &core::ffi::CStr,
) -> Option<*mut core::ffi::c_void> {
    // SAFETY: Caller guarantees `lib` is a valid `dlopen` handle.
    let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
    (!p.is_null()).then_some(p)
}

#[expect(
    clippy::missing_transmute_annotations,
    reason = "target fn-pointer type is fixed by each EglApi struct field"
)]
unsafe fn load_egl_api(egl_lib: *mut core::ffi::c_void) -> Option<EglApi> {
    // SAFETY: Caller guarantees `egl_lib` is a valid `libEGL.so.1` handle and
    // each symbol matches its standard C EGL prototype.
    unsafe {
        Some(EglApi {
            get_platform_display: core::mem::transmute(load_egl_sym(
                egl_lib,
                c"eglGetPlatformDisplay",
            )?),
            initialize: core::mem::transmute(load_egl_sym(egl_lib, c"eglInitialize")?),
            bind_api: core::mem::transmute(load_egl_sym(egl_lib, c"eglBindAPI")?),
            choose_config: core::mem::transmute(load_egl_sym(egl_lib, c"eglChooseConfig")?),
            create_context: core::mem::transmute(load_egl_sym(egl_lib, c"eglCreateContext")?),
            make_current: core::mem::transmute(load_egl_sym(egl_lib, c"eglMakeCurrent")?),
            get_proc: core::mem::transmute(load_egl_sym(egl_lib, c"eglGetProcAddress")?),
            terminate: core::mem::transmute(load_egl_sym(egl_lib, c"eglTerminate")?),
        })
    }
}

#[test]
fn radial_gpu_shader_and_fbo_lifecycle_via_surfaceless_egl() {
    use core::ffi::CStr;
    use std::cell::RefCell;
    use std::rc::Rc;

    // SAFETY: Loads system Mesa EGL/GLESv2 only for this surfaceless GLES 3.1 test.
    unsafe {
        let egl_lib = libc::dlopen(c"libEGL.so.1".as_ptr(), libc::RTLD_NOW);
        let gles_lib = libc::dlopen(c"libGLESv2.so.2".as_ptr(), libc::RTLD_NOW);
        if egl_lib.is_null() || gles_lib.is_null() {
            return;
        }
        let Some(egl) = load_egl_api(egl_lib) else {
            return;
        };

        let dpy = (egl.get_platform_display)(0x31DD, core::ptr::null_mut(), core::ptr::null());
        if dpy.is_null() {
            return;
        }
        let (mut maj, mut min) = (0, 0);
        if (egl.initialize)(dpy, &raw mut maj, &raw mut min) == 0 {
            return;
        }
        (egl.bind_api)(0x30A0);
        let cfg_attribs = [0x3040, 0x40, 0x3033, 0x01, 0x3038];
        let mut cfg = core::ptr::null_mut();
        let mut num = 0;
        if (egl.choose_config)(dpy, cfg_attribs.as_ptr(), &raw mut cfg, 1, &raw mut num) == 0
            || num == 0
        {
            (egl.terminate)(dpy);
            return;
        }
        let ctx_attribs = [0x3098, 3, 0x3038];
        let ctx = (egl.create_context)(dpy, cfg, core::ptr::null_mut(), ctx_attribs.as_ptr());
        if ctx.is_null()
            || (egl.make_current)(dpy, core::ptr::null_mut(), core::ptr::null_mut(), ctx) == 0
        {
            (egl.terminate)(dpy);
            return;
        }

        let shared = Rc::new(RefCell::new(
            screen_manager::visualizer::RadialGpuShared::new(),
        ));
        let proc_addr = |name: &CStr| {
            let p = libc::dlsym(gles_lib, name.as_ptr());
            if p.is_null() {
                (egl.get_proc)(name.as_ptr())
            } else {
                p
            }
        };
        screen_manager::visualizer::radial_gpu::exercise_gpu_notifier_with_proc_addr(
            &shared, &proc_addr,
        );
        let linear_shared = Rc::new(RefCell::new(
            screen_manager::visualizer::LinearGpuShared::new(),
        ));
        screen_manager::visualizer::exercise_linear_gpu_notifier_with_proc_addr(
            &linear_shared,
            &proc_addr,
        );
        (egl.make_current)(
            dpy,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        (egl.terminate)(dpy);
    }
}

#[test]
fn erb_hybrid_pooling_and_adaptive_agc_behavior() {
    use screen_manager::config::AgcMode;
    use screen_manager::visualizer::{AdaptiveWindowAgc, ErbBandMapper};

    let mut mapper = ErbBandMapper::new();
    let freqs: Arc<[f32]> = (0..128)
        .map(|i| 30.0 * (18_000.0_f32 / 30.0).powf(i as f32 / 127.0))
        .collect::<Vec<_>>()
        .into();

    // Stationary -20 dBFS flat pink-equivalent input with +4.25 dB/oct tilt.
    let mags = vec![-20.0_f32; 128];
    let bands_db = mapper.map_to_bands_db(&freqs, &mags, 4.25);
    assert!(bands_db.iter().all(|v| v.is_finite()));
    // Higher tilt increases treble relative to bass.
    let bands_flat = mapper.map_to_bands_db(&freqs, &mags, 0.0);
    assert!(bands_db[23] > bands_flat[23]);

    // Empty input produces NEG_INFINITY.
    let empty_db = mapper.map_to_bands_db(&Arc::from([]), &[], 4.25);
    assert!(empty_db.iter().all(|v| !v.is_finite()));

    let mut agc = AdaptiveWindowAgc::new();
    let dt = Duration::from_millis(25);

    // Below silence gate (-66 dBFS) -> silent & all zeros.
    let silent_db = [-75.0_f32; ERB_BAND_COUNT];
    let (silent_out, is_silent) = agc.process(&silent_db, dt, AgcMode::Normal, -66.0);
    assert!(is_silent);
    assert!(silent_out.iter().all(|&v| v == 0.0));

    // Active audio across Normal, Vivid, Lazy, and Off modes.
    let mut varied_db = [-45.0_f32; ERB_BAND_COUNT];
    for (i, slot) in varied_db.iter_mut().enumerate() {
        *slot = -50.0 + (i as f32) * 1.5;
    }
    for mode in [AgcMode::Normal, AgcMode::Vivid, AgcMode::Lazy, AgcMode::Off] {
        agc.reset();
        let (out, silent) = agc.process(&varied_db, dt, mode, -66.0);
        assert!(!silent);
        assert!(out.iter().all(|&v| (0.0..=1.0).contains(&v)));
        assert!(out[23] > out[0]);
    }
}

#[test]
fn organic_ballistics_gravity_echo_smoothing_beat_and_idle() {
    use screen_manager::config::{RadialStyle, RadialVizConfig};
    use screen_manager::visualizer::{OrganicBallistics, apply_spatial_smoothing};

    let mut ballistics = OrganicBallistics::new();
    let dt = Duration::from_millis(16);
    let wave_cfg = RadialVizConfig::liquid_halo_default();

    // Silence with idle_breath enabled raises idle_mix smoothly.
    let zeros = [0.0_f32; ERB_BAND_COUNT];
    let mut idle_step = ballistics.step(&zeros, dt, RadialStyle::Wave, &wave_cfg, true);
    for _ in 0..30 {
        idle_step = ballistics.step(&zeros, dt, RadialStyle::Wave, &wave_cfg, true);
    }
    assert!(idle_step.idle_mix > 0.25);

    // Kick impulse in bass bands triggers beat_pulse and raises bars & echo_bars.
    let mut kick = [0.0_f32; ERB_BAND_COUNT];
    for slot in kick.iter_mut().take(6) {
        *slot = 0.95;
    }
    let hit = ballistics.step(&kick, dt, RadialStyle::Wave, &wave_cfg, false);
    assert!(hit.beat_pulse > 0.0);
    assert!(hit.bars[0] > 0.2);

    // Release: echo_bars decays slower than primary bars.
    let mut decay = hit;
    let no_smooth_cfg = RadialVizConfig {
        smoothness_pct: 0,
        idle_breath: false,
        ..wave_cfg
    };
    for _ in 0..15 {
        decay = ballistics.step(&zeros, dt, RadialStyle::Wave, &no_smooth_cfg, false);
    }
    assert!(decay.echo_bars[0] >= decay.bars[0]);

    // Monstercat spatial smoothing on Petals/Bars must never bury peak caps inside bars.
    let mut spike = [0.0_f32; ERB_BAND_COUNT];
    spike[12] = 0.9;
    let petal_cfg = RadialVizConfig::circular_bars_default();
    let mut petal_b = OrganicBallistics::new();
    let petal_step = petal_b.step(&spike, dt, RadialStyle::Petals, &petal_cfg, false);
    for i in 0..ERB_BAND_COUNT {
        assert!(
            petal_step.peaks[i] >= petal_step.bars[i],
            "peak[{i}] ({}) < bar[{i}] ({})",
            petal_step.peaks[i],
            petal_step.bars[i]
        );
    }

    // Spatial smoothing: Gaussian reduces jaggedness; Monstercat preserves peak height.
    let gauss = apply_spatial_smoothing(
        &spike,
        RadialStyle::Wave,
        screen_manager::config::SymmetryMode::Mirror2,
        1.0,
    );
    assert!(gauss[12] < 0.9 && gauss[11] > 0.1 && gauss[13] > 0.1);
    let monstercat = apply_spatial_smoothing(
        &spike,
        RadialStyle::Petals,
        screen_manager::config::SymmetryMode::Mirror2,
        1.0,
    );
    assert!((monstercat[12] - 0.9).abs() < 1e-5);
    assert!(monstercat[11] > 0.5 && monstercat[13] > 0.5);

    // Radial360 wraps smoothing across the 12 o'clock seam (band 0 <-> band 23).
    let mut seam = [0.0_f32; ERB_BAND_COUNT];
    seam[0] = 1.0;
    let gauss_360 = apply_spatial_smoothing(
        &seam,
        RadialStyle::Wave,
        screen_manager::config::SymmetryMode::Radial360,
        1.0,
    );
    assert!(
        gauss_360[ERB_BAND_COUNT - 1] > 0.2,
        "Radial360 Gaussian smoothing should wrap across seam"
    );
    let bars_360 = apply_spatial_smoothing(
        &seam,
        RadialStyle::Bars,
        screen_manager::config::SymmetryMode::Radial360,
        1.0,
    );
    assert!(
        bars_360[ERB_BAND_COUNT - 1] > 0.6,
        "Radial360 Monstercat smoothing should wrap across seam"
    );
}

#[test]
fn oklch_palette_remapping_and_gradient_lut() {
    use screen_manager::visualizer::{GradientLut, RadialPalette, remap_palette_oklch};

    // Standard M3 dark-mode pastel palette (seed #6750A4).
    let m3 = RadialPalette {
        base: [0x4F, 0x37, 0x8B],
        mid: [0xD0, 0xBC, 0xFF],
        high: [0xCC, 0xC2, 0xDC],
        tip: [0xEF, 0xB8, 0xC8],
    };
    assert_eq!(remap_palette_oklch(m3, 0.0), m3);
    let vivid = remap_palette_oklch(m3, 1.05);
    assert_ne!(vivid.high, m3.high);
    assert_ne!(vivid.mid, m3.mid);

    // Monochrome cover stays neutral (R == G == B within 1 LSB).
    let mono = RadialPalette {
        base: [40, 40, 40],
        mid: [120, 120, 120],
        high: [180, 180, 180],
        tip: [220, 220, 220],
    };
    let mono_remapped = remap_palette_oklch(mono, 1.2);
    for stop in [
        mono_remapped.base,
        mono_remapped.mid,
        mono_remapped.high,
        mono_remapped.tip,
    ] {
        let max_c = stop[0].max(stop[1]).max(stop[2]);
        let min_c = stop[0].min(stop[1]).min(stop[2]);
        assert!(max_c - min_c <= 2, "monochrome stop drifted: {stop:?}");
    }

    let lut = GradientLut::from_palette(m3, 1.05);
    assert_eq!(lut.sample_u8(0.0), lut.cpu_rgb[0]);
    assert_eq!(lut.sample_u8(1.0), lut.cpu_rgb[63]);
    assert!(
        lut.gpu_rgb
            .iter()
            .flatten()
            .all(|c| (0.0..=1.0).contains(c))
    );
}

#[test]
fn radial_cpu_1d_polar_renderer_covers_all_styles_and_symmetries() {
    use screen_manager::config::{RadialStyle, SymmetryMode};
    use screen_manager::visualizer::{
        RADIAL_BUF_HEIGHT, RADIAL_BUF_WIDTH, RadialFftRenderer, RadialFrameParams,
        spoke_band_index_for,
    };

    for sym in [
        SymmetryMode::Mirror2,
        SymmetryMode::Radial360,
        SymmetryMode::Lotus3,
        SymmetryMode::Quad4,
    ] {
        for spoke in 0..48 {
            assert!(spoke_band_index_for(spoke, sym) < ERB_BAND_COUNT);
        }
    }

    let mut renderer = RadialFftRenderer::new();
    for style in [
        RadialStyle::Wave,
        RadialStyle::Aura,
        RadialStyle::Petals,
        RadialStyle::Bars,
    ] {
        let params = RadialFrameParams {
            bars: [0.65; ERB_BAND_COUNT],
            echo_bars: [0.55; ERB_BAND_COUNT],
            peaks: [0.85; ERB_BAND_COUNT],
            style,
            symmetry: SymmetryMode::Mirror2,
            vibrancy: 1.05,
            glow: 0.70,
            beat_pulse: 0.4,
            idle_mix: 0.2,
            show_peaks: true,
            elapsed_secs: 1.25,
            rotation_rad: 0.5,
            ..RadialFrameParams::default()
        };
        let img = renderer.render_frame(&params);
        assert_eq!(img.size().width, RADIAL_BUF_WIDTH);
        assert_eq!(img.size().height, RADIAL_BUF_HEIGHT);
        let rgba = img.to_rgba8_premultiplied().expect("rgba8");
        assert!(
            rgba.as_bytes().iter().any(|&b| b != 0),
            "style {style:?} produced empty frame"
        );
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "integration test covering all 4 visualizer subscreens"
)]
fn per_visualizer_settings_subscreens_and_reset_to_defaults() {
    use screen_manager::config::{AgcMode, CoreConfig, SymmetryMode};
    use screen_manager::settings_catalog::{
        RadialParam, SettingId, SettingTier, apply_step, apply_toggle, find_setting, row_state,
    };

    let fb = Framebuffer::new_mocked().0;
    let _fb_window = fb.init_platform().expect("init_platform");
    let window = MainWindow::new().expect("MainWindow builds");
    let shell = AppShell::new(window);

    // Every visualizer mode has its own non-empty settings sub-screen model.
    assert!(shell.window().get_viz_liquid_halo_settings().row_count() >= 9);
    assert!(shell.window().get_viz_nebula_ring_settings().row_count() >= 9);
    assert!(shell.window().get_viz_circular_bars_settings().row_count() >= 11);
    assert_eq!(shell.window().get_viz_silk_wave_settings().row_count(), 12);
    assert_eq!(shell.window().get_viz_aurora_settings().row_count(), 12);
    assert_eq!(
        shell.window().get_viz_spectrum_bars_settings().row_count(),
        12
    );
    assert_eq!(shell.window().get_viz_led_matrix_settings().row_count(), 13);

    // CircularBars supports toggling BarShape between Classic and Organic Petals.
    let shape_id = SettingId::Radial(VisualizerMode::CircularBars, RadialParam::BarShape);
    let mut shape_cfg = CoreConfig::default();
    assert!(apply_step(&mut shape_cfg, shape_id, 1));
    assert_eq!(
        shape_cfg.visualizer.circular_bars.bar_shape,
        screen_manager::config::BarShape::OrganicPetals
    );
    assert_eq!(
        row_state(&shape_cfg, find_setting(shape_id)).value_text,
        "Organic Petals"
    );

    // Mutate Liquid Halo settings via catalog and verify round-trip + reset.
    let mut cfg = CoreConfig::default();
    assert_eq!(
        find_setting(SettingId::VisualizerTilt).tier,
        SettingTier::Visualizer
    );
    assert_eq!(
        find_setting(SettingId::VisualizerSilenceGate).tier,
        SettingTier::Visualizer
    );
    assert!(apply_step(&mut cfg, SettingId::VisualizerTilt, 1));
    assert_eq!(
        row_state(&cfg, find_setting(SettingId::VisualizerTilt)).value_text,
        "+4.50 dB/oct"
    );
    assert!(apply_step(&mut cfg, SettingId::VisualizerSilenceGate, -1));
    assert_eq!(cfg.visualizer.silence_gate_db, -67);

    let sym_id = SettingId::Radial(VisualizerMode::LiquidHalo, RadialParam::Symmetry);
    let agc_id = SettingId::Radial(VisualizerMode::LiquidHalo, RadialParam::AgcMode);
    let glow_id = SettingId::Radial(VisualizerMode::LiquidHalo, RadialParam::Glow);
    let breath_id = SettingId::Radial(VisualizerMode::LiquidHalo, RadialParam::IdleBreath);
    assert!(apply_step(&mut cfg, sym_id, 1));
    assert_eq!(cfg.visualizer.liquid_halo.symmetry, SymmetryMode::Radial360);
    assert!(apply_step(&mut cfg, agc_id, 1));
    assert_eq!(cfg.visualizer.liquid_halo.agc_mode, AgcMode::Vivid);
    assert!(apply_step(&mut cfg, glow_id, 1));
    assert_eq!(cfg.visualizer.liquid_halo.glow_pct, 80);
    assert!(apply_toggle(&mut cfg, breath_id, false));
    assert!(!cfg.visualizer.liquid_halo.idle_breath);

    // Apply via shell and trigger UI Reset to Defaults for Liquid Halo (mode 0).
    shell.apply_config(&cfg);
    assert_eq!(
        shell.current_config().visualizer.liquid_halo.symmetry,
        SymmetryMode::Radial360
    );
    shell.window().invoke_reset_visualizer_settings(0);
    assert_eq!(
        shell.current_config().visualizer.liquid_halo,
        screen_manager::config::RadialVizConfig::liquid_halo_default()
    );

    // Resetting Spectrum Bars (mode 5) restores LinearVizConfig::spectrum_bars_default().
    shell
        .window()
        .invoke_setting_toggle("viz_spectrum_bars_show_grid".into(), true);
    assert!(shell.current_config().visualizer.spectrum_bars.show_grid);
    shell.window().invoke_reset_visualizer_settings(5);
    assert!(!shell.current_config().visualizer.spectrum_bars.show_grid);
    assert_eq!(
        shell.current_config().visualizer.spectrum_bars,
        screen_manager::config::LinearVizConfig::spectrum_bars_default()
    );

    // VisualizerSettings::validate rejects out-of-range fields on config load.
    let mut bad_viz = screen_manager::config::VisualizerSettings::default();
    bad_viz.validate().unwrap();
    bad_viz.tilt_quarter_db = 99;
    let _ = bad_viz.validate().unwrap_err();
    bad_viz.tilt_quarter_db = 17;
    bad_viz.liquid_halo.reactivity_pct = 200;
    let _ = bad_viz.validate().unwrap_err();

    // Long-press from Nebula Ring (mode 1) opens Nebula Ring settings, editing a setting keeps
    // mode 1, and Back returns to mode 1.
    shell.open_visualizer();
    shell.window().invoke_next_visualizer();
    assert_eq!(shell.window().get_visualizer_mode(), 1);
    shell.window().set_return_to_visualizer_on_back(true);
    shell.window().set_visualizer_active(false);
    shell.window().invoke_close_visualizer();
    shell.window().set_previous_tab(0);
    shell.window().set_active_tab(5);
    shell.window().set_show_visualizer(true);
    shell.window().set_active_visualizer_subscreen(1);
    shell
        .window()
        .invoke_setting_step("viz_nebula_ring_glow".into(), -1);
    assert_eq!(shell.window().get_visualizer_mode(), 1);
    shell.window().invoke_app_bar_back();
    assert!(shell.is_visualizer_active());
    assert_eq!(shell.window().get_visualizer_mode(), 1);
    assert_eq!(shell.window().get_active_visualizer_subscreen(), -1);
    assert!(!shell.window().get_return_to_visualizer_on_back());
    shell.shutdown_visualizer();
}

#[test]
fn partial_json_per_mode_defaults_and_setting_id_key_roundtrip() {
    // Partial per-mode JSON inherits that mode's curated defaults, not LiquidHalo's.
    let partial_json = r#"{"visualizer":{"circular_bars":{"glow_intensity_percent":20},"nebula_ring":{"glow_intensity_percent":50}}}"#;
    let parsed_partial: screen_manager::config::CoreConfig =
        serde_json::from_str(partial_json).expect("partial JSON should parse");
    assert_eq!(parsed_partial.visualizer.circular_bars.glow_pct, 20);
    assert_eq!(
        parsed_partial.visualizer.circular_bars.show_peaks,
        screen_manager::config::RadialVizConfig::circular_bars_default().show_peaks
    );
    assert_eq!(
        parsed_partial.visualizer.circular_bars.reactivity_pct,
        screen_manager::config::RadialVizConfig::circular_bars_default().reactivity_pct
    );
    assert_eq!(parsed_partial.visualizer.nebula_ring.glow_pct, 50);
    assert_eq!(
        parsed_partial.visualizer.nebula_ring.symmetry,
        screen_manager::config::RadialVizConfig::nebula_ring_default().symmetry
    );

    // Every SettingId in SettingId::ALL round-trips cleanly through key() -> from_key().
    for id in screen_manager::settings_catalog::SettingId::ALL {
        assert_eq!(
            screen_manager::settings_catalog::SettingId::from_key(id.key()),
            Some(id),
            "SettingId {id:?} failed key() -> from_key() round-trip"
        );
    }
}

#[test]
fn apply_for_mode_covers_all_modes_and_dirty_checks() {
    let fb = Framebuffer::new_mocked().0;
    let _fb_window = fb.init_platform().expect("init_platform");
    let window = MainWindow::new().expect("MainWindow builds");
    let bridge = VisualizerUiState::new();
    bridge.bind_to_window(&window);

    let mut settings = screen_manager::config::VisualizerSettings::default();
    settings.liquid_halo.rotation_deg_per_sec = 0;
    let mut out = VisualizerOutput {
        spectrum_bars: [0.5; ERB_BAND_COUNT],
        spectrum_peaks: [0.7; ERB_BAND_COUNT],
        echo_bars: [0.4; ERB_BAND_COUNT],
        ..VisualizerOutput::default()
    };

    // Initial LiquidHalo render, then identical second frame (hits skip path), then incremental deltas.
    bridge.apply_for_mode(&window, VisualizerMode::LiquidHalo, &settings, &out);
    bridge.apply_for_mode(&window, VisualizerMode::LiquidHalo, &settings, &out);

    out.echo_bars[0] = 0.9;
    bridge.apply_for_mode(&window, VisualizerMode::LiquidHalo, &settings, &out);

    out.beat_pulse = 0.4;
    bridge.apply_for_mode(&window, VisualizerMode::LiquidHalo, &settings, &out);
    out.beat_pulse = 0.0;
    out.idle_mix = 0.5;
    bridge.apply_for_mode(&window, VisualizerMode::LiquidHalo, &settings, &out);
    out.idle_mix = 0.0;
    // First frame after motion decays below threshold submits a final settling frame,
    // and the subsequent identical frame skips rendering.
    bridge.apply_for_mode(&window, VisualizerMode::LiquidHalo, &settings, &out);
    bridge.apply_for_mode(&window, VisualizerMode::LiquidHalo, &settings, &out);

    settings.liquid_halo.glow_pct = 50;
    bridge.apply_for_mode(&window, VisualizerMode::LiquidHalo, &settings, &out);

    // NebulaRing (Aura continuous motion), CircularBars (Classic + OrganicPetals + peaks), LinearSpectrum.
    bridge.apply_for_mode(&window, VisualizerMode::NebulaRing, &settings, &out);
    bridge.apply_for_mode(&window, VisualizerMode::CircularBars, &settings, &out);
    out.spectrum_peaks[3] = 0.99;
    bridge.apply_for_mode(&window, VisualizerMode::CircularBars, &settings, &out);

    settings.circular_bars.bar_shape = screen_manager::config::BarShape::OrganicPetals;
    bridge.apply_for_mode(&window, VisualizerMode::CircularBars, &settings, &out);

    bridge.apply_for_mode(&window, VisualizerMode::SilkWave, &settings, &out);
    assert_eq!(
        window.get_viz_linear_image().size(),
        [
            screen_manager::visualizer::LINEAR_BUF_WIDTH,
            screen_manager::visualizer::LINEAR_BUF_HEIGHT,
        ]
        .into()
    );
    // Subsequent identical frame skips re-rendering; switching linear modes triggers redraw.
    bridge.apply_for_mode(&window, VisualizerMode::SilkWave, &settings, &out);
    bridge.apply_for_mode(&window, VisualizerMode::NorthernAurora, &settings, &out);
    bridge.apply_for_mode(&window, VisualizerMode::SpectrumBars, &settings, &out);
    bridge.apply_for_mode(&window, VisualizerMode::LedMatrix, &settings, &out);
}

#[test]
fn settings_catalog_full_matrix_and_config_validation() {
    use screen_manager::config::{AgcMode, BarShape, CoreConfig, RadialVizConfig, SymmetryMode};
    use screen_manager::settings_catalog::{
        RadialParam, SettingId, SettingTier, apply_step, apply_toggle, find_setting, row_state,
    };

    let mut cfg = CoreConfig::default();
    for id in SettingId::ALL {
        let desc = find_setting(id);
        let _ = row_state(&cfg, desc);
        let _ = apply_toggle(&mut cfg, id, true);
        let _ = apply_toggle(&mut cfg, id, false);
        let _ = apply_step(&mut cfg, id, 1);
        let _ = apply_step(&mut cfg, id, -1);
    }

    // Linear modes have no radial_config, so radial toggles/steps return false without panicking.
    for param in [
        RadialParam::IdleBreath,
        RadialParam::ShowPeaks,
        RadialParam::Glow,
    ] {
        let lin_id = SettingId::Radial(VisualizerMode::SpectrumBars, param);
        assert!(!apply_toggle(&mut cfg, lin_id, true));
        assert!(!apply_step(&mut cfg, lin_id, 1));
    }
    assert!(!apply_step(&mut cfg, SettingId::MarqueeFps, 1));
    assert!(!apply_step(&mut cfg, SettingId::VolumeStepPercent, 0));

    assert!(SettingTier::Advanced.is_advanced());
    assert!(!SettingTier::Visualizer.is_advanced());
    assert_eq!(
        SettingTier::for_visualizer(VisualizerMode::LiquidHalo),
        SettingTier::VizLiquidHalo
    );

    // Exercise enum cycling + display names + invalid RadialVizConfig bounds.
    let mut bar = BarShape::Classic;
    bar = bar.toggled();
    assert_eq!(bar, BarShape::OrganicPetals);
    assert_ne!(bar.display_name(), "");

    let sym = SymmetryMode::Mirror2.next().prev();
    assert_eq!(sym, SymmetryMode::Mirror2);
    assert_ne!(sym.display_name(), "");

    let agc = AgcMode::Normal.next().prev();
    assert_eq!(agc, AgcMode::Normal);
    assert_ne!(agc.display_name(), "");

    for mut bad in [
        RadialVizConfig {
            reactivity_pct: 101,
            ..RadialVizConfig::default()
        },
        RadialVizConfig {
            smoothness_pct: 101,
            ..RadialVizConfig::default()
        },
        RadialVizConfig {
            vibrancy_pct: 151,
            ..RadialVizConfig::default()
        },
        RadialVizConfig {
            glow_pct: 101,
            ..RadialVizConfig::default()
        },
        RadialVizConfig {
            beat_accent_pct: 101,
            ..RadialVizConfig::default()
        },
        RadialVizConfig {
            rotation_deg_per_sec: 31,
            ..RadialVizConfig::default()
        },
        RadialVizConfig {
            rotation_deg_per_sec: -31,
            ..RadialVizConfig::default()
        },
    ] {
        let _ = bad.validate("test").unwrap_err();
        bad = bad.sanitized();
        bad.validate("test").expect("sanitized config is valid");
    }
}

#[test]
fn linear_viz_config_presets_and_validation() {
    use screen_manager::config::LinearVizConfig;

    for mode in [
        VisualizerMode::SilkWave,
        VisualizerMode::NorthernAurora,
        VisualizerMode::SpectrumBars,
        VisualizerMode::LedMatrix,
    ] {
        let cfg = LinearVizConfig::default_for(mode);
        cfg.validate(mode.slug())
            .expect("curated mode default is valid");
        assert!(mode.is_linear());
        assert!(mode.linear_style().is_some());
    }

    for mut bad in [
        LinearVizConfig {
            reactivity_pct: 101,
            ..LinearVizConfig::default()
        },
        LinearVizConfig {
            smoothness_pct: 101,
            ..LinearVizConfig::default()
        },
        LinearVizConfig {
            vibrancy_pct: 151,
            ..LinearVizConfig::default()
        },
        LinearVizConfig {
            glow_pct: 101,
            ..LinearVizConfig::default()
        },
        LinearVizConfig {
            beat_accent_pct: 101,
            ..LinearVizConfig::default()
        },
        LinearVizConfig {
            reflex_ratio_pct: 46,
            ..LinearVizConfig::default()
        },
    ] {
        let _ = bad.validate("test").unwrap_err();
        bad = bad.sanitized();
        bad.validate("test")
            .expect("sanitized linear config is valid");
    }
}

#[test]
fn linear_settings_catalog_roundtrip() {
    use screen_manager::config::{
        CoreConfig, HorizonMode, LedPitch, LinearPeakStyle, VisualizerSettings,
    };
    use screen_manager::settings_catalog::{
        LinearParam, apply_step, apply_toggle, find_setting, row_state,
    };

    let mut cfg = CoreConfig::default();

    assert!(apply_step(
        &mut cfg,
        SettingId::Linear(VisualizerMode::SpectrumBars, LinearParam::Horizon),
        1
    ));
    assert_eq!(cfg.visualizer.spectrum_bars.horizon, HorizonMode::Symmetric);

    assert!(apply_step(
        &mut cfg,
        SettingId::Linear(VisualizerMode::SpectrumBars, LinearParam::PeakStyle),
        1
    ));
    assert_eq!(
        cfg.visualizer.spectrum_bars.peak_style,
        LinearPeakStyle::FadeCap
    );

    assert!(apply_step(
        &mut cfg,
        SettingId::Linear(VisualizerMode::LedMatrix, LinearParam::LedPitch),
        1
    ));
    assert_eq!(cfg.visualizer.led_matrix.led_pitch, LedPitch::Classic10);
    assert!(apply_step(
        &mut cfg,
        SettingId::Linear(VisualizerMode::SpectrumBars, LinearParam::AgcMode),
        1
    ));

    for param in [
        LinearParam::Reactivity,
        LinearParam::Smoothness,
        LinearParam::Vibrancy,
        LinearParam::Glow,
        LinearParam::BeatAccent,
        LinearParam::ReflexRatio,
    ] {
        let id = SettingId::Linear(VisualizerMode::SpectrumBars, param);
        assert!(apply_step(&mut cfg, id, 1));
        let _ = row_state(&cfg, find_setting(id));
    }
    assert!(apply_toggle(
        &mut cfg,
        SettingId::Linear(VisualizerMode::SpectrumBars, LinearParam::Layout),
        false
    ));

    // Partial per-mode JSON inherits each mode's curated defaults, not SilkWave's.
    let partial: VisualizerSettings = serde_json::from_str(
        r#"{"northern_aurora":{"glow_intensity_percent":77},"led_matrix":{"show_grid":false}}"#,
    )
    .expect("partial linear settings JSON");
    assert_eq!(partial.northern_aurora.glow_pct, 77);
    assert_eq!(
        partial.northern_aurora.horizon,
        screen_manager::config::LinearVizConfig::northern_aurora_default().horizon
    );
    assert!(!partial.led_matrix.show_grid);
    assert_eq!(
        partial.led_matrix.peak_style,
        screen_manager::config::LinearVizConfig::led_matrix_default().peak_style
    );
    assert!(apply_toggle(
        &mut cfg,
        SettingId::Linear(VisualizerMode::SpectrumBars, LinearParam::ShowGrid),
        true
    ));
    assert!(cfg.visualizer.spectrum_bars.show_grid);
    assert!(apply_toggle(
        &mut cfg,
        SettingId::Linear(VisualizerMode::SpectrumBars, LinearParam::IdleBreath),
        false
    ));
    assert!(!cfg.visualizer.spectrum_bars.idle_breath);

    assert_eq!(
        screen_manager::config::LinearLayout::CenterBass.toggled(),
        screen_manager::config::LinearLayout::ClassicLR
    );
}

#[test]
fn organic_ballistics_gravity_peaks_hold_drop_and_fade() {
    use screen_manager::config::{RadialStyle, RadialVizConfig};
    use screen_manager::visualizer::OrganicBallistics;

    let mut ballistics = OrganicBallistics::new();
    let cfg = RadialVizConfig {
        smoothness_pct: 0,
        idle_breath: false,
        ..RadialVizConfig::circular_bars_default()
    };
    let mut kick = [0.0_f32; ERB_BAND_COUNT];
    kick[0] = 0.95;

    let dt = Duration::from_millis(16);
    for _ in 0..8 {
        let _ = ballistics.step(&kick, dt, RadialStyle::Bars, &cfg, false);
    }
    let zeros = [0.0_f32; ERB_BAND_COUNT];

    // During 350 ms hold: peak stays latched while bar drops.
    let mut hold_step = ballistics.step(&zeros, dt, RadialStyle::Bars, &cfg, false);
    for _ in 0..10 {
        hold_step = ballistics.step(&zeros, dt, RadialStyle::Bars, &cfg, false);
    }
    assert!(hold_step.peaks[0] > 0.7);
    assert!(hold_step.peak_alphas[0] > 0.9);

    // After hold + 750 ms fade: peak drops via gravity and fades to 0 alpha.
    let mut settled = hold_step;
    for _ in 0..70 {
        settled = ballistics.step(&zeros, dt, RadialStyle::Bars, &cfg, false);
    }
    assert!(settled.peaks[0] < 0.1);
    assert!(settled.peak_alphas[0] < 0.05);
}

#[test]
fn linear_cpu_renderer_produces_pixels_for_all_styles_and_topologies() {
    use screen_manager::config::{
        HorizonMode, LedPitch, LinearLayout, LinearPeakStyle, LinearStyle,
    };
    use screen_manager::visualizer::{
        LINEAR_BUF_HEIGHT, LINEAR_BUF_WIDTH, LinearFrameParams, LinearSpectrumRenderer,
    };

    let mut renderer = LinearSpectrumRenderer::new();
    let mut bars = [0.25_f32; ERB_BAND_COUNT];
    bars[0] = 0.95;
    bars[12] = 0.65;
    bars[23] = 0.40;
    let peaks = [0.85_f32; ERB_BAND_COUNT];
    let peak_alphas = [0.90_f32; ERB_BAND_COUNT];

    for style in [
        LinearStyle::SilkWave,
        LinearStyle::Pillars,
        LinearStyle::Aurora,
        LinearStyle::LedMatrix,
    ] {
        for (layout, horizon) in [
            (LinearLayout::CenterBass, HorizonMode::Reflex),
            (LinearLayout::ClassicLR, HorizonMode::Symmetric),
            (LinearLayout::ClassicLR, HorizonMode::Grounded),
        ] {
            let params = LinearFrameParams {
                bars,
                echo_bars: bars,
                peaks,
                peak_alphas,
                style,
                layout,
                horizon,
                peak_style: LinearPeakStyle::GravityEmber,
                led_pitch: LedPitch::Classic10,
                show_grid: true,
                idle_mix: 0.3,
                beat_pulse: 0.4,
                elapsed_secs: 1.5,
                ..LinearFrameParams::default()
            };
            let img = renderer.render_frame(&params);
            assert_eq!(img.size(), [LINEAR_BUF_WIDTH, LINEAR_BUF_HEIGHT].into());
            let rgba = img.to_rgba8().expect("CPU buffer converts to rgba8");
            assert!(
                rgba.as_bytes().iter().any(|&b| b > 0),
                "expected non-empty pixels for {style:?} / {layout:?} / {horizon:?}"
            );
        }
    }
}

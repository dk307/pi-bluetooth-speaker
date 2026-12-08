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
    ERB_BAND_COUNT, ErbBandMapper, SpectrumBallistics, erb_to_hz, hz_to_erb, normalize_dbfs,
    smoothing_coeff,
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
fn spectrum_ballistics_frame_rate_independent_and_peak_hold() {
    let mut b30 = SpectrumBallistics::new();
    let mut b60 = SpectrumBallistics::new();
    let target = [0.8_f32; ERB_BAND_COUNT];

    let dt30 = Duration::from_secs_f64(1.0 / 30.0);
    let dt60 = Duration::from_secs_f64(1.0 / 60.0);

    let (bars30, _) = b30.step(&target, dt30);
    let _ = b60.step(&target, dt60);
    let (bars60, _) = b60.step(&target, dt60);
    assert!((bars30[0] - bars60[0]).abs() < 1e-4);

    assert!((smoothing_coeff(dt30, 0.015) - 0.892).abs() < 0.01);
    assert!((smoothing_coeff(dt60, 0.015) - 0.671).abs() < 0.01);
    assert!((smoothing_coeff(dt30, 0.180) - 0.169).abs() < 0.01);

    let mut ballistics = SpectrumBallistics::new();
    let (bars, peaks) = ballistics.step(&[1.0; ERB_BAND_COUNT], Duration::from_millis(100));
    let latched_peak = peaks[0];
    assert!(latched_peak >= bars[0]);

    let zero = [0.0; ERB_BAND_COUNT];
    let (_, peaks_during_hold) = ballistics.step(&zero, Duration::from_millis(300));
    assert!((peaks_during_hold[0] - latched_peak).abs() < 1e-5);

    let (_, peaks_after_hold) = ballistics.step(&zero, Duration::from_millis(400));
    assert!(peaks_after_hold[0] < latched_peak);
}

#[test]
fn settings_catalog_spectrum_style_and_fps_toggles() {
    use screen_manager::config::{CoreConfig, VisualizerAutoStartSecs};
    use screen_manager::settings_catalog::{SettingTier, apply_step, find_setting, row_state};

    let mut cfg = CoreConfig::default();
    assert!(cfg.spectrum_led_mask);
    assert!(!cfg.visualizer_force_60fps);
    assert!(cfg.visualizer_auto_start);
    assert_eq!(cfg.visualizer_auto_start_secs.value(), 5);
    assert_eq!(cfg.default_visualizer, VisualizerMode::RadialFft);

    assert!(apply_toggle(&mut cfg, SettingId::SpectrumLedMask, false));
    assert!(!cfg.spectrum_led_mask);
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
        find_setting(SettingId::SpectrumLedMask).tier,
        SettingTier::Visualizer
    );

    assert!(apply_toggle(
        &mut cfg,
        SettingId::VisualizerAutoStart,
        false
    ));
    assert!(!cfg.visualizer_auto_start);
    assert_eq!(
        row_state(&cfg, find_setting(SettingId::DefaultVisualizer)).value_text,
        "Circular Bars"
    );
    assert!(apply_step(&mut cfg, SettingId::DefaultVisualizer, 1));
    assert_eq!(cfg.default_visualizer, VisualizerMode::LinearSpectrum);
    assert_eq!(
        row_state(&cfg, find_setting(SettingId::DefaultVisualizer)).value_text,
        "Spectrum Bars"
    );
    assert!(apply_step(&mut cfg, SettingId::DefaultVisualizer, -1));
    assert_eq!(cfg.default_visualizer, VisualizerMode::RadialFft);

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
    assert_eq!(VisualizerMode::RadialFft.slug(), "radial_fft");
    assert_eq!(VisualizerMode::LinearSpectrum.slug(), "linear_spectrum");
    assert_eq!(
        VisualizerMode::parse_slug("radial_fft"),
        Ok(VisualizerMode::RadialFft)
    );
    assert_eq!(
        VisualizerMode::parse_slug("linear_spectrum"),
        Ok(VisualizerMode::LinearSpectrum)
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
        default_visualizer: VisualizerMode::LinearSpectrum,
        ..CoreConfig::default()
    };
    shell.apply_config(&cfg);

    let roundtrip = shell.current_config();
    assert!(!roundtrip.visualizer_auto_start);
    assert_eq!(roundtrip.visualizer_auto_start_secs.value(), 12);
    assert_eq!(roundtrip.default_visualizer, VisualizerMode::LinearSpectrum);

    // Opening the visualizer uses the configured default mode (LinearSpectrum = 1).
    shell.open_visualizer();
    assert!(shell.is_visualizer_active());
    assert_eq!(shell.window().get_visualizer_mode(), 1);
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
        default_visualizer: VisualizerMode::LinearSpectrum,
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
    assert_eq!(shell.window().get_visualizer_mode(), 1);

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

    ctrl.set_active_mode(Some(VisualizerMode::RadialFft), false);
    let radial_out = poll_until_positive(&mut ctrl, Duration::from_secs(10));
    assert!(radial_out.spectrum_bars.iter().any(|&v| v > 0.0));

    // Switching to LinearSpectrum keeps the stream active seamlessly.
    ctrl.set_active_mode(Some(VisualizerMode::LinearSpectrum), false);
    let linear_out = ctrl.tick(Instant::now() + Duration::from_millis(30));
    assert!(linear_out.spectrum_bars.iter().any(|&v| v > 0.0));

    // Enabling 60 FPS restarts stream at 60 Hz cleanly.
    ctrl.set_active_mode(Some(VisualizerMode::RadialFft), true);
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

    // Switch to Linear Spectrum mode (mode 1) via swipe callback
    shell.window().invoke_next_visualizer();
    assert_eq!(shell.window().get_visualizer_mode(), 1);
    let _ = fb.render_frame(&fb_window);

    // Switch back via prev_visualizer
    shell.window().invoke_prev_visualizer();
    assert_eq!(shell.window().get_visualizer_mode(), 0);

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
fn visualizer_bridge_updates_24_band_vec_model() {
    let fb = Framebuffer::new_mocked().0;
    let _fb_window = fb.init_platform().expect("init_platform");
    let window = MainWindow::new().expect("MainWindow builds");
    let bridge = VisualizerUiState::new();
    bridge.bind_to_window(&window);

    let out = VisualizerOutput {
        spectrum_bars: [0.6; ERB_BAND_COUNT],
        spectrum_peaks: [0.8; ERB_BAND_COUNT],
    };
    bridge.apply_output(&out);

    let bands = window.get_viz_spectrum_bands();
    assert_eq!(bands.row_count(), ERB_BAND_COUNT);
    let first = bands.row_data(0).unwrap();
    assert!((first.value - 0.6).abs() < 1e-5);
    assert!((first.peak - 0.8).abs() < 1e-5);

    // Sub-pixel change (< 0.003) is skipped to avoid unnecessary VecModel dirtying.
    let jitter = VisualizerOutput {
        spectrum_bars: [0.601; ERB_BAND_COUNT],
        spectrum_peaks: [0.801; ERB_BAND_COUNT],
    };
    bridge.apply_output(&jitter);
    assert!((bands.row_data(0).unwrap().value - 0.6).abs() < 1e-5);

    // Radial FFT mode renders a 228x228 SharedPixelBuffer image with non-zero pixels.
    bridge.apply_for_mode(&window, VisualizerMode::RadialFft, &out);
    let radial_img = window.get_viz_radial_image();
    assert_eq!(radial_img.size().width, 228);
    assert_eq!(radial_img.size().height, 228);
    let rgba = radial_img.to_rgba8_premultiplied().expect("rgba8 buffer");
    assert!(rgba.as_bytes().iter().any(|&b| b != 0));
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
    };

    ThemePreset::McIntoshBlue.apply(&window);
    bridge.apply_for_mode(&window, VisualizerMode::RadialFft, &out);
    let mcintosh_bytes = window
        .get_viz_radial_image()
        .to_rgba8_premultiplied()
        .expect("mcintosh buffer")
        .as_bytes()
        .to_vec();

    // Switching theme with identical spectrum values must still re-render with the new palette.
    ThemePreset::MarantzAmber.apply(&window);
    bridge.apply_for_mode(&window, VisualizerMode::RadialFft, &out);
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
        RADIAL_GPU_SIZE, RadialGpuShared, RadialPalette, spoke_band_index,
    };

    assert_eq!(RADIAL_GPU_SIZE, 456);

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
        screen_manager::visualizer::radial_gpu::exercise_gpu_notifier_with_proc_addr(
            &shared,
            &|name: &CStr| {
                let p = libc::dlsym(gles_lib, name.as_ptr());
                if p.is_null() {
                    (egl.get_proc)(name.as_ptr())
                } else {
                    p
                }
            },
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

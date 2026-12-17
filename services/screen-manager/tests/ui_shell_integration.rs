//! Integration tests for the UI Shell and Unified Global Theme System (Sections 3 & 3.1).

/// Simulates the `bt-monitor` worker: drains queued transport commands,
/// executes them on the device, and applies authoritative state to the UI.
/// Simulates the `amp-volume` worker: drains amp commands, applies them to the
/// mocked audio-manager client, and publishes the authoritative read-back.
#[cfg(feature = "ui")]
fn drain_amp_commands(
    amp_commands: &screen_manager::volume::AmpVolumeCommandQueue,
    client: &screen_manager::volume::AmpVolumeClient,
    shell: &screen_manager::ui::AppShell,
) {
    for command in amp_commands.drain() {
        let state = client.apply(command).expect("mock amp write");
        shell.apply_amp_volume(&state);
    }
}

#[cfg(feature = "ui")]
fn drain_worker_commands(
    bt: &speaker_bluetooth::BluetoothDevice,
    commands: &speaker_bluetooth::TransportCommandQueue,
    shell: &screen_manager::ui::AppShell,
) {
    for command in commands.drain() {
        match command {
            speaker_bluetooth::TransportCommand::TogglePlayPause => {
                let _ = bt.player_toggle();
            }
            speaker_bluetooth::TransportCommand::NextTrack => {
                let _ = bt.player_next();
            }
            speaker_bluetooth::TransportCommand::PreviousTrack => {
                let _ = bt.player_previous();
            }
            speaker_bluetooth::TransportCommand::Seek(pos) => {
                let _ = bt.player_seek(pos);
            }
        }
    }
    if let Ok(status) = bt.status() {
        if let Some(playback) = status.playback {
            shell.refresh_playback_display(&playback);
        }
        if let Some(pcm) = status.pcms.first() {
            shell.apply_pcm_stream(pcm);
        }
    }
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_defaults_and_property_updates() {
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow, ThemePreset};

    let fb = Framebuffer::new_mocked().0;
    let _window = fb.init_platform().expect("Failed to initialize platform");

    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    // Initial defaults
    assert_eq!(shell.current_tab(), 0);
    assert_eq!(shell.current_theme(), ThemePreset::McIntoshBlue);
    assert_eq!(shell.window().get_active_tab(), 0);
    assert_eq!(shell.window().get_active_source(), "Bluetooth");
    assert_eq!(shell.window().get_stream_codec(), "aptX-HD");
    assert_eq!(shell.window().get_stream_sample_rate(), "48 kHz");
    assert_eq!(shell.window().get_stream_bit_depth(), "16-bit");
    assert_eq!(shell.window().get_volume_value(), 75.0);
    assert_eq!(shell.volume(), 75.0);
    assert!(
        !shell.show_stream_specs(),
        "aptX-HD is fixed bitrate so specs must be hidden"
    );

    // Codec fixed vs variable spec toggles
    shell.set_stream_codec("LDAC");
    assert!(
        shell.show_stream_specs(),
        "LDAC has variable bitrate/sample rate and must show specs"
    );
    shell.set_stream_codec("aptX");
    assert!(
        !shell.show_stream_specs(),
        "aptX is fixed 44.1kHz 16-bit and must hide specs"
    );
    shell.set_stream_codec("AAC");
    assert!(
        shell.show_stream_specs(),
        "AAC has variable sample rate/bit depth and must show specs"
    );
    shell.set_stream_codec("aptX-HD");
    assert!(
        !shell.show_stream_specs(),
        "aptX-HD is fixed and must hide specs"
    );

    // Volume adjustment
    shell.set_volume(85.0);
    assert_eq!(shell.volume(), 85.0);
    assert_eq!(shell.window().get_volume_value(), 85.0);

    // CD Player service enablement & tab synchronization
    assert!(!shell.is_cd_enabled());
    assert!(!shell.window().get_cd_enabled());
    shell.set_tab(3);
    assert_eq!(
        shell.current_tab(),
        0,
        "tab 3 should fall back to 0 when cd is disabled"
    );

    shell.set_cd_enabled(true);
    assert!(shell.is_cd_enabled());
    assert!(shell.window().get_cd_enabled());
    shell.set_tab(3);
    assert_eq!(
        shell.current_tab(),
        3,
        "tab 3 should be accessible when cd is enabled"
    );

    shell.set_cd_enabled(false);
    assert!(!shell.is_cd_enabled());
    assert_eq!(
        shell.current_tab(),
        0,
        "disabling cd while on tab 3 must reset to tab 0"
    );

    // Re-enable CD for general tab testing (0..=5)
    shell.set_cd_enabled(true);
    for tab in 0..=5 {
        shell.set_tab(tab);
        assert_eq!(shell.current_tab(), tab);
        assert_eq!(shell.window().get_active_tab(), tab);
    }

    // Boundary clamping for tab
    shell.set_tab(-5);
    assert_eq!(shell.current_tab(), 0);
    shell.set_tab(99);
    assert_eq!(shell.current_tab(), 5);

    // Status bar updates
    shell.set_source("CD Player");
    assert_eq!(shell.window().get_active_source(), "CD Player");

    shell.set_track_or_device("Dire Straits - Sultans of Swing");
    assert_eq!(
        shell.window().get_track_or_device(),
        "Dire Straits - Sultans of Swing"
    );

    shell.set_stream_codec("CD-DA 44.1kHz");
    assert_eq!(shell.window().get_stream_codec(), "CD-DA 44.1kHz");

    // Track metadata
    shell.set_track_metadata("Money for Nothing", "Dire Straits", "Brothers in Arms");
    assert_eq!(shell.window().get_track_title(), "Money for Nothing");
    assert_eq!(shell.window().get_track_artist(), "Dire Straits");
    assert_eq!(shell.window().get_track_album(), "Brothers in Arms");

    // Volume updates & NaN guards
    shell.set_volume(82.5);
    assert_eq!(shell.window().get_volume_value(), 82.5);
    shell.set_volume(150.0);
    assert_eq!(shell.window().get_volume_value(), 100.0);
    shell.set_volume(-10.0);
    assert_eq!(shell.window().get_volume_value(), 0.0);
    shell.set_volume(f32::NAN);
    assert_eq!(shell.window().get_volume_value(), 0.0);
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_theme_cycling_and_hot_swapping() {
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow, ThemePreset};

    let fb = Framebuffer::new_mocked().0;
    let _window = fb.init_platform().expect("Failed to initialize platform");

    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    assert_eq!(shell.current_theme(), ThemePreset::McIntoshBlue);

    // Test cyclic theme switching
    assert_eq!(shell.cycle_theme(), ThemePreset::MarantzAmber);
    assert_eq!(shell.current_theme(), ThemePreset::MarantzAmber);

    assert_eq!(shell.cycle_theme(), ThemePreset::CyberpunkNeon);
    assert_eq!(shell.current_theme(), ThemePreset::CyberpunkNeon);

    assert_eq!(shell.cycle_theme(), ThemePreset::StudioDark);
    assert_eq!(shell.current_theme(), ThemePreset::StudioDark);

    assert_eq!(shell.cycle_theme(), ThemePreset::Peppy);
    assert_eq!(shell.current_theme(), ThemePreset::Peppy);

    assert_eq!(shell.cycle_theme(), ThemePreset::McIntoshBlue);
    assert_eq!(shell.current_theme(), ThemePreset::McIntoshBlue);

    // Explicit application
    shell.apply_theme(ThemePreset::CyberpunkNeon);
    assert_eq!(shell.current_theme(), ThemePreset::CyberpunkNeon);
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_callbacks_and_debug_formatting() {
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow, ThemePreset};

    let fb = Framebuffer::new_mocked().0;
    let _window = fb.init_platform().expect("Failed to initialize platform");

    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    // Verify debug formatting
    let debug_str = format!("{shell:?}");
    assert!(debug_str.contains("AppShell"));
    assert!(debug_str.contains("active_theme"));
    assert!(debug_str.contains("active_tab"));

    // Invoke callbacks through Slint window bindings
    shell.window().invoke_source_clicked();
    shell.window().invoke_night_mode_clicked();
    shell.window().invoke_volume_changed(50.0);
    shell.window().invoke_toggle_play_pause();

    // Invoke tab selection callback (CD disabled falls back to 0)
    shell.window().invoke_tab_selected(3);
    assert_eq!(shell.current_tab(), 0);
    assert_eq!(shell.window().get_active_tab(), 0);

    // Invoke tab selection with CD enabled
    shell.set_cd_enabled(true);
    shell.window().invoke_tab_selected(3);
    assert_eq!(shell.current_tab(), 3);
    assert_eq!(shell.window().get_active_tab(), 3);

    // Invoke tab selection with out-of-range index (clamps to 5)
    shell.window().invoke_tab_selected(99);
    assert_eq!(shell.current_tab(), 5);
    assert_eq!(shell.window().get_active_tab(), 5);

    // Invoke theme selection callback
    shell.window().invoke_select_theme(1);
    assert_eq!(shell.current_theme(), ThemePreset::MarantzAmber);

    // Cycle theme via the programmatic API (the Slint cycle_theme callback
    // chain was removed with the Cycle Next Theme button).
    let _ = shell.cycle_theme();
    assert_eq!(shell.current_theme(), ThemePreset::CyberpunkNeon);
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_renders_to_framebuffer() {
    use screen_manager::ui::{AppShell, Bgrx8888Pixel, Framebuffer, MainWindow};
    use slint::ComponentHandle;

    let mut fb = Framebuffer::new_mocked().0;
    let window = fb.init_platform().expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    shell.window().show().expect("Failed to show MainWindow");
    let rendered = fb.render_frame(&window).expect("Render frame failed");
    assert!(rendered);
    assert_eq!(fb.render_count(), 1);

    // Verify non-empty pixel render (dark chassis background drawn across 800x480)
    let non_zero_pixels = fb
        .pixels()
        .iter()
        .filter(|p| **p != Bgrx8888Pixel::default())
        .count();
    assert!(
        non_zero_pixels > 0,
        "Rendered frame must contain drawn pixels across the 800x480 canvas"
    );
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_now_playing_properties_and_playback_state() {
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow};
    use speaker_bluetooth::BtPlaybackState;

    let fb = Framebuffer::new_mocked().0;
    let _window = fb.init_platform().expect("Failed to initialize platform");

    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    // Initial state
    assert!(!shell.is_playing());
    assert!(!shell.is_muted());
    assert_eq!(shell.window().get_progress_ratio(), 0.0);
    assert_eq!(shell.window().get_position_text(), "0:00");
    assert_eq!(shell.window().get_duration_text(), "0:00");

    // Playback state updates
    shell.set_playback_state(true, 65_000, 195_000);
    assert!(shell.is_playing());
    assert_eq!(shell.window().get_position_text(), "1:05");
    assert_eq!(shell.window().get_duration_text(), "3:15");
    let ratio = shell.window().get_progress_ratio();
    assert!((ratio - (65.0 / 195.0)).abs() < 1e-4);

    // Zero duration guard
    shell.set_playback_state(false, 0, 0);
    assert!(!shell.is_playing());
    assert_eq!(shell.window().get_progress_ratio(), 0.0);

    // Mute toggling
    shell.set_muted(true);
    assert!(shell.is_muted());
    assert!(shell.window().get_is_muted());
    shell.set_muted(false);
    assert!(!shell.is_muted());
    assert!(!shell.window().get_is_muted());

    // Playing toggle directly
    shell.set_playing(true);
    assert!(shell.is_playing());

    // Stream details
    shell.set_stream_details("AAC-LC | 44.1kHz/16-bit ➔ DSP 48k");
    assert_eq!(
        shell.window().get_stream_details(),
        "AAC-LC | 44.1kHz/16-bit ➔ DSP 48k"
    );

    // Visualizer open / close & mode cycling
    assert!(!shell.is_visualizer_active());
    shell.open_visualizer();
    assert!(shell.is_visualizer_active());
    shell.window().invoke_next_visualizer();
    assert_eq!(shell.window().get_visualizer_mode(), 1);
    shell.close_visualizer();
    assert!(!shell.is_visualizer_active());

    // Cover art toggle
    assert!(!shell.window().get_has_cover_art());
    shell.set_has_cover_art(true);
    assert!(shell.window().get_has_cover_art());
    shell.set_has_cover_art(false);
    assert!(!shell.window().get_has_cover_art());

    // Apply BtPlaybackState
    let playback = BtPlaybackState {
        device_address: None,
        device_name: "Pixel Phone".into(),
        status: "playing".into(),
        title: "Telegraph Road".into(),
        artist: "Dire Straits".into(),
        album: "Love over Gold".into(),
        position_ms: 300_000,
        duration_ms: 860_000,
        player_path: None,
        obex_port: None,
        image_handle: None,
        cover_art_path: None,
        phone_volume: None,
        equalizer: None,
        repeat: None,
        shuffle: None,
        scan: None,
    };
    shell.apply_bluetooth_playback(&playback);
    assert_eq!(shell.window().get_track_title(), "Telegraph Road");
    assert_eq!(shell.window().get_track_artist(), "Dire Straits");
    assert_eq!(shell.window().get_track_album(), "Love over Gold");
    assert_eq!(shell.window().get_track_or_device(), "Pixel Phone");
    assert!(shell.is_playing());
    assert_eq!(shell.window().get_position_text(), "05:00");
    assert_eq!(shell.window().get_duration_text(), "14:20");
    assert!(!shell.window().get_has_cover_art());

    // Direct setters on AppShell
    shell.set_tab(0);
    shell.set_source("Bluetooth");
    shell.set_track_metadata("Money for Nothing", "Dire Straits", "Brothers in Arms");
    shell.set_volume(78.0);
    shell.set_playback_state(true, 60_000, 500_000);
    assert_eq!(shell.current_tab(), 0);
    assert_eq!(shell.window().get_active_source(), "Bluetooth");
    assert_eq!(shell.window().get_track_title(), "Money for Nothing");
    assert_eq!(shell.window().get_track_artist(), "Dire Straits");
    assert_eq!(shell.window().get_track_album(), "Brothers in Arms");
    assert_eq!(shell.window().get_volume_value(), 78.0);
    assert!(shell.is_playing());
}

/// `BlueZ` uses `u32::MAX` (`Track.Duration` / `Position`) for "the peer did not
/// describe the timeline". Formatting it as a timestamp produced a bogus
/// `1193:...` hours readout, so the shell must classify the timeline as unknown
/// and let the view hide (or degrade) the seek row.
#[cfg(feature = "ui")]
#[test]
fn ui_shell_unknown_timeline_degrades_seek_row() {
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow};
    use slint::ComponentHandle;
    use speaker_bluetooth::BtPlaybackState;

    let mut fb = Framebuffer::new_mocked().0;
    let window = fb.init_platform().expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    let known = BtPlaybackState {
        device_name: "Pixel Phone".into(),
        status: "playing".into(),
        title: "Telegraph Road".into(),
        artist: "Dire Straits".into(),
        album: "Love over Gold".into(),
        position_ms: 300_000,
        duration_ms: 860_000,
        ..BtPlaybackState::default()
    };
    shell.apply_bluetooth_playback(&known);
    assert!(shell.window().get_duration_known());
    assert!(shell.window().get_position_known());
    assert_eq!(shell.window().get_position_text(), "05:00");
    assert_eq!(shell.window().get_duration_text(), "14:20");

    // Position only: indeterminate track (thin + shimmer), no duration readout.
    shell.apply_bluetooth_playback(&BtPlaybackState {
        duration_ms: u32::MAX,
        position_ms: 65_000,
        status: "playing".into(),
        ..BtPlaybackState::default()
    });
    assert!(!shell.window().get_duration_known());
    assert!(shell.window().get_position_known());
    assert_eq!(shell.window().get_position_text(), "1:05");
    assert_eq!(shell.window().get_duration_text(), "");
    assert_eq!(shell.window().get_duration_ms(), 0);

    // Neither known: both readouts blank and the row is hidden by the view.
    shell.apply_bluetooth_playback(&BtPlaybackState {
        duration_ms: u32::MAX,
        position_ms: u32::MAX,
        status: "playing".into(),
        ..BtPlaybackState::default()
    });
    assert!(!shell.window().get_duration_known());
    assert!(!shell.window().get_position_known());
    assert_eq!(shell.window().get_position_text(), "");
    assert_eq!(shell.window().get_duration_text(), "");

    // A total length with no playhead: still indeterminate (no meaningful fill),
    // but the duration readout is known.
    shell.apply_bluetooth_playback(&BtPlaybackState {
        duration_ms: 860_000,
        position_ms: u32::MAX,
        status: "playing".into(),
        ..BtPlaybackState::default()
    });
    assert!(shell.window().get_duration_known());
    assert!(!shell.window().get_position_known());
    assert_eq!(shell.window().get_position_text(), "");
    assert_eq!(shell.window().get_duration_text(), "14:20");

    // All four seek-row presentations must render without error.
    shell.window().show().expect("Failed to show MainWindow");
    shell.apply_bluetooth_playback(&known);
    assert!(
        fb.render_frame(&window)
            .expect("render determinate seek bar")
    );
    shell.apply_bluetooth_playback(&BtPlaybackState {
        duration_ms: u32::MAX,
        position_ms: 65_000,
        status: "playing".into(),
        ..BtPlaybackState::default()
    });
    assert!(
        fb.render_frame(&window)
            .expect("render indeterminate shimmer track")
    );
    shell.apply_bluetooth_playback(&BtPlaybackState {
        duration_ms: 860_000,
        position_ms: u32::MAX,
        status: "playing".into(),
        ..BtPlaybackState::default()
    });
    assert!(
        fb.render_frame(&window)
            .expect("render shimmer track with duration only")
    );
    shell.apply_bluetooth_playback(&BtPlaybackState {
        duration_ms: u32::MAX,
        position_ms: u32::MAX,
        status: "playing".into(),
        ..BtPlaybackState::default()
    });
    assert!(fb.render_frame(&window).expect("render hidden seek row"));

    // A determinate timeline re-enables the full seek row.
    shell.apply_bluetooth_playback(&known);
    assert!(shell.window().get_duration_known());
    assert_eq!(shell.window().get_duration_text(), "14:20");
}

/// A snapshot whose track advertises art (`ImgHandle`) but whose file is not
/// cached yet means the OBEX fetch is pending — the displayed cover must stay
/// (a pending fetch must never blank working art, or a later playback tick
/// would flip the UI back to the placeholder mid-transfer).
#[test]
fn ui_shell_pending_fetch_keeps_cover_art() {
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow};
    use speaker_bluetooth::{BtAddress, BtPlaybackState};

    let fb = Framebuffer::new_mocked().0;
    let _window = fb.init_platform().expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);
    let pending = BtPlaybackState {
        device_address: Some(BtAddress::new([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF])),
        device_name: "Pixel Phone".into(),
        status: "playing".into(),
        title: "Telegraph Road".into(),
        artist: "Dire Straits".into(),
        album: "Love over Gold".into(),
        position_ms: 300_000,
        duration_ms: 860_000,
        player_path: None,
        obex_port: Some(4097),
        image_handle: Some("2698226".into()),
        cover_art_path: None,
        phone_volume: None,
        equalizer: None,
        repeat: None,
        shuffle: None,
        scan: None,
    };
    shell.set_has_cover_art(true);
    shell.apply_bluetooth_playback(&pending);
    assert!(
        shell.window().get_has_cover_art(),
        "a pending fetch (handle advertised, no cached path) must keep displayed art"
    );
    // A handle-less track also keeps the displayed art: playback snapshots
    // never blank the cover (only an explicit device-disconnect delta does).
    let artless = BtPlaybackState {
        image_handle: None,
        ..pending
    };
    shell.apply_bluetooth_playback(&artless);
    assert!(
        shell.window().get_has_cover_art(),
        "a snapshot must never blank displayed art"
    );
}

const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

#[cfg(feature = "ui")]
#[test]
fn ui_shell_cover_art_and_pcm_stream_updates() {
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow};
    use speaker_bluetooth::{BlueAlsaPcm, BtAddress, BtPlaybackState};

    let fb = Framebuffer::new_mocked().0;
    let _window = fb.init_platform().expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    // Test cover art loading from disk via BtPlaybackState
    let temp_dir = speaker_common::diag::ScopedTempDir::new("test_cover_art");
    let img_path = temp_dir.path().join("cover.png");
    std::fs::write(&img_path, TINY_PNG).expect("Failed to write test cover art");

    let mut playback = BtPlaybackState {
        device_address: None,
        device_name: "Pixel Phone".into(),
        status: "playing".into(),
        title: "Telegraph Road".into(),
        artist: "Dire Straits".into(),
        album: "Love over Gold".into(),
        position_ms: 300_000,
        duration_ms: 860_000,
        player_path: None,
        obex_port: None,
        image_handle: None,
        cover_art_path: Some(img_path.to_string_lossy().to_string().into_boxed_str()),
        phone_volume: None,
        equalizer: None,
        repeat: None,
        shuffle: None,
        scan: None,
    };
    shell.apply_bluetooth_playback(&playback);
    // The bt-monitor worker decodes and publishes the cover via set_cover_image;
    // apply_bluetooth_playback itself only clears the cover when no path is present.
    let cover_image = slint::Image::load_from_path(&img_path).expect("test cover image");
    shell.set_cover_image(cover_image);
    assert!(shell.window().get_has_cover_art());

    // Clearing the snapshot path must NOT blank the display: playback
    // snapshots never clear art; only an explicit disconnect delta does
    // (the monitor loop publishes `update.cover = Some(None)` on Ok(None)).
    playback.cover_art_path = None;
    shell.apply_bluetooth_playback(&playback);
    assert!(shell.window().get_has_cover_art());
    shell.set_has_cover_art(false);
    assert!(!shell.window().get_has_cover_art());

    // Apply BlueAlsaPcm stream audio parameters
    let mut pcm = BlueAlsaPcm {
        pcm_path: "/org/bluealsa/pcm0".into(),
        device_address: BtAddress::new([1, 2, 3, 4, 5, 6]),
        resolved_name: "Audiophile Phone".into(),
        transport: "A2DP-sink".into(),
        running: true,
        selected_codec: "LDAC".into(),
        available_codecs: vec!["LDAC".into()].into_boxed_slice(),
        sampling_rate: 96_000,
        channels: 2,
        format: "S24_LE".into(),
        volume: Some("100".into()),
        volume_percent: Some(85),
        muted: false,
        delay: None,
    };
    shell.apply_pcm_stream(&pcm);
    assert_eq!(shell.window().get_stream_codec(), "LDAC");
    assert_eq!(shell.window().get_stream_sample_rate(), "96 kHz");
    assert_eq!(shell.window().get_stream_bit_depth(), "24-bit");
    // The codec-HUD summary line follows the active stream: `96 kHz •
    // 24-bit • Stereo` for this PCM, and the missing delay renders the
    // placeholder.
    assert_eq!(
        shell.window().get_bt_stream_format(),
        "96 kHz • 24-bit • Stereo"
    );
    assert_eq!(shell.window().get_bt_delay_text(), "—");

    // A non-1000-multiple rate keeps one decimal; mono and multichannel
    // labels cover the remaining channel arms; a present delay is shown.
    pcm.sampling_rate = 44_100;
    pcm.channels = 1;
    pcm.delay = Some("42 ms".into());
    shell.apply_pcm_stream(&pcm);
    // The top-bar badge keeps its integer-kHz rounding; only the codec-HUD
    // summary line carries the precise rate.
    assert_eq!(shell.window().get_stream_sample_rate(), "44 kHz");
    assert_eq!(
        shell.window().get_bt_stream_format(),
        "44.1 kHz • 24-bit • Mono"
    );
    assert_eq!(shell.window().get_bt_delay_text(), "42 ms");

    pcm.channels = 5;
    shell.apply_pcm_stream(&pcm);
    assert_eq!(
        shell.window().get_bt_stream_format(),
        "44.1 kHz • 24-bit • 5 ch"
    );
    // PCM volume/mute are phone-owned stream metadata; the shell level and
    // mute indicator reflect the amp exclusively (apply_amp_volume) and are
    // untouched by PCM pushes (75 % is the Slint default level).
    assert_eq!(shell.window().get_volume_value(), 75.0);
    assert!(!shell.window().get_is_muted());

    pcm.sampling_rate = 0;
    pcm.format = "S32_BE".into();
    shell.apply_pcm_stream(&pcm);
    assert_eq!(shell.window().get_stream_sample_rate(), "48 kHz");
    assert_eq!(shell.window().get_stream_bit_depth(), "32-bit");

    pcm.format = "S16_BE".into();
    shell.apply_pcm_stream(&pcm);
    assert_eq!(shell.window().get_stream_bit_depth(), "16-bit");

    pcm.format = "custom_24".into();
    shell.apply_pcm_stream(&pcm);
    assert_eq!(shell.window().get_stream_bit_depth(), "24-bit");

    pcm.format = "custom_32".into();
    shell.apply_pcm_stream(&pcm);
    assert_eq!(shell.window().get_stream_bit_depth(), "32-bit");

    pcm.format = "custom_16".into();
    shell.apply_pcm_stream(&pcm);
    assert_eq!(shell.window().get_stream_bit_depth(), "16-bit");

    pcm.format = "unknown".into();
    shell.apply_pcm_stream(&pcm);
    assert_eq!(shell.window().get_stream_bit_depth(), "16-bit");
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_now_playing_callbacks() {
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow};

    let fb = Framebuffer::new_mocked().0;
    let _window = fb.init_platform().expect("Failed to initialize platform");

    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    // Invoke transport callbacks on unwired shell (does not falsely claim playing)
    assert!(!shell.is_playing());
    shell.window().invoke_toggle_play_pause();
    assert!(!shell.is_playing());
    shell.window().invoke_next_track();
    shell.window().invoke_previous_track();
    shell.window().invoke_volume_changed(60.0);
    let _ = shell.cycle_theme();
    shell.window().invoke_source_clicked();
    shell.window().invoke_night_mode_clicked();

    // Cover image setter
    let pixel_buf = slint::SharedPixelBuffer::new(1, 1);
    let image = slint::Image::from_rgba8(pixel_buf);
    shell.set_cover_image(image);
    assert!(shell.window().get_has_cover_art());

    assert!(!shell.is_muted());
    shell.window().invoke_toggle_mute();
    assert!(shell.is_muted());
    shell.window().invoke_toggle_mute();
    assert!(!shell.is_muted());

    // Playback state and position text sync
    shell.set_playback_state(false, 65_000, 100_000);
    assert_eq!(shell.window().get_progress_ratio(), 0.65);
    assert_eq!(shell.window().get_position_text(), "1:05");
    shell.set_playback_state(false, 100_000, 100_000);
    assert_eq!(shell.window().get_progress_ratio(), 1.0);
    assert_eq!(shell.window().get_position_text(), "1:40");
    shell.set_playback_state(false, 0, 100_000);
    assert_eq!(shell.window().get_progress_ratio(), 0.0);
    assert_eq!(shell.window().get_position_text(), "0:00");

    // Wire interactive bluetooth transport via the decoupled command queue.
    let (bt, _) = speaker_bluetooth::BluetoothDevice::new_mocked();
    let commands = speaker_bluetooth::TransportCommandQueue::new();
    shell.wire_bluetooth_transport(&commands);

    // Initial mock state is playing
    assert!(bt.status().unwrap().playback.unwrap().is_playing());
    if let Some(playback) = bt.status().unwrap().playback.as_ref() {
        shell.refresh_playback_display(playback);
    }
    assert!(shell.is_playing());
    shell.window().invoke_toggle_play_pause();
    // The optimistic UI update flips is_playing immediately on the render thread.
    assert!(!shell.is_playing());
    drain_worker_commands(&bt, &commands, &shell);
    assert!(!bt.status().unwrap().playback.unwrap().is_playing());
    assert!(!shell.is_playing());

    std::thread::sleep(std::time::Duration::from_millis(310));
    shell.window().invoke_toggle_play_pause();
    assert!(shell.is_playing());
    drain_worker_commands(&bt, &commands, &shell);
    assert!(bt.status().unwrap().playback.unwrap().is_playing());
    assert!(shell.is_playing());

    shell.window().invoke_next_track();
    drain_worker_commands(&bt, &commands, &shell);
    assert_eq!(shell.window().get_track_title(), "Money for Nothing");
    shell.window().invoke_previous_track();
    drain_worker_commands(&bt, &commands, &shell);
    assert_eq!(shell.window().get_track_title(), "Money for Nothing");

    // Callbacks without panicking
    shell.window().invoke_stream_pill_clicked();
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_playback_state_renders_to_framebuffer() {
    use screen_manager::ui::{AppShell, Bgrx8888Pixel, Framebuffer, MainWindow};
    use slint::ComponentHandle;

    let mut fb = Framebuffer::new_mocked().0;
    let window = fb.init_platform().expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    shell.set_tab(0);
    shell.set_source("Bluetooth");
    shell.set_track_metadata("Money for Nothing", "Dire Straits", "Brothers in Arms");
    shell.set_volume(78.0);
    shell.set_playback_state(true, 60_000, 500_000);
    shell.window().show().expect("Failed to show MainWindow");
    let rendered = fb.render_frame(&window).expect("Render frame failed");
    assert!(rendered);
    assert_eq!(fb.render_count(), 1);

    let non_zero_pixels = fb
        .pixels()
        .iter()
        .filter(|p| **p != Bgrx8888Pixel::default())
        .count();
    assert!(
        non_zero_pixels > 0,
        "Rendered demo playback frame must contain drawn pixels across the 800x480 canvas"
    );
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_cover_art_loading_and_error_handling() {
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow};
    use speaker_bluetooth::{BtAddress, BtPlaybackState};
    use speaker_common::diag::ScopedTempDir;

    let fb = Framebuffer::new_mocked().0;
    let _window = fb.init_platform().expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    let mut pb = BtPlaybackState {
        device_address: Some(BtAddress::new([0x30, 0xE0, 0x44, 0x67, 0x38, 0xA2])),
        device_name: "Phone".into(),
        status: "playing".into(),
        title: "Test Track".into(),
        artist: "Test Artist".into(),
        album: "Test Album".into(),
        position_ms: 10_000,
        duration_ms: 200_000,
        player_path: None,
        obex_port: Some(4097),
        image_handle: Some("h123".into()),
        cover_art_path: None,
        phone_volume: None,
        equalizer: None,
        repeat: None,
        shuffle: None,
        scan: None,
    };

    // No cover art initially
    shell.apply_bluetooth_playback(&pb);
    assert!(!shell.window().get_has_cover_art());

    // Corrupted / invalid path does not panic and sets has_cover_art to false
    pb.cover_art_path = Some("/tmp/nonexistent-speaker-cover-invalid.jpg".into());
    shell.apply_bluetooth_playback(&pb);
    assert!(!shell.window().get_has_cover_art());

    // Partial / corrupt file
    let dir = ScopedTempDir::new("cover-art-shell-test");
    let corrupt_file = dir.path().join("corrupt.jpg");
    std::fs::write(&corrupt_file, b"not an image").unwrap();
    pb.cover_art_path = Some(corrupt_file.to_string_lossy().to_string().into_boxed_str());
    shell.apply_bluetooth_playback(&pb);
    assert!(!shell.window().get_has_cover_art());

    // Resetting to None resets cover art
    pb.cover_art_path = None;
    shell.apply_bluetooth_playback(&pb);
    assert!(!shell.window().get_has_cover_art());
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_volume_hud_config_and_amp_auto_popup() {
    use screen_manager::config::{
        CodecHudTimeoutMs, CoreConfig, MarqueeFps, VolumeHudFadeMs, VolumeHudTimeoutMs,
        VolumeStepPercent,
    };
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow, ThemePreset};
    use slint::ComponentHandle;
    use speaker_bluetooth::{BlueAlsaPcm, BtAddress};

    let mut fb = Framebuffer::new_mocked().0;
    let window = fb.init_platform().expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    // 1. Default config state on AppShell
    assert!(!shell.is_volume_hud_visible());
    assert!(!shell.is_volume_hud_active());
    assert_eq!(shell.volume_hud_opacity(), 0.0);
    assert_eq!(shell.volume_step_percent().value(), 2);
    assert_eq!(shell.volume_hud_timeout_ms().value(), 4_000);
    assert_eq!(shell.volume_hud_fade_ms().value(), 200);

    // 2. Apply CoreConfig overrides
    let cfg = CoreConfig {
        theme: Some(ThemePreset::MarantzAmber),
        marquee_fps: MarqueeFps::FPS_30,
        volume_step_percent: VolumeStepPercent::new(4),
        volume_hud_timeout_ms: VolumeHudTimeoutMs::new(1_500),
        volume_hud_fade_ms: VolumeHudFadeMs::new(150),
        codec_hud_timeout_ms: CodecHudTimeoutMs::new(10_000),
        ..CoreConfig::default()
    };
    shell.apply_config(&cfg);
    assert_eq!(shell.current_theme(), ThemePreset::MarantzAmber);
    assert_eq!(shell.volume_step_percent().value(), 4);
    assert_eq!(shell.volume_hud_timeout_ms().value(), 1_500);
    assert_eq!(shell.volume_hud_fade_ms().value(), 150);

    // Reset step to 2% per user default
    shell.set_volume_step_percent(VolumeStepPercent::new(2));
    assert_eq!(shell.volume_step_percent().value(), 2);

    // 3. PCM stream metadata never drives the volume: the level and mute
    // indicator reflect the amp exclusively (apply_amp_volume).
    let pcm = BlueAlsaPcm {
        pcm_path: "/org/bluealsa/pcm0".into(),
        device_address: BtAddress::new([1, 2, 3, 4, 5, 6]),
        resolved_name: "Phone".into(),
        transport: "A2DP-sink".into(),
        running: true,
        selected_codec: "AAC".into(),
        available_codecs: Box::default(),
        sampling_rate: 48_000,
        channels: 2,
        format: "S16_LE".into(),
        volume: Some("L: 64 R: 64".into()),
        volume_percent: Some(50),
        muted: true,
        delay: None,
    };
    shell.apply_pcm_stream(&pcm);
    assert_eq!(shell.volume(), 75.0);
    assert!(!shell.is_volume_hud_visible());
    assert!(!shell.is_muted());

    // 4. The initial authoritative amp snapshot drives the shell level and
    // mute silently; startup must not pop up the Volume HUD.
    shell.apply_amp_volume(&screen_manager::volume::AmpVolumeState::new(64, false));
    assert_eq!(shell.volume(), 64.0);
    assert!(!shell.is_muted());
    assert!(
        !shell.is_volume_hud_visible(),
        "initial startup amp snapshot must not pop up the Volume HUD"
    );

    // 5. A subsequent authoritative volume change opens the HUD, regardless
    // of whether it originated on the screen or from a phone.
    shell.apply_amp_volume(&screen_manager::volume::AmpVolumeState::new(42, false));
    assert_eq!(shell.volume(), 42.0);
    assert!(
        shell.is_volume_hud_visible(),
        "authoritative external amp volume change must open the Volume HUD"
    );

    // 6. A mute change also refreshes the same overlay.
    shell.dismiss_volume_hud();
    shell.apply_amp_volume(&screen_manager::volume::AmpVolumeState::new(42, true));
    assert!(shell.is_muted());
    assert!(
        shell.is_volume_hud_visible(),
        "authoritative external amp mute change must open the Volume HUD"
    );

    // An unchanged snapshot must not reopen the overlay.
    shell.dismiss_volume_hud();
    shell.apply_amp_volume(&screen_manager::volume::AmpVolumeState::new(42, true));
    assert!(
        !shell.is_volume_hud_visible(),
        "unchanged amp snapshot must not reopen the Volume HUD"
    );

    // Volume HUD user interaction still covers the marquee area; open it
    // explicitly to verify rendering and dismissal.
    shell.show_volume_hud();
    assert!(shell.is_volume_hud_visible());
    shell.set_track_metadata(
        "A Very Long Track Title That Overflows The Viewport Width",
        "Dire Straits",
        "Brothers in Arms",
    );
    shell.window().show().expect("show window");
    assert!(fb.render_frame(&window).expect("render Volume HUD frame"));
    shell.dismiss_volume_hud();
    assert!(!shell.is_volume_hud_visible());
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_rotary_encoder_volume_and_mute_integration() {
    use screen_manager::ui::{AppShell, EncoderVolumeTracker, Framebuffer, MainWindow};
    use speaker_bluetooth::{BluetoothDevice, TransportCommandQueue};
    use speaker_hardware::{EncoderDevice, RotationDirection};

    let fb = Framebuffer::new_mocked().0;
    let _window = fb.init_platform().expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);
    shell.set_volume(64.0);

    let (_bt, _bt_mock) = BluetoothDevice::new_mocked();
    let commands = TransportCommandQueue::new();
    shell.wire_bluetooth_transport(&commands);
    // Encoder volume targets the amp; a mock amp client simulates the worker.
    let amp_commands = screen_manager::volume::AmpVolumeCommandQueue::new();
    shell.wire_amp_volume(&amp_commands);
    let (amp_client, _amp_mock) = screen_manager::volume::AmpVolumeClient::new_mocked(
        screen_manager::volume::AmpVolumeState::new(64, false),
    );

    let (encoder, enc_mock) = EncoderDevice::new_mocked();
    let mut tracker = EncoderVolumeTracker::seeded(&encoder.read_status().unwrap());

    // Poll with no movement -> no change, HUD stays hidden
    assert!(!tracker.poll_and_apply(&encoder, &shell).unwrap());
    assert!(!shell.is_volume_hud_visible());

    // Rotate 3 detents CW (+6% at 2%/detent -> 64% + 6% = 70%)
    enc_mock.simulate_rotation(RotationDirection::Clockwise, 3);
    assert!(tracker.poll_and_apply(&encoder, &shell).unwrap());
    assert_eq!(shell.volume(), 70.0);
    assert!(shell.is_volume_hud_visible());
    drain_amp_commands(&amp_commands, &amp_client, &shell);
    assert_eq!(
        amp_client.state().unwrap().level,
        70,
        "rotary encoder CW detents must update the amp level"
    );

    // Rotate 5 detents CCW (-10% at 2%/detent -> 70% - 10% = 60%)
    enc_mock.simulate_rotation(RotationDirection::CounterClockwise, 5);
    assert!(tracker.poll_and_apply(&encoder, &shell).unwrap());
    assert_eq!(shell.volume(), 60.0);
    drain_amp_commands(&amp_commands, &amp_client, &shell);
    assert_eq!(amp_client.state().unwrap().level, 60);

    // Press encoder push-switch -> toggles mute on and keeps Volume HUD visible
    enc_mock.set_switch_pressed(true);
    enc_mock.set_switch_pressed(false);
    assert!(tracker.poll_and_apply(&encoder, &shell).unwrap());
    assert!(shell.is_muted());
    assert!(shell.is_volume_hud_visible());
    drain_amp_commands(&amp_commands, &amp_client, &shell);
    assert!(amp_client.state().unwrap().muted);

    // Turning encoder while muted automatically unmutes and applies step
    enc_mock.simulate_rotation(RotationDirection::Clockwise, 1);
    assert!(tracker.poll_and_apply(&encoder, &shell).unwrap());
    assert!(!shell.is_muted());
    assert_eq!(shell.volume(), 62.0);
    drain_amp_commands(&amp_commands, &amp_client, &shell);
    assert!(!amp_client.state().unwrap().muted);
    assert_eq!(amp_client.state().unwrap().level, 62);

    // Equal CW and CCW detents in same poll still refresh HUD visibility
    shell.dismiss_volume_hud();
    enc_mock.simulate_rotation(RotationDirection::Clockwise, 1);
    enc_mock.simulate_rotation(RotationDirection::CounterClockwise, 1);
    assert!(tracker.poll_and_apply(&encoder, &shell).unwrap());
    assert!(shell.is_volume_hud_visible());

    // Even number of switch presses in one poll refreshes HUD without flipping mute
    shell.dismiss_volume_hud();
    enc_mock.set_switch_pressed(true);
    enc_mock.set_switch_pressed(false);
    enc_mock.set_switch_pressed(true);
    enc_mock.set_switch_pressed(false);
    assert!(tracker.poll_and_apply(&encoder, &shell).unwrap());
    assert!(shell.is_volume_hud_visible());
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_touch_scale_and_virtual_keyboard_integration() {
    use screen_manager::ui::{
        AppShell, Framebuffer, MainWindow, MaterialStyleMetrics, TouchScale, VirtualKeyboard,
    };
    use slint::ComponentHandle;

    let mut fb = Framebuffer::new_mocked().0;
    let window = fb.init_platform().expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);
    shell.window().show().expect("Failed to show MainWindow");

    // 1. Default TouchScale: font_scale = 1.15, widget_scale = 1.075
    assert!((shell.font_scale() - 1.15).abs() < 1e-4);
    assert!((shell.widget_scale() - 1.075).abs() < 1e-4);

    let metrics = shell.window().global::<MaterialStyleMetrics>();
    // Thin stroke tokens remain unscaled integer pixels (1px, 2px, 3px).
    assert!((metrics.get_size_1() - 1.0).abs() < 1e-4);
    assert!((metrics.get_size_2() - 2.0).abs() < 1e-4);
    assert!((metrics.get_size_3() - 3.0).abs() < 1e-4);
    // Damped widget metrics at default 1.15 (widget_scale = 1.075)
    assert!((metrics.get_size_32() - 38.0 * 1.075).abs() < 1e-2);
    assert!((metrics.get_size_40() - 46.0 * 1.075).abs() < 1e-2);
    assert!((metrics.get_padding_16() - 14.0 * 1.075).abs() < 1e-2);
    assert!((metrics.get_icon_size_24() - 24.0 * 1.075).abs() < 1e-2);

    // 2. Top bar height: fixed 60px on Tab 0, scaled `size_64` on Tabs 1..=5
    assert_eq!(shell.current_tab(), 0);
    assert!((shell.window().get_top_bar_height() - 60.0).abs() < 1e-4);

    shell.set_tab(5);
    assert!((shell.window().get_top_bar_height() - 56.0 * 1.075).abs() < 1e-2);

    // 3. Scale transitions across 1.0..=1.35 and NaN/out-of-bounds clamping
    shell.set_font_scale(1.0);
    assert!((shell.font_scale() - 1.0).abs() < 1e-4);
    assert!((shell.widget_scale() - 1.0).abs() < 1e-4);
    assert!((shell.window().get_top_bar_height() - 56.0).abs() < 1e-2);

    shell.set_font_scale(1.35);
    assert!((shell.font_scale() - 1.35).abs() < 1e-4);
    assert!((shell.widget_scale() - 1.175).abs() < 1e-4);
    assert!((shell.window().get_top_bar_height() - 56.0 * 1.175).abs() < 1e-2);

    shell.set_font_scale(0.5);
    assert!((shell.font_scale() - 1.0).abs() < 1e-4);
    shell.set_font_scale(2.5);
    assert!((shell.font_scale() - 1.35).abs() < 1e-4);
    shell.set_font_scale(f32::NAN);
    assert!((shell.font_scale() - 1.15).abs() < 1e-4);

    // Callback from FontSizeControl slider updates TouchScale with clamping
    shell.window().invoke_font_scale_changed(1.25);
    assert!((shell.font_scale() - 1.25).abs() < 1e-4);
    assert!((shell.widget_scale() - 1.125).abs() < 1e-4);
    shell.window().invoke_font_scale_changed(f32::NAN);
    assert!((shell.font_scale() - 1.15).abs() < 1e-4);

    // Guard against NaN injected directly into the Slint global
    shell
        .window()
        .global::<TouchScale>()
        .set_font_scale(f32::NAN);
    assert!((shell.font_scale() - 1.0).abs() < 1e-4);
    shell.set_font_scale(1.15);

    // 4. Render 800x480 Themes & Scale view and Widget Scale Showcase at 1.0, 1.15, 1.35
    assert!(!shell.window().get_show_advanced());
    shell.window().set_show_themes(true);
    for scale in [1.0_f32, 1.15, 1.35] {
        shell.set_font_scale(scale);
        shell.window().set_show_widget_preview(false);
        assert!(
            fb.render_frame_full_redraw(&window)
                .expect("render themes view")
        );
        shell.window().set_show_widget_preview(true);
        assert!(
            fb.render_frame_full_redraw(&window)
                .expect("render widget showcase")
        );
    }

    // 5. VirtualKeyboard lifecycle & app_bar_back hierarchy
    let vk = shell.window().global::<VirtualKeyboard>();
    assert!(!vk.get_visible());
    vk.invoke_open("Speaker Name".into(), "DietPi".into());
    assert!(vk.get_visible());
    assert_eq!(vk.get_label().as_str(), "Speaker Name");
    assert_eq!(vk.get_current_text().as_str(), "DietPi");

    vk.invoke_push_key("X".into());
    assert_eq!(vk.get_current_text().as_str(), "DietPiX");
    assert!(
        fb.render_frame_full_redraw(&window)
            .expect("render virtual keyboard")
    );

    // Pressing app_bar_back while VirtualKeyboard is open closes the keyboard first
    shell.window().invoke_app_bar_back();
    assert!(!vk.get_visible());
    assert!(shell.window().get_show_widget_preview());

    // Re-open, clear, and submit
    vk.invoke_open("Speaker Name".into(), "DietPi".into());
    vk.invoke_clear();
    assert_eq!(vk.get_current_text().as_str(), "");
    vk.invoke_push_key("H".into());
    vk.invoke_push_key("I".into());
    vk.invoke_submit();
    assert!(!vk.get_visible());
    assert_eq!(vk.get_current_text().as_str(), "HI");

    // Next app_bar_back exits widget preview -> themes -> settings -> Now Playing
    shell.window().invoke_app_bar_back();
    assert!(!shell.window().get_show_widget_preview());
    assert!(shell.window().get_show_themes());

    shell.window().invoke_app_bar_back();
    assert!(!shell.window().get_show_themes());
    assert_eq!(shell.current_tab(), 5);

    shell.window().invoke_app_bar_back();
    assert_eq!(shell.current_tab(), 0);
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_advanced_settings_subscreen_hidden_by_default_and_scrollable() {
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow};

    let (mut fb, _) = Framebuffer::new_mocked();
    let window = fb.init_platform().expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    assert!(!shell.window().get_show_advanced());
    shell.set_tab(5);
    shell.window().set_show_themes(true);
    assert!(
        fb.render_frame_full_redraw(&window)
            .expect("render Screen Settings without Advanced")
    );

    shell.window().set_show_advanced(true);
    assert!(
        fb.render_frame_full_redraw(&window)
            .expect("render scrollable Advanced sub-screen")
    );

    // Back exits Advanced -> Screen Settings -> Settings hub.
    shell.window().invoke_app_bar_back();
    assert!(!shell.window().get_show_advanced());
    assert!(shell.window().get_show_themes());

    shell.window().invoke_app_bar_back();
    assert!(!shell.window().get_show_themes());

    // Music Visualizer opens directly from Settings hub and Back returns to Settings hub.
    shell.window().set_show_visualizer(true);
    assert!(
        fb.render_frame_full_redraw(&window)
            .expect("render Music Visualizer top-level settings screen")
    );
    shell.window().invoke_app_bar_back();
    assert!(!shell.window().get_show_visualizer());
}

#[cfg(feature = "ui")]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end settings callback and model sync check"
)]
fn ui_shell_generic_settings_callbacks_clamp_and_sync_models() {
    use screen_manager::config::{CoreConfig, MarqueeFps};
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow};
    use slint::Model;
    use speaker_common::diag::ScopedTempDir;

    let _window = Framebuffer::new_mocked()
        .0
        .init_platform()
        .expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    let dir = ScopedTempDir::new("generic-settings");
    let path = dir.path().join("settings.json");
    shell.wire_config(&path);

    // Unknown IDs are ignored gracefully.
    shell.window().invoke_setting_step("nonexistent".into(), 1);
    shell
        .window()
        .invoke_setting_toggle("nonexistent".into(), true);

    // Step volume_step_percent up from default (2 -> 3) and then down to min (1).
    shell
        .window()
        .invoke_setting_step("volume_step_percent".into(), 1);
    assert_eq!(shell.window().get_volume_step_percent(), 3);
    for _ in 0..5 {
        shell
            .window()
            .invoke_setting_step("volume_step_percent".into(), -1);
    }
    assert_eq!(shell.window().get_volume_step_percent(), 1);

    // Step HUD values down to their minimums (bounds clamping at min).
    for _ in 0..25 {
        shell
            .window()
            .invoke_setting_step("volume_hud_timeout_ms".into(), -1);
        shell
            .window()
            .invoke_setting_step("volume_hud_fade_ms".into(), -1);
    }
    for _ in 0..50 {
        shell
            .window()
            .invoke_setting_step("codec_hud_timeout_ms".into(), -1);
    }
    assert_eq!(shell.window().get_volume_hud_timeout_ms(), 250);
    assert_eq!(shell.window().get_volume_hud_fade_ms(), 0);
    assert_eq!(shell.window().get_codec_hud_timeout_ms(), 250);

    // Toggle Marquee FPS (30/60) and Title display mode (Marquee/Split), and
    // verify programmatic setter syncs the model too.
    shell.set_marquee_fps(MarqueeFps::FPS_60);
    assert_eq!(shell.marquee_fps().value(), 60);
    shell
        .window()
        .invoke_setting_toggle("marquee_fps".into(), false);
    assert_eq!(shell.marquee_fps().value(), 30);
    shell
        .window()
        .invoke_setting_toggle("title_display_mode".into(), true);
    assert_eq!(
        shell.title_display_mode(),
        screen_manager::config::TitleDisplayMode::Split
    );

    // Verify basic_settings, visualizer_settings, and advanced_settings models reflect the updated state.
    let basic_rows = shell.window().get_basic_settings();
    assert_eq!(basic_rows.row_count(), 4);
    assert_eq!(
        basic_rows.row_data(0).unwrap().id.as_str(),
        "cover_theme_mode"
    );
    let title_row = basic_rows.row_data(1).expect("title_display_mode row");
    assert!(
        !title_row.is_advanced && title_row.right_selected && title_row.id == "title_display_mode"
    );
    let auto_row = basic_rows.row_data(2).expect("auto_brightness row");
    assert!(!auto_row.is_advanced && auto_row.right_selected && auto_row.id == "auto_brightness");
    let rotary_led_row = basic_rows.row_data(3).expect("rotary_led row");
    assert!(
        !rotary_led_row.is_advanced
            && rotary_led_row.right_selected
            && rotary_led_row.id == "rotary_led"
    );

    let viz_rows = shell.window().get_visualizer_settings();
    assert_eq!(viz_rows.row_count(), 5);
    assert_eq!(
        viz_rows.row_data(0).unwrap().id.as_str(),
        "visualizer_auto_start"
    );
    assert_eq!(viz_rows.row_data(3).unwrap().id.as_str(), "visualizer_tilt");
    let spectrum_rows = shell.window().get_viz_spectrum_bars_settings();
    assert_eq!(spectrum_rows.row_count(), 12);
    assert_eq!(
        spectrum_rows.row_data(0).unwrap().id.as_str(),
        "viz_spectrum_bars_layout"
    );

    let adv_rows = shell.window().get_advanced_settings();
    assert_eq!(adv_rows.row_count(), 6);
    let vol_row = adv_rows.row_data(1).expect("volume_step_percent row");
    assert_eq!(vol_row.id.as_str(), "volume_step_percent");
    assert!(vol_row.is_advanced);
    assert!(!vol_row.can_decrease);
    assert!(vol_row.can_increase);

    let clamped = shell.current_config();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if CoreConfig::load(&path).is_ok_and(|c| c == clamped) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(CoreConfig::load(&path).expect("persisted"), clamped);
    assert_eq!(clamped.marquee_fps, MarqueeFps::FPS_30);
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_screen_settings_save_round_trip_and_clamping() {
    use screen_manager::config::{
        CodecHudTimeoutMs, CoreConfig, FontScale, ManualBrightnessPercent, MarqueeFps,
        VolumeHudFadeMs, VolumeHudTimeoutMs, VolumeStepPercent,
    };
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow};
    use speaker_common::diag::ScopedTempDir;
    use std::path::Path;

    /// Polls `path` until the persisted config satisfies `condition`, panicking
    /// after a generous deadline (CI's ARM runner is slow).
    fn wait_until_persisted(path: &Path, condition: impl Fn(&CoreConfig) -> bool) -> CoreConfig {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Ok(config) = CoreConfig::load(path)
                && condition(&config)
            {
                return config;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "background persist did not complete within 10s"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    let _window = Framebuffer::new_mocked()
        .0
        .init_platform()
        .expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    // Saving without a wired config path must fail cleanly, never panic.
    assert!(shell.save_current_config().unwrap_err().is_invalid_value());

    // Wire a temp JSON path and apply a non-default configuration.
    let dir = ScopedTempDir::new("screen-settings");
    let path = dir.path().join("settings.json");
    shell.wire_config(&path);

    let cfg = CoreConfig {
        theme: Some(screen_manager::ui::ThemePreset::CyberpunkNeon),
        marquee_fps: MarqueeFps::FPS_30,
        title_display_mode: screen_manager::config::TitleDisplayMode::Split,
        volume_step_percent: VolumeStepPercent::new(7),
        volume_hud_timeout_ms: VolumeHudTimeoutMs::new(5_250),
        volume_hud_fade_ms: VolumeHudFadeMs::new(650),
        codec_hud_timeout_ms: CodecHudTimeoutMs::new(45_000),
        font_scale: FontScale::from_percent(125),
        auto_brightness_enabled: false,
        brightness_manual_percent: ManualBrightnessPercent::new(60),
        ..CoreConfig::default()
    };
    shell.apply_config(&cfg);

    // The window-backed snapshot must mirror the applied config exactly.
    assert_eq!(shell.current_config(), cfg);

    // Saving persists to the wired path and reloads identically.
    shell.save_current_config().expect("save must succeed");
    let reloaded = CoreConfig::load(&path).expect("reload");
    assert_eq!(reloaded, cfg);

    // Stepper callback persists asynchronously to disk.
    shell
        .window()
        .invoke_setting_step("volume_step_percent".into(), 1);
    assert_eq!(shell.window().get_volume_step_percent(), 8);
    let _live = wait_until_persisted(&path, |c| c.volume_step_percent.value() == 8);

    // Persisting to an unwritable path logs an error instead of panicking.
    shell.wire_config(std::path::Path::new("/nonexistent-dir/settings.json"));
    shell
        .window()
        .invoke_setting_step("volume_step_percent".into(), 1);
}

#[cfg(feature = "ui")]
#[test]
fn track_title_splits_long_titles_and_preserves_short_titles() {
    use screen_manager::config::TitleDisplayMode;
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow};
    use speaker_bluetooth::BtPlaybackState;

    let mut fb = Framebuffer::new_mocked().0;
    let window = fb.init_platform().expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);

    // Default mode is Marquee.
    assert_eq!(shell.title_display_mode(), TitleDisplayMode::Marquee);
    assert!(!shell.window().get_title_split_mode());

    // Short title stays on one line (line2 is empty).
    shell.set_track_metadata("Money for Nothing", "Dire Straits", "Brothers in Arms");
    assert_eq!(shell.window().get_track_title(), "Money for Nothing");
    assert_eq!(shell.window().get_track_title_line1(), "Money for Nothing");
    assert_eq!(shell.window().get_track_title_line2(), "");

    // Long title splits semantically across line1 and line2.
    shell.apply_bluetooth_playback(&BtPlaybackState {
        title: "Kesariya (From \"Brahmastra\")".into(),
        artist: "Arijit Singh".into(),
        album: "Brahmastra".into(),
        duration_ms: 268_000,
        position_ms: 12_000,
        status: "playing".into(),
        ..BtPlaybackState::default()
    });
    assert_eq!(
        shell.window().get_track_title(),
        "Kesariya (From \"Brahmastra\")"
    );
    assert_eq!(shell.window().get_track_title_line1(), "Kesariya");
    assert_eq!(
        shell.window().get_track_title_line2(),
        "(From \"Brahmastra\")"
    );

    // Switching to Split mode enables the split view in Slint and renders cleanly.
    shell.set_title_display_mode(TitleDisplayMode::Split);
    assert_eq!(shell.title_display_mode(), TitleDisplayMode::Split);
    assert!(shell.window().get_title_split_mode());
    assert!(fb.render_frame(&window).expect("render split title frame"));
}

#[cfg(feature = "ui")]
#[test]
fn ui_shell_font_size_slider_touch_interaction() {
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow};
    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::{ComponentHandle, LogicalPosition};

    let mut fb = Framebuffer::new_mocked().0;
    let window = fb.init_platform().expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);
    shell.window().show().expect("Failed to show MainWindow");

    shell.set_tab(5);
    shell.window().set_show_themes(true);
    shell.set_font_scale(1.15);
    assert!(
        fb.render_frame_full_redraw(&window)
            .expect("render Screen Settings")
    );

    // First verify ThemePresetCard at (220, 100) receives taps inside Screen Settings
    let theme_pos = LogicalPosition::new(220.0, 100.0);
    window.dispatch_event(WindowEvent::PointerPressed {
        position: theme_pos,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: theme_pos,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerExited);
    assert_eq!(
        shell.current_theme(),
        screen_manager::ui::ThemePreset::MarantzAmber,
        "tapping second ThemePresetCard inside ScrollView must switch theme"
    );

    // Tap the large "A" button (x ≈ 665px, y ≈ 165px) to step up by 0.05.
    let inc_pos = LogicalPosition::new(665.0, 165.0);
    window.dispatch_event(WindowEvent::PointerPressed {
        position: inc_pos,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: inc_pos,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerExited);
    assert!(
        shell.font_scale() > 1.15,
        "tapping large A button must increase font_scale (got {})",
        shell.font_scale()
    );

    // Drag across the FontSizeControl slider track (x 250 -> x 600 at y=165) to verify sliding works.
    window.dispatch_event(WindowEvent::PointerPressed {
        position: LogicalPosition::new(250.0, 165.0),
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(600.0, 165.0),
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: LogicalPosition::new(600.0, 165.0),
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerExited);
    assert!(
        shell.font_scale() > 1.25,
        "sliding FontSizeControl slider to the right must increase font_scale (got {})",
        shell.font_scale()
    );
}

#[cfg(feature = "ui")]
#[test]
fn general_setup_screen_navigation_and_device_name_command_flow() {
    use screen_manager::ui::{AppShell, BtDevicesUpdate, Framebuffer, MainWindow};
    use slint::ComponentHandle;
    use speaker_bluetooth::{DeviceCommand, DeviceCommandQueue};

    let mut fb = Framebuffer::new_mocked().0;
    let window = fb.init_platform().expect("Failed to initialize platform");
    let main_window = MainWindow::new().expect("Failed to initialize MainWindow");
    let shell = AppShell::new(main_window);
    shell.window().show().expect("Failed to show MainWindow");
    let queue = DeviceCommandQueue::new();
    shell.wire_bluetooth_devices(&queue);

    let w = shell.window();
    // Initial adapter alias syncs speaker_alias and draft when General Setup is closed.
    let init_update = BtDevicesUpdate {
        adapter_alias: Some("DietPi HiFi".into()),
        ..BtDevicesUpdate::default()
    };
    shell.apply_bt_devices(init_update);
    assert_eq!(w.get_speaker_alias().as_str(), "DietPi HiFi");
    assert_eq!(w.get_general_device_name_draft().as_str(), "DietPi HiFi");

    // Navigate to Settings -> General Setup and verify app_bar_back hierarchy.
    w.set_active_tab(5);
    assert!(
        fb.render_frame_full_redraw(&window)
            .expect("render Settings grid")
    );

    w.set_show_general(true);
    assert!(
        fb.render_frame_full_redraw(&window)
            .expect("render General Setup screen")
    );
    assert!(w.get_show_general());

    // Blank device name is rejected client-side without queuing a D-Bus command.
    w.invoke_save_device_name("   ".into());
    assert!(queue.is_empty());
    assert!(w.get_general_status_error());
    assert_eq!(
        w.get_general_status_text().as_str(),
        "Device name cannot be empty"
    );
    assert!(!w.get_general_saving());

    // Valid device name queues DeviceCommand::SetAdapterAlias and enters saving state.
    w.invoke_save_device_name("  Studio Speaker  ".into());
    assert!(w.get_general_saving());
    assert!(!w.get_general_status_error());
    assert_eq!(w.get_general_status_text().as_str(), "Saving...");
    assert_eq!(
        queue.drain(),
        vec![DeviceCommand::SetAdapterAlias("Studio Speaker".into())]
    );

    // Worker success result updates speaker_alias, draft, BT subtitle, and status.
    shell.apply_alias_save_result(Ok("Studio Speaker".into()));
    assert!(!w.get_general_saving());
    assert!(!w.get_general_status_error());
    assert_eq!(w.get_speaker_alias().as_str(), "Studio Speaker");
    assert_eq!(w.get_general_device_name_draft().as_str(), "Studio Speaker");
    assert_eq!(
        w.get_bt_devices_subtitle().as_str(),
        "Visible as \"Studio Speaker\""
    );
    assert_eq!(w.get_general_status_text().as_str(), "Device name updated");

    // Worker error result clears saving flag and surfaces error text.
    w.invoke_save_device_name("Another Name".into());
    let _ = queue.drain();
    shell.apply_alias_save_result(Err("Adapter offline".into()));
    assert!(!w.get_general_saving());
    assert!(w.get_general_status_error());
    assert_eq!(w.get_general_status_text().as_str(), "Adapter offline");

    // Full command queue rejects save without leaving general_saving stuck true.
    for _ in 0..32 {
        assert!(queue.try_push(DeviceCommand::Refresh));
    }
    w.invoke_save_device_name("Queued Too Late".into());
    assert!(!w.get_general_saving());
    assert!(w.get_general_status_error());
    assert_eq!(
        w.get_general_status_text().as_str(),
        "Unable to queue update; please try again"
    );
    let _ = queue.drain();

    // app_bar_back closes General Setup before leaving Tab 5.
    w.invoke_app_bar_back();
    assert!(!w.get_show_general());
    assert_eq!(w.get_active_tab(), 5);
    w.invoke_app_bar_back();
    assert_eq!(w.get_active_tab(), 0);
}

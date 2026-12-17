//! Integration tests for state-driven EC12 rotary encoder RGB LED control.
//!
//! Covers:
//! - Priority resolution across all appliance states and audio sources.
//! - Blink-phase timing (`LedPattern::color_at`).
//! - Change-only hardware writes and error recovery (`RotaryLedController::sync_to_device`).
//! - Rotary interaction flash trigger, 250 ms expiration, and fault/boot suppression.
//! - Diagnostics LED test lease yielding and post-test restoration (`ScreenEncoderAdapter`).
//! - `CoreConfig::rotary_led_enabled` serde default + `SettingId::RotaryLed` toggle persistence.

use std::sync::Arc;
use std::time::{Duration, Instant};

use diagnostics::EncoderTelemetry;
use screen_manager::config::CoreConfig;
use screen_manager::settings_catalog::{SETTINGS_CATALOG, SettingId, apply_toggle, row_state};
use screen_manager::ui::{
    AMP_FAULT_HALF_PERIOD, BOOT_HALF_PERIOD, BT_PAIRING_HALF_PERIOD, IDLE_SLOW_HALF_PERIOD,
    INTERACTION_FLASH_DURATION, LedPattern, LedTestCoord, MediaSourceKind, RotaryLedController,
    RotaryLedInput, ScreenEncoderAdapter, resolve_pattern,
};
use speaker_common::diag::ScopedTempDir;
use speaker_hardware::{EncoderDevice, RgbColor};

#[test]
fn priority_overrides_and_network_warnings() {
    // 1. Disabled overrides everything (even amp fault).
    let disabled = RotaryLedInput {
        enabled: false,
        amp_fault: true,
        booting: true,
        muted: true,
        ..RotaryLedInput::default()
    };
    assert_eq!(resolve_pattern(&disabled), LedPattern::Solid(RgbColor::OFF));

    // 2. Amp fault -> fast red blink.
    let fault = RotaryLedInput {
        amp_fault: true,
        booting: true,
        muted: true,
        ..RotaryLedInput::default()
    };
    assert_eq!(
        resolve_pattern(&fault),
        LedPattern::Blink {
            on: RgbColor::RED,
            off: RgbColor::OFF,
            half_period: AMP_FAULT_HALF_PERIOD,
        }
    );

    // 3. Booting -> white slow blink; boot failed -> solid yellow.
    let booting = RotaryLedInput {
        booting: true,
        muted: true,
        ..RotaryLedInput::default()
    };
    assert_eq!(
        resolve_pattern(&booting),
        LedPattern::Blink {
            on: RgbColor::WHITE,
            off: RgbColor::OFF,
            half_period: BOOT_HALF_PERIOD,
        }
    );
    let boot_failed = RotaryLedInput {
        booting: true,
        boot_failed: true,
        ..RotaryLedInput::default()
    };
    assert_eq!(
        resolve_pattern(&boot_failed),
        LedPattern::Solid(RgbColor::YELLOW)
    );

    // 4. Muted -> solid red (overrides pairing & playback).
    let muted = RotaryLedInput {
        muted: true,
        bt_pairing: true,
        playing: true,
        ..RotaryLedInput::default()
    };
    assert_eq!(resolve_pattern(&muted), LedPattern::Solid(RgbColor::RED));

    // 5. BT pairing -> fast blue blink.
    let pairing = RotaryLedInput {
        bt_pairing: true,
        playing: true,
        ..RotaryLedInput::default()
    };
    assert_eq!(
        resolve_pattern(&pairing),
        LedPattern::Blink {
            on: RgbColor::BLUE,
            off: RgbColor::OFF,
            half_period: BT_PAIRING_HALF_PERIOD,
        }
    );

    // 6. Network disconnected warns when MPD is active or system is idle,
    //    but does NOT override active Bluetooth or USB playback.
    let net_down_mpd = RotaryLedInput {
        active_source: MediaSourceKind::Mpd,
        playing: true,
        network_connected: Some(false),
        ..RotaryLedInput::default()
    };
    assert_eq!(
        resolve_pattern(&net_down_mpd),
        LedPattern::Blink {
            on: RgbColor::YELLOW,
            off: RgbColor::OFF,
            half_period: IDLE_SLOW_HALF_PERIOD,
        }
    );
    let net_down_bt_playing = RotaryLedInput {
        active_source: MediaSourceKind::Bluetooth,
        bt_connected: true,
        playing: true,
        network_connected: Some(false),
        ..RotaryLedInput::default()
    };
    assert_eq!(
        resolve_pattern(&net_down_bt_playing),
        LedPattern::Solid(RgbColor::BLUE)
    );
}

#[test]
fn source_and_playback_patterns() {
    assert_eq!(
        resolve_pattern(&RotaryLedInput {
            active_source: MediaSourceKind::Bluetooth,
            bt_connected: true,
            playing: false,
            ..RotaryLedInput::default()
        }),
        LedPattern::Solid(RgbColor::CYAN)
    );
    assert_eq!(
        resolve_pattern(&RotaryLedInput {
            active_source: MediaSourceKind::Bluetooth,
            bt_connected: false,
            playing: false,
            ..RotaryLedInput::default()
        }),
        LedPattern::Blink {
            on: RgbColor::BLUE,
            off: RgbColor::OFF,
            half_period: IDLE_SLOW_HALF_PERIOD,
        }
    );
    assert_eq!(
        resolve_pattern(&RotaryLedInput {
            active_source: MediaSourceKind::Mpd,
            playing: true,
            network_connected: Some(true),
            ..RotaryLedInput::default()
        }),
        LedPattern::Solid(RgbColor::GREEN)
    );
    assert_eq!(
        resolve_pattern(&RotaryLedInput {
            active_source: MediaSourceKind::Mpd,
            playing: false,
            network_connected: Some(true),
            ..RotaryLedInput::default()
        }),
        LedPattern::Blink {
            on: RgbColor::GREEN,
            off: RgbColor::OFF,
            half_period: IDLE_SLOW_HALF_PERIOD,
        }
    );
    assert_eq!(
        resolve_pattern(&RotaryLedInput {
            active_source: MediaSourceKind::UsbAudio,
            playing: true,
            ..RotaryLedInput::default()
        }),
        LedPattern::Solid(RgbColor::MAGENTA)
    );
    assert_eq!(
        resolve_pattern(&RotaryLedInput {
            active_source: MediaSourceKind::UsbAudio,
            playing: false,
            ..RotaryLedInput::default()
        }),
        LedPattern::Blink {
            on: RgbColor::MAGENTA,
            off: RgbColor::OFF,
            half_period: IDLE_SLOW_HALF_PERIOD,
        }
    );
    assert_eq!(
        resolve_pattern(&RotaryLedInput {
            active_source: MediaSourceKind::Other("line-in".into()),
            playing: true,
            ..RotaryLedInput::default()
        }),
        LedPattern::Solid(RgbColor::WHITE)
    );
    assert_eq!(
        resolve_pattern(&RotaryLedInput {
            active_source: MediaSourceKind::Other("line-in".into()),
            playing: false,
            ..RotaryLedInput::default()
        }),
        LedPattern::Solid(RgbColor::OFF)
    );
}

#[test]
fn blink_pattern_alternates_at_half_period_boundaries() {
    let pattern = LedPattern::Blink {
        on: RgbColor::BLUE,
        off: RgbColor::OFF,
        half_period: Duration::from_millis(250),
    };
    assert_eq!(pattern.color_at(Duration::ZERO), RgbColor::BLUE);
    assert_eq!(pattern.color_at(Duration::from_millis(249)), RgbColor::BLUE);
    assert_eq!(pattern.color_at(Duration::from_millis(250)), RgbColor::OFF);
    assert_eq!(pattern.color_at(Duration::from_millis(499)), RgbColor::OFF);
    assert_eq!(pattern.color_at(Duration::from_millis(500)), RgbColor::BLUE);
}

#[test]
fn controller_writes_only_on_change_and_handles_interaction_flash() {
    let (encoder, mock) = EncoderDevice::new_mocked();
    let mut ctrl = RotaryLedController::new();
    let t0 = Instant::now();

    let playing_mpd = RotaryLedInput {
        active_source: MediaSourceKind::Mpd,
        playing: true,
        network_connected: Some(true),
        ..RotaryLedInput::default()
    };

    // Initial sync writes GREEN.
    ctrl.sync_to_device(&playing_mpd, &encoder, t0);
    assert_eq!(mock.led_color(), RgbColor::GREEN);

    // Repeating with unchanged state does NOT overwrite a different mock value.
    mock.set_leds(RgbColor::YELLOW);
    ctrl.sync_to_device(&playing_mpd, &encoder, t0 + Duration::from_millis(50));
    assert_eq!(mock.led_color(), RgbColor::YELLOW);

    // Triggering rotary interaction flashes WHITE for 250 ms, then restores GREEN.
    ctrl.trigger_interaction(t0 + Duration::from_millis(100));
    ctrl.sync_to_device(&playing_mpd, &encoder, t0 + Duration::from_millis(150));
    assert_eq!(mock.led_color(), RgbColor::WHITE);

    ctrl.sync_to_device(
        &playing_mpd,
        &encoder,
        t0 + Duration::from_millis(100) + INTERACTION_FLASH_DURATION,
    );
    assert_eq!(mock.led_color(), RgbColor::GREEN);

    // Interaction flash is suppressed during amp fault.
    let fault_input = RotaryLedInput {
        amp_fault: true,
        ..playing_mpd
    };
    let fault_t = t0 + Duration::from_secs(1);
    ctrl.trigger_interaction(fault_t);
    ctrl.sync_to_device(&fault_input, &encoder, fault_t + Duration::from_millis(10));
    assert_eq!(mock.led_color(), RgbColor::RED);

    // Clean shutdown turns off LED.
    ctrl.turn_off(&encoder);
    assert_eq!(mock.led_color(), RgbColor::OFF);
}

#[test]
fn solid_to_same_color_blink_transitions_immediately_without_half_period_delay() {
    let (encoder, mock) = EncoderDevice::new_mocked();
    let mut ctrl = RotaryLedController::new();
    let t0 = Instant::now();

    let playing = RotaryLedInput {
        active_source: MediaSourceKind::Mpd,
        playing: true,
        network_connected: Some(true),
        ..RotaryLedInput::default()
    };
    ctrl.sync_to_device(&playing, &encoder, t0);
    assert_eq!(mock.led_color(), RgbColor::GREEN);

    // Pausing MPD keeps GREEN as the blink `on` color, so the controller must
    // immediately switch to OFF instead of staying solid for 1000 ms.
    let paused = RotaryLedInput {
        playing: false,
        ..playing
    };
    ctrl.sync_to_device(&paused, &encoder, t0 + Duration::from_millis(50));
    assert_eq!(mock.led_color(), RgbColor::OFF);
}

#[test]
fn controller_recovers_after_mock_write_fault() {
    let (encoder, mock) = EncoderDevice::new_mocked();
    let mut ctrl = RotaryLedController::new();
    let t0 = Instant::now();
    let input = RotaryLedInput {
        muted: true,
        ..RotaryLedInput::default()
    };

    mock.set_fault(Some("simulated GPIO write error".into()));
    ctrl.sync_to_device(&input, &encoder, t0);
    assert_eq!(mock.led_color(), RgbColor::OFF);

    // Clearing the fault must retry on the very next tick instead of sticking.
    mock.set_fault(None);
    ctrl.sync_to_device(&input, &encoder, t0 + Duration::from_millis(50));
    assert_eq!(mock.led_color(), RgbColor::RED);
}

#[test]
fn diagnostics_test_lease_yields_and_restores_status_color() {
    let (encoder, mock) = EncoderDevice::new_mocked();
    let test_coord = Arc::new(LedTestCoord::new());
    let mut ctrl = RotaryLedController::new();
    let t0 = Instant::now();
    let input = RotaryLedInput {
        active_source: MediaSourceKind::Bluetooth,
        bt_connected: true,
        playing: false,
        ..RotaryLedInput::default()
    };

    ctrl.sync_to_device(&input, &encoder, t0);
    assert_eq!(mock.led_color(), RgbColor::CYAN);

    // While diagnostics test is active, controller yields and does not write.
    mock.set_leds(RgbColor::RED);
    assert_eq!(
        ctrl.evaluate(
            &RotaryLedInput {
                test_in_progress: true,
                test_generation: test_coord.generation(),
                ..input.clone()
            },
            t0 + Duration::from_millis(50),
        ),
        None
    );
    assert_eq!(mock.led_color(), RgbColor::RED);

    // Running ScreenEncoderAdapter::run_led_test bumps generation even if the
    // controller never sampled test_in_progress == true between ticks.
    let adapter =
        ScreenEncoderAdapter::with_test_coord(Some(encoder.clone()), Arc::clone(&test_coord));
    let outcome = adapter.run_led_test();
    assert!(outcome.success);
    assert!(!test_coord.is_active());
    assert_eq!(test_coord.generation(), 1);

    // Next controller sync restores CYAN because test_generation changed.
    mock.set_leds(RgbColor::OFF);
    ctrl.sync_to_device(
        &RotaryLedInput {
            test_generation: test_coord.generation(),
            ..input
        },
        &encoder,
        t0 + Duration::from_millis(100),
    );
    assert_eq!(mock.led_color(), RgbColor::CYAN);
}

#[test]
fn rotary_led_setting_defaults_true_and_persists_toggle() {
    let mut cfg: CoreConfig = serde_json::from_str("{}").expect("empty config should parse");
    assert!(cfg.rotary_led_enabled);

    let desc = SETTINGS_CATALOG
        .iter()
        .find(|d| d.id == SettingId::RotaryLed)
        .expect("RotaryLed descriptor in catalog");
    assert!(row_state(&cfg, desc).right_selected);

    assert!(apply_toggle(&mut cfg, SettingId::RotaryLed, false));
    assert!(!cfg.rotary_led_enabled);
    assert!(!row_state(&cfg, desc).right_selected);

    let dir = ScopedTempDir::new("rotary-led-cfg");
    let path = dir.path().join("config.json");
    cfg.save(&path).expect("save config");
    let reloaded = CoreConfig::load(&path).expect("reload config");
    assert!(!reloaded.rotary_led_enabled);
}

#[test]
fn app_shell_rotary_led_input_tracks_fault_boot_mute_and_network_guard() {
    use screen_manager::network::NetworkSnapshotView;
    use screen_manager::ui::{AppShell, BootCheckLine, Framebuffer, MainWindow, NetworkUiUpdate};
    use screen_manager::volume::AmpVolumeState;

    let fb = Framebuffer::new_mocked().0;
    let _fb_win = fb.init_platform().expect("init framebuffer platform");
    let shell = AppShell::new(MainWindow::new().expect("create MainWindow"));

    // Failed initial NM snapshot (error_banner + empty snapshot) must NOT set Some(false).
    shell.apply_network_update(&NetworkUiUpdate {
        snapshot: NetworkSnapshotView::default(),
        error_banner: Some("NM unreachable".into()),
        ..NetworkUiUpdate::default()
    });
    assert_eq!(shell.rotary_led_input(false, 0).network_connected, None);

    // Valid empty snapshot (no error_banner) sets Some(false).
    shell.apply_network_update(&NetworkUiUpdate::default());
    assert_eq!(
        shell.rotary_led_input(false, 0).network_connected,
        Some(false)
    );

    // Amp fault + mute propagate without disturbing each other.
    shell.apply_amp_volume(&AmpVolumeState::new(40, true).with_fault_active(true));
    let fault_input = shell.rotary_led_input(false, 0);
    assert!(fault_input.amp_fault);
    assert!(fault_input.muted);

    // Boot splash + failed check propagate while booting == true.
    shell.window().set_boot_splash_visible(true);
    shell.window().set_boot_current_check(BootCheckLine {
        text: slint::SharedString::from("Amp probe failed"),
        running: false,
        ok: false,
    });
    let boot_input = shell.rotary_led_input(false, 0);
    assert!(boot_input.booting);
    assert!(boot_input.boot_failed);

    // Disabled setting short-circuits cleanly.
    shell.window().set_rotary_led_enabled(false);
    assert!(!shell.rotary_led_input(false, 0).enabled);
}

#![cfg(feature = "ui")]
//! Catalog consistency and drift guard between `crate::settings_catalog` and
//! `crate::config`, plus verification that `ui/settings_view.slint` contains
//! no hardcoded per-setting bounds.

use screen_manager::config::{
    CODEC_HUD_TIMEOUT_STEP_MS, CoreConfig, MAX_CODEC_HUD_TIMEOUT_MS, MAX_VOLUME_HUD_FADE_MS,
    MAX_VOLUME_HUD_TIMEOUT_MS, MAX_VOLUME_STEP_PERCENT, MIN_CODEC_HUD_TIMEOUT_MS,
    MIN_VOLUME_HUD_FADE_MS, MIN_VOLUME_HUD_TIMEOUT_MS, MIN_VOLUME_STEP_PERCENT,
    VOLUME_HUD_FADE_STEP_MS,
};
use screen_manager::settings_catalog::{
    SETTINGS_CATALOG, SettingControl, SettingId, SettingTier, apply_step, apply_toggle,
    find_setting, find_setting_by_key, row_state,
};

const SETTINGS_VIEW_SLINT: &str = include_str!("../ui/settings_view.slint");

#[test]
fn catalog_bounds_match_rust_config_domains() {
    let checks: &[(SettingId, i32, i32, i32)] = &[
        (
            SettingId::VolumeStepPercent,
            i32::from(MIN_VOLUME_STEP_PERCENT),
            i32::from(MAX_VOLUME_STEP_PERCENT),
            1,
        ),
        (
            SettingId::VolumeHudTimeoutMs,
            MIN_VOLUME_HUD_TIMEOUT_MS.cast_signed(),
            MAX_VOLUME_HUD_TIMEOUT_MS.cast_signed(),
            MIN_VOLUME_HUD_TIMEOUT_MS.cast_signed(),
        ),
        (
            SettingId::VolumeHudFadeMs,
            MIN_VOLUME_HUD_FADE_MS.cast_signed(),
            MAX_VOLUME_HUD_FADE_MS.cast_signed(),
            VOLUME_HUD_FADE_STEP_MS.cast_signed(),
        ),
        (
            SettingId::CodecHudTimeoutMs,
            MIN_CODEC_HUD_TIMEOUT_MS.cast_signed(),
            MAX_CODEC_HUD_TIMEOUT_MS.cast_signed(),
            CODEC_HUD_TIMEOUT_STEP_MS.cast_signed(),
        ),
    ];

    for &(id, expected_min, expected_max, expected_step) in checks {
        let desc = find_setting(id);
        match desc.control {
            SettingControl::Stepper { min, max, step, .. } => {
                assert_eq!(min, expected_min, "min mismatch for {id:?}");
                assert_eq!(max, expected_max, "max mismatch for {id:?}");
                assert_eq!(step, expected_step, "step mismatch for {id:?}");
            }
            SettingControl::TwoOption { .. } | SettingControl::Selector => {
                panic!("expected Stepper control for {id:?}");
            }
        }
    }
}

#[test]
fn catalog_keys_round_trip_and_tiers_are_populated() {
    assert!(
        SETTINGS_CATALOG
            .iter()
            .any(|d| d.tier == SettingTier::Basic)
    );
    assert!(
        SETTINGS_CATALOG
            .iter()
            .any(|d| d.tier == SettingTier::Advanced)
    );
    for desc in SETTINGS_CATALOG {
        assert_eq!(SettingId::from_key(desc.key()), Some(desc.id));
        assert_eq!(find_setting_by_key(desc.key()), Some(desc));
    }
    assert_eq!(SettingId::from_key("unknown_setting"), None);
    assert_eq!(find_setting_by_key("unknown_setting"), None);
}

#[test]
fn catalog_step_and_toggle_helpers_clamp_and_format() {
    let mut cfg = CoreConfig::default();

    assert!(apply_step(&mut cfg, SettingId::VolumeStepPercent, 1));
    assert_eq!(cfg.volume_step_percent.value(), 3);
    assert!(apply_step(&mut cfg, SettingId::VolumeStepPercent, -1));
    assert_eq!(cfg.volume_step_percent.value(), 2);
    // Direction 0 is a no-op.
    assert!(!apply_step(&mut cfg, SettingId::VolumeStepPercent, 0));
    // Step on a TwoOption setting returns false.
    assert!(!apply_step(&mut cfg, SettingId::TitleDisplayMode, 1));

    // Toggle on a Stepper setting returns false.
    assert!(!apply_toggle(&mut cfg, SettingId::VolumeStepPercent, true));
    assert!(apply_toggle(&mut cfg, SettingId::TitleDisplayMode, true));
    assert!(cfg.title_display_mode.is_split());
    assert!(apply_toggle(&mut cfg, SettingId::MarqueeFps, false));
    assert_eq!(cfg.marquee_fps.value(), 30);

    let state = row_state(&cfg, find_setting(SettingId::VolumeStepPercent));
    assert_eq!(state.value_text, "2 %");
    assert!(state.can_decrease);
    assert!(state.can_increase);

    // Exercise upper-bound and lower-bound clamping for every Stepper setting.
    for desc in SETTINGS_CATALOG {
        let SettingControl::Stepper { min, max, step, .. } = desc.control else {
            continue;
        };
        let steps_to_max = ((max - min) / step) + 5;
        let mut c = CoreConfig::default();
        for _ in 0..steps_to_max {
            assert!(apply_step(&mut c, desc.id, 1));
        }
        let at_max = row_state(&c, desc);
        assert!(!at_max.can_increase, "{:?} should clamp at max", desc.id);
        assert!(
            at_max.can_decrease,
            "{:?} should allow decrease at max",
            desc.id
        );

        for _ in 0..steps_to_max {
            assert!(apply_step(&mut c, desc.id, -1));
        }
        let at_min = row_state(&c, desc);
        assert!(!at_min.can_decrease, "{:?} should clamp at min", desc.id);
        assert!(
            at_min.can_increase,
            "{:?} should allow increase at min",
            desc.id
        );
    }
}

#[test]
fn catalog_toggle_helpers_apply_every_two_option_arm() {
    type BoolToggle = (SettingId, fn(&CoreConfig) -> bool);
    let bool_toggles: &[BoolToggle] = &[
        (SettingId::AutoBrightness, |c| c.auto_brightness_enabled),
        (SettingId::RotaryLed, |c| c.rotary_led_enabled),
        (
            SettingId::Linear(
                screen_manager::config::VisualizerMode::SpectrumBars,
                screen_manager::settings_catalog::LinearParam::ShowGrid,
            ),
            |c| c.visualizer.spectrum_bars.show_grid,
        ),
        (SettingId::VisualizerAutoStart, |c| c.visualizer_auto_start),
        (SettingId::VisualizerFps, |c| c.visualizer_force_60fps),
        (SettingId::MpdTrackArtLookup, |c| {
            c.cover_art.mpd_track_art_lookup
        }),
        (SettingId::MpdStationArtLookup, |c| {
            c.cover_art.mpd_station_art_lookup
        }),
        (SettingId::BluetoothHiresUpgrade, |c| {
            c.cover_art.bluetooth_hires_upgrade
        }),
        (SettingId::BluetoothWebArtLookup, |c| {
            c.cover_art.bluetooth_web_art_lookup
        }),
        (SettingId::ProviderDeezer, |c| c.cover_art.provider_deezer),
        (SettingId::ProviderItunes, |c| c.cover_art.provider_itunes),
        (SettingId::ProviderMusicbrainz, |c| {
            c.cover_art.provider_musicbrainz
        }),
        (SettingId::HomepageIconFallback, |c| {
            c.cover_art.homepage_icon_fallback
        }),
    ];
    for &(id, get) in bool_toggles {
        for right_selected in [true, false] {
            let mut cfg = CoreConfig::default();
            assert!(
                apply_toggle(&mut cfg, id, right_selected),
                "{id:?} right={right_selected} must apply"
            );
            assert_eq!(get(&cfg), right_selected, "{id:?} right={right_selected}");
        }
    }

    for right_selected in [true, false] {
        let mut cfg = CoreConfig::default();
        assert!(apply_toggle(
            &mut cfg,
            SettingId::TitleDisplayMode,
            right_selected
        ));
        assert_eq!(cfg.title_display_mode.is_split(), right_selected);

        assert!(apply_toggle(
            &mut cfg,
            SettingId::MarqueeFps,
            right_selected
        ));
        assert_eq!(
            cfg.marquee_fps.value(),
            if right_selected { 60 } else { 30 }
        );
    }

    // Every non-two-option catalog row (steppers and selectors) rejects
    // toggles in both directions.
    for desc in SETTINGS_CATALOG {
        if matches!(
            desc.control,
            SettingControl::Stepper { .. } | SettingControl::Selector
        ) {
            for right_selected in [true, false] {
                let mut cfg = CoreConfig::default();
                assert!(
                    !apply_toggle(&mut cfg, desc.id, right_selected),
                    "{:?} right={right_selected} must reject toggle",
                    desc.id
                );
            }
        }
    }
}

#[test]
fn settings_view_slint_does_not_hardcode_setting_rows() {
    for desc in SETTINGS_CATALOG {
        assert!(
            !SETTINGS_VIEW_SLINT.contains(desc.label),
            "settings_view.slint must render `{}` generically from SettingRowItem",
            desc.label
        );
    }
}

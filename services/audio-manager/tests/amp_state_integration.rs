//! Integration tests for amp_state module.

use audio_manager::AmpState;
use speaker_hardware::amp::PERCENT_TO_RAW;

#[test]
fn default_state() {
    let s = AmpState::default();
    assert_eq!(s.level_raw, 114);
    assert!(!s.muted);
}

#[test]
fn hardware_level_muted_keeps_level() {
    let s = AmpState {
        level_raw: 100,
        muted: true,
        ..AmpState::default()
    };
    // Mute no longer touches the level: the serial mute register silences
    // the output while the mixer keeps its volume.
    assert_eq!(s.hardware_level(), 100);
}

#[test]
fn hardware_level_unmuted() {
    let s = AmpState {
        level_raw: 100,
        muted: false,
        ..AmpState::default()
    };
    assert_eq!(s.hardware_level(), 100);
}

#[test]
fn mute_keeps_level() {
    let s = AmpState {
        level_raw: 100,
        muted: false,
        ..AmpState::default()
    }
    .mute();
    assert!(s.muted);
    assert_eq!(s.level_raw, 100);
    assert_eq!(s.hardware_level(), 100);
}

#[test]
fn unmute_keeps_level() {
    let s = AmpState {
        level_raw: 100,
        muted: true,
        ..AmpState::default()
    }
    .unmute();
    assert!(!s.muted);
    assert_eq!(s.level_raw, 100);
    assert_eq!(s.hardware_level(), 100);
}

#[test]
fn mute_idempotent() {
    let s = AmpState {
        level_raw: 50,
        muted: true,
        ..AmpState::default()
    }
    .mute();
    assert!(s.muted);
    assert_eq!(s.level_raw, 50);
}

#[test]
fn unmute_idempotent() {
    let s = AmpState {
        level_raw: 50,
        muted: false,
        ..AmpState::default()
    }
    .unmute();
    assert!(!s.muted);
    assert_eq!(s.level_raw, 50);
}

#[test]
fn with_percent_when_muted_stores_only() {
    let s = AmpState {
        level_raw: 50,
        muted: true,
        ..AmpState::default()
    }
    .with_percent(80, &PERCENT_TO_RAW);
    assert!(s.muted);
    assert_eq!(s.level_raw, PERCENT_TO_RAW[80]);
    assert_eq!(s.hardware_level(), PERCENT_TO_RAW[80]);
}

#[test]
fn with_percent_when_unmuted_applies() {
    let s = AmpState {
        level_raw: 50,
        muted: false,
        ..AmpState::default()
    }
    .with_percent(80, &PERCENT_TO_RAW);
    assert!(!s.muted);
    assert_eq!(s.level_raw, PERCENT_TO_RAW[80]);
    assert_eq!(s.hardware_level(), PERCENT_TO_RAW[80]);
}

#[test]
fn level_percent_inverse() {
    for (p, &raw) in PERCENT_TO_RAW.iter().enumerate() {
        let s = AmpState {
            level_raw: raw,
            muted: false,
            ..AmpState::default()
        };
        let back = s.level_percent(&PERCENT_TO_RAW);
        // The 1 dB register step means at most two percents share a raw
        // value, so the midpoint inverse is always within 1 %.
        let diff = (back as i16 - p as i16).abs();
        assert!(
            diff <= 1,
            "percent {} -> raw {} -> back {}",
            p,
            PERCENT_TO_RAW[p],
            back
        );
    }
}

#[test]
fn level_percent_muted_returns_stored() {
    let s = AmpState {
        level_raw: 100,
        muted: true,
        ..AmpState::default()
    };
    let p = s.level_percent(&PERCENT_TO_RAW);
    // Should return the percent corresponding to stored level 100
    assert!(p > 0);
}

#[test]
fn hardware_level_percent() {
    for (p, &raw) in PERCENT_TO_RAW.iter().enumerate() {
        let s = AmpState {
            level_raw: raw,
            muted: false,
            ..AmpState::default()
        };
        let back = s.hardware_level_percent(&PERCENT_TO_RAW);
        let diff = (back as i16 - p as i16).abs();
        // Midpoint inverse; at most two percents share a raw step.
        assert!(
            diff <= 1,
            "percent {} -> raw {} -> back {}",
            p,
            PERCENT_TO_RAW[p],
            back
        );
    }
}

#[test]
fn hardware_level_percent_muted_keeps_level() {
    // Mute no longer clamps the hardware level; it reads back as the level.
    let s = AmpState {
        level_raw: 100,
        muted: true,
        ..AmpState::default()
    };
    let p = s.hardware_level_percent(&PERCENT_TO_RAW);
    // raw 100 (-44 dB) reads back as the midpoint of percent 27/28.
    assert_eq!(p, 28);
}

#[test]
fn listening_profile_and_amp_tuning_validation_and_presets() {
    use audio_manager::{AmpTuning, ListeningProfile};
    use speaker_hardware::{LimiterSlew, PowerModeProfile};

    for p in [
        ListeningProfile::Reference,
        ListeningProfile::Everyday,
        ListeningProfile::HighOutput,
        ListeningProfile::LateNight,
        ListeningProfile::Custom,
    ] {
        assert_eq!(ListeningProfile::parse(p.as_str()).unwrap(), p);
        assert_eq!(p.to_string(), p.as_str());
    }
    ListeningProfile::parse("invalid").unwrap_err();

    assert_eq!(
        AmpTuning::parse_pm_profile("pmp0").unwrap(),
        PowerModeProfile::Pmp0
    );
    assert_eq!(
        AmpTuning::parse_pm_profile("PMP2").unwrap(),
        PowerModeProfile::Pmp2
    );
    assert_eq!(
        AmpTuning::parse_pm_profile("4").unwrap(),
        PowerModeProfile::Pmp4
    );
    AmpTuning::parse_pm_profile("pmp1").unwrap_err();
    AmpTuning::parse_pm_profile("pmp3").unwrap_err();
    AmpTuning::parse_pm_profile("pmp5").unwrap_err();
    assert_eq!(AmpTuning::pm_profile_str(PowerModeProfile::Pmp1), "pmp1");
    assert_eq!(AmpTuning::pm_profile_str(PowerModeProfile::Pmp3), "pmp3");
    assert_eq!(
        AmpTuning::pm_profile_str(PowerModeProfile::Pmp5Custom),
        "pmp5"
    );

    let base = AmpTuning::default().with_volume_cap_db(-6).unwrap();
    assert_eq!(base.max_raw_for_cap(), 138);

    let reference = base.with_profile(ListeningProfile::Reference);
    assert_eq!(reference.pm_profile, PowerModeProfile::Pmp2);
    assert_eq!(reference.limiter_threshold_dbfs, -2);
    assert_eq!(reference.limiter_attack, LimiterSlew::Fast);
    assert_eq!(reference.limiter_release, LimiterSlew::Slow);
    assert!(!reference.soft_clip);
    assert_eq!(reference.volume_cap_db, -6);

    let high = base.with_profile(ListeningProfile::HighOutput);
    assert_eq!(high.pm_profile, PowerModeProfile::Pmp4);
    assert_eq!(high.limiter_threshold_dbfs, -3);
    assert!(high.soft_clip);

    let everyday = high.with_profile(ListeningProfile::Everyday);
    assert_eq!(everyday.limiter_threshold_dbfs, -4);
    assert_eq!(everyday.volume_cap_db, -6);

    let custom = everyday.with_profile(ListeningProfile::Custom);
    assert_eq!(custom.profile, ListeningProfile::Custom);
    assert_eq!(custom.limiter_threshold_dbfs, -4);

    // Validation bounds.
    everyday.validate().unwrap();
    AmpTuning {
        volume_cap_db: 1,
        ..everyday
    }
    .validate()
    .unwrap_err();
    AmpTuning {
        pm_profile: PowerModeProfile::Pmp1,
        ..everyday
    }
    .validate()
    .unwrap_err();
    AmpTuning {
        limiter_threshold_dbfs: -1,
        ..everyday
    }
    .validate()
    .unwrap_err();
    everyday.with_volume_cap_db(1).unwrap_err();
    everyday.with_volume_cap_db(-25).unwrap_err();
    everyday
        .with_pm_profile(PowerModeProfile::Pmp3)
        .unwrap_err();
    everyday.with_limiter_threshold_dbfs(-25).unwrap_err();
    everyday.with_limiter_threshold_dbfs(-1).unwrap_err();
}

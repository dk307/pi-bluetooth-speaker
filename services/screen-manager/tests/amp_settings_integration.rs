//! Integration tests for Amplifier Settings domain logic, row projection, and mock D-Bus backend.

use screen_manager::amp_settings::{
    AmpAutoSwitchPolicy, AmpControlKind, AmpLimiterSlew, AmpListeningProfile, AmpPowerModeProfile,
    AmpSettingCommand, AmpSettingId, AmpSettingsBackend, AmpSettingsSnapshot,
    MAX_LIMITER_THRESHOLD_DBFS, MAX_VOLUME_CAP_DB, MIN_LIMITER_THRESHOLD_DBFS, MIN_VOLUME_CAP_DB,
    MockAmpSettingsBackend, amp_advanced_rows, amp_basic_rows, apply_amp_step, apply_amp_toggle,
    reset_amp_snapshot,
};

#[test]
fn enums_parse_step_and_round_trip() {
    for p in [
        AmpListeningProfile::Reference,
        AmpListeningProfile::Everyday,
        AmpListeningProfile::HighOutput,
        AmpListeningProfile::LateNight,
        AmpListeningProfile::Custom,
    ] {
        assert_eq!(AmpListeningProfile::parse(p.as_dbus_str()).unwrap(), p);
    }
    AmpListeningProfile::parse("bogus").unwrap_err();
    assert_eq!(
        AmpListeningProfile::Everyday.step(1),
        AmpListeningProfile::HighOutput
    );
    assert_eq!(
        AmpListeningProfile::Reference.step(-1),
        AmpListeningProfile::LateNight
    );
    assert_eq!(
        AmpListeningProfile::Custom.step(1),
        AmpListeningProfile::HighOutput
    );

    for pol in [
        AmpAutoSwitchPolicy::LastPlay,
        AmpAutoSwitchPolicy::FirstPlay,
        AmpAutoSwitchPolicy::Priority,
    ] {
        assert_eq!(AmpAutoSwitchPolicy::parse(pol.as_dbus_str()).unwrap(), pol);
    }
    AmpAutoSwitchPolicy::parse("bogus").unwrap_err();
    assert_eq!(
        AmpAutoSwitchPolicy::LastPlay.step(1),
        AmpAutoSwitchPolicy::FirstPlay
    );
    assert_eq!(
        AmpAutoSwitchPolicy::LastPlay.step(-1),
        AmpAutoSwitchPolicy::Priority
    );

    for pm in [
        AmpPowerModeProfile::Pmp0,
        AmpPowerModeProfile::Pmp2,
        AmpPowerModeProfile::Pmp4,
    ] {
        assert_eq!(AmpPowerModeProfile::parse(pm.as_dbus_str()).unwrap(), pm);
    }
    AmpPowerModeProfile::parse("pmp1").unwrap_err();
    AmpPowerModeProfile::parse("pmp3").unwrap_err();
    assert_eq!(AmpPowerModeProfile::Pmp0.step(1), AmpPowerModeProfile::Pmp2);
    assert_eq!(
        AmpPowerModeProfile::Pmp0.step(-1),
        AmpPowerModeProfile::Pmp4
    );

    for slew in [
        AmpLimiterSlew::Slow,
        AmpLimiterSlew::Normal,
        AmpLimiterSlew::Fast,
    ] {
        assert_eq!(AmpLimiterSlew::parse(slew.as_dbus_str()).unwrap(), slew);
    }
    AmpLimiterSlew::parse("turbo").unwrap_err();
    assert_eq!(AmpLimiterSlew::Slow.step(1), AmpLimiterSlew::Normal);
    assert_eq!(AmpLimiterSlew::Slow.step(-1), AmpLimiterSlew::Fast);
}

#[test]
fn setting_ids_and_row_projections_match_bounds() {
    for id in [
        AmpSettingId::ListeningProfile,
        AmpSettingId::VolumeCapDb,
        AmpSettingId::AutoSwitchPolicy,
        AmpSettingId::PowerModeProfile,
        AmpSettingId::LimiterThresholdDbfs,
        AmpSettingId::LimiterAttack,
        AmpSettingId::LimiterRelease,
        AmpSettingId::SoftClip,
    ] {
        assert_eq!(AmpSettingId::from_key(id.key()), Some(id));
    }
    assert_eq!(AmpSettingId::from_key("unknown"), None);

    let snap = AmpSettingsSnapshot::default();
    let basic = amp_basic_rows(&snap);
    assert_eq!(basic.len(), 3);
    assert_eq!(basic[0].value_text, "Everyday");
    assert_eq!(basic[1].value_text, "0 dB");
    assert!(basic[1].can_decrease);
    assert!(!basic[1].can_increase);
    assert_eq!(basic[2].value_text, "Last Play");

    let adv = amp_advanced_rows(&snap);
    assert_eq!(adv.len(), 5);
    assert_eq!(adv[0].value_text, "PMP2");
    assert_eq!(adv[1].value_text, "-4 dBFS");
    assert!(adv[1].can_decrease);
    assert!(adv[1].can_increase);
    assert_eq!(adv[4].kind, AmpControlKind::TwoOption);
    assert!(adv[4].right_selected);
}

#[test]
fn step_toggle_custom_transition_and_reset() {
    let mut snap = AmpSettingsSnapshot::default();

    // Volume cap step down preserves Everyday profile.
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::VolumeCapDb, -1),
        Some(AmpSettingCommand::SetVolumeCapDb(-1))
    );
    assert_eq!(snap.listening_profile, AmpListeningProfile::Everyday);

    // At MAX_VOLUME_CAP_DB, stepping up is a no-op; at MIN_VOLUME_CAP_DB, stepping down is a no-op.
    snap.volume_cap_db = MIN_VOLUME_CAP_DB;
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::VolumeCapDb, -1),
        None
    );
    snap.volume_cap_db = MAX_VOLUME_CAP_DB;
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::VolumeCapDb, 1),
        None
    );

    // Profile step applies preset values.
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::ListeningProfile, 1),
        Some(AmpSettingCommand::SetListeningProfile(
            AmpListeningProfile::HighOutput
        ))
    );
    assert_eq!(snap.pm_profile, AmpPowerModeProfile::Pmp4);
    assert_eq!(snap.limiter_threshold_dbfs, -3);

    let ref_snap = snap.with_profile(AmpListeningProfile::Reference);
    assert_eq!(ref_snap.limiter_threshold_dbfs, -2);
    assert!(!ref_snap.soft_clip);
    let ev_snap = ref_snap.with_profile(AmpListeningProfile::Everyday);
    assert_eq!(ev_snap.limiter_threshold_dbfs, -4);
    let cust_snap = ev_snap.with_profile(AmpListeningProfile::Custom);
    assert_eq!(cust_snap.listening_profile, AmpListeningProfile::Custom);

    // Step auto-switch, power mode, attack, release, and soft-clip (no-op on step).
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::AutoSwitchPolicy, 1),
        Some(AmpSettingCommand::SetAutoSwitchPolicy(
            AmpAutoSwitchPolicy::FirstPlay
        ))
    );
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::PowerModeProfile, 1),
        Some(AmpSettingCommand::SetPowerModeProfile(
            AmpPowerModeProfile::Pmp0
        ))
    );
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::LimiterAttack, -1),
        Some(AmpSettingCommand::SetLimiterSlew(
            AmpLimiterSlew::Normal,
            AmpLimiterSlew::Normal
        ))
    );
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::LimiterRelease, 1),
        Some(AmpSettingCommand::SetLimiterSlew(
            AmpLimiterSlew::Normal,
            AmpLimiterSlew::Fast
        ))
    );
    assert_eq!(apply_amp_step(&mut snap, AmpSettingId::SoftClip, 1), None);

    // Advanced edits switch ListeningProfile -> Custom.
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::LimiterThresholdDbfs, -1),
        Some(AmpSettingCommand::SetLimiterThreshold(-4))
    );
    assert_eq!(snap.listening_profile, AmpListeningProfile::Custom);

    snap.limiter_threshold_dbfs = MIN_LIMITER_THRESHOLD_DBFS;
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::LimiterThresholdDbfs, -1),
        None
    );
    snap.limiter_threshold_dbfs = MAX_LIMITER_THRESHOLD_DBFS;
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::LimiterThresholdDbfs, 1),
        None
    );

    assert_eq!(
        apply_amp_toggle(&mut snap, AmpSettingId::SoftClip, false),
        Some(AmpSettingCommand::SetSoftClip(false))
    );
    assert_eq!(
        apply_amp_toggle(&mut snap, AmpSettingId::SoftClip, false),
        None
    );
    assert_eq!(
        apply_amp_toggle(&mut snap, AmpSettingId::VolumeCapDb, true),
        None
    );

    assert_eq!(
        reset_amp_snapshot(&mut snap),
        AmpSettingCommand::ResetDefaults
    );
    assert_eq!(snap, AmpSettingsSnapshot::default());
}

#[tokio::test]
async fn mock_backend_applies_and_fetches_snapshot() {
    let backend = MockAmpSettingsBackend::new(AmpSettingsSnapshot::default());

    backend
        .apply_command(AmpSettingCommand::SetListeningProfile(
            AmpListeningProfile::LateNight,
        ))
        .await
        .unwrap();
    backend
        .apply_command(AmpSettingCommand::SetVolumeCapDb(-6))
        .await
        .unwrap();
    backend
        .apply_command(AmpSettingCommand::SetAutoSwitchPolicy(
            AmpAutoSwitchPolicy::Priority,
        ))
        .await
        .unwrap();
    backend
        .apply_command(AmpSettingCommand::SetPowerModeProfile(
            AmpPowerModeProfile::Pmp4,
        ))
        .await
        .unwrap();
    backend
        .apply_command(AmpSettingCommand::SetLimiterThreshold(-10))
        .await
        .unwrap();
    backend
        .apply_command(AmpSettingCommand::SetLimiterSlew(
            AmpLimiterSlew::Fast,
            AmpLimiterSlew::Slow,
        ))
        .await
        .unwrap();
    backend
        .apply_command(AmpSettingCommand::SetSoftClip(true))
        .await
        .unwrap();

    let fetched = backend.fetch_snapshot().await.unwrap();
    assert_eq!(fetched.listening_profile, AmpListeningProfile::Custom);
    assert_eq!(fetched.volume_cap_db, -6);
    assert_eq!(fetched.auto_switch_policy, AmpAutoSwitchPolicy::Priority);
    assert_eq!(fetched.pm_profile, AmpPowerModeProfile::Pmp4);
    assert_eq!(fetched.limiter_threshold_dbfs, -10);
    assert_eq!(fetched.limiter_attack, AmpLimiterSlew::Fast);
    assert_eq!(fetched.limiter_release, AmpLimiterSlew::Slow);
    assert!(fetched.soft_clip);

    backend
        .apply_command(AmpSettingCommand::ResetDefaults)
        .await
        .unwrap();
    assert_eq!(
        backend.fetch_snapshot().await.unwrap(),
        AmpSettingsSnapshot::default()
    );
}

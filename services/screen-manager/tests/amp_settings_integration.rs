//! Integration tests for Amplifier Settings domain logic, row projection, and mock D-Bus backend.

use screen_manager::amp_settings::{
    AmpAutoSwitchPolicy, AmpControlKind, AmpLimiterSlew, AmpListeningProfile, AmpPowerModeProfile,
    AmpSettingCommand, AmpSettingEnumExt, AmpSettingId, AmpSettingsBackend, AmpSettingsSnapshot,
    MAX_LIMITER_THRESHOLD_DBFS, MAX_VOLUME_CAP_DB, MIN_LIMITER_THRESHOLD_DBFS, MIN_VOLUME_CAP_DB,
    MockAmpSettingsBackend, amp_rows, apply_amp_step, apply_amp_toggle, reset_amp_snapshot,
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
        AmpListeningProfile::Custom
    );
    assert_eq!(
        AmpListeningProfile::Custom.step(1),
        AmpListeningProfile::Reference
    );
    assert_eq!(
        AmpListeningProfile::LateNight.step(1),
        AmpListeningProfile::Custom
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
        assert_eq!(
            AmpPowerModeProfile::parse_allowed(pm.as_dbus_str()).unwrap(),
            pm
        );
    }
    AmpPowerModeProfile::parse_allowed("pmp1").unwrap_err();
    AmpPowerModeProfile::parse_allowed("pmp3").unwrap_err();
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
    let rows = amp_rows(&snap);
    assert_eq!(rows.len(), 8);
    assert_eq!(rows[0].value_text, "Everyday");
    assert!(!rows[0].readonly);
    assert_eq!(rows[1].value_text, "0 dB");
    assert!(!rows[1].readonly);
    assert!(rows[1].can_decrease);
    assert!(!rows[1].can_increase);
    assert_eq!(rows[2].value_text, "Last Played");
    assert!(!rows[2].readonly);

    // Preset active -> tuning rows 3..8 are readonly.
    assert_eq!(rows[3].value_text, "High Perf (PMP2)");
    assert!(rows[3].readonly);
    assert_eq!(rows[4].value_text, "-4 dBFS");
    assert!(rows[4].readonly);
    assert!(!rows[4].can_decrease);
    assert!(!rows[4].can_increase);
    assert_eq!(rows[7].kind, AmpControlKind::TwoOption);
    assert!(rows[7].readonly);
    assert!(rows[7].right_selected);

    // Custom active -> tuning rows 3..8 are editable.
    let custom_rows = amp_rows(&snap.with_profile(AmpListeningProfile::Custom));
    assert!(!custom_rows[3].readonly);
    assert!(!custom_rows[4].readonly);
    assert!(custom_rows[4].can_decrease);
    assert!(custom_rows[4].can_increase);
    assert!(!custom_rows[7].readonly);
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

    // Step auto-switch (works in any profile), then verify preset read-only guard.
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::AutoSwitchPolicy, 1),
        Some(AmpSettingCommand::SetAutoSwitchPolicy(
            AmpAutoSwitchPolicy::FirstPlay
        ))
    );
    assert_eq!(apply_amp_step(&mut snap, AmpSettingId::SoftClip, 1), None);

    // While a preset is active, tuning rows are read-only (return None).
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::PowerModeProfile, 1),
        None
    );
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::LimiterThresholdDbfs, -1),
        None
    );
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::LimiterAttack, 1),
        None
    );
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::LimiterRelease, 1),
        None
    );
    assert_eq!(
        apply_amp_toggle(&mut snap, AmpSettingId::SoftClip, false),
        None
    );

    // Switching to Custom unlocks individual tuning rows.
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::ListeningProfile, 2),
        Some(AmpSettingCommand::SetListeningProfile(
            AmpListeningProfile::LateNight
        ))
    );
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::ListeningProfile, 1),
        Some(AmpSettingCommand::SetListeningProfile(
            AmpListeningProfile::Custom
        ))
    );
    assert_eq!(snap.listening_profile, AmpListeningProfile::Custom);

    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::LimiterThresholdDbfs, -1),
        Some(AmpSettingCommand::SetLimiterThreshold(-19))
    );
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::PowerModeProfile, 1),
        Some(AmpSettingCommand::SetPowerModeProfile(
            AmpPowerModeProfile::Pmp2
        ))
    );
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::LimiterAttack, -1),
        Some(AmpSettingCommand::SetLimiterSlew(
            AmpLimiterSlew::Slow,
            AmpLimiterSlew::Slow
        ))
    );
    assert_eq!(
        apply_amp_step(&mut snap, AmpSettingId::LimiterRelease, 1),
        Some(AmpSettingCommand::SetLimiterSlew(
            AmpLimiterSlew::Slow,
            AmpLimiterSlew::Normal
        ))
    );
}

#[test]
fn step_toggle_bounds_and_reset() {
    let mut snap = AmpSettingsSnapshot::default().with_profile(AmpListeningProfile::Custom);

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
    // Tuning overrides are rejected while a named preset is active.
    backend
        .apply_command(AmpSettingCommand::SetPowerModeProfile(
            AmpPowerModeProfile::Pmp4,
        ))
        .await
        .unwrap_err();
    backend
        .apply_command(AmpSettingCommand::SetListeningProfile(
            AmpListeningProfile::Custom,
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

struct MockDbusAmp {
    state: std::sync::Arc<std::sync::Mutex<AmpSettingsSnapshot>>,
}

#[zbus::interface(name = "org.speaker.AudioManager1")]
impl MockDbusAmp {
    fn set_listening_profile(&self, p: &str) {
        let parsed = AmpListeningProfile::parse(p).unwrap();
        let mut s = self.state.lock().unwrap();
        *s = s.with_profile(parsed);
    }
    fn set_volume_cap_db(&self, db: i16) {
        self.state.lock().unwrap().volume_cap_db = i8::try_from(db).unwrap();
    }
    fn set_power_mode_profile(&self, p: &str) -> Result<(), zbus::fdo::Error> {
        let mut s = self.state.lock().unwrap();
        if s.listening_profile != AmpListeningProfile::Custom {
            return Err(zbus::fdo::Error::Failed(
                "power mode profile is read-only unless listening profile is 'custom'".into(),
            ));
        }
        s.pm_profile = AmpPowerModeProfile::parse_allowed(p).unwrap();
        Ok(())
    }
    fn set_limiter_threshold_dbfs(&self, dbfs: i16) -> Result<(), zbus::fdo::Error> {
        let mut s = self.state.lock().unwrap();
        if s.listening_profile != AmpListeningProfile::Custom {
            return Err(zbus::fdo::Error::Failed(
                "limiter threshold is read-only unless listening profile is 'custom'".into(),
            ));
        }
        s.limiter_threshold_dbfs = dbfs;
        Ok(())
    }
    fn set_limiter_slew(&self, attack: &str, release: &str) -> Result<(), zbus::fdo::Error> {
        let mut s = self.state.lock().unwrap();
        if s.listening_profile != AmpListeningProfile::Custom {
            return Err(zbus::fdo::Error::Failed(
                "limiter slew is read-only unless listening profile is 'custom'".into(),
            ));
        }
        s.limiter_attack = AmpLimiterSlew::parse(attack).unwrap();
        s.limiter_release = AmpLimiterSlew::parse(release).unwrap();
        Ok(())
    }
    fn set_soft_clip(&self, enabled: bool) -> Result<(), zbus::fdo::Error> {
        let mut s = self.state.lock().unwrap();
        if s.listening_profile != AmpListeningProfile::Custom {
            return Err(zbus::fdo::Error::Failed(
                "soft-clipping is read-only unless listening profile is 'custom'".into(),
            ));
        }
        s.soft_clip = enabled;
        Ok(())
    }
    fn reset_amp_defaults(&self) {
        let mut s = self.state.lock().unwrap();
        let pol = s.auto_switch_policy;
        *s = AmpSettingsSnapshot {
            auto_switch_policy: pol,
            ..AmpSettingsSnapshot::default()
        };
    }
    #[zbus(property)]
    fn listening_profile(&self) -> String {
        self.state
            .lock()
            .unwrap()
            .listening_profile
            .as_dbus_str()
            .to_string()
    }
    #[zbus(property)]
    fn volume_cap_db(&self) -> i16 {
        i16::from(self.state.lock().unwrap().volume_cap_db)
    }
    #[zbus(property)]
    fn power_mode_profile(&self) -> String {
        self.state
            .lock()
            .unwrap()
            .pm_profile
            .as_dbus_str()
            .to_string()
    }
    #[zbus(property)]
    fn limiter_threshold_dbfs(&self) -> i16 {
        self.state.lock().unwrap().limiter_threshold_dbfs
    }
    #[zbus(property)]
    fn limiter_attack(&self) -> String {
        self.state
            .lock()
            .unwrap()
            .limiter_attack
            .as_dbus_str()
            .to_string()
    }
    #[zbus(property)]
    fn limiter_release(&self) -> String {
        self.state
            .lock()
            .unwrap()
            .limiter_release
            .as_dbus_str()
            .to_string()
    }
    #[zbus(property)]
    fn soft_clip(&self) -> bool {
        self.state.lock().unwrap().soft_clip
    }
}

struct MockDbusSources {
    state: std::sync::Arc<std::sync::Mutex<AmpSettingsSnapshot>>,
}

#[zbus::interface(name = "org.speaker.AudioSources1")]
impl MockDbusSources {
    fn set_auto_switch_policy(&self, policy: &str) {
        self.state.lock().unwrap().auto_switch_policy = AmpAutoSwitchPolicy::parse(policy).unwrap();
    }
    #[zbus(property)]
    fn auto_switch_policy(&self) -> String {
        self.state
            .lock()
            .unwrap()
            .auto_switch_policy
            .as_dbus_str()
            .to_string()
    }
}

#[tokio::test]
async fn live_backend_fetch_and_apply_over_private_dbus() {
    use screen_manager::amp_settings::LiveAmpSettingsBackend;

    let shared = std::sync::Arc::new(std::sync::Mutex::new(AmpSettingsSnapshot::default()));
    let (_bus, addr) = speaker_common::diag::spawn_private_bus();
    let _server = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .name("org.speaker.AudioManager")
        .unwrap()
        .serve_at(
            "/org/speaker/amp",
            MockDbusAmp {
                state: std::sync::Arc::clone(&shared),
            },
        )
        .unwrap()
        .serve_at(
            "/org/speaker/sources",
            MockDbusSources {
                state: std::sync::Arc::clone(&shared),
            },
        )
        .unwrap()
        .build()
        .await
        .unwrap();
    let client = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();

    // Tuning edits while HighOutput preset is active must fail over D-Bus.
    LiveAmpSettingsBackend::apply_command_on(
        &client,
        AmpSettingCommand::SetListeningProfile(AmpListeningProfile::HighOutput),
    )
    .await
    .unwrap();
    LiveAmpSettingsBackend::apply_command_on(
        &client,
        AmpSettingCommand::SetPowerModeProfile(AmpPowerModeProfile::Pmp0),
    )
    .await
    .unwrap_err();
    LiveAmpSettingsBackend::apply_command_on(
        &client,
        AmpSettingCommand::SetListeningProfile(AmpListeningProfile::Custom),
    )
    .await
    .unwrap();

    for cmd in [
        AmpSettingCommand::SetVolumeCapDb(-8),
        AmpSettingCommand::SetAutoSwitchPolicy(AmpAutoSwitchPolicy::Priority),
        AmpSettingCommand::SetPowerModeProfile(AmpPowerModeProfile::Pmp0),
        AmpSettingCommand::SetLimiterThreshold(-12),
        AmpSettingCommand::SetLimiterSlew(AmpLimiterSlew::Fast, AmpLimiterSlew::Slow),
        AmpSettingCommand::SetSoftClip(false),
    ] {
        LiveAmpSettingsBackend::apply_command_on(&client, cmd)
            .await
            .unwrap();
    }

    let snap = LiveAmpSettingsBackend::fetch_snapshot_on(&client)
        .await
        .unwrap();
    assert_eq!(snap.listening_profile, AmpListeningProfile::Custom);
    assert_eq!(snap.volume_cap_db, -8);
    assert_eq!(snap.auto_switch_policy, AmpAutoSwitchPolicy::Priority);
    assert_eq!(snap.pm_profile, AmpPowerModeProfile::Pmp0);
    assert_eq!(snap.limiter_threshold_dbfs, -12);
    assert_eq!(snap.limiter_attack, AmpLimiterSlew::Fast);
    assert_eq!(snap.limiter_release, AmpLimiterSlew::Slow);
    assert!(!snap.soft_clip);

    LiveAmpSettingsBackend::apply_command_on(&client, AmpSettingCommand::ResetDefaults)
        .await
        .unwrap();
    let reset = LiveAmpSettingsBackend::fetch_snapshot_on(&client)
        .await
        .unwrap();
    assert_eq!(reset, AmpSettingsSnapshot::default());
}

#[tokio::test]
async fn live_backend_fetch_degrades_gracefully_without_sources_interface() {
    use screen_manager::amp_settings::LiveAmpSettingsBackend;

    let shared = std::sync::Arc::new(std::sync::Mutex::new(
        AmpSettingsSnapshot::default().with_profile(AmpListeningProfile::Reference),
    ));
    let (_bus, addr) = speaker_common::diag::spawn_private_bus();
    // Serve ONLY /org/speaker/amp (no /org/speaker/sources, as when dsp_watch_enabled = false).
    let _server = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .name("org.speaker.AudioManager")
        .unwrap()
        .serve_at(
            "/org/speaker/amp",
            MockDbusAmp {
                state: std::sync::Arc::clone(&shared),
            },
        )
        .unwrap()
        .build()
        .await
        .unwrap();
    let client = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();

    let snap = LiveAmpSettingsBackend::fetch_snapshot_on(&client)
        .await
        .expect("amp settings should load even if AudioSources1 is absent");
    assert_eq!(snap.listening_profile, AmpListeningProfile::Reference);
    assert_eq!(snap.limiter_threshold_dbfs, -2);
    assert_eq!(snap.auto_switch_policy, AmpAutoSwitchPolicy::LastPlay);

    // Exercise apply_confirmed across all command variants.
    let mut confirmed = AmpSettingsSnapshot::default();
    confirmed.apply_confirmed(AmpSettingCommand::SetListeningProfile(
        AmpListeningProfile::Custom,
    ));
    confirmed.apply_confirmed(AmpSettingCommand::SetVolumeCapDb(-6));
    confirmed.apply_confirmed(AmpSettingCommand::SetAutoSwitchPolicy(
        AmpAutoSwitchPolicy::Priority,
    ));
    confirmed.apply_confirmed(AmpSettingCommand::SetPowerModeProfile(
        AmpPowerModeProfile::Pmp4,
    ));
    confirmed.apply_confirmed(AmpSettingCommand::SetLimiterThreshold(-10));
    confirmed.apply_confirmed(AmpSettingCommand::SetLimiterSlew(
        AmpLimiterSlew::Fast,
        AmpLimiterSlew::Slow,
    ));
    confirmed.apply_confirmed(AmpSettingCommand::SetSoftClip(false));
    assert_eq!(confirmed.listening_profile, AmpListeningProfile::Custom);
    assert_eq!(confirmed.volume_cap_db, -6);
    assert_eq!(confirmed.auto_switch_policy, AmpAutoSwitchPolicy::Priority);
    assert_eq!(confirmed.pm_profile, AmpPowerModeProfile::Pmp4);
    assert_eq!(confirmed.limiter_threshold_dbfs, -10);
    assert_eq!(confirmed.limiter_attack, AmpLimiterSlew::Fast);
    assert_eq!(confirmed.limiter_release, AmpLimiterSlew::Slow);
    assert!(!confirmed.soft_clip);
    confirmed.apply_confirmed(AmpSettingCommand::ResetDefaults);
    assert_eq!(confirmed, AmpSettingsSnapshot::default());
}

struct ConfigurableAmpBackend {
    snapshot: std::sync::Mutex<AmpSettingsSnapshot>,
    fail_apply: std::sync::atomic::AtomicBool,
    fail_fetch: std::sync::atomic::AtomicBool,
    applied: std::sync::Mutex<Vec<AmpSettingCommand>>,
}

impl ConfigurableAmpBackend {
    fn new(initial: AmpSettingsSnapshot) -> Self {
        Self {
            snapshot: std::sync::Mutex::new(initial),
            fail_apply: std::sync::atomic::AtomicBool::new(false),
            fail_fetch: std::sync::atomic::AtomicBool::new(false),
            applied: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl AmpSettingsBackend for ConfigurableAmpBackend {
    fn fetch_snapshot(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<AmpSettingsSnapshot, String>> + Send + '_>,
    > {
        Box::pin(async {
            if self.fail_fetch.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("fetch failed".to_owned());
            }
            Ok(*self.snapshot.lock().unwrap())
        })
    }

    fn apply_command(
        &self,
        cmd: AmpSettingCommand,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async move {
            if self.fail_apply.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("apply failed".to_owned());
            }
            self.applied.lock().unwrap().push(cmd);
            self.snapshot.lock().unwrap().apply_confirmed(cmd);
            Ok(())
        })
    }
}

#[tokio::test]
async fn amp_worker_loop_handles_fetch_apply_and_rollback_paths() {
    use screen_manager::ui::{AmpWorkerRequest, AppShell};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    let initial = AmpSettingsSnapshot::default();
    let backend_impl = Arc::new(ConfigurableAmpBackend::new(
        initial.with_profile(AmpListeningProfile::LateNight),
    ));
    let backend: Arc<dyn AmpSettingsBackend> = Arc::<ConfigurableAmpBackend>::clone(&backend_impl);

    let snap_ref = Arc::new(std::sync::Mutex::new(initial));
    let confirmed_ref = Arc::new(std::sync::Mutex::new(initial));
    let seq_ref = Arc::new(AtomicU64::new(1));
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();

    let worker = tokio::spawn(AppShell::run_amp_worker_loop(
        rx,
        Arc::clone(&backend),
        Arc::clone(&snap_ref),
        Arc::clone(&confirmed_ref),
        Arc::clone(&seq_ref),
        slint::Weak::default(),
    ));

    // 1. Fetch reconciles confirmed_ref from backend truth.
    tx.send(AmpWorkerRequest::Fetch { seq: 1 }).unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        confirmed_ref.lock().unwrap().listening_profile,
        AmpListeningProfile::LateNight
    );

    // 2. Successful Apply updates confirmed_ref directly.
    seq_ref.store(2, Ordering::SeqCst);
    tx.send(AmpWorkerRequest::Apply {
        seq: 2,
        cmd: AmpSettingCommand::SetVolumeCapDb(-6),
    })
    .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(confirmed_ref.lock().unwrap().volume_cap_db, -6);

    // 3. Failed Apply + successful Fetch reconciles back to backend truth.
    backend_impl.fail_apply.store(true, Ordering::SeqCst);
    seq_ref.store(3, Ordering::SeqCst);
    tx.send(AmpWorkerRequest::Apply {
        seq: 3,
        cmd: AmpSettingCommand::SetVolumeCapDb(-12),
    })
    .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(confirmed_ref.lock().unwrap().volume_cap_db, -6);

    // 4. Failed Apply + failed Fetch uses fallback confirmed_ref without panicking.
    backend_impl.fail_fetch.store(true, Ordering::SeqCst);
    seq_ref.store(4, Ordering::SeqCst);
    tx.send(AmpWorkerRequest::Apply {
        seq: 4,
        cmd: AmpSettingCommand::SetVolumeCapDb(-18),
    })
    .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(confirmed_ref.lock().unwrap().volume_cap_db, -6);

    drop(tx);
    worker.await.unwrap();
}

#[tokio::test]
async fn app_shell_amp_callbacks_dispatch_to_worker() {
    use screen_manager::ui::{AppShell, Framebuffer, MainWindow};
    use slint::ComponentHandle;
    use std::sync::Arc;
    use std::time::Duration;

    let (fb, _ctrl) = Framebuffer::new_mocked();
    let _platform = fb.init_platform().expect("platform init");
    let window = MainWindow::new().expect("MainWindow");
    let backend = Arc::new(ConfigurableAmpBackend::new(AmpSettingsSnapshot::default()));
    let backend_trait: Arc<dyn AmpSettingsBackend> = Arc::<ConfigurableAmpBackend>::clone(&backend);
    let _shell = AppShell::with_amp_settings_backend(window.clone_strong(), backend_trait);

    // Trigger a step on an amp setting key -> invokes send_amp_worker_request.
    window.invoke_setting_step("amp_volume_cap_db".into(), -1);
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert!(
        !backend.applied.lock().unwrap().is_empty(),
        "amp callback should have dispatched command to worker"
    );
}

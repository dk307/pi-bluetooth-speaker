//! Integration tests for `org.speaker.AudioManager1` diagnostics D-Bus methods.

use std::sync::Arc;

use audio_manager::amp_controller::{AmpCommand, AmpController};
use audio_manager::amp_gpio::AmpGpio;
use audio_manager::{AmpState, AudioManagerInterface, MockAmpBackend, StateFile};
use diagnostics::{AmpDiag, HealthStatus};
use speaker_hardware::{AmpDevice, AmpErrorFlags};
use tempfile::tempdir;
use tokio::sync::mpsc;

#[tokio::test]
async fn get_diagnostics_without_device_returns_state_only() {
    let (backend, _ctrl) = MockAmpBackend::new_mocked();
    let dir = tempdir().expect("tempdir");
    let state_file = StateFile::new(dir.path().join("state.json"));
    let state = Arc::new(tokio::sync::Mutex::new(AmpState::default()));
    let iface = AudioManagerInterface::new(state, Arc::new(backend), state_file);

    let json = iface.get_diagnostics().await.expect("get_diagnostics");
    let diag: AmpDiag = serde_json::from_str(&json).expect("parse AmpDiag");
    assert_eq!(diag.health, HealthStatus::Unavailable);
    assert!(diag.power_mode.is_none());
    assert!(iface.clear_faults().await.is_err());
}

#[tokio::test]
async fn get_diagnostics_and_clear_faults_with_mocked_device() {
    let (backend, _ctrl) = MockAmpBackend::new_mocked();
    let (dev, dev_mock) = AmpDevice::new_mocked();
    let dir = tempdir().expect("tempdir");
    let state_file = StateFile::new(dir.path().join("state.json"));
    let state = Arc::new(tokio::sync::Mutex::new(AmpState::default()));
    let iface =
        AudioManagerInterface::new(state, Arc::new(backend), state_file).with_device(Arc::new(dev));

    dev_mock.set_latched_errors(AmpErrorFlags::from_bits(0x40));
    let json = iface.get_diagnostics().await.expect("get_diagnostics");
    let diag: AmpDiag = serde_json::from_str(&json).expect("parse AmpDiag");
    assert_eq!(diag.health, HealthStatus::Warning);
    assert_eq!(diag.latched_faults.len(), 1);

    dev_mock.set_live_errors(AmpErrorFlags::from_bits(0x04));
    let json_err = iface.get_diagnostics().await.expect("get_diagnostics");
    let diag_err: AmpDiag = serde_json::from_str(&json_err).expect("parse AmpDiag");
    assert_eq!(diag_err.health, HealthStatus::Error);
    assert_eq!(diag_err.live_faults.len(), 1);

    iface.clear_faults().await.expect("clear_faults");
    dev_mock.set_live_errors(AmpErrorFlags::NONE);
    let json_ok = iface.get_diagnostics().await.expect("get_diagnostics");
    let diag_ok: AmpDiag = serde_json::from_str(&json_ok).expect("parse AmpDiag");
    assert_eq!(diag_ok.health, HealthStatus::Healthy);
    assert_eq!(diag_ok.latched_faults, Vec::<Box<str>>::new());
}

#[tokio::test]
async fn controller_diag_channel_serializes_diagnostics_and_clear_faults() {
    let dir = tempdir().expect("tempdir");
    let state_file = StateFile::new(dir.path().join("amp-state.json"));
    let (backend, _backend_ctrl) = MockAmpBackend::new_mocked();
    let (gpio, _gpio_mock) = AmpGpio::new_mocked();
    let (device, amp_mock) = AmpDevice::new_mocked();

    let controller = AmpController::new(
        Arc::new(backend),
        Arc::new(device),
        gpio,
        state_file.clone(),
        AmpState::default(),
    );
    let mirror = controller.mirror();
    let diag_tx = controller.diag_sender();
    let (cmd_tx, cmd_rx) = mpsc::channel::<AmpCommand>(8);
    let (shutdown_tx, shutdown_rx) = mpsc::channel::<()>(1);

    let task = tokio::spawn(controller.run(cmd_rx, None, shutdown_rx, false));
    let iface =
        AudioManagerInterface::with_commands(mirror, state_file, cmd_tx).with_diag_channel(diag_tx);

    let diag_ok: AmpDiag =
        serde_json::from_str(&iface.get_diagnostics().await.expect("get_diagnostics"))
            .expect("parse AmpDiag");
    assert_eq!(diag_ok.health, HealthStatus::Healthy);

    amp_mock.set_latched_errors(AmpErrorFlags::from_bits(0x40));
    let diag_warn: AmpDiag =
        serde_json::from_str(&iface.get_diagnostics().await.expect("get_diagnostics"))
            .expect("parse AmpDiag");
    assert_eq!(diag_warn.health, HealthStatus::Warning);

    amp_mock.set_live_errors(AmpErrorFlags::from_bits(0x04));
    let diag_err: AmpDiag =
        serde_json::from_str(&iface.get_diagnostics().await.expect("get_diagnostics"))
            .expect("parse AmpDiag");
    assert_eq!(diag_err.health, HealthStatus::Error);

    iface.clear_faults().await.expect("clear_faults");
    amp_mock.set_live_errors(AmpErrorFlags::NONE);
    let diag_cleared: AmpDiag =
        serde_json::from_str(&iface.get_diagnostics().await.expect("get_diagnostics"))
            .expect("parse AmpDiag");
    assert_eq!(diag_cleared.health, HealthStatus::Healthy);

    amp_mock.set_fault(Some("I2C NACK".into()));
    let diag_io_err: AmpDiag =
        serde_json::from_str(&iface.get_diagnostics().await.expect("get_diagnostics"))
            .expect("parse AmpDiag");
    assert_eq!(diag_io_err.health, HealthStatus::Error);
    assert!(diag_io_err.error.is_some());
    assert_eq!(diag_io_err.limiter_enabled, None);
    assert_eq!(diag_io_err.limiter_threshold_dbfs, None);
    assert_eq!(diag_io_err.limiter_slew, None);
    assert_eq!(diag_io_err.soft_clip, None);
    assert_eq!(diag_io_err.power_mode_profile, None);

    // Verify D-Bus tuning property getters reflect default Everyday tuning.
    assert_eq!(iface.listening_profile().await, "everyday");
    assert_eq!(iface.volume_cap_db().await, 0);
    assert_eq!(iface.power_mode_profile().await, "pmp2");
    assert_eq!(iface.limiter_threshold_dbfs().await, -4);
    assert_eq!(iface.limiter_attack().await, "normal");
    assert_eq!(iface.limiter_release().await, "normal");
    assert!(iface.soft_clip().await);

    // StateFile::load degrades out-of-bounds persisted tuning to AmpTuning::default()
    // while preserving user level_raw and muted so boot availability is maintained.
    let bad_path = dir.path().join("bad-amp-state.json");
    std::fs::write(
        &bad_path,
        r#"{"level_raw":100,"muted":false,"tuning":{"profile":"everyday","volume_cap_db":5,"pm_profile":"Pmp2","limiter_threshold_dbfs":-4,"limiter_attack":"Normal","limiter_release":"Normal","soft_clip":true}}"#,
    )
    .expect("write bad state");
    let loaded = StateFile::new(&bad_path)
        .load()
        .expect("should degrade safely");
    assert_eq!(loaded.level_raw, 100);
    assert!(!loaded.muted);
    assert_eq!(loaded.tuning, audio_manager::AmpTuning::default());

    // Mismatched preset fields also degrade cleanly to AmpTuning::default()
    // without poisoning volume_cap_db to -24 dB on disk.
    let mismatch_path = dir.path().join("mismatch-amp-state.json");
    std::fs::write(
        &mismatch_path,
        r#"{"level_raw":100,"muted":false,"tuning":{"profile":"reference"}}"#,
    )
    .expect("write mismatched state");
    let loaded_mismatch = StateFile::new(&mismatch_path)
        .load()
        .expect("should degrade mismatched preset safely");
    assert_eq!(loaded_mismatch.tuning, audio_manager::AmpTuning::default());

    shutdown_tx.send(()).await.expect("shutdown");
    task.await.expect("controller task");
}

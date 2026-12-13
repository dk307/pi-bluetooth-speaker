//! Integration tests for `org.speaker.AudioManager1` diagnostics D-Bus methods.

use std::sync::Arc;

use audio_manager::{AmpState, AudioManagerInterface, MockAmpBackend, StateFile};
use diagnostics::{AmpDiag, HealthStatus};
use speaker_hardware::{AmpDevice, AmpErrorFlags};
use tempfile::tempdir;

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

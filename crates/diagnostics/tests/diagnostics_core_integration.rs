use std::sync::Arc;

use diagnostics::{
    ActionOutcome, AmpDiag, BtDiag, CORE_SERVICES, DiagnosticsAction, DiagnosticsBackend, DspDiag,
    EncoderDiag, EncoderTelemetry, HealthStatus, LightDiag, LightTelemetry, LiveDiagnosticsBackend,
    MockDiagnosticsBackend, ServiceDiagStatus, SubsystemId, evaluate_system_health, format_uptime,
    friendly_service_state, light_diag_from_reading, parse_loadavg, parse_meminfo,
    parse_uptime_secs, service_display_name,
};
use speaker_bluetooth::BluetoothDevice;
use speaker_common::systemd::ServiceState;
use speaker_dsp::DspDevice;
use speaker_hardware::temp::TempSensor;

struct StubLight(LightDiag);
impl LightTelemetry for StubLight {
    fn read_light(&self) -> LightDiag {
        self.0.clone()
    }
}

struct StubEncoder(EncoderDiag);
impl EncoderTelemetry for StubEncoder {
    fn read_encoder(&self) -> EncoderDiag {
        self.0.clone()
    }

    fn run_led_test(&self) -> ActionOutcome {
        ActionOutcome {
            success: true,
            message: "Stub LED test ok".into(),
        }
    }
}

#[test]
fn subsystem_id_roundtrip_and_titles() {
    for id in SubsystemId::ALL {
        let key = id.key();
        assert_eq!(SubsystemId::from_key(key), Some(id));
        assert_ne!(id.title(), "");
    }
    assert_eq!(SubsystemId::from_key("unknown"), None);
}

#[test]
fn action_key_roundtrip() {
    for action in [
        DiagnosticsAction::ClearAmpFaults,
        DiagnosticsAction::ResetDspClipped,
        DiagnosticsAction::RunEncoderLedTest,
    ] {
        assert_eq!(DiagnosticsAction::from_key(action.key()), Some(action));
    }
    assert_eq!(DiagnosticsAction::from_key("nope"), None);
}

#[test]
fn procfs_parsers_handle_valid_and_invalid_inputs() {
    let meminfo =
        "MemTotal:       946176 kB\nMemFree:        120000 kB\nMemAvailable:   731136 kB\n";
    assert_eq!(parse_meminfo(meminfo), Some((210, 924)));
    assert_eq!(parse_meminfo(""), None);
    assert_eq!(parse_meminfo("MemTotal: bad kB"), None);

    assert_eq!(parse_uptime_secs("3725.42 1200.10"), Some(3725));
    assert_eq!(parse_uptime_secs("-1.0 0.0"), None);
    assert_eq!(parse_uptime_secs("nan 0.0"), None);
    assert_eq!(parse_uptime_secs(""), None);

    assert_eq!(
        parse_loadavg("0.24 0.18 0.12 1/145 901").as_deref(),
        Some("0.24 / 0.18")
    );
    assert_eq!(parse_loadavg("bad 0.18"), None);
    assert_eq!(parse_loadavg("NaN 0.18"), None);
    assert_eq!(parse_loadavg("inf 0.18"), None);
    assert_eq!(parse_loadavg("-0.5 0.18"), None);

    assert_eq!(format_uptime(45), "0m 45s");
    assert_eq!(format_uptime(3725), "1h 2m");
    assert_eq!(format_uptime(90_061), "1d 1h 1m");
}

#[test]
fn system_health_evaluation_reflects_thermal_and_services() {
    let ok_svcs = [ServiceDiagStatus {
        unit: "audio-manager.service".into(),
        state: ServiceState::Active,
    }];
    assert_eq!(
        evaluate_system_health(Some(50.0), &ok_svcs),
        HealthStatus::Healthy
    );
    assert_eq!(
        evaluate_system_health(Some(73.0), &ok_svcs),
        HealthStatus::Warning
    );
    assert_eq!(
        evaluate_system_health(Some(83.0), &ok_svcs),
        HealthStatus::Error
    );

    let inactive_svcs = [ServiceDiagStatus {
        unit: "mpd.service".into(),
        state: ServiceState::Inactive,
    }];
    assert_eq!(
        evaluate_system_health(Some(45.0), &inactive_svcs),
        HealthStatus::Warning
    );

    assert!(!CORE_SERVICES.contains(&"shairport-sync.service"));
    for unit in CORE_SERVICES {
        assert_ne!(service_display_name(unit), unit);
    }
    assert_eq!(friendly_service_state(ServiceState::Active), "Running");
    assert_eq!(friendly_service_state(ServiceState::Inactive), "Stopped");
    assert_eq!(friendly_service_state(ServiceState::Failed), "Failed");
    assert_eq!(
        friendly_service_state(ServiceState::NotFound),
        "Not Installed"
    );

    let failed_svcs = [ServiceDiagStatus {
        unit: "audio-manager.service".into(),
        state: ServiceState::Failed,
    }];
    assert_eq!(
        evaluate_system_health(Some(45.0), &failed_svcs),
        HealthStatus::Error
    );
}

#[test]
fn light_diag_helper_handles_ok_and_err() {
    let ok = light_diag_from_reading(Ok(100.0), 1, "0x23", true, Some(50));
    assert_eq!(ok.health, HealthStatus::Healthy);
    assert_eq!(ok.lux, Some(100.0));
    assert!(ok.foot_candles.is_some());

    let err = light_diag_from_reading(Err("I2C NACK".into()), 1, "0x23", false, None);
    assert_eq!(err.health, HealthStatus::Error);
    assert!(err.error.is_some());

    let nan_err = light_diag_from_reading(Ok(f32::NAN), 1, "0x23", false, None);
    assert_eq!(nan_err.health, HealthStatus::Error);
    assert!(nan_err.lux.is_none());
}

#[test]
fn subsystem_summaries_and_detail_rows_cover_all_variants() {
    let snap = MockDiagnosticsBackend::default_snapshot();
    let summaries = snap.summaries();
    assert_eq!(summaries.len(), 5);
    for s in &summaries {
        assert_eq!(s.health, HealthStatus::Healthy);
        let rows = snap.detail_rows(s.id);
        assert_ne!(rows, []);
    }
    let hw_rows = snap.detail_rows(SubsystemId::Hardware);
    assert!(
        hw_rows
            .iter()
            .any(|r| r.is_header && &*r.label == "Temperature")
    );
    assert!(
        hw_rows
            .iter()
            .any(|r| r.is_header && &*r.label == "Light Sensor")
    );
    assert!(
        hw_rows
            .iter()
            .any(|r| r.is_header && &*r.label == "Rotary Encoder")
    );

    let unavail_amp = AmpDiag::unavailable("bus down");
    assert_eq!(unavail_amp.health, HealthStatus::Unavailable);
    assert_ne!(unavail_amp.detail_rows(), []);

    let unavail_dsp = DspDiag::unavailable(ServiceState::Inactive, "ws closed");
    assert_eq!(unavail_dsp.health, HealthStatus::Unavailable);
    assert_ne!(unavail_dsp.detail_rows(), []);

    let unavail_bt = BtDiag::unavailable("dbus down");
    assert_eq!(unavail_bt.health, HealthStatus::Unavailable);
    assert_ne!(unavail_bt.detail_rows(), []);
}

#[tokio::test]
async fn mock_backend_collects_and_runs_actions() {
    let mock = MockDiagnosticsBackend::new();
    mock.update_snapshot(|s| {
        s.amp.live_faults.push("OverTemp".into());
        s.amp.health = HealthStatus::Error;
        s.dsp.clipped_samples = 42;
        s.dsp.health = HealthStatus::Warning;
    });

    let before = mock.collect_snapshot().await;
    assert_eq!(before.amp.health, HealthStatus::Error);
    assert_eq!(before.dsp.clipped_samples, 42);

    let out1 = mock.run_action(DiagnosticsAction::ClearAmpFaults).await;
    assert!(out1.success);
    let out2 = mock.run_action(DiagnosticsAction::ResetDspClipped).await;
    assert!(out2.success);
    let out3 = mock.run_action(DiagnosticsAction::RunEncoderLedTest).await;
    assert!(out3.success);

    let after = mock.collect_snapshot().await;
    assert_eq!(after.amp.health, HealthStatus::Healthy);
    assert_eq!(after.amp.live_faults, Vec::<Box<str>>::new());
    assert_eq!(after.dsp.clipped_samples, 0);
    assert_eq!(
        mock.recorded_actions(),
        vec![
            DiagnosticsAction::ClearAmpFaults,
            DiagnosticsAction::ResetDspClipped,
            DiagnosticsAction::RunEncoderLedTest,
        ]
    );
}

#[tokio::test]
async fn live_backend_with_mocked_devices_and_adapters() {
    let (dsp, _dsp_ctrl) = DspDevice::new_mocked();
    let (bt, _bt_ctrl) = BluetoothDevice::new_mocked();
    let (temp, _temp_ctrl) = TempSensor::new_mocked();

    let light_adapter = Arc::new(StubLight(light_diag_from_reading(
        Ok(250.0),
        1,
        "0x23",
        true,
        Some(80),
    )));
    let enc_adapter = Arc::new(StubEncoder(EncoderDiag {
        health: HealthStatus::Healthy,
        cw_count: 5,
        ccw_count: 1,
        press_count: 1,
        release_count: 1,
        switch_pressed: false,
        led_color: "Off".into(),
        error: None,
    }));

    let backend =
        LiveDiagnosticsBackend::with_devices(dsp, bt, temp, Some(light_adapter), Some(enc_adapter));
    let snap = backend.collect_snapshot().await;
    assert_eq!(snap.light.lux, Some(250.0));
    assert_eq!(snap.encoder.cw_count, 5);

    let led_outcome = backend
        .run_action(DiagnosticsAction::RunEncoderLedTest)
        .await;
    assert!(led_outcome.success);

    let reset_outcome = backend.run_action(DiagnosticsAction::ResetDspClipped).await;
    assert!(reset_outcome.success || !reset_outcome.message.is_empty());

    let json = serde_json::to_string(&snap).expect("snapshot serializes to JSON");
    let roundtrip: diagnostics::DiagnosticsSnapshot =
        serde_json::from_str(&json).expect("snapshot deserializes");
    assert_eq!(roundtrip.light.lux, Some(250.0));
}

#[tokio::test]
async fn live_backend_covers_warning_error_and_unattached_paths() {
    let (dsp, dsp_ctrl) = DspDevice::new_mocked();
    let (bt, _bt_ctrl) = BluetoothDevice::new_mocked();
    let (temp, temp_ctrl) = TempSensor::new_mocked();

    dsp_ctrl.set_service_state(ServiceState::Active);
    dsp_ctrl.set_clipped_samples(3);
    let sid = speaker_hardware::temp::SensorId::parse("28-00000abc1234").expect("sensor id");
    temp_ctrl.set_temperature(
        sid.clone(),
        speaker_hardware::temp::Temperature::from_celsius(65.0).expect("temp"),
    );

    let backend = LiveDiagnosticsBackend::with_devices(dsp, bt, temp, None, None);
    let snap = backend.collect_snapshot().await;
    assert_eq!(snap.dsp.health, HealthStatus::Warning);
    assert_eq!(snap.temperature.health, HealthStatus::Warning);
    assert_eq!(snap.light.health, HealthStatus::Unavailable);
    assert_eq!(snap.encoder.health, HealthStatus::Unavailable);
    assert!(
        !backend
            .run_action(DiagnosticsAction::RunEncoderLedTest)
            .await
            .success
    );

    dsp_ctrl.set_service_state(ServiceState::Failed);
    temp_ctrl.set_temperature(
        sid,
        speaker_hardware::temp::Temperature::from_celsius(75.0).expect("temp"),
    );
    let snap_err = backend.collect_snapshot().await;
    assert_eq!(snap_err.dsp.health, HealthStatus::Error);
    assert_eq!(snap_err.temperature.health, HealthStatus::Error);

    temp_ctrl.set_io_error("1-wire read failed");
    let snap_io = backend.collect_snapshot().await;
    assert_eq!(snap_io.temperature.health, HealthStatus::Error);
    assert!(snap_io.temperature.error.is_some());
}

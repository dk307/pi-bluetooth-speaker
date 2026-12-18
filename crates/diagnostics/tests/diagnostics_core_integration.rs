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

#[test]
fn light_and_encoder_summaries_cover_all_branches() {
    // LightDiag::to_summary branches
    let light_lux = light_diag_from_reading(Ok(42.5), 1, "0x23", true, Some(75));
    let sum = light_lux.to_summary();
    assert!(sum.summary.contains("42.5 lx"));
    assert!(sum.subtitle.contains("Auto"));
    assert!(sum.subtitle.contains("75%"));

    let light_manual = LightDiag {
        health: HealthStatus::Healthy,
        lux: None,
        foot_candles: None,
        auto_brightness: false,
        backlight_percent: Some(50),
        i2c_bus: 1,
        i2c_address: "0x23".into(),
        error: None,
    };
    let sum_manual = light_manual.to_summary();
    assert_eq!(sum_manual.summary.as_ref(), "Manual Mode");
    assert!(sum_manual.subtitle.contains("Manual"));
    assert!(!light_manual.detail_rows().is_empty(), "expected rows");

    let light_manual_no_bl = LightDiag {
        backlight_percent: None,
        ..light_manual.clone()
    };
    assert!(light_manual_no_bl.to_summary().subtitle.contains("I2C 1"));

    let light_err = LightDiag {
        health: HealthStatus::Error,
        lux: None,
        foot_candles: None,
        auto_brightness: true,
        backlight_percent: None,
        i2c_bus: 1,
        i2c_address: "0x23".into(),
        error: Some("I2C NACK".into()),
    };
    let sum_err = light_err.to_summary();
    assert_eq!(sum_err.summary.as_ref(), "I2C NACK");
    assert_eq!(sum_err.subtitle.as_ref(), "Auto Brightness");
    assert!(
        light_err
            .detail_rows()
            .iter()
            .any(|r| r.label.as_ref() == "Error")
    );

    let light_offline = LightDiag {
        error: None,
        ..light_err
    };
    assert_eq!(light_offline.to_summary().summary.as_ref(), "Offline");

    // EncoderDiag::to_summary branches
    let enc_ok = EncoderDiag {
        health: HealthStatus::Healthy,
        cw_count: 10,
        ccw_count: 3,
        press_count: 2,
        release_count: 2,
        switch_pressed: true,
        led_color: "Cyan".into(),
        error: None,
    };
    let enc_sum = enc_ok.to_summary();
    assert!(enc_sum.summary.contains("CW 10"));
    assert!(enc_sum.subtitle.contains("Down"));
    assert!(!enc_ok.detail_rows().is_empty(), "expected rows");

    let enc_err = EncoderDiag {
        health: HealthStatus::Error,
        switch_pressed: false,
        error: Some("GPIO fault".into()),
        ..enc_ok
    };
    assert_eq!(enc_err.to_summary().summary.as_ref(), "GPIO fault");
    assert!(enc_err.to_summary().subtitle.contains("Up"));
    assert!(
        enc_err
            .detail_rows()
            .iter()
            .any(|r| r.label.as_ref() == "Error")
    );
}

#[test]
fn temp_system_and_subsystem_error_summaries() {
    // TempDiag::to_summary & detail_rows branches
    let temp_empty = diagnostics::TempDiag {
        health: HealthStatus::Unavailable,
        sensors: Vec::new(),
        error: None,
    };
    assert_eq!(
        temp_empty.to_summary().summary.as_ref(),
        "No sensors detected"
    );
    assert!(
        temp_empty
            .detail_rows()
            .iter()
            .any(|r| r.label.as_ref() == "Temperature Sensors")
    );

    let temp_err = diagnostics::TempDiag {
        health: HealthStatus::Error,
        sensors: Vec::new(),
        error: Some("bus down".into()),
    };
    assert_eq!(temp_err.to_summary().summary.as_ref(), "bus down");
    assert!(
        temp_err
            .detail_rows()
            .iter()
            .any(|r| r.label.as_ref() == "Error")
    );

    // SystemDiag::to_summary branches
    let sys_err = diagnostics::SystemDiag {
        health: HealthStatus::Unavailable,
        cpu_temp_c: None,
        mem_used_mib: None,
        mem_total_mib: None,
        uptime_secs: None,
        load_avg: None,
        services: Vec::new(),
    };
    assert_eq!(sys_err.to_summary().summary.as_ref(), "CPU — · RAM —");

    // AmpDiag, DspDiag, BtDiag error branches
    let amp_err = AmpDiag::unavailable("amp offline");
    assert_eq!(amp_err.to_summary().summary.as_ref(), "amp offline");
    assert!(
        amp_err
            .detail_rows()
            .iter()
            .any(|r| r.label.as_ref() == "Error")
    );

    let dsp_err = diagnostics::DspDiag {
        health: HealthStatus::Error,
        service: ServiceState::Failed,
        processing_state: "Inactive".into(),
        version: None,
        config_title: None,
        capture_rate_hz: None,
        processing_load_pct: 0.0,
        buffer_fill_pct: 0.0,
        clipped_samples: 0,
        capture_peak_dbfs: None,
        playback_peak_dbfs: None,
        error: Some("dsp down".into()),
    };
    assert_eq!(dsp_err.to_summary().summary.as_ref(), "dsp down");

    let bt_err = diagnostics::BtDiag {
        health: HealthStatus::Error,
        operational: false,
        adapter_name: None,
        adapter_address: None,
        discoverable: false,
        pairable: false,
        paired_count: 0,
        connected_count: 0,
        connected_device: None,
        active_codec: None,
        playback_status: None,
        bluetooth_service: ServiceState::Inactive,
        bluealsa_service: ServiceState::Inactive,
        bt_manager_service: ServiceState::Inactive,
        error: Some("bt down".into()),
    };
    assert_eq!(bt_err.to_summary().summary.as_ref(), "bt down");
}

struct MockAmpDbus {
    diag_payload: Arc<std::sync::Mutex<Result<String, String>>>,
    fail_clear: Arc<std::sync::atomic::AtomicBool>,
}

#[zbus::interface(name = "org.speaker.AudioManager1")]
impl MockAmpDbus {
    fn get_diagnostics(&self) -> zbus::fdo::Result<String> {
        match &*self.diag_payload.lock().unwrap() {
            Ok(json) => Ok(json.clone()),
            Err(msg) => Err(zbus::fdo::Error::Failed(msg.clone())),
        }
    }

    fn clear_faults(&self) -> zbus::fdo::Result<()> {
        if self.fail_clear.load(std::sync::atomic::Ordering::SeqCst) {
            Err(zbus::fdo::Error::Failed("clear failed".to_owned()))
        } else {
            Ok(())
        }
    }
}

#[tokio::test]
async fn live_backend_amp_dbus_proxy_and_error_paths() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut daemon = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("dbus-daemon required");
    let mut addr = String::new();
    BufReader::new(daemon.stdout.take().unwrap())
        .read_line(&mut addr)
        .unwrap();
    let addr = addr.trim().to_owned();

    let diag_payload = Arc::new(std::sync::Mutex::new(Ok(serde_json::to_string(
        &AmpDiag::unavailable("mock-ok"),
    )
    .unwrap())));
    let fail_clear = Arc::new(AtomicBool::new(false));

    let _server = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .name("org.speaker.AudioManager")
        .unwrap()
        .serve_at(
            "/org/speaker/amp",
            MockAmpDbus {
                diag_payload: Arc::clone(&diag_payload),
                fail_clear: Arc::clone(&fail_clear),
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

    let (dsp, _dsp_ctrl) = DspDevice::new_mocked();
    let (bt, _bt_ctrl) = BluetoothDevice::new_mocked();
    let (temp, _temp_ctrl) = TempSensor::new_mocked();

    let backend = LiveDiagnosticsBackend::with_devices(dsp, bt, temp, None, None)
        .with_amp_connection(&client)
        .await
        .unwrap();

    // Valid JSON + successful ClearAmpFaults
    let snap = backend.collect_snapshot().await;
    assert_eq!(snap.amp.error.as_deref(), Some("mock-ok"));
    assert!(
        backend
            .run_action(DiagnosticsAction::ClearAmpFaults)
            .await
            .success
    );

    // Invalid JSON from amp
    *diag_payload.lock().unwrap() = Ok("not-json".to_owned());
    let snap_bad_json = backend.collect_snapshot().await;
    assert!(
        snap_bad_json
            .amp
            .error
            .as_deref()
            .unwrap_or("")
            .contains("Invalid amp JSON")
    );

    // D-Bus error on ClearAmpFaults
    fail_clear.store(true, Ordering::SeqCst);
    let clear_err = backend.run_action(DiagnosticsAction::ClearAmpFaults).await;
    assert!(!clear_err.success);
    assert!(clear_err.message.contains("Clear faults failed"));

    // DSP reset clipped error path
    let offline_dsp = DspDevice::with_host_and_port(
        speaker_dsp::DspHost::new("127.0.0.1").unwrap(),
        speaker_dsp::DspPort::new(1).unwrap(),
    );
    let (bt2, _) = BluetoothDevice::new_mocked();
    let (temp2, _) = TempSensor::new_mocked();
    let offline_backend = LiveDiagnosticsBackend::with_devices(offline_dsp, bt2, temp2, None, None);
    let reset_err = offline_backend
        .run_action(DiagnosticsAction::ResetDspClipped)
        .await;
    assert!(!reset_err.success);
    assert!(reset_err.message.contains("Reset clipped failed"));

    let _ = daemon.kill();
    let _ = daemon.wait();
}

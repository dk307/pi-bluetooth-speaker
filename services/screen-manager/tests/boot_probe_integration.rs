//! Integration tests for the concurrent boot self-check probe orchestration.
#![cfg(feature = "ui")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use screen_manager::ui::boot::{
    BootCheckId, BootCheckStatus, BootCheckUpdate, BootProbe, ProbeFn, probe_amp_with,
    probe_audio_manager_with, probe_bluetooth_with, probe_display, probe_dsp_with,
    probe_sensors_with,
};
use speaker_bluetooth::BluetoothDevice;
use speaker_dsp::DspDevice;
use speaker_hardware::{AmpDevice, LightSensor, SensorId, TempSensor, Temperature};

fn collect(probes: [ProbeFn; BootCheckId::ALL.len()]) -> Vec<BootCheckUpdate> {
    let mut updates = Vec::new();
    BootProbe::from_probes(probes)
        .with_poll_config(Duration::from_millis(2), Duration::from_millis(100))
        .run(&mut |update| updates.push(update));
    updates
}

#[test]
fn check_id_labels_and_probe_debug_are_stable() {
    assert_eq!(BootCheckId::Display.label(), "Display");
    assert_eq!(BootCheckId::Amp.label(), "I2S Amplifier");
    assert_eq!(BootCheckId::Dsp.label(), "CamillaDSP");
    assert_eq!(BootCheckId::AudioManager.label(), "Audio Manager");
    assert_eq!(BootCheckId::Bluetooth.label(), "Bluetooth Stack");
    assert_eq!(BootCheckId::Sensors.label(), "Sensors & Bus");

    let probe = BootProbe::from_probes(std::array::from_fn(|_| {
        let probe: ProbeFn = Box::new(|| Ok("ok".into()));
        probe
    }));
    let debug = format!("{probe:?}");
    assert!(debug.contains("BootProbe"), "Debug output: {debug}");
    assert!(debug.contains("probe_count"), "Debug output: {debug}");
}

#[test]
fn real_probe_bodies_run_hermetically_against_mocked_devices() {
    let (amp, _amp_ctrl) = AmpDevice::new_mocked();
    let amp_detail = probe_amp_with(&amp).expect("mocked amp reports no live faults");
    assert!(amp_detail.contains("mode:"), "amp detail: {amp_detail}");

    let (dsp, _dsp_ctrl) = DspDevice::new_mocked();
    let dsp_detail = probe_dsp_with(&dsp).expect("mocked dsp operational");
    assert!(dsp_detail.contains("load:"), "dsp detail: {dsp_detail}");

    let (bt, _bt_ctrl) = BluetoothDevice::new_mocked();
    let bt_detail = probe_bluetooth_with(&bt).expect("mocked adapter operational");
    assert!(bt_detail.contains("connected"), "bt detail: {bt_detail}");

    let (temp, temp_ctrl) = TempSensor::new_mocked();
    temp_ctrl.set_temperature(
        SensorId::parse("28-00000feedbee").expect("valid 1-wire id"),
        Temperature::from_celsius(25.0).expect("valid temperature"),
    );
    let (light, _light_ctrl) = LightSensor::new_mocked();
    let sensor_detail = probe_sensors_with(&temp, &light).expect("mocked sensors");
    assert!(
        sensor_detail.contains("°C"),
        "sensor detail: {sensor_detail}"
    );

    assert_eq!(
        &*probe_audio_manager_with(|| Ok(true)).expect("owned audio manager"),
        "D-Bus ready"
    );
    assert!(
        probe_audio_manager_with(|| Ok(false))
            .expect_err("unowned must fail")
            .contains("not yet registered")
    );
    assert!(
        probe_audio_manager_with(|| Err("dbus down".into()))
            .expect_err("dbus error propagates")
            .contains("dbus down")
    );
}

#[test]
fn probe_display_reports_active_dsi_panel() {
    assert_eq!(&*probe_display(), "DSI 800x480 (Active)");
}

#[test]
fn run_tracks_concurrent_completion_and_monotone_progress() {
    let probes = BootCheckId::ALL.map(|_| {
        let probe: ProbeFn = Box::new(|| Ok("ok detail".into()));
        probe
    });
    let updates = collect(probes);

    assert_eq!(updates[0].status, BootCheckStatus::Running);
    assert!((updates[0].progress - 0.0).abs() < f32::EPSILON);

    let passed: Vec<_> = updates
        .iter()
        .filter(|u| u.status == BootCheckStatus::Passed)
        .collect();
    assert_eq!(passed.len(), BootCheckId::ALL.len());

    let last = passed.last().expect("at least one passed update");
    assert!((last.progress - 1.0).abs() < f32::EPSILON);
    for pair in passed.windows(2) {
        assert!(pair[1].progress >= pair[0].progress);
    }
}

#[test]
fn run_retries_pending_service_until_ready() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut probes: [ProbeFn; BootCheckId::ALL.len()] =
        std::array::from_fn(|_| Box::new(|| Ok("ready".into())) as ProbeFn);

    let attempts_dsp = Arc::clone(&attempts);
    probes[BootCheckId::Dsp as usize] = Box::new(move || {
        if attempts_dsp.fetch_add(1, Ordering::Relaxed) < 2 {
            Err("connection refused".into())
        } else {
            Ok("v3.0 ready".into())
        }
    });

    let mut updates = Vec::new();
    BootProbe::from_probes(probes)
        .with_poll_config(Duration::from_millis(5), Duration::from_millis(500))
        .run(&mut |update| updates.push(update));

    assert!(attempts.load(Ordering::Relaxed) >= 3);
    assert!(
        updates
            .iter()
            .any(|u| u.id == BootCheckId::Dsp && u.status == BootCheckStatus::Passed)
    );
}

#[test]
fn run_maps_probe_errors_to_failed_rows_on_timeout() {
    let probes: [ProbeFn; BootCheckId::ALL.len()] =
        std::array::from_fn(|_| Box::new(|| Err("boom: sensor vanished".into())) as ProbeFn);
    let mut updates = Vec::new();
    BootProbe::from_probes(probes)
        .with_poll_config(Duration::from_millis(5), Duration::from_millis(30))
        .run(&mut |update| updates.push(update));

    let failed: Vec<_> = updates
        .iter()
        .filter(|u| u.status == BootCheckStatus::Failed)
        .collect();
    assert_eq!(failed.len(), BootCheckId::ALL.len());
    for u in failed {
        assert!(u.text.ends_with(": boom: sensor vanished"));
    }
}

#[test]
fn run_cancellable_stops_early_when_cancelled() {
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancel);
    let probes: [ProbeFn; BootCheckId::ALL.len()] = std::array::from_fn(|idx| {
        if idx == 0 {
            let trig = Arc::clone(&cancel_trigger);
            Box::new(move || {
                trig.store(true, Ordering::Relaxed);
                Ok("ok".into())
            }) as ProbeFn
        } else {
            Box::new(|| Err("still starting".into())) as ProbeFn
        }
    });

    let mut updates = Vec::new();
    BootProbe::from_probes(probes)
        .with_poll_config(Duration::from_millis(20), Duration::from_secs(5))
        .run_cancellable(&cancel, &mut |update| updates.push(update));

    // Cancelled well before the 5s timeout, without waiting for remaining probes.
    assert!(updates.len() < 10);
}

#[test]
fn check_ids_map_to_dense_row_indexes() {
    for (index, id) in BootCheckId::ALL.iter().enumerate() {
        assert_eq!(*id as usize, index);
    }
    assert_eq!(BootCheckId::Display as usize, 0);
    assert_eq!(BootCheckId::Sensors as usize, 5);
}

#[test]
fn run_cancellable_reaps_panicked_worker_on_timeout_tick() {
    let probes: [ProbeFn; BootCheckId::ALL.len()] = std::array::from_fn(|idx| {
        if idx == 1 {
            Box::new(|| -> Result<Box<str>, Box<str>> { panic!("boom inside probe") }) as ProbeFn
        } else {
            Box::new(|| Err("pending".into())) as ProbeFn
        }
    });

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        BootProbe::from_probes(probes)
            .with_poll_config(Duration::from_millis(5), Duration::from_secs(5))
            .run(&mut |_| {});
    }));
    assert!(
        res.is_err(),
        "panicked probe must unwind via M-PANIC-ON-BUG"
    );
}

#[test]
fn probe_dsp_accepts_inactive_and_paused_but_waits_for_service_starting_and_stalled() {
    use speaker_common::systemd::ServiceState;
    use speaker_dsp::ProcessingState;

    let (dsp, ctrl) = DspDevice::new_mocked();

    // Idle (Inactive) and Paused with an active service are healthy boot states.
    for state in [
        ProcessingState::Running,
        ProcessingState::Paused,
        ProcessingState::Inactive,
    ] {
        ctrl.set_service_state(ServiceState::Active);
        ctrl.set_state(state);
        probe_dsp_with(&dsp).expect("active service with healthy state must pass");
    }

    // Prior clipped samples must not block boot readiness.
    ctrl.set_clipped_samples(5);
    probe_dsp_with(&dsp).expect("prior clipped samples must not block boot readiness");

    // Starting, Stalled, or Unknown engine states must keep waiting.
    for state in [
        ProcessingState::Starting,
        ProcessingState::Stalled,
        ProcessingState::Unknown("Init".into()),
    ] {
        ctrl.set_state(state);
        let err = probe_dsp_with(&dsp).expect_err("must wait on non-settled DSP state");
        assert!(err.contains("state:"), "unexpected error: {err}");
    }

    // Inactive/Starting systemd service must keep waiting even if state is Running.
    ctrl.set_state(ProcessingState::Running);
    ctrl.set_service_state(ServiceState::Inactive);
    let err = probe_dsp_with(&dsp).expect_err("must wait when camilladsp service is inactive");
    assert!(err.contains("service:"), "unexpected error: {err}");
}

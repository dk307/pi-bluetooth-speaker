//! Integration tests for `audio_manager::rate_watch` dynamic sample-rate switching.

use std::cell::RefCell;
use std::collections::HashMap;

use audio_manager::rate_watch::{
    DspRouteRequest, LoopbackPollOutcome, LoopbackState, LoopbackWaitOutcome, RateWatchController,
    apply_loopback_state, apply_route_request, build_reconfigured_config_json,
    build_reconfigured_config_json_for, chunksize_for_rate, loopback_state_from_values,
    poll_loopback_step, reconcile_route_with_engine, reconcile_with_engine, run_with_rx,
};
use camilladsp_schema::config::{CaptureDevice, Configuration};
use speaker_common::diag::ScopedTempDir;
use speaker_dsp::{DspConfigInfo, DspDevice, ProcessingState};

const SAMPLE_CONFIG_YAML: &str = "\
devices:
  samplerate: 48000
  chunksize: 1024
  queuelimit: 4
  enable_rate_adjust: true
  stop_on_rate_change: true
  silence_threshold: -60
  silence_timeout_s: 3.0
  capture:
    type: Alsa
    channels: 2
    device: \"hw:Loopback,1,0\"
    format: S32_LE
    stop_on_inactive: true
  playback:
    type: Alsa
    channels: 2
    device: \"hw:sndrpihifiberry,0\"
    format: S32_LE

filters:
  sub_hpf:
    type: Biquad
    parameters:
      type: Highpass
      freq: 45
      q: 0.707

pipeline:
  - type: Filter
    channels: [0]
    names:
      - sub_hpf
";

#[test]
fn chunksize_scales_with_sample_rate_family() {
    assert_eq!(chunksize_for_rate(44_100), 1024);
    assert_eq!(chunksize_for_rate(48_000), 1024);
    assert_eq!(chunksize_for_rate(88_200), 2048);
    assert_eq!(chunksize_for_rate(96_000), 2048);
    assert_eq!(chunksize_for_rate(176_400), 4096);
    assert_eq!(chunksize_for_rate(192_000), 4096);
}

#[test]
fn reconfigured_config_validates_schema_and_preserves_filters() {
    let json = build_reconfigured_config_json(SAMPLE_CONFIG_YAML, 96_000, 2048).unwrap();
    let cfg: Configuration = serde_json::from_str(&json).unwrap();
    assert_eq!(cfg.devices.samplerate.get(), 96_000);
    assert_eq!(cfg.devices.chunksize.get(), 2048);
    assert!(cfg.filters.as_ref().unwrap().contains_key("sub_hpf"));
    assert_eq!(cfg.pipeline.as_ref().unwrap().len(), 1);

    // Rejects legacy CamillaDSP 4.1.3 key (`silence_timeout` instead of `silence_timeout_s`)
    let legacy_yaml = SAMPLE_CONFIG_YAML.replace("silence_timeout_s", "silence_timeout");
    assert!(build_reconfigured_config_json(&legacy_yaml, 48_000, 1024).is_err());

    // Rejects zero sample rate or chunksize
    assert!(build_reconfigured_config_json(SAMPLE_CONFIG_YAML, 0, 1024).is_err());
    assert!(build_reconfigured_config_json(SAMPLE_CONFIG_YAML, 48_000, 0).is_err());
}

#[tokio::test]
async fn rate_watch_controller_applies_switches_and_retries_on_fault() {
    let tmp = ScopedTempDir::new("rate_watch_test");
    let cfg_path = tmp.path().join("crossover.yml");
    std::fs::write(&cfg_path, SAMPLE_CONFIG_YAML).unwrap();

    let (dsp, mock) = DspDevice::new_mocked();
    let mut ctrl = RateWatchController::new();

    // Inactive state does not push config
    assert!(
        !apply_loopback_state(
            &mut ctrl,
            &dsp,
            &cfg_path,
            LoopbackState {
                active: false,
                rate_hz: 48_000
            }
        )
        .await
    );
    assert!(mock.last_set_config_json().is_none());

    // Fault during SetConfigJson must NOT mark rate as applied (retries next tick)
    mock.inject_fault("ws down");
    assert!(
        !apply_loopback_state(
            &mut ctrl,
            &dsp,
            &cfg_path,
            LoopbackState {
                active: true,
                rate_hz: 44_100
            }
        )
        .await
    );
    assert_eq!(ctrl.applied_rate(), None);

    // Clear fault -> applies 44100 Hz while preserving filters
    mock.clear_fault();
    assert!(
        apply_loopback_state(
            &mut ctrl,
            &dsp,
            &cfg_path,
            LoopbackState {
                active: true,
                rate_hz: 44_100
            }
        )
        .await
    );
    assert_eq!(ctrl.applied_rate(), Some(44_100));
    let pushed: Configuration =
        serde_json::from_str(&mock.last_set_config_json().unwrap()).unwrap();
    assert_eq!(pushed.devices.samplerate.get(), 44_100);
    assert_eq!(pushed.devices.chunksize.get(), 1024);
    assert!(pushed.filters.as_ref().unwrap().contains_key("sub_hpf"));

    // Same rate while active is a no-op
    assert!(
        !apply_loopback_state(
            &mut ctrl,
            &dsp,
            &cfg_path,
            LoopbackState {
                active: true,
                rate_hz: 44_100
            }
        )
        .await
    );

    // Rate change to 192000 Hz pushes new config with chunksize 4096
    assert!(
        apply_loopback_state(
            &mut ctrl,
            &dsp,
            &cfg_path,
            LoopbackState {
                active: true,
                rate_hz: 192_000
            }
        )
        .await
    );
    assert_eq!(ctrl.applied_rate(), Some(192_000));
    let pushed_192: Configuration =
        serde_json::from_str(&mock.last_set_config_json().unwrap()).unwrap();
    assert_eq!(pushed_192.devices.samplerate.get(), 192_000);
    assert_eq!(pushed_192.devices.chunksize.get(), 4096);

    // Stop clears applied_rate so next start at same rate re-applies cleanly
    assert!(
        !apply_loopback_state(
            &mut ctrl,
            &dsp,
            &cfg_path,
            LoopbackState {
                active: false,
                rate_hz: 192_000
            }
        )
        .await
    );
    assert_eq!(ctrl.applied_rate(), None);
    assert!(
        apply_loopback_state(
            &mut ctrl,
            &dsp,
            &cfg_path,
            LoopbackState {
                active: true,
                rate_hz: 192_000
            }
        )
        .await
    );
    assert_eq!(ctrl.applied_rate(), Some(192_000));

    // Missing config file or invalid YAML returns false without marking applied
    let missing = tmp.path().join("missing.yml");
    let mut ctrl2 = RateWatchController::new();
    assert!(
        !apply_loopback_state(
            &mut ctrl2,
            &dsp,
            &missing,
            LoopbackState {
                active: true,
                rate_hz: 48_000
            }
        )
        .await
    );
    let bad_path = tmp.path().join("bad.yml");
    std::fs::write(&bad_path, "not: valid: camilladsp").unwrap();
    assert!(
        !apply_loopback_state(
            &mut ctrl2,
            &dsp,
            &bad_path,
            LoopbackState {
                active: true,
                rate_hz: 48_000
            }
        )
        .await
    );
}

#[tokio::test]
async fn run_with_rx_reapplies_when_engine_inactive_and_exits_on_close() {
    let tmp = ScopedTempDir::new("rate_watch_rx");
    let cfg_path = tmp.path().join("crossover.yml");
    std::fs::write(&cfg_path, SAMPLE_CONFIG_YAML).unwrap();

    let (dsp, mock) = DspDevice::new_mocked();
    let (tx, rx) = tokio::sync::mpsc::channel(8);

    let cfg_clone = cfg_path.clone();
    let dsp_clone = dsp.clone();
    let handle = tokio::spawn(async move {
        run_with_rx(dsp_clone, &cfg_clone, rx).await;
    });

    // Initial active @ 48000 Hz
    tx.send((
        LoopbackState {
            active: true,
            rate_hz: 48_000,
        },
        false,
    ))
    .await
    .unwrap();

    let first = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if let Some(cfg) = mock.last_set_config_json() {
                return cfg;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for initial config push");

    // Mutate the config file so a re-push produces a distinct JSON payload.
    std::fs::write(&cfg_path, SAMPLE_CONFIG_YAML.replace("-60", "-50")).unwrap();

    // Simulate engine going Inactive (fast close/reopen at same rate) with from_event=true
    mock.set_state(ProcessingState::Inactive);
    tx.send((
        LoopbackState {
            active: true,
            rate_hz: 48_000,
        },
        true,
    ))
    .await
    .unwrap();

    let second = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if let Some(cfg) = mock.last_set_config_json()
                && cfg != first
            {
                return cfg;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for re-push after Inactive");
    assert_ne!(first, second, "Inactive engine must trigger a re-push");

    // Close channel -> task exits cleanly
    drop(tx);
    handle.await.unwrap();
}

#[tokio::test]
async fn reconcile_with_engine_recovers_after_dsp_restart() {
    let tmp = ScopedTempDir::new("rate_watch_reconcile");
    let cfg_path = tmp.path().join("crossover.yml");
    std::fs::write(&cfg_path, SAMPLE_CONFIG_YAML).unwrap();

    let (dsp, mock) = DspDevice::new_mocked();
    let mut ctrl = RateWatchController::new();
    let state_44k = LoopbackState {
        active: true,
        rate_hz: 44_100,
    };

    // Initial configure at 44100 Hz
    assert!(apply_loopback_state(&mut ctrl, &dsp, &cfg_path, state_44k).await);
    mock.set_config(Some(DspConfigInfo {
        samplerate: Some(44_100),
        ..DspConfigInfo::default()
    }));

    // Matching live rate is a no-op
    assert!(!reconcile_with_engine(&mut ctrl, &dsp, &cfg_path, state_44k).await);

    // Missing GetConfigJson telemetry while Running must NOT trigger a re-push
    mock.set_config(None);
    assert!(!reconcile_with_engine(&mut ctrl, &dsp, &cfg_path, state_44k).await);

    // Simulate camilladsp.service restart reverting to static 48000 Hz config
    mock.set_config(Some(DspConfigInfo {
        samplerate: Some(48_000),
        ..DspConfigInfo::default()
    }));
    assert!(reconcile_with_engine(&mut ctrl, &dsp, &cfg_path, state_44k).await);
    let pushed: Configuration =
        serde_json::from_str(&mock.last_set_config_json().unwrap()).unwrap();
    assert_eq!(pushed.devices.samplerate.get(), 44_100);
}

#[tokio::test]
async fn route_request_switches_capture_device_and_skips_starting_reconcile() {
    let tmp = ScopedTempDir::new("rate_watch_multi");
    let cfg_path = tmp.path().join("crossover.yml");
    std::fs::write(&cfg_path, SAMPLE_CONFIG_YAML).unwrap();

    // Non-ALSA capture device rejected cleanly when capture_device override is passed
    let pipewire_yaml = SAMPLE_CONFIG_YAML.replace(
        "type: Alsa\n    channels: 2\n    device: \"hw:Loopback,1,0\"",
        "type: PipeWire\n    channels: 2",
    );
    assert!(
        build_reconfigured_config_json_for(&pipewire_yaml, Some("hw:Loopback,1,1"), 48_000, 1024)
            .is_err()
    );

    let (dsp, mock) = DspDevice::new_mocked();
    let mut ctrl = RateWatchController::new();
    let req_rmpd = DspRouteRequest {
        capture_device: Box::from("hw:Loopback,1,1"),
        rate_hz: 96_000,
        streaming: true,
        force_apply: false,
    };

    assert!(apply_route_request(&mut ctrl, &dsp, &cfg_path, &req_rmpd, false).await);
    assert_eq!(ctrl.applied_device(), Some("hw:Loopback,1,1"));
    assert_eq!(ctrl.applied_rate(), Some(96_000));

    let pushed: Configuration =
        serde_json::from_str(&mock.last_set_config_json().unwrap()).unwrap();
    match pushed.devices.capture {
        CaptureDevice::Alsa { device, .. } => assert_eq!(device, "hw:Loopback,1,1"),
        other => panic!("expected ALSA capture device, got {other:?}"),
    }

    // While CamillaDSP is Starting, reconcile must NOT treat stale config as divergence
    mock.set_state(ProcessingState::Starting);
    mock.set_config(Some(DspConfigInfo {
        capture_device: Some("hw:Loopback,1,0".into()),
        samplerate: Some(48_000),
        ..DspConfigInfo::default()
    }));
    assert!(!reconcile_route_with_engine(&mut ctrl, &dsp, &cfg_path, &req_rmpd).await);

    // Once Running, capture_device mismatch triggers immediate re-push
    mock.set_state(ProcessingState::Running);
    assert!(reconcile_route_with_engine(&mut ctrl, &dsp, &cfg_path, &req_rmpd).await);

    // force_apply on an idle target detaches CamillaDSP and invalidates applied cache
    let req_detach = DspRouteRequest {
        capture_device: Box::from("hw:Loopback,1,0"),
        rate_hz: 48_000,
        streaming: false,
        force_apply: true,
    };
    assert!(apply_route_request(&mut ctrl, &dsp, &cfg_path, &req_detach, false).await);
    assert_eq!(ctrl.applied_device(), None);
    assert_eq!(ctrl.applied_rate(), None);

    // Reconcile ignores non-streaming and zero-rate requests
    assert!(!reconcile_route_with_engine(&mut ctrl, &dsp, &cfg_path, &req_detach).await);
    let req_zero = DspRouteRequest {
        capture_device: Box::from("hw:Loopback,1,1"),
        rate_hz: 0,
        streaming: true,
        force_apply: false,
    };
    assert!(!reconcile_route_with_engine(&mut ctrl, &dsp, &cfg_path, &req_zero).await);

    // Reconcile skips cleanly when DSP status read fails
    assert!(apply_route_request(&mut ctrl, &dsp, &cfg_path, &req_rmpd, false).await);
    mock.inject_fault("dsp offline");
    assert!(!reconcile_route_with_engine(&mut ctrl, &dsp, &cfg_path, &req_rmpd).await);
    mock.clear_fault();

    // Missing config file and invalid YAML hit both initial warn and repeat debug branches
    let missing_path = tmp.path().join("does-not-exist.yml");
    let mut err_ctrl = RateWatchController::new();
    assert!(!apply_route_request(&mut err_ctrl, &dsp, &missing_path, &req_rmpd, false).await);
    assert!(!apply_route_request(&mut err_ctrl, &dsp, &missing_path, &req_rmpd, false).await);

    let bad_yaml_path = tmp.path().join("bad.yml");
    std::fs::write(&bad_yaml_path, "not: [valid: camilladsp").unwrap();
    let mut bad_ctrl = RateWatchController::new();
    assert!(!apply_route_request(&mut bad_ctrl, &dsp, &bad_yaml_path, &req_rmpd, false).await);
    assert!(!apply_route_request(&mut bad_ctrl, &dsp, &bad_yaml_path, &req_rmpd, false).await);
}

type ScriptedReads = std::rc::Rc<RefCell<HashMap<u32, Option<LoopbackState>>>>;
type SentStates = std::rc::Rc<RefCell<Vec<(u32, LoopbackState, bool)>>>;

fn scripted_reads(initial: &[(u32, LoopbackState)]) -> ScriptedReads {
    std::rc::Rc::new(RefCell::new(
        initial
            .iter()
            .map(|(sub, state)| (*sub, Some(*state)))
            .collect(),
    ))
}

#[test]
fn poll_loopback_step_sends_initial_and_changed_states_only() {
    let state0 = LoopbackState {
        active: true,
        rate_hz: 44_100,
    };
    let state1 = LoopbackState {
        active: false,
        rate_hz: 48_000,
    };
    let reads = scripted_reads(&[(0, state0), (1, state1)]);
    let sent: SentStates = std::rc::Rc::new(RefCell::new(Vec::new()));
    let mut prev: HashMap<u32, LoopbackState> = HashMap::new();
    let reads_by_sub = std::rc::Rc::clone(&reads);
    let mut read_state = move |sub: u32| reads_by_sub.borrow().get(&sub).copied().flatten();
    let sent_by_send = std::rc::Rc::clone(&sent);
    let mut send = move |sub: u32, state: LoopbackState, from_event: bool| {
        sent_by_send.borrow_mut().push((sub, state, from_event));
        true
    };
    let mut wait = || LoopbackWaitOutcome::Timeout;

    // First poll: both subdevices are new, so both are forwarded.
    let outcome = poll_loopback_step(
        &[0, 1],
        &mut prev,
        false,
        &mut read_state,
        &mut send,
        &mut wait,
    );
    assert_eq!(outcome, LoopbackPollOutcome::Continue(false));
    assert_eq!(
        sent.borrow().as_slice(),
        &[(0, state0, false), (1, state1, false)]
    );
    assert_eq!(prev.get(&0), Some(&state0));
    assert_eq!(prev.get(&1), Some(&state1));

    // Unchanged states are not resent on a timeout poll.
    sent.borrow_mut().clear();
    let outcome = poll_loopback_step(
        &[0, 1],
        &mut prev,
        false,
        &mut read_state,
        &mut send,
        &mut wait,
    );
    assert_eq!(outcome, LoopbackPollOutcome::Continue(false));
    assert!(sent.borrow().is_empty());

    // Only the changed subdevice is resent.
    let changed0 = LoopbackState {
        active: true,
        rate_hz: 48_000,
    };
    reads.borrow_mut().insert(0, Some(changed0));
    let outcome = poll_loopback_step(
        &[0, 1],
        &mut prev,
        false,
        &mut read_state,
        &mut send,
        &mut wait,
    );
    assert_eq!(outcome, LoopbackPollOutcome::Continue(false));
    assert_eq!(sent.borrow().as_slice(), &[(0, changed0, false)]);
    assert_eq!(prev.get(&0), Some(&changed0));
}

#[test]
fn poll_loopback_step_forces_resend_on_event_and_skips_unreadable_subdevices() {
    let state0 = LoopbackState {
        active: true,
        rate_hz: 44_100,
    };
    let state1 = LoopbackState {
        active: true,
        rate_hz: 96_000,
    };
    let reads = scripted_reads(&[(0, state0)]);
    reads.borrow_mut().insert(1, None);
    let sent: SentStates = std::rc::Rc::new(RefCell::new(Vec::new()));
    let mut prev: HashMap<u32, LoopbackState> = HashMap::from([(0, state0), (1, state1)]);
    let reads_by_sub = std::rc::Rc::clone(&reads);
    let mut read_state = move |sub: u32| reads_by_sub.borrow().get(&sub).copied().flatten();
    let sent_by_send = std::rc::Rc::clone(&sent);
    let mut send = move |sub: u32, state: LoopbackState, from_event: bool| {
        sent_by_send.borrow_mut().push((sub, state, from_event));
        true
    };
    let mut wait = || LoopbackWaitOutcome::Event;

    // from_event forces a resend of the unchanged readable subdevice, while
    // the unreadable subdevice is skipped without touching its cached state.
    let outcome = poll_loopback_step(
        &[0, 1],
        &mut prev,
        true,
        &mut read_state,
        &mut send,
        &mut wait,
    );
    assert_eq!(outcome, LoopbackPollOutcome::Continue(true));
    assert_eq!(sent.borrow().as_slice(), &[(0, state0, true)]);
    assert_eq!(prev.get(&1), Some(&state1));
}

#[test]
fn poll_loopback_step_stops_on_send_failure_without_caching_state() {
    let state0 = LoopbackState {
        active: true,
        rate_hz: 44_100,
    };
    let reads = scripted_reads(&[(0, state0)]);
    let mut prev: HashMap<u32, LoopbackState> = HashMap::new();
    let reads_by_sub = std::rc::Rc::clone(&reads);
    let mut read_state = move |sub: u32| reads_by_sub.borrow().get(&sub).copied().flatten();
    let mut send = |_sub: u32, _state: LoopbackState, _from_event: bool| false;
    let mut wait_calls = 0_u32;
    let mut wait = || {
        wait_calls += 1;
        LoopbackWaitOutcome::Timeout
    };

    let outcome = poll_loopback_step(
        &[0],
        &mut prev,
        false,
        &mut read_state,
        &mut send,
        &mut wait,
    );
    assert_eq!(outcome, LoopbackPollOutcome::Stop);
    assert!(
        prev.is_empty(),
        "a state whose send failed must not be cached as previous"
    );
    assert_eq!(wait_calls, 0, "send failure stops before waiting");
}

#[test]
fn poll_loopback_step_stops_when_wait_fails_after_sending() {
    let state0 = LoopbackState {
        active: false,
        rate_hz: 48_000,
    };
    let reads = scripted_reads(&[(0, state0)]);
    let sent: SentStates = std::rc::Rc::new(RefCell::new(Vec::new()));
    let mut prev: HashMap<u32, LoopbackState> = HashMap::new();
    let reads_by_sub = std::rc::Rc::clone(&reads);
    let mut read_state = move |sub: u32| reads_by_sub.borrow().get(&sub).copied().flatten();
    let sent_by_send = std::rc::Rc::clone(&sent);
    let mut send = move |sub: u32, state: LoopbackState, from_event: bool| {
        sent_by_send.borrow_mut().push((sub, state, from_event));
        true
    };
    let mut wait = || LoopbackWaitOutcome::Failed;

    let outcome = poll_loopback_step(
        &[0],
        &mut prev,
        false,
        &mut read_state,
        &mut send,
        &mut wait,
    );
    assert_eq!(outcome, LoopbackPollOutcome::Stop);
    assert_eq!(sent.borrow().as_slice(), &[(0, state0, false)]);
    assert_eq!(prev.get(&0), Some(&state0));
}

#[test]
fn loopback_state_from_values_defaults_missing_and_out_of_range_readings() {
    assert_eq!(
        loopback_state_from_values(Some(true), Some(44_100)),
        LoopbackState {
            active: true,
            rate_hz: 44_100
        }
    );
    assert_eq!(
        loopback_state_from_values(Some(false), Some(0)),
        LoopbackState {
            active: false,
            rate_hz: 0
        }
    );
    assert_eq!(
        loopback_state_from_values(None, None),
        LoopbackState {
            active: false,
            rate_hz: 0
        }
    );
    assert_eq!(
        loopback_state_from_values(Some(true), Some(-44_100)),
        LoopbackState {
            active: true,
            rate_hz: 0
        }
    );
    assert_eq!(
        loopback_state_from_values(Some(true), Some(i32::MAX)),
        LoopbackState {
            active: true,
            rate_hz: 2_147_483_647
        }
    );
    assert_eq!(
        loopback_state_from_values(None, Some(192_000)),
        LoopbackState {
            active: false,
            rate_hz: 192_000
        }
    );
}

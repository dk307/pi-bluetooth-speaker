//! Integration tests for UAC2 (`AlsaDirect`) watcher, card resolution, and `SourceManager` routing.

use std::sync::Arc;
use std::time::{Duration, Instant};

use audio_manager::sources::arbiter::SourceArbiter;
use audio_manager::sources::control::SourceController;
use audio_manager::sources::dbus_sources::{AudioSourcesSnapshot, SourceCommand};
use audio_manager::sources::manager::{SourceManager, SourceManagerConfig};
use audio_manager::sources::registry::{
    AutoSwitchPolicy, CaptureSpec, ControlSpec, SourceDefinition, SourceId, SourceRegistry,
};
use audio_manager::sources::state_file::PersistedSourceState;
use audio_manager::sources::uac2_watch::{
    DEFAULT_STOP_DEBOUNCE, SourceConnection, SourceWatchEvent, Uac2WatchState,
    is_udc_state_configured, read_any_udc_configured, resolve_uac2_card_from_proc_cards,
};
use serde_json::Value;
use speaker_dsp::DspDevice;
use tokio::sync::mpsc;

const SAMPLE_YAML: &str = r#"
devices:
  samplerate: 48000
  chunksize: 1024
  queuelimit: 4
  enable_rate_adjust: true
  stop_on_rate_change: true
  capture:
    type: Alsa
    channels: 2
    device: "hw:Loopback,1,0"
    stop_on_inactive: true
  playback:
    type: Alsa
    channels: 2
    device: "hw:sndrpihifiberry,0"
    format: S32_LE
"#;

#[test]
fn default_registry_includes_usb_and_rejects_duplicate_alsa_direct() {
    let reg = SourceRegistry::default_appliance();
    let usb_id = SourceId::parse("usb").expect("usb id");
    let usb = reg.get(&usb_id).expect("usb registered");
    assert_eq!(usb.display_name.as_ref(), "USB Audio");
    assert_eq!(usb.priority, 60);
    assert_eq!(usb.control, ControlSpec::None);
    assert_eq!(
        reg.alsa_direct_sources(),
        vec![(Box::from("hw:UAC2Gadget,0"), usb_id)]
    );

    let mut dup = SourceRegistry::default_definitions();
    dup.push(SourceDefinition {
        id: SourceId::parse("usb2").expect("usb2"),
        display_name: Box::from("USB 2"),
        priority: 30,
        capture: CaptureSpec::AlsaDirect {
            device: Box::from("hw:UAC2Gadget,0"),
            default_rate_hz: 48_000,
        },
        control: ControlSpec::None,
    });
    let err = SourceRegistry::from_definitions(dup).unwrap_err();
    assert!(err.contains("AlsaDirect device"));
}

#[test]
fn resolve_uac2_card_supports_exact_and_pretty_hostname_driver_fallback() {
    let cards_exact = "\
 0 [Loopback       ]: Loopback - Loopback
                      Loopback 1
 1 [sndrpihifiberry]: RPi-simple - snd_rpi_hifiberry_dac
                      snd_rpi_hifiberry_dac
 2 [UAC2Gadget     ]: UAC2_Gadget - UAC2_Gadget
                      UAC2_Gadget 0
";
    assert_eq!(
        resolve_uac2_card_from_proc_cards(cards_exact, "hw:UAC2Gadget,0"),
        Some(("hw:2".to_owned(), "hw:2,0".to_owned()))
    );

    let cards_renamed = "\
 0 [Loopback       ]: Loopback - Loopback
 2 [DietPi2        ]: UAC2_Gadget - UAC2_Gadget
";
    assert_eq!(
        resolve_uac2_card_from_proc_cards(cards_renamed, "hw:UAC2Gadget,0"),
        Some(("hw:2".to_owned(), "hw:2,0".to_owned()))
    );
    assert_eq!(
        resolve_uac2_card_from_proc_cards(cards_renamed, "hw:ExternalDac,0"),
        None
    );

    let cards_none = " 0 [Loopback       ]: Loopback - Loopback\n";
    assert_eq!(
        resolve_uac2_card_from_proc_cards(cards_none, "hw:UAC2Gadget,0"),
        None
    );
}

#[test]
fn read_any_udc_configured_handles_states_and_missing_dir() {
    let dir = speaker_common::diag::ScopedTempDir::new("uac2-udc-test");
    let missing = dir.path().join("missing");
    assert!(!read_any_udc_configured(&missing));

    let udc = dir.path().join("fe980000.usb");
    std::fs::create_dir_all(&udc).expect("create udc dir");
    std::fs::write(udc.join("state"), "not attached\n").expect("write state");
    assert!(!read_any_udc_configured(dir.path()));
    assert!(!is_udc_state_configured("suspended\n"));

    std::fs::write(udc.join("state"), "configured\n").expect("write configured");

    let debug_dir = speaker_common::diag::ScopedTempDir::new("uac2-debug-test");
    assert!(
        audio_manager::sources::uac2_watch::read_any_udc_configured_with_debug(
            dir.path(),
            debug_dir.path()
        )
    );
    let debug_udc = debug_dir.path().join("fe980000.usb");
    std::fs::create_dir_all(&debug_udc).expect("create debug udc dir");
    std::fs::write(
        debug_udc.join("state"),
        "DCFG=0x00040070, DCTL=0x00000000, DSTS=0x001d3e01\n",
    )
    .expect("write suspended dsts");
    assert!(
        !audio_manager::sources::uac2_watch::read_any_udc_configured_with_debug(
            dir.path(),
            debug_dir.path()
        )
    );

    std::fs::write(
        debug_udc.join("state"),
        "DCFG=0x00040070, DCTL=0x00000000, DSTS=0x001d3e00\n",
    )
    .expect("write active dsts");
    assert!(
        audio_manager::sources::uac2_watch::read_any_udc_configured_with_debug(
            dir.path(),
            debug_dir.path()
        )
    );
    assert!(!audio_manager::sources::uac2_watch::is_dwc2_dsts_suspended(
        "DCTL=0x00000000\n"
    ));
}

#[test]
fn uac2_watch_state_debounces_rate_switches_rearms_same_rate_and_unplugs_immediately() {
    let mut sm = Uac2WatchState::new(DEFAULT_STOP_DEBOUNCE);
    let t0 = Instant::now();

    // Initial disconnected state.
    let (evt, _) = sm.step(false, 0, t0, false).expect("init disconnected");
    assert_eq!(evt.connection, SourceConnection::Disconnected);
    assert!(!evt.streaming);

    // Host plugged in, idle.
    let (evt, _) = sm
        .step(true, 0, t0 + Duration::from_millis(10), true)
        .expect("connected idle");
    assert_eq!(evt.connection, SourceConnection::Connected);
    assert!(!evt.streaming);

    // Host starts streaming at 192 kHz.
    let (evt, from_ev) = sm
        .step(true, 192_000, t0 + Duration::from_millis(20), true)
        .expect("start 192k");
    assert!(evt.streaming);
    assert_eq!(evt.rate_hz, 192_000);
    assert!(from_ev);

    // Brief 0 Hz dip during alternate-setting switch (50 ms < 120 ms debounce): suppressed.
    assert!(
        sm.step(true, 0, t0 + Duration::from_millis(30), true)
            .is_none()
    );
    assert!(sm.next_debounce_deadline().is_some());

    // Recovering to the SAME rate (192000) inside the debounce window MUST still emit
    // `from_event = true` so `rate_watch` re-arms CamillaDSP if it entered `Inactive`.
    let (evt, from_ev) = sm
        .step(true, 192_000, t0 + Duration::from_millis(80), false)
        .expect("re-arm on same-rate recovery");
    assert!(evt.streaming);
    assert_eq!(evt.rate_hz, 192_000);
    assert!(from_ev);
    assert!(sm.next_debounce_deadline().is_none());

    // Stop past debounce emits Connected (not streaming).
    assert!(
        sm.step(true, 0, t0 + Duration::from_millis(100), true)
            .is_none()
    );
    let (evt, _) = sm
        .step(true, 0, t0 + Duration::from_millis(230), false)
        .expect("debounced stop");
    assert_eq!(evt.connection, SourceConnection::Connected);
    assert!(!evt.streaming);

    // Resume streaming, then physical unplug (udc_configured = false) bypasses debounce.
    sm.step(true, 96_000, t0 + Duration::from_millis(240), true)
        .expect("resume 96k");
    let (evt, _) = sm
        .step(false, 96_000, t0 + Duration::from_millis(245), false)
        .expect("immediate unplug");
    assert_eq!(evt.connection, SourceConnection::Disconnected);
    assert!(!evt.streaming);
    assert_eq!(evt.rate_hz, 0);

    // Reset when already disconnected emits nothing; reset when live emits Disconnected.
    assert!(sm.reset_on_error().is_none());
    sm.step(true, 44_100, t0 + Duration::from_millis(250), true);
    let (evt, _) = sm.reset_on_error().expect("reset emits disconnected");
    assert_eq!(evt.connection, SourceConnection::Disconnected);
}

#[test]
fn arbiter_passive_usb_fallback_and_connection_states() {
    let reg = SourceRegistry::default_appliance();
    let mut arbiter = SourceArbiter::new(reg, PersistedSourceState::default());

    let usb = SourceId::parse("usb").expect("usb");
    let rmpd = SourceId::parse("rmpd").expect("rmpd");

    // Initial USB state is "disconnected".
    let views = arbiter.status_views();
    let usb_view = views.iter().find(|v| v.id == usb).expect("usb view");
    assert_eq!(usb_view.state, "disconnected");

    // Connect USB idle -> "connected".
    arbiter.on_watch_event(
        &usb,
        SourceWatchEvent {
            connection: SourceConnection::Connected,
            streaming: false,
            rate_hz: 0,
            capture_device: Some(Box::from("hw:2,0")),
        },
    );
    let views = arbiter.status_views();
    assert_eq!(
        views.iter().find(|v| v.id == usb).expect("usb").state,
        "connected"
    );

    // Start USB 192 kHz -> active, target uses resolved hw:2,0.
    let out = arbiter.on_watch_event(
        &usb,
        SourceWatchEvent {
            connection: SourceConnection::Connected,
            streaming: true,
            rate_hz: 192_000,
            capture_device: Some(Box::from("hw:2,0")),
        },
    );
    assert_eq!(arbiter.active(), Some(&usb));
    let target = out.dsp_target.expect("usb target");
    assert_eq!(target.capture_device.as_ref(), "hw:2,0");
    assert_eq!(target.rate_hz, 192_000);

    // MPD starts and preempts USB (LastPlayWins). USB has ControlSpec::None so it stays streaming.
    arbiter.on_activity(&rmpd, true, 44_100);
    assert_eq!(arbiter.active(), Some(&rmpd));

    // MPD stops -> arbiter falls back to still-streaming USB at 192 kHz.
    let back = arbiter.on_activity(&rmpd, false, 0);
    assert_eq!(arbiter.active(), Some(&usb));
    let target = back.dsp_target.expect("fallback to usb");
    assert_eq!(target.capture_device.as_ref(), "hw:2,0");
    assert_eq!(target.rate_hz, 192_000);
}

#[tokio::test]
async fn source_manager_routes_seeded_usb_192k_to_camilladsp() {
    let dir = speaker_common::diag::ScopedTempDir::new("uac2-mgr-test");
    let yaml_path = dir.path().join("crossover.yml");
    let state_path = dir.path().join("source-state.json");
    std::fs::write(&yaml_path, SAMPLE_YAML).expect("write yaml");

    let (dsp, dsp_mock) = DspDevice::new_mocked();
    let (ctrl, _ctrl_mock) = SourceController::new_mocked();
    let reg = SourceRegistry::default_appliance();
    let snapshot = AudioSourcesSnapshot::new(AutoSwitchPolicy::LastPlayWins);
    let mut mgr = SourceManager::new(
        reg,
        SourceManagerConfig {
            camilladsp_config_path: yaml_path,
            source_state_path: state_path,
            default_policy: AutoSwitchPolicy::LastPlayWins,
        },
        dsp,
        Arc::new(ctrl),
        snapshot.clone(),
        None,
    );

    let (cmd_tx, cmd_rx) = mpsc::channel::<SourceCommand>(8);
    let (evt_tx, evt_rx) = mpsc::channel(16);

    let task = tokio::spawn(async move {
        mgr.run_with_events(cmd_rx, evt_rx).await;
    });

    // Seed all 3 default watchers (bluetooth, rmpd, usb with usb streaming at 192 kHz).
    evt_tx
        .send((
            SourceId::parse("bluetooth").unwrap(),
            SourceWatchEvent {
                connection: SourceConnection::AlwaysAvailable,
                streaming: false,
                rate_hz: 0,
                capture_device: None,
            },
            false,
        ))
        .await
        .unwrap();
    evt_tx
        .send((
            SourceId::parse("rmpd").unwrap(),
            SourceWatchEvent {
                connection: SourceConnection::AlwaysAvailable,
                streaming: false,
                rate_hz: 0,
                capture_device: None,
            },
            false,
        ))
        .await
        .unwrap();
    evt_tx
        .send((
            SourceId::parse("usb").unwrap(),
            SourceWatchEvent {
                connection: SourceConnection::Connected,
                streaming: true,
                rate_hz: 192_000,
                capture_device: Some(Box::from("hw:2,0")),
            },
            true,
        ))
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(cfg_json) = dsp_mock.last_set_config_json()
            && snapshot.active_source_str() == "usb"
        {
            let cfg: Value = serde_json::from_str(&cfg_json).expect("cfg json");
            assert_eq!(cfg["devices"]["capture"]["device"], "hw:2,0");
            assert_eq!(cfg["devices"]["samplerate"], 192_000);
            assert_eq!(cfg["devices"]["chunksize"], 4096);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for SetConfigJson and usb active_source snapshot"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    drop(cmd_tx);
    drop(evt_tx);
    task.await.expect("SourceManager task panicked");
}

#[tokio::test]
async fn spawn_uac2_watcher_recovers_missing_card_and_exits_on_rx_drop() {
    let dir = speaker_common::diag::ScopedTempDir::new("uac2-cards-test");
    let cards_path = dir.path().join("cards");
    std::fs::write(&cards_path, " 0 [Loopback       ]: Loopback - Loopback\n")
        .expect("write mock cards");
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let handle = audio_manager::sources::uac2_watch::spawn_uac2_watcher_with_cards_path(
        SourceId::parse("usb").unwrap(),
        Box::from("hw:NonExistentUac2TestCard,0"),
        cards_path.into_boxed_path(),
        tx,
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(rx);
    handle.await.expect("watcher joins cleanly");
}

#[tokio::test]
async fn usb_streaming_wire_state_follows_dsp_running() {
    use audio_manager::sources::dbus_sources::{SourceCommand, SourceCommandKind};
    use audio_manager::sources::uac2_watch::SourceConnection;

    let dir = speaker_common::diag::ScopedTempDir::new("usb-dsp-gate-test");
    let config_path = dir.path().join("crossover.yml");
    std::fs::write(&config_path, SAMPLE_YAML).expect("write crossover");
    let state_path = dir.path().join("source-state.json");

    let registry = SourceRegistry::default_appliance();
    let snapshot = AudioSourcesSnapshot::new(AutoSwitchPolicy::LastPlayWins);
    let (dsp, _dsp_mock) = DspDevice::new_mocked();
    let (ctrl, _ctrl_mock) = SourceController::new_mocked();

    let mut mgr = SourceManager::new(
        registry,
        SourceManagerConfig {
            camilladsp_config_path: config_path,
            source_state_path: state_path,
            default_policy: AutoSwitchPolicy::LastPlayWins,
        },
        dsp,
        Arc::new(ctrl),
        snapshot.clone(),
        None,
    );

    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::channel(16);
    let (evt_tx, evt_rx) = tokio::sync::mpsc::channel(16);
    let task = tokio::spawn(async move {
        mgr.run_with_events(cmd_rx, evt_rx).await;
    });

    // Seed all 3 watchers with USB open at 48 kHz.
    evt_tx
        .send((
            SourceId::parse("bluetooth").unwrap(),
            SourceWatchEvent {
                connection: SourceConnection::AlwaysAvailable,
                streaming: false,
                rate_hz: 48_000,
                capture_device: None,
            },
            false,
        ))
        .await
        .unwrap();
    evt_tx
        .send((
            SourceId::parse("rmpd").unwrap(),
            SourceWatchEvent {
                connection: SourceConnection::AlwaysAvailable,
                streaming: false,
                rate_hz: 48_000,
                capture_device: None,
            },
            false,
        ))
        .await
        .unwrap();
    evt_tx
        .send((
            SourceId::parse("usb").unwrap(),
            SourceWatchEvent {
                connection: SourceConnection::Connected,
                streaming: true,
                rate_hz: 48_000,
                capture_device: None,
            },
            true,
        ))
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(snapshot.active_source_str(), "usb");

    let usb_state = || {
        snapshot
            .sources_tuples()
            .into_iter()
            .find(|(id, _, _, _, _, _)| id == "usb")
            .map(|(_, _, state, _, _, _)| state)
            .unwrap()
    };

    // When DSP is stopped (host silent/paused), USB wire state must be "connected".
    cmd_tx
        .send(SourceCommand::fire_and_forget(
            SourceCommandKind::DspRunning(false),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(snapshot.active_source_str(), "usb");
    assert_eq!(usb_state(), "connected");

    // When DSP starts running, USB wire state transitions to "streaming".
    cmd_tx
        .send(SourceCommand::fire_and_forget(
            SourceCommandKind::DspRunning(true),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(usb_state(), "streaming");

    drop(cmd_tx);
    drop(evt_tx);
    task.await.expect("SourceManager task panicked");
}

#[test]
fn poll_uac2_loop_covers_events_debounce_errors_and_channel_close() {
    use audio_manager::sources::uac2_watch::{
        Uac2PollTarget, Uac2WaitOutcome, Uac2WatchState, compute_uac2_wait_ms, poll_uac2_loop,
    };
    use speaker_common::diag::ScopedTempDir;
    use std::time::Instant;

    let dir = ScopedTempDir::new("uac2-poll-loop");
    let udc_dir = dir.path().join("fe980000.usb");
    std::fs::create_dir_all(&udc_dir).unwrap();
    std::fs::write(udc_dir.join("state"), "configured\n").unwrap();

    let sid = SourceId::parse("usb").unwrap();
    let target = Uac2PollTarget {
        source_id: &sid,
        capture_dev: "hw:UAC2Gadget,0",
        udc_root: dir.path(),
    };
    let t0 = Instant::now();

    // 1. Immediate read failure returns had_success = false.
    let (tx1, _rx1) = tokio::sync::mpsc::channel(4);
    let mut state1 = Uac2WatchState::new(Duration::from_millis(200));
    assert!(!poll_uac2_loop(
        &target,
        &mut state1,
        &tx1,
        || None,
        |_| Uac2WaitOutcome::Timeout,
        || t0,
    ));

    // 2. Successful read -> Event -> Timeout -> Failed wait returns had_success = true.
    let (tx2, mut rx2) = tokio::sync::mpsc::channel(4);
    let mut state2 = Uac2WatchState::new(Duration::from_millis(200));
    let step = std::cell::Cell::new(0usize);
    let mut now = t0;
    let had_ok = poll_uac2_loop(
        &target,
        &mut state2,
        &tx2,
        || {
            let n = step.get() + 1;
            step.set(n);
            Some(if n == 1 { 48_000 } else { 44_100 })
        },
        |_| match step.get() {
            1 => Uac2WaitOutcome::Event,
            2 => Uac2WaitOutcome::Timeout,
            _ => Uac2WaitOutcome::Failed,
        },
        || {
            now += Duration::from_millis(10);
            now
        },
    );
    assert!(had_ok);
    let (evt_sid, evt, _from_alsa) = rx2.try_recv().unwrap();
    assert_eq!(evt_sid, sid);
    assert_eq!(evt.capture_device.as_deref(), Some("hw:UAC2Gadget,0"));

    // 3. Already-closed channel exits immediately with had_success = false.
    let (tx3, rx3) = tokio::sync::mpsc::channel(1);
    drop(rx3);
    let mut state3 = Uac2WatchState::new(Duration::from_millis(200));
    assert!(!poll_uac2_loop(
        &target,
        &mut state3,
        &tx3,
        || Some(48_000),
        |_| Uac2WaitOutcome::Timeout,
        || t0,
    ));

    // 4. Receiver dropped mid-step triggers blocking_send failure and returns had_success = true.
    let (tx4, rx4) = tokio::sync::mpsc::channel(1);
    let rx4_slot = std::cell::RefCell::new(Some(rx4));
    let mut state4 = Uac2WatchState::new(Duration::from_millis(200));
    assert!(poll_uac2_loop(
        &target,
        &mut state4,
        &tx4,
        || {
            rx4_slot.borrow_mut().take();
            Some(48_000)
        },
        |_| Uac2WaitOutcome::Timeout,
        || t0,
    ));

    // 4. compute_uac2_wait_ms clamps between 1 and UDC_POLL_CAP_MS.
    assert_eq!(compute_uac2_wait_ms(Some(t0), t0), 1);
    assert_eq!(
        compute_uac2_wait_ms(Some(t0 + Duration::from_secs(60)), t0),
        compute_uac2_wait_ms(None, t0)
    );
}

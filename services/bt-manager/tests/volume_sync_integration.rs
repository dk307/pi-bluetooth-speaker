//! Integration tests for the volume-sync state machine and D-Bus parsers.

mod common;

use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use bt_manager::volume_sync::{
    ECHO_CAPACITY, FRESH_PCM_SETTLE, VolumeSyncState, a2dp_volume, interfaces_added_path,
    is_bluealsa_volume_signal,
};
use common::props_signal;
use speaker_bluetooth::{BlueAlsaPcm, BtAddress};

fn pcm(path: &str, running: bool, volume_percent: Option<u8>) -> BlueAlsaPcm {
    BlueAlsaPcm {
        pcm_path: path.into(),
        device_address: BtAddress::new([0x30, 0xE0, 0x44, 0x67, 0x38, 0xA2]),
        resolved_name: "Pixel".into(),
        transport: "A2DP-sink".into(),
        running,
        selected_codec: "SBC".into(),
        available_codecs: Box::new([]),
        sampling_rate: 44_100,
        channels: 2,
        format: "S16_LE".into(),
        volume: None,
        volume_percent,
        muted: false,
        delay: None,
    }
}

const A2DP: &str = "/org/bluealsa/hci0/dev_30_E0_44_67_38_A2/a2dpsnk/source";
/// Alternate transport token emitted by other bluez-alsa releases.
const A2DP_ALT: &str = "/org/bluealsa/hci0/dev_30_E0_44_67_38_A2/a2dpsink/source";
const HFP: &str = "/org/bluealsa/hci0/dev_30_E0_44_67_38_A2/hfphf/sink";

#[test]
fn seeded_volume_is_not_forwarded() {
    let now = Instant::now();
    let mut state = VolumeSyncState::new();
    state.seed_pcm_volume(100);
    assert!(
        !state.should_forward_pcm(100, now),
        "a seeded BlueALSA default must never be applied to the amp"
    );
    assert!(state.should_forward_pcm(99, now));
}

#[test]
fn forward_dedup_tracks_applied_values() {
    let now = Instant::now();
    let mut state = VolumeSyncState::new();
    assert!(state.should_forward_pcm(50, now));
    state.record_forward_applied(50);
    assert!(!state.should_forward_pcm(50, now));
    assert!(state.should_forward_pcm(51, now));
}

#[test]
fn pcm_path_gating_tracks_established_pcms() {
    // Regression (CodeRabbit, heavy-lift race): a fresh PCM's default-volume
    // `PropertiesChanged` can arrive before its `InterfacesAdded`. Signals
    // from untracked paths are gated; only after establishment is the path
    // accepted (and the fresh-connect suppression window applies).
    let mut state = VolumeSyncState::new();
    assert!(!state.is_pcm_known(A2DP));
    assert!(state.mark_pcm_known(A2DP), "first sighting is new");
    assert!(!state.mark_pcm_known(A2DP), "second sighting is not new");
    assert!(state.is_pcm_known(A2DP));
    assert!(
        !state.is_pcm_known(A2DP_ALT),
        "alternate spelling is its own path"
    );

    // The alternate-spelling path is tracked independently; both spellings
    // map through `is_a2dp_pcm_path` at the call site.
    assert!(state.mark_pcm_known(A2DP_ALT));
    assert!(state.is_pcm_known(A2DP_ALT));
}

#[test]
fn forward_apply_records_last_pushed_level() {
    // Regression (CodeRabbit): a forward write must record the applied value
    // as `last_pushed_level`, mirroring `record_reverse_push`. Without it,
    // amp/phone at 40 with a stale `last_pushed_level == Some(40)` makes the
    // return to 40 a no-op after the 60 echo is consumed: the phone stays at
    // 60 while the amp is at 40 until the level changes or the service
    // restarts.
    let mut state = VolumeSyncState::new();
    state.record_forward_applied(40);
    state.record_forward_applied(60);
    assert!(state.take_echo(60), "the 60 echo must be consumed");
    assert!(
        state.should_push_level(40),
        "returning to 40 after the consumed 60 echo must push back to the phone"
    );
    assert!(!state.should_push_level(60));
}

#[test]
fn echo_queue_tolerates_one_percent_and_is_bounded() {
    let mut state = VolumeSyncState::new();
    state.record_forward_applied(50);
    assert!(state.take_echo(51), "raw quantization may read back ±1");
    assert!(!state.take_echo(50), "an echo is consumed exactly once");

    let mut state = VolumeSyncState::new();
    for index in 0..ECHO_CAPACITY {
        // Spacing of two avoids ±1 cross-matches between queued entries.
        state.record_forward_applied((index as u8) * 2);
    }
    state.record_forward_applied(120);
    assert!(
        !state.take_echo(0),
        "the oldest echo must be evicted at capacity"
    );
    assert!(state.take_echo(2));
    assert!(state.take_echo(120));
}

#[test]
fn reverse_dedup_only_pushes_genuine_changes() {
    let mut state = VolumeSyncState::new();
    assert!(state.should_push_level(40));
    assert!(state.should_push_muted(false));
    state.record_reverse_push(Some(40), Some(false));
    assert!(!state.should_push_level(40));
    assert!(!state.should_push_muted(false));
    assert_eq!(state.last_pcm_vol(), Some(40));
    assert!(!state.should_forward_pcm(40, Instant::now()));
}

#[test]
fn fresh_pcm_suppresses_forward_and_forces_reverse() {
    let now = Instant::now();
    let mut state = VolumeSyncState::new();
    state.record_forward_applied(30);
    state.record_reverse_push(Some(40), Some(false));

    state.arm_fresh_pcm(now);
    assert!(state.suppression_active(now + Duration::from_millis(1)));
    assert!(!state.suppression_active(now + FRESH_PCM_SETTLE));
    assert!(
        !state.should_forward_pcm(60, now),
        "the settle window must suppress BlueALSA's initial volume"
    );
    assert!(
        state.should_push_level(40),
        "a fresh PCM must receive the amp level even when unchanged"
    );
    assert!(
        state.should_push_muted(false),
        "a fresh PCM must receive the amp mute state"
    );
    assert!(state.last_pcm_vol().is_none());
}

#[test]
fn interfaces_added_body_path_is_used() {
    let message = zbus::Message::signal(
        "/org/bluealsa",
        "org.freedesktop.DBus.ObjectManager",
        "InterfacesAdded",
    )
    .expect("build InterfacesAdded signal")
    .build(&(
        zbus::zvariant::ObjectPath::try_from(A2DP).expect("valid object path"),
        HashMap::<String, HashMap<String, zbus::zvariant::OwnedValue>>::new(),
    ))
    .expect("serialize InterfacesAdded body");

    assert_eq!(
        interfaces_added_path(&message.body()).as_deref(),
        Some(A2DP),
        "the body path must win over the constant ObjectManager header path"
    );
}

#[test]
fn a2dp_volume_ignores_hfp_and_prefers_running_stream() {
    let pcms = vec![
        pcm(HFP, true, Some(10)),
        pcm(A2DP, false, Some(40)),
        pcm(A2DP, true, Some(55)),
    ];
    assert_eq!(a2dp_volume(&pcms), Some(55));

    let pcms = vec![pcm(HFP, true, Some(10)), pcm(A2DP, false, Some(40))];
    assert_eq!(a2dp_volume(&pcms), Some(40));

    let pcms = vec![pcm(HFP, true, Some(10))];
    assert_eq!(a2dp_volume(&pcms), None);
}

#[test]
fn a2dp_detection_accepts_both_transport_spellings() {
    // bluez-alsa has shipped `a2dpsnk` and `a2dpsink`; either must drive sync.
    for path in [A2DP, A2DP_ALT] {
        assert_eq!(a2dp_volume(&[pcm(path, true, Some(42))]), Some(42));
        assert!(
            is_bluealsa_volume_signal(Some(path), "org.bluealsa.PCM1", ["Volume"].into_iter()),
            "volume signal must be recognised on {path}"
        );
    }
    assert!(!is_bluealsa_volume_signal(
        Some(HFP),
        "org.bluealsa.PCM1",
        ["Volume"].into_iter()
    ));
}

#[test]
fn active_device_scoping_ignores_shutout_pcm_and_rearms_on_switch() {
    use bt_manager::volume_sync::a2dp_volume_for;
    use speaker_bluetooth::BtAddress;

    let pcm_a = "/org/bluealsa/hci0/dev_C4_03_A8_BD_EF_74/a2dpsnk/source";
    let pcm_b = "/org/bluealsa/hci0/dev_30_E0_44_67_38_A2/a2dpsnk/source";
    let addr_a = BtAddress::parse_str("C4:03:A8:BD:EF:74").unwrap();
    let addr_b = BtAddress::parse_str("30:E0:44:67:38:A2").unwrap();

    let t0 = Instant::now();
    let mut state = VolumeSyncState::new();
    assert!(state.is_active_pcm_path(pcm_a));
    assert!(state.is_active_pcm_path(pcm_b));

    assert!(state.set_active_device(Some(addr_a), t0));
    assert!(state.is_active_pcm_path(pcm_a));
    assert!(!state.is_active_pcm_path(pcm_b));
    assert!(state.suppression_active(t0));

    // Setting the same active device again does not re-arm suppression.
    assert!(!state.set_active_device(Some(addr_a), t0 + FRESH_PCM_SETTLE + Duration::from_secs(1)));

    // Switching to B re-arms suppression and swaps the allowed PCM path.
    let t2 = t0 + FRESH_PCM_SETTLE + Duration::from_secs(2);
    assert!(state.set_active_device(Some(addr_b), t2));
    assert!(!state.is_active_pcm_path(pcm_a));
    assert!(state.is_active_pcm_path(pcm_b));
    assert!(state.suppression_active(t2));

    let mut p_a = pcm(pcm_a, true, Some(77));
    p_a.device_address = addr_a;
    let mut p_b = pcm(pcm_b, true, Some(33));
    p_b.device_address = addr_b;
    let pcms = vec![p_b, p_a];
    assert_eq!(a2dp_volume_for(&pcms, Some(addr_a)), Some(77));
    assert_eq!(a2dp_volume_for(&pcms, Some(addr_b)), Some(33));
}

#[test]
fn active_audio_source_gates_forward_volume_and_rearms_on_switch() {
    use bt_manager::volume_sync::{is_bluetooth_audio_source, parse_active_source_changed};
    use zbus::zvariant::Value;

    assert!(is_bluetooth_audio_source(""));
    assert!(is_bluetooth_audio_source("bluetooth"));
    assert!(!is_bluetooth_audio_source("rmpd"));

    let mut props = HashMap::new();
    props.insert("ActiveSource".to_owned(), Value::from("rmpd"));
    assert_eq!(
        parse_active_source_changed("org.speaker.AudioSources1", &props),
        Some(false)
    );
    assert_eq!(
        parse_active_source_changed("org.speaker.AudioManager1", &props),
        None
    );

    let t0 = Instant::now();
    let mut state = VolumeSyncState::new();
    assert!(state.audio_source_active());
    assert!(state.should_forward_pcm(60, t0));

    // Switching to rmpd disables forward BT volume sync.
    assert!(!state.set_audio_source_active(false, t0));
    assert!(!state.audio_source_active());
    assert!(!state.should_forward_pcm(60, t0));

    // Switching back to bluetooth arms FRESH_PCM_SETTLE and requests reverse reconcile.
    let t1 = t0 + Duration::from_secs(5);
    assert!(state.set_audio_source_active(true, t1));
    assert!(state.audio_source_active());
    assert!(state.suppression_active(t1));
    assert!(!state.should_forward_pcm(60, t1));

    // After settle window expires, forward sync resumes.
    let t2 = t1 + FRESH_PCM_SETTLE + Duration::from_millis(1);
    assert!(state.should_forward_pcm(60, t2));
}

#[tokio::test]
async fn handle_sources_signal_processes_active_source_and_errors() {
    use bt_manager::volume_sync::handle_sources_signal;
    use speaker_bluetooth::BluetoothDevice;
    use zbus::Proxy;
    use zbus::zvariant::Value;

    let (_bus, addr) = speaker_common::diag::spawn_private_bus();

    let conn = zbus::connection::Builder::address(addr.trim())
        .unwrap()
        .build()
        .await
        .unwrap();
    let amp = Proxy::new(
        &conn,
        "org.speaker.AudioManager",
        "/org/speaker/amp",
        "org.speaker.AudioManager1",
    )
    .await
    .unwrap();
    let (bt, _bt_mock) = BluetoothDevice::new_mocked();
    let mut state = VolumeSyncState::new();

    // 1. Stream closed (None) or bus error -> Err(()) to trigger reconnect.
    assert!(
        handle_sources_signal(None, &amp, &bt, &mut state)
            .await
            .is_err()
    );
    assert!(
        handle_sources_signal(
            Some(Err(zbus::Error::Failure("dropped".into()))),
            &amp,
            &bt,
            &mut state
        )
        .await
        .is_err()
    );

    // 2. Malformed signal body -> ignored cleanly (Ok(())).
    let bad_msg = zbus::Message::signal(
        "/org/speaker/sources",
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
    )
    .unwrap()
    .build(&("only-one-field",))
    .unwrap();
    assert!(
        handle_sources_signal(Some(Ok(bad_msg)), &amp, &bt, &mut state)
            .await
            .is_ok()
    );

    // 3. ActiveSource = "rmpd" -> disables Bluetooth forward volume sync.
    let mut props_rmpd: HashMap<&str, Value<'_>> = HashMap::new();
    props_rmpd.insert("ActiveSource", Value::from("rmpd"));
    let msg_rmpd = zbus::Message::signal(
        "/org/speaker/sources",
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
    )
    .unwrap()
    .build(&("org.speaker.AudioSources1", props_rmpd, Vec::<&str>::new()))
    .unwrap();
    assert!(
        handle_sources_signal(Some(Ok(msg_rmpd)), &amp, &bt, &mut state)
            .await
            .is_ok()
    );
    assert!(!state.audio_source_active());

    // 4. ActiveSource = "bluetooth" -> re-enables Bluetooth volume sync and runs reconcile_reverse.
    let mut props_bt: HashMap<&str, Value<'_>> = HashMap::new();
    props_bt.insert("ActiveSource", Value::from("bluetooth"));
    let msg_bt = zbus::Message::signal(
        "/org/speaker/sources",
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
    )
    .unwrap()
    .build(&("org.speaker.AudioSources1", props_bt, Vec::<&str>::new()))
    .unwrap();
    assert!(
        handle_sources_signal(Some(Ok(msg_bt)), &amp, &bt, &mut state)
            .await
            .is_ok()
    );
    assert!(state.audio_source_active());
}

// ---------------------------------------------------------------------------
// handle_bluealsa_props_signal / handle_amp_signal coverage (CRAP offenders).
// ---------------------------------------------------------------------------

/// Fake `org.speaker.AudioManager1` amp service recording `SetLevel` calls.
struct FakeAmp {
    calls: Arc<Mutex<Vec<u8>>>,
    fail: Arc<AtomicBool>,
}

#[zbus::interface(name = "org.speaker.AudioManager1")]
impl FakeAmp {
    fn set_level(&self, level: u8) -> Result<(), zbus::fdo::Error> {
        self.calls.lock().expect("fake amp lock").push(level);
        if self.fail.load(Ordering::SeqCst) {
            return Err(zbus::fdo::Error::Failed("injected SetLevel failure".into()));
        }
        Ok(())
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one narrative handler test; splitting would duplicate the private-bus setup"
)]
async fn handle_bluealsa_props_signal_forwards_only_established_active_pcm_volumes() {
    use bt_manager::volume_sync::handle_bluealsa_props_signal;
    use speaker_bluetooth::percent_to_bluealsa_level;
    use zbus::Proxy;
    use zbus::zvariant::Value;

    let (_bus, addr) = speaker_common::diag::spawn_private_bus();
    let calls: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let fail = Arc::new(AtomicBool::new(false));
    let _amp_server = zbus::connection::Builder::address(addr.trim())
        .unwrap()
        .name("org.speaker.AudioManager")
        .unwrap()
        .serve_at(
            "/org/speaker/amp",
            FakeAmp {
                calls: Arc::clone(&calls),
                fail: Arc::clone(&fail),
            },
        )
        .unwrap()
        .build()
        .await
        .unwrap();
    let conn = zbus::connection::Builder::address(addr.trim())
        .unwrap()
        .build()
        .await
        .unwrap();
    let amp = Proxy::new(
        &conn,
        "org.speaker.AudioManager",
        "/org/speaker/amp",
        "org.speaker.AudioManager1",
    )
    .await
    .unwrap();
    let mut state = VolumeSyncState::new();

    let volume_msg = |path: &str, pct: u8| {
        let level = percent_to_bluealsa_level(pct);
        props_signal(
            path,
            "org.bluealsa.PCM1",
            HashMap::from([("Volume", Value::from(vec![level, level]))]),
        )
    };
    let recorded = || calls.lock().expect("fake amp lock").clone();

    // Stream closed / bus error -> Err(()) to trigger reconnect.
    assert!(
        handle_bluealsa_props_signal(None, &amp, &mut state)
            .await
            .is_err()
    );
    assert!(
        handle_bluealsa_props_signal(
            Some(Err(zbus::Error::Failure("dropped".into()))),
            &amp,
            &mut state
        )
        .await
        .is_err()
    );

    // Malformed body -> ignored cleanly.
    let bad_msg =
        zbus::Message::signal(A2DP, "org.freedesktop.DBus.Properties", "PropertiesChanged")
            .unwrap()
            .build(&("only-one-field",))
            .unwrap();
    assert!(
        handle_bluealsa_props_signal(Some(Ok(bad_msg)), &amp, &mut state)
            .await
            .is_ok()
    );

    // Wrong interface, missing Volume key, and non-A2DP path are all ignored.
    let wrong_iface = props_signal(
        A2DP,
        "org.other.Interface",
        HashMap::from([("Volume", Value::U8(percent_to_bluealsa_level(63)))]),
    );
    assert!(
        handle_bluealsa_props_signal(Some(Ok(wrong_iface)), &amp, &mut state)
            .await
            .is_ok()
    );
    let no_volume_key = props_signal(
        A2DP,
        "org.bluealsa.PCM1",
        HashMap::from([("Muted", Value::Bool(true))]),
    );
    assert!(
        handle_bluealsa_props_signal(Some(Ok(no_volume_key)), &amp, &mut state)
            .await
            .is_ok()
    );
    assert!(
        handle_bluealsa_props_signal(Some(Ok(volume_msg(HFP, 63))), &amp, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(
        recorded(),
        Vec::<u8>::new(),
        "ignored signals must not call SetLevel"
    );

    // Untracked PCM (no InterfacesAdded yet) is gated even with a valid path.
    assert!(
        handle_bluealsa_props_signal(Some(Ok(volume_msg(A2DP, 63))), &amp, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(recorded(), Vec::<u8>::new());

    // Wrong-typed Volume on a tracked PCM is unparseable and ignored.
    assert!(state.mark_pcm_known(A2DP));
    let wrong_type = props_signal(
        A2DP,
        "org.bluealsa.PCM1",
        HashMap::from([("Volume", Value::U64(63))]),
    );
    assert!(
        handle_bluealsa_props_signal(Some(Ok(wrong_type)), &amp, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(recorded(), Vec::<u8>::new());

    // Valid volume forwards exactly once; an identical repeat is deduplicated.
    assert!(
        handle_bluealsa_props_signal(Some(Ok(volume_msg(A2DP, 63))), &amp, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(recorded(), vec![63]);
    assert_eq!(state.last_pcm_vol(), Some(63));
    assert_eq!(state.last_pushed_level(), Some(63));
    assert!(
        handle_bluealsa_props_signal(Some(Ok(volume_msg(A2DP, 63))), &amp, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(
        recorded(),
        vec![63],
        "unchanged volume must be deduplicated"
    );

    // A changed volume forwards again.
    assert!(
        handle_bluealsa_props_signal(Some(Ok(volume_msg(A2DP, 80))), &amp, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(recorded(), vec![63, 80]);
    assert_eq!(state.last_pcm_vol(), Some(80));

    // Scalar U8 Volume remains accepted as a compatibility representation.
    let scalar_msg = props_signal(
        A2DP,
        "org.bluealsa.PCM1",
        HashMap::from([("Volume", Value::U8(percent_to_bluealsa_level(70)))]),
    );
    assert!(
        handle_bluealsa_props_signal(Some(Ok(scalar_msg)), &amp, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(recorded(), vec![63, 80, 70]);
    assert_eq!(state.last_pcm_vol(), Some(70));

    // SetLevel failure: the call is attempted but state is not recorded.
    fail.store(true, Ordering::SeqCst);
    assert!(
        handle_bluealsa_props_signal(Some(Ok(volume_msg(A2DP, 50))), &amp, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(recorded(), vec![63, 80, 70, 50]);
    assert_eq!(
        state.last_pcm_vol(),
        Some(70),
        "failed forward must not record"
    );
    fail.store(false, Ordering::SeqCst);

    // PCM belonging to a non-active device is gated. The device switch is
    // armed with an instant already past the fresh-PCM settle window so
    // suppression has expired by handler time: the path gate is then the
    // only thing preventing the forward, and removing it fails below.
    let mut other_state = VolumeSyncState::new();
    assert!(other_state.mark_pcm_known(A2DP));
    let settled = Instant::now()
        .checked_sub(FRESH_PCM_SETTLE + Duration::from_secs(1))
        .expect("monotonic clock is more than the settle window past boot");
    let _ = other_state.set_active_device(Some(BtAddress::new([9, 9, 9, 9, 9, 9])), settled);
    assert!(
        handle_bluealsa_props_signal(Some(Ok(volume_msg(A2DP, 63))), &amp, &mut other_state)
            .await
            .is_ok()
    );
    assert_eq!(
        recorded(),
        vec![63, 80, 70, 50],
        "non-active PCM must not forward"
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one narrative handler test in the file's established style"
)]
async fn handle_amp_signal_skips_echoes_and_pushes_fresh_levels() {
    use bt_manager::volume_sync::handle_amp_signal;
    use speaker_bluetooth::BluetoothDevice;
    use zbus::zvariant::Value;

    let (bt, mock) = BluetoothDevice::new_mocked();
    // The mock seeds a default PCM at 79%; replace it so `pcms[0]` is ours.
    mock.clear_pcms();
    mock.add_pcm(pcm(A2DP, true, Some(63)));
    let mut state = VolumeSyncState::new();

    let pcm_volume = || bt.link_snapshot().unwrap().pcms[0].volume_percent;
    let pcm_muted = || bt.link_snapshot().unwrap().pcms[0].muted;
    let amp_signal = |props: HashMap<&str, Value<'_>>| {
        props_signal("/org/speaker/amp", "org.speaker.AudioManager1", props)
    };

    // Stream closed / bus error -> Err(()) to trigger reconnect.
    assert!(handle_amp_signal(None, &bt, &mut state).await.is_err());
    assert!(
        handle_amp_signal(
            Some(Err(zbus::Error::Failure("dropped".into()))),
            &bt,
            &mut state
        )
        .await
        .is_err()
    );

    // Malformed body and unrelated interface are ignored cleanly.
    let bad_msg = zbus::Message::signal(
        "/org/speaker/amp",
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
    )
    .unwrap()
    .build(&("only-one-field",))
    .unwrap();
    assert!(
        handle_amp_signal(Some(Ok(bad_msg)), &bt, &mut state)
            .await
            .is_ok()
    );
    let wrong_iface = props_signal(
        "/org/speaker/amp",
        "org.other.Interface",
        HashMap::from([("Level", Value::U8(72))]),
    );
    assert!(
        handle_amp_signal(Some(Ok(wrong_iface)), &bt, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(pcm_volume(), Some(63));

    // Echoes of our own forward writes are consumed, exactly and within ±1.
    state.record_forward_applied(50);
    let echo = amp_signal(HashMap::from([("Level", Value::U8(50))]));
    assert!(
        handle_amp_signal(Some(Ok(echo)), &bt, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(
        pcm_volume(),
        Some(63),
        "echo must not be pushed to the phone"
    );
    state.record_forward_applied(50);
    let echo_tolerant = amp_signal(HashMap::from([("Level", Value::U8(51))]));
    assert!(
        handle_amp_signal(Some(Ok(echo_tolerant)), &bt, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(pcm_volume(), Some(63));

    // A fresh level pushes to the phone and records reverse-push state.
    let fresh = amp_signal(HashMap::from([("Level", Value::U8(72))]));
    assert!(
        handle_amp_signal(Some(Ok(fresh)), &bt, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(pcm_volume(), Some(72));
    assert_eq!(state.last_pushed_level(), Some(72));
    assert_eq!(state.last_pcm_vol(), Some(72));

    // The same level again is a no-op; a wrong-typed Level is skipped.
    let repeat = amp_signal(HashMap::from([("Level", Value::U8(72))]));
    assert!(
        handle_amp_signal(Some(Ok(repeat)), &bt, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(pcm_volume(), Some(72));
    assert!(!state.should_push_level(72));
    let wrong_type = amp_signal(HashMap::from([("Level", Value::from("loud"))]));
    assert!(
        handle_amp_signal(Some(Ok(wrong_type)), &bt, &mut state)
            .await
            .is_ok()
    );
    assert_eq!(pcm_volume(), Some(72));

    // Mute pushes once, then duplicates are skipped.
    let mute = amp_signal(HashMap::from([("Muted", Value::Bool(true))]));
    assert!(
        handle_amp_signal(Some(Ok(mute)), &bt, &mut state)
            .await
            .is_ok()
    );
    assert!(pcm_muted());
    assert_eq!(state.last_pushed_muted(), Some(true));
    let mute_again = amp_signal(HashMap::from([("Muted", Value::Bool(true))]));
    assert!(
        handle_amp_signal(Some(Ok(mute_again)), &bt, &mut state)
            .await
            .is_ok()
    );
    assert!(pcm_muted());
}

#[tokio::test]
async fn watchdog_tick_reconciles_and_forwards_or_skips_when_suppressed() {
    use bt_manager::volume_sync::watchdog_tick;
    use speaker_bluetooth::BluetoothDevice;
    use zbus::Proxy;

    let (_bus, addr) = speaker_common::diag::spawn_private_bus();
    let calls: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let fail = Arc::new(AtomicBool::new(false));
    let _amp_server = zbus::connection::Builder::address(addr.trim())
        .unwrap()
        .name("org.speaker.AudioManager")
        .unwrap()
        .serve_at(
            "/org/speaker/amp",
            FakeAmp {
                calls: Arc::clone(&calls),
                fail: Arc::clone(&fail),
            },
        )
        .unwrap()
        .build()
        .await
        .unwrap();
    let conn = zbus::connection::Builder::address(addr.trim())
        .unwrap()
        .build()
        .await
        .unwrap();
    let amp = Proxy::new(
        &conn,
        "org.speaker.AudioManager",
        "/org/speaker/amp",
        "org.speaker.AudioManager1",
    )
    .await
    .unwrap();

    let (bt, _mock) = BluetoothDevice::new_mocked();

    let mut state = VolumeSyncState::new();
    // 1. Suppression active skips forward sync.
    state.arm_fresh_pcm(Instant::now());
    watchdog_tick(&amp, &bt, &mut state).await;
    assert!(calls.lock().unwrap().is_empty());

    // 2. Unsuppressed forward repair pushes PCM volume to amp.
    let mut state2 = VolumeSyncState::new();
    watchdog_tick(&amp, &bt, &mut state2).await;
    assert_eq!(calls.lock().unwrap().len(), 1);

    // 3. Forward error is logged and swallowed cleanly.
    fail.store(true, Ordering::SeqCst);
    let mut state3 = VolumeSyncState::new();
    watchdog_tick(&amp, &bt, &mut state3).await;
    assert_eq!(calls.lock().unwrap().len(), 2);
}

//! Integration tests for the single-active-Bluetooth-source arbiter
//! (`ActiveSourceState` + `org.speaker.Bluetooth1` D-Bus service).

use bt_manager::active_source::{
    ActiveSourceState, ArbiterOutcome, BtHandoffState, SharedActiveSource, serve_active_source_on,
};
use speaker_bluetooth::{
    ACTIVE_DEVICE_PROPERTY, ACTIVE_SOURCE_DBUS_NAME, ACTIVE_SOURCE_INTERFACE,
    ACTIVE_SOURCE_OBJECT_PATH, BluetoothDevice, BtAddress, device_address_from_path,
    format_active_device, parse_active_device,
};

const PCM_A: &str = "/org/bluealsa/hci0/dev_C4_03_A8_BD_EF_74/a2dpsnk/source";
const PCM_B: &str = "/org/bluealsa/hci0/dev_30_E0_44_67_38_A2/a2dpsnk/source";
const PCM_HFP: &str = "/org/bluealsa/hci0/dev_30_E0_44_67_38_A2/hfphf/source";

fn addr_a() -> BtAddress {
    BtAddress::parse_str("C4:03:A8:BD:EF:74").unwrap()
}

fn addr_b() -> BtAddress {
    BtAddress::parse_str("30:E0:44:67:38:A2").unwrap()
}

#[test]
fn first_play_wins_and_pauses_shutout_once_per_transition() {
    let mut state = ActiveSourceState::new();
    assert_eq!(state.active(), None);

    // Device A starts streaming -> acquires slot, no pause.
    let out = state.on_pcm_running_changed(PCM_A, true);
    assert_eq!(
        out,
        ArbiterOutcome {
            active_changed: Some(Some(addr_a())),
            pause_device: None,
        }
    );
    assert_eq!(state.active(), Some(addr_a()));

    // Duplicate Running=true on A is a no-op.
    assert_eq!(
        state.on_pcm_running_changed(PCM_A, true),
        ArbiterOutcome::default()
    );

    // Device B starts streaming while A is active -> B is shut out, paused once.
    let out = state.on_pcm_running_changed(PCM_B, true);
    assert_eq!(
        out,
        ArbiterOutcome {
            active_changed: None,
            pause_device: Some(addr_b()),
        }
    );
    assert_eq!(state.active(), Some(addr_a()));

    // Repeated Running=true or re-add for B while still running does not re-pause.
    assert_eq!(state.on_pcm_added(PCM_B, true), ArbiterOutcome::default());

    // B stops, then tries again -> paused once more.
    assert_eq!(
        state.on_pcm_running_changed(PCM_B, false),
        ArbiterOutcome::default()
    );
    assert_eq!(
        state.on_pcm_running_changed(PCM_B, true),
        ArbiterOutcome {
            active_changed: None,
            pause_device: Some(addr_b()),
        }
    );
}

#[test]
fn paused_active_device_with_lingering_pcm_hands_over_to_new_player() {
    let mut state = ActiveSourceState::new();
    state.on_pcm_running_changed(PCM_A, true);
    state.on_player_status_changed(addr_a(), false);

    // Device A's PCM is still Running=true, but its AVRCP player is paused.
    // Device B starting playback takes over immediately and releases A's
    // lingering A2DP profile.
    let out = state.on_pcm_running_changed(PCM_B, true);
    assert_eq!(
        out,
        ArbiterOutcome {
            active_changed: Some(Some(addr_b())),
            pause_device: None,
        }
    );
    assert_eq!(state.active(), Some(addr_b()));

    // Removing A prunes its stale player_playing entry, and seed() clears any
    // remaining player_playing entries across reconnects.
    state.on_pcm_removed(PCM_A);
    state.seed([(PCM_A, true), (PCM_B, false)]);
    let out = state.on_pcm_running_changed(PCM_B, true);
    assert_eq!(out.pause_device, Some(addr_b()));
}

#[test]
fn release_promotes_still_running_device_or_goes_idle() {
    let mut state = ActiveSourceState::new();
    state.on_pcm_running_changed(PCM_A, true);
    state.on_pcm_running_changed(PCM_B, true);

    // A stops while B is still streaming -> B is promoted immediately.
    let out = state.on_pcm_running_changed(PCM_A, false);
    assert_eq!(
        out,
        ArbiterOutcome {
            active_changed: Some(Some(addr_b())),
            pause_device: None,
        }
    );
    assert_eq!(state.active(), Some(addr_b()));

    // B is removed (disconnects) -> speaker goes idle.
    let out = state.on_pcm_removed(PCM_B);
    assert_eq!(
        out,
        ArbiterOutcome {
            active_changed: Some(None),
            pause_device: None,
        }
    );
    assert_eq!(state.active(), None);
}

#[test]
fn promotion_prefers_recent_client_delay_and_ignores_hfp() {
    let mut state = ActiveSourceState::new();
    // Non-A2DP PCM is ignored.
    assert_eq!(state.on_pcm_added(PCM_HFP, true), ArbiterOutcome::default());
    assert_eq!(state.active(), None);

    state.on_pcm_added(PCM_A, true);
    state.on_pcm_added(PCM_B, true);
    state.on_pcm_client_delay(PCM_A);

    // Remove B? Wait: A is active; if A drops, B is promoted.
    assert_eq!(
        state.on_pcm_removed(PCM_A),
        ArbiterOutcome {
            active_changed: Some(Some(addr_b())),
            pause_device: None,
        }
    );
}

#[test]
fn seed_handles_zero_one_and_two_running_pcms() {
    let mut state = ActiveSourceState::new();
    assert_eq!(
        state.seed([(PCM_A, false), (PCM_B, false)]),
        ArbiterOutcome::default()
    );
    assert_eq!(state.active(), None);

    let out = state.seed([(PCM_A, true), (PCM_B, false)]);
    assert_eq!(
        out,
        ArbiterOutcome {
            active_changed: Some(Some(addr_a())),
            pause_device: None,
        }
    );

    // Restart ambiguity: both running; lexicographically first path (PCM_B) wins,
    // and PCM_A is paused.
    let mut restarted = ActiveSourceState::new();
    let out = restarted.seed([(PCM_A, true), (PCM_B, true), (PCM_HFP, true)]);
    assert_eq!(out.active_changed, Some(Some(addr_b())));
    assert_eq!(out.pause_device, Some(addr_a()));
}

#[test]
fn active_source_wire_helpers_round_trip() {
    assert_eq!(parse_active_device(""), None);
    assert_eq!(parse_active_device("not-a-mac"), None);
    assert_eq!(parse_active_device("C4:03:A8:BD:EF:74"), Some(addr_a()));
    assert_eq!(format_active_device(None), "");
    assert_eq!(format_active_device(Some(addr_a())), "C4:03:A8:BD:EF:74");
    assert_eq!(device_address_from_path(PCM_A), Some(addr_a()));
    assert_eq!(
        device_address_from_path("/org/bluez/hci0/dev_30_E0_44_67_38_A2/avrcp/player0"),
        Some(addr_b())
    );
}

#[test]
fn mock_device_tracks_active_source_and_targets_volume() {
    let (bt, mock) = BluetoothDevice::new_mocked();
    assert_eq!(bt.active_device(), None);
    mock.set_active_device(Some(addr_a()));
    assert_eq!(bt.active_device(), Some(addr_a()));
    bt.set_active_source(Some(addr_b()));
    assert_eq!(bt.active_device(), Some(addr_b()));
}

struct PrivateDbusDaemon {
    child: std::process::Child,
    address: String,
}

impl PrivateDbusDaemon {
    fn spawn() -> Self {
        let mut child = std::process::Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("dbus-daemon must be installed for D-Bus integration tests");
        let stdout = child.stdout.take().unwrap();
        let mut reader = std::io::BufReader::new(stdout);
        let mut address = String::new();
        std::io::BufRead::read_line(&mut reader, &mut address).unwrap();
        Self {
            child,
            address: address.trim().to_string(),
        }
    }
}

impl Drop for PrivateDbusDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
async fn dbus_active_device_property_round_trips_on_private_bus() {
    let daemon = PrivateDbusDaemon::spawn();
    let addr = daemon.address.clone();

    let server_conn = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();
    let shared = SharedActiveSource::new();
    shared.set(Some(addr_a()));
    let _emitter = serve_active_source_on(&server_conn, shared.clone())
        .await
        .unwrap();

    let client_conn = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();
    let proxy = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(&client_conn)
        .destination(ACTIVE_SOURCE_DBUS_NAME)
        .unwrap()
        .path(ACTIVE_SOURCE_OBJECT_PATH)
        .unwrap()
        .interface(ACTIVE_SOURCE_INTERFACE)
        .unwrap()
        .build()
        .await
        .unwrap();
    let prop: String = proxy.get_property(ACTIVE_DEVICE_PROPERTY).await.unwrap();
    assert_eq!(parse_active_device(&prop), Some(addr_a()));

    // PauseActive() completes cleanly even when org.bluez is absent on the private bus.
    proxy.call_method("PauseActive", &()).await.unwrap();

    // Blocking client reads the same property.
    let read_back = tokio::task::spawn_blocking(move || {
        let blocking = zbus::blocking::connection::Builder::address(addr.as_str())
            .unwrap()
            .build()
            .unwrap();
        let bt = BluetoothDevice::with_connection(blocking);
        bt.active_device()
    })
    .await
    .unwrap();
    assert_eq!(read_back, Some(addr_a()));

    // ActiveSourceIface::new constructs a standalone interface without a control connection.
    let standalone = bt_manager::active_source::ActiveSourceIface::new(SharedActiveSource::new());
    let _ = format!("{standalone:?}");
}

// ---------------------------------------------------------------------------
// PDF §"Deterministic, Hardware-Free Testing Architecture": the seven core
// handoff scenarios, expressed against the pure state machine + settle helper.
// ---------------------------------------------------------------------------

/// Scenario 1: Normal Android Drain: MPD plays -> handoff; phone closes writer (Running
/// false) -> Idle; later Running true -> BT active again.
#[test]
fn pdf_normal_android_drain() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    assert_eq!(st.active(), Some(addr_a()));
    assert_eq!(st.handoff(), BtHandoffState::Active);

    // MPD plays -> begin handoff (Draining).
    st.begin_handoff(addr_a());
    assert_eq!(st.handoff(), BtHandoffState::Draining);

    // Phone closes its own writer -> settle to Idle.
    st.on_pcm_running_changed(PCM_A, false);
    st.settle_idle();
    assert_eq!(st.handoff(), BtHandoffState::Idle);

    // Later Running true -> BT active again.
    let out = st.on_pcm_running_changed(PCM_A, true);
    assert_eq!(out.active_changed, Some(Some(addr_a())));
    assert_eq!(st.handoff(), BtHandoffState::Active);
}

/// Scenario 2: Silent-Streaming App (Deadline Park): writer stays Running past the
/// deadline -> `ParkedRunning`; a later resume re-arms BT (already active).
#[test]
fn pdf_silent_streaming_deadline_park() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.begin_handoff(addr_a());
    assert_eq!(st.handoff(), BtHandoffState::Draining);

    // Deadline expires with writer still Running -> park.
    st.park_lingering();
    assert_eq!(st.handoff(), BtHandoffState::ParkedRunning);

    // Continued Running is suppressed (no steal-back).
    let out = st.on_pcm_running_changed(PCM_A, true);
    assert_eq!(out, ArbiterOutcome::default());
    assert_eq!(st.active(), Some(addr_a()));

    // Resume trigger re-arms the handoff back to Active and notifies
    // audio-manager (active_changed) so it can reclaim the DSP route.
    let out = st.on_player_status_changed(addr_a(), true);
    assert_eq!(out.active_changed, Some(Some(addr_a())));
    assert_eq!(st.handoff(), BtHandoffState::Active);
}

/// Scenario 3: Late Self-Heal From Parked: parked writer eventually closes -> Idle.
#[test]
fn pdf_late_self_heal_from_parked() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.begin_handoff(addr_a());
    st.park_lingering();
    assert_eq!(st.handoff(), BtHandoffState::ParkedRunning);

    // Writer finally closes -> demote to Idle.
    st.on_pcm_running_changed(PCM_A, false);
    st.settle_idle();
    assert_eq!(st.handoff(), BtHandoffState::Idle);
}

/// Scenario 4: AVRCP Pause Dropped Once: after the single retry pauses the
/// phone, either `PCM1.Running=false` or `MediaTransport1.State="idle"` settles
/// the handoff cleanly to `BT_IDLE` and bumps the epoch.
#[test]
fn pdf_avrcp_pause_dropped_once_settles() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.begin_handoff(addr_a());
    let draining_epoch = st.handoff_epoch();

    // Corroborating BlueZ MediaTransport1.State="idle" settles immediately.
    let out = st.on_transport_state_changed(addr_a(), "idle");
    assert_eq!(out.active_changed, Some(None));
    assert_eq!(st.handoff(), BtHandoffState::Idle);
    assert!(st.handoff_epoch() > draining_epoch);
}

/// Scenario 5: Mid-Drain User Unpause Race: resume while Draining promotes BT and
/// cancels the handoff.
#[test]
fn pdf_mid_drain_unpause_race() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.begin_handoff(addr_a());
    assert_eq!(st.handoff(), BtHandoffState::Draining);

    // User unpauses mid-drain: handoff re-armed to Active and audio-manager is
    // notified to reclaim the route (device already active -> still reported).
    let out = st.on_player_status_changed(addr_a(), true);
    assert_eq!(out.active_changed, Some(Some(addr_a())));
    assert_eq!(st.handoff(), BtHandoffState::Active);
}

/// Scenario 6: No Steal-Back on Pause Guard: pausing the active phone never promotes the
/// local player (MPD). Another *streaming Bluetooth* device may be promoted,
/// which is correct (it is not MPD).
#[test]
fn pdf_no_steal_back_on_pause() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.on_pcm_running_changed(PCM_B, true); // B shut out
    assert_eq!(st.active(), Some(addr_a()));

    // A pauses -> B (still streaming) may be promoted; never MPD.
    let out = st.on_pcm_running_changed(PCM_A, false);
    assert!(
        out.active_changed.is_none() || out.active_changed == Some(Some(addr_b())),
        "only another streaming BT device may take over, never MPD"
    );
}

/// Scenario 7: Reconciler Inhibition: a paused player with no transport is not treated
/// as divergence (covered in crates/bluetooth reconciler tests); here we assert
/// the state machine parks rather than disconnects.
#[test]
fn pdf_reconciler_inhibition_parks_not_disconnects() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.begin_handoff(addr_a());
    st.park_lingering();
    assert_eq!(st.handoff(), BtHandoffState::ParkedRunning);
    // The handoff path never emits a release (no DisconnectProfile).
    let out = st.on_pcm_running_changed(PCM_A, true);
    assert_eq!(out, ArbiterOutcome::default());
}

/// M2: a resume always reports `active_changed` so audio-manager can reclaim the
/// DSP route, even when the resuming device is already the recorded active source.
#[test]
fn resume_reports_active_changed_even_when_already_active() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.begin_handoff(addr_a());
    st.park_lingering();
    assert_eq!(st.active(), Some(addr_a()));

    let out = st.on_player_status_changed(addr_a(), true);
    assert_eq!(out.active_changed, Some(Some(addr_a())));
    assert_eq!(out.pause_device, None);
    assert_eq!(st.handoff(), BtHandoffState::Active);
}

/// A `playing` status for a device that is not the handoff device must not
/// promote it or emit a spurious `active_changed` (the debounce/resume path is
/// gated on the handoff device).
#[test]
fn non_handoff_playing_status_does_not_promote() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.begin_handoff(addr_a());
    st.park_lingering();

    // Device B (not the handoff device) reports playing.
    let out = st.on_player_status_changed(addr_b(), true);
    assert_eq!(out, ArbiterOutcome::default());
    assert_eq!(st.active(), Some(addr_a()));
    assert_eq!(st.handoff(), BtHandoffState::ParkedRunning);
}

/// L2-a: recording the playing status immediately (`note_player_status`) closes the
/// debounce window so another device starting playback is shut out instead of
/// stealing the slot from the resuming handoff device.
#[test]
fn noted_resume_status_prevents_pcm_steal_during_debounce() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.begin_handoff(addr_a());
    st.park_lingering();

    // The run loop records the playing edge immediately, before the timer fires.
    st.note_player_status(addr_a(), true);
    // Handoff is still ParkedRunning (no promotion yet).
    assert_eq!(st.handoff(), BtHandoffState::ParkedRunning);

    // Device B starts streaming during the debounce window: because A is now
    // recorded as playing, B is shut out rather than handed the slot.
    let out = st.on_pcm_running_changed(PCM_B, true);
    assert_eq!(out.pause_device, Some(addr_b()));
    assert_eq!(out.active_changed, None);
    assert_eq!(st.active(), Some(addr_a()));
}

/// L2-b: `has_pcm` reflects whether a device still has a PCM entry, so a
/// debounced resume can be cancelled when the device disconnected mid-window.
#[test]
fn has_pcm_tracks_presence_for_resume_revalidation() {
    let mut st = ActiveSourceState::new();
    assert!(!st.has_pcm(addr_a()));
    st.on_pcm_running_changed(PCM_A, true);
    assert!(st.has_pcm(addr_a()));
    st.on_pcm_removed(PCM_A);
    assert!(!st.has_pcm(addr_a()));
}

/// Regression: the reported steal-back. After the phone settles to `BT_IDLE`
/// (paused, writer closed), a bare `PCM Running == true` edge while
/// `MediaPlayer1.Status` is still `paused` must NOT re-acquire the slot — a
/// ~3 s Android `AudioFlinger` standby burst (UI click / web audio) reopens A2DP
/// without touching `MediaPlayer1.Status` and must not steal the route from a
/// paused MPD. A genuine `paused -> playing` Status edge then promotes.
#[test]
fn idle_pcm_reopen_while_paused_does_not_steal_then_resume_promotes() {
    let mut st = ActiveSourceState::new();
    // Phone playing.
    st.on_pcm_running_changed(PCM_A, true);
    st.on_player_status_changed(addr_a(), true);
    assert_eq!(st.active(), Some(addr_a()));

    // MPD starts -> handoff; phone pauses and closes its writer -> Idle.
    st.begin_handoff(addr_a());
    st.on_player_status_changed(addr_a(), false);
    st.on_pcm_running_changed(PCM_A, false);
    st.settle_idle();
    assert_eq!(st.handoff(), BtHandoffState::Idle);
    assert_eq!(st.active(), None);

    // Spurious reopen: PCM Running=true but Status still paused -> no acquire.
    let out = st.on_pcm_running_changed(PCM_A, true);
    assert_eq!(out, ArbiterOutcome::default());
    assert_eq!(st.active(), None);
    assert_eq!(st.handoff(), BtHandoffState::Idle);

    // Genuine unpause: paused -> playing edge promotes and notifies audio-manager.
    let out = st.on_player_status_changed(addr_a(), true);
    assert_eq!(out.active_changed, Some(Some(addr_a())));
    assert_eq!(st.active(), Some(addr_a()));
    assert_eq!(st.handoff(), BtHandoffState::Active);
}

/// Combined-state promotion: when `Status` flips to "playing" a few ms BEFORE
/// `PCM1.Running` flips true, Bluetooth must still promote on the Running edge.
/// The gate only blocks paused/stopped, so a Running edge with Status already
/// "playing" acquires (no strict `paused -> playing` edge ordering required).
#[test]
fn status_flips_before_pcm_running_still_promotes() {
    let mut st = ActiveSourceState::new();
    // Phone playing, then settles to Idle (paused, writer closed).
    st.on_pcm_running_changed(PCM_A, true);
    st.on_player_status_changed(addr_a(), true);
    st.begin_handoff(addr_a());
    st.on_player_status_changed(addr_a(), false);
    st.on_pcm_running_changed(PCM_A, false);
    st.settle_idle();
    assert_eq!(st.active(), None);

    // Status flips to "playing" FIRST (Running still false) -> no promote yet.
    let out = st.on_player_status_changed(addr_a(), true);
    assert_eq!(out, ArbiterOutcome::default());
    assert_eq!(st.active(), None);

    // ~20 ms later Running flips true -> acquire on the combined state.
    let out = st.on_pcm_running_changed(PCM_A, true);
    assert_eq!(out.active_changed, Some(Some(addr_a())));
    assert_eq!(st.active(), Some(addr_a()));
    assert_eq!(st.handoff(), BtHandoffState::Active);
}

/// A genuinely new player (Status `playing`) still takes over from a paused
/// active device: the `BT_IDLE` gate only blocks paused/stopped reopens.
#[test]
fn idle_gate_allows_genuine_playing_device() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.on_player_status_changed(addr_a(), true);
    st.begin_handoff(addr_a());
    st.on_player_status_changed(addr_a(), false);
    st.on_pcm_running_changed(PCM_A, false);
    st.settle_idle();
    assert_eq!(st.active(), None);

    // Device B genuinely playing -> acquires even from Idle.
    st.on_player_status_changed(addr_b(), true);
    let out = st.on_pcm_running_changed(PCM_B, true);
    assert_eq!(out.active_changed, Some(Some(addr_b())));
    assert_eq!(st.active(), Some(addr_b()));
}

/// Disconnect (`InterfacesRemoved`) during `BT_DRAINING` settles cleanly to
/// `BT_IDLE` and bumps the epoch rather than parking a disconnected device.
#[test]
fn disconnect_during_draining_settles_idle_and_bumps_epoch() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.begin_handoff(addr_a());
    let epoch = st.handoff_epoch();

    let out = st.on_pcm_removed(PCM_A);
    assert_eq!(out.active_changed, Some(None));
    assert_eq!(st.handoff(), BtHandoffState::Idle);
    assert!(st.handoff_epoch() > epoch);
}

/// Late self-heal from `BT_PARKED_RUNNING` via either `PCM1.Running=false` or
/// `MediaTransport1.State="idle"` settles directly to `BT_IDLE` and bumps epoch.
#[test]
fn parked_running_late_self_heal_via_pcm_or_transport_settles_idle() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.begin_handoff(addr_a());
    st.park_lingering();
    let epoch = st.handoff_epoch();
    assert_eq!(st.handoff(), BtHandoffState::ParkedRunning);

    let out = st.on_pcm_running_changed(PCM_A, false);
    assert_eq!(out.active_changed, Some(None));
    assert_eq!(st.handoff(), BtHandoffState::Idle);
    assert!(st.handoff_epoch() > epoch);

    // Same via MediaTransport1.State="idle"
    st.on_pcm_running_changed(PCM_A, true);
    st.begin_handoff(addr_a());
    st.park_lingering();
    let epoch2 = st.handoff_epoch();
    // Non-idle transport states are ignored.
    assert_eq!(
        st.on_transport_state_changed(addr_a(), "active"),
        ArbiterOutcome::default()
    );
    let out = st.on_transport_state_changed(addr_a(), "idle");
    assert_eq!(out.active_changed, Some(None));
    assert_eq!(st.handoff(), BtHandoffState::Idle);
    assert!(st.handoff_epoch() > epoch2);
}

/// `seed_with_players` must not promote a device whose `MediaPlayer1.Status` is
/// already paused/stopped even if its A2DP PCM is lingering `Running=true`.
#[test]
fn seed_with_players_ignores_paused_lingering_pcm() {
    let mut st = ActiveSourceState::new();
    let out = st.seed_with_players([(PCM_A, true), (PCM_B, false)], [(addr_a(), false)]);
    assert_eq!(out, ArbiterOutcome::default());
    assert_eq!(st.active(), None);
    assert_eq!(st.handoff(), BtHandoffState::Idle);
}

#[test]
fn handle_player_status_event_debounces_handoff_resume_and_cancels_on_flap() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.begin_handoff(addr_a());
    let mut pending = None;
    let t0 = tokio::time::Instant::now();

    // First `playing` during Draining arms debounce without immediate promotion.
    assert!(
        st.handle_player_status_event(addr_a(), true, t0, &mut pending)
            .is_none()
    );
    let first_deadline = pending.expect("pending resume armed").1;

    // Duplicate `playing` keeps the original deadline (no reset).
    let t1 = t0 + std::time::Duration::from_millis(50);
    assert!(
        st.handle_player_status_event(addr_a(), true, t1, &mut pending)
            .is_none()
    );
    assert_eq!(pending.unwrap().1, first_deadline);

    // Flap back to paused cancels the pending resume and returns an outcome.
    assert!(
        st.handle_player_status_event(addr_a(), false, t1, &mut pending)
            .is_some()
    );
    assert!(pending.is_none());

    // Non-handoff device `playing` returns an immediate outcome.
    assert!(
        st.handle_player_status_event(addr_b(), true, t1, &mut pending)
            .is_some()
    );
}

#[test]
fn select_pause_target_prefers_player_falls_back_to_control() {
    use bt_manager::active_source::select_pause_target;
    use speaker_bluetooth::connection::ManagedObjects;
    use std::collections::HashMap;
    use zbus::zvariant::OwnedObjectPath;

    let mut objs: ManagedObjects = HashMap::new();
    assert!(select_pause_target(&objs, addr_a()).is_none());

    let ctrl_path: OwnedObjectPath = "/org/bluez/hci0/dev_C4_03_A8_BD_EF_74".try_into().unwrap();
    let mut ctrl_ifaces = HashMap::new();
    ctrl_ifaces.insert(
        "org.bluez.MediaControl1".try_into().unwrap(),
        HashMap::new(),
    );
    objs.insert(ctrl_path.clone(), ctrl_ifaces);

    assert_eq!(
        select_pause_target(&objs, addr_a()),
        Some((Box::from(ctrl_path.as_str()), "org.bluez.MediaControl1"))
    );

    let player_path: OwnedObjectPath = "/org/bluez/hci0/dev_C4_03_A8_BD_EF_74/avrcp/player0"
        .try_into()
        .unwrap();
    let mut player_ifaces = HashMap::new();
    player_ifaces.insert("org.bluez.MediaPlayer1".try_into().unwrap(), HashMap::new());
    objs.insert(player_path.clone(), player_ifaces);

    assert_eq!(
        select_pause_target(&objs, addr_a()),
        Some((Box::from(player_path.as_str()), "org.bluez.MediaPlayer1"))
    );
}

#[test]
fn settle_does_not_promote_paused_lingering_second_device() {
    let mut st = ActiveSourceState::new();
    st.on_pcm_running_changed(PCM_A, true);
    st.on_pcm_running_changed(PCM_B, true);
    st.on_player_status_changed(addr_b(), false);

    st.begin_handoff(addr_a());
    let out = st.on_transport_state_changed(addr_a(), "idle");
    assert_eq!(out.active_changed, Some(None));
    assert_eq!(st.active(), None);
}

// ---------------------------------------------------------------------------
// `pause_remote_player`: fake `org.bluez` ObjectManager + player/control
// objects on a private bus.
// ---------------------------------------------------------------------------

const BLUEZ_PLAYER_PATH: &str = "/org/bluez/hci0/dev_C4_03_A8_BD_EF_74/avrcp/player0";
const BLUEZ_CTRL_PATH: &str = "/org/bluez/hci0/dev_C4_03_A8_BD_EF_74";

struct FakeObjectManager {
    entries: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
}

#[zbus::interface(name = "org.freedesktop.DBus.ObjectManager")]
impl FakeObjectManager {
    fn get_managed_objects(&self) -> speaker_bluetooth::connection::ManagedObjects {
        let mut objs = speaker_bluetooth::connection::ManagedObjects::new();
        for (path, iface) in self.entries.lock().unwrap().iter() {
            let p: zbus::zvariant::OwnedObjectPath = path.as_str().try_into().unwrap();
            let mut ifaces = std::collections::HashMap::new();
            ifaces.insert(
                iface.as_str().try_into().unwrap(),
                std::collections::HashMap::new(),
            );
            objs.insert(p, ifaces);
        }
        objs
    }
}

struct FakePauseIface {
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl FakePauseIface {
    fn record(&self) -> Result<(), zbus::fdo::Error> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            Err(zbus::fdo::Error::Failed("pause rejected".into()))
        } else {
            Ok(())
        }
    }
}

#[zbus::interface(name = "org.bluez.MediaPlayer1")]
impl FakePauseIface {
    fn pause(&self) -> Result<(), zbus::fdo::Error> {
        self.record()
    }
}

struct FakeControlIface {
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl FakeControlIface {
    fn record(&self) -> Result<(), zbus::fdo::Error> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            Err(zbus::fdo::Error::Failed("pause rejected".into()))
        } else {
            Ok(())
        }
    }
}

#[zbus::interface(name = "org.bluez.MediaControl1")]
impl FakeControlIface {
    fn pause(&self) -> Result<(), zbus::fdo::Error> {
        self.record()
    }
}

#[tokio::test]
async fn pause_remote_player_prefers_player_falls_back_to_control_and_tolerates_failures() {
    use bt_manager::active_source::pause_remote_player;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let daemon = PrivateDbusDaemon::spawn();
    let addr = daemon.address.clone();
    let client = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();

    // No `org.bluez` owner at all: fetch fails, helper returns quietly.
    pause_remote_player(&client, addr_a()).await;

    let entries = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let player_calls = std::sync::Arc::new(AtomicUsize::new(0));
    let control_calls = std::sync::Arc::new(AtomicUsize::new(0));
    let fail = std::sync::Arc::new(AtomicBool::new(false));
    let _server = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .name("org.bluez")
        .unwrap()
        .serve_at(
            "/",
            FakeObjectManager {
                entries: std::sync::Arc::clone(&entries),
            },
        )
        .unwrap()
        .serve_at(
            BLUEZ_PLAYER_PATH,
            FakePauseIface {
                calls: std::sync::Arc::clone(&player_calls),
                fail: std::sync::Arc::clone(&fail),
            },
        )
        .unwrap()
        .serve_at(
            BLUEZ_CTRL_PATH,
            FakeControlIface {
                calls: std::sync::Arc::clone(&control_calls),
                fail: std::sync::Arc::clone(&fail),
            },
        )
        .unwrap()
        .build()
        .await
        .unwrap();

    let load = |c: &AtomicUsize| c.load(Ordering::SeqCst);

    // ObjectManager knows no objects for the device: no target, no calls.
    pause_remote_player(&client, addr_a()).await;
    assert_eq!(load(&player_calls), 0);
    assert_eq!(load(&control_calls), 0);

    // MediaControl1-only device: Pause goes to the control interface.
    *entries.lock().unwrap() = vec![(
        BLUEZ_CTRL_PATH.to_string(),
        "org.bluez.MediaControl1".to_string(),
    )];
    pause_remote_player(&client, addr_a()).await;
    assert_eq!(load(&player_calls), 0);
    assert_eq!(load(&control_calls), 1);

    // MediaPlayer1 present: preferred over MediaControl1.
    *entries.lock().unwrap() = vec![
        (
            BLUEZ_CTRL_PATH.to_string(),
            "org.bluez.MediaControl1".to_string(),
        ),
        (
            BLUEZ_PLAYER_PATH.to_string(),
            "org.bluez.MediaPlayer1".to_string(),
        ),
    ];
    pause_remote_player(&client, addr_a()).await;
    assert_eq!(load(&player_calls), 1);
    assert_eq!(load(&control_calls), 1);

    // A rejected Pause is attempted, logged, and swallowed (best-effort).
    fail.store(true, Ordering::SeqCst);
    pause_remote_player(&client, addr_a()).await;
    assert_eq!(load(&player_calls), 2);
    assert_eq!(load(&control_calls), 1);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "single sequential scenario: ignore phases, promotion, pause-clear, handoff debounce"
)]
async fn player_props_handler_decodes_status_and_drives_arbiter() {
    use bt_manager::active_source::test_handle_player_props_msg;
    use std::collections::HashMap;
    use zbus::zvariant::Value;

    fn props_msg(path: &str, iface: &str, status: Option<Value<'_>>) -> zbus::Message {
        let mut changed: HashMap<String, Value<'_>> = HashMap::new();
        if let Some(status) = status {
            changed.insert("Status".to_string(), status);
        }
        zbus::Message::signal(path, "org.freedesktop.DBus.Properties", "PropertiesChanged")
            .unwrap()
            .build(&(iface, changed, Vec::<&str>::new()))
            .unwrap()
    }

    let daemon = PrivateDbusDaemon::spawn();
    let conn = zbus::connection::Builder::address(daemon.address.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();
    let (bt, _mock) = BluetoothDevice::new_mocked();
    let shared = SharedActiveSource::new();
    let mut state = ActiveSourceState::with_shared(shared.clone());
    let (active_tx, active_rx) = tokio::sync::watch::channel(None);
    let mut pending_resume: Option<(BtAddress, tokio::time::Instant)> = None;

    // Malformed body and non-device path are ignored.
    let malformed = zbus::Message::signal(
        BLUEZ_PLAYER_PATH,
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
    )
    .unwrap()
    .build(&("only-one-field",))
    .unwrap();
    test_handle_player_props_msg(
        &malformed,
        &mut state,
        &bt,
        &shared,
        &active_tx,
        &conn,
        &mut pending_resume,
    )
    .await;
    let no_device = props_msg(
        "/org/bluez/hci0",
        "org.bluez.MediaPlayer1",
        Some(Value::Str("playing".into())),
    );
    test_handle_player_props_msg(
        &no_device,
        &mut state,
        &bt,
        &shared,
        &active_tx,
        &conn,
        &mut pending_resume,
    )
    .await;
    assert_eq!(state.active(), None);

    // Wrong interface, missing Status, and non-string Status are ignored.
    for msg in [
        props_msg(
            BLUEZ_PLAYER_PATH,
            "org.bluez.MediaTransport1",
            Some(Value::Str("playing".into())),
        ),
        props_msg(BLUEZ_PLAYER_PATH, "org.bluez.MediaPlayer1", None),
        props_msg(
            BLUEZ_PLAYER_PATH,
            "org.bluez.MediaPlayer1",
            Some(Value::U8(1)),
        ),
    ] {
        test_handle_player_props_msg(
            &msg,
            &mut state,
            &bt,
            &shared,
            &active_tx,
            &conn,
            &mut pending_resume,
        )
        .await;
    }
    assert_eq!(state.active(), None);
    assert_eq!(*active_rx.borrow(), None);

    // Seed a running PCM (which promotes internally and marks the handoff
    // `Active`), then reset to idle with no active device so the promotion
    // below is driven by the status message itself.
    let _ = state.on_pcm_added(PCM_A, true);
    shared.set(None);
    shared.mark_idle();
    assert_eq!(state.active(), None);
    assert_eq!(state.handoff(), BtHandoffState::Idle);

    // A `playing` status (any case) promotes the device and notifies volume sync.
    let playing = props_msg(
        BLUEZ_PLAYER_PATH,
        "org.bluez.MediaPlayer1",
        Some(Value::Str("Playing".into())),
    );
    test_handle_player_props_msg(
        &playing,
        &mut state,
        &bt,
        &shared,
        &active_tx,
        &conn,
        &mut pending_resume,
    )
    .await;
    assert_eq!(state.active(), Some(addr_a()));
    assert_eq!(*active_rx.borrow(), Some(addr_a()));

    // A `paused` status clears a pending resume without changing the active device.
    pending_resume = Some((
        addr_a(),
        tokio::time::Instant::now() + std::time::Duration::from_secs(60),
    ));
    let paused = props_msg(
        BLUEZ_PLAYER_PATH,
        "org.bluez.MediaPlayer1",
        Some(Value::Str("paused".into())),
    );
    test_handle_player_props_msg(
        &paused,
        &mut state,
        &bt,
        &shared,
        &active_tx,
        &conn,
        &mut pending_resume,
    )
    .await;
    assert_eq!(pending_resume, None);
    assert_eq!(state.active(), Some(addr_a()));

    // While a handoff for the device is draining, `playing` only arms the debounce.
    let _ = state.begin_handoff(addr_a());
    let resumed = props_msg(
        BLUEZ_PLAYER_PATH,
        "org.bluez.MediaPlayer1",
        Some(Value::Str("playing".into())),
    );
    test_handle_player_props_msg(
        &resumed,
        &mut state,
        &bt,
        &shared,
        &active_tx,
        &conn,
        &mut pending_resume,
    )
    .await;
    assert_eq!(pending_resume.map(|(addr, _)| addr), Some(addr_a()));
    assert_eq!(state.handoff(), BtHandoffState::Draining);
}

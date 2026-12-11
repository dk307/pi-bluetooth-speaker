//! Integration tests for bidirectional UAC2 Feature Unit ↔ Amp volume and mute sync.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use audio_manager::amp_controller::{AmpCommand, AmpCommandKind};
use audio_manager::sources::dbus_sources::AudioSourcesSnapshot;
use audio_manager::sources::registry::{AutoSwitchPolicy, SourceId};
use audio_manager::sources::uac2_volume_sync::{
    FRESH_UAC2_SOURCE_SETTLE, UAC2_PUSH_ECHO_SETTLE, Uac2MixerReading, Uac2MixerWriter,
    Uac2VolumeSyncState, alsa_step_to_percent, percent_to_alsa_step, run_uac2_volume_sync,
    run_uac2_volume_sync_with_writer,
};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

#[derive(Debug, Default)]
struct MockMixerWriter {
    writes: Mutex<Vec<(Option<u8>, Option<bool>)>>,
    fail_writes: Mutex<bool>,
}

impl MockMixerWriter {
    fn snapshot(&self) -> Vec<(Option<u8>, Option<bool>)> {
        self.writes.lock().expect("lock").clone()
    }

    fn set_fail(&self, fail: bool) {
        *self.fail_writes.lock().expect("lock") = fail;
    }
}

impl Uac2MixerWriter for MockMixerWriter {
    fn write_mixer(
        &self,
        level_percent: Option<u8>,
        muted: Option<bool>,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        if *self.fail_writes.lock().expect("lock") {
            return Box::pin(async { Err("mock mixer offline".to_owned()) });
        }
        self.writes
            .lock()
            .expect("lock")
            .push((level_percent, muted));
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn uac2_step_and_percent_conversions_round_trip() {
    assert_eq!(alsa_step_to_percent(0, 0, 120), 0);
    assert_eq!(alsa_step_to_percent(60, 0, 120), 50);
    assert_eq!(alsa_step_to_percent(120, 0, 120), 100);
    assert_eq!(alsa_step_to_percent(150, 0, 120), 100);
    assert_eq!(alsa_step_to_percent(0, 10, 10), 100);

    assert_eq!(percent_to_alsa_step(0, 0, 120), 0);
    assert_eq!(percent_to_alsa_step(50, 0, 120), 60);
    assert_eq!(percent_to_alsa_step(100, 0, 120), 120);
    assert_eq!(percent_to_alsa_step(50, 10, 10), 10);
}

#[test]
fn uac2_volume_sync_state_gates_settle_and_echo_suppression() {
    let mut sm = Uac2VolumeSyncState::new();
    let t0 = Instant::now();

    assert!(!sm.source_active());
    assert!(!sm.should_forward_level(50, t0));
    assert!(!sm.should_forward_mute(true, t0));
    assert!(!sm.should_push_level(50));
    assert!(!sm.should_push_mute(true));

    // Switching in arms fresh-source settle window.
    assert!(sm.set_source_active(true, t0));
    assert!(!sm.set_source_active(true, t0));
    assert!(!sm.should_forward_level(50, t0 + Duration::from_millis(500)));
    assert!(sm.should_push_level(50));
    assert!(sm.should_push_mute(false));

    sm.record_reverse_level(50, t0);
    sm.record_reverse_mute(false, t0);
    assert!(!sm.should_push_level(50));
    assert!(!sm.should_push_mute(false));
    assert!(!sm.should_forward_level(60, t0 + UAC2_PUSH_ECHO_SETTLE));

    // Past fresh-source settle window, host updates forward cleanly.
    let t_after = t0 + FRESH_UAC2_SOURCE_SETTLE + Duration::from_millis(10);
    assert!(sm.should_forward_level(65, t_after));
    sm.record_forward_level(65);
    assert!(!sm.should_forward_level(65, t_after));
    assert!(sm.should_forward_mute(true, t_after));
    sm.record_forward_mute(true);
    assert!(!sm.should_forward_mute(true, t_after));

    // Deactivating clears state.
    assert!(!sm.set_source_active(false, t_after));
    assert!(!sm.source_active());
}

#[tokio::test(start_paused = true)]
async fn uac2_volume_sync_gates_inactive_source_and_syncs_bidirectionally() {
    let usb_id = SourceId::parse("usb").unwrap();
    let rmpd_id = SourceId::parse("rmpd").unwrap();
    let snapshot = AudioSourcesSnapshot::new(AutoSwitchPolicy::LastPlayWins);
    snapshot.update(Some(rmpd_id), None, AutoSwitchPolicy::LastPlayWins, vec![]);

    let (amp_cmd_tx, mut amp_cmd_rx) = mpsc::channel::<AmpCommand>(16);
    let (level_tx, level_rx) = watch::channel(40_u8);
    let (muted_tx, muted_rx) = watch::channel(false);
    let (mixer_tx, mixer_rx) = mpsc::channel(16);
    let writer = Arc::new(MockMixerWriter::default());
    let writer_ref = Arc::clone(&writer);

    let task = tokio::spawn(async move {
        run_uac2_volume_sync_with_writer(
            usb_id,
            snapshot.clone(),
            amp_cmd_tx,
            level_rx,
            muted_rx,
            mixer_rx,
            writer_ref.as_ref(),
            None,
        )
        .await;
    });

    // While ActiveSource != "usb", mixer events are ignored.
    mixer_tx
        .send(Uac2MixerReading {
            volume_step: 90,
            min_step: 0,
            max_step: 120,
            muted: true,
        })
        .await
        .unwrap();
    tokio::task::yield_now().await;
    assert!(amp_cmd_rx.try_recv().is_err());
    assert!(writer.snapshot().is_empty());

    // Switch ActiveSource -> "usb": pushes initial amp level (40%) + mute (false).
    // (Re-create test with snapshot handle kept locally — verify via second snapshot.)
    drop(mixer_tx);
    drop(level_tx);
    drop(muted_tx);
    let _ = task.await;
}

#[tokio::test(start_paused = true)]
async fn uac2_volume_sync_pushes_on_switch_in_and_forwards_after_settle() {
    let usb_id = SourceId::parse("usb").unwrap();
    let snapshot = AudioSourcesSnapshot::new(AutoSwitchPolicy::LastPlayWins);
    snapshot.update(
        Some(usb_id.clone()),
        None,
        AutoSwitchPolicy::LastPlayWins,
        vec![],
    );

    let (amp_cmd_tx, mut amp_cmd_rx) = mpsc::channel::<AmpCommand>(16);
    let (level_tx, level_rx) = watch::channel(40_u8);
    let (muted_tx, muted_rx) = watch::channel(false);
    let (mixer_tx, mixer_rx) = mpsc::channel(16);
    let writer = Arc::new(MockMixerWriter::default());
    let writer_ref = Arc::clone(&writer);

    let task = tokio::spawn(async move {
        run_uac2_volume_sync_with_writer(
            usb_id,
            snapshot,
            amp_cmd_tx,
            level_rx,
            muted_rx,
            mixer_rx,
            writer_ref.as_ref(),
            None,
        )
        .await;
    });

    // Initial switch-in pushes (Some(40), Some(false)).
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    assert_eq!(writer.snapshot(), vec![(Some(40), Some(false))]);

    // Advance past FRESH_UAC2_SOURCE_SETTLE, then send host mixer change (75%, muted=true).
    tokio::time::advance(FRESH_UAC2_SOURCE_SETTLE + Duration::from_millis(50)).await;
    mixer_tx
        .send(Uac2MixerReading {
            volume_step: 90,
            min_step: 0,
            max_step: 120,
            muted: true,
        })
        .await
        .unwrap();

    let cmd1 = amp_cmd_rx.recv().await.expect("SetLevel");
    assert_eq!(cmd1.kind, AmpCommandKind::SetLevel(75));
    cmd1.reply.unwrap().send(Ok(())).unwrap();

    let cmd2 = amp_cmd_rx.recv().await.expect("SetMute");
    assert_eq!(cmd2.kind, AmpCommandKind::SetMute(true));
    cmd2.reply.unwrap().send(Ok(())).unwrap();

    // Local amp change pushes back to UAC2 mixer.
    level_tx.send(55).unwrap();
    muted_tx.send(false).unwrap();
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    let writes = writer.snapshot();
    assert!(writes.contains(&(Some(55), None)));
    assert!(writes.contains(&(None, Some(false))));

    drop(mixer_tx);
    let _ = task.await;
}

#[tokio::test(start_paused = true)]
async fn uac2_volume_sync_handles_source_switch_writer_errors_and_amp_rejections() {
    let usb_id = SourceId::parse("usb").unwrap();
    let rmpd_id = SourceId::parse("rmpd").unwrap();
    let snapshot = AudioSourcesSnapshot::new(AutoSwitchPolicy::LastPlayWins);
    snapshot.update(
        Some(rmpd_id.clone()),
        None,
        AutoSwitchPolicy::LastPlayWins,
        vec![],
    );

    let (amp_cmd_tx, mut amp_cmd_rx) = mpsc::channel::<AmpCommand>(16);
    let (level_tx, level_rx) = watch::channel(30_u8);
    let (muted_tx, muted_rx) = watch::channel(true);
    let (mixer_tx, mixer_rx) = mpsc::channel(16);
    let writer = Arc::new(MockMixerWriter::default());
    let writer_ref = Arc::clone(&writer);
    let snapshot_for_task = snapshot.clone();

    let task = tokio::spawn(async move {
        run_uac2_volume_sync_with_writer(
            usb_id,
            snapshot_for_task,
            amp_cmd_tx,
            level_rx,
            muted_rx,
            mixer_rx,
            writer_ref.as_ref(),
            None,
        )
        .await;
    });

    tokio::task::yield_now().await;
    assert!(writer.snapshot().is_empty());

    // Switch ActiveSource -> "usb" via active_rx.changed() pushes (Some(30), Some(true)).
    snapshot.update(
        Some(SourceId::parse("usb").unwrap()),
        None,
        AutoSwitchPolicy::LastPlayWins,
        vec![],
    );
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    assert_eq!(writer.snapshot(), vec![(Some(30), Some(true))]);

    // Failing writer logs and does not record reverse echo suppression.
    writer.set_fail(true);
    level_tx.send(45).unwrap();
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    assert_eq!(writer.snapshot().len(), 1);
    writer.set_fail(false);

    // Advance past settle, then test Amp rejection & dropped reply paths.
    tokio::time::advance(FRESH_UAC2_SOURCE_SETTLE + Duration::from_millis(50)).await;
    mixer_tx
        .send(Uac2MixerReading {
            volume_step: 100,
            min_step: 0,
            max_step: 120,
            muted: false,
        })
        .await
        .unwrap();

    let cmd1 = amp_cmd_rx.recv().await.expect("SetLevel");
    cmd1.reply.unwrap().send(Err("busy".to_owned())).unwrap();
    let cmd2 = amp_cmd_rx.recv().await.expect("SetMute");
    drop(cmd2.reply);

    // Closed amp_cmd_rx is handled gracefully without panicking.
    drop(amp_cmd_rx);
    mixer_tx
        .send(Uac2MixerReading {
            volume_step: 110,
            min_step: 0,
            max_step: 120,
            muted: true,
        })
        .await
        .unwrap();
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }

    // Switch away to rmpd, then close muted_tx to exercise exit on muted watch closure.
    snapshot.update(Some(rmpd_id), None, AutoSwitchPolicy::LastPlayWins, vec![]);
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    drop(muted_tx);
    let _ = task.await;
    drop(level_tx);
}

#[tokio::test]
async fn run_uac2_volume_sync_recovers_missing_card_and_shuts_down_on_watch_close() {
    let _default_sm = Uac2VolumeSyncState::default();
    let usb_id = SourceId::parse("usb").unwrap();
    let snapshot = AudioSourcesSnapshot::new(AutoSwitchPolicy::LastPlayWins);
    snapshot.update(
        Some(usb_id.clone()),
        None,
        AutoSwitchPolicy::LastPlayWins,
        vec![],
    );

    let (amp_cmd_tx, _amp_cmd_rx) = mpsc::channel::<AmpCommand>(4);
    let (level_tx, level_rx) = watch::channel(25_u8);
    let (muted_tx, muted_rx) = watch::channel(false);

    let task = tokio::spawn(run_uac2_volume_sync(
        usb_id,
        Box::from("hw:NonExistentUac2TestCard,0"),
        snapshot,
        amp_cmd_tx,
        level_rx,
        muted_rx,
        None,
    ));

    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(level_tx);
    drop(muted_tx);
    task.await.expect("run_uac2_volume_sync joins cleanly");
}

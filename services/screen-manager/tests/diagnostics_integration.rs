//! Integration tests for the Device Diagnostics UI, controller, and live worker.

use std::sync::Arc;
use std::time::Duration;

use diagnostics::{
    DiagnosticsAction, DiagnosticsBackend, EncoderTelemetry, HealthStatus, LightTelemetry,
    MockDiagnosticsBackend, SubsystemId,
};
use screen_manager::ui::{
    AppShell, CachedLightAdapter, DiagnosticsCommand, DiagnosticsUiUpdate, Framebuffer, MainWindow,
    ScreenEncoderAdapter, run_diagnostics_loop, spawn_diagnostics_worker,
};
use slint::Model;
use speaker_hardware::{EncoderDevice, RotationDirection};
use tokio::sync::{Notify, mpsc as tokio_mpsc};

fn test_shell() -> AppShell {
    let fb = Framebuffer::new_mocked().0;
    let _fb_win = fb.init_platform().expect("init_platform");
    let window = MainWindow::new().expect("MainWindow::new");
    AppShell::new(window)
}

#[test]
fn cached_light_adapter_updates_from_brightness_snapshots() {
    let adapter = CachedLightAdapter::new();
    let initial = adapter.read_light();
    assert_eq!(initial.health, HealthStatus::Unavailable);

    adapter.update(Some(142.5), true, 70);
    let ok = adapter.read_light();
    assert_eq!(ok.health, HealthStatus::Healthy);
    assert_eq!(ok.lux, Some(142.5));
    assert!(ok.auto_brightness);
    assert_eq!(ok.backlight_percent, Some(70));

    adapter.update(None, true, 40);
    let unavail = adapter.read_light();
    assert_eq!(unavail.health, HealthStatus::Unavailable);
    assert_eq!(unavail.backlight_percent, Some(40));

    adapter.update(None, false, 40);
    let manual = adapter.read_light();
    assert_eq!(manual.health, HealthStatus::Healthy);
    assert_eq!(manual.backlight_percent, Some(40));
}

#[test]
fn screen_encoder_adapter_reads_mocked_and_none() {
    let none_adapter = ScreenEncoderAdapter::new(None);
    assert_eq!(
        none_adapter.read_encoder().health,
        HealthStatus::Unavailable
    );
    assert!(!none_adapter.run_led_test().success);

    let (enc, enc_ctrl) = EncoderDevice::new_mocked();
    enc_ctrl.simulate_rotation(RotationDirection::Clockwise, 3);
    enc_ctrl.set_switch_pressed(true);
    let adapter = ScreenEncoderAdapter::new(Some(enc));
    let diag = adapter.read_encoder();
    assert_eq!(diag.health, HealthStatus::Healthy);
    assert_eq!(diag.cw_count, 3);
    assert_eq!(diag.press_count, 1);
    assert!(diag.switch_pressed);

    assert!(adapter.run_led_test().success);

    enc_ctrl.set_fault(Some("GPIO read fault".into()));
    let err_diag = adapter.read_encoder();
    assert_eq!(err_diag.health, HealthStatus::Error);
    assert!(err_diag.error.is_some());
    assert!(!adapter.run_led_test().success);
}

#[test]
fn shell_opens_drills_down_and_closes_diagnostics() {
    let shell = test_shell();
    let mock = Arc::new(MockDiagnosticsBackend::new());
    let notify = Arc::new(Notify::new());
    let (cmd_tx, ui_rx) = spawn_diagnostics_worker(mock, notify);
    shell.wire_diagnostics(cmd_tx, ui_rx);

    let w = shell.window();
    w.invoke_open_diagnostics();
    assert!(w.get_diagnostics_open());

    // Wait briefly for the worker thread to publish the initial snapshot.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        shell.drain_diagnostics_updates();
        if w.get_diag_summaries().row_count() == 5 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(w.get_diag_summaries().row_count(), 5);
    assert_eq!(w.get_diag_updated_at().as_str(), "12:00:00");

    // Drill down into Amp and verify detail rows project immediately.
    w.set_diag_selected_subsystem(SubsystemId::Amp.key().into());
    w.set_diag_selected_title(SubsystemId::Amp.title().into());
    w.invoke_diagnostics_subsystem_selected(SubsystemId::Amp.key().into());
    assert!(w.get_diag_detail_rows().row_count() >= 5);

    // Trigger action and wait for ActionFinished + refreshed snapshot.
    w.invoke_diagnostics_run_action(DiagnosticsAction::ClearAmpFaults.key().into());
    let action_deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < action_deadline {
        shell.drain_diagnostics_updates();
        if !w.get_diag_action_busy()
            && w.get_diag_status_banner().as_str() == "Amplifier faults cleared"
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!w.get_diag_action_busy());
    assert!(!w.get_diag_status_is_error());
    assert_eq!(
        w.get_diag_status_banner().as_str(),
        "Amplifier faults cleared"
    );

    w.invoke_close_diagnostics();
    assert!(!w.get_diagnostics_open());
    assert_eq!(w.get_diag_selected_subsystem().as_str(), "");
}

#[tokio::test]
async fn run_diagnostics_loop_pushes_on_encoder_notify_and_actions() {
    let mock = Arc::new(MockDiagnosticsBackend::new());
    let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel();
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let notify = Arc::new(Notify::new());

    let handle = tokio::spawn(run_diagnostics_loop(
        Arc::clone(&mock) as Arc<dyn DiagnosticsBackend>,
        cmd_rx,
        ui_tx,
        Arc::clone(&notify),
    ));

    cmd_tx
        .send(DiagnosticsCommand::SetActive(true))
        .expect("send SetActive");
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(matches!(
        ui_rx.try_recv(),
        Ok(DiagnosticsUiUpdate::Snapshot(_))
    ));

    // Mutate encoder count and trigger immediate live push via encoder_notify.
    mock.update_snapshot(|s| s.encoder.cw_count = 99);
    notify.notify_one();
    tokio::time::sleep(Duration::from_millis(30)).await;
    match ui_rx.try_recv() {
        Ok(DiagnosticsUiUpdate::Snapshot(snap)) => assert_eq!(snap.encoder.cw_count, 99),
        other => panic!("expected live snapshot on encoder notify, got {other:?}"),
    }

    cmd_tx
        .send(DiagnosticsCommand::RunAction(
            DiagnosticsAction::ResetDspClipped,
        ))
        .expect("send RunAction");
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(matches!(
        ui_rx.try_recv(),
        Ok(DiagnosticsUiUpdate::ActionFinished(out)) if out.success
    ));
    assert!(matches!(
        ui_rx.try_recv(),
        Ok(DiagnosticsUiUpdate::Snapshot(_))
    ));

    cmd_tx
        .send(DiagnosticsCommand::SetActive(false))
        .expect("send SetActive(false)");
    drop(cmd_tx);
    handle.await.expect("worker task finishes cleanly");
}

//! Device Diagnostics UI controller, Slint projection, and background worker.
//!
//! All D-Bus, WebSocket, sysfs, and procfs polling runs off the Slint render
//! thread on a dedicated worker thread hosting a `current_thread` Tokio
//! runtime (`M-NO-DBUS-ON-RENDER-THREAD`).

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use diagnostics::{
    ActionOutcome, DiagnosticsAction, DiagnosticsBackend, DiagnosticsSnapshot, EncoderDiag,
    EncoderTelemetry, HealthStatus, LightDiag, LightTelemetry, SubsystemId,
    light_diag_from_reading,
};
use slint::{ModelRc, SharedString, VecModel};
use speaker_hardware::encoder::{EncoderDevice, RgbColor};
use tokio::sync::{Notify, mpsc as tokio_mpsc};

use super::generated::{DiagDetailRow, DiagSummaryRow, MainWindow};

/// Live polling interval while the Diagnostics screen is open.
pub const DIAGNOSTICS_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Commands sent from Slint UI callbacks or hardware events to the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticsCommand {
    /// Enable or pause live polling.
    SetActive(bool),
    /// Trigger an immediate snapshot refresh.
    RefreshNow,
    /// Execute a safe troubleshooting action.
    RunAction(DiagnosticsAction),
}

/// Updates pushed from the diagnostics worker to the Slint UI thread.
#[derive(Debug, Clone, PartialEq)]
pub enum DiagnosticsUiUpdate {
    /// Fresh telemetry snapshot across all 7 subsystems.
    Snapshot(Box<DiagnosticsSnapshot>),
    /// Completion outcome of an interactive troubleshooting action.
    ActionFinished(ActionOutcome),
}

/// Pure UI-thread state for projecting diagnostics snapshots into Slint models.
#[derive(Debug, Default)]
pub struct DiagnosticsUiController {
    last_snapshot: Option<DiagnosticsSnapshot>,
}

impl DiagnosticsUiController {
    /// Applies an incoming [`DiagnosticsUiUpdate`] to the [`MainWindow`].
    pub fn apply_update(&mut self, window: &MainWindow, update: DiagnosticsUiUpdate) {
        match update {
            DiagnosticsUiUpdate::Snapshot(snapshot) => {
                Self::project_snapshot(window, &snapshot);
                self.last_snapshot = Some(*snapshot);
            }
            DiagnosticsUiUpdate::ActionFinished(outcome) => {
                window.set_diag_action_busy(false);
                window.set_diag_status_is_error(!outcome.success);
                window.set_diag_status_banner(SharedString::from(outcome.message.as_ref()));
            }
        }
    }

    /// Re-projects detail rows from the cached snapshot when a subsystem is selected.
    pub fn select_subsystem(&self, window: &MainWindow, subsystem_key: &str) {
        let Some(snapshot) = &self.last_snapshot else {
            return;
        };
        let Some(id) = SubsystemId::from_key(subsystem_key) else {
            return;
        };
        project_detail_rows(window, snapshot, id);
    }

    fn project_snapshot(window: &MainWindow, snapshot: &DiagnosticsSnapshot) {
        window.set_diag_updated_at(SharedString::from(snapshot.updated_at.as_ref()));

        let summaries: Vec<DiagSummaryRow> = snapshot
            .summaries()
            .into_iter()
            .map(|s| DiagSummaryRow {
                id: SharedString::from(s.id.key()),
                title: SharedString::from(s.title.as_ref()),
                summary: SharedString::from(s.summary.as_ref()),
                subtitle: SharedString::from(s.subtitle.as_ref()),
                badge_text: SharedString::from(s.health.label()),
                health_level: health_to_int(s.health),
            })
            .collect();
        window.set_diag_summaries(ModelRc::from(Rc::new(VecModel::from(summaries))));

        let selected = window.get_diag_selected_subsystem();
        if let Some(id) = SubsystemId::from_key(selected.as_str()) {
            project_detail_rows(window, snapshot, id);
        }
    }
}

fn project_detail_rows(window: &MainWindow, snapshot: &DiagnosticsSnapshot, id: SubsystemId) {
    let rows: Vec<DiagDetailRow> = snapshot
        .detail_rows(id)
        .into_iter()
        .map(|r| DiagDetailRow {
            label: SharedString::from(r.label.as_ref()),
            value: SharedString::from(r.value.as_ref()),
            has_status: r.status.is_some(),
            health_level: r.status.map_or(0, health_to_int),
            is_header: r.is_header,
        })
        .collect();
    window.set_diag_detail_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
}

const fn health_to_int(status: HealthStatus) -> i32 {
    match status {
        HealthStatus::Healthy => 0,
        HealthStatus::Warning => 1,
        HealthStatus::Error => 2,
        HealthStatus::Unavailable => 3,
    }
}

/// Runs the async diagnostics worker loop (exported for integration tests).
pub async fn run_diagnostics_loop(
    backend: Arc<dyn DiagnosticsBackend>,
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<DiagnosticsCommand>,
    ui_tx: std_mpsc::Sender<DiagnosticsUiUpdate>,
    encoder_notify: Arc<Notify>,
) {
    let mut active = false;
    let mut tick = tokio::time::interval(DIAGNOSTICS_POLL_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        if !active {
            match cmd_rx.recv().await {
                Some(DiagnosticsCommand::SetActive(true)) => {
                    active = true;
                    let snap = backend.collect_snapshot().await;
                    let _ = ui_tx.send(DiagnosticsUiUpdate::Snapshot(Box::new(snap)));
                    tick.reset();
                }
                Some(DiagnosticsCommand::SetActive(false)) => {}
                Some(DiagnosticsCommand::RefreshNow) => {
                    let snap = backend.collect_snapshot().await;
                    let _ = ui_tx.send(DiagnosticsUiUpdate::Snapshot(Box::new(snap)));
                }
                Some(DiagnosticsCommand::RunAction(action)) => {
                    let outcome = backend.run_action(action).await;
                    let _ = ui_tx.send(DiagnosticsUiUpdate::ActionFinished(outcome));
                }
                None => break,
            }
            continue;
        }

        tokio::select! {
            _ = tick.tick() => {
                let snap = backend.collect_snapshot().await;
                let _ = ui_tx.send(DiagnosticsUiUpdate::Snapshot(Box::new(snap)));
            }
            () = encoder_notify.notified() => {
                let snap = backend.collect_snapshot().await;
                let _ = ui_tx.send(DiagnosticsUiUpdate::Snapshot(Box::new(snap)));
            }
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };
                match cmd {
                    DiagnosticsCommand::SetActive(false) => {
                        active = false;
                    }
                    DiagnosticsCommand::SetActive(true) | DiagnosticsCommand::RefreshNow => {
                        let snap = backend.collect_snapshot().await;
                        let _ = ui_tx.send(DiagnosticsUiUpdate::Snapshot(Box::new(snap)));
                        tick.reset();
                    }
                    DiagnosticsCommand::RunAction(action) => {
                        let outcome = backend.run_action(action).await;
                        let _ = ui_tx.send(DiagnosticsUiUpdate::ActionFinished(outcome));
                        let snap = backend.collect_snapshot().await;
                        let _ = ui_tx.send(DiagnosticsUiUpdate::Snapshot(Box::new(snap)));
                        tick.reset();
                    }
                }
            }
        }
    }
}

/// Spawns the dedicated diagnostics worker thread and returns its command/update channels.
#[must_use]
pub fn spawn_diagnostics_worker(
    backend: Arc<dyn DiagnosticsBackend>,
    encoder_notify: Arc<Notify>,
) -> (
    tokio_mpsc::UnboundedSender<DiagnosticsCommand>,
    std_mpsc::Receiver<DiagnosticsUiUpdate>,
) {
    let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel();
    let (ui_tx, ui_rx) = std_mpsc::channel();

    let spawn_res = std::thread::Builder::new()
        .name("diagnostics-worker".to_owned())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                tracing::error!("Failed to build Tokio runtime for diagnostics worker");
                return;
            };
            rt.block_on(run_diagnostics_loop(backend, cmd_rx, ui_tx, encoder_notify));
        });

    if let Err(e) = spawn_res {
        tracing::error!("Failed to spawn diagnostics worker thread: {e}");
    }

    (cmd_tx, ui_rx)
}

/// Spawns the live diagnostics worker thread, connecting `LiveDiagnosticsBackend`
/// inside the worker's own Tokio runtime so the UI render thread never blocks.
#[must_use]
pub fn spawn_live_diagnostics_worker(
    light: Arc<dyn LightTelemetry>,
    encoder: Arc<dyn EncoderTelemetry>,
    encoder_notify: Arc<Notify>,
) -> (
    tokio_mpsc::UnboundedSender<DiagnosticsCommand>,
    std_mpsc::Receiver<DiagnosticsUiUpdate>,
) {
    let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel();
    let (ui_tx, ui_rx) = std_mpsc::channel();

    let spawn_res = std::thread::Builder::new()
        .name("diagnostics-worker".to_owned())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                tracing::error!("Failed to build Tokio runtime for diagnostics worker");
                return;
            };
            rt.block_on(async move {
                let backend = Arc::new(
                    diagnostics::LiveDiagnosticsBackend::new(Some(light), Some(encoder)).await,
                );
                run_diagnostics_loop(backend, cmd_rx, ui_tx, encoder_notify).await;
            });
        });

    if let Err(e) = spawn_res {
        tracing::error!("Failed to spawn live diagnostics worker thread: {e}");
    }

    (cmd_tx, ui_rx)
}

/// Thread-safe cached light sensor telemetry updated by [`super::AppShell::apply_brightness`].
#[derive(Debug, Clone)]
pub struct CachedLightAdapter {
    state: Arc<Mutex<LightDiag>>,
}

impl Default for CachedLightAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl CachedLightAdapter {
    /// Creates a new adapter initialized to unavailable until the first brightness snapshot arrives.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(LightDiag {
                health: HealthStatus::Unavailable,
                lux: None,
                foot_candles: None,
                i2c_bus: 1,
                i2c_address: "0x23".into(),
                auto_brightness: false,
                backlight_percent: None,
                error: Some("Waiting for light sensor sample".into()),
            })),
        }
    }

    /// Updates the cached light telemetry from a `screen_brightness::BrightnessState` snapshot.
    pub fn update(&self, ambient_lux: Option<f32>, auto_brightness: bool, backlight_percent: u8) {
        let diag = match ambient_lux {
            Some(lux) => light_diag_from_reading(
                Ok(lux),
                1,
                "0x23",
                auto_brightness,
                Some(backlight_percent),
            ),
            None => LightDiag {
                health: if auto_brightness {
                    HealthStatus::Unavailable
                } else {
                    HealthStatus::Healthy
                },
                lux: None,
                foot_candles: None,
                i2c_bus: 1,
                i2c_address: "0x23".into(),
                auto_brightness,
                backlight_percent: Some(backlight_percent),
                error: auto_brightness.then(|| "Light sensor offline".into()),
            },
        };
        let mut guard = self.state.lock().unwrap_or_else(|p| {
            tracing::warn!("CachedLightAdapter mutex poisoned; recovering");
            p.into_inner()
        });
        *guard = diag;
    }
}

impl LightTelemetry for CachedLightAdapter {
    fn read_light(&self) -> LightDiag {
        self.state
            .lock()
            .unwrap_or_else(|p| {
                tracing::warn!("CachedLightAdapter mutex poisoned; recovering");
                p.into_inner()
            })
            .clone()
    }
}

/// Coordinates exclusive Diagnostics RGB LED sweeps with [`super::RotaryLedController`].
#[derive(Debug, Default)]
pub struct LedTestCoord {
    active: AtomicBool,
    generation: AtomicU64,
}

impl LedTestCoord {
    /// Creates a new idle test coordinator.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            generation: AtomicU64::new(0),
        }
    }

    /// Returns `true` while a Diagnostics LED sweep is in progress.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Returns the monotonic generation counter bumped whenever a sweep ends.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}

/// In-process EC12 rotary encoder telemetry and RGB LED test adapter.
#[derive(Debug, Clone)]
pub struct ScreenEncoderAdapter {
    device: Option<EncoderDevice>,
    led_test_coord: Arc<LedTestCoord>,
}

struct LedTestLease {
    coord: Arc<LedTestCoord>,
}

impl LedTestLease {
    fn acquire(coord: &Arc<LedTestCoord>) -> Self {
        coord.active.store(true, Ordering::Release);
        Self {
            coord: Arc::clone(coord),
        }
    }
}

impl Drop for LedTestLease {
    fn drop(&mut self) {
        self.coord.generation.fetch_add(1, Ordering::AcqRel);
        self.coord.active.store(false, Ordering::Release);
    }
}

impl ScreenEncoderAdapter {
    /// Creates an adapter wrapping the daemon's [`EncoderDevice`], if initialized.
    #[must_use]
    pub fn new(device: Option<EncoderDevice>) -> Self {
        Self::with_test_coord(device, Arc::new(LedTestCoord::new()))
    }

    /// Creates an adapter sharing `led_test_coord` with the status LED controller.
    #[must_use]
    pub const fn with_test_coord(
        device: Option<EncoderDevice>,
        led_test_coord: Arc<LedTestCoord>,
    ) -> Self {
        Self {
            device,
            led_test_coord,
        }
    }
}

impl EncoderTelemetry for ScreenEncoderAdapter {
    fn read_encoder(&self) -> EncoderDiag {
        let Some(dev) = &self.device else {
            return EncoderDiag {
                health: HealthStatus::Unavailable,
                cw_count: 0,
                ccw_count: 0,
                press_count: 0,
                release_count: 0,
                switch_pressed: false,
                led_color: "Off".into(),
                error: Some("Encoder not initialized".into()),
            };
        };
        match dev.read_status() {
            Ok(status) => EncoderDiag {
                health: HealthStatus::Healthy,
                cw_count: status.cw_count,
                ccw_count: status.ccw_count,
                press_count: status.press_count,
                release_count: status.release_count,
                switch_pressed: status.switch_pressed,
                led_color: status.led_color.to_string().into(),
                error: None,
            },
            Err(e) => EncoderDiag {
                health: HealthStatus::Error,
                cw_count: 0,
                ccw_count: 0,
                press_count: 0,
                release_count: 0,
                switch_pressed: false,
                led_color: "Unknown".into(),
                error: Some(e.summary().into()),
            },
        }
    }

    fn run_led_test(&self) -> ActionOutcome {
        let Some(dev) = &self.device else {
            return ActionOutcome {
                success: false,
                message: "Encoder not initialized".into(),
            };
        };
        let _lease = LedTestLease::acquire(&self.led_test_coord);
        let prev = dev.read_status().map_or(RgbColor::OFF, |s| s.led_color);
        for color in [RgbColor::RED, RgbColor::GREEN, RgbColor::BLUE, prev] {
            if let Err(e) = dev.set_leds(color) {
                return ActionOutcome {
                    success: false,
                    message: format!("LED test failed: {}", e.summary()).into(),
                };
            }
            std::thread::sleep(Duration::from_millis(180));
        }
        ActionOutcome {
            success: true,
            message: "RGB LED sweep complete".into(),
        }
    }
}

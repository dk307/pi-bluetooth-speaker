//! Boot-time service probes that feed the splash screen check log and
//! progress bar.
//!
//! Each check runs on its own worker thread and polls until its subsystem is
//! ready, the splash timeout expires, or cancellation is requested. Progress
//! (`0.0..=1.0`) and human-readable status lines flow back to the UI render
//! thread via [`BootCheckUpdate`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use speaker_bluetooth::BluetoothDevice;
use speaker_dsp::DspDevice;
use speaker_hardware::{AmpDevice, LightSensor, TempSensor};

/// Default poll interval between readiness retries for pending services.
pub const DEFAULT_PROBE_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Default hard cap for [`BootProbe::run_cancellable`] when no custom timeout
/// is configured.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

const CANCEL_SLEEP_SLICE: Duration = Duration::from_millis(20);

/// Identifies one splash-screen boot check; declaration order equals check order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootCheckId {
    /// Display panel / framebuffer scanout contract.
    Display,
    /// MA12070P I2S amplifier.
    Amp,
    /// `CamillaDSP` processing pipeline.
    Dsp,
    /// `AudioManager` D-Bus service (`org.speaker.AudioManager`).
    AudioManager,
    /// `BlueZ` Bluetooth stack and audio sink.
    Bluetooth,
    /// 1-Wire temperature and BH1750 ambient-light sensors.
    Sensors,
}

impl BootCheckId {
    /// All local, offline-capable checks in boot order.
    pub const ALL: [Self; 6] = [
        Self::Display,
        Self::Amp,
        Self::Dsp,
        Self::AudioManager,
        Self::Bluetooth,
        Self::Sensors,
    ];

    /// Human-readable check label shown at the start of the row text.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Display => "Display",
            Self::Amp => "I2S Amplifier",
            Self::Dsp => "CamillaDSP",
            Self::AudioManager => "Audio Manager",
            Self::Bluetooth => "Bluetooth Stack",
            Self::Sensors => "Sensors & Bus",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Outcome state of a single boot check row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootCheckStatus {
    /// Check is currently executing or waiting for a service.
    Running,
    /// Check completed successfully.
    Passed,
    /// Check failed; row text carries the failure detail.
    Failed,
}

/// One incremental splash check-log row update with normalized boot progress.
#[derive(Debug, Clone)]
pub struct BootCheckUpdate {
    /// Which check the update belongs to.
    pub id: BootCheckId,
    /// New outcome state of the check.
    pub status: BootCheckStatus,
    /// Single-line row text (step counter, label, and status/detail).
    pub text: Box<str>,
    /// Normalized overall boot progress in `0.0..=1.0`.
    pub progress: f32,
}

pub type ProbeFn = Box<dyn FnMut() -> Result<Box<str>, Box<str>> + Send>;

/// Concurrent set of boot probes executed by the splash screen.
pub struct BootProbe {
    probes: [ProbeFn; BootCheckId::ALL.len()],
    poll_interval: Duration,
    timeout: Duration,
}

impl std::fmt::Debug for BootProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BootProbe")
            .field("probe_count", &self.probes.len())
            .field("poll_interval", &self.poll_interval)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl BootProbe {
    /// Builds a boot probe set from exactly six injectable probe closures.
    #[must_use]
    pub fn from_probes(probes: [ProbeFn; BootCheckId::ALL.len()]) -> Self {
        Self {
            probes,
            poll_interval: DEFAULT_PROBE_POLL_INTERVAL,
            timeout: DEFAULT_PROBE_TIMEOUT,
        }
    }

    /// Overrides the retry poll interval and overall readiness timeout.
    #[must_use]
    pub const fn with_poll_config(mut self, poll_interval: Duration, timeout: Duration) -> Self {
        self.poll_interval = poll_interval;
        self.timeout = timeout;
        self
    }

    /// Builds the production probe set wired to real appliance hardware & services.
    #[must_use]
    pub fn real() -> Self {
        Self::from_probes([
            Box::new(|| Ok(probe_display())),
            Box::new(probe_amp),
            Box::new(probe_dsp),
            Box::new(probe_audio_manager),
            Box::new(probe_bluetooth),
            Box::new(probe_sensors),
        ])
    }

    /// Runs all probes concurrently until every check settles or the timeout expires.
    pub fn run(self, sink: &mut dyn FnMut(BootCheckUpdate)) {
        let cancel = AtomicBool::new(false);
        self.run_cancellable(&cancel, sink);
    }

    /// Runs all probes concurrently, polling pending services until they are
    /// ready, `cancel` is raised, or `self.timeout` expires.
    pub fn run_cancellable(self, cancel: &AtomicBool, sink: &mut dyn FnMut(BootCheckUpdate)) {
        let total = BootCheckId::ALL.len();
        let total_f32 = total as f32;
        let stop = Arc::new(AtomicBool::new(false));
        let start = Instant::now();
        tracing::info!(
            total,
            poll_interval_ms = self.poll_interval.as_millis() as u64,
            timeout_ms = self.timeout.as_millis() as u64,
            "Starting concurrent boot checks"
        );
        let (rx, mut handles) =
            spawn_probe_workers(self.probes, self.poll_interval, self.timeout, start, &stop);

        let mut settled = [false; BootCheckId::ALL.len()];
        let mut settled_count = 0usize;
        let mut waiting_cursor = 0usize;

        sink(BootCheckUpdate {
            id: BootCheckId::Display,
            status: BootCheckStatus::Running,
            text: format!("[0/{total}] Waiting for {} …", BootCheckId::Display.label()).into(),
            progress: 0.0,
        });

        let drain_deadline = self.timeout + Duration::from_millis(50);
        while settled_count < total && !cancel.load(Ordering::Relaxed) {
            let remaining = drain_deadline.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                break;
            }
            let wait = self.poll_interval.min(remaining);
            match rx.recv_timeout(wait) {
                Ok((id, result)) => {
                    if !settled[id.index()] {
                        settled[id.index()] = true;
                        settled_count += 1;
                    }
                    emit_settled_check(id, result, settled_count, total, start.elapsed(), sink);
                    // Join completed worker so any panic is surfaced (M-PANIC-ON-BUG).
                    if let Some((_, slot)) = handles.iter_mut().find(|(hid, _)| *hid == id)
                        && let Some(h) = slot.take()
                        && let Err(panic_payload) = h.join()
                    {
                        stop.store(true, Ordering::Relaxed);
                        std::panic::resume_unwind(panic_payload);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    reap_finished_panics(&mut handles);
                    if let Some(next_id) = next_pending(settled, &mut waiting_cursor) {
                        let progress = settled_count as f32 / total_f32;
                        tracing::debug!(
                            waiting_for = next_id.label(),
                            settled = settled_count,
                            total,
                            elapsed_ms = start.elapsed().as_millis() as u64,
                            "Still waiting on pending boot check"
                        );
                        sink(BootCheckUpdate {
                            id: next_id,
                            status: BootCheckStatus::Running,
                            text: format!(
                                "[{settled_count}/{total}] Waiting for {} …",
                                next_id.label()
                            )
                            .into(),
                            progress,
                        });
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        stop.store(true, Ordering::Relaxed);
        reap_finished_panics(&mut handles);
        finish_boot_run(settled, settled_count, start.elapsed(), cancel, sink);
    }
}

type ProbeResultMsg = (BootCheckId, Result<Box<str>, Box<str>>);
type WorkerSlot = (BootCheckId, Option<std::thread::JoinHandle<()>>);

fn finish_boot_run(
    settled: [bool; BootCheckId::ALL.len()],
    settled_count: usize,
    elapsed: Duration,
    cancel: &AtomicBool,
    sink: &mut dyn FnMut(BootCheckUpdate),
) {
    let total = BootCheckId::ALL.len();
    let elapsed_ms = elapsed.as_millis() as u64;
    if settled_count == total {
        tracing::info!(
            settled = settled_count,
            total,
            elapsed_ms,
            "All boot checks completed"
        );
    } else if cancel.load(Ordering::Relaxed) {
        tracing::info!(
            settled = settled_count,
            total,
            elapsed_ms,
            "Boot checks cancelled"
        );
    } else {
        tracing::warn!(
            settled = settled_count,
            total,
            elapsed_ms,
            "Boot checks timed out"
        );
        if let Some(id) = BootCheckId::ALL.into_iter().find(|id| !settled[id.index()]) {
            sink(BootCheckUpdate {
                id,
                status: BootCheckStatus::Failed,
                text: format!("[{settled_count}/{total}] {}: timed out", id.label()).into(),
                progress: 1.0,
            });
        }
    }
}

fn reap_finished_panics(handles: &mut [WorkerSlot]) {
    // Re-raise panics from workers that exited without sending a result
    // (M-PANIC-ON-BUG); genuinely hung workers stay detached.
    for (_, slot) in handles {
        if let Some(h) = slot.take()
            && h.is_finished()
            && let Err(panic_payload) = h.join()
        {
            std::panic::resume_unwind(panic_payload);
        }
    }
}

fn emit_settled_check(
    id: BootCheckId,
    result: Result<Box<str>, Box<str>>,
    settled_count: usize,
    total: usize,
    elapsed: Duration,
    sink: &mut dyn FnMut(BootCheckUpdate),
) {
    let progress = settled_count as f32 / total as f32;
    let elapsed_ms = elapsed.as_millis() as u64;
    let (status, detail) = match result {
        Ok(detail) => {
            tracing::info!(
                check = id.label(),
                settled = settled_count,
                total,
                elapsed_ms,
                detail = %detail,
                "Boot check passed"
            );
            (BootCheckStatus::Passed, detail)
        }
        Err(detail) => {
            tracing::warn!(
                check = id.label(),
                settled = settled_count,
                total,
                elapsed_ms,
                detail = %detail,
                "Boot check failed"
            );
            (BootCheckStatus::Failed, detail)
        }
    };
    sink(BootCheckUpdate {
        id,
        status,
        text: format!("[{settled_count}/{total}] {}: {detail}", id.label()).into(),
        progress,
    });
}

fn spawn_probe_workers(
    probes: [ProbeFn; BootCheckId::ALL.len()],
    poll_interval: Duration,
    timeout: Duration,
    start: Instant,
    stop: &Arc<AtomicBool>,
) -> (mpsc::Receiver<ProbeResultMsg>, Vec<WorkerSlot>) {
    let (tx, rx) = mpsc::channel::<ProbeResultMsg>();
    let mut handles = Vec::with_capacity(BootCheckId::ALL.len());
    for (id, mut probe) in BootCheckId::ALL.into_iter().zip(probes) {
        let tx_check = tx.clone();
        let stop_check = Arc::clone(stop);
        let handle = std::thread::Builder::new()
            .name(format!("boot-probe-{}", id.index()))
            .spawn(move || {
                let mut last_err: Box<str> = Box::from("cancelled before probe");
                loop {
                    if stop_check.load(Ordering::Relaxed) || start.elapsed() >= timeout {
                        let _ = tx_check.send((id, Err(last_err)));
                        return;
                    }
                    last_err = match probe() {
                        Ok(detail) => {
                            let _ = tx_check.send((id, Ok(detail)));
                            return;
                        }
                        Err(err) => err,
                    };
                    if stop_check.load(Ordering::Relaxed) || start.elapsed() >= timeout {
                        let _ = tx_check.send((id, Err(last_err)));
                        return;
                    }
                    sleep_cancellable(poll_interval, &stop_check);
                }
            });
        match handle {
            Ok(h) => handles.push((id, Some(h))),
            Err(err) => {
                let _ = tx.send((id, Err(format!("spawn failed: {err}").into())));
                handles.push((id, None));
            }
        }
    }
    (rx, handles)
}

fn next_pending(
    settled: [bool; BootCheckId::ALL.len()],
    cursor: &mut usize,
) -> Option<BootCheckId> {
    let len = BootCheckId::ALL.len();
    for offset in 0..len {
        let idx = (*cursor + offset) % len;
        if !settled[idx] {
            *cursor = (idx + 1) % len;
            return Some(BootCheckId::ALL[idx]);
        }
    }
    None
}

fn sleep_cancellable(duration: Duration, stop: &AtomicBool) {
    let mut remaining = duration;
    while !remaining.is_zero() && !stop.load(Ordering::Relaxed) {
        let slice = remaining.min(CANCEL_SLEEP_SLICE);
        std::thread::sleep(slice);
        remaining = remaining.saturating_sub(slice);
    }
}

#[must_use]
pub fn probe_display() -> Box<str> {
    Box::from("DSI 800x480 (Active)")
}

fn probe_amp() -> Result<Box<str>, Box<str>> {
    let device = AmpDevice::new().map_err(|e| e.summary().into_boxed_str())?;
    probe_amp_with(&device)
}

/// Formats the amplifier boot-check detail from an injected device handle.
///
/// Split out of [`probe_amp`] so integration tests can exercise the status
/// logic against `AmpDevice::new_mocked()` instead of live I2C ("Ensure
/// Hermetic Tests").
///
/// # Errors
///
/// Returns an error when the status read fails or live faults are present.
pub fn probe_amp_with(device: &AmpDevice) -> Result<Box<str>, Box<str>> {
    let status = device
        .read_status()
        .map_err(|e| e.summary().into_boxed_str())?;
    let live = status.live_errors.faults();
    if !live.is_empty() {
        return Err(format!("live faults: {}", status.live_errors.names_joined()).into());
    }
    Ok(format!(
        "mode: {} | latched faults: {}",
        status.pm_mon,
        status.latched_errors.faults().len()
    )
    .into())
}

fn probe_dsp() -> Result<Box<str>, Box<str>> {
    probe_dsp_with(&DspDevice::new())
}

/// Formats the `CamillaDSP` boot-check detail from an injected device handle.
///
/// Split out of [`probe_dsp`] so integration tests can exercise the status
/// logic against `DspDevice::new_mocked()` instead of a live `CamillaDSP`
/// connection ("Ensure Hermetic Tests").
///
/// # Errors
///
/// Returns an error when the status read fails, the `camilladsp` service is
/// not active yet, or the DSP engine is still starting / stalled.
pub fn probe_dsp_with(device: &DspDevice) -> Result<Box<str>, Box<str>> {
    let status = device
        .read_status()
        .map_err(|e| e.summary().into_boxed_str())?;
    if !status.service.is_active() {
        return Err(format!("service: {}", status.service.description()).into());
    }
    if !status.is_ready() {
        return Err(format!("state: {}", status.state.as_str()).into());
    }
    Ok(format!(
        "v{} | load: {:.1}% | buffer: {:.0}%",
        status.version.as_deref().unwrap_or("?"),
        status.processing_load,
        status.buffer_fill_percent()
    )
    .into())
}

fn check_audio_manager_owner() -> zbus::Result<bool> {
    let conn = zbus::blocking::Connection::system()?;
    let dbus = zbus::blocking::fdo::DBusProxy::new(&conn)?;
    let name: zbus::names::BusName<'_> = "org.speaker.AudioManager".try_into()?;
    Ok(dbus.name_has_owner(name)?)
}

fn probe_audio_manager() -> Result<Box<str>, Box<str>> {
    probe_audio_manager_with(|| {
        check_audio_manager_owner().map_err(|e| e.to_string().into_boxed_str())
    })
}

/// Formats the `AudioManager` boot-check detail from an ownership check.
///
/// Split out of [`probe_audio_manager`] for hermetic integration testing.
///
/// # Errors
///
/// Returns an error when the D-Bus query fails or the name is not owned.
pub fn probe_audio_manager_with(
    check_owner: impl FnOnce() -> Result<bool, Box<str>>,
) -> Result<Box<str>, Box<str>> {
    if !check_owner()? {
        return Err("D-Bus service not yet registered".into());
    }
    Ok("D-Bus ready".into())
}

fn probe_bluetooth() -> Result<Box<str>, Box<str>> {
    let device = BluetoothDevice::new_blocking().map_err(|e| e.summary().into_boxed_str())?;
    probe_bluetooth_with(&device)
}

/// Formats the Bluetooth boot-check detail from an injected device handle.
///
/// Split out of [`probe_bluetooth`] so integration tests can exercise the
/// status logic against `BluetoothDevice::new_mocked()` instead of live
/// D-Bus ("Ensure Hermetic Tests").
///
/// # Errors
///
/// Returns an error when the status query fails or the adapter is not
/// operational.
pub fn probe_bluetooth_with(device: &BluetoothDevice) -> Result<Box<str>, Box<str>> {
    let status = device.status().map_err(|e| e.summary().into_boxed_str())?;
    if !status.is_operational() {
        return Err("adapter not operational".into());
    }
    Ok(format!(
        "{} connected | {}",
        status.connected_count(),
        if status.is_streaming() {
            "streaming"
        } else {
            "idle"
        }
    )
    .into())
}

fn probe_sensors() -> Result<Box<str>, Box<str>> {
    let temp = TempSensor::new();
    let light = LightSensor::new().map_err(|e| e.summary().into_boxed_str())?;
    probe_sensors_with(&temp, &light)
}

/// Formats the temperature/light-sensor boot-check detail from injected
/// device handles.
///
/// Split out of [`probe_sensors`] so integration tests can exercise the
/// read-and-format logic against `TempSensor::new_mocked()` /
/// `LightSensor::new_mocked()` instead of live 1-Wire/I2C ("Ensure
/// Hermetic Tests").
///
/// # Errors
///
/// Returns an error when either sensor read fails.
pub fn probe_sensors_with(temp: &TempSensor, light: &LightSensor) -> Result<Box<str>, Box<str>> {
    let temperature = temp
        .read_primary_temperature()
        .map_err(|e| e.summary().into_boxed_str())?;
    let lux = light.read_lux().map_err(|e| e.summary().into_boxed_str())?;
    Ok(format!("{:.1} °C | {} lux", temperature.celsius(), lux).into())
}

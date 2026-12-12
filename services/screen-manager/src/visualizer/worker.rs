//! Dedicated low-priority `CamillaDSP` spectrum telemetry worker and 33 Hz UI frame stepper.

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use speaker_dsp::{
    DspDevice, LatestFrameSlot, SpectrumSnapshot, VisualizerSubscription,
    spectrum_subscription_for_rate,
};
use tokio::sync::mpsc;

pub use crate::config::VisualizerMode;
use crate::config::{LinearStyle, RadialStyle, SymmetryMode, VisualizerSettings};

use super::dsp_math::{
    AdaptiveWindowAgc, BallisticsParams, ERB_BAND_COUNT, ErbBandMapper, OrganicBallistics,
    SpatialSmoothingKind,
};

/// Interpolation window matching the 40 Hz `CamillaDSP` spectrum cadence (`25 ms`).
const DSP_INTERP_WINDOW_SECS: f32 = 0.025;
/// `20 * TAU` is an integer multiple of `2π` for all shader harmonics (`0.25, 0.4, 0.6, 0.8`),
/// keeping phase continuous while preserving sub-millisecond `f32` precision indefinitely.
const CLOCK_WRAP_SECS: f64 = 20.0 * std::f64::consts::TAU;

/// Output snapshot produced on each UI timer tick (`33 Hz` or `60 Hz`).
#[derive(Debug, Clone, PartialEq)]
pub struct VisualizerOutput {
    /// Smoothed 24-band ERB bar heights (`0.0..=1.0`).
    pub spectrum_bars: [f32; ERB_BAND_COUNT],
    /// 24-band peak-hold cap/ember positions (`0.0..=1.0`).
    pub spectrum_peaks: [f32; ERB_BAND_COUNT],
    /// Per-band peak ember opacity (`0.0..=1.0`) from age + bar-proximity fade.
    pub peak_alphas: [f32; ERB_BAND_COUNT],
    /// Slower-decaying 24-band echo ribbon heights (`0.0..=1.0`).
    pub echo_bars: [f32; ERB_BAND_COUNT],
    /// Low-mid percussive onset pulse (`0.0..=1.0`).
    pub beat_pulse: f32,
    /// Calm idle-breathing envelope (`0.0..=1.0`).
    pub idle_mix: f32,
    /// Continuous per-session animation clock in seconds (reset when opening/switching visualizer).
    pub elapsed_secs: f32,
    /// Accumulated ring rotation angle in radians (`0..2π`).
    pub rotation_rad: f32,
}

impl Default for VisualizerOutput {
    fn default() -> Self {
        Self {
            spectrum_bars: [0.0; ERB_BAND_COUNT],
            spectrum_peaks: [0.0; ERB_BAND_COUNT],
            peak_alphas: [0.0; ERB_BAND_COUNT],
            echo_bars: [0.0; ERB_BAND_COUNT],
            beat_pulse: 0.0,
            idle_mix: 0.0,
            elapsed_secs: 0.0,
            rotation_rad: 0.0,
        }
    }
}

enum WorkerCommand {
    SetActive { active: bool, max_rate_hz: f32 },
    Shutdown,
}

/// Coordinates the `Nice=15` `CamillaDSP` spectrum worker and UI-thread ballistics.
#[derive(Debug)]
pub struct VisualizerController {
    cmd_tx: mpsc::UnboundedSender<WorkerCommand>,
    worker_thread: Option<JoinHandle<()>>,
    spectrum_slot: Arc<LatestFrameSlot<SpectrumSnapshot>>,
    active: bool,
    force_60fps: bool,
    mode: VisualizerMode,
    settings: VisualizerSettings,
    erb_mapper: ErbBandMapper,
    agc: AdaptiveWindowAgc,
    organic: OrganicBallistics,
    prev_targets: [f32; ERB_BAND_COUNT],
    curr_targets: [f32; ERB_BAND_COUNT],
    target_arrived: Option<Instant>,
    last_agc_update: Option<Instant>,
    is_silent: bool,
    elapsed_secs: f64,
    rotation_rad: f32,
    last_tick: Option<Instant>,
}

impl VisualizerController {
    /// Spawns the low-priority spectrum worker thread for `dsp` (idle until `set_active_mode`).
    #[must_use]
    pub fn new(dsp: DspDevice) -> Self {
        let spectrum_slot = Arc::new(LatestFrameSlot::new());
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();

        let spectrum_slot_bg = Arc::clone(&spectrum_slot);
        let worker_thread = match std::thread::Builder::new()
            .name("visualizer-dsp".to_string())
            .spawn(move || {
                lower_current_thread_priority();
                run_worker_runtime(dsp, spectrum_slot_bg, cmd_rx);
            }) {
            Ok(handle) => Some(handle),
            Err(err) => {
                tracing::error!(error = %err, "Failed to spawn visualizer-dsp worker thread");
                None
            }
        };

        Self {
            cmd_tx,
            worker_thread,
            spectrum_slot,
            active: false,
            force_60fps: false,
            mode: VisualizerMode::default(),
            settings: VisualizerSettings::default(),
            erb_mapper: ErbBandMapper::new(),
            agc: AdaptiveWindowAgc::new(),
            organic: OrganicBallistics::new(),
            prev_targets: [0.0; ERB_BAND_COUNT],
            curr_targets: [0.0; ERB_BAND_COUNT],
            target_arrived: None,
            last_agc_update: None,
            is_silent: true,
            elapsed_secs: 0.0,
            rotation_rad: 0.0,
            last_tick: None,
        }
    }

    /// Updates the live shared DSP and per-visualizer settings.
    pub fn set_visualizer_settings(&mut self, settings: VisualizerSettings) {
        self.settings = settings;
    }

    /// Activates or deactivates spectrum streaming for `mode` at `40 Hz` or `60 Hz`.
    ///
    /// Passing `None` immediately unsubscribes (`StopSubscription`) so idle
    /// `CamillaDSP` overhead drops to zero. Switching between modes keeps the
    /// active stream open without reconnecting.
    pub fn set_active_mode(&mut self, mode: Option<VisualizerMode>, force_60fps: bool) {
        let next_active = mode.is_some();
        let mode_changed = mode.is_some_and(|m| m != self.mode);
        if let Some(m) = mode {
            self.mode = m;
        }
        let stream_changed =
            self.active != next_active || (next_active && self.force_60fps != force_60fps);
        if !stream_changed && !mode_changed {
            return;
        }
        self.active = next_active;
        self.force_60fps = force_60fps;
        self.last_tick = None;
        self.prev_targets = [0.0; ERB_BAND_COUNT];
        self.curr_targets = [0.0; ERB_BAND_COUNT];
        self.target_arrived = None;
        self.last_agc_update = None;
        self.is_silent = true;
        self.agc.reset();
        self.organic.reset();
        self.elapsed_secs = 0.0;
        self.rotation_rad = 0.0;
        let _ = self.spectrum_slot.take();
        if stream_changed {
            let max_rate_hz = if force_60fps { 60.0 } else { 40.0 };
            let _ = self.cmd_tx.send(WorkerCommand::SetActive {
                active: next_active,
                max_rate_hz,
            });
        }
    }

    /// Returns the currently active visualizer mode, if visible.
    #[must_use]
    pub const fn active_mode(&self) -> Option<VisualizerMode> {
        if self.active { Some(self.mode) } else { None }
    }

    /// Advances UI ballistics for the current frame and returns the latest display values.
    pub fn tick(&mut self, now: Instant) -> VisualizerOutput {
        if !self.active {
            return VisualizerOutput::default();
        }
        let dt = self
            .last_tick
            .map_or(Duration::from_millis(16), |prev| {
                now.saturating_duration_since(prev)
            })
            .min(Duration::from_millis(100));
        self.last_tick = Some(now);

        let (agc_mode, ballistics_params, rot_deg_s, beat_accent) = self.mode_ballistics_params();

        if let Some(spec) = self.spectrum_slot.take() {
            let agc_dt = self
                .last_agc_update
                .map_or(Duration::from_millis(25), |prev| {
                    now.saturating_duration_since(prev)
                })
                .clamp(Duration::from_millis(1), Duration::from_millis(250));
            self.last_agc_update = Some(now);

            let bands_db = self.erb_mapper.map_to_bands_db(
                &spec.frequencies,
                &spec.magnitudes,
                self.settings.tilt_db_per_oct(),
            );
            let (next_targets, is_silent) = self.agc.process(
                &bands_db,
                agc_dt,
                agc_mode,
                self.settings.silence_gate_dbfs(),
            );
            // Anchor prev_targets at the currently interpolated value so jittery
            // DSP arrivals never snap backward or forward.
            let pre_t = self.target_arrived.map_or(1.0, |arrived| {
                (now.saturating_duration_since(arrived).as_secs_f32() / DSP_INTERP_WINDOW_SECS)
                    .clamp(0.0, 1.0)
            });
            for (i, prev) in self.prev_targets.iter_mut().enumerate() {
                let a = *prev;
                let b = self.curr_targets[i];
                *prev = a + (b - a) * pre_t;
            }
            self.curr_targets = next_targets;
            self.target_arrived = Some(now);
            self.is_silent = is_silent;
        }

        // 1-frame linear target interpolation over the 25 ms (40 Hz) DSP cadence.
        let interp_t = self.target_arrived.map_or(1.0, |arrived| {
            (now.saturating_duration_since(arrived).as_secs_f32() / DSP_INTERP_WINDOW_SECS)
                .clamp(0.0, 1.0)
        });
        let mut interp_targets = [0.0_f32; ERB_BAND_COUNT];
        for (i, dst) in interp_targets.iter_mut().enumerate().take(ERB_BAND_COUNT) {
            let a = self.prev_targets[i];
            let b = self.curr_targets[i];
            *dst = a + (b - a) * interp_t;
        }

        let step =
            self.organic
                .step_with_params(&interp_targets, dt, ballistics_params, self.is_silent);

        let dt_secs = dt.as_secs_f32();
        self.elapsed_secs = (self.elapsed_secs + f64::from(dt_secs)).rem_euclid(CLOCK_WRAP_SECS);
        let beat_nudge = if rot_deg_s.abs() > 0.01 {
            rot_deg_s.signum() * step.beat_pulse * beat_accent * 12.0
        } else {
            0.0
        };
        let delta_rad = (rot_deg_s + beat_nudge).to_radians() * dt_secs;
        self.rotation_rad = (self.rotation_rad + delta_rad).rem_euclid(std::f32::consts::TAU);

        VisualizerOutput {
            spectrum_bars: step.bars,
            spectrum_peaks: step.peaks,
            peak_alphas: step.peak_alphas,
            echo_bars: step.echo_bars,
            beat_pulse: step.beat_pulse,
            idle_mix: step.idle_mix,
            #[expect(
                clippy::cast_possible_truncation,
                reason = "wrapped to 20*TAU (~125.66s) for f32 precision"
            )]
            elapsed_secs: self.elapsed_secs as f32,
            rotation_rad: self.rotation_rad,
        }
    }

    fn mode_ballistics_params(&self) -> (crate::config::AgcMode, BallisticsParams, f32, f32) {
        if let Some(radial_cfg) = self.settings.radial_config(self.mode)
            && let Some(style) = self.mode.radial_style_for(radial_cfg.bar_shape)
        {
            let params = BallisticsParams {
                reactivity: radial_cfg.reactivity(),
                smoothness: radial_cfg.smoothness(),
                idle_breath: radial_cfg.idle_breath,
                smoothing_kind: match style {
                    RadialStyle::Wave | RadialStyle::Aura => SpatialSmoothingKind::Gaussian,
                    RadialStyle::Petals | RadialStyle::Bars => SpatialSmoothingKind::Monstercat,
                },
                wrap_ring: matches!(radial_cfg.symmetry, SymmetryMode::Radial360),
            };
            return (
                radial_cfg.agc_mode,
                params,
                radial_cfg.rotation_deg_s(),
                radial_cfg.beat_accent(),
            );
        }
        let linear_cfg = self.settings.spectrum_bars.sanitized();
        let params = BallisticsParams {
            reactivity: linear_cfg.reactivity(),
            smoothness: linear_cfg.smoothness(),
            idle_breath: linear_cfg.idle_breath,
            smoothing_kind: match linear_cfg.style {
                LinearStyle::SilkWave | LinearStyle::Aurora => SpatialSmoothingKind::Gaussian,
                LinearStyle::Pillars | LinearStyle::LedMatrix => SpatialSmoothingKind::Monstercat,
            },
            wrap_ring: false,
        };
        (linear_cfg.agc_mode, params, 0.0, linear_cfg.beat_accent())
    }

    /// Stops any active stream and joins the background worker thread cleanly.
    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(WorkerCommand::Shutdown);
        if let Some(handle) = self.worker_thread.take()
            && let Err(panic_payload) = handle.join()
        {
            std::panic::resume_unwind(panic_payload);
        }
    }
}

impl Drop for VisualizerController {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(WorkerCommand::Shutdown);
        if let Some(handle) = self.worker_thread.take()
            && let Err(panic_payload) = handle.join()
            && !std::thread::panicking()
        {
            std::panic::resume_unwind(panic_payload);
        }
    }
}

fn lower_current_thread_priority() {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `SYS_gettid` returns the calling kernel thread ID (`id_t`), and
        // `setpriority(PRIO_PROCESS, tid, 15)` lowers only this worker thread's nice
        // value to 15 so it yields CPU to the Slint render thread.
        let rc = unsafe {
            let tid = libc::syscall(libc::SYS_gettid);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "Linux kernel TID from SYS_gettid is non-negative and fits in id_t (u32)"
            )]
            let tid_id = tid as libc::id_t;
            libc::setpriority(libc::PRIO_PROCESS, tid_id, 15)
        };
        if rc != 0 {
            tracing::debug!("Unable to lower visualizer worker priority to Nice=15");
        }
    }
}

fn run_worker_runtime(
    dsp: DspDevice,
    spectrum_slot: Arc<LatestFrameSlot<SpectrumSnapshot>>,
    mut cmd_rx: mpsc::UnboundedReceiver<WorkerCommand>,
) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        tracing::error!("Failed to build Tokio runtime for visualizer worker");
        return;
    };

    rt.block_on(async move {
        let mut active_sub: Option<VisualizerSubscription> = None;
        let mut active_rate_hz: f32 = 0.0;
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                WorkerCommand::Shutdown => break,
                WorkerCommand::SetActive {
                    active,
                    max_rate_hz,
                } => {
                    if !active {
                        if let Some(prev) = active_sub.take() {
                            prev.stop().await;
                        }
                        active_rate_hz = 0.0;
                    } else if active_sub.is_none() || (active_rate_hz - max_rate_hz).abs() > 0.1 {
                        if let Some(prev) = active_sub.take() {
                            prev.stop().await;
                        }
                        spectrum_slot.publish(SpectrumSnapshot::silent());
                        active_sub = Some(dsp.start_spectrum_stream(
                            spectrum_subscription_for_rate(max_rate_hz),
                            Arc::clone(&spectrum_slot),
                        ));
                        active_rate_hz = max_rate_hz;
                    }
                }
            }
        }
        if let Some(prev) = active_sub.take() {
            prev.stop().await;
        }
    });
}

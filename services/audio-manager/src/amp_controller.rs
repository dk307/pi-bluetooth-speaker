//! Event-driven MA12070P controller (Phase 2 state machine, plan §3.1).
//!
//! One async event loop owns the amplifier:
//!
//! ```text
//!               SetMute(true) / StreamStopping
//!   Playing ─────────────────────────────────────► Muted
//!      ▲                                            │ StreamStarting
//!      │ PLL locked (bounded one-shot handshake)    ▼
//!      └─────────────────────────────────────  AwaitingClock
//!                                                  │ handshake timeout
//!                                                  ▼
//!    Faulted ◄── GPIO error edge / I2C fault    Muted (warn!, stay muted)
//!      │  recovery: mute → /ENABLE cycle + full
//!      │  register re-init → Muted
//!      │    (live stream: immediate PLL re-handshake, no DSP edge needed)
//! ```
//!
//! Event-driven, no polling as the primary path: `tokio::select!` over the
//! command channel (D-Bus), the pipeline lifecycle channel, the GPIO
//! error-edge channel (blocking `rppal` watch → `mpsc` bridge), and a
//! low-frequency safety tick (configurable, diagnostics only). All I2C and
//! GPIO syscalls run in `spawn_blocking`; in-memory state is mutated
//! strictly **after** successful hardware writes (transactional mutation).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use speaker_hardware::{AmpFault, I2sFormat, LimiterSlew, PowerModeCtrl, PowerModeProfile};

use crate::amp_backend::AmpBackend;
use crate::amp_gpio::AmpGpio;
use crate::amp_state::{AmpState, AmpTuning, ListeningProfile};
use crate::error::AmpResult;
use crate::state_file::StateFile;
use speaker_hardware::amp::PERCENT_TO_RAW;

/// Production PLL-lock handshake timeout (plan §3.1: ≤200 ms one-shot).
///
/// Never `cfg(test)`-shrunk: tests call [`AmpController::pll_lock_handshake`]
/// directly with short real-time values (§5.3 unconditional-constants rule).
pub const PLL_LOCK_TIMEOUT: Duration = Duration::from_millis(200);

/// Single handshake poll step.
const PLL_POLL_STEP: Duration = Duration::from_millis(10);

/// Safety-tick interval default (low-frequency diagnostics tick).
pub const SAFETY_TICK_INTERVAL: Duration = Duration::from_millis(1000);

/// Debounce delay before flushing `SetLevel` state to `amp-state.json` (`fsync`).
///
/// Rapid volume drags update hardware + D-Bus mirror immediately and coalesce
/// disk persistence into a single atomic write once the drag settles.
pub const PERSIST_DEBOUNCE: Duration = Duration::from_millis(250);

/// Controller state machine states (plan §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtrlState {
    /// Serial unmuted, hardware audio path live.
    Playing,
    /// Serial muted (or pending-unmute with no stream).
    Muted,
    /// PLL-lock handshake in progress (bounded, one-shot).
    AwaitingClock,
    /// Fault recovery in progress; ends in `Muted`.
    Faulted,
}

/// Command payload (without the reply channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmpCommandKind {
    /// Volume change (percent 0..100); valid in every state.
    SetLevel(u8),
    /// Mute/unmute. Unmute while a stream runs triggers the PLL handshake.
    SetMute(bool),
    /// Pipeline started (event source: systemd/camilladsp watch).
    StreamStarting,
    /// Pipeline stopping; mute across the transition (no pop).
    StreamStopping,
    /// Clear latched historical amplifier faults via `REG_EH_CLEAR`.
    ClearFaults,
    /// Apply a named listening profile preset (or switch to `Custom`).
    SetListeningProfile(ListeningProfile),
    /// Update the global master volume cap (`-24..=0 dB`).
    SetVolumeCapDb(i8),
    /// Update `PM_PROFILE` (`Pmp0`, `Pmp2`, `Pmp4`); requires `ListeningProfile::Custom`.
    SetPowerModeProfile(PowerModeProfile),
    /// Update limiter threshold (`-24..=-2 dBFS`); requires `ListeningProfile::Custom`.
    SetLimiterThreshold(i16),
    /// Update limiter attack/release slew; requires `ListeningProfile::Custom`.
    SetLimiterSlew(LimiterSlew, LimiterSlew),
    /// Update soft-clipping (`0x0A` bit 7); requires `ListeningProfile::Custom`.
    SetSoftClip(bool),
    /// Reset profile and all amp tuning settings to factory defaults (`Everyday`, `0 dB` cap).
    ResetAmpDefaults,
}

/// Command envelope with an optional reply channel for synchronous D-Bus
/// callers (`oneshot` fires with the transaction result, success or fault).
#[derive(Debug)]
pub struct AmpCommand {
    /// The operation.
    pub kind: AmpCommandKind,
    /// Reply endpoint for callers awaiting the hardware result (error is
    /// stringified; the canonical error stays in the controller journal).
    pub reply: Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
}

impl AmpCommand {
    /// Convenience constructor without a reply (internal events/tests).
    #[must_use]
    pub fn fire_and_forget(kind: AmpCommandKind) -> Self {
        Self { kind, reply: None }
    }
}

/// Controller owning backend + GPIO + persisted state.
///
/// Mute state is split in two: `state.muted` is the **persisted user
/// intent** (survives reboot; drives the state file), while
/// `hardware_muted` is the **actual electrical mute** of the audio path.
/// Transient mutes (stream stop, PLL loss, fault recovery) drive only the
/// hardware; the user intent survives so the next stream auto-resumes.
pub struct AmpController {
    backend: Arc<dyn AmpBackend>,
    device: Arc<speaker_hardware::AmpDevice>,
    gpio: AmpGpio,
    state_file: StateFile,
    /// In-memory logical state — mutated only after successful writes.
    /// `level_raw` always holds the **user** level; the thermal throttle is
    /// applied at write time via [`Self::effective_raw`] and never persisted.
    state: AmpState,
    ctrl: CtrlState,
    /// Actual electrical mute state of the audio path (serial bit + GPIO
    /// `/MUTE`). Transient mutes (stream stop, PLL loss, fault recovery)
    /// drive this WITHOUT touching the persisted user intent in
    /// [`Self::state::muted`], so the next stream auto-resumes at the
    /// user's level. [`Self::state`] `muted` is the *user's* mute request.
    hardware_muted: bool,
    /// `true` while a downstream stream is live (between `StreamStarting`
    /// and `StreamStopping`). A user mute during playback drops the
    /// controller to `Muted` WITHOUT ending the stream, so a later
    /// `SetMute(false)` can restore playback immediately.
    stream_live: bool,
    /// Active thermal-throttle attenuation in raw units (0 = none). Applied
    /// at hardware-write time so the user level survives in state + state
    /// file and is restored when the warning clears.
    thermal_offset_raw: u16,
    /// `true` once the register model (VLP, limiter, I2S, audio-in) is
    /// confirmed written. An `/ENABLE` reset wipes every register to
    /// defaults — VLP bypassed and limiter off, i.e. full-scale output — so
    /// the audio path must stay muted until [`Self::reinit_registers`]
    /// succeeds again. Unmuting with reset defaults would run 0 dB through
    /// the speakers (the failure mode boot's mute-first sequencing exists
    /// to prevent).
    regs_initialized: bool,
    /// Read-only mirror of [`Self::state`] for D-Bus property reads.
    mirror: Arc<tokio::sync::Mutex<AmpState>>,
    /// Broadcasts logical user volume percentage changes for in-process sync tasks.
    level_tx: tokio::sync::watch::Sender<u8>,
    /// Pending debounced disk persistence deadline (`Some` when `state` is dirty).
    persist_deadline: Option<tokio::time::Instant>,
    /// Serialized diagnostics request channel (handled inside [`Self::run`]).
    diag_tx: mpsc::Sender<tokio::sync::oneshot::Sender<diagnostics::AmpDiag>>,
    diag_rx: mpsc::Receiver<tokio::sync::oneshot::Sender<diagnostics::AmpDiag>>,
    /// Shared fault-active flag mirrored to D-Bus (`FaultActive` property).
    fault_active: Arc<AtomicBool>,
    /// Broadcasts `fault_active` transitions so D-Bus can emit `PropertiesChanged`.
    fault_tx: tokio::sync::watch::Sender<bool>,
}

/// Critical faults that warrant a full `/ENABLE` reset recovery (plan
/// §3.1): OCP, DC offset, flying-cap overvoltage, thermal shutdown, pin
/// short, PVDD undervoltage. Evaluated FIRST in every fault triage so a
/// thermal warning can never mask them.
fn has_critical_fault(flags: speaker_hardware::AmpErrorFlags) -> bool {
    const CRITICAL: [AmpFault; 6] = [
        AmpFault::OvercurrentProtect,
        AmpFault::DcOffsetProtect,
        AmpFault::FlyingCapOvervoltage,
        AmpFault::ThermalShutdown,
        AmpFault::PinShortCircuit,
        AmpFault::UndervoltagePvdd,
    ];
    CRITICAL.iter().any(|f| flags.has_fault(*f))
}

impl AmpController {
    /// Build a controller over the given backend/GPIO seams (tests inject
    /// mocked pairs).
    #[must_use]
    pub fn new(
        backend: Arc<dyn AmpBackend>,
        device: Arc<speaker_hardware::AmpDevice>,
        gpio: AmpGpio,
        state_file: StateFile,
        initial: AmpState,
    ) -> Self {
        let (level_tx, _) = tokio::sync::watch::channel(
            initial.level_percent(&speaker_hardware::amp::PERCENT_TO_RAW),
        );
        let (diag_tx, diag_rx) = mpsc::channel(8);
        let (fault_tx, _) = tokio::sync::watch::channel(false);
        Self {
            backend,
            device,
            gpio,
            state_file,
            state: initial,
            ctrl: CtrlState::Muted,
            // Boot brings the amp up muted (mute-first); the user intent
            // lives in `initial.muted`.
            hardware_muted: true,
            stream_live: false,
            thermal_offset_raw: 0,
            // Registers are unproven until boot_init's init sequence
            // completes; the audio path stays muted until then.
            regs_initialized: false,
            mirror: Arc::new(tokio::sync::Mutex::new(initial)),
            level_tx,
            persist_deadline: None,
            diag_tx,
            diag_rx,
            fault_active: Arc::new(AtomicBool::new(false)),
            fault_tx,
        }
    }

    /// Returns the shared fault-active flag (`true` while `Faulted` or thermally throttled).
    #[must_use]
    pub fn fault_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.fault_active)
    }

    /// Subscribes to `fault_active` transitions (`true` when `Faulted` or thermally throttled).
    #[must_use]
    pub fn subscribe_fault(&self) -> tokio::sync::watch::Receiver<bool> {
        self.fault_tx.subscribe()
    }

    /// Returns `true` when the controller is currently in a fault or thermal-throttle state.
    #[must_use]
    pub fn is_fault_active(&self) -> bool {
        self.ctrl == CtrlState::Faulted || self.thermal_offset_raw > 0
    }

    fn sync_fault_flag(&self) {
        let active = self.is_fault_active();
        self.fault_active.store(active, Ordering::Release);
        self.fault_tx.send_if_modified(|prev| {
            if *prev == active {
                false
            } else {
                *prev = active;
                true
            }
        });
    }

    /// Returns a sender for querying serialized amplifier diagnostics from [`Self::run`].
    #[must_use]
    pub fn diag_sender(&self) -> mpsc::Sender<tokio::sync::oneshot::Sender<diagnostics::AmpDiag>> {
        self.diag_tx.clone()
    }

    async fn read_diagnostics_snapshot(&self) -> diagnostics::AmpDiag {
        let volume_percent = self.state.level_percent(&PERCENT_TO_RAW);
        build_amp_diag(
            &self.device,
            volume_percent,
            self.state.muted,
            &self.state.tuning,
        )
        .await
    }

    /// Subscribes to logical user volume percentage updates.
    #[must_use]
    pub fn subscribe_level(&self) -> tokio::sync::watch::Receiver<u8> {
        self.level_tx.subscribe()
    }

    /// Shared state mirror for D-Bus property reads (updated after every
    /// successful hardware transaction).
    #[must_use]
    pub fn mirror(&self) -> Arc<tokio::sync::Mutex<AmpState>> {
        Arc::clone(&self.mirror)
    }

    /// Current logical amp state (level + the **user's mute intent**;
    /// transient hardware mutes are not reflected here — see
    /// [`Self::hardware_muted`] in the struct docs).
    #[must_use]
    pub fn state(&self) -> AmpState {
        self.state
    }

    /// Current state-machine state.
    #[must_use]
    pub fn ctrl_state(&self) -> CtrlState {
        self.ctrl
    }

    /// Full boot bring-up (plan §3.1 "Boot" row), kernel-parity sequence:
    /// booster HIGH + PVDD settle → `/ENABLE` LOW + settle → serial mute
    /// asserted immediately (register reset defaults are unmuted at 0 dB) →
    /// `probe()`-equivalent register init → state reconcile (always written; a
    /// failed telemetry read must never leave reset defaults live) → amp
    /// muted until the first `StreamStarting`.
    ///
    /// # Errors
    /// Returns [`AmpError`] on any bus/GPIO fault.
    pub async fn boot_init(&mut self, persisted: AmpState) -> AmpResult<()> {
        persisted
            .tuning
            .validate()
            .map_err(crate::error::AmpError::internal)?;
        info!(
            level = persisted.level_raw,
            muted = persisted.muted,
            "Boot reconcile starting"
        );
        // 1. Kernel-parity power-up: booster on + 200 ms PVDD settle, then
        //    /ENABLE LOW + 50 ms settle (with hifiberry-dac the chip boots
        //    in hardware reset and NACKs writes until woken).
        let gpio = self.gpio.clone();
        tokio::task::spawn_blocking(move || gpio.power_up())
            .await
            .context("GPIO power-up task panicked")??;
        // 2. Mute FIRST: register reset defaults are unmuted at 0 dB; never
        //    touch any other register before the audio path is off.
        self.backend.set_serial_mute(true).await?;
        self.gpio.set_hardware_mute(true)?;
        // 3. Register init replicating ma120x0p probe() + persisted tuning.
        self.reinit_registers_with(&persisted.tuning).await?;
        // 4. Reconcile: log the hardware snapshot for diagnostics, then
        //    ALWAYS write the hardware state. Treating a failed read as
        //    "defaults" would skip the write and leave reset defaults
        //    (0 dB, unmuted) live — a speaker-damaging failure mode.
        match self.backend.read_state().await {
            Ok(hw) => debug!(
                hw = hw.level_raw,
                hw_muted = hw.muted,
                persisted = persisted.level_raw,
                "Boot telemetry snapshot"
            ),
            Err(e) => warn!(error = %e, "Boot telemetry read failed; forcing state write"),
        }
        // The SERIAL mute is forced ON at boot regardless of the user's
        // mute intent: `persisted.muted == false` is user intent for the
        // NEXT stream, not a license to unmute the audio path while no
        // clock is running. Only the first PLL handshake releases it.
        // (Writing `persisted` directly would clear 0x36 bit 7 and leave
        // the DSP unmuted without a locked PLL until the first stream.)
        let capped_boot_raw = persisted.level_raw.min(persisted.tuning.max_raw_for_cap());
        let boot_hw = AmpState::new(capped_boot_raw, true)?;
        self.backend.write_state(&boot_hw).await?;
        // 5. GPIO /MUTE stays LOW (hardware muted) until the first PLL
        //    handshake releases it; the serial mute mirrors the boot mute,
        //    NOT the persisted user intent (kept verbatim in `self.state`
        //    so `start_stream()` resumes at the user's mute preference).
        self.hardware_muted = true;
        self.state = persisted;
        self.ctrl = CtrlState::Muted;
        // The register model is now proven written; only an `/ENABLE`
        // reset (fault recovery) invalidates it again.
        self.regs_initialized = true;
        *self.mirror.lock().await = persisted;
        info!("Boot reconcile complete; amp awake, muted awaiting first stream");
        Ok(())
    }

    /// Handle one command (also drives the state machine in tests).
    ///
    /// Persists state immediately; the event loop ([`Self::run`]) calls
    /// [`Self::handle_command_inner`] with `persist_immediately = false` so
    /// rapid `SetLevel` drags coalesce disk `fsync`s.
    ///
    /// # Errors
    /// Returns [`AmpError`] on hardware faults (the command is logged and
    /// the prior state preserved per §4.5 transient-error rules).
    pub async fn handle_command(&mut self, cmd: AmpCommandKind) -> AmpResult<()> {
        let res = self.handle_command_inner(cmd, true).await;
        self.sync_fault_flag();
        res
    }

    async fn handle_command_inner(
        &mut self,
        cmd: AmpCommandKind,
        persist_immediately: bool,
    ) -> AmpResult<()> {
        match cmd {
            AmpCommandKind::SetLevel(percent) => {
                let clamped = percent.min(100);
                let new_state = self.state.with_percent(clamped, &PERCENT_TO_RAW);
                let raw_changed = new_state.level_raw != self.state.level_raw;
                if raw_changed || !self.regs_initialized {
                    // Hardware receives the capped, thermally effective level
                    // and the ACTUAL hardware mute (transient mutes are
                    // separate from the persisted user intent).
                    let effective = self.effective_raw_for(new_state.level_raw, &new_state.tuning);
                    let hw_state = AmpState::new(effective, self.hardware_muted)?;
                    self.backend.write_state(&hw_state).await?;
                }
                self.state = new_state;
                *self.mirror.lock().await = new_state;
                if raw_changed {
                    if persist_immediately {
                        self.persist_file(&new_state).await;
                    } else {
                        self.persist_deadline =
                            Some(tokio::time::Instant::now() + PERSIST_DEBOUNCE);
                    }
                }
                self.level_tx.send_if_modified(|cur| {
                    if *cur == clamped {
                        false
                    } else {
                        *cur = clamped;
                        true
                    }
                });
                info!(
                    percent = clamped,
                    level = new_state.level_raw,
                    muted = new_state.muted,
                    "SetLevel applied"
                );
            }
            AmpCommandKind::SetMute(true) => {
                self.apply_muted(true).await?;
                self.ctrl = CtrlState::Muted;
                // GPIO /MUTE mirrors the mute; stream_live is unchanged so
                // the stream keeps running muted and a later unmute can
                // restore it without a new handshake.
                self.gpio.set_hardware_mute(true)?;
                info!("SetMute(true) applied");
            }
            AmpCommandKind::SetMute(false) => {
                if self.ctrl == CtrlState::Playing
                    || (self.ctrl == CtrlState::Muted && self.stream_live && self.regs_initialized)
                {
                    // Stream still live: clear the serial bit AND release
                    // /MUTE (mirrored both directions), back to Playing.
                    self.apply_muted(false).await?;
                    self.gpio.set_hardware_mute(false)?;
                    self.ctrl = CtrlState::Playing;
                    self.stream_live = true;
                    info!("SetMute(false) applied while the stream is live");
                } else if self.ctrl == CtrlState::Muted || self.ctrl == CtrlState::Faulted {
                    // No running stream (or faulted): record the user's
                    // unmute INTENT immediately — mirror and state file
                    // reflect it at once and it survives a daemon restart
                    // — while the HARDWARE stays muted until the next
                    // StreamStarting runs the PLL handshake. No separate
                    // pending flag: `state.muted == false` IS the pending
                    // unmute (audit round 4, Issue 1).
                    let new_state = self.state.unmute();
                    self.state = new_state;
                    self.persist(&new_state).await;
                    info!(
                        "Unmute recorded without running stream; audio path stays muted until StreamStarting"
                    );
                }
                // In AwaitingClock the handshake outcome governs (the state
                // is transient — see start_stream's error guard).
            }
            AmpCommandKind::StreamStopping => {
                // Transient mute: hardware only — the user's mute intent is
                // untouched so the next stream auto-resumes at full level.
                // Electrical mute first (cannot fail on the bus); the
                // serial write follows.
                self.gpio.set_hardware_mute(true)?;
                self.mute_hardware().await?;
                self.ctrl = CtrlState::Muted;
                self.stream_live = false;
                debug!("StreamStopping applied (hardware muted, user intent preserved)");
            }
            AmpCommandKind::StreamStarting => {
                self.start_stream().await?;
            }
            AmpCommandKind::ClearFaults => {
                self.device.clear_latched_errors_async().await?;
                info!("ClearFaults applied");
            }
            tuning_cmd => {
                self.handle_tuning_command(tuning_cmd).await?;
            }
        }
        Ok(())
    }

    async fn handle_tuning_command(&mut self, cmd: AmpCommandKind) -> AmpResult<()> {
        match cmd {
            AmpCommandKind::SetListeningProfile(profile) => {
                let new_tuning = self.state.tuning.with_profile(profile);
                if self.state.tuning.has_same_hw_regs(&new_tuning) {
                    self.commit_tuning(new_tuning).await;
                } else {
                    self.apply_tuning_registers(&new_tuning, None).await?;
                }
                info!(?profile, "SetListeningProfile applied");
            }
            AmpCommandKind::SetVolumeCapDb(db) => {
                let new_tuning = self
                    .state
                    .tuning
                    .with_volume_cap_db(db)
                    .map_err(crate::error::AmpError::internal)?;
                let old_effective = self.effective_raw();
                let new_effective = self.effective_raw_for(self.state.level_raw, &new_tuning);
                if new_effective != old_effective {
                    if !self.hardware_muted && new_effective < old_effective {
                        self.ramp_hw_level_down(old_effective, new_effective)
                            .await?;
                    } else {
                        self.write_hw_level(new_effective).await?;
                    }
                }
                self.commit_tuning(new_tuning).await;
                info!(volume_cap_db = db, "SetVolumeCapDb applied");
            }
            AmpCommandKind::SetPowerModeProfile(pm) => {
                self.require_custom_profile("power mode profile")?;
                let new_tuning = self
                    .state
                    .tuning
                    .with_pm_profile(pm)
                    .map_err(crate::error::AmpError::internal)?;
                self.apply_single_tuning_write(new_tuning, |dev| {
                    Box::pin(dev.write_power_mode_profile_async(pm))
                })
                .await?;
                info!(?pm, "SetPowerModeProfile applied");
            }
            AmpCommandKind::SetLimiterThreshold(dbfs) => {
                self.require_custom_profile("limiter threshold")?;
                let new_tuning = self
                    .state
                    .tuning
                    .with_limiter_threshold_dbfs(dbfs)
                    .map_err(crate::error::AmpError::internal)?;
                self.apply_limiter_threshold_write(new_tuning).await?;
                info!(limiter_threshold_dbfs = dbfs, "SetLimiterThreshold applied");
            }
            AmpCommandKind::SetLimiterSlew(attack, release) => {
                self.require_custom_profile("limiter slew")?;
                let new_tuning = self.state.tuning.with_limiter_slew(attack, release);
                self.apply_single_tuning_write(new_tuning, |dev| {
                    Box::pin(dev.configure_limiter_slew_async(attack, release))
                })
                .await?;
                info!(?attack, ?release, "SetLimiterSlew applied");
            }
            AmpCommandKind::SetSoftClip(enabled) => {
                self.require_custom_profile("soft-clipping")?;
                let new_tuning = self.state.tuning.with_soft_clip(enabled);
                self.apply_single_tuning_write(new_tuning, |dev| {
                    Box::pin(dev.write_soft_clip_async(enabled))
                })
                .await?;
                info!(soft_clip = enabled, "SetSoftClip applied");
            }
            AmpCommandKind::ResetAmpDefaults => {
                let new_tuning = AmpTuning::default();
                let new_effective = self.effective_raw_for(self.state.level_raw, &new_tuning);
                let new_level = (new_effective != self.effective_raw()).then_some(new_effective);
                self.apply_tuning_registers(&new_tuning, new_level).await?;
                info!("ResetAmpDefaults applied");
            }
            _ => unreachable!("non-tuning command passed to handle_tuning_command"),
        }
        Ok(())
    }

    fn require_custom_profile(&self, field: &str) -> AmpResult<()> {
        if self.state.tuning.profile != ListeningProfile::Custom {
            return Err(crate::error::AmpError::internal(format!(
                "{field} is read-only unless listening profile is 'custom'"
            )));
        }
        Ok(())
    }

    /// Event: GPIO error line falling edge (fault asserted).
    ///
    /// # Errors
    /// Propagated hardware faults; callers log and keep running.
    pub async fn handle_error_edge(&mut self) -> AmpResult<()> {
        info!("GPIO error line asserted; reading live error register");
        let flags = self.device.read_live_errors_async().await?;
        // Historical fault accumulation (0x6D) rides along for diagnostics:
        // it shows whether the live fault is a repeat event since boot. The
        // read is best-effort — a diagnostic must never delay or drop the
        // live-fault handling below.
        match self.device.read_latched_errors_async().await {
            Ok(latched) if latched != speaker_hardware::AmpErrorFlags::NONE => {
                debug!(?latched, "Latched error accumulation at edge");
            }
            Ok(_) => {}
            Err(e) => debug!(error = %e, "Latched error read failed at edge"),
        }
        let res = self.handle_faults(flags).await;
        self.sync_fault_flag();
        res
    }

    /// Event: safety tick (low-frequency telemetry check). Also restores
    /// the user level when a thermal throttle is active and the warning
    /// has cleared.
    ///
    /// # Errors
    /// Propagated hardware faults; callers log and keep running.
    pub async fn handle_safety_tick(&mut self) -> AmpResult<()> {
        debug!("Safety tick");
        // A `Faulted` controller must keep retrying recovery every tick:
        // staying faulted forever (because the recovery's first attempt
        // failed mid-way) is worse than repeated retry attempts, and the
        // retry path itself re-mutes before anything else.
        if self.ctrl == CtrlState::Faulted {
            let res = self.recover_and_resume().await;
            self.sync_fault_flag();
            return res;
        }
        let flags = self.device.read_live_errors_async().await?;
        if flags == speaker_hardware::AmpErrorFlags::NONE {
            if self.thermal_offset_raw != 0 {
                let previous_offset = self.thermal_offset_raw;
                self.thermal_offset_raw = 0;
                let restored = self.effective_raw();
                info!(
                    level = restored,
                    "Thermal warning cleared; restoring user level"
                );
                let res = self.write_hw_level(restored).await;
                if res.is_err() {
                    self.thermal_offset_raw = previous_offset;
                }
                self.sync_fault_flag();
                res?;
            }
            if self.ctrl == CtrlState::Playing {
                self.sync_fault_flag();
                return Ok(());
            }
        }
        let res = self.handle_faults(flags).await;
        self.sync_fault_flag();
        res
    }

    /// Confirm a critical fault reading before running a destructive `/ENABLE`
    /// reset recovery.
    ///
    /// A single spurious I2C read of `0x7C` (with `0x6D` latched history also
    /// free of critical faults) must not mute playback and reset the
    /// amplifier. Returns `(confirmed, confirm_live_flags)` so callers that
    /// continue after a spurious read evaluate subsequent non-critical checks
    /// against the fresh confirmation read rather than the stale spurious byte.
    async fn confirm_critical_fault(
        &self,
        initial: speaker_hardware::AmpErrorFlags,
    ) -> AmpResult<(bool, speaker_hardware::AmpErrorFlags)> {
        let confirm = self.device.read_live_errors_async().await?;
        let latched = self.device.read_latched_errors_async().await;
        if !has_critical_fault(confirm) && !matches!(latched, Ok(l) if has_critical_fault(l)) {
            warn!(
                ?initial,
                ?confirm,
                ?latched,
                "Critical amp fault read did not repeat and latched history shows no critical fault; ignoring spurious read"
            );
            return Ok((false, confirm));
        }
        warn!(?initial, ?confirm, ?latched, "Confirmed critical amp fault");
        Ok((true, confirm))
    }

    /// Run `fault_recovery()`, transition to `Muted`, and re-run the PLL
    /// handshake if a stream was live. If `start_stream()` fails with a
    /// transient bus error, restore `ctrl = Faulted` and `stream_live = true`
    /// so the next safety tick retries instead of stranding the amp muted.
    async fn recover_and_resume(&mut self) -> AmpResult<()> {
        self.fault_recovery().await?;
        self.ctrl = CtrlState::Muted;
        if !self.stream_live {
            return Ok(());
        }
        self.stream_live = false;
        if let Err(e) = self.start_stream().await {
            self.stream_live = true;
            self.ctrl = CtrlState::Faulted;
            return Err(e);
        }
        Ok(())
    }

    /// Classify and act on live error flags (plan §3.1 GPIO edge row).
    /// Critical faults are evaluated FIRST so a thermal warning can never
    /// mask an OCP/DC/flying-cap condition; `PllClockLoss` during playback
    /// is treated as a stream stop (mute, not recovery).
    ///
    /// A critical fault that interrupts a live stream re-runs the PLL
    /// handshake immediately after recovery — the DSP watcher cannot be
    /// relied on to emit a fresh `StreamStarting` edge, because CamillaDSP
    /// usually keeps running through a transient amp fault.
    ///
    /// # Errors
    /// Propagated hardware faults.
    pub async fn handle_faults(
        &mut self,
        mut flags: speaker_hardware::AmpErrorFlags,
    ) -> AmpResult<()> {
        if flags == speaker_hardware::AmpErrorFlags::NONE {
            return Ok(());
        }
        // 1. Critical faults → confirm before full recovery (priority over thermal warn).
        if has_critical_fault(flags) {
            let (confirmed, confirm_flags) = self.confirm_critical_fault(flags).await?;
            if confirmed {
                warn!(?flags, "Critical amp fault; entering fault recovery");
                self.ctrl = CtrlState::Faulted;
                self.sync_fault_flag();
                self.recover_and_resume().await?;
                return Ok(());
            }
            flags = confirm_flags;
            if flags == speaker_hardware::AmpErrorFlags::NONE {
                return Ok(());
            }
        }
        // 2. PLL clock loss while a stream is live (playing OR user-muted
        //    mid-stream) = the stream died: mute across the gap; the next
        //    StreamStarting runs the handshake again. `stream_live` must be
        //    cleared in BOTH cases — a stale `stream_live` would let a later
        //    `SetMute(false)` unmute into the dead clock without a
        //    handshake. GPIO /MUTE is asserted alongside the serial bit:
        //    with the PLL unlocked the synchronous digital domain cannot be
        //    trusted to propagate the register mute cleanly, and the
        //    electrical mute is the only path that cannot fail.
        if flags.has_fault(AmpFault::PllClockLoss)
            && (self.ctrl == CtrlState::Playing
                || (self.ctrl == CtrlState::Muted && self.stream_live))
        {
            warn!("PLL clock lost during playback; muting until the stream restarts");
            // Electrical mute first: the only path that cannot fail, and
            // the digital domain cannot be trusted while the PLL is open.
            self.gpio.set_hardware_mute(true)?;
            self.mute_hardware().await?;
            self.ctrl = CtrlState::Muted;
            self.stream_live = false;
            return Ok(());
        }
        // 3. Thermal warn: throttle −6 dB ONCE per warning episode (the
        //    offset is write-time only and never persisted; the safety tick
        //    restores the user level when the warning clears).
        if flags.has_fault(AmpFault::HighTempWarning) {
            if self.thermal_offset_raw == 0 {
                self.thermal_offset_raw = 6;
                let effective = self.effective_raw();
                info!(
                    user_level = self.state.level_raw,
                    effective, "Thermal warning; throttling -6 dB (not persisted)"
                );
                self.write_hw_level(effective).await?;
            }
            self.device.clear_latched_errors_async().await?;
        }
        Ok(())
    }

    /// Fault recovery: mute → `/ENABLE` reset pulse (HIGH→LOW wipes all
    /// registers) → serial mute re-asserted (the wipe clears the mute bit)
    /// → full register re-init → muted. Without the HIGH pulse the
    /// registers are never wiped and "re-init" is a no-op.
    ///
    /// The mute is **transient**: the persisted user intent (`state.muted`)
    /// is untouched, so the next `StreamStarting` auto-resumes playback.
    ///
    /// # Errors
    /// Returns [`AmpError`] if any recovery step fails.
    pub async fn fault_recovery(&mut self) -> AmpResult<()> {
        // From here until re-init completes the registers are UNPROVEN: the
        // upcoming /ENABLE pulse wipes them to defaults (VLP bypassed,
        // limiter off = full-scale output).
        self.regs_initialized = false;
        // ELECTRICAL mute FIRST: it does not depend on the I2C bus, and bus
        // faults are exactly the condition that triggered recovery. Only
        // then attempt the serial mute (best-effort before a reset — the
        // wipe clears the bit anyway; a failure must not skip the reset).
        self.gpio.set_hardware_mute(true)?;
        self.hardware_muted = true;
        if let Err(e) = self.mute_hardware().await {
            warn!(error = %e, "Serial mute failed before reset; GPIO /MUTE asserted; continuing with reset");
        }
        // /ENABLE reset cycle: registers return to true reset defaults.
        // The reset itself drives /MUTE LOW (pop-safe during the pulse).
        let gpio = self.gpio.clone();
        tokio::task::spawn_blocking(move || gpio.reset())
            .await
            .context("GPIO reset task panicked")??;
        // The /ENABLE wipe cleared the serial mute bit: re-assert it BEFORE
        // re-init so the audio path never comes back unmuted at 0 dB.
        self.mute_hardware().await?;
        self.reinit_registers().await?;
        // Registers proven again; restore the user's (thermally effective)
        // volume before marking initialized; keep muted until StreamStarting.
        self.device
            .write_master_volume_async(self.effective_raw())
            .await?;
        self.regs_initialized = true;
        self.device.clear_latched_errors_async().await?;
        warn!("Fault recovery complete; amp re-initialized, muted awaiting stream");
        Ok(())
    }

    /// Register init shared by boot and recovery, using the controller's
    /// current persisted tuning.
    ///
    /// # Errors
    /// Returns [`AmpError`] on bus faults.
    async fn reinit_registers(&mut self) -> AmpResult<()> {
        let tuning = self.state.tuning;
        self.reinit_registers_with(&tuning).await
    }

    /// Register init shared by boot and recovery for an explicit [`AmpTuning`]
    /// (standard I2S, Dynamic power mode, VLP enabled, limiter locked ON, plus
    /// persisted `pm_profile`, limiter slew, limiter threshold, and soft-clip).
    async fn reinit_registers_with(&self, tuning: &AmpTuning) -> AmpResult<()> {
        // Kernel-parity init sequence (ma120x0p probe()): the error-history
        // clear pulse (0x2D bit 2, 0→1→0) comes FIRST so boot-time faults
        // latched while the bus was idle never masquerade as fresh faults.
        self.device.clear_latched_errors_async().await?;
        self.device.enable_dc_shutdown_async().await?;
        self.device
            .write_power_mode_ctrl_async(PowerModeCtrl::Dynamic)
            .await?;
        self.device
            .write_i2s_format_async(I2sFormat::StandardI2s)
            .await?;
        self.device.enable_audio_processor_async().await?;
        self.device.enable_limiter_async().await?;
        Self::write_tuning_regs_raw(&self.device, tuning).await
    }

    /// Writes all tuning registers (`0x1D`, `0x35` slew, `0x47..0x4B`, `0x0A`)
    /// without muting/unmuting (caller owns the mute window).
    async fn write_tuning_regs_raw(
        dev: &speaker_hardware::AmpDevice,
        tuning: &AmpTuning,
    ) -> AmpResult<()> {
        dev.write_power_mode_profile_async(tuning.pm_profile)
            .await?;
        dev.configure_limiter_slew_async(tuning.limiter_attack, tuning.limiter_release)
            .await?;
        dev.write_limiter_thresholds_async(tuning.limiter_threshold_dbfs)
            .await?;
        dev.write_soft_clip_async(tuning.soft_clip).await?;
        Ok(())
    }

    /// Applies all tuning registers (and optional volume level) inside the
    /// muted switch window. On mid-sequence failure, attempts best-effort
    /// rollback to `self.state.tuning` while still muted; if rollback also
    /// fails, invalidates `regs_initialized` so recovery re-initializes the chip.
    async fn apply_tuning_registers(
        &mut self,
        new_tuning: &AmpTuning,
        new_level: Option<u16>,
    ) -> AmpResult<()> {
        let prev_tuning = self.state.tuning;
        let prev_level = self.effective_raw();
        let target = *new_tuning;
        let was_unmuted = !self.hardware_muted;
        if was_unmuted {
            self.backend.set_serial_mute(true).await?;
            self.hardware_muted = true;
        }
        let res = async {
            Self::write_tuning_regs_raw(&self.device, &target).await?;
            if let Some(level) = new_level {
                self.backend.write_level(level).await?;
            }
            Ok::<(), crate::error::AmpError>(())
        }
        .await;
        if res.is_ok() {
            // Silicon now holds `target`; persist before unmuting so a failed
            // final unmute never desyncs state from hardware.
            self.commit_tuning(target).await;
        }
        let mut safe_to_unmute = res.is_ok();
        if res.is_err() {
            let rb = async {
                Self::write_tuning_regs_raw(&self.device, &prev_tuning).await?;
                if new_level.is_some() {
                    self.backend.write_level(prev_level).await?;
                }
                Ok::<(), crate::error::AmpError>(())
            }
            .await;
            if rb.is_ok() {
                safe_to_unmute = true;
            } else {
                let _ = self.gpio.set_hardware_mute(true);
                self.hardware_muted = true;
                self.regs_initialized = false;
                self.ctrl = CtrlState::Faulted;
            }
        }
        self.finish_muted_switch(was_unmuted, safe_to_unmute, res)
            .await
    }

    /// Writes `0x47..0x4B` limiter thresholds inside the muted switch window
    /// without rewriting unrelated tuning registers (`0x1D`, `0x35`, `0x0A`),
    /// rolling back to the previous threshold on failure.
    async fn apply_limiter_threshold_write(&mut self, new_tuning: AmpTuning) -> AmpResult<()> {
        let prev_dbfs = self.state.tuning.limiter_threshold_dbfs;
        let was_unmuted = !self.hardware_muted;
        if was_unmuted {
            self.backend.set_serial_mute(true).await?;
            self.hardware_muted = true;
        }
        let res = self
            .device
            .write_limiter_thresholds_async(new_tuning.limiter_threshold_dbfs)
            .await
            .map_err(crate::error::AmpError::from);
        if res.is_ok() {
            self.commit_tuning(new_tuning).await;
        }
        let mut safe_to_unmute = res.is_ok();
        if res.is_err() {
            if self
                .device
                .write_limiter_thresholds_async(prev_dbfs)
                .await
                .is_ok()
            {
                safe_to_unmute = true;
            } else {
                let _ = self.gpio.set_hardware_mute(true);
                self.hardware_muted = true;
                self.regs_initialized = false;
                self.ctrl = CtrlState::Faulted;
            }
        }
        self.finish_muted_switch(was_unmuted, safe_to_unmute, res)
            .await
    }

    /// Executes a single-register tuning write inside the muted switch
    /// sequence, committing `new_tuning` on write success and rolling back the
    /// mute window if the single-register RMW fails (leaving silicon unchanged).
    async fn apply_single_tuning_write<F>(&mut self, new_tuning: AmpTuning, op: F) -> AmpResult<()>
    where
        F: FnOnce(
            &speaker_hardware::AmpDevice,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<(), speaker_hardware::AmpError>>
                    + Send
                    + '_,
            >,
        >,
    {
        let was_unmuted = !self.hardware_muted;
        if was_unmuted {
            self.backend.set_serial_mute(true).await?;
            self.hardware_muted = true;
        }
        let res = op(&self.device).await.map_err(crate::error::AmpError::from);
        if res.is_ok() {
            self.commit_tuning(new_tuning).await;
        }
        self.finish_muted_switch(was_unmuted, true, res).await
    }

    /// Completes a muted tuning switch window: waits 100 ms and clears serial
    /// mute when safe. If unmuting fails, asserts GPIO `/MUTE` and transitions
    /// to `CtrlState::Faulted` so the safety tick recovers active playback.
    async fn finish_muted_switch(
        &mut self,
        was_unmuted: bool,
        safe_to_unmute: bool,
        res: AmpResult<()>,
    ) -> AmpResult<()> {
        if was_unmuted && safe_to_unmute {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if let Err(unmute_err) = self.backend.set_serial_mute(false).await {
                warn!(
                    error = %unmute_err,
                    "Post-tuning unmute failed; asserting GPIO mute and entering fault recovery"
                );
                let _ = self.gpio.set_hardware_mute(true);
                self.hardware_muted = true;
                self.ctrl = CtrlState::Faulted;
                return res.and(Err(unmute_err));
            }
            self.hardware_muted = false;
        }
        res
    }

    /// Ramps hardware level down in `1 dB` steps over ~150 ms to avoid pops
    /// when `Master Volume Cap` is lowered below the live level.
    ///
    /// On a mid-ramp write failure, never jumps abruptly back up to `from_raw`;
    /// instead asserts GPIO `/MUTE` and enters `CtrlState::Faulted` so the
    /// safety tick recovers cleanly without an upward volume pop.
    async fn ramp_hw_level_down(&mut self, from_raw: u16, to_raw: u16) -> AmpResult<()> {
        let steps = from_raw.saturating_sub(to_raw);
        if steps == 0 {
            return Ok(());
        }
        let step_ms = (150_u64 / u64::from(steps)).clamp(5, 30);
        for raw in (to_raw..from_raw).rev() {
            if let Err(e) = self.backend.write_level(raw).await {
                warn!(
                    error = %e,
                    raw,
                    "Volume-cap ramp step failed; asserting GPIO mute and entering fault recovery"
                );
                let _ = self.gpio.set_hardware_mute(true);
                self.hardware_muted = true;
                self.regs_initialized = false;
                self.ctrl = CtrlState::Faulted;
                return Err(e);
            }
            if raw > to_raw {
                tokio::time::sleep(Duration::from_millis(step_ms)).await;
            }
        }
        Ok(())
    }

    async fn commit_tuning(&mut self, tuning: AmpTuning) {
        let mut new_state = self.state;
        new_state.tuning = tuning;
        self.state = new_state;
        self.persist(&new_state).await;
    }

    /// Stream starting: bounded one-shot PLL handshake, then unmute **only
    /// if the user wants audio** (a pending unmute request). A user mute is
    /// never overridden by a stream event.
    ///
    /// # Errors
    /// Returns [`AmpError`] on bus faults.
    pub async fn start_stream(&mut self) -> AmpResult<()> {
        if self.ctrl == CtrlState::Playing {
            // Already live (late duplicate event); no-op.
            return Ok(());
        }
        self.ctrl = CtrlState::AwaitingClock;
        let result = self.start_stream_locked().await;
        // Error guard (audit round 4, Issue 2): any `?`-return inside the
        // body must never strand the machine in `AwaitingClock` — in that
        // state `SetMute(false)` no-ops, the PLL-loss branch cannot match,
        // and the safety tick cannot reset it. Fail safe to muted; the
        // next StreamStarting retries the handshake.
        if result.is_err() {
            self.ctrl = CtrlState::Muted;
        }
        result
    }

    /// Handshake body of [`Self::start_stream`] (called with
    /// `ctrl == AwaitingClock` already set).
    ///
    /// # Errors
    /// Returns [`AmpError`] on bus faults.
    async fn start_stream_locked(&mut self) -> AmpResult<()> {
        // Registers wiped by a prior failed fault recovery are unproven:
        // re-run recovery BEFORE any handshake/unmute decision so the audio
        // path can never be released while VLP is bypassed (reset defaults
        // would put full-scale output through the speakers).
        if !self.regs_initialized {
            self.ctrl = CtrlState::Faulted;
            self.fault_recovery().await?;
            self.ctrl = CtrlState::Muted;
        }
        let locked = self
            .pll_lock_handshake(PLL_LOCK_TIMEOUT)
            .await
            .unwrap_or_else(|e| {
                warn!(error = %e, "PLL handshake telemetry read failed; treating as unlocked");
                false
            });
        if !locked {
            warn!(
                timeout_ms = PLL_LOCK_TIMEOUT.as_millis() as u64,
                "PLL lock handshake timed out; staying muted (next StreamStarting retries)"
            );
            self.ctrl = CtrlState::Muted;
            return Ok(());
        }
        // Re-check live faults before releasing the audio path, in
        // priority order: never unmute into a fault condition.
        let mut flags = self.device.read_live_errors_async().await?;
        if flags.has_fault(AmpFault::PllClockLoss) {
            warn!(
                ?flags,
                "PLL clock loss still live at stream start; staying muted"
            );
            self.ctrl = CtrlState::Muted;
            return Ok(());
        }
        if has_critical_fault(flags) {
            let (confirmed, confirm_flags) = self.confirm_critical_fault(flags).await?;
            if confirmed {
                warn!(
                    ?flags,
                    "Critical fault at stream start; running fault recovery instead of unmute"
                );
                self.fault_recovery().await?;
                self.ctrl = CtrlState::Muted;
                return Ok(());
            }
            flags = confirm_flags;
            if flags.has_fault(AmpFault::PllClockLoss) {
                warn!(
                    ?flags,
                    "PLL clock loss still live at stream start; staying muted"
                );
                self.ctrl = CtrlState::Muted;
                return Ok(());
            }
        }
        if flags.has_fault(AmpFault::HighTempWarning) {
            // Warm amp at stream start: apply the -6 dB throttle instead of
            // a full reset (a reset would not cool the silicon anyway).
            if self.thermal_offset_raw == 0 {
                self.thermal_offset_raw = 6;
                let effective = self.effective_raw();
                info!(
                    user_level = self.state.level_raw,
                    effective, "Thermal warning at stream start; throttling -6 dB (not persisted)"
                );
                self.write_hw_level(effective).await?;
            }
            self.device.clear_latched_errors_async().await?;
        }
        // Decide from USER INTENT captured BEFORE any mutation: a user
        // mute is never overridden, but a normally unmuted state (or an
        // unmute recorded while idle) plays on stream start. (Mutating
        // first via `apply_muted(false)` would make `!state.muted` a
        // tautology — the original bug.)
        let want_audio = !self.state.muted;
        if want_audio {
            self.device.clear_latched_errors_async().await?;
            self.apply_muted(false).await?;
            self.gpio.set_hardware_mute(false)?;
            self.ctrl = CtrlState::Playing;
            self.stream_live = true;
            info!("Stream starting: PLL locked, amp unmuted");
        } else {
            // User muted: hardware ready, stays muted. The stream is still
            // live, so a later SetMute(false) restores it immediately.
            self.ctrl = CtrlState::Muted;
            self.stream_live = true;
            debug!("Stream starting: PLL locked but user mute active; staying muted");
        }
        Ok(())
    }

    /// Bounded one-shot PLL handshake: poll live errors until
    /// `PllClockLoss` clears or `timeout` elapses. Parameterized for tests;
    /// production callers use [`PLL_LOCK_TIMEOUT`].
    ///
    /// # Errors
    /// Returns [`AmpError`] on bus faults.
    pub async fn pll_lock_handshake(&self, timeout: Duration) -> AmpResult<bool> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let flags = self.device.read_live_errors_async().await?;
            if !flags.has_fault(AmpFault::PllClockLoss) {
                return Ok(true);
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(PLL_POLL_STEP).await;
        }
    }

    /// Apply the serial mute bit (audio-path mute; level untouched) AND
    /// record the user's mute intent: `state.muted` is updated and
    /// persisted. Used for explicit `SetMute` commands and the stream-start
    /// unmute; transient mutes use [`Self::mute_hardware`] instead.
    ///
    /// # Errors
    /// Returns [`AmpError`] on hardware faults; state unchanged on failure.
    pub async fn apply_muted(&mut self, muted: bool) -> AmpResult<()> {
        let new_state = if muted {
            self.state.mute()
        } else {
            self.state.unmute()
        };
        self.backend.set_serial_mute(muted).await?;
        self.state = new_state;
        self.hardware_muted = muted;
        self.persist(&new_state).await;
        Ok(())
    }

    /// Transient hardware-only mute: asserts the serial mute bit and marks
    /// the audio path muted WITHOUT changing or persisting the user's mute
    /// intent (`state.muted`). Used by stream stop, PLL loss, and fault
    /// recovery so the next stream auto-resumes at the user's level.
    ///
    /// # Errors
    /// Returns [`AmpError`] on hardware faults.
    async fn mute_hardware(&mut self) -> AmpResult<()> {
        self.backend.set_serial_mute(true).await?;
        self.hardware_muted = true;
        Ok(())
    }

    /// The hardware-effective level for an arbitrary user raw level:
    /// clamped by `volume_cap_db`, then reduced by any active thermal throttle.
    fn effective_raw_for(&self, level_raw: u16, tuning: &AmpTuning) -> u16 {
        level_raw
            .min(tuning.max_raw_for_cap())
            .saturating_sub(self.thermal_offset_raw)
    }

    /// The hardware-effective level: user level clamped by `volume_cap_db`,
    /// minus the active thermal throttle offset (raw units are dB attenuation,
    /// so subtracting attenuates). 0-clamped via [`AmpState::new`] on write.
    fn effective_raw(&self) -> u16 {
        self.effective_raw_for(self.state.level_raw, &self.state.tuning)
    }

    /// Write the given (effective) level to hardware WITHOUT changing or
    /// persisting the user level in [`Self::state`]. Used by the thermal
    /// throttle; `state.level_raw` stays the user's intent.
    ///
    /// # Errors
    /// Returns [`AmpError`] on hardware faults.
    async fn write_hw_level(&mut self, raw: u16) -> AmpResult<()> {
        let hw_state = AmpState::new(raw, self.hardware_muted)?;
        self.backend.write_state(&hw_state).await?;
        Ok(())
    }

    async fn persist_file(&mut self, state: &AmpState) {
        self.persist_deadline = None;
        if let Err(e) = self.state_file.save(state).await {
            warn!(error = %e, "Failed to persist state file");
        }
    }

    async fn persist(&mut self, state: &AmpState) {
        self.persist_file(state).await;
        *self.mirror.lock().await = *state;
    }

    async fn flush_persist(&mut self) {
        if self.persist_deadline.take().is_some() {
            let state = self.state;
            if let Err(e) = self.state_file.save(&state).await {
                warn!(error = %e, "Failed to flush debounced state file");
            }
        }
    }

    /// Run the event loop: `tokio::select!` over commands, error edges, and
    /// the safety tick. Returns on channel shutdown.
    ///
    /// # Errors
    /// Hardware faults are logged (state preserved) and never close the
    /// loop; the loop exits only when the command channel closes.
    pub async fn run(
        mut self,
        mut commands: mpsc::Receiver<AmpCommand>,
        mut error_edges: Option<mpsc::Receiver<()>>,
        mut shutdown: mpsc::Receiver<()>,
        safety: bool,
    ) {
        let mut tick = tokio::time::interval(SAFETY_TICK_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await; // first tick is immediate
        loop {
            tokio::select! {
                _ = shutdown.recv() => {
                    info!("Controller shutdown signal; exiting event loop");
                    self.flush_persist().await;
                    break;
                }
                cmd = commands.recv() => {
                    let Some(cmd) = cmd else {
                        info!("Command channel closed; controller exiting");
                        self.flush_persist().await;
                        break;
                    };
                    let result = self.handle_command_inner(cmd.kind, false).await;
                    self.sync_fault_flag();
                    if let Some(reply) = cmd.reply {
                        let _ = reply
                            .send(
                                result
                                    .as_ref()
                                    .map(|_| ())
                                    .map_err(|e| e.summary()),
                            );
                    }
                    if let Err(e) = result {
                        warn!(error = %e, "Command handling failed; prior state preserved");
                    }
                }
                Some(reply) = self.diag_rx.recv() => {
                    let diag = self.read_diagnostics_snapshot().await;
                    let _ = reply.send(diag);
                }
                () = async {
                    if let Some(deadline) = self.persist_deadline {
                        tokio::time::sleep_until(deadline).await;
                    }
                }, if self.persist_deadline.is_some() => {
                    self.flush_persist().await;
                }
                // `if error_edges.is_some()` disables the arm once the watch
                // task exits (recv() would otherwise return None immediately
                // forever and hot-spin the loop).
                edge = async { error_edges.as_mut().expect("checked").recv().await },
                    if error_edges.is_some() =>
                {
                    if edge.is_none() {
                        warn!("Error-edge channel closed; edge watch disabled (safety tick remains active)");
                        error_edges = None;
                    } else if let Err(e) = self.handle_error_edge().await {
                        warn!(error = %e, "Error-edge handling failed");
                    }
                }
                _ = tick.tick(), if safety => {
                    if let Err(e) = self.handle_safety_tick().await {
                        debug!(error = %e, "Safety tick telemetry read failed");
                    }
                }
            }
        }
    }
}

impl std::fmt::Debug for AmpController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Manual impl: the backend is a `dyn` trait object and the device
        // handle is hardware — neither implements `Debug` (M-DEBUG-PUBLIC).
        f.debug_struct("AmpController")
            .field("state", &self.state)
            .field("ctrl", &self.ctrl)
            .field("hardware_muted", &self.hardware_muted)
            .field("stream_live", &self.stream_live)
            .field("thermal_offset_raw", &self.thermal_offset_raw)
            .field("regs_initialized", &self.regs_initialized)
            .finish_non_exhaustive()
    }
}

/// Canonical [`diagnostics::AmpDiag`] builder shared by `AmpController` and
/// `AudioManagerInterface::get_diagnostics`. Surfaces both `read_status_async()`
/// and `read_settings_async()` errors instead of masking failed I2C reads as `Healthy`.
pub(crate) async fn build_amp_diag(
    dev: &speaker_hardware::AmpDevice,
    volume_percent: u8,
    muted: bool,
    tuning: &AmpTuning,
) -> diagnostics::AmpDiag {
    let i2c_bus = dev.i2c_bus();
    let i2c_address: Box<str> = dev.i2c_address().to_string().into();
    let profile_label: Box<str> = tuning.profile.label().into();

    let (hw_settings, settings_err) = match dev.read_settings_async().await {
        Ok(s) => (Some(s), None),
        Err(e) => (None, Some(e.summary().into())),
    };
    let limiter_enabled = hw_settings.map(|s| s.limiter_enabled);
    let limiter_threshold_dbfs = hw_settings.map(|s| s.limiter_threshold_dbfs);
    let limiter_slew: Option<Box<str>> = hw_settings.map(|s| {
        format!(
            "{} / {}",
            s.limiter_attack.label(),
            s.limiter_release.label()
        )
        .into()
    });
    let soft_clip = hw_settings.map(|s| s.soft_clip);
    let pmp_display: Option<Box<str>> = hw_settings.map(|s| s.pm_profile.label().into());

    match dev.read_status_async().await {
        Ok(status) => {
            let live_faults: Vec<Box<str>> = status
                .live_errors
                .faults()
                .into_iter()
                .map(|f| f.name().into())
                .collect();
            let latched_faults: Vec<Box<str>> = status
                .latched_errors
                .faults()
                .into_iter()
                .map(|f| f.name().into())
                .collect();
            let health = if settings_err.is_some() || !live_faults.is_empty() {
                diagnostics::HealthStatus::Error
            } else if !latched_faults.is_empty() {
                diagnostics::HealthStatus::Warning
            } else {
                diagnostics::HealthStatus::Healthy
            };
            diagnostics::AmpDiag {
                health,
                volume_percent,
                muted,
                i2c_bus,
                i2c_address,
                power_mode: Some(status.pm_mon.label().into()),
                pm2_config: Some(status.pm2_config.to_string().into()),
                dcu_monitor: Some(status.dcu_monitor.to_string().into()),
                live_faults,
                latched_faults,
                error: settings_err,
                listening_profile: Some(profile_label),
                volume_cap_db: Some(tuning.volume_cap_db),
                power_mode_profile: pmp_display,
                limiter_enabled,
                limiter_threshold_dbfs,
                limiter_slew,
                soft_clip,
            }
        }
        Err(e) => diagnostics::AmpDiag {
            health: diagnostics::HealthStatus::Error,
            volume_percent,
            muted,
            i2c_bus,
            i2c_address,
            power_mode: None,
            pm2_config: None,
            dcu_monitor: None,
            live_faults: Vec::new(),
            latched_faults: Vec::new(),
            error: Some(e.summary().into()),
            listening_profile: Some(profile_label),
            volume_cap_db: Some(tuning.volume_cap_db),
            power_mode_profile: pmp_display,
            limiter_enabled,
            limiter_threshold_dbfs,
            limiter_slew,
            soft_clip,
        },
    }
}

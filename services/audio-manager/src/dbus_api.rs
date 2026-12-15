//! D-Bus API for audio-manager (org.speaker.AudioManager1).

use std::sync::Arc;

use tracing::{debug, info, warn};
use zbus::fdo::Error as ZBusError;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, interface};

use crate::amp_backend::AmpBackend;
use crate::amp_controller::{AmpCommand, AmpCommandKind};
use crate::amp_state::{AmpState, AmpTuning, ListeningProfile};
use crate::state_file::StateFile;
use diagnostics::{AmpDiag, HealthStatus};
use speaker_hardware::amp::PERCENT_TO_RAW;
use speaker_hardware::{AmpDevice, LimiterSlew};

/// The D-Bus interface implementation.
pub struct AudioManagerInterface {
    pub state: Arc<tokio::sync::Mutex<AmpState>>,
    backend: Option<Arc<dyn AmpBackend>>,
    state_file: StateFile,
    /// Phase 2 i2c mode: commands flow through the [`AmpController`] loop.
    commands: Option<tokio::sync::mpsc::Sender<AmpCommand>>,
    /// Serialized diagnostics channel handled by [`AmpController::run`].
    diag_requests: Option<tokio::sync::mpsc::Sender<tokio::sync::oneshot::Sender<AmpDiag>>>,
    /// Fallback hardware handle for standalone unit tests without a controller loop.
    device: Option<Arc<AmpDevice>>,
}

impl AudioManagerInterface {
    pub fn new(
        state: Arc<tokio::sync::Mutex<AmpState>>,
        backend: Arc<dyn AmpBackend>,
        state_file: StateFile,
    ) -> Self {
        Self {
            state,
            backend: Some(backend),
            state_file,
            commands: None,
            diag_requests: None,
            device: None,
        }
    }

    /// Phase 2 i2c-mode constructor: the controller loop owns the backend;
    /// D-Bus calls are enqueued (with a reply channel) and the shared state
    /// mirror serves property reads.
    #[must_use]
    pub fn with_commands(
        mirror: Arc<tokio::sync::Mutex<AmpState>>,
        state_file: StateFile,
        commands: tokio::sync::mpsc::Sender<AmpCommand>,
    ) -> Self {
        Self {
            state: mirror,
            backend: None,
            state_file,
            commands: Some(commands),
            diag_requests: None,
            device: None,
        }
    }

    /// Attaches the serialized [`AmpController`] diagnostics channel.
    #[must_use]
    pub fn with_diag_channel(
        mut self,
        diag_requests: tokio::sync::mpsc::Sender<tokio::sync::oneshot::Sender<AmpDiag>>,
    ) -> Self {
        self.diag_requests = Some(diag_requests);
        self
    }

    /// Attaches an [`AmpDevice`] handle for standalone tests without a controller loop.
    #[must_use]
    pub fn with_device(mut self, device: Arc<AmpDevice>) -> Self {
        self.device = Some(device);
        self
    }

    /// Send a command and await the controller's hardware result.
    async fn dispatch(&self, kind: AmpCommandKind) -> Result<(), ZBusError> {
        let Some(tx) = self.commands.as_ref() else {
            return Err(ZBusError::Failed("i2c command channel unavailable".into()));
        };
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        tx.send(AmpCommand {
            kind,
            reply: Some(reply_tx),
        })
        .await
        .map_err(|e| ZBusError::Failed(format!("controller command channel closed: {e}")))?;
        reply_rx
            .await
            .map_err(|e| ZBusError::Failed(e.to_string()))?
            .map_err(ZBusError::Failed)?;
        Ok(())
    }

    /// Core level write (D-Bus-free; tests call this directly). The zbus
    /// wrapper emits `PropertiesChanged` after this succeeds.
    pub async fn set_level_inner(&self, percent: u8) -> Result<(), ZBusError> {
        if percent > 100 {
            return Err(ZBusError::Failed(format!(
                "percent {} out of range 0..100",
                percent
            )));
        }

        // Phase 2 i2c mode: the controller owns hardware + persistence.
        if self.commands.is_some() {
            return self.dispatch(AmpCommandKind::SetLevel(percent)).await;
        }

        let backend = self
            .backend
            .as_ref()
            .ok_or_else(|| ZBusError::Failed("no backend configured".into()))?;
        let mut state_guard = self.state.lock().await;
        let new_state = state_guard.with_percent(percent, &PERCENT_TO_RAW);

        let applied = backend
            .write_state(&new_state)
            .await
            .map_err(|e| ZBusError::Failed(e.summary()))?;

        // Commit state
        *state_guard = applied;

        // Persist
        if let Err(e) = self.state_file.save(&applied).await {
            warn!(error = %e, "Failed to persist state after SetLevel");
        }

        info!(
            percent,
            hw_level = applied.hardware_level(),
            muted = applied.muted,
            "SetLevel"
        );
        Ok(())
    }

    /// Core mute write (D-Bus-free; tests call this directly). The zbus
    /// wrapper emits `PropertiesChanged` after this succeeds.
    pub async fn set_mute_inner(&self, muted: bool) -> Result<(), ZBusError> {
        // Phase 2 i2c mode: the controller owns the mute state machine.
        if self.commands.is_some() {
            return self.dispatch(AmpCommandKind::SetMute(muted)).await;
        }

        let backend = self
            .backend
            .as_ref()
            .ok_or_else(|| ZBusError::Failed("no backend configured".into()))?;
        let mut state_guard = self.state.lock().await;
        let new_state = if muted {
            state_guard.mute()
        } else {
            state_guard.unmute()
        };

        let applied = backend
            .write_state(&new_state)
            .await
            .map_err(|e| ZBusError::Failed(e.summary()))?;

        *state_guard = applied;

        if let Err(e) = self.state_file.save(&applied).await {
            warn!(error = %e, "Failed to persist state after SetMute");
        }

        info!(muted = applied.muted, level = applied.level_raw, "SetMute");
        Ok(())
    }
}

/// The zbus interface definition for org.speaker.AudioManager1.
#[interface(name = "org.speaker.AudioManager1")]
impl AudioManagerInterface {
    /// Set the volume level as a percentage (0..100).
    /// Maps to the Merus A.Mstr Vol register via the perceptual curve.
    /// If muted, the level is still applied to the mixer (silence is
    /// guaranteed by the serial mute bit), so unmute is instant.
    pub async fn set_level(
        &self,
        percent: u8,
        #[zbus(signal_emitter)] signal_emitter: SignalEmitter<'_>,
    ) -> Result<(), ZBusError> {
        // Signals are emitted only after the hardware transaction succeeded,
        // so a failed command never announces state it did not apply.
        self.set_level_inner(percent).await?;
        self.level_changed(&signal_emitter).await?;
        self.muted_changed(&signal_emitter).await?;
        Ok(())
    }

    /// Set mute state (serial mute register; the mixer level is untouched).
    pub async fn set_mute(
        &self,
        muted: bool,
        #[zbus(signal_emitter)] signal_emitter: SignalEmitter<'_>,
    ) -> Result<(), ZBusError> {
        self.set_mute_inner(muted).await?;
        self.muted_changed(&signal_emitter).await?;
        self.level_changed(&signal_emitter).await?;
        Ok(())
    }

    /// Get the current target level in percent (0..100).
    /// This is the level the user set, not necessarily what's on hardware if muted.
    #[zbus(property)]
    pub async fn level(&self) -> u8 {
        let state = self.state.lock().await;
        state.level_percent(&PERCENT_TO_RAW)
    }

    /// Get the current mute state.
    #[zbus(property)]
    pub async fn muted(&self) -> bool {
        let state = self.state.lock().await;
        state.muted
    }

    /// Return a JSON-encoded [`AmpDiag`] snapshot for UI and web diagnostics.
    pub async fn get_diagnostics(&self) -> Result<String, ZBusError> {
        if let Some(diag_tx) = &self.diag_requests {
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            diag_tx.send(reply_tx).await.map_err(|_| {
                ZBusError::Failed("amp controller diagnostics channel closed".into())
            })?;
            let diag = reply_rx.await.map_err(|_| {
                ZBusError::Failed("amp controller dropped diagnostics reply".into())
            })?;
            return serde_json::to_string(&diag).map_err(|e| ZBusError::Failed(e.to_string()));
        }

        let (volume_percent, muted, tuning) = {
            let state = self.state.lock().await;
            (
                state.level_percent(&PERCENT_TO_RAW),
                state.muted,
                state.tuning,
            )
        };

        let diag = if let Some(dev) = &self.device {
            let i2c_bus = dev.i2c_bus();
            let i2c_address: Box<str> = dev.i2c_address().to_string().into();
            let profile_label: Box<str> = tuning.profile.label().into();
            let hw_settings = dev.read_settings_async().await.ok();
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
                    let health = if !live_faults.is_empty() {
                        HealthStatus::Error
                    } else if !latched_faults.is_empty() {
                        HealthStatus::Warning
                    } else {
                        HealthStatus::Healthy
                    };
                    AmpDiag {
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
                        error: None,
                        listening_profile: Some(profile_label),
                        volume_cap_db: Some(tuning.volume_cap_db),
                        power_mode_profile: pmp_display,
                        limiter_enabled,
                        limiter_threshold_dbfs,
                        limiter_slew,
                        soft_clip,
                    }
                }
                Err(e) => AmpDiag {
                    health: HealthStatus::Error,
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
                    listening_profile: None,
                    volume_cap_db: None,
                    power_mode_profile: None,
                    limiter_enabled: None,
                    limiter_threshold_dbfs: None,
                    limiter_slew: None,
                    soft_clip: None,
                },
            }
        } else {
            AmpDiag {
                volume_percent,
                muted,
                ..AmpDiag::unavailable("no amplifier diagnostics source attached")
            }
        };

        serde_json::to_string(&diag).map_err(|e| ZBusError::Failed(e.to_string()))
    }

    /// Clear latched amplifier faults on the hardware.
    pub async fn clear_faults(&self) -> Result<(), ZBusError> {
        if self.commands.is_some() {
            return self.dispatch(AmpCommandKind::ClearFaults).await;
        }
        if let Some(dev) = &self.device {
            return dev
                .clear_latched_errors_async()
                .await
                .map_err(|e| ZBusError::Failed(e.summary()));
        }
        Err(ZBusError::Failed("amp device unavailable".into()))
    }

    /// Apply a listening profile preset (`reference`, `everyday`, `high-output`, `late-night`, `custom`).
    pub async fn set_listening_profile(
        &self,
        profile: &str,
        #[zbus(signal_emitter)] signal_emitter: SignalEmitter<'_>,
    ) -> Result<(), ZBusError> {
        let parsed = ListeningProfile::parse(profile).map_err(ZBusError::Failed)?;
        self.dispatch(AmpCommandKind::SetListeningProfile(parsed))
            .await?;
        self.emit_all_tuning_changed(&signal_emitter).await?;
        Ok(())
    }

    /// Set the global master volume cap (`-24..=0 dB`).
    pub async fn set_volume_cap_db(
        &self,
        db: i16,
        #[zbus(signal_emitter)] signal_emitter: SignalEmitter<'_>,
    ) -> Result<(), ZBusError> {
        let db_i8 = i8::try_from(db).map_err(|_| {
            ZBusError::Failed(format!(
                "volume_cap_db {} out of range {}..={}",
                db,
                AmpTuning::MIN_VOLUME_CAP_DB,
                AmpTuning::MAX_VOLUME_CAP_DB
            ))
        })?;
        if !(AmpTuning::MIN_VOLUME_CAP_DB..=AmpTuning::MAX_VOLUME_CAP_DB).contains(&db_i8) {
            return Err(ZBusError::Failed(format!(
                "volume_cap_db {} out of range {}..={}",
                db,
                AmpTuning::MIN_VOLUME_CAP_DB,
                AmpTuning::MAX_VOLUME_CAP_DB
            )));
        }
        self.dispatch(AmpCommandKind::SetVolumeCapDb(db_i8)).await?;
        self.volume_cap_db_changed(&signal_emitter).await?;
        Ok(())
    }

    /// Set the MA12070P power mode profile (`pmp0`, `pmp2`, `pmp4`); switches profile to `custom`.
    pub async fn set_power_mode_profile(
        &self,
        profile: &str,
        #[zbus(signal_emitter)] signal_emitter: SignalEmitter<'_>,
    ) -> Result<(), ZBusError> {
        let parsed = AmpTuning::parse_pm_profile(profile).map_err(ZBusError::Failed)?;
        self.dispatch(AmpCommandKind::SetPowerModeProfile(parsed))
            .await?;
        self.power_mode_profile_changed(&signal_emitter).await?;
        self.listening_profile_changed(&signal_emitter).await?;
        Ok(())
    }

    /// Set the MA12070P limiter threshold (`-24..=-2 dBFS`); switches profile to `custom`.
    pub async fn set_limiter_threshold_dbfs(
        &self,
        dbfs: i16,
        #[zbus(signal_emitter)] signal_emitter: SignalEmitter<'_>,
    ) -> Result<(), ZBusError> {
        if !(AmpTuning::MIN_LIMITER_THRESHOLD_DBFS..=AmpTuning::MAX_LIMITER_THRESHOLD_DBFS)
            .contains(&dbfs)
        {
            return Err(ZBusError::Failed(format!(
                "limiter_threshold_dbfs {} out of range {}..={}",
                dbfs,
                AmpTuning::MIN_LIMITER_THRESHOLD_DBFS,
                AmpTuning::MAX_LIMITER_THRESHOLD_DBFS
            )));
        }
        self.dispatch(AmpCommandKind::SetLimiterThreshold(dbfs))
            .await?;
        self.limiter_threshold_dbfs_changed(&signal_emitter).await?;
        self.listening_profile_changed(&signal_emitter).await?;
        Ok(())
    }

    /// Set limiter attack and release slew rates (`slow`, `normal`, `fast`); switches profile to `custom`.
    pub async fn set_limiter_slew(
        &self,
        attack: &str,
        release: &str,
        #[zbus(signal_emitter)] signal_emitter: SignalEmitter<'_>,
    ) -> Result<(), ZBusError> {
        let parsed_attack = LimiterSlew::parse(attack).map_err(ZBusError::Failed)?;
        let parsed_release = LimiterSlew::parse(release).map_err(ZBusError::Failed)?;
        self.dispatch(AmpCommandKind::SetLimiterSlew(
            parsed_attack,
            parsed_release,
        ))
        .await?;
        self.limiter_attack_changed(&signal_emitter).await?;
        self.limiter_release_changed(&signal_emitter).await?;
        self.listening_profile_changed(&signal_emitter).await?;
        Ok(())
    }

    /// Enable or disable MA12070P soft-clipping (`0x0A` bit 7); switches profile to `custom`.
    pub async fn set_soft_clip(
        &self,
        enabled: bool,
        #[zbus(signal_emitter)] signal_emitter: SignalEmitter<'_>,
    ) -> Result<(), ZBusError> {
        self.dispatch(AmpCommandKind::SetSoftClip(enabled)).await?;
        self.soft_clip_changed(&signal_emitter).await?;
        self.listening_profile_changed(&signal_emitter).await?;
        Ok(())
    }

    /// Reset listening profile, tuning, and global volume cap to factory defaults (`everyday`, `0 dB`).
    pub async fn reset_amp_defaults(
        &self,
        #[zbus(signal_emitter)] signal_emitter: SignalEmitter<'_>,
    ) -> Result<(), ZBusError> {
        self.dispatch(AmpCommandKind::ResetAmpDefaults).await?;
        self.emit_all_tuning_changed(&signal_emitter).await?;
        Ok(())
    }

    /// Active listening profile (`reference`, `everyday`, `high-output`, `late-night`, `custom`).
    #[zbus(property)]
    pub async fn listening_profile(&self) -> String {
        self.state.lock().await.tuning.profile.as_str().to_string()
    }

    /// Global master volume cap in dB (`-24..=0`).
    #[zbus(property)]
    pub async fn volume_cap_db(&self) -> i16 {
        i16::from(self.state.lock().await.tuning.volume_cap_db)
    }

    /// Active MA12070P power mode profile (`pmp0`, `pmp2`, `pmp4`).
    #[zbus(property)]
    pub async fn power_mode_profile(&self) -> String {
        AmpTuning::pm_profile_str(self.state.lock().await.tuning.pm_profile).to_string()
    }

    /// Active MA12070P limiter threshold in dBFS (`-24..=-2`).
    #[zbus(property)]
    pub async fn limiter_threshold_dbfs(&self) -> i16 {
        self.state.lock().await.tuning.limiter_threshold_dbfs
    }

    /// Active MA12070P limiter attack slew (`slow`, `normal`, `fast`).
    #[zbus(property)]
    pub async fn limiter_attack(&self) -> String {
        self.state
            .lock()
            .await
            .tuning
            .limiter_attack
            .as_str()
            .to_string()
    }

    /// Active MA12070P limiter release slew (`slow`, `normal`, `fast`).
    #[zbus(property)]
    pub async fn limiter_release(&self) -> String {
        self.state
            .lock()
            .await
            .tuning
            .limiter_release
            .as_str()
            .to_string()
    }

    /// Active MA12070P soft-clipping state (`0x0A` bit 7).
    #[zbus(property)]
    pub async fn soft_clip(&self) -> bool {
        self.state.lock().await.tuning.soft_clip
    }
}

impl AudioManagerInterface {
    async fn emit_all_tuning_changed(
        &self,
        signal_emitter: &SignalEmitter<'_>,
    ) -> Result<(), ZBusError> {
        self.listening_profile_changed(signal_emitter).await?;
        self.volume_cap_db_changed(signal_emitter).await?;
        self.power_mode_profile_changed(signal_emitter).await?;
        self.limiter_threshold_dbfs_changed(signal_emitter).await?;
        self.limiter_attack_changed(signal_emitter).await?;
        self.limiter_release_changed(signal_emitter).await?;
        self.soft_clip_changed(signal_emitter).await?;
        Ok(())
    }
}

/// Export the AudioManagerInterface on the D-Bus object path.
pub async fn export_interface(
    connection: &Connection,
    interface: AudioManagerInterface,
) -> Result<(), ZBusError> {
    let object_server = connection.object_server();
    object_server.at("/org/speaker/amp", interface).await?;
    debug!("Exported org.speaker.AudioManager1 at /org/speaker/amp");
    Ok(())
}

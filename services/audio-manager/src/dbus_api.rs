//! D-Bus API for audio-manager (org.speaker.AudioManager1).

use std::sync::Arc;

use tracing::{debug, info, warn};
use zbus::fdo::Error as ZBusError;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, interface};

use crate::amp_backend::AmpBackend;
use crate::amp_controller::{AmpCommand, AmpCommandKind};
use crate::amp_state::AmpState;
use crate::state_file::StateFile;
use diagnostics::{AmpDiag, HealthStatus};
use speaker_hardware::AmpDevice;
use speaker_hardware::amp::PERCENT_TO_RAW;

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

        let (volume_percent, muted) = {
            let state = self.state.lock().await;
            (state.level_percent(&PERCENT_TO_RAW), state.muted)
        };

        let diag = if let Some(dev) = &self.device {
            let i2c_bus = dev.i2c_bus();
            let i2c_address: Box<str> = dev.i2c_address().to_string().into();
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
                        power_mode: Some(status.pm_mon.to_string().into()),
                        pm2_config: Some(status.pm2_config.to_string().into()),
                        dcu_monitor: Some(status.dcu_monitor.to_string().into()),
                        live_faults,
                        latched_faults,
                        error: None,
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
                },
            }
        } else {
            AmpDiag {
                health: HealthStatus::Healthy,
                volume_percent,
                muted,
                i2c_bus: 1,
                i2c_address: "0x20".into(),
                power_mode: None,
                pm2_config: None,
                dcu_monitor: None,
                live_faults: Vec::new(),
                latched_faults: Vec::new(),
                error: None,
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

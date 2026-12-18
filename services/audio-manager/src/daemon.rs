//! Daemon startup, D-Bus registration, and control-mode orchestration.
//!
//! Extracted from `main.rs` so all non-trivial startup, mode dispatch,
//! D-Bus name acquisition, and graceful shutdown logic can be exercised in
//! integration tests with mocked hardware backends and a private D-Bus bus.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use speaker_dsp::DspDevice;
use speaker_hardware::{AmpDevice, AmpI2cAddress, MA12070P_DEFAULT_I2C_BUS};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{info, warn};
use zbus::names::WellKnownName;

use crate::amp_backend::{AmpBackend, I2cAmpBackend, RealAmpBackend};
use crate::amp_controller::{AmpCommand, AmpController};
use crate::amp_gpio::{AmpGpio, AmpGpioConfig};
use crate::amp_state::AmpState;
use crate::config::Config;
use crate::dbus_api::AudioManagerInterface;
use crate::dsp_watch;
use crate::error::AmpError;
use crate::sources::control::{SourceControl, SourceController};
use crate::sources::dbus_sources::{
    AUDIO_SOURCES_OBJECT_PATH, AudioSourcesInterface, AudioSourcesSnapshot, SourceCommand,
    SourceCommandKind, export_sources_interface,
};
use crate::sources::manager::{SourceManager, SourceManagerConfig};
use crate::sources::mpd_volume_sync::run_mpd_volume_sync;
use crate::sources::registry::{ControlSpec, SourceRegistry};
use crate::state_file::StateFile;

/// Well-known D-Bus name owned by the audio-manager daemon.
pub const AUDIO_MANAGER_BUS_NAME: &str = "org.speaker.AudioManager";

/// Dependencies injected into [`run_i2c_with_deps`] for production or tests.
pub struct I2cDaemonDeps {
    /// Claimed (or mocked) amplifier GPIO lines.
    pub gpio: AmpGpio,
    /// Amplifier register/mute backend.
    pub backend: Arc<dyn AmpBackend>,
    /// Underlying hardware device handle.
    pub device: Arc<AmpDevice>,
    /// CamillaDSP client handle (used when `dsp_watch_enabled` is true).
    pub dsp_device: DspDevice,
    /// Optional pre-connected D-Bus connection (`None` connects to the system
    /// bus at the appropriate startup step).
    pub connection: Option<zbus::Connection>,
    /// External shutdown trigger (`None` uses OS SIGTERM/SIGINT).
    pub shutdown_rx: Option<mpsc::Receiver<()>>,
    /// Whether to emit `sd_notify` `READY=1` / `STOPPING=1` notifications.
    pub notify_systemd: bool,
}

/// Dependencies injected into [`run_alsa_with_deps`] for production or tests.
pub struct AlsaDaemonDeps {
    /// ALSA/I2C amplifier backend.
    pub backend: Arc<dyn AmpBackend>,
    /// Optional pre-connected D-Bus connection (`None` connects to the system
    /// bus at the appropriate startup step).
    pub connection: Option<zbus::Connection>,
    /// External shutdown trigger (`None` uses OS SIGTERM/SIGINT).
    pub shutdown_rx: Option<mpsc::Receiver<()>>,
    /// Whether to emit `sd_notify` `READY=1` / `STOPPING=1` notifications.
    pub notify_systemd: bool,
}

/// Main entry point for the audio-manager daemon.
///
/// # Errors
/// Returns an error when configuration dispatch, hardware open, D-Bus
/// registration, or graceful shutdown fails.
pub async fn run_daemon(config: Config) -> anyhow::Result<()> {
    info!(
        control_mode = %config.control_mode,
        alsa_card = %config.alsa_card,
        enable_pin = config.enable_gpio_pin,
        mute_pin = config.mute_gpio_pin,
        error_pin = config.error_gpio_pin,
        safety_tick = config.safety_tick,
        dsp_watch_enabled = config.dsp_watch_enabled,
        dsp_poll_interval_ms = config.dsp_poll_interval_ms,
        state_path = %config.state_path.display(),
        "Audio-manager configuration resolved"
    );

    match config.control_mode.as_str() {
        "i2c" => run_i2c_mode(config).await,
        "alsa" => run_alsa_mode(config).await,
        other => Err(anyhow::anyhow!("Unsupported control_mode '{other}'")),
    }
}

/// Requests the daemon's well-known D-Bus name on the given bus connection.
///
/// Shared by both control modes; returns the proxy (for name release on
/// shutdown) and the claimed name.
///
/// # Errors
/// Returns [`AmpError::DBusNameTaken`] if another primary owner already holds
/// the name, or a D-Bus transport error.
pub async fn claim_dbus_name<'conn>(
    connection: &'conn zbus::Connection,
) -> anyhow::Result<(zbus::fdo::DBusProxy<'conn>, WellKnownName<'conn>)> {
    let fdo = zbus::fdo::DBusProxy::new(connection).await?;
    let name: WellKnownName = AUDIO_MANAGER_BUS_NAME
        .try_into()
        .context("Invalid well-known name")?;
    let request_result = fdo
        .request_name(
            name.clone(),
            zbus::fdo::RequestNameFlags::AllowReplacement | zbus::fdo::RequestNameFlags::DoNotQueue,
        )
        .await
        .context("Failed to call RequestName")?;
    if request_result != zbus::fdo::RequestNameReply::PrimaryOwner {
        return Err(AmpError::DBusNameTaken.into());
    }
    info!("D-Bus name org.speaker.AudioManager acquired");
    Ok((fdo, name))
}

/// Loads the persisted amp state, falling back to defaults on failure.
#[must_use]
pub fn load_persisted_state(state_path: &Path) -> AmpState {
    StateFile::new(state_path).load().unwrap_or_else(|e| {
        warn!(error = %e, "Failed to load state file, using defaults");
        AmpState::default()
    })
}

/// Waits for SIGTERM or SIGINT and logs the shutdown reason.
async fn wait_shutdown_signal() {
    let mut sigterm = signal(SignalKind::terminate()).expect("SIGTERM handler");
    let mut sigint = signal(SignalKind::interrupt()).expect("SIGINT handler");
    tokio::select! {
        _ = sigterm.recv() => info!("Received SIGTERM, shutting down gracefully"),
        _ = sigint.recv() => info!("Received SIGINT, shutting down gracefully"),
    }
}

fn spawn_gpio_error_watcher(gpio: AmpGpio) -> mpsc::Receiver<()> {
    let (edge_tx, edge_rx) = mpsc::channel::<()>(16);
    let edge_tx_close = edge_tx.clone();
    tokio::task::spawn_blocking(move || {
        gpio.watch_error_edges(
            move || edge_tx.blocking_send(()).is_ok(),
            move || !edge_tx_close.is_closed(),
        );
    });
    edge_rx
}

fn spawn_fault_emitter(
    connection: zbus::Connection,
    mut fault_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while fault_rx.changed().await.is_ok() {
            if let Ok(iface_ref) = connection
                .object_server()
                .interface::<_, AudioManagerInterface>("/org/speaker/amp")
                .await
            {
                let iface = iface_ref.get().await;
                if let Err(e) = iface.fault_active_changed(iface_ref.signal_emitter()).await {
                    tracing::debug!(error = %e, "Failed to emit FaultActive PropertiesChanged");
                }
            }
        }
    })
}

struct SourcesSubsystem {
    aux_handles: Vec<JoinHandle<()>>,
    source_cmd_tx: Option<mpsc::Sender<SourceCommand>>,
    manager_handle: Option<JoinHandle<()>>,
    exported: bool,
}

impl SourcesSubsystem {
    fn disabled() -> Self {
        Self {
            aux_handles: Vec::new(),
            source_cmd_tx: None,
            manager_handle: None,
            exported: false,
        }
    }

    async fn shutdown(mut self, connection: &zbus::Connection) {
        for handle in self.aux_handles {
            abort_and_rethrow(handle).await;
        }
        if let Some(tx) = self.source_cmd_tx.take() {
            let _ = tx
                .send(SourceCommand::fire_and_forget(SourceCommandKind::Shutdown))
                .await;
        }
        if let Some(handle) = self.manager_handle {
            join_and_rethrow(handle).await;
        }
        if self.exported {
            let _ = connection
                .object_server()
                .remove::<AudioSourcesInterface, _>(AUDIO_SOURCES_OBJECT_PATH)
                .await;
        }
    }
}

async fn start_sources_subsystem(
    config: &Config,
    connection: &zbus::Connection,
    cmd_tx: &mpsc::Sender<AmpCommand>,
    amp_level_rx: watch::Receiver<u8>,
    dsp_device: DspDevice,
) -> anyhow::Result<SourcesSubsystem> {
    if !config.dsp_watch_enabled {
        warn!(
            "DSP stream-lifecycle watcher disabled by configuration: /org/speaker/sources \
             is not exported and no lifecycle source can emit StreamStarting (amp stays \
             hardware-muted while no stream runs; idle SetMute(false) records intent only)"
        );
        return Ok(SourcesSubsystem::disabled());
    }

    let source_registry = SourceRegistry::from_definitions(config.sources.clone())
        .map_err(|e| anyhow::anyhow!("Invalid sources configuration: {e}"))?;
    let source_snapshot = AudioSourcesSnapshot::new(config.auto_switch_policy);
    let (source_cmd_tx, source_cmd_rx) = mpsc::channel(32);
    let sources_iface = AudioSourcesInterface::new(source_snapshot.clone(), source_cmd_tx.clone());
    let sources_emitter = export_sources_interface(connection, sources_iface)
        .await
        .context("Failed to export /org/speaker/sources D-Bus object")?;

    let mut aux_handles = Vec::new();
    aux_handles.push(tokio::spawn(dsp_watch::run(
        dsp_device.clone(),
        cmd_tx.clone(),
        Some(source_cmd_tx.clone()),
        Duration::from_millis(config.dsp_poll_interval_ms),
    )));

    let source_control: Arc<dyn SourceControl> = Arc::new(SourceController::from_registry(
        &source_registry,
        Some(connection.clone()),
    ));
    for def in source_registry.definitions() {
        if let ControlSpec::MpdTcp { host, port } = &def.control {
            let mpd = speaker_mpd::MpdDevice::with_endpoint(host.clone(), *port);
            aux_handles.push(tokio::spawn(run_mpd_volume_sync(
                def.id.clone(),
                mpd,
                source_snapshot.clone(),
                cmd_tx.clone(),
                amp_level_rx.clone(),
                Some(connection.clone()),
            )));
        }
    }

    let source_mgr = SourceManager::new(
        source_registry,
        SourceManagerConfig {
            camilladsp_config_path: config.camilladsp_config_path.clone(),
            source_state_path: config.source_state_path.clone(),
            default_policy: config.auto_switch_policy,
        },
        dsp_device,
        source_control,
        source_snapshot,
        Some((connection.clone(), sources_emitter)),
    );
    let manager_cmd_tx = source_cmd_tx.clone();
    let manager_handle = tokio::spawn(source_mgr.run_with_alsa_loopback(
        source_cmd_tx,
        source_cmd_rx,
        Some(connection.clone()),
    ));
    info!(
        poll_interval_ms = config.dsp_poll_interval_ms,
        "DSP stream-lifecycle and multi-source loopback watchers enabled"
    );
    Ok(SourcesSubsystem {
        aux_handles,
        source_cmd_tx: Some(manager_cmd_tx),
        manager_handle: Some(manager_handle),
        exported: true,
    })
}

fn spawn_signal_shutdown_forwarder() -> (mpsc::Receiver<()>, JoinHandle<()>) {
    let (shutdown_tx, shutdown_rx) = mpsc::channel::<()>(1);
    let signal_task = tokio::spawn(async move {
        wait_shutdown_signal().await;
        let _ = shutdown_tx.send(()).await;
    });
    (shutdown_rx, signal_task)
}

async fn join_and_rethrow(handle: JoinHandle<()>) {
    if let Err(e) = handle.await
        && e.is_panic()
    {
        std::panic::resume_unwind(e.into_panic());
    }
}

async fn abort_and_rethrow(handle: JoinHandle<()>) {
    handle.abort();
    join_and_rethrow(handle).await;
}

async fn export_amp_interface(
    connection: &zbus::Connection,
    interface: AudioManagerInterface,
) -> anyhow::Result<()> {
    let inserted = connection
        .object_server()
        .at("/org/speaker/amp", interface)
        .await
        .context("Failed to export D-Bus object")?;
    if !inserted {
        return Err(anyhow::anyhow!(
            "/org/speaker/amp is already registered on this D-Bus connection"
        ));
    }
    Ok(())
}

async fn remove_amp_interface(connection: &zbus::Connection) {
    let _ = connection
        .object_server()
        .remove::<AudioManagerInterface, _>("/org/speaker/amp")
        .await;
}

fn notify_systemd_if_enabled(
    enabled: bool,
    state: &sd_notify::NotifyState,
    label: &str,
) -> anyhow::Result<()> {
    if enabled {
        sd_notify::notify(true, std::slice::from_ref(state))
            .with_context(|| format!("Failed to notify systemd {label}"))?;
    }
    Ok(())
}

/// Phase 2 i2c mode: event-driven sole hardware supervisor.
async fn run_i2c_mode(config: Config) -> anyhow::Result<()> {
    let gpio_cfg = AmpGpioConfig {
        enable: config.enable_gpio_pin,
        mute: config.mute_gpio_pin,
        booster: config.booster_gpio_pin,
        error: config.error_gpio_pin,
    };
    let gpio = tokio::task::spawn_blocking(move || AmpGpio::open(gpio_cfg))
        .await
        .context("GPIO open task panicked")?
        .context("Failed to claim amp GPIO lines")?;

    let backend = I2cAmpBackend::open(MA12070P_DEFAULT_I2C_BUS, AmpI2cAddress::default())
        .await
        .context("Failed to open I2C amp backend")?;
    let device = backend.device().clone();

    run_i2c_with_deps(
        config,
        I2cDaemonDeps {
            gpio,
            backend: Arc::new(backend),
            device,
            dsp_device: DspDevice::new(),
            connection: None,
            shutdown_rx: None,
            notify_systemd: true,
        },
    )
    .await
}

async fn resolve_dbus_connection(
    injected: Option<zbus::Connection>,
) -> anyhow::Result<zbus::Connection> {
    match injected {
        Some(conn) => Ok(conn),
        None => zbus::Connection::system()
            .await
            .context("Failed to connect to system D-Bus"),
    }
}

/// Runs the i2c daemon supervisor using injected hardware, DSP, and D-Bus dependencies.
///
/// # Errors
/// Returns an error if `boot_init`, D-Bus name/object export, or shutdown
/// persistence fails.
pub async fn run_i2c_with_deps(config: Config, deps: I2cDaemonDeps) -> anyhow::Result<()> {
    let I2cDaemonDeps {
        gpio,
        backend,
        device,
        dsp_device,
        connection,
        shutdown_rx,
        notify_systemd,
    } = deps;

    let state_file = StateFile::new(&config.state_path);
    let persisted = load_persisted_state(&config.state_path);

    let mut controller =
        AmpController::new(backend, device, gpio.clone(), state_file.clone(), persisted);
    let diag_tx = controller.diag_sender();
    controller
        .boot_init(persisted)
        .await
        .context("Amp boot bring-up failed")?;

    let edge_rx = spawn_gpio_error_watcher(gpio);
    let connection = resolve_dbus_connection(connection).await?;
    let (fdo, name_for_release) = claim_dbus_name(&connection).await?;
    let (cmd_tx, cmd_rx) = mpsc::channel::<AmpCommand>(32);

    let mirror = controller.mirror();
    let fault_flag = controller.fault_flag();
    let fault_rx = controller.subscribe_fault();
    let interface =
        AudioManagerInterface::with_commands(mirror.clone(), state_file.clone(), cmd_tx.clone())
            .with_diag_channel(diag_tx)
            .with_fault_flag(fault_flag);
    if let Err(e) = export_amp_interface(&connection, interface).await {
        let _ = fdo.release_name(name_for_release).await;
        return Err(e);
    }

    let fault_task = spawn_fault_emitter(connection.clone(), fault_rx);
    let sources = match start_sources_subsystem(
        &config,
        &connection,
        &cmd_tx,
        controller.subscribe_level(),
        dsp_device,
    )
    .await
    {
        Ok(s) => s,
        Err(e) => {
            abort_and_rethrow(fault_task).await;
            remove_amp_interface(&connection).await;
            let _ = fdo.release_name(name_for_release).await;
            return Err(e);
        }
    };

    if let Err(e) =
        notify_systemd_if_enabled(notify_systemd, &sd_notify::NotifyState::Ready, "READY=1")
    {
        sources.shutdown(&connection).await;
        abort_and_rethrow(fault_task).await;
        remove_amp_interface(&connection).await;
        let _ = fdo.release_name(name_for_release).await;
        return Err(e);
    }
    info!("Audio manager ready (i2c mode), entering event loop");

    let (active_shutdown_rx, signal_task) = match shutdown_rx {
        Some(rx) => (rx, None),
        None => {
            let (rx, task) = spawn_signal_shutdown_forwarder();
            (rx, Some(task))
        }
    };

    controller
        .run(
            cmd_rx,
            Some(edge_rx),
            active_shutdown_rx,
            config.safety_tick,
        )
        .await;

    if let Some(task) = signal_task {
        abort_and_rethrow(task).await;
    }
    sources.shutdown(&connection).await;
    abort_and_rethrow(fault_task).await;
    remove_amp_interface(&connection).await;

    let final_state = *mirror.lock().await;
    let save_res = state_file.save(&final_state).await;
    let release_res = fdo.release_name(name_for_release).await;
    save_res?;
    release_res?;
    notify_systemd_if_enabled(
        notify_systemd,
        &sd_notify::NotifyState::Stopping,
        "STOPPING=1",
    )?;

    info!("Audio manager stopped cleanly (i2c mode)");
    Ok(())
}

/// Legacy alsa mode (kernel-driver mixer + I2C serial mute).
async fn run_alsa_mode(config: Config) -> anyhow::Result<()> {
    let backend = RealAmpBackend::open(&config.alsa_card)
        .await
        .context("Failed to open ALSA backend for amp hardware validation")?;
    info!(card = %config.alsa_card, "Hardware validation passed");

    run_alsa_with_deps(
        config,
        AlsaDaemonDeps {
            backend: Arc::new(backend),
            connection: None,
            shutdown_rx: None,
            notify_systemd: true,
        },
    )
    .await
}

/// Runs the legacy ALSA daemon mode using injected backend and D-Bus dependencies.
///
/// # Errors
/// Returns an error if D-Bus name/object export, initial hardware state write,
/// or shutdown persistence fails.
pub async fn run_alsa_with_deps(config: Config, deps: AlsaDaemonDeps) -> anyhow::Result<()> {
    let AlsaDaemonDeps {
        backend,
        connection,
        shutdown_rx,
        notify_systemd,
    } = deps;

    let connection = resolve_dbus_connection(connection).await?;
    let (fdo, name_for_release) = claim_dbus_name(&connection).await?;
    if let Err(e) =
        notify_systemd_if_enabled(notify_systemd, &sd_notify::NotifyState::Ready, "READY=1")
    {
        let _ = fdo.release_name(name_for_release).await;
        return Err(e);
    }

    let state_file = StateFile::new(&config.state_path);
    let persisted = load_persisted_state(&config.state_path);
    let applied = match backend
        .write_state(&persisted)
        .await
        .context("Failed to apply persisted state to hardware")
    {
        Ok(applied) => applied,
        Err(e) => {
            let _ = fdo.release_name(name_for_release).await;
            return Err(e);
        }
    };
    info!(
        level = applied.level_raw,
        muted = applied.muted,
        "Restored amp state"
    );

    let state = Arc::new(tokio::sync::Mutex::new(applied));
    let interface = AudioManagerInterface::new(state.clone(), backend, state_file.clone());
    if let Err(e) = export_amp_interface(&connection, interface).await {
        let _ = fdo.release_name(name_for_release).await;
        return Err(e);
    }

    info!("Audio manager ready, entering event loop");

    match shutdown_rx {
        Some(mut rx) => {
            let _ = rx.recv().await;
        }
        None => wait_shutdown_signal().await,
    }

    remove_amp_interface(&connection).await;
    let final_state = *state.lock().await;
    let save_res = state_file.save(&final_state).await;
    let release_res = fdo.release_name(name_for_release).await;
    save_res?;
    release_res?;
    notify_systemd_if_enabled(
        notify_systemd,
        &sd_notify::NotifyState::Stopping,
        "STOPPING=1",
    )?;

    info!("Audio manager stopped cleanly");
    Ok(())
}

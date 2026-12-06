//! Network settings UI controller, row mapping, and dedicated Tokio D-Bus worker.
//!
//! All D-Bus / `NetworkManager` I/O runs on a dedicated worker thread hosting a
//! `current_thread` Tokio runtime (`M-NO-DBUS-ON-RENDER-THREAD`). The Slint UI
//! thread only sends [`NetworkCommand`]s and applies [`NetworkUiUpdate`]s.

use std::fmt;
use std::rc::Rc;
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use slint::{Model, ModelRc, SharedString, VecModel};
use tokio::sync::mpsc as tokio_mpsc;

use crate::network::{
    CheckpointHandle, DEFAULT_CHECKPOINT_TIMEOUT_SECS, IpTarget, Ipv4Config, NetworkClient,
    NetworkSnapshotView, StaticIpv4Config, WifiNetworkInfo,
};

use super::generated::{MainWindow, WifiNetworkRow};

/// Commands sent from Slint UI callbacks to the network worker thread.
#[derive(Clone, PartialEq, Eq)]
pub enum NetworkCommand {
    /// Re-query the current `NetworkManager` snapshot.
    Refresh,
    /// Trigger a Wi-Fi access-point scan.
    ScanWifi,
    /// Connect to a Wi-Fi network (or hidden SSID).
    ConnectWifi {
        /// Target SSID.
        ssid: Box<str>,
        /// Optional passphrase (`None` or empty for Open).
        password: Option<Box<str>>,
        /// `true` when joining a hidden SSID.
        hidden: bool,
    },
    /// Disconnect the active Wi-Fi connection.
    DisconnectWifi,
    /// Forget a saved Wi-Fi profile.
    ForgetWifi {
        /// Profile SSID to remove.
        ssid: Box<str>,
    },
    /// Apply DHCP or static IPv4 settings to Ethernet or Wi-Fi.
    ApplyIpv4 {
        /// Target interface/profile.
        target: IpTarget,
        /// Desired IPv4 configuration.
        config: Ipv4Config,
    },
    /// Confirm the active static IPv4 checkpoint (`CheckpointDestroy`).
    KeepCheckpoint,
    /// Revert the active static IPv4 checkpoint (`CheckpointRollback`).
    RevertCheckpoint,
    /// Delete all saved Wi-Fi profiles and reset Ethernet to DHCP.
    FactoryReset,
}

impl fmt::Debug for NetworkCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refresh => f.write_str("Refresh"),
            Self::ScanWifi => f.write_str("ScanWifi"),
            Self::ConnectWifi {
                ssid,
                password,
                hidden,
            } => f
                .debug_struct("ConnectWifi")
                .field("ssid", ssid)
                .field("password", &password.as_ref().map(|_pw| "[redacted]"))
                .field("hidden", hidden)
                .finish(),
            Self::DisconnectWifi => f.write_str("DisconnectWifi"),
            Self::ForgetWifi { ssid } => f.debug_struct("ForgetWifi").field("ssid", ssid).finish(),
            Self::ApplyIpv4 { target, config } => f
                .debug_struct("ApplyIpv4")
                .field("target", target)
                .field("config", config)
                .finish(),
            Self::KeepCheckpoint => f.write_str("KeepCheckpoint"),
            Self::RevertCheckpoint => f.write_str("RevertCheckpoint"),
            Self::FactoryReset => f.write_str("FactoryReset"),
        }
    }
}

/// Incremental state update pushed from the network worker to the Slint UI thread.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkUiUpdate {
    /// Latest `NetworkManager` snapshot.
    pub snapshot: NetworkSnapshotView,
    /// `true` while a Wi-Fi scan is in progress.
    pub scanning: bool,
    /// `true` while a mutating operation (connect, apply IP, reset) is in flight.
    pub busy: bool,
    /// Optional inline error banner text (`Some("")` clears, `None` leaves unchanged).
    pub error_banner: Option<Box<str>>,
    /// One-shot bottom toast notification.
    pub toast: Option<Box<str>>,
    /// Remaining seconds for an active static IPv4 rollback checkpoint.
    pub checkpoint_secs: Option<u32>,
}

/// Shell-side dedup gate so unchanged snapshots do not churn Slint models.
#[derive(Debug, Default)]
pub struct NetworkUiController {
    last: Option<NetworkUiUpdate>,
}

impl NetworkUiController {
    /// Returns `true` when `update` should be applied to the Slint window.
    pub fn accepts(&mut self, update: &NetworkUiUpdate) -> bool {
        let one_shot = update.toast.is_some() || update.error_banner.is_some();
        if !one_shot && self.last.as_ref() == Some(update) {
            return false;
        }
        self.last = Some(update.clone());
        true
    }
}

/// Maps a [`WifiNetworkInfo`] domain entry into a Slint [`WifiNetworkRow`].
#[must_use]
pub fn wifi_network_row(info: &WifiNetworkInfo) -> WifiNetworkRow {
    WifiNetworkRow {
        ssid: SharedString::from(info.ssid.as_ref()),
        security_label: SharedString::from(info.security.badge()),
        signal_strength: i32::from(info.strength),
        connected: info.connected,
        saved: info.saved,
        secured: info.security.requires_auth(),
        ip4_cidr: info
            .ip4_cidr
            .as_deref()
            .map(SharedString::from)
            .unwrap_or_default(),
        is_static: info.is_static,
    }
}

/// Applies a [`NetworkUiUpdate`] onto `window` on the Slint event loop thread.
pub fn apply_network_update(window: &MainWindow, update: &NetworkUiUpdate) {
    window.set_network_scanning(update.scanning);
    window.set_network_busy(update.busy);

    let snap = &update.snapshot;
    if let Some(eth) = &snap.ethernet {
        window.set_network_eth_present(true);
        window.set_network_eth_interface(SharedString::from(eth.interface.as_ref()));
        window.set_network_eth_connected(eth.connected);
        window.set_network_eth_is_static(eth.is_static);
        window.set_network_eth_ip4_cidr(
            eth.ip4_cidr
                .as_deref()
                .map(SharedString::from)
                .unwrap_or_default(),
        );
        window.set_network_eth_gateway(
            eth.gateway
                .as_deref()
                .map(SharedString::from)
                .unwrap_or_default(),
        );
        window.set_network_eth_dns(
            eth.dns
                .as_deref()
                .map(SharedString::from)
                .unwrap_or_default(),
        );
    } else {
        window.set_network_eth_present(false);
        window.set_network_eth_connected(false);
        window.set_network_eth_is_static(false);
        window.set_network_eth_ip4_cidr(SharedString::default());
        window.set_network_eth_gateway(SharedString::default());
        window.set_network_eth_dns(SharedString::default());
    }

    let rows: Vec<WifiNetworkRow> = snap.wifi_networks.iter().map(wifi_network_row).collect();
    window.set_network_wifi_rows(ModelRc::from(Rc::new(VecModel::from(rows))));

    if let Some(err) = &update.error_banner {
        window.set_network_error_banner(SharedString::from(err.as_ref()));
    }

    match update.checkpoint_secs {
        Some(secs) => {
            window.set_network_checkpoint_active(true);
            window.set_network_checkpoint_secs(i32::try_from(secs).unwrap_or(30));
        }
        None => {
            window.set_network_checkpoint_active(false);
        }
    }

    if let Some(toast) = &update.toast {
        let seq = window.get_network_toast_seq().wrapping_add(1);
        window.set_network_toast_seq(seq);
        window.set_network_toast_text(SharedString::from(toast.as_ref()));
        window.set_network_toast_visible(true);
    }
}

/// Validates and parses user-entered IPv4 modal strings into an [`Ipv4Config`].
///
/// # Errors
/// Returns a concise user-facing validation error string when `is_static` is
/// `true` and any IPv4, CIDR, gateway, or DNS string is invalid.
pub fn parse_ipv4_modal_input(
    is_static: bool,
    cidr: &str,
    gateway: &str,
    dns: &str,
) -> Result<Ipv4Config, String> {
    if !is_static {
        return Ok(Ipv4Config::Dhcp);
    }
    StaticIpv4Config::parse_fields(cidr, gateway, dns).map(Ipv4Config::Static)
}

/// Resolves a Wi-Fi row index on `window` into its SSID and metadata.
#[must_use]
pub fn wifi_row_at(window: &MainWindow, idx: i32) -> Option<WifiNetworkRow> {
    let Ok(index) = usize::try_from(idx) else {
        return None;
    };
    window.get_network_wifi_rows().row_data(index)
}

/// Spawns the dedicated network worker thread, connecting to `NetworkManager` on
/// the worker thread so the Slint render thread never blocks on D-Bus.
///
/// If `NetworkManager` is unavailable on the system bus, logs a warning and
/// publishes an informative error banner without panicking.
///
/// # Panics
/// Panics if the OS refuses to spawn the worker thread or the Tokio
/// `current_thread` runtime fails to initialize.
#[must_use]
pub fn spawn_live_network_worker(
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<NetworkCommand>,
    ui_tx: std_mpsc::Sender<NetworkUiUpdate>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("network-dbus-worker".to_owned())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("network worker tokio runtime");

            rt.block_on(async move {
                loop {
                    match NetworkClient::connect_nm().await {
                        Ok(client) => {
                            run_worker_loop(client, cmd_rx, ui_tx, DEFAULT_CHECKPOINT_TIMEOUT_SECS)
                                .await;
                            break;
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err.summary(),
                                "NetworkManager D-Bus unavailable; retrying in 5s"
                            );
                            let _ = ui_tx.send(NetworkUiUpdate {
                                error_banner: Some(err.summary().into_boxed_str()),
                                ..NetworkUiUpdate::default()
                            });
                            tokio::select! {
                                () = tokio::time::sleep(Duration::from_secs(5)) => {}
                                maybe_cmd = cmd_rx.recv() => {
                                    if maybe_cmd.is_none() {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            });
        })
        .expect("spawn network-dbus-worker thread")
}

/// Spawns the dedicated network worker thread driving `client` over Tokio.
///
/// # Panics
/// Panics if the OS refuses to spawn the worker thread or the Tokio
/// `current_thread` runtime fails to initialize.
#[must_use]
pub fn spawn_network_worker(
    client: NetworkClient,
    cmd_rx: tokio_mpsc::UnboundedReceiver<NetworkCommand>,
    ui_tx: std_mpsc::Sender<NetworkUiUpdate>,
) -> std::thread::JoinHandle<()> {
    spawn_network_worker_with_timeout(client, cmd_rx, ui_tx, DEFAULT_CHECKPOINT_TIMEOUT_SECS)
}

/// Like [`spawn_network_worker`] with an explicit static-IPv4 rollback window.
///
/// # Panics
/// Panics if the OS refuses to spawn the worker thread or the Tokio
/// `current_thread` runtime fails to initialize.
#[must_use]
pub fn spawn_network_worker_with_timeout(
    client: NetworkClient,
    cmd_rx: tokio_mpsc::UnboundedReceiver<NetworkCommand>,
    ui_tx: std_mpsc::Sender<NetworkUiUpdate>,
    checkpoint_timeout_secs: u32,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("network-dbus-worker".to_owned())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("network worker tokio runtime");

            rt.block_on(run_worker_loop(
                client,
                cmd_rx,
                ui_tx,
                checkpoint_timeout_secs,
            ));
        })
        .expect("spawn network-dbus-worker thread")
}

async fn refresh_snapshot(
    client: &NetworkClient,
    current_snap: &mut NetworkSnapshotView,
    context: &str,
) -> Option<Box<str>> {
    match client.snapshot().await {
        Ok(snap) => {
            *current_snap = snap;
            None
        }
        Err(err) => {
            let summary = err.summary().into_boxed_str();
            tracing::warn!(error = %summary, "{context}");
            Some(summary)
        }
    }
}

struct CheckpointState {
    handle: CheckpointHandle,
    deadline: tokio::time::Instant,
    tick: tokio::time::Interval,
}

impl CheckpointState {
    fn new(handle: CheckpointHandle) -> Self {
        let now = tokio::time::Instant::now();
        let deadline = now + Duration::from_secs(u64::from(handle.timeout_secs));
        let mut tick =
            tokio::time::interval_at(now + Duration::from_secs(1), Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        Self {
            handle,
            deadline,
            tick,
        }
    }
}

type ActiveCheckpoint = Option<CheckpointState>;

fn active_handle(cp: &ActiveCheckpoint) -> Option<CheckpointHandle> {
    cp.as_ref().map(|state| state.handle.clone())
}

fn checkpoint_remaining_secs(cp: Option<&CheckpointState>) -> Option<u32> {
    cp.map(|cp| {
        let rem = cp
            .deadline
            .saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            0
        } else {
            let ceil_secs = rem
                .as_secs()
                .saturating_add(u64::from(rem.subsec_nanos() > 0));
            u32::try_from(ceil_secs).unwrap_or(u32::MAX)
        }
    })
}

async fn run_worker_loop(
    client: NetworkClient,
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<NetworkCommand>,
    ui_tx: std_mpsc::Sender<NetworkUiUpdate>,
    checkpoint_timeout_secs: u32,
) {
    let mut current_snap = NetworkSnapshotView::default();
    let initial_err =
        refresh_snapshot(&client, &mut current_snap, "initial network snapshot").await;
    let mut active_checkpoint: ActiveCheckpoint = None;

    let _ = ui_tx.send(NetworkUiUpdate {
        snapshot: current_snap.clone(),
        error_banner: initial_err,
        ..NetworkUiUpdate::default()
    });

    loop {
        tokio::select! {
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };
                handle_command(
                    &client,
                    cmd,
                    &mut current_snap,
                    &mut active_checkpoint,
                    &ui_tx,
                    checkpoint_timeout_secs,
                ).await;
            }
            () = client.wait_for_change() => {
                let err = refresh_snapshot(&client, &mut current_snap, "network change snapshot").await;
                let _ = ui_tx.send(NetworkUiUpdate {
                    snapshot: current_snap.clone(),
                    error_banner: err,
                    checkpoint_secs: checkpoint_remaining_secs(active_checkpoint.as_ref()),
                    ..NetworkUiUpdate::default()
                });
            }
            () = async {
                if let Some(cp) = active_checkpoint.as_mut() {
                    cp.tick.tick().await;
                }
            }, if active_checkpoint.is_some() => {
                let remaining = checkpoint_remaining_secs(active_checkpoint.as_ref()).unwrap_or(0);
                if remaining == 0 {
                    if let Some(handle_owned) = active_handle(&active_checkpoint) {
                        match client.revert_checkpoint(&handle_owned).await {
                            Ok(()) => {
                                active_checkpoint = None;
                                let _ = refresh_snapshot(&client, &mut current_snap, "post-expiry snapshot").await;
                                let _ = ui_tx.send(NetworkUiUpdate {
                                    snapshot: current_snap.clone(),
                                    toast: Some(
                                        format!(
                                            "Static IPv4 reverted ({}s timer expired)",
                                            handle_owned.timeout_secs
                                        )
                                        .into_boxed_str(),
                                    ),
                                    checkpoint_secs: None,
                                    ..NetworkUiUpdate::default()
                                });
                            }
                            Err(err) => {
                                tracing::warn!(error = %err.summary(), "checkpoint expiry revert failed");
                                let _ = ui_tx.send(NetworkUiUpdate {
                                    snapshot: current_snap.clone(),
                                    error_banner: Some(err.summary().into_boxed_str()),
                                    checkpoint_secs: Some(0),
                                    ..NetworkUiUpdate::default()
                                });
                            }
                        }
                    }
                } else {
                    let _ = ui_tx.send(NetworkUiUpdate {
                        snapshot: current_snap.clone(),
                        checkpoint_secs: Some(remaining),
                        ..NetworkUiUpdate::default()
                    });
                }
            }
        }
    }
}

async fn handle_command(
    client: &NetworkClient,
    cmd: NetworkCommand,
    current_snap: &mut NetworkSnapshotView,
    active_checkpoint: &mut ActiveCheckpoint,
    ui_tx: &std_mpsc::Sender<NetworkUiUpdate>,
    checkpoint_timeout_secs: u32,
) {
    let checkpoint_secs = checkpoint_remaining_secs(active_checkpoint.as_ref());

    match cmd {
        NetworkCommand::Refresh => {
            let err = refresh_snapshot(client, current_snap, "network refresh snapshot").await;
            let _ = ui_tx.send(NetworkUiUpdate {
                snapshot: current_snap.clone(),
                error_banner: err,
                checkpoint_secs,
                ..NetworkUiUpdate::default()
            });
        }
        NetworkCommand::ScanWifi => {
            let _ = ui_tx.send(NetworkUiUpdate {
                snapshot: current_snap.clone(),
                scanning: true,
                checkpoint_secs,
                ..NetworkUiUpdate::default()
            });
            let res = client.scan_wifi().await;
            let snap_err =
                refresh_snapshot(client, current_snap, "post-scan network snapshot").await;
            let _ = ui_tx.send(NetworkUiUpdate {
                snapshot: current_snap.clone(),
                scanning: false,
                error_banner: res.err().map(|e| e.summary().into_boxed_str()).or(snap_err),
                checkpoint_secs,
                ..NetworkUiUpdate::default()
            });
        }
        NetworkCommand::ConnectWifi {
            ssid,
            password,
            hidden,
        } => {
            handle_connect_wifi(
                client,
                &ssid,
                password.as_deref(),
                hidden,
                current_snap,
                checkpoint_secs,
                ui_tx,
            )
            .await;
        }
        NetworkCommand::DisconnectWifi => {
            let res = client.disconnect_wifi().await;
            send_action_result(
                client,
                res,
                "Disconnected Wi-Fi".into(),
                current_snap,
                checkpoint_secs,
                ui_tx,
            )
            .await;
        }
        NetworkCommand::ForgetWifi { ssid } => {
            let res = client.forget_wifi(&ssid).await;
            send_action_result(
                client,
                res,
                format!("Forgot {ssid}").into_boxed_str(),
                current_snap,
                checkpoint_secs,
                ui_tx,
            )
            .await;
        }
        NetworkCommand::ApplyIpv4 { target, config } => {
            handle_apply_ipv4(
                client,
                &target,
                &config,
                current_snap,
                active_checkpoint,
                ui_tx,
                checkpoint_timeout_secs,
            )
            .await;
        }
        NetworkCommand::KeepCheckpoint
        | NetworkCommand::RevertCheckpoint
        | NetworkCommand::FactoryReset => {
            handle_checkpoint_or_reset(client, cmd, current_snap, active_checkpoint, ui_tx).await;
        }
    }
}

async fn handle_checkpoint_or_reset(
    client: &NetworkClient,
    cmd: NetworkCommand,
    current_snap: &mut NetworkSnapshotView,
    active_checkpoint: &mut ActiveCheckpoint,
    ui_tx: &std_mpsc::Sender<NetworkUiUpdate>,
) {
    match cmd {
        NetworkCommand::KeepCheckpoint => {
            if let Some(handle) = active_handle(active_checkpoint) {
                let res = client.keep_checkpoint(&handle).await;
                let remaining = if res.is_ok() {
                    *active_checkpoint = None;
                    None
                } else {
                    checkpoint_remaining_secs(active_checkpoint.as_ref())
                };
                send_action_result(
                    client,
                    res,
                    "Static IPv4 settings saved".into(),
                    current_snap,
                    remaining,
                    ui_tx,
                )
                .await;
            }
        }
        NetworkCommand::RevertCheckpoint => {
            if let Some(handle) = active_handle(active_checkpoint) {
                let res = client.revert_checkpoint(&handle).await;
                let remaining = if res.is_ok() {
                    *active_checkpoint = None;
                    None
                } else {
                    checkpoint_remaining_secs(active_checkpoint.as_ref())
                };
                send_action_result(
                    client,
                    res,
                    "Reverted to previous IPv4 settings".into(),
                    current_snap,
                    remaining,
                    ui_tx,
                )
                .await;
            }
        }
        NetworkCommand::FactoryReset => {
            *active_checkpoint = None;
            let _ = ui_tx.send(NetworkUiUpdate {
                snapshot: current_snap.clone(),
                busy: true,
                error_banner: Some("".into()),
                checkpoint_secs: None,
                ..NetworkUiUpdate::default()
            });
            let res = client.factory_reset().await;
            send_action_result(
                client,
                res,
                "Network settings reset to defaults".into(),
                current_snap,
                None,
                ui_tx,
            )
            .await;
        }
        _ => {}
    }
}

async fn send_action_result(
    client: &NetworkClient,
    res: Result<(), crate::network::NetworkError>,
    success_toast: Box<str>,
    current_snap: &mut NetworkSnapshotView,
    checkpoint_secs: Option<u32>,
    ui_tx: &std_mpsc::Sender<NetworkUiUpdate>,
) {
    let snap_err = refresh_snapshot(client, current_snap, "post-action network snapshot").await;
    let (toast, error_banner) = match res {
        Ok(()) => (Some(success_toast), snap_err),
        Err(e) => (None, Some(e.summary().into_boxed_str())),
    };
    let _ = ui_tx.send(NetworkUiUpdate {
        snapshot: current_snap.clone(),
        busy: false,
        error_banner,
        toast,
        checkpoint_secs,
        ..NetworkUiUpdate::default()
    });
}

async fn handle_connect_wifi(
    client: &NetworkClient,
    ssid: &str,
    password: Option<&str>,
    hidden: bool,
    current_snap: &mut NetworkSnapshotView,
    checkpoint_secs: Option<u32>,
    ui_tx: &std_mpsc::Sender<NetworkUiUpdate>,
) {
    let _ = ui_tx.send(NetworkUiUpdate {
        snapshot: current_snap.clone(),
        busy: true,
        error_banner: Some("".into()),
        checkpoint_secs,
        ..NetworkUiUpdate::default()
    });
    let res = client.connect_wifi(ssid, password, hidden).await;
    send_action_result(
        client,
        res,
        format!("Connected to {ssid}").into_boxed_str(),
        current_snap,
        checkpoint_secs,
        ui_tx,
    )
    .await;
}

async fn handle_apply_ipv4(
    client: &NetworkClient,
    target: &IpTarget,
    config: &Ipv4Config,
    current_snap: &mut NetworkSnapshotView,
    active_checkpoint: &mut ActiveCheckpoint,
    ui_tx: &std_mpsc::Sender<NetworkUiUpdate>,
    checkpoint_timeout_secs: u32,
) {
    let _ = ui_tx.send(NetworkUiUpdate {
        snapshot: current_snap.clone(),
        busy: true,
        error_banner: Some("".into()),
        checkpoint_secs: checkpoint_remaining_secs(active_checkpoint.as_ref()),
        ..NetworkUiUpdate::default()
    });
    let res = client
        .apply_ipv4_config(target, config, checkpoint_timeout_secs)
        .await;
    let snap_err = refresh_snapshot(client, current_snap, "post-apply-ipv4 snapshot").await;
    match res {
        Ok(Some(handle)) => {
            let secs = handle.timeout_secs;
            *active_checkpoint = Some(CheckpointState::new(handle));
            let _ = ui_tx.send(NetworkUiUpdate {
                snapshot: current_snap.clone(),
                busy: false,
                error_banner: snap_err,
                checkpoint_secs: Some(secs),
                ..NetworkUiUpdate::default()
            });
        }
        Ok(None) => {
            if let Some(cp) = active_checkpoint.take() {
                let _ = client.keep_checkpoint(&cp.handle).await;
            }
            let _ = ui_tx.send(NetworkUiUpdate {
                snapshot: current_snap.clone(),
                busy: false,
                error_banner: snap_err,
                toast: Some("DHCP configuration applied".into()),
                checkpoint_secs: None,
                ..NetworkUiUpdate::default()
            });
        }
        Err(e) => {
            let _ = ui_tx.send(NetworkUiUpdate {
                snapshot: current_snap.clone(),
                busy: false,
                error_banner: Some(e.summary().into_boxed_str()),
                checkpoint_secs: checkpoint_remaining_secs(active_checkpoint.as_ref()),
                ..NetworkUiUpdate::default()
            });
        }
    }
}

//! Deterministic in-memory mock backend for host and CI network testing.

use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

use super::types::{
    CheckpointHandle, EthernetStatus, IpTarget, Ipv4Config, NetworkError, NetworkSnapshotView,
    WifiNetworkInfo, WifiSecurityKind,
};

/// In-memory state for [`MockBackend`].
#[derive(Debug)]
pub(crate) struct MockState {
    snapshot: NetworkSnapshotView,
    next_checkpoint_seq: u64,
    active_checkpoint: Option<(CheckpointHandle, NetworkSnapshotView)>,
    scan_count: u64,
    factory_reset_count: u64,
    fail_scan: Option<NetworkError>,
    fail_connect: Option<NetworkError>,
    fail_apply_ip: Option<NetworkError>,
    fail_forget: Option<NetworkError>,
}

impl Default for MockState {
    fn default() -> Self {
        Self {
            snapshot: NetworkSnapshotView {
                wifi_enabled: true,
                ethernet: Some(EthernetStatus {
                    interface: "eth0".into(),
                    connected: true,
                    carrier: true,
                    speed_mbps: Some(100),
                    ip4_cidr: Some("192.168.1.42/24".into()),
                    gateway: Some("192.168.1.1".into()),
                    dns: Some("192.168.1.1".into()),
                    is_static: false,
                    connection_uuid: Some("11111111-1111-1111-1111-111111111111".into()),
                    connection_id: Some("Wired connection 1".into()),
                    device_path: "/org/freedesktop/NetworkManager/Devices/1".into(),
                }),
                wifi_networks: vec![
                    WifiNetworkInfo {
                        ssid: "Studio-5G".into(),
                        bssid: Some("AA:BB:CC:DD:EE:01".into()),
                        strength: 92,
                        security: WifiSecurityKind::WpaPsk,
                        connected: true,
                        saved: true,
                        ip4_cidr: Some("10.0.0.18/24".into()),
                        connection_uuid: Some("22222222-2222-2222-2222-222222222222".into()),
                        is_static: false,
                    },
                    WifiNetworkInfo {
                        ssid: "Lab-IoT-24".into(),
                        bssid: Some("AA:BB:CC:DD:EE:02".into()),
                        strength: 78,
                        security: WifiSecurityKind::WpaPsk,
                        connected: false,
                        saved: true,
                        ip4_cidr: None,
                        connection_uuid: Some("33333333-3333-3333-3333-333333333333".into()),
                        is_static: false,
                    },
                    WifiNetworkInfo {
                        ssid: "Office-Corp".into(),
                        bssid: Some("AA:BB:CC:DD:EE:04".into()),
                        strength: 61,
                        security: WifiSecurityKind::WpaPsk,
                        connected: false,
                        saved: false,
                        ip4_cidr: None,
                        connection_uuid: None,
                        is_static: false,
                    },
                    WifiNetworkInfo {
                        ssid: "Guest-Open".into(),
                        bssid: Some("AA:BB:CC:DD:EE:03".into()),
                        strength: 44,
                        security: WifiSecurityKind::Open,
                        connected: false,
                        saved: false,
                        ip4_cidr: None,
                        connection_uuid: None,
                        is_static: false,
                    },
                ],
                wifi_interface: Some("wlan0".into()),
                wifi_device_path: Some("/org/freedesktop/NetworkManager/Devices/2".into()),
                wifi_ip4_cidr: Some("10.0.0.18/24".into()),
                wifi_gateway: Some("10.0.0.1".into()),
                wifi_dns: Some("10.0.0.1".into()),
                wifi_connected_ssid: Some("Studio-5G".into()),
            },
            next_checkpoint_seq: 1,
            active_checkpoint: None,
            scan_count: 0,
            factory_reset_count: 0,
            fail_scan: None,
            fail_connect: None,
            fail_apply_ip: None,
            fail_forget: None,
        }
    }
}

/// Companion controller for driving and inspecting a mocked [`super::NetworkClient`].
#[derive(Clone, Debug)]
pub struct NetworkMockCtrl {
    state: Arc<Mutex<MockState>>,
    notify: Arc<Notify>,
}

impl NetworkMockCtrl {
    /// Creates a fresh mock state and controller.
    #[must_use]
    pub(crate) fn new() -> (Self, Arc<Mutex<MockState>>, Arc<Notify>) {
        let state = Arc::new(Mutex::new(MockState::default()));
        let notify = Arc::new(Notify::new());
        let ctrl = Self {
            state: Arc::clone(&state),
            notify: Arc::clone(&notify),
        };
        (ctrl, state, notify)
    }

    /// Replaces the current mock network snapshot and notifies listeners.
    pub fn set_snapshot(&self, mut snapshot: NetworkSnapshotView) {
        sort_wifi(&mut snapshot.wifi_networks);
        if let Ok(mut guard) = self.state.lock() {
            guard.snapshot = snapshot;
        }
        self.notify.notify_waiters();
    }

    /// Injects a one-shot failure for the next Wi-Fi scan.
    pub fn fail_next_scan(&self, err: NetworkError) {
        if let Ok(mut guard) = self.state.lock() {
            guard.fail_scan = Some(err);
        }
    }

    /// Injects a one-shot failure for the next Wi-Fi connection attempt.
    pub fn fail_next_connect(&self, err: NetworkError) {
        if let Ok(mut guard) = self.state.lock() {
            guard.fail_connect = Some(err);
        }
    }

    /// Injects a one-shot failure for the next IPv4 configuration apply.
    pub fn fail_next_apply_ip(&self, err: NetworkError) {
        if let Ok(mut guard) = self.state.lock() {
            guard.fail_apply_ip = Some(err);
        }
    }

    /// Injects a one-shot failure for the next forget-profile call.
    pub fn fail_next_forget(&self, err: NetworkError) {
        if let Ok(mut guard) = self.state.lock() {
            guard.fail_forget = Some(err);
        }
    }

    /// Returns the number of Wi-Fi scans triggered.
    #[must_use]
    pub fn scan_count(&self) -> u64 {
        self.state.lock().map_or(0, |g| g.scan_count)
    }

    /// Returns the number of factory resets triggered.
    #[must_use]
    pub fn factory_reset_count(&self) -> u64 {
        self.state.lock().map_or(0, |g| g.factory_reset_count)
    }

    /// Returns `true` when an unconfirmed rollback checkpoint is active.
    #[must_use]
    pub fn has_active_checkpoint(&self) -> bool {
        self.state
            .lock()
            .is_ok_and(|g| g.active_checkpoint.is_some())
    }
}

/// Mock implementation of the `NetworkManager` backend.
#[derive(Debug)]
pub(crate) struct MockBackend {
    state: Arc<Mutex<MockState>>,
    notify: Arc<Notify>,
}

impl MockBackend {
    pub(crate) fn new(state: Arc<Mutex<MockState>>, notify: Arc<Notify>) -> Self {
        Self { state, notify }
    }

    pub(crate) fn snapshot(&self) -> Result<NetworkSnapshotView, NetworkError> {
        let mut snap = self
            .state
            .lock()
            .map_err(|_poison| NetworkError::dbus("mock mutex poisoned"))?
            .snapshot
            .clone();
        sort_wifi(&mut snap.wifi_networks);
        Ok(snap)
    }

    pub(crate) fn scan_wifi(&self) -> Result<(), NetworkError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_poison| NetworkError::dbus("mock mutex poisoned"))?;
        guard.scan_count += 1;
        if let Some(err) = guard.fail_scan.take() {
            return Err(err);
        }
        drop(guard);
        self.notify.notify_waiters();
        Ok(())
    }

    pub(crate) fn connect_wifi(
        &self,
        ssid: &str,
        password: Option<&str>,
        hidden: bool,
    ) -> Result<(), NetworkError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_poison| NetworkError::dbus("mock mutex poisoned"))?;
        if let Some(err) = guard.fail_connect.take() {
            return Err(err);
        }
        if ssid.trim().is_empty() {
            return Err(NetworkError::invalid_input("SSID cannot be empty"));
        }

        let existing = guard
            .snapshot
            .wifi_networks
            .iter()
            .find(|n| n.ssid.as_ref() == ssid)
            .cloned();

        match existing {
            Some(net) => {
                if net.security.requires_auth()
                    && !net.saved
                    && password.is_none_or(|p| p.len() < 8)
                {
                    return Err(NetworkError::invalid_credentials(
                        "Passphrase must be at least 8 characters",
                    ));
                }
            }
            None if !hidden => {
                return Err(NetworkError::not_found(format!(
                    "Network '{ssid}' is not in range"
                )));
            }
            None => {
                if let Some(pw) = password
                    && !pw.is_empty()
                    && pw.len() < 8
                {
                    return Err(NetworkError::invalid_credentials(
                        "Passphrase must be at least 8 characters",
                    ));
                }
                let security = if password.is_some_and(|p| !p.is_empty()) {
                    WifiSecurityKind::WpaPsk
                } else {
                    WifiSecurityKind::Open
                };
                guard.snapshot.wifi_networks.push(WifiNetworkInfo {
                    ssid: ssid.into(),
                    bssid: None,
                    strength: 70,
                    security,
                    connected: false,
                    saved: true,
                    ip4_cidr: None,
                    connection_uuid: Some(format!("mock-uuid-{ssid}").into()),
                    is_static: false,
                });
            }
        }

        for net in &mut guard.snapshot.wifi_networks {
            if net.ssid.as_ref() == ssid {
                net.connected = true;
                net.saved = true;
                net.ip4_cidr = Some("10.0.0.18/24".into());
                if net.connection_uuid.is_none() {
                    net.connection_uuid = Some(format!("mock-uuid-{ssid}").into());
                }
            } else {
                net.connected = false;
                net.ip4_cidr = None;
            }
        }
        guard.snapshot.wifi_connected_ssid = Some(ssid.into());
        guard.snapshot.wifi_ip4_cidr = Some("10.0.0.18/24".into());
        guard.snapshot.wifi_gateway = Some("10.0.0.1".into());
        guard.snapshot.wifi_dns = Some("10.0.0.1".into());
        sort_wifi(&mut guard.snapshot.wifi_networks);
        drop(guard);
        self.notify.notify_waiters();
        Ok(())
    }

    pub(crate) fn disconnect_wifi(&self) -> Result<(), NetworkError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_poison| NetworkError::dbus("mock mutex poisoned"))?;
        for net in &mut guard.snapshot.wifi_networks {
            net.connected = false;
            net.ip4_cidr = None;
        }
        guard.snapshot.wifi_connected_ssid = None;
        guard.snapshot.wifi_ip4_cidr = None;
        guard.snapshot.wifi_gateway = None;
        guard.snapshot.wifi_dns = None;
        drop(guard);
        self.notify.notify_waiters();
        Ok(())
    }

    pub(crate) fn forget_wifi(&self, ssid: &str) -> Result<(), NetworkError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_poison| NetworkError::dbus("mock mutex poisoned"))?;
        if let Some(err) = guard.fail_forget.take() {
            return Err(err);
        }
        let mut found = false;
        for net in &mut guard.snapshot.wifi_networks {
            if net.ssid.as_ref() == ssid {
                found = true;
                net.saved = false;
                net.connected = false;
                net.ip4_cidr = None;
                net.connection_uuid = None;
                net.is_static = false;
            }
        }
        if !found {
            return Err(NetworkError::not_found(format!(
                "No saved profile for '{ssid}'"
            )));
        }
        if guard.snapshot.wifi_connected_ssid.as_deref() == Some(ssid) {
            guard.snapshot.wifi_connected_ssid = None;
            guard.snapshot.wifi_ip4_cidr = None;
            guard.snapshot.wifi_gateway = None;
            guard.snapshot.wifi_dns = None;
        }
        sort_wifi(&mut guard.snapshot.wifi_networks);
        drop(guard);
        self.notify.notify_waiters();
        Ok(())
    }

    pub(crate) fn apply_ipv4_config(
        &self,
        target: &IpTarget,
        config: &Ipv4Config,
        rollback_timeout_secs: u32,
    ) -> Result<Option<CheckpointHandle>, NetworkError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_poison| NetworkError::dbus("mock mutex poisoned"))?;
        if let Some(err) = guard.fail_apply_ip.take() {
            return Err(err);
        }

        let prev_snapshot = guard.snapshot.clone();
        match target {
            IpTarget::Ethernet { .. } => apply_mock_eth_ipv4(&mut guard.snapshot, config)?,
            IpTarget::Wifi { ssid, .. } => apply_mock_wifi_ipv4(&mut guard.snapshot, ssid, config)?,
        }

        let checkpoint = if matches!(config, Ipv4Config::Static(_)) {
            let seq = guard.next_checkpoint_seq;
            guard.next_checkpoint_seq += 1;
            let handle = CheckpointHandle {
                path: format!("/org/freedesktop/NetworkManager/Checkpoint/{seq}").into(),
                timeout_secs: rollback_timeout_secs,
            };
            guard.active_checkpoint = Some((handle.clone(), prev_snapshot));
            Some(handle)
        } else {
            guard.active_checkpoint = None;
            None
        };

        drop(guard);
        self.notify.notify_waiters();
        Ok(checkpoint)
    }

    pub(crate) fn keep_checkpoint(&self, handle: &CheckpointHandle) -> Result<(), NetworkError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_poison| NetworkError::dbus("mock mutex poisoned"))?;
        if let Some((active, _)) = &guard.active_checkpoint
            && active.path == handle.path
        {
            guard.active_checkpoint = None;
        }
        Ok(())
    }

    pub(crate) fn revert_checkpoint(&self, handle: &CheckpointHandle) -> Result<(), NetworkError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_poison| NetworkError::dbus("mock mutex poisoned"))?;
        if let Some((active, prev)) = guard.active_checkpoint.take()
            && active.path == handle.path
        {
            guard.snapshot = prev;
        }
        drop(guard);
        self.notify.notify_waiters();
        Ok(())
    }

    pub(crate) fn factory_reset(&self) -> Result<(), NetworkError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_poison| NetworkError::dbus("mock mutex poisoned"))?;
        guard.factory_reset_count += 1;
        guard.active_checkpoint = None;
        for net in &mut guard.snapshot.wifi_networks {
            net.saved = false;
            net.connected = false;
            net.ip4_cidr = None;
            net.connection_uuid = None;
            net.is_static = false;
        }
        guard.snapshot.wifi_connected_ssid = None;
        guard.snapshot.wifi_ip4_cidr = None;
        guard.snapshot.wifi_gateway = None;
        guard.snapshot.wifi_dns = None;
        if let Some(eth) = guard.snapshot.ethernet.as_mut() {
            eth.is_static = false;
            eth.ip4_cidr = Some("192.168.1.42/24".into());
            eth.gateway = Some("192.168.1.1".into());
            eth.dns = Some("192.168.1.1".into());
        }
        sort_wifi(&mut guard.snapshot.wifi_networks);
        drop(guard);
        self.notify.notify_waiters();
        Ok(())
    }

    pub(crate) async fn wait_for_change(&self) {
        self.notify.notified().await;
    }
}

/// Sorts Wi-Fi networks with the active connection first, then descending signal strength.
pub(crate) fn sort_wifi(networks: &mut [WifiNetworkInfo]) {
    networks.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.strength.cmp(&a.strength))
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
}

fn format_dns(dns: &[std::net::Ipv4Addr]) -> Option<Box<str>> {
    if dns.is_empty() {
        None
    } else {
        Some(
            dns.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
                .into(),
        )
    }
}

fn apply_mock_eth_ipv4(
    snapshot: &mut NetworkSnapshotView,
    config: &Ipv4Config,
) -> Result<(), NetworkError> {
    let eth = snapshot
        .ethernet
        .as_mut()
        .ok_or_else(|| NetworkError::not_found("No Ethernet device present"))?;
    match config {
        Ipv4Config::Dhcp => {
            eth.is_static = false;
            eth.ip4_cidr = Some("192.168.1.42/24".into());
            eth.gateway = Some("192.168.1.1".into());
            eth.dns = Some("192.168.1.1".into());
        }
        Ipv4Config::Static(st) => {
            eth.is_static = true;
            eth.ip4_cidr = Some(st.address.to_string().into());
            eth.gateway = st.gateway.map(|g| g.to_string().into());
            eth.dns = format_dns(&st.dns);
        }
    }
    Ok(())
}

fn apply_mock_wifi_ipv4(
    snapshot: &mut NetworkSnapshotView,
    ssid: &str,
    config: &Ipv4Config,
) -> Result<(), NetworkError> {
    let mut matched = false;
    for net in &mut snapshot.wifi_networks {
        if net.ssid.as_ref() == ssid {
            matched = true;
            match config {
                Ipv4Config::Dhcp => {
                    net.is_static = false;
                    if net.connected {
                        net.ip4_cidr = Some("10.0.0.18/24".into());
                    }
                }
                Ipv4Config::Static(st) => {
                    net.is_static = true;
                    if net.connected {
                        net.ip4_cidr = Some(st.address.to_string().into());
                    }
                }
            }
        }
    }
    if !matched {
        return Err(NetworkError::not_found(format!(
            "Wi-Fi profile '{ssid}' not found"
        )));
    }
    if snapshot.wifi_connected_ssid.as_deref() == Some(ssid) {
        match config {
            Ipv4Config::Dhcp => {
                snapshot.wifi_ip4_cidr = Some("10.0.0.18/24".into());
                snapshot.wifi_gateway = Some("10.0.0.1".into());
                snapshot.wifi_dns = Some("10.0.0.1".into());
            }
            Ipv4Config::Static(st) => {
                snapshot.wifi_ip4_cidr = Some(st.address.to_string().into());
                snapshot.wifi_gateway = st.gateway.map(|g| g.to_string().into());
                snapshot.wifi_dns = format_dns(&st.dns);
            }
        }
    }
    Ok(())
}

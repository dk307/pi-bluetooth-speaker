//! `NetworkManager` domain logic over the [`NmApi`] dependency-injection seam.
//!
//! Builds [`NetworkSnapshotView`]s from raw state and orchestrates connects,
//! static-IPv4 checkpoints with rollback, and factory reset. Runs identically
//! against the live `nmrs` adapter and test fakes.

use std::sync::Arc;

use super::mock::sort_wifi;
use super::nm_api::{NmApi, NmProfileKind, NmSavedProfile, NmState, NmWifiNetwork, NmWiredDevice};
use super::types::{
    CheckpointHandle, EthernetStatus, IpTarget, Ipv4Config, NetworkError, NetworkSnapshotView,
    WifiNetworkInfo,
};

fn join_dns(dns: &[std::net::Ipv4Addr]) -> Option<Box<str>> {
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

/// `NetworkManager` backend generic over the injected [`NmApi`].
#[derive(Debug)]
pub(crate) struct NmBackend {
    api: Arc<dyn NmApi>,
}

impl NmBackend {
    pub(crate) fn new(api: Arc<dyn NmApi>) -> Self {
        Self { api }
    }

    pub(crate) async fn snapshot(&self) -> Result<NetworkSnapshotView, NetworkError> {
        let state = self.api.read_state().await?;
        Ok(build_snapshot(&state))
    }

    pub(crate) async fn scan_wifi(&self) -> Result<(), NetworkError> {
        self.api.scan_wifi().await
    }

    pub(crate) async fn connect_wifi(
        &self,
        ssid: &str,
        password: Option<&str>,
        hidden: bool,
    ) -> Result<(), NetworkError> {
        if ssid.trim().is_empty() {
            return Err(NetworkError::invalid_input("SSID cannot be empty"));
        }
        let password = password.filter(|p| !p.is_empty());
        if hidden {
            self.api.connect_hidden_wifi(ssid, password).await
        } else {
            self.api.connect_wifi(ssid, password).await
        }
    }

    pub(crate) async fn disconnect_wifi(&self) -> Result<(), NetworkError> {
        self.api.disconnect_wifi().await
    }

    pub(crate) async fn forget_wifi(&self, ssid: &str) -> Result<(), NetworkError> {
        self.api.forget_wifi(ssid).await
    }

    pub(crate) async fn apply_ipv4_config(
        &self,
        target: &IpTarget,
        config: &Ipv4Config,
        rollback_timeout_secs: u32,
    ) -> Result<Option<CheckpointHandle>, NetworkError> {
        let snap = self.snapshot().await?;
        let (device_path, iface_hint, uuid) = match target {
            IpTarget::Ethernet {
                interface,
                connection_uuid,
            } => {
                let path = snap
                    .ethernet
                    .as_ref()
                    .map(|e| e.device_path.clone())
                    .ok_or_else(|| NetworkError::not_found("No Ethernet device found"))?;
                let uuid = match connection_uuid.clone() {
                    Some(u) => Some(u),
                    None => snap
                        .ethernet
                        .as_ref()
                        .and_then(|e| e.connection_uuid.clone()),
                };
                (path, Some(interface.clone()), uuid)
            }
            IpTarget::Wifi {
                ssid,
                connection_uuid,
            } => {
                let path = snap
                    .wifi_device_path
                    .clone()
                    .ok_or_else(|| NetworkError::not_found("No Wi-Fi device found"))?;
                let uuid = match connection_uuid.clone() {
                    Some(u) => Some(u),
                    None => self.api.saved_uuid_for_ssid(ssid).await?.map(Into::into),
                };
                (path, snap.wifi_interface.clone(), uuid)
            }
        };
        let uuid = uuid.ok_or_else(|| {
            NetworkError::not_found("No saved NetworkManager profile exists for this interface")
        })?;

        let checkpoint = if matches!(config, Ipv4Config::Static(_)) {
            Some(
                self.create_checkpoint(&device_path, rollback_timeout_secs)
                    .await?,
            )
        } else {
            None
        };

        let applied = async {
            self.api.update_ipv4(&uuid, config).await?;
            self.api
                .activate_profile(&uuid, iface_hint.as_deref())
                .await
        }
        .await;
        if let Err(err) = applied {
            if let Some(cp) = &checkpoint {
                let _ = self.revert_checkpoint(cp).await;
            }
            return Err(err);
        }
        Ok(checkpoint)
    }

    async fn create_checkpoint(
        &self,
        device_path: &str,
        timeout_secs: u32,
    ) -> Result<CheckpointHandle, NetworkError> {
        let path = self
            .api
            .checkpoint_create(device_path, timeout_secs)
            .await?;
        Ok(CheckpointHandle {
            path: path.into(),
            timeout_secs,
        })
    }

    pub(crate) async fn keep_checkpoint(
        &self,
        handle: &CheckpointHandle,
    ) -> Result<(), NetworkError> {
        self.api.checkpoint_destroy(&handle.path).await
    }

    pub(crate) async fn revert_checkpoint(
        &self,
        handle: &CheckpointHandle,
    ) -> Result<(), NetworkError> {
        self.api.checkpoint_rollback(&handle.path).await
    }

    pub(crate) async fn factory_reset(&self) -> Result<(), NetworkError> {
        let state = self.api.read_state().await?;
        for sc in &state.saved {
            match &sc.kind {
                NmProfileKind::Wifi { .. } => self.api.delete_profile(&sc.uuid).await?,
                NmProfileKind::Ethernet if sc.ipv4_manual => {
                    self.api.update_ipv4(&sc.uuid, &Ipv4Config::Dhcp).await?;
                    let _ = self.api.activate_profile(&sc.uuid, None).await;
                }
                NmProfileKind::Ethernet | NmProfileKind::Other => {}
            }
        }
        Ok(())
    }

    pub(crate) async fn wait_for_change(&self) {
        self.api.wait_for_change().await;
    }
}

fn build_ethernet_status(wired: &NmWiredDevice, saved: &[NmSavedProfile]) -> EthernetStatus {
    let saved_eth = saved.iter().find(|sc| {
        sc.kind == NmProfileKind::Ethernet
            && (wired.active_connection_id.as_deref() == Some(sc.id.as_str())
                || sc.interface_name.as_deref() == Some(wired.interface.as_str())
                || sc.interface_name.is_none())
    });
    let (is_static, gateway, dns, connection_uuid, connection_id) = match saved_eth {
        Some(sc) => (
            sc.ipv4_manual,
            sc.gateway.map(|g| g.to_string().into_boxed_str()),
            join_dns(&sc.dns),
            Some(sc.uuid.clone().into_boxed_str()),
            Some(sc.id.clone().into_boxed_str()),
        ),
        None => (
            false,
            None,
            None,
            None,
            wired.active_connection_id.clone().map(Into::into),
        ),
    };
    EthernetStatus {
        interface: wired.interface.clone().into(),
        connected: wired.activated,
        carrier: wired.activated || wired.speed_mbps.is_some_and(|s| s > 0),
        speed_mbps: wired.speed_mbps,
        ip4_cidr: wired.ip4_cidr.clone().map(Into::into),
        gateway,
        dns,
        is_static,
        connection_uuid,
        connection_id,
        device_path: wired.path.clone().into(),
    }
}

fn wifi_profile<'a>(saved: &'a [NmSavedProfile], ssid: &str) -> Option<&'a NmSavedProfile> {
    saved
        .iter()
        .find(|sc| matches!(&sc.kind, NmProfileKind::Wifi { ssid: s } if s == ssid))
}

fn build_wifi_row(n: &NmWifiNetwork, saved: &[NmSavedProfile]) -> WifiNetworkInfo {
    let profile = wifi_profile(saved, &n.ssid);
    WifiNetworkInfo {
        ssid: n.ssid.clone().into(),
        bssid: n.bssid.clone().map(Into::into),
        strength: n.strength.unwrap_or(0),
        security: n.security,
        connected: n.is_active,
        saved: n.known || profile.is_some(),
        ip4_cidr: n.ip4_cidr.clone().map(Into::into),
        connection_uuid: profile.map(|sc| sc.uuid.clone().into_boxed_str()),
        is_static: profile.is_some_and(|sc| sc.ipv4_manual),
    }
}

/// Builds the UI snapshot from raw `NetworkManager` state.
pub(crate) fn build_snapshot(state: &NmState) -> NetworkSnapshotView {
    let ethernet = state
        .wired
        .first()
        .map(|w| build_ethernet_status(w, &state.saved));

    let mut wifi_networks: Vec<WifiNetworkInfo> = state
        .networks
        .iter()
        .filter(|n| !n.ssid.is_empty())
        .map(|n| build_wifi_row(n, &state.saved))
        .collect();
    sort_wifi(&mut wifi_networks);

    let wifi_dev = state.wifi_devices.first();
    let wifi_connected_ssid = state
        .active_wifi_ssid
        .clone()
        .map(String::into_boxed_str)
        .or_else(|| {
            wifi_networks
                .iter()
                .find(|n| n.connected)
                .map(|n| n.ssid.clone())
        });
    let active_profile = wifi_connected_ssid
        .as_deref()
        .and_then(|ssid| wifi_profile(&state.saved, ssid));

    NetworkSnapshotView {
        wifi_enabled: state.wifi_enabled,
        ethernet,
        wifi_ip4_cidr: wifi_networks
            .iter()
            .find(|n| n.connected)
            .and_then(|n| n.ip4_cidr.clone()),
        wifi_networks,
        wifi_interface: wifi_dev.map(|d| d.interface.clone().into()),
        wifi_device_path: wifi_dev.map(|d| d.path.clone().into()),
        wifi_gateway: active_profile
            .and_then(|sc| sc.gateway)
            .map(|g| g.to_string().into()),
        wifi_dns: active_profile.and_then(|sc| join_dns(&sc.dns)),
        wifi_connected_ssid,
    }
}

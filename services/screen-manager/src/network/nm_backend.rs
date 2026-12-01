//! Live `NetworkManager` D-Bus backend powered by `nmrs` and `zbus`.

use std::collections::HashMap;

use futures_util::StreamExt;
use nmrs::models::{
    ActiveConnection, DeviceState, IpMethod, NetworkEvent, SettingsChange, SettingsPatch,
    SettingsSummary, WifiSecurity,
};
use nmrs::raw::zvariant::{OwnedObjectPath, OwnedValue, Value};
use nmrs::{ConnectByUuidConfig, ConnectionError, NetworkManager};

use super::mock::sort_wifi;
use super::types::{
    CheckpointHandle, EthernetStatus, IpTarget, Ipv4Config, NetworkError, NetworkSnapshotView,
    WifiNetworkInfo, WifiSecurityKind,
};

const NM_SERVICE: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_IFACE: &str = "org.freedesktop.NetworkManager";

/// Live `NetworkManager` D-Bus backend.
#[derive(Debug)]
pub(crate) struct NmBackend {
    nm: NetworkManager,
}

impl NmBackend {
    /// Connects to the system D-Bus `NetworkManager` daemon.
    pub(crate) async fn connect() -> Result<Self, NetworkError> {
        let nm = NetworkManager::new().await.map_err(map_nm_error)?;
        Ok(Self { nm })
    }

    /// Queries a complete network snapshot from `NetworkManager`.
    pub(crate) async fn snapshot(&self) -> Result<NetworkSnapshotView, NetworkError> {
        let snap = self.nm.snapshot().await.map_err(map_nm_error)?;
        let wired_details = self
            .nm
            .list_wired_device_details()
            .await
            .unwrap_or_default();
        let wifi_networks_raw = self.nm.list_networks(None).await.unwrap_or_default();

        let ethernet = wired_details
            .into_iter()
            .next()
            .map(|wired| build_ethernet_status(&wired, &snap.saved_connections));
        let wifi_networks = build_wifi_rows(wifi_networks_raw, &snap.saved_wifi_profiles);

        let wifi_dev = snap.wifi_devices.first();
        let wifi_interface = wifi_dev.map(|d| d.interface.clone().into_boxed_str());
        let wifi_device_path = wifi_dev.map(|d| d.path.as_str().into());

        let active_wifi = snap.active_connections.iter().find_map(|ac| match ac {
            ActiveConnection::Wifi(w) => Some(w),
            _ => None,
        });
        let wifi_connected_ssid = active_wifi
            .map(|w| w.ssid.clone().into_boxed_str())
            .or_else(|| {
                wifi_networks
                    .iter()
                    .find(|n| n.connected)
                    .map(|n| n.ssid.clone())
            });
        let wifi_ip4_cidr = wifi_networks
            .iter()
            .find(|n| n.connected)
            .and_then(|n| n.ip4_cidr.clone());

        let active_wifi_profile = wifi_connected_ssid.as_deref().and_then(|active_ssid| {
            snap.saved_wifi_profiles.iter().find(|sc| {
                matches!(&sc.summary, SettingsSummary::Wifi { ssid, .. } if ssid == active_ssid)
            })
        });
        let wifi_gateway = active_wifi_profile
            .and_then(|sc| sc.ipv4.as_ref())
            .and_then(|ip| ip.gateway)
            .map(|g| g.to_string().into_boxed_str());
        let wifi_dns = active_wifi_profile
            .and_then(|sc| sc.ipv4.as_ref())
            .filter(|ip| !ip.dns.is_empty())
            .map(|ip| {
                ip.dns
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
                    .into_boxed_str()
            });

        Ok(NetworkSnapshotView {
            wifi_enabled: snap.wifi.enabled,
            ethernet,
            wifi_networks,
            wifi_interface,
            wifi_device_path,
            wifi_ip4_cidr,
            wifi_gateway,
            wifi_dns,
            wifi_connected_ssid,
        })
    }

    pub(crate) async fn scan_wifi(&self) -> Result<(), NetworkError> {
        self.nm.scan_networks(None).await.map_err(map_nm_error)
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

        if hidden {
            let mut conn_section: HashMap<&str, Value<'_>> = HashMap::new();
            conn_section.insert("id", Value::from(ssid));
            conn_section.insert("type", Value::from("802-11-wireless"));

            let mut wifi_section: HashMap<&str, Value<'_>> = HashMap::new();
            wifi_section.insert("ssid", Value::from(ssid.as_bytes().to_vec()));
            wifi_section.insert("mode", Value::from("infrastructure"));
            wifi_section.insert("hidden", Value::from(true));

            let mut ipv4_section: HashMap<&str, Value<'_>> = HashMap::new();
            ipv4_section.insert("method", Value::from("auto"));

            let mut settings: HashMap<&str, HashMap<&str, Value<'_>>> = HashMap::new();
            settings.insert("connection", conn_section);
            settings.insert("802-11-wireless", wifi_section);
            settings.insert("ipv4", ipv4_section);

            let mut sec_section: HashMap<&str, Value<'_>> = HashMap::new();
            if let Some(pw) = password.filter(|p| !p.is_empty()) {
                sec_section.insert("key-mgmt", Value::from("wpa-psk"));
                sec_section.insert("psk", Value::from(pw));
                settings.insert("802-11-wireless-security", sec_section);
            }

            self.nm
                .add_and_activate_connection(settings, None, None)
                .await
                .map_err(map_nm_error)?;
            return Ok(());
        }

        let creds = match password.filter(|p| !p.is_empty()) {
            Some(pw) => WifiSecurity::WpaPsk { psk: pw.to_owned() },
            None => WifiSecurity::Open,
        };
        self.nm
            .connect(ssid, None, creds)
            .await
            .map_err(map_nm_error)
    }

    pub(crate) async fn disconnect_wifi(&self) -> Result<(), NetworkError> {
        let active = self
            .nm
            .list_active_connections()
            .await
            .map_err(map_nm_error)?;
        for ac in active {
            if let ActiveConnection::Wifi(w) = ac {
                self.nm
                    .disconnect_by_uuid(&w.uuid)
                    .await
                    .map_err(map_nm_error)?;
            }
        }
        Ok(())
    }

    pub(crate) async fn forget_wifi(&self, ssid: &str) -> Result<(), NetworkError> {
        self.nm.forget(ssid).await.map_err(map_nm_error)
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
                (path, Some(interface.clone()), connection_uuid.clone())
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
                    None => self
                        .nm
                        .get_saved_connection_uuid(ssid)
                        .await
                        .map_err(map_nm_error)?
                        .map(Into::into),
                };
                (path, snap.wifi_interface.clone(), uuid)
            }
        };

        let uuid = uuid.ok_or_else(|| {
            NetworkError::not_found("No saved NetworkManager profile exists for this interface")
        })?;

        let checkpoint = if matches!(config, Ipv4Config::Static(_)) {
            Some(
                self.create_checkpoint(device_path.as_ref(), rollback_timeout_secs)
                    .await?,
            )
        } else {
            None
        };

        let patch = build_ipv4_patch(config)?;
        if let Err(err) = self.nm.update_saved_connection(&uuid, patch).await {
            if let Some(cp) = &checkpoint {
                let _ = self.revert_checkpoint(cp).await;
            }
            return Err(map_nm_error(err));
        }

        let activate_cfg = match iface_hint.as_deref() {
            Some(iface) => ConnectByUuidConfig::default().with_interface(iface),
            None => ConnectByUuidConfig::default(),
        };
        if let Err(err) = self.nm.connect_by_uuid(&uuid, activate_cfg).await {
            if let Some(cp) = &checkpoint {
                let _ = self.revert_checkpoint(cp).await;
            }
            return Err(map_nm_error(err));
        }

        Ok(checkpoint)
    }

    pub(crate) async fn keep_checkpoint(
        &self,
        handle: &CheckpointHandle,
    ) -> Result<(), NetworkError> {
        let path = OwnedObjectPath::try_from(handle.path.as_ref())
            .map_err(|e| NetworkError::dbus(format!("invalid checkpoint path: {e}")))?;
        self.nm
            .dbus_connection()
            .call_method(
                Some(NM_SERVICE),
                NM_PATH,
                Some(NM_IFACE),
                "CheckpointDestroy",
                &(path,),
            )
            .await
            .map_err(|e| NetworkError::dbus(e.to_string()))?;
        Ok(())
    }

    pub(crate) async fn revert_checkpoint(
        &self,
        handle: &CheckpointHandle,
    ) -> Result<(), NetworkError> {
        let path = OwnedObjectPath::try_from(handle.path.as_ref())
            .map_err(|e| NetworkError::dbus(format!("invalid checkpoint path: {e}")))?;
        let _: HashMap<String, u32> = self
            .nm
            .dbus_connection()
            .call_method(
                Some(NM_SERVICE),
                NM_PATH,
                Some(NM_IFACE),
                "CheckpointRollback",
                &(path,),
            )
            .await
            .map_err(|e| NetworkError::dbus(e.to_string()))?
            .body()
            .deserialize()
            .map_err(|e| NetworkError::dbus(e.to_string()))?;
        Ok(())
    }

    pub(crate) async fn factory_reset(&self) -> Result<(), NetworkError> {
        let saved = self
            .nm
            .list_saved_connections()
            .await
            .map_err(map_nm_error)?;
        for sc in saved {
            if sc.connection_type == "802-11-wireless" {
                self.nm
                    .delete_saved_connection(&sc.uuid)
                    .await
                    .map_err(map_nm_error)?;
            } else if sc.connection_type == "802-3-ethernet"
                && sc
                    .ipv4
                    .as_ref()
                    .is_some_and(|ip| ip.method == IpMethod::Manual)
            {
                let patch = build_ipv4_patch(&Ipv4Config::Dhcp)?;
                self.nm
                    .update_saved_connection(&sc.uuid, patch)
                    .await
                    .map_err(map_nm_error)?;
                let _ = self
                    .nm
                    .connect_by_uuid(&sc.uuid, ConnectByUuidConfig::default())
                    .await;
            }
        }
        Ok(())
    }

    pub(crate) async fn wait_for_change(&self) {
        let Ok(mut net_stream) = self.nm.network_events().await else {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            return;
        };
        let mut settings_stream = self.nm.settings_events().await.ok();

        loop {
            tokio::select! {
                ev = net_stream.next() => {
                    match ev {
                        Some(
                            Ok(
                                NetworkEvent::WirelessEnabledChanged
                                | NetworkEvent::ConnectivityChanged
                                | NetworkEvent::ActiveConnectionsChanged
                                | NetworkEvent::DeviceChanged { .. }
                                | NetworkEvent::AccessPointsChanged,
                            )
                            | Err(_),
                        )
                        | None => return,
                        Some(Ok(_)) => {}
                    }
                }
                ev = async {
                    match settings_stream.as_mut() {
                        Some(s) => s.next().await,
                        None => std::future::pending::<Option<nmrs::Result<SettingsChange>>>().await,
                    }
                } => {
                    match ev {
                        Some(_) | None => return,
                    }
                }
            }
        }
    }

    async fn create_checkpoint(
        &self,
        device_path: &str,
        timeout_secs: u32,
    ) -> Result<CheckpointHandle, NetworkError> {
        let dev = OwnedObjectPath::try_from(device_path)
            .map_err(|e| NetworkError::dbus(format!("invalid device path: {e}")))?;
        let devices = vec![dev];
        // Flag 0x01 = NM_CHECKPOINT_CREATE_FLAG_DESTROY_ALL (clears stale checkpoints).
        let flags: u32 = 0x01;
        let reply: OwnedObjectPath = self
            .nm
            .dbus_connection()
            .call_method(
                Some(NM_SERVICE),
                NM_PATH,
                Some(NM_IFACE),
                "CheckpointCreate",
                &(devices, timeout_secs, flags),
            )
            .await
            .map_err(|e| NetworkError::dbus(e.to_string()))?
            .body()
            .deserialize()
            .map_err(|e| NetworkError::dbus(e.to_string()))?;

        Ok(CheckpointHandle {
            path: reply.as_str().into(),
            timeout_secs,
        })
    }
}

fn build_ipv4_patch(config: &Ipv4Config) -> Result<SettingsPatch, NetworkError> {
    let mut patch = SettingsPatch::default();
    match config {
        Ipv4Config::Dhcp => {
            let mut ipv4_map: HashMap<String, OwnedValue> = HashMap::new();
            ipv4_map.insert(
                "method".to_owned(),
                OwnedValue::try_from(Value::from("auto"))
                    .map_err(|e| NetworkError::dbus(e.to_string()))?,
            );
            let mut overlay = HashMap::new();
            overlay.insert("ipv4".to_owned(), ipv4_map);
            patch.raw_overlay = Some(overlay);
            patch.remove = vec![
                ("ipv4".to_owned(), "address-data".to_owned()),
                ("ipv4".to_owned(), "addresses".to_owned()),
                ("ipv4".to_owned(), "gateway".to_owned()),
                ("ipv4".to_owned(), "dns-data".to_owned()),
                ("ipv4".to_owned(), "dns".to_owned()),
            ];
        }
        Ipv4Config::Static(st) => {
            let mut ipv4_map: HashMap<String, OwnedValue> = HashMap::new();
            ipv4_map.insert(
                "method".to_owned(),
                OwnedValue::try_from(Value::from("manual"))
                    .map_err(|e| NetworkError::dbus(e.to_string()))?,
            );

            let mut addr_dict: HashMap<String, Value<'static>> = HashMap::new();
            addr_dict.insert(
                "address".to_owned(),
                Value::from(st.address.addr.to_string()),
            );
            addr_dict.insert(
                "prefix".to_owned(),
                Value::from(u32::from(st.address.prefix)),
            );
            let address_data = vec![addr_dict];
            ipv4_map.insert(
                "address-data".to_owned(),
                OwnedValue::try_from(Value::from(address_data))
                    .map_err(|e| NetworkError::dbus(e.to_string()))?,
            );

            if let Some(gw) = st.gateway {
                ipv4_map.insert(
                    "gateway".to_owned(),
                    OwnedValue::try_from(Value::from(gw.to_string()))
                        .map_err(|e| NetworkError::dbus(e.to_string()))?,
                );
            }
            if !st.dns.is_empty() {
                let dns_list: Vec<String> = st.dns.iter().map(ToString::to_string).collect();
                ipv4_map.insert(
                    "dns-data".to_owned(),
                    OwnedValue::try_from(Value::from(dns_list))
                        .map_err(|e| NetworkError::dbus(e.to_string()))?,
                );
            }

            let mut overlay = HashMap::new();
            overlay.insert("ipv4".to_owned(), ipv4_map);
            patch.raw_overlay = Some(overlay);
            if st.gateway.is_none() {
                patch.remove.push(("ipv4".to_owned(), "gateway".to_owned()));
            }
            if st.dns.is_empty() {
                patch
                    .remove
                    .push(("ipv4".to_owned(), "dns-data".to_owned()));
                patch.remove.push(("ipv4".to_owned(), "dns".to_owned()));
            }
        }
    }
    Ok(patch)
}

fn build_ethernet_status(
    wired: &nmrs::models::WiredDevice,
    saved_connections: &[nmrs::models::SavedConnection],
) -> EthernetStatus {
    let saved_eth = saved_connections.iter().find(|sc| {
        sc.connection_type == "802-3-ethernet"
            && (wired.active_connection_id.as_deref() == Some(sc.id.as_str())
                || sc.interface_name.as_deref() == Some(wired.interface.as_str())
                || sc.interface_name.is_none())
    });
    let (is_static, gateway, dns, connection_uuid, connection_id) = match saved_eth {
        Some(sc) => {
            let is_static = sc
                .ipv4
                .as_ref()
                .is_some_and(|ip| ip.method == IpMethod::Manual);
            let gw = sc
                .ipv4
                .as_ref()
                .and_then(|ip| ip.gateway)
                .map(|g| g.to_string().into_boxed_str());
            let dns = sc.ipv4.as_ref().filter(|ip| !ip.dns.is_empty()).map(|ip| {
                ip.dns
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
                    .into_boxed_str()
            });
            (
                is_static,
                gw,
                dns,
                Some(sc.uuid.clone().into_boxed_str()),
                Some(sc.id.clone().into_boxed_str()),
            )
        }
        None => (
            false,
            None,
            None,
            None,
            wired.active_connection_id.clone().map(Into::into),
        ),
    };
    let connected = matches!(wired.state, DeviceState::Activated);
    let carrier = connected || wired.speed_mbps.is_some_and(|s| s > 0);
    EthernetStatus {
        interface: wired.interface.clone().into_boxed_str(),
        connected,
        carrier,
        speed_mbps: wired.speed_mbps,
        ip4_cidr: wired.ip4_address.clone().map(Into::into),
        gateway,
        dns,
        is_static,
        connection_uuid,
        connection_id,
        device_path: wired.path.clone().into_boxed_str(),
    }
}

fn build_wifi_rows(
    wifi_networks_raw: Vec<nmrs::models::Network>,
    saved_wifi_profiles: &[nmrs::models::SavedConnection],
) -> Vec<WifiNetworkInfo> {
    let mut wifi_networks: Vec<WifiNetworkInfo> = wifi_networks_raw
        .into_iter()
        .filter(|n| !n.ssid.is_empty())
        .map(|n| {
            let saved_profile = saved_wifi_profiles.iter().find(
                |sc| matches!(&sc.summary, SettingsSummary::Wifi { ssid, .. } if ssid == &n.ssid),
            );
            let is_static = saved_profile
                .and_then(|sc| sc.ipv4.as_ref())
                .is_some_and(|ip| ip.method == IpMethod::Manual);
            let security = if n.is_eap {
                WifiSecurityKind::Enterprise
            } else if n.security_features.sae {
                WifiSecurityKind::Wpa3Sae
            } else if n.secured || n.is_psk {
                WifiSecurityKind::WpaPsk
            } else {
                WifiSecurityKind::Open
            };
            WifiNetworkInfo {
                ssid: n.ssid.into_boxed_str(),
                bssid: if n.best_bssid.is_empty() {
                    n.bssid.map(Into::into)
                } else {
                    Some(n.best_bssid.into_boxed_str())
                },
                strength: n.strength.unwrap_or(0),
                security,
                connected: n.is_active,
                saved: n.known || saved_profile.is_some(),
                ip4_cidr: n.ip4_address.map(Into::into),
                connection_uuid: saved_profile.map(|sc| sc.uuid.clone().into_boxed_str()),
                is_static,
            }
        })
        .collect();
    sort_wifi(&mut wifi_networks);
    wifi_networks
}

fn map_nm_error(err: ConnectionError) -> NetworkError {
    match err {
        ConnectionError::AuthFailed
        | ConnectionError::MissingPassword
        | ConnectionError::SupplicantConfigFailed => {
            NetworkError::invalid_credentials(err.to_string())
        }
        ConnectionError::Timeout | ConnectionError::SupplicantTimeout => {
            NetworkError::timeout(err.to_string())
        }
        ConnectionError::NotFound
        | ConnectionError::NoWifiDevice
        | ConnectionError::NoWiredDevice
        | ConnectionError::NoSavedConnection
        | ConnectionError::SavedConnectionNotFound(_) => NetworkError::not_found(err.to_string()),
        other => NetworkError::dbus(other.to_string()),
    }
}

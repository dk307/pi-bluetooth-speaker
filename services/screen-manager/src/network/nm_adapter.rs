//! `nmrs`-backed [`NmApi`] implementation (thin D-Bus adapter).
//!
//! Contains no domain logic beyond type conversion; everything testable lives
//! in [`super::nm_backend`] behind the [`NmApi`] seam. The pure helpers
//! [`build_ipv4_patch`] and [`map_nm_error`] are public so they can be tested
//! directly.

use std::collections::HashMap;

use async_trait::async_trait;
use futures_util::StreamExt;
use nmrs::models::{
    ActiveConnection, DeviceState, IpMethod, NetworkEvent, NetworkEventStream, SavedConnection,
    SettingsPatch, SettingsSummary, WifiSecurity,
};
use nmrs::raw::zvariant::{OwnedObjectPath, OwnedValue, Value};
use nmrs::{ConnectByUuidConfig, ConnectionError, NetworkManager};

use super::nm_api::{
    NmApi, NmProfileKind, NmSavedProfile, NmState, NmWifiDevice, NmWifiNetwork, NmWiredDevice,
};
use super::types::{Ipv4Config, NetworkError, WifiSecurityKind};

const NM_SERVICE: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_IFACE: &str = "org.freedesktop.NetworkManager";

/// Live `NetworkManager` D-Bus adapter.
pub struct NmrsApi {
    nm: NetworkManager,
    /// Persistent `NetworkManager` event stream reused across `wait_for_change`
    /// calls so `nmrs` does not spawn detached `tokio::spawn` + `zbus` proxy
    /// caching tasks on every `AccessPointsChanged` / `select!` wake.
    event_stream: tokio::sync::Mutex<Option<NetworkEventStream>>,
}

impl std::fmt::Debug for NmrsApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NmrsApi")
            .field("nm", &self.nm)
            .finish_non_exhaustive()
    }
}

impl NmrsApi {
    /// Connects to the system D-Bus `NetworkManager` daemon.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when the system bus or daemon is unavailable.
    pub async fn connect() -> Result<Self, NetworkError> {
        let nm = NetworkManager::new().await.map_err(map_nm_error)?;
        Ok(Self {
            nm,
            event_stream: tokio::sync::Mutex::new(None),
        })
    }

    async fn read_state_once(&self) -> Result<NmState, NetworkError> {
        let snap = self.nm.snapshot().await.map_err(map_nm_error)?;
        let wired = self
            .nm
            .list_wired_device_details()
            .await
            .map_err(map_nm_error)?
            .into_iter()
            .map(|w| NmWiredDevice {
                interface: w.interface,
                path: w.path,
                active_connection_id: w.active_connection_id,
                activated: matches!(w.state, DeviceState::Activated),
                speed_mbps: w.speed_mbps,
                ip4_cidr: w.ip4_address,
            })
            .collect();
        let networks = self
            .nm
            .list_networks(None)
            .await
            .map_err(map_nm_error)?
            .into_iter()
            .map(|n| {
                let security = if n.is_eap {
                    WifiSecurityKind::Enterprise
                } else if n.security_features.sae {
                    WifiSecurityKind::Wpa3Sae
                } else if n.secured || n.is_psk {
                    WifiSecurityKind::WpaPsk
                } else {
                    WifiSecurityKind::Open
                };
                NmWifiNetwork {
                    ssid: n.ssid,
                    bssid: if n.best_bssid.is_empty() {
                        n.bssid
                    } else {
                        Some(n.best_bssid)
                    },
                    strength: n.strength,
                    security,
                    is_active: n.is_active,
                    known: n.known,
                    ip4_cidr: n.ip4_address,
                }
            })
            .collect();
        let active_wifi_ssid = snap.active_connections.iter().find_map(|ac| match ac {
            ActiveConnection::Wifi(w) => Some(w.ssid.clone()),
            _ => None,
        });
        Ok(NmState {
            wifi_enabled: snap.wifi.enabled,
            wired,
            wifi_devices: snap
                .wifi_devices
                .iter()
                .map(|d| NmWifiDevice {
                    interface: d.interface.clone(),
                    path: d.path.as_str().to_owned(),
                })
                .collect(),
            networks,
            saved: snap.saved_connections.iter().map(convert_saved).collect(),
            active_wifi_ssid,
        })
    }
}

fn is_transient_dbus_object_race(err: &NetworkError) -> bool {
    let msg = err.summary();
    msg.contains("Object does not exist at path") || msg.contains("UnknownObject")
}

fn convert_saved(sc: &SavedConnection) -> NmSavedProfile {
    let kind = match &sc.summary {
        SettingsSummary::Wifi { ssid, .. } => NmProfileKind::Wifi { ssid: ssid.clone() },
        _ if sc.connection_type == "802-3-ethernet" => NmProfileKind::Ethernet,
        _ => NmProfileKind::Other,
    };
    NmSavedProfile {
        uuid: sc.uuid.clone(),
        id: sc.id.clone(),
        kind,
        interface_name: sc.interface_name.clone(),
        ipv4_manual: sc
            .ipv4
            .as_ref()
            .is_some_and(|ip| ip.method == IpMethod::Manual),
        gateway: sc.ipv4.as_ref().and_then(|ip| ip.gateway),
        dns: sc
            .ipv4
            .as_ref()
            .map(|ip| ip.dns.clone())
            .unwrap_or_default(),
    }
}

#[async_trait]
impl NmApi for NmrsApi {
    async fn read_state(&self) -> Result<NmState, NetworkError> {
        let mut attempt = 0;
        loop {
            match self.read_state_once().await {
                Ok(state) => return Ok(state),
                Err(err) if attempt < 2 && is_transient_dbus_object_race(&err) => {
                    attempt += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                Err(err) => return Err(err),
            }
        }
    }

    async fn scan_wifi(&self) -> Result<(), NetworkError> {
        self.nm.scan_networks(None).await.map_err(map_nm_error)
    }

    async fn connect_wifi(&self, ssid: &str, password: Option<&str>) -> Result<(), NetworkError> {
        let creds = match password {
            Some(pw) => WifiSecurity::WpaPsk { psk: pw.to_owned() },
            None => WifiSecurity::Open,
        };
        self.nm
            .connect(ssid, None, creds)
            .await
            .map_err(map_nm_error)
    }

    async fn connect_hidden_wifi(
        &self,
        ssid: &str,
        password: Option<&str>,
    ) -> Result<(), NetworkError> {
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

        if let Some(pw) = password {
            let mut sec_section: HashMap<&str, Value<'_>> = HashMap::new();
            sec_section.insert("key-mgmt", Value::from("wpa-psk"));
            sec_section.insert("psk", Value::from(pw));
            settings.insert("802-11-wireless-security", sec_section);
        }

        self.nm
            .add_and_activate_connection(settings, None, None)
            .await
            .map_err(map_nm_error)?;
        Ok(())
    }

    async fn disconnect_wifi(&self) -> Result<(), NetworkError> {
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

    async fn forget_wifi(&self, ssid: &str) -> Result<(), NetworkError> {
        self.nm.forget(ssid).await.map_err(map_nm_error)
    }

    async fn saved_uuid_for_ssid(&self, ssid: &str) -> Result<Option<String>, NetworkError> {
        self.nm
            .get_saved_connection_uuid(ssid)
            .await
            .map_err(map_nm_error)
    }

    async fn update_ipv4(&self, uuid: &str, config: &Ipv4Config) -> Result<(), NetworkError> {
        let patch = build_ipv4_patch(config)?;
        self.nm
            .update_saved_connection(uuid, patch)
            .await
            .map_err(map_nm_error)
    }

    async fn activate_profile(
        &self,
        uuid: &str,
        interface: Option<&str>,
    ) -> Result<(), NetworkError> {
        let cfg = match interface {
            Some(iface) => ConnectByUuidConfig::default().with_interface(iface),
            None => ConnectByUuidConfig::default(),
        };
        self.nm
            .connect_by_uuid(uuid, cfg)
            .await
            .map_err(map_nm_error)
    }

    async fn checkpoint_create(
        &self,
        device_path: &str,
        timeout_secs: u32,
    ) -> Result<String, NetworkError> {
        let dev = OwnedObjectPath::try_from(device_path)
            .map_err(|e| NetworkError::dbus(format!("invalid device path: {e}")))?;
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
                &(vec![dev], timeout_secs, flags),
            )
            .await
            .map_err(|e| NetworkError::dbus(e.to_string()))?
            .body()
            .deserialize()
            .map_err(|e| NetworkError::dbus(e.to_string()))?;
        Ok(reply.as_str().to_owned())
    }

    async fn checkpoint_destroy(&self, path: &str) -> Result<(), NetworkError> {
        let path = OwnedObjectPath::try_from(path)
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

    async fn checkpoint_rollback(&self, path: &str) -> Result<(), NetworkError> {
        let path = OwnedObjectPath::try_from(path)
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

    async fn delete_profile(&self, uuid: &str) -> Result<(), NetworkError> {
        self.nm
            .delete_saved_connection(uuid)
            .await
            .map_err(map_nm_error)
    }

    async fn wait_for_change(&self) {
        let mut guard = self.event_stream.lock().await;
        if guard.is_none() {
            if let Ok(stream) = self.nm.network_events().await {
                *guard = Some(stream);
            } else {
                drop(guard);
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                return;
            }
        }

        let Some(net_stream) = guard.as_mut() else {
            return;
        };

        loop {
            match net_stream.next().await {
                Some(Ok(
                    NetworkEvent::WirelessEnabledChanged
                    | NetworkEvent::ConnectivityChanged
                    | NetworkEvent::ActiveConnectionsChanged
                    | NetworkEvent::DeviceChanged { .. }
                    | NetworkEvent::AccessPointsChanged
                    | NetworkEvent::SettingsChanged(_),
                )) => return,
                Some(Ok(_)) => {}
                Some(Err(_)) | None => {
                    *guard = None;
                    drop(guard);
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    return;
                }
            }
        }
    }
}

fn dbus_value(value: Value<'_>) -> Result<OwnedValue, NetworkError> {
    OwnedValue::try_from(value).map_err(|e| NetworkError::dbus(e.to_string()))
}

/// Builds the `NetworkManager` settings patch for a DHCP or static IPv4 config.
///
/// # Errors
/// Returns [`NetworkError`] when a value cannot be converted to a D-Bus variant.
pub fn build_ipv4_patch(config: &Ipv4Config) -> Result<SettingsPatch, NetworkError> {
    let mut patch = SettingsPatch::default();
    let mut ipv4_map: HashMap<String, OwnedValue> = HashMap::new();
    match config {
        Ipv4Config::Dhcp => {
            ipv4_map.insert("method".to_owned(), dbus_value(Value::from("auto"))?);
            patch.remove = ["address-data", "addresses", "gateway", "dns-data", "dns"]
                .iter()
                .map(|k| ("ipv4".to_owned(), (*k).to_owned()))
                .collect();
        }
        Ipv4Config::Static(st) => {
            ipv4_map.insert("method".to_owned(), dbus_value(Value::from("manual"))?);

            let mut addr_dict: HashMap<String, Value<'static>> = HashMap::new();
            addr_dict.insert(
                "address".to_owned(),
                Value::from(st.address.addr.to_string()),
            );
            addr_dict.insert(
                "prefix".to_owned(),
                Value::from(u32::from(st.address.prefix)),
            );
            ipv4_map.insert(
                "address-data".to_owned(),
                dbus_value(Value::from(vec![addr_dict]))?,
            );

            if let Some(gw) = st.gateway {
                ipv4_map.insert(
                    "gateway".to_owned(),
                    dbus_value(Value::from(gw.to_string()))?,
                );
            } else {
                patch.remove.push(("ipv4".to_owned(), "gateway".to_owned()));
            }
            if st.dns.is_empty() {
                patch
                    .remove
                    .push(("ipv4".to_owned(), "dns-data".to_owned()));
                patch.remove.push(("ipv4".to_owned(), "dns".to_owned()));
            } else {
                let dns_list: Vec<String> = st.dns.iter().map(ToString::to_string).collect();
                ipv4_map.insert("dns-data".to_owned(), dbus_value(Value::from(dns_list))?);
            }
        }
    }
    patch.raw_overlay = Some(HashMap::from([("ipv4".to_owned(), ipv4_map)]));
    Ok(patch)
}

/// Maps an `nmrs` [`ConnectionError`] onto the domain [`NetworkError`].
#[must_use]
pub fn map_nm_error(err: ConnectionError) -> NetworkError {
    let msg = err.to_string();
    match err {
        ConnectionError::AuthFailed
        | ConnectionError::MissingPassword
        | ConnectionError::SupplicantConfigFailed => {
            NetworkError::invalid_credentials(msg).with_source(err)
        }
        ConnectionError::Timeout | ConnectionError::SupplicantTimeout => {
            NetworkError::timeout(msg).with_source(err)
        }
        ConnectionError::NotFound
        | ConnectionError::NoWifiDevice
        | ConnectionError::NoWiredDevice
        | ConnectionError::NoSavedConnection
        | ConnectionError::SavedConnectionNotFound(_) => {
            NetworkError::not_found(msg).with_source(err)
        }
        other => NetworkError::dbus(msg).with_source(other),
    }
}

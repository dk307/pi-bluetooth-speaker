//! Dependency-injection seam over the `NetworkManager` D-Bus API.
//!
//! [`NmApi`] exposes only the primitive operations the screen needs, using
//! plain data types so the snapshot-building, IPv4 orchestration, checkpoint
//! rollback, and factory-reset logic in [`super::NetworkClient`] can run
//! against a fake on any host. The `nmrs`-backed implementation lives in
//! [`super::nm_adapter`].

use std::fmt::Debug;
use std::net::Ipv4Addr;

use async_trait::async_trait;

use super::types::{Ipv4Config, NetworkError, WifiSecurityKind};

/// Wired Ethernet device as reported by `NetworkManager`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NmWiredDevice {
    /// Linux interface name (e.g. `"eth0"`).
    pub interface: String,
    /// D-Bus object path of the device.
    pub path: String,
    /// Active connection profile id, if connected.
    pub active_connection_id: Option<String>,
    /// `true` when the device state is activated.
    pub activated: bool,
    /// Negotiated link speed in Mbps, if reported.
    pub speed_mbps: Option<u32>,
    /// Active IPv4 address with CIDR suffix, if any.
    pub ip4_cidr: Option<String>,
}

/// Wi-Fi device as reported by `NetworkManager`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NmWifiDevice {
    /// Linux interface name (e.g. `"wlan0"`).
    pub interface: String,
    /// D-Bus object path of the device.
    pub path: String,
}

/// Visible Wi-Fi network grouped by SSID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NmWifiNetwork {
    /// Network SSID.
    pub ssid: String,
    /// Strongest BSSID, if known.
    pub bssid: Option<String>,
    /// Signal strength `0..=100`, if known.
    pub strength: Option<u8>,
    /// Security classification.
    pub security: WifiSecurityKind,
    /// Currently active.
    pub is_active: bool,
    /// A saved profile exists.
    pub known: bool,
    /// Active IPv4 address with CIDR suffix, if connected.
    pub ip4_cidr: Option<String>,
}

impl Default for NmWifiNetwork {
    fn default() -> Self {
        Self {
            ssid: String::new(),
            bssid: None,
            strength: None,
            security: WifiSecurityKind::Open,
            is_active: false,
            known: false,
            ip4_cidr: None,
        }
    }
}

/// Connection type of a saved profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NmProfileKind {
    /// Wired Ethernet profile.
    Ethernet,
    /// Wi-Fi profile for `ssid`.
    Wifi {
        /// Profile SSID.
        ssid: String,
    },
    /// Any other profile type (VPN, bridge, ...).
    Other,
}

/// Saved `NetworkManager` connection profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NmSavedProfile {
    /// Profile UUID.
    pub uuid: String,
    /// Human-visible profile id.
    pub id: String,
    /// Profile connection type.
    pub kind: NmProfileKind,
    /// Bound interface, if any.
    pub interface_name: Option<String>,
    /// `true` when `ipv4.method` is manual.
    pub ipv4_manual: bool,
    /// Configured IPv4 gateway.
    pub gateway: Option<Ipv4Addr>,
    /// Configured IPv4 DNS servers.
    pub dns: Vec<Ipv4Addr>,
}

/// Point-in-time raw `NetworkManager` state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NmState {
    /// Whether the Wi-Fi radio is enabled.
    pub wifi_enabled: bool,
    /// Wired devices.
    pub wired: Vec<NmWiredDevice>,
    /// Wi-Fi devices.
    pub wifi_devices: Vec<NmWifiDevice>,
    /// Visible Wi-Fi networks.
    pub networks: Vec<NmWifiNetwork>,
    /// Saved profiles.
    pub saved: Vec<NmSavedProfile>,
    /// SSID of the active Wi-Fi connection, if any.
    pub active_wifi_ssid: Option<String>,
}

/// Primitive `NetworkManager` operations.
#[expect(
    clippy::double_must_use,
    reason = "async_trait macro emits #[must_use] on Pin<Box<dyn Future>>"
)]
#[async_trait]
pub trait NmApi: Send + Sync + Debug {
    /// Reads the current raw state.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when the daemon cannot be queried.
    async fn read_state(&self) -> Result<NmState, NetworkError>;

    /// Triggers a Wi-Fi scan.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when scanning fails.
    async fn scan_wifi(&self) -> Result<(), NetworkError>;

    /// Connects to a visible network (`None` password means open).
    ///
    /// # Errors
    /// Returns [`NetworkError`] on authentication failure, timeout, or missing network.
    async fn connect_wifi(&self, ssid: &str, password: Option<&str>) -> Result<(), NetworkError>;

    /// Creates and activates a hidden-SSID profile.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when profile creation or activation fails.
    async fn connect_hidden_wifi(
        &self,
        ssid: &str,
        password: Option<&str>,
    ) -> Result<(), NetworkError>;

    /// Disconnects every active Wi-Fi connection.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when deactivation fails.
    async fn disconnect_wifi(&self) -> Result<(), NetworkError>;

    /// Deletes the saved Wi-Fi profile for `ssid`.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when no such profile exists or deletion fails.
    async fn forget_wifi(&self, ssid: &str) -> Result<(), NetworkError>;

    /// Looks up the saved profile UUID for `ssid`.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when the lookup fails.
    async fn saved_uuid_for_ssid(&self, ssid: &str) -> Result<Option<String>, NetworkError>;

    /// Rewrites the IPv4 section of profile `uuid`.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when the update is rejected.
    async fn update_ipv4(&self, uuid: &str, config: &Ipv4Config) -> Result<(), NetworkError>;

    /// Activates profile `uuid`, optionally pinned to `interface`.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when activation fails.
    async fn activate_profile(
        &self,
        uuid: &str,
        interface: Option<&str>,
    ) -> Result<(), NetworkError>;

    /// Creates a rollback checkpoint over `device_path`; returns its object path.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when the checkpoint cannot be created.
    async fn checkpoint_create(
        &self,
        device_path: &str,
        timeout_secs: u32,
    ) -> Result<String, NetworkError>;

    /// Destroys (confirms) checkpoint `path`.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when the call fails.
    async fn checkpoint_destroy(&self, path: &str) -> Result<(), NetworkError>;

    /// Rolls back to checkpoint `path`.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when the call fails.
    async fn checkpoint_rollback(&self, path: &str) -> Result<(), NetworkError>;

    /// Deletes saved profile `uuid`.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when deletion fails.
    async fn delete_profile(&self, uuid: &str) -> Result<(), NetworkError>;

    /// Resolves when `NetworkManager` signals a relevant state change.
    async fn wait_for_change(&self);
}

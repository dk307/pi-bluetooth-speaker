//! `NetworkManager` D-Bus client and host-testable mock backend.
//!
//! Wraps `nmrs` behind a single [`NetworkClient`] with [`NetworkClient::new_mocked`]
//! for deterministic host and CI testing without D-Bus or `NetworkManager`.

pub(crate) mod mock;
pub mod nm_adapter;
pub mod nm_api;
pub(crate) mod nm_backend;
pub mod types;

use std::sync::Arc;

#[doc(inline)]
pub use mock::NetworkMockCtrl;
#[doc(inline)]
pub use types::{
    CheckpointHandle, EthernetStatus, IpTarget, Ipv4Cidr, Ipv4Config, NetworkError,
    NetworkSnapshotView, StaticIpv4Config, WifiNetworkInfo, WifiSecurityKind,
};

use mock::MockBackend;
use nm_api::NmApi;
use nm_backend::NmBackend;

/// Default rollback window (in seconds) for static IPv4 checkpoints.
pub const DEFAULT_CHECKPOINT_TIMEOUT_SECS: u32 = 30;

#[derive(Debug)]
enum Backend {
    Nm(NmBackend),
    Mock(MockBackend),
}

/// Cheaply cloneable, thread-safe `NetworkManager` client.
#[derive(Clone, Debug)]
pub struct NetworkClient {
    backend: Arc<Backend>,
}

impl NetworkClient {
    /// Connects to the live `NetworkManager` daemon over the system D-Bus.
    ///
    /// # Errors
    /// Returns [`NetworkError`] if the system D-Bus or `NetworkManager` is unavailable.
    pub async fn connect_nm() -> Result<Self, NetworkError> {
        Ok(Self::with_api(Arc::new(
            nm_adapter::NmrsApi::connect().await?,
        )))
    }

    /// Creates a client over an injected [`NmApi`] (live adapter or test fake).
    #[must_use]
    pub fn with_api(api: Arc<dyn NmApi>) -> Self {
        Self {
            backend: Arc::new(Backend::Nm(NmBackend::new(api))),
        }
    }

    /// Creates an in-memory mocked client paired with its [`NetworkMockCtrl`].
    #[must_use]
    pub fn new_mocked() -> (Self, NetworkMockCtrl) {
        let (ctrl, state, notify) = NetworkMockCtrl::new();
        let client = Self {
            backend: Arc::new(Backend::Mock(MockBackend::new(state, notify))),
        };
        (client, ctrl)
    }

    /// Queries the current Ethernet and Wi-Fi network snapshot.
    ///
    /// # Errors
    /// Returns [`NetworkError`] if the D-Bus query fails.
    pub async fn snapshot(&self) -> Result<NetworkSnapshotView, NetworkError> {
        match self.backend.as_ref() {
            Backend::Nm(nm) => nm.snapshot().await,
            Backend::Mock(mock) => mock.snapshot(),
        }
    }

    /// Triggers a Wi-Fi access-point scan.
    ///
    /// # Errors
    /// Returns [`NetworkError`] if no Wi-Fi device exists or scanning fails.
    pub async fn scan_wifi(&self) -> Result<(), NetworkError> {
        match self.backend.as_ref() {
            Backend::Nm(nm) => nm.scan_wifi().await,
            Backend::Mock(mock) => mock.scan_wifi(),
        }
    }

    /// Connects to an open, WPA-PSK, or hidden Wi-Fi network.
    ///
    /// # Errors
    /// Returns [`NetworkError`] on invalid credentials, timeout, or missing network.
    pub async fn connect_wifi(
        &self,
        ssid: &str,
        password: Option<&str>,
        hidden: bool,
    ) -> Result<(), NetworkError> {
        match self.backend.as_ref() {
            Backend::Nm(nm) => nm.connect_wifi(ssid, password, hidden).await,
            Backend::Mock(mock) => mock.connect_wifi(ssid, password, hidden),
        }
    }

    /// Disconnects the active Wi-Fi connection, if any.
    ///
    /// # Errors
    /// Returns [`NetworkError`] if disconnecting fails.
    pub async fn disconnect_wifi(&self) -> Result<(), NetworkError> {
        match self.backend.as_ref() {
            Backend::Nm(nm) => nm.disconnect_wifi().await,
            Backend::Mock(mock) => mock.disconnect_wifi(),
        }
    }

    /// Deletes the saved `NetworkManager` profile for `ssid`.
    ///
    /// # Errors
    /// Returns [`NetworkError`] if no saved profile exists or deletion fails.
    pub async fn forget_wifi(&self, ssid: &str) -> Result<(), NetworkError> {
        match self.backend.as_ref() {
            Backend::Nm(nm) => nm.forget_wifi(ssid).await,
            Backend::Mock(mock) => mock.forget_wifi(ssid),
        }
    }

    /// Applies DHCP or static IPv4 settings, creating a rollback checkpoint for static IP.
    ///
    /// # Errors
    /// Returns [`NetworkError`] if updating or activating the profile fails.
    pub async fn apply_ipv4_config(
        &self,
        target: &IpTarget,
        config: &Ipv4Config,
        rollback_timeout_secs: u32,
    ) -> Result<Option<CheckpointHandle>, NetworkError> {
        match self.backend.as_ref() {
            Backend::Nm(nm) => {
                nm.apply_ipv4_config(target, config, rollback_timeout_secs)
                    .await
            }
            Backend::Mock(mock) => mock.apply_ipv4_config(target, config, rollback_timeout_secs),
        }
    }

    /// Confirms a static IPv4 checkpoint so changes persist permanently.
    ///
    /// # Errors
    /// Returns [`NetworkError`] if destroying the checkpoint fails.
    pub async fn keep_checkpoint(&self, handle: &CheckpointHandle) -> Result<(), NetworkError> {
        match self.backend.as_ref() {
            Backend::Nm(nm) => nm.keep_checkpoint(handle).await,
            Backend::Mock(mock) => mock.keep_checkpoint(handle),
        }
    }

    /// Reverts a static IPv4 checkpoint back to the prior working configuration.
    ///
    /// # Errors
    /// Returns [`NetworkError`] if rolling back the checkpoint fails.
    pub async fn revert_checkpoint(&self, handle: &CheckpointHandle) -> Result<(), NetworkError> {
        match self.backend.as_ref() {
            Backend::Nm(nm) => nm.revert_checkpoint(handle).await,
            Backend::Mock(mock) => mock.revert_checkpoint(handle),
        }
    }

    /// Deletes all saved Wi-Fi profiles and resets Ethernet profiles to DHCP.
    ///
    /// # Errors
    /// Returns [`NetworkError`] if any profile operation fails.
    pub async fn factory_reset(&self) -> Result<(), NetworkError> {
        match self.backend.as_ref() {
            Backend::Nm(nm) => nm.factory_reset().await,
            Backend::Mock(mock) => mock.factory_reset(),
        }
    }

    /// Waits until `NetworkManager` (or the mock controller) signals a state change.
    pub async fn wait_for_change(&self) {
        match self.backend.as_ref() {
            Backend::Nm(nm) => nm.wait_for_change().await,
            Backend::Mock(mock) => mock.wait_for_change().await,
        }
    }
}

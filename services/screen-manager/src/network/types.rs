//! Domain types, validated IPv4 configuration, and canonical errors for networking.

use std::backtrace::Backtrace;
use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::net::Ipv4Addr;
use std::str::FromStr;

/// Security classification for a discovered or saved Wi-Fi network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiSecurityKind {
    /// Open network requiring no passphrase.
    Open,
    /// WPA/WPA2 Personal pre-shared key.
    WpaPsk,
    /// WPA3 Personal (SAE).
    Wpa3Sae,
    /// WPA/WPA2/WPA3 Enterprise (802.1X).
    Enterprise,
}

impl WifiSecurityKind {
    /// Returns `true` when the network requires a passphrase or credentials.
    #[must_use]
    pub const fn requires_auth(self) -> bool {
        !matches!(self, Self::Open)
    }

    /// Short human-readable security badge label.
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::WpaPsk => "WPA2",
            Self::Wpa3Sae => "WPA3",
            Self::Enterprise => "802.1X",
        }
    }
}

/// Validated IPv4 address with CIDR prefix length (`1..=32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4Cidr {
    /// Host IPv4 address.
    pub addr: Ipv4Addr,
    /// Network prefix length (`1..=32`).
    pub prefix: u8,
}

impl Ipv4Cidr {
    /// Creates a new [`Ipv4Cidr`] after validating that `prefix` is in `1..=32`
    /// and `addr` is not unspecified (`0.0.0.0`).
    ///
    /// # Errors
    /// Returns a descriptive error string if the address or prefix is invalid.
    pub fn new(addr: Ipv4Addr, prefix: u8) -> Result<Self, String> {
        if addr.is_unspecified() {
            return Err("IPv4 address cannot be 0.0.0.0".to_owned());
        }
        if !(1..=32).contains(&prefix) {
            return Err(format!("CIDR prefix /{prefix} must be between 1 and 32"));
        }
        Ok(Self { addr, prefix })
    }

    /// Parses `"192.168.1.50/24"` (or `"192.168.1.50"` defaulting to `/24`).
    ///
    /// # Errors
    /// Returns a concise user-facing error string if parsing or validation fails.
    pub fn parse_str(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("IPv4 address is required".to_owned());
        }
        let (addr_str, prefix) = match trimmed.split_once('/') {
            Some((ip, pfx)) => {
                let prefix = pfx
                    .trim()
                    .parse::<u8>()
                    .map_err(|_parse| format!("Invalid CIDR prefix '/{pfx}'"))?;
                (ip.trim(), prefix)
            }
            None => (trimmed, 24),
        };
        let addr = Ipv4Addr::from_str(addr_str)
            .map_err(|_parse| format!("Invalid IPv4 address '{addr_str}'"))?;
        Self::new(addr, prefix)
    }
}

impl Display for Ipv4Cidr {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

/// Static IPv4 configuration parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticIpv4Config {
    /// Host IPv4 address and CIDR prefix.
    pub address: Ipv4Cidr,
    /// Optional default gateway.
    pub gateway: Option<Ipv4Addr>,
    /// DNS server addresses.
    pub dns: Vec<Ipv4Addr>,
}

impl StaticIpv4Config {
    /// Parses user-entered strings for IPv4/CIDR, optional gateway, and
    /// comma/space-separated DNS servers.
    ///
    /// # Errors
    /// Returns a concise user-facing validation message if any field is invalid.
    pub fn parse_fields(ip_cidr: &str, gateway: &str, dns_list: &str) -> Result<Self, String> {
        let address = Ipv4Cidr::parse_str(ip_cidr)?;
        let gw_trimmed = gateway.trim();
        let gateway = if gw_trimmed.is_empty() {
            None
        } else {
            let gw = Ipv4Addr::from_str(gw_trimmed)
                .map_err(|_parse| format!("Invalid gateway IP '{gw_trimmed}'"))?;
            if gw.is_unspecified() {
                return Err("Gateway cannot be 0.0.0.0".to_owned());
            }
            Some(gw)
        };

        let mut dns = Vec::new();
        for token in dns_list
            .split([',', ' '])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let addr = Ipv4Addr::from_str(token)
                .map_err(|_parse| format!("Invalid DNS server '{token}'"))?;
            if addr.is_unspecified() {
                return Err("DNS server cannot be 0.0.0.0".to_owned());
            }
            if !dns.contains(&addr) {
                dns.push(addr);
            }
        }

        Ok(Self {
            address,
            gateway,
            dns,
        })
    }
}

/// IPv4 addressing mode for an interface or profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ipv4Config {
    /// Automatic DHCP configuration.
    Dhcp,
    /// Manual static IPv4 configuration.
    Static(StaticIpv4Config),
}

/// Target interface or profile for IPv4 configuration changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpTarget {
    /// Wired Ethernet interface.
    Ethernet {
        /// Linux interface name (e.g. `"eth0"`).
        interface: Box<str>,
        /// Saved connection UUID, if one already exists.
        connection_uuid: Option<Box<str>>,
    },
    /// Wi-Fi connection profile.
    Wifi {
        /// Network SSID.
        ssid: Box<str>,
        /// Saved connection UUID, if one already exists.
        connection_uuid: Option<Box<str>>,
    },
}

/// Wired Ethernet status snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EthernetStatus {
    /// Linux interface name (e.g. `"eth0"`).
    pub interface: Box<str>,
    /// Whether an IP connection is currently active.
    pub connected: bool,
    /// Physical link carrier present (`speed_mbps > 0` or connected).
    pub carrier: bool,
    /// Negotiated link speed in Mbps, if reported.
    pub speed_mbps: Option<u32>,
    /// Active IPv4 address with CIDR suffix, if any.
    pub ip4_cidr: Option<Box<str>>,
    /// Configured or active gateway, if known.
    pub gateway: Option<Box<str>>,
    /// Configured DNS servers as comma-separated text.
    pub dns: Option<Box<str>>,
    /// `true` when the active/saved profile uses manual static IPv4.
    pub is_static: bool,
    /// Saved connection UUID, if any.
    pub connection_uuid: Option<Box<str>>,
    /// Saved connection profile name, if any.
    pub connection_id: Option<Box<str>>,
    /// `NetworkManager` D-Bus device object path.
    pub device_path: Box<str>,
}

/// Discovered or active Wi-Fi network entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetworkInfo {
    /// Network SSID.
    pub ssid: Box<str>,
    /// Strongest BSSID observed, if any.
    pub bssid: Option<Box<str>>,
    /// Signal strength `0..=100`.
    pub strength: u8,
    /// Security kind (`Open`, `WPA2`, `WPA3`, `802.1X`).
    pub security: WifiSecurityKind,
    /// `true` when currently active on the Wi-Fi device.
    pub connected: bool,
    /// `true` when a saved `NetworkManager` profile exists.
    pub saved: bool,
    /// Active IPv4 address with CIDR suffix, if connected.
    pub ip4_cidr: Option<Box<str>>,
    /// Saved connection UUID, if known.
    pub connection_uuid: Option<Box<str>>,
    /// `true` when the saved profile uses static IPv4.
    pub is_static: bool,
}

/// Consolidated network state snapshot pushed to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkSnapshotView {
    /// Whether the Wi-Fi radio is enabled.
    pub wifi_enabled: bool,
    /// Wired Ethernet status, if an Ethernet device is present.
    pub ethernet: Option<EthernetStatus>,
    /// Wi-Fi networks sorted by connected first, then descending signal strength.
    pub wifi_networks: Vec<WifiNetworkInfo>,
    /// Primary Wi-Fi interface name (e.g. `"wlan0"`).
    pub wifi_interface: Option<Box<str>>,
    /// Primary Wi-Fi device D-Bus object path.
    pub wifi_device_path: Option<Box<str>>,
    /// Active Wi-Fi IPv4 CIDR, if connected.
    pub wifi_ip4_cidr: Option<Box<str>>,
    /// Active Wi-Fi gateway, if known.
    pub wifi_gateway: Option<Box<str>>,
    /// Active Wi-Fi DNS servers as comma-separated text.
    pub wifi_dns: Option<Box<str>>,
    /// Active Wi-Fi SSID, if connected.
    pub wifi_connected_ssid: Option<Box<str>>,
}

/// Active `NetworkManager` rollback checkpoint handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointHandle {
    /// D-Bus object path of the checkpoint.
    pub path: Box<str>,
    /// Rollback timeout in seconds.
    pub timeout_secs: u32,
}

/// Specific category of a [`NetworkError`].
#[derive(Debug)]
enum NetworkErrorKind {
    InvalidCredentials(Box<str>),
    Timeout(Box<str>),
    NotFound(Box<str>),
    InvalidInput(Box<str>),
    Dbus(Box<str>),
    Cancelled(Box<str>),
}

/// Formats a slice of IPv4 DNS servers as a comma-separated string, or `None` when empty.
#[must_use]
pub(crate) fn join_dns(dns: &[Ipv4Addr]) -> Option<Box<str>> {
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

/// Canonical error type for `NetworkManager` and mock networking operations.
pub struct NetworkError {
    kind: NetworkErrorKind,
    source: Option<Box<dyn Error + Send + Sync>>,
    backtrace: Backtrace,
}

impl NetworkError {
    /// Creates an invalid-credentials error (e.g. wrong Wi-Fi passphrase).
    #[must_use]
    pub fn invalid_credentials(msg: impl Into<Box<str>>) -> Self {
        Self {
            kind: NetworkErrorKind::InvalidCredentials(msg.into()),
            source: None,
            backtrace: Backtrace::capture(),
        }
    }

    /// Creates a timeout error.
    #[must_use]
    pub fn timeout(msg: impl Into<Box<str>>) -> Self {
        Self {
            kind: NetworkErrorKind::Timeout(msg.into()),
            source: None,
            backtrace: Backtrace::capture(),
        }
    }

    /// Creates a not-found error.
    #[must_use]
    pub fn not_found(msg: impl Into<Box<str>>) -> Self {
        Self {
            kind: NetworkErrorKind::NotFound(msg.into()),
            source: None,
            backtrace: Backtrace::capture(),
        }
    }

    /// Creates an invalid-input validation error.
    #[must_use]
    pub fn invalid_input(msg: impl Into<Box<str>>) -> Self {
        Self {
            kind: NetworkErrorKind::InvalidInput(msg.into()),
            source: None,
            backtrace: Backtrace::capture(),
        }
    }

    /// Creates a D-Bus / `NetworkManager` transport error.
    #[must_use]
    pub fn dbus(msg: impl Into<Box<str>>) -> Self {
        Self {
            kind: NetworkErrorKind::Dbus(msg.into()),
            source: None,
            backtrace: Backtrace::capture(),
        }
    }

    /// Creates a task-cancellation error.
    #[must_use]
    pub fn cancelled(msg: impl Into<Box<str>>) -> Self {
        Self {
            kind: NetworkErrorKind::Cancelled(msg.into()),
            source: None,
            backtrace: Backtrace::capture(),
        }
    }

    /// Attaches an upstream cause for [`std::error::Error::source`].
    #[must_use]
    pub fn with_source(mut self, source: impl Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }

    /// Returns `true` when authentication / passphrase failed.
    #[must_use]
    pub const fn is_invalid_credentials(&self) -> bool {
        matches!(self.kind, NetworkErrorKind::InvalidCredentials(_))
    }

    /// Returns `true` when the operation timed out.
    #[must_use]
    pub const fn is_timeout(&self) -> bool {
        matches!(self.kind, NetworkErrorKind::Timeout(_))
    }

    /// Returns `true` when the target network, device, or profile was not found.
    #[must_use]
    pub const fn is_not_found(&self) -> bool {
        matches!(self.kind, NetworkErrorKind::NotFound(_))
    }

    /// Returns `true` when caller input failed validation.
    #[must_use]
    pub const fn is_invalid_input(&self) -> bool {
        matches!(self.kind, NetworkErrorKind::InvalidInput(_))
    }

    /// Returns `true` when a D-Bus or `NetworkManager` error occurred.
    #[must_use]
    pub const fn is_dbus(&self) -> bool {
        matches!(self.kind, NetworkErrorKind::Dbus(_))
    }

    /// Returns `true` when the operation was cancelled.
    #[must_use]
    pub const fn is_cancelled(&self) -> bool {
        matches!(self.kind, NetworkErrorKind::Cancelled(_))
    }

    /// Single-line, backtrace-free summary suitable for UI banners and logs.
    #[must_use]
    pub fn summary(&self) -> String {
        match &self.kind {
            NetworkErrorKind::InvalidCredentials(msg) => format!("Authentication failed: {msg}"),
            NetworkErrorKind::Timeout(msg) => format!("Connection timed out: {msg}"),
            NetworkErrorKind::NotFound(msg) => format!("Not found: {msg}"),
            NetworkErrorKind::InvalidInput(msg) => msg.to_string(),
            NetworkErrorKind::Dbus(msg) => format!("NetworkManager error: {msg}"),
            NetworkErrorKind::Cancelled(msg) => format!("Cancelled: {msg}"),
        }
    }
}

impl fmt::Debug for NetworkError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetworkError")
            .field("kind", &self.kind)
            .field("source", &self.source)
            .field("backtrace", &self.backtrace)
            .finish()
    }
}

impl Display for NetworkError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.summary())?;
        if self.backtrace.status() == std::backtrace::BacktraceStatus::Captured {
            write!(f, "\n{}", self.backtrace)?;
        }
        Ok(())
    }
}

impl Error for NetworkError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_deref().map(|e| e as &(dyn Error + 'static))
    }
}

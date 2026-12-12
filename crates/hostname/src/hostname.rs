//! Unified appliance hostname and device-name synchronization over D-Bus.

use std::backtrace::Backtrace;
use std::fmt::{self, Formatter};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use speaker_bluetooth::{BluetoothDevice, BtError, is_absent_service_error};
use speaker_common::impl_canonical_error_display;

/// Maximum UTF-8 byte length accepted for a user-facing [`DeviceName`].
pub const MAX_DEVICE_NAME_LEN: usize = 64;

/// Maximum RFC-1123 label length for a [`StaticHostname`].
pub const MAX_STATIC_HOSTNAME_LEN: usize = 63;

/// Fallback RFC-1123 hostname used when a [`DeviceName`] has no ASCII alphanumeric characters.
pub const DEFAULT_STATIC_HOSTNAME: &str = "dietpi-speaker";

/// Default `ConfigFS` USB UAC2 gadget `iProduct` descriptor path.
pub const DEFAULT_UAC2_PRODUCT_PATH: &str =
    "/sys/kernel/config/usb_gadget/uac2/strings/0x409/product";

/// Validated user-facing speaker display name (`BlueZ` `Alias` and `PrettyHostname`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceName(Box<str>);

impl DeviceName {
    /// Parses and validates a user-facing device name, trimming outer whitespace.
    ///
    /// # Errors
    /// Returns [`SystemError`] if the trimmed name is empty, exceeds
    /// [`MAX_DEVICE_NAME_LEN`], or contains ASCII control characters.
    pub fn parse(raw: &str) -> Result<Self, SystemError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(SystemError::invalid_input("Device name cannot be empty"));
        }
        if trimmed.len() > MAX_DEVICE_NAME_LEN {
            return Err(SystemError::invalid_input(format!(
                "Device name exceeds {MAX_DEVICE_NAME_LEN} bytes"
            )));
        }
        if trimmed.chars().any(char::is_control) {
            return Err(SystemError::invalid_input(
                "Device name cannot contain control characters",
            ));
        }
        Ok(Self(trimmed.into()))
    }

    /// Returns the validated device name slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeviceName {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Validated RFC-1123 static hostname derived from a [`DeviceName`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticHostname(Box<str>);

impl StaticHostname {
    /// Derives a lowercase RFC-1123 hostname label from `name`.
    ///
    /// Non-ASCII-alphanumeric runs collapse to `-`, leading/trailing `-` are
    /// stripped, the label is truncated to [`MAX_STATIC_HOSTNAME_LEN`], and
    /// empty results fall back to [`DEFAULT_STATIC_HOSTNAME`].
    #[must_use]
    pub fn from_device_name(name: &DeviceName) -> Self {
        let mut slug = String::with_capacity(name.as_str().len().min(MAX_STATIC_HOSTNAME_LEN));
        let mut prev_dash = true;
        for ch in name.as_str().chars() {
            if ch.is_ascii_alphanumeric() {
                if slug.len() >= MAX_STATIC_HOSTNAME_LEN {
                    break;
                }
                slug.push(ch.to_ascii_lowercase());
                prev_dash = false;
            } else if !prev_dash && slug.len() < MAX_STATIC_HOSTNAME_LEN {
                slug.push('-');
                prev_dash = true;
            }
        }
        while slug.ends_with('-') {
            slug.pop();
        }
        if slug.is_empty() {
            slug.push_str(DEFAULT_STATIC_HOSTNAME);
        }
        Self(slug.into_boxed_str())
    }

    /// Returns the static hostname slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StaticHostname {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Result of synchronizing the appliance name across D-Bus subsystems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceNameOutcome {
    /// Validated display name applied to `BlueZ` and `PrettyHostname`.
    pub device_name: DeviceName,
    /// Derived RFC-1123 hostname applied to `StaticHostname`.
    pub static_hostname: StaticHostname,
}

#[derive(Debug)]
enum SystemErrorKind {
    InvalidInput {
        message: Box<str>,
    },
    Bluetooth {
        source: BtError,
    },
    Dbus {
        details: Box<str>,
        source: zbus::Error,
    },
    MockFault {
        message: Box<str>,
    },
}

/// Canonical error returned by [`SystemSetup`] operations.
#[derive(Debug)]
pub struct SystemError {
    kind: Box<SystemErrorKind>,
    backtrace: Backtrace,
}

impl SystemError {
    fn new(kind: SystemErrorKind) -> Self {
        Self {
            kind: Box::new(kind),
            backtrace: Backtrace::capture(),
        }
    }

    /// Creates an invalid-input error.
    #[must_use]
    pub fn invalid_input(message: impl Into<Box<str>>) -> Self {
        Self::new(SystemErrorKind::InvalidInput {
            message: message.into(),
        })
    }

    /// Returns `true` when the caller supplied an invalid name.
    #[must_use]
    pub const fn is_invalid_input(&self) -> bool {
        matches!(&*self.kind, SystemErrorKind::InvalidInput { .. })
    }

    /// Returns `true` when the failure originated in `BlueZ`.
    #[must_use]
    pub const fn is_bluetooth(&self) -> bool {
        matches!(&*self.kind, SystemErrorKind::Bluetooth { .. })
    }

    /// Returns `true` when a system D-Bus call failed.
    #[must_use]
    pub const fn is_dbus(&self) -> bool {
        matches!(&*self.kind, SystemErrorKind::Dbus { .. })
    }

    fn fmt_kind(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match &*self.kind {
            SystemErrorKind::InvalidInput { message } => f.write_str(message),
            SystemErrorKind::Bluetooth { source } => {
                write!(f, "Bluetooth error: {}", source.summary())
            }
            SystemErrorKind::Dbus { details, source } => write!(f, "{details}: {source}"),
            SystemErrorKind::MockFault { message } => write!(f, "mock fault: {message}"),
        }
    }
}

impl From<BtError> for SystemError {
    fn from(source: BtError) -> Self {
        Self::new(SystemErrorKind::Bluetooth { source })
    }
}

impl_canonical_error_display!(SystemError);

impl std::error::Error for SystemError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &*self.kind {
            SystemErrorKind::Bluetooth { source } => Some(source),
            SystemErrorKind::Dbus { source, .. } => Some(source),
            SystemErrorKind::InvalidInput { .. } | SystemErrorKind::MockFault { .. } => None,
        }
    }
}

#[derive(Debug, Default)]
struct MockState {
    pretty_hostname: Option<Box<str>>,
    static_hostname: Option<Box<str>>,
    usb_gadget_product: Option<Box<str>>,
    usb_gadget_product_path: Option<PathBuf>,
    restarted_units: Vec<Box<str>>,
    fault: Option<Box<str>>,
}

/// Test controller for inspecting and injecting faults into a mocked [`SystemSetup`].
#[derive(Debug, Clone)]
pub struct SystemSetupMockCtrl {
    state: Arc<Mutex<MockState>>,
}

impl SystemSetupMockCtrl {
    /// Returns the last `PrettyHostname` recorded by the mock backend.
    #[must_use]
    pub fn pretty_hostname(&self) -> Option<Box<str>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pretty_hostname
            .clone()
    }

    /// Returns the last `StaticHostname` recorded by the mock backend.
    #[must_use]
    pub fn static_hostname(&self) -> Option<Box<str>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .static_hostname
            .clone()
    }

    /// Returns all systemd unit names passed to `RestartUnit`.
    #[must_use]
    pub fn restarted_units(&self) -> Vec<Box<str>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .restarted_units
            .clone()
    }

    /// Returns the last USB gadget `iProduct` string recorded by the mock backend.
    #[must_use]
    pub fn usb_gadget_product(&self) -> Option<Box<str>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .usb_gadget_product
            .clone()
    }

    /// Injects or clears a simulated system-bus fault.
    pub fn set_fault(&self, fault: Option<Box<str>>) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .fault = fault;
    }
}

#[derive(Debug, Clone)]
enum Backend {
    Dbus,
    Mock(Arc<Mutex<MockState>>),
}

/// Coordinates appliance-wide system setup over D-Bus (`hostname1`, `systemd1`, `BlueZ`).
#[derive(Debug, Clone)]
pub struct SystemSetup {
    backend: Backend,
}

impl SystemSetup {
    /// Creates a live D-Bus-backed [`SystemSetup`] handle.
    #[expect(
        clippy::new_without_default,
        reason = "D-Bus system handles must be constructed explicitly"
    )]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            backend: Backend::Dbus,
        }
    }

    /// Creates an in-memory mocked [`SystemSetup`] and its [`SystemSetupMockCtrl`].
    #[must_use]
    pub fn new_mocked() -> (Self, SystemSetupMockCtrl) {
        let state = Arc::new(Mutex::new(MockState::default()));
        (
            Self {
                backend: Backend::Mock(Arc::clone(&state)),
            },
            SystemSetupMockCtrl { state },
        )
    }

    /// Creates an in-memory mocked [`SystemSetup`] that also writes `iProduct`
    /// to `usb_gadget_product_path` when it exists.
    #[must_use]
    pub fn new_mocked_with_usb_path(
        usb_gadget_product_path: impl Into<PathBuf>,
    ) -> (Self, SystemSetupMockCtrl) {
        let state = Arc::new(Mutex::new(MockState {
            usb_gadget_product_path: Some(usb_gadget_product_path.into()),
            ..MockState::default()
        }));
        (
            Self {
                backend: Backend::Mock(Arc::clone(&state)),
            },
            SystemSetupMockCtrl { state },
        )
    }

    /// Synchronizes the appliance's Bluetooth alias, `systemd-hostnamed` pretty
    /// and static hostnames, and `upmpdcli.service` (via `%h` expansion).
    ///
    /// # Errors
    /// Returns [`SystemError`] if `raw_name` is invalid or updating `BlueZ` /
    /// system D-Bus fails.
    pub fn set_device_name(
        &self,
        bt: &BluetoothDevice,
        target_adapter: Option<&str>,
        raw_name: &str,
    ) -> Result<DeviceNameOutcome, SystemError> {
        let device_name = DeviceName::parse(raw_name)?;
        let static_hostname = StaticHostname::from_device_name(&device_name);

        match &self.backend {
            Backend::Mock(state) => {
                {
                    let guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(ref fault) = guard.fault {
                        return Err(SystemError::new(SystemErrorKind::MockFault {
                            message: fault.clone(),
                        }));
                    }
                }
                bt.set_alias_for_adapter(target_adapter, device_name.as_str())?;
                let usb_path = {
                    let mut guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.pretty_hostname = Some(device_name.as_str().into());
                    guard.static_hostname = Some(static_hostname.as_str().into());
                    guard.usb_gadget_product = Some(device_name.as_str().into());
                    guard.restarted_units.push("upmpdcli.service".into());
                    guard.usb_gadget_product_path.clone()
                };
                if let Some(path) = usb_path {
                    update_usb_gadget_product_best_effort(&path, device_name.as_str());
                }
            }
            Backend::Dbus => {
                let conn = apply_dbus_hostnames(&device_name, &static_hostname)?;
                bt.set_alias_for_adapter(target_adapter, device_name.as_str())?;
                restart_unit_best_effort(&conn, "upmpdcli.service");
                update_usb_gadget_product_best_effort(
                    Path::new(DEFAULT_UAC2_PRODUCT_PATH),
                    device_name.as_str(),
                );
            }
        }

        tracing::info!(
            device_name = device_name.as_str(),
            static_hostname = static_hostname.as_str(),
            "Synchronized appliance device name and hostname"
        );
        Ok(DeviceNameOutcome {
            device_name,
            static_hostname,
        })
    }
}

/// Sets the pretty and static hostnames over `conn`, tolerating an absent
/// `hostnamed` service (per AGENTS.md D-Bus absence rule) but propagating
/// every other transport or permission fault as a typed D-Bus error.
fn apply_dbus_hostnames_impl(
    conn: &zbus::blocking::Connection,
    device_name: &DeviceName,
    static_hostname: &StaticHostname,
) -> Result<(), SystemError> {
    if let Err(err) = conn.call_method(
        Some("org.freedesktop.hostname1"),
        "/org/freedesktop/hostname1",
        Some("org.freedesktop.hostname1"),
        "SetPrettyHostname",
        &(device_name.as_str(), false),
    ) && !is_absent_service_error(&err)
    {
        return Err(SystemError::new(SystemErrorKind::Dbus {
            details: "org.freedesktop.hostname1.SetPrettyHostname failed".into(),
            source: err,
        }));
    }

    if let Err(err) = conn.call_method(
        Some("org.freedesktop.hostname1"),
        "/org/freedesktop/hostname1",
        Some("org.freedesktop.hostname1"),
        "SetStaticHostname",
        &(static_hostname.as_str(), false),
    ) && !is_absent_service_error(&err)
    {
        return Err(SystemError::new(SystemErrorKind::Dbus {
            details: "org.freedesktop.hostname1.SetStaticHostname failed".into(),
            source: err,
        }));
    }

    Ok(())
}

/// Applies hostname and device-name updates over an injected D-Bus
/// connection instead of opening the system bus itself.
///
/// # Errors
/// Returns [`SystemError`] when a hostname1 call fails for a reason other
/// than the service being absent.
#[cfg(feature = "test-util")]
pub fn apply_dbus_hostnames_on(
    conn: &zbus::blocking::Connection,
    device_name: &DeviceName,
    static_hostname: &StaticHostname,
) -> Result<(), SystemError> {
    apply_dbus_hostnames_impl(conn, device_name, static_hostname)
}

/// Connects to the system bus and applies both hostnames via
/// [`apply_dbus_hostnames_impl`], returning the live connection for the
/// best-effort unit restart that follows.
fn apply_dbus_hostnames(
    device_name: &DeviceName,
    static_hostname: &StaticHostname,
) -> Result<zbus::blocking::Connection, SystemError> {
    let conn = zbus::blocking::Connection::system().map_err(|source| {
        SystemError::new(SystemErrorKind::Dbus {
            details: "failed to connect to system D-Bus".into(),
            source,
        })
    })?;
    apply_dbus_hostnames_impl(&conn, device_name, static_hostname)?;
    Ok(conn)
}

fn restart_unit_best_effort(conn: &zbus::blocking::Connection, unit: &str) {
    if let Err(err) = conn.call_method(
        Some("org.freedesktop.systemd1"),
        "/org/freedesktop/systemd1",
        Some("org.freedesktop.systemd1.Manager"),
        "RestartUnit",
        &(unit, "replace"),
    ) {
        tracing::warn!(
            unit,
            error = %err,
            "Failed to restart systemd unit after hostname update"
        );
    }
}

fn update_usb_gadget_product_best_effort(path: &Path, product_name: &str) {
    if !path.exists() {
        return;
    }
    if let Err(err) = std::fs::write(path, product_name) {
        tracing::warn!(
            path = %path.display(),
            error = %err,
            "Failed to update USB UAC2 gadget product string"
        );
    } else {
        tracing::debug!(
            path = %path.display(),
            product_name,
            "Updated USB UAC2 gadget product string"
        );
    }
}

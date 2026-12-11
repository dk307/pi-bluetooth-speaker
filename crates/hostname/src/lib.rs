//! Appliance system setup and unified D-Bus hostname synchronization.
//!
//! Coordinates device-name updates across `BlueZ` (`org.bluez.Adapter1.Alias`),
//! `systemd-hostnamed` (`org.freedesktop.hostname1`), and `systemd` unit
//! restarts (`upmpdcli.service`) behind a mockable backend.

pub(crate) mod hostname;

#[doc(inline)]
pub use hostname::{
    DEFAULT_STATIC_HOSTNAME, DeviceName, DeviceNameOutcome, MAX_DEVICE_NAME_LEN,
    MAX_STATIC_HOSTNAME_LEN, StaticHostname, SystemError, SystemSetup, SystemSetupMockCtrl,
};

/// Applies hostnames over an injected connection (test seam).
#[cfg(feature = "test-util")]
#[doc(inline)]
pub use hostname::apply_dbus_hostnames_on;

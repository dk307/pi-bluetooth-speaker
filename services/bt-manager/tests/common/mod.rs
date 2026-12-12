//! Shared integration-test helpers for the bt-manager suites.
//!
//! Integration tests compile as separate crates, so helpers used by more than
//! one `tests/*.rs` binary live here and are pulled in via `mod common;`.

use std::collections::HashMap;

use zbus::zvariant::Value;

/// Builds an `org.freedesktop.DBus.Properties.PropertiesChanged` signal for
/// `interface` carrying the given changed properties (no invalidated names).
pub fn props_signal(path: &str, interface: &str, props: HashMap<&str, Value<'_>>) -> zbus::Message {
    zbus::Message::signal(path, "org.freedesktop.DBus.Properties", "PropertiesChanged")
        .unwrap()
        .build(&(interface, props, Vec::<&str>::new()))
        .unwrap()
}

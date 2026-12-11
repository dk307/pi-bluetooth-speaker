//! Multi-source audio registry, arbitration, persistence, control, and D-Bus routing.

pub mod arbiter;
pub mod control;
pub mod dbus_sources;
pub mod manager;
pub mod mpd_volume_sync;
pub mod registry;
pub mod state_file;
pub mod uac2_volume_sync;
pub mod uac2_watch;

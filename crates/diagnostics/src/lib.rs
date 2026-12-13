//! Shared device diagnostics models, system collectors, and D-Bus proxies.
//!
//! Designed for reuse across both the on-device Slint UI (`screen-manager`)
//! and any future web/REST/WebSocket diagnostics frontend.

pub mod amp_dbus;
pub mod backend;
pub mod system;
pub mod types;

pub use amp_dbus::{
    AUDIO_MANAGER_AMP_PATH, AUDIO_MANAGER_DEST, AUDIO_MANAGER_IFACE, AudioManagerDiagProxy,
};
pub use backend::{
    DiagnosticsBackend, EncoderTelemetry, LightTelemetry, LiveDiagnosticsBackend,
    MockDiagnosticsBackend,
};
pub use system::{
    CORE_SERVICES, collect_system_diagnostics, format_uptime, parse_loadavg, parse_meminfo,
    parse_uptime_secs,
};
pub use types::{
    ActionOutcome, AmpDiag, BtDiag, DiagRow, DiagnosticsAction, DiagnosticsSnapshot, DspDiag,
    EncoderDiag, HealthStatus, LightDiag, ServiceDiagStatus, SubsystemId, SubsystemSummary,
    SystemDiag, TempDiag,
};

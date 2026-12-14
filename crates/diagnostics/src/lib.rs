//! Shared device diagnostics models, system collectors, and D-Bus proxies.
//!
//! Designed for reuse across both the on-device Slint UI (`screen-manager`)
//! and any future web/REST/WebSocket diagnostics frontend.

mod amp_dbus;
mod backend;
mod system;
mod types;

#[doc(inline)]
pub use amp_dbus::{
    AUDIO_MANAGER_AMP_PATH, AUDIO_MANAGER_DEST, AUDIO_MANAGER_IFACE, AudioManagerDiagProxy,
};
#[doc(inline)]
pub use backend::{
    DiagnosticsBackend, EncoderTelemetry, LightTelemetry, LiveDiagnosticsBackend,
    MockDiagnosticsBackend, format_now_hms, light_diag_from_reading,
};
#[doc(inline)]
pub use system::{
    CORE_SERVICES, collect_system_diagnostics, evaluate_system_health, format_uptime,
    friendly_service_state, parse_loadavg, parse_meminfo, parse_uptime_secs, service_display_name,
};
#[doc(inline)]
pub use types::{
    ActionOutcome, AmpDiag, BtDiag, DiagRow, DiagnosticsAction, DiagnosticsSnapshot, DspDiag,
    EncoderDiag, HealthStatus, LightDiag, ServiceDiagStatus, SubsystemId, SubsystemSummary,
    SystemDiag, TempDiag, TempSensorEntry,
};

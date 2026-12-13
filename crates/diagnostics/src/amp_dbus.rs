//! D-Bus proxy for querying `audio-manager` amplifier diagnostics without I2C contention.

use zbus::proxy;

/// Well-known D-Bus destination for `audio-manager`.
pub const AUDIO_MANAGER_DEST: &str = "org.speaker.AudioManager";
/// D-Bus object path for the amplifier interface.
pub const AUDIO_MANAGER_AMP_PATH: &str = "/org/speaker/amp";
/// D-Bus interface name for amplifier control and diagnostics.
pub const AUDIO_MANAGER_IFACE: &str = "org.speaker.AudioManager1";

/// Typed async D-Bus proxy for `org.speaker.AudioManager1`.
#[proxy(
    interface = "org.speaker.AudioManager1",
    default_service = "org.speaker.AudioManager",
    default_path = "/org/speaker/amp",
    gen_blocking = false
)]
pub trait AudioManagerDiag {
    /// Returns a JSON-encoded [`crate::types::AmpDiag`] snapshot.
    fn get_diagnostics(&self) -> zbus::Result<String>;

    /// Clears latched amplifier faults on the hardware.
    fn clear_faults(&self) -> zbus::Result<()>;
}

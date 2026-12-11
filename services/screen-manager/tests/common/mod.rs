//! Shared integration-test helpers for the screen-manager Bluetooth suites.
//!
//! Integration tests compile as separate crates, so helpers used by more than
//! one `tests/*.rs` binary live here and are pulled in via `mod common;`.

// Every test binary compiles this whole module but only calls the helpers it
// needs (e.g. `tick` for the bt suites, `poll_until` for the source suites),
// so unused-per-binary items would otherwise trip `dead_code` in siblings.
// No binary uses both helpers, so the expectation is fulfilled everywhere.
#![expect(
    dead_code,
    reason = "helpers are shared across test binaries; each uses its own subset"
)]

use std::sync::Mutex;
use std::time::{Duration, Instant};

use screen_manager::daemon::{BtMonitorState, BtSharedUpdate};
use screen_manager::ui::BtDevicesUpdate;
use speaker_bluetooth::{BluetoothDevice, DeviceCommandQueue, TransportCommandQueue};

/// Polls `probe` until it succeeds or `timeout` elapses.
///
/// Returns `true` once the probe succeeds and `false` on deadline, so each
/// caller keeps its own assertion message and return contract while sharing
/// one deadline/sleep loop instead of re-implementing it per test binary.
pub fn poll_until(timeout: Duration, mut probe: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while !probe() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// Drives one full worker tick and returns the staged screen update.
pub fn tick(
    state: &mut BtMonitorState,
    bt: &BluetoothDevice,
    shared: &Mutex<BtSharedUpdate>,
    transport: &TransportCommandQueue,
    commands: &DeviceCommandQueue,
    pairing_timeout: Duration,
) -> Option<BtDevicesUpdate> {
    assert!(
        state.poll_tick(bt, shared, transport, commands, pairing_timeout),
        "a tick only fails when a transport command interrupts it"
    );
    shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .devices
        .take()
}

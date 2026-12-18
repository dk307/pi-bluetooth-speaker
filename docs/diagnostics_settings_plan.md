# Device Diagnostics Settings Screen — Implementation Plan

**Status:** **Draft / Planned**
**Branch / Worktree:** `feat/diagnostics-settings` (`/root/pi-bluetooth-speaker-diagnostics`, branched from `origin/main`)

---

## 1. Goal & Scope

Add a **Diagnostics** settings page to `screen-manager` on the 800×480 touchscreen, surfacing live hardware, audio/DSP, connectivity, and system health telemetry—plus safe troubleshooting actions—by reusing the existing workspace diagnostic crates (`speaker-hardware`, `speaker-dsp`, `speaker-bluetooth`, `speaker-common`) and D-Bus APIs rather than spawning CLI subprocesses.

### Confirmed Design Decisions
1. **Domains Covered:** All 6 existing diagnostic domains (**Amplifier**, **DSP**, **Bluetooth**, **Temperature**, **Light Sensor**, **Rotary Encoder**) plus **System & Services** health (CPU temp, RAM, uptime/load, systemd service states).
2. **UI Layout & Navigation:** Summary overview cards (one per subsystem with a Material 3 health badge) on the main Diagnostics screen; tapping any card opens a dedicated **detailed drill-down sub-screen** with full metrics and subsystem-specific actions.
3. **Live Updating & Actions:** Continuous live updates while the Diagnostics screen is open (both in the Overview cards and inside any open Subsystem Detail View), with zero background polling when closed:
   - **~1s live refresh loop** for sensors (Temperature, Light lux/PWM), DSP (peaks, load %, buffer level, clipped count), Amplifier (volume, mute, faults), Bluetooth (RSSI, codec, pipeline), and System & Services (CPU temp, RAM, load, systemd units).
   - **Immediate event-driven push** for the **Rotary Encoder** (CW/CCW detents and button presses update the UI immediately as events arrive, without waiting for the 1s poll tick).
   - **Live status cue** (e.g., `"Live · HH:MM:SS"` timestamp in the sub-header) plus a manual **Refresh** button.
   - Safe troubleshooting actions:
     - **Amplifier:** Clear Faults
     - **DSP:** Reset Clipped Samples counter
     - **Rotary Encoder:** Interactive live event monitor (CW/CCW detents & button press) + RGB LED color test sweep
4. **Data Collection Architecture:** In-process crate APIs + D-Bus to `audio-manager` (avoids I2C/GPIO bus contention and subprocess overhead).
5. **Reusable Shared Crate (`crates/diagnostics`, package `speaker-diagnostics-core`):** All diagnostic snapshot types (`Serialize`/`Deserialize` for future JSON/REST/WebSocket web APIs), procfs/sysfs/systemd collectors, `audio-manager` D-Bus diagnostic client, `DiagnosticsBackend` trait, and `MockDiagnosticsBackend` live in a dedicated workspace library crate (`crates/diagnostics`) so `screen-manager`, `audio-manager`, and any future web service share the exact same business logic and schemas.

### Out of Scope
- Modifying `tools/diagnostics` CLI binaries (`amp-info`, `bt-info`, `dsp-info`, `encoder-read`, `light-read`, `temp-read`) or their NDJSON schemas.
- Persistent diagnostic logging/history to disk.
- System-mutating actions beyond the safe troubleshooting actions listed above (no service restarts, reboot/shutdown, or DSP filter editing from this screen).

---

## 2. Subsystem Data Sources & Contention Avoidance

| Subsystem | Underlying Crate / API | Contention & Ownership Strategy | Live Metrics | Interactive Actions |
|---|---|---|---|---|
| **Amplifier** | `speaker-hardware::amp` (`AmpStatus`) via `audio-manager` D-Bus | `audio-manager` owns the TAS5805m/HiFiBerry I2C bus. Extend `services/audio-manager/src/dbus_api.rs` with `GetDiagnostics()` (JSON or struct) & `ClearFaults()` so `screen-manager` never opens `/dev/i2c-*` for the amp. | Power/mute state, volume/gain, sample rate, fault flags (OT, OC, UV, OV, DC, clock fault), I2C bus/addr & status | **Clear Faults** (`ClearFaults` D-Bus call) |
| **DSP (CamillaDSP)** | `speaker-dsp` (`DspDevice`, `DspStatus`) | WebSocket (`127.0.0.1:1234`) supports concurrent clients. Query in-process from a background Tokio task in `screen-manager`. | Connection state, processing state, sample rate, buffer level, clipped samples, processing load %, capture/playback peak dBFS | **Reset Clipped** (`reset_clipped_samples()`) |
| **Bluetooth** | `speaker-bluetooth` (`BluetoothDevice`) | D-Bus queries to BlueZ, BlueALSA, and systemd (`bluetooth`, `bluealsa`, `bt-manager`). Safe in-process. | Adapter power/discoverable/pairable, connected device name/MAC/RSSI/codec, A2DP/AVRCP pipeline state, service states | — (links/defers to Bluetooth settings for pairing) |
| **Temperature** | `speaker-hardware::temp` (`TempSensor`) | Stateless sysfs reads from `/sys/bus/w1/devices/` (1-Wire DS18B20). Safe in-process on blocking pool (`speaker_common::runtime::run_blocking`). | Discovered sensor IDs, °C / °F readings, min/max session bounds, sensor bus status | — |
| **Light Sensor** | `speaker-hardware::light` (`LightSensor`) | `screen-manager` already owns `LightSensor` (BH1750 I2C) in `daemon.rs`. Expose cached/live reading & auto-brightness state via shared snapshot. | Lux reading, foot-candles, auto-brightness active state, target/current PWM backlight %, sensor status | — |
| **Rotary Encoder** | `speaker-hardware::encoder` (`EncoderDevice`, `EncoderStatus`) | `screen-manager` already owns `EncoderDevice` (GPIO interrupts + RGB LED). Tap into in-process event counter & LED controller. | Live CW/CCW detent counter, button press state/count, GPIO pin status, current LED color | **LED Test Sweep** (cycle R/G/B/prev via `set_leds`, acquiring `LedTestLease` so [`RotaryLedController`](rotary_led_status_plan.md) yields and restores status color afterward) |
| **System & Services** | `speaker-common::systemd` + Linux procfs/sysfs | Read `/sys/class/thermal/thermal_zone0/temp`, `/proc/meminfo`, `/proc/uptime`, `/proc/loadavg`; query `systemd1` over D-Bus for core units (`audio-manager`, `screen-manager`, `bt-manager`, `camilladsp`, `mpd`, `shairport-sync`, `upmpdcli`, `bluetooth`, `bluealsa`, `NetworkManager`). | CPU temp (°C), RAM used/total MB, uptime, 1m/5m load avg, per-service `ServiceState` badge | — |

---

## 3. Architecture & Component Design

### 3.1 Shared Diagnostics Crate (`crates/diagnostics`, `speaker-diagnostics-core`)
Create a new workspace library crate `crates/diagnostics` (depending on `speaker-common`, `speaker-hardware`, `speaker-dsp`, `speaker-bluetooth`, `serde`, `serde_json`, `zbus`, `tokio`) so `screen-manager`, `audio-manager`, and any future web backend share a single source of truth:
- `types.rs`:
  - `HealthStatus` (`Healthy`, `Warning`, `Error`, `Unavailable`) — `Serialize`/`Deserialize`
  - `DiagnosticsSnapshot` containing typed, JSON-serializable per-subsystem summaries + detail structs (`AmpDiag`, `DspDiag`, `BtDiag`, `TempDiag`, `LightDiag`, `EncoderDiag`, `SystemDiag`, `ServiceDiagStatus`).
  - `DiagnosticsAction` (`ClearAmpFaults`, `ResetDspClipped`, `RunEncoderLedTest`) and `ActionResult`.
- `system.rs`:
  - System/procfs/systemd collectors (`collect_system_diagnostics()`, `parse_thermal_millicelsius`, `parse_meminfo`, `parse_uptime_secs`, `parse_loadavg`) as pure, host-testable functions.
  - Systemd unit queries via `speaker_common::systemd::SystemdManagerProxyBlocking` / `SystemdUnitProxyBlocking`.
- `amp_dbus.rs`:
  - Shared `AmpDiag` JSON schema + `zbus` client proxy (`AudioManagerDiagProxy`) for `GetDiagnostics` and `ClearFaults`.
- `backend.rs`:
  - `DiagnosticsBackend` async trait (`collect_snapshot(&self)`, `run_action(&self, action: DiagnosticsAction)`).
  - `LiveDiagnosticsBackend` taking references/handles to `DspDevice`, `BluetoothDevice`, `TempSensor`, optional in-process `LightSensor` / `EncoderDevice` adapters (injected by `screen-manager` or future web/standalone callers), and `AudioManagerDiagProxy`.
  - `MockDiagnosticsBackend` (gated behind `#[cfg(feature = "test-util")]` or public mock constructor) for deterministic UI, web, and integration testing.

### 3.2 `audio-manager` D-Bus Extension (`services/audio-manager`)
- **Files:** `services/audio-manager/Cargo.toml`, `services/audio-manager/src/dbus_api.rs`, `services/audio-manager/src/amp_controller.rs`
- Depend on `speaker-diagnostics-core` for the canonical `AmpDiag` struct.
- Add D-Bus method `GetDiagnostics() -> zbus::fdo::Result<String>` (serialized `AmpDiag` JSON) and `ClearFaults() -> zbus::fdo::Result<()>`.
- `AmpController` executes the read/clear on its existing serialized amp command channel so there are zero concurrent I2C transactions.
- Add mockable integration tests in `services/audio-manager/tests/` covering `GetDiagnostics` and `ClearFaults` (including faulted vs healthy vs hardware-error states).

### 3.3 `screen-manager` Diagnostics Worker (`services/screen-manager/src/diagnostics/`)
Keep `screen-manager` thin—only lifecycle orchestration and Slint projection:
- `worker.rs`:
  - Background Tokio task spawned by `daemon.rs` wrapping `Arc<dyn DiagnosticsBackend>` from `speaker-diagnostics-core`.
  - Sleeps/idles with zero polling overhead when `active == false`.
  - When `active == true` (Diagnostics screen open), polls every `1.0s` (or immediately on `RefreshNow`, encoder event notification, or action completion) and publishes `DiagnosticsSnapshot` to `AppShell` via `tokio::sync::watch`, updating both the Overview cards and any open Detail View in real time.
  - Dispatches `DiagnosticsAction` (`ClearAmpFaults`, `ResetDspClipped`, `RunEncoderLedTest`), returning action feedback and triggering an immediate refresh.

### 3.4 Slint UI (`services/screen-manager/ui/`)
Follow the established 800×480 Material 3 overlay pattern used by `NetworkSettingsScreen` (`network_settings.slint`) and `BluetoothDevicesScreen` (`bluetooth_devices.slint`):
- **Entry Point (`settings_view.slint`):**
  - Add a **Diagnostics** `SettingsIconButton` tile to Row 2 of the Settings grid (using `assets/icons/config.svg` or a dedicated diagnostic icon if added), emitting `diagnostics_clicked()`.
- **New Component (`diagnostics_settings.slint`):**
  - Full-window overlay (`if root.diagnostics_open`) with `ScreenAppBar` (88px header: Back button, dynamic title `"Diagnostics"` or `"Diagnostics · <Subsystem>"`, and a Refresh `IconButton` on the right) + 392px scrollable `Flickable` viewport + `ThinScrollBar`.
  - **View 1 — Overview Grid:**
    - 2-column responsive grid (or compact 2-up cards) of 7 subsystem summary cards: **Amplifier**, **DSP**, **Bluetooth**, **Temperature**, **Light Sensor**, **Rotary Encoder**, **System & Services**.
    - Each card displays: subsystem icon, title, 1-line primary metric (e.g., `"24.5 °C"`, `"48 kHz · 0 clipped"`, `"Connected · LDAC"`), and a Material 3 status badge (`Healthy` = `primary_container`, `Warning` = `tertiary_container`, `Error` = `error_container`, `Unavailable` = `surface_container_highest`).
    - Tapping any card sets `selected_subsystem` and transitions to View 2.
  - **View 2 — Subsystem Detail View:**
    - Displays key-value `ExpressiveListRow` items for all detailed telemetry of the selected subsystem.
    - Conditionally renders subsystem action buttons (`FilledButton`) at the top/bottom when applicable:
      - Amp: **Clear Faults**
      - DSP: **Reset Clipped Counter**
      - Encoder: **Test RGB LEDs** + live detent/button readout card
    - Back button in `ScreenAppBar` returns from Detail View → Overview Grid, and from Overview Grid → Settings menu.
- **Controller (`services/screen-manager/src/ui/diagnostics_controller.rs` & `shell.rs`):**
  - Projects `DiagnosticsSnapshot` into Slint models/properties only when `diagnostics_open == true`.
  - Wires callbacks (`diagnostics_opened`, `diagnostics_closed`, `diagnostics_refresh`, `diagnostics_action(subsystem, action)`).

---

## 4. Verification & Testing Plan

All work must adhere to `AGENTS.md` and `services/screen-manager/AGENTS.md` (Microsoft Pragmatic Rust Guidelines, integration tests under `tests/` only, no inline `#[cfg(test)]` in `src/`):
1. **Unit / Integration Tests (`tests/`):**
   - `crates/diagnostics/tests/`: Pure procfs/sysfs parser edge cases (empty, malformed, valid), `DiagnosticsSnapshot` JSON roundtrip, `LiveDiagnosticsBackend` with mocked sub-devices, and `MockDiagnosticsBackend` action tests.
   - `services/audio-manager/tests/`: D-Bus `GetDiagnostics` and `ClearFaults` tests against mocked `AmpBackend`.
   - `services/screen-manager/tests/diagnostics_integration.rs`:
     - `DiagnosticsWorker` lifecycle (idle when closed, polls when open, stops polling when closed, executes actions and refreshes).
     - Slint UI shell integration tests using `MockDiagnosticsBackend` + software renderer: opening Diagnostics from Settings, verifying 7 overview cards and health badges, drilling down into each subsystem, triggering actions, and verifying Back navigation.
2. **Pre-Push Quality Gates:**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo llvm-cov --workspace --target x86_64-unknown-linux-gnu --fail-under-lines 85 --fail-under-functions 85`
   - `cargo build --target aarch64-unknown-linux-gnu --release --bins`
3. **Live Hardware Verification (Pi 3 via SSH):**
   - Run compiled `screen-manager` / `audio-manager` test or verify live telemetry on `root@$(cat PI_IP)` without modifying persistent configs.

---

## 5. Implementation Phases

1. **Phase 1 — Shared `crates/diagnostics` (`speaker-diagnostics-core`):** Create the workspace crate with `types.rs`, `system.rs`, `amp_dbus.rs`, `backend.rs` (`LiveDiagnosticsBackend` + `MockDiagnosticsBackend`), and integration tests under `crates/diagnostics/tests/`.
2. **Phase 2 — `audio-manager` D-Bus Diagnostics:** Add `GetDiagnostics` & `ClearFaults` to `audio-manager` using `AmpDiag` from `speaker-diagnostics-core` + integration tests.
3. **Phase 3 — `screen-manager` Worker & Slint UI:** Add the thin `diagnostics` worker, `diagnostics_settings.slint`, Settings tile & `AppWindow` overlay, `diagnostics_controller.rs`, and Slint integration tests.
4. **Phase 4 — Verification & Coverage:** Run full workspace `fmt`, `clippy`, `llvm-cov`, and `aarch64` release build.

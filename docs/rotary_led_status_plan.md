# State-Driven Rotary Encoder RGB LED

**Status:** Implemented (`feat/rotary-led-status`)

---

## 1. Overview

The EC12 rotary encoder's common-anode RGB LED ring provides immediate, glanceable hardware feedback for the appliance's operational state—amplifer faults, boot progress, mute, Bluetooth pairing/connection, active audio source, playback state, network warnings, and rotary interaction confirmation—driven from `screen-manager`'s existing 50 ms `sync_timer` loop with zero extra GPIO threads or timers.

---

## 2. Hardware Pinout & Electrical Capability

Defined in [`crates/hardware/src/encoder.rs`](../crates/hardware/src/encoder.rs):

| Signal | BCM GPIO | Physical Pin | Electrical Configuration |
| :--- | :---: | :---: | :--- |
| **LED Red** | `20` | `38` | Active-LOW common anode (3.3V), 330Ω series resistor |
| **LED Green** | `16` | `36` | Active-LOW common anode (3.3V), 180Ω series resistor |
| **LED Blue** | `12` | `32` | Active-LOW common anode (3.3V), 180Ω series resistor |

Digital GPIO driving supports 8 discrete [`RgbColor`](../crates/hardware/src/encoder.rs) combinations (`OFF`, `RED`, `GREEN`, `BLUE`, `YELLOW`, `CYAN`, `MAGENTA`, `WHITE`), extended with software blink/pulse patterns in [`services/screen-manager/src/ui/rotary_led.rs`](../services/screen-manager/src/ui/rotary_led.rs).

---

## 3. Priority-Ordered Color & State Table

Evaluated top-to-bottom on every 50 ms `sync_timer` tick; the highest-priority active condition wins. Hardware writes (`EncoderDevice::set_leds`) are issued **only when the resolved color changes**.

| Priority | State / Condition | Color | Pattern | Notes |
| :---: | :--- | :--- | :--- | :--- |
| **1** | **Diagnostics LED Test Active** | R → G → B sweep | Test sequence | Status controller yields via shared RAII `LedTestLease` (`led_test_active`) and immediately restores the live status color when the sweep finishes. |
| **2** | **Rotary LED Setting = Off** | `Off` | Solid | Controlled by `"Rotary LED"` in Basic Screen Settings (`rotary_led_enabled: false` in `config.json`). |
| **3** | **Amplifier Fault Active** | `Red` | Fast blink (200 ms half-period) | Driven by `org.speaker.AudioManager1` `FaultActive` D-Bus property/signal (`AmpState::Faulted` or thermal throttling). |
| **4** | **Boot Splash — Booting** | `White` | Slow blink (500 ms half-period) | Active while `boot_splash_visible == true`. |
| **4b** | **Boot Splash — Check Failed** | `Yellow` | Solid | Shown if any `BootProbe` check fails while the splash overlay is still visible. |
| **5** | **Rotary Turn / Click Feedback** | `White` | Brief flash (250 ms) | Tactile confirmation on knob rotation or push-switch press; suppressed during Amplifier Fault or Boot Splash. |
| **6** | **Muted** | `Red` | Solid | Driven by `audio-manager` `Muted` state. |
| **7** | **Bluetooth Pairing / Discovery** | `Blue` | Fast blink (250 ms half-period) | Active while the Bluetooth pairing modal or device discovery scan is running. |
| **8** | **Network Disconnected** *(when MPD active or idle)* | `Yellow` | Slow blink (1000 ms half-period) | Warns on lost Wi-Fi/Ethernet without overriding active local Bluetooth or USB playback; evaluated only after the first NetworkManager snapshot arrives. |
| **9** | **Bluetooth — Playing** | `Blue` | Solid | Active source = Bluetooth, playback running. |
| **9b** | **Bluetooth — Connected & Idle/Paused** | `Cyan` | Solid | Bluetooth peer connected, not actively playing. |
| **9c** | **Bluetooth — Waiting / Disconnected** | `Blue` | Slow blink (1000 ms half-period) | Active source = Bluetooth, no peer connected. |
| **10** | **Music Player (MPD) — Playing** | `Green` | Solid | Active source = MPD, playback running. |
| **10b** | **Music Player (MPD) — Paused / Idle** | `Green` | Slow blink (1000 ms half-period) | Active source = MPD, paused or stopped. |
| **11** | **USB Audio — Playing** | `Magenta` | Solid | Active source = USB OTG UAC2, playback running. |
| **11b** | **USB Audio — Idle / Waiting** | `Magenta` | Slow blink (1000 ms half-period) | Active source = USB OTG UAC2, idle. |
| **12** | **Other Source — Playing / Idle** | `White` / `Off` | Solid | Fallback for any custom `MediaSourceKind::Other`. |

---

## 4. Service & Configuration Contracts

1. **`audio-manager` D-Bus (`org.speaker.AudioManager1` at `/org/speaker/amp`):**
   - Exposes `FaultActive: bool` (`#[zbus(property)]`) and emits `PropertiesChanged` whenever `AmpController` enters or exits `CtrlState::Faulted` or active thermal throttling (`thermal_offset_raw > 0`).
   - `screen-manager`'s `AmpVolumeClient` (`services/screen-manager/src/volume.rs`) reads `FaultActive` alongside `Level` and `Muted` (falling back to `false` only on `UnknownProperty` for older `audio-manager` binaries while propagating transport/timeout errors).
2. **Diagnostics LED Test Lease:**
   - `ScreenEncoderAdapter::run_led_test` (`services/screen-manager/src/ui/diagnostics_controller.rs`) acquires an RAII `LedTestLease` that raises `led_test_active` for the duration of the R-G-B sweep and clears it on drop, forcing `RotaryLedController` to re-apply the live status color on the next tick.
3. **Settings & Persistence:**
   - `CoreConfig::rotary_led_enabled: bool` (defaults to `true` via `#[serde(default)]`).
   - Exposed in Basic Screen Settings as `SettingId::RotaryLed` (`"Rotary LED"`, `"Off"` / `"On"`).
4. **Clean Shutdown:**
   - `Session::shutdown` calls `RotaryLedController::turn_off` so the LED ring powers off cleanly when `screen-manager` exits.

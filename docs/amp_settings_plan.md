# Amplifier Settings & Profiles Plan (`audio-manager` + `screen-manager`)

## 1. Hardware Context & Scope

- **Hardware:** Raspberry Pi appliance | Infineon MERUS **MA12070P** (`2×BTL`, I2C `0x20`, **24 V PVDD**) | Purifi PTT5.25X04-NFA-01 woofer + Scan-Speak D3004/602200 tweeter.
- **Goal:** Add an **Amplifier** settings screen in `screen-manager` (tile icon: [`assets/icons/amplifier.svg`](../assets/icons/amplifier.svg)), backed by `audio-manager` over D-Bus (`org.speaker.AudioManager1` and `org.speaker.AudioSources1`) and `crates/hardware/src/amp.rs`.
- **Persistence & Recovery:** Persist profile, tuning, and volume cap in `/var/lib/speaker/amp-state.json` (backward-compatible `#[serde(default)]`) and re-apply on boot and post-fault recovery (`AmpController::reinit_registers`).

### Explicitly Out of Scope / Deferred
- **CamillaDSP:** Do **not** touch CamillaDSP config (`crossover.yml`, `silence_timeout_s`, `stop_on_rate_change`) or push WebSocket filter changes in this PR.
- **Mono Active Bi-Amp Offsets (Deferred):** Per-channel tweeter limiter offset (`-8 dB`) and hardware channel volume trim (`-5..-7 dB` in `0x42..0x46`) are deferred until the hardware is wired for mono active bi-amp.
- **Clear Amp Faults (`0x2D`):** Already implemented in **Diagnostics** (`crates/diagnostics`) and routed via `org.speaker.AudioManager1.ClearFaults`.
- **Excluded / Locked Hardware Controls:**
  - **Audio Input Gain (`0x25`):** Rejected — replaced by **Master Volume Cap** (`-24..=0 dB`).
  - **Audio Limiter On/Off (`0x36` bit 6):** Locked **ON** (`1`) to prevent hard clipping at 24 V PVDD.
  - **Manual Power Mode Override (`0x00` `manualPM`):** Locked **Dynamic** (`0`).
  - **`PMP1`, `PMP3`, `PMP5Custom`:** Excluded (EMI / external LC filter / unconfigured custom profile).
  - **`audio_proc_enable` (`0x35` bit 3), `I2sFormat` (`0x35` bits 2:0), Analog modes, `REG_PM2_CONFIG`, GPIO pins, `alsa_card`, `control_mode`:** Fixed hardware/pipeline parameters.
- **Diagnostics Telemetry Registers:** Keep existing verified MA12070P registers (`0x6D` latched faults, `0x7C` live faults, `0x62`/`0x66` DCU monitors).

---

## 2. Settings Catalog (Single-Page Amplifier Screen)

All settings live on one scrollable **Amplifier** screen. Selecting a built-in **Listening Profile** (`Reference`, `Everyday`, `High-Output`, `Late-Night`) applies that preset and renders the five profile-driven rows **read-only** (dimmed in UI and rejected by `audio-manager`). Selecting **`Custom`** unlocks those five rows for individual tuning.

### Global Settings *(always editable, independent of profiles)*
| Setting | Control | Options / Range | Default | Scope / Backing |
|---|---|---|---|---|
| **Listening Profile** | Selector | `Reference`, `Everyday`, `High-Output`, `Late-Night`, `Custom` | `Everyday` | Applies preset bundle (see §3); `Custom` unlocks individual tuning rows |
| **Max Volume Limit** | Stepper | `-24..=0 dB` (step `1 dB`, never `> 0 dB`) | `0 dB` | Global; caps MA12070P `0x40` (`0x18..=0x30`), smooth `1 dB` ramp-down (~150 ms) if lowered below live volume |
| **Source Switching** | Selector | `Last Played`, `Keep Current`, `By Priority` | `Last Played` | Global; reuses `org.speaker.AudioSources1.SetAutoSwitchPolicy` |

### Profile-Driven Tuning *(read-only on presets; editable when Listening Profile = `Custom`)*
| Setting | Control | Options / Range | Default (`Everyday`) | Register / Mask |
|---|---|---|---|---|
| **Amp Power Mode** | Selector | `Low Idle (PMP0)`, `High Perf (PMP2)`, `High Eff. (PMP4)` | `High Perf (PMP2)` | `REG_PM_PROFILE` (`0x1D`, mask `0x07`) |
| **Limiter Threshold** | Stepper | `-24..=-2 dBFS` (step `1 dB`) | `-4 dBFS` | `0x47..0x4A` (`reg = 24 - dB`), `0x4B = 0x00` |
| **Limiter Attack** | Selector | `Slow`, `Normal`, `Fast` | `Normal` | `REG_I2S_FORMAT` (`0x35`, bits 7:6, mask `0xC0`) |
| **Limiter Release** | Selector | `Slow`, `Normal`, `Fast` | `Normal` | `REG_I2S_FORMAT` (`0x35`, bits 5:4, mask `0x30`) |
| **Soft-Clipping** | Two-option | `Off` / `On` | `On` | `REG_SOFT_CLIP` (`0x0A`, bit 7 `lf_clamp_en`, mask `0x80`) |

### Action
| Action | Behavior |
|---|---|
| **Reset to Defaults** | Restores `Everyday` profile, `0 dB` Max Volume Limit, and `Last Played` Source Switching |

---

## 3. Profile Matrix (24 V PVDD — MA12070P Registers)

| Parameter | Reference | Everyday (Default) | High-Output | Late-Night |
|---|---|---|---|---|
| **Power Mode Profile** (`0x1D`, mask `0x07`) | `PMP2` (`0x02`) | `PMP2` (`0x02`) | `PMP4` (`0x04`) | `PMP0` (`0x00`) |
| **Limiter Threshold** (`0x47..0x4A`, `0x4B=0x00`) | `-2 dBFS` (`0x1A`) | `-4 dBFS` (`0x1C`) | `-3 dBFS` (`0x1B`) | `-18 dBFS` (`0x2A`) |
| **Limiter Attack / Release** (`0x35`, mask `0xF0`) | `Fast` / `Slow` | `Normal` / `Normal` | `Fast` / `Normal` | `Normal` / `Slow` |
| **Soft-Clipping** (`0x0A`, bit 7, mask `0x80`) | `Off` (`0x00`) | `On` (`0x80`) | `On` (`0x80`) | `Off` (`0x00`) |

---

## 4. Mandatory Backend Guardrails

1. **RMW-Only Writes:** Every register write must read-modify-write its exact bit mask so unrelated bits (`i2s_sck_pol` in `0x36`, `i2s_format` and `audio_proc_enable` in `0x35`, `ocp_latch_en` in `0x0A`) are never clobbered.
2. **Locked Control Bits:** `reinit_registers()` always enforces `manualPM = 0` (`Dynamic`), `I2sFormat::StandardI2s`, `audio_proc_enable = 1`, and `audio_proc_limiterEnable = 1`.
3. **Muted Profile / Tuning Switch Sequence:**
   - When switching profiles or modifying modulation/limiter/soft-clip registers while unmuted:
     1. Serial-mute (`0x36` bit 7 = `1`).
     2. Write target I2C registers (`0x1D`, `0x35`, `0x0A`, `0x47..0x4B`).
     3. Wait `100 ms` settle time.
     4. Serial-unmute (`0x36` bit 7 = `0`).
   - If the amp is already muted (user mute or idle stream), write registers directly and remain muted.
4. **Master Volume Cap Behavior:**
   - Stored as `volume_cap_db: i8` in `-24..=0` (maps to max raw `120..=144`, where `144` = `0 dB` = register `0x18`).
   - When computing effective hardware volume, clamp the user level to `<= max_raw_for_cap(volume_cap_db)` (and continue applying thermal throttle below that).
   - If the user lowers `Master Volume Cap` below the current live hardware level, ramp `0x40` down in smooth `1 dB` steps over `100–200 ms` to avoid clicks/pops.
5. **Transactional State Mutation:** Mutate in-memory state, D-Bus mirror, and `amp-state.json` strictly **after** hardware writes succeed.

---

## 5. Implementation Phases

### Phase 1: Hardware Driver (`crates/hardware/src/amp.rs`)
1. Add `REG_SOFT_CLIP: u8 = 0x0A` and `SOFT_CLIP_ENABLE_MASK: u8 = 0x80` (`lf_clamp_en`).
2. Add `write_soft_clip(&mut self, enabled: bool)` / `write_soft_clip_async(&self, enabled: bool)` (RMW on `0x0A` bit 7) and mock support in `AmpDeviceMock`.
3. Extend `AmpSettings` / `read_settings()` to decode 9 registers (`0x00, 0x1D, 0x25, 0x35, 0x36, 0x40, 0x41, 0x0A, 0x47`), exposing `audio_proc_enabled`, `limiter_enabled`, `limiter_threshold_dbfs`, `limiter_attack`, `limiter_release`, and `soft_clip`.
4. Centralize human-readable labels in `speaker_hardware::amp` (`PowerModeProfile::label()`, `PowerModeMon::label()`, `LimiterSlew::label()`, and `ListeningProfile::label()`) so `amp-info`, `diagnostics`, `audio-manager`, and `screen-manager` share one source of truth.
5. Add integration tests in `crates/hardware/tests/amp_device_integration.rs` covering `write_soft_clip(true/false)` RMW preservation of other `0x0A` bits, `read_settings()` extended decoding, `write_power_mode_profile`, `configure_limiter_slew`, `write_limiter_thresholds`, and unified labels.

### Phase 2: `audio-manager` State, Profiles, Controller & D-Bus (`services/audio-manager`)
1. **Domain Models & Persistence (`amp_state.rs`, `state_file.rs`):**
   - Re-export `ListeningProfile` from `speaker_hardware::amp` and add `AmpTuning` (`profile`, `volume_cap_db`, `pm_profile`, `limiter_threshold_dbfs`, `limiter_attack`, `limiter_release`, `soft_clip`) embedded in `AmpState` with `#[serde(default)]`.
   - Enforce domain invariants in `StateFile::load()` and `AmpController::boot_init()`: `volume_cap_db` in `-24..=0`, `limiter_threshold_dbfs` in `-24..=-2`, `pm_profile` in `{Pmp0, Pmp2, Pmp4}`.
   - Reject individual tuning mutations (`SetPowerModeProfile`, `SetLimiterThreshold`, `SetLimiterSlew`, `SetSoftClip`) unless `profile == ListeningProfile::Custom`.
2. **Controller (`amp_controller.rs`):**
   - Update `reinit_registers_with()` to apply persisted `AmpTuning` (`Dynamic`, `StandardI2s`, `audio_proc_enable`, `limiter_enable`, `pm_profile`, `limiter_slew`, `limiter_threshold`, `soft_clip`) while holding `/MUTE` LOW during boot and fault recovery.
   - Apply `volume_cap_db` in effective hardware volume calculation, with smooth `1 dB` ramp-down (~150 ms) when lowering the cap below current live level.
   - Add `AmpCommandKind` variants (`SetListeningProfile`, `SetVolumeCapDb`, `SetPowerModeProfile`, `SetLimiterThreshold`, `SetLimiterSlew`, `SetSoftClip`, `ResetAmpDefaults`) using the muted switch sequence (`with_muted_switch`, `100 ms` settle, transactional `hardware_muted`).
3. **D-Bus (`dbus_api.rs`):**
   - Expose methods & `#[zbus(property)]` getters (emitting `PropertiesChanged` on success) on `org.speaker.AudioManager1`:
     - `set_listening_profile(profile: &str)` / `listening_profile`
     - `set_volume_cap_db(db: i16)` / `volume_cap_db` *(wire type `i16`, validated into `i8` `-24..=0`)*
     - `set_power_mode_profile(profile: &str)` / `power_mode_profile`
     - `set_limiter_threshold_dbfs(dbfs: i16)` / `limiter_threshold_dbfs`
     - `set_limiter_slew(attack: &str, release: &str)` / `limiter_attack`, `limiter_release`
     - `set_soft_clip(enabled: bool)` / `soft_clip`
     - `reset_amp_defaults()`
   - Reuse existing `org.speaker.AudioSources1.SetAutoSwitchPolicy` / `auto_switch_policy`.
4. Add integration tests in `services/audio-manager/tests/` (including `dbus_amp_settings_integration.rs` on a private `dbus-daemon`) for profile presets, `Custom` guard enforcement, volume cap clamping & ramp, muted switch sequence, persistence round-trip, fault-recovery re-apply, and D-Bus validation.

### Phase 3: `screen-manager` UI, Diagnostics & `amp-info`
1. **D-Bus Client & Serialized Worker (`services/screen-manager/src/amp_settings.rs`, `src/ui/shell.rs`):**
   - Add a mockable async backend (`AmpSettingsBackend` / `LiveAmpSettingsBackend`) wrapping `org.speaker.AudioManager1` amp settings and `org.speaker.AudioSources1` `auto_switch_policy`.
   - Serialize all UI edits through a single FIFO `UnboundedSender<AmpWorkerRequest>` worker using `call_method` (not `call_noreply`) so D-Bus errors trigger automatic UI snapshot reconciliation.
2. **Single-Page Amplifier UI (`ui/settings_view.slint`, `ui/viewport.slint`, `ui/appwindow.slint`):**
   - Add an **Amplifier** tile to `SettingsView` using [`assets/icons/amplifier.svg`](../assets/icons/amplifier.svg).
   - Render all 8 settings + **Reset to Defaults** on one scrollable page, with `readonly: bool` disabling/dimming the 5 profile-driven rows whenever a built-in preset is active.
3. **Diagnostics & `amp-info` (`crates/diagnostics/src/{types.rs, backend.rs}`, `tools/diagnostics/src/cli/amp.rs`):**
   - Extend `AmpDiag` and `amp-info` (text + `--json`) with active profile, volume cap, power mode profile, limiter threshold/slew, and soft-clipping state.
   - Remove static/never-changing rows (`Hardware Bus`, `Modulation`, locked `Audio Limiter`) from Diagnostics and display `Live Power Mode` with `PowerModeMon::label()`.
4. Add host integration tests in `services/screen-manager/tests/amp_settings_integration.rs` covering row projection, read-only preset locking, `Custom` editing, bounds, and private `dbus-daemon` round-trips.

---

## 6. Verification Plan

Run all repository gates in `/root/pi-bluetooth-speaker-amp-settings`:
1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo llvm-cov --workspace --target x86_64-unknown-linux-gnu --fail-under-lines 85 --fail-under-functions 85`
4. `cargo build --target aarch64-unknown-linux-gnu --release --bins`

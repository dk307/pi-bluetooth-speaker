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

## 2. Settings Catalog (Basic vs. Advanced)

### Basic Settings
| Setting | Control | Options / Range | Default | Scope / Backing |
|---|---|---|---|---|
| **Listening Profile** | Selector | `Reference`, `Everyday`, `High-Output`, `Late-Night`, `Custom` | `Everyday` | Applies profile bundle (see §3); `Custom` auto-activates when any Advanced setting is edited |
| **Master Volume Cap** | Stepper | `-24..=0 dB` (step `1 dB`, never `> 0 dB`) | `0 dB` | Global (independent of profiles); caps MA12070P `0x40` (`0x18..=0x30`), smooth ramp down (100–200 ms) if lowered below live volume |
| **Source Auto-Switch Policy** | Selector | `Last Play`, `First Play`, `Priority` | `Last Play` | Global (independent of profiles); reuses `org.speaker.AudioSources1.SetAutoSwitchPolicy` |

### Advanced Settings *(editing any item switches Listening Profile → `Custom`)*
| Setting | Control | Options / Range | Default (`Everyday`) | Register / Mask |
|---|---|---|---|---|
| **Power Mode Profile** | Selector | `PMP0`, `PMP2`, `PMP4` | `PMP2` | `REG_PM_PROFILE` (`0x1D`, mask `0x07`) |
| **Limiter Threshold** | Stepper | `-24..=-2 dBFS` (step `1 dB`) | `-4 dBFS` | `0x47..0x4A` (`reg = 24 - dB`), `0x4B = 0x00` |
| **Limiter Attack** | Selector | `Slow`, `Normal`, `Fast` | `Normal` | `REG_I2S_FORMAT` (`0x35`, bits 7:6, mask `0xC0`) |
| **Limiter Release** | Selector | `Slow`, `Normal`, `Fast` | `Normal` | `REG_I2S_FORMAT` (`0x35`, bits 5:4, mask `0x30`) |
| **Soft-Clipping** | Two-option | `Off` / `On` | `On` | `REG_SOFT_CLIP` (`0x0A`, bit 7 `lf_clamp_en`, mask `0x80`) |
| **Reset to Defaults** | Action | Restores `Everyday` profile, `0 dB` Volume Cap, and `Last Play` Auto-Switch | — | Resets amp + source policy to defaults |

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
3. Add `Serialize, Deserialize, Display` and string/field helpers on `LimiterSlew` as needed.
4. Add integration tests in `crates/hardware/tests/amp_device_integration.rs` covering `write_soft_clip(true/false)` RMW preservation of other `0x0A` bits, `write_power_mode_profile`, `configure_limiter_slew`, and `write_limiter_thresholds`.

### Phase 2: `audio-manager` State, Profiles, Controller & D-Bus (`services/audio-manager`)
1. **Domain Models & Persistence (`amp_state.rs`, `state_file.rs`):**
   - Add `ListeningProfile` (`Reference`, `Everyday` [default], `HighOutput`, `LateNight`, `Custom`) and `AmpTuning` (`profile`, `volume_cap_db`, `pm_profile`, `limiter_threshold_dbfs`, `limiter_attack`, `limiter_release`, `soft_clip`) embedded in `AmpState` with `#[serde(default)]`.
   - Enforce domain invariants: `volume_cap_db` in `-24..=0`, `limiter_threshold_dbfs` in `-24..=-2`, `pm_profile` in `{Pmp0, Pmp2, Pmp4}`.
   - Editing any individual tuning parameter automatically sets `profile = ListeningProfile::Custom` (or matches a preset if desired; spec: any Advanced override transitions to `Custom`).
2. **Controller (`amp_controller.rs`):**
   - Update `reinit_registers()` to apply persisted `AmpTuning` (`Dynamic`, `StandardI2s`, `audio_proc_enable`, `limiter_enable`, `pm_profile`, `limiter_slew`, `limiter_threshold`, `soft_clip`).
   - Apply `volume_cap_db` in effective hardware volume calculation, with smooth `100–200 ms` ramp-down when lowering the cap below current live level.
   - Add `AmpCommandKind` variants (`SetListeningProfile`, `SetVolumeCapDb`, `SetPowerModeProfile`, `SetLimiterThreshold`, `SetLimiterSlew`, `SetSoftClip`, `ResetAmpDefaults`) using the muted switch sequence for register tuning changes.
3. **D-Bus (`dbus_api.rs`):**
   - Expose methods & `#[zbus(property)]` getters (emitting `PropertiesChanged` on success) on `org.speaker.AudioManager1`:
     - `set_listening_profile(profile: &str)` / `listening_profile`
     - `set_volume_cap_db(db: i8)` / `volume_cap_db`
     - `set_power_mode_profile(profile: &str)` / `power_mode_profile`
     - `set_limiter_threshold_dbfs(dbfs: i16)` / `limiter_threshold_dbfs`
     - `set_limiter_slew(attack: &str, release: &str)` / `limiter_attack`, `limiter_release`
     - `set_soft_clip(enabled: bool)` / `soft_clip`
     - `reset_amp_defaults()`
   - Reuse existing `org.speaker.AudioSources1.SetAutoSwitchPolicy` / `auto_switch_policy`.
4. Add integration tests in `services/audio-manager/tests/` for profile presets, `Custom` transition, volume cap clamping & ramp, muted switch sequence, persistence round-trip, fault-recovery re-apply, and D-Bus validation.

### Phase 3: `screen-manager` UI & D-Bus Client (`services/screen-manager`)
1. **D-Bus Client:**
   - Add an async mockable client wrapping `org.speaker.AudioManager1` amp settings + `org.speaker.AudioSources1` `auto_switch_policy`.
2. **UI (`ui/settings_view.slint` + Slint sub-views):**
   - Add an **Amplifier** tile to the `SettingsView` grid using [`assets/icons/amplifier.svg`](../assets/icons/amplifier.svg).
   - **Basic view:** `Listening Profile`, `Master Volume Cap`, `Source Auto-Switch Policy`, and an **Advanced** navigation row.
   - **Advanced view:** `Power Mode Profile`, `Limiter Threshold`, `Limiter Attack`, `Limiter Release`, `Soft-Clipping`, and a **Reset to Defaults** action.
   - Wire callbacks in `src/daemon.rs` to dispatch D-Bus updates asynchronously and sync UI state from D-Bus responses / `PropertiesChanged`.
3. Add host integration tests in `services/screen-manager/tests/` covering row projection, bounds, `Custom` profile transitions, and mock D-Bus round-trips.

---

## 6. Verification Plan

Run all repository gates in `/root/pi-bluetooth-speaker-amp-settings`:
1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo llvm-cov --workspace --target x86_64-unknown-linux-gnu --fail-under-lines 85 --fail-under-functions 85`
4. `cargo build --target aarch64-unknown-linux-gnu --release --bins`

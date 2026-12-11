# Plan: Raspberry Pi 4 USB OTG (UAC2) Audio Source up to 192 kHz

> **Status:** **Implemented (Phases 0–3 verified on live Pi 4 `6.18.65+rpt-rpi-v8`; Phase 4 optional).**
> **Target Scope:** Add a playback-only USB Audio Class 2.0 (UAC2) gadget input (`44.1–192 kHz`) on the Pi 4's USB-C OTG port as a first-class audio source (`id: "usb"`) in `audio-manager`, `CamillaDSP`, and `screen-manager`.

---

## 1. Architecture Summary

```mermaid
flowchart LR
    Host["USB Host\n(Laptop / Phone / DAP)"] -- "USB 2.0 HS ISOC OUT\n(VBUS-blocked cable, c_hs_bint=3)" --> UAC2["Linux ConfigFS uac2.usb0\n(hw:UAC2Gadget,0)\np_chmask=0, c_sync=async, fb_max=5"]
    UAC2 -- "USB IN Explicit Feedback\n(Capture Pitch 1000000)" --> Host
    UAC2 -- "AlsaDirect PCM\n(44.1–192 kHz)" --> DSP["CamillaDSP 5.0\n(enable_rate_adjust: true,\nzero software resampling)"]
    DSP -- "I2S S32_LE\n(64x BCLK)" --> DAC["hw:sndrpihifiberry,0\n→ MA12070P Amp"]

    UAC2 -. "ALSA Ctl: Capture Rate\n+ /sys/class/udc/*/state" .-> AM["audio-manager\n(uac2_watch + SourceManager)"]
    AM -- "SetConfigJson\n(device, samplerate, chunksize)" --> DSP
    AM -- "org.speaker.AudioSources1\n(disconnected / connected / streaming + rate)" --> UI["screen-manager\n(MediaSourceKind::UsbAudio)"]
```

### Core Design Choices
1. **Device Tree & Power:** Enable `dtoverlay=dwc2,dr_mode=peripheral` under `[pi4]` in `/boot/firmware/config.txt` (with `otg_mode=1` absent). Power the Pi 4 via the internal 5V supply on the GPIO header (externally fused, both 5V + 2 GND pins) and connect hosts via a **VBUS-blocked data cable** (keeping GND, D+, D-, and CC1/CC2 intact).
2. **ConfigFS UAC2 Gadget (`libcomposite` + `usb_f_uac2`):** Bound **once at boot** via a systemd oneshot unit (`uac2-gadget.service`, `Before=audio-manager.service`) and never unbound/recreated during runtime:
   - `p_chmask=0` (strips all microphone/USB IN descriptors — clean playback-only USB DAC)
   - `c_chmask=3` (stereo)
   - `c_srate=44100,48000,88200,96000,176400,192000`
   - `c_ssize=3` (`S24_3LE`, default starting point; verify against `c_ssize=4` `S32_LE` in Phase 0 host matrix)
   - `c_sync=async`, `fb_max=5` (+0.5% / ±5,000 ppm feedback headroom; CamillaDSP drives `Capture Pitch 1000000` directly)
   - `c_hs_bint=3` (`0.5 ms`, 2,000 pkts/s — keeps 192 kHz packets at `582 B` for `S24_3LE` / `776 B` for `S32_LE`, safely under the `1,024 B` single-transaction HS isochronous limit)
   - `c_volume_present=0`, `c_mute_present=0` for Phase 1 (fixed-level DAC; optional Phase 4 bidirectional volume sync)
3. **Direct Capture (`CaptureSpec::AlsaDirect` on `hw:UAC2Gadget,0`):** Completes the existing `AlsaDirect` variant in `services/audio-manager/src/sources/registry.rs`, preserves CamillaDSP's native `Capture Pitch 1000000` async feedback loop (zero software resampling), and uses `u_audio`'s native `SNDRV_CTL_EVENT_MASK_VALUE` notifications on `Capture Rate` plus `/sys/class/udc/<udc>/state` defense-in-depth for Pi 4 cable-unplug detection.
4. **Pure Metadata-Less DAC UI:** `screen-manager` adds `MediaSourceKind::UsbAudio` with a 3-state connection lifecycle (`Disconnected` / `ConnectedIdle` / `Streaming`), live `StreamMetadata` (`"USB PCM"`, sample rate, bit depth, stereo), all `TransportCapabilities` set to `false`, a USB placeholder icon, and clean fallback to the default Material 3 theme (`cover_seed = None`).

---

## 2. Critical Analysis of the Report: Rejected Items & Corrections

Every recommendation in the research report was audited against our actual codebase and live Pi 4 (`6.18.65+rpt-rpi-v8`). The following items are **explicitly rejected** or **corrected**:

| Item from Report | Verdict | Why Rejected / Corrected |
| :--- | :--- | :--- |
| **Option B (`snd-aloop` userspace bridge / `alsaloop` → `hw:Loopback,0,2`)** | **Rejected** | Breaks CamillaDSP's direct `Capture Pitch 1000000` USB feedback control (forcing software resampling or dual coupled loops), adds a supervised daemon + extra ring buffer + loopback reopen-lockout xrun risk, and leaves `CaptureSpec::AlsaDirect` unused. |
| **Legacy `g_audio.ko` gadget module** | **Rejected** | ConfigFS (`libcomposite` + `usb_f_uac2`) provides clean descriptor stripping (`p_chmask=0`), explicit `c_sync=async`, `fb_max=5`, `c_hs_bint=3`, USB strings, and optional Feature Unit attributes without module-reload workarounds. |
| **Bus-powering Pi 4 from host USB-C, or GPIO 5V + unmodified USB-C cable** | **Rejected** | Bus-powering Pi 4 + 7" DSI + BT dongle + USB drive risks brownouts/throttling; GPIO 5V + unmodified cable back-feeds +5V onto VBUS into the host, violating USB-C spec and breaking enumeration on dual-role laptops/phones. |
| **`c_hs_bint=4` (1.0 ms) or `c_sync=adaptive`** | **Rejected** | `c_hs_bint=4` overflows the `1,024 B` HS single-transaction isoc limit at 192 kHz (`1,158 B` for `S24_3LE`, `1,544 B` for `S32_LE` with `fb_max=5`). `c_sync=adaptive` drops the explicit feedback endpoint and forces CamillaDSP software resampling. |
| **`usb_f_hid` Consumer Control composite gadget (`hid.usb0` / `/dev/hidg0`)** | **Rejected** | *(Factual correction: `usb_f_hid.ko.xz` IS present in `6.18.65+rpt-rpi-v8`.)* However, adding a periodic Interrupt IN endpoint on Pi 4 `dwc2` unmasks 8,000 SOF IRQs/s in software and risks macOS composite UAC2 audio dropouts. Compromising 192 kHz streaming stability and adding HID daemon complexity for stateless media keys on a physically tethered host is a poor trade-off. Keep the gadget pure UAC2. |
| **`screen-manager` Visualizer 192 kHz "Nyquist Stretching (21% collapse)" rework** | **Rejected (Not Applicable)** | The report assumed `SubscribeSpectrum` delivers raw linear FFT bins `[0..Fs/2]`. In reality, `crates/dsp/src/visualizer.rs` (`spectrum_subscription_for_rate`) already requests **128 log-spaced bins bounded to `min_freq: 30.0`, `max_freq: 18000.0`** with explicit `frequencies: Arc<[f32]>`, and `ErbBandMapper::map_to_bands` in `services/screen-manager/src/visualizer/dsp_math.rs` rebuilds its LUT dynamically from those frequencies. No `screen-manager` visualizer code changes are needed. **Backend caveat:** if `CamillaDSP`'s internal `SubscribeSpectrum` FFT window is fixed rather than scaling with `chunksize=4096`, its raw bin spacing (`93.75–187.5 Hz`) could still starve `30–200 Hz` before log-binning—Phase 0's live 192 kHz sine sweep will catch any flat/stepped bass bars immediately. |
| **Upgrading `CamillaDSP 5.0.0-beta.3 → 5.0.0` during this PR** | **Rejected (Scope Creep)** | Violates PR blast-radius containment and Zero-Trust verification. The cited `005da35` fix applies to large upsampling ratios; UAC2 runs at native sample rate with zero resampling. **Revisit trigger:** only upgrade if Phase 0 bring-up hits capture stalls or `Capture Pitch` issues on `5.0.0-beta.3`. |
| **CamillaDSP `link_volume_control` / `link_mute_control`** | **Rejected** | Applies digital attenuation inside CamillaDSP on top of `audio-manager`'s MA12070P hardware I2C volume control (double attenuation). |
| **Host-side companion daemon for USB Cover Art / Track Metadata** | **Rejected** | Defeats driverless plug-and-play UAC2 DAC UX across macOS, Windows, Linux, iOS, and Android. |
| **Dynamic unbind/rebind of ConfigFS UAC2 gadget on source switch or unplug** | **Rejected** | Bind once at boot and keep `hw:UAC2Gadget,0` static for uptime to avoid kernel `u_audio` sound-card teardown races. |
| **MA12070P "unknown PLL lock / unmute sequence"** | **Corrected** | `crates/hardware/src/amp.rs` and `services/audio-manager/src/amp_controller.rs` already implement MA12070P PLL-lock gating and pop-free unmute; only empirical verification at 176.4 and 192 kHz (`GPIO 23 /ERROR`) is required. |

---

## 3. Phased Implementation Plan

### Phase 0: On-Device Hardware & Kernel Bring-Up Gate (Live Pi 4) — **Completed (`2026-12-09`)**
Verified on `dietpi2` (`192.168.2.179`, Raspberry Pi 4B Rev 1.5, `6.18.65+rpt-rpi-v8`, GPIO 5V powered):
1. **Power & Overlay:** Added `[pi4] dtoverlay=dwc2,dr_mode=peripheral` to `/boot/firmware/config.txt` (`otg_mode=1` absent) and rebooted. Verified `/sys/class/udc/fe980000.usb` populated, `vcgencmd get_throttled == 0x0`, `lsusb` still shows `TP-Link UB500` + `SanDisk Ultra`, and `screen-manager` / `audio-manager` / `camilladsp` all active.
2. **Host Enumeration & Windows 11 Naming Discovery:** Brought up `uac2.usb0` (`p_chmask=0`, `c_chmask=3`, `c_srate=44100,48000,88200,96000,176400,192000`, `c_ssize=3`, `c_sync=async`, `c_hs_bint=3`, `fb_max=5`, `c_volume_present=0`, `c_mute_present=0`) and connected a **Windows 11** host via VBUS-blocked cable.
   - Enumerated at **High-Speed** (`state == configured`), listing all 6 rates up to **192 kHz** with zero HS `wMaxPacketSize` warnings.
   - Writing `/sys/kernel/config/usb_gadget/uac2/strings/0x409/product` succeeded while `UDC` was bound.
   - **Important Windows 11 finding:** Windows 11 `usbaudio2.sys` displays `functions/uac2.usb0/function_name` (`UAC2Gadget`) as the Sound endpoint name rather than `strings/0x409/product` (`DietPi2`), and `c_terminal_type` defaulted to `513` (`0x0201`). Phase 1 will set `function_name` from `PRETTY_HOSTNAME` at boot, set `c_terminal_type=769` (`0x0301` Speaker), and resolve the ALSA card dynamically by driver (`UAC2_Gadget`) in `audio-manager`.
3. **Unopened-Stream & Cable Unplug/Replug Behavior:**
   - Streaming at 192 kHz from Windows 11 while `hw:UAC2Gadget,0` was closed produced **zero** `u_audio` overrun messages in `dmesg`.
   - Unplugging the USB-C cable mid-playback stopped audio cleanly and drove `CamillaDSP` (`stop_on_inactive: true`) into `Inactive (waiting for configuration)`. Replugging re-enumerated at High-Speed (`configured`, `Capture Rate = 192000`), confirming Phase 2's `uac2_watch` is needed to re-push `SetConfigJson` on replug.
4. **192 kHz End-to-End Sign-Off:** Routed `CamillaDSP 5.0.0-beta.3` to `hw:UAC2Gadget,0` (`192000 Hz`, `chunksize: 4096`):
   - `Processing State: Running`, `Buffer Fill: 4084/4096 (99.7%)`, `Capture Peak: [-6.7, -8.2] dBFS`, `0` clipped samples, `0` xruns.
   - `Capture Pitch 1000000` actively tracked at `1000055` (+55 ppm) with `Resampler Load: 0.00%`, `camilladsp` CPU `2.2%`, `screen-manager` `21.1%`, `audio-manager` `0.1%`.
   - `MA12070P` (`amp-info`) stayed `Unmuted`, `[OK] Normal operation (No faults detected)`, `No errors logged since boot`.
   - *(Remaining optional check for Phase 2/3 integration: macOS/Linux/iOS/Android `c_ssize=3` vs `4` check if desired, and 192 kHz sine-sweep visualizer check once `audio-manager` routes USB.)*

---

### Phase 1: Boot & Systemd ConfigFS Gadget Baseline (`baseline/`)
1. **`baseline/boot/firmware/config.txt`:** Add `[pi4]` section with `dtoverlay=dwc2,dr_mode=peripheral` followed by `[all]`.
2. **`baseline/usr/local/sbin/uac2-gadget-setup.sh`:** Idempotent script loading `libcomposite`, creating `/sys/kernel/config/usb_gadget/uac2`, reading the speaker's `PRETTY_HOSTNAME` from `/etc/machine-info` (falling back to `/etc/hostname` or `"Pi Speaker"`) for both `strings/0x409/product` and `functions/uac2.usb0/function_name` (sanitized for ALSA/USB length so Windows 11 displays the speaker's friendly name), setting `c_terminal_type=769` (`0x0301` Speaker), setting all `uac2.usb0` attributes finalized in Phase 0, and binding to the `/sys/class/udc/*` entry.
3. **`baseline/etc/systemd/system/uac2-gadget.service`:**
   - `Type=oneshot`, `RemainAfterExit=yes`
   - `After=sys-kernel-config.mount` (and `Wants=sys-kernel-config.mount`)
   - `Before=audio-manager.service camilladsp.service`
   - No `ExecStop` unbind during normal source switches (static lifetime across uptime).
4. **Live Rename Sync (`crates/hostname/src/hostname.rs`):** Extend `set_device_name` to also write the new friendly name to `/sys/kernel/config/usb_gadget/uac2/strings/0x409/product` best-effort (no-op if absent, never unbinding the UDC) with integration test coverage, so UI speaker renames take effect on the next USB cable replug without a reboot.
5. **Baseline `install.sh` / `verify.sh`:** Wire installation, `systemctl enable uac2-gadget.service`, and verification of `/sys/class/udc/` and `/proc/asound/UAC2Gadget`.

---

### Phase 2: `audio-manager` `AlsaDirect` / UAC2 Watcher (`services/audio-manager/`)
1. **Default Source Registration & Validation (`sources/registry.rs` & `config.rs`):**
   - Register canonical `"usb"` source in `SourceRegistry::default_definitions()` with an explicit non-colliding priority (`priority: 60`, above `bluetooth: 50` and `rmpd: 40` for `Priority` mode; `LastPlayWins` remains edge-driven), `display_name: "USB Audio"`, `capture: CaptureSpec::AlsaDirect { device: "hw:UAC2Gadget,0", default_rate_hz: 48_000 }` (or resolved dynamically by `UAC2_Gadget` driver name in `/proc/asound/cards` when `function_name` follows `PRETTY_HOSTNAME`), `control: ControlSpec::None`.
   - Harden `SourceRegistry::from_definitions` to reject duplicate `CaptureSpec::AlsaDirect { device }` strings (matching existing duplicate `Loopback { subdevice }` validation).
   - Add `SourceRegistry::alsa_direct_sources(&self) -> Vec<(&str, SourceId)>` helper.
   - Confirm `crossover.yml` requires no changes (capture `format` is already omitted so CamillaDSP auto-selects `S24_3LE`/`S32_LE`; `enable_rate_adjust: true`, `stop_on_inactive: true`, `stop_on_rate_change: true` are already enabled; `chunksize_for_rate` already returns `4096` for `>96 kHz`).
2. **UAC2 Watcher (`sources/uac2_watch.rs`):**
   - Implement a pure, host-testable state machine (`Uac2WatchState`) + mockable ALSA/UDC backend (tests exclusively in `services/audio-manager/tests/`).
   - **Resilient Retry Loop:** Never exit permanently if `Ctl::new("hw:UAC2Gadget")` or `/sys/class/udc/` is unavailable at startup; retry with bounded exponential backoff (`500 ms .. 5 s`) and reset state cleanly on reconnect (`AGENTS.md` §4.1 Tier 1 rule).
   - Subscribe to ALSA ctl `SNDRV_CTL_EVENT_MASK_VALUE` on `Capture Rate` of the gadget card.
   - **Bounded Stop-Debounce & Mandatory CamillaDSP Re-Arm:**
     - Keep stop-debounce tight (`100–150 ms`) on `>0 → 0` transitions so OS alternate-setting rate switches (`44.1 → 192 kHz`) do not thrash `SourceArbiter` or mute the amp, while still letting a human pause/play (`>150 ms`) generate a fresh `false → true` `LastPlayWins` edge.
     - **Critical race prevention:** Because `CamillaDSP` (`stop_on_inactive: true`) reacts *immediately* (0 ms debounce) to `Capture Rate == 0` and enters `ProcessingState::Inactive`, if `Capture Rate` bounces `R → 0 → R` (same rate) inside the debounce window, `uac2_watch` **must still emit** a `from_event = true` activity update on the `0 → R` recovery edge so `apply_route_request(..., force_if_inactive = true)` (`rate_watch.rs:224-230`) detects `Inactive` and re-arms `CamillaDSP` immediately rather than waiting up to 2 s for `reconcile_route_with_engine`.
   - **Defense-in-depth cable-unplug monitor:** Watch `/sys/class/udc/<udc>/state`; if UDC state leaves `configured` (e.g., `suspended` / `not attached`), bypass the stop-debounce, force `streaming = false`, and emit `SourceConnection::Disconnected`.
3. **Arbiter Connection State, Startup Seeding, & D-Bus Publication (`sources/arbiter.rs`, `sources/manager.rs`, `sources/dbus_sources.rs`):**
   - **Connection state in `SourceArbiter`:** Extend `SourceRuntime` with `connection: SourceConnection` (`AlwaysAvailable` for loopback sources → `"idle"` when `!streaming`; `Disconnected` → `"disconnected"` and `Connected` → `"connected"` when `!streaming` for USB). Include `state` transitions in `snapshot_digest` so `Disconnected ↔ Connected` cable events emit D-Bus `PropertiesChanged` even while `!streaming`.
   - **Passive displaced-source semantics (`ControlSpec::None`):** Because `audio-manager` cannot pause a USB host, displacing `"usb"` detaches `CamillaDSP` while `rt["usb"].streaming` remains `true` as long as the host keeps streaming; if the displacing source (`rmpd` / `bluetooth`) stops while unpinned, `pick_next_streaming` naturally falls back to `"usb"` (cover explicitly with integration tests).
   - **Unified watcher channel & startup seeding (`manager.rs`):** Generalize `SourceManager::run`'s watcher channel from loopback-only `(u32, LoopbackState, bool)` to `(SourceId, SourceWatchEvent, bool)` and set `expected_watchers = loopback_subdevices().len() + alsa_direct_sources().len()` so startup `arbiter.seed(...)` deterministically includes USB streams already active at boot/restart.
   - Reuse the existing `org.speaker.AudioSources1` `Sources` tuple `(id, display_name, state, priority, sample_rate_hz, is_active)` without breaking its signature:
     - `state`: `"disconnected"` | `"connected"` | `"streaming"` (existing loopback sources continue emitting `"idle"` | `"streaming"`).
     - `sample_rate_hz`: live `Capture Rate` (`0` when idle/disconnected).
   - **Contract caveat (`bit_depth` / `channels`):** Because the existing tuple omits `bit_depth` and `channels`, `screen-manager` uses the gadget's static boot-time format (e.g., `24-bit • Stereo` for `c_ssize=3, c_chmask=3`). This stays accurate as long as `c_ssize` and `c_chmask` remain fixed at boot; if multiple bit depths are ever exposed dynamically, add an additive read-only property on `org.speaker.AudioSources1` rather than mutating the `Sources` tuple signature.

---

### Phase 3: `screen-manager` Now Playing UI & Cover Art (`services/screen-manager/`)
1. **Source Model (`ui/now_playing.rs`):**
   - Add `SOURCE_ID_USB: &str = "usb"` and `MediaSourceKind::UsbAudio` (display name `"USB Audio"`).
   - Provide `TransportCapabilities::usb_audio()` with all flags `false`.
   - Build `NowPlayingSnapshot::from_usb_audio(state, sample_rate_hz, bit_depth)`:
     - **Critical timeline sentinel:** Always set `position_ms: UNKNOWN_TIMELINE_MS` and `duration_ms: UNKNOWN_TIMELINE_MS` (`u32::MAX`) — *never* `0`, which `now_playing.slint` treats as `position_known == true` and renders as a stuck `0:00` shimmer seek bar!
     - `source_label`: `""` (empty, preventing a dead interactive center label in `TopStatusBar`).
     - Map the 3 states:
       - `Disconnected` → `title: "Connect USB-C Audio Source"`, `is_playing: false`, `stream_info: None`
       - `ConnectedIdle` → `title: "USB Audio Connected — Ready"`, `is_playing: false`, `stream_info: None`
       - `Streaming` → `title: "USB Audio Active"`, `is_playing: true`, `stream_info: Some(StreamMetadata { codec: "USB PCM", sample_rate, bit_depth, format: "{rate} • {bit_depth} • Stereo", .. })`
2. **Icons, Slint Views, & Theme Fallback (`assets/icons/`, `ui/shell.rs`, `ui/sources_worker.rs`, `ui/*.slint`):**
   - Add USB-C / DAC SVG asset(s) in `assets/icons/` for the top-bar source pill and `360×360` Now Playing placeholder card.
   - Update all four non-Bluetooth Slint branches:
     1. **`ui/source_switcher.slint:71-73`:** Handle `"disconnected"` → `"Disconnected"` and `"connected"` → `"Connected"` alongside `"streaming"` and `"idle"`.
     2. **`ui/status_bar.slint:105-120` & `298-318`:** Branch `active_source_id == "usb"` to render the USB icon (instead of hardcoded `music-note.svg`) and hide/disable the center `name_box` `StateLayerArea` when `track_or_device == ""` (or `active_source_id == "usb"`) so tapping empty center space produces no dead touch ripple.
     3. **`ui/now_playing.slint:384-394`:** Branch `active_source_id == "usb"` to the USB placeholder graphic (instead of falling through to Bluetooth's `cover-placeholder.svg`).
     4. **`ui/now_playing.slint:726-772`:** Hide the 3-button transport row when `!root.can_play_pause && !root.can_previous && !root.can_next` so passive DAC inputs do not display three permanently dead transport buttons.
   - In `shell.rs`, when switching to `MediaSourceKind::UsbAudio`: clear `cover_image` (`slint::Image::default()`), set `has_cover_art = false`, set `cover_seed = None` (reverting to default Material 3 theme), and update `NowPlayingSnapshot` + `StreamMetadata` live from `org.speaker.AudioSources1` refreshes in `sources_worker.rs`.
   - Clear `stream_info` immediately when transitioning out of `Streaming` so stale sample-rate badges never linger.

---

### Phase 4: Bidirectional UAC2 Volume, Mute & HID Consumer Control (**Implemented**)
1. Enabled `c_volume_present=1`, `c_mute_present=1` in `uac2-gadget-setup.sh` with `c_volume_min=-15360`, `c_volume_max=0`, `c_volume_res=128` (`-60..0 dB` in `0.5 dB` steps), exposing `PCM Capture Volume` (`0..120`) and `PCM Capture Switch` (`on`/`off`) on `hw:UAC2Gadget`.
2. Added `AmpController::subscribe_muted()` (`services/audio-manager/src/amp_controller.rs`) and `ActiveSource == "usb"`-gated `uac2_volume_sync.rs` (`services/audio-manager/src/sources/uac2_volume_sync.rs`) subscribing to `PCM Capture Volume` / `PCM Capture Switch` ALSA ctl events and writing local `AmpController` changes back with echo suppression (`tokio::time::Instant` settle window).
   - *Host OS note:* Windows and macOS honor UAC2 Feature Unit `ep_int_desc` notifications; stock Android USB Audio HAL writes `SET_CUR` on phone volume changes (Android → Pi sync works) but ignores DAC `ep_int_desc` volume notifications in its UI slider.
3. Added Consumer-Control-only `hid.usb0` (`/dev/hidg0`, Play/Pause `0xCD`, Next `0xB5`, Previous `0xB6`) in `uac2-gadget-setup.sh` and wired `UsbHidKey` dispatch + `"UAC2 • <rate> • 24-bit • Stereo"` subtitle + `"UAC2"` top-bar badge / `"Protocol": "USB Audio 2.0 (Async)"` Codec HUD in `services/screen-manager/`.

---

## 4. Verification & Quality Gates

Before opening a PR for implementation phases:
1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo llvm-cov --workspace --target x86_64-unknown-linux-gnu --fail-under-lines 85 --fail-under-functions 85`
4. `cargo build --target aarch64-unknown-linux-gnu --release --bins`
5. Live Pi 4 verification across `44.1, 48, 88.2, 96, 176.4, 192 kHz`, source handover (`bluetooth ↔ rmpd ↔ usb`), cable unplug/replug, and zero MA12070P `/ERROR` faults.

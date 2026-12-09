# Appliance Boot & Splash Screen Implementation Plan

**Worktree:** `/root/pi-bluetooth-speaker-appliance-boot`  
**Branch:** `feat/appliance-boot-splash` (from `origin/main` @ `5166770`)  
**Target Hardware:** Raspberry Pi 4 (Debian 13 Trixie / DietPi `aarch64`, `vc4-kms-v3d,nohdmi` + `vc4-kms-dsi-7inch`, `800×480` DSI panel)

---

## 1. Silence Kernel, Systemd, and TTY Console Output
All changes in `baseline/`:

1. **Firmware splash (`baseline/boot/firmware/config.txt`)**
   - Add `disable_splash=1` to suppress the Raspberry Pi rainbow GPU splash.
2. **Kernel command line (idempotent single-line update in `baseline/install.sh`)**
   - Preserve the per-SD-card `root=PARTUUID=...` in `/boot/firmware/cmdline.txt` and keep the file strictly single-line and idempotent across re-runs:
     - Replace `console=tty1` with `console=tty3`.
     - Ensure `quiet loglevel=0 logo.nologo vt.global_cursor_default=0 consoleblank=0 fbcon=map:9 video=DSI-1:800x480-32@60 systemd.show_status=false rd.systemd.show_status=false` are present without duplicating existing tokens (`fbcon=map:9` detaches `fbcon` from `/dev/fb0` so kernel/systemd console text never overwrites the framebuffer; `video=DSI-1:800x480-32@60` runs `vc4drmfb` at 32 bpp `Xrgb8888` to avoid `#0B0B0B` → `#080808` RGB565 quantization shift at Slint handoff).
3. **Systemd status & TTY1 login suppression**
   - Add `baseline/etc/systemd/system.conf.d/quiet-appliance.conf` with `ShowStatus=no` so systemd never prints `[ OK ]` / `Starting ...` lines to the display.
   - Mask `getty@tty1.service` in `baseline/install.sh` (`systemctl mask getty@tty1.service`) so neither the Debian login prompt nor DietPi's `tty1` banner appears on the DSI screen (`tty2`/`tty3` and SSH remain available for recovery).
   - Keep `screen-manager.service` `StandardOutput=journal` and `StandardError=journal`.

---

## 2. Early Static Framebuffer Splash (`boot-splash` binary) & Early Module Preload
1. **Early display module preload (`baseline/etc/modules-load.d/display.conf`):**
   - Preloads `i2c_bcm2835`, `i2c_mux_pinctrl`, `rpi_panel_attiny_regulator`, `tc358762`, `panel_simple`, `vc4`, `v3d`, and `edt_ft5x06` via `systemd-modules-load.service` (~3.7s) instead of waiting for `udev` coldplug (~4.9s), shaving ~1.2s off `vc4drmfb` initialization.
2. **Pure-Rust `boot-splash` binary (`tools/boot-splash`, deployed via `scripts/deploy_binaries.sh`):**
   - Embeds the `320×320` raw RGB888 emblem (`assets/splash/splash_emblem.rgb`) derived from `assets/splash/boot-splash.jpg` (`#0B0B0B` edge).
   - Queries `FBIOGET_VSCREENINFO` and `FBIOGET_FSCREENINFO` on `/dev/fb0` (supporting 16 bpp RGB565 and 32 bpp XRGB8888), fills `#0B0B0B`, blits the centered emblem at `(x=240, y=43)`, and forces CRTC modeset/flush via `FBIOPUT_VSCREENINFO` (`FB_ACTIVATE_FORCE`), `FBIOBLANK(FB_BLANK_UNBLANK)`, and `FBIOPAN_DISPLAY`.
   - Draws immediately onto `simplefb` (`800×480×32`, right at early `sysinit` ~3.57s before `local-fs.target`), then watches `/sys/class/graphics/fb0/name` and repaints once `vc4drmfb` takes over `/dev/fb0` (`4.14s`–`4.66s`). (Note: the ~0.5–1s blink during `simplefb` → `vc4drmfb` handover is the kernel DSI bridge/panel regulator reset.)
3. **Early systemd service (`baseline/etc/systemd/system/boot-splash.service`):**
   - `DefaultDependencies=no`, `Type=simple`, `RemainAfterExit=yes`, `WantedBy=sysinit.target` (no `After=local-fs.target`)

---

## 3. Start `screen-manager` First in Boot Order
In `baseline/etc/systemd/system/screen-manager.service`:

1. **Remove late-boot blockers:**
   - Remove `network.target`, `sound.target`, `camilladsp.service`, and `bt-manager.service` from `After=` and `Wants=`.
   - Order only on local early-boot prerequisites (decoupled from `sysinit.target` / `basic.target`):
     - `DefaultDependencies=no`
     - `After=systemd-remount-fs.service systemd-modules-load.service systemd-udevd.service`
     - `Wants=boot-splash.service`
     - `Conflicts=shutdown.target` / `Before=shutdown.target`
   - Running `boot-splash.service` (`WantedBy=sysinit.target`) and `screen-manager.service` (`After=systemd-remount-fs.service systemd-modules-load.service systemd-udevd.service`) overlaps `screen-manager` Mesa/Skia initialization with `local-fs.target` and D-Bus startup.
   - Do **not** hardcode `/dev/dri/card0` (on Pi 4, `card0` is `v3d` and `card1` is `vc4`).
   - Keep `WantedBy=multi-user.target` so `screen-manager` launches in parallel with `dbus`, `network`, `camilladsp`, `audio-manager`, `bluetooth`, `bluealsa`, `bt-manager`, `mpd`, and `upmpdcli`.

---

## 4. Display Real-Time Boot Progress & Service Messages in `screen-manager`
In `services/screen-manager/`:

1. **Progress bar & live status UI (`ui/splash.slint`, `ui/appwindow.slint`):**
   - Add `in property <float> progress: 0.0;` (`0.0..=1.0`) to `SplashContent` (and wire `boot_progress` on `MainWindow` and `progress` on `SplashScreen`).
   - Render the matching `320×320` emblem (`assets/splash/splash_emblem.png`) on `#0B0B0B` and a Material-styled horizontal progress bar (rounded track in `MaterialPalette.surface_container_highest`, smooth animated fill in `MaterialPalette.primary`) alongside step/status context (e.g., `"[3/6] Waiting for CamillaDSP …"` → `"[4/6] CamillaDSP: ready"`), holding `"All systems ready"` at `1.0` for `250 ms` before hiding `boot_splash_visible`.
2. **Concurrent service-readiness tracking in `BootProbe` (`src/ui/boot.rs`, `src/daemon.rs`):**
   - Change `ProbeFn` from `FnOnce` to `FnMut` so checks can be retried cleanly (and update existing tests in `tests/boot_probe_integration.rs` and `tests/daemon_integration.rs`).
   - Gate the splash **only** on local, offline-capable subsystems so offline boots never stall for 30s on `NetworkManager-wait-online.service` (5.4s) / `mpd.service` (14.6s):
     - `Display`, `I2S Amplifier`, `CamillaDSP`, `Audio Manager` (`org.speaker.AudioManager`), `Bluetooth Stack`, `Sensors & Bus`.
   - Run pending checks concurrently (per-check worker threads reporting over a shared `mpsc::Sender` with a shared `Arc<AtomicBool>` cancellation flag) on a ~250 ms poll cadence within `MAX_SPLASH_WAIT` so a slow D-Bus or TCP timeout never blocks progress updates for faster checks.
   - Update `probe_display()` (currently hardcoded `"Freenove 4.3\" DSI 800x480 (Active)"`) to reflect the active Pi 4 DSI display.
3. **Early-start tolerance in `Session::start` (`src/ui/runtime.rs`):**
   - `amp_volume`, `bt_bootstrap`, and `network-dbus-worker` already implement bounded retry loops for unavailable D-Bus services.
   - Audit `run_live_audio_sources` (`sources_worker.rs`), `mpd_worker`, `playlist_worker`, and the `dsp` visualizer to ensure all workers tolerate and retry cleanly when target services aren't listening yet at `t=0`.

---

## 5. Verification & Baseline Checks
1. **Baseline checks (`baseline/verify.sh`):**
   - Add checks for `getty@tty1.service` masked, `boot-splash.service` enabled, and required quiet flags in `/boot/firmware/cmdline.txt`.
2. **Host tests & coverage (in `/root/pi-bluetooth-speaker-appliance-boot`):**
   - Add hermetic integration tests for `boot-splash` (RGB565 + XRGB8888 framebuffer rendering) and `BootProbe` (concurrent polling, retry-until-ready, timeout, and cancellation).
   - Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo llvm-cov --workspace --target x86_64-unknown-linux-gnu --fail-under-lines 85 --fail-under-functions 85`, and `cargo build --target aarch64-unknown-linux-gnu --release --bins`.
3. **Hardware verification on Pi 4 (`192.168.2.179`) — Verified (Cold Boot):**
   - `boot-splash` (`PID 122`) renders `simplefb` at `3.52s` monotonic (`8 ms`) and repaints `32 bpp` `Xrgb8888` `vc4drmfb` (`video=DSI-1:800x480-32@60`, stride `3200`) at `4.58s` (`put=0, blank=0, pan=0`).
   - `screen-manager` (`DefaultDependencies=no`) starts at `@2.09s` userspace (`4.79s` monotonic — ahead of `dbus` `6.45s`, `audio-manager` `6.49s`, `camilladsp` `6.50s`), completes all 6 concurrent `BootProbe` checks in `1620 ms` (`Sensors & Bus` at `865 ms`, hidden in parallel behind `CamillaDSP`), and opens `MainWindow` at `~8.8s` monotonic (`~14–15s` wall-clock including `~5–6s` EEPROM/firmware pre-kernel boot; full `graphical.target` at `15.08s` monotonic).
   - `baseline/verify.sh`: **46 Passed, 0 Failed**.

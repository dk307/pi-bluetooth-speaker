# Architecture Documentation & Technical Specifications

This directory contains the system audit reports, architectural specifications, and implementation records for the **Raspberry Pi 4 Audio Bluetooth & DSP Appliance**.

---

## Documents

| Document | Format | Description |
| :--- | :--- | :--- |
| [rpi_audio_bluetooth_report.md](rpi_audio_bluetooth_report.md) | Markdown | Comprehensive hardware, audio pipeline, and system audit report for the Raspberry Pi 4 running Debian 13 (Trixie) / DietPi (`hifiberry-dac`, AVRCP volume sync, BlueZ/BlueALSA, CamillaDSP, MPD, UPnP, and DRM/KMS Skia OpenGL). |
| [volume_sync_plan.md](volume_sync_plan.md) | Markdown | Volume-sync architecture — **implemented**: phone AVRCP → bluez-alsa native volume → `bt-manager` `sync_volume` → `audio-manager` D-Bus `SetLevel` → Merus amp, with BlueZ `[AVRCP] VolumeCategory = false` in `baseline/etc/bluetooth/main.conf`. |
| [single_active_bt_source.md](single_active_bt_source.md) | Markdown | Single active Bluetooth audio source architecture — `bluealsa-aplay --single-audio` audio-path gate + `bt-manager` `org.speaker.Bluetooth` (`ActiveDevice`) arbiter, real `avrcp/player0` AVRCP pause, and active-device scoping across `volume_sync`, `cover_provider`, and `screen-manager`. |
| [amp_event_driven_hifiberry_plan.md](amp_event_driven_hifiberry_plan.md) | Markdown | **Implemented:** Event-driven `hifiberry-dac` (`sndrpihifiberry`) + I2C Merus MA12070P control (`services/audio-manager`: `org.speaker.AudioManager1`, `rate_watch` and `dsp_watch` PLL-gated unmute). |
| [amp_defaults_parity_audit.md](amp_defaults_parity_audit.md) | Markdown | Audit of Merus MA12070P default register parity between upstream `ma120x0p.c` and `crates/hardware/src/amp.rs`. |
| [audio_sources_plan.md](audio_sources_plan.md) | Markdown | **Implemented:** Multi-source audio routing and handover in `audio-manager` (`services/audio-manager/src/sources/`), `snd-aloop` subdevice switching, and bidirectional MPD volume sync (`mpd_volume_sync.rs`). |
| [usb_otg_uac2_plan.md](usb_otg_uac2_plan.md) | Markdown | **Implemented:** Raspberry Pi 4 USB OTG (UAC2) audio source up to 192 kHz (`dwc2` peripheral mode, ConfigFS `usb_f_uac2` with `c_volume_present=0`, `CaptureSpec::AlsaDirect` on `hw:UAC2Gadget,0`, `uac2_watch`, Consumer-Control `hid.usb0`, and `screen-manager` `MediaSourceKind::UsbAudio` UI). |
| [camilladsp_5_upgrade.md](camilladsp_5_upgrade.md) | Markdown | **Implemented:** CamillaDSP `5.0.0-beta.2` upgrade, `camilladsp-schema` adoption, vanilla passthrough, dynamic sample-rate switching (`rate_watch` + `snd-aloop pcm_notify=1`), and `SubscribeState` push `dsp_watch`. |
| [camilladsp_upgrade_plan.md](camilladsp_upgrade_plan.md) | Markdown | Reusable CamillaDSP upgrade playbook (surface, changelog reading, procedure, audit template) plus the full `5.0.0-beta.3` per-change audit: schema `deny_unknown_fields` migration, wire-format guard test, and rate-adjust default change. |
| [private_bluealsa_plan.md](private_bluealsa_plan.md) | Markdown | **Implemented:** Private Cortex-A72-tuned BlueALSA v5.0.0 stack cross-compiled via Podman under `/usr/local` (`scripts/build_bluealsa_pi.sh`). |
| [mpd_plan.md](mpd_plan.md) | Markdown | **Implemented:** Cortex-A72 cross-compiled `MPD v0.25` streaming/radio daemon (`/usr/local/bin/mpd`), Trixie sysroot pins, `baseline/etc/mpd.conf`, and `mpd.service`. |
| [mpd_stream_metadata_plan.md](mpd_stream_metadata_plan.md) | Markdown | **Implemented:** Reconciles Bluetooth & MPD metadata (`NowPlayingSnapshot`, `Tag::Name`, ICY `"Artist - Title"` splitting, probed stream codec) and MPD stream cover-art waterfall (`speaker-mpd` + `speaker-cover-art`). |
| [mpd_playlist_browser_plan.md](mpd_playlist_browser_plan.md) | Markdown | **Implemented:** Two-level MPD playlist browser (`playlists → stations`) on Now Playing with station name resolution and cached station logos. |
| [upmpdcli_plan.md](upmpdcli_plan.md) | Markdown | **Implemented:** UPnP/DLNA Media Renderer (`upmpdcli v1.10.1`) cross-build (`scripts/build_upmpdcli_pi.sh`), `baseline/etc/upmpdcli.conf`, and hardened `upmpdcli.service` feeding MPD. |
| [cover_art_architecture.md](cover_art_architecture.md) | Markdown | **Implemented:** Unified `crates/cover-art` (`speaker-cover-art`) provider waterfall, perceptual verification, caching, boundary with `speaker-mpd`, and Cover Art Settings UI. |
| [ui_architecture_plan_rust.md](ui_architecture_plan_rust.md) | Markdown | **Primary Architecture:** Native Rust 2024 & Slint UI touch console on Raspberry Pi 4 (DRM/KMS + Skia OpenGL, Tokio, CamillaDSP WebSocket, BlueZ D-Bus, `speaker-title-breaker`, `ExpressiveListRow`, and Material 1.1.0 patches). |
| [appliance_boot_splash_plan.md](appliance_boot_splash_plan.md) | Markdown | **Implemented:** Silent appliance boot (`quiet` cmdline, `fbcon=map:9`, `video=DSI-1:800x480-32@60`, `getty@tty1` masked, `ShowStatus=no`), early `/dev/fb0` static `boot-splash` (`320×320` emblem on `#0B0B0B`), early `screen-manager` startup (`DefaultDependencies=no`), and concurrent `BootProbe` progress bar & live service messages. |
| [skia_opengl_migration_plan.md](skia_opengl_migration_plan.md) | Markdown | **Implemented:** `renderer-skia-opengl` (Skia Ganesh OpenGL ES on VideoCore VI `V3D 4.2`), LLVM-free `vc4,v3d` Mesa build, GPU FBO layer caching, and cover-art cache sizing (`TARGET_COVER_SIZE = 360`). |
| [m3_auto_theming_plan.md](m3_auto_theming_plan.md) | Markdown | **Implemented:** Material 3 dynamic cover-art auto-theming (`mcu-material-color` palette extraction driving UI and visualizer colors). |
| [visualizer_architecture_plan.md](visualizer_architecture_plan.md) | Markdown | **Implemented:** Full-screen (`800×480`) 4-mode audio visualizer (`Liquid Halo`, `Nebula Ring`, `Circular Bars` with Classic/Organic Petals via single-pass `800×480` GLES 3.1 FBO shader + `400×240` 1D-polar CPU fallback, plus `Spectrum Bars`), adaptive AGC, organic ballistics, OKLCH palette remapping, long-press settings shortcut, and per-visualizer settings screens driven by CamillaDSP `SubscribeSpectrum`. |
| [autobrightness_plan.md](autobrightness_plan.md) | Markdown | **Implemented:** Ambient auto-brightness loop (BH1750 lux sensor → backlight policy inside `screen-manager`). |
| [bt-devices-screen-plan.md](bt-devices-screen-plan.md) | Markdown | **Implemented:** Bluetooth device management screens in `screen-manager`. |
| [networkmanager_setup.md](networkmanager_setup.md) | Markdown | **Implemented:** `NetworkManager` migration & stable MAC-based DHCPv4/DHCPv6 setup on DietPi, plus the on-device Network Settings UI (`services/screen-manager/src/network/`). |
| [releasing.md](releasing.md) | Markdown | Versioning, conventional commits, `release-plz` automation, and tag release workflow. |
| [baseline/README.md — APT Package Manifest](../baseline/README.md#6-apt-package-manifest) | Markdown | Maintained list of Debian 13 (Trixie) / DietPi `arm64` APT packages for Pi 4 provisioning. |

# Changelog

All notable changes to the Raspberry Pi Bluetooth Speaker appliance are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and releases use
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [2.6.0](https://github.com/dk307/pi-bluetooth-speaker/compare/v2.5.0...v2.6.0) - 2026-12-23

### Added

- *(roto-pd)* add PWR_CYCLE command and HOLDING_OFF status ([#152](https://github.com/dk307/pi-bluetooth-speaker/pull/152))
- *(boot)* silent appliance console, early boot-splash, and live BootProbe progress ([#132](https://github.com/dk307/pi-bluetooth-speaker/pull/132))
- *(amp)* add amplifier settings, listening profiles, and updated diagnostics ([#146](https://github.com/dk307/pi-bluetooth-speaker/pull/146))
- *(screen-manager)* add live device diagnostics settings screen and shared diagnostics crate ([#144](https://github.com/dk307/pi-bluetooth-speaker/pull/144))
- *(screen-manager)* Cover Art Settings, Settings hub cleanup, and cover-art cleanups ([#126](https://github.com/dk307/pi-bluetooth-speaker/pull/126))
- *(cover-art)* add speaker-cover-art crate for MPD and Bluetooth ([#125](https://github.com/dk307/pi-bluetooth-speaker/pull/125))
- *(roto-pd)* add UART4 protocol crate, CLI, PWR_STATUS, and GPIO pinout docs ([#151](https://github.com/dk307/pi-bluetooth-speaker/pull/151))
- *(usb-otg)* add 192 kHz UAC2 audio source, HID media keys, and UI ([#141](https://github.com/dk307/pi-bluetooth-speaker/pull/141))
- *(screen-manager)* add General Setup screen and speaker-hostname D-Bus sync ([#130](https://github.com/dk307/pi-bluetooth-speaker/pull/130))

### Other

- *(quality)* eliminate CRAP > 30 hotspots and expand test coverage ([#149](https://github.com/dk307/pi-bluetooth-speaker/pull/149))
- cover CRAP >30 offenders (30 → 5 entries) ([#139](https://github.com/dk307/pi-bluetooth-speaker/pull/139))

## [2.5.0](https://github.com/dk307/pi-bluetooth-speaker/compare/v2.4.0...v2.5.0) - 2026-12-18

### Added

- *(screen-manager)* drive EC12 rotary RGB LED from appliance status ([#147](https://github.com/dk307/pi-bluetooth-speaker/pull/147))
- *(amp)* add amplifier settings, listening profiles, and updated diagnostics ([#146](https://github.com/dk307/pi-bluetooth-speaker/pull/146))
- *(screen-manager)* separate linear visualizers into swipeable modes ([#145](https://github.com/dk307/pi-bluetooth-speaker/pull/145))
- *(screen-manager)* add live device diagnostics settings screen and shared diagnostics crate ([#144](https://github.com/dk307/pi-bluetooth-speaker/pull/144))
- *(screen-manager)* redesign linear spectrum visualizer & settings ([#143](https://github.com/dk307/pi-bluetooth-speaker/pull/143))
- *(screen-manager)* organic multi-mode radial visualizers & per-visualizer settings ([#142](https://github.com/dk307/pi-bluetooth-speaker/pull/142))
- *(usb-otg)* add 192 kHz UAC2 audio source, HID media keys, and UI ([#141](https://github.com/dk307/pi-bluetooth-speaker/pull/141))
- *(boot)* silent appliance console, early boot-splash, and live BootProbe progress ([#132](https://github.com/dk307/pi-bluetooth-speaker/pull/132))
- *(screen-manager)* add General Setup screen and speaker-hostname D-Bus sync ([#130](https://github.com/dk307/pi-bluetooth-speaker/pull/130))
- *(pi4)* migrate baseline, cross-builds, and GLES 3.1 Radial FFT to Raspberry Pi 4 ([#128](https://github.com/dk307/pi-bluetooth-speaker/pull/128))
- *(screen-manager)* Cover Art Settings, Settings hub cleanup, and cover-art cleanups ([#126](https://github.com/dk307/pi-bluetooth-speaker/pull/126))
- *(cover-art)* add speaker-cover-art crate for MPD and Bluetooth ([#125](https://github.com/dk307/pi-bluetooth-speaker/pull/125))
- *(ui)* per-row source actions + player title routing by active source ([#120](https://github.com/dk307/pi-bluetooth-speaker/pull/120))

### Fixed

- *(ui,boot)* playlist overlay click-through, BT cover placeholder, and CamillaDSP boot check ([#148](https://github.com/dk307/pi-bluetooth-speaker/pull/148))
- *(screen-manager)* center playlist empty and loading states ([#136](https://github.com/dk307/pi-bluetooth-speaker/pull/136))
- *(ci)* anchor checkpoint countdown tick and add speaker-cover-art to release-plz ([#127](https://github.com/dk307/pi-bluetooth-speaker/pull/127))

### Other

- *(quality)* eliminate CRAP > 30 hotspots and expand test coverage ([#149](https://github.com/dk307/pi-bluetooth-speaker/pull/149))
- cover CRAP >30 offenders (30 → 5 entries) ([#139](https://github.com/dk307/pi-bluetooth-speaker/pull/139))
- *(agents)* update agent instructions for Raspberry Pi 4 (BCM2711/Cortex-A72) ([#137](https://github.com/dk307/pi-bluetooth-speaker/pull/137))
- Unify list rows onto shared M3 ExpressiveListRow component ([#124](https://github.com/dk307/pi-bluetooth-speaker/pull/124))
- Add Network settings screens (NetworkManager, Wi-Fi/Ethernet, virtual keyboard) ([#119](https://github.com/dk307/pi-bluetooth-speaker/pull/119))
- MPD playlist browsing: two-level playlist browser on Now Playing ([#117](https://github.com/dk307/pi-bluetooth-speaker/pull/117))
- *(audio-manager)* synchronize reconcile timer test before pausing … ([#122](https://github.com/dk307/pi-bluetooth-speaker/pull/122))
- *(dsp)* upgrade to CamillaDSP 5.0.0-beta.3 and add upgrade playbook ([#134](https://github.com/dk307/pi-bluetooth-speaker/pull/134))

### Changed

- *(dsp)* upgrade to CamillaDSP 5.0.0-beta.3 (schema `deny_unknown_fields` command migration, wire-format guard test, rate-adjust 2 s default) and add the reusable upgrade playbook

### Other

- add `docs/camilladsp_upgrade_plan.md` upgrade playbook with the full beta.3 per-change audit

## [2.4.0](https://github.com/dk307/pi-bluetooth-speaker/compare/v2.3.0...v2.4.0) - 2026-11-27

### Added

- *(screen-manager)* Material 3 dynamic cover-art auto-theming ([#106](https://github.com/dk307/pi-bluetooth-speaker/pull/106))
- *(bt-manager)* negotiate higher-resolution cover art via BIP descriptors ([#57](https://github.com/dk307/pi-bluetooth-speaker/pull/57))
- *(screen-manager)* theme-driven visualizer colors and radial FFT polish ([#105](https://github.com/dk307/pi-bluetooth-speaker/pull/105))
- *(screen-manager)* use theme-colored vector placeholder for missing cover ([#104](https://github.com/dk307/pi-bluetooth-speaker/pull/104))
- *(visualizer)* add radial FFT, 24-band ERB spectrum, and visualizer settings ([#100](https://github.com/dk307/pi-bluetooth-speaker/pull/100))
- *(screen-manager)* migrate Slint to Skia OpenGL and optimize Pi 3 rendering ([#96](https://github.com/dk307/pi-bluetooth-speaker/pull/96))

### Fixed

- *(amp)* use atomic I2C_RDWR reads and confirm critical faults before reset ([#101](https://github.com/dk307/pi-bluetooth-speaker/pull/101))

### Other

- update README and documentation indexes to match current architecture ([#109](https://github.com/dk307/pi-bluetooth-speaker/pull/109))
- *(screen-manager)* reduce memory usage by ~48% via Slint feature trimming and vc4-only Mesa ([#108](https://github.com/dk307/pi-bluetooth-speaker/pull/108))
- *(bluetooth)* eliminate dbus-daemon CPU storm on Pi 3 ([#99](https://github.com/dk307/pi-bluetooth-speaker/pull/99))

## [2.3.0](https://github.com/dk307/pi-bluetooth-speaker/compare/v2.2.0...v2.3.0) - 2026-11-21

### Added

- *(brightness)* ambient auto-brightness and HUD in screen-manager ([#91](https://github.com/dk307/pi-bluetooth-speaker/pull/91))
- *(dsp)* upgrade to CamillaDSP 5.0.0-beta.2, dynamic sample-rate switching, and SubscribeState ([#95](https://github.com/dk307/pi-bluetooth-speaker/pull/95))

### Fixed

- *(screen-manager)* restore Material 3 button press feedback on now-playing ([#94](https://github.com/dk307/pi-bluetooth-speaker/pull/94))
- *(now-playing)* handle unknown track timeline instead of rendering 1193 ([#92](https://github.com/dk307/pi-bluetooth-speaker/pull/92))

## [2.2.0](https://github.com/dk307/pi-bluetooth-speaker/compare/v2.1.0...v2.2.0) - 2026-11-20

### Added

- *(screen-manager)* generic Basic/Advanced settings catalog and Advanced sub-screen ([#86](https://github.com/dk307/pi-bluetooth-speaker/pull/86))
- *(overlay)* blurred backdrop with focus for overlays ([#70](https://github.com/dk307/pi-bluetooth-speaker/pull/70))
- *(bt-manager)* enforce single active Bluetooth audio source ([#83](https://github.com/dk307/pi-bluetooth-speaker/pull/83))
- *(screen-manager)* Material 3 touch scaling, unclamped primitives, and Screen Settings integration ([#82](https://github.com/dk307/pi-bluetooth-speaker/pull/82))
- *(screen-manager)* Screen Settings view with live JSON persistence ([#80](https://github.com/dk307/pi-bluetooth-speaker/pull/80))

### Fixed

- *(screen-manager)* show volume HUD for all changes ([#75](https://github.com/dk307/pi-bluetooth-speaker/pull/75))
- *(bt-manager)* refresh AVRCP track attributes after BIP session connects ([#89](https://github.com/dk307/pi-bluetooth-speaker/pull/89))
- *(bt-manager)* resolve AVRCP 0x110C L2CAP PSM via live SDP and disable hfp plugin ([#87](https://github.com/dk307/pi-bluetooth-speaker/pull/87))
- *(bt-manager)* retry active-source seed snapshot with backoff ([#84](https://github.com/dk307/pi-bluetooth-speaker/pull/84))

### Other

- *(screen-manager)* optimize FemtoVG rendering, marquee SharedPixelBuffer, and transport alignment ([#90](https://github.com/dk307/pi-bluetooth-speaker/pull/90))
- *(now_playing)* drop leading zero on position/duration under 10 min ([#88](https://github.com/dk307/pi-bluetooth-speaker/pull/88))
- Material 3 Bluetooth devices screen (combined stack, ported to KMS mainline) ([#73](https://github.com/dk307/pi-bluetooth-speaker/pull/73))
- *(now_playing)* use Inter Tabular font for track position and duration ([#85](https://github.com/dk307/pi-bluetooth-speaker/pull/85))
- *(screen-manager)* domain newtypes at the AppShell settings boundary ([#81](https://github.com/dk307/pi-bluetooth-speaker/pull/81))

## [2.1.0](https://github.com/dk307/pi-bluetooth-speaker/releases/tag/v2.1.0) - 2026-11-16

### Added

- *(bt-info)* report phone AVRCP absolute volume alongside hardware volume ([#56](https://github.com/dk307/pi-bluetooth-speaker/pull/56))
- *(audio)* implement audio-manager hardware volume/mute owner (Phase 1) ([#53](https://github.com/dk307/pi-bluetooth-speaker/pull/53))
- hybrid Material 1.1.0 adoption + MaterialPalette theme migration (P0–P5) ([#50](https://github.com/dk307/pi-bluetooth-speaker/pull/50))
- *(screen-manager)* implement Bluetooth connection details screen ([#46](https://github.com/dk307/pi-bluetooth-speaker/pull/46))
- *(screen-manager)* implement UI volume HUD screen and rotary encoder volume control ([#44](https://github.com/dk307/pi-bluetooth-speaker/pull/44))
- *(screen-manager)* touch input, read-only seek bar, and evdev DI ([#41](https://github.com/dk307/pi-bluetooth-speaker/pull/41))
- *(screen-manager)* evdev touch input, interactive viewport controls & read-only progress bar ([#40](https://github.com/dk307/pi-bluetooth-speaker/pull/40))

### Fixed

- move Bluetooth connect off the render thread; prune dead code (#69 follow-up) ([#72](https://github.com/dk307/pi-bluetooth-speaker/pull/72))
- *(screen-manager)* fixed-size top bar codec badge and volume readout ([#45](https://github.com/dk307/pi-bluetooth-speaker/pull/45))

### Other

- *(volume_hud)* fix percentage readout position and reduce font size ([#71](https://github.com/dk307/pi-bluetooth-speaker/pull/71))
- migrate to Slint backend-linuxkms + FemtoVG, live-text marquee  ([#69](https://github.com/dk307/pi-bluetooth-speaker/pull/69))
- fix Now Playing top bar codec badge, codec overlay and device name overlap ([#62](https://github.com/dk307/pi-bluetooth-speaker/pull/62))
- remove 2s marquee pause for continuous seamless scrolling ([#60](https://github.com/dk307/pi-bluetooth-speaker/pull/60))
- Strong typed amp enums + speaker-to-phone volume sync ([#58](https://github.com/dk307/pi-bluetooth-speaker/pull/58))
- fix marquee zero-height geometry crash ([#59](https://github.com/dk307/pi-bluetooth-speaker/pull/59))
- fix marquee zero-height geometry crash
- standardize Material 3 app bars across all screens and overlays ([#54](https://github.com/dk307/pi-bluetooth-speaker/pull/54))
- Event-driven MA12070P amp supervisor: hifiberry-dac migration + DSP stream-lifecycle watcher ([#55](https://github.com/dk307/pi-bluetooth-speaker/pull/55))
- *(build)* optimize compile times, decouple test suites to tests/, and audit agent guidelines ([#47](https://github.com/dk307/pi-bluetooth-speaker/pull/47))
- wip ([#48](https://github.com/dk307/pi-bluetooth-speaker/pull/48))
- restructure workspace into multi-crate services, crates, and tools ([#38](https://github.com/dk307/pi-bluetooth-speaker/pull/38))

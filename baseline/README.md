# Raspberry Pi Audio Bluetooth Server & DSP Sink — Baseline State Package

This repository folder (`baseline/`) contains a complete, verified snapshot of all configuration files, services, scripts, and provisioning logic required to reproduce the audio Bluetooth receiver and DSP crossover server from scratch on a clean install of **Debian 13 (Trixie) / DietPi (aarch64)**.

---

## 1. Directory Structure

```text
baseline/
├── README.md                      # Comprehensive baseline documentation & guide
├── install.sh                     # Automated end-to-end clean installation & provisioning script
├── verify.sh                      # Automated 40-point audit & validation test suite
├── boot/
│   ├── dietpi.txt                 # DietPi first-boot preconfig (unattended install; copy to boot partition root)
│   ├── dietpi-wifi.txt            # DietPi Wi-Fi credentials preconfig (SSID/PSK for first boot)
│   └── firmware/
│       └── config.txt             # Boot firmware configuration (/boot/firmware/config.txt)
├── etc/
│   ├── asound.conf                # Direct ALSA Loopback pass-through (plug -> hw:Loopback,0,0, any rate)
│   ├── alsa/
│   │   └── 20-bluealsa.conf       # BlueALSA ALSA plugin configuration
│   ├── bluetooth/
│   │   └── main.conf              # BlueZ audio loudspeaker class & auto-enable settings
│   ├── camilladsp/
│   │   └── crossover.yml          # CamillaDSP 5.0 config (vanilla passthrough, dynamic rate/inactive stop)
│   ├── modprobe.d/
│   │   └── snd-aloop.conf         # snd-aloop module options (pcm_notify=1 for rate/active events)
│   ├── modules-load.d/
│   │   ├── snd-aloop.conf         # Autoload ALSA virtual loopback driver
│   │   └── i2c-dev.conf           # Autoload I2C device nodes
│   ├── dbus-1/system.d/
│   │   ├── org.speaker.AudioManager.conf # D-Bus policy for audio-manager
│   │   ├── org.speaker.Bluetooth.conf # D-Bus policy for active-source arbiter (bt-manager)
│   │   └── org.speaker.CoverArt.conf  # D-Bus policy for BIP cover-art service (bt-manager)
│   ├── mpd.conf                   # Streaming & internet-radio MPD v0.25 config (ALSA src_mpd, mixer_type=null)
│   ├── upmpdcli.conf              # UPnP / OpenHome renderer & radio media server config
│   ├── speaker/
│   │   └── stations.toml          # Curated station logo manifest (234 rules from moOde cfg_radio -> /var/lib/speaker/station-logos/)
│   └── systemd/
│       └── system/
│           ├── audio-manager.service  # Hardware volume/mute owner service
│           ├── camilladsp.service     # CamillaDSP 5.0 engine daemon (-w wait mode, WS on 127.0.0.1:1234)
│           ├── bluealsa.service       # BlueALSA high-res A2DP audio sink daemon
│           ├── bluealsa-aplay.service # Forwarder feeding BlueALSA audio into ALSA src_bluetooth (-S --volume=none --single-audio)
│           ├── bluetooth.service.d/
│           │   └── override.conf      # BlueZ --experimental drop-in
│           ├── bt-manager.service     # Bluetooth Manager & Cover Art service
│           ├── mpd.service            # Music Player Daemon v0.25 system service (/usr/local/bin/mpd)
│           ├── screen-manager.service # Touchscreen Appliance Console & Screen Manager service
│           ├── screen-manager.service.d/
│           │   └── mesa-vc4.conf      # Private LLVM-free vc4+v3d Mesa + glibc arena tuning
│           └── upmpdcli.service       # UPnP Media Renderer front-end to MPD
├── patches/
│   ├── bluez-5.88-mediaplayer-refresh-track.patch
│   └── bluez-5.88-track-duration.patch
└── var/lib/mpd/playlists/
    └── stream_art_test.m3u        # Curated MPD stream-art & metadata test playlist (HLS, ICY MP3/AAC/FLAC, Zeno)
```

---

## 2. Quick Start: Recreating from Scratch on a Fresh Install

### 2.1 Zero-Touch First Boot (DietPi Preconfig)

[`boot/dietpi.txt`](boot/dietpi.txt) and [`boot/dietpi-wifi.txt`](boot/dietpi-wifi.txt) are upstream DietPi first-boot preconfiguration files. Copy **both** to the **root of the image's FAT boot partition** (e.g. `/boot/firmware/` on Debian 13 / DietPi, or the `FAT32` partition when flashing from a PC) **before the first boot**. DietPi consumes them during its unattended first-run setup, so the appliance comes up with no interactive prompts:

- `dietpi.txt` — `AUTO_SETUP_AUTOMATED=1`, root password `dietpi` (`AUTO_SETUP_GLOBAL_PASSWORD`), US keyboard layout, 1093 MB swapfile, serial console disabled, survey opted out, Wi-Fi enabled.
- `dietpi-wifi.txt` — entry 0 holds the `brahma8` SSID and pre-shared key so the device joins Wi-Fi on first boot (DHCP, same as the running appliance).

On a fresh DietPi install these files are copied to `/boot/` by DietPi's partition-resize step; they are inert afterwards. `install.sh` does not reinstall them — they only matter before the very first boot.

### 2.2 Install the Baseline

On a fresh Debian 13 (Trixie) or DietPi aarch64 installation on a Raspberry Pi 4:

```bash
# 1. Clone or copy the baseline folder to the target machine
scp -r baseline/ root@<rpi-ip>:/root/

# 2. SSH into the machine
ssh root@<rpi-ip>

# 3. Run the automated installer
cd /root/baseline
chmod +x install.sh verify.sh
sudo ./install.sh

# 4. Reboot to apply device tree overlays and boot parameters
sudo reboot
```

---

## 3. Post-Install Audit & Health Verification

Once rebooted, run the included audit script:
```bash
cd /root/baseline
./verify.sh
```
This performs an automated 40-point check across:
- Kernel modules (`snd-aloop`, `i2c-dev`)
- Systemd services (`bluetooth`, `bt-manager`, `bluealsa`, `bluealsa-aplay`, `camilladsp`, `audio-manager`, `mpd`, `upmpdcli`, `screen-manager`)
- Listening ports (`1234` for DSP WebSocket, `6600` for MPD, `22` for SSH)
- ALSA sound cards (`Loopback`, `sndrpihifiberry`)
- Hardware sensors (I2C address `0x20` amp, `0x23` BH1750 light sensor, 1-Wire DS18B20)
- Display & Touch (`/dev/fb0`, `raspberrypi-ts|ft5x06`, backlight `rpi_backlight|10-0045`)
- Diagnostic CLI binaries in `/usr/local/bin/` (`amp-info`, `bt-info`, `dsp-info`, `encoder-read`, `light-read`, `temp-read`)
- LLVM-free Mesa (`vc4+v3d`) in `/usr/local/lib/mesa-vc4`, `mesa-vc4.conf`, and `screen-manager` free of `libLLVM`

---

## 4. Hardware Pinout Reference

| Physical Pin | BCM GPIO | Protocol / Function | Connected Peripheral | Electrical Details |
| :---: | :---: | :--- | :--- | :--- |
| **3** | BCM 2 | I2C-1 SDA | BH1750 Light Sensor & Amp | 3.3V Data (Hardware pull-up) |
| **5** | BCM 3 | I2C-1 SCL | BH1750 Light Sensor & Amp | 3.3V Clock (Hardware pull-up) |
| **12** | BCM 18 | I2S BCLK | InnoMaker Merus Amp | Bit Clock |
| **15** | BCM 22 | GPIO In | EC12 Push Button | Active-HIGH (to 3.3V), Internal Pull-Down |
| **18** | BCM 24 | GPIO In | EC12 Encoder Phase B | Active-LOW, Internal Pull-Up |
| **22** | BCM 25 | GPIO In | EC12 Encoder Phase A | Active-LOW, Internal Pull-Up |
| **31** | BCM 6 | GPIO In (IRQ) | Fan Tachometer | Falling Edge IRQ, External 10 kΩ pull-up |
| **32** | BCM 12 | GPIO Out | EC12 LED Blue | Active-LOW sink via 180 Ω |
| **33** | BCM 13 | GPIO Out (PWM) | Fan PWM Speed Control | 100 Hz Software PWM |
| **35** | BCM 19 | I2S LRCLK | InnoMaker Merus Amp | Frame Sync |
| **36** | BCM 16 | GPIO Out | EC12 LED Green | Active-LOW sink via 180 Ω |
| **37** | BCM 26 | 1-Wire w1 | DS18B20 Temp Sensor | 1-Wire Bus (`dtoverlay=w1-gpio`) |
| **38** | BCM 20 | GPIO Out | EC12 LED Red | Active-LOW sink via 330 Ω |
| **40** | BCM 21 | I2S DOUT | InnoMaker Merus Amp | Audio Data |
| **DSI Ribbon** | — | MIPI DSI | Freenove 4.3" Screen | 800x480 IPS & Touch (`raspberrypi-ts`) |

---

## 5. Audio Pipeline Architecture

```text
[Phone / Bluetooth Client]
         │ (A2DP: aptX-HD / AAC / SBC)
         ▼
  [TP-Link UB500 USB BT Adapter]
         │
         ▼
  [bluealsa.service (v5.0.0)]
         │
         ▼
  [bluealsa-aplay.service -S -D src_bluetooth --volume=none --single-audio]
         │  (100% bit-perfect PCM at native rate; bt-manager -> audio-manager D-Bus volume)
         ▼
  [ALSA Loopback Card 0: plug -> hw:Loopback,0,0 (pcm_notify=1, 44.1-192 kHz)]
         │  (audio-manager rate_watch pushes samplerate/chunksize via SetConfigJson)
         ▼
  [camilladsp.service (v5.0.0-beta.2, -w, Port 1234)]
     └── Vanilla Stereo Passthrough (stop_on_rate_change + stop_on_inactive)
         │  (audio-manager dsp_watch via SubscribeState -> MA12070P PLL-gated unmute)
         ▼
  [I2S DAC Card 1 (hw:sndrpihifiberry,0) -> Merus MA12070P Amp (I2C)]
         │
         ▼
  [Physical Speakers]
```

---

## 6. APT Package Manifest

Top-level Debian 13 (Trixie) / DietPi `arm64` packages required on the target Raspberry Pi 4 (transitive library dependencies are omitted).

### Audio, Bluetooth & Network
| Package | Purpose |
| :--- | :--- |
| `alsa-utils` | `aplay`, `amixer`, `alsactl` *(installed via `dietpi-config`)* |
| `libfaad2` | AAC / HE-AAC decoder runtime (`mpd`, `--no-install-recommends`) |
| `libflac14` | FLAC / Ogg FLAC decoder runtime (`mpd`, `--no-install-recommends`) |
| `libjsoncpp26` | JSON-C++ runtime (`upmpdcli`, `--no-install-recommends`) |
| `liblc3-1` | LC3 codec runtime (`bluealsa`, `--no-install-recommends`) |
| `libmicrohttpd12t64` | Embedded HTTP server runtime (`upmpdcli`, `--no-install-recommends`) |
| `libmp3lame0` | MP3 LAME runtime (`bluealsa`, `--no-install-recommends`) |
| `libmpg123-0t64` | MP3 mpg123 runtime (`bluealsa` & `mpd`, `--no-install-recommends`) |
| `libogg0` | Ogg container runtime (`mpd`, `--no-install-recommends`) |
| `libopus0` | Opus codec runtime (`bluealsa` & `mpd`, `--no-install-recommends`) |
| `libsbc1` | SBC codec runtime (`bluealsa`, `--no-install-recommends`) |
| `libsoxr0` | SoX resampler runtime (`mpd`, `--no-install-recommends`) |
| `libspandsp2t64` | SpanDSP mSBC/CVSD runtime (`bluealsa`, `--no-install-recommends`) |
| `libvorbis0a` | Ogg Vorbis decoder runtime (`mpd`, `--no-install-recommends`) |
| `mpc` | MPD command-line client |
| `network-manager` | Network management (`nmcli` / `screen-manager` network UI) |

### Fonts (Slint UI)
| Package | Purpose |
| :--- | :--- |
| `fonts-dejavu-core` | Core sans/mono fallback fonts |
| `fonts-noto-core` | Noto UI & international script fonts |
| `fonts-noto-extra` | Extended Noto script coverage |
| `fonts-symbola` | Unicode symbol glyphs |

### Hardware, Display & Diagnostics
| Package | Purpose |
| :--- | :--- |
| `i2c-tools` | `i2cdetect`, `i2cget`, `i2cset` |
| `gpiod` | `gpioinfo`, `gpioget`, `gpioset` |
| `evtest` | Input event debugging (`/dev/input/event*`) |
| `libegl1` | GLVND EGL dispatch (`libEGL.so.1`) for `screen-manager` (`--no-install-recommends`) |
| `libegl-mesa0` | Mesa EGL runtime for `screen-manager` (`v3d` + `vc4`, `--no-install-recommends`) |
| `libfontconfig1` | Font discovery for `screen-manager` (`--no-install-recommends`) |
| `libfreetype6` | Font rasterizer for `screen-manager` (`--no-install-recommends`) |
| `libgbm1` | Generic Buffer Management for `screen-manager` KMS (`--no-install-recommends`) |
| `libgl1-mesa-dri` | Mesa DRI drivers (`v3d_dri.so` / `vc4_dri.so`) for `screen-manager` (`--no-install-recommends`) |
| `libgles2` | OpenGL ES 2 dispatch for `screen-manager` (`--no-install-recommends`) |
| `libinput10` | Touchscreen & rotary input for `screen-manager` (`--no-install-recommends`) |
| `libxkbcommon0` | Keymap handling for `screen-manager` (`--no-install-recommends`) |

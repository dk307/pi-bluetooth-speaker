# UPnP / DLNA Media Renderer (`upmpdcli`)

> **Status:** **Implemented** (#116, updated for Raspberry Pi 4 Cortex-A72 in #128)

`upmpdcli` provides a UPnP/DLNA Media Renderer front-end to MPD so UPnP control points on the LAN can discover the appliance (`Pi Bluetooth Speaker`) and queue audio through MPD without opening ALSA directly.

---

## 1. Audio & Control Architecture

```text
UPnP Control Point (LAN)
   │  SSDP (:1900 UDP) / UPnP HTTP (:49152, :49149)
   ▼
upmpdcli.service (/usr/local/bin/upmpdcli -c /etc/upmpdcli.conf)
   │  MPD client protocol (127.0.0.1:6600)
   ▼
mpd.service (MPD v0.25, mixer_type "null")
   │  ALSA device "src_mpd" -> hw:Loopback,0,1
   ▼
camilladsp.service -> hw:sndrpihifiberry,0 (volume owned by audio-manager)
```

- `upmpdcli` links no `libasound`; all playback and volume commands go through MPD (`127.0.0.1:6600`), keeping `audio-manager` as the single amplifier volume owner.

---

## 2. Cross-Compilation & Baseline Files

| Artifact | Purpose |
| :--- | :--- |
| [`scripts/build_upmpdcli_pi.sh`](../scripts/build_upmpdcli_pi.sh) | Cross-compiles `libnpupnp 6.3.1`, `libupnpp 1.0.4`, and `upmpdcli 1.10.1` for Raspberry Pi 4 (`aarch64`, Cortex-A72) using Meson + Ninja and a pinned Trixie `arm64` sysroot (`GLIBC <= 2.41`). |
| [`scripts/sysroot_upmpdcli_trixie_arm64.list`](../scripts/sysroot_upmpdcli_trixie_arm64.list) | Pinned Debian 13 Trixie `arm64` `.deb` packages and SHA-256 checksums for the cross-sysroot. |
| [`baseline/etc/upmpdcli.conf`](../baseline/etc/upmpdcli.conf) | Renderer configuration (`friendlyname = Pi Bluetooth Speaker`, `mpdhost = 127.0.0.1`, `mpdport = 6600`). |
| [`baseline/etc/systemd/system/upmpdcli.service`](../baseline/etc/systemd/system/upmpdcli.service) | Hardened systemd unit (`User=upmpdcli`, `ProtectSystem=strict`, `CapabilityBoundingSet=`, `ReadWritePaths=/var/lib/upmpdcli /var/cache/upmpdcli`). |

# NetworkManager Migration & Stable DHCP Setup on DietPi

This document records how DietPi's default `ifupdown` networking stack on the Raspberry Pi 4 Model B (`aarch64`, Debian 13 Trixie) was replaced with `NetworkManager`, including zero-lockout Wi-Fi migration over SSH, stable MAC-based DHCPv4/DHCPv6 identifier configuration, and the on-device Network Settings UI in `screen-manager`.

---

## Side Effects & Caveats

- **Breaks `dietpi-config` networking:** Do not use `dietpi-config` to change network settings afterward; it writes to `/etc/network/interfaces` (`ifupdown`) and will conflict with `NetworkManager`.
- **DietPi boot-wait scripts:** Some DietPi scripts expect `ifupdown`; `NetworkManager-wait-online.service` is enabled so services wait for an active IP before starting.
- **Higher resource usage:** `NetworkManager` runs a persistent daemon and uses more RAM than `ifupdown`.
- **DHCP lease IP change:** `NetworkManager` uses a different DHCP client identifier than `ifupdown`'s `dhclient`, which can cause the router to assign a new IP until router reservations are updated.

---

## 1. Pre-Migration Inspection

Before changing anything, verify the active interface, IP, and Wi-Fi configuration:

```bash
ip -br addr
ip route
cat /etc/network/interfaces
ls -la /etc/network/interfaces.d/
```

On this Pi:
- `wlan0` was the **only** active interface (`eth0` was `DOWN`), using DHCP with `pre-up iw dev wlan0 set power_save off` and `wpa-conf /etc/wpa_supplicant/wpa_supplicant.conf`.
- `/etc/wpa_supplicant/wpa_supplicant.conf` contained `ssid="brahma8"`, `scan_ssid=1`, `key_mgmt=WPA-PSK`, and a 64-character hex `psk`.

> [!IMPORTANT]
> When migrating a headless Pi over Wi-Fi SSH, **pre-create the NetworkManager Wi-Fi profile before removing `/etc/network/interfaces` or purging `ifupdown`**. Use `nmcli connection add` (which saves the profile without immediately taking over `wlan0` while `ifupdown` is still managing it).

---

## 2. Install & Enable NetworkManager

```bash
sudo apt-get update && sudo apt-get install -y network-manager
sudo systemctl enable --now NetworkManager
```

Verification:
```bash
nmcli --version               # nmcli tool, version 1.52.1
systemctl is-active NetworkManager   # active
```

At this point `/etc/network/interfaces` still exists, and `/etc/NetworkManager/NetworkManager.conf` has `[ifupdown] managed=false`, so `nmcli device status` shows `eth0` and `wlan0` as `unmanaged` and the active SSH connection stays up.

---

## 3. Pre-Configure the Wi-Fi Profile

Read the existing PSK from `/etc/wpa_supplicant/wpa_supplicant.conf` and create the saved profile (`brahma8` here; replace with your own SSID and profile name if reusing). `nmcli connection add` creates `/etc/NetworkManager/system-connections/brahma8.nmconnection` with `0600` permissions automatically, and setting `wifi-sec.psk` via `nmcli connection edit` stdin avoids exposing the PSK in `/proc/<pid>/cmdline` (assumes a single `network={}` block in `wpa_supplicant.conf`):

```bash
PSK=$(sudo sed -n 's/^[[:space:]]*psk=//p' /etc/wpa_supplicant/wpa_supplicant.conf | head -n1 | sed 's/^"\(.*\)"$/\1/')

sudo nmcli connection add \
  type wifi \
  ifname wlan0 \
  con-name brahma8 \
  ssid brahma8 \
  wifi.hidden yes \
  wifi.powersave 2 \
  wifi-sec.key-mgmt wpa-psk \
  connection.autoconnect yes \
  ipv4.method auto \
  ipv6.method auto

sudo -v
printf 'set wifi-sec.psk %s\nsave\nquit\n' "$PSK" | sudo nmcli connection edit brahma8
unset PSK
```

Notes on options used:
- `wifi.hidden yes` matches `scan_ssid=1` from `wpa_supplicant.conf`.
- `wifi.powersave 2` (`2 (disable)`) disables Wi-Fi power saving (matching `pre-up iw dev wlan0 set power_save off`).
- `wifi-sec.psk` accepts both a quoted passphrase and a 64-character hex pre-shared key directly.

Verification:
```bash
nmcli connection show
```

---

## 4. Remove `ifupdown` Configs, Purge `ifupdown`, and Enable Wait-Online

1. Back up `/etc/network/interfaces` so NetworkManager takes over on next load/reboot:
   ```bash
   sudo mv /etc/network/interfaces /etc/network/interfaces.bak
   ls /etc/network/interfaces   # No such file or directory
   ```
2. Purge `ifupdown` (ensure you have local console or wired Ethernet recovery access in case the Wi-Fi profile fails to authenticate after reboot):
   ```bash
   sudo apt-get purge -y ifupdown
   dpkg -l ifupdown             # un (not installed)
   ```
3. Ensure `NetworkManager-wait-online.service` is enabled:
   ```bash
   sudo systemctl enable NetworkManager-wait-online.service
   systemctl is-enabled NetworkManager-wait-online.service   # enabled
   ```

---

## 5. Reboot & Verify Control

```bash
sudo reboot
```

After rebooting (note: check `dietpi.home.arpa` if the DHCP IP changed):

```bash
nmcli device status
```

Observed output:
- `wlan0` (`wifi`): `connected` (`brahma8`)
- `eth0` (`ethernet`): `unavailable` (with `Wired connection 1` available)

---

## 6. Configure Stable DHCPv4 & DHCPv6 Identifiers

To ensure the router always sees deterministic identifiers for DHCPv4 and DHCPv6 reservations, configure MAC-based IDs on the `"brahma8"` profile:

* **MAC-based (`mac` / `ll`) — used here:** Derives IDs from the hardware MAC address (DUID-LL format `00:03:00:01:<MAC>`). Survives OS reinstalls, but changes if the NIC/USB adapter is swapped and exposes the hardware MAC on untrusted networks.
* **Host-key-based (`stable` / `stable-uuid`):** Derives IDs from `/var/lib/NetworkManager/secret_key`. Survives NIC swaps, but resets on OS reinstall unless `secret_key` is backed up.
* **DHCPv6 vs. SLAAC:** `ipv6.dhcp-duid` only applies to stateful DHCPv6; SLAAC routers ignore DUID (use `ipv6.addr-gen-mode` instead).

Apply and verify (setting `wifi.cloned-mac-address permanent` ensures the hardware MAC is used even if a global MAC randomization policy is enabled):

```bash
sudo nmcli connection modify "brahma8" \
  wifi.cloned-mac-address permanent \
  ipv4.dhcp-client-id mac \
  ipv6.dhcp-duid ll \
  ipv6.dhcp-iaid mac

nmcli -f wifi.cloned-mac-address,ipv4.dhcp-client-id,ipv6.dhcp-duid,ipv6.dhcp-iaid connection show "brahma8"
```

Reapply the connection (bounces `wlan0`, which will typically drop an active SSH session over Wi-Fi and may assign a new DHCP IP; reconnect via `dietpi.home.arpa` or run from a local console):

```bash
sudo nmcli connection up "brahma8"
```

Inspect the active identifiers transmitted to the router:

```bash
nmcli -f DHCP4,DHCP6 device show wlan0 | grep -iE 'client_id|duid|iaid'
```

Observed values on this Pi's `wlan0`:
- `DHCP4.OPTION[2]: dhcp_client_identifier = 01:b8:27:eb:19:35:84`
- `DHCP6.OPTION[1]: dhcp6_client_id = 00:03:00:01:b8:27:eb:19:35:84`
- `DHCP6.OPTION[4]: iaid = eb:19:35:84`
- Active addresses: `192.168.2.121/24` and `2601:646:898b:7502::39f8/128` (`DietPi.home.arpa`)

Use the `dhcp_client_identifier` / MAC and `dhcp6_client_id` (DUID) values printed for your own device (on this Pi: `b8:27:eb:19:35:84` / `01:b8:27:eb:19:35:84` for IPv4 and `00:03:00:01:b8:27:eb:19:35:84` for DHCPv6) when creating static reservations on the router.

---

## 7. On-Device Network Settings UI (`screen-manager`, #119)

`screen-manager` exposes touch-friendly Wi-Fi and Ethernet management on the 800×480 display via `NetworkManager` D-Bus:

- **Backend (`services/screen-manager/src/network/`):**
  - `nm_backend.rs` / `nm_api.rs` — `zbus` client talking to `org.freedesktop.NetworkManager` (device enumeration, Wi-Fi AP scanning, connection activation, forget/disconnect, and IP/MAC/SSID status), paired with `mock.rs` for host tests.
  - `nm_adapter.rs` / `types.rs` — background worker bridging NetworkManager state snapshots and commands to the UI thread without blocking rendering.
- **Slint UI (`services/screen-manager/ui/network_settings.slint`):**
  - Reached from Settings → Network.
  - Displays Ethernet and Wi-Fi status, nearby Wi-Fi scan list with signal strength & security badges, and an on-screen virtual keyboard for entering WPA passphrases.

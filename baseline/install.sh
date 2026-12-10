#!/usr/bin/env bash
# ==============================================================================
# Baseline Clean-Install Provisioning Script for Raspberry Pi 4 Audio Appliance
# Target Architecture: aarch64 (Debian 13 Trixie / DietPi)
#
# Installs runtime dependencies only (--no-install-recommends); all binaries and
# private stacks (Rust services, BlueZ, BlueALSA, CamillaDSP, MPD, upmpdcli,
# LLVM-free Mesa) are cross-compiled on the host via scripts/ and deployed over SSH.
# ==============================================================================
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ "$(id -u)" -ne 0 ]; then
    echo "[ERROR] This installation script must be run as root (or via sudo)." >&2
    exit 1
fi

echo "================================================================================"
echo " Starting Baseline Installation & Provisioning (Raspberry Pi 4)"
echo " Source Directory: ${SCRIPT_DIR}"
echo "================================================================================"

# ------------------------------------------------------------------------------
# 1. Runtime Package Dependencies (--no-install-recommends)
# ------------------------------------------------------------------------------
echo "==> [1/8] Installing runtime packages (--no-install-recommends)..."
apt-get update
DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    alsa-utils bluez \
    libfaad2 libflac14 libjsoncpp26 liblc3-1 libmicrohttpd12t64 \
    libmp3lame0 libmpg123-0t64 libogg0 libopus0 libsbc1 libsoxr0 \
    libspandsp2t64 libvorbis0a mpc network-manager \
    fonts-dejavu-core fonts-noto-core fonts-noto-extra fonts-symbola \
    i2c-tools gpiod evtest \
    libegl1 libegl-mesa0 libfontconfig1 libfreetype6 libgbm1 \
    libgl1-mesa-dri libgles2 libinput10 libxkbcommon0

# ------------------------------------------------------------------------------
# 2. Kernel Modules Configuration
# ------------------------------------------------------------------------------
echo "==> [2/8] Configuring kernel modules (snd-aloop, i2c-dev, display)..."
cp "${SCRIPT_DIR}/etc/modules-load.d/snd-aloop.conf" /etc/modules-load.d/
cp "${SCRIPT_DIR}/etc/modules-load.d/i2c-dev.conf" /etc/modules-load.d/
cp "${SCRIPT_DIR}/etc/modules-load.d/display.conf" /etc/modules-load.d/

modprobe snd-aloop || true
modprobe i2c-dev || true

# ------------------------------------------------------------------------------
# 3. Boot Firmware Config & Quiet Appliance Console
# ------------------------------------------------------------------------------
echo "==> [3/8] Installing boot firmware config and silencing boot console..."
cp "${SCRIPT_DIR}/boot/firmware/config.txt" /boot/firmware/config.txt

if [ -f /boot/firmware/cmdline.txt ]; then
    if [ ! -f /boot/firmware/cmdline.txt.pre-quiet.bak ]; then
        cp /boot/firmware/cmdline.txt /boot/firmware/cmdline.txt.pre-quiet.bak
    fi
    cmdline_line="$(tr '\n' ' ' < /boot/firmware/cmdline.txt | sed -E 's/[[:space:]]+/ /g; s/^ //; s/ $//')"
    # Redirect console off tty1 so kernel/userspace text never appears on the DSI panel.
    cmdline_line="$(printf '%s' "${cmdline_line}" | sed -E 's/(^| )console=tty1( |$)/\1console=tty3\2/g')"
    for token in quiet loglevel=0 logo.nologo vt.global_cursor_default=0 consoleblank=0 fbcon=map:9 video=DSI-1:800x480-32@60 systemd.show_status=false rd.systemd.show_status=false; do
        case " ${cmdline_line} " in
            *" ${token} "*) ;;
            *) cmdline_line="${cmdline_line} ${token}" ;;
        esac
    done
    printf '%s\n' "${cmdline_line}" > /boot/firmware/cmdline.txt
fi

mkdir -p /etc/systemd/system.conf.d
cp "${SCRIPT_DIR}/etc/systemd/system.conf.d/quiet-appliance.conf" /etc/systemd/system.conf.d/
systemctl mask getty@tty1.service || true

# ------------------------------------------------------------------------------
# 4. ALSA Configuration & Sound Routing
# ------------------------------------------------------------------------------
echo "==> [4/8] Configuring ALSA routing and loopback definitions..."
cp "${SCRIPT_DIR}/etc/asound.conf" /etc/asound.conf
if [ -f "${SCRIPT_DIR}/etc/modprobe.d/snd-aloop.conf" ]; then
    mkdir -p /etc/modprobe.d
    cp "${SCRIPT_DIR}/etc/modprobe.d/snd-aloop.conf" /etc/modprobe.d/
fi
if [ -f "${SCRIPT_DIR}/etc/alsa/20-bluealsa.conf" ]; then
    mkdir -p /etc/alsa/conf.d
    cp "${SCRIPT_DIR}/etc/alsa/20-bluealsa.conf" /etc/alsa/conf.d/
fi

# ------------------------------------------------------------------------------
# 5. CamillaDSP Config & Service (binary via scripts/build_camilladsp_pi.sh)
# ------------------------------------------------------------------------------
echo "==> [5/8] Configuring CamillaDSP..."
mkdir -p /etc/camilladsp /var/log/camilladsp /usr/local/bin
cp "${SCRIPT_DIR}/etc/camilladsp/crossover.yml" /etc/camilladsp/
cp "${SCRIPT_DIR}/etc/systemd/system/camilladsp.service" /etc/systemd/system/

# ------------------------------------------------------------------------------
# 6. Bluetooth, Audio, Screen & UpMPD Configuration + Systemd Units
# ------------------------------------------------------------------------------
echo "==> [6/8] Configuring Bluetooth, D-Bus policies, and systemd units..."
mkdir -p /var/lib/bluealsa /usr/var/lib
ln -sfn /var/lib/bluealsa /usr/var/lib/bluealsa
chmod 700 /var/lib/bluealsa

cp "${SCRIPT_DIR}/etc/bluetooth/main.conf" /etc/bluetooth/
mkdir -p /etc/systemd/system/bluetooth.service.d
cp "${SCRIPT_DIR}/etc/systemd/system/bluetooth.service.d/override.conf" /etc/systemd/system/bluetooth.service.d/

cp "${SCRIPT_DIR}/etc/systemd/system/bluealsa.service" /etc/systemd/system/
cp "${SCRIPT_DIR}/etc/systemd/system/bluealsa-aplay.service" /etc/systemd/system/
cp "${SCRIPT_DIR}/etc/systemd/system/bt-manager.service" /etc/systemd/system/
cp "${SCRIPT_DIR}/etc/systemd/system/audio-manager.service" /etc/systemd/system/
install -Dm755 "${SCRIPT_DIR}/usr/local/sbin/uac2-gadget-setup.sh" /usr/local/sbin/uac2-gadget-setup.sh
cp "${SCRIPT_DIR}/etc/systemd/system/uac2-gadget.service" /etc/systemd/system/
cp "${SCRIPT_DIR}/etc/systemd/system/boot-splash.service" /etc/systemd/system/
cp "${SCRIPT_DIR}/etc/systemd/system/screen-manager.service" /etc/systemd/system/
mkdir -p /etc/systemd/system/screen-manager.service.d
cp "${SCRIPT_DIR}/etc/systemd/system/screen-manager.service.d/mesa-vc4.conf" /etc/systemd/system/screen-manager.service.d/

mkdir -p /etc/speaker
cp "${SCRIPT_DIR}/etc/speaker/stations.toml" /etc/speaker/

cp "${SCRIPT_DIR}/etc/upmpdcli.conf" /etc/upmpdcli.conf
cp "${SCRIPT_DIR}/etc/systemd/system/upmpdcli.service" /etc/systemd/system/
if ! id -u upmpdcli >/dev/null 2>&1; then
    useradd --system --home-dir /nonexistent --groups audio --shell /usr/sbin/nologin upmpdcli
fi

mkdir -p /etc/dbus-1/system.d
cp "${SCRIPT_DIR}/etc/dbus-1/system.d/"*.conf /etc/dbus-1/system.d/
systemctl reload dbus || true

# ------------------------------------------------------------------------------
# 7. MPD Config, Playlists & System Service (binary via scripts/build_mpd_pi.sh)
# ------------------------------------------------------------------------------
echo "==> [7/8] Configuring MPD system service & streaming config..."
if ! id -u mpd >/dev/null 2>&1; then
    useradd --system --home-dir /var/lib/mpd --groups audio --shell /usr/sbin/nologin mpd
fi
if ! id -nG mpd | grep -qw audio; then
    usermod -aG audio mpd
fi
install -d -o mpd -g audio -m 755 /var/lib/mpd /var/lib/mpd/playlists
install -Dm644 -o mpd -g audio "${SCRIPT_DIR}/var/lib/mpd/playlists/stream_art_test.m3u" /var/lib/mpd/playlists/stream_art_test.m3u
install -Dm644 "${SCRIPT_DIR}/etc/mpd.conf" /etc/mpd.conf
install -Dm644 "${SCRIPT_DIR}/etc/systemd/system/mpd.service" /etc/systemd/system/mpd.service

# ------------------------------------------------------------------------------
# 8. Enable & Activate Services (when binaries are deployed)
# ------------------------------------------------------------------------------
echo "==> [8/8] Reloading systemd daemons and enabling installed services..."
systemctl daemon-reload
systemctl enable bluetooth.service
systemctl restart bluetooth.service || true
systemctl enable uac2-gadget.service
if [ -n "$(ls -A /sys/class/udc 2>/dev/null || true)" ]; then
    systemctl start uac2-gadget.service || true
fi

for svc_bin in \
    "camilladsp:/usr/local/bin/camilladsp" \
    "bluealsa:/usr/local/bin/bluealsad" \
    "bluealsa-aplay:/usr/local/bin/bluealsa-aplay" \
    "bt-manager:/usr/local/bin/bt-manager" \
    "audio-manager:/usr/local/bin/audio-manager" \
    "mpd:/usr/local/bin/mpd" \
    "upmpdcli:/usr/local/bin/upmpdcli" \
    "boot-splash:/usr/local/bin/boot-splash" \
    "screen-manager:/usr/local/bin/screen-manager"
do
    svc="${svc_bin%%:*}"
    bin="${svc_bin#*:}"
    if [ -x "${bin}" ]; then
        systemctl enable --now "${svc}.service" || true
    fi
done

echo "================================================================================"
echo " [SUCCESS] Baseline provisioning completed!"
echo " Next: deploy host cross-compiled binaries via scripts/ and reboot."
echo "================================================================================"

#!/usr/bin/env bash
# ==============================================================================
# Baseline Verification and Audit Script for Raspberry Pi Audio Server
# Can be run directly on the Raspberry Pi or against the baseline directory
# ==============================================================================
set -euo pipefail

PASS_COUNT=0
FAIL_COUNT=0

check() {
    local desc="$1"
    local cmd="$2"
    printf "  %-65s " "${desc}..."
    if eval "${cmd}" >/dev/null 2>&1; then
        echo -e "\e[32m[PASS]\e[0m"
        PASS_COUNT=$((PASS_COUNT + 1))
    else
        echo -e "\e[31m[FAIL]\e[0m"
        FAIL_COUNT=$((FAIL_COUNT + 1))
    fi
}

echo "================================================================================"
echo " Starting System & Services Baseline Audit"
echo " Date: $(date)"
echo " Host: $(hostname) ($(whoami))"
echo "================================================================================"

echo ""
echo "--- 1. Critical Kernel Modules ---"
check "Kernel module 'snd-aloop' loaded" "lsmod | grep -q snd_aloop"
check "Kernel module 'i2c-dev' loaded" "lsmod | grep -q i2c_dev"
check "Display preload config /etc/modules-load.d/display.conf exists" "[ -s /etc/modules-load.d/display.conf ]"

echo ""
echo "--- 2. Core Systemd Audio & Bluetooth Services ---"
check "Service 'bluetooth.service' active" "systemctl is-active --quiet bluetooth"
check "Service 'bt-manager.service' active" "systemctl is-active --quiet bt-manager"
check "Service 'bluealsa.service' active" "systemctl is-active --quiet bluealsa"
check "Service 'bluealsa-aplay.service' active" "systemctl is-active --quiet bluealsa-aplay"
check "Service 'camilladsp.service' active" "systemctl is-active --quiet camilladsp"
check "Service 'audio-manager.service' active" "systemctl is-active --quiet audio-manager"
if [ -n "$(ls -A /sys/class/udc 2>/dev/null || true)" ]; then
    check "Service 'uac2-gadget.service' active" "systemctl is-active --quiet uac2-gadget"
fi
if [ -x /usr/local/bin/mpd ]; then
    check "Service 'mpd.service' active" "systemctl is-active --quiet mpd"
fi
if [ -x /usr/local/bin/upmpdcli ]; then
    check "Service 'upmpdcli.service' active" "systemctl is-active --quiet upmpdcli"
fi
if [ -x /usr/local/bin/screen-manager ]; then
    check "Service 'screen-manager.service' active" "systemctl is-active --quiet screen-manager"
fi

echo ""
echo "--- 3. Network Ports & Sockets ---"
check "CamillaDSP WebSocket listening on 127.0.0.1:1234" "ss -tlpn | grep -q ':1234 '"
if [ -x /usr/local/bin/mpd ]; then
    check "MPD protocol listening on port 6600" "ss -tlpn | grep -q ':6600 '"
fi
check "OpenSSH listening on port 22" "ss -tlpn | grep -q ':22 '"

echo ""
echo "--- 4. Sound Cards & ALSA Device Nodes ---"
check "ALSA Card 'Loopback' detected" "aplay -l | grep -qE 'card [0-9]+: Loopback'"
check "ALSA Card 'sndrpihifiberry' detected" "aplay -l | grep -qE 'card [0-9]+: sndrpihifiberry'"
check "ALSA Card 'UAC2_Gadget' detected" "grep -q 'UAC2_Gadget' /proc/asound/cards"
check "ALSA utilities ('amixer' & 'alsactl') installed" "command -v amixer >/dev/null && command -v alsactl >/dev/null"
check "ALSA configuration /etc/asound.conf exists" "[ -s /etc/asound.conf ]"
check "ALSA Loopback pcm_notify=1 configured" "grep -q 'pcm_notify=1' /etc/modprobe.d/snd-aloop.conf"
check "Single-audio gate enabled in bluealsa-aplay.service" "grep -q -- '--single-audio' /etc/systemd/system/bluealsa-aplay.service"
check "D-Bus policy org.speaker.Bluetooth.conf exists" "[ -s /etc/dbus-1/system.d/org.speaker.Bluetooth.conf ]"
check "CamillaDSP configuration crossover.yml exists" "[ -s /etc/camilladsp/crossover.yml ]"

echo ""
echo "--- 5. Hardware Peripherals & Sensors ---"
check "I2C Bus 1 present" "[ -e /dev/i2c-1 ]"
check "MA12070P Amp present on I2C (addr 0x20)" "i2cdetect -y 1 | grep -E '(20|UU)' >/dev/null"
check "BH1750 Light Sensor present on I2C (addr 0x23)" "i2cdetect -y 1 | grep ' 23 ' >/dev/null"
check "DS18B20 1-Wire temperature sensor detected" "ls /sys/bus/w1/devices/28-* >/dev/null 2>&1"
check "Freenove DSI Framebuffer /dev/fb0 exists" "[ -e /dev/fb0 ]"
check "DSI Touchscreen input device active" "grep -qE 'raspberrypi-ts|ft5x06' /proc/bus/input/devices"
check "Backlight control sysfs exists" "[ -d /sys/class/backlight/rpi_backlight ] || [ -d /sys/class/backlight/10-0045 ]"
check "RTL8761BU firmware override present in /lib/firmware/updates/rtl_bt" "[ -f /lib/firmware/updates/rtl_bt/rtl8761bu_fw.bin ] && [ -f /lib/firmware/updates/rtl_bt/rtl8761bu_config.bin ]"
check "RTL8761BU active firmware version is 0xddd5c761" "dmesg | grep 'RTL: fw version' | tail -n 1 | grep -q '0xddd5c761'"

echo ""
echo "--- 6. Diagnostic CLI Binaries in /usr/local/bin/ ---"
check "/usr/local/bin/amp-info present and executable" "[ -x /usr/local/bin/amp-info ]"
check "/usr/local/bin/bt-info present and executable" "[ -x /usr/local/bin/bt-info ]"
check "/usr/local/bin/dsp-info present and executable" "[ -x /usr/local/bin/dsp-info ]"
check "/usr/local/bin/encoder-read present and executable" "[ -x /usr/local/bin/encoder-read ]"
check "/usr/local/bin/light-read present and executable" "[ -x /usr/local/bin/light-read ]"
check "/usr/local/bin/temp-read present and executable" "[ -x /usr/local/bin/temp-read ]"

echo ""
echo "--- 7. Graphics, Quiet Appliance Console & Memory Optimization ---"
check "Firmware splash disabled in /boot/firmware/config.txt" "grep -q '^disable_splash=1' /boot/firmware/config.txt"
check "USB OTG dwc2 peripheral overlay in /boot/firmware/config.txt" "grep -q '^dtoverlay=dwc2,dr_mode=peripheral' /boot/firmware/config.txt"
check "USB Device Controller populated in /sys/class/udc" "[ -n \"\$(ls -A /sys/class/udc 2>/dev/null || true)\" ]"
check "Kernel cmdline quiet, fbcon=map:9, 32bpp DSI & console off tty1" "! grep -qE '(^|[[:space:]])console=tty1([[:space:]]|$)' /boot/firmware/cmdline.txt && grep -qE '(^|[[:space:]])quiet([[:space:]]|$)' /boot/firmware/cmdline.txt && grep -qE '(^|[[:space:]])loglevel=0([[:space:]]|$)' /boot/firmware/cmdline.txt && grep -qE '(^|[[:space:]])logo\.nologo([[:space:]]|$)' /boot/firmware/cmdline.txt && grep -qE '(^|[[:space:]])vt\.global_cursor_default=0([[:space:]]|$)' /boot/firmware/cmdline.txt && grep -qE '(^|[[:space:]])fbcon=map:9([[:space:]]|$)' /boot/firmware/cmdline.txt && grep -qE '(^|[[:space:]])video=DSI-1:800x480-32@60([[:space:]]|$)' /boot/firmware/cmdline.txt && grep -qE '(^|[[:space:]])systemd\.show_status=false([[:space:]]|$)' /boot/firmware/cmdline.txt"
check "Systemd quiet-appliance.conf exists" "[ -s /etc/systemd/system.conf.d/quiet-appliance.conf ]"
check "getty@tty1.service is masked" "[ \"\$(systemctl is-enabled getty@tty1.service 2>/dev/null || true)\" = 'masked' ]"
if [ -x /usr/local/bin/boot-splash ]; then
    check "Service 'boot-splash.service' enabled" "systemctl is-enabled --quiet boot-splash"
fi
check "LLVM-free Mesa installed in /usr/local/lib/mesa-vc4" "ls /usr/local/lib/mesa-vc4/libgallium-*.so >/dev/null 2>&1"
check "screen-manager systemd drop-in mesa-vc4.conf exists" "[ -s /etc/systemd/system/screen-manager.service.d/mesa-vc4.conf ]"
check "screen-manager has no libLLVM mapped in memory" "pid=\$(pgrep -x screen-manager) && [ -n \"\${pid}\" ] && ! grep -q LLVM \"/proc/\${pid}/maps\""

echo "================================================================================"
echo " Audit Complete: ${PASS_COUNT} Passed, ${FAIL_COUNT} Failed."
if [ "${FAIL_COUNT}" -eq 0 ]; then
    echo -e "\e[32m [SUCCESS] All baseline components and configurations are healthy and verified!\e[0m"
    exit 0
else
    echo -e "\e[31m [WARNING] Some components failed verification. Check logs above.\e[0m"
    exit 1
fi

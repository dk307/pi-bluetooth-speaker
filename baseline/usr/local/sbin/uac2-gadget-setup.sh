#!/usr/bin/env bash
# ==============================================================================
# Static ConfigFS USB Audio Class 2.0 (UAC2) Gadget Setup
#
# Creates and binds /sys/kernel/config/usb_gadget/uac2 once at boot before
# audio-manager.service and camilladsp.service start. Never unbound at runtime.
# ==============================================================================
set -euo pipefail

GADGET_DIR="/sys/kernel/config/usb_gadget/uac2"
FUNC_DIR="${GADGET_DIR}/functions/uac2.usb0"
HID_DIR="${GADGET_DIR}/functions/hid.usb0"
CFG_DIR="${GADGET_DIR}/configs/c.1"

# Idempotency: if already bound to a UDC, leave the active gadget untouched.
if [ -f "${GADGET_DIR}/UDC" ] && [ -n "$(tr -d '[:space:]' < "${GADGET_DIR}/UDC")" ]; then
    exit 0
fi

udc_name="$(ls -1 /sys/class/udc 2>/dev/null | head -n 1 || true)"
if [ -z "${udc_name}" ]; then
    echo "uac2-gadget-setup: no UDC found under /sys/class/udc" >&2
    exit 1
fi

read_speaker_name() {
    local name=""
    if [ -f /etc/machine-info ]; then
        name="$(sed -n 's/^PRETTY_HOSTNAME=//p' /etc/machine-info | head -n 1 | tr -d '\r')"
        name="${name#\"}"
        name="${name%\"}"
        name="${name#\'}"
        name="${name%\'}"
        name="$(printf '%s' "${name}" | sed 's/\\"/"/g; s/\\\$/$/g; s/\\\\/\\/g')"
    fi
    if [ -z "${name}" ] && [ -f /etc/hostname ]; then
        name="$(tr -d '[:cntrl:]' < /etc/hostname | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
    fi
    if [ -z "${name}" ]; then
        name="Pi Speaker"
    fi
    printf '%s' "${name}"
}

read_serial_number() {
    if [ -r /sys/firmware/devicetree/base/serial-number ]; then
        local ser
        ser="$(tr -d '\0[:space:]' < /sys/firmware/devicetree/base/serial-number || true)"
        if [ -n "${ser}" ]; then
            printf '%s' "${ser}"
            return
        fi
    fi
    printf '%s' "000000000001"
}

speaker_name="$(read_speaker_name)"
# Sanitize to printable ASCII and cap at 31 chars for u_audio / Windows 11 iFunction.
func_name="$(printf '%s' "${speaker_name}" | tr -cd '[:print:]' | cut -c1-31)"
if [ -z "${func_name}" ]; then
    func_name="UAC2Gadget"
fi
serial_num="$(read_serial_number)"

modprobe libcomposite

mkdir -p "${GADGET_DIR}"
echo 0x1d6b > "${GADGET_DIR}/idVendor"
echo 0x0104 > "${GADGET_DIR}/idProduct"
echo 0x0100 > "${GADGET_DIR}/bcdDevice"
echo 0x0200 > "${GADGET_DIR}/bcdUSB"

mkdir -p "${GADGET_DIR}/strings/0x409"
printf '%s' "${serial_num}" > "${GADGET_DIR}/strings/0x409/serialnumber"
printf '%s' "Pi Speaker" > "${GADGET_DIR}/strings/0x409/manufacturer"
printf '%s' "${speaker_name}" > "${GADGET_DIR}/strings/0x409/product"

mkdir -p "${CFG_DIR}/strings/0x409"
printf '%s' "UAC2 Audio" > "${CFG_DIR}/strings/0x409/configuration"
echo 0xC0 > "${CFG_DIR}/bmAttributes"
echo 0 > "${CFG_DIR}/MaxPower"

rm -f "${CFG_DIR}/uac2.usb0" "${CFG_DIR}/hid.usb0"
mkdir -p "${FUNC_DIR}"
printf '%s' "${func_name}" > "${FUNC_DIR}/function_name"
echo 0 > "${FUNC_DIR}/p_chmask"
echo 3 > "${FUNC_DIR}/c_chmask"
echo "44100,48000,88200,96000,176400,192000" > "${FUNC_DIR}/c_srate"
echo 3 > "${FUNC_DIR}/c_ssize"
echo "async" > "${FUNC_DIR}/c_sync"
echo 3 > "${FUNC_DIR}/c_hs_bint"
echo 5 > "${FUNC_DIR}/fb_max"
# 0x0301 (769) = USB Audio Speaker terminal type
echo 769 > "${FUNC_DIR}/c_terminal_type"
# Disable UAC2 Feature Unit volume/mute so volume stays exclusively on the speaker
echo 0 > "${FUNC_DIR}/c_volume_present"
echo 0 > "${FUNC_DIR}/c_mute_present"

ln -sfn "${FUNC_DIR}" "${CFG_DIR}/uac2.usb0"

# Consumer-Control-only HID media keys (Play/Pause, Next, Previous) — no Keyboard
# collection so macOS never triggers Keyboard Setup Assistant.
modprobe usb_f_hid || true
if mkdir -p "${HID_DIR}" 2>/dev/null; then
    echo 0 > "${HID_DIR}/protocol"
    echo 0 > "${HID_DIR}/subclass"
    echo 1 > "${HID_DIR}/report_length"
    printf '\x05\x0c\x09\x01\xa1\x01\x15\x00\x25\x01\x75\x01\x95\x03\x09\xcd\x09\xb5\x09\xb6\x81\x02\x95\x05\x81\x03\xc0' > "${HID_DIR}/report_desc"
    ln -sfn "${HID_DIR}" "${CFG_DIR}/hid.usb0"
else
    echo "uac2-gadget-setup: usb_f_hid unavailable; HID media keys disabled" >&2
fi

printf '%s\n' "${udc_name}" > "${GADGET_DIR}/UDC"

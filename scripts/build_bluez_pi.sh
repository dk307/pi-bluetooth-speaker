#!/usr/bin/env bash
#
# build_bluez_pi.sh - Cross-compile and deploy BlueZ 5.88 for Raspberry Pi 4 (Cortex-A72).
#
# Cross-compiles inside a debian:trixie-slim Podman container on the host (zero
# compilers or -dev packages installed on the Pi), applies:
#   - baseline/patches/bluez-5.88-mediaplayer-refresh-track.patch
#   - baseline/patches/bluez-5.88-track-duration.patch
# verifies aarch64 ELF & GLIBC <= 2.41 ABI compatibility, installs to the Pi,
# and restarts bluetooth.service (+ dependent bluealsa/bt-manager stack).
#
# Usage:
#   scripts/build_bluez_pi.sh                  # cross-compile & full install
#   scripts/build_bluez_pi.sh --bluetoothd-only # cross-compile & install bluetoothd only
#   scripts/build_bluez_pi.sh --build-only      # cross-compile only (no SSH deploy)
#
# Environment overrides:
#   REMOTE_HOST (default: root@<PI_IP>)
#   OUT_DIR     (default: /tmp/bluez-pi-out)

set -euo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/pi_host.sh"
BLUEZ_VERSION="5.88"
BLUEZ_TARBALL="bluez-${BLUEZ_VERSION}.tar.xz"
BLUEZ_URL="https://www.kernel.org/pub/linux/bluetooth/${BLUEZ_TARBALL}"
BLUEZ_SHA256="6952c39eb5f8b0ee712cc50ab3bcff03be17c410dd97ca640f4849d9a1653ba3"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
PATCH_FILE="${REPO_ROOT}/baseline/patches/bluez-5.88-mediaplayer-refresh-track.patch"
TRACK_DURATION_PATCH_FILE="${REPO_ROOT}/baseline/patches/bluez-5.88-track-duration.patch"
OUT_DIR="${OUT_DIR:-/tmp/bluez-pi-out}"

BLUETOOTH_ONLY=0
BUILD_ONLY=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --bluetoothd-only) BLUETOOTH_ONLY=1; shift ;;
    --build-only) BUILD_ONLY=1; shift ;;
    -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
    *) echo "Usage: $0 [--bluetoothd-only] [--build-only]" >&2; exit 1 ;;
  esac
done

[[ -f "${PATCH_FILE}" ]] || { echo "Patch file not found: ${PATCH_FILE}" >&2; exit 1; }
[[ -f "${TRACK_DURATION_PATCH_FILE}" ]] || { echo "Patch file not found: ${TRACK_DURATION_PATCH_FILE}" >&2; exit 1; }
command -v podman >/dev/null || { echo "podman is required on the host" >&2; exit 1; }

mkdir -p "${OUT_DIR}"
echo "[bluez] Cross-compiling BlueZ ${BLUEZ_VERSION} (Cortex-A72) in debian:trixie-slim -> ${OUT_DIR}"

podman run --rm --network=host \
  -v "${OUT_DIR}:/out" \
  -v "${REPO_ROOT}/baseline/patches:/patches:ro" \
  -e BLUEZ_VERSION="${BLUEZ_VERSION}" \
  -e BLUEZ_TARBALL="${BLUEZ_TARBALL}" \
  -e BLUEZ_URL="${BLUEZ_URL}" \
  -e BLUEZ_SHA256="${BLUEZ_SHA256}" \
  docker.io/library/debian:trixie-slim bash -euo pipefail -c '
    export DEBIAN_FRONTEND=noninteractive
    dpkg --add-architecture arm64
    apt-get update -qq
    apt-get install -y -qq --no-install-recommends \
      ca-certificates wget xz-utils patch make pkg-config \
      gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu \
      libglib2.0-dev:arm64 libdbus-1-dev:arm64 libudev-dev:arm64 \
      libical-dev:arm64 libreadline-dev:arm64 libsystemd-dev:arm64

    mkdir -p /src && cd /src
    wget -q -O "${BLUEZ_TARBALL}" "${BLUEZ_URL}"
    echo "${BLUEZ_SHA256}  ${BLUEZ_TARBALL}" | sha256sum -c -
    tar xf "${BLUEZ_TARBALL}"
    cd "bluez-${BLUEZ_VERSION}"

    # GCC 14 (C23 default) fix in bt_ad_has_data() in src/shared/ad.c
    sed -i "/^struct bt_ad_data \*bt_ad_has_data/,/^}/ s/return false;/return NULL;/" src/shared/ad.c
    patch -p1 < /patches/bluez-5.88-mediaplayer-refresh-track.patch
    patch -p1 < /patches/bluez-5.88-track-duration.patch

    export PKG_CONFIG_LIBDIR="/usr/lib/aarch64-linux-gnu/pkgconfig:/usr/share/pkgconfig"
    export CC="aarch64-linux-gnu-gcc"
    export CFLAGS="-O3 -mcpu=cortex-a72+crc+simd -ftree-vectorize -fPIC -frecord-gcc-switches"
    export LDFLAGS="-Wl,--as-needed -Wl,--gc-sections -Wl,-O1"

    ./configure \
      --host=aarch64-linux-gnu \
      --prefix=/usr \
      --mandir=/usr/share/man \
      --sysconfdir=/etc \
      --localstatedir=/var \
      --libexecdir=/usr/libexec \
      --enable-library \
      --enable-deprecated \
      --enable-pie \
      --enable-threads \
      --enable-systemd \
      --with-systemdsystemunitdir=/usr/lib/systemd/system \
      --with-systemduserunitdir=/usr/lib/systemd/user \
      --with-udevdir=/usr/lib/udev \
      --disable-cups \
      --disable-mesh \
      --disable-manpages

    make -j"$(nproc)"
    rm -rf /out/usr /out/etc /out/var
    DESTDIR=/out make install
    find /out -type f \( -executable -o -name "*.so*" \) -exec aarch64-linux-gnu-strip --strip-unneeded {} + 2>/dev/null || true

    bt_bin="/out/usr/libexec/bluetooth/bluetoothd"
    file_out="$(aarch64-linux-gnu-readelf -h "${bt_bin}")"
    grep -q "AArch64" <<<"${file_out}"
    if aarch64-linux-gnu-objdump -T "${bt_bin}" | grep -qE "GLIBC_2\.(4[2-9]|[5-9][0-9])"; then
      echo "ERROR: bluetoothd references GLIBC > 2.41!" >&2
      exit 1
    fi
  '

echo "[bluez] Built OK: ${OUT_DIR}/usr/libexec/bluetooth/bluetoothd"
if [[ "${BUILD_ONLY}" == "1" ]]; then
  exit 0
fi

if [[ "${BLUETOOTH_ONLY}" == "1" ]]; then
  REMOTE_TMP="/tmp/bluetoothd.$$"
  scp -q "${OUT_DIR}/usr/libexec/bluetooth/bluetoothd" "${REMOTE_HOST}:${REMOTE_TMP}"
  ssh "${REMOTE_HOST}" bash -s -- "${REMOTE_TMP}" <<'EOF'
set -euo pipefail
REMOTE_TMP="$1"
restart_bluetooth() {
  systemctl start bluetooth.service
  systemctl start bluealsa.service || true
  systemctl start bt-manager.service || true
  systemctl start bluealsa-aplay.service || true
}
trap restart_bluetooth EXIT
systemctl stop bluetooth.service || true
if [[ -f /usr/libexec/bluetooth/bluetoothd && ! -f /usr/libexec/bluetooth/bluetoothd.bak ]]; then
  cp -a /usr/libexec/bluetooth/bluetoothd /usr/libexec/bluetooth/bluetoothd.bak
fi
install -m 755 "${REMOTE_TMP}" /usr/libexec/bluetooth/bluetoothd
rm -f "${REMOTE_TMP}"
trap - EXIT
restart_bluetooth
EOF
else
  (
    cd "${OUT_DIR}"
    tar -cf - usr/libexec/bluetooth usr/bin usr/lib/libbluetooth.so* usr/lib/pkgconfig/bluez.pc
  ) | ssh "${REMOTE_HOST}" '
    set -euo pipefail
    restart_bluetooth() {
      systemctl start bluetooth.service
      systemctl start bluealsa.service || true
      systemctl start bt-manager.service || true
      systemctl start bluealsa-aplay.service || true
    }
    trap restart_bluetooth EXIT
    systemctl stop bluetooth.service || true
    if [[ -f /usr/libexec/bluetooth/bluetoothd && ! -f /usr/libexec/bluetooth/bluetoothd.bak ]]; then
      cp -a /usr/libexec/bluetooth/bluetoothd /usr/libexec/bluetooth/bluetoothd.bak
    fi
    tar -C / -xf -
    cp -a /usr/lib/libbluetooth.so* /usr/lib/aarch64-linux-gnu/
    mkdir -p /usr/lib/aarch64-linux-gnu/pkgconfig
    cp -a /usr/lib/pkgconfig/bluez.pc /usr/lib/aarch64-linux-gnu/pkgconfig/
    ldconfig
    trap - EXIT
    restart_bluetooth
  '
fi

ssh "${REMOTE_HOST}" '
  systemctl status bluetooth.service --no-pager -l | head -n 12
  echo ""
  echo "[bluez] Dependent BT stack status:"
  for svc in bluealsa.service bluealsa-aplay.service bt-manager.service; do
    printf "  %-24s %s\n" "${svc}" "$(systemctl is-active "${svc}" 2>/dev/null || true)"
  done
'

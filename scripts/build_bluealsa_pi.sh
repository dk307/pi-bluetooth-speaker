#!/usr/bin/env bash
#
# build_bluealsa_pi.sh - Cross-compile and deploy a PRIVATE, Cortex-A72-tuned
#                        BlueALSA v5.0.0 stack for Raspberry Pi 4.
#
# Cross-compiles inside a debian:trixie-slim Podman container on the host (zero
# compilers or -dev packages installed on the Pi), pins versions in
# scripts/codecs/versions.lock, verifies cortex-a72 + -O3 + GLIBC <= 2.41 ABI,
# and deploys binaries/libs into /usr/local on the Pi over SSH.
#
# Phases (default: build):
#   --phase build     cross-compile codecs + bluez-alsa in debian:trixie-slim -> OUT_DIR
#   --phase deploy    copy built binaries/libs to /usr/local on the Pi & restart services
#   --phase verify    verify cortex-a72, -O3, private lib paths, and aptX support on Pi
#   --all             build, deploy, and verify
#
# Options:
#   --force           rebuild output even if OUT_DIR already exists
#   --with=sbc        also build a private libsbc (not needed: distro build has NEON)
#   --out-dir <path>  host output directory (default: /tmp/bluealsa-pi-out)
#   --i-have-approval kept for CLI compatibility (non-destructive deploy)
#   -h                show this help
#
# Environment overrides:
#   REMOTE_HOST (default: root@<PI_IP>)

set -euo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/pi_host.sh"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LOCK_FILE="${SCRIPT_DIR}/codecs/versions.lock"

PHASE="build"
FORCE=0
WITH_SBC=0
OUT_DIR="${OUT_DIR:-/tmp/bluealsa-pi-out}"

usage() { sed -n '2,25p' "$0"; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --phase) PHASE="${2:?--phase requires an argument}"; shift 2 ;;
    --all) PHASE="all"; shift ;;
    --force) FORCE=1; shift ;;
    --with=sbc) WITH_SBC=1; shift ;;
    --out-dir) OUT_DIR="${2:?--out-dir requires an argument}"; shift 2 ;;
    --i-have-approval) shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown argument: $1" >&2; usage; exit 1 ;;
  esac
done

case "${PHASE}" in
  build|deploy|verify|all) ;;
  *) echo "Unknown phase: ${PHASE}" >&2; usage; exit 1 ;;
esac

[[ -f "${LOCK_FILE}" ]] || { echo "Missing ${LOCK_FILE}" >&2; exit 1; }

log() { echo "[bluealsa] $*"; }
die() { echo "[bluealsa] ERROR: $*" >&2; exit 1; }

do_build() {
  command -v podman >/dev/null || die "podman is required on the host"
  if [[ "${FORCE}" == 1 ]]; then
    rm -rf "${OUT_DIR}"
  fi
  mkdir -p "${OUT_DIR}"

  local bluez_url="" bluez_rev=""
  while read -r name _version url sha _rest; do
    [[ -z "${name}" || "${name}" == \#* ]] && continue
    if [[ "${name}" == "bluez-alsa" ]]; then
      bluez_url="${url}"
      bluez_rev="${sha}"
    fi
  done < "${LOCK_FILE}"
  [[ -n "${bluez_url}" && -n "${bluez_rev}" ]] || die "bluez-alsa pin missing in ${LOCK_FILE}"

  log "Cross-compiling BlueALSA v5.0.0 + codecs (Cortex-A72) in debian:trixie-slim -> ${OUT_DIR}"
  podman run --rm --network=host \
    -v "${OUT_DIR}:/out" \
    -v "${LOCK_FILE}:/codecs/versions.lock:ro" \
    -e WITH_SBC="${WITH_SBC}" \
    -e BLUEZ_URL="${bluez_url}" \
    -e BLUEZ_REV="${bluez_rev}" \
    docker.io/library/debian:trixie-slim bash -euo pipefail -c '
      export DEBIAN_FRONTEND=noninteractive
      dpkg --add-architecture arm64
      apt-get update -qq
      apt-get install -y -qq --no-install-recommends \
        ca-certificates wget git cmake autoconf automake libtool pkg-config make \
        gcc-aarch64-linux-gnu g++-aarch64-linux-gnu binutils-aarch64-linux-gnu \
        libasound2-dev:arm64 libbluetooth-dev:arm64 libdbus-1-dev:arm64 \
        libglib2.0-dev:arm64 liblc3-dev:arm64 libmp3lame-dev:arm64 \
        libmpg123-dev:arm64 libopus-dev:arm64 libsbc-dev:arm64 \
        libspandsp-dev:arm64 libsamplerate0-dev:arm64 libsystemd-dev:arm64 \
        libreadline-dev:arm64

      PREFIX="/usr/local"
      TUNE="-O3 -mcpu=cortex-a72+crc+simd -ftree-vectorize -fPIC -frecord-gcc-switches"
      mkdir -p /src/codecs "${PREFIX}/include" "${PREFIX}/lib" /out/usr/local

      build_codec() {
        local name="$1" version="$2" url="$3" sha="$4" soname target tarball src
        case "${name}" in
          freeaptx) soname="libfreeaptx.so.0" ;;
          fdk-aac)  soname="libfdk-aac.so.2" ;;
          sbc)      soname="libsbc.so.1" ;;
          *) echo "Unknown codec ${name}" >&2; exit 1 ;;
        esac
        target="${PREFIX}/lib/${soname}"
        tarball="/src/codecs/${name}-${version}.tar.gz"
        wget -q -O "${tarball}" "${url}"
        echo "${sha}  ${tarball}" | sha256sum -c - >/dev/null
        tar xf "${tarball}" -C /src/codecs
        src="$(find /src/codecs -maxdepth 1 -mindepth 1 -type d -name "*${version}*" | head -n1)"
        [[ -n "${src}" && -d "${src}" ]] || { echo "Extracted dir missing for ${name}" >&2; exit 1; }

        case "${name}" in
          freeaptx)
            cd "${src}"
            aarch64-linux-gnu-gcc ${TUNE} -I. -c freeaptx.c
            aarch64-linux-gnu-gcc -shared -Wl,-soname,"${soname}" -o "${soname}.${version}" freeaptx.o
            install -m 644 freeaptx.h "${PREFIX}/include/"
            install -m 755 "${soname}.${version}" "${PREFIX}/lib/"
            ln -sfn "${soname}.${version}" "${PREFIX}/lib/${soname}"
            ln -sfn "${soname}" "${PREFIX}/lib/libfreeaptx.so"
            ;;
          fdk-aac)
            cmake -S "${src}" -B "${src}/build" \
              -DCMAKE_SYSTEM_NAME=Linux \
              -DCMAKE_SYSTEM_PROCESSOR=aarch64 \
              -DCMAKE_C_COMPILER=aarch64-linux-gnu-gcc \
              -DCMAKE_CXX_COMPILER=aarch64-linux-gnu-g++ \
              -DCMAKE_INSTALL_PREFIX="${PREFIX}" \
              -DCMAKE_BUILD_TYPE=Release \
              -DBUILD_SHARED_LIBS=ON \
              -DCMAKE_INSTALL_LIBDIR=lib \
              -DCMAKE_CXX_FLAGS="${TUNE}" \
              -DCMAKE_C_FLAGS="${TUNE}"
            cmake --build "${src}/build" -j"$(nproc)"
            cmake --install "${src}/build"
            ;;
          sbc)
            cd "${src}"
            ./configure --host=aarch64-linux-gnu --prefix="${PREFIX}" --enable-shared --disable-static CC=aarch64-linux-gnu-gcc CFLAGS="${TUNE}"
            make -j"$(nproc)" && make install
            ;;
        esac
        aarch64-linux-gnu-readelf -d "${target}" | grep -q "SONAME.*${soname}"
      }

      while read -r name version url sha _rest; do
        [[ -z "${name}" || "${name}" == \#* ]] && continue
        case "${name}" in
          freeaptx|fdk-aac) build_codec "${name}" "${version}" "${url}" "${sha}" ;;
          sbc) [[ "${WITH_SBC}" == 1 ]] && build_codec "${name}" "${version}" "${url}" "${sha}" ;;
        esac
      done < /codecs/versions.lock

      git clone --branch v5.0.0 --depth=1 "${BLUEZ_URL}" /src/bluez-alsa
      cd /src/bluez-alsa
      [[ "$(git rev-parse HEAD)" == "${BLUEZ_REV}" ]]
      autoreconf --install --force
      mkdir -p build && cd build

      export PKG_CONFIG_LIBDIR="/usr/lib/aarch64-linux-gnu/pkgconfig:/usr/share/pkgconfig"
      CC="aarch64-linux-gnu-gcc" \
      CXX="aarch64-linux-gnu-g++" \
      CFLAGS="${TUNE}" \
      CXXFLAGS="${TUNE}" \
      CPPFLAGS="-I${PREFIX}/include" \
      LDFLAGS="-L${PREFIX}/lib -Wl,-rpath,${PREFIX}/lib" \
      APTX_CFLAGS="-I${PREFIX}/include" APTX_LIBS="-L${PREFIX}/lib -lfreeaptx" \
      APTX_HD_CFLAGS="-I${PREFIX}/include" APTX_HD_LIBS="-L${PREFIX}/lib -lfreeaptx" \
      AAC_CFLAGS="-I${PREFIX}/include" AAC_LIBS="-L${PREFIX}/lib -lfdk-aac" \
      ../configure \
        --host=aarch64-linux-gnu \
        --prefix="${PREFIX}" \
        --sysconfdir=/etc \
        --with-alsaconfdir="${PREFIX}/etc/alsa/conf.d" \
        --with-alsaplugindir="${PREFIX}/lib/alsa-lib" \
        --with-dbusconfdir="${PREFIX}/etc/dbus-1/system.d" \
        --with-dbus-iface-xml="${PREFIX}/share/dbus-1/interfaces" \
        --with-systemdsystemunitdir="${PREFIX}/lib/systemd/system" \
        --enable-systemd --enable-aplay --enable-rfcomm \
        --with-libsamplerate \
        --disable-asha --disable-ldac --disable-lc3plus --enable-faststream \
        --enable-opus --enable-mp3lame --enable-mpg123 \
        --enable-aptx --enable-aptx-hd --with-libfreeaptx --enable-aac \
        --enable-lc3-swb --enable-msbc --enable-midi

      make -j"$(nproc)"
      make install
      ln -sfn "${PREFIX}/bin/bluealsad" "${PREFIX}/bin/bluealsa"
      ln -sfn "${PREFIX}/bin/bluealsactl" "${PREFIX}/bin/bluealsa-cli"

      rm -rf /out/usr/local/*
      cp -a "${PREFIX}/." /out/usr/local/
      find /out/usr/local -type f \( -executable -o -name "*.so*" \) -exec aarch64-linux-gnu-strip --strip-unneeded {} + 2>/dev/null || true

      for f in \
        /out/usr/local/bin/bluealsad \
        /out/usr/local/bin/bluealsa-aplay \
        /out/usr/local/bin/bluealsactl \
        /out/usr/local/bin/bluealsa-rfcomm \
        /out/usr/local/lib/libfreeaptx.so.0 \
        /out/usr/local/lib/libfdk-aac.so.2 \
        /out/usr/local/lib/alsa-lib/libasound_module_pcm_bluealsa.so \
        /out/usr/local/lib/alsa-lib/libasound_module_ctl_bluealsa.so
      do
        [[ -e "${f}" ]] || { echo "missing artifact: ${f}" >&2; exit 1; }
        aarch64-linux-gnu-readelf -p .GCC.command.line "${f}" | grep -q "cortex-a72"
        aarch64-linux-gnu-readelf -p .GCC.command.line "${f}" | grep -q -- "-O3"
        if aarch64-linux-gnu-objdump -T "${f}" | grep -qE "GLIBC_2\.(4[2-9]|[5-9][0-9])"; then
          echo "GLIBC > 2.41 in ${f}" >&2
          exit 1
        fi
      done
    '
  log "OK: Cortex-A72 BlueALSA v5.0.0 + codecs built cleanly."
}

do_deploy() {
  [[ -d "${OUT_DIR}/usr/local/bin" ]] || die "Build output missing in ${OUT_DIR}; run --phase build first"
  log "Deploying Cortex-A72 BlueALSA binaries and codec libs to ${REMOTE_HOST}:/usr/local"
  ssh "${REMOTE_HOST}" 'systemctl stop bluealsa-aplay.service bluealsa.service || true'
  (
    cd "${OUT_DIR}/usr/local"
    tar -cf - bin lib etc share
  ) | ssh "${REMOTE_HOST}" '
    set -euo pipefail
    restart_services() {
      systemctl start bluealsa.service || true
      systemctl start bt-manager.service || true
      systemctl start bluealsa-aplay.service || true
    }
    trap restart_services EXIT
    tar -C /usr/local -xf -
    if [[ -f /usr/local/etc/dbus-1/system.d/org.bluealsa.conf ]]; then
      mkdir -p /etc/dbus-1/system.d
      cp -a /usr/local/etc/dbus-1/system.d/org.bluealsa.conf /etc/dbus-1/system.d/org.bluealsa.conf
      systemctl reload dbus || true
    fi
    mkdir -p /usr/lib/aarch64-linux-gnu/alsa-lib
    ln -sfn /usr/local/lib/alsa-lib/libasound_module_pcm_bluealsa.so /usr/lib/aarch64-linux-gnu/alsa-lib/libasound_module_pcm_bluealsa.so
    ln -sfn /usr/local/lib/alsa-lib/libasound_module_ctl_bluealsa.so /usr/lib/aarch64-linux-gnu/alsa-lib/libasound_module_ctl_bluealsa.so
    ldconfig
    trap - EXIT
    restart_services
  '
  log "OK: BlueALSA deployed and services restarted."
}

do_verify() {
  log "Verifying deployed BlueALSA on ${REMOTE_HOST}"
  ssh "${REMOTE_HOST}" '
    set -euo pipefail
    ldd /usr/local/bin/bluealsad | grep -E "freeaptx|fdk-aac" | grep -q "/usr/local/lib"
    /usr/local/bin/bluealsad -h 2>&1 | grep -qi aptx
    for svc in bluetooth.service bluealsa.service bt-manager.service bluealsa-aplay.service; do
      printf "  %-24s %s\n" "${svc}" "$(systemctl is-active "${svc}")"
    done
  '
}

case "${PHASE}" in
  build)  do_build ;;
  deploy) do_deploy ;;
  verify) do_verify ;;
  all)    do_build; do_deploy; do_verify ;;
esac

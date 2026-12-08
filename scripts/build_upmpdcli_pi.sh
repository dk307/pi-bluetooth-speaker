#!/usr/bin/env bash
#
# build_upmpdcli_pi.sh - Cross-compile and deploy upmpdcli v1.10.1 for Raspberry Pi 4.
#
# Fetches a pinned Debian 13 Trixie arm64 sysroot, builds libnpupnp 6.3.1,
# libupnpp 1.0.4, and upmpdcli 1.10.1 with Cortex-A72 tuning via Meson + Ninja,
# verifies ELF/GLIBC/GLIBCXX/DT_NEEDED ABI compatibility, and (with
# --phase apply --i-have-approval) installs strictly to /usr/local/bin/upmpdcli,
# installs missing runtime libraries via apt, installs the /usr/local/share/upmpdcli
# data files (device/service descriptions, SCPDs, icon, radio_scripts, plugin code),
# installs plugin Python dependencies system-wide (pip3 --break-system-packages),
# and starts upmpdcli.service.
#
# Phases (default: preflight, sysroot, build, verify):
#   preflight  verify host tools, sysroot list, and baseline templates
#   sysroot    fetch, SHA-256-verify, and extract pinned Trixie arm64 .debs
#   build      download + pin-verify sources, cross-compile via Meson + Ninja
#   verify     ABI gate: aarch64 ELF, GLIBC <= 2.41, GLIBCXX <= 3.4.33, NEEDEDs
#   plugins    install plugin Python dependencies on the Pi (REQUIRES --i-have-approval)
#   apply      plugins + install runtime deps, /usr/local/bin/upmpdcli + config + unit,
#              the /usr/local/share/upmpdcli data files (device/service descriptions,
#              SCPDs, icon, protocolinfo, radio_scripts, cdplugins) and start
#              upmpdcli.service (REQUIRES --i-have-approval)
#   all        preflight + sysroot + build + verify + plugins + apply
#
# Usage:
#   scripts/build_upmpdcli_pi.sh
#   scripts/build_upmpdcli_pi.sh --phase build
#   scripts/build_upmpdcli_pi.sh --phase plugins --i-have-approval --plugins radio-browser,radio-paradise
#   scripts/build_upmpdcli_pi.sh --phase apply --i-have-approval
#   scripts/build_upmpdcli_pi.sh --all --i-have-approval --plugins radio-browser,radio-paradise
#
# Environment overrides:
#   REMOTE_HOST (default: root@<PI_IP>)
#   BUILD_DIR   (default: /tmp/upmpdcli-build-pi)
#   FORCE       (default: 0; set 1 to re-download sysroot .debs and sources)
#   PLUGINS     (comma-separated subset of: tidal,qobuz,subsonic,radio-browser,
#                radio-paradise,bbc,hra,upradios,uprcl; default: radio-browser,radio-paradise.
#                Names must match the upstream cdplugins/ directory name.)

set -euo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/pi_host.sh"
BUILD_DIR="${BUILD_DIR:-/tmp/upmpdcli-build-pi}"
SYSROOT="${BUILD_DIR}/sysroot"
DEB_DIR="${BUILD_DIR}/debs"
SRC_DIR="${BUILD_DIR}/src"
MESON_BUILD="${BUILD_DIR}/build"
CROSS_FILE="${BUILD_DIR}/aarch64-trixie-cross.ini"
BIN_PATH="${MESON_BUILD}/upmpdcli"
FORCE="${FORCE:-0}"

# Bounded downloads: a stalled mirror must fail loudly (retry a few times,
# then die) instead of hanging the build pipeline indefinitely.
CURL_FETCH=(curl -fsSL --connect-timeout 20 --max-time 900 --retry 3 --retry-delay 3)
# Default matches the radio plugins enabled in baseline/etc/upmpdcli.conf.
PLUGINS="${PLUGINS:-radio-browser,radio-paradise}"

# Version pins (from https://www.lesbonscomptes.com/upmpdcli/pages/downloads.html)
LIBNPUPNP_VERSION="6.3.1"
LIBNPUPNP_URL="https://www.lesbonscomptes.com/upmpdcli/downloads/libnpupnp-6.3.1.tar.gz"
LIBNPUPNP_SHA256="1e6271dd2e641a5b095d994be6976031e5f6b32a22df3bb1988636f51b0f52b7"

LIBUPNPP_VERSION="1.0.4"
LIBUPNPP_URL="https://www.lesbonscomptes.com/upmpdcli/downloads/libupnpp-1.0.4.tar.gz"
LIBUPNPP_SHA256="4738a19be51c09bd59a26b28e305172e2052c0e970b2fad92320a2d7cf1157c5"

UPMPDCLI_VERSION="1.10.1"
UPMPDCLI_URL="https://www.lesbonscomptes.com/upmpdcli/downloads/upmpdcli-1.10.1.tar.gz"
UPMPDCLI_SHA256="15bc3cd9b4db4dc540d9e106031ba476a57310be254fc7d0f01b2b1ccd065b44"

# Plugin Python package requirements (installed on the target with
# `pip3 install --break-system-packages`, needed because Debian Trixie marks
# the system Python as externally managed and plugins run system python3).
# Key MUST be the upstream cdplugins/ directory name (validation whitelist).
# Format: plugin_name|pip_packages   ("" = self-contained, no third-party deps)
# Versions are pinned for the packages the appliance actually ships, matching
# the SHA-256 pinning used for the sysroot .debs and source tarballs. EVERY
# entry carries its full transitive closure - resolved host-side with
#   pip install --dry-run --ignore-installed --report - <spec>
# and transcribed verbatim - so a re-run cannot silently change what executes
# on the device, for plugins this appliance ships or not: a future maintainer
# enabling qobuz/bbc/hra must not inherit whatever PyPI serves that day, and
# a floating transitive dep (tidalapi alone drags in 12) is the same
# reproducibility hole as a floating direct one. PyPI files are immutable per
# version, so an exact pin fixes the bytes.
declare -A PLUGIN_PIP_PKGS=(
    ["tidal"]="tidalapi==0.8.11 isodate==0.7.2 mpegdash==0.4.1 pyaes==1.6.1 python-dateutil==2.9.0.post0 ratelimit==2.2.1 requests==2.34.2 charset-normalizer==3.5.3 idna==3.20 typing_extensions==4.16.0 urllib3==2.8.0 certifi==2026.11.20 six==1.17.0"
    ["qobuz"]="requests==2.34.2 charset-normalizer==3.5.3 idna==3.20 urllib3==2.8.0 certifi==2026.11.20"
    ["subsonic"]="subsonic-connector==0.3.10b3 py-sonic==1.0.2"
    ["radio-browser"]="pyradios==2.1.1 httpx==0.29.0 httpcore==1.0.9 anyio==4.16.0 h11==0.16.0 idna==3.20 certifi==2026.11.20 typing_extensions==4.16.0"
    ["radio-paradise"]=""
    ["bbc"]="requests==2.34.2 charset-normalizer==3.5.3 idna==3.20 urllib3==2.8.0 certifi==2026.11.20"
    ["upradios"]=""
    ["uprcl"]=""
    ["hra"]="requests==2.34.2 charset-normalizer==3.5.3 idna==3.20 urllib3==2.8.0 certifi==2026.11.20"
)

# Private libraries this script ships to /usr/local/lib, as
# <real-file>:<SONAME>. An explicit list, never a glob: `libupnpp.so*` stages
# whatever the sysroot happens to contain (a stale second soname from a
# partial rebuild, dev-only links) and copies it unexamined, while
# verify_binary asserts one specific soname - the two could silently drift.
# A libupnpp/libnpupnp version bump must edit this list (and the DT_NEEDED
# assertion) deliberately; phase_apply cross-checks each file's real SONAME
# against it, so a forgotten update dies instead of deploying.
PRIVATE_LIBS=(
  "libupnpp.so.1.0.4:libupnpp.so.17"
  "libnpupnp.so.13.3.2:libnpupnp.so.13"
)

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
SYSROOT_LIST="${SCRIPT_DIR}/sysroot_upmpdcli_trixie_arm64.list"
CONF_FILE="${REPO_ROOT}/baseline/etc/upmpdcli.conf"
UNIT_FILE="${REPO_ROOT}/baseline/etc/systemd/system/upmpdcli.service"

PHASE="default"
APPROVAL=0

usage() { sed -n '2,39p' "$0"; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --phase)
      [[ $# -ge 2 ]] || { echo "--phase needs a value" >&2; exit 1; }
      PHASE="$2"; shift 2 ;;
    --all) PHASE="all"; shift ;;
    --force) FORCE=1; shift ;;
    --i-have-approval) APPROVAL=1; shift ;;
    --plugins)
      [[ $# -ge 2 ]] || { echo "--plugins needs a value" >&2; exit 1; }
      PLUGINS="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 1 ;;
  esac
done

case "${PHASE}" in
  default|preflight|sysroot|build|verify|plugins|apply|all) ;;
  *) echo "Invalid phase: ${PHASE}" >&2; exit 1 ;;
esac

if [[ "${PHASE}" == "apply" || "${PHASE}" == "plugins" || "${PHASE}" == "all" ]] && [[ "${APPROVAL}" != 1 ]]; then
  echo "[upmpdcli] Refusing ${PHASE} phase without --i-have-approval. No Pi changes made." >&2
  exit 1
fi

log() { printf '[upmpdcli] %s\n' "$*" >&2; }
die() { echo "[upmpdcli] ERROR: $*" >&2; exit 1; }

# Validate --plugins ONCE, before any consumer: the consistency gate
# (apply/plugins/all dispatch) parses this list before phase_plugins would
# have reached its own check, so the charset gate cannot live inside
# phase_plugins alone - validation must precede first use.
if [[ -n "${PLUGINS}" ]]; then
  [[ "${PLUGINS}" =~ ^[A-Za-z0-9,_-]+$ ]] || die "unsafe --plugins value: ${PLUGINS}"
fi

# Shared binary verification - returns 0 on success, exits on failure
verify_binary() {
  local bin_path="${1:-${BIN_PATH}}"
  [[ -f "${bin_path}" ]] || die "Binary not found: ${bin_path} (run --phase build first)"

  local file_out
  file_out="$(file "${bin_path}")"
  grep -q 'ARM aarch64' <<<"${file_out}" || die "Unexpected ELF arch: ${file_out}"

  local objdump_out
  objdump_out="$(aarch64-linux-gnu-objdump -T "${bin_path}")"
  if grep -qE 'GLIBC_2\.(4[2-9]|[5-9][0-9])' <<<"${objdump_out}"; then
    grep -E 'GLIBC_2\.(4[2-9]|[5-9][0-9])' <<<"${objdump_out}" >&2
    die "Binary references GLIBC > 2.41 symbols (Pi runs Debian 13 Trixie glibc 2.41)"
  fi
  if grep -qE 'GLIBCXX_3\.4\.(3[4-9]|[4-9][0-9])' <<<"${objdump_out}"; then
    grep -E 'GLIBCXX_3\.4\.(3[4-9]|[4-9][0-9])' <<<"${objdump_out}" >&2
    die "Binary references GLIBCXX > 3.4.33 symbols (Pi libstdc++6 max is GLIBCXX_3.4.33)"
  fi

  local -a needed=()
  mapfile -t needed < <(aarch64-linux-gnu-objdump -p "${bin_path}" | awk '/NEEDED/ {print $2}')
  [[ ${#needed[@]} -gt 0 ]] || die "No DT_NEEDED entries found in ${bin_path}"

  # Verify critical dependencies are dynamically linked
  # Note: libnpupnp is a transitive dependency via libupnpp, not directly linked
  printf '%s\n' "${needed[@]}" | grep -qx 'libupnpp.so.17' \
    || die "Expected dynamic libupnpp.so.17 in DT_NEEDED (got: ${needed[*]})"
  printf '%s\n' "${needed[@]}" | grep -qx 'libcurl.so.4' \
    || die "Expected dynamic libcurl.so.4 in DT_NEEDED (got: ${needed[*]})"
  printf '%s\n' "${needed[@]}" | grep -qx 'libmicrohttpd.so.12' \
    || die "Expected dynamic libmicrohttpd.so.12 in DT_NEEDED (got: ${needed[*]})"
  printf '%s\n' "${needed[@]}" | grep -qx 'libjsoncpp.so.26' \
    || die "Expected dynamic libjsoncpp.so.26 in DT_NEEDED (got: ${needed[*]})"
  printf '%s\n' "${needed[@]}" | grep -qx 'libmpdclient.so.2' \
    || die "Expected dynamic libmpdclient.so.2 in DT_NEEDED (got: ${needed[*]})"

  # Every private soname the binary needs must be one this script actually
  # installs (PRIVATE_LIBS): the explicit libupnpp.so.17 assertion above could
  # otherwise pass while a future DT_NEEDED has no staged/installed provider,
  # which only surfaces as a linker error on the Pi.
  local needed_priv priv_pair priv_satisfied
  for needed_priv in "${needed[@]}"; do
    case "${needed_priv}" in
      libupnpp.so*|libnpupnp.so*)
        priv_satisfied=0
        for priv_pair in "${PRIVATE_LIBS[@]}"; do
          if [[ "${needed_priv}" == "${priv_pair##*:}" ]]; then
            priv_satisfied=1
            break
          fi
        done
        if [[ "${priv_satisfied}" != 1 ]]; then
          die "binary needs ${needed_priv} but PRIVATE_LIBS installs no such soname (known: ${PRIVATE_LIBS[*]})"
        fi
        ;;
    esac
  done

  log "DT_NEEDED libraries: ${needed[*]}"
  log "Local ABI verification passed (aarch64, GLIBC <= 2.41, GLIBCXX <= 3.4.33)"
}

verify_sysroot_pc() {
  local pc missing=()
  for pc in libcurl libmicrohttpd jsoncpp libmpdclient expat; do
    [[ -f "${SYSROOT}/usr/lib/aarch64-linux-gnu/pkgconfig/${pc}.pc" ]] \
      || missing+=("${pc}.pc")
  done
  if [[ ${#missing[@]} -gt 0 ]]; then
    die "sysroot pkg-config files missing (run --phase sysroot first): ${missing[*]}"
  fi
}

phase_preflight() {
  local tool
  # git and jq are not used by this script - requiring them would abort
  # preflight (and with it every phase) on a host that could build fine.
  for tool in meson ninja aarch64-linux-gnu-gcc aarch64-linux-gnu-g++ \
              aarch64-linux-gnu-ar aarch64-linux-gnu-strip \
              aarch64-linux-gnu-objdump pkg-config dpkg-deb curl \
              file sha256sum ssh scp; do
    command -v "${tool}" >/dev/null 2>&1 || die "missing host tool: ${tool}"
  done

  [[ -f "${SYSROOT_LIST}" ]] || die "missing sysroot list: ${SYSROOT_LIST}"
  [[ -f "${CONF_FILE}" ]] || die "missing upmpdcli.conf template: ${CONF_FILE}"
  [[ -f "${UNIT_FILE}" ]] || die "missing upmpdcli.service unit: ${UNIT_FILE}"
  log "preflight OK"
}

phase_sysroot() {
  mkdir -p "${SYSROOT}" "${DEB_DIR}"
  local name version url sha deb deb_tmp
  while IFS=$'\t' read -r name version url sha; do
    [[ -z "${name}" || "${name}" == \#* ]] && continue
    deb="${DEB_DIR}/${name}_${version}_arm64.deb"
    if [[ -f "${deb}" && "${FORCE}" != 1 ]] && echo "${sha}  ${deb}" | sha256sum -c - >/dev/null 2>&1; then
      log "deb ${name} ${version}: cached (SHA-256 verified)"
    else
      log "fetching ${name} ${version}"
      deb_tmp="${deb}.tmp"
      rm -f "${deb_tmp}"
      if ! "${CURL_FETCH[@]}" -o "${deb_tmp}" "${url}"; then
        rm -f "${deb_tmp}"
        die "download failed: ${url}"
      fi
      if ! echo "${sha}  ${deb_tmp}" | sha256sum -c - >/dev/null; then
        rm -f "${deb_tmp}"
        die "SHA-256 mismatch for ${name} ${version}"
      fi
      mv -f "${deb_tmp}" "${deb}"
    fi
    dpkg-deb -x "${deb}" "${SYSROOT}"
  done < "${SYSROOT_LIST}"

  # Merged-usr: sysroot libc.so/libm.so scripts reference /lib/... paths.
  if [[ ! -e "${SYSROOT}/lib" ]]; then
    ln -s usr/lib "${SYSROOT}/lib"
  fi
  # Strip static-only Requires.private/Libs.private from libcurl.pc so pkg-config
  # resolves dynamic -lcurl without requiring static transitive .pc files.
  local curl_pc="${SYSROOT}/usr/lib/aarch64-linux-gnu/pkgconfig/libcurl.pc"
  if [[ -f "${curl_pc}" ]]; then
    sed -i -E '/^(Requires|Libs)\.private:/d' "${curl_pc}"
  fi
  verify_sysroot_pc
  PKG_CONFIG_SYSROOT_DIR="${SYSROOT}" \
  PKG_CONFIG_LIBDIR="${SYSROOT}/usr/lib/aarch64-linux-gnu/pkgconfig:${SYSROOT}/usr/share/pkgconfig" \
    pkg-config --modversion libcurl >/dev/null || die "pkg-config failed for libcurl in sysroot"
  log "sysroot ready at ${SYSROOT}"
}

write_cross_file() {
  local pc_libdir="${SYSROOT}/usr/lib/aarch64-linux-gnu/pkgconfig:${SYSROOT}/usr/share/pkgconfig:${SYSROOT}/usr/local/lib/pkgconfig"
  cat > "${CROSS_FILE}" <<EOF
[binaries]
c = 'aarch64-linux-gnu-gcc'
cpp = 'aarch64-linux-gnu-g++'
ar = 'aarch64-linux-gnu-ar'
strip = 'aarch64-linux-gnu-strip'
pkg-config = 'pkg-config'

[built-in options]
c_args = ['-O3', '-mcpu=cortex-a72+crc+simd', '-ftree-vectorize', '--sysroot=${SYSROOT}']
cpp_args = ['-O3', '-mcpu=cortex-a72+crc+simd', '-ftree-vectorize', '--sysroot=${SYSROOT}']
c_link_args = ['--sysroot=${SYSROOT}', '-Wl,--as-needed', '-Wl,--gc-sections', '-Wl,-O1', '-Wl,--allow-shlib-undefined', '-Wl,--wrap=log10f', '-Wl,-rpath-link,${SYSROOT}/usr/lib/aarch64-linux-gnu', '-Wl,-rpath-link,${SYSROOT}/lib/aarch64-linux-gnu']
cpp_link_args = ['--sysroot=${SYSROOT}', '-Wl,--as-needed', '-Wl,--gc-sections', '-Wl,-O1', '-Wl,--allow-shlib-undefined', '-Wl,--wrap=log10f', '-Wl,-rpath-link,${SYSROOT}/usr/lib/aarch64-linux-gnu', '-Wl,-rpath-link,${SYSROOT}/lib/aarch64-linux-gnu']

[properties]
sys_root = '${SYSROOT}'
pkg_config_libdir = '${pc_libdir}'

[host_machine]
system = 'linux'
cpu_family = 'aarch64'
cpu = 'cortex-a72'
endian = 'little'
EOF
}

download_and_verify() {
  local name="$1" version="$2" url="$3" sha256="$4" dest_dir="$5"
  local tarball="${dest_dir}/${name}-${version}.tar.gz"
  local tarball_tmp="${tarball}.tmp"

  if [[ -f "${tarball}" && "${FORCE}" != 1 ]] && echo "${sha256}  ${tarball}" | sha256sum -c - >/dev/null 2>&1; then
    log "${name} ${version}: cached (SHA-256 verified)"
  else
    log "fetching ${name} ${version}"
    rm -f "${tarball_tmp}"
    if ! "${CURL_FETCH[@]}" -o "${tarball_tmp}" "${url}"; then
      rm -f "${tarball_tmp}"
      die "download failed: ${url}"
    fi
    if ! echo "${sha256}  ${tarball_tmp}" | sha256sum -c - >/dev/null; then
      rm -f "${tarball_tmp}"
      die "SHA-256 mismatch for ${name} ${version}"
    fi
    mv -f "${tarball_tmp}" "${tarball}"
  fi
  echo "${tarball}"
}

extract_source() {
  local tarball="$1" dest_dir="$2" name="$3" version="$4"
  local marker="${dest_dir}/.${name}-${version}.extracted"
  local sha prev_sha="" prev_dir="" src_dir

  sha="$(sha256sum "${tarball}" | awk '{print $1}')"
  if [[ -f "${marker}" ]]; then
    prev_sha="$(sed -n '1p' "${marker}")"
    prev_dir="$(sed -n '2p' "${marker}")"
  fi

  # The marker records WHICH tarball bytes were extracted (sha + dir). A
  # re-pinned *_SHA256 or a FORCE=1 re-download must invalidate the old tree:
  # otherwise download_and_verify happily verifies the new archive while the
  # build compiles the previously extracted sources, so the guarantee would
  # apply to bytes that are never used.
  if [[ -n "${prev_dir}" && "${prev_sha}" == "${sha}" && -d "${prev_dir}" ]]; then
    src_dir="${prev_dir}"
  else
    if [[ -n "${prev_dir}" && "${prev_dir}" == "${dest_dir}"/* ]]; then
      rm -rf "${prev_dir}"
    fi
    rm -rf "${dest_dir:?}/${name}-${version}"
    tar xf "${tarball}" -C "${dest_dir}"
    # Find the extracted directory (could be named differently)
    src_dir="$(find "${dest_dir}" -maxdepth 1 -mindepth 1 -type d -name "*${version}*" | head -n1)"
    [[ -n "${src_dir}" && -d "${src_dir}" ]] || die "could not locate extracted source dir for ${name} ${version}"
    printf '%s\n%s\n' "${sha}" "${src_dir}" > "${marker}"
  fi
  echo "${src_dir}"
}

# Configure a Meson build directory with the pinned cross environment.
# On an already-configured directory plain `meson setup` is a silent no-op
# that keeps the OLD options (meson 1.10: "Directory already configured"),
# so an option changed in this script would never reach an existing build
# tree. Pass --reconfigure when coredata exists so re-runs apply current
# options; a fresh directory must not get --reconfigure (older meson rejects
# it on an unconfigured tree).
meson_setup() {
  local build_dir="$1" src_dir="$2"
  shift 2
  local reconf=()
  if [[ -f "${build_dir}/meson-private/coredata.dat" ]]; then
    reconf=(--reconfigure)
  fi
  PKG_CONFIG_SYSROOT_DIR="${SYSROOT}" \
  PKG_CONFIG_LIBDIR="${SYSROOT}/usr/lib/aarch64-linux-gnu/pkgconfig:${SYSROOT}/usr/share/pkgconfig" \
    meson setup ${reconf[@]+"${reconf[@]}"} "${build_dir}" "${src_dir}" "$@"
}

build_libnpupnp() {
  local tarball src_dir build_dir
  tarball="$(download_and_verify "libnpupnp" "${LIBNPUPNP_VERSION}" "${LIBNPUPNP_URL}" "${LIBNPUPNP_SHA256}" "${SRC_DIR}")"
  src_dir="$(extract_source "${tarball}" "${SRC_DIR}" "libnpupnp" "${LIBNPUPNP_VERSION}")"
  build_dir="${src_dir}/build"

  log "Configuring libnpupnp ${LIBNPUPNP_VERSION} via Meson..."
  meson_setup "${build_dir}" "${src_dir}" \
      --cross-file "${CROSS_FILE}" \
      --wrap-mode=nodownload \
      --buildtype=release \
      -Dstrip=true \
      -Dexpat=enabled \
      -Dtestmains=false

  log "Compiling libnpupnp via Ninja..."
  ninja -C "${build_dir}"
  log "Installing libnpupnp to sysroot..."
  DESTDIR="${SYSROOT}" ninja -C "${build_dir}" install
}

build_libupnpp() {
  local tarball src_dir build_dir
  tarball="$(download_and_verify "libupnpp" "${LIBUPNPP_VERSION}" "${LIBUPNPP_URL}" "${LIBUPNPP_SHA256}" "${SRC_DIR}")"
  src_dir="$(extract_source "${tarball}" "${SRC_DIR}" "libupnpp" "${LIBUPNPP_VERSION}")"
  build_dir="${src_dir}/build"

  log "Configuring libupnpp ${LIBUPNPP_VERSION} via Meson..."
  meson_setup "${build_dir}" "${src_dir}" \
      --cross-file "${CROSS_FILE}" \
      --wrap-mode=nodownload \
      --buildtype=release \
      -Dstrip=true \
      -Duse_expat=true

  log "Compiling libupnpp via Ninja..."
  ninja -C "${build_dir}"
  log "Installing libupnpp to sysroot..."
  DESTDIR="${SYSROOT}" ninja -C "${build_dir}" install
}

build_upmpdcli() {
  local tarball src_dir build_dir
  tarball="$(download_and_verify "upmpdcli" "${UPMPDCLI_VERSION}" "${UPMPDCLI_URL}" "${UPMPDCLI_SHA256}" "${SRC_DIR}")"
  src_dir="$(extract_source "${tarball}" "${SRC_DIR}" "upmpdcli" "${UPMPDCLI_VERSION}")"
  build_dir="${MESON_BUILD}"

  # Redirect all log10f calls to log10f@GLIBC_2.17 via -Wl,--wrap=log10f so the
  # binary runs on Debian 13 Trixie (glibc 2.41) even when built on newer hosts.
  local main_cxx="${src_dir}/src/main.cxx"
  if ! grep -q '__wrap_log10f' "${main_cxx}"; then
    local tmp_main="${main_cxx}.symver"
    {
      printf '#if defined(__linux__) && defined(__aarch64__)\n'
      printf '__asm__(\n'
      printf '    ".symver __glibc217_log10f, log10f@GLIBC_2.17\\n"\n'
      printf '    ".global __wrap_log10f\\n"\n'
      printf '    ".type __wrap_log10f, %%function\\n"\n'
      printf '    "__wrap_log10f:\\n"\n'
      printf '    "b __glibc217_log10f\\n"\n'
      printf ');\n'
      printf '#endif\n'
      cat "${main_cxx}"
    } > "${tmp_main}"
    mv -f "${tmp_main}" "${main_cxx}"
    log "Applied __wrap_log10f -> log10f@GLIBC_2.17 trampoline to src/main.cxx."
  fi

  log "Configuring upmpdcli ${UPMPDCLI_VERSION} via Meson..."
  meson_setup "${build_dir}" "${src_dir}" \
      --cross-file "${CROSS_FILE}" \
      --wrap-mode=nodownload \
      --buildtype=release \
      -Dstrip=true \
      -Dupmpdcli=true \
      -Dconfgui=false \
      -Dconfgui_listifs=false \
      -Dscctl=false

  log "Compiling upmpdcli via Ninja..."
  ninja -C "${build_dir}" upmpdcli
  [[ -f "${BIN_PATH}" ]] || die "Build artifact not found: ${BIN_PATH}"
  log "Built OK: ${BIN_PATH}"
}

phase_build() {
  verify_sysroot_pc
  write_cross_file

  mkdir -p "${SRC_DIR}"

  log "=== Building libnpupnp ${LIBNPUPNP_VERSION} ==="
  build_libnpupnp

  log "=== Building libupnpp ${LIBUPNPP_VERSION} ==="
  build_libupnpp

  log "=== Building upmpdcli ${UPMPDCLI_VERSION} ==="
  build_upmpdcli
}

phase_verify() {
  verify_binary "${BIN_PATH}"
}

phase_plugins() {
  [[ -n "${PLUGINS}" ]] || die "No plugins specified. Use --plugins radio-browser,radio-paradise"

  # Resolve the whole package map host-side and pass only two validated,
  # space-free CSV words as argv. The remote script is a quoted heredoc, so no
  # text derived from plugin names or the package map is ever interpolated
  # into what runs as root on the Pi - the embedding pattern a review flagged
  # is gone, and the remote validation loop with it.
  local plugin plugin_pkgs pkgs_csv
  local -a requested=() pip_pkgs=() plugin_pkg_arr=()
  IFS=',' read -ra requested <<< "${PLUGINS}"
  for plugin in "${requested[@]}"; do
    plugin="$(echo "${plugin}" | xargs)"
    [[ -z "${plugin}" ]] && continue
    [[ -n "${PLUGIN_PIP_PKGS[${plugin}]+set}" ]] \
      || die "unknown plugin '${plugin}'; known: ${!PLUGIN_PIP_PKGS[*]}"
    plugin_pkgs="${PLUGIN_PIP_PKGS[${plugin}]}"
    [[ -n "${plugin_pkgs}" ]] || continue   # empty value = self-contained plugin
    [[ "${plugin_pkgs}" =~ ^[A-Za-z0-9.,=+_[:space:]-]+$ ]] \
      || die "unsafe pip package list for plugin ${plugin}: ${plugin_pkgs}"
    read -ra plugin_pkg_arr <<< "${plugin_pkgs}"
    pip_pkgs+=("${plugin_pkg_arr[@]}")
  done
  pkgs_csv="$(IFS=','; echo "${pip_pkgs[*]}")"
  # Same character set as the per-entry check above, minus whitespace: a map
  # value is a space-separated list, the CSV is what `read -ra` split on those
  # spaces and re-joined with commas - no space can survive it, and no colon
  # is ever produced, so ':' is deliberately NOT accepted here.
  [[ -z "${pkgs_csv}" || "${pkgs_csv}" =~ ^[A-Za-z0-9.,=_+-]+$ ]] \
    || die "unsafe package csv: ${pkgs_csv}"

  log "Installing plugin dependencies on ${REMOTE_HOST} for: ${PLUGINS}"

  # Plugin code runs system python3 (shebang `#!/usr/bin/env python3`), so
  # dependencies must land in the system interpreter. Trixie marks it as
  # externally managed (PEP 668), hence --break-system-packages.
  ssh "${REMOTE_HOST}" bash -s -- "${PLUGINS}" "${pkgs_csv}" <<'EOF'
set -euo pipefail
PLUGINS_CSV="$1"
PKGS_CSV="$2"

# python3-pip is required; python3 itself is a runtime dependency of the plugin
if ! command -v pip3 >/dev/null 2>&1; then
  apt-get update
  DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends python3 python3-pip
fi

if [[ -n "${PKGS_CSV}" ]]; then
  IFS=',' read -ra pip_pkgs <<< "${PKGS_CSV}"
  echo "[upmpdcli] pip3 install --break-system-packages ${pip_pkgs[*]}"
  pip3 install --no-cache-dir --break-system-packages "${pip_pkgs[@]}" 2>&1 | tail -20
fi

echo "[upmpdcli] Plugin dependencies ready: ${PLUGINS_CSV}"
EOF
  log "Plugin dependency installation complete."
}

REMOTE_STAGE=""
cleanup_remote_stage() {
  if [[ -n "${REMOTE_STAGE}" && "${REMOTE_STAGE}" == /tmp/* ]]; then
    ssh -o BatchMode=yes -o ConnectTimeout=5 "${REMOTE_HOST}" rm -rf "${REMOTE_STAGE}" >/dev/null 2>&1 || true
    REMOTE_STAGE=""
  fi
}

prune_cdplugins() {
  # Keep cdplugins as a REAL directory (upmpdcli's listdir() stats with
  # lstat(), so a symlink is never seen as a directory: the media server
  # would come up with "not a directory" and an empty root). Ship only
  # pycommon (the shared plugin runtime) plus the requested plugins, so the
  # appliance exposes exactly the configured services (no BBC, no attic code).
  local stage_dir="$1"
  local cdp="${stage_dir}/usr/local/share/upmpdcli/cdplugins"
  [[ -d "${cdp}" ]] || die "staged tree has no cdplugins directory: ${cdp}"

  local -a keep=("pycommon")
  local plugin
  local -a requested=()
  IFS=',' read -ra requested <<< "${PLUGINS}"
  for plugin in "${requested[@]}"; do
    plugin="$(echo "${plugin}" | xargs)"
    [[ -z "${plugin}" ]] && continue
    [[ -d "${cdp}/${plugin}" ]] \
      || die "plugin '${plugin}' not present in upmpdcli ${UPMPDCLI_VERSION} cdplugins"
    keep+=("${plugin}")
  done

  local dir name k hit
  for dir in "${cdp}"/*/; do
    [[ -d "${dir}" ]] || continue
    name="$(basename "${dir}")"
    hit=0
    for k in "${keep[@]}"; do
      [[ "${k}" == "${name}" ]] && { hit=1; break; }
    done
    [[ ${hit} -eq 1 ]] || rm -rf "${dir}"
  done
  log "cdplugins shipped: $(cd "${cdp}" && printf '%s ' */ | tr -d '/')"
}

stage_datadir() {
  # Stage exactly what meson installs into DATADIR (/usr/local/share/upmpdcli):
  # description.xml, MS-description.xml, the service SCPD descriptors,
  # icon.png, presentation.html, protocolinfo.txt, radio_scripts/, cdplugins/...
  # Without these the device description has no friendlyName/serviceList and
  # every control point drops the renderer after fetching it.
  [[ -d "${MESON_BUILD}" ]] || die "no meson build dir at ${MESON_BUILD}; run --phase build first"
  local stage_dir="$1" tarball="$2"
  rm -rf "${stage_dir}"
  meson install -C "${MESON_BUILD}" --no-rebuild --destdir "${stage_dir}" >/dev/null

  prune_cdplugins "${stage_dir}"

  tar -C "${stage_dir}" -czf "${tarball}" usr/local/share/upmpdcli
  log "Staged $(tar -tzf "${tarball}" | wc -l) datadir entries -> ${tarball}"
}

# Cross-check the two sources of truth for which plugins the appliance runs:
# --plugins decides which cdplugins/ trees survive prune_cdplugins, and the
# conf's <name>user/<name>autostart keys decide which ones upmpdcli starts.
# Divergence deploys "successfully" and fails at runtime - a pruned tree still
# advertised in the device description, or a shipped tree that never runs.
# Call this BEFORE phase_plugins: that phase already mutates the target
# (apt/pip), so the gate must fire while only local files have been read.
verify_plugin_consistency() {
  local conf="$1"
  local -a requested=()
  local plugin
  IFS=',' read -ra requested <<< "${PLUGINS}"
  local -A want=()
  for plugin in "${requested[@]}"; do
    plugin="$(echo "${plugin}" | xargs)"
    [[ -z "${plugin}" ]] && continue
    want["${plugin}"]=1
  done

  # Enabled = an uncommented <name>user / <name>autostart line. An enabled
  # prefix that is NOT a known cdplugins name must be an error, never a skip:
  # uncommenting e.g. `deezeruser` (documented in this conf, absent from the
  # map) would otherwise sail through the gate and deploy a conf whose plugin
  # tree prune_cdplugins removed - the exact divergence this check exists to
  # catch. Commented lines start with '#' and never match the regex.
  local -A enabled=()
  local prefix
  while IFS= read -r line; do
    [[ "${line}" =~ ^([A-Za-z0-9_-]+)(user|autostart)[[:space:]]*= ]] || continue
    prefix="${BASH_REMATCH[1]}"
    [[ -n "${PLUGIN_PIP_PKGS[${prefix}]+set}" ]] \
      || die "conf ${conf} enables '${prefix}user/${prefix}autostart' but '${prefix}' is not a known plugin in PLUGIN_PIP_PKGS: add the upstream cdplugins name to the map (with its pip deps) or comment the key out"
    enabled["${prefix}"]=1
  done < "${conf}"

  for plugin in "${!enabled[@]}"; do
    [[ -n "${want[${plugin}]+set}" ]] \
      || die "conf ${conf} enables plugin '${plugin}' but --plugins '${PLUGINS}' prunes it: add it to --plugins or comment out its ${plugin}user/${plugin}autostart keys"
  done
  for plugin in "${!want[@]}"; do
    [[ -n "${enabled[${plugin}]+set}" ]] \
      || die "plugin '${plugin}' ships via --plugins but ${conf} never enables it (no ${plugin}user key): it would deploy but never run"
  done
  log "Plugin consistency OK: --plugins == conf-enabled (${PLUGINS})"
}

# sha256 must match on both ends of every scp before anything is installed.
verify_staged_sha256() {
  local local_path="$1" remote_path="$2" local_sha remote_sha
  local_sha="$(sha256sum "${local_path}" | awk '{print $1}')"
  # cut masks ssh's exit code, so treat an empty remote hash as failure.
  remote_sha="$(ssh "${REMOTE_HOST}" "sha256sum '${remote_path}' 2>/dev/null | cut -d' ' -f1")"
  [[ -n "${remote_sha}" ]] \
    || die "could not hash staged file on ${REMOTE_HOST}: ${remote_path}"
  [[ "${local_sha}" == "${remote_sha}" ]] \
    || die "sha256 mismatch after transfer for ${remote_path}: local=${local_sha} remote=${remote_sha}"
}

phase_apply() {
  verify_binary "${BIN_PATH}"

  local remote_bin remote_conf remote_unit data_tarball
  REMOTE_STAGE="$(ssh "${REMOTE_HOST}" mktemp -d)" \
    || die "failed to create remote staging directory on ${REMOTE_HOST}"
  [[ -n "${REMOTE_STAGE}" && "${REMOTE_STAGE}" == /tmp/* ]] \
    || die "unexpected remote staging path: ${REMOTE_STAGE}"
  trap cleanup_remote_stage EXIT
  remote_bin="${REMOTE_STAGE}/upmpdcli"
  remote_conf="${REMOTE_STAGE}/upmpdcli.conf"
  remote_unit="${REMOTE_STAGE}/upmpdcli.service"
  data_tarball="${BUILD_DIR}/upmpdcli-datadir.tgz"

  stage_datadir "${BUILD_DIR}/datadir-stage" "${data_tarball}"

  scp "${BIN_PATH}" "${REMOTE_HOST}:${remote_bin}"
  scp "${CONF_FILE}" "${REMOTE_HOST}:${remote_conf}"
  scp "${UNIT_FILE}" "${REMOTE_HOST}:${remote_unit}"
  scp "${data_tarball}" "${REMOTE_HOST}:${REMOTE_STAGE}/upmpdcli-datadir.tgz"

  # deploy_binaries.sh discipline: verify both ends after transfer, before any
  # of it is installed over the running system. A truncated/corrupted scp must
  # fail here, not land as a broken binary or config.
  verify_staged_sha256 "${BIN_PATH}" "${remote_bin}"
  verify_staged_sha256 "${CONF_FILE}" "${remote_conf}"
  verify_staged_sha256 "${UNIT_FILE}" "${remote_unit}"
  verify_staged_sha256 "${data_tarball}" "${REMOTE_STAGE}/upmpdcli-datadir.tgz"
  log "Staged files verified (sha256 on both ends): binary, conf, unit, datadir"

  # Stage the private libraries (MANDATORY: verify_binary asserts libupnpp.so.17
  # is a DT_NEEDED entry; a failed copy here would only surface later as an
  # opaque linker error, after config and unit have already been overwritten).
  # Explicit PRIVATE_LIBS file:soname pairs - no globs, so a stale extra soname
  # or dev link in the sysroot cannot ride along unexamined - and the staged
  # files get the same sha256-both-ends check as every other artifact.
  local priv_entry priv_file priv_soname priv_src priv_got privlibs_csv
  for priv_entry in "${PRIVATE_LIBS[@]}"; do
    priv_file="${priv_entry%%:*}"
    priv_soname="${priv_entry##*:}"
    priv_src="${SYSROOT}/usr/local/lib/${priv_file}"
    [[ -f "${priv_src}" && ! -L "${priv_src}" ]] \
      || die "private library missing from sysroot (real file required): ${priv_src}"
    priv_got="$(aarch64-linux-gnu-objdump -p "${priv_src}" | awk '/SONAME/ {print $2}')"
    [[ "${priv_got}" == "${priv_soname}" ]] \
      || die "SONAME mismatch: ${priv_file} carries '${priv_got}' but PRIVATE_LIBS expects '${priv_soname}' - update PRIVATE_LIBS (and verify_binary) for the new libupnpp/libnpupnp version"
    scp "${priv_src}" "${REMOTE_HOST}:${REMOTE_STAGE}/${priv_file}"
    verify_staged_sha256 "${priv_src}" "${REMOTE_STAGE}/${priv_file}"
  done
  privlibs_csv="$(IFS=','; echo "${PRIVATE_LIBS[*]}")"
  [[ "${privlibs_csv}" =~ ^[A-Za-z0-9._:,]+$ ]] \
    || die "unsafe private-library list: ${privlibs_csv}"

  ssh "${REMOTE_HOST}" bash -s -- \
    "${REMOTE_STAGE}" "${remote_bin}" "${remote_conf}" "${remote_unit}" \
    "${PLUGINS}" "${privlibs_csv}" <<'EOF'
set -euo pipefail
STAGE="$1"; RBIN="$2"; RCONF="$3"; RUNIT="$4"; PLUGINS_CSV="$5"; PRIVLIBS_CSV="$6"

# Cleanup plus a transactional rollback of the whole deploy, not just the
# datadir. Any non-zero exit restores the PRE-deploy state of every artifact
# this script writes: the datadir from .old (once the swap began) and the
# binary/conf/unit from ${STAGE}/prev (once they were about to be installed).
# Rolling back only the datadir would leave a mixed-version system - a NEW
# conf enabling plugins next to an OLD datadir, exactly the "cdplugins not a
# directory" / missing-plugin restart loop this rollback exists to prevent -
# with no .old left to recover from.
# Commit point = exit 0: then .old is dropped. SIGKILL/power loss cannot be
# trapped, so .old (and prev) must outlive every risky step; prev lives inside
# STAGE, which is removed LAST, after any restore has read from it.
SWAP_STARTED=0
ARTIFACTS_SAVED=0
LIBS_SAVED=0
UNIT_LOADED=0
SERVICE_RESTARTED=0
# Names (real file, soname link, dev-only link) the library install touches,
# filled in by step 2 so on_exit can put each one back or remove it.
PRIVLIB_NAMES=()
ARTIFACTS=(/usr/local/bin/upmpdcli /etc/upmpdcli.conf /etc/systemd/system/upmpdcli.service)
on_exit() {
  rc=$?
  # The rollback must never abort halfway: this runs under `set -e`, and a
  # failing restore step would skip the rest of the rollback AND the STAGE
  # cleanup (observed on hardware: `cp` over the binary systemd is executing
  # dies with ETXTBSY "Text file busy"). Report each failure, keep going, and
  # preserve the original exit status.
  set +e
  if [[ "${rc}" -eq 0 ]]; then
    rm -rf /usr/local/share/upmpdcli.old
  else
    # State is read from what actually exists, not from a flag: a signal can
    # land between a `mv` and the statement that would record it, and the file
    # system already tells the full story - .old present = our backup of the
    # previous tree (live is then new or missing, restore it); .old absent with
    # SWAP_STARTED = first deploy (live is this run's own, remove it).
    if [[ -d /usr/local/share/upmpdcli.old ]]; then
      rm -rf /usr/local/share/upmpdcli
      if mv /usr/local/share/upmpdcli.old /usr/local/share/upmpdcli; then
        echo "[upmpdcli] deploy failed - previous datadir restored" >&2
      else
        echo "[upmpdcli] ROLLBACK FAILED: could not restore previous datadir from .old" >&2
      fi
    elif [[ "${SWAP_STARTED}" == 1 ]]; then
      # first deploy: the live tree is this deploy's own, remove it
      rm -rf /usr/local/share/upmpdcli
      echo "[upmpdcli] deploy failed - first-deploy datadir removed (no previous tree)" >&2
    fi
    # Libraries are snapshotted and restored independently of the binary:
    # the soname symlink is what the dynamic linker resolves DT_NEEDED
    # against, so restoring only the binary would leave the old binary
    # loading the NEW library - the fault that failed the deploy would
    # outlive its own rollback. Unlink before copying (a mapped library
    # gives ETXTBSY when written in place), then rebuild the cache so the
    # restore is what the restarted service actually resolves.
    if [[ "${LIBS_SAVED}" == 1 ]]; then
      local lname lib_failed=0 lib_restored=0 lib_removed=0
      for lname in "${PRIVLIB_NAMES[@]}"; do
        rm -rf "/usr/local/lib/${lname}" || lib_failed=1
        if [[ -e "${STAGE}/prev/lib/${lname}" ]]; then
          cp -a "${STAGE}/prev/lib/${lname}" "/usr/local/lib/${lname}" \
            && lib_restored=1 || lib_failed=1
        else
          lib_removed=1   # first deploy: this run created it
        fi
      done
      ldconfig || lib_failed=1
      if [[ "${lib_failed}" == 1 ]]; then
        echo "[upmpdcli] ROLLBACK FAILED: could not restore previous private libraries" >&2
      elif [[ "${lib_restored}" == 1 ]]; then
        # dev-only links absent from the snapshot are normal (a previous
        # deploy retired them), so only a run that restored NOTHING had no
        # previous generation at all
        echo "[upmpdcli] deploy failed - previous private libraries restored" >&2
      elif [[ "${lib_removed}" == 1 ]]; then
        echo "[upmpdcli] deploy failed - first-deploy private libraries removed" >&2
      fi
    fi
    if [[ "${ARTIFACTS_SAVED}" == 1 ]]; then
      local art prev restore_failed=0
      for art in "${ARTIFACTS[@]}"; do
        prev="${STAGE}/prev/$(basename "${art}")"
        # rm BEFORE cp: writing over a file that systemd is currently
        # executing fails with ETXTBSY, while unlinking the path leaves the
        # running process its inode and lets the restore proceed.
        rm -rf "${art}"
        if [[ -e "${prev}" ]]; then
          cp -a "${prev}" "${art}" || restore_failed=1
        fi
        # no prev = first deploy: the rm above already removed this run's copy
      done
      if [[ "${restore_failed}" == 1 ]]; then
        echo "[upmpdcli] ROLLBACK FAILED: could not restore previous binary/config/unit" >&2
      else
        echo "[upmpdcli] deploy failed - previous binary/config/unit restored" >&2
      fi
      # If systemd already saw the new unit/process, make it see the restored
      # one too: reload whenever the new unit was ever loaded, restart whenever
      # the new binary was ever started - otherwise the in-memory unit or the
      # running process would keep serving the discarded version until reboot.
      if [[ "${UNIT_LOADED}" == 1 ]]; then
        systemctl daemon-reload >/dev/null 2>&1
      fi
      if [[ "${SERVICE_RESTARTED}" == 1 ]]; then
        systemctl restart upmpdcli.service >/dev/null 2>&1
      fi
    fi
  fi
  rm -rf "${STAGE}"
  exit "${rc}"
}
trap on_exit EXIT
# Bash skips the EXIT trap when it dies from an untrapped signal - which is
# how an ssh drop (SIGHUP) or Ctrl-C would kill the deploy mid-swap. Convert
# signals into a normal exit so the rollback above always runs.
trap 'exit 1' HUP INT TERM

# 1. Install missing runtime shared libraries (libmicrohttpd, jsoncpp, libmpdclient, libcurl, expat)
apt-get update
DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
  libmicrohttpd12t64 libjsoncpp26 libmpdclient2t64 libcurl4t64 libexpat1

# 2. Install private libraries (libupnpp, libnpupnp) to /usr/local/lib
# These are built from source and not in Debian repos, and the binary cannot
# start without them: fail loudly instead of deferring to a linker error.
# Explicit <file>:<soname> pairs from the host - no globs: the soname symlink
# is what the dynamic linker resolves DT_NEEDED against, so it must be created
# from the same list verify_binary asserted, never inferred from whatever
# happens to sit in STAGE.
mkdir -p /usr/local/lib
IFS=',' read -ra priv_pairs <<< "${PRIVLIBS_CSV}"
[[ ${#priv_pairs[@]} -gt 0 ]] || { echo "empty private-library list" >&2; exit 1; }
# Snapshot the current library state BEFORE the first write. The soname
# symlink and the ldconfig cache are both rewritten below, so a deploy that
# fails later (probe, datadir verification) must put this generation back
# too - otherwise the restored binary resolves its DT_NEEDED soname through
# the re-pointed link to the NEW library and the fault that failed the
# deploy survives its own rollback. Three names per pair: the real file, the
# soname link, and the dev-only link `${file%.so.*}.so` that step 2 retires.
mkdir -p "${STAGE}/prev/lib"
for pair in "${priv_pairs[@]}"; do
  file="${pair%%:*}"; soname="${pair##*:}"
  for name in "${file}" "${soname}" "${file%%.so.*}.so"; do
    [[ " ${PRIVLIB_NAMES[*]-} " == *" ${name} "* ]] || PRIVLIB_NAMES+=("${name}")
    if [[ -e "/usr/local/lib/${name}" || -L "/usr/local/lib/${name}" ]]; then
      cp -a "/usr/local/lib/${name}" "${STAGE}/prev/lib/"
    fi
  done
done
LIBS_SAVED=1
for pair in "${priv_pairs[@]}"; do
  file="${pair%%:*}"; soname="${pair##*:}"
  [[ -f "${STAGE}/${file}" ]] \
    || { echo "missing staged private library: ${file}" >&2; exit 1; }
  install -m 755 "${STAGE}/${file}" "/usr/local/lib/${file}"
  # -f replaces the plain copies earlier glob-based deploys left behind
  ln -sfn "${file}" "/usr/local/lib/${soname}"
done
# dev-only links (libupnpp.so / libnpupnp.so): never resolved at runtime,
# DT_NEEDED carries the soname - retire them so the install set is exactly
# what PRIVATE_LIBS describes.
rm -f /usr/local/lib/libupnpp.so /usr/local/lib/libnpupnp.so
ldconfig
for pair in "${priv_pairs[@]}"; do
  soname="${pair##*:}"
  [[ -e "/usr/local/lib/${soname}" ]] \
    || { echo "soname link did not resolve after install: ${soname}" >&2; exit 1; }
done

# 3. Install binary, config, and system unit - but first snapshot whatever is
# currently deployed, so a later failure can restore it (see on_exit): the
# rollback is only transactional if every artifact it writes has a previous
# version to go back to. Missing file = first deploy, recorded as such.
mkdir -p "${STAGE}/prev"
for art in "${ARTIFACTS[@]}"; do
  if [[ -e "${art}" ]]; then
    cp -a "${art}" "${STAGE}/prev/$(basename "${art}")"
  fi
done
ARTIFACTS_SAVED=1

chmod +x "${RBIN}"
VER_OUT="$("${RBIN}" --version 2>&1 || true)"
printf '%s\n' "${VER_OUT}" | sed -n '1,5p'

install -Dm755 "${RBIN}" /usr/local/bin/upmpdcli
install -Dm644 "${RCONF}" /etc/upmpdcli.conf
install -Dm644 "${RUNIT}" /etc/systemd/system/upmpdcli.service

# 4. Install data files (device/service descriptions, icon, protocolinfo,
#    radio_scripts, ...). The renderer cannot serve a usable description
#    without them: control points fetch it, find no services, and drop it.
# --no-same-owner: never let the build host's uid decide ownership of the
#    plugin code the service executes (files become root, like the installs above).
# tar only overlays - it never deletes - so a deploy with a narrower --plugins
# set (or older upstream data) would leave stale plugin code in place and
# upmpdcli would keep serving it. Extract to a staging dir and swap the tree
# in, so the datadir is exactly what this archive carries.
DATADIR_STAGE="/usr/local/share/.upmpdcli.new"
rm -rf "${DATADIR_STAGE}"
mkdir -p "${DATADIR_STAGE}"
tar -xzf "${STAGE}/upmpdcli-datadir.tgz" -C "${DATADIR_STAGE}" --no-same-owner
if [[ ! -d "${DATADIR_STAGE}/usr/local/share/upmpdcli/cdplugins" ]]; then
  echo "staged datadir has no cdplugins directory" >&2
  rm -rf "${DATADIR_STAGE}"
  exit 1
fi
# A leftover .old means an earlier deploy was interrupted mid-swap and its own
# rollback never ran: live may be that deploy's UNVERIFIED tree while .old is
# the last tree that passed verification. Run the interrupted deploy's rollback
# first, so the tree backed up below is the known-good one. Never `rm -rf .old`
# before taking the new backup - that would destroy the only good copy and, if
# this run then fails, roll back to the unverified tree instead.
if [[ -d /usr/local/share/upmpdcli.old ]]; then
  echo "leftover /usr/local/share/upmpdcli.old from an interrupted deploy - restoring it first" >&2
  rm -rf /usr/local/share/upmpdcli
  mv /usr/local/share/upmpdcli.old /usr/local/share/upmpdcli
fi
if [[ -d /usr/local/share/upmpdcli ]]; then
  mv /usr/local/share/upmpdcli /usr/local/share/upmpdcli.old
fi
SWAP_STARTED=1
mv "${DATADIR_STAGE}/usr/local/share/upmpdcli" /usr/local/share/upmpdcli
rm -rf "${DATADIR_STAGE}"
# NOTE: /usr/local/share/upmpdcli.old is NOT removed here - on_exit() drops it
# only on a clean exit 0 (the commit point), and restores it (replacing the
# new tree) if this script dies or fails at any later step.

# 5. Create upmpdcli user and state directory
if ! id -u upmpdcli >/dev/null 2>&1; then
  useradd --system --home-dir /var/lib/upmpdcli --groups audio --shell /usr/sbin/nologin upmpdcli
fi
if ! id -nG upmpdcli | grep -qw audio; then
  usermod -aG audio upmpdcli
fi
install -d -o upmpdcli -g audio -m 755 /var/lib/upmpdcli

# 6. The plugin tree ships inside the datadir tarball (a REAL directory: upmpdcli
#    stats cdplugins with lstat(), so a symlink would be rejected as "not a
#    directory"). Remove the old stub/symlink leftovers from earlier deploys.
rm -rf /usr/share/upmpdcli/cdplugins
rmdir /usr/share/upmpdcli 2>/dev/null || true
[[ -d /usr/local/share/upmpdcli/cdplugins && ! -L /usr/local/share/upmpdcli/cdplugins ]] \
  || { echo "cdplugins missing or not a real directory" >&2; exit 1; }
for plugin in ${PLUGINS_CSV//,/ }; do
  [[ -f "/usr/local/share/upmpdcli/cdplugins/${plugin}/${plugin}-app.py" ]] \
    || { echo "plugin entry point missing: ${plugin}-app.py" >&2; exit 1; }
done
# Entry-point verification passed: the new tree is in place and consistent
# with --plugins. (The .old cleanup itself happens in on_exit on exit 0.)

systemctl daemon-reload
UNIT_LOADED=1
systemctl enable --now upmpdcli.service
systemctl restart upmpdcli.service
SERVICE_RESTARTED=1
# No `is-active` gate here: under `set -e` it would abort on a service that is
# merely pending its RestartSec=5 auto-restart, skipping exactly the probe
# diagnostics below that exist to report a crash-looping service. The
# SSDP/HTTP/plugin probe is the gate - it retries, then prints status+journal.

# Post-deployment verification: a successful restart proves only that systemd
# spawned the process - a config parse failure or missing plugin shows up
# seconds later as a restart loop, and `--version` exercises neither discovery
# nor HTTP nor the plugins. Probe the three things a control point actually
# needs, over the real network:
#   1. SSDP discovery answers an M-SEARCH with OUR MediaRenderer description
#      (pinned to this host's own LAN IPs and to the MediaRenderer ST - the
#      LAN hosts other renderers, one of which also listens on 49152, and
#      upmpdcli itself announces three device uuids on that port),
#   2. that description fetches over HTTP and really is a MediaRenderer,
#   3. every plugin passed to --plugins has its helper process running.
# Budget (~36s) covers RestartSec=5 plus the 20s stop timeout of the previous
# run; the first iteration succeeding is the normal case.
LAN_IPS="$(ip -4 -o addr show scope global \
  | awk '{split($4,a,"/"); printf "%s%s", sep, a[1]; sep=","}')"
probe_ok=0
probe_msg=""
for _ in $(seq 1 6); do
  if probe_msg="$({
       python3 - "${LAN_IPS}" <<'PY' || exit 1
import socket, sys, urllib.request

lan_ips = set(sys.argv[1].split(","))
msearch = (b"M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\n"
           b'MAN: "ssdp:discover"\r\nMX: 2\r\nST: ssdp:all\r\n\r\n')
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.settimeout(3.0)
s.sendto(msearch, ("239.255.255.250", 1900))
location = None
try:
    while location is None:
        data, _ = s.recvfrom(4096)
        st = loc = None
        for line in data.split(b"\r\n"):
            low = line.lower()
            if low.startswith(b"st:"):
                st = line.split(b":", 1)[1].strip().lower()
            elif low.startswith(b"location:"):
                loc = line.split(b":", 1)[1].strip().decode(errors="replace")
        if st != b"urn:schemas-upnp-org:device:mediarenderer:1" or not loc:
            continue
        host = loc.split("/")[2].split(":")[0] if loc.startswith("http://") else ""
        if host in lan_ips:
            location = loc
except socket.timeout:
    pass
if location is None:
    sys.exit("no SSDP reply advertising a MediaRenderer on this host (own IPs: %s)"
             % ",".join(sorted(lan_ips)))
try:
    xml = urllib.request.urlopen(location, timeout=5).read()
except Exception as e:
    sys.exit("description fetch failed (%s): %s" % (location, e))
if b"MediaRenderer" not in xml:
    sys.exit("description at %s is not a MediaRenderer" % location)
print("discovery OK: %s (%d bytes)" % (location, len(xml)))
PY
       want=0; got=0
       for p in ${PLUGINS_CSV//,/ }; do
         want=$((want+1))
         if pgrep -f "cdplugins/${p}/${p}-app.py" >/dev/null; then got=$((got+1)); fi
       done
       [[ "${got}" -eq "${want}" ]] \
         || { echo "plugin helpers: ${got}/${want} running" >&2; exit 1; }
       echo "plugin helpers OK: ${got}/${want}"
     } 2>&1)"; then
    probe_ok=1
    break
  fi
  sleep 3
done
if [[ "${probe_ok}" != 1 ]]; then
  echo "[upmpdcli] post-deployment verification failed: ${probe_msg}" >&2
  systemctl status upmpdcli.service --no-pager -l --lines=20 >&2 || true
  journalctl -u upmpdcli.service -n 30 --no-pager >&2 || true
  exit 1
fi
echo "[upmpdcli] post-deployment verification OK: ${probe_msg}"
systemctl status upmpdcli.service --no-pager -l --lines=10
EOF
  log "Deploy complete."
}

case "${PHASE}" in
  default)
    phase_preflight
    phase_sysroot
    phase_build
    phase_verify
    ;;
  preflight) phase_preflight ;;
  sysroot)   phase_sysroot ;;
  build)     phase_build ;;
  verify)    phase_verify ;;
  plugins)
    # Same gate as apply/all: this phase mutates the target (apt + pip3 as
    # root), so the conf-vs-plugins consistency check must run before it, not
    # only on the entry points that also install files.
    verify_plugin_consistency "${CONF_FILE}"
    phase_plugins
    ;;
  apply)
    verify_plugin_consistency "${CONF_FILE}"
    phase_plugins
    phase_apply
    ;;
  all)
    phase_preflight
    phase_sysroot
    phase_build
    phase_verify
    verify_plugin_consistency "${CONF_FILE}"
    phase_plugins
    phase_apply
    ;;
esac

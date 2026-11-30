#!/usr/bin/env bash
#
# build_upmpdcli_pi.sh - Cross-compile and deploy upmpdcli v1.10.1 for Raspberry Pi 3.
#
# Fetches a pinned Debian 13 Trixie arm64 sysroot, builds libnpupnp 6.3.1,
# libupnpp 1.0.4, and upmpdcli 1.10.1 with Cortex-A53 tuning via Meson + Ninja,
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
#   REMOTE_HOST (default: root@192.168.2.120)
#   BUILD_DIR   (default: /tmp/upmpdcli-build-pi)
#   FORCE       (default: 0; set 1 to re-download sysroot .debs and sources)
#   PLUGINS     (comma-separated subset of: tidal,qobuz,subsonic,radio-browser,
#                radio-paradise,bbc,hra,upradios,uprcl; default: radio-browser,radio-paradise.
#                Names must match the upstream cdplugins/ directory name.)

set -euo pipefail

REMOTE_HOST="${REMOTE_HOST:-root@192.168.2.120}"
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
# the SHA-256 pinning used for the sysroot .debs and source tarballs. The full
# transitive closure is pinned explicitly (pyradios pulls httpx, not requests),
# so a re-run cannot silently change what executes on the device; PyPI files
# are immutable per version, so an exact pin fixes the bytes. The unpinned
# `requests` entries (qobuz/bbc/hra) belong to plugins this appliance does not
# ship - they must be pinned as soon as one of them is enabled.
declare -A PLUGIN_PIP_PKGS=(
    ["tidal"]="tidalapi==0.8.11"
    ["qobuz"]="requests"
    ["subsonic"]="subsonic-connector==0.3.10b3 py-sonic==1.0.2"
    ["radio-browser"]="pyradios==2.1.1 httpx==0.29.0 httpcore==1.0.9 anyio==4.16.0 h11==0.16.0 idna==3.20 certifi==2026.11.20 typing_extensions==4.16.0"
    ["radio-paradise"]=""
    ["bbc"]="requests"
    ["upradios"]=""
    ["uprcl"]=""
    ["hra"]="requests"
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
c_args = ['-O3', '-mcpu=cortex-a53+crc+simd', '-ftree-vectorize', '--sysroot=${SYSROOT}']
cpp_args = ['-O3', '-mcpu=cortex-a53+crc+simd', '-ftree-vectorize', '--sysroot=${SYSROOT}']
c_link_args = ['--sysroot=${SYSROOT}', '-Wl,--as-needed', '-Wl,--gc-sections', '-Wl,-O1', '-Wl,--allow-shlib-undefined', '-Wl,-rpath-link,${SYSROOT}/usr/lib/aarch64-linux-gnu', '-Wl,-rpath-link,${SYSROOT}/lib/aarch64-linux-gnu']
cpp_link_args = ['--sysroot=${SYSROOT}', '-Wl,--as-needed', '-Wl,--gc-sections', '-Wl,-O1', '-Wl,--allow-shlib-undefined', '-Wl,-rpath-link,${SYSROOT}/usr/lib/aarch64-linux-gnu', '-Wl,-rpath-link,${SYSROOT}/lib/aarch64-linux-gnu']

[properties]
sys_root = '${SYSROOT}'
pkg_config_libdir = '${pc_libdir}'

[host_machine]
system = 'linux'
cpu_family = 'aarch64'
cpu = 'cortex-a53'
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
  [[ "${PLUGINS}" =~ ^[A-Za-z0-9,_-]+$ ]] \
    || die "unsafe --plugins value: ${PLUGINS}"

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
  [[ -z "${pkgs_csv}" || "${pkgs_csv}" =~ ^[A-Za-z0-9.,=+_:-]+$ ]] \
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
  DEBIAN_FRONTEND=noninteractive apt-get install -y python3 python3-pip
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
# advertised in the device description, or a shipped tree that never runs -
# so fail before touching the target.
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

  # Enabled = an uncommented <name>user / <name>autostart line whose <name> is
  # a known upstream cdplugins directory (so unrelated keys ending in "user"
  # or "title" cannot be mistaken for plugin enablement).
  local -A enabled=()
  local prefix
  while IFS= read -r line; do
    [[ "${line}" =~ ^([A-Za-z0-9_-]+)(user|autostart)[[:space:]]*= ]] || continue
    prefix="${BASH_REMATCH[1]}"
    [[ -n "${PLUGIN_PIP_PKGS[${prefix}]+set}" ]] || continue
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
  verify_plugin_consistency "${CONF_FILE}"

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

  # Also copy private libraries from sysroot. These are MANDATORY (verify_binary
  # asserts libupnpp.so.17 is a DT_NEEDED entry): silencing a failed copy here
  # only surfaces later as an opaque linker error, after the config and unit
  # have already been overwritten.
  local -a privlibs=(
    "${SYSROOT}"/usr/local/lib/libupnpp.so*
    "${SYSROOT}"/usr/local/lib/libnpupnp.so*
  )
  local lib
  for lib in "${privlibs[@]}"; do
    [[ -e "${lib}" ]] || die "missing private library in sysroot: ${lib}"
  done
  scp "${privlibs[@]}" "${REMOTE_HOST}:${REMOTE_STAGE}/"

  ssh "${REMOTE_HOST}" bash -s -- \
    "${REMOTE_STAGE}" "${remote_bin}" "${remote_conf}" "${remote_unit}" "${PLUGINS}" <<'EOF'
set -euo pipefail
STAGE="$1"; RBIN="$2"; RCONF="$3"; RUNIT="$4"; PLUGINS_CSV="$5"
trap 'rm -rf "${STAGE}"' EXIT

# 1. Install missing runtime shared libraries (libmicrohttpd, jsoncpp, libmpdclient, libcurl, expat)
apt-get update
DEBIAN_FRONTEND=noninteractive apt-get install -y \
  libmicrohttpd12t64 libjsoncpp26 libmpdclient2t64 libcurl4t64 libexpat1

# 2. Install private libraries (libupnpp, libnpupnp) to /usr/local/lib
# These are built from source and not in Debian repos, and the binary cannot
# start without them: fail loudly instead of deferring to a linker error.
mkdir -p /usr/local/lib
for f in "${STAGE}"/libupnpp.so* "${STAGE}"/libnpupnp.so*; do
  [[ -e "${f}" ]] || { echo "missing staged private library: ${f}" >&2; exit 1; }
done
cp -a "${STAGE}"/libupnpp.so* "${STAGE}"/libnpupnp.so* /usr/local/lib/
ldconfig

# 3. Install binary, config, and system unit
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
rm -rf /usr/local/share/upmpdcli.old
if [[ -d /usr/local/share/upmpdcli ]]; then
  mv /usr/local/share/upmpdcli /usr/local/share/upmpdcli.old
fi
mv "${DATADIR_STAGE}/usr/local/share/upmpdcli" /usr/local/share/upmpdcli
rm -rf "${DATADIR_STAGE}" /usr/local/share/upmpdcli.old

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

systemctl daemon-reload
systemctl enable --now upmpdcli.service
systemctl restart upmpdcli.service
systemctl is-active --quiet upmpdcli.service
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
  plugins)   phase_plugins ;;
  apply)
    phase_plugins
    phase_apply
    ;;
  all)
    phase_preflight
    phase_sysroot
    phase_build
    phase_verify
    phase_plugins
    phase_apply
    ;;
esac

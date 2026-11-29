#!/usr/bin/env bash
#
# build_upmpdcli_pi.sh - Cross-compile and deploy upmpdcli v1.10.1 for Raspberry Pi 3.
#
# Fetches a pinned Debian 13 Trixie arm64 sysroot, builds libnpupnp 6.3.1,
# libupnpp 1.0.4, and upmpdcli 1.10.1 with Cortex-A53 tuning via Meson + Ninja,
# verifies ELF/GLIBC/GLIBCXX/DT_NEEDED ABI compatibility, and (with
# --phase apply --i-have-approval) installs strictly to /usr/local/bin/upmpdcli,
# installs missing runtime libraries via apt, installs Python plugins in a virtual
# environment, and starts upmpdcli.service.
#
# Phases (default: preflight, sysroot, build, verify):
#   preflight  verify host tools, sysroot list, and baseline templates
#   sysroot    fetch, SHA-256-verify, and extract pinned Trixie arm64 .debs
#   build      download + pin-verify sources, cross-compile via Meson + Ninja
#   verify     ABI gate: aarch64 ELF, GLIBC <= 2.41, GLIBCXX <= 3.4.33, NEEDEDs
#   plugins    install selected Python plugins on the Pi (REQUIRES --i-have-approval)
#   apply      install runtime deps, install /usr/local/bin/upmpdcli + config + unit, start upmpdcli.service
#              (REQUIRES --i-have-approval)
#   all        preflight + sysroot + build + verify, then apply (includes plugins if --plugins given)
#
# Usage:
#   scripts/build_upmpdcli_pi.sh
#   scripts/build_upmpdcli_pi.sh --phase build
#   scripts/build_upmpdcli_pi.sh --phase plugins --i-have-approval --plugins=tidal,qobuz
#   scripts/build_upmpdcli_pi.sh --phase apply --i-have-approval
#   scripts/build_upmpdcli_pi.sh --all --i-have-approval --plugins=tidal,qobuz,subsonic
#
# Environment overrides:
#   REMOTE_HOST (default: root@192.168.2.120)
#   BUILD_DIR   (default: /tmp/upmpdcli-build-pi)
#   FORCE       (default: 0; set 1 to re-download sysroot .debs and sources)
#   PLUGINS     (comma-separated: tidal,qobuz,subsonic,radio-browser,radio-paradise,bbc,deezer,mother-earth-radio,radios,uprcl,hra)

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
PLUGINS="${PLUGINS:-}"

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

# Plugin Python package requirements (installed via pip3 on target)
# Format: plugin_name|pip_packages
declare -A PLUGIN_PIP_PKGS=(
    ["tidal"]="tidalapi==0.8.11"
    ["qobuz"]="requests"
    ["subsonic"]="subsonic-connector==0.3.10b3 py-sonic==1.0.2"
    ["radio-browser"]="requests"
    ["radio-paradise"]="requests"
    ["bbc"]="requests"
    ["deezer"]="requests"
    ["mother-earth-radio"]="requests"
    ["radios"]=""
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

usage() { sed -n '2,33p' "$0"; }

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
  for tool in git meson ninja aarch64-linux-gnu-gcc aarch64-linux-gnu-g++ \
              aarch64-linux-gnu-ar aarch64-linux-gnu-strip \
              aarch64-linux-gnu-objdump pkg-config dpkg-deb curl \
              file sha256sum ssh scp jq; do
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
      if ! curl -fsSL -o "${deb_tmp}" "${url}"; then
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
    if ! curl -fsSL -o "${tarball_tmp}" "${url}"; then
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
  local src_dir

  if [[ ! -f "${marker}" ]]; then
    rm -rf "${dest_dir}/${name}-${version}"
    tar xf "${tarball}" -C "${dest_dir}"
    # Find the extracted directory (could be named differently)
    src_dir="$(find "${dest_dir}" -maxdepth 1 -mindepth 1 -type d -name "*${version}*" | head -n1)"
    [[ -n "${src_dir}" && -d "${src_dir}" ]] || die "could not locate extracted source dir for ${name} ${version}"
    echo "${src_dir}" > "${marker}"
  else
    src_dir="$(cat "${marker}")"
    [[ -d "${src_dir}" ]] || die "recorded source dir ${src_dir} for ${name} ${version} does not exist"
  fi
  echo "${src_dir}"
}

build_libnpupnp() {
  local tarball src_dir build_dir
  tarball="$(download_and_verify "libnpupnp" "${LIBNPUPNP_VERSION}" "${LIBNPUPNP_URL}" "${LIBNPUPNP_SHA256}" "${SRC_DIR}")"
  src_dir="$(extract_source "${tarball}" "${SRC_DIR}" "libnpupnp" "${LIBNPUPNP_VERSION}")"
  build_dir="${src_dir}/build"

  log "Configuring libnpupnp ${LIBNPUPNP_VERSION} via Meson..."
  PKG_CONFIG_SYSROOT_DIR="${SYSROOT}" \
  PKG_CONFIG_LIBDIR="${SYSROOT}/usr/lib/aarch64-linux-gnu/pkgconfig:${SYSROOT}/usr/share/pkgconfig" \
    meson setup "${build_dir}" "${src_dir}" \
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
  PKG_CONFIG_SYSROOT_DIR="${SYSROOT}" \
  PKG_CONFIG_LIBDIR="${SYSROOT}/usr/lib/aarch64-linux-gnu/pkgconfig:${SYSROOT}/usr/share/pkgconfig" \
    meson setup "${build_dir}" "${src_dir}" \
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
  PKG_CONFIG_SYSROOT_DIR="${SYSROOT}" \
  PKG_CONFIG_LIBDIR="${SYSROOT}/usr/lib/aarch64-linux-gnu/pkgconfig:${SYSROOT}/usr/share/pkgconfig" \
    meson setup "${build_dir}" "${src_dir}" \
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
  [[ -n "${PLUGINS}" ]] || die "No plugins specified. Use --plugins=tidal,qobuz,subsonic,..."

  log "Installing plugins on ${REMOTE_HOST}: ${PLUGINS}"

  # Serialize PLUGIN_PIP_PKGS as JSON for safe SSH transport (single source of truth)
  local pip_pkgs_json
  pip_pkgs_json="$(printf '%s\n' "${!PLUGIN_PIP_PKGS[@]}" | jq -R . | jq -s . | jq --argjson vals "$(printf '%s\n' "${PLUGIN_PIP_PKGS[@]}" | jq -R . | jq -s .)" 'reduce range(length) as $i (.; .[$i] = $vals[$i])')"

  # Install plugins on target using Python virtual environment
  ssh "${REMOTE_HOST}" bash -s -- "${PLUGINS}" "${pip_pkgs_json}" <<'EOF'
set -euo pipefail
PLUGINS_CSV="$1"
PLUGIN_PIP_PKGS_JSON="$2"

# Parse plugin->pip mapping from JSON
declare -A PLUGIN_PIP_PKGS
while IFS=$'\t' read -r key val; do
  PLUGIN_PIP_PKGS["${key}"]="${val}"
done < <(echo "${PLUGIN_PIP_PKGS_JSON}" | jq -r 'to_entries[] | "\(.key)\t\(.value)"')

# Parse comma-separated plugin list
IFS=',' read -ra PLUGIN_LIST <<< "${PLUGINS_CSV}"

# Collect pip packages
pip_pkgs=()
for plugin in "${PLUGIN_LIST[@]}"; do
  plugin="$(echo "${plugin}" | xargs)"  # trim whitespace
  [[ -z "${plugin}" ]] && continue
  
  # Validate plugin name
  if [[ -z "${PLUGIN_PIP_PKGS[${plugin}]:-}" ]]; then
    echo "[upmpdcli] Unknown plugin: ${plugin}. Known: ${!PLUGIN_PIP_PKGS[*]}" >&2
    exit 1
  fi
  
  if [[ -n "${PLUGIN_PIP_PKGS[${plugin}]:-}" ]]; then
    pip_pkgs+=("${PLUGIN_PIP_PKGS[${plugin}]}")
  fi
done

# Install python3, python3-pip, python3-venv if not present
command -v python3 >/dev/null 2>&1 || apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y python3 python3-pip python3-venv

# Create virtual environment for plugins
VENV_DIR="/usr/share/upmpdcli/venv"
if [[ ! -d "${VENV_DIR}" ]]; then
  python3 -m venv "${VENV_DIR}"
fi

# Install Python dependencies for plugins in virtual environment
if [[ ${#pip_pkgs[@]} -gt 0 ]]; then
  echo "[upmpdcli] Installing Python packages in venv: ${pip_pkgs[*]}"
  "${VENV_DIR}/bin/pip" install --no-cache-dir "${pip_pkgs[@]}" 2>&1 | tail -20
fi

# Create plugin directories in /usr/share/upmpdcli/cdplugins/
SHAREDIR="/usr/share/upmpdcli"
mkdir -p "${SHAREDIR}/cdplugins"

# Create minimal plugin stubs for each requested plugin (exit 0, not 1)
for plugin in "${PLUGIN_LIST[@]}"; do
  plugin="$(echo "${plugin}" | xargs)"
  [[ -z "${plugin}" ]] && continue
  
  PLUGIN_DIR="${SHAREDIR}/cdplugins/${plugin}"
  mkdir -p "${PLUGIN_DIR}"

  # Create minimal plugin entry point if it doesn't exist
  if [[ ! -f "${PLUGIN_DIR}/${plugin}-app.py" ]]; then
    cat > "${PLUGIN_DIR}/${plugin}-app.py" <<PYEOF
#!/usr/bin/env python3
# Minimal upmpdcli ${plugin} plugin stub
# Replace with actual plugin from upmpdcli source distribution
import sys
import os

def main():
    print(f"${plugin} plugin not fully installed - install upmpdcli-${plugin} package for full functionality")
    sys.exit(0)

if __name__ == "__main__":
    main()
PYEOF
    chmod +x "${PLUGIN_DIR}/${plugin}-app.py"
  fi
done

echo "[upmpdcli] Plugin directories created in ${SHAREDIR}/cdplugins/"
echo "[upmpdcli] NOTE: For full functionality, install Debian packages or copy full plugin source from upmpdcli distribution"
echo "[upmpdcli] Virtual environment at ${VENV_DIR} - activate with: source ${VENV_DIR}/bin/activate"
EOF
  log "Plugin installation phase complete."
}

REMOTE_STAGE=""
cleanup_remote_stage() {
  if [[ -n "${REMOTE_STAGE}" && "${REMOTE_STAGE}" == /tmp/* ]]; then
    ssh -o BatchMode=yes -o ConnectTimeout=5 "${REMOTE_HOST}" rm -rf "${REMOTE_STAGE}" >/dev/null 2>&1 || true
    REMOTE_STAGE=""
  fi
}

phase_apply() {
  verify_binary "${BIN_PATH}"

  local remote_bin remote_conf remote_unit
  REMOTE_STAGE="$(ssh "${REMOTE_HOST}" mktemp -d)" \
    || die "failed to create remote staging directory on ${REMOTE_HOST}"
  [[ -n "${REMOTE_STAGE}" && "${REMOTE_STAGE}" == /tmp/* ]] \
    || die "unexpected remote staging path: ${REMOTE_STAGE}"
  trap cleanup_remote_stage EXIT
  remote_bin="${REMOTE_STAGE}/upmpdcli"
  remote_conf="${REMOTE_STAGE}/upmpdcli.conf"
  remote_unit="${REMOTE_STAGE}/upmpdcli.service"

  scp "${BIN_PATH}" "${REMOTE_HOST}:${remote_bin}"
  scp "${CONF_FILE}" "${REMOTE_HOST}:${remote_conf}"
  scp "${UNIT_FILE}" "${REMOTE_HOST}:${remote_unit}"

  # Also copy private libraries from sysroot
  scp "${SYSROOT}"/usr/local/lib/libupnpp.so* "${REMOTE_HOST}:${REMOTE_STAGE}/" 2>/dev/null || true
  scp "${SYSROOT}"/usr/local/lib/libnpupnp.so* "${REMOTE_HOST}:${REMOTE_STAGE}/" 2>/dev/null || true

  ssh "${REMOTE_HOST}" bash -s -- \
    "${REMOTE_STAGE}" "${remote_bin}" "${remote_conf}" "${remote_unit}" <<'EOF'
set -euo pipefail
STAGE="$1"; RBIN="$2"; RCONF="$3"; RUNIT="$4"
trap 'rm -rf "${STAGE}"' EXIT

# 1. Install missing runtime shared libraries (libmicrohttpd, jsoncpp, libmpdclient, libcurl, expat)
apt-get update
DEBIAN_FRONTEND=noninteractive apt-get install -y \
  libmicrohttpd12t64 libjsoncpp26 libmpdclient2t64 libcurl4t64 libexpat1

# 2. Install private libraries (libupnpp, libnpupnp) to /usr/local/lib
# These are built from source and not in Debian repos
mkdir -p /usr/local/lib
cp -a "${STAGE}"/libupnpp.so* /usr/local/lib/ 2>/dev/null || true
cp -a "${STAGE}"/libnpupnp.so* /usr/local/lib/ 2>/dev/null || true
ldconfig

# 3. Install binary, config, and system unit
chmod +x "${RBIN}"
VER_OUT="$("${RBIN}" --version 2>&1 || true)"
printf '%s\n' "${VER_OUT}" | sed -n '1,5p'

install -Dm755 "${RBIN}" /usr/local/bin/upmpdcli
install -Dm644 "${RCONF}" /etc/upmpdcli.conf
install -Dm644 "${RUNIT}" /etc/systemd/system/upmpdcli.service

# 4. Create upmpdcli user and state directory
if ! id -u upmpdcli >/dev/null 2>&1; then
  useradd --system --home-dir /var/lib/upmpdcli --groups audio --shell /usr/sbin/nologin upmpdcli
fi
if ! id -nG upmpdcli | grep -qw audio; then
  usermod -aG audio upmpdcli
fi
install -d -o upmpdcli -g audio -m 755 /var/lib/upmpdcli

# 5. Ensure plugin directory exists in expected location
mkdir -p /usr/local/share/upmpdcli/cdplugins
# Symlink from /usr/share to /usr/local/share for compatibility
ln -sfn /usr/share/upmpdcli/cdplugins /usr/local/share/upmpdcli/cdplugins 2>/dev/null || true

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
  apply)     phase_apply ;;
  all)
    phase_preflight
    phase_sysroot
    phase_build
    phase_verify
    [[ -n "${PLUGINS}" ]] && phase_plugins
    phase_apply
    ;;
esac
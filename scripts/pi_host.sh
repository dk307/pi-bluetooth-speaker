# Shared helper sourced by Pi build/deploy scripts to resolve REMOTE_HOST
# from the checked-in PI_IP file at the repository root when not overridden.

if [[ -z "${REMOTE_HOST:-}" ]]; then
  _pi_ip_file="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/PI_IP"
  if [[ ! -f "${_pi_ip_file}" ]]; then
    echo "ERROR: PI_IP file not found at ${_pi_ip_file}" >&2
    exit 1
  fi
  _pi_ip="$(tr -d '[:space:]' < "${_pi_ip_file}")"
  if [[ -z "${_pi_ip}" ]]; then
    echo "ERROR: PI_IP file is empty: ${_pi_ip_file}" >&2
    exit 1
  fi
  REMOTE_HOST="root@${_pi_ip}"
  unset _pi_ip_file _pi_ip
fi

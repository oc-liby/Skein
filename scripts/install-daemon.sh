#!/usr/bin/env bash
# Install, uninstall, or inspect the Skein daemon as a regular user/system
# service on Linux (systemd) or macOS (launchd). Re-running install is idempotent.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"

ACTION="install"
MODE="user"
BINARY=""
DATA_DIR=""
UNIT_DIR=""
NO_START=0
DRY_RUN=0

usage() {
  cat <<'EOF'
Usage: install-daemon.sh [install|uninstall|status] [options]

Options:
  --mode user|system   systemd/launchd scope (default: user)
  --binary PATH        skein-daemon executable (default: /usr/bin/skein-daemon or ~/.local/bin/skein-daemon)
  --data-dir PATH      explicit Skein data directory (default: daemon OS default)
  --unit-dir DIR       write/inspect the unit or plist in DIR without touching the service manager
  --no-start           write and enable, but do not start the service
  --dry-run            print the target path and rendered unit without writing
  -h, --help           show this help
EOF
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    install|uninstall|status)
      ACTION="$1"
      shift
      ;;
    --mode)
      [[ $# -ge 2 ]] || die "--mode requires a value"
      MODE="$2"
      shift 2
      ;;
    --binary)
      [[ $# -ge 2 ]] || die "--binary requires a value"
      BINARY="$2"
      shift 2
      ;;
    --data-dir)
      [[ $# -ge 2 ]] || die "--data-dir requires a value"
      DATA_DIR="$2"
      shift 2
      ;;
    --unit-dir)
      [[ $# -ge 2 ]] || die "--unit-dir requires a value"
      UNIT_DIR="$2"
      shift 2
      ;;
    --no-start)
      NO_START=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown argument: $1"
      ;;
  esac
done

[[ "${MODE}" == "user" || "${MODE}" == "system" ]] || die "--mode must be user or system"

case "$(uname -s)" in
  Linux) PLATFORM="linux" ;;
  Darwin) PLATFORM="macos" ;;
  *) die "this script supports Linux and macOS; use scripts/install-daemon.ps1 on Windows" ;;
esac

if [[ -z "${BINARY}" ]]; then
  if [[ "${MODE}" == "system" ]]; then
    BINARY="/usr/local/bin/skein-daemon"
  elif [[ -x "/usr/bin/skein-daemon" ]]; then
    BINARY="/usr/bin/skein-daemon"
  else
    BINARY="${HOME}/.local/bin/skein-daemon"
  fi
fi

[[ "${BINARY}" != *$'\n'* ]] || die "binary path must not contain a newline"
[[ "${DATA_DIR}" != *$'\n'* ]] || die "data directory must not contain a newline"

quote_unit_arg() {
  local value="$1"
  value="${value//%/%%}"
  if [[ "${value}" =~ [[:space:]] ]]; then
    value="${value//\\/\\\\}"
    value="${value//\"/\\\"}"
    printf '"%s"' "${value}"
  else
    printf '%s' "${value}"
  fi
}

xml_escape() {
  printf '%s' "$1" | sed \
    -e 's/&/\&amp;/g' \
    -e 's/</\&lt;/g' \
    -e 's/>/\&gt;/g' \
    -e 's/"/\&quot;/g'
}

render_linux_unit() {
  local template
  if [[ "${MODE}" == "user" ]]; then
    template="${ROOT_DIR}/deploy/systemd/skein-daemon-user.service"
  else
    template="${ROOT_DIR}/deploy/systemd/skein-daemon-system.service"
  fi
  [[ -f "${template}" ]] || die "missing unit template: ${template}"
  local exec_start
  exec_start="$(quote_unit_arg "${BINARY}")"
  if [[ -n "${DATA_DIR}" ]]; then
    exec_start="${exec_start} --data-dir $(quote_unit_arg "${DATA_DIR}") --log info"
  else
    exec_start="${exec_start} --log info"
  fi
  EXEC_START="${exec_start}" awk '
    /^ExecStart=/ { print "ExecStart=" ENVIRON["EXEC_START"]; next }
    { print }
  ' "${template}"
}

render_macos_plist() {
  local template="${ROOT_DIR}/deploy/launchd/dev.skein.daemon.plist"
  [[ -f "${template}" ]] || die "missing plist template: ${template}"
  local binary_xml
  binary_xml="$(xml_escape "${BINARY}")"
  local data_xml
  data_xml="$(xml_escape "${DATA_DIR}")"
  awk -v binary="${binary_xml}" -v data="${data_xml}" '
    {
      if ($0 ~ /<string>\/usr\/local\/bin\/skein-daemon<\/string>/) {
        print "    <string>" binary "</string>"
        if (data != "") {
          print "    <string>--data-dir</string>"
          print "    <string>" data "</string>"
        }
        next
      }
      print
    }
  ' "${template}"
}

if [[ "${PLATFORM}" == "linux" ]]; then
  if [[ -n "${UNIT_DIR}" ]]; then
    UNIT_PATH="${UNIT_DIR}/skein-daemon.service"
  elif [[ "${MODE}" == "user" ]]; then
    UNIT_PATH="${XDG_CONFIG_HOME:-${HOME}/.config}/systemd/user/skein-daemon.service"
  else
    UNIT_PATH="/etc/systemd/system/skein-daemon.service"
  fi
  RENDERED="$(render_linux_unit)"
else
  if [[ -n "${UNIT_DIR}" ]]; then
    PLIST_PATH="${UNIT_DIR}/dev.skein.daemon.plist"
  elif [[ "${MODE}" == "user" ]]; then
    PLIST_PATH="${HOME}/Library/LaunchAgents/dev.skein.daemon.plist"
  else
    PLIST_PATH="/Library/LaunchDaemons/dev.skein.daemon.plist"
  fi
  RENDERED="$(render_macos_plist)"
fi

write_rendered() {
  local target="$1"
  local content="$2"
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    printf '%s\n' "dry-run: would write ${target}"
    printf '%s\n' "${content}"
    return 0
  fi
  mkdir -p "$(dirname "${target}")"
  local temp
  temp="${target}.tmp.$$"
  printf '%s\n' "${content}" > "${temp}"
  chmod 0644 "${temp}"
  mv -f "${temp}" "${target}"
}

linux_service_available() {
  command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]
}

if [[ "${PLATFORM}" == "linux" ]]; then
  case "${ACTION}" in
    install)
      if [[ -z "${UNIT_DIR}" && ! -x "${BINARY}" ]]; then
        die "daemon binary is not executable: ${BINARY}"
      fi
      if [[ "${DRY_RUN}" -eq 0 ]]; then
        write_rendered "${UNIT_PATH}" "${RENDERED}"
        printf 'installed %s\n' "${UNIT_PATH}"
      else
        write_rendered "${UNIT_PATH}" "${RENDERED}"
      fi
      if [[ -z "${UNIT_DIR}" ]]; then
        if [[ "${MODE}" == "system" && "$(id -u)" -ne 0 ]]; then
          die "system mode requires root (run with sudo)"
        fi
        if [[ "${MODE}" == "system" ]]; then
          id -u skein >/dev/null 2>&1 || die "system mode requires a dedicated 'skein' user; create it with: sudo useradd --system --home /var/lib/skein --shell /usr/sbin/nologin skein"
          install -d -o skein -g skein -m 0750 "${DATA_DIR:-/var/lib/skein}"
        fi
        if ! linux_service_available; then
          printf 'warning: systemd is not running; unit written at %s but not enabled\n' "${UNIT_PATH}" >&2
          exit 0
        fi
        if [[ "${DRY_RUN}" -eq 1 ]]; then
          printf 'dry-run: systemctl %s daemon-reload\n' "${MODE}"
          printf 'dry-run: systemctl %s enable%s skein-daemon\n' "${MODE}" "$([[ "${NO_START}" -eq 1 ]] && printf '' || printf ' --now')"
          exit 0
        fi
        if [[ "${MODE}" == "user" ]]; then
          systemctl --user daemon-reload
          if [[ "${NO_START}" -eq 1 ]]; then
            systemctl --user enable skein-daemon
          else
            systemctl --user enable --now skein-daemon
          fi
        else
          systemctl daemon-reload
          if [[ "${NO_START}" -eq 1 ]]; then
            systemctl enable skein-daemon
          else
            systemctl enable --now skein-daemon
          fi
        fi
      fi
      ;;
    uninstall)
      if [[ "${DRY_RUN}" -eq 1 ]]; then
        printf 'dry-run: would remove %s\n' "${UNIT_PATH}"
        exit 0
      fi
      if [[ -z "${UNIT_DIR}" ]] && linux_service_available; then
        if [[ "${MODE}" == "user" ]]; then
          systemctl --user disable --now skein-daemon >/dev/null 2>&1 || true
        else
          systemctl disable --now skein-daemon >/dev/null 2>&1 || true
        fi
      fi
      rm -f "${UNIT_PATH}"
      if [[ -z "${UNIT_DIR}" ]] && linux_service_available; then
        if [[ "${MODE}" == "user" ]]; then
          systemctl --user daemon-reload >/dev/null 2>&1 || true
        else
          systemctl daemon-reload >/dev/null 2>&1 || true
        fi
      fi
      printf 'removed %s (user data is preserved)\n' "${UNIT_PATH}"
      ;;
    status)
      if [[ -n "${UNIT_DIR}" ]]; then
        if [[ -f "${UNIT_PATH}" ]]; then
          printf 'installed: %s\n' "${UNIT_PATH}"
          exit 0
        fi
        printf 'not installed: %s\n' "${UNIT_PATH}"
        exit 3
      fi
      if [[ ! -f "${UNIT_PATH}" ]]; then
        printf 'not installed: %s\n' "${UNIT_PATH}"
        exit 3
      fi
      if ! linux_service_available; then
        printf 'installed: %s (systemd unavailable)\n' "${UNIT_PATH}"
        exit 0
      fi
      if [[ "${MODE}" == "user" ]]; then
        systemctl --user status --no-pager skein-daemon
      else
        systemctl status --no-pager skein-daemon
      fi
      ;;
  esac
else
  macos_service_available() {
    command -v launchctl >/dev/null 2>&1
  }
  case "${ACTION}" in
    install)
      if [[ -z "${UNIT_DIR}" && ! -x "${BINARY}" ]]; then
        die "daemon binary is not executable: ${BINARY}"
      fi
      if [[ -z "${UNIT_DIR}" && "${MODE}" == "system" && "$(id -u)" -ne 0 ]]; then
        die "system mode requires root (run with sudo)"
      fi
      if [[ "${DRY_RUN}" -eq 1 ]]; then
        write_rendered "${PLIST_PATH}" "${RENDERED}"
        exit 0
      fi
      write_rendered "${PLIST_PATH}" "${RENDERED}"
      printf 'installed %s\n' "${PLIST_PATH}"
      if [[ -z "${UNIT_DIR}" ]] && macos_service_available; then
        if [[ "${MODE}" == "user" ]]; then
          domain="gui/$(id -u)"
          launchctl bootout "${domain}/dev.skein.daemon" >/dev/null 2>&1 || true
          launchctl bootstrap "${domain}" "${PLIST_PATH}"
          if [[ "${NO_START}" -eq 0 ]]; then
            launchctl kickstart -k "${domain}/dev.skein.daemon"
          fi
        else
          launchctl bootout system/dev.skein.daemon >/dev/null 2>&1 || true
          launchctl bootstrap system "${PLIST_PATH}"
          if [[ "${NO_START}" -eq 0 ]]; then
            launchctl kickstart -k system/dev.skein.daemon
          fi
        fi
      fi
      ;;
    uninstall)
      if [[ "${DRY_RUN}" -eq 1 ]]; then
        printf 'dry-run: would remove %s\n' "${PLIST_PATH}"
        exit 0
      fi
      if [[ -z "${UNIT_DIR}" ]] && macos_service_available; then
        if [[ "${MODE}" == "user" ]]; then
          launchctl bootout "gui/$(id -u)/dev.skein.daemon" >/dev/null 2>&1 || true
        else
          launchctl bootout system/dev.skein.daemon >/dev/null 2>&1 || true
        fi
      fi
      rm -f "${PLIST_PATH}"
      printf 'removed %s (user data is preserved)\n' "${PLIST_PATH}"
      ;;
    status)
      if [[ -n "${UNIT_DIR}" ]]; then
        if [[ -f "${PLIST_PATH}" ]]; then
          printf 'installed: %s\n' "${PLIST_PATH}"
          exit 0
        fi
        printf 'not installed: %s\n' "${PLIST_PATH}"
        exit 3
      fi
      if [[ ! -f "${PLIST_PATH}" ]]; then
        printf 'not installed: %s\n' "${PLIST_PATH}"
        exit 3
      fi
      if [[ "${MODE}" == "user" ]]; then
        launchctl print "gui/$(id -u)/dev.skein.daemon"
      else
        launchctl print system/dev.skein.daemon
      fi
      ;;
  esac
fi

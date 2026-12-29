#!/usr/bin/env bash
# Build macOS app, DMG, and pkg artifacts with bundled sidecars and a
# LaunchAgent for the local daemon. Signing/notarization runs when Apple
# Developer ID environment variables are configured.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
OUT_DIR="${OUT_DIR:-${ROOT_DIR}/dist/macos}"
WORK_DIR="${ROOT_DIR}/target/package-macos"
TARGET_DIR="${CARGO_TARGET_DIR:-${ROOT_DIR}/target}"
SKIP_BUILD=0
SKIP_SIGN=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-build) SKIP_BUILD=1; shift ;;
    --skip-sign) SKIP_SIGN=1; shift ;;
    --output)
      [[ $# -ge 2 ]] || { echo "error: --output requires a directory" >&2; exit 1; }
      OUT_DIR="$2"
      shift 2
      ;;
    -h|--help)
      echo "usage: package-macos.sh [--skip-build] [--skip-sign] [--output DIR]"
      exit 0
      ;;
    *) echo "error: unknown argument: $1" >&2; exit 1 ;;
  esac
done

[[ "$(uname -s)" == "Darwin" ]] || {
  echo "error: package-macos.sh must run on macOS" >&2
  exit 1
}
command -v cargo >/dev/null 2>&1 || { echo "error: cargo is required" >&2; exit 1; }
command -v pkgbuild >/dev/null 2>&1 || { echo "error: pkgbuild is required" >&2; exit 1; }
command -v hdiutil >/dev/null 2>&1 || { echo "error: hdiutil is required" >&2; exit 1; }

VERSION="$(awk -F'"' '/^version = "/ { print $2; exit }' "${ROOT_DIR}/Cargo.toml")"
[[ -n "${VERSION}" ]] || { echo "error: cannot read workspace version" >&2; exit 1; }
TARGET="$(rustc -vV | awk '/^host:/ { print $2 }')"
[[ -n "${TARGET}" ]] || { echo "error: cannot determine Rust target triple" >&2; exit 1; }

if [[ "${SKIP_BUILD}" -eq 0 ]]; then
  if [[ ! -d "${ROOT_DIR}/crates/skein-gui/frontend/node_modules" ]]; then
    npm ci --prefix "${ROOT_DIR}/crates/skein-gui/frontend"
  fi
  npm run build --prefix "${ROOT_DIR}/crates/skein-gui/frontend"
  cargo build --release --locked \
    -p skein-gui -p skein-daemon -p skein-cli -p skein-agent -p skein-server
fi

BIN_DIR="${TARGET_DIR}/release"
for binary in skein-gui skein-daemon skein skein-agent skein-server; do
  [[ -x "${BIN_DIR}/${binary}" ]] || {
    echo "error: missing release binary ${BIN_DIR}/${binary}" >&2
    exit 1
  }
done

mkdir -p "${ROOT_DIR}/crates/skein-gui/binaries" "${WORK_DIR}" "${OUT_DIR}"
install -m 0755 "${BIN_DIR}/skein-daemon" \
  "${ROOT_DIR}/crates/skein-gui/binaries/skein-daemon-${TARGET}"
install -m 0755 "${BIN_DIR}/skein" \
  "${ROOT_DIR}/crates/skein-gui/binaries/skein-${TARGET}"
install -m 0755 "${BIN_DIR}/skein-agent" \
  "${ROOT_DIR}/crates/skein-gui/binaries/skein-agent-${TARGET}"

OVERRIDE="${WORK_DIR}/tauri.macos.override.json"
cat > "${OVERRIDE}" <<'JSON'
{
  "bundle": {
    "externalBin": ["binaries/skein-daemon", "binaries/skein", "binaries/skein-agent"]
  }
}
JSON

if command -v tauri >/dev/null 2>&1; then
  TAURI_CMD=(tauri)
elif cargo tauri --version >/dev/null 2>&1; then
  TAURI_CMD=(cargo tauri)
else
  echo "error: Tauri CLI v2 is required (npm install -g @tauri-apps/cli@^2 or cargo install tauri-cli)" >&2
  exit 1
fi

"${TAURI_CMD[@]}" build --config "${OVERRIDE}" --bundles app

APP_PATH="$(find "${TARGET_DIR}/release/bundle/macos" -maxdepth 1 -name '*.app' -type d | head -1)"
[[ -n "${APP_PATH}" && -x "${APP_PATH}/Contents/MacOS/skein-daemon" && -x "${APP_PATH}/Contents/MacOS/skein-agent" ]] || {
  echo "error: Skein.app or its bundled skein-daemon/skein-agent sidecars were not found" >&2
  exit 1
}

if [[ "${SKIP_SIGN}" -eq 0 ]]; then
  REQUIRE_SIGNING="${REQUIRE_SIGNING:-0}" "${SCRIPT_DIR}/sign-macos.sh" "${APP_PATH}"
fi

ARCH="$(uname -m)"
DMG_NAME="skein-${VERSION}-macos-${ARCH}.dmg"
PKG_NAME="skein-${VERSION}-macos-${ARCH}.pkg"
DMG_PATH="${OUT_DIR}/${DMG_NAME}"
PKG_PATH="${OUT_DIR}/${PKG_NAME}"
rm -f "${DMG_PATH}" "${PKG_PATH}"

DMG_STAGE="${WORK_DIR}/dmg"
rm -rf "${DMG_STAGE}"
mkdir -p "${DMG_STAGE}"
cp -R "${APP_PATH}" "${DMG_STAGE}/Skein.app"
ln -s /Applications "${DMG_STAGE}/Applications"
hdiutil create -volname "Skein" -srcfolder "${DMG_STAGE}" -ov -format UDZO "${DMG_PATH}" >/dev/null

PKG_ROOT="${WORK_DIR}/pkg-root"
rm -rf "${PKG_ROOT}"
mkdir -p "${PKG_ROOT}/Applications" "${PKG_ROOT}/Library/LaunchAgents" \
  "${PKG_ROOT}/usr/local/bin" "${PKG_ROOT}/usr/local/share/doc/skein"
cp -R "${APP_PATH}" "${PKG_ROOT}/Applications/Skein.app"
for binary in skein skein-daemon skein-agent skein-server; do
  install -m 0755 "${BIN_DIR}/${binary}" "${PKG_ROOT}/usr/local/bin/${binary}"
done
install -m 0644 "${ROOT_DIR}/deploy/launchd/dev.skein.daemon.plist" \
  "${PKG_ROOT}/Library/LaunchAgents/dev.skein.daemon.plist"
install -m 0644 "${ROOT_DIR}/README.md" "${PKG_ROOT}/usr/local/share/doc/skein/README.md"
install -m 0644 "${ROOT_DIR}/THIRD_PARTY_LICENSES.md" \
  "${PKG_ROOT}/usr/local/share/doc/skein/THIRD_PARTY_LICENSES.md"
install -m 0644 "${ROOT_DIR}/sbom.cdx.json" \
  "${PKG_ROOT}/usr/local/share/doc/skein/sbom.cdx.json"
if [[ -d "${ROOT_DIR}/docs" ]]; then
  mkdir -p "${PKG_ROOT}/usr/local/share/doc/skein/docs"
  cp -R "${ROOT_DIR}/docs/." "${PKG_ROOT}/usr/local/share/doc/skein/docs/"
  find "${PKG_ROOT}/usr/local/share/doc/skein/docs" -type f -exec chmod 0644 {} +
fi
pkgbuild --root "${PKG_ROOT}" \
  --identifier dev.skein.ssh-manager.pkg \
  --version "${VERSION}" \
  --install-location / \
  "${PKG_PATH}"

if [[ "${SKIP_SIGN}" -eq 0 ]]; then
  REQUIRE_SIGNING="${REQUIRE_SIGNING:-0}" "${SCRIPT_DIR}/sign-macos.sh" "${DMG_PATH}"
  REQUIRE_SIGNING="${REQUIRE_SIGNING:-0}" "${SCRIPT_DIR}/sign-macos.sh" "${PKG_PATH}"
fi

(
  cd "${OUT_DIR}"
  shasum -a 256 "${DMG_NAME}" "${PKG_NAME}" > SHA256SUMS
)
printf 'built:\n  %s\n  %s\n  %s\n' "${DMG_PATH}" "${PKG_PATH}" "${OUT_DIR}/SHA256SUMS"

#!/usr/bin/env bash
# Build Linux release binaries and produce an installable .deb plus a portable
# .tar.gz archive. The script is safe to re-run.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
OUT_DIR="${OUT_DIR:-${ROOT_DIR}/dist/linux}"
WORK_DIR="${ROOT_DIR}/target/package-linux"
TARGET_DIR="${CARGO_TARGET_DIR:-${ROOT_DIR}/target}"
SKIP_BUILD=0

usage() {
  cat <<'EOF'
Usage: package-linux.sh [--skip-build] [--output DIR]

Produces:
  dist/linux/skein_<version>_<arch>.deb
  dist/linux/skein-<version>-linux-<arch>.tar.gz
  dist/linux/SHA256SUMS
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-build) SKIP_BUILD=1; shift ;;
    --output)
      [[ $# -ge 2 ]] || { echo "error: --output requires a directory" >&2; exit 1; }
      OUT_DIR="$2"
      shift 2
      ;;
    -h|--help) usage; exit 0 ;;
    *) echo "error: unknown argument: $1" >&2; exit 1 ;;
  esac
done

command -v dpkg-deb >/dev/null 2>&1 || { echo "error: dpkg-deb is required" >&2; exit 1; }
command -v tar >/dev/null 2>&1 || { echo "error: tar is required" >&2; exit 1; }

VERSION="$(awk -F'"' '/^version = "/ { print $2; exit }' "${ROOT_DIR}/Cargo.toml")"
[[ -n "${VERSION}" ]] || { echo "error: cannot read workspace version" >&2; exit 1; }

case "$(uname -m)" in
  x86_64|amd64) DEB_ARCH="amd64"; TAR_ARCH="x86_64" ;;
  aarch64|arm64) DEB_ARCH="arm64"; TAR_ARCH="aarch64" ;;
  *) echo "error: unsupported architecture: $(uname -m)" >&2; exit 1 ;;
esac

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
    echo "error: missing release binary ${BIN_DIR}/${binary}; run without --skip-build" >&2
    exit 1
  }
done

rm -rf "${WORK_DIR}"
mkdir -p "${WORK_DIR}" "${OUT_DIR}"

STAGE="${WORK_DIR}/skein_${VERSION}_${DEB_ARCH}"
mkdir -p \
  "${STAGE}/DEBIAN" \
  "${STAGE}/usr/bin" \
  "${STAGE}/usr/share/applications" \
  "${STAGE}/usr/share/icons/hicolor/32x32/apps" \
  "${STAGE}/usr/share/icons/hicolor/128x128/apps" \
  "${STAGE}/usr/lib/systemd/user" \
  "${STAGE}/usr/lib/skein" \
  "${STAGE}/usr/share/doc/skein"

for binary in skein-gui skein-daemon skein skein-agent skein-server; do
  install -m 0755 "${BIN_DIR}/${binary}" "${STAGE}/usr/bin/${binary}"
done
install -m 0644 "${ROOT_DIR}/deploy/linux/skein.desktop" \
  "${STAGE}/usr/share/applications/dev.skein.ssh-manager.desktop"
install -m 0644 "${ROOT_DIR}/crates/skein-gui/icons/32x32.png" \
  "${STAGE}/usr/share/icons/hicolor/32x32/apps/dev.skein.ssh-manager.png"
install -m 0644 "${ROOT_DIR}/crates/skein-gui/icons/128x128.png" \
  "${STAGE}/usr/share/icons/hicolor/128x128/apps/dev.skein.ssh-manager.png"
install -m 0644 "${ROOT_DIR}/deploy/systemd/skein-daemon-user.service" \
  "${STAGE}/usr/lib/systemd/user/skein-daemon.service"
install -m 0755 "${ROOT_DIR}/scripts/install-daemon.sh" \
  "${STAGE}/usr/lib/skein/install-daemon.sh"
install -m 0755 "${ROOT_DIR}/scripts/backup-data.py" \
  "${STAGE}/usr/lib/skein/backup-data.py"
install -m 0755 "${ROOT_DIR}/scripts/verify-update.py" \
  "${STAGE}/usr/lib/skein/verify-update.py"

install -m 0644 "${ROOT_DIR}/README.md" "${STAGE}/usr/share/doc/skein/README.md"
install -m 0644 "${ROOT_DIR}/THIRD_PARTY_LICENSES.md" \
  "${STAGE}/usr/share/doc/skein/THIRD_PARTY_LICENSES.md"
install -m 0644 "${ROOT_DIR}/sbom.cdx.json" "${STAGE}/usr/share/doc/skein/sbom.cdx.json"
if [[ -d "${ROOT_DIR}/docs" ]]; then
  mkdir -p "${STAGE}/usr/share/doc/skein/docs"
  cp -R "${ROOT_DIR}/docs/." "${STAGE}/usr/share/doc/skein/docs/"
  find "${STAGE}/usr/share/doc/skein/docs" -type f -exec chmod 0644 {} +
fi

cat > "${STAGE}/DEBIAN/control" <<EOF
Package: skein
Version: ${VERSION}
Section: net
Priority: optional
Architecture: ${DEB_ARCH}
Maintainer: Skein Project <maintainers@skein.example>
Depends: libc6, libgtk-3-0, libwebkit2gtk-4.1-0, libayatana-appindicator3-1
Recommends: openssh-client, systemd, iproute2, ca-certificates
Description: Local-first SSH manager, terminal and virtual-LAN workbench
 Skein combines a native SSH connection manager, multi-tab terminal, SFTP
 transfers, a local daemon/CLI control plane, virtual-LAN node support, and
 P2P service forwarding. Client builds do not include any official server.
EOF

cat > "${STAGE}/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q /usr/share/icons/hicolor || true
fi
exit 0
EOF
cat > "${STAGE}/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q /usr/share/icons/hicolor || true
fi
exit 0
EOF
chmod 0755 "${STAGE}/DEBIAN/postinst" "${STAGE}/DEBIAN/postrm"

DEB_PATH="${OUT_DIR}/skein_${VERSION}_${DEB_ARCH}.deb"
dpkg-deb --root-owner-group --build "${STAGE}" "${DEB_PATH}" >/dev/null

TAR_STAGE="${WORK_DIR}/skein-${VERSION}-linux-${TAR_ARCH}"
mkdir -p \
  "${TAR_STAGE}/bin" \
  "${TAR_STAGE}/share/applications" \
  "${TAR_STAGE}/share/icons/hicolor/128x128/apps" \
  "${TAR_STAGE}/share/doc/skein" \
  "${TAR_STAGE}/deploy/systemd" \
  "${TAR_STAGE}/deploy/launchd" \
  "${TAR_STAGE}/scripts"
for binary in skein-gui skein-daemon skein skein-agent skein-server; do
  install -m 0755 "${BIN_DIR}/${binary}" "${TAR_STAGE}/bin/${binary}"
done
install -m 0644 "${ROOT_DIR}/deploy/linux/skein.desktop" \
  "${TAR_STAGE}/share/applications/dev.skein.ssh-manager.desktop"
install -m 0644 "${ROOT_DIR}/crates/skein-gui/icons/128x128.png" \
  "${TAR_STAGE}/share/icons/hicolor/128x128/apps/dev.skein.ssh-manager.png"
install -m 0644 "${ROOT_DIR}/README.md" "${TAR_STAGE}/share/doc/skein/README.md"
install -m 0644 "${ROOT_DIR}/THIRD_PARTY_LICENSES.md" \
  "${TAR_STAGE}/share/doc/skein/THIRD_PARTY_LICENSES.md"
install -m 0644 "${ROOT_DIR}/sbom.cdx.json" "${TAR_STAGE}/share/doc/skein/sbom.cdx.json"
install -m 0644 "${ROOT_DIR}/deploy/systemd/skein-daemon-user.service" \
  "${TAR_STAGE}/deploy/systemd/skein-daemon-user.service"
install -m 0644 "${ROOT_DIR}/deploy/systemd/skein-daemon-system.service" \
  "${TAR_STAGE}/deploy/systemd/skein-daemon-system.service"
install -m 0644 "${ROOT_DIR}/deploy/launchd/dev.skein.daemon.plist" \
  "${TAR_STAGE}/deploy/launchd/dev.skein.daemon.plist"
install -m 0755 "${ROOT_DIR}/scripts/install-daemon.sh" \
  "${TAR_STAGE}/scripts/install-daemon.sh"
install -m 0755 "${ROOT_DIR}/scripts/backup-data.py" \
  "${TAR_STAGE}/scripts/backup-data.py"
install -m 0755 "${ROOT_DIR}/scripts/verify-update.py" \
  "${TAR_STAGE}/scripts/verify-update.py"
if [[ -d "${ROOT_DIR}/docs" ]]; then
  cp -R "${ROOT_DIR}/docs" "${TAR_STAGE}/share/doc/skein/docs"
  find "${TAR_STAGE}/share/doc/skein/docs" -type f -exec chmod 0644 {} +
fi

TAR_PATH="${OUT_DIR}/skein-${VERSION}-linux-${TAR_ARCH}.tar.gz"
tar -C "${WORK_DIR}" -czf "${TAR_PATH}" "$(basename "${TAR_STAGE}")"

(
  cd "${OUT_DIR}"
  sha256sum "$(basename "${DEB_PATH}")" "$(basename "${TAR_PATH}")" > SHA256SUMS
)

printf 'built:\n  %s\n  %s\n  %s\n' \
  "${DEB_PATH}" "${TAR_PATH}" "${OUT_DIR}/SHA256SUMS"

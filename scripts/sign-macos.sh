#!/usr/bin/env bash
# Template for Developer ID signing and optional notarization on macOS.
# Requires APPLE_SIGNING_IDENTITY (Developer ID Application) for app/dmg
# signing and APPLE_INSTALLER_IDENTITY (Developer ID Installer) for pkg.
# Notarization uses APPLE_NOTARY_PROFILE (xcrun notarytool keychain profile)
# or APPLE_ID + APPLE_TEAM_ID + APPLE_APP_PASSWORD.
set -euo pipefail

if [[ $# -lt 1 ]]; then
  echo "usage: sign-macos.sh <artifact.app|artifact.dmg|artifact.pkg>" >&2
  exit 1
fi

ARTIFACT="$1"
[[ -e "${ARTIFACT}" ]] || { echo "error: artifact not found: ${ARTIFACT}" >&2; exit 1; }

case "${ARTIFACT}" in
  *.app|*.dmg)
    if [[ -z "${APPLE_SIGNING_IDENTITY:-}" ]]; then
      if [[ "${REQUIRE_SIGNING:-0}" == "1" ]]; then
        echo "error: APPLE_SIGNING_IDENTITY is required" >&2
        exit 1
      fi
      echo "warning: APPLE_SIGNING_IDENTITY is not set; skipping signing for ${ARTIFACT}" >&2
      exit 0
    fi
    if [[ -d "${ARTIFACT}" ]]; then
      codesign --force --deep --options runtime --timestamp --sign "${APPLE_SIGNING_IDENTITY}" "${ARTIFACT}"
    else
      codesign --force --timestamp --sign "${APPLE_SIGNING_IDENTITY}" "${ARTIFACT}"
    fi
    codesign --verify --deep --strict --verbose=2 "${ARTIFACT}"
    ;;
  *.pkg)
    if [[ -z "${APPLE_INSTALLER_IDENTITY:-}" ]]; then
      echo "warning: APPLE_INSTALLER_IDENTITY is not set; skipping signing for ${ARTIFACT}" >&2
      exit 0
    fi
    SIGNED="${ARTIFACT%.pkg}-signed.pkg"
    productsign --sign "${APPLE_INSTALLER_IDENTITY}" "${ARTIFACT}" "${SIGNED}"
    mv -f "${SIGNED}" "${ARTIFACT}"
    pkgutil --check-signature "${ARTIFACT}"
    ;;
  *)
    echo "error: unsupported artifact type: ${ARTIFACT}" >&2
    exit 1
    ;;
esac

if [[ -n "${APPLE_NOTARY_PROFILE:-}" ]]; then
  xcrun notarytool submit "${ARTIFACT}" --keychain-profile "${APPLE_NOTARY_PROFILE}" --wait
  xcrun stapler staple "${ARTIFACT}"
elif [[ -n "${APPLE_ID:-}" && -n "${APPLE_TEAM_ID:-}" && -n "${APPLE_APP_PASSWORD:-}" ]]; then
  xcrun notarytool submit "${ARTIFACT}" \
    --apple-id "${APPLE_ID}" --team-id "${APPLE_TEAM_ID}" --password "${APPLE_APP_PASSWORD}" --wait
  xcrun stapler staple "${ARTIFACT}"
else
  echo "warning: notarization credentials are not configured; notarization skipped" >&2
fi

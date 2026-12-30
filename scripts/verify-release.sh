#!/usr/bin/env bash
# Verify release checksums and optional GPG signature for a release directory.
set -euo pipefail

DIR="${1:-dist/release}"
[[ -d "${DIR}" ]] || { echo "error: release directory not found: ${DIR}" >&2; exit 1; }
cd "${DIR}"

if [[ -f SHA256SUMS.asc ]]; then
  if [[ -z "${SKEIN_GPG_PUBLIC_KEY:-}" ]]; then
    echo "error: SHA256SUMS.asc is present; set SKEIN_GPG_PUBLIC_KEY to the trusted key file" >&2
    exit 1
  fi
  gpg --batch --verify --no-default-keyring --keyring "${SKEIN_GPG_PUBLIC_KEY}" SHA256SUMS.asc SHA256SUMS
fi
if command -v sha256sum >/dev/null 2>&1; then
  sha256sum -c SHA256SUMS
elif command -v shasum >/dev/null 2>&1; then
  shasum -a 256 -c SHA256SUMS
else
  echo "error: sha256sum or shasum is required" >&2
  exit 1
fi

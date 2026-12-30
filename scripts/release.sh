#!/usr/bin/env bash
# Build, test, package, hash, and prepare a signed-update manifest for the
# current platform. Signing keys are supplied through environment variables;
# missing keys leave an explicit unsigned template rather than a fake signature.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
SKIP_TESTS=0
SKIP_BUILD=0
BASE_URL=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-tests) SKIP_TESTS=1; shift ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    --base-url)
      [[ $# -ge 2 ]] || { echo "error: --base-url requires a value" >&2; exit 1; }
      BASE_URL="$2"
      shift 2
      ;;
    -h|--help)
      cat <<'EOF'
Usage: release.sh [--skip-tests] [--skip-build] [--base-url URL]

Environment signing hooks:
  SKEIN_UPDATE_SIGNING_KEY   Ed25519 PEM private key for update-manifest.json.sig
  SKEIN_GPG_KEY              GPG key id for SHA256SUMS.asc
EOF
      exit 0
      ;;
    *) echo "error: unknown argument: $1" >&2; exit 1 ;;
  esac
done

cd "${ROOT_DIR}"
VERSION="$(awk -F'"' '/^version = "/ { print $2; exit }' Cargo.toml)"
[[ -n "${VERSION}" ]] || { echo "error: cannot read workspace version" >&2; exit 1; }
RELEASE_DIR="${ROOT_DIR}/dist/release/v${VERSION}"

if [[ "${SKIP_TESTS}" -eq 0 ]]; then
  npm test --prefix crates/skein-gui/frontend
  npm run build --prefix crates/skein-gui/frontend
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo build -p skein-daemon
  cargo test --workspace
  python3 scripts/generate-supply-chain.py --check
fi

PLATFORM="$(uname -s)"
case "${PLATFORM}" in
  Linux)
    if [[ "${SKIP_BUILD}" -eq 1 ]]; then
      "${SCRIPT_DIR}/package-linux.sh" --skip-build --output "${RELEASE_DIR}"
    else
      "${SCRIPT_DIR}/package-linux.sh" --output "${RELEASE_DIR}"
    fi
    ;;
  Darwin)
    if [[ "${SKIP_BUILD}" -eq 1 ]]; then
      "${SCRIPT_DIR}/package-macos.sh" --skip-build --output "${RELEASE_DIR}"
    else
      "${SCRIPT_DIR}/package-macos.sh" --output "${RELEASE_DIR}"
    fi
    ;;
  *)
    echo "error: use scripts/package-windows.ps1 on Windows" >&2
    exit 1
    ;;
esac

for file in README.md THIRD_PARTY_LICENSES.md sbom.cdx.json; do
  [[ -f "${file}" ]] && cp -f "${file}" "${RELEASE_DIR}/"
done
if [[ -f "docs/releases/v${VERSION}.md" ]]; then
  cp -f "docs/releases/v${VERSION}.md" "${RELEASE_DIR}/RELEASE_NOTES.md"
elif [[ -f "docs/releases/README.md" ]]; then
  cp -f "docs/releases/README.md" "${RELEASE_DIR}/RELEASE_NOTES.md"
fi

MANIFEST_ARGS=(
  --version "${VERSION}"
  --release-dir "${RELEASE_DIR}"
  --output "${RELEASE_DIR}/update-manifest.json"
)
if [[ -n "${BASE_URL}" ]]; then
  MANIFEST_ARGS+=(--base-url "${BASE_URL}")
fi
python3 "${SCRIPT_DIR}/build-update-manifest.py" "${MANIFEST_ARGS[@]}"

(
  cd "${RELEASE_DIR}"
  files=()
  while IFS= read -r -d '' file; do
    base="${file#./}"
    case "${base}" in
      SHA256SUMS|SHA256SUMS.asc|update-manifest.json|update-manifest.json.sig) continue ;;
    esac
    files+=("${file}")
  done < <(find . -maxdepth 1 -type f -print0 | sort -z)
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "${files[@]}" | sed 's#  \./#  #' > SHA256SUMS
  else
    shasum -a 256 "${files[@]}" | sed 's#  \./#  #' > SHA256SUMS
  fi
)

if [[ -n "${SKEIN_UPDATE_SIGNING_KEY:-}" ]]; then
  [[ -f "${SKEIN_UPDATE_SIGNING_KEY}" ]] || {
    echo "error: SKEIN_UPDATE_SIGNING_KEY does not point to a file" >&2
    exit 1
  }
  openssl pkeyutl -sign -inkey "${SKEIN_UPDATE_SIGNING_KEY}" -rawin \
    -in "${RELEASE_DIR}/update-manifest.json" \
    -out "${RELEASE_DIR}/update-manifest.json.sig"
  echo "signed update manifest with ${SKEIN_UPDATE_SIGNING_KEY}"
else
  echo "note: SKEIN_UPDATE_SIGNING_KEY is unset; update-manifest.json.sig was not created" >&2
fi

if [[ -n "${SKEIN_GPG_KEY:-}" ]]; then
  gpg --batch --yes --armor --local-user "${SKEIN_GPG_KEY}" \
    --detach-sign --output "${RELEASE_DIR}/SHA256SUMS.asc" "${RELEASE_DIR}/SHA256SUMS"
  echo "signed SHA256SUMS with GPG key ${SKEIN_GPG_KEY}"
else
  echo "note: SKEIN_GPG_KEY is unset; SHA256SUMS.asc was not created" >&2
fi

printf 'release directory: %s\n' "${RELEASE_DIR}"
find "${RELEASE_DIR}" -maxdepth 1 -type f -exec basename {} \; | sort | sed 's/^/  /'

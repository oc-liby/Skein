#!/usr/bin/env python3
"""Verify an update manifest signature and one local release asset.

Signature verification uses OpenSSL Ed25519 (`pkeyutl -verify -rawin`). No
network access is performed; download/confirmation/install remain explicit UI
or operator actions.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import Any


def parse_version(value: str) -> tuple[tuple[int, int, int], bool]:
    cleaned = value.strip().lstrip("v")
    match = re.match(r"^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?", cleaned)
    if not match:
        raise SystemExit(f"invalid semantic version: {value}")
    core = (int(match.group(1)), int(match.group(2)), int(match.group(3)))
    return core, match.group(4) is None


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def verify_signature(manifest: Path, signature: Path, public_key: Path) -> None:
    command = [
        "openssl",
        "pkeyutl",
        "-verify",
        "-pubin",
        "-inkey",
        str(public_key),
        "-rawin",
        "-in",
        str(manifest),
        "-sigfile",
        str(signature),
    ]
    result = subprocess.run(command, capture_output=True, text=True)
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise SystemExit(f"manifest signature verification failed: {detail}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--signature", type=Path, required=True)
    parser.add_argument("--public-key", type=Path, required=True)
    parser.add_argument("--asset", type=Path, required=True)
    parser.add_argument("--current-version", default="0.0.0")
    parser.add_argument("--platform", default="")
    parser.add_argument("--arch", default="")
    args = parser.parse_args()

    for path in (args.manifest, args.signature, args.public_key, args.asset):
        if not path.is_file():
            raise SystemExit(f"file not found: {path}")

    verify_signature(args.manifest, args.signature, args.public_key)
    manifest: dict[str, Any] = json.loads(args.manifest.read_text(encoding="utf-8"))
    if manifest.get("schema") not in {"skein.update.v1", "vela.update.v1"}:
        raise SystemExit(
            f"unsupported manifest schema: {manifest.get('schema')} "
            "(expected skein.update.v1 or legacy vela.update.v1)"
        )
    if not manifest.get("signature_required", True):
        raise SystemExit("manifest has signature_required=false; refusing unsigned update mode")

    version, version_stable = parse_version(str(manifest.get("version", "0")))
    current = parse_version(args.current_version)
    minimum = parse_version(str(manifest.get("min_version", "0.0.0")))
    current_core, current_stable = current
    min_core, _ = minimum
    is_newer = version > current_core or (
        version == current_core and version_stable and not current_stable
    )
    if not is_newer:
        raise SystemExit(
            f"manifest version {manifest.get('version')} is not newer than {args.current_version}"
        )
    if current_core < min_core:
        raise SystemExit(
            f"current version {args.current_version} is below min_version {manifest.get('min_version')}"
        )

    asset_hash = sha256_file(args.asset)
    asset_size = args.asset.stat().st_size
    candidates = [
        item for item in manifest.get("assets", []) if item.get("name") == args.asset.name
    ]
    if args.platform:
        candidates = [item for item in candidates if item.get("platform") == args.platform]
    if args.arch:
        candidates = [item for item in candidates if item.get("arch") == args.arch]
    if not candidates:
        raise SystemExit(f"asset {args.asset.name} is not present in the signed manifest")
    entry = candidates[0]
    if int(entry.get("size", -1)) != asset_size:
        raise SystemExit(
            f"asset size mismatch: expected {entry.get('size')}, got {asset_size}"
        )
    if entry.get("sha256") != asset_hash:
        raise SystemExit(
            f"asset SHA-256 mismatch: expected {entry.get('sha256')}, got {asset_hash}"
        )

    print(
        json.dumps(
            {
                "verified": True,
                "version": manifest.get("version"),
                "current_version": args.current_version,
                "asset": args.asset.name,
                "sha256": asset_hash,
                "signature_verified": True,
            },
            indent=2,
        )
    )


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit(130)

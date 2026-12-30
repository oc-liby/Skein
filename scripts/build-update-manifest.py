#!/usr/bin/env python3
"""Build a signed-update manifest from release artifacts.

The product ships no official update server. Release artifacts and manifest
signatures are distributed through a user-selected channel (local media,
self-hosted HTTPS, enterprise package feed, or a public release page).
"""

from __future__ import annotations

import argparse
import hashlib
import json
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

ARCH_ALIASES = {
    "amd64": "x86_64",
    "x64": "x86_64",
    "x86_64": "x86_64",
    "arm64": "aarch64",
    "aarch64": "aarch64",
}

EXTENSIONS = (
    (".tar.gz", "tar.gz"),
    (".deb", "deb"),
    (".rpm", "rpm"),
    (".msi", "msi"),
    (".exe", "nsis"),
    (".dmg", "dmg"),
    (".pkg", "pkg"),
    (".zip", "zip"),
    (".appimage", "appimage"),
)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def classify(name: str) -> tuple[str, str, str] | None:
    lowered = name.lower()
    kind = None
    for suffix, candidate in EXTENSIONS:
        if lowered.endswith(suffix):
            kind = candidate
            break
    if kind is None:
        return None

    if kind in {"deb", "rpm"}:
        platform_name = "linux"
    elif kind in {"msi", "nsis"} or (kind == "zip" and "windows" in lowered):
        platform_name = "windows"
    elif kind in {"dmg", "pkg"}:
        platform_name = "macos"
    elif "macos" in lowered or "darwin" in lowered:
        platform_name = "macos"
    elif "windows" in lowered:
        platform_name = "windows"
    else:
        platform_name = "linux"

    arch = "unknown"
    for token, normalized in ARCH_ALIASES.items():
        if f"-{token}" in lowered or f"_{token}" in lowered:
            arch = normalized
            break
    if arch == "unknown":
        if "x64" in lowered or "amd64" in lowered or "x86_64" in lowered:
            arch = "x86_64"
        elif "aarch64" in lowered or "arm64" in lowered:
            arch = "aarch64"
    return platform_name, arch, kind


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument("--release-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--min-version", default="0.0.0")
    parser.add_argument("--channel", default="stable")
    parser.add_argument("--base-url", default="")
    parser.add_argument("--notes", default="")
    args = parser.parse_args()

    release_dir = args.release_dir.resolve()
    if not release_dir.is_dir():
        raise SystemExit(f"release directory not found: {release_dir}")
    assets: list[dict[str, Any]] = []
    for path in sorted(release_dir.iterdir()):
        if not path.is_file() or path.name in {"SHA256SUMS", "update-manifest.json"}:
            continue
        if path.name.endswith((".sig", ".asc", ".json")):
            continue
        classified = classify(path.name)
        if classified is None:
            continue
        platform_name, arch, kind = classified
        url = f"{args.base_url.rstrip('/')}/{path.name}" if args.base_url else path.name
        assets.append(
            {
                "name": path.name,
                "platform": platform_name,
                "arch": arch,
                "kind": kind,
                "size": path.stat().st_size,
                "sha256": sha256_file(path),
                "url": url,
            }
        )
    if not assets:
        raise SystemExit(f"no release artifacts found in {release_dir}")

    manifest = {
        "schema": "skein.update.v1",
        "version": args.version,
        "min_version": args.min_version,
        "channel": args.channel,
        "published_at": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z"),
        "signature_required": True,
        "notes_url": args.notes,
        "assets": assets,
        "rollback": {
            "strategy": "user_confirmed_previous_artifact",
            "keep_pre_install_backup": True,
            "database_backup_required": True,
        },
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    print(
        json.dumps(
            {
                "manifest": str(args.output),
                "version": args.version,
                "assets": len(assets),
                "sha256": sha256_file(args.output),
            },
            indent=2,
        )
    )


if __name__ == "__main__":
    main()

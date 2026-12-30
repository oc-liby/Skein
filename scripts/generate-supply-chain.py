#!/usr/bin/env python3
"""Generate THIRD_PARTY_LICENSES.md and sbom.cdx.json for all platforms.

The component set comes from Cargo.lock (so Windows/macOS/wasm-only
dependencies are included), enriched with:

1. `cargo metadata --offline --filter-platform x86_64-unknown-linux-gnu`
   for exact license/repository metadata and Linux dependency edges;
2. local registry `Cargo.toml` manifests for target-specific crates that are
   not part of the Linux graph;
3. `scripts/extra-licenses.json` for any crate whose manifest is not cached
   locally (currently only wasm-only `gloo-timers`).

Usage:
  scripts/generate-supply-chain.py
  scripts/generate-supply-chain.py --check
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tomllib
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LICENSE_FILE = ROOT / "THIRD_PARTY_LICENSES.md"
SBOM_FILE = ROOT / "sbom.cdx.json"
EXTRA_LICENSES = ROOT / "scripts" / "extra-licenses.json"
LINUX_TRIPLE = "x86_64-unknown-linux-gnu"


def load_metadata() -> dict:
    cargo = os.environ.get("CARGO", "cargo")
    result = subprocess.run(
        [
            cargo,
            "metadata",
            "--offline",
            "--format-version",
            "1",
            "--locked",
            "--filter-platform",
            LINUX_TRIPLE,
            "--manifest-path",
            str(ROOT / "Cargo.toml"),
        ],
        check=True,
        capture_output=True,
        text=True,
        encoding="utf-8",
        cwd=ROOT,
    )
    return json.loads(result.stdout)


def registry_roots() -> list[Path]:
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    roots = []
    registry_src = cargo_home / "registry" / "src"
    if registry_src.is_dir():
        roots.extend(sorted(registry_src.iterdir()))
    return roots


def find_manifest(registries: list[Path], name: str, version: str) -> Path | None:
    for registry in registries:
        candidate = registry / f"{name}-{version}" / "Cargo.toml"
        if candidate.is_file():
            return candidate
    return None


def manifest_metadata(manifest: Path) -> dict:
    try:
        data = tomllib.loads(manifest.read_text(encoding="utf-8"))
    except Exception:
        return {}
    package = data.get("package") or {}
    return {
        "license": package.get("license"),
        "license_file": package.get("license-file"),
        "repository": package.get("repository"),
        "description": package.get("description"),
    }


def manifest_dependency_names(manifest: Path) -> set[str]:
    try:
        data = tomllib.loads(manifest.read_text(encoding="utf-8"))
    except Exception:
        return set()
    names: set[str] = set()

    def collect(section: dict | None) -> None:
        if not isinstance(section, dict):
            return
        for key, value in section.items():
            if isinstance(value, dict) and isinstance(value.get("package"), str):
                names.add(value["package"])
            elif isinstance(key, str):
                names.add(key)

    for section in ("dependencies", "build-dependencies", "dev-dependencies"):
        collect(data.get(section))
    for target in (data.get("target") or {}).values():
        if isinstance(target, dict):
            for section in ("dependencies", "build-dependencies", "dev-dependencies"):
                collect(target.get(section))
    return names


def package_ref(name: str, version: str) -> str:
    return f"pkg:cargo/{name}@{version}"


def license_entries(license_id: str, license_file: str | None) -> list[dict]:
    license_id = (license_id or "").strip()
    if not license_id:
        if license_file:
            return [{"license": {"name": f"LicenseRef-{license_file}"}}]
        return [{"license": {"name": "UNKNOWN"}}]
    if " AND " in license_id or " OR " in license_id or "WITH" in license_id:
        return [{"expression": license_id}]
    if "/" in license_id:
        parts = [part.strip() for part in license_id.split("/") if part.strip()]
        return [{"license": {"id": part}} for part in parts]
    return [{"license": {"id": license_id}}]


def license_summary(package: dict) -> str:
    license_id = (package.get("license") or "").strip()
    if license_id:
        return license_id
    if package.get("license_file"):
        return f"LicenseRef-file:{package['license_file']}"
    return "UNKNOWN"


def load_components(metadata: dict) -> tuple[list[dict], dict[tuple[str, str], set[str]]]:
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    registries = registry_roots()
    extra = (
        json.loads(EXTRA_LICENSES.read_text(encoding="utf-8"))
        if EXTRA_LICENSES.is_file()
        else {}
    )
    meta_by_key = {
        (package["name"], package["version"]): package
        for package in metadata["packages"]
    }

    components = []
    manifest_names: dict[tuple[str, str], set[str]] = {}
    for entry in lock.get("package", []):
        if not entry.get("source"):
            continue
        name = entry["name"]
        version = entry["version"]
        key = (name, version)
        meta = meta_by_key.get(key)
        if f"{name}@{version}" in extra:
            info = dict(extra[f"{name}@{version}"])
        elif meta is not None:
            info = {
                "license": meta.get("license") or "",
                "license_file": meta.get("license_file"),
                "repository": meta.get("repository"),
                "description": meta.get("description"),
            }
        else:
            manifest = find_manifest(registries, name, version)
            if manifest is not None:
                info = manifest_metadata(manifest)
                manifest_names[key] = manifest_dependency_names(manifest)
            else:
                info = {
                    "license": "",
                    "license_file": None,
                    "repository": None,
                    "description": None,
                }
        components.append(
            {
                "name": name,
                "version": version,
                "license": info.get("license") or "",
                "license_file": info.get("license_file"),
                "repository": info.get("repository") or "",
                "description": info.get("description") or "",
            }
        )
    components.sort(key=lambda item: (item["name"].lower(), item["version"]))
    return components, manifest_names


def build_dependency_edges(
    metadata: dict,
    third_party: list[dict],
    manifest_names: dict[tuple[str, str], set[str]],
) -> list[dict]:
    resolve = metadata.get("resolve") or {}
    packages_by_id = {package["id"]: package for package in metadata["packages"]}
    refs = {
        package["id"]: package_ref(package["name"], package["version"])
        for package in metadata["packages"]
    }
    third_party_refs = {
        package_ref(item["name"], item["version"]) for item in third_party
    }
    edges: dict[str, set[str]] = {ref: set() for ref in third_party_refs}

    for node in resolve.get("nodes", []):
        source_ref = refs.get(node["id"])
        if source_ref is None:
            continue
        for dependency in node.get("deps", []):
            target = refs.get(dependency.get("pkg"))
            if target and target in third_party_refs:
                edges.setdefault(source_ref, set()).add(target)

    # Fill dependency edges for target-specific crates read from local
    # manifests by matching dependency names against Cargo.lock packages.
    by_name: dict[str, list[str]] = {}
    for item in third_party:
        by_name.setdefault(item["name"], []).append(
            package_ref(item["name"], item["version"])
        )
    for (name, version), names in manifest_names.items():
        source_ref = package_ref(name, version)
        if source_ref not in third_party_refs:
            continue
        for dependency_name in names:
            for target in by_name.get(dependency_name, []):
                if target != source_ref:
                    edges.setdefault(source_ref, set()).add(target)

    dependencies = []
    for ref in sorted(third_party_refs):
        depends_on = sorted(edges.get(ref, set()))
        entry: dict = {"ref": ref}
        if depends_on:
            entry["dependsOn"] = depends_on
        dependencies.append(entry)
    return dependencies


def render_license_markdown(
    packages: list[dict], metadata: dict, workspace_version: str
) -> str:
    counts = Counter(license_summary(package) for package in packages)
    lines = [
        "# Third-Party Licenses",
        "",
        "This file is generated by `scripts/generate-supply-chain.py` from",
        "`Cargo.lock`, offline Cargo metadata, and local registry manifests.",
        "Do not edit it by hand; rerun the script after dependency changes.",
        "",
        f"- Workspace version: `{workspace_version}`",
        f"- Third-party packages (all platforms): {len(packages)}",
        f"- Resolved Linux metadata packages: {len(metadata['packages'])}",
        "- License distribution:",
    ]
    for license_name, count in sorted(
        counts.items(), key=lambda item: (-item[1], item[0])
    ):
        lines.append(f"  - `{license_name}`: {count}")
    unknown = [package for package in packages if license_summary(package) == "UNKNOWN"]
    if unknown:
        lines.extend(
            [
                "",
                "> Warning: the following packages declare no license metadata: "
                + ", ".join(f"`{p['name']} {p['version']}`" for p in unknown),
            ]
        )
    lines.extend(
        [
            "",
            "| Crate | Version | License | Source / Repository |",
            "| --- | --- | --- | --- |",
        ]
    )
    for package in packages:
        repository = package.get("repository") or ""
        if not repository:
            repository = "`crates.io`"
        else:
            repository = f"<{repository}>"
        lines.append(
            f"| `{package['name']}` | `{package['version']}` | "
            f"`{license_summary(package)}` | {repository} |"
        )
    lines.extend(
        [
            "",
            "## Notes",
            "",
            "- The inventory includes Windows, macOS, and wasm-only dependencies from",
            "  `Cargo.lock`, not just the Linux build graph.",
            "- Workspace crates (`skein-*`) are first-party source; they appear in",
            "  `sbom.cdx.json` with `skein:first_party=true`.",
            "- Missing license data is reported as `UNKNOWN`; CI fails if any package",
            "  remains unknown.",
            "",
        ]
    )
    return "\n".join(lines)


def render_sbom(
    metadata: dict,
    third_party: list[dict],
    manifest_names: dict[tuple[str, str], set[str]],
    workspace_version: str,
) -> dict:
    components = []
    for package in third_party:
        component = {
            "type": "library",
            "bom-ref": package_ref(package["name"], package["version"]),
            "name": package["name"],
            "version": package["version"],
            "licenses": license_entries(
                package.get("license") or "", package.get("license_file")
            ),
            "purl": package_ref(package["name"], package["version"]),
        }
        if package.get("repository"):
            component["externalReferences"] = [
                {"type": "vcs", "url": package["repository"]}
            ]
        if package.get("description"):
            component["description"] = package["description"]
        components.append(component)

    members = set(metadata.get("workspace_members", []))
    workspace_components = []
    for package in metadata["packages"]:
        if package["id"] not in members:
            continue
        workspace_components.append(
            {
                "type": "application" if package["name"] == "skein-server" else "library",
                "bom-ref": package_ref(package["name"], package["version"]),
                "name": package["name"],
                "version": package["version"],
                "licenses": [{"expression": "LicenseRef-Skein"}],
                "purl": package_ref(package["name"], package["version"]),
                "properties": [{"name": "skein:first_party", "value": "true"}],
            }
        )
    workspace_components.sort(key=lambda item: item["name"])
    components.sort(key=lambda item: item["bom-ref"])

    edges = build_dependency_edges(metadata, third_party, manifest_names)
    refs = {
        package["id"]: package_ref(package["name"], package["version"])
        for package in metadata["packages"]
    }
    resolve = metadata.get("resolve") or {}
    for node in resolve.get("nodes", []):
        if node["id"] not in members:
            continue
        depends_on = sorted(
            {
                refs[dep["pkg"]]
                for dep in node.get("deps", [])
                if dep.get("pkg") in refs
            }
        )
        entry: dict = {"ref": refs[node["id"]]}
        if depends_on:
            entry["dependsOn"] = depends_on
        edges.append(entry)
    edges.sort(key=lambda item: item["ref"])

    result = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "tools": [
                {
                    "vendor": "Skein",
                    "name": "skein-supply-chain-generator",
                    "version": "1.0.0",
                }
            ],
            "component": {
                "type": "application",
                "bom-ref": f"pkg:cargo/skein-workspace@{workspace_version}",
                "name": "skein",
                "version": workspace_version,
            },
        },
        "components": components + workspace_components,
        "dependencies": edges,
    }
    epoch = os.environ.get("SOURCE_DATE_EPOCH", "").strip()
    if epoch.isdigit():
        result["metadata"]["timestamp"] = datetime.fromtimestamp(
            int(epoch), timezone.utc
        ).strftime("%Y-%m-%dT%H:%M:%SZ")
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--check",
        action="store_true",
        help="fail if generated files differ from the repository copies",
    )
    parser.add_argument(
        "--allow-unknown",
        action="store_true",
        help="permit packages with UNKNOWN license metadata",
    )
    args = parser.parse_args()

    metadata = load_metadata()
    members = set(metadata.get("workspace_members", []))
    workspace_versions = Counter(
        package["version"]
        for package in metadata["packages"]
        if package["id"] in members
    )
    workspace_version = (
        workspace_versions.most_common(1)[0][0] if workspace_versions else "0.0.0"
    )
    third_party, manifest_names = load_components(metadata)
    unknown = [item for item in third_party if license_summary(item) == "UNKNOWN"]
    licenses = render_license_markdown(third_party, metadata, workspace_version)
    sbom = render_sbom(metadata, third_party, manifest_names, workspace_version)
    sbom_text = json.dumps(sbom, indent=2, sort_keys=True) + "\n"

    if args.check:
        failures = []
        for path, expected in [(LICENSE_FILE, licenses), (SBOM_FILE, sbom_text)]:
            if not path.is_file() or path.read_text(encoding="utf-8") != expected:
                failures.append(str(path.relative_to(ROOT)))
        if failures:
            print(
                "supply-chain files are stale; run scripts/generate-supply-chain.py: "
                + ", ".join(failures),
                file=sys.stderr,
            )
            return 1
        if unknown and not args.allow_unknown:
            print(
                "unknown licenses: "
                + ", ".join(f"{item['name']} {item['version']}" for item in unknown),
                file=sys.stderr,
            )
            return 1
        print("supply-chain files are up to date")
        return 0

    LICENSE_FILE.write_text(licenses, encoding="utf-8")
    SBOM_FILE.write_text(sbom_text, encoding="utf-8")
    print(f"wrote {LICENSE_FILE.relative_to(ROOT)} ({len(third_party)} packages)")
    print(f"wrote {SBOM_FILE.relative_to(ROOT)}")
    if unknown and not args.allow_unknown:
        print(
            "unknown licenses: "
            + ", ".join(f"{item['name']} {item['version']}" for item in unknown),
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

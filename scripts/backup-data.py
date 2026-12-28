#!/usr/bin/env python3
"""Create and restore consistent Skein data-directory backups.

The SQLite database is copied through Python's sqlite3 Online Backup API so
WAL-mode databases remain consistent even when copied while the daemon runs.
Runtime sockets, locks, IPC tokens, and PTY output are intentionally excluded.
OS-keychain master keys are not exported by this tool; see docs/backup-restore.md.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import shutil
import sqlite3
import stat
import sys
import tarfile
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

SCHEMA_VERSION = "skein.backup.v1"
LEGACY_SCHEMA_VERSION = "vela.backup.v1"
KNOWN_DATA_SCHEMA_VERSION = 9
ARCHIVE_ROOT = "skein-backup"
LEGACY_ARCHIVE_ROOT = "vela-backup"
DB_NAME = "skein.db"
LEGACY_DB_NAME = "vela.db"
DIRECTORIES = ("vault", "network")
OPTIONAL_FILES = ("known_hosts",)
EXCLUDED_NAMES = {"node.lock", "daemon.lock", "gui.lock", "gui.activate"}


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def candidate_data_dirs() -> tuple[Path, Path]:
    system = platform.system()
    home = Path.home()
    if system == "Linux":
        base = Path(os.environ.get("XDG_DATA_HOME", home / ".local" / "share"))
        return base / "skein", base / "vela"
    if system == "Darwin":
        base = home / "Library" / "Application Support"
        return base / "dev.Skein.Skein", base / "dev.Vela.Vela"
    if system == "Windows":
        base = Path(os.environ.get("APPDATA", home / "AppData" / "Roaming"))
        return (
            base / "Skein" / "Skein" / "data",
            base / "Vela" / "Vela" / "data",
        )
    raise SystemExit(f"unsupported platform: {system}; pass --data-dir explicitly")


def default_data_dir() -> Path:
    preferred, legacy = candidate_data_dirs()
    if not preferred.exists() and legacy.exists():
        return legacy
    return preferred


def find_database(data_dir: Path) -> Path | None:
    for name in (DB_NAME, LEGACY_DB_NAME):
        candidate = data_dir / name
        if candidate.is_file():
            return candidate
    return None


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")


def sqlite_backup(source_db: Path, destination_db: Path) -> int:
    if not source_db.is_file():
        raise SystemExit(f"database not found: {source_db}")
    destination_db.parent.mkdir(parents=True, exist_ok=True)
    source_uri = f"{source_db.resolve().as_uri()}?mode=ro"
    try:
        source = sqlite3.connect(source_uri, uri=True)
    except sqlite3.Error:
        source = sqlite3.connect(source_db)
    try:
        schema_version = int(source.execute("PRAGMA user_version").fetchone()[0])
        destination = sqlite3.connect(destination_db)
        try:
            source.backup(destination)
            destination.commit()
        finally:
            destination.close()
        return schema_version
    finally:
        source.close()


def copy_filtered_tree(source: Path, destination: Path) -> None:
    if not source.is_dir():
        return

    def ignore(_directory: str, names: list[str]) -> set[str]:
        return {
            name
            for name in names
            if name in EXCLUDED_NAMES or ".tmp" in name or name.endswith(".tmp")
        }

    shutil.copytree(source, destination, ignore=ignore, dirs_exist_ok=True)


def create_backup(data_dir: Path, output: Path) -> dict[str, Any]:
    data_dir = data_dir.resolve()
    if not data_dir.is_dir():
        raise SystemExit(f"data directory not found: {data_dir}")
    source_db = find_database(data_dir)
    if source_db is None:
        raise SystemExit(
            f"{DB_NAME} not found in {data_dir} (legacy {LEGACY_DB_NAME} also checked)"
        )
    output.parent.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="skein-backup-") as temp_name:
        staging = Path(temp_name) / ARCHIVE_ROOT
        payload = staging / "data"
        payload.mkdir(parents=True)
        schema_version = sqlite_backup(source_db, payload / DB_NAME)
        for directory in DIRECTORIES:
            copy_filtered_tree(data_dir / directory, payload / directory)
        for file_name in OPTIONAL_FILES:
            source = data_dir / file_name
            if source.is_file():
                shutil.copy2(source, payload / file_name)

        files: dict[str, dict[str, Any]] = {}
        for path in sorted(payload.rglob("*")):
            if not path.is_file():
                continue
            relative = path.relative_to(staging).as_posix()
            files[relative] = {
                "sha256": sha256_file(path),
                "size": path.stat().st_size,
                "mode": "0600",
            }

        manifest = {
            "schema": SCHEMA_VERSION,
            "created_at": utc_now(),
            "schema_version": schema_version,
            "platform": platform.system(),
            "includes": sorted(files),
            "excluded": [
                "run/ (IPC token and sockets)",
                "daemon.lock / gui.lock / gui.activate",
                f"{DB_NAME}-wal / {DB_NAME}-shm (compacted into the consistent DB copy)",
                "OS keychain entries (back up/export separately if the vault uses keychain)",
            ],
            "files": files,
            "warnings": [
                "Restore requires the daemon to be stopped.",
                "If the credential vault uses the OS keychain, its master key is not in this archive.",
            ],
        }
        manifest_path = staging / "manifest.json"
        manifest_path.write_text(
            json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )

        temp_archive = output.with_suffix(output.suffix + ".tmp")
        with tarfile.open(temp_archive, "w:gz") as archive:
            for path in [manifest_path, *sorted(payload.rglob("*"))]:
                if not path.is_file():
                    continue
                info = archive.gettarinfo(str(path), arcname=path.relative_to(Path(temp_name)).as_posix())
                info.uid = 0
                info.gid = 0
                info.uname = ""
                info.gname = ""
                info.mode = 0o600
                with path.open("rb") as handle:
                    archive.addfile(info, handle)
        os.replace(temp_archive, output)
        try:
            os.chmod(output, 0o600)
        except OSError:
            pass
        return {
            "path": str(output),
            "sha256": sha256_file(output),
            "size": output.stat().st_size,
            "schema_version": schema_version,
            "files": len(files),
        }


def safe_extract(archive_path: Path, destination: Path) -> None:
    roots = (ARCHIVE_ROOT, LEGACY_ARCHIVE_ROOT)
    with tarfile.open(archive_path, "r:gz") as archive:
        for member in archive.getmembers():
            name = member.name
            if (
                not any(name.startswith(f"{root}/") for root in roots)
                or ".." in Path(name).parts
            ):
                raise SystemExit(f"unsafe archive member: {name}")
            if member.issym() or member.islnk() or member.isdev():
                raise SystemExit(f"unsupported archive member type: {name}")
        archive.extractall(destination, filter="data")


def load_and_verify(extracted: Path) -> tuple[dict[str, Any], Path]:
    root = next(
        (
            extracted / name
            for name in (ARCHIVE_ROOT, LEGACY_ARCHIVE_ROOT)
            if (extracted / name / "manifest.json").is_file()
        ),
        None,
    )
    if root is None:
        raise SystemExit("backup manifest.json is missing")
    manifest_path = root / "manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if manifest.get("schema") not in {SCHEMA_VERSION, LEGACY_SCHEMA_VERSION}:
        raise SystemExit(f"unsupported backup schema: {manifest.get('schema')}")
    data_root = root / "data"
    for relative, expected in manifest.get("files", {}).items():
        path = root / relative
        if not path.is_file():
            raise SystemExit(f"backup file missing: {relative}")
        if path.stat().st_size != expected.get("size"):
            raise SystemExit(f"backup size mismatch: {relative}")
        if sha256_file(path) != expected.get("sha256"):
            raise SystemExit(f"backup SHA-256 mismatch: {relative}")
    db_path = next(
        (
            data_root / name
            for name in (DB_NAME, LEGACY_DB_NAME)
            if (data_root / name).is_file()
        ),
        None,
    )
    if db_path is None:
        raise SystemExit(f"backup does not contain {DB_NAME}")
    connection = sqlite3.connect(f"{db_path.resolve().as_uri()}?mode=ro", uri=True)
    try:
        result = connection.execute("PRAGMA integrity_check").fetchone()[0]
        if result != "ok":
            raise SystemExit(f"backup database integrity check failed: {result}")
    finally:
        connection.close()
    return manifest, data_root


def daemon_socket_live(data_dir: Path) -> bool:
    socket_path = data_dir / "run" / "daemon.sock"
    if not socket_path.exists():
        return False
    import socket

    probe = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    probe.settimeout(0.5)
    try:
        probe.connect(str(socket_path))
        return True
    except OSError:
        return False
    finally:
        probe.close()


def restore_backup(archive_path: Path, data_dir: Path, force: bool) -> dict[str, Any]:
    data_dir = data_dir.resolve()
    if daemon_socket_live(data_dir):
        raise SystemExit(
            "the Skein daemon appears to be running for this data directory; stop it before restore"
        )
    existing_dbs = [
        data_dir / name
        for name in (DB_NAME, LEGACY_DB_NAME)
        if (data_dir / name).exists()
    ]
    if existing_dbs and not force:
        raise SystemExit(
            f"{existing_dbs[0]} already exists; pass --force after stopping the daemon to replace it"
        )

    with tempfile.TemporaryDirectory(prefix="skein-restore-") as temp_name:
        temp = Path(temp_name)
        safe_extract(archive_path, temp)
        manifest, data_root = load_and_verify(temp)
        stored_schema = int(manifest.get("schema_version", 0))
        if stored_schema > KNOWN_DATA_SCHEMA_VERSION:
            print(
                f"warning: backup schema {stored_schema} is newer than this tool's known "
                f"schema {KNOWN_DATA_SCHEMA_VERSION}",
                file=sys.stderr,
            )

        pre_restore_backup = None
        if existing_dbs:
            stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
            pre_restore_backup = data_dir.parent / f"{data_dir.name}-pre-restore-{stamp}.tar.gz"
            create_backup(data_dir, pre_restore_backup)

        data_dir.mkdir(parents=True, exist_ok=True)
        source_db = next(
            path
            for path in (data_root / DB_NAME, data_root / LEGACY_DB_NAME)
            if path.is_file()
        )
        shutil.copy2(source_db, data_dir / DB_NAME)
        for directory in DIRECTORIES:
            source = data_root / directory
            target = data_dir / directory
            if source.is_dir():
                if target.exists():
                    shutil.rmtree(target)
                shutil.copytree(source, target)
        for file_name in OPTIONAL_FILES:
            source = data_root / file_name
            if source.is_file():
                shutil.copy2(source, data_dir / file_name)

        for directory in (data_dir, *[data_dir / name for name in DIRECTORIES]):
            if directory.exists():
                try:
                    os.chmod(directory, 0o700)
                except OSError:
                    pass
        for path in data_dir.rglob("*"):
            if path.is_file() and "run" not in path.relative_to(data_dir).parts:
                try:
                    os.chmod(path, stat.S_IRUSR | stat.S_IWUSR)
                except OSError:
                    pass
        return {
            "data_dir": str(data_dir),
            "files": len(manifest.get("files", {})),
            "schema_version": stored_schema,
            "pre_restore_backup": str(pre_restore_backup) if pre_restore_backup else None,
        }


def inspect_backup(archive_path: Path) -> dict[str, Any]:
    with tempfile.TemporaryDirectory(prefix="skein-inspect-") as temp_name:
        temp = Path(temp_name)
        safe_extract(archive_path, temp)
        manifest, _ = load_and_verify(temp)
        return manifest


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    subcommands = parser.add_subparsers(dest="command", required=True)

    backup_parser = subcommands.add_parser("backup", help="create a consistent backup")
    backup_parser.add_argument("--data-dir", type=Path, default=default_data_dir())
    backup_parser.add_argument("--output", type=Path, required=True)

    restore_parser = subcommands.add_parser("restore", help="restore a backup")
    restore_parser.add_argument("--archive", type=Path, required=True)
    restore_parser.add_argument("--data-dir", type=Path, default=default_data_dir())
    restore_parser.add_argument(
        "--force",
        action="store_true",
        help="replace an existing database after verifying the daemon is stopped",
    )

    inspect_parser = subcommands.add_parser("inspect", help="verify and print backup metadata")
    inspect_parser.add_argument("--archive", type=Path, required=True)

    args = parser.parse_args()
    if args.command == "backup":
        result = create_backup(args.data_dir, args.output)
    elif args.command == "restore":
        result = restore_backup(args.archive, args.data_dir, args.force)
    else:
        result = inspect_backup(args.archive)
    print(json.dumps(result, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()

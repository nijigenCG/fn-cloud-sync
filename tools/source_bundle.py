#!/usr/bin/env python3
"""Create a deterministic, source-only ZIP from this working tree.

Uses Git's tracked + unignored source inventory. Never includes .git, vendor
downloads, build outputs, credentials, archives or runtime databases.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import stat
import subprocess
import zipfile


BASE_COMMIT = "b672493563c871761dffe23b3e2842bada78dd25"
PREFIX = "fn-cloud-sync-native-0.2.1-source"
STAMP = (2026, 11, 30, 0, 0, 0)
EXCLUDED = {".git", ".tmp", "build", "dist", "vendor", "downloads", "__pycache__"}
FORBIDDEN = {".spk", ".pat", ".fpk", ".zip", ".tar", ".tgz", ".txz", ".xz", ".gz",
             ".so", ".o", ".a", ".pyc", ".db", ".sqlite", ".sqlite3", ".key", ".pem", ".p12"}


def source_files(root: Path) -> list[Path]:
    if (root / ".git").exists():
        listed = subprocess.check_output(
            ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"], cwd=root
        ).decode("utf-8").split("\0")
        candidates = [root / name for name in listed if name]
    else:
        # A downloaded source archive is still repackageable without Git state.
        candidates = list(root.rglob("*"))
    result = []
    for path in sorted(set(candidates)):
        relative = path.relative_to(root)
        if any(part in EXCLUDED for part in relative.parts) or path.suffix.lower() in FORBIDDEN:
            continue
        if path.is_symlink():
            raise ValueError(f"source archive does not permit symlinks: {relative}")
        if not path.is_file() or relative.as_posix() == "SOURCE_MANIFEST.json":
            continue
        data = path.read_bytes()
        if data.startswith(b"\x7fELF") or re.search(rb"(?m)^-----BEGIN [A-Z ]*PRIVATE KEY-----\r?$", data):
            raise ValueError(f"unexpected binary or credential in source tree: {relative}")
        result.append(path)
    return result


def bundle(root: Path, output: Path) -> dict:
    root = root.resolve(strict=True)
    output = output.absolute()
    if output.exists():
        raise FileExistsError("source ZIP already exists")
    files = source_files(root)
    manifest = {"base_repository": "https://github.com/nijigenCG/fn-cloud-sync",
                "base_commit": BASE_COMMIT, "version": "0.2.1-development",
                "target": "fnOS ARM64", "files": []}
    output.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(output, "x", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for path in files:
            data = path.read_bytes()
            name = path.relative_to(root).as_posix()
            info = zipfile.ZipInfo(PREFIX + "/" + name, STAMP)
            info.create_system = 3
            mode = 0o755 if path.stat().st_mode & 0o111 else 0o644
            info.external_attr = (stat.S_IFREG | mode) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, data)
            manifest["files"].append({"path": name, "size": len(data), "sha256": hashlib.sha256(data).hexdigest()})
        info = zipfile.ZipInfo(PREFIX + "/SOURCE_MANIFEST.json", STAMP)
        info.create_system = 3
        info.external_attr = (stat.S_IFREG | 0o644) << 16
        info.compress_type = zipfile.ZIP_DEFLATED
        archive.writestr(info, json.dumps(manifest, ensure_ascii=False, indent=2) + "\n")
    with zipfile.ZipFile(output) as archive:
        if archive.testzip() is not None:
            raise ValueError("source ZIP integrity check failed")
        for item in manifest["files"]:
            if hashlib.sha256(archive.read(PREFIX + "/" + item["path"])).hexdigest() != item["sha256"]:
                raise ValueError("source ZIP manifest mismatch")
    return {"path": str(output), "source_files": len(files), "size_bytes": output.stat().st_size,
            "sha256": hashlib.sha256(output.read_bytes()).hexdigest()}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(bundle(args.root, args.output), ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Plan experimental ELF pruning; apply only to a verified, brand-new copy.

Static reachability is not a proof of runtime equivalence. This tool never
removes files from its source tree and never follows a rootfs absolute symlink
into the host filesystem.
"""
from __future__ import annotations

import argparse
from collections import deque
import importlib.util
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import sys


_spec = importlib.util.spec_from_file_location(
    "_cloudsync_prune_elf_audit", Path(__file__).with_name("elf_audit.py")
)
_elf = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_elf)


class PruneError(ValueError):
    pass


def _path(value: object, *, pattern: bool = False) -> str:
    if not isinstance(value, str) or not value.startswith("/") or value == "/":
        raise PruneError("report contains an invalid virtual path")
    if any(ord(char) < 32 or ord(char) == 127 for char in value) or "\\" in value:
        raise PruneError("report contains control bytes or unsupported path separators")
    pieces = value.split("/")[1:]
    if any(piece in ("", ".", "..") for piece in pieces):
        raise PruneError("report paths must be canonical and cannot contain traversal")
    # POSIX permits literal '*', '?' and '[' in filenames (notably /usr/bin/[).
    # File paths are never passed through a shell or expanded as globs here;
    # only the report's explicit dynamic_roots use audit's pattern matching.
    return value


def _paths(report: dict, key: str, *, pattern: bool = False) -> list[str]:
    values = report.get(key)
    if not isinstance(values, list) or any(not isinstance(value, str) for value in values) or len(values) != len(set(values)):
        raise PruneError(f"invalid or duplicate {key}")
    return [_path(value, pattern=pattern) for value in values]


def _resolve(root: Path, virtual: str) -> tuple[str, Path]:
    """Resolve each component beneath root, including absolute link targets."""
    pending = deque(virtual.split("/"))
    parts: list[str] = []
    links = 0
    while pending:
        piece = pending.popleft()
        if piece in ("", "."):
            continue
        if piece == "..":
            if not parts:
                raise PruneError("symlink escapes the virtual root")
            parts.pop()
            continue
        candidate = root.joinpath(*parts, piece)
        try:
            metadata = candidate.lstat()
        except FileNotFoundError:
            parts.append(piece)
            continue
        if stat.S_ISLNK(metadata.st_mode):
            links += 1
            if links > 40:
                raise PruneError("cyclic or excessive symlink chain")
            target = os.readlink(candidate)
            if target.startswith("/"):
                parts.clear()
            pending.extendleft(reversed(target.split("/")))
        else:
            parts.append(piece)
    return "/" + "/".join(parts), root.joinpath(*parts)


def _links(root: Path) -> dict[str, str]:
    result = {}
    for folder, directories, files in os.walk(root, followlinks=False):
        directories.sort()
        for name in sorted(directories + files):
            entry = Path(folder) / name
            if entry.is_symlink():
                virtual = "/" + entry.relative_to(root).as_posix()
                _path(virtual)
                _resolve(root, virtual)
                result[virtual] = os.readlink(entry)
    return result


def _verify(root: Path, report: dict, *, expected_links: dict | None = None) -> tuple[dict, dict]:
    if not isinstance(report, dict) or report.get("schema_version") != 1:
        raise PruneError("unsupported ELF report schema")
    if report.get("analysis") != "static-only" or report.get("safe_to_prune") is not False:
        raise PruneError("expected an unmodified static-only ELF audit report")
    if report.get("rootfs") != str(root):
        raise PruneError("ELF report belongs to a different source root")
    for key in ("unresolved", "missing_roots", "parse_errors"):
        if not isinstance(report.get(key), list) or report[key]:
            raise PruneError(f"incomplete ELF report: {key}")
    entries = _paths(report, "entry_points")
    if not entries:
        raise PruneError("an explicit or inferred nonempty ELF entry set is required")
    dynamic = _paths(report, "dynamic_roots", pattern=True)
    library_dirs = _paths(report, "library_dirs")
    required = set(_paths(report, "required"))
    required_links = set(_paths(report, "required_symlinks"))
    candidates = _paths(report, "unreferenced_candidates")
    inventory = report.get("inventory")
    aliases = report.get("aliases")
    if not isinstance(inventory, dict) or not inventory or not isinstance(aliases, dict):
        raise PruneError("ELF report has no valid complete inventory")
    for path, info in inventory.items():
        _path(path)
        if not isinstance(info, dict) or not isinstance(info.get("sha256"), str) or not re.fullmatch(r"[0-9a-f]{64}", info["sha256"]):
            raise PruneError("ELF inventory lacks a SHA-256 digest")
        if type(info.get("size_bytes")) is not int or info["size_bytes"] < 4:
            raise PruneError("ELF inventory has an invalid size")
        canonical, actual = _resolve(root, path)
        if canonical != path or not actual.is_file() or actual.is_symlink():
            raise PruneError("inventory path is no longer a canonical regular file")
    for alias, target in aliases.items():
        _path(alias)
        _path(target)
        if target not in inventory:
            raise PruneError("alias points outside the ELF inventory")
    if not required.issubset(inventory) or not set(candidates).issubset(inventory):
        raise PruneError("required or candidate path is absent from the inventory")
    links = _links(root)
    if expected_links is not None and links != expected_links:
        raise PruneError("source symlink targets changed or the copy differs")
    for name in required_links:
        # Required links can be reached through another chroot directory alias.
        parent = str(PurePosixPath(name).parent)
        _, parent_host = _resolve(root, parent)
        if not (parent_host / PurePosixPath(name).name).is_symlink():
            raise PruneError("required symlink disappeared")
        _resolve(root, name)

    current = _elf.audit(root, entries, dynamic, library_dirs)
    if current["unresolved"] or current["missing_roots"] or current["parse_errors"]:
        raise PruneError("current rootfs is not a complete statically resolved profile")
    if set(current["inventory"]) != set(inventory) or current["aliases"] != aliases:
        raise PruneError("ELF inventory or aliases changed since the report")
    for name, info in current["inventory"].items():
        if info["sha256"] != inventory[name]["sha256"] or info["size_bytes"] != inventory[name]["size_bytes"]:
            raise PruneError("ELF content changed since the report")
    # Extra conservative pins are allowed; omitted closure members are not.
    if not set(current["required"]).issubset(required) or not set(current["required_symlinks"]).issubset(required_links):
        raise PruneError("report omits a required ELF or symlink")
    return current, links


def _output_path(source: Path, output: Path, apply: bool) -> Path:
    destination = Path(output).absolute()
    if os.path.lexists(destination) and apply:
        raise PruneError("experimental output must be a brand-new directory")
    destination = destination.resolve(strict=False)
    if destination == source or source in destination.parents or destination in source.parents:
        raise PruneError("source and output must be separate, non-nested trees")
    if apply and not destination.parent.is_dir():
        raise PruneError("output parent must already exist")
    return destination


def prune_copy(source: Path, output: Path, report: dict, apply: bool = False) -> dict:
    source = Path(source).resolve(strict=True)
    if not source.is_dir():
        raise PruneError("source must be an offline extracted rootfs directory")
    output = _output_path(source, output, apply)
    current, source_links = _verify(source, report)
    required = set(report["required"]) | set(current["required"])
    required_links = set(report["required_symlinks"]) | set(current["required_symlinks"])
    remove: list[dict] = []
    retained: list[dict] = []
    aliases_by_target: dict[str, set[str]] = {}
    for alias, target in current["aliases"].items():
        if alias != target:
            aliases_by_target.setdefault(target, set()).add(alias)
    # Resolve each link once; real DSM trees have thousands of library links.
    # Repeating this traversal for every candidate needlessly multiplies lstat.
    for link in source_links:
        canonical, _ = _resolve(source, link)
        aliases_by_target.setdefault(canonical, set()).add(link)
    for name in sorted(report["unreferenced_candidates"]):
        reason = None
        if name in required:
            reason = "required ELF"
        elif not re.fullmatch(r"/usr/lib/lib[^/]*\.so[^/]*", name):
            reason = "outside the permitted top-level shared-library scope"
        elif current["inventory"][name]["type"] != 3 or current["inventory"][name]["interpreter"]:
            reason = "candidate is not an ELF shared object"
        all_aliases = sorted(aliases_by_target.get(name, ()))
        if any(str(PurePosixPath(alias).parent) != "/usr/lib" for alias in all_aliases):
            reason = "has an alias outside /usr/lib"
        elif any(alias in required_links for alias in all_aliases):
            reason = "has an explicitly required symlink"
        if reason:
            retained.append({"path": name, "reason": reason})
            continue
        # Every removable alias must be a real symlink, not an alternative hard
        # link or a path reached through a directory alias.
        if any(alias not in source_links for alias in all_aliases):
            retained.append({"path": name, "reason": "alias is not a direct recorded symlink"})
            continue
        remove.append({"path": name, "kind": "elf", "size_bytes": current["inventory"][name]["size_bytes"]})
        remove.extend({"path": alias, "kind": "symlink", "size_bytes": 0} for alias in all_aliases)

    paths = [item["path"] for item in remove]
    if len(paths) != len(set(paths)):
        raise PruneError("duplicate deletion plan")
    plan = {
        "schema_version": 1, "experimental": True, "analysis": "static-only", "static_only": True,
        "safe_to_prune": False, "applied": False, "source": str(source), "output": str(output),
        "remove": remove, "retained_candidates": retained,
        "summary": {
            "elf_files_to_remove": sum(item["kind"] == "elf" for item in remove),
            "symlinks_to_remove": sum(item["kind"] == "symlink" for item in remove),
            "logical_elf_bytes_to_remove": sum(item["size_bytes"] for item in remove),
        },
        "warnings": [
            "Experimental static-only profile. No target-device or dynamic-loading acceptance has been performed.",
            "dlopen, optional providers, NSS/PAM and WebAPI behavior can require files absent from this static closure.",
            "Run only against an offline build tree; do not deploy this output before a complete fnOS regression.",
            "Logical file bytes do not predict compressed package size or measured memory savings.",
        ],
    }
    if not apply:
        return plan
    if not shutil.which("cp"):
        raise PruneError("GNU-compatible cp with archive preservation is required")
    # Exclusive mkdir prevents cp from nesting into an existing destination.
    output.mkdir(mode=0o700)
    created = output.stat()
    try:
        subprocess.run(["cp", "-a", "--", str(source) + "/.", str(output) + "/"],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=300)
        copied_report = dict(report, rootfs=str(output))
        _verify(output, copied_report, expected_links=source_links)
        _verify(source, report, expected_links=source_links)
        for item in remove:
            path = item["path"]
            # The allowed names have no intermediate symlink components; a
            # changed /usr or /usr/lib alias would fail this canonical check.
            parent_name = str(PurePosixPath(path).parent)
            canonical_parent, parent_host = _resolve(output, parent_name)
            if canonical_parent != "/usr/lib":
                raise PruneError("output library directory changed before pruning")
            target = parent_host / PurePosixPath(path).name
            metadata = target.lstat()
            if item["kind"] == "symlink":
                if not stat.S_ISLNK(metadata.st_mode) or os.readlink(target) != source_links[path]:
                    raise PruneError("output alias changed before pruning")
            elif not stat.S_ISREG(metadata.st_mode):
                raise PruneError("output candidate changed before pruning")
            target.unlink()
        plan["applied"] = True
        return plan
    except Exception:
        # Never clean an object that replaced the directory created by this call.
        try:
            now = output.lstat()
            if stat.S_ISDIR(now.st_mode) and (now.st_dev, now.st_ino) == (created.st_dev, created.st_ino):
                shutil.rmtree(output)
        except OSError:
            pass
        raise


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path, help="offline extracted rootfs")
    parser.add_argument("--report", required=True, type=Path, help="elf_audit.py JSON report")
    parser.add_argument("--output", type=Path, help="brand-new non-nested copy destination")
    parser.add_argument("--apply-experimental", action="store_true", help="explicitly copy and apply the unvalidated static profile")
    args = parser.parse_args()
    if args.apply_experimental and args.output is None:
        parser.error("--apply-experimental requires a new --output directory")
    try:
        report = json.loads(args.report.read_text(encoding="utf-8"))
        source = args.source.resolve(strict=True)
        output = args.output or source.with_name(source.name + ".pruned")
        plan = prune_copy(source, output, report, apply=args.apply_experimental)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.error(str(error))
    print(json.dumps(plan, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

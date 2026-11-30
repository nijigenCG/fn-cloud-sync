#!/usr/bin/env python3
"""Inspect an extracted rootfs without executing its binaries or deleting files.

This is an evidence collector, not a proof that unreferenced libraries are safe
to remove. dlopen, NSS, PAM, WebAPI plugins and optional cloud providers need
explicit dynamic roots and a real-device regression run.
"""
from __future__ import annotations

import argparse
from collections import defaultdict, deque
import fnmatch
import hashlib
import json
import os
from pathlib import Path
import posixpath
import struct
import sys


class AuditError(ValueError):
    pass


def read_elf(path: Path, symbols: bool = False) -> dict:
    """Read ELF32/64 metadata with bounds checks; no third-party dependency."""
    data = path.read_bytes()
    if len(data) < 16 or data[:4] != b"\x7fELF":
        raise AuditError("not an ELF file")
    if data[4] not in (1, 2) or data[5] not in (1, 2) or data[6] != 1:
        raise AuditError("unsupported ELF class, byte order or version")
    bits = 32 if data[4] == 1 else 64
    order = "<" if data[5] == 1 else ">"

    def unpack(fmt, offset):
        size = struct.calcsize(order + fmt)
        if offset < 0 or offset + size > len(data):
            raise AuditError("ELF table exceeds file bounds")
        return struct.unpack_from(order + fmt, data, offset)

    def region(offset, size):
        if offset < 0 or size < 0 or offset + size > len(data):
            raise AuditError("ELF region exceeds file bounds")
        return data[offset:offset + size]

    def string(table, offset):
        if offset < 0 or offset >= len(table):
            raise AuditError("ELF string offset exceeds table bounds")
        end = table.find(b"\0", offset)
        if end < 0:
            raise AuditError("ELF string is not terminated")
        return table[offset:end].decode("utf-8", "replace")

    header = unpack("HHIIIIIHHHHHH" if bits == 32 else "HHIQQQIHHHHHH", 16)
    elf_type, machine = header[:2]
    phoff, shoff = header[4:6]
    phentsize, phnum, shentsize, shnum = header[8:12]
    shfmt = "IIIIIIIIII" if bits == 32 else "IIQQQQIIQQ"
    phfmt = "IIIIIIII" if bits == 32 else "IIQQQQQQ"
    if phnum and phentsize < struct.calcsize(order + phfmt):
        raise AuditError("program header entry is too small")
    if shoff and shentsize < struct.calcsize(order + shfmt):
        raise AuditError("section header entry is too small")
    # ELF extended numbering stores the real counts in section zero.
    if shoff and (shnum == 0 or phnum == 0xffff):
        zero = unpack(shfmt, shoff)
        if shnum == 0:
            shnum = zero[5]
        if phnum == 0xffff:
            phnum = zero[7]
    if phnum and phoff + phnum * phentsize > len(data):
        raise AuditError("program header table exceeds file bounds")
    if shnum and (not shoff or shoff + shnum * shentsize > len(data)):
        raise AuditError("section header table exceeds file bounds")
    programs = []
    interpreter = None
    for i in range(phnum):
        p = unpack(phfmt, phoff + i * phentsize)
        if bits == 32:
            ptype, offset, vaddr, _, filesz, _, flags, _ = p
        else:
            ptype, flags, offset, vaddr, _, filesz, _, _ = p
        region(offset, filesz)
        programs.append((ptype, offset, vaddr, filesz))
        if ptype == 3:
            interpreter = string(region(offset, filesz), 0)
    tags = defaultdict(list)
    dynfmt = "iI" if bits == 32 else "qQ"
    dynsize = struct.calcsize(order + dynfmt)
    for ptype, offset, _, filesz in programs:
        if ptype != 2:
            continue
        for cursor in range(offset, offset + filesz - dynsize + 1, dynsize):
            tag, value = unpack(dynfmt, cursor)
            if tag == 0:
                break
            tags[tag].append(value)

    def virtual_offset(address, size):
        for ptype, offset, vaddr, filesz in programs:
            if ptype == 1 and vaddr <= address and address + size <= vaddr + filesz:
                return offset + address - vaddr
        raise AuditError("dynamic table is outside loadable segments")

    def virtual_region(address, size):
        return region(virtual_offset(address, size), size)

    strings = virtual_region(tags[5][0], tags[10][0]) if tags[5] and tags[10] else b""
    if any(tags[tag] for tag in (1, 14, 15, 29)) and not strings:
        raise AuditError("dynamic strings are missing")
    values = lambda tag: [string(strings, i) for i in tags[tag]]
    result = {
        "elf_class": bits, "byte_order": "little" if order == "<" else "big",
        "machine": machine, "type": elf_type, "size_bytes": len(data),
        "sha256": hashlib.sha256(data).hexdigest(), "interpreter": interpreter,
        "needed": values(1), "soname": next(iter(values(14)), None),
        "rpath": values(15), "runpath": values(29),
    }
    if not symbols:
        return result
    sections = [unpack(shfmt, shoff + i * shentsize) for i in range(shnum)]
    imports, exports, symbol_tables = [], [], []
    symfmt = "IIIBBH" if bits == 32 else "IBBHQQ"
    minimum = struct.calcsize(order + symfmt)
    for section in sections:
        if section[1] != 11:  # SHT_DYNSYM
            continue
        _, _, _, _, offset, size, linked, _, _, stride = section
        if stride < minimum or size % stride or linked >= len(sections):
            raise AuditError("invalid dynamic symbol table")
        region(offset, size)
        table = region(sections[linked][4], sections[linked][5])
        symbol_tables.append((offset, size, stride, table, "SHT_DYNSYM"))
    # Production Synology ELFs commonly omit section headers entirely. Their
    # dynamic hash table still bounds the symbol table required by the loader.
    if not symbol_tables and tags[6] and tags[11]:
        count, source = None, None
        if tags[4]:
            _, count = struct.unpack(order + "II", virtual_region(tags[4][0], 8))
            source = "PT_DYNAMIC/DT_HASH"
        elif tags[0x6ffffef5]:
            address = tags[0x6ffffef5][0]
            buckets, start, bloom, _ = struct.unpack(order + "IIII", virtual_region(address, 16))
            bucket_address = address + 16 + bloom * (bits // 8)
            bucket_bytes = virtual_region(bucket_address, buckets * 4)
            highest = max(struct.unpack(order + str(buckets) + "I", bucket_bytes), default=0)
            count = start
            if highest:
                if highest < start:
                    raise AuditError("GNU hash bucket precedes symbol offset")
                chain_address = bucket_address + buckets * 4
                count = highest
                while True:
                    value = struct.unpack(order + "I", virtual_region(chain_address + (count - start) * 4, 4))[0]
                    count += 1
                    if value & 1:
                        break
                    if count > len(data) // 4:
                        raise AuditError("GNU hash chain does not terminate")
            source = "PT_DYNAMIC/DT_GNU_HASH"
        if count is not None:
            stride = tags[11][0]
            if stride < minimum or count > len(data) // minimum:
                raise AuditError("invalid dynamic symbol table size")
            size = count * stride
            offset = virtual_offset(tags[6][0], size)
            symbol_tables.append((offset, size, stride, strings, source))
    for offset, size, stride, table, source in symbol_tables:
        for cursor in range(offset, offset + size, stride):
            sym = unpack(symfmt, cursor)
            if bits == 32:
                name, value, length, info, other, index = sym
            else:
                name, info, other, index, value, length = sym
            if not name or info >> 4 == 0:
                continue
            item = {"name": string(table, name), "binding": info >> 4,
                    "type": info & 15, "visibility": other & 3,
                    "size": length, "value": value}
            (imports if index == 0 else exports).append(item)
    result.update(imports=imports, exports=exports,
                  symbol_source=symbol_tables[0][4] if symbol_tables else "unavailable")
    return result


class RootFS:
    """Resolve links using chroot semantics, never the host's absolute targets."""
    def __init__(self, directory):
        self.root = Path(directory).resolve(strict=True)
        if not self.root.is_dir():
            raise AuditError("rootfs is not a directory")

    def resolve(self, name):
        if not name.startswith("/"):
            raise AuditError("rootfs paths must be absolute")
        pending = deque(name.split("/"))
        parts, links = [], []
        while pending:
            part = pending.popleft()
            if part in ("", "."):
                continue
            if part == "..":
                if parts:
                    parts.pop()
                continue
            candidate = self.root.joinpath(*parts, part)
            if candidate.is_symlink():
                if len(links) >= 40:
                    raise AuditError("too many symbolic links")
                links.append("/" + "/".join(parts + [part]))
                target = os.readlink(candidate)
                if target.startswith("/"):
                    parts.clear()
                pending.extendleft(reversed(target.split("/")))
            else:
                parts.append(part)
        canonical = "/" + "/".join(parts)
        return canonical, self.root.joinpath(*parts), links

    def paths(self):
        for folder, dirs, files in os.walk(self.root, followlinks=False):
            dirs.sort()
            for name in sorted(files):
                yield "/" + (Path(folder) / name).relative_to(self.root).as_posix()


def audit(rootfs, entries=(), dynamic_roots=(), library_dirs=(), symbols=False):
    fs = RootFS(rootfs)
    inventory, aliases, failures = {}, {}, []
    for name in fs.paths():
        try:
            canonical, host, links = fs.resolve(name)
            if canonical in inventory:
                aliases[name] = canonical
                continue
            if not host.is_file():
                continue
            with host.open("rb") as source:
                if source.read(4) != b"\x7fELF":
                    continue
            inventory[canonical] = read_elf(host, symbols)
            aliases[name] = canonical
        except (OSError, AuditError) as exc:
            failures.append({"path": name, "error": str(exc)})
    explicit = list(entries)
    inferred = not explicit
    if inferred:
        explicit = [name for name, info in inventory.items()
                    if info["type"] == 2 or info["interpreter"]]
    seeds, missing_roots = [], []
    for name in explicit:
        seeds.append((name, "entry"))
    for pattern in dynamic_roots:
        matches = sorted(name for name in aliases if fnmatch.fnmatchcase(name, pattern))
        if not matches:
            missing_roots.append({"path": pattern, "reason": "dynamic root matched no ELF files"})
        seeds.extend((name, "explicit dynamic root: " + pattern) for name in matches)
    required, required_links, reasons = set(), set(), defaultdict(set)
    edges, unresolved, search_warnings = [], [], set()
    queue = deque((name, reason, ()) for name, reason in seeds)
    visited = set()
    default_dirs = ["/lib", "/usr/lib", "/lib64", "/usr/lib64"]
    machine_dirs = {62: "x86_64-linux-gnu", 183: "aarch64-linux-gnu", 40: "arm-linux-gnueabihf"}

    def expand_dirs(items, origin, bits):
        result = []
        for item in items:
            for value in item.split(":"):
                value = value.replace("${ORIGIN}", origin).replace("$ORIGIN", origin)
                # $LIB is distribution-specific. Requiring an explicit path is
                # safer than silently resolving it against the host system.
                if "$" in value or not value.startswith("/"):
                    search_warnings.add("unresolved dynamic/relative search path: " + repr(value))
                    continue
                result.append(posixpath.normpath(value))
        return result

    while queue:
        name, reason, inherited = queue.popleft()
        try:
            canonical, _, links = fs.resolve(name)
        except AuditError as exc:
            missing_roots.append({"path": name, "reason": str(exc)})
            continue
        info = inventory.get(canonical)
        if info is None:
            missing_roots.append({"path": name, "reason": "root is not an available ELF file"})
            continue
        required.add(canonical)
        required_links.update(links)
        reasons[canonical].add(reason)
        context = (canonical, inherited)
        if context in visited:
            continue
        visited.add(context)
        origin = posixpath.dirname(canonical)
        rpath = expand_dirs(info["rpath"], origin, info["elf_class"]) if not info["runpath"] else []
        runpath = expand_dirs(info["runpath"], origin, info["elf_class"])
        standard = default_dirs[:]
        if info["machine"] in machine_dirs:
            standard += ["/lib/" + machine_dirs[info["machine"]], "/usr/lib/" + machine_dirs[info["machine"]]]
        search = list(dict.fromkeys(rpath + list(inherited) + list(library_dirs) + runpath + standard))
        child_inherited = tuple(dict.fromkeys(rpath + list(inherited)))
        dependencies = [(item, "DT_NEEDED") for item in info["needed"]]
        if info["interpreter"]:
            dependencies.append((info["interpreter"], "PT_INTERP"))
        for dependency, kind in dependencies:
            if "/" in dependency:
                candidates = [dependency] if dependency.startswith("/") else []
            else:
                candidates = [directory + "/" + dependency for directory in search]
            target, target_links, selected = None, [], None
            for candidate in candidates:
                try:
                    resolved, _, candidate_links = fs.resolve(candidate)
                except AuditError:
                    continue
                candidate_info = inventory.get(resolved)
                if candidate_info is not None and all(candidate_info[key] == info[key] for key in ("elf_class", "byte_order", "machine")):
                    target, target_links, selected = resolved, candidate_links, candidate
                    break
            edge = {"from": canonical, "name": dependency, "kind": kind, "to": target}
            if target:
                edge["resolved_path"] = selected
                required_links.update(target_links)
                queue.append((selected, kind + " from " + canonical, child_inherited))
            else:
                edge["searched"] = candidates
                unresolved.append(edge)
            edges.append(edge)
    candidates = sorted(set(inventory) - required)
    warnings = [
        "Static metadata cannot establish runtime equivalence or safe library removal.",
        "dlopen, NSS/PAM, WebAPI and provider plugins require explicit dynamic roots and target-device observations.",
        "ld.so.cache, loader configuration, symbol interposition and runtime-selected paths are not emulated.",
        "Symbol inventory contains unversioned dynamic symbol names; GNU version compatibility is not proven.",
    ]
    if inferred:
        warnings.append("Entry points were inferred from ET_EXEC/PT_INTERP; declare --entry for a reproducible profile.")
    return {
        "schema_version": 1, "analysis": "static-only", "safe_to_prune": False,
        "rootfs": str(fs.root), "entry_points": explicit, "dynamic_roots": list(dynamic_roots),
        "library_dirs": list(library_dirs), "inventory": inventory, "aliases": aliases,
        "required": sorted(required), "required_symlinks": sorted(required_links),
        "reasons": {key: sorted(value) for key, value in sorted(reasons.items())},
        "edges": edges, "unresolved": unresolved, "missing_roots": missing_roots,
        "parse_errors": failures, "unreferenced_candidates": candidates,
        "summary": {"elf_files": len(inventory), "required_elf_files": len(required),
                    "unresolved_dependencies": len(unresolved),
                    "candidate_elf_files": len(candidates),
                    "candidate_bytes": sum(inventory[name]["size_bytes"] for name in candidates)},
        "warnings": warnings + sorted(search_warnings),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rootfs", type=Path, required=True)
    parser.add_argument("--profile", type=Path, help="JSON with entries, dynamic_roots and library_dirs; CLI flags add to these")
    parser.add_argument("--entry", action="append", default=[], help="virtual absolute ELF entry path; repeatable")
    parser.add_argument("--dynamic-root", action="append", default=[], help="virtual ELF path/glob explicitly retained for dlopen")
    parser.add_argument("--library-dir", action="append", default=[], help="explicit runtime library path inside rootfs")
    parser.add_argument("--symbols", action="store_true", help="include dynamic imports/exports")
    parser.add_argument("--output", type=Path, help="write JSON here; otherwise stdout")
    parser.add_argument("--strict", action="store_true", help="exit 2 on unresolved dependencies, missing roots or parse errors")
    args = parser.parse_args()
    if args.profile:
        try:
            profile = json.loads(args.profile.read_text(encoding="utf-8"))
            if not isinstance(profile, dict):
                raise AuditError("profile must be a JSON object")
            for field, destination in (("entries", "entry"), ("dynamic_roots", "dynamic_root"), ("library_dirs", "library_dir")):
                values = profile.get(field, [])
                if not isinstance(values, list) or any(not isinstance(value, str) for value in values):
                    raise AuditError("profile " + field + " must be an array of strings")
                setattr(args, destination, values + getattr(args, destination))
        except (OSError, ValueError) as exc:
            parser.error("invalid profile: " + str(exc))
    if any(not item.startswith("/") for item in args.entry + args.dynamic_root + args.library_dir):
        parser.error("all entry, dynamic-root and library-dir paths must be absolute inside rootfs")
    try:
        report = audit(args.rootfs, args.entry, args.dynamic_root, args.library_dir, args.symbols)
    except (OSError, AuditError) as exc:
        parser.error(str(exc))
    output = json.dumps(report, ensure_ascii=False, indent=2) + "\n"
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(output, encoding="utf-8")
        print(json.dumps(report["summary"], ensure_ascii=False))
    else:
        sys.stdout.write(output)
    return 2 if args.strict and (report["unresolved"] or report["missing_roots"] or report["parse_errors"]) else 0


if __name__ == "__main__":
    raise SystemExit(main())

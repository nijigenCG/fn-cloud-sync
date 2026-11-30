#!/usr/bin/env python3
"""Offline, bounded ARM64/x86 disassembly of named ELF functions.

Optional analysis dependencies: Capstone (pip install capstone), and GNU
readelf for non-exported static symbols. Neither is an application dependency.
This emits instructions, not reconstructed or behavior-equivalent C++ source.
"""
import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys

from elf_audit import AuditError, read_elf


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--elf", type=Path, required=True)
    selector = parser.add_mutually_exclusive_group(required=True)
    selector.add_argument("--symbol", action="append", help="exact ELF symbol name; repeatable")
    selector.add_argument("--address", type=lambda value: int(value, 0))
    parser.add_argument("--size", type=lambda value: int(value, 0), help="required with --address")
    parser.add_argument("--max-instructions", type=int, default=10000)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if args.address is not None and (args.size is None or args.size <= 0):
        parser.error("--address requires a positive --size")
    if args.symbol and args.size is not None:
        parser.error("--size is only supported with --address")
    if args.max_instructions < 1:
        parser.error("--max-instructions must be positive")
    try:
        import capstone
    except ImportError:
        parser.error("analysis-only dependency is missing; install Capstone with python3 -m pip install capstone")
    try:
        metadata = read_elf(args.elf, symbols=True)
        data = args.elf.read_bytes()
    except (OSError, AuditError) as exc:
        parser.error(str(exc))
    bits = metadata["elf_class"]
    order = "<" if metadata["byte_order"] == "little" else ">"
    endian = capstone.CS_MODE_LITTLE_ENDIAN if order == "<" else capstone.CS_MODE_BIG_ENDIAN
    if metadata["machine"] == 183:
        arch, mode = capstone.CS_ARCH_ARM64, endian
    elif metadata["machine"] in (3, 62):
        arch, mode = capstone.CS_ARCH_X86, capstone.CS_MODE_32 if bits == 32 else capstone.CS_MODE_64
    else:
        parser.error("this helper currently supports AArch64 and x86 ELF inputs")
    symbols = {entry["name"]: (entry["value"], entry["size"])
               for entry in metadata["exports"] if entry["type"] == 2 and entry["size"]}
    if args.symbol and shutil.which("readelf"):
        # readelf reads the file; it does not launch the executable or loader.
        result = subprocess.run(["readelf", "-WsW", str(args.elf)], capture_output=True,
                                text=True, timeout=30, env={**os.environ, "LC_ALL": "C"})
        if result.returncode == 0:
            for line in result.stdout.splitlines():
                match = re.match(r"\s*\d+:\s+([0-9a-fA-F]+)\s+(\d+)\s+FUNC\s+\w+\s+\w+\s+\d+\s+(\S+)", line)
                if match and int(match[2]):
                    symbols[match[3]] = (int(match[1], 16), int(match[2]))
    selected = []
    for name in args.symbol or []:
        if name not in symbols:
            parser.error("symbol not found or has no bounded size: " + name)
        selected.append((name, *symbols[name]))
    if args.address is not None:
        selected.append(("explicit address range", args.address, args.size))
    header = struct.unpack_from(order + ("HHIIIIIHHHHHH" if bits == 32 else "HHIQQQIHHHHHH"), data, 16)
    phoff, stride, count = header[4], header[8], header[9]
    if count == 0xffff:
        parser.error("extended program-header numbering is not supported by this disassembly helper")
    segments = []
    for index in range(count):
        p = struct.unpack_from(order + ("IIIIIIII" if bits == 32 else "IIQQQQQQ"), data, phoff + index * stride)
        kind, offset, address, size = (p[0], p[1], p[2], p[4]) if bits == 32 else (p[0], p[2], p[3], p[5])
        if kind == 1:
            segments.append((offset, address, size))
    lines = ["; Offline instruction decoding; no target execution or source reconstruction",
             "; input: " + args.elf.name, "; sha256: " + hashlib.sha256(data).hexdigest(),
             "; machine: " + str(metadata["machine"]), "; capstone: " + capstone.__version__]
    decoder = capstone.Cs(arch, mode)
    for name, address, size in selected:
        if size > 16 * 1024 * 1024:
            parser.error("requested function/range exceeds 16 MiB")
        payload = None
        for offset, base, span in segments:
            if base <= address and address + size <= base + span:
                payload = data[offset + address - base:offset + address - base + size]
                break
        if payload is None:
            parser.error("function range is outside file-backed PT_LOAD segments: " + name)
        lines.extend(["", f"; {name}: address=0x{address:x}, bytes={size}"])
        decoded_end = address
        emitted = 0
        for instruction in decoder.disasm(payload, address):
            if emitted == args.max_instructions:
                lines.append("; instruction limit reached; output is incomplete")
                break
            lines.append(f"{instruction.address:016x}:  {instruction.mnemonic:<9} {instruction.op_str}")
            decoded_end = instruction.address + instruction.size
            emitted += 1
        if decoded_end != address + size:
            lines.append(f"; decoded {decoded_end - address}/{size} bytes; trailing data or undecoded instructions remain")
    text = "\n".join(lines) + "\n"
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(text, encoding="utf-8")
    else:
        sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

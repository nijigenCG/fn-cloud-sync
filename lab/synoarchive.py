#!/usr/bin/env python3
"""Catalog or extract selected members using Synology's official SDK library."""

import argparse
import ctypes
import hashlib
import os
from pathlib import Path, PurePosixPath


# Defined by the DSM 7.3 SDK in synocodesign/synoarchive.h.
KEY_TYPES = {"pat": 0, "spk": 3}
ARCHIVE_EXTRACT_NO_OVERWRITE = 0x0008
ARCHIVE_EXTRACT_SECURE_SYMLINKS = 0x0100
ARCHIVE_EXTRACT_SECURE_NODOTDOT = 0x0200


def load_sdk():
    library = ctypes.CDLL("libsynocodesign.so.7")
    char = ctypes.c_char_p
    handle = ctypes.c_void_p
    library.synoarchive_init.argtypes = [char]
    library.synoarchive_init.restype = handle
    library.synoarchive_open_with_keytype.argtypes = [handle, char, ctypes.c_uint]
    library.synoarchive_open_with_keytype.restype = ctypes.c_bool
    library.synoarchive_get_filenum.argtypes = [handle]
    library.synoarchive_get_filenum.restype = ctypes.c_size_t
    library.synoarchive_get_filelist.argtypes = [handle]
    library.synoarchive_get_filelist.restype = ctypes.POINTER(char)
    library.synoarchive_extract_multiple.argtypes = [
        handle,
        ctypes.POINTER(char),
        ctypes.c_uint32,
    ]
    library.synoarchive_extract_multiple.restype = ctypes.c_bool
    library.synoarchive_free.argtypes = [handle]
    library.synoarchive_free.restype = None
    return library


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--kind", choices=KEY_TYPES, required=True)
    parser.add_argument("--member", action="append", default=[])
    args = parser.parse_args()

    archive = args.archive.resolve(strict=True)
    destination = args.destination.resolve(strict=True)
    if not destination.is_dir() or any(destination.iterdir()):
        parser.error("destination must be an existing empty directory")
    for name in args.member:
        member = PurePosixPath(name)
        if member.is_absolute() or ".." in member.parts or not member.parts:
            parser.error(f"unsafe member name {name!r}")

    with archive.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
        if digest != args.sha256.lower():
            parser.error("archive SHA-256 differs from the expected digest")

        library = load_sdk()
        context = library.synoarchive_init(os.fsencode(destination))
        if not context:
            raise SystemExit("SDK could not create an archive context")
        try:
            # Pin the file descriptor used for hashing to the file opened by the SDK.
            source_path = os.fsencode(f"/proc/self/fd/{source.fileno()}")
            if not library.synoarchive_open_with_keytype(
                context, source_path, KEY_TYPES[args.kind]
            ):
                raise SystemExit("SDK rejected the archive during verification")

            entries = library.synoarchive_get_filelist(context)
            if not entries:
                raise SystemExit("SDK could not list archive members")
            count = library.synoarchive_get_filenum(context)
            names = [entries[index] for index in range(count)]
            print(f"signature_open=ok members={count}", flush=True)
            if not args.member:
                for name in names:
                    print(os.fsdecode(name))
                return

            requested = [os.fsencode(name) for name in args.member]
            if set(requested).difference(names):
                raise SystemExit("requested members missing from verified archive")
            selection = (ctypes.c_char_p * (len(requested) + 1))(*requested, None)
            flags = (
                ARCHIVE_EXTRACT_NO_OVERWRITE
                | ARCHIVE_EXTRACT_SECURE_SYMLINKS
                | ARCHIVE_EXTRACT_SECURE_NODOTDOT
            )
            if not library.synoarchive_extract_multiple(context, selection, flags):
                raise SystemExit("SDK extraction failed")
            print(f"extracted_members={len(requested)}")
        finally:
            library.synoarchive_free(context)


if __name__ == "__main__":
    main()

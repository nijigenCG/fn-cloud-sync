#!/usr/bin/env python3
"""Inspect declared Synology UI dependencies and apply the version-pinned Cloud Sync standalone flag.

This does not copy vendor code, rewrite vendor JavaScript, or automatically prune assets.
"""
from __future__ import annotations

import argparse
import copy
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import stat
import tempfile
from collections import deque

APP_ID = "SYNO.SDS.DSCloudSync.Instance"
SUPPORTED_VERSION = "2.7.3-2721"
# SHA256 of canonical JSON for the config inside the verified official ARMv8 SPK.
CONFIG_SEMANTIC_SHA256 = "998011b51672910035080fc03acf7764635622c442234b749c0e5bd2efe56f54"
CONFIG_FILE_SHA256 = "848aa8168a1fb5d63ed4414aa25f2636f22e50c955c23df624c162a0b0e290f9"
DSM_SDS_SHA256 = "cdec9d873c49f01744e1a4aa3ffb2ab4512f0cf71f7c33977a3fc7740cecc7aa"


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def canonical_json(value) -> bytes:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode("utf-8")


def _unique_pairs(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON object key")
        result[key] = value
    return result


def load_json(data: bytes):
    return json.loads(data.decode("utf-8"), object_pairs_hook=_unique_pairs)


def _read_regular(path: Path, maximum: int = 8 * 1024 * 1024) -> bytes:
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_size > maximum:
        raise ValueError(f"expected a bounded regular file: {path.name}")
    return path.read_bytes()


def _replace(path: Path, data: bytes, mode: int) -> None:
    descriptor, temporary = tempfile.mkstemp(prefix=".ui-config-", dir=path.parent)
    try:
        with os.fdopen(descriptor, "wb") as target:
            os.fchmod(target.fileno(), mode & 0o777)
            target.write(data)
            target.flush()
            os.fsync(target.fileno())
        os.replace(temporary, path)
    finally:
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass


def patch_cloudsync_standalone(app_dir: Path) -> dict:
    """Add only Instance.allowStandalone=true to the exact supported app/config.

    Fails closed for changed vendor configuration, unexpected application type, altered
    dependencies, duplicate JSON keys, or a stale compressed config. Idempotent on the
    exact previously patched configuration. Invoke on a disposable build tree.
    """
    config_path = Path(app_dir) / "config"
    original = _read_regular(config_path)
    config = load_json(original)
    try:
        application = config["dscs_package.js"][APP_ID]
        if (application["version"] != SUPPORTED_VERSION or application["type"] != "app"
                or application["appWindow"] != "SYNO.SDS.DSCloudSync.View.MainWindow"):
            raise ValueError("unsupported Cloud Sync application metadata")
    except (KeyError, TypeError) as error:
        raise ValueError("Cloud Sync application declaration is missing") from error
    if "allowStandalone" in application and application["allowStandalone"] is not True:
        raise ValueError("unexpected existing standalone setting")
    unpatched = copy.deepcopy(config)
    unpatched["dscs_package.js"][APP_ID].pop("allowStandalone", None)
    if sha256(canonical_json(unpatched)) != CONFIG_SEMANTIC_SHA256:
        raise ValueError("Cloud Sync config differs from the analyzed ARMv8 2.7.3-2721 input")
    compressed_path = config_path.with_name("config.gz")
    compressed = None
    if compressed_path.exists() or compressed_path.is_symlink():
        compressed = _read_regular(compressed_path)
        try:
            with gzip.GzipFile(fileobj=io.BytesIO(compressed)) as archive:
                expanded = archive.read(8 * 1024 * 1024 + 1)
        except (OSError, EOFError) as error:
            raise ValueError("invalid compressed UI config") from error
        if len(expanded) > 8 * 1024 * 1024 or canonical_json(load_json(expanded)) != canonical_json(config):
            raise ValueError("compressed UI config disagrees with config")
    changed = application.get("allowStandalone") is not True
    application["allowStandalone"] = True
    updated = json.dumps(config, ensure_ascii=True, separators=(",", ":")).encode("utf-8") + b"\n"
    if changed:
        _replace(config_path, updated, config_path.stat().st_mode)
        if compressed is not None:
            _replace(compressed_path, gzip.compress(updated, mtime=0), compressed_path.stat().st_mode)
    else:
        updated = original
    return {
        "application": APP_ID,
        "version": SUPPORTED_VERSION,
        "changed": changed,
        "change": {"allowStandalone": True},
        "config_sha256_before": sha256(original),
        "config_sha256_after": sha256(updated),
        "compressed_config_updated": changed and compressed is not None,
        "browser_query_required": "?launchApp=" + APP_ID,
    }


def _safe_script(config: Path, script: str) -> Path | None:
    if script.startswith("."):
        if script in {".url", ".url-v2", ".legacy"}:
            return None
    candidate = Path(script)
    if candidate.is_absolute() or ".." in candidate.parts or not script.endswith(".js"):
        raise ValueError(f"unsupported UI script declaration: {script}")
    path = config.parent / candidate
    # Read-only reporting follows no script symlinks and never uses a manifest to delete files.
    if path.is_symlink():
        raise ValueError("UI script symlink requires explicit review")
    return path


def build_ui_manifest(dsm_root: Path, cloudsync_app: Path, roots=None) -> dict:
    """Return conservative declared / co-resident JS dependency reachability.

    Shared bootstrap frameworks and runtime-computed loaders are explicitly outside this
    graph. The report is not an asset deletion whitelist.
    """
    dsm_root = Path(dsm_root)
    cloudsync_app = Path(cloudsync_app)
    synoman = dsm_root / "usr/syno/synoman"
    modules = synoman / "webman/modules"
    if not modules.is_dir():
        raise ValueError("DSM modules directory is missing")
    configs = [cloudsync_app / "config", *sorted(modules.rglob("config"))]
    registry = {}
    scripts = {}
    parse_errors = []
    duplicates = []
    for config_path in configs:
        try:
            value = load_json(_read_regular(config_path))
            if not isinstance(value, dict):
                raise ValueError("UI config must contain an object")
            staged = []
            for script_name, definitions in value.items():
                if not isinstance(definitions, dict):
                    raise ValueError("UI script definitions must contain an object")
                script = _safe_script(config_path, script_name)
                for symbol, metadata in definitions.items():
                    if isinstance(metadata, list) and not metadata:
                        metadata = {}
                    if not isinstance(metadata, dict):
                        raise ValueError("unsupported UI symbol metadata")
                    dependencies = metadata.get("depend", [])
                    if not isinstance(dependencies, list) or not all(isinstance(item, str) for item in dependencies):
                        raise ValueError("unsupported UI dependency declaration")
                    staged.append((symbol, {"config": config_path, "script": script,
                                            "dependencies": dependencies, "type": metadata.get("type", "lib")}))
            for symbol, node in staged:
                if symbol in registry:
                    duplicates.append({"symbol": symbol, "first_config": str(registry[symbol]["config"]),
                                       "other_config": str(config_path)})
                    continue
                registry[symbol] = node
                if node["script"] is not None:
                    scripts.setdefault(node["script"], []).append(symbol)
        except (OSError, UnicodeError, ValueError) as error:
            if config_path == cloudsync_app / "config":
                raise
            parse_errors.append({"config": str(config_path.relative_to(dsm_root)), "error": str(error)})
    roots = list(roots if roots is not None else [APP_ID])
    if not roots or not all(isinstance(item, str) and item for item in roots):
        raise ValueError("at least one UI root symbol is required")
    pending = deque((symbol, "entry root") for symbol in roots)
    visited = set()
    selected_scripts = set()
    reasons = {}
    unresolved = set()
    while pending:
        symbol, reason = pending.popleft()
        reasons.setdefault(symbol, set()).add(reason)
        if symbol in visited:
            continue
        visited.add(symbol)
        node = registry.get(symbol)
        if node is None:
            unresolved.add(symbol)
            continue
        pending.extend((dependency, "declared dependency of " + symbol) for dependency in node["dependencies"])
        script = node["script"]
        if script is not None and script not in selected_scripts:
            selected_scripts.add(script)
            pending.extend((neighbor, "co-resident in " + script.name) for neighbor in scripts[script])
    def label(path: Path) -> str:
        try:
            return "CloudSync/app/" + str(path.relative_to(cloudsync_app))
        except ValueError:
            return str(path.relative_to(dsm_root))
    files = []
    literal_calls = []
    computed_calls = []
    source_definitions = {}
    call_pattern = re.compile(r"(?P<api>SYNO\.SDS\.(?:JSLoadPromise|JSLoad|AppLaunch|WindowLaunch)|Ext\.(?:getClassByName|create))\(\s*(?P<arg>[^,)]*)")
    literal_pattern = re.compile(r"^(['\"])([A-Za-z0-9_.]+)\1$")
    for script in sorted(selected_scripts):
        content = _read_regular(script)
        files.append({"path": label(script), "size": len(content), "sha256": sha256(content),
                      "registered_symbols": sorted(scripts[script])})
        for definition in re.finditer(r"Ext\.define\(\s*(['\"])([A-Za-z0-9_.]+)\1", content.decode("utf-8")):
            source_definitions.setdefault(definition.group(2), []).append(label(script))
        for match in call_pattern.finditer(content.decode("utf-8")):
            literal = literal_pattern.fullmatch(match.group("arg"))
            record = {"file": label(script), "call": match.group("api")}
            if literal:
                record["symbol"] = literal.group(2)
                record["in_declared_closure"] = literal.group(2) in visited
                literal_calls.append(record)
            else:
                record["byte_offset"] = match.start()
                computed_calls.append(record)
    return {
        "schema": 1, "scope": "declared dependencies plus all symbols in each selected JavaScript file",
        "roots": roots, "registered_symbol_count": len(registry), "selected_symbol_count": len(visited),
        "script_files": files,
        "symbols": [{"symbol": symbol, "reasons": sorted(reasons[symbol])} for symbol in sorted(visited)],
        "unresolved_declared_symbols": sorted(unresolved), "config_parse_errors": parse_errors,
        "duplicate_declarations": duplicates,
        "unregistered_but_defined_in_selected_scripts": [
            {"symbol": symbol, "files": source_definitions[symbol]} for symbol in sorted(unresolved) if symbol in source_definitions],
        "unresolved_and_not_defined_in_selected_scripts": sorted(unresolved - source_definitions.keys()),
        "literal_dynamic_calls": literal_calls, "computed_dynamic_calls": computed_calls,
        "safe_for_automatic_asset_pruning": False,
        "retain_shared_bootstrap": [
            "webman/entry and webman/sds initialization", "webman/desktop bundle (defines CreateStandaloneDesktop)",
            "synoSDSjslib, ExtJS, Vue and shared widgets", "language/text/CSS/image resources",
            "FileChooser directory and implicitly referenced framework helpers", "OAuth callbacks and WebAPI configuration",
        ],
        "limitations": [
            "JavaScript inherits framework classes that are absent from per-app depend arrays.",
            "Computed loader targets, CSS URLs, language variants and runtime branches are not a complete static graph.",
            "The standalone entry uses the DSM UI framework and API bootstrap; no full framework removal is claimed.",
        ],
    }


def extract_assigned_function(source: str, name: str) -> str:
    """Extract a known vendor function for isolated behavior testing, never for production patching.

    This intentionally small scanner supports strings/comments in the analyzed functions;
    it is not a general JavaScript parser. The source SHA is pinned by the caller.
    """
    prefix = name + "=function("
    if source.count(prefix) != 1:
        raise ValueError("expected exactly one assigned function")
    start = source.index(prefix) + len(name) + 1
    body = source.index("{", start)
    depth = 0
    quote = None
    comment = None
    cursor = body
    while cursor < len(source):
        character = source[cursor]
        following = source[cursor:cursor + 2]
        if comment == "line":
            if character == "\n":
                comment = None
        elif comment == "block":
            if following == "*/":
                comment = None
                cursor += 1
        elif quote:
            if character == "\\":
                cursor += 1
            elif character == quote:
                quote = None
        elif following == "//":
            comment = "line"
            cursor += 1
        elif following == "/*":
            comment = "block"
            cursor += 1
        elif character in "'\"`":
            quote = character
        elif character == "{":
            depth += 1
        elif character == "}":
            depth -= 1
            if depth == 0:
                return source[start:cursor + 1]
        cursor += 1
    raise ValueError("unterminated assigned function")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    subcommands = parser.add_subparsers(dest="command", required=True)
    patch = subcommands.add_parser("patch-standalone", help="patch a verified, disposable CloudSync/app build directory")
    patch.add_argument("app", type=Path)
    manifest = subcommands.add_parser("manifest", help="report declared UI dependencies without pruning files")
    manifest.add_argument("--dsm-root", required=True, type=Path)
    manifest.add_argument("--cloudsync-app", required=True, type=Path)
    manifest.add_argument("--root-symbol", action="append")
    manifest.add_argument("--output", type=Path)
    arguments = parser.parse_args()
    if arguments.command == "patch-standalone":
        result = patch_cloudsync_standalone(arguments.app)
    else:
        result = build_ui_manifest(arguments.dsm_root, arguments.cloudsync_app, arguments.root_symbol)
    encoded = json.dumps(result, ensure_ascii=False, indent=2) + "\n"
    if getattr(arguments, "output", None):
        arguments.output.parent.mkdir(parents=True, exist_ok=True)
        _replace(arguments.output, encoded.encode("utf-8"), 0o644)
    else:
        print(encoded, end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

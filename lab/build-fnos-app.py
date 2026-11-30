#!/usr/bin/env python3
"""Build the fnOS package from vendor archives and the maintained fnOS files."""
import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile


def patch_vendor_javascript(path, replacements):
    source = path.read_text(encoding="utf-8")
    for original, replacement in replacements:
        if source.count(original) != 1:
            raise SystemExit(f"Unexpected vendor JavaScript in {path.name}: {original}")
        source = source.replace(original, replacement)
    content = source.encode("utf-8")
    path.write_bytes(content)
    path.with_suffix(".js.gz").write_bytes(gzip.compress(content, mtime=0))


workspace = Path(__file__).resolve().parent.parent
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--inputs", type=Path, default=workspace / ".tmp")
parser.add_argument("--output", type=Path, default=workspace / ".tmp/fnos-build")
parser.add_argument("--fnpack", default="fnpack", help="fnpack executable name or path")
parser.add_argument("--native-binary", type=Path, help="prebuilt native host executable (AArch64 Linux)")
parser.add_argument("--experimental-prune", action="store_true",
                    help="build a separate rootfs copy with static-only top-level library candidates removed; requires target regression")
args = parser.parse_args()
inputs = args.inputs.resolve()
build = args.output.resolve()
package = build / "cloudsync-native"
root = build / "rootfs"
sys.path.insert(0, str(workspace / "tools"))
from elf_audit import audit, read_elf
from ui_manifest import patch_cloudsync_standalone, build_ui_manifest
from prune_runtime import prune_copy
if os.geteuid() != 0 or os.uname().machine != "aarch64":
    raise SystemExit("Run as root on the ARM64 fnOS guest.")
if build.exists():
    raise SystemExit(f"Build output already exists: {build}")
required_inputs = [
    inputs / "dsm73/pat/hda1.tgz", inputs / "spk-2721/meta/INFO",
    inputs / "spk-2721/meta/package.tgz", inputs / "spk-2721/meta/scripts/start-stop-status",
    inputs / "fnos-vendor-relay/spk/package.tgz",
]
missing_inputs = [str(path) for path in required_inputs if not path.is_file()]
if missing_inputs:
    raise SystemExit("Prepare verified vendor inputs according to BUILD.md:\n" + "\n".join(missing_inputs))
fnpack = shutil.which(args.fnpack)
if not fnpack:
    raise SystemExit("Install fnpack or pass --fnpack /path/to/fnpack")
if args.native_binary:
    native_binary = args.native_binary.resolve(strict=True)
else:
    subprocess.run(["make", "-C", str(workspace), "all"], check=True)
    native_binary = workspace / "build/cloudsync-native"
native_info = read_elf(native_binary)
if native_info["machine"] != 183 or native_info["elf_class"] != 64:
    raise SystemExit("Native host executable must be AArch64 Linux; build it on the target fnOS host")
build.mkdir(mode=0o755, parents=True)
shutil.copytree(workspace / "fnos/cloudsync-native", package)
shutil.copyfile(native_binary, package / "app/cloudsync-native")
os.chmod(package / "app/cloudsync-native", 0o755)
root.mkdir()
prefixes = (
    "usr/syno/synoman/scripts/", "usr/syno/synoman/synoSDSjslib/",
    "usr/syno/synoman/webman/texts/", "usr/syno/synoman/webman/resources/",
    "usr/syno/synoman/webman/desktop/", "usr/syno/synoman/webman/sds/",
    "usr/syno/synoman/webman/taskbar/", "usr/syno/synoman/webman/entry/",
    "usr/syno/synoman/webman/login/", "usr/syno/synoman/webman/unsupported-browsers/",
    "usr/syno/synoman/webman/modules/", "usr/lib/security/", "usr/lib/nss_syno/",
    "etc.defaults/pam.d/", "usr/share/icu/64.2/",
    "usr/syno/etc.defaults/user.data.conf/",
)
members = {
    "bin", "sbin", "lib", "lib64", "usr/lib64", "etc.defaults/VERSION",
    "etc.defaults/nginx/scgi_params", "etc.defaults/nginx/mime.types", "etc.defaults/synopackageslimit.conf",
    "etc.defaults/ssl/certs/ca-certificates.crt", "usr/share/uap-cpp/regexes.yaml",
    # The vendor libldb and libtevent resolve this dependency via their RPATH.
    "usr/lib/samba/libreplace-samba4.so",
    "etc.defaults/passwd", "etc.defaults/group", "etc.defaults/group_desc",
    "etc.defaults/shadow", "etc.defaults/nsswitch.conf", "etc.defaults/synouser.conf",
    "etc.defaults/synoinfo.conf", "usr/syno/etc.defaults/user.data.conf",
    "usr/syno/etc.defaults/webapi/scope", "usr/syno/etc.defaults/www/DSM.json",
    "usr/syno/etc.defaults/synocached/synocached.default.conf",
    "usr/syno/lib/systemd/scripts/syno-local-auth-rebuild.sh",
    "usr/syno/lib/systemd/scripts/before-dsm-ready.sh",
    "usr/lib/tmpfiles.d/run-synosdk.conf", "usr/lib/tmpfiles.d/run-synosdk-lock.conf",
    "usr/syno/synoman/webapi/dsm.auth", "usr/syno/synoman/webapi/webui.auth",
    "usr/syno/synoman/webapi/lib.def", "usr/syno/synoman/webapi/entry.cgi", "usr/sbin/btrfs",
    "usr/syno/synoman/webman/desktop.html", "usr/syno/synoman/webman/favicon.ico",
    "usr/syno/synoman/webman/safari_pin_icon.svg", "usr/syno/synoman/webman/login.cgi",
    "usr/syno/synoman/webman/modules/login.cgi", "usr/syno/synosdk/texts/enu/events",
    "usr/syno/synoman/webman/pingpong.cgi",
    "usr/syno/synoman/webman/authenticate.cgi", "usr/syno/sbin/synoscgi_socket.js",
}
for name in (
    "sh", "bash", "mkdir", "chmod", "chown", "sed", "openssl-3", "redis-server",
    "nginx", "get_key_value", "logger", "synonode",
):
    members.add("usr/bin/" + name)
for name in ("synosetkeyvalue", "synofileutil", "synobootseq", "cgi-keygen", "synotokenmgr", "synotaskmgr", "synoacltool", "synopkg", "synopingpong"):
    members.add("usr/syno/bin/" + name)
for name in ("synocgid", "synocgitool", "synoscgi", "synouser", "synogroup", "synoshare",
             "synoappconfigcache", "synoplugind", "synopersonalupdater"):
    members.add("usr/syno/sbin/" + name)
for name in (
    "SYNO.API.Info", "SYNO.API.Auth", "SYNO.API.Encryption", "SYNO.Core.AppPriv",
    "SYNO.Core.Desktop", "SYNO.Core.FileHandle", "SYNO.Core.Package", "SYNO.Core.QuickStart", "SYNO.Core.Share",
):
    members.add("usr/syno/synoman/webapi/" + name + ".lib")
    members.add("usr/syno/synoman/webapi/lib/" + name + ".so")
members.add("usr/syno/synoman/webapi/SYNO.Core.File.lib")
members.add("usr/syno/synoman/webapi/lib/webapi_file.so")
# SCGI handles the compound request itself. The declaration's NotExist.so
# entry is stock and does not refer to a file to extract.
members.add("usr/syno/synoman/webapi/SYNO.Entry.Request.lib")
members.add("usr/syno/synoman/webapi/lib/webapi_entry_polling.so")

with tarfile.open(inputs / "dsm73/pat/hda1.tgz") as archive:
    selected = []
    for member in archive:
        name = member.name.removeprefix("./").rstrip("/")
        library = name.startswith("usr/lib/") and "/" not in name[len("usr/lib/"):] and ".so" in name
        if name in members or library or name.startswith(prefixes):
            selected.append(member)
    found = {member.name.removeprefix("./").rstrip("/") for member in selected}
    missing = members - found
    if missing:
        raise SystemExit("Missing vendor members: " + ", ".join(sorted(missing)))
    for member in selected:
        archive.extract(member, root)

vendor = root / "var/packages/CloudSync"
(vendor / "target").mkdir(parents=True)
shutil.copyfile(inputs / "spk-2721/meta/INFO", vendor / "INFO")
(vendor / "scripts").mkdir()
shutil.copyfile(inputs / "spk-2721/meta/scripts/start-stop-status", vendor / "scripts/start-stop-status")
os.chmod(vendor / "scripts/start-stop-status", 0o755)
with tarfile.open(inputs / "spk-2721/meta/package.tgz") as archive:
    archive.extractall(vendor / "target")
entry_patch = patch_cloudsync_standalone(vendor / "target/app")
(build / "standalone-entry.json").write_text(json.dumps(entry_patch, indent=2) + "\n")

# The fnOS kernel cannot supply DSM extended stat metadata. Cloud Sync's
# directory-only picker needs the path. The original task API checks it again.
patch_vendor_javascript(vendor / "target/app/dscs_package.js", [
    ('needrw:false,enumC2Share:true,usage:{type:"chooseDir"}',
     'needrw:false,enumC2Share:true,fnosLocalPaths:true,usage:{type:"chooseDir"}'),
])
patch_vendor_javascript(root / "usr/syno/synoman/webman/modules/FileChooser/FileChooser.js", [
    ('c=SYNO.SDS.Utils.FileChooser.Utils.ParseTreeNode(c,d);',
     'c=SYNO.SDS.Utils.FileChooser.Utils.ParseTreeNode(c,d,b.fnosLocalPaths);'),
    ('additional:["real_path","size","owner","time","perm","type","mount_point_type","is_recycle_bin"]',
     'additional:b.fnosLocalPaths?["real_path"]:'
     '["real_path","size","owner","time","perm","type","mount_point_type","is_recycle_bin"]'),
    ('ParseTreeNode:function(a,d){var b;var c=0;',
     'ParseTreeNode:function(a,d,fnosLocalPaths){'
     'if(fnosLocalPaths&&d.id!=="fm_root"&&d.id!=="fm_fav_root"){'
     'return{id:d.attributes.type+a.path,leaf:false,draggable:false,'
     'spath:a.path,path:a.additional.real_path,qtip:a.name,text:a.name,'
     'is_snapshot:a.is_snapshot,'
     'is_recycle_bin:SYNO.SDS.Utils.FileChooser.Utils.isRecycleBinFolder(a.path),'
     'type:d.attributes.type,children:a.children};}var b;var c=0;'),
])
(vendor / "etc").mkdir()
(vendor / "tmp").symlink_to("/tmp/cloudsync-package")
shutil.copyfile(vendor / "target/etc/setting.conf", vendor / "etc/setting.conf")
(vendor / "enabled").touch()
for path in ("dev", "proc", "run", "tmp", "etc", "var/log", "volume1"):
    (root / path).mkdir(parents=True, exist_ok=True)
(root / "var/run").symlink_to("../run")
(root / "usr/syno/synoman/webapi/encryption.cgi").symlink_to("entry.cgi")
relay_names = (
    "usr/syno/lib/libsynorelayd.so",
    "usr/syno/lib/libsynorelayd.so.7",
    "usr/syno/lib/libsynorelayd.so.7.2",
)
with tarfile.open(inputs / "fnos-vendor-relay/spk/package.tgz") as archive:
    for name in relay_names:
        archive.extract(archive.getmember(name), root)
(root / "usr/lib/libsynorelayd.so.7").symlink_to("../syno/lib/libsynorelayd.so.7")
sdk_target = Path("aarch64-unknown-linux-gnu/aarch64-unknown-linux-gnu/sysroot")
headers = inputs / "sdk-ui-headers/usr/local"
sdk_lib = inputs / "toolkit73/dev/usr/local" / sdk_target / "usr/lib"
sdk_compile = [
    "c++", "-std=c++17", "-DNO_PROTO", "-I", str(headers / "include"),
    "-idirafter", str(headers / sdk_target / "usr/include"),
]
sdk_link = ["-L", str(sdk_lib), f"-Wl,-rpath-link,{sdk_lib}"]
for source, destination, libraries in (
    ("native-ui-entry.cpp", "usr/syno/synoman/cloudsync-entry.cgi", ["-lsynohtmlhandler", "-ldsm"]),
    ("native-share-init.cpp", "usr/syno/bin/cloudsync-share-init", ["-lsynocore"]),
):
    subprocess.run(
        [*sdk_compile, str(workspace / "lab" / source), *sdk_link, *libraries, "-o", str(root / destination)],
        check=True,
    )
subprocess.run(
    ["cc", "-O2", "-Wall", "-Wextra", "-Werror", "-o", str(root / "usr/bin/systemctl"),
     str(workspace / "lab/native-package-status.c")],
    check=True,
)
for path in root.rglob("*"):
    if path.is_dir() and not path.is_symlink():
        os.chmod(path, 0o755)
    elif not path.is_symlink() and (path.is_relative_to(root / "usr") or path.is_relative_to(vendor / "target")):
        mode = path.stat().st_mode & 0o7777
        os.chmod(path, mode | 0o444 | (0o111 if mode & 0o111 else 0))
os.chmod(root, 0o755)
os.chmod(root / "tmp", 0o1777)
for path in package.rglob("*"):
    if path.is_dir():
        os.chmod(path, 0o755)
    elif path.parent.name == "cmd" or path.suffix == ".sh":
        os.chmod(path, 0o755)
# Explicit roots make a missing required program a build error. The runtime
# does not set LD_LIBRARY_PATH, so no artificial library search path is added.
profile = json.loads((workspace / "docs/evidence/dependency-profile.json").read_text())
entries = profile["entries"] + [
    "/usr/syno/synoman/cloudsync-entry.cgi",
    "/usr/syno/bin/cloudsync-share-init", "/usr/bin/systemctl", "/usr/syno/sbin/synopersonalupdater",
]
dependency_report = audit(root, entries, profile["dynamic_roots"], [], symbols=True)
dependency_report["build_profile"] = "compatibility"
(build / "dependency-report.json").write_text(json.dumps(dependency_report, indent=2) + "\n")
if dependency_report["unresolved"] or dependency_report["missing_roots"] or dependency_report["parse_errors"]:
    raise SystemExit("Runtime ELF closure is incomplete; inspect dependency-report.json before packaging")
ui_report = build_ui_manifest(root, vendor / "target/app")
(build / "ui-dependencies.json").write_text(json.dumps(ui_report, indent=2) + "\n")
prune_report = prune_copy(root, build / "rootfs-experimental", dependency_report,
                          apply=args.experimental_prune)
(build / "pruning-report.json").write_text(json.dumps(prune_report, indent=2) + "\n")
if args.experimental_prune:
    root = build / "rootfs-experimental"
input_hashes = {}
for path in required_inputs:
    with path.open("rb") as source:
        input_hashes[str(path.relative_to(inputs))] = hashlib.file_digest(source, "sha256").hexdigest()
(build / "build-inputs.json").write_text(json.dumps({
    "base_commit": "b672493563c871761dffe23b3e2842bada78dd25",
    "extracted_inputs_sha256": input_hashes,
    "native_binary": native_info,
    "profile": "experimental-static-prune" if args.experimental_prune else "compatibility",
}, indent=2) + "\n")
icons = vendor / "target/app/images"
(package / "app/ui/images").mkdir(parents=True, exist_ok=True)
for size in (64, 256):
    shutil.copyfile(icons / f"CloudSync_{size}.png", package / f"app/ui/images/icon_{size}.png")
shutil.copyfile(icons / "CloudSync_64.png", package / "ICON.PNG")
shutil.copyfile(icons / "CloudSync_256.png", package / "ICON_256.PNG")
with tarfile.open(package / "app/rootfs.tar.gz", "w:gz", compresslevel=3) as archive:
    archive.add(root, arcname=".")
with (package / "app/rootfs.tar.gz").open("rb") as source:
    checksum = hashlib.file_digest(source, "sha256").hexdigest()
(package / "app/rootfs.sha256").write_text(checksum + "  rootfs.tar.gz\n")
(build / "vendor-members.json").write_text(json.dumps(sorted(found), indent=2) + "\n")
subprocess.run([str(Path(fnpack).resolve()), "build", "-d", str(package)], cwd=build, check=True)
if not (build / "cloudsync-native.fpk").is_file():
    raise SystemExit("fnpack did not produce the requested package.")
print("fpk=" + str(build / "cloudsync-native.fpk"))

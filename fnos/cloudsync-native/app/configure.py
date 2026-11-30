"""Initialize a private DSM application account using the vendor tools and APIs."""
import http.client
import json
import os
from pathlib import Path
import pwd
import re
import secrets
import shutil
import subprocess
import sys
import time
import urllib.parse

from sso import owner_uid

root, state, app_share = map(Path, sys.argv[1:])
environment = {"PATH": "/usr/bin:/usr/sbin:/usr/syno/bin:/usr/syno/sbin"}
os.chdir(root / "run")

def native(*arguments, required=True):
    result = subprocess.run(["chroot", str(root), *arguments], env=environment, capture_output=True)
    if required and result.returncode:
        operation = f"{Path(arguments[0]).name} {arguments[1]}" if len(arguments) > 1 else Path(arguments[0]).name
        raise SystemExit(f"Native configuration command failed: {operation} exit={result.returncode}")
    return result


def visible_roots():
    mounts = json.loads(subprocess.check_output(
        ["findmnt", "--json", "--list", "--output", "TARGET,FSTYPE,UUID,FSROOT"], text=True,
    ))["filesystems"]
    accounts = {str(account.pw_uid): account.pw_name for account in pwd.getpwall()}
    result = {}
    for mount in mounts:
        volume = mount["target"]
        if (not re.fullmatch(r"/vol[1-9][0-9]*", volume)
                or mount["fstype"] not in {"btrfs", "ext4", "xfs"}):
            continue
        if not mount["uuid"]:
            raise SystemExit("fnOS data volume has no filesystem UUID")
        volume_name = Path(volume).name
        for source in sorted(Path(volume).iterdir()):
            if source.is_symlink() or not source.is_dir():
                continue
            name = {"@team": "team", "@appshare": "apps"}.get(source.name)
            if source.name.isdecimal() and source.name in accounts:
                account = accounts[source.name]
                name = f"user-{account}" if re.fullmatch(r"[a-zA-Z0-9_-]{1,16}", account) else f"user-{source.name}"
            if name:
                nested = {
                    entry["target"][len(str(source)):]: [entry["uuid"], entry["fsroot"]]
                    for entry in mounts if entry["target"].startswith(str(source) + "/")
                }
                result[f"{volume_name}-{name}"] = {"path": str(source), "uuid": mount["uuid"], "nested": nested}
    return result


def register_share(name):
    target = root / "volume1" / name
    if target.is_symlink():
        raise SystemExit("Invalid application volume directory")
    if native("/usr/syno/sbin/synoshare", "--get", name, required=False).returncode:
        native("/usr/syno/sbin/synoshare", "--add", name, "fnOS storage", f"/volume1/{name}", "", "", "", "1", "0")
    target.mkdir(mode=0o755, exist_ok=True)
    native("/usr/syno/sbin/synoshare", "--setuser", name, "RW", "+", username)
    return target


def mount_share(source, target):
    if source.resolve(strict=True) != source or not source.is_dir():
        raise SystemExit("The fnOS directory changed before it could be attached")
    subprocess.run(["mount", "--rbind", str(source), str(target)], check=True)
    subtree = subprocess.check_output(
        ["findmnt", "--json", "--submounts", "--list", "--output", "TARGET,VFS-OPTIONS", "--mountpoint", str(target)],
        text=True,
    )
    for node in json.loads(subtree)["filesystems"]:
        options = "remount,bind,nosuid,nodev,noexec"
        if "ro" in node["vfs-options"].split(","):
            options += ",ro"
        subprocess.run(["mount", "-o", options, node["target"]], check=True)


if owner_uid(state / "owner") is None:
    raise SystemExit("Cloud Sync owner file must identify a current fnOS administrator")
shares = visible_roots()
previous_mounts = state / "fnos-storage.json"
if previous_mounts.exists():
    previous = json.loads(previous_mounts.read_text())
    if any(shares.get(name) != item for name, item in previous.items()):
        raise SystemExit("A previously registered fnOS directory or data volume is missing or has changed")

username = "cloudsync-admin"
password = "Aa1!" + secrets.token_urlsafe(32)
accounts = (root / "etc/passwd").read_text().splitlines()
if not any(line.startswith(username + ":") for line in accounts):
    native("/usr/syno/sbin/synouser", "--add", username, password, "Cloud Sync administrator", "0", "", "0")
else:
    native("/usr/syno/sbin/synouser", "--setpw", username, password)
native("/usr/syno/sbin/synogroup", "--memberadd", "administrators", username, required=False)
if f"[{username}]" not in native("/usr/syno/sbin/synogroup", "--get", "administrators").stdout.decode():
    raise SystemExit("Native application administrator membership failed")
share_db = root / "usr/syno/etc/synoshare.db"
if not share_db.exists():
    native("/usr/syno/bin/cloudsync-share-init")
elif not previous_mounts.exists() and not (state / "synoshare.before-fnos-storage.db").exists():
    shutil.copy2(share_db, state / "synoshare.before-fnos-storage.db")
record = next(line.split(":") for line in (root / "etc/passwd").read_text().splitlines() if line.startswith(username + ":"))
data = app_share / "data"
if not data.exists():
    data.mkdir(mode=0o750)
    os.chown(data, int(record[2]), int(record[3]))
mount_share(data, register_share("data"))
targets = {name: register_share(name) for name in shares}
for name, item in shares.items():
    mount_share(Path(item["path"]), targets[name])
pending_mounts = previous_mounts.with_suffix(".new")
pending_mounts.write_text(json.dumps(shares, indent=2) + "\n")
pending_mounts.replace(previous_mounts)
print(f"fnos_data_roots_ready={len(shares)}")

def request(api, version, method, **parameters):
    authentication = {key: parameters.pop(key) for key in ("_sid", "SynoToken") if key in parameters}
    body = urllib.parse.urlencode(dict(api=api, version=version, method=method, **parameters))
    connection = http.client.HTTPConnection("127.0.0.1", 15132, timeout=20)
    try:
        path = "/webapi/entry.cgi?" + urllib.parse.urlencode(authentication)
        connection.request("POST", path, body, {"Content-Type": "application/x-www-form-urlencoded", "User-Agent": "Cloud Sync fnOS configuration"})
        response = connection.getresponse()
        payload = response.read(1048576)
        try:
            result = json.loads(payload)
        except (UnicodeError, ValueError):
            raise SystemExit(f"Native API returned a non-JSON response: {api}.{method} HTTP {response.status}") from None
    finally:
        connection.close()
    if not result.get("success"):
        raise SystemExit("Native API configuration failed: " + api + " code=" + str(result.get("error", {}).get("code")))
    return result.get("data", {})

for attempt in range(50):
    try:
        session = request("SYNO.API.Auth", 6, "login", account=username, passwd=password, session="webui", format="sid", enable_syno_token="yes")
        break
    except OSError:
        time.sleep(.1)
else:
    raise SystemExit("Native management listener did not become ready")
authentication = {"_sid": session["sid"], "SynoToken": session["synotoken"]}
try:
    rules = [
        {"entity_type": "user", "entity_name": username, "app_id": app, "allow_ip": ["0.0.0.0/0", "::/0"]}
        for app in ("SYNO.Desktop", "SYNO.SDS.DSCloudSync.Instance")
    ]
    request("SYNO.Core.AppPriv.Rule", 1, "set", **authentication, rules=json.dumps(rules))
    request("SYNO.Core.QuickStart.Info", 1, "hide_welcome", **authentication, welcome_upgrade_step="false")
finally:
    try:
        request("SYNO.API.Auth", 6, "logout", **authentication)
    except (OSError, SystemExit):
        print("Native bootstrap session logout did not return success.", file=sys.stderr)
descriptor = os.open(root / "run/.cloudsync-sso-password", os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
with os.fdopen(descriptor, "w") as destination:
    destination.write(password)
for old_name in ("bootstrap.password", "bootstrap.password.pending"):
    (state / old_name).unlink(missing_ok=True)
print("native_application_account_and_share_ready=yes")

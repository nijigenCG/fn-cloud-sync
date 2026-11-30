#!/bin/bash
set -euo pipefail
umask 077
ulimit -c 0
application=$1
share=$2
state=$3
volume_view=$(realpath -e "$4")/cloudsync-volume
root="$state/rootfs"
legacy="$share/.cloudsync-native"
if test -d "$legacy"; then
    for name in rootfs rootfs.previous runtime-version bootstrap.password startup.log; do
        if test -e "$legacy/$name" && ! test -e "$state/$name"; then
            mv "$legacy/$name" "$state/$name"
        fi
    done
    if test -f "$legacy/bootstrap.password.pending"; then
        if ! test -e "$state/bootstrap.password.pending"; then
            mv "$legacy/bootstrap.password.pending" "$state/bootstrap.password.pending"
        else
            rm "$legacy/bootstrap.password.pending"
        fi
    fi
    rm -f "$legacy/ready"
    rmdir "$legacy"
fi
install -d -m 0755 "$state/volume"
if test -d "$share/@cloudsync" && test -n "$(find "$share/@cloudsync" -mindepth 1 -maxdepth 1 -print -quit)"; then
    test ! -e "$state/volume/@cloudsync"
    mv "$share/@cloudsync" "$state/volume/@cloudsync"
fi
exec >>"$state/startup.log" 2>&1
cd "$application"
sha256sum --check rootfs.sha256 >/dev/null
if ! cmp -s rootfs.sha256 "$state/runtime-version"; then
    rm -rf "$state/rootfs.new"
    mkdir -m 0755 "$state/rootfs.new"
    python3 - "$state/rootfs.new" <<'PYTHON'
import sys
import tarfile
with tarfile.open("rootfs.tar.gz") as archive:
    archive.extractall(sys.argv[1])
PYTHON
    if test -d "$root"; then
        for path in etc usr/syno/etc var/packages/CloudSync/etc var/packages/CloudSync/var var/packages/CloudSync/home; do
            if test -d "$root/$path"; then
                mkdir -p "$state/rootfs.new/$path"
                cp -a "$root/$path/." "$state/rootfs.new/$path/"
            fi
        done
        rm -rf "$state/rootfs.previous"
        mv "$root" "$state/rootfs.previous"
    fi
    mv "$state/rootfs.new" "$root"
    cp rootfs.sha256 "$state/runtime-version"
fi
mount --make-rprivate /
mount -t proc -o nosuid,nodev,noexec proc "$root/proc"
mount -t tmpfs -o nosuid,nodev,mode=0755 tmpfs "$root/run"
mount -t tmpfs -o nosuid,nodev,mode=1777 tmpfs "$root/tmp"
systemd-tmpfiles --root "$root" --create run-synosdk.conf run-synosdk-lock.conf
install -d -m 0755 "$root/tmp/cloudsync-package" "$root/var/packages/CloudSync/var"
install -d -m 0700 "$root/var/packages/CloudSync/home"
test ! -L "$volume_view"
install -d -m 0755 "$volume_view"
test "$(stat -c '%u:%g:%a' "$volume_view")" = 0:0:755
install -d -m 0700 "$state/volume/@cloudsync" "$share/@cloudsync" "$volume_view/@cloudsync"
mount --bind "$volume_view" "$root/volume1"
mount --bind "$state/volume/@cloudsync" "$root/volume1/@cloudsync"
for node in null zero random urandom; do
    touch "$root/dev/$node"
    mount --bind "/dev/$node" "$root/dev/$node"
done
install -d -m 0755 "$root/run/synostorage"
mkdir -p "$root/run/synoplugind/tmp" \
    "$root/var/log" "$root/usr/syno/etc/private" "$root/usr/syno/etc/preference" \
    "$root/etc/nginx" "$root/etc/samba" "$root/var/lib/nginx" "$root/var/log/nginx"
install -d -m 0755 "$root/usr/syno/synoman/webman/3rdparty" "$root/var/cache/js_config_parser"
chmod 0755 "$root/usr/syno/etc/private"
install -d -m 1777 "$root/usr/syno/etc/private/session"
install -d -o 1 -g 1 -m 0755 "$root/run/ha" "$root/run/ha/lock"
device=$(findmnt -n --nofsroot -o SOURCE --target "$share")
printf '%s\t/volume1\tnormal\tnot-building\tloc-internal\tcnr-internal\n' "$device" > "$root/run/synostorage/volumetab"
chmod 0644 "$root/run/synostorage/volumetab"
if ! test -f "$root/etc/shadow"; then
    for file in passwd group group_desc nsswitch.conf synouser.conf synoinfo.conf; do
        install -m 0644 "$root/etc.defaults/$file" "$root/etc/$file"
    done
    install -m 0600 "$root/etc.defaults/shadow" "$root/etc/shadow"
    cp -a "$root/etc.defaults/pam.d" "$root/etc/"
    cp -a "$root/usr/syno/etc.defaults/user.data.conf" "$root/usr/syno/etc/"
fi
install -D -m 0644 "$root/usr/syno/etc.defaults/webapi/scope" "$root/usr/syno/etc/webapi/scope"
install -D -m 0644 "$root/usr/syno/etc.defaults/www/DSM.json" "$root/usr/syno/etc/www/DSM.json"
install -D -m 0644 "$root/etc.defaults/ssl/certs/ca-certificates.crt" "$root/etc/ssl/certs/ca-certificates.crt"
cp -L /etc/resolv.conf "$root/etc/resolv.conf"
ln -sfn /var/packages/CloudSync/target/app "$root/usr/syno/synoman/webman/3rdparty/CloudSync"
ln -sfn /var/packages/CloudSync/target/lib/SYNO.CloudSync.lib "$root/usr/syno/synoman/webapi/SYNO.CloudSync.lib"
mount -t tmpfs -o nosuid,nodev,noexec,mode=1777,size=16m tmpfs "$root/usr/syno/etc/private/session"
umask 022
export PATH=/usr/bin:/usr/sbin:/usr/syno/bin:/usr/syno/sbin
dsm() { env -i PATH="$PATH" chroot "$root" "$@"; }
trap 'rm -f "$state/ready"; dsm /var/packages/CloudSync/target/bin/cloud-sync-starter --stop >/dev/null 2>&1 || true' EXIT
dsm /usr/syno/bin/synobootseq --set-rootfs-ready
dsm /usr/syno/lib/systemd/scripts/syno-local-auth-rebuild.sh
dsm /usr/syno/bin/cgi-keygen
dsm /usr/syno/sbin/synoappconfigcache
dsm /usr/syno/sbin/synoplugind
for attempt in {1..100}; do
    if test -S "$root/run/synoplugind/server.sock"; then
        break
    fi
    sleep .1
done
test -S "$root/run/synoplugind/server.sock"
env -i PATH="$PATH" chroot --userspec=tokenmgr:tokenmgr "$root" /usr/syno/bin/synotokenmgr &
dsm /usr/syno/sbin/synocgid -D
dsm /usr/syno/bin/synotaskmgr &
dsm /usr/bin/redis-server /usr/syno/etc.defaults/synocached/synocached.default.conf \
    --supervised no --save '' --appendonly no &
env -i PATH="$PATH" SOCKET=/run/synoscgi.sock chroot "$root" \
    /usr/syno/sbin/synoscgi --mode=scgi --idle-child=1 --max-child=4 &
# The vendor's debug argument keeps the standalone socket worker from
# submitting its namespace-local PID to the host service manager.
dsm /usr/bin/synonode /usr/syno/sbin/synoscgi_socket.js debug >/dev/null 2>&1 &
for attempt in {1..100}; do
    if test -S "$root/run/synoscgi.sock" && test -S "$root/run/synoscgi_socket.sock" &&
        test -S "$root/run/synocached.sock" && test -S "$root/run/syno_background_task.sock"; then
        break
    fi
    sleep .1
done
for socket in synoscgi.sock synoscgi_socket.sock synocached.sock syno_background_task.sock; do
    test -S "$root/run/$socket"
done
dsm /usr/syno/bin/synobootseq --set-start-services
dsm /usr/syno/lib/systemd/scripts/before-dsm-ready.sh start
dsm /usr/syno/bin/synobootseq --set-boot-done
install -m 0644 "$application/nginx.conf" "$root/etc/nginx/cloudsync.conf"
install -m 0644 "$application/sso.html" "$root/run/cloudsync-sso.html"
install -m 0644 "$application/sso.js" "$root/run/cloudsync-sso.js"
dsm /usr/bin/nginx -p /var/lib/nginx -c /etc/nginx/cloudsync.conf -g 'daemon off;' &
python3 "$application/configure.py" "$root" "$state" "$share"
dsm /usr/syno/bin/synosetkeyvalue /var/packages/CloudSync/etc/setting.conf enable true
dsm /var/packages/CloudSync/target/bin/cloud-sync-starter --start
for attempt in {1..100}; do
    if test -S "$root/tmp/cloud-sync-socket"; then
        break
    fi
    sleep .1
done
test -S "$root/tmp/cloud-sync-socket"
dsm /var/packages/CloudSync/target/bin/cloud-sync-starter --status
curl -fsS --max-time 2 http://127.0.0.1:15132/healthz >/dev/null
rm -f "$application/fnos-sso.sock"
python3 "$application/sso.py" "$application/fnos-sso.sock" "$root/run/.cloudsync-sso-password" "$state/owner" &
for attempt in {1..50}; do
    if test -S "$application/fnos-sso.sock"; then
        break
    fi
    sleep .1
done
test -S "$application/fnos-sso.sock"
touch "$root/run/fnos-sso.sock"
mount --bind "$application/fnos-sso.sock" "$root/run/fnos-sso.sock"
test "$(curl -sS --max-time 2 --unix-socket "$application/fnos-sso.sock" -o /dev/null -w '%{http_code}' http://localhost/app/cloudsync-native/)" = 403
touch "$state/ready"
printf '%s\n' 'native_runtime_ready=yes'
/usr/bin/systemd-notify --ready
wait -n
exit 1

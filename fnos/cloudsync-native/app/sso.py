"""Convert a trusted fnOS gateway request into a short-lived Cloud Sync login."""

from http.client import HTTPConnection, HTTPException
from http.server import BaseHTTPRequestHandler
import grp
import ipaddress
import json
import os
from pathlib import Path
import pwd
import re
import secrets
import socket
import stat
from socketserver import ThreadingMixIn, UnixStreamServer
import struct
import sys
from threading import Lock
import time
from urllib.parse import urlencode, urlsplit

MANAGEMENT_PORT = 15132
APP_PATH = "/app/cloudsync-native"
TICKET_LENGTH = 43
TICKET_LIFETIME = 30
NGINX_UID = 1023


def owner_uid(owner_file):
    try:
        info = owner_file.lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o077:
            return None
        owner = pwd.getpwnam(owner_file.read_text(encoding="utf-8").strip())
        administrators = grp.getgrnam("Administrators")
    except (OSError, UnicodeError, KeyError):
        return None
    if administrators.gr_gid in os.getgrouplist(owner.pw_name, owner.pw_gid):
        return owner.pw_uid
    return None


def management_origin(host_header):
    try:
        target = urlsplit("//" + host_header)
        host = target.hostname
        if not host or target.username is not None or target.path or target.query or target.fragment:
            return None
        target.port  # Also validate an optional port supplied by the gateway.
        if "%" in host:
            return None
        if ":" in host:
            host = f"[{ipaddress.IPv6Address(host)}]"
        elif not re.fullmatch(r"[a-z0-9.-]{1,253}", host):
            return None
    except ValueError:
        return None
    return f"http://{host}:{MANAGEMENT_PORT}"


class GatewayServer(ThreadingMixIn, UnixStreamServer):
    daemon_threads = True

    def get_request(self):
        connection, address = super().get_request()
        connection.settimeout(15)
        return connection, address

    def handle_error(self, request, client_address):
        print("Cloud Sync gateway request failed.", file=sys.stderr)

    def service_actions(self):
        # Existing background tasks must stop if the owner loses admin access.
        if time.monotonic() >= self.next_owner_check:
            self.next_owner_check = time.monotonic() + 2
            if owner_uid(self.owner_file) != self.owner_uid:
                raise SystemExit("Cloud Sync owner is no longer a fnOS administrator")


class GatewayHandler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def peer_uid(self):
        credentials = self.connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
        return struct.unpack("3i", credentials)[1]

    def one_header(self, name):
        values = self.headers.get_all(name, [])
        return values[0] if len(values) == 1 else ""

    def reply(self, status, headers=()):
        self.send_response(status)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Referrer-Policy", "no-referrer")
        if status != 204:
            self.send_header("Content-Length", "0")
        for name, value in headers:
            self.send_header(name, value)
        self.end_headers()

    def do_GET(self):
        if self.path.partition("?")[0] not in (APP_PATH, APP_PATH + "/", "/"):
            return self.reply(404)
        uid = self.one_header("X-Trim-Userid")
        if (self.peer_uid() != 0 or uid != str(self.server.owner_uid)
                or self.one_header("X-Trim-Isadmin") != "true"
                or owner_uid(self.server.owner_file) != self.server.owner_uid):
            return self.reply(403)
        origin = management_origin(self.one_header("Host"))
        if not origin:
            return self.reply(400)
        now = time.monotonic()
        with self.server.lock:
            tickets = self.server.tickets
            for token, (deadline, _) in list(tickets.items()):
                if deadline <= now:
                    del tickets[token]
            if len(tickets) >= 64:
                return self.reply(503)
            token = secrets.token_urlsafe(32)
            tickets[token] = (now + TICKET_LIFETIME, origin)
        self.reply(303, [("Location", f"{origin}/fnos-sso#{token}")])

    def do_POST(self):
        if self.path != "/fnos-sso/consume" or self.peer_uid() != NGINX_UID:
            return self.reply(403)
        if self.one_header("Content-Length") != str(TICKET_LENGTH):
            return self.reply(400)
        if owner_uid(self.server.owner_file) != self.server.owner_uid:
            return self.reply(403)
        token = self.rfile.read(TICKET_LENGTH).decode("ascii", errors="replace")
        origin = self.one_header("Origin")
        try:
            remote_ip = str(ipaddress.ip_address(self.one_header("X-CloudSync-Client")))
        except ValueError:
            return self.reply(400)
        with self.server.lock:
            ticket = self.server.tickets.get(token)
            if not ticket or ticket[0] <= time.monotonic() or ticket[1] != origin:
                return self.reply(403)
            del self.server.tickets[token]
        try:
            cookies = self.native_login(origin, remote_ip)
        except (HTTPException, OSError, ValueError):
            return self.reply(502)
        if not cookies:
            return self.reply(502)
        self.reply(204, [("Set-Cookie", value) for value in cookies])

    def native_login(self, origin, remote_ip):
        fields = urlencode(dict(
            api="SYNO.API.Auth", method="login", version=6, account="cloudsync-admin",
            passwd=self.server.password, session="DSM", format="cookie", enable_syno_token="yes",
        ))
        connection = HTTPConnection("127.0.0.1", MANAGEMENT_PORT, timeout=12)
        try:
            connection.request("POST", "/webapi/entry.cgi", fields, {
                "Host": urlsplit(origin).netloc,
                "Content-Type": "application/x-www-form-urlencoded",
                "X-CloudSync-Client": remote_ip,
                "User-Agent": self.one_header("User-Agent"),
            })
            response = connection.getresponse()
            result = json.loads(response.read(65536))
            if response.status != 200 or not result.get("success"):
                return []
            cookies = [value for name, value in response.getheaders() if name.lower() == "set-cookie"]
            return cookies if any(value.startswith("id=") for value in cookies) else []
        finally:
            connection.close()


if __name__ == "__main__":
    socket_path, password_path, owner_file = map(Path, sys.argv[1:])
    uid = owner_uid(owner_file)
    if uid is None:
        raise SystemExit("Cloud Sync owner file must identify a current fnOS administrator")
    password = password_path.read_text()
    password_path.unlink()
    socket_path.unlink(missing_ok=True)
    # Start with a private socket and grant the chroot's nginx worker access.
    os.umask(0o077)
    with GatewayServer(str(socket_path), GatewayHandler) as server:
        server.owner_file = owner_file
        server.owner_uid = uid
        server.next_owner_check = 0
        server.password = password
        server.tickets = {}
        server.lock = Lock()
        os.chown(socket_path, 0, NGINX_UID)
        os.chmod(socket_path, 0o660)
        server.serve_forever()

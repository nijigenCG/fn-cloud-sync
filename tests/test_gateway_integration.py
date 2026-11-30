#!/usr/bin/env python3
"""Real UNIX-socket / mock-loopback tests for the separately built, non-root gateway test binary.

Run: python3 tests/test_gateway_integration.py ./build/test-gateway
The production binary has no test-mode option. No fnOS or vendor state is touched.
"""
import http.server
import os
from pathlib import Path
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.parse

BINARY = Path(os.environ.get("CLOUDSYNC_GATEWAY_TEST_BINARY", "build/test-gateway")).resolve()
if __name__ == "__main__" and len(sys.argv) > 1 and not sys.argv[1].startswith("-"):
    BINARY = Path(sys.argv.pop(1)).resolve()


class VendorHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        size = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(size)
        self.server.calls.append((self.path, dict(self.headers), urllib.parse.parse_qs(body.decode())))
        self.server.entered.set()
        if self.headers.get("User-Agent") == "gateway-delay":
            time.sleep(0.5)
        if self.server.block:
            self.server.release.wait(3)
        success = self.server.success and self.headers.get("User-Agent") != "gateway-force-failure"
        payload = b'{"success":true}' if success else b'{"success":false}'
        self.send_response(200)
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Content-Type", "application/json")
        self.send_header("Set-Cookie", "id=mock-native-session; HttpOnly; Path=/")
        self.end_headers()
        try:
            self.wfile.write(payload)
        except (BrokenPipeError, ConnectionResetError):
            pass


class Response:
    def __init__(self, data):
        lines = data.decode("iso-8859-1").split("\r\n")
        self.status = int(lines[0].split()[1])
        self.headers = []
        for line in lines[1:]:
            if not line:
                break
            key, value = line.split(":", 1)
            self.headers.append((key.lower(), value.strip()))

    def header(self, name):
        return next((value for key, value in self.headers if key == name.lower()), None)


def unix_listener_available():
    try:
        with socket.socket(socket.AF_UNIX):
            return True
    except PermissionError:
        return False


@unittest.skipIf(os.geteuid() == 0, "the explicit gateway test sandbox requires a non-root account")
@unittest.skipUnless(unix_listener_available(), "execution environment rejects AF_UNIX listener creation; socketpair worker tests run separately")
class GatewayIntegration(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="cs-gw-")
        self.directory = Path(self.temporary.name)
        self.owner = self.directory / "owner"
        self.password = self.directory / "password"
        self.socket = self.directory / "gateway.sock"
        self.write_private(self.owner, f"{os.geteuid()}\n")
        self.write_private(self.password, "only-a-test-secret")
        self.vendor = http.server.ThreadingHTTPServer(("127.0.0.1", 0), VendorHandler)
        self.vendor.daemon_threads = True
        self.vendor.calls = []
        self.vendor.success = True
        self.vendor.block = False
        self.vendor.entered = threading.Event()
        self.vendor.release = threading.Event()
        self.vendor_thread = threading.Thread(target=lambda: self.vendor.serve_forever(poll_interval=0.02), daemon=True)
        self.vendor_thread.start()
        self.process = self.start_process()
        deadline = time.monotonic() + 3
        while not self.socket.exists():
            if self.process.poll() is not None:
                self.fail("gateway failed to start: " + self.process.stderr.read().decode())
            if time.monotonic() > deadline:
                self.fail("gateway socket readiness deadline exceeded")
            time.sleep(0.01)

    @staticmethod
    def write_private(path, text):
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as stream:
            stream.write(text)
        os.chmod(path, 0o600)

    def start_process(self, password=None, owner=None, extra=None):
        return subprocess.Popen([str(BINARY), "gateway", str(self.socket), str(password or self.password),
                                 str(owner or self.owner), "--test-sandbox", str(self.vendor.server_port), *(extra or [])],
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    def tearDown(self):
        if self.process.poll() is None:
            self.process.terminate()
        self.vendor.release.set()
        try:
            self.process.communicate(timeout=4)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.communicate()
        self.vendor.shutdown()
        self.vendor.server_close()
        self.vendor_thread.join(timeout=2)
        self.temporary.cleanup()

    def connect(self):
        connection = socket.socket(socket.AF_UNIX)
        connection.settimeout(3)
        connection.connect(str(self.socket))
        return connection

    @staticmethod
    def read_response(connection):
        result = b""
        while True:
            try:
                block = connection.recv(4096)
            except ConnectionResetError:
                break
            if not block:
                break
            result += block
            if len(result) > 65536:
                raise AssertionError("gateway response exceeded bound")
        return Response(result)

    def request(self, method="GET", path="/app/cloudsync-native/", headers=None, body=b""):
        supplied = [("Host", "NAS.Example:5666"), *(headers or [])]
        raw = f"{method} {path} HTTP/1.1\r\n" + "".join(f"{key}: {value}\r\n" for key, value in supplied) + "\r\n"
        with self.connect() as connection:
            connection.sendall(raw.encode() + body)
            return self.read_response(connection)

    def launch(self, extra=None):
        return self.request(headers=[("X-Trim-Userid", str(os.geteuid())), ("X-Trim-Isadmin", "true"), *(extra or [])])

    def token(self):
        response = self.launch()
        self.assertEqual(response.status, 303)
        location = response.header("Location")
        self.assertTrue(location.startswith("http://nas.example:15132/fnos-sso#"))
        return location.split("#")[1]

    def consume(self, token, origin="http://nas.example:15132", extra=None, ip="192.0.2.20"):
        return self.request("POST", "/fnos-sso/consume", [
            ("Content-Length", str(len(token))), ("Origin", origin), ("X-CloudSync-Client", ip),
            ("User-Agent", "gateway-integration-test"), *(extra or [])], token.encode())

    def test_cookie_login_and_single_use(self):
        self.assertFalse(self.password.exists(), "temporary password must be consumed")
        self.assertEqual(stat.S_IMODE(self.socket.stat().st_mode), 0o660)
        token = self.token()
        response = self.consume(token)
        self.assertEqual(response.status, 204)
        self.assertTrue(response.header("Set-Cookie").startswith("id="))
        self.assertEqual(response.header("Cache-Control"), "no-store")
        self.assertEqual(self.consume(token).status, 403)
        self.assertEqual(len(self.vendor.calls), 1)
        path, headers, fields = self.vendor.calls[0]
        self.assertEqual(path, "/webapi/entry.cgi")
        self.assertEqual(fields["api"], ["SYNO.API.Auth"])
        self.assertEqual(fields["account"], ["cloudsync-admin"])
        self.assertEqual(fields["session"], ["DSM"])
        self.assertEqual(headers["X-CloudSync-Client"], "192.0.2.20")
        self.assertEqual(headers["Host"], "nas.example:15132")

    def test_origin_binding_and_ip_validation(self):
        token = self.token()
        self.assertEqual(self.consume(token, origin="http://attacker.invalid:15132").status, 403)
        self.assertEqual(self.consume(token, ip="127.0.0.1:123").status, 400)
        self.assertEqual(len(self.vendor.calls), 0)
        self.assertEqual(self.consume(token).status, 204)

    def test_real_ticket_expiry(self):
        token = self.token()
        time.sleep(30.1)
        self.assertEqual(self.consume(token).status, 403)
        self.assertEqual(len(self.vendor.calls), 0)
        self.assertEqual(self.consume(self.token()).status, 204)

    def test_duplicate_and_untrusted_headers(self):
        self.assertEqual(self.request().status, 403)
        self.assertEqual(self.request(headers=[("X-Trim-Userid", "999999"), ("X-Trim-Isadmin", "true")]).status, 403)
        self.assertEqual(self.request(headers=[("X-Trim-Userid", str(os.geteuid())), ("X-Trim-Isadmin", "false")]).status, 403)
        self.assertEqual(self.launch([("x-trim-userid", str(os.geteuid()))]).status, 400)
        self.assertEqual(self.launch([("Host", "another.example")]).status, 400)
        token = self.token()
        self.assertEqual(self.consume(token, extra=[("Origin", "http://nas.example:15132")]).status, 400)
        self.assertEqual(self.consume(token, extra=[("Content-Length", "43")]).status, 400)
        self.assertEqual(self.consume(token, extra=[("Transfer-Encoding", "chunked")]).status, 400)
        self.assertEqual(self.consume(token).status, 204)

    def test_ticket_capacity_is_bounded_and_recovers(self):
        tokens = [self.token() for _ in range(64)]
        self.assertEqual(self.launch().status, 503)
        self.assertEqual(self.consume(tokens[0]).status, 204)
        self.assertEqual(self.launch().status, 303)

    def test_slow_clients_have_fixed_capacity_and_deadline(self):
        slow = []
        try:
            for _ in range(16):
                connection = self.connect()
                connection.sendall(b"GET / HTTP/1.1\r\nHost: ")
                slow.append(connection)
            time.sleep(0.08)
            with self.connect() as overflow:
                self.assertEqual(self.read_response(overflow).status, 503)
            status = Path(f"/proc/{self.process.pid}/status").read_text()
            threads = int(next(line.split()[1] for line in status.splitlines() if line.startswith("Threads:")))
            self.assertEqual(threads, 5, "one main thread and four fixed request workers")
            descriptors = list(Path(f"/proc/{self.process.pid}/fd").iterdir())
            self.assertLessEqual(len(descriptors), 24)
            for connection in slow:
                self.assertEqual(self.read_response(connection).status, 408)
            self.assertEqual(self.launch().status, 303)
        finally:
            for connection in slow:
                connection.close()

    def test_owner_revocation_interrupts_inflight_vendor_login(self):
        self.vendor.block = True
        token = self.token()
        outcome = []
        def do_consume():
            try:
                outcome.append(self.consume(token).status)
            except (OSError, IndexError, ValueError):
                outcome.append("closed")
        request = threading.Thread(target=do_consume)
        request.start()
        self.assertTrue(self.vendor.entered.wait(2))
        started = time.monotonic()
        self.write_private(self.owner, "revoked\n")
        self.process.wait(timeout=2)
        self.assertNotEqual(self.process.returncode, 0)
        self.assertLess(time.monotonic() - started, 1.0)
        self.assertFalse(self.socket.exists())
        request.join(timeout=2)
        self.assertFalse(request.is_alive())
        self.assertNotIn(204, outcome)

    def test_rejected_vendor_login_does_not_reuse_ticket(self):
        self.vendor.success = False
        token = self.token()
        self.assertEqual(self.consume(token).status, 502)
        self.assertEqual(self.consume(token).status, 403)

    def test_second_process_keeps_first_socket_and_password(self):
        second_password = self.directory / "second-password"
        self.write_private(second_password, "another-test-secret")
        other = self.start_process(password=second_password)
        stdout, stderr = other.communicate(timeout=2)
        self.assertNotEqual(other.returncode, 0)
        self.assertTrue(second_password.exists())
        self.assertEqual(self.launch().status, 303)
        self.assertNotIn(b"another-test-secret", stdout + stderr)

    def test_private_password_rejects_symlink_and_public_mode(self):
        self.process.terminate()
        self.process.communicate(timeout=3)
        real = self.directory / "real-password"
        self.write_private(real, "never-print-test-secret")
        self.password.symlink_to(real)
        invalid = self.start_process()
        output = b"".join(invalid.communicate(timeout=2))
        self.assertNotEqual(invalid.returncode, 0)
        self.assertTrue(real.exists())
        self.assertNotIn(b"never-print-test-secret", output)
        self.password.unlink()
        self.write_private(self.password, "never-print-test-secret")
        os.chmod(self.password, 0o644)
        invalid = self.start_process()
        output = b"".join(invalid.communicate(timeout=2))
        self.assertNotEqual(invalid.returncode, 0)
        self.assertTrue(self.password.exists())
        self.assertNotIn(b"never-print-test-secret", output)


@unittest.skipIf(os.geteuid() == 0, "the explicit gateway test sandbox requires a non-root account")
class GatewayWorkerIntegration(unittest.TestCase):
    def test_real_workers_socketpair_and_loopback(self):
        with tempfile.TemporaryDirectory(prefix="cs-workers-") as temporary:
            owner = Path(temporary) / "owner"
            GatewayIntegration.write_private(owner, f"{os.geteuid()}\n")
            vendor = http.server.ThreadingHTTPServer(("127.0.0.1", 0), VendorHandler)
            vendor.daemon_threads = True
            vendor.calls = []
            vendor.success = True
            vendor.block = False
            vendor.entered = threading.Event()
            vendor.release = threading.Event()
            thread = threading.Thread(target=lambda: vendor.serve_forever(poll_interval=0.02), daemon=True)
            thread.start()
            try:
                completed = subprocess.run([str(BINARY), "worker-tests", str(vendor.server_port), str(owner)],
                                           capture_output=True, text=True, timeout=45)
                self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
                self.assertIn("gateway worker integration checks:", completed.stdout)
                print(completed.stdout.strip())
                self.assertGreaterEqual(len(vendor.calls), 4)
                for path, headers, fields in vendor.calls:
                    self.assertEqual(path, "/webapi/entry.cgi")
                    self.assertEqual(fields["api"], ["SYNO.API.Auth"])
                    self.assertEqual(fields["account"], ["cloudsync-admin"])
                    self.assertEqual(fields["session"], ["DSM"])
                    self.assertEqual(headers["X-CloudSync-Client"], "192.0.2.20")
                    self.assertEqual(headers["Host"], "nas.example:15132")
            finally:
                vendor.release.set()
                vendor.shutdown()
                vendor.server_close()
                thread.join(timeout=2)


if __name__ == "__main__":
    unittest.main(verbosity=2)

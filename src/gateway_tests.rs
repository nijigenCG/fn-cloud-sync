//! Tests translated from tests/test_gateway.cpp, with byte-preserving HTTP cases.
//! All owner-policy substitutions are compiled only into the Rust test harness.

use super::*;
use crate::common::write_atomic;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::sync::Barrier;

fn rejects(input: &[u8], code: i32) {
    assert_eq!(parse_headers(input).unwrap_err(), HttpError(code));
}

#[test]
fn original_origin_and_ip_cases() {
    for (host, origin) in [
        ("NAS.Example:5666", "http://nas.example:15132"),
        ("[2001:db8::1]:5666", "http://[2001:db8::1]:15132"),
        ("192.0.2.10", "http://192.0.2.10:15132"),
    ] {
        assert_eq!(management_origin(host.as_bytes()).as_deref(), Some(origin));
    }
    for host in [
        "bad@host",
        "a/b",
        "a?b",
        "a#b",
        "a:999999",
        "a:",
        "a\\b",
        "a b",
        "",
        "[::1]evil",
        "[::1%eth0]",
        "::1",
        "a\r\nb",
    ] {
        assert!(management_origin(host.as_bytes()).is_none(), "{host:?}");
    }
    for ip in [
        "2001:db8::1",
        "127.0.0.1",
        "::ffff:192.0.2.1",
        "::192.0.2.1",
    ] {
        assert_eq!(canonical_ip(ip.as_bytes()).as_deref(), Some(ip));
    }
    for ip in ["127.0.0.1:123", "fe80::1%eth0", "localhost", "127.000.0.1"] {
        assert!(canonical_ip(ip.as_bytes()).is_none());
    }
    assert!(!valid_port("65536"));
    assert!(valid_port("0")); // Source permits zero in Host, not the sandbox switch.
}

#[test]
fn original_request_headers_and_peer_policy() {
    let mut good = parse_headers(b"GET /app/cloudsync-native/?x=1 HTTP/1.1\r\nHost: NAS\r\nX-Trim-Userid: 1000\r\nX-Trim-Isadmin: true\r\n\r\n").unwrap();
    assert_eq!(good.target, "/app/cloudsync-native/?x=1");
    assert!(trusted_gateway(0, 0, 1000, &good));
    assert!(!trusted_gateway(1001, 0, 1000, &good));
    assert!(!trusted_gateway(0, 0, 1001, &good));
    good.headers
        .push(("x-trim-isadmin".into(), b"true".to_vec()));
    assert!(!trusted_gateway(0, 0, 1000, &good));
    for input in [
        "GET / HTTP/1.1\r\nHost: nas\r\nhOSt: other\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: nas\r\nX-Trim-Userid: 1000\r\nx-trim-userid: 1000\r\n\r\n",
        "POST / HTTP/1.1\r\nHost: nas\r\nContent-Length: 43\r\nContent-Length: 43\r\n\r\n",
        "POST / HTTP/1.1\r\nHost: nas\r\nOrigin: http://nas:15132\r\norigin: http://nas:15132\r\n\r\n",
        "POST / HTTP/1.1\r\nHost: nas\r\nTransfer-Encoding: chunked\r\n\r\n",
        "GET / HTTP/1.1\r\nHost : nas\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: nas\r\n folded-header\r\n\r\n",
        "GET http://nas/ HTTP/1.1\r\nHost: nas\r\n\r\n",
        "GET / HTTP/1.1\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: nas\r\nControl: a\nb\r\n\r\n",
    ] { rejects(input.as_bytes(), 400); }
    let mut many = "GET / HTTP/1.1\r\nHost: nas\r\n".to_owned();
    for i in 0..50 {
        many.push_str(&format!("X-{i}: a\r\n"));
    }
    many.push_str("\r\n");
    rejects(many.as_bytes(), 431);
    let raw =
        parse_headers(b"GET / HTTP/1.1\r\nHost: nas\r\nUser-Agent: raw-\xff\r\n\r\n").unwrap();
    assert_eq!(raw.one("user-agent"), Some(b"raw-\xff".as_slice()));
}

#[test]
fn original_ticket_lifetime_origin_and_capacity() {
    let tickets = TicketStore::default();
    let now = Instant::now();
    let origin = b"http://nas:15132";
    let token = tickets.issue(origin, now).unwrap().unwrap();
    assert_eq!(token.len(), 43);
    assert!(!tickets.take(&token, b"http://attacker:15132", now));
    assert!(tickets.take(&token, origin, now));
    assert!(!tickets.take(&token, origin, now));
    let expired = tickets.issue(origin, now).unwrap().unwrap();
    assert!(!tickets.take(&expired, origin, now + Duration::from_secs(30)));
    assert!(tickets
        .issue(origin, now + Duration::from_secs(31))
        .unwrap()
        .is_some());
    let capacity = TicketStore::default();
    for _ in 0..64 {
        assert!(capacity.issue(origin, now).unwrap().is_some());
    }
    assert!(capacity.issue(origin, now).unwrap().is_none());
    assert!(capacity
        .issue(origin, now + Duration::from_secs(30))
        .unwrap()
        .is_some());
}

#[test]
fn original_concurrent_ticket_consumption_is_exactly_once() {
    let tickets = Arc::new(TicketStore::default());
    let now = Instant::now();
    let token = tickets.issue(b"http://nas:15132", now).unwrap().unwrap();
    let gate = Arc::new(Barrier::new(16));
    let workers: Vec<_> = (0..16)
        .map(|_| {
            let tickets = Arc::clone(&tickets);
            let token = token.clone();
            let gate = Arc::clone(&gate);
            thread::spawn(move || {
                gate.wait();
                tickets.take(&token, b"http://nas:15132", now)
            })
        })
        .collect();
    assert_eq!(
        workers
            .into_iter()
            .map(|w| usize::from(w.join().unwrap()))
            .sum::<usize>(),
        1
    );
}

fn parse_wire(raw: &[u8]) -> std::result::Result<Request, HttpError> {
    let (mut client, server) = UnixStream::pair().unwrap();
    server.set_nonblocking(true).unwrap();
    client.write_all(raw).unwrap();
    client.shutdown(std::net::Shutdown::Write).unwrap();
    read_request(server.as_raw_fd(), Instant::now() + Duration::from_secs(1))
}

#[test]
fn original_body_length_and_pipelining_boundaries() {
    assert_eq!(
        parse_wire(b"POST /fnos-sso/consume HTTP/1.1\r\nHost: nas\r\nContent-Length: 44\r\n\r\n")
            .unwrap_err(),
        HttpError(413)
    );
    for raw in [
        b"GET / HTTP/1.1\r\nHost: nas\r\nContent-Length: 1\r\n\r\na".as_slice(),
        b"POST / HTTP/1.1\r\nHost: nas\r\nContent-Length: 043\r\n\r\n",
        b"POST / HTTP/1.1\r\nHost: nas\r\nContent-Length: +1\r\n\r\na",
        b"POST / HTTP/1.1\r\nHost: nas\r\nContent-Length: 2\r\n\r\na",
        b"GET / HTTP/1.1\r\nHost: nas\r\n\r\nGET / HTTP/1.1\r\nHost: nas\r\n\r\n",
    ] {
        assert_eq!(parse_wire(raw).unwrap_err(), HttpError(400));
    }
    let request = parse_wire(b"GET / HTTP/1.0\r\nHost: nas\r\nContent-Length: 00\r\n\r\n").unwrap();
    assert!(request.body.is_empty());
}

#[test]
fn private_file_matches_source_inode_and_mode_policy() {
    let temp = tempfile::tempdir().unwrap();
    let uid = unsafe { libc::geteuid() };
    let secret = temp.path().join("private-secret");
    let link = temp.path().join("private-link");
    write_atomic(&secret, "test-private-password", 0o600).unwrap();
    symlink(&secret, &link).unwrap();
    assert!(private_file(&link, uid, true).is_err());
    assert!(secret.exists());
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(private_file(&secret, uid, true).is_err());
    assert!(secret.exists());
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
    let hardlink = temp.path().join("private-hardlink");
    std::fs::hard_link(&secret, &hardlink).unwrap();
    assert!(private_file(&secret, uid, true).is_err());
    std::fs::remove_file(hardlink).unwrap();
    assert_eq!(
        private_file(&secret, uid, true).unwrap(),
        b"test-private-password"
    );
    assert!(!secret.exists());
}

#[derive(Default)]
struct VendorControl {
    calls: Vec<Vec<u8>>,
    block: bool,
    entered: bool,
    release: bool,
}

struct Vendor {
    port: u16,
    stop: Arc<AtomicBool>,
    control: Arc<(Mutex<VendorControl>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Vendor {
    fn new() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let control = Arc::new((Mutex::new(VendorControl::default()), Condvar::new()));
        let worker_stop = Arc::clone(&stop);
        let worker_control = Arc::clone(&control);
        let thread = thread::spawn(move || {
            while !worker_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let mut bytes = Vec::new();
                        let mut chunk = [0_u8; 2048];
                        loop {
                            let n = stream.read(&mut chunk).unwrap();
                            assert_ne!(n, 0);
                            bytes.extend_from_slice(&chunk[..n]);
                            if let Some(end) = find_bytes(&bytes, b"\r\n\r\n") {
                                let headers = String::from_utf8_lossy(&bytes[..end]);
                                let length: usize = headers
                                    .lines()
                                    .find_map(|line| {
                                        line.to_ascii_lowercase()
                                            .strip_prefix("content-length:")
                                            .map(|s| s.trim().parse().unwrap())
                                    })
                                    .unwrap();
                                if bytes.len() >= end + 4 + length {
                                    break;
                                }
                            }
                        }
                        {
                            let (mutex, ready) = &*worker_control;
                            let mut control = lock(mutex);
                            control.calls.push(bytes.clone());
                            control.entered = true;
                            ready.notify_all();
                            while control.block && !control.release {
                                control = ready.wait(control).unwrap();
                            }
                        }
                        let failed = find_bytes(&bytes, b"gateway-force-failure").is_some();
                        let no_cookie = find_bytes(&bytes, b"gateway-missing-cookie").is_some();
                        let raw_cookie = find_bytes(&bytes, b"raw-\xff").is_some();
                        let body = if failed {
                            b"{\"success\":false}".as_slice()
                        } else {
                            b"{\"success\":true}".as_slice()
                        };
                        let mut reply =
                            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n", body.len())
                                .into_bytes();
                        if !no_cookie {
                            reply.extend_from_slice(
                                b"Set-Cookie: id=mock-native-session; HttpOnly; Path=/\r\n",
                            );
                            if raw_cookie {
                                reply.extend_from_slice(b"Set-Cookie: opaque=\xfe; Path=/\r\n");
                            }
                        }
                        reply.extend_from_slice(b"\r\n");
                        reply.extend_from_slice(body);
                        let _ = stream.write_all(&reply);
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(error) => panic!("vendor accept: {error}"),
                }
            }
        });
        Self {
            port,
            stop,
            control,
            thread: Some(thread),
        }
    }
}

impl Drop for Vendor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let (mutex, ready) = &*self.control;
        lock(mutex).release = true;
        ready.notify_all();
        if let Some(worker) = self.thread.take() {
            worker.join().unwrap();
        }
    }
}

struct Fixture {
    gateway: Gateway,
    owner: PathBuf,
    _directory: tempfile::TempDir,
    uid: u32,
}

impl Fixture {
    fn new(port: u16) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let owner = directory.path().join("owner");
        write_atomic(&owner, &format!("{uid}\n"), 0o600).unwrap();
        let policy = Policy {
            sandbox: true,
            gateway_peer: uid,
            nginx_peer: uid,
            upstream_port: port,
            request_timeout: Duration::from_millis(800),
            ..Policy::default()
        };
        let gateway =
            Gateway::new(policy, owner.clone(), uid, b"only-a-test-secret".to_vec()).unwrap();
        Self {
            gateway,
            owner,
            _directory: directory,
            uid,
        }
    }

    fn launch(&self, extra: &str, peer: u32) -> Vec<u8> {
        exchange(&self.gateway, format!("GET /app/cloudsync-native/ HTTP/1.1\r\nHost: NAS.Example:5666\r\nX-Trim-Userid: {}\r\nX-Trim-Isadmin: true\r\n{extra}\r\n", self.uid).as_bytes(), peer)
    }

    fn token(&self) -> String {
        let response = self.launch("", self.uid);
        assert_eq!(status(&response), 303);
        let marker = b"Location: http://nas.example:15132/fnos-sso#";
        let start = find_bytes(&response, marker).unwrap() + marker.len();
        String::from_utf8(response[start..start + 43].to_vec()).unwrap()
    }
}

fn exchange(gateway: &Gateway, raw: &[u8], peer: u32) -> Vec<u8> {
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    server.set_nonblocking(true).unwrap();
    let descriptor: OwnedFd = server.into();
    assert!(gateway.enqueue(descriptor, peer).is_ok());
    client.write_all(raw).unwrap();
    receive_all(client)
}

fn receive_all(mut client: UnixStream) -> Vec<u8> {
    let mut result = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match client.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => result.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => break,
            Err(error) => panic!("test response failed: {error}"),
        }
        assert!(result.len() <= 65536);
    }
    result
}

fn status(response: &[u8]) -> i32 {
    assert!(response.starts_with(b"HTTP/1.1 "));
    std::str::from_utf8(&response[9..12])
        .unwrap()
        .parse()
        .unwrap()
}

fn consume(gateway: &Gateway, peer: u32, token: &str, origin: &str, agent: &[u8]) -> Vec<u8> {
    let mut raw = format!("POST /fnos-sso/consume HTTP/1.1\r\nHost: nas.example:15132\r\nContent-Length: {}\r\nOrigin: {origin}\r\nX-CloudSync-Client: 192.0.2.20\r\nUser-Agent: ", token.len()).into_bytes();
    raw.extend_from_slice(agent);
    raw.extend_from_slice(b"\r\n\r\n");
    raw.extend_from_slice(token.as_bytes());
    exchange(gateway, &raw, peer)
}

#[test]
fn original_workers_keep_peer_origin_and_upstream_cookie_contract() {
    let vendor = Vendor::new();
    let fixture = Fixture::new(vendor.port);
    let uid = fixture.uid;
    let gateway = &fixture.gateway;
    let origin = "http://nas.example:15132";
    assert_eq!(
        status(&exchange(
            gateway,
            b"GET / HTTP/1.1\r\nHost: nas.example\r\n\r\n",
            uid
        )),
        403
    );
    assert_eq!(status(&fixture.launch("", uid + 1)), 403);
    assert_eq!(
        status(&fixture.launch(&format!("x-trim-userid: {uid}\r\n"), uid)),
        400
    );
    assert_eq!(
        status(&fixture.launch("Host: second.example\r\n", uid)),
        400
    );
    let token = fixture.token();
    assert_eq!(
        status(&consume(
            gateway,
            uid,
            &token,
            "http://wrong-origin:15132",
            b"gateway-test"
        )),
        403
    );
    assert_eq!(
        status(&consume(gateway, uid + 1, &token, origin, b"gateway-test")),
        403
    );
    let response = consume(gateway, uid, &token, origin, b"raw-\xff");
    assert_eq!(status(&response), 204);
    assert!(find_bytes(&response, b"Set-Cookie: id=mock-native-session").is_some());
    assert!(find_bytes(&response, b"Set-Cookie: opaque=\xfe; Path=/").is_some());
    assert!(find_bytes(&response, b"Cache-Control: no-store").is_some());
    assert_eq!(
        status(&consume(gateway, uid, &token, origin, b"gateway-test")),
        403
    );
    let calls = &lock(&vendor.control.0).calls;
    assert_eq!(calls.len(), 1);
    assert!(calls[0].starts_with(b"POST /webapi/entry.cgi HTTP/1.1\r\n"));
    assert!(find_bytes(&calls[0], b"User-Agent: raw-\xff\r\n").is_some());
    assert!(find_bytes(&calls[0], b"Host: nas.example:15132\r\n").is_some());
    assert!(find_bytes(&calls[0], b"X-CloudSync-Client: 192.0.2.20\r\n").is_some());
    assert!(calls[0].ends_with(b"api=SYNO.API.Auth&method=login&version=6&account=cloudsync-admin&passwd=only-a-test-secret&session=DSM&format=cookie&enable_syno_token=yes"));
}

#[test]
fn original_failed_login_and_missing_cookie_burn_the_ticket() {
    let vendor = Vendor::new();
    let fixture = Fixture::new(vendor.port);
    for agent in [
        b"gateway-force-failure".as_slice(),
        b"gateway-missing-cookie",
    ] {
        let token = fixture.token();
        assert_eq!(
            status(&consume(
                &fixture.gateway,
                fixture.uid,
                &token,
                "http://nas.example:15132",
                agent
            )),
            502
        );
        assert_eq!(
            status(&consume(
                &fixture.gateway,
                fixture.uid,
                &token,
                "http://nas.example:15132",
                b"gateway-test"
            )),
            403
        );
    }
    assert_eq!(lock(&vendor.control.0).calls.len(), 2);
}

#[test]
fn original_worker_connection_capacity_and_deadlines() {
    let fixture = Fixture::new(1);
    assert_eq!(fixture.gateway.workers.len(), 4);
    let mut clients = Vec::new();
    for _ in 0..16 {
        let (mut client, server) = UnixStream::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        assert!(fixture.gateway.enqueue(server.into(), fixture.uid).is_ok());
        client.write_all(b"GET / HTTP/1.1\r\nHost: ").unwrap();
        clients.push(client);
    }
    let (_overflow_client, server) = UnixStream::pair().unwrap();
    assert!(fixture.gateway.enqueue(server.into(), fixture.uid).is_err());
    for client in clients {
        assert_eq!(status(&receive_all(client)), 408);
    }
    assert_eq!(status(&fixture.launch("", fixture.uid)), 303);
}

#[test]
fn original_owner_revocation_rechecks_after_vendor_login() {
    let vendor = Vendor::new();
    lock(&vendor.control.0).block = true;
    let fixture = Fixture::new(vendor.port);
    let token = fixture.token();
    thread::scope(|scope| {
        let inflight = scope.spawn(|| {
            consume(
                &fixture.gateway,
                fixture.uid,
                &token,
                "http://nas.example:15132",
                b"gateway-delay",
            )
        });
        let (mutex, ready) = &*vendor.control;
        let mut control = lock(mutex);
        while !control.entered {
            let (updated, timeout) = ready.wait_timeout(control, Duration::from_secs(2)).unwrap();
            assert!(!timeout.timed_out(), "vendor was not called");
            control = updated;
        }
        write_atomic(&fixture.owner, "revoked\n", 0o600).unwrap();
        assert!(!fixture.gateway.owner_valid());
        control.release = true;
        drop(control);
        ready.notify_all();
        assert_eq!(status(&inflight.join().unwrap()), 403);
    });
}

#[test]
fn original_ticket_worker_capacity_recovers_after_consumption() {
    let vendor = Vendor::new();
    let fixture = Fixture::new(vendor.port);
    let tickets: Vec<_> = (0..64).map(|_| fixture.token()).collect();
    assert_eq!(status(&fixture.launch("", fixture.uid)), 503);
    assert_eq!(
        status(&consume(
            &fixture.gateway,
            fixture.uid,
            &tickets[0],
            "http://nas.example:15132",
            b"gateway-test"
        )),
        204
    );
    assert_eq!(status(&fixture.launch("", fixture.uid)), 303);
}

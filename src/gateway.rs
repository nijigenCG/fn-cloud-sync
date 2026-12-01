//! Rust translation of the v0.2.1 native gateway.
//!
//! The vendor authentication endpoint, ticket protocol and socket policy are kept
//! deliberately unchanged. This module does not implement cloud-provider login.

use crate::common::{lower_ascii, owner_uid, parse_json, random_token};
use anyhow::{bail, ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::{CStr, CString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const HEADER_LIMIT: usize = 8192;
const HEADER_COUNT: usize = 48;
const TICKET_LENGTH: usize = 43;
const TICKET_LIMIT: usize = 64;
const WORKER_COUNT: usize = 4;
const CONNECTION_LIMIT: usize = 16;
const MANAGEMENT_PORT: u16 = 15132;
const NGINX_UID: u32 = 1023;
const APP_PATH: &str = "/app/cloudsync-native";
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

// std::string in the source carries octets. Keeping header values as octets also
// preserves legal HTTP obs-text instead of silently replacing invalid UTF-8.
type Headers = Vec<(String, Vec<u8>)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HttpError(i32);

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("gateway request failed")
    }
}

impl std::error::Error for HttpError {}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn retryable_error() -> bool {
    let value = errno();
    value == libc::EAGAIN || value == libc::EWOULDBLOCK || value == libc::EINTR
}

fn own_fd(fd: RawFd, message: &'static str) -> Result<OwnedFd> {
    ensure!(fd >= 0, "{message}");
    // SAFETY: a successful syscall returned a new descriptor whose ownership is
    // transferred exactly once to this OwnedFd.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn path_cstring(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_bytes()).context("path contains a NUL byte")
}

fn fd_stat(fd: RawFd) -> Result<libc::stat> {
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: info points to sufficient writable storage; fstat initializes it.
    ensure!(
        unsafe { libc::fstat(fd, info.as_mut_ptr()) } == 0,
        "cannot inspect file"
    );
    Ok(unsafe { info.assume_init() })
}

fn wait_io(fd: RawFd, events: i16, deadline: Instant) -> std::result::Result<bool, HttpError> {
    loop {
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        if remaining == 0 {
            return Ok(false);
        }
        let mut item = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        // SAFETY: item is a live pollfd; poll reads/writes exactly one entry.
        let result = unsafe { libc::poll(&mut item, 1, (remaining + 1).min(15000) as i32) };
        if result > 0 {
            return Ok(item.revents & (events | libc::POLLERR | libc::POLLHUP) != 0);
        }
        if result == 0 {
            return Ok(false);
        }
        if errno() != libc::EINTR {
            return Err(HttpError(400));
        }
    }
}

fn find_bytes(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    bytes.windows(needle.len()).position(|part| part == needle)
}

fn trim_ows(mut value: &[u8]) -> &[u8] {
    while value.first().is_some_and(|b| matches!(b, b' ' | b'\t')) {
        value = &value[1..];
    }
    while value.last().is_some_and(|b| matches!(b, b' ' | b'\t')) {
        value = &value[..value.len() - 1];
    }
    value
}

fn header_name_char(value: u8) -> bool {
    value.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&value)
}

#[derive(Debug)]
struct Request {
    method: String,
    target: String,
    headers: Headers,
    body: Vec<u8>,
}

impl Request {
    fn one(&self, name: &str) -> Option<&[u8]> {
        let mut result = None;
        for (key, value) in &self.headers {
            if key != name {
                continue;
            }
            if result.is_some() {
                return None;
            }
            result = Some(value.as_slice());
        }
        result
    }
}

fn parse_headers(block: &[u8]) -> std::result::Result<Request, HttpError> {
    if block.len() > HEADER_LIMIT {
        return Err(HttpError(431));
    }
    let first_end = find_bytes(block, b"\r\n").ok_or(HttpError(400))?;
    if first_end > 2048 {
        return Err(HttpError(400));
    }
    let first = &block[..first_end];
    let a = first
        .iter()
        .position(|b| *b == b' ')
        .ok_or(HttpError(400))?;
    let b = first[a + 1..]
        .iter()
        .position(|b| *b == b' ')
        .map(|p| a + 1 + p)
        .ok_or(HttpError(400))?;
    if first[b + 1..].contains(&b' ') || first.iter().any(|c| *c < 0x20 || *c >= 0x7f) {
        return Err(HttpError(400));
    }
    let version = &first[b + 1..];
    let target = &first[a + 1..b];
    if (version != b"HTTP/1.1" && version != b"HTTP/1.0") || target.first() != Some(&b'/') {
        return Err(HttpError(400));
    }
    let mut result = Request {
        method: String::from_utf8(first[..a].to_vec()).map_err(|_| HttpError(400))?,
        target: String::from_utf8(target.to_vec()).map_err(|_| HttpError(400))?,
        headers: Vec::new(),
        body: Vec::new(),
    };
    let mut seen = BTreeSet::new();
    let mut cursor = first_end + 2;
    while cursor < block.len() {
        let end = find_bytes(&block[cursor..], b"\r\n")
            .map(|p| p + cursor)
            .ok_or(HttpError(400))?;
        if end == cursor {
            if end + 2 != block.len() {
                return Err(HttpError(400));
            }
            break;
        }
        let line = &block[cursor..end];
        let separator = line.iter().position(|b| *b == b':').ok_or(HttpError(400))?;
        if separator == 0
            || separator > 128
            || line.len() > 4096
            || !line[..separator].iter().copied().all(header_name_char)
        {
            return Err(HttpError(400));
        }
        let name =
            lower_ascii(std::str::from_utf8(&line[..separator]).map_err(|_| HttpError(400))?);
        let value = trim_ows(&line[separator + 1..]);
        if value
            .iter()
            .any(|c| (*c < 0x20 && *c != b'\t') || *c == 0x7f)
        {
            return Err(HttpError(400));
        }
        if matches!(
            name.as_str(),
            "host"
                | "content-length"
                | "transfer-encoding"
                | "origin"
                | "user-agent"
                | "x-trim-userid"
                | "x-trim-isadmin"
                | "x-cloudsync-client"
        ) && !seen.insert(name.clone())
        {
            return Err(HttpError(400));
        }
        if name == "transfer-encoding" {
            return Err(HttpError(400));
        }
        result.headers.push((name, value.to_vec()));
        if result.headers.len() > HEADER_COUNT {
            return Err(HttpError(431));
        }
        cursor = end + 2;
    }
    if result.one("host").is_none_or(|h| h.is_empty()) {
        return Err(HttpError(400));
    }
    Ok(result)
}

fn read_request(fd: RawFd, deadline: Instant) -> std::result::Result<Request, HttpError> {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 1024];
    let end = loop {
        if let Some(end) = find_bytes(&bytes, b"\r\n\r\n") {
            break end;
        }
        if bytes.len() >= HEADER_LIMIT {
            return Err(HttpError(431));
        }
        if !wait_io(fd, libc::POLLIN, deadline)? {
            return Err(HttpError(408));
        }
        let count = unsafe {
            libc::recv(
                fd,
                chunk.as_mut_ptr().cast(),
                chunk.len().min(HEADER_LIMIT - bytes.len()),
                0,
            )
        };
        if count == 0 {
            return Err(HttpError(400));
        }
        if count < 0 {
            if retryable_error() {
                continue;
            }
            return Err(HttpError(400));
        }
        bytes.extend_from_slice(&chunk[..count as usize]);
    };
    let mut request = parse_headers(&bytes[..end + 4])?;
    let mut expected = 0_usize;
    if let Some(length) = request.one("content-length") {
        if length.is_empty() || length.len() > 2 || !length.iter().all(u8::is_ascii_digit) {
            return Err(HttpError(400));
        }
        for c in length {
            expected = expected * 10 + usize::from(*c - b'0');
        }
        if expected > TICKET_LENGTH {
            return Err(HttpError(413));
        }
    }
    if request.method == "GET" && expected != 0 {
        return Err(HttpError(400));
    }
    request.body.extend_from_slice(&bytes[end + 4..]);
    if request.body.len() > expected {
        return Err(HttpError(400));
    }
    while request.body.len() < expected {
        if !wait_io(fd, libc::POLLIN, deadline)? {
            return Err(HttpError(408));
        }
        let count = unsafe {
            libc::recv(
                fd,
                chunk.as_mut_ptr().cast(),
                expected - request.body.len(),
                0,
            )
        };
        if count == 0 {
            return Err(HttpError(400));
        }
        if count < 0 {
            if retryable_error() {
                continue;
            }
            return Err(HttpError(400));
        }
        request.body.extend_from_slice(&chunk[..count as usize]);
    }
    Ok(request)
}

fn valid_port(port: &str) -> bool {
    !port.is_empty()
        && port.len() <= 5
        && port.bytes().all(|c| c.is_ascii_digit())
        && port.parse::<u32>().is_ok_and(|value| value <= 65535)
}

unsafe extern "C" {
    fn inet_pton(af: libc::c_int, src: *const libc::c_char, dst: *mut libc::c_void) -> libc::c_int;
    fn inet_ntop(
        af: libc::c_int,
        src: *const libc::c_void,
        dst: *mut libc::c_char,
        size: libc::socklen_t,
    ) -> *const libc::c_char;
}

fn normalized_ip(value: &str, family: i32) -> Option<String> {
    let input = CString::new(value).ok()?;
    let mut address = [0_u32; 4];
    let mut output = [0 as libc::c_char; 46];
    // SAFETY: address is aligned storage for either in_addr or in6_addr;
    // output holds INET6_ADDRSTRLEN bytes and input is NUL-terminated.
    if unsafe { inet_pton(family, input.as_ptr(), address.as_mut_ptr().cast()) } != 1 {
        return None;
    }
    if unsafe {
        inet_ntop(
            family,
            address.as_ptr().cast(),
            output.as_mut_ptr(),
            output.len() as libc::socklen_t,
        )
    }
    .is_null()
    {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(output.as_ptr()) }
            .to_str()
            .ok()?
            .to_owned(),
    )
}

fn management_origin(header: &[u8]) -> Option<String> {
    let header = lower_ascii(std::str::from_utf8(header).ok()?);
    if header.is_empty()
        || header.len() > 260
        || header.bytes().any(|c| b"/@?#%\\ \t\r\n".contains(&c))
    {
        return None;
    }
    let host = if header.starts_with('[') {
        let end = header.find(']')?;
        if end + 1 < header.len()
            && (header.as_bytes()[end + 1] != b':' || !valid_port(&header[end + 2..]))
        {
            return None;
        }
        format!("[{}]", normalized_ip(&header[1..end], libc::AF_INET6)?)
    } else {
        let host = if let Some(colon) = header.find(':') {
            if !valid_port(&header[colon + 1..]) {
                return None;
            }
            &header[..colon]
        } else {
            &header
        };
        if host.is_empty()
            || host.len() > 253
            || !host
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'-')
        {
            return None;
        }
        host.to_owned()
    };
    Some(format!("http://{host}:{MANAGEMENT_PORT}"))
}

fn canonical_ip(value: &[u8]) -> Option<String> {
    if value.is_empty() || value.len() >= 46 {
        return None;
    }
    let value = std::str::from_utf8(value).ok()?;
    normalized_ip(value, libc::AF_INET).or_else(|| normalized_ip(value, libc::AF_INET6))
}

fn trusted_gateway(peer: u32, allowed: u32, owner: u32, request: &Request) -> bool {
    peer == allowed
        && request.one("x-trim-userid") == Some(owner.to_string().as_bytes())
        && request.one("x-trim-isadmin") == Some(b"true")
}

struct Ticket {
    deadline: Instant,
    origin: Vec<u8>,
}

#[derive(Default)]
struct TicketStore(Mutex<BTreeMap<String, Ticket>>);

impl TicketStore {
    fn issue(&self, origin: &[u8], now: Instant) -> Result<Option<String>> {
        let mut tickets = lock(&self.0);
        tickets.retain(|_, ticket| ticket.deadline > now);
        if tickets.len() >= TICKET_LIMIT {
            return Ok(None);
        }
        let token = loop {
            let token = random_token(32)?;
            if !tickets.contains_key(&token) {
                break token;
            }
        };
        ensure!(
            token.len() == TICKET_LENGTH,
            "invalid random token encoding"
        );
        tickets.insert(
            token.clone(),
            Ticket {
                deadline: now + Duration::from_secs(30),
                origin: origin.to_vec(),
            },
        );
        Ok(Some(token))
    }

    fn take(&self, token: &str, origin: &[u8], now: Instant) -> bool {
        let mut tickets = lock(&self.0);
        if !tickets
            .get(token)
            .is_some_and(|ticket| ticket.deadline > now && ticket.origin == origin)
        {
            return false;
        }
        tickets.remove(token);
        true
    }
}

// The canonical parent must be private and owned by the expected UID. This is
// the source's assumption making the inode check followed by unlink safe.
fn private_file(path: &Path, expected_uid: u32, consume: bool) -> Result<Vec<u8>> {
    ensure!(
        path.is_absolute() && path.file_name().is_some(),
        "private file path must be absolute"
    );
    let parent = path
        .parent()
        .context("private file has no parent")?
        .canonicalize()?;
    let parent = path_cstring(&parent)?;
    let directory = own_fd(
        unsafe {
            libc::open(
                parent.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        },
        "unsafe private file parent",
    )?;
    let parent_info = fd_stat(directory.as_raw_fd())?;
    ensure!(
        parent_info.st_uid == expected_uid && parent_info.st_mode & 0o022 == 0,
        "unsafe private file parent"
    );
    let name = CString::new(path.file_name().unwrap().as_bytes())?;
    let descriptor = own_fd(
        unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            )
        },
        "unsafe private file",
    )?;
    let info = fd_stat(descriptor.as_raw_fd())?;
    ensure!(
        info.st_mode & libc::S_IFMT == libc::S_IFREG
            && info.st_uid == expected_uid
            && info.st_mode & 0o077 == 0
            && info.st_nlink == 1
            && info.st_size > 0
            && info.st_size <= 4096,
        "unsafe private file"
    );
    let mut content = Vec::new();
    let mut bytes = [0_u8; 4097];
    loop {
        let count = unsafe {
            libc::read(
                descriptor.as_raw_fd(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
            )
        };
        if count < 0 && errno() == libc::EINTR {
            continue;
        }
        ensure!(count >= 0, "cannot read private file");
        if count == 0 {
            break;
        }
        content.extend_from_slice(&bytes[..count as usize]);
        ensure!(content.len() <= 4096, "private file too large");
    }
    ensure!(!content.is_empty(), "empty private file");
    if consume {
        let mut current = std::mem::MaybeUninit::<libc::stat>::uninit();
        ensure!(
            unsafe {
                libc::fstatat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    current.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } == 0,
            "private file changed during consumption"
        );
        let current = unsafe { current.assume_init() };
        ensure!(
            current.st_dev == info.st_dev
                && current.st_ino == info.st_ino
                && current.st_mode & libc::S_IFMT == libc::S_IFREG
                && unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) } == 0,
            "private file changed during consumption"
        );
    }
    Ok(content)
}

#[derive(Clone)]
struct Policy {
    gateway_peer: u32,
    nginx_peer: u32,
    upstream_port: u16,
    sandbox: bool,
    request_timeout: Duration,
    owner_check_interval: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            gateway_peer: 0,
            nginx_peer: NGINX_UID,
            upstream_port: MANAGEMENT_PORT,
            sandbox: false,
            request_timeout: Duration::from_millis(15000),
            owner_check_interval: Duration::from_millis(2000),
        }
    }
}

impl Policy {
    fn current_owner(&self, path: &Path) -> Option<u32> {
        #[cfg(any(test, feature = "gateway-test-sandbox"))]
        if self.sandbox {
            let uid = unsafe { libc::geteuid() };
            return private_file(path, uid, false)
                .ok()
                .filter(|text| text == format!("{uid}\n").as_bytes())
                .map(|_| uid);
        }
        owner_uid(path)
    }
}

fn respond(fd: RawFd, status: i32, headers: &Headers) -> Result<()> {
    let reason = match status {
        204 => "No Content",
        303 => "See Other",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Content Too Large",
        431 => "Request Header Fields Too Large",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let mut response = format!("HTTP/1.1 {status} {reason}\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n").into_bytes();
    if status != 204 {
        response.extend_from_slice(b"Content-Length: 0\r\n");
    }
    for (name, value) in headers {
        ensure!(
            !name.bytes().any(|c| b"\r\n:".contains(&c))
                && !value.iter().any(|c| b"\r\n".contains(c)),
            "invalid upstream response header"
        );
        response.extend_from_slice(name.as_bytes());
        response.extend_from_slice(b": ");
        response.extend_from_slice(value);
        response.extend_from_slice(b"\r\n");
    }
    response.extend_from_slice(b"\r\n");
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut offset = 0;
    while offset < response.len() {
        if !wait_io(fd, libc::POLLOUT, deadline)? {
            return Ok(());
        }
        let count = unsafe {
            libc::send(
                fd,
                response[offset..].as_ptr().cast(),
                response.len() - offset,
                libc::MSG_NOSIGNAL,
            )
        };
        if count < 0 {
            if retryable_error() {
                continue;
            }
            return Ok(());
        }
        if count == 0 {
            return Ok(());
        }
        offset += count as usize;
    }
    Ok(())
}

struct Job {
    descriptor: OwnedFd,
    peer: u32,
    deadline: Instant,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    active: BTreeSet<RawFd>,
    stopping: bool,
}

struct Shared {
    policy: Policy,
    owner_path: PathBuf,
    owner: u32,
    password: Mutex<Vec<u8>>,
    tickets: TicketStore,
    queue: Mutex<Queue>,
    ready: Condvar,
}

struct Gateway {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

impl Gateway {
    fn new(policy: Policy, owner_path: PathBuf, owner: u32, password: Vec<u8>) -> Result<Self> {
        let mut gateway = Self {
            shared: Arc::new(Shared {
                policy,
                owner_path,
                owner,
                password: Mutex::new(password),
                tickets: TicketStore::default(),
                queue: Mutex::new(Queue::default()),
                ready: Condvar::new(),
            }),
            workers: Vec::new(),
        };
        for _ in 0..WORKER_COUNT {
            let shared = Arc::clone(&gateway.shared);
            gateway
                .workers
                .push(thread::Builder::new().spawn(move || shared.worker())?);
        }
        Ok(gateway)
    }

    fn enqueue(&self, descriptor: OwnedFd, peer: u32) -> std::result::Result<(), OwnedFd> {
        let mut queue = lock(&self.shared.queue);
        if queue.stopping || queue.jobs.len() + queue.active.len() >= CONNECTION_LIMIT {
            return Err(descriptor);
        }
        queue.jobs.push_back(Job {
            descriptor,
            peer,
            deadline: Instant::now() + self.shared.policy.request_timeout,
        });
        self.shared.ready.notify_one();
        Ok(())
    }

    fn owner_valid(&self) -> bool {
        self.shared.owner_valid()
    }

    fn stop(&mut self) {
        {
            let mut queue = lock(&self.shared.queue);
            if queue.stopping {
                return;
            }
            queue.stopping = true;
            queue.jobs.clear();
            for fd in &queue.active {
                // The worker holds each descriptor until it removes it under
                // this same lock, preventing shutdown of a recycled fd.
                unsafe {
                    libc::shutdown(*fd, libc::SHUT_RDWR);
                }
            }
        }
        self.shared.ready.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
        lock(&self.shared.password).fill(0);
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Shared {
    fn owner_valid(&self) -> bool {
        self.policy.current_owner(&self.owner_path) == Some(self.owner)
    }

    fn native_login(&self, origin: &str, ip: &str, request: &Request) -> Result<Headers> {
        // Preserve the original percent-encoding of password octets, including
        // bytes outside UTF-8 (private_file in the source returns std::string).
        let mut body = String::new();
        for (key, value) in [
            ("api", b"SYNO.API.Auth".as_slice()),
            ("method", b"login"),
            ("version", b"6"),
            ("account", b"cloudsync-admin"),
            ("passwd", lock(&self.password).as_slice()),
            ("session", b"DSM"),
            ("format", b"cookie"),
            ("enable_syno_token", b"yes"),
        ] {
            if !body.is_empty() {
                body.push('&');
            }
            body.push_str(key);
            body.push('=');
            for byte in value {
                if byte.is_ascii_alphanumeric() || b"-._~".contains(byte) {
                    body.push(char::from(*byte));
                } else {
                    use std::fmt::Write;
                    write!(&mut body, "%{byte:02X}")?;
                }
            }
        }
        let headers = vec![
            ("Host".to_owned(), origin.as_bytes()[7..].to_vec()),
            (
                "Content-Type".to_owned(),
                b"application/x-www-form-urlencoded".to_vec(),
            ),
            ("X-CloudSync-Client".to_owned(), ip.as_bytes().to_vec()),
            (
                "User-Agent".to_owned(),
                request.one("user-agent").unwrap_or_default().to_vec(),
            ),
        ];
        let response = crate::common::http_request_bytes(
            "POST",
            "/webapi/entry.cgi",
            body.as_bytes(),
            &headers,
            self.policy.upstream_port,
            12,
        )?;
        if response.status != 200
            || response.body.len() > 65536
            || !parse_json(std::str::from_utf8(&response.body)?)?["success"]
                .as_bool()
                .unwrap_or(false)
        {
            return Err(HttpError(502).into());
        }
        let mut cookies = Vec::new();
        let mut session_cookie = false;
        let mut total = 0;
        for (name, value) in response.headers {
            if !name.eq_ignore_ascii_case("set-cookie") {
                continue;
            }
            if value.len() > 8192
                || value.iter().any(|c| b"\r\n".contains(c))
                || cookies.len() >= 16
            {
                return Err(HttpError(502).into());
            }
            total += value.len();
            if total > 16384 {
                return Err(HttpError(502).into());
            }
            if value.starts_with(b"id=") && value.len() > 3 && value[3] != b';' {
                session_cookie = true;
            }
            cookies.push(("Set-Cookie".to_owned(), value));
        }
        if !session_cookie {
            return Err(HttpError(502).into());
        }
        Ok(cookies)
    }

    fn handle(&self, job: &Job) -> Result<()> {
        let fd = job.descriptor.as_raw_fd();
        let request = read_request(fd, job.deadline)?;
        if !self.owner_valid() {
            return Err(HttpError(403).into());
        }
        if request.method == "GET" {
            let path = request.target.split('?').next().unwrap_or_default();
            if path != APP_PATH && path != format!("{APP_PATH}/") && path != "/" {
                return Err(HttpError(404).into());
            }
            if !trusted_gateway(job.peer, self.policy.gateway_peer, self.owner, &request) {
                return Err(HttpError(403).into());
            }
            let origin =
                management_origin(request.one("host").unwrap_or_default()).ok_or(HttpError(400))?;
            let token = self
                .tickets
                .issue(origin.as_bytes(), Instant::now())?
                .ok_or(HttpError(503))?;
            return respond(
                fd,
                303,
                &vec![(
                    "Location".to_owned(),
                    format!("{origin}/fnos-sso#{token}").into_bytes(),
                )],
            );
        }
        if request.method != "POST" {
            return respond(fd, 405, &vec![("Allow".to_owned(), b"GET, POST".to_vec())]);
        }
        if request.target != "/fnos-sso/consume" || job.peer != self.policy.nginx_peer {
            return Err(HttpError(403).into());
        }
        if request.one("content-length") != Some(b"43") || request.body.len() != TICKET_LENGTH {
            return Err(HttpError(400).into());
        }
        if !request
            .body
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_')
        {
            return Err(HttpError(400).into());
        }
        let ip = canonical_ip(request.one("x-cloudsync-client").unwrap_or_default())
            .ok_or(HttpError(400))?;
        let origin = request.one("origin").unwrap_or_default();
        let token = std::str::from_utf8(&request.body).map_err(|_| HttpError(400))?;
        if !self.tickets.take(token, origin, Instant::now()) {
            return Err(HttpError(403).into());
        }
        // Ticket origins were generated as ASCII, so a successful take already
        // proves this conversion; malformed input cannot consume a good ticket.
        let origin = std::str::from_utf8(origin).map_err(|_| HttpError(502))?;
        let cookies = self
            .native_login(origin, &ip, &request)
            .map_err(|_| HttpError(502))?;
        if !self.owner_valid() {
            return Err(HttpError(403).into());
        }
        respond(fd, 204, &cookies)
    }

    fn worker(&self) {
        loop {
            let job = {
                let mut queue = lock(&self.queue);
                while !queue.stopping && queue.jobs.is_empty() {
                    queue = self
                        .ready
                        .wait(queue)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                if queue.stopping {
                    return;
                }
                let job = queue
                    .jobs
                    .pop_front()
                    .expect("queue was checked under lock");
                queue.active.insert(job.descriptor.as_raw_fd());
                job
            };
            let fd = job.descriptor.as_raw_fd();
            if let Err(error) = self.handle(&job) {
                let status = error
                    .downcast_ref::<HttpError>()
                    .map_or(500, |error| error.0);
                let _ = respond(fd, status, &Vec::new());
            }
            // Remove before dropping OwnedFd, under the stop() shutdown lock.
            lock(&self.queue).active.remove(&fd);
        }
    }
}

struct SocketFile {
    path: CString,
    identity: Option<(libc::dev_t, libc::ino_t)>,
}

impl SocketFile {
    fn remember(path: &Path) -> Result<Self> {
        let path = path_cstring(path)?;
        let mut info = std::mem::MaybeUninit::<libc::stat>::uninit();
        ensure!(
            unsafe { libc::lstat(path.as_ptr(), info.as_mut_ptr()) } == 0,
            "gateway socket was replaced"
        );
        let info = unsafe { info.assume_init() };
        ensure!(
            info.st_mode & libc::S_IFMT == libc::S_IFSOCK,
            "gateway socket was replaced"
        );
        Ok(Self {
            path,
            identity: Some((info.st_dev, info.st_ino)),
        })
    }

    fn remove(&mut self) {
        let Some((device, inode)) = self.identity.take() else {
            return;
        };
        let mut current = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe { libc::lstat(self.path.as_ptr(), current.as_mut_ptr()) } == 0 {
            let current = unsafe { current.assume_init() };
            if current.st_mode & libc::S_IFMT == libc::S_IFSOCK
                && current.st_dev == device
                && current.st_ino == inode
            {
                unsafe {
                    libc::unlink(self.path.as_ptr());
                }
            }
        }
    }
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        self.remove();
    }
}

extern "C" fn signal_stop(_: i32) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

struct SignalHandlers {
    term: libc::sigaction,
    int: libc::sigaction,
}

impl SignalHandlers {
    fn install() -> Result<Self> {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = signal_stop as *const () as usize;
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
        }
        let mut term = std::mem::MaybeUninit::uninit();
        let mut int = std::mem::MaybeUninit::uninit();
        ensure!(
            unsafe { libc::sigaction(libc::SIGTERM, &action, term.as_mut_ptr()) } == 0,
            "cannot install gateway signal handlers"
        );
        let term = unsafe { term.assume_init() };
        if unsafe { libc::sigaction(libc::SIGINT, &action, int.as_mut_ptr()) } < 0 {
            unsafe {
                libc::sigaction(libc::SIGTERM, &term, std::ptr::null_mut());
            }
            bail!("cannot install gateway signal handlers");
        }
        Ok(Self {
            term,
            int: unsafe { int.assume_init() },
        })
    }
}

impl Drop for SignalHandlers {
    fn drop(&mut self) {
        unsafe {
            libc::sigaction(libc::SIGTERM, &self.term, std::ptr::null_mut());
            libc::sigaction(libc::SIGINT, &self.int, std::ptr::null_mut());
        }
    }
}

/// `args[0]` is `gateway`, preserving the original subcommand argc/argv layout.
pub fn gateway_main(args: &[String]) -> Result<i32> {
    #[allow(unused_mut)]
    let mut policy = Policy::default();
    #[cfg(feature = "gateway-test-sandbox")]
    if args.len() == 6 && args[4] == "--test-sandbox" {
        ensure!(
            unsafe { libc::geteuid() } != 0 && valid_port(&args[5]) && args[5] != "0",
            "test sandbox requires a non-root user and loopback test port"
        );
        policy.sandbox = true;
        policy.gateway_peer = unsafe { libc::geteuid() };
        policy.nginx_peer = policy.gateway_peer;
        policy.upstream_port = args[5].parse()?;
        policy.request_timeout = Duration::from_millis(800);
        policy.owner_check_interval = Duration::from_millis(200);
    } else if args.len() != 4 {
        bail!("usage: cloudsync-native gateway SOCKET PASSWORD OWNER");
    }
    #[cfg(not(feature = "gateway-test-sandbox"))]
    ensure!(
        args.len() == 4,
        "usage: cloudsync-native gateway SOCKET PASSWORD OWNER"
    );
    let expected_uid = if policy.sandbox {
        unsafe { libc::geteuid() }
    } else {
        0
    };
    ensure!(
        policy.sandbox || unsafe { libc::geteuid() } == 0,
        "gateway requires root"
    );
    let socket_path = Path::new(&args[1]);
    let password_path = Path::new(&args[2]);
    let owner_path = Path::new(&args[3]);
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    ensure!(
        socket_path.is_absolute()
            && socket_path.as_os_str().as_bytes().len() < address.sun_path.len(),
        "invalid gateway socket path"
    );
    let owner = policy
        .current_owner(owner_path)
        .context("gateway owner must be a current fnOS administrator")?;
    let parent = socket_path
        .parent()
        .context("gateway socket has no parent")?
        .canonicalize()?;
    let parent_c = path_cstring(&parent)?;
    let mut directory_info = std::mem::MaybeUninit::<libc::stat>::uninit();
    ensure!(
        unsafe { libc::stat(parent_c.as_ptr(), directory_info.as_mut_ptr()) } == 0,
        "unsafe gateway socket directory"
    );
    let directory_info = unsafe { directory_info.assume_init() };
    ensure!(
        directory_info.st_mode & libc::S_IFMT == libc::S_IFDIR
            && directory_info.st_uid == expected_uid
            && directory_info.st_mode & 0o022 == 0,
        "unsafe gateway socket directory"
    );
    let mut lock_path = socket_path.as_os_str().as_bytes().to_vec();
    lock_path.extend_from_slice(b".lock");
    let lock_path = CString::new(lock_path)?;
    // The lock inode intentionally remains on disk after shutdown.
    let instance_lock = own_fd(
        unsafe {
            libc::open(
                lock_path.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                0o600,
            )
        },
        "gateway is already running or has an unsafe lock",
    )?;
    let lock_info = fd_stat(instance_lock.as_raw_fd())?;
    ensure!(
        lock_info.st_mode & libc::S_IFMT == libc::S_IFREG
            && lock_info.st_uid == expected_uid
            && lock_info.st_mode & 0o077 == 0
            && lock_info.st_nlink == 1
            && unsafe { libc::flock(instance_lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }
                == 0,
        "gateway is already running or has an unsafe lock"
    );
    let password = private_file(password_path, expected_uid, true)?;
    ensure!(
        !password.iter().any(|c| b"\0\r\n".contains(c)),
        "invalid private password file"
    );
    let socket_c = path_cstring(socket_path)?;
    let mut previous = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::lstat(socket_c.as_ptr(), previous.as_mut_ptr()) } == 0 {
        let previous = unsafe { previous.assume_init() };
        ensure!(
            previous.st_mode & libc::S_IFMT == libc::S_IFSOCK && previous.st_uid == expected_uid,
            "refusing to replace gateway path"
        );
        ensure!(
            unsafe { libc::unlink(socket_c.as_ptr()) } == 0,
            "cannot remove old gateway socket"
        );
    } else {
        ensure!(
            errno() == libc::ENOENT,
            "cannot inspect gateway socket path"
        );
    }
    let listener = own_fd(
        unsafe {
            libc::socket(
                libc::AF_UNIX,
                libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
            )
        },
        "cannot create gateway socket",
    )?;
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (destination, source) in address
        .sun_path
        .iter_mut()
        .zip(socket_c.as_bytes_with_nul())
    {
        *destination = *source as libc::c_char;
    }
    let old_mask = unsafe { libc::umask(0o077) };
    let bound = unsafe {
        libc::bind(
            listener.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast(),
            std::mem::size_of_val(&address) as libc::socklen_t,
        )
    };
    unsafe {
        libc::umask(old_mask);
    }
    ensure!(bound == 0, "cannot bind gateway socket");
    let mut socket_file = SocketFile::remember(socket_path)?;
    ensure!(
        (policy.sandbox || unsafe { libc::chown(socket_c.as_ptr(), 0, NGINX_UID) } == 0)
            && unsafe { libc::chmod(socket_c.as_ptr(), 0o660) } == 0,
        "cannot secure gateway socket"
    );
    ensure!(
        unsafe { libc::listen(listener.as_raw_fd(), 32) } == 0,
        "cannot listen on gateway socket"
    );
    INTERRUPTED.store(false, Ordering::Relaxed);
    let _signals = SignalHandlers::install()?;
    let mut gateway = Gateway::new(policy.clone(), owner_path.to_path_buf(), owner, password)?;
    let mut next_owner_check = Instant::now();
    while !INTERRUPTED.load(Ordering::Relaxed) {
        if Instant::now() >= next_owner_check {
            next_owner_check = Instant::now() + policy.owner_check_interval;
            if !gateway.owner_valid() {
                eprintln!("Cloud Sync gateway owner authorization was revoked.");
                socket_file.remove();
                // Match the original immediate exit: the supervisor must see
                // revocation even while a vendor login is blocked.
                unsafe {
                    libc::_exit(1);
                }
            }
        }
        let mut event = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut event, 1, 100) };
        if ready < 0 && errno() == libc::EINTR {
            continue;
        }
        ensure!(ready >= 0, "gateway listener polling failed");
        if ready == 0 || event.revents & libc::POLLIN == 0 {
            continue;
        }
        for _ in 0..32 {
            let fd = unsafe {
                libc::accept4(
                    listener.as_raw_fd(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                )
            };
            if fd < 0 {
                let code = errno();
                if code == libc::EAGAIN || code == libc::EWOULDBLOCK {
                    break;
                }
                if code == libc::EINTR {
                    continue;
                }
                bail!("gateway accept failed");
            }
            let connection = own_fd(fd, "gateway accept failed")?;
            let mut credentials = std::mem::MaybeUninit::<libc::ucred>::uninit();
            let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            if unsafe {
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    credentials.as_mut_ptr().cast(),
                    &mut length,
                )
            } != 0
                || length as usize != std::mem::size_of::<libc::ucred>()
            {
                continue;
            }
            let credentials = unsafe { credentials.assume_init() };
            if let Err(connection) = gateway.enqueue(connection, credentials.uid) {
                const BUSY: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 0\r\nCache-Control: no-store\r\n\r\n";
                unsafe {
                    libc::send(
                        connection.as_raw_fd(),
                        BUSY.as_ptr().cast(),
                        BUSY.len(),
                        libc::MSG_NOSIGNAL,
                    );
                }
            }
        }
    }
    gateway.stop();
    Ok(0)
}

#[cfg(test)]
#[path = "gateway_tests.rs"]
mod tests;

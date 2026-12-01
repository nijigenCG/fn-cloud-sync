//! Behavior-preserving translation of upstream 96d529a `src/common.cpp`.
//! Cloud protocols and credentials retain their original vendor implementation.
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::Value;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub type Headers = Vec<(String, String)>;

#[cfg(feature = "gateway-test-sandbox")]
const PROFILE: &str = "CLOUDSYNC_PORT_PROFILE=gateway-test-sandbox";
#[cfg(not(feature = "gateway-test-sandbox"))]
const PROFILE: &str = "CLOUDSYNC_PORT_PROFILE=production";
pub fn build_profile() -> &'static str {
    std::hint::black_box(PROFILE)
        .strip_prefix("CLOUDSYNC_PORT_PROFILE=")
        .unwrap()
}

pub fn read_bytes(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .context("cannot open required file")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit as u64,
        "invalid file or file too large"
    );
    let mut result = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut result)
        .context("cannot read required file")?;
    ensure!(result.len() <= limit, "file exceeds limit");
    Ok(result)
}

pub fn read_file(path: &Path, limit: usize) -> Result<String> {
    String::from_utf8(read_bytes(path, limit)?).context("required text file is not UTF-8")
}

pub fn write_atomic_bytes(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let mut temporary = path.as_os_str().to_os_string();
    temporary.push(format!(".pending-{}", random_token(12)?));
    let temporary = std::path::PathBuf::from(temporary);
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .mode(mode)
            .open(&temporary)
            .context("cannot create private state file")?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.write_all(data).context("file write failed")?;
        file.sync_all().context("cannot commit state file")?;
        fs::rename(&temporary, path).context("cannot commit state file")?;
        File::open(path.parent().context("state path has no parent")?)?
            .sync_all()
            .context("cannot sync state directory")?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub fn write_atomic(path: &Path, data: &str, mode: u32) -> Result<()> {
    write_atomic_bytes(path, data.as_bytes(), mode)
}

pub fn random_token(bytes: usize) -> Result<String> {
    ensure!((1..=1024).contains(&bytes), "invalid random token size");
    let mut input = vec![0_u8; bytes];
    let mut offset = 0;
    while offset < input.len() {
        let count = unsafe {
            libc::getrandom(input[offset..].as_mut_ptr().cast(), input.len() - offset, 0)
        };
        if count < 0 && std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
            continue;
        }
        ensure!(count > 0, "operating system random source unavailable");
        offset += count as usize;
    }
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (mut bits, mut accumulator) = (0_u32, 0_u32);
    let mut result = String::new();
    for byte in input {
        accumulator = accumulator.wrapping_shl(8) | u32::from(byte);
        bits += 8;
        while bits >= 6 {
            bits -= 6;
            result.push(ALPHABET[((accumulator >> bits) & 63) as usize] as char);
        }
    }
    if bits > 0 {
        result.push(ALPHABET[((accumulator << (6 - bits)) & 63) as usize] as char);
    }
    Ok(result)
}

/// Preserve NSS resolution (`getpwnam_r`, `getgrnam_r`, `getgrouplist`), including
/// host-provided directory services; never replace it with /etc-only parsing.
pub fn owner_uid(path: &Path) -> Option<u32> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file()
        || info.uid() != 0
        || info.mode() & 0o077 != 0
        || info.len() == 0
        || info.len() > 1024
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(1025).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 1024 {
        return None;
    }
    let begin = bytes
        .iter()
        .position(|v| !b" \t\r\n".contains(v))
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|v| !b" \t\r\n".contains(v))
        .map(|n| n + 1)
        .unwrap_or(begin);
    let name = &bytes[begin..end];
    if name.is_empty() || name.iter().any(|v| b"\r\n:\0".contains(v)) {
        return None;
    }
    let name = CString::new(name).ok()?;
    let mut user_buffer = vec![0_i8; 65536];
    let mut group_buffer = vec![0_i8; 65536];
    let mut user: libc::passwd = unsafe { std::mem::zeroed() };
    let mut group: libc::group = unsafe { std::mem::zeroed() };
    let (mut user_result, mut group_result) = (std::ptr::null_mut(), std::ptr::null_mut());
    unsafe {
        if libc::getpwnam_r(
            name.as_ptr(),
            &mut user,
            user_buffer.as_mut_ptr().cast(),
            user_buffer.len(),
            &mut user_result,
        ) != 0
            || user_result.is_null()
        {
            return None;
        }
        if libc::getgrnam_r(
            c"Administrators".as_ptr(),
            &mut group,
            group_buffer.as_mut_ptr().cast(),
            group_buffer.len(),
            &mut group_result,
        ) != 0
            || group_result.is_null()
        {
            return None;
        }
    }
    let mut count = 16;
    let mut groups = vec![0; count as usize];
    unsafe {
        if libc::getgrouplist(name.as_ptr(), user.pw_gid, groups.as_mut_ptr(), &mut count) < 0 {
            if !(1..=65536).contains(&count) {
                return None;
            }
            groups.resize(count as usize, 0);
            if libc::getgrouplist(name.as_ptr(), user.pw_gid, groups.as_mut_ptr(), &mut count) < 0 {
                return None;
            }
        }
    }
    if count < 0 || count as usize > groups.len() {
        return None;
    }
    groups.truncate(count as usize);
    groups.contains(&group.gr_gid).then_some(user.pw_uid)
}

pub fn parse_json(data: &str) -> Result<Value> {
    serde_json::from_str(data).context("invalid JSON response or state file")
}

pub fn lower_ascii(value: &str) -> String {
    value.to_ascii_lowercase()
}

pub fn url_encode(value: &str) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut result = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            result.push(byte as char);
        } else {
            result.push('%');
            result.push(HEX[(byte >> 4) as usize] as char);
            result.push(HEX[(byte & 15) as usize] as char);
        }
    }
    result
}

pub fn form_encode(fields: &[(String, String)]) -> String {
    fields
        .iter()
        .map(|(key, value)| format!("{}={}", url_encode(key), url_encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

#[derive(Debug)]
pub struct ProcessResult {
    pub exit_code: i32,
    pub output: String,
}

#[derive(Debug)]
pub struct ProcessResultBytes {
    pub exit_code: i32,
    pub output: Vec<u8>,
}

pub fn run(argv: &[String], timeout_seconds: u64) -> Result<ProcessResult> {
    let result = run_bytes(argv, timeout_seconds)?;
    Ok(ProcessResult {
        exit_code: result.exit_code,
        output: String::from_utf8(result.output).context("process returned non-UTF-8 text")?,
    })
}

pub fn run_bytes(argv: &[String], timeout_seconds: u64) -> Result<ProcessResultBytes> {
    ensure!(
        !argv.is_empty() && timeout_seconds >= 1,
        "invalid process invocation"
    );
    ensure!(
        argv.iter().all(|arg| !arg.contains('\0')),
        "invalid process argument"
    );
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .process_group(0);
    // std::process resets SIGPIPE; upstream fork/exec preserves the parent's
    // disposition (the host main ignores it). Restore that inherited contract.
    let mut inherited: libc::sigaction = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { libc::sigaction(libc::SIGPIPE, std::ptr::null(), &mut inherited) } == 0,
        "cannot read inherited SIGPIPE disposition"
    );
    unsafe {
        command.pre_exec(move || {
            if libc::sigaction(libc::SIGPIPE, &inherited, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(libc::ENOENT | libc::EACCES | libc::ENOEXEC)
            ) =>
        {
            return Ok(ProcessResultBytes {
                exit_code: 127,
                output: Vec::new(),
            })
        }
        Err(error) => return Err(error).context("cannot create child process"),
    };
    let mut pipe = child.stdout.take().context("cannot create process pipe")?;
    let fd = pipe.as_raw_fd();
    let configured = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
    };
    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut bytes = Vec::new();
    let mut eof = false;
    let result = (|| {
        ensure!(configured, "cannot configure process pipe");
        let mut status = None;
        loop {
            let mut block = [0_u8; 8192];
            loop {
                match pipe.read(&mut block) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(count) => {
                        bytes.extend_from_slice(&block[..count]);
                        ensure!(
                            bytes.len() <= 16 * 1024 * 1024,
                            "process output exceeds limit"
                        );
                    }
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(error) => return Err(error).context("process pipe read failed"),
                }
            }
            if status.is_none() {
                status = child.try_wait().context("child process wait failed")?;
            }
            if eof {
                if let Some(status) = status {
                    return Ok(status);
                }
            }
            ensure!(Instant::now() < deadline, "child process deadline exceeded");
            let mut event = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            unsafe {
                libc::poll(
                    if eof {
                        std::ptr::null_mut()
                    } else {
                        &mut event
                    },
                    if eof { 0 } else { 1 },
                    50,
                );
            }
        }
    })();
    match result {
        Ok(status) => Ok(ProcessResultBytes {
            exit_code: status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
            output: bytes,
        }),
        Err(error) => {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            Err(error)
        }
    }
}

pub fn run_required(argv: &[String], timeout_seconds: u64) -> Result<()> {
    let result = run_bytes(argv, timeout_seconds)?;
    ensure!(
        result.exit_code == 0,
        "{} failed (exit {})",
        Path::new(&argv[0])
            .file_name()
            .unwrap_or_default()
            .to_string_lossy(),
        result.exit_code
    );
    Ok(())
}

#[derive(Debug, Default)]
pub struct HttpResponse {
    pub status: i32,
    pub headers: Headers,
    pub body: String,
}
impl HttpResponse {
    pub fn all(&self, name: &str) -> Vec<String> {
        self.headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
            .collect()
    }
}

#[derive(Debug, Default)]
pub struct HttpResponseBytes {
    pub status: i32,
    pub headers: Vec<(String, Vec<u8>)>,
    pub body: Vec<u8>,
}
impl HttpResponseBytes {
    pub fn all(&self, name: &str) -> Vec<Vec<u8>> {
        self.headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
            .collect()
    }
}

fn wait_io(fd: RawFd, events: i16, deadline: Instant) -> Result<()> {
    loop {
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        ensure!(remaining > 0, "I/O deadline exceeded");
        let mut event = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut event, 1, remaining.min(i32::MAX as u128) as i32) };
        if result < 0 && std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
            continue;
        }
        ensure!(
            result > 0 && event.revents & libc::POLLNVAL == 0,
            "I/O failed or timed out"
        );
        return Ok(());
    }
}

struct Reader<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
    pending: Vec<u8>,
    total: usize,
}
impl Reader<'_> {
    fn more(&mut self) -> Result<bool> {
        loop {
            wait_io(self.stream.as_raw_fd(), libc::POLLIN, self.deadline)?;
            let mut buffer = [0_u8; 8192];
            let count = unsafe {
                libc::recv(
                    self.stream.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    0,
                )
            };
            if count < 0 {
                let error = std::io::Error::last_os_error();
                if matches!(error.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) {
                    continue;
                }
                bail!("HTTP receive failed");
            }
            if count == 0 {
                return Ok(false);
            }
            self.total += count as usize;
            ensure!(self.total <= 2 * 1024 * 1024, "HTTP response exceeds limit");
            self.pending.extend_from_slice(&buffer[..count as usize]);
            return Ok(true);
        }
    }
    fn line_bytes(&mut self) -> Result<Vec<u8>> {
        loop {
            if let Some(end) = self.pending.windows(2).position(|v| v == b"\r\n") {
                ensure!(end <= 8192, "HTTP line exceeds limit");
                let result = self.pending[..end].to_vec();
                self.pending.drain(..end + 2);
                return Ok(result);
            }
            ensure!(
                self.pending.len() <= 8192 && self.more()?,
                "incomplete HTTP headers"
            );
        }
    }
    fn line(&mut self) -> Result<String> {
        String::from_utf8(self.line_bytes()?).context("invalid HTTP header text")
    }
    fn take(&mut self, count: usize) -> Result<Vec<u8>> {
        ensure!(count <= 1024 * 1024, "HTTP body exceeds limit");
        while self.pending.len() < count {
            ensure!(self.more()?, "incomplete HTTP body");
        }
        Ok(self.pending.drain(..count).collect())
    }
    fn rest(&mut self) -> Result<Vec<u8>> {
        while self.more()? {
            ensure!(self.pending.len() <= 1024 * 1024, "HTTP body exceeds limit");
        }
        ensure!(self.pending.len() <= 1024 * 1024, "HTTP body exceeds limit");
        Ok(std::mem::take(&mut self.pending))
    }
}

fn header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}
fn number(text: &str, radix: u32) -> Result<usize> {
    ensure!(
        !text.is_empty()
            && text.bytes().all(|c| if radix == 16 {
                c.is_ascii_hexdigit()
            } else {
                c.is_ascii_digit()
            }),
        "invalid HTTP length"
    );
    usize::from_str_radix(text, radix).context("invalid HTTP length")
}

pub fn http_request(
    method: &str,
    path: &str,
    body: &str,
    headers: &Headers,
    port: u16,
    timeout_seconds: u64,
) -> Result<HttpResponse> {
    let headers = headers
        .iter()
        .map(|(name, value)| (name.clone(), value.as_bytes().to_vec()))
        .collect::<Vec<_>>();
    let response = http_request_bytes(
        method,
        path,
        body.as_bytes(),
        &headers,
        port,
        timeout_seconds,
    )?;
    Ok(HttpResponse {
        status: response.status,
        headers: response
            .headers
            .into_iter()
            .map(|(name, value)| Ok((name, String::from_utf8(value)?)))
            .collect::<Result<_>>()?,
        body: String::from_utf8(response.body).context("HTTP response body is not UTF-8")?,
    })
}

pub fn http_request_bytes(
    method: &str,
    path: &str,
    body: &[u8],
    headers: &[(String, Vec<u8>)],
    port: u16,
    timeout_seconds: u64,
) -> Result<HttpResponseBytes> {
    ensure!(
        matches!(method, "GET" | "POST")
            && path.starts_with('/')
            && !path.contains(['\r', '\n', ' ', '\0'])
            && body.len() <= 1024 * 1024
            && timeout_seconds > 0
            && port != 0,
        "invalid HTTP request"
    );
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    )
    .into_bytes();
    let mut host = false;
    for (key, value) in headers {
        let name = lower_ascii(key);
        ensure!(
            header_name(key)
                && !value.iter().any(|c| b"\r\n\0".contains(c))
                && !matches!(
                    name.as_str(),
                    "content-length" | "transfer-encoding" | "connection"
                )
                && !(name == "host" && host),
            "invalid HTTP request header"
        );
        if name == "host" {
            host = true;
        }
        request.extend_from_slice(key.as_bytes());
        request.extend_from_slice(b": ");
        request.extend_from_slice(value);
        request.extend_from_slice(b"\r\n");
    }
    if !host {
        request.extend_from_slice(format!("Host: 127.0.0.1:{port}\r\n").as_bytes());
    }
    ensure!(request.len() <= 65536, "HTTP request headers exceed limit");
    request.extend_from_slice(b"\r\n");
    request.extend_from_slice(body);
    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let destination = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let stream = TcpStream::connect_timeout(&destination, Duration::from_secs(timeout_seconds))
        .context("management listener unavailable")?;
    stream.set_nonblocking(true)?;
    let mut offset = 0;
    while offset < request.len() {
        wait_io(stream.as_raw_fd(), libc::POLLOUT, deadline)?;
        let part = &request[offset..];
        let count = unsafe {
            libc::send(
                stream.as_raw_fd(),
                part.as_ptr().cast(),
                part.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if count < 0
            && matches!(
                std::io::Error::last_os_error().kind(),
                ErrorKind::Interrupted | ErrorKind::WouldBlock
            )
        {
            continue;
        }
        ensure!(count > 0, "HTTP send failed");
        offset += count as usize;
    }
    let mut reader = Reader {
        stream: &stream,
        deadline,
        pending: Vec::new(),
        total: 0,
    };
    let status = reader.line()?;
    let status_bytes = status.as_bytes();
    ensure!(
        status_bytes.len() >= 12
            && (status_bytes.starts_with(b"HTTP/1.1 ") || status_bytes.starts_with(b"HTTP/1.0 "))
            && (status_bytes.len() == 12 || status_bytes[12] == b' '),
        "invalid HTTP status line"
    );
    let code = number(
        std::str::from_utf8(&status_bytes[9..12])
            .map_err(|_| anyhow!("invalid HTTP status code"))?,
        10,
    )?;
    ensure!((100..=599).contains(&code), "invalid HTTP status code");
    let mut response = HttpResponseBytes {
        status: code as i32,
        ..Default::default()
    };
    let mut header_bytes = 0;
    loop {
        let line = reader.line_bytes()?;
        if line.is_empty() {
            break;
        }
        header_bytes += line.len();
        let colon = line
            .iter()
            .position(|c| *c == b':')
            .context("invalid HTTP response headers")?;
        let name = std::str::from_utf8(&line[..colon]).context("invalid HTTP response headers")?;
        let value = &line[colon + 1..];
        ensure!(
            header_name(name)
                && header_bytes <= 65536
                && response.headers.len() < 128
                && !line.contains(&0),
            "invalid HTTP response headers"
        );
        ensure!(
            value
                .iter()
                .all(|&c| (c >= 0x20 || c == b'\t') && c != 0x7f),
            "invalid HTTP response header value"
        );
        let begin = value
            .iter()
            .position(|c| !b" \t\r\n".contains(c))
            .unwrap_or(value.len());
        let end = value
            .iter()
            .rposition(|c| !b" \t\r\n".contains(c))
            .map(|n| n + 1)
            .unwrap_or(begin);
        response
            .headers
            .push((name.to_owned(), value[begin..end].to_vec()));
    }
    let lengths = response.all("Content-Length");
    let encodings = response.all("Transfer-Encoding");
    ensure!(
        lengths.len() <= 1 && encodings.len() <= 1 && (lengths.is_empty() || encodings.is_empty()),
        "ambiguous HTTP response framing"
    );
    if matches!(response.status, 204 | 304) {
        return Ok(response);
    }
    let mut received = Vec::new();
    if let Some(encoding) = encodings.first() {
        ensure!(
            encoding.eq_ignore_ascii_case(b"chunked"),
            "unsupported HTTP response framing"
        );
        loop {
            let line = reader.line()?;
            let amount = number(line.split(';').next().unwrap_or_default(), 16)?;
            if amount == 0 {
                for i in 0.. {
                    ensure!(i <= 128, "too many HTTP trailers");
                    if reader.line()?.is_empty() {
                        break;
                    }
                }
                break;
            }
            ensure!(
                amount <= 1024 * 1024 - received.len(),
                "HTTP body exceeds limit"
            );
            received.extend_from_slice(&reader.take(amount)?);
            ensure!(reader.take(2)? == b"\r\n", "invalid HTTP chunk delimiter");
        }
    } else if let Some(length) = lengths.first() {
        received = reader.take(number(
            std::str::from_utf8(length).context("invalid HTTP length")?,
            10,
        )?)?;
    } else {
        received = reader.rest()?;
    }
    response.body = received;
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    #[test]
    fn original_encoding_and_random_contract() {
        assert_eq!(url_encode("A~中 /+=%"), "A~%E4%B8%AD%20%2F%2B%3D%25");
        assert_eq!(
            form_encode(&[("a b".into(), "x+y".into()), ("a".into(), "".into())]),
            "a%20b=x%2By&a="
        );
        let a = random_token(32).unwrap();
        let b = random_token(32).unwrap();
        assert_eq!(a.len(), 43);
        assert_ne!(a, b);
        assert!(a
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"-_".contains(&v)));
        assert!(random_token(0).is_err());
        assert!(random_token(1025).is_err());
    }
    #[test]
    fn files_preserve_binary_mode_and_reject_symlink_fifo() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        write_atomic_bytes(&path, b"a\0\xff", 0o600).unwrap();
        assert_eq!(read_bytes(&path, 3).unwrap(), b"a\0\xff");
        assert!(read_bytes(&path, 2).is_err());
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(read_bytes(&link, 20).is_err());
        let fifo = dir.path().join("fifo");
        let cname = CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(cname.as_ptr(), 0o600) }, 0);
        assert!(read_file(&fifo, 100).is_err());
    }
    #[test]
    fn direct_process_arguments_status_and_timeout() {
        let args = ["/usr/bin/printf", "%s", "$(false); `false`\n"].map(str::to_owned);
        let result = run(&args, 2).unwrap();
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.output, args[2]);
        assert_eq!(run(&["/usr/bin/false".into()], 2).unwrap().exit_code, 1);
        assert_eq!(
            run(&["/nonexistent-cloudsync-binary".into()], 2)
                .unwrap()
                .exit_code,
            127
        );
        assert!(run(&["/usr/bin/sleep".into(), "5".into()], 1).is_err());
    }
    #[test]
    fn process_binary_stdout_and_inherited_sigpipe_match_fork_exec() {
        let result = run_bytes(&["/usr/bin/printf".into(), "\\377".into()], 2).unwrap();
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.output, [255]);
        run_required(&["/usr/bin/printf".into(), "\\377".into()], 2).unwrap();
        let mut inherited: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGPIPE, std::ptr::null(), &mut inherited) },
            0
        );
        let result = run_bytes(
            &[
                "/bin/sh".into(),
                "-c".into(),
                "kill -PIPE $$; printf alive".into(),
            ],
            2,
        )
        .unwrap();
        if inherited.sa_sigaction == libc::SIG_IGN {
            assert_eq!(result.exit_code, 0);
            assert_eq!(result.output, b"alive");
        } else if inherited.sa_sigaction == libc::SIG_DFL {
            assert_eq!(result.exit_code, 141);
        }
    }
    fn response(bytes: &'static [u8]) -> Result<HttpResponse> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut data = Vec::new();
            loop {
                let mut byte = [0];
                if stream.read(&mut byte).unwrap_or(0) == 0 {
                    break;
                }
                data.push(byte[0]);
                if data.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let _ = stream.write_all(bytes);
        });
        let result = http_request("GET", "/healthz", "", &vec![], port, 2);
        worker.join().unwrap();
        result
    }
    #[test]
    fn original_http_framing_and_cookie_contract() {
        let value = response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nSet-Cookie: id=x\r\nSet-Cookie: a=y\r\n\r\n3\r\nabc\r\n0\r\n\r\n").unwrap();
        assert_eq!(value.body, "abc");
        assert_eq!(value.all("set-cookie"), ["id=x", "a=y"]);
        assert!(
            response(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\na")
                .is_err()
        );
        assert!(response(
            b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\na"
        )
        .is_err());
        assert!(response(b"HTTP/1.1 200 OK\r\nContent-Length: +1\r\n\r\na").is_err());
        assert!(response(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\na").is_err());
    }
}

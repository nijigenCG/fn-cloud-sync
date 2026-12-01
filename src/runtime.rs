//! Behavior-preserving translation of baseline `src/runtime.cpp`.
//!
//! This module supervises the original DSM/Cloud Sync runtime. The vendor
//! synchronization engine, WebAPI, database, OAuth flow and supporting services
//! remain vendor code; this module must not be described as a Rust engine port.

use crate::common::{
    http_request, owner_uid, read_bytes, read_file, run, run_required, write_atomic,
    write_atomic_bytes,
};
use crate::configure::configure_main;
use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static STOPPING: AtomicBool = AtomicBool::new(false);
const NATIVE_PATH: &str = "PATH=/usr/bin:/usr/sbin:/usr/syno/bin:/usr/syno/sbin";
const ENGINE_STARTER: &str = "/var/packages/CloudSync/target/bin/cloud-sync-starter";

extern "C" fn on_signal(_: libc::c_int) {
    STOPPING.store(true, Ordering::Relaxed);
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

fn path_string(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .context("runtime path is not valid UTF-8")
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
}

fn directory(path: &Path, mode: u32) -> Result<()> {
    ensure!(!is_symlink(path), "directory cannot be a symlink");
    let mut missing = Vec::new();
    let mut parent = path;
    while !parent.as_os_str().is_empty() && !parent.exists() {
        missing.push(parent.to_path_buf());
        match parent.parent() {
            Some(next) => parent = next,
            None => break,
        }
    }
    for part in missing.into_iter().rev() {
        match fs::create_dir(&part) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("cannot create runtime directory"),
        }
        ensure!(!is_symlink(&part), "cannot initialise runtime directory");
        fs::set_permissions(&part, fs::Permissions::from_mode(0o755))
            .context("cannot initialise runtime directory")?;
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .context("cannot set directory permissions")
}

fn touch(path: &Path, mode: u32) -> Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .mode(mode)
        .open(path)
        .context("cannot create runtime marker")?;
    ensure!(
        file.metadata()?.is_file(),
        "runtime marker must be a regular file"
    );
    Ok(())
}

fn install_file(source: &Path, target: &Path, mode: u32) -> Result<()> {
    directory(
        target.parent().context("runtime file has no parent")?,
        0o755,
    )?;
    let content = read_bytes(source, 32 * 1024 * 1024)
        .with_context(|| format!("cannot install {}", target.display()))?;
    write_atomic_bytes(target, &content, mode)
        .with_context(|| format!("cannot install {}", target.display()))
}

// std::filesystem::remove removes an empty directory or one file/symlink and
// treats a missing entry as success. Keep that behavior, including the refusal
// to silently discard unrecognised files in the legacy state directory.
fn remove_entry(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir(path)?,
        Ok(_) => fs::remove_file(path)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn remove_all(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path)?,
        Ok(_) => fs::remove_file(path)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn link_to(target: &Path, link: &Path) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(link) {
        ensure!(!metadata.is_dir(), "refusing to replace runtime directory");
    }
    remove_entry(link)?;
    symlink(target, link)?;
    Ok(())
}

fn dsm_argv(root: &Path, args: &[String]) -> Result<Vec<String>> {
    let mut result = strings(&["/usr/bin/env", "-i", NATIVE_PATH, "/usr/sbin/chroot"]);
    result.push(path_string(root)?);
    result.extend_from_slice(args);
    Ok(result)
}

fn spawn(args: &[String], quiet: bool) -> Result<libc::pid_t> {
    let executable = args.first().context("empty runtime command")?;
    let mut inherited_sigpipe: libc::sigaction = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { libc::sigaction(libc::SIGPIPE, std::ptr::null(), &mut inherited_sigpipe) } == 0,
        "cannot read inherited SIGPIPE disposition"
    );
    let mut command = Command::new(executable);
    command.args(&args[1..]).stdin(Stdio::null());
    if quiet {
        command.stdout(Stdio::null()).stderr(Stdio::null());
    }
    // Only async-signal-safe libc calls are made between fork and exec.
    unsafe {
        command.pre_exec(move || {
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            // Command resets SIGPIPE by default. The C++ fork/exec inherited
            // the parent's disposition (main sets SIG_IGN); restore it.
            if libc::sigaction(libc::SIGPIPE, &inherited_sigpipe, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().context("cannot start runtime process")?;
    Ok(child.id() as libc::pid_t)
}

fn wait_launcher(child: libc::pid_t, command: &str, timeout: u64) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let mut status = 0;
    loop {
        let waited = unsafe { libc::waitpid(child, &mut status, libc::WNOHANG) };
        if waited == child {
            break;
        }
        if waited < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            bail!("vendor launcher wait failed");
        }
        if Instant::now() >= deadline {
            unsafe { libc::kill(child, libc::SIGKILL) };
            loop {
                if unsafe { libc::waitpid(child, &mut status, 0) } >= 0
                    || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR)
                {
                    break;
                }
            }
            bail!("vendor launcher deadline exceeded");
        }
        thread::sleep(Duration::from_millis(50));
    }
    ensure!(
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
        "vendor launcher failed: {}",
        Path::new(command)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
    );
    Ok(())
}

fn dsm(root: &Path, args: &[String], timeout: u64) -> Result<()> {
    // A vendor launcher may daemonise and retain stdout in its descendants.
    // Wait for the launcher PID, never for EOF on a captured stdout pipe.
    let child = spawn(&dsm_argv(root, args)?, false)?;
    wait_launcher(
        child,
        args.first().context("empty vendor command")?,
        timeout,
    )
}

fn socket_exists(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_socket())
        .unwrap_or(false)
}

fn wait_sockets(paths: &[PathBuf], children: &mut BTreeSet<libc::pid_t>) -> Result<()> {
    for _ in 0..100 {
        ensure!(!STOPPING.load(Ordering::Relaxed), "startup interrupted");
        let mut exited = None;
        for &child in children.iter() {
            let mut status = 0;
            if unsafe { libc::waitpid(child, &mut status, libc::WNOHANG) } == child {
                exited = Some(child);
                break;
            }
        }
        if let Some(child) = exited {
            children.remove(&child);
            bail!("runtime process exited during startup");
        }
        if paths.iter().all(|path| socket_exists(path)) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    bail!("runtime sockets did not become ready")
}

fn notify_ready() -> Result<()> {
    let endpoint = std::env::var_os("NOTIFY_SOCKET")
        .filter(|value| !value.is_empty())
        .context("runtime requires a systemd notify service")?;
    let bytes = endpoint.as_bytes();
    ensure!(bytes.len() < 108, "invalid systemd notify endpoint");
    let address = if bytes[0] == b'@' {
        SocketAddr::from_abstract_name(&bytes[1..])?
    } else {
        SocketAddr::from_pathname(Path::new(&endpoint))?
    };
    let socket = UnixDatagram::unbound().context("cannot create systemd notify socket")?;
    let message = b"READY=1\nSTATUS=Cloud Sync runtime ready";
    let sent = socket.send_to_addr(message, &address)?;
    ensure!(
        sent == message.len(),
        "systemd readiness notification failed"
    );
    Ok(())
}

fn private_state(state: &Path) -> Result<()> {
    let metadata =
        fs::symlink_metadata(state).context("state directory must be private and root-owned")?;
    ensure!(
        metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o077 == 0,
        "state directory must be private and root-owned"
    );
    Ok(())
}

fn migrate_legacy(share: &Path, state: &Path) -> Result<()> {
    let legacy = share.join(".cloudsync-native");
    if legacy.exists() || is_symlink(&legacy) {
        private_state(&legacy)?;
        for name in [
            "rootfs",
            "rootfs.previous",
            "runtime-version",
            "bootstrap.password",
            "startup.log",
            "bootstrap.password.pending",
        ] {
            if legacy.join(name).exists() && !state.join(name).exists() {
                run_required(
                    &strings(&[
                        "mv",
                        "--",
                        &path_string(&legacy.join(name))?,
                        &path_string(&state.join(name))?,
                    ]),
                    180,
                )?;
            }
        }
        remove_entry(&legacy.join("ready"))?;
        remove_entry(&legacy.join("bootstrap.password.pending"))?;
        remove_entry(&legacy)?;
    }
    directory(&state.join("volume"), 0o755)?;
    let old_data = share.join("@cloudsync");
    ensure!(
        !is_symlink(&old_data),
        "legacy database path cannot be a symlink"
    );
    if old_data.is_dir() && fs::read_dir(&old_data)?.next().transpose()?.is_some() {
        ensure!(
            !state.join("volume/@cloudsync").exists(),
            "both legacy and current databases exist"
        );
        run_required(
            &strings(&[
                "mv",
                "--",
                &path_string(&old_data)?,
                &path_string(&state.join("volume/@cloudsync"))?,
            ]),
            180,
        )?;
    }
    Ok(())
}

fn validate_checksum(checksum: &str) -> Result<()> {
    let bytes = checksum.as_bytes();
    ensure!(
        bytes.len() >= 64
            && &bytes[64..] == b"  rootfs.tar.gz\n"
            && bytes[..64]
                .iter()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte)),
        "invalid runtime checksum manifest"
    );
    Ok(())
}

fn install_rootfs(application: &Path, state: &Path) -> Result<()> {
    let root = state.join("rootfs");
    let staged = state.join("rootfs.new");
    let previous = state.join("rootfs.previous");
    for path in [&root, &staged, &previous] {
        ensure!(!is_symlink(path), "rootfs path cannot be a symlink");
    }
    let checksum = read_file(&application.join("rootfs.sha256"), 256)?;
    validate_checksum(&checksum)?;
    let actual = run(
        &strings(&[
            "sha256sum",
            &path_string(&application.join("rootfs.tar.gz"))?,
        ]),
        120,
    )?;
    ensure!(
        actual.exit_code == 0
            && actual.output.as_bytes().get(..64) == checksum.as_bytes().get(..64),
        "runtime archive checksum mismatch"
    );
    if !root.exists() && previous.is_dir() {
        fs::rename(&previous, &root)?;
        remove_entry(&state.join("runtime-version"))?;
    }
    if root.is_dir()
        && state.join("runtime-version").exists()
        && read_file(&state.join("runtime-version"), 256)? == checksum
    {
        return Ok(());
    }
    remove_all(&staged)?;
    directory(&staged, 0o755)?;
    run_required(
        &strings(&[
            "tar",
            "--extract",
            "--gzip",
            "--numeric-owner",
            "--same-owner",
            "--file",
            &path_string(&application.join("rootfs.tar.gz"))?,
            "--directory",
            &path_string(&staged)?,
        ]),
        180,
    )?;
    if root.is_dir() {
        for name in [
            "etc",
            "usr/syno/etc",
            "var/packages/CloudSync/etc",
            "var/packages/CloudSync/var",
            "var/packages/CloudSync/home",
        ] {
            if !root.join(name).is_dir() {
                continue;
            }
            directory(&staged.join(name), 0o755)?;
            run_required(
                &strings(&[
                    "cp",
                    "-a",
                    &format!("{}/.", path_string(&root.join(name))?),
                    &format!("{}/", path_string(&staged.join(name))?),
                ]),
                120,
            )?;
        }
        remove_all(&previous)?;
        fs::rename(&root, &previous)?;
    }
    fs::rename(&staged, &root)?;
    write_atomic(&state.join("runtime-version"), &checksum, 0o600)?;
    Ok(())
}

fn redirect_log(state: &Path) -> Result<()> {
    let path = state.join("startup.log");
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file() && metadata.uid() == 0,
                "invalid startup log file"
            );
            if metadata.len() > 8 * 1024 * 1024 {
                fs::rename(&path, state.join("startup.log.previous"))?;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .mode(0o600)
        .open(&path)
        .context("cannot open private startup log")?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    let fd = file.as_raw_fd();
    ensure!(
        unsafe { libc::dup2(fd, libc::STDOUT_FILENO) } >= 0
            && unsafe { libc::dup2(fd, libc::STDERR_FILENO) } >= 0,
        "cannot open private startup log"
    );
    if fd <= 2 {
        let _ = file.into_raw_fd();
    }
    Ok(())
}

fn verify_gateway_denies(path: &Path) -> Result<()> {
    ensure!(
        path.as_os_str().as_bytes().len() < 108,
        "gateway socket path too long"
    );
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    ensure!(raw >= 0, "cannot probe gateway");
    let descriptor = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (target, source) in address.sun_path.iter_mut().zip(path.as_os_str().as_bytes()) {
        *target = *source as libc::c_char;
    }
    let timeout = libc::timeval {
        tv_sec: 2,
        tv_usec: 0,
    };
    // Match the C++ ordering: apply both kernel timeouts before connect, so a
    // full Unix-listener backlog is covered by the send/connect timeout too.
    for option in [libc::SO_RCVTIMEO, libc::SO_SNDTIMEO] {
        ensure!(
            unsafe {
                libc::setsockopt(
                    raw,
                    libc::SOL_SOCKET,
                    option,
                    (&timeout as *const libc::timeval).cast(),
                    std::mem::size_of::<libc::timeval>() as libc::socklen_t,
                )
            } == 0,
            "cannot set gateway probe timeout"
        );
    }
    let connected = unsafe {
        libc::connect(
            raw,
            (&address as *const libc::sockaddr_un).cast(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if connected != 0 {
        return Err(std::io::Error::last_os_error()).context("cannot probe gateway");
    }
    let mut socket = unsafe { UnixStream::from_raw_fd(descriptor.into_raw_fd()) };
    probe_gateway(&mut socket)
}

fn probe_gateway(socket: &mut (impl Read + Write)) -> Result<()> {
    socket.write_all(
        b"GET /app/cloudsync-native/ HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )?;
    let mut response = Vec::new();
    while !response.windows(2).any(|bytes| bytes == b"\r\n") && response.len() < 256 {
        let mut data = [0; 128];
        match socket.read(&mut data) {
            Ok(0) => bail!("gateway did not reject an unauthenticated request"),
            Ok(count) => response.extend_from_slice(&data[..count]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error).context("gateway probe failed"),
        }
    }
    ensure!(
        response.starts_with(b"HTTP/1.1 403") || response.starts_with(b"HTTP/1.0 403"),
        "gateway did not reject an unauthenticated request"
    );
    Ok(())
}

pub fn runtime_main(args: &[String]) -> Result<i32> {
    ensure!(
        args.len() == 5,
        "runtime requires APP SHARE STATE PACKAGE_VAR"
    );
    ensure!(
        unsafe { libc::geteuid() } == 0,
        "runtime requires root inside the service namespace"
    );
    ensure!(
        fs::read_link("/proc/self/ns/mnt")? != fs::read_link("/proc/1/ns/mnt")?,
        "runtime must be launched in a private mount namespace"
    );
    let application = fs::canonicalize(&args[1])?;
    let share = fs::canonicalize(&args[2])?;
    let state = fs::canonicalize(&args[3])?;
    let volume_view = fs::canonicalize(&args[4])?.join("cloudsync-volume");
    let root = state.join("rootfs");
    let gateway = application.join("fnos-sso.sock");
    private_state(&state)?;
    ensure!(
        owner_uid(&state.join("owner")).is_some(),
        "owner must be a current fnOS administrator"
    );
    STOPPING.store(false, Ordering::Relaxed);
    unsafe {
        libc::umask(0o077);
        let limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        libc::setrlimit(libc::RLIMIT_CORE, &limit);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }
    migrate_legacy(&share, &state)?;
    redirect_log(&state)?;
    remove_entry(&state.join("ready"))?;
    let mut children = BTreeSet::new();
    let mut engine_started = false;

    // Keep the exact ordering from runtime.cpp: mounting and identities before
    // DSM service startup; configuration before the Cloud Sync engine; gateway
    // and its negative authentication probe before systemd READY.
    let outcome = (|| -> Result<i32> {
        install_rootfs(&application, &state)?;
        ensure!(
            unsafe {
                libc::mount(
                    std::ptr::null(),
                    c"/".as_ptr(),
                    std::ptr::null(),
                    libc::MS_REC | libc::MS_PRIVATE,
                    std::ptr::null(),
                )
            } == 0,
            "cannot make service mounts private"
        );
        for (kind, options, source, target) in [
            ("proc", "nosuid,nodev,noexec", "proc", "proc"),
            ("tmpfs", "nosuid,nodev,mode=0755", "tmpfs", "run"),
            ("tmpfs", "nosuid,nodev,mode=1777", "tmpfs", "tmp"),
        ] {
            run_required(
                &strings(&[
                    "mount",
                    "-t",
                    kind,
                    "-o",
                    options,
                    source,
                    &path_string(&root.join(target))?,
                ]),
                30,
            )?;
        }
        run_required(
            &strings(&[
                "systemd-tmpfiles",
                "--root",
                &path_string(&root)?,
                "--create",
                "run-synosdk.conf",
                "run-synosdk-lock.conf",
            ]),
            30,
        )?;
        for name in ["tmp/cloudsync-package", "var/packages/CloudSync/var"] {
            directory(&root.join(name), 0o755)?;
        }
        directory(&root.join("var/packages/CloudSync/home"), 0o700)?;
        directory(&volume_view, 0o755)?;
        let info = fs::metadata(&volume_view)?;
        ensure!(
            info.uid() == 0 && info.gid() == 0 && info.mode() & 0o777 == 0o755,
            "invalid private volume view"
        );
        for path in [
            state.join("volume/@cloudsync"),
            share.join("@cloudsync"),
            volume_view.join("@cloudsync"),
        ] {
            directory(&path, 0o700)?;
        }
        run_required(
            &strings(&[
                "mount",
                "--bind",
                &path_string(&volume_view)?,
                &path_string(&root.join("volume1"))?,
            ]),
            30,
        )?;
        run_required(
            &strings(&[
                "mount",
                "--bind",
                &path_string(&state.join("volume/@cloudsync"))?,
                &path_string(&root.join("volume1/@cloudsync"))?,
            ]),
            30,
        )?;
        for device in ["null", "zero", "random", "urandom"] {
            touch(&root.join("dev").join(device), 0o644)?;
            run_required(
                &strings(&[
                    "mount",
                    "--bind",
                    &format!("/dev/{device}"),
                    &path_string(&root.join("dev").join(device))?,
                ]),
                30,
            )?;
        }
        for name in [
            "run/synostorage",
            "run/synoplugind/tmp",
            "var/log",
            "usr/syno/etc/private",
            "usr/syno/etc/preference",
            "etc/nginx",
            "etc/samba",
            "var/lib/nginx",
            "var/log/nginx",
            "usr/syno/synoman/webman/3rdparty",
            "var/cache/js_config_parser",
        ] {
            directory(&root.join(name), 0o755)?;
        }
        directory(&root.join("usr/syno/etc/private/session"), 0o1777)?;
        for name in ["run/ha", "run/ha/lock"] {
            let path = root.join(name);
            directory(&path, 0o755)?;
            let path = CString::new(path.as_os_str().as_bytes())?;
            ensure!(
                unsafe { libc::chown(path.as_ptr(), 1, 1) } == 0,
                "cannot initialise vendor lock owner"
            );
        }
        let mut device = run(
            &strings(&[
                "findmnt",
                "--first-only",
                "-n",
                "--nofsroot",
                "-o",
                "SOURCE",
                "--target",
                &path_string(&share)?,
            ]),
            30,
        )?;
        while device.output.ends_with('\n') {
            device.output.pop();
        }
        ensure!(
            device.exit_code == 0
                && !device.output.is_empty()
                && !device.output.contains(['\r', '\n', '\t']),
            "cannot identify application filesystem"
        );
        write_atomic(
            &root.join("run/synostorage/volumetab"),
            &format!(
                "{}\t/volume1\tnormal\tnot-building\tloc-internal\tcnr-internal\n",
                device.output
            ),
            0o644,
        )?;
        if !root.join("etc/shadow").exists() {
            for name in [
                "passwd",
                "group",
                "group_desc",
                "nsswitch.conf",
                "synouser.conf",
                "synoinfo.conf",
            ] {
                install_file(
                    &root.join("etc.defaults").join(name),
                    &root.join("etc").join(name),
                    0o644,
                )?;
            }
            install_file(
                &root.join("etc.defaults/shadow"),
                &root.join("etc/shadow"),
                0o600,
            )?;
            run_required(
                &strings(&[
                    "cp",
                    "-a",
                    &path_string(&root.join("etc.defaults/pam.d"))?,
                    &format!("{}/", path_string(&root.join("etc"))?),
                ]),
                30,
            )?;
            run_required(
                &strings(&[
                    "cp",
                    "-a",
                    &path_string(&root.join("usr/syno/etc.defaults/user.data.conf"))?,
                    &format!("{}/", path_string(&root.join("usr/syno/etc"))?),
                ]),
                30,
            )?;
        }
        for (source, target) in [
            (
                "usr/syno/etc.defaults/webapi/scope",
                "usr/syno/etc/webapi/scope",
            ),
            (
                "usr/syno/etc.defaults/www/DSM.json",
                "usr/syno/etc/www/DSM.json",
            ),
            (
                "etc.defaults/ssl/certs/ca-certificates.crt",
                "etc/ssl/certs/ca-certificates.crt",
            ),
        ] {
            install_file(&root.join(source), &root.join(target), 0o644)?;
        }
        install_file(
            &fs::canonicalize("/etc/resolv.conf")?,
            &root.join("etc/resolv.conf"),
            0o644,
        )?;
        link_to(
            Path::new("/var/packages/CloudSync/target/app"),
            &root.join("usr/syno/synoman/webman/3rdparty/CloudSync"),
        )?;
        link_to(
            Path::new("/var/packages/CloudSync/target/lib/SYNO.CloudSync.lib"),
            &root.join("usr/syno/synoman/webapi/SYNO.CloudSync.lib"),
        )?;
        run_required(
            &strings(&[
                "mount",
                "-t",
                "tmpfs",
                "-o",
                "nosuid,nodev,noexec,mode=1777,size=16m",
                "tmpfs",
                &path_string(&root.join("usr/syno/etc/private/session"))?,
            ]),
            30,
        )?;
        unsafe { libc::umask(0o022) };
        dsm(
            &root,
            &strings(&["/usr/syno/bin/synobootseq", "--set-rootfs-ready"]),
            30,
        )?;
        dsm(
            &root,
            &strings(&["/usr/syno/lib/systemd/scripts/syno-local-auth-rebuild.sh"]),
            30,
        )?;
        dsm(&root, &strings(&["/usr/syno/bin/cgi-keygen"]), 30)?;
        dsm(&root, &strings(&["/usr/syno/sbin/synoappconfigcache"]), 30)?;
        dsm(&root, &strings(&["/usr/syno/sbin/synoplugind"]), 30)?;
        wait_sockets(&[root.join("run/synoplugind/server.sock")], &mut children)?;
        children.insert(spawn(
            &strings(&[
                "/usr/bin/env",
                "-i",
                NATIVE_PATH,
                "/usr/sbin/chroot",
                "--userspec=tokenmgr:tokenmgr",
                &path_string(&root)?,
                "/usr/syno/bin/synotokenmgr",
            ]),
            false,
        )?);
        dsm(&root, &strings(&["/usr/syno/sbin/synocgid", "-D"]), 30)?;
        children.insert(spawn(
            &dsm_argv(&root, &strings(&["/usr/syno/bin/synotaskmgr"]))?,
            false,
        )?);
        children.insert(spawn(
            &dsm_argv(
                &root,
                &strings(&[
                    "/usr/bin/redis-server",
                    "/usr/syno/etc.defaults/synocached/synocached.default.conf",
                    "--supervised",
                    "no",
                    "--save",
                    "",
                    "--appendonly",
                    "no",
                ]),
            )?,
            false,
        )?);
        children.insert(spawn(
            &strings(&[
                "/usr/bin/env",
                "-i",
                NATIVE_PATH,
                "SOCKET=/run/synoscgi.sock",
                "/usr/sbin/chroot",
                &path_string(&root)?,
                "/usr/syno/sbin/synoscgi",
                "--mode=scgi",
                "--idle-child=1",
                "--max-child=4",
            ]),
            false,
        )?);
        children.insert(spawn(
            &dsm_argv(
                &root,
                &strings(&[
                    "/usr/bin/synonode",
                    "/usr/syno/sbin/synoscgi_socket.js",
                    "debug",
                ]),
            )?,
            true,
        )?);
        wait_sockets(
            &[
                root.join("run/synoscgi.sock"),
                root.join("run/synoscgi_socket.sock"),
                root.join("run/synocached.sock"),
                root.join("run/syno_background_task.sock"),
            ],
            &mut children,
        )?;
        dsm(
            &root,
            &strings(&["/usr/syno/bin/synobootseq", "--set-start-services"]),
            30,
        )?;
        dsm(
            &root,
            &strings(&["/usr/syno/lib/systemd/scripts/before-dsm-ready.sh", "start"]),
            30,
        )?;
        dsm(
            &root,
            &strings(&["/usr/syno/bin/synobootseq", "--set-boot-done"]),
            30,
        )?;
        install_file(
            &application.join("nginx.conf"),
            &root.join("etc/nginx/cloudsync.conf"),
            0o644,
        )?;
        install_file(
            &application.join("sso.html"),
            &root.join("run/cloudsync-sso.html"),
            0o644,
        )?;
        install_file(
            &application.join("sso.js"),
            &root.join("run/cloudsync-sso.js"),
            0o644,
        )?;
        children.insert(spawn(
            &dsm_argv(
                &root,
                &strings(&[
                    "/usr/bin/nginx",
                    "-p",
                    "/var/lib/nginx",
                    "-c",
                    "/etc/nginx/cloudsync.conf",
                    "-g",
                    "daemon off;",
                ]),
            )?,
            false,
        )?);
        ensure!(
            configure_main(&strings(&[
                "configure",
                &path_string(&root)?,
                &path_string(&state)?,
                &path_string(&share)?
            ]))? == 0,
            "native configuration failed"
        );
        dsm(
            &root,
            &strings(&[
                "/usr/syno/bin/synosetkeyvalue",
                "/var/packages/CloudSync/etc/setting.conf",
                "enable",
                "true",
            ]),
            30,
        )?;
        engine_started = true;
        dsm(&root, &strings(&[ENGINE_STARTER, "--start"]), 30)?;
        wait_sockets(&[root.join("tmp/cloud-sync-socket")], &mut children)?;
        dsm(&root, &strings(&[ENGINE_STARTER, "--status"]), 30)?;
        ensure!(
            http_request("GET", "/healthz", "", &Vec::new(), 15132, 2)?.status == 200,
            "management health check failed"
        );
        remove_entry(&gateway)?;
        children.insert(spawn(
            &strings(&[
                // Re-execute the running supervisor inode, not the app target.
                "/proc/self/exe",
                "gateway",
                &path_string(&gateway)?,
                &path_string(&root.join("run/.cloudsync-sso-password"))?,
                &path_string(&state.join("owner"))?,
            ]),
            false,
        )?);
        wait_sockets(std::slice::from_ref(&gateway), &mut children)?;
        touch(&root.join("run/fnos-sso.sock"), 0o644)?;
        run_required(
            &strings(&[
                "mount",
                "--bind",
                &path_string(&gateway)?,
                &path_string(&root.join("run/fnos-sso.sock"))?,
            ]),
            30,
        )?;
        verify_gateway_denies(&gateway)?;
        write_atomic(&state.join("ready"), "native_runtime_ready=yes\n", 0o600)?;
        notify_ready()?;
        println!("native_runtime_ready=yes");
        std::io::stdout().flush()?;
        while !STOPPING.load(Ordering::Relaxed) {
            let mut status = 0;
            let child = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if child > 0 {
                ensure!(
                    !children.remove(&child),
                    "a supervised runtime process exited"
                );
            } else {
                if child < 0 {
                    let error = std::io::Error::last_os_error().raw_os_error();
                    ensure!(
                        error == Some(libc::EINTR) || error == Some(libc::ECHILD),
                        "runtime process wait failed"
                    );
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
        Ok(0)
    })();
    let _ = remove_entry(&state.join("ready"));
    if engine_started {
        let _ = dsm(&root, &strings(&[ENGINE_STARTER, "--stop"]), 15);
    }
    for child in children {
        unsafe { libc::kill(child, libc::SIGTERM) };
    }
    let _ = remove_entry(&gateway);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn checksum_manifest_rejects_ambiguous_names_and_non_ascii() {
        assert!(validate_checksum(&format!("{}  rootfs.tar.gz\n", "a".repeat(64))).is_ok());
        for bad in [
            format!("{} rootfs.tar.gz\n", "a".repeat(64)),
            format!("{}  rootfs.tar.gz\nextra", "a".repeat(64)),
            format!("{}  ../rootfs.tar.gz\n", "a".repeat(64)),
            format!("{}  rootfs.tar.gz\n", "A".repeat(64)),
            "é".repeat(64),
        ] {
            assert!(validate_checksum(&bad).is_err());
        }
    }

    #[test]
    fn launcher_wait_observes_failure_and_deadline() {
        let child = spawn(&strings(&["/bin/true"]), false).unwrap();
        assert!(wait_launcher(child, "/bin/true", 2).is_ok());
        let child = spawn(&strings(&["/bin/false"]), false).unwrap();
        assert!(wait_launcher(child, "/bin/false", 2).is_err());
        let child = spawn(&strings(&["/bin/sleep", "2"]), false).unwrap();
        assert!(wait_launcher(child, "/bin/sleep", 0)
            .unwrap_err()
            .to_string()
            .contains("deadline"));
    }

    #[test]
    fn spawned_process_inherits_ignored_sigpipe() {
        let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGPIPE, std::ptr::null(), &mut current) },
            0
        );
        assert_eq!(current.sa_sigaction, libc::SIG_IGN);
        let child = spawn(&strings(&["/bin/sleep", "5"]), false).unwrap();
        assert_eq!(unsafe { libc::kill(child, libc::SIGPIPE) }, 0);
        thread::sleep(Duration::from_millis(25));
        let mut status = 0;
        let waited = unsafe { libc::waitpid(child, &mut status, libc::WNOHANG) };
        if waited == 0 {
            unsafe { libc::kill(child, libc::SIGTERM) };
            unsafe { libc::waitpid(child, &mut status, 0) };
        }
        assert_eq!(waited, 0, "child must keep the ignored SIGPIPE disposition");
    }

    #[test]
    fn runtime_paths_preserve_spaces_and_never_form_shell_commands() {
        let args = dsm_argv(
            Path::new("/private/root with spaces"),
            &strings(&[
                "/usr/bin/synonode",
                "/usr/syno/sbin/synoscgi_socket.js",
                "debug",
            ]),
        )
        .unwrap();
        assert_eq!(args[4], "/private/root with spaces");
        assert_eq!(
            &args[5..],
            &[
                "/usr/bin/synonode",
                "/usr/syno/sbin/synoscgi_socket.js",
                "debug"
            ]
        );
        assert_eq!(args[2], NATIVE_PATH);
    }

    #[test]
    fn install_preserves_bytes_and_markers_reject_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let target = temp.path().join("nested/target");
        let data = b"vendor config\0\xff\x80\r\n";
        fs::write(&source, data).unwrap();
        install_file(&source, &target, 0o600).unwrap();
        assert_eq!(fs::read(&target).unwrap(), data);
        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o600);
        let link = temp.path().join("marker");
        symlink(&target, &link).unwrap();
        assert!(touch(&link, 0o644).is_err());
        assert_eq!(fs::read(&target).unwrap(), data);
        assert!(directory(&link, 0o700).is_err());
    }

    #[test]
    fn checksum_failure_preserves_existing_runtime_and_database() {
        let temp = tempfile::tempdir().unwrap();
        let application = temp.path().join("application");
        let state = temp.path().join("state");
        fs::create_dir_all(&application).unwrap();
        fs::create_dir_all(state.join("rootfs")).unwrap();
        fs::create_dir_all(state.join("volume/@cloudsync")).unwrap();
        fs::write(application.join("rootfs.tar.gz"), b"untrusted archive").unwrap();
        fs::write(
            application.join("rootfs.sha256"),
            format!("{}  rootfs.tar.gz\n", "0".repeat(64)),
        )
        .unwrap();
        fs::write(state.join("rootfs/keep"), b"existing runtime").unwrap();
        fs::write(
            state.join("volume/@cloudsync/database"),
            b"existing database",
        )
        .unwrap();
        let error = install_rootfs(&application, &state).unwrap_err();
        assert!(error.to_string().contains("checksum mismatch"));
        assert_eq!(
            fs::read(state.join("rootfs/keep")).unwrap(),
            b"existing runtime"
        );
        assert_eq!(
            fs::read(state.join("volume/@cloudsync/database")).unwrap(),
            b"existing database"
        );
        assert!(!state.join("rootfs.new").exists());
    }

    #[test]
    fn gateway_readiness_probe_requires_unauthenticated_denial() {
        struct Duplex {
            response: Cursor<Vec<u8>>,
            request: Vec<u8>,
        }
        impl Read for Duplex {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                self.response.read(buffer)
            }
        }
        impl Write for Duplex {
            fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
                self.request.extend_from_slice(buffer);
                Ok(buffer.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        for (status, accepted) in [(403, true), (200, false), (302, false)] {
            let mut socket = Duplex {
                response: Cursor::new(
                    format!("HTTP/1.1 {status} Test\r\nContent-Length: 0\r\n\r\n").into_bytes(),
                ),
                request: Vec::new(),
            };
            assert_eq!(probe_gateway(&mut socket).is_ok(), accepted);
            assert!(socket
                .request
                .starts_with(b"GET /app/cloudsync-native/ HTTP/1.1\r\n"));
        }
    }
}

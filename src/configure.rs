//! Behavior-preserving Rust translation of upstream 96d529a `configure.cpp`.
//!
//! These functions provision the existing Cloud Sync runtime. Its account names,
//! WebAPI requests, share database and on-disk mapping remain the original ones.

use crate::common::{
    form_encode, http_request, owner_uid, parse_json, random_token, read_file, run, run_bytes,
    run_required, write_atomic, Headers, HttpResponse, ProcessResultBytes,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::fd::IntoRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const APPLICATION_ACCOUNT: &str = "cloudsync-admin";
const FILE_LIMIT: usize = 1024 * 1024;
const COMMAND_TIMEOUT: u64 = 30;

fn mounts(table: &Value) -> Result<&[Value]> {
    let entries = table
        .as_object()
        .and_then(|object| object.get("filesystems"))
        .and_then(Value::as_array)
        .context("findmnt returned an invalid mount table")?;
    for mount in entries {
        ensure!(
            mount.is_object()
                && mount["target"]
                    .as_str()
                    .is_some_and(|target| target.starts_with('/')),
            "findmnt returned an invalid mount target"
        );
    }
    Ok(entries)
}

fn arguments(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn command_json(arguments: &[String]) -> Result<Value> {
    let result = run(arguments, COMMAND_TIMEOUT)?;
    ensure!(
        result.exit_code == 0,
        "Unable to inspect fnOS mount information"
    );
    parse_json(&result.output)
}

fn mount_table() -> Result<Value> {
    command_json(&arguments(&[
        "/usr/bin/findmnt",
        "--json",
        "--list",
        "--uniq",
        "--output",
        "TARGET,FSTYPE,UUID,FSROOT",
    ]))
}

fn host_accounts() -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    // Preserve the host's NSS enumeration, including configured directory
    // services. configure is a dedicated, single-threaded process.
    unsafe {
        libc::setpwent();
        loop {
            let account = libc::getpwent();
            if account.is_null() {
                break;
            }
            let account = &*account;
            let name = CStr::from_ptr(account.pw_name);
            // Only ASCII account names can form an alias in discover_shares;
            // all other names fall back to the original numeric UID.
            result.insert(
                account.pw_uid.to_string(),
                name.to_string_lossy().into_owned(),
            );
        }
        libc::endpwent();
    }
    result
}

fn native(root: &Path, arguments: &[String], required: bool) -> Result<ProcessResultBytes> {
    ensure!(!arguments.is_empty(), "Empty native configuration command");
    let mut command = vec![
        "/usr/bin/env".into(),
        "-i".into(),
        "PATH=/usr/bin:/usr/sbin:/usr/syno/bin:/usr/syno/sbin".into(),
        "chroot".into(),
        root.to_string_lossy().into_owned(),
    ];
    command.extend_from_slice(arguments);
    // The source's std::string holds octets. Most callers only inspect the
    // exit code, and the group check below only searches for an ASCII marker.
    // A successful vendor command must not fail on unrelated non-UTF-8 output.
    let result = run_bytes(&command, COMMAND_TIMEOUT)?;
    if required && result.exit_code != 0 {
        // synouser receives a password through its original supported CLI.
        // Preserve the original rule: never log arguments or command output.
        bail!(
            "Native configuration failed: {} exit={}",
            Path::new(&arguments[0])
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
            result.exit_code
        );
    }
    Ok(result)
}

fn c_path(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_bytes()).context("Path contains a NUL byte")
}

fn create_directory(path: &Path, mode: libc::mode_t) -> Result<()> {
    let path_c = c_path(path)?;
    let result = unsafe { libc::mkdir(path_c.as_ptr(), mode) };
    ensure!(
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EEXIST),
        "Unable to create application directory"
    );
    require_safe_directory(path)
}

fn safe_name(name: &str, maximum: usize) -> bool {
    !name.is_empty()
        && name.len() <= maximum
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn register_share(root: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        safe_name(name, 128),
        "Invalid generated application share name"
    );
    let target = root.join("volume1").join(name);
    match fs::symlink_metadata(&target) {
        Ok(metadata) => ensure!(
            !metadata.is_symlink(),
            "Invalid application volume directory"
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if native(
        root,
        &arguments(&["/usr/syno/sbin/synoshare", "--get", name]),
        false,
    )?
    .exit_code
        != 0
    {
        native(
            root,
            &arguments(&[
                "/usr/syno/sbin/synoshare",
                "--add",
                name,
                "fnOS storage",
                &format!("/volume1/{name}"),
                "",
                "",
                "",
                "1",
                "0",
            ]),
            true,
        )?;
    }
    create_directory(&target, 0o755)?;
    native(
        root,
        &arguments(&[
            "/usr/syno/sbin/synoshare",
            "--setuser",
            name,
            "RW",
            "+",
            APPLICATION_ACCOUNT,
        ]),
        true,
    )?;
    Ok(target)
}

fn mount_share(source: &Path, target: &Path) -> Result<()> {
    require_safe_directory(source)?;
    require_safe_directory(target)?;
    let before = fs::metadata(source).context("Unable to identify fnOS directory before mount")?;
    run_required(
        &arguments(&[
            "/usr/bin/mount",
            "--rbind",
            &source.to_string_lossy(),
            &target.to_string_lossy(),
        ]),
        COMMAND_TIMEOUT,
    )?;
    let after = fs::metadata(source).context("The fnOS directory changed while being attached")?;
    ensure!(
        before.dev() == after.dev() && before.ino() == after.ino(),
        "The fnOS directory changed while being attached"
    );
    let subtree = command_json(&arguments(&[
        "/usr/bin/findmnt",
        "--json",
        "--submounts",
        "--list",
        "--output",
        "TARGET,VFS-OPTIONS",
        "--mountpoint",
        &target.to_string_lossy(),
    ]))?;
    validate_submounts(&subtree, target)?;
    for node in mounts(&subtree)? {
        run_required(
            &arguments(&[
                "/usr/bin/mount",
                "-o",
                &remount_options(node["vfs-options"].as_str().unwrap_or_default()),
                node["target"].as_str().unwrap_or_default(),
            ]),
            COMMAND_TIMEOUT,
        )?;
    }
    Ok(())
}

fn split(text: &str, delimiter: char) -> Vec<String> {
    // std::getline does not produce an additional field after a final delimiter.
    text.split_terminator(delimiter)
        .map(str::to_owned)
        .collect()
}

fn internal_account(root: &Path) -> Result<Vec<String>> {
    let content = read_file(&root.join("etc/passwd"), FILE_LIMIT)?;
    let prefix = format!("{APPLICATION_ACCOUNT}:");
    for line in content.split_terminator('\n') {
        if line.starts_with(&prefix) {
            let fields = split(line, ':');
            ensure!(fields.len() >= 4, "Invalid native account record");
            return Ok(fields);
        }
    }
    Ok(Vec::new())
}

fn identity_number(value: &str) -> Result<u32> {
    ensure!(
        !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()),
        "Invalid native account identity"
    );
    value.parse().context("Invalid native account identity")
}

#[derive(Debug)]
struct TransportError;

impl std::fmt::Display for TransportError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Native management listener is unavailable")
    }
}

impl std::error::Error for TransportError {}

fn parse_api_response(api: &str, method: &str, response: HttpResponse) -> Result<Value> {
    let result = parse_json(&response.body).map_err(|_| {
        anyhow!(
            "Native API returned invalid JSON: {api}.{method} HTTP {}",
            response.status
        )
    })?;
    if response.status != 200 || !result.is_object() || result["success"].as_bool() != Some(true) {
        // json11 int_value() truncates a JSON floating-point error code to int.
        let code = result["error"]["code"]
            .as_f64()
            .map(|code| (code as i32).to_string())
            .unwrap_or_else(|| "unknown".into());
        bail!("Native API configuration failed: {api} code={code}");
    }
    Ok(result["data"].clone())
}

fn request(
    api: &str,
    version: i32,
    method: &str,
    parameters: Headers,
    authentication: &Headers,
) -> Result<Value> {
    let mut fields = vec![
        ("api".into(), api.into()),
        ("version".into(), version.to_string()),
        ("method".into(), method.into()),
    ];
    fields.extend(parameters);
    let query = form_encode(authentication);
    let path = if query.is_empty() {
        "/webapi/entry.cgi".into()
    } else {
        format!("/webapi/entry.cgi?{query}")
    };
    let response = http_request(
        "POST",
        &path,
        &form_encode(&fields),
        &vec![
            (
                "Content-Type".into(),
                "application/x-www-form-urlencoded".into(),
            ),
            ("User-Agent".into(), "Cloud Sync fnOS configuration".into()),
        ],
        15132,
        20,
    )
    .map_err(|_| TransportError)?;
    parse_api_response(api, method, response)
}

fn write_password(path: &Path, password: &str) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .mode(0o600)
        .open(path)
        .context("Unable to create private SSO credential handoff")?;
    let written = file.write_all(password.as_bytes()).is_ok() && file.sync_all().is_ok();
    // Close explicitly: the original handoff also treats a close error as a
    // failed write and removes the newly created file.
    let closed = unsafe { libc::close(file.into_raw_fd()) } == 0;
    if !written || !closed {
        let _ = fs::remove_file(path);
        bail!("Unable to write private SSO credential handoff");
    }
    Ok(())
}

fn volume_name(path: &str) -> bool {
    let Some(digits) = path.strip_prefix("/vol") else {
        return false;
    };
    matches!(digits.as_bytes().first(), Some(b'1'..=b'9'))
        && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// Preserve fnOS logical `/volN` paths even when tests supply a discovery root.
pub fn discover_shares(
    table: &Value,
    accounts: &BTreeMap<String, String>,
    discovery_root: &Path,
) -> Result<Value> {
    let all_mounts = mounts(table)?;
    let mut result = Map::new();
    for mount in all_mounts {
        let volume = mount["target"].as_str().unwrap_or_default();
        let filesystem = mount["fstype"].as_str().unwrap_or_default();
        if !volume_name(volume) || !matches!(filesystem, "btrfs" | "ext4" | "xfs") {
            continue;
        }
        ensure!(
            mount["uuid"].as_str().is_some_and(|uuid| !uuid.is_empty()),
            "fnOS data volume has no filesystem UUID"
        );
        let physical_volume = discovery_root.join(&volume[1..]);
        let mut children = fs::read_dir(physical_volume)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        children.sort();
        for child in children {
            let status = fs::symlink_metadata(&child)?;
            if status.is_symlink() || !status.is_dir() {
                continue;
            }
            let Some(leaf) = child.file_name().and_then(|leaf| leaf.to_str()) else {
                // Non-UTF-8 names cannot match any original ASCII alias rule.
                continue;
            };
            let mut name = match leaf {
                "@team" => "team".to_owned(),
                "@appshare" => "apps".to_owned(),
                _ => String::new(),
            };
            if !leaf.is_empty() && leaf.bytes().all(|byte| byte.is_ascii_digit()) {
                if let Some(account) = accounts.get(leaf) {
                    name = format!(
                        "user-{}",
                        if safe_name(account, 16) {
                            account
                        } else {
                            leaf
                        }
                    );
                }
            }
            if name.is_empty() {
                continue;
            }
            let source = format!("{volume}/{leaf}");
            let mut nested = Map::new();
            for entry in all_mounts {
                let target = entry["target"].as_str().unwrap_or_default();
                if target.starts_with(&format!("{source}/")) {
                    nested.insert(
                        target[source.len()..].into(),
                        json!([entry["uuid"], entry["fsroot"]]),
                    );
                }
            }
            let alias = format!("{}-{name}", &volume[1..]);
            ensure!(!result.contains_key(&alias), "Duplicate fnOS storage alias");
            result.insert(
                alias,
                json!({"path": source, "uuid": mount["uuid"], "nested": nested}),
            );
        }
    }
    Ok(Value::Object(result))
}

pub fn validate_previous_shares(current: &Value, previous: &Value) -> Result<()> {
    let (Some(current), Some(previous)) = (current.as_object(), previous.as_object()) else {
        bail!("Invalid saved fnOS storage mapping");
    };
    for (name, mapping) in previous {
        ensure!(
            current
                .get(name)
                .is_some_and(|entry| json_equal(entry, mapping)),
            "A previously registered fnOS directory or data volume is missing or has changed"
        );
    }
    Ok(())
}

fn contains_dot_component(path: &Path) -> bool {
    // Rust's Path::components omits interior '.' components. Test the original
    // bytes to retain C++ path == path.lexically_normal() validation instead.
    path.as_os_str()
        .as_bytes()
        .split(|byte| *byte == b'/')
        .any(|component| component == b"." || component == b"..")
}

fn non_root_trailing_separator(path: &Path) -> bool {
    let bytes = path.as_os_str().as_bytes();
    bytes.ends_with(b"/") && bytes.iter().any(|byte| *byte != b'/')
}

pub fn require_safe_directory(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && !contains_dot_component(path),
        "The fnOS directory changed before it could be attached"
    );
    // C++ path comparison preserves a final empty filename; Rust's Path
    // comparison removes it. canonical() removes the final slash in either.
    ensure!(
        fs::canonicalize(path)? == path
            && !non_root_trailing_separator(path)
            && fs::metadata(path)?.is_dir(),
        "The fnOS directory changed before it could be attached"
    );
    Ok(())
}

pub fn remount_options(current_options: &str) -> String {
    let mut result = "remount,bind,nosuid,nodev,noexec".to_owned();
    if current_options.split(',').any(|option| option == "ro") {
        result.push_str(",ro");
    }
    result
}

pub fn validate_submounts(table: &Value, target: &Path) -> Result<()> {
    let entries = mounts(table)?;
    ensure!(
        !entries.is_empty(),
        "Bind mount was not found in the mount table"
    );
    let target = target.to_string_lossy();
    let prefix = format!("{target}/");
    let mut includes_root = false;
    for entry in entries {
        let path = entry["target"].as_str().unwrap_or_default();
        ensure!(
            entry["vfs-options"].is_string()
                && !contains_dot_component(Path::new(path))
                && (path == target || path.starts_with(&prefix)),
            "Unexpected filesystem in recursive mount result"
        );
        includes_root |= path == target;
    }
    ensure!(includes_root, "Recursive mount result omitted its root");
    Ok(())
}

fn absolute_normal(path: &Path) -> Result<PathBuf> {
    ensure!(
        !path.as_os_str().is_empty(),
        "Cannot make an empty path absolute"
    );
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let last = absolute
        .as_os_str()
        .as_bytes()
        .split(|byte| *byte == b'/')
        .rfind(|component| !component.is_empty());
    let trailing =
        absolute.as_os_str().as_bytes().ends_with(b"/") || matches!(last, Some(b"." | b".."));
    let mut normal = PathBuf::from("/");
    for component in absolute.components() {
        match component {
            Component::Normal(part) => normal.push(part),
            Component::ParentDir => {
                normal.pop();
            }
            _ => {}
        }
    }
    if normal != Path::new("/") && trailing {
        normal.push("");
    }
    Ok(normal)
}

fn json_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| json_equal(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    right.get(key).is_some_and(|other| json_equal(value, other))
                })
        }
        _ => left == right,
    }
}

fn json_number(number: &serde_json::Number) -> String {
    if let Some(integer) = number
        .as_i64()
        .filter(|integer| i32::try_from(*integer).is_ok())
    {
        return integer.to_string();
    }
    // json11 parses other numbers as double and emits %.17g. Rust's default
    // shortest float display differs, so preserve the 17-significant-digit
    // decimal/exponent selection without a printf dependency.
    let value = number.as_f64().expect("JSON number is finite");
    if value == 0.0 {
        return if value.is_sign_negative() { "-0" } else { "0" }.into();
    }
    let scientific = format!("{:.16e}", value.abs());
    let (mantissa, exponent) = scientific.split_once('e').expect("scientific float format");
    let exponent = exponent.parse::<i32>().expect("scientific exponent");
    let digits = mantissa.replace('.', "");
    let digits = digits.trim_end_matches('0');
    let mut result = if value.is_sign_negative() { "-" } else { "" }.to_owned();
    if !(-4..17).contains(&exponent) {
        result.push_str(&digits[..1]);
        if digits.len() > 1 {
            result.push('.');
            result.push_str(&digits[1..]);
        }
        result.push_str(&format!(
            "e{}{:02}",
            if exponent < 0 { '-' } else { '+' },
            exponent.unsigned_abs()
        ));
    } else if exponent < 0 {
        result.push_str("0.");
        result.push_str(&"0".repeat((-exponent - 1) as usize));
        result.push_str(digits);
    } else {
        let point = exponent as usize + 1;
        if digits.len() <= point {
            result.push_str(digits);
            result.push_str(&"0".repeat(point - digits.len()));
        } else {
            result.push_str(&digits[..point]);
            result.push('.');
            result.push_str(&digits[point..]);
        }
    }
    result
}

/// Retain json11's persisted JSON and WebAPI parameter byte format: sorted
/// object keys, one space after separators, and escaped U+2028/U+2029. These
/// payloads contain strings, booleans, arrays and objects in the normal runtime.
pub fn json_dump(value: &Value) -> String {
    match value {
        Value::Array(values) => format!(
            "[{}]",
            values.iter().map(json_dump).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(values) => {
            let mut entries = values.iter().collect::<Vec<_>>();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            format!(
                "{{{}}}",
                entries
                    .into_iter()
                    .map(|(key, value)| format!(
                        "{}: {}",
                        json_dump(&Value::String(key.clone())),
                        json_dump(value)
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        Value::String(value) => serde_json::to_string(value)
            .expect("JSON strings serialize")
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029"),
        Value::Number(number) => json_number(number),
        _ => value.to_string(),
    }
}

fn retry_login(mut login: impl FnMut() -> Result<Value>, mut sleep: impl FnMut()) -> Result<Value> {
    for attempt in 0..50 {
        match login() {
            Ok(session) => return Ok(session),
            Err(error) if error.downcast_ref::<TransportError>().is_some() => {
                if attempt != 49 {
                    sleep();
                }
            }
            Err(error) => return Err(error),
        }
    }
    bail!("Native management listener did not become ready")
}

fn copy_share_database(source: &Path, destination: &Path) -> Result<()> {
    // std::filesystem::copy_file without overwrite_options rejects an existing
    // destination. Preserve that contract if a competing creator wins the race.
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(source)?;
    let metadata = input.metadata()?;
    ensure!(
        metadata.is_file(),
        "Share database backup source is not a regular file"
    );
    let mode = metadata.mode();
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(destination)?;
    std::io::copy(&mut input, &mut output)?;
    fs::set_permissions(destination, fs::Permissions::from_mode(0o600))
        .context("Unable to protect the original share database backup")?;
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) if error.kind() == ErrorKind::IsADirectory => {
            fs::remove_dir(path).map_err(Into::into)
        }
        Err(error) => Err(error.into()),
    }
}

pub fn configure_main(args: &[String]) -> Result<i32> {
    ensure!(
        args.len() == 4,
        "Usage: cloudsync-native configure ROOT STATE SHARE"
    );
    ensure!(
        unsafe { libc::geteuid() } == 0,
        "Configuration requires the fnOS application service user"
    );
    let root = absolute_normal(Path::new(&args[1]))?;
    let state = absolute_normal(Path::new(&args[2]))?;
    let app_share = absolute_normal(Path::new(&args[3]))?;
    require_safe_directory(&root)?;
    require_safe_directory(&state)?;
    require_safe_directory(&app_share)?;
    ensure!(
        owner_uid(&state.join("owner")).is_some(),
        "Cloud Sync owner file must identify a current fnOS administrator"
    );
    std::env::set_current_dir(root.join("run"))?;

    let accounts = host_accounts();
    let shares = discover_shares(&mount_table()?, &accounts, Path::new("/"))?;
    let previous_path = state.join("fnos-storage.json");
    let has_previous = previous_path.try_exists()?;
    if has_previous {
        validate_previous_shares(
            &shares,
            &parse_json(&read_file(&previous_path, FILE_LIMIT)?)?,
        )?;
    }

    let password = format!("Aa1!{}", random_token(32)?);
    if internal_account(&root)?.is_empty() {
        native(
            &root,
            &arguments(&[
                "/usr/syno/sbin/synouser",
                "--add",
                APPLICATION_ACCOUNT,
                &password,
                "Cloud Sync administrator",
                "0",
                "",
                "0",
            ]),
            true,
        )?;
    } else {
        native(
            &root,
            &arguments(&[
                "/usr/syno/sbin/synouser",
                "--setpw",
                APPLICATION_ACCOUNT,
                &password,
            ]),
            true,
        )?;
    }
    native(
        &root,
        &arguments(&[
            "/usr/syno/sbin/synogroup",
            "--memberadd",
            "administrators",
            APPLICATION_ACCOUNT,
        ]),
        false,
    )?;
    let group = native(
        &root,
        &arguments(&["/usr/syno/sbin/synogroup", "--get", "administrators"]),
        true,
    )?;
    let member_marker = format!("[{APPLICATION_ACCOUNT}]");
    ensure!(
        group
            .output
            .windows(member_marker.len())
            .any(|part| part == member_marker.as_bytes()),
        "Native application administrator membership failed"
    );

    let database = root.join("usr/syno/etc/synoshare.db");
    let backup = state.join("synoshare.before-fnos-storage.db");
    if !database.try_exists()? {
        native(
            &root,
            &arguments(&["/usr/syno/bin/cloudsync-share-init"]),
            true,
        )?;
    } else if !has_previous && !backup.try_exists()? {
        copy_share_database(&database, &backup)?;
    }
    let account = internal_account(&root)?;
    ensure!(
        !account.is_empty(),
        "Native application account was not created"
    );
    let data = app_share.join("data");
    if !data.try_exists()? {
        let path = c_path(&data)?;
        ensure!(
            unsafe { libc::mkdir(path.as_ptr(), 0o750) } == 0,
            "Unable to create application data directory"
        );
        let uid = identity_number(&account[2])?;
        let gid = identity_number(&account[3])?;
        ensure!(
            unsafe { libc::chown(path.as_ptr(), uid, gid) } == 0,
            "Unable to set the new application directory owner"
        );
    }

    // Keep the original second inspection before exposing any host data.
    let refreshed = discover_shares(&mount_table()?, &accounts, Path::new("/"))?;
    ensure!(
        json_equal(&refreshed, &shares),
        "fnOS storage topology changed during configuration"
    );
    mount_share(&data, &register_share(&root, "data")?)?;
    let mut targets = BTreeMap::new();
    let shares_object = shares
        .as_object()
        .expect("discover_shares returns an object");
    for name in shares_object.keys() {
        targets.insert(name, register_share(&root, name)?);
    }
    for (name, share) in shares_object {
        mount_share(
            Path::new(share["path"].as_str().unwrap_or_default()),
            &targets[name],
        )?;
    }
    write_atomic(&previous_path, &format!("{}\n", json_dump(&shares)), 0o600)?;
    println!("fnos_data_roots_ready={}", shares_object.len());

    let session = retry_login(
        || {
            request(
                "SYNO.API.Auth",
                6,
                "login",
                vec![
                    ("account".into(), APPLICATION_ACCOUNT.into()),
                    ("passwd".into(), password.clone()),
                    ("session".into(), "webui".into()),
                    ("format".into(), "sid".into()),
                    ("enable_syno_token".into(), "yes".into()),
                ],
                &vec![],
            )
        },
        || std::thread::sleep(Duration::from_millis(100)),
    )?;
    ensure!(
        session["sid"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
            && session["synotoken"]
                .as_str()
                .is_some_and(|value| !value.is_empty()),
        "Native authentication response omitted session credentials"
    );
    let authentication = vec![
        ("_sid".into(), session["sid"].as_str().unwrap().into()),
        (
            "SynoToken".into(),
            session["synotoken"].as_str().unwrap().into(),
        ),
    ];
    let logout = || {
        if request("SYNO.API.Auth", 6, "logout", vec![], &authentication).is_err() {
            eprintln!("Native bootstrap session logout did not return success.");
        }
    };
    let configured = (|| -> Result<()> {
        let rules = ["SYNO.Desktop", "SYNO.SDS.DSCloudSync.Instance"]
            .into_iter()
            .map(|app| {
                json!({
                    "entity_type": "user",
                    "entity_name": APPLICATION_ACCOUNT,
                    "app_id": app,
                    "allow_ip": ["0.0.0.0/0", "::/0"]
                })
            })
            .collect::<Vec<_>>();
        request(
            "SYNO.Core.AppPriv.Rule",
            1,
            "set",
            vec![("rules".into(), json_dump(&Value::Array(rules)))],
            &authentication,
        )?;
        request(
            "SYNO.Core.QuickStart.Info",
            1,
            "hide_welcome",
            vec![("welcome_upgrade_step".into(), "false".into())],
            &authentication,
        )?;
        Ok(())
    })();
    logout();
    configured?;
    write_password(&root.join("run/.cloudsync-sso-password"), &password)?;
    remove_if_present(&state.join("bootstrap.password"))?;
    remove_if_present(&state.join("bootstrap.password.pending"))?;
    println!("native_application_account_and_share_ready=yes");
    Ok(0)
}

#[cfg(test)]
mod tests;

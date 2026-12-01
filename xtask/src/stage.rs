//! Rust translation of the original compatibility staging builder.
//!
//! This intentionally preserves the complete original selected DSM surface and
//! the complete Cloud Sync package. No static pruning or provider substitution
//! is performed. fnpack and actual fnOS installation are separate validation.

#[path = "ui.rs"]
mod ui;

use anyhow::{bail, ensure, Context, Result};
use flate2::{read::GzDecoder, Compression, GzBuilder};
use lzma_rust2::XzReader;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{symlink, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

const BASELINE: &str = "96d529af900b3635c31fc247c800071205477a34";
const VENDOR_PREFIX: &str = "var/packages/CloudSync/target";

// Observed digests of the verified official input archive members, retained
// from the original locally extracted SPK/PAT/QuickConnect inputs. These are
// member-content pins, not a claim that Rust reimplemented Synology signing.
const INPUTS: &[(&str, &str)] = &[
    (
        "dsm73/pat/hda1.tgz",
        "df1fa16580ed79c502f3b81954d8cd168e36e022aaa6cc8b33e66ac11e605ecc",
    ),
    (
        "spk-2721/meta/INFO",
        "18e2ebdee94d1f630474e2d5e99cab3b9b7538cc5a2266a1b27f21e30e0eaa46",
    ),
    (
        "spk-2721/meta/package.tgz",
        "6a992b2c2b0e36256841dbcf8e4152d291b566cbbec3e02151f83cd8c47565b4",
    ),
    (
        "spk-2721/meta/scripts/start-stop-status",
        "65a62b211c701385b1953642b87346b52f8b05c0d0ebceedfb9b436d0f2e6b14",
    ),
    (
        "fnos-vendor-relay/spk/package.tgz",
        "1683596270f63bbd8f08033e1c931cf8c831c18359a67e1aa599d3963b65b159",
    ),
];

const PREFIXES: &[&str] = &[
    "usr/syno/synoman/scripts/",
    "usr/syno/synoman/synoSDSjslib/",
    "usr/syno/synoman/webman/texts/",
    "usr/syno/synoman/webman/resources/",
    "usr/syno/synoman/webman/desktop/",
    "usr/syno/synoman/webman/sds/",
    "usr/syno/synoman/webman/taskbar/",
    "usr/syno/synoman/webman/entry/",
    "usr/syno/synoman/webman/login/",
    "usr/syno/synoman/webman/unsupported-browsers/",
    "usr/syno/synoman/webman/modules/",
    "usr/lib/security/",
    "usr/lib/nss_syno/",
    "etc.defaults/pam.d/",
    "usr/share/icu/64.2/",
    "usr/syno/etc.defaults/user.data.conf/",
];

const RELAY_NAMES: &[&str] = &[
    "usr/syno/lib/libsynorelayd.so",
    "usr/syno/lib/libsynorelayd.so.7",
    "usr/syno/lib/libsynorelayd.so.7.2",
];

const HOOKS: &[&str] = &[
    "main",
    "install_init",
    "install_callback",
    "config_init",
    "config_callback",
    "upgrade_init",
    "upgrade_callback",
    "uninstall_init",
    "uninstall_callback",
];

#[derive(Clone, Debug)]
struct OriginalMetadata {
    uid: u64,
    gid: u64,
    mtime: u64,
}

fn hash_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn hash_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0; 128 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn write_json(path: &Path, data: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(data)?;
    bytes.push(b'\n');
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(path)?;
    file.write_all(&bytes)?;
    Ok(())
}

fn members() -> BTreeSet<String> {
    let mut result: BTreeSet<String> = [
        "bin",
        "sbin",
        "lib",
        "lib64",
        "usr/lib64",
        "etc.defaults/VERSION",
        "etc.defaults/nginx/scgi_params",
        "etc.defaults/nginx/mime.types",
        "etc.defaults/synopackageslimit.conf",
        "etc.defaults/ssl/certs/ca-certificates.crt",
        "usr/share/uap-cpp/regexes.yaml",
        "usr/lib/samba/libreplace-samba4.so",
        "etc.defaults/passwd",
        "etc.defaults/group",
        "etc.defaults/group_desc",
        "etc.defaults/shadow",
        "etc.defaults/nsswitch.conf",
        "etc.defaults/synouser.conf",
        "etc.defaults/synoinfo.conf",
        "usr/syno/etc.defaults/user.data.conf",
        "usr/syno/etc.defaults/webapi/scope",
        "usr/syno/etc.defaults/www/DSM.json",
        "usr/syno/etc.defaults/synocached/synocached.default.conf",
        "usr/syno/lib/systemd/scripts/syno-local-auth-rebuild.sh",
        "usr/syno/lib/systemd/scripts/before-dsm-ready.sh",
        "usr/lib/tmpfiles.d/run-synosdk.conf",
        "usr/lib/tmpfiles.d/run-synosdk-lock.conf",
        "usr/syno/synoman/webapi/dsm.auth",
        "usr/syno/synoman/webapi/webui.auth",
        "usr/syno/synoman/webapi/lib.def",
        "usr/syno/synoman/webapi/entry.cgi",
        "usr/sbin/btrfs",
        "usr/syno/synoman/webman/desktop.html",
        "usr/syno/synoman/webman/favicon.ico",
        "usr/syno/synoman/webman/safari_pin_icon.svg",
        "usr/syno/synoman/webman/login.cgi",
        "usr/syno/synoman/webman/modules/login.cgi",
        "usr/syno/synosdk/texts/enu/events",
        "usr/syno/synoman/webman/pingpong.cgi",
        "usr/syno/synoman/webman/authenticate.cgi",
        "usr/syno/sbin/synoscgi_socket.js",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    for name in [
        "sh",
        "bash",
        "mkdir",
        "chmod",
        "chown",
        "sed",
        "openssl-3",
        "redis-server",
        "nginx",
        "get_key_value",
        "logger",
        "synonode",
    ] {
        result.insert(format!("usr/bin/{name}"));
    }
    for name in [
        "synosetkeyvalue",
        "synofileutil",
        "synobootseq",
        "cgi-keygen",
        "synotokenmgr",
        "synotaskmgr",
        "synoacltool",
        "synopkg",
        "synopingpong",
    ] {
        result.insert(format!("usr/syno/bin/{name}"));
    }
    for name in [
        "synocgid",
        "synocgitool",
        "synoscgi",
        "synouser",
        "synogroup",
        "synoshare",
        "synoappconfigcache",
        "synoplugind",
        "synopersonalupdater",
    ] {
        result.insert(format!("usr/syno/sbin/{name}"));
    }
    for name in [
        "SYNO.API.Info",
        "SYNO.API.Auth",
        "SYNO.API.Encryption",
        "SYNO.Core.AppPriv",
        "SYNO.Core.Desktop",
        "SYNO.Core.FileHandle",
        "SYNO.Core.Package",
        "SYNO.Core.QuickStart",
        "SYNO.Core.Share",
    ] {
        result.insert(format!("usr/syno/synoman/webapi/{name}.lib"));
        result.insert(format!("usr/syno/synoman/webapi/lib/{name}.so"));
    }
    for name in [
        "SYNO.Core.File.lib",
        "lib/webapi_file.so",
        "SYNO.Entry.Request.lib",
        "lib/webapi_entry_polling.so",
    ] {
        result.insert(format!("usr/syno/synoman/webapi/{name}"));
    }
    result
}

fn selected_dsm(name: &str, explicit: &BTreeSet<String>) -> bool {
    let library = name
        .strip_prefix("usr/lib/")
        .is_some_and(|tail| !tail.contains('/') && tail.contains(".so"));
    explicit.contains(name) || library || PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

fn normalized_relative(path: &Path) -> Result<PathBuf> {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(name) => result.push(name),
            _ => bail!("unsafe archive member path: {}", path.display()),
        }
    }
    Ok(result)
}

fn open_archive(path: &Path) -> Result<tar::Archive<Box<dyn Read>>> {
    let mut file = File::open(path)?;
    let mut magic = [0; 6];
    file.read_exact(&mut magic)?;
    file.seek(SeekFrom::Start(0))?;
    let reader: Box<dyn Read> = if magic == [0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00] {
        Box::new(XzReader::new_mem_limit(
            BufReader::new(file),
            true,
            512 * 1024,
        ))
    } else if magic[..2] == [0x1f, 0x8b] {
        Box::new(GzDecoder::new(BufReader::new(file)))
    } else {
        Box::new(BufReader::new(file))
    };
    let mut archive = tar::Archive::new(reader);
    archive.set_preserve_permissions(true);
    archive.set_preserve_ownerships(false);
    Ok(archive)
}

fn extract(
    archive_path: &Path,
    destination: &Path,
    root_prefix: &Path,
    ownership: &mut BTreeMap<PathBuf, OriginalMetadata>,
    choose: impl Fn(&str) -> bool,
) -> Result<BTreeSet<String>> {
    let mut archive = open_archive(archive_path)?;
    let mut found = BTreeSet::new();
    for item in archive.entries()? {
        let mut entry = item?;
        let path = normalized_relative(&entry.path()?)?;
        let name = path
            .to_str()
            .context("vendor archive path is not valid UTF-8")?;
        if !choose(name) {
            continue;
        }
        let kind = entry.header().entry_type();
        ensure!(
            kind.is_file() || kind.is_dir() || kind.is_symlink() || kind.is_hard_link(),
            "unsupported vendor archive member type: {name}"
        );
        let metadata = OriginalMetadata {
            uid: entry.header().uid()?,
            gid: entry.header().gid()?,
            mtime: entry.header().mtime()?,
        };
        ensure!(
            entry.unpack_in(destination)?,
            "archive member was not safely extracted: {name}"
        );
        ownership.insert(root_prefix.join(&path), metadata);
        found.insert(name.to_owned());
    }
    Ok(found)
}

fn walk(root: &Path) -> Result<Vec<PathBuf>> {
    fn append(directory: &Path, result: &mut Vec<PathBuf>) -> Result<()> {
        let mut children: Vec<_> = fs::read_dir(directory)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<_>>()?;
        children.sort();
        for path in children {
            let metadata = fs::symlink_metadata(&path)?;
            result.push(path.clone());
            if metadata.is_dir() {
                append(&path, result)?;
            }
        }
        Ok(())
    }
    let mut result = Vec::new();
    append(root, &mut result)?;
    Ok(result)
}

fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    for path in walk(source)? {
        let target = destination.join(path.strip_prefix(source)?);
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            fs::create_dir_all(&target)?;
        } else if metadata.file_type().is_symlink() {
            symlink(fs::read_link(&path)?, &target)?;
        } else if metadata.is_file() {
            fs::create_dir_all(target.parent().context("template file has no parent")?)?;
            fs::copy(&path, &target)?;
            fs::set_permissions(
                &target,
                fs::Permissions::from_mode(metadata.mode() & 0o7777),
            )?;
        } else {
            bail!("unsupported package template file: {}", path.display());
        }
    }
    Ok(())
}

fn verify_elf(path: &Path, require_production: bool) -> Result<Value> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && metadata.len() < 256 * 1024 * 1024,
        "expected bounded ELF executable"
    );
    let bytes = fs::read(path)?;
    ensure!(
        bytes.len() >= 64
            && &bytes[..4] == b"\x7fELF"
            && bytes[4] == 2
            && bytes[5] == 1
            && bytes[6] == 1,
        "expected little-endian ELF64 executable: {}",
        path.display()
    );
    let machine = u16::from_le_bytes([bytes[18], bytes[19]]);
    ensure!(
        machine == 183,
        "staging requires an AArch64 Linux executable"
    );
    let kind = u16::from_le_bytes([bytes[16], bytes[17]]);
    ensure!(
        kind == 2 || kind == 3,
        "ELF must be executable or position independent executable"
    );
    if require_production {
        ensure!(
            bytes
                .windows(b"CLOUDSYNC_PORT_PROFILE=production".len())
                .any(|part| part == b"CLOUDSYNC_PORT_PROFILE=production"),
            "native binary is missing the production build marker"
        );
        ensure!(
            !bytes
                .windows(b"CLOUDSYNC_PORT_PROFILE=gateway-test-sandbox".len())
                .any(|part| part == b"CLOUDSYNC_PORT_PROFILE=gateway-test-sandbox"),
            "refusing test-sandbox host executable"
        );
    }
    Ok(
        json!({"elf_class":64,"machine":machine,"size_bytes":bytes.len(),"sha256":hash_bytes(&bytes),
        "production_marker_required":require_production,"scope":"ELF header and build profile checks; full dependency closure audit is separate"}),
    )
}

fn inventory_files(root: &Path) -> Result<BTreeMap<String, Value>> {
    let mut inventory = BTreeMap::new();
    for path in walk(root)? {
        let relative = path
            .strip_prefix(root)?
            .to_str()
            .context("non-UTF8 vendor path")?
            .to_owned();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_file() {
            inventory.insert(
                relative,
                json!({"type":"file","sha256":hash_file(&path)?,"size":metadata.len()}),
            );
        } else if metadata.file_type().is_symlink() {
            inventory.insert(
                relative,
                json!({"type":"symlink","target":fs::read_link(&path)?.to_string_lossy()}),
            );
        }
    }
    Ok(inventory)
}

fn provider_default_array(script: &Path) -> Result<String> {
    let script = fs::read_to_string(script)?;
    let marker = "WizardDefaultClientArray=";
    ensure!(
        script.matches(marker).count() == 1,
        "unexpected provider array declaration"
    );
    let tail = script
        .split_once(marker)
        .context("missing provider catalog")?
        .1;
    let array = tail
        .split_once(';')
        .context("unterminated provider array")?
        .0;
    let parsed: Value = serde_json::from_str(array)?;
    ensure!(parsed.is_array(), "provider catalog must be an array");
    Ok(array.to_owned())
}

fn normalize_permissions(root: &Path, package: &Path) -> Result<()> {
    for path in walk(root)? {
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        } else if !metadata.file_type().is_symlink()
            && (path.starts_with(root.join("usr")) || path.starts_with(root.join(VENDOR_PREFIX)))
        {
            let mode = metadata.mode() & 0o7777;
            fs::set_permissions(
                &path,
                fs::Permissions::from_mode(
                    mode | 0o444 | if mode & 0o111 != 0 { 0o111 } else { 0 },
                ),
            )?;
        }
    }
    fs::set_permissions(root, fs::Permissions::from_mode(0o755))?;
    fs::set_permissions(root.join("tmp"), fs::Permissions::from_mode(0o1777))?;
    for path in walk(package)? {
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir()
            || path
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name == "cmd")
            || path.extension().is_some_and(|suffix| suffix == "sh")
        {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

fn install_lifecycle_hooks(package: &Path, host: &Path) -> Result<()> {
    let directory = package.join("cmd");
    fs::create_dir_all(&directory)?;
    // fnOS documents shell lifecycle hooks. Keep only the platform adapter in
    // shell and dispatch every hook into the same Rust implementation. The
    // sidecar lives next to the hooks so install_init and upgrade_init do not
    // depend on a new target/ binary already being installed.
    let sidecar = directory.join("cloudsync-hook");
    if fs::symlink_metadata(&sidecar).is_ok() {
        fs::remove_file(&sidecar)?;
    }
    fs::hard_link(host, &sidecar)?;
    for hook in HOOKS {
        let target = directory.join(hook);
        if fs::symlink_metadata(&target).is_ok() {
            fs::remove_file(&target)?;
        }
        fs::write(
            &target,
            format!(
                "#!/bin/bash\nexec -a {hook} \"$(dirname -- \"${{BASH_SOURCE[0]}}\")/cloudsync-hook\" \"$@\"\n"
            ),
        )?;
        fs::set_permissions(target, fs::Permissions::from_mode(0o755))?;
    }
    let documentation = directory.join("README.md");
    if documentation.is_file() {
        fs::remove_file(documentation)?;
    }
    Ok(())
}

fn read_staged_file(path: &Path, metadata: &fs::Metadata) -> Result<File> {
    match File::open(path) {
        Ok(file) => Ok(file),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            // The official PAT contains etc.defaults/shadow with mode 0000.
            // The old builder read it as root. For this non-root builder, grant
            // owner-read only on our disposable copy, acquire a descriptor,
            // and immediately restore the exact staged mode. The tar header
            // and final staged tree retain the original permissions.
            let original_mode = metadata.mode() & 0o7777;
            fs::set_permissions(path, fs::Permissions::from_mode(original_mode | 0o400))?;
            let opened = File::open(path);
            fs::set_permissions(path, fs::Permissions::from_mode(original_mode))?;
            opened.with_context(|| format!("cannot read staged vendor file {}", path.display()))
        }
        Err(error) => {
            Err(error).with_context(|| format!("cannot read staged file {}", path.display()))
        }
    }
}

struct ReadableStaging {
    changed: Vec<(PathBuf, u32)>,
}

impl ReadableStaging {
    fn new(root: &Path) -> Result<Self> {
        let mut guard = Self {
            changed: Vec::new(),
        };
        for path in walk(root)? {
            let metadata = fs::symlink_metadata(&path)?;
            let mode = metadata.mode() & 0o7777;
            if metadata.is_file() && mode & 0o400 == 0 {
                fs::set_permissions(&path, fs::Permissions::from_mode(mode | 0o400))?;
                guard.changed.push((path, mode));
            }
        }
        Ok(guard)
    }

    fn restore(mut self, root: &Path) -> Result<Vec<Value>> {
        let mut changed = Vec::new();
        for (path, mode) in self.changed.iter().rev() {
            fs::set_permissions(path, fs::Permissions::from_mode(*mode))?;
            changed.push(json!({"path":path.strip_prefix(root)?.to_string_lossy(),"original_mode":format!("{mode:04o}"),"restored":true}));
        }
        self.changed.clear();
        Ok(changed)
    }
}

impl Drop for ReadableStaging {
    fn drop(&mut self) {
        for (path, mode) in self.changed.iter().rev() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(*mode));
        }
    }
}

fn audit_staged_root(root: &Path, profile: &Path) -> Result<Value> {
    // The audit remains read-only and rejects unreadable files. Grant temporary
    // owner-read only in our new staged tree so every file can be classified;
    // RAII restores the original modes even if validation returns an error.
    let readable = ReadableStaging::new(root)?;
    let audited = crate::vendor_audit::audit(root, profile);
    let restored = readable.restore(root)?;
    let mut report = audited?;
    report["staging_temporary_owner_read"] = json!(restored);
    report["staging_permissions_restored_before_archiving"] = json!(true);
    Ok(report)
}

fn package_rootfs(
    root: &Path,
    archive_path: &Path,
    ownership: &BTreeMap<PathBuf, OriginalMetadata>,
) -> Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(archive_path)?;
    let encoder = GzBuilder::new().mtime(0).write(file, Compression::new(3));
    let mut archive = tar::Builder::new(encoder);
    let mut files = vec![root.to_path_buf()];
    files.extend(walk(root)?);
    let mut hard_links: BTreeMap<(u64, u64), PathBuf> = BTreeMap::new();
    for file in files {
        let relative = file.strip_prefix(root)?;
        let name = if relative.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            PathBuf::from(".").join(relative)
        };
        let metadata = fs::symlink_metadata(&file)?;
        let original = ownership.get(relative);
        let mut header = tar::Header::new_gnu();
        header.set_mode(metadata.mode() & 0o7777);
        header.set_uid(original.map_or(0, |metadata| metadata.uid));
        header.set_gid(original.map_or(0, |metadata| metadata.gid));
        header.set_mtime(original.map_or(0, |metadata| metadata.mtime));
        if metadata.is_dir() {
            header.set_entry_type(tar::EntryType::Directory);
            header.set_size(0);
            archive.append_data(&mut header, &name, std::io::empty())?;
        } else if metadata.file_type().is_symlink() {
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            archive.append_link(&mut header, &name, fs::read_link(&file)?)?;
        } else if metadata.is_file() {
            let identity = (metadata.dev(), metadata.ino());
            if let Some(first) = hard_links.get(&identity) {
                header.set_entry_type(tar::EntryType::Link);
                header.set_size(0);
                archive.append_link(&mut header, &name, first)?;
            } else {
                header.set_entry_type(tar::EntryType::Regular);
                header.set_size(metadata.len());
                archive.append_data(&mut header, &name, read_staged_file(&file, &metadata)?)?;
                hard_links.insert(identity, name);
            }
        } else {
            bail!("unsupported staged filesystem node: {}", file.display());
        }
    }
    archive.into_inner()?.finish()?.sync_all()?;
    Ok(())
}

/// Create a new compatibility package tree without invoking Python, a C/C++
/// compiler, fnpack, chroot, mount, systemd or any vendor executable.
pub fn stage(
    repo: &Path,
    inputs: &Path,
    native_binary: &Path,
    helper_binary: &Path,
    output: &Path,
) -> Result<Value> {
    ensure!(
        fs::symlink_metadata(output)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
        "build output must not already exist: {}",
        output.display()
    );
    let native_info = verify_elf(native_binary, true)?;
    let helper_info = verify_elf(helper_binary, false)?;
    let mut input_hashes = BTreeMap::new();
    for &(name, expected) in INPUTS {
        let actual = hash_file(&inputs.join(name))
            .with_context(|| format!("prepare verified vendor input {name}"))?;
        ensure!(
            actual == expected,
            "vendor member checksum mismatch: {name}"
        );
        input_hashes.insert(name, actual);
    }
    let mut official_downloads = BTreeMap::new();
    for (name, expected) in [
        (
            "CloudSync-armv8-2.7.3-2721.spk",
            "97da239d3ed6c2439bf49815668a4df2e5a9a0e45702bd175fbb6b1bf9182f59",
        ),
        (
            "DSM_DS223_86009.pat",
            "7f8bd35b2b37873c17fa0f7294b295599d6c368a4847b47652a2ee556cac7a3f",
        ),
    ] {
        let path = inputs.join("downloads").join(name);
        if path.exists() {
            let actual = hash_file(&path)?;
            ensure!(
                actual == expected,
                "official input checksum mismatch: {name}"
            );
            official_downloads.insert(name, actual);
        }
    }
    fs::create_dir(output)?;
    let package = output.join("cloudsync-native");
    let root = output.join("rootfs");
    copy_tree(&repo.join("fnos/cloudsync-native"), &package)?;
    fs::create_dir(&root)?;
    let host = package.join("app/cloudsync-native");
    fs::copy(native_binary, &host)?;
    fs::set_permissions(&host, fs::Permissions::from_mode(0o755))?;
    install_lifecycle_hooks(&package, &host)?;

    let explicit = members();
    let mut ownership = BTreeMap::new();
    let found = extract(
        &inputs.join("dsm73/pat/hda1.tgz"),
        &root,
        Path::new(""),
        &mut ownership,
        |name| selected_dsm(name, &explicit),
    )?;
    let missing: Vec<_> = explicit.difference(&found).collect();
    ensure!(
        missing.is_empty(),
        "missing required vendor members: {missing:?}"
    );
    let vendor = root.join("var/packages/CloudSync");
    let target = vendor.join("target");
    fs::create_dir_all(&target)?;
    fs::copy(inputs.join("spk-2721/meta/INFO"), vendor.join("INFO"))?;
    fs::create_dir(vendor.join("scripts"))?;
    fs::copy(
        inputs.join("spk-2721/meta/scripts/start-stop-status"),
        vendor.join("scripts/start-stop-status"),
    )?;
    fs::set_permissions(
        vendor.join("scripts/start-stop-status"),
        fs::Permissions::from_mode(0o755),
    )?;
    extract(
        &inputs.join("spk-2721/meta/package.tgz"),
        &target,
        Path::new(VENDOR_PREFIX),
        &mut ownership,
        |_| true,
    )?;
    let before = inventory_files(&target)?;
    let providers_before = provider_default_array(&target.join("app/dscs_package.js"))?;
    let entry_patch = ui::patch_cloudsync_standalone(&target.join("app"))?;
    let chooser_patch = ui::patch_file_chooser(&root, &target.join("app"))?;
    write_json(&output.join("standalone-entry.json"), &entry_patch)?;
    write_json(&output.join("file-chooser-patches.json"), &chooser_patch)?;
    fs::create_dir(vendor.join("etc"))?;
    symlink("/tmp/cloudsync-package", vendor.join("tmp"))?;
    fs::copy(
        target.join("etc/setting.conf"),
        vendor.join("etc/setting.conf"),
    )?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(vendor.join("enabled"))?;
    for name in ["dev", "proc", "run", "tmp", "etc", "var/log", "volume1"] {
        fs::create_dir_all(root.join(name))?;
    }
    symlink("../run", root.join("var/run"))?;
    symlink(
        "entry.cgi",
        root.join("usr/syno/synoman/webapi/encryption.cgi"),
    )?;
    let relay_found = extract(
        &inputs.join("fnos-vendor-relay/spk/package.tgz"),
        &root,
        Path::new(""),
        &mut ownership,
        |name| RELAY_NAMES.contains(&name),
    )?;
    ensure!(
        RELAY_NAMES.iter().all(|name| relay_found.contains(*name)),
        "missing original QuickConnect relay members"
    );
    symlink(
        "../syno/lib/libsynorelayd.so.7",
        root.join("usr/lib/libsynorelayd.so.7"),
    )?;
    let mut helper_source = None;
    for name in [
        "usr/syno/synoman/cloudsync-entry.cgi",
        "usr/syno/bin/cloudsync-share-init",
        "usr/bin/systemctl",
    ] {
        let path = root.join(name);
        if let Some(source) = &helper_source {
            fs::hard_link(source, &path)?;
        } else {
            fs::copy(helper_binary, &path)?;
            helper_source = Some(path.clone());
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        ownership.remove(Path::new(name));
    }
    normalize_permissions(&root, &package)?;
    let after = inventory_files(&target)?;
    ensure!(
        before.len() == after.len(),
        "unexpected change in Cloud Sync vendor file count"
    );
    let permitted_changes = [
        "app/config",
        "app/config.gz",
        "app/dscs_package.js",
        "app/dscs_package.js.gz",
    ];
    let mut changed = Vec::new();
    for (name, original) in &before {
        let current = after
            .get(name)
            .with_context(|| format!("vendor file was removed: {name}"))?;
        if current != original {
            ensure!(
                permitted_changes.contains(&name.as_str()),
                "unexpected vendor business file modification: {name}"
            );
            changed.push(name.clone());
        }
    }
    let providers_after = provider_default_array(&target.join("app/dscs_package.js"))?;
    ensure!(
        providers_before == providers_after,
        "vendor provider catalog changed"
    );
    let api: Value = serde_json::from_slice(&fs::read(target.join("lib/SYNO.CloudSync.lib"))?)?;
    let api_methods = api["SYNO.CloudSync"]["methods"]["1"]
        .as_array()
        .context("missing original Cloud Sync API declaration")?;
    ensure!(
        api_methods.len() == 61,
        "unexpected original Cloud Sync API method count"
    );
    let preserved = json!({
        "vendor_file_count":before.len(),"all_original_files_present":true,"changed_vendor_files":changed,
        "permitted_changes":permitted_changes,"provider_default_array_before":serde_json::from_str::<Value>(&providers_before)?,
        "provider_default_array_after":serde_json::from_str::<Value>(&providers_after)?,"provider_default_array_unchanged":true,
        "cloudsync_api_method_count":api_methods.len(),"before":before,"after":after,
        "scope":"Byte hashes prove retained assets outside the existing entry/FileChooser patches; runtime behavior remains unverified on fnOS."
    });
    write_json(&output.join("vendor-preservation.json"), &preserved)?;
    write_json(
        &output.join("vendor-members.json"),
        &serde_json::to_value(&found)?,
    )?;
    let dependency_report =
        audit_staged_root(&root, &repo.join("docs/evidence/dependency-profile.json"))?;
    write_json(&output.join("dependency-report.json"), &dependency_report)?;
    ensure!(
        dependency_report["passed"] == true,
        "runtime ELF closure is incomplete; inspect dependency-report.json before packaging"
    );
    let icons = target.join("app/images");
    fs::create_dir_all(package.join("app/ui/images"))?;
    for size in [64, 256] {
        fs::copy(
            icons.join(format!("CloudSync_{size}.png")),
            package.join(format!("app/ui/images/icon_{size}.png")),
        )?;
    }
    fs::copy(icons.join("CloudSync_64.png"), package.join("ICON.PNG"))?;
    fs::copy(
        icons.join("CloudSync_256.png"),
        package.join("ICON_256.PNG"),
    )?;
    let rootfs_archive = package.join("app/rootfs.tar.gz");
    package_rootfs(&root, &rootfs_archive, &ownership)?;
    let checksum = hash_file(&rootfs_archive)?;
    fs::write(
        package.join("app/rootfs.sha256"),
        format!("{checksum}  rootfs.tar.gz\n"),
    )?;
    let report = json!({
        "base_commit":BASELINE,"profile":"compatibility-preserve-all-original-selected-members",
        "extracted_inputs_sha256":input_hashes,"official_archives_verified_when_present":official_downloads,
        "native_binary":native_info,"compatibility_helper":helper_info,"package":package.to_string_lossy(),
        "rootfs":root.to_string_lossy(),"rootfs_archive_sha256":checksum,"rootfs_archive_size":fs::metadata(&rootfs_archive)?.len(),
        "original_dsm_member_count":found.len(),"dsm_explicit_members":explicit,"dsm_prefixes":PREFIXES,
        "vendor_business_files_removed":0,"cloudsync_api_methods":61,
        "provider_catalog_changed":false,"static_pruning_performed":false,"fnos_cmd_entries_are_native_hardlinks":false,
        "fnos_cmd_adapter":"nine generated two-line bash exec adapters with fixed hook names; all hook behavior dispatches to Rust",
        "fnos_cmd_shell_adapter_count":HOOKS.len(),"fnos_cmd_rust_sidecar":"cmd/cloudsync-hook",
        "fnos_cmd_sidecar_hardlinked_to_app_host":true,"fnos_cmd_sidecar_sha256":native_info["sha256"],
        "vendor_ownership_restored_in_archive":true,"fpk_built":false,"validated_on_fnos":false,
        "dependency_closure_validated":true,"dependency_report":"dependency-report.json",
        "vendor_backend_translated_to_rust":false,
        "vendor_services_retained":["synoplugind","synotokenmgr","synocgid","synotaskmgr","redis-server","synoscgi","synonode","nginx","cloud-sync-starter","syno-cloud-syncd"],
        "limitations":["fnpack has not run.","Original vendor ELF and system libraries remain required.","The ELF closure gate verifies static dependencies and explicit dynamic roots; arbitrary runtime-computed loads and symbol ABI behavior require target validation.","No runtime, cloud-account, upgrade or UI validation on fnOS is implied."]
    });
    write_json(&output.join("build-inputs.json"), &report)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_keeps_original_services_libraries_and_frontend() {
        let explicit = members();
        assert_eq!(explicit.len(), 93);
        assert_eq!(PREFIXES.len(), 16);
        for name in [
            "usr/bin/synonode",
            "usr/bin/redis-server",
            "usr/syno/sbin/synoscgi_socket.js",
            "usr/syno/sbin/synopersonalupdater",
            "usr/lib/samba/libreplace-samba4.so",
            "usr/syno/synoman/webapi/lib/webapi_file.so",
            "usr/syno/synoman/webman/modules/FileChooser/FileChooser.js",
            "usr/syno/synoman/webman/desktop/desktop.js",
            "usr/lib/libsynocore.so.7",
            "usr/lib/security/pam_syno.so",
        ] {
            assert!(selected_dsm(name, &explicit), "{name}");
        }
        assert!(!selected_dsm(
            "usr/lib/unrelated-subdirectory/libother.so",
            &explicit
        ));
        assert!(!selected_dsm("etc/shadow", &explicit));
        assert!(normalized_relative(Path::new("../../outside")).is_err());
        assert!(normalized_relative(Path::new("/absolute")).is_err());
    }

    #[test]
    fn archive_restores_original_ownership_and_preserves_links() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("payload"), b"same vendor bytes").unwrap();
        fs::hard_link(root.join("payload"), root.join("second")).unwrap();
        fs::write(root.join("private-default"), b"factory defaults").unwrap();
        fs::set_permissions(
            root.join("private-default"),
            fs::Permissions::from_mode(0o0),
        )
        .unwrap();
        symlink("/usr/lib/vendor.so", root.join("link")).unwrap();
        let mut owners = BTreeMap::new();
        owners.insert(
            PathBuf::from("payload"),
            OriginalMetadata {
                uid: 1024,
                gid: 100,
                mtime: 42,
            },
        );
        owners.insert(
            PathBuf::from("second"),
            OriginalMetadata {
                uid: 1024,
                gid: 100,
                mtime: 42,
            },
        );
        let output = temp.path().join("rootfs.tar.gz");
        package_rootfs(&root, &output, &owners).unwrap();
        assert_eq!(
            fs::metadata(root.join("private-default")).unwrap().mode() & 0o7777,
            0
        );
        let mut archive = open_archive(&output).unwrap();
        let mut found = BTreeMap::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let name = normalized_relative(&entry.path().unwrap()).unwrap();
            if name == Path::new("private-default") {
                assert_eq!(entry.header().mode().unwrap(), 0);
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes).unwrap();
                assert_eq!(bytes, b"factory defaults");
            }
            found.insert(
                name,
                (
                    entry.header().uid().unwrap(),
                    entry.header().gid().unwrap(),
                    entry.header().entry_type(),
                ),
            );
        }
        assert_eq!(found[Path::new("payload")].0, 1024);
        assert_eq!(found[Path::new("payload")].1, 100);
        assert!(found[Path::new("second")].2.is_hard_link());
        assert!(found[Path::new("link")].2.is_symlink());
    }

    #[test]
    fn production_profile_and_architecture_are_both_required() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("native");
        let mut elf = vec![0_u8; 64];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[6] = 1;
        elf[16] = 3;
        elf[18] = 183;
        elf.extend_from_slice(b"CLOUDSYNC_PORT_PROFILE=production");
        fs::write(&file, &elf).unwrap();
        assert!(verify_elf(&file, true).is_ok());
        elf.extend_from_slice(b"CLOUDSYNC_PORT_PROFILE=gateway-test-sandbox");
        fs::write(&file, &elf).unwrap();
        assert!(verify_elf(&file, true).is_err());
        elf[18] = 62;
        fs::write(&file, &elf).unwrap();
        assert!(verify_elf(&file, false).is_err());
    }

    #[test]
    fn temporary_audit_readability_restores_modes_on_error() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("private-default");
        fs::write(&path, b"factory defaults").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o0)).unwrap();
        let result = audit_staged_root(
            temporary.path(),
            &temporary.path().join("missing-profile.json"),
        );
        assert!(result.is_err());
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o0);
        {
            let _guard = ReadableStaging::new(temporary.path()).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"factory defaults");
        }
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o0);
    }

    #[test]
    fn generated_platform_hooks_preserve_arguments_and_exit_status() {
        let temporary = tempfile::tempdir().unwrap();
        let package = temporary.path().join("package with spaces");
        fs::create_dir_all(package.join("app")).unwrap();
        let host = package.join("app/cloudsync-native");
        // /bin/sh acts only as an argv/exit-code observer. The production
        // sidecar is separately verified to be the AArch64 Rust host ELF.
        fs::copy("/bin/sh", &host).unwrap();
        fs::set_permissions(&host, fs::Permissions::from_mode(0o755)).unwrap();
        install_lifecycle_hooks(&package, &host).unwrap();
        assert_eq!(
            fs::metadata(&host).unwrap().ino(),
            fs::metadata(package.join("cmd/cloudsync-hook"))
                .unwrap()
                .ino()
        );
        for hook in HOOKS {
            let path = package.join("cmd").join(hook);
            assert_eq!(fs::read_to_string(path).unwrap().lines().count(), 2);
        }
        let output = std::process::Command::new("/bin/bash")
            .current_dir(package.join("cmd"))
            .args([
                "main",
                "-c",
                "printf '%s\\n' \"$0\" \"$@\"; exit 42",
                "argument-zero",
                "has space",
                "'literal quotes'",
                "$not_expanded",
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(42));
        assert_eq!(
            output.stdout,
            b"argument-zero\nhas space\n'literal quotes'\n$not_expanded\n"
        );
        let output = std::process::Command::new("/bin/bash")
            .arg(package.join("cmd/install_init"))
            .args(["-c", "printf '%s' \"$0\""])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"install_init");
    }
}

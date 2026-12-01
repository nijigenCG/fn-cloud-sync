mod sdk;
mod stage;
mod vendor_audit;
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use zip::write::SimpleFileOptions;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const SOURCE_PREFIX: &str = concat!("fn-cloud-sync-native-", env!("CARGO_PKG_VERSION"), "/");
const BASE_COMMIT: &str = "96d529af900b3635c31fc247c800071205477a34";

#[derive(Serialize)]
struct FileRecord {
    path: String,
    size: u64,
    sha256: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn digest(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut sha = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        sha.update(&buffer[..n]);
    }
    Ok(hex(&sha.finalize()))
}

fn excluded(relative: &Path) -> bool {
    let text = relative.to_string_lossy();
    relative.components().any(|part| {
        let name = part.as_os_str().to_string_lossy();
        matches!(
            name.as_ref(),
            ".git"
                | "target"
                | ".tmp"
                | ".state"
                | ".artifacts"
                | "dist"
                | "build"
                | "node_modules"
                | "downloads"
                | "vendor"
                | "__pycache__"
                | ".DS_Store"
                | "state"
                | "secrets"
                | "credentials.json"
                | "tokens.json"
                | "access-token"
                | "admin-token"
                | "api-token"
                | "local-token"
                | "master-key"
                | "catalog.sealed"
                | "events.jsonl"
                | "events.previous.jsonl"
                | "service.lock"
                | "run.lock"
                | "baseline.json"
                | "journal.json"
                | "endpoint-identities.json"
                | "owner"
        ) || name == ".env"
            || name.starts_with(".env.")
            || name.starts_with(".write-")
            || name.starts_with(".cloudsync-tmp-")
            || name.starts_with(".cloudsync-recovery-")
            || name
                .strip_prefix("run-")
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            || name
                .strip_suffix(".json")
                .is_some_and(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
    }) || [
        ".zip",
        ".fpk",
        ".spk",
        ".pat",
        ".tgz",
        ".txz",
        ".tar",
        ".sqlite",
        ".sqlite3",
        ".db",
        ".key",
        ".pem",
        ".p12",
        ".log",
        ".sealed",
        ".journal.json",
    ]
    .iter()
    .any(|suffix| text.ends_with(suffix))
        || text == "SOURCE_MANIFEST.json"
}

fn files_under(root: &Path) -> Result<Vec<PathBuf>> {
    fn visit(root: &Path, directory: &Path, output: &mut Vec<PathBuf>) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let relative = path.strip_prefix(root)?;
            if excluded(relative) {
                continue;
            }
            let meta = fs::symlink_metadata(&path)?;
            ensure!(
                !meta.file_type().is_symlink(),
                "source archive rejects symbolic link: {}",
                relative.display()
            );
            if meta.is_dir() {
                visit(root, &path, output)?;
            } else if meta.is_file() {
                output.push(relative.to_path_buf());
            } else {
                bail!(
                    "source archive rejects special file: {}",
                    relative.display()
                );
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    visit(root, root, &mut files)?;
    files.sort();
    Ok(files)
}

fn allowed_frontend(path: &str) -> bool {
    path.starts_with("fnos/cloudsync-native/app/")
        || path.starts_with("web/")
        || path.starts_with("ui/")
        || path.starts_with("crates/app/web/")
        || path.starts_with("crates/app/ui/")
}

fn audit_sources(root: &Path) -> Result<Value> {
    ensure!(
        root.join("Cargo.toml").is_file(),
        "source root has no Cargo.toml"
    );
    let files = files_under(root)?;
    let mut violations = Vec::new();
    let mut reference_text_fixtures = Vec::new();
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for relative in &files {
        let path = relative.to_string_lossy();
        let extension = relative.extension().and_then(|x| x.to_str()).unwrap_or("");
        // Original C++/Shell probes and decompiler output are retained as
        // non-executable text evidence. List this exception explicitly rather
        // than treating a reference fixture as an active application program.
        let reference_text = extension == "txt"
            && (path.starts_with("tests/fixtures/") || path.starts_with("docs/evidence/"));
        if reference_text {
            reference_text_fixtures.push(path.to_string());
        }
        *counts.entry(extension.into()).or_default() += 1;
        if [
            "c", "cpp", "cc", "cxx", "h", "hpp", "py", "sh", "bash", "mjs", "node", "so", "a", "o",
            "dll", "exe",
        ]
        .contains(&extension)
            || (["js", "ts", "jsx", "tsx"].contains(&extension) && !allowed_frontend(&path))
        {
            violations.push(format!("non-Rust backend/build source: {path}"));
        }
        let mut prefix = [0u8; 32];
        let count = File::open(root.join(relative))?.read(&mut prefix)?;
        if prefix[..count].starts_with(b"\x7fELF")
            || (!reference_text
                && (prefix[..count].starts_with(b"#! /bin/")
                    || prefix[..count].starts_with(b"#!/bin/")
                    || prefix[..count].starts_with(b"#!/usr/bin/")))
        {
            violations.push(format!("binary or interpreter entry in source: {path}"));
        }
    }
    Ok(
        json!({"schema_version":1,"scope":"active project source/build files; generated runtime and private data excluded", "source_files":files.len(), "extensions":counts, "reference_text_fixtures":reference_text_fixtures,"reference_fixture_policy":"Listed .txt evidence may contain original C/C++/Shell probes; it is not an executable product entry or part of the normal Cargo build. ELF payloads remain forbidden even in evidence.", "violations":violations, "passed":violations.is_empty(),"complete_runtime_is_pure_rust":false}),
    )
}

fn cargo_audit(root: &Path, target: Option<&str>) -> Result<Value> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .current_dir(root)
        .args(["metadata", "--locked", "--offline", "--format-version=1"]);
    if let Some(target) = target {
        command.args(["--filter-platform", target]);
    }
    let output = command.output().context("run Cargo dependency metadata")?;
    ensure!(
        output.status.success(),
        "Cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let data: Value = serde_json::from_slice(&output.stdout)?;
    // Metadata resolution can include optional packages whose feature is not
    // built (notably rustls-webpki's ring edge). Cargo tree applies the workspace
    // feature resolver to the selected target. Do not audit Cargo.lock presence
    // as if it proved an active dependency.
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut tree_command = Command::new(cargo);
    tree_command.current_dir(root).args([
        "tree",
        "--workspace",
        "--locked",
        "--offline",
        "--prefix",
        "none",
        "--format",
        "{p}|{f}",
    ]);
    if let Some(target) = target {
        tree_command.args(["--target", target]);
    }
    let tree_output = tree_command
        .output()
        .context("run active Cargo dependency tree")?;
    ensure!(
        tree_output.status.success(),
        "Cargo tree failed: {}",
        String::from_utf8_lossy(&tree_output.stderr)
    );
    let tree_text = std::str::from_utf8(&tree_output.stdout)?;
    let mut active = BTreeSet::new();
    let mut features = std::collections::BTreeMap::new();
    for line in tree_text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let (package, enabled) = line
            .split_once('|')
            .context("unexpected cargo tree output")?;
        let mut fields = package.split_whitespace();
        let name = fields.next().context("Cargo tree package has no name")?;
        let version = fields
            .next()
            .context("Cargo tree package has no version")?
            .strip_prefix('v')
            .context("Cargo tree package version is malformed")?;
        active.insert((name, version));
        features.insert((name, version), enabled.trim_end_matches(" (*)"));
    }
    let blocked = [
        "ring",
        "aws-lc-rs",
        "aws-lc-sys",
        "openssl",
        "openssl-sys",
        "libsqlite3-sys",
        "zstd-sys",
        "bzip2-sys",
        "curl-sys",
        "libz-sys",
        "lzma-sys",
        "jemalloc-sys",
        "mimalloc-sys",
        "cc",
        "cmake",
    ];
    let mut packages = Vec::new();
    let mut violations = Vec::new();
    let mut system_bindings = Vec::new();
    for package in data["packages"]
        .as_array()
        .context("missing Cargo packages")?
    {
        let name = package["name"].as_str().unwrap_or("");
        let version = package["version"].as_str().unwrap_or("");
        if !active.contains(&(name, version)) {
            continue;
        }
        if blocked.contains(&name) {
            violations.push(format!("forbidden native-code dependency: {name}"));
        }
        if matches!(
            name,
            "libc" | "linux-raw-sys" | "windows-sys" | "windows-link"
        ) {
            system_bindings.push(name);
        }
        packages.push(json!({"name":name,"version":package["version"],"features":features.get(&(name,version)),"license":package["license"],"source":package["source"]}));
    }
    packages.sort_by_key(|item| item["name"].as_str().unwrap_or("").to_owned());
    Ok(
        json!({"schema_version":1,"target_filter":target,"selection":"cargo tree --workspace --locked --offline; metadata supplies package licenses and origins","packages":packages,"system_abi_bindings":system_bindings,"blocked_native_dependencies":violations,"passed":violations.is_empty(),
        "limits":["Checks the resolved Cargo graph against an explicit native-code deny list; this is not a full source-language proof for every dependency.","Rust standard library and OS syscall/ABI bindings are required platform interfaces.","TLS provider security status and real cloud account behavior need separate validation."]}),
    )
}

fn source_zip(root: &Path, output: &Path) -> Result<Value> {
    let audit = audit_sources(root)?;
    ensure!(
        audit["passed"] == true,
        "source audit failed: {}",
        audit["violations"]
    );
    let files = files_under(root)?;
    ensure!(!files.is_empty(), "empty source tree");
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .context("create new source ZIP (existing files are preserved)")?;
    let result = (|| {
        let mut zip = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(6))
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(0o644);
        let mut manifest = Vec::new();
        for relative in &files {
            let path = relative
                .to_str()
                .context("non-UTF8 source filename")?
                .replace('\\', "/");
            ensure!(
                !path.starts_with('/')
                    && !path.split('/').any(|p| p == "..")
                    && !path.bytes().any(|c| c < 0x20),
                "unsafe source filename"
            );
            let source = root.join(relative);
            let size = source.metadata()?.len();
            ensure!(
                size <= 64 * 1024 * 1024,
                "unexpected large source file: {path}"
            );
            let before = digest(&source)?;
            zip.start_file(format!("{SOURCE_PREFIX}{path}"), options)?;
            std::io::copy(&mut File::open(&source)?, &mut zip)?;
            ensure!(
                digest(&source)? == before && source.metadata()?.len() == size,
                "source changed while packaging: {path}"
            );
            manifest.push(FileRecord {
                path,
                size,
                sha256: before,
            });
        }
        zip.start_file(format!("{SOURCE_PREFIX}SOURCE_MANIFEST.json"), options)?;
        zip.write_all(&serde_json::to_vec_pretty(&json!({"schema_version":1,"version":VERSION,"upstream_commit":BASE_COMMIT,"files":manifest}))?)?;
        zip.finish()?.sync_all()?;
        Ok(
            json!({"file":output,"size":output.metadata()?.len(),"sha256":digest(output)?,"content_files":files.len(),"archive_members":files.len()+1}),
        )
    })();
    if result.is_err() {
        let _ = fs::remove_file(output);
    }
    result
}

fn verify_source_bytes(bytes: &[u8]) -> Result<usize> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    ensure!(archive.len() <= 100_000, "too many source archive members");
    let mut names = BTreeSet::new();
    for index in 0..archive.len() {
        let file = archive.by_index(index)?;
        ensure!(
            file.name().starts_with(SOURCE_PREFIX) && names.insert(file.name().to_owned()),
            "unexpected or repeated source archive path"
        );
        ensure!(
            file.enclosed_name().is_some()
                && !file.is_dir()
                && file.unix_mode().is_none_or(|m| m & 0o170000 != 0o120000),
            "unsafe source archive entry"
        );
        ensure!(
            file.size() <= 64 * 1024 * 1024,
            "source archive member too large"
        );
    }
    let mut manifest = Vec::new();
    archive
        .by_name(&format!("{SOURCE_PREFIX}SOURCE_MANIFEST.json"))?
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut manifest)?;
    ensure!(
        manifest.len() <= 4 * 1024 * 1024,
        "source manifest too large"
    );
    let manifest: Value = serde_json::from_slice(&manifest)?;
    ensure!(
        manifest["upstream_commit"] == BASE_COMMIT,
        "source archive upstream revision mismatch"
    );
    let files = manifest["files"]
        .as_array()
        .context("source manifest file list missing")?;
    ensure!(
        files.len() + 1 == archive.len(),
        "source manifest member count mismatch"
    );
    let mut checked = BTreeSet::new();
    let mut total = 0u64;
    for entry in files {
        let relative = entry["path"]
            .as_str()
            .context("manifest filename missing")?;
        ensure!(
            !relative.is_empty()
                && !relative.starts_with('/')
                && !relative.split('/').any(|p| p == "..")
                && checked.insert(relative),
            "unsafe or repeated manifest path"
        );
        let mut source = archive.by_name(&format!("{SOURCE_PREFIX}{relative}"))?;
        ensure!(
            entry["size"].as_u64() == Some(source.size()),
            "manifest file size mismatch"
        );
        total = total
            .checked_add(source.size())
            .context("source total size overflow")?;
        ensure!(
            total <= 256 * 1024 * 1024,
            "source archive expanded size exceeds limit"
        );
        let mut hash = Sha256::new();
        let mut buffer = [0u8; 65536];
        loop {
            let n = source.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        ensure!(
            entry["sha256"] == hex(&hash.finalize()),
            "source manifest digest mismatch for {relative}"
        );
    }
    Ok(files.len())
}

fn delivery_zip(
    source: &Path,
    requirements: &Path,
    handover: &Path,
    validation: &Path,
    output: &Path,
) -> Result<Value> {
    let source_name = source
        .file_name()
        .and_then(|s| s.to_str())
        .context("source ZIP needs a UTF-8 filename")?;
    ensure!(
        source_name.ends_with(".zip") && !source_name.bytes().any(|b| b < 0x20 || b == b'\\'),
        "invalid source archive filename"
    );
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    for (name, path, limit) in [
        (source_name, source, 64u64 * 1024 * 1024),
        ("REQUIREMENTS.md", requirements, 8 * 1024 * 1024),
        ("HANDOVER.md", handover, 8 * 1024 * 1024),
        ("VALIDATION.md", validation, 8 * 1024 * 1024),
    ] {
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_file() && !metadata.file_type().is_symlink() && metadata.len() <= limit,
            "delivery input must be a bounded regular file"
        );
        let mut bytes = Vec::new();
        File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= limit,
            "delivery input exceeds size bound"
        );
        if name != source_name {
            std::str::from_utf8(&bytes).context("delivery document must be UTF-8")?;
        }
        entries.push((name.into(), bytes));
    }
    let source_members = verify_source_bytes(&entries[0].1)?;
    let readme = format!("# Cloud Sync 原业务保留 · Rust 适配层移植交付包\n\n版本：{VERSION}\n上游提交：{BASE_COMMIT}\n\n请阅读 REQUIREMENTS.md 了解目标与验收门槛，阅读 VALIDATION.md 核对实际执行结果，再按 HANDOVER.md 继续开发。\n\n`{source_name}` 是完整源码包，包含 Cargo.lock、Rust 程序、必要静态前端、测试和文档。源码 ZIP 内的 SOURCE_MANIFEST.json 已在生成本交付包时逐文件校验。SHA256SUMS 给出外层各文件摘要。\n\n当前为保留原厂业务的 Rust 宿主移植版。全部服务商继续通过原厂组件执行；原厂组件尚未全部翻译为 Rust。实机安装、云端与性能验收状态以 VALIDATION.md 为准。\n");
    entries.push(("README.md".into(), readme.into_bytes()));
    let records: Vec<_> = entries
        .iter()
        .map(|(path, bytes)| FileRecord {
            path: path.clone(),
            size: bytes.len() as u64,
            sha256: hex(&Sha256::digest(bytes)),
        })
        .collect();
    let mut manifest = serde_json::to_vec_pretty(
        &json!({"schema_version":1,"version":VERSION,"upstream_commit":BASE_COMMIT,"source_content_files_verified":source_members,"files":records}),
    )?;
    manifest.push(b'\n');
    entries.push(("DELIVERY_MANIFEST.json".into(), manifest));
    let sums = entries
        .iter()
        .map(|(path, bytes)| format!("{}  {path}\n", hex(&Sha256::digest(bytes))))
        .collect::<String>();
    entries.push(("SHA256SUMS".into(), sums.into_bytes()));
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .context("create new delivery ZIP (existing files are preserved)")?;
    let result = (|| {
        let mut archive = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(6))
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(0o644);
        for (name, bytes) in &entries {
            archive.start_file(name, options)?;
            archive.write_all(bytes)?;
        }
        archive.finish()?.sync_all()?;
        Ok(
            json!({"file":output,"size":output.metadata()?.len(),"sha256":digest(output)?,"archive_members":entries.len(),"source_content_files_verified":source_members}),
        )
    })();
    if result.is_err() {
        let _ = fs::remove_file(output);
    }
    result
}

fn validate_elf(binary: &Path, architecture: &str) -> Result<()> {
    let mut file = File::open(binary)?;
    let mut header = [0u8; 64];
    file.read_exact(&mut header)?;
    ensure!(
        &header[..4] == b"\x7fELF" && header[4] == 2 && header[5] == 1,
        "expected a 64-bit little-endian ELF binary"
    );
    let machine = u16::from_le_bytes([header[18], header[19]]);
    let expected = match architecture {
        "aarch64" | "arm64" => 183,
        "x86_64" => 62,
        _ => bail!("architecture must be aarch64 or x86_64"),
    };
    ensure!(
        machine == expected,
        "binary architecture does not match requested package target"
    );
    ensure!(
        [2, 3].contains(&u16::from_le_bytes([header[16], header[17]])),
        "ELF is not an executable"
    );
    Ok(())
}

fn elf_audit(binary: &Path, architecture: &str) -> Result<Value> {
    validate_elf(binary, architecture)?;
    ensure!(
        binary.metadata()?.len() <= 128 * 1024 * 1024,
        "ELF audit size limit exceeded"
    );
    let bytes = fs::read(binary)?;
    let range = |offset: usize, size: usize| -> Result<&[u8]> {
        let end = offset.checked_add(size).context("ELF offset overflow")?;
        bytes.get(offset..end).context("ELF section outside file")
    };
    let u16_at =
        |offset: usize| -> Result<u16> { Ok(u16::from_le_bytes(range(offset, 2)?.try_into()?)) };
    let u32_at =
        |offset: usize| -> Result<u32> { Ok(u32::from_le_bytes(range(offset, 4)?.try_into()?)) };
    let u64_at =
        |offset: usize| -> Result<u64> { Ok(u64::from_le_bytes(range(offset, 8)?.try_into()?)) };
    let phoff = usize::try_from(u64_at(32)?)?;
    let entsize = usize::from(u16_at(54)?);
    let count = usize::from(u16_at(56)?);
    ensure!(
        entsize >= 56 && (1..=1024).contains(&count),
        "invalid ELF program headers"
    );
    let mut loads = Vec::new();
    let mut dynamic = None;
    let mut interpreter = None;
    let mut executable_stack = false;
    for i in 0..count {
        let p = phoff
            .checked_add(i.checked_mul(entsize).context("ELF header overflow")?)
            .context("ELF header overflow")?;
        let kind = u32_at(p)?;
        let flags = u32_at(p + 4)?;
        let offset = usize::try_from(u64_at(p + 8)?)?;
        let vaddr = u64_at(p + 16)?;
        let size = usize::try_from(u64_at(p + 32)?)?;
        range(offset, size)?;
        match kind {
            1 => loads.push((vaddr, size as u64, offset)),
            2 => {
                ensure!(dynamic.is_none(), "multiple ELF dynamic tables");
                dynamic = Some((offset, size));
            }
            3 => {
                ensure!(interpreter.is_none(), "multiple ELF interpreters");
                let value = range(offset, size)?;
                ensure!(value.last() == Some(&0), "unterminated ELF interpreter");
                interpreter = Some(std::str::from_utf8(&value[..value.len() - 1])?.to_owned());
            }
            0x6474e551 => executable_stack = flags & 1 != 0,
            _ => (),
        }
    }
    let mut needed_offsets = Vec::new();
    let mut string_va = None;
    let mut string_size = None;
    let mut paths = Vec::new();
    if let Some((offset, size)) = dynamic {
        ensure!(
            size % 16 == 0 && size <= 1024 * 1024,
            "invalid dynamic table"
        );
        for i in (0..size).step_by(16) {
            let kind = u64_at(offset + i)?;
            let value = u64_at(offset + i + 8)?;
            match kind {
                0 => break,
                1 => needed_offsets.push(value),
                5 => string_va = Some(value),
                10 => string_size = Some(value),
                15 | 29 => paths.push((kind, value)),
                _ => (),
            }
        }
    }
    let mut needed = Vec::new();
    let mut runtime_search_paths = Vec::new();
    let mut rpath = Vec::new();
    let mut runpath = Vec::new();
    if !needed_offsets.is_empty() || !paths.is_empty() {
        let va = string_va.context("missing ELF string table")?;
        let size = usize::try_from(string_size.context("missing ELF string table size")?)?;
        let (vaddr, _, offset) = loads
            .iter()
            .find(|(start, len, _)| va >= *start && va - *start < *len)
            .context("unmapped ELF string table")?;
        let start = offset
            .checked_add(usize::try_from(va - vaddr)?)
            .context("ELF string table overflow")?;
        let strings = range(start, size)?;
        let get = |index: u64| -> Result<String> {
            let tail = strings
                .get(usize::try_from(index)?..)
                .context("ELF string offset out of bounds")?;
            let len = tail
                .iter()
                .position(|b| *b == 0)
                .context("unterminated ELF string")?;
            let value = std::str::from_utf8(&tail[..len])?;
            ensure!(
                !value.bytes().any(|b| b < 0x20 || b == 0x7f),
                "control character in ELF string"
            );
            Ok(value.into())
        };
        for index in needed_offsets {
            needed.push(get(index)?);
        }
        for (kind, index) in paths {
            let path = get(index)?;
            if kind == 15 {
                rpath.push(path.clone());
            } else {
                runpath.push(path.clone());
            }
            runtime_search_paths.push(path);
        }
    }
    needed.sort();
    let allowed = [
        "libc.so.6",
        "libm.so.6",
        "libgcc_s.so.1",
        "libpthread.so.0",
        "libdl.so.2",
        "librt.so.1",
        "ld-linux-x86-64.so.2",
        "ld-linux-aarch64.so.1",
    ];
    let mut violations: Vec<String> = needed
        .iter()
        .filter(|name| !allowed.contains(&name.as_str()))
        .map(|name| format!("unexpected runtime shared library: {name}"))
        .collect();
    if executable_stack {
        violations.push("executable stack".into());
    }
    if !runtime_search_paths.is_empty() {
        violations.push("embedded runtime library search path requires review".into());
    }
    Ok(
        json!({"schema_version":1,"architecture":architecture,"binary_sha256":digest(binary)?,"binary_bytes":bytes.len(),"interpreter":interpreter,"direct_needed":needed,"runtime_search_paths":runtime_search_paths,"rpath":rpath,"runpath":runpath,"executable_stack":executable_stack,"violations":violations,"passed":violations.is_empty(),
        "scope":"ELF64 little-endian program headers and DT_NEEDED; static native dependencies are checked separately via active Cargo metadata"}),
    )
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("sdk-extract") if args.len() >= 6 => sdk::extract(Path::new(&args[1]), Path::new(&args[2]), &args[3], &args[4], Path::new(&args[5]), &args[6..])?,
        Some("vendor-audit") if args.len() == 3 => vendor_audit::audit(Path::new(&args[1]), Path::new(&args[2]))?,
        Some("audit-tree") if args.len() == 2 => audit_sources(Path::new(&args[1]))?,
        Some("audit-deps") if (2..=3).contains(&args.len()) => cargo_audit(Path::new(&args[1]), args.get(2).map(String::as_str))?,
        Some("audit-elf") if args.len() == 3 => elf_audit(Path::new(&args[1]), &args[2])?,
        Some("source-zip") if args.len() == 3 => source_zip(Path::new(&args[1]), Path::new(&args[2]))?,
        Some("delivery-zip") if args.len() == 6 => delivery_zip(Path::new(&args[1]), Path::new(&args[2]), Path::new(&args[3]), Path::new(&args[4]), Path::new(&args[5]))?,
        Some("package-stage") if args.len() == 6 => stage::stage(Path::new(&args[1]), Path::new(&args[2]), Path::new(&args[3]), Path::new(&args[4]), Path::new(&args[5]))?,
        _ => bail!("Usage: cloudsync-port-xtask sdk-extract ARCHIVE EMPTY_DIR pat|spk SHA256 SDK_SO [MEMBER...] | vendor-audit ROOT PROFILE | audit-tree ROOT | audit-deps ROOT [TARGET] | audit-elf BINARY aarch64|x86_64 | source-zip ROOT NEW.zip | delivery-zip SOURCE.zip REQUIREMENTS.md HANDOVER.md VALIDATION.md NEW.zip | package-stage ROOT INPUTS HOST_ELF HELPER_ELF NEW_DIR"),
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    if result.get("passed") == Some(&Value::Bool(false)) {
        std::process::exit(2);
    }
    Ok(())
}

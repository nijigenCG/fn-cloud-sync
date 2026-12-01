//! Build the legacy comparison probe outside the source package.
//! The .txt adapter is inert test data and is never part of the application.
//! Usage: cargo run --example parity_reference -- WORK_DIR [LOCAL_UPSTREAM_REPO]
use anyhow::{ensure, Context, Result};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const COMMIT: &str = "96d529af900b3635c31fc247c800071205477a34";
const UPSTREAM: &str = "https://github.com/nijigenCG/fn-cloud-sync.git";
const PROBE: &str = include_str!("../tests/fixtures/reference_probe.cpp.txt");

fn checked(mut command: Command, description: &str) -> Result<Output> {
    let output = command.output().with_context(|| description.to_owned())?;
    ensure!(
        output.status.success(),
        "{description}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output)
}

fn show(repository: &Path, path: &str) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repository)
        .arg("show")
        .arg(format!("{COMMIT}:{path}"));
    Ok(checked(command, "Unable to read fixed upstream reference")?.stdout)
}

fn main() -> Result<()> {
    let args = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    ensure!(
        (1..=2).contains(&args.len()),
        "Usage: parity_reference WORK_DIR [LOCAL_UPSTREAM_REPO]"
    );
    fs::create_dir_all(&args[0])?;
    let work = fs::canonicalize(&args[0])?;
    let repository = if let Some(repository) = args.get(1) {
        fs::canonicalize(repository)?
    } else {
        let repository = work.join("upstream");
        if !repository.exists() {
            let mut clone = Command::new("git");
            clone
                .args(["clone", "--no-checkout", UPSTREAM])
                .arg(&repository);
            checked(clone, "Unable to clone the upstream comparison source")?;
        }
        repository
    };
    let reference = work.join("reference-source");
    let mut sources = BTreeMap::new();
    for path in [
        "src/common.cpp",
        "src/common.hpp",
        "src/configure.cpp",
        "src/configure.hpp",
        "third_party/json11/json11.cpp",
        "third_party/json11/json11.hpp",
    ] {
        let bytes = show(&repository, path)?;
        let destination = reference.join(path);
        fs::create_dir_all(
            destination
                .parent()
                .context("Reference path has no parent")?,
        )?;
        fs::write(destination, &bytes)?;
        sources.insert(path, format!("{:x}", Sha256::digest(bytes)));
    }
    let probe = work.join("configure-parity-probe.cpp");
    fs::write(&probe, PROBE)?;
    let executable = work.join("configure-cpp-probe");
    let compiler = std::env::var_os("CXX").unwrap_or_else(|| "c++".into());
    let mut command = Command::new(&compiler);
    command
        .arg("-I")
        .arg(reference.join("src"))
        .arg("-I")
        .arg(reference.join("third_party/json11"))
        .args(["-O2", "-std=c++17", "-pthread"])
        .arg(&probe)
        .arg(reference.join("src/configure.cpp"))
        .arg(reference.join("src/common.cpp"))
        .arg(reference.join("third_party/json11/json11.cpp"))
        .arg("-o")
        .arg(&executable);
    checked(command, "Unable to compile the original host probe")?;
    let mut version = Command::new(&compiler);
    version.arg("--version");
    let compiler_version = checked(version, "Unable to identify the reference compiler")?;
    let manifest = json!({
        "original_commit":COMMIT,
        "upstream":UPSTREAM,
        "source_sha256":sources,
        "probe_source_sha256":format!("{:x}",Sha256::digest(PROBE.as_bytes())),
        "probe_binary_sha256":format!("{:x}",Sha256::digest(fs::read(&executable)?)),
        "compiler":String::from_utf8_lossy(&compiler_version.stdout),
        "reference_root":reference,
        "probe_binary":executable,
        "scope":"External verification only; no C++ source participates in cargo build of cloudsync-native"
    });
    fs::write(
        work.join("reference-build.json"),
        format!("{}\n", serde_json::to_string_pretty(&manifest)?),
    )?;
    println!("Reference probe: {}", executable.display());
    println!("CLOUDSYNC_REFERENCE_ROOT={}", reference.display());
    Ok(())
}

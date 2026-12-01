//! Run the original and Rust JSONL probes on identical filesystem fixtures.
//! Usage: cargo run --example parity_compare -- OLD_PROBE RUST_PROBE [REPORT]
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn replace_fixture(value: &mut Value, root: &str) {
    match value {
        Value::String(text) => *text = text.replace("$FIXTURE", root),
        Value::Array(values) => values
            .iter_mut()
            .for_each(|value| replace_fixture(value, root)),
        Value::Object(values) => values
            .values_mut()
            .for_each(|value| replace_fixture(value, root)),
        _ => {}
    }
}

fn json_value_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| json_value_equal(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    right
                        .get(key)
                        .is_some_and(|other| json_value_equal(value, other))
                })
        }
        _ => left == right,
    }
}

fn run_probe(executable: &Path, input: &[u8]) -> Result<(Vec<Value>, String)> {
    let mut child = Command::new(executable)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Cannot launch {}", executable.display()))?;
    let mut writer = child.stdin.take().context("Missing probe stdin")?;
    let bytes = input.to_owned();
    let write = std::thread::spawn(move || writer.write_all(&bytes));
    let output = child.wait_with_output()?;
    write
        .join()
        .map_err(|_| anyhow::anyhow!("Probe writer panicked"))??;
    ensure!(
        output.status.success(),
        "Probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let digest = format!("{:x}", Sha256::digest(&output.stdout));
    let mut lines = output
        .stdout
        .split(|byte| *byte == b'\n')
        .collect::<Vec<_>>();
    if lines.last() == Some(&&[][..]) {
        lines.pop();
    }
    // Keep a per-case record when a legacy parser emits invalid UTF-8/JSON;
    // an adapter decoding failure must not hide the remaining comparisons.
    let responses = lines
        .into_iter()
        .map(|line| match serde_json::from_slice::<Value>(line) {
            Ok(value) => value,
            Err(error) => json!({
                "probe_non_json_output_hex": line.iter().map(|byte| format!("{byte:02x}")).collect::<String>(),
                "decode_error": error.to_string()
            }),
        })
        .collect();
    Ok((responses, digest))
}

fn source_hashes(root: &Path) -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    let reference_root = std::env::var_os("CLOUDSYNC_REFERENCE_ROOT").map(PathBuf::from);
    for path in [
        "src/common.cpp",
        "src/common.hpp",
        "src/configure.cpp",
        "src/configure.hpp",
        "third_party/json11/json11.cpp",
        "third_party/json11/json11.hpp",
    ] {
        let bytes = if let Some(reference) = &reference_root {
            fs::read(reference.join(path))
                .with_context(|| format!("Cannot hash reference source {path}"))?
        } else {
            let original = Command::new("git")
                .arg("-C")
                .arg(root)
                .arg("show")
                .arg(format!("96d529af900b3635c31fc247c800071205477a34:{path}"))
                .output()
                .context(
                    "Set CLOUDSYNC_REFERENCE_ROOT to an original checkout when git is unavailable",
                )?;
            ensure!(
                original.status.success(),
                "Set CLOUDSYNC_REFERENCE_ROOT to the original 96d529a checkout"
            );
            original.stdout
        };
        result.insert(
            format!("original/{path}"),
            format!("{:x}", Sha256::digest(bytes)),
        );
    }
    for path in [
        "src/common.rs",
        "src/configure.rs",
        "examples/parity_probe.rs",
        "examples/parity_compare.rs",
        "examples/parity_reference.rs",
        "tests/fixtures/parity_cases.jsonl",
        "tests/fixtures/reference_probe.cpp.txt",
    ] {
        let bytes = fs::read(root.join(path)).with_context(|| format!("Cannot hash {path}"))?;
        result.insert(
            format!("rust/{path}"),
            format!("{:x}", Sha256::digest(bytes)),
        );
    }
    Ok(result)
}

fn main() -> Result<()> {
    let args = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    ensure!(
        (2..=3).contains(&args.len()),
        "Usage: parity_compare OLD_PROBE RUST_PROBE [REPORT]"
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let sources_before = source_hashes(root)?;
    let directory = tempfile::Builder::new()
        .prefix("cloudsync-parity-")
        .tempdir()?;
    for relative in [
        "vol1/@team",
        "vol1/@appshare",
        "vol1/1000",
        "vol1/1001",
        "vol1/1002",
        "vol1/unrelated",
        "vol2/@team",
        "vol01/@team",
        "vol10/@team",
        "paths/real",
    ] {
        fs::create_dir_all(directory.path().join(relative))?;
    }
    fs::write(directory.path().join("vol1/1004"), "regular file")?;
    fs::write(directory.path().join("paths/file"), "regular file")?;
    symlink(
        directory.path().join("vol1/@team"),
        directory.path().join("vol1/1003"),
    )?;
    symlink(
        directory.path().join("paths/real"),
        directory.path().join("paths/link"),
    )?;

    let text = fs::read_to_string(root.join("tests/fixtures/parity_cases.jsonl"))?;
    let cases = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    let mut inputs = Vec::new();
    for case in &cases {
        let mut input = case["input"].clone();
        replace_fixture(
            &mut input,
            directory
                .path()
                .to_str()
                .context("Fixture path is not UTF-8")?,
        );
        serde_json::to_writer(&mut inputs, &input)?;
        inputs.push(b'\n');
    }
    let (original, original_stdout_sha256) = run_probe(&args[0], &inputs)?;
    let (rust, rust_stdout_sha256) = run_probe(&args[1], &inputs)?;
    ensure!(
        original.len() == cases.len() && rust.len() == cases.len(),
        "Probe output count differs from fixture count"
    );
    ensure!(
        sources_before == source_hashes(root)?,
        "Source changed during differential verification; rerun after editing"
    );

    let mut exact_cases = 0;
    let mut exact_matches = 0;
    let mut outcome_cases = 0;
    let mut outcome_matches = 0;
    let mut differences = Vec::new();
    let mut results = Vec::new();
    let mut counts = BTreeMap::<String, usize>::new();
    for (index, case) in cases.iter().enumerate() {
        let before = &original[index];
        let after = &rust[index];
        let exact = json_value_equal(before, after);
        let outcome_only = case["comparison"] == "outcome";
        let matched = if outcome_only {
            outcome_cases += 1;
            let equivalent = before["ok"] == after["ok"]
                && (before["ok"] != true || json_value_equal(&before["value"], &after["value"]));
            outcome_matches += usize::from(equivalent);
            equivalent
        } else {
            exact_cases += 1;
            exact_matches += usize::from(exact);
            exact
        };
        *counts
            .entry(
                case["input"]["operation"]
                    .as_str()
                    .unwrap_or_default()
                    .into(),
            )
            .or_default() += 1;
        let mut result = Map::from_iter([
            ("id".into(), case["id"].clone()),
            ("operation".into(), case["input"]["operation"].clone()),
            (
                "comparison".into(),
                json!(if outcome_only { "outcome" } else { "exact" }),
            ),
            ("matched".into(), json!(matched)),
            ("full_json_value_equal".into(), json!(exact)),
        ]);
        if !exact {
            result.insert("original".into(), before.clone());
            result.insert("rust".into(), after.clone());
            differences.push(Value::Object(result.clone()));
        }
        results.push(Value::Object(result));
    }
    let passed = exact_matches + outcome_matches;
    let failed = cases.len() - passed;
    let report = json!({
        "schema":1,
        "original_commit":"96d529af900b3635c31fc247c800071205477a34",
        "scope":"Original public host common/configure functions against the Rust translation; no vendor cloud-engine execution",
        "comparison_semantics":"Compare parsed JSON using json11 numeric equality (1 equals 1.0); serialized json_dump strings are compared byte-for-byte",
        "cases":cases.len(), "passed":passed, "failed":failed,
        "exact_comparison":{"cases":exact_cases,"matched":exact_matches},
        "outcome_comparison":{"cases":outcome_cases,"matched":outcome_matches},
        "operation_counts":counts,
        "differences":differences,
        "source_sha256":sources_before,
        "probe_binary_sha256":{
            "original":format!("{:x}",Sha256::digest(fs::read(&args[0])?)),
            "rust":format!("{:x}",Sha256::digest(fs::read(&args[1])?))
        },
        "stdout_sha256":{"original":original_stdout_sha256,"rust":rust_stdout_sha256},
        "results":results,
        "limitations":[
            "Only the listed deterministic public host operations are compared.",
            "Outcome-only cases retain and report different platform/parser exception messages.",
            "The vendor Cloud Sync engine, all provider APIs, root mounts and fnOS UI are outside this verification."
        ]
    });
    let destination = args
        .get(2)
        .cloned()
        .unwrap_or_else(|| root.join("docs/evidence/differential-report.json"));
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        &destination,
        format!("{}\n", serde_json::to_string_pretty(&report)?),
    )?;
    println!("Differential host cases: {passed}/{} passed; {failed} failed; {} complete-output differences; {}", cases.len(), report["differences"].as_array().unwrap().len(), destination.display());
    ensure!(failed == 0, "Host differential verification failed");
    Ok(())
}

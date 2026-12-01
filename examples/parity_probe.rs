//! JSONL adapter for differential comparison with the unchanged C++ host.
//! This executable performs no account provisioning, mounts or cloud requests.
use anyhow::{bail, Context, Result};
use cloudsync_native::{common, configure};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::Path;

fn string<'a>(input: &'a Value, name: &str) -> &'a str {
    input[name].as_str().unwrap_or_default()
}

fn evaluate(input: &Value) -> Result<Value> {
    Ok(match string(input, "operation") {
        "url_encode" => json!(common::url_encode(string(input, "value"))),
        "lower_ascii" => json!(common::lower_ascii(string(input, "value"))),
        "form_encode" => {
            let fields = input["fields"]
                .as_array()
                .context("Missing form fields")?
                .iter()
                .map(|field| {
                    (
                        field[0].as_str().unwrap_or_default().to_owned(),
                        field[1].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect::<Vec<_>>();
            json!(common::form_encode(&fields))
        }
        "discover_shares" => {
            let accounts = input["accounts"]
                .as_object()
                .context("Missing account map")?
                .iter()
                .map(|(uid, name)| (uid.clone(), name.as_str().unwrap_or_default().to_owned()))
                .collect::<BTreeMap<_, _>>();
            configure::discover_shares(
                &input["table"],
                &accounts,
                Path::new(string(input, "root")),
            )?
        }
        "validate_previous_shares" => {
            configure::validate_previous_shares(&input["current"], &input["previous"])?;
            json!(true)
        }
        "require_safe_directory" => {
            configure::require_safe_directory(Path::new(string(input, "path")))?;
            json!(true)
        }
        "remount_options" => json!(configure::remount_options(string(input, "value"))),
        "validate_submounts" => {
            configure::validate_submounts(&input["table"], Path::new(string(input, "target")))?;
            json!(true)
        }
        "json_dump" => json!(configure::json_dump(&input["value"])),
        "parse_json" => common::parse_json(string(input, "value"))?,
        operation => bail!("Unknown parity operation: {operation}"),
    })
}

fn main() -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    for line in stdin.lock().lines() {
        let response = match line
            .map_err(Into::into)
            .and_then(|line| common::parse_json(&line))
            .and_then(|input| evaluate(&input))
        {
            Ok(value) => json!({"ok":true,"value":value}),
            Err(error) => json!({"ok":false,"error":error.to_string()}),
        };
        serde_json::to_writer(&mut stdout, &response)?;
        stdout.write_all(b"\n")?;
    }
    stdout.flush()?;
    Ok(())
}

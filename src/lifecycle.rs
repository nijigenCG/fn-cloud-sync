//! Rust translation of the original fnOS `cmd/main` and package hooks.
//! Keep application identity, database/state paths, service unit and vendor
//! lifecycle unchanged during the adaptation-source port.

use anyhow::{bail, ensure, Context, Result};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const UNIT: &str = "cloudsync-native-runtime.service";
const STATE: &str = "/var/lib/cloudsync-native";

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

fn variable(name: &str) -> Result<String> {
    std::env::var(name).with_context(|| format!("{name} must be set by fnOS"))
}

fn share_path(value: &str) -> Result<&str> {
    let share = value.split(':').next().unwrap_or("");
    let volume = share.strip_suffix("/@appshare/CloudSyncNative");
    ensure!(
        volume.is_some_and(|volume| !volume.is_empty()),
        "invalid fnOS CloudSyncNative share path"
    );
    Ok(share)
}

fn remove_file_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn lifecycle_command(args: &[String]) -> Result<Command> {
    let mut inherited_sigpipe: libc::sigaction = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { libc::sigaction(libc::SIGPIPE, std::ptr::null(), &mut inherited_sigpipe) } == 0,
        "cannot read inherited SIGPIPE disposition"
    );
    let mut command = Command::new(args.first().context("empty lifecycle command")?);
    command
        .args(&args[1..])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    unsafe {
        command.pre_exec(move || {
            if libc::sigaction(libc::SIGPIPE, &inherited_sigpipe, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(command)
}

fn run_inherited(args: &[String]) -> Result<i32> {
    // Bash set -e returned the external command's exit code and let its output
    // reach App Center. Do not capture it or convert every failure to exit 1.
    match lifecycle_command(args)?.status() {
        Ok(status) => Ok(status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(127),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Ok(126),
        Err(error) => Err(error.into()),
    }
}

fn capture_stdout(args: &[String]) -> Result<Vec<u8>> {
    // This is the original `$(systemctl show ...)` in the stop condition:
    // stdout is captured, stdin/stderr inherited, and the command status does
    // not determine the comparison. Keep arbitrary output octets and remove
    // only trailing LF bytes, with no additional timeout or size cap.
    let output = match lifecycle_command(args)?.stdout(Stdio::piped()).output() {
        Ok(output) => output.stdout,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            eprintln!("{}: {error}", args[0]);
            Vec::new()
        }
        Err(error) => return Err(error.into()),
    };
    let end = output
        .iter()
        .rposition(|byte| *byte != b'\n')
        .map_or(0, |index| index + 1);
    Ok(output[..end].to_vec())
}

fn trusted_launcher() -> Result<PathBuf> {
    let binary = std::env::current_exe()?;
    let metadata = fs::symlink_metadata(&binary)?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == 0
            && metadata.mode() & 0o022 == 0
            && metadata.mode() & 0o111 != 0,
        "fnOS command executable must be root-owned and unwritable by others"
    );
    for directory in binary.ancestors().skip(1) {
        let metadata = fs::symlink_metadata(directory)?;
        ensure!(
            metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
            "fnOS command directory must be root-owned and unwritable by others"
        );
    }
    Ok(binary)
}

fn start_arguments(
    executable: &str,
    application: &str,
    share: &str,
    package_var: &str,
) -> Vec<String> {
    strings(&[
        "systemd-run",
        &format!("--unit={UNIT}"),
        "--collect",
        "--property=Type=notify",
        "--property=NotifyAccess=all",
        "--property=TimeoutStartSec=240",
        "--property=KillMode=control-group",
        "--property=TimeoutStopSec=30",
        "--property=SuccessExitStatus=143",
        "/usr/bin/unshare",
        "--mount",
        "--pid",
        "--fork",
        "--kill-child",
        executable,
        "runtime",
        application,
        share,
        STATE,
        package_var,
    ])
}

pub fn lifecycle_main(args: &[String]) -> Result<i32> {
    unsafe { libc::umask(0o077) };
    // The original script validates the share before all actions, including
    // status and stop. Retain that ordering and the first colon-separated share.
    let shares = variable("TRIM_DATA_SHARE_PATHS")?;
    let share = share_path(&shares)?;
    let state = Path::new(STATE);
    let ready = state.join("ready");
    match args.get(1).map(String::as_str).unwrap_or("") {
        "start" => {
            if run_inherited(&strings(&["systemctl", "is-active", "--quiet", UNIT]))? == 0 {
                return Ok(if ready.is_file() { 0 } else { 1 });
            }
            fs::create_dir_all(state)?;
            fs::set_permissions(state, fs::Permissions::from_mode(0o700))?;
            if !state.join("owner").is_file() {
                eprintln!("Set the fnOS administrator in {STATE}/owner (root, mode 0600).");
                return Ok(1);
            }
            let application = variable("TRIM_APPDEST")?;
            let metadata = fs::metadata(&application)?;
            ensure!(metadata.uid() == 0, "application target must be root-owned");
            fs::set_permissions(
                &application,
                fs::Permissions::from_mode(metadata.mode() & !0o022),
            )?;
            remove_file_if_present(&ready)?;
            let package_var = variable("TRIM_PKGVAR")?;
            let executable = trusted_launcher()?;
            let executable = executable.to_str().context("non-UTF8 fnOS command path")?;
            let status = run_inherited(&start_arguments(
                executable,
                &application,
                share,
                &package_var,
            ))?;
            if status != 0 {
                return Ok(status);
            }
            Ok(if ready.is_file() { 0 } else { 1 })
        }
        "stop" => {
            let state = capture_stdout(&strings(&[
                "systemctl",
                "show",
                "-p",
                "LoadState",
                "--value",
                UNIT,
            ]))?;
            if state != b"not-found" {
                let status = run_inherited(&strings(&["systemctl", "stop", UNIT]))?;
                if status != 0 {
                    return Ok(status);
                }
            }
            remove_file_if_present(&ready)?;
            remove_file_if_present(
                &PathBuf::from(variable("TRIM_APPDEST")?).join("fnos-sso.sock"),
            )?;
            Ok(0)
        }
        "status" => {
            let active =
                run_inherited(&strings(&["systemctl", "is-active", "--quiet", UNIT]))? == 0;
            Ok(if active && ready.is_file() { 0 } else { 3 })
        }
        _ => Ok(2),
    }
}

/// `args` are the arguments following the package-hook executable name.
pub fn package_hook(name: &str, args: &[String]) -> Result<i32> {
    match name {
        "main" => {
            let mut command = vec!["lifecycle".to_owned()];
            command.extend_from_slice(args);
            lifecycle_main(&command)
        }
        "upgrade_init" | "uninstall_init" => lifecycle_main(&strings(&["lifecycle", "stop"])),
        "install_init" | "install_callback" | "config_init" | "config_callback"
        | "upgrade_callback" | "uninstall_callback" => Ok(0),
        _ => bail!("unknown fnOS package hook: {name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_selection_retains_legacy_name_and_first_share() {
        assert_eq!(
            share_path("/vol1/@appshare/CloudSyncNative:/vol2/other").unwrap(),
            "/vol1/@appshare/CloudSyncNative"
        );
        assert!(share_path("/@appshare/CloudSyncNative").is_err());
        assert!(share_path("/vol1/@appshare/CloudSyncRust").is_err());
        assert!(share_path("").is_err());
    }

    #[test]
    fn service_launch_retains_namespace_and_state_contract() {
        let args = start_arguments(
            "/var/apps/cloudsync-native/cmd/cloudsync-hook",
            "/vol1/apps/cloud sync",
            "/vol1/@appshare/CloudSyncNative",
            "/vol1/appvar/cloud sync",
        );
        assert!(args.contains(&"--property=Type=notify".to_owned()));
        assert!(args.contains(&"--property=NotifyAccess=all".to_owned()));
        assert!(args.contains(&"--property=KillMode=control-group".to_owned()));
        assert_eq!(
            &args[9..15],
            &[
                "/usr/bin/unshare",
                "--mount",
                "--pid",
                "--fork",
                "--kill-child",
                "/var/apps/cloudsync-native/cmd/cloudsync-hook"
            ]
        );
        assert_eq!(
            &args[15..],
            &[
                "runtime",
                "/vol1/apps/cloud sync",
                "/vol1/@appshare/CloudSyncNative",
                STATE,
                "/vol1/appvar/cloud sync"
            ]
        );
    }

    #[test]
    fn original_noop_hooks_do_not_require_install_environment() {
        for name in [
            "install_init",
            "install_callback",
            "config_init",
            "config_callback",
            "upgrade_callback",
            "uninstall_callback",
        ] {
            assert_eq!(package_hook(name, &[]).unwrap(), 0);
        }
        assert!(package_hook("unknown", &[]).is_err());
    }

    #[test]
    fn lifecycle_commands_preserve_exit_status_and_exec_failures() {
        assert_eq!(run_inherited(&strings(&["/bin/true"])).unwrap(), 0);
        assert_eq!(run_inherited(&strings(&["/bin/false"])).unwrap(), 1);
        assert_eq!(
            run_inherited(&strings(&["/nonexistent-cloudsync-lifecycle-command"])).unwrap(),
            127
        );
        let temp = tempfile::tempdir().unwrap();
        let denied = temp.path().join("not-executable");
        fs::write(&denied, b"not executable").unwrap();
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            run_inherited(&[denied.to_string_lossy().into_owned()]).unwrap(),
            126
        );
    }

    #[test]
    fn stop_load_state_preserves_bytes_and_ignores_command_status() {
        assert_eq!(
            capture_stdout(&strings(&["/usr/bin/printf", "\\377\\n\\n"])).unwrap(),
            [255]
        );
        assert_eq!(
            capture_stdout(&strings(&[
                "/bin/sh",
                "-c",
                "printf 'not-found\\n\\n'; exit 42",
            ]))
            .unwrap(),
            b"not-found"
        );
    }
}

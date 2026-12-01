//! Process-level regression: Rust startup and Command signal defaults must not
//! change the original Bash hook and C status helper contracts. Temporary
//! systemctl fixtures always fail before production state cleanup is reached.
use std::fs::{self, File};
use std::os::fd::FromRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};

fn inherit_sigpipe(command: &mut Command, ignored: bool) {
    unsafe {
        command.pre_exec(move || {
            let action = if ignored {
                libc::SIG_IGN
            } else {
                libc::SIG_DFL
            };
            if libc::signal(libc::SIGPIPE, action) == libc::SIG_ERR {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[test]
fn lifecycle_preserves_inherited_sigpipe_at_both_entry_points() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("path with spaces");
    fs::create_dir(&root).unwrap();
    let stub = root.join("systemctl");
    fs::write(
        &stub,
        b"#!/bin/sh\nif [ \"$1\" = show ]; then printf 'loaded\\n'; exit 0; fi\nkill -PIPE $$\nprintf 'alive\\n'\nexit 42\n",
    )
    .unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    let host = env!("CARGO_BIN_EXE_cloudsync-native");
    for ignored in [false, true] {
        for basename in [false, true] {
            let mut command = Command::new(host);
            if basename {
                command.arg0("main");
            } else {
                command.arg("lifecycle");
            }
            command
                .arg("stop")
                .env("PATH", &root)
                .env("TRIM_DATA_SHARE_PATHS", "/vol1/@appshare/CloudSyncNative")
                .env("TRIM_APPDEST", &root)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            inherit_sigpipe(&mut command, ignored);
            let result = command.output().unwrap();
            assert_eq!(result.status.code(), Some(if ignored { 42 } else { 141 }));
            assert_eq!(result.stdout, if ignored { &b"alive\n"[..] } else { &[] });
            assert!(result.stderr.is_empty(), "{:?}", result.stderr);
        }
    }
}

#[test]
fn status_helper_preserves_original_puts_and_broken_pipe_behavior() {
    for ignored in [false, true] {
        let mut descriptors = [-1; 2];
        assert_eq!(
            unsafe { libc::pipe2(descriptors.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let read_end = unsafe { File::from_raw_fd(descriptors[0]) };
        let write_end = unsafe { File::from_raw_fd(descriptors[1]) };
        drop(read_end);
        let mut command = Command::new(env!("CARGO_BIN_EXE_cloudsync-compat-helper"));
        command
            .args([
                "package-status",
                "show",
                "-p",
                "Job",
                "syno-packages.target",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::from(write_end))
            .stderr(Stdio::piped());
        inherit_sigpipe(&mut command, ignored);
        let result = command.output().unwrap();
        if ignored {
            assert_eq!(result.status.code(), Some(0));
        } else {
            assert_eq!(result.status.signal(), Some(libc::SIGPIPE));
        }
        assert!(result.stderr.is_empty(), "{:?}", result.stderr);
    }
}

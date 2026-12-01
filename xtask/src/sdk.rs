//! Rust port of `lab/synoarchive.py`: signature verification still belongs to
//! the original Synology SDK. No verification bypass or new signing algorithm.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::ffi::{CStr, CString};
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path};

struct Sdk(*mut libc::c_void);
impl Sdk {
    fn open(path: &Path) -> Result<Self> {
        let path = fs::canonicalize(path)?;
        ensure!(path.is_file(), "SDK must be an existing library file");
        let name = CString::new(path.as_os_str().as_bytes())?;
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        ensure!(
            !handle.is_null(),
            "cannot load official SDK; verify host architecture and SDK dependency search path"
        );
        Ok(Self(handle))
    }
    fn symbol(&self, name: &CStr) -> Result<*mut libc::c_void> {
        let pointer = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        ensure!(
            !pointer.is_null(),
            "SDK is missing a required synoarchive API"
        );
        Ok(pointer)
    }
}
impl Drop for Sdk {
    fn drop(&mut self) {
        unsafe {
            libc::dlclose(self.0);
        }
    }
}

fn safe_member(member: &str) -> bool {
    let path = Path::new(member);
    !member.is_empty()
        && !member.contains('\0')
        && !path.is_absolute()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
}

pub fn extract(
    archive: &Path,
    destination: &Path,
    kind: &str,
    expected: &str,
    sdk_library: &Path,
    requested: &[String],
) -> Result<Value> {
    let key_type = match kind {
        "pat" => 0,
        "spk" => 3,
        _ => anyhow::bail!("archive kind must be pat or spk"),
    };
    ensure!(
        expected.len() == 64 && expected.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected SHA256 is required"
    );
    let archive = fs::canonicalize(archive)?;
    let destination = fs::canonicalize(destination)?;
    ensure!(
        destination.is_dir() && fs::read_dir(&destination)?.next().is_none(),
        "destination must be an existing empty directory"
    );
    ensure!(
        requested.iter().all(|name| safe_member(name)),
        "unsafe archive member name"
    );
    let mut input = File::open(&archive)?;
    ensure!(
        input.metadata()?.is_file(),
        "archive must be a regular file"
    );
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 65536];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    let actual = format!("{:x}", digest.finalize());
    ensure!(
        actual.eq_ignore_ascii_case(expected),
        "archive SHA-256 differs from the expected digest"
    );
    let library = Sdk::open(sdk_library)?;
    let output = CString::new(destination.as_os_str().as_bytes())?;
    let fd_path = CString::new(format!("/proc/self/fd/{}", input.as_raw_fd()))?;
    unsafe {
        let init: unsafe extern "C" fn(*const libc::c_char) -> *mut libc::c_void =
            std::mem::transmute(library.symbol(c"synoarchive_init")?);
        let open: unsafe extern "C" fn(*mut libc::c_void, *const libc::c_char, u32) -> bool =
            std::mem::transmute(library.symbol(c"synoarchive_open_with_keytype")?);
        let count: unsafe extern "C" fn(*mut libc::c_void) -> usize =
            std::mem::transmute(library.symbol(c"synoarchive_get_filenum")?);
        let list: unsafe extern "C" fn(*mut libc::c_void) -> *const *const libc::c_char =
            std::mem::transmute(library.symbol(c"synoarchive_get_filelist")?);
        let extract: unsafe extern "C" fn(
            *mut libc::c_void,
            *const *const libc::c_char,
            u32,
        ) -> bool = std::mem::transmute(library.symbol(c"synoarchive_extract_multiple")?);
        let free: unsafe extern "C" fn(*mut libc::c_void) =
            std::mem::transmute(library.symbol(c"synoarchive_free")?);
        let context = init(output.as_ptr());
        ensure!(
            !context.is_null(),
            "SDK could not create an archive context"
        );
        struct ContextGuard {
            context: *mut libc::c_void,
            free: unsafe extern "C" fn(*mut libc::c_void),
        }
        impl Drop for ContextGuard {
            fn drop(&mut self) {
                unsafe {
                    (self.free)(self.context);
                }
            }
        }
        let _guard = ContextGuard { context, free };
        ensure!(
            open(context, fd_path.as_ptr(), key_type),
            "SDK rejected the archive during verification"
        );
        let names = list(context);
        ensure!(!names.is_null(), "SDK could not list archive members");
        let count = count(context);
        ensure!(
            count <= 1_000_000,
            "SDK member count exceeds analysis bound"
        );
        let mut available = BTreeSet::new();
        for i in 0..count {
            let name = *names.add(i);
            ensure!(!name.is_null(), "invalid SDK member name");
            available.insert(CStr::from_ptr(name).to_bytes().to_vec());
        }
        for name in requested {
            ensure!(
                available.contains(name.as_bytes()),
                "requested member missing from verified archive: {name}"
            );
        }
        if !requested.is_empty() {
            let selection = requested
                .iter()
                .map(|s| CString::new(s.as_bytes()).context("invalid member"))
                .collect::<Result<Vec<_>>>()?;
            let mut pointers = selection.iter().map(|s| s.as_ptr()).collect::<Vec<_>>();
            pointers.push(std::ptr::null());
            const FLAGS: u32 = 0x0008 | 0x0100 | 0x0200;
            ensure!(
                extract(context, pointers.as_ptr(), FLAGS),
                "SDK extraction failed"
            );
        }
        Ok(
            json!({"archive_sha256":actual,"kind":kind,"signature_open":"ok","members":count,"extracted_members":requested,
            "member_names":if requested.is_empty(){Some(available.into_iter().map(|s| String::from_utf8_lossy(&s).into_owned()).collect::<Vec<_>>())}else{None},
            "implementation":"Rust caller of original SDK signature/extraction APIs","vendor_verification_reimplemented":false}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn member_paths_retain_original_archive_boundary() {
        for name in [
            "INFO",
            "package.tgz",
            "scripts/start-stop-status",
            "packages/QuickConnect.spk",
        ] {
            assert!(safe_member(name));
        }
        for name in ["", "/etc/shadow", "../outside", "a/../../b", "a\0b"] {
            assert!(!safe_member(name));
        }
    }
    #[test]
    fn wrong_digest_rejects_before_loading_sdk_or_writing() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("archive");
        fs::write(&archive, b"invalid archive").unwrap();
        let destination = dir.path().join("out");
        fs::create_dir(&destination).unwrap();
        let result = extract(
            &archive,
            &destination,
            "spk",
            &"0".repeat(64),
            Path::new("/absent/sdk.so"),
            &["INFO".into()],
        );
        assert!(result.unwrap_err().to_string().contains("SHA-256"));
        assert!(fs::read_dir(destination).unwrap().next().is_none());
    }
}

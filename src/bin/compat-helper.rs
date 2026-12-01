//! Function-for-function ports of the three tiny upstream C/C++ entry programs.
//! The original DSM implementations are called through a pinned ABI. They have
//! NOT been replaced by Rust; this entry does not claim a Rust DSM renderer.
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

#[cfg(not(all(
    target_os = "linux",
    target_env = "gnu",
    target_pointer_width = "64",
    any(target_arch = "aarch64", target_arch = "x86_64")
)))]
compile_error!("Compatibility ABI requires GNU/glibc Linux LP64 AArch64/x86_64; musl cannot load the original DSM C++ libraries");

struct VendorLibrary {
    handle: *mut libc::c_void,
    _file: File,
}
impl VendorLibrary {
    fn open(name: &str, arm_sha: &str, x64_sha: &str) -> Result<Self> {
        let path = Path::new("/usr/lib").join(name);
        let mut file = File::open(&path)
            .with_context(|| format!("missing required original library {name}"))?;
        ensure!(
            file.metadata()?.is_file() && file.metadata()?.len() <= 64 * 1024 * 1024,
            "invalid original library"
        );
        let mut hasher = Sha256::new();
        let mut buffer = [0_u8; 65536];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hasher.update(&buffer[..count]);
        }
        let actual = format!("{:x}", hasher.finalize());
        let expected = if cfg!(target_arch = "aarch64") {
            arm_sha
        } else {
            x64_sha
        };
        ensure!(actual == expected, "original library {name} differs from the reviewed DSM 7.3 ABI; rebuild/review required");
        // Hash and load the SAME open descriptor. The required proc mount is
        // already part of the original chroot setup. All original DT_NEEDED
        // libraries remain in the unchanged compatibility runtime.
        let fd_path = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        let handle = unsafe { libc::dlopen(fd_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
        ensure!(!handle.is_null(), "cannot load original library {name}");
        Ok(Self {
            handle,
            _file: file,
        })
    }
    fn symbol(&self, name: &CStr) -> Result<*mut libc::c_void> {
        let symbol = unsafe { libc::dlsym(self.handle, name.as_ptr()) };
        ensure!(
            !symbol.is_null(),
            "required original ABI symbol unavailable"
        );
        Ok(symbol)
    }
}
// Deliberately retain the loader reference until process exit, matching the
// original executable's DT_NEEDED lifetime. A foreign exception can still own
// a typeinfo/destructor inside this DSO while Rust stack cleanup runs. Calling
// dlclose from Drop would unload that code early. These are one-shot CGI/share
// helpers, not a long-lived loader loop; the OS reclaims mappings at exit.

// Sizes and alignments are measured by compiling the DSM 7.3 headers with both
// the x86_64 compiler and the official AArch64 GCC 12.2 toolchain. The original
// constructor/destructor own these opaque objects; Rust never reads fields.
// The library fingerprint check above is mandatory before constructing them.
#[repr(C, align(8))]
struct WebManStorage([std::mem::MaybeUninit<u8>; 672]);
#[repr(C, align(8))]
struct HandlerStorage([std::mem::MaybeUninit<u8>; 24]);

fn ui_entry() -> Result<i32> {
    std::env::set_current_dir("/usr/syno/synoman")?;
    std::env::set_var("REWRITE_APP", "SYNO.SDS.DSCloudSync.Instance");
    let dsm = VendorLibrary::open(
        "libdsm.so.7",
        "94a1807d97d3334f80d835a33cbbba03c7f7dae616fd20c07c884852cc4d77eb",
        "837929e8a3a9e8d0fb2cc14e6a88711ad2bf0f643c1ccd4c090dfc76e0fd9e75",
    )?;
    let html = VendorLibrary::open(
        "libsynohtmlhandler.so.7",
        "bc108014c258a37102e3e8ec4a4bcb74968ed2dc6309b1ec6781b45b9d579e8a",
        "e206fd8f89a5e04e5bfdf3a04a4232fdd7f1da6092bce5c962adda3c162d0837",
    )?;
    unsafe {
        // Vendor constructors allocate and are not noexcept. Declare the
        // foreign-unwind ABI rather than introducing UB at an extern C boundary.
        // The original entry has no catch handler; foreign exceptions remain
        // process failures, not successful responses or fabricated Rust errors.
        let construct_web: unsafe extern "C-unwind" fn(*mut libc::c_void, bool) =
            std::mem::transmute(dsm.symbol(c"_ZN6WebManC1Eb")?);
        let destroy_web: unsafe extern "C-unwind" fn(*mut libc::c_void) =
            std::mem::transmute(dsm.symbol(c"_ZN6WebManD1Ev")?);
        let construct_html: unsafe extern "C-unwind" fn(*mut libc::c_void, *mut libc::c_void) =
            std::mem::transmute(html.symbol(c"_ZN4SYNO3SDS13HtmlHandlerV2C1ER6WebMan")?);
        let print_html: unsafe extern "C-unwind" fn(*mut libc::c_void) =
            std::mem::transmute(html.symbol(c"_ZN4SYNO3SDS13HtmlHandlerV29PrintHtmlEv")?);
        let destroy_html: unsafe extern "C-unwind" fn(*mut libc::c_void) =
            std::mem::transmute(html.symbol(c"_ZN4SYNO3SDS13HtmlHandlerV2D1Ev")?);
        let mut request = std::mem::MaybeUninit::<WebManStorage>::uninit();
        let mut page = std::mem::MaybeUninit::<HandlerStorage>::uninit();
        construct_web(request.as_mut_ptr().cast(), true);
        construct_html(page.as_mut_ptr().cast(), request.as_mut_ptr().cast());
        print_html(page.as_mut_ptr().cast());
        destroy_html(page.as_mut_ptr().cast());
        destroy_web(request.as_mut_ptr().cast());
    }
    Ok(0)
}

fn share_init() -> Result<i32> {
    let core = VendorLibrary::open(
        "libsynocore.so.7",
        "003edb2f69a192fd61a5874437dce386abcf63c2ae6a8d801f83fc3b2cf4514a",
        "66b783b6738ee62048dada61570249fa0e8c32a8d7f025df9d39c30d9d73aa0e",
    )?;
    unsafe {
        let open: unsafe extern "C" fn(*const libc::c_char, i32, i32) -> *mut libc::c_void =
            std::mem::transmute(core.symbol(c"SLIBCBdbOpen")?);
        let close: unsafe extern "C" fn(*mut libc::c_void) -> i32 =
            std::mem::transmute(core.symbol(c"SLIBCBdbClose")?);
        let database = open(
            c"/usr/syno/etc/synoshare.db".as_ptr(),
            libc::O_CREAT | libc::O_RDWR,
            0,
        );
        Ok(if database.is_null() {
            1
        } else {
            close(database)
        })
    }
}

fn package_status(args: &[String]) -> Result<i32> {
    if args.len() != 4 || args[0] != "show" {
        return Ok(2);
    }
    if args[1] == "-p" && args[2] == "Job" && args[3] == "syno-packages.target" {
        // The original puts ignored output errors. Keep that behavior when
        // SIGPIPE is inherited as ignored; println! would turn EPIPE into a
        // Rust panic and change the successful command's exit status.
        unsafe { libc::puts(c"Job=".as_ptr()) };
        return Ok(0);
    }
    if args[1] != "--property" || args[2] != "ActiveState" {
        return Ok(2);
    }
    if args[3] == "syno-volume" {
        let mut volume: libc::statfs = unsafe { std::mem::zeroed() };
        let ready = unsafe {
            libc::statfs(c"/volume1".as_ptr(), &mut volume) == 0
                && volume.f_type == 0x9123683e
                && libc::access(c"/run/synostorage/volumetab".as_ptr(), libc::R_OK) == 0
        };
        print_active(ready);
        return Ok(0);
    }
    if args[3] != "pkgctl-CloudSync.service" {
        return Ok(2);
    }
    let mut inherited_sigpipe: libc::sigaction = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { libc::sigaction(libc::SIGPIPE, std::ptr::null(), &mut inherited_sigpipe) } == 0,
        "cannot read inherited SIGPIPE disposition"
    );
    let mut command = Command::new("/var/packages/CloudSync/target/bin/cloud-sync-starter");
    command.arg("--status").stdout(Stdio::null());
    unsafe {
        command.pre_exec(move || {
            if libc::sigaction(libc::SIGPIPE, &inherited_sigpipe, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let status = match command.status() {
        Ok(s) => s,
        Err(_) => return Ok(1),
    };
    match status.code() {
        Some(0) => print_active(true),
        Some(3) => print_active(false),
        _ => return Ok(1),
    }
    Ok(0)
}

fn print_active(active: bool) {
    let message = if active {
        c"ActiveState=active"
    } else {
        c"ActiveState=inactive"
    };
    unsafe { libc::puts(message.as_ptr()) };
}

fn dispatch() -> Result<i32> {
    cloudsync_native::process_signals::restore_entry_sigpipe()?;
    let args: Vec<String> = std::env::args().collect();
    match Path::new(&args[0])
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or("")
    {
        "cloudsync-entry.cgi" => ui_entry(),
        "cloudsync-share-init" => share_init(),
        "systemctl" => package_status(&args[1..]),
        _ => match args.get(1).map(String::as_str) {
            Some("ui-entry") => ui_entry(),
            Some("share-init") => share_init(),
            Some("package-status") => package_status(&args[2..]),
            Some("--abi-profile") => {
                println!("{{\"webman_size\":672,\"webman_align\":8,\"handler_size\":24,\"handler_align\":8,\"vendor_code_preserved\":true,\"vendor_code_translated_to_rust\":false}}");
                Ok(0)
            }
            _ => bail!("helper entry must select ui-entry, share-init or package-status"),
        },
    }
}

fn main() {
    let result = match dispatch() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("Cloud Sync compatibility entry: {error}");
            1
        }
    };
    std::process::exit(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn original_class_storage_matches_measured_sdk_abi() {
        assert_eq!(std::mem::size_of::<WebManStorage>(), 672);
        assert_eq!(std::mem::align_of::<WebManStorage>(), 8);
        assert_eq!(std::mem::size_of::<HandlerStorage>(), 24);
        assert_eq!(std::mem::align_of::<HandlerStorage>(), 8);
    }
    #[test]
    fn status_unknown_commands_keep_original_exit_code() {
        for args in [
            vec![],
            vec!["show"],
            vec!["show", "-p", "Unknown", "syno-packages.target"],
            vec!["show", "--property", "ActiveState", "unknown"],
        ] {
            assert_eq!(
                package_status(&args.into_iter().map(str::to_owned).collect::<Vec<_>>()).unwrap(),
                2
            );
        }
        assert_eq!(
            package_status(&["show", "-p", "Job", "syno-packages.target"].map(str::to_owned))
                .unwrap(),
            0
        );
    }
}

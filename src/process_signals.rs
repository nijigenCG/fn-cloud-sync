//! Preserve the signal disposition at exec entry for the original Bash hooks
//! and tiny C/C++ helpers. Rust's standard runtime ignores SIGPIPE before main;
//! the original C++ host also did so explicitly, while those other entries did
//! not. An ELF initializer records the incoming action before Rust changes it.
use anyhow::{ensure, Result};
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, Ordering};

static CAPTURED: AtomicBool = AtomicBool::new(false);
static mut ENTRY_SIGPIPE: MaybeUninit<libc::sigaction> = MaybeUninit::uninit();

unsafe extern "C" fn capture_entry_sigpipe() {
    // ELF initialization runs once, before Rust runtime initialization and any
    // application threads. Use only libc and atomics here: no allocation, TLS,
    // formatting, panic, or standard-library runtime facilities are available.
    let saved = std::ptr::addr_of_mut!(ENTRY_SIGPIPE).cast::<libc::sigaction>();
    if unsafe { libc::sigaction(libc::SIGPIPE, std::ptr::null(), saved) } == 0 {
        CAPTURED.store(true, Ordering::Release);
    }
}

#[used]
#[unsafe(link_section = ".init_array")]
static CAPTURE_BEFORE_RUST_MAIN: unsafe extern "C" fn() = capture_entry_sigpipe;

/// Call once during entry dispatch, before spawning threads. Restores the
/// actual inherited action, including SIG_IGN, rather than assuming SIG_DFL.
pub fn restore_entry_sigpipe() -> Result<()> {
    ensure!(
        CAPTURED.load(Ordering::Acquire),
        "cannot recover SIGPIPE disposition at process entry"
    );
    // The initializer is the sole writer and has finished before this call.
    let saved = std::ptr::addr_of!(ENTRY_SIGPIPE).cast::<libc::sigaction>();
    ensure!(
        unsafe { libc::sigaction(libc::SIGPIPE, saved, std::ptr::null_mut()) } == 0,
        "cannot restore inherited SIGPIPE disposition"
    );
    Ok(())
}

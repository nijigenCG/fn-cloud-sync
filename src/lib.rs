#[cfg(not(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64")))]
compile_error!("The original fnOS NSS contract requires GNU/glibc Linux LP64; a musl build is not a behavior-preserving replacement");

pub mod common;
pub mod configure;
pub mod gateway;
pub mod lifecycle;
pub mod process_signals;
pub mod runtime;

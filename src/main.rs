use cloudsync_native::{configure, gateway, lifecycle, runtime};
use std::path::Path;

fn dispatch() -> anyhow::Result<i32> {
    std::hint::black_box(cloudsync_native::common::build_profile());
    let args: Vec<String> = std::env::args().collect();
    let name = Path::new(&args[0])
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or("");
    if matches!(
        name,
        "main"
            | "install_init"
            | "install_callback"
            | "upgrade_init"
            | "upgrade_callback"
            | "uninstall_init"
            | "uninstall_callback"
            | "config_init"
            | "config_callback"
    ) {
        cloudsync_native::process_signals::restore_entry_sigpipe()?;
        return lifecycle::package_hook(name, &args[1..]);
    }
    match args.get(1).map(String::as_str) {
        Some("gateway") => gateway::gateway_main(&args[1..]),
        Some("configure") => configure::configure_main(&args[1..]),
        Some("runtime") => runtime::runtime_main(&args[1..]),
        Some("lifecycle") => {
            cloudsync_native::process_signals::restore_entry_sigpipe()?;
            lifecycle::lifecycle_main(&args[1..])
        }
        Some("--version") => {
            println!("cloudsync-native {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Some("--build-profile") => {
            println!("{}", cloudsync_native::common::build_profile());
            Ok(0)
        }
        _ => {
            eprintln!("Usage: cloudsync-native gateway SOCKET PASSWORD OWNER\n       cloudsync-native configure ROOT STATE SHARE\n       cloudsync-native runtime APP SHARE STATE PACKAGE_VAR");
            Ok(2)
        }
    }
}

fn main() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let code = match dispatch() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("Cloud Sync: {error}");
            1
        }
    };
    std::process::exit(code);
}

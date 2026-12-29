//! Rust `ba` command-line entry point.

fn main() {
    ba_cli::host_bridge::capture_cloud_keys();
    let code = ba_cli::host_bridge::run_argv();
    // An autosave written behind the last command finishes before the process does.
    if let Err(error) = ba_cli::host_bridge::settle() {
        eprintln!("autosave failed: {error}");
    }
    std::process::exit(code);
}

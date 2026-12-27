//! The renderer's process-local build stamp must be installed even on its
//! private entry path, before it can receive a scene or acquire a GPU.
#[test]
fn worker_registers_build_before_reading_its_reservation() {
    use std::process::{Command, Stdio};
    if std::env::var_os("BA_TEST_EMPTY_RENDER_PIPE").is_none() {
        let test = std::thread::current();
        let status = Command::new(std::env::current_exe().unwrap())
            .env("BA_TEST_EMPTY_RENDER_PIPE", "1")
            .stdin(Stdio::null())
            .args(["--exact", test.name().expect("test harness name"), "--nocapture"])
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    assert!(ba_commands::BUILD.get().is_none());
    // No inherited socket and no Start frame: no device initialization.
    assert!(ba_daemon::renderer::serve().is_err());
    assert_eq!(
        ba_commands::BUILD.get().copied(),
        Some((
            env!("BA_BUILD_VERSION"),
            env!("BA_BUILD_COMMIT"),
            env!("BA_BUILD_DATE")
        ))
    );
}

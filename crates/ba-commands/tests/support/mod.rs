//! Shared helpers for the ba-commands integration tests.
//!
//! Keys are written through the bpy binding inside `script.run`, the way `ba guide`'s bulk
//! path does it, so the tests that need animation build it the way an agent would.

// Each test crate compiles this module and uses part of it.
#![allow(dead_code)]

pub use ba_commands::NativeEngine;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn shared_engine<R>(f: impl FnOnce(&mut NativeEngine) -> R) -> R {
    let mut engine = NativeEngine::new().expect("NativeEngine::new");
    f(&mut engine)
}

/// `script.run` params that put two keys on `object`'s `data_path[index]`: create the action
/// when the object has none, add the points, write them in one `foreach_set`, set the
/// interpolation, then update the curve once.
pub fn key_two_interp(
    object: &str,
    data_path: &str,
    index: i64,
    keys: [(f64, f64); 2],
    interpolation: &str,
) -> Value {
    let [(f1, v1), (f2, v2)] = keys;
    json!({"code": format!(
        "const ob = D.objects.get('{object}')\n\
         ob.animation_data_create()\n\
         if (!ob.animation_data.action) ob.animation_data.action = D.actions.new('{object}Anim')\n\
         const fc = ob.animation_data.action.fcurve_ensure_for_datablock(ob, '{data_path}', {{index: {index}}})\n\
         fc.keyframe_points.add(2)\n\
         fc.keyframe_points.foreach_set('co', new Float32Array([{f1}, {v1}, {f2}, {v2}]))\n\
         for (const k of fc.keyframe_points) k.interpolation = '{interpolation}'\n\
         fc.update()"
    )})
}

/// [`key_two_interp`] with LINEAR interpolation.
pub fn key_two(object: &str, data_path: &str, index: i64, keys: [(f64, f64); 2]) -> Value {
    key_two_interp(object, data_path, index, keys, "LINEAR")
}

/// Stock Blender for the tests that compare against it: `BA_STOCK_BLENDER`, else
/// `~/opt/blender/blender` (`blender.exe` on Windows). None when it is not installed.
pub fn stock_blender() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("BA_STOCK_BLENDER") {
        let path = PathBuf::from(path);
        return path.is_file().then_some(path);
    }
    let exe = if cfg!(windows) {
        "blender.exe"
    } else {
        "blender"
    };
    let path = ba_protocol::platform::home_dir()?
        .join("opt")
        .join("blender")
        .join(exe);
    path.is_file().then_some(path)
}

/// Use stock Blender's own resources and stable English RNA/operator messages.
pub fn stock_command(stock: impl AsRef<Path>) -> Command {
    let mut command = Command::new(stock.as_ref());
    command
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("DYLD_LIBRARY_PATH")
        .env_remove("BLENDER_SYSTEM_RESOURCES")
        .env_remove("BLENDER_SYSTEM_SCRIPTS")
        .env_remove("BLENDER_SYSTEM_DATAFILES")
        .env_remove("BLENDER_SYSTEM_PYTHON")
        .env_remove("OCIO")
        .env("LANG", "C")
        .env("LC_ALL", "C");
    command
}

/// Query Blender rather than assuming the executable and its resources share a directory.
pub fn stock_datafiles(stock: &Path) -> PathBuf {
    const MARKER: &str = "BA_STOCK_DATAFILES ";
    let output = stock_command(stock)
        .args([
            "-b", "--factory-startup", "--python-exit-code", "1", "--python-expr",
            "import bpy; print('BA_STOCK_DATAFILES ' + bpy.utils.system_resource('DATAFILES'))",
        ])
        .output()
        .expect("query stock Blender's datafiles");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "cannot query stock Blender's datafiles: {stdout}{}",
        String::from_utf8_lossy(&output.stderr),
    );
    let path = stdout
        .lines()
        .find_map(|line| line.strip_prefix(MARKER))
        .map(PathBuf::from)
        .expect("stock Blender did not report its datafiles");
    assert!(path.is_dir(), "stock Blender's datafiles do not exist: {}", path.display());
    path
}

/// Re-run the current test in its own OS process when invoked under plain `cargo test`
/// (some tests mutate process-wide env/cwd or once-per-process globals). Under `cargo nextest`
/// (which already spawns one process per test), the test runs inline. Only the parent returns false.
#[must_use]
pub fn in_fresh_process() -> bool {
    if std::env::var_os("NEXTEST").is_some() {
        return true;
    }
    let thread = std::thread::current();
    let name = thread.name().expect("test thread has a name");
    if std::env::var("BA_ISOLATED_TEST").as_deref() == Ok(name) {
        return true;
    }
    let status = std::process::Command::new(std::env::current_exe().expect("current_exe"))
        .args(["--exact", name, "--include-ignored", "--nocapture"])
        .env("BA_ISOLATED_TEST", name)
        .status()
        .expect("spawn isolated test child");
    assert!(
        status.success(),
        "{name}: isolated test process failed ({status})"
    );
    false
}
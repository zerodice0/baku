//! ba script FILE against a live GPU-free daemon: the entry file's relative imports resolve
//! next to it, --module_paths takes a path list (relative paths made absolute), and errors
//! name the file.

use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

fn ba(dir: &Path, runtime: &Path, session: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ba"))
        .args(args)
        .current_dir(dir)
        .env("BAKU_SESSION", session)
        .env("HOME", runtime)
        .env("USERPROFILE", runtime)
        .env("BAKU_CONFIG", runtime.join("config.json"))
        .env("BAKU_GPU", "0")
        .env("BAKU_RUNTIME_DIR", runtime)
        .env_remove("BAKU_SCRIPT_MODULE_PATHS")
        .output()
        .unwrap()
}

#[test]
fn script_file_imports_next_to_it_takes_module_paths_and_names_itself_in_errors() {
    let base = ba_test_support::test_root().join(format!("ba-script-file-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (prod, kit, runtime) = (base.join("prod"), base.join("kit"), base.join("rt"));
    for dir in [&prod.join("lib"), &kit, &runtime] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(prod.join("lib/shots.js"), "export const shots = () => 3;\n").unwrap();
    std::fs::write(kit.join("rig.js"), "export default 'rig';\n").unwrap();
    std::fs::write(
        prod.join("main.js"),
        "import { shots } from './lib/shots.js';\nimport rig from 'rig.js';\nreturn [shots(), rig];\n",
    )
    .unwrap();
    std::fs::write(prod.join("bad.js"), "const a = 1;\nnull.boom;\n").unwrap();
    let session = format!("script-file-{}", std::process::id());

    // Relative FILE, relative --module_paths (a path list): both resolved in the CLI's directory.
    let separator = if cfg!(windows) { ';' } else { ':' };
    let with_a_missing_dir =
        format!("kit{separator}does-not-matter-if-empty-entries{separator}{separator}");
    let out = ba(
        &base,
        &runtime,
        &session,
        &[
            "script",
            "prod/main.js",
            "--module_paths",
            &with_a_missing_dir,
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // The second path does not exist: the daemon names it.
    assert!(!out.status.success(), "{stdout}\n{stderr}");
    assert!(
        format!("{stdout}{stderr}").contains("does-not-matter-if-empty-entries"),
        "{stdout}\n{stderr}"
    );
    let out = ba(
        &base,
        &runtime,
        &session,
        &["script", "prod/main.js", "--module_paths", "kit"],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    let value: Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("{stdout}"));
    let result = value
        .get("result")
        .and_then(|r| r.get("result"))
        .or(value.get("result"));
    assert_eq!(result, Some(&serde_json::json!([3, "rig"])), "{stdout}");

    // An absolute entry can import siblings without widening --root.
    let outputs = base.join("outputs");
    std::fs::create_dir(&outputs).unwrap();
    let entry = prod.join("render.js");
    let target = prod.join("escape.txt");
    let path = serde_json::to_string(&target).unwrap();
    std::fs::write(
        &entry,
        format!(
            r#"
        import {{ shots }} from './lib/shots.js';
        fs.write("count", String(shots()));
        let denied = false;
        try {{ fs.write({path}, "bad"); }} catch (e) {{ denied = true; }}
        if (!denied || fs.read("count") !== "3") throw new Error("wrong fs roots");
    "#
        ),
    )
    .unwrap();
    let run = ba(
        &base,
        &runtime,
        &session,
        &[
            "script",
            entry.to_str().unwrap(),
            "--root",
            outputs.to_str().unwrap(),
        ],
    );
    assert!(run.status.success(), "{run:?}");
    assert_eq!(std::fs::read_to_string(outputs.join("count")).unwrap(), "3");
    assert!(!target.exists());

    // An error names the file and line.
    let out = ba(&base, &runtime, &session, &["script", "prod/bad.js"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "{text}");
    let bad = std::fs::canonicalize(prod.join("bad.js")).unwrap();
    let error: Value = serde_json::from_str(&text).expect("JSON error");
    let details = &error["error"]["details"];
    assert_eq!(details["file"], serde_json::json!(bad), "{text}");
    assert_eq!(details["line"], 2, "{text}");
    // The message names the site as <file>:<line>: too (a Windows path's drive colon makes the
    // structured fields the portable check).
    #[cfg(unix)]
    assert!(text.contains(&format!("{}:2:", bad.display())), "{text}");

    let _ = ba(
        &base,
        &runtime,
        &session,
        &["daemon", "stop", "--session", &session],
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// Build ba-daemon --release first, then run:
/// cargo test --release -p ba-cli --test script_file solver_150k -- --ignored --nocapture
#[test]
#[ignore = "live binary vs JSON throughput benchmark"]
fn solver_150k() {
    let dir = tempfile::tempdir_in(ba_test_support::test_root()).unwrap();
    let root = dir.path();
    let rt = root.join("rt");
    std::fs::create_dir(&rt).unwrap();
    let session = format!("solver-{}", std::process::id());
    let run = |code: &str| {
        std::fs::write(root.join("frame.js"), code).unwrap();
        let out = ba(
            root,
            &rt,
            &session,
            &["script", "frame.js", "--root", ".", "--atomic", "false"],
        );
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    // A 300 x 250 quad grid, split into two triangles per cell. Both
    // inputs supply the entire frame, including topology, on each run.
    let mut xyz = Vec::new();
    let mut indices = Vec::new();
    for y in 0..=250 {
        for x in 0..=300 {
            let (u, v) = (x as f32 / 30., y as f32 / 30.);
            xyz.extend([u, v, u.sin() * v.cos()]);
            if y < 250 && x < 300 {
                let a: i32 = y * 301 + x;
                indices.extend([a, a + 1, a + 301, a + 1, a + 302, a + 301]);
            }
        }
    }
    let sizes = vec![3i32; 150_000];
    let bytes: Vec<u8> = xyz
        .iter()
        .flat_map(|n| n.to_le_bytes())
        .chain(indices.iter().chain(&sizes).flat_map(|n| n.to_le_bytes()))
        .collect();
    std::fs::write(root.join("data.bin"), bytes).unwrap();
    std::fs::write(
        root.join("data.json"),
        serde_json::to_vec(&(&xyz, &indices, &sizes)).unwrap(),
    )
    .unwrap();
    let binary = format!(
        r#"
        const b = fs.read_bytes("data.bin");
        const positions = new Float32Array(b.buffer,0,{});
        const face_vertices = new Int32Array(b.buffer,{},450000);
        const face_sizes = new Int32Array(b.buffer,{},150000);
    "#,
        xyz.len(),
        4 * xyz.len(),
        4 * (xyz.len() + indices.len())
    );
    let json = r#"
        const a = JSON.parse(fs.read("data.json"));
        const positions = new Float32Array(a[0]);
        const face_vertices = new Int32Array(a[1]);
        const face_sizes = new Int32Array(a[2]);
    "#;
    run("C.scene.collection.objects.link(D.objects.new('Bench',D.meshes.new('Bench')));");
    for (label, end) in [
        (
            "read + views",
            "return [positions.length,face_vertices[449999],face_sizes.length];",
        ),
        (
            "through upload",
            "return bulk.mesh_upload({object:'Bench',positions,face_vertices,face_sizes,smooth:true});",
        ),
    ] {
        let mut times = [vec![], vec![]];
        for i in 0..13 {
            let mut results = vec![];
            for k in [i % 2, 1 - i % 2] {
                let out = run(&format!("{}{}", [&binary, json][k], end));
                results.push(out["result"].clone());
                if i >= 2 {
                    times[k].push(out["summary"]["elapsed_ms"].as_f64().unwrap());
                }
            }
            assert_eq!(results[0], results[1]);
        }
        let [bin, text] = times.map(|mut ms| {
            ms.sort_by(f64::total_cmp);
            ms[ms.len() / 2]
        });
        eprintln!(
            "{label}, median of 11: binary {bin:.3} ms vs JSON {text:.3} ms ({:.2}x)",
            text / bin
        );
    }
    ba(root, &rt, &session, &["daemon", "stop"]);
}

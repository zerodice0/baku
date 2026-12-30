//! Compiled script code gives the interpreter's results, errors and stacks.
//! The process reads `BAKU_SCRIPT_JIT` once, so each mode is a run of its own.

use crate::support::NativeEngine;
use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use serde_json::{Value, json};
use std::process::Command;

const OUT: &str = "BAKU_TEST_SCRIPT_JIT_OUT";
const SCRIPTS: [(&str, &str); 4] = [
    ("values", include_str!("fixtures/script_jit/values.js")),
    ("control", include_str!("fixtures/script_jit/control.js")),
    ("runtime_objects", include_str!("fixtures/script_jit/runtime_objects.js")),
    ("scene_reads", include_str!("fixtures/script_jit/scene_reads.js")),
];

fn run(code: &str) -> Value {
    let mut engine = NativeEngine::new().expect("NativeEngine::new");
    let mut state = SessionState::new("script-jit");
    HandlerRegistry::new()
        .dispatch(
            "script.run", &json!({"code": code, "timeout_ms": 240_000}), &mut engine, &mut state,
            &mut BaConfig::default(), &SpecRegistry::load_all(),
        )
        .unwrap_or_else(|error| panic!("{error:?}"))["result"]
        .take()
}

#[test]
fn compiled_code_gives_the_interpreters_results() {
    if let Some(path) = std::env::var_os(OUT) {
        let results: serde_json::Map<_, _> =
            SCRIPTS.iter().map(|(name, code)| ((*name).to_owned(), run(code))).collect();
        std::fs::write(path, serde_json::to_vec(&results).unwrap()).unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // "wait" runs compiled code as soon as a function is hot, so the runs repeat.
    let [plain, compiled] = ["0", "wait"].map(|mode| {
        let path = dir.path().join(mode);
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "script_jit::compiled_code_gives_the_interpreters_results"])
            .env("BAKU_SCRIPT_JIT", mode)
            .env(OUT, &path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
        serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap()
    });
    for (name, _) in SCRIPTS {
        match (&plain[name], &compiled[name]) {
            (Value::Object(plain), Value::Object(compiled)) => {
                assert!(plain.len() > 50, "{name}: {} cases", plain.len());
                for (case, value) in plain {
                    assert_eq!(compiled.get(case), Some(value), "{name}: {case}");
                }
            }
            (plain, compiled) => assert_eq!(compiled, plain, "{name}"),
        }
    }
}

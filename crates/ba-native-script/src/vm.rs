//! Same confined VM as the daemon. Only caller-provided JS is admitted.
use crate::{Document, Draft, FallbackRequired, commands::only, fallback, fs_api, prelude};
use anyhow::{Result, ensure};
use psychoscript::{
    CompileOptions, CompiledModule, Failure, HostError, HostFunction, HostValue, Limits, Runtime,
};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    io::Read,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::Instant,
};

// Cloning the runtime for per-script globals and limits preserves its boot cache.
static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    let runtime = Runtime::make().offload(false);
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/prelude.psbc"));
    let module = CompiledModule::from_bytes(bytes).unwrap_or_else(|_| {
        prelude::compile(&runtime).unwrap_or_else(|e| {
            panic!("could not compile the Baku script prelude: {}", e.message_lossy())
        })
    });
    runtime.boot_modules([module])
});
const START: &str = "const {ba,bpy,D,C,shape,bulk,mathutils,Vector,Matrix,Euler,Quaternion,Color,__items,__facets,__builtin,__flush} = __bakuInit(); const __value = await (async () => {\n";
const END: &str = "\n})(); __flush(); return __value;";

fn host_items() -> HostFunction {
    HostFunction::direct(|cx, args| {
        cx.host_items_with_delete(args.get(0), args.get(1), args.get(2), args.get(3))
    })
}

#[cfg(test)]
pub(crate) fn run(draft: &mut Draft, p: &Value) -> Result<Value> {
    let base = Arc::new(draft.doc.clone());
    let (reply, materialized) = run_on(draft, &base, p)?;
    if !materialized {
        draft.doc = Arc::unwrap_or_clone(base);
    }
    Ok(reply)
}

pub(crate) fn run_on(draft: &mut Draft, base: &Arc<Document>, p: &Value) -> Result<(Value, bool)> {
    only(
        p,
        &[
            "code",
            "path",
            "root",
            "module_paths",
            "params",
            "timeout_ms",
            "max_heap_mb",
            "max_result_mb",
            "max_output_bytes",
            "max_objects",
            "max_strings",
            "max_array_length",
            "atomic",
        ],
    )?;
    if p["atomic"] == false {
        return Err(fallback("non-atomic scripts"));
    }
    let start = Instant::now();
    draft.root = match &p["root"] {
        Value::Null => None,
        Value::String(path) => {
            let root = std::fs::canonicalize(path)?;
            ensure!(root.is_dir(), "script root must be a directory");
            Some(root)
        }
        _ => anyhow::bail!("script root must be a path"),
    };
    let modules: Vec<PathBuf> = match &p["module_paths"] {
        Value::Null => Vec::new(),
        Value::Array(list) => {
            let mut out = Vec::new();
            for entry in list {
                let path = entry.as_str().ok_or_else(|| {
                    anyhow::anyhow!(
                        "script.run: module_paths: expected an array of directory paths"
                    )
                })?;
                let path = std::fs::canonicalize(path)?;
                ensure!(
                    path.is_dir(),
                    "script.run: module path '{}' is not a directory",
                    path.display()
                );
                out.push(path);
            }
            out
        }
        _ => anyhow::bail!("script.run: module_paths: expected an array of directory paths"),
    };
    for key in [
        "timeout_ms",
        "max_heap_mb",
        "max_result_mb",
        "max_output_bytes",
        "max_objects",
        "max_strings",
        "max_array_length",
    ] {
        let max = match key {
            "max_heap_mb" => 65536,
            "max_result_mb" => 4096,
            _ => u32::MAX as u64,
        };
        if !p[key].is_null() {
            ensure!(
                p[key].as_u64().is_some_and(|n| (1..=max).contains(&n)),
                "invalid {key}"
            );
        }
    }
    let raw = match (p["code"].as_str(), p["path"].as_str()) {
        (Some(code), None) => Cow::Borrowed(code),
        (None, Some(path)) => {
            let path = PathBuf::from(path);
            if path.extension().is_some_and(|x| x == "ts" || x == "mts") {
                return Err(fallback("TypeScript"));
            }
            // Match script.run's entry_path contract: an explicit absolute
            // entry grants no extra filesystem access. Relative sources and
            // all output destinations are confined to the supplied root.
            let path = if path.is_relative()
                && let Some(root) = &draft.root
            {
                let path = root.join(path).canonicalize()?;
                ensure!(path.starts_with(root), "source outside root");
                path
            } else {
                path
            };
            let mut file = std::fs::File::open(path)?;
            ensure!(file.metadata()?.is_file(), "expected regular script file");
            let mut code = String::new();
            file.read_to_string(&mut code)?;
            Cow::Owned(code)
        }
        _ => anyhow::bail!("expected exactly one of code or path"),
    };
    let body = crate::imports::lower(&raw)?;
    let source = format!("{START}{body}{END}");
    let cap = |k: &str, default: u64| p[k].as_u64().unwrap_or(default).clamp(1, u32::MAX as u64);
    let timeout = cap("timeout_ms", 300_000);
    let limits = Limits {
        timeout_ms: Some(timeout),
        max_heap_bytes: Some(cap("max_heap_mb", 4096) << 20),
        max_result_bytes: Some((cap("max_result_mb", 64) << 20) as usize),
        max_output_bytes: Some(cap("max_output_bytes", 4 << 20) as usize),
        max_source_bytes: Some(source.len()),
        max_objects: Some(cap("max_objects", 20_000_000) as usize),
        max_strings: Some(cap("max_strings", 24_000_000) as usize),
        max_array_length: Some(cap("max_array_length", 67_108_864) as usize),
        max_value_depth: Some(256),
        ..Default::default()
    };
    let fs_root = draft.root.clone();
    let fast_studio = (base.studio.is_null()
        || ["objects", "meshes", "materials"].iter().all(|key| base.studio[*key].is_array()))
        && !p.as_object().is_some_and(|options|
            options.iter().any(|(k, v)| k.starts_with("max_") && !v.is_null()));
    let studio_boot = u8::from(fast_studio) | (u8::from(base.studio.get("shapePhysics").is_some()) << 1);
    let state = Arc::new(Mutex::new((
        std::mem::take(draft),
        None::<String>,
        crate::shape::Arena::default(),
        false,
    )));
    let host = state.clone();
    let base = Arc::clone(base);
    let call = HostFunction::new(move |args, _| {
        let mut state = host.lock().unwrap();
        if let Some(reason) = &state.1 {
            return Err(Failure::new("FallbackRequired", reason.clone()).into());
        }
        let cmd = args.first().and_then(HostValue::as_str).unwrap_or("");
        if cmd == "studio.boot" {
            return Ok(HostValue::Number(f64::from(studio_boot)));
        }
        if cmd == "studio.read_text" {
            return base.studio_snapshot_text()
                .map(|text| HostValue::String(text.into()))
                .map_err(|e| Failure::new("ScriptError", e.to_string()).into());
        }
        if !state.3 {
            state.0.doc = base.as_ref().clone();
            state.0.doc.warnings.clear();
            state.3 = true;
        }
        let bulk = cmd.starts_with("bulk.");
        let options = if bulk {
            Value::Null
        } else {
            args.get(1)
                .and_then(HostValue::to_json)
                .unwrap_or(Value::Null)
        };
        let result: Result<HostValue> = if cmd == "unsupported" {
            Err(fallback(
                options["path"].as_str().unwrap_or("unsupported API"),
            ))
        } else if cmd == "studio.sync" {
            state.0.studio_sync(options).map(|_| HostValue::Null)
        } else if cmd == "studio.sync_sections" {
            let replaced = args.get(2).and_then(HostValue::to_json).unwrap_or_default();
            let record_names = args.get(3).and_then(HostValue::to_json).unwrap_or_default();
            state.0.studio_sync_sections(&base, options, &replaced, &record_names)
                .map(|_| HostValue::Null)
        } else if cmd == "shape" {
            let (draft, _, shapes, _) = &mut *state;
            shapes
                .call(draft, &options)
                .map(|v| HostValue::from_json(&v))
        } else if bulk {
            match crate::bulk_api::call(&mut state.0, cmd, args.get(1)) {
                Ok(value) => Ok(value),
                Err(error) => {
                    return Err(HostValue::Error(Box::new(
                        HostError::new(error.to_string())
                            .with_field("code", "ValidationError")
                            .with_field("command", cmd)
                            .with_field("retryable", false)
                            .with_field(
                                "fix_hint",
                                "Run ba describe bulk for its arguments and pass typed arrays.",
                            ),
                    )));
                }
            }
        } else {
            state
                .0
                .call(cmd, &options)
                .map(|v| HostValue::from_json(&v))
        };
        result.map_err(|e| {
            if let Some(f) = e.downcast_ref::<FallbackRequired>() {
                state.1 = Some(f.reason.clone());
            }
            if let Some(diagnostic) = e.downcast_ref::<crate::ShapeDiagnostic>() {
                return crate::shape_exception(&diagnostic.code, e.to_string(), diagnostic.fix_hint());
            }
            HostValue::from(Failure::new("ScriptError", e.to_string()))
        })
    });
    let items = host_items();
    let params = HostValue::from_json(p.get("params").unwrap_or(&json!({})));
    let fs_state = Arc::new(Mutex::new(fs_api::Fs::new(
        fs_root,
        modules,
        fs_api::MAX_TRANSFER,
    )));
    let fs = fs_api::object(fs_state.clone());
    let (storage_name, storage) = prelude::mathutils_storage_binding();
    let runtime = RUNTIME
        .clone()
        .limits(limits)
        .globals(move |_| {
            [
                ("__call", HostValue::from(call.clone())),
                ("__hostItems", items.clone().into()),
                (storage_name, storage.clone().into()),
                ("params", params.clone()),
                ("fs", fs.clone()),
            ]
        });
    let program = runtime
        .compile_with(&source, &CompileOptions::new().line_offset(1))
        .map_err(|e| {
            if matches!(body, Cow::Borrowed(_))
                && let Err(e) = crate::imports::lower_checked(&raw)
            {
                return e;
            }
            anyhow::anyhow!("{:?}: {}", e.kind, e.message_lossy())
        })?;
    let outcome = runtime.execute(&program);
    let mut state = state.lock().unwrap();
    if let Some(reason) = state.1.take() {
        fs_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rollback();
        return Err(fallback(reason));
    }
    let result = match outcome.json() {
        Ok(result) => result,
        Err(e) => {
            fs_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .rollback();
            let message = e.message_lossy();
            return Err(anyhow::anyhow!("{:?}: {message}", e.kind));
        }
    };
    if start.elapsed().as_millis() > u128::from(timeout) {
        fs_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rollback();
        anyhow::bail!("script timeout");
    }
    fs_state.lock().unwrap_or_else(|e| e.into_inner()).commit();
    *draft = std::mem::take(&mut state.0);
    let mut out = json!({"result":result,"logs":outcome.log_lines(),"truncated":outcome.truncated,"summary":{"elapsed_ms":start.elapsed().as_secs_f64()*1000.}});
    let warnings = std::mem::take(&mut draft.doc.warnings);
    if !warnings.is_empty() {
        out["warnings"] = json!(warnings);
    }
    if state.2.used
        && let Ok(qa) = state.2.qa(draft, &json!({}))
    {
        out["qa"] = qa;
    }
    Ok((out, state.3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warm_runs_isolate_boot_objects_and_rebind_the_draft() -> Result<()> {
        let mut first = Draft::default();
        run(
            &mut first,
            &json!({"code": r#"
                Vector.prototype.warmProbe = "stale";
                bpy.ops.mesh.primitive_cube_add({name:"First"});
                return C.object.name;
            "#}),
        )?;

        let mut second = Draft::default();
        let reply = run(
            &mut second,
            &json!({"params": {"value": 42}, "code": r#"
                const {Vector} = mathutils;
                const {shape} = __items(Object.freeze({mesh:ba.mesh}), () => undefined);
                return [typeof Vector.prototype.warmProbe, D.objects.keys(),
                        params.value, shape === ba.shape];
            "#}),
        )?;
        assert_eq!(reply["result"], json!(["undefined", [], 42, true]));
        Ok(())
    }

    #[test]
    fn mathutils_vectors_survive_vm_snapshot_restore() -> Result<()> {
        let runtime = RUNTIME.clone().globals(|_| [
            prelude::mathutils_storage_binding(),
            ("__hostItems", host_items()),
            ("__call", HostFunction::new(|args, _| {
                if args.first().is_some_and(|arg| arg.as_str() == Some("studio.boot")) {
                    return Ok(HostValue::Number(1.));
                }
                Err(Failure::new("ScriptError", "mathutils must not access the document").into())
            })),
        ]);
        let (session, result) = runtime.session(
            r#"
            const {Vector} = __bakuInit();
            const saved = Vector([1, 2, 3]);
            return {read() { return [saved[1], ...Vector([4, 5, 6])]; }};
            "#,
            &psychoscript::ProgramOptions::new(),
        );
        result.json().map_err(|e| anyhow::anyhow!("{}", e.message_lossy()))?;
        let snapshot = psychoscript::to_bytes(&session.save()?);
        let mut restored = runtime.restore_session(&psychoscript::from_bytes(&snapshot)?)?;
        assert_eq!(restored.call("read", &[]).json().unwrap(), json!([2, 4, 5, 6]));
        Ok(())
    }

    #[test]
    fn partial_studio_sync_matches_the_full_bridge() -> Result<()> {
        let mut initial = Draft::default();
        run(&mut initial, &json!({"code": r#"
            ba.shape.box(1).put("Part");
            ba.shape.box(2).put("Neighbor");
            const mat = D.materials.new("Surface");
            mat.diffuse_color = [0.1, 0.25, 0.75, 1];
            const part = D.objects.get("Part");
            part.active_material = mat;
            C.view_layer.objects.active = part;
        "#}))?;
        let code = r#"
            const part = C.object;
            part.active_material.diffuse_color[0] = 0.2;
            C.scene.render.fps = 12;
            ba.shape.doc.update("Part", {at:[1,2,3]});
            C.view_layer.update();
            return [part.name, D.objects.keys(), C.scene.render.fps];
        "#;
        let mut fast = Draft { doc: initial.doc.clone(), ..Default::default() };
        let mut full = Draft { doc: initial.doc, ..Default::default() };
        let fast_reply = run(&mut fast, &json!({"code":code}))?;
        let full_reply = run(&mut full, &json!({"code":code, "max_heap_mb":4096}))?;
        assert_eq!(fast_reply["result"], full_reply["result"]);
        assert_eq!(serde_json::to_vec(fast.doc.studio.as_ref())?, serde_json::to_vec(full.doc.studio.as_ref())?);
        assert_eq!(crate::graph::session(&fast.doc)?.root(), crate::graph::session(&full.doc)?.root());
        Ok(())
    }

    #[test]
    fn plain_script_parse_error_uses_original_diagnostic() {
        let code = "const broken = ;";
        let expected = crate::imports::lower_checked(code).unwrap_err();
        let actual = run(&mut Draft::default(), &json!({"code":code})).unwrap_err();
        assert_eq!(actual.to_string(), expected.to_string());
    }
}

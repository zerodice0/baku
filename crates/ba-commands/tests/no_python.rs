//! The default configuration never starts a Python interpreter. Python-dependent operators
//! report how to opt in, while the operators Baku implements natively remain available.
//! Registered Python text blocks and Python drivers beyond the restricted check
//! never run, whatever opens the file.
//! GPU-free; the tests share the process's one engine (crate::support::shared_engine).

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::{BaConfig, CommandError};
use ba_spec::SpecRegistry;
use crate::support::{NativeEngine, shared_engine};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const REFUSED: &str = "so Baku refuses it";

struct Session<'a> {
    eng: &'a mut NativeEngine,
    handlers: HandlerRegistry,
    specs: SpecRegistry,
    state: SessionState,
    cfg: BaConfig,
}

impl<'a> Session<'a> {
    fn new(eng: &'a mut NativeEngine) -> Self {
        let mut session = Self {
            eng,
            handlers: HandlerRegistry::new(),
            specs: SpecRegistry::load_all(),
            state: SessionState::new("teartest-no-python"),
            cfg: BaConfig::default(),
        };
        session.ok("session.reset", json!({}));
        session
    }

    fn call(&mut self, cmd: &str, params: Value) -> Result<Value, CommandError> {
        self.handlers.dispatch(
            cmd,
            &params,
            self.eng,
            &mut self.state,
            &mut self.cfg,
            &self.specs,
        )
    }

    fn ok(&mut self, cmd: &str, params: Value) -> Value {
        self.call(cmd, params.clone())
            .unwrap_or_else(|e| panic!("{cmd} {params} failed: {e:?}"))
    }

    fn run(&mut self, code: &str, params: Value) -> Result<Value, CommandError> {
        self.call("script.run", json!({"code": code, "params": params}))
    }

    /// code stops at a refused operator: its work is running Python, and the lib has none.
    fn refused(&mut self, code: &str, params: Value) {
        let err = self
            .run(code, params)
            .expect_err(&format!("{code}: not refused"));
        assert!(err.message.contains(REFUSED), "{code}: {err:?}");
        assert!(err.message.contains("python_interpreter"), "{code}: {err:?}");
        assert!(
            err.fix_hint
                .as_deref()
                .is_some_and(|hint| hint.contains("Blender's own operators work")),
            "{code}: {err:?}"
        );
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ba-no-python-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Python source that writes marker: it does anything only if an interpreter runs it.
fn writes(marker: &Path) -> String {
    format!("open({:?}, 'w').write('ran')\n", marker.to_string_lossy())
}

/// The operators Blender's own Python modules register (scripts/startup) and the no-python
/// security audit's vectors reached: exec() of a value, a key configuration, an add-on, a preset,
/// node settings, programs started. The ones Baku serves take literals only, and no vector runs.
#[test]
fn python_operators_are_disabled_by_default() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let dir = temp_dir("absent");
        let marker = dir.join("ran.txt");
        let py = dir.join("any.py");
        std::fs::write(&py, writes(&marker)).unwrap();
        let p = json!({"py": py, "marker": marker.to_string_lossy(), "dir": dir});

        // The launchers are native. None runs the file, and none guesses at a missing path.
        for code in [
            "return await bpy.ops.wm.path_open({filepath: ''});",
            "return await bpy.ops['wm']['path_open']({filepath: ''});",
        ] {
            assert_eq!(s.run(code, p.clone()).unwrap()["result"], json!(["CANCELLED"]), "{code}");
        }
        for op in ["preferences.keyconfig_import", "preferences.addon_enable", "script.execute_preset"] {
            s.run(&format!("await bpy.ops.{op}({{filepath: params.py}});"), p.clone())
                .expect_err(op);
            assert!(!marker.exists(), "{op} ran Python");
        }
        let err = s.run("await bpy.ops.image.external_edit({filepath: params.py});", p.clone())
            .expect_err("the external image editor must refuse Python files");
        assert!(err.message.contains("external image editor accepts only supported image files"), "{err:?}");
        // Presets that only assign properties run natively, so the preset operator polls true.
        let poll = s.ok(
            "script.run",
            json!({"code": "return bpy.ops.script.execute_preset.poll();"}),
        );
        assert_eq!(poll["result"], json!(true), "{poll}");
        // wm.context_set_value is native. It writes literals, but must not evaluate Python values.
        let set = "return bpy.ops.wm.context_set_value({data_path: 'scene.frame_end', value: params.value});";
        s.ok("script.run", json!({"code": set, "params": {"value": "77"}}));
        for value in [writes(&marker), "70 + 8".into()] {
            let err = s
                .run(set, json!({"value": value}))
                .expect_err("wm.context_set_value evaluated a Python expression");
            assert!(err.message.contains("Python expressions are not executed"), "{err:?}");
        }
        assert_eq!(s.ok("script.run", json!({"code": "return C.scene.frame_end;"}))["result"], json!(77));
        // Node creation is native. It can parse literals, but must not evaluate Python settings.
        let err = s.run(
            r#"const tree = D.node_groups.new("Probe", "ShaderNodeTree");
                return bpy.ops.node.add_node({type: "ShaderNodeValue",
                    settings: [{name: "label", value: params.expression}]}, {node_tree: tree});"#,
            json!({"expression": writes(&marker)}),
        ).expect_err("node.add_node evaluated a Python expression");
        assert!(err.message.contains("expected a literal, not a Python expression"), "{err:?}");
        assert!(!marker.exists(), "Python ran");
        let _ = std::fs::remove_dir_all(&dir);
    });
}

/// The native operators whose work is running Python (a .py file, a text block as a script, the
/// script reload) report the setting and refuse to start with the default configuration.
#[test]
fn native_operators_that_run_python_are_refused() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let dir = temp_dir("native");
        let marker = dir.join("ran.txt");
        let py = dir.join("any.py");
        std::fs::write(&py, writes(&marker)).unwrap();
        let p = json!({"py": py, "source": writes(&marker)});

        s.refused(
            "await bpy.ops.script.python_file_run({filepath: params.py});",
            p.clone(),
        );
        s.refused(
            "const t = D.texts.new('run.py'); t.from_string(params.source); await bpy.ops.text.run_script({});",
            p.clone(),
        );
        s.refused("await bpy.ops.script.reload({});", p.clone());
        assert!(!marker.exists(), "Python ran");

        // The runtime reports no Python interpreter and refuses the Python operators.
        for op in ["script.python_file_run", "script.reload", "text.run_script"] {
            let described = s.ok("schema.describe", json!({"id": op, "kind": "operator"}));
            assert_eq!(described["headless_safe"], json!(false), "{op}: {described}");
            assert!(
                described["poll_error"].as_str().is_some_and(|why| why.contains("Python is disabled")),
                "{op}: {described}"
            );
            let poll = s.ok(
                "script.run",
                json!({"code": format!("return Boolean(bpy.ops.{op}.poll());")}),
            )["result"]
                .clone();
            assert_eq!(poll, json!(false), "{op} poll must be false");
        }

        // Native operators that run no Python work, as Blender's C ones always did.
        let out = s.ok(
            "script.run",
            json!({"code": "return await bpy.ops.mesh.primitive_cube_add({size: 1});"}),
        );
        assert_eq!(out["result"], json!(["FINISHED"]), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn operator_schema_accounts_for_python_configuration() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let params = json!({"id":"script.python_file_run", "kind":"operator"});
        let disabled = s.ok("schema.describe", params.clone());
        assert_eq!(disabled["headless_safe"], false, "{disabled}");
        assert!(disabled["poll_error"].as_str().is_some_and(|why| why.contains("Python is disabled")));

        s.cfg.python_interpreter = "python3".into();
        let configured = s.ok("schema.describe", params);
        assert_eq!(configured["headless_safe"], true, "{configured}");
        assert!(configured["poll_error"].is_null(), "{configured}");
    });
}

/// The operators Blender's own Python modules provided and that Baku needs are native here:
/// bpy.ops calls reach the bl_ops crate, which builds the same data. A torus with its UVs, a
/// randomized transform, a subdivision modifier, a lightmap UV pack, alignment.
#[test]
fn the_operators_baku_needs_are_native() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let out = s.ok(
            "script.run",
            json!({"code": "await bpy.ops.mesh.primitive_torus_add({major_segments: 16, minor_segments: 8, location: [1, 2, 3]});\nconst torus = C.active_object;\nconst counts = [torus.data.vertices.length, torus.data.polygons.length, torus.data.uv_layers.length];\nawait bpy.ops.object.randomize_transform({loc: [1, 1, 1], random_seed: 3});\nawait bpy.ops.object.subdivision_set({level: 2});\nawait bpy.ops.uv.lightmap_pack({});\nawait bpy.ops.object.align({});\nreturn [torus.name, counts, torus.modifiers.length, torus.modifiers[0].type, torus.location[0] !== 1];"}),
        );
        assert_eq!(
            out["result"],
            json!(["Torus", [128, 128, 1], 1, "SUBSURF", true]),
            "{out}"
        );
    });
}

/// A .blend carrying a registered text block and a Python driver, both
/// writing markers: nothing runs when session.open loads it, when wm.open_mainfile loads it with
/// use_scripts, when its driver is evaluated or when it renders. Drivers are as before for the
/// expressions the native evaluator accepts; a channel that needs Python is blocked.
#[test]
fn scripts_a_file_carries_never_run() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        let dir = temp_dir("file");
        let blend = dir.join("evil.blend");
        let (text, driver) = (dir.join("text.txt"), dir.join("driver.txt"));
        s.ok(
            "script.run",
            json!({"code": "const sc = C.scene;\nawait bpy.ops.mesh.primitive_cube_add({size: 2});\nconst cube = C.active_object;\ncube.name = 'DriverCube';\nconst cam = D.objects.new('Cam', D.cameras.new('Cam'));\nsc.collection.objects.link(cam);\ncam.location = [5, -5, 4];\ncam.rotation_euler = [1.0, 0, 0.785];\nsc.camera = cam;\nconst t = D.texts.new('evil.py');\nt.from_string(params.text);\nt.use_module = true;\nconst ad = cube.animation_data_create();\nconst drive = (index, expression) => {\n  const d = ad.drivers.new('location', index).driver;\n  d.type = 'SCRIPTED';\n  d.expression = expression;\n};\ndrive(0, 'frame * 2.0');\ndrive(1, 'len([10, 20, 30]) + frame');\ndrive(2, \"(__import__('pathlib').Path(\" + JSON.stringify(params.driver) + \").write_text('ran'), 7.0)[1]\");\nsc.render.engine = 'CYCLES';\nsc.cycles.samples = 1;\nsc.render.resolution_x = 32;\nsc.render.resolution_y = 32;\n", "params": {"text": writes(&text), "driver": driver.to_string_lossy()}}),
        );
        s.ok("session.save", json!({"path": blend}));
        let ran = || {
            [&text, &driver]
                .into_iter()
                .filter(|marker| marker.exists())
                .map(|marker| marker.file_name().unwrap().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };

        s.ok("session.open", json!({"path": blend}));
        assert_eq!(ran(), Vec::<String>::new(), "session.open");

        // The file operators replace the open file as Blender's do. use_scripts still finds no
        // interpreter, whichever file they read; a registered Python block is reported and left
        // unrun rather than failing the open.
        for (op, args, status) in [
            ("wm.open_mainfile", format!("{{filepath: {}}}", json!(blend)), "FINISHED"),
            ("wm.open_mainfile", format!("{{filepath: {}, use_scripts: true}}", json!(blend)), "FINISHED"),
            ("wm.revert_mainfile", "{}".to_string(), "FINISHED"),
            ("wm.revert_mainfile", "{use_scripts: true}".to_string(), "FINISHED"),
            ("wm.read_homefile", "{}".to_string(), "FINISHED"),
            ("wm.read_factory_settings", "{}".to_string(), "FINISHED"),
        ] {
            for context in ["", ", {active_object: 'DriverCube'}"] {
                s.ok("session.open", json!({"path": blend}));
                let called = s.call("script.run", json!({"code": format!("return await bpy.ops.{op}({args}{context});")}));
                let called = called.unwrap();
                assert_eq!(called["result"], json!([status]), "{op}{context}: {called}");
                s.ok("script.run", json!({"code": "C.scene.frame_set(4); C.view_layer.update(); return 1;"}));
                assert_eq!(ran(), Vec::<String>::new(), "{op} must not run a file's Python");
            }
        }
        // bpy.app.autoexec stays false: use_scripts has nothing to honour it with.
        let out = s.ok("script.run", json!({"code": "return bpy.app.autoexec;"}));
        assert_eq!(out["result"], json!(false), "auto-run stays off: {out}");

        s.ok("session.open", json!({"path": blend}));
        let out = s.ok(
            "script.run",
            json!({"code": "C.scene.frame_set(5);\nconst ev = D.objects.get('DriverCube').evaluated_get(C.evaluated_depsgraph_get());\nreturn [ev.location[0], ev.location[1]];"}),
        );
        // Both native expressions evaluate even though a third channel requests Python.
        assert_eq!(out["result"], json!([10, 8]), "{out}");
        assert_eq!(
            ran(),
            Vec::<String>::new(),
            "session.open after use_scripts"
        );

        s.ok(
            "render.frame",
            json!({"path": dir.join("frame.png"), "engine": "CYCLES"}),
        );
        assert_eq!(ran(), Vec::<String>::new(), "render.frame");
        let _ = std::fs::remove_dir_all(&dir);
    });
}

/// The engine's file generation advances whenever Main is replaced, and an RNA wrapper made in
/// the old file cannot be dereferenced in the new one: it reports `RNA_REMOVED`/stale instead of
/// reading freed memory. Covers session.open and session.reset, with and without a selection.
#[test]
fn file_generation_advances_and_stale_handles_fail_cleanly() {
    shared_engine(|eng| {
        let dir = temp_dir("generation");
        let mut s = Session::new(eng);
        let generation = std::cell::Cell::new(s.eng.file_generation());
        let advanced = |s: &Session<'_>, label: &str| {
            let now = s.eng.file_generation();
            let prev = generation.get();
            assert!(
                now > prev,
                "{label}: file_generation must advance monotonically ({prev} -> {now})"
            );
            generation.set(now);
        };

        s.ok(
            "session.reset",
            json!({"width": 64, "height": 48, "samples": 1}),
        );
        advanced(&s, "session.reset");
        // A scene built through the binding, saved to a file, so open/reset replace a real Main.
        s.ok(
            "script.run",
            json!({"code": "const me = D.meshes.new('PriorMesh'); me.from_pydata([[0,0,0],[1,0,0],[1,1,0]], [], [[0,1,2]]); const ob = D.objects.new('PriorKeep', me); C.scene.collection.objects.link(ob); return 1;"}),
        );
        let prior = dir.join("prior.blend");
        s.ok("session.save", json!({"path": prior}));
        let other = dir.join("other.blend");
        s.ok(
            "script.run",
            json!({"code": "const me = D.meshes.new('OtherMesh'); me.from_pydata([[0,0,0],[1,0,0],[1,1,0]], [], [[0,1,2]]); const ob = D.objects.new('OtherOb', me); C.scene.collection.objects.link(ob); return 1;"}),
        );
        s.ok("session.save", json!({"path": other}));

        // Without a selection: a plain open, then a reset, each replaces Main once.
        s.ok("session.open", json!({"path": prior.clone()}));
        advanced(&s, "session.open without a selection");
        s.ok("session.reset", json!({}));
        advanced(&s, "session.reset after open");

        // With a selection and an active object: the dedicated API re-acquires the context, and
        // the generation still advances exactly as it does without one.
        s.ok("session.open", json!({"path": prior.clone()}));
        advanced(&s, "session.open before changing the selection");
        s.ok(
            "script.run",
            json!({"code": "for (const o of D.objects) o.select_set(true); C.view_layer.objects.active = D.objects.get('PriorKeep'); return [D.objects.length, C.view_layer.objects.active.name];"}),
        );
        assert_eq!(s.eng.file_generation(), generation.get());
        s.ok("session.open", json!({"path": other}));
        advanced(&s, "session.open with a selection");

        // Stale Object + Mesh wrappers across session.open, with the selection present.
        s.ok("session.open", json!({"path": prior.clone()}));
        advanced(&s, "session.open before the stale open probe");
        let code = format!(
            "for (const o of D.objects) o.select_set(true);
\
             const ob = D.objects.get('PriorKeep');
\
             const me = ob.data;
\
             await ba.session.open({{path: {}}});
\
             const out = {{}};
\
             for (const [name, f] of [['object', () => ob.name], ['mesh', () => me.vertices.length]]) {{
\
               try {{ out[name] = ['live', String(f())]; }} catch (e) {{ out[name] = ['stale', e.message]; }}
\
             }}
\
             return out;",
            json!(other.to_string_lossy())
        );
        let out = s.ok("script.run", json!({"code": code}));
        advanced(&s, "session.open within script.run");
        for key in ["object", "mesh"] {
            let row = out["result"][key]
                .as_array()
                .unwrap_or_else(|| panic!("{key}: {out}"));
            assert_eq!(row[0], json!("stale"), "{key}: {out}");
            assert!(
                row[1].as_str().unwrap_or("").contains(
                    "session.open replaced the document, re-read the data-block from bpy.context or bpy.data"
                ),
                "{key} must name the replacement: {out}"
            );
        }

        // Stale Object + Scene wrappers across session.reset, without a selection.
        s.ok("session.reset", json!({}));
        advanced(&s, "session.reset before the stale probe");
        s.ok("session.open", json!({"path": prior.clone()}));
        advanced(&s, "session.open before the stale reset probe");
        let code = "const ob = D.objects.get('PriorKeep');
\
                    const sc = C.scene;
\
                    await ba.session.reset({});
\
                    const out = {};
\
                    for (const [name, f] of [['object', () => ob.name], ['scene', () => sc.name]]) {
\
                      try { out[name] = ['live', String(f())]; } catch (e) { out[name] = ['stale', e.message]; }
\
                    }
\
                    return out;";
        let out = s.ok("script.run", json!({"code": code}));
        advanced(&s, "session.reset within script.run");
        for key in ["object", "scene"] {
            let row = out["result"][key]
                .as_array()
                .unwrap_or_else(|| panic!("{key}: {out}"));
            assert_eq!(row[0], json!("stale"), "{key}: {out}");
            assert!(
                row[1].as_str().unwrap_or("").contains(
                    "session.reset replaced the document, re-read the data-block from bpy.context or bpy.data"
                ),
                "{key} must name the replacement: {out}"
            );
        }

        // The engine is healthy after every stale wrapper: a fresh script sees the new file.
        s.ok("session.open", json!({"path": prior.clone()}));
        let out = s.ok(
            "script.run",
            json!({"code": "return [D.objects.get('PriorKeep').name, C.scene.name];"}),
        );
        assert_eq!(out["result"][0], json!("PriorKeep"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    });
}

/// Driver repair lifecycle: a blocked Python expression is reported as python_blocked and invalid
/// without writing its channel; editing it to a simple expression clears both flags and yields the real
/// value in the same session (no reload); editing it back blocks it again.
#[test]
fn blocked_driver_repair_clears_and_reappears_in_place() {
    shared_engine(|eng| {
        let mut s = Session::new(eng);
        s.ok("session.reset", json!({}));
        s.ok(
            "script.run",
            json!({"code": "const ob = D.objects.new('Drv', null);
C.scene.collection.objects.link(ob);
const d = ob.driver_add('location', 0).driver;
d.type = 'SCRIPTED';
d.expression = \"__import__('math').sqrt(9)\";
return 1;"}),
        );

        // Health and the binding agree: blocked, invalid, and the channel was not overwritten.
        let validate = s.ok("scene.validate", json!({}));
        let blocked = validate["issues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|issue| issue["code"] == "invalid_driver")
            .unwrap_or_else(|| panic!("blocked driver not reported: {validate}"));
        assert_eq!(
            blocked["driver_blocked"]["reason"],
            json!("python_blocked"),
            "{blocked}"
        );
        assert_eq!(
            blocked["driver_blocked"]["evaluated"],
            json!(false),
            "{blocked}"
        );
        let inspect = s.ok("scene.object_inspect", json!({"name": "Drv"}));
        let driver = &inspect["drivers"][0];
        assert_eq!(driver["expression"], json!("__import__('math').sqrt(9)"), "{inspect}");
        assert_eq!(driver["is_valid"], json!(false), "{inspect}");
        let value = s.ok(
            "script.run",
            json!({"code": "C.scene.frame_set(5);
const ev = D.objects.get('Drv').evaluated_get(C.evaluated_depsgraph_get());
return ev.location[0];"}),
        );
        assert_eq!(
            value["result"].as_f64(),
            Some(0.0),
            "blocked driver leaves the authored channel unchanged"
        );

        // The repair is an in-place edit: the next evaluation succeeds and clears both flags.
        s.ok(
            "script.run",
            json!({"code": "D.objects.get('Drv').animation_data.drivers[0].driver.expression = 'frame * 2.0';
return 1;"}),
        );
        let value = s.ok(
            "script.run",
            json!({"code": "C.scene.frame_set(5);
const ev = D.objects.get('Drv').evaluated_get(C.evaluated_depsgraph_get());
return ev.location[0];"}),
        );
        assert_eq!(
            value["result"].as_f64(),
            Some(10.0),
            "repaired driver evaluates to frame * 2.0"
        );
        let validate = s.ok("scene.validate", json!({}));
        assert!(
            !validate["issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|issue| issue["code"] == "invalid_driver"),
            "a repaired driver must not stay invalid or python_blocked: {validate}"
        );
        let inspect = s.ok("scene.object_inspect", json!({"name": "Drv"}));
        assert_eq!(inspect["drivers"][0]["is_valid"], json!(true), "{inspect}");
        assert_eq!(
            inspect["drivers"][0]["expression"],
            json!("frame * 2.0"),
            "{inspect}"
        );

        let value = s.ok(
            "script.run",
            json!({"code": "const ob = D.objects.get('Drv');
ob.animation_data.drivers[0].driver.expression = 'frame == 6 and 1 / 0 or frame * 2';
ob.driver_add('location', 1).driver.expression = 'frame + 1';
const other = D.objects.new('Reader', null);
C.scene.collection.objects.link(other);
const reader = other.driver_add('location', 0).driver;
reader.expression = 'source * 3';
const variable = reader.variables.new();
variable.name = 'source';
variable.type = 'SINGLE_PROP';
variable.targets[0].id = ob;
variable.targets[0].data_path = 'location[0]';
C.scene.frame_set(6);
const evaluated = ob.evaluated_get(C.evaluated_depsgraph_get());
return [[ob.location.x, ob.location.y], [evaluated.location.x, evaluated.location.y], other.location.x];"}),
        );
        assert_eq!(value["result"], json!([[0, 7], [0, 7], 0]), "{value}");
        assert!(value["warnings"].as_array().unwrap().iter().any(|warning| {
            let warning = warning.as_str().unwrap_or_default();
            warning.contains("'Drv'") && warning.contains("location[0]") && warning.contains("1 / 0")
        }), "{value}");

        // Editing it back to a Python expression blocks it again in the same session.
        s.ok(
            "script.run",
            json!({"code": "D.objects.get('Drv').animation_data.drivers[0].driver.expression = \"__import__('math').sqrt(16)\";
return 1;"}),
        );
        let value = s.ok(
            "script.run",
            json!({"code": "C.scene.frame_set(5);
const ev = D.objects.get('Drv').evaluated_get(C.evaluated_depsgraph_get());
return ev.location[0];"}),
        );
        assert_eq!(
            value["result"].as_f64(),
            Some(0.0),
            "a re-blocked driver evaluates to 0, as Blender with auto-run off does"
        );
        let validate = s.ok("scene.validate", json!({}));
        let blocked = validate["issues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|issue| issue["code"] == "invalid_driver")
            .unwrap_or_else(|| panic!("re-blocked driver not reported: {validate}"));
        assert_eq!(
            blocked["driver_blocked"]["reason"],
            json!("python_blocked"),
            "{blocked}"
        );
        let value = s.ok("script.run", json!({"code": "const ob = D.objects['Drv'];
ob.driver_remove('location', 0); ob.driver_add('location', 0).driver.expression = '1 / 0';
C.scene.frame_set(7); return ob.location.x;"}));
        assert_eq!(value["result"], json!(0), "a new driver must not inherit a removed driver's sample");
    });
}

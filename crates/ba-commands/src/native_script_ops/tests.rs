//! Tests of the native script host against a real document engine.

use super::*;
use ba_core::dom::{Kind, NativeEngine, ResetSpec};
use ba_protocol::{BaConfig, CommandError, ErrorCode};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[path = "tests/freestyle.rs"]
mod freestyle;
mod apidata;
mod object_edit;
mod operator_authoring;
mod scene_edit;
mod background_data;
mod timeline_context;

fn factory() -> NativeEngine {
    static BYTES: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    let bytes = BYTES.get_or_init(|| {
        ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()
        .unwrap()
    });
    NativeEngine::from_bytes(bytes).unwrap()
}

/// A folder's real path as a program writes it: without Windows' verbatim prefix, which does
/// not survive forward slashes.
fn real(path: &Path) -> PathBuf {
    let path = path.canonicalize().unwrap();
    match path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(plain) if !plain.starts_with("UNC") => PathBuf::from(plain),
        _ => path,
    }
}

fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// A session's commands, recorded: `scene.touch` moves the cube, `render.frame` fails unless
/// it is given a path to write, `image.save` writes a tracked file under the program's root,
/// `test.panic` panics, the rest echo their parameters.
struct Recorder {
    calls: Vec<(String, Value)>,
    files: RunFiles,
    cancel: std::sync::Arc<AtomicBool>,
    scratch: PathBuf,
    review: Option<PathBuf>,
    extensions: Option<PathBuf>,
    /// The mesh commands run the session's own handlers.
    native: bool,
}

impl CommandHost for Recorder {
    fn commands(&self) -> std::borrow::Cow<'static, [String]> {
        [
            "scene.inspect",
            "scene.touch",
            "scene.lint",
            "mesh.compare",
            "camera.fit",
            "image.save",
            "session.save",
            "session.info",
            "render.frame",
            "snapshot.save",
            "config.set",
            "script.run",
            "job.list",
            "test.panic",
            "test.cancel",
            "session.reset",
            "mesh.from_buffers",
            "mesh.decimate",
            "mesh.sculpt_strokes",
            "test.nested",
        ]
        .map(String::from)
        .to_vec().into()
    }

    fn writes_scene(&self, cmd: &str, _params: &Value) -> bool {
        matches!(cmd, "scene.touch" | "mesh.decimate" | "mesh.sculpt_strokes")
    }

    fn admit(&self, cmd: &str, params: &Value) -> Result<(), CommandError> {
        if cmd == "session.save" && !params["path"].is_string() {
            return Err(CommandError::new(
                ErrorCode::ValidationError,
                "path: expected a string",
            ));
        }
        Ok(())
    }

    fn dispatch(
        &mut self,
        engine: &mut NativeEngine,
        cmd: &str,
        params: Value,
    ) -> Result<Value, CommandError> {
        self.calls.push((cmd.to_string(), params.clone()));
        match cmd {
            "scene.touch" => {
                let cube = engine.find(Kind::Object, "Cube")?;
                engine.set_vec(cube, "location", &[9., 9., 9.])?;
                Ok(json!({"ok": true}))
            }
            "render.frame" => match params["path"].as_str() {
                Some(path) if params.get("samples").is_none() => {
                    std::fs::write(path, b"an image").unwrap();
                    let review = self
                        .scratch
                        .join(format!("preview-{}.png", self.calls.len()));
                    std::fs::write(&review, b"a small image").unwrap();
                    Ok(json!({
                        "path": path, "bytes": 8, "camera": "Camera", "is_new": true,
                        "preview": {"path": review},
                        "stats": {"width": 4, "height": 4, "mean_luma": 0.123456789, "is_blank": false, "histogram": [1, 2]},
                    }))
                }
                _ => Err(CommandError::new(ErrorCode::InvalidState, "no renderer")
                    .with_hint("Start one.")),
            },
            "scene.inspect" => Ok(json!({
                "nested": in_script(),
                "rooted": active_jail().is_some_and(|jail| jail.root.is_some()),
                "params": params,
            })),
            // A command's own tracked write: under the program's root, through the journal.
            "image.save" => {
                let jail = active_jail().expect("a program is running");
                let mut key = None;
                let files = &mut self.files;
                let path = jail.write(
                    "write",
                    params["path"].as_str().unwrap_or_default(),
                    b"pixels",
                    &mut |full| {
                        key = files.before_write(full)?;
                        Ok(())
                    },
                )?;
                if let Some(key) = key {
                    self.files.after_write(&key);
                }
                Ok(json!({"path": path}))
            }
            // The session's own handler, as its dispatch reaches it.
            "mesh.from_buffers" | "mesh.decimate" | "mesh.sculpt_strokes" if self.native => {
                let mut state =
                    crate::SessionState::new(format!("script-host-test-{}", std::process::id()));
                let mut config = BaConfig::default();
                crate::native_core_ops::NativeRegistry::new().dispatch(
                    cmd,
                    &params,
                    engine,
                    &mut state,
                    &mut config,
                    &ba_spec::SpecRegistry::load_all(),
                )
            }
            "test.panic" => panic!("a handler panicked"),
            "test.cancel" => {
                self.cancel.store(true, Ordering::SeqCst);
                Ok(json!({}))
            }
            "snapshot.save" if params["name"] == "fail" => {
                Err(CommandError::new(ErrorCode::InvalidState, "no room"))
            }
            "snapshot.save" => Ok(json!({})),
            "session.save" if params["copy"] == true => {
                let path = params["path"].as_str().unwrap_or_default();
                std::fs::write(path, b"a copy of the scene").unwrap();
                Ok(json!({"path": path, "bytes": 19}))
            }
            "session.save" => Ok(json!({"path": params["path"]})),
            // A handler that tries to run a program of its own.
            "test.nested" => {
                let scratch = tempfile::tempdir().unwrap();
                let config = BaConfig::default();
                let mut inner = NoCommands::new(scratch.path(), &config);
                let mut session = Session {
                    engine,
                    config: &config,
                    scratch_dir: scratch.path(),
                    command_count: 2,
                    commands: &mut inner,
                    cancel: None,
                };
                let program = run(
                    &mut session,
                    &json!({"code": "return 1;"}),
                    ScriptOrigin::Caller,
                );
                let blocks = run_text_scripts(&mut session, &json!({}));
                Ok(json!([
                    program.unwrap_err().message,
                    blocks.unwrap_err().message
                ]))
            }
            _ => Ok(json!({"cmd": cmd, "params": params})),
        }
    }

    fn files(&mut self) -> &mut dyn FileTracking {
        &mut self.files
    }

    fn save_copy(
        &mut self,
        engine: &mut NativeEngine,
        params: Value,
        published: &Path,
        publish: &mut dyn FnMut(Value) -> Result<Value, CommandError>,
    ) -> Result<Value, CommandError> {
        self.calls
            .push(("save_copy".to_string(), json!({"path": published})));
        let value = self.dispatch(engine, "session.save", params)?;
        publish(value)
    }

    fn review_slot(&mut self) -> Option<&mut Option<PathBuf>> {
        Some(&mut self.review)
    }

    fn extensions_project(&self) -> Option<PathBuf> {
        self.extensions.clone()
    }
}

#[path = "vse_tests.rs"]
mod vse;
#[path = "rigid_tests.rs"]
mod rigid_tests;
#[path = "fluid_tests.rs"]
mod fluid_tests;

struct Bench {
    engine: NativeEngine,
    config: BaConfig,
    scratch: tempfile::TempDir,
    host: Recorder,
    cancel: Option<CancelCheck>,
}

impl Bench {
    fn new() -> Self {
        let scratch = tempfile::tempdir().unwrap();
        let config = BaConfig::default();
        let flag = std::sync::Arc::new(AtomicBool::new(false));
        let check = std::sync::Arc::clone(&flag);
        Self {
            engine: factory(),
            host: Recorder {
                calls: Vec::new(),
                files: RunFiles::new(scratch.path(), config.file_rollback_max_bytes),
                cancel: flag,
                scratch: scratch.path().to_path_buf(),
                review: None,
                extensions: None,
                native: false,
            },
            config,
            scratch,
            cancel: Some(std::sync::Arc::new(move || check.load(Ordering::SeqCst))),
        }
    }

    fn session(&mut self) -> Session<'_> {
        Session {
            engine: &mut self.engine,
            config: &self.config,
            scratch_dir: self.scratch.path(),
            command_count: 1,
            commands: &mut self.host,
            cancel: self.cancel.clone(),
        }
    }
    fn request(&mut self, params: Value) -> Result<Value, CommandError> {
        handle_run(&mut self.session(), &params)
    }

    fn run(&mut self, code: &str) -> Result<Value, CommandError> {
        self.request(json!({"code": code}))
    }

    #[track_caller]
    fn result(&mut self, code: &str) -> Value {
        match self.run(code) {
            Ok(value) => value["result"].clone(),
            Err(error) => panic!(
                "{}: {:?} {:?}",
                error.message, error.fix_hint, error.details
            ),
        }
    }

    #[track_caller]
    fn fails(&mut self, code: &str) -> CommandError {
        match self.run(code) {
            Ok(value) => panic!("expected a failure, got {value}"),
            Err(error) => error,
        }
    }

    fn cube_location(&self) -> Value {
        let cube = self.engine.find(Kind::Object, "Cube").unwrap();
        self.engine.get_json(cube, "location").unwrap()
    }
}

#[test]
fn script_prelude_binds_every_private_bytecode_dependency() {
    let globals = super::modules::prelude_private_dependencies();
    // Read the bindings in a regular script: typeof alone would hide missing globals.
    let identifiers = globals.iter().map(String::as_str).collect::<Vec<_>>().join(",");
    let mut bench = Bench::new();
    assert_eq!(bench.result(&format!("return [[{identifiers}].length, Vector([1,2,3])[2]];")),
        json!([globals.len(), 3]));
}

#[test]
fn typed_iteration_preserves_iterator_overrides_and_dataview_coercion() {
    let mut bench = Bench::new();
    let value = bench.result(r#"
        const bytes = new DataView(new ArrayBuffer(8));
        const vector = new Float32Array([0.5,-0.25,1.25]);
        function read(v) {
            let sum=0;
            for (const x of v) {
                bytes.setFloat64(0,x,true);
                sum += bytes.getFloat64(0,true);
            }
            return sum;
        }
        let sum=0;
        for (let i=0;i<512;i++) sum += read(vector);
        let calls=0;
        vector[Symbol.iterator]=function*() {
            yield {valueOf(){calls++;return 3.5;}};
            yield -1.25;
        };
        return [sum, read(vector), calls];
    "#);
    assert_eq!(value, json!([768, 2.25, 1]));
}

#[test]
fn hair_particle_rna_matches_original_frame_and_key_values() {
    let mut bench = Bench::new();
    bench.result(r#"
        const o=D.objects.get('Cube'); o.select_set(true); C.view_layer.objects.active=o;
        bpy.ops.object.particle_system_add();
        const s=o.particle_systems[0].settings; s.type='HAIR'; s.count=3; s.hair_length=0.4;
        return 1;
    "#);
    let value = bench.result(r#"
        C.scene.frame_set(6);
        const o=D.objects.get('Cube');
        const rows=o.evaluated_get(C.evaluated_depsgraph_get()).particle_systems[0].particles;
        const row=rows[0], key=row.hair_keys[1];
        return [rows.length,row.location.toArray(),row.hair_keys.length,key.co.toArray(),
            key.co_local.toArray(),key.time,key.weight,row.is_visible,row.alive_state];
    "#);
    assert_eq!(value, json!([3, [0.7644227743148804,0.8473173379898071,1.399999976158142], 6,
        [0.7644227743148804,0.8473173379898071,1.0800000429153442], [0,0,0.08000000566244125],
        20,0.800000011920929,true,"DEAD"]));
    let bulk = bench.result(r#"
        const o=D.objects.get('Cube');
        const rows=o.evaluated_get(C.evaluated_depsgraph_get()).particle_systems[0].particles;
        const positions=new Float32Array(rows.length*3);
        rows.foreach_get('location', positions);
        function same(a,b) { return a.length === b.length && a.every((v,i) => Object.is(v,b[i])); }
        const snapshot=rows.map(p=>p.location.toArray()).flat();
        // Read a late strand before its predecessors; offsets and wrapper identity
        // must be independent of the order in which the caller reads the snapshot.
        const last=rows.at(-1), strand=last.hair_keys, key=strand[1];
        const coords=new Array(strand.length*3);
        strand.foreach_get('co', coords);
        const times=new Float32Array(strand.length);
        strand.foreach_get('time', times);
        const expected = key.co.toArray();
        const iterated = [...key.co];
        key.co.y = key.co.y + 1;
        const retained = last.hair_keys[1].co;
        return [
            same(snapshot,positions),
            same([...strand].map(k=>k===key ? expected : k.co.toArray()).flat(),coords),
            same(strand.map(k=>k.time),times),
            last===rows[2] && strand!==last.hair_keys && key===last.hair_keys[1],
            rows[0].hair_keys[0]!==strand[0] && rows[0].hair_keys[0].co.x!==strand[0].co.x,
            Array.isArray(rows) && Array.isArray(strand) && !Object.isFrozen(strand) && !Object.isFrozen(rows),
            same(iterated,expected) && retained===key.co && retained.y===Math.fround(expected[1]+1),
        ];
    "#);
    assert_eq!(bulk, json!([true, true, true, true, true, true, true]));
}

#[test]
fn emitter_birth_settings_preserve_tangent_motion_bits() {
    let mut bench = Bench::new();
    bench.result(r#"
        const o=D.objects.get('Cube'); o.select_set(true); C.view_layer.objects.active=o;
        bpy.ops.object.particle_system_add();
        const s=o.particle_systems[0].settings;
        s.count=8; s.frame_end=8; s.lifetime=50; s.normal_factor=1.25; s.tangent_factor=0.4; s.tangent_phase=0.3;
        return 1;
    "#);
    let value = bench.result(r#"
        C.scene.frame_set(6);
        const o=D.objects.get('Cube');
        const rows=o.evaluated_get(C.evaluated_depsgraph_get()).particle_systems[0].particles;
        const row=rows[0];
        return [rows.length,row.location.toArray(),row.velocity.toArray(),row.prev_location.toArray(),
            row.birth_time,row.die_time,row.alive_state];
    "#);
    assert_eq!(value, json!([8, [0.8291441798210144,0.8943400382995605,1.0537999868392944],
        [0.32360681891441345,0.23511408269405365,-0.7120000123977661],
        [0.8161998987197876,0.8849354982376099,1.0744320154190063], 1,51,"ALIVE"]));
}

#[test]
fn studio_records_are_resent_only_when_they_changed() {
    let mut bench = Bench::new();
    let params = json!({"what": "class", "name": "OBJECT_PT_transform"});
    let mut draw = |bench: &mut Bench, etag: Value| {
        let started = std::time::Instant::now();
        let request = json!({"params": params, "etag": etag});
        let reply = ui_records(&mut bench.session(), &[request]).unwrap().remove(0);
        eprintln!("interface record: {:?}", started.elapsed());
        assert!(reply["error"].is_null(), "{reply}");
        reply
    };
    let first = draw(&mut bench, Value::Null);
    assert!(first["record"].is_string(), "{first}");
    assert_eq!(draw(&mut bench, first["etag"].clone()), json!({"same": true}));
    bench.result("C.object.location.x = 3; return true;");
    let moved = draw(&mut bench, first["etag"].clone());
    assert!(moved["record"].is_string() && moved["etag"] != first["etag"], "{moved}");
    assert_eq!(draw(&mut bench, moved["etag"].clone()), json!({"same": true}));
}

// The paths interface records name their owners by, as Blender's `path_from_id` answers.
#[test]
fn records_below_a_data_block_have_their_full_path() {
    let mut bench = Bench::new();
    let paths = bench.result(
        "return [C.tool_settings.gpencil_sculpt.path_from_id(), C.tool_settings.gpencil_sculpt.guide.path_from_id(), \
         C.scene.cursor.path_from_id(), C.scene.transform_orientation_slots[1].path_from_id(), \
         C.view_layer.layer_collection.path_from_id(), C.window.screen.areas[0].spaces[0].path_from_id()];",
    );
    assert_eq!(paths, json!([
        "tool_settings.gpencil_sculpt", "tool_settings.gpencil_sculpt.guide", "cursor",
        "transform_orientation_slots[1]", "view_layers[\"ViewLayer\"].layer_collection", "areas[0].spaces[0]",
    ]));
}

/// A library file holding the factory scene, and its directory.
fn library() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = real(dir.path()).join("lib.blend");
    factory().save(&path).unwrap();
    (dir, slashes(&path))
}

#[test]
fn buffered_keyframes_publish_on_read_and_respect_script_rollback() {
    let program = r#"
        const o = D.objects['Cube'];
        for (let f=1; f<=17; f++) {
            o.location.x = f % 6;
            o.keyframe_insert('location', {index:0, frame:f});
            if (o.location.x !== f % 6) throw Error('held location changed');
            BARRIER
        }
        const curve = o.animation_data.action.fcurves[0];
        return [curve.keyframe_points.length, curve.evaluate(16)];
    "#;
    let mut eager = Bench::new();
    let mut buffered = Bench::new();
    assert_eq!(eager.result(&program.replace("BARRIER", "void o.animation_data;")), json!([17, 4]));
    assert_eq!(buffered.result(&program.replace("BARRIER", "")), json!([17, 4]));
    assert_eq!(buffered.engine.exact_save(), eager.engine.exact_save());

    let extra = r#"
        const o = D.objects['Cube'];
        for (let f=18; f<=22; f++) {
            o.location.x = f;
            o.keyframe_insert('location', {index:0, frame:f});
        }
        throw Error('stop');
    "#;
    buffered.fails(extra);
    assert_eq!(buffered.engine.exact_save(), eager.engine.exact_save());
    assert!(buffered.request(json!({"code": extra, "atomic": false})).is_err());
    assert_eq!(buffered.result(
        "return D.objects['Cube'].animation_data.action.fcurves[0].keyframe_points.length;"
    ), 22);
}

#[test]
fn data_and_context_read_the_document() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("return [D.objects.keys(), D.meshes.length, C.scene.name, C.scene.frame_current, C.object.name, D.filepath, typeof globalThis.D, C.mode];"),
        json!([["Camera", "Cube", "Light"], 1, "Scene", 1, "Camera", "", "object", "OBJECT"])
    );
    assert_eq!(
        bench.result("const ob = D.objects.get('Cube'); return [ob === D.objects['Cube'], ob === C.scene.objects.get('Cube'), ob.type, ob.data.name, D.objects.get('Nope'), D.objects.get('Nope', 3), D.objects['Nope'] === undefined, D.objects.find('Cube'), [...D.objects].length];"),
        json!([true, true, "MESH", "Cube", null, 3, true, 1, 3])
    );
    // A read changes nothing, so the result reports no change.
    assert!(
        bench
            .run("return D.objects.length;")
            .unwrap()
            .get("changed")
            .is_none()
    );
}

#[test]
fn writes_reach_the_document_and_live_vectors_write_through() {
    let mut bench = Bench::new();
    let out = bench
        .run("const ob = D.objects.get('Cube'); ob.location = [1, 2, 3]; ob.location.x = 5; ob.scale[2] = 4; ob.rotation_euler = new Float32Array([0, 0, 1]); return [ob.location.toArray(), [...ob.scale], ob.rotation_euler.z, ob.rotation_euler.order, ob.location.length, ob.matrix_world.to_translation().toArray()];")
        .unwrap();
    assert_eq!(
        out["result"],
        json!([[5, 2, 3], [1, 1, 4], 1, "XYZ", 6.164413928985596, [5, 2, 3]])
    );
    assert_eq!(out["changed"]["objects"]["changed_names"], json!(["Cube"]));
    assert_eq!(bench.cube_location(), json!([5.0, 2.0, 3.0]));
    assert_eq!(
        bench.result("C.scene.render.resolution_x = 640; C.scene.frame_start = 10; return [C.scene.render.resolution_x, C.scene.frame_start, C.scene.render.engine];"),
        json!([640, 10, "BLENDER_EEVEE"])
    );
}

#[test]
fn direct_object_reads_preserve_live_matrices_bounds_and_removal_errors() {
    let mut bench = Bench::new();
    let out = bench.result(
        "const ob = D.objects.get('Cube'), matrix = ob.matrix_world, row = matrix[0], loc = ob.location;\
         const before = ob.bound_box[6], dimensions = ob.dimensions;\
         const scene = [...C.scene.objects], filtered = D.objects.filter(o=>o.type==='MESH');\
         const mesh = ob.data, v = mesh.vertices[0], coord = v.co;\
         const linked = [scene.find(o=>o.name==='Cube') === ob, filtered[0] === ob, D.meshes.get(mesh.name) === mesh];\
         const detached = D.objects.new('Detached', null);\
         const empty = [detached.type, detached.data];\
         ob.location.x = 3;\
         const x = row[3];\
         matrix.translation.y = 4;\
         const y = loc.y;\
         row[3] = 5;\
         const write = loc.x;\
         dimensions.x = 6;\
         const dims = [ob.scale.x, dimensions[0], dimensions.toArray()];\
         const vx = coord.x;\
         v.co.x = vx + 2;\
         const vertex = [coord.x - vx, mesh.vertices[0].co.x === coord.x];\
         D.objects.remove(ob);\
         const errors = [()=>ob.name, ()=>ob.bound_box, ()=>ob.matrix_world, ()=>row[3], ()=>loc.x, ()=>ob.type, ()=>ob.data, ()=>dimensions.x].map(read => {\
             try { return read(); } catch (e) { return e.code; }\
         });\
         return [before, x, y, write, dims, linked, empty, vertex, errors];",
    );
    assert_eq!(out, json!([[1, 1, 1], 3, 4, 5, [3, 6, [6, 2, 2]], [true, true, true], ["EMPTY", null], [2, true], vec!["RNA_REMOVED"; 8]]));
}

#[test]
fn a_bad_write_fails_loud_with_its_code_and_changes_nothing() {
    let (_dir, lib) = library();
    for (code, expected) in [
        ("D.objects.get('Cube').location = [1, 2];", "RNA_VALUE"),
        ("D.objects.get('Cube').location = [1, NaN, 2];", "RNA_VALUE"),
        ("D.objects.get('Cube').location.x = Infinity;", "RNA_VALUE"),
        ("C.scene.render.engine = 'EEVEE';", "RNA_VALUE"),
        ("C.scene.render.resolution_x = 1;", "RNA_RANGE"),
        ("D.objects.get('Camera').data.lens = 0;", "RNA_RANGE"),
        ("D.objects.get('Cube').type = 'EMPTY';", "RNA_READ_ONLY"),
        ("D.objects = 1;", "RNA_READ_ONLY"),
        ("C.scene = null;", "RNA_READ_ONLY"),
        ("D.objects.get('Cube').typo = 3;", "RNA_TYPE"),
        ("C.scene.render.typo = 3;", "RNA_TYPE"),
        ("D.objects['Cube'] = null;", "RNA_TYPE"),
        (
            "const ob = D.objects.get('Cube'); ob.driver_add('location', 0); ob.location = [1, 2, 3];",
            "RNA_DRIVEN",
        ),
        (
            "const ob = D.objects.get('Cube'); D.objects.remove(ob); ob.location = [1, 2, 3];",
            "RNA_REMOVED",
        ),
    ] {
        let mut bench = Bench::new();
        let before = bench.engine.exact_save().to_vec();
        // The program sees the code where it wrote.
        let caught = format!("try {{ {code} return 'wrote'; }} catch (e) {{ return e.code; }}");
        assert_eq!(
            bench
                .request(json!({"code": caught, "rollback": true}))
                .unwrap()["result"],
            json!(expected),
            "{code}"
        );
        // Uncaught, the run fails and the document is as it was.
        let error = bench.fails(code);
        assert_eq!(error.code, ErrorCode::ScriptError, "{code}");
        assert_eq!(bench.engine.exact_save(), before, "{code}");
    }
    let mut bench = Bench::new();
    let linked = format!(
        "const r = D.libraries.load('{lib}', {{objects: ['Cube'], link: true}}); const ob = r.objects[0]; try {{ ob.location = [1, 2, 3]; }} catch (e) {{ return [e.code, ob.library.name, D.libraries.length]; }}"
    );
    assert_eq!(bench.result(&linked), json!(["RNA_LINKED", "lib.blend", 1]));
}

#[test]
fn custom_properties_are_bracket_keys() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("const ob = D.objects.get('Cube'); ob['fixture_tag'] = 7; ob['list'] = [1, 2, 3]; ob['note'] = 'x'; const keys = ob.keys(); const popped = ob.pop('note'); delete ob['list']; return [ob['fixture_tag'], ob.fixture_tag, ob.tag, ob.get('missing', 4), keys, popped, ob.keys(), ob.items()];"),
        json!([7, 7, false, 4, ["fixture_tag", "list", "note"], "x", ["fixture_tag"], [["fixture_tag", 7]]])
    );
    let cube = bench.engine.find(Kind::Object, "Cube").unwrap();
    assert_eq!(bench.engine.idprop_get(cube, "fixture_tag").unwrap(), json!(7));
    assert_eq!(
        bench.result("const ob = D.objects.get('Cube'); const camera = D.objects.get('Camera'); ob['ref'] = camera; return ob['ref'] === camera;"),
        json!(true)
    );
    let error = bench.fails("delete D.objects.get('Cube')['missing'];");
    assert!(error.message.contains("KeyError"), "{}", error.message);
}

#[test]
fn collections_make_link_and_remove() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("const me = D.meshes.new('M'); me.from_pydata([[0,0,0],[1,0,0],[0,1,0],[1,1,0]], [], [[0,1,3,2]]); const ob = D.objects.new('O', me); const props = D.collections.new('Props'); C.scene.collection.children.link(props); props.objects.link(ob); const empty = D.objects.new('E', null); const cam = D.objects.new('C2', D.cameras.new('C2')); const sun = D.lights.new('S', 'SUN'); return [me.vertices.length, me.edges.length, me.polygons.length, me.loops.length, ob.type, empty.type, cam.type, sun.type, props.objects.keys(), ob.users_collection.map((c) => c.name).sort(), D.objects.new('O', null).name];"),
        json!([4, 4, 1, 4, "MESH", "EMPTY", "CAMERA", "SUN", ["O"], ["Props"], "O.001"])
    );
    assert_eq!(
        bench.result("const ob = D.objects.get('O'); D.collections.get('Props').objects.unlink(ob); D.objects.remove(D.objects.get('E')); D.objects.remove(D.objects.get('Cube')); D.meshes.remove(D.meshes.get('Cube')); return [D.collections.get('Props').objects.length, D.objects.keys().includes('E'), D.meshes.keys()];"),
        json!([0, false, ["M"]])
    );
    let error = bench.fails("D.objects.remove(D.meshes.get('M'));");
    assert!(error.message.contains("collection"), "{}", error.message);
    let error = bench.fails("const c = D.collections.get('Props'); const o = D.objects.get('O'); c.objects.link(o); c.objects.link(o);");
    assert!(
        error.message.contains("already in the collection"),
        "{}",
        error.message
    );
    assert_eq!(
        bench.result("const ob = D.objects.get('O'); const mod = ob.modifiers.new('Sub', 'SUBSURF'); mod.levels = 2; const c = ob.constraints.new('TRACK_TO'); c.target = D.objects.get('Camera'); const m = D.materials.new('Mat'); m.use_nodes = true; const t = m.node_tree; t.nodes.get('Principled BSDF').inputs.get('Base Color').default_value = [1, 0, 0, 1]; t.links.remove(t.links.get(0)); t.links.new(t.nodes.get('Material Output').inputs.get(0), t.nodes.get('Principled BSDF').outputs.get(0)); ob.data.materials.append(m); return [ob.modifiers.keys(), mod.levels, c.target.name, t.nodes.keys(), t.links.length, [...t.nodes.get('Principled BSDF').inputs.get('Base Color').default_value], ob.active_material.name];"),
        json!([["Sub"], 2, "Camera", ["Principled BSDF", "Material Output"], 1, [1, 0, 0, 1], "Mat"])
    );
    assert_eq!(
        bench.result("const t = D.texts.new('note'); t.from_string('a'); t.write('b'); t.use_module = true; return [t.as_string(), t.use_module];"),
        json!(["ab", true])
    );
}

#[test]
fn libraries_load_lists_appends_links_and_overrides() {
    let (_dir, lib) = library();
    let mut bench = Bench::new();
    let listed = bench.result(&format!("return D.libraries.load('{lib}');"));
    assert_eq!(listed["objects"], json!(["Camera", "Light", "Cube"]));
    assert_eq!(listed["version"], json!([5, 3, 0]));
    assert_eq!(
        bench.result(&format!(
            "return D.libraries.load('{lib}', {{types: ['meshes']}}).meshes;"
        )),
        json!(["Cube"])
    );
    assert_eq!(
        bench.result(&format!("const r = D.libraries.load('{lib}', {{objects: ['Light', 'Cube']}}); return [r.objects.map((o) => o.name), r.objects.map((o) => o.library), r.link, D.objects.length, D.meshes.keys()];")),
        json!([["Light.001", "Cube.001"], [null, null], false, 5, ["Cube", "Cube.001"]])
    );
    assert_eq!(
        bench.result(&format!("const r = D.libraries.load('{lib}', {{objects: ['Camera'], link: true, override: true}}); const ob = r.objects[0]; ob.location = [1, 2, 3]; return [ob.library, ob.location.toArray(), r.override, D.libraries.keys()];")),
        json!([null, [1, 2, 3], true, ["lib.blend"]])
    );
    assert_eq!(
        bench.result(&format!("const r = D.libraries.load('{lib}', {{link:true}}, (src,dst) => {{ dst.objects = src.objects.filter((n) => n === 'Camera'); }}); return [r.objects[0].name, r.objects[0].library.name];")),
        json!(["Camera", "lib.blend"])
    );
    for (code, needle) in [
        (
            format!("D.libraries.load('{lib}', {{objects: ['Nope']}});"),
            "has no objects named 'Nope'",
        ),
        (
            format!("D.libraries.load('{lib}', {{}});"),
            "nothing to load",
        ),
        (
            "D.libraries.load('/no/such/file.blend');".to_owned(),
            "D.libraries",
        ),
        ("D.libraries.new('x');".to_owned(), "not a function"),
    ] {
        let before = bench.engine.exact_save().to_vec();
        let error = bench.fails(&code);
        assert!(error.message.contains(needle), "{}", error.message);
        assert_eq!(bench.engine.exact_save(), before);
    }
    // A load is part of the run's transaction: a later throw takes it back.
    let before = bench.engine.exact_save().to_vec();
    bench.fails(&format!(
        "D.libraries.load('{lib}', {{objects: ['Cube']}}); throw new Error('no');"
    ));
    assert_eq!(bench.engine.exact_save(), before);
    // A probe may not load: the library file is outside its transaction.
    let error = bench
        .request(json!({"code": format!("D.libraries.load('{lib}', {{objects: ['Cube']}});"), "rollback": true}))
        .unwrap_err();
    assert!(
        error.message.contains("rollback:true does not support"),
        "{}",
        error.message
    );
}

#[test]
fn keyframes_make_a_slotted_layered_action() {
    let mut bench = Bench::new();
    let out = bench.result("const ob = D.objects.get('Cube'); ob.keyframe_insert('location', {frame: 1}); ob.location = [0, 0, 5]; ob.keyframe_insert('location', {frame: 10}); ob.keyframe_insert('scale', {index: 2, frame: 4}); const action = ob.animation_data.action; const bag = action.layers.get(0).strips.get(0).channelbags.get(0); C.scene.frame_set(10); const at10 = ob.matrix_world.to_translation().toArray(); C.scene.frame_set(1); C.view_layer.update(); return [action.name, D.actions.keys(), action.slots.length, action.slots.get(0).name, action.layers.length, action.layers.get(0).strips.length, bag.fcurves.length, action.fcurves.length, at10, ob.matrix_world.to_translation().toArray(), C.scene.frame_current, ob.keyframe_delete('scale', {index: 2, frame: 4}), action.fcurves.length];");
    assert_eq!(
        out,
        json!([
            "CubeAction",
            ["CubeAction"],
            1,
            "OBCube",
            1,
            1,
            4,
            4,
            [0, 0, 5],
            [0, 0, 0],
            1,
            true,
            3
        ])
    );
    for (code, expected) in [
        (
            "D.objects.get('Cube').keyframe_insert('location', {frame: NaN});",
            "RNA_VALUE",
        ),
        (
            "D.objects.get('Cube').keyframe_insert('', {frame: 1});",
            "RNA_VALUE",
        ),
        ("C.scene.frame_set(1.5);", "RNA_VALUE"),
        ("C.scene.frame_set(5000000);", "RNA_RANGE"),
    ] {
        let caught = format!("try {{ {code} }} catch (e) {{ return e.code; }}");
        assert_eq!(bench.result(&caught), json!(expected), "{code}");
    }
    // A driven property refuses a key.
    assert_eq!(
        bench.result("const ob = D.objects.get('Light'); const curve = ob.driver_add('location', 1); try { ob.keyframe_insert('location', {frame: 2}); } catch (e) { return [e.code, ob.driver_remove('location', 1), ob.keyframe_insert('location', {frame: 2})]; }"),
        json!(["RNA_DRIVEN", true, true])
    );
}

#[test]
fn a_property_reads_as_the_frame_has_it() {
    let mut bench = Bench::new();
    let out = bench
        .run("const ob = D.objects.get('Cube'); const r = (a) => Array.from(a).map((v) => Math.round(v * 1000) / 1000); ob.location = [0, 0, 0]; ob.keyframe_insert('location', -1, 1); ob.location = [10, 20, 30]; ob.keyframe_insert('location', -1, 11); ob.rotation_euler = [0, 0, 0]; ob.keyframe_insert('rotation_euler', -1, 1); ob.rotation_euler = [1, 0, 0]; ob.keyframe_insert('rotation_euler', 0, 11); ob.scale = [1, 1, 1]; ob.keyframe_insert('scale', -1, 1); ob.scale = [3, 3, 3]; ob.keyframe_insert('scale', -1, 11); const out = {}; out.before = r(ob.location); C.scene.frame_set(1); out.at1 = [r(ob.location), r(ob.rotation_euler), r(ob.scale)]; C.scene.frame_set(11); out.at11 = [r(ob.location), r(ob.rotation_euler), r(ob.scale)]; C.scene.frame_set(6); out.at6 = [r(ob.location), r(ob.rotation_euler), r(ob.scale), r(ob.matrix_world.to_translation())]; ob.location.x = 99; out.held = r(ob.location); C.view_layer.update(); out.updated = r(ob.location); ob.location = [7, 7, 7]; out.written = r(ob.location); C.scene.frame_set(6); ob.keyframe_insert('location', -1, 20); C.scene.frame_set(20); out.rekey = r(ob.location); const light = D.lights.get('Light'); light.energy = 10; light.keyframe_insert('energy', -1, 1); light.energy = 110; light.keyframe_insert('energy', -1, 11); C.scene.frame_set(1); out.energy = [light.energy]; C.scene.frame_set(11); out.energy.push(light.energy); C.scene.frame_set(6); out.energy.push(Math.round(light.energy)); return out;")
        .unwrap();
    // What Blender gives for the same program: a read after frame_set is the F-curve's value
    // at that frame, a write holds until the frame changes, and a key inserted after a frame
    // change stores the animated value.
    assert_eq!(
        out["result"],
        json!({
            "before": [10, 20, 30],
            "at1": [[0, 0, 0], [0, 0, 0], [1, 1, 1]],
            "at11": [[10, 20, 30], [1, 0, 0], [3, 3, 3]],
            "at6": [[5, 10, 15], [0.5, 0, 0], [2, 2, 2], [5, 10, 15]],
            "held": [99, 10, 15],
            "updated": [99, 10, 15],
            "written": [7, 7, 7],
            "rekey": [5, 10, 15],
            "energy": [10, 110, 60],
        })
    );
    // The program's own writes over an F-curve are warned about, once for each property.
    let warnings = out["warnings"].as_array().unwrap();
    assert_eq!(
        warnings
            .iter()
            .filter(|warning| warning.as_str().unwrap().contains("Object 'Cube' location"))
            .count(),
        1,
        "{warnings:?}"
    );
    // The next run reads the frame's values, and a key settles nothing it warns about.
    let out = bench
        .run("const ob = D.objects.get('Cube'); C.scene.frame_set(6); const at6 = ob.location.toArray(); ob.keyframe_insert('scale', -1, 30); C.scene.frame_set(30); return [at6, ob.scale.toArray(), ob.location.x];")
        .unwrap();
    assert_eq!(out["result"], json!([[5, 10, 15], [2, 2, 2], 5]));
    assert!(out.get("warnings").is_none(), "{out}");
    // A driven element reads as its driver has it.
    assert_eq!(
        bench.result("const ob = D.objects.get('Camera'); const curve = ob.driver_add('location', 2); curve.driver.expression = 'frame * 2'; C.scene.frame_set(4); return ob.location.z;"),
        json!(8)
    );
}
#[test]
fn operators_run_natively_or_in_bl_ops() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("const made = []; for (const [op, kw] of [['primitive_plane_add', {}], ['primitive_cube_add', {size: 4, location: [1, 0, 0]}], ['primitive_uv_sphere_add', {segments: 8, ring_count: 4}], ['primitive_cylinder_add', {vertices: 6}], ['primitive_cone_add', {vertices: 6}], ['primitive_grid_add', {x_subdivisions: 2, y_subdivisions: 3}], ['primitive_circle_add', {vertices: 5}]]) { const status = bpy.ops.mesh[op](kw); const me = C.object.data; made.push([status[0], C.object.name, me.vertices.length, me.edges.length, me.polygons.length]); } return [made, C.selected_objects.map((o) => o.name), D.objects.get('Cube.001').location.toArray()];"),
        json!([
            [
                ["FINISHED", "Plane", 4, 4, 1],
                ["FINISHED", "Cube.001", 8, 12, 6],
                ["FINISHED", "Sphere", 26, 56, 32],
                ["FINISHED", "Cylinder", 12, 18, 8],
                ["FINISHED", "Cone", 7, 12, 7],
                ["FINISHED", "Grid", 12, 17, 6],
                ["FINISHED", "Circle", 5, 5, 0]
            ],
            ["Circle"],
            [1, 0, 0]
        ])
    );
    assert_eq!(
        bench.result("bpy.ops.object.light_add({type: 'SUN'}); bpy.ops.object.camera_add(); bpy.ops.object.empty_add({location: [0, 0, 2]}); const added = [D.objects.get('Sun').data.type, D.objects.get('Camera.001').type, C.object.name]; bpy.ops.object.select_all({action: 'DESELECT'}); const sphere = D.objects.get('Sphere'); sphere.select_set(true); D.objects.get('Grid').select_set(true); const shadeWithoutActive = bpy.ops.object.shade_smooth.poll(); C.view_layer.objects.active = sphere; const shade = bpy.ops.object.shade_smooth(); const status = bpy.ops.object.delete(); return [added, shadeWithoutActive, shade, status, bpy.ops.object.delete(), D.objects.keys().includes('Sphere'), bpy.ops.object.select_all.poll()];"),
        json!([["SUN", "CAMERA", "Empty"], false, ["FINISHED"], ["FINISHED"], ["CANCELLED"], false, true])
    );
    assert_eq!(
        bench.result("return Array.from(D.objects.get('Cube.001').data.uv_layers.active.uv, v => Array.from(v.vector));"),
        json!([
            [0.375, 0], [0.625, 0], [0.625, 0.25], [0.375, 0.25],
            [0.375, 0.25], [0.625, 0.25], [0.625, 0.5], [0.375, 0.5],
            [0.375, 0.5], [0.625, 0.5], [0.625, 0.75], [0.375, 0.75],
            [0.375, 0.75], [0.625, 0.75], [0.625, 1], [0.375, 1],
            [0.125, 0.5], [0.375, 0.5], [0.375, 0.75], [0.125, 0.75],
            [0.625, 0.5], [0.875, 0.5], [0.875, 0.75], [0.625, 0.75]
        ])
    );
    // Operators Blender defines in scripts run from the bl_ops module, over D and C.
    assert_eq!(
        bench.result("const before = [C.scene.render.resolution_x, C.scene.render.resolution_y]; bpy.ops.render.swap_dimensions(); bpy.ops.object.select_camera(); return [bpy.ops.render.swap_dimensions.poll(), before, [C.scene.render.resolution_x, C.scene.render.resolution_y], C.selected_objects.map((o) => o.name)];"),
        json!([true, [1920, 1080], [1080, 1920], ["Camera"]])
    );
    // A primitive added in edit mode joins the edited mesh.
    assert_eq!(
        bench.result("const count = D.objects.length; bpy.ops.mesh.primitive_cube_add({enter_editmode: true}); const ob = C.object; const mode = ob.mode; bpy.ops.mesh.primitive_cube_add({location: [4, 0, 0]}); bpy.ops.object.mode_set({mode: 'OBJECT'}); return [mode, D.objects.length - count, C.object === ob, ob.data.vertices.length];"),
        json!(["EDIT", 1, true, 16])
    );
    for (code, needle) in [
        (
            "bpy.ops.mesh.primitive_cube_add({sizee: 1});",
            "Unknown operator argument 'sizee'",
        ),
        (
            "bpy.ops.mesh.primitive_cube_add({size: -1});",
            "'size' is outside",
        ),
        (
            "bpy.ops.mesh.primitive_cube_add({enter_editmode: 1});",
            "'enter_editmode' expects a boolean",
        ),
        (
            "bpy.ops.mesh.primitive_uv_sphere_add({segments: 100000, ring_count: 100000});",
            "more than a mesh's indices can address",
        ),
        (
            "bpy.ops.mesh.primitive_grid_add({x_subdivisions: 10000000, y_subdivisions: 10000000});",
            "more than a mesh's indices can address",
        ),
        (
            "bpy.ops.import_anim.bvh({filepath: '/a.bvh'});",
            "Cannot read '/a.bvh'",
        ),
        (
            "bpy.ops.object.select_all({action: 'ALL'});",
            "not an enum item",
        ),
    ] {
        let error = bench.fails(code);
        assert!(error.message.contains(needle), "{}", error.message);
    }

    let dir = tempfile::tempdir().unwrap();
    let report = bench.request(json!({
        "root": dir.path(),
        "code": format!(
            "C.scene.frame_start = 1; C.scene.frame_end = 1; C.scene.render.filepath = {}; return bpy.ops.cycles.denoise_animation();",
            json!(dir.path().join("missing-"))
        )
    })).unwrap();
    assert_eq!(report["result"], json!(["CANCELLED"]));
    assert!(report["warnings"].as_array().unwrap().iter().any(|warning| {
        warning.as_str().is_some_and(|s| s.contains("missing-0001.png") && s.contains("not found"))
    }), "{report}");
}

#[test]
fn bulk_moves_columns_as_typed_arrays() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("const made = await bulk.mesh_upload({object: 'Q', positions: new Float32Array([0,0,0, 1,0,0, 1,1,0, 0,1,0]), face_vertices: new Uint32Array([0,1,2,3]), face_sizes: new Uint32Array([4]), uvs: new Float32Array([0,0, 1,0, 1,1, 0,1]), material_indices: new Int32Array([0]), smooth: true}); const r = await ba.bulk.mesh_read({object: 'Q'}); return [made, Array.from(r.positions), Array.from(r.face_vertices), Array.from(r.face_sizes), Array.from(r.material_indices), Array.from(r.uvs), r.uv_name, r.normals.length, r.positions.constructor.name, r.face_vertices.constructor.name];"),
        json!([{"object": "Q", "vertices": 4, "polygons": 1}, [0,0,0, 1,0,0, 1,1,0, 0,1,0], [0,1,2,3], [4], [0], [0,0, 1,0, 1,1, 0,1], "UVMap", 12, "Float32Array", "Int32Array"])
    );
    // An upload to an existing object replaces its geometry; a modifier makes the evaluated
    // read differ from the base one.
    assert_eq!(
        bench.result("await bulk.mesh_upload({object: 'Cube', positions: new Float32Array([0,0,0, 2,0,0, 0,2,0]), face_vertices: new Int32Array([0,1,2]), face_sizes: new Int32Array([3])}); const base = await bulk.mesh_read({object: 'Cube', normals: false}); D.objects.get('Cube').modifiers.new('Sub', 'SUBSURF'); const evaluated = await bulk.mesh_read({object: 'Cube'}); const plain = await bulk.mesh_read({object: 'Cube', evaluated: false}); return [base.positions.length, base.normals === undefined, evaluated.positions.length > plain.positions.length, plain.positions.length, D.objects.length];"),
        json!([9, true, true, 9, 4])
    );
    assert_eq!(
        bench.result("const d = await bulk.mesh_distance({object: 'Q', positions: new Float32Array([0.5,0.5,2, 3,0,0])}); return Array.from(d.distances);"),
        json!([2, 2])
    );
    let mut bench = Bench::new();
    // Negative inside a closed surface: the factory cube spans -1..1.
    assert_eq!(
        bench.result("const d = await bulk.mesh_distance({object: 'Cube', positions: new Float32Array([0,0,0, 3,0,0, 0,0,1.5])}); return Array.from(d.distances);"),
        json!([-1, 2, 0.5])
    );
    assert_eq!(
        bench.result("const r = await bulk.vertex_groups({object: 'Cube', groups: [{name: 'top', indices: new Int32Array([0, 1]), weights: 1}, {name: 'all', weights: new Float32Array(8).fill(0.5)}]}); const w = await bulk.vertex_group_weights({object: 'Cube'}); const one = await bulk.vertex_group_weights({object: 'Cube', groups: ['top']}); return [r, w.vertices, w.groups.map((g) => [g.name, Array.from(g.weights)]), one.groups.length, one.groups[0].weights.constructor.name];"),
        json!([
            {"object": "Cube", "vertices": 8, "removed": [], "groups": [{"name": "top", "index": 0, "assigned": 2}, {"name": "all", "index": 1, "assigned": 8}]},
            8,
            [["top", [1, 1, 0, 0, 0, 0, 0, 0]], ["all", [0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5]]],
            1,
            "Float32Array"
        ])
    );
    let tri = "positions: new Float32Array([0,0,0, 1,0,0, 0,1,0]), face_vertices: new Int32Array([0,1,2]), face_sizes: new Int32Array([3])";
    for (code, needle) in [
        ("await bulk.mesh_upload({object: 'X', positions: new Float32Array([0,0,0,1,0,0,0,1,0]), face_vertices: new Int32Array([0,1,5]), face_sizes: new Int32Array([3])});".to_owned(), "index outside positions"),
        ("await bulk.mesh_upload({object: 'X', positions: new Float32Array([0,0,0,1,0,0,0,1]), face_vertices: new Int32Array([0,1,2]), face_sizes: new Int32Array([3])});".to_owned(), "multiple of 3"),
        ("await bulk.mesh_upload({object: 'X', positions: new Float32Array([0,0,0,1,0,0,0,NaN,0]), face_vertices: new Int32Array([0,1,2]), face_sizes: new Int32Array([3])});".to_owned(), "must be finite"),
        ("await bulk.mesh_upload({object: 'X', positions: new Float32Array([0,0,0,1,0,0,0,1,0]), face_vertices: new Int32Array([0,1,2]), face_sizes: new Int32Array([2])});".to_owned(), "at least 3 each"),
        ("await bulk.mesh_upload({object: 'X', positions: [0,0,0,1,0,0,0,1,0], face_vertices: new Int32Array([0,1,2]), face_sizes: new Int32Array([3])});".to_owned(), "expected a Float32Array"),
        (format!("await bulk.mesh_upload({{object: 'X', {tri}, uvs: new Float32Array(4)}});"), "two floats per face corner"),
        (format!("await bulk.mesh_upload({{object: 'X', {tri}, material_indices: new Int32Array([-1])}});"), "non-negative"),
        (format!("await bulk.mesh_upload({{object: 'X', {tri}, colors: new Float32Array(8).fill(1)}});"), "four floats per vertex"),
        (format!("await bulk.mesh_upload({{object: 'X', {tri}, extra: 1}});"), "unexpected argument 'extra'"),
        ("await bulk.mesh_read({object: 'Nope'});".to_owned(), "No object named 'Nope'"),
        ("await bulk.mesh_read({object: 'Camera'});".to_owned(), "is not a mesh object"),
        ("await bulk.mesh_distance({object: 'Cube', positions: new Float32Array([1, 2])});".to_owned(), "finite XYZ triples"),
        ("await bulk.vertex_groups({object: 'Cube', groups: [{name: 'g', weights: 1}]});".to_owned(), "one number needs indices"),
        ("await bulk.vertex_groups({object: 'Cube', groups: [{name: 'g', weights: new Float32Array(8).fill(2)}]});".to_owned(), "in [0, 1]"),
        ("await bulk.vertex_groups({object: 'Cube', remove: ['nope']});".to_owned(), "no vertex group named 'nope'"),
        ("await bulk.vertex_group_weights({object: 'Cube', groups: ['nope']});".to_owned(), "no vertex group named 'nope'"),
    ] {
        let before = bench.engine.exact_save().to_vec();
        let error = bench.fails(&code);
        assert!(error.message.contains(needle), "{code}: {}", error.message);
        assert_ne!(error.code, ErrorCode::ScriptError, "{code}");
        assert_eq!(bench.engine.exact_save(), before, "{code}");
    }
    // The first failing call is named with its place in the program.
    let error = bench.fails("\nawait bulk.mesh_read({object: 'Nope'});");
    let details = error.details.unwrap();
    assert_eq!(details["first_error"]["command"], "bulk.mesh_read");
    assert_eq!(details["first_error"]["line"], 2);
    assert_eq!(details["line"], 2);
}

#[test]
fn vertex_groups_are_removed_and_attributes_made() {
    let mut bench = Bench::new();
    // Three groups; removing the middle one renumbers the last, in the weights too.
    assert_eq!(
        bench.result("await bulk.vertex_groups({object: 'Cube', groups: [{name: 'a', indices: new Int32Array([0, 1]), weights: 1}, {name: 'b', indices: new Int32Array([1, 2]), weights: 0.5}, {name: 'c', indices: new Int32Array([2, 3]), weights: 0.25}]}); const r = await bulk.vertex_groups({object: 'Cube', remove: ['b'], groups: [{name: 'd', indices: new Int32Array([7]), weights: 1}]}); const w = await bulk.vertex_group_weights({object: 'Cube'}); return [r, w.groups.map((g) => [g.name, Array.from(g.weights).slice(0, 4)])];"),
        json!([
            {"object": "Cube", "vertices": 8, "removed": ["b"], "groups": [{"name": "a", "index": 0, "assigned": 2}, {"name": "c", "index": 1, "assigned": 2}, {"name": "d", "index": 2, "assigned": 1}]},
            [["a", [1, 1, 0, 0]], ["c", [0, 0, 0.25, 0.25]], ["d", [0, 0, 0, 0]]]
        ])
    );
    // A missing group stops the call whole: the group named before it stays.
    let before = bench.engine.exact_save().to_vec();
    let error = bench.fails("await bulk.vertex_groups({object: 'Cube', remove: ['a', 'nope']});");
    assert_eq!(error.code, ErrorCode::NotFound);
    assert!(
        error.message.contains("no vertex group named 'nope'"),
        "{}",
        error.message
    );
    assert_eq!(bench.engine.exact_save(), before);
    // clear takes every group first; the call's own groups are then the only ones.
    assert_eq!(
        bench.result("const r = await bulk.vertex_groups({object: 'Cube', clear: true, groups: [{name: 'only', weights: new Float32Array(8).fill(1)}]}); const none = await bulk.vertex_groups({object: 'Cube', clear: true}); return [r.groups, none.groups, (await bulk.vertex_group_weights({object: 'Cube'})).groups.length, (await bulk.vertex_groups({object: 'Cube', clear: true})).groups];"),
        json!([[{"name": "only", "index": 0, "assigned": 8}], [], 0, []])
    );
    // The document a save reopens holds what was left.
    let reopened = NativeEngine::from_bytes(bench.engine.exact_save()).unwrap();
    let cube = reopened.find(Kind::Object, "Cube").unwrap();
    assert!(reopened.mesh_vertex_group_names(cube).unwrap().is_empty());

    // colors into an attribute the mesh does not have makes it, on the domain asked for.
    let tri = "positions: new Float32Array([0,0,0, 1,0,0, 0,1,0]), face_vertices: new Int32Array([0,1,2]), face_sizes: new Int32Array([3])";
    assert_eq!(
        bench.result(&format!("D.objects.new('X', D.meshes.new('X')); await bulk.mesh_upload({{object: 'X', {tri}, uvs: new Float32Array([0,0, 1,0, 0,1]), uv_name: 'Atlas', colors: new Float32Array([1,0,0,1, 0,1,0,1, 0,0,1,1]), color_name: 'Tint', color_domain: 'POINT'}}); const read = await bulk.mesh_read({{object: 'X'}}); const me = D.objects.get('X').data; return [read.color_name, read.color_domain, Array.from(read.colors), read.uv_name, me.color_attributes.keys(), me.color_attributes.active_color.name, me.color_attributes.get('Tint').data_type];")),
        json!(["Tint", "POINT", [1, 0, 0, 1, 0, 1, 0, 1, 0, 0, 1, 1], "Atlas", ["Tint"], "Tint", "FLOAT_COLOR"])
    );
    let error = bench.fails(&format!("await bulk.mesh_upload({{object: 'X', {tri}, colors: new Float32Array(12).fill(1), color_name: 'position'}});"));
    assert!(
        error.message.contains("is not a color attribute"),
        "{}",
        error.message
    );
    // bpy's own ways to make a layer: a UV map starts as the active one, a colour white, any
    // other attribute zero, each under a name no other attribute has.
    let out = bench.result("const me = D.objects.get('Cube').data; const n = me.loops.length; const first = me.uv_layers.active.name; const a = me.uv_layers.new(); const b = me.uv_layers.new({name: 'Second', do_init: false}); const uv = new Float32Array(2 * n), src = new Float32Array(2 * n), zero = new Float32Array(2 * n); me.uv_layers.get(first).uv.foreach_get('vector', src); a.uv.foreach_get('vector', uv); b.data.foreach_get('uv', zero); const col = me.color_attributes.new('Col', 'FLOAT_COLOR', 'POINT'); const again = me.color_attributes.new({name: 'Col', type: 'BYTE_COLOR', domain: 'CORNER'}); const white = new Float32Array(4 * me.vertices.length); col.data.foreach_get('color', white); const bytes = new Float32Array(4 * n); again.data.foreach_get('color', bytes); col.data.foreach_set('color', new Float32Array(4 * me.vertices.length).fill(0.5)); const half = new Float32Array(4 * me.vertices.length); me.attributes.get('Col').data.foreach_get('color', half); const id = me.attributes.new('id', 'INT', 'FACE'); const ids = new Int32Array(me.polygons.length).fill(7); id.data.foreach_get('value', ids); const old = me.vertex_colors.new(); let errors = []; for (const f of [() => me.attributes.new('q', 'STRING', 'POINT'), () => me.color_attributes.new('c', 'FLOAT_COLOR', 'FACE'), () => me.attributes.new('q'), () => me.uv_layers.new({nam: 'x'}), () => me.attributes.remove('position')]) { try { f(); errors.push('ran'); } catch (e) { errors.push(e.code); } } return {uv: [a.name, b.name, Array.from(uv).join() === Array.from(src).join(), Array.from(zero).every((v) => v === 0), me.uv_layers.keys().length, me.uv_layers.active.name === first], col: [col.name, col.domain, col.data.length, again.name, again.data_type, again.data.length, Array.from(white).every((v) => v === 1), Array.from(bytes).every((v) => v === 1), Array.from(half).every((v) => v === 0.5)], id: [id.name, id.domain, id.data_type, Array.from(ids)], old: [old.name, me.vertex_colors.keys()], colors: [me.color_attributes.keys(), me.color_attributes.active_color.name, me.color_attributes.render_color_index], errors};");
    assert_eq!(
        out,
        json!({
            "uv": ["UVMap.001", "Second", true, true, 3, true],
            "col": ["Col", "POINT", 8, "Col.001", "BYTE_COLOR", 24, true, true, true],
            "id": ["id", "FACE", "INT", [0, 0, 0, 0, 0, 0]],
            "old": ["Col.002", ["Col.001", "Col.002"]],
            "colors": [["Col", "Col.001", "Col.002"], "Col", 0],
            "errors": ["ran", "RNA_VALUE", "RNA_VALUE", "RNA_TYPE", "RNA_INVALID"],
        })
    );
    assert_eq!(
        bench.result("const s = D.objects.get('Cube').data.attributes.get('q'); return [s.name, s.data_type, s.domain, s.data.length];"),
        json!(["q", "STRING", "POINT", 8])
    );
    // Mesh.attributes.remove(attr) removes custom attributes by handle or name and allows
    // replacing them in-place on the same mesh datablock.
    assert_eq!(
        bench.result("const me = D.objects.get('Cube').data; const had = me.attributes.get('id') !== null; me.attributes.remove(me.attributes.get('id')); const gone = me.attributes.get('id') === null; const fresh = me.attributes.new('id', 'FLOAT', 'POINT'); fresh.data.foreach_set('value', new Float32Array(me.vertices.length).fill(3.5)); const read = new Float32Array(me.vertices.length); me.attributes.get('id').data.foreach_get('value', read); me.attributes.remove('id'); const gone2 = me.attributes.get('id') === null; return [had, gone, fresh.data_type, fresh.domain, read[0], gone2];"),
        json!([true, true, "FLOAT", "POINT", 3.5, true])
    );
    // A failed run takes its layers back with it.
    bench
        .run("D.objects.get('Cube').data.attributes.new('gone', 'FLOAT', 'POINT'); throw new Error('late');")
        .unwrap_err();
    assert_eq!(
        bench.result("return D.objects.get('Cube').data.attributes.get('gone');"),
        Value::Null
    );
}
#[test]
fn mesh_columns_read_and_write_in_place() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("const me = D.objects.get('Cube').data; const co = new Float32Array(me.vertices.length * 3); me.vertices.foreach_get('co', co); co[0] = 5; me.vertices.foreach_set('co', co); const back = new Float32Array(co.length); me.vertices.foreach_get('co', back); const corners = new Int32Array(me.loops.length); me.loops.foreach_get('vertex_index', corners); const sizes = new Int32Array(me.polygons.length); me.polygons.foreach_get('loop_total', sizes); me.shade_smooth(); const smooth = new Uint8Array(me.polygons.length); me.polygons.foreach_get('use_smooth', smooth); return [back[0], me.vertices.length, me.edges.length, me.polygons.length, me.loops.length, Math.max(...corners), Array.from(sizes), Array.from(smooth)];"),
        json!([5, 8, 12, 6, 24, 7, [4, 4, 4, 4, 4, 4], [1, 1, 1, 1, 1, 1]])
    );
    assert_eq!(
        bench.result("const me = D.objects.get('Cube').data; const co = Array(me.vertices.length * 3).fill(0); me.vertices.foreach_get('co', co); co[1] = 7.25; me.vertices.foreach_set('co', co); const smooth = Array(me.polygons.length).fill(false); smooth[0] = true; me.polygons.foreach_set('use_smooth', smooth); me.polygons.foreach_get('use_smooth', smooth); return [me.vertices[0].co.y, smooth];"),
        json!([7.25, [true, false, false, false, false, false]])
    );
    for (code, needle) in [
        (
            "const me = D.objects.get('Cube').data; me.vertices.foreach_get('co', new Float32Array(5));",
            "multiple",
        ),
        (
            "const me = D.objects.get('Cube').data; me.vertices.foreach_get('co', [1, 2, 3]);",
            "not a multiple",
        ),
        (
            "const me = D.objects.get('Cube').data; me.vertices.foreach_set('co', new Float32Array(24).fill(NaN));",
            "non-finite",
        ),
        (
            "D.meshes.get('Cube').from_pydata([[0, 0, 0]], [], [[0, 1, 2]]);",
            "outside vertices",
        ),
        (
            "D.meshes.get('Cube').from_pydata([[0, 0]], [], []);",
            "must be [x, y, z]",
        ),
    ] {
        let error = bench.fails(code);
        assert!(error.message.contains(needle), "{code}: {}", error.message);
    }
}

#[test]
fn topology_local_face_edits_keep_the_render_graph_deferred_across_commands() {
    let mut bench = Bench::new();
    bench.result(r#"
        for (const object of [...D.objects]) D.objects.remove(object);
        const mesh = D.meshes.new("Grid");
        const object = D.objects.new("Grid", mesh);
        mesh.from_pydata([[0,0,0],[1,0,0],[2,0,0],[0,1,0],[1,1,0],[2,1,0]], [],
                        [[0,1,4,3],[1,2,5,4]]);
        C.scene.collection.objects.link(object);
        object.select_set(true);
        C.view_layer.objects.active = object;
        C.scene.tool_settings.mesh_select_mode = [false,false,true];
        for (const column of [mesh.vertices, mesh.edges, mesh.polygons])
            column.foreach_set("select", new Uint8Array(column.length));
        mesh.polygons[0].select = true;
        bpy.ops.object.mode_set({mode:"EDIT"});
    "#);
    bench.result(r#"bpy.ops.mesh.extrude_region_move({TRANSFORM_OT_translate:{value:[0,0,0.125]}});"#);
    assert!(bench.engine.has_deferred_eval());
    bench.result(r#"bpy.ops.mesh.inset({thickness:0.002,use_individual:true});"#);
    assert!(bench.engine.has_deferred_eval());
    bench.result(r#"bpy.ops.mesh.separate({type:"SELECTED"});"#);
    assert!(bench.engine.has_deferred_eval());
    assert_eq!(bench.result("return D.objects.length;"), json!(2));
    assert!(bench.engine.has_deferred_eval());
}

#[test]
fn topology_edits_of_a_layered_skinned_mesh_defer_and_match_eager_evaluation() {
    let setup = r#"
        for (const object of [...D.objects]) D.objects.remove(object);
        const mesh = D.meshes.new("Grid"), object = D.objects.new("Grid", mesh);
        const co = [], faces = [];
        for (let y = 0; y < 4; y++) for (let x = 0; x < 4; x++) co.push([x, y, 0]);
        for (let y = 0; y < 3; y++) for (let x = 0; x < 3; x++) {
            const a = y * 4 + x;
            faces.push([a, a + 1, a + 5, a + 4]);
        }
        mesh.from_pydata(co, [], faces);
        C.scene.collection.objects.link(object);
        for (const name of ["UVMap", "Second"]) {
            mesh.uv_layers.new({name});
            const uv = new Float32Array(mesh.loops.length * 2);
            for (let i = 0; i < uv.length; i++) uv[i] = (i % 17) / 32;
            mesh.uv_layers[name].uv.foreach_set("vector", uv);
        }
        mesh.color_attributes.new({name: "Col", type: "FLOAT_COLOR", domain: "POINT"});
        mesh.materials.append(D.materials.new("A"));
        mesh.materials.append(D.materials.new("B"));
        const material = new Int32Array(mesh.polygons.length);
        for (let i = 0; i < material.length; i++) material[i] = i & 1;
        mesh.polygons.foreach_set("material_index", material);
        const group = object.vertex_groups.new({name: "All"});
        group.add([...Array(mesh.vertices.length).keys()], 0.5, "REPLACE");
        const armature = D.objects.new("Rig", D.armatures.new("Rig"));
        C.collection.objects.link(armature);
        C.view_layer.objects.active = armature;
        bpy.ops.object.mode_set({mode: "EDIT"});
        const bone = armature.data.edit_bones.new("All");
        bone.head = [0, 0, 0]; bone.tail = [0, 0, 1];
        bpy.ops.object.mode_set({mode: "OBJECT"});
        armature.location = [0, 0, 0.25];
        object.modifiers.new("Rig", "ARMATURE").object = armature;
        C.view_layer.objects.active = object;
        object.select_set(true);
    "#;
    let select = r#"
        const object = D.objects.get("Grid"), m = object.data;
        C.view_layer.objects.active = object;
        C.scene.tool_settings.mesh_select_mode = [false, false, true];
        for (const column of [m.vertices, m.edges, m.polygons])
            column.foreach_set("select", new Uint8Array(column.length));
        m.polygons[0].select = true;
        bpy.ops.object.mode_set({mode: "EDIT"});
    "#;
    let operations = [
        r#"bpy.ops.mesh.extrude_region_move({TRANSFORM_OT_translate:{value:[0,0,0.125]}});"#,
        r#"bpy.ops.mesh.inset({thickness:0.05,use_individual:true});"#,
        r#"bpy.ops.mesh.separate({type:"SELECTED"});"#,
        r#"bpy.ops.mesh.delete({type:"ONLY_FACE"});"#,
    ];
    let readback = r#"
        const graph = C.evaluated_depsgraph_get();
        return [...D.objects].filter(o => o.type === "MESH").map(o => {
            const t = o.evaluated_get(graph).to_mesh();
            const co = new Float32Array(t.vertices.length * 3), loops = new Int32Array(t.loops.length);
            const uv = new Float32Array(t.loops.length * 2);
            t.vertices.foreach_get("co", co);
            t.loops.foreach_get("vertex_index", loops);
            t.uv_layers.get("Second").data.foreach_get("uv", uv);
            return [o.name, Array.from(new Uint8Array(co.buffer)), Array.from(loops), Array.from(new Uint8Array(uv.buffer))];
        });
    "#;
    for operation in operations {
        let run = |eager| {
            let mut bench = Bench::new();
            bench.result(setup);
            bench.result(select);
            bench.engine.flush_deferred_eval().unwrap();
            bench.result(operation);
            if eager {
                bench.engine.flush_deferred_eval().unwrap();
            } else {
                assert!(bench.engine.has_deferred_eval(), "{operation}");
            }
            let mesh = bench.result(readback);
            let path = bench.scratch.path().join("layered.glb");
            let mut files = crate::native_assets_ops::files::DirectFiles;
            let mut context = crate::native_assets_ops::NativeContext { engine: &mut bench.engine, files: &mut files };
            crate::native_assets_ops::dispatch(&mut context, "export.glb", &json!({"path": path})).unwrap();
            (mesh, std::fs::read(path).unwrap(), bench.engine.snapshot().root())
        };
        assert!(run(false) == run(true), "{operation}");
    }
}

#[test]
fn opening_a_layered_mesh_file_defers_evaluation_until_it_is_read() {
    let mut bench = Bench::new();
    bench.result(r#"
        for (const object of [...D.objects]) D.objects.remove(object);
        const mesh = D.meshes.new("Layered"), object = D.objects.new("Layered", mesh);
        mesh.from_pydata([[0,0,0],[1,0,0],[1,1,0],[0,1,0],[2,0,0],[2,1,0]], [], [[0,1,2,3],[1,4,5,2]]);
        C.scene.collection.objects.link(object);
        for (const name of ["UVMap", "Second"]) mesh.uv_layers.new({name});
        mesh.color_attributes.new({name: "Col", type: "FLOAT_COLOR", domain: "POINT"});
        mesh.materials.append(D.materials.new("A"));
        mesh.materials.append(D.materials.new("B"));
        object.vertex_groups.new({name: "All"}).add([0,1,2,3,4,5], 0.5, "REPLACE");
    "#);
    bench.engine.flush_deferred_eval().unwrap();
    let path = bench.scratch.path().join("layered.blend");
    bench.engine.file_save(&path, true, false).unwrap();
    let mut eager = ba_core::dom::NativeEngine::open(&path).unwrap();
    bench.engine = factory();
    bench.engine.file_open_reclaiming_evaluation(&path).unwrap();
    assert!(bench.engine.has_deferred_eval());
    let lowers = ba_core::dom::eval::bsg_lower_calls();
    assert_eq!(bench.result(r#"
        const object = D.objects.get("Layered").evaluated_get(C.evaluated_depsgraph_get());
        return [object.matrix_world[0][0], object.data.polygons.length];
    "#), json!([1, 2]));
    assert_eq!(ba_core::dom::eval::bsg_lower_calls(), lowers);
    bench.engine.flush_deferred_eval().unwrap();
    eager.flush_deferred_eval().unwrap();
    assert_eq!(bench.engine.snapshot().root(), eager.snapshot().root());
}

#[test]
fn topology_from_pydata_on_a_new_linked_mesh_defers_graph_publication() {
    let mut bench = Bench::new();
    bench.engine.flush_deferred_eval().unwrap();
    let before = bench.engine.snapshot().root();
    bench.result(r#"
        const mesh = D.meshes.new("New topology");
        const object = D.objects.new("New topology", mesh);
        mesh.from_pydata([[0,0,0],[1,0,0],[0,1,0]],[],[[0,1,2]]);
        C.collection.objects.link(object);
    "#);
    assert!(bench.engine.has_deferred_eval());
    assert_eq!(bench.result(r#"return D.objects.get("New topology").data.polygons.length;"#), json!(1));
    assert!(bench.engine.has_deferred_eval());
    assert_ne!(bench.engine.snapshot().root(), before);
}

#[test]
fn topology_rewrite_matches_eager_render_mesh_and_glb_in_a_mixed_scene() {
    let setup = r#"
        const source = D.objects.get("Cube");
        const parent = D.objects.new("Parent", null);
        C.collection.objects.link(parent);
        source.parent = parent;
        source.data.materials.append(D.materials.new("Surface"));
        const other = D.objects.new("Other", source.data.copy());
        C.collection.objects.link(other);
        other.location.x = 3;
        other.modifiers.new("Unrelated", "SUBSURF");
        const dependent = D.objects.new("Dependent", source.data.copy());
        C.collection.objects.link(dependent);
        const boolean = dependent.modifiers.new("Cut", "BOOLEAN");
        boolean.operation = "DIFFERENCE";
        boolean.object = source;
    "#;
    let change = r#"
        D.objects.get("Cube").data.from_pydata(
            [[0,0,0],[0.5,0,0],[0,0.5,0],[0,0,0.5]], [], [[0,2,1],[0,1,3],[1,2,3],[2,0,3]]);
    "#;
    let readback = r#"
        const graph = C.evaluated_depsgraph_get();
        return ["Cube", "Other", "Dependent"].map(name => {
            const mesh = D.objects.get(name).evaluated_get(graph).to_mesh();
            const co = new Float32Array(mesh.vertices.length * 3);
            const loops = new Int32Array(mesh.loops.length);
            mesh.vertices.foreach_get("co", co);
            mesh.loops.foreach_get("vertex_index", loops);
            return [Array.from(new Uint8Array(co.buffer)), Array.from(new Uint8Array(loops.buffer))];
        });
    "#;
    let invalid = "D.objects.get('Cube').data.from_pydata([[0,0,0],[1,0,0],[0,1,0]], [], [[0,1,4]]);";
    let run = |eager| {
        let mut bench = Bench::new();
        bench.result(setup);
        bench.engine.flush_deferred_eval().unwrap();
        let before = bench.engine.snapshot().root();
        bench.result(change);
        assert!(bench.engine.has_deferred_eval());
        if eager {
            bench.engine.flush_deferred_eval().unwrap();
        }
        let authored = bench.engine.exact_save().to_vec();
        let error = bench.fails(invalid);
        assert!(error.message.contains("a face or edge names a vertex outside vertices"));
        assert_eq!(bench.engine.exact_save(), authored);
        let mesh = bench.result(readback);
        let path = bench.scratch.path().join("mixed.glb");
        let mut files = crate::native_assets_ops::files::DirectFiles;
        let mut context = crate::native_assets_ops::NativeContext { engine: &mut bench.engine, files: &mut files };
        crate::native_assets_ops::dispatch(&mut context, "export.glb", &json!({"path": path})).unwrap();
        let graph = bench.engine.snapshot().root();
        assert_ne!(before, graph);
        (error.message, mesh, std::fs::read(path).unwrap(), graph)
    };
    assert_eq!(run(false), run(true));
}

#[test]
fn authored_mesh_rows_keep_validated_topology_after_cache_reclaim() {
    let mut bench = Bench::new();
    bench.result(r#"
        const mesh = D.meshes.new("Deferred");
        const object = D.objects.new("Deferred", mesh);
        C.collection.objects.link(object);
        mesh.from_pydata([[0,0,0],[1,0,0],[1,1,0],[0,1,0]], [], [[0,1,2,3]]);
    "#);
    assert!(bench.engine.has_deferred_eval());
    let run = |bench: &mut Bench| bench.result(r#"
        const object = D.objects.get("Deferred"), mesh = object.data;
        mesh.vertices[0].co.z = 0.125;
        const graph = C.evaluated_depsgraph_get();
        const before = object.evaluated_get(graph).data.vertices[0].co.z;
        object["sample"] = before;
        const positions = new Float32Array(mesh.vertices.length * 3);
        mesh.vertices.foreach_get("co", positions);
        positions[2] = 0.25;
        mesh.vertices.foreach_set("co", positions);
        mesh.polygons.foreach_set("use_smooth", new Uint8Array([1]));
        const copy = mesh.copy();
        copy.name = "Unlinked";
        return [object["sample"], mesh.vertices[0].co.z, copy.vertices[0].co.z, copy.polygons[0].use_smooth];
    "#);
    bench.engine.reclaim_idle_caches();
    assert_eq!(run(&mut bench), json!([0.125, 0.25, 0.25, true]));
    assert!(bench.engine.has_deferred_eval());
    let authored = bench.engine.exact_save().to_vec();
    let reopened = NativeEngine::from_bytes(&authored).unwrap();
    let polygon_mesh = |engine: &NativeEngine| {
        let object = engine.find(ba_core::dom::Kind::Object, "Deferred").unwrap();
        let mesh = engine.object_polygon_mesh(object, true, &mut Vec::new()).unwrap().unwrap();
        (mesh.positions, mesh.corner_verts, mesh.face_offsets, mesh.sharp_face, mesh.normals)
    };
    assert_eq!(polygon_mesh(&bench.engine), polygon_mesh(&reopened));
}

#[test]
fn transform_join_and_angle_shading_defer_and_match_eager_evaluation() {
    let setup = r#"
        const source = D.objects.get("Cube");
        source.data.materials.append(D.materials.new("Surface"));
        source.location = [1, 2, 3];
        source.scale = [2, 2, 2];
        const child = D.objects.new("Child", null);
        C.collection.objects.link(child);
        child.parent = source;
        const other = D.objects.new("Other", source.data.copy());
        C.collection.objects.link(other);
        other.location.x = 5;
        other.data.materials.append(D.materials.new("Second"));
    "#;
    let changes = [
        r#"bpy.ops.object.select_all({action: "DESELECT"});
           const cube = D.objects.get("Cube");
           cube.select_set(true); C.view_layer.objects.active = cube;
           bpy.ops.object.transform_apply({location: true, rotation: false, scale: true});"#,
        r#"bpy.ops.object.shade_smooth_by_angle({angle: 0.5});"#,
        r#"D.objects.get("Cube").select_set(true); D.objects.get("Other").select_set(true);
           C.view_layer.objects.active = D.objects.get("Cube");
           bpy.ops.object.join();"#,
    ];
    let readback = r#"
        const graph = C.evaluated_depsgraph_get();
        const object = D.objects.get("Cube");
        const mesh = object.evaluated_get(graph).to_mesh();
        const co = new Float32Array(mesh.vertices.length * 3);
        const loops = new Int32Array(mesh.loops.length);
        mesh.vertices.foreach_get("co", co);
        mesh.loops.foreach_get("vertex_index", loops);
        return [Array.from(co), Array.from(loops), Array.from(object.location),
            Array.from(mesh.polygons, p => [p.use_smooth, p.material_index]),
            Array.from(mesh.edges, e => e.use_edge_sharp)];
    "#;
    // Joining refuses vertex groups, so only the other two operators see one.
    let weighted = r#"D.objects.get("Cube").vertex_groups.new({name: "Rig"}).add([0, 1, 2], 0.5, "REPLACE");"#;
    let run = |extra: &str, changes: &[&str], eager| {
        let mut bench = Bench::new();
        bench.result(setup);
        bench.result(extra);
        bench.engine.flush_deferred_eval().unwrap();
        for change in changes {
            bench.result(change);
            assert!(bench.engine.has_deferred_eval(), "{change}");
            if eager {
                bench.engine.flush_deferred_eval().unwrap();
            }
        }
        let authored = bench.engine.exact_save().to_vec();
        let mesh = bench.result(readback);
        (authored, mesh, bench.engine.snapshot().root())
    };
    assert_eq!(run(weighted, &changes[..2], false), run(weighted, &changes[..2], true));
    assert_eq!(run("", &changes, false), run("", &changes, true));
}

#[test]
fn evaluated_mesh_rows_match_columns_and_isolate_temporary_writes() {
    let mut bench = Bench::new();
    assert_eq!(bench.result(r#"
const o = D.objects.get("Cube"), m = o.data;
const uv = m.uv_layers.new({name:"Rows",do_init:false});
uv.data[1].uv = [0.25,0.75];
const evaluated = o.evaluated_get(C.evaluated_depsgraph_get());
const read = evaluated.data;
const sizes = [read.vertices.length, read.edges.length, read.polygons.length, read.loops.length, read.loop_triangles.length];
const t = evaluated.to_mesh();
const before = t.vertices[1].co.toArray();
const small = t.uv_layers.get("Rows").data[1].uv.toArray();
const offsets = [t.polygons[0].loop_start,t.polygons[0].loop_total,
  t.loops[1].vertex_index===m.loops[1].vertex_index];
const values = new Float32Array(3*t.vertices.length);
t.vertices.foreach_get("co",values);
t.vertices[1].co.z = 6;
const uvValues = new Float32Array(t.loops.length*2);
t.uv_layers.get("Rows").data.foreach_get("uv",uvValues);
return [before.every((x,i)=>x===values[3+i]),small,[uvValues[2],uvValues[3]],offsets,
  t.vertices[1].co.z,m.vertices[1].co.z===before[2], sizes,
  read.vertices[1].co.toArray().every((x,i)=>x===before[i]), read.loop_triangles[0].polygon_index];
"#), json!([true, [0.25, 0.75], [0.25, 0.75], [0, 4, true], 6, true,
        [8, 12, 6, 24, 12], true, 0]));
}

#[test]
fn mathutils_is_the_run_s_own() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("import { Vector as V } from 'mathutils'; const ob = D.objects.get('Cube'); ob.location = Vector([1, 2, 2]); const m = Matrix.Translation([1, 0, 0]); return [V === Vector, Vector([1, 0, 0]).cross(Vector([0, 1, 0])).toArray(), ob.location.length, ob.location.add(Vector([1, 1, 1])).toArray(), ob.location.normalized().length > 0.999, m.matmul(Vector([0, 0, 0])).toArray(), Euler([0, 0, Math.PI]).to_quaternion().w < 1e-6, ob.location.copy().toArray(), mathutils.Vector === Vector];"),
        json!([true, [0, 0, 1], 3, [2, 3, 3], true, [1, 0, 0], true, [1, 2, 2], true])
    );
}

#[test]
fn object_locations_remain_live_after_an_object_list_scan() {
    let mut bench = Bench::new();
    assert_eq!(bench.result(r#"
        const obj = [...D.objects].find(o=>o.name==="Cube");
        obj.location = [1,2,3];
        const listed = [...D.objects].find(o=>o===obj);
        const loc = listed.location;
        const before = [loc.x,loc[1],loc.z];
        listed.location = [4,5,6];
        return [before, [loc.x,loc[1],loc.z]];
    "#), json!([[1,2,3],[4,5,6]]));
}

#[test]
fn short_mathutils_vectors_keep_typed_storage_and_iterable_inputs() {
    let mut bench = Bench::new();
    assert_eq!(bench.result(r#"
        const input = [-0, Math.PI, 6];
        const vector = Vector(input);
        input[2] = 9;
        const alias = new Float32Array(vector.v.buffer);
        const values = [];
        for (const x of vector) {
            values.push(x);
            alias[2] = 7;
        }
        const custom = [1,2,3];
        custom[Symbol.iterator] = function* () {yield 4;yield 5;};
        return [Object.is(values[0], -0), values.slice(1), vector[2], [...Vector(custom)]];
    "#), json!([true,[3.1415927410125732,7],7,[4,5]]));
}

#[test]
fn a_throw_puts_the_document_and_the_files_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = real(dir.path());
    std::fs::write(root.join("kept.txt"), "before").unwrap();
    let mut bench = Bench::new();
    let before = bench.engine.exact_save().to_vec();
    let graph = bench.engine.snapshot().root();
    let error = bench
        .request(json!({"root": root, "code": "fs.write('kept.txt', 'after'); fs.write('made/new.txt', 'x'); fs.write_bytes('bytes.bin', new Uint8Array([1, 2, 3])); const ob = D.objects.get('Cube'); ob.location = [7, 7, 7]; D.objects.new('Extra', null); await ba.scene.touch({}); bpy.ops.mesh.primitive_cube_add(); throw new Error('boom');"}))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::ScriptError);
    assert!(error.message.ends_with("Error: boom"), "{}", error.message);
    assert!(error.fix_hint.unwrap().contains("rolled back"));
    let details = error.details.unwrap();
    assert_eq!(details["rolled_back"], true);
    assert_eq!(details["files"]["restored"].as_array().unwrap().len(), 1);
    assert_eq!(details["files"]["removed"].as_array().unwrap().len(), 2);
    assert_eq!(bench.engine.exact_save(), before);
    assert_eq!(bench.engine.snapshot().root(), graph);
    assert_eq!(
        std::fs::read_to_string(root.join("kept.txt")).unwrap(),
        "before"
    );
    assert!(!root.join("made").exists());
    assert!(!root.join("bytes.bin").exists());
    // The same program without the throw commits all of it.
    let out = bench
        .request(json!({"root": root, "code": "fs.write('kept.txt', 'after'); fs.write_bytes('bytes.bin', new Uint8Array([1, 2, 3])); D.objects.get('Cube').location = [7, 7, 7]; return Array.from(fs.read_bytes('bytes.bin', {offset: 1}));"}))
        .unwrap();
    assert_eq!(out["result"], json!([2, 3]));
    assert_eq!(out["files"].as_array().unwrap().len(), 2);
    assert_eq!(bench.cube_location(), json!([7.0, 7.0, 7.0]));
    assert_eq!(
        std::fs::read_to_string(root.join("kept.txt")).unwrap(),
        "after"
    );
}

#[test]
fn a_mesh_edit_rollback_keeps_the_original_id_visible() {
    let mut bench = Bench::new();
    bench.host.native = true;
    let probe = "const data = D.objects.get('Cube').data; return [D.meshes.get('Cube') === data, D.meshes.keys(), data.vertices.length, data.polygons.length];";
    let expected = json!([true, ["Cube"], 8, 6]);
    assert_eq!(bench.result(probe), expected);
    let before = bench.engine.checkpoint();
    // Decimate, remesh and boolean share the mesh swap routine. The latter two
    // need a compute device before they can reach that routine.
    let decimate = "const out = await ba.mesh.decimate({object:'Cube',ratio:0.5,preserve_sharp:false,preserve_uv_seams:false}); if (out.triangles >= 12) throw Error('decimation did not replace the mesh');";
    for edit in [
        decimate,
        "const out = await ba.mesh.sculpt_strokes({object:'Cube',strokes:[{op:'inflate',at:[1,1,1],radius:2,strength:0.1}]}); if (!out.vertices_affected) throw Error('sculpt did not change a vertex');",
        "const cube = D.objects.get('Cube'); C.view_layer.objects.active = cube; cube.modifiers.new('Tri','TRIANGULATE'); if (bpy.ops.object.modifier_apply({modifier:'Tri'})[0] !== 'FINISHED' || cube.data.polygons.length !== 12) throw Error('modifier did not apply');",
        "bulk.mesh_upload({object:'Cube',positions:new Float32Array([0,0,0,1,0,0,0,1,0]),face_vertices:new Int32Array([0,1,2]),face_sizes:new Int32Array([3])}); if (D.objects.get('Cube').data.polygons.length !== 1) throw Error('upload did not change the mesh');",
    ] {
        let error = bench.fails(&format!("{edit}\nthrow Error('rollback mesh');"));
        assert!(error.message.ends_with("Error: rollback mesh"), "{edit}: {error:?}");
        assert_eq!(error.details.unwrap()["rolled_back"], true, "{edit}");
        assert_eq!(bench.engine.exact_save(), before.exact_save(), "{edit}");
        assert_eq!(bench.result(probe), expected, "{edit}");
    }

    // A retained checkpoint and the committed scene must also keep their own
    // index entries when read in either order, with different IDs of one name.
    bench.result(decimate);
    let current = bench.engine.find(Kind::Mesh, "Cube").unwrap().old();
    let original = before.document().ids("ME").next().unwrap().old();
    assert_ne!(current, original);
    assert_eq!(bench.engine.find(Kind::Mesh, "Cube").unwrap().old(), current);
    assert_eq!(before.document().ids("ME").next().unwrap().old(), original);
}

#[cfg(unix)]
#[test]
fn file_loading_cleans_paths_but_atomic_rollback_preserves_them() {
    let mut bench = Bench::new();
    bench.result(r#"
D.texts.new("Note").filepath = "//scripts\\note.txt";
C.scene.render.filepath = "//out\\frame_";
"#);
    let probe = "return [D.texts.get('Note').filepath, C.scene.render.filepath];";
    let original = bench.result(probe);
    assert_eq!(original, json!([r"//scripts\note.txt", r"//out\frame_"]));
    let error = bench.fails("C.scene.render.filepath = '//changed/'; throw Error('undo');");
    assert_eq!(error.details.unwrap()["rolled_back"], true);
    assert_eq!(bench.result(probe), original);

    let path = bench.scratch.path().join("path-separators.blend");
    bench.engine.file_save_exact(&path).unwrap();
    let before = crate::blend_digest::digest_blend_ids(bench.engine.exact_save()).unwrap();
    bench.engine.file_open_copy(&path).unwrap();
    assert_eq!(bench.result(probe), json!(["//scripts/note.txt", "//out/frame_"]));
    assert_eq!(
        crate::blend_digest::digest_blend_ids(bench.engine.exact_save()).unwrap(),
        before,
    );
}

#[test]
fn generated_node_storage_keeps_an_ies_source_and_resets_osl_state() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result(r#"
const nt = D.node_groups.new('Lights', 'ShaderNodeTree');
const ies = nt.nodes.new('ShaderNodeTexIES');
const source = D.texts.new('Library source'); source.filepath = '//lights/probe.ies';
ies.ies = source;
ies.mode = 'INTERNAL';
const kept = ies.ies === source;
ies.mode = 'EXTERNAL';
const osl = nt.nodes.new('ShaderNodeScript');
osl.bytecode = 'stored source';
const compiled = osl.bytecode;
osl.bytecode_hash = 'old';
osl.use_auto_update = true;
osl.mode = 'EXTERNAL';
const texture = D.node_groups.new('Procedural', 'TextureNodeTree');
const math = texture.nodes.new('TextureNodeMath');
math.operation = 'INVERSE_SQRT';
const geo = D.node_groups.new('Geometry', 'GeometryNodeTree');
const vector = geo.nodes.new('FunctionNodeInputVector');
vector.vector_dimensions = 4;
vector.vector = [1, 2, 3, 4];
const full = Array.from(vector.vector);
vector.vector_dimensions = 2;
return [kept, ies.ies === null, ies.filepath, compiled, osl.bytecode, osl.bytecode_hash,
        osl.use_auto_update, texture.bl_idname, math.operation, full, Array.from(vector.vector)];
"#),
        json!([true, true, "lights/probe.ies", "stored source", "", "", false,
               "TextureNodeTree", "INVERSE_SQRT", [1, 2, 3, 4], [1, 2]])
    );
}

#[test]
fn cryptomatte_source_only_exposes_its_matching_id() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result(r#"
const tree = D.node_groups.new('Mattes', 'CompositorNodeTree');
const node = tree.nodes.new('CompositorNodeCryptomatteV2');
const image = D.images.new('Matte', 2, 2);
node.image = image;
const renderSource = node.scene === C.scene && node.image === null;
node.source = 'IMAGE';
const detached = node.scene === null && node.image === null;
node.image = image;
node.scene = C.scene;
const imageSource = node.image === image && node.scene === null;
node.source = 'RENDER';
return [renderSource, detached, imageSource, node.scene === null];
"#),
        json!([true, true, true, true])
    );
}

#[test]
fn physics_modifier_settings_survive_copy_and_reject_stale_handles() {
    let mut bench = Bench::new();
    let result = bench.result(r#"
bpy.ops.mesh.primitive_plane_add();
const src = C.object;
const dst = D.objects.new('Copy', src.data);
C.scene.collection.objects.link(dst);
dst.select_set(true);
const cloth = src.modifiers.new('Cloth', 'CLOTH');
cloth.settings.mass = 0.45;
bpy.ops.object.modifier_copy_to_selected({modifier:'Cloth'});
const copy = dst.modifiers.get('Cloth');
cloth.settings.mass = 0.7;
const fluid = src.modifiers.new('Fluid', 'FLUID');
fluid.fluid_type = 'DOMAIN';
const domain = fluid.domain_settings;
domain.cache_directory = '//different';
fluid.fluid_type = 'FLOW';
let deadDomain = false; try { void domain.cache_directory; } catch (_) { deadDomain = true; }
fluid.flow_settings.flow_type = 'LIQUID';
bpy.ops.object.modifier_copy_to_selected({modifier:'Fluid'});
const flow = dst.modifiers.get('Fluid').flow_settings;
const copyFlow = [flow.flow_type, flow.surface_distance];
const paint = src.modifiers.new('Paint', 'DYNAMIC_PAINT');
bpy.ops.dpaint.type_toggle({type:'CANVAS'});
const surface = paint.canvas_settings.canvas_surfaces[0];
const canvas = [surface.name, surface.point_cache.frame_end];
bpy.ops.dpaint.type_toggle({type:'CANVAS'});
let deadSurface = false; try { void surface.name; } catch (_) { deadSurface = true; }
paint.ui_type = 'BRUSH';
bpy.ops.dpaint.type_toggle({type:'BRUSH'});
src.modifiers.new('Particles', 'PARTICLE_SYSTEM');
paint.brush_settings.paint_source = 'PARTICLE_SYSTEM';
paint.brush_settings.particle_system = src.particle_systems[0];
paint.brush_settings.paint_wetness = 0.4;
bpy.ops.object.modifier_copy_to_selected({modifier:'Paint'});
const paintCopy = dst.modifiers.get('Paint').brush_settings;
const copiedEmission = paintCopy.particle_system === dst.particle_systems[0]
  && paintCopy.particle_system !== src.particle_systems[0];
src.modifiers.remove(paint);
const collision = src.modifiers.new('Collider', 'COLLISION');
const bothCollision = [src.collision.use, collision.settings.use];
src.modifiers.remove(collision);
const noCollision = src.collision.use;
const soft = src.modifiers.new('Soft', 'SOFT_BODY');
soft.settings.mass = 2.5;
soft.settings.use_goal = false;
bpy.ops.object.modifier_copy_to_selected({modifier:'Soft'});
const copiedSoft = dst.modifiers.get('Soft');
src.modifiers.remove(soft);
const duplicated = dst.copy();
return [copy.settings.mass.toFixed(2), copy.point_cache.frame_end, deadDomain, copyFlow, canvas,
        deadSurface, paintCopy.paint_wetness.toFixed(1), copiedEmission, bothCollision, noCollision,
        copiedSoft.settings.mass, copiedSoft.point_cache.frame_start, duplicated.modifiers.get('Soft').settings.use_goal];
"#);
    assert_eq!(result, json!(["0.45", 250, true, ["LIQUID", 0], ["Surface", 250], true, "0.4",
        true, [true, true], false, 2.5, 1, false]));
}

#[test]
fn pose_apply_action_respects_selection_and_preserves_the_timeline() {
    let mut bench = Bench::new();
    // Blender 5.3.1: selecting A updates only A; no selection updates both.
    // Neither apply changes the current scene frame or the active Action.
    let result = bench.result(r#"
const rig = D.objects.new("Rig", D.armatures.new("Arm"));
C.scene.collection.objects.link(rig);
C.view_layer.objects.active = rig;
rig.select_set(true);
bpy.ops.object.mode_set({mode: "EDIT"});
for (const name of ["A", "B"]) rig.data.edit_bones.new(name).tail = [0, 1, 0];
bpy.ops.object.mode_set({mode: "POSE"});
for (const bone of rig.pose.bones) {
  bone.location = [1, 1, 1];
  bone.keyframe_insert("location", {frame: 2});
  bone.location = [2, 3, 4];
  bone.keyframe_insert("location", {frame: 7});
}
const action = rig.animation_data.action;
rig.animation_data.action = null;
const snapshot = () => Array.from(rig.pose.bones, bone => Array.from(bone.location));
for (const bone of rig.pose.bones) {
  bone.location = [0, 0, 0];
  bone.select = bone.name === "A";
}
rig.pose.apply_pose_from_action(action, {evaluation_time: 7});
const selected = snapshot();
for (const bone of rig.pose.bones) bone.select = false;
rig.pose.apply_pose_from_action({action, evaluation_time: 7});
return [selected, snapshot(), C.scene.frame_current, rig.animation_data.action];
"#);
    assert_eq!(result, json!([[[2, 3, 4], [0, 0, 0]], [[2, 3, 4], [2, 3, 4]], 1, null]));
}

#[test]
fn a_probe_never_commits_and_a_non_atomic_run_keeps_what_it_did() {
    let dir = tempfile::tempdir().unwrap();
    let root = real(dir.path());
    let mut bench = Bench::new();
    let before = bench.engine.exact_save().to_vec();
    let out = bench
        .request(json!({"root": root, "rollback": true, "code": "fs.write('probe.txt', 'x'); const ob = D.objects.get('Cube'); ob.location = [3, 3, 3]; bpy.ops.mesh.primitive_cube_add(); return [ob.location.toArray(), D.objects.length, fs.exists('probe.txt')];"}))
        .unwrap();
    assert_eq!(out["result"], json!([[3, 3, 3], 4, true]));
    assert!(out.get("files").is_none() && out.get("changed").is_none());
    assert_eq!(bench.engine.exact_save(), before);
    assert!(!root.join("probe.txt").exists());
    for (params, needle) in [
        (
            json!({"rollback": true, "atomic": false, "code": "return 1;"}),
            "requires atomic:true",
        ),
        (
            json!({"rollback": true, "post": {"inspect": {}}, "code": "return 1;"}),
            "cannot run post steps",
        ),
        (
            json!({"rollback": true, "code": "await ba.scene.touch({});"}),
            "rollback:true does not support ba.scene.touch",
        ),
        (
            json!({"rollback": true, "code": "bpy.ops.wm.save_mainfile();"}),
            "rollback:true does not support bpy.ops.wm.save_mainfile",
        ),
    ] {
        let error = bench.request(params).unwrap_err();
        assert!(error.message.contains(needle), "{}", error.message);
        assert_eq!(bench.engine.exact_save(), before);
    }
    // A read-only command is part of a probe.
    assert_eq!(
        bench
            .request(
                json!({"rollback": true, "code": "return (await ba.scene.inspect({})).nested;"})
            )
            .unwrap()["result"],
        json!(true)
    );
    // atomic: false: the edit before the throw stands, and the error says what changed.
    let error = bench
        .request(json!({"root": root, "atomic": false, "code": "fs.write('kept.txt', 'x'); D.objects.get('Cube').location = [4, 4, 4]; throw new Error('late');"}))
        .unwrap_err();
    let details = error.details.unwrap();
    assert!(details.get("rolled_back").is_none());
    assert_eq!(
        details["changed"]["objects"]["changed_names"],
        json!(["Cube"])
    );
    assert_eq!(bench.cube_location(), json!([4.0, 4.0, 4.0]));
    assert!(root.join("kept.txt").exists());
}

#[test]
fn fs_stays_under_its_root() {
    let dir = tempfile::tempdir().unwrap();
    let base = real(dir.path());
    let root = base.join("root");
    let modules = base.join("modules");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&modules).unwrap();
    std::fs::write(base.join("secret.txt"), "secret").unwrap();
    std::fs::write(modules.join("data.json"), "{\"a\": 1}").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&base, root.join("up")).unwrap();
        std::os::unix::fs::symlink(base.join("secret.txt"), root.join("leak.txt")).unwrap();
    }
    let mut bench = Bench::new();
    let mut ask = |code: &str| {
        bench
            .request(json!({"root": root, "module_paths": [modules], "code": code}))
            .map(|out| out["result"].clone())
    };
    assert_eq!(
        ask("fs.write('a/b.txt', 'hi'); const abs = fs.stat('a/b.txt').path; return [fs.read('a/b.txt'), fs.read(abs), fs.list('a'), fs.exists('nope'), fs.stat('a').kind, JSON.parse(fs.read('data.json')).a, fs.list().includes('a/')];").unwrap(),
        json!(["hi", "hi", ["b.txt"], false, "dir", 1, true])
    );
    let secret = base.join("secret.txt").to_string_lossy().replace('\\', "/");
    let mut refused = vec![
        "fs.read('../secret.txt');".to_owned(),
        "fs.write('../x.txt', 'x');".to_owned(),
        "fs.write('a/../../x.txt', 'x');".to_owned(),
        format!("fs.read('{secret}');"),
        format!("fs.write('{secret}', 'x');"),
        "fs.read('a\\u0000b');".to_owned(),
        // The module paths are read-only.
        format!(
            "fs.write('{}', 'x');",
            modules
                .join("data.json")
                .to_string_lossy()
                .replace('\\', "/")
        ),
        "fs.read(3);".to_owned(),
        "fs.write('a.txt', {a: 1});".to_owned(),
        "fs.append('a.txt', 'x');".to_owned(),
    ];
    if cfg!(unix) {
        refused.extend(
            [
                "fs.read('up/secret.txt');",
                "fs.write('up/x.txt', 'x');",
                "fs.read('leak.txt');",
                "fs.write('leak.txt', 'x');",
            ]
            .map(String::from),
        );
    }
    for code in refused {
        let error = ask(&code).unwrap_err();
        assert!(
            error.message.contains("refused")
                || error.message.contains("fs.")
                || error.message.contains("fs has no member"),
            "{code}: {}",
            error.message
        );
    }
    assert_eq!(
        std::fs::read_to_string(base.join("secret.txt")).unwrap(),
        "secret"
    );
    assert_eq!(
        std::fs::read_to_string(modules.join("data.json")).unwrap(),
        "{\"a\": 1}"
    );
    assert!(!base.join("x.txt").exists());
    // Without a root there is nowhere to write.
    let error = bench.fails("fs.write('a.txt', 'x');");
    assert!(
        error.message.contains("no root was given"),
        "{}",
        error.message
    );
    assert_eq!(error.code, ErrorCode::ValidationError);
}

#[test]
fn a_program_the_file_carries_runs_in_the_closed_profile() {
    let dir = tempfile::tempdir().unwrap();
    let root = real(dir.path());
    let mut bench = Bench::new();
    bench.result("for (const [name, source] of [['edit', \"D.objects.get('Cube').location = [1, 1, 1]; return [Object.keys(ba).sort(), (await ba.scene.inspect({})).nested];\"], ['config', 'await ba.config.set({a: 1});'], ['smuggled', \"const call = ba.scene.inspect; return await call.call(null, {});\"], ['save', 'bpy.ops.wm.save_mainfile();'], ['library', \"D.libraries.load('/x.blend');\"], ['read', \"return fs.read('x.txt');\"], ['write', \"fs.write('x.txt', 'x');\"], ['render', 'bpy.ops.render.render();']]) { D.texts.new(name).from_string(source); }");
    let out = bench.request(json!({"text": "edit"})).unwrap();
    assert_eq!(
        out["result"],
        json!([["bulk", "camera", "mesh", "scene"], true])
    );
    assert_eq!(bench.cube_location(), json!([1.0, 1.0, 1.0]));
    // The closed profile holds no ba.config at all: the name is not there to call.
    let error = bench.request(json!({"text": "config"})).unwrap_err();
    assert!(error.message.starts_with("config:1:"), "{}", error.message);
    assert!(bench.host.calls.iter().all(|(cmd, _)| cmd != "config.set"));
    for (name, capability) in [
        ("save", "call bpy.ops.wm.save_mainfile"),
        ("library", "call BlendDataLibraries.load"),
        ("render", "call bpy.ops.render.render"),
    ] {
        let error = bench.request(json!({"text": name})).unwrap_err();
        assert_eq!(error.code, ErrorCode::ScriptError);
        assert!(
            error.message.contains(PERMISSION_DENIED),
            "{}",
            error.message
        );
        let details = error.details.unwrap();
        assert_eq!(details["code"], PERMISSION_DENIED);
        assert_eq!(details["capability"], capability);
        assert_eq!(details["origin"], "blend_text");
    }
    // No root, no file; a root the caller gave is the only place it reaches.
    for name in ["read", "write"] {
        let error = bench.request(json!({"text": name})).unwrap_err();
        assert!(error.message.contains("no root"), "{}", error.message);
    }
    bench
        .request(json!({"text": "write", "root": root}))
        .unwrap();
    assert_eq!(
        bench
            .request(json!({"text": "read", "root": root}))
            .unwrap()["result"],
        "x"
    );
    for (params, needle) in [
        (
            json!({"text": "edit", "post": {"inspect": {}}}),
            "may not use script.run post steps",
        ),
        (
            json!({"text": "edit", "code": "return 1;"}),
            "code and text both given",
        ),
        (json!({"text": "nope"}), "no Text datablock named 'nope'"),
    ] {
        let error = bench.request(params).unwrap_err();
        assert!(error.message.contains(needle), "{}", error.message);
    }
    // The dispatch itself refuses a command outside the profile, whatever name reaches it.
    let policy = Policy {
        origin: ScriptOrigin::BlendText,
        rollback: false,
        root: None,
    };
    for cmd in [
        "config.set",
        "session.save",
        "render.frame",
        "snapshot.save",
        "asset.load",
        "unknown.thing",
    ] {
        let error = policy.command_refusal(cmd).unwrap();
        assert_eq!(error.details.unwrap()["code"], PERMISSION_DENIED, "{cmd}");
    }
    assert!(policy.command_refusal("scene.inspect").is_none());
}

#[test]
fn a_file_s_registered_blocks_run_in_order_and_stop_at_the_first_failure() {
    let mut bench = Bench::new();
    bench.result("for (const [name, source, register] of [['a', \"D.objects.get('Cube')['ran'] = [1];\", true], ['skipped', \"throw new Error('unregistered');\", false], ['b', \"const ob = D.objects.get('Cube'); ob['ran'] = [...ob['ran'], 2];\", true]]) { const t = D.texts.new(name); t.from_string(source); t.use_module = register; }");
    assert_eq!(
        run_text_scripts(&mut bench.session(), &json!({})).unwrap(),
        ["a", "b"]
    );
    assert_eq!(
        bench.result("return D.objects.get('Cube')['ran'];"),
        json!([1, 2])
    );
    bench.result("const t = D.texts.new('c'); t.from_string(\"D.objects.get('Cube').location = [5, 5, 5]; await ba.session.save({path: '/tmp/x.blend'});\"); t.use_module = true; const d = D.texts.new('d'); d.from_string('return 1;'); d.use_module = true;");
    let error = run_text_scripts(&mut bench.session(), &json!({})).unwrap_err();
    let details = error.details.unwrap();
    assert_eq!(details["text"], "c");
    assert_eq!(details["scripts_ran"], json!(["a", "b"]));
    assert_eq!(details["origin"], "blend_autorun");
    assert_eq!(bench.cube_location(), json!([0.0, 0.0, 0.0]));
    assert!(
        bench
            .host
            .calls
            .iter()
            .all(|(cmd, _)| cmd != "session.save")
    );
}

#[test]
fn typescript_is_erased_and_modules_load_from_their_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = real(dir.path());
    std::fs::write(root.join("util.ts"), "export const twice = (x: number): number => x * 2;\nexport let count: number = 0;\nexport function bump(): void { count += 1; }\n").unwrap();
    std::fs::write(root.join("main.mts"), "import { twice, count, bump } from './util.ts';\ninterface Point { x: number }\nconst p: Point = { x: twice(4) };\nbump();\nconst lazy = await import('./util.ts');\nreturn [p.x as number, count, lazy.twice(1)];\n").unwrap();
    std::fs::write(root.join("bad.js"), "export const x = ;").unwrap();
    let mut bench = Bench::new();
    assert_eq!(
        bench
            .request(json!({"path": root.join("main.mts")}))
            .unwrap()["result"],
        json!([8, 1, 2])
    );
    assert_eq!(
        bench.request(json!({"typescript": true, "code": "const n: number = 3; type T = { a: number }; return (n as number) + 1;"})).unwrap()["result"],
        json!(4)
    );
    assert_eq!(
        bench.request(json!({"module_paths": [root], "code": "import { twice } from 'util.ts'; return twice(21);"})).unwrap()["result"],
        json!(42)
    );
    // Plain JavaScript does not take type syntax, and says where.
    let error = bench.fails("const n: number = 3;");
    assert_eq!(error.code, ErrorCode::ValidationError);
    let details = error.details.unwrap();
    assert_eq!(
        (
            details["kind"].as_str(),
            details["line"].as_u64(),
            details["param"].as_str()
        ),
        (Some("ParseError"), Some(1), Some("code"))
    );
    for (params, needle, param) in [
        (
            json!({"module_paths": [root], "code": "import './bad.js';"}),
            "bad.js:1:",
            "module_paths",
        ),
        (
            json!({"module_paths": [root], "code": "import '../outside.js';"}),
            "import '../outside.js'",
            "code",
        ),
        (
            json!({"code": "import './util.ts';"}),
            "import './util.ts'",
            "code",
        ),
        (
            json!({"module_paths": [root.join("nope")], "code": "return 1;"}),
            "module path",
            "",
        ),
        (json!({"path": "relative.js"}), "not an absolute path", ""),
        (
            json!({"path": root.join("main.mts"), "code": "return 1;"}),
            "code and path both given",
            "",
        ),
        (json!({}), "no program", ""),
    ] {
        let error = bench.request(params).unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationError, "{}", error.message);
        assert!(error.message.contains(needle), "{}", error.message);
        if !param.is_empty() {
            assert_eq!(error.details.unwrap()["param"], param);
        }
    }
    // An error in a module names the module's file and line.
    std::fs::write(
        root.join("thrower.js"),
        "export function fail() {\n  throw new Error('inner');\n}\n",
    )
    .unwrap();
    let error = bench
        .request(
            json!({"module_paths": [root], "code": "import { fail } from 'thrower.js';\nfail();"}),
        )
        .unwrap_err();
    let details = error.details.unwrap();
    assert_eq!(
        (details["file"].as_str(), details["line"].as_u64()),
        (Some("thrower.js"), Some(2))
    );
    assert_eq!(details["stack"][1], "at <program>:2:1");
}

#[test]
fn idle_reclamation_preserves_edits_and_next_run_is_interruptible() {
    let mut bench = Bench::new();
    bench.run("D.objects.get('Cube').location = [1, 2, 3]; ba.scene.inspect = () => 42;").unwrap();
    eprintln!("boot retained bytes: {}", super::modules::boot_heap_bytes());
    assert_eq!(bench.result("return await ba.scene.inspect({});")["nested"], true);
    bench.engine.reclaim_idle_caches();
    reclaim_idle_caches();
    let failed = bench.request(json!({
        "code": "D.objects.get('Cube').location = [4, 5, 6]; while (true) {}",
        "timeout_ms": 300,
    })).unwrap_err();
    assert_eq!(failed.code, ErrorCode::Timeout);
    assert_eq!(bench.cube_location(), json!([1.0, 2.0, 3.0]));
}

#[test]
fn native_stage_names_reach_this_engine() {
    let mut bench = Bench::new();
    let out = bench.result(
        r#"for (const o of [...D.objects]) D.objects.remove(o);
        const cube = ba.mesh.cube({name:'Box', location:[1,2,3]});
        const cylinder = ba.mesh.primitive_cylinder_add({segments: 8});
        ba.camera.add({location:[0,-4,2], lens:35});
        const light = ba.light.add({type:'sun', energy:3});
        ba.material.create({name:'Red', base_color:[1,0,0]});
        ba.object.transform({object:'Box', scale:[2,2,2], material:'Red', name:'Crate'});
        ba.object.remove({object:'Cylinder'});
        return [cube.object, cube.vertices, cube.triangles, cylinder.vertices, C.scene.camera.data.lens,
            D.objects.get(light.object).data.energy, D.objects.get('Crate').active_material.name,
            D.objects.keys().sort()];"#,
    );
    assert_eq!(out, json!(["Box", 8, 12, 16, 35, 3, "Red", ["Camera", "Crate", "Light"]]));
    assert!(bench.run("ba.mesh.cube({sizee: 1});").is_err());
}

#[test]
fn commands_go_through_the_session_s_hook() {
    let mut bench = Bench::new();
    let out = bench
        .request(json!({"detail": true, "params": {"n": 2}, "code": "console.log('start'); const a = await ba.scene.inspect({n: params.n}); const pending = ba.scene.touch({}); const moved = D.objects.get('Cube').location.toArray(); await pending; let failed; try { await ba.render.frame({}); } catch (e) { failed = [e.code, e.command, e.fix_hint, e.retryable, e.message]; } return [a, moved, failed, typeof ba.script, typeof ba.job, typeof ba.bulk.mesh_read];"}))
        .unwrap();
    assert_eq!(
        out["result"],
        json!([{"nested": true, "rooted": false, "params": {"n": 2}}, [9, 9, 9], ["INVALID_STATE", "render.frame", "Start one.", false, "render.frame: no renderer"], "undefined", "undefined", "function"])
    );
    assert_eq!(out["summary"]["calls"], 3);
    assert_eq!(out["summary"]["errors"], 1);
    assert_eq!(out["summary"]["logs"], 1);
    assert_eq!(out["first_error"]["command"], "render.frame");
    assert_eq!(out["detail"]["logs"], json!(["start"]));
    assert_eq!(
        out["detail"]["calls"]["commands"]["scene.touch"]["count"],
        1
    );
    assert_eq!(out["changed"]["objects"]["changed_names"], json!(["Cube"]));
    assert!(!in_script());
    // An uncaught command failure keeps the command's code and hint.
    let error = bench.fails("await ba.render.frame({});");
    assert_eq!(error.code, ErrorCode::InvalidState);
    assert_eq!(error.fix_hint.as_deref(), Some("Start one."));
    let error = bench.fails("await ba.scene.inspect({background: true});");
    assert!(
        error.message.contains("background: true is only supported"),
        "{}",
        error.message
    );
    let error = bench.fails("await ba.scene.inspekt({});");
    assert!(
        error
            .fix_hint
            .unwrap()
            .contains("did you mean ba.scene.inspect")
    );
}

#[test]
fn a_large_result_goes_to_a_file() {
    let mut bench = Bench::new();
    let out = bench.run("return 'x'.repeat(40000);").unwrap();
    assert_eq!(out["result"], Value::Null);
    assert_eq!(out["result_bytes"], 40002);
    let path = out["result_file"].as_str().unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap().len(), 40002);
    let out = bench
        .request(json!({"code": "return 'x'.repeat(40000);", "inline_result": true}))
        .unwrap();
    assert_eq!(out["result"].as_str().unwrap().len(), 40000);
    let out = bench
        .request(json!({"code": "return 'x'.repeat(40000);", "discard_result": true}))
        .unwrap();
    assert_eq!(out["result_discarded"], true);
    assert!(out.get("result_file").is_none());
}

#[test]
fn the_budget_and_a_cancel_stop_a_run_and_roll_it_back() {
    let mut bench = Bench::new();
    let before = bench.engine.exact_save().to_vec();
    let error = bench
        .request(json!({"timeout_ms": 200, "code": "D.objects.get('Cube').location = [1, 1, 1]; while (true) {}"}))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Timeout);
    let details = error.details.unwrap();
    assert_eq!(details["kind"], "TimeoutExceeded");
    assert_eq!(details["timeout_from"], "timeout_ms");
    assert_eq!(details["rolled_back"], true);
    assert_eq!(bench.engine.exact_save(), before);
    // The watchdog must also stop a loop that repeatedly makes synchronous host calls.
    let error = bench
        .request(json!({"timeout_ms": 200, "code": "const ob = D.objects.get('Cube'); while (true) { ob.location.x; }"}))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Timeout);
    let flag = std::sync::Arc::new(AtomicBool::new(false));
    let check = std::sync::Arc::clone(&flag);
    bench.cancel = Some(std::sync::Arc::new(move || check.load(Ordering::SeqCst)));
    let setter = std::sync::Arc::clone(&flag);
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        setter.store(true, Ordering::SeqCst);
    });
    let error = bench.fails("D.objects.get('Cube').location = [1, 1, 1]; while (true) {}");
    canceller.join().unwrap();
    assert_eq!(error.code, ErrorCode::JobCancelled);
    assert_eq!(bench.engine.exact_save(), before);
}

#[test]
fn post_steps_run_after_the_commit() {
    let mut bench = Bench::new();
    let out = bench
        .request(json!({"code": "D.objects.get('Cube').location = [2, 2, 2]; return 1;", "post": {"checkpoint": "after", "inspect": {"limit": 1}}}))
        .unwrap();
    assert_eq!(out["result"], 1);
    assert_eq!(out["post"]["inspect"]["params"], json!({"limit": 1}));
    assert_eq!(out["post"]["checkpoint"], json!({}));
    // The steps run in their fixed order, after the program committed.
    let order: Vec<&str> = bench
        .host
        .calls
        .iter()
        .map(|(cmd, _)| cmd.as_str())
        .collect();
    assert_eq!(order, ["scene.inspect", "snapshot.save"]);
    assert_eq!(bench.cube_location(), json!([2.0, 2.0, 2.0]));
    // A failed step is reported in the receipt: the edit and the steps before it stand.
    let out = bench
        .request(json!({"code": "D.objects.get('Cube').location = [3, 3, 3];", "post": {"inspect": {}, "checkpoint": "fail"}}))
        .unwrap();
    let error = &out["post"]["error"];
    assert_eq!(
        (error["failed"].as_str(), error["code"].as_str()),
        (Some("checkpoint"), Some("INVALID_STATE"))
    );
    assert!(error["gpu_wait_ms"].is_number() && error["elapsed_ms"].is_number());
    assert!(out["post"]["inspect"].is_object());
    assert_eq!(bench.cube_location(), json!([3.0, 3.0, 3.0]));
    // A step that cannot be admitted stops the request before the program's first write.
    bench.host.calls.clear();
    for (post, needle) in [
        (json!({"save": {}}), "post.save: expected a new .blend path"),
        (
            json!({"inspect": {}, "preview": 3}),
            "post.preview: expected render.frame's parameters",
        ),
        (
            json!({"log": "takes.jsonl"}),
            "post.log: requires script.run root",
        ),
        (json!({}), "at least one step"),
        (json!(3), "at least one step"),
        (json!({"checkpoint": " "}), "non-blank snapshot name"),
        (json!({"checkpoint": 3}), "non-blank snapshot name"),
        (json!({"inspect": 3}), "expected scene.inspect's parameters"),
        (
            json!({"inspect": {"background": true}}),
            "drop background and job_name",
        ),
        (json!({"render": {}}), "unknown step"),
    ] {
        let error = bench
            .request(json!({"code": "D.objects.get('Cube').location = [8, 8, 8];", "post": post}))
            .unwrap_err();
        assert!(error.message.contains(needle), "{}", error.message);
        assert_eq!(bench.cube_location(), json!([3.0, 3.0, 3.0]));
    }
    assert!(bench.host.calls.is_empty());
    // The receipt shares the inline size with the program's own result.
    let out = bench
        .request(json!({"code": "return 'x'.repeat(32750);", "post": {"inspect": {}}}))
        .unwrap();
    assert!(
        out.get("result_file").is_none() && out["post"]["result_file"].is_string(),
        "{}",
        out["post"]
    );
}

#[test]
fn post_publishes_a_copy_its_image_and_a_log_row() {
    let mut bench = Bench::new();
    let dir = tempfile::tempdir().unwrap();
    let root = real(dir.path());
    let shown = |path: &Path| json!(ba_supervisor::paths::display_path(path));
    let take = root.join("takes/take01.blend");
    let image = take.with_extension("png");
    let log = root.join("rounds.jsonl");
    let out = bench
        .request(json!({
            "root": root,
            "code": "D.objects.get('Cube').location = [2, 2, 2]; return 7;",
            "post": {
                "save": take, "preview": {}, "checkpoint": "after",
                "log": {"path": "rounds.jsonl", "entry": {"round": 1}},
            },
        }))
        .unwrap();
    let post = &out["post"];
    assert!(post.get("error").is_none(), "{out}");
    assert_eq!(out["result"], 7);
    assert_eq!(post["save"]["path"], shown(&take));
    assert_eq!(out["files"], json!([shown(&take), shown(&image)]));
    assert_eq!(std::fs::read(&take).unwrap(), b"a copy of the scene");
    assert_eq!(std::fs::read(&image).unwrap(), b"an image");
    // A take's preview keeps what evaluates the edit, rounded, and the run lists its image.
    assert_eq!(
        post["preview"],
        json!({"bytes": 8, "camera": "Camera", "stats": {"width": 4, "height": 4, "mean_luma": 0.12346}})
    );
    let review = out["previews"][0].as_str().unwrap().to_owned();
    assert!(Path::new(&review).is_file());
    assert_eq!(post["log"]["path"], shown(&log));
    let row = std::fs::read_to_string(&log).unwrap();
    assert_eq!(post["log"]["bytes"], row.len());
    assert_eq!(
        serde_json::from_str::<Value>(&row).unwrap(),
        json!({"round": 1, "blend": shown(&take), "png": shown(&image)})
    );
    // The commands wrote private names beside the files, which are gone; the save was the
    // session's to record at the public path.
    let staged: Vec<(String, String)> = bench
        .host
        .calls
        .iter()
        .map(|(cmd, params)| {
            let path = params["path"].as_str().unwrap_or_default();
            let name = Path::new(path).file_name().unwrap_or_default();
            (cmd.clone(), name.to_string_lossy().into_owned())
        })
        .collect();
    assert_eq!(
        staged
            .iter()
            .map(|(cmd, _)| cmd.as_str())
            .collect::<Vec<_>>(),
        ["save_copy", "session.save", "render.frame", "snapshot.save"]
    );
    assert_eq!(staged[0].1, "take01.blend");
    assert!(staged[1].1.starts_with(".ba-") && staged[1].1.ends_with(".blend"));
    assert!(staged[2].1.starts_with(".ba-") && staged[2].1.ends_with(".png"));
    assert_eq!(bench.host.calls[2].1["file_format"], "PNG");
    assert_eq!(bench.host.calls[2].1["attach"], "small");
    let private = |dir: &Path| {
        std::fs::read_dir(dir).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".ba-")
        })
    };
    assert!(!private(&root) && !private(&root.join("takes")));

    // The next take appends its row and retires the review image of the one before.
    let second = root.join("takes/take02.blend");
    let out = bench
        .request(json!({
            "root": root, "code": "return 8;",
            "post": {"save": second, "preview": {"path": root.join("other")}, "log": {"path": log, "entry": {"round": 2}}},
        }))
        .unwrap();
    assert!(out["post"].get("error").is_none(), "{out}");
    assert!(root.join("other.png").is_file());
    assert!(!Path::new(&review).exists());
    let rows = std::fs::read_to_string(&log).unwrap();
    assert!(rows.starts_with(&row) && rows.lines().count() == 2);

    // A destination that cannot be published stops the request before the program's first
    // write, and before any command.
    bench.host.calls.clear();
    let fresh = root.join("takes/take03.blend");
    std::fs::write(root.join("pending.jsonl"), "{\"cut\":").unwrap();
    for (post, needle) in [
        (json!({"save": take}), "already exists"),
        (json!({"save": 3}), "expected a new .blend path"),
        (
            json!({"save": root.join("take.png")}),
            "expected a new .blend path",
        ),
        (
            json!({"save": fresh, "preview": {"path": take}}),
            "expected a .png, .jpg or .exr",
        ),
        (
            json!({"save": fresh, "preview": {"path": image}}),
            "already exists",
        ),
        (
            json!({"save": fresh, "preview": {"path": root.join("frame_##.jpg")}}),
            "cannot contain '#'",
        ),
        (
            json!({"save": fresh, "preview": {"path": root.join("a.jpg")}, "log": {"path": "rounds.jsonl", "entry": {}}}),
            "a logged preview needs a .png path",
        ),
        (
            json!({"preview": {}, "log": {"path": "rounds.jsonl", "entry": {}}}),
            "provide a preview path or save",
        ),
        (
            json!({"save": fresh, "log": {"path": "../escape.jsonl", "entry": {}}}),
            "post.log",
        ),
        (
            json!({"save": fresh, "log": {"path": "takes/take03.blend", "entry": {}}}),
            "Conflicting post paths",
        ),
        (
            json!({"save": fresh, "log": {"path": "rounds.jsonl", "entry": {"png": "fake.png"}}}),
            "entry.png is set by the step",
        ),
        (
            json!({"save": fresh, "log": {"path": "rounds.jsonl", "entry": []}}),
            "entry: expected an object",
        ),
        (
            json!({"save": fresh, "log": {"path": "rounds.jsonl"}}),
            "entry: expected an object",
        ),
        (
            json!({"save": fresh, "log": {"path": "pending.jsonl", "entry": {}}}),
            "newline-terminated JSONL",
        ),
        (
            json!({"save": bench.scratch.path().join("snap-0001.blend")}),
            "private scratch files",
        ),
    ] {
        let error = bench
            .request(json!({"root": root, "code": "fs.write('ran', 'yes'); D.objects.get('Cube').location = [8, 8, 8];", "post": post}))
            .unwrap_err();
        assert!(error.message.contains(needle), "{}", error.message);
        assert!(!root.join("ran").exists() && !fresh.exists());
        assert_eq!(bench.cube_location(), json!([2.0, 2.0, 2.0]));
    }
    // A log needs the root it is confined to.
    let error = bench
        .request(json!({"code": "return 1;", "post": {"log": {"path": log, "entry": {}}}}))
        .unwrap_err();
    assert!(error.message.contains("post.log: requires script.run root"));
    assert!(bench.host.calls.is_empty());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("missing", root.join("link.blend")).unwrap();
        std::os::unix::fs::symlink(&log, root.join("link.jsonl")).unwrap();
        for post in [
            json!({"save": root.join("link.blend")}),
            json!({"save": fresh, "log": {"path": "link.jsonl", "entry": {}}}),
        ] {
            bench
                .request(json!({"root": root, "code": "fs.write('ran', 'yes');", "post": post}))
                .unwrap_err();
            assert!(!root.join("ran").exists() && !root.join("missing").exists());
        }
        assert_eq!(std::fs::read_to_string(&log).unwrap(), rows);
    }

    // A step that fails after the save: the copy and the edit stand, the row is not written.
    let out = bench
        .request(json!({
            "root": root, "code": "D.objects.get('Cube').location = [4, 4, 4];",
            "post": {"save": fresh, "preview": {"samples": -1}, "log": {"path": "rounds.jsonl", "entry": {"round": 3}}},
        }))
        .unwrap();
    let error = &out["post"]["error"];
    assert_eq!(error["failed"], "preview");
    assert_eq!(error["details"]["completed"], json!(["save"]));
    assert!(
        error["fix_hint"]
            .as_str()
            .unwrap()
            .ends_with("use a new name for another save.")
    );
    assert!(fresh.is_file() && !fresh.with_extension("png").exists());
    assert!(!private(&root.join("takes")));
    assert_eq!(std::fs::read_to_string(&log).unwrap(), rows);
    assert_eq!(bench.cube_location(), json!([4.0, 4.0, 4.0]));
}
#[test]
fn a_cancel_or_a_timeout_puts_files_back_too() {
    let dir = tempfile::tempdir().unwrap();
    let root = real(dir.path());
    std::fs::write(root.join("kept.txt"), "before").unwrap();
    let writes = "fs.write('kept.txt', 'after'); fs.write_bytes('made.bin', new Uint8Array([1, 2])); await ba.image.save({path: 'render.png'}); D.objects.get('Cube').location = [1, 1, 1];";
    let untouched = |root: &Path| {
        assert_eq!(
            std::fs::read_to_string(root.join("kept.txt")).unwrap(),
            "before"
        );
        assert!(!root.join("made.bin").exists() && !root.join("render.png").exists());
    };
    let mut bench = Bench::new();
    let before = bench.engine.exact_save().to_vec();
    // The program's own writes and a command's tracked write share one journal.
    let out = bench
        .request(json!({"root": root, "rollback": true, "code": format!("{writes} return [fs.read('kept.txt'), fs.exists('render.png')];")}))
        .unwrap();
    assert_eq!(out["result"], json!(["after", true]));
    untouched(&root);
    let error = bench
        .request(
            json!({"root": root, "timeout_ms": 300, "code": format!("{writes} while (true) {{}}")}),
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Timeout);
    assert_eq!(
        error.details.unwrap()["files"]["removed"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    untouched(&root);
    // The program reaches its end, but the run was cancelled under it: nothing is committed.
    let error = bench
        .request(json!({"root": root, "code": format!("{writes} await ba.test.cancel({{}}); return 1;")}))
        .unwrap_err();
    bench.host.cancel.store(false, Ordering::SeqCst);
    assert_eq!(error.code, ErrorCode::JobCancelled);
    untouched(&root);
    assert_eq!(bench.engine.exact_save(), before);
    // Committed, the same writes stand, and what the journal kept for them is dropped.
    bench.cancel = None;
    let out = bench
        .request(json!({"root": root, "code": writes}))
        .unwrap();
    assert_eq!(out["files"].as_array().unwrap().len(), 3);
    assert_eq!(
        std::fs::read_to_string(root.join("kept.txt")).unwrap(),
        "after"
    );
    assert_eq!(std::fs::read(root.join("render.png")).unwrap(), b"pixels");
    let kept = std::fs::read_dir(bench.scratch.path().join(crate::file_rollback::STORE_DIR))
        .map_or(0, |entries| entries.count());
    assert_eq!(kept, 0);
}

#[test]
fn a_panic_in_a_command_rolls_the_run_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = real(dir.path());
    let mut bench = Bench::new();
    let before = bench.engine.exact_save().to_vec();
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let outcome = bench.request(json!({"root": root, "code": "fs.write('a.txt', 'x'); D.objects.get('Cube').location = [1, 1, 1]; await ba.test.panic({});"}));
    std::panic::set_hook(hook);
    let error = outcome.unwrap_err();
    assert_eq!(error.code, ErrorCode::InternalError);
    assert_eq!(error.details.unwrap()["rolled_back"], true);
    assert_eq!(bench.engine.exact_save(), before);
    assert!(!root.join("a.txt").exists());
    // The thread is free for the next run.
    assert!(!in_script() && active_jail().is_none());
    assert_eq!(bench.result("return D.objects.length;"), 3);
}

#[test]
fn a_run_does_not_start_inside_a_run() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("return await ba.test.nested({});"),
        json!([
            "script.run cannot start inside a running program",
            "session.open: run_scripts cannot start inside a running program"
        ])
    );
}

#[test]
fn the_module_names_no_other_engine() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/native_script_ops");
    let mut blocks = 0;
    let mut files = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        files += 1;
        // Spelled apart, so this test does not name what it forbids.
        for forbidden in [["blender", "_sys"], ["Blender", "Engine"], ["lib", "baku"]] {
            assert!(
                !source.contains(&forbidden.concat()),
                "{name} names {forbidden:?}"
            );
        }
        blocks += source.matches(&["unsafe", " {"].concat()).count();
    }
    assert!(files >= 14);
    // The one borrow of the running program's state, in scope.rs.
    assert_eq!(blocks, 1);
    for (id, source) in js_sources() {
        assert!(!source.is_empty(), "{id}");
        if id == "bpy" {
            assert!(source.contains("__host.root(0)") && !source.contains("__rna.type("));
        }
    }
}

#[test]
fn a_file_s_program_gets_no_module_paths() {
    let dir = tempfile::tempdir().unwrap();
    let modules = real(dir.path());
    std::fs::write(modules.join("kit.js"), "export const secret = 42;").unwrap();
    let mut bench = Bench::new();
    bench.config.script_module_paths = vec![modules.clone()];
    // The caller's own program has them.
    assert_eq!(
        bench.result(
            "import { secret } from 'kit.js'; return [secret, fs.read('kit.js').length > 0];"
        ),
        json!([42, true])
    );
    bench.result("D.texts.new('imports').from_string(\"import { secret } from 'kit.js'; return secret;\"); D.texts.new('reads').from_string(\"return fs.read('kit.js');\"); const t = D.texts.new('auto'); t.from_string(\"D.objects.get('Cube')['read'] = fs.exists('kit.js') ? 1 : 0;\"); t.use_module = true;");
    for (params, needle) in [
        (json!({"text": "imports"}), "kit.js"),
        (
            json!({"text": "imports", "module_paths": [modules]}),
            "kit.js",
        ),
        (json!({"text": "reads"}), "no root or module paths"),
        (
            json!({"text": "reads", "module_paths": [modules]}),
            "no root or module paths",
        ),
    ] {
        let error = bench.request(params).unwrap_err();
        assert!(error.message.contains(needle), "{}", error.message);
    }
    // Called directly as the caller's, a Text block is still the file's program; called as a
    // registered block, it gets neither the config's paths nor the request's root.
    for (origin, params) in [
        (ScriptOrigin::Caller, json!({"text": "reads"})),
        (
            ScriptOrigin::BlendAutoRun,
            json!({"code": "return fs.read('kit.js');", "root": modules}),
        ),
        (
            ScriptOrigin::BlendAutoRun,
            json!({"code": "import 'kit.js';"}),
        ),
    ] {
        let error = run(&mut bench.session(), &params, origin).unwrap_err();
        assert!(
            error.message.contains("no root or module paths") || error.message.contains("kit.js"),
            "{}",
            error.message
        );
    }
    let error = run(
        &mut bench.session(),
        &json!({"code": "return 1;", "rollback": true, "atomic": false}),
        ScriptOrigin::Caller,
    )
    .unwrap_err();
    assert!(
        error.message.contains("requires atomic:true"),
        "{}",
        error.message
    );
    let error = run_text_scripts(&mut bench.session(), &json!({})).unwrap_err();
    assert!(
        error.message.contains("no root or module paths"),
        "{}",
        error.message
    );
    // The entry's folder lets a program import its neighbours, not read them.
    std::fs::write(modules.join("main.js"), "import { secret } from './kit.js'; try { fs.read('kit.js'); } catch (e) { return [secret, 'no read']; }").unwrap();
    bench.config.script_module_paths.clear();
    assert_eq!(
        bench
            .request(json!({"path": modules.join("main.js")}))
            .unwrap()["result"],
        json!([42, "no read"])
    );
}

#[test]
fn the_dispatch_refuses_what_a_parameter_would_reach() {
    let mut bench = Bench::new();
    bench.result("D.texts.new('probe').from_string(\"const out = []; for (const [group, name, args] of [['mesh', 'compare', {heatmap_out: 'h.png'}], ['scene', 'lint', {baseline: 'b.json'}], ['scene', 'lint', {crops: 'c'}], ['camera', 'fit', {image: 'i.png'}], ['mesh', 'compare', {a: 'Cube'}], ['scene', 'inspect', {background: true}]]) { try { await ba[group][name](args); out.push('ran'); } catch (e) { out.push(String(e.message).includes('PERMISSION_DENIED') ? 'denied' : e.code); } } return out;\");");
    assert_eq!(
        bench.request(json!({"text": "probe"})).unwrap()["result"],
        json!([
            "denied",
            "denied",
            "denied",
            "denied",
            "ran",
            "VALIDATION_ERROR"
        ])
    );
    let dispatched: Vec<&str> = bench
        .host
        .calls
        .iter()
        .map(|(cmd, _)| cmd.as_str())
        .collect();
    assert_eq!(dispatched, ["mesh.compare"]);
    // The caller's own program may; a typed array reaches the command as its numbers.
    assert_eq!(
        bench.result("return (await ba.mesh.compare({heatmap_out: 'h.png', weights: new Float32Array([0.5, 1]), ids: new Uint8Array([7])})).params;"),
        json!({"heatmap_out": "h.png", "weights": [0.5, 1], "ids": [7]})
    );
    let error = bench.fails("await ba.mesh.compare({weights: [NaN]});");
    assert!(error.message.contains("non-finite"), "{}", error.message);
    // A command sees the program's root while it runs.
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        bench.request(json!({"root": real(dir.path()), "code": "return (await ba.scene.inspect({})).rooted;"})).unwrap()["result"],
        true
    );
    assert!(active_jail().is_none());
}

#[test]
fn an_element_write_checks_its_own_element() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("const ob = D.objects.get('Cube'); ob.driver_add('location', 0); ob.location.y = 3; ob.location[2] = 4; let driven; try { ob.location.x = 1; } catch (e) { driven = e.code; } let whole; try { ob.location = [1, 2, 3]; } catch (e) { whole = e.code; } let range = 'wrote'; try { ob.location[3] = 1; } catch (e) { range = e.code === undefined ? e.name : e.code; } const m = D.materials.new('M'); m.diffuse_color.a = 0.5; m.diffuse_color[0] = 0.25; return [ob.location.toArray(), driven, whole, range, m.diffuse_color.toArray(), typeof m.diffuse_color.h];"),
        json!([[0, 3, 4], "RNA_DRIVEN", "RNA_DRIVEN", "TypeError", [0.25, 0.800000011920929, 0.800000011920929, 0.5], "undefined"])
    );
}

#[test]
fn a_caught_bad_write_leaves_a_committed_run_unchanged() {
    for code in [
        "D.objects.get('Cube').location = [1, 2];",
        "D.objects.get('Cube').location.x = NaN;",
        "C.scene.render.resolution_x = 1;",
        "D.objects.get('Cube').type = 'EMPTY';",
        "D.objects.get('Cube').typo = 3;",
        "C.scene.frame_set(1.5);",
        "D.objects.get('Cube').keyframe_insert('', {frame: 1});",
        "bpy.ops.mesh.primitive_cube_add({location: [1, 2]});",
        "bpy.ops.object.empty_add({radius: -1});",
        "D.libraries.load('/no/such/file.blend', {objects: ['Cube']});",
    ] {
        let mut bench = Bench::new();
        let before = bench.engine.exact_save().to_vec();
        let out = bench
            .run(&format!(
                "try {{ {code} return 'wrote'; }} catch (e) {{ return 'refused'; }}"
            ))
            .unwrap();
        assert_eq!(out["result"], "refused", "{code}");
        assert_eq!(bench.engine.exact_save(), before, "{code}");
        assert!(out.get("changed").is_none(), "{code}: {}", out["changed"]);
    }
    // A load that cannot find one of its names imports none of them.
    let (_dir, lib) = library();
    let mut bench = Bench::new();
    let before = bench.engine.exact_save().to_vec();
    assert_eq!(
        bench.result(&format!("try {{ D.libraries.load('{lib}', {{objects: ['Light', 'Nope']}}); }} catch (e) {{ return [e.code, D.objects.length]; }}")),
        json!(["RNA_TYPE", 3])
    );
    assert_eq!(bench.engine.exact_save(), before);
}

#[test]
fn context_and_collections_keep_their_lookups() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("const over = Object.create(C); const layer = C.view_layer.objects; let refused; try { layer['Cube'] = null; } catch (e) { refused = e.code; } const me = D.meshes.get('Cube'); const mod = D.objects.get('Cube').modifiers.new('S', 'SUBSURF'); const empty = D.meshes.new('Empty'); empty.vertices.foreach_get('co', new Float32Array(0)); return [over.scene.name, over.view_layer === C.view_layer, over.mode, layer['Cube'].name, layer[0].name, layer.get('Cube') === D.objects.get('Cube'), layer.length, refused, me.uv_layers.get('Nope'), me.uv_layers.length, me.uv_layers.keys(), mod.is_editable, mod.nope, mod.keys(), mod.get('x', 1), mod.library, C.nope, D.nope];"),
        json!(["Scene", true, "OBJECT", "Cube", "Camera", true, 3, "RNA_TYPE", null, 1, ["UVMap"], true, null, [], 1, null, null, null])
    );
    assert_eq!(
        bench.result("const ob = D.objects.get('Light'); D.objects.remove(ob); const out = []; for (const f of [() => ob.select_get(), () => ob.select_set(false), () => ob.name]) { try { f(); out.push('ran'); } catch (e) { out.push(e.code); } } return out;"),
        json!(["RNA_REMOVED", "RNA_REMOVED", "RNA_REMOVED"])
    );
}

#[test]
fn an_operator_override_names_its_objects() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("for (const name of ['KeepA', 'KeepB', 'DeleteMe']) { const ob = D.objects.new(name, null); C.scene.collection.objects.link(ob); } bpy.ops.object.select_all({action: 'DESELECT'}); D.objects.get('KeepA').select_set(true); D.objects.get('KeepB').select_set(true); const status = bpy.ops.object.delete({}, {selected_objects: [D.objects.get('DeleteMe')], active_object: D.objects.get('DeleteMe')}); let refused; try { bpy.ops.object.delete({}, {area: 'VIEW_3D'}); } catch (e) { refused = e.message; } return [status, D.objects.keys(), C.selected_objects.map((o) => o.name), refused];"),
        json!([["FINISHED"], ["Camera", "Cube", "KeepA", "KeepB", "Light"], ["KeepA", "KeepB"], "bpy.ops.object.delete: context_override.area: expected a ScrArea reference"])
    );
    // A deleted parent lets its children go, and so does everything else that pointed at a
    // deleted object: the scene's camera, a constraint's target, a modifier's object.
    assert_eq!(
        bench.result("const [a, b, cube, cam, light] = ['KeepA', 'KeepB', 'Cube', 'Camera', 'Light'].map((name) => D.objects.get(name)); b.parent = a; const track = cube.constraints.new('TRACK_TO'); track.target = light; const cut = cube.modifiers.new('Cut', 'BOOLEAN'); cut.object = a; const follow = b.constraints.new('COPY_LOCATION'); follow.target = cam; bpy.ops.object.select_all({action: 'DESELECT'}); a.select_set(true); light.select_set(true); const status = bpy.ops.object.delete(); const after = [D.objects.keys(), b.parent, track.target, cut.object, cube.constraints.length, cube.modifiers.length, follow.target.name, C.scene.camera.name]; D.objects.remove(cam); let gone; try { a.name; } catch (e) { gone = e.code; } return [status, after, follow.target, C.scene.camera, D.objects.keys(), gone];"),
        json!([["FINISHED"], [["Camera", "Cube", "KeepB"], null, null, null, 1, 1, "Camera", "Camera"], null, null, ["Cube", "KeepB"], "RNA_REMOVED"])
    );
    // The document a save reopens holds no pointer to what was deleted.
    let reopened = NativeEngine::from_bytes(bench.engine.exact_save()).unwrap();
    let scene = reopened.active_scene().unwrap();
    assert_eq!(reopened.ptr(scene, "camera").unwrap(), None);
    assert_eq!(reopened.items(Kind::Object).len(), 2);
    // A failed run brings the objects back with what pointed at them.
    bench
        .run("bpy.ops.object.select_all({action: 'SELECT'}); bpy.ops.object.delete(); throw new Error('late');")
        .unwrap_err();
    assert_eq!(
        bench.result("return D.objects.keys();"),
        json!(["Cube", "KeepB"])
    );
    // An operator that fails leaves nothing of itself, and a poll answers.
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("try { bpy.ops.mesh.primitive_cube_add({location: [1, 2]}); } catch (e) {} const fan = bpy.ops.mesh.primitive_cylinder_add({vertices: 5, end_fill_type: 'TRIFAN'}); const cyl = C.object.data; bpy.ops.mesh.primitive_cone_add({vertices: 5, radius1: 0, radius2: 1}); const cone = C.object.data; return [D.meshes.keys(), cyl.vertices.length, cyl.polygons.length, cone.vertices.length, cone.polygons.length, bpy.ops.wm.save_mainfile.poll(), bpy.ops.object.delete.poll(), bpy.ops.render.swap_dimensions.poll()];"),
        json!([["Cone", "Cube", "Cylinder"], 12, 15, 6, 6, true, true, true])
    );
    assert_eq!(
        bench.result("bpy.ops.mesh.primitive_plane_add(); const first = C.object.data.uv_layers.length; bpy.ops.mesh.primitive_plane_add({calc_uvs: false}); return [first, C.object.data.uv_layers.length];"),
        json!([1, 0])
    );
}

#[test]
fn the_policy_covers_operators_with_a_script_body() {
    let mut bench = Bench::new();
    let before = bench.engine.exact_save().to_vec();
    bench.result("D.texts.new('swap').from_string('bpy.ops.render.swap_dimensions();'); D.texts.new('polls').from_string('return [bpy.ops.render.swap_dimensions.poll(), bpy.ops.object.select_all.poll()];');");
    let prepared = bench.engine.exact_save().to_vec();
    assert_ne!(prepared, before);
    let error = bench.request(json!({"text": "swap"})).unwrap_err();
    assert_eq!(
        error.details.unwrap()["capability"],
        "call bpy.ops.render.swap_dimensions"
    );
    assert_eq!(
        bench.request(json!({"text": "polls"})).unwrap()["result"],
        json!([false, true])
    );
    let error = bench
        .request(json!({"rollback": true, "code": "bpy.ops.render.swap_dimensions();"}))
        .unwrap_err();
    assert!(
        error
            .message
            .contains("rollback:true does not support bpy.ops.render.swap_dimensions"),
        "{}",
        error.message
    );
    assert_eq!(bench.engine.exact_save(), prepared);
    // The caller's own program runs it, and the change is reported.
    let out = bench.run("bpy.ops.render.swap_dimensions();").unwrap();
    assert_eq!(out["changed"]["datablocks"]["scenes"]["changed"], 1);
}

#[test]
fn an_extension_that_is_not_installed_is_not_imported() {
    let mut bench = Bench::new();
    for code in [
        "import 'ext:0123456789abcdef0123456789abcdef';",
        "await import('ext:0123456789abcdef0123456789abcdef');",
    ] {
        let error = bench.fails(code);
        assert!(
            error.message.contains("EXT_NOT_INSTALLED"),
            "{}",
            error.message
        );
    }
}
/// An extension that places a marker and counts objects, installed in `project`: its files
/// by path, and the digest of its one asset.
fn install_scene_kit(project: &Path) -> (std::collections::BTreeMap<String, Vec<u8>>, String) {
    let (asset_bytes, asset_b3) = ba_ext::write_blob(project, b"verified-asset-payload").unwrap();
    let mut files = std::collections::BTreeMap::new();
    files.insert(
        "esm/math_helper.js".to_string(),
        b"import { Vector } from 'mathutils';\nexport function offsetPos(pos, dz) {\n  const v = Vector(pos).add(Vector([0, 0, dz]));\n  return [v[0], v[1], v[2]];\n}\n".to_vec(),
    );
    files.insert(
        "esm/place.js".to_string(),
        b"import bpy from 'bpy';\nimport { offsetPos } from './math_helper.js';\nexport async function place(ctx) {\n  if (ctx.phase === 'plan') {\n    return { kind: 'place', name: ctx.input.name, effects: ['scene'] };\n  }\n  const mesh = bpy.data.meshes.new(ctx.input.name + '_Mesh');\n  const ob = bpy.data.objects.new(ctx.input.name, mesh);\n  bpy.context.scene.collection.objects.link(ob);\n  ob.location = offsetPos(ctx.input.pos, ctx.input.dz || 0);\n  bpy.context.view_layer.update();\n  return { object: ob.name, location: [ob.location[0], ob.location[1], ob.location[2]], asset: ctx.input.use_asset ? ctx.asset('ref.blob') : null };\n}\n".to_vec(),
    );
    files.insert(
        "esm/inspect_only.js".to_string(),
        b"import bpy from 'bpy';\nexport async function count(ctx) {\n  if (ctx.phase === 'plan') return { kind: 'count' };\n  return { objects: Array.from(bpy.data.objects).length };\n}\n".to_vec(),
    );
    files.insert(
        "schemas/place.json".to_string(),
        serde_json::to_vec(&json!({
            "type": "object",
            "required": ["name", "pos"],
            "properties": {
                "name": {"type": "string", "minLength": 1},
                "pos": {"type": "array", "minItems": 3, "maxItems": 3, "items": {"type": "number"}},
                "dz": {"type": "number"},
                "use_asset": {"type": "boolean"}
            },
            "additionalProperties": false
        }))
        .unwrap(),
    );
    files.insert(
        "schemas/count.json".to_string(),
        serde_json::to_vec(
            &json!({"type": "object", "properties": {}, "additionalProperties": false}),
        )
        .unwrap(),
    );
    let integrity = ba_ext::build_integrity_table(&files).unwrap();
    files.insert(
        "integrity.json".to_string(),
        serde_json::to_vec(&integrity).unwrap(),
    );
    let manifest = json!({
        "schema": "baku.extension/1",
        "id": "acme.scene_kit",
        "version": "1.0.0",
        "summary": "Place and count verified scene objects.",
        "keywords": ["place", "marker", "locator", "count"],
        "tags": ["scene", "layout"],
        "capabilities": ["scene.place", "scene.count"],
        "cards": {
            "marker.place": {"cap": "scene.place", "usage": "Create and place a named scene marker.", "example": {"name": "PinA", "pos": [1, 2, 0]}},
            "scene.count": {"cap": "scene.count", "usage": "Count objects currently in the scene.", "example": {}}
        },
        "runtime": {"abi": "baku.ps-esm/1", "blender": "5.3"},
        "quickstart": {
            "marker.place": {"intents": ["place marker", "create locator"]},
            "scene.count": {"intents": ["count objects"]}
        },
        "operations": {
            "marker.place": {"entry": "esm/place.js#place", "schema": "schemas/place.json", "needs": ["math"], "effects": ["scene"]},
            "scene.count": {"entry": "esm/inspect_only.js#count", "schema": "schemas/count.json", "effects": ["read"]}
        },
        "modules": {"math": "esm/math_helper.js"},
        "assets": {"ref.blob": {"type": "bin", "bytes": asset_bytes, "blake3": asset_b3}}
    });
    files.insert(
        "extension.json".to_string(),
        serde_json::to_vec(&manifest).unwrap(),
    );
    ba_ext::install_from_map(project, &files, None).unwrap();
    (files, asset_b3)
}

#[test]
fn an_extension_the_session_bound_is_imported_verified() {
    let dir = tempfile::tempdir().unwrap();
    let project = real(dir.path()).join("film");
    std::fs::create_dir_all(&project).unwrap();
    let (files, asset_b3) = install_scene_kit(&project);
    let mut bench = Bench::new();
    let use_it = "return await ba.extensions.use(params);";

    // No project bound: an ext: import finds nothing, and a lockfile under the program's
    // root binds nothing.
    let found = ba_ext::search_project(&project, "place marker tag:layout", 3).unwrap();
    let module = found.items[0].module.clone();
    let place = |name: &str| json!({"module": module, "input": {"name": name, "pos": [1.0, 2.0, 3.0], "dz": 0.5}});
    let error = bench
        .request(json!({"code": use_it, "params": place("Unbound"), "root": project}))
        .unwrap_err();
    assert!(
        error.message.contains("EXT_NOT_INSTALLED"),
        "{}",
        error.message
    );
    let error = bench
        .request(
            json!({"code": "return ba.extensions.list({query: 'place marker'});", "root": project}),
        )
        .unwrap_err();
    assert!(
        error.message.contains("never auto-bind"),
        "{}",
        error.message
    );

    // Bound by the session: the module is the operation, its input checked against its schema.
    bench.host.extensions = Some(project.clone());
    let out = bench
        .request(json!({
            "code": "const {submit} = await import(params.module); const out = await submit(params.input); return [out, fs.read_bytes(out.output.asset).length];",
            "params": {"module": module, "input": {"name": "Beacon1", "pos": [1.0, 2.0, 3.0], "dz": 0.5, "use_asset": true}},
        }))
        .unwrap();
    let submitted = &out["result"][0];
    assert_eq!(submitted["selected"]["id"], "acme.scene_kit");
    assert_eq!(submitted["selected"]["operation"], "marker.place");
    assert_eq!(submitted["output"]["object"], "Beacon1");
    assert_eq!(submitted["output"]["location"][2], 3.5);
    // The asset is a file of the store, readable by the run as that one verified file.
    assert!(
        submitted["output"]["asset"]
            .as_str()
            .unwrap()
            .contains(&asset_b3)
    );
    assert_eq!(out["result"][1], 22);
    let beacon = bench.engine.find(Kind::Object, "Beacon1").unwrap();
    assert_eq!(
        bench.engine.get_json(beacon, "location").unwrap(),
        json!([1.0, 2.0, 3.5])
    );
    let again = bench
        .request(json!({"code": use_it, "params": place("Beacon2"), "detail": true}))
        .unwrap();
    assert_eq!(again["result"]["output"]["object"], "Beacon2");
    assert!(
        again["detail"]["modules"]["cache_hits"].as_u64().unwrap() >= 1,
        "{again}"
    );
    let listed = bench.result("const found = ba.extensions.list({query: 'count objects', k: 3}); const d = ba.extensions.describe(found.items[0].module, {full: true}); const out = await ba.extensions.use({id: d.id, op: d.op}); return [d.id, d.op, out.output.objects, (await ba.extensions.load(found.items[0].module)).submit !== undefined];");
    assert_eq!(listed[0], "acme.scene_kit");
    assert_eq!(listed[1], "scene.count");
    assert!(
        listed[2].as_u64().unwrap() >= 5 && listed[3] == true,
        "{listed}"
    );

    // Input the schema refuses, a module of the package named directly, and a tampered file.
    let error = bench
        .request(json!({"code": use_it, "params": {"module": module, "input": {"name": "Bad", "pos": [1, 2]}}}))
        .unwrap_err();
    assert!(
        error.message.contains("VALIDATION_ERROR") || error.message.contains("minItems"),
        "{}",
        error.message
    );
    assert!(bench.engine.find(Kind::Object, "Bad").is_err());
    let modules = real(dir.path()).join("mods");
    std::fs::create_dir_all(&modules).unwrap();
    let error = bench
        .request(json!({
            "code": format!("return await import('ext-file:{}/esm/place.js');", module.strip_prefix("ext:").unwrap()),
            "module_paths": [modules],
        }))
        .unwrap_err();
    assert!(
        error.message.contains("UNDECLARED_IMPORT"),
        "{}",
        error.message
    );
    let helper_b3 = ba_ext::blake3_hex(&files["esm/math_helper.js"]);
    let helper = project
        .join(".baku/extensions/blobs")
        .join(&helper_b3[..2])
        .join(&helper_b3);
    let original = std::fs::read(&helper).unwrap();
    let mut tampered = original.clone();
    tampered[0] ^= 0xFF;
    std::fs::write(&helper, &tampered).unwrap();
    let error = bench
        .request(json!({"code": use_it, "params": place("Nope")}))
        .unwrap_err();
    assert!(error.message.contains("HASH_MISMATCH"), "{}", error.message);
    assert!(bench.engine.find(Kind::Object, "Nope").is_err());
    std::fs::write(&helper, &original).unwrap();

    // The program's fs does not write the store, and a failed run puts back what the
    // extension did.
    let error = bench
        .request(json!({"code": "fs.write('.baku/extensions/blobs/x', 'no');", "root": project}))
        .unwrap_err();
    assert!(error.message.contains("extension"), "{}", error.message);
    bench
        .request(json!({"code": format!("{} throw new Error('late');", use_it.replace("return ", "")), "params": place("Undone")}))
        .unwrap_err();
    assert!(bench.engine.find(Kind::Object, "Undone").is_err());

    // A grant taken away stops the operation, with the compiled module still cached.
    ba_ext::set_grants(&project, "acme.scene_kit", &["read".to_string()]).unwrap();
    let error = bench
        .request(json!({"code": use_it, "params": place("Stale")}))
        .unwrap_err();
    assert!(error.message.contains("INDEX_CHANGED"), "{}", error.message);
    let fresh = ba_ext::search_project(&project, "place marker tag:layout", 3).unwrap();
    let error = bench
        .request(json!({"code": use_it, "params": {"module": fresh.items[0].module, "input": {"name": "Revoked", "pos": [0, 0, 0]}}}))
        .unwrap_err();
    assert!(
        error.message.contains("CAPABILITY_MISSING"),
        "{}",
        error.message
    );
    assert!(bench.engine.find(Kind::Object, "Revoked").is_err());

    // A program the .blend carries has no extensions at all.
    ba_ext::set_grants(
        &project,
        "acme.scene_kit",
        &["read".to_string(), "scene".to_string()],
    )
    .unwrap();
    let fresh = ba_ext::search_project(&project, "place marker tag:layout", 3).unwrap();
    for (code, needle) in [
        (
            format!("await import('{}');", fresh.items[0].module),
            "blend_autorun script may not import an extension",
        ),
        (
            "return ba.extensions.list();".to_string(),
            "Cannot read properties of undefined",
        ),
    ] {
        let error = run(
            &mut bench.session(),
            &json!({"code": code}),
            ScriptOrigin::BlendAutoRun,
        )
        .unwrap_err();
        assert!(error.message.contains(needle), "{}", error.message);
    }
    let out = bench
        .request(json!({"code": use_it, "params": {"module": fresh.items[0].module, "input": {"name": "Granted", "pos": [0, 0, 0]}}}))
        .unwrap();
    assert_eq!(out["result"]["output"]["object"], "Granted");
}

#[test]
fn a_rollback_says_what_it_did_not_undo() {
    let mut bench = Bench::new();
    let error = bench
        .fails("await ba.session.save({path: '/takes/a.blend'}); await ba.session.reset({}); D.objects.get('Cube').location = [1, 1, 1]; throw new Error('late');");
    let details = error.details.unwrap();
    assert_eq!(details["rolled_back"], true);
    assert_eq!(details["saved"], json!(["/takes/a.blend"]));
    assert_eq!(details["undone"], json!({"command": "session.reset"}));
    assert_eq!(details["scene"]["objects"], 3);
    assert_eq!(details["scene"]["camera"], "Camera");
    assert!(
        error
            .fix_hint
            .unwrap()
            .ends_with("Saved during the run, still holding its state: /takes/a.blend.")
    );
    // A member that is undefined is not sent.
    assert_eq!(
        bench.result("return (await ba.scene.inspect({limit: undefined, depth: 2})).params;"),
        json!({"depth": 2})
    );
    // mesh.from_buffers' columns go to the command typed, beside its JSON: each parameter
    // that was a typed array holds an empty list.
    let upload = "const packed = new Float32Array([9, 0, 0, 0, 1, 0, 0, 0, 1, 7]); return await ba.mesh.from_buffers({name: 'Tri', skip: undefined, positions: packed.subarray(1, 10), indices: new Uint16Array([0, 1, 2]), colors: new Uint8Array([255, 0, 51, 255, 0, 255, 0, 255, 0, 0, 255, 255]), attributes: {id: {data: new Int32Array([4, 5, 6]), domain: 'POINT', type: 'INT'}}});";
    assert_eq!(
        bench.result(upload)["params"],
        json!({"name": "Tri", "positions": [], "indices": [], "colors": [], "attributes": {"id": {"data": [], "domain": "POINT", "type": "INT"}}})
    );
    // The session's handler builds the mesh from them.
    bench.host.native = true;
    let made = bench.result(upload);
    assert_eq!(made["object"], "Tri", "{made}");
    assert_eq!(
        bench.result("const read = bulk.mesh_read({object: 'Tri'}); const ids = new Int32Array(3); D.objects.get('Tri').data.attributes.get('id').data.foreach_get('value', ids); return [Array.from(read.positions), Array.from(read.face_vertices), read.color_name, Array.from(read.colors).map((c) => Math.round(c * 255)), Array.from(ids)];"),
        json!([[0, 0, 0, 1, 0, 0, 0, 1, 7], [0, 1, 2], "Color", [255, 0, 51, 255, 0, 255, 0, 255, 0, 0, 255, 255], [4, 5, 6]])
    );
    let error = bench
        .fails("await ba.mesh.from_buffers({name: 'Bad', positions: new Float32Array([NaN, 0, 0, 1, 0, 0, 0, 1, 0]), indices: new Uint16Array([0, 1, 2])});");
    assert!(
        error.message.contains("invalid positions buffer"),
        "{}",
        error.message
    );
    assert!(bench.engine.find(Kind::Object, "Bad").is_err());
    bench.host.native = false;
    // `//` is the open file's folder, and there is none; a file's program is not read from a path.
    let error = bench
        .request(json!({"root": "//", "code": "return 1;"}))
        .unwrap_err();
    assert!(
        !error.message.is_empty() && error.code != ErrorCode::InternalError,
        "{}",
        error.message
    );
    assert!(super::fs::Jail::root_param("//").is_err() || cfg!(windows));
    let error = run(
        &mut bench.session(),
        &json!({"path": "/tmp/x.js"}),
        ScriptOrigin::BlendAutoRun,
    )
    .unwrap_err();
    assert!(
        error.message.contains("not read from a path"),
        "{}",
        error.message
    );
    // A registered block is atomic whatever the request says.
    let before = bench.engine.exact_save().to_vec();
    let error = run(&mut bench.session(), &json!({"code": "D.objects.get('Cube').location = [5, 5, 5]; throw new Error('x');", "atomic": false}), ScriptOrigin::BlendAutoRun).unwrap_err();
    assert_eq!(error.details.unwrap()["rolled_back"], true);
    assert_eq!(bench.engine.exact_save(), before);
}

#[test]
fn records_describe_themselves() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("const ob = D.objects.get('Cube'); const mod = ob.modifiers.new('S', 'SUBSURF'); const curve = ob.driver_add('location', 1); const v = new Vector([1, 2, 3]); let light; try { D.lights.new('L', 'NOPE'); } catch (e) { light = e.code; } const group = D.node_groups.new('G', 'TextureNodeTree'); let bad; try { D.node_groups.new('G', 'Nope'); } catch (e) { bad = e.code; } return [mod.type, curve.data_path, v.x + v.y + v.z, v instanceof Vector, light, D.lights.keys(), group.bl_idname, bad, D.node_groups.length];"),
        json!(["SUBSURF", "location", 6, true, "RNA_TYPE", ["Light"], "TextureNodeTree", "RNA_TYPE", 1])
    );
    assert_eq!(
        bench.result("const me = D.meshes.get('Cube'); const maps = me.uv_layers; const seen = []; for (const map of maps) { seen.push(map.name); } const made = maps.new({name: 'B'}); return [seen, Array.from(maps).map((m) => m.name), [...maps].length, maps[0].name, maps['UVMap'].name, maps.active.name, maps.get('UVMap') === maps[0], maps.items()[0][0], D.meshes.new('Bare').uv_layers.active, made.name, me.uv_layers.keys()];"),
        json!([["UVMap"], ["UVMap"], 1, "UVMap", "UVMap", "UVMap", true, "UVMap", null, "B", ["UVMap", "B"]])
    );
    // The camera's frame, and a point on its axis lands in the middle of it.
    let out = bench.result("import { world_to_camera_view } from 'bpy_extras.object_utils'; const cam = D.objects.get('Camera'); const frame = cam.data.view_frame({scene: C.scene}).map((v) => v.toArray()); const mid = world_to_camera_view(C.scene, cam, cam.matrix_world.matmul(Vector([0, 0, -5]))).toArray(); return [frame, mid];");
    let near = |value: &Value, want: f64| (value.as_f64().unwrap() - want).abs() < 1e-5;
    let corners = [
        [0.5, 0.28125],
        [0.5, -0.28125],
        [-0.5, -0.28125],
        [-0.5, 0.28125],
    ];
    for (corner, want) in out[0].as_array().unwrap().iter().zip(corners) {
        assert!(
            near(&corner[0], want[0]) && near(&corner[1], want[1]) && near(&corner[2], -25. / 18.),
            "{corner}"
        );
    }
    assert!(
        near(&out[1][0], 0.5) && near(&out[1][1], 0.5) && near(&out[1][2], 5.),
        "{}",
        out[1]
    );
    // A data function that touches a file is blocked for a file-carried program.
    bench.result("D.texts.new('loads').from_string(\"const out = []; for (const f of [() => D.images.load('/a.png'), () => D.texts.load('/a.txt'), () => D.libraries.write('/a.blend', []), () => D.texts.get('loads').write('x')]) { try { f(); out.push('ran'); } catch (e) { out.push(String(e.message).includes('PERMISSION_DENIED') ? 'denied' : e.code); } } return out;\");");
    assert_eq!(
        bench.request(json!({"text": "loads"})).unwrap()["result"],
        json!(["denied", "denied", "denied", "denied"])
    );
    assert_eq!(
        bench.result("const out = []; for (const f of [() => D.images.load('/a.png'), () => D.libraries.write('/a.blend', [])]) { try { f(); out.push('ran'); } catch (e) { out.push(e.code); } } return out;"),
        json!(["RNA_CALL", "RNA_VALUE"])
    );
}

#[test]
fn native_stage_namespace_names_are_present_or_guarded_on_the_daemon() {
    let names: Value = serde_json::from_str(ba_native_script::API_NAMES).unwrap();
    let check = r#"
        import { __table_has } from "bpy";
        const own = (obj, key) => Object.hasOwn(obj, key);
        const missing = [];
        for (const key of params.globals)
            if (key !== "shape" && globalThis[key] === undefined) missing.push(key);
        if (!own(globalThis, "shape")) missing.push("shape");
        for (const [group, keys] of Object.entries(params.ba)) {
            if (!own(ba, group)) missing.push(`ba.${group}`);
            else if (keys) for (const key of keys)
                if (!own(ba[group], key)) missing.push(`ba.${group}.${key}`);
        }
        for (const key of params.shape)
            if (key === "doc" || key === "sketch"
                ? !own(ba.shape,key) || typeof ba.shape[key] !== "object"
                : typeof ba.shape[key] !== "function") missing.push(`ba.shape.${key}`);
        for (const key of params.doc)
            if (typeof ba.shape.doc[key] !== "function") missing.push(`ba.shape.doc.${key}`);
        for (const key of params.bpy) if (!own(bpy,key)) missing.push(`bpy.${key}`);
        for (const key of params.data) if (D[key] === undefined) missing.push(`bpy.data.${key}`);
        for (const [group, keys] of Object.entries(params.ops))
            for (const key of keys) if (!__table_has(`${group}.${key}`)) missing.push(`bpy.ops.${group}.${key}`);
        return missing;
    "#;
    let mut daemon = Bench::new();
    let out = daemon.request(json!({"code": check, "params": names})).unwrap();
    assert_eq!(out["result"], json!([]));
}

#[test]
fn native_stage_import_and_spatial_queries_agree_with_the_daemon() {
    let mut daemon = Bench::new();
    let root = real(daemon.scratch.path());
    let author = root.join("author");
    let mut fixture = ba_native_script::open(&author).unwrap();
    fixture.run("script.run", &json!({"code":"ba.shape.box(2).put('Fixture');"})).unwrap();
    fixture.save_blend(&root.join("fixture.blend")).unwrap();
    std::fs::write(root.join("tri.obj"), "o Tri\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
    let params = json!({"root": root, "code": r#"
        const b = ba.shape.import('fixture.blend', {prefix:'B_', at:[3,0,0]});
        const o = ba.shape.doc.import('tri.obj', {prefix:'O_', scale:-2, at:[3,0,1]});
        return {
            names:[b.names,o.names],
            parts:ba.shape.doc.list().filter(p=>p.name.startsWith('B_') || p.name.startsWith('O_')),
            comparison:ba.shape.compare('B_Fixture','B_Fixture'),
            clearance:ba.shape.clearance('B_Fixture','O_Tri'),
            surfaces:ba.shape._surfaces(['O_Tri']),
        };
    "#});
    let mut native = ba_native_script::open(&root.join("reference")).unwrap();
    let expected = native.run("script.run",&params).unwrap();
    let actual = daemon.request(params).unwrap();
    assert_eq!(actual["result"], expected["result"]);
}

#[test]
fn native_stage_document_edits_and_keyframes_agree_across_runs() {
    let mut daemon = Bench::new();
    let mut native = ba_native_script::open(daemon.scratch.path()).unwrap();
    let setup = r#"
        const s = ba.shape;
        const part = s.box(2).put('Original');
        s.inst(part, [[4,0,0]]);
        s.timeline({fps:24,start:1,end:9});
        s.key('Original',1,{at:[0,0,0]},{ease:'linear'});
        s.key('Original',9,{at:[4,0,0]},{ease:'linear'});
        s.key('Original',1,{scale:1});
        s.key('Original',9,{scale:3});
        return s.doc.get('Original').center;
    "#;
    let expected = native.run("script.run", &json!({"code":setup})).unwrap();
    assert_eq!(daemon.result(setup), expected["result"]);
    let edit = r#"
        const s = ba.shape;
        const doc = s.doc;
        const eased = s._evalFrame(3) && Array.from(D.objects.get('Original').scale);
        const sampled = s._evalFrame(5);
        const frame = C.scene.frame_current;
        const animated = Array.from(D.objects.get('Original').location);
        doc.clearKeys('Original');
        const afterClear = s._evalFrame(7);
        doc.update('Original',{move:[0,1,0]});
        doc.rename('Original','Renamed');
        doc.cut('Renamed',s.box(0.5).move(2,1,0));
        return [eased,sampled,frame,animated,afterClear,doc.get('Renamed').center,doc.get('Inst_0').center];
    "#;
    let expected = native.run("script.run", &json!({"code":edit})).unwrap();
    assert_eq!(daemon.result(edit), expected["result"]);
}

#[test]
fn native_stage_studio_finishes_a_deferred_frame_after_await_and_return() {
    let mut daemon = Bench::new();
    let mut native = ba_native_script::open(daemon.scratch.path()).unwrap();
    let setup = r#"
        const shape = ba.shape;
        shape._setRes(400,300);
        shape.sky({model:'nishita',sunElevation:25});
        shape.studio('product');
        const box = shape.box(2).put('Hero');
        shape.group('Figures', [box]);
        shape.frame(box, {view:'front', dof:{focus:box, fstop:4}});
        await Promise.resolve();
        shape.doc.update('Figures',{move:[0,0,0.25]});
        return shape.doc.has('Studio Camera');
    "#;
    let expected = native.run("script.run", &json!({"code":setup})).unwrap();
    assert_eq!(expected["result"], false);
    assert_eq!(daemon.result(setup), expected["result"]);
    let review = r#"
        const shape = ba.shape;
        const camera = D.objects.get('Studio Camera');
        const approx = xyz => Array.from(xyz,x=>Math.round(x*10000)/10000);
        return {
            lights: ['Fill','Key','Rim'].filter(n=>D.objects.get(n)?.type === 'LIGHT'),
            floor: shape.doc.has('Studio Ground'),
            world: C.scene.world.name,
            camera: approx(camera.location),
            resolution: [C.scene.render.resolution_x,C.scene.render.resolution_y],
            groups: shape.doc.info().groups,
        };
    "#;
    let expected = native.run("script.run", &json!({"code":review})).unwrap();
    assert_eq!(daemon.result(review), expected["result"]);
}

#[test]
fn native_stage_shape_rig_and_skin_agree_with_the_daemon() {
    let mut daemon = Bench::new();
    let mut native = ba_native_script::open(daemon.scratch.path()).unwrap();
    let setup = r#"
        const shape = ba.shape;
        const rig = shape.rig("Rig",{
            Root:{head:[0,0,0],tail:[0,0,1]},
            Tip:{parent:"Root",tail:[1,0,1],roll:20},
        });
        const body = shape.box(1).put("Body");
        const skin = shape.doc.skin(body,rig,"Root");
        rig.constrain("Root","limit_rotation",{x:[-20,20]});
        rig.ik("Tip",{target:[0,1,1],pole:[1,0,2],chainLen:2});
        rig.pose({Root:{rot:[15,0,0]}});
        rig.key(1,{Tip:{loc:[0,0,0]}},{ease:"linear"});
        rig.key(3,{Tip:{loc:[1,0,0]}},{ease:"linear"});
        return {bones:rig.bones.map(b=>b.name), skin};
    "#;
    let expected = native.run("script.run",&json!({"code":setup})).unwrap();
    assert_eq!(daemon.result(setup),expected["result"]);
    let review = r#"
        const ob = D.objects.get("Rig");
        const body = D.objects.get("Body");
        return {
            parents:Array.from(ob.data.bones,b=>[b.name,b.parent?.name ?? null]),
            constraints:Array.from(ob.pose.bones,b=>Array.from(b.constraints,c=>c.type)),
            skin:body.modifiers.get("Armature").object.name,
            evaluated:ba.shape._evalFrame(2),
            shift:Array.from(ob.pose.bones.get("Tip").location),
        };
    "#;
    assert_eq!(daemon.result(review),json!({
        "parents":[["Root",null],["Tip","Root"]],
        "constraints":[["LIMIT_ROTATION"],["IK"]],
        "skin":"Rig","evaluated":true,"shift":[0.5,0,0]
    }));
}

#[test]
fn native_stage_shape_solvers_publish_to_the_same_scene() {
    let mut daemon = Bench::new();
    let mut native = ba_native_script::open(daemon.scratch.path()).unwrap();
    let setup = r#"
        const s = ba.shape;
        s.box(0.5).move(0,0,1).put("Shard");
        s.plane(0.5,0.5,{segs:3}).move(1,0,1).put("Fabric");
        s.physics("Shard",{kind:"rigid"});
        const cloth = s.cloth("Fabric",{frames:1,colliders:[]});
        const [rigid] = s.solvePhysics({frames:3,floor:false});
        const fluid = s.fluid({name:"Drop",frames:1,res:16,center:[2,0,0.5],size:0.5});
        return [cloth.vertices,cloth.triangles,rigid.final,fluid.vertices,fluid.triangles];
    "#;
    let expected = native.run("script.run",&json!({"code":setup})).unwrap();
    assert_eq!(daemon.result(setup),expected["result"]);
    let review = r#"
        const s = ba.shape;
        return ['Shard','Fabric','Drop'].map(name=>{
            const b = s.doc.get(name).bbox;
            return [b.min,b.max].map(c=>c.map(x=>Math.round(x*100000)/100000));
        });
    "#;
    let expected = native.run("script.run",&json!({"code":review})).unwrap();
    assert_eq!(daemon.result(review),expected["result"]);
}

#[test]
fn solid_boolean_and_linked_instances_agree_with_the_native_stage() {
    let code = r#"
        const tool = ba.shape.box(1).move(1, 0, 0);
        const solid = ba.shape.box(2).cut(tool);
        const prototype = solid.put("Part");
        const copies = ba.shape.inst(prototype, [[0, 0, 0], [3, 0, 0]]);
        const a = D.objects.get(copies[0].name);
        const b = D.objects.get(copies[1].name);
        return {
            solid: solid.stats(),
            parts: ba.shape.doc.list("Part"),
            shared: a.data === b.data,
            centers: copies.map(copy => copy.center)
        };
    "#;
    let mut daemon = Bench::new();
    let mut stage = ba_native_script::open(daemon.scratch.path()).unwrap();
    let native = stage.run("script.run", &json!({"code": code})).unwrap();
    assert_eq!(daemon.result(code), native["result"]);
}

#[test]
fn evaluated_boolean_follows_cutter_motion_and_mesh_edits() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result(r#"
            bpy.ops.mesh.primitive_cube_add({size:2,location:[0,0,0]});
            const target = C.active_object;
            bpy.ops.mesh.primitive_cube_add({size:2,location:[1,0,0]});
            const cutter = C.active_object;
            const mod = target.modifiers.new("Cut", "BOOLEAN");
            mod.object = cutter;
            mod.operation = "DIFFERENCE";
            mod.solver = "EXACT";
            const maxX = () => {
                const mesh = target.evaluated_get(C.evaluated_depsgraph_get()).data;
                const position = new Float32Array(3 * mesh.vertices.length);
                mesh.vertices.foreach_get("co", position);
                let result = -Infinity;
                for (let i = 0; i < position.length; i += 3) result = Math.max(result, position[i]);
                return result;
            };
            const overlap = maxX();
            cutter.location.x = 3;
            const disjoint = maxX();
            const verts = cutter.data.vertices;
            const position = new Float32Array(3 * verts.length);
            verts.foreach_get("co", position);
            for (let i = 0; i < position.length; i += 3) position[i] -= 2;
            verts.foreach_set("co", position);
            const reshaped = maxX();
            mod.show_viewport = false;
            return [overlap, disjoint, reshaped, maxX()];
        "#),
        json!([0, 1, 0, 1])
    );
}

#[test]
fn script_boot_does_not_keep_the_previous_run_s_bindings() {
    let mut first = Bench::new();
    first.result(
        "import { report_warning } from 'bl_ops'; \
         report_warning('from the first run'); Vector.prototype.marker = 12; \
         bpy.path.extensions_image.add('.first-run'); \
         const first = D.objects.new('First', null); C.collection.objects.link(first);",
    );

    let mut second = Bench::new();
    assert_eq!(
        second.result(
            "import { drain_warnings } from 'bl_ops'; \
             import { Vector as ImportedVector } from 'mathutils'; \
             const v = new Vector([1, 2, 3]); \
             return [ImportedVector === Vector, v.marker ?? null, v.toArray(), \
                     drain_warnings(), D.objects.get('First')?.name ?? null, \
                     bpy.path.extensions_image.has('.first-run')];"
        ),
        json!([true, null, [1, 2, 3], [], null, false])
    );
}

#[test]
fn the_operator_table_is_a_module_under_the_run_s_policy() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("import * as bl_ops from 'bl_ops'; const again = await import('bl_ops'); const before = C.scene.render.resolution_x; JSON.parse = () => { throw new Error('shadowed parse'); }; const status = bl_ops.call('render.swap_dimensions', C, D, {}); let bound; try { bl_ops.bind({}); } catch (e) { bound = e.message; } return [again.call === bl_ops.call, bl_ops.has('render.swap_dimensions'), bl_ops.has('mesh.primitive_cube_add'), bl_ops.has('no.such'), bl_ops.poll('render.swap_dimensions', C, D), status, before, C.scene.render.resolution_x, Array.isArray(bl_ops.warnings()), bound, bpy.ops.render.swap_dimensions()];"),
        json!([true, true, true, false, true, ["FINISHED"], 1920, 1080, true, "bl_ops.bind: the operator table is bound to this run's bpy", ["FINISHED"]])
    );
    // The module's call is bpy.ops' call: a file's program and a probe are refused the same.
    bench.result("D.texts.new('direct').from_string(\"import { call, poll } from 'bl_ops'; const polled = poll('render.swap_dimensions', C, D); try { call('render.swap_dimensions', C, D, {}); } catch (e) { return [polled, e.message]; }\");");
    let out = bench.request(json!({"text": "direct"})).unwrap();
    assert_eq!(out["result"][0], false);
    assert!(
        out["result"][1]
            .as_str()
            .unwrap()
            .contains("blend_text script may not call bpy.ops.render.swap_dimensions"),
        "{out}"
    );
    let error = bench
        .request(json!({"rollback": true, "code": "import { call } from 'bl_ops'; call('render.swap_dimensions', C, D, {});"}))
        .unwrap_err();
    assert!(
        error
            .message
            .contains("rollback:true does not support bpy.ops.render.swap_dimensions"),
        "{}",
        error.message
    );
}

#[test]
fn an_operator_works_on_the_object_it_is_given() {
    let (_a, lib_a) = library();
    let (_b, lib_b) = library();
    let mut bench = Bench::new();
    // Two libraries each hold a Cube beside the local one: a load answers with its own.
    assert_eq!(
        bench.result(&format!("const a = D.libraries.load('{lib_a}', {{objects: ['Cube'], link: true}}).objects[0]; const b = D.libraries.load('{lib_b}', {{objects: ['Cube'], link: true}}).objects[0]; const again = D.libraries.load('{lib_a}', {{objects: ['Cube'], link: true}}).objects[0]; return [a === again, a === b, a.library === b.library, a.library.filepath.length > 0, bpy.path.abspath('//x.png', {{library: a.library}}).endsWith('x.png')];")),
        json!([true, false, false, true, true])
    );
    // The linked cube is named by what it is: the local Cube of the same name is not the target.
    assert_eq!(
        bench.result("const local = D.objects.values().find((o) => o.name === 'Cube' && o.library === null); const linked = D.objects.values().find((o) => o.name === 'Cube' && o.library !== null); let outcome; try { outcome = bpy.ops.object.delete({}, {object: linked, selected_objects: [linked, linked]}); } catch (e) { outcome = e.code; } const removed = []; for (const f of [() => bpy.ops.object.delete({}, {object: D.meshes.get('Cube')}), () => bpy.ops.object.delete(3), () => bpy.ops.object.delete({}, 'Cube'), () => bpy.ops.mesh.primitive_cube_add({size: NaN}), () => bpy.ops.mesh.primitive_cube_add({size: null}), () => bpy.ops.object.empty_add({radius: Infinity})]) { try { f(); removed.push('ran'); } catch (e) { removed.push(e.code); } } return [D.objects.values().includes(local), local.name, removed, D.objects.length];"),
        json!([true, "Cube", ["VALIDATION_ERROR", "RNA_TYPE", "RNA_TYPE", "RNA_VALUE", "RNA_VALUE", "RNA_VALUE"], bench.engine.items(Kind::Object).len()])
    );
    // A parent and its child go together.
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("const p = D.objects.new('P', null), c = D.objects.new('K', null); for (const ob of [p, c]) { C.scene.collection.objects.link(ob); } c.parent = p; return [bpy.ops.object.delete({}, {selected_objects: [p, c]}), D.objects.keys()];"),
        json!([["FINISHED"], ["Camera", "Cube", "Light"]])
    );
}

#[test]
fn a_distance_is_negative_only_inside_a_closed_surface() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("bpy.ops.mesh.primitive_cylinder_add({end_fill_type: 'NOTHING', location: [10, 0, 0]}); const tube = C.object.name; const open = (await bulk.mesh_distance({object: tube, positions: new Float32Array([10, 0, 0])})).distances[0]; const cube = Array.from((await bulk.mesh_distance({object: 'Cube', positions: new Float32Array([0, 0, 0, 0, 0, 3])})).distances); const bad = []; for (const args of [{object: 'Cube', remove: 'g'}, {object: 'Cube', remove: [3]}, {object: 'Cube', clear: 1}, {object: 'Cube', groups: {name: 'g'}}, {object: 'Cube', groups: [, {name: 'g'}]}]) { try { await bulk.vertex_groups(args); bad.push('ran'); } catch (e) { bad.push(e.code); } } try { await bulk.vertex_group_weights({object: 'Cube', groups: 'g'}); bad.push('ran'); } catch (e) { bad.push(e.code); } return [Math.round(open * 1000), cube.map((d) => Math.round(d * 1000)), bad];"),
        json!([995, [-1000, 2000], ["VALIDATION_ERROR", "VALIDATION_ERROR", "VALIDATION_ERROR", "VALIDATION_ERROR", "VALIDATION_ERROR", "VALIDATION_ERROR"]])
    );
}

#[test]
fn a_file_s_operator_names_one_file_under_its_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = real(dir.path());
    let policy = Policy {
        origin: ScriptOrigin::BlendText,
        rollback: false,
        root: Some(root.clone()),
    };
    let check = |kwargs: Value| {
        policy
            .operator_arguments_refusal("wm.obj_export", kwargs.as_object().unwrap())
            .is_none()
    };
    assert!(check(json!({"filepath": "out.obj"})));
    assert!(!check(json!({})));
    assert!(!check(json!({"filepath": "../out.obj"})));
    assert!(!check(json!({"filepath": "out.obj", "directory": "/etc"})));
    assert!(!check(
        json!({"filepath": "out.obj", "files": [{"name": "passwd"}]})
    ));
    assert!(!check(json!({"filepath": "frame_####.obj"})));
    assert!(!check(json!({"filepath": ba_ext::LOCKFILE_NAME})));
    let caller = Policy {
        origin: ScriptOrigin::Caller,
        rollback: false,
        root: None,
    };
    assert!(
        caller
            .operator_arguments_refusal(
                "wm.obj_export",
                json!({"directory": "/etc"}).as_object().unwrap()
            )
            .is_none()
    );
    // A file with a second name is not written through: the other name may be outside the root.
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("theirs.txt"), "theirs").unwrap();
        std::fs::hard_link(outside.path().join("theirs.txt"), root.join("alias.txt")).unwrap();
        let mut bench = Bench::new();
        let error = bench
            .request(json!({"root": root, "code": "fs.write('alias.txt', 'mine');"}))
            .unwrap_err();
        assert!(
            error.message.contains("more than one name"),
            "{}",
            error.message
        );
        assert_eq!(
            std::fs::read_to_string(outside.path().join("theirs.txt")).unwrap(),
            "theirs"
        );
    }
}

#[test]
fn owned_records_are_found_and_written() {
    let mut bench = Bench::new();
    assert_eq!(
        bench.result("const ob = D.objects.get('Cube'); const mod = ob.modifiers.new('Sub', 'SUBSURF'); const fc = ob.driver_add('location', 1); fc.driver.expression = 'frame * 2'; const vars = fc.driver.variables.length; const m = D.materials.new('M'); const before = ob.material_slots.length; ob.active_material = m; const slots = ob.material_slots; const other = D.materials.new('N'); slots[0].material = other; return [ob.modifiers.get('Sub') === mod, ob.modifiers['Sub'] === mod, ob.modifiers.get(''), fc.driver.expression, vars, before <= slots.length, slots.length > 0, ob.active_material === other, ob.material_slots[0].name];"),
        json!([true, true, null, "frame * 2", 0, true, true, true, "N"])
    );
    // A link names its ends.
    assert_eq!(
        bench.result("const m = D.materials.new('Wired'); m.use_nodes = true; const link = m.node_tree.links.get(0); return [link.from_node.name, link.to_node.name, typeof link.from_socket.name, typeof link.to_socket.identifier, link.to_socket.identifier.length > 0];"),
        json!(["Principled BSDF", "Material Output", "string", "string", true])
    );
    // What a mesh was given is what it gives back, slots or no slots; colors go into a color
    // attribute and nothing else.
    assert_eq!(
        bench.result("await bulk.mesh_upload({object: 'Two', positions: new Float32Array([0, 0, 0, 1, 0, 0, 1, 1, 0, 0, 1, 0]), face_vertices: new Int32Array([0, 1, 2, 0, 2, 3]), face_sizes: new Int32Array([3, 3]), material_indices: new Int32Array([1, 2])}); const read = await bulk.mesh_read({object: 'Two', evaluated: false}); let code; try { await bulk.mesh_upload({object: 'One', positions: new Float32Array([0, 0, 0, 1, 0, 0, 1, 1, 0, 0, 1, 0]), face_vertices: new Int32Array([0, 1, 2]), face_sizes: new Int32Array([3]), colors: new Float32Array(12), color_name: 'position'}); } catch (e) { code = [e.code, String(e.message).includes('is not a color attribute')]; } return [Array.from(read.material_indices), code, D.objects.get('One')];"),
        json!([[1, 2], ["VALIDATION_ERROR", true], null])
    );
    // A module path is a folder, expanded like the root.
    for (paths, needle) in [
        (json!(["//"]), ".blend"),
        (json!("mods"), "expected an array of directory paths"),
        (json!([3]), "expected an array of directory paths"),
    ] {
        let error = bench
            .request(json!({"code": "return 1;", "module_paths": paths}))
            .unwrap_err();
        assert!(error.message.contains(needle), "{}", error.message);
    }
    // An empty scene that a failed run filled is reported as it is again.
    let mut bench = Bench::new();
    bench.engine = NativeEngine::new().unwrap();
    let error = bench.fails("const ob = D.objects.new('X', null); C.scene.collection.objects.link(ob); throw new Error('no');");
    let details = error.details.unwrap();
    assert_eq!(
        details["scene"],
        json!({"filepath": null, "objects": 0, "camera": null})
    );
    assert!(
        error
            .fix_hint
            .unwrap()
            .contains("an unsaved scene (0 objects, no camera)")
    );
}

#[test]
fn half_done_work_is_not_left_behind() {
    let mut bench = Bench::new();
    // Fail after the script body has created both a modifier and a node group.
    assert_eq!(
        bench.result(r#"
            import * as bl_ops from 'bl_ops';
            const ob = D.objects.get('Cube');
            C.view_layer.objects.active = ob;
            let partial;
            const data = {node_groups: {new(name, type) {
                D.node_groups.new(name, type);
                partial = [ob.modifiers.length, D.node_groups.length];
                throw new Error('group initialization failed');
            }}};
            const failed = [];
            for (const f of [
                () => bl_ops.call('node.new_geometry_nodes_modifier', C, data),
                () => bl_ops.call('mesh.primitive_torus_add', C, D, {align: 'INVALID'}),
            ]) {
                try { f(); failed.push('ran'); } catch (e) { failed.push('threw'); }
            }
            return [partial, failed, ob.modifiers.length, D.meshes.keys(), D.node_groups.length];
        "#),
        json!([[1, 1], ["threw", "threw"], 0, ["Cube"], 0])
    );
    // A slot takes a material or null, nothing else; the active slot is the object's own.
    assert_eq!(
        bench.result("const ob = D.objects.get('Cube'); const m = D.materials.new('M'); ob.active_material = m; const bad = []; for (const value of ['M', {}, 0, undefined, ob]) { try { ob.active_material = value; bad.push('set'); } catch (e) { bad.push(e.code); } try { ob.material_slots[0].material = value; bad.push('set'); } catch (e) { bad.push(e.code); } } const kept = ob.active_material === m; ob.active_material = null; return [bad.every((code) => code === 'RNA_VALUE'), bad.length, kept, ob.active_material, ob.material_slots.length];"),
        json!([true, 10, true, null, 1])
    );
    // An image is the size it was asked for, or is not made.
    assert_eq!(
        bench.result("const made = D.images.new('Tex', 8, 4); const bad = []; for (const args of [['A', -5, 4], ['B', 8, NaN], ['C', 8], ['D', 8, 4, true], ['E', 1e9, 1e9]]) { try { D.images.new(...args); bad.push('made'); } catch (e) { bad.push(e.code); } } return [made.name, D.images.keys(), bad];"),
        json!(["Tex", ["Tex"], ["RNA_RANGE", "RNA_VALUE", "RNA_VALUE", "RNA_TYPE", "RNA_RANGE"]])
    );
    let image = bench.engine.find(Kind::Image, "Tex").unwrap();
    let pixels = bench.engine.image_pixels(image).unwrap();
    assert_eq!((pixels.width, pixels.height), (8, 4));
    // Only the groups asked for are read, as often as they are asked for.
    assert_eq!(
        bench.result("await bulk.vertex_groups({object: 'Cube', groups: [{name: 'g', indices: new Int32Array([0, 1]), weights: 1}, {name: 'h', indices: new Int32Array([2]), weights: 0.5}]}); const got = await bulk.vertex_group_weights({object: 'Cube', groups: ['g', 'g']}); let missing; try { await bulk.vertex_group_weights({object: 'Cube', groups: ['g', 'nope']}); } catch (e) { missing = e.code; } return [got.groups.map((group) => group.name), got.groups.map((group) => Array.from(group.weights).filter((w) => w !== 0).length), got.vertices, missing];"),
        json!([["g", "g"], [2, 2], 8, "NOT_FOUND"])
    );
    // A save alone is undone as far as the session goes, and named.
    let error =
        bench.fails("await ba.session.save({path: '/takes/b.blend'}); throw new Error('late');");
    let details = error.details.unwrap();
    assert_eq!(
        (&details["rolled_back"], &details["saved"]),
        (&json!(true), &json!(["/takes/b.blend"]))
    );
}

#[test]
fn an_argument_that_is_not_there_is_not_a_default() {
    let mut bench = Bench::new();
    let before = bench.engine.exact_save().to_vec();
    assert_eq!(
        bench.result("const m = D.materials.get('nope'); const out = []; for (const f of [() => { C.view_layer.objects.active = D.objects.get('Missing') === null ? undefined : null; }, () => D.objects.new('Hero'), () => D.objects.new('Hero', undefined), () => D.lights.new('Key'), () => D.lights.new('Key', {type: 'SUN'}), () => D.node_groups.new('GN', 123), () => { D.objects.get('Camera').active_material = D.materials.get('nope') === null ? D.objects.get('Cube') : m; }, () => { D.objects.get('Cube').active_material = D.materials; }]) { try { f(); out.push('ran'); } catch (e) { out.push(e.code); } } return [out, C.view_layer.objects.active.name, D.objects.length, D.lights.keys(), D.node_groups.length];"),
        json!([["RNA_VALUE", "RNA_VALUE", "RNA_VALUE", "RNA_VALUE", "RNA_VALUE", "RNA_VALUE", "RNA_VALUE", "RNA_VALUE"], "Camera", 3, ["Light"], 0])
    );
    assert_eq!(bench.engine.exact_save(), before);
    // Only a mesh object holds material slots; a linked object's are not written, even to
    // clear what is already clear.
    let (_dir, lib) = library();
    assert_eq!(
        bench.result(&format!("const m = D.materials.new('M'); const out = []; const linked = D.libraries.load('{lib}', {{objects: ['Cube'], link: true}}).objects[0]; for (const f of [() => {{ D.objects.get('Camera').active_material = m; }}, () => {{ D.objects.new('E', null).active_material = m; }}, () => {{ linked.active_material = null; }}, () => {{ D.objects.get('Cube').active_material = null; }}]) {{ try {{ f(); out.push('ran'); }} catch (e) {{ out.push(e.code); }} }} return [out, D.objects.get('Camera').material_slots.length, D.objects.get('Cube').material_slots.length];")),
        json!([["RNA_READ_ONLY", "RNA_READ_ONLY", "RNA_LINKED", "ran"], 0, 0])
    );
}

/// Operators with a script body, on the factory scene. The values are what Blender gives
/// for the same program.
#[test]
fn script_operators_do_what_blender_s_do() {
    let mut bench = Bench::new();
    let out = bench.result(include_str!("test_operators.js"));
    assert_eq!(
        out,
        json!({
            "to_deltas": [["FINISHED"], [0, 0, 0], [1, 2, 3], [0.1, 0.2, 0.3], [1, 1, 1], [2, 2, 2]],
            "anim_to_deltas": ["FINISHED"],
            "swap": [["FINISHED"], 1080, 1920],
            "select_camera": [["FINISHED"], ["Camera"], "Camera"],
            "pattern": [["FINISHED"], ["Light"], ["FINISHED"], ["Camera", "Cube", "Light"]],
            "hierarchy": [["FINISHED"], ["Light"], "Light", ["FINISHED"], ["Cube", "Light"], ["FINISHED"]],
            "hide_clear": [["FINISHED"], false, false],
            "isolate": [["FINISHED"], [["Camera", false], ["Cube", false], ["Light", false]]],
            "subsurf": [["FINISHED"], [["SUBSURF", 2]], ["FINISHED"], [["SUBSURF", 3]]],
            "props": [["FINISHED"], ["height"]],
            "rename": [["FINISHED"], ["Camera", "LIGHT", "TUBE"]],
            "randomize": [["FINISHED"], 3],
        })
    );
}

/// Blender 5.3 refuses these names; a node without sockets would only show up in the render.
#[test]
fn nodes_new_refuses_types_the_tree_does_not_register() {
    let mut bench = Bench::new();
    let out = bench.result(
        r#"const m = D.materials.new('M'); m.use_nodes = true;
        const c = D.node_groups.new('C', 'CompositorNodeTree'), x = D.node_groups.new('T', 'TextureNodeTree');
        const before = m.node_tree.nodes.length;
        const refused = [[m.node_tree, 'ShaderNodeTexPointDensity'], [m.node_tree, 'ShaderNodeNope'],
            [m.node_tree, 'GeometryNodeSetPosition'], [c, 'CompositorNodeComposite'], [x, 'TextureNodeNope']]
            .map(([tree, id]) => { try { tree.nodes.new(id); return 'made'; } catch (e) { return String(e).includes('not registered'); } });
        return [refused, m.node_tree.nodes.length - before, m.node_tree.nodes.new('NodeReroute').bl_idname,
            c.nodes.new('NodeGroupOutput').bl_idname, x.nodes.new('TextureNodeOutput').bl_idname];"#,
    );
    assert_eq!(out, json!([[true, true, true, true, true], 0, "NodeReroute", "NodeGroupOutput", "TextureNodeOutput"]));
}

#[test]
fn shader_nodes_extra_props_color_ramp_curves_group_and_material_slot_link() {
    let mut bench = Bench::new();
    let res = bench.result(r#"
        const mat = D.materials.new('Audit17Mat');
        mat.use_nodes = true;
        const nt = mat.node_tree;

        // 1. All 30+ standard ShaderNode* types get real sockets (non-zero socket count)
        const types = [
            'ShaderNodeRGBCurve', 'ShaderNodeVectorCurve', 'ShaderNodeFloatCurve',
            'ShaderNodeClamp', 'ShaderNodeVectorRotate', 'ShaderNodeVectorTransform',
            'ShaderNodeBlackbody', 'ShaderNodeWavelength', 'ShaderNodeRGBToBW',
            'ShaderNodeShaderToRGB', 'ShaderNodeWireframe', 'ShaderNodeBevel',
            'ShaderNodeLightFalloff', 'ShaderNodeHairInfo', 'ShaderNodeParticleInfo',
            'ShaderNodeVolumeInfo', 'ShaderNodePointInfo', 'ShaderNodeSubsurfaceScattering',
            'ShaderNodeHoldout', 'ShaderNodeBsdfMetallic', 'ShaderNodeBsdfSheen',
            'ShaderNodeBsdfToon', 'ShaderNodeBsdfHair', 'ShaderNodeBsdfHairPrincipled',
            'ShaderNodeBsdfRayPortal', 'ShaderNodeTexBrick', 'ShaderNodeTexMagic',
            'ShaderNodeTexWhiteNoise', 'ShaderNodeTexGabor', 'ShaderNodeTexIES',
            'ShaderNodeMix', 'ShaderNodeTexVoronoi',
            'ShaderNodeTexWave', 'ShaderNodeTexGradient', 'ShaderNodeTexSky',
            'ShaderNodeValToRGB', 'ShaderNodeMath', 'ShaderNodeVectorMath',
            'ShaderNodeNormalMap', 'ShaderNodeBump', 'ShaderNodeMapping',
            'ShaderNodeDisplacement', 'ShaderNodeSeparateColor', 'ShaderNodeCombineColor',
            'ShaderNodeAmbientOcclusion', 'ShaderNodeOutputMaterial'
        ];
        const created = {};
        for (const t of types) {
            const n = nt.nodes.new(t);
            const total = n.inputs.length + n.outputs.length;
            if (total === 0) throw new Error('0-socket stub for ' + t);
            created[t] = n;
        }

        // 2. ShaderNodeMath / VectorMath / Mix / NormalMap / procedural texture enums
        created.ShaderNodeMath.operation = 'MULTIPLY';
        created.ShaderNodeMath.use_clamp = true;
        created.ShaderNodeVectorMath.operation = 'DOT_PRODUCT';
        created.ShaderNodeMix.data_type = 'RGBA';
        created.ShaderNodeMix.blend_type = 'MULTIPLY';
        created.ShaderNodeMix.clamp_factor = false;
        created.ShaderNodeMix.clamp_result = true;
        created.ShaderNodeNormalMap.space = 'OBJECT';
        created.ShaderNodeNormalMap.uv_map = 'UVMap';
        created.ShaderNodeBump.invert = true;
        created.ShaderNodeMapping.vector_type = 'TEXTURE';
        created.ShaderNodeDisplacement.space = 'WORLD';
        created.ShaderNodeSeparateColor.mode = 'HSV';
        created.ShaderNodeCombineColor.mode = 'HSL';
        created.ShaderNodeTexVoronoi.feature = 'DISTANCE_TO_EDGE';
        created.ShaderNodeTexVoronoi.distance = 'MANHATTAN';
        created.ShaderNodeTexWave.wave_type = 'RINGS';
        created.ShaderNodeTexWave.wave_profile = 'SAW';
        created.ShaderNodeTexGradient.gradient_type = 'SPHERICAL';
        created.ShaderNodeTexSky.sky_type = 'HOSEK_WILKIE';
        created.ShaderNodeTexBrick.offset_frequency = 3;
        created.ShaderNodeTexMagic.turbulence_depth = 5;
        created.ShaderNodeTexWhiteNoise.noise_dimensions = '4D';
        created.ShaderNodeTexGabor.gabor_type = '3D';
        created.ShaderNodeTexIES.mode = 'EXTERNAL';
        created.ShaderNodeAmbientOcclusion.samples = 32;
        created.ShaderNodeAmbientOcclusion.inside = true;
        created.ShaderNodeAmbientOcclusion.only_local = true;
        created.ShaderNodeBevel.samples = 8;
        created.ShaderNodeOutputMaterial.target = 'CYCLES';
        created.ShaderNodeOutputMaterial.is_active_output = false;

        // 3. ColorRamp
        const cr = created.ShaderNodeValToRGB.color_ramp;
        cr.interpolation = 'CONSTANT';
        cr.color_mode = 'HSV';
        const mid = cr.elements.new(0.5);
        mid.color = [1.0, 0.0, 0.0, 1.0];
        const crEval = cr.evaluate(0.6);

        // 4. CurveMapping
        const cm = created.ShaderNodeFloatCurve.mapping;
        cm.extend = 'HORIZONTAL';
        cm.curves[0].points.new(0.5, 0.8);
        cm.update();

        // 5. ShaderNodeGroup.node_tree socket sync
        const ng = D.node_groups.new('MyShaderGroup', 'ShaderNodeTree');
        ng.interface.new_socket({name: 'InColor', in_out: 'INPUT', socket_type: 'NodeSocketColor'});
        ng.interface.new_socket({name: 'OutShader', in_out: 'OUTPUT', socket_type: 'NodeSocketShader'});
        const grp = nt.nodes.new('ShaderNodeGroup');
        grp.node_tree = ng;

        // 6. Material blend/culling props & writable MaterialSlot.link
        mat.surface_render_method = 'BLENDED';
        mat.blend_method = 'HASHED';
        mat.alpha_threshold = 0.25;
        mat.use_backface_culling = true;
        mat.specular_intensity = 0.75;
        mat.pass_index = 12;
        mat.refraction_depth = 0.4;

        const mat2 = D.materials.new('ObjLinkedMat');
        const cube = D.objects.get('Cube');
        cube.data.materials.append(mat);
        const linkBefore = cube.material_slots[0].link;
        cube.material_slots[0].link = 'OBJECT';
        cube.material_slots[0].material = mat2;

        return {
            math_op: created.ShaderNodeMath.operation,
            math_clamp: created.ShaderNodeMath.use_clamp,
            vmath_op: created.ShaderNodeVectorMath.operation,
            mix_dt: created.ShaderNodeMix.data_type,
            mix_bt: created.ShaderNodeMix.blend_type,
            mix_cf: created.ShaderNodeMix.clamp_factor,
            mix_cr: created.ShaderNodeMix.clamp_result,
            nm_space: created.ShaderNodeNormalMap.space,
            nm_uv: created.ShaderNodeNormalMap.uv_map,
            bump_inv: created.ShaderNodeBump.invert,
            map_vt: created.ShaderNodeMapping.vector_type,
            disp_sp: created.ShaderNodeDisplacement.space,
            sep_mode: created.ShaderNodeSeparateColor.mode,
            comb_mode: created.ShaderNodeCombineColor.mode,
            vor_feat: created.ShaderNodeTexVoronoi.feature,
            wave_type: created.ShaderNodeTexWave.wave_type,
            grad_type: created.ShaderNodeTexGradient.gradient_type,
            sky_type: created.ShaderNodeTexSky.sky_type,
            brick_freq: created.ShaderNodeTexBrick.offset_frequency,
            magic_depth: created.ShaderNodeTexMagic.turbulence_depth,
            wn_dim: created.ShaderNodeTexWhiteNoise.noise_dimensions,
            gabor_type: created.ShaderNodeTexGabor.gabor_type,
            ies_mode: created.ShaderNodeTexIES.mode,
            ao_samples: created.ShaderNodeAmbientOcclusion.samples,
            ao_inside: created.ShaderNodeAmbientOcclusion.inside,
            bevel_samples: created.ShaderNodeBevel.samples,
            out_target: created.ShaderNodeOutputMaterial.target,
            out_active: created.ShaderNodeOutputMaterial.is_active_output,
            cr_len: cr.elements.length,
            cr_interp: cr.interpolation,
            cr_mode: cr.color_mode,
            cr_r: crEval[0],
            cm_extend: cm.extend,
            cm_pts: cm.curves[0].points.length,
            grp_in: grp.inputs.length,
            grp_out: grp.outputs.length,
            grp_tree: grp.node_tree.name,
            mat_srm: mat.surface_render_method,
            mat_bm: mat.blend_method,
            mat_bfc: mat.use_backface_culling,
            mat_pass: mat.pass_index,
            slot_link_before: linkBefore,
            slot_link_after: cube.material_slots[0].link,
            slot_mat_after: cube.material_slots[0].material.name,
            mesh_mat_still: cube.data.materials[0].name,
        };
    "#);
    assert_eq!(res["math_op"], "MULTIPLY");
    assert_eq!(res["math_clamp"], true);
    assert_eq!(res["vmath_op"], "DOT_PRODUCT");
    assert_eq!(res["mix_dt"], "RGBA");
    assert_eq!(res["mix_bt"], "MULTIPLY");
    assert_eq!(res["mix_cf"], false);
    assert_eq!(res["mix_cr"], true);
    assert_eq!(res["nm_space"], "OBJECT");
    assert_eq!(res["nm_uv"], "UVMap");
    assert_eq!(res["bump_inv"], true);
    assert_eq!(res["map_vt"], "TEXTURE");
    assert_eq!(res["disp_sp"], "WORLD");
    assert_eq!(res["sep_mode"], "HSV");
    assert_eq!(res["comb_mode"], "HSL");
    assert_eq!(res["vor_feat"], "DISTANCE_TO_EDGE");
    assert_eq!(res["wave_type"], "RINGS");
    assert_eq!(res["grad_type"], "SPHERICAL");
    assert_eq!(res["sky_type"], "HOSEK_WILKIE");
    assert_eq!(res["brick_freq"], 3);
    assert_eq!(res["magic_depth"], 5);
    assert_eq!(res["wn_dim"], "4D");
    assert_eq!(res["gabor_type"], "3D");
    assert_eq!(res["ies_mode"], "EXTERNAL");
    assert_eq!(res["ao_samples"], 32);
    assert_eq!(res["ao_inside"], true);
    assert_eq!(res["bevel_samples"], 8);
    assert_eq!(res["out_target"], "CYCLES");
    assert_eq!(res["out_active"], false);
    assert_eq!(res["cr_len"], 3);
    assert_eq!(res["cr_interp"], "CONSTANT");
    assert_eq!(res["cr_mode"], "HSV");
    assert!((res["cr_r"].as_f64().unwrap() - 1.0).abs() < 1e-4);
    assert_eq!(res["cm_extend"], "HORIZONTAL");
    assert_eq!(res["cm_pts"], 3);
    assert_eq!(res["grp_in"], 1);
    assert_eq!(res["grp_out"], 1);
    assert_eq!(res["grp_tree"], "MyShaderGroup");
    assert_eq!(res["mat_srm"], "DITHERED"); // blend_method = HASHED switches it, as in Blender
    assert_eq!(res["mat_bm"], "HASHED");
    assert_eq!(res["mat_bfc"], true);
    assert_eq!(res["mat_pass"], 12);
    assert_eq!(res["slot_link_before"], "DATA");
    assert_eq!(res["slot_link_after"], "OBJECT");
    assert_eq!(res["slot_mat_after"], "ObjLinkedMat");
    assert_eq!(res["mesh_mat_still"], "Audit17Mat");
}

#[test]
fn shape_writes_read_the_same_before_and_after_evaluation() {
    let mut bench = Bench::new();
    bench.engine.flush_deferred_eval().unwrap();
    // Far parts, a shared prototype and a replaced part, none of them evaluated.
    bench.result("ba.shape.polygon(6,.5,.5).at([2000,0,0]).put('Far'); return 1;");
    bench.result("ba.shape.inst('Far',[[1,2,3],{at:[0,4,0],rot:30,scale:2}]); return 1;");
    bench.result("ba.shape.box(1,2,3).put('Box'); ba.shape.box(1,1,1).at([9,0,0]).set('Box'); return 1;");
    assert!(bench.engine.has_deferred_eval());
    let read = "return ['Far','Inst_0','Inst_1','Box'].map(name => {
        const b = ba.shape.doc.bounds(name);
        return [b.min, b.max];
    });";
    let unevaluated = bench.result(read);
    assert!(bench.engine.has_deferred_eval());
    bench.engine.flush_deferred_eval().unwrap();
    assert_eq!(bench.result(read), unevaluated);
    assert_eq!(unevaluated[3], json!([[8.5, -0.5, -0.5], [9.5, 0.5, 0.5]]));

    let modified = |bench: &Bench| bench.engine.document().objects_with_modifiers().count();
    assert_eq!(modified(&bench), 0);
    bench.result("D.objects.get('Box').modifiers.new('B','BEVEL'); return 1;");
    assert_eq!(modified(&bench), 1);
    bench.result("const o = D.objects.get('Box'); o.modifiers.remove(o.modifiers.get('B')); return 1;");
    assert_eq!(modified(&bench), 0);
    bench.result("D.objects.get('Far').modifiers.new('B','BEVEL'); D.objects.remove(D.objects.get('Far'),{do_unlink:true}); return 1;");
    assert_eq!(modified(&bench), 0);
}

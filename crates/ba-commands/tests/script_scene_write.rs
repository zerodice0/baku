//! Which calls a script run keeps its pre-run state for: every command a program can call, and
//! every script function, checked against what it does. A call whose spec says it changes the
//! scene (scene_write, for its parameters) is rolled back when the program then fails, and the
//! scene is as it was; a call that says it does not keeps no copy (a run of only it reports no
//! `changed`), and after a no-op write that makes the run digest the scene, `changed` shows
//! nothing it did. camera.fit with and without apply is the case the two sides meet on.
//! GPU cases verify refusal by default and exercise successful writes with BAKU_TEST_GPU.

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::{BaConfig, CommandError};
use ba_spec::SpecRegistry;
use crate::support::{NativeEngine, shared_engine};
use serde_json::{Value, json};
use std::collections::BTreeSet;

struct Session<'a> {
    eng: &'a mut NativeEngine,
    root: &'a std::path::Path,
    handlers: HandlerRegistry,
    specs: SpecRegistry,
    state: SessionState,
    cfg: BaConfig,
}

impl<'a> Session<'a> {
    fn new(eng: &'a mut NativeEngine, name: &str, root: &'a std::path::Path) -> Self {
        Self {
            eng,
            root,
            handlers: HandlerRegistry::new(),
            specs: SpecRegistry::load_all(),
            state: SessionState::new(name),
            cfg: BaConfig {
                gpu_slot_prefix: Some(root.join("test-gpu-slot")),
                gpu_min_free_mib: 0,
                ..Default::default()
            },
        }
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

    fn run(&mut self, code: &str) -> Result<Value, CommandError> {
        self.call("script.run", json!({"code": code,"root":self.root}))
    }
}

/// A small scene with something for every command: a cube with a material, a mesh with a vertex
/// group, a cloth plane, a camera and a light; Cycles on the CPU at a few pixels.
const SCENE: &str = r#"const s = C.scene;
s.render.engine = "CYCLES"; s.cycles.samples = 1; s.cycles.device = "CPU";
s.render.resolution_x = 32; s.render.resolution_y = 24; s.render.resolution_percentage = 100;
s.frame_start = 1; s.frame_end = 2;
const mesh = (name, verts, faces, loc) => {
  const me = D.meshes.new(name); me.from_pydata(verts, [], faces);
  const ob = D.objects.new(name, me); s.collection.objects.link(ob); ob.location = loc; return ob;
};
const cube = mesh("Cube", [[-1, -1, -1], [1, -1, -1], [1, 1, -1], [-1, 1, -1], [-1, -1, 1], [1, -1, 1], [1, 1, 1], [-1, 1, 1]],
  [[0, 3, 2, 1], [4, 5, 6, 7], [0, 1, 5, 4], [1, 2, 6, 5], [2, 3, 7, 6], [3, 0, 4, 7]], [0, 0, 0]);
const uv = cube.data.uv_layers.new({name:"UVMap"});
uv.data.foreach_set("uv", new Float32Array(Array.from({length: 6}, () => [0,0, 1,0, 1,1, 0,1]).flat()));
cube.data.materials.append(D.materials.new("Paint"));
D.images.new("Bake", 4, 4).use_fake_user = true;
const skin = mesh("Skin", [[0, 0, 0], [1, 0, 0], [0, 1, 0]], [[0, 1, 2]], [3, 0, 0]);
skin.vertex_groups.new({name: "spine"}).add([0, 1, 2], 1, "REPLACE");
const arm = D.armatures.new("Rig");
const rig = D.objects.new("Rig", arm);
s.collection.objects.link(rig);
C.view_layer.objects.active = rig;
rig.select_set(true);
bpy.ops.object.mode_set({mode:"EDIT"}, {object:rig});
const pelvis = arm.edit_bones.new("pelvis");
pelvis.head = [0, 0, 0]; pelvis.tail = [0, 0, 1];
const hip = arm.edit_bones.new("l_hip");
hip.head = [0, 0, 1]; hip.tail = [0, 0, 2]; hip.parent = pelvis;
bpy.ops.object.mode_set({mode:"OBJECT"}, {object:rig});
 const cloth = mesh("Cloth", [[-1, -1, 0], [1, -1, 0], [1, 1, 0], [-1, 1, 0]], [[0, 1, 2, 3]], [0, 0, 3]);
 cloth.modifiers.new("Cloth", "CLOTH");
 const soft = mesh("Soft", [[0,0,0],[1,0,0],[0,1,0],[0,0,1]], [[0,2,1],[0,1,3],[1,2,3],[2,0,3]], [6,0,3]);
 soft.modifiers.new("Soft", "SOFT_BODY");
 const rigid = D.objects.new("Rigid", cube.data.copy()); s.collection.objects.link(rigid);
 rigid.location = [-6, 0, 3];
 rig.select_set(false);
 rigid.select_set(true);
 C.view_layer.objects.active = rigid;
 bpy.ops.rigidbody.object_add({type:"ACTIVE"});
const cam = D.objects.new("Camera", D.cameras.new("Camera")); s.collection.objects.link(cam);
cam.location = [7, -7, 5]; cam.rotation_euler = [1.1, 0, 0.785]; s.camera = cam;
const sun = D.objects.new("Sun", D.lights.new("Sun", "SUN")); s.collection.objects.link(sun);
C.view_layer.update();
return 0;"#;

/// What the scene holds, to compare before and after a rolled-back run.
const FINGERPRINT: &str = r#"const r = (v) => v.toArray().map((x) => Math.round(x * 1e5) / 1e5);
const objects = [];
for (const o of D.objects) {
  objects.push([o.name, o.type, r(o.matrix_world), o.data ? o.data.name : null,
    o.type === "MESH" ? o.data.vertices.length : 0, o.type === "CAMERA" ? o.data.lens : 0,
    [...o.modifiers].map((m) => m.name), [...o.vertex_groups].map((g) => g.name)]);
}
const names = (c) => [...c].map((d) => d.name).sort();
return {file: D.filepath, frame: C.scene.frame_current, camera: C.scene.camera ? C.scene.camera.name : null,
  objects: objects.sort(), meshes: names(D.meshes), materials: names(D.materials), cameras: names(D.cameras),
  collections: names(D.collections), actions: names(D.actions), images: names(D.images),
  timeline: await ba.anim.keys.list({})};"#;

const BVH: &str = r#"HIERARCHY
ROOT Hips
{
    OFFSET 0 0 0
    CHANNELS 6 Xposition Yposition Zposition Zrotation Xrotation Yrotation
    End Site
    {
        OFFSET 0 1 0
    }
}
MOTION
Frames: 2
Frame Time: 0.033333333
0 0 0 0 0 0
0 1 0 0 0 0"#;

/// Whether every count in a run's `changed` is zero: nothing added, changed or removed.
fn nothing_changed(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.values().all(nothing_changed),
        _ => true,
    }
}

#[test]
fn a_script_run_keeps_its_pre_run_state_exactly_for_the_calls_that_change_the_scene() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().to_path_buf();
    let runtime = dir.join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    let gpu = std::env::var_os("BAKU_TEST_GPU").is_some();
    ba_protocol::platform::with_runtime_dir(&runtime, || shared_engine(|eng| {
        let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
        // Use a regular session ID so the fixture has a journal for macro.record.
        let mut s = Session::new(eng, &format!("scene-write-test-{}", std::process::id()), &dir);
        // A library to read and load from, and the scene file session.open reopens.
        s.ok("session.reset", json!({}));
        s.ok("script.run", json!({"code": SCENE}));
        s.ok("anim.keys.set", json!({"actor":"Rig", "frame":1, "author":"agent"}));
        s.ok("session.save", json!({"path":path("baseline.blend")}));
        s.ok(
            "script.run",
            json!({"code": "const o = D.objects.new('LibObj', D.meshes.new('LibMesh')); C.scene.collection.objects.link(o); o.asset_mark(); return 0;"}),
        );
        s.ok("session.save", json!({"path": path("library.blend")}));
        s.ok("render.frame", json!({"preset":"workbench", "path":path("lasso.png")}));
        s.ok("mocap.import_bvh", json!({"bvh_text":BVH, "out_path":path("input.bmot")}));
        // Two packed SMPL-24 frames, with translation and zero axis-angle rotations.
        std::fs::write(path("input.smpl"), [0u8; 2 * (3 + 24 * 3) * 4]).unwrap();
        let snow = dir.join("snow");
        std::fs::create_dir(&snow).unwrap();
        ba_snow_gpu::cache::write_frame(
            &snow,
            &ba_snow_gpu::SnowFrame {
                frame: 1,
                mesh: ba_snow_gpu::SnowMesh {
                    positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
                    normals: vec![[0., 0., 1.]; 3],
                    indices: vec![0, 1, 2],
                    surface: vec![[0.1, 0., 0., 1.]; 3],
                    velocities: vec![[0.; 3]; 3],
                    stain: Vec::new(),
                    glaze: Vec::new(),
                    melt_columns: None,
                },
                ..Default::default()
            },
        )
        .unwrap();
        let config_log_level = s.ok("config.get", json!({}))["config"]["log_level"].clone();
        let probe = s.ok("macro.save", json!({"project":dir, "name":"probe", "code":"return 0;"}))["path"].clone();
        let cube = |extra: Value| {
            let mut p = json!({"objects": ["Cube"]});
            p.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            p
        };
        // Every command a program can call (all but script.run and job.*), with parameters
        // that work on SCENE, and every script function, as the program calls it.
        let mut cases: Vec<(&str, Value, String)> = Vec::new();
        let mut command = |name: &'static str, params: Value| {
            let (category, short) = name.split_once('.').unwrap();
            let js = format!("await ba.{category}.{short}({params});");
            cases.push((name, params, js));
        };
        command("anim.clip.set_length", json!({"length":9}));
        command("anim.clip.set_loop", json!({"loop":false}));
        command("anim.fullbody_ik", json!({"joints":[{"id":"root", "local_pos":[0,0,0], "local_rot":[0,0,0,1]}]}));
        command("anim.keys.delete", json!({"actor":"Rig", "frame":1}));
        command("anim.keys.list", json!({}));
        command("anim.keys.set", json!({"actor":"Rig", "frame":2, "author":"agent"}));
        command("anim.track.add", json!({"actor":"Cube", "length":9}));
        command("asset.catalog", json!({"path": path("library.blend")}));
        command(
            "asset.export",
            json!({"path": path("cube.glb"), "format": "GLB", "objects": ["Cube"]}),
        );
        command(
            "asset.export",
            json!({"path": path("cube.fbx"), "format": "FBX", "objects": ["Cube"]}),
        );
        s.ok(
            "asset.export",
            json!({"path":path("base.glb"),"objects":["Cube"]}),
        );
        command("asset.import", json!({"path":path("base.glb")}));
        command("asset.library", json!({"path": path("library.blend")}));
        command(
            "asset.load",
            json!({"path": path("library.blend"), "datablocks": {"objects": ["LibObj"]}}),
        );
        for pack in [false, true] {
            command(
                "bake.maps",
                json!({"low":"Cube","resolution":16,"maps":["ao"],"directory":"maps","pack":pack}),
            );
        }
        command("bake.clear", json!({"kind": "CLOTH", "objects": ["Cloth"]}));
        for sink in [json!({"path":path("cycles.png")}), json!({"image_name":"CyclesBake"})] {
            let mut params = json!({"object":"Cube", "type":"NORMAL", "resolution":8, "samples":1, "margin":0, "device":"CPU"});
            params.as_object_mut().unwrap().extend(sink.as_object().unwrap().clone());
            command("bake.cycles", params);
        }
        command("bake.snow", json!({"cache_dir":snow, "output_dir":path("snow-maps"), "frame":1,
                                    "maps":["height"], "format":"png8", "resolution":8, "margin_px":0}));
        command("snow.solve", json!({"action":"load_sequence_frame", "output_dir":snow,
                                     "frame":1, "object":"SnowMesh"}));
        command(
            "bake.physics",
            json!({"kind":"CLOTH", "objects":["Cloth"], "frame_start":1, "frame_end":2, "solver":"BLENDER"}),
        );
        command("cloth.presets", json!({}));
        // The default can bake natively with the GPU off; a GPU preset cannot.
        command("cloth.solve", json!({"objects":["Cloth"],"frames":2,"preset":"wool_coat"}));
        command("softbody.presets", json!({}));
        command(
            "softbody.solve",
            json!({"objects":["Soft"],"frames":2,"solver":"GPU"}),
        );
        command("rigid.presets", json!({}));
        command(
            "rigid.solve",
            json!({"objects":["Rigid"], "frame_start":1, "frame_end":2, "to_keyframes":false, "solver":"BULLET"}),
        );
        command("camera.fit", cube(json!({})));
        command("camera.fit", cube(json!({"apply": true})));
        command("camera.project", cube(json!({})));
        command("config.get", json!({}));
        command(
            "mesh.remesh",
            json!({"object":"Cube","voxel_size_mm":200.0}),
        );
        command(
            "mesh.boolean",
            json!({"a":"Cube","b":"Cube","op":"union","voxel_size_mm":200.0}),
        );
        command(
            "mesh.decimate",
            json!({"object":"Cube","ratio":0.5,"preserve_sharp":false}),
        );
        command(
            "mesh.from_buffers",
            json!({"name":"Ingested","positions":[0,0,0,1,0,0,0,1,0]}),
        );
        command(
            "mesh.compare",
            json!({"a":"Cube","b":"Cube","resolution":32}),
        );
        command("mesh.inspect", json!({"object":"Cube"}));
        command(
            "mesh.evaluate",
            json!({"objects":["Cube"],"solver":"BLENDER"}),
        );
        command(
            "mesh.evaluate",
            json!({"objects":["Cube"],"solver":"BLENDER","apply":true}),
        );
        command(
            "config.set",
            json!({"log_level": config_log_level, "persist": false}),
        );
        command(
            "image.save",
            json!({"image": "Bake", "path": path("bake.png")}),
        );
        command(
            "mesh.bmesh_ops",
            json!({"object": "Cube", "ops": [{"op": "subdivide", "cuts": 1}]}),
        );
        command(
            "mesh.sculpt_strokes",
            json!({"object":"Cube","strokes":[{"op":"inflate","at":[1,1,1],"radius":2,"strength":0.1}]}),
        );
        command(
            "render.contact_sheet",
            json!({"frames": [1], "path": path("sheet.png"), "device": "CPU"}),
        );
        command(
            "render.frame",
            json!({"path": path("frame.png"), "device": "CPU"}),
        );
        command(
            "render.sequence",
            json!({"frame_start": 1, "frame_end": 1, "out_dir": path("seq"), "device": "CPU"}),
        );
        command("scene.inspect", json!({}));
        command("scene.object_inspect", json!({"name": "Cube"}));
        command("scene.overlaps", json!({}));
        // Like scene.overlaps, check the current pose here: seeking also advances
        // this fixture’s unbaked cloth cache. Tear P-LINT-1 covers frame restoration.
        command("scene.lint", json!({}));
        command("spatial.clearance", json!({"a":"Cube","b":"Skin"}));
        command("spatial.section", json!({"object":"Cube"}));
        command("scene.validate", json!({}));
        command("schema.describe", json!({"id": "ShaderNodeBsdfPrincipled"}));
        command("schema.search", json!({"query": "Principled"}));
        command("session.info", json!({}));
        command("session.open", json!({"path": path("library.blend")}));
        command("session.ping", json!({}));
        command("session.reset", json!({}));
        command("session.save", json!({"path": path("saved.blend")}));
        command("session.shutdown", json!({}));
        command("snapshot.diff", json!({"name": "base"}));
        command("snapshot.restore", json!({"name": "base"}));
        command("snapshot.save", json!({"name": "probe"}));
        // The texture commands write files under the script root, not scene data.
        image::RgbImage::from_pixel(16, 16, image::Rgb([80, 120, 160]))
            .save(path("panel.png"))
            .unwrap();
        std::fs::write(
            path("panel.json"),
            json!({
                "positions":[[-1,-1,0],[1,-1,0],[1,1,0],[-1,1,0]],
                "uvs":[[0,0],[1,0],[1,1],[0,1]],"triangles":[[0,1,2],[0,2,3]]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            path("views.json"),
            json!([{
                "image":"panel.png","eye":[0,0,4],"target":[0,0,0],"up":[0,1,0],"ortho_width":2
            }])
            .to_string(),
        )
        .unwrap();
        command("image.stats", json!({"path":"panel.png"}));
        command("image.diff", json!({"a":"panel.png","b":"panel.png"}));
        command("image.resize", json!({"path":path("panel.png"), "out":path("resized.png"), "width":8, "height":8}));
        command("macro.list", json!({"project":dir}));
        command("macro.record", json!({"project":dir, "name":"recorded", "last":1}));
        command("macro.run", json!({"project":dir, "macro":probe, "inputs":[path("library.blend")], "dry_run":true}));
        command("macro.save", json!({"project":dir, "name":"saved", "code":"return 0;"}));
        command("macro.show", json!({"project":dir, "name":probe}));
        command("mocap.apply_bmot", json!({"path":path("input.bmot"), "actor":"Rig"}));
        command("mocap.export_bmot", json!({"path":path("export.bmot"), "actor":"Rig"}));
        command("mocap.info", json!({"path":path("input.bmot")}));
        for apply in [false, true] {
            command("mocap.import_bvh", json!({"bvh_text":BVH, "out_path":path("bvh.bmot"), "apply":apply, "actor":"Rig"}));
            command("mocap.import_smpl", json!({"smpl_path":path("input.smpl"), "out_path":path("smpl.bmot"), "apply":apply, "actor":"Rig"}));
        }
        command("rig.check_poke_through", json!({"body":"Cube", "garment":"Skin"}));
        command("rig.reduce_game_rig", json!({"object":"Skin"}));
        command("rig.transfer_weights", json!({"source":"Skin", "target":"Cube"}));
        command("spatial.lasso", json!({"image":path("lasso.png"), "rect":[0.4,0.4,0.6,0.6]}));
        command("export.glb", json!({"objects":["Cube"],"path":"qa.glb"}));
        command(
            "texture.delight",
            json!({"image":"panel.png","out":"delight"}),
        );
        command(
            "texture.extract",
            json!({"image":"panel.png","box":[0,0,15,15],"size":16,"out":"extract"}),
        );
        command(
            "texture.project",
            json!({"mesh":"panel.json","views":"views.json","size":512,"out":"project"}),
        );
        let remove_macro = json!({"project":dir, "name":"remove-probe"});
        let save_macro = json!({"project":dir, "name":"remove-probe", "code":"return 0;"});
        cases.push(("macro.rm", remove_macro.clone(),
            format!("await ba.macro.save({save_macro}); await ba.macro.rm({remove_macro});")));
        cases.push((
            "bulk.mesh_upload",
            Value::Null,
            "bulk.mesh_upload({object: 'Tri', positions: new Float32Array([0, 0, 0, 1, 0, 0, 0, 1, 0]), face_sizes: new Int32Array([3]), face_vertices: new Int32Array([0, 1, 2])});".into(),
        ));
        cases.push((
            "bulk.mesh_read",
            Value::Null,
            "bulk.mesh_read({object: 'Skin'});".into(),
        ));
        cases.push((
            "bulk.mesh_distance",
            Value::Null,
            "bulk.mesh_distance({object: 'Cube', positions: new Float32Array([0, 0, 0])});".into(),
        ));
        cases.push((
            "bulk.vertex_groups",
            Value::Null,
            "bulk.vertex_groups({object: 'Skin', groups: [{name: 'spine', weights: new Float32Array(3)}]});".into(),
        ));
        cases.push((
            "bulk.vertex_group_weights",
            Value::Null,
            "bulk.vertex_group_weights({object: 'Skin', groups: ['spine']});".into(),
        ));

        // The cases cover every callable command and script function.
        let callable: BTreeSet<String> = s
            .specs
            .names()
            .into_iter()
            .filter(|n| {
                n != "script.run" && n != "program.run" && !n.starts_with("job.")
            })
            .chain(
                ba_spec::specs::script_functions()
                    .into_iter()
                    .map(|f| f.name),
            )
            .collect();
        let covered: BTreeSet<String> = cases.iter().map(|c| c.0.to_string()).collect();
        assert_eq!(covered, callable, "a case for every callable command");

        let fresh = |s: &mut Session| {
            s.ok("session.open", json!({"path":path("baseline.blend")}));
            s.ok("snapshot.save", json!({"name": "base"}));
            s.state.shutdown_requested = false;
            s.ok("script.run", json!({"code": FINGERPRINT}))["result"].take()
        };
        s.eng.set_gpu_enabled(gpu);
        let mut failures = Vec::new();
        for (name, params, js) in &cases {
            let spec = s
                .specs
                .get(name)
                .or_else(|| s.specs.script_function(name))
                .unwrap();
            let writes = spec.writes_scene(params);
            if matches!(*name, "cloth.solve" | "softbody.solve") {
                let before = fresh(&mut s);
                let gpu = std::mem::replace(&mut s.cfg.gpu, ba_protocol::GpuMode::Off);
                let error = s.run(js).unwrap_err();
                s.cfg.gpu = gpu;
                assert!(
                    writes && error.message.contains("GPU disabled"),
                    "{error:?}"
                );
                assert_eq!(error.details.unwrap()["rolled_back"], true);
                assert_eq!(
                    s.ok("script.run", json!({"code":FINGERPRINT}))["result"],
                    before
                );
                continue;
            }
            if *name == "bake.maps" && !gpu {
                assert_eq!(writes, params["pack"].as_bool().unwrap());
                let before = fresh(&mut s);
                let error = s.run(js).unwrap_err();
                assert_eq!(error.code, ba_protocol::ErrorCode::InvalidState, "{error:?}");
                assert!(error.message.contains("bake.maps needs a GPU"), "{error:?}");
                assert_eq!(error.details.unwrap()["rolled_back"] == true, writes);
                assert_eq!(s.ok("script.run", json!({"code": FINGERPRINT}))["result"], before);
                continue;
            }
            if matches!(*name, "mesh.remesh" | "mesh.boolean") && !gpu
            {
                assert!(writes);
                continue;
            }
            let label = format!("{name} {params}");
            // Alone in a run: a copy is kept (and `changed` reported) exactly when it writes.
            fresh(&mut s);
            match s.run(&format!("{js} return 0;")) {
                Ok(out) => {
                    if out.get("changed").is_some() != writes {
                        failures.push(format!(
                            "{label}: scene_write says {writes}, the run kept a copy: {}",
                            out.get("changed").is_some()
                        ));
                    }
                }
                Err(e) => failures.push(format!("{label}: failed alone: {e:?}")),
            }
            if writes {
                // Then the program fails: the run is rolled back to the scene before it.
                let before = fresh(&mut s);
                match s.run(&format!("{js} throw new Error('probe');")) {
                    Ok(_) => failures.push(format!("{label}: the throwing run succeeded")),
                    Err(e) => {
                        let details = e.details.clone().unwrap_or_default();
                        let after =
                            s.ok("script.run", json!({"code": FINGERPRINT}))["result"].take();
                        if details["rolled_back"] != json!(true) || after != before {
                            failures.push(format!(
                                "{label}: not rolled back ({}): {before} -> {after}",
                                details["rolled_back"]
                            ));
                        }
                    }
                }
            } else {
                // After a no-op write the run digests the scene: the call changed nothing in it.
                fresh(&mut s);
                match s.run(&format!(
                    "C.scene.frame_current = C.scene.frame_current; {js} return 0;"
                )) {
                    Ok(out) => {
                        if !nothing_changed(&out["changed"]) {
                            failures.push(format!(
                                "{label}: says it does not change the scene, but changed {}",
                                out["changed"]
                            ));
                        }
                    }
                    Err(e) => failures.push(format!("{label}: failed after a write: {e:?}")),
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }));
}

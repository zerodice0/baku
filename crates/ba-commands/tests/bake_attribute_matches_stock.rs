//! `object.bake` with `target: 'VERTEX_COLORS'` writes what stock Blender 5.3 writes to the active
//! colour attributes of the selected meshes: smooth points shared by corners with different UVs,
//! flat corners, n-gons, a deforming modifier, float and byte colours, a tangent-space normal map
//! and every kind of light. ba saves the .blend, bakes, and stock opens the file and bakes the
//! same, without the denoiser, which ba does not run on bakes. Passes without light are the same
//! but for rounding, and the others to within the noise. Cycles CPU; needs stock Blender
//! (BA_STOCK_BLENDER, default ~/opt/blender/blender) and ba-cycles-worker.

use crate::support::{self, shared_engine};
use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use serde_json::{Value, json};
use std::process::Command;

/// Three meshes with one material: its colour and its emission are the UVs, and a normal map
/// tilts its normals.
const SCENE: &str = r#"
const s = C.scene;
s.render.engine = 'CYCLES'; s.cycles.samples = 2048; s.cycles.use_adaptive_sampling = false; s.cycles.device = 'CPU';
const mat = D.materials.new('Bake'); mat.use_nodes = true;
const nt = mat.node_tree;
const bsdf = nt.nodes.find((n) => n.bl_idname === 'ShaderNodeBsdfPrincipled');
const uv = nt.nodes.new('ShaderNodeTexCoord');
const bump = nt.nodes.new('ShaderNodeNormalMap');
bump.inputs['Color'].default_value = [0.7, 0.4, 0.9, 1];
nt.links.new(uv.outputs['UV'], bsdf.inputs['Base Color']);
nt.links.new(uv.outputs['UV'], bsdf.inputs['Emission Color']);
nt.links.new(bump.outputs['Normal'], bsdf.inputs['Normal']);
bsdf.inputs['Emission Strength'].default_value = 2;
bsdf.inputs['Roughness'].default_value = 0.3;
const finish = (name, x, domain, type) => {
  const ob = C.active_object; ob.name = name; ob.location = [x, 0, 0]; ob.rotation_euler = [0.4, 0.2, 0.9];
  ob.data.materials.append(mat);
  ob.data.color_attributes.new({name: 'Lit', type, domain});
};
bpy.ops.mesh.primitive_uv_sphere_add({segments: 16, ring_count: 8});
bpy.ops.object.shade_smooth(); finish('Ball', -9, 'POINT', 'FLOAT_COLOR');
bpy.ops.mesh.primitive_cube_add(); finish('Box', 0, 'CORNER', 'FLOAT_COLOR');
C.active_object.modifiers.new('Twist', 'SIMPLE_DEFORM').angle = 0.6;
bpy.ops.mesh.primitive_cylinder_add({vertices: 7}); finish('Drum', 9, 'CORNER', 'BYTE_COLOR');
const light = D.objects.new('Sun', D.lights.new('Sun', 'SUN'));
light.data.energy = 3; light.data.angle = 0; light.rotation_euler = [0.5, 0.3, 0];
s.collection.objects.link(light);
for (const ob of s.objects) ob.select_set(ob.type === 'MESH');
return true;
"#;

const NAMES: [&str; 3] = ["Ball", "Box", "Drum"];

/// A name, and the operator's arguments.
fn bakes() -> Vec<(&'static str, Value)> {
    vec![
        ("emission", json!({"type": "EMIT"})),
        ("roughness", json!({"type": "ROUGHNESS"})),
        (
            "colour",
            json!({"type": "DIFFUSE", "pass_filter": ["COLOR"]}),
        ),
        (
            "normal",
            json!({"type": "NORMAL", "normal_space": "OBJECT"}),
        ),
        (
            "light",
            json!({"type": "DIFFUSE", "pass_filter": ["DIRECT", "COLOR"]}),
        ),
        (
            "swizzled normal",
            json!({"type": "NORMAL", "normal_space": "OBJECT", "normal_r": "NEG_Z", "normal_b": "POS_X"}),
        ),
        (
            "reflection",
            json!({"type": "GLOSSY", "pass_filter": ["DIRECT"]}),
        ),
        ("occlusion", json!({"type": "AO"})),
        ("everything", json!({"type": "COMBINED"})),
    ]
}

const STOCK_PY: &str = r#"
import bpy, json, sys
blend, names, bakes = sys.argv[sys.argv.index("--") + 1:]
bpy.ops.wm.open_mainfile(filepath=blend)
cycles = bpy.context.scene.cycles
cycles.samples = 2048
cycles.use_adaptive_sampling = cycles.use_denoising = False
for name in json.loads(names):
    # The default, which ba renders with but does not save.
    bpy.data.objects[name].shadow_terminator_geometry_offset = 0.1
result = {}
for name, args in json.loads(bakes):
    if "pass_filter" in args:
        args["pass_filter"] = set(args["pass_filter"])
    bpy.ops.object.bake(target="VERTEX_COLORS", **args)
    result[name] = [
        [v for c in bpy.data.objects[ob].data.color_attributes["Lit"].data for v in c.color]
        for ob in json.loads(names)
    ]
print("STOCK " + json.dumps(result))
"#;

#[test]
fn attribute_bakes_match_stock() {
    let Some(stock) = support::stock_blender() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let blend = dir.path().join("scene.blend");
    let at = blend.clone();
    let ours = shared_engine(move |engine| {
        let handlers = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        let mut state = SessionState::new("test-attribute-bake-stock");
        let mut config = BaConfig {
            gpu: ba_protocol::GpuMode::Off,
            cycles_device: "CPU".into(),
            ..BaConfig::default()
        };
        let mut call = |command: &str, params: Value| -> Value {
            handlers
                .dispatch(command, &params, engine, &mut state, &mut config, &specs)
                .unwrap_or_else(|error| panic!("{command}: {error:?}"))
        };
        call("session.reset", json!({}));
        call("script.run", json!({"code": SCENE}));
        call("session.save", json!({"path": at, "copy": true}));
        bakes()
            .into_iter()
            .map(|(name, mut args)| {
                args["target"] = json!("VERTEX_COLORS");
                let code = format!(
                    "await bpy.ops.object.bake({args}); return {}.map((name) => {{
                       const data = D.objects.get(name).data.color_attributes.get('Lit').data;
                       const out = new Float32Array(data.length * 4);
                       data.foreach_get('color', out); return Array.from(out); }});",
                    json!(NAMES)
                );
                let reply = call("script.run", json!({"code": code}));
                let values = match reply["result_file"].as_str() {
                    Some(file) => serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap(),
                    None => reply["result"].clone(),
                };
                (name, values)
            })
            .collect::<Vec<(&str, Value)>>()
    });

    let output = Command::new(stock)
        .env_remove("LD_LIBRARY_PATH")
        .args(["-b", "--factory-startup", "--python-exit-code", "1"])
        .args(["--python-expr", STOCK_PY, "--"])
        .arg(&blend)
        .args([json!(NAMES).to_string(), json!(bakes()).to_string()])
        .output()
        .expect("run stock Blender");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stock Blender failed: {text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let theirs: Value = text
        .lines()
        .find_map(|line| line.strip_prefix("STOCK "))
        .map(|line| serde_json::from_str(line).unwrap())
        .unwrap_or_else(|| panic!("no result from stock Blender: {text}"));

    let floats = |value: &Value| -> Vec<f64> {
        let values = value.as_array().expect("values").iter();
        values.map(|value| value.as_f64().unwrap()).collect()
    };
    for (bake, ours) in ours {
        for (index, object) in NAMES.iter().enumerate() {
            let (ours, theirs) = (floats(&ours[index]), floats(&theirs[bake][index]));
            assert_eq!(ours.len(), theirs.len(), "{bake} of {object}");
            let worst = ours
                .iter()
                .zip(&theirs)
                .map(|(ours, theirs)| (ours - theirs).abs())
                .fold(0., f64::max);
            let range = theirs.iter().copied().fold(0., f64::max);
            eprintln!("{bake} of {object}: worst difference {worst:.5}, largest value {range:.3}");
            assert!(range > 0.05, "{bake} of {object} is black");
            let lit = ["light", "reflection", "occlusion", "everything"].contains(&bake);
            let tolerance = if lit { 0.02 } else { 0.001 };
            assert!(worst < tolerance, "{bake} of {object} differs by {worst}");
        }
    }
}

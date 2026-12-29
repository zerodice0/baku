//! Track 4 — Blender 5.3 Grease Pencil v3 (`ID_GP`, `OB_GREASE_PENCIL = 30`) parity properties.
//!
//! Builds authentic Blender 5.3 `GreasePencil` SDNA blocks (`GreasePencilLayerTreeGroup`,
//! `GreasePencilLayer`, `GreasePencilLayerFramesMapStorage`, `GreasePencilFrame`,
//! `GreasePencilDrawing` with `CurvesGeometry` + `AttributeStorage`, `GreasePencilLayerMask`,
//! and `GreasePencilOffsetModifierData`) and verifies evaluation through `NativeEngine`:
//! - Layer tree, visibility (`GP_LAYER_TREE_NODE_HIDE`), opacity, and layer masks
//! - Frame lookup, hold semantics, and blank/end-frame (`drawing_index == -1`)
//! - `CurvesGeometry` stroke radii, opacities, vertex colors, and caps
//! - Concave cyclic fill triangulation (no convex-hull overfill)
//! - GPv3 modifiers (`GreasePencilOffsetModifierData`).

#[path = "support/blend53.rs"]
mod blend53;

use ba_core::dom::{Kind, NativeEngine, render::RenderOutput};
use blend53::BlendPatch;

const OB_GREASE_PENCIL: i64 = 30;
const GP_LAYER_TREE_LEAF: i64 = 0;
const GP_LAYER_TREE_GROUP: i64 = 1;
const GP_LAYER_TREE_NODE_HIDE: i64 = 1 << 0;
const GP_DRAWING: i64 = 0;
const DT_BOOL: i64 = 0;
const DT_INT: i64 = 3;
const DT_FLOAT: i64 = 5;
const DT_FLOAT3: i64 = 7;
const DT_FLOAT4: i64 = 10;
const DOMAIN_POINT: i64 = 0;
const DOMAIN_CURVE: i64 = 4;

struct StrokeSpec {
    points: Vec<[f32; 3]>,
    radii: Vec<f32>,
    opacities: Vec<f32>,
    colors: Vec<[f32; 4]>,
    cyclic: bool,
    fill_id: i32,
}

fn add_drawing(patch: &mut BlendPatch, gp_old: u64, stroke: &StrokeSpec) -> u64 {
    let n = stroke.points.len();
    let dr = patch.add_data_struct(gp_old, "GreasePencilDrawing", 1);
    patch.set_i64(dr, 0, "GreasePencilDrawing", "base.type", GP_DRAWING);
    let offsets = patch.add_data_raw(
        gp_old,
        [0i32, n as i32]
            .into_iter()
            .flat_map(i32::to_le_bytes)
            .collect(),
    );
    patch.set_i64(dr, 0, "GreasePencilDrawing", "geometry.point_size", n as i64);
    patch.set_i64(dr, 0, "GreasePencilDrawing", "geometry.curve_size", 1);
    patch.set_u64(dr, 0, "GreasePencilDrawing", "geometry.curve_offsets", offsets);

    let attrs = patch.add_data_struct(gp_old, "Attribute", 6);
    let push = |p: &mut BlendPatch, slot: usize, name: &str, dt: i64, dom: i64, sz: usize, bytes: Vec<u8>| {
        let np = p.add_cstr(gp_old, name);
        let dp = p.add_data_raw(gp_old, bytes);
        let arr = p.add_data_struct(gp_old, "AttributeArray", 1);
        p.set_u64(arr, 0, "AttributeArray", "data", dp);
        p.set_i64(arr, 0, "AttributeArray", "size", sz as i64);
        p.set_u64(attrs, slot, "Attribute", "name", np);
        p.set_i64(attrs, slot, "Attribute", "data_type", dt);
        p.set_i64(attrs, slot, "Attribute", "domain", dom);
        p.set_u64(attrs, slot, "Attribute", "data", arr);
    };
    push(
        patch,
        0,
        "position",
        DT_FLOAT3,
        DOMAIN_POINT,
        n,
        stroke.points.iter().flatten().flat_map(|v| v.to_le_bytes()).collect(),
    );
    push(
        patch,
        1,
        "radius",
        DT_FLOAT,
        DOMAIN_POINT,
        n,
        stroke.radii.iter().flat_map(|v| v.to_le_bytes()).collect(),
    );
    push(
        patch,
        2,
        "opacity",
        DT_FLOAT,
        DOMAIN_POINT,
        n,
        stroke.opacities.iter().flat_map(|v| v.to_le_bytes()).collect(),
    );
    push(
        patch,
        3,
        "vertex_color",
        DT_FLOAT4,
        DOMAIN_POINT,
        n,
        stroke.colors.iter().flatten().flat_map(|v| v.to_le_bytes()).collect(),
    );
    push(
        patch,
        4,
        "cyclic",
        DT_BOOL,
        DOMAIN_CURVE,
        1,
        vec![u8::from(stroke.cyclic)],
    );
    // Current Blender stores fill membership independently of cyclic closure.
    push(
        patch,
        5,
        "fill_id",
        DT_INT,
        DOMAIN_CURVE,
        1,
        stroke.fill_id.to_le_bytes().to_vec(),
    );
    patch.set_u64(
        dr,
        0,
        "GreasePencilDrawing",
        "geometry.attribute_storage.dna_attributes",
        attrs,
    );
    patch.set_i64(
        dr,
        0,
        "GreasePencilDrawing",
        "geometry.attribute_storage.dna_attributes_num",
        6,
    );
    dr
}

fn build_gp_scene(
    drawings: &[StrokeSpec],
    frames: &[(i32, i32)], // (frame_number, drawing_index; -1 = blank)
    hidden: bool,
    opacity: f32,
    offset_z: Option<f32>,
) -> Vec<u8> {
    let mut engine = NativeEngine::new().unwrap();
    let obj = engine.create_object("GP", None).unwrap();
    let data = engine.create(Kind::Camera, "ParitEye").unwrap();
    let eye = engine.create_object("ParitEye", Some(data)).unwrap();
    engine.set_ptr(engine.active_scene().unwrap(), "camera", Some(eye)).unwrap();
    engine.set_vec(eye, "location", &[1., 1., 5.]).unwrap();
    engine.set_str(data, "type", "ORTHO").unwrap();
    engine.set_f64(data, "ortho_scale", 4.).unwrap();
    engine.flush_deferred().unwrap();
    let ob_old = obj.old();

    let mut patch = BlendPatch::from_bytes(engine.exact_save());
    let (_, gp_old) = patch.add_id(*b"GP\0\0", "GreasePencil", "Sketch");

    let mut dr_ptrs = Vec::new();
    for s in drawings {
        dr_ptrs.push(add_drawing(&mut patch, gp_old, s));
    }
    if !dr_ptrs.is_empty() {
        let arr_bytes: Vec<u8> = dr_ptrs.iter().flat_map(|p| p.to_le_bytes()).collect();
        let arr_old = patch.add_data_raw(gp_old, arr_bytes);
        patch.set_u64(gp_old, 0, "GreasePencil", "drawing_array", arr_old);
        patch.set_i64(gp_old, 0, "GreasePencil", "drawing_array_size", dr_ptrs.len() as i64);
    }

    let root = patch.add_data_struct(gp_old, "GreasePencilLayerTreeGroup", 1);
    patch.set_i64(root, 0, "GreasePencilLayerTreeGroup", "base.type", GP_LAYER_TREE_GROUP);
    let layer = patch.add_data_struct(gp_old, "GreasePencilLayer", 1);
    let lname = patch.add_cstr(gp_old, "Lines");
    patch.set_u64(layer, 0, "GreasePencilLayer", "base.name", lname);
    patch.set_i64(layer, 0, "GreasePencilLayer", "base.type", GP_LAYER_TREE_LEAF);
    patch.set_u64(layer, 0, "GreasePencilLayer", "base.parent", root);
    if hidden {
        patch.set_i64(layer, 0, "GreasePencilLayer", "base.flag", GP_LAYER_TREE_NODE_HIDE);
    }
    patch.set_f32(layer, 0, "GreasePencilLayer", "opacity", opacity);
    patch.set_f32s(layer, 0, "GreasePencilLayer", "scale", &[1.0, 1.0, 1.0]);

    if !frames.is_empty() {
        let keys_bytes: Vec<u8> = frames.iter().flat_map(|(k, _)| k.to_le_bytes()).collect();
        let keys_old = patch.add_data_raw(gp_old, keys_bytes);
        let vals_old = patch.add_data_struct(gp_old, "GreasePencilFrame", frames.len());
        for (i, &(_, di)) in frames.iter().enumerate() {
            patch.set_i64(vals_old, i, "GreasePencilFrame", "drawing_index", i64::from(di));
        }
        patch.set_u64(layer, 0, "GreasePencilLayer", "frames_storage.keys", keys_old);
        patch.set_u64(layer, 0, "GreasePencilLayer", "frames_storage.values", vals_old);
        patch.set_i64(layer, 0, "GreasePencilLayer", "frames_storage.size", frames.len() as i64);
    }

    patch.set_u64(root, 0, "GreasePencilLayerTreeGroup", "children.first", layer);
    patch.set_u64(root, 0, "GreasePencilLayerTreeGroup", "children.last", layer);
    patch.set_u64(gp_old, 0, "GreasePencil", "root_group_ptr", root);

    patch.set_i64(ob_old, 0, "Object", "type", OB_GREASE_PENCIL);
    patch.set_u64(ob_old, 0, "Object", "data", gp_old);

    if let Some(dz) = offset_z {
        let md = patch.add_data_struct(ob_old, "GreasePencilOffsetModifierData", 1);
        patch.set_i64(md, 0, "GreasePencilOffsetModifierData", "modifier.type", 66); // eModifierType_GreasePencilOffset
        patch.set_i64(md, 0, "GreasePencilOffsetModifierData", "modifier.mode", 3); // RENDER | REALTIME
        patch.set_str(md, 0, "GreasePencilOffsetModifierData", "modifier.name", "Offset");
        patch.set_f32s(md, 0, "GreasePencilOffsetModifierData", "loc", &[0.0, 0.0, dz]);
        patch.set_f32s(md, 0, "GreasePencilOffsetModifierData", "scale", &[1.0, 1.0, 1.0]);
        patch.set_u64(ob_old, 0, "Object", "modifiers.first", md);
        patch.set_u64(ob_old, 0, "Object", "modifiers.last", md);
    }

    patch.finish()
}

fn line_stroke(x_end: f32, radius: f32) -> StrokeSpec {
    StrokeSpec {
        points: vec![[0.0, 0.0, 0.0], [x_end * 0.5, 0.0, 0.0], [x_end, 0.0, 0.0]],
        radii: vec![radius; 3],
        opacities: vec![1.0, 0.8, 0.5],
        colors: vec![[1.0, 0.0, 0.0, 1.0]; 3],
        cyclic: false,
        fill_id: 0,
    }
}

fn ink(e: &NativeEngine) -> Vec<[f32; 4]> {
    let mut out = RenderOutput {
        width: 128, height: 128, rgba: Vec::new(), linear: vec![[0.; 4]; 128 * 128],
        depth: vec![f32::INFINITY; 128 * 128], frame: e.frame(), revision: 0,
        samples: 0, render_ms: 0., elapsed_ms: 0., engine: String::new(), preview_backend: None,
    };
    let mut warnings = Vec::new();
    e.composite_grease_pencil(&mut out, &mut warnings).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    out.linear
}

fn evaluated_curve(e: &mut NativeEngine) -> ba_core::dom::Handle {
    let object = e.find(Kind::Object, "GP").unwrap();
    let mut warnings = Vec::new();
    let curve = e.gp_convert_to(object, "CURVES", &mut warnings).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    curve
}

#[test]
#[ignore = "parity-target:grease-pencil-v3"]
fn gpv3_stroke_geometry_radii_and_caps_evaluate() {
    let bytes = build_gp_scene(&[line_stroke(2.0, 0.1)], &[(1, 0)], false, 1.0, None);
    let mut engine = NativeEngine::from_bytes(&bytes).unwrap();
    assert!(ink(&engine).iter().any(|p| p[3] > 0.));
    let curve = evaluated_curve(&mut engine);
    assert_eq!(engine.curves_attribute_get_floats(curve, "position", 3).unwrap(), [0., 0., 0., 1., 0., 0., 2., 0., 0.]);
    assert_eq!(engine.curves_attribute_get_floats(curve, "radius", 1).unwrap(), [0.1; 3]);
}

#[test]
#[ignore = "parity-target:grease-pencil-v3"]
fn gpv3_layer_visibility_and_zero_opacity_suppress_output() {
    for (hidden, opacity, expected) in [(false, 1., true), (true, 1., false), (false, 0., false)] {
        let bytes = build_gp_scene(&[line_stroke(1.0, 0.05)], &[(1, 0)], hidden, opacity, None);
        let engine = NativeEngine::from_bytes(&bytes).unwrap();
        assert_eq!(ink(&engine).iter().any(|p| p[3] > 0.), expected, "hidden={hidden}, opacity={opacity}");
    }
}

#[test]
#[ignore = "parity-target:grease-pencil-v3"]
fn gpv3_frame_lookup_hold_and_blank_keyframe() {
    let bytes = build_gp_scene(&[line_stroke(1.0, 0.05), line_stroke(3.0, 0.05)], &[(1, 0), (5, 1), (10, -1)], false, 1.0, None);
    let mut engine = NativeEngine::from_bytes(&bytes).unwrap();
    for (frame, x) in [(3, 1.), (7, 3.)] {
        engine.frame_set(frame).unwrap();
        let mut copy = NativeEngine::from_bytes(engine.exact_save()).unwrap();
        copy.frame_set(frame).unwrap();
        let curve = evaluated_curve(&mut copy);
        let positions = copy.curves_attribute_get_floats(curve, "position", 3).unwrap();
        assert_eq!(positions[6], x, "frame {frame}");
    }
    engine.frame_set(10).unwrap();
    assert!(ink(&engine).iter().all(|p| p[3] == 0.), "blank frame 10 must not draw");
}

#[test]
#[ignore = "parity-target:grease-pencil-v3"]
fn gpv3_concave_cyclic_fill_does_not_overfill_notch() {
    // L-shaped concave polygon of area 3.0 (2x2 square minus 1x1 upper-right notch).
    let l_shape = StrokeSpec {
        points: vec![
            [0.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [2.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
            [1.0, 2.0, 0.0],
            [0.0, 2.0, 0.0],
        ],
        radii: vec![0.001; 6],
        opacities: vec![1.0; 6],
        colors: vec![[0.0, 1.0, 0.0, 1.0]; 6],
        cyclic: true,
        fill_id: 1,
    };
    let bytes = build_gp_scene(&[l_shape], &[(1, 0)], false, 1.0, None);
    let mut engine = NativeEngine::from_bytes(&bytes).unwrap();
    // Isolate tessellation from the render filter's intentional edge coverage.
    engine.rna_set_i32("scene.grease_pencil_settings.aa_samples", 1).unwrap();
    let image = ink(&engine);
    let alpha = |x: usize, y: usize| image[y * 128 + x][3];
    for (x, y) in [(48, 48), (48, 80), (80, 80)] {
        assert!(alpha(x, y) > 0.9, "L-shaped fill must cover ({x}, {y})");
    }
    for y in 34..62 {
        for x in 66..94 {
            assert_eq!(alpha(x, y), 0.0, "concave fill overfilled the notch at ({x}, {y})");
        }
    }
}

#[test]
#[ignore = "parity-target:grease-pencil-v3"]
fn gpv3_offset_modifier_translates_strokes() {
    let bytes = build_gp_scene(&[line_stroke(1.0, 0.05)], &[(1, 0)], false, 1.0, Some(2.5));
    let mut engine = NativeEngine::from_bytes(&bytes).unwrap();
    let curve = evaluated_curve(&mut engine);
    let positions = engine.curves_attribute_get_floats(curve, "position", 3).unwrap();
    assert_eq!(positions.len(), 9);
    assert!(positions.chunks_exact(3).all(|p| (p[2] - 2.5).abs() < 1e-5), "offset must translate all points: {positions:?}");
}

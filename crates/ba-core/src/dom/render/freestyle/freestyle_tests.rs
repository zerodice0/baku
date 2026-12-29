use super::*;
use crate::dom::{Kind, ResetSpec};

#[test]
fn parity_freestyle_styles_and_linesets_round_trip() -> Result<()> {
    let bytes = ResetSpec {
        factory: true,
        ..Default::default()
    }
    .encode()?;
    let mut engine = NativeEngine::from_bytes(&bytes)?;
    let scene = engine.active_scene()?;
    let layer = engine.view_layer()?;
    engine.set_bool(scene, "render.use_freestyle", true)?;
    let first = engine.new_freestyle_lineset(layer, "Drawing")?;
    let second = engine.new_freestyle_lineset(layer, "Drawing")?;
    assert_eq!(engine.value(second)?.string("name"), "Drawing.001");
    let style = engine.create(Kind::LineStyle, "Ink")?;
    engine.set_ptr(first, "linestyle", Some(style))?;
    engine.set_vec(style, "color", &[0.21, 0.4, 0.7])?;
    engine.set_bool(style, "use_dashed_line", true)?;
    engine.set_i32(style, "dash1", 13)?;
    let taper =
        engine.new_freestyle_modifier(style, "thickness_modifiers", "Taper", "ALONG_STROKE")?;
    engine.set_f64(taper, "value_min", 0.5)?;
    engine.set_f64(taper, "value_max", 5.5)?;
    engine.remove_freestyle_item(layer, "freestyle_settings.linesets", second)?;
    let copied = engine.copy_freestyle_modifier(style, "thickness_modifiers", taper)?;
    engine.set_f64(copied, "value_max", 8.5)?;
    let reopened = NativeEngine::from_bytes(engine.exact_save())?;
    let layer = reopened.view_layer()?;
    let lines = reopened.collection_items(layer, "freestyle_settings.linesets")?;
    let first = lines
        .into_iter()
        .find(|&h| reopened.value(h).unwrap().string("name") == "Drawing")
        .unwrap();
    let style = reopened.ptr(first, "linestyle")?.unwrap();
    let saved = reopened.value(style)?;
    assert_eq!(saved.id_name(), "Ink");
    assert_eq!(
        [saved.float("r"), saved.float("g"), saved.float("b")],
        [0.21, 0.4, 0.7]
    );
    assert_eq!(saved.int("dash1"), 13);
    let mut mods = saved.list("thickness_modifiers");
    let m = mods.next().unwrap();
    assert_eq!(m.string("modifier.name"), "Taper");
    assert_eq!([m.float("value_min"), m.float("value_max")], [0.5, 5.5]);
    assert_eq!(m.follow("curve").unwrap().array("cm.curve").count(), 2);
    let copy = mods.next().unwrap();
    assert_eq!(copy.string("modifier.name"), "Taper.001");
    assert_eq!(copy.float("value_max"), 8.5);
    assert_ne!(m.ptr("curve"), copy.ptr("curve"));
    assert!(mods.next().is_none());
    Ok(())
}

const FIXTURE: &[u8] = include_bytes!("fixtures/freestyle.blend.zst");
const SIZE: [u32; 2] = [320, 240];

fn compare_alpha(
    name: &str,
    actual: impl Iterator<Item = f32>,
    reference: &[u8],
    cutoff: u8,
    tolerance: usize,
    max_mean: f64,
) {
    let stock = image::load_from_memory(reference).unwrap().into_luma8();
    let (w, h) = (stock.width() as usize, stock.height() as usize);
    let ours: Vec<_> = actual.map(|a| (a * 255.).round() as u8).collect();
    let theirs = stock.into_raw();
    assert_eq!(ours.len(), theirs.len(), "{name}");
    let coverage = |a: &[u8], b: &[u8]| {
        let mut total = 0;
        let mut matched = 0;
        for (i, _) in a.iter().enumerate().filter(|&(_, &a)| a >= cutoff) {
            total += 1;
            let (x, y) = (i % w, i / w);
            let near = (y.saturating_sub(tolerance)..=(y + tolerance).min(h - 1)).any(|yy| {
                (x.saturating_sub(tolerance)..=(x + tolerance).min(w - 1))
                    .any(|xx| b[yy * w + xx] >= cutoff)
            });
            matched += usize::from(near);
        }
        assert!(total > 0, "{name}: empty ink mask");
        matched as f64 / total as f64
    };
    let precision = coverage(&ours, &theirs);
    let recall = coverage(&theirs, &ours);
    let mean = ours
        .iter()
        .zip(&theirs)
        .map(|(a, b)| f64::from(a.abs_diff(*b)))
        .sum::<f64>()
        / theirs.len() as f64;
    println!(
        "{name}: precision {precision:.5}, recall {recall:.5}, mean alpha error {mean:.5}/255"
    );
    assert!(
        precision >= 0.97 && recall >= 0.97 && mean < max_mean,
        "{name}"
    );
}

fn freestyle_style(engine: &NativeEngine) -> Result<(crate::dom::Handle, crate::dom::Handle)> {
    let layer = engine.view_layer()?;
    let set = engine.collection_items(layer, "freestyle_settings.linesets")?[0];
    Ok((set, engine.ptr(set, "linestyle")?.unwrap()))
}

fn select_features(
    engine: &mut NativeEngine,
    set: crate::dom::Handle,
    names: &[&str],
) -> Result<()> {
    for feature in [
        "silhouette",
        "border",
        "crease",
        "edge_mark",
        "material_boundary",
    ] {
        engine.set_bool(set, &format!("select_{feature}"), names.contains(&feature))?;
    }
    Ok(())
}

fn check_freestyle(
    engine: &mut NativeEngine,
    name: &str,
    stock: &[u8],
    cutoff: u8,
    max_mean: f64,
) -> Result<()> {
    // The scene renders its strokes itself; the stock masks hold 512 samples.
    let scene = engine.active_scene()?;
    engine.set_json(scene, "cycles.samples", serde_json::json!(512))?;
    let layer = engine.freestyle_layer(SIZE)?.expect("Freestyle pass");
    assert!(
        layer.separate && layer.warnings.is_empty(),
        "{name}: {:?}",
        layer.warnings
    );
    compare_alpha(
        name,
        layer.pixels.iter().map(|p| p[3]),
        stock,
        cutoff,
        1,
        max_mean,
    );
    Ok(())
}

#[test]
fn parity_freestyle_reference_fixture() -> Result<()> {
    for (name, stock) in [
        (
            "silhouette",
            include_bytes!("fixtures/silhouette.png").as_slice(),
        ),
        ("border", include_bytes!("fixtures/border.png").as_slice()),
        ("crease", include_bytes!("fixtures/crease.png").as_slice()),
        (
            "edge_mark",
            include_bytes!("fixtures/edge_mark.png").as_slice(),
        ),
        (
            "material_boundary",
            include_bytes!("fixtures/material_boundary.png").as_slice(),
        ),
        ("dashed", include_bytes!("fixtures/dashed.png").as_slice()),
        ("tapered", include_bytes!("fixtures/tapered.png").as_slice()),
    ] {
        let mut engine = NativeEngine::from_bytes(FIXTURE)?;
        let (set, style) = freestyle_style(&engine)?;
        engine.defer_evaluation(|e| {
            select_features(
                e,
                set,
                &[if matches!(name, "dashed" | "tapered") {
                    "border"
                } else {
                    name
                }],
            )?;
            if name == "dashed" {
                e.set_bool(style, "use_dashed_line", true)?;
            }
            if name == "tapered" {
                let taper = e.new_freestyle_modifier(
                    style,
                    "thickness_modifiers",
                    "Taper",
                    "ALONG_STROKE",
                )?;
                e.set_f64(taper, "value_min", 0.5)?;
                e.set_f64(taper, "value_max", 5.5)?;
            }
            Ok(())
        })?;
        check_freestyle(&mut engine, name, stock, 128, 3.)?;
    }
    Ok(())
}

#[test]
fn parity_freestyle_modifier_matrix() -> Result<()> {
    for (case, stock, max_mean) in [
        (
            "CIRCLES",
            include_bytes!("fixtures/geometry-blueprint-circles.png").as_slice(),
            3.,
        ),
        (
            "ELLIPSES",
            include_bytes!("fixtures/geometry-blueprint-ellipses.png").as_slice(),
            3.,
        ),
        (
            "SQUARES",
            include_bytes!("fixtures/geometry-blueprint-squares.png").as_slice(),
            5.2,
        ),
        (
            "PERLIN_NOISE_1D",
            include_bytes!("fixtures/geometry-perlin_noise_1d.png").as_slice(),
            3.,
        ),
        (
            "PERLIN_NOISE_2D",
            include_bytes!("fixtures/geometry-perlin_noise_2d.png").as_slice(),
            3.6,
        ),
        (
            "SPLIT",
            include_bytes!("fixtures/split-pattern.png").as_slice(),
            3.,
        ),
        (
            "COUNT",
            include_bytes!("fixtures/select-count.png").as_slice(),
            3.,
        ),
    ] {
        let mut engine = NativeEngine::from_bytes(FIXTURE)?;
        let (set, style) = freestyle_style(&engine)?;
        engine.defer_evaluation(|e| {
            select_features(e, set, &["silhouette", "border", "crease"])?;
            match case {
                "SPLIT" => {
                    e.set_bool(style, "use_split_pattern", true)?;
                    e.set_i32(style, "split_dash1", 12)?;
                    e.set_i32(style, "split_gap1", 7)?;
                }
                "COUNT" => {
                    e.set_bool(style, "use_chain_count", true)?;
                    e.set_i32(style, "chain_count", 7)?;
                }
                _ if case.starts_with("PERLIN") => {
                    let modifier =
                        e.new_freestyle_modifier(style, "geometry_modifiers", case, case)?;
                    e.set_i32(modifier, "seed", 1729)?;
                }
                _ => {
                    let modifier = e.new_freestyle_modifier(
                        style,
                        "geometry_modifiers",
                        "Blueprint",
                        "BLUEPRINT",
                    )?;
                    e.set_str(modifier, "shape", case)?;
                    e.set_i32(modifier, "rounds", 2)?;
                    for prop in ["random_radius", "random_center", "random_backbone"] {
                        e.set_i32(modifier, prop, 0)?;
                    }
                }
            }
            Ok(())
        })?;
        check_freestyle(&mut engine, case, stock, 13, max_mean)?;
    }
    Ok(())
}

#[test]
fn freestyle_line_style_uses_stroke_and_tip_uv_per_sample() -> Result<()> {
    use crate::blend_bridge::freestyle_graph;
    use freestyle_stroke::{Sample, Styled};
    use glam::Vec2;
    use serde_json::json;

    let bytes = ResetSpec { factory:true,..Default::default() }.encode()?;
    let mut engine = NativeEngine::from_bytes(&bytes)?;
    let style = engine.create(Kind::LineStyle, "Stroke Shader")?;
    engine.set_json(style,"use_nodes",json!(true))?;
    let tree = engine.node_tree(style)?.ok_or_else(|| ShimError::missing("line style tree"))?;
    let uv = engine.find_node(tree,"UV Along Stroke")?;
    let image = engine.find_node(tree,"Image Texture")?;
    let output = engine.find_node(tree,"Line Style Output")?;
    let tip = engine.create_node(tree,"ShaderNodeUVAlongStroke","Tip UV")?;
    engine.set_json(tip,"use_tips",json!(true))?;
    let split = engine.create_node(tree,"ShaderNodeSeparateXYZ","Tip progress")?;
    engine.populate_stock_node_sockets(tree,tip)?;
    engine.populate_stock_node_sockets(tree,split)?;
    engine.remove_node(tree,image)?;
    let inputs = engine.inputs(output)?;
    assert_eq!(engine.get_json(output,"is_active_output")?,json!(true));
    engine.create_link(tree,uv,engine.outputs(uv)?[0],output,inputs[0])?;
    engine.create_link(tree,tip,engine.outputs(tip)?[0],split,engine.inputs(split)?[0])?;
    engine.create_link(tree,split,engine.outputs(split)?[0],output,inputs[3])?;

    let mut target = ba_scene_graph::Scene::default();
    let id = [7;16];
    let (graph,textured) = freestyle_graph::material(engine.document(),engine.value(style)?,&mut target,
        std::path::Path::new("."),false,&mut Vec::new())?;
    target.materials.insert(id,graph);
    let mut strokes = stroke_mesh::StrokeMeshes::default();
    let a = Sample { xy:Vec2::new(1.,2.),rgba:[0.,0.,0.,0.],left:1.,right:1.,arc:0. };
    let b = Sample { xy:Vec2::new(7.,2.),arc:6.,..a };
    strokes.push(Styled { points:vec![a,b],caps:1,cyclic:false,length:6. },0,textured,1.,4);
    assert!(strokes.pack(&mut target,[8,4],vec![id])?);
    let (_,sidecar) = engine.preview_snapshot_and_sidecar();
    let pixels = stroke_mesh::render(&engine,target,[8,4],64,false,"CPU",&sidecar,
        engine.value(engine.active_scene()?)?)?;
    let (a,b) = (pixels[2*8+2],pixels[2*8+4]);
    assert!(a[3] > 0. && a[3] < b[3],"{a:?} {b:?}");
    assert!(a[0]/a[3] < b[0]/b[3],"{a:?} {b:?}");
    Ok(())
}

#[test]
fn parity_gpencil_lineart_live_bake_clear_and_convert() -> Result<()> {
    use crate::dom::mesh::MeshGeometry;

    let mut e = NativeEngine::from_bytes(
        &ResetSpec {
            factory: false,
            ..Default::default()
        }
        .encode()?,
    )?;
    let scene = e.active_scene()?;
    let [w, h] = [192, 144];
    let (ink, layer, modifier) = e.defer_evaluation(|e| {
        for (key, value) in [
            ("render.resolution_x", w as i32),
            ("render.resolution_y", h as i32),
            ("render.resolution_percentage", 100),
            ("frame_start", 1),
            ("frame_end", 3),
            ("frame_step", 2),
        ] {
            e.set_i32(scene, key, value)?;
        }
        let camera = e.create(Kind::Camera, "Camera")?;
        let eye = e.create_object("Camera", Some(camera))?;
        e.set_ptr(scene, "camera", Some(eye))?;
        e.set_vec(eye, "location", &[0., 0., 8.])?;
        e.set_str(camera, "type", "ORTHO")?;
        e.set_f64(camera, "ortho_scale", 6.)?;
        let mesh = e.create(Kind::Mesh, "Line Source")?;
        e.mesh_replace(
            mesh,
            &MeshGeometry {
                positions: vec![[-1., -1., 0.], [1., -1., 0.], [1., 1., 0.], [-1., 1., 0.]],
                edges: vec![[0, 1], [1, 2], [2, 3], [3, 0]],
                corner_verts: vec![0, 1, 2, 3],
                face_offsets: vec![0, 4],
                ..Default::default()
            },
        )?;
        let source = e.create_object("Line Source", Some(mesh))?;
        e.set_bool(source, "visible_camera", false)?;
        e.keyframe_insert(source, "location", -1, Some(1.))?;
        e.set_vec(source, "location", &[0.5, 0., 0.])?;
        e.keyframe_insert(source, "location", -1, Some(3.))?;
        let gp = e.create(Kind::GreasePencil, "Ink")?;
        let ink = e.create_object("Ink", Some(gp))?;
        let layer = e.gp_add_node(gp, "Ink", false, None, true)?;
        e.gp_set(layer, "use_lights", &serde_json::json!(false))?;
        e.gp_edit_frame(layer, "new", 1, 0, false)?;
        let material = e.create(Kind::Material, "Black Ink")?;
        e.gp_material_init(material)?;
        let slot = e.gp_ptr_get(material, "grease_pencil")?.unwrap();
        e.gp_set(slot, "show_stroke", &serde_json::json!(true))?;
        e.gp_edit_material(gp, "append", Some(material), 0)?;

        let modifier = e.create_modifier(ink, "LINEART", "Line Art")?;
        e.set_str(modifier, "source_type", "OBJECT")?;
        e.set_ptr(modifier, "source_object", Some(source))?;
        e.set_ptr(modifier, "target_material", Some(material))?;
        e.set_str(modifier, "target_layer", "Ink")?;
        e.set_f64(modifier, "radius", 0.08)?;
        e.set_f64(modifier, "opacity", 1.)?;
        e.set_f64(modifier, "stroke_depth_offset", 0.01)?;
        e.set_bool(modifier, "use_contour", true)?;
        for mode in [
            "crease",
            "loose",
            "material",
            "intersection",
            "edge_mark",
            "light_contour",
            "shadow",
        ] {
            e.set_bool(modifier, &format!("use_{mode}"), false)?;
        }
        // The remaining GP modifier authoring APIs are separate from Line Art.
        // Install the same native record as Blender's Thickness modifier.
        e.edit(|edit| {
            let thick = edit.add(ink.old(), "GreasePencilThickModifierData", 1)?;
            edit.string(thick, "modifier.name", "Scale Width")?;
            edit.int(thick, "modifier.type", 69)?;
            edit.int(thick, "modifier.mode", 3)?;
            edit.floats(thick, "thickness_fac", &[1.5])?;
            edit.push(ink.key, "modifiers", thick)
        })?;
        e.frame_set(1)?;
        Ok((ink, layer, modifier))
    })?;

    let first = include_bytes!("fixtures/stock-lineart-live.png").as_slice();
    let third = include_bytes!("fixtures/stock-lineart-baked-03.png").as_slice();
    let render = |e: &NativeEngine, label, stock| -> Result<_> {
        let pixels = (w * h) as usize;
        let mut out = RenderOutput {
            width: w,
            height: h,
            rgba: Vec::new(),
            linear: vec![[0.; 4]; pixels],
            depth: vec![f32::INFINITY; pixels],
            frame: e.frame(),
            revision: 0,
            samples: 0,
            render_ms: 0.,
            elapsed_ms: 0.,
            engine: String::new(),
            preview_backend: None,
        };
        let mut warnings = Vec::new();
        e.composite_grease_pencil(&mut out, &mut warnings)?;
        assert!(warnings.is_empty(), "{warnings:?}");
        compare_alpha(label, out.linear.iter().map(|p| p[3]), stock, 128, 2, 3.);
        Ok(out.linear)
    };
    let live = render(&e, "live Line Art with Thickness", first)?;
    assert_eq!(e.gp_offsets(e.gp_frame_drawing(layer, 1)?.unwrap())?, [0]);
    let mut warnings = Vec::new();
    let converted = e.gp_convert_to(ink, "CURVES", &mut warnings)?;
    let evaluated = e.value(converted)?;
    assert_eq!(ba_blend::grease_pencil::counts(evaluated), Some((5, 1)));
    let radius =
        ba_blend::grease_pencil::attr(evaluated, ba_blend::grease_pencil::GEOMETRY, "radius")
            .unwrap();
    for i in 0..5 {
        assert!((radius.float::<1>(i).unwrap()[0] - 0.06).abs() < 1e-6);
    }

    e.frame_set_subframe(2, 0.25)?;
    assert!(e.gp_lineart_bake(ink, false, &mut warnings)?);
    assert_eq!((e.frame(), e.subframe()), (2, 0.25));
    assert_eq!(e.gp_frames(layer)?, [1, 3]);
    for frame in [1, 3] {
        let drawing = e.gp_frame_drawing(layer, frame)?.unwrap();
        assert_eq!(e.gp_offsets(drawing)?, [0, 5]);
        let mut left = f64::INFINITY;
        for i in 0..5 {
            let position = e.gp_element(drawing, Some(0), "position", i)?;
            left = left.min(position[0].as_f64().unwrap());
        }
        assert!((left - if frame == 1 { -1. } else { -0.5 }).abs() < 1e-6);
    }
    e.frame_set(1)?;
    assert_eq!(render(&e, "baked Line Art frame 1", first)?, live);
    e.frame_set(3)?;
    assert_ne!(render(&e, "baked Line Art frame 3", third)?, live);
    assert!(e.gp_lineart_clear(ink, false)?);
    assert_eq!(e.gp_frames(layer)?, [0]);
    assert!(e.lineart_strokes(modifier, [w, h], &mut warnings)?.len() == 1);
    e.frame_set(1)?;
    assert_eq!(render(&e, "live Line Art after clear", first)?, live);
    assert!(warnings.is_empty(), "{warnings:?}");
    Ok(())
}

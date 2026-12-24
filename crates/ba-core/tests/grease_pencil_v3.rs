//! Blender 5.3 Grease Pencil v3 (`OB_GREASE_PENCIL` / `ID_GP`) DNA parsing,
//! evaluation, modifier stack, held-frame caching, and optional Cycles render
//! parity tests against authentic Blender 5.3.1 fixtures.

use ba_blend::{
    Blend,
    grease_pencil as gp,
    scene::ObjectType,
};
use ba_core::{
    cycles_live::LiveConfig,
    dom::{Kind, NativeEngine, render::RenderOutput},
};
use std::{
    fs::File,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/grease_pencil")
        .join(name)
}

fn open_blend(name: &str) -> Blend<'static> {
    Blend::from_reader(File::open(fixture(name)).expect("open fixture"), usize::MAX)
        .expect("parse fixture")
}

fn ink(engine: &NativeEngine) -> Vec<[f32; 4]> {
    let size = 256;
    let pixels = (size * size) as usize;
    let mut out = RenderOutput {
        width: size, height: size, rgba: Vec::new(), linear: vec![[0.; 4]; pixels],
        depth: vec![f32::INFINITY; pixels], frame: engine.frame(), revision: 0,
        samples: 0, render_ms: 0., elapsed_ms: 0., engine: String::new(),
    };
    let mut warnings = Vec::new();
    engine.composite_grease_pencil(&mut out, &mut warnings).expect("composite drawing");
    assert!(warnings.is_empty(), "{warnings:?}");
    out.linear
}

#[test]
fn parses_blender_53_strokes_fills_layers_and_materials() {
    let blend = open_blend("gp_strokes_fills.blend");
    let ob = blend
        .objects()
        .find(|o| o.name == "GP_Main")
        .expect("GP_Main object");
    assert_eq!(ob.ty, ObjectType::GreasePencil);
    assert_eq!(ob.material_slots.len(), 5, "material_array slots");

    let data = blend.get(ob.data).expect("GreasePencil ID_GP");
    assert_eq!(data.id_name(), "GP_Main");
    assert_eq!(data.int("flag") & 4, 0);
    let material_count = data.int("material_array_num").max(data.int("material_array_size"));
    assert_eq!(material_count, 5);
    let tree = gp::nodes(data.follow("root_group_ptr").unwrap());
    assert_eq!(tree.iter().filter(|n| n.ty() == gp::LAYER).count(), 4);
    assert!(tree.iter().any(|n| n.ty() == gp::GROUP), "StrokeGroup parsed");
    let layer = |name| *tree.iter().find(|n| n.string("base.name") == name).unwrap();
    let fills = layer("Fills");
    let strokes = layer("Strokes");
    let overlay = layer("Overlay");
    let hidden = layer("Hidden");
    assert_eq!(fills.int("base.flag") & 17, 0);
    assert_eq!(strokes.int("base.flag") & 17, 0);
    assert_eq!(overlay.int("base.flag") & 1, 0);
    assert!((overlay.float("opacity") - 0.55).abs() < 1e-4);
    assert_eq!(overlay.int("blend_mode"), 0);
    let translation = overlay.floats::<3>("translation");
    assert!((translation[0] - 0.15).abs() < 1e-4);
    assert!((translation[2] + 0.1).abs() < 1e-4);
    assert_eq!(hidden.int("base.flag") & 1, 1);

    let drawing = |layer| gp::drawing_at(data, gp::frame_at(layer, 1).unwrap().index).unwrap();
    let d0 = drawing(fills);
    assert_eq!(gp::counts(d0).unwrap().1, 4);
    let ints = |draw, name| {
        let attr = gp::attr(draw, gp::GEOMETRY, name).unwrap();
        (0..gp::counts(draw).unwrap().1).map(|i| attr.int(i).unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(ints(d0, "fill_id"), [1, 2, 2, 3]);
    assert_eq!(ints(d0, "hide_stroke"), [0, 0, 0, 1]);
    assert_eq!(ints(d0, "cyclic"), [1; 4]);
    assert!((gp::attr(d0, gp::GEOMETRY, "fill_color").unwrap().float::<4>(3).unwrap()[3] - 0.75).abs() < 1e-4);

    let d1 = drawing(strokes);
    assert_eq!(gp::counts(d1).unwrap().1, 3);
    assert_eq!(ints(d1, "start_cap"), [0, 1, 0]);
    assert_eq!(ints(d1, "end_cap"), [0, 1, 1]);
    let starts = gp::offsets(d1).unwrap();
    let radius = gp::attr(d1, gp::GEOMETRY, "radius").unwrap();
    let opacity = gp::attr(d1, gp::GEOMETRY, "opacity").unwrap();
    let color = gp::attr(d1, gp::GEOMETRY, "vertex_color").unwrap();
    assert!((radius.float::<1>(starts[0]).unwrap()[0] - 0.06).abs() < 1e-4);
    assert!((radius.float::<1>(starts[0] + 1).unwrap()[0] - 0.22).abs() < 1e-4);
    for (i, expected) in [1., 0.5, 0.15].into_iter().enumerate() {
        assert!((opacity.float::<1>(starts[1] + i).unwrap()[0] - expected).abs() < 1e-4);
    }
    assert_eq!(color.float(starts[2]), Some([1., 0., 0., 1.]));
    assert_eq!(color.float(starts[2] + 1), Some([0., 1., 0., 1.]));

    let star = blend.get(data.pointers("material_array").next().unwrap()).unwrap().follow("gp_style").unwrap();
    assert_eq!(star.int("stroke_style"), 0);
    assert_eq!(star.int("fill_style"), 0);
    assert!((star.floats::<4>("stroke_rgba")[0] - 0.95).abs() < 1e-4);
    assert!((star.floats::<4>("fill_rgba")[0] - 0.85).abs() < 1e-4);
    assert_eq!(star.int("flag") & 0x300, 0x300);
}

#[test]
fn lowers_strokes_fills_lights_and_3d_order() {
    for name in [
        "gp_strokes_fills.blend",
        "gp_lights.blend",
        "gp_3d_order.blend",
        "gp_noise.blend",
    ] {
        let mut engine = NativeEngine::open_at(fixture(name), Some(1)).unwrap();
        assert!(ink(&engine).iter().any(|p| p[3] > 0.), "{name}: no composited strokes or fills");
        let names: Vec<_> = engine.document().objects().filter(|o| o.ty == ObjectType::GreasePencil).map(|o| o.name).collect();
        assert!(!names.is_empty(), "{name}: expected GP object");
        for object in names {
            let object = engine.find(Kind::Object, &object).unwrap();
            let curve = engine.gp_convert_to(object, "CURVES", &mut Vec::new()).unwrap();
            assert!(engine.curves_point_count(curve).unwrap() > 0, "{name}: empty evaluated drawing");
        }
    }

    // Verify 3D stroke depth order flag.
    let b3d = open_blend("gp_3d_order.blend");
    let gp3d = b3d.ids("GP").next().unwrap();
    assert_ne!(gp3d.int("flag") & 4, 0);
}

#[test]
fn parses_and_evaluates_all_core_gp_modifiers() {
    let blend = open_blend("gp_modifiers.blend");
    let noise = open_blend("gp_noise.blend");
    let names: Vec<_> = [&blend, &noise].into_iter().flat_map(|file| {
        file.ids("OB").filter(|o| o.int("type") == 30).flat_map(|o| o.list("modifiers")).map(|m| m.ty())
    }).collect();
    for spec in ["Opacity", "Thick", "Offset", "Noise", "Subdiv", "Smooth", "Array", "Mirror", "Armature", "Lattice", "Tint", "Time"] {
        let expected = format!("GreasePencil{spec}ModifierData");
        assert!(names.contains(&expected.as_str()), "missing {expected} in {names:?}");
    }

    let mut engine = NativeEngine::open_at(fixture("gp_modifiers.blend"), Some(1)).unwrap();
    assert!(ink(&engine).iter().any(|p| p[3] > 0.));
    for ob_name in [
        "GP_MirrorThickTint",
        "GP_ArrayOffsetOpac",
        "GP_SubdivSmooth",
        "GP_Time",
        "GP_Lattice",
        "GP_Armature",
    ] {
        let object = engine.find(Kind::Object, ob_name).unwrap();
        let mut warnings = Vec::new();
        let curve = engine.gp_convert_to(object, "CURVES", &mut warnings).unwrap();
        assert!(warnings.is_empty(), "{ob_name}: {warnings:?}");
        assert!(engine.curves_point_count(curve).unwrap() > 0, "{ob_name}: empty evaluated drawing");
    }
}

#[test]
fn stock_noise_displaces_collinear_strokes_in_the_stroke_plane() {
    for (frame, sample) in [
        (1, [(0, -0.08308999, 0.07992273, 0.82254887), (5, 0.02181921, 0.08744458, 0.81149745)]),
        (3, [(0, 0.01830076, 0.05600512, 0.93153238), (5, 0.02566838, 0.03647469, 0.85604477)]),
    ] {
        let mut engine = NativeEngine::open_at(fixture("gp_noise.blend"), Some(frame)).unwrap();
        let object = engine.find(Kind::Object, "GP_Noise").unwrap();
        let mut warnings = Vec::new();
        let curve = engine.gp_convert_to(object, "CURVES", &mut warnings).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let xyz = engine.curves_attribute_get_floats(curve, "position", 3).unwrap();
        let radii = engine.curves_attribute_get_floats(curve, "radius", 1).unwrap();
        let opacity = engine.curves_attribute_get_floats(curve, "opacity", 1).unwrap();
        for (i, z, r, a) in sample {
            assert_eq!(xyz[3 * i + 1], 0., "frame {frame}, point {i}");
            assert!((xyz[3 * i + 2] - z).abs() < 1e-6, "frame {frame}, point {i}: {xyz:?}");
            assert!((radii[i] - r).abs() < 1e-6, "frame {frame}, point {i}: {radii:?}");
            assert!((opacity[i] - a).abs() < 1e-6, "frame {frame}, point {i}: {opacity:?}");
        }
    }
}

#[test]
fn animated_keyframes_blank_frames_and_held_frame_compositing() {
    let mut engine = NativeEngine::open_at(fixture("gp_animated.blend"), Some(1)).unwrap();
    let first = ink(&engine);
    assert!(first.iter().any(|p| p[3] > 0.), "frame 1 must draw");
    for f in [2, 3, 4] {
        engine.frame_set(f).unwrap();
        assert_eq!(ink(&engine), first, "frame {f} must hold the first drawing");
    }
    engine.frame_set(5).unwrap();
    let fifth = ink(&engine);
    assert!(fifth.iter().any(|p| p[3] > 0.));
    assert_ne!(fifth, first, "frame 5 switches to the triangle");
    engine.frame_set(8).unwrap();
    assert!(ink(&engine).iter().all(|p| p[3] == 0.), "frame 8 is a blank keyframe");
    engine.frame_set(10).unwrap();
    let tenth = ink(&engine);
    assert!(tenth.iter().any(|p| p[3] > 0.));
    assert_ne!(tenth, fifth, "frame 10 switches to the circle");
    assert_ne!(tenth, first, "the circle must not repeat the square");
}

#[test]
fn non_gp_scene_never_composites_ink() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/eval/eval.blend");
    let engine = NativeEngine::open_at(path, Some(1)).unwrap();
    assert!(!engine.has_grease_pencil_render());
    assert!(ink(&engine).iter().all(|p| *p == [0.; 4]));
}

#[test]
fn render_cycles_parity_when_requested() {
    let Ok(out_dir) = std::env::var("BA_GP_RENDER_OUT") else {
        return;
    };
    let worker = std::env::var("BA_CYCLES_WORKER")
        .map(PathBuf::from)
        .unwrap_or_else(|_| ba_core::cycles_live::discover_worker(&[]).expect("discover worker"));
    let device = std::env::var("BA_GP_DEVICE").unwrap_or_else(|_| "CPU".to_string());
    let out_dir = PathBuf::from(out_dir);
    std::fs::create_dir_all(&out_dir).unwrap();

    let jobs: &[(&str, u32, u32, u32, &[i32])] = &[
        ("gp_strokes_fills", 512, 512, 32, &[1]),
        ("gp_animated", 256, 256, 16, &[1, 3, 5, 8, 10]),
        ("gp_lights", 256, 256, 64, &[1]),
        ("gp_modifiers", 512, 512, 32, &[1]),
        ("gp_3d_order", 256, 256, 16, &[1]),
    ];

    for &(name, w, h, samples, frames) in jobs {
        let path = fixture(&format!("{name}.blend"));
        let mut engine = NativeEngine::open_at(&path, Some(frames[0])).unwrap();
        for &f in frames {
            engine.frame_set(f).unwrap();
            let cfg = LiveConfig::new(worker.clone(), w, h, vec![samples]).with_device(&device);
            let t0 = Instant::now();
            let out = engine
                .render_cycles_output(cfg, Duration::from_secs(120), |_| {})
                .unwrap_or_else(|e| panic!("render {name} f{f}: {e:#}"));
            let ms = t0.elapsed().as_millis();
            let png_path = out_dir.join(format!("{name}_f{f:02}_baku.png"));
            image::save_buffer(
                &png_path,
                &out.rgba,
                out.width,
                out.height,
                image::ColorType::Rgba8,
            )
            .unwrap();
            eprintln!("RENDERED {} ({ms} ms)", png_path.display());
        }
    }
}

use super::*;

#[test]
fn parity_gpencil_surface_projection_matches_blender_camera_rays() -> Result<()> {
    let spec = crate::dom::ResetSpec {
        factory: false,
        ..Default::default()
    };
    let mut engine = NativeEngine::from_bytes(&spec.encode()?)?;
    let eye = engine.create(Kind::Camera, "Camera")?;
    let cam = engine.create_object("Camera", Some(eye))?;
    engine.set_vec(cam, "location", &[0., 0., 6.])?;
    let scene = engine.active_scene()?;
    engine.set_ptr(scene, "camera", Some(cam))?;
    engine.mesh_upload(
        "Surface",
        &[-8., -8., -1., 8., -8., -1., 8., 8., -1., -8., 8., -1.],
        &[0, 1, 2, 3],
        &[4],
        false,
    )?;
    let data = engine.create(Kind::GreasePencil, "Project")?;
    let object = engine.create_object("Project", Some(data))?;
    let layer = engine.gp_add_node(data, "Ink", false, None, true)?;
    engine.gp_edit_frame(layer, "new", 1, 0, false)?;
    let drawing = engine.gp_frame_drawing(layer, 1)?.unwrap();
    let columns = json!({
        "position":["FLOAT_VECTOR","POINT",[[0,0,0.1],[0.4,0.09,0.1]]],
        "radius":["FLOAT","POINT",[0.014,0.029]],
        ".selection":["BOOLEAN","POINT",[false,true]],
        "curve_type":["INT8","CURVE",[1]],
    });
    engine.gp_define_drawing(drawing, &[0, 2], columns.as_object().unwrap(), 1.)?;
    engine.frame_set_subframe(3, 0.25)?;
    let camera = glam::Vec3::new(0., 0., 6.);
    engine.gp_reproject(
        object,
        data,
        json!({"type":"SURFACE","offset":0.03}).as_object().unwrap(),
        &GpView {
            view: glam::Mat4::from_translation(-camera),
            perspective: true,
            ray: &|p| {
                let direction = (p - camera).normalize();
                Some((camera + direction * 0.1, camera + direction * 1000.))
            },
        },
    )?;
    assert_eq!((engine.frame(), engine.subframe()), (3, 0.25));
    let out = engine.value(drawing)?;
    let positions = gp::attr(out, gp::GEOMETRY, "position").unwrap();
    assert_eq!(positions.float::<3>(0), Some([0., 0., 0.1]));
    let position = positions.float::<3>(1).unwrap();
    // Blender 5.3.1 scene.ray_cast, using the same headless camera and offset.
    for (actual, expected) in position
        .into_iter()
        .zip([0.47254732, 0.106323145, -0.9700726])
    {
        assert!(
            (actual - expected).abs() < 2e-6,
            "projected coordinate: {position:?}"
        );
    }
    let radius = gp::attr(out, gp::GEOMETRY, "radius")
        .unwrap()
        .float::<1>(1)
        .unwrap()[0];
    assert!((radius - 0.034259677).abs() < 2e-6);
    Ok(())
}

#[test]
fn parity_gpencil_fit_preserves_blender_control_positions_and_pressure() -> Result<()> {
    let mut engine = NativeEngine::new()?;
    let data = engine.create(Kind::GreasePencil, "Fitted")?;
    let layer = engine.gp_add_node(data, "Ink", false, None, true)?;
    engine.gp_edit_frame(layer, "new", 1, 0, false)?;
    let drawing = engine.gp_frame_drawing(layer, 1)?.unwrap();
    let columns = json!({
        "position":["FLOAT_VECTOR","POINT",[[0.,0.,0.1],[0.4,0.09,0.1],[0.8,0.36,0.1],[1.2,0.18,0.1],[1.6,0.18,0.1]]],
        "radius":["FLOAT","POINT",[0.014,0.029,0.044,0.059,0.074]],
        "curve_type":["INT8","CURVE",[1]],
    });
    engine.gp_define_drawing(drawing, &[0, 5], columns.as_object().unwrap(), 1.)?;
    let args = json!({"type":"BEZIER","threshold":0.021});
    engine.gp_edit_strokes(drawing, "convert_curve_type", args.as_object().unwrap())?;
    // Blender 5.3.1 refits these five input points to indices 0, 1, 3, 4.
    assert_eq!(engine.gp_offsets(drawing)?, [0, 4]);
    let value = engine.value(drawing)?;
    let position = gp::attr(value, gp::GEOMETRY, "position").unwrap();
    let radius = gp::attr(value, gp::GEOMETRY, "radius").unwrap();
    for (index, (expected, pressure)) in [
        [0., 0., 0.1],
        [0.4, 0.09, 0.1],
        [1.2, 0.18, 0.1],
        [1.6, 0.18, 0.1],
    ]
    .into_iter()
    .zip([0.014, 0.029, 0.059, 0.074])
    .enumerate()
    {
        assert!(
            position
                .float::<3>(index)
                .unwrap()
                .into_iter()
                .zip(expected)
                .all(|(x, y)| (x - y).abs() < 1e-6)
        );
        assert!((radius.float::<1>(index).unwrap()[0] - pressure).abs() < 1e-6);
    }
    Ok(())
}

#[test]
fn parity_gpencil_separate_selected_multiframe_preserves_held_source_key() -> Result<()> {
    let mut engine = NativeEngine::new()?;
    let data = engine.create(Kind::GreasePencil, "Timeline")?;
    let object = engine.create_object("Timeline", Some(data))?;
    let layer = engine.gp_add_node(data, "Ink", false, None, true)?;
    for frame in [1, 7] {
        engine.gp_edit_frame(layer, "new", frame, 0, false)?;
        let drawing = engine.gp_frame_drawing(layer, frame)?.unwrap();
        let columns = json!({
            "position":["FLOAT_VECTOR","POINT",[[0,0,frame],[1,0,frame],[2,0,frame]]],
            "curve_type":["INT8","CURVE",[1]],
            ".selection":["BOOLEAN","POINT",[false,true,false]],
        });
        engine.gp_define_drawing(drawing, &[0, 3], columns.as_object().unwrap(), 1.)?;
    }
    let scene = engine.active_scene()?;
    let settings = engine.value(scene)?.ptr("toolsettings");
    engine.edit(|e| e.int(Key::data(scene.old(), settings), "gpencil_flags", 1))?;
    engine.gp_set_frame(layer, 7, "select", &json!(true))?;
    engine.frame_set(3)?;
    assert!(engine.gp_separate_object(object, "SELECTED")?);
    assert_eq!(engine.gp_frames(layer)?, [1, 7]);
    let separated = engine
        .items(Kind::Object)
        .into_iter()
        .find(|&o| engine.value(o).unwrap().id_name() == "Timeline.001")
        .unwrap();
    let target = engine.ptr(separated, "data")?.unwrap();
    let copy = engine.gp_nodes(target, None, gp::LAYER)?[0];
    // Stock inserts a new key at the current frame for the held drawing.
    assert_eq!(engine.gp_frames(copy)?, [3, 7]);
    for (source, target) in [(1, 3), (7, 7)] {
        let d = engine.gp_frame_drawing(layer, source)?.unwrap();
        assert_eq!(engine.gp_offsets(d)?, [0, 1, 2]);
        let d = engine.gp_frame_drawing(copy, target)?.unwrap();
        assert_eq!(engine.gp_offsets(d)?, [0, 1]);
        let position = gp::attr(engine.value(d)?, gp::GEOMETRY, "position").unwrap();
        assert_eq!(position.float::<3>(0), Some([1., 0., source as f32]));
    }
    Ok(())
}

#[test]
fn parity_gpencil_shader_effects_preserve_stock_fields() -> Result<()> {
    let mut e = NativeEngine::new()?;
    let id = e.create(Kind::GreasePencil, "Effects")?;
    let object = e.create_object("Effects", Some(id))?;
    let rim = e.gp_add_effect(object, "Light", "FX_RIM")?;
    let glow = e.gp_add_effect(object, "Light", "FX_GLOW")?;
    assert_eq!(e.gp_get(rim, "offset")?, json!([50, -100]));
    assert_eq!(e.gp_get(rim, "mode")?, json!("OVERLAY"));
    assert_eq!(e.gp_get(glow, "name")?, json!("Light.001"));
    e.gp_set(rim, "offset", &json!([-120, 300]))?;
    e.gp_set(glow, "opacity", &json!(0.75))?;
    e.gp_set(glow, "glow_color", &json!([0.5, 1., 0.25]))?;
    assert_eq!(
        e.value(glow)?.floats::<4>("glow_color"),
        [0.5, 1., 0.25, 0.75]
    );
    e.gp_remove_effect(object, rim)?;
    assert_eq!(e.gp_effects(object)?, [glow]);
    assert_eq!(e.gp_get(glow, "type")?, json!("FX_GLOW"));
    e.gp_clear_effects(object)?;
    assert_eq!(e.value(object)?.ptr("shader_fx.last"), 0);
    Ok(())
}

#[test]
fn parity_gpencil_frame_hold_copy_and_stock_defaults() -> Result<()> {
    let mut e = NativeEngine::new()?;
    let id = e.create(Kind::GreasePencil, "Ink")?;
    let ob = e.create_object("Ink", Some(id))?;
    assert_eq!(e.value(ob)?.int("type"), 30);
    let m = e.create(Kind::Material, "Ink")?;
    e.gp_material_init(m)?;
    e.gp_edit_material(id, "append", Some(m), 0)?;
    let m = e.gp_ptr_get(m, "grease_pencil")?.unwrap();
    for (p, expected) in [
        ("color", json!([0.0, 0.0, 0.0, 1.0])),
        ("show_stroke", json!(false)),
        ("mix_factor", json!(0.5)),
        ("mode", json!("LINE")),
    ] {
        assert_eq!(e.gp_get(m, p)?, expected);
    }
    let group = e.gp_add_node(id, "Group", true, None, false)?;
    let layer = e.gp_add_node(id, "Front", false, Some(group), true)?;
    let mask = e.gp_add_node(id, "Mask", false, None, false)?;
    let mask_record = e.gp_add_mask(layer, mask)?;
    e.gp_set(mask_record, "invert", &json!(true))?;
    e.gp_set(mask, "name", &json!("Matte"))?;
    assert_eq!(e.gp_get(mask_record, "name")?, json!("Matte"));
    e.gp_set(layer, "pass_index", &json!(9))?;
    e.gp_move_node(mask, "BOTTOM", None)?;
    assert_eq!(e.gp_get(layer, "pass_index")?, json!(9));
    assert_eq!(e.gp_get(mask, "pass_index")?, json!(0));
    assert_eq!(e.gp_get(layer, "opacity")?, json!(1.0));
    assert_eq!(e.gp_get(layer, "use_lights")?, json!(true));
    assert_eq!(e.gp_get(layer, "use_masks")?, json!(false));
    e.gp_edit_frame(layer, "new", 1, 0, false)?;
    let d = e.gp_frame_drawing(layer, 1)?.unwrap();
    e.gp_strokes(d, "add", &[4, 2], None)?;
    assert_eq!(e.gp_offsets(d)?, [0, 4, 6]);
    assert_eq!(e.gp_element(d, Some(4), "curve_type", 0)?, json!(1));
    assert_eq!(e.gp_element(d, Some(0), "radius", 0)?, json!(0.01));
    assert_eq!(e.gp_element(d, Some(0), "opacity", 0)?, json!(1.0));
    e.gp_set_element(d, Some(0), "position", 0, &json!([1, 2, 3]))?;
    e.gp_set_element(d, Some(4), "fill_id", 0, &json!(3))?;
    e.gp_edit_frame(layer, "copy", 1, 8, false)?;
    e.gp_set_element(d, Some(0), "position", 0, &json!([9, 8, 7]))?;
    let other = e.gp_frame_drawing(layer, 8)?.unwrap();
    assert_eq!(
        e.gp_element(other, Some(0), "position", 0)?,
        json!([1.0, 2.0, 3.0])
    );
    let holds = [-1, 1, 4, 8, 10].map(|f| e.gp_frame_at(layer, f).unwrap());
    assert_eq!(holds, [None, Some(1), Some(1), Some(8), Some(8)]);
    e.gp_strokes(other, "resize", &[4], Some(&[1]))?;
    assert_eq!(e.gp_offsets(other)?, [0, 4, 8]);
    assert_eq!(e.gp_element(other, Some(4), "fill_id", 0)?, json!(3));
    e.gp_strokes(other, "remove", &[], Some(&[0]))?;
    assert_eq!(e.gp_offsets(other)?, [0, 4]);
    assert_eq!(e.gp_element(other, Some(4), "fill_id", 0)?, json!(0));
    Ok(())
}

#[test]
fn parity_gpencil_workbench_matches_blender_hole_and_fill_pixels() -> Result<()> {
    let spec = crate::dom::ResetSpec {
        factory: false,
        ..Default::default()
    };
    let mut e = NativeEngine::from_bytes(&spec.encode()?)?;
    let camera = e.create(Kind::Camera, "Camera")?;
    let eye = e.create_object("Camera", Some(camera))?;
    e.set_ptr(e.active_scene()?, "camera", Some(eye))?;
    e.set_vec(eye, "location", &[0., 0., 5.])?;
    e.set_str(camera, "type", "ORTHO")?;
    e.set_f64(camera, "ortho_scale", 4.)?;
    let id = e.create(Kind::GreasePencil, "Ink")?;
    e.create_object("Ink", Some(id))?;
    let m = e.create(Kind::Material, "Ink")?;
    e.gp_material_init(m)?;
    e.gp_edit_material(id, "append", Some(m), 0)?;
    let style = e.gp_ptr_get(m, "grease_pencil")?.unwrap();
    e.gp_set(style, "color", &json!([0., 0., 0., 0.]))?;
    e.gp_set(style, "fill_color", &json!([0.6, 0.2, 0.1, 1.]))?;
    let l = e.gp_add_node(id, "Ink", false, None, true)?;
    e.gp_set(l, "use_lights", &json!(false))?;
    e.gp_edit_frame(l, "new", 1, 0, false)?;
    let d = e.gp_frame_drawing(l, 1)?.unwrap();
    let cols = json!({
        "position":["FLOAT_VECTOR","POINT",[
            [-1.5,-1.5,0.],[1.5,-1.5,0.],[1.5,1.5,0.],[-1.5,1.5,0.],
            [-0.5,-0.5,0.],[0.5,-0.5,0.],[0.5,0.5,0.],[-0.5,0.5,0.]
        ]],
        "cyclic":["BOOLEAN","CURVE",[true,true]],
        "curve_type":["INT8","CURVE",[1,1]],
        "fill_id":["INT","CURVE",[1,1]],
    });
    e.gp_define_drawing(d, &[0, 4, 8], cols.as_object().unwrap(), 1.)?;
    let out = e.render_preview_output(crate::preview_raster::Settings {
        width: 64,
        height: 64,
        background: [0; 4],
        ..Default::default()
    })?;
    // Blender 5.3.1 BLENDER_WORKBENCH with the same orthographic scene.
    for ((x, y), rgba) in [
        ((31, 31), [0, 0, 0, 0]),
        ((10, 10), [203, 124, 89, 255]),
        ((2, 2), [0, 0, 0, 0]),
        ((15, 32), [203, 124, 89, 255]),
        ((49, 32), [203, 124, 89, 255]),
    ] {
        let i = 4 * (64 * y + x);
        assert_eq!(out.rgba[i..i + 4], rgba, "pixel ({x}, {y})");
    }
    Ok(())
}

#[test]
fn parity_gpencil_convert_evaluated_attributes_and_weights() -> Result<()> {
    let mut e = NativeEngine::new()?;
    let id = e.create(Kind::GreasePencil, "Source")?;
    let ob = e.create_object("Source", Some(id))?;
    let l = e.gp_add_node(id, "Layer", false, None, true)?;
    e.gp_set(l, "translation", &json!([2., 0., 0.]))?;
    e.gp_edit_frame(l, "new", 1, 0, false)?;
    let d = e.gp_frame_drawing(l, 1)?.unwrap();
    let cols = json!({
        "position":["FLOAT_VECTOR","POINT",[[0.,0.,0.],[1.,0.,0.],[1.,1.,0.]]],
        "curve_type":["INT8","CURVE",[0]],"resolution":["INT","CURVE",[2]],
        "pressure":["FLOAT","POINT",[0.,0.5,1.]],"source_tag":["INT","CURVE",[7]],
    });
    e.gp_define_drawing(d, &[0, 3], cols.as_object().unwrap(), 1.)?;
    e.edit(|e| {
        grease_pencil_weights::store(
            e,
            d.key,
            false,
            &["Bone"],
            &[vec![], vec![(0, 0.5)], vec![(0, 1.)]],
        )
    })?;
    let mesh = e.gp_convert_to(ob, "MESH", &mut Vec::new())?;
    let geo = e.mesh_read_geometry(mesh)?;
    let v = e.value(mesh)?;
    let pos = gp::attr(v, "attribute_storage", "position").unwrap();
    let pressure = gp::attr(v, "attribute_storage", "pressure").unwrap();
    let tag = gp::attr(v, "attribute_storage", "source_tag").unwrap();
    assert_eq!(geo.positions.len(), 5);
    assert_eq!(geo.edges.len(), 4);
    assert_eq!(pos.float(1), Some([2.5, -0.0625, 0.]));
    assert_eq!(pressure.float(1), Some([0.21875]));
    assert_eq!(
        (0..5).map(|i| tag.int(i).unwrap()).collect::<Vec<_>>(),
        vec![7; 5]
    );
    assert_eq!(grease_pencil_weights::names(v, true), ["Bone"]);
    assert_eq!(
        grease_pencil_weights::read(v, true, 5, 1)[1],
        vec![(0, 0.21875)]
    );
    let curves = e.gp_convert_to(ob, "CURVES", &mut Vec::new())?;
    let v = e.value(curves)?;
    assert_eq!(
        gp::attr(v, gp::GEOMETRY, "position").unwrap().float(1),
        Some([1., 0., 0.])
    );
    assert_eq!(
        gp::attr(v, gp::GEOMETRY, "source_tag").unwrap().int(0),
        Some(7)
    );
    assert_eq!(
        grease_pencil_weights::read(v, false, 3, 1)[1],
        vec![(0, 0.5)]
    );
    Ok(())
}

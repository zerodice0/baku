use super::*;

#[test]
fn parity_vse_empty_scene_copy_keeps_settings_without_copying_contents() {
    let mut b = Bench::new();
    let result = b.result(r#"
        const original = C.scene;
        original.render.resolution_x = 777;
        original.tool_settings.use_snap = true;
        const window = C.window;
        const area = Array.from(window.screen.areas).find(a => a.type === 'VIEW_3D');
        area.type = 'SEQUENCE_EDITOR';
        const region = Array.from(area.regions).find(r => r.type === 'WINDOW');
        C.temp_override({window, area, region, sequencer_scene: original}, () => {
            bpy.ops.sequencer.scene_strip_add_new({type:'EMPTY', move_strips_after_add:false});
        });
        const stripScene = original.sequence_editor.active_strip.scene;
        bpy.ops.scene.new({type:'EMPTY'});
        const active = C.scene;
        active.tool_settings.use_snap = false;
        return [active !== original, stripScene !== active, original.objects.length > 0,
                active.objects.length, stripScene.objects.length, active.render.resolution_x,
                stripScene.render.resolution_x, original.tool_settings.use_snap,
                stripScene.tool_settings.use_snap, active.sequence_editor];
    "#);
    assert_eq!(result, json!([true, true, true, 0, 0, 777, 777, true, true, null]));
}

#[test]
fn parity_vse_gap_insert_moves_meta_children_and_effect_ranges_but_not_locked_markers() {
    let mut b = Bench::new();
    let result = b.result(r#"
        const s = C.scene, e = s.sequence_editor_create();
        const a = e.strips.new_effect('Past', 'COLOR', 1, 1, {length:16});
        const meta = e.strips.new_meta('Meta', 2, 7);
        const b = meta.strips.new_effect('Child', 'COLOR', 1, 7, {length:16});
        const cross = e.strips.new_effect('Cross', 'CROSS', 3, 7, {input1:a,input2:meta});
        const marker = s.timeline_markers.new('Future', {frame:10});
        s.frame_set(6);
        s.tool_settings.lock_markers = true;
        const window = C.window;
        const area = Array.from(window.screen.areas).find(a => a.type === 'VIEW_3D');
        area.type = 'SEQUENCE_EDITOR';
        const region = Array.from(area.regions).find(r => r.type === 'WINDOW');
        const gap = () => C.temp_override({window, area, region, sequencer_scene:s}, () =>
            bpy.ops.sequencer.gap_insert({frames:3}));
        gap();
        const locked = [a.left_handle, meta.left_handle, b.left_handle, cross.left_handle, marker.frame];
        s.tool_settings.lock_markers = false;
        gap();
        return [locked, a.left_handle, meta.left_handle, b.left_handle, cross.left_handle, marker.frame];
    "#);
    assert_eq!(result, json!([[1, 10, 10, 10, 10], 1, 13, 13, 13, 13]));
}

#[test]
fn parity_vse_bpy_roundtrip_effect_inputs_and_removal() {
    let mut b = Bench::new();
    let result=b.result(r#"
      const s=C.scene;
      const e=s.sequence_editor_create();
      const a=e.strips.new_effect('first','COLOR',1,1,{length:48});
      const b=e.strips.new_effect('next','COLOR',2,25,{length:24});
      const blend=e.strips.new_effect('transition','CROSS',3,25,{input1:a,input2:b});
      a.color=[0.25,0.5,1.0];
      e.active_strip=blend;
      const meta=e.strips.new_meta('meta',4,12);
      const text=meta.strips.new_effect('title','TEXT',1,12,{length:12});
      text.text='Blender ✓'; text.use_shadow=true;
      const adj=meta.strips.new_effect('grade','ADJUSTMENT',2,12,{length:12});
      const md=adj.modifiers.new('Balance','COLOR_BALANCE'); md.color_balance.gain=[0.5,1,1.5];
      return [a.name, a.color.toArray(), e.active_strip === blend, blend.input_1 === a, blend.left_handle, blend.right_handle, text.text, text.use_shadow, md.color_balance.gain.toArray(), e.strips_all['title'] === text];
    "#);
    assert_eq!(
        result,
        json!([
            "first",
            [0.25, 0.5, 1],
            true,
            true,
            25,
            49,
            "Blender ✓",
            true,
            [0.5, 1, 1.5],
            true
        ])
    );
    b.engine = NativeEngine::from_bytes(b.engine.exact_save()).unwrap();
    assert_eq!(
        b.result(
            r#"
      const e=C.scene.sequence_editor;
      const m=e.strips.get('meta');
      const s=e.strips.get('next');
      e.strips.remove(s);
      return [m.strips['title'].text,e.active_strip,e.strips.get('transition'),e.strips_all.length];
    "#
        ),
        json!(["Blender ✓", null, null, 4])
    );
}

#[test]
fn parity_vse_bpy_authors_mask_geometry_and_id_references() {
    let mut b = Bench::new();
    b.result(
        r#"
      const e=C.scene.sequence_editor_create();
      const m=D.masks.new('Cutout'); m.frame_start=1; m.frame_end=12;
      const layer=m.layers.new({name:'Polygon'}); layer.falloff='LINEAR';
      const spline=layer.splines.new(); spline.points.add(4);
      spline.points.remove(spline.points[4]); spline.use_cyclic=true;
      [[.22,.28],[.25,.72],[.72,.77],[.79,.35]].forEach((co,i)=>{
        const p=spline.points[i]; p.handle_type='VECTOR'; p.co=co; p.weight=.035;
      });
      const open=m.layers.new('Stroke').splines.new();
      open.points.add(1); open.use_fill=false;
      open.points[0].co=[.2,.43]; open.points[0].handle_type='FREE'; open.points[0].handle_right=[.39,.7];
      open.points[1].co=[.79,.5]; open.points[1].handle_type='AUTO'; open.points[1].weight=.025;
      const shape=e.strips.new_mask('Mask strip',m,1,1);
      const solid=e.strips.new_effect('Masked solid','COLOR',2,13,{length:12});
      const mod=solid.modifiers.new('Cut','MASK'); mod.input_mask_type='ID'; mod.input_mask_id=m;
    "#,
    );
    if let Some(path) = std::env::var_os("BAKU_VSE_REFERENCE") {
        std::fs::write(
            std::path::PathBuf::from(path).join("authored-mask.blend"),
            b.engine.exact_save(),
        )
        .unwrap();
    }
    b.engine = NativeEngine::from_bytes(b.engine.exact_save()).unwrap();
    assert_eq!(
        b.result(
            r#"
      const m=D.masks.get('Cutout');
      const e=C.scene.sequence_editor;
      const layer=m.layers.get('Polygon');
      const spline=layer.splines[0], a=spline.points[0], b=spline.points[1];
      return [
        e.strips['Mask strip'].mask===m, e.strips['Masked solid'].modifiers[0].input_mask_id===m,
        m.frame_end,layer.falloff,spline.use_cyclic,spline.points.length,
        a.handle_type,Math.round(b.weight*1000),b.co.map(v=>Math.round(v*100)),
        a.handle_right.map(v=>Math.round(v*1000)),
        m.layers.get('Stroke').splines[0].use_fill,
        m.layers.get('Stroke').splines[0].points[1].handle_type,
      ];
    "#
        ),
        json!([
            true,
            true,
            12,
            "LINEAR",
            true,
            4,
            "VECTOR",
            35,
            [25, 72],
            [230, 427],
            false,
            "AUTO"
        ])
    );
}

#[test]
fn parity_vse_fades_use_scene_action_and_file_scripts_cannot_load_media() {
    let mut b = Bench::new();
    let result = b.result(
        r#"
      const s=C.scene; const e=s.sequence_editor_create();
      const t=e.strips.new_effect({name:'A',type:'TEXT',channel:1,frame_start:1,length:24});
      t.blend_alpha=0.0;t.keyframe_insert('blend_alpha',{frame:1});
      t.blend_alpha=1.0;t.keyframe_insert('blend_alpha',{frame:13});
      s.frame_set(7);
      return [s.animation_data.action !== null,t.blend_alpha,t.path_from_id('blend_alpha')];
    "#,
    );
    assert_eq!(
        result,
        json!([true, 0.5, "sequence_editor.strips_all[\"A\"].blend_alpha"])
    );
    b.result(r#"D.texts.new('blocked').from_string("return C.scene.sequence_editor.strips.new_image('x','/must-not-open.png',1,1);");"#);
    assert!(
        b.request(json!({"text":"blocked"}))
            .unwrap_err()
            .message
            .contains("Strips.new_image")
    );
}

#[test]
#[ignore = "requires stock Blender 5.3.1 reference.py outputs in the Wave 2 sequencer lane"]
fn parity_vse_reference_48() {
    let folder = PathBuf::from(
        std::env::var_os("BAKU_VSE_REFERENCE")
            .expect("set BAKU_VSE_REFERENCE to the stock Blender fixture directory"),
    );
    let script = std::fs::read_to_string(folder.join("author.js")).unwrap();
    let mut b = Bench::new();
    let tracks = b.result(&format!(
        "const folder={};\n{script}",
        serde_json::to_string(folder.to_str().unwrap()).unwrap()
    ));
    assert_eq!(tracks.as_array().unwrap().len(), 10);
    std::fs::write(folder.join("baku48.blend"), b.engine.exact_save()).unwrap();
    let mut state = crate::SessionState::new("vse-parity");
    let registry = ba_spec::SpecRegistry::load_all();
    let mut ctx = crate::CommandContext {
        engine: &mut b.engine,
        state: &mut state,
        config: &mut b.config,
        registry: &registry,
        registered_commands: &[],
    };
    let mut differences = Vec::new();
    for frame in [1, 12, 24, 36, 48] {
        let path = folder.join(format!("baku-{frame}.png"));
        let result = crate::handlers::render::handle_frame(
            &mut ctx,
            &json!({"path":path,"frame":frame,"width":96,"height":64,"attach":"none"}),
        )
        .unwrap();
        let actual = image::open(path).unwrap().into_rgb8();
        let expected = image::open(folder.join(format!("stock-{frame}.png")))
            .unwrap()
            .into_rgb8();
        assert_eq!(actual.dimensions(), expected.dimensions());
        let mean = (actual
            .as_raw()
            .iter()
            .zip(expected.as_raw())
            .map(|(a, b)| a.abs_diff(*b) as f64)
            .sum::<f64>())
            / actual.as_raw().len() as f64;
        eprintln!(
            "frame {frame}: {mean:.5}/255; warnings={}",
            result["warnings"]
        );
        differences.push((frame, mean));
    }
    crate::handlers::render::handle_sequence(
        &mut ctx,
        &json!({
            "out_dir":folder.join("baku-sequence"),"frame_start":1,"frame_end":48,
            "width":96,"height":64,"encode_mp4":folder.join("baku48.mp4"),
        }),
    )
    .unwrap();
    let audio = ba_edit::decode_audio_48k_stereo(&folder.join("baku48.mp4")).unwrap();
    let reference =
        ba_edit::decode_audio_48k_stereo(&folder.join("stock-movie-0001-0048.mp4")).unwrap();
    let mut db = Vec::new();
    for (v, r) in audio.chunks_exact(9600).zip(reference.chunks_exact(9600)) {
        let energy = |f: &[f32]| f.iter().map(|&a| f64::from(a) * f64::from(a)).sum::<f64>();
        db.push(10.0 * (energy(v) / energy(r)).log10());
    }
    eprintln!("0.1 s RMS bins (dB): {db:?}");
    assert!(db.iter().all(|&v| v.abs() <= 0.5), "audio RMS: {db:?}");
    for (i, mean) in differences {
        assert!(
            mean < if i >= 36 { 4.0 } else { 2.0 },
            "frame {i}: {mean}/255"
        );
    }
}

use super::*;

#[cfg(feature = "script")]
#[test]
#[ignore = "requires Blender 5.3.1 curve_feather.py outputs"]
fn parity_vse_script_curves_and_mask_feather() {
    use crate::native_script_ops::{NoCommands, Session, handle_run};
    use serde_json::json;

    let dir = PathBuf::from(std::env::var_os("BAKU_VSE_REFERENCE").unwrap()).join("curve-feather");
    let mut engine = NativeEngine::open(&dir.join("fixture.blend")).unwrap();
    let config = Default::default();
    let mut commands = NoCommands::new(&dir, &config);
    let mut session = Session {
        engine: &mut engine,
        config: &config,
        scratch_dir: &dir,
        command_count: 1,
        commands: &mut commands,
        cancel: None,
    };
    let result = handle_run(&mut session, &json!({"code":r#"
        const e = C.scene.sequence_editor;
        const replace = (name, type) => {
            const strip = e.strips[name];
            strip.modifiers.remove(strip.modifiers[0]);
            return strip.modifiers.new(name, type);
        };
        const rgb = replace('RGB','CURVES').curve_mapping;
        rgb.initialize();
        rgb.extend = 'HORIZONTAL';
        const rp = rgb.curves[3].points;
        const x = rp.new(.3,.67);
        x.location = [.41,.72]; x.handle_type = 'VECTOR';
        rp.remove(rp.new(.9,.9)); rgb.update(); rgb.initialize();
        const hue = replace('Hue','HUE_CORRECT').curve_mapping;
        hue.initialize();
        hue.curves[0].points[5].location = [.625,.68];
        const hp = hue.curves[1].points;
        hp[2].location = [.28,.18]; hp[2].handle_type = 'VECTOR';
        hp[6].location = [.73,.85];
        hue.update(); hue.initialize();
        const eq = replace('Tone','SOUND_EQUALIZER');
        const mapping = eq.graphics[0].curve_mapping;
        mapping.initialize();
        const ep = mapping.curves[0].points;
        ep.new(440,-9).location = [480,-10];
        ep.new(2000,5).handle_type = 'VECTOR';
        ep.remove(ep.new(8000,2)); mapping.update();
        const band = eq.new_graphic({min_freq:80,max_freq:200}).curve_mapping;
        band.initialize();
        return [rp.length,rp[1].handle_type,hp.length,ep.length,ep[1].handle_type,eq.graphics.length,band.curves[0].points.length];
    "#})).unwrap();
    assert_eq!(
        result["result"],
        json!([3, "VECTOR", 8, 4, "AUTO_CLAMPED", 2, 2])
    );
    let file = dir.join("authored-curves.blend");
    std::fs::write(&file, engine.exact_save()).unwrap();
    engine = NativeEngine::open(&file).unwrap();

    let cases: Vec<(String, i32)> =
        serde_json::from_slice(&std::fs::read(dir.join("cases.json")).unwrap()).unwrap();
    let stock = |case: &str| {
        image::open(dir.join(format!("{case}.png")))
            .unwrap()
            .into_rgb8()
    };
    let difference = |a: &[u8], b: &[u8]| {
        assert_eq!(a.len(), b.len());
        a.iter()
            .zip(b)
            .map(|(x, y)| f64::from(x.abs_diff(*y)))
            .sum::<f64>()
            / a.len() as f64
    };
    let mut pair = Vec::new();
    for label in ["LOOP", "OPEN"] {
        let mean = difference(
            stock(&format!("{label}_ON")).as_raw(),
            stock(&format!("{label}_OFF")).as_raw(),
        );
        assert!(
            mean > 0.05,
            "stock fixture is insensitive to {label} self-intersection: {mean}"
        );
        pair.push(json!({"kind":label,"stock_on_off":mean}));
    }
    let mut images = Vec::new();
    for (case, frame) in cases {
        let output =
            native_render_one(&mut engine, None, Some(frame), 96, 64, 100, 1, None).unwrap();
        let actual = output
            .rgba
            .chunks_exact(4)
            .flat_map(|p| p[..3].iter().copied())
            .collect::<Vec<_>>();
        image::save_buffer(
            dir.join(format!("baku-{case}.png")),
            &actual,
            96,
            64,
            image::ColorType::Rgb8,
        )
        .unwrap();
        let mean = difference(&actual, stock(&case).as_raw());
        eprintln!("{case}: {mean:.6}/255");
        images.push(json!({"name":case,"mean":mean}));
    }

    let frames: Vec<i32> = (181..229).collect();
    let actual = super::sound::mix(&engine, &frames, (24, 1.), 96_000)
        .unwrap()
        .unwrap();
    let expected = ba_edit::decode_audio_48k_stereo(&dir.join("EQ.wav")).unwrap();
    let energy = |f: &[f32]| f.iter().map(|&a| f64::from(a).powi(2)).sum::<f64>();
    let db = actual
        .chunks_exact(9600)
        .zip(expected.chunks_exact(9600))
        .filter_map(|(a, b)| (energy(b) > 0.001).then(|| 10. * (energy(a) / energy(b)).log10()))
        .collect::<Vec<_>>();
    let max_db = db.iter().map(|a| a.abs()).fold(0., f64::max);
    eprintln!("edited EQ: {max_db:.6} dB in 100 ms windows");
    std::fs::write(
        dir.join("baku-EQ.f32"),
        actual
            .iter()
            .flat_map(|x| x.to_le_bytes())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let results = json!({"images":images,"loop_toggle":pair,"eq_max_db":max_db,"eq_db_windows":db});
    std::fs::write(
        dir.join("measurement.json"),
        serde_json::to_vec_pretty(&results).unwrap(),
    )
    .unwrap();
    assert!(
        images.iter().all(|v| v["mean"].as_f64().unwrap() < 1.),
        "{results}"
    );
    assert!(db.len() >= 18 && max_db < 0.05, "{results}");
}

#[test]
#[ignore = "requires the Blender 5.3.1 contact fixture and a Cycles worker"]
fn parity_vse_reference_contact() {
    use serde_json::json;
    let dir = PathBuf::from(std::env::var_os("BAKU_VSE_REFERENCE").unwrap()).join("contact");
    let mut engine = NativeEngine::open(&dir.join("contact.blend")).unwrap();
    let mut state = crate::SessionState::new("vse-contact");
    let registry = ba_spec::SpecRegistry::load_all();
    let mut config = Default::default();
    let mut ctx = crate::CommandContext {
        engine: &mut engine,
        state: &mut state,
        config: &mut config,
        registry: &registry,
        registered_commands: &[],
    };
    let cases: Vec<(String, i32)> =
        serde_json::from_slice(&std::fs::read(dir.join("cases.json")).unwrap()).unwrap();
    let mut measured = Vec::new();
    for (name, frame) in cases {
        let path = dir.join(format!("baku-{name}.png"));
        let result = crate::handlers::render::handle_frame(
            &mut ctx,
            &json!({"path":path,"frame":frame,"width":96,"height":64,"samples":1,"device":"CPU","attach":"none"}),
        );
        match result {
            Ok(result) => {
                let actual = image::open(path).unwrap().into_rgb8();
                let expected = image::open(dir.join(format!("{name}.png")))
                    .unwrap()
                    .into_rgb8();
                assert_eq!(actual.dimensions(), expected.dimensions());
                let mean = actual
                    .as_raw()
                    .iter()
                    .zip(expected.as_raw())
                    .map(|(a, b)| f64::from(a.abs_diff(*b)))
                    .sum::<f64>()
                    / actual.as_raw().len() as f64;
                eprintln!("{name}: {mean:.5}/255; warnings={}", result["warnings"]);
                measured.push(json!({"name":name,"mean":mean,"warnings":result["warnings"]}));
            }
            Err(e) => {
                eprintln!("{name}: {}", e.message);
                measured.push(json!({"name":name,"error":e.message}));
            }
        }
    }
    std::fs::write(
        dir.join("measurement.json"),
        serde_json::to_vec_pretty(&measured).unwrap(),
    )
    .unwrap();
    assert!(
        measured.iter().all(|m| m.get("error").is_none()
            && m["mean"]
                .as_f64()
                .is_some_and(|d| { d < if m["name"] == "TEXT" { 4.0 } else { 2.0 } })),
        "contact metrics: {}",
        json!(measured)
    );
}
#[test]
#[ignore = "requires Blender 5.3.1 audio.py reference files"]
fn parity_vse_reference_audio_and_speed_transition() {
    let dir = PathBuf::from(std::env::var_os("BAKU_VSE_REFERENCE").unwrap()).join("audio");
    let mut engine = NativeEngine::open(&dir.join("audio.blend")).unwrap();
    let cases: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("cases.json")).unwrap()).unwrap();
    let mut audio = Vec::new();
    let mut video = Vec::new();
    let rms = |pcm: &[f32]| {
        (pcm.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / pcm.len() as f64).sqrt()
    };
    let freq = |pcm: &[f32], lo: usize, hi: usize| {
        (lo..=hi)
            .max_by(|&a, &b| {
                let power = |f| {
                    let c = 2. * (std::f64::consts::TAU * f as f64 / 48_000.).cos();
                    let [a, b] = pcm
                        .iter()
                        .step_by(2)
                        .fold([0., 0.], |[a, b], &x| [f64::from(x) + c * a - b, a]);
                    a * a + b * b - c * a * b
                };
                power(a).total_cmp(&power(b))
            })
            .unwrap()
    };
    for case in cases["audio"].as_array().unwrap() {
        let name = case[0].as_str().unwrap();
        let start = case[1].as_i64().unwrap() as i32;
        let n = case[2].as_i64().unwrap() as i32;
        let frames: Vec<_> = (start..start + n).collect();
        let expected = ba_edit::decode_audio_48k_stereo(&dir.join(format!("{name}.wav"))).unwrap();
        let actual = super::sound::mix(&engine, &frames, (24, 1.), n as usize * 2000)
            .unwrap()
            .unwrap_or_else(|| vec![0.; n as usize * 4000]);
        std::fs::write(
            dir.join(format!("{name}.f32")),
            actual
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let windows = actual
            .chunks_exact(9600)
            .zip(expected.chunks_exact(9600))
            .filter_map(|(a, b)| {
                let [a, b] = [rms(a), rms(b)];
                (b > 0.001).then(|| 20. * (a.max(1e-9) / b).log10())
            })
            .collect::<Vec<_>>();
        assert!(!windows.is_empty(), "stock WAV for {name} is silent");
        let max_db = windows.iter().map(|d| d.abs()).fold(0., f64::max);
        let pitches = matches!(name, "RETIME" | "PITCH").then(|| {
            let range = 48000..96000;
            let [lo, hi] = if name == "PITCH" {
                [480, 720]
            } else {
                [400, 600]
            };
            [
                freq(&actual[range.clone()], lo, hi),
                freq(&expected[range], lo, hi),
            ]
        });
        eprintln!("{name}: {max_db:.5} dB, {pitches:?} Hz; windows: {windows:?}");
        audio.push(json!({"name":name,"db":max_db,"db_windows":windows,"frequency_hz":pitches}));
    }
    let compare = |e: &mut NativeEngine, frame: i32| {
        let output = native_render_one(e, None, Some(frame), 96, 64, 100, 1, None).unwrap();
        let expected = image::open(dir.join(format!("retime-{frame}.png")))
            .unwrap()
            .into_rgb8();
        output
            .rgba
            .chunks_exact(4)
            .zip(expected.as_raw().chunks_exact(3))
            .map(|(a, b)| {
                a.iter()
                    .zip(b)
                    .map(|(a, b)| f64::from(a.abs_diff(*b)))
                    .sum::<f64>()
            })
            .sum::<f64>()
            / expected.as_raw().len() as f64
    };
    let frames = cases["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_i64().unwrap() as i32)
        .collect::<Vec<_>>();
    let scene = engine.active_scene().unwrap();
    let editor = engine.ptr(scene, "ed").unwrap().unwrap();
    let strip = engine
        .collection_items(editor, "strips")
        .unwrap()
        .into_iter()
        .find(|h| engine.get_json(*h, "name").ok() == Some(json!("Speed transition")))
        .unwrap();
    let first_keys = engine.vse_array(strip, "retiming_keys").unwrap();
    let original = engine
        .value(strip)
        .unwrap()
        .array("retiming_keys")
        .nth(1)
        .unwrap();
    let original_frame = f64::from_le_bytes(
        original
            .field("original_strip_frame_index")
            .unwrap()
            .bytes()
            .try_into()
            .unwrap(),
    )
    .round() as i32
        + 500;
    for &frame in &frames {
        video.push(json!({"frame":frame,"mean":compare(&mut engine,frame)}));
    }
    engine.vse_retime(strip, "reset", 500, 0.).unwrap();
    engine.vse_retime(strip, "add", 512, 0.).unwrap();
    engine
        .vse_retime(strip, "move", 512, f64::from(original_frame))
        .unwrap();
    engine
        .vse_retime(strip, "transition", original_frame, 4.)
        .unwrap();
    let authored = engine.vse_array(strip, "retiming_keys").unwrap();
    assert_eq!(
        authored
            .iter()
            .map(|k| k["timeline_frame"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        first_keys
            .iter()
            .map(|k| k["timeline_frame"].as_i64().unwrap())
            .collect::<Vec<_>>()
    );
    for (&frame, row) in frames.iter().zip(&mut video) {
        row["authored_mean"] = json!(compare(&mut engine, frame));
    }
    engine
        .vse_retime(
            strip,
            "remove",
            authored[2]["timeline_frame"].as_i64().unwrap() as i32,
            0.,
        )
        .unwrap();
    let restored = engine.vse_array(strip, "retiming_keys").unwrap();
    assert_eq!(restored[1]["timeline_frame"], original_frame);
    assert_eq!(restored[1]["retiming_factor"], 0.5);
    assert_eq!(restored.len(), 3);
    std::fs::write(
        dir.join("measurement.json"),
        serde_json::to_vec_pretty(&json!({"audio":audio,"video":video,"keys":first_keys,"transition_center":original_frame})).unwrap(),
    ).unwrap();
    assert!(
        video.iter().all(|m| ["mean", "authored_mean"]
            .iter()
            .all(|k| m[k].as_f64().unwrap() < 2.)),
        "{video:?}"
    );
    assert!(
        audio.iter().all(|m| m["db"].as_f64().unwrap() < 0.5
            && (m["frequency_hz"].is_null() || m["frequency_hz"][0] == m["frequency_hz"][1])),
        "{audio:?}"
    );
}

use ba_core::dom::vse::NewStrip;

#[test]
fn parity_vse_cross_uses_blender_byte_math_without_a_camera() {
    let mut e = NativeEngine::new().unwrap();
    let scene = e.active_scene().unwrap();
    e.set_ptr(scene, "camera", None).unwrap();
    e.set_json(scene, "render.use_sequencer", json!(true))
        .unwrap();
    e.set_json(scene, "view_settings.view_transform", json!("Standard"))
        .unwrap();
    e.set_json(scene, "view_settings.look", json!("None"))
        .unwrap();
    let ed = e.vse_editor_create(scene).unwrap();
    let mk = |e: &mut NativeEngine, name, channel| {
        e.vse_new_strip(
            ed,
            NewStrip {
                name,
                kind: "COLOR",
                channel,
                start: 1,
                length: 24,
                ..Default::default()
            },
        )
        .unwrap()
    };
    let a = mk(&mut e, "A", 1);
    let b = mk(&mut e, "B", 2);
    e.set_json(a, "color", json!([0.8, 0.2, 0.1])).unwrap();
    e.set_json(b, "color", json!([0.2, 0.6, 0.8])).unwrap();
    e.vse_new_strip(
        ed,
        NewStrip {
            name: "Cross",
            kind: "CROSS",
            channel: 3,
            start: 1,
            length: 24,
            inputs: [Some(a), Some(b)],
            ..Default::default()
        },
    )
    .unwrap();
    let before = e.exact_save().to_vec();
    let out = native_render_one(&mut e, None, Some(12), 64, 48, 100, 1, None).unwrap();
    // Blender 5.3.1: same edit, Standard, zero dither, sampled at (32, 24).
    assert!(
        out.rgba.chunks_exact(4).all(|p| p == [134, 97, 107, 255]),
        "{:?}",
        &out.rgba[..4]
    );
    assert_eq!(e.exact_save(), before);
}

#[test]
fn parity_vse_channel_mute_and_opaque_replace_change_pixels() {
    let mut e = NativeEngine::new().unwrap();
    let h = e.active_scene().unwrap();
    e.set_json(h, "render.use_sequencer", json!(true)).unwrap();
    e.set_json(h, "view_settings.view_transform", json!("Standard"))
        .unwrap();
    e.set_json(h, "view_settings.look", json!("None")).unwrap();
    let ed = e.vse_editor_create(h).unwrap();
    let a = e
        .vse_new_strip(
            ed,
            NewStrip {
                name: "Base",
                kind: "COLOR",
                channel: 1,
                start: 1,
                length: 12,
                ..Default::default()
            },
        )
        .unwrap();
    let b = e
        .vse_new_strip(
            ed,
            NewStrip {
                name: "Top",
                kind: "COLOR",
                channel: 2,
                start: 1,
                length: 12,
                ..Default::default()
            },
        )
        .unwrap();
    e.set_json(a, "color", json!([0.0, 0.0, 1.0])).unwrap();
    e.set_json(b, "color", json!([1.0, 0.0, 0.0])).unwrap();
    e.set_json(b, "blend_type", json!("REPLACE")).unwrap();
    let pixel = |e: &mut NativeEngine| {
        native_render_one(e, None, Some(1), 16, 16, 100, 1, None)
            .unwrap()
            .rgba[..4]
            .to_vec()
    };
    assert_eq!(pixel(&mut e), [255, 0, 0, 255]);
    let channel = e.collection_items(ed, "channels").unwrap()[2];
    e.set_json(channel, "mute", json!(true)).unwrap();
    assert_eq!(pixel(&mut e), [0, 0, 255, 255]);
}

use super::{super::passes, *};
use ba_core::preview_raster::{Preset, Settings};
use std::time::Duration;

#[test]
fn parity_freestyle_separate_pass_feeds_workbench_compositor() {
    let mut engine = NativeEngine::from_bytes(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ba-core/src/dom/render/freestyle/fixtures/freestyle.blend.zst"
    )))
    .unwrap();
    let render = |engine: &mut NativeEngine, preset: Preset, export| {
        passes::render(
            engine,
            None,
            "BLENDER_WORKBENCH",
            [320, 240],
            Duration::from_secs(5),
            export,
            None,
            None,
            |engine, _| {
                engine
                    .render_preview_output(Settings {
                        width: 320,
                        height: 240,
                        preset,
                        background: [0, 0, 0, 0],
                        ..Default::default()
                    })
                    .map(|image| (image, Vec::new()))
                    .map_err(render_err)
            },
        )
        .unwrap()
    };
    let result = render(&mut engine, Preset::Workbench, true);
    let pass = result
        .exr_passes
        .iter()
        .find(|pass| pass.pass.name == PASS_NAME)
        .expect("Freestyle is exported exactly once");
    assert_eq!(pass.pass.channels, "RGBA");
    assert_eq!(
        pass.pixel, result.image.linear,
        "the stock compositor fixture routes the Freestyle socket to the output"
    );
    let reference = image::load_from_memory(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ba-core/src/dom/render/freestyle/fixtures/border.png"
    )))
    .unwrap()
    .into_luma8();
    let covered = pass.pixel.iter().filter(|px| px[3] >= 0.5).count();
    assert!((400..650).contains(&covered));
    let delta = pass
        .pixel
        .iter()
        .zip(reference.pixels())
        .map(|(b, a)| (b[3] * 255. - f32::from(a[0])).abs())
        .sum::<f32>()
        / 76800.;
    assert!(
        delta < 3.,
        "stock separate pass mean alpha delta: {delta}/255"
    );
    println!("PASS Freestyle {covered} pixels, Blender mean delta {delta}/255");
    let layer_name = pass.layer.clone();
    let bytes = passes::encode_exr(
        result.exr_passes,
        [320, 240],
        None,
        None,
        ba_imaging::ExrDepth::Float,
        ba_imaging::ExrCodec::Zip,
    )
    .unwrap();
    let metadata =
        exr::prelude::MetaData::read_from_buffered(std::io::Cursor::new(bytes), false).unwrap();
    let names = metadata
        .headers
        .iter()
        .flat_map(|header| header.channels.list.iter().map(|c| c.name.to_string()))
        .collect::<Vec<_>>();
    for channel in "RGBA".chars() {
        assert!(
            names.contains(&format!("{layer_name}.Freestyle.{channel}")),
            "{names:?}"
        );
    }
    let scene = engine.active_scene().unwrap();
    engine
        .set_ptr(scene, "compositing_node_group", None)
        .unwrap();
    let with_wireframe = render(&mut engine, Preset::Wireframe, false);
    engine
        .set_bool(scene, "render.use_freestyle", false)
        .unwrap();
    let without_wireframe = render(&mut engine, Preset::Wireframe, false);
    assert_eq!(
        with_wireframe.image.rgba, without_wireframe.image.rgba,
        "wireframe never composites Freestyle"
    );
    let bare = render(&mut engine, Preset::Workbench, false);
    engine
        .set_bool(scene, "render.use_freestyle", true)
        .unwrap();
    let layer = engine.view_layer().unwrap();
    engine
        .set_bool(layer, "freestyle_settings.as_render_pass", false)
        .unwrap();
    let combined = render(&mut engine, Preset::Workbench, false);
    assert!(combined.exr_passes.is_empty());
    assert_ne!(
        bare.image.rgba, combined.image.rgba,
        "normal Freestyle must affect the Workbench combined image"
    );
}

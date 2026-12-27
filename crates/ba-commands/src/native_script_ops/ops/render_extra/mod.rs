use super::*;
use super::data_blocks::{operator_bool, operator_int};
use crate::handlers::render::operator::{self, Request};

mod image_files;
mod files;
mod viewer;
mod viewport;

pub(super) const OPS: &[Op] = &[
    Op { id: "render.shutter_curve_preset", keys: &["shape"], poll: |_, _, _| true, run: shutter },
    Op { id: "render.view_show", keys: &[], poll: viewer::screen_poll, run: viewer::show },
    Op { id: "render.view_cancel", keys: &[], poll: viewer::image_poll, run: viewer::cancel },
];
pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("render.render", &["animation", "write_still", "use_viewport", "use_sequencer_scene", "layer", "scene", "frame_start", "frame_end"], |_, _, _| true, render),
    RunOp::new("render.opengl", &["animation", "render_keyed_only", "sequencer", "write_still", "view_context"], viewer::screen_poll, opengl),
    RunOp::new("render.play_rendered_anim", &[], |_, _, _| true, files::play),
    RunOp::new("render.preset_add", &["name", "remove_active", "remove_name"], |_, _, _| true, files::preset),
    RunOp::new("render.clear_texture_cache", &[], |_, _, _| true, files::clear_cache),
    RunOp::new("render.generate_texture_cache", &["generate_sequences"], |_, _, _| true, files::generate_cache),
    RunOp::new("cycles.denoise_animation", &["input_filepath", "output_filepath"], |_, _, _| true, image_files::denoise),
    RunOp::new("cycles.merge_images", &["input_filepath1", "input_filepath2", "output_filepath"], |_, _, _| true, image_files::merge),
];

fn text<'a>(kwargs: &'a Map<String, Value>, key: &str) -> Rna<&'a str> {
    match kwargs.get(key) {
        None => Ok(""),
        Some(value) => value.as_str().ok_or_else(|| ShimError::value(format!("'{key}' expects a string"))),
    }
}

fn shutter(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let shape = choice(k, "shape", "SMOOTH", &["SMOOTH", "SHARP", "MAX", "LINE", "ROUND", "ROOT"])?;
    e.render_shutter_preset(t.scene(e)?, shape)?;
    Ok("FINISHED")
}

fn render(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let animation = operator_bool(k, "animation", false)?;
    let write_still = operator_bool(k, "write_still", false)?;
    let use_sequencer = operator_bool(k, "use_sequencer_scene", false)?;
    let use_viewport = operator_bool(k, "use_viewport", false)?;
    let frame_start = k.contains_key("frame_start").then(|| operator_int(k, "frame_start", 0)).transpose()?;
    let frame_end = k.contains_key("frame_end").then(|| operator_int(k, "frame_end", 0)).transpose()?;
    if !animation && (frame_start.is_some() || frame_end.is_some()) {
        warnings.push("Frame start/end specified in a non-animation render".into());
        return Ok("CANCELLED");
    }
    let context = if use_sequencer { t.sequencer_scene } else { t.scene.or_else(|| run.engine.active_scene().ok()) };
    let Some(context) = context else {
        warnings.push("No scene to render".into());
        return Ok("CANCELLED");
    };
    if use_sequencer && run.engine.value(context)?.follow("ed").is_none_or(|ed| ed.ptr("seqbase.first") == 0) {
        warnings.push("No sequencer scene with video strips to render".into());
        return Ok("CANCELLED");
    }
    let name = text(k, "scene")?;
    let scene = run.engine.find(Kind::Scene, name).unwrap_or(context);
    let layer = text(k, "layer")?;
    let data = run.engine.value(context)?;
    let frame = data.int("r.cfra") as i32;
    let subframe = run.engine.value(scene)?.float("r.subframe");
    let camera = t.area_space(run.engine).filter(|(kind, _)| (!t.invoked() || use_viewport) && *kind == 1).and_then(|(_, space)| {
        (run.engine.value(space).ok()?.int("scenelock") == 0).then(|| run.engine.ptr(space, "camera").ok().flatten()).flatten()
    });
    execute(run, Request {
        scene, frame, subframe, layer: k.contains_key("layer").then_some(layer),
        context_layer: t.member("view_layer"), camera,
        engine: None, range: animation.then_some((frame_start, frame_end)), write_still, sequencer: true,
        viewport: None, keyed: None,
    }, warnings)
}

fn opengl(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let animation = operator_bool(k, "animation", false)?;
    let sequencer = operator_bool(k, "sequencer", false)?;
    let write_still = operator_bool(k, "write_still", false)?;
    let view_context = operator_bool(k, "view_context", true)?;
    let keyed_only = operator_bool(k, "render_keyed_only", false)?;
    let scene = if sequencer {
        let Some(scene) = t.sequencer_scene else { return Ok("CANCELLED"); };
        scene
    } else {
        t.scene(run.engine)?
    };
    let data = run.engine.value(scene)?;
    let (frame, subframe) = (data.int("r.cfra") as i32, data.float("r.subframe"));
    let preview = data.int("r.flag") & 1 != 0;
    let [start, end] = (if preview { ["r.psfra", "r.pefra"] } else { ["r.sfra", "r.efra"] })
        .map(|field| data.int(field) as i32);
    let keys = (animation && keyed_only).then(|| viewport::keyed_frames(run.engine, t, start, end)).transpose()?;
    let (view, camera, engine) = viewport::prepare(run.engine, t, scene, view_context && !sequencer)?;
    execute(run, Request {
        scene, frame, subframe, layer: None, context_layer: None, camera, engine: Some(engine),
        range: animation.then_some((Some(start), Some(end))), write_still, sequencer,
        viewport: Some(view), keyed: keys.as_ref(),
    }, warnings)
}

fn execute(run: &mut Run<'_>, request: Request<'_>, warnings: &mut Vec<String>) -> Rna<&'static str> {
    match operator::render(run.engine, run.config, request, run.jail.clone(), warnings) {
        Ok(()) => Ok("FINISHED"),
        Err(error) => {
            warnings.push(error.message);
            Ok("CANCELLED")
        }
    }
}

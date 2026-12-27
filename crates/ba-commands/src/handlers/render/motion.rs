use super::*;
use crate::handlers::jobs;
use std::sync::Arc;

fn seek(engine: &mut NativeEngine,time: f64) -> Result<(),CommandError> {
    engine.frame_set_subframe_for_render(time.floor() as i32,time.fract().rem_euclid(1.) as f32).map_err(render_err)?;
    if file_scope::jailed() { engine.flush_confined_render().map_err(render_err)?; }
    else { engine.flush_deferred().map_err(render_err)?; }
    Ok(())
}

/// Render each shutter interval at its center, with endpoint velocities for
/// the screen-space motion gather before film accumulation.
pub(super) fn render(engine: &mut NativeEngine, size: [u32; 2], samples: u32, gpu: bool, kinds: &[ba_core::dom::render::RealtimePassSpec<'_>]) -> Result<(RenderOutput, ba_core::dom::render::RealtimePasses), CommandError> {
    let scene = engine.evaluated_value(engine.active_scene().map_err(render_err)?).map_err(render_err)?;
    let shutter = scene.field("r.motion_blur_shutter").or_else(|| scene.field("r.blurfac"))
        .map_or(0., |field| field.float(""));
    let blurred = scene.int("r.mode") & (1 << 14) != 0
        && engine.view_layer().ok().and_then(|layer| engine.value(layer).ok()).is_none_or(|layer| layer.int("layflag") & (1<<9) != 0);
    // Without motion blur the vector pass measures motion to the adjacent whole frames.
    let neighbors = if !blurred && kinds.iter().any(|&(kind, _)| kind == "vector") {
        let checkpoint = engine.checkpoint();
        let (frame, phase) = (engine.frame(), engine.subframe());
        let mut at = |frame| {
            engine.frame_set_subframe_for_render(frame, phase).map_err(render_err)?;
            if file_scope::jailed() { engine.flush_confined_render().map_err(render_err)?; }
            else { engine.flush_deferred().map_err(render_err)?; }
            Ok::<_, CommandError>(engine.snapshot())
        };
        let result = at(frame.saturating_sub(1)).and_then(|previous| Ok([previous, at(frame.saturating_add(1))?]));
        engine.restore(&checkpoint).map_err(render_err)?;
        Some(result?)
    } else { None };
    // Restoring the checkpoint invalidates the earlier borrow of the scene.
    let scene = engine.evaluated_value(engine.active_scene().map_err(render_err)?).map_err(render_err)?;
    if !blurred || shutter <= 0. {
        return engine.render_realtime_with_passes(false,size,samples,gpu,None,None,kinds,neighbors.as_ref(),None,jobs::cancel_check()).map_err(render_err);
    }
    let samples = if samples == 0 { scene.int("eevee.taa_render_samples").max(1) as u32 } else { samples };
    let passes = scene.int("eevee.motion_blur_steps").max(1) as u32;
    let per_pass = samples.div_ceil(passes);
    let samples = per_pass*passes;
    let depth_scale = scene.float("eevee.motion_blur_depth_scale");
    let position = match scene.int("r.motion_blur_position") { 1 => 0., 2 => -1., _ => -0.5 };
    let curve = scene.field("r.mblur_shutter_curve").and_then(|value| compositor::Curve::mapping(value, 0));
    const TABLE: usize = 256;
    let mut cdf = [0.; TABLE];
    for i in 1..TABLE {
        cdf[i] = cdf[i-1] + curve.as_ref().map_or(1.,|curve| curve.eval(i as f32/(TABLE-1) as f32).max(0.));
    }
    let total = cdf[TABLE-1];
    let shutter_time = |quantile: f32| {
        if total <= 0. { return quantile; }
        let value = quantile.clamp(1e-5,1.-1e-5)*total;
        let upper = cdf.partition_point(|&v| v < value).clamp(1,TABLE-1);
        let t = (value-cdf[upper])/(cdf[upper]-cdf[upper-1]).max(f32::MIN_POSITIVE);
        (upper as f32+t)/(TABLE-1) as f32
    };
    let checkpoint = engine.checkpoint();
    let nominal = engine.frame();
    let phase = engine.subframe();
    let rev = engine.published_scene_revision();
    let started = std::time::Instant::now();
    let result = (|| {
        let mut film: Option<RenderOutput> = None;
        let mut center_passes = Vec::new();
        let time = |step: u32| f64::from(nominal)+f64::from(phase+shutter*
            (shutter_time(step as f32/(2*passes) as f32)+position));
        seek(engine,time(0))?;
        let mut previous = engine.snapshot();
        for pass in 0..passes {
            if jobs::is_cancelled() { return Err(cancelled_render()); }
            seek(engine,time(2*pass+2))?;
            let next = engine.snapshot();
            seek(engine,time(2*pass+1))?;
            let (mut instant, planes) = engine.render_realtime_with_passes(false,size,per_pass,gpu,None,None,
                if pass == passes/2 { kinds } else { &[] },Some(&[previous,Arc::clone(&next)]),
                Some((depth_scale,pass*per_pass,samples)),jobs::cancel_check()).map_err(render_err)?;
            previous = next;
            if pass == passes / 2 { center_passes = planes; }
            let weight = (passes as f32).recip();
            if let Some(out) = &mut film {
                for (dst, src) in out.linear.as_flattened_mut().iter_mut().zip(instant.linear.as_flattened()) { *dst += *src * weight; }
                if pass == passes / 2 { out.depth = std::mem::take(&mut instant.depth); }
                out.render_ms += instant.render_ms;
            } else {
                for channel in instant.linear.as_flattened_mut() { *channel *= weight; }
                film = Some(instant);
            }
        }
        let mut out = film.expect("nonempty realtime shutter");
        out.frame = nominal;
        out.revision = rev;
        out.samples = samples;
        out.elapsed_ms = started.elapsed().as_secs_f64() * 1000.;
        Ok((out, center_passes))
    })();
    let restore = engine.restore(&checkpoint).map_err(render_err);
    let film = result?;
    restore?;
    Ok(film)
}

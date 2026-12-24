use super::{NativeContext, bake::PhysicsRequest, scene};
use ba_protocol::{CommandError, ErrorCode};
use serde_json::{Value, json};
use std::time::Instant;

pub(super) fn bake(
    ctx: &mut NativeContext<'_>,
    request: &PhysicsRequest,
    baked: &mut Vec<Value>,
    skipped: &mut Vec<Value>,
    errors: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<(), CommandError> {
    let range = Some([request.frame_start, request.frame_end, request.frame_step]);
    for (name, object) in scene::scene_objects(ctx.engine)? {
        if !request.objects.is_empty() && !request.objects.contains(&name) {
            continue;
        }
        let systems = ctx
            .engine
            .collection_items(object, "particle_systems")
            .map_err(|e| scene::shim("reading particle systems", e))?;
        for system in systems {
            let ps = ctx
                .engine
                .value(system)
                .map_err(|e| scene::shim("reading particle system", e))?;
            let system_name = ps.string("name").to_owned();
            if ps.follow("part").is_some_and(|p| p.int("type") == 2) {
                if ps.int("flag") & 4 != 0 {
                    errors.push(format!(
                        "{name}: PARTICLE hair dynamics cache is not evaluated"
                    ));
                }
                continue;
            }
            if !request.overwrite
                && ps
                    .follow("pointcache")
                    .is_some_and(|pc| pc.int("flag") & 1 != 0)
            {
                skipped.push(json!({"object":name,"kind":"PARTICLE","reason":"already_baked"}));
                continue;
            }
            if ctx.host.cancelled() {
                return Err(CommandError::new(
                    ErrorCode::JobCancelled,
                    "The bake was cancelled",
                ));
            }
            let started = Instant::now();
            let result = ctx
                .engine
                .bake_particle_system(system, range, || ctx.host.cancelled());
            if ctx.host.cancelled() {
                return Err(CommandError::new(
                    ErrorCode::JobCancelled,
                    "The bake was cancelled",
                ));
            }
            match result {
                Ok((count, notes)) => {
                    warnings.extend(notes);
                    baked.push(json!({"object":name,"objects":[name],"kind":"PARTICLE","system":system_name,"frame_count":count,"frame_start":request.frame_start,"frame_end":request.frame_end,"elapsed_ms":super::round_ms(started.elapsed().as_secs_f64()*1000.)}));
                }
                Err(e) => errors.push(format!(
                    "{name}: PARTICLE cache '{system_name}' did not bake: {e}"
                )),
            }
        }
    }
    Ok(())
}

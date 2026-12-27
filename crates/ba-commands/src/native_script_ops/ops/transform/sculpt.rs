//! The brush radius that limits an elastic sculpt transform.

use super::super::viewport::Viewport;
use super::{Handle, NativeEngine, Rna, Targets, object_world_dmat4};
use glam::{DVec3, Vec3};

/// Object-space radius for a pivot given in world space, or `None` when every vertex moves alike.
pub(super) fn elastic_radius(e: &NativeEngine, t: &Targets, object: Handle, scene: Handle)
    -> Rna<Option<Box<dyn Fn(DVec3) -> f32>>> {
    let elastic = e.value(scene)?.follow("toolsettings").is_some_and(|settings| settings.int("transform_flag") & 8 == 0
        && settings.follow("sculpt").is_some_and(|sculpt| sculpt.int("transform_mode") == 1));
    if !elastic { return Ok(None); }
    let Some((brush, shared)) = super::super::sculpt_paint::active_brush_settings(e, t)? else { return Ok(None); };
    let sculpt = e.value(scene)?.follow("toolsettings").and_then(|v| v.follow("sculpt"));
    let unified = sculpt.filter(|_| shared);
    let size = unified.map_or_else(|| brush.int("size"), |v| v.int("paint.unified_paint_settings.size"));
    let locked = unified.map_or_else(|| brush.int("flag") & (1 << 20) != 0,
        |v| v.int("paint.unified_paint_settings.flag") & 4 != 0);
    if locked {
        // Files older than the size rename keep the diameter under its radius name.
        let diameter = |v: ba_blend::Value<'_>, prefix: &str| v.field(&format!("{prefix}unprojected_size")).map_or_else(
            || v.float(&format!("{prefix}unprojected_radius")), |_| v.float(&format!("{prefix}unprojected_size")));
        let radius = unified.map_or_else(|| diameter(brush, ""), |v| diameter(v, "paint.unified_paint_settings.")) * 0.5;
        return Ok(Some(Box::new(move |_| radius)));
    }
    let pixels = size as f32 * 0.5;
    let matrix = object_world_dmat4(e, object)?;
    let scale = matrix.transform_vector3(DVec3::splat(1. / 3f64.sqrt())).length() as f32;
    let scale = if scale == 0. { 1. } else { scale };
    let view = Viewport::from_context(e, t)?;
    Ok(Some(Box::new(move |world: DVec3| {
        let depth = view.clip(world.as_vec3()).w;
        let depth = if depth.abs() < 1e-6 { 1. } else { depth.abs() };
        let across: Vec3 = view.inverse_perspective.x_axis.truncate();
        (across * (2. * pixels * depth / view.size.x)).length() / scale
    })))
}

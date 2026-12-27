use super::*;

pub(super) fn tiled(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    active_image(e, t).and_then(|h| e.value(h).ok()).is_some_and(|v| v.int("source") == 6)
        && super::image::has_pixels(e, t, mode)
}
pub(super) fn tile_add(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h = active_image(e, t).ok_or_else(|| ShimError::missing("no tiled image"))?;
    let first = operator_int(k, "number", 1002)?.clamp(1001, 2000);
    let count = operator_int(k, "count", 1)?.max(1);
    let end = i64::from(first) + i64::from(count) - 1;
    if end > 2000 { return Ok("CANCELLED"); }
    let fill = if operator_bool(k, "fill", true)? {
        let kind = match choice(k, "generated_type", "BLANK", &["BLANK", "UV_GRID", "COLOR_GRID"])? {
            "UV_GRID" => 1, "COLOR_GRID" => 2, _ => 0,
        };
        let size = [operator_int(k, "width", 1024)?.max(1), operator_int(k, "height", 1024)?.max(1)];
        let color = vector(k, "color", [0., 0., 0., 1.])?.map(|x| x.max(0.));
        Some((size, kind, color, operator_bool(k, "float", false)?, operator_bool(k, "alpha", true)?))
    } else { None };
    let label = operator_string(k, "label", "")?;
    let ok = e.image_editor_add_tiles(h, i64::from(first)..=end, label, fill)?;
    Ok(if ok { "FINISHED" } else { "CANCELLED" })
}

pub(super) fn render_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active_image(e, t).and_then(|h| e.value(h).ok()).is_some_and(|v| v.int("type") == 4)
}
pub(super) fn render<const OP: u8>(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h = active_image(e,t).ok_or_else(|| ShimError::missing("no render result"))?;
    let op = match OP { 0 => "ADD", 1 => "CLEAR", 2 => "REMOVE", _ if operator_bool(k, "reverse", false)? => "PREVIOUS", _ => "NEXT" };
    let has_scene = space(e,t).and_then(|v| e.value(v).ok()).is_some_and(|v| v.ptr("iuser.scene") != 0);
    Ok(if e.image_editor_render_slot(h, op, has_scene)? { "FINISHED" } else { "CANCELLED" })
}

fn slot_owner(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.member("texture_slot").and_then(|h| e.apidata_owner_handle(h).ok()).filter(|&h| e.value(h).is_ok_and(|v| matches!(v.ty(), "ParticleSettings" | "FreestyleLineStyle")))
}
pub(super) fn texture_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { slot_owner(e, t).is_some() }
pub(super) fn texture<const OP: u8>(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let owner = slot_owner(e, t).or_else(|| (OP == 1).then(|| {
        t.material.flatten().or(t.light).or(t.world)
            .or_else(||t.particle_system.and_then(|h|e.ptr(h,"settings").ok().flatten()))
            .or_else(||t.member("particle_settings")).or_else(||t.member("line_style"))
    }).flatten());
    let Some(h)=owner else {return Ok(if OP==2 {"FINISHED"}else{"CANCELLED"});};
    let moved = match OP {
        0 => e.image_editor_copy_texture_slot(h)?,
        1 => e.image_editor_paste_texture_slot(h)?,
        _ => e.image_editor_move_texture_slot(h, if choice(k, "type", "DOWN", &["UP", "DOWN"])? == "UP" { -1 } else { 1 })?,
    };
    Ok(if moved||OP!=0 {"FINISHED"}else{"CANCELLED"})
}

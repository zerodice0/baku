use super::*;
use ba_core::dom::Handle;

fn screen(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.member("screen").or_else(|| e.screen_active(t.member("window"))).or_else(|| e.render_view_screen())
}

pub(super) fn screen_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    screen(e, t).is_some() || t.area.is_some()
}

pub(super) fn image_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(kind, _)| kind == 6)
}

pub(super) fn show(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() {
        return Ok("PASS_THROUGH");
    }
    let Some(screen) = screen(e, t) else { return Ok("CANCELLED"); };
    Ok(if e.render_view_show(t.member("window"),screen,t.area)? { "FINISHED" } else { "CANCELLED" })
}

pub(super) fn cancel(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(area) = t.area else { return Ok("PASS_THROUGH"); };
    Ok(if e.render_view_cancel(t.member("window"),area)? { "FINISHED" } else { "PASS_THROUGH" })
}

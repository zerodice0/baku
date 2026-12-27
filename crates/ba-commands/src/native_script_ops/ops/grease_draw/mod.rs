use super::data_blocks::{operator_bool, operator_int, operator_string};
use super::grease_pencil::{active, active_layer};
use super::*;

mod annotation;
mod bake;
#[path = "primitive_brush.rs"]
mod brush_input;
mod edit;
mod export;
mod gesture;
mod primitive;
mod stroke;
mod stroke_effect;
mod stroke_gesture;
mod stroke_interpolate;
mod stroke_pen;
mod stroke_smoothing;
mod vector;
use super::viewport::Viewport as View;

type Kw = Map<String, Value>;
type Reports = Vec<String>;
const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";

fn status(done: bool) -> &'static str { if done { FINISHED } else { CANCELLED } }

macro_rules! gp {
    ($name:literal, $poll:expr, $run:expr $(,$key:literal)*) => {
        Op { id: concat!("grease_pencil.", $name), keys: &[$($key),*], poll: $poll, run: $run }
    };
}

pub(super) const OPS: &[Op] = &[
    Op { id: "gpencil.annotate", keys: &["mode", "arrowstyle_start", "arrowstyle_end", "use_stabilizer", "stabilizer_factor", "stabilizer_radius", "stroke", "wait_for_input"], poll: annotation::draw_poll, run: annotation::draw },
    Op { id: "gpencil.annotation_active_frame_delete", keys: &[], poll: annotation::has_frame, run: annotation::delete_frame },
    Op { id: "gpencil.annotation_add", keys: &[], poll: annotation::can_add, run: annotation::add::<true> },
    Op { id: "gpencil.data_unlink", keys: &[], poll: annotation::can_unlink, run: annotation::unlink },
    Op { id: "gpencil.layer_annotation_add", keys: &[], poll: annotation::can_add, run: annotation::add::<false> },
    Op { id: "gpencil.layer_annotation_move", keys: &["type"], poll: annotation::has_layer, run: annotation::edit_layer::<true> },
    Op { id: "gpencil.layer_annotation_remove", keys: &[], poll: annotation::has_layer, run: annotation::edit_layer::<false> },
    gp!("bake_grease_pencil_animation", bake::poll, bake::run, "frame_start", "frame_end", "step", "only_selected", "frame_target", "project_type"),
    gp!("brush_stroke", stroke::draw_poll, stroke::draw, "stroke", "mode", "brush_toggle", "pen_flip"),
    gp!("fill", stroke::draw_poll, stroke_gesture::fill, "invert", "precision"),
    gp!("interpolate", stroke_interpolate::poll, stroke_interpolate::interpolate::<false>, "shift", "layers", "exclude_breakdowns", "use_selection", "flip", "smooth_steps", "smooth_factor"),
    gp!("interpolate_sequence", stroke_interpolate::poll, stroke_interpolate::interpolate::<true>, "step", "layers", "exclude_breakdowns", "use_selection", "flip", "smooth_steps", "smooth_factor", "type", "easing", "back", "amplitude", "period"),
    gp!("pen", stroke_pen::poll, stroke_pen::pen, "extend", "deselect", "toggle", "deselect_all", "select_passthrough", "extrude_point", "extrude_handle", "delete_point", "insert_point", "move_segment", "select_point", "move_point", "cycle_handle_type", "size"),
    gp!("sculpt_paint", stroke_effect::sculpt_poll, stroke_effect::sculpt, "stroke", "mode", "brush_toggle", "pen_flip"),
    gp!("stroke_carver", gesture::draw_poll, stroke_gesture::cut::<false>, "path", "use_smooth_stroke", "smooth_stroke_factor", "smooth_stroke_radius"),
    gp!("stroke_trim", gesture::draw_poll, stroke_gesture::cut::<true>, "path", "use_smooth_stroke", "smooth_stroke_factor", "smooth_stroke_radius"),
    gp!("vertex_brush_stroke", vertex, stroke_effect::vertex_stroke, "stroke", "mode", "brush_toggle", "pen_flip"),
    gp!("weight_brush_stroke", weight, stroke_effect::weight_stroke, "stroke", "mode", "brush_toggle", "pen_flip"),
    gp!("caps_set", editable, edit::caps, "type"),
    gp!("clean_loose", layer, edit::clean, "limit"),
    gp!("delete_breakdown", edit::has_breakdown, edit::delete_breakdown),
    gp!("erase_box", gesture::draw_poll, gesture::erase::<false>, "xmin", "xmax", "ymin", "ymax", "wait_for_input"),
    gp!("erase_lasso", gesture::draw_poll, gesture::erase::<true>, "path", "use_smooth_stroke", "smooth_stroke_factor", "smooth_stroke_radius"),
    gp!("material_copy_to_object", object, edit::copy_materials, "only_active"),
    gp!("material_hide", object, edit::material_flags::<0>, "invert"),
    gp!("material_isolate", edit::has_material, edit::material_flags::<1>, "affect_visibility"),
    gp!("material_lock_all", object, edit::material_flags::<2>),
    gp!("material_lock_unselected", object, edit::material_flags::<3>),
    gp!("material_lock_unused", object, edit::material_flags::<4>),
    gp!("material_reveal", object, edit::material_flags::<5>),
    gp!("material_select", editable, edit::stroke_material::<0>, "deselect"),
    gp!("material_unlock_all", object, edit::material_flags::<6>),
    gp!("primitive_line", primitive::poll, primitive::draw::<0>, "subdivision", "type"),
    gp!("primitive_polyline", primitive::poll, primitive::draw::<1>, "subdivision", "type"),
    gp!("primitive_arc", primitive::poll, primitive::draw::<2>, "subdivision", "type"),
    gp!("primitive_curve", primitive::poll, primitive::draw::<3>, "subdivision", "type"),
    gp!("primitive_box", primitive::poll, primitive::draw::<4>, "subdivision", "type"),
    gp!("primitive_circle", primitive::poll, primitive::draw::<5>, "subdivision", "type"),
    gp!("remove_fill_guides", editable, edit::remove_fill_guides, "mode"),
    gp!("reset_uvs", editable, edit::reset_uvs),
    gp!("separate_fills", editable, edit::separate_fills, "individual"),
    gp!("set_active_material", editable, edit::stroke_material::<1>),
    gp!("set_corner_type", editable, edit::corner, "corner_type", "miter_angle"),
    gp!("set_curve_resolution", editable, edit::resolution, "resolution"),
    gp!("set_handle_type", editable, edit::handles, "type"),
    gp!("set_start_point", point_editable, edit::start),
    gp!("set_stroke_type", editable, edit::fill_type, "type"),
    gp!("snap_to_cursor", edit::snap_poll, edit::snap::<false>, "use_offset"),
    gp!("snap_to_grid", edit::snap_poll, edit::snap::<true>),
    gp!("stroke_material_set", editable, edit::stroke_material::<2>, "material"),
    gp!("stroke_merge_by_distance", editable, edit::merge_distance, "threshold", "use_unselected"),
    gp!("stroke_reset_vertex_color", vertex, edit::color::<0>, "mode"),
    gp!("texture_gradient", gesture::texture_poll, gesture::texture_gradient, "xstart", "xend", "ystart", "yend", "flip", "cursor"),
    gp!("vertex_color_brightness_contrast", vertex, edit::color::<1>, "mode", "brightness", "contrast"),
    gp!("vertex_color_hsv", vertex, edit::color::<2>, "mode", "h", "s", "v"),
    gp!("vertex_color_invert", vertex, edit::color::<3>, "mode"),
    gp!("vertex_color_levels", vertex, edit::color::<4>, "mode", "offset", "gain"),
    gp!("vertex_color_set", vertex, edit::color::<5>, "mode", "factor"),
    gp!("vertex_group_normalize", edit::weight_group_poll, edit::weight_group::<0>),
    gp!("vertex_group_normalize_all", edit::weight_group_poll, edit::weight_group::<1>, "lock_active"),
    gp!("vertex_group_smooth", edit::weight_group_poll, edit::weight_group::<2>, "factor", "repeat"),
    gp!("weight_invert", edit::weight_group_poll, edit::weight_group::<3>),
    gp!("weight_sample", weight, gesture::weight_sample),
    gp!("weight_toggle_direction", edit::weight_toggle_poll, edit::weight_toggle),
];

pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("wm.grease_pencil_import_svg", vector::IMPORT_KEYS, vector::object_mode, vector::import),
    RunOp::new("wm.grease_pencil_export_svg", vector::SVG_KEYS, vector::object_mode, export::export::<false>),
    RunOp::new("wm.grease_pencil_export_pdf", vector::PDF_KEYS, vector::object_mode, export::export::<true>),
];

fn object(e: &NativeEngine, t: &Targets, _: &str) -> bool { active(e,t).is_ok() }

fn editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active(e,t).is_ok_and(|(o,d)| [o,d].into_iter().all(|h| e.value(h).is_ok_and(|v| v.ptr("id.lib") == 0)))
}
fn layer(e: &NativeEngine, t: &Targets, _: &str) -> bool { active_layer(e,t).is_ok() }

fn point_editable(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e,t,mode) && settings(e,t).is_ok_and(|s| s.int("gpencil_selectmode_edit") != 1)
}
fn vertex(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "VERTEX_GREASE_PENCIL" && object(e,t,mode) && paint(e,t,"gp_vertexpaint").is_some()
}
fn weight(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "WEIGHT_GREASE_PENCIL" && object(e,t,mode) && paint(e,t,"gp_weightpaint").is_some()
}
fn settings<'a>(e: &'a NativeEngine,t: &Targets) -> Rna<ba_blend::Value<'a>> {
    e.value(t.scene(e)?)?.follow("toolsettings").ok_or_else(|| ShimError::missing("scene tool settings"))
}
fn paint<'a>(e: &'a NativeEngine,t: &Targets, name: &str) -> Option<ba_blend::Value<'a>> {
    settings(e,t).ok()?.follow(name)?.field("paint")
}
fn brush(e: &NativeEngine, t: &Targets, name: &str) -> Option<Handle> {
    t.member("brush").or_else(|| {
        let v = paint(e,t,name)?.follow("brush")?;
        e.find(Kind::Brush, v.string("id.name").get(2..)?).ok()
    })
}
fn frame(e: &NativeEngine,t: &Targets) -> Rna<i32> { Ok(e.value(t.scene(e)?)?.int("r.cfra") as i32) }

use super::data_blocks::{operator_bool, operator_int};
use super::*;

mod brush;
pub(super) mod brush_assets;
pub(in crate::native_script_ops) use brush_assets::image_brush_assets;
pub(super) mod color_paint;
mod curves;
mod curves_stroke;
mod filters;
mod gesture;
mod image_paint;
mod mesh;
mod paint_curve;
mod paint_sample;
mod paint_select;
pub(in crate::native_script_ops) mod stroke;
mod topology;
mod trim;
mod uv_sculpt;

type Keywords = Map<String, Value>;
type Status = Rna<&'static str>;

macro_rules! op {
    ($id:literal, $poll:expr, $fn:expr $(, $key:literal)*) => {
        Op { id: $id, keys: &[$($key),*], poll: $poll, run: $fn }
    };
}

macro_rules! gesture_op {
    ($id:literal, $action:literal, 0 $(, $key:literal)*) => {
        op!($id, sculpt_view, gesture::run::<$action,0>, "xmin", "xmax", "ymin", "ymax", "wait_for_input", "use_front_faces_only" $(, $key)*)
    };
    ($id:literal, $action:literal, 1 $(, $key:literal)*) => {
        op!($id, sculpt_view, gesture::run::<$action,1>, "path", "use_smooth_stroke", "smooth_stroke_factor", "smooth_stroke_radius", "use_front_faces_only" $(, $key)*)
    };
    ($id:literal, $action:literal, 2 $(, $key:literal)*) => {
        op!($id, sculpt_view, gesture::run::<$action,2>, "xstart", "xend", "ystart", "yend", "flip", "cursor", "use_limit_to_segment", "use_front_faces_only" $(, $key)*)
    };
    ($id:literal, $action:literal, 3 $(, $key:literal)*) => {
        op!($id, sculpt_view, gesture::run::<$action,3>, "path", "use_front_faces_only" $(, $key)*)
    };
}

macro_rules! trim_op {
    ($id:literal, $shape:literal $(, $key:literal)*) => {
        op!($id, sculpt_view, trim::run::<$shape>, "location", "trim_mode", "use_cursor_depth", "trim_orientation",
            "trim_extrude_mode", "trim_solver", "use_front_faces_only" $(, $key)*)
    };
}

/// Settings of the brush Blender has active: the linked one, else the default Essentials asset.
/// With it, whether the brush shares the unified paint size.
pub(super) fn active_brush_settings<'a>(e: &'a NativeEngine, t: &Targets) -> Rna<Option<(ba_blend::Value<'a>, bool)>> {
    let shares = |v: ba_blend::Value<'_>| v.int("unified_paint_flags") & 1 != 0;
    match brush::brush(e, t)? {
        Some(brush) => {
            let brush = e.value(brush)?;
            Ok(Some((brush, shares(brush))))
        }
        None => Ok(brush_assets::default_essentials_settings(e, t).map(|(brush, legacy)| (brush, legacy || shares(brush)))),
    }
}

pub(super) const OPS: &[Op] = &[
    Op { id: "paint.vertex_paint", keys: color_paint::STROKE_KEYS, poll: color_paint::poll, run: color_paint::run },
    op!("brush.scale_size", available, brush::scale, "scalar"),
    op!("brush.stencil_control", brush::stencil_poll, brush::stencil_control, "mode", "texmode"),
    op!("brush.stencil_fit_image_aspect", brush::stencil_poll, brush::stencil::<false>, "use_repeat", "use_scale", "mask"),
    op!("brush.stencil_reset_transform", brush::stencil_poll, brush::stencil::<true>, "mask"),
    op!("paint.brush_colors_flip", brush::flip_poll, brush::flip),
    op!("paint.face_select_less", face_mask, mesh::select::<true,1>, "face_step"),
    op!("paint.face_select_linked", face_mask, mesh::select::<true,2>),
    op!("paint.face_select_linked_pick", face_mask, paint_select::run::<true,false>, "deselect"),
    op!("paint.face_select_loop", face_mask, paint_select::run::<true,true>, "select", "extend"),
    op!("paint.face_select_more", face_mask, mesh::select::<true,0>, "face_step"),
    op!("paint.face_vert_reveal", reveal_poll, mesh::reveal, "select"),
    op!("paint.grab_clone", brush::clone_poll, brush::grab_clone, "delta"),
    gesture_op!("paint.hide_show", 1, 0, "action", "area"),
    op!("paint.hide_show_all", sculpt_view, mesh::visibility::<0>, "action"),
    gesture_op!("paint.hide_show_lasso_gesture", 1, 1, "action", "area"),
    gesture_op!("paint.hide_show_line_gesture", 1, 2, "action", "area"),
    op!("paint.hide_show_masked", sculpt_view, mesh::visibility::<1>, "action"),
    gesture_op!("paint.hide_show_polyline_gesture", 1, 3, "action", "area"),
    gesture_op!("paint.mask_box_gesture", 0, 0, "mode", "value"),
    op!("paint.mask_flood_fill", sculpt, mesh::mask_fill, "mode", "value"),
    gesture_op!("paint.mask_lasso_gesture", 0, 1, "mode", "value"),
    gesture_op!("paint.mask_line_gesture", 0, 2, "mode", "value"),
    gesture_op!("paint.mask_polyline_gesture", 0, 3, "mode", "value"),
    op!("paint.vert_select_less", vertex_mask, mesh::select::<false,1>, "face_step"),
    op!("paint.vert_select_linked", vertex_mask, mesh::select::<false,2>),
    op!("paint.vert_select_more", vertex_mask, mesh::select::<false,0>, "face_step"),
    op!("paint.vertex_color_brightness_contrast", vertex_color, mesh::color::<0>, "brightness", "contrast"),
    op!("paint.vert_select_linked_pick", vertex_mask, paint_select::run::<false,false>, "select"),
    op!("paint.vert_select_loop", vertex_mask, paint_select::run::<false,true>, "select", "extend"),
    op!("paint.vertex_color_from_weight", color_from_weight, mesh::color::<4>),
    op!("paint.vertex_color_hsv", vertex_color, mesh::color::<1>, "h", "s", "v"),
    op!("paint.vertex_color_levels", vertex_color, mesh::color::<2>, "offset", "gain"),
    op!("paint.vertex_color_smooth", vertex_color, mesh::color::<3>),
    op!("paint.visibility_filter", sculpt_view, mesh::visibility::<3>, "action", "iterations", "auto_iteration_count"),
    op!("paint.visibility_invert", sculpt_view, mesh::visibility::<2>),
    op!("paintcurve.add_point", paint_curve::poll, paint_curve::add, "location"),
    op!("paintcurve.add_point_slide", paint_curve::poll, paint_curve::add_slide, "PAINTCURVE_OT_add_point", "PAINTCURVE_OT_slide"),
    op!("paintcurve.cursor", paint_curve::poll, paint_curve::cursor),
    op!("paintcurve.delete_point", paint_curve::poll, paint_curve::delete),
    op!("paintcurve.new", paint_curve::poll, paint_curve::new),
    op!("paintcurve.select", paint_curve::poll, paint_curve::select, "location", "toggle", "extend"),
    op!("paintcurve.slide", paint_curve::poll, paint_curve::slide, "align", "select"),
    op!("sculpt.brush_stroke", stroke::poll, stroke::stroke, "stroke", "mode", "brush_toggle", "pen_flip", "override_location", "ignore_background_click"),
    op!("sculpt.cloth_filter", sculpt, filters::cloth, "start_mouse", "area_normal_radius", "strength", "iteration_count", "event_history", "type", "force_axis", "orientation", "cloth_mass", "cloth_damping", "use_face_sets", "use_collisions"),
    op!("sculpt.color_filter", sculpt, filters::color, "start_mouse", "area_normal_radius", "strength", "iteration_count", "event_history", "type", "fill_color", "use_immediate", "use_secondary_color"),
    op!("sculpt.detail_flood_fill", topology::flood_poll, topology::flood),
    op!("sculpt.dynamic_topology_toggle", sculpt, topology::toggle),
    op!("sculpt.dyntopo_detail_size_edit", topology::dynamic_poll, topology::edit_detail),
    op!("sculpt.expand", sculpt, filters::expand, "target", "falloff_type", "invert", "use_mask_preserve", "use_falloff_gradient", "use_modify_active", "use_reposition_pivot", "max_geodesic_move_preview", "use_auto_mask", "normal_falloff_smooth"),
    gesture_op!("sculpt.face_set_box_gesture", 2, 0),
    op!("sculpt.face_set_change_visibility", sculpt, mesh::face_set_visibility, "mode", "active_face_set"),
    op!("sculpt.face_set_edit", sculpt, topology::edit_face_set, "active_face_set", "mode", "strength", "modify_hidden"),
    op!("sculpt.face_set_extract", topology::extract_poll, topology::extract_set, "add_boundary_loop", "smooth_iterations", "apply_shrinkwrap", "add_solidify"),
    gesture_op!("sculpt.face_set_lasso_gesture", 2, 1),
    gesture_op!("sculpt.face_set_line_gesture", 2, 2),
    gesture_op!("sculpt.face_set_polyline_gesture", 2, 3),
    op!("sculpt.face_sets_create", sculpt, mesh::face_set_create, "mode"),
    op!("sculpt.face_sets_init", sculpt, mesh::face_set_init, "mode", "threshold"),
    op!("sculpt.face_sets_randomize_colors", sculpt, mesh::face_set_colors),
    op!("sculpt.mask_by_color", sculpt, mesh::mask_by_color, "contiguous", "invert", "preserve_previous_mask", "threshold", "location"),
    op!("sculpt.mask_filter", sculpt, mesh::mask_filter, "filter_type", "iterations", "auto_iteration_count"),
    op!("sculpt.mask_from_boundary", sculpt, mesh::mask_boundary, "mix_mode", "mix_factor", "settings_source", "boundary_mode", "propagation_steps"),
    op!("sculpt.mask_from_cavity", sculpt, mesh::mask_cavity, "mix_mode", "mix_factor", "settings_source", "factor", "blur_steps", "use_curve", "invert"),
    op!("sculpt.mask_init", sculpt, mesh::mask_init, "mode"),
    op!("sculpt.mesh_filter", sculpt, filters::mesh, "start_mouse", "area_normal_radius", "strength", "iteration_count", "event_history", "type", "deform_axis", "orientation", "surface_smooth_shape_preservation", "surface_smooth_current_vertex", "sharpen_smooth_ratio", "sharpen_intensify_detail_strength", "sharpen_curvature_smooth_iterations"),
    op!("sculpt.optimize", sculpt, stroke::optimize),
    op!("sculpt.paint_mask_extract", topology::extract_poll, topology::extract_mask, "mask_threshold", "add_boundary_loop", "smooth_iterations", "apply_shrinkwrap", "add_solidify"),
    op!("sculpt.paint_mask_slice", topology::extract_poll, topology::slice_mask, "mask_threshold", "new_object", "fill_holes"),
    gesture_op!("sculpt.project_line_gesture", 3, 2),
    op!("sculpt.sample_detail_size", sculpt, topology::sample, "location", "mode"),
    op!("sculpt.set_persistent_base", sculpt, mesh::persistent_base),
    op!("sculpt.set_pivot_position", sculpt_view, stroke::pivot, "mode", "mouse_x", "mouse_y"),
    op!("sculpt.symmetrize", topology::no_multires, topology::symmetrize, "merge_tolerance"),
    trim_op!("sculpt.trim_box_gesture", 0, "xmin", "xmax", "ymin", "ymax", "wait_for_input"),
    trim_op!("sculpt.trim_lasso_gesture", 1, "path", "use_smooth_stroke", "smooth_stroke_factor", "smooth_stroke_radius"),
    trim_op!("sculpt.trim_line_gesture", 2, "xstart", "ystart", "xend", "yend", "flip", "cursor", "use_limit_to_segment"),
    trim_op!("sculpt.trim_polyline_gesture", 3, "path"),
    op!("sculpt.uv_sculpt_grab", uv_sculpt::poll, uv_sculpt::run::<0>, "use_invert"),
    op!("sculpt.uv_sculpt_pinch", uv_sculpt::poll, uv_sculpt::run::<1>, "use_invert"),
    op!("sculpt.uv_sculpt_relax", uv_sculpt::poll, uv_sculpt::run::<2>, "use_invert", "relax_method"),
    op!("sculpt_curves.brush_stroke", curves_stroke::poll, curves_stroke::stroke, "stroke", "mode", "brush_toggle", "pen_flip"),
    op!("sculpt_curves.min_distance_edit", curves::min_distance_poll, curves::min_distance),
    op!("sculpt_curves.select_grow", curves::poll, curves::grow, "distance"),
    op!("sculpt_curves.select_random", curves::poll, curves::random, "seed", "partial", "probability", "min", "constant_per_curve"),
];

pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("paint.image_paint", color_paint::STROKE_KEYS, image_paint::poll, image_paint::run),
    RunOp::new("paint.sample_color", &["location","merged","palette"], paint_sample::poll, paint_sample::run),
    RunOp::new("brush.asset_activate", &["asset_library_type","asset_library_identifier","relative_asset_identifier","use_toggle"], brush_assets::any, brush_assets::activate),
    RunOp::new("brush.asset_delete", &[], brush_assets::delete_poll, brush_assets::delete),
    RunOp::new("brush.asset_edit_metadata", &["catalog_path","author","description"], brush_assets::edit_poll, brush_assets::edit),
    RunOp::new("brush.asset_load_preview", &["filepath","hide_props_region","check_existing","filter_blender","filter_backup","filter_image","filter_movie","filter_python","filter_font","filter_sound","filter_text","filter_archive","filter_btx","filter_alembic","filter_usd","filter_obj","filter_volume","filter_folder","filter_blenlib","filemode","display_type","sort_method"], brush_assets::edit_poll, brush_assets::preview),
    RunOp::new("brush.asset_revert", &[], brush_assets::revert_poll, brush_assets::revert),
    RunOp::new("brush.asset_save", &[], brush_assets::save_poll, brush_assets::save),
    RunOp::new("brush.asset_save_as", &["name","asset_library_reference","catalog_path"], brush_assets::save_as_poll, brush_assets::save_as),
    RunOp::new("paintcurve.draw", &[], paint_curve::poll, paint_curve::draw),
];

fn available(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }

fn object(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    t.active(e).filter(|&h|e.value(h).is_ok_and(|ob|ob.int("type") == 1 && ob.ptr("data") != 0))
        .ok_or_else(|| ShimError::missing("no active mesh"))
}

fn sculpt(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    object(e,t).and_then(|h|e.value(h)).is_ok_and(|o| o.int("mode") & 2 != 0)
}

fn sculpt_view(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    sculpt(e,t,"") && super::viewport::region_data(e, t).is_some()
}

fn paint_mask(e: &NativeEngine, t: &Targets, mode: i64, bit: i64) -> bool {
    object(e,t).and_then(|h|e.value(h)).is_ok_and(|o| o.int("mode") & mode != 0 &&
        o.follow("data").is_some_and(|m|m.int("editflag") & bit != 0))
}

fn face_mask(e: &NativeEngine, t: &Targets, _: &str) -> bool { paint_mask(e,t,28,8) }
fn vertex_mask(e: &NativeEngine, t: &Targets, _: &str) -> bool { paint_mask(e,t,12,32) }

fn reveal_poll(e: &NativeEngine, t: &Targets, op: &str) -> bool {
    face_mask(e,t,op) || object(e,t).and_then(|h|e.value(h))
        .is_ok_and(|o|o.int("mode") & 12 != 0)
}

fn vertex_color(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    object(e,t).and_then(|h|e.value(h)).is_ok_and(|o|o.int("mode") & 4 != 0)
}

fn color_from_weight(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    object(e,t).is_ok_and(|h| {
        e.value(h).is_ok_and(|o| o.int("mode") & 12 != 0 && super::paint_edit::has_faces(o))
            && e.mesh_has_deform_verts(h).unwrap_or(false)
    })
}

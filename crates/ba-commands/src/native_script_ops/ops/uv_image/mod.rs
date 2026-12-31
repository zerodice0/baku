use super::*;
use super::animation_editor::{ViewAxis, view_axis};
use super::data_blocks::{operator_bool, operator_int, operator_string};

use crate::native_script_ops::rna::file_exr;
mod image;
pub(in crate::native_script_ops) use image::reload_tiled;
mod scopes;
mod project;
mod uv_coords;
mod uv_paths;
mod uv_selection;
mod uv_similar;
mod uv_stitch;
mod view;
mod slots;

pub(super) use view::image_size;
pub(super) use uv_selection::Settings as UvSettings;
pub(super) use uv_stitch::for_original_bounds as stitch_original_bounds;
pub(super) use project::{Camera, Corner, Triangle, projection_canvas, raster, raster_bleed, raster_screen, render_snapshot, sample, triangle_list};

type Kw = Map<String, Value>;

macro_rules! op {
    ($id:literal, $poll:path, $run:expr $(, $key:literal)*) => { Op { id: $id, keys: &[$($key),*], poll: $poll, run: $run } };
}
macro_rules! run_op {
    ($id:literal, $poll:path, $run:expr $(, $key:literal)*) => { RunOp::new($id, &[$($key),*], $poll, $run) };
}
macro_rules! file_op {
    ($id:literal, $poll:path, $run:expr $(, $key:literal)*) => { RunOp::new($id, &["filepath", "relative_path", "check_existing", "filter_blender", "filter_backup", "filter_image", "filter_movie", "filter_python", "filter_font", "filter_sound", "filter_text", "filter_archive", "filter_btx", "filter_alembic", "filter_usd", "filter_obj", "filter_volume", "filter_folder", "filter_blenlib", "filemode", "show_multiview", "use_multiview", "display_type", "sort_method" $(, $key)*], $poll, $run) };
}

pub(super) const OPS: &[Op] = &[
    op!("image.add_render_slot", slots::render_poll, slots::render::<0>),
    op!("image.clear_render_slot", slots::render_poll, slots::render::<1>),
    op!("image.remove_render_slot", slots::render_poll, slots::render::<2>),
    op!("image.cycle_render_slot", slots::render_poll, slots::render::<3>, "reverse"),
    op!("image.clear_render_border", slots::render_poll, view::render_border::<true>),
    op!("image.render_border", slots::render_poll, view::render_border::<false>, "xmin", "xmax", "ymin", "ymax", "wait_for_input"),
    op!("image.tile_add", slots::tiled, slots::tile_add, "number", "count", "label", "fill", "color", "generated_type", "width", "height", "float", "alpha"),
    op!("image.view_all", view::window, view::frame_all::<false>, "fit_view"),
    op!("image.view_center_cursor", view::cursor, view::center_cursor),
    op!("image.view_cursor_center", view::cursor_window, view::frame_all::<true>, "fit_view"),
    op!("image.view_pan", view::editor, view::pan, "offset"),
    op!("image.view_selected", view::selected_poll, view::frame_selected),
    op!("image.view_zoom", view::window, view::zoom::<0>, "factor", "use_cursor_init"),
    op!("image.view_zoom_border", view::window, view::zoom_border, "xmin", "xmax", "ymin", "ymax", "wait_for_input", "zoom_out"),
    op!("image.view_zoom_in", view::window, view::zoom::<1>, "location"),
    op!("image.view_zoom_out", view::window, view::zoom::<2>, "location"),
    op!("image.view_zoom_ratio", view::window, view::zoom::<3>, "ratio"),
    op!("image.view_ndof", view::window, view::ndof),
    op!("palette.join", scopes::join_poll, scopes::join, "palette"),
    op!("texture.slot_copy", slots::texture_poll, slots::texture::<0>),
    op!("texture.slot_paste", any, slots::texture::<1>),
    op!("texture.slot_move", any, slots::texture::<2>, "type"),
    op!("uv.arrange_islands", uv_selection::edit_poll, uv_coords::arrange, "initial_position", "axis", "align", "order", "margin"),
    op!("uv.custom_region_set", uv_selection::poll, uv_selection::custom_region, "xmin", "xmax", "ymin", "ymax", "wait_for_input"),
    op!("uv.select", uv_selection::edit_poll, uv_selection::pick, "extend", "deselect", "toggle", "deselect_all", "select_passthrough", "location"),
    op!("uv.select_box", uv_selection::poll, uv_selection::gesture::<0>, "pinned", "xmin", "xmax", "ymin", "ymax", "wait_for_input", "mode"),
    op!("uv.select_circle", uv_selection::poll, uv_selection::gesture::<1>, "x", "y", "radius", "wait_for_input", "mode"),
    op!("uv.select_edge_ring", uv_selection::edit_poll, uv_selection::walk::<true>, "extend", "location"),
    op!("uv.select_lasso", uv_selection::poll, uv_selection::gesture::<2>, "path", "use_smooth_stroke", "smooth_stroke_factor", "smooth_stroke_radius", "mode"),
    op!("uv.select_less", uv_selection::poll, uv_selection::grow::<false>),
    op!("uv.select_loop", uv_selection::edit_poll, uv_selection::walk::<false>, "extend", "location"),
    op!("uv.select_more", uv_selection::poll, uv_selection::grow::<true>),
    op!("uv.select_mode", uv_selection::poll, uv_selection::mode, "type"),
    op!("uv.select_similar", uv_selection::poll, uv_similar::select, "type", "compare", "threshold"),
    op!("uv.shortest_path_pick", uv_selection::poll, uv_paths::select::<true>, "use_face_step", "use_topology_distance", "use_fill", "skip", "nth", "offset", "object_index", "index"),
    op!("uv.shortest_path_select", uv_selection::poll, uv_paths::select::<false>, "use_face_step", "use_topology_distance", "use_fill", "skip", "nth", "offset"),
    op!("uv.snap_selected", uv_selection::poll, uv_coords::snap, "target"),
    op!("uv.stitch", uv_selection::edit_poll, uv_stitch::stitch, "use_limit", "snap_islands", "limit", "static_island", "active_object_index", "midpoint_snap", "clear_seams", "mode", "stored_mode", "selection", "objects_selection_count"),
];

pub(super) const RUN_OPS: &[RunOp] = &[
    run_op!("image.clipboard_copy", image::has_pixels, image::clip_copy),
    run_op!("image.clipboard_paste", view::editor, image::clip_paste),
    run_op!("image.curves_point_set", scopes::curve_poll, scopes::sample::<true>, "point", "size"),
    run_op!("image.external_edit", any, project::external_edit, "filepath"),
    run_op!("image.project_edit", any, project::project_edit),
    run_op!("image.project_apply", any, project::project_apply),
    run_op!("paint.image_from_view", project::from_view_poll, project::from_view, "filepath"),
    run_op!("paint.project_image", any, project::paint_project, "image"),
    run_op!("image.read_viewlayers", view::editor, project::read_viewlayers),
    file_op!("image.file_browse", image::editable, image::replace::<true>, "hide_props_region"),
    run_op!("image.flip", image::editable_pixels, image::transform::<0>, "use_flip_x", "use_flip_y"),
    run_op!("image.invert", image::editable_pixels, image::transform::<2>, "invert_r", "invert_g", "invert_b", "invert_a"),
    run_op!("image.match_movie_length", any, image::match_movie),
    file_op!("image.open", any, image::open::<false>, "directory", "files", "hide_props_region", "allow_path_tokens", "use_sequence_detection", "use_udim_detecting"),
    run_op!("image.open_images", view::editor, image::open::<true>, "directory", "files", "relative_path", "use_sequence_detection", "use_udim_detection"),
    run_op!("image.reload", any, image::reload),
    file_op!("image.replace", image::unpacked, image::replace::<false>, "hide_props_region"),
    run_op!("image.resize", image::editable_pixels, image::transform::<3>, "size", "all_udims"),
    run_op!("image.rotate_orthogonal", image::editable_pixels, image::transform::<1>, "degrees"),
    run_op!("image.sample", scopes::sample_poll, scopes::sample::<false>, "size"),
    run_op!("image.sample_line", view::window, scopes::line, "xstart", "ystart", "xend", "yend", "flip", "cursor"),
    run_op!("image.save", image::has_pixels, image::save::<0>),
    run_op!("image.save_all_modified", image::dirty, image::save::<2>),
    file_op!("image.save_as", image::has_pixels, image::save::<1>, "save_as_render", "copy", "allow_path_tokens"),
    run_op!("image.save_sequence", image::has_pixels, image::save::<3>),
    run_op!("palette.extract_from_image", scopes::extract_poll, scopes::extract, "threshold"),
];

fn any(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }
pub(super) fn space(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.member("space_data").filter(|&h| e.value(h).is_ok_and(|v| v.ty() == "SpaceImage"))
        .or_else(|| t.area_space(e).filter(|&(ty, _)| ty == 6).map(|(_, h)| h))
}
fn active_image(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.member("edit_image").or(t.image).filter(|&h| e.value(h).is_ok_and(|v| v.ty() == "Image"))
        .or_else(|| e.ptr(space(e, t)?, "image").ok().flatten())
}
fn number(k: &Kw, key: &str, default: f32) -> Rna<f32> {
    k.get(key).map_or(Ok(default), |v| v.as_f64().map(|n| n as f32).filter(|n| n.is_finite())
        .ok_or_else(|| ShimError::value(format!("{key} expects a finite number"))))
}
fn vector<const N: usize>(k: &Kw, key: &str, default: [f32; N]) -> Rna<[f32; N]> {
    let Some(v) = k.get(key) else { return Ok(default); };
    let invalid = || ShimError::value(format!("{key} expects {N} finite numbers"));
    let arr = v.as_array().filter(|a| a.len() == N).ok_or_else(invalid)?;
    let mut out = [0.; N];
    for (x, a) in out.iter_mut().zip(arr) { *x = a.as_f64().map(|v| v as f32).filter(|v| v.is_finite()).ok_or_else(invalid)?; }
    Ok(out)
}
pub(super) fn axes(e: &NativeEngine, t: &Targets) -> Rna<(ViewAxis, ViewAxis)> {
    let region = e.value(t.region.ok_or_else(|| ShimError::missing("no image editor region"))?)?;
    Ok((view_axis(region, true)?, view_axis(region, false)?))
}
fn region_mapping(e: &NativeEngine, t: &Targets) -> Rna<impl Fn([f32; 2]) -> [f32; 2] + use<>> {
    let region = e.value(t.region.ok_or_else(|| ShimError::missing("no image editor region"))?)?;
    let axes = [
        ("v2d.cur.xmin", "v2d.cur.xmax", "v2d.mask.xmin", "v2d.mask.xmax"),
        ("v2d.cur.ymin", "v2d.cur.ymax", "v2d.mask.ymin", "v2d.mask.ymax"),
    ].map(|(min, max, mask_min, mask_max)| {
        let start = region.float(min);
        let from = region.int(mask_min);
        (start, region.float(max) - start, from as f32, (region.int(mask_max) - from) as f32)
    });
    // Blender also evaluates this mapping before a headless region has been
    // laid out. Its saved zero-width masks produce NaNs, not a polling error.
    Ok(move |point: [f32; 2]| std::array::from_fn(|i| {
        let (start, span, from, pixels) = axes[i];
        start + span * (point[i] - from) / pixels
    }))
}
fn region_border(e: &NativeEngine, k: &Kw, t: &Targets) -> Rna<[f32; 4]> {
    let map = region_mapping(e, t)?;
    let [xmin, ymin] = map([operator_int(k, "xmin", 0)? as f32, operator_int(k, "ymin", 0)? as f32]);
    let [xmax, ymax] = map([operator_int(k, "xmax", 0)? as f32, operator_int(k, "ymax", 0)? as f32]);
    Ok([xmin, xmax, ymin, ymax])
}
pub(super) use uv_selection::rip;

pub(super) fn event_position(t: &Targets) -> Rna<Option<[f32; 2]>> {
    if !t.invoked() { return Ok(None); }
    let Some(v) = t.member_value("event") else { return Ok(None); };
    let Some(v) = v.as_object() else { return Err(ShimError::value("event expects a record")); };
    if !v.contains_key("mouse_region_x") || !v.contains_key("mouse_region_y") { return Ok(None); }
    Ok(Some([number(v, "mouse_region_x", 0.)?, number(v, "mouse_region_y", 0.)?]))
}

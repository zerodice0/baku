use super::*;
use super::super::object_author::{place, placement, session_id};
use super::super::viewport::{Viewport, region_data};
use glam::{EulerRot, Mat4, Quat, Vec2, Vec3, Vec4};
use std::{collections::HashSet, path::Path};

mod mode_pick;

pub(super) fn region_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    view_space(e, t).is_some() && region_data(e, t).is_some()
}

fn viewport(e: &NativeEngine, t: &Targets) -> Option<Viewport> {
    Viewport::from_context(e, t).ok()
}

fn event_point(t: &Targets, end: bool) -> Option<Vec2> {
    let event = t.member_value("event")?;
    let get = |x: &str, y: &str| Some(Vec2::new(event.get(x)?.as_f64()? as f32, event.get(y)?.as_f64()? as f32));
    if end {
        if let Some(point) = event.get("path").and_then(Value::as_array).and_then(|p| p.last())
            && let (Some(x), Some(y)) = (point["x"].as_f64(), point["y"].as_f64())
        { return Some(Vec2::new(x as f32, y as f32)); }
        if let Some(point) = get("end_mouse_region_x", "end_mouse_region_y") { return Some(point); }
    }
    get("mouse_region_x", "mouse_region_y")
}

fn hit(e: &NativeEngine, view: &Viewport, pixel: Vec2) -> Rna<Option<(Handle, Vec3, Vec3, i32)>> {
    let Some(layer) = view.view_layer() else { return Ok(None); };
    let Some((start, end)) = view.clipped_ray(pixel) else { return Ok(None); };
    let delta = end - start;
    let distance = delta.length();
    if distance == 0.0 { return Ok(None); }
    Ok(e.scene_ray_cast_layer_view(layer, view.view_visibility(), start.to_array(), delta.to_array(), distance)?.map(|hit| {
        (hit.object, Vec3::from_array(hit.position), Vec3::from_array(hit.normal), hit.polygon)
    }))
}

fn cursor_location(e: &NativeEngine, t: &Targets) -> Rna<Vec3> {
    Ok(Vec3::from_array(e.value(t.scene(e)?)?.floats("cursor.location")))
}

fn on_depth_plane(view: &Viewport, pixel: Vec2, depth: Vec3) -> Option<Vec3> {
    let value = view.world_at(pixel, depth);
    value.is_finite().then_some(value)
}

fn named_id(e: &NativeEngine, a: &Map<String, Value>, kind: Kind) -> Rna<Option<Handle>> {
    if a.get("session_uid").and_then(Value::as_u64).is_some_and(|u| u != 0) {
        return Ok(session_id(e, a, kind).ok().flatten());
    }
    let name = text(a, "name", "")?;
    Ok((!name.is_empty()).then(|| e.find(kind, name).ok()).flatten())
}

pub(super) fn drop_material(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(pixel) = event_point(t, true) else { return Ok("PASS_THROUGH"); };
    let Some(view) = viewport(e, t) else { return Ok("CANCELLED"); };
    let Some((object, _, _, face)) = hit(e, &view, pixel)? else { return Ok("CANCELLED"); };
    let Some(material) = named_id(e, a, Kind::Material)? else { return Ok("CANCELLED"); };
    let slots = e.material_slots(object)?;
    if slots.is_empty() { e.append_empty_material_slot(object)?; }
    let mut index = 0;
    if face >= 0 && e.value(object)?.int("type") == 1 {
        let mesh = e.mesh_read(object)?;
        index = mesh.material_indices.get(face as usize).copied().unwrap_or(0).max(0) as usize;
        index = index.min(slots.len().saturating_sub(1));
    }
    if e.value(object)?.follow("data").is_some_and(|d| d.ptr("id.lib") != 0) {
        e.set_material_slot_link(object, index, "OBJECT")?;
    }
    e.set_material_slot(object, index, Some(material))?;
    Ok("FINISHED")
}

pub(super) fn drop_geometry(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let Some(pixel) = event_point(t, true) else { return Ok("PASS_THROUGH"); };
    let Some(view) = viewport(e, t) else { return Ok("CANCELLED"); };
    let Some((object, ..)) = hit(e, &view, pixel)? else { return Ok("CANCELLED"); };
    let Some(tree) = named_id(e, a, Kind::ShaderNodeTree)? else { return Ok("CANCELLED"); };
    let row = e.value(tree)?;
    if row.int("type") != 3 || !e.accepts_object_modifier(object, "NODES") { return Ok("CANCELLED"); }
    if e.tree_interface_sockets(tree)?.into_iter().find(|s| s.4).is_some_and(|s| s.2 != "NodeSocketGeometry") {
        warnings.push("The first output must be a geometry socket".into());
        return Ok("CANCELLED");
    }
    let name = row.id_name().to_owned();
    let hidden = !flag(a, "show_datablock_in_modifier", true)?;
    let hide_manage = row.follow("geometry_node_asset_traits").is_some_and(|x| x.int("flag") & (1 << 11) != 0);
    let modifier = e.add_object_modifier(object, "NODES", Some(&name))?;
    e.set_ptr(modifier, "node_group", Some(tree))?;
    e.object_nodes_set_display_flags(modifier, hidden, hide_manage)?;
    Ok("FINISHED")
}

pub(super) fn empty_image_add(r: &mut Run<'_>, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.active(r.engine).is_some_and(|ob| r.engine.value(ob).is_ok_and(|v| v.int("mode") != 0)) { return Ok("CANCELLED"); }
    let view = viewport(r.engine, t);
    let image = if let Some(image) = named_id(r.engine, a, Kind::Image)? { image } else {
        let path_arg = text(a, "filepath", "")?;
        if path_arg.is_empty() { return Ok(if event_point(t, false).is_some() { "RUNNING_MODAL" } else { "CANCELLED" }); }
        let expanded = crate::expand_path(path_arg, &r.engine.file_path()).map_err(|e| ShimError::invalid(e.message))?;
        if !r.jail.exists(&expanded).map_err(|err| ShimError::invalid(err.message))? { return Ok("CANCELLED"); }
        let resolved = r.jail.resolve("read_bytes", &expanded, false).map_err(ShimError::invalid)?;
        if let Some(h) = r.engine.items(Kind::Image).into_iter().find(|&h| r.engine.image_filepath(h).is_ok_and(|p| {
            crate::expand_path(&p, &r.engine.file_path()).is_ok_and(|abs| abs == expanded)
        })) { h } else {
            let movie = resolved.extension().and_then(|s| s.to_str()).is_some_and(|ext| {
                matches!(ext.to_ascii_lowercase().as_str(), "mp4" | "mov" | "m4v" | "mkv" | "webm" | "avi" | "mpeg" | "mpg" | "ts" | "mts" | "m2ts" | "wmv" | "flv")
            });
            let pixels = if movie { None } else {
                let bytes = r.jail.read_bytes("read_bytes", &expanded, 0, None, u64::MAX, u64::MAX)
                    .map_err(|err| ShimError::invalid(err.message))?;
                Some(ba_core::dom::media::decode_bounded_image_pixels(&bytes)?)
            };
            let [width, height] = if let Some(p) = pixels.as_ref() { [p.width, p.height] }
                else { ba_edit::codec::movie_info(&resolved).map_err(|err| ShimError::invalid(err.to_string()))?.size };
            let name = Path::new(path_arg).file_name().and_then(|name| name.to_str()).unwrap_or("Image");
            let image = r.engine.create(Kind::Image, name)?;
            let stored = r.engine.object_relative_file_path(&resolved.to_string_lossy(), flag(a, "relative_path", true)?);
            r.engine.set_image_external_meta(image, &stored, width, height)?;
            if movie { r.engine.apidata_image_movie_meta(image)?; }
            if let Some(px) = pixels { r.engine.apidata_remember_pixels(image, 0, Some(resolved.clone()), px); }
            r.commands.media_imported(r.engine, Some(&resolved));
            image
        }
    };
    let mut args = a.clone();
    let invoked = event_point(t, false);
    if let Some(pixel) = invoked && let Some(view) = view.as_ref() {
        if let Some((object, ..)) = hit(r.engine, view, pixel)? && r.engine.value(object)?.int("type") == 0 {
            r.engine.set_ptr(object, "data", Some(image))?;
            r.engine.set_str(object, "empty_display_type", "IMAGE")?;
            return Ok("FINISHED");
        }
        if let Some(location) = on_depth_plane(view, pixel, cursor_location(r.engine, t)?) {
            args.insert("location".into(), json!(location.to_array()));
        }
    }
    if text(&args, "align", if invoked.is_some() { "VIEW" } else { "WORLD" })? == "VIEW" {
        if !args.contains_key("rotation") && let Some(view) = view.as_ref() {
            let (x, y, z) = Quat::from_mat4(&view.inverse_view).to_euler(EulerRot::XYZ);
            args.insert("rotation".into(), json!([x, y, z]));
        }
        args.insert("align".into(), json!("WORLD"));
    }
    let mut placement = placement(r.engine, &args, t)?;
    placement.scale = None;
    let object = place(r.engine, "Empty", None, &placement)?;
    r.engine.set_ptr(object, "data", Some(image))?;
    let perspective = view.as_ref().is_some_and(|v| v.is_perspective);
    r.engine.object_initialize_image_empty(object, flag(a, "background", invoked.is_some() && !perspective)?, perspective)?;
    Ok("FINISHED")
}

fn normalized_columns(mut m: Mat4) -> Mat4 {
    for column in [&mut m.x_axis, &mut m.y_axis, &mut m.z_axis] {
        let magnitude = column.truncate().length();
        if magnitude != 0.0 { *column /= magnitude; }
    }
    m
}

fn matrix_arg(v: &Value) -> Rna<Mat4> {
    if let Ok(flat) = serde_json::from_value::<[f32; 16]>(v.clone()) { return Ok(Mat4::from_cols_array(&flat)); }
    let columns = serde_json::from_value::<[[f32; 4]; 4]>(v.clone()).map_err(|_| ShimError::value("matrix expects a 4x4 matrix"))?;
    Ok(Mat4::from_cols(Vec4::from(columns[0]), Vec4::from(columns[1]), Vec4::from(columns[2]), Vec4::from(columns[3])))
}

pub(super) fn transform_to_mouse(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(active) = named_id(e, a, Kind::Object)?.or_else(|| t.active(e)) else { return Ok("CANCELLED"); };
    if e.value(active)?.ptr("id.lib") != 0 { return Ok("FINISHED"); }
    let active_world = Mat4::from_cols_array(&e.object_world_matrix(active)?);
    let delta = if let Some(matrix) = a.get("matrix") {
        let world = normalized_columns(active_world);
        if world.determinant() == 0.0 { return Ok("CANCELLED"); }
        normalized_columns(matrix_arg(matrix)?) * world.inverse()
    } else {
        let point = match (a.get("drop_x").and_then(Value::as_f64), a.get("drop_y").and_then(Value::as_f64)) {
            (Some(x), Some(y)) if x >= 0.0 && y >= 0.0 => Some(Vec2::new(x as f32, y as f32)),
            _ => event_point(t, true),
        };
        let Some((view, point)) = viewport(e, t).zip(point) else { return Ok("FINISHED"); };
        let Some(location) = on_depth_plane(&view, point, cursor_location(e, t)?) else { return Ok("CANCELLED"); };
        Mat4::from_translation(location - active_world.w_axis.truncate())
    };
    let selected = t.selected(e)?;
    let ids: HashSet<_> = selected.iter().map(|&h| h.old()).collect();
    for object in selected {
        let record = e.value(object)?;
        if record.ptr("id.lib") != 0 { continue; }
        let mut parent = record.follow("parent");
        let mut visited = HashSet::new();
        let mut follows = false;
        while let Some(p) = parent {
            if !visited.insert(p.old()) { break; }
            if ids.contains(&p.old()) { follows = true; break; }
            parent = p.follow("parent");
        }
        if follows { continue; }
        if a.contains_key("matrix") && delta.x_axis == Vec4::X && delta.y_axis == Vec4::Y && delta.z_axis == Vec4::Z {
            let next = Vec3::from_array(record.floats("loc")) + delta.w_axis.truncate();
            e.set_vec(object, "location", &next.to_array())?;
        } else {
            let world = Mat4::from_cols_array(&e.object_world_matrix(object)?);
            e.set_vec(object, "matrix_world", &(delta * world).to_cols_array())?;
        }
    }
    Ok("FINISHED")
}

fn axis_target_object(e: &NativeEngine, object: Handle) -> bool {
    e.value(object).is_ok_and(|row| row.int("type") == 11 || row.int("type") == 10 && row.follow("data").is_some_and(|light| matches!(light.int("type"), 1 | 2 | 4)))
}

pub(super) fn transform_axis_target(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(pixel) = event_point(t, true) else { return Ok("PASS_THROUGH"); };
    let Some(active) = t.active(e).filter(|&h| axis_target_object(e, h)) else { return Ok("PASS_THROUGH"); };
    let Some(view) = viewport(e, t) else { return Ok("CANCELLED"); };
    let start = event_point(t, false).unwrap_or(pixel);
    let initial = hit(e, &view, start)?;
    let same = pixel == start;
    let end = if same { initial } else { hit(e, &view, pixel)? };
    let Some(goal) = end.map(|h| h.1).or_else(|| initial.and_then(|h| on_depth_plane(&view, pixel, h.1))) else { return Ok("CANCELLED"); };
    let translate = t.member_value("event").and_then(|e| e.get("ctrl")).and_then(Value::as_bool).unwrap_or(false);
    let mut selection = super::super::object_edit::editable_selection(e, t)?;
    selection.retain(|&ob| ob != active && axis_target_object(e, ob));
    selection.insert(0, active);
    for object in selection {
        let mut world = Mat4::from_cols_array(&e.object_world_matrix(object)?);
        let axis = world.z_axis.truncate().normalize_or_zero();
        let mut position = world.w_axis.truncate();
        if translate && let Some((_, start, start_normal, _)) = initial {
            let distance = position.distance(start) * axis.dot(start_normal).abs();
            position = goal + end.map_or(axis, |h| h.2) * distance;
        }
        if let Some(direction) = (position - goal).try_normalize() && axis != Vec3::ZERO {
            let turn = Mat4::from_quat(Quat::from_rotation_arc(axis, direction));
            world = turn * world;
        }
        world.w_axis = position.extend(1.0);
        e.set_vec(object, "matrix_world", &world.to_cols_array())?;
    }
    Ok("FINISHED")
}

pub(super) fn transfer_mode_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode != "OBJECT" && t.active(e).is_some() && region_poll(e, t, mode)
}

pub(super) fn transfer_mode(r: &mut Run<'_>, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let Some(pixel) = event_point(t, true) else { return Ok("PASS_THROUGH"); };
    let Some(view) = viewport(r.engine, t) else { return Ok("CANCELLED"); };
    let Some((target, location)) = mode_pick::pick(r.engine, &view, pixel)? else {
        warnings.push("No target object to transfer the mode to".into());
        return Ok("CANCELLED");
    };
    let source = require_active(r.engine, t)?;
    if target == source || r.engine.value(target)?.ptr("id.lib") != 0 || r.engine.value(source)?.ptr("id.lib") != 0 { return Ok("CANCELLED"); }
    let mode = r.object_mode(source).to_owned();
    let bits = r.engine.value(source)?.int("mode") as i32;
    let ty = r.engine.value(target)?.int("type");
    let compatible = match bits {
        1 => matches!(ty, 1 | 2 | 3 | 4 | 5 | 22 | 25 | 27 | 28 | 30),
        2 | 4 | 8 | 16 | 32 => ty == 1,
        64 => ty == 25,
        256 | 512 | 1024 | 2048 => ty == 30,
        4096 => ty == 27,
        _ => false,
    };
    if !compatible || bits != 64 && r.engine.value(target)?.ptr("id.override_library") != 0 { return Ok("CANCELLED"); }
    let flash = flag(a, "use_flash_on_transfer", true)?;
    let layer = view.view_layer().ok_or_else(|| ShimError::missing("no view layer"))?;
    let edit_objects = if bits == 1 {
        r.engine.value(layer)?.list("object_bases").filter_map(|base| {
            let object = base.follow("object")?;
            (object.old() != source.old() && object.int("mode") & 1 != 0)
                .then(|| r.engine.find(Kind::Object, object.id_name()).ok()).flatten()
        }).collect::<Vec<_>>()
    } else { Vec::new() };
    for object in std::iter::once(source).chain(edit_objects) {
        if r.engine.value(object)?.int("type") == 1 {
            if bits == 1 { r.engine.mesh_finish_edit_uv_selection(object)?; }
            r.engine.mesh_set_edit_mode(object, 0)?;
        } else { r.engine.set_i32(object, "mode", 0)?; }
        r.modes.remove(&object.old());
    }
    r.engine.select_in_layer(layer, &[target], Some(target))?;
    if ty == 25 { r.engine.ensure_object_pose(target)?; }
    if ty == 1 && bits == 1 { r.engine.mesh_set_edit_mode(target, bits)?; }
    else { r.engine.set_i32(target, "mode", bits)?; }
    r.modes.insert(target.old(), mode);
    let paint_pivot = matches!(bits, 2 | 4 | 8 | 16).then(|| location.to_array());
    r.engine.object_record_mode_transfer_view(target, flash, paint_pivot);
    Ok("FINISHED")
}

pub(super) fn voxel_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode != "EDIT" && region_poll(e, t, mode) && active_editable(e, t, mode) && t.active(e).is_some_and(|h| {
        e.value(h).is_ok_and(|row| row.int("type") == 1 && !row.list("modifiers").any(|m| m.ty() == "MultiresModifierData")
            && row.follow("data").is_some_and(|mesh| mesh.ptr("id.lib") == 0 && mesh.ptr("id.override_library") == 0))
    })
}

pub(super) fn voxel_size(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(start) = event_point(t, false) else { return Ok("PASS_THROUGH"); };
    if t.member_value("event").and_then(|v| v.get("cancel")).and_then(Value::as_bool) == Some(true) { return Ok("FINISHED"); }
    let Some(view) = viewport(e, t) else { return Ok("CANCELLED"); };
    let end = event_point(t, true).unwrap_or(start);
    let object = require_active(e, t)?;
    let Some(mesh) = e.ptr(object, "data")? else { return Ok("CANCELLED"); };
    let geometry = e.mesh_read(object)?;
    let (min, max) = geometry.positions.iter().copied().map(Vec3::from_array).fold((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)), |(min, max), p| (min.min(p), max.max(p)));
    let world = Mat4::from_cols_array(&e.object_world_matrix(object)?);
    let normal = world.inverse().transform_vector3(view.inverse_view.z_axis.truncate()).abs();
    let dimensions = max - min;
    let maximum = 0.5 * if normal.x >= normal.y && normal.x >= normal.z { dimensions.y.max(dimensions.z) }
        else if normal.y >= normal.z { dimensions.x.max(dimensions.z) } else { dimensions.x.max(dimensions.y) };
    if !maximum.is_finite() || maximum <= 0.0 { return Ok("CANCELLED"); }
    let minimum = maximum / 500.0;
    let floor = minimum.max(0.0001).min(maximum);
    let initial = e.value(mesh)?.float("remesh_voxel_size").clamp(floor, maximum);
    let slow = t.member_value("event").and_then(|v| v.get("shift")).and_then(Value::as_bool).unwrap_or(false);
    let value = (initial + (start.x - end.x) * (minimum * 0.25) * if slow { 0.05 } else { 1.0 }).clamp(floor, maximum);
    e.set_f64(mesh, "remesh_voxel_size", f64::from(value))?;
    Ok("FINISHED")
}

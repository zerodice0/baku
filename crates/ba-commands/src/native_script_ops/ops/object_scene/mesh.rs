use super::*;
use super::super::object_edit::editable_selection;
use crate::handlers::assets::{Journal, SessionFiles};
use crate::native_assets_ops::files::{FileHost, Output};
use std::{collections::HashSet, path::Path};

pub(super) fn weights_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    matches!(mode, "EDIT" | "WEIGHT_PAINT") && active_editable(e, t, mode)
        && t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|o| o.int("type") == 1 && o.follow("data").is_some_and(|d| d.ptr("id.lib") == 0)))
}

pub(super) fn smooth_weights(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let group = choice(a, "group_select_mode", "ACTIVE", &["ACTIVE", "ALL", "BONE_SELECT", "BONE_DEFORM", "BONE_DEFORM_OFF"])?;
    let factor = number(a, "factor", 0.5, 0.0, 1.0)?;
    let iterations = count(a, "repeat", 1, 1, 10000)?;
    let expand = number(a, "expand", 0.0, -1.0, 1.0)?;
    let active = require_active(e, t)?;
    let mode = e.value(active)?.int("mode");
    let mut visited = HashSet::new();
    let mut found = false;
    let selection = t.member_list("objects_in_mode").map_or_else(|| t.selected(e), |ids| Ok(ids.to_vec()))?;
    for object in [active].into_iter().chain(selection) {
        let row = e.value(object)?;
        if row.int("type") != 1 || row.ptr("id.lib") != 0 || row.int("mode") != mode { continue; }
        if visited.insert(row.ptr("data")) {
            found |= e.object_smooth_group_weights(object, group, factor, iterations, expand)?;
        }
    }
    Ok(status(found))
}

pub(super) fn layout_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.int("type") == 1 && v.ptr("data") != 0))
}

pub(super) fn transfer_layout(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let active = require_active(e, t)?;
    if let Some(modifier) = named_modifier(e, a, t, active, "DataTransferModifierData")? {
        let Some(source) = e.ptr(modifier, "ob_source")? else { return Ok("CANCELLED"); };
        let dst = e.value(active)?;
        if dst.ptr("id.lib") != 0 || dst.ptr("id.override_library") != 0 || source == active { return Ok("CANCELLED"); }
        let row = e.value(modifier)?;
        let mask = row.int("data_types");
        let rule = |field| std::array::from_fn::<_, 4, _>(|i| row.field(field).and_then(|v| v.at(i)).map_or(0, |v| v.int("")));
        e.object_transfer_data_layout(source, active, mask, rule("layers_select_src"), rule("layers_select_dst"), false)?;
        return Ok("FINISHED");
    }
    if t.invoked() { return Ok("INTERFACE"); }
    let types = ["VGROUP_WEIGHTS", "BEVEL_WEIGHT_VERT", "COLOR_VERTEX", "SHARP_EDGE", "SEAM", "CREASE", "BEVEL_WEIGHT_EDGE", "FREESTYLE_EDGE", "CUSTOM_NORMAL", "COLOR_CORNER", "UV", "SMOOTH", "FREESTYLE_FACE"];
    let mask = if a.contains_key("data_type") { match choice(a, "data_type", types[0], &types)? {
        "VGROUP_WEIGHTS" => 1, "BEVEL_WEIGHT_VERT" => 1 << 3, "COLOR_VERTEX" => 1 << 16 | 1 << 27,
        "SHARP_EDGE" => 1 << 8, "SEAM" => 1 << 9, "CREASE" => 1 << 10, "BEVEL_WEIGHT_EDGE" => 1 << 11,
        "FREESTYLE_EDGE" => 1 << 12, "CUSTOM_NORMAL" => 1 << 17, "COLOR_CORNER" => 1 << 28 | 1 << 29,
        "UV" => 1 << 24, "SMOOTH" => 1 << 25, "FREESTYLE_FACE" => 1 << 26, _ => unreachable!(),
    } } else { 0 };
    let src = layer_rule(a, "layers_select_src", true)?;
    if matches!(src, -257 | -258) {
        let object = e.value(active)?;
        let pose_rig = |rig: ba_blend::Value<'_>| rig.int("type") == 25 && rig.ptr("pose") != 0 && rig.int("mode") & 64 != 0;
        let valid = mask == 1 && (object.list("modifiers").filter(|m| m.ty() == "ArmatureModifierData")
            .filter_map(|m| m.follow("object")).any(pose_rig)
            || (object.int("partype") & 15 == 4 && object.follow("parent").is_some_and(pose_rig)));
        if !valid { return Err(ShimError::value("bone layer selection requires vertex groups on a pose-armature mesh")); }
    }
    let dst = layer_rule(a, "layers_select_dst", false)?;
    if src < -1 && dst == -1 && a.contains_key("layers_select_dst") {
        return Err(ShimError::value("ACTIVE destination requires a single source layer"));
    }
    let delete = flag(a, "use_delete", false)?;
    let source_data = e.value(active)?.ptr("data");
    for target in editable_selection(e, t)? {
        let row = e.value(target)?;
        if target != active && row.int("type") == 1 && row.ptr("data") != source_data
            && row.follow("data").is_some_and(|d| d.ptr("id.lib") == 0)
        {
            e.object_transfer_data_layout(active, target, mask, [src; 4], [dst; 4], delete)?;
        }
    }
    Ok("FINISHED")
}

fn layer_rule(args: &Map<String, Value>, key: &str, source: bool) -> Rna<i64> {
    if let Some(index) = args.get(key).and_then(Value::as_i64).filter(|&i| i >= 0) { return Ok(index); }
    Ok(if source {
        match choice(args, key, "ACTIVE", &["ACTIVE", "ALL", "BONE_SELECT", "BONE_DEFORM"])? {
            "ALL" => -2, "BONE_SELECT" => -257, "BONE_DEFORM" => -258, _ => -1,
        }
    } else {
        match choice(args, key, "ACTIVE", &["ACTIVE", "NAME", "INDEX"])? {
            "NAME" => -2, "INDEX" => -3, _ => -1,
        }
    })
}

pub(super) fn modifier_convert(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let object = require_active(e, t)?;
    let Some(modifier) = named_modifier(e, a, t, object, "ParticleSystemModifierData")? else { return Ok("CANCELLED"); };
    if e.value(object)?.int("mode") & (1 << 5) != 0 || !e.value(modifier)?.follow("psys").and_then(|s| s.follow("part")).is_some_and(|p| p.int("ren_as") == 6) {
        return Ok("CANCELLED");
    }
    let Some(system) = e.ptr(modifier, "psys")? else { return Ok("CANCELLED"); };
    let (cache, notes) = match e.particle_frame_data(system, None) {
        Ok(cache) => cache,
        Err(err) => { warnings.push(err.to_string()); return Ok("CANCELLED"); }
    };
    warnings.extend(notes);
    let (Some(points), Some(offsets)) = (cache["paths"].as_array(), cache["offsets"].as_array()) else { return Ok("CANCELLED"); };
    let mut geometry = MeshGeometry { face_offsets: vec![0], ..Default::default() };
    let mut roots = Vec::new();
    let indices = cache["path_indices"].as_array();
    let parent_count = cache["parent_count"].as_u64().unwrap_or(0);
    let have_children = indices.is_some_and(|ids| ids.iter().any(|v| v.as_u64().is_some_and(|i| i >= parent_count)));
    let draw_parent = e.value(system)?.follow("part").is_some_and(|p| p.int("draw") & (1 << 8) != 0);
    for (i, pair) in offsets.windows(2).enumerate() {
        if have_children && !draw_parent && indices.and_then(|ids| ids.get(i)).and_then(Value::as_u64).is_some_and(|index| index < parent_count) { continue; }
        let Some(start) = pair[0].as_u64().and_then(|i| usize::try_from(i).ok()) else { continue; };
        let Some(end) = pair[1].as_u64().and_then(|i| usize::try_from(i).ok()) else { continue; };
        let Some(strand) = points.get(start..end).filter(|p| p.len() >= 2) else { continue; };
        let edge_start = i32::try_from(geometry.positions.len()).map_err(|_| ShimError::range("particle path vertex index overflow"))?;
        for point in strand {
            let point = serde_json::from_value::<[f32; 3]>(point.clone()).map_err(|err| ShimError::invalid(err.to_string()))?;
            geometry.positions.push(point);
            let index = i32::try_from(geometry.positions.len() - 1).map_err(|_| ShimError::range("particle path vertex index overflow"))?;
            roots.push(i32::from(index == edge_start));
            if index != edge_start { geometry.edges.push([index - 1, index]); }
        }
    }
    if geometry.positions.is_empty() { return Ok("CANCELLED"); }
    let data = e.create(Kind::Mesh, "Mesh")?;
    e.mesh_replace(data, &geometry)?;
    e.mesh_attribute_set(data, ".select_vert", MeshAttributeDomain::Point, MeshAttributeType::Bool, MeshAttributeValues::Ints(&roots))?;
    let output = e.create_unlinked_object("Mesh", Some(data))?;
    let layer = e.view_layer()?;
    let collection = e.ptr(layer, "active_layer_collection")?.and_then(|layer| e.ptr(layer, "collection").ok().flatten())
        .or(e.ptr(t.scene(e)?, "collection")?).ok_or_else(|| ShimError::missing("scene collection"))?;
    e.link_object(collection, output)?;
    e.select(&[output], Some(output))?;
    Ok("FINISHED")
}

pub(super) fn multires_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    layout_poll(e, t, "") && modifier_poll(e, t, "MultiresModifierData")
}

fn edit_multires(
    r: &mut Run<'_>, object: Handle, op: impl FnOnce(&mut NativeEngine) -> Rna<usize>,
) -> Rna<usize> {
    let mesh = r.engine.ptr(object, "data")?.ok_or_else(|| ShimError::missing("Multires mesh"))?;
    let Some((path, resident)) = r.engine.multires_external_path(mesh)? else { return op(r.engine); };
    let absolute = crate::expand_path(&path, &r.engine.file_path()).map_err(|err| ShimError::invalid(err.message))?;
    let mut files = SessionFiles::new(Journal::Run(r.commands.files()), Some(&r.jail));
    let bytes = if resident { None } else {
        Some(files.read(Path::new(&absolute)).map_err(|err| ShimError::invalid(err.message))?)
    };
    r.engine.transaction(|engine| {
        let original = engine.checkpoint();
        engine.multires_pack_external(mesh, bytes.as_deref())?;
        let changed = op(engine)?;
        if changed == 0 {
            engine.restore(&original)?;
            return Ok(0);
        }
        let dest = files.destination(Path::new(&absolute)).map_err(|err| ShimError::invalid(err.message))?;
        let bytes = engine.multires_external_bytes(mesh)?.ok_or_else(|| ShimError::missing("Multires displacement layer"))?;
        engine.multires_mark_external(mesh, &dest.to_string_lossy(), path.starts_with("//"))?;
        files.publish(vec![Output::bytes(dest, bytes)]).map_err(|err| ShimError::invalid(err.message))?;
        Ok(changed)
    })
}

pub(super) fn reshape(r: &mut Run<'_>, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let e = &*r.engine;
    let object = require_active(e, t)?;
    let Some(modifier) = named_modifier(e, a, t, object, "MultiresModifierData")? else { return Ok("CANCELLED"); };
    if e.value(modifier)?.int("lvl") == 0 { return Ok("CANCELLED"); }
    let source = editable_selection(e, t)?.into_iter().find(|&ob| ob != object && e.value(ob).is_ok_and(|v| v.int("type") == 1));
    let Some(source) = source else { return Ok("CANCELLED"); };
    let Some(source) = e.object_polygon_mesh(source, true, warnings)? else { return Ok("CANCELLED"); };
    let changed = edit_multires(r, object, |e| Ok(e.object_multires_reshape(object, modifier, &source.positions)? as usize))?;
    Ok(status(changed != 0))
}

pub(super) fn rebuild(r: &mut Run<'_>, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>, once: bool) -> Rna<&'static str> {
    let e = &*r.engine;
    let object = require_active(e, t)?;
    let Some(modifier) = named_modifier(e, a, t, object, "MultiresModifierData")? else { return Ok("CANCELLED"); };
    let new = edit_multires(r, object, |e| e.object_multires_rebuild(object, modifier, once))?;
    if new != 0 && !once { warnings.push(format!("{new} new levels rebuilt")); }
    Ok(status(new != 0))
}

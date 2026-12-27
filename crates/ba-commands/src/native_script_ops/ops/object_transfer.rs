use super::{Op, Rna, Targets, choice, number, object_author::{flag, require_active, text}};
use ba_core::dom::{MeshDataTransfer, NativeEngine, ShimError};
use serde_json::{Map, Value};

pub(super) const OPS: &[Op] = &[Op {
    id: "object.data_transfer",
    keys: &["use_reverse_transfer", "use_freeze", "data_type", "use_create", "vert_mapping", "edge_mapping", "loop_mapping", "poly_mapping", "use_auto_transform", "use_object_transform", "use_max_distance", "max_distance", "ray_radius", "islands_precision", "layers_select_src", "layers_select_dst", "mix_mode", "mix_factor"],
    poll: |e, t, _| super::object_scene::mesh_transfer_poll(e, t),
    run: transfer,
}];

fn view_selection(e: &NativeEngine, t: &Targets) -> Rna<Vec<ba_core::dom::Handle>> {
    if t.explicit_selected { t.selected(e) } else { e.selected_objects() }
}

fn pose_armature(e: &NativeEngine, active: ba_core::dom::Handle, t: &Targets) -> Rna<bool> {
    let object = e.value(active)?;
    let selected = view_selection(e, t)?;
    let is_selected = |armature: ba_blend::Value<'_>| selected.iter().any(|object| object.old() == armature.old());
    let mut armature = None;
    let parent = (object.int("partype") & 15 == 4).then(|| object.follow("parent")).flatten()
        .filter(|parent| parent.int("type") == 25);
    for deformer in parent.map(Some).into_iter()
        .chain(object.list("modifiers").filter(|m| m.ty() == "ArmatureModifierData").map(|m| m.follow("object")))
    {
        armature = deformer;
        if deformer.is_some_and(is_selected) { break; }
    }
    Ok(armature.is_some_and(|o| o.int("type") == 25 && o.ptr("pose") != 0 && o.int("mode") & 64 != 0))
}

fn transfer(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let reverse = flag(a, "use_reverse_transfer", false)?;
    let data_type = choice(a, "data_type", "VGROUP_WEIGHTS", &["VGROUP_WEIGHTS", "BEVEL_WEIGHT_VERT", "COLOR_VERTEX", "SHARP_EDGE", "SEAM", "CREASE", "BEVEL_WEIGHT_EDGE", "FREESTYLE_EDGE", "CUSTOM_NORMAL", "COLOR_CORNER", "UV", "SMOOTH", "FREESTYLE_FACE"])?;
    let vert_map = choice(a, "vert_mapping", "NEAREST", &["TOPOLOGY", "NEAREST", "EDGE_NEAREST", "EDGEINTERP_NEAREST", "POLY_NEAREST", "POLYINTERP_NEAREST", "POLYINTERP_VNORPROJ"])?;
    let loop_map = choice(a, "loop_mapping", "NEAREST_POLYNOR", &["TOPOLOGY", "NEAREST_NORMAL", "NEAREST_POLYNOR", "NEAREST_POLY", "POLYINTERP_NEAREST", "POLYINTERP_LNORPROJ"])?;
    let poly_map = choice(a, "poly_mapping", "NEAREST", &["TOPOLOGY", "NEAREST", "NORMAL", "POLYINTERP_PNORPROJ"])?;
    let edge_map = choice(a, "edge_mapping", "NEAREST", &["TOPOLOGY", "VERT_NEAREST", "NEAREST", "POLY_NEAREST", "EDGEINTERP_VNORPROJ"])?;
    let ray_radius = number(a, "ray_radius", 0.0, 0.0, f32::MAX as f64)?;
    let islands_precision = number(a, "islands_precision", 0.1, 0.0, 10.0)?;
    let (from, to) = if reverse { ("layers_select_dst", "layers_select_src") } else { ("layers_select_src", "layers_select_dst") };
    let mix_modes: &[&str] = match data_type {
        "VGROUP_WEIGHTS" | "COLOR_VERTEX" | "COLOR_CORNER" =>
            &["REPLACE", "ABOVE_THRESHOLD", "BELOW_THRESHOLD", "MIX", "ADD", "SUB", "MUL"],
        "CUSTOM_NORMAL" => &["REPLACE", "MIX", "ADD", "SUB", "MUL"],
        "SHARP_EDGE" | "SEAM" | "FREESTYLE_EDGE" | "SMOOTH" | "FREESTYLE_FACE" =>
            &["REPLACE", "ABOVE_THRESHOLD", "BELOW_THRESHOLD"],
        _ => &["REPLACE"],
    };
    let active = require_active(e, t)?;
    let src_layer = text(a, from, "ACTIVE")?;
    let bone = matches!(src_layer, "BONE_SELECT" | "BONE_DEFORM");
    let multiple = src_layer == "ALL" || bone;
    let dst_layer = choice(a, to, if multiple { "NAME" } else { "ACTIVE" }, &["ACTIVE", "NAME", "INDEX"])?;
    if bone && (data_type != "VGROUP_WEIGHTS" || !pose_armature(e, active, t)?)
        || reverse && a.contains_key(from) && src_layer == "ACTIVE" && dst_layer != "ACTIVE"
    {
        return Err(ShimError::value(format!("'{src_layer}' is not available for {from}")));
    }
    if !reverse && a.contains_key(to) && dst_layer == "ACTIVE" && (src_layer == "ALL" || bone) {
        return Err(ShimError::value(format!("'{dst_layer}' is not available for {to}")));
    }
    let src_layer_index = if matches!(src_layer, "ACTIVE" | "ALL") || bone {
        None
    } else {
        Some(e.transfer_mesh_layer_index(active, data_type, src_layer, warnings)?)
    };
    let options = MeshDataTransfer {
        data_type, vert_map, edge_map, loop_map, poly_map,
        create_layers: flag(a, "use_create", true)?,
        automatic: flag(a, "use_auto_transform", false)?,
        world: flag(a, "use_object_transform", true)?,
        max_distance: flag(a, "use_max_distance", false)?.then(|| number(a, "max_distance", 1.0, 0.0, f32::MAX as f64)).transpose()?,
        ray_radius, islands_precision,
        src_layer, src_layer_index,
        dst_layer,
        mix_mode: choice(a, "mix_mode", "REPLACE", mix_modes)?,
        mix_factor: number(a, "mix_factor", 1.0, 0.0, 1.0)?,
    };
    if flag(a, "use_freeze", false)? {
        warnings.push("Operator is frozen, changes to its settings won't take effect until you unfreeze it".into());
        return Ok("FINISHED");
    }
    let Some(active_data) = e.ptr(active, "data")? else { return Ok("CANCELLED"); };
    let readonly = |e: &NativeEngine, data| -> Rna<bool> {
        let row = e.value(data)?;
        Ok(row.ptr("id.lib") != 0 || row.ptr("id.override_library") != 0)
    };
    if reverse && readonly(e, active_data)? { return Ok("CANCELLED"); }
    let mut seen = std::collections::HashSet::new();
    let mut invalid = 0;
    // An active_object override supplies the source, not the selection of
    // destinations in the current view layer.
    let mut destinations = view_selection(e, t)?;
    super::object_edit::retain_editable_selection(e, t, &mut destinations)?;
    for selected in destinations {
        if selected == active { continue; }
        let row = e.value(selected)?;
        if row.int("type") != 1 { invalid += 1; continue; }
        let name = row.id_name();
        let Some(data) = e.ptr(selected, "data")? else { invalid += 1; continue; };
        if !reverse {
            let data_name = e.value(data)?.id_name();
            if readonly(e, data)? {
                warnings.push(format!("Skipping object '{name}', linked or override data '{data_name}' cannot be modified"));
                invalid += 1;
                continue;
            }
            if !seen.insert(data) {
                warnings.push(format!("Skipping object '{name}', data '{data_name}' has already been processed with a previous object"));
                invalid += 1;
                continue;
            }
        }
        let (source, target) = if reverse { (selected, active) } else { (active, selected) };
        e.transfer_mesh_data(source, target, &options, warnings)?;
    }
    if invalid != 0 { warnings.push(format!("Failed to transfer mesh data to {invalid} objects")); }
    Ok("FINISHED")
}

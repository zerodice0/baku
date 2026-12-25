use super::{Op, Rna, Targets, object_author::{flag, require_active, session_id, text}, object_edit::editable_selection};
use ba_core::dom::{Kind, NativeEngine, ShimError};
use serde_json::{Map, Value};

pub(super) const OPS: &[Op] = &[
    Op { id: "object.geometry_node_tree_copy_assign", keys: &[], poll: active, run: |e, _, t, _| {
        let ob = require_active(e, t)?;
        let Some(md) = e.active_modifier(ob)? else { return Ok("CANCELLED"); };
        if e.modifier_kind(md)? != "NODES" { return Ok("CANCELLED"); }
        let Some(tree) = e.ptr(md, "node_group")? else { return Ok("CANCELLED"); };
        let copy = e.copy_id(tree)?;
        e.set_ptr(md, "node_group", Some(copy))?;
        e.set_nodes_asset_visibility(md, false)?;
        Ok("FINISHED")
    } },
    Op { id: "object.geometry_nodes_input_attribute_toggle", keys: &["input_name", "modifier_name"], poll: active, run: |e, a, t, _| {
        let name = text(a, "modifier_name", "")?;
        let input = text(a, "input_name", "")?;
        let ob = require_active(e, t)?;
        let Ok(md) = e.find_modifier(ob, name) else { return Ok("CANCELLED"); };
        if e.modifier_kind(md)? != "NODES" { return Ok("CANCELLED"); }
        if !e.geometry_modifier_inputs(md)?.iter().any(|key| key == input) { return Ok("CANCELLED"); }
        let field = format!("{input}_use_attribute");
        let enabled = e.get_json(md, &field)?.as_bool().unwrap_or(false);
        e.set_bool(md, &field, !enabled)?;
        Ok("FINISHED")
    } },
    Op { id: "object.modifier_add_node_group", keys: &["asset_library_type", "asset_library_identifier", "relative_asset_identifier", "session_uid", "use_selected_objects"], poll: active, run: add },
];

fn active(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.ptr("id.lib") == 0))
}
fn add(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let library = text(a, "asset_library_type", "LOCAL")?;
    let identifier = text(a, "asset_library_identifier", "")?;
    let relative = text(a, "relative_asset_identifier", "")?;
    let tree = match session_id(e, a, Kind::ShaderNodeTree)? {
        Some(tree) => tree,
        None if library == "LOCAL" && !relative.is_empty() => e.find(Kind::ShaderNodeTree, relative.rsplit('/').next().unwrap_or(relative))?,
        None => return Err(ShimError::unsupported(format!("asset_library_type={library}, asset_library_identifier={identifier:?}, relative_asset_identifier={relative:?}: a loaded Geometry Node Tree session_uid is required"))),
    };
    let data = e.value(tree)?;
    if data.string("idname") != "GeometryNodeTree" { return Err(ShimError::value("Asset is not a geometry node group")); }
    let name = data.id_name().to_owned();
    let target = if flag(a, "use_selected_objects", false)? { editable_selection(e, t)? } else { vec![require_active(e, t)?] };
    if target.is_empty() { return Ok("CANCELLED"); }
    for object in target {
        let modifier = e.create_modifier(object, "NODES", &name)?;
        e.set_ptr(modifier, "node_group", Some(tree))?;
        e.set_nodes_asset_visibility(modifier, true)?;
    }
    Ok("FINISHED")
}

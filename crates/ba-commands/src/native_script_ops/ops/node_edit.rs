//! Data operations for the node editor, also available in a saved editor context.

use super::data_blocks::{operator_bool, operator_int, operator_string};
use super::node_tree::region_select;
use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice};
use serde_json::json;
use std::collections::HashSet;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const SPACE_NODE: i64 = 16;
const SELECTED: i64 = 1;
const COLLAPSED: i64 = 1 << 3;
const MUTED: i64 = 1 << 9;
const SOCKET_HIDDEN: i64 = 1 << 1;
const SOCKET_UNAVAILABLE: i64 = 1 << 3;
const ADD_KEYS: &[&str] = &["settings", "use_transform"];
const ZONE_KEYS: &[&str] = &["settings", "use_transform", "offset"];

const ITEM_FAMILIES: &[(&str, &str)] = &[
    ("GeometryNodeCaptureAttribute", "capture_items"),
    ("NodeClosureOutput", "input_items"),
    ("NodeClosureOutput", "output_items"),
    ("NodeCombineBundle", "bundle_items"),
    ("GeometryNodeMenuSwitch", "enum_items"),
    ("NodeEvaluateClosure", "input_items"),
    ("NodeEvaluateClosure", "output_items"),
    ("CompositorNodeOutputFile", "file_output_items"),
    ("GeometryNodeForeachGeometryElementOutput", "generation_items"),
    ("GeometryNodeForeachGeometryElementOutput", "input_items"),
    ("GeometryNodeForeachGeometryElementOutput", "main_items"),
    ("FunctionNodeFormatString", "format_items"),
    ("GeometryNodeIndexSwitch", "index_switch_items"),
    ("GeometryNodeRepeatOutput", "repeat_items"),
    ("NodeSeparateBundle", "bundle_items"),
    ("GeometryNodeSimulationOutput", "state_items"),
    ("GeometryNodeClosureToList", "list_items"),
    ("GeometryNodeCombineList", "combine_list_items"),
    ("GeometryNodeFieldToGrid", "grid_items"),
    ("GeometryNodeViewer", "viewer_items"),
    ("GeometryNodeRasterizePoints", "rasterize_items"),
    ("GeometryNodeBake", "bake_items"),
    ("GeometryNodeFieldToList", "list_items"),
    ("ShaderNodeRaycast", "sample_attribute_items"),
];

macro_rules! item_op {
    ($name:literal,$family:literal,$suffix:literal,$edit:literal $(,$key:literal)*) => {
        Op { id: concat!("node.", $name, "_item_", $suffix), keys: &["node_identifier", $($key),*],
            poll: item_context::<$family>, run: edit_item::<$family,$edit> }
    };
}

pub(super) const OPS: &[Op] = &[
    Op { id: "node.add_node", keys: &["settings", "use_transform", "type", "visible_output"], poll: editable, run: add_node },
    Op { id: "node.add_empty_group", keys: ADD_KEYS, poll: editable, run: add_empty_group },
    Op { id: "node.add_typed_bundle", keys: ADD_KEYS, poll: editable, run: add_bundle },
    Op { id: "node.add_simulation_zone", keys: ZONE_KEYS, poll: editable, run: zone::<0> },
    Op { id: "node.add_repeat_zone", keys: ZONE_KEYS, poll: editable, run: zone::<1> },
    Op { id: "node.add_foreach_geometry_element_zone", keys: ZONE_KEYS, poll: editable, run: zone::<2> },
    Op { id: "node.add_closure_zone", keys: ZONE_KEYS, poll: editable, run: zone::<3> },
    Op { id: "node.select_all", keys: &["action"], poll: has_tree, run: select_all },
    Op { id: "node.select_box", keys: &["xmin", "xmax", "ymin", "ymax", "mode", "wait_for_input", "tweak"], poll: node_region, run: region_select::<false> },
    Op { id: "node.select_circle", keys: &["x", "y", "radius", "mode", "wait_for_input"], poll: node_region, run: region_select::<true> },
    Op { id: "node.hide_toggle", keys: &[], poll: has_tree, run: toggle_display::<0> },
    Op { id: "node.hide_socket_toggle", keys: &[], poll: has_tree, run: toggle_display::<1> },
    Op { id: "node.collapse_hide_unused_toggle", keys: &[], poll: has_tree, run: toggle_display::<2> },
    Op { id: "node.mute_toggle", keys: &[], poll: editable, run: mute_toggle },
    Op { id: "node.duplicate", keys: &["keep_inputs", "linked"], poll: editable, run: duplicate },
    Op { id: "node.add_color", keys: &["color", "gamma", "has_alpha"], poll: color_tree, run: add_color },
    Op { id: "node.join", keys: &[], poll: editable, run: join_frame },
    Op { id: "node.duplicate_move", keys: &["NODE_OT_duplicate", "NODE_OT_translate_attach"], poll: editable, run: duplicate_move::<false,false> },
    Op { id: "node.duplicate_move_keep_inputs", keys: &["NODE_OT_duplicate", "NODE_OT_translate_attach"], poll: editable, run: duplicate_move::<true,true> },
    Op { id: "node.duplicate_move_linked", keys: &["NODE_OT_duplicate", "NODE_OT_translate_attach"], poll: editable, run: duplicate_move::<false,true> },
    Op { id: "node.move_detach_links", keys: &["NODE_OT_links_detach", "TRANSFORM_OT_translate"], poll: editable, run: detach_move::<0> },
    Op { id: "node.move_detach_links_release", keys: &["NODE_OT_links_detach", "NODE_OT_translate_attach"], poll: editable, run: detach_move::<1> },
    Op { id: "node.test_inlining_shader_nodes", keys: &[], poll: editable, run: inline_shader_nodes },
    Op { id: "node.group_make", keys: &[], poll: editable, run: group_make::<false> },
    Op { id: "node.group_insert", keys: &[], poll: editable, run: group_make::<true> },
    Op { id: "node.group_ungroup", keys: &[], poll: editable, run: ungroup },
    Op { id: "node.delete", keys: &[], poll: editable, run: cut_nodes::<0> },
    Op { id: "node.delete_reconnect", keys: &[], poll: editable, run: cut_nodes::<1> },
    Op { id: "node.links_detach", keys: &[], poll: editable, run: cut_nodes::<2> },
    Op { id: "node.parent_set", keys: &[], poll: editable, run: parent_set },
    Op { id: "node.detach", keys: &[], poll: editable, run: detach },
    Op { id: "node.detach_translate_attach", keys: &["NODE_OT_detach", "TRANSFORM_OT_translate", "NODE_OT_attach"], poll: editable, run: detach_move::<2> },
    Op { id: "node.interface_item_new", keys: &["item_type"], poll: editable, run: interface_item::<0> },
    Op { id: "node.interface_item_duplicate", keys: &[], poll: interface_active, run: interface_item::<1> },
    Op { id: "node.interface_item_new_panel_toggle", keys: &[], poll: panel_without_toggle, run: panel_toggle },
    Op { id: "node.interface_item_remove", keys: &[], poll: interface_active, run: interface_item::<2> },
    Op { id: "node.duplicate_compositing_node_group", keys: &["SCENE_OT_duplicate_compositor_effect_node_group"], poll: |e,t,_| t.scene(e).is_ok(), run: duplicate_compositing_tree },
    Op { id: "node.new_compositor_sequencer_node_group", keys: &["name"], poll: |_, _, _| true, run: new_sequencer_compositor },
    item_op!("capture_attribute",0,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("capture_attribute",0,"move",2,"direction"),
    item_op!("capture_attribute",0,"remove",0),
    item_op!("closure_input",1,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("closure_input",1,"move",2,"direction"),
    item_op!("closure_input",1,"remove",0),
    item_op!("closure_output",2,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("closure_output",2,"move",2,"direction"),
    item_op!("closure_output",2,"remove",0),
    item_op!("combine_bundle",3,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("combine_bundle",3,"move",2,"direction"),
    item_op!("combine_bundle",3,"remove",0),
    item_op!("enum_definition",4,"add",1,"show_dialog","init_from_active","item_name"),
    item_op!("enum_definition",4,"move",2,"direction"),
    item_op!("enum_definition",4,"remove",0),
    item_op!("evaluate_closure_input",5,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("evaluate_closure_input",5,"move",2,"direction"),
    item_op!("evaluate_closure_input",5,"remove",0),
    item_op!("evaluate_closure_output",6,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("evaluate_closure_output",6,"move",2,"direction"),
    item_op!("evaluate_closure_output",6,"remove",0),
    item_op!("file_output",7,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("file_output",7,"move",2,"direction"),
    item_op!("file_output",7,"remove",0),
    item_op!("foreach_geometry_element_zone_generation",8,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("foreach_geometry_element_zone_generation",8,"move",2,"direction"),
    item_op!("foreach_geometry_element_zone_generation",8,"remove",0),
    item_op!("foreach_geometry_element_zone_input",9,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("foreach_geometry_element_zone_input",9,"move",2,"direction"),
    item_op!("foreach_geometry_element_zone_input",9,"remove",0),
    item_op!("foreach_geometry_element_zone_main",10,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("foreach_geometry_element_zone_main",10,"move",2,"direction"),
    item_op!("foreach_geometry_element_zone_main",10,"remove",0),
    item_op!("format_string",11,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("format_string",11,"move",2,"direction"),
    item_op!("format_string",11,"remove",0),
    item_op!("index_switch",12,"add",1,"show_dialog","init_from_active"),
    Op { id: "node.index_switch_item_move", keys: &["node_identifier", "direction"], poll: item_context::<12>, run: move_item_without_active_index },
    Op { id: "node.index_switch_item_remove", keys: &["index"], poll: item_context::<12>, run: remove_index_item::<12> },
    item_op!("repeat_zone",13,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("repeat_zone",13,"move",2,"direction"),
    item_op!("repeat_zone",13,"remove",0),
    item_op!("separate_bundle",14,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("separate_bundle",14,"move",2,"direction"),
    item_op!("separate_bundle",14,"remove",0),
    item_op!("simulation_zone",15,"move",2,"direction"),
    item_op!("closure_to_list",16,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("closure_to_list",16,"move",2,"direction"),
    item_op!("closure_to_list",16,"remove",0),
    item_op!("combine_list",17,"add",1,"show_dialog","init_from_active"),
    Op { id: "node.combine_list_item_move", keys: &["node_identifier", "direction"], poll: item_context::<17>, run: move_item_without_active_index },
    Op { id: "node.combine_list_item_remove", keys: &["index"], poll: item_context::<17>, run: remove_index_item::<17> },
    item_op!("field_to_grid",18,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("field_to_grid",18,"move",2,"direction"),
    item_op!("field_to_grid",18,"remove",0),
    item_op!("geometry_nodes_viewer",19,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("geometry_nodes_viewer",19,"move",2,"direction"),
    item_op!("geometry_nodes_viewer",19,"remove",0),
    item_op!("rasterize_points",20,"add",1,"show_dialog","init_from_active","item_name"),
    item_op!("rasterize_points",20,"move",2,"direction"),
    item_op!("rasterize_points",20,"remove",0),
    item_op!("bake_node",21,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("bake_node",21,"remove",0),
    item_op!("bake_node",21,"move",2,"direction"),
    item_op!("field_to_list",22,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("field_to_list",22,"remove",0),
    item_op!("field_to_list",22,"move",2,"direction"),
    item_op!("sample_attribute_items",23,"add",1,"show_dialog","init_from_active","socket_type","item_name"),
    item_op!("sample_attribute_items",23,"remove",0),
    item_op!("sample_attribute_items",23,"move",2,"direction"),
];

pub(super) fn space(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.area_space(e).and_then(|(ty, h)| (ty == SPACE_NODE).then_some(h))
}

fn resolve_tree(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    if let Some(h) = t.node_tree { return Ok(Some(h)); }
    let Some(s) = space(e, t) else { return Ok(None); };
    let raw = e.value(s)?;
    if let Some(path) = e.ptr(s, "treepath.last")?
        && let Some(node_tree) = e.ptr(path, "nodetree")?
    {
        return Ok(Some(node_tree));
    }
    for path in ["edittree", "nodetree"] {
        if let Some(node_tree) = e.ptr(s, path)? { return Ok(Some(node_tree)); }
    }
    if raw.int("flag") & (1 << 12) != 0 { return Ok(None); }
    // Unpinned spaces do not have an editing tree in old files. The editor's scene/owner
    // determines the appropriate tree rather than whichever node group happens to be first.
    Ok(match raw.string("tree_idname") {
        "CompositorNodeTree" => e.ptr(t.scene(e)?, "compositing_node_group")?,
        "ShaderNodeTree" if raw.int("shaderfrom") == 1 => {
            match t.world.or(e.ptr(t.scene(e)?, "world")?) { Some(w) => e.node_tree(w)?, None => None }
        }
        "ShaderNodeTree" if raw.int("shaderfrom") == 0 => {
            let owner = if let Some(material) = t.material { material }
            else if let Some(object) = t.active(e) {
                let record = e.value(object)?;
                if record.int("type") == 10 { e.ptr(object, "data")? }
                else if record.int("totcol") != 0 {
                    let index = (record.int("actcol") - 1).max(0) as usize;
                    e.material_slots(object)?.get(index).copied().flatten()
                } else { None }
            } else { None };
            match owner { Some(owner) => e.node_tree(owner)?, None => None }
        }
        "GeometryNodeTree" => {
            if let Some(object) = t.active(e)
                && let Some(modifier) = e.active_modifier(object)?
                && e.value(modifier)?.ty() == "NodesModifierData"
            {
                e.ptr(modifier, "node_group")?
            } else { None }
        }
        _ => None,
    })
}

pub(super) fn tree(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    resolve_tree(e, t)?.ok_or_else(|| ShimError::missing("the node editor has no editing tree"))
}

pub(super) fn has_tree(e: &NativeEngine, t: &Targets, _: &str) -> bool { tree(e, t).is_ok() }

pub(super) fn editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    tree(e, t).and_then(|h| e.value(h)).is_ok_and(|v| v.ptr("id.lib") == 0)
}

fn item_node<const FAMILY: usize>(e: &NativeEngine, t: &Targets, identifier: Option<i32>) -> Rna<Option<Handle>> {
    let tree = tree(e,t)?;
    let node = if let Some(id) = identifier {
        e.nodes(tree)?.into_iter().find(|&h| e.value(h).is_ok_and(|v| v.int("identifier") == i64::from(id)))
    } else {
        t.active_node.or(e.node_tree_active_get(tree)?)
    };
    let Some(node) = node else { return Ok(None) };
    let expected = ITEM_FAMILIES[FAMILY].0;
    if e.value(node)?.string("idname") == expected { return Ok(Some(node)); }
    if let Ok(Some(output)) = e.ptr(node,"paired_output")
        && e.value(output)?.string("idname") == expected
    {
        return Ok(Some(output));
    }
    Ok(None)
}

fn item_context<const FAMILY: usize>(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e,t,mode)
}

fn move_item_without_active_index(_: &mut NativeEngine, kw: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let direction = operator_string(kw, "direction", "UP")?;
    if !matches!(direction, "UP" | "DOWN") { return Err(ShimError::value("direction must be UP or DOWN")); }
    operator_int(kw, "node_identifier", 0)?;
    // These collections have no active index; Blender's generic move operator dereferences it.
    Ok(CANCELLED)
}

pub(super) fn edit_item<const FAMILY: usize,const EDIT: u8>(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let id = kw.contains_key("node_identifier").then(|| operator_int(kw,"node_identifier",0)).transpose()?;
    let Some(node) = item_node::<FAMILY>(e,t,id)? else { return Ok(CANCELLED) };
    let key = ITEM_FAMILIES[FAMILY].1;
    if EDIT == 1 {
        operator_bool(kw,"show_dialog",false)?;
        e.geometry_editor_item_add(node,key,operator_bool(kw,"init_from_active",true)?,
            operator_string(kw,"socket_type","FLOAT")?,operator_string(kw,"item_name","")?)?;
    } else {
        let movement = if EDIT == 0 {0}
            else if choice(kw,"direction","UP",&["UP","DOWN"])? == "UP" {-1} else {1};
        e.geometry_editor_item_edit(node,key,movement)?;
    }
    Ok(FINISHED)
}

fn remove_index_item<const FAMILY:usize>(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(node) = item_node::<FAMILY>(e,t,None)? else { return Ok(CANCELLED) };
    let index = operator_int(kw,"index",0)?;
    let key = ITEM_FAMILIES[FAMILY].1;
    let items = e.geometry_node_items(node,key)?;
    let Some(item) = items.get(index as usize) else { return Ok(CANCELLED) };
    if let Some(id) = item.get("identifier").and_then(Value::as_i64) {
        e.geometry_item_edit(node,key,"remove",id,0,"")?;
    }
    Ok(FINISHED)
}

pub(super) fn window_region(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    let window = |&r: &Handle| e.value(r).is_ok_and(|v| v.int("regiontype") == 0);
    t.region.filter(window).or_else(|| {
        e.collection_items(t.area?, "regions").ok()?.into_iter().find(window)
    })
}

pub(super) fn node_region(e: &NativeEngine, t: &Targets, op: &str) -> bool {
    has_tree(e, t, op) && window_region(e, t).is_some()
}

fn color_tree(e: &NativeEngine, t: &Targets, op: &str) -> bool {
    editable(e, t, op) && tree(e, t).and_then(|h| e.value(h)).is_ok_and(|v| {
        matches!(v.string("idname"), "GeometryNodeTree" | "CompositorNodeTree" | "ShaderNodeTree")
    })
}

pub(super) fn nodes_selected(e: &NativeEngine, tree: Handle) -> Rna<Vec<Handle>> {
    let mut nodes = e.nodes(tree)?;
    nodes.retain(|&node| e.value(node).is_ok_and(|v| v.int("flag") & SELECTED != 0));
    Ok(nodes)
}

pub(super) fn deselect(e: &mut NativeEngine, tree: Handle) -> Rna<()> {
    for node in nodes_selected(e, tree)? { e.set_bool(node, "select", false)?; }
    Ok(())
}

pub(super) fn cursor(e: &NativeEngine, t: &Targets) -> [f32; 2] {
    space(e, t).and_then(|h| e.value(h).ok()).map_or([0.; 2], |v| v.floats::<2>("cursor"))
}

pub(super) fn finite_vec2(value: &Value, name: &str) -> Rna<[f32; 2]> {
    let point = serde_json::from_value::<[f32; 2]>(value.clone())
        .map_err(|_| ShimError::value(format!("'{name}' expects two numbers")))?;
    if point.iter().any(|p| !p.is_finite()) { return Err(ShimError::value(format!("'{name}' expects finite coordinates"))); }
    Ok(point)
}

fn py_literal(raw: &str) -> Option<Value> {
    let raw = raw.trim();
    match raw {
        "True" => Some(Value::Bool(true)), "False" => Some(Value::Bool(false)), "None" => Some(Value::Null),
        _ => serde_json::from_str(raw).ok().or_else(|| {
            let text = raw.strip_prefix('\'')?.strip_suffix('\'')?;
            (!text.contains(['\\', '\''])).then(|| Value::String(text.to_owned()))
        }).or_else(|| {
            let contents = raw.strip_prefix('(')?.strip_suffix(')')?;
            contents.trim_end_matches(',').split(',').map(py_literal).collect::<Option<Vec<_>>>().map(Value::Array)
        }),
    }
}

pub(super) fn add_settings(kw: &Map<String, Value>) -> Rna<Vec<(&str, Value)>> {
    operator_bool(kw, "use_transform", false)?;
    let Some(settings) = kw.get("settings") else { return Ok(Vec::new()); };
    settings.as_array().ok_or_else(|| ShimError::value("'settings' expects a list"))?.iter().map(|entry| {
        let item = entry.as_object().ok_or_else(|| ShimError::value("settings entries require name and value"))?;
        let path = operator_string(item, "name", "")?;
        let given = operator_string(item, "value", "")?;
        if path.is_empty() || item.len() != 2 { return Err(ShimError::value("settings entries require only name and value")); }
        let value = py_literal(given).ok_or_else(|| ShimError::unsupported(format!("settings {path}={given:?}: expected a literal, not a Python expression")))?;
        Ok((path, value))
    }).collect()
}

pub(super) fn apply_settings(e: &mut NativeEngine, node: Handle, settings: &[(&str, Value)]) -> Rna<()> {
    for (path, value) in settings {
        // Assign RNA properties, never eval() or create arbitrary custom properties.
        e.set_json(node, path, value.clone()).map_err(|err| {
            ShimError::value(format!("settings {path}={value}: {err}"))
        })?;
    }
    Ok(())
}

pub(super) fn make_node(e: &mut NativeEngine, tree: Handle, ty: &str, at: [f32; 2]) -> Rna<Handle> {
    let kind = e.value(tree)?.string("idname");
    let Some((name, _)) = NativeEngine::blender_editor_node(kind, ty) else {
        return Err(ShimError::value(format!("type={ty:?} is not registered for {kind}")));
    };
    let node = e.create_node_at(tree, ty, name, at)?;
    super::super::rna::populate_default_node_sockets(e, tree, node, ty)?;
    Ok(node)
}

fn add_node(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let ty = operator_string(kw, "type", "")?;
    let visible = operator_string(kw, "visible_output", "")?;
    let settings = add_settings(kw)?;
    if ty.is_empty() { return Ok(CANCELLED); }
    let tree = tree(e, t)?;
    let at = cursor(e, t);
    e.transaction(|e| {
        deselect(e, tree)?;
        let node = make_node(e, tree, ty, at)?;
        apply_settings(e, node, &settings)?;
        if !visible.is_empty() {
            let outputs = e.collection_items(node, "outputs")?;
            for socket in outputs {
                let record = e.value(socket)?;
                if record.string("name") != visible && record.int("flag") & SOCKET_HIDDEN == 0 {
                    e.set_bool(socket, "hide", true)?;
                }
            }
        }
        e.node_tree_active_set(tree, Some(node))?;
        Ok(FINISHED)
    })
}

fn builtin_group_node(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "GeometryNodeTree" => "GeometryNodeGroup",
        "ShaderNodeTree" => "ShaderNodeGroup",
        "CompositorNodeTree" => "CompositorNodeGroup",
        "TextureNodeTree" => "TextureNodeGroup",
        _ => return None,
    })
}

fn add_empty_group(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let settings = add_settings(kw)?;
    let host = tree(e, t)?;
    let at = cursor(e, t);
    let kind = e.value(host)?.string("idname").to_owned();
    let Some(group_node) = builtin_group_node(&kind) else { return Ok(CANCELLED); };
    e.transaction(|e| {
        let group = e.create_node_group("NodeGroup", &kind)?;
        let input = make_node(e, group, "NodeGroupInput", [-340., 0.])?;
        let output = make_node(e, group, "NodeGroupOutput", [200., 0.])?;
        if kind == "GeometryNodeTree" {
            e.sync_group_node_sockets(input, Some(group))?;
            e.sync_group_node_sockets(output, Some(group))?;
        }
        e.set_bool(input, "select", false)?;
        e.set_bool(output, "select", false)?;
        e.node_tree_active_set(group, None)?;
        deselect(e, host)?;
        let node = make_node(e, host, group_node, at)?;
        apply_settings(e, node, &settings)?;
        e.set_ptr(node, "node_tree", Some(group))?;
        e.node_tree_active_set(host, Some(node))?;
        Ok(FINISHED)
    })
}

fn add_bundle(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    // Blender's typed-bundle operator declares settings but does not read them.
    operator_bool(kw, "use_transform", false)?;
    let tree = tree(e, t)?;
    let at = cursor(e, t);
    e.transaction(|e| {
        deselect(e, tree)?;
        let node = make_node(e, tree, "NodeCombineBundle", at)?;
        e.geometry_node_new_item(node, "bundle_items", "STRING", "Type")?;
        e.node_tree_active_set(tree, Some(node))?;
        Ok(FINISHED)
    })
}

pub(super) fn zone<const KIND: u8>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (input, output, connect) = match KIND {
        0 => ("GeometryNodeSimulationInput", "GeometryNodeSimulationOutput", true),
        1 => ("GeometryNodeRepeatInput", "GeometryNodeRepeatOutput", true),
        2 => ("GeometryNodeForeachGeometryElementInput", "GeometryNodeForeachGeometryElementOutput", false),
        3 => ("NodeClosureInput", "NodeClosureOutput", false),
        _ => (
            operator_string(kw, "input_node_type", "")?,
            operator_string(kw, "output_node_type", "")?,
            operator_bool(kw, "add_default_geometry_link", false)?,
        ),
    };
    let settings = add_settings(kw)?;
    let [x, y] = cursor(e, t);
    let [dx, dy] = kw.get("offset").map_or(Ok([150., 0.]), |v| finite_vec2(v, "offset"))?;
    let tree = tree(e, t)?;
    e.transaction(|e| {
        deselect(e, tree)?;
        let a = make_node(e, tree, input, [x, y])?;
        let b = make_node(e, tree, output, [x, y])?;
        apply_settings(e, a, &settings)?;
        apply_settings(e, b, &settings)?;
        e.geometry_pair_zone(a, b)?;
        for (node, sign) in [(a, -1.), (b, 1.)] {
            let [nx, ny] = finite_vec2(&e.get_json(node, "location")?, "location")?;
            e.set_json(node, "location", json!([nx + sign*dx, ny + sign*dy]))?;
        }
        if connect && e.value(tree)?.string("idname") == "GeometryNodeTree" {
            let socket = |e: &NativeEngine, node, list| -> Rna<Handle> {
                e.collection_items(node, list)?.into_iter().find(|&h| {
                    e.value(h).is_ok_and(|v| v.string("idname") == "NodeSocketGeometry")
                }).ok_or_else(|| ShimError::missing("zone has no geometry socket"))
            };
            e.create_link(tree, a, socket(e, a, "outputs")?, b, socket(e, b, "inputs")?)?;
        }
        e.set_bool(a, "select", true)?;
        e.node_tree_active_set(tree, Some(b))?;
        Ok(FINISHED)
    })
}

fn select_all(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree(e, t)?;
    let action = choice(kw, "action", "TOGGLE", &["TOGGLE", "SELECT", "DESELECT", "INVERT"])?;
    let nodes = e.nodes(tree)?;
    let any = action == "TOGGLE" && nodes.iter().any(|&h| e.value(h).is_ok_and(|v| v.int("flag") & SELECTED != 0));
    e.transaction(|e| {
        for node in nodes {
            let selected = e.value(node)?.int("flag") & SELECTED != 0;
            let next = match action { "SELECT" => true, "DESELECT" => false, "INVERT" => !selected, _ => !any };
            if selected != next { e.set_bool(node, "select", next)?; }
        }
        Ok(FINISHED)
    })
}

fn toggle_display<const KIND: u8>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree(e, t)?;
    let nodes = nodes_selected(e, tree)?;
    let collapse = KIND == 0 && nodes.iter().any(|&h| e.value(h).is_ok_and(|v| v.int("flag") & COLLAPSED == 0));
    let mut linked = HashSet::new();
    let mut sockets = Vec::new();
    if KIND != 0 {
        for link in e.value(tree)?.list("links") {
            linked.insert(link.ptr("fromsock"));
            linked.insert(link.ptr("tosock"));
        }
        for &node in &nodes {
            for list in ["inputs", "outputs"] { sockets.extend(e.collection_items(node, list)?); }
        }
    }
    let hide = KIND == 1 && !sockets.iter().any(|&h| e.value(h).is_ok_and(|v| v.int("flag") & (SOCKET_HIDDEN | SOCKET_UNAVAILABLE) == SOCKET_HIDDEN));
    e.transaction(|e| {
        match KIND {
            0 => for node in nodes { e.set_bool(node, "hide", collapse)?; },
            1 => for socket in sockets {
                let yes = hide && !linked.contains(&socket.old());
                e.set_bool(socket, "hide", yes)?;
            },
            _ => for node in nodes {
                let yes = e.value(node)?.int("flag") & COLLAPSED == 0;
                e.set_bool(node, "hide", yes)?;
                for list in ["inputs", "outputs"] {
                    for socket in e.collection_items(node, list)? {
                        e.set_bool(socket, "hide", yes && !linked.contains(&socket.old()))?;
                    }
                }
            },
        }
        Ok(FINISHED)
    })
}

fn mute_toggle(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree(e, t)?;
    let kind = e.value(tree)?.string("idname").to_owned();
    let nodes = nodes_selected(e, tree)?;
    e.transaction(|e| {
        for node in nodes {
            let record = e.value(node)?;
            if NativeEngine::blender_editor_node(&kind, record.string("idname")).is_some_and(|(_, can_mute)| can_mute) {
                e.set_bool(node, "mute", record.int("flag") & MUTED == 0)?;
            }
        }
        Ok(FINISHED)
    })
}

fn duplicate(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let keep = operator_bool(kw, "keep_inputs", false)?;
    let linked = operator_bool(kw, "linked", true)?;
    let tree = tree(e, t)?;
    if e.editor_duplicate_nodes(tree, keep, linked)? { Ok(FINISHED) } else { Ok(CANCELLED) }
}

fn add_color(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e,t)?;
    let ty = match e.value(graph)?.string("idname") {
        "ShaderNodeTree" => "ShaderNodeRGB",
        "CompositorNodeTree" => "CompositorNodeRGB",
        "GeometryNodeTree" => "FunctionNodeInputColor",
        _ => return Ok(CANCELLED),
    };
    let mut rgba: [f32;4] = kw.get("color").map_or(Ok([0.;4]), |value|
        serde_json::from_value(value.clone()).map_err(|_| ShimError::value("color expects four components")))?;
    if !operator_bool(kw,"has_alpha",false)? { rgba[3] = 1.; }
    if operator_bool(kw,"gamma",false)? {
        for c in &mut rgba[..3] {
            *c = if *c <= 0.04045 { (*c).max(0.) / 12.92 } else { ((*c + 0.055) / 1.055).powf(2.4) };
        }
    }
    let [x,y] = cursor(e,t);
    e.transaction(|e| {
        deselect(e,graph)?;
        let node = make_node(e,graph,ty,[x-30.,y+10.])?;
        if ty == "FunctionNodeInputColor" {
            e.set_json(node,"value",json!(rgba))?;
        } else {
            let output = e.collection_items(node,"outputs")?.into_iter().next().ok_or_else(|| ShimError::missing("color output"))?;
            e.set_json(output,"default_value",json!(rgba))?;
        }
        e.node_tree_active_set(graph,Some(node))?;
        Ok(FINISHED)
    })
}

fn join_frame(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    e.transaction(|e| {
        super::node_tree::make_frame(e,t)?;
        Ok(FINISHED)
    })
}

fn macro_options<'a>(kw: &'a Map<String,Value>, key: &str) -> Rna<Option<&'a Map<String,Value>>> {
    kw.get(key).map(|value| value.as_object().ok_or_else(|| ShimError::value(format!("{key} expects an options object")))).transpose()
}

fn duplicate_move<const KEEP:bool,const LINKED:bool>(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e,t)?;
    let empty = Map::new();
    let duplicate = macro_options(kw,"NODE_OT_duplicate")?.unwrap_or(&empty);
    let transform = macro_options(kw,"NODE_OT_translate_attach")?.unwrap_or(&empty);
    let keep = operator_bool(duplicate,"keep_inputs",KEEP)?;
    let linked = operator_bool(duplicate,"linked",LINKED)?;
    e.transaction(|e| {
        if !e.editor_duplicate_nodes(graph,keep,linked)? { return Ok(CANCELLED); }
        super::node_tree::translate_nodes(e,transform,t,reports)
    })
}

fn detach_move<const MODE:u8>(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e,t)?;
    let empty = Map::new();
    let transform = if MODE == 1 { macro_options(kw,"NODE_OT_translate_attach")?.unwrap_or(&empty) } else { kw };
    e.transaction(|e| {
        if MODE == 2 { e.editor_parent_nodes(graph,None)?; }
        else { e.editor_cut_nodes(graph,true,false)?; }
        super::node_tree::translate_nodes(e,transform,t,reports)
    })
}

fn inline_shader_nodes(
    e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let host = tree(e, t)?;
    let tree_value = e.value(host)?;
    let kind = tree_value.string("idname").to_owned();
    let Some(group_node) = builtin_group_node(&kind) else { return Ok(CANCELLED); };
    let name = format!("NT{} Inlined", tree_value.id_name());
    e.transaction(|e| {
        let out = e.create_node_group(&name, &kind)?;
        // Only shader trees have shader outputs; without them nothing is scheduled.
        if kind == "ShaderNodeTree" { e.editor_inline_shader_tree(host, out)?; }
        deselect(e, host)?;
        let node = make_node(e, host, group_node, [0., 0.])?;
        e.set_ptr(node, "node_tree", Some(out))?;
        e.node_tree_active_set(host, Some(node))?;
        Ok(FINISHED)
    })
}

fn group_make<const INSERT:bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree(e, t)?;
    let space = space(e, t);
    let existing = if INSERT {
        let Some(node) = t.active_node.or(e.node_tree_active_get(tree)?) else { return Ok(CANCELLED); };
        if !matches!(e.value(node)?.string("idname"),"GeometryNodeGroup"|"ShaderNodeGroup"|"CompositorNodeGroup"|"TextureNodeGroup") {
            return Ok(CANCELLED);
        }
        Some(node)
    } else { None };
    e.transaction(|e| {
        let Some(wrapper) = e.editor_group_nodes(tree,existing)? else { return Ok(CANCELLED); };
        if let Some(space) = space { e.editor_node_path_push(space, window_region(e, t), tree, wrapper)?; }
        Ok(FINISHED)
    })
}

fn ungroup(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e,t)?;
    Ok(if e.editor_ungroup_nodes(graph)? { FINISHED } else { CANCELLED })
}

fn cut_nodes<const KIND: u8>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree(e, t)?;
    e.editor_cut_nodes(tree, KIND != 0, KIND != 2)?;
    Ok(FINISHED)
}

fn parent_set(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e,t)?;
    let Some(frame) = t.active_node.or(e.node_tree_active_get(graph)?) else { return Ok(CANCELLED); };
    if e.value(frame)?.string("idname") != "NodeFrame" { return Ok(CANCELLED); }
    e.editor_parent_nodes(graph,Some(frame))?;
    Ok(FINISHED)
}

fn detach(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e,t)?;
    e.editor_parent_nodes(graph,None)?;
    Ok(FINISHED)
}

fn panel_without_toggle(e: &NativeEngine, t: &Targets, op: &str) -> bool {
    editable(e,t,op) && tree(e,t).and_then(|tree| e.node_editor_interface_panel_without_toggle(tree)).is_ok_and(|p| p.is_some())
}

fn panel_toggle(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e,t)?;
    Ok(if e.node_editor_interface_add_panel_toggle(graph)? { FINISHED } else { CANCELLED })
}

fn interface_active(e: &NativeEngine, t: &Targets, op: &str) -> bool {
    editable(e, t, op) && tree(e, t).and_then(|h| e.node_editor_interface_active(h)).is_ok_and(|i| i.is_some())
}

fn duplicate_compositing_tree(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if kw.get("SCENE_OT_duplicate_compositor_effect_node_group").is_some_and(|v| v.as_object().is_none_or(|o| !o.is_empty())) {
        return Err(ShimError::value("SCENE_OT_duplicate_compositor_effect_node_group expects an empty options object"));
    }
    let scene = t.scene(e)?;
    let effects = e.scene_compositor_effects(scene)?;
    let effect = t.member("effect").filter(|h| effects.contains(h)).or_else(|| {
        effects.into_iter().find(|&h| e.value(h).is_ok_and(|v| v.int("flags") & 4 != 0))
    });
    let Some(effect) = effect else { return Ok(CANCELLED); };
    let Some(tree) = e.ptr(effect,"node_group")? else { return Ok(CANCELLED); };
    if e.value(tree)?.int("id.tag") & 8 != 0 { return Ok(CANCELLED); }
    e.transaction(|e| {
        let copy = e.copy_id(tree)?;
        e.assign_scene_compositor_effect_tree(effect,Some(copy),true)?;
        Ok(FINISHED)
    })
}

fn new_sequencer_compositor(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let name = operator_string(kw, "name", "Sequencer Compositor Nodes")?;
    let scene = t.sequencer_scene.or_else(|| {
        t.area_space(e).filter(|&(ty, _)| ty == 8).and_then(|_| t.scene(e).ok())
    });
    let active = match scene.and_then(|h| e.ptr(h, "sequence_editor").ok().flatten()) {
        Some(editor) => e.ptr(editor, "active_strip")?,
        None => None,
    };
    let effect = active.is_some_and(|strip| e.value(strip).is_ok_and(|v| v.int("type") == 16));
    e.transaction(|e| {
        let tree = e.create_node_group(name, "CompositorNodeTree")?;
        let ports: &[(&str, &str)] = if let Some(strip) = active.filter(|_| effect) {
            match (e.ptr(strip, "input_1")?.is_some(), e.ptr(strip, "input_2")?.is_some()) {
                (true, true) => &[("Input 1", "NodeSocketColor"), ("Input 2", "NodeSocketColor"), ("Effect Fader", "NodeSocketFloat")],
                (true, false) => &[("Input", "NodeSocketColor"), ("Effect Fader", "NodeSocketFloat")],
                _ => &[("Effect Fader", "NodeSocketFloat")],
            }
        } else {
            &[("Image", "NodeSocketColor"), ("Mask", "NodeSocketColor")]
        };
        for &(name, ty) in ports {
            e.tree_interface_new_socket(tree, name, "INPUT", ty, "")?;
        }
        e.tree_interface_new_socket(tree, "Image", "OUTPUT", "NodeSocketColor", "")?;
        let port = e.geometry_interface_items(tree)?.pop()
            .ok_or_else(|| ShimError::missing("new compositor interface output"))?;
        e.geometry_interface_move(tree, port, None, 0)?;
        let output = make_node(e, tree, "NodeGroupOutput", [200., 0.])?;
        let input = make_node(e, tree, "NodeGroupInput", [-290., 0.])?;
        e.sync_group_node_sockets(output, Some(tree))?;
        e.sync_group_node_sockets(input, Some(tree))?;
        e.create_link(tree, input, e.find_socket(input, ports[0].0)?, output, e.find_socket(output, "Image")?)?;
        e.node_tree_active_set(tree, Some(input))?;
        if !effect { e.editor_set_sequencer_modifier_trait(tree)?; }
        let assigned = if let Some(strip) = active {
            if effect {
                e.set_ptr(strip, "node_group", Some(tree))?;
                true
            } else if e.value(strip)?.int("type") != 4 && !e.value(strip)?.list("modifiers").any(|v| {
                v.int("modifier.flag") & 4 != 0 && v.int("modifier.type") == 9
            }) {
                let modifier = e.vse_modifier_new(strip, "Compositor", "COMPOSITOR")?;
                e.set_ptr(modifier, "node_group", Some(tree))?;
                true
            } else { false }
        } else { false };
        if !assigned { e.apidata_add_initial_user(tree)?; }
        Ok(FINISHED)
    })
}

fn interface_item<const KIND: u8>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree(e, t)?;
    let ty = choice(kw, "item_type", "INPUT", &["INPUT", "OUTPUT", "PANEL"])?;
    match KIND {
        0 => e.node_editor_interface_add(tree, ty)?,
        1 => e.node_editor_interface_duplicate(tree)?,
        _ => e.node_editor_interface_remove(tree)?,
    }
    Ok(FINISHED)
}

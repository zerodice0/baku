//! Data operations for the node editor, also available in a saved editor context.

use super::data_blocks::{operator_bool, operator_string};
use super::animation_editor::{pixel, view_axis};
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

pub(super) const OPS: &[Op] = &[
    Op { id: "node.add_node", keys: &["settings", "use_transform", "type", "visible_output"], poll: editable, run: add_node },
    Op { id: "node.add_empty_group", keys: ADD_KEYS, poll: editable, run: add_empty_group },
    Op { id: "node.add_typed_bundle", keys: ADD_KEYS, poll: bundle_tree, run: add_bundle },
    Op { id: "node.add_simulation_zone", keys: ZONE_KEYS, poll: geometry_tree, run: zone::<0> },
    Op { id: "node.add_repeat_zone", keys: ZONE_KEYS, poll: geometry_tree, run: zone::<1> },
    Op { id: "node.add_foreach_geometry_element_zone", keys: ZONE_KEYS, poll: geometry_tree, run: zone::<2> },
    Op { id: "node.add_closure_zone", keys: ZONE_KEYS, poll: bundle_tree, run: zone::<3> },
    Op { id: "node.select_all", keys: &["action"], poll: has_tree, run: select_all },
    Op { id: "node.select_box", keys: &["xmin", "xmax", "ymin", "ymax", "mode", "wait_for_input", "tweak"], poll: node_region, run: select_region::<false> },
    Op { id: "node.select_circle", keys: &["x", "y", "radius", "mode", "wait_for_input"], poll: node_region, run: select_region::<true> },
    Op { id: "node.hide_toggle", keys: &[], poll: has_tree, run: toggle_display::<0> },
    Op { id: "node.hide_socket_toggle", keys: &[], poll: has_tree, run: toggle_display::<1> },
    Op { id: "node.collapse_hide_unused_toggle", keys: &[], poll: has_tree, run: toggle_display::<2> },
    Op { id: "node.mute_toggle", keys: &[], poll: editable, run: mute_toggle },
    Op { id: "node.duplicate", keys: &["keep_inputs", "linked"], poll: editable, run: duplicate },
    Op { id: "node.add_color", keys: &["color", "gamma", "has_alpha"], poll: editable, run: background_node_placement::<0> },
    Op { id: "node.join", keys: &[], poll: editable, run: background_node_placement::<1> },
    Op { id: "node.duplicate_move", keys: &["NODE_OT_duplicate", "NODE_OT_translate_attach"], poll: editable, run: background_node_placement::<2> },
    Op { id: "node.duplicate_move_keep_inputs", keys: &["NODE_OT_duplicate", "NODE_OT_translate_attach"], poll: editable, run: background_node_placement::<2> },
    Op { id: "node.duplicate_move_linked", keys: &["NODE_OT_duplicate", "NODE_OT_translate_attach"], poll: editable, run: background_node_placement::<2> },
    Op { id: "node.move_detach_links", keys: &["NODE_OT_links_detach", "TRANSFORM_OT_translate"], poll: editable, run: background_node_placement::<3> },
    Op { id: "node.move_detach_links_release", keys: &["NODE_OT_links_detach", "NODE_OT_translate_attach"], poll: editable, run: background_node_placement::<3> },
    Op { id: "node.test_inlining_shader_nodes", keys: &[], poll: editable, run: inline_shader_nodes },
    Op { id: "node.group_make", keys: &[], poll: editable, run: group_make },
    Op { id: "node.delete", keys: &[], poll: editable, run: cut_nodes::<0> },
    Op { id: "node.delete_reconnect", keys: &[], poll: editable, run: cut_nodes::<1> },
    Op { id: "node.links_detach", keys: &[], poll: editable, run: cut_nodes::<2> },
    Op { id: "node.interface_item_new", keys: &["item_type"], poll: editable, run: interface_item::<0> },
    Op { id: "node.interface_item_duplicate", keys: &[], poll: interface_active, run: interface_item::<1> },
    Op { id: "node.interface_item_remove", keys: &[], poll: interface_active, run: interface_item::<2> },
    Op { id: "node.duplicate_compositing_node_group", keys: &["SCENE_OT_duplicate_compositor_effect_node_group"], poll: has_compositing_tree, run: duplicate_compositing_tree },
    Op { id: "node.new_compositor_sequencer_node_group", keys: &["name"], poll: |_, _, _| true, run: new_sequencer_compositor },
];

fn space(e: &NativeEngine, t: &Targets) -> Option<Handle> {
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
    // Unpinned spaces do not have an editing tree in old files. The editor's scene/owner
    // determines the appropriate tree rather than whichever node group happens to be first.
    Ok(match raw.string("tree_idname") {
        "CompositorNodeTree" => e.ptr(t.scene(e)?, "compositing_node_group")?,
        "ShaderNodeTree" if raw.int("shaderfrom") == 1 => {
            match e.ptr(t.scene(e)?, "world")? { Some(w) => e.node_tree(w)?, None => None }
        }
        _ => None,
    })
}

pub(super) fn tree(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    resolve_tree(e, t)?.ok_or_else(|| ShimError::missing("the node editor has no editing tree"))
}

fn has_tree(e: &NativeEngine, t: &Targets, _: &str) -> bool { tree(e, t).is_ok() }

pub(super) fn editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    tree(e, t).and_then(|h| e.value(h)).is_ok_and(|v| v.ptr("id.lib") == 0)
}

fn node_region(e: &NativeEngine, t: &Targets, op: &str) -> bool {
    has_tree(e, t, op) && t.region.and_then(|r| e.value(r).ok()).is_some_and(|r| r.int("regiontype") == 0)
}

fn select_region<const CIRCLE: bool>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let mode = choice(kw, "mode", "SET", &["SET", "ADD", "SUB"])?;
    operator_bool(kw, "wait_for_input", true)?;
    let region = e.value(t.region.ok_or_else(|| ShimError::missing("the node editor has no window region"))?)?;
    let x_axis = view_axis(region, true)?;
    let y_axis = view_axis(region, false)?;
    // Background Blender loads node draw bounds as empty rectangles at the
    // origin; their displayed bounds are computed only when drawing an editor.
    let hit = if CIRCLE {
        let x = x_axis.view(pixel(kw, "x", 0)? as f32);
        let y = y_axis.view(pixel(kw, "y", 0)? as f32);
        let width = region.int("winrct.xmax") as f32 - region.int("winrct.xmin") as f32;
        if width <= 0. { return Err(ShimError::unsupported("saved node window has no width for circle selection")); }
        let radius = pixel(kw, "radius", 25)?.max(1) as f32 * x_axis.span / width;
        x * x + y * y <= radius * radius
    } else {
        operator_bool(kw, "tweak", false)?;
        let [left, right] = ["xmin", "xmax"].map(|name| pixel(kw, name, 0).map(|x| x_axis.view(x as f32)));
        let [bottom, top] = ["ymin", "ymax"].map(|name| pixel(kw, name, 0).map(|y| y_axis.view(y as f32)));
        (left?..=right?).contains(&0.) && (bottom?..=top?).contains(&0.)
    };
    if !hit && mode != "SET" { return Ok(FINISHED); }
    let nodes = e.nodes(tree(e, t)?)?;
    let select = hit && mode != "SUB";
    e.transaction(|e| {
        for node in nodes {
            if (e.value(node)?.int("flag") & SELECTED != 0) != select { e.set_bool(node, "select", select)?; }
        }
        Ok(FINISHED)
    })
}

fn geometry_tree(e: &NativeEngine, t: &Targets, op: &str) -> bool {
    editable(e, t, op) && tree(e, t).and_then(|h| e.value(h)).is_ok_and(|v| v.string("idname") == "GeometryNodeTree")
}

fn bundle_tree(e: &NativeEngine, t: &Targets, op: &str) -> bool {
    editable(e, t, op) && tree(e, t).and_then(|h| e.value(h)).is_ok_and(|v| {
        matches!(v.string("idname"), "GeometryNodeTree" | "CompositorNodeTree")
    })
}

fn nodes_selected(e: &NativeEngine, tree: Handle) -> Rna<Vec<Handle>> {
    let mut nodes = e.nodes(tree)?;
    nodes.retain(|&node| e.value(node).is_ok_and(|v| v.int("flag") & SELECTED != 0));
    Ok(nodes)
}

fn deselect(e: &mut NativeEngine, tree: Handle) -> Rna<()> {
    for node in nodes_selected(e, tree)? { e.set_bool(node, "select", false)?; }
    Ok(())
}

fn cursor(e: &NativeEngine, t: &Targets) -> [f32; 2] {
    space(e, t).and_then(|h| e.value(h).ok()).map_or([0.; 2], |v| v.floats::<2>("cursor"))
}

fn finite_vec2(value: &Value, name: &str) -> Rna<[f32; 2]> {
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

fn add_settings(kw: &Map<String, Value>) -> Rna<Vec<(&str, Value)>> {
    if operator_bool(kw, "use_transform", false)? {
        return Err(ShimError::unsupported("use_transform=true requires an interactive transform"));
    }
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

fn apply_settings(e: &mut NativeEngine, node: Handle, settings: &[(&str, Value)]) -> Rna<()> {
    for (path, value) in settings {
        // Assign RNA properties, never eval() or create arbitrary custom properties.
        e.set_json(node, path, value.clone()).map_err(|err| {
            ShimError::value(format!("settings {path}={value}: {err}"))
        })?;
    }
    Ok(())
}

fn make_node(e: &mut NativeEngine, tree: Handle, ty: &str, at: [f32; 2]) -> Rna<Handle> {
    let kind = e.value(tree)?.string("idname");
    let Some((name, _)) = NativeEngine::blender_editor_node(kind, ty) else {
        return Err(ShimError::value(format!("type={ty:?} is not registered for {kind}")));
    };
    e.create_node_at(tree, ty, name, at)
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

fn add_empty_group(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let settings = add_settings(kw)?;
    let host = tree(e, t)?;
    let at = cursor(e, t);
    let kind = e.value(host)?.string("idname").to_owned();
    let group_node = match kind.as_str() {
        "GeometryNodeTree" => "GeometryNodeGroup", "ShaderNodeTree" => "ShaderNodeGroup",
        "CompositorNodeTree" => "CompositorNodeGroup", "TextureNodeTree" => "TextureNodeGroup",
        _ => return Err(ShimError::unsupported(format!("empty group in {kind}"))),
    };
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
    if operator_bool(kw, "use_transform", false)? {
        return Err(ShimError::unsupported("use_transform=true requires an interactive transform"));
    }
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

fn zone<const KIND: u8>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (input, output, connect) = match KIND {
        0 => ("GeometryNodeSimulationInput", "GeometryNodeSimulationOutput", true),
        1 => ("GeometryNodeRepeatInput", "GeometryNodeRepeatOutput", true),
        2 => ("GeometryNodeForeachGeometryElementInput", "GeometryNodeForeachGeometryElementOutput", false),
        _ => ("NodeClosureInput", "NodeClosureOutput", false),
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
        if connect {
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

fn background_node_placement<const KIND: u8>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    if KIND != 0 && nodes_selected(e, tree(e, t)?)?.is_empty() {
        return Ok(if KIND == 2 { CANCELLED } else { FINISHED });
    }
    Err(ShimError::unsupported(format!(
        "args={}: background Blender node placement requires a nonzero UI scale to keep node locations finite",
        Value::Object(kw.clone()),
    )))
}

fn inline_shader_nodes(
    e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let host = tree(e, t)?;
    let tree_value = e.value(host)?;
    let kind = tree_value.string("idname").to_owned();
    let group_node = match kind.as_str() {
        "GeometryNodeTree" => "GeometryNodeGroup",
        "ShaderNodeTree" => "ShaderNodeGroup",
        "CompositorNodeTree" => "CompositorNodeGroup",
        "TextureNodeTree" => "TextureNodeGroup",
        _ => return Err(ShimError::unsupported(format!("shader inlining for tree type {kind:?}"))),
    };
    let name = format!("NT{} Inlined", tree_value.id_name());
    let mut stack = vec![host];
    let mut visited = HashSet::new();
    while let Some(tree) = stack.pop() {
        if !visited.insert(tree) { continue; }
        for node in e.nodes(tree)? {
            let value = e.value(node)?;
            let id = value.string("idname");
            if matches!(id, "ShaderNodeOutputMaterial" | "ShaderNodeOutputWorld" | "ShaderNodeOutputLight" |
                "ShaderNodeOutputAOV" | "ShaderNodeOutputLineStyle" | "GeometryNodeWarning")
            {
                return Err(ShimError::unsupported(format!("evaluating {id} while inlining a shader node tree")));
            }
            if matches!(id, "GeometryNodeGroup" | "ShaderNodeGroup" | "CompositorNodeGroup" | "TextureNodeGroup")
                && let Some(nested) = e.ptr(node, "id")?
            {
                stack.push(nested);
            }
        }
    }
    e.transaction(|e| {
        // With no shader output sockets or side-effect nodes, there is no
        // work scheduled in the inliner and the generated tree remains empty.
        let out = e.create_node_group(&name, &kind)?;
        deselect(e, host)?;
        let node = make_node(e, host, group_node, [0., 0.])?;
        e.set_ptr(node, "node_tree", Some(out))?;
        e.node_tree_active_set(host, Some(node))?;
        Ok(FINISHED)
    })
}

fn group_make(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree(e, t)?;
    let space = space(e, t);
    e.transaction(|e| {
        let Some(wrapper) = e.editor_group_geometry_nodes(tree)? else { return Ok(CANCELLED); };
        if let Some(space) = space { e.editor_enter_node_group(space, wrapper)?; }
        Ok(FINISHED)
    })
}

fn cut_nodes<const KIND: u8>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree(e, t)?;
    e.editor_cut_nodes(tree, KIND != 0, KIND != 2)?;
    Ok(FINISHED)
}

fn interface_active(e: &NativeEngine, t: &Targets, op: &str) -> bool {
    editable(e, t, op) && tree(e, t).and_then(|h| e.node_editor_interface_active(h)).is_ok_and(|i| i.is_some())
}

fn compositing_tree(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    e.ptr(t.scene(e)?, "compositing_node_group")
}

fn has_compositing_tree(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    compositing_tree(e, t).is_ok_and(|h| h.is_some())
}

fn duplicate_compositing_tree(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if kw.get("SCENE_OT_duplicate_compositor_effect_node_group").is_some_and(|v| v.as_object().is_none_or(|o| !o.is_empty())) {
        return Err(ShimError::value("SCENE_OT_duplicate_compositor_effect_node_group expects an empty options object"));
    }
    let scene = t.scene(e)?;
    let tree = compositing_tree(e, t)?.ok_or_else(|| ShimError::missing("the scene has no compositor node group"))?;
    e.transaction(|e| {
        let copy = e.copy_id(tree)?;
        e.set_ptr(scene, "compositing_node_group", Some(copy))?;
        // The Blender macro preserves the old group's accumulated user count.
        e.apidata_add_initial_user(tree)?;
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

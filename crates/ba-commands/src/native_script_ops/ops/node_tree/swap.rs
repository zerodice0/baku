use super::*;
use super::super::node_edit::{add_settings, apply_settings};
use std::collections::HashMap;

const MATH: &[&str] = &["ShaderNodeMath", "ShaderNodeVectorMath", "FunctionNodeIntegerMath", "FunctionNodeBooleanMath", "FunctionNodeBitMath"];
const SWITCH: &[&str] = &["GeometryNodeSwitch", "GeometryNodeMenuSwitch", "GeometryNodeIndexSwitch"];
const BUNDLE: &[&str] = &["NodeCombineBundle", "NodeSeparateBundle"];

pub(super) fn poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e, t, mode) && tree(e, t).and_then(|tree| nodes_selected(e, tree)).is_ok_and(|nodes| !nodes.is_empty())
}

fn socket(e: &NativeEngine, node: Handle, name: &str) -> Rna<Option<Handle>> {
    Ok(e.collection_items(node, "inputs")?.into_iter().find(|&h| e.value(h).is_ok_and(|s| s.string("name") == name)))
}

fn transfer_datablocks(e: &mut NativeEngine, old: Handle, new: Handle, settings: &[(&str, Value)]) -> Rna<()> {
    for (prop, name) in [("collection", "Collection"), ("image", "Image"), ("material", "Material"), ("object", "Object")] {
        if settings.iter().any(|(key, _)| *key == prop) { continue; }
        let value = if let Ok(value) = e.ptr(old, prop) { value }
        else if let Some(input) = socket(e, old, name)? { e.ptr(input, "default_value").ok().flatten() }
        else { None };
        let Some(value) = value else { continue; };
        if e.ptr(new, prop).is_ok() { e.set_ptr(new, prop, Some(value))?; }
        else if let Some(input) = socket(e, new, name)? && e.ptr(input, "default_value").is_ok() {
            e.set_ptr(input, "default_value", Some(value))?;
        }
    }
    Ok(())
}

fn copy_props(e: &mut NativeEngine, old: Handle, new: Handle, settings: &[(&str, Value)]) -> Rna<()> {
    for prop in ["color", "hide", "label", "mute", "show_options", "show_preview", "show_texture", "use_alpha", "use_clamp", "use_custom_color", "operation", "domain", "data_type", "interpolation"] {
        if settings.iter().any(|(key, _)| *key == prop) { continue; }
        if let Ok(value) = e.get_json(old, prop) && e.get_json(new, prop).is_ok() {
            // Enum identifiers need not be accepted by both node types.
            if let Err(err) = e.set_json(new, prop, value) {
                if !matches!(prop, "operation" | "domain" | "data_type" | "interpolation") { return Err(err); }
            }
        }
    }
    if let Some(parent) = e.ptr(old, "parent").ok().flatten() { e.set_ptr(new, "parent", Some(parent))?; }
    let location = e.get_json(old, "location_absolute")?;
    e.set_json(new, "location_absolute", location)?;
    for prop in ["frame_current", "frame_duration", "frame_offset", "frame_start", "tile", "use_auto_refresh", "use_cyclic"] {
        let path = format!("image_user.{prop}");
        if let Ok(value) = e.get_json(old, &path) && e.get_json(new, &path).is_ok() { e.set_json(new, &path, value)?; }
    }
    Ok(())
}

fn cast_value(e: &NativeEngine, old: Handle, new: Handle) -> Rna<Option<Value>> {
    let from = e.value(old)?.int("type");
    let to = e.value(new)?.int("type");
    let Ok(value) = e.get_json(old, "default_value") else { return Ok(None); };
    if from == to { return Ok(Some(value)); }
    if !matches!(from, 0 | 1 | 2 | 4 | 6) || !matches!(to, 0 | 1 | 2 | 4 | 6) { return Ok(None); }
    let scalar = match from {
        0 | 6 => value.as_f64(),
        4 => value.as_bool().map(|b| if b { 1. } else { 0. }),
        1 => value.as_array().filter(|v| !v.is_empty()).map(|v| v.iter().filter_map(Value::as_f64).sum::<f64>() / v.len() as f64),
        2 => value.as_array().filter(|v| v.len() >= 3).map(|v| [0.2126, 0.7152, 0.0722].into_iter().zip(v).map(|(w, c)| w * c.as_f64().unwrap_or(0.)).sum()),
        _ => None,
    };
    let Some(x) = scalar else { return Ok(None); };
    Ok(Some(match to {
        0 => json!(x), 6 => json!(x as i32), 4 => json!(if from == 1 { x != 0. } else { x > 0. }),
        1 if from == 2 => Value::Array(value.as_array().unwrap()[..3].to_vec()),
        1 => json!([x, x, x]), 2 if from != 1 => json!([x, x, x, 1.]),
        _ => return Ok(None),
    }))
}

fn socket_mapping(e: &mut NativeEngine, old: Handle, new: Handle, output: bool, settings: &[(&str, Value)],
    map: &mut HashMap<Handle, Option<(Handle, Handle)>>) -> Rna<()> {
    let from = e.value(old)?.string("idname");
    let to = e.value(new)?.string("idname");
    let both_switch = SWITCH.contains(&from) && SWITCH.contains(&to);
    let by_index = (MATH.contains(&from) && MATH.contains(&to)) || both_switch;
    let reroute = from == "NodeReroute";
    let list = if output { "outputs" } else { "inputs" };
    let to_list = e.collection_items(new, list)?;
    for (index, prior) in e.collection_items(old, list)?.into_iter().enumerate() {
        let name = e.value(prior)?.string("name").to_owned();
        let dest = if by_index { to_list.get(index).copied() }
        else if reroute { to_list.iter().copied().find(|&s| links::available(e,s) && if output { links::compatible(e, s, prior) } else { links::compatible(e, prior, s) }) }
        else { to_list.iter().copied().find(|&s| e.value(s).is_ok_and(|v| v.string("name") == name)) };
        let dest = dest.filter(|&s| links::available(e, s));
        if let Some(dest) = dest && !output && !reroute && !(index == 0 && both_switch)
            && (settings.is_empty() || {
                let property = format!("inputs[{}].default_value", json!(name));
                !settings.iter().any(|(key, _)| *key == property)
            })
            && let Some(value) = cast_value(e, prior, dest)?
        {
            if let Ok(Some(ptr)) = e.ptr(prior, "default_value") && e.ptr(dest, "default_value").is_ok() {
                e.set_ptr(dest, "default_value", Some(ptr))?;
            } else if e.get_json(dest, "default_value").is_ok() && e.ptr(dest, "default_value").is_err() {
                e.set_json(dest, "default_value", value)?;
            }
        }
        map.insert(prior, dest.map(|dest| (new, dest)));
    }
    Ok(())
}

fn switch_list(node_type: &str) -> Option<&'static str> {
    match node_type {
        "GeometryNodeMenuSwitch" => Some("enum_items"),
        "GeometryNodeIndexSwitch" => Some("index_switch_items"),
        _ => None,
    }
}

fn transfer_switch(e: &mut NativeEngine, old: Handle, new: Handle, from: &str, to: &str) -> Rna<()> {
    if !SWITCH.contains(&from) || !SWITCH.contains(&to) { return Ok(()); }
    let selector = e.collection_items(old, "inputs")?[0];
    let value = e.get_json(selector, "default_value")?;
    let old_items = switch_list(from).map(|list| e.geometry_node_items(old, list)).transpose()?;
    let index = if from == "GeometryNodeMenuSwitch" {
        old_items.as_ref().and_then(|items| items.iter().position(|item| item["name"] == value)).unwrap_or(0) as i32
    } else if from == "GeometryNodeSwitch" {
        i32::from(value.as_bool().unwrap_or(false))
    } else { value.as_i64().unwrap_or(0) as i32 };
    if from == "GeometryNodeSwitch" || to == "GeometryNodeSwitch" {
        let from_prop = if from == "GeometryNodeSwitch" { "input_type" } else { "data_type" };
        let to_prop = if to == "GeometryNodeSwitch" { "input_type" } else { "data_type" };
        e.set_json(new, to_prop, e.get_json(old, from_prop)?)?;
    }
    if let Some(list) = switch_list(to) {
        e.geometry_item_edit(new, list, "clear", 0, 0, "")?;
        let count = old_items.as_ref().map_or(2, Vec::len);
        for index in 0..count {
            let name = if to == "GeometryNodeIndexSwitch" { String::new() }
                else if from == "GeometryNodeSwitch" { ["False", "True"][index].to_owned() }
                else { index.to_string() };
            e.geometry_node_new_item(new, list, "FLOAT", &name)?;
        }
    }
    let selector = e.collection_items(new, "inputs")?[0];
    match to {
        "GeometryNodeSwitch" => e.set_socket_bool(selector, index != 0)?,
        "GeometryNodeIndexSwitch" => e.set_socket_int(selector, index)?,
        "GeometryNodeMenuSwitch" => {
            let name = if from == "GeometryNodeSwitch" { if index == 0 { "False" } else { "True" }.to_owned() } else { index.to_string() };
            e.set_json(selector, "default_value", json!(name))?;
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn zone_pair(e: &NativeEngine, graph: Handle, node: Handle) -> Rna<Option<(Handle, Handle)>> {
    if let Some(output) = e.geometry_paired_output(node)? { return Ok(Some((node, output))); }
    Ok(e.editor_zone_input(graph, node)?.map(|input| (input, node)))
}

fn transfer_bundle(e: &mut NativeEngine, old: Handle, new: Handle) -> Rna<()> {
    if !BUNDLE.contains(&e.value(old)?.string("idname")) || !BUNDLE.contains(&e.value(new)?.string("idname")) { return Ok(()); }
    for item in e.geometry_node_items(old, "bundle_items")? {
        let made = e.geometry_node_new_item(new, "bundle_items", item["socket_type"].as_str().unwrap_or("FLOAT"), item["name"].as_str().unwrap_or(""))?;
        if let Some(ty) = item["structure_type"].as_str() {
            e.geometry_item_edit(new, "bundle_items", "structure_type", made["identifier"].as_i64().unwrap(), 0, ty)?;
        }
    }
    Ok(())
}

fn transfer_links(e: &mut NativeEngine, graph: Handle, map: &HashMap<Handle, Option<(Handle, Handle)>>) -> Rna<()> {
    for link in e.links(graph)? {
        let [from, out, to, input] = e.editor_link_endpoints(link)?;
        let (next_out, next_in) = (map.get(&out), map.get(&input));
        if next_out.is_none() && next_in.is_none() { continue; }
        let Some((nf, no)) = next_out.copied().unwrap_or(Some((from, out))) else { e.remove_link(graph, link)?; continue; };
        let Some((nt, ni)) = next_in.copied().unwrap_or(Some((to, input))) else { e.remove_link(graph, link)?; continue; };
        if nf == nt || !links::compatible(e, no, ni) { e.remove_link(graph, link)?; continue; }
        if input == ni {
            e.editor_rewire_link_output(graph, link, nf, no)?;
        } else {
            let muted = e.value(link)?.int("flag") & 16 != 0;
            e.remove_link(graph, link)?;
            let made = links::add_link(e, graph, nf, no, nt, ni, true)?;
            if muted { e.set_bool(made, "is_muted", true)?; }
        }
    }
    Ok(())
}

fn apply_output(e: &mut NativeEngine, graph: Handle, node: Handle, name: &str, redirect: bool) -> Rna<()> {
    if name.is_empty() { return Ok(()); }
    let outputs = e.collection_items(node, "outputs")?;
    let target = outputs.iter().copied().find(|&s| e.value(s).is_ok_and(|v| v.string("name") == name));
    if redirect && target.is_none() { return Ok(()); }
    let mut map = HashMap::new();
    for out in outputs {
        let hide = Some(out) != target;
        e.set_bool(out, "hide", hide)?;
        if redirect && hide { map.insert(out, target.map(|s| (node, s))); }
    }
    if !map.is_empty() { transfer_links(e, graph, &map)?; }
    Ok(())
}

fn replace(e: &mut NativeEngine, graph: Handle, nodes: Vec<Handle>, ty: &str, group: Option<Handle>, group_asset: bool,
    typed_bundle: bool, visible: &str, settings: &[(&str, Value)]) -> Rna<()> {
    let mut map = HashMap::new();
    let mut old_nodes = Vec::new();
    let mut last = None;
    for node in nodes {
        if old_nodes.contains(&node) { continue; }
        let from = e.value(node)?.string("idname").to_owned();
        if from == ty && add::group_type(e.value(graph)?.string("idname")) != Some(ty) {
            if let Some((input, output)) = zone_pair(e, graph, node)? {
                apply_settings(e, input, settings)?;
                apply_settings(e, output, settings)?;
            } else { apply_settings(e, node, settings)?; }
            apply_output(e, graph, node, visible, true)?;
            if typed_bundle { e.geometry_node_new_item(node, "bundle_items", "STRING", "Type")?; }
            continue;
        }
        let from_reroute = from == "NodeReroute";
        let pair = zone_pair(e, graph, node)?;
        let replacement = make_node(e, graph, ty, [0., 0.])?;
        if let Some(group) = group { e.set_ptr(replacement, "node_tree", Some(group))?; }
        apply_settings(e, replacement, settings)?;
        copy_props(e, node, replacement, settings)?;
        if let Some((input, output)) = pair {
            if [input, output].into_iter().all(|h| e.value(h).is_ok_and(|n| n.int("flag") & 1 != 0)) {
                let [x, y] = e.value(input)?.floats::<2>("location");
                let [u, v] = e.value(output)?.floats::<2>("location");
                e.set_json(replacement, "location_absolute", json!([(x + u) / 2., (y + v) / 2.]))?;
            }
        } else {
            transfer_datablocks(e, node, replacement, settings)?;
            transfer_switch(e, node, replacement, &from, ty)?;
            transfer_bundle(e, node, replacement)?;
        }
        if typed_bundle { e.geometry_node_new_item(replacement, "bundle_items", "STRING", "Type")?; }
        if group_asset && let Some(group) = group {
            let width = e.value(group)?.int("default_group_node_width");
            let name = e.value(group)?.id_name().to_owned();
            e.editor_node_unique_name(graph, replacement, &name)?;
            e.set_json(replacement, "width", json!(width))?;
            e.editor_set_node_flags(&[(replacement, 0)], 2)?;
        }
        if from_reroute {
            let [x, y] = e.value(replacement)?.floats::<2>("location");
            let width = e.value(replacement)?.float("width");
            e.set_json(replacement, "location_absolute", json!([x - width / 2., y + 10.]))?;
        }
        apply_output(e, graph, replacement, visible, false)?;
        let (input, output) = pair.unwrap_or((node, node));
        socket_mapping(e, input, replacement, false, settings, &mut map)?;
        socket_mapping(e, output, replacement, true, settings, &mut map)?;
        e.set_bool(replacement, "select", true)?;
        last = Some(replacement);
        old_nodes.push(input);
        if input != output { old_nodes.push(output); }
    }
    transfer_links(e, graph, &map)?;
    e.editor_remove_replaced_nodes(graph, &old_nodes)?;
    if let Some(last) = last { e.node_tree_active_set(graph, Some(last))?; }
    Ok(())
}

pub(super) fn node(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let ty = operator_string(kw, "type", "")?;
    if ty.is_empty() { return Ok(CANCELLED); }
    let visible = operator_string(kw, "visible_output", "")?;
    let settings = add_settings(kw)?;
    let graph = tree(e, t)?;
    let nodes = nodes_selected(e, graph)?;
    e.transaction(|e| replace(e, graph, nodes, ty, None, false, false, visible, &settings))?;
    Ok(FINISHED)
}

fn empty_group(e: &mut NativeEngine, kind: &str) -> Rna<Handle> {
    let graph = e.create_node_group("NodeGroup", kind)?;
    let input = make_node(e, graph, "NodeGroupInput", [-200., 0.])?;
    let x = -200. - e.value(input)?.float("width");
    e.set_json(input, "location", json!([x, 0.]))?;
    let output = make_node(e, graph, "NodeGroupOutput", [200., 0.])?;
    e.editor_set_node_flags(&[(input, 0), (output, 64)], 65)?;
    Ok(graph)
}

fn zone_items(e: &NativeEngine, node: Handle, input: bool) -> Option<&'static str> {
    Some(match e.value(node).ok()?.string("idname") {
        "GeometryNodeRepeatOutput" => "repeat_items",
        "GeometryNodeSimulationOutput" => "state_items",
        "NodeClosureOutput" if input => "input_items",
        "NodeClosureOutput" => "output_items",
        _ => return None,
    })
}

fn move_zone_items(e: &mut NativeEngine, old: Handle, list: &str, new: Handle, target_list: &str) -> Rna<()> {
    let mut names = e.geometry_node_items(new, target_list)?.into_iter()
        .filter_map(|row| row["name"].as_str().map(str::to_owned)).collect::<std::collections::HashSet<_>>();
    for row in e.geometry_node_items(old, list)? {
        let (Some(name), Some(ty)) = (row["name"].as_str(), row["socket_type"].as_str()) else { continue; };
        if !names.contains(name) && e.geometry_node_new_item(new, target_list, ty, name).is_ok() {
            names.insert(name.to_owned());
        }
    }
    Ok(())
}

pub(super) fn zone(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let in_type = operator_string(kw, "input_node_type", "")?;
    let out_type = operator_string(kw, "output_node_type", "")?;
    if in_type.is_empty() || out_type.is_empty() { return Ok(CANCELLED); }
    let offset = kw.get("offset").map_or(Ok([150., 0.]), |v| finite_vec2(v, "offset"))?;
    let default_link = operator_bool(kw, "add_default_geometry_link", false)?;
    let settings = add_settings(kw)?;
    let graph = tree(e, t)?;
    let selected = nodes_selected(e, graph)?;
    e.transaction(|e| {
        let mut sockets = HashMap::new();
        let mut removed = Vec::new();
        let mut made = Vec::new();
        let mut unprocessed_pairs = std::collections::HashSet::new();
        for node in selected {
            if removed.contains(&node) { continue; }
            let pair = zone_pair(e, graph, node)?;
            if matches!(e.value(node)?.string("idname"), kind if kind == in_type || kind == out_type) {
                if let Some((a, b)) = pair {
                    if unprocessed_pairs.insert(a) {
                        apply_settings(e, a, &settings)?;
                        apply_settings(e, b, &settings)?;
                    }
                } else { apply_settings(e, node, &settings)?; }
                continue;
            }
            let input = make_node(e, graph, in_type, [0., 0.])?;
            let output = make_node(e, graph, out_type, [0., 0.])?;
            apply_settings(e, input, &settings)?;
            apply_settings(e, output, &settings)?;
            e.geometry_pair_zone(input, output)?;
            if let Some((a, b)) = pair {
                if matches!(in_type, "GeometryNodeRepeatInput" | "GeometryNodeSimulationInput") {
                    let list = zone_items(e, output, false).unwrap();
                    e.geometry_item_edit(output, list, "clear", 0, 0, "")?;
                    for (prior, is_input) in [(a, true), (b, false)] {
                        if e.value(prior)?.int("flag") & 1 != 0 && let Some(source) = zone_items(e, b, is_input) {
                            move_zone_items(e, b, source, output, list)?;
                        }
                    }
                } else if in_type == "NodeClosureInput" {
                    for (is_input, target) in [(true, "input_items"), (false, "output_items")] {
                        if let Some(source) = zone_items(e, b, is_input) {
                            move_zone_items(e, b, source, output, target)?;
                        }
                    }
                }
                for (prior, next) in [(a, input), (b, output)] {
                    copy_props(e, prior, next, &settings)?;
                    socket_mapping(e, prior, next, false, &settings, &mut sockets)?;
                    socket_mapping(e, prior, next, true, &settings, &mut sockets)?;
                }
                removed.extend([a, b]);
            } else {
                let [x, y] = e.value(node)?.floats::<2>("location");
                copy_props(e, node, input, &settings)?;
                copy_props(e, node, output, &settings)?;
                e.set_json(input, "location_absolute", json!([x - offset[0], y - offset[1]]))?;
                e.set_json(output, "location_absolute", json!([x + offset[0], y + offset[1]]))?;
                socket_mapping(e, node, input, false, &settings, &mut sockets)?;
                socket_mapping(e, node, output, true, &settings, &mut sockets)?;
                removed.push(node);
            }
            e.editor_set_node_flags(&[(input, 1), (output, 1)], 1)?;
            made.push((input, output, pair.is_none()));
        }
        transfer_links(e, graph, &sockets)?;
        if default_link && e.value(graph)?.string("idname") == "GeometryNodeTree" {
            for &(input, output, new_zone) in &made {
                if !new_zone { continue; }
                let first_geometry = |node, list| -> Rna<Option<Handle>> {
                    Ok(e.collection_items(node, list)?.into_iter()
                        .find(|&socket| e.value(socket).is_ok_and(|v| v.int("type") == 10)))
                };
                if let (Some(from), Some(to)) = (first_geometry(input, "outputs")?, first_geometry(output, "inputs")?)
                    && [from, to].into_iter().all(|s| e.value(s).is_ok_and(|v| v.int("flag") & 4 == 0))
                {
                    e.create_link(graph, input, from, output, to)?;
                }
            }
        }
        e.editor_remove_replaced_nodes(graph, &removed)?;
        if let Some((_, output, _)) = made.last() { e.node_tree_active_set(graph, Some(*output))?; }
        Ok(FINISHED)
    })
}

pub(super) fn group<const BUNDLE: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let nodes = nodes_selected(e, graph)?;
    let kind = e.value(graph)?.string("idname").to_owned();
    e.transaction(|e| {
        if BUNDLE { replace(e, graph, nodes, "NodeCombineBundle", None, false, true, "", &[]) }
        else {
            let group = empty_group(e, &kind)?;
            let ty = add::group_type(&kind).ok_or_else(|| ShimError::value("unsupported node tree type"))?;
            replace(e, graph, nodes, ty, Some(group), false, false, "", &[])
        }
    })?;
    Ok(FINISHED)
}

pub(super) fn asset(run: &mut Run<'_>, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() && kw.is_empty() && t.member_value("event").is_none() { return Ok(PASS_THROUGH); }
    let Some(group) = extras::resolve_asset(run, kw, t)? else { return Ok(CANCELLED); };
    let e = &mut *run.engine;
    let graph = tree(e, t)?;
    let kind = e.value(graph)?.string("idname");
    if kind != e.value(group)?.string("idname") || graph == group { return Ok(CANCELLED); }
    let ty = add::group_type(kind).ok_or_else(|| ShimError::value("unsupported node tree type"))?;
    let nodes = nodes_selected(e, graph)?;
    e.transaction(|e| replace(e, graph, nodes, ty, Some(group), true, false, "", &[]))?;
    Ok(FINISHED)
}

use super::*;
use super::super::data_blocks::operator_int;

pub(super) fn is_viewer(e: &NativeEngine, node: Handle) -> bool {
    e.value(node).is_ok_and(|v| matches!(v.string("idname"), "GeometryNodeViewer" | "CompositorNodeViewer"))
}

pub(super) fn viewer_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    has_tree(e, t, mode) && tree(e, t).and_then(|g| e.value(g)).is_ok_and(|v| matches!(v.string("idname"), "GeometryNodeTree" | "CompositorNodeTree"))
}

pub(super) fn link_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e, t, mode) && viewer_poll(e, t, mode) && !space(e, t).is_some_and(|s| e.value(s).is_ok_and(|v| {
        v.string("tree_idname") == "GeometryNodeTree" && (v.int("node_tree_sub_type") == 1 || v.int("geometry_nodes_type") == 1)
    }))
}

fn workspace(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.member("workspace").or_else(|| {
        let all = e.items(Kind::WorkSpace);
        (all.len() == 1).then(|| all[0])
    })
}

pub(super) fn activate(e: &mut NativeEngine, t: &Targets, graph: Handle, viewer: Handle, toggle: bool) -> Rna<&'static str> {
    if !is_viewer(e, viewer) || !e.nodes(graph)?.contains(&viewer) { return Ok(CANCELLED); }
    let v = e.value(viewer)?;
    let geom = v.string("idname") == "GeometryNodeViewer";
    let enable = !(toggle && geom && v.int("flag") & 64 != 0);
    let changes = e.nodes(graph)?.into_iter().filter(|&n| is_viewer(e, n))
        .map(|n| (n, if n == viewer && enable { 64 } else { 0 })).collect::<Vec<_>>();
    e.transaction(|e| {
        e.editor_set_node_flags(&changes, 64)?;
        if geom {
            let source = space(e, t).filter(|_| enable).map(|s| (s, graph, viewer));
            let item = t.member_value("viewer_item_identifier").and_then(Value::as_i64).and_then(|n| i32::try_from(n).ok());
            let keys = t.member_value("viewer_item_bundle_path").and_then(Value::as_array)
                .map(|items| items.iter().map(|value| value.as_str().filter(|key| !key.contains('\0'))
                    .ok_or_else(|| ShimError::value("viewer bundle keys must be strings without NUL"))).collect::<Rna<Vec<_>>>())
                .transpose()?;
            let closure = match t.member_value("viewer_item_closure").and_then(Value::as_str) {
                None | Some("NONE") => 0, Some("INPUT") => 1, Some("OUTPUT") => 2,
                _ => return Err(ShimError::value("viewer_item_closure must be NONE, INPUT or OUTPUT")),
            };
            let bundle = (!keys.as_deref().unwrap_or_default().is_empty() || closure != 0)
                .then_some((keys.as_deref().unwrap_or_default(), closure));
            e.editor_propagate_geometry_viewer(source, workspace(e, t), item, bundle)?;
        }
        Ok(FINISHED)
    })
}

pub(super) fn op<const STATE: u8>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    if STATE == 1 {
        let current = e.nodes(graph)?.into_iter().find(|&n| e.value(n).is_ok_and(|v| v.string("idname") == "GeometryNodeViewer" && v.int("flag") & 64 != 0));
        if let Some(node) = current {
            e.transaction(|e| {
                e.editor_set_node_flags(&[(node, 0)], 64)?;
                e.editor_propagate_geometry_viewer(None, workspace(e, t), None, None)?;
                Ok(())
            })?;
        }
        return Ok(FINISHED);
    }
    let Some(node) = active(e, t, graph)? else { return Ok(CANCELLED); };
    activate(e, t, graph, node, STATE == 2)
}

pub(super) fn shortcut<const SET: bool>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let index = operator_int(kw, "viewer_index", 0)?;
    if !SET {
        let found = e.nodes(graph)?.into_iter().find(|&n| is_viewer(e, n) && e.value(n).is_ok_and(|v| v.int("custom1") == i64::from(index)));
        let Some(viewer) = found else { reports.push(format!("Shortcut {index} is not assigned to a Viewer node yet")); return Ok(CANCELLED); };
        return activate(e, t, graph, viewer, true);
    }
    let Some(node) = nodes_selected(e, graph)?.first().copied() else { reports.push("Select a node to assign a shortcut".into()); return Ok(CANCELLED); };
    e.transaction(|e| {
        let viewer = if is_viewer(e, node) { Some(node) } else if let Some(viewer) = links::connected_viewer(e, graph, node)? { Some(viewer) } else {
            links::link_viewer(e, &Map::new(), t, reports)?;
            links::connected_viewer(e, graph, node)?
        };
        let Some(viewer) = viewer else { return Ok(CANCELLED); };
        activate(e, t, graph, viewer, false)?;
        e.editor_set_viewer_shortcut(graph, viewer, index)?;
        reports.push(format!("Assigned shortcut {index} to {}", e.value(viewer)?.string("name")));
        Ok(FINISHED)
    })
}

pub(super) fn output_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e, t, mode) && tree(e, t).and_then(|g| e.value(g)).is_ok_and(|v| matches!(v.string("idname"), "GeometryNodeTree" | "CompositorNodeTree" | "ShaderNodeTree"))
}

fn output_node(e: &mut NativeEngine, graph: Handle, node_type: &str) -> Rna<Handle> {
    let mut output = None;
    let mut right = f32::NEG_INFINITY;
    let mut y = 0.;
    for node in e.nodes(graph)? {
        let v = e.value(node)?;
        if v.string("idname") == node_type {
            if v.int("flag") & 64 != 0 { return Ok(node); }
            if output.is_none() { output = Some(node); }
        }
        let [_, r, _, top] = select::rect(e, node)?;
        if right < r { right = r; y = top; }
    }
    if let Some(output) = output { return Ok(output); }
    let node = make_node(e, graph, node_type, [if right.is_finite() { right + 80. } else { 0. }, y])?;
    e.set_bool(node, "select", false)?;
    e.editor_set_node_flags(&[(node, 64)], 64)?;
    if node_type == "NodeGroupOutput" { e.sync_group_node_sockets(node, Some(graph))?; }
    Ok(node)
}

fn socket_id(e: &NativeEngine, node: Handle, list: &str, id: &str) -> Rna<Handle> {
    e.collection_items(node, list)?.into_iter().find(|&h| e.value(h).is_ok_and(|v| v.string("identifier") == id))
        .ok_or_else(|| ShimError::missing(format!("node socket {id}")))
}

fn inspect_output(e: &mut NativeEngine, graph: Handle, output: Handle, from: Handle, ty: &str) -> Rna<String> {
    let mut candidate = None;
    for entry in e.geometry_interface_items(graph)? {
        let item = e.value(entry)?;
        if item.ty() != "bNodeTreeInterfaceSocket" || item.int("flag") & 130 != 130 || item.string("socket_type") != ty { continue; }
        let id = item.string("identifier");
        let current = socket_id(e, output, "inputs", id)?;
        if e.value(graph)?.list("links").any(|l| l.ptr("tosock") == current.old() && l.ptr("fromsock") == from.old()) {
            return Ok(id.to_owned());
        }
        if candidate.is_none() { candidate = Some(id.to_owned()); }
    }
    if let Some(id) = candidate && e.get_json(graph, "users").is_ok_and(|v| v.as_i64().is_some_and(|n| n <= 1)) {
        return Ok(id);
    }
    let (id, ..) = e.tree_interface_new_socket(graph, "(Viewer)", "OUTPUT", ty, "")?;
    e.editor_mark_inspect_output(graph, &id)?;
    Ok(id)
}

fn cleanup_outputs(e: &mut NativeEngine, child: Handle, output: Handle, parent: Handle, wrapper: Handle) -> Rna<()> {
    if !e.get_json(child, "users").is_ok_and(|v| v.as_i64().is_some_and(|n| n <= 1)) { return Ok(()); }
    let linked = e.value(parent)?.list("links").filter(|link| link.ptr("fromnode") == wrapper.old())
        .map(|link| link.ptr("fromsock")).collect::<std::collections::HashSet<_>>();
    let mut stale = Vec::new();
    for entry in e.geometry_interface_items(child)? {
        let v = e.value(entry)?;
        if v.ty() != "bNodeTreeInterfaceSocket" || v.int("flag") & 130 != 130 { continue; }
        let socket = socket_id(e, wrapper, "outputs", v.string("identifier"))?;
        if !linked.contains(&socket.old()) { stale.push(entry); }
    }
    if !stale.is_empty() {
        for item in stale { e.geometry_interface_remove(child, item, true)?; }
        e.sync_group_node_sockets(output, Some(child))?;
        e.sync_group_node_sockets(wrapper, Some(child))?;
    }
    Ok(())
}

pub(super) fn connect(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let kind = e.value(graph)?.string("idname").to_owned();
    let geometry = kind == "GeometryNodeTree";
    let Some(location) = event_point(t, false)? else { return Ok(PASS_THROUGH); };
    if operator_bool(kw, "run_in_geometry_nodes", true)? != geometry { return Ok(PASS_THROUGH); }
    let pick = serde_json::json!({"location": location, "socket_select": true});
    if select::pick(e, pick.as_object().unwrap(), t, reports)? == CANCELLED_PASS { return Ok(CANCELLED); }
    let Some(mut node) = e.node_tree_active_get(graph)? else { return Ok(CANCELLED); };
    let mut sockets = e.collection_items(node, "outputs")?;
    sockets.retain(|&s| links::available(e, s) && e.value(s).is_ok_and(|v| {
        let code = v.int("type");
        if geometry { matches!(code, 10 | 23) } else if kind == "CompositorNodeTree" { matches!(code, 0 | 1 | 2 | 4 | 6 | 23) }
        else { matches!(code, 0 | 1 | 2 | 3 | 4 | 6) }
    }));
    let mut out = sockets.iter().copied().find(|&s| e.value(s).is_ok_and(|v| v.int("flag") & 1 != 0));
    if out.is_none() && !sockets.is_empty() {
        let root = space(e, t).and_then(|s| e.ptr(s, "nodetree").ok().flatten()).unwrap_or(graph);
        let linked = (root == graph && sockets.len() > 1).then(|| {
            e.value(graph).ok()?.list("links").find(|link| {
                link.ptr("fromnode") == node.old() && link.follow("tonode").is_some_and(|n| {
                    matches!(n.string("idname"), "NodeGroupOutput" | "ShaderNodeOutputMaterial" | "ShaderNodeOutputWorld" | "ShaderNodeOutputLight")
                        && n.int("flag") & 64 != 0
                })
            }).map(|link| link.ptr("fromsock"))
        }).flatten();
        let i = linked.and_then(|old| sockets.iter().position(|s| s.old() == old)).map_or(0, |i| (i + 1) % sockets.len());
        out = sockets.get(i).copied();
    }
    let Some(mut out) = out else { return Ok(CANCELLED); };
    let value = e.value(out)?;
    let code = value.int("type");
    let volume = value.string("name") == "Volume";
    let ty = match code { 0 => "NodeSocketFloat", 1 => "NodeSocketVector", 2 => "NodeSocketColor", 3 => "NodeSocketShader",
        4 => "NodeSocketBool", 6 => "NodeSocketInt", 10 => "NodeSocketGeometry", 23 => "NodeSocketSound", _ => return Ok(CANCELLED) };
    let space = space(e, t);
    let mut path = space.and_then(|s| e.value(s).ok()).map_or(Vec::new(), |space| space.list("treepath")
        .map(|row| (row.ptr("nodetree"), row.string("node_name").to_owned())).collect());
    let mut current = graph;
    e.transaction(|e| {
        let mut inspect_chain = Vec::with_capacity(path.len().saturating_sub(1));
        if path.last().is_some_and(|(addr, _)| *addr == graph.old()) {
            while path.len() > 1 {
                let (_, wrapper_name) = path.pop().unwrap();
                let parent_address = path.last().unwrap().0;
                let parent = if let Some(base) = space.and_then(|s| e.ptr(s, "nodetree").ok().flatten()).filter(|h| h.old() == parent_address) {
                    base
                } else { e.library_id(&parent_address.to_string())? };
                let Some(wrapper) = e.nodes(parent)?.into_iter().find(|&h| e.value(h).is_ok_and(|v| v.string("name") == wrapper_name)) else { return Ok(CANCELLED); };
                let output = output_node(e, current, "NodeGroupOutput")?;
                let id = inspect_output(e, current, output, out, ty)?;
                let input = socket_id(e, output, "inputs", &id)?;
                links::add_link(e, current, node, out, output, input, true)?;
                e.sync_group_node_sockets(wrapper, Some(current))?;
                out = socket_id(e, wrapper, "outputs", &id)?;
                inspect_chain.push((current, output, parent, wrapper));
                node = wrapper;
                current = parent;
            }
        }
        let shader_type = if kind != "ShaderNodeTree" { "NodeGroupOutput" } else if space.is_some_and(|s| e.value(s).is_ok_and(|v| v.int("shaderfrom") == 1)) {
            "ShaderNodeOutputWorld"
        } else if space.and_then(|s| e.ptr(s, "id").ok().flatten()).is_some_and(|h| e.kind(h).ok() == Some(Kind::Light)) {
            "ShaderNodeOutputLight"
        } else { "ShaderNodeOutputMaterial" };
        let output = output_node(e, current, shader_type)?;
        if output == node { return Ok(CANCELLED); }
        let inputs = e.collection_items(output, "inputs")?;
        let input = if shader_type != "NodeGroupOutput" { inputs.get(usize::from(volume)).copied() } else {
            inputs.into_iter().find(|&h| links::available(e, h) && e.value(h).is_ok_and(|v| {
                if code == 23 { v.int("type") == 23 } else if geometry { v.int("type") == 10 } else { links::compatible(e, out, h) }
            }))
        };
        let input = if let Some(input) = input { input } else {
            if shader_type != "NodeGroupOutput" { return Ok(CANCELLED); }
            let id = inspect_output(e, current, output, out, ty)?;
            socket_id(e, output, "inputs", &id)?
        };
        if !links::compatible(e, out, input) { return Ok(CANCELLED); }
        links::add_link(e, current, node, out, output, input, true)?;
        for (child, output, parent, wrapper) in inspect_chain.into_iter().rev() {
            cleanup_outputs(e, child, output, parent, wrapper)?;
        }
        Ok(FINISHED)
    })
}

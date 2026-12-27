use super::*;

const INTERFACE: &str = "INTERFACE";
const GLTF_SETTINGS: &str = "glTF Material Output";

fn event_text(t: &Targets) -> Option<&str> {
    t.member_value("event")?.get("text")?.as_str()
}

pub(super) fn find(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let selected = if let Some(node) = t.member("node") { Some(node) }
    else if let Some(name) = event_text(t) {
        e.nodes(graph)?.into_iter().find(|&h| e.value(h).is_ok_and(|v| v.string("name") == name))
    } else { return Ok(if t.invoked() { INTERFACE } else { "PASS_THROUGH" }); };
    let Some(node) = selected else { return Ok(CANCELLED); };
    if !e.nodes(graph)?.contains(&node) { return Ok(CANCELLED); }
    e.transaction(|e| {
        deselect(e, graph)?;
        e.set_bool(node, "select", true)?;
        e.node_tree_active_set(graph, Some(node))?;
        if let Some(region) = t.region {
            let view = e.value(region)?;
            let [left, right, bottom, top] = select::rect(e, node)?;
            if left < view.float("v2d.cur.xmin") || right > view.float("v2d.cur.xmax")
                || bottom < view.float("v2d.cur.ymin") || top > view.float("v2d.cur.ymax")
            { select::frame::<true>(e, &Map::new(), t, reports)?; }
        }
        Ok(FINISHED)
    })
}

pub(super) fn join_named(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let label = kw.get("WM_OT_call_panel").and_then(|v| v.get("label"))
        .map(|v| v.as_str().ok_or_else(|| ShimError::value("frame label must be a string"))).transpose()?
        .or_else(|| event_text(t));
    if let Some(label) = label && let Some(frame) = t.member("node")
        && e.value(frame)?.string("idname") == "NodeFrame" && e.nodes(graph)?.contains(&frame)
    {
        e.set_json(frame, "label", json!(label))?;
        return Ok(FINISHED);
    }
    e.transaction(|e| {
        let frame = make_frame(e,t)?;
        if let Some(label) = label {
            e.set_json(frame, "label", json!(label))?;
            Ok(FINISHED)
        } else { Ok(if t.invoked() { INTERFACE } else { FINISHED }) }
    })
}

pub(super) fn effect_menu_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).and_then(|(_, h)| e.value(h).ok()).is_some_and(|v| matches!(v.ty(), "SpaceProperties" | "SpaceButs") && v.int("mainb") == 20)
}

pub(super) fn effect_menu(_: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    Ok(if t.invoked() { INTERFACE } else { PASS_THROUGH })
}

pub(in crate::native_script_ops::ops) fn make_frame(e: &mut NativeEngine, t: &Targets) -> Rna<Handle> {
    let graph = tree(e,t)?;
    let selected = nodes_selected(e,graph)?;
    let at = if let Some(point) = event_point(t,false)? { select::view_point(e,t,point)? } else { cursor(e,t) };
    let frame = make_node(e,graph,"NodeFrame",[at[0]-30.,at[1]+10.])?;
    e.set_json(frame,"width",json!(160.))?;
    e.editor_join_selected_frame(graph,frame,&selected)?;
    e.node_tree_active_set(graph,Some(frame))?;
    Ok(frame)
}

fn active_material(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    let Some(object) = t.active(e) else { return Ok(None); };
    if let Some(material) = t.material { return Ok(material); }
    let index = (e.value(object)?.int("actcol") - 1).max(0) as usize;
    Ok(e.material_slots(object)?.get(index).copied().flatten())
}

pub(super) fn gltf_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    e.gltf_settings_node_ui().unwrap_or(false)
        && space(e, t).is_some() && active_material(e, t).is_ok_and(|h| h.is_some())
}

pub(super) fn gltf(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(material) = active_material(e, t)? else { return Ok(CANCELLED); };
    let Some(graph) = e.node_tree(material)? else { return Ok(CANCELLED); };
    e.transaction(|e| {
        let group = if let Ok(group) = e.find(Kind::ShaderNodeTree, GLTF_SETTINGS) { group } else {
            let group = e.create_node_group(GLTF_SETTINGS, "ShaderNodeTree")?;
            for (name, default) in [("Occlusion", 0.), ("Thickness", 0.), ("Dispersion", 0.), ("Iridescence Factor", 0.), ("Iridescence Thickness Minimum", 100.)] {
                let (id, ..) = e.tree_interface_new_socket(group, name, "INPUT", "NodeSocketFloat", "")?;
                let item = e.geometry_interface_items(group)?.into_iter().find(|&h| e.value(h).is_ok_and(|v| v.string("identifier") == id))
                    .ok_or_else(|| ShimError::missing("glTF interface socket"))?;
                e.set_json(item, "default_value", json!(default))?;
            }
            let output = make_node(e, group, "NodeGroupOutput", [0., 0.])?;
            let input = make_node(e, group, "NodeGroupInput", [-200., 0.])?;
            e.sync_group_node_sockets(output, Some(group))?;
            e.sync_group_node_sockets(input, Some(group))?;
            group
        };
        let node = make_node(e, graph, "ShaderNodeGroup", [0., 0.])?;
        e.set_ptr(node, "node_tree", Some(group))?;
        Ok(FINISHED)
    })
}

use super::*;
use super::super::data_blocks::operator_int;

fn node_space(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    space(e, t).ok_or_else(|| ShimError::missing("node editor space"))
}

fn depth(e: &NativeEngine, t: &Targets) -> usize {
    space(e, t).and_then(|h| e.value(h).ok()).map_or(0, |v| v.list("treepath").count())
}

pub(super) fn nested(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    has_tree(e, t, mode) && depth(e, t) > 1
}

pub(super) fn group_active(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    space(e, t).is_some() && has_tree(e, t, mode)
        && tree(e, t).and_then(|h| e.value(h)).is_ok_and(|v| add::group_type(v.string("idname")).is_some())
}

pub(super) fn group_edit<const CURSOR: bool>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = node_space(e, t)?;
    let graph = tree(e, t)?;
    let group_ty = add::group_type(e.value(graph)?.string("idname"));
    let node = if CURSOR {
        let Some(point) = event_point(t, false)? else { return Ok(PASS_THROUGH); };
        select::hit(e, graph, select::view_point(e, t, point)?)?
    } else { active(e, t, graph)? };
    let exit = !CURSOR && operator_bool(kw, "exit", false)?;
    if !exit && let Some(node) = node {
        let ty = e.value(node)?.string("idname");
        if group_ty == Some(ty) {
            if let Some(group) = e.ptr(node, "node_tree")? {
                if e.value(group)?.int("id.tag") & 8 == 0 {
                    e.editor_node_path_push(space, window_region(e, t), graph, node)?;
                    return Ok(FINISHED);
                }
            }
            return Ok(if CURSOR { PASS_THROUGH } else { FINISHED });
        }
        if CURSOR && ty != "NodeFrame" { return Ok(PASS_THROUGH); }
    }
    let level = depth(e, t);
    if level > 1 { e.editor_node_path_pop(space, window_region(e, t), level - 2)?; }
    Ok(FINISHED)
}

pub(super) fn parent(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let index = operator_int(kw, "parent_tree_index", 0)?.max(0) as usize;
    Ok(if e.editor_node_path_pop(node_space(e, t)?, window_region(e, t), index)? { FINISHED } else { CANCELLED })
}

pub(super) fn separate(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let ty = choice(kw, "type", "COPY", &["COPY", "MOVE"])?;
    let space = node_space(e, t)?;
    let level = depth(e, t);
    if level < 2 { return Ok(CANCELLED); }
    let current_path = e.ptr(space, "treepath.last")?.ok_or_else(|| ShimError::missing("current node tree path"))?;
    let parent_path = e.ptr(current_path, "prev")?.ok_or_else(|| ShimError::missing("parent node tree path"))?;
    let Some(outer) = e.ptr(parent_path, "nodetree")? else { return Ok(CANCELLED); };
    let inner = tree(e, t)?;
    let c = e.value(current_path)?.floats::<2>("view_center");
    let p = e.value(parent_path)?.floats::<2>("view_center");
    e.transaction(|e| {
        e.editor_group_separate(inner, outer, [c[0] - p[0], c[1] - p[1]], ty == "MOVE")?;
        e.editor_node_path_pop(space, window_region(e, t), level - 2)?;
        Ok(FINISHED)
    })
}

pub(super) fn width_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e, t, mode) && nested(e, t, mode)
}

pub(super) fn group_width(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = node_space(e, t)?;
    let Some(path) = e.ptr(space, "treepath.last")? else { return Ok(CANCELLED); };
    let Some(parent) = e.ptr(path, "prev")? else { return Ok(CANCELLED); };
    let Some(outer) = e.ptr(parent, "nodetree")? else { return Ok(CANCELLED); };
    let name = e.value(path)?.string("node_name");
    let Some(node) = e.nodes(outer)?.into_iter().find(|&h| e.value(h).is_ok_and(|v| v.string("name") == name)) else { return Ok(CANCELLED); };
    e.editor_default_group_width(tree(e, t)?, e.value(node)?.float("width"))?;
    Ok(FINISHED)
}

pub(super) fn toggle_poll<const UNLINK: bool>(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e, t, mode) && tree(e, t).and_then(|graph| e.node_editor_panel_toggle_target(graph, UNLINK)).is_ok_and(|x| x.is_some())
}

pub(super) fn toggle_panel<const UNLINK: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    Ok(if e.node_editor_change_panel_toggle(tree(e, t)?, UNLINK)? { FINISHED } else { CANCELLED })
}

pub(super) fn join(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let selected = nodes_selected(e, graph)?;
    if selected.len() < 2 { return Ok(CANCELLED); }
    if selected.iter().any(|&n| e.value(n).is_ok_and(|v| v.string("idname") != "NodeGroupInput")) {
        return Err(ShimError::value("Selected nodes can't be joined"));
    }
    e.editor_join_group_inputs(graph, &selected, active(e, t, graph)?)?;
    Ok(FINISHED)
}

pub(super) fn attach(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let Some(point) = event_point(t, true)?.or(event_point(t, false)?) else { return Ok(PASS_THROUGH); };
    let [x, y] = select::view_point(e, t, point)?;
    for frame in e.nodes(graph)?.into_iter().rev() {
        if e.value(frame)?.string("idname") != "NodeFrame" || e.value(frame)?.int("flag") & 1 != 0 { continue; }
        let [left, right, bottom, top] = select::rect(e, frame)?;
        if (left..=right).contains(&x) && (bottom..=top).contains(&y) {
            e.editor_parent_nodes(graph, Some(frame))?;
            return Ok(FINISHED);
        }
    }
    Ok(FINISHED)
}

pub(in crate::native_script_ops::ops) fn translate(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let from = event_point(t, false)?;
    let to = event_point(t, true)?;
    let by = if let Some(value) = kw.get("TRANSFORM_OT_translate").and_then(|p| p.get("value")) {
        let vector: [f32; 3] = serde_json::from_value(value.clone()).map_err(|_| ShimError::value("translate.value expects three components"))?;
        [vector[0], vector[1]]
    } else if let (Some(from), Some(to)) = (from, to) {
        let [fx, fy] = select::view_point(e, t, from)?;
        let [tx, ty] = select::view_point(e, t, to)?;
        [tx - fx, ty - fy]
    } else { [0.;2] };
    if !by.iter().all(|v| v.is_finite()) { return Err(ShimError::value("translation must be finite")); }
    e.transaction(|e| {
        let nodes = nodes_selected(e, graph)?;
        if by != [0.;2] {
            for node in nodes {
                let [x,y] = finite_vec2(&e.get_json(node,"location_absolute")?,"location")?;
                e.set_json(node,"location_absolute",serde_json::json!([x+by[0],y+by[1]]))?;
            }
        }
        attach(e, kw, t, reports)?;
        Ok(FINISHED)
    })
}

fn cancel_gesture(t: &Targets) -> bool {
    t.member_value("event").and_then(|v| v.get("type")).and_then(Value::as_str) == Some("ESC")
}

pub(super) fn translate_remove(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    if !cancel_gesture(t) { return translate(e, kw, t, reports); }
    let graph = tree(e, t)?;
    let nodes = nodes_selected(e, graph)?;
    e.transaction(|e| e.editor_remove_replaced_nodes(graph, &nodes))?;
    Ok(CANCELLED)
}

pub(super) fn resize(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if cancel_gesture(t) { return Ok(CANCELLED); }
    let (Some(start), Some(end)) = (event_point(t, false)?, event_point(t, true)?) else { return Ok(PASS_THROUGH); };
    let graph = tree(e, t)?;
    let [x, y] = select::view_point(e, t, start)?;
    let [end_x, end_y] = select::view_point(e, t, end)?;
    let (dx, dy) = (end_x - x, end_y - y);
    let Some(hovered) = select::hit(e, graph, [x, y])? else { return Ok(CANCELLED); };
    let data = e.value(hovered)?;
    let is_frame = data.string("idname") == "NodeFrame";
    if data.string("idname") == "NodeReroute" || is_frame && !data.follow("storage").is_some_and(|s| s.int("flag") & 2 != 0) {
        return Ok(CANCELLED);
    }
    let axis = select::view_point(e, t, [start[0] + 1., start[1]])?;
    let margin = 4. * (axis[0] - x).max(1.) * if data.int("flag") & 8 != 0 { 3. } else { 1. };
    let [l, r, b, top] = select::rect(e, hovered)?;
    let (left, right, bottom, upper) = (x < l + margin, x > r - margin, is_frame && y < b + margin, is_frame && y > top - margin);
    if !(left || right || bottom || upper) { return Ok(CANCELLED); }
    if left && data.int("flag") & 8 != 0 && (y - (top + b) / 2.).abs() < 8. && x > l + 8. { return Ok(CANCELLED); }
    let snap = t.member_value("event").and_then(|v| v.get("ctrl")).and_then(Value::as_bool).unwrap_or(false);
    let grid = |n: f32| if snap { (n / 20.).round() * 20. } else { n };
    let nodes = nodes_selected(e, graph)?;
    let mut sizes = Vec::with_capacity(nodes.len());
    for node in nodes {
        let v = e.value(node)?;
        let kind = v.string("idname");
        let [mut x, mut y] = v.floats::<2>("location");
        let (mut width, mut height) = (v.float("width"), v.float("height"));
        if left || right {
            let min = if kind.ends_with("NodeGroup") { 60. } else { 100. };
            let max = if matches!(kind, "NodeFrame" | "NodeComment") { f32::MAX } else { 700. };
            let new = grid(width + if left { -dx } else { dx }).clamp(min, max);
            if left { x += width - new; }
            width = new;
        }
        if kind == "NodeFrame" && (upper || bottom) {
            let new = grid(height + if upper { dy } else { -dy }).max(30.);
            if upper { y += new - height; }
            height = new;
        }
        sizes.push((node, [x, y], [width, height]));
    }
    if sizes.is_empty() { return Ok(CANCELLED); }
    e.editor_resize_nodes(&sizes)?;
    Ok(FINISHED)
}

pub(super) fn copy_color(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let Some(node) = active(e, t, graph)? else { return Ok(CANCELLED); };
    let value = e.value(node)?;
    let custom = value.int("flag") & (1 << 15) != 0;
    let color = value.floats::<3>("color");
    e.transaction(|e| {
        for other in nodes_selected(e, graph)? {
            if other == node { continue; }
            e.set_bool(other, "use_custom_color", custom)?;
            if custom { e.set_json(other, "color", serde_json::json!(color))?; }
        }
        Ok(FINISHED)
    })
}

pub(super) fn comment(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let node = if operator_bool(kw, "use_active", false)? { active(e, t, graph)? } else {
        let Some(point) = event_point(t, false)? else { return Ok(PASS_THROUGH); };
        select::hit(e, graph, select::view_point(e, t, point)?)?
    };
    let Some(node) = node else { return Ok(PASS_THROUGH); };
    if e.value(node)?.string("idname") != "NodeComment" { return Ok(PASS_THROUGH); }
    Ok(if e.editor_comment_edit(node)? { FINISHED } else { CANCELLED })
}

pub(super) fn toggle_options<const PREVIEW: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let mask = if PREVIEW { 4 } else { 2 };
    let graphs = e.value(graph)?.string("idname");
    let mut nodes = Vec::new();
    for node in nodes_selected(e, graph)? {
        let v = e.value(node)?;
        let idname = v.string("idname");
        let eligible = if PREVIEW {
            let overlay = space(e, t).and_then(|s| e.value(s).ok()).map_or(66, |v| v.int("overlay.flag"));
            overlay & 66 == 66 && !matches!(idname, "NodeFrame" | "NodeReroute" | "NodeComment" | "NodeGroupInput" | "NodeGroupOutput")
        } else {
            NativeEngine::blender_editor_node(graphs, idname).is_some()
                && !matches!(idname, "NodeFrame" | "NodeReroute" | "NodeComment" | "NodeGroupInput" | "NodeGroupOutput")
        };
        if eligible { nodes.push((node, v.int("flag") & mask)); }
    }
    let set = nodes.iter().any(|&(_, flag)| flag == 0);
    for (_, flag) in &mut nodes { *flag = if set { mask } else { 0 }; }
    e.editor_set_node_flags(&nodes, mask)?;
    Ok(FINISHED)
}

pub(super) fn crypto<const ADD: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let Some(node) = active(e, t, graph)? else { return Ok(CANCELLED); };
    if e.value(node)?.string("idname") != "CompositorNodeCryptomatte" { return Ok(CANCELLED); }
    Ok(if e.editor_cryptomatte_layers(graph, node, ADD)? { FINISHED } else { CANCELLED })
}

pub(super) fn backdrop_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    compositor(e, t, mode) && node_region(e, t, mode) && space(e, t).is_some()
}

pub(super) fn backdrop<const OP: u8>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if OP == 2 && !t.invoked() && t.member_value("event").is_none() { return Ok(PASS_THROUGH); }
    let space = node_space(e, t)?;
    let info = e.value(space)?;
    let zoom = info.float("zoom");
    let [mut x, mut y] = [info.float("xof"), info.float("yof")];
    if OP == 1 {
        let factor = kw.get("factor").map_or(Ok(1.2), |v| v.as_f64().filter(|v| v.is_finite()).map(|v| v.clamp(0., 10.) as f32)
            .ok_or_else(|| ShimError::value("factor expects a finite number")))?;
        let region = e.value(window_region(e, t).ok_or_else(|| ShimError::missing("node editor region"))?)?;
        if operator_bool(kw, "use_mouse_pos", true)? && let Some([px, py]) = event_point(t, false)? {
            x += (px - x - region.int("winx") as f32 * 0.5) * (1. - factor);
            y += (py - y - region.int("winy") as f32 * 0.5) * (1. - factor);
        }
        e.editor_node_backdrop(space, [x, y], Some(zoom * factor))?;
    } else {
        let Some((width, height)) = viewer_size(e)? else { return Ok(CANCELLED); };
        let region = e.value(window_region(e, t).ok_or_else(|| ShimError::missing("node editor region"))?)?;
        if OP == 0 {
            let fit = ((region.int("sizex") as f32 - 32.) / width).min((region.int("sizey") as f32 - 32.) / height);
            e.editor_node_backdrop(space, [0.; 2], Some(fit))?;
        } else {
            let (Some([sx, sy]), Some([ex, ey])) = (event_point(t, false)?, event_point(t, true)?) else { return Ok(CANCELLED); };
            let xmax = (region.int("winx") as f32 / 2. + width * 0.5 * zoom - 32.).max(0.);
            let ymax = (region.int("winy") as f32 / 2. + height * 0.5 * zoom - 32.).max(0.);
            e.editor_node_backdrop(space, [(x + ex - sx).clamp(-xmax, xmax), (y + ey - sy).clamp(-ymax, ymax)], None)?;
        }
    }
    Ok(FINISHED)
}

pub(super) fn viewer_border<const CLEAR: bool>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = space(e, t).map(|s| e.ptr(s, "nodetree")).transpose()?.flatten().unwrap_or(tree(e, t)?);
    if !CLEAR && (viewer_size(e)?.is_none() || window_region(e, t).is_none()) { return Ok(CANCELLED); }
    let rect = if CLEAR { None } else { select::border(e, kw, t)? };
    e.editor_node_viewer_border(graph, rect)?;
    Ok(FINISHED)
}

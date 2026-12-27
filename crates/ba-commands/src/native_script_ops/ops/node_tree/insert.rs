use super::*;
use std::collections::{HashMap, HashSet, VecDeque};

fn main_socket(e: &NativeEngine, node: Handle, list: &str) -> Rna<Option<Handle>> {
    let view = e.value(node)?;
    let idname = view.string("idname");
    Ok(e.collection_items(node, list)?.into_iter().filter_map(|h| {
        let socket = e.value(h).ok()?;
        if socket.int("flag") & 10 != 0 || socket.string("idname") == "NodeSocketVirtual" { return None; }
        let priority = if list == "inputs" && NativeEngine::editor_declared_main_socket(idname, socket.string("identifier")) {
            0
        } else {
            match socket.int("type") {
                4 => 2, 1 => 3, 0 => 4, 6 => 5, 2 => 6, 15 => 7, -1 => 8, _ => 1,
            }
        };
        Some((h, priority))
    }).min_by_key(|&(_, priority)| priority).map(|(socket, _)| socket))
}

fn insert(e: &mut NativeEngine, graph: Handle, t: &Targets, is_new: bool) -> Rna<()> {
    let Some(space) = space(e, t) else { return Ok(()); };
    let members = nodes_selected(e, graph)?;
    let &[node] = members.as_slice() else { return Ok(()); };
    let (Some(new_in), Some(new_out)) = (main_socket(e, node, "inputs")?, main_socket(e, node, "outputs")?) else { return Ok(()); };
    let bounds = select::rect(e, node)?;
    let edges = e.links(graph)?;
    let mut neighbors = HashSet::new();
    let mut linked_inputs = HashSet::new();
    let mut linked_outputs = HashSet::new();
    for &link in &edges {
        let [from, out, to, input] = e.editor_link_endpoints(link)?;
        if to == node {
            if !is_new { return Ok(()); }
            neighbors.insert(out);
            linked_inputs.insert(input);
        }
        if from == node {
            if !is_new { return Ok(()); }
            neighbors.insert(input);
            linked_outputs.insert(out);
        }
    }
    let mut best = None;
    let mut distance = f32::INFINITY;
    let viewport = window_region(e, t).map(|r| e.value(r)).transpose()?.map(|v| {
        [v.float("v2d.cur.xmin"), v.float("v2d.cur.xmax"), v.float("v2d.cur.ymin"), v.float("v2d.cur.ymax")]
    }).filter(|[l, r, b, t]| l < r && b < t);
    for link in edges {
        let [prev, output, next, input] = e.editor_link_endpoints(link)?;
        let flag = e.value(link)?.int("flag");
        if prev == node || next == node || !links::available(e, output) || !links::available(e, input) { continue; }
        if !neighbors.is_empty() && !neighbors.contains(&output) && !neighbors.contains(&input) { continue; }
        let (Some(from), Some(to)) = (select::socket_location(e, prev, output)?, select::socket_location(e, next, input)?) else { continue; };
        if let Some([l, r, b, t]) = viewport {
            let distance = |[x, y]: [f32; 2]| (l - x).max(x - r).max(b - y).max(y - t).max(0.);
            if distance(from).min(distance(to)) > (r - l) * 0.05 { continue; }
        }
        let dist = if flag & 1 != 0 { -1. } else {
            let Some(dist) = links::distance_to_curve_in_node(from, to, bounds) else { continue; };
            dist
        };
        if dist < distance { distance = dist; best = Some((link, prev, output, next, input, flag)); }
    }
    let Some((link, prev, output, next, input, flag)) = best else { return e.editor_clear_insert_link_flags(graph); };
    let tree_type = e.value(graph)?.string("idname");
    let reroute = e.value(node)?.string("idname") == "NodeReroute";
    let code = |h| e.value(h).map_or(-1, |s| s.int("type"));
    let compatible = |from, to| reroute || NativeEngine::editor_link_search_compatible(tree_type, code(from), code(to));
    // Blender uses the main input for both sides of the highlight compatibility test.
    if flag & 32 != 0 || !compatible(output, new_in) || !compatible(new_in, input) {
        return e.editor_clear_insert_link_flags(graph);
    }
    let existing = |list, linked: &HashSet<_>| -> Rna<Option<Handle>> {
        if linked.is_empty() { return Ok(None); }
        Ok(e.collection_items(node, list)?.into_iter().find(|socket| linked.contains(socket)))
    };
    let new_in = existing("inputs", &linked_inputs)?.unwrap_or(new_in);
    let new_out = existing("outputs", &linked_outputs)?.unwrap_or(new_out);
    let upstream = compatible(output, new_in) && !linked_inputs.contains(&new_in);
    let downstream = compatible(new_out, input);
    e.transaction(|e| {
        if downstream { e.editor_rewire_link_output(graph, link, node, new_out)?; }
        else { e.remove_link(graph, link)?; }
        if upstream {
            let upstream = e.create_link(graph, prev, output, node, new_in)?;
            if flag & 16 != 0 { e.set_bool(upstream, "is_muted", true)?; }
        }
        e.editor_clear_insert_link_flags(graph)
    })?;
    if e.editor_node_auto_offset()? { e.editor_set_insert_offset(space, graph, [node, prev, next]); }
    Ok(())
}

pub(super) fn translate<const REMOVE: bool>(run: &mut Run<'_>, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let e = &mut *run.engine;
    let result = if REMOVE { editor::translate_remove(e, kw, t, reports)? } else { editor::translate(e, kw, t, reports)? };
    if result == FINISHED && event_point(t, true)?.is_some() && !t.member_value("event")
        .and_then(|v| v.get("ctrl")).and_then(Value::as_bool).unwrap_or(false)
    {
        insert(e, tree(e, t)?, t, REMOVE)?;
    }
    Ok(result)
}

pub(super) fn offset(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let e = &mut *run.engine;
    let graph = tree(e, t)?;
    let Some(space) = space(e, t) else { return Ok(CANCELLED); };
    let Some([node, prev, next]) = e.editor_take_insert_offset(space, graph) else {
        return Ok(if t.invoked() { CANCELLED } else { "PASS_THROUGH" });
    };
    if [node, prev, next].iter().any(|&h| e.value(h).is_err()) { return Ok(CANCELLED); }
    let [l, r, _, _] = select::rect(e, node)?;
    let gaps = [l - select::rect(e, prev)?[1], select::rect(e, next)?[0] - r];
    let right = e.value(space)?.int("insert_ofs_dir") == 0;
    let [back, front] = if right { gaps } else { [gaps[1], gaps[0]] };
    let margin = e.editor_node_margin()?;
    let shift_side = back + front < 2. * margin;
    let forward = (margin - back).max(0.);
    let reverse = if shift_side { 0. } else { (front - margin).min(0.) };
    if !shift_side && forward == 0. && reverse == 0. { return Ok(CANCELLED); }
    let sign = if right { 1. } else { -1. };
    let insert_delta = sign * if forward != 0. { forward } else { reverse };
    let mut deltas = Vec::new();
    if shift_side {
        let mut edges = HashMap::<Handle, Vec<Handle>>::new();
        for link in e.links(graph)? {
            let [from, out, to, input] = e.editor_link_endpoints(link)?;
            if e.value(link)?.int("flag") & 2 == 0 || !links::available(e, out) || !links::available(e, input) { continue; }
            let (from, to) = if right { (from, to) } else { (to, from) };
            edges.entry(from).or_default().push(to);
        }
        let mut seen = HashSet::new();
        let mut queue = VecDeque::from([if right { next } else { prev }]);
        let side_delta = sign * (margin - front + forward);
        while let Some(at) = queue.pop_front() {
            if !seen.insert(at) { continue; }
            if at != node { deltas.push((at, [side_delta, 0.])); }
            if let Some(outs) = edges.get(&at) { queue.extend(outs.iter().copied()); }
        }
    }
    if insert_delta != 0. { deltas.push((node, [insert_delta, 0.])); }
    e.editor_translate_local_nodes(&deltas)?;
    Ok(FINISHED)
}

use super::*;
use std::collections::{HashMap, HashSet, VecDeque};

pub(super) fn available(e: &NativeEngine, socket: Handle) -> bool {
    e.value(socket).is_ok_and(|v| v.int("flag") & 10 == 0 && v.string("idname") != "NodeSocketVirtual")
}

fn socket_type(e: &NativeEngine, socket: Handle) -> i64 { e.value(socket).map_or(-1, |v| v.int("type")) }

pub(super) fn compatible(e: &NativeEngine, out: Handle, input: Handle) -> bool {
    let (from, to) = (socket_type(e, out), socket_type(e, input));
    from == to || matches!(from, 0 | 1 | 2 | 4 | 6) && matches!(to, 0 | 1 | 2 | 4 | 6)
        || to == 3 && matches!(from, 0 | 1 | 2 | 4 | 6)
        || [out, input].into_iter().any(|s| {
            e.value(s).is_ok_and(|v| v.string("idname") == "NodeSocketVirtual")
        })
}

pub(super) fn add_link(e: &mut NativeEngine, graph: Handle, from: Handle, out: Handle, to: Handle, input: Handle, replace: bool) -> Rna<Handle> {
    if replace {
        let multi = e.value(input)?.int("flag") & 2048 != 0;
        for link in e.links(graph)? {
            let v = e.value(link)?;
            if v.ptr("tosock") == input.old() && (!multi || v.ptr("fromsock") == out.old()) {
                if v.ptr("fromsock") == out.old() { return Ok(link); }
                e.remove_link(graph, link)?;
            }
        }
    }
    e.create_link(graph, from, out, to, input)
}

pub(super) fn make(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let replace = operator_bool(kw, "replace", false)?;
    let mut nodes = nodes_selected(e, graph)?;
    nodes.sort_by(|&a, &b| e.value(a).unwrap().floats::<2>("location")[0].total_cmp(&e.value(b).unwrap().floats::<2>("location")[0]));
    let mut used: HashSet<_> = e.value(graph)?.list("links").map(|l| l.ptr("tosock")).collect();
    e.transaction(|e| {
        for pair in nodes.windows(2) {
            let (mut a, mut b) = (pair[0], pair[1]);
            if e.value(a)?.ptr("outputs.first") == 0 || e.value(b)?.ptr("inputs.first") == 0 { std::mem::swap(&mut a, &mut b); }
            let outputs = e.collection_items(a, "outputs")?;
            let mut inputs = e.collection_items(b, "inputs")?;
            let selected = inputs.iter().any(|&s| e.value(s).is_ok_and(|v| v.int("flag") & 1 != 0));
            inputs.retain(|&s| e.value(s).is_ok_and(|v| v.int("flag") & 10 == 0 && (!selected || v.int("flag") & 1 != 0)
                && (replace || v.int("flag") & 2048 != 0 || !used.contains(&s.old()))));
            if !selected { inputs.sort_by_key(|&s| std::cmp::Reverse(socket_type(e, s))); }
            for input in inputs {
                let value = e.value(input)?;
                let ty = value.int("type");
                let name = value.string("name");
                let output = outputs.iter().copied().filter(|&s| available(e, s))
                    .filter_map(|s| {
                        let v = e.value(s).ok()?;
                        (v.int("type") == ty || value.string("idname") == "NodeSocketVirtual"
                            || e.value(a).ok()?.string("idname") == "NodeReroute").then_some((s,
                                (v.int("flag") & 1 != 0, v.string("name") == name)))
                    }).fold(None, |current, next| if current.is_none_or(|(_, score)| next.1 > score) { Some(next) } else { current });
                if let Some((output, _)) = output {
                    add_link(e, graph, a, output, b, input, replace)?;
                    used.insert(input.old());
                    if !selected { break; }
                }
            }
        }
        let mut sockets = Vec::new();
        for node in e.nodes(graph)? {
            for socket in e.sockets(node)? {
                if e.value(socket)?.int("flag") & 1 != 0 { sockets.push((socket, 0)); }
            }
        }
        e.editor_set_node_flags(&sockets, 1)?;
        Ok(FINISHED)
    })
}

pub(super) fn drag(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let ((source,start),(target,end))=match (t.member("socket"),t.member("target_socket")) {
        (Some(start),Some(end))=>{
            let mut source=None;
            let mut target=None;
            for node in e.nodes(graph)? {
                let row=e.value(node)?;
                for socket in row.list("inputs").chain(row.list("outputs")).filter(|s|s.int("flag")&10==0) {
                    if socket.old()==start.old()&&start.owner()==graph.owner(){source=Some(node);}
                    if socket.old()==end.old()&&end.owner()==graph.owner(){target=Some(node);}
                }
                if source.is_some()&&target.is_some(){break;}
            }
            let (Some(source),Some(target))=(source,target) else{return Ok(CANCELLED);};
            ((source,start),(target,end))
        }
        (None,None)=>{
            if !t.invoked() && t.member_value("event").is_none() { return Ok(PASS_THROUGH); }
            let start=kw.get("drag_start").map(|v|finite_vec2(v,"drag_start")).transpose()?.or(event_point(t,false)?);
            let (Some(start),Some(end))=(start,event_point(t,true)?)else{return Ok(CANCELLED_PASS);};
            let Some(source)=select::socket_hit(e,graph,select::view_point(e,t,start)?)?else{return Ok(CANCELLED_PASS);};
            let Some(target)=select::socket_hit(e,graph,select::view_point(e,t,end)?)?else{return Ok(CANCELLED);};
            (source,target)
        }
        _=>return Ok(CANCELLED),
    };
    if start == end { return Ok(CANCELLED); }
    let socket = e.value(start)?;
    let start_out = socket.int("in_out") == 2;
    let end_out = e.value(end)?.int("in_out") == 2;
    let multi = socket.int("flag") & 2048 != 0;
    let limit = socket.int("limit");
    let mut attached = Vec::new();
    for link in e.links(graph)? {
        let [from, out, to, input] = e.editor_link_endpoints(link)?;
        if start_out && out == start && available(e, input)
            || !start_out && input == start && available(e, out)
        {
            attached.push((link, from, out, to, input));
        }
    }
    if !attached.is_empty() && start_out && (operator_bool(kw, "detach", false)? || limit > 0 && attached.len() as i64 >= limit) {
        if !end_out || attached.iter().any(|&(_, _, _, to, input)| target == to || !compatible(e, end, input)) {
            return Ok(CANCELLED);
        }
        let existing = e.links(graph)?.into_iter().filter_map(|l| {
            let v = e.value(l).ok()?;
            (v.ptr("fromsock") == end.old()).then_some(v.ptr("tosock"))
        }).collect::<HashSet<_>>();
        return e.transaction(|e| {
            for (link, _, _, _, input) in attached {
                if existing.contains(&input.old()) { e.remove_link(graph, link)?; }
                else { e.editor_rewire_link_output(graph, link, target, end)?; }
            }
            Ok(FINISHED)
        });
    }
    if !start_out && !attached.is_empty() {
        if end_out || multi { return Ok(CANCELLED); }
        let (link, from, out, _, _) = attached.pop().unwrap();
        if from == target || !compatible(e, out, end) { return Ok(CANCELLED); }
        let muted = e.value(link)?.int("flag") & 16 != 0;
        return e.transaction(|e| {
            e.remove_link(graph, link)?;
            let moved = add_link(e, graph, from, out, target, end, true)?;
            if muted { e.set_bool(moved, "is_muted", true)?; }
            Ok(FINISHED)
        });
    }
    if start_out == end_out || source == target { return Ok(CANCELLED); }
    let (from, out, to, input) = if start_out { (source, start, target, end) } else { (target, end, source, start) };
    if !compatible(e, out, input) { return Ok(CANCELLED); }
    e.transaction(|e| {
        add_link(e, graph, from, out, to, input, true)?;
        Ok(FINISHED)
    })
}

fn intersection([ax, ay]: [f32; 2], [bx, by]: [f32; 2], [cx, cy]: [f32; 2], [dx, dy]: [f32; 2]) -> Option<[f32; 2]> {
    let (rx, ry, sx, sy) = (bx - ax, by - ay, dx - cx, dy - cy);
    let cross = rx * sy - ry * sx;
    if cross == 0. { return None; }
    let t = ((cx - ax) * sy - (cy - ay) * sx) / cross;
    let u = ((cx - ax) * ry - (cy - ay) * rx) / cross;
    ((0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u)).then(|| [ax + t * rx, ay + t * ry])
}

fn curve_points(start: [f32; 2], end: [f32; 2], curving: f32) -> [[f32; 2]; 13] {
    let dx = (start[0] - end[0]).abs();
    let dy = (start[1] - end[1]).abs();
    let off = if dx == 0. { 0. } else { curving * 0.1 * dx * (dy / dx * (4.5 - 0.25 * curving)).min(1.) };
    let p = [start, [start[0] + off, start[1]], [end[0] - off, end[1]], end];
    std::array::from_fn(|i| {
        let t = i as f32 / 12.;
        let u = 1. - t;
        [0, 1].map(|j| u*u*u*p[0][j] + 3.*u*u*t*p[1][j] + 3.*u*t*t*p[2][j] + t*t*t*p[3][j])
    })
}

pub(super) fn distance_to_curve_in_node(start: [f32; 2], end: [f32; 2], [l, r, b, t]: [f32; 4]) -> Option<f32> {
    let inside = |[x, y]: [f32; 2]| (l..=r).contains(&x) && (b..=t).contains(&y);
    let border = [[l, b], [l, t], [r, t], [r, b], [l, b]];
    curve_points(start, end, 5.).windows(2).filter_map(|segment| {
        let (a, c) = (segment[0], segment[1]);
        if !inside(a) && !inside(c)
            && !border.windows(2).any(|edge| intersection(a, c, edge[0], edge[1]).is_some()) { return None; }
        let [dx, dy] = [c[0] - a[0], c[1] - a[1]];
        let length = dx * dx + dy * dy;
        let [x, y] = [l - a[0], t - a[1]];
        let f = if length > 0. { ((x * dx + y * dy) / length).clamp(0., 1.) } else { 0. };
        Some((x - f * dx).powi(2) + (y - f * dy).powi(2))
    }).min_by(f32::total_cmp)
}

pub(super) fn intersect_curve(start: [f32; 2], end: [f32; 2], path: &[[f32; 2]], curving: f32) -> Option<[f32; 2]> {
    let curve = curve_points(start, end, curving);
    for segment in path.windows(2) {
        for part in curve.windows(2) {
            if let Some(point) = intersection(segment[0], segment[1], part[0], part[1]) { return Some(point); }
        }
    }
    None
}

struct Edge { handle: Handle, from: Handle, out: Handle, to: Handle, input: Handle, muted: bool }

pub(super) fn gesture<const MODE: u8>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let mut path = select::path(kw)?;
    path.truncate(256);
    if path.is_empty() { return Ok(CANCELLED_PASS); }
    for point in &mut path { *point = select::view_point(e, t, *point)?; }
    let mut edges = Vec::new();
    let mut cuts = Vec::new();
    let mut outgoing = HashMap::<Handle, Vec<usize>>::new();
    let mut incoming = HashMap::<Handle, Vec<usize>>::new();
    let mut locations = HashMap::new();
    for handle in e.links(graph)? {
        let [from, out, to, input] = e.editor_link_endpoints(handle)?;
        let start = *match locations.entry(out) { std::collections::hash_map::Entry::Occupied(v) => v.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => v.insert(select::socket_location(e, from, out)?) };
        let end = *match locations.entry(input) { std::collections::hash_map::Entry::Occupied(v) => v.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => v.insert(select::socket_location(e, to, input)?) };
        if let (Some(start), Some(end)) = (start, end) && let Some(point) = intersect_curve(start, end, &path, 5.) {
            cuts.push((edges.len(), point));
        }
        if MODE == 1 {
            outgoing.entry(from).or_default().push(edges.len());
            incoming.entry(to).or_default().push(edges.len());
        }
        let muted = e.value(handle)?.int("flag") & 16 != 0;
        edges.push(Edge { handle, from, out, to, input, muted });
    }
    if MODE != 2 && cuts.is_empty() { return Ok(CANCELLED); }
    e.transaction(|e| {
        if MODE == 0 {
            for (index, _) in cuts { e.remove_link(graph, edges[index].handle)?; }
        } else if MODE == 1 {
            let reroute = |e: &NativeEngine, h| e.value(h).is_ok_and(|v| v.string("idname") == "NodeReroute");
            let mut pending = VecDeque::new();
            let mut seen = HashSet::new();
            for (index, _) in cuts {
                let mute = !edges[index].muted;
                pending.push_back(index);
                seen.clear();
                while let Some(i) = pending.pop_front() {
                    if !seen.insert(i) { continue; }
                    let edge = &mut edges[i];
                    edge.muted = mute;
                    let (from, to) = (edge.from, edge.to);
                    e.set_bool(edge.handle, "is_muted", mute)?;
                    if reroute(e, to) { pending.extend(outgoing.get(&to).into_iter().flatten()); }
                    if reroute(e, from) && (!mute || outgoing.get(&from).into_iter().flatten().all(|&j| edges[j].muted)) {
                        pending.extend(incoming.get(&from).into_iter().flatten());
                    }
                }
            }
        } else {
            deselect(e, graph)?;
            let single = cuts.len() == 1;
            let mut by_socket = Vec::<Vec<(usize, [f32; 2])>>::new();
            let mut indices = HashMap::new();
            for (index, point) in cuts {
                let pos = *indices.entry(edges[index].out).or_insert_with(|| { by_socket.push(Vec::new()); by_socket.len() - 1 });
                by_socket[pos].push((index, point));
            }
            for cuts in by_socket {
                let n = cuts.len() as f32;
                let center = cuts.iter().fold([0., 0.], |[x, y], &(_, [a, b])| [x+a/n, y+b/n]);
                let first = &edges[cuts[0].0];
                let node = make_node(e, graph, "NodeReroute", center)?;
                let input = e.collection_items(node, "inputs")?[0];
                let out = e.collection_items(node, "outputs")?[0];
                let new = e.create_link(graph, first.from, first.out, node, input)?;
                if cuts.iter().all(|&(i, _)| edges[i].muted) { e.set_bool(new, "is_muted", true)?; }
                for (i, _) in cuts { e.editor_rewire_link_output(graph, edges[i].handle, node, out)?; }
                if single { e.node_tree_active_set(graph, Some(node))?; }
            }
        }
        Ok(FINISHED)
    })
}

pub(super) fn connected_viewer(e: &NativeEngine, graph: Handle, source: Handle) -> Rna<Option<Handle>> {
    for link in e.links(graph)? {
        let [from, _, to, _] = e.editor_link_endpoints(link)?;
        if from == source && super::viewer::is_viewer(e, to) { return Ok(Some(to)); }
    }
    Ok(None)
}

pub(super) fn link_viewer(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let Some(source) = active(e, t, graph)? else { return Ok(CANCELLED); };
    let outputs = e.collection_items(source, "outputs")?.into_iter().filter(|&s| available(e, s)).collect::<Vec<_>>();
    let preferred = outputs.iter().copied().find(|&socket| e.value(socket).is_ok_and(|v| v.int("flag") & 1 != 0));
    let Some(first) = preferred.or_else(|| outputs.first().copied()) else { return Ok(CANCELLED); };
    let geo = e.value(graph)?.string("idname") == "GeometryNodeTree";
    let ty = if geo { "GeometryNodeViewer" } else { "CompositorNodeViewer" };
    let viewers = e.nodes(graph)?.into_iter().filter(|&n| super::viewer::is_viewer(e, n)).collect::<Vec<_>>();
    let ordinary = |e: &NativeEngine, h| e.value(h).is_ok_and(|v| v.int("custom1") == 0);
    let mut use_viewer = viewers.iter().copied().filter(|&n| ordinary(e, n))
        .max_by_key(|&n| e.value(n).is_ok_and(|v| v.int("flag") & 64 != 0));
    let mut out = first;
    for link in e.links(graph)? {
        let [from, socket, to, _] = e.editor_link_endpoints(link)?;
        if from != source || !viewers.contains(&to) || use_viewer.is_some_and(|n| n != to) { continue; }
        if preferred == Some(socket) || preferred.is_none() && e.value(to)?.int("flag") & 64 == 0 {
            out = socket;
            use_viewer = Some(to);
            break;
        }
        if preferred.is_none() && let Some(i) = outputs.iter().position(|&s| s == socket) {
            out = outputs[(i + 1) % outputs.len()];
        }
    }
    e.transaction(|e| {
        let [_, right, _, top] = select::rect(e, source)?;
        let viewer = match use_viewer {
            Some(node) => node,
            None => {
                let node = make_node(e, graph, ty, [right + 100., top])?;
                e.set_bool(node, "select", false)?;
                node
            }
        };
        let mut input = e.collection_items(viewer, "inputs")?.into_iter()
            .find(|&s| available(e, s) && (!geo || socket_type(e, s) == socket_type(e, out)));
        if geo && input.is_none() {
            let ty = e.get_json(out, "type")?;
            let name = e.value(out)?.string("name").to_owned();
            let item = e.geometry_node_new_item(viewer, "viewer_items", ty.as_str().unwrap_or("FLOAT"), &name)?;
            let id = item.get("identifier").and_then(Value::as_i64).ok_or_else(|| ShimError::missing("viewer item identifier"))?;
            let identifier = format!("Item_{id}");
            input = e.collection_items(viewer, "inputs")?.into_iter().find(|&s| e.value(s).is_ok_and(|v| v.string("identifier") == identifier));
        }
        let Some(input) = input else { return Ok(CANCELLED); };
        if !compatible(e, out, input) { return Ok(CANCELLED); }
        let link = add_link(e, graph, source, out, viewer, input, true)?;
        e.set_bool(link, "is_muted", false)?;
        e.editor_set_node_flags(&[(viewer, 64)], 64 | (1 << 9))?;
        super::viewer::activate(e, t, graph, viewer, false)?;
        Ok(FINISHED)
    })
}

pub(super) fn select_viewer(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let mut props = kw.get("NODE_OT_select").and_then(Value::as_object).cloned().unwrap_or_default();
    if let Some(point) = event_point(t, false)? { props.entry("location").or_insert(serde_json::json!(point)); }
    props.entry("socket_select").or_insert(Value::Bool(true));
    props.entry("clear_viewer").or_insert(Value::Bool(true));
    if select::pick(e, &props, t, reports)? == CANCELLED_PASS { return Ok(CANCELLED_PASS); }
    link_viewer(e, &Map::new(), t, reports)
}

use super::*;
use super::super::animation_editor::{pixel, view_axis};
use std::collections::{HashMap, HashSet};

pub(super) fn rect(e: &NativeEngine, node: Handle) -> Rna<[f32; 4]> {
    let v = e.value(node)?;
    let [x, y] = v.floats::<2>("location");
    let ty = v.string("idname");
    if ty == "NodeReroute" { return Ok([x - 8., x + 8., y - 8., y + 8.]); }
    let w = v.float("width");
    let h = v.float("height");
    let h = if h > 0. { h } else if v.int("flag") & 8 != 0 { 20. } else {
        24. + 20. * ["inputs", "outputs"].into_iter().flat_map(|list| v.list(list))
            .filter(|s| s.int("flag") & 10 == 0).count() as f32
    };
    Ok([x, x + w, y - h, y])
}

fn contains([l, r, b, t]: [f32; 4], [x, y]: [f32; 2]) -> bool {
    (l..=r).contains(&x) && (b..=t).contains(&y)
}

fn overlaps([l, r, b, t]: [f32; 4], [xl, xr, yb, yt]: [f32; 4]) -> bool {
    l <= xr && r >= xl && b <= yt && t >= yb
}

fn inset([l, r, b, t]: [f32; 4], margin: f32) -> [f32; 4] {
    [l + margin, r - margin, b + margin, t - margin]
}

fn box_hit(bounds: [f32; 4], gesture: [f32; 4], frame_margin: Option<f32>) -> bool {
    overlaps(bounds, gesture) && frame_margin.is_none_or(|margin| {
        let inside = inset(bounds, margin);
        !(contains(inside, [gesture[0], gesture[2]]) && contains(inside, [gesture[1], gesture[3]]))
    })
}

fn circle_hit([l, r, b, t]: [f32; 4], [x, y]: [f32; 2], radius: f32) -> bool {
    let distance = |p,lo,hi| if p < lo { lo-p } else if p > hi { p-hi } else { 0.0_f32 };
    let (dx,dy) = (distance(x,l,r),distance(y,b,t));
    dx*dx + dy*dy <= radius*radius
}

fn window_aspect(region: ba_blend::Value<'_>, span: f32) -> f32 {
    span / (region.int("winrct.xmax") - region.int("winrct.xmin")).max(1) as f32
}

fn tweak_over_node(e: &NativeEngine, graph: Handle, t: &Targets, kw: &Map<String, Value>) -> Rna<bool> {
    if !operator_bool(kw, "tweak", false)? || !t.invoked() { return Ok(false); }
    let Some(mouse) = event_point(t, false)? else { return Ok(false); };
    let point = view_point(e, t, mouse)?;
    Ok(hit(e, graph, point)?.is_some() || socket_hit(e, graph, point)?.is_some())
}

fn apply_gesture(
    e: &mut NativeEngine, graph: Handle, mode: &str,
    test: impl Fn(bool, [f32; 4]) -> bool,
) -> Rna<&'static str> {
    let mut changes = Vec::new();
    for node in e.nodes(graph)? {
        let v = e.value(node)?;
        let old = v.int("flag") & 1 != 0;
        let hit = test(v.string("idname") == "NodeFrame", rect(e, node)?);
        let selected = match mode { "ADD" => old || hit, "SUB" => old && !hit, _ => hit };
        let clear_sockets = mode == "SET" || mode == "SUB" && hit;
        if old != selected || clear_sockets && ["inputs", "outputs"].into_iter()
            .flat_map(|list| v.list(list)).any(|socket| socket.int("flag") & 1 != 0)
        {
            changes.push((node, selected, clear_sockets));
        }
    }
    if !changes.is_empty() { e.editor_set_node_selection(&changes)?; }
    Ok(FINISHED)
}

pub(in super::super) fn region_select<const CIRCLE: bool>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let mode = choice(kw, "mode", "SET", &["SET", "ADD", "SUB"])?;
    operator_bool(kw, "wait_for_input", true)?;
    let graph = tree(e, t)?;
    if !CIRCLE && tweak_over_node(e, graph, t, kw)? { return Ok(CANCELLED_PASS); }
    let window = e.value(region(e, t)?)?;
    let x = view_axis(window, true)?;
    let y = view_axis(window, false)?;
    let aspect = window_aspect(window, x.span);
    let margin = 16. * aspect.max(1.);
    if CIRCLE {
        let center = [x.view(pixel(kw, "x", 0)? as f32), y.view(pixel(kw, "y", 0)? as f32)];
        let radius = pixel(kw, "radius", 25)?.max(1) as f32 * aspect;
        apply_gesture(e, graph, mode, |frame, bounds| {
            circle_hit(bounds, center, radius)
                && (!frame || !circle_hit(inset(bounds, margin + 2. * radius), center, radius))
        })
    } else {
        let x0 = x.view(pixel(kw, "xmin", 0)? as f32);
        let x1 = x.view(pixel(kw, "xmax", 0)? as f32);
        let y0 = y.view(pixel(kw, "ymin", 0)? as f32);
        let y1 = y.view(pixel(kw, "ymax", 0)? as f32);
        let border = [x0.min(x1), x0.max(x1), y0.min(y1), y0.max(y1)];
        apply_gesture(e, graph, mode, |frame, bounds| box_hit(bounds, border, frame.then_some(margin)))
    }
}

pub(super) fn hit(e: &NativeEngine, tree: Handle, point: [f32; 2]) -> Rna<Option<Handle>> {
    let mut result = None;
    for node in e.nodes(tree)?.into_iter().rev() {
        let bounds = rect(e, node)?;
        if !contains(bounds, point) { continue; }
        let record = e.value(node)?;
        if record.string("idname") == "NodeFrame" {
            let [l, r, b, t] = bounds;
            if contains([l + 5., r - 5., b + 5., t - 20.], point) { continue; }
        }
        let order = (record.string("idname") != "NodeFrame", record.int("flag") & 1 != 0);
        if result.is_none_or(|(best, _)| order > best) { result = Some((order, node)); }
    }
    Ok(result.map(|(_, node)| node))
}

fn region(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    window_region(e, t).ok_or_else(|| ShimError::missing("node editor window region"))
}

pub(super) fn view_point(e: &NativeEngine, t: &Targets, point: [f32; 2]) -> Rna<[f32; 2]> {
    let r = e.value(region(e, t)?)?;
    Ok([view_axis(r, true)?.view(point[0]), view_axis(r, false)?.view(point[1])])
}

pub(super) fn pick(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let point = view_point(e, t, kw.get("location").map_or(Ok([0.; 2]), |v| finite_vec2(v, "location"))?)?;
    let extend = operator_bool(kw, "extend", false)?;
    let subtract = operator_bool(kw, "deselect", false)?;
    let toggle = operator_bool(kw, "toggle", false)?;
    let socket_select = operator_bool(kw, "socket_select", false)? || toggle;
    let passthrough = operator_bool(kw, "select_passthrough", false)?;
    let clear = operator_bool(kw, "deselect_all", false)?;
    let node = hit(e, graph, point)?;
    if socket_select && let Some((owner, socket)) = socket_hit(e, graph, point)? {
        return e.transaction(|e| {
            let old = e.value(socket)?.int("flag") & 1 != 0;
            let output = e.value(socket)?.int("in_out") == 2;
            if output && !old {
                for node in e.nodes(graph)? {
                    if node != owner && toggle { continue; }
                    for s in e.collection_items(node, "outputs")? {
                        if s != socket && e.value(s)?.int("flag") & 1 != 0 { e.set_bool(s, "select", false)?; }
                    }
                }
            }
            let selected = if output && !toggle { true } else { !old };
            e.set_bool(socket, "select", selected)?;
            let any_selected = e.sockets(owner)?.into_iter().any(|s| e.value(s).is_ok_and(|v| v.int("flag") & 1 != 0));
            e.set_bool(owner, "select", any_selected)?;
            e.node_tree_active_set(graph, Some(owner))?;
            Ok(FINISHED_PASS)
        });
    }
    let is_set = !extend && !subtract && !toggle;
    let was_selected = node.is_some_and(|n| e.value(n).is_ok_and(|v| v.int("flag") & 1 != 0));
    let node = if is_set && passthrough && was_selected { return Ok(CANCELLED_PASS); } else { node };
    let clear_viewer = operator_bool(kw, "clear_viewer", false)?;
    e.transaction(|e| {
        let mut changed = false;
        if is_set && (node.is_some() || clear) {
            changed = !nodes_selected(e, graph)?.is_empty();
            deselect(e, graph)?;
        }
        if let Some(node) = node {
            let select = !subtract && !(toggle && was_selected && e.value(node)?.int("flag") & 16 != 0);
            e.set_bool(node, "select", select)?;
            if !was_selected || !passthrough { e.node_tree_active_set(graph, Some(node))?; }
            changed = true;
        } else if clear_viewer {
            e.editor_propagate_geometry_viewer(None, t.member("workspace"), None, None)?;
        }
        Ok(if changed { FINISHED_PASS } else { CANCELLED_PASS })
    })
}

pub(super) fn socket_hit(e: &NativeEngine, graph: Handle, point: [f32; 2]) -> Rna<Option<(Handle, Handle)>> {
    let nodes = e.nodes(graph)?;
    let mut candidate = None;
    for list in ["inputs", "outputs"] {
        for &node in nodes.iter().rev() {
            for socket in e.collection_items(node, list)? {
                let Some([x, y]) = socket_location(e, node, socket)? else { continue; };
                let d = (point[0] - x).powi(2) + (point[1] - y).powi(2);
                if d <= 9. * 9. && candidate.is_none_or(|(best, _, _)| d < best) {
                    candidate = Some((d, node, socket));
                }
            }
        }
        if let Some((_, node, socket)) = candidate { return Ok(Some((node, socket))); }
    }
    Ok(None)
}

pub(super) fn socket_location(e: &NativeEngine, node: Handle, socket: Handle) -> Rna<Option<[f32; 2]>> {
    let s = e.value(socket)?;
    if s.int("flag") & 10 != 0 { return Ok(None); }
    let n = e.value(node)?;
    let [l, r, b, t] = rect(e, node)?;
    if n.string("idname") == "NodeReroute" { return Ok(Some(n.floats::<2>("location"))); }
    let input = s.int("in_out") == 1;
    let list = if input { "inputs" } else { "outputs" };
    let mut row = 0usize;
    let mut numbers = (0, 0);
    for other in n.list(list).filter(|s| s.int("flag") & 10 == 0) {
        if other.old() == socket.old() { row = numbers.1; }
        numbers.1 += 1;
    }
    if input { numbers.0 = n.list("outputs").filter(|s| s.int("flag") & 10 == 0).count(); }
    Ok(Some([if input { l } else { r }, if n.int("flag") & 8 != 0 {
        ((t + b) / 2.) + ((numbers.1 as f32 - 1.) / 2. - row as f32) * 5.
    } else { t - 30. - 20. * (row + numbers.0) as f32 }]))
}

pub(super) fn grouped(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let Some(active) = active(e, t, graph)? else { return Ok(CANCELLED); };
    let extend = operator_bool(kw, "extend", false)?;
    let mode = choice(kw, "type", "TYPE", &["TYPE", "COLOR", "PREFIX", "SUFFIX"])?;
    let a = e.value(active)?;
    let equal = |n: ba_blend::Value<'_>| match mode {
        "COLOR" => n.floats::<3>("color").into_iter().zip(a.floats::<3>("color")).all(|(l, r)| (l - r).abs() < 0.005),
        "PREFIX" => n.string("name").split(['.', '-', '_']).next() == a.string("name").split(['.', '-', '_']).next(),
        "SUFFIX" => n.string("name").rsplit(['.', '-', '_']).next() == a.string("name").rsplit(['.', '-', '_']).next(),
        _ => n.int("type") == a.int("type"),
    };
    let mut changes = Vec::new();
    let mut found = false;
    for node in e.nodes(graph)? {
        let v = e.value(node)?;
        let already = v.int("flag") & 1 != 0;
        let select = node == active || extend && already || equal(v);
        found |= node != active && select && (!extend || !already);
        if select != already { changes.push((node, i64::from(select))); }
    }
    e.editor_set_node_flags(&changes, 1)?;
    Ok(if found { FINISHED } else { CANCELLED })
}

pub(super) fn linked<const FROM: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let selected = nodes_selected(e, graph)?.into_iter().map(Handle::old).collect::<HashSet<_>>();
    let mut additional = Vec::new();
    let mut seen = HashSet::new();
    for link in e.links(graph)? {
        let v = e.value(link)?;
        let (source, target) = if FROM { ("tonode", "fromnode") } else { ("fromnode", "tonode") };
        if !selected.contains(&v.ptr(source)) || selected.contains(&v.ptr(target)) { continue; }
        if ["fromsock", "tosock"].into_iter().all(|key| v.follow(key).is_some_and(|s| s.int("flag") & 8 == 0))
        {
            let [from, _, to, _] = e.editor_link_endpoints(link)?;
            let node = if FROM { from } else { to };
            if seen.insert(node) { additional.push((node, 1)); }
        }
    }
    e.editor_set_node_flags(&additional, 1)?;
    Ok(FINISHED)
}

pub(super) fn path(kw: &Map<String, Value>) -> Rna<Vec<[f32; 2]>> {
    kw.get("path").map_or(Ok(Vec::new()), |value| {
        value.as_array().ok_or_else(|| ShimError::value("path expects an array of mouse positions"))?.iter()
            .map(|item| finite_vec2(item.get("loc").ok_or_else(|| ShimError::value("mouse path item requires loc"))?, "loc"))
            .collect()
    })
}

fn inside_polygon(points: &[[i32;2]], [x,y]: [i32;2]) -> bool {
    let [x,y] = [x,y].map(i128::from);
    points.iter().copied().zip(points.iter().rev().take(1).chain(points).copied()).fold(false,|inside,(a,b)| {
        let [ax,ay] = a.map(i128::from);
        let [bx,by] = b.map(i128::from);
        if (ay > y) != (by > y) && x < (bx-ax)*(y-ay)/(by-ay)+ax { !inside } else { inside }
    })
}

pub(super) fn lasso(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let mode = choice(kw, "mode", "SET", &["SET", "ADD", "SUB"])?;
    if tweak_over_node(e, graph, t, kw)? { return Ok(CANCELLED_PASS); }
    let points = path(kw)?;
    if points.is_empty() { return Ok("PASS_THROUGH"); }
    let points = points.into_iter().map(|p| p.map(|v| v as i32)).collect::<Vec<_>>();
    let window = e.value(region(e, t)?)?;
    let x = view_axis(window, true)?;
    let y = view_axis(window, false)?;
    let visible = [x.start, x.start + x.span, y.start, y.start + y.span];
    let margin = 16. * window_aspect(window, x.span).max(1.);
    let poly = points.iter().fold([i32::MAX,i32::MIN,i32::MAX,i32::MIN], |[l,r,b,t],&[x,y]| {
        [l.min(x),r.max(x),b.min(y),t.max(y)]
    });
    let bounds_view = [x.view(poly[0] as f32),x.view(poly[1] as f32),y.view(poly[2] as f32),y.view(poly[3] as f32)];
    apply_gesture(e,graph,mode,|frame,bounds @ [l,r,b,t]| {
        if frame { return box_hit(bounds,bounds_view,Some(margin)); }
        let center = [(l+r)*0.5,(b+t)*0.5];
        if !contains(visible,center) { return false; }
        let point = [x.pixel(center[0]) as i32,y.pixel(center[1]) as i32];
        (poly[0]..=poly[1]).contains(&point[0]) && (poly[2]..=poly[3]).contains(&point[1])
            && inside_polygon(&points,point)
    })
}

pub(super) fn frame<const SELECTED: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    if !SELECTED && let Some(space) = space(e, t) { e.editor_node_backdrop(space, [0.; 2], None)?; }
    let region = region(e, t)?;
    let nodes = if SELECTED { nodes_selected(e, graph)? } else { e.nodes(graph)? };
    if nodes.is_empty() { return Ok(CANCELLED); }
    let mut bounds = rect(e, nodes[0])?;
    for &node in &nodes[1..] {
        let [l, r, b, t] = rect(e, node)?;
        bounds = [bounds[0].min(l), bounds[1].max(r), bounds[2].min(b), bounds[3].max(t)];
    }
    let v = e.value(region)?;
    let aspect = (v.float("v2d.cur.xmax") - v.float("v2d.cur.xmin")) / (v.float("v2d.cur.ymax") - v.float("v2d.cur.ymin"));
    let [mut l, mut r, mut b, mut t] = bounds;
    let (width, height) = (r - l, t - b);
    if aspect.is_finite() && aspect > 0. {
        if width > height * aspect { let pad = width / aspect * 0.25; b -= pad; t += pad; }
        else { let pad = height * aspect * 0.25; l -= pad; r += pad; }
    }
    let px = (r - l) * 0.05;
    let py = (t - b) * 0.05;
    e.editor_node_view_rect(region, [l - px, r + px, b - py, t + py])?;
    Ok(FINISHED)
}

pub(super) fn same_type(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let Some(current) = active(e, t, graph)? else { return Ok(CANCELLED); };
    let nodes = e.nodes(graph)?;
    let indices: HashMap<_, _> = nodes.iter().enumerate().map(|(i, h)| (h.old(), i)).collect();
    let mut predecessors = vec![Vec::new(); nodes.len()];
    let mut outgoing = vec![false; nodes.len()];
    for link in e.links(graph)? {
        let v = e.value(link)?;
        if let (Some(&from), Some(&to)) = (indices.get(&v.ptr("fromnode")), indices.get(&v.ptr("tonode"))) {
            predecessors[to].push(from);
            outgoing[from] = true;
        }
    }
    let mut visited = vec![false; nodes.len()];
    let mut order = Vec::new();
    let mut stack = Vec::new();
    for start in (0..nodes.len()).filter(|&i| !outgoing[i]).chain(0..nodes.len()) {
        stack.push((start, false));
        while let Some((i, expanded)) = stack.pop() {
            if expanded { order.push(nodes[i]); }
            else if !std::mem::replace(&mut visited[i], true) {
                stack.push((i, true));
                stack.extend(predecessors[i].iter().rev().map(|&j| (j, false)));
            }
        }
    }
    if operator_bool(kw, "prev", false)? { order.reverse(); }
    let ty = e.value(current)?.int("type");
    let Some(next) = order.into_iter().skip_while(|&n| n != current).skip(1)
        .find(|&n| e.value(n).is_ok_and(|v| v.int("type") == ty)) else { return Ok(CANCELLED); };
    e.transaction(|e| {
        deselect(e, graph)?;
        e.set_bool(next, "select", true)?;
        e.node_tree_active_set(graph, Some(next))?;
        if let Ok(region) = region(e, t) {
            let v = e.value(region)?;
            let outside = ["xmin", "xmax", "ymin", "ymax"].into_iter().zip(rect(e, next)?).enumerate()
                .any(|(i, (k, value))| if i % 2 == 0 { value < v.float(&format!("v2d.cur.{k}")) } else { value > v.float(&format!("v2d.cur.{k}")) });
            if outside { frame::<true>(e, kw, t, reports)?; }
        }
        Ok(FINISHED)
    })
}

pub(super) fn border(e: &NativeEngine, kw: &Map<String, Value>, t: &Targets) -> Rna<Option<[f32; 4]>> {
    let Some((width, height)) = super::viewer_size(e)? else { return Ok(None); };
    let space = e.value(space(e, t).ok_or_else(|| ShimError::missing("node editor space"))?)?;
    let r = e.value(region(e, t)?)?;
    let center = [0.5 * r.int("winx") as f32 + space.float("xof"), 0.5 * r.int("winy") as f32 + space.float("yof")];
    let dimensions = [width * space.float("zoom"), height * space.float("zoom")];
    let mut rect = [0.; 4];
    for (i, k) in ["xmin", "xmax", "ymin", "ymax"].into_iter().enumerate() {
        let axis = i / 2;
        if dimensions[axis] <= 0. { return Ok(None); }
        let value = (pixel(kw, k, 0)? as f32 - center[axis]) / dimensions[axis] + 0.5;
        rect[i] = if i % 2 == 0 { value.max(0.) } else { value.min(1.) };
    }
    Ok((rect[0] < rect[1] && rect[2] < rect[3]).then_some(rect))
}

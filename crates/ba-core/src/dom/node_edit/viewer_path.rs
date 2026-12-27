use super::*;
use ba_blend::Value;
use std::collections::VecDeque;

#[derive(Clone, Copy)]
enum Element<'a> {
    Object(u64, &'a str),
    Modifier(i64, &'a str),
    Group(i64, &'a str),
    Viewer(i64, &'a str),
    Simulation(i64),
    Repeat(i64, i64),
    Foreach(i64, i64),
    Closure { evaluate: i64, output: i64, tree: u64 },
}

fn input_kind(id: &str) -> bool {
    matches!(id, "GeometryNodeSimulationInput" | "GeometryNodeRepeatInput" | "GeometryNodeForeachGeometryElementInput" | "NodeClosureInput")
}

fn output_kind(id: &str) -> bool {
    matches!(id, "GeometryNodeSimulationOutput" | "GeometryNodeRepeatOutput" | "GeometryNodeForeachGeometryElementOutput" | "NodeClosureOutput")
}

fn zone_stack<'a>(tree: Value<'a>, target: Value<'a>) -> Option<Vec<Value<'a>>> {
    let zones=zone_layout(tree)?;
    if zones.pairs.is_empty() {return Some(Vec::new());}
    let &at=zones.index.get(&target.old())?;
    let mut stack=(0..zones.pairs.len()).filter(|&z|zones.has(at,z)||zones.exits[at]==Some(z)).collect::<Vec<_>>();
    stack.sort_unstable_by_key(|&zone|{
        let row=zones.pairs[zone].1*zones.words;
        zones.inside[row..row+zones.words].iter().map(|bits|bits.count_ones()).sum::<u32>()
    });
    if stack.windows(2).any(|pair|!zones.has(zones.pairs[pair[1]].1,pair[0])) {return None;}
    Some(stack.into_iter().map(|zone|zones.nodes[zones.pairs[zone].1]).collect())
}

#[derive(Default)]
struct ZoneLayout<'a> {
    nodes:Vec<Value<'a>>,
    index:HashMap<u64,usize>,
    pairs:Vec<(usize,usize)>,
    exits:Vec<Option<usize>>,
    words:usize,
    inside:Vec<u64>,
}
impl ZoneLayout<'_> {
    fn has(&self,node:usize,zone:usize)->bool {
        self.inside[node*self.words+zone/64]&(1<<(zone%64))!=0
    }
}

fn zone_layout(tree:Value<'_>)->Option<ZoneLayout<'_>> {
    let nodes = tree.list("nodes").collect::<Vec<_>>();
    if !nodes.iter().any(|node|output_kind(node.string("idname"))) {return Some(ZoneLayout::default());}
    let index = nodes.iter().enumerate().map(|(i, node)| (node.old(), i)).collect::<HashMap<_, _>>();
    let outputs = nodes.iter().enumerate().filter(|(_, node)| output_kind(node.string("idname")))
        .map(|(i, node)| (node.int("identifier"), i)).collect::<HashMap<_, _>>();
    let pairs = nodes.iter().enumerate().filter(|(_, node)| input_kind(node.string("idname"))).filter_map(|(from, node)| {
        let output = node.follow("storage")?.int("output_node_id");
        outputs.get(&output).copied().map(|to| (from, to))
    }).collect::<Vec<_>>();
    if pairs.len()!=outputs.len() {return Some(ZoneLayout::default());}
    let mut entries = vec![None; nodes.len()];
    let mut exits = vec![None; nodes.len()];
    let mut outgoing = vec![Vec::new(); nodes.len()];
    let mut incoming = vec![Vec::new(); nodes.len()];
    let mut degrees = vec![0usize; nodes.len()];
    for (zone, &(from, to)) in pairs.iter().enumerate() {
        entries[from] = Some(zone);
        exits[to] = Some(zone);
        degrees[to] += 1;
        outgoing[from].push(to);
        incoming[to].push(from);
    }
    for link in tree.list("links") {
        if link.int("flag") & 16 != 0 || ["fromsock", "tosock"].iter().any(|field| link.follow(field).is_none_or(|s| s.int("flag") & 8 != 0)) { continue; }
        let (&from, &to) = (index.get(&link.ptr("fromnode"))?, index.get(&link.ptr("tonode"))?);
        degrees[to] += 1;
        outgoing[from].push(to);
        incoming[to].push(from);
    }
    let words = pairs.len().div_ceil(64);
    let mut inside = vec![0u64; nodes.len() * words];
    let mut after = inside.clone();
    let mut queue = degrees.iter().enumerate().filter_map(|(i, &degree)| (degree == 0).then_some(i)).collect::<VecDeque<_>>();
    let mut visited = 0;
    while let Some(node) = queue.pop_front() {
        visited += 1;
        for &from in &incoming[node] {
            for w in 0..words {
                let a = node * words + w;
                let b = from * words + w;
                let (in_bits, out_bits) = (inside[b], after[b]);
                inside[a] |= in_bits;
                after[a] |= out_bits;
            }
        }
        if let Some(zone) = entries[node] { inside[node * words + zone / 64] |= 1 << (zone % 64); }
        if let Some(zone) = exits[node] {
            inside[node * words + zone / 64] &= !(1 << (zone % 64));
            after[node * words + zone / 64] |= 1 << (zone % 64);
        }
        if (0..words).any(|w| inside[node * words + w] & after[node * words + w] != 0) { return None; }
        for &next in &outgoing[node] {
            degrees[next] -= 1;
            if degrees[next] == 0 { queue.push_back(next); }
        }
    }
    if visited != nodes.len() { return None; }
    Some(ZoneLayout {nodes,index,pairs,exits,words,inside})
}

impl NativeEngine {
    pub fn editor_node_zones(&self,tree:Handle)->Result<serde_json::Value> {
        let tree=self.value(tree)?;
        if tree.ty()!="bNodeTree" {return Err(ShimError::rna_type("expected a NodeTree"));}
        let Some(layout)=zone_layout(tree).filter(|z|!z.pairs.is_empty())else{return Ok(serde_json::json!([]));};
        let membership=|node:usize| {
            let start=node*layout.words;
            layout.inside[start..start+layout.words].iter().enumerate().flat_map(|(word,&bits)|{
                let mut bits=bits;
                std::iter::from_fn(move||{
                    if bits==0{return None;}
                    let zone=word*64+bits.trailing_zeros() as usize;
                    bits&=bits-1;
                    Some(zone)
                })
            })
        };
        let depth=layout.pairs.iter().map(|&(_,output)|membership(output).count()).collect::<Vec<_>>();
        let deepest=|node|membership(node).max_by_key(|&i|depth[i]);
        let parents=layout.pairs.iter().map(|&(_,output)|deepest(output)).collect::<Vec<_>>();
        let mut children=vec![Vec::new();layout.pairs.len()];
        let mut members=vec![Vec::new();layout.pairs.len()];
        for (zone,parent) in parents.into_iter().enumerate() {
            if let Some(parent)=parent {
                // Complete nesting strictly reduces the number of enclosing zones.
                if depth[parent]>=depth[zone] {return Ok(serde_json::json!([]));}
                children[parent].push(zone);
            }
        }
        for i in 0..layout.nodes.len() {
            if layout.exits[i].is_none()&&let Some(zone)=deepest(i)&&layout.pairs[zone].0!=i {
                members[zone].push(i);
            }
        }
        Ok(serde_json::json!(layout.pairs.iter().zip(members).zip(children).map(|((&(input,output),members),children)|
            serde_json::json!([input,output,members,children])).collect::<Vec<_>>()))
    }
}

type GroupCall<'a> = (Value<'a>, Value<'a>);

fn closure_consumer<'a>(tree: Value<'a>, closure: Value<'a>, parents: &[GroupCall<'a>]) -> Option<(Value<'a>, Value<'a>, Vec<GroupCall<'a>>)> {
    let first = closure.list("outputs").find(|s| s.int("type") == 18)?.old();
    let mut links_by_tree = HashMap::<u64, HashMap<u64, Vec<Value<'a>>>>::new();
    let mut stack = vec![(tree, first, parents.to_vec(), Vec::<&str>::new())];
    let mut visited = HashSet::new();
    while let Some((tree, socket, calls, bundle)) = stack.pop() {
        let key = calls.iter().map(|(tree, node)| (tree.old(), node.old())).collect::<Vec<_>>();
        if !visited.insert((tree.old(), socket, key, bundle.clone())) { continue; }
        let outgoing = links_by_tree.entry(tree.old()).or_insert_with(|| {
            let mut links = HashMap::<u64, Vec<_>>::new();
            for link in tree.list("links").filter(|link| link.int("flag") & 18 == 2) {
                links.entry(link.ptr("fromsock")).or_default().push(link);
            }
            links
        });
        for link in outgoing.get(&socket).into_iter().flatten().rev() {
            let (Some(node), Some(input)) = (link.follow("tonode"), link.follow("tosock")) else { continue; };
            if input.int("flag") & 8 != 0 { continue; }
            match node.string("idname") {
                "NodeEvaluateClosure" if input.int("type") == 18 && bundle.is_empty() => return Some((tree, node, calls)),
                "GeometryNodeSimulationInput" | "GeometryNodeSimulationOutput" |
                "GeometryNodeRepeatInput" | "GeometryNodeRepeatOutput" => {
                    let Some(index) = node.list("inputs").position(|s| s.old() == input.old()) else { continue; };
                    let output_index = match node.string("idname") {
                        "GeometryNodeSimulationInput" => index + 1,
                        "GeometryNodeSimulationOutput" if index > 0 => index - 1,
                        "GeometryNodeRepeatInput" if index > 0 => {
                            let pair = node.follow("storage").map_or(0, |s| s.int("output_node_id"));
                            if let Some(paired) = tree.list("nodes").find(|n| n.int("identifier") == pair)
                                && let Some(output) = paired.list("outputs").nth(index - 1)
                                && output.int("type") == input.int("type")
                            {
                                stack.push((tree, output.old(), calls.clone(), bundle.clone()));
                            }
                            index
                        }
                        "GeometryNodeRepeatOutput" => index,
                        _ => continue,
                    };
                    if let Some(output) = node.list("outputs").nth(output_index)
                        && output.int("type") == input.int("type")
                        && output.int("flag") & 8 == 0
                    {
                        stack.push((tree, output.old(), calls.clone(), bundle.clone()));
                    }
                }
                "NodeReroute" => stack.extend(node.list("outputs").map(|s| (tree, s.old(), calls.clone(), bundle.clone()))),
                "NodeCombineBundle" => {
                    if input.string("idname") == "NodeSocketVirtual" { continue; }
                    if let Some(out) = node.list("outputs").next() {
                        let mut combined = bundle.clone();
                        combined.push(input.string("name"));
                        stack.push((tree, out.old(), calls.clone(), combined));
                    }
                }
                "NodeSeparateBundle" => {
                    if let Some((name, remainder)) = bundle.split_last() {
                        for out in node.list("outputs").filter(|out| out.string("name") == *name) {
                            stack.push((tree, out.old(), calls.clone(), remainder.to_vec()));
                        }
                    }
                }
                "GeometryNodeForeachGeometryElementInput" | "GeometryNodeForeachGeometryElementOutput" | "GeometryNodeBake" => {
                    if let Some(out) = node.list("outputs").find(|out| {
                        out.string("identifier") == input.string("identifier") && out.int("type") == input.int("type")
                            && out.int("flag") & 8 == 0
                    }) {
                        stack.push((tree, out.old(), calls.clone(), bundle.clone()));
                    }
                }
                "GeometryNodeXPBDSolver" if input.string("identifier") == "World" => {
                    if let Some(out) = node.list("outputs").find(|s| s.string("identifier") == "World") {
                        stack.push((tree, out.old(), calls.clone(), bundle.clone()));
                    }
                }
                "NodeJoinBundle" => {
                    if let Some(out) = node.list("outputs").next() { stack.push((tree, out.old(), calls.clone(), bundle.clone())); }
                }
                "NodeGroupOutput" => {
                    let Some(&(parent, wrapper)) = calls.last() else { continue; };
                    if node.int("flag") & 64 == 0 { continue; }
                    if let Some(socket) = wrapper.list("outputs").find(|s| s.string("identifier") == input.string("identifier")) {
                        stack.push((parent, socket.old(), calls[..calls.len() - 1].to_vec(), bundle.clone()));
                    }
                }
                "GeometryNodeGroup" => {
                    let Some(group) = node.follow("id") else { continue; };
                    if group.old() == tree.old() || calls.iter().any(|(parent, _)| parent.old() == group.old()) { continue; }
                    let mut next = calls.clone();
                    next.push((tree, node));
                    for inner in group.list("nodes").filter(|n| n.string("idname") == "NodeGroupInput") {
                        if let Some(socket) = inner.list("outputs").find(|s| s.string("identifier") == input.string("identifier")) {
                            stack.push((group, socket.old(), next.clone(), bundle.clone()));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn extend_zones<'a>(
    path: &mut Vec<Element<'a>>, tree: Value<'a>, node: Value<'a>,
    groups: &[GroupCall<'a>], closures: &mut HashSet<(u64, i64)>,
) -> Option<()> {
    for zone in zone_stack(tree, node)? {
        let id = zone.int("identifier");
        let inspection = zone.follow("storage").map_or(0, |s| s.int("inspection_index"));
        let element = match zone.string("idname") {
            "GeometryNodeSimulationOutput" => Element::Simulation(id),
            "GeometryNodeRepeatOutput" => Element::Repeat(id, inspection),
            "GeometryNodeForeachGeometryElementOutput" => Element::Foreach(id, inspection),
            "NodeClosureOutput" => {
                let key = (tree.old(), id);
                if !closures.insert(key) { return None; }
                let (consumer_tree, evaluate, consumer_groups) = closure_consumer(tree, zone, groups)?;
                path.truncate(2);
                for (level, &(parent, call)) in consumer_groups.iter().enumerate() {
                    extend_zones(path, parent, call, &consumer_groups[..level], closures)?;
                    let group = call.follow("id")?;
                    path.push(Element::Group(call.int("identifier"), group.id_name()));
                }
                extend_zones(path, consumer_tree, evaluate, &consumer_groups, closures)?;
                closures.remove(&key);
                Element::Closure { evaluate: evaluate.int("identifier"), output: id, tree: tree.old() }
            }
            _ => unreachable!(),
        };
        path.push(element);
    }
    Some(())
}

fn replace_path(edit: &mut Edit<'_>, owner: Key, list: &str, path: &[Element<'_>]) -> Result<()> {
    let before = edit.value(owner)?.list(list)
        .map(|v| (v.old(), v.ptr("base.ui_name").max(v.ptr("ui_name")))).collect::<Vec<_>>();
    for (row, label) in before {
        if label != 0 { edit.delete(Key::data(owner.owner, label))?; }
        edit.delete(Key::data(owner.owner, row))?;
    }
    edit.ptr(owner, &format!("{list}.first"), 0)?;
    edit.ptr(owner, &format!("{list}.last"), 0)?;
    for &element in path {
        let (kind, ty, field, value, label) = match element {
            Element::Object(id, name) => (0, "IDViewerPathElem", "id", id as i64, name),
            Element::Modifier(id, name) => (1, "ModifierViewerPathElem", "modifier_uid", id, name),
            Element::Group(id, name) => (2, "GroupNodeViewerPathElem", "node_id", id, name),
            Element::Viewer(id, name) => (4, "ViewerNodeViewerPathElem", "node_id", id, name),
            Element::Simulation(id) => (3, "SimulationZoneViewerPathElem", "sim_output_node_id", id, ""),
            Element::Repeat(id, _) => (5, "RepeatZoneViewerPathElem", "repeat_output_node_id", id, ""),
            Element::Foreach(id, _) => (6, "ForeachGeometryElementZoneViewerPathElem", "zone_output_node_id", id, ""),
            Element::Closure { evaluate, .. } => (7, "EvaluateClosureNodeViewerPathElem", "evaluate_node_id", evaluate, ""),
        };
        let key = edit.add(owner.owner, ty, 1)?;
        edit.int(key, "base.type", kind)?;
        if !label.is_empty() {
            let text = edit.c_string(owner.owner, label)?;
            edit.ptr(key, "base.ui_name", text.old)?;
        }
        if kind == 0 { edit.ptr(key, field, value as u64)?; } else { edit.int(key, field, value)?; }
        match element {
            Element::Repeat(_, iteration) => edit.int(key, "iteration", iteration)?,
            Element::Foreach(_, index) => edit.int(key, "index", index)?,
            Element::Closure { output, tree, .. } => {
                edit.int(key, "source_output_node_id", output)?;
                edit.ptr(key, "source_node_tree", tree)?;
            }
            _ => {}
        }
        edit.push(owner, list, key)?;
    }
    Ok(())
}

fn active_viewer_paths<'a>(file: &'a ba_blend::Blend<'_>) -> impl Iterator<Item = Value<'a>> {
    file.ids("WM").flat_map(|wm| wm.list("windows"))
        .filter_map(|win| win.follow("workspace_hook").and_then(|hook| hook.follow("active")))
}

fn viewer_modifier<'a>(workspace: Value<'a>) -> Option<(Value<'a>, Value<'a>, impl Iterator<Item = Value<'a>>)> {
    let mut path = workspace.list("viewer_path.path");
    let object = path.next()?.follow("id")?;
    let uid = path.next()?.int("modifier_uid");
    let modifier = object.list("modifiers").find(|node| node.int("modifier.persistent_uid") == uid)?;
    Some((object, modifier, path))
}

impl NativeEngine {
    pub fn editor_node_is_active_viewer(&self, node: Handle) -> Result<bool> {
        let record = self.value(node)?;
        match record.string("idname") {
            "CompositorNodeViewer" => return Ok(record.int("flag") & (1 << 6) != 0),
            "GeometryNodeViewer" => (),
            _ => return Ok(false),
        }
        let owner = super::super::nested::geometry::node_tree(self, node)?;
        let viewer = record.int("identifier");
        let is_viewer = |workspace: Value<'_>| {
            let (_, modifier, path) = viewer_modifier(workspace)?;
            let mut tree = modifier.follow("node_group")?;
            for element in path {
                match element.int("base.type") {
                    2 => {
                        let group = element.int("node_id");
                        tree = tree.list("nodes").find(|node| node.int("identifier") == group)?.follow("id")?;
                    }
                    4 => return Some(tree.old() == owner.old() && viewer == element.int("node_id")),
                    7 => tree = element.follow("source_node_tree")?,
                    3 | 5 | 6 => (),
                    _ => return None,
                }
            }
            None
        };
        Ok(active_viewer_paths(self.document()).any(|workspace| is_viewer(workspace) == Some(true)))
    }

    pub fn editor_geometry_viewer(&mut self, space: Handle, start: usize, count: usize) -> Result<serde_json::Value> {
        let editor = self.value(space)?;
        if editor.ty() != "SpaceNode" || editor.string("tree_idname") != "GeometryNodeTree" {
            return Err(ShimError::rna_type("expected a Geometry Nodes editor"));
        }
        let Some(tree) = editor.follow("nodetree") else { return Ok(serde_json::Value::Null); };
        let Some(edit_tree) = editor.follow("edittree") else { return Ok(serde_json::Value::Null); };
        let object = editor.ptr("id");
        let mut target = None;
        for workspace in active_viewer_paths(self.document()) {
            let Some((owner, modifier, path)) = viewer_modifier(workspace) else { continue; };
            if owner.old() != object || modifier.ptr("node_group") != tree.old() { continue; }
            let mut current = tree;
            let mut steps = Vec::new();
            for element in path {
                match element.int("base.type") {
                    2 => {
                        let id = element.int("node_id");
                        let Some(group) = current.list("nodes").find(|node| node.int("identifier") == id)
                            .and_then(|node| node.follow("id")) else { break; };
                        current = group;
                        steps.push(serde_json::json!(["GROUP",id]));
                    }
                    3 => steps.push(serde_json::json!(["SIMULATION",element.int("sim_output_node_id")])),
                    5 => steps.push(serde_json::json!(["REPEAT",element.int("repeat_output_node_id"),element.int("iteration")])),
                    6 => steps.push(serde_json::json!(["FOREACH",element.int("zone_output_node_id"),element.int("index")])),
                    7 => {
                        let Some(closure) = element.follow("source_node_tree") else { break; };
                        current = closure;
                        steps.push(serde_json::json!(["CLOSURE",element.int("evaluate_node_id"),element.int("source_output_node_id")]));
                    }
                    4 if current.old() == edit_tree.old() => {
                        target = Some((modifier.int("modifier.persistent_uid"), steps, element.int("node_id")));
                        break;
                    }
                    _ => break,
                }
            }
            if target.is_some() { break; }
        }
        let Some((modifier, steps, viewer)) = target else { return Ok(serde_json::Value::Null); };
        self.materialize_pending_link()?;
        let evaluate = |engine: &mut NativeEngine| {
            let generation = engine.doc_generation();
            let file_path = engine.file_path();
            let directory = std::path::Path::new(&file_path).parent().filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| std::path::Path::new("."));
            let path = serde_json::from_value(serde_json::json!({
                "modifier": modifier, "groups": [], "viewer": viewer,
                "editor": true, "page": {"start": start, "end": start.saturating_add(count), "zones":steps}
            }))?;
            let evaluated = engine.doc.evaluation()?;
            crate::blend_bridge::read_geometry_viewer(
                evaluated.evaluated().blend(), generation, directory, object, path,
            ).map_err(|error| ShimError::value(format!("{error:#}")))
        };
        if self.editor_geometry_timing_enabled() {
            self.editor_measure_geometry(evaluate)
        } else {
            evaluate(self)
        }
    }

}

fn replace_bundle_path(edit: &mut Edit<'_>, key: Key, items: &[&str], closure: i64) -> Result<()> {
    const BASE: &str = "geometry_id.viewer_item_bundle_path";
    const PATH: &str = "geometry_id.viewer_item_bundle_path.bundle_path";
    let before = edit.value(key)?;
    let old = before.ptr(PATH);
    if old != 0 {
        let names = before.array(PATH).map(|entry| entry.ptr("identifier")).collect::<Vec<_>>();
        for old in names { if old != 0 { edit.delete(Key::data(key.owner, old))?; } }
        edit.delete(Key::data(key.owner, old))?;
    }
    let array = if items.is_empty() { 0 } else {
        let array = edit.add(key.owner, "SpreadsheetBundlePathElem", items.len())?;
        let dna = edit.file.dna();
        let ty = dna.find("SpreadsheetBundlePathElem").ok_or_else(|| ShimError::missing("spreadsheet bundle type"))?;
        let stride = dna.structure(ty).ok_or_else(|| ShimError::missing("spreadsheet bundle layout"))?.size;
        let field = dna.field(ty, "identifier").ok_or_else(|| ShimError::missing("spreadsheet bundle identifier"))?;
        let endian = edit.file.header().endian;
        let (offset, size) = (field.offset, field.size);
        for (i, name) in items.iter().enumerate() {
            let text = edit.c_string(key.owner, name)?;
            let at = i * stride + offset;
            crate::dom::authoring::write_uint_slice(endian, &mut edit.bytes_mut(array)?[at..at + size], text.old)?;
        }
        array.old
    };
    edit.ptr(key, PATH, array)?;
    edit.int(key, &format!("{BASE}.bundle_path_num"), items.len() as i64)?;
    edit.int(key, &format!("{BASE}.closure_input_output"), closure)
}

impl NativeEngine {
    pub fn editor_propagate_geometry_viewer(
        &mut self, editor: Option<(Handle, Handle, Handle)>, workspace: Option<Handle>,
        item: Option<i32>, bundle: Option<(&[&str], i64)>,
    ) -> Result<()> {
        let file = self.document().clone_shared();
        let record = |h: Handle| h.key.value(&file).ok();
        let path = (|| {
            let (space, tree, viewer) = editor?;
            let space = record(space)?;
            let root = space.follow("nodetree").or_else(|| record(tree))?;
            let object = space.follow("id").filter(|v| v.ty() == "Object")?;
            let modifier = object.list("modifiers").find(|v| v.ty() == "NodesModifierData" && v.ptr("node_group") == root.old())?;
            let mut path = vec![Element::Object(object.old(), object.id_name()),
                Element::Modifier(modifier.int("modifier.persistent_uid"), modifier.string("modifier.name"))];
            let mut parent = root;
            let mut groups = Vec::new();
            let mut closures = HashSet::new();
            for row in space.list("treepath").skip(1) {
                let group = row.follow("nodetree")?;
                let node = parent.list("nodes").find(|node| node.string("name") == row.string("node_name"))?;
                extend_zones(&mut path, parent, node, &groups, &mut closures)?;
                path.push(Element::Group(node.int("identifier"), group.id_name()));
                groups.push((parent, node));
                parent = group;
            }
            let viewer = record(viewer)?;
            extend_zones(&mut path, parent, viewer, &groups, &mut closures)?;
            let label = viewer.string("label");
            path.push(Element::Viewer(viewer.int("identifier"), if label.is_empty() { viewer.string("name") } else { label }));
            Some(path)
        })().unwrap_or_default();
        let mut workspaces = HashSet::new();
        if let Some(workspace) = workspace { workspaces.insert(Key::id(workspace.old())); }
        let mut spreadsheets = Vec::new();
        let mut viewport = None;
        let mut enabled = false;
        let mut screens = HashSet::new();
        for wm in file.ids("WM") {
            for window in wm.list("windows") {
                let Some(hook) = window.follow("workspace_hook") else { continue; };
                if let Some(ws) = hook.follow("active") { workspaces.insert(Key::id(ws.old())); }
                let Some(screen) = hook.follow("act_layout").and_then(|layout| layout.follow("screen")) else { continue; };
                if !screens.insert(screen.old()) { continue; }
                for area in screen.list("areabase") {
                    let Some(space) = area.follow("spacedata.first") else { continue; };
                    let key = Key::data(screen.old(), space.old());
                    match space.ty() {
                        "SpaceSpreadsheet" if space.int("flag") & 1 == 0 => spreadsheets.push(key),
                        "View3D" if space.int("flag2") & 8 != 0 => enabled = true,
                        "View3D" => viewport = Some(key),
                        _ => {}
                    }
                }
            }
        }
        self.edit(|edit| {
            for workspace in workspaces { replace_path(edit, workspace, "viewer_path.path", &path)?; }
            for space in spreadsheets {
                let nested = "geometry_id.viewer_path.path";
                replace_path(edit, space, nested, &path)?;
                edit.int(space, "geometry_id.object_eval_state", if editor.is_none() { 0 } else { 2 })?;
                if let Some(item) = item { edit.int(space, "geometry_id.viewer_item_identifier", i64::from(item))?; }
                let (items, closure) = bundle.unwrap_or((&[], 0));
                replace_bundle_path(edit, space, items, closure)?;
            }
            if !path.is_empty() && !enabled && let Some(view) = viewport {
                let flags = edit.value(view)?.int("flag2");
                edit.int(view, "flag2", flags | 8)?;
            }
            Ok(())
        })
    }
}

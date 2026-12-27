use super::*;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, PartialEq)]
struct Item { name: String, ty: String, structure: String }

fn row_item(row: &Value) -> Option<Item> {
    Some(Item { name: row["name"].as_str()?.to_owned(), ty: row["socket_type"].as_str()?.to_owned(), structure: row["structure_type"].as_str().unwrap_or("AUTO").to_owned() })
}

fn anchor(e: &NativeEngine, node: Handle, input: bool, code: i64) -> Rna<Option<Handle>> {
    Ok(e.collection_items(node, if input { "inputs" } else { "outputs" })?.into_iter()
        .find(|&h| e.value(h).is_ok_and(|v| v.int("type") == code && v.int("flag") & 10 == 0)))
}

fn by_id(e: &NativeEngine, node: Handle, input: bool, id: &str) -> Rna<Option<Handle>> {
    Ok(e.collection_items(node, if input { "inputs" } else { "outputs" })?.into_iter()
        .find(|&h| e.value(h).is_ok_and(|v| v.string("identifier") == id)))
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Port { tree: Handle, socket: Handle, parents: Vec<(Handle, Handle)> }

fn current_path(e: &NativeEngine, t: &Targets, graph: Handle) -> Rna<Vec<(Handle, Handle)>> {
    let Some(space) = space(e, t) else { return Ok(Vec::new()); };
    let value = e.value(space)?;
    let path = value.list("treepath").collect::<Vec<_>>();
    if path.len() < 2 || path.last().unwrap().ptr("nodetree") != graph.old() { return Ok(Vec::new()); }
    let mut parent = e.ptr(space, "nodetree")?.ok_or_else(|| ShimError::missing("root node tree"))?;
    let mut parents = Vec::with_capacity(path.len() - 1);
    for entry in path.into_iter().skip(1) {
        let wrapper = e.nodes(parent)?.into_iter().find(|&h| e.value(h).is_ok_and(|v| v.string("name") == entry.string("node_name")))
            .ok_or_else(|| ShimError::missing("group wrapper in node editor path"))?;
        parents.push((parent, wrapper));
        parent = e.ptr(wrapper, "node_tree")?.ok_or_else(|| ShimError::missing("group tree in node editor path"))?;
    }
    Ok(parents)
}

fn trace(e: &NativeEngine, start: Port, upstream: bool, signature_kind: &str) -> Rna<Vec<Handle>> {
    let mut pending = vec![start];
    let mut visited = HashSet::new();
    let mut result = Vec::new();
    let mut found = HashSet::new();
    let mut trees = HashMap::<Handle, HashMap<Handle, Vec<(Handle, Handle)>>>::new();
    while let Some(port) = pending.pop() {
        if !visited.insert(port.clone()) { continue; }
        let edges = match trees.entry(port.tree) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let mut edges = HashMap::<Handle, Vec<_>>::new();
                for edge in e.links(port.tree)? {
                    if e.value(edge)?.int("flag") & 18 != 2 { continue; }
                    let [from, out, to, input] = e.editor_link_endpoints(edge)?;
                    let (key, next) = if upstream { (input, (from, out)) } else { (out, (to, input)) };
                    edges.entry(key).or_default().push(next);
                }
                entry.insert(edges)
            }
        };
        for &(handle, socket) in edges.get(&port.socket).into_iter().flatten() {
            let node_type = e.value(handle)?.string("idname");
            let identifier = e.value(socket)?.string("identifier");
            if node_type == signature_kind || !upstream && signature_kind == "NodeEvaluateClosure" && node_type == "GeometryNodeClosureToList" {
                if found.insert(handle) { result.push(handle); }
            } else if node_type == "NodeReroute" || upstream && signature_kind == "NodeCombineBundle" && node_type == "NodeJoinBundle" {
                let Some(socket) = e.collection_items(handle, if upstream { "inputs" } else { "outputs" })?.first().copied() else { continue; };
                pending.push(Port { socket, ..port.clone() });
            } else if node_type == (if upstream { "NodeGroupInput" } else { "NodeGroupOutput" }) {
                let mut parents = port.parents.clone();
                let Some((tree, wrapper)) = parents.pop() else { continue; };
                if let Some(socket) = by_id(e, wrapper, upstream, identifier)? {
                    pending.push(Port { tree, socket, parents });
                }
            } else if add::group_type(e.value(port.tree)?.string("idname")) == Some(node_type) {
                let Some(group) = e.ptr(handle, "node_tree")? else { continue; };
                if group == port.tree || port.parents.iter().any(|&(p, _)| p == group) { continue; }
                let mut parents = port.parents.clone();
                parents.push((port.tree, handle));
                let io = if upstream { "NodeGroupOutput" } else { "NodeGroupInput" };
                for inner in e.nodes(group)? {
                    let record = e.value(inner)?;
                    if record.string("idname") != io || upstream && record.int("flag") & 64 == 0 { continue; }
                    if let Some(socket) = by_id(e, inner, upstream, identifier)? {
                        pending.push(Port { tree: group, socket, parents: parents.clone() });
                    }
                }
            }
        }
    }
    Ok(result)
}

fn item(name: &str, ty: &str, structure: &str) -> Item {
    Item { name: name.to_owned(), ty: ty.to_owned(), structure: structure.to_owned() }
}

fn registered_bundle(e: &NativeEngine, node: Handle) -> Rna<Option<Vec<Item>>> {
    let ty = e.value(node)?.list("inputs").find(|socket| socket.int("type") == 7 && socket.string("name") == "Type")
        .and_then(|socket| socket.follow("default_value")).map_or("", |value| value.string("value"));
    let body: &[(&str, &str)] = match ty {
        "Blender.Collider.Mesh" => &[("geometry", "GEOMETRY"), ("margin", "FLOAT"), ("friction", "FLOAT"), ("compliance", "FLOAT"),
            ("deforming", "BOOLEAN"), ("use_edge_contacts", "BOOLEAN"), ("is_boundary", "BOOLEAN"), ("error_threshold", "FLOAT")],
        "Blender.CollisionContacts" => &[],
        "Blender.Damping" => &[("linear_damping", "FLOAT"), ("angular_damping", "FLOAT")],
        "Blender.Constraint.PinPosition" => &[("selection", "BOOLEAN"), ("position", "VECTOR"), ("compliance", "FLOAT"),
            ("error_threshold", "FLOAT"), ("lambda_attribute", "STRING")],
        "Blender.Constraint.PinRotation" => &[("selection", "BOOLEAN"), ("rotation", "ROTATION"), ("compliance", "FLOAT"), ("error_threshold", "FLOAT")],
        "Blender.Constraint.RodStretchShear" => &[("rest_length", "FLOAT"), ("compliance", "FLOAT"), ("error_threshold", "FLOAT"),
            ("lambda_position_attribute", "STRING"), ("lambda_rotation_attribute", "STRING")],
        "Blender.Constraint.RodBendTwist" => &[("rest_bend_rotation", "ROTATION"), ("compliance", "FLOAT"), ("error_threshold", "FLOAT"), ("lambda_attribute", "STRING")],
        "Blender.Constraint.EdgeLength" => &[("rest_length", "FLOAT"), ("compliance", "FLOAT"), ("error_threshold", "FLOAT"), ("lambda_attribute", "STRING")],
        "Blender.Constraint.CrossEdgeLength" => &[("rest_position", "VECTOR"), ("compliance", "FLOAT"), ("error_threshold", "FLOAT"), ("lambda_attribute", "STRING")],
        "Blender.Force" => &[("closure", "CLOSURE")],
        "Blender.CustomEffector.Geometry" | "Blender.CustomEffector.World" => &[("stage", "STRING"), ("closure", "CLOSURE")],
        _ => return Ok(None),
    };
    let mut items = Vec::with_capacity(body.len() + 2);
    items.push(item("Type", "STRING", "AUTO"));
    if ty != "Blender.CustomEffector.World" { items.push(item("filter", "STRING", "AUTO")); }
    items.extend(body.iter().map(|&(name, ty)| item(name, ty, "AUTO")));
    Ok(Some(items))
}

fn merge(e: &NativeEngine, sources: &[Handle], list: &str, preserve: bool) -> Rna<Option<Vec<Item>>> {
    let mut ordered = Vec::<Item>::new();
    let mut index = HashMap::new();
    let preserve = preserve || sources.iter().any(|&source| e.value(source).is_ok_and(|node| {
        node.string("idname") == "GeometryNodeClosureToList" ||
            node.follow("storage").is_some_and(|storage| storage.int("flag") & 1 != 0)
    }));
    for &source in sources {
        let data = e.value(source)?;
        let to_list = data.string("idname") == "GeometryNodeClosureToList";
        let rows = if to_list && list == "input_items" { vec![item("Index", "INT", "SINGLE")] }
        else {
            let list = if to_list { "list_items" } else { list };
            let ty = data.string("idname");
            let (socket_node, input) = match (ty, list) {
                ("NodeClosureOutput", "input_items") => {
                    let tree = e.editor_owner_tree(source)?;
                    (e.editor_zone_input(tree, source)?, false)
                }
                ("NodeCombineBundle", _) | ("NodeClosureOutput", "output_items") |
                ("NodeEvaluateClosure", "input_items") => (Some(source), true),
                _ => (Some(source), false),
            };
            let structures = if preserve && let Some(node) = socket_node {
                Some(e.editor_inferred_structures(e.editor_owner_tree(source)?, node, input)?)
            } else { None };
            let mut items = Vec::new();
            for row in e.geometry_node_items(source, list)? {
                let Some(mut value) = row_item(&row) else { continue; };
                if preserve && value.structure == "AUTO" {
                    let structure = row["identifier"].as_i64().and_then(|id| {
                        structures.as_ref()?.get(&format!("Item_{id}")).copied()
                    }).unwrap_or("DYNAMIC");
                    value.structure.clear();
                    value.structure.push_str(structure);
                }
                items.push(value);
            }
            items
        };
        for row in rows {
            if let Some(&pos) = index.get(&row.name) {
                let existing: &mut Item = &mut ordered[pos];
                if row.ty != existing.ty { return Ok(None); }
                if row.structure != existing.structure { existing.structure = "DYNAMIC".to_owned(); }
            } else {
                index.insert(row.name.clone(), ordered.len());
                ordered.push(row);
            }
        }
    }
    if !preserve {
        for row in &mut ordered { row.structure.clear(); row.structure.push_str("AUTO"); }
    }
    Ok(Some(ordered))
}

fn reconcile(e: &mut NativeEngine, node: Handle, list: &str, expected: &[Item]) -> Rna<BTreeMap<String, i64>> {
    let before = e.geometry_node_items(node, list)?;
    let mut prior = HashMap::new();
    let expected_names = expected.iter().map(|item| item.name.as_str()).collect::<HashSet<_>>();
    for row in before {
        let Some(item) = row_item(&row) else { continue; };
        let id = row["identifier"].as_i64().ok_or_else(|| ShimError::missing("socket item identifier"))?;
        if !expected_names.contains(item.name.as_str()) { e.geometry_item_edit(node, list, "remove", id, 0, "")?; }
        else { prior.insert(item.name.clone(), (id, item)); }
    }
    let mut added = BTreeMap::new();
    for (pos, item) in expected.iter().enumerate() {
        let id = if let Some((id, before)) = prior.get(&item.name) {
            if before.ty != item.ty { e.geometry_item_edit(node, list, "socket_type", *id, 0, &item.ty)?; }
            if before.structure != item.structure { e.geometry_item_edit(node, list, "structure_type", *id, 0, &item.structure)?; }
            *id
        } else {
            let row = e.geometry_node_new_item(node, list, &item.ty, &item.name)?;
            let id = row["identifier"].as_i64().ok_or_else(|| ShimError::missing("socket item identifier"))?;
            if row["structure_type"].as_str().is_some_and(|ty| ty != item.structure) {
                e.geometry_item_edit(node, list, "structure_type", id, 0, &item.structure)?;
            }
            added.insert(item.name.clone(), id);
            id
        };
        e.geometry_item_edit(node, list, "move", id, pos as i64, "")?;
    }
    Ok(added)
}

pub(super) fn run(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let targets = if kw.contains_key("node_name") {
        let name = operator_string(kw, "node_name", "")?;
        e.nodes(graph)?.into_iter().filter(|&h| e.value(h).is_ok_and(|v| v.string("name") == name)).collect()
    } else { nodes_selected(e, graph)? };
    if targets.is_empty() { return Ok(CANCELLED); }
    let parents = current_path(e, t, graph)?;
    e.transaction(|e| {
        let mut synced = HashSet::new();
        for target in targets {
            let ty = e.value(target)?.string("idname");
            let (node, upstream, code, source, lists, autofill): (_, _, _, _, &[(&str, &str)], _) = match ty {
                "NodeSeparateBundle" => (target, true, 17, "NodeCombineBundle", &[("bundle_items", "bundle_items")], false),
                "NodeCombineBundle" => (target, false, 17, "NodeSeparateBundle", &[("bundle_items", "bundle_items")], false),
                "NodeEvaluateClosure" => (target, true, 18, "NodeClosureOutput", &[("input_items", "input_items"), ("output_items", "output_items")], false),
                "GeometryNodeClosureToList" => (target, true, 18, "NodeClosureOutput", &[("output_items", "list_items")], false),
                "NodeClosureOutput" => (target, false, 18, "NodeEvaluateClosure", &[("input_items", "input_items"), ("output_items", "output_items")], true),
                "NodeClosureInput" => {
                    let Some(out) = e.geometry_paired_output(target)? else { continue; };
                    (out, false, 18, "NodeEvaluateClosure", &[("input_items", "input_items"), ("output_items", "output_items")], true)
                }
                _ => continue,
            };
            if !synced.insert(node) { continue; }
            let Some(socket) = anchor(e, node, upstream, code)? else { continue; };
            let registered = if ty == "NodeCombineBundle" { registered_bundle(e, node)? } else { None };
            let label = if code == 17 { "bundle" } else { "closure" };
            let expected = if let Some(rows) = registered { Some(vec![rows]) } else {
                let sources = trace(e, Port { tree: graph, socket, parents: parents.clone() }, upstream, source)?;
                if sources.is_empty() { reports.push(format!("No {label} signature found")); continue; }
                lists.iter().map(|&(from, _)| merge(e, &sources, from, ty == "GeometryNodeClosureToList")).collect::<Rna<Option<Vec<_>>>>()?
            };
            let Some(expected) = expected else { reports.push(format!("Found conflicting {label} signatures")); continue; };
            let mut added = Vec::new();
            for ((_, dest), rows) in lists.iter().zip(expected) { added.push(reconcile(e, node, dest, &rows)?); }
            if autofill && let Some(input) = e.editor_zone_input(graph, node)? {
                for (name, id) in &added[0] {
                    let Some(other) = added[1].get(name) else { continue; };
                    let Some(out) = by_id(e, input, false, &format!("Item_{id}"))? else { continue; };
                    let Some(into) = by_id(e, node, true, &format!("Item_{other}"))? else { continue; };
                    if links::compatible(e, out, into) { e.create_link(graph, input, out, node, into)?; }
                }
            }
        }
        Ok(FINISHED)
    })
}

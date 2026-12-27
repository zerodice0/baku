//! Inline group *instances*, not datablocks. Socket addresses are local to
//! their owning node, so only node IDs need remapping. Keep original BHead
//! addresses for reading node-specific SDNA storage after inlining.
use ba_blend::{
    Blend,
    material::{Link, NodeTree, Socket, SocketValue},
};
use std::collections::{HashMap, HashSet};

pub(super) struct Flat {
    pub tree: NodeTree,
    pub original: HashMap<u64, u64>,
    pub zone_inputs: HashMap<u64, u64>,
}

pub(super) fn paired_inputs(file: &Blend<'_>, tree: &NodeTree) -> HashMap<u64, u64> {
    let entries = tree.nodes.iter().filter(|node| matches!(node.idname.as_str(),
        "NodeClosureInput" | "GeometryNodeRepeatInput"));
    let ends: HashMap<_, _> = tree.nodes.iter().filter(|node| matches!(node.idname.as_str(),
        "NodeClosureOutput" | "GeometryNodeRepeatOutput"))
        .map(|node| (node.identifier, node.old)).collect();
    entries.filter_map(|node| {
        let storage = file.get(node.old)?.follow("storage")?;
        let output = *ends.get(&(storage.int("output_node_id") as i32))?;
        Some((output, node.old))
    }).collect()
}

fn group_instance(node: &ba_blend::material::Node) -> bool {
    node.idname == "ShaderNodeGroup" && node.flag & (1 << 9) == 0
}

fn aov_sink(node: &ba_blend::material::Node) -> bool {
    node.idname == "ShaderNodeOutputAOV" && node.flag & (1 << 9) == 0
}

// Mark the containing group IDs, including groups used only for writing a pass.
fn aov_groups(file: &Blend<'_>, tree: &NodeTree) -> HashSet<u64> {
    let mut pending: Vec<_> = tree.nodes.iter().filter(|n| group_instance(n)).map(|n| n.id).collect();
    let mut seen = HashSet::new();
    let mut parents: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut sinks = Vec::new();
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(group) = file.get(id).filter(|v| v.ty() == "bNodeTree") else {
            continue;
        };
        for node in group.list("nodes").filter(|node| node.int("flag") & (1 << 9) == 0) {
            if node.string("idname") == "ShaderNodeOutputAOV" {
                sinks.push(id);
            } else if node.string("idname") == "ShaderNodeGroup" {
                let child = node.ptr("id");
                parents.entry(child).or_default().push(id);
                pending.push(child);
            }
        }
    }
    let mut groups = HashSet::new();
    while let Some(id) = sinks.pop() {
        if groups.insert(id) && let Some(parents) = parents.get(&id) {
            sinks.extend(parents);
        }
    }
    groups
}

fn reachable(tree: &NodeTree, root: Option<u64>, aovs: &HashSet<u64>, zones: &HashMap<u64, u64>) -> HashSet<u64> {
    let mut inputs: HashMap<u64, Vec<u64>> = HashMap::new();
    for (&end, &entry) in zones {
        inputs.entry(end).or_default().push(entry);
    }
    for link in tree.links.iter().filter(|l| !l.muted) {
        inputs.entry(link.to_node).or_default().push(link.from_node);
    }
    let mut reachable = HashSet::new();
    let mut pending: Vec<_> = root.into_iter().chain(tree.nodes.iter()
        .filter(|n| aov_sink(n) || (group_instance(n) && aovs.contains(&n.id)))
        .map(|n| n.old)).collect();
    while let Some(id) = pending.pop() {
        if reachable.insert(id)
            && let Some(sources) = inputs.get(&id)
        {
            pending.extend(sources);
        }
    }
    reachable
}

fn has_group_cycle(file: &Blend<'_>, tree: &NodeTree, root: u64, aovs: &HashSet<u64>) -> bool {
    fn groups(file: &Blend<'_>, tree: &NodeTree, root: Option<u64>, aovs: &HashSet<u64>) -> Vec<(u64, bool)> {
        let reachable = reachable(tree, root, aovs, &paired_inputs(file, tree));
        tree.nodes.iter()
            .filter(|n| group_instance(n) && n.id != 0 && reachable.contains(&n.old))
            .map(|n| (n.id, false))
            .collect()
    }
    let mut state = HashMap::<u64, u8>::new();
    let mut stack = groups(file, tree, Some(root), aovs);
    while let Some((id, done)) = stack.pop() {
        if done {
            state.insert(id, 2);
            continue;
        }
        match state.get(&id) {
            Some(1) => return true,
            Some(2) => continue,
            _ => {}
        }
        state.insert(id, 1);
        stack.push((id, true));
        if let Some(group) = file.get(id).filter(|v| v.ty() == "bNodeTree") {
            let inner = NodeTree::from_value(group);
            let output = inner.nodes.iter().filter(|n| n.idname == "NodeGroupOutput")
                .max_by_key(|n| n.flag & 0x40).map(|n| n.old);
            stack.extend(groups(file, &inner, output, aovs));
        }
    }
    false
}

pub(super) fn flatten(file: &Blend<'_>, tree: &NodeTree, root: u64) -> Option<Flat> {
    if !tree.nodes.iter().any(group_instance) {
        return None;
    }
    let aovs = aov_groups(file, tree);
    if has_group_cycle(file, tree, root, &aovs) {
        return None;
    }
    let mut flat = Flat {
        tree: tree.clone(),
        original: HashMap::new(),
        zone_inputs: paired_inputs(file, tree),
    };
    let mut next = tree.nodes.iter().map(|n| n.old).max()?;
    loop {
        // A disconnected group may have no datablock or no output at all.
        // Never let such an instance invalidate an unrelated active path.
        let reachable = reachable(&flat.tree, Some(root), &aovs, &flat.zone_inputs);
        let Some(index) = flat.tree.nodes.iter().position(|n| {
            group_instance(n) && reachable.contains(&n.old)
        }) else {
            return Some(flat);
        };
        inline(file, &mut flat, index, &mut next)?;
    }
}

enum Source {
    Link(u64, u64),
    Default(Box<Socket>),
}

fn port<'a>(sockets: &'a [Socket], identifier: &str) -> Option<&'a Socket> {
    sockets.iter().find(|s| s.identifier == identifier)
}

fn scene_frame(file: &Blend<'_>) -> f32 {
    let sc = file
        .ids("GLOB")
        .next()
        .and_then(|v| v.follow("curscene"))
        .filter(|v| v.ty() == "Scene")
        .or_else(|| file.ids("SC").next());
    sc.map_or(1.0, |s| s.int("r.cfra") as f32 + s.float("r.subframe"))
}

fn inline(file: &Blend<'_>, flat: &mut Flat, index: usize, next: &mut u64) -> Option<()> {
    let tree = &mut flat.tree;
    let group = tree.nodes.remove(index);
    let group_val = file.get(group.id).filter(|v| v.ty() == "bNodeTree")?;
    let mut inner = NodeTree::from_value(group_val);
    super::animation::sample_node_tree(file, group_val, scene_frame(file), &mut inner);
    let output = inner
        .nodes
        .iter()
        .filter(|n| n.idname == "NodeGroupOutput")
        .max_by_key(|n| n.flag & 0x40);
    let mut remap = HashMap::new();
    for node in &inner.nodes {
        if !matches!(node.idname.as_str(), "NodeGroupInput" | "NodeGroupOutput") {
            *next = next.checked_add(1)?;
            remap.insert(node.old, *next);
            flat.original.insert(*next, node.old);
        }
    }
    flat.zone_inputs.extend(paired_inputs(file, &inner).into_iter()
        .filter_map(|(end, entry)| Some((*remap.get(&end)?, *remap.get(&entry)?))));
    let mut into = HashMap::new();
    let mut outgoing = Vec::new();
    tree.links.retain(|l| {
        if l.muted {
            return false;
        }
        if l.to_node == group.old {
            into.insert(l.to_socket, (l.from_node, l.from_socket));
            false
        } else if l.from_node == group.old {
            outgoing.push(l.clone());
            false
        } else {
            true
        }
    });
    let valid = |l: &Link| {
        !l.muted && l.from_node != 0 && l.to_node != 0 && l.from_socket != 0 && l.to_socket != 0
    };
    let source = |l: &Link| -> Option<Source> {
        if let Some(&id) = remap.get(&l.from_node) {
            return Some(Source::Link(id, l.from_socket));
        }
        let node = inner
            .nodes
            .iter()
            .find(|n| n.old == l.from_node && n.idname == "NodeGroupInput")?;
        let socket = node.outputs.iter().find(|s| s.old == l.from_socket)?;
        let input = port(&group.inputs, &socket.identifier)?;
        Some(match into.get(&input.old) {
            Some(&(n, s)) => Source::Link(n, s),
            None => Source::Default(Box::new(input.clone())),
        })
    };
    let mut defaults = Vec::new();
    let mut connect = |mut link: Link, src: Source| match src {
        Source::Link(node, socket) => {
            link.from_node = node;
            link.from_socket = socket;
            tree.links.push(link);
        }
        Source::Default(value) => defaults.push((link, *value)),
    };
    for link in inner.links.iter().filter(|l| valid(l)) {
        if let Some(&dst) = remap.get(&link.to_node) {
            let mut new = link.clone();
            new.to_node = dst;
            connect(new, source(link)?);
        }
    }
    for link in outgoing {
        let output = output?;
        let external = group.outputs.iter().find(|s| s.old == link.from_socket)?;
        let socket = port(&output.inputs, &external.identifier)?;
        let src = match inner
            .links
            .iter()
            .find(|l| valid(l) && l.to_node == output.old && l.to_socket == socket.old)
        {
            Some(l) => source(l)?,
            None => Source::Default(Box::new(socket.clone())),
        };
        connect(link, src);
    }
    for mut node in inner.nodes {
        if let Some(&id) = remap.get(&node.old) {
            node.old = id;
            tree.nodes.push(node);
        }
    }
    // Group defaults are real sources. Deleting the link would bypass
    // reroutes, muted pass-throughs and numeric-to-emission conversion.
    let mut template = group;
    template.inputs.clear();
    template.outputs.clear();
    template.flag = 0;
    template.id = 0;
    for (mut link, mut socket) in defaults {
        let kind = match socket.default {
            SocketValue::Float(_) | SocketValue::Int(_) | SocketValue::Bool(_) => "ShaderNodeValue",
            SocketValue::Color(_) | SocketValue::Vector(_) => "ShaderNodeRGB",
            _ => continue,
        };
        *next = next.checked_add(1)?;
        let mut constant = template.clone();
        constant.idname = kind.into();
        constant.old = *next;
        socket.is_input = false;
        socket.is_output = true;
        socket.linked = true;
        link.from_node = *next;
        link.from_socket = socket.old;
        constant.outputs.push(socket);
        tree.nodes.push(constant);
        tree.links.push(link);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::NativeEngine;

    #[test]
    fn parity_render_group_with_only_aov_output_is_inlined() -> crate::dom::Result<()> {
        let mut engine = NativeEngine::new()?;
        let material = engine.create_node_group("Material", "ShaderNodeTree")?;
        let group = engine.create_node_group("Pass Writer", "ShaderNodeTree")?;
        let sink = engine.create_node(group, "ShaderNodeOutputAOV", "Scalar")?;
        engine.set_str(sink, "aov_name", "Scalar")?;
        let root = engine.create_node(material, "ShaderNodeBsdfPrincipled", "Surface")?;
        let instance = engine.create_node(material, "ShaderNodeGroup", "Write Pass")?;
        engine.set_ptr(instance, "node_tree", Some(group))?;
        let tree = NodeTree::from_value(engine.value(material)?);
        let flat = flatten(engine.document(), &tree, root.old()).unwrap();
        let node = flat.tree.nodes.iter().find(|n| n.idname == "ShaderNodeOutputAOV").unwrap();
        assert_eq!(flat.original.get(&node.old), Some(&sink.old()));
        assert!(!flat.tree.nodes.iter().any(|n| n.idname == "ShaderNodeGroup"));
        Ok(())
    }
}

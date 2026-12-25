use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError};
use super::authoring::{read_uint_slice, walk_pointer_offsets};
use super::nested::unique_child_name;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
#[path = "node_edit_clipboard.rs"]
mod clipboard;
pub(super) use clipboard::NodeClipboard;

const SELECTED: i64 = 1;
const ACTIVE: i64 = 1 << 4;
const ACTIVE_TEXTURE: i64 = 1 << 14;
const SOCKET_HIDDEN: i64 = 1 << 1;
const SOCKET_LINKED: i64 = 1 << 2;
const SOCKET_UNAVAILABLE: i64 = 1 << 3;

// Generated from registered node classes created in Blender 5.3.0, per tree type.
static META: LazyLock<HashMap<(&'static str, &'static str), (&'static str, bool)>> = LazyLock::new(|| {
    include_str!("nested/node_editor53.tsv").lines().map(|line| {
        let mut fields = line.split('\t');
        let (kind, id, name, mute) = (fields.next().unwrap(), fields.next().unwrap(), fields.next().unwrap(), fields.next().unwrap());
        ((kind, id), (name, mute == "1"))
    }).collect()
});

fn socket_used_by_menu(engine: &NativeEngine, node: Handle, socket: &str, links: &[Link]) -> Result<bool> {
    let expected = match (engine.value(node)?.string("idname"),socket) {
        ("GeometryNodeTransform","Translation"|"Rotation"|"Scale") => 0,
        ("GeometryNodeTransform","Transform") => 1,
        _ => return Ok(true),
    };
    let mode = find_port(engine,node,true,"Mode")?;
    if links.iter().any(|l| l.input == mode && !l.muted) { return Ok(true); }
    Ok(engine.value(mode)?.follow("default_value").is_none_or(|m| m.int("value") == expected))
}

#[derive(Clone, Copy)]
struct Link {
    handle: Handle,
    from: Handle,
    output: Handle,
    to: Handle,
    input: Handle,
    muted: bool,
}

impl NativeEngine {
    pub fn blender_editor_node(tree_type: &str, idname: &str) -> Option<(&'static str, bool)> {
        META.get(&(tree_type, idname)).copied()
    }

    pub fn editor_set_sequencer_modifier_trait(&mut self, tree: Handle) -> Result<()> {
        let record = self.value(tree)?;
        if record.string("idname") != "CompositorNodeTree" {
            return Err(ShimError::value("expected a CompositorNodeTree"));
        }
        if record.field("compositor_node_asset_traits").is_none() { return Ok(()); }
        self.writable(tree)?;
        self.edit(|e| {
            let value = e.value(tree.key)?;
            if let Some(data) = value.follow("compositor_node_asset_traits") {
                let flag = data.int("flag");
                e.int(Key::data(tree.owner(), data.old()), "flag", flag | 1)
            } else {
                let key = e.add(tree.owner(), "CompositorNodeAssetTraits", 1)?;
                e.int(key, "flag", 1)?;
                e.ptr(tree.key, "compositor_node_asset_traits", key.old)
            }
        })
    }

    fn node_editor_links(&self, tree: Handle) -> Result<Vec<Link>> {
        self.value(tree)?.list("links").map(|v| {
            let get = |field| self.handle(Key::data(tree.owner(), v.ptr(field)));
            Ok(Link {
                handle: self.handle(Key::data(tree.owner(), v.old()))?, from: get("fromnode")?, output: get("fromsock")?,
                to: get("tonode")?, input: get("tosock")?, muted: v.int("flag") & (1 << 4) != 0,
            })
        }).collect()
    }

    fn node_editor_selected(&self, tree: Handle, pair: bool) -> Result<Vec<Handle>> {
        let all = self.nodes(tree)?;
        let mut selected: HashSet<_> = all.iter().copied()
            .filter(|&h| self.value(h).is_ok_and(|v| v.int("flag") & SELECTED != 0)).collect();
        if pair {
            for &node in &all {
                if let Some(other) = self.geometry_paired_output(node)?
                    && (selected.contains(&node) || selected.contains(&other))
                {
                    selected.extend([node, other]);
                }
            }
        }
        Ok(all.into_iter().filter(|node| selected.contains(node)).collect())
    }

    pub fn editor_parent_nodes(&mut self, tree: Handle, parent: Option<Handle>) -> Result<()> {
        self.writable(tree)?;
        let selected = self.node_editor_selected(tree,false)?;
        if selected.is_empty() { return Ok(()); }
        let mut nodes = Vec::with_capacity(selected.len());
        let mut attached_to = HashMap::new();
        for node in self.nodes(tree)? {
            attached_to.insert(node.old(),self.value(node)?.ptr("parent"));
        }
        let picked = selected.iter().map(|h| h.old()).collect::<HashSet<_>>();
        let frame = parent.map_or(0,|p| p.old());
        for node in selected {
            if node.old() == frame { continue; }
            let previous = attached_to[&node.old()];
            let mut seen = HashSet::new();
            let mut ancestor = if frame == 0 { previous } else { frame };
            while ancestor != 0 {
                if !seen.insert(ancestor) { return Err(ShimError::value("node frame parent cycle")); }
                if ancestor == node.old() || frame == 0 && picked.contains(&ancestor) { break; }
                ancestor = attached_to.get(&ancestor).copied().unwrap_or(0);
            }
            if frame == 0 && ancestor != 0 { continue; }
            let target = if ancestor == 0 { frame } else { 0 };
            if previous != target {
                if self.value(node)?.field("location").is_none() {
                    return Err(ShimError::unsupported("node frame editing requires canvas-space node coordinates"));
                }
                nodes.push((node,target));
                // During parenting Blender graph order matters for preventing cycles.
                if frame != 0 { attached_to.insert(node.old(),target); }
            }
        }
        if nodes.is_empty() { return Ok(()); }
        self.edit(|e| {
            for (node,parent) in nodes {
                e.ptr(node.key,"parent",parent)?;
            }
            Ok(())
        })
    }

    /// Copy a selected subgraph without duplicating or saving the containing file.
    pub fn editor_duplicate_nodes(&mut self, tree: Handle, keep_inputs: bool, linked: bool) -> Result<bool> {
        self.writable(tree)?;
        let nodes = self.node_editor_selected(tree, true)?;
        if nodes.is_empty() { return Ok(false); }
        let links = self.node_editor_links(tree)?;
        let copies = self.transaction(|e| {
            let map = e.edit(|edit| {
                let source = edit.value(tree.key)?;
                let (mut names, mut identifier) = (Vec::new(), 0);
                for node in source.list("nodes") {
                    names.push(node.string("name").to_owned());
                    identifier = identifier.max(node.int("identifier"));
                }
                let mut clone = NodeCopy::new(tree.owner(), tree.owner());
                let mut root_copies = Vec::with_capacity(nodes.len());
                let mut identifiers = HashMap::with_capacity(nodes.len());
                for &node in &nodes {
                    let record = edit.value(node.key)?;
                    let name = unique_child_name(record.string("name"), 63, &names);
                    let id = record.int("identifier");
                    identifier = identifier.checked_add(1).filter(|&i| i <= i64::from(i32::MAX))
                        .ok_or_else(|| ShimError::range("node identifier space exhausted"))?;
                    identifiers.insert(id, identifier);
                    let root = clone.add(edit, node.old(), false)?;
                    root_copies.push((root, node, name));
                    names.push(root_copies.last().unwrap().2.clone());
                }
                clone.fix(edit)?;
                for (root, original, name) in root_copies {
                    let old = edit.value(original.key)?;
                    let flags = old.int("flag");
                    let oid = old.int("identifier");
                    let storage = old.follow("storage");
                    edit.string(root, "name", &name)?;
                    edit.int(root, "identifier", identifiers[&oid])?;
                    let output = old.string("idname") == "NodeGroupOutput";
                    edit.int(root, "flag", (flags | SELECTED) & !(if output { 1 << 6 } else { 0 }))?;
                    edit.int(original.key, "flag", flags & !(SELECTED | ACTIVE | ACTIVE_TEXTURE))?;
                    for list in ["inputs", "outputs"] {
                        for socket in old.list(list) {
                            let target = clone.blocks[&socket.old()].0;
                            edit.int(target, "flag", socket.int("flag") & !(SOCKET_LINKED | SELECTED))?;
                            edit.ptr(target, "link", 0)?;
                            edit.int(Key::data(tree.owner(), socket.old()), "flag", socket.int("flag") & !SELECTED)?;
                        }
                    }
                    if let Some(data) = storage && data.field("output_node_id").is_some()
                        && let Some(&(target, _)) = clone.blocks.get(&data.old())
                    {
                        let paired = data.int("output_node_id");
                        edit.int(target, "output_node_id", identifiers.get(&paired).copied().unwrap_or(0))?;
                    }
                    edit.ptr(root, "next", 0)?;
                    edit.ptr(root, "prev", 0)?;
                    edit.push(tree.key, "nodes", root)?;
                }
                if source.field("next_node_identifier_seed").is_some() {
                    edit.int(tree.key, "next_node_identifier_seed", (identifier + 1).min(i64::from(i32::MAX)))?;
                }
                Ok(clone.blocks)
            })?;
            if !linked {
                let mut groups = HashMap::new();
                for &original in &nodes {
                    if let Some(group) = e.ptr(original, "id")?
                        && e.kind(group)? == Kind::ShaderNodeTree && e.value(group)?.ptr("id.lib") == 0
                    {
                        let copy = if let Some(&copy) = groups.get(&group) { copy } else {
                            let copy = e.copy_id(group)?;
                            groups.insert(group, copy);
                            copy
                        };
                        e.set_ptr(e.handle(map[&original.old()].0)?, "node_tree", Some(copy))?;
                    }
                }
            }
            for link in links {
                let Some(&(to, _)) = map.get(&link.to.old()) else { continue; };
                let from_new = map.get(&link.from.old()).map(|&(key, _)| key);
                if from_new.is_none() && !keep_inputs { continue; }
                let (from, output) = if let Some(from) = from_new {
                    (e.handle(from)?, e.handle(map[&link.output.old()].0)?)
                } else { (link.from, link.output) };
                let new = e.create_link(tree, from, output, e.handle(to)?, e.handle(map[&link.input.old()].0)?)?;
                if link.muted { e.set_bool(new, "is_muted", true)?; }
            }
            Ok(true)
        })?;
        Ok(copies)
    }

    /// Wrap selected geometry nodes in an editable group, preserving the links that
    /// cross its boundary. Frames and animated trees need additional remapping.
    pub fn editor_group_geometry_nodes(&mut self, tree: Handle, existing: Option<Handle>) -> Result<Option<Handle>> {
        let raw = self.value(tree)?;
        if raw.string("idname") != "GeometryNodeTree" {
            return Err(ShimError::unsupported("group_make currently requires a GeometryNodeTree"));
        }
        let destination = existing.map(|wrapper| self.ptr(wrapper,"node_tree")).transpose()?.flatten();
        if existing.is_some() && destination.is_none() { return Ok(None); }
        let mut selected = self.node_editor_selected(tree, false)?;
        selected.retain(|&h| Some(h) != existing && self.value(h).is_ok_and(|r| !matches!(r.string("idname"), "NodeGroupInput" | "NodeGroupOutput")));
        if selected.is_empty() { return Ok(None); }
        if let Some(group) = destination {
            self.writable(group)?;
            for &node in &selected {
                let Some(child) = self.ptr(node,"node_tree")? else { continue; };
                let mut nested = vec![child];
                let mut examined = HashSet::new();
                while let Some(child) = nested.pop() {
                    if child == group { return Ok(None); }
                    if !examined.insert(child) { continue; }
                    for n in self.nodes(child)? {
                        if let Some(g) = self.ptr(n,"node_tree")? { nested.push(g); }
                    }
                }
            }
        }
        if raw.ptr("adt") != 0 {
            return Err(ShimError::unsupported("moving animation paths into a new node group"));
        }
        let mut min = [f32::INFINITY; 2];
        let mut max = [f32::NEG_INFINITY; 2];
        let mut right = f32::NEG_INFINITY;
        for &node in &selected {
            let r = self.value(node)?;
            if r.ptr("parent") != 0 || matches!(r.string("idname"), "NodeFrame" | "NodeComment")
                || self.geometry_paired_output(node)?.is_some()
                || r.string("idname").ends_with("Output") && (r.string("idname").contains("GeometryElement")
                    || r.string("idname").contains("Simulation") || r.string("idname").contains("Repeat")
                    || r.string("idname") == "NodeClosureOutput")
            {
                return Err(ShimError::unsupported(format!("group_make for the frame or zone node {:?}", r.string("name"))));
            }
            let at = r.floats::<2>("location");
            for axis in 0..2 { min[axis] = min[axis].min(at[axis]); max[axis] = max[axis].max(at[axis]); }
            right = right.max(at[0] + r.float("width"));
        }
        let center = [(min[0]+max[0])*0.5, (min[1]+max[1])*0.5];
        let grid = |n: f32| (n / 20.).round() * 20.;
        let shift = center.map(grid);
        let single = selected.len() == 1;
        let make_single = single && existing.is_none();
        let picked: HashSet<_> = selected.iter().copied().collect();
        let links = self.node_editor_links(tree)?;
        let first = self.value(selected[0])?;
        let first_name = first.string("name").to_owned();
        let label = first.string("label");
        let group_name = if !single { "NodeGroup" } else if !label.is_empty() { label } else {
            Self::blender_editor_node("GeometryNodeTree", first.string("idname")).map_or(first_name.as_str(), |(name, _)| name)
        }.to_owned();
        let width = first.float("width");
        let mut port_sockets = Vec::new();
        for &node in &selected {
            let inputs = self.collection_items(node, "inputs")?;
            let mut outputs = self.collection_items(node, "outputs")?;
            if make_single && let Some(&input) = inputs.first() && let Some(&output) = outputs.first()
                && self.value(input)?.string("name") == self.value(output)?.string("name")
            {
                port_sockets.push((node, input, false));
                port_sockets.push((node, outputs.remove(0), true));
                port_sockets.extend(inputs.into_iter().skip(1).map(|h| (node, h, false)));
            } else {
                if make_single { port_sockets.extend(outputs.drain(..).map(|h| (node, h, true))); }
                port_sockets.extend(inputs.into_iter().map(|h| (node, h, false)));
            }
            port_sockets.extend(outputs.into_iter().map(|h| (node, h, true)));
        }
        self.transaction(|e| {
            let group = if let Some(group) = destination { group } else { e.create_node_group(&group_name, "GeometryNodeTree")? };
            let map = e.edit(|edit| {
                let mut copy = NodeCopy::new(tree.owner(), group.owner());
                for node in &selected { copy.add(edit, node.old(), false)?; }
                copy.fix(edit)?;
                let mut names = Vec::new();
                let mut identifier = 0;
                for node in edit.value(group.key)?.list("nodes") {
                    names.push(node.string("name").to_owned());
                    identifier = identifier.max(node.int("identifier"));
                    if node.int("flag") & SELECTED != 0 {
                        edit.int(Key::data(group.owner(),node.old()),"flag",node.int("flag") & !SELECTED)?;
                    }
                }
                for &node in &selected {
                    let r = edit.value(node.key)?;
                    let key = copy.blocks[&node.old()].0;
                    let at = r.floats::<2>("location");
                    edit.floats(key, "location", &[at[0]-shift[0], at[1]-shift[1]])?;
                    identifier = identifier.checked_add(1).filter(|&id| id < i64::from(i32::MAX)).ok_or_else(|| ShimError::range("node identifier space exhausted"))?;
                    edit.int(key, "identifier", identifier)?;
                    if destination.is_some() {
                        let name = unique_child_name(r.string("name"),63,&names);
                        edit.string(key,"name",&name)?;
                        names.push(name);
                    }
                    edit.ptr(key, "next", 0)?;
                    edit.ptr(key, "prev", 0)?;
                    edit.push(group.key, "nodes", key)?;
                    for socket in r.list("inputs").chain(r.list("outputs")) {
                        let s = copy.blocks[&socket.old()].0;
                        edit.ptr(s, "link", 0)?;
                        edit.int(s, "flag", socket.int("flag") & !SOCKET_LINKED)?;
                    }
                }
                Ok(copy.blocks)
            })?;
            let mut ports = HashMap::new();
            for &(node, socket, output) in &port_sockets {
                let r = e.value(socket)?;
                if r.string("idname") == "NodeSocketVirtual" { continue; }
                let outside = links.iter().any(|l| {
                    if output { l.output == socket && !picked.contains(&l.to) }
                    else { l.input == socket && !picked.contains(&l.from) }
                });
                if destination.is_some() && r.int("flag") & (SOCKET_UNAVAILABLE | SOCKET_HIDDEN) != 0 { continue; }
                if !outside && (!single || destination.is_some() && !output && !socket_used_by_menu(e,node,r.string("identifier"),&links)?) {
                    continue;
                }
                if r.int("flag") & (1 << 11) != 0 && outside {
                    return Err(ShimError::unsupported(format!("moving multi-input socket {:?} across a group boundary", r.string("identifier"))));
                }
                let kind = group_socket_type(r.string("idname")).to_owned();
                let name = r.string("name").to_owned();
                let created = e.geometry_interface_new(group, None, &name, "", Some((&kind, output)), false)?;
                e.editor_copy_socket_default(socket, created)?;
                let id = e.get_json(created, "identifier")?.as_str().unwrap_or_default().to_owned();
                ports.insert(socket, (id, node, output));
            }
            let out_location = [right - shift[0] + 60., grid(center[1] - shift[1])];
            let old_outputs = e.nodes(group)?.into_iter().filter(|&h| e.value(h).is_ok_and(|r| r.string("idname") == "NodeGroupOutput")).collect::<Vec<_>>();
            let active_output = old_outputs.iter().find(|&&node| e.value(node).is_ok_and(|v| v.int("flag") & (1<<6) != 0)).copied().or_else(|| old_outputs.first().copied());
            let group_out = if let Some(out) = active_output {
                let mut old = e.value(out)?.floats::<2>("location");
                old[0] = old[0].max(out_location[0]);
                e.set_json(out,"location_absolute",serde_json::json!(old))?;
                out
            } else {
                let out = e.create_node_at(group, "NodeGroupOutput", "Group Output", out_location)?;
                e.set_bool(out, "select", true)?;
                out
            };
            let group_in = e.create_node_at(group, "NodeGroupInput", "Group Input", [min[0] - shift[0] - 200., grid(center[1] - shift[1])])?;
            e.sync_group_node_sockets(group_out, Some(group))?;
            e.sync_group_node_sockets(group_in, Some(group))?;
            e.set_bool(group_in, "select", true)?;
            let copied = |e: &NativeEngine, h: Handle| e.handle(map[&h.old()].0);
            for &link in &links {
                if picked.contains(&link.from) && picked.contains(&link.to) {
                    let new = e.create_link(group, copied(e, link.from)?, copied(e, link.output)?, copied(e, link.to)?, copied(e, link.input)?)?;
                    if link.muted { e.set_bool(new, "is_muted", true)?; }
                }
            }
            for &(_, socket, _) in &port_sockets {
                let Some((id, node, output)) = ports.get(&socket) else { continue; };
                let h = copied(e, *node)?;
                let s = copied(e, socket)?;
                if *output { e.create_link(group, h, s, group_out, find_port(e, group_out, true, id)?)?; }
                else { e.create_link(group, group_in, find_port(e, group_in, false, id)?, h, s)?; }
            }
            // Preserve the wrapper's public name when replacing a single node.
            e.remove_nodes(tree, &selected)?;
            let wrapper = if let Some(wrapper) = existing {
                wrapper
            } else {
                let wrapper = e.create_node_at(tree, "GeometryNodeGroup", if single { &first_name } else { "Group" }, if single { center } else { shift })?;
                if single { e.set_json(wrapper, "width", serde_json::json!(width.max(140.)))?; }
                e.set_ptr(wrapper, "node_tree", Some(group))?;
                wrapper
            };
            for link in links {
                let source = picked.contains(&link.from);
                let target = picked.contains(&link.to);
                if source == target { continue; }
                let new = if source {
                    let id = &ports.get(&link.output).ok_or_else(|| ShimError::missing("group output boundary"))?.0;
                    e.create_link(tree, wrapper, find_port(e, wrapper, false, id)?, link.to, link.input)?
                } else {
                    let id = &ports.get(&link.input).ok_or_else(|| ShimError::missing("group input boundary"))?.0;
                    e.create_link(tree, link.from, link.output, wrapper, find_port(e, wrapper, true, id)?)?
                };
                if link.muted { e.set_bool(new, "is_muted", true)?; }
            }
            e.node_tree_active_set(tree, Some(wrapper))?;
            Ok(Some(wrapper))
        })
    }

    pub fn editor_ungroup_nodes(&mut self, tree: Handle) -> Result<bool> {
        self.writable(tree)?;
        let kind = self.value(tree)?.string("idname");
        let group_id = match kind {
            "GeometryNodeTree" => "GeometryNodeGroup",
            "ShaderNodeTree" => "ShaderNodeGroup",
            "CompositorNodeTree" => "CompositorNodeGroup",
            "TextureNodeTree" => "TextureNodeGroup",
            _ => return Ok(false),
        };
        let groups = self.node_editor_selected(tree,false)?.into_iter().filter(|&h| {
            self.value(h).is_ok_and(|v| v.string("idname") == group_id && v.ptr("id") != 0)
        }).collect::<Vec<_>>();
        if groups.is_empty() { return Ok(false); }
        self.transaction(|e| {
            for h in e.node_editor_selected(tree,false)? { e.set_bool(h,"select",false)?; }
            for wrapper in groups { e.editor_ungroup_instance(tree,wrapper)?; }
            Ok(true)
        })
    }

    fn editor_ungroup_instance(&mut self, tree: Handle, wrapper: Handle) -> Result<()> {
        let group = self.ptr(wrapper,"node_tree")?.ok_or_else(|| ShimError::missing("group has no node tree"))?;
        if self.value(group)?.ptr("adt") != 0 {
            return Err(ShimError::unsupported("ungrouping a node tree with animation data"));
        }
        let outer_parent = self.ptr(wrapper,"parent")?;
        let at = self.value(wrapper)?.floats::<2>("location");
        let nodes = self.nodes(group)?;
        let mut input_nodes = HashSet::new();
        let mut active_output = None;
        let mut inner = Vec::new();
        for node in nodes {
            let raw = self.value(node)?;
            match raw.string("idname") {
                "NodeGroupInput" => { input_nodes.insert(node); }
                "NodeGroupOutput" => {
                    if active_output.is_none() || raw.int("flag") & (1<<6) != 0 {
                        active_output = Some(node);
                    }
                }
                _ => inner.push(node),
            }
        }
        let mut lo = [f32::INFINITY;2];
        let mut hi = [f32::NEG_INFINITY;2];
        for &node in &inner {
            let at = self.value(node)?.floats::<2>("location");
            for axis in 0..2 {
                lo[axis] = lo[axis].min(at[axis]);
                hi[axis] = hi[axis].max(at[axis]);
            }
        }
        let offset = if inner.is_empty() { at } else {
            [0,1].map(|axis| at[axis] - ((lo[axis]+hi[axis])/40.).round()*20.)
        };
        let outer = self.node_editor_links(tree)?;
        let links = self.node_editor_links(group)?;
        let incoming = outer.iter().filter(|l| l.to == wrapper)
            .map(|l| Ok((self.value(l.input)?.string("identifier").to_owned(),*l)))
            .collect::<Result<HashMap<_,_>>>()?;
        let outgoing = outer.iter().filter(|l| l.from == wrapper)
            .map(|l| Ok((self.value(l.output)?.string("identifier").to_owned(),*l)))
            .collect::<Result<Vec<_>>>()?;
        let outputs = links.iter().filter(|l| Some(l.to) == active_output)
            .map(|l| Ok((self.value(l.input)?.string("identifier").to_owned(),*l)))
            .collect::<Result<HashMap<_,_>>>()?;
        let map = self.edit(|edit| {
            let mut copy = NodeCopy::new(group.owner(),tree.owner());
            let mut identifiers = HashMap::new();
            let mut names = Vec::new();
            let mut identifier = 0;
            for raw in edit.value(tree.key)?.list("nodes") {
                identifier = identifier.max(raw.int("identifier"));
                names.push(raw.string("name").to_owned());
            }
            for &node in &inner {
                copy.add(edit,node.old(),false)?;
                identifier = identifier.checked_add(1).filter(|&id| id < i64::from(i32::MAX)).ok_or_else(|| ShimError::range("node identifier space exhausted"))?;
                identifiers.insert(edit.value(node.key)?.int("identifier"),identifier);
            }
            copy.fix(edit)?;
            for &node in &inner {
                let raw = edit.value(node.key)?;
                let dst = copy.blocks[&node.old()].0;
                let name = unique_child_name(raw.string("name"),63,&names);
                edit.string(dst,"name",&name)?;
                names.push(name);
                edit.int(dst,"identifier",identifiers[&raw.int("identifier")])?;
                edit.int(dst,"flag",(raw.int("flag") | SELECTED) & !(ACTIVE|ACTIVE_TEXTURE))?;
                let local = raw.floats::<2>("location");
                edit.floats(dst,"location",&[local[0]+offset[0],local[1]+offset[1]])?;
                if raw.ptr("parent") == 0 {
                    edit.ptr(dst,"parent",outer_parent.map_or(0,|p| p.old()))?;
                }
                if let Some(storage) = raw.follow("storage").filter(|s| s.field("output_node_id").is_some()) {
                    let paired = identifiers.get(&storage.int("output_node_id")).copied().unwrap_or(0);
                    edit.int(copy.blocks[&storage.old()].0,"output_node_id",paired)?;
                }
                edit.ptr(dst,"next",0)?;
                edit.ptr(dst,"prev",0)?;
                edit.push(tree.key,"nodes",dst)?;
                for socket in raw.list("inputs").chain(raw.list("outputs")) {
                    let target = copy.blocks[&socket.old()].0;
                    edit.int(target,"flag",socket.int("flag") & !SOCKET_LINKED)?;
                    edit.ptr(target,"link",0)?;
                }
            }
            Ok(copy.blocks)
        })?;
        let copied = |e: &Self, h: Handle| e.handle(map[&h.old()].0);
        let source = |e: &Self, link: Link| -> Result<Option<(Handle,Handle,bool)>> {
            if input_nodes.contains(&link.from) {
                let id = e.value(link.output)?.string("identifier");
                Ok(incoming.get(id).map(|l| (l.from,l.output,l.muted||link.muted)))
            } else if map.contains_key(&link.from.old()) {
                Ok(Some((copied(e,link.from)?,copied(e,link.output)?,link.muted)))
            } else { Ok(None) }
        };
        let mut reconnect = Vec::new();
        for link in links {
            if !map.contains_key(&link.to.old()) { continue; }
            let (to,input) = (copied(self,link.to)?,copied(self,link.input)?);
            if let Some((from,out,mute)) = source(self,link)? {
                reconnect.push((from,out,to,input,mute));
            } else if input_nodes.contains(&link.from) {
                let id = self.value(link.output)?.string("identifier");
                let external = find_port(self,wrapper,true,id)?;
                self.editor_ungroup_copy_default(external,input)?;
            }
        }
        for (id,link) in outgoing {
            if let Some(&inside) = outputs.get(&id)
                && let Some((node,socket,muted)) = source(self,inside)?
            {
                reconnect.push((node,socket,link.to,link.input,muted||link.muted));
            } else {
                self.editor_ungroup_copy_default(link.output,link.input)?;
            }
        }
        self.remove_nodes(tree,&[wrapper])?;
        for (from,out,to,input,muted) in reconnect {
            let link = self.create_link(tree,from,out,to,input)?;
            if muted { self.set_bool(link,"is_muted",true)?; }
        }
        Ok(())
    }

    fn editor_ungroup_copy_default(&mut self, source: Handle, target: Handle) -> Result<()> {
        let (Some(a),Some(b)) = (self.value(source)?.follow("default_value"),self.value(target)?.follow("default_value")) else { return Ok(()); };
        if a.bytes() == b.bytes() { return Ok(()); }
        let mut references = false;
        let file = self.document();
        if let Some(sdna) = file.dna().find(a.ty()) {
            walk_pointer_offsets(file.dna(),sdna,1,file.header().pointer_size,|_,_| references = true);
        }
        if a.ty() != b.ty() || references {
            return Err(ShimError::unsupported("ungrouping incompatible or referenced socket defaults"));
        }
        let keys = [Key::data(source.owner(),a.old()),Key::data(target.owner(),b.old())];
        self.edit(|e| {
            let bytes = e.value(keys[0])?;
            e.bytes_mut(keys[1])?.copy_from_slice(bytes.bytes());
            Ok(())
        })
    }

    pub fn editor_enter_node_group(&mut self, space: Handle, wrapper: Handle) -> Result<()> {
        let group = self.ptr(wrapper, "node_tree")?.ok_or_else(|| ShimError::missing("node has no group"))?;
        self.writable(space)?;
        let name = self.value(wrapper)?.string("name").to_owned();
        let group_name = self.value(group)?.id_name().to_owned();
        if self.value(space)?.ty() != "SpaceNode" {
            return Err(ShimError::value("expected a node editor space"));
        }
        self.edit(|e| {
            let path = e.add(space.owner(), "bNodeTreePath", 1)?;
            e.ptr(path, "nodetree", group.old())?;
            e.string(path, "node_name", &name)?;
            e.string(path, "display_name", &group_name)?;
            e.push(space.key, "treepath", path)?;
            e.ptr(space.key, "edittree", group.old())
        })
    }

    fn editor_copy_socket_default(&mut self, source: Handle, interface: Handle) -> Result<()> {
        let input = self.value(source)?.follow("default_value");
        let output = self.value(interface)?.follow("socket_data");
        let (Some(input), Some(output)) = (input, output) else { return Ok(()); };
        if input.ty() != output.ty() {
            return Err(ShimError::unsupported(format!("group default layout {} -> {}", input.ty(), output.ty())));
        }
        let src = Key::data(source.owner(), input.old());
        let dst = Key::data(interface.owner(), output.old());
        self.edit(|e| {
            let raw = e.value(src)?;
            e.bytes_mut(dst)?.copy_from_slice(raw.bytes());
            Ok(())
        })
    }

    /// Remove the selected nodes or detach their incident links. In reconnect mode,
    /// propagate an upstream link through a compatible pass-through socket.
    pub fn editor_cut_nodes(&mut self, tree: Handle, reconnect: bool, remove: bool) -> Result<()> {
        let nodes = self.node_editor_selected(tree, remove)?;
        if nodes.is_empty() { return Ok(()); }
        let picked: HashSet<_> = nodes.iter().copied().collect();
        let links = self.node_editor_links(tree)?;
        let mut replacements = Vec::new();
        let mut removed = Vec::new();
        let mut input_links: HashMap<Handle, Vec<Link>> = HashMap::new();
        for &link in &links {
            if picked.contains(&link.from) || picked.contains(&link.to) { removed.push(link.handle); }
            if reconnect && picked.contains(&link.to) { input_links.entry(link.to).or_default().push(link); }
        }
        if reconnect {
            for &link in &links {
                if !picked.contains(&link.from) || picked.contains(&link.to) { continue; }
                let mut visited = HashSet::new();
                let mut trail = link;
                while picked.contains(&trail.from) && visited.insert(trail.from) {
                    let Some(candidates) = input_links.get(&trail.from) else { break; };
                    let output = self.value(trail.output)?;
                    let match_score = |item: &Link| -> Option<u8> {
                        let input = self.value(item.input).ok()?;
                        if input.int("flag") & SOCKET_UNAVAILABLE != 0 || input.int("type") != output.int("type") { return None; }
                        Some(u8::from(input.string("identifier") == output.string("identifier")))
                    };
                    let Some(best) = candidates.iter().filter_map(match_score).max() else { break; };
                    let mut matches = candidates.iter().filter(|c| match_score(c) == Some(best));
                    let next = *matches.next().unwrap();
                    if matches.next().is_some() {
                        return Err(ShimError::unsupported(format!("ambiguous internal link for node {:?}, output {:?}", self.value(trail.from)?.string("name"), output.string("identifier"))));
                    }
                    trail = next;
                }
                if !picked.contains(&trail.from) && trail.from != link.to {
                    replacements.push((trail.from, trail.output, link.to, link.input));
                }
            }
        }
        self.transaction(|e| {
            if remove {
                e.editor_reparent_after_delete(tree, &picked)?;
                e.remove_nodes(tree, &nodes)?;
            } else {
                e.remove_node_links(tree, &removed)?;
            }
            for (from, output, to, input) in replacements { e.create_link(tree, from, output, to, input)?; }
            Ok(())
        })
    }

    fn editor_reparent_after_delete(&mut self, tree: Handle, picked: &HashSet<Handle>) -> Result<()> {
        let mut pending = Vec::new();
        for child in self.nodes(tree)? {
            if picked.contains(&child) { continue; }
            let mut parent = self.ptr(child, "parent")?;
            let mut shift = [0.; 2];
            let mut visited = HashSet::new();
            while let Some(frame) = parent.filter(|frame| picked.contains(frame)) {
                if !visited.insert(frame) { return Err(ShimError::invalid("cycle in node parent frames")); }
                let at = self.value(frame)?.floats::<2>("location");
                shift = [shift[0] + at[0], shift[1] + at[1]];
                parent = self.ptr(frame, "parent")?;
            }
            if !visited.is_empty() { pending.push((child, parent, shift)); }
        }
        for (child, parent, shift) in pending {
            let at = self.value(child)?.floats::<2>("location");
            self.set_ptr(child, "parent", parent)?;
            self.set_json(child, "location", serde_json::json!([at[0]+shift[0], at[1]+shift[1]]))?;
        }
        Ok(())
    }
}

fn find_port(e: &NativeEngine, node: Handle, input: bool, identifier: &str) -> Result<Handle> {
    e.collection_items(node, if input { "inputs" } else { "outputs" })?.into_iter()
        .find(|&h| e.value(h).is_ok_and(|r| r.string("identifier") == identifier))
        .ok_or_else(|| ShimError::missing(format!("cannot find group socket {identifier:?}")))
}

fn group_socket_type(kind: &str) -> &str {
    for generic in ["NodeSocketFloat", "NodeSocketVector", "NodeSocketInt", "NodeSocketString"] {
        if kind.starts_with(generic) && !matches!(kind, "NodeSocketVector2D" | "NodeSocketVector4D" | "NodeSocketIntVector" | "NodeSocketIntVector2D") {
            return generic;
        }
    }
    kind
}

/// Clone directly owned node records and auxiliaries. Other nodes and the containing tree
/// are graph boundaries, not owned children. Their pointers are only replaced when copied.
struct NodeCopy {
    src: u64,
    dst: u64,
    blocks: HashMap<u64, (Key, bool)>,
}

impl NodeCopy {
    fn new(src: u64, dst: u64) -> Self { Self { src, dst, blocks: HashMap::new() } }

    fn add(&mut self, e: &mut Edit<'_>, old: u64, pointer_array: bool) -> Result<Key> {
        if let Some((key, array)) = self.blocks.get_mut(&old) {
            *array |= pointer_array;
            return Ok(*key);
        }
        let file = e.file;
        let meta = file.local_block_meta(self.src, old).ok_or_else(|| ShimError::missing("node payload"))?;
        let bytes = file.local_payload(self.src, old).ok_or_else(|| ShimError::missing("node payload"))?;
        let key = if meta.sdna == 0 { e.raw(self.dst, bytes)? } else {
            let ty = &file.dna().structure(meta.sdna).ok_or_else(|| ShimError::invalid("node payload SDNA"))?.name;
            let copy = e.add(self.dst, ty, meta.count)?;
            let target = e.bytes_mut(copy)?;
            if target.len() != bytes.len() { return Err(ShimError::unsupported(format!("unsupported block layout for {ty}"))); }
            target.copy_from_slice(bytes);
            copy
        };
        self.blocks.insert(old, (key, pointer_array));
        let pointers = self.pointers(e, old, pointer_array)?;
        for (_, target, array) in pointers {
            let Some(meta) = file.local_block_meta(self.src, target) else { continue; };
            let ty = file.dna().structure(meta.sdna).map_or("", |v| v.name.as_str());
            if matches!(ty, "bNode" | "bNodeTree" | "bNodeLink") { continue; }
            self.add(e, target, array)?;
        }
        Ok(key)
    }

    fn pointers(&self, e: &Edit<'_>, old: u64, array: bool) -> Result<Vec<(usize, u64, bool)>> {
        let file = e.file;
        let meta = file.local_block_meta(self.src, old).ok_or_else(|| ShimError::missing("node payload"))?;
        let bytes = file.local_payload(self.src, old).ok_or_else(|| ShimError::missing("node payload"))?;
        let size = file.header().pointer_size;
        let endian = file.header().endian;
        let mut pointers = Vec::new();
        let mut read = |offset, double| {
            let Some(chunk) = bytes.get(offset..offset+size) else { return; };
            let old = read_uint_slice(endian, chunk);
            if old != 0 { pointers.push((offset, old, double)); }
        };
        if meta.sdna != 0 { walk_pointer_offsets(file.dna(), meta.sdna, meta.count, size, read); }
        else if array { for offset in (0..bytes.len()).step_by(size) { read(offset, false); } }
        Ok(pointers)
    }

    fn fix(&self, e: &mut Edit<'_>) -> Result<()> {
        let file = e.file;
        let size = file.header().pointer_size;
        let endian = file.header().endian;
        for (&old, &(key, array)) in &self.blocks {
            for (off, target, _) in self.pointers(e, old, array)? {
                let mapped = self.blocks.get(&target).map(|&(key, _)| key.old);
                let new = match mapped {
                    Some(mapped) => mapped,
                    None if self.src == self.dst && file.local_block_meta(self.src, target).is_some() => target,
                    None if file.id_block_meta(target).is_some() => target,
                    None => 0,
                };
                if new == target { continue; }
                let dst = &mut e.bytes_mut(key)?[off..off+size];
                match endian {
                    ba_blend::Endian::Little => dst.copy_from_slice(&new.to_le_bytes()[..size]),
                    ba_blend::Endian::Big => dst.copy_from_slice(&new.to_be_bytes()[8-size..]),
                }
            }
        }
        Ok(())
    }
}

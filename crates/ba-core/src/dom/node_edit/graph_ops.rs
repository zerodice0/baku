use super::{Handle, Key, Kind, NativeEngine, NodeCopy, Result, ShimError, find_port, unique_child_name};
use std::collections::{HashMap, HashSet};

impl NativeEngine {
    /// Copy the line style's complete embedded shader tree onto a fresh stroke material.
    pub fn copy_freestyle_stroke_tree(&mut self, source: Handle, material: Handle) -> Result<Handle> {
        self.writable(material)?;
        let replace = self.node_tree(material)?.ok_or_else(|| ShimError::missing("stroke material node tree"))?;
        for node in self.collection_items(replace, "nodes")? { self.remove_node(replace, node)?; }
        let tree = self.edit(|edit| {
            let raw = edit.value(source.key)?;
            let mut copy = NodeCopy::new(source.owner(), material.owner());
            let tree = copy.add(edit, source.old(), false)?;
            for node in raw.list("nodes") {
                copy.add(edit, node.old(), false)?;
                if let Ok(id) = edit.value(Key::id(node.ptr("id"))) {
                    edit.int(Key::id(id.old()), "id.us", id.int("id.us") + 1)?;
                }
            }
            for link in raw.list("links") { copy.add(edit, link.old(), false)?; }
            copy.fix(edit)?;
            edit.ptr(tree, "owner_id", material.old())?;
            edit.ptr(material.key, "nodetree", tree.old)?;
            edit.delete(replace.key)?;
            Ok(tree)
        })?;
        self.handle(tree)
    }

    pub fn freestyle_stroke_blend(&mut self, source: Handle, mix: Handle) -> Result<()> {
        self.writable(mix)?;
        self.edit(|edit| {
            let source = edit.value(source.key)?;
            edit.int(mix.key, "custom1", source.int("custom1"))?;
            edit.int(mix.key, "custom2", source.int("custom2"))
        })
    }

    pub fn editor_join_selected_frame(&mut self, tree: Handle, frame: Handle, selected: &[Handle]) -> Result<()> {
        let parents = self.value(tree)?.list("nodes").map(|node| (node.old(), node.ptr("parent")))
            .collect::<HashMap<_, _>>();
        let ancestors = |node: Handle| -> Result<Vec<u64>> {
            let mut path = Vec::new();
            let mut current = parents.get(&node.old()).copied().unwrap_or(0);
            while current != 0 {
                if path.contains(&current) { return Err(ShimError::value("node frame parent cycle")); }
                path.push(current);
                current = parents.get(&current).copied().unwrap_or(0);
            }
            path.reverse();
            Ok(path)
        };
        let selected_set = selected.iter().map(|h| h.old()).collect::<HashSet<_>>();
        let mut common = selected.first().map(|&node| ancestors(node)).transpose()?.unwrap_or_default();
        let mut outermost = Vec::new();
        for &node in selected {
            let path = ancestors(node)?;
            let n = common.iter().zip(&path).take_while(|(a, b)| a == b).count();
            common.truncate(n);
            if !path.iter().any(|parent| selected_set.contains(parent)) {
                outermost.push(node);
            }
        }
        let [mut x, mut y] = self.value(frame)?.floats::<2>("location");
        let parent = common.last().copied().unwrap_or(0);
        if parent != 0 {
            let [px, py] = self.value(self.handle(Key::data(tree.owner(), parent))?)?.floats::<2>("location");
            x += px;
            y += py;
        }
        self.edit(|edit| {
            if parent != 0 {
                edit.ptr(frame.key, "parent", parent)?;
                edit.floats(frame.key, "location", &[x, y])?;
            }
            for &node in selected {
                let flag = edit.value(node.key)?.int("flag");
                edit.int(node.key, "flag", flag & !1)?;
            }
            for node in outermost { edit.ptr(node.key, "parent", frame.old())?; }
            Ok(())
        })
    }

    pub fn editor_node_unique_name(&mut self, tree: Handle, node: Handle, name: &str) -> Result<()> {
        let taken = self.value(tree)?.list("nodes").filter(|n| n.old() != node.old()).map(|n| n.string("name").to_owned()).collect::<Vec<_>>();
        let name = unique_child_name(name, 63, &taken);
        self.edit(|edit| edit.string(node.key, "name", &name))
    }

    pub fn editor_owner_tree(&self, node: Handle) -> Result<Handle> {
        crate::dom::nested::geometry::node_tree(self, node)
    }

    pub fn editor_zone_input(&self, tree: Handle, output: Handle) -> Result<Option<Handle>> {
        let identifier = self.value(output)?.int("identifier");
        self.value(tree)?.list("nodes").find(|n| n.follow("storage").is_some_and(|st| {
            st.field("output_node_id").is_some() && st.int("output_node_id") == identifier
        })).map(|n| self.handle(Key::data(tree.owner(), n.old()))).transpose()
    }

    pub fn editor_remove_replaced_nodes(&mut self, tree: Handle, nodes: &[Handle]) -> Result<()> {
        if nodes.is_empty() { return Ok(()); }
        self.editor_reparent_after_delete(tree, &nodes.iter().copied().collect())?;
        for &node in nodes { self.remove_node(tree, node)?; }
        Ok(())
    }

    pub fn editor_link_endpoints(&self, link: Handle) -> Result<[Handle; 4]> {
        let value = self.value(link)?;
        let handle = |name| self.handle(Key::data(link.owner(), value.ptr(name)));
        Ok([handle("fromnode")?, handle("fromsock")?, handle("tonode")?, handle("tosock")?])
    }

    pub fn editor_clear_insert_link_flags(&mut self, tree: Handle) -> Result<()> {
        let flags = self.value(tree)?.list("links").filter_map(|link| {
            let flag = link.int("flag");
            (flag & 33 != 0).then_some((Key::data(tree.owner(), link.old()), flag & !33))
        }).collect::<Vec<_>>();
        if flags.is_empty() { return Ok(()); }
        self.edit(|edit| {
            for (link, flag) in flags { edit.int(link, "flag", flag)?; }
            Ok(())
        })
    }

    pub fn editor_rewire_link_output(&mut self, tree: Handle, link: Handle, node: Handle, socket: Handle) -> Result<()> {
        let [_, old_socket, _, _] = self.editor_link_endpoints(link)?;
        if old_socket == socket { return Ok(()); }
        let old_has_other = self.value(tree)?.list("links").any(|l| l.old() != link.old() && l.ptr("fromsock") == old_socket.old());
        self.edit(|edit| {
            edit.ptr(link.key, "fromnode", node.old())?;
            edit.ptr(link.key, "fromsock", socket.old())?;
            let flag = edit.value(socket.key)?.int("flag") | 4;
            edit.int(socket.key, "flag", flag)?;
            if !old_has_other {
                let old_flag = edit.value(old_socket.key)?.int("flag") & !4;
                edit.int(old_socket.key, "flag", old_flag)?;
            }
            Ok(())
        })
    }

    pub fn editor_set_node_datablock(&mut self, node: Handle, target: Option<Handle>) -> Result<()> {
        self.writable(node)?;
        self.edit(|edit| {
            let new = target.map_or(0, Handle::old);
            let old = edit.value(node.key)?.ptr("id");
            if old == new { return Ok(()); }
            for (address, amount) in [(old, -1), (new, 1)] {
                if address == 0 { continue; }
                let key = Key::id(address);
                let v = edit.value(key)?;
                let count = (v.int("id.us") + amount).max(i64::from(v.int("id.flag") & 512 != 0));
                edit.int(key, "id.us", count)?;
            }
            edit.ptr(node.key, "id", new)
        })
    }

    pub fn editor_group_separate(&mut self, child: Handle, parent: Handle, offset: [f32; 2], move_nodes: bool) -> Result<()> {
        self.writable(parent)?;
        if move_nodes { self.writable(child)?; }
        let selected = self.node_editor_selected(child, false)?.into_iter()
            .filter(|&n| self.value(n).is_ok_and(|v| !matches!(v.string("idname"), "NodeGroupInput" | "NodeGroupOutput")))
            .collect::<Vec<_>>();
        let links = self.node_editor_links(child)?;
        self.transaction(|e| {
            let map = e.edit(|edit| {
                let mut copy = NodeCopy::new(child.owner(), parent.owner());
                let mut names = Vec::new();
                let mut identifier = 0;
                for raw in edit.value(parent.key)?.list("nodes") {
                    identifier = identifier.max(raw.int("identifier"));
                    names.push(raw.string("name").to_owned());
                    let flag = raw.int("flag");
                    if flag & 1 != 0 { edit.int(Key::data(parent.owner(), raw.old()), "flag", flag & !1)?; }
                }
                let mut ids = HashMap::with_capacity(selected.len());
                for &node in &selected {
                    copy.add(edit, node.old(), false)?;
                    identifier = identifier.checked_add(1).filter(|&id| id < i64::from(i32::MAX))
                        .ok_or_else(|| ShimError::range("node identifier space exhausted"))?;
                    ids.insert(edit.value(node.key)?.int("identifier"), identifier);
                }
                copy.fix(edit)?;
                for &node in &selected {
                    let raw = edit.value(node.key)?;
                    let dest = copy.blocks[&node.old()].0;
                    let name = unique_child_name(raw.string("name"), 63, &names);
                    edit.string(dest, "name", &name)?;
                    names.push(name);
                    edit.int(dest, "identifier", ids[&raw.int("identifier")])?;
                    edit.int(dest, "flag", raw.int("flag") & !((1 << 4) | (1 << 14)))?;
                    let [x, y] = raw.floats::<2>("location");
                    edit.floats(dest, "location", &[x + offset[0], y + offset[1]])?;
                    edit.ptr(dest, "parent", copy.blocks.get(&raw.ptr("parent")).map_or(0, |(p, _)| p.old))?;
                    if let Some(s) = raw.follow("storage").filter(|s| s.field("output_node_id").is_some()) {
                        edit.int(copy.blocks[&s.old()].0, "output_node_id", ids.get(&s.int("output_node_id")).copied().unwrap_or(0))?;
                    }
                    if let Ok(id) = edit.value(Key::id(raw.ptr("id"))) {
                        edit.int(Key::id(id.old()), "id.us", id.int("id.us") + 1)?;
                    }
                    for socket in raw.list("inputs").chain(raw.list("outputs")) {
                        let dest = copy.blocks[&socket.old()].0;
                        edit.int(dest, "flag", socket.int("flag") & !4)?;
                        edit.ptr(dest, "link", 0)?;
                    }
                    edit.ptr(dest, "prev", 0)?;
                    edit.ptr(dest, "next", 0)?;
                    edit.push(parent.key, "nodes", dest)?;
                }
                Ok(copy.blocks)
            })?;
            for link in links {
                if !map.contains_key(&link.from.old()) || !map.contains_key(&link.to.old()) { continue; }
                let get = |h: Handle| e.handle(map[&h.old()].0);
                let (from, out, to, input) = (get(link.from)?, get(link.output)?, get(link.to)?, get(link.input)?);
                let new = e.create_link(parent, from, out, to, input)?;
                if link.muted { e.set_bool(new, "is_muted", true)?; }
            }
            if move_nodes {
                let picked = selected.iter().copied().collect::<HashSet<_>>();
                e.editor_reparent_after_delete(child, &picked)?;
                for node in selected { e.remove_node(child, node)?; }
            }
            Ok(())
        })
    }

    pub fn editor_join_group_inputs(&mut self, tree: Handle, selected: &[Handle], active: Option<Handle>) -> Result<()> {
        let main = active.filter(|h| selected.contains(h)).unwrap_or(selected[0]);
        let copy_center = !active.is_some_and(|h| selected.contains(&h));
        let mut centers = [0.; 2];
        let mut outgoing = HashMap::<Handle, Vec<_>>::new();
        let selected_set = selected.iter().copied().collect::<HashSet<_>>();
        for l in self.node_editor_links(tree)? {
            if selected_set.contains(&l.from) { outgoing.entry(l.output).or_default().push(l); }
        }
        self.transaction(|e| {
            for &node in selected {
                let position = e.value(node)?.floats::<2>("location");
                for axis in 0..2 { centers[axis] += position[axis]; }
                if node == main { continue; }
                let mut keep = false;
                for socket in e.collection_items(node, "outputs")? {
                    let v = e.value(socket)?;
                    let identifier = v.string("identifier");
                    if identifier == "__extend__" { continue; }
                    let replacement = find_port(e, main, false, identifier)?;
                    let mut show = v.int("flag") & 2 == 0;
                    let mut keep_socket = false;
                    for link in outgoing.remove(&socket).unwrap_or_default() {
                        let edges = outgoing.entry(replacement).or_default();
                        if edges.iter().any(|old| old.input == link.input) {
                            keep = true;
                            keep_socket = true;
                        } else {
                            e.editor_rewire_link_output(tree, link.handle, main, replacement)?;
                            edges.push(link);
                        }
                        show = true;
                    }
                    if show { e.set_bool(replacement, "hide", false)?; }
                    if !show || !keep_socket { e.set_bool(socket, "hide", true)?; }
                }
                if !keep { e.remove_node(tree, node)?; }
            }
            if copy_center {
                let n = selected.len() as f32;
                e.set_json(main, "location", serde_json::json!([centers[0] / n, centers[1] / n]))?;
            }
            Ok(())
        })
    }

    pub fn editor_cryptomatte_layers(&mut self, tree: Handle, node: Handle, add: bool) -> Result<bool> {
        let Some(storage) = self.value(node)?.follow("storage") else { return Ok(false); };
        let count = storage.int("inputs_num");
        if !add && count < 2 { return Ok(false); }
        let key = Key::data(node.owner(), storage.old());
        self.transaction(|e| {
            if add {
                let name = format!("Crypto {count:02}");
                e.create_input_socket(node, "NodeSocketColor", &name, &name)?;
            } else {
                let socket = find_port(e, node, true, &format!("Crypto {:02}", count - 1))?;
                e.remove_socket(tree, node, socket)?;
            }
            e.edit(|edit| edit.int(key, "inputs_num", count + if add { 1 } else { -1 }))?;
            Ok(true)
        })
    }

    pub fn editor_comment_edit(&mut self, node: Handle) -> Result<bool> {
        let Some(storage) = self.value(node)?.follow("storage") else { return Ok(false); };
        let flag = storage.int("flag");
        if flag & 1 != 0 { return Ok(false); }
        let key = Key::data(node.owner(), storage.old());
        self.edit(|edit| edit.int(key, "flag", flag | 1))?;
        Ok(true)
    }

    pub fn editor_set_viewer_shortcut(&mut self, tree: Handle, node: Handle, shortcut: i32) -> Result<()> {
        self.edit(|edit| {
            let old = edit.value(node.key)?.int("custom1");
            if old == i64::from(shortcut) { return Ok(()); }
            if shortcut != 0 {
                for other in edit.value(tree.key)?.list("nodes") {
                    if other.old() != node.old() && other.int("custom1") == i64::from(shortcut)
                        && matches!(other.string("idname"), "GeometryNodeViewer" | "CompositorNodeViewer")
                    {
                        edit.int(Key::data(tree.owner(), other.old()), "custom1", 0)?;
                    }
                }
            }
            edit.int(node.key, "custom1", i64::from(shortcut))
        })
    }

    pub fn editor_active_strip_compositor(&self, strip: Handle) -> Result<Option<Handle>> {
        self.value(strip)?.list("modifiers").find(|m| {
            m.ty() == "SequencerCompositorModifierData" && m.int("modifier.flag") & 4 != 0
        }).map(|m| self.handle(Key::data(strip.owner(), m.old()))).transpose()
    }

    pub fn editor_install_node_tool(&mut self, space: Handle, tree: Handle, flags: i64) -> Result<()> {
        let name = self.value(tree)?.id_name().trim().to_ascii_lowercase();
        let mut operator = String::from("geometry.");
        let mut separator = false;
        for c in name.chars() {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                separator = false;
                operator.push(c);
            } else if !separator {
                separator = true;
                operator.push('_');
            }
        }
        self.edit(|edit| {
            let trait_key = edit.add(tree.owner(), "GeometryNodeAssetTraits", 1)?;
            edit.int(trait_key, "flag", flags)?;
            let name = edit.c_string(tree.owner(), &operator)?;
            edit.ptr(trait_key, "node_tool_idname", name.old)?;
            edit.ptr(tree.key, "geometry_node_asset_traits", trait_key.old)?;
            let field = if edit.value(space.key)?.field("selected_node_group").is_some() { "selected_node_group" } else { "geometry_nodes_tool_tree" };
            edit.ptr(space.key, field, tree.old())
        })
    }

}

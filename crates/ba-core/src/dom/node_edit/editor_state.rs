use super::{Handle, Key, NativeEngine, Result, ShimError};

fn instance_hash(mut key: u32, name: &str) -> u32 {
    for c in name.bytes().chain([0]) {
        key = key.wrapping_mul(33) ^ (c as i8 as i32 as u32);
    }
    key
}

impl NativeEngine {
    pub fn editor_set_node_selection(&mut self, values: &[(Handle, bool, bool)]) -> Result<()> {
        self.edit(|e| {
            let mut selected_sockets = Vec::new();
            for &(node, selected, clear_sockets) in values {
                let record = e.value(node.key)?;
                let old = record.int("flag");
                let flag = old & !1 | i64::from(selected);
                if clear_sockets {
                    selected_sockets.extend(["inputs", "outputs"].into_iter().flat_map(|list| record.list(list))
                        .filter_map(|socket| {
                            let flags = socket.int("flag");
                            (flags & 1 != 0).then_some((Key::data(node.owner(), socket.old()), flags & !1))
                        }));
                }
                if flag != old { e.int(node.key, "flag", flag)?; }
            }
            for (key, flags) in selected_sockets { e.int(key, "flag", flags)?; }
            Ok(())
        })
    }

    pub fn editor_set_node_flags(&mut self, values: &[(Handle, i64)], mask: i64) -> Result<()> {
        self.edit(|e| {
            for &(handle, value) in values {
                let old = e.value(handle.key)?.int("flag");
                let flag = old & !mask | value & mask;
                if flag != old { e.int(handle.key, "flag", flag)?; }
            }
            Ok(())
        })
    }

    pub fn editor_resize_nodes(&mut self, nodes: &[(Handle, [f32; 2], [f32; 2])]) -> Result<()> {
        self.edit(|edit| {
            for &(node, location, [width, height]) in nodes {
                edit.floats(node.key, "location", &location)?;
                edit.floats(node.key, "width", &[width])?;
                edit.floats(node.key, "height", &[height])?;
            }
            Ok(())
        })
    }

    pub fn editor_node_view_rect(&mut self, region: Handle, [left, right, bottom, top]: [f32; 4]) -> Result<()> {
        self.edit(|e| {
            for (field, value) in [
                ("v2d.cur.xmin", left), ("v2d.cur.xmax", right),
                ("v2d.cur.ymin", bottom), ("v2d.cur.ymax", top),
            ] { e.floats(region.key, field, &[value])?; }
            Ok(())
        })
    }

    pub fn editor_node_backdrop(&mut self, space: Handle, offset: [f32; 2], zoom: Option<f32>) -> Result<()> {
        self.edit(|e| {
            e.floats(space.key, "xof", &[offset[0]])?;
            e.floats(space.key, "yof", &[offset[1]])?;
            if let Some(zoom) = zoom { e.floats(space.key, "zoom", &[zoom])?; }
            Ok(())
        })
    }

    pub fn editor_node_path_start(&mut self, space: Handle, region: Option<Handle>, tree: Handle) -> Result<()> {
        let before = self.value(space)?.list("treepath").map(|row| Key::data(space.owner(), row.old())).collect::<Vec<_>>();
        let raw = self.value(tree)?;
        let center = raw.floats::<2>("view_center");
        let width = raw.float("view_width");
        let name = self.value(space)?.follow("id").map_or_else(String::new, |v| v.id_name().to_owned());
        self.transaction(|e| {
            e.edit(|edit| {
                for row in before {
                    edit.unlink(space.key, "treepath", row)?;
                    edit.delete(row)?;
                }
                let path = edit.add(space.owner(), "bNodeTreePath", 1)?;
                edit.ptr(path, "nodetree", tree.old())?;
                edit.int(path, "parent_key.value", 5381)?;
                edit.floats(path, "view_center", &center)?;
                edit.floats(path, "view_width", &[width])?;
                edit.string(path, "display_name", &name[..name.floor_char_boundary(name.len().min(63))])?;
                edit.push(space.key, "treepath", path)?;
                edit.ptr(space.key, "nodetree", tree.old())?;
                edit.ptr(space.key, "edittree", tree.old())?;
                edit.int(tree.key, "active_viewer_key.value", 5381)
            })?;
            e.editor_node_restore_view(region, center, width)
        })
    }

    pub fn editor_node_path_push(&mut self, space: Handle, region: Option<Handle>, tree: Handle, wrapper: Handle) -> Result<()> {
        let group = self.ptr(wrapper, "node_tree")?.ok_or_else(|| ShimError::missing("node has no group"))?;
        self.writable(space)?;
        if self.value(space)?.ty() != "SpaceNode" { return Err(ShimError::value("expected a node editor space")); }
        let name = self.value(wrapper)?.string("name").to_owned();
        let root = self.ptr(space, "nodetree")?.unwrap_or(tree);
        let host = self.value(tree)?;
        let origin = self.value(root)?;
        let owner_name = self.value(space)?.follow("id").map_or(origin.id_name(), |v| v.id_name()).to_owned();
        let last = self.value(space)?.follow("treepath.last");
        let parent_key = last.map_or(5381, |v| v.int("parent_key.value") as u32);
        let key = instance_hash(instance_hash(parent_key, host.id_name()), &name);
        let record = self.value(group)?;
        let center = record.floats::<2>("view_center");
        let width = record.float("view_width");
        let root_center = origin.floats::<2>("view_center");
        let root_width = origin.float("view_width");
        let initialize = last.is_none();
        self.transaction(|e| {
            e.edit(|edit| {
                if initialize {
                    let path = edit.add(space.owner(), "bNodeTreePath", 1)?;
                    edit.ptr(path, "nodetree", root.old())?;
                    edit.int(path, "parent_key.value", 5381)?;
                    edit.floats(path, "view_center", &root_center)?;
                    edit.floats(path, "view_width", &[root_width])?;
                    edit.string(path, "display_name", &owner_name[..owner_name.floor_char_boundary(owner_name.len().min(63))])?;
                    edit.push(space.key, "treepath", path)?;
                    edit.ptr(space.key, "nodetree", root.old())?;
                }
                let path = edit.add(space.owner(), "bNodeTreePath", 1)?;
                edit.ptr(path, "nodetree", group.old())?;
                edit.int(path, "parent_key.value", i64::from(key))?;
                edit.floats(path, "view_center", &center)?;
                edit.floats(path, "view_width", &[width])?;
                edit.string(path, "node_name", &name)?;
                edit.string(path, "display_name", &name)?;
                edit.push(space.key, "treepath", path)?;
                edit.ptr(space.key, "edittree", group.old())?;
                edit.int(root.key, "active_viewer_key.value", i64::from(key))
            })?;
            e.editor_node_restore_view(region, center, width)
        })
    }

    pub fn editor_node_path_pop(&mut self, space: Handle, region: Option<Handle>, index: usize) -> Result<bool> {
        let view = self.value(space)?;
        let mut paths = view.list("treepath");
        let Some(parent) = paths.nth(index) else { return Ok(false); };
        let center = parent.floats::<2>("view_center");
        let width = parent.float("view_width");
        let key = parent.int("parent_key.value");
        let tree = parent.ptr("nodetree");
        let descendants = paths.map(|path| Key::data(space.owner(), path.old())).collect::<Vec<_>>();
        if descendants.is_empty() { return Ok(false); }
        let root = self.ptr(space, "nodetree")?;
        self.transaction(|e| {
            e.edit(|edit| {
                for path in descendants.into_iter().rev() {
                    edit.unlink(space.key, "treepath", path)?;
                    edit.delete(path)?;
                }
                edit.ptr(space.key, "edittree", tree)?;
                if let Some(root) = root { edit.int(root.key, "active_viewer_key.value", key)?; }
                Ok(())
            })?;
            e.editor_node_restore_view(region, center, width)?;
            Ok(true)
        })
    }

    fn editor_node_restore_view(&mut self, region: Option<Handle>, [cx, cy]: [f32; 2], width: f32) -> Result<()> {
        let Some(region) = region else { return Ok(()); };
        let r = self.value(region)?;
        let old_w = r.float("v2d.cur.xmax") - r.float("v2d.cur.xmin");
        let old_h = r.float("v2d.cur.ymax") - r.float("v2d.cur.ymin");
        let width = if width > 0. { width } else { old_w };
        let height = if old_w > 0. { old_h * width / old_w } else { old_h };
        self.editor_node_view_rect(region, [cx - width / 2., cx + width / 2., cy - height / 2., cy + height / 2.])
    }

    pub fn editor_default_group_width(&mut self, group: Handle, width: f32) -> Result<()> {
        self.writable(group)?;
        self.edit(|edit| edit.int(group.key, "default_group_node_width", width as i64))
    }

    pub fn editor_node_viewer_border(&mut self, tree: Handle, rect: Option<[f32; 4]>) -> Result<()> {
        const BORDER: i64 = 1 << 4;
        self.edit(|edit| {
            let flag = edit.value(tree.key)?.int("flag");
            if let Some([left, right, bottom, top]) = rect {
                for (key, value) in [("xmin", left), ("xmax", right), ("ymin", bottom), ("ymax", top)] {
                    edit.floats(tree.key, &format!("viewer_border.{key}"), &[value])?;
                }
            }
            edit.int(tree.key, "flag", (flag & !BORDER) | if rect.is_some_and(|r| r != [0., 1., 0., 1.]) { BORDER } else { 0 })
        })
    }
}

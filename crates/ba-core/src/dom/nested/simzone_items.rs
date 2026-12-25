//! Editable state socket lists and links to Blender's virtual extend sockets.
use super::*;

pub(super) const DOMAINS: [&str; 7] = [
    "POINT", "EDGE", "FACE", "CORNER", "CURVE", "INSTANCE", "LAYER",
];
pub(super) const STRUCTURES: [&str; 6] = ["AUTO", "SINGLE", "DYNAMIC", "FIELD", "GRID", "LIST"];
pub(super) fn supports(code: i64) -> bool {
    matches!(code, 0 | 1 | 2 | 4 | 6 | 7 | 10 | 14 | 16 | 17)
}

impl NativeEngine {
    pub fn geometry_item_edit(
        &mut self,
        node: Handle,
        key: &str,
        action: &str,
        identifier: i64,
        destination: i64,
        text: &str,
    ) -> Result<()> {
        self.writable(node)?;
        let tree = node_tree(self, node)?;
        let value = self.value(node)?;
        let paired = paired_input(self, tree, value.int("identifier"))?;
        let (spec, storage) = family_data(value, key)?;
        let storage_key = Key::data(node.owner(), storage.old());
        let array = Key::data(node.owner(), storage.ptr(spec.array));
        let count = storage.int(spec.count).max(0) as usize;
        let position = || {
            rows(storage, &spec)
                .enumerate()
                .find(|(_, r)| r.int("identifier") == identifier)
                .ok_or_else(|| ShimError::missing("socket item no longer exists"))
        };

        if matches!(action, "active_index" | "active_item") {
            let field = spec
                .active
                .ok_or_else(|| ShimError::value("collection has no active item"))?;
            let index = if action == "active_item" {
                position()?.0 as i64
            } else {
                destination
            };
            return self.edit(|e| e.int(storage_key, field, index));
        }

        let mut update_field = None;
        let mut update_text = None;
        let mut reorder = None;
        let mut remove = None;
        match action {
            "clear" => remove = Some(0..count),
            "remove" => {
                let (index, _) = position()?;
                remove = Some(index..index + 1);
            }
            "move" => {
                let (from, _) = position()?;
                let Ok(to) = usize::try_from(destination) else {
                    return Ok(());
                };
                if from == to || to >= count {
                    return Ok(());
                }
                reorder = Some((from, to));
            }
            field => {
                let (index, row) = position()?;
                match field {
                    "name" | "description" if row.field(field).is_some() => {
                        if text.contains('\0') {
                            return Err(ShimError::value("invalid socket item text"));
                        }
                        let name = if field == "name" {
                            item_name(
                                &spec,
                                rows(storage, &spec).filter(|r| r.int("identifier") != identifier),
                                text,
                                spec.code.map_or(0, |code| row.int(code)),
                            )
                        } else {
                            text.to_owned()
                        };
                        if row.string(field) == name {
                            return Ok(());
                        }
                        update_text = Some((index, field, name, row.ptr(field)));
                    }
                    "socket_type" | "data_type" | "type"
                        if spec.code == Some(field) || field == "socket_type" && spec.row == "GeometryNodeFieldToGridItem" =>
                    {
                        let field = spec.code.unwrap();
                        let code = item_value(&spec, text, self.value(tree)?.string("idname"))?;
                        if row.int(field) == code {
                            return Ok(());
                        }
                        update_field = Some((index, field, code));
                    }
                    "auto_remove" if spec.row == "NodeGeometryViewerItem" => {
                        update_field = Some((index, "flag", (row.int("flag") & !1) | i64::from(destination != 0)));
                    }
                    "attribute_domain" | "domain" | "structure_type"
                        if row.field(field).is_some() =>
                    {
                        let choices: &[&str] = if field == "structure_type" {
                            &STRUCTURES
                        } else {
                            &DOMAINS
                        };
                        let index_value = choices
                            .iter()
                            .position(|&s| s == text)
                            .ok_or_else(|| ShimError::value(format!("invalid {field}: {text}")))?;
                        update_field = Some((index, field, index_value as i64));
                    }
                    "vector_socket_dimensions" if spec.row == "NodeCompositorFileOutputItem" => {
                        update_field = Some((index, field, destination.clamp(2, 4)));
                    }
                    "override_node_format" | "save_as_render"
                        if spec.row == "NodeCompositorFileOutputItem" =>
                    {
                        update_field = Some((index, field, i64::from(destination != 0)));
                    }
                    "is_attribute" if spec.row == "NodeGeometryBakeItem" => {
                        update_field = Some((
                            index,
                            "flag",
                            (row.int("flag") & !1) | i64::from(destination != 0),
                        ));
                    }
                    _ => {
                        return Err(ShimError::value(format!(
                            "invalid socket item property {field}"
                        )));
                    }
                }
            }
        }

        let active = spec.active.map(|path| storage.int(path));
        let new_count = remove.as_ref().map_or(count, |r| count - r.len());
        let mut freed = Vec::new();
        let remaining = remove.as_ref().map(|removed| {
            let mut bytes = Vec::new();
            for (i, row) in rows(storage, &spec).enumerate() {
                if removed.contains(&i) {
                    for field in ["name", "description", "format.view_settings.curve_mapping"] {
                        let ptr = row.ptr(field);
                        if ptr != 0 {
                            freed.push(Key::data(node.owner(), ptr));
                        }
                    }
                } else {
                    bytes.extend_from_slice(row.bytes());
                }
            }
            bytes
        });
        let index_default = (spec.row == "IndexSwitchItem")
            .then(|| {
                value
                    .list("inputs")
                    .find(|s| s.string("identifier") == "Index")
                    .and_then(|s| s.follow("default_value"))
                    .map(|d| Key::data(node.owner(), d.old()))
            })
            .flatten();
        self.transaction(|engine| {
            engine.edit(|e| {
                if let Some((index, field, value)) = update_field {
                    row_int(e, array, spec.row, index, field, value as u64)?;
                }
                if let Some((index, field, text, old)) = &update_text {
                    let ptr = e.c_string(node.owner(), text)?.old;
                    row_int(e, array, spec.row, *index, field, ptr)?;
                    if *old != 0 {
                        e.delete(Key::data(node.owner(), *old))?;
                    }
                }
                if let Some((from, to)) = reorder {
                    let (_, _, stride) = field_layout(e, spec.row, "identifier")?;
                    let bytes = e.bytes_mut(array)?;
                    if from < to {
                        bytes[from * stride..(to + 1) * stride].rotate_left(stride);
                    } else {
                        bytes[to * stride..(from + 1) * stride].rotate_right(stride);
                    }
                }
                if let Some(bytes) = &remaining {
                    let next = if bytes.is_empty() {
                        0
                    } else {
                        let block = e.add(node.owner(), spec.row, new_count)?;
                        e.bytes_mut(block)?.copy_from_slice(bytes);
                        block.old
                    };
                    e.ptr(storage_key, spec.array, next)?;
                    e.int(storage_key, spec.count, new_count as i64)?;
                    if let (Some(path), Some(active)) = (spec.active, active) {
                        let index = if action == "clear" {
                            0
                        } else {
                            (active - i64::from(active == new_count as i64)).max(0)
                        };
                        e.int(storage_key, path, index)?;
                    }
                    if let Some(index) = index_default {
                        e.int(index, "max", new_count.saturating_sub(1) as i64)?;
                    }
                    for &key in &freed {
                        e.delete(key)?;
                    }
                    if array.old != 0 {
                        e.delete(array)?;
                    }
                }
                Ok(())
            })?;
            refresh_declaration(engine, node)?;
            if let Some(input) = paired {
                refresh_declaration(engine, input)?;
            }
            warn_item_evaluation(engine, node, key)
        })
    }

    pub fn geometry_active_index(&self, node: Handle, key: &str) -> Result<Option<i64>> {
        let (family, storage) = family_data(self.value(node)?, key)?;
        Ok(family.active.map(|field| storage.int(field)))
    }

    pub fn file_output_item_format(
        &self,
        node: Handle,
        identifier: i64,
        path: &str,
    ) -> Result<Option<Value>> {
        use crate::dom::{generated_rna, properties::render::image_format_enum};
        let (spec, storage) = family_data(self.value(node)?, "file_output_items")?;
        let format = rows(storage, &spec)
            .find(|r| r.int("identifier") == identifier)
            .and_then(|row| row.field("format"))
            .ok_or_else(|| ShimError::missing("file output item no longer exists"))?;
        if let Some((field, choices)) = image_format_enum(path) {
            let code = format.int(field.strip_prefix("r.im_format.").unwrap());
            return Ok(choices
                .iter()
                .find(|(_, v)| *v == code)
                .map(|(name, _)| json!(name)));
        }
        generated_rna::get(format, node.owner(), path).transpose()
    }

    pub fn set_file_output_item_format(
        &mut self,
        node: Handle,
        identifier: i64,
        path: &str,
        value: &Value,
    ) -> Result<()> {
        use crate::dom::{generated_rna, properties::render::image_format_enum};
        self.writable(node)?;
        let (spec, storage) = family_data(self.value(node)?, "file_output_items")?;
        let index = rows(storage, &spec)
            .position(|r| r.int("identifier") == identifier)
            .ok_or_else(|| ShimError::missing("file output item no longer exists"))?;
        let storage_key = Key::data(node.owner(), storage.old());
        let array = Key::data(node.owner(), storage.ptr(spec.array));
        self.edit(|e| {
            if let Some((field, choices)) = image_format_enum(path) {
                let code = choices
                    .iter()
                    .find(|(name, _)| value.as_str() == Some(*name))
                    .ok_or_else(|| {
                        ShimError::value(format!("invalid file output format {path}: {value}"))
                    })?
                    .1;
                let dna_path = format!("format.{}", field.strip_prefix("r.im_format.").unwrap());
                row_int(e, array, spec.row, index, &dna_path, code as u64)?;
                if path == "file_format" {
                    let media = match code {
                        28 => 1,
                        24 => 2,
                        _ => 0,
                    };
                    row_int(e, array, spec.row, index, "format.media_type", media)?;
                } else if path == "media_type" {
                    let format = match code {
                        1 => 28,
                        2 => 24,
                        _ => 17,
                    };
                    row_int(e, array, spec.row, index, "format.imtype", format)?;
                }
                Ok(())
            } else {
                let format = rows(e.value(storage_key)?, &spec)
                    .nth(index)
                    .and_then(|row| row.field("format"))
                    .ok_or_else(|| ShimError::missing("missing image format"))?;
                generated_rna::write_inline(
                    e, array, spec.row, index, "format", format, path, value,
                )
            }
        })
    }

    pub fn simzone_active_item(&self, node: Handle) -> Result<Option<i64>> {
        let (family, storage) = family_data(self.value(node)?, "state_items")?;
        let Ok(index) = usize::try_from(storage.int("active_index")) else {
            return Ok(None);
        };
        Ok(rows(storage, &family)
            .nth(index)
            .map(|r| r.int("identifier")))
    }

    pub(in crate::dom) fn simzone_extend_socket(
        &self,
        node: Handle,
        socket: Handle,
        peer: Handle,
    ) -> Result<Option<(Handle, &'static str, &'static str, String)>> {
        let socket = self.value(socket)?;
        if socket.string("idname") != "NodeSocketVirtual"
            || socket.string("identifier") != "__extend__"
        {
            return Ok(None);
        }
        let value = self.value(node)?;
        let (output, key) = match value.string("idname") {
            "GeometryNodeSimulationOutput" => (node, "state_items"),
            "GeometryNodeBake" => (node, "bake_items"),
            "GeometryNodeSimulationInput" => {
                let id = storage(value)?.int("output_node_id");
                let tree = node_tree(self, node)?;
                let output = self
                    .value(tree)?
                    .list("nodes")
                    .find(|n| n.int("identifier") == id)
                    .ok_or_else(|| ShimError::missing("simulation input is not paired"))?;
                (
                    self.handle(Key::data(tree.owner(), output.old()))?,
                    "state_items",
                )
            }
            _ => return Ok(None),
        };
        let peer = self.value(peer)?;
        let code = peer.int("type");
        if !supports(code) {
            return Err(ShimError::value("unsupported state socket type"));
        }
        Ok(Some((
            output,
            key,
            SOCKET_NAMES[code as usize],
            peer.string("name").to_owned(),
        )))
    }
}

//! Registered RNA properties use the system tree, with property groups stored
//! inline in an IDP_IDPARRAY and material links stored as owning ID pointers.

use super::{
    Edit, Handle, IDP_GROUP, IDP_ID, IDP_IDPARRAY, IDP_INT, IDP_STRING, JsonValue, Key,
    Layout, MAX_NESTING, NativeEngine, Result, ShimError, clear_property, depth_error,
    field_span, find_child_edit, prop_to_json, read_only_find_child, validate_key,
};

const IDP_FLAG_STATIC_TYPE: i64 = 1 << 4;

pub type RegisteredFields<'a> = Vec<(&'a str, RegisteredProperty<'a>)>;

pub enum RegisteredProperty<'a> {
    Int(i32),
    Text(&'a str),
    Id(Option<Handle>),
    Group(RegisteredFields<'a>),
    Collection(Vec<RegisteredFields<'a>>),
}

struct Writer<'a, 'b> {
    edit: &'a mut Edit<'b>,
    owner: u64,
    layout: Layout,
    flag_offset: usize,
    group_last_offset: usize,
}

impl Writer<'_, '_> {
    fn fields(&mut self, fields: &RegisteredFields<'_>, depth: usize) -> Result<(u64, u64)> {
        if depth > MAX_NESTING {
            return Err(depth_error());
        }
        let mut first = 0;
        let mut last = 0;
        for (name, value) in fields {
            let child = self.edit.add(self.owner, "IDProperty", 1)?;
            self.property(child, name, value, depth)?;
            if last == 0 {
                first = child.old;
            } else {
                self.edit.ptr(Key::data(self.owner, last), "next", child.old)?;
                self.edit.ptr(child, "prev", last)?;
            }
            last = child.old;
        }
        Ok((first, last))
    }

    fn property(
        &mut self, key: Key, name: &str, value: &RegisteredProperty<'_>, depth: usize,
    ) -> Result<()> {
        use RegisteredProperty::*;
        validate_key(name)?;
        self.edit.string(key, "name", name)?;
        let (kind, flag) = match value {
            Int(value) => {
                self.edit.int(key, "data.val", i64::from(*value))?;
                (IDP_INT, IDP_FLAG_STATIC_TYPE)
            }
            Text(text) => {
                if text.contains('\0') {
                    return Err(ShimError::value("registered property contains a NUL byte"));
                }
                let raw = self.edit.c_string(self.owner, text)?;
                self.edit.ptr(key, "data.pointer", raw.old)?;
                self.edit.int(key, "len", (text.len() + 1) as i64)?;
                self.edit.int(key, "totallen", (text.len() + 1) as i64)?;
                (IDP_STRING, IDP_FLAG_STATIC_TYPE)
            }
            Id(id) => {
                if let Some(id) = id {
                    let target = Key::id(id.old());
                    let users = self.edit.value(target)?.int("id.us");
                    self.edit.ptr(key, "data.pointer", target.old)?;
                    self.edit.int(target, "id.us", users + 1)?;
                }
                (IDP_ID, IDP_FLAG_STATIC_TYPE)
            }
            Group(fields) => {
                let (first, last) = self.fields(fields, depth + 1)?;
                self.edit.ptr(key, "data.group.first", first)?;
                self.edit.ptr(key, "data.group.last", last)?;
                self.edit.int(key, "len", fields.len() as i64)?;
                (IDP_GROUP, IDP_FLAG_STATIC_TYPE)
            }
            Collection(rows) => {
                if !rows.is_empty() {
                    let array = self.edit.add(self.owner, "IDProperty", rows.len())?;
                    for (index, fields) in rows.iter().enumerate() {
                        let (first, last) = self.fields(fields, depth + 1)?;
                        let start = index * self.layout.elem_size;
                        let bytes = self.edit.bytes_mut(array)?;
                        let row = &mut bytes[start..start + self.layout.elem_size];
                        row[self.layout.type_off] = IDP_GROUP;
                        row[self.flag_offset..][..2]
                            .copy_from_slice(&(IDP_FLAG_STATIC_TYPE as i16).to_le_bytes());
                        row[self.layout.group_first_off..][..8].copy_from_slice(&first.to_le_bytes());
                        row[self.group_last_offset..][..8].copy_from_slice(&last.to_le_bytes());
                        let n = i32::try_from(fields.len())
                            .map_err(|_| ShimError::range("too many registered group fields"))?;
                        row[self.layout.len_off..][..4].copy_from_slice(&n.to_le_bytes());
                    }
                    self.edit.ptr(key, "data.pointer", array.old)?;
                }
                self.edit.int(key, "len", rows.len() as i64)?;
                self.edit.int(key, "totallen", rows.len() as i64)?;
                (IDP_IDPARRAY, 0)
            }
        };
        self.edit.int(key, "type", i64::from(kind))?;
        self.edit.int(key, "flag", flag)
    }
}

impl NativeEngine {
    /// Read a registered property without exposing it as a user custom property.
    pub fn system_idprop_get(&self, handle: Handle, key: &str) -> Result<Option<JsonValue>> {
        let Some(root) = self.value(handle)?.follow("id.system_properties") else {
            return Ok(None);
        };
        read_only_find_child(root, key)?.map(|prop| prop_to_json(prop, 0)).transpose()
    }

    /// Set properties owned by RNA or an add-on, preserving other registered settings.
    pub fn system_idprops_set(&mut self, handle: Handle, fields: &[(&str, RegisteredProperty<'_>)]) -> Result<()> {
        self.writable(handle)?;
        let id = handle.key;
        let owner = handle.owner();
        self.edit(|edit| {
            let layout = Layout::load(edit.file.dna())?;
            let header = edit.file.header();
            let (flag_offset, _) = field_span(edit.file.dna(), "IDProperty", "flag")?;
            let (group_last_offset, _) = field_span(edit.file.dna(), "IDProperty", "data.group.last")?;
            let existing = edit.value(id)?.follow("id.system_properties");
            let (root, mut len) = if let Some(root) = existing {
                if root.int("type") != i64::from(IDP_GROUP) {
                    return Err(ShimError::invalid("system properties root is not a group"));
                }
                (Key::data(owner, root.old()), root.int("len"))
            } else {
                let root = edit.add(owner, "IDProperty", 1)?;
                edit.string(root, "name", "system_properties")?;
                edit.int(root, "type", i64::from(IDP_GROUP))?;
                edit.int(root, "flag", IDP_FLAG_STATIC_TYPE)?;
                edit.ptr(id, "id.system_properties", root.old)?;
                (root, 0)
            };
            let mut writer = Writer { edit, owner, layout, flag_offset, group_last_offset };
            for (name, value) in fields {
                if let Some(key) = find_child_edit(writer.edit, &layout, header, owner, root, name)? {
                    clear_property(writer.edit, &layout, header, owner, key)?;
                    writer.property(key, name, value, 0)?;
                } else {
                    let key = writer.edit.add(owner, "IDProperty", 1)?;
                    writer.property(key, name, value, 0)?;
                    writer.edit.push(root, "data.group", key)?;
                    len += 1;
                }
            }
            writer.edit.int(root, "len", len)
        })
    }
}

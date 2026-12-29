//! Geometry Nodes modifier inputs in the 5.3 system-property layout.

use crate::dom::{Edit, Handle, Key, NativeEngine, Result, ShimError};
use ba_blend::Value as Record;
use serde_json::{Value, json};

const SETTINGS: &str = "modifier.system_properties";
const LEGACY: &str = "settings.properties";
const VALUE: i64 = 1;
const ATTRIBUTE: i64 = 2;

pub(in crate::dom) fn member<'a>(group: Record<'a>, name: &str) -> Option<Record<'a>> {
    group.list("data.group").find(|p| p.string("name") == name)
}

pub(in crate::dom) fn group_input<'a>(modifier: Record<'a>, id: &str) -> Option<Record<'a>> {
    member(member(modifier.follow(SETTINGS)?, "inputs")?, id)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::dom) enum InputField {
    Value,
    UseAttribute,
    AttributeName,
    Mode,
}

pub(in crate::dom) fn input_key(path: &str) -> (&str, InputField) {
    if let Some(path) = path.strip_prefix("properties.inputs.") {
        let (id, field) = path.split_once('.').unwrap_or((path, "value"));
        (
            id,
            match field {
                "attribute_name" => InputField::AttributeName,
                "type" => InputField::Mode,
                _ => InputField::Value,
            },
        )
    } else if let Some(id) = path.strip_suffix("_use_attribute") {
        (id, InputField::UseAttribute)
    } else if let Some(id) = path.strip_suffix("_attribute_name") {
        (id, InputField::AttributeName)
    } else {
        (path, InputField::Value)
    }
}

fn legacy_field(id: &str, field: InputField) -> String {
    match field {
        InputField::Value => id.to_owned(),
        InputField::Mode | InputField::UseAttribute => format!("{id}_use_attribute"),
        InputField::AttributeName => format!("{id}_attribute_name"),
    }
}

pub(in crate::dom) fn socket<'a>(
    e: &'a NativeEngine,
    modifier: Record<'a>,
    id: &str,
) -> Result<Option<Record<'a>>> {
    let Some(tree) = modifier.follow("node_group") else {
        return Ok(None);
    };
    let tree_h = e.handle(Key::id(tree.old()))?;
    for h in e.geometry_interface_items(tree_h)? {
        let socket = e.value(h)?;
        if socket.ty() == "bNodeTreeInterfaceSocket"
            && socket.int("flag") & 1 != 0
            && socket.string("identifier") == id
        {
            return Ok(socket.follow("socket_data"));
        }
    }
    Ok(None)
}

fn property_compatible(p: Record<'_>, data: Record<'_>) -> bool {
    let tag = p.int("type");
    match data.ty() {
        "bNodeSocketValueFloat" => matches!(tag, 2 | 8),
        "bNodeSocketValueInt" | "bNodeSocketValueMenu" => tag == 1,
        "bNodeSocketValueBoolean" => matches!(tag, 1 | 10),
        "bNodeSocketValueString" => tag == 0,
        "bNodeSocketValueVector" => {
            tag == 5 && p.int("len") == 3 && matches!(p.int("subtype"), 2 | 8)
        }
        "bNodeSocketValueRGBA" | "bNodeSocketValueRotation" => {
            tag == 5 && p.int("len") == 4 && matches!(p.int("subtype"), 2 | 8)
        }
        "bNodeSocketValueIntVector" => tag == 5 && p.int("len") == 3 && p.int("subtype") == 1,
        ty => {
            tag == 7
                && super::id_socket_type(ty).is_some_and(|expected| {
                    let addr = p.ptr("data.pointer");
                    addr == 0 || p.file().get(addr).is_some_and(|id| id.ty() == expected)
                })
        }
    }
}

pub(in crate::dom) fn input_property<'a>(
    modifier: Record<'a>,
    id: &str,
    data: Record<'_>,
) -> Option<Record<'a>> {
    group_input(modifier, id)
        .and_then(|p| member(p, "value"))
        .filter(|p| property_compatible(*p, data))
        .or_else(|| member(modifier.follow(LEGACY)?, id).filter(|p| property_compatible(*p, data)))
}

pub(in crate::dom) fn get(e: &NativeEngine, h: Handle, path: &str) -> Result<Option<Value>> {
    let modifier = e.value(h)?;
    if let Some(value) = crate::dom::simzone::modifier_option_get(modifier, path) {
        return Ok(Some(value));
    }
    let (id, field) = input_key(path);
    let Some(data) = socket(e, modifier, id)? else {
        return Ok(None);
    };
    let group = group_input(modifier, id);
    let legacy = |field| member(modifier.follow(LEGACY)?, &legacy_field(id, field));
    let property = |name, field| {
        group
            .and_then(|p| member(p, name))
            .or_else(|| legacy(field))
    };
    let value = match field {
        InputField::Value => {
            let value = if let Some(prop) = input_property(modifier, id, data) {
                property_json(prop)
            } else {
                super::value_json(data)
            };
            if data.ty() == "bNodeSocketValueMenu" {
                let code = value.as_ref().and_then(Value::as_i64).unwrap_or(0);
                let tree = e.value(e.handle(Key::id(modifier.ptr("node_group")))?)?;
                let items = e.geometry_tree_menu_items(tree, id)?;
                Some(json!(NativeEngine::geometry_menu_name(code, &items)))
            } else {
                value
            }
        }
        InputField::Mode | InputField::UseAttribute => {
            let attr = match group.and_then(|p| member(p, "type")) {
                Some(p) => p.int("data.val") == ATTRIBUTE,
                None => legacy(field).is_some_and(|p| p.int("data.val") != 0),
            };
            Some(if field == InputField::Mode {
                json!(if attr { "ATTRIBUTE" } else { "VALUE" })
            } else {
                json!(attr)
            })
        }
        InputField::AttributeName => Some(json!(
            property("attribute_name", field).map_or("", |p| p.string("data.pointer"))
        )),
    };
    Ok(value)
}

impl NativeEngine {
    pub fn geometry_modifier_input_usage(&self, modifier: Handle, id: &str) -> Result<(bool, bool)> {
        use crate::compositor::usage::{Known, group_input_usage};
        let modifier = self.value(modifier)?;
        if modifier.ty() != "NodesModifierData" {
            return Err(ShimError::rna_type("expected a NodesModifier"));
        }
        let Some(tree) = modifier.follow("node_group") else { return Ok((false, false)); };
        let inputs = super::interface::walk(tree)?.into_iter().filter_map(|(_, old)| {
            let socket = tree.get(old)?;
            (socket.ty() == "bNodeTreeInterfaceSocket" && socket.int("flag") & 1 != 0)
                .then_some((socket.string("identifier"), socket))
        }).collect::<std::collections::HashMap<_, _>>();
        if !inputs.contains_key(id) {
            return Err(ShimError::value(format!("Input '{id}' not found")));
        }
        let known = |id: &str| -> Option<Known> {
            let data = inputs.get(id)?.follow("socket_data")?;
            let attribute = group_input(modifier, id).and_then(|p| member(p, "type"))
                .map_or_else(|| {
                    modifier.follow(LEGACY).and_then(|legacy| member(legacy, &legacy_field(id, InputField::UseAttribute)))
                        .is_some_and(|p| p.int("data.val") != 0)
                }, |p| p.int("data.val") == ATTRIBUTE);
            if attribute { return None; }
            let value = match input_property(modifier, id, data) {
                Some(prop) => property_json(prop)?,
                None => super::value_json(data)?,
            };
            Some(match data.ty() {
                "bNodeSocketValueFloat" => Known::Float(value.as_f64()? as f32),
                "bNodeSocketValueInt" | "bNodeSocketValueMenu" => Known::Int(value.as_i64()?),
                "bNodeSocketValueBoolean" => Known::Bool(value.as_bool().or_else(|| value.as_i64().map(|v| v != 0))?),
                "bNodeSocketValueVector" => Known::Vector([
                    value[0].as_f64()? as f32, value[1].as_f64()? as f32, value[2].as_f64()? as f32,
                ]),
                _ => Known::Unknown,
            })
        };
        let usage = group_input_usage(tree, &|key| known(key).unwrap_or(Known::Unknown));
        Ok(usage.get(id).map_or((false, true), |row| (row.used, row.visible)))
    }
}

pub(in crate::dom) fn property_json(p: Record<'_>) -> Option<Value> {
    let val = p.int("data.val");
    Some(match p.int("type") {
        0 => json!(p.string("data.pointer")),
        1 => json!(val),
        2 => json!(p.float("data.val")),
        5 => {
            let len = p.int("len").max(0) as usize;
            let bytes = p.data("data.pointer")?;
            match p.int("subtype") {
                1 => json!(
                    bytes
                        .chunks_exact(4)
                        .take(len)
                        .map(|b| i32::from_le_bytes(b.try_into().unwrap()))
                        .collect::<Vec<_>>()
                ),
                2 => json!(
                    bytes
                        .chunks_exact(4)
                        .take(len)
                        .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                        .collect::<Vec<_>>()
                ),
                8 => json!(
                    bytes
                        .chunks_exact(8)
                        .take(len)
                        .map(|b| f64::from_le_bytes(b.try_into().unwrap()))
                        .collect::<Vec<_>>()
                ),
                _ => return None,
            }
        }
        7 => Value::Null,
        8 => {
            let lo = val as u32 as u64;
            let hi = p.int("data.val2") as u32 as u64;
            json!(f64::from_bits(lo | hi << 32))
        }
        10 => json!(val != 0),
        _ => return None,
    })
}

pub(in crate::dom) fn add_property(e: &mut Edit<'_>, owner: u64, name: &str, ty: i64) -> Result<Key> {
    let key = e.add(owner, "IDProperty", 1)?;
    e.string(key, "name", name)?;
    e.int(key, "type", ty)?;
    Ok(key)
}

fn add_member(e: &mut Edit<'_>, group: Key, name: &str, ty: i64) -> Result<Key> {
    let key = add_property(e, group.owner, name, ty)?;
    e.push(group, "data.group", key)?;
    let len = i32::from_le_bytes(e.field(group, "len")?.try_into().unwrap());
    e.int(group, "len", i64::from(len) + 1)?;
    Ok(key)
}

pub(in crate::dom) fn prop_child(
    e: &mut Edit<'_>,
    group: Key,
    old: Option<Record<'_>>,
    name: &str,
    ty: i64,
) -> Result<Key> {
    if let Some(child) = old.and_then(|g| member(g, name)) {
        Ok(Key::data(group.owner, child.old()))
    } else {
        add_member(e, group, name, ty)
    }
}

fn prop_string(e: &mut Edit<'_>, key: Key, value: &str) -> Result<()> {
    if value.contains('\0') || value.len() >= i32::MAX as usize {
        return Err(ShimError::value("invalid modifier input string"));
    }
    let mut bytes = value.as_bytes().to_vec();
    bytes.push(0);
    let ptr = e.raw(key.owner, &bytes)?.old;
    e.int(key, "type", 0)?;
    e.int(key, "subtype", 0)?;
    e.int(key, "len", bytes.len() as i64)?;
    e.int(key, "totallen", bytes.len() as i64)?;
    e.ptr(key, "data.pointer", ptr)
}

pub(in crate::dom) fn prop_array(e: &mut Edit<'_>, key: Key, bytes: &[u8], ints: bool) -> Result<()> {
    let raw = e.raw(key.owner, bytes)?.old;
    e.int(key, "type", 5)?;
    e.int(key, "subtype", if ints { 1 } else { 2 })?;
    e.int(key, "len", (bytes.len() / 4) as i64)?;
    e.int(key, "totallen", (bytes.len() / 4) as i64)?;
    e.ptr(key, "data.pointer", raw)
}

pub(in crate::dom) fn write_value(e: &mut Edit<'_>, key: Key, ty: &str, v: &Value, id_ptr: Option<u64>) -> Result<()> {
    let bad = || ShimError::value(format!("invalid modifier value for {ty}"));
    match ty {
        "bNodeSocketValueBoolean" => {
            e.int(key, "type", 10)?;
            e.int(key, "data.val", i64::from(v.as_bool().ok_or_else(bad)?))
        }
        "bNodeSocketValueInt" | "bNodeSocketValueMenu" => {
            let value = v
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(bad)?;
            e.int(key, "type", 1)?;
            e.int(key, "data.val", i64::from(value))
        }
        "bNodeSocketValueFloat" => {
            let value = v
                .as_f64()
                .map(|n| n as f32)
                .filter(|n| n.is_finite())
                .ok_or_else(bad)?;
            e.int(key, "type", 2)?;
            e.floats(key, "data.val", &[value])
        }
        "bNodeSocketValueVector" | "bNodeSocketValueRGBA" | "bNodeSocketValueRotation" => {
            let dims = if ty == "bNodeSocketValueVector" { 3 } else { 4 };
            let values = v.as_array().filter(|a| a.len() == dims).ok_or_else(bad)?;
            let mut raw = Vec::with_capacity(4 * dims);
            for value in values {
                let value = value
                    .as_f64()
                    .map(|n| n as f32)
                    .filter(|n| n.is_finite())
                    .ok_or_else(bad)?;
                raw.extend(value.to_le_bytes());
            }
            prop_array(e, key, &raw, false)
        }
        "bNodeSocketValueIntVector" => {
            let values = v.as_array().filter(|a| a.len() == 3).ok_or_else(bad)?;
            let mut raw = [0; 12];
            for (dst, value) in raw.chunks_exact_mut(4).zip(values) {
                let value = value
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or_else(bad)?;
                dst.copy_from_slice(&value.to_le_bytes());
            }
            prop_array(e, key, &raw, true)
        }
        "bNodeSocketValueString" => prop_string(e, key, v.as_str().ok_or_else(bad)?),
        _ if id_ptr.is_some() => {
            e.int(key, "type", 7)?;
            e.ptr(key, "data.pointer", id_ptr.unwrap())
        }
        _ => Err(bad()),
    }
}

fn write_input(
    e: &mut NativeEngine,
    h: Handle,
    id: &str,
    field: InputField,
    ty: &str,
    value: &Value,
    id_ptr: Option<u64>,
) -> Result<()> {
    let (mode, name, lit) = (
        e.get_json(h, &format!("{id}_use_attribute"))?
            .as_bool()
            .unwrap_or(false),
        e.get_json(h, &format!("{id}_attribute_name"))?,
        e.get_json(h, id)?,
    );
    let value = if ty == "bNodeSocketValueRotation" && field == InputField::Value {
        let a = value
            .as_array()
            .filter(|a| a.len() == 3)
            .ok_or_else(|| ShimError::value("expected rotation Euler angles"))?;
        let mut angles = [0.; 3];
        for (angle, v) in angles.iter_mut().zip(a) {
            *angle = v
                .as_f64()
                .map(|a| a as f32)
                .filter(|a| a.is_finite())
                .ok_or_else(|| ShimError::value("invalid angle"))?;
        }
        let [x, y, z, w] =
            glam::Quat::from_euler(glam::EulerRot::XYZ, angles[0], angles[1], angles[2]).to_array();
        json!([w, x, y, z])
    } else {
        value.clone()
    };
    let selected_mode = match field {
        InputField::UseAttribute => {
            if value
                .as_bool()
                .or_else(|| value.as_i64().map(|n| n != 0))
                .ok_or_else(|| ShimError::value("expected attribute mode boolean"))?
            {
                ATTRIBUTE
            } else {
                VALUE
            }
        }
        InputField::Mode => match value.as_str() {
            Some("VALUE") => VALUE,
            Some("ATTRIBUTE") => ATTRIBUTE,
            _ => return Err(ShimError::value("expected VALUE or ATTRIBUTE")),
        },
        _ => {
            if mode {
                ATTRIBUTE
            } else {
                VALUE
            }
        }
    };
    if selected_mode == ATTRIBUTE
        && !matches!(
            ty,
            "bNodeSocketValueFloat"
                | "bNodeSocketValueInt"
                | "bNodeSocketValueBoolean"
                | "bNodeSocketValueVector"
                | "bNodeSocketValueRGBA"
                | "bNodeSocketValueRotation"
                | "bNodeSocketValueIntVector"
        )
    {
        return Err(ShimError::value(
            "this modifier socket does not accept an attribute",
        ));
    }
    e.edit(|edit| {
        let modifier = edit.value(h.key)?;
        let previous_root = modifier.follow(SETTINGS);
        let root = if let Some(old) = previous_root {
            Key::data(h.owner(), old.old())
        } else {
            let root = add_property(edit, h.owner(), "NodesModifierProperties", 6)?;
            edit.ptr(h.key, SETTINGS, root.old)?;
            root
        };
        let previous_inputs = previous_root.and_then(|p| member(p, "inputs"));
        let inputs = prop_child(edit, root, previous_root, "inputs", 6)?;
        let previous_socket = previous_inputs.and_then(|p| member(p, id));
        let socket = prop_child(edit, inputs, previous_inputs, id, 6)?;
        let _ = prop_child(edit, root, previous_root, "outputs", 6)?;
        let _ = prop_child(edit, root, previous_root, "panels", 6)?;
        let property = prop_child(edit, socket, previous_socket, "value", 0)?;
        if field == InputField::Value || previous_socket.and_then(|p| member(p, "value")).is_none()
        {
            let old = previous_socket.and_then(|p| member(p, "value"));
            if let Some(old) = old.filter(|p| matches!(p.int("type"), 0 | 5)) {
                let ptr = old.ptr("data.pointer");
                if ptr != 0 {
                    edit.delete(Key::data(h.owner(), ptr))?;
                }
            }
            let v = if field == InputField::Value {
                &value
            } else {
                &lit
            };
            write_value(edit, property, ty, v, id_ptr)?;
        }
        let mode = prop_child(edit, socket, previous_socket, "type", 1)?;
        edit.int(mode, "data.val", selected_mode)?;
        if field == InputField::AttributeName
            || previous_socket
                .and_then(|p| member(p, "attribute_name"))
                .is_none()
        {
            if let Some(old) = previous_socket
                .and_then(|p| member(p, "attribute_name"))
                .filter(|p| p.ptr("data.pointer") != 0)
            {
                edit.delete(Key::data(h.owner(), old.ptr("data.pointer")))?;
            }
            let attribute = prop_child(edit, socket, previous_socket, "attribute_name", 0)?;
            let name = if field == InputField::AttributeName {
                value
                    .as_str()
                    .ok_or_else(|| ShimError::value("expected attribute name"))?
            } else {
                name.as_str().unwrap_or("")
            };
            prop_string(edit, attribute, name)?;
        }
        Ok(())
    })
}

pub(in crate::dom) fn set(
    e: &mut NativeEngine,
    h: Handle,
    path: &str,
    value: &Value,
) -> Result<bool> {
    if e.simzone_modifier_option(h, path, value)? {
        return Ok(true);
    }
    let (id, field) = input_key(path);
    let modifier = e.value(h)?;
    let Some(data) = socket(e, modifier, id)? else {
        return Ok(false);
    };
    let ty = data.ty().to_owned();
    let value = if field == InputField::Value && ty == "bNodeSocketValueMenu" {
        let item = e.value(e.handle(Key::id(modifier.ptr("node_group")))?)?;
        let token = value
            .as_str()
            .ok_or_else(|| ShimError::value("expected menu identifier"))?;
        let items = e.geometry_tree_menu_items(item, id)?;
        json!(NativeEngine::geometry_menu_code(token, &items)?)
    } else {
        value.clone()
    };
    write_input(e, h, id, field, &ty, &value, None)?;
    Ok(true)
}

pub(in crate::dom) fn set_pointer(
    e: &mut NativeEngine,
    modifier: Handle,
    id: &str,
    ty: &str,
    value: u64,
) -> Result<()> {
    write_input(
        e,
        modifier,
        id,
        InputField::Value,
        ty,
        &Value::Null,
        Some(value),
    )
}

impl NativeEngine {
    pub fn set_nodes_asset_visibility(&mut self, modifier: Handle, hide_datablock: bool) -> Result<()> {
        self.writable(modifier)?;
        let md = self.value(modifier)?;
        let hide_manage = hide_datablock && md.follow("node_group")
            .and_then(|tree| tree.follow("geometry_node_asset_traits"))
            .is_some_and(|traits| traits.int("flag") & (1 << 11) != 0);
        let flags = if hide_datablock {
            (md.int("flag") & !3) | 1 | (i64::from(hide_manage) << 1)
        } else { md.int("flag") & !1 };
        self.edit(|e| e.int(modifier.key, "flag", flags))
    }

    pub fn geometry_modifier_inputs(&self, h: Handle) -> Result<Vec<String>> {
        let Some(tree) = self.value(h)?.follow("node_group") else {
            return Ok(Vec::new());
        };
        let mut result = Vec::new();
        for item in self.geometry_interface_items(self.handle(Key::id(tree.old()))?)? {
            let v = self.value(item)?;
            if v.ty() == "bNodeTreeInterfaceSocket"
                && v.int("flag") & 1 != 0
                && v.ptr("socket_data") != 0
            {
                result.push(v.string("identifier").to_owned());
            }
        }
        Ok(result)
    }
}

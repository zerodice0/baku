//! Typed ID socket defaults and Geometry Nodes modifier input references.

use super::{Handle, NativeEngine, Result, TargetCheck, Value};
use crate::dom::nested::geometry::{id_socket_type, modifier};
use crate::dom::{Edit, Key, ShimError};

pub(super) fn pointer_field(v: Value<'_>, key: &str) -> Option<String> {
    (v.ty() == "bNode"
        && matches!(
            (v.string("idname"), key),
            ("GeometryNodeInputCollection", "collection")
                | ("GeometryNodeInputMaterial", "material")
                | ("GeometryNodeInputFont", "font")
        ))
    .then(|| "id".into())
}

pub(super) fn pointer_check(ty: &str, key: &str) -> Option<(TargetCheck, bool)> {
    use crate::dom::Kind;
    Some((
        TargetCheck::Kinds(match (ty, key) {
            ("NodesModifierData", "node_group") => super::NODE_TREE_KINDS,
            ("bNode", "collection") => &[Kind::Collection],
            ("bNode", "material") => &[Kind::Material],
            ("bNode", "font") => &[Kind::Font],
            _ => return None,
        }),
        false,
    ))
}

fn value_field(record: Value<'_>) -> Option<Value<'_>> {
    match record.ty() {
        "bNodeSocket" => record.follow("default_value"),
        "bNodeTreeInterfaceSocket" => record.follow("socket_data"),
        _ => None,
    }
}

fn from_address(e: &NativeEngine, owner: u64, address: u64) -> Result<Option<Handle>> {
    if address == 0 {
        Ok(None)
    } else {
        e.paths_pointer_target_handle(owner, address).map(Some)
    }
}

pub(super) fn get_pointer(
    e: &NativeEngine,
    h: Handle,
    key: &str,
) -> Result<Option<Option<Handle>>> {
    let v = e.value(h)?;
    if v.ty() == "NodesModifierData" {
        if key == "node_group" {
            return Ok(Some(from_address(e, h.owner(), v.ptr("node_group"))?));
        }
        let (id, field) = modifier::input_key(key);
        if field != modifier::InputField::Value {
            return Ok(None);
        }
        let Some(data) = modifier::socket(e, v, id)? else {
            return Ok(None);
        };
        if id_socket_type(data.ty()).is_some() {
            let address = modifier::input_property(v, id, data)
                .map_or_else(|| data.ptr("value"), |p| p.ptr("data.pointer"));
            return Ok(Some(from_address(e, h.owner(), address)?));
        }
    } else if key == "default_value"
        && let Some(data) = value_field(v)
        && id_socket_type(data.ty()).is_some()
    {
        return Ok(Some(from_address(e, h.owner(), data.ptr("value"))?));
    }
    Ok(None)
}

fn check_type(
    e: &NativeEngine,
    source: Handle,
    target: Option<Handle>,
    expected: &str,
) -> Result<u64> {
    let Some(target) = target else { return Ok(0) };
    e.paths_validate_pointer_target(source, target, TargetCheck::AnyId)?;
    let actual = e.value(target)?.ty();
    if actual != expected {
        return Err(ShimError::value(format!(
            "pointer expects {expected}, got {actual}"
        )));
    }
    Ok(target.old())
}

fn update_users(edit: &mut Edit<'_>, old: u64, next: u64) -> Result<()> {
    if old == next {
        return Ok(());
    }
    for (address, change) in [(old, -1), (next, 1)] {
        if address == 0 {
            continue;
        }
        let key = Key::id(address);
        if let Ok(v) = edit.value(key)
            && v.field("id.us").is_some()
        {
            let min = i64::from(v.int("id.flag") & 512 != 0);
            edit.int(
                key,
                "id.us",
                (v.int("id.us").saturating_add(change)).max(min),
            )?;
        }
    }
    Ok(())
}

pub(super) fn set_pointer(
    e: &mut NativeEngine,
    h: Handle,
    key: &str,
    target: Option<Handle>,
) -> Result<bool> {
    let v = e.value(h)?;
    if v.ty() == "NodesModifierData" {
        if key == "node_group" {
            let address = check_type(e, h, target, "bNodeTree")?;
            if let Some(target) = target
                && e.value(target)?.string("idname") != "GeometryNodeTree"
            {
                return Err(ShimError::value(
                    "a Nodes modifier requires a GeometryNodeTree",
                ));
            }
            let old = v.ptr("node_group");
            if old != address {
                e.edit(|edit| {
                    edit.ptr(h.key, "node_group", address)?;
                    update_users(edit, old, address)
                })?;
            }
            return Ok(true);
        }
        let (id, field) = modifier::input_key(key);
        if field != modifier::InputField::Value {
            return Ok(false);
        }
        let Some(data) = modifier::socket(e, v, id)? else {
            return Ok(false);
        };
        let Some(expected) = id_socket_type(data.ty()) else {
            return Ok(false);
        };
        let address = check_type(e, h, target, expected)?;
        let ty = data.ty().to_owned();
        let old = modifier::input_property(v, id, data).map_or(0, |p| p.ptr("data.pointer"));
        e.transaction(|e| {
            modifier::set_pointer(e, h, id, &ty, address)?;
            e.edit(|edit| update_users(edit, old, address))?;
            Ok(true)
        })
    } else if key == "default_value"
        && let Some(data) = value_field(v)
        && let Some(expected) = id_socket_type(data.ty())
    {
        let address = check_type(e, h, target, expected)?;
        let old = data.ptr("value");
        let data_key = Key::data(h.owner(), data.old());
        if old != address {
            e.edit(|edit| {
                edit.ptr(data_key, "value", address)?;
                update_users(edit, old, address)
            })?;
        }
        Ok(true)
    } else {
        Ok(false)
    }
}

pub(super) fn items(e: &NativeEngine, h: Handle, key: &str) -> Result<Option<Vec<Handle>>> {
    if key == "interface_items" && e.value(h)?.ty() == "bNodeTree" {
        return e.geometry_interface_items(h).map(Some);
    }
    Ok(None)
}

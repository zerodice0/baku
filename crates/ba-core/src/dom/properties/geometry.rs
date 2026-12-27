//! Geometry node, interface, and modifier properties.

use super::{Field, Handle, NativeEngine, Record, Result, ShimError, Value};
use crate::dom::nested::geometry::{
    self, SOCK_MULTI_INPUT, SOCK_UNAVAILABLE, dynamic, interface, modifier,
};
use crate::dom::{Edit, Key};
use serde_json::json;
use rustc_hash::FxHashMap;
use std::collections::HashSet;
use std::sync::Arc;

const SOCKET_NAMES: &[(&str, i64)] = &[
    ("CUSTOM", -1),
    ("VALUE", 0),
    ("VECTOR", 1),
    ("RGBA", 2),
    ("SHADER", 3),
    ("BOOLEAN", 4),
    ("INT", 6),
    ("STRING", 7),
    ("OBJECT", 8),
    ("IMAGE", 9),
    ("GEOMETRY", 10),
    ("COLLECTION", 11),
    ("TEXTURE", 12),
    ("MATERIAL", 13),
    ("ROTATION", 14),
    ("MENU", 15),
    ("MATRIX", 16),
    ("BUNDLE", 17),
    ("CLOSURE", 18),
    ("FONT", 19),
    ("SCENE", 20),
    ("TEXT", 21),
    ("MASK", 22),
    ("SOUND", 23),
    ("INT_VECTOR", 24),
];
const DOMAINS: &[(&str, i64)] = &[
    ("POINT", 0),
    ("EDGE", 1),
    ("FACE", 2),
    ("CORNER", 3),
    ("CURVE", 4),
    ("INSTANCE", 5),
    ("LAYER", 6),
];

pub(super) fn mapping(v: Record<'_>, path: &str) -> Option<Field> {
    Some(match (v.ty(), path) {
        ("bNodeTree", "interface.active_index") => Field::Int("tree_interface.active_index", 0, i32::MAX.into()),
        ("bNodeSocket", "type") => Field::Enum("type", SOCKET_NAMES),
        ("bNodeSocket", "enabled") => Field::InvBit("flag", SOCK_UNAVAILABLE),
        ("bNodeSocket", "is_multi_input") => Field::Bit("flag", SOCK_MULTI_INPUT),
        ("bNodeSocket", "is_linked") => Field::Bit("flag", 1 << 2),
        ("bNodeSocket", "is_output") => Field::Bit("in_out", 2),
        ("bNodeSocket", "hide_value") => Field::Bit("flag", 1 << 7),
        ("bNodeTreeInterfaceSocket", "attribute_domain") => {
            Field::Enum("attribute_domain", DOMAINS)
        }
        _ => return None,
    })
}

fn input_storage_field(idname: &str, path: &str) -> Option<(&'static str, usize, bool)> {
    Some(match (idname, path) {
        ("FunctionNodeInputInt", "integer") => ("integer", 1, true),
        ("FunctionNodeInputIntVector", "vector") => ("vector", 3, true),
        ("FunctionNodeInputRotation", "rotation_euler") => ("rotation_euler", 3, false),
        ("FunctionNodeInputColor", "value") => ("color", 4, false),
        ("FunctionNodeInputString", "string") => ("string", 0, false),
        _ => return None,
    })
}

fn input_storage_get(v: Record<'_>, path: &str) -> Option<Value> {
    let (field, count, ints) = input_storage_field(v.string("idname"), path)?;
    let data = v.follow("storage")?;
    Some(match (count, ints) {
        (0, _) => json!(data.string(field)),
        (1, true) => json!(data.int(field)),
        (_, true) => {
            let arr = data.field(field)?;
            json!(
                (0..count)
                    .filter_map(|i| arr.at(i))
                    .map(|v| v.int(""))
                    .collect::<Vec<_>>()
            )
        }
        (3, false) => json!(data.floats::<3>(field)),
        (4, false) => json!(data.floats::<4>(field)),
        _ => return None,
    })
}

fn input_storage_set(e: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    let v = e.value(h)?;
    let Some((field, count, ints)) = input_storage_field(v.string("idname"), path) else {
        return Ok(false);
    };
    let data = v
        .follow("storage")
        .ok_or_else(|| ShimError::missing("missing input node storage"))?;
    let key = Key::data(h.owner(), data.old());
    let bad = || ShimError::value(format!("invalid input node {path}"));
    let old = data.ptr(field);
    let dim = data.field(field).map_or(0, |v| v.bytes().len() / 4);
    e.edit(|edit| match (count, ints) {
        (0, _) => interface::set_text(edit, key, field, value.as_str().ok_or_else(bad)?, old),
        (1, true) => edit.int(
            key,
            field,
            i64::from(
                value
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or_else(bad)?,
            ),
        ),
        (_, true) => {
            let values = value
                .as_array()
                .filter(|a| a.len() == count)
                .ok_or_else(bad)?;
            let dst = edit.field(key, field)?;
            for (chunk, v) in dst.chunks_exact_mut(4).zip(values) {
                chunk.copy_from_slice(
                    &v.as_i64()
                        .and_then(|n| i32::try_from(n).ok())
                        .ok_or_else(bad)?
                        .to_le_bytes(),
                );
            }
            Ok(())
        }
        _ => {
            let values = value
                .as_array()
                .filter(|a| a.len() == count)
                .ok_or_else(bad)?;
            let mut arr = [0.0; 4];
            for (dst, v) in arr.iter_mut().zip(values) {
                *dst = v
                    .as_f64()
                    .map(|n| n as f32)
                    .filter(|n| n.is_finite())
                    .ok_or_else(bad)?;
            }
            edit.floats(key, field, &arr[..dim])
        }
    })?;
    Ok(true)
}

fn socket_default(data: Record<'_>, path: &str) -> Option<Value> {
    let bound = match path {
        "min_value" => "min",
        "max_value" => "max",
        _ => return geometry::value_json(data),
    };
    data.field(bound)?;
    Some(match data.ty() {
        "bNodeSocketValueFloat" | "bNodeSocketValueVector" => json!(data.float(bound)),
        "bNodeSocketValueInt" | "bNodeSocketValueIntVector" => json!(data.int(bound)),
        _ => return None,
    })
}

const GEO_NODE_ASSET_MODIFIER: i64 = 1 << 6;

pub(super) fn get(e: &NativeEngine, h: Handle, path: &str) -> Result<Option<Value>> {
    let v = e.value(h)?;
    let panel = if v.ty() == "bNodeTreeInterfacePanel" {
        Some((v, path))
    } else if v.ty() == "bNodeTree" {
        path.strip_prefix("interface.root_panel.")
            .and_then(|key| v.field("tree_interface.root_panel").map(|panel| (panel, key)))
    } else {
        None
    };
    if let Some((panel, key)) = panel {
        match key {
            "item_type" => return Ok(Some(json!("PANEL"))),
            "name" | "description" => return Ok(Some(json!(panel.string(key)))),
            "identifier" | "persistent_uid" => return Ok(Some(json!(panel.int("identifier")))),
            "default_closed" => return Ok(Some(json!(panel.int("flag") & 1 != 0))),
            "select" => return Ok(Some(json!(panel.int("flag") & (1 << 4) != 0))),
            "position" | "index" if v.ty() == "bNodeTree" => return Ok(Some(json!(-1))),
            _ => {}
        }
    }
    match (v.ty(), path) {
        ("bNodeTree", "is_modifier") if v.string("idname") == "GeometryNodeTree" => {
            Ok(Some(json!(
                v.follow("geometry_node_asset_traits")
                    .is_some_and(|traits| traits.int("flag") & GEO_NODE_ASSET_MODIFIER != 0)
            )))
        }
        ("NodesModifierData", _) => modifier::get(e, h, path),
        ("bNode", "is_active_output") if v.string("idname") == "NodeGroupOutput" => {
            Ok(Some(json!(v.int("flag") & 64 != 0)))
        }
        ("bNode", "value") if v.string("idname") == "FunctionNodeInputMenu" => {
            let socket = e
                .outputs(h)?
                .into_iter()
                .next()
                .ok_or_else(|| ShimError::missing("missing menu output"))?;
            let value = v.follow("storage").map_or(0, |data| data.int("value"));
            Ok(Some(json!(menu_name(value, &menu_options(e, socket)?))))
        }
        ("bNode", _) => {
            if let Some(value) = input_storage_get(v, path) {
                Ok(Some(value))
            } else {
                geometry::get_property(e, h, path)
            }
        }
        ("bNodeTreeInterfaceSocket" | "bNodeTreeInterfacePanel", "item_type") => {
            Ok(Some(json!(if v.ty() == "bNodeTreeInterfaceSocket" {
                "SOCKET"
            } else {
                "PANEL"
            })))
        }
        ("bNodeTreeInterfaceSocket" | "bNodeTreeInterfacePanel", "name" | "description") => {
            Ok(Some(json!(v.string(path))))
        }
        ("bNodeTreeInterfaceSocket", "is_panel_toggle") => Ok(Some(json!(v.int("flag") & (1 << 8) != 0))),
        ("bNodeTreeInterfaceSocket", "identifier" | "socket_type" | "default_attribute_name") => {
            Ok(Some(json!(v.string(path))))
        }
        ("bNodeTreeInterfaceSocket", "bl_socket_idname") => {
            Ok(Some(json!(v.string("socket_type"))))
        }
        ("bNodeTreeInterfaceSocket", "in_out") => Ok(Some(json!(if v.int("flag") & 2 != 0 {
            "OUTPUT"
        } else {
            "INPUT"
        }))),
        ("bNodeTreeInterfaceSocket", "default_value" | "min_value" | "max_value") => {
            let Some(data) = v.follow("socket_data") else {
                return Ok(None);
            };
            if data.ty() == "bNodeSocketValueMenu" && path == "default_value" {
                return Ok(Some(json!(menu_name(
                    data.int("value"),
                    &menu_options(e, h)?
                ))));
            }
            Ok(socket_default(data, path))
        }
        ("bNodeSocket", "label") => {
            let label = v.string("label");
            Ok(Some(json!(if label.is_empty() { v.string("name") } else { label })))
        }
        ("bNodeSocket", "default_value") => {
            let Some(data) = v.follow("default_value") else {
                return Ok(None);
            };
            Ok(match data.ty() {
                "bNodeSocketValueMenu" => {
                    Some(json!(menu_name(data.int("value"), &menu_options(e, h)?)))
                }
                "bNodeSocketValueIntVector" | "bNodeSocketValueRotation" => {
                    geometry::value_json(data)
                }
                _ => None,
            })
        }
        _ => Ok(None),
    }
}

fn write_default(
    e: &mut Edit<'_>,
    key: Key,
    ty: &str,
    path: &str,
    value: &Value,
    size: usize,
) -> Result<()> {
    let field = match path {
        "min_value" => "min",
        "max_value" => "max",
        _ => "value",
    };
    let bad = || ShimError::value(format!("invalid {path} for {ty}"));
    let float = |v: &Value| {
        v.as_f64()
            .map(|n| n as f32)
            .filter(|n| n.is_finite())
            .ok_or_else(bad)
    };
    let int = |v: &Value| {
        v.as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(bad)
    };
    match ty {
        "bNodeSocketValueFloat" => e.floats(key, field, &[float(value)?]),
        "bNodeSocketValueInt" | "bNodeSocketValueMenu" => e.int(key, field, i64::from(int(value)?)),
        "bNodeSocketValueBoolean" => e.int(key, field, i64::from(value.as_bool().ok_or_else(bad)?)),
        "bNodeSocketValueString" => e.string(key, field, value.as_str().ok_or_else(bad)?),
        "bNodeSocketValueVector" if field != "value" => e.floats(key, field, &[float(value)?]),
        "bNodeSocketValueIntVector" if field != "value" => {
            e.int(key, field, i64::from(int(value)?))
        }
        "bNodeSocketValueIntVector" => {
            let dims = if e.value(key)?.int("dimensions") == 2 {
                2
            } else {
                3
            };
            let values = value
                .as_array()
                .filter(|a| a.len() == dims)
                .ok_or_else(bad)?;
            let endian = e.file.header().endian;
            let data = e.field(key, field)?;
            for (chunk, v) in data.chunks_exact_mut(4).zip(values) {
                let v = int(v)?;
                let bytes = match endian {
                    ba_blend::Endian::Little => v.to_le_bytes(),
                    ba_blend::Endian::Big => v.to_be_bytes(),
                };
                chunk.copy_from_slice(&bytes);
            }
            Ok(())
        }
        "bNodeSocketValueVector" | "bNodeSocketValueRGBA" | "bNodeSocketValueRotation" => {
            let dims = if ty == "bNodeSocketValueRGBA" { 4 } else { 3 };
            let values = value
                .as_array()
                .filter(|a| a.len() == dims)
                .ok_or_else(bad)?;
            let mut scalars = [0.; 4];
            for (slot, value) in scalars.iter_mut().zip(values) {
                *slot = float(value)?;
            }
            let field = if ty == "bNodeSocketValueRotation" {
                "value_euler"
            } else {
                "value"
            };
            e.floats(key, field, &scalars[..size / 4])
        }
        _ => Err(bad()),
    }
}

pub(super) fn set(e: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    let v = e.value(h)?;
    if v.ty() == "bNodeTree" && let Some(key) = path.strip_prefix("interface.root_panel.") {
        let prefix = "tree_interface.root_panel";
        match key {
            "name" | "description" => {
                let text = value.as_str().ok_or_else(|| ShimError::value("expected text"))?;
                let field = format!("{prefix}.{key}");
                let old = v.ptr(&field);
                e.edit(|edit| interface::set_text(edit, h.key, &field, text, old))?;
            }
            "default_closed" | "select" => {
                let bit = if key == "default_closed" { 1 } else { 1 << 4 };
                let on = value.as_bool().ok_or_else(|| ShimError::value("expected a boolean"))?;
                let field = "tree_interface.root_panel.flag";
                let flag = v.int(field);
                e.edit(|edit| edit.int(h.key, field, if on { flag | bit } else { flag & !bit }))?;
            }
            "identifier" | "persistent_uid" | "item_type" | "parent" | "position" | "index" | "interface_items" =>
                return Err(ShimError::read_only(path)),
            _ => return Ok(false),
        }
        return Ok(true);
    }
    match (v.ty(), path) {
        ("bNodeTree", "is_modifier") if v.string("idname") == "GeometryNodeTree" => {
            let enable = value
                .as_bool()
                .ok_or_else(|| ShimError::value("expected a boolean"))?;
            let field = "geometry_node_asset_traits";
            let traits = v.follow(field);
            let flag = traits.map_or(0, |data| data.int("flag"));
            let flag = if enable {
                flag | GEO_NODE_ASSET_MODIFIER
            } else {
                flag & !GEO_NODE_ASSET_MODIFIER
            };
            let existing = traits.map(|data| Key::data(h.owner(), data.old()));
            e.edit(|edit| {
                let key = if let Some(key) = existing {
                    key
                } else {
                    let key = edit.add(h.owner(), "GeometryNodeAssetTraits", 1)?;
                    edit.ptr(h.key, field, key.old())?;
                    key
                };
                edit.int(key, "flag", flag)
            })?;
            Ok(true)
        }
        ("NodesModifierData", _) => modifier::set(e, h, path, value),
        ("bNode", "value") if v.string("idname") == "FunctionNodeInputMenu" => {
            let socket = e
                .outputs(h)?
                .into_iter()
                .next()
                .ok_or_else(|| ShimError::missing("missing menu output"))?;
            let token = value
                .as_str()
                .ok_or_else(|| ShimError::value("expected menu identifier"))?;
            let code = NativeEngine::geometry_menu_code(token, &menu_options(e, socket)?)?;
            let storage = Key::data(h.owner(), v.ptr("storage"));
            e.edit(|edit| edit.int(storage, "value", code))?;
            Ok(true)
        }
        ("bNode", _) => {
            if input_storage_set(e, h, path, value)? {
                Ok(true)
            } else {
                geometry::set_property(e, h, path, value)
            }
        }
        (
            "bNodeTreeInterfaceSocket" | "bNodeTreeInterfacePanel",
            "name" | "description" | "default_attribute_name",
        ) if v.field(path).is_some() => {
            let text = value
                .as_str()
                .ok_or_else(|| ShimError::value("expected text"))?;
            if path == "name" && text.len() > 63 {
                return Err(ShimError::value("interface name exceeds 63 bytes"));
            }
            let old = v.ptr(path);
            let tree = e.handle(Key::id(h.owner()))?;
            e.transaction(|e| {
                e.edit(|edit| interface::set_text(edit, h.key, path, text, old))?;
                if path == "name" {
                    e.refresh_geometry_interface(tree)?;
                }
                Ok(true)
            })
        }
        ("bNodeTreeInterfacePanel", "default_closed" | "select") => {
            let bit = if path == "default_closed" { 1 } else { 1 << 4 };
            let next = if value
                .as_bool()
                .ok_or_else(|| ShimError::value("expected boolean"))?
            {
                v.int("flag") | bit
            } else {
                v.int("flag") & !bit
            };
            e.edit(|edit| edit.int(h.key, "flag", next))?;
            Ok(true)
        }
        (
            "bNodeSocket" | "bNodeTreeInterfaceSocket",
            "default_value" | "min_value" | "max_value",
        ) => {
            let is_interface = v.ty() == "bNodeTreeInterfaceSocket";
            let Some(data) = v.follow(if is_interface {
                "socket_data"
            } else {
                "default_value"
            }) else {
                return Ok(false);
            };
            let ty = data.ty().to_owned();
            if !is_interface
                && !matches!(
                    ty.as_str(),
                    "bNodeSocketValueMenu"
                        | "bNodeSocketValueRotation"
                        | "bNodeSocketValueIntVector"
                )
            {
                return Ok(false);
            }
            let converted = if ty == "bNodeSocketValueMenu" {
                let token = value
                    .as_str()
                    .ok_or_else(|| ShimError::value("expected a menu identifier"))?;
                json!(NativeEngine::geometry_menu_code(
                    token,
                    &menu_options(e, h)?
                )?)
            } else {
                value.clone()
            };
            let data_key = Key::data(h.owner(), data.old());
            let field = if ty == "bNodeSocketValueRotation" {
                "value_euler"
            } else {
                "value"
            };
            let size = data.field(field).map_or(0, |v| v.bytes().len());
            e.edit(|edit| write_default(edit, data_key, &ty, path, &converted, size))?;
            Ok(true)
        }
        ("bNodeSocket", "name" | "enabled" | "hide_value")
            if v.string("idname") == "NodeSocketVirtual" =>
        {
            Err(ShimError::read_only(format!("virtual socket {path} is regenerated by Blender")))
        }
        ("bNodeSocket", "type" | "label" | "is_multi_input" | "is_linked" | "is_output")
        | (
            "bNodeTreeInterfaceSocket",
            "identifier" | "socket_type" | "bl_socket_idname" | "in_out" | "item_type" | "is_panel_toggle",
        )
        | ("bNodeTreeInterfacePanel", "identifier" | "persistent_uid" | "item_type") => Err(ShimError::read_only(path)),
        _ => Ok(false),
    }
}

type Menu = Vec<(String, i64)>;

fn node_menu(node: Record<'_>, id: &str) -> Menu {
    let idname = node.string("idname");
    if idname == "GeometryNodeMenuSwitch" && id == "Menu" {
        return dynamic::enum_items(node);
    }
    if idname.starts_with("CompositorNode") {
        return super::render::compositor::menu_items(idname, id)
            .into_iter()
            .flatten()
            .map(|&(name, code)| (name.to_owned(), i64::from(code)))
            .collect();
    }
    geometry::menu_items(idname, id)
        .into_iter()
        .flatten()
        .map(|(name, code)| (name.clone(), *code))
        .collect()
}

#[derive(Default)]
struct SocketMenuGraph {
    owners: FxHashMap<u64, u64>,
    links: FxHashMap<u64, Vec<u64>>,
}

#[derive(Default)]
pub(in crate::dom) struct SocketMenuGraphs {
    generation: u64,
    trees: FxHashMap<u64, Arc<SocketMenuGraph>>,
}

fn socket_menu_graph(engine: &NativeEngine, tree: Record<'_>) -> Arc<SocketMenuGraph> {
    let mut graphs = engine.socket_menu_graphs.lock().unwrap_or_else(|e| e.into_inner());
    let generation = engine.doc_generation();
    if graphs.generation != generation {
        graphs.generation = generation;
        graphs.trees.clear();
    }
    Arc::clone(graphs.trees.entry(tree.old()).or_insert_with(|| {
        let mut graph = SocketMenuGraph::default();
        for node in tree.list("nodes") {
            for socket in node.list("inputs").chain(node.list("outputs")) {
                graph.owners.entry(socket.old()).or_insert(node.old());
            }
        }
        for link in tree.list("links") {
            let a = link.ptr("fromsock");
            let b = link.ptr("tosock");
            if a == 0 || b == 0 { continue; }
            graph.links.entry(a).or_default().push(b);
            if b != a { graph.links.entry(b).or_default().push(a); }
        }
        Arc::new(graph)
    }))
}

fn graph_menu(engine: &NativeEngine, tree: Record<'_>, graph: &SocketMenuGraph, socket: Record<'_>,
              seen: &mut HashSet<(u64, u64)>) -> Menu {
    if !seen.insert((tree.old(), socket.old())) {
        return Vec::new();
    }
    let identifier = socket.string("identifier");
    if let Some(node) = graph.owners.get(&socket.old()).and_then(|old| tree.get(*old)) {
        let options = node_menu(node, identifier);
        if !options.is_empty() {
            return options;
        }
        if node.string("idname") == "GeometryNodeGroup" {
            if let Some(child) = node.follow("id") {
                let options = interface_menu(engine, child, identifier, seen);
                if !options.is_empty() {
                    return options;
                }
            }
        }
    }
    for old in graph.links.get(&socket.old()).into_iter().flatten() {
        if let Some(other) = tree.get(*old) {
            let choices = graph_menu(engine, tree, graph, other, seen);
            if !choices.is_empty() { return choices; }
        }
    }
    Vec::new()
}

fn interface_menu(engine: &NativeEngine, tree: Record<'_>, id: &str, seen: &mut HashSet<(u64, u64)>) -> Menu {
    let mut graph = None;
    for node in tree.list("nodes") {
        let group = match node.string("idname") {
            "NodeGroupInput" => "outputs",
            "NodeGroupOutput" => "inputs",
            _ => continue,
        };
        if let Some(s) = node.list(group).find(|s| s.string("identifier") == id) {
            let graph = graph.get_or_insert_with(|| socket_menu_graph(engine, tree));
            let choices = graph_menu(engine, tree, graph, s, seen);
            if !choices.is_empty() {
                return choices;
            }
        }
    }
    Vec::new()
}

fn menu_options(e: &NativeEngine, h: Handle) -> Result<Menu> {
    let v = e.value(h)?;
    let owner = e.handle(Key::id(h.owner()))?;
    let mut seen = HashSet::new();
    if v.ty() == "bNodeTreeInterfaceSocket" {
        return e.geometry_tree_menu_items(e.value(owner)?, v.string("identifier"));
    }
    let own = e.value(owner)?;
    let tree = if own.ty() == "bNodeTree" {
        own
    } else {
        own.follow("nodetree")
            .ok_or_else(|| ShimError::missing("missing socket tree"))?
    };
    let graph = socket_menu_graph(e, tree);
    Ok(graph_menu(e, tree, &graph, v, &mut seen))
}

fn menu_name(code: i64, options: &Menu) -> &str {
    options
        .iter()
        .find(|(_, i)| *i == code)
        .map_or("", |(name, _)| name)
}

impl NativeEngine {
    pub(in crate::dom) fn geometry_menu_code(token: &str, options: &Menu) -> Result<i64> {
        if options.is_empty() {
            return Err(ShimError::value("menu socket has no enum definition"));
        }
        options
            .iter()
            .find(|(name, _)| name == token)
            .map(|(_, code)| *code)
            .ok_or_else(|| {
                ShimError::value(format!(
                    "invalid menu identifier {token:?}; expected one of {}",
                    options
                        .iter()
                        .map(|(name, _)| name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })
    }

    pub(in crate::dom) fn geometry_menu_name(code: i64, options: &Menu) -> &str {
        menu_name(code, options)
    }

    pub(in crate::dom) fn geometry_tree_menu_items(
        &self,
        tree: Record<'_>,
        id: &str,
    ) -> Result<Menu> {
        Ok(interface_menu(self, tree, id, &mut HashSet::new()))
    }
}

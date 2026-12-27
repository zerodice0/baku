//! Socket item arrays and paired zones use Blender's native storage records.

use super::interface::simple_socket;
use super::{SocketDecl, field_layout, node_tree, refresh_declaration};
use crate::dom::{Edit, Handle, Key, NativeEngine, Result, ShimError, generated_rna::store};
use ba_blend::Value as Record;
use serde_json::{Value, json};

#[path = "simzone_items.rs"]
mod simzone_items;

struct Family {
    array: &'static str,
    count: &'static str,
    active: Option<&'static str>,
    next: &'static str,
    row: &'static str,
    code: Option<&'static str>,
}

fn family(idname: &str, key: &str) -> Option<Family> {
    let default_next = "next_identifier";
    let (array, count, active, next, row, code) = match (idname, key) {
        ("GeometryNodeMenuSwitch", "enum_items") => (
            "enum_definition.items_array",
            "enum_definition.items_num",
            Some("enum_definition.active_index"),
            "enum_definition.next_identifier",
            "NodeEnumItem",
            None,
        ),
        ("GeometryNodeIndexSwitch", "index_switch_items") => (
            "items",
            "items_num",
            None,
            default_next,
            "IndexSwitchItem",
            None,
        ),
        ("GeometryNodeCombineList", "combine_list_items") => (
            "items", "items_num", None, default_next, "CombineListItem", None,
        ),
        ("GeometryNodeClosureToList", "list_items") => (
            "items", "items_num", Some("active_index"), default_next,
            "GeometryNodeClosureToListItem", Some("socket_type"),
        ),
        ("GeometryNodeFieldToList", "list_items") => (
            "items", "items_num", Some("active_index"), default_next,
            "GeometryNodeFieldToListItem", Some("socket_type"),
        ),
        ("ShaderNodeRaycast", "sample_attribute_items") => (
            "sample_attribute_items", "sample_attribute_items_num", Some("active_index"), default_next,
            "NodeRaycastSampleAttributeItem", Some("data_type"),
        ),
        ("GeometryNodeFieldToGrid", "grid_items") => (
            "items", "items_num", Some("active_index"), default_next,
            "GeometryNodeFieldToGridItem", Some("data_type"),
        ),
        ("GeometryNodeViewer", "viewer_items") => (
            "items", "items_num", Some("active_index"), default_next,
            "NodeGeometryViewerItem", Some("socket_type"),
        ),
        ("GeometryNodeRasterizePoints", "rasterize_items") => (
            "items", "items_num", Some("active_index"), default_next,
            "NodeGeometryRasterizePointsItem", Some("type"),
        ),
        ("GeometryNodeBake", "bake_items") => (
            "items",
            "items_num",
            Some("active_index"),
            default_next,
            "NodeGeometryBakeItem",
            Some("socket_type"),
        ),
        ("GeometryNodeCaptureAttribute", "capture_items") => (
            "capture_items",
            "capture_items_num",
            Some("active_index"),
            default_next,
            "NodeGeometryAttributeCaptureItem",
            Some("data_type"),
        ),
        ("GeometryNodeRepeatOutput", "repeat_items") => (
            "items",
            "items_num",
            Some("active_index"),
            default_next,
            "NodeRepeatItem",
            Some("socket_type"),
        ),
        ("GeometryNodeSimulationOutput", "state_items") => (
            "items",
            "items_num",
            Some("active_index"),
            default_next,
            "NodeSimulationItem",
            Some("socket_type"),
        ),
        ("GeometryNodeForeachGeometryElementOutput", "input_items") => (
            "input_items.items",
            "input_items.items_num",
            Some("input_items.active_index"),
            "generation_items.next_identifier",
            "NodeForeachGeometryElementInputItem",
            Some("socket_type"),
        ),
        ("GeometryNodeForeachGeometryElementOutput", "main_items") => (
            "main_items.items",
            "main_items.items_num",
            Some("main_items.active_index"),
            "generation_items.next_identifier",
            "NodeForeachGeometryElementMainItem",
            Some("socket_type"),
        ),
        ("GeometryNodeForeachGeometryElementOutput", "generation_items") => (
            "generation_items.items",
            "generation_items.items_num",
            Some("generation_items.active_index"),
            "generation_items.next_identifier",
            "NodeForeachGeometryElementGenerationItem",
            Some("socket_type"),
        ),
        ("NodeClosureOutput" | "NodeEvaluateClosure", "input_items" | "output_items") => {
            let row = match (idname, key) {
                ("NodeClosureOutput", "input_items") => "NodeClosureInputItem",
                ("NodeClosureOutput", _) => "NodeClosureOutputItem",
                ("NodeEvaluateClosure", "input_items") => "NodeEvaluateClosureInputItem",
                _ => "NodeEvaluateClosureOutputItem",
            };
            if key == "input_items" {
                (
                    "input_items.items",
                    "input_items.items_num",
                    Some("input_items.active_index"),
                    "input_items.next_identifier",
                    row,
                    Some("socket_type"),
                )
            } else {
                (
                    "output_items.items",
                    "output_items.items_num",
                    Some("output_items.active_index"),
                    "output_items.next_identifier",
                    row,
                    Some("socket_type"),
                )
            }
        }
        ("CompositorNodeOutputFile", "file_output_items") => (
            "items",
            "items_count",
            Some("active_input"),
            "",
            "NodeCompositorFileOutputItem",
            Some("socket_type"),
        ),
        ("FunctionNodeFormatString", "format_items")
        | ("NodeCombineBundle" | "NodeSeparateBundle", "bundle_items") => (
            "items",
            "items_num",
            Some("active_index"),
            default_next,
            match idname {
                "FunctionNodeFormatString" => "NodeFunctionFormatStringItem",
                "NodeCombineBundle" => "NodeCombineBundleItem",
                _ => "NodeSeparateBundleItem",
            },
            Some("socket_type"),
        ),
        _ => return None,
    };
    Some(Family {
        array,
        count,
        active,
        next,
        row,
        code,
    })
}

pub(in crate::dom) fn item_code(ty: &str) -> Option<(i16, &'static str)> {
    Some(match ty {
        "FLOAT" => (0, "NodeSocketFloat"),
        "VECTOR" => (1, "NodeSocketVector"),
        "RGBA" => (2, "NodeSocketColor"),
        "SHADER" => (3, "NodeSocketShader"),
        "BOOLEAN" => (4, "NodeSocketBool"),
        "INT" => (6, "NodeSocketInt"),
        "STRING" => (7, "NodeSocketString"),
        "OBJECT" => (8, "NodeSocketObject"),
        "IMAGE" => (9, "NodeSocketImage"),
        "GEOMETRY" => (10, "NodeSocketGeometry"),
        "COLLECTION" => (11, "NodeSocketCollection"),
        "TEXTURE" => (12, "NodeSocketTexture"),
        "MATERIAL" => (13, "NodeSocketMaterial"),
        "ROTATION" => (14, "NodeSocketRotation"),
        "MENU" => (15, "NodeSocketMenu"),
        "MATRIX" => (16, "NodeSocketMatrix"),
        "BUNDLE" => (17, "NodeSocketBundle"),
        "CLOSURE" => (18, "NodeSocketClosure"),
        "FONT" => (19, "NodeSocketFont"),
        "SCENE" => (20, "NodeSocketScene"),
        "TEXT" => (21, "NodeSocketText"),
        "MASK" => (22, "NodeSocketMask"),
        "SOUND" => (23, "NodeSocketSound"),
        "INT_VECTOR" => (24, "NodeSocketIntVector3D"),
        _ => return None,
    })
}

const SOCKET_NAMES: &[&str] = &[
    "FLOAT",
    "VECTOR",
    "RGBA",
    "SHADER",
    "BOOLEAN",
    "",
    "INT",
    "STRING",
    "OBJECT",
    "IMAGE",
    "GEOMETRY",
    "COLLECTION",
    "TEXTURE",
    "MATERIAL",
    "ROTATION",
    "MENU",
    "MATRIX",
    "BUNDLE",
    "CLOSURE",
    "FONT",
    "SCENE",
    "TEXT",
    "MASK",
    "SOUND",
    "INT_VECTOR",
];

fn capture_type(name: &str) -> Option<(i64, &'static str)> {
    Some(match name {
        "FLOAT" => (10, "NodeSocketFloat"),
        "INT" => (11, "NodeSocketInt"),
        "VECTOR" | "FLOAT_VECTOR" => (48, "NodeSocketVector"),
        "RGBA" | "FLOAT_COLOR" => (47, "NodeSocketColor"),
        "BOOLEAN" => (50, "NodeSocketBool"),
        "ROTATION" | "QUATERNION" => (52, "NodeSocketRotation"),
        "MATRIX" | "FLOAT4X4" => (20, "NodeSocketMatrix"),
        _ => return None,
    })
}

fn capture_socket(code: i64) -> Option<(&'static str, &'static str)> {
    Some(match code {
        10 => ("FLOAT", "NodeSocketFloat"),
        11 => ("INT", "NodeSocketInt"),
        48 => ("FLOAT_VECTOR", "NodeSocketVector"),
        47 => ("FLOAT_COLOR", "NodeSocketColor"),
        50 => ("BOOLEAN", "NodeSocketBool"),
        52 => ("QUATERNION", "NodeSocketRotation"),
        20 => ("FLOAT4X4", "NodeSocketMatrix"),
        _ => return None,
    })
}

fn item_value(spec: &Family, ty: &str, tree: &str) -> Result<i64> {
    let code = match spec.code {
        Some("data_type") if matches!(spec.row, "NodeGeometryAttributeCaptureItem" | "NodeRaycastSampleAttributeItem") =>
            capture_type(ty).map(|(code, _)| code),
        Some("type") => match ty {
            "FLOAT" | "SCALAR" => Some(0),
            "VECTOR" => Some(1),
            _ => None,
        },
        Some(_) => item_code(ty).map(|(code, _)| i64::from(code)),
        None => Some(0),
    }
    .ok_or_else(|| ShimError::value(format!("invalid socket item type {ty:?}")))?;
    let supported = match spec.row {
        "NodeSimulationItem" | "NodeGeometryBakeItem" => simzone_items::supports(code),
        "NodeFunctionFormatStringItem" => matches!(code, 0 | 6 | 7),
        "NodeCompositorFileOutputItem" => matches!(code, 0..=2),
        "GeometryNodeFieldToGridItem" => matches!(code, 0 | 1 | 4 | 6),
        "GeometryNodeFieldToListItem" => matches!(code, 0 | 1 | 2 | 4 | 6 | 7 | 14 | 15 | 16),
        "NodeRaycastSampleAttributeItem" => matches!(code, 10 | 47 | 48),
        "NodeCombineBundleItem"
        | "NodeSeparateBundleItem"
        | "NodeClosureInputItem"
        | "NodeClosureOutputItem"
        | "NodeEvaluateClosureInputItem"
        | "NodeEvaluateClosureOutputItem"
        | "NodeGeometryViewerItem"
        | "GeometryNodeClosureToListItem"
        | "NodeRepeatItem" => {
            let idname = item_code(ty).map(|(_, idname)| idname).unwrap_or_default();
            crate::dom::generated_rna::stock_socket_type(tree, idname)
        }
        "NodeForeachGeometryElementInputItem" => matches!(code, 0 | 1 | 2 | 4 | 6 | 14 | 15 | 16),
        "NodeForeachGeometryElementMainItem" => matches!(code, 0 | 1 | 2 | 4 | 6 | 14 | 16),
        "NodeForeachGeometryElementGenerationItem" => {
            matches!(code, 0 | 1 | 2 | 4 | 6 | 10 | 14 | 16)
        }
        _ => true,
    };
    if !supported {
        return Err(ShimError::value(format!(
            "invalid socket type {ty:?} for {}",
            spec.row
        )));
    }
    Ok(code)
}

fn item_name<'a>(
    spec: &Family,
    siblings: impl Iterator<Item = Record<'a>>,
    name: &str,
    code: i64,
) -> String {
    let names = siblings.map(|r| r.string("name")).collect::<Vec<_>>();
    let label = if matches!(spec.row, "NodeGeometryAttributeCaptureItem" | "NodeRaycastSampleAttributeItem") {
        capture_socket(code).and_then(|(_, socket)| {
            SOCKET_NAMES
                .iter()
                .position(|name| item_code(name).is_some_and(|(_, s)| s == socket))
        })
    } else {
        usize::try_from(code).ok()
    };
    let base = if name.is_empty() && spec.row != "NodeCompositorFileOutputItem" {
        if matches!(spec.code, None | Some("type")) {
            "Item"
        } else {
            const LABELS: &[&str] = &[
                "Float",
                "Vector",
                "Color",
                "Shader",
                "Boolean",
                "",
                "Integer",
                "String",
                "Object",
                "Image",
                "Geometry",
                "Collection",
                "Texture",
                "Material",
                "Rotation",
                "Menu",
                "Matrix",
                "Bundle",
                "Closure",
                "Font",
                "",
                "",
                "Mask",
                "Sound",
                "Integer Vector",
            ];
            label.and_then(|i| LABELS.get(i)).copied().unwrap_or("Item")
        }
    } else {
        name
    };
    let sanitized;
    let (base, separator) = if spec.row == "NodeCompositorFileOutputItem" {
        let base = &base[..base.floor_char_boundary(base.len().min(1023))];
        let mut safe = base.replace(
            |c: char| c.is_ascii_control() || ":*?\"<>|".contains(c),
            "_",
        );
        let mut start = 0;
        while start < safe.len() {
            let end = safe[start..]
                .find(['/', '\\'])
                .map_or(safe.len(), |i| start + i);
            if start < end && safe[start..end].bytes().all(|b| b == b'.') {
                safe.replace_range(start..start + 1, "_");
            }
            start = end + 1;
        }
        sanitized = safe;
        (sanitized.as_str(), '_')
    } else if spec.row == "NodeFunctionFormatStringItem" {
        let mut value = String::with_capacity(base.len() + 1);
        if base.as_bytes().first().is_some_and(|&b| !b.is_ascii_alphabetic() && b != b'_') {
            value.push('_');
        }
        for c in base.chars() {
            if c.is_ascii_alphanumeric() || c == '_' {
                value.push(c);
            } else if matches!(c, '-' | '.' | ' ' | '\t') {
                value.push('_');
            }
        }
        sanitized = value;
        (sanitized.as_str(), '_')
    } else if matches!(spec.row, "NodeCombineBundleItem" | "NodeSeparateBundleItem") {
        (base, '_')
    } else {
        (base, '.')
    };
    if !names.contains(&base) {
        return base.to_owned();
    }
    let stem = base
        .rsplit_once(separator)
        .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
        .map_or(base, |(prefix, _)| prefix);
    (1..)
        .map(|i| format!("{stem}{separator}{i:03}"))
        .find(|candidate| !names.contains(&candidate.as_str()))
        .unwrap()
}

fn rows<'a>(storage: Record<'a>, spec: &Family) -> impl Iterator<Item = Record<'a>> {
    storage
        .array(spec.array)
        .take(storage.int(spec.count).max(0) as usize)
}

fn storage(node: Record<'_>) -> Result<Record<'_>> {
    node.follow("storage")
        .ok_or_else(|| ShimError::missing("missing dynamic node storage"))
}

fn family_data<'a>(node: Record<'a>, key: &str) -> Result<(Family, Record<'a>)> {
    let spec = family(node.string("idname"), key)
        .ok_or_else(|| ShimError::missing(format!("unknown socket item collection {key}")))?;
    Ok((spec, storage(node)?))
}

fn row_json(row: Record<'_>, spec: &Family) -> Value {
    let mut item = json!({"identifier":row.int("identifier")});
    if row.field("name").is_some() {
        item["name"] = json!(row.string("name"));
    }
    if spec.row == "NodeCompositorFileOutputItem" {
        item["vector_socket_dimensions"] = json!(row.int("vector_socket_dimensions"));
        item["override_node_format"] = json!(row.int("override_node_format") != 0);
        item["save_as_render"] = json!(row.int("save_as_render") != 0);
    }
    if spec.row == "NodeGeometryBakeItem" {
        item["is_attribute"] = json!(row.int("flag") & 1 != 0);
    }
    if matches!(spec.row, "NodeSimulationItem" | "NodeGeometryBakeItem") {
        item["attribute_domain"] = json!(
            simzone_items::DOMAINS
                .get(row.int("attribute_domain") as usize)
                .copied()
                .unwrap_or("POINT")
        );
    }
    if spec.row == "NodeForeachGeometryElementGenerationItem" {
        item["domain"] = json!(
            simzone_items::DOMAINS
                .get(row.int("domain") as usize)
                .copied()
        );
    }
    if row.field("structure_type").is_some() {
        item["structure_type"] = json!(
            simzone_items::STRUCTURES
                .get(row.int("structure_type") as usize)
                .copied()
        );
    }
    match spec.code {
        Some("data_type") if matches!(spec.row, "NodeGeometryAttributeCaptureItem" | "NodeRaycastSampleAttributeItem") => {
            item["data_type"] = json!(capture_socket(row.int("data_type")).map_or("", |(ty, _)| ty))
        }
        Some("type") => item["type"] = json!(if row.int("type") == 1 { "VECTOR" } else { "SCALAR" }),
        Some(code) => {
            if spec.row == "NodeGeometryViewerItem" {
                item["auto_remove"] = json!(row.int("flag") & 1 != 0);
            }
            item["socket_type"] = json!(
                SOCKET_NAMES
                    .get(row.int(code) as usize)
                    .copied()
                    .unwrap_or("")
            )
        }
        None if spec.row == "NodeEnumItem" => {
            item["description"] = json!(row.string("description"))
        }
        _ => {}
    }
    item
}

pub(in crate::dom) fn enum_items(node: Record<'_>) -> Vec<(String, i64)> {
    let Ok((spec, storage)) = family_data(node, "enum_items") else {
        return Vec::new();
    };
    rows(storage, &spec)
        .map(|r| (r.string("name").to_owned(), r.int("identifier")))
        .collect()
}

fn insert_before(
    group: &mut Vec<SocketDecl>,
    before: &str,
    sockets: impl IntoIterator<Item = SocketDecl>,
) {
    let index = group
        .iter()
        .position(|s| s.identifier == before)
        .unwrap_or(group.len());
    group.splice(index..index, sockets);
}

fn mirrored_items(
    storage: Record<'_>,
    spec: &Family,
    prefix: &str,
    input: bool,
) -> Result<Vec<SocketDecl>> {
    rows(storage, spec)
        .map(|r| {
            let id = r.int("identifier");
            let ty = if spec.row == "NodeGeometryAttributeCaptureItem" {
                capture_socket(r.int("data_type")).map(|(_, s)| s)
            } else {
                SOCKET_NAMES
                    .get(r.int(spec.code.unwrap_or("socket_type")) as usize)
                    .and_then(|name| item_code(name))
                    .map(|(_, s)| s)
            }
            .ok_or_else(|| ShimError::unsupported("unsupported dynamic socket item type"))?;
            let id = if spec.row == "NodeGeometryViewerItem" && id == 0 && ty == "NodeSocketGeometry" {
                "Geometry".to_owned()
            } else if spec.row == "NodeGeometryViewerItem" && id == 1 && ty != "NodeSocketGeometry" {
                "Value".to_owned()
            } else if prefix == "Value" || prefix == "Attribute" {
                if id == 0 {
                    prefix.to_owned()
                } else {
                    format!("{prefix}_{id}")
                }
            } else {
                format!("{prefix}_{id}")
            };
            let ty = if spec.row == "NodeCompositorFileOutputItem" && ty == "NodeSocketVector" {
                match r.int("vector_socket_dimensions") {
                    2 => "NodeSocketVector2D",
                    4 => "NodeSocketVector4D",
                    _ => ty,
                }
            } else {
                ty
            };
            simple_socket(ty, &id, r.string("name"), input)
        })
        .collect()
}

pub(in crate::dom) fn expand_layout(
    e: &NativeEngine,
    node: Handle,
    inputs: &mut Vec<SocketDecl>,
    outputs: &mut Vec<SocketDecl>,
) -> Result<()> {
    let v = e.value(node)?;
    let name = v.string("idname");
    match name {
        "GeometryNodeClosureToList" | "GeometryNodeFieldToList" | "GeometryNodeFieldToGrid" | "GeometryNodeViewer" | "GeometryNodeRasterizePoints" => {
            let (key, input, output) = match name {
                "GeometryNodeClosureToList" => ("list_items", None, Some("List")),
                "GeometryNodeFieldToList" => ("list_items", Some("Field"), Some("List")),
                "GeometryNodeFieldToGrid" => ("grid_items", Some("Field"), Some("Grid")),
                "GeometryNodeViewer" => ("viewer_items", Some("Item"), None),
                _ => ("rasterize_items", Some("Item"), Some("Item")),
            };
            let (spec, storage) = family_data(v,key)?;
            for (sockets,is_input,prefix) in [(inputs,true,input),(outputs,false,output)] {
                if let Some(prefix) = prefix {
                    sockets.retain(|s| !(s.identifier.strip_prefix(prefix).is_some_and(|s| s.starts_with('_'))
                        || name == "GeometryNodeViewer" && matches!(s.identifier.as_str(),"Geometry"|"Value")));
                    insert_before(sockets,"__extend__",mirrored_items(storage,&spec,prefix,is_input)?);
                }
            }
        }
        "ShaderNodeRaycast" => {
            let (spec, storage) = family_data(v, "sample_attribute_items")?;
            inputs.retain(|s| !s.identifier.starts_with("Value_"));
            outputs.retain(|s| !s.identifier.starts_with("Attribute_"));
            let mut ins = Vec::new();
            let mut outs = Vec::new();
            for row in rows(storage, &spec) {
                let id = row.int("identifier");
                let name = row.string("name");
                let (_, ty) = capture_socket(row.int("data_type"))
                    .ok_or_else(|| ShimError::value("unsupported Raycast attribute socket type"))?;
                ins.push(simple_socket("NodeSocketString", &format!("Value_{id}"), name, true)?);
                outs.push(simple_socket(ty, &format!("Attribute_{id}"), name, false)?);
                if ty == "NodeSocketColor" {
                    outs.push(simple_socket("NodeSocketFloat", &format!("Attribute_{id}_Alpha"), &format!("{name} Alpha"), false)?);
                }
            }
            insert_before(inputs, "__extend__", ins);
            insert_before(outputs, "__extend__", outs);
        }
        "GeometryNodeCombineList" => {
            let (spec, storage) = family_data(v,"combine_list_items")?;
            let socket = SOCKET_NAMES.get(storage.int("data_type") as usize)
                .and_then(|ty| item_code(ty)).map(|(_,s)| s)
                .ok_or_else(|| ShimError::value("unsupported Combine List socket type"))?;
            inputs.retain(|s| !s.identifier.starts_with("Item_"));
            let items = rows(storage,&spec).enumerate()
                .map(|(i,r)| simple_socket(socket,&format!("Item_{}",r.int("identifier")),&i.to_string(),true))
                .collect::<Result<Vec<_>>>()?;
            insert_before(inputs,"__extend__",items);
            if let Some(out) = outputs.iter_mut().find(|s| s.identifier == "List" && s.idname != socket) {
                *out = simple_socket(socket,"List","List",false)?;
            }
        }
        "GeometryNodeIndexSwitch" | "GeometryNodeMenuSwitch" => {
            let menu = name == "GeometryNodeMenuSwitch";
            let (spec, storage) = family_data(
                v,
                if menu {
                    "enum_items"
                } else {
                    "index_switch_items"
                },
            )?;
            let ty = storage.int("data_type");
            let idname = SOCKET_NAMES
                .get(ty as usize)
                .and_then(|n| item_code(n))
                .map(|(_, ty)| ty)
                .ok_or_else(|| ShimError::value("unsupported switch socket type"))?;
            let template = inputs
                .iter()
                .find(|s| s.identifier == "Item_0" && i64::from(s.code) == ty)
                .cloned()
                .map_or_else(|| simple_socket(idname, "Item_0", "", true), Ok)?;
            if let Some(output) = outputs
                .iter_mut()
                .find(|s| s.identifier == "Output" && i64::from(s.code) != ty)
            {
                *output = simple_socket(idname, "Output", &output.name, false)?;
            }
            inputs.retain(|s| !s.identifier.starts_with("Item_"));
            outputs.retain(|s| !s.identifier.starts_with("Item_"));
            let mut in_items = Vec::new();
            for (i, row) in rows(storage, &spec).enumerate() {
                let identifier = format!("Item_{}", row.int("identifier"));
                let label = if menu {
                    row.string("name").to_owned()
                } else {
                    i.to_string()
                };
                let mut d = template.clone();
                d.identifier.clone_from(&identifier);
                d.name.clone_from(&label);
                in_items.push(d);
                if menu {
                    outputs.push(simple_socket("NodeSocketBool", &identifier, &label, false)?);
                }
            }
            insert_before(inputs, "__extend__", in_items);
        }
        "GeometryNodeRepeatOutput"
        | "GeometryNodeSimulationOutput"
        | "GeometryNodeBake"
        | "GeometryNodeCaptureAttribute" => {
            let (key, ip, op) = match name {
                "GeometryNodeRepeatOutput" => ("repeat_items", "Item", "Item"),
                "GeometryNodeSimulationOutput" => ("state_items", "Item", "Item"),
                "GeometryNodeBake" => ("bake_items", "Item", "Item"),
                _ => ("capture_items", "Value", "Attribute"),
            };
            let (spec, storage) = family_data(v, key)?;
            inputs.retain(|s| !s.identifier.starts_with(ip));
            outputs.retain(|s| !s.identifier.starts_with(op));
            insert_before(
                inputs,
                "__extend__",
                mirrored_items(storage, &spec, ip, true)?,
            );
            insert_before(
                outputs,
                "__extend__",
                mirrored_items(storage, &spec, op, false)?,
            );
        }
        "GeometryNodeForeachGeometryElementOutput" => {
            for (key, prefix, extend) in [
                ("main_items", "Main", "__extend__main"),
                ("generation_items", "Generation", "__extend__generation"),
            ] {
                let (spec, storage) = family_data(v, key)?;
                inputs.retain(|s| !s.identifier.starts_with(prefix));
                outputs.retain(|s| !s.identifier.starts_with(prefix));
                insert_before(
                    inputs,
                    extend,
                    mirrored_items(storage, &spec, prefix, true)?,
                );
                insert_before(
                    outputs,
                    extend,
                    mirrored_items(storage, &spec, prefix, false)?,
                );
            }
        }
        "FunctionNodeFormatString" | "NodeCombineBundle" | "CompositorNodeOutputFile" => {
            let key = match name {
                "FunctionNodeFormatString" => "format_items",
                "NodeCombineBundle" => "bundle_items",
                _ => "file_output_items",
            };
            let (spec, storage) = family_data(v, key)?;
            inputs.retain(|s| !s.identifier.starts_with("Item_"));
            insert_before(
                inputs,
                "__extend__",
                mirrored_items(storage, &spec, "Item", true)?,
            );
        }
        "NodeSeparateBundle" => {
            let (spec, storage) = family_data(v, "bundle_items")?;
            outputs.retain(|s| !s.identifier.starts_with("Item_"));
            insert_before(
                outputs,
                "__extend__",
                mirrored_items(storage, &spec, "Item", false)?,
            );
        }
        "NodeClosureOutput" | "NodeEvaluateClosure" => {
            let (spec, storage) = family_data(
                v,
                if name == "NodeClosureOutput" {
                    "output_items"
                } else {
                    "input_items"
                },
            )?;
            inputs.retain(|s| !s.identifier.starts_with("Item_"));
            insert_before(
                inputs,
                "__extend__",
                mirrored_items(storage, &spec, "Item", true)?,
            );
            if name == "NodeEvaluateClosure" {
                let (spec, storage) = family_data(v, "output_items")?;
                outputs.retain(|s| !s.identifier.starts_with("Item_"));
                insert_before(
                    outputs,
                    "__extend__",
                    mirrored_items(storage, &spec, "Item", false)?,
                );
            }
        }
        "NodeClosureInput" => {
            if let Some(paired) = e.geometry_paired_output(node)? {
                let (spec, storage) = family_data(e.value(paired)?, "input_items")?;
                outputs.retain(|s| !s.identifier.starts_with("Item_"));
                insert_before(
                    outputs,
                    "__extend__",
                    mirrored_items(storage, &spec, "Item", false)?,
                );
            }
        }
        "GeometryNodeRepeatInput"
        | "GeometryNodeSimulationInput"
        | "GeometryNodeForeachGeometryElementInput" => {
            let paired_id = storage(v)?.int("output_node_id");
            if paired_id == 0 {
                return Ok(());
            }
            let tree = node_tree(e, node)?;
            let out = e
                .value(tree)?
                .list("nodes")
                .find(|n| n.int("identifier") == paired_id)
                .ok_or_else(|| ShimError::missing("missing paired zone output"))?;
            let (key, prefix) = match name {
                "GeometryNodeRepeatInput" => ("repeat_items", "Item"),
                "GeometryNodeSimulationInput" => ("state_items", "Item"),
                _ => ("input_items", "Input"),
            };
            let (spec, storage) = family_data(out, key)?;
            if name == "GeometryNodeSimulationInput" {
                inputs.push(simple_socket("NodeSocketVirtual", "__extend__", "", true)?);
                outputs.push(simple_socket("NodeSocketVirtual", "__extend__", "", false)?);
            } else if name == "GeometryNodeForeachGeometryElementInput" {
                if let Some(element) = outputs.iter_mut().find(|s| s.identifier == "Element") {
                    element.flag &= !super::SOCK_UNAVAILABLE;
                }
            }
            insert_before(
                inputs,
                "__extend__",
                mirrored_items(storage, &spec, prefix, true)?,
            );
            insert_before(
                outputs,
                "__extend__",
                mirrored_items(storage, &spec, prefix, false)?,
            );
        }
        _ => {}
    }
    Ok(())
}

fn warn_item_evaluation(engine: &mut NativeEngine, node: Handle, key: &str) -> Result<()> {
    let family = engine.value(node)?.string("idname");
    if matches!(
        family,
        "FunctionNodeFormatString"
            | "NodeCombineBundle"
            | "NodeSeparateBundle"
            | "NodeClosureOutput"
            | "NodeEvaluateClosure"
            | "CompositorNodeOutputFile"
    ) {
        engine.warn_node_authoring(node, key)?;
    }
    Ok(())
}

fn paired_output_type(input: &str) -> Option<&'static str> {
    Some(match input {
        "GeometryNodeRepeatInput" => "GeometryNodeRepeatOutput",
        "GeometryNodeSimulationInput" => "GeometryNodeSimulationOutput",
        "GeometryNodeForeachGeometryElementInput" => "GeometryNodeForeachGeometryElementOutput",
        "NodeClosureInput" => "NodeClosureOutput",
        _ => return None,
    })
}

fn row_int(
    e: &mut Edit<'_>,
    array: Key,
    row: &str,
    index: usize,
    field: &str,
    value: u64,
) -> Result<()> {
    let (offset, width, stride) = field_layout(e, row, field)?;
    let endian = e.file.header().endian;
    let offset = index * stride + offset;
    store(
        &mut e.bytes_mut(array)?[offset..offset + width],
        value,
        endian,
    );
    Ok(())
}

fn init_file_output_item(e: &mut Edit<'_>, array: Key, index: usize) -> Result<()> {
    let ty = "NodeCompositorFileOutputItem";
    for (path, value) in [
        ("vector_socket_dimensions", 3),
        ("save_as_render", 1),
        ("format.imtype", 17),
        ("format.depth", 2),
        ("format.planes", 32),
        ("format.quality", 90),
        ("format.compress", 15),
        ("format.exr_flag", 1),
        ("format.view_settings.gamma", f32::to_bits(1.0) as u64),
        (
            "format.view_settings.temperature",
            f32::to_bits(6500.0) as u64,
        ),
        ("format.view_settings.tint", f32::to_bits(10.0) as u64),
    ] {
        row_int(e, array, ty, index, path, value)?;
    }
    for (path, value) in [
        ("format.view_settings.look", "None"),
        ("format.view_settings.view_transform", "AgX"),
        ("format.display_settings.display_device", "sRGB"),
        ("format.linear_colorspace_settings.name", "sRGB"),
        (
            "format.linear_colorspace_settings.interop_id",
            "srgb_rec709_display",
        ),
    ] {
        let (offset, width, stride) = field_layout(e, ty, path)?;
        if value.len() < width {
            let at = index * stride + offset;
            e.bytes_mut(array)?[at..at + value.len()].copy_from_slice(value.as_bytes());
        }
    }
    Ok(())
}

fn paired_input(e: &NativeEngine, tree: Handle, output: i64) -> Result<Option<Handle>> {
    let found = e.value(tree)?.list("nodes").find(|n| {
        paired_output_type(n.string("idname")).is_some()
            && n.follow("storage")
                .is_some_and(|s| s.int("output_node_id") == output)
    });
    found
        .map(|n| e.handle(Key::data(tree.owner(), n.old())))
        .transpose()
}

impl NativeEngine {
    pub fn geometry_editor_item_add(
        &mut self, node: Handle, key: &str, init_from_active: bool, ty: &str, name: &str,
    ) -> Result<()> {
        let v = self.value(node)?;
        let (spec, storage) = family_data(v, key)?;
        let count = storage.int(spec.count);
        let active = spec.active.map_or(-1, |field| storage.int(field));
        let to = if (0..count).contains(&active) { active + 1 } else { count };
        let mut ty = ty;
        let mut name = std::borrow::Cow::Borrowed(name);
        if init_from_active {
            let row = usize::try_from(active).ok().and_then(|i| rows(storage,&spec).nth(i));
            name = std::borrow::Cow::Borrowed(row.map_or("", |row| row.string("name")));
            if spec.row == "NodeFunctionFormatStringItem" {
                let first = name.as_bytes().first().copied().unwrap_or(b'a').to_ascii_lowercase();
                let first = if first.is_ascii_lowercase() { first - b'a' } else { 0 };
                let mut used = [false; 26];
                for item in rows(storage,&spec) {
                    if let [letter] = item.string("name").as_bytes()
                        && letter.is_ascii_lowercase()
                    {
                        used[(letter - b'a') as usize] = true;
                    }
                }
                if let Some(letter) = (0..26).map(|i| (first+i)%26).find(|&i| !used[i as usize]) {
                    name = std::borrow::Cow::Owned(char::from(b'a'+letter).to_string());
                }
            }
            if let (Some(row),Some(code)) = (row,spec.code) {
                let raw = row.int(code);
                ty = if matches!(spec.row, "NodeGeometryAttributeCaptureItem" | "NodeRaycastSampleAttributeItem") {
                    capture_socket(raw).map(|(ty,_)| ty)
                } else {
                    usize::try_from(raw).ok().and_then(|i| SOCKET_NAMES.get(i).copied())
                }.unwrap_or("FLOAT");
            } else if spec.code.is_some() && item_value(&spec,"GEOMETRY",self.value(node_tree(self,node)?)?.string("idname")).is_ok() {
                ty = "GEOMETRY";
            } else {
                ty = "FLOAT";
            }
        }
        let name = name.into_owned();
        let item = self.geometry_node_new_item(node,key,ty,&name)?;
        if to != count {
            let id = item.get("identifier").and_then(Value::as_i64).ok_or_else(|| ShimError::missing("socket item identifier"))?;
            self.geometry_item_edit(node,key,"move",id,to,"")?;
            self.geometry_item_edit(node,key,"active_index",id,to,"")?;
        }
        Ok(())
    }

    pub fn geometry_editor_item_edit(&mut self, node: Handle, key: &str, movement: i8) -> Result<()> {
        let (spec, storage) = family_data(self.value(node)?, key)?;
        let Some(active) = spec.active else {
            if movement == 0 {
                let count = storage.int(spec.count);
                if let Some(row) = rows(storage,&spec).last().filter(|_| count > 2) {
                    return self.geometry_item_edit(node,key,"remove",row.int("identifier"),0,"");
                }
            }
            return Ok(());
        };
        let i = storage.int(active);
        let Some(row) = usize::try_from(i).ok().and_then(|i| rows(storage,&spec).nth(i)) else { return Ok(()) };
        let id = row.int("identifier");
        if movement == 0 {
            self.geometry_item_edit(node,key,"remove",id,0,"")?;
        } else {
            let to = i + i64::from(movement);
            if (0..storage.int(spec.count)).contains(&to) {
                self.geometry_item_edit(node,key,"move",id,to,"")?;
                self.geometry_item_edit(node,key,"active_index",id,to,"")?;
            }
        }
        Ok(())
    }

    pub fn geometry_node_items(&self, node: Handle, key: &str) -> Result<Vec<Value>> {
        let (spec, storage) = family_data(self.value(node)?, key)?;
        Ok(rows(storage, &spec).map(|r| row_json(r, &spec)).collect())
    }

    pub fn geometry_node_item(
        &self,
        node: Handle,
        key: &str,
        identifier: i64,
    ) -> Result<Option<Value>> {
        let (spec, storage) = family_data(self.value(node)?, key)?;
        Ok(rows(storage, &spec)
            .find(|row| row.int("identifier") == identifier)
            .map(|row| row_json(row, &spec)))
    }

    pub fn geometry_node_new_item(
        &mut self,
        node: Handle,
        key: &str,
        ty: &str,
        name: &str,
    ) -> Result<Value> {
        self.writable(node)?;
        if name.contains('\0') {
            return Err(ShimError::value("invalid socket item name"));
        }
        let tree = node_tree(self, node)?;
        let v = self.value(node)?;
        let id = v.int("identifier");
        let (spec, storage) = family_data(v, key)?;
        let prev = storage.ptr(spec.array);
        let old_data = storage.data(spec.array).unwrap_or_default().to_vec();
        let storage_key = Key::data(node.owner(), storage.old());
        let count = storage.int(spec.count).max(0) as usize;
        let next = if spec.next.is_empty() {
            rows(storage, &spec)
                .map(|r| r.int("identifier"))
                .max()
                .unwrap_or(0)
                + 1
        } else {
            storage.int(spec.next)
        };
        if next < 0 || next >= i64::from(i32::MAX) {
            return Err(ShimError::range("socket item identifier space exhausted"));
        }
        let code = item_value(&spec, ty, self.value(tree)?.string("idname"))?;
        let has_name = !matches!(spec.row, "IndexSwitchItem" | "CombineListItem");
        let next_name = has_name.then(|| item_name(&spec, rows(storage, &spec), name, code));
        let index_key = if spec.row == "IndexSwitchItem" {
            let index = v
                .list("inputs")
                .find(|s| s.string("identifier") == "Index")
                .and_then(|s| s.follow("default_value"))
                .ok_or_else(|| ShimError::missing("missing Index Switch index socket"))?;
            Some(Key::data(node.owner(), index.old()))
        } else {
            None
        };
        self.transaction(|e| {
            e.edit(|edit| {
                let block = edit.add(node.owner(), spec.row, count + 1)?;
                edit.bytes_mut(block)?[..old_data.len()].copy_from_slice(&old_data);
                let (offset, len, stride) = field_layout(edit, spec.row, "identifier")?;
                let at = count * stride;
                let endian = edit.file.header().endian;
                crate::dom::generated_rna::store(
                    &mut edit.bytes_mut(block)?[at + offset..at + offset + len],
                    next as u64,
                    endian,
                );
                if let Some(next_name) = &next_name {
                    let (offset, len, _) = field_layout(edit, spec.row, "name")?;
                    let raw = edit.c_string(node.owner(), next_name)?.old;
                    crate::dom::generated_rna::store(
                        &mut edit.bytes_mut(block)?[at + offset..at + offset + len],
                        raw,
                        endian,
                    );
                }
                if let Some(field) = spec.code {
                    let (offset, len, _) = field_layout(edit, spec.row, field)?;
                    crate::dom::generated_rna::store(
                        &mut edit.bytes_mut(block)?[at + offset..at + offset + len],
                        code as u64,
                        endian,
                    );
                    if spec.row == "NodeGeometryAttributeCaptureItem" && count == 0 {
                        edit.int(storage_key, "data_type", code)?;
                    }
                }
                edit.ptr(storage_key, spec.array, block.old)?;
                edit.int(storage_key, spec.count, (count + 1) as i64)?;
                if spec.next.is_empty() {
                    init_file_output_item(edit, block, count)?;
                } else {
                    edit.int(storage_key, spec.next, next + 1)?;
                }
                if let Some(active) = spec.active {
                    edit.int(storage_key, active, count as i64)?;
                }
                if prev != 0 {
                    edit.delete(Key::data(node.owner(), prev))?;
                }
                if let Some(index) = index_key {
                    edit.int(index, "max", count as i64)?;
                }
                Ok(())
            })?;
            refresh_declaration(e, node)?;
            if let Some(input) = paired_input(e, tree, id)? {
                refresh_declaration(e, input)?;
            }
            warn_item_evaluation(e, node, key)?;
            let (_, storage) = family_data(e.value(node)?, key)?;
            let row = rows(storage, &spec)
                .last()
                .ok_or_else(|| ShimError::missing("new socket item not found"))?;
            Ok(row_json(row, &spec))
        })
    }

    pub fn geometry_paired_output(&self, input: Handle) -> Result<Option<Handle>> {
        let node = self.value(input)?;
        let Some(idname) = paired_output_type(node.string("idname")) else {
            return Ok(None);
        };
        let id = storage(node)?.int("output_node_id");
        let tree = node_tree(self, input)?;
        self.value(tree)?
            .list("nodes")
            .find(|n| n.int("identifier") == id && n.string("idname") == idname)
            .map(|n| self.handle(Key::data(tree.owner(), n.old())))
            .transpose()
    }

    pub fn geometry_pair_zone(&mut self, input: Handle, output: Handle) -> Result<()> {
        self.writable(input)?;
        let tree = node_tree(self, input)?;
        let a = self.value(input)?;
        let b = self.value(output)?;
        let expected = paired_output_type(a.string("idname"))
            .ok_or_else(|| ShimError::value("expected a zone input node"))?;
        if tree != node_tree(self, output)? || b.string("idname") != expected {
            return Err(ShimError::value(format!(
                "expected {expected} in the same node tree"
            )));
        }
        let target = b.int("identifier");
        if paired_input(self, tree, target)?.is_some_and(|h| h != input) {
            return Err(ShimError::value("zone output already has an input"));
        }
        let key = Key::data(input.owner(), storage(a)?.old());
        self.transaction(|e| {
            e.edit(|edit| edit.int(key, "output_node_id", target))?;
            refresh_declaration(e, input)
        })
    }
}

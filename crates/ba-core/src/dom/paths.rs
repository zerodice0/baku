//! RNA paths, pointer navigation and data-block collections over the native DOM.
//!
//! Paths follow Blender's RNA syntax (dotted properties, subscripts, quoted
//! keys) and the short \`D\`/\`C\` and \`bpy.data\`/\`bpy.context\` roots used by
//! script adapters. Handle traversal resolves IDs, owned records, pointer
//! properties and ListBase/pointer-array collections; scalar and inline
//! properties are read and written through \`NativeEngine::get_json\` and
//! \`set_json\`.

use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError};
use ba_blend::{Blend, Value};
use serde_json::{Value as Json, json};
use std::collections::HashSet;

mod render;
mod vse;
mod freestyle;
mod modifiers;
mod geometry;
mod mesh_edit;
mod apidata;
mod animation;
mod library;
mod particles;
mod rigid;

pub(super) use animation::constraint_target_field;

/* FileGlobal.fileflags bit G_FILE_AUTOPACK from Blender's BKE_global.hh. */
const G_FILE_AUTOPACK: i64 = 1 << 0;

/// Data-block collections exposed by \`bpy.data\`, in Blender's order.
const DATA_COLLECTIONS: &[(&str, &str, Option<Kind>)] = &[
    ("scenes", "SC", Some(Kind::Scene)),
    ("objects", "OB", Some(Kind::Object)),
    ("meshes", "ME", Some(Kind::Mesh)),
    ("curves", "CU", Some(Kind::Curve)),
    ("hair_curves", "CV", None),
    ("grease_pencils", "GP", None),
    ("metaballs", "MB", None),
    ("lights", "LA", Some(Kind::Light)),
    ("cameras", "CA", Some(Kind::Camera)),
    ("textures", "TE", Some(Kind::Texture)),
    ("images", "IM", Some(Kind::Image)),
    ("brushes", "BR", None),
    ("lattices", "LT", None),
    ("armatures", "AR", Some(Kind::Armature)),
    ("actions", "AC", Some(Kind::Action)),
    ("node_groups", "NT", Some(Kind::ShaderNodeTree)),
    ("materials", "MA", Some(Kind::Material)),
    ("worlds", "WO", Some(Kind::World)),
    ("collections", "GR", Some(Kind::Collection)),
    ("screens", "SR", None),
    ("workspaces", "WS", None),
    ("palettes", "PL", None),
    ("paint_curves", "PC", None),
    ("cache_files", "CF", None),
    ("texts", "TX", Some(Kind::Text)),
    ("sounds", "SO", None),
    ("speakers", "SK", None),
    ("movieclips", "MC", None),
    ("masks", "MS", None),
    ("linestyles", "LS", Some(Kind::LineStyle)),
    ("particles", "PA", Some(Kind::ParticleSettings)),
    ("lightprobes", "LP", None),
    ("grease_pencils", "GP", None),
    ("volumes", "VO", Some(Kind::Volume)),
    ("pointclouds", "PT", Some(Kind::PointCloud)),
    ("fonts", "VF", Some(Kind::Font)),
    ("libraries", "LI", Some(Kind::Library)),
];

const OBJECT_KINDS: &[Kind] = &[Kind::Object];
const WORLD_KINDS: &[Kind] = &[Kind::World];
const COLLECTION_KINDS: &[Kind] = &[Kind::Collection];
const SCENE_KINDS: &[Kind] = &[Kind::Scene];
const ACTION_KINDS: &[Kind] = &[Kind::Action];
const NODE_TREE_KINDS: &[Kind] = &[Kind::ShaderNodeTree];
const IMAGE_KINDS: &[Kind] = &[Kind::Image];
const NODE_KINDS: &[Kind] = &[Kind::Node];
const BONE_KINDS: &[Kind] = &[Kind::Bone];

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Step {
    Field(String),
    Index(i64),
    Key(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Root {
    Data,
    Context,
    Scene,
}

#[derive(Clone, Debug)]
enum Leaf {
    Handle(Handle),
    Pointer { handle: Handle, key: String },
    Property { handle: Handle, steps: Vec<Step> },
    DataProperty { name: String, rest: Vec<Step> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MaterialSlotField {
    Link,
    Material,
}

/// Material slots are RNA proxy records, not ID datablocks; override paths
/// address their indexed fields rather than fields on the referenced material.
fn indexed_material_slot_field(path: &str) -> Option<(usize, MaterialSlotField)> {
    let (index, field) = path.strip_prefix("material_slots[")?.split_once("].")?;
    let field = match field {
        "link" => MaterialSlotField::Link,
        "material" => MaterialSlotField::Material,
        _ => return None,
    };
    Some((index.parse().ok()?, field))
}

#[derive(Clone, Copy, Debug)]
enum TargetCheck {
    Kinds(&'static [Kind]),
    ObjectData,
    AnyId,
    SdnaType(&'static str),
}

struct PointerWrite {
    field: String,
    check: TargetCheck,
    parent_cycle: bool,
}

pub(super) fn parse_path(path: &str) -> Result<Vec<Step>> {
    let bytes = path.as_bytes();
    let mut steps = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let (step, next) = parse_subscript(path, i)?;
            steps.push(step);
            i = next;
        } else if bytes[i] == b'.' {
            return Err(ShimError::invalid(format!(
                "unexpected '.' in RNA path '{path}'"
            )));
        } else {
            let start = i;
            while i < bytes.len() && bytes[i] != b'.' && bytes[i] != b'[' {
                i += 1;
            }
            if start == i {
                return Err(ShimError::invalid(format!(
                    "empty property name in RNA path '{path}'"
                )));
            }
            let name = path
                .get(start..i)
                .ok_or_else(|| ShimError::invalid(format!("invalid RNA path '{path}'")))?;
            if name.trim() != name || name.is_empty() {
                return Err(ShimError::invalid(format!(
                    "invalid property name in RNA path '{path}'"
                )));
            }
            steps.push(Step::Field(name.to_owned()));
            if i < bytes.len() && bytes[i] != b'.' && bytes[i] != b'[' {
                return Err(ShimError::invalid(format!(
                    "unexpected character in RNA path '{path}'"
                )));
            }
        }
        if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
            if i == bytes.len() {
                return Err(ShimError::invalid(format!(
                    "trailing '.' in RNA path '{path}'"
                )));
            }
        }
    }
    if steps.is_empty() {
        return Err(ShimError::invalid("empty RNA path"));
    }
    Ok(steps)
}

fn parse_subscript(path: &str, open: usize) -> Result<(Step, usize)> {
    let bytes = path.as_bytes();
    let mut i = open + 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() {
        return Err(ShimError::invalid(format!(
            "unterminated subscript in RNA path '{path}'"
        )));
    }
    let step = if bytes[i] == b'"' || bytes[i] == b'\'' {
        let quote = bytes[i];
        i += 1;
        let mut out = String::new();
        let mut closed = false;
        while i < bytes.len() {
            let b = bytes[i];
            if b == quote {
                i += 1;
                closed = true;
                break;
            }
            if b == b'\\' {
                i += 1;
                if i >= bytes.len() {
                    return Err(ShimError::invalid(format!(
                        "unterminated escape in RNA path '{path}'"
                    )));
                }
                match bytes[i] {
                    b'"' => out.push('"'),
                    b'\'' => out.push('\''),
                    b'\\' => out.push('\\'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    _ => {
                        let ch = path[i..].chars().next().ok_or_else(|| {
                            ShimError::invalid(format!("invalid escape in RNA path '{path}'"))
                        })?;
                        out.push(ch);
                        i += ch.len_utf8();
                        continue;
                    }
                }
                i += 1;
            } else {
                let ch = path[i..].chars().next().ok_or_else(|| {
                    ShimError::invalid(format!("invalid UTF-8 in RNA path '{path}'"))
                })?;
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        if !closed {
            return Err(ShimError::invalid(format!(
                "unterminated quoted key in RNA path '{path}'"
            )));
        }
        Step::Key(out)
    } else {
        let start = i;
        if bytes[i] == b'+' || bytes[i] == b'-' {
            i += 1;
        }
        let digits = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if digits == i {
            return Err(ShimError::invalid(format!(
                "invalid subscript in RNA path '{path}'"
            )));
        }
        let number = path[start..i].parse::<i64>().map_err(|_| {
            ShimError::invalid(format!("subscript out of range in RNA path '{path}'"))
        })?;
        Step::Index(number)
    };
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b']' {
        return Err(ShimError::invalid(format!(
            "expected ']' in RNA path '{path}'"
        )));
    }
    Ok((step, i + 1))
}

fn main_collection(name: &str) -> Option<(&'static str, Option<Kind>)> {
    DATA_COLLECTIONS
        .iter()
        .find_map(|&(plural, code, kind)| (plural == name).then_some((code, kind)))
}

fn split_root(steps: &[Step]) -> (Root, usize) {
    let Some(Step::Field(first)) = steps.first() else {
        return (Root::Data, 0);
    };
    match first.as_str() {
        "D" => (Root::Data, 1),
        "C" => (Root::Context, 1),
        "data" => (Root::Data, 1),
        "scene" => (Root::Scene, 1),
        "bpy" => match steps.get(1) {
            Some(Step::Field(second)) if second == "data" => (Root::Data, 2),
            Some(Step::Field(second)) if second == "context" => (Root::Context, 2),
            _ => (Root::Data, 0),
        },
        _ => (Root::Data, 0),
    }
}

fn is_scalar_ty(ty: &str) -> bool {
    matches!(
        ty,
        "char"
            | "uchar"
            | "short"
            | "ushort"
            | "int"
            | "uint"
            | "float"
            | "double"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
            | "bool"
            | "long"
            | "ulong"
    )
}

fn push_candidate(out: &mut Vec<String>, name: &str) {
    if !name.is_empty() && !out.iter().any(|candidate| candidate == name) {
        out.push(name.to_owned());
    }
}

fn pointer_candidates(v: Value<'_>, key: &str) -> Vec<String> {
    let ty = v.ty();
    let mut out = Vec::new();
    match (ty, key) {
        (_, "asset_data") if v.field("id.asset_data").is_some() => push_candidate(&mut out, "id.asset_data"),
        ("Scene", "collection") => push_candidate(&mut out, "master_collection"),
        ("Scene", "tool_settings") => push_candidate(&mut out, "toolsettings"),
        ("ToolSettings", "image_paint.stencil_image") => push_candidate(&mut out, "imapaint.stencil"),
        ("ToolSettings", "image_paint.clone_image") => push_candidate(&mut out, "imapaint.clone"),
        ("ToolSettings", "image_paint.canvas") => push_candidate(&mut out, "imapaint.canvas"),
        ("ToolSettings","particle_edit.shape_object") => push_candidate(&mut out,"particle.shape_object"),
        ("ToolSettings","particle_edit.object") => push_candidate(&mut out,"particle.object"),
        ("Object", "soft_body") => push_candidate(&mut out, "soft"),
        ("Key", "reference_key") => push_candidate(&mut out, "refkey"),
        ("Key", "user") => push_candidate(&mut out, "from"),
        ("Material", "node_tree") => push_candidate(&mut out, "nodetree"),
        ("Curve", "font") => push_candidate(&mut out, "vfont"),
        ("Curve", "font_bold") => push_candidate(&mut out, "vfontb"),
        ("Curve", "font_italic") => push_candidate(&mut out, "vfonti"),
        ("Curve", "font_bold_italic") => push_candidate(&mut out, "vfontbi"),
        ("Lamp", "node_tree") => push_candidate(&mut out, "nodetree"),
        ("World", "node_tree") => push_candidate(&mut out, "nodetree"),
        ("Library", "packed_file") => push_candidate(&mut out, "packedfile"),
        ("Camera", "focus_object") => push_candidate(&mut out, "dof.focus_object"),
        ("bNode", "image") => push_candidate(&mut out, "id"),
        ("bNode", "object") => push_candidate(&mut out, "id"),
        ("bNode", "node_tree") if group_tree_type(v).is_some() => push_candidate(&mut out, "id"),
        ("ViewLayer", "active_layer_collection") => push_candidate(&mut out, "active_collection"),
        _ => {}
    }
    match key {
        "node_tree" => {
            push_candidate(&mut out, "nodetree");
            push_candidate(&mut out, "node_tree");
        }
        "collection" => push_candidate(&mut out, "master_collection"),
        "instance_collection" => {
            push_candidate(&mut out, "instance_collection");
            push_candidate(&mut out, "dup_group");
            push_candidate(&mut out, "dupli_group");
        }
        "shape_keys" => push_candidate(&mut out, "key"),
        "focus_object" => {
            push_candidate(&mut out, "dof.focus_object");
        }
        "receiver_collection" => {
            push_candidate(&mut out, "receiver_collection");
            push_candidate(&mut out, "light_linking.receiver_collection");
        }
        "blocker_collection" => {
            push_candidate(&mut out, "blocker_collection");
            push_candidate(&mut out, "light_linking.blocker_collection");
        }
        "object" if v.ty() == "bNode" => push_candidate(&mut out, "id"),
        _ => {}
    }
    push_candidate(&mut out, key);
    out
}

fn group_tree_type(node: Value<'_>) -> Option<&'static str> {
    match node.string("idname") {
        "ShaderNodeGroup" => Some("ShaderNodeTree"),
        "GeometryNodeGroup" => Some("GeometryNodeTree"),
        "CompositorNodeGroup" => Some("CompositorNodeTree"),
        "TextureNodeGroup" => Some("TextureNodeTree"),
        _ => None,
    }
}

fn pointer_field_name(v: Value<'_>, key: &str) -> Option<String> {
    if matches!(v.ty(), "Object" | "World") && key == "lightgroup" {
        // RNA exposes the membership name, not the backing record.
        return None;
    }
    if matches!(v.ty(), "SpaceImage" | "SpaceClip") && key == "mask" {
        return Some("mask_info.mask".to_owned());
    }
    if v.ty() == "Scene" && key == "active_clip" {
        return Some("clip".to_owned());
    }
    // Legacy Scene.nodetree remains in saved DNA but isn't in Blender 5.3 RNA.
    if v.ty() == "Scene" && key == "node_tree" { return None; }
    if let Some(field) = render::pointer_field(v, key)
        .or_else(|| freestyle::pointer_field(v, key))
        .or_else(|| modifiers::pointer_field(v, key))
        .or_else(|| geometry::pointer_field(v, key))
        .or_else(|| mesh_edit::pointer_field(v, key))
        .or_else(|| animation::pointer_field(v, key))
        .or_else(|| library::pointer_field(v, key))
        .or_else(|| vse::pointer_field(v, key))
        .or_else(|| particles::pointer_field(v, key))
        .or_else(|| rigid::pointer_field(v, key))
        .or_else(|| apidata::pointer(v.ty(), key).map(|(field, _)| field.to_owned()))
    {
        return Some(field);
    }
    if v.ty() == "bNodeSocket" && key == "default_value" {
        return None;
    }
    pointer_candidates(v, key)
        .into_iter()
        .find(|candidate| is_pointer_field(v, candidate))
}

fn is_pointer_field(v: Value<'_>, candidate: &str) -> bool {
    let Some(field) = v.field(candidate) else {
        return false;
    };
    let (prefix, leaf) = candidate.rsplit_once('.').unwrap_or(("", candidate));
    let dna = v.file().dna();
    let pointer = v
        .field(prefix)
        .and_then(|parent| dna.find(parent.ty()))
        .and_then(|ty| dna.field(ty, leaf))
        .is_some_and(|f| f.pointer && f.count == 1);
    pointer && field.bytes().len() == v.header().pointer_size && !is_scalar_ty(field.ty())
}

fn pointer_write_check(ty: &str, key: &str) -> Option<(TargetCheck, bool)> {
    let kinds = |kinds: &'static [Kind]| Some((TargetCheck::Kinds(kinds), false));
    match ty {
        "Tex" | "MovieTrackingPlaneTrack" if key == "image" => kinds(&[Kind::Image]),
        "SpaceClip" if key == "clip" => kinds(&[Kind::MovieClip]),
        "Speaker" if key == "sound" => kinds(&[Kind::Sound]),
        "ToolSettings" if key == "image_paint.palette" => kinds(&[Kind::Palette]),
        "ToolSettings" if matches!(key, "image_paint.stencil_image" | "image_paint.clone_image" | "image_paint.canvas") =>
            kinds(&[Kind::Image]),
        "ToolSettings" if key == "particle_edit.shape_object" => kinds(OBJECT_KINDS),
        "Scene" => match key {
            "camera" => kinds(OBJECT_KINDS),
            "active_clip" => kinds(&[Kind::MovieClip]),
            "world" => kinds(WORLD_KINDS),
            "collection" | "master_collection" => None,
            "set" => kinds(SCENE_KINDS),
            _ => None,
        },
        "Object" => match key {
            "data" => Some((TargetCheck::ObjectData, false)),
            "parent" => Some((TargetCheck::Kinds(OBJECT_KINDS), true)),
            "instance_collection" => kinds(COLLECTION_KINDS),
            "proxy" | "proxy_group" | "track" => kinds(OBJECT_KINDS),
            "poselib" => kinds(ACTION_KINDS),
            _ => None,
        },
        "Camera" => match key {
            "focus_object" | "dof.focus_object" => kinds(OBJECT_KINDS),
            _ => None,
        },
        "Material" => match key {
            "node_tree" | "nodetree" => kinds(NODE_TREE_KINDS),
            _ => None,
        },
        "Lamp" | "World" => match key {
            "node_tree" | "nodetree" => kinds(NODE_TREE_KINDS),
            _ => None,
        },
        "bNode" => match key {
            "id" => Some((TargetCheck::AnyId, false)),
            "image" => kinds(IMAGE_KINDS),
            "object" => kinds(OBJECT_KINDS),
            "node_tree" => kinds(NODE_TREE_KINDS),
            "parent" => Some((TargetCheck::Kinds(NODE_KINDS), true)),
            _ => None,
        },
        "TimeMarker" => match key {
            "camera" => kinds(OBJECT_KINDS),
            _ => None,
        },
        "SoftBody" => match key {
            "collision_collection" | "collision_group" => kinds(COLLECTION_KINDS),
            _ => None,
        },
        "ViewLayer" => match key {
            "active_layer_collection" | "active_collection" => {
                Some((TargetCheck::SdnaType("LayerCollection"), false))
            }
            _ => None,
        },
        _ => None,
    }
    .or_else(|| render::pointer_check(ty, key))
    .or_else(|| freestyle::pointer_check(ty, key))
    .or_else(|| modifiers::pointer_check(ty, key))
    .or_else(|| geometry::pointer_check(ty, key))
    .or_else(|| mesh_edit::pointer_check(ty, key))
    .or_else(|| animation::pointer_check(ty, key))
    .or_else(|| library::pointer_check(ty, key))
    .or_else(|| particles::pointer_check(ty, key))
    .or_else(|| rigid::pointer_check(ty, key))
}

fn pointer_write_spec(v: Value<'_>, key: &str) -> Option<PointerWrite> {
    let ty = v.ty();
    let (check, parent_cycle) = pointer_write_check(ty, key)?;
    let field = pointer_field_name(v, key)?;
    Some(PointerWrite {
        field,
        check,
        parent_cycle,
    })
}

fn resolve_index(index: i64, len: usize) -> Result<usize> {
    let len_i =
        i64::try_from(len).map_err(|_| ShimError::range("collection is too large to index"))?;
    let adjusted = if index < 0 { len_i + index } else { index };
    if adjusted < 0 || adjusted >= len_i {
        return Err(ShimError::range(format!(
            "index {index} is out of range for {len} items"
        )));
    }
    usize::try_from(adjusted).map_err(|_| ShimError::range("invalid collection index"))
}

fn format_steps(steps: &[Step]) -> String {
    let mut out = String::new();
    for (i, step) in steps.iter().enumerate() {
        match step {
            Step::Field(name) => {
                if i > 0 {
                    out.push('.');
                }
                out.push_str(name);
            }
            Step::Index(index) => {
                out.push('[');
                out.push_str(&index.to_string());
                out.push(']');
            }
            Step::Key(name) => {
                out.push_str("[\"");
                for ch in name.chars() {
                    if ch == '\\' || ch == '"' {
                        out.push('\\');
                    }
                    out.push(ch);
                }
                out.push_str("\"]");
            }
        }
    }
    out
}

fn steps_are_fields(steps: &[Step]) -> Option<String> {
    let mut out = String::new();
    for (i, step) in steps.iter().enumerate() {
        let Step::Field(name) = step else {
            return None;
        };
        if i > 0 {
            out.push('.');
        }
        out.push_str(name);
    }
    (!out.is_empty()).then_some(out)
}

fn pointer_values(v: Value<'_>, field: &str, count_field: &str) -> Vec<u64> {
    let count = usize::try_from(v.int(count_field).max(0)).unwrap_or(0);
    if count == 0 {
        return Vec::new();
    }
    v.pointers(field)
        .take(count)
        .filter(|&old| old != 0)
        .collect()
}

fn owner_of_data(file: &Blend<'_>, old: u64) -> Option<u64> {
    let mut owner = 0u64;
    for block in file.blocks() {
        if block.code != *b"DATA" {
            owner = block.old;
        } else if block.old == old {
            return Some(owner);
        }
    }
    None
}

fn kind_from_code(code: &str) -> Option<Kind> {
    let kinds = [
        Kind::Scene,
        Kind::Object,
        Kind::Mesh,
        Kind::Material,
        Kind::ShaderNodeTree,
        Kind::Camera,
        Kind::Light,
        Kind::Collection,
        Kind::Armature,
        Kind::Action,
        Kind::Image,
        Kind::World,
        Kind::Text,
        Kind::Font,
        Kind::Curve,
        Kind::Volume,
        Kind::Library,
    ];
    kinds.into_iter().find(|kind| kind.code() == code)
}

fn fold_get(mut value: Json, steps: &[Step]) -> Result<Json> {
    for step in steps {
        value = match step {
            Step::Field(key) | Step::Key(key) => {
                let object = value.as_object().ok_or_else(|| {
                    ShimError::invalid(format!("expected an object for property '{key}'"))
                })?;
                object
                    .get(key)
                    .cloned()
                    .ok_or_else(|| ShimError::missing(format!("missing property '{key}'")))?
            }
            Step::Index(index) => {
                let array = value.as_array().ok_or_else(|| {
                    ShimError::invalid(format!("expected an array for index {index}"))
                })?;
                let resolved = resolve_index(*index, array.len())?;
                array[resolved].clone()
            }
        };
    }
    Ok(value)
}

fn fold_set(value: &mut Json, steps: &[Step], new_value: Json) -> Result<()> {
    match steps.first() {
        None => {
            *value = new_value;
            Ok(())
        }
        Some(Step::Field(key) | Step::Key(key)) => {
            let object = value.as_object_mut().ok_or_else(|| {
                ShimError::invalid(format!("expected an object for property '{key}'"))
            })?;
            if steps.len() == 1 {
                object.insert(key.clone(), new_value);
                return Ok(());
            }
            let child = object
                .get_mut(key)
                .ok_or_else(|| ShimError::missing(format!("missing property '{key}'")))?;
            fold_set(child, &steps[1..], new_value)
        }
        Some(Step::Index(index)) => {
            let array = value.as_array_mut().ok_or_else(|| {
                ShimError::invalid(format!("expected an array for index {index}"))
            })?;
            let resolved = resolve_index(*index, array.len())?;
            if steps.len() == 1 {
                array[resolved] = new_value;
                return Ok(());
            }
            fold_set(&mut array[resolved], &steps[1..], new_value)
        }
    }
}

fn object_data_code(object_type: i64) -> Result<&'static str> {
    match object_type {
        0 => Ok("IM"),
        1 => Ok("ME"),
        2..=4 => Ok("CU"),
        5 => Ok("MB"),
        10 => Ok("LA"),
        11 => Ok("CA"),
        12 => Ok("SK"),
        13 => Ok("LP"),
        22 => Ok("LT"),
        25 => Ok("AR"),
        26 | 30 => Ok("GP"),
        27 => Ok("CV"),
        28 => Ok("PT"),
        29 => Ok("VS"),
        other => Err(ShimError::unsupported(format!(
            "object type {other} has no supported data-block kind"
        ))),
    }
}

/// Attach a `PackedFile` holding `bytes` to the VFont or Sound `owner`.
fn add_packed_file(e: &mut Edit<'_>, owner: u64, bytes: &[u8]) -> Result<()> {
    let raw_old = if bytes.is_empty() { 0 } else { e.raw(owner, bytes)?.old };
    let pf = e.add(owner, "PackedFile", 1)?;
    e.int(pf, "size", bytes.len() as i64)?;
    e.int(pf, "seek", 0)?;
    e.ptr(pf, "data", raw_old)?;
    e.ptr(Key::id(owner), "packedfile", pf.old)
}

impl NativeEngine {
    /// Read an RNA path as JSON, matching the legacy ba_rna_get_json.
    pub fn rna_get_json(&self, path: &str) -> Result<String> {
        let steps = parse_path(path)?;
        match self.paths_resolve_leaf(&steps)? {
            Leaf::Handle(handle) => {
                let value = self.paths_handle_name_json(handle)?;
                Ok(serde_json::to_string(&value)?)
            }
            Leaf::Pointer { handle, key } => {
                let value = self.paths_pointer_name_json(handle, &key)?;
                Ok(serde_json::to_string(&value)?)
            }
            Leaf::Property { handle, steps } => {
                let value = self.paths_get_property_json(handle, &steps)?;
                Ok(serde_json::to_string(&value)?)
            }
            Leaf::DataProperty { name, rest } => {
                let value = fold_get(self.paths_data_property_json(&name)?, &rest)?;
                Ok(serde_json::to_string(&value)?)
            }
        }
    }

    /// Set an RNA path from JSON, matching the legacy ba_rna_set_any_json.
    pub fn rna_set_any_json(&mut self, path: &str, value_json: &str) -> Result<String> {
        let steps = parse_path(path)?;
        let value: Json = serde_json::from_str(value_json)
            .map_err(|error| ShimError::value(format!("Invalid value_json: {error}")))?;
        let leaf = self.paths_resolve_leaf(&steps)?;
        let previous = self
            .rna_get_json(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Json>(&raw).ok())
            .unwrap_or(Json::Null);
        let written = match leaf {
            Leaf::Handle(_) => {
                return Err(ShimError::read_only(
                    "cannot assign to a datablock handle directly",
                ));
            }
            Leaf::Pointer { handle, key } => {
                let spec = {
                    let v = self.value(handle)?;
                    pointer_write_spec(v, &key)
                };
                if let Some(spec) = spec {
                    match &value {
                        Json::Null => self.set_ptr(handle, &key, None)?,
                        Json::String(name) => {
                            let target = self.paths_pointer_target_by_name(handle, &spec, name)?;
                            self.set_ptr(handle, &key, Some(target))?;
                        }
                        _ => {
                            return Err(ShimError::value(format!(
                                "pointer property '{key}' expects a datablock name or null"
                            )));
                        }
                    }
                    value.clone()
                } else {
                    self.writable(handle)?;
                    self.check_driven(handle, &key)?;
                    self.set_json(handle, &key, value.clone())?;
                    value.clone()
                }
            }
            Leaf::Property { handle, steps } => {
                self.writable(handle)?;
                let relative = format_steps(&steps);
                self.check_driven(handle, &relative)?;
                if let Some(key) = steps_are_fields(&steps)
                    && let Some(spec) = {
                        let v = self.value(handle)?;
                        pointer_write_spec(v, &key)
                    }
                {
                    match &value {
                        Json::Null => self.set_ptr(handle, &key, None)?,
                        Json::String(name) => {
                            let target = self.paths_pointer_target_by_name(handle, &spec, name)?;
                            self.set_ptr(handle, &key, Some(target))?;
                        }
                        _ => {
                            return Err(ShimError::value(format!(
                                "pointer property '{key}' expects a datablock name or null"
                            )));
                        }
                    }
                    value.clone()
                } else {
                    self.paths_set_property_json(handle, &steps, value.clone())?;
                    value.clone()
                }
            }
            Leaf::DataProperty { name, rest } => {
                if !rest.is_empty() {
                    return Err(ShimError::unsupported(format!(
                        "cannot write nested data property '{name}'"
                    )));
                }
                self.paths_set_data_property(&name, value.clone())?;
                value.clone()
            }
        };
        let after = self
            .rna_get_json(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Json>(&raw).ok())
            .unwrap_or(written);
        let changed = previous != after;
        Ok(serde_json::to_string(&json!({
            "ok": true,
            "previous": previous,
            "value": after,
            "changed": changed,
        }))?)
    }

    pub fn rna_set_f64(&mut self, path: &str, value: f64) -> Result<()> {
        if !value.is_finite() {
            return Err(ShimError::value("non-finite float value"));
        }
        let encoded = serde_json::to_string(&value)?;
        self.rna_set_any_json(path, &encoded)?;
        Ok(())
    }

    pub fn rna_set_i32(&mut self, path: &str, value: i32) -> Result<()> {
        self.rna_set_any_json(path, &value.to_string())?;
        Ok(())
    }

    pub fn rna_set_bool(&mut self, path: &str, value: bool) -> Result<()> {
        self.rna_set_any_json(path, if value { "true" } else { "false" })?;
        Ok(())
    }

    pub fn rna_set_str(&mut self, path: &str, value: &str) -> Result<()> {
        let encoded = serde_json::to_string(value)?;
        self.rna_set_any_json(path, &encoded)?;
        Ok(())
    }

    pub fn rna_set_f32_array(&mut self, path: &str, values: &[f32]) -> Result<()> {
        if values.iter().any(|value| !value.is_finite()) {
            return Err(ShimError::value("non-finite float array value"));
        }
        let encoded = serde_json::to_string(values)?;
        self.rna_set_any_json(path, &encoded)?;
        Ok(())
    }

    /// Resolve a path to the datablock or owned record it names.
    pub fn resolve(&self, path: &str) -> Result<Handle> {
        let steps = parse_path(path)?;
        match self.paths_resolve_leaf(&steps)? {
            Leaf::Handle(handle) => Ok(handle),
            Leaf::Pointer { handle, key } => self.ptr(handle, &key)?.ok_or_else(|| {
                ShimError::missing(format!("pointer '{key}' in path '{path}' is null"))
            }),
            Leaf::Property { .. } => Err(ShimError::missing(format!(
                "RNA path '{path}' does not name a handle"
            ))),
            Leaf::DataProperty { .. } => Err(ShimError::missing(format!(
                "RNA path '{path}' does not name a handle"
            ))),
        }
    }

    /// Return the ID owning an RNA record, including IDs embedded in another datablock.
    pub fn rna_id_data(&self, h: Handle) -> Result<Handle> {
        let record = self.value(h)?;
        if record.field("id.name").is_some() || record.ty() == "ID" {
            return Ok(h);
        }
        if matches!(record.ty(), "bNode" | "bNodeSocket" | "bNodeLink"
            | "bNodeTreeInterfaceSocket" | "bNodeTreeInterfacePanel")
        {
            return super::nested::geometry::node_tree(self, h);
        }
        self.handle(Key::id(h.owner()))
    }

    /// Follow a pointer property from a handle; a null pointer is None.
    pub fn ptr(&self, h: Handle, key: &str) -> Result<Option<Handle>> {
        let value = self.value(h)?;
        if (value.ty(), key) == ("Library", "parent") {
            return self.library_parent(h);
        }
        let key = if value.ty() == "Image" && key == "stereo_3d_format" { "stereo3d_format" } else { key };
        if let Some(pointer) = self.screen_rna_pointer(h, value, key)? {
            return Ok(pointer);
        }
        if let Some(value) = super::tracking_rna::pointer(self, h, value, key)? { return Ok(value); }
        if (value.ty(), key) == ("Scene", "render.image_settings.view_settings.curve_mapping") {
            let old = value.ptr("r.im_format.view_settings.curve_mapping");
            return (old != 0).then(|| self.paths_owned_data_handle(h.owner(), old)).transpose();
        }
        let physics = match (value.ty(), key) {
            ("DynamicPaintCanvasSettings", "canvas_surfaces.active") => return self.dynamic_paint_active_surface(h),
            ("ClothModifierData", "settings" | "collision_settings" | "point_cache" | "solver_result") => {
                let field = match key {
                    "settings" => "sim_parms",
                    "collision_settings" => "coll_parms",
                    "point_cache" => "point_cache",
                    _ => "solver_result",
                };
                Some(value.follow(field))
            }
            ("Object", "collision") => Some(if value.int("type") == 1 { value.follow("pd") } else { None }),
            ("CollisionModifierData", "settings") => {
                Some(self.value(self.handle(Key::id(h.owner()))?)?.follow("pd"))
            }
            ("SoftbodyModifierData", "settings" | "point_cache") => {
                let soft = self.value(self.handle(Key::id(h.owner()))?)?.follow("soft");
                Some(if key == "settings" { soft } else {
                    soft.and_then(|soft| soft.follow("shared").and_then(|shared| shared.follow("pointcache"))
                        .or_else(|| soft.follow("pointcache")))
                })
            }
            _ => None,
        };
        if let Some(target) = physics {
            return target.map(|v| self.paths_owned_data_handle(h.owner(), v.old())).transpose();
        }
        if let Some(target) = vse::pointer(self, h, value, key)? {
            return Ok(target);
        }
        if let Some(target) = particles::computed_pointer(self, h, value, key)? {
            return Ok(target);
        }
        if (value.ty(), key) == ("bNodeSocket", "node") {
            let tree = super::nested::geometry::node_tree(self, h)?;
            let sockets = if value.int("in_out") & 2 != 0 { "outputs" } else { "inputs" };
            let owner = self.value(tree)?.list("nodes")
                .find(|node| node.list(sockets).any(|socket| socket.old() == h.old()));
            return owner.map(|node| self.paths_owned_data_handle(h.owner(), node.old())).transpose();
        }
        if value.ty() == "ActionChannelBag" && key == "slot" {
            let slot_handle = value.int("slot_handle");
            let slot = value.get(h.owner()).and_then(|action| {
                action.pointers("slot_array").find(|&address| {
                    action.get(address).is_some_and(|slot| slot.int("handle") == slot_handle)
                })
            });
            return slot.map(|address| self.paths_owned_data_handle(h.owner(), address)).transpose();
        }
        if value.ty() == "RigidBodyWorld" && key == "point_cache" {
            let cache = value.follow("shared").and_then(|s| s.follow("pointcache"))
                .or_else(|| value.follow("pointcache"));
            return cache.map(|cache| self.paths_pointer_target_handle(h.owner(), cache.old())).transpose();
        }
        if matches!(value.ty(), "bNodeSocket" | "NodesModifierData" | "bNodeTreeInterfaceSocket")
            && let Some(target) = geometry::get_pointer(self, h, key)?
        {
            return Ok(target);
        }
        if let Some(data_field) = animation::constraint_target_field(value, key) {
            let data_old = value.ptr("data");
            if data_old == 0 {
                return Ok(None);
            }
            let data = self.value(self.handle(Key::data(h.owner(), data_old))?)?;
            if data.field(data_field).is_none() {
                return Ok(None);
            }
            let address = data.ptr(data_field);
            if address == 0 {
                return Ok(None);
            }
            return self
                .paths_pointer_target_handle(h.owner(), address)
                .map(Some);
        }
        if value.ty() == "Object"
            && matches!(key, "receiver_collection" | "blocker_collection")
            && value.field(key).is_none()
            && value.field("light_linking").is_some()
        {
            let light_linking = value.ptr("light_linking");
            if light_linking == 0 {
                return Ok(None);
            }
            let link = self.value(self.handle(Key::data(h.owner(), light_linking))?)?;
            let address = link.ptr(key);
            if address == 0 {
                return Ok(None);
            }
            return self
                .paths_pointer_target_handle(h.owner(), address)
                .map(Some);
        }
        if value.ty() == "ViewLayer" && key == "layer_collection" {
            let Some(first) = value.list("layer_collections").next() else {
                return Ok(None);
            };
            return self.handle(Key::data(h.owner(), first.old())).map(Some);
        }
        if value.ty() == "ViewLayer" && key == "active_layer_collection" {
            let addr = value.ptr("active_collection");
            if addr != 0 {
                return self.paths_pointer_target_handle(h.owner(), addr).map(Some);
            }
            let Some(first) = value.list("layer_collections").next() else {
                return Ok(None);
            };
            return self.handle(Key::data(h.owner(), first.old())).map(Some);
        }
        let direct = || pointer_field_name(value, key).map(|field| value.ptr(&field));
        let generated = || super::generated_rna::pointer(value, h.owner(), key);
        let address = if value.ty() == "bNode" {
            generated().or_else(direct)
        } else {
            direct().or_else(generated)
        };
        let Some(address) = address else {
            return Err(ShimError::missing(format!(
                "{} has no pointer property '{key}'",
                value.ty()
            )));
        };
        if address == 0 {
            return Ok(None);
        }
        let target = self.paths_pointer_target_handle(h.owner(), address)?;
        if value.ty() == "bNode" {
            let expected = match key {
                "image" => Some(Kind::Image),
                "object" => Some(Kind::Object),
                _ => None,
            };
            if let Some(expected) = expected
                && Kind::from_type(self.value(target)?.ty()) != expected
            {
                return Ok(None);
            }
        }
        Ok(Some(target))
    }

    /// Share the source data with compatible objects in a single edit.
    pub fn link_object_data(&mut self, source: Handle, targets: &[Handle]) -> Result<()> {
        let Some(data) = self.ptr(source, "data")? else { return Ok(()); };
        self.link_object_data_to(source, targets.iter().copied(), data)
    }

    pub(super) fn link_object_data_to(
        &mut self, source: Handle, targets: impl IntoIterator<Item = Handle>, data: Handle,
    ) -> Result<()> {
        let object_type = self.value(source)?.int("type");
        let address = data.old();
        self.paths_validate_pointer_target(source, data, TargetCheck::ObjectData)?;
        let mesh = self.value(data)?.ty() == "Mesh";
        let mut bindings = Vec::new();
        let mut visited = HashSet::new();
        let mut removed = std::collections::HashMap::<u64, i64>::new();
        for target in targets {
            let record = self.value(target)?;
            let old = record.ptr("data");
            if old == address || record.int("type") != object_type || !visited.insert(target.key) { continue; }
            self.writable(target)?;
            self.check_driven(target, "data")?;
            if old != 0 { *removed.entry(old).or_default() += 1; }
            bindings.push(target.key);
        }
        if bindings.is_empty() { return Ok(()); }
        self.edit(|edit| {
            for &key in &bindings {
                edit.ptr(key, "data", address)?;
                if mesh { super::shader_slots::sync_object_to_mesh(edit, key.old(), address)?; }
            }
            for (&old, &count) in &removed {
                let key = Key::id(old);
                if let Ok(value) = edit.value(key) && value.field("id.us").is_some() {
                    let minimum = i64::from(value.int("id.flag") & 512 != 0);
                    edit.int(key, "id.us", value.int("id.us").saturating_sub(count).max(minimum))?;
                }
            }
            let key = Key::id(address);
            if let Ok(value) = edit.value(key) && value.field("id.us").is_some() {
                edit.int(key, "id.us", value.int("id.us").saturating_add(bindings.len() as i64))?;
            }
            Ok(())
        })
    }

    /// Set or clear a pointer property with type, cycle, linked and driver checks.
    pub fn set_ptr(&mut self, h: Handle, key: &str, target: Option<Handle>) -> Result<()> {
        if self.screen_rna_set_pointer(h, key, target)?
            || super::tracking_rna::set_pointer(self, h, key, target)?
        {
            return Ok(());
        }
        if animation::set_apimesh_pointer(self, h, key, target)? {
            return Ok(());
        }
        if matches!(super::vse::record_type(self.value(h)?), "Editing" | "Strip" | "SequencerCompositorModifierData")
            || matches!(key, "input_mask_strip" | "input_mask_id")
        {
            if self.vse_set_link(h, key, target)? {
                return Ok(());
            }
        }
        if matches!(
            self.value(h)?.ty(),
            "bNodeSocket" | "NodesModifierData" | "bNodeTreeInterfaceSocket"
        ) {
            self.writable(h)?;
            self.check_driven(h, key)?;
            if geometry::set_pointer(self, h, key, target)? {
                return Ok(());
            }
        }
        let record=self.value(h)?;
        if record.ty()=="SceneCompositorEffect"&&key=="node_group" {
            return self.assign_scene_compositor_effect_tree(h,target,record.int("flags")&8!=0);
        }
        if record.ty() == "ParticleSettings" && key == "active_texture" {
            return particles::set_active_texture(self, h, target);
        }
        if record.ty() == "ParticleInstanceModifierData" && key == "particle_system" {
            return particles::set_instance_system(self, h, target);
        }
        if let Some(target) = target {
            let needs_type = match (record.ty(), key) {
                ("ArrayModifierData", "curve") => Some(2),
                ("MaskModifierData", "armature") => Some(25),
                ("ShrinkwrapModifierData" | "GreasePencilShrinkwrapModifierData", "auxiliary_target") => Some(1),
                ("ParticleInstanceModifierData", "object") => Some(1),
                ("ToolSettings","particle_edit.shape_object") => Some(1),
                _ => None,
            };
            if let Some(kind) = needs_type {
                let object = self.value(target)?;
                if object.ty() != "Object" || object.int("type") != kind || target.old() == h.owner() {
                    return Err(ShimError::value("invalid modifier target type"));
                }
            }
            if record.ty() == "ToolSettings"
                && matches!(key, "image_paint.stencil_image" | "image_paint.clone_image" | "image_paint.canvas")
                && matches!(self.value(target)?.int("type"), 4 | 5)
            {
                return Ok(());
            }
            if key == "material_filter" && record.ty().starts_with("GreasePencil") && record.ty().ends_with("ModifierData") {
                let assigned = self.document().object(h.owner()).is_some_and(|object| {
                    object.material_slots.iter().any(|slot| slot.material == target.old())
                });
                if !assigned {
                    return Err(ShimError::value("material filter must use an object material"));
                }
            }
        }
        if record.ty() == "Scene" && key == "background_set" {
            let mut cursor = target;
            let mut visited = HashSet::new();
            while let Some(scene) = cursor {
                if self.value(scene)?.ty() != "Scene" {
                    return Err(ShimError::value("background_set expects a Scene"));
                }
                if scene == h || !visited.insert(scene.old()) {
                    return Ok(());
                }
                cursor = self.ptr(scene, "background_set")?;
            }
        }
        let generated_first = self.value(h)?.ty() == "bNode" && key != "node_tree";
        if generated_first && self.set_generated_rna_pointer(h, key, target)? {
            return Ok(());
        }
        let Some(spec) = pointer_write_spec(self.value(h)?, key) else {
            return if !generated_first && self.set_generated_rna_pointer(h, key, target)? {
                Ok(())
            } else {
                Err(ShimError::read_only(format!("{}.{key} is not a writable pointer property", self.value(h)?.ty())))
            };
        };
        self.writable(h)?;
        self.check_driven(h, key)?;
        if let Some(target) = target {
            self.value(target)?;
            self.paths_validate_pointer_target(h, target, spec.check)?;
            if target.key == h.key {
                return Err(ShimError::value("a pointer cannot point at itself"));
            }
            if spec.parent_cycle && self.paths_parent_would_cycle(h, target)? {
                return Err(ShimError::value("pointer would create a parent cycle"));
            }
        }
        let value_ty = self.value(h)?.ty().to_owned();
        if matches!(value_ty.as_str(), "RigidBodyWorld" | "EffectorWeights") {
            return self.rigid_collection_set(h, &spec.field, target);
        }
        if value_ty == "PartDeflect" && key == "texture" {
            return self.rigid_field_texture_set(h, target);
        }
        if value_ty == "bNode" && key == "node_tree" && let Some(target) = target {
            self.validate_node_group(h, target)?;
        }
        if key == "action"
            && self.value(h)?.follow("data").is_some_and(|data| data.ty() == "bActionConstraint")
        {
            return self.action_binding_set(h, target, false);
        }
        if target.is_none()
            && matches!(spec.check, TargetCheck::ObjectData)
            && self.value(h)?.int("type") != 0
        {
            return Err(ShimError::value("only Empty objects may clear Object.data"));
        }
        let direct_collection = value_ty == "Object"
            && matches!(key, "receiver_collection" | "blocker_collection")
            && self.value(h)?.field(key).is_none();
        let constraint_data = if let Some(data_field) = animation::constraint_target_field(self.value(h)?, key) {
            let data_old = self.value(h)?.ptr("data");
            if data_old == 0 {
                return Err(ShimError::missing("constraint has no typed data"));
            }
            Some((Key::data(h.owner(), data_old), data_field))
        } else {
            None
        };
        let new_mesh = if value_ty == "Object" && key == "data" {
            match target {
                Some(target) if self.value(target)?.ty() == "Mesh" => Some(target.old()),
                _ => None,
            }
        } else {
            None
        };
        let key_owner = h.key;
        let address = target.map_or(0, Handle::old);
        if let Some((data_key, data_field)) = constraint_data {
            return self.edit(move |e| {
                if key == "target" {
                    super::rig_constraints::update_curve_constraint_flag(e, key_owner, key, address)?;
                }
                e.ptr(data_key, data_field, address)
            });
        }
        if direct_collection {
            let owner = h.owner();
            let field = key.to_owned();
            return self.edit(move |e| {
                let light_linking = e.value(key_owner)?.ptr("light_linking");
                let link_key = if light_linking == 0 {
                    if address == 0 {
                        return Ok(());
                    }
                    let link = e.add(owner, "LightLinking", 1)?;
                    e.ptr(key_owner, "light_linking", link.old)?;
                    link
                } else {
                    Key::data(owner, light_linking)
                };
                e.ptr(link_key, &field, address)
            });
        }
        let field = spec.field;
        let old_address = self.value(h)?.ptr(&field);
        let update_object_data_users =
            matches!(spec.check, TargetCheck::ObjectData) && old_address != address;
        // Assigning a hook's object binds it at the current transforms.
        let hook_bind = if value_ty == "HookModifierData" && field == "object" && address != 0 {
            let bone = self.value(h)?.string("subtarget");
            Some(self.hook_bind(h, address, bone)?)
        } else {
            None
        };
        let preserve_plan = value_ty == "Scene" && key == "camera";
        let reset_parentinv = value_ty == "Object" && key == "parent";
        let update_constraint = value_ty == "bConstraint" && key == "space_object";
        let edit = move |e: &mut super::Edit<'_>| {
            if update_constraint {
                super::rig_constraints::update_curve_constraint_flag(e, key_owner, key, address)?;
            }
            e.ptr(key_owner, &field, address)?;
            if let Some(bind) = hook_bind {
                e.floats(key_owner, "parentinv", &bind)?;
            } else if reset_parentinv
                && e.value(key_owner)
                    .is_ok_and(|v| v.field("parentinv").is_some())
            {
                const IDENT4: [f32; 16] = [
                    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
                ];
                e.floats(key_owner, "parentinv", &IDENT4)?;
            }
            if update_object_data_users {
                if old_address != 0 {
                    let old_key = Key::id(old_address);
                    if let Ok(old_val) = e.value(old_key)
                        && old_val.field("id.us").is_some()
                    {
                        let min_us = i64::from(old_val.int("id.flag") & 512 != 0);
                        let next_us = old_val.int("id.us").saturating_sub(1).max(min_us);
                        e.int(old_key, "id.us", next_us)?;
                    }
                }
                if address != 0 {
                    let new_key = Key::id(address);
                    if let Ok(new_val) = e.value(new_key)
                        && new_val.field("id.us").is_some()
                    {
                        let next_us = new_val.int("id.us").saturating_add(1);
                        e.int(new_key, "id.us", next_us)?;
                    }
                }
            }
            if let Some(mesh_id) = new_mesh {
                super::shader_slots::sync_object_to_mesh(e, key_owner.old(), mesh_id)?;
            }
            Ok(())
        };
        if update_object_data_users
            && let Some(data) = target
            && self.value(data)?.ty() == "bArmature"
        {
            self.transaction(|engine| {
                engine.edit_with_revs(false, preserve_plan, edit)?;
                engine.ensure_object_pose(h)?;
                Ok(())
            })?;
        } else {
            self.edit_with_revs(false, preserve_plan, edit)?;
        }
        if value_ty == "bNode" && key == "node_tree" {
            self.sync_group_node_sockets(h, target)?;
        }
        Ok(())
    }

    /// A group node takes a tree of its own type that does not contain the node's tree.
    fn validate_node_group(&self, node: Handle, group: Handle) -> Result<()> {
        let Some(expected) = group_tree_type(self.value(node)?) else { return Ok(()); };
        let actual = self.value(group)?.string("idname");
        if actual != expected {
            return Err(ShimError::value(format!(
                "a group node of this tree takes a {expected}, not a {actual}"
            )));
        }
        let mut seen = HashSet::new();
        let mut stack = vec![group.old()];
        while let Some(tree) = stack.pop() {
            if tree == node.owner() {
                return Err(ShimError::value("a node group cannot contain itself"));
            }
            if seen.insert(tree)
                && let Ok(tree) = self.handle(Key::id(tree))
            {
                stack.extend(
                    self.value(tree)?
                        .list("nodes")
                        .filter(|n| n.string("idname").ends_with("NodeGroup"))
                        .map(|n| n.ptr("id"))
                        .filter(|id| *id != 0),
                );
            }
        }
        Ok(())
    }

    pub(super) fn data_collection_items_for_outliner(&self, plural: &str) -> Vec<Handle> {
        let Some((code, _)) = main_collection(plural) else { return Vec::new(); };
        self.document().ids(code).filter_map(|value| self.handle(Key::id(value.old())).ok()).collect()
    }

    pub fn data_collection_for_id(&self, id: Handle) -> Result<&'static str> {
        let raw = self.value(id)?;
        let name = raw.string("id.name");
        let code = name.get(..2).ok_or_else(|| ShimError::value("expected an ID record"))?;
        if code == "KE" { return Ok("shape_keys"); }
        DATA_COLLECTIONS.iter().find_map(|&(collection, id_code, _)| (id_code == code).then_some(collection))
            .ok_or_else(|| ShimError::unsupported(format!("no bpy.data collection for {code}")))
    }

    /// List the handles in a collection property, including nested lists and
    /// pointer arrays (objects, collections, nodes, sockets, modifiers, F-Curves).
    pub fn collection_items(&self, h: Handle, key: &str) -> Result<Vec<Handle>> {
        let value = self.value(h)?;
        self.paths_collection_items_opt(h, key)?.ok_or_else(|| {
            ShimError::missing(format!("{} has no collection property '{key}'", value.ty()))
        })
    }

    fn paths_resolve_leaf(&self, steps: &[Step]) -> Result<Leaf> {
        let (root, pos) = split_root(steps);
        self.paths_resolve_from(&steps[pos..], root, None)
    }

    fn paths_resolve_from(&self, steps: &[Step], root: Root, start: Option<Handle>) -> Result<Leaf> {
        let mut pos = 0;
        #[derive(Clone, Copy)]
        enum Location {
            Handle(Handle),
            Data,
            Context,
        }
        let mut location = if let Some(handle) = start {
            Location::Handle(handle)
        } else { match root {
            Root::Scene => {
                let handle = self.active_scene()?;
                if pos >= steps.len() {
                    return Ok(Leaf::Handle(handle));
                }
                Location::Handle(handle)
            }
            Root::Data => Location::Data,
            Root::Context => Location::Context,
        }};
        if pos >= steps.len() {
            return match location {
                Location::Handle(handle) => Ok(Leaf::Handle(handle)),
                _ => Err(ShimError::invalid("RNA path names a root, not a handle")),
            };
        }
        loop {
            match location {
                Location::Data => {
                    let Step::Field(name) = steps
                        .get(pos)
                        .ok_or_else(|| ShimError::invalid("incomplete RNA path"))?
                    else {
                        return Err(ShimError::invalid("expected a data collection name"));
                    };
                    if main_collection(name).is_some() {
                        let selected = steps.get(pos + 1).ok_or_else(|| {
                            ShimError::invalid(format!(
                                "data collection '{name}' needs an index or key"
                            ))
                        })?;
                        let handle = self.paths_select_main_collection(name, selected)?;
                        pos += 2;
                        if pos >= steps.len() {
                            return Ok(Leaf::Handle(handle));
                        }
                        location = Location::Handle(handle);
                    } else {
                        return Ok(Leaf::DataProperty {
                            name: name.clone(),
                            rest: steps[pos + 1..].to_vec(),
                        });
                    }
                }
                Location::Context => {
                    let Step::Field(key) = steps
                        .get(pos)
                        .ok_or_else(|| ShimError::invalid("incomplete context path"))?
                    else {
                        return Err(ShimError::invalid("expected a context property"));
                    };
                    let next = match key.as_str() {
                        "blend_data" | "data" => {
                            pos += 1;
                            location = Location::Data;
                            if pos >= steps.len() {
                                return Err(ShimError::invalid(
                                    "context data root is not a handle",
                                ));
                            }
                            continue;
                        }
                        "scene" => self.active_scene()?,
                        "active_object" | "object" => self
                            .active_object()
                            .ok_or_else(|| ShimError::missing("context has no active object"))?,
                        "camera" => {
                            let scene = self.active_scene()?;
                            self.ptr(scene, "camera")?
                                .ok_or_else(|| ShimError::missing("active scene has no camera"))?
                        }
                        "world" => {
                            let scene = self.active_scene()?;
                            self.ptr(scene, "world")?
                                .ok_or_else(|| ShimError::missing("active scene has no world"))?
                        }
                        "collection" => {
                            let scene = self.active_scene()?;
                            self.ptr(scene, "collection")?.ok_or_else(|| {
                                ShimError::missing("active scene has no collection")
                            })?
                        }
                        "view_layer" => self.view_layer()?,
                        "selected_objects" => {
                            let selected = steps.get(pos + 1).ok_or_else(|| {
                                ShimError::invalid("selected_objects needs an index or key")
                            })?;
                            let items = self.selected_objects()?;
                            let handle =
                                self.paths_select_item(&items, selected, "selected_objects")?;
                            pos += 2;
                            if pos >= steps.len() {
                                return Ok(Leaf::Handle(handle));
                            }
                            location = Location::Handle(handle);
                            continue;
                        }
                        _ => {
                            return Err(ShimError::missing(format!(
                                "context has no property '{key}'"
                            )));
                        }
                    };
                    pos += 1;
                    if pos >= steps.len() {
                        return Ok(Leaf::Handle(next));
                    }
                    location = Location::Handle(next);
                }
                Location::Handle(mut handle) => {
                    while pos < steps.len() {
                        match &steps[pos] {
                            Step::Field(key) => {
                                let value_ty = self.value(handle)?.ty();
                                let is_slot_list = (key == "material_slots"
                                    && value_ty == "Object")
                                    || (key == "materials" && matches!(value_ty, "Mesh" | "Curve" | "Curves" | "Volume" | "MetaBall" | "PointCloud"));
                                if is_slot_list
                                    && matches!(
                                        steps.get(pos + 1),
                                        Some(Step::Index(_) | Step::Key(_))
                                    )
                                {
                                    let slot =
                                        self.paths_select_material_slot(handle, &steps[pos + 1])?;
                                    let slot = slot.ok_or_else(|| {
                                        ShimError::missing(format!(
                                            "material slot in '{key}' is empty"
                                        ))
                                    })?;
                                    handle = slot;
                                    pos += 2;
                                    if matches!(
                                        steps.get(pos),
                                        Some(Step::Field(field)) if field == "material"
                                    ) {
                                        pos += 1;
                                    }
                                    continue;
                                }
                                if matches!(steps.get(pos + 1), Some(Step::Index(_) | Step::Key(_)))
                                    && let Some(items) =
                                        self.paths_collection_items_opt(handle, key)?
                                {
                                    let selected =
                                        self.paths_select_item(&items, &steps[pos + 1], key)?;
                                    handle = selected;
                                    pos += 2;
                                    continue;
                                }
                                let mut matched = false;
                                let mut prefix = String::new();
                                let mut j = pos;
                                while j < steps.len() && j - pos < 6 {
                                    let Step::Field(part) = &steps[j] else {
                                        break;
                                    };
                                    if !prefix.is_empty() {
                                        prefix.push('.');
                                    }
                                    prefix.push_str(part);
                                    if pointer_field_name(self.value(handle)?, &prefix).is_some() {
                                        if j + 1 == steps.len() {
                                            return Ok(Leaf::Pointer {
                                                handle,
                                                key: prefix,
                                            });
                                        }
                                        let target =
                                            self.ptr(handle, &prefix)?.ok_or_else(|| {
                                                ShimError::missing(format!(
                                                    "null pointer '{prefix}' in RNA path"
                                                ))
                                            })?;
                                        handle = target;
                                        pos = j + 1;
                                        matched = true;
                                        break;
                                    }
                                    j += 1;
                                }
                                if matched {
                                    continue;
                                }
                                return Ok(Leaf::Property {
                                    handle,
                                    steps: steps[pos..].to_vec(),
                                });
                            }
                            Step::Key(_) => {
                                // obj["custom"] reaches ID properties through
                                // paths_get_property_json/paths_set_property_json.
                                return Ok(Leaf::Property {
                                    handle,
                                    steps: steps[pos..].to_vec(),
                                });
                            }
                            Step::Index(_) => {
                                return Err(ShimError::invalid(
                                    "cannot index a struct handle directly",
                                ));
                            }
                        }
                    }
                    return Ok(Leaf::Handle(handle));
                }
            }
        }
    }

    fn paths_select_main_collection(&self, name: &str, selected: &Step) -> Result<Handle> {
        let (code, kind) =
            main_collection(name).ok_or_else(|| ShimError::missing("unknown data collection"))?;
        match selected {
            Step::Index(index) => {
                let handles: Vec<Handle> = if let Some(kind) = kind {
                    self.items(kind)
                } else {
                    self.document()
                        .ids(code)
                        .filter_map(|v| self.handle(Key::id(v.old())).ok())
                        .collect()
                };
                let resolved = resolve_index(*index, handles.len())?;
                Ok(handles[resolved])
            }
            Step::Key(wanted) => self
                .paths_find_code_by_name(code, wanted)
                .map_err(|_| ShimError::missing(format!("{name} has no item named {wanted:?}"))),
            Step::Field(_) => Err(ShimError::invalid(format!("{name} needs an index or key"))),
        }
    }

    fn paths_select_item(&self, items: &[Handle], step: &Step, what: &str) -> Result<Handle> {
        match step {
            Step::Index(index) => {
                let resolved = resolve_index(*index, items.len())?;
                Ok(items[resolved])
            }
            Step::Key(wanted) => {
                for &handle in items {
                    if self.paths_item_matches_name(handle, wanted)? {
                        return Ok(handle);
                    }
                }
                Err(ShimError::missing(format!(
                    "{what} has no item named {wanted:?}"
                )))
            }
            Step::Field(_) => Err(ShimError::invalid(format!("{what} needs an index or key"))),
        }
    }

    fn paths_item_matches_name(&self, h: Handle, wanted: &str) -> Result<bool> {
        let value = self.value(h)?;
        let document = self.document();
        let is_id = document.id_block_meta(h.old()).is_some();
        if is_id && value.id_name() == wanted {
            return Ok(true);
        }
        if super::vse::record_type(value) == "Strip" {
            return Ok(super::vse::name(value) == wanted);
        }
        for field in ["name", "identifier", "idname", "modifier.name", "id.name"] {
            if value.field(field).is_some() && value.string(field) == wanted {
                return Ok(true);
            }
        }
        Ok(value.ty() == "bNode" && value.string("label") == wanted)
    }

    fn paths_handle_name_json(&self, h: Handle) -> Result<Json> {
        let value = self.value(h)?;
        let is_id = self.document().id_block_meta(h.old()).is_some();
        if is_id {
            let name = value.id_name();
            return Ok(if name.is_empty() {
                Json::Null
            } else {
                Json::String(name.to_owned())
            });
        }
        for field in ["name", "identifier", "modifier.name", "idname"] {
            if value.field(field).is_some() {
                let name = value.string(field);
                if !name.is_empty() {
                    return Ok(Json::String(name.to_owned()));
                }
            }
        }
        Ok(Json::Null)
    }

    fn paths_pointer_name_json(&self, h: Handle, key: &str) -> Result<Json> {
        let Some(target) = self.ptr(h, key)? else {
            return Ok(Json::Null);
        };
        let target_value = self.value(target)?;
        let is_id = self.document().id_block_meta(target.old()).is_some();
        if is_id || target_value.field("id.name").is_some() {
            let name = target_value.id_name();
            return Ok(if name.is_empty() {
                Json::Null
            } else {
                Json::String(name.to_owned())
            });
        }
        if let Json::String(name) = self.paths_handle_name_json(target)? {
            return Ok(Json::String(name));
        }
        if let Ok(owner_handle) = self.handle(Key::id(target.owner())) {
            let owner_value = self.value(owner_handle)?;
            let name = owner_value.id_name();
            if !name.is_empty() {
                return Ok(Json::String(name.to_owned()));
            }
        }
        let ty = target_value.ty();
        Ok(if ty.is_empty() {
            Json::Null
        } else {
            Json::String(ty.to_owned())
        })
    }

    fn paths_get_dna_json(&self, handle: Handle, path: &str) -> Result<Option<Json>> {
        let value = self.value(handle)?;
        let Some(field) = value.field(path) else {
            return Ok(None);
        };
        let ty = field.ty();
        if ty == "char" {
            if field.bytes().len() <= 1 {
                return Ok(None);
            }
            return Ok(Some(Json::String(value.string(path).to_owned())));
        }
        let pointer = field.bytes().len() == value.header().pointer_size && !is_scalar_ty(ty);
        if pointer {
            return Ok(None);
        }
        let floats = matches!(ty, "float" | "double");
        let integers = matches!(
            ty,
            "uchar"
                | "short"
                | "ushort"
                | "int"
                | "uint"
                | "int8_t"
                | "int16_t"
                | "int32_t"
                | "int64_t"
                | "uint8_t"
                | "uint16_t"
                | "uint32_t"
                | "uint64_t"
                | "bool"
        );
        if !floats && !integers {
            return Ok(None);
        }
        let mut items = Vec::new();
        let mut index = 0usize;
        while let Some(element) = field.at(index) {
            if floats {
                let f = element.float("");
                items.push(if f.is_finite() { json!(f) } else { json!(0.0) });
            } else {
                items.push(json!(element.int("")));
            }
            index += 1;
        }
        if items.is_empty() {
            return Ok(None);
        }
        Ok(Some(if items.len() == 1 {
            items.remove(0)
        } else {
            Json::Array(items)
        }))
    }

    /// Resolve an RNA property path relative to a context override's handle.
    fn operator_leaf(&self, handle: Handle, path: &str) -> Result<Leaf> {
        self.paths_resolve_from(&parse_path(path)?, Root::Scene, Some(handle))
    }

    pub fn operator_path_get(&self, handle: Handle, path: &str) -> Result<Json> {
        if let Some((index, MaterialSlotField::Link)) = indexed_material_slot_field(path)
            && self.kind(handle)? == Kind::Object
        {
            return Ok(json!(self.material_slot_link(handle, index)?));
        }
        match self.operator_leaf(handle, path)? {
            Leaf::Property { handle, steps } => self.paths_get_property_json(handle, &steps),
            _ => Err(ShimError::unsupported(format!("'{path}' is not a scalar or array RNA property"))),
        }
    }

    pub fn operator_path_set(&mut self, handle: Handle, path: &str, value: Json) -> Result<bool> {
        if let Some((index, MaterialSlotField::Link)) = indexed_material_slot_field(path)
            && self.kind(handle)? == Kind::Object
        {
            let link = value.as_str().ok_or_else(|| ShimError::value("MaterialSlot.link expects an enum string"))?;
            self.set_material_slot_link(handle, index, link)?;
            return Ok(true);
        }
        match self.operator_leaf(handle, path)? {
            Leaf::Property { handle, steps } => {
                self.paths_set_property_json(handle, &steps, value)?;
                Ok(!matches!(steps.first(), Some(Step::Key(_))))
            }
            _ => Err(ShimError::unsupported(format!("'{path}' is not a writable scalar or array RNA property"))),
        }
    }

    fn material_pointer_slot(&self, handle: Handle, path: &str) -> Result<Option<usize>> {
        let index = match (path, indexed_material_slot_field(path)) {
            ("active_material", _) => None,
            (_, Some((index, MaterialSlotField::Material))) => Some(index),
            _ => return Ok(None),
        };
        let object = self.value(handle)?;
        Ok((object.ty() == "Object").then(|| index.unwrap_or_else(|| object.int("actcol").max(1) as usize - 1)))
    }

    pub fn operator_path_pointer(&self, handle: Handle, path: &str) -> Result<Option<Handle>> {
        if let Some(index) = self.material_pointer_slot(handle, path)? {
            let slot = self.material_slots(handle)?.get(index).copied();
            return if path == "active_material" { Ok(slot.flatten()) } else {
                slot.ok_or_else(|| ShimError::range(format!("material slot index {index} out of range")))
            };
        }
        let Leaf::Pointer { handle, key } = self.operator_leaf(handle,path)? else { return Ok(None); };
        self.ptr(handle,&key)
    }

    pub(super) fn operator_path_rebind(&mut self, handle: Handle, path: &str, target: Handle) -> Result<()> {
        if let Some(index) = self.material_pointer_slot(handle, path)? {
            return self.set_material_slot(handle, index, Some(target));
        }
        let Leaf::Pointer { handle, key } = self.operator_leaf(handle,path)? else {
            return Err(ShimError::value(format!("'{path}' is not an ID pointer")));
        };
        let spec = pointer_write_spec(self.value(handle)?,&key)
            .ok_or_else(|| ShimError::unsupported(format!("cannot rebind ID pointer '{path}'")))?;
        self.edit(|edit| edit.ptr(handle.key,&spec.field,target.old()))
    }

    pub fn operator_path_is_pointer(&self, handle: Handle, path: &str) -> bool {
        self.material_pointer_slot(handle, path).is_ok_and(|index| index.is_some())
            || matches!(self.operator_leaf(handle,path),Ok(Leaf::Pointer {..}))
    }

    pub fn operator_path_set_pointer(&mut self,handle:Handle,path:&str,target:Handle)->Result<()> {
        self.outliner_override_rebind(handle,path,Some(target))
    }

    pub fn operator_copy_pointer(&mut self, handle:Handle, path:&str, target:Option<Handle>)->Result<()> {
        self.outliner_override_rebind(handle,path,target)
    }

    pub(super) fn outliner_override_rebind(&mut self, handle: Handle, path: &str, target: Option<Handle>) -> Result<()> {
        if let Some(index) = self.material_pointer_slot(handle, path)? {
            return self.set_material_slot(handle, index, target);
        }
        let Leaf::Pointer { handle, key } = self.operator_leaf(handle, path)? else {
            return Err(ShimError::value(format!("'{path}' is not an ID pointer")));
        };
        self.set_ptr(handle, &key, target)
    }

    pub fn operator_path_set_id(&mut self, handle: Handle, path: &str, name: &str) -> Result<()> {
        if let Some(index) = self.material_pointer_slot(handle, path)? {
            return self.set_material_slot(handle, index, self.find(Kind::Material, name).ok());
        }
        let Leaf::Pointer { handle, key } = self.operator_leaf(handle, path)? else {
            return Err(ShimError::value(format!("'{path}' is not an ID pointer")));
        };
        let spec = pointer_write_spec(self.value(handle)?, &key)
            .ok_or_else(|| ShimError::unsupported(format!("unsupported ID pointer '{path}'")))?;
        let target = self.paths_pointer_target_by_name(handle, &spec, name).ok();
        self.set_ptr(handle, &key, target)
    }

    pub fn operator_path_float_bounds(&self, handle:Handle,path:&str)->Result<Option<(f64,f64)>> {
        if let Leaf::Property {handle,steps}=self.operator_leaf(handle,path)?
            && let Some(key)=steps_are_fields(&steps)
        {
            return Ok(super::properties::operator_float_bounds(self.value(handle)?,&key));
        }
        Ok(None)
    }

    pub fn operator_path_int_bounds(&self, handle: Handle, path: &str) -> Result<Option<(i64, i64)>> {
        if let Leaf::Property { handle, steps } = self.operator_leaf(handle, path)?
            && let Some(key) = steps_are_fields(&steps)
        {
            return Ok(super::properties::operator_int_bounds(self.value(handle)?, &key));
        }
        Ok(None)
    }

    pub fn operator_path_enum(&self, handle: Handle, path: &str) -> Result<&'static [(&'static str, i64)]> {
        if let Leaf::Property { handle, steps } = self.operator_leaf(handle, path)?
            && let Some(key) = steps_are_fields(&steps)
            && let Some(items) = super::properties::operator_enum(self.value(handle)?, &key)
        {
            return Ok(items);
        }
        Err(ShimError::unsupported(format!("unsupported enum property '{path}'")))
    }

    fn paths_get_property_json(&self, handle: Handle, steps: &[Step]) -> Result<Json> {
        let Some(Step::Field(_)) = steps.first() else {
            if let Some(Step::Key(key)) = steps.first() {
                let value = self.idprop_get(handle, key)?;
                return fold_get(value, &steps[1..]);
            }
            return Err(ShimError::invalid("empty property path"));
        };
        let mut field_count = 0usize;
        while matches!(steps.get(field_count), Some(Step::Field(_))) {
            field_count += 1;
        }
        let base = steps[..field_count]
            .iter()
            .filter_map(|step| match step {
                Step::Field(name) => Some(name.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(".");
        let value = match self.get_json(handle, &base) {
            Ok(value) => value,
            Err(error) => {
                if let Some(items) = self.paths_collection_items_opt(handle, &base)? {
                    let mut names = Vec::with_capacity(items.len());
                    for (index, &item) in items.iter().enumerate() {
                        match self.paths_handle_name_json(item)? {
                            Json::String(name) => names.push(Json::String(name)),
                            _ => names.push(json!(index)),
                        }
                    }
                    Json::Array(names)
                } else if let Some(value) = self.paths_get_dna_json(handle, &base)? {
                    value
                } else {
                    return Err(error);
                }
            }
        };
        fold_get(value, &steps[field_count..])
    }

    fn paths_set_property_json(
        &mut self,
        handle: Handle,
        steps: &[Step],
        value: Json,
    ) -> Result<()> {
        let Some(Step::Field(_)) = steps.first() else {
            if let Some(Step::Key(key)) = steps.first() {
                if steps.len() == 1 {
                    return self.idprop_set(handle, key, value);
                }
                let mut current = self.idprop_get(handle, key)?;
                fold_set(&mut current, &steps[1..], value)?;
                return self.idprop_set(handle, key, current);
            }
            return Err(ShimError::invalid("empty property path"));
        };
        let mut field_count = 0usize;
        while matches!(steps.get(field_count), Some(Step::Field(_))) {
            field_count += 1;
        }
        let base = steps[..field_count]
            .iter()
            .filter_map(|step| match step {
                Step::Field(name) => Some(name.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(".");
        if field_count == steps.len() {
            self.set_json(handle, &base, value)
        } else {
            let mut current = self.get_json(handle, &base)?;
            let index = current
                .as_array()
                .and_then(|array| match &steps[field_count..] {
                    [Step::Index(index)] => resolve_index(*index, array.len())
                        .ok()
                        .and_then(|index| i32::try_from(index).ok()),
                    _ => None,
                });
            fold_set(&mut current, &steps[field_count..], value)?;
            self.set_json_indexed(handle, &base, current, index)
        }
    }

    fn paths_data_property_json(&self, name: &str) -> Result<Json> {
        match name {
            "filepath" => Ok(Json::String(self.file_path())),
            "use_autopack" => Ok(Json::Bool(self.paths_use_autopack())),
            "is_saved" => Ok(Json::Bool(!self.file_path().is_empty())),
            "version" => {
                let version = self.version();
                let mut parts = version.split('.');
                let major = parts.next().and_then(|p| p.parse::<u64>().ok());
                let minor = parts.next().and_then(|p| p.parse::<u64>().ok());
                let patch = parts.next().and_then(|p| p.parse::<u64>().ok());
                match (major, minor, patch) {
                    (Some(a), Some(b), Some(c)) => Ok(json!([a, b, c])),
                    _ => Err(ShimError::unsupported("invalid engine version string")),
                }
            }
            _ => Err(ShimError::missing(format!(
                "bpy.data has no property '{name}'"
            ))),
        }
    }

    fn paths_set_data_property(&mut self, name: &str, value: Json) -> Result<()> {
        match name {
            "filepath" => match value {
                Json::String(path) => self.file_set_filepath(Some(&path)),
                Json::Null => self.file_set_filepath(None),
                _ => Err(ShimError::value("data.filepath expects a string or null")),
            },
            "use_autopack" => {
                let flag = value
                    .as_bool()
                    .ok_or_else(|| ShimError::value("data.use_autopack expects a boolean"))?;
                self.paths_set_use_autopack(flag)
            }
            "is_saved" | "version" => Err(ShimError::read_only(format!(
                "bpy.data.{name} is read-only"
            ))),
            _ => Err(ShimError::missing(format!(
                "bpy.data has no property '{name}'"
            ))),
        }
    }

    pub fn use_autopack(&self) -> bool {
        self.paths_use_autopack()
    }

    pub fn set_use_autopack(&mut self, enabled: bool) -> Result<()> {
        self.paths_set_use_autopack(enabled)
    }

    fn paths_use_autopack(&self) -> bool {
        self.document()
            .ids("GLOB")
            .next()
            .is_some_and(|glob| glob.int("fileflags") & G_FILE_AUTOPACK != 0)
    }

    /// Remap every `//...` Blender-relative filepath stored in datablocks from `from_dir`
    /// to `to_dir` (`BLO_WRITE_PATH_REMAP_RELATIVE` parity for Save-As / Save-Copy).
    pub fn remap_relative_paths(
        &mut self,
        from_dir: &std::path::Path,
        to_dir: &std::path::Path,
    ) -> Result<usize> {
        let edits = self.relative_path_edits(from_dir, to_dir);
        self.apply_relative_path_edits(edits)
    }

    /// Overlay only the fixed-width paths for Save Copy. No transaction,
    /// evaluation, dirty-state changes, or live cache rollback are needed.
    pub fn remapped_save_copy(
        &self,
        from_dir: &std::path::Path,
        to_dir: &std::path::Path,
    ) -> Result<Option<Blend<'static>>> {
        let edits = self.relative_path_edits(from_dir, to_dir);
        if edits.is_empty() {
            return Ok(None);
        }
        let file = self.document();
        let mut edit = Edit::new(file);
        Self::stage_relative_paths(&mut edit, edits)?;
        let delta = edit.finish_meta()?.delta;
        if delta.is_empty() {
            Ok(None)
        } else {
            Ok(Some(file.with_delta(delta)?))
        }
    }

    fn relative_path_edits(
        &self,
        from_dir: &std::path::Path,
        to_dir: &std::path::Path,
    ) -> Vec<(Key, &'static str, String)> {
        let from_norm = clean_lexical_path(from_dir);
        let to_norm = clean_lexical_path(to_dir);
        if from_norm.as_os_str().is_empty()
            || to_norm.as_os_str().is_empty()
            || from_norm == to_norm
        {
            return Vec::new();
        }

        let mut edits = Vec::new();
        {
            let file = self.document();
            let mut consider = |key: Key, field: &'static str, stored: &str| {
                if let Some(remapped) = remap_blender_relative(stored, &from_norm, &to_norm)
                    && remapped != stored
                {
                    edits.push((key, field, remapped));
                }
            };

            // Image.filepath + Image.packedfiles[].filepath
            for im in file.ids("IM") {
                if im.ptr("id.lib") != 0 {
                    continue;
                }
                let owner = im.old();
                if im.field("filepath").is_some() {
                    consider(Key::id(owner), "filepath", im.string("filepath"));
                } else if im.field("name").is_some() {
                    consider(Key::id(owner), "name", im.string("name"));
                }
                for pf in im.list("packedfiles") {
                    if pf.field("filepath").is_some() {
                        consider(
                            Key::data(owner, pf.old()),
                            "filepath",
                            pf.string("filepath"),
                        );
                    }
                }
            }
            // Volume, VFont, bSound, CacheFile, Text
            for code in ["VO", "VF", "SO", "CF", "TX"] {
                for id in file.ids(code) {
                    if id.ptr("id.lib") != 0 {
                        continue;
                    }
                    if id.field("filepath").is_some() {
                        consider(Key::id(id.old()), "filepath", id.string("filepath"));
                    }
                }
            }
            // MovieClip
            for mc in file.ids("MC") {
                if mc.ptr("id.lib") != 0 {
                    continue;
                }
                if mc.field("filepath").is_some() {
                    consider(Key::id(mc.old()), "filepath", mc.string("filepath"));
                } else if mc.field("name").is_some() {
                    consider(Key::id(mc.old()), "name", mc.string("name"));
                }
            }
            // Library
            for li in file.ids("LI") {
                if li.field("filepath").is_some() {
                    consider(Key::id(li.old()), "filepath", li.string("filepath"));
                }
                if li.field("name").is_some() {
                    consider(Key::id(li.old()), "name", li.string("name"));
                }
            }
            // Scene render output path (r.pic)
            for sc in file.ids("SC") {
                if sc.ptr("id.lib") != 0 {
                    continue;
                }
                if sc.field("r.pic").is_some() {
                    consider(Key::id(sc.old()), "r.pic", sc.string("r.pic"));
                }
            }
            // Object modifiers carrying external cache filepaths
            for ob in file.objects_with_any_pointer(["modifiers.first"]) {
                if ob.ptr("id.lib") != 0 {
                    continue;
                }
                let owner = ob.old();
                for md in ob.list("modifiers") {
                    if md.field("filepath").is_some() {
                        consider(
                            Key::data(owner, md.old()),
                            "filepath",
                            md.string("filepath"),
                        );
                    }
                    if let Some(domain) = md.follow("domain")
                        && domain.field("cache_directory").is_some()
                    {
                        consider(
                            Key::data(owner, domain.old()),
                            "cache_directory",
                            domain.string("cache_directory"),
                        );
                    }
                    if let Some(pc) = md.follow("point_cache")
                        && pc.field("filepath").is_some()
                    {
                        consider(
                            Key::data(owner, pc.old()),
                            "filepath",
                            pc.string("filepath"),
                        );
                    }
                }
            }
        }

        edits
    }

    fn apply_relative_path_edits(&mut self, edits: Vec<(Key, &'static str, String)>) -> Result<usize> {
        if edits.is_empty() {
            return Ok(0);
        }
        let count = edits.len();
        self.edit(move |edit| Self::stage_relative_paths(edit, edits))?;
        Ok(count)
    }

    fn stage_relative_paths(edit: &mut Edit<'_>, paths: Vec<(Key, &'static str, String)>) -> Result<()> {
        for (key, field, value) in paths {
            let cap = edit.value(key).ok()
                .and_then(|v| v.field(field)).map_or(0, |f| f.bytes().len());
            if cap > 1 && value.len() < cap {
                edit.string(key, field, &value)?;
            }
        }
        Ok(())
    }

    /// Pack all external unpacked files (images, fonts, sounds) into the document
    /// when `D.use_autopack` (`G_FILE_AUTOPACK`) is enabled.
    pub fn pack_all_external(&mut self) -> Result<usize> {
        let base_dir = self
            .doc
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(std::path::PathBuf::from);
        let resolve = |raw: &str| -> Option<std::path::PathBuf> {
            if raw.is_empty() {
                return None;
            }
            if let Some(rel) = raw.strip_prefix("//") {
                let dir = base_dir.as_ref()?;
                return Some(clean_lexical_path(&dir.join(rel)));
            }
            Some(std::path::PathBuf::from(raw))
        };

        let mut packed = 0usize;
        // 1. Pack unpacked external images
        let image_handles: Vec<Handle> = self.items(super::Kind::Image);
        for handle in image_handles {
            if self.image_packed_bytes(handle)?.is_some() {
                continue;
            }
            let (source, filepath, is_linked) = {
                let v = self.value(handle)?;
                let fp = if v.field("filepath").is_some() {
                    v.string("filepath").to_owned()
                } else {
                    v.string("name").to_owned()
                };
                (v.int("source"), fp, v.ptr("id.lib") != 0)
            };
            // Skip linked or generated (source == 4) images
            if is_linked || source == 4 || filepath.is_empty() {
                continue;
            }
            let Some(disk_path) = resolve(&filepath) else {
                continue;
            };
            let Ok(bytes) = std::fs::read(&disk_path) else {
                continue;
            };
            self.set_image_packed_bytes(handle, &bytes)?;
            packed += 1;
        }

        // 2. Pack unpacked external fonts (VF) and sounds (SO)
        let mut generic_packs: Vec<(u64, Vec<u8>)> = Vec::new();
        {
            let file = self.document();
            for code in ["VF", "SO"] {
                for id in file.ids(code) {
                    if id.ptr("id.lib") != 0 || id.ptr("packedfile") != 0 {
                        continue;
                    }
                    let fp = id.string("filepath");
                    let Some(disk_path) = resolve(fp) else {
                        continue;
                    };
                    if let Ok(bytes) = std::fs::read(&disk_path)
                        && bytes.len() <= i32::MAX as usize
                    {
                        generic_packs.push((id.old(), bytes));
                    }
                }
            }
        }
        if !generic_packs.is_empty() {
            let count = generic_packs.len();
            self.edit(move |e| {
                for (owner, bytes) in generic_packs {
                    add_packed_file(e, owner, &bytes)?;
                }
                Ok(())
            })?;
            packed += count;
        }
        Ok(packed)
    }

    /// `VectorFont.pack` / `Sound.pack`: keep the file's bytes in the data-block.
    pub fn pack_file_data(&mut self, id: Handle, bytes: &[u8]) -> Result<()> {
        self.writable(id)?;
        if bytes.len() > i32::MAX as usize {
            return Err(ShimError::range("packed file is too large"));
        }
        self.edit(|e| add_packed_file(e, id.old(), bytes))
    }

    fn paths_set_use_autopack(&mut self, enabled: bool) -> Result<()> {
        let (old, current) = {
            let glob = self
                .document()
                .ids("GLOB")
                .next()
                .ok_or_else(|| ShimError::missing("no FileGlobal"))?;
            (glob.old(), glob.int("fileflags"))
        };
        let next = if enabled {
            current | G_FILE_AUTOPACK
        } else {
            current & !G_FILE_AUTOPACK
        };
        self.edit(move |e| {
            e.int(Key::id(old), "fileflags", next)?;
            Ok(())
        })
    }
    pub(super) fn paths_pointer_target_handle(&self, owner: u64, address: u64) -> Result<Handle> {
        if let Ok(handle) = self.handle(Key::data(owner, address)) {
            return Ok(handle);
        }
        if let Ok(handle) = self.handle(Key::id(address)) {
            return Ok(handle);
        }
        if let Some(found) = owner_of_data(self.document(), address)
            && let Ok(handle) = self.handle(Key::data(found, address))
        {
            return Ok(handle);
        }
        Err(ShimError::missing(format!(
            "pointer target {address:#x} does not exist"
        )))
    }

    fn paths_is_id_handle(&self, h: Handle) -> Result<bool> {
        if h.owner() != h.old() {
            return Ok(false);
        }
        let document = self.document();
        Ok(document.id_block_meta(h.old()).is_some())
    }

    fn paths_effective_kind(&self, h: Handle) -> Result<Kind> {
        let value = self.value(h)?;
        let kind = Kind::from_type(value.ty());
        if kind != Kind::Other {
            return Ok(kind);
        }
        if let Some(block) = self.document().id_block_meta(h.old())
            && let Ok(code) = std::str::from_utf8(&block.code[..2])
            && let Some(kind) = kind_from_code(code)
        {
            return Ok(kind);
        }
        if value.ty() == "ID" || value.field("id.name").is_some() {
            let raw = value.string("id.name");
            if let Some(code) = raw.get(..2)
                && let Some(kind) = kind_from_code(code)
            {
                return Ok(kind);
            }
        }
        Ok(Kind::Other)
    }

    fn paths_validate_pointer_target(
        &self,
        source: Handle,
        target: Handle,
        check: TargetCheck,
    ) -> Result<()> {
        match check {
            TargetCheck::Kinds(kinds) => {
                let kind = self.paths_effective_kind(target)?;
                if !kinds.contains(&kind) {
                    return Err(ShimError::value(format!(
                        "pointer expects {}, got {kind:?}",
                        kinds
                            .iter()
                            .map(|kind| format!("{kind:?}"))
                            .collect::<Vec<_>>()
                            .join(" or ")
                    )));
                }
            }
            TargetCheck::AnyId => {
                if !self.paths_is_id_handle(target)? {
                    return Err(ShimError::value("pointer property expects a datablock ID"));
                }
            }
            TargetCheck::SdnaType(expected) => {
                let got = self.value(target)?.ty();
                if got != expected {
                    return Err(ShimError::value(format!(
                        "pointer expects {expected}, got {got}"
                    )));
                }
            }
            TargetCheck::ObjectData => {
                if !self.paths_is_id_handle(target)? {
                    return Err(ShimError::value("Object.data expects a datablock ID"));
                }
                let object_type = self.value(source)?.int("type");
                let code = object_data_code(object_type)?;
                let block = self
                    .document()
                    .block_meta(target.old())
                    .ok_or_else(|| ShimError::missing("missing target block"))?;
                if block.code[0] != code.as_bytes()[0] || block.code[1] != code.as_bytes()[1] {
                    return Err(ShimError::value(format!(
                        "Object.data expects a {code} datablock"
                    )));
                }
            }
        }
        Ok(())
    }

    fn paths_parent_would_cycle(&self, h: Handle, target: Handle) -> Result<bool> {
        let mut current = Some(target);
        let mut seen = HashSet::new();
        let mut depth = 0usize;
        while let Some(node) = current {
            if node.key == h.key {
                return Ok(true);
            }
            if !seen.insert(node.key) || depth >= 4096 {
                return Err(ShimError::value("existing parent chain has a cycle"));
            }
            depth += 1;
            current = match self.ptr(node, "parent") {
                Ok(Some(parent)) => Some(parent),
                Ok(None) => None,
                Err(_) => None,
            };
        }
        Ok(false)
    }

    fn paths_pointer_target_by_name(
        &self,
        source: Handle,
        spec: &PointerWrite,
        name: &str,
    ) -> Result<Handle> {
        match spec.check {
            TargetCheck::Kinds(kinds) => {
                for &kind in kinds {
                    if let Ok(handle) = self.find(kind, name) {
                        return Ok(handle);
                    }
                }
                Err(ShimError::missing(format!(
                    "no datablock named {name:?} for this pointer"
                )))
            }
            TargetCheck::AnyId => self.paths_find_any_id(name),
            TargetCheck::SdnaType(expected) => Err(ShimError::value(format!(
                "pointer to {expected} cannot be resolved by string {name:?}"
            ))),
            TargetCheck::ObjectData => {
                let object_type = self.value(source)?.int("type");
                let code = object_data_code(object_type)?;
                self.paths_find_code_by_name(code, name)
            }
        }
    }

    fn paths_find_code_by_name(&self, code: &str, name: &str) -> Result<Handle> {
        let value = self.document().find_id(code, name).ok_or_else(|| {
            ShimError::missing(format!("no {code} datablock named {name:?}"))
        })?;
        self.handle(Key::id(value.old()))
    }

    fn paths_find_any_id(&self, name: &str) -> Result<Handle> {
        let document = self.document();
        let mut linked = None;
        for &(_, code, _) in DATA_COLLECTIONS {
            if let Some(value) = document.find_id(code, name) {
                if value.ptr("id.lib") == 0 {
                    return self.handle(Key::id(value.old()));
                }
                linked.get_or_insert(value.old());
            }
        }
        if let Some(old) = linked {
            return self.handle(Key::id(old));
        }
        Err(ShimError::missing(format!("no datablock named {name:?}")))
    }

    fn paths_collection_items_opt(&self, h: Handle, key: &str) -> Result<Option<Vec<Handle>>> {
        let value = self.value(h)?;
        if let Some(items) = super::tracking_rna::items(self, h, value, key)? { return Ok(Some(items)); }
        let ty = value.ty();
        let items = match (ty, key) {
            ("GreasePencilDashModifierData" | "GreasePencilTimeModifierData", "segments")
            | ("bNode", "panel_states") => {
                let field = if key == "segments" { "segments_array" } else { "panel_states_array" };
                let record = self.value(h)?;
                if record.ptr(field) == 0 {
                    Some(Vec::new())
                } else {
                    let array = self.handle(Key::data(h.owner(), record.ptr(field)))?;
                    Some(record.array(field).enumerate().map(|(row, _)| Handle {
                        row: Some(row), ..array
                    }).collect())
                }
            }
            ("CurveProfile", "points") => {
                let record = self.value(h)?;
                let old = record.ptr("path");
                if old == 0 {
                    Some(Vec::new())
                } else {
                    let array = self.handle(Key::data(h.owner(), old))?;
                    Some(record.array("path").take(record.int("path_len").max(0) as usize)
                        .enumerate().map(|(row, _)| Handle { row: Some(row), ..array }).collect())
                }
            }
            ("bNodeTree", "interface.root_panel.interface_items") =>
                Some(self.paths_pointer_array_handles(h, "tree_interface.root_panel.items_array", "tree_interface.root_panel.items_num")?),
            ("bNodeTreeInterfacePanel", "interface_items") =>
                Some(self.paths_pointer_array_handles(h, "items_array", "items_num")?),
            ("Scene", "objects") => Some(self.paths_scene_objects(h)?),
            ("AssetMetaData", "tags") => Some(self.paths_list_handles(h, "tags")?),
            ("Curve", "splines") => Some(self.paths_list_handles(h, "nurb")?),
            ("Scene", "markers" | "timeline_markers") => {
                Some(self.paths_list_handles(h, "markers")?)
            }
            ("Scene", "render.views") => Some(self.paths_list_handles(h, "r.views")?),
            ("Scene", "render.stereo_views") => Some(self.value(h)?.list("r.views")
                .filter(|view| matches!(view.string("name"), "left" | "right"))
                .map(|view| self.paths_owned_data_handle(h.owner(), view.old()))
                .collect::<Result<Vec<_>>>()?),
            ("Collection" | "Group", "objects") => Some(self.paths_collection_objects(h)?),
            ("Collection" | "Group", "all_objects") => {
                Some(self.paths_collection_tree_objects(h.key, self.value(h)?)?)
            }
            ("Collection" | "Group", "children") => Some(self.paths_collection_children(h)?),
            ("LayerCollection", "children") => {
                Some(self.paths_list_handles(h, "layer_collections")?)
            }
            ("Bone", "children") => Some(self.paths_list_handles(h, "childbase")?),
            ("MovieClip", "tracking.objects") => Some(self.paths_list_handles(h, "tracking.objects")?),
            ("MovieClip", "tracking.tracks" | "tracking.plane_tracks") => {
                let clip = self.value(h)?;
                let point_tracks = key == "tracking.tracks";
                let camera = clip.list("tracking.objects").find(|object| object.int("flag") & 1 != 0);
                let (record, field) = match (camera, point_tracks) {
                    (Some(camera), true) => (camera, "tracks"),
                    (Some(camera), false) => (camera, "plane_tracks"),
                    (None, true) => (clip, "tracking.tracks_legacy"),
                    (None, false) => (clip, "tracking.plane_tracks_legacy"),
                };
                Some(record.list(field).map(|item| self.paths_owned_data_handle(h.owner(), item.old()))
                    .collect::<Result<Vec<_>>>()?)
            }
            ("MovieTrackingObject", "tracks" | "plane_tracks") => Some(self.paths_list_handles(h, key)?),
            ("Object", "modifiers") => Some(self.paths_list_handles(h, "modifiers")?),
            ("Object" | "bPoseChannel", "constraints") => {
                Some(self.paths_list_handles(h, "constraints")?)
            }
            ("bScreen", "areas") => Some(self.paths_list_handles(h, "areabase")?),
            ("ScrArea", "spaces") => Some(self.paths_list_handles(h, "spacedata")?),
            ("ScrArea", "regions") => Some(self.paths_list_handles(h, "regionbase")?),
            ("SpaceNode", "path") => Some(self.paths_list_handles(h, "treepath")?),
            ("View3D", "region_quadviews") => Some(self.screen_quad_views(h)?),
            ("SpaceConsole", "history" | "scrollback") => Some(self.paths_list_handles(h, key)?),
            ("wmWindowManager", "windows") => Some(self.paths_list_handles(h, "windows")?),
            ("Collection", "collection_objects") => Some(self.paths_list_handles(h, "gobject")?),
            ("Collection", "collection_children") => Some(self.paths_list_handles(h, "children")?),
            ("Object", "particle_systems" | "particles_systems" | "particlesystem") => {
                Some(self.paths_list_handles(h, "particlesystem")?)
            }
            ("Object", "hooks") => Some(self.paths_list_handles(h, "hooks")?),
            ("DynamicPaintCanvasSettings", "canvas_surfaces") => Some(self.paths_list_handles(h, "surfaces")?),
            ("Object", "children") => Some(self.paths_object_children(h)?),
            ("Object", "material_slots") | ("Mesh" | "Curve" | "Curves" | "Volume" | "MetaBall" | "PointCloud", "materials") => {
                Some(self.paths_material_slot_handles(h)?)
            }
            ("bNodeTree", "nodes") => Some(self.paths_list_handles(h, "nodes")?),
            ("bNodeTree", "links") => Some(self.paths_list_handles(h, "links")?),
            ("bNodeTree", "inputs") => Some(self.paths_list_handles(h, "inputs")?),
            ("bNodeTree", "outputs") => Some(self.paths_list_handles(h, "outputs")?),
            ("bNode", "inputs") => Some(self.paths_list_handles(h, "inputs")?),
            ("bNode", "outputs") => Some(self.paths_list_handles(h, "outputs")?),
            ("bNodeSocket", "links") => {
                let socket = self.value(h)?;
                let owner = self.value(self.handle(Key::id(h.owner()))?)?;
                let tree = if owner.ty() == "bNodeTree" {
                    Some(owner)
                } else {
                    owner.follow("nodetree").or_else(|| owner.follow("compositing_node_group"))
                };
                let mut links: Vec<_> = tree.into_iter().flat_map(|tree| tree.list("links"))
                    .filter(|link| link.ptr("fromsock") == h.old() || link.ptr("tosock") == h.old())
                    .collect();
                if socket.int("in_out") == 1 {
                    links.sort_by_key(|link| std::cmp::Reverse(super::nested::link_sort_id(*link)));
                }
                Some(links.into_iter().map(|link| self.paths_owned_data_handle(h.owner(), link.old()))
                    .collect::<Result<Vec<_>>>()?)
            }
            _ => {
                if let Some(items) = render::items(self, h, key)? {
                    return Ok(Some(items));
                }
                if let Some(items) = freestyle::items(self, h, key)? {
                    return Ok(Some(items));
                }
                if let Some(items) = modifiers::items(self, h, key)? {
                    return Ok(Some(items));
                }
                if let Some(items) = geometry::items(self, h, key)? {
                    return Ok(Some(items));
                }
                if let Some(items) = mesh_edit::items(self, h, key)? {
                    return Ok(Some(items));
                }
                if let Some(items) = animation::items(self, h, key)? {
                    return Ok(Some(items));
                }
                if let Some(items) = vse::items(self, h, ty, key)? {
                    return Ok(Some(items));
                }
                if let Some(items) = particles::items(self, h, key)? {
                    return Ok(Some(items));
                }
                if let Some(items) = library::items(self, h, key)? {
                    return Ok(Some(items));
                }
                return apidata::items(self, h, key);
            }
        };
        Ok(items)
    }

    fn paths_list_handles(&self, h: Handle, field: &str) -> Result<Vec<Handle>> {
        let value = self.value(h)?;
        let owner = h.owner();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for item in value.list(field) {
            let old = item.old();
            if old == 0 || !seen.insert(old) {
                continue;
            }
            out.push(self.paths_owned_data_handle(owner, old)?);
        }
        Ok(out)
    }

    fn paths_owned_data_handle(&self, owner: u64, old: u64) -> Result<Handle> {
        if let Ok(handle) = self.handle(Key::data(owner, old)) {
            return Ok(handle);
        }
        if let Some(found) = owner_of_data(self.document(), old)
            && let Ok(handle) = self.handle(Key::data(found, old))
        {
            return Ok(handle);
        }
        let is_id = self.document().id_block_meta(old).is_some();
        if is_id {
            return self.handle(Key::id(old));
        }
        Err(ShimError::missing(format!(
            "collection item {old:#x} does not exist"
        )))
    }

    fn paths_pointer_array_handles(
        &self,
        h: Handle,
        field: &str,
        count_field: &str,
    ) -> Result<Vec<Handle>> {
        let value = self.value(h)?;
        let owner = h.owner();
        let mut out = Vec::new();
        for old in pointer_values(value, field, count_field) {
            out.push(self.paths_pointer_target_handle(owner, old)?);
        }
        Ok(out)
    }

    pub(super) fn paths_scene_objects(&self, h: Handle) -> Result<Vec<Handle>> {
        let value = self.value(h)?;
        let master = value.ptr("master_collection");
        if master == 0 {
            return Ok(self.items(Kind::Object));
        }
        let key = if value.has_local_block(master) {
            Key::data(h.owner(), master)
        } else {
            Key::id(master)
        };
        let Some(master_value) = value.get(master) else {
            return Ok(Vec::new());
        };
        self.paths_collection_tree_objects(key, master_value)
    }

    /// Whether `object` is among the scene's `objects`, without listing them.
    pub fn scene_has_object(&self, scene: Handle, object: Handle) -> Result<bool> {
        let value = self.value(scene)?;
        if self.value(object)?.ty() != "Object" {
            return Ok(false);
        }
        let master = value.ptr("master_collection");
        if master == 0 {
            return Ok(true);
        }
        let mut seen = HashSet::new();
        let mut stack = vec![(scene.owner(), value, master)];
        while let Some((owner, parent, old)) = stack.pop() {
            if old == 0 || !seen.insert(old) {
                continue;
            }
            let Some(collection) = parent.get(old) else { continue; };
            let key = if parent.has_local_block(old) { Key::data(owner, old) } else { Key::id(old) };
            let data = self.doc.collection_data(key, collection);
            if !data.object_links(object.old()).is_empty() {
                return Ok(true);
            }
            stack.extend(data.children.iter().map(|&(_, child)| (key.owner, collection, child)));
        }
        Ok(false)
    }

    fn paths_collection_tree_objects(&self, key: Key, root: Value<'_>) -> Result<Vec<Handle>> {
        let data = self.doc.collection_data(key, root);
        if data.children.is_empty() && data.duplicate_links == 0 {
            return data.objects.values().map(|&old| self.handle(Key::id(old))).collect();
        }
        let mut seen_collections = HashSet::new();
        let mut seen_objects = HashSet::new();
        let mut out = Vec::with_capacity(data.objects.len());
        let mut stack = vec![(key, root, data)];
        while let Some((key, collection, data)) = stack.pop() {
            if !seen_collections.insert(collection.old()) {
                continue;
            }
            let objects = data.objects.values().copied().filter(|_| data.duplicate_links == 0);
            let raw = (data.duplicate_links != 0).then(|| collection.list("gobject"));
            for object in objects.chain(raw.into_iter().flatten().map(|link| link.ptr("ob"))) {
                if object != 0 && seen_objects.insert(object) {
                    out.push(self.handle(Key::id(object))?);
                }
            }
            for &(_, child) in data.children.iter().rev() {
                if child != 0 && let Some(value) = collection.get(child) {
                    let key = if collection.has_local_block(child) {
                        Key::data(key.owner, child)
                    } else {
                        Key::id(child)
                    };
                    stack.push((key, value, self.doc.collection_data(key, value)));
                }
            }
        }
        Ok(out)
    }

    fn paths_collection_objects(&self, h: Handle) -> Result<Vec<Handle>> {
        let value = self.value(h)?;
        let data = self.doc.collection_data(h.key, value);
        let mut out = Vec::with_capacity(data.objects.len());
        for &object in data.objects.values() {
            if object != 0 {
                out.push(self.handle(Key::id(object))?);
            }
        }
        if let Some(pending) = self.transaction_pending_link
            && pending.collection.old == h.old()
            && data.object_links(pending.object).is_empty()
        {
            out.push(self.handle(Key::id(pending.object))?);
        }
        Ok(out)
    }

    fn paths_collection_children(&self, h: Handle) -> Result<Vec<Handle>> {
        let value = self.value(h)?;
        let data = self.doc.collection_data(h.key, value);
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for &(_, child) in &data.children {
            if child != 0 && seen.insert(child) {
                out.push(self.handle(Key::id(child))?);
            }
        }
        Ok(out)
    }

    fn paths_object_children(&self, h: Handle) -> Result<Vec<Handle>> {
        let old = h.old();
        let mut out = Vec::new();
        for value in self.document().ids("OB") {
            if value.ptr("parent") == old {
                out.push(self.handle(Key::id(value.old()))?);
            }
        }
        Ok(out)
    }

    fn paths_material_slot_handles(&self, h: Handle) -> Result<Vec<Handle>> {
        Ok(self.material_slots(h)?.into_iter().flatten().collect())
    }

    fn paths_select_material_slot(&self, h: Handle, step: &Step) -> Result<Option<Handle>> {
        let slots = self.material_slots(h)?;
        match step {
            Step::Index(index) => {
                let resolved = resolve_index(*index, slots.len())?;
                Ok(slots[resolved])
            }
            Step::Key(wanted) => {
                for slot in slots.into_iter().flatten() {
                    if self.paths_item_matches_name(slot, wanted)? {
                        return Ok(Some(slot));
                    }
                }
                Ok(None)
            }
            Step::Field(_) => Err(ShimError::invalid("material_slots needs an index or key")),
        }
    }

    fn paths_action_fcurves(&self, h: Handle) -> Result<Vec<Handle>> {
        let owner = h.owner();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for handle in self.paths_list_handles(h, "curves")? {
            if seen.insert(handle.key) {
                out.push(handle);
            }
        }
        let mut olds = Vec::new();
        if let Some(action) = self.document().get(h.old()) {
            let layers = pointer_values(action, "layer_array", "layer_array_num");
            let strip_data = pointer_values(
                action,
                "strip_keyframe_data_array",
                "strip_keyframe_data_array_num",
            );
            for layer_old in layers {
                let Some(layer) = action.get(layer_old) else {
                    continue;
                };
                for strip_old in pointer_values(layer, "strip_array", "strip_array_num") {
                    let Some(strip) = action.get(strip_old) else {
                        continue;
                    };
                    let data_index = strip.int("data_index");
                    if data_index < 0 {
                        continue;
                    }
                    let Ok(index) = usize::try_from(data_index) else {
                        continue;
                    };
                    let Some(&strip_data_old) = strip_data.get(index) else {
                        continue;
                    };
                    let Some(strip_data_value) = action.get(strip_data_old) else {
                        continue;
                    };
                    for bag_old in
                        pointer_values(strip_data_value, "channelbag_array", "channelbag_array_num")
                    {
                        let Some(bag) = action.get(bag_old) else {
                            continue;
                        };
                        olds.extend(pointer_values(bag, "fcurve_array", "fcurve_array_num"));
                    }
                }
            }
        }
        for old in olds {
            let handle = self.paths_owned_data_handle(owner, old)?;
            if seen.insert(handle.key) {
                out.push(handle);
            }
        }
        Ok(out)
    }

    fn paths_action_strips(&self, h: Handle) -> Result<Vec<Handle>> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for layer in self.collection_items(h, "layers")? {
            for strip in self.collection_items(layer, "strips")? {
                if seen.insert(strip.key) {
                    out.push(strip);
                }
            }
        }
        Ok(out)
    }

    fn paths_action_channelbags(&self, h: Handle) -> Result<Vec<Handle>> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for strip in self.paths_action_strips(h)? {
            for bag in self.collection_items(strip, "channelbags")? {
                if seen.insert(bag.key) {
                    out.push(bag);
                }
            }
        }
        Ok(out)
    }

    fn paths_action_strip_channelbags(&self, h: Handle) -> Result<Vec<Handle>> {
        let action_old = h.owner();
        let Some(action) = self.document().get(action_old) else {
            return Ok(Vec::new());
        };
        let strip = self.value(h)?;
        let data_index = strip.int("data_index");
        if data_index < 0 {
            return Ok(Vec::new());
        }
        let Ok(index) = usize::try_from(data_index) else {
            return Ok(Vec::new());
        };
        let strip_data = pointer_values(
            action,
            "strip_keyframe_data_array",
            "strip_keyframe_data_array_num",
        );
        let Some(&strip_data_old) = strip_data.get(index) else {
            return Ok(Vec::new());
        };
        let Some(strip_data_value) = action.get(strip_data_old) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for old in pointer_values(strip_data_value, "channelbag_array", "channelbag_array_num") {
            out.push(self.paths_owned_data_handle(action_old, old)?);
        }
        Ok(out)
    }

}

fn clean_lexical_path(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn remap_blender_relative(
    stored: &str,
    from_dir: &std::path::Path,
    to_dir: &std::path::Path,
) -> Option<String> {
    let rel = stored.strip_prefix("//")?;
    let abs = clean_lexical_path(&from_dir.join(rel));
    let from_comps: Vec<_> = to_dir.components().collect();
    let to_comps: Vec<_> = abs.components().collect();
    let mut common = 0usize;
    while common < from_comps.len()
        && common < to_comps.len()
        && from_comps[common] == to_comps[common]
    {
        common += 1;
    }
    if common == 0 {
        // Different root / drive prefix: fall back to absolute path.
        return Some(abs.to_string_lossy().into_owned());
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..from_comps.len() {
        parts.push("..".to_owned());
    }
    for comp in &to_comps[common..] {
        parts.push(comp.as_os_str().to_string_lossy().into_owned());
    }
    if parts.is_empty() {
        Some("//".to_owned())
    } else {
        Some(format!("//{}", parts.join("/")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_roots_subscripts_and_quoted_escapes() -> Result<()> {
        let steps = parse_path(r#"D.objects["a\"b\\c"].location[2]"#)?;
        assert_eq!(
            steps,
            vec![
                Step::Field("D".into()),
                Step::Field("objects".into()),
                Step::Key("a\"b\\c".into()),
                Step::Field("location".into()),
                Step::Index(2),
            ]
        );
        let steps = parse_path("bpy.context.scene.objects['it\\'s']")?;
        assert_eq!(steps[4], Step::Key("it's".into()));
        assert!(parse_path("").is_err());
        assert!(parse_path("objects[\"unterminated]").is_err());
        assert!(parse_path("scene..name").is_err());
        Ok(())
    }

    #[test]
    fn resolves_roots_and_empty_scene_collections() -> Result<()> {
        let engine = NativeEngine::new()?;
        let scene = engine.active_scene()?;
        assert_eq!(engine.resolve("scene")?, scene);
        assert_eq!(engine.resolve("C.scene")?, scene);
        assert_eq!(engine.resolve("bpy.context.scene")?, scene);
        assert_eq!(engine.resolve("D.scenes[\"Scene\"]")?, scene);
        assert_eq!(engine.resolve("bpy.data.scenes[0]")?, scene);
        assert_eq!(
            engine.resolve("objects[\"missing\"]").unwrap_err().kind,
            super::super::RNA_TYPE
        );
        assert!(engine.resolve("scene.objects[\"Cube\"]").is_err());
        assert!(engine.collection_items(scene, "objects")?.is_empty());
        let collection = engine
            .ptr(scene, "collection")?
            .ok_or_else(|| ShimError::missing("scene collection"))?;
        assert_eq!(engine.kind(collection)?, Kind::Collection);
        assert_eq!(engine.resolve("scene.collection")?, collection);
        assert!(engine.collection_items(collection, "objects")?.is_empty());
        assert_eq!(engine.collection_items(scene, "view_layers")?.len(), 1);
        assert_eq!(engine.resolve("C.view_layer")?, engine.view_layer()?);
        Ok(())
    }

    #[test]
    fn scene_membership_follows_nested_collections() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let scene = engine.active_scene()?;
        let [outer, inner, apart] = ["Outer", "Inner", "Apart"]
            .map(|name| engine.create(Kind::Collection, name).unwrap());
        engine.link_child(scene, outer)?;
        engine.link_child(outer, inner)?;
        let direct = engine.create_object("Direct", None)?;
        let nested = engine.create_unlinked_object("Nested", None)?;
        let outside = engine.create_unlinked_object("Outside", None)?;
        let loose = engine.create_unlinked_object("Loose", None)?;
        engine.link_object(inner, nested)?;
        engine.link_object(apart, outside)?;
        let check = |engine: &NativeEngine| -> Result<()> {
            let listed = engine.collection_items(scene, "objects")?;
            for object in [direct, nested, outside, loose] {
                assert_eq!(engine.scene_has_object(scene, object)?, listed.contains(&object));
            }
            Ok(())
        };
        check(&engine)?;
        assert!(engine.scene_has_object(scene, nested)?);
        assert!(!engine.scene_has_object(scene, outside)?);
        engine.unlink_child(outer, inner)?;
        engine.link_child(scene, apart)?;
        check(&engine)?;
        assert!(!engine.scene_has_object(scene, nested)?);
        assert!(engine.scene_has_object(scene, outside)?);
        Ok(())
    }

    #[test]
    fn rna_pointer_and_data_properties_round_trip() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        assert_eq!(engine.rna_get_json("scene.camera")?, "null");
        let result: Json = serde_json::from_str(&engine.rna_set_any_json("scene.camera", "null")?)?;
        assert_eq!(result["ok"], json!(true));
        assert_eq!(engine.rna_get_json("data.filepath")?, "\"\"");
        assert_eq!(engine.rna_get_json("data.use_autopack")?, "false");
        engine.rna_set_bool("data.use_autopack", true)?;
        assert_eq!(engine.rna_get_json("data.use_autopack")?, "true");
        engine.rna_set_bool("D.use_autopack", false)?;
        assert_eq!(engine.rna_get_json("bpy.data.use_autopack")?, "false");
        Ok(())
    }

    #[test]
    fn set_ptr_rejects_wrong_type_and_confirms_clearing() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let scene = engine.active_scene()?;
        let world = engine
            .ptr(scene, "world")?
            .ok_or_else(|| ShimError::missing("scene world"))?;
        assert_eq!(engine.kind(world)?, Kind::World);
        assert!(engine.set_ptr(scene, "camera", Some(world)).is_err());
        assert!(engine.ptr(scene, "camera")?.is_none());
        engine.set_ptr(scene, "camera", None)?;
        assert!(engine.set_ptr(scene, "not_a_pointer", None).is_err());
        Ok(())
    }

    use crate::dom::{ResetSpec, RnaRef, RnaValue};
    use ba_blend::Compression;
    use ba_blend::writer;

    #[test]
    fn set_ptr_rejects_null_object_data_on_non_empty_objects() -> Result<()> {
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()?,
        )?;
        let cube = engine.find(Kind::Object, "Cube")?;
        assert_eq!(engine.value(cube)?.int("type"), 1);
        assert_eq!(
            engine.set_ptr(cube, "data", None).unwrap_err().kind,
            super::super::RNA_VALUE
        );
        assert_eq!(
            engine
                .rna_set_any_json("D.objects[\"Cube\"].data", "null")
                .unwrap_err()
                .kind,
            super::super::RNA_VALUE
        );
        assert_ne!(engine.value(cube)?.ptr("data"), 0);
        Ok(())
    }

    #[test]
    fn collection_instance_offset_round_trips_through_saved_dna() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let c = engine.create(Kind::Collection, "C")?;
        assert_eq!(
            engine.get_json(c, "instance_offset")?,
            json!([0.0, 0.0, 0.0])
        );
        engine.set_json(c, "instance_offset", json!([1.0, 2.0, 3.0]))?;
        let reopened = NativeEngine::from_bytes(engine.exact_save())?;
        let c = reopened.find(Kind::Collection, "C")?;
        assert_eq!(reopened.value(c)?.floats::<3>("instance_offset"), [1.0, 2.0, 3.0]);
        assert_eq!(reopened.get_json(c, "instance_offset")?, json!([1.0, 2.0, 3.0]));
        Ok(())
    }

    #[test]
    fn constraint_target_uses_typed_data_tar_pointer() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let dna = engine.document().dna();
        assert!(
            dna.field(dna.find("bConstraint").unwrap(), "target")
                .is_none()
        );
        let tar = dna
            .field(dna.find("bLocateLikeConstraint").unwrap(), "tar")
            .unwrap();
        assert!(tar.pointer);
        let a = engine.create(Kind::Object, "A")?;
        let b = engine.create(Kind::Object, "B")?;
        let c = engine.create(Kind::Object, "C")?;
        let con = engine.create_constraint(a, "COPY_LOCATION", "CL")?;
        assert_eq!(engine.ptr(con, "target")?, None);
        engine.set_ptr(con, "target", Some(b))?;
        assert_eq!(engine.ptr(con, "target")?, Some(b));
        let data = engine.value(con)?.ptr("data");
        assert_eq!(engine.value(con)?.get(data).unwrap().ptr("tar"), b.old());
        assert_eq!(
            engine.rna_get_json("D.objects[\"A\"].constraints[\"CL\"].target")?,
            "\"B\""
        );
        engine.rna_set_any_json("D.objects[\"A\"].constraints[\"CL\"].target", "\"C\"")?;
        assert_eq!(engine.ptr(con, "target")?, Some(c));
        engine.set_ptr(con, "target", None)?;
        assert_eq!(engine.ptr(con, "target")?, None);
        Ok(())
    }

    #[test]
    fn light_linking_collections_allocate_and_validate() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let obj = engine.create(Kind::Object, "LightOwner")?;
        let c = engine.create(Kind::Collection, "Receivers")?;
        assert_eq!(engine.ptr(obj, "receiver_collection")?, None);
        engine.set_ptr(obj, "receiver_collection", Some(c))?;
        assert_eq!(engine.ptr(obj, "receiver_collection")?, Some(c));
        assert_ne!(engine.value(obj)?.ptr("light_linking"), 0);
        assert_eq!(
            engine.rna_get_json("D.objects[\"LightOwner\"].receiver_collection")?,
            "\"Receivers\""
        );
        engine.set_ptr(obj, "receiver_collection", None)?;
        assert_eq!(engine.ptr(obj, "receiver_collection")?, None);
        engine.rna_set_any_json(
            "D.objects[\"LightOwner\"].light_linking.blocker_collection",
            "\"Receivers\"",
        )?;
        assert_eq!(engine.ptr(obj, "blocker_collection")?, Some(c));
        let other = engine.create(Kind::Object, "Other")?;
        assert!(
            engine
                .set_ptr(obj, "receiver_collection", Some(other))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn lookup_prefers_local_override_over_linked_reference() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let library = dir.path().join("props.blend");
        let mut source = writer::Scene::default();
        source.meshes.push(writer::MeshObject {
            name: "Prop".into(),
            geometry: writer::Geometry {
                positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
                face_offsets: vec![0, 3],
                corner_verts: vec![0, 1, 2],
                ..Default::default()
            },
            ..Default::default()
        });
        std::fs::write(&library, source.encode(Compression::Raw)?)?;
        let path = library.to_string_lossy().into_owned();
        let mut engine = NativeEngine::new()?;
        let req = json!({
            "path": path,
            "link": true,
            "override": true,
            "datablocks": {"objects": ["Prop"]},
        })
        .to_string();
        let _: Json = serde_json::from_str(&engine.library_json("load", &req)?)?;
        let local = engine
            .document()
            .ids("OB")
            .find(|v| v.id_name() == "Prop" && v.ptr("id.lib") == 0)
            .unwrap()
            .old();
        let linked = engine
            .document()
            .ids("OB")
            .find(|v| v.id_name() == "Prop" && v.ptr("id.lib") != 0)
            .unwrap()
            .old();
        assert_ne!(local, linked);
        assert_eq!(engine.resolve("D.objects[\"Prop\"]")?.old(), local);
        let RnaValue::Ref(objects) = RnaRef::root(0)?.get(&engine, "objects")? else {
            unreachable!()
        };
        let named = objects.named(&engine, "Prop")?.unwrap();
        assert_eq!(named.old(), local);
        engine.rna_set_any_json("D.objects[\"Prop\"].location", "[1, 2, 3]")?;
        assert_eq!(engine.get_json(named, "location")?, json!([1.0, 2.0, 3.0]));
        Ok(())
    }

    #[test]
    fn pointer_name_reports_data_target_names() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let arm = engine.create(Kind::Armature, "Rig")?;
        let root = engine.create_bone(arm, "Root", [0., 0., 0.], [0., 1., 0.], None)?;
        let _spine = engine.create_bone(arm, "Spine", [0., 1., 0.], [0., 2., 0.], Some(root))?;
        assert_eq!(
            engine.rna_get_json("D.armatures[\"Rig\"].bones[\"Spine\"].parent")?,
            "\"Root\""
        );
        let bytes = ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()?;
        let engine = NativeEngine::from_bytes(&bytes)?;
        assert_eq!(
            engine.rna_get_json("scene.collection")?,
            "\"Scene Collection\""
        );
        Ok(())
    }

    #[test]
    fn scene_objects_use_scene_scoped_master_collection() -> Result<()> {
        let raw = ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()?;
        let mut built = NativeEngine::from_bytes(&raw)?;
        let first_scene = built.active_scene()?;
        let first_master = built.value(first_scene)?.ptr("master_collection");
        let second = built.create(Kind::Scene, "Second")?;
        let second_master = built.value(second)?.ptr("master_collection");
        assert_ne!(first_master, 0);
        assert_ne!(second_master, 0);
        assert_ne!(first_master, second_master);
        let mut bytes = built.document().as_bytes().to_vec();
        let header = built.document().header();
        let block = built
            .document()
            .blocks()
            .iter()
            .find(|b| b.code == *b"DATA" && b.old == second_master)
            .unwrap();
        let off = block.start - header.block_size() + 8;
        let width = header.pointer_size;
        let encoded = match header.endian {
            ba_blend::Endian::Little => first_master.to_le_bytes(),
            ba_blend::Endian::Big => first_master.to_be_bytes(),
        };
        bytes[off..off + width].copy_from_slice(&encoded[..width]);
        let engine = NativeEngine::from_bytes(&bytes)?;
        let scene = engine.active_scene()?;
        let objects = engine.collection_items(scene, "objects")?;
        assert_eq!(objects.len(), 3);
        let names: Vec<String> = objects
            .iter()
            .map(|h| engine.value(*h).map(|v| v.id_name().to_owned()))
            .collect::<Result<Vec<_>>>()?;
        assert!(names.iter().any(|name| name == "Cube"));
        let cube = engine.resolve("scene.objects[\"Cube\"]")?;
        assert_eq!(engine.value(cube)?.id_name(), "Cube");
        Ok(())
    }

    #[test]
    fn set_object_data_mesh_resyncs_material_slots() -> Result<()> {
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()?,
        )?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let paint = engine.create(Kind::Material, "Paint")?;
        let ink = engine.create(Kind::Material, "Ink")?;
        engine.append_material(cube, paint)?;
        engine.append_material(cube, ink)?;
        assert_eq!(engine.value(cube)?.int("totcol"), 2);
        engine.edit(|e| {
            e.int(Key::id(cube.old()), "actcol", 2)?;
            Ok(())
        })?;
        let new_mesh = engine.create(Kind::Mesh, "Other")?;
        engine.append_material(new_mesh, ink)?;

        engine.set_ptr(cube, "data", Some(new_mesh))?;
        let pointer_size = engine.document().header().pointer_size;
        {
            let value = engine.value(cube)?;
            assert_eq!(value.ptr("data"), new_mesh.old());
            assert_eq!(value.int("totcol"), 1);
            assert_eq!(value.int("actcol"), 1);
            assert_eq!(value.data("mat").unwrap_or_default().len(), pointer_size);
            assert!(
                value
                    .data("mat")
                    .unwrap_or_default()
                    .iter()
                    .all(|&byte| byte == 0)
            );
            let bits = value.data("matbits").unwrap_or_default();
            assert!(!bits.is_empty());
            assert!(bits.iter().all(|&byte| byte == 0));
        }
        assert_eq!(engine.material_slots(cube)?, vec![Some(ink)]);
        Ok(())
    }
}

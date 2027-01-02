//! Writable RNA properties map to explicit SDNA fields. Never expose raw
//! pointers, length fields, internal flags or cache state as numeric setters.
use super::{Handle, Key, Kind, NativeEngine, Result, ShimError};
use ba_blend::{Blend, Value as Record};
use glam::{Mat3, Mat4, Quat, Vec3};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};

pub(super) mod apidata;
pub(super) mod render;
mod authoring;
pub(super) mod colorspace;
mod curve_profile;
pub(super) use curve_profile::CurveProfileSamples;
#[cfg(test)]
mod authoring_tests;
mod cryptomatte;
pub(crate) use cryptomatte::name_code as cryptomatte_code;
mod vse;
mod freestyle;
mod modifiers;
mod geometry;
pub(super) use geometry::SocketMenuGraphs;
mod mesh_edit;
mod animation;
mod apimesh;
mod library;
mod particles;
mod rigid;

const MAX_CHILD_NAME: usize = 63;

const IDP_STRING: i64 = 0;
const IDP_INT: i64 = 1;
const IDP_FLOAT: i64 = 2;
const IDP_GROUP: i64 = 6;
const IDP_DOUBLE: i64 = 8;
const IDP_BOOLEAN: i64 = 10;
const IDP_FLAG_STATIC_TYPE: i64 = 1 << 4;
/// The subtype of a UTF-8 string property.
const IDP_STRING_UTF8: i64 = 0;

/// The group `name` among the system properties of an ID: where Blender 5 and the renderer
/// read an add-on's settings before they look at the ID's custom properties.
fn system_group<'a>(id: Record<'a>, name: &str) -> Option<Record<'a>> {
    let field = if id.ty() == "ViewLayer" { "system_properties" } else { "id.system_properties" };
    id.follow(field)
        .filter(|root| root.ty() == "IDProperty" && root.int("type") == IDP_GROUP)?
        .list("data.group")
        .find(|p| p.ty() == "IDProperty" && p.int("type") == IDP_GROUP && p.string("name") == name)
}

fn group_member<'a>(group: Record<'a>, name: &str) -> Option<Record<'a>> {
    group
        .list("data.group")
        .find(|p| p.ty() == "IDProperty" && p.string("name") == name)
}

/// A number, boolean or string member of a property group as JSON. A double spans the two
/// value words.
fn member_json(item: Record<'_>) -> Option<Value> {
    match item.int("type") {
        IDP_INT | IDP_BOOLEAN => Some(json!(item.int("data.val"))),
        IDP_FLOAT => {
            let value = f64::from(item.float("data.val"));
            value.is_finite().then(|| json!(value))
        }
        IDP_DOUBLE => {
            let low = item.field("data.val")?.bytes();
            let high = item.field("data.val2")?.bytes();
            let bytes: [u8; 8] = [low, high].concat().try_into().ok()?;
            let value = f64::from_bits(item.header().endian.u64(bytes));
            value.is_finite().then(|| json!(value))
        }
        IDP_STRING => {
            let bytes = item.data("data.pointer")?;
            let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            std::str::from_utf8(&bytes[..end])
                .ok()
                .map(|text| json!(text))
        }
        _ => None,
    }
}

/// What a property group member is set to.
enum Stored<'a> {
    Int(i32),
    Bool(bool),
    Float(f32),
    Double(f64),
    Text(&'a str),
}

impl Stored<'_> {
    fn ty(&self) -> i64 {
        match self {
            Self::Int(_) => IDP_INT,
            Self::Bool(_) => IDP_BOOLEAN,
            Self::Float(_) => IDP_FLOAT,
            Self::Double(_) => IDP_DOUBLE,
            Self::Text(_) => IDP_STRING,
        }
    }
}

/// `value` as a member of type `existing` holds it, when that type can: a boolean stays a
/// boolean and a float a float. Otherwise, and for a new member, the type the value has.
fn stored<'a>(value: &'a Value, existing: Option<i64>, what: &str) -> Result<Stored<'a>> {
    let whole = value
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .or_else(|| value.as_bool().map(i32::from));
    Ok(match (existing, value) {
        (Some(IDP_BOOLEAN), _) if matches!(whole, Some(0 | 1)) => Stored::Bool(whole == Some(1)),
        (Some(IDP_INT), _) if whole.is_some() => Stored::Int(whole.unwrap_or_default()),
        (Some(IDP_FLOAT), Value::Number(n))
            if n.as_f64().is_some_and(|f| (f as f32).is_finite()) =>
        {
            Stored::Float(n.as_f64().unwrap_or_default() as f32)
        }
        (Some(IDP_DOUBLE), Value::Number(n)) if n.as_f64().is_some_and(f64::is_finite) => {
            Stored::Double(n.as_f64().unwrap_or_default())
        }
        (_, Value::Bool(flag)) => Stored::Bool(*flag),
        (_, Value::Number(n)) => match value.as_i64().and_then(|n| i32::try_from(n).ok()) {
            Some(n) => Stored::Int(n),
            None => Stored::Double(
                n.as_f64()
                    .filter(|f| f.is_finite())
                    .ok_or_else(|| ShimError::value(format!("{what} expects a finite number")))?,
            ),
        },
        (_, Value::String(text)) if !text.contains('\0') => Stored::Text(text),
        _ => {
            return Err(ShimError::value(format!(
                "{what} expects a number, a boolean or a string"
            )));
        }
    })
}
fn escape_rna_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn join_rna_path(prefix: &str, path: &str) -> String {
    if path.starts_with('[') {
        format!("{prefix}{path}")
    } else {
        format!("{prefix}.{path}")
    }
}

fn curve_rna_path(curve: Record<'_>) -> String {
    if let Some(bytes) = curve.data("rna_path") {
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        return String::from_utf8_lossy(&bytes[..end]).into_owned();
    }
    curve.string("rna_path").to_owned()
}

fn unique_child_name(base: &str, existing: &[String]) -> String {
    if !existing.iter().any(|name| name == base) {
        return base.to_owned();
    }
    let stem = base
        .rsplit_once('.')
        .filter(|(_, s)| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        .map_or(base, |(s, _)| s);
    let mut index = 1usize;
    loop {
        let suffix = format!(".{index:03}");
        let mut end = stem.len().min(MAX_CHILD_NAME.saturating_sub(suffix.len()));
        while end > 0 && !stem.is_char_boundary(end) {
            end -= 1;
        }
        let candidate = format!("{}{suffix}", &stem[..end]);
        if !existing.iter().any(|name| name == &candidate) {
            return candidate;
        }
        index += 1;
    }
}

pub(super) fn unique_name_for_code(
    file: &Blend<'_>,
    code: &str,
    name: &str,
    exclude_old: u64,
    lib_old: u64,
) -> Result<String> {
    if name.contains('\0') || code.is_empty() {
        return Err(ShimError::value("expected a named ID"));
    }
    let base = if name.is_empty() {
        super::types::default_id_name(code)
    } else {
        name
    };
    let max = file
        .dna()
        .find("ID")
        .and_then(|i| file.dna().field(i, "name"))
        .map_or(63, |f| f.size.saturating_sub(3));
    let truncated = &base[..base.floor_char_boundary(max.min(base.len()))];
    if lib_old == 0 {
        let old = file.get(exclude_old).map_or("", |id| id.id_name());
        return file.unique_rename(code, truncated, max, old)
            .ok_or_else(|| ShimError::range("no free datablock name"));
    }
    let used: std::collections::HashSet<_> = file
        .ids(code)
        .filter(|v| {
            let lib = if v.ty() == "ID" { v.ptr("lib") } else { v.ptr("id.lib") };
            v.old() != exclude_old && lib == lib_old
        })
        .map(|v| v.id_name())
        .collect();
    if !used.contains(truncated) {
        return Ok(truncated.into());
    }
    let stem = truncated
        .rsplit_once('.')
        .filter(|(_, s)| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        .map_or(truncated, |(s, _)| s);
    for i in 1..=used.len() + 1 {
        let suffix = format!(".{i:03}");
        let end = stem.floor_char_boundary(max.saturating_sub(suffix.len()).min(stem.len()));
        let candidate = format!("{}{suffix}", &stem[..end]);
        if !used.contains(candidate.as_str()) {
            return Ok(candidate);
        }
    }
    Err(ShimError::range("no free datablock name"))
}

#[derive(Clone, Copy)]
enum Field {
    Number(&'static str, f64, f64),
    Int(&'static str, i64, i64),
    IntVector(&'static [&'static str]),
    FloatVector(&'static [&'static str]),
    Vector(&'static str, usize),
    BoolBits(&'static str, &'static [i64]),
    InvBit(&'static str, i64),
    FlagSet(&'static str, &'static [(&'static str, i64)]),
    NodeLocation,
    Color(&'static [&'static str]),
    ByteRgb(&'static str),
    Bit(&'static str, i64),
    Text(&'static str),
    Enum(&'static str, &'static [(&'static str, i64)]),
    MaskedEnum(&'static str, i64, &'static [(&'static str, i64)]),
}
pub(super) fn modifier_animation_field<'a>(
    record: Record<'a>,
    name: &str,
    index: i32,
    value: f32,
) -> Option<(Record<'a>, f32)> {
    let (field, index, value) = match modifiers::mapping(record, name)? {
        Field::Number(field, min, max) if index <= 0 => {
            (field, 0, value.clamp(min as f32, max as f32))
        }
        Field::Int(field, min, max) if index <= 0 => {
            (field, 0, value.clamp(min as f32, max as f32))
        }
        Field::Vector(field, len) if (0..len as i32).contains(&index) => {
            (field, index as usize, value)
        }
        _ => return None,
    };
    Some((record.field(field)?.at(index)?, value))
}

pub(super) fn operator_enum(record: Record<'_>, name: &str) -> Option<&'static [(&'static str, i64)]> {
    match mapping(record, name)? {
        Field::Enum(_, items) | Field::MaskedEnum(_, _, items) => Some(items),
        _ => None,
    }
}

pub(super) fn operator_float_bounds(record:Record<'_>,name:&str)->Option<(f64,f64)> {
    match mapping(record,name)? {
        Field::Number(_,min,max)=>Some((f64::from(min),f64::from(max))),
        _=>None,
    }
}

pub(super) fn operator_int_bounds(record: Record<'_>, name: &str) -> Option<(i64, i64)> {
    match mapping(record, name)? {
        Field::Int(_, min, max) => Some((min, max)),
        _ => None,
    }
}

fn mapping(record: Record<'_>, name: &str) -> Option<Field> {
    if let Some(field) = render::mapping(record, name)
        .or_else(|| freestyle::mapping(record, name))
        .or_else(|| modifiers::mapping(record, name))
        .or_else(|| geometry::mapping(record, name))
        .or_else(|| mesh_edit::mapping(record, name))
        .or_else(|| animation::mapping(record, name))
        .or_else(|| particles::mapping(record, name))
        .or_else(|| library::mapping(record, name))
        .or_else(|| vse::mapping(record, name))
        .or_else(|| rigid::mapping(record, name))
        .or_else(|| apidata::mapping(record, name))
    {
        return Some(field);
    }
    use Field::*;
    const MAX: f64 = f32::MAX as f64;
    const RGB: &[&str] = &["r", "g", "b"];
    const SNAP: &[(&str, i64)] = &[
        ("INCREMENT", 1 << 8),
        ("GRID", 1 << 7),
        ("ORIGIN", 1 << 12),
        ("VERTEX", (1 << 0) | (1 << 2)),
        ("EDGE", 1 << 4),
        ("FACE", 1 << 5),
        ("VOLUME", 1 << 6),
        ("EDGE_MIDPOINT", 1 << 1),
        ("EDGE_PERPENDICULAR", 1 << 3),
        ("FACE_MIDPOINT", 1 << 11),
        ("FACE_PROJECT", 1 << 10),
        ("FACE_NEAREST", 1 << 9),
    ];
    let flag = if record.field("visibility_flag").is_some() {
        "visibility_flag"
    } else {
        "restrictflag"
    };
    Some(match (record.ty(), name) {
        ("Scene", "frame_current") => Int("r.cfra", -1048574, 1048574),
        ("Scene", "frame_start") => Int("r.sfra", 0, 1048574),
        ("Scene", "frame_end") => Int("r.efra", 0, 1048574),
        ("Scene", "frame_step") => Int("r.frame_step", 0, 1048574),
        ("Scene", "frame_subframe") => Number("r.subframe", 0., 1.),
        ("SpaceIpo" | "SpaceGraph", "mode") => Enum("mode", &[("FCURVES", 0), ("DRIVERS", 1)]),
        ("SpaceIpo" | "SpaceGraph", "show_seconds") => Bit("flag", 1 << 4),
        ("SpaceIpo" | "SpaceGraph", "show_markers") => Bit("flag", 1 << 16),
        ("SpaceIpo" | "SpaceGraph", "show_handles") => InvBit("flag", 1 << 2),
        ("SpaceIpo" | "SpaceGraph", "use_only_selected_keyframe_handles") => Bit("flag", 1 << 9),
        ("SpaceIpo" | "SpaceGraph", "show_extrapolation") => InvBit("flag", 1 << 17),
        ("SpaceIpo" | "SpaceGraph", "use_normalization") => Bit("flag", 1 << 14),
        ("SpaceIpo" | "SpaceGraph", "use_auto_normalization") => InvBit("flag", 1 << 15),
        ("SpaceIpo", "cursor_position_x") => Number("cursorTime", -MAX, MAX),
        ("SpaceIpo", "cursor_position_y") => Number("cursorVal", -MAX, MAX),
        ("Scene", "eevee.taa_render_samples") => Int("eevee.taa_render_samples", 1, 16777216),
        ("Scene", "view_settings.exposure") => Number("view_settings.exposure", -32., 32.),
        ("Scene", "view_settings.gamma") => Number("view_settings.gamma", 0., 5.),
        ("Scene", "view_settings.view_transform") => Text("view_settings.view_transform"),
        ("Scene", "view_settings.look") => Text("view_settings.look"),
        ("Scene", "view_settings.use_curve_mapping") => Bit("view_settings.flag", 1 << 0),
        ("Scene", "view_settings.use_white_balance") => Bit("view_settings.flag", 1 << 2),
        ("Scene", "view_settings.white_balance_temperature") => {
            Number("view_settings.temperature", 1800., 100_000.)
        }
        ("Scene", "view_settings.white_balance_tint") => {
            Number("view_settings.tint", -500., 500.)
        }
        ("Scene", "display_settings.display_device") => Text("display_settings.display_device"),
        ("Scene", "render.image_settings.linear_colorspace_settings.name") =>
            Text("r.im_format.linear_colorspace_settings.name"),
        ("Scene", "render.image_settings.view_settings.view_transform") =>
            Text("r.im_format.view_settings.view_transform"),
        ("Scene", "render.image_settings.view_settings.look") =>
            Text("r.im_format.view_settings.look"),
        ("Scene", "render.image_settings.view_settings.exposure") =>
            Number("r.im_format.view_settings.exposure", -32., 32.),
        ("Scene", "render.image_settings.view_settings.gamma") =>
            Number("r.im_format.view_settings.gamma", 0., 5.),
        ("Scene", "render.image_settings.view_settings.use_curve_mapping") =>
            Bit("r.im_format.view_settings.flag", 1),
        ("Scene", "render.image_settings.view_settings.use_white_balance") =>
            Bit("r.im_format.view_settings.flag", 1 << 2),
        ("Scene", "render.image_settings.view_settings.white_balance_temperature") =>
            Number("r.im_format.view_settings.temperature", 1800., 100_000.),
        ("Scene", "render.image_settings.view_settings.white_balance_tint") =>
            Number("r.im_format.view_settings.tint", -500., 500.),
        ("Scene", "render.image_settings.display_settings.display_device") =>
            Text("r.im_format.display_settings.display_device"),
        ("Scene", "unit_settings.scale_length") => Number("unit.scale_length", 1e-9, 1e9),
        ("Scene", "unit_settings.system") => Enum(
            "unit.system",
            &[("NONE", 0), ("METRIC", 1), ("IMPERIAL", 2)],
        ),
        ("Scene", "unit_settings.use_separate") => Bit("unit.flag", 1),
        ("Scene", name) if name.starts_with("unit_settings.") => {
            let system = record.int("unit.system");
            let (field, items) = unit_enum(system, name)?;
            MaskedEnum(field, 0xff, items)
        }
        ("ToolSettings", "snap_elements") => FlagSet("snap_mode", SNAP),
        ("ToolSettings", "snap_elements_base") => FlagSet("snap_mode", &SNAP[..10]),
        ("ToolSettings", "snap_elements_individual") => FlagSet("snap_mode", &SNAP[10..]),
        ("ToolSettings", "snap_uv_element") => FlagSet(
            "snap_uv_mode",
            const { &[SNAP[0], SNAP[1], SNAP[3]] },
        ),
        ("ToolSettings", "snap_playhead_element")
            if record.field("snap_playhead_mode").is_some() =>
        {
            FlagSet(
                "snap_playhead_mode",
                &[
                    ("FRAME", 1 << 0),
                    ("SECOND", 1 << 1),
                    ("MARKER", 1 << 2),
                    ("KEY", 1 << 3),
                    ("Strip", 1 << 4),
                ],
            )
        }
        ("ToolSettings", "use_snap") => Bit("snap_flag", 1 << 0),
        ("ToolSettings", "use_snap_align_rotation") => Bit("snap_flag", 1 << 1),
        ("ToolSettings", "use_snap_peel_object") => Bit("snap_flag", 1 << 2),
        ("ToolSettings", "use_snap_self") => InvBit("snap_flag", 1 << 4),
        ("ToolSettings", "use_snap_grid_absolute") => Bit("snap_flag", 1 << 5),
        ("ToolSettings", "use_snap_backface_culling") => Bit("snap_flag", 1 << 6),
        ("ToolSettings", "snap_target") => Enum(
            "snap_target",
            &[("CLOSEST", 0), ("CENTER", 1), ("MEDIAN", 2), ("ACTIVE", 3)],
        ),
        ("ToolSettings", "double_threshold") if record.field("doublimit").is_some() => {
            Number("doublimit", 0.0, 1.0)
        }
        ("ToolSettings", "use_mesh_automerge") if record.field("automerge").is_some() => {
            Bit("automerge", 1)
        }
        ("ToolSettings", "proportional_size") if record.field("proportional_size").is_some() => {
            Number("proportional_size", 1e-5, 1e5)
        }
        ("ToolSettings", "transform_pivot_point")
            if record.field("transform_pivot_point").is_some() =>
        {
            Enum(
                "transform_pivot_point",
                &[
                    ("BOUNDING_BOX_CENTER", 0),
                    ("CURSOR", 1),
                    ("INDIVIDUAL_ORIGINS", 2),
                    ("MEDIAN_POINT", 3),
                    ("ACTIVE_ELEMENT", 4),
                ],
            )
        }
        ("Object", "location") => Vector("loc", 3),
        ("Object", "scale") => Vector(
            if record.field("scale").is_some() {
                "scale"
            } else {
                "size"
            },
            3,
        ),
        ("Object", "rotation_euler") => Vector("rot", 3),
        ("Object", "rotation_quaternion") => Vector("quat", 4),
        ("Object", "delta_location") => Vector("dloc", 3),
        ("Object", "delta_rotation_euler") => Vector("drot", 3),
        ("Object", "delta_rotation_quaternion") => Vector("dquat", 4),
        ("Object", "delta_scale") => Vector("dscale", 3),
        ("Object", "rotation_mode") => Enum(
            "rotmode",
            &[
                ("AXIS_ANGLE", -1),
                ("QUATERNION", 0),
                ("XYZ", 1),
                ("XZY", 2),
                ("YXZ", 3),
                ("YZX", 4),
                ("ZXY", 5),
                ("ZYX", 6),
            ],
        ),
        ("Object", "matrix_parent_inverse") => Vector("parentinv", 16),
        ("Object", "color") => Vector("col", 4),
        ("Object", "hide_viewport") => Bit(flag, 1),
        ("Object", "hide_select") => Bit(flag, 2),
        ("Object", "hide_render") => Bit(flag, 4),
        ("Object", "hide_probe_volume") => Bit(flag, 1 << 11),
        ("Object", "hide_probe_sphere") => Bit(flag, 1 << 12),
        ("Object", "hide_probe_plane") => Bit(flag, 1 << 13),
        ("Object", "hide_surface_pick") => Bit(flag, 1 << 14),
        ("Object", "visible_camera") => InvBit(flag, 1 << 3),
        ("Object", "visible_diffuse") => InvBit(flag, 1 << 4),
        ("Object", "visible_glossy") => InvBit(flag, 1 << 5),
        ("Object", "visible_transmission") => InvBit(flag, 1 << 6),
        ("Object", "visible_volume_scatter") => InvBit(flag, 1 << 7),
        ("Object", "visible_shadow") => InvBit(flag, 1 << 8),
        ("Object", "visible_raycast") => InvBit(flag, 1 << 15),
        ("Object", "is_holdout") => Bit(flag, 1 << 9),
        ("Object", "is_shadow_catcher") => Bit(flag, 1 << 10),
        ("Object", "parent_type") => MaskedEnum(
            "partype",
            15,
            &[
                ("OBJECT", 0),
                ("ARMATURE", 4),
                ("LATTICE", 4),
                ("VERTEX", 5),
                ("VERTEX_3", 6),
                ("BONE", 7),
            ],
        ),
        ("Object", "parent_bone") => Text("parsubstr"),
        ("Object", "parent_bone_head_tail_factor") => Number("parent_bone_head_tail_factor", 0.0, 1.0),
        ("Object", "lock_rotations_4d") => Bit("protectflag", 1 << 10),
        ("Object", "use_simulation_cache") => Bit("flag", 1 << 11),
        ("Object", "shadow_terminator_geometry_offset") => Number("shadow_terminator_geometry_offset", 0.0, f32::MAX as f64),
        ("Object", "parent_vertices") => IntVector(&["par1", "par2", "par3"]),
        ("Object", "show_only_shape_key") if record.field("shapeflag").is_some() => {
            Bit("shapeflag", 1)
        }
        ("Object", "use_shape_key_edit_mode") if record.field("shapeflag").is_some() => {
            Bit("shapeflag", 1 << 2)
        }
        ("Object", "pass_index") if record.field("index").is_some() => Int("index", 0, 32767),
        ("Object", "display_type") => Enum(
            "dt",
            &[
                ("BOUNDS", 1),
                ("WIRE", 2),
                ("SOLID", 3),
                ("TEXTURED", 5),
                ("TEXTURED", 0),
                ("SOLID", 4),
                ("TEXTURED", 6),
            ],
        ),
        ("Object", "empty_display_size") => Number("empty_drawsize", 0.0001, 1000.),
        ("bArmature", "relation_line_position") => MaskedEnum("flag", 1 << 5, &[("TAIL", 0), ("HEAD", 1 << 5)]),
        ("Object", "empty_display_type") => Enum(
            "empty_drawtype",
            &[
                ("PLAIN_AXES", 2),
                ("ARROWS", 1),
                ("SINGLE_ARROW", 4),
                ("CIRCLE", 3),
                ("CUBE", 5),
                ("CONE", 7),
                ("SPHERE", 6),
                ("IMAGE", 8),
            ],
        ),
        ("Object", "empty_image_offset") if record.field("ima_ofs").is_some() => {
            Vector("ima_ofs", 2)
        }
        ("Camera", "display_size") => Number("drawsize", 0.01, 1000.),
        ("Camera", "lens") => Number("lens", 1., MAX),
        ("Camera", "clip_start") => Number("clipsta", 1e-6, MAX),
        ("Camera", "clip_end") => Number("clipend", 1e-6, MAX),
        ("Camera", "ortho_scale") => Number("ortho_scale", 1e-6, MAX),
        ("Camera", "sensor_width") => Number("sensor_x", 1., MAX),
        ("Camera", "sensor_height") => Number("sensor_y", 1., MAX),
        ("Camera", "shift_x") => Number("shiftx", -MAX, MAX),
        ("Camera", "shift_y") => Number("shifty", -MAX, MAX),
        ("Camera", "type") => Enum(
            "type",
            &[("PERSP", 0), ("ORTHO", 1), ("PANO", 2), ("CUSTOM", 3)],
        ),
        ("Camera", "panorama_type") => Enum(
            "panorama_type",
            &[
                ("EQUIRECTANGULAR", 0),
                ("FISHEYE_EQUIDISTANT", 1),
                ("FISHEYE_EQUISOLID", 2),
                ("MIRRORBALL", 3),
                ("FISHEYE_LENS_POLYNOMIAL", 4),
                ("EQUIANGULAR_CUBEMAP_FACE", 5),
                ("CENTRAL_CYLINDRICAL", 6),
            ],
        ),
        ("Camera", "sensor_fit") => Enum(
            "sensor_fit",
            &[("AUTO", 0), ("HORIZONTAL", 1), ("VERTICAL", 2)],
        ),
        ("Camera", "dof.use_dof") => Bit("dof.flag", 1),
        ("Camera", "dof.focus_distance") => Number("dof.focus_distance", 0., MAX),
        ("Camera", "dof.aperture_fstop") => Number("dof.aperture_fstop", 0., MAX),
        ("Camera", "dof.aperture_blades") => Int("dof.aperture_blades", 0, 16),
        ("Camera", "dof.aperture_rotation") => Number(
            "dof.aperture_rotation",
            -std::f64::consts::PI,
            std::f64::consts::PI,
        ),
        ("Camera", "dof.aperture_ratio") => Number("dof.aperture_ratio", 0.01, MAX),
        ("Lamp" | "Light", "type") => Enum(
            "type",
            &[("POINT", 0), ("SUN", 1), ("SPOT", 2), ("AREA", 4)],
        ),
        ("Lamp" | "Light", "energy") => Number(
            if record.field("energy_new").is_some() {
                "energy_new"
            } else {
                "energy"
            },
            -MAX,
            MAX,
        ),
        ("Lamp" | "Light", "color") => Color(RGB),
        ("Lamp" | "Light", "size") => Number("area_size", 0., MAX),
        ("Lamp" | "Light", "size_y") => Number("area_sizey", 0., MAX),
        ("Lamp" | "Light", "angle") => Number("sun_angle", 0., std::f64::consts::PI),
        ("Lamp" | "Light", "shadow_soft_size") => Number("radius", 0., MAX),
        ("Lamp" | "Light", "spot_blend") => Number("spotblend", 0., 1.),
        ("Lamp" | "Light", "spot_size") => Number("spotsize", 0., std::f64::consts::PI),
        ("Lamp" | "Light", "shape") => Enum(
            "area_shape",
            &[("SQUARE", 0), ("RECTANGLE", 1), ("DISK", 4), ("ELLIPSE", 5)],
        ),
        ("Lamp" | "Light", "spread") => Number("area_spread", 0., std::f64::consts::PI),
        ("Lamp" | "Light", "exposure") => Number("exposure", -32., 32.),
        ("Lamp" | "Light", "normalize") => InvBit("mode", 1 << 25),
        ("Lamp" | "Light", "use_temperature") => Bit("mode", 1 << 24),
        ("Lamp" | "Light", "temperature") => Number("temperature", 800., 20000.),
        ("Lamp" | "Light", "diffuse_factor") => Number("diff_fac", 0., MAX),
        ("Lamp" | "Light", "specular_factor") => Number("spec_fac", 0., MAX),
        ("Lamp" | "Light", "use_shadow") => Bit("mode", 1),
        ("Lamp" | "Light", "use_soft_falloff") => Bit("mode", 1 << 21),
        ("Lamp" | "Light", "transmission_factor") => Number("transmission_fac", 0., MAX),
        ("Lamp" | "Light", "volume_factor") => Number("volume_fac", 0., MAX),
        ("World", "color") => Color(&["horr", "horg", "horb"]),
        ("Material", "diffuse_color") => Color(&["r", "g", "b", "a"]),
        ("Material", "roughness") => Number("roughness", 0., 1.),
        ("Material", "metallic") => Number("metallic", 0., 1.),
        ("Material", "alpha") => Number("alpha", 0., 1.),
        ("Material", "surface_render_method") => Enum(
            "surface_render_method",
            &[("DITHERED", 0), ("BLENDED", 1)],
        ),
        ("Material", "blend_method") => Enum(
            "blend_method",
            &[("OPAQUE", 0), ("CLIP", 3), ("HASHED", 4), ("BLEND", 5)],
        ),
        ("Material", "displacement_method") => Enum(
            "displacement_method",
            &[("BUMP", 0), ("DISPLACEMENT", 1), ("BOTH", 2)],
        ),
        ("Material", "thickness_mode") => Enum(
            "thickness_mode",
            &[("SPHERE", 0), ("SLAB", 1)],
        ),
        ("Material", "volume_intersection_method") => Enum(
            "volume_intersection_method",
            &[("FAST", 0), ("ACCURATE", 1)],
        ),
        ("Material", "alpha_threshold") => Number("alpha_threshold", 0., 1.),
        ("Material", "refraction_depth") => Number("refract_depth", 0., MAX),
        ("Material", "specular_intensity") => Number("spec", 0., 1.),
        ("Material", "specular_color") => Color(&["specr", "specg", "specb"]),
        ("Material", "pass_index") => Int("index", 0, 32767),
        ("Collection", "hide_viewport") => Bit("flag", 1),
        ("Collection", "hide_select") => Bit("flag", 2),
        ("Collection", "hide_render") => Bit("flag", 8),
        ("CollectionObject" | "CollectionChild", "sort_index") =>
            Int("sort_index", i32::MIN as i64, i32::MAX as i64),
        ("CollectionObject", "parented_sort_index") =>
            Int("parented_sort_index", i32::MIN as i64, i32::MAX as i64),
        ("CollectionObject" | "CollectionChild", "light_linking.link_state") =>
            Enum("light_linking.link_state", &[("INCLUDE", 0), ("EXCLUDE", 1)]),
        ("LayerCollection", "exclude") => Bit("flag", 1 << 4),
        ("LayerCollection", "holdout") => Bit("flag", 1 << 5),
        ("LayerCollection", "indirect_only") => Bit("flag", 1 << 6),
        ("LayerCollection", "hide_viewport") => Bit("flag", 1 << 7),
        ("Collection", "instance_offset") => Vector(
            if record.field("instance_offset").is_some() {
                "instance_offset"
            } else {
                "dupli_ofs"
            },
            3,
        ),
        ("Text", "use_module") => Bit("flags", 16),
        ("Volume", "is_sequence") => Bit("is_sequence", 1),
        ("Volume", "frame_start") => Int("frame_start", -1_048_574, 1_048_574),
        ("Volume", "frame_duration") => Int("frame_duration", 0, 1_048_574),
        ("Volume", "frame_offset") => Int("frame_offset", -1_048_574, 1_048_574),
        ("Volume", "sequence_mode") => Enum(
            "sequence_mode",
            &[("CLIP", 0), ("EXTEND", 1), ("REPEAT", 2), ("PING_PONG", 3)],
        ),
        ("Image", "colorspace_settings.name") => Text("colorspace_settings.name"),
        ("Image", "use_multiview") => Bit("flag", 1 << 14),
        ("Image", "views_format") => Enum("views_format", &[("INDIVIDUAL", 0), ("STEREO_3D", 1)]),
        ("Image", "generated_color") => Vector("gen_color", 4),
        ("Stereo3dFormat", "display_mode") => Enum("display_mode", &[("ANAGLYPH", 0), ("INTERLACE", 1), ("PAGEFLIP", 2), ("SIDEBYSIDE", 3), ("TOPBOTTOM", 4)]),
        ("Stereo3dFormat", "anaglyph_type") => Enum("anaglyph_type", &[("RED_CYAN", 0), ("GREEN_MAGENTA", 1), ("YELLOW_BLUE", 2)]),
        ("Stereo3dFormat", "interlace_type") => Enum("interlace_type", &[("ROW_INTERLEAVED", 0), ("COLUMN_INTERLEAVED", 1), ("CHECKERBOARD_INTERLEAVED", 2)]),
        ("Stereo3dFormat", "use_interlace_swap") => Bit("flag", 1),
        ("Stereo3dFormat", "use_sidebyside_crosseyed") => Bit("flag", 2),
        ("Stereo3dFormat", "use_squeezed_frame") => Bit("flag", 4),
        ("Image", "source") => Enum(
            "source",
            &[
                ("FILE", 1),
                ("SEQUENCE", 2),
                ("MOVIE", 3),
                ("GENERATED", 4),
                ("VIEWER", 5),
                ("TILED", 6),
            ],
        ),
        ("bNode", "label") => Text("label"),
        ("bNode", "location" | "location_absolute") => NodeLocation,
        ("bNode", "width") => Number("width", 0., MAX),
        ("bNode", "mute") => Bit("flag", 1 << 9),
        ("bNode", "show_texture") => Bit("flag", 1 << 14),
        ("bConstraint", "influence") => Number("enforce", 0., 1.),
        ("bConstraint", "head_tail") => Number("headtail", 0., 1.),
        ("bConstraint", "mute") => Bit("flag", 1 << 9),
        ("FCurve", "mute") => Bit("flag", 1 << 4),
        ("FCurve", "array_index") => Int("array_index", 0, i32::MAX as i64),
        ("TimeMarker", "frame") => Int("frame", -1_048_574, 1_048_574),
        ("TimeMarker", "select") => Bit("flag", 1),
        ("bDeformGroup", "lock_weight") => Bit("flag", 1),
        ("Key", "use_relative") => Enum("type", &[("0", 0), ("1", 1)]),
        ("Key", "eval_time") => Number("ctime", -1048574., 1048574.),
        ("KeyBlock", "value") => Number("curval", -MAX, MAX),
        ("KeyBlock", "slider_min") => Number("slidermin", -MAX, MAX),
        ("KeyBlock", "slider_max") => Number("slidermax", -MAX, MAX),
        ("KeyBlock", "mute") => Bit("flag", 1),
        ("KeyBlock", "vertex_group") => Text("vgroup"),
        ("KeyBlock", "interpolation") => Enum(
            "type",
            &[
                ("KEY_LINEAR", 0),
                ("KEY_CARDINAL", 1),
                ("KEY_BSPLINE", 2),
                ("KEY_CATMULL_ROM", 3),
            ],
        ),
        ("SoftBody", "mass") => Number("nodemass", 0., MAX),
        ("SoftBody", "vertex_group_mass") => Text("namedVG_Mass"),
        ("SoftBody", "gravity") => Number("grav", -MAX, MAX),
        ("SoftBody", "friction") => Number("mediafrict", 0., MAX),
        ("SoftBody", "error_threshold") => Number("rklimit", 0.001, 10.),
        ("SoftBody", "speed") => Number("physics_speed", 0.01, 100.),
        ("SoftBody", "goal_spring") => Number("goalspring", 0., 0.999),
        ("SoftBody", "goal_friction") => Number("goalfrict", 0., 50.),
        ("SoftBody", "goal_min") => Number("mingoal", 0., 1.),
        ("SoftBody", "goal_max") => Number("maxgoal", 0., 1.),
        ("SoftBody", "goal_default") => Number("defgoal", 0., 1.),
        ("SoftBody", "pull") => Number("inspring", 0., 0.999),
        ("SoftBody", "push") => Number("inpush", 0., 0.999),
        ("SoftBody", "damping") => Number("infrict", 0., 50.),
        ("SoftBody", "vertex_group_spring") => Text("namedVG_Spring_K"),
        ("SoftBody", "bend") => Number("secondspring", 0., 10.),
        ("SoftBody", "shear") => Number("shearstiff", 0., 1.),
        ("SoftBody", "aero") => Int("aeroedge", 0, 30000),
        ("SoftBody", "plastic") => Int("plastic", 0, 100),
        ("SoftBody", "step_min") => Int("minloops", 0, 30000),
        ("SoftBody", "step_max") => Int("maxloops", 0, 30000),
        ("SoftBody", "choke") => Int("choke", 0, 100),
        ("CacheFile", "filepath") => Text("filepath"),
        ("CacheFileLayer", "filepath") => Text("filepath"),
        ("CacheFileLayer", "hide_layer") => Bit("flag", 1),
        ("CacheObjectPath", "path") => Text("path"),
        ("CacheFile", "is_sequence") => Bit("is_sequence", 1),
        ("CacheFile", "override_frame") => Bit("override_frame", 1),
        ("CacheFile", "frame") => Number("frame", -MAX, MAX),
        ("CacheFile", "frame_offset") => Number("frame_offset", -MAX, MAX),
        ("CacheFile", "scale") => Number("scale", 0.0, MAX),
        ("CacheFile", "velocity_name") => Text("velocity_name"),
        ("CacheFile", "velocity_unit") => {
            Enum("velocity_unit", &[("FRAME", 0), ("SECOND", 1)])
        }
        ("DisplaceModifierData", "strength") => Number("strength", -MAX, MAX),
        ("DisplaceModifierData", "mid_level") => Number("midlevel", -MAX, MAX),
        ("DisplaceModifierData", "direction") => Enum(
            "direction",
            &[
                ("X", 0),
                ("Y", 1),
                ("Z", 2),
                ("NORMAL", 3),
                ("RGB_TO_XYZ", 4),
                ("CUSTOM_NORMAL", 5),
            ],
        ),
        ("DisplaceModifierData", "space") => Enum("space", &[("LOCAL", 0), ("GLOBAL", 1)]),
        ("DisplaceModifierData", "invert_vertex_group") => Bit("flag", 1),
        ("SimpleDeformModifierData", "deform_method") => Enum(
            "mode",
            &[("TWIST", 1), ("BEND", 2), ("TAPER", 3), ("STRETCH", 4)],
        ),
        ("SimpleDeformModifierData", "deform_axis") => {
            Enum("deform_axis", &[("X", 0), ("Y", 1), ("Z", 2)])
        }
        ("SimpleDeformModifierData", "factor" | "angle") => Number("factor", -MAX, MAX),
        ("SimpleDeformModifierData", "limits") => Vector("limit", 2),
        ("SimpleDeformModifierData", "vertex_group") => Text("vgroup_name"),
        ("SimpleDeformModifierData", "invert_vertex_group") => Bit("flag", 1),
        ("ArmatureModifierData", "use_vertex_groups") => Bit("deformflag", 1 << 0),
        ("ArmatureModifierData", "use_bone_envelopes") => Bit("deformflag", 1 << 1),
        ("ArmatureModifierData", "use_deform_preserve_volume") => Bit("deformflag", 1 << 2),
        ("ArmatureModifierData", "use_multi_modifier") => Bit("multi", 1),
        ("ArmatureModifierData", "invert_vertex_group") => Bit("deformflag", 1 << 4),
        ("OceanModifierData", "geometry_mode") => {
            Enum("geometry_mode", &[("GENERATE", 0), ("DISPLACE", 1)])
        }
        ("OceanModifierData", "resolution") => Int("resolution", 1, 1024),
        ("OceanModifierData", "viewport_resolution") => Int("viewport_resolution", 1, 1024),
        ("OceanModifierData", "spatial_size") => Int("spatial_size", 1, 10000),
        ("OceanModifierData", "wind_velocity") => Number("wind_velocity", -MAX, MAX),
        ("OceanModifierData", "damping") => Number("damp", 0., 1.),
        ("OceanModifierData", "wave_scale_min") => Number("smallest_wave", 0., MAX),
        ("OceanModifierData", "depth") => Number("depth", 0., MAX),
        ("OceanModifierData", "wave_alignment") => Number("wave_alignment", 0., 1.),
        ("OceanModifierData", "wave_direction") => Number("wave_direction", -MAX, MAX),
        ("OceanModifierData", "wave_scale") => Number("wave_scale", 0., MAX),
        ("OceanModifierData", "choppiness") => Number("chop_amount", 0., MAX),
        ("OceanModifierData", "time") => Number("time", -MAX, MAX),
        ("OceanModifierData", "repeat_x") => Int("repeat_x", 1, 1024),
        ("OceanModifierData", "repeat_y") => Int("repeat_y", 1, 1024),
        ("OceanModifierData", "random_seed") => Int("seed", 0, i32::MAX as i64),
        ("OceanModifierData", "size") => Number("size", 0., MAX),
        ("OceanModifierData", "use_foam") => Bit("flag", 1 << 0),
        ("OceanModifierData", "use_normals") => Bit("flag", 1 << 1),
        ("OceanModifierData", "foam_layer_name") => Text("foamlayername"),
        ("DataTransferModifierData", "use_object_transform") => Bit("flags", 1 << 0),
        ("DataTransferModifierData", "use_max_distance") => Bit("flags", 1 << 1),
        ("DataTransferModifierData", "invert_vertex_group") => Bit("flags", 1 << 2),
        ("DataTransferModifierData", "max_distance") => Number("map_max_distance", 0., MAX),
        ("DataTransferModifierData", "ray_radius") => Number("map_ray_radius", 0., MAX),
        ("DataTransferModifierData", "islands_precision") => Number("islands_precision", 0., 1.),
        ("DataTransferModifierData", "mix_factor") => Number("mix_factor", 0., 1.),
        ("DataTransferModifierData", "mix_mode") => Enum(
            "mix_mode",
            &[
                ("REPLACE", 0),
                ("ABOVE_THRESHOLD", 1),
                ("BELOW_THRESHOLD", 2),
                ("MIX", 16),
                ("ADD", 17),
                ("SUB", 18),
                ("MUL", 19),
            ],
        ),
        ("DataTransferModifierData", "vert_mapping") => Enum(
            "vmap_mode",
            &[
                ("TOPOLOGY", 0x0F00_0000),
                ("NEAREST", 0x0100_0110),
                ("EDGE_NEAREST", 0x0100_0120),
                ("EDGEINTERP_NEAREST", 0x0100_0520),
                ("POLY_NEAREST", 0x0100_0180),
                ("POLYINTERP_NEAREST", 0x0100_0580),
                ("POLYINTERP_VNORPROJ", 0x0100_0680),
                ("PROJECTED_FACE_INTERPOLATED", 0x0100_0680),
            ],
        ),
        ("DataTransferModifierData", "edge_mapping") => Enum(
            "emap_mode",
            &[
                ("TOPOLOGY", 0x0F00_0000),
                ("VERT_NEAREST", 0x0200_0110),
                ("NEAREST", 0x0200_0120),
                ("POLY_NEAREST", 0x0200_0180),
                ("EDGEINTERP_VNORPROJ", 0x0200_0610),
            ],
        ),
        ("DataTransferModifierData", "loop_mapping") => Enum(
            "lmap_mode",
            &[
                ("TOPOLOGY", 0x0F00_0000),
                ("NEAREST_NORMAL", 0x0400_0950),
                ("NEAREST_POLYNOR", 0x0400_0990),
                ("NEAREST_POLY", 0x0400_0180),
                ("POLYINTERP_NEAREST", 0x0400_0580),
                ("POLYINTERP_LNORPROJ", 0x0400_0680),
                ("PROJECTED_FACE_INTERPOLATED", 0x0400_0680),
            ],
        ),
        ("DataTransferModifierData", "poly_mapping") => Enum(
            "pmap_mode",
            &[
                ("TOPOLOGY", 0x0F00_0000),
                ("NEAREST", 0x0800_0180),
                ("NORMAL", 0x0800_0880),
                ("POLYINTERP_PNORPROJ", 0x0800_0680),
                ("PROJECTED_FACE_INTERPOLATED", 0x0800_0680),
            ],
        ),
        (ty, "vertex_group")
            if ty.ends_with("ModifierData") && record.field("defgrp_name").is_some() =>
        {
            Text("defgrp_name")
        }
        (ty, "invert_vertex_group")
            if ty.ends_with("ModifierData")
                && record.field("flag").is_some()
                && matches!(
                    ty,
                    "MaskModifierData" | "WarpModifierData" | "WaveModifierData"
                ) =>
        {
            Bit("flag", 1)
        }
        _ => return None,
    })
}
fn unit_enum(system: i64, name: &str) -> Option<(&'static str, &'static [(&'static str, i64)])> {
    const ADAPTIVE: (&str, i64) = ("ADAPTIVE", 255);
    const NONE: &[(&str, i64)] = &[ADAPTIVE];
    Some(match (name, system) {
        ("unit_settings.length_unit", 1) => (
            "unit.length_unit",
            &[ADAPTIVE, ("KILOMETERS", 0), ("METERS", 3), ("CENTIMETERS", 5),
              ("MILLIMETERS", 6), ("MICROMETERS", 7), ("NANOMETERS", 8), ("PICOMETERS", 9)],
        ),
        ("unit_settings.length_unit", 2) => (
            "unit.length_unit", &[ADAPTIVE, ("MILES", 0), ("FEET", 4), ("INCHES", 5), ("THOU", 6)],
        ),
        ("unit_settings.length_unit", _) => ("unit.length_unit", NONE),
        ("unit_settings.mass_unit", 1) => (
            "unit.mass_unit", &[ADAPTIVE, ("TONNES", 0), ("KILOGRAMS", 2), ("GRAMS", 5), ("MILLIGRAMS", 6)],
        ),
        ("unit_settings.mass_unit", 2) => (
            "unit.mass_unit", &[ADAPTIVE, ("TONNES", 0), ("CENTUM_WEIGHTS", 1),
                               ("STONES", 2), ("POUNDS", 3), ("OUNCES", 4)],
        ),
        ("unit_settings.mass_unit", _) => ("unit.mass_unit", NONE),
        ("unit_settings.time_unit", _) => (
            "unit.time_unit", &[ADAPTIVE, ("DAYS", 0), ("HOURS", 1), ("MINUTES", 2),
                               ("SECONDS", 3), ("MILLISECONDS", 4), ("MICROSECONDS", 5)],
        ),
        ("unit_settings.temperature_unit", 1) => ("unit.temperature_unit", &[ADAPTIVE, ("KELVIN", 0), ("CELSIUS", 1)]),
        ("unit_settings.temperature_unit", 2) => ("unit.temperature_unit", &[ADAPTIVE, ("KELVIN", 0), ("FAHRENHEIT", 1)]),
        ("unit_settings.temperature_unit", _) => ("unit.temperature_unit", NONE),
        _ => return None,
    })
}

fn number(v: &Value) -> Result<f64> {
    v.as_f64()
        .filter(|v| v.is_finite())
        .ok_or_else(|| ShimError::value("expected a finite number"))
}
fn matrix_number(value: &Value) -> Result<f32> {
    let number = value
        .as_f64()
        .filter(|number| number.is_finite())
        .ok_or_else(|| ShimError::value("expected a finite matrix element"))?;
    let float = number as f32;
    if !float.is_finite() {
        return Err(ShimError::range("matrix element outside f32 range"));
    }
    Ok(float)
}

/// Read a 4x4 matrix from a mathutils-style column-major flat array or four
/// row-major rows, returning a standard column-vector transform.
fn object_matrix(value: &Value) -> Result<Mat4> {
    let items = value
        .as_array()
        .ok_or_else(|| ShimError::value("matrix_world expects a 4x4 matrix"))?;
    if items.len() == 16 && items.iter().all(Value::is_number) {
        let mut flat = [0.0f32; 16];
        for (slot, value) in flat.iter_mut().zip(items) {
            *slot = matrix_number(value)?;
        }
        return Ok(Mat4::from_cols_array(&flat));
    }
    if items.len() != 4 {
        return Err(ShimError::value(
            "matrix_world expects four rows or 16 numbers",
        ));
    }
    let mut rows = [[0.0f32; 4]; 4];
    for (row, item) in rows.iter_mut().zip(items) {
        let cells = item
            .as_array()
            .filter(|cells| cells.len() == 4)
            .ok_or_else(|| ShimError::value("matrix_world rows must hold four numbers"))?;
        for (cell, value) in row.iter_mut().zip(cells) {
            *cell = matrix_number(value)?;
        }
    }
    let column = |column: usize| {
        Vec3::new(rows[0][column], rows[1][column], rows[2][column]).extend(rows[3][column])
    };
    Ok(Mat4::from_cols(column(0), column(1), column(2), column(3)))
}

fn parent_inverse(object: ba_blend::Value<'_>) -> Mat4 {
    Mat4::from_cols_array_2d(&ba_blend::scene::read_parent_inverse(object))
}

/// The matrix a parented object's basis is relative to, before its parent inverse. `world` is the
/// object's own evaluated matrix; a bone or vertex parent's matrix is worked back from it.
fn object_parent_matrix(
    engine: &NativeEngine,
    object: ba_blend::Value<'_>,
    world: Mat4,
) -> Result<Mat4> {
    if object.int("partype") & 7 == 0 {
        let parent = engine.handle(Key::id(object.ptr("parent")))?;
        let world = Mat4::from_cols_array(&engine.object_world_matrix(parent)?);
        let record = engine.value(parent)?;
        if record.int("type") == 2
            && let Some(curve) = record.follow("data").filter(|c| c.int("flag") & 8 != 0)
            && let Ok(path) = ba_anim::constraints::rig_constraints::CurvePath::read(record)
        {
            let local = path.parent_transform(engine.frame() as f32 + engine.subframe(),
                curve.int("flag"), object.int("trackflag"), object.int("upflag"))
                .map_err(ShimError::invalid)?;
            return Ok(world * local);
        }
        return Ok(world);
    }
    if object.list("constraints").next().is_some() {
        return Err(ShimError::unsupported(
            "the local matrix of a constrained object parented to a bone or vertex",
        ));
    }
    let basis = Mat4::from_cols_array_2d(&ba_blend::scene::local_matrix(object));
    let relative = parent_inverse(object) * basis;
    let determinant = relative.determinant();
    if !determinant.is_finite() || determinant.abs() <= 1e-30 {
        return Err(ShimError::value("the object's own transform is not invertible"));
    }
    Ok(world * relative.inverse())
}

pub(super) fn parse_flat_matrix(value: &Value) -> Result<Mat4> {
    let items = value
        .as_array()
        .filter(|items| items.len() == 16)
        .ok_or_else(|| ShimError::missing("object world matrix"))?;
    let mut flat = [0.0f32; 16];
    for (slot, value) in flat.iter_mut().zip(items) {
        *slot = matrix_number(value)?;
    }
    Ok(Mat4::from_cols_array(&flat))
}

fn matrix_euler(rotation: &Mat3, mode: i32) -> [f32; 3] {
    let (axes, parity) = match mode {
        2 => ([0usize, 2, 1], true),
        3 => ([1, 0, 2], true),
        4 => ([1, 2, 0], false),
        5 => ([2, 0, 1], false),
        6 => ([2, 1, 0], true),
        _ => ([0, 1, 2], false),
    };
    let (i, j, k) = (axes[0], axes[1], axes[2]);
    let at = |a: usize, b: usize| f64::from(rotation.col(a)[b]);
    let cy = (at(i, i).powi(2) + at(i, j).powi(2)).sqrt();
    let mut e1 = [0.0f64; 3];
    let mut e2 = [0.0f64; 3];
    if cy > 16.0 * 1.192_092_9e-7 {
        e1[i] = at(j, k).atan2(at(k, k));
        e1[j] = (-at(i, k)).atan2(cy);
        e1[k] = at(i, j).atan2(at(i, i));
        e2[i] = (-at(j, k)).atan2(-at(k, k));
        e2[j] = (-at(i, k)).atan2(-cy);
        e2[k] = (-at(i, j)).atan2(-at(i, i));
    } else {
        e1[i] = (-at(k, j)).atan2(at(j, j));
        e1[j] = (-at(i, k)).atan2(cy);
        e1[k] = 0.0;
        e2 = e1;
    }
    if parity {
        for value in e1.iter_mut().chain(e2.iter_mut()) {
            *value = -*value;
        }
    }
    let d1 = e1.iter().map(|value| value.abs()).sum::<f64>();
    let d2 = e2.iter().map(|value| value.abs()).sum::<f64>();
    let chosen = if d1 > d2 { e2 } else { e1 };
    chosen.map(|value| value as f32)
}

pub(super) type DecomposedTransform = ([f32; 3], [f32; 3], [f32; 3], Quat, ([f32; 3], f32));

fn euler_to_mat3_mode(e: [f32; 3], mode: i32) -> Mat3 {
    let rx = Mat3::from_rotation_x(e[0]);
    let ry = Mat3::from_rotation_y(e[1]);
    let rz = Mat3::from_rotation_z(e[2]);
    // Blender extrinsic Euler rotation orders (ROT_MODE_XYZ = 1 .. ROT_MODE_ZYX = 6).
    match mode {
        2 => ry * rz * rx, // XZY
        3 => rz * rx * ry, // YXZ
        4 => rx * rz * ry, // YZX
        5 => ry * rx * rz, // ZXY
        6 => rx * ry * rz, // ZYX
        _ => rz * ry * rx, // XYZ
    }
}

fn quat_wxyz_to_mat3(q: [f32; 4]) -> Mat3 {
    let quat = Quat::from_xyzw(q[1], q[2], q[3], q[0]);
    if quat.length_squared() > 0.0 && quat.is_finite() {
        Mat3::from_quat(quat.normalize())
    } else {
        Mat3::from_quat(Quat::from_xyzw(1.0, 0.0, 0.0, 0.0))
    }
}

fn axis_angle_to_mat3(axis: [f32; 3], angle: f32) -> Mat3 {
    let v = Vec3::from_array(axis);
    if v.length_squared() > 1e-20 && v.is_finite() && angle.is_finite() {
        Mat3::from_axis_angle(v.normalize(), angle)
    } else {
        Mat3::IDENTITY
    }
}

fn object_basis_matrix(v: Record<'_>) -> Mat4 {
    let mut loc = v.floats::<3>("loc");
    let mut scale = if v.field("scale").is_some() {
        v.floats::<3>("scale")
    } else {
        v.floats::<3>("size")
    };
    let mode = if v.field("rotmode").is_some() {
        v.int("rotmode") as i32
    } else {
        1
    };
    let rot = match mode {
        0 => quat_wxyz_to_mat3(v.floats::<4>("quat")),
        -1 => axis_angle_to_mat3(v.floats::<3>("rotAxis"), v.float("rotAngle")),
        _ => euler_to_mat3_mode(v.floats::<3>("rot"), mode),
    };
    if v.field("dloc").is_some() {
        let d = v.floats::<3>("dloc");
        for i in 0..3 {
            loc[i] += d[i];
        }
    }
    if v.field("dscale").is_some() {
        let d = v.floats::<3>("dscale");
        for i in 0..3 {
            scale[i] *= d[i];
        }
    }
    let drot = match mode {
        0 if v.field("dquat").is_some() => quat_wxyz_to_mat3(v.floats::<4>("dquat")),
        -1 if v.field("drotAxis").is_some() && v.field("drotAngle").is_some() => {
            axis_angle_to_mat3(v.floats::<3>("drotAxis"), v.float("drotAngle"))
        }
        _ if v.field("drot").is_some() => euler_to_mat3_mode(v.floats::<3>("drot"), mode),
        _ => Mat3::IDENTITY,
    };
    let rot = drot * rot;
    let scaled = Mat3::from_cols(
        rot.x_axis * scale[0],
        rot.y_axis * scale[1],
        rot.z_axis * scale[2],
    );
    Mat4::from_mat3_translation(scaled, Vec3::from_array(loc))
}

pub(super) fn decompose_object_matrix(
    object: Record<'_>,
    local: &Mat4,
    mode: i32,
) -> Result<DecomposedTransform> {
    let (mut loc, mut scale, _, quat, _) = decompose_matrix(local, mode)?;
    if object.field("dloc").is_some() {
        let dloc = object.floats::<3>("dloc");
        for i in 0..3 {
            loc[i] -= dloc[i];
        }
    }
    if object.field("dscale").is_some() {
        let dscale = object.floats::<3>("dscale");
        for i in 0..3 {
            if dscale[i].abs() > 1e-20 && dscale[i].is_finite() {
                scale[i] /= dscale[i];
            }
        }
    }
    let drot = match mode {
        0 if object.field("dquat").is_some() => quat_wxyz_to_mat3(object.floats::<4>("dquat")),
        -1 if object.field("drotAxis").is_some() && object.field("drotAngle").is_some() => {
            axis_angle_to_mat3(object.floats::<3>("drotAxis"), object.float("drotAngle"))
        }
        _ if object.field("drot").is_some() => {
            euler_to_mat3_mode(object.floats::<3>("drot"), mode)
        }
        _ => Mat3::IDENTITY,
    };
    let rot_mat = drot.transpose() * Mat3::from_quat(quat);
    let mut out_quat = Quat::from_mat3(&rot_mat);
    if !out_quat.is_finite() {
        out_quat = Quat::IDENTITY;
    } else if out_quat.length_squared() > 0.0 {
        out_quat = out_quat.normalize();
    }
    let euler = matrix_euler(&rot_mat, mode);
    let (axis, angle) = out_quat.to_axis_angle();
    let (axis, angle) = if axis.is_finite() && angle.is_finite() {
        let axis = if axis.length_squared() > 1e-20 {
            axis.normalize().to_array()
        } else {
            [0.0, 1.0, 0.0]
        };
        (axis, angle)
    } else {
        ([0.0, 1.0, 0.0], 0.0)
    };
    Ok((loc, scale, euler, out_quat, (axis, angle)))
}

pub(super) fn write_object_transform(
    edit: &mut super::Edit<'_>, key: super::Key, mode: i32,
    (location, scale, euler, quat, (axis, angle)): DecomposedTransform,
) -> Result<()> {
    let object = edit.value(key)?;
    let has_rot_axis = object.field("rotAxis").is_some() && object.field("rotAngle").is_some();
    let scale_key = if object.field("scale").is_some() { "scale" } else { "size" };
    edit.floats(key, "loc", &location)?;
    edit.floats(key, scale_key, &scale)?;
    match mode {
        0 => edit.floats(key, "quat", &[quat.w, quat.x, quat.y, quat.z]),
        -1 if has_rot_axis => {
            edit.floats(key, "rotAxis", &axis)?;
            edit.floats(key, "rotAngle", &[angle])
        }
        _ => edit.floats(key, "rot", &euler),
    }
}

pub(super) fn decompose_matrix(matrix: &Mat4, mode: i32) -> Result<DecomposedTransform> {
    let translation = [matrix.w_axis.x, matrix.w_axis.y, matrix.w_axis.z];
    let mut columns = [
        matrix.x_axis.truncate(),
        matrix.y_axis.truncate(),
        matrix.z_axis.truncate(),
    ];
    let mut scale = [0.0f32; 3];
    for (column, size) in columns.iter_mut().zip(scale.iter_mut()) {
        let length = column.length();
        *size = length;
        *column = if length > 1e-20 && length.is_finite() {
            *column / length
        } else {
            Vec3::ZERO
        };
    }
    let determinant = columns[0].dot(columns[1].cross(columns[2]));
    if determinant < 0.0 {
        for column in &mut columns {
            *column = -*column;
        }
        for size in &mut scale {
            *size = -*size;
        }
    }
    let rotation = Mat3::from_cols(columns[0], columns[1], columns[2]);
    let mut quat = Quat::from_mat3(&rotation);
    if !quat.is_finite() {
        quat = Quat::IDENTITY;
    }
    if quat.length_squared() > 0.0 {
        quat = quat.normalize();
    }
    let euler = matrix_euler(&rotation, mode);
    let (axis, angle) = quat.to_axis_angle();
    let (axis, angle) = if axis.is_finite() && angle.is_finite() {
        let axis = if axis.length_squared() > 1e-20 {
            axis.normalize().to_array()
        } else {
            [0.0, 1.0, 0.0]
        };
        (axis, angle)
    } else {
        ([0.0, 1.0, 0.0], 0.0)
    };
    if !translation.iter().all(|value| value.is_finite())
        || !scale.iter().all(|value| value.is_finite())
        || !euler.iter().all(|value| value.is_finite())
    {
        return Err(ShimError::value("non-finite transform value"));
    }
    Ok((translation, scale, euler, quat, (axis, angle)))
}

fn vector(value: &Value, n: usize) -> Result<Vec<f32>> {
    let values = value
        .as_array()
        .filter(|v| v.len() == n)
        .ok_or_else(|| ShimError::value(format!("expected {n} components")))?;
    values
        .iter()
        .map(|v| {
            let f = number(v)? as f32;
            if !f.is_finite() {
                return Err(ShimError::range("component outside f32 range"));
            }
            Ok(f)
        })
        .collect()
}
/// The components a vector socket shows; files from before 2D and 4D sockets store none.
fn vector_dimensions(data: Record<'_>) -> usize {
    match data.int("dimensions") {
        2 => 2,
        4 => 4,
        _ => 3,
    }
}
fn socket_default(v: Record<'_>) -> Result<Value> {
    let data = v
        .follow("default_value")
        .ok_or_else(|| ShimError::missing("socket default value"))?;
    Ok(match data.ty() {
        "bNodeSocketValueFloat" => json!(data.float("value")),
        "bNodeSocketValueInt" => json!(data.int("value")),
        "bNodeSocketValueBoolean" => json!(data.int("value") != 0),
        "bNodeSocketValueVector" => json!(data.floats::<4>("value")[..vector_dimensions(data)]),
        "bNodeSocketValueRGBA" => json!(data.floats::<4>("value")),
        "bNodeSocketValueString" => json!(data.string("value")),
        _ => return Err(ShimError::unsupported("unsupported socket value")),
    })
}
fn node_location(v: Record<'_>) -> Result<Vec<f32>> {
    if v.field("location").is_some() {
        return Ok(v.floats::<2>("location").to_vec());
    }
    if v.field("locx").is_some() && v.field("locy").is_some() {
        return Ok(vec![v.float("locx"), v.float("locy")]);
    }
    Err(ShimError::missing("bNode.location"))
}
fn name_path(v: Record<'_>) -> &'static str {
    if v.field("id.name").is_some() {
        "id.name"
    } else if v.field("modifier.name").is_some() {
        "modifier.name"
    } else if v.ty().starts_with("BoidRule") && v.field("rule.name").is_some() {
        "rule.name"
    } else {
        "name"
    }
}
const CYCLES_BOOLS: &[(&str, bool)] = &[
    ("shading_system", false),
    ("preview_pause", false),
    ("use_denoising", true),
    ("denoising_use_gpu", false),
    ("use_preview_denoising", false),
    ("preview_denoising_use_gpu", true),
    ("use_sample_subset", false),
    ("preview_scrambling_distance", false),
    ("auto_scrambling_distance", false),
    ("use_adaptive_sampling", true),
    ("use_preview_adaptive_sampling", true),
    ("use_light_tree", true),
    ("caustics_reflective", true),
    ("caustics_refractive", true),
    ("use_guiding", false),
    ("use_deterministic_guiding", true),
    ("use_surface_guiding", true),
    ("use_volume_guiding", true),
    ("use_guiding_direct_light", true),
    ("use_guiding_mis_weights", true),
    ("volume_biased", false),
    ("film_transparent_glass", false),
    ("use_pixel_jitter", false),
    ("use_animated_seed", false),
    ("debug_use_spatial_splits", false),
    ("debug_use_hair_bvh", true),
    ("debug_use_compact_bvh", false),
    ("use_camera_cull", false),
    ("use_distance_cull", false),
    ("use_fast_gi", false),
    ("use_auto_tile", true),
    ("debug_use_cpu_avx2", true),
    ("debug_use_cpu_sse42", true),
    ("debug_use_cuda_adaptive_compile", false),
    ("debug_use_optix_debug", false),
    ("debug_use_hip_adaptive_compile", false),
    ("debug_use_metal_adaptive_compile", false),
    ("debug_use_texture_cache_eviction", true),
];

const CYCLES_INTS: &[(&str, i64)] = &[
    ("preview_denoising_start_sample", 1),
    ("preview_samples", 1024),
    ("sample_offset", 0),
    ("sample_subset_length", 2048),
    ("adaptive_min_samples", 0),
    ("preview_adaptive_min_samples", 0),
    ("min_light_bounces", 0),
    ("min_transparent_bounces", 0),
    ("guiding_training_samples", 128),
    ("max_bounces", 12),
    ("diffuse_bounces", 4),
    ("glossy_bounces", 4),
    ("transmission_bounces", 12),
    ("volume_bounces", 0),
    ("transparent_max_bounces", 8),
    ("volume_max_steps", 1024),
    ("max_subdivisions", 12),
    ("seed", 0),
    ("debug_bvh_time_steps", 0),
    ("ao_bounces", 1),
    ("ao_bounces_render", 1),
    ("tile_size", 2048),
    ("debug_texture_cache_preserve_unused", 0),
];

const CYCLES_FLOATS: &[(&str, f64)] = &[
    ("time_limit", 0.0),
    ("scrambling_distance", 1.0),
    ("light_sampling_threshold", 0.01),
    ("adaptive_threshold", 0.01),
    ("preview_adaptive_threshold", 0.1),
    ("blur_glossy", 1.0),
    ("surface_guiding_probability", 0.5),
    ("volume_guiding_probability", 0.5),
    ("guiding_roughness_threshold", 0.05),
    ("volume_step_rate", 1.0),
    ("volume_preview_step_rate", 1.0),
    ("dicing_rate", 1.0),
    ("preview_dicing_rate", 8.0),
    ("offscreen_dicing_scale", 4.0),
    ("film_exposure", 1.0),
    ("film_transparent_roughness", 0.1),
    ("filter_width", 1.5),
    ("sample_clamp_direct", 0.0),
    ("sample_clamp_indirect", 10.0),
    ("camera_cull_margin", 0.1),
    ("distance_cull_margin", 50.0),
    ("rolling_shutter_duration", 0.1),
    ("texture_resolution", 1.0),
    ("texture_resolution_render", 1.0),
];

const CYCLES_DEVICE: &[(&str, i64)] = &[("CPU", 0), ("GPU", 1)];

const CYCLES_DENOISER: &[(&str, i64)] = &[
    ("NONE", 0),
    ("OPTIX", 2),
    ("OPENIMAGEDENOISE", 4),
    ("DLSS", 8),
];

const CYCLES_PREVIEW_DENOISER: &[(&str, i64)] = &[
    ("AUTO", 0),
    ("NONE", 0),
    ("OPTIX", 2),
    ("OPENIMAGEDENOISE", 4),
    ("DLSS", 8),
];

const CYCLES_DENOISING_PREFILTER: &[(&str, i64)] =
    &[("NONE", 1), ("FAST", 2), ("ACCURATE", 3)];

const CYCLES_DENOISING_QUALITY: &[(&str, i64)] =
    &[("HIGH", 1), ("BALANCED", 2), ("FAST", 3)];

const CYCLES_DENOISING_INPUT_PASSES: &[(&str, i64)] = &[
    ("RGB", 1),
    ("RGB_ALBEDO", 2),
    ("RGB_ALBEDO_NORMAL", 3),
];

const CYCLES_UPSCALE_QUALITY: &[(&str, i64)] = &[
    ("NONE", 0),
    ("QUALITY", 1),
    ("BALANCED", 2),
    ("PERFORMANCE", 3),
    ("ULTRA_PERFORMANCE", 4),
];

const CYCLES_SAMPLING_PATTERN: &[(&str, i64)] = &[
    ("SOBOL_BURLEY", 0),
    ("TABULATED_SOBOL", 1),
    ("BLUE_NOISE", 2),
    ("BLUE_NOISE_FIRST", 3),
    ("BLUE_NOISE_ROUND", 4),
    ("AUTOMATIC", 5),
];

const CYCLES_LAYER_SAMPLES: &[(&str, i64)] =
    &[("USE", 0), ("BOUNDED", 1), ("IGNORE", 2)];

const CYCLES_DIRECT_LIGHT_SAMPLING: &[(&str, i64)] = &[
    ("MULTIPLE_IMPORTANCE_SAMPLING", 0),
    ("FORWARD_PATH_TRACING", 1),
    ("NEXT_EVENT_ESTIMATION", 2),
];

const CYCLES_PIXEL_FILTER: &[(&str, i64)] = &[
    ("BOX", 0),
    ("GAUSSIAN", 1),
    ("BLACKMAN_HARRIS", 2),
];

const CYCLES_GUIDING_DISTRIBUTION: &[(&str, i64)] = &[
    ("PARALLAX_AWARE_VMM", 0),
    ("DIRECTIONAL_QUAD_TREE", 1),
    ("VMM", 2),
];

const CYCLES_GUIDING_DIRECTIONAL_SAMPLING: &[(&str, i64)] =
    &[("MIS", 0), ("RIS", 1), ("ROUGHNESS", 2)];

const CYCLES_DEBUG_BVH_TYPE: &[(&str, i64)] = &[("DYNAMIC_BVH", 0), ("STATIC_BVH", 1)];

const CYCLES_DEBUG_BVH_LAYOUT: &[(&str, i64)] = &[("BVH2", 1), ("EMBREE", 4)];

const CYCLES_BAKE_TYPE: &[(&str, i64)] = &[
    ("COMBINED", 0),
    ("AO", 1),
    ("SHADOW", 2),
    ("POSITION", 11),
    ("NORMAL", 3),
    ("UV", 4),
    ("ROUGHNESS", 5),
    ("EMIT", 6),
    ("ENVIRONMENT", 7),
    ("DIFFUSE", 8),
    ("GLOSSY", 9),
    ("TRANSMISSION", 10),
];

const CYCLES_ROLLING_SHUTTER_TYPE: &[(&str, i64)] = &[("NONE", 0), ("TOP", 1)];

const CYCLES_TEXTURE_LIMIT: &[(&str, i64)] = &[
    ("OFF", 0),
    ("128", 1),
    ("256", 2),
    ("512", 3),
    ("1024", 4),
    ("2048", 5),
    ("4096", 6),
    ("8192", 7),
];

const CYCLES_FAST_GI_METHOD: &[(&str, i64)] = &[("REPLACE", 0), ("ADD", 1)];

const CYCLES_CURVE_SHAPE: &[(&str, i64)] =
    &[("RIBBONS", 0), ("THICK", 1), ("THICK_LINEAR", 2)];

const MATERIAL_CYCLES_EMISSION_SAMPLING: &[(&str, i64)] = &[
    ("NONE", 0),
    ("AUTO", 1),
    ("FRONT", 2),
    ("BACK", 3),
    ("FRONT_BACK", 4),
];

const MATERIAL_CYCLES_DISPLACEMENT: &[(&str, i64)] =
    &[("BUMP", 0), ("DISPLACEMENT", 1), ("BOTH", 2)];

const MATERIAL_CYCLES_VOLUME_SAMPLING: &[(&str, i64)] = &[
    ("DISTANCE", 0),
    ("EQUIANGULAR", 1),
    ("MULTIPLE_IMPORTANCE", 2),
];

const MATERIAL_CYCLES_VOLUME_INTERPOLATION: &[(&str, i64)] =
    &[("LINEAR", 0), ("CUBIC", 1)];

fn cycles_enum_spec(key: &str) -> Option<(&'static [(&'static str, i64)], &'static str)> {
    Some(match key {
        "device" => (CYCLES_DEVICE, "CPU"),
        "denoiser" => (CYCLES_DENOISER, "OPENIMAGEDENOISE"),
        "preview_denoiser" => (CYCLES_PREVIEW_DENOISER, "AUTO"),
        "denoising_prefilter" => (CYCLES_DENOISING_PREFILTER, "ACCURATE"),
        "preview_denoising_prefilter" => (CYCLES_DENOISING_PREFILTER, "FAST"),
        "denoising_quality" => (CYCLES_DENOISING_QUALITY, "HIGH"),
        "preview_denoising_quality" => (CYCLES_DENOISING_QUALITY, "BALANCED"),
        "denoising_input_passes" => (CYCLES_DENOISING_INPUT_PASSES, "RGB_ALBEDO_NORMAL"),
        "preview_denoising_input_passes" => (CYCLES_DENOISING_INPUT_PASSES, "RGB_ALBEDO"),
        "preview_denoising_upscale_quality" => (CYCLES_UPSCALE_QUALITY, "BALANCED"),
        "sampling_pattern" => (CYCLES_SAMPLING_PATTERN, "AUTOMATIC"),
        "use_layer_samples" => (CYCLES_LAYER_SAMPLES, "USE"),
        "direct_light_sampling_type" => {
            (CYCLES_DIRECT_LIGHT_SAMPLING, "MULTIPLE_IMPORTANCE_SAMPLING")
        }
        "guiding_distribution_type" => (CYCLES_GUIDING_DISTRIBUTION, "PARALLAX_AWARE_VMM"),
        "guiding_directional_sampling_type" => {
            (CYCLES_GUIDING_DIRECTIONAL_SAMPLING, "RIS")
        }
        "pixel_filter_type" => (CYCLES_PIXEL_FILTER, "BLACKMAN_HARRIS"),
        "debug_bvh_type" => (CYCLES_DEBUG_BVH_TYPE, "DYNAMIC_BVH"),
        "bake_type" => (CYCLES_BAKE_TYPE, "COMBINED"),
        "rolling_shutter_type" => (CYCLES_ROLLING_SHUTTER_TYPE, "NONE"),
        "texture_limit" | "texture_limit_render" => (CYCLES_TEXTURE_LIMIT, "OFF"),
        "debug_bvh_layout" => (CYCLES_DEBUG_BVH_LAYOUT, "EMBREE"),
        "fast_gi_method" => (CYCLES_FAST_GI_METHOD, "REPLACE"),
        _ => return None,
    })
}

fn cycles_bool(raw: Option<&Value>, default: bool) -> bool {
    match raw {
        Some(Value::Bool(value)) => *value,
        Some(value) => value
            .as_i64()
            .map(|n| n != 0)
            .or_else(|| {
                value
                    .as_f64()
                    .filter(|n| n.is_finite())
                    .map(|n| n != 0.0)
            })
            .unwrap_or(default),
        None => default,
    }
}

fn cycles_int(raw: Option<&Value>) -> Option<i64> {
    raw.and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_f64().filter(|n| n.is_finite()).map(|n| n as i64))
    })
}

fn cycles_float(raw: Option<&Value>) -> Option<f64> {
    raw.and_then(|v| v.as_f64().filter(|n| n.is_finite()))
}

fn cycles_enum_get(
    raw: Option<&Value>,
    items: &[(&'static str, i64)],
    default: &'static str,
) -> &'static str {
    let id = match raw {
        Some(Value::String(s)) => {
            return items
                .iter()
                .find(|(label, _)| label.eq_ignore_ascii_case(s))
                .map_or(default, |(label, _)| *label);
        }
        Some(value) => value
            .as_i64()
            .or_else(|| value.as_f64().filter(|n| n.is_finite()).map(|n| n as i64)),
        None => None,
    };
    id.and_then(|id| items.iter().find(|(_, item)| *item == id).map(|(label, _)| *label))
        .unwrap_or(default)
}

fn cycles_enum_store(key: &str, value: &Value, items: &[(&str, i64)]) -> Result<Value> {
    match value {
        Value::String(s) => items
            .iter()
            .find(|(label, _)| *label == s)
            .map(|(_, id)| json!(id))
            .ok_or_else(|| ShimError::value(format!("invalid cycles.{key} '{s}'"))),
        Value::Number(n) => n
            .as_i64()
            .filter(|id| items.iter().any(|(_, item)| item == id))
            .map(|id| json!(id))
            .ok_or_else(|| ShimError::range(format!("cycles.{key}"))),
        _ => Err(ShimError::value(format!(
            "cycles.{key} expects string or int"
        ))),
    }
}

const SHADER_MIX_BLEND_TYPES: &[(&str, i64)] = &[
    ("MIX", 0),
    ("ADD", 1),
    ("MULTIPLY", 2),
    ("SUBTRACT", 3),
    ("SCREEN", 4),
    ("DIVIDE", 5),
    ("DIFFERENCE", 6),
    ("DARKEN", 7),
    ("LIGHTEN", 8),
    ("OVERLAY", 9),
    ("DODGE", 10),
    ("BURN", 11),
    ("HUE", 12),
    ("SATURATION", 13),
    ("VALUE", 14),
    ("COLOR", 15),
    ("SOFT_LIGHT", 16),
    ("LINEAR_LIGHT", 17),
    ("EXCLUSION", 18),
];

const SHADER_MATH_OPS: &[(&str, i64)] = &[
    ("ADD", 0),
    ("SUBTRACT", 1),
    ("MULTIPLY", 2),
    ("DIVIDE", 3),
    ("SINE", 4),
    ("COSINE", 5),
    ("TANGENT", 6),
    ("ARCSINE", 7),
    ("ARCCOSINE", 8),
    ("ARCTANGENT", 9),
    ("POWER", 10),
    ("LOGARITHM", 11),
    ("MINIMUM", 12),
    ("MAXIMUM", 13),
    ("ROUND", 14),
    ("LESS_THAN", 15),
    ("GREATER_THAN", 16),
    ("MODULO", 17),
    ("ABSOLUTE", 18),
    ("ARCTAN2", 19),
    ("FLOOR", 20),
    ("CEIL", 21),
    ("FRACTION", 22),
    ("SQRT", 23),
    ("INVERSESQRT", 24),
    ("SIGN", 25),
    ("EXPONENT", 26),
    ("RADIANS", 27),
    ("DEGREES", 28),
    ("SINH", 29),
    ("COSH", 30),
    ("TANH", 31),
    ("TRUNC", 32),
    ("SNAP", 33),
    ("WRAP", 34),
    ("COMPARE", 35),
    ("MULTIPLY_ADD", 36),
    ("PINGPONG", 37),
    ("SMOOTH_MIN", 38),
    ("SMOOTH_MAX", 39),
    ("FLOORED_MODULO", 40),
];

const SHADER_VECTOR_MATH_OPS: &[(&str, i64)] = &[
    ("ADD", 0),
    ("SUBTRACT", 1),
    ("MULTIPLY", 2),
    ("DIVIDE", 3),
    ("CROSS_PRODUCT", 4),
    ("PROJECT", 5),
    ("REFLECT", 6),
    ("DOT_PRODUCT", 7),
    ("DISTANCE", 8),
    ("LENGTH", 9),
    ("SCALE", 10),
    ("NORMALIZE", 11),
    ("SNAP", 12),
    ("FLOOR", 13),
    ("CEIL", 14),
    ("MODULO", 15),
    ("FRACTION", 16),
    ("ABSOLUTE", 17),
    ("MINIMUM", 18),
    ("MAXIMUM", 19),
    ("WRAP", 20),
    ("SINE", 21),
    ("COSINE", 22),
    ("TANGENT", 23),
    ("REFRACT", 24),
    ("FACEFORWARD", 25),
    ("MULTIPLY_ADD", 26),
    ("POWER", 27),
    ("SIGN", 28),
    ("ROUND", 29),
];

impl NativeEngine {
    fn driven_adt_and_path(&self, h: Handle, path: &str) -> Result<Option<(Record<'_>, String)>> {
        let h = self.driver_base(h, path);
        let value = self.value(h)?;
        let ty = value.ty();
        if matches!(ty, "bNode" | "bNodeSocket") {
            let Some(owner) = self.document().get(h.key.owner) else {
                return Ok(None);
            };
            let tree = if owner.ty() == "bNodeTree" {
                Some(owner)
            } else {
                owner
                    .follow("nodetree")
                    .filter(|tree| tree.ty() == "bNodeTree")
            };
            let Some(tree) = tree else {
                return Ok(None);
            };
            let Some(adt) = tree.follow("adt").filter(|adt| adt.ty() == "AnimData") else {
                return Ok(None);
            };
            if adt.ptr("drivers.first") == 0 {
                return Ok(None);
            }
            let prefix = if ty == "bNode" {
                tree.list("nodes")
                    .find(|node| node.old() == h.old())
                    .map(|node| {
                        let name = if node.string("name").is_empty() {
                            node.string("label")
                        } else {
                            node.string("name")
                        };
                        format!("nodes[\"{}\"]", escape_rna_name(name))
                    })
            } else {
                let mut found = None;
                for node in tree.list("nodes") {
                    for list in ["inputs", "outputs"] {
                        if let Some(socket) = node.list(list).find(|socket| socket.old() == h.old())
                        {
                            let node_name = if node.string("name").is_empty() {
                                node.string("label")
                            } else {
                                node.string("name")
                            };
                            let identifier = socket.string("identifier");
                            let socket_name = if identifier.is_empty() {
                                socket.string("name")
                            } else {
                                identifier
                            };
                            found = Some(format!(
                                "nodes[\"{}\"].{list}[\"{}\"]",
                                escape_rna_name(node_name),
                                escape_rna_name(socket_name)
                            ));
                            break;
                        }
                    }
                    if found.is_some() {
                        break;
                    }
                }
                found
            };
            let Some(prefix) = prefix else {
                return Ok(None);
            };
            return Ok(Some((adt, join_rna_path(&prefix, path))));
        }
        if ty == "bNodeTree" {
            let Some(adt) = value.follow("adt").filter(|adt| adt.ty() == "AnimData") else {
                return Ok(None);
            };
            return Ok(Some((adt, path.to_owned())));
        }
        if ty == "bPoseChannel" {
            let owner_old = if self
                .document()
                .get(h.key.owner)
                .is_some_and(|owner| owner.ty() == "Object")
            {
                h.key.owner
            } else {
                self.document()
                    .ids("OB")
                    .find(|object| {
                        object
                            .follow("pose")
                            .is_some_and(|pose| pose.list("chanbase").any(|p| p.old() == h.old()))
                    })
                    .ok_or_else(|| ShimError::removed("missing owning ID"))?
                    .old()
            };
            let owner = self
                .document()
                .get(owner_old)
                .ok_or_else(|| ShimError::removed("missing owning ID"))?;
            let Some(adt) = owner.follow("adt").filter(|adt| adt.ty() == "AnimData") else {
                return Ok(None);
            };
            let prefix = format!("pose.bones[\"{}\"]", escape_rna_name(value.string("name")));
            return Ok(Some((adt, join_rna_path(&prefix, path))));
        }
        let owner_handle = self.handle(Key::id(h.key.owner))?;
        let owner = self.value(owner_handle)?;
        let prefix = if let Some(prefix) = super::nested::vse::animation_path(owner, value) {
            prefix
        } else if h.key.old == h.key.owner {
            String::new()
        } else if ty.ends_with("ModifierData") || matches!(ty, "bConstraint" | "RigidBodyOb" | "RigidBodyCon") {
            let Some(prefix) = super::animation::object_child_animation_path(owner, value) else {
                return Ok(None);
            };
            prefix
        } else {
            String::new()
        };
        let Some(adt) = owner.follow("adt").filter(|adt| adt.ty() == "AnimData") else {
            return Ok(None);
        };
        let full = if prefix.is_empty() {
            path.to_owned()
        } else {
            join_rna_path(&prefix, path)
        };
        Ok(Some((adt, full)))
    }

    fn child_sibling_names(&self, h: Handle, v: Record<'_>) -> Result<Option<Vec<String>>> {
        let ty = v.ty();
        let owner_handle = self.handle(Key::id(h.key.owner))?;
        match ty {
            "bNode" | "bNodeSocket" => {
                let owner = self.value(owner_handle)?;
                let tree = if owner.ty() == "bNodeTree" {
                    Some(owner)
                } else {
                    owner
                        .follow("nodetree")
                        .filter(|tree| tree.ty() == "bNodeTree")
                };
                let Some(tree) = tree else {
                    return Ok(None);
                };
                if ty == "bNode" {
                    let names = tree
                        .list("nodes")
                        .filter(|node| node.old() != h.old())
                        .map(|node| node.string("name").to_owned())
                        .collect();
                    return Ok(Some(names));
                }
                for node in tree.list("nodes") {
                    if !node
                        .list("inputs")
                        .chain(node.list("outputs"))
                        .any(|socket| socket.old() == h.old())
                    {
                        continue;
                    }
                    let names = node
                        .list("inputs")
                        .chain(node.list("outputs"))
                        .filter(|socket| socket.old() != h.old())
                        .map(|socket| socket.string("name").to_owned())
                        .collect();
                    return Ok(Some(names));
                }
                Ok(None)
            }
            "Bone" => {
                let mut names = Vec::new();
                for bone in self.collection_items(owner_handle, "bones")? {
                    if bone.key != h.key {
                        names.push(self.value(bone)?.string("name").to_owned());
                    }
                }
                Ok(Some(names))
            }
            _ if ty.ends_with("ModifierData") => {
                let owner = self.value(owner_handle)?;
                let names = owner
                    .list("modifiers")
                    .filter(|item| item.old() != h.old())
                    .map(|item| item.string("modifier.name").to_owned())
                    .collect();
                Ok(Some(names))
            }
            "bConstraint" => {
                let owner = self.value(owner_handle)?;
                let constraints: Vec<_> = owner.list("constraints").collect();
                if constraints.iter().any(|item| item.old() == h.old()) {
                    return Ok(Some(
                        constraints
                            .iter()
                            .filter(|item| item.old() != h.old())
                            .map(|item| item.string("name").to_owned())
                            .collect(),
                    ));
                }
                if owner.ty() == "Object"
                    && let Some(pose) = owner.follow("pose").filter(|pose| pose.ty() == "bPose")
                {
                    for channel in pose.list("chanbase") {
                        let constraints: Vec<_> = channel.list("constraints").collect();
                        if constraints.iter().any(|item| item.old() == h.old()) {
                            return Ok(Some(
                                constraints
                                    .iter()
                                    .filter(|item| item.old() != h.old())
                                    .map(|item| item.string("name").to_owned())
                                    .collect(),
                            ));
                        }
                    }
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    pub fn check_driven(&self, h: Handle, path: &str) -> Result<()> {
        self.check_driven_indexed(h, path, None)
    }

    /// Whether an active driver sets any element of `path`.
    pub fn is_driven(&self, h: Handle, path: &str) -> bool {
        self.check_driven_indexed(h, path, None).is_err_and(|error| error.kind == super::error::RNA_DRIVEN)
    }
    pub(super) fn check_driven_indexed(
        &self,
        h: Handle,
        path: &str,
        index: Option<i32>,
    ) -> Result<()> {
        self.value(h)?;
        let Some((adt, full_path)) = self.driven_adt_and_path(h, path)? else {
            return Ok(());
        };
        let channel = std::cell::LazyCell::new(|| self.channel(h, path).ok());
        for curve in adt.list("drivers") {
            if curve.int("flag") & ((1 << 4) | (1 << 10)) != 0 {
                continue;
            }
            if let Some(index) = index
                && curve.int("array_index") as i32 != index
            {
                continue;
            }
            let stored = curve_rna_path(curve);
            if stored != full_path
                && !channel.as_ref().is_some_and(|channel| self.names_channel(channel, &stored))
            {
                continue;
            }
            return Err(ShimError::driven(format!(
                "{path} is controlled by a driver"
            )));
        }
        Ok(())
    }
    /// The evaluated world matrix in Blender's column-major order.
    pub fn object_world_matrix(&self, object: Handle) -> Result<[f32; 16]> {
        if self.value(object)?.ty() != "Object" {
            return Err(ShimError::value("expected an Object"));
        }
        self.world_matrix_columns(object)
    }

    /// World-space object origin. The graph stores it even for singular axes.
    pub fn object_world_origin(&self, object: Handle) -> Result<[f32; 3]> {
        let matrix = self.graph_world_columns(object)?;
        Ok([matrix[12], matrix[13], matrix[14]])
    }

    pub fn transform_original_matrix(&self, object: Handle) -> Option<[f32; 16]> {
        self.doc.transform_original_matrices.as_ref()?.get(&object).copied()
    }

    /// Object transform conversion copies its temporary matrix to the original data-block.
    pub fn record_transform_original_matrices(&mut self, matrices: HashMap<Handle, [f32; 16]>) {
        if matrices.is_empty() { return; }
        match &mut self.doc.transform_original_matrices {
            Some(saved) => Arc::make_mut(saved).extend(matrices),
            slot => *slot = Some(Arc::new(matrices)),
        }
    }

    /// Write an object move as one journal entry rather than invalidating the scene per object.
    pub fn write_object_move_locations(&mut self, locations: &[(Handle, [f32; 3])]) -> Result<()> {
        match locations {
            [] => return Ok(()),
            &[(object, position)] => return self.set_vec(object, "location", &position),
            _ => (),
        }
        let prepare = super::modal_phase("object-location-writable");
        let mut animated = Vec::new();
        for &(object, _) in locations {
            self.writable(object)?;
            if self.value(object)?.ptr("adt") != 0 {
                self.check_driven_indexed(object, "location", None)?;
                animated.push(object);
            }
        }
        drop(prepare);
        let _phase = super::modal_phase("object-location-journal");
        self.edit(|edit| {
            for &(object, position) in locations {
                edit.floats(object.key, "loc", &position)?;
            }
            Ok(())
        })?;
        for object in animated { self.note_animated_write(object, "location", -1); }
        Ok(())
    }

    /// Convert a displacement in evaluated world space to an object's authored location axes.
    pub fn object_local_translation(&self, object: Handle, world: Mat4, delta: Vec3) -> Result<Vec3> {
        let record = self.value(object)?;
        if record.ptr("parent")==0 { return Ok(delta); }
        let parent = object_parent_matrix(self,record,world)? * parent_inverse(record);
        let basis = Mat3::from_mat4(parent);
        let det = basis.determinant();
        if !det.is_finite() || det.abs() <= 1e-30 {
            return Err(ShimError::value("object parent transform is not invertible"));
        }
        Ok(basis.inverse()*delta)
    }

    /// `matrix_world` of an object that depends on nothing while edits are
    /// still unevaluated, without evaluating them. `None` when the value needs
    /// evaluation or is already evaluated.
    pub fn standalone_world_matrix(&self, object: Handle) -> Result<Option<[f32; 16]>> {
        if !self.has_unevaluated_edits_only() {
            return Ok(None);
        }
        Ok(crate::blend_bridge::standalone_world_matrix(self.document(), object.old(), || {
            self.active_scene_shows(object.old())
        }))
    }

    /// Positive membership of `old` in the active scene through the collection indexes.
    fn active_scene_shows(&self, old: u64) -> bool {
        let Ok(scene) = self.active_scene() else { return false };
        let (Ok(master), Ok(source)) = (self.ptr(scene, "master_collection"), self.value(scene)) else { return false };
        crate::blend_bridge::scene_contains_object(source, |collection| {
            let key = master.filter(|master| master.old() == collection.old())
                .map_or_else(|| Key::id(collection.old()), |master| master.key);
            !self.doc.collection_data(key, collection).object_links(old).is_empty()
        })
    }

    /// Edited objects are in the view layer. A standalone edit or active
    /// sculpt object needs no geometry evaluation to obtain its transform.
    pub fn edit_object_world_matrix(&self, object: Handle) -> Result<[f32; 16]> {
        if self.has_unevaluated_edits_only() {
            let mode = self.value(object)?.int("mode");
            if mode & 3 != 0 && let Some(matrix) = crate::blend_bridge::standalone_world_matrix(
                self.document(), object.old(), || mode & 1 != 0 || self.active_object() == Some(object),
            ) {
                return Ok(matrix);
            }
        }
        self.object_world_matrix(object)
    }

    fn has_unevaluated_edits_only(&self) -> bool {
        self.doc.dirty
            && self.doc.lazy.flushed.get().is_none()
            && self.doc.stacks.is_empty()
            && self.doc.pending_frame.is_none()
            && self.doc.pending_bind.is_none()
            && self.doc.pending_studio_props.is_empty()
            && self.doc.pending_writes.is_empty()
    }

    pub(super) fn world_matrix_columns(&self, object: Handle) -> Result<[f32; 16]> {
        let columns = self.graph_world_columns(object)?;
        self.singular_world_columns(object, columns)
    }

    /// The render graph keeps a zero-scale object as a hidden placeholder with identity
    /// axes; RNA reports its real matrix.
    fn singular_world_columns(&self, object: Handle, mut columns: [f32; 16]) -> Result<[f32; 16]> {
        let identity_axes = [0, 1, 2, 4, 5, 6, 8, 9, 10]
            .into_iter()
            .all(|i| columns[i] == f32::from(u8::from(i % 5 == 0)));
        if !identity_axes {
            return Ok(columns);
        }
        let record = self.value(object)?;
        let mut axes = Mat3::from_mat4(Mat4::from_cols_array_2d(&ba_blend::scene::local_matrix(record)));
        if record.ptr("parent") != 0 && record.int("partype") & 15 == 0 && let Some(parent) = self.ptr(object, "parent")? {
            let parent_world = Mat4::from_cols_array(&self.world_matrix_columns(parent)?);
            axes = Mat3::from_mat4(parent_world) * Mat3::from_mat4(parent_inverse(record)) * axes;
        }
        if axes.determinant() == 0. {
            for (i, axis) in [axes.x_axis, axes.y_axis, axes.z_axis].into_iter().enumerate() {
                columns[i * 4..i * 4 + 3].copy_from_slice(&axis.to_array());
            }
        }
        Ok(columns)
    }

    fn graph_world_columns(&self, object: Handle) -> Result<[f32; 16]> {
        let edits = self.doc.local_edits.as_ref();
        if self.has_unevaluated_edits_only()
            && edits.is_none_or(|edits| edits.child_links.is_empty())
            && let Some(columns) = self.doc.eval_cache.pending_object_world(
                &self.doc.file,
                &self.doc.path,
                edits.map_or(self.doc.plan_rev, |edits| edits.base),
                edits.map(|edits| &edits.links),
                edits.is_some_and(|edits| !edits.keyframes.is_empty()),
                edits.is_some_and(|edits| edits.kind == super::LocalEditKind::Material),
                object.old(),
            )
        {
            return Ok(columns);
        }
        if self.doc.dirty && self.doc.lazy.flushed.get().is_none()
            && self.doc.stacks.is_empty()
        {
            if let Some(columns) = self.standalone_world_matrix(object)? {
                return Ok(columns);
            }
            let file = self.document();
            if self.has_unevaluated_edits_only()
                && let Some(columns) = self.doc.lazy.cold_validated.get()
                    .and_then(|proof| proof.animated.get(&object.old()))
                    .and_then(|sample| sample.world)
                && self.active_scene_shows(object.old())
            {
                return Ok(columns);
            }
            if self.doc.cold_edit_basis && self.value(object)?.ptr("parent") != 0
                && self.has_unevaluated_edits_only() && !self.doc.has_frame_bindings()
                && !super::rig_constraints::tracking_has_pending(file)
                && let Some(scene) = crate::blend_bridge::source_scene(file)
                && scene.ptr("rigidbody_world") == 0
                && let Some(world) = file.object_world(object.old()).map(|world| Mat4::from_cols_array_2d(&world))
                && world.is_finite() && { let determinant = world.determinant(); determinant.is_finite() && determinant != 0. }
                && self.active_scene_shows(object.old())
            {
                return Ok(world.to_cols_array().map(|value| if value == 0. { 0. } else { value }));
            }
            let frame = self.doc.transform_frame(object.old())?;
            let Some(mut matrix) = frame.world(object.old()) else {
                return Ok(Mat4::IDENTITY.to_cols_array());
            };
            if let Some(held) = self.world_matrix_with_held_animation(object) {
                return Ok(held.to_cols_array());
            }
            let raw = self.doc.sampled_blend()?.get(object.old());
            if let Some(raw) = raw.filter(|raw| matches!(raw.int("partype") & 15, 5 | 6))
                && let Some(world) = frame.world(raw.ptr("parent"))
                && let Ok(parent) = self.handle(Key::id(raw.ptr("parent")))
                && let Some(parented) = self.vertex_parent_transform(raw, parent, world)?
            {
                matrix = parented;
            }
            return Ok(matrix.to_cols_array().map(|x| if x == 0. { 0. } else { x }));
        }
        let doc = self.doc.evaluation()?;
        if let Some(a) = doc.graph.entity_transform(doc.evaluated().object_key(object.old())) {
            if let Some(matrix) = self.world_matrix_with_held_animation(object) {
                return Ok(matrix.to_cols_array());
            }
            return Ok([
                a[0], a[4], a[8], 0., a[1], a[5], a[9], 0., a[2], a[6], a[10], 0.,
                a[3], a[7], a[11], 1.,
            ]);
        }
        // Blender has no evaluated world matrix for an object outside the view layer.
        Ok(Mat4::IDENTITY.to_cols_array())
    }

    /// Direct SDNA floats with no computed accessor or property-specific setter.
    pub fn bind_plain_float(&self, h: Handle, path: &str) -> Result<Option<(f32, f64, f64)>> {
        let record = self.value(h)?;
        if !matches!((record.ty(), path), ("Object", "empty_display_size")) {
            return Ok(None);
        }
        let Some(Field::Number(name, min, max)) = mapping(record, path) else { return Ok(None) };
        Ok(record.field(name).filter(|field| field.ty() == "float")
            .map(|field| (field.float(""), min, max)))
    }

    pub fn validate_plain_float_write(&self, h: Handle, path: &str) -> Result<()> {
        self.writable(h)?;
        self.check_driven(h, path)
    }

    pub fn get_json(&self, h: Handle, path: &str) -> Result<Value> {
        use Field::*;
        let v = self.value(h)?;
        use super::render::storm::{ENGINE, Scalar, Setting};
        if v.ty() == "Scene" {
            if path == "render.engine" && v.string("r.engine") == ENGINE && !self.storm_enabled()? {
                return Ok(json!("BLENDER_EEVEE"));
            }
            if let Some((viewport, setting)) = path.strip_prefix("hydra_storm.")
                .and_then(|p| p.split_once('.'))
                .and_then(|(mode, name)| match mode {
                    "final" | "viewport" => Some((mode == "viewport", Setting::from_name(name)?)),
                    _ => None,
                })
                .filter(|_| self.storm_enabled().unwrap_or(false))
            {
                return Ok(match setting.read(v, viewport) {
                    Scalar::Int(x) => json!(x),
                    Scalar::Bool(x) => json!(x),
                    Scalar::Float(x) => json!(x),
                });
            }
        }
        if let Some(value) = super::screen_rna::get(self, h, v, path)? {
            return Ok(value);
        }
        if let Some(value) = super::tracking_rna::get(self, h, v, path)? { return Ok(value); }
        if v.ty() == "CacheFile" && path == "active_index" {
            return Ok(json!(v.int("active_layer") - 1));
        }
        if v.ty() == "Camera" && path == "custom_bytecode" {
            let bytes = v.data("custom_bytecode").unwrap_or_default();
            let bytes = bytes.split(|&b| b == 0).next().unwrap_or_default();
            return Ok(json!(String::from_utf8_lossy(bytes)));
        }
        if v.ty() == "bNodePanelState" && path == "is_collapsed" {
            return Ok(json!(v.int("flag") & 1 != 0));
        }
        if let Some(value) = authoring::get(self, h, v, path) {
            return Ok(value);
        }
        if v.ty() == "SoftBody" && let Some(bit) = super::nested::physics_modifiers::soft_flag(path) {
            let object = self.value(self.handle(Key::id(h.owner()))?)?;
            return Ok(json!(object.int("softflag") & bit != 0));
        }
        let kind = Kind::from_type(v.ty());
        if let Some(value) = super::assets::get(v, path) { return Ok(value); }
        if let Some(value) = super::legacy_curves::get(v, path) { return Ok(value); }
        match (kind, path) {
            (Kind::Socket, "default_value") => {
                return match geometry::get(self, h, path)? {
                    Some(value) => Ok(value),
                    None => socket_default(v),
                };
            }
            (Kind::Socket, "min_value" | "max_value") => {
                let field = if path == "min_value" { "min" } else { "max" };
                let data = v
                    .follow("default_value")
                    .ok_or_else(|| ShimError::missing("socket default value"))?;
                let bound = data
                    .field(field)
                    .ok_or_else(|| ShimError::missing(path))?;
                return Ok(match data.ty() {
                    "bNodeSocketValueFloat" => json!(bound.float("")),
                    "bNodeSocketValueInt" => json!(bound.int("")),
                    "bNodeSocketValueVector" => json!(bound.floats::<3>("")),
                    _ => return Err(ShimError::unsupported("unsupported socket bound")),
                });
            }
            (Kind::Socket, "is_linked") => return Ok(json!(v.int("flag") & 4 != 0)),
            (Kind::Socket, "hide_value") => return Ok(json!(v.int("flag") & (1 << 7) != 0)),
            (_, "name") if v.ty() == "LayerCollection" => {
                let name = v
                    .follow("collection")
                    .map(|c| c.id_name())
                    .unwrap_or("");
                return Ok(json!(name));
            }
            (_, "name") if v.field("id.name").is_some() => return Ok(json!(v.id_name())),
            (_, "name") if v.ty() == "LayerCollection" => {
                return Ok(json!(v.follow("collection").map_or("", |c| c.id_name())));
            }
            (_, "name") if super::vse::record_type(v) == "Strip" => return Ok(json!(super::vse::name(v))),
            (_, "name") if v.field(name_path(v)).is_some() => {
                return Ok(json!(v.string(name_path(v))));
            }
            (_, "users") => return Ok(json!(self.doc.id_users(h.old()))),
            (_, "use_fake_user") => return Ok(json!(v.int("id.flag") & 512 != 0)),
            (Kind::Object, "active_material_index") => return Ok(json!((v.int("actcol") - 1).max(0))),
            (Kind::Object, "parent_type") => {
                let parent_type = v.follow("parent").map_or(0, |parent| parent.int("type"));
                return Ok(json!(match (v.int("partype") & 15, parent_type) {
                    (0, _) => "OBJECT",
                    (4, 22) => "LATTICE",
                    (4, 25) => "ARMATURE",
                    (5, 1 | 2 | 3 | 22) => "VERTEX",
                    (6, 1 | 2 | 3 | 22) => "VERTEX_3",
                    (7, 25) => "BONE",
                    _ => "",
                }));
            }
            (Kind::Object, "type") => {
                return Ok(json!(
                    ba_blend::scene::ObjectType::from_raw(v.int("type") as i16).as_str()
                ));
            }
            (Kind::Object, "instance_type") => {
                let tf = v.int("transflag");
                let mode = if tf & (1 << 8) != 0 {
                    "COLLECTION"
                } else if tf & (1 << 4) != 0 {
                    "VERTS"
                } else if tf & (1 << 9) != 0 {
                    "FACES"
                } else {
                    "NONE"
                };
                return Ok(json!(mode));
            }
            (Kind::Object, "use_instance_faces_scale") => {
                return Ok(json!(v.int("transflag") & (1 << 10) != 0));
            }
            (Kind::Object, "instance_faces_scale") => {
                return Ok(json!(v.float("dupfacesca")));
            }
            (Kind::Object, "matrix_world") => {
                return Ok(json!(if let Some(matrix) = self.transform_original_matrix(h) {
                    matrix
                } else {
                    self.world_matrix_columns(h)?
                }));
            }
            (Kind::Object, "matrix_basis") => {
                let m = object_basis_matrix(v);
                return Ok(json!(m.to_cols_array()));
            }
            (Kind::Object, "matrix_local") => {
                let local = object_basis_matrix(v);
                let m = if v.ptr("parent") != 0 && v.field("parentinv").is_some() {
                    let values = v.floats::<16>("parentinv");
                    let pinv = if values == [0.0; 16] {
                        Mat4::IDENTITY
                    } else {
                        Mat4::from_cols_array(&values)
                    };
                    pinv * local
                } else {
                    local
                };
                return Ok(json!(m.to_cols_array()));
            }
            (Kind::Object, "rotation_axis_angle") => {
                let axis = if v.field("rotAxis").is_some() {
                    v.floats::<3>("rotAxis")
                } else {
                    [0.0, 1.0, 0.0]
                };
                let angle = if v.field("rotAngle").is_some() {
                    v.float("rotAngle")
                } else {
                    0.0
                };
                return Ok(json!([angle, axis[0], axis[1], axis[2]]));
            }
            (Kind::Image, "filepath") => return Ok(json!(self.image_filepath(h)?)),
            (Kind::Text, "filepath") => return Ok(json!(self.text_filepath(h)?)),
            (Kind::Font, "filepath") => return Ok(json!(self.font_filepath(h)?)),
            (Kind::Volume, "filepath") => return Ok(json!(self.volume_filepath(h)?)),
            (Kind::Material | Kind::World, "use_nodes") => {
                let use_nodes = v.field("use_nodes").is_none() || v.int("use_nodes") != 0;
                return Ok(json!(use_nodes && v.ptr("nodetree") != 0));
            }
            (Kind::LineStyle, "use_nodes") => return Ok(json!(v.int("use_nodes") != 0)),
            (Kind::Light, "use_nodes") => return Ok(json!(true)),
            (Kind::ShaderNodeTree, "bl_idname") => return Ok(json!(v.string("idname"))),
            (Kind::ShaderNodeTree, "type") => return Ok(json!(match v.int("type") {
                0 => "SHADER",
                1 => "COMPOSITING",
                2 => "TEXTURE",
                3 => "GEOMETRY",
                -1 => "CUSTOM",
                _ => "UNDEFINED",
            })),
            (Kind::ShapeKey, "use_relative") => {
                return Ok(json!(v.int("type") != 0));
            }
            (Kind::Object, "active_shape_key_index") => {
                return Ok(json!((v.int("shapenr") - 1).max(0)));
            }
            (Kind::Image, "is_dirty") => {
                return Ok(json!(self.image_is_dirty(h)));
            }
            (Kind::Image, "is_float") => {
                return Ok(json!(self.image_is_float(h)));
            }
            (Kind::Scene, "render.bake.normal_r" | "render.bake.normal_g" | "render.bake.normal_b") => {
                let idx = match path {
                    "render.bake.normal_r" => 0,
                    "render.bake.normal_g" => 1,
                    _ => 2,
                };
                let raw = v
                    .field("r.bake.normal_swizzle")
                    .and_then(|f| f.bytes().get(idx).copied())
                    .unwrap_or(idx as u8);
                let name = match raw {
                    0 => "POS_X",
                    1 => "POS_Y",
                    2 => "POS_Z",
                    3 => "NEG_X",
                    4 => "NEG_Y",
                    5 => "NEG_Z",
                    _ => match idx {
                        0 => "POS_X",
                        1 => "POS_Y",
                        _ => "POS_Z",
                    },
                };
                return Ok(json!(name));
            }
            (Kind::Mesh, "attributes_active_index") => return Ok(json!(v.int(path))),
            (Kind::PointCloud | Kind::Curves, "attributes.active_index") => return Ok(json!(v.int("attributes_active_index"))),
            (Kind::Scene, "render.bake.uv_layer") => {
                let name = system_group(v, "bake")
                    .and_then(|group| group_member(group, "uv_layer"))
                    .and_then(member_json)
                    .or_else(|| {
                        self.idprop_get(h, "bake")
                            .ok()
                            .and_then(|group| group.get("uv_layer").cloned())
                    })
                    .and_then(|val| val.as_str().map(str::to_owned))
                    .unwrap_or_default();
                return Ok(json!(name));
            }
            (
                Kind::Mesh,
                "active_uv_map_attribute"
                | "default_uv_map_attribute"
                | "active_color_attribute"
                | "default_color_attribute",
            ) => {
                let stored = if v.field(path).is_some() {
                    let p = v.ptr(path);
                    if p != 0 {
                        v.data(path)
                            .map(|b| {
                                let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                                String::from_utf8_lossy(&b[..end]).into_owned()
                            })
                            .unwrap_or_default()
                    } else {
                        v.string(path).to_owned()
                    }
                } else {
                    String::new()
                };
                return Ok(json!(stored));
            }
            (
                Kind::SoftBody,
                "use_goal" | "use_edges" | "use_stiff_quads" | "use_self_collision"
                | "use_face_collision" | "use_edge_collision" | "vertex_group_goal",
            ) => {
                let owner_v = self
                    .document()
                    .get(h.owner())
                    .ok_or_else(|| ShimError::removed("missing SoftBody owner"))?;
                let sf = owner_v.int("softflag");
                return Ok(match path {
                    "use_goal" => json!(sf & (1 << 1) != 0),
                    "use_edges" => json!(sf & (1 << 2) != 0),
                    "use_stiff_quads" => json!(sf & (1 << 3) != 0),
                    "use_self_collision" => json!(sf & (1 << 9) != 0),
                    "use_face_collision" => json!(sf & (1 << 10) != 0),
                    "use_edge_collision" => json!(sf & (1 << 11) != 0),
                    "vertex_group_goal" => {
                        let named = v.string("namedVG_Softgoal");
                        if !named.is_empty() {
                            json!(named)
                        } else {
                            let idx = v.int("vertgroup");
                            let owner_h = self.handle(Key::id(h.owner()))?;
                            let names = self.mesh_vertex_group_names(owner_h).unwrap_or_default();
                            json!(
                                (idx > 0)
                                    .then(|| names.get((idx - 1) as usize).cloned())
                                    .flatten()
                                    .unwrap_or_default()
                            )
                        }
                    }
                    _ => unreachable!(),
                });
            }
            _ => {}
        }
        if let Some(value) = vse::get(self, h, v, path)? {
            return Ok(value);
        }
        if let Some(value) = apimesh::get(self, h, v, path)? {
            return Ok(value);
        }
        let extra = match v.ty() {
            ty if ty.starts_with("LineStyle") && path == "type" =>
                super::nested::freestyle::modifier_type(v.int("modifier.type")).map(|name| json!(name)),
            "ViewLayer" if path == "freestyle_settings.linesets.active_index" =>
                Some(json!(self.freestyle_active_index(h)?)),
            "bNode" => {
                let idname = v.string("idname");
                if let Some(value) = cryptomatte::get(v, path) {
                    Some(value)
                } else if idname.starts_with("CompositorNode")
                    || matches!(idname, "ShaderNodeOutputAOV" | "OutputAOV")
                {
                    render::get(self, h, path)?
                } else {
                    geometry::get(self, h, path)?
                }
            }
            "bNodeTree" | "NodesModifierData" | "bNodeSocket" | "bNodeTreeInterfaceSocket" | "bNodeTreeInterfacePanel" => {
                geometry::get(self, h, path)?
            }
            ty if ty.ends_with("ModifierData") => modifiers::get(self, h, path)?,
            "FluidDomainSettings" => {
                if super::eval::fluid_cache::is_grid(path) {
                    return self.fluid_rna_grid(h,path).map(|grid|json!(grid));
                }
                super::eval::fluid_cache::get_setting(v, path)
            }
            "Scene" if path.starts_with("cursor") => mesh_edit::get(self, h, path)?,
            "Scene" | "ViewLayer" | "LayerCollection" | "Base" | "ViewLayerAOV"
            | "ViewLayerLightgroup" => render::get(self, h, path)?,
            "Object" | "World" if path == "lightgroup" => render::get(self, h, path)?,
            "ToolSettings" if path.starts_with("particle_edit.") => particles::edit_setting_get(self,h,path)?,
            "Object" | "Mesh" | "ToolSettings" | "CustomDataLayer" => mesh_edit::get(self, h, path)?,
            "bConstraint" | "bConstraintTarget" | "FCurve" | "FModifier" | "NlaTrack" | "NlaStrip" | "AnimData"
            | "bAction" | "Bone" | "BoneCollection" | "bPoseChannel" => animation::get(self, h, path)?,
            ty if ty.starts_with("Action") => animation::get(self, h, path)?,
            "ParticleSettings" | "ParticleSystem" | "EffectorWeights" => particles::get(self, h, path)?,
            ty if ty.starts_with("BoidRule") => particles::get(self, h, path)?,
            _ => None,
        };
        if let Some(value) = extra {
            return Ok(value);
        }
        if kind == Kind::Node {
            if let Some(value) = super::generated_rna::get(v, h.owner(), path) {
                return value;
            }
            if let Some(value) = Self::get_node_extra(v, path)? {
                return Ok(value);
            }
        }
        if let Some(value) = library::get(self, h, path)? {
            return Ok(value);
        }
        if kind == Kind::Scene
            && let Some(key) = path.strip_prefix("cycles.")
        {
            return self.get_scene_cycles(h, key);
        }
        if kind == Kind::Scene
            && let Some(key) = path.strip_prefix("cycles_curves.")
        {
            return self.get_scene_cycles_curves(h, key);
        }
        if kind == Kind::Material
            && let Some(key) = path.strip_prefix("cycles.")
        {
            return self.get_material_cycles(h, key);
        }
        if path.starts_with("[\"") && path.ends_with("\"]") {
            return self.idprop_get(h, &serde_json::from_str::<[String; 1]>(path)?[0]);
        }
        match (v.ty(), path) {
            ("DynamicPaintCanvasSettings", "canvas_surfaces.active_index") => return Ok(json!(v.int("active_sur"))),
            ("DynamicPaintSurface", "surface_type") => {
                return Ok(json!(["PAINT", "DISPLACE", "WEIGHT", "WAVE"]
                    .get(v.int("type") as usize).unwrap_or(&"PAINT")));
            }
            ("DynamicPaintSurface", "is_cache_user") => return Ok(json!(v.int("format") != 2)),
            _ => {}
        }
        let Some(field) = mapping(v, path) else {
            return super::generated_rna::get(v, h.owner(), path)
                .or_else(|| {
                    let (paint, _) = super::nested::apidata::paint_record(v, path)?;
                    let name = path.strip_prefix("image_paint.").unwrap_or(path);
                    if let Some(bit) = super::nested::apidata::paint_curve_visibility(name)
                        && paint.field("curve_visibility_flags").is_some()
                    {
                        return Some(Ok(json!(paint.int("curve_visibility_flags") & bit != 0)));
                    }
                    match name {
                        "unified_paint_settings.size" => Some(Ok(json!(paint.int(name)))),
                        "unified_paint_settings.unprojected_size" => {
                            let field = super::nested::apidata::paint_radius_path(paint);
                            Some(Ok(json!(paint.float(field))))
                        }
                        _ => super::generated_rna::get(paint, h.owner(), name),
                    }
                })
                .unwrap_or_else(|| Err(ShimError::missing(format!("{}.{}", v.ty(), path))));
        };
        Ok(match field {
            Number(k, ..) => json!(v.float(k)),
            Int(k, ..) => json!(v.int(k)),
            IntVector(keys) => json!(keys.iter().map(|k| v.int(k)).collect::<Vec<_>>()),
            FloatVector(keys) => json!(keys.iter().map(|k| v.float(k)).collect::<Vec<_>>()),
            Bit(k, mask) => json!(v.int(k) & mask != 0),
            InvBit(k, mask) => json!(v.int(k) & mask == 0),
            BoolBits(k, masks) => {
                let raw = v.int(k);
                json!(masks.iter().map(|&m| raw & m != 0).collect::<Vec<_>>())
            }
            FlagSet(k, items) => {
                let raw = v.int(k);
                json!(
                    items
                        .iter()
                        .filter(|(_, bit)| raw & *bit != 0)
                        .map(|(label, _)| *label)
                        .collect::<Vec<_>>()
                )
            }
            Text(k) => json!(v.string(k)),
            Vector(k, n) => json!(
                (0..n)
                    .map(|i| v
                        .field(k)
                        .and_then(|f| f.at(i))
                        .map(|f| f.float(""))
                        .ok_or_else(|| ShimError::missing(k)))
                    .collect::<Result<Vec<_>>>()?
            ),
            NodeLocation => {
                let mut at = node_location(v)?;
                if path == "location" && let Some(parent) = v.follow("parent")
                    && parent.field("location").is_some()
                {
                    let offset = parent.floats::<2>("location");
                    at[0] -= offset[0];
                    at[1] -= offset[1];
                }
                json!(at)
            }
            Color(keys) => json!(keys.iter().map(|k| v.float(k)).collect::<Vec<_>>()),
            ByteRgb(k) => {
                let field = v.field(k).ok_or_else(|| ShimError::missing(k))?;
                json!([0, 1, 2].map(|i| field.at(i).map_or(0, |v| v.int("") as u8) as f32 / 255.0))
            }
            Enum(k, items) => json!(
                items
                    .iter()
                    .find(|(_, id)| *id == v.int(k))
                    .ok_or_else(|| ShimError::value("invalid enum"))?
                    .0
            ),
            MaskedEnum(k, mask, items) => json!(
                items
                    .iter()
                    .find(|(_, id)| *id == (v.int(k) & mask))
                    .ok_or_else(|| ShimError::value("invalid enum"))?
                    .0
            ),
        })
    }
    /// Apply mesh transforms as a selection: when every selected object uses
    /// the active mesh, Blender transforms that mesh once in the active basis.
    pub fn apply_mesh_object_transforms(
        &mut self, objects: &[Handle], active: Option<Handle>, components: [bool; 3],
        flip_normals: bool, isolate_users: bool,
    ) -> Result<bool> {
        use std::collections::HashMap;
        let mut meshes = Vec::with_capacity(objects.len());
        for &object in objects {
            match self.value(object)?.int("type") {
                0 => continue,
                1 => (),
                _ => return Err(ShimError::unsupported("transform_apply is implemented for mesh objects")),
            }
            self.writable(object)?;
            let mesh = self.ptr(object, "data")?.ok_or_else(|| ShimError::missing("mesh object data"))?;
            self.writable(mesh)?;
            meshes.push((object, mesh));
        }
        let Some(&(_, first)) = meshes.first() else { return Ok(false); };
        let indexed_parents = std::cell::LazyCell::new(|| {
            self.doc.eval_cache.visit_parent_children(self.doc.plan_rev, std::iter::empty(), |_, _| {})
        });
        let targets = meshes.iter().filter_map(|&(_, mesh)| {
            (!self.doc.users_cache.has_cached(mesh.old())).then_some(mesh.old())
        }).chain(meshes.iter().filter_map(|&(object, _)| {
            (!*indexed_parents).then_some(object.old())
        }));
        self.document().prepare_id_referrers(targets);

        let mut real_users = HashMap::new();
        for &(_, mesh) in &meshes {
            if let std::collections::hash_map::Entry::Vacant(entry) = real_users.entry(mesh) {
                let data = self.value(mesh)?;
                entry.insert(self.doc.id_users(mesh.old()) - i64::from(data.int("id.flag") & (1 << 9) != 0));
            }
        }
        let shared = active.filter(|&active| {
            real_users[&first] > 1
                && meshes.len() == objects.len()
                && objects.contains(&active)
                && meshes.iter().all(|&(_, mesh)| mesh == first)
        });
        if shared.is_none() && real_users.values().any(|&users| users > 1)
            || shared.is_some() && real_users[&first] > meshes.len() as i64 && !isolate_users
        {
            return Err(ShimError::value("cannot apply transforms to shared mesh data without isolating the selected users"));
        }

        let children = self.object_basis_children(meshes.iter().map(|(object, _)| object.old()), 7)?;
        let children = |object: Handle| children.get(&object.old()).map_or(&[][..], Vec::as_slice);

        self.transaction(|e| {
            if let Some(active) = shared {
                let layer = e.view_layer()?;
                let view = super::view_data(Some(&e.doc.cache), layer.key, e.value(layer)?);
                let world = |engine: &NativeEngine, object: Handle| -> Result<Mat4> {
                    let standalone = crate::blend_bridge::standalone_world_matrix(
                        engine.document(), object.old(), || view.contains_object(object.old()),
                    );
                    let columns = match standalone {
                        Some(columns) => columns,
                        None => engine.world_matrix_columns(object)?,
                    };
                    Ok(Mat4::from_cols_array(&columns))
                };
                let effective_parent = |engine: &NativeEngine, object: Handle, world: Mat4| -> Result<Mat4> {
                    let raw = engine.value(object)?;
                    if raw.ptr("parent") == 0 { return Ok(Mat4::IDENTITY); }
                    Ok(object_parent_matrix(engine, raw, world)? * parent_inverse(raw))
                };
                let active_world = world(e, active)?;
                let relative = active_world.inverse() * effective_parent(e, active, active_world)?;
                if !relative.is_finite() {
                    return Err(ShimError::value("cannot apply a non-invertible active transform"));
                }

                let mut rest = Vec::with_capacity(meshes.len() - 1);
                for &(object, _) in &meshes {
                    if object == active { continue; }
                    let old_world = world(e, object)?;
                    rest.push((object, old_world * relative));
                }
                let mesh = if real_users[&first] > meshes.len() as i64 {
                    let copy = e.copy_id(first)?;
                    e.link_object_data_to(active, meshes.iter().map(|&(object, _)| object), copy)?;
                    copy
                } else {
                    first
                };
                e.apply_mesh_basis(active, mesh, components, flip_normals, false, children(active))?;

                let [location, rotation, scale] = components;
                for (object, target) in rest {
                    let raw = e.value(object)?;
                    let before = Mat4::from_cols_array_2d(&ba_blend::scene::local_matrix(raw));
                    let mode = raw.int("rotmode") as i32;
                    let scale_field = if raw.field("scale").is_some() { "scale" } else { "size" };
                    let parent = if raw.ptr("parent") == 0 { Mat4::IDENTITY } else {
                        let world = Mat4::from_cols_array(&e.world_matrix_columns(object)?);
                        effective_parent(e, object, world)?
                    };
                    let local = parent.inverse() * target;
                    let (loc, size, angles, quat, (axis, angle)) = decompose_object_matrix(raw, &local, mode)?;
                    e.edit(|edit| {
                        if location { edit.floats(object.key, "loc", &loc)?; }
                        if scale { edit.floats(object.key, scale_field, &size)?; }
                        if rotation {
                            match mode {
                                0 => edit.floats(object.key, "quat", &[quat.w, quat.x, quat.y, quat.z])?,
                                -1 => {
                                    edit.floats(object.key, "rotAxis", &axis)?;
                                    edit.floats(object.key, "rotAngle", &[angle])?;
                                }
                                _ => edit.floats(object.key, "rot", &angles)?,
                            }
                        }
                        Ok(())
                    })?;
                    let after = Mat4::from_cols_array_2d(&ba_blend::scene::local_matrix(e.value(object)?));
                    e.preserve_mesh_basis_children(children(object), after.inverse() * before)?;
                }
            } else {
                for (object, mesh) in meshes {
                    e.apply_mesh_basis(object, mesh, components, flip_normals, true, children(object))?;
                }
            }
            Ok(true)
        })
    }

    /// Move selected origins while leaving ordinary object children in place.
    pub fn relocate_object_origins(&mut self, origins: &[(Handle, Vec3, Vec3)]) -> Result<()> {
        if origins.is_empty() { return Ok(()); }
        let mut shifts = std::collections::HashMap::with_capacity(origins.len());
        for &(object, location, offset) in origins {
            self.writable(object)?;
            self.check_driven(object, "location")?;
            if !location.is_finite() {
                return Err(ShimError::value("non-finite vector"));
            }
            let raw = self.value(object)?;
            let basis = Mat3::from_mat4(Mat4::from_cols_array_2d(&ba_blend::scene::local_matrix(raw)));
            let local = basis.inverse() * offset;
            if local.is_finite() {
                shifts.insert(object.old(), Mat4::from_translation(-local));
            }
        }
        let by_parent = self.object_basis_children(shifts.keys().copied(), 15)?;
        let mut children = Vec::new();
        for (parent, objects) in by_parent {
            for child in objects {
                self.writable(child)?;
                children.push((child, shifts[&parent]));
            }
        }
        self.edit(|edit| {
            for &(object, location, _) in origins {
                edit.floats(object.key, "loc", &location.to_array())?;
            }
            for (child, shift) in children {
                let inverse = parent_inverse(edit.value(child.key)?);
                edit.floats(child.key, "parentinv", &(shift * inverse).to_cols_array())?;
            }
            Ok(())
        })
    }

    fn object_basis_children(
        &self, parents: impl Iterator<Item = u64> + Clone, partype_mask: i64,
    ) -> Result<HashMap<u64, Vec<Handle>>> {
        let blend = self.document();
        let mut rows = HashMap::<_, Vec<_>>::new();
        let mut add = |parent, child| {
            if let Some(raw) = blend.get(child)
                && raw.ptr("parent") == parent && raw.int("partype") & partype_mask == 0
                && let Some(order) = blend.id_order_key(child)
            {
                rows.entry(parent).or_default().push((order, child));
            }
        };
        if !self.doc.eval_cache.visit_parent_children(self.doc.plan_rev, parents.clone(), &mut add) {
            for (parent, refs) in blend.id_referrers_to(&parents.collect()) {
                for reference in refs.into_iter().filter(|r| r.meta.code == *b"OB\0\0") {
                    add(parent, reference.owner);
                }
            }
        }
        rows.into_iter().map(|(parent, mut rows)| {
            rows.sort_unstable();
            rows.dedup();
            let children = rows.into_iter().map(|(_, old)| self.handle(Key::id(old))).collect::<Result<_>>()?;
            Ok((parent, children))
        }).collect()
    }

    fn preserve_mesh_basis_children(&mut self, children: &[Handle], transform: Mat4) -> Result<()> {
        if children.is_empty() || transform == Mat4::IDENTITY { return Ok(()); }
        for &child in children { self.writable(child)?; }
        self.edit(|edit| {
            for &child in children {
                let inverse = parent_inverse(edit.value(child.key)?);
                edit.floats(child.key, "parentinv", &(transform * inverse).to_cols_array())?;
            }
            Ok(())
        })
    }

    /// Move the chosen components from the object's basis into its geometry.
    fn apply_mesh_basis(
        &mut self, object: Handle, mesh: Handle, [location, rotation, scale]: [bool; 3],
        flip_normals: bool, unique: bool, children: &[Handle],
    ) -> Result<()> {
        let original = self.value(object)?;
        let before = Mat4::from_cols_array_2d(&ba_blend::scene::local_matrix(original));
        let keys = self.ptr(mesh, "shape_keys")?;
        let mesh_scale = if original.field("scale").is_some() { "scale" } else { "size" };
        let rewrite = (unique && keys.is_none()).then(|| self.begin_mesh_rewrite());
        let mut mirrored = false;
        let mut transformed_positions = false;
        self.transaction(|e| {
            e.edit(|edit| {
                let key = object.key;
                if location {
                    for f in ["loc", "dloc"] { edit.floats(key, f, &[0.; 3])?; }
                }
                if scale {
                    for f in [mesh_scale, "dscale"] { edit.floats(key, f, &[1.; 3])?; }
                }
                if rotation {
                    for f in ["rot", "drot"] { edit.floats(key, f, &[0.; 3])?; }
                    for f in ["quat", "dquat"] { edit.floats(key, f, &[1., 0., 0., 0.])?; }
                    for f in ["rotAxis", "drotAxis"] {
                        if edit.value(key)?.field(f).is_some() { edit.floats(key, f, &[0., 1., 0.])?; }
                    }
                    for f in ["rotAngle", "drotAngle"] {
                        if edit.value(key)?.field(f).is_some() { edit.floats(key, f, &[0.])?; }
                    }
                }
                Ok(())
            })?;
            let after = Mat4::from_cols_array_2d(&ba_blend::scene::local_matrix(e.value(object)?));
            let transform = after.inverse() * before;
            if !transform.is_finite() { return Err(ShimError::value("cannot apply a non-invertible remaining transform")); }
            if transform == Mat4::IDENTITY { return Ok(()); }
            let mut xyz = e.foreach_get_floats(mesh, "vertices", "co", 3)?;
            for p in xyz.as_chunks_mut::<3>().0 { *p = transform.transform_point3(Vec3::from_array(*p)).to_array(); }
            if !xyz.is_empty() {
                e.foreach_set_floats(mesh, "vertices", "co", &xyz)?;
                transformed_positions = true;
            }
            if let Some(keys) = keys {
                for block in e.collection_items(keys, "key_blocks")? {
                    let mut points = e.key_block_points(block)?;
                    for p in &mut points { *p = transform.transform_point3(Vec3::from_array(*p)).to_array(); }
                    e.key_block_set_points_flat(block, points.as_flattened())?;
                }
            }
            mirrored = transform.determinant() < 0.;
            if flip_normals && mirrored {
                let faces = e.value(mesh)?.int("faces_num").max(0);
                if faces > 0 {
                    e.bmesh_apply(mesh, &[json!({"op":"flip_normals","selection":{"faces":(0..faces).collect::<Vec<_>>()}})])?;
                }
            }
            e.preserve_mesh_basis_children(children, transform)
        })?;
        if let Some(mut rewrite) = rewrite.filter(|_| transformed_positions && !(flip_normals && mirrored)) {
            let count = self.mesh_collection_len(mesh, "vertices")?;
            if super::bulk::validated_position_rows(self.value(mesh)?, 0..count) {
                self.note_rewritten_flags(&mut rewrite, mesh);
                self.finish_mesh_rewrite(rewrite);
            }
        }
        Ok(())
    }

    pub fn set_json(&mut self, h: Handle, path: &str, value: Value) -> Result<()> {
        self.set_json_indexed(h, path, value, None)
    }

    /// Set the complete value of an array while checking and recording one changed channel.
    pub fn set_json_element(&mut self, h: Handle, path: &str, value: Value, index: i32) -> Result<()> {
        self.writable(h)?;
        self.check_driven(h, &format!("{path}[{index}]"))?;
        self.set_json_indexed(h, path, value, Some(index))
    }

    pub(super) fn set_json_indexed(
        &mut self,
        h: Handle,
        path: &str,
        value: Value,
        index: Option<i32>,
    ) -> Result<()> {
        let ty = self.value(h)?.ty();
        if path != "name" || !(ty == "bConstraint" || ty.ends_with("ModifierData") && ty != "StripModifierData") {
            return self.set_json_value(h, path, value, index);
        }
        // Animation reaches these records by name, so it follows them to the new one.
        let place = |engine: &Self| {
            let (id, path) = engine.channel_path(h, path).ok()?;
            Some((id, path.strip_suffix(".name")?.to_owned()))
        };
        let before = place(self);
        self.set_json_value(h, path, value, index)?;
        if let (Some((id, before)), Some((_, after))) = (before, place(self))
            && before != after
        {
            self.edit(|e| super::animation::vse_rename_curves(e, id.value(e.file)?, &before, &after))?;
        }
        Ok(())
    }

    fn set_json_value(
        &mut self,
        h: Handle,
        path: &str,
        value: Value,
        index: Option<i32>,
    ) -> Result<()> {
        use Field::*;
        self.writable(h)?;
        self.check_driven_indexed(h, path, index)?;
        self.doc.stretch_unmeasured |= path == "rest_length";
        use super::render::storm::{ENGINE, Scalar, Setting};
        if path == "render.engine" && value.as_str() == Some(ENGINE) && !self.storm_enabled()? {
            return Err(ShimError::value(path));
        }
        if index.is_none()
            && let Some((mode, name)) = path.strip_prefix("hydra_storm.").and_then(|p| p.split_once('.'))
            && let Some(setting) = Setting::from_name(name)
            && matches!(mode, "final" | "viewport")
            && self.kind(h)? == Kind::Scene && self.storm_enabled()?
        {
            let scalar = match setting.default() {
                Scalar::Int(_) => value.as_i64().map(|x| Scalar::Int(x.clamp(0, 16) as i32)),
                Scalar::Bool(_) => value.as_bool().map(Scalar::Bool),
                Scalar::Float(_) => value.as_f64().map(|x| Scalar::Float(x.clamp(-f64::from(f32::MAX), f64::from(f32::MAX)) as f32)),
            }.ok_or_else(|| ShimError::value(path))?;
            self.set_storm_setting(h, mode == "viewport", setting, scalar)?;
            self.note_animated_write(h, path, -1);
            return Ok(());
        }
        if super::tracking_rna::set(self, h, path, &value)? { return Ok(()); }
        if self.value(h)?.ty() == "CacheFile" && path == "active_index" {
            let max = self.value(h)?.list("layers").count().saturating_sub(1) as i64;
            let index = value.as_i64().ok_or_else(|| ShimError::value("active_index expects an integer"))?.clamp(0, max);
            return self.edit(|edit| edit.int(h.key, "active_layer", index + 1));
        }
        if let Some(row) = h.row {
            return authoring::set_packed(self, h, row, path, &value, index);
        }
        if index.is_none() && (super::screen_rna::set(self, h, path, &value)?
            || authoring::set(self, h, path, &value)?)
        {
            self.note_animated_write(h, path, -1);
            return Ok(());
        }
        if apimesh::set(self, h, path, &value)? {
            self.note_animated_write(h, path, index.unwrap_or(-1));
            return Ok(());
        }
        let v = self.value(h)?;
        if v.ty() == "BoneCollection" && path == "is_visible" && index.is_none() {
            let visible = value
                .as_bool()
                .ok_or_else(|| ShimError::value("expected a boolean"))?;
            let key = h.key;
            return self.edit(move |e| {
                let flags = e.value(key)?.int("flags");
                e.int(key, "flags", if visible { flags | 1 } else { flags & !1 })?;
                e.note_metadata_only();
                Ok(())
            });
        }
        if v.ty() == "Brush" && matches!(path, "size" | "unprojected_size") {
            let old_size = v.int("size") as i32;
            let old_unprojected = v.float("unprojected_size");
            let (size, unprojected) = if path == "size" {
                let size = value.as_i64().ok_or_else(|| ShimError::value("Brush.size expects an integer"))?
                    .clamp(1, 10000) as i32;
                let mut scale = size as f32;
                if old_size != 0 { scale /= old_size as f32; }
                (size, old_unprojected * scale)
            } else {
                let unprojected = (number(&value)? as f32).clamp(0.001, f32::MAX);
                // Blender scales its pixel diameter by one unless the
                // previous world diameter was zero.
                let size = if old_unprojected == 0.0 { (old_size as f32 * unprojected) as i32 } else { old_size };
                (size, unprojected)
            };
            return self.edit(|e| {
                e.int(h.key, "size", i64::from(size))?;
                e.floats(h.key, "unprojected_size", &[unprojected])
            });
        }
        if v.ty() == "SoftBody" && let Some(bit) = super::nested::physics_modifiers::soft_flag(path) {
            let enable = value.as_bool().ok_or_else(|| ShimError::value("expected a boolean"))?;
            let object = Key::id(h.owner());
            let old = self.value(self.handle(object)?)?.int("softflag");
            return self.edit(|e| e.int(object, "softflag", if enable { old | bit } else { old & !bit }));
        }
        let kind = Kind::from_type(v.ty());
        if kind == Kind::Object && v.int("type") == 25 && path == "mode"
            && let Some(next) = value.as_i64()
            && let before = v.int("mode")
            && next != before && (next == 1 || before == 1)
        {
            self.sync_edit_pose_selection(h, next == 1)?;
            return if next == 1 {
                self.armature_enter_edit_mode(h)
            } else {
                self.edit(|e| e.int(h.key, "mode", next))
            };
        }
        if kind == Kind::Object && path == "active_material_index" {
            let requested = value.as_i64().ok_or_else(|| ShimError::value("active_material_index expects an integer"))?;
            let max = (v.int("totcol") - 1).max(0);
            self.edit(|e| e.int(h.key, "actcol", requested.clamp(0, max) + 1))?;
            self.note_animated_write(h, path, -1);
            return Ok(());
        }
        let handled = match v.ty() {
            "bNode" => {
                let idname = v.string("idname");
                if matches!(idname, "CompositorNodeCryptomatte" | "CompositorNodeCryptomatteV2")
                    && matches!(path, "matte_id" | "add" | "remove" | "entries")
                {
                    cryptomatte::set(self, h, path, &value)?
                } else if idname.starts_with("CompositorNode")
                    || matches!(idname, "ShaderNodeOutputAOV" | "OutputAOV")
                {
                    render::set(self, h, path, &value)?
                } else {
                    geometry::set(self, h, path, &value)?
                }
            }
            "bNodeTree" | "NodesModifierData" | "bNodeSocket" | "bNodeTreeInterfaceSocket"
            | "bNodeTreeInterfacePanel" => geometry::set(self, h, path, &value)?,
            ty if ty.ends_with("ModifierData") => modifiers::set(self, h, path, &value)?,
            "FluidDomainSettings" | "FluidFlowSettings" if matches!((v.ty(), path),
                ("FluidDomainSettings", "domain_type") | ("FluidFlowSettings", "flow_type")) => {
                let arg = value.as_str().ok_or_else(|| ShimError::value("expected a fluid type identifier"))?;
                self.set_fluid_settings_type(h, path, arg)?;
                true
            }
            "FluidDomainSettings" => super::eval::fluid_cache::set_setting(self, h, path, &value)?,
            "DynamicPaintSurface" => self.set_dynamic_paint_surface(h, path, &value)?,
            "DynamicPaintCanvasSettings" => self.set_dynamic_paint_canvas(h, path, &value)?,
            "Sequence" | "Strip" | "StripElem" | "TextVars" | "MaskSpline" | "MaskLayer"
            | "SeqTimelineChannel" => vse::set(self, h, path, &value)?,
            "PointCache" if matches!(path, "is_baked" | "is_outdated") => return Err(ShimError::read_only(path)),
            "PointCache" if path == "name" => rigid::cache_name_set(self, h, &value)?,
            "Scene" if path.starts_with("cursor") => mesh_edit::set(self, h, path, &value)?,
            "Scene" if path == "render.use_freestyle" => {
                self.set_scene_freestyle(h, value.as_bool().ok_or_else(|| ShimError::value("expected boolean"))?)?;
                true
            }
            "ViewLayer" if matches!(path, "freestyle_settings.as_render_pass" | "use_freestyle") => {
                self.set_freestyle_pass_flag(h, path, value.as_bool().ok_or_else(|| ShimError::value("expected boolean"))?)?;
                true
            }
            "ViewLayer" if path == "freestyle_settings.linesets.active_index" => {
                let index = value.as_i64().and_then(|x| i32::try_from(x).ok())
                    .ok_or_else(|| ShimError::value("expected integer"))?;
                self.set_freestyle_active_index(h, index)?;
                true
            }
            "Scene" | "ViewLayer" | "LayerCollection" | "Base" | "ViewLayerAOV"
            | "ViewLayerLightgroup" => render::set(self, h, path, &value)?,
            "Object" | "World" if path == "lightgroup" => render::set(self, h, path, &value)?,
            "Mesh" if path == "use_paint_bone_selection" => {
                value.as_bool().ok_or_else(|| ShimError::value("expected boolean"))?;
                // Blender's update selects bone mode by clearing both paint masks.
                let flag = v.int("editflag") & !((1 << 3) | (1 << 5));
                return self.edit(|e| e.int(h.key, "editflag", flag));
            }
            "ToolSettings" if path.starts_with("particle_edit.") => particles::edit_setting_set(self,h,path,&value)?,
            "Object" | "Mesh" | "ToolSettings" | "CustomDataLayer" => mesh_edit::set(self, h, path, &value)?,
            "bConstraint" | "bConstraintTarget" | "FCurve" | "FModifier" | "NlaTrack" | "NlaStrip" | "AnimData"
            | "bAction" | "Bone" | "BoneCollection" | "bPoseChannel" => animation::set(self, h, path, &value)?,
            ty if ty.starts_with("Action") => animation::set(self, h, path, &value)?,
            "ParticleSettings" | "ParticleSystem" | "EffectorWeights" => particles::set(self, h, path, &value)?,
            _ => false,
        };
        if handled
            || (kind == Kind::Node
                && (self.set_generated_rna(h, path, &value, index)? || self.set_node_extra(h, path, &value)?))
            || library::set(self, h, path, &value)?
            || super::assets::set(self, h, path, &value)?
            || super::legacy_curves::set(self, h, path, &value)?
        {
            self.note_animated_write(h, path, index.unwrap_or(-1));
            return Ok(());
        }
        let v = self.value(h)?;
        let has_use_nodes = v.field("use_nodes").is_some();
        let key = h.key;
        let string = || {
            value
                .as_str()
                .ok_or_else(|| ShimError::value("expected string"))
        };
        let boolean = || {
            value
                .as_bool()
                .ok_or_else(|| ShimError::value("expected boolean"))
        };
        if kind == Kind::Scene
            && matches!(
                path,
                "render.bake.normal_r" | "render.bake.normal_g" | "render.bake.normal_b"
            )
        {
            let text = string()?;
            let code: u8 = match text {
                "POS_X" => 0,
                "POS_Y" => 1,
                "POS_Z" => 2,
                "NEG_X" => 3,
                "NEG_Y" => 4,
                "NEG_Z" => 5,
                other => {
                    return Err(ShimError::value(format!(
                        "invalid normal swizzle '{other}' (expected POS_X, POS_Y, POS_Z, NEG_X, NEG_Y, or NEG_Z)"
                    )));
                }
            };
            let idx = match path {
                "render.bake.normal_r" => 0,
                "render.bake.normal_g" => 1,
                _ => 2,
            };
            self.writable(h)?;
            return self.edit(move |e| {
                let bytes = e.field(key, "r.bake.normal_swizzle")?;
                if bytes.len() <= idx {
                    return Err(ShimError::missing("r.bake.normal_swizzle"));
                }
                bytes[idx] = code;
                Ok(())
            });
        }
        if kind == Kind::Scene && path == "unit_settings.system" {
            let (system, length, mass) = match string()? {
                "NONE" => (0, 255, 255),
                "METRIC" => (1, 3, 2),
                "IMPERIAL" => (2, 4, 3),
                _ => return Err(ShimError::value("unknown unit system")),
            };
            return self.edit(|e| {
                e.int(key, "unit.system", system)?;
                e.int(key, "unit.length_unit", length)?;
                e.int(key, "unit.mass_unit", mass)
            });
        }
        if kind == Kind::Camera && path == "dof.aperture_blades" {
            let blades = value
                .as_i64()
                .ok_or_else(|| ShimError::value("expected an integer aperture blade count"))?;
            let blades = match blades.clamp(0, 16) {
                1 | 2 if v.int("dof.aperture_blades") == 0 => 3,
                1 | 2 => 0,
                n => n,
            };
            self.edit(|e| e.int(key, "dof.aperture_blades", blades))?;
            self.note_animated_write(h, path, -1);
            return Ok(());
        }
        if kind == Kind::Scene && path == "render.bake.uv_layer" {
            let text = string()?;
            return self.set_group_value(h, "bake", "uv_layer", json!(text));
        }
        if kind == Kind::Scene
            && let Some(key) = path.strip_prefix("cycles.")
        {
            return self.set_scene_cycles(h, key, value);
        }
        if kind == Kind::Scene
            && let Some(key) = path.strip_prefix("cycles_curves.")
        {
            return self.set_scene_cycles_curves(h, key, value);
        }
        if kind == Kind::Material
            && let Some(key) = path.strip_prefix("cycles.")
        {
            return self.set_material_cycles(h, key, value);
        }
        if path.starts_with("[\"") && path.ends_with("\"]") {
            return self.idprop_set(h, &serde_json::from_str::<[String; 1]>(path)?[0], value);
        }
        match (kind, path) {
            (Kind::Object, "matrix_parent_inverse") => {
                let matrix = object_matrix(&value)?;
                return self.edit(|edit| edit.floats(key, "parentinv", &matrix.to_cols_array()));
            }
            (Kind::Object, "matrix_world" | "matrix_local" | "matrix_basis") => {
                let target = object_matrix(&value)?;
                let object = self.value(h)?;
                let rotation_mode = if object.field("rotmode").is_some() {
                    object.int("rotmode") as i32
                } else {
                    1
                };
                let mut inverse = Mat4::IDENTITY;
                if path != "matrix_basis" && object.ptr("parent") != 0 {
                    inverse = parent_inverse(object);
                    if path == "matrix_world" {
                        let world = parse_flat_matrix(&self.get_json(h, "matrix_world")?)?;
                        inverse = object_parent_matrix(self, object, world)? * inverse;
                    }
                }
                let det = inverse.determinant();
                if !det.is_finite() || det.abs() <= 1e-30 {
                    return Err(ShimError::value("object parent transform is not invertible"));
                }
                let local = inverse.inverse() * target;
                let transform = decompose_object_matrix(object, &local, rotation_mode)?;
                return self.edit(move |e| write_object_transform(e, h.key, rotation_mode, transform));
            }
            (Kind::Object, "empty_display_type") => {
                let Some(Enum(field, types)) = mapping(v, path) else { unreachable!() };
                let display = string()?;
                let display = types.iter().find(|&&(name, _)| display == name)
                    .map(|&(_, value)| value)
                    .ok_or_else(|| ShimError::rna_type(format!("enum {display:?} not found")))?;
                let image = v.int("type") == 0 && display == 8;
                let old = v.ptr("iuser");
                return self.edit(|e| {
                    e.int(key, field, display)?;
                    if image && old == 0 {
                        let user = e.add(h.owner(), "ImageUser", 1)?;
                        e.int(user, "flag", 1)?;
                        e.int(user, "frames", 100)?;
                        e.int(user, "sfra", 1)?;
                        e.ptr(key, "iuser", user.old)?;
                    } else if !image && old != 0 {
                        e.ptr(key, "iuser", 0)?;
                        e.delete(Key::data(h.owner(), old))?;
                    }
                    Ok(())
                });
            }
            (Kind::Object, "rotation_mode") => {
                let Some(Enum(_, modes)) = mapping(v, path) else { unreachable!() };
                let mode = string()?;
                let mode = modes.iter().find(|&&(name, _)| mode == name)
                    .map(|&(_, mode)| mode)
                    .ok_or_else(|| ShimError::rna_type(format!("enum {mode:?} not found")))?;
                let previous = v.int("rotmode");
                if previous == mode {
                    return Ok(());
                }
                let rotation = if previous > 0 && mode > 0 {
                    None
                } else {
                    Some(match previous {
                        0 => quat_wxyz_to_mat3(v.floats("quat")),
                        -1 => axis_angle_to_mat3(v.floats("rotAxis"), v.float("rotAngle")),
                        _ => euler_to_mat3_mode(v.floats("rot"), previous as i32),
                    })
                };
                return self.edit(|e| {
                    if let Some(rotation) = rotation {
                        match mode {
                            0 => {
                                let q = Quat::from_mat3(&rotation).normalize();
                                e.floats(key, "quat", &[q.w, q.x, q.y, q.z])?;
                            }
                            -1 => {
                                let (mut axis, angle) = Quat::from_mat3(&rotation).normalize().to_axis_angle();
                                if axis.x == axis.y && axis.x == axis.z { axis.y = 1.0; }
                                e.floats(key, "rotAxis", &axis.to_array())?;
                                e.floats(key, "rotAngle", &[angle])?;
                            }
                            _ => e.floats(key, "rot", &matrix_euler(&rotation, mode as i32))?,
                        }
                    }
                    e.int(key, "rotmode", mode)
                });
            }
            (Kind::Object, "rotation_axis_angle") => {
                let values = vector(&value, 4)?;
                let key = h.key;
                return self.edit(move |e| {
                    e.floats(key, "rotAngle", &values[..1])?;
                    e.floats(key, "rotAxis", &values[1..])?;
                    Ok(())
                });
            }
            (Kind::Object, "instance_type") => {
                let bits = match string()? {
                    "NONE" => 0,
                    "VERTS" => 1 << 4,
                    "FACES" => 1 << 9,
                    "COLLECTION" => 1 << 8,
                    _ => return Err(ShimError::value("invalid enum")),
                };
                const MASK: i64 = (1 << 4) | (1 << 8) | (1 << 9) | (1 << 11);
                let next = (v.int("transflag") & !MASK) | bits;
                return self.edit(move |e| e.int(key, "transflag", next));
            }
            (Kind::Object, "use_instance_faces_scale") => {
                let enabled = value.as_bool().ok_or_else(|| ShimError::value("expected boolean"))?;
                let flags = (v.int("transflag") & !(1 << 10)) | (i64::from(enabled) << 10);
                return self.edit(move |e| e.int(key, "transflag", flags));
            }
            (Kind::Object, "instance_faces_scale") => {
                let scale = number(&value)?.clamp(0.001, 10_000.0) as f32;
                return self.edit(move |e| e.floats(key, "dupfacesca", &[scale]));
            }
            (Kind::Socket, "hide_value") => {
                let enabled = value.as_bool().ok_or_else(|| ShimError::value("expected boolean"))?;
                let flags = (v.int("flag") & !(1 << 7)) | (i64::from(enabled) << 7);
                return self.edit(|e| e.int(h.key, "flag", flags));
            }
            (Kind::Socket, "default_value") => {
                let data = v
                    .follow("default_value")
                    .ok_or_else(|| ShimError::missing("socket default value"))?;
                return match data.ty() {
                    "bNodeSocketValueFloat" => {
                        self.set_socket_float_indexed(h, number(&value)? as f32, index)
                    }
                    "bNodeSocketValueInt" => self.set_socket_int_indexed(
                        h,
                        value
                            .as_i64()
                            .and_then(|i| i32::try_from(i).ok())
                            .ok_or_else(|| ShimError::range("invalid integer"))?,
                        index,
                    ),
                    "bNodeSocketValueBoolean" => self.set_socket_bool_indexed(h, boolean()?, index),
                    "bNodeSocketValueVector" => self.set_socket_vector_indexed(
                        h,
                        &vector(&value, vector_dimensions(data))?,
                        index,
                    ),
                    "bNodeSocketValueRGBA" => self.set_socket_color_indexed(
                        h,
                        vector(&value, 4)?.try_into().unwrap(),
                        index,
                    ),
                    "bNodeSocketValueString" => self.set_socket_string_indexed(h, string()?, index),
                    _ => Err(ShimError::unsupported("unsupported socket value")),
                };
            }
            (_, "name") => {
                let name = string()?;
                let k = name_path(v);
                if name.is_empty() && k != "id.name" {
                    return Err(ShimError::value("empty name"));
                }
                let new = if k == "id.name" {
                    if !name.is_empty() && name == v.id_name() {
                        return Ok(());
                    }
                    let code = if kind.code().is_empty() {
                        v.string("id.name")
                            .get(..2)
                            .filter(|code| code.len() == 2)
                            .map(str::to_owned)
                            .ok_or_else(|| ShimError::value("expected a named ID"))?
                    } else {
                        kind.code().to_owned()
                    };
                    let lib_old = v.ptr("id.lib");
                    let unique =
                        unique_name_for_code(self.document(), &code, name, h.old(), lib_old)?;
                    if unique == v.id_name() {
                        return Ok(());
                    }
                    format!("{code}{unique}")
                } else if v.field(k).is_some()
                    && v.ptr(k) == 0
                    && (matches!(
                        kind,
                        Kind::Node
                            | Kind::Bone
                            | Kind::Modifier
                            | Kind::Constraint
                            | Kind::Socket
                            | Kind::TimeMarker
                            | Kind::VertexGroup
                            | Kind::KeyBlock
                    ) || matches!(v.ty(), "NlaTrack" | "NlaStrip" | "AssetTag"))
                {
                    let mut unique = name.to_owned();
                    if let Some(existing) = self.child_sibling_names(h, v)? {
                        unique = unique_child_name(&unique, &existing);
                    }
                    unique
                } else {
                    return Err(ShimError::read_only(path));
                };
                return self.edit(|e| {
                    e.string(key, k, &new)?;
                    if kind == Kind::Mesh && e.file.mesh_origin(key.old).is_some()
                        && e.file.object_data_users(key.old).is_empty()
                    {
                        e.note_mesh_row(key.old, super::MeshEditKind::UnlinkedCopy, 0..0);
                    }
                    Ok(())
                });
            }
            (Kind::Image, "filepath") => return self.set_image_filepath(h, string()?),
            (Kind::Text, "filepath") => return self.set_text_filepath(h, string()?),
            (Kind::Font, "filepath") => return self.set_font_filepath(h, string()?),
            (Kind::Volume, "filepath") => return self.set_volume_filepath(h, string()?),
            (Kind::Light, "use_nodes") => {
                // Deprecated in Blender 5.1: reading always returns true, writes have no effect.
                boolean()?;
                return Ok(());
            }
            (Kind::ShaderNodeTree, "type" | "bl_idname") => {
                return Err(ShimError::read_only(path));
            }
            (Kind::Material | Kind::World | Kind::LineStyle, "use_nodes") => {
                let enabled = boolean()?;
                if enabled && kind == Kind::LineStyle {
                    return self.enable_linestyle_nodes(h);
                }
                if enabled && kind == Kind::Material {
                    return self.enable_nodes(h);
                }
                if enabled && kind == Kind::World {
                    return self.enable_world_nodes(h);
                }
                if has_use_nodes {
                    let flag = if enabled { 1 } else { 0 };
                    self.edit(move |e| e.int(key, "use_nodes", flag))?;
                }
                return Ok(());
            }
            (Kind::ShapeKey, "use_relative") => {
                let b = boolean()?;
                return self.edit(move |e| e.int(key, "type", i64::from(b)));
            }
            (Kind::Mesh, "attributes_active_index") | (Kind::PointCloud | Kind::Curves, "attributes.active_index") => {
                let n = value.as_i64().filter(|&n| n >= -1 && n <= i64::from(i32::MAX))
                    .ok_or_else(|| ShimError::value("expected an active attribute index"))?;
                return self.edit(move |e| e.int(key, "attributes_active_index", n));
            }
            (Kind::Object, "active_shape_key_index") => {
                let n = value
                    .as_i64()
                    .ok_or_else(|| ShimError::value("expected integer"))?;
                if n < 0 {
                    return Err(ShimError::range(path));
                }
                return self.edit(move |e| e.int(key, "shapenr", n + 1));
            }
            (
                Kind::Mesh,
                "active_uv_map_attribute"
                | "default_uv_map_attribute"
                | "active_color_attribute"
                | "default_color_attribute",
            ) => {
                let text = string()?.to_owned();
                let owner = h.old();
                let field_name = path.to_owned();
                return self.edit(move |e| {
                    let dna = e.file.dna();
                    let sdna = dna.find("Mesh").ok_or_else(|| ShimError::missing("Mesh"))?;
                    let Some(f) = dna.field(sdna, &field_name) else {
                        return Ok(());
                    };
                    if f.pointer {
                        if text.is_empty() {
                            e.ptr(key, &field_name, 0)?;
                        } else {
                            let mut cstr = text.into_bytes();
                            cstr.push(0);
                            let raw = e.raw(owner, &cstr)?;
                            e.ptr(key, &field_name, raw.old)?;
                        }
                    } else {
                        e.string(key, &field_name, &text)?;
                    }
                    Ok(())
                });
            }
            (
                Kind::SoftBody,
                "use_goal" | "use_edges" | "use_stiff_quads" | "use_self_collision"
                | "use_face_collision" | "use_edge_collision" | "vertex_group_goal",
            ) => {
                let ob_key = Key::id(h.owner());
                if path == "vertex_group_goal" {
                    let name = string()?.to_owned();
                    let owner_h = self.handle(ob_key)?;
                    let names = self.mesh_vertex_group_names(owner_h).unwrap_or_default();
                    let idx = if name.is_empty() {
                        0
                    } else {
                        names
                            .iter()
                            .position(|g| g == &name)
                            .map_or(0, |i| (i + 1) as i64)
                    };
                    return self.edit(move |e| {
                        e.string(key, "namedVG_Softgoal", &name)?;
                        e.int(key, "vertgroup", idx)
                    });
                }
                let b = boolean()?;
                let bit = match path {
                    "use_goal" => 1 << 1,
                    "use_edges" => 1 << 2,
                    "use_stiff_quads" => 1 << 3,
                    "use_self_collision" => 1 << 9,
                    "use_face_collision" => 1 << 10,
                    "use_edge_collision" => 1 << 11,
                    _ => unreachable!(),
                };
                return self.edit(move |e| {
                    let old = e.value(ob_key)?.int("softflag");
                    e.int(ob_key, "softflag", if b { old | bit } else { old & !bit })
                });
            }

            (Kind::Scene, "frame_current") if h == self.active_scene()? => {
                return self.frame_set(
                    value
                        .as_i64()
                        .and_then(|f| i32::try_from(f).ok())
                        .ok_or_else(|| ShimError::value("invalid frame"))?,
                );
            }
            _ => {}
        }
        let spec = if path == "use_fake_user" && v.field("id.flag").is_some() {
            Bit("id.flag", 512)
        } else if let Some(spec) = mapping(v, path) {
            spec
        } else {
            if self.set_generated_rna(h, path, &value, index)? {
                return Ok(());
            }
            if super::nested::apidata::paint_record(self.value(h)?, path).is_some() {
                let name = path.strip_prefix("image_paint.").unwrap_or(path);
                return self.edit(|edit| {
                    let owner = edit.value(key)?;
                    let (paint, prefix) = super::nested::apidata::paint_record(owner, path)
                        .ok_or_else(|| ShimError::missing(path))?;
                    if let Some(bit) = super::nested::apidata::paint_curve_visibility(name)
                        && paint.field("curve_visibility_flags").is_some()
                    {
                        let old = paint.int("curve_visibility_flags");
                        let flag = if boolean()? { old | bit } else { old & !bit };
                        return edit.int(key, &format!("{prefix}.curve_visibility_flags"), flag);
                    }
                    match name {
                        "unified_paint_settings.size" => {
                            let size = number(&value)?.clamp(1.0, 10_000.0) as i64;
                            let old = paint.int(name);
                            let scale = if old == 0 { size as f32 } else { size as f32 / old as f32 };
                            let field = super::nested::apidata::paint_radius_path(paint);
                            let physical = paint.float(field) * scale;
                            edit.int(key, &format!("{prefix}.{name}"), size)?;
                            edit.floats(key, &format!("{prefix}.{field}"), &[physical])
                        }
                        "unified_paint_settings.unprojected_size" => {
                            let size = number(&value)?.clamp(0.001, f64::from(f32::MAX)) as f32;
                            let field = super::nested::apidata::paint_radius_path(paint);
                            edit.floats(key, &format!("{prefix}.{field}"), &[size])
                        }
                        _ => super::generated_rna::write_inline(
                            edit, key, owner.ty(), 0, prefix, paint, name, &value,
                        ),
                    }
                });
            }
            return Err(ShimError::read_only(path));
        };
        self.edit(|e| match spec {
            Number(k, min, max) => {
                let n = number(&value)?;
                if !(min..=max).contains(&n) {
                    return Err(ShimError::range(path));
                }
                e.floats(key, k, &[n as f32])
            }
            Int(k, min, max) => {
                let n = value
                    .as_i64()
                    .ok_or_else(|| ShimError::rna_type("expected a number of integer type"))?;
                if !(min..=max).contains(&n) {
                    return Err(ShimError::range(path));
                }
                e.int(key, k, n)
            }
            Vector(k, n) => e.floats(key, k, &vector(&value, n)?),
            NodeLocation => {
                let mut values = vector(&value, 2)?;
                let (has_location, has_locx, has_locy) = {
                    let record = e.value(key)?;
                    if path == "location" && let Some(parent) = record.follow("parent")
                        && parent.field("location").is_some()
                    {
                        let offset = parent.floats::<2>("location");
                        values[0] += offset[0];
                        values[1] += offset[1];
                    }
                    (
                        record.field("location").is_some(),
                        record.field("locx").is_some(),
                        record.field("locy").is_some(),
                    )
                };
                if !has_location && !(has_locx && has_locy) {
                    return Err(ShimError::missing("bNode.location"));
                }
                if has_location {
                    let raw = e.value(key)?;
                    if path == "location" && raw.string("idname") == "NodeFrame" {
                        let old = raw.floats::<2>("location");
                        let delta = [values[0] - old[0], values[1] - old[1]];
                        if delta != [0.; 2] {
                            let owner = e.value(Key::id(key.owner))?;
                            let tree = if owner.ty() == "bNodeTree" { owner } else {
                                owner.follow("nodetree").ok_or_else(|| ShimError::missing("node tree"))?
                            };
                            let nodes = tree.list("nodes").filter(|node| node.ptr("parent") != 0)
                                .filter_map(|node| {
                                    let mut parent = node.follow("parent");
                                    let mut seen = std::collections::HashSet::new();
                                    while let Some(frame) = parent {
                                        if frame.old() == key.old {
                                            let at = node.floats::<2>("location");
                                            return Some((Key::data(key.owner,node.old()),[at[0]+delta[0],at[1]+delta[1]]));
                                        }
                                        if !seen.insert(frame.old()) { break; }
                                        parent = frame.follow("parent");
                                    }
                                    None
                                }).collect::<Vec<_>>();
                            for (child,at) in nodes { e.floats(child,"location",&at)?; }
                        }
                    }
                    e.floats(key, "location", &values)?;
                }
                if has_locx && has_locy {
                    e.floats(key, "locx", &values[..1])?;
                    e.floats(key, "locy", &values[1..2])?;
                }
                Ok(())
            }
            Color(keys) => {
                for (&k, n) in keys.iter().zip(vector(&value, keys.len())?) {
                    if n < 0. || (k == "a" && n > 1.) {
                        return Err(ShimError::range(path));
                    }
                    e.floats(key, k, &[n])?;
                }
                Ok(())
            }
            ByteRgb(k) => {
                let colors = vector(&value, 3)?;
                e.field(key, k)?[..3].iter_mut().zip(colors)
                    .for_each(|(dst, c)| *dst = (c.clamp(0.0, 1.0) * 255.0).round() as u8);
                Ok(())
            }
            FloatVector(keys) => {
                for (&field, component) in keys.iter().zip(vector(&value, keys.len())?) {
                    e.floats(key, field, &[component])?;
                }
                Ok(())
            }
            IntVector(keys) => {
                let arr = value
                    .as_array()
                    .filter(|a| a.len() == keys.len())
                    .ok_or_else(|| ShimError::value(format!("expected {} integers", keys.len())))?;
                for (&k, item) in keys.iter().zip(arr) {
                    let n = item
                        .as_i64()
                        .ok_or_else(|| ShimError::value("expected integer"))?;
                    e.int(key, k, n)?;
                }
                Ok(())
            }
            Bit(k, mask) => {
                let old = e.value(key)?.int(k);
                e.int(key, k, if boolean()? { old | mask } else { old & !mask })
            }
            InvBit(k, mask) => {
                let old = e.value(key)?.int(k);
                e.int(key, k, if boolean()? { old & !mask } else { old | mask })
            }
            BoolBits(k, masks) => {
                let arr = value
                    .as_array()
                    .filter(|a| a.len() == masks.len())
                    .ok_or_else(|| {
                        ShimError::value(format!("expected {} booleans", masks.len()))
                    })?;
                let mut cur = e.value(key)?.int(k);
                for (&m, item) in masks.iter().zip(arr) {
                    let b = item
                        .as_bool()
                        .ok_or_else(|| ShimError::value("expected boolean"))?;
                    if b {
                        cur |= m;
                    } else {
                        cur &= !m;
                    }
                }
                e.int(key, k, cur)
            }
            FlagSet(k, items) => {
                let arr = value.as_array().ok_or_else(|| {
                    let record = e.value(key).ok();
                    let owner = match record.as_ref().map(|v| v.ty()) {
                        Some("MeshSeqCacheModifierData") => "MeshSequenceCacheModifier",
                        Some(ty) => ty.strip_suffix("Data").unwrap_or(ty),
                        None => "StructRNA",
                    };
                    ShimError::expected_enum_flag_set(owner, path, &value)
                })?;
                let mut mask = 0;
                for item in arr {
                    let s = item.as_str().ok_or_else(|| ShimError::rna_type("expected enum flag string"))?;
                    let bit = items.iter().find(|(label, _)| *label == s)
                        .ok_or_else(|| ShimError::invalid_enum_flag(s, items.iter().map(|&(label, _)| label)))?
                        .1;
                    mask |= bit;
                }
                if mask == 0 && matches!(k, "snap_mode" | "snap_uv_mode") {
                    return Ok(());
                }
                e.int(key, k, mask)
            }
            Text(k) => {
                let text = string()?;
                if k == "r.engine"
                    && !matches!(text, "BLENDER_EEVEE" | "CYCLES" | "BLENDER_WORKBENCH" | ENGINE)
                {
                    return Err(ShimError::value(path));
                }
                e.string(key, k, text)?;
                if let Some(group) = k.strip_suffix(".name").filter(|group| group.ends_with("colorspace_settings")) {
                    // Blender resolves a known interop ID before the string name when reopening.
                    let interop = format!("{group}.interop_id");
                    if e.value(key)?.field(&interop).is_some() {
                        e.string(key, &interop, "")?;
                    }
                }
                Ok(())
            }
            Enum(k, items) => {
                let s = string()?;
                let next = items.iter().find(|(label, _)| *label == s)
                    .ok_or_else(|| ShimError::rna_type(format!("enum {s:?} not found")))?.1;
                if matches!(k, "ownspace" | "tarspace") {
                    super::rig_constraints::update_curve_constraint_flag(e, key, k, next as u64)?;
                }
                e.int(key, k, next)
            }
            MaskedEnum(k, mask, items) => {
                let s = string()?;
                let bits = items
                    .iter()
                    .find(|(label, _)| *label == s)
                    .ok_or_else(|| ShimError::rna_type(format!("enum {s:?} not found")))?
                    .1;
                let old = e.value(key)?.int(k);
                e.int(key, k, (old & !mask) | (bits & mask))
            }
        })?;
        self.note_animated_write(h, path, index.unwrap_or(-1));
        Ok(())
    }
    /// What Cycles setting `key` of a scene is stored as, where the renderer reads it: the
    /// scene's system properties when they hold the add-on's group, else its custom
    /// properties. `None` for a setting that was never stored.
    pub fn scene_cycles_setting(&self, scene: Handle, key: &str) -> Result<Option<Value>> {
        Ok(scene_cycles_member(self.value(scene)?, key).and_then(member_json))
    }

    pub fn render_cycles_samples(&self, scene: Handle) -> Result<u32> {
        Ok(scene_cycles_member(self.evaluated_value(scene)?, "samples")
            .and_then(member_json)
            .and_then(|value| cycles_int(Some(&value)))
            .and_then(|value| u32::try_from(value).ok())
            .filter(|&value| value > 0)
            .unwrap_or(4096))
    }

    /// Whether `key` is a non-pointer scalar or enum property of Blender's
    /// `CyclesRenderSettings`.
    pub fn is_scene_cycles_property(key: &str) -> bool {
        matches!(key, "samples" | "name")
            || CYCLES_BOOLS.iter().any(|(name, _)| *name == key)
            || CYCLES_INTS.iter().any(|(name, _)| *name == key)
            || CYCLES_FLOATS.iter().any(|(name, _)| *name == key)
            || cycles_enum_spec(key).is_some()
    }

    fn get_scene_cycles(&self, scene: Handle, key: &str) -> Result<Value> {
        let raw = self.scene_cycles_setting(scene, key)?;
        let raw = raw.as_ref();
        if key == "samples" {
            return Ok(json!(cycles_int(raw).unwrap_or(4096)));
        }
        if key == "name" {
            return Ok(json!(raw.and_then(Value::as_str).unwrap_or("")));
        }
        if key == "denoising_use_gpu"
            && let Some(ov) = self.doc.denoise_use_gpu_override
        {
            return Ok(json!(ov));
        }
        if let Some(&(_, default)) = CYCLES_BOOLS.iter().find(|(name, _)| *name == key) {
            return Ok(json!(cycles_bool(raw, default)));
        }
        if key == "use_osl" {
            return Ok(json!(cycles_bool(raw, false)));
        }
        if let Some(&(_, default)) = CYCLES_INTS.iter().find(|(name, _)| *name == key) {
            return Ok(json!(cycles_int(raw).unwrap_or(default)));
        }
        if let Some(&(_, default)) = CYCLES_FLOATS.iter().find(|(name, _)| *name == key) {
            return Ok(json!(cycles_float(raw).unwrap_or(default)));
        }
        if let Some((items, default)) = cycles_enum_spec(key) {
            return Ok(json!(cycles_enum_get(raw, items, default)));
        }
        raw.cloned()
            .ok_or_else(|| ShimError::missing(format!("Scene.cycles.{key}")))
    }

    fn set_scene_cycles(&mut self, scene: Handle, key: &str, value: Value) -> Result<()> {
        let stored = scene_cycles_storage(key, value)?;
        let registered = Self::is_scene_cycles_property(key);
        let record = self.value(scene)?;
        if record.field("id.system_properties").is_none() || system_group(record, "cycles").is_some() {
            if key == "denoising_use_gpu" {
                return self.with_preserved_plan_rev(|eng| eng.set_group_member(scene, "cycles", key, stored, registered));
            }
            return self.set_group_member(scene, "cycles", key, stored, registered);
        }

        // Blender 5.3 reads registered Cycles RNA from the system group, not
        // from the legacy ID property written by earlier Baku versions.
        self.writable(scene)?;
        let mut legacy = self.idprop_get(scene, "cycles").ok().and_then(|v| match v {
            Value::Object(group) => Some(group),
            _ => None,
        });
        let mut system: serde_json::Map<String, Value> = legacy.as_ref().into_iter()
            .flat_map(|group| group.iter())
            .filter(|(key, value)| Self::is_scene_cycles_property(key)
                && (value.is_number() || value.is_boolean() || value.is_string()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if let Some(group) = &mut legacy {
            group.insert(key.to_owned(), stored.clone());
        }
        system.insert(key.to_owned(), stored.clone());
        self.transaction(|engine| {
            engine.edit(|e| super::custom::init_system_group(e, scene.old(), "cycles", &Value::Object(system)))?;
            if registered {
                engine.set_system_property(scene, "cycles", key, &stored, true)?;
            }
            if let Some(legacy) = legacy {
                engine.idprop_set(scene, "cycles", Value::Object(legacy))?;
            }
            Ok(())
        })
    }
}

/// A numeric `scene.cycles` IDProperty.
pub(super) fn scene_cycles_member_number(scene: Record<'_>, key: &str) -> Option<f64> {
    scene_cycles_member(scene, key).and_then(member_json)?.as_f64()
}

pub(super) fn scene_cycles_member<'a>(scene: Record<'a>, key: &str) -> Option<Record<'a>> {
    let group = system_group(scene, "cycles").or_else(|| {
        scene.follow("id.properties")
            .and_then(|root| group_member(root, "cycles"))
            .filter(|group| group.int("type") == 6)
    })?;
    group_member(group, key)
}

fn scene_cycles_storage(key: &str, value: Value) -> Result<Value> {
    Ok(if key == "samples" {
        let n = value
            .as_i64()
            .ok_or_else(|| ShimError::value("cycles.samples expects integer"))?;
        if !(1..=16_777_216).contains(&n) {
            return Err(ShimError::range("cycles.samples"));
        }
        json!(n)
    } else if key == "name" {
        if value.as_str().is_none() {
            return Err(ShimError::new(super::BA_ERR_INVALID_ARG, super::RNA_TYPE, "CyclesRenderSettings.name expects a string".into()));
        }
        value
    } else if let Some((items, _)) = cycles_enum_spec(key) {
        cycles_enum_store(key, &value, items)?
    } else if CYCLES_BOOLS.iter().any(|(name, _)| *name == key) || key == "use_osl" {
        let b = value
            .as_bool()
            .ok_or_else(|| ShimError::value(format!("cycles.{key} expects boolean")))?;
        json!(i64::from(b))
    } else if key == "tile_size" {
        let n = value
            .as_i64()
            .ok_or_else(|| ShimError::value("cycles.tile_size expects integer"))?;
        if !(8..=8192).contains(&n) {
            return Err(ShimError::range("cycles.tile_size"));
        }
        json!(n)
    } else if key == "adaptive_threshold" {
        let n = value
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| ShimError::value("cycles.adaptive_threshold expects number"))?;
        if !(0.0..=1.0).contains(&n) {
            return Err(ShimError::range("cycles.adaptive_threshold"));
        }
        json!(n)
    } else if key == "adaptive_min_samples" {
        let n = value
            .as_i64()
            .ok_or_else(|| ShimError::value("cycles.adaptive_min_samples expects integer"))?;
        if !(0..=16_777_216).contains(&n) {
            return Err(ShimError::range("cycles.adaptive_min_samples"));
        }
        json!(n)
    } else if CYCLES_FLOATS.iter().any(|(name, _)| *name == key) {
        json!(number(&value)?)
    } else {
        value
    })
}

/// Write scene Cycles settings into the generated document's Blender 5.3 system
/// properties, without loading or evaluating the scene.
pub fn init_studio_cycles(file: Blend<'static>, settings: &Value) -> Result<Blend<'static>> {
    let Some(settings) = settings.as_object().filter(|settings| !settings.is_empty()) else {
        return Ok(file);
    };
    let scene = file.ids("SC").next().ok_or_else(|| ShimError::missing("scene"))?.old();
    let settings = settings.iter().map(|(key, value)| {
        scene_cycles_storage(key, value.clone()).map(|stored| (key.clone(), stored))
    }).collect::<Result<serde_json::Map<String, Value>>>()?;
    let mut edit = super::Edit::new(&file);
    super::custom::init_system_group(&mut edit, scene, "cycles", &Value::Object(settings))?;
    Ok(file.with_delta(edit.finish_meta()?.delta)?)
}

impl NativeEngine {
    /// Read a registered settings group member, preferring Blender's system properties.
    pub fn settings_member(&self, id: Handle, group: &str, key: &str) -> Result<Option<Value>> {
        let record = self.value(id)?;
        if let Some(group) = system_group(record, group) {
            return Ok(group_member(group, key).and_then(member_json));
        }
        Ok(self.idprop_get(id, group).ok().and_then(|v| v.get(key).cloned()))
    }

    /// What a Cycles material setting `key` is stored as, in the material's system
    /// properties when it has the add-on's group, else among its custom properties.
    pub fn material_cycles_setting(&self, material: Handle, key: &str) -> Result<Option<Value>> {
        let id = self.value(material)?;
        if let Some(group) = system_group(id, "cycles") {
            return Ok(group_member(group, key).and_then(member_json));
        }
        Ok(self
            .idprop_get(material, "cycles")
            .ok()
            .and_then(|group| group.get(key).cloned()))
    }

    /// Whether `key` is a non-pointer scalar or enum property of Cycles'
    /// `CyclesMaterialSettings`.
    pub fn is_material_cycles_property(key: &str) -> bool {
        matches!(
            key,
            "name"
                | "emission_sampling"
                | "use_bump_map_correction"
                | "displacement_method"
                | "volume_sampling"
                | "volume_interpolation"
                | "volume_step_rate"
        )
    }

    fn get_material_cycles(&self, material: Handle, key: &str) -> Result<Value> {
        let raw = self.material_cycles_setting(material, key)?;
        let raw = raw.as_ref();
        Ok(match key {
            "name" => json!(raw.and_then(Value::as_str).unwrap_or("")),
            "emission_sampling" => json!(cycles_enum_get(
                raw,
                MATERIAL_CYCLES_EMISSION_SAMPLING,
                "AUTO"
            )),
            "use_bump_map_correction" => json!(cycles_bool(raw, true)),
            "displacement_method" => {
                json!(cycles_enum_get(raw, MATERIAL_CYCLES_DISPLACEMENT, "BUMP"))
            }
            "volume_sampling" => json!(cycles_enum_get(
                raw,
                MATERIAL_CYCLES_VOLUME_SAMPLING,
                "MULTIPLE_IMPORTANCE"
            )),
            "volume_interpolation" => json!(cycles_enum_get(
                raw,
                MATERIAL_CYCLES_VOLUME_INTERPOLATION,
                "LINEAR"
            )),
            "volume_step_rate" => json!(cycles_float(raw).unwrap_or(1.0)),
            other => return Err(ShimError::missing(format!("Material.cycles.{other}"))),
        })
    }

    fn set_material_cycles(&mut self, material: Handle, key: &str, value: Value) -> Result<()> {
        let stored = match key {
            "name" => {
                let text = value
                    .as_str()
                    .filter(|text| !text.contains('\0'))
                    .ok_or_else(|| ShimError::value("cycles.name expects string"))?;
                json!(text)
            }
            "emission_sampling" => cycles_enum_store(
                "emission_sampling",
                &value,
                MATERIAL_CYCLES_EMISSION_SAMPLING,
            )?,
            "use_bump_map_correction" => {
                let flag = value.as_bool().ok_or_else(|| {
                    ShimError::value("cycles.use_bump_map_correction expects boolean")
                })?;
                json!(i64::from(flag))
            }
            "displacement_method" => cycles_enum_store(
                "displacement_method",
                &value,
                MATERIAL_CYCLES_DISPLACEMENT,
            )?,
            "volume_sampling" => cycles_enum_store(
                "volume_sampling",
                &value,
                MATERIAL_CYCLES_VOLUME_SAMPLING,
            )?,
            "volume_interpolation" => cycles_enum_store(
                "volume_interpolation",
                &value,
                MATERIAL_CYCLES_VOLUME_INTERPOLATION,
            )?,
            "volume_step_rate" => {
                let rate = value
                    .as_f64()
                    .filter(|rate| rate.is_finite())
                    .ok_or_else(|| ShimError::value("cycles.volume_step_rate expects number"))?;
                if !(0.001..=1000.0).contains(&rate) {
                    return Err(ShimError::range("cycles.volume_step_rate"));
                }
                json!(rate)
            }
            other => return Err(ShimError::read_only(format!("Material.cycles.{other}"))),
        };
        self.set_registered_group_value(material, "cycles", key, stored)
    }

    /// Write a registered RNA member, creating its system group if the ID supports it.
    pub fn set_registered_group_value(
        &mut self,
        id: Handle,
        group: &str,
        key: &str,
        value: Value,
    ) -> Result<()> {
        let record = self.value(id)?;
        if record.field("id.system_properties").is_none() || system_group(record, group).is_some() {
            return self.set_group_member(id, group, key, value, true);
        }
        self.writable(id)?;
        self.transaction(|engine| {
            engine.edit(|edit| {
                super::custom::init_system_group(edit, id.old(), group, &json!({}))
            })?;
            engine.set_group_member(id, group, key, value, true)
        })
    }

    pub fn set_group_value(
        &mut self,
        id: Handle,
        group_name: &str,
        key: &str,
        stored: Value,
    ) -> Result<()> {
        self.set_group_member(id, group_name, key, stored, false)
    }

    fn set_group_member(
        &mut self,
        id: Handle,
        group_name: &str,
        key: &str,
        stored: Value,
        registered: bool,
    ) -> Result<()> {
        let record = self.value(id)?;
        if system_group(record, group_name).is_none() {
            if record.ty() == "ViewLayer" && record.field("system_properties").is_some() {
                self.writable(id)?;
                let root = record.follow("system_properties");
                if root.is_some_and(|root| root.ty() != "IDProperty" || root.int("type") != IDP_GROUP) {
                    return Err(ShimError::value("invalid ViewLayer system properties"));
                }
                let root = root.map(|root| (Key::data(id.owner(), root.old()), root.int("len")));
                return self.transaction(|engine| {
                    engine.edit(|e| {
                        let (root, members) = if let Some(root) = root {
                            root
                        } else {
                            let root = e.add(id.owner(), "IDProperty", 1)?;
                            e.string(root, "name", "system_properties")?;
                            e.int(root, "type", IDP_GROUP)?;
                            e.int(root, "flag", 1 << 4)?;
                            e.ptr(id.key, "system_properties", root.old())?;
                            (root, 0)
                        };
                        let group = e.add(id.owner(), "IDProperty", 1)?;
                        e.string(group, "name", group_name)?;
                        e.int(group, "type", IDP_GROUP)?;
                        e.int(group, "flag", 1 << 4)?;
                        e.push(root, "data.group", group)?;
                        e.int(root, "len", members + 1)
                    })?;
                    engine.set_group_member(id, group_name, key, stored, registered)
                });
            }
            let mut group = self
                .idprop_get(id, group_name)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            group.insert(key.to_owned(), stored);
            return self.idprop_set(id, group_name, Value::Object(group));
        }
        // A copy of the group among the custom properties, from before the settings moved,
        // is kept in step: nothing reads two answers for one setting.
        let copy = self
            .idprop_get(id, group_name)
            .ok()
            .and_then(|v| v.as_object().cloned());
        let Some(mut copy) = copy else {
            return self.set_system_property(id, group_name, key, &stored, registered);
        };
        copy.insert(key.to_owned(), stored.clone());
        self.transaction(|staged| {
            staged.set_system_property(id, group_name, key, &stored, registered)?;
            staged.idprop_set(id, group_name, Value::Object(copy))
        })
    }

    /// Sets member `key` of group `group_name` in a scene's system properties, in place when
    /// the member exists.
    fn set_system_property(
        &mut self,
        id: Handle,
        group_name: &str,
        key: &str,
        value: &Value,
        registered: bool,
    ) -> Result<()> {
        self.writable(id)?;
        let what = format!("{group_name}.{key}");
        if key.is_empty() || key.contains('\0') {
            return Err(ShimError::value(format!("invalid setting name '{key}'")));
        }
        let owner = id.owner();
        let (group, member, text) = {
            let group = system_group(self.value(id)?, group_name)
                .ok_or_else(|| ShimError::missing(format!("ID.{group_name}")))?;
            let member = group_member(group, key);
            if let Some(member) = member
                && !matches!(
                    member.int("type"),
                    IDP_STRING | IDP_INT | IDP_FLOAT | IDP_DOUBLE | IDP_BOOLEAN
                )
            {
                return Err(ShimError::value(format!(
                    "{what} holds a group or an array, which cannot be set to one value"
                )));
            }
            (
                Key::data(owner, group.old()),
                member.map(|member| (Key::data(owner, member.old()), member.int("type"), member.int("flag"))),
                member
                    .filter(|member| member.int("type") == IDP_STRING)
                    .map_or(0, |member| member.ptr("data.pointer")),
            )
        };
        // Registered FloatProperty members use SDNA's single-precision tag, regardless
        // of the serialized JSON number or a stale tag from a legacy writer.
        let preferred = if registered {
            value.is_f64().then_some(IDP_FLOAT)
        } else {
            member.map(|(_, ty, _)| ty)
        };
        let stored = stored(value, preferred, &what)?;
        self.edit(|e| {
            let item = match member {
                Some((item, _, _)) => {
                    // The text of a string is a block of its own.
                    if text != 0 && e.bytes(Key::data(owner, text)).is_ok() {
                        e.delete(Key::data(owner, text))?;
                    }
                    item
                }
                None => {
                    let item = e.add(owner, "IDProperty", 1)?;
                    e.string(item, "name", key)?;
                    e.push(group, "data.group", item)?;
                    let members = e.value(group)?.int("len");
                    e.int(group, "len", members + 1)?;
                    item
                }
            };
            e.int(item, "type", stored.ty())?;
            if registered {
                e.int(item, "flag", member.map_or(0, |(_, _, flag)| flag) | IDP_FLAG_STATIC_TYPE)?;
            }
            for (field, cleared) in [("subtype", 0), ("len", 0), ("totallen", 0)] {
                e.int(item, field, cleared)?;
            }
            e.ptr(item, "data.pointer", 0)?;
            e.int(item, "data.val", 0)?;
            e.int(item, "data.val2", 0)?;
            match stored {
                Stored::Int(n) => e.int(item, "data.val", i64::from(n))?,
                Stored::Bool(flag) => e.int(item, "data.val", i64::from(flag))?,
                Stored::Float(f) => e.floats(item, "data.val", &[f])?,
                Stored::Double(f) => {
                    let endian = e.file.header().endian;
                    let bits = f.to_bits();
                    let (first, second) = match endian {
                        ba_blend::Endian::Little => (bits as u32, (bits >> 32) as u32),
                        ba_blend::Endian::Big => ((bits >> 32) as u32, bits as u32),
                    };
                    e.int(item, "data.val", i64::from(first))?;
                    e.int(item, "data.val2", i64::from(second))?;
                }
                Stored::Text(text) => {
                    let mut bytes = text.as_bytes().to_vec();
                    bytes.push(0);
                    let length = i64::try_from(bytes.len())
                        .map_err(|_| ShimError::range(format!("{what} is too long")))?;
                    let block = e.raw(owner, &bytes)?;
                    e.ptr(item, "data.pointer", block.old)?;
                    e.int(item, "len", length)?;
                    e.int(item, "totallen", length)?;
                    e.int(item, "subtype", IDP_STRING_UTF8)?;
                }
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn set_f64(&mut self, h: Handle, key: &str, value: f64) -> Result<()> {
        if !value.is_finite() {
            return Err(ShimError::value("non-finite number"));
        }
        self.set_json(h, key, json!(value))
    }
    /// `ToolSettings.select_thresh`, which Blender stores without an RNA property.
    pub fn set_select_threshold(&mut self, tools: Handle, value: f32) -> Result<()> {
        self.writable(tools)?;
        self.edit(|edit| edit.floats(tools.key, "select_thresh", &[value]))
    }
    pub fn set_i32(&mut self, h: Handle, key: &str, value: i32) -> Result<()> {
        self.set_json(h, key, json!(value))
    }
    pub fn set_bool(&mut self, h: Handle, key: &str, value: bool) -> Result<()> {
        self.set_json(h, key, json!(value))
    }
    pub fn set_str(&mut self, h: Handle, key: &str, value: &str) -> Result<()> {
        self.set_json(h, key, json!(value))
    }
    pub fn set_vec(&mut self, h: Handle, key: &str, value: &[f32]) -> Result<()> {
        if !value.iter().all(|f| f.is_finite()) {
            return Err(ShimError::value("non-finite vector"));
        }
        self.set_json(h, key, json!(value))
    }

    /// Write an imported object's local placement as one authored edit.
    pub fn set_object_placement(
        &mut self, object: Handle, location: [f32; 3], rotation: [f32; 3], scale: [f32; 3],
    ) -> Result<()> {
        let record = self.value(object)?;
        if record.ty() != "Object" || record.ptr("adt") != 0 {
            self.set_vec(object, "location", &location)?;
            self.set_vec(object, "rotation_euler", &rotation)?;
            return self.set_vec(object, "scale", &scale);
        }
        if [location, rotation, scale].into_iter().flatten().any(|value| !value.is_finite()) {
            return Err(ShimError::value("non-finite vector"));
        }
        self.writable(object)?;
        let scale_field = if record.field("scale").is_some() { "scale" } else { "size" };
        self.edit(|edit| {
            edit.floats(object.key, "loc", &location)?;
            edit.floats(object.key, "rot", &rotation)?;
            edit.floats(object.key, scale_field, &scale)
        })
    }

    fn get_scene_cycles_curves(&self, scene: Handle, key: &str) -> Result<Value> {
        let id = self.value(scene)?;
        let raw = if let Some(group) = system_group(id, "cycles_curves") {
            group_member(group, key).and_then(member_json)
        } else {
            self.idprop_get(scene, "cycles_curves")
                .ok()
                .and_then(|g| g.get(key).cloned())
        };
        match key {
            "shape" => Ok(json!(cycles_enum_get(
                raw.as_ref(),
                CYCLES_CURVE_SHAPE,
                "RIBBONS"
            ))),
            "subdivisions" => Ok(json!(cycles_int(raw.as_ref()).unwrap_or(2))),
            other => Err(ShimError::missing(format!("Scene.cycles_curves.{other}"))),
        }
    }

    fn set_scene_cycles_curves(&mut self, scene: Handle, key: &str, value: Value) -> Result<()> {
        let stored = match key {
            "shape" => match &value {
                Value::String(s) => match s.as_str() {
                    "RIBBONS" => json!(0),
                    "THICK" => json!(1),
                    "THICK_LINEAR" => json!(2),
                    _ => {
                        return Err(ShimError::value(format!(
                            "invalid cycles_curves.shape '{s}'"
                        )));
                    }
                },
                Value::Number(_) => value,
                _ => {
                    return Err(ShimError::value(
                        "cycles_curves.shape expects RIBBONS, THICK or THICK_LINEAR",
                    ));
                }
            },
            "subdivisions" => {
                let n = value.as_i64().ok_or_else(|| {
                    ShimError::value("cycles_curves.subdivisions expects integer")
                })?;
                if !(0..=24).contains(&n) {
                    return Err(ShimError::range("cycles_curves.subdivisions"));
                }
                json!(n)
            }
            _ => return Err(ShimError::read_only(format!("cycles_curves.{key}"))),
        };
        self.set_registered_group_value(scene, "cycles_curves", key, stored)
    }

    fn get_node_extra(v: Record<'_>, path: &str) -> Result<Option<Value>> {
        let idname = v.string("idname");
        match (idname, path) {
            (_, "select") => Ok(Some(json!(v.int("flag") & 1 != 0))),
            (_, "hide") => Ok(Some(json!(v.int("flag") & (1 << 3) != 0))),
            ("ShaderNodeAttribute", "attribute_name") => Ok(Some(json!(
                v.follow("storage").map_or("", |s| s.string("name"))
            ))),
            ("ShaderNodeAttribute", "attribute_type") => {
                let code = v.follow("storage").map_or(0, |s| s.int("type"));
                let name = match code {
                    1 => "OBJECT",
                    2 => "INSTANCER",
                    3 => "VIEW_LAYER",
                    4 => "LIGHT",
                    _ => "GEOMETRY",
                };
                Ok(Some(json!(name)))
            }
            ("ShaderNodeVertexColor", "layer_name" | "attribute_name") => Ok(Some(json!(
                v.follow("storage").map_or("", |s| s.string("layer_name"))
            ))),
            ("ShaderNodeUVMap", "uv_map") => Ok(Some(json!(
                v.follow("storage").map_or("", |s| s.string("uv_map"))
            ))),
            ("ShaderNodeUVMap", "from_instancer") => Ok(Some(json!(v.int("custom1") & 1 != 0))),
            (_, "texture_mapping.translation") => {
                let Some(st) = v.follow("storage") else {
                    return Ok(None);
                };
                if st.field("base.tex_mapping.loc").is_none() {
                    return Ok(None);
                }
                Ok(Some(json!(st.floats::<3>("base.tex_mapping.loc"))))
            }
            (_, "texture_mapping.rotation") => {
                let Some(st) = v.follow("storage") else {
                    return Ok(None);
                };
                if st.field("base.tex_mapping.rot").is_none() {
                    return Ok(None);
                }
                Ok(Some(json!(st.floats::<3>("base.tex_mapping.rot"))))
            }
            (_, "texture_mapping.scale") => {
                let Some(st) = v.follow("storage") else {
                    return Ok(None);
                };
                if st.field("base.tex_mapping.size").is_none() {
                    return Ok(None);
                }
                Ok(Some(json!(st.floats::<3>("base.tex_mapping.size"))))
            }
            ("ShaderNodeTexImage", "interpolation") => {
                let code = v.follow("storage").map_or(0, |s| s.int("interpolation"));
                Ok(Some(json!(match code {
                    1 => "Closest",
                    2 => "Cubic",
                    3 => "Smart",
                    _ => "Linear",
                })))
            }
            ("ShaderNodeTexImage", "extension") => {
                let code = v.follow("storage").map_or(0, |s| s.int("extension"));
                Ok(Some(json!(match code {
                    1 => "EXTEND",
                    2 => "CLIP",
                    3 => "MIRROR",
                    _ => "REPEAT",
                })))
            }
            ("ShaderNodeTexImage", "projection") => {
                let code = v.follow("storage").map_or(0, |s| s.int("projection"));
                Ok(Some(json!(match code {
                    1 => "BOX",
                    2 => "SPHERE",
                    3 => "TUBE",
                    _ => "FLAT",
                })))
            }
            ("ShaderNodeBsdfPrincipled", "distribution") => Ok(Some(json!(match v.int("custom1") {
                2 => "GGX",
                _ => "MULTI_GGX",
            }))),
            ("ShaderNodeBsdfPrincipled", "subsurface_method") => {
                Ok(Some(json!(match v.int("custom2") {
                    3 => "BURLEY",
                    4 => "RANDOM_WALK_LEGACY",
                    5 => "RANDOM_WALK_SKIN",
                    _ => "RANDOM_WALK",
                })))
            }
            ("ShaderNodeBsdfRefraction", "distribution") => {
                Ok(Some(json!(match v.int("custom1") {
                    2 => "GGX",
                    _ => "BECKMANN",
                })))
            }
            ("ShaderNodeBsdfAnisotropic" | "ShaderNodeBsdfGlossy", "distribution") => {
                Ok(Some(json!(match v.int("custom1") {
                    0 => "BECKMANN",
                    2 => "GGX",
                    3 => "ASHIKHMIN_SHIRLEY",
                    _ => "MULTI_GGX",
                })))
            }
            ("ShaderNodeBsdfGlass", "distribution") => {
                Ok(Some(json!(match v.int("custom1") {
                    0 => "BECKMANN",
                    2 => "GGX",
                    _ => "MULTI_GGX",
                })))
            }
            ("ShaderNodeMapRange", "clamp") => Ok(Some(json!(
                v.follow("storage").is_none_or(|s| s.int("clamp") != 0)
            ))),
            ("ShaderNodeMapRange", "interpolation_type") => {
                let code = v.follow("storage").map_or(0, |s| s.int("interpolation_type"));
                Ok(Some(json!(match code {
                    1 => "STEPPED",
                    2 => "SMOOTHSTEP",
                    3 => "SMOOTHERSTEP",
                    _ => "LINEAR",
                })))
            }
            ("ShaderNodeMapRange", "data_type") => {
                let code = v.follow("storage").map_or(0, |s| s.int("data_type"));
                Ok(Some(json!(if code == 48 {
                    "FLOAT_VECTOR"
                } else {
                    "FLOAT"
                })))
            }
            ("ShaderNodeMath", "operation") => Ok(Some(json!(
                SHADER_MATH_OPS
                    .iter()
                    .find(|&&(_, id)| id == v.int("custom1"))
                    .map_or("ADD", |&(label, _)| label)
            ))),
            ("ShaderNodeMath", "use_clamp") => Ok(Some(json!(v.int("custom2") != 0))),
            ("ShaderNodeVectorMath", "operation") => Ok(Some(json!(
                SHADER_VECTOR_MATH_OPS
                    .iter()
                    .find(|&&(_, id)| id == v.int("custom1"))
                    .map_or("ADD", |&(label, _)| label)
            ))),
            ("ShaderNodeMixRGB", "blend_type") => Ok(Some(json!(
                SHADER_MIX_BLEND_TYPES
                    .iter()
                    .find(|&&(_, id)| id == v.int("custom1"))
                    .map_or("MIX", |&(label, _)| label)
            ))),
            ("ShaderNodeMixRGB", "use_clamp") => Ok(Some(json!(v.int("custom2") & 2 != 0))),
            ("ShaderNodeBsdfHairPrincipled", "model") => {
                let code = v.follow("storage").map_or(0, |s| s.int("model"));
                Ok(Some(json!(if code == 1 { "HUANG" } else { "CHIANG" })))
            }
            ("ShaderNodeBsdfHairPrincipled", "parametrization") => {
                let code = v.follow("storage").map_or(0, |s| s.int("parametrization"));
                Ok(Some(json!(match code {
                    1 => "MELANIN",
                    2 => "ABSORPTION",
                    _ => "COLOR",
                })))
            }
            ("ShaderNodeTexNoise", "noise_dimensions") => {
                let code = v.follow("storage").map_or(3, |s| s.int("dimensions"));
                Ok(Some(json!(match code {
                    1 => "1D",
                    2 => "2D",
                    4 => "4D",
                    _ => "3D",
                })))
            }
            ("ShaderNodeTexNoise", "noise_type") => {
                let code = v.follow("storage").map_or(1, |s| s.int("type"));
                Ok(Some(json!(match code {
                    0 => "MULTIFRACTAL",
                    2 => "HYBRID_MULTIFRACTAL",
                    3 => "RIDGED_MULTIFRACTAL",
                    4 => "HETERO_TERRAIN",
                    _ => "FBM",
                })))
            }
            ("ShaderNodeTexNoise", "normalize") => Ok(Some(json!(
                v.follow("storage").is_none_or(|s| s.int("normalize") != 0)
            ))),
            ("ShaderNodeMix", "data_type") => {
                let code = v.follow("storage").map_or(0, |s| s.int("data_type"));
                Ok(Some(json!(match code {
                    1 => "VECTOR",
                    2 => "RGBA",
                    16 => "ROTATION",
                    _ => "FLOAT",
                })))
            }
            ("ShaderNodeMix", "blend_type") => {
                let code = v.follow("storage").map_or(0, |s| s.int("blend_type"));
                Ok(Some(json!(
                    SHADER_MIX_BLEND_TYPES
                        .iter()
                        .find(|&&(_, id)| id == code)
                        .map_or("MIX", |&(label, _)| label)
                )))
            }
            ("ShaderNodeMix", "factor_mode") => {
                let code = v.follow("storage").map_or(0, |s| s.int("factor_mode"));
                Ok(Some(json!(if code == 1 { "NON_UNIFORM" } else { "UNIFORM" })))
            }
            ("ShaderNodeMix", "clamp_factor") => Ok(Some(json!(
                v.follow("storage").is_none_or(|s| s.int("clamp_factor") != 0)
            ))),
            ("ShaderNodeMix", "clamp_result") => Ok(Some(json!(
                v.follow("storage").is_some_and(|s| s.int("clamp_result") != 0)
            ))),
            ("ShaderNodeNormalMap", "space") => {
                let code = v.follow("storage").map_or(0, |s| s.int("space"));
                Ok(Some(json!(match code {
                    1 => "OBJECT",
                    2 => "WORLD",
                    3 => "BLENDER_OBJECT",
                    4 => "BLENDER_WORLD",
                    _ => "TANGENT",
                })))
            }
            ("ShaderNodeNormalMap", "uv_map") => Ok(Some(json!(
                v.follow("storage").map_or("", |s| s.string("uv_map"))
            ))),
            ("ShaderNodeNormalMap", "convention") => {
                let code = v.follow("storage").map_or(0, |s| s.int("convention"));
                Ok(Some(json!(if code == 1 { "DIRECTX" } else { "OPENGL" })))
            }
            ("ShaderNodeNormalMap", "base") => {
                let code = v.follow("storage").map_or(1, |s| s.int("base"));
                Ok(Some(json!(if code == 0 { "ORIGINAL" } else { "DISPLACED" })))
            }
            ("ShaderNodeBump", "invert") => Ok(Some(json!(v.int("custom1") != 0))),
            ("ShaderNodeMapping", "vector_type") => Ok(Some(json!(match v.int("custom1") {
                1 => "TEXTURE",
                2 => "VECTOR",
                3 => "NORMAL",
                _ => "POINT",
            }))),
            ("ShaderNodeDisplacement" | "ShaderNodeVectorDisplacement", "space") => {
                Ok(Some(json!(match v.int("custom1") {
                    1 => "WORLD",
                    2 => "TANGENT",
                    _ => "OBJECT",
                })))
            }
            ("ShaderNodeSeparateColor" | "ShaderNodeCombineColor", "mode") => {
                let code = v.follow("storage").map_or_else(|| v.int("custom1"), |s| s.int("mode"));
                Ok(Some(json!(match code {
                    1 => "HSV",
                    2 => "HSL",
                    _ => "RGB",
                })))
            }
            ("ShaderNodeClamp", "clamp_type") => Ok(Some(json!(if v.int("custom1") == 1 {
                "RANGE"
            } else {
                "MINMAX"
            }))),
            ("ShaderNodeVectorRotate", "rotation_type") => Ok(Some(json!(match v.int("custom1") {
                1 => "X_AXIS",
                2 => "Y_AXIS",
                3 => "Z_AXIS",
                4 => "EULER_XYZ",
                _ => "AXIS_ANGLE",
            }))),
            ("ShaderNodeVectorRotate", "invert") => Ok(Some(json!(v.int("custom2") != 0))),
            ("ShaderNodeVectorTransform", "vector_type") => {
                let code = v.follow("storage").map_or(0, |s| s.int("type"));
                Ok(Some(json!(match code {
                    1 => "POINT",
                    2 => "NORMAL",
                    _ => "VECTOR",
                })))
            }
            ("ShaderNodeVectorTransform", "convert_from") => {
                let code = v.follow("storage").map_or(0, |s| s.int("convert_from"));
                Ok(Some(json!(match code {
                    1 => "OBJECT",
                    2 => "CAMERA",
                    _ => "WORLD",
                })))
            }
            ("ShaderNodeVectorTransform", "convert_to") => {
                let code = v.follow("storage").map_or(1, |s| s.int("convert_to"));
                Ok(Some(json!(match code {
                    0 => "WORLD",
                    2 => "CAMERA",
                    _ => "OBJECT",
                })))
            }
            ("ShaderNodeTexVoronoi", "voronoi_dimensions") => {
                let code = v.follow("storage").map_or(3, |s| s.int("dimensions"));
                Ok(Some(json!(match code {
                    1 => "1D",
                    2 => "2D",
                    4 => "4D",
                    _ => "3D",
                })))
            }
            ("ShaderNodeTexVoronoi", "feature") => {
                let code = v.follow("storage").map_or(0, |s| s.int("feature"));
                Ok(Some(json!(match code {
                    1 => "F2",
                    2 => "SMOOTH_F1",
                    3 => "DISTANCE_TO_EDGE",
                    4 => "N_SPHERE_RADIUS",
                    _ => "F1",
                })))
            }
            ("ShaderNodeTexVoronoi", "distance") => {
                let code = v.follow("storage").map_or(0, |s| s.int("distance"));
                Ok(Some(json!(match code {
                    1 => "MANHATTAN",
                    2 => "CHEBYCHEV",
                    3 => "MINKOWSKI",
                    _ => "EUCLIDEAN",
                })))
            }
            ("ShaderNodeTexVoronoi", "normalize") => Ok(Some(json!(
                v.follow("storage").is_some_and(|s| s.int("normalize") != 0)
            ))),
            ("ShaderNodeTexWave", "wave_type") => {
                let code = v.follow("storage").map_or(0, |s| s.int("wave_type"));
                Ok(Some(json!(if code == 1 { "RINGS" } else { "BANDS" })))
            }
            ("ShaderNodeTexWave", "bands_direction") => {
                let code = v.follow("storage").map_or(0, |s| s.int("bands_direction"));
                Ok(Some(json!(match code {
                    1 => "Y",
                    2 => "Z",
                    3 => "DIAGONAL",
                    _ => "X",
                })))
            }
            ("ShaderNodeTexWave", "rings_direction") => {
                let code = v.follow("storage").map_or(0, |s| s.int("rings_direction"));
                Ok(Some(json!(match code {
                    1 => "Y",
                    2 => "Z",
                    3 => "SPHERICAL",
                    _ => "X",
                })))
            }
            ("ShaderNodeTexWave", "wave_profile") => {
                let code = v.follow("storage").map_or(0, |s| s.int("wave_profile"));
                Ok(Some(json!(match code {
                    1 => "SAW",
                    2 => "TRI",
                    _ => "SIN",
                })))
            }
            ("ShaderNodeTexGradient", "gradient_type") => {
                let code = v.follow("storage").map_or(0, |s| s.int("gradient_type"));
                Ok(Some(json!(match code {
                    1 => "QUADRATIC",
                    2 => "EASING",
                    3 => "DIAGONAL",
                    4 => "RADIAL",
                    5 => "QUADRATIC_SPHERE",
                    6 => "SPHERICAL",
                    _ => "LINEAR",
                })))
            }
            ("ShaderNodeTexSky", "sky_type") => {
                let code = v.follow("storage").map_or(2, |s| s.int("sky_model"));
                Ok(Some(json!(match code {
                    0 => "PREETHAM",
                    1 => "HOSEK_WILKIE",
                    3 => "MULTIPLE_SCATTERING",
                    _ => "NISHITA",
                })))
            }
            ("ShaderNodeTexSky", "sun_disc") => Ok(Some(json!(
                v.follow("storage").is_none_or(|s| s.int("sun_disc") != 0)
            ))),
            ("ShaderNodeTexSky", "sun_direction") => Ok(Some(json!(
                v.follow("storage").map_or([0.0, 0.0, 1.0], |s| s.floats::<3>("sun_direction"))
            ))),
            (
                "ShaderNodeTexSky",
                "sun_size"
                | "sun_intensity"
                | "sun_elevation"
                | "sun_rotation"
                | "altitude"
                | "air_density"
                | "dust_density"
                | "ozone_density"
                | "turbidity"
                | "ground_albedo",
            ) => Ok(Some(json!(
                v.follow("storage").map_or(0.0, |s| s.float(path))
            ))),
            ("ShaderNodeTexEnvironment", "projection") => {
                let code = v.follow("storage").map_or(0, |s| s.int("projection"));
                Ok(Some(json!(if code == 1 { "MIRROR_BALL" } else { "EQUIRECTANGULAR" })))
            }
            ("ShaderNodeTexEnvironment", "interpolation") => {
                let code = v.follow("storage").map_or(0, |s| s.int("interpolation"));
                Ok(Some(json!(match code {
                    1 => "Closest",
                    2 => "Cubic",
                    3 => "Smart",
                    _ => "Linear",
                })))
            }
            ("ShaderNodeTexBrick", "offset") => Ok(Some(json!(
                v.follow("storage").map_or(0.5, |s| s.float("offset"))
            ))),
            ("ShaderNodeTexBrick", "offset_frequency") => Ok(Some(json!(
                v.follow("storage").map_or(2, |s| s.int("offset_freq"))
            ))),
            ("ShaderNodeTexBrick", "squash") => Ok(Some(json!(
                v.follow("storage").map_or(1.0, |s| s.float("squash"))
            ))),
            ("ShaderNodeTexBrick", "squash_frequency") => Ok(Some(json!(
                v.follow("storage").map_or(2, |s| s.int("squash_freq"))
            ))),
            ("ShaderNodeTexMagic", "turbulence_depth") => Ok(Some(json!(
                v.follow("storage").map_or(2, |s| s.int("depth"))
            ))),
            ("ShaderNodeTexWhiteNoise", "noise_dimensions") => {
                Ok(Some(json!(match v.int("custom1") {
                    1 => "1D",
                    2 => "2D",
                    4 => "4D",
                    _ => "3D",
                })))
            }
            ("ShaderNodeTexGabor", "gabor_type") => {
                let code = v.follow("storage").map_or(0, |s| s.int("type"));
                Ok(Some(json!(if code == 1 { "3D" } else { "2D" })))
            }
            ("ShaderNodeTexIES", "mode") => {
                let code = v.follow("storage").map_or(0, |s| s.int("mode"));
                Ok(Some(json!(if code == 1 { "EXTERNAL" } else { "INTERNAL" })))
            }
            ("ShaderNodeTexIES", "filepath") => Ok(Some(json!(
                v.follow("storage").map_or("", |s| s.string("filepath"))
            ))),
            ("ShaderNodeAmbientOcclusion", "samples") => {
                let n = v.int("custom1");
                Ok(Some(json!(if n == 0 { 16 } else { n })))
            }
            ("ShaderNodeAmbientOcclusion", "inside") => Ok(Some(json!(v.int("custom2") & 1 != 0))),
            ("ShaderNodeAmbientOcclusion", "only_local") => {
                Ok(Some(json!(v.int("custom2") & 2 != 0)))
            }
            ("ShaderNodeBevel", "samples") => {
                let n = v.int("custom1");
                Ok(Some(json!(if n == 0 { 4 } else { n })))
            }
            ("ShaderNodeWireframe", "use_pixel_size") => Ok(Some(json!(v.int("custom1") != 0))),
            ("ShaderNodeSubsurfaceScattering", "falloff") => {
                Ok(Some(json!(match v.int("custom1") {
                    3 => "BURLEY",
                    5 => "RANDOM_WALK_SKIN",
                    _ => "RANDOM_WALK",
                })))
            }
            ("ShaderNodeBsdfMetallic", "fresnel_type") => Ok(Some(json!(if v.int("custom2") == 1 {
                "F82"
            } else {
                "PHYSICAL_CONDUCTOR"
            }))),
            ("ShaderNodeBsdfMetallic", "distribution") => Ok(Some(json!(match v.int("custom1") {
                0 => "BECKMANN",
                2 => "GGX",
                _ => "MULTI_GGX",
            }))),
            ("ShaderNodeBsdfSheen", "distribution") => Ok(Some(json!(if v.int("custom1") == 0 {
                "ASHIKHMIN"
            } else {
                "MICROFIBER"
            }))),
            ("ShaderNodeBsdfToon", "component") => Ok(Some(json!(if v.int("custom1") == 1 {
                "GLOSSY"
            } else {
                "DIFFUSE"
            }))),
            ("ShaderNodeBsdfHair", "component") => Ok(Some(json!(if v.int("custom1") == 1 {
                "Transmission"
            } else {
                "Reflection"
            }))),
            ("ShaderNodeOutputMaterial" | "ShaderNodeOutputWorld" | "ShaderNodeOutputLight" | "ShaderNodeOutputLineStyle", "target") => {
                Ok(Some(json!(match v.int("custom1") {
                    1 => "EEVEE",
                    2 => "CYCLES",
                    _ => "ALL",
                })))
            }
            ("ShaderNodeOutputMaterial" | "ShaderNodeOutputWorld" | "ShaderNodeOutputLight" | "ShaderNodeOutputLineStyle" | "NodeGroupOutput", "is_active_output") => {
                Ok(Some(json!(v.int("flag") & (1 << 6) != 0)))
            }
            _ => Ok(None),
        }
    }

    fn set_node_extra(&mut self, h: Handle, path: &str, value: &Value) -> Result<bool> {
        let v = self.value(h)?;
        let idname = v.string("idname").to_owned();
        let node_key = h.key;
        let owner = h.owner();
        let storage_old = v.ptr("storage");
        match (idname.as_str(), path) {
            (_, "select" | "hide") => {
                let b = value
                    .as_bool()
                    .ok_or_else(|| ShimError::value("expected boolean"))?;
                let bit = if path == "select" { 1 } else { 1 << 3 };
                self.edit(move |e| {
                    let old = e.value(node_key)?.int("flag");
                    e.int(node_key, "flag", if b { old | bit } else { old & !bit })
                })?;
                Ok(true)
            }
            ("ShaderNodeAttribute", "attribute_name") => {
                let s = value
                    .as_str()
                    .ok_or_else(|| ShimError::value("expected string"))?
                    .to_owned();
                if storage_old == 0 {
                    self.set_node_storage(h, "NodeShaderAttribute", &[])?;
                }
                let st_old = self.value(h)?.ptr("storage");
                let sk = Key::data(owner, st_old);
                self.edit(move |e| e.string(sk, "name", &s))?;
                Ok(true)
            }
            ("ShaderNodeAttribute", "attribute_type") => {
                let s = value
                    .as_str()
                    .ok_or_else(|| ShimError::value("expected string"))?;
                let code = match s {
                    "GEOMETRY" => 0,
                    "OBJECT" => 1,
                    "INSTANCER" => 2,
                    "VIEW_LAYER" => 3,
                    "LIGHT" => 4,
                    _ => return Err(ShimError::value(path)),
                };
                if storage_old == 0 {
                    self.set_node_storage(h, "NodeShaderAttribute", &[])?;
                }
                let st_old = self.value(h)?.ptr("storage");
                let sk = Key::data(owner, st_old);
                self.edit(move |e| e.int(sk, "type", code))?;
                Ok(true)
            }
            ("ShaderNodeVertexColor", "layer_name" | "attribute_name") => {
                let s = value
                    .as_str()
                    .ok_or_else(|| ShimError::value("expected string"))?
                    .to_owned();
                if storage_old == 0 {
                    self.set_node_storage(h, "NodeShaderVertexColor", &[])?;
                }
                let st_old = self.value(h)?.ptr("storage");
                let sk = Key::data(owner, st_old);
                self.edit(move |e| e.string(sk, "layer_name", &s))?;
                Ok(true)
            }
            ("ShaderNodeUVMap", "uv_map") => {
                let s = value
                    .as_str()
                    .ok_or_else(|| ShimError::value("expected string"))?
                    .to_owned();
                if storage_old == 0 {
                    self.set_node_storage(h, "NodeShaderUVMap", &[])?;
                }
                let st_old = self.value(h)?.ptr("storage");
                let sk = Key::data(owner, st_old);
                self.edit(move |e| e.string(sk, "uv_map", &s))?;
                Ok(true)
            }
            ("ShaderNodeUVMap", "from_instancer") => {
                let b = value
                    .as_bool()
                    .ok_or_else(|| ShimError::value("expected boolean"))?;
                self.edit(move |e| {
                    let old = e.value(node_key)?.int("custom1");
                    e.int(node_key, "custom1", if b { old | 1 } else { old & !1 })
                })?;
                Ok(true)
            }
            (
                _,
                "texture_mapping.translation"
                | "texture_mapping.rotation"
                | "texture_mapping.scale",
            ) => {
                if storage_old == 0 {
                    return Ok(false);
                }
                let sk = Key::data(owner, storage_old);
                let field = match path {
                    "texture_mapping.translation" => "base.tex_mapping.loc",
                    "texture_mapping.rotation" => "base.tex_mapping.rot",
                    _ => "base.tex_mapping.size",
                };
                if self
                    .value(h)?
                    .follow("storage")
                    .is_none_or(|s| s.field(field).is_none())
                {
                    return Ok(false);
                }
                let vec = vector(value, 3)?;
                self.edit(move |e| e.floats(sk, field, &vec))?;
                Ok(true)
            }
            ("ShaderNodeTexImage", "interpolation" | "extension" | "projection") => {
                let s = value
                    .as_str()
                    .ok_or_else(|| ShimError::value("expected string"))?;
                let (field, code) = match path {
                    "interpolation" => (
                        "interpolation",
                        match s {
                            "Linear" => 0,
                            "Closest" => 1,
                            "Cubic" => 2,
                            "Smart" => 3,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                    "extension" => (
                        "extension",
                        match s {
                            "REPEAT" => 0,
                            "EXTEND" => 1,
                            "CLIP" => 2,
                            "MIRROR" => 3,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                    _ => (
                        "projection",
                        match s {
                            "FLAT" => 0,
                            "BOX" => 1,
                            "SPHERE" => 2,
                            "TUBE" => 3,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                };
                if storage_old == 0 {
                    return Ok(false);
                }
                let sk = Key::data(owner, storage_old);
                self.edit(move |e| e.int(sk, field, code))?;
                Ok(true)
            }
            ("ShaderNodeBsdfPrincipled", "distribution") => {
                let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let code = match s {
                    "GGX" => 2,
                    "MULTI_GGX" => 4,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeBsdfPrincipled", "subsurface_method") => {
                let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let code = match s {
                    "BURLEY" => 3,
                    "RANDOM_WALK" => 6,
                    "RANDOM_WALK_SKIN" => 5,
                    "RANDOM_WALK_LEGACY" => 4,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom2", code))?;
                Ok(true)
            }
            ("ShaderNodeBsdfRefraction", "distribution") => {
                let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let code = match s {
                    "BECKMANN" => 0,
                    "GGX" => 2,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeBsdfAnisotropic" | "ShaderNodeBsdfGlossy", "distribution") => {
                let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let code = match s {
                    "BECKMANN" => 0,
                    "GGX" => 2,
                    "ASHIKHMIN_SHIRLEY" => 3,
                    "MULTI_GGX" => 4,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeBsdfGlass", "distribution") => {
                let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let code = match s {
                    "BECKMANN" => 0,
                    "GGX" => 2,
                    "MULTI_GGX" => 4,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeMapRange", "clamp") => {
                let flag = value.as_bool().ok_or_else(|| ShimError::value(path))?;
                if storage_old == 0 {
                    if self.document().dna().find("NodeMapRange").is_none() {
                        return Ok(false);
                    }
                    self.set_node_storage(
                        h,
                        "NodeMapRange",
                        &[
                            super::StorageField::Int("data_type", 10),
                            super::StorageField::Int("interpolation_type", 0),
                            super::StorageField::Int("clamp", 1),
                        ],
                    )?;
                }
                let st_old = self.value(h)?.ptr("storage");
                let sk = Key::data(owner, st_old);
                self.edit(move |e| e.int(sk, "clamp", i64::from(flag)))?;
                Ok(true)
            }
            ("ShaderNodeMapRange", "interpolation_type") => {
                let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let code = match s {
                    "LINEAR" => 0,
                    "STEPPED" => 1,
                    "SMOOTHSTEP" => 2,
                    "SMOOTHERSTEP" => 3,
                    _ => return Err(ShimError::value(path)),
                };
                if storage_old == 0 {
                    if self.document().dna().find("NodeMapRange").is_none() {
                        return Ok(false);
                    }
                    self.set_node_storage(
                        h,
                        "NodeMapRange",
                        &[
                            super::StorageField::Int("data_type", 10),
                            super::StorageField::Int("interpolation_type", 0),
                            super::StorageField::Int("clamp", 1),
                        ],
                    )?;
                }
                let st_old = self.value(h)?.ptr("storage");
                let sk = Key::data(owner, st_old);
                self.edit(|e| {
                    e.int(sk, "interpolation_type", code)?;
                    super::shader_nodes::update_socket_availability(
                        e, node_key, path, value, Some(("interpolation_type", code)),
                    )?;
                    Ok(())
                })?;
                Ok(true)
            }
            ("ShaderNodeMapRange", "data_type") => {
                let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let code = match s {
                    "FLOAT" => 10,
                    "FLOAT_VECTOR" => 48,
                    _ => return Err(ShimError::value(path)),
                };
                if storage_old == 0 {
                    if self.document().dna().find("NodeMapRange").is_none() {
                        return Ok(false);
                    }
                    self.set_node_storage(
                        h,
                        "NodeMapRange",
                        &[
                            super::StorageField::Int("data_type", 10),
                            super::StorageField::Int("interpolation_type", 0),
                            super::StorageField::Int("clamp", 1),
                        ],
                    )?;
                }
                let st_old = self.value(h)?.ptr("storage");
                let sk = Key::data(owner, st_old);
                self.edit(|e| {
                    e.int(sk, "data_type", code)?;
                    super::shader_nodes::update_socket_availability(
                        e, node_key, path, value, Some(("data_type", code)),
                    )?;
                    Ok(())
                })?;
                Ok(true)
            }
            ("ShaderNodeMath", "operation") => {
                let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let code = SHADER_MATH_OPS
                    .iter()
                    .find(|&&(label, _)| label == s)
                    .map(|&(_, id)| id)
                    .or(match s {
                        "SMOOTHMIN" => Some(38),
                        "SMOOTHMAX" => Some(39),
                        _ => None,
                    })
                    .ok_or_else(|| ShimError::value(path))?;
                self.edit(|e| {
                    e.int(node_key, "custom1", code)?;
                    super::shader_nodes::update_socket_availability(e, node_key, path, value, None)?;
                    Ok(())
                })?;
                Ok(true)
            }
            ("ShaderNodeMath", "use_clamp") => {
                let flag = value.as_bool().ok_or_else(|| ShimError::value(path))?;
                self.edit(move |e| e.int(node_key, "custom2", i64::from(flag)))?;
                Ok(true)
            }
            ("ShaderNodeVectorMath", "operation") => {
                let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let code = SHADER_VECTOR_MATH_OPS
                    .iter()
                    .find(|&&(label, _)| label == s)
                    .map(|&(_, id)| id)
                    .ok_or_else(|| ShimError::value(path))?;
                self.edit(|e| {
                    e.int(node_key, "custom1", code)?;
                    super::shader_nodes::update_socket_availability(e, node_key, path, value, None)?;
                    Ok(())
                })?;
                Ok(true)
            }
            ("ShaderNodeMixRGB", "blend_type") => {
                let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let code = SHADER_MIX_BLEND_TYPES
                    .iter()
                    .find(|&&(label, _)| label == s)
                    .map(|&(_, id)| id)
                    .ok_or_else(|| ShimError::value(path))?;
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeMixRGB", "use_clamp") => {
                let flag = value.as_bool().ok_or_else(|| ShimError::value(path))?;
                self.edit(move |e| {
                    let old = e.value(node_key)?.int("custom2");
                    e.int(node_key, "custom2", if flag { old | 2 } else { old & !2 })
                })?;
                Ok(true)
            }
            ("ShaderNodeBsdfHairPrincipled", "model" | "parametrization") => {
                let label = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let code = match (path, label) {
                    ("model", "CHIANG") | ("parametrization", "COLOR") => 0,
                    ("model", "HUANG") | ("parametrization", "MELANIN") => 1,
                    ("parametrization", "ABSORPTION") => 2,
                    _ => return Err(ShimError::value(path)),
                };
                if storage_old == 0 {
                    if self.document().dna().find("NodeShaderHairPrincipled").is_none() {
                        return Ok(false);
                    }
                    self.set_node_storage(h, "NodeShaderHairPrincipled", &[])?;
                }
                let storage = Key::data(owner, self.value(h)?.ptr("storage"));
                let field = path.to_owned();
                self.edit(move |e| e.int(storage, &field, code))?;
                Ok(true)
            }
            ("ShaderNodeTexNoise", "noise_dimensions" | "noise_type" | "normalize") => {
                let (field, code) = match path {
                    "noise_dimensions" => (
                        "dimensions",
                        match value.as_str().ok_or_else(|| ShimError::value(path))? {
                            "1D" => 1,
                            "2D" => 2,
                            "3D" => 3,
                            "4D" => 4,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                    "noise_type" => (
                        "type",
                        match value.as_str().ok_or_else(|| ShimError::value(path))? {
                            "MULTIFRACTAL" => 0,
                            "FBM" => 1,
                            "HYBRID_MULTIFRACTAL" => 2,
                            "RIDGED_MULTIFRACTAL" => 3,
                            "HETERO_TERRAIN" => 4,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                    _ => (
                        "normalize",
                        i64::from(value.as_bool().ok_or_else(|| ShimError::value(path))?),
                    ),
                };
                if storage_old == 0 {
                    if self.document().dna().find("NodeTexNoise").is_none() {
                        return Ok(false);
                    }
                    self.set_node_storage(
                        h,
                        "NodeTexNoise",
                        &[
                            super::StorageField::Int("dimensions", 3),
                            super::StorageField::Int("type", 1),
                            super::StorageField::Int("normalize", 1),
                        ],
                    )?;
                }
                let st_old = self.value(h)?.ptr("storage");
                let sk = Key::data(owner, st_old);
                self.edit(move |e| e.int(sk, field, code))?;
                Ok(true)
            }
            (
                "ShaderNodeMix",
                "data_type" | "blend_type" | "factor_mode" | "clamp_factor" | "clamp_result",
            ) => {
                if storage_old == 0 && self.document().dna().find("NodeShaderMix").is_some() {
                    self.set_node_storage(
                        h,
                        "NodeShaderMix",
                        &[
                            super::StorageField::Int("data_type", 0),
                            super::StorageField::Int("factor_mode", 0),
                            super::StorageField::Int("clamp_factor", 1),
                            super::StorageField::Int("clamp_result", 0),
                            super::StorageField::Int("blend_type", 0),
                        ],
                    )?;
                }
                let st_old = self.value(h)?.ptr("storage");
                if st_old == 0 {
                    return Ok(false);
                }
                let sk = Key::data(owner, st_old);
                let (field, code) = match path {
                    "data_type" => (
                        "data_type",
                        match value.as_str().ok_or_else(|| ShimError::value(path))? {
                            "FLOAT" => 0,
                            "VECTOR" => 1,
                            "RGBA" => 2,
                            "ROTATION" => 16,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                    "blend_type" => {
                        let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                        let code = SHADER_MIX_BLEND_TYPES
                            .iter()
                            .find(|&&(label, _)| label == s)
                            .map(|&(_, id)| id)
                            .ok_or_else(|| ShimError::value(path))?;
                        ("blend_type", code)
                    }
                    "factor_mode" => (
                        "factor_mode",
                        match value.as_str().ok_or_else(|| ShimError::value(path))? {
                            "UNIFORM" => 0,
                            "NON_UNIFORM" => 1,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                    "clamp_factor" => (
                        "clamp_factor",
                        i64::from(value.as_bool().ok_or_else(|| ShimError::value(path))?),
                    ),
                    _ => (
                        "clamp_result",
                        i64::from(value.as_bool().ok_or_else(|| ShimError::value(path))?),
                    ),
                };
                self.edit(|e| {
                    e.int(sk, field, code)?;
                    super::shader_nodes::update_socket_availability(
                        e, node_key, path, value, Some((field, code)),
                    )?;
                    Ok(())
                })?;
                Ok(true)
            }
            ("ShaderNodeNormalMap", "space" | "uv_map" | "convention" | "base") => {
                if storage_old == 0 && self.document().dna().find("NodeShaderNormalMap").is_some() {
                    self.set_node_storage(
                        h,
                        "NodeShaderNormalMap",
                        &[super::StorageField::Int("space", 0)],
                    )?;
                }
                let st_old = self.value(h)?.ptr("storage");
                if st_old == 0 {
                    return Ok(false);
                }
                let sk = Key::data(owner, st_old);
                if path == "uv_map" {
                    let s = value
                        .as_str()
                        .ok_or_else(|| ShimError::value("expected string"))?
                        .to_owned();
                    self.edit(move |e| e.string(sk, "uv_map", &s))?;
                } else {
                    let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                    let (field, code) = match path {
                        "space" => (
                            "space",
                            match s {
                                "TANGENT" => 0,
                                "OBJECT" => 1,
                                "WORLD" => 2,
                                "BLENDER_OBJECT" => 3,
                                "BLENDER_WORLD" => 4,
                                _ => return Err(ShimError::value(path)),
                            },
                        ),
                        "convention" => (
                            "convention",
                            match s {
                                "OPENGL" => 0,
                                "DIRECTX" => 1,
                                _ => return Err(ShimError::value(path)),
                            },
                        ),
                        _ => (
                            "base",
                            match s {
                                "ORIGINAL" => 0,
                                "DISPLACED" => 1,
                                _ => return Err(ShimError::value(path)),
                            },
                        ),
                    };
                    self.edit(move |e| e.int(sk, field, code))?;
                }
                Ok(true)
            }
            ("ShaderNodeBump", "invert") => {
                let flag = value.as_bool().ok_or_else(|| ShimError::value(path))?;
                self.edit(move |e| e.int(node_key, "custom1", i64::from(flag)))?;
                Ok(true)
            }
            ("ShaderNodeMapping", "vector_type") => {
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "POINT" => 0,
                    "TEXTURE" => 1,
                    "VECTOR" => 2,
                    "NORMAL" => 3,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeDisplacement" | "ShaderNodeVectorDisplacement", "space") => {
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "OBJECT" => 0,
                    "WORLD" => 1,
                    "TANGENT" => 2,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeSeparateColor" | "ShaderNodeCombineColor", "mode") => {
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "RGB" => 0,
                    "HSV" => 1,
                    "HSL" => 2,
                    _ => return Err(ShimError::value(path)),
                };
                if storage_old == 0 && self.document().dna().find("NodeCombSepColor").is_some() {
                    self.set_node_storage(
                        h,
                        "NodeCombSepColor",
                        &[super::StorageField::Int("mode", code)],
                    )?;
                }
                let st_old = self.value(h)?.ptr("storage");
                self.edit(move |e| {
                    e.int(node_key, "custom1", code)?;
                    if st_old != 0 {
                        e.int(Key::data(owner, st_old), "mode", code)?;
                    }
                    Ok(())
                })?;
                Ok(true)
            }
            ("ShaderNodeClamp", "clamp_type") => {
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "MINMAX" => 0,
                    "RANGE" => 1,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeVectorRotate", "rotation_type") => {
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "AXIS_ANGLE" => 0,
                    "X_AXIS" => 1,
                    "Y_AXIS" => 2,
                    "Z_AXIS" => 3,
                    "EULER_XYZ" => 4,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeVectorRotate", "invert") => {
                let flag = value.as_bool().ok_or_else(|| ShimError::value(path))?;
                self.edit(move |e| e.int(node_key, "custom2", i64::from(flag)))?;
                Ok(true)
            }
            ("ShaderNodeVectorTransform", "vector_type" | "convert_from" | "convert_to") => {
                if storage_old == 0
                    && self.document().dna().find("NodeShaderVectTransform").is_some()
                {
                    self.set_node_storage(
                        h,
                        "NodeShaderVectTransform",
                        &[
                            super::StorageField::Int("type", 0),
                            super::StorageField::Int("convert_from", 0),
                            super::StorageField::Int("convert_to", 1),
                        ],
                    )?;
                }
                let st_old = self.value(h)?.ptr("storage");
                if st_old == 0 {
                    return Ok(false);
                }
                let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let (field, code) = match path {
                    "vector_type" => (
                        "type",
                        match s {
                            "VECTOR" => 0,
                            "POINT" => 1,
                            "NORMAL" => 2,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                    _ => (
                        path,
                        match s {
                            "WORLD" => 0,
                            "OBJECT" => 1,
                            "CAMERA" => 2,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                };
                let sk = Key::data(owner, st_old);
                self.edit(move |e| e.int(sk, field, code))?;
                Ok(true)
            }
            ("ShaderNodeTexVoronoi", "voronoi_dimensions" | "feature" | "distance" | "normalize") => {
                if storage_old == 0 && self.document().dna().find("NodeTexVoronoi").is_some() {
                    self.set_node_storage(
                        h,
                        "NodeTexVoronoi",
                        &[
                            super::StorageField::Int("dimensions", 3),
                            super::StorageField::Int("feature", 0),
                            super::StorageField::Int("distance", 0),
                            super::StorageField::Int("normalize", 0),
                        ],
                    )?;
                }
                let st_old = self.value(h)?.ptr("storage");
                if st_old == 0 {
                    return Ok(false);
                }
                let (field, code) = match path {
                    "voronoi_dimensions" => (
                        "dimensions",
                        match value.as_str().ok_or_else(|| ShimError::value(path))? {
                            "1D" => 1,
                            "2D" => 2,
                            "3D" => 3,
                            "4D" => 4,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                    "feature" => (
                        "feature",
                        match value.as_str().ok_or_else(|| ShimError::value(path))? {
                            "F1" => 0,
                            "F2" => 1,
                            "SMOOTH_F1" => 2,
                            "DISTANCE_TO_EDGE" => 3,
                            "N_SPHERE_RADIUS" => 4,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                    "distance" => (
                        "distance",
                        match value.as_str().ok_or_else(|| ShimError::value(path))? {
                            "EUCLIDEAN" => 0,
                            "MANHATTAN" => 1,
                            "CHEBYCHEV" => 2,
                            "MINKOWSKI" => 3,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                    _ => (
                        "normalize",
                        i64::from(value.as_bool().ok_or_else(|| ShimError::value(path))?),
                    ),
                };
                let sk = Key::data(owner, st_old);
                self.edit(|e| {
                    e.int(sk, field, code)?;
                    super::shader_nodes::update_socket_availability(
                        e, node_key, path, value, Some((field, code)),
                    )?;
                    Ok(())
                })?;
                Ok(true)
            }
            (
                "ShaderNodeTexWave",
                "wave_type" | "bands_direction" | "rings_direction" | "wave_profile",
            ) => {
                if storage_old == 0 && self.document().dna().find("NodeTexWave").is_some() {
                    self.set_node_storage(h, "NodeTexWave", &[])?;
                }
                let st_old = self.value(h)?.ptr("storage");
                if st_old == 0 {
                    return Ok(false);
                }
                let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let code = match path {
                    "wave_type" => match s {
                        "BANDS" => 0,
                        "RINGS" => 1,
                        _ => return Err(ShimError::value(path)),
                    },
                    "bands_direction" => match s {
                        "X" => 0,
                        "Y" => 1,
                        "Z" => 2,
                        "DIAGONAL" => 3,
                        _ => return Err(ShimError::value(path)),
                    },
                    "rings_direction" => match s {
                        "X" => 0,
                        "Y" => 1,
                        "Z" => 2,
                        "SPHERICAL" => 3,
                        _ => return Err(ShimError::value(path)),
                    },
                    _ => match s {
                        "SIN" => 0,
                        "SAW" => 1,
                        "TRI" => 2,
                        _ => return Err(ShimError::value(path)),
                    },
                };
                let sk = Key::data(owner, st_old);
                let field = path.to_owned();
                self.edit(move |e| e.int(sk, &field, code))?;
                Ok(true)
            }
            ("ShaderNodeTexGradient", "gradient_type") => {
                if storage_old == 0 && self.document().dna().find("NodeTexGradient").is_some() {
                    self.set_node_storage(h, "NodeTexGradient", &[])?;
                }
                let st_old = self.value(h)?.ptr("storage");
                if st_old == 0 {
                    return Ok(false);
                }
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "LINEAR" => 0,
                    "QUADRATIC" => 1,
                    "EASING" => 2,
                    "DIAGONAL" => 3,
                    "RADIAL" => 4,
                    "QUADRATIC_SPHERE" => 5,
                    "SPHERICAL" => 6,
                    _ => return Err(ShimError::value(path)),
                };
                let sk = Key::data(owner, st_old);
                self.edit(move |e| e.int(sk, "gradient_type", code))?;
                Ok(true)
            }
            (
                "ShaderNodeTexSky",
                "sky_type"
                | "sun_disc"
                | "sun_direction"
                | "sun_size"
                | "sun_intensity"
                | "sun_elevation"
                | "sun_rotation"
                | "altitude"
                | "air_density"
                | "dust_density"
                | "ozone_density"
                | "turbidity"
                | "ground_albedo",
            ) => {
                if storage_old == 0 && self.document().dna().find("NodeTexSky").is_some() {
                    self.set_node_storage(
                        h,
                        "NodeTexSky",
                        &[
                            super::StorageField::Int("sky_model", 2),
                            super::StorageField::Int("sun_disc", 1),
                        ],
                    )?;
                }
                let st_old = self.value(h)?.ptr("storage");
                if st_old == 0 {
                    return Ok(false);
                }
                let sk = Key::data(owner, st_old);
                match path {
                    "sky_type" => {
                        let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                            "PREETHAM" => 0,
                            "HOSEK_WILKIE" => 1,
                            "NISHITA" | "SINGLE_SCATTERING" => 2,
                            "MULTIPLE_SCATTERING" => 3,
                            _ => return Err(ShimError::value(path)),
                        };
                        self.edit(move |e| e.int(sk, "sky_model", code))?;
                    }
                    "sun_disc" => {
                        let flag = value.as_bool().ok_or_else(|| ShimError::value(path))?;
                        self.edit(move |e| e.int(sk, "sun_disc", i64::from(flag)))?;
                    }
                    "sun_direction" => {
                        let vec = vector(value, 3)?;
                        self.edit(move |e| e.floats(sk, "sun_direction", &vec))?;
                    }
                    _ => {
                        let f = number(value)? as f32;
                        let field = path.to_owned();
                        self.edit(move |e| e.floats(sk, &field, &[f]))?;
                    }
                }
                Ok(true)
            }
            ("ShaderNodeTexEnvironment", "projection" | "interpolation") => {
                if storage_old == 0 && self.document().dna().find("NodeTexEnvironment").is_some() {
                    self.set_node_storage(h, "NodeTexEnvironment", &[])?;
                }
                let st_old = self.value(h)?.ptr("storage");
                if st_old == 0 {
                    return Ok(false);
                }
                let s = value.as_str().ok_or_else(|| ShimError::value(path))?;
                let (field, code) = match path {
                    "projection" => (
                        "projection",
                        match s {
                            "EQUIRECTANGULAR" => 0,
                            "MIRROR_BALL" => 1,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                    _ => (
                        "interpolation",
                        match s {
                            "Linear" => 0,
                            "Closest" => 1,
                            "Cubic" => 2,
                            "Smart" => 3,
                            _ => return Err(ShimError::value(path)),
                        },
                    ),
                };
                let sk = Key::data(owner, st_old);
                self.edit(move |e| e.int(sk, field, code))?;
                Ok(true)
            }
            ("ShaderNodeTexBrick", "offset" | "offset_frequency" | "squash" | "squash_frequency") => {
                if storage_old == 0 && self.document().dna().find("NodeTexBrick").is_some() {
                    self.set_node_storage(
                        h,
                        "NodeTexBrick",
                        &[
                            super::StorageField::Floats("offset", &[0.5]),
                            super::StorageField::Int("offset_freq", 2),
                            super::StorageField::Floats("squash", &[1.0]),
                            super::StorageField::Int("squash_freq", 2),
                        ],
                    )?;
                }
                let st_old = self.value(h)?.ptr("storage");
                if st_old == 0 {
                    return Ok(false);
                }
                let sk = Key::data(owner, st_old);
                match path {
                    "offset" | "squash" => {
                        let f = number(value)? as f32;
                        let field = path.to_owned();
                        self.edit(move |e| e.floats(sk, &field, &[f]))?;
                    }
                    "offset_frequency" => {
                        let n = value.as_i64().ok_or_else(|| ShimError::value(path))?;
                        self.edit(move |e| e.int(sk, "offset_freq", n))?;
                    }
                    _ => {
                        let n = value.as_i64().ok_or_else(|| ShimError::value(path))?;
                        self.edit(move |e| e.int(sk, "squash_freq", n))?;
                    }
                }
                Ok(true)
            }
            ("ShaderNodeTexMagic", "turbulence_depth") => {
                if storage_old == 0 && self.document().dna().find("NodeTexMagic").is_some() {
                    self.set_node_storage(
                        h,
                        "NodeTexMagic",
                        &[super::StorageField::Int("depth", 2)],
                    )?;
                }
                let st_old = self.value(h)?.ptr("storage");
                if st_old == 0 {
                    return Ok(false);
                }
                let n = value.as_i64().ok_or_else(|| ShimError::value(path))?;
                let sk = Key::data(owner, st_old);
                self.edit(move |e| e.int(sk, "depth", n))?;
                Ok(true)
            }
            ("ShaderNodeTexWhiteNoise", "noise_dimensions") => {
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "1D" => 1,
                    "2D" => 2,
                    "3D" => 3,
                    "4D" => 4,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(|e| {
                    e.int(node_key, "custom1", code)?;
                    super::shader_nodes::update_socket_availability(
                        e, node_key, path, value, Some(("custom1", code)),
                    )?;
                    Ok(())
                })?;
                Ok(true)
            }
            ("ShaderNodeTexGabor", "gabor_type") => {
                if storage_old == 0 && self.document().dna().find("NodeTexGabor").is_some() {
                    self.set_node_storage(h, "NodeTexGabor", &[])?;
                }
                let st_old = self.value(h)?.ptr("storage");
                if st_old == 0 {
                    return Ok(false);
                }
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "2D" => 0,
                    "3D" => 1,
                    _ => return Err(ShimError::value(path)),
                };
                let sk = Key::data(owner, st_old);
                self.edit(|e| {
                    e.int(sk, "type", code)?;
                    super::shader_nodes::update_socket_availability(
                        e, node_key, path, value, Some(("type", code)),
                    )?;
                    Ok(())
                })?;
                Ok(true)
            }
            ("ShaderNodeTexIES", "mode" | "filepath") => {
                if storage_old == 0 && self.document().dna().find("NodeShaderTexIES").is_some() {
                    self.set_node_storage(h, "NodeShaderTexIES", &[])?;
                }
                let st_old = self.value(h)?.ptr("storage");
                if st_old == 0 {
                    return Ok(false);
                }
                let sk = Key::data(owner, st_old);
                if path == "filepath" {
                    let s = value.as_str().ok_or_else(|| ShimError::value(path))?.to_owned();
                    self.edit(move |e| e.string(sk, "filepath", &s))?;
                } else {
                    let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                        "INTERNAL" => 0,
                        "EXTERNAL" => 1,
                        _ => return Err(ShimError::value(path)),
                    };
                    self.edit(move |e| e.int(sk, "mode", code))?;
                }
                Ok(true)
            }
            ("ShaderNodeAmbientOcclusion", "samples") => {
                let n = value.as_i64().ok_or_else(|| ShimError::value(path))?;
                self.edit(move |e| e.int(node_key, "custom1", n.clamp(1, 128)))?;
                Ok(true)
            }
            ("ShaderNodeAmbientOcclusion", "inside" | "only_local") => {
                let flag = value.as_bool().ok_or_else(|| ShimError::value(path))?;
                let bit = if path == "inside" { 1 } else { 2 };
                self.edit(move |e| {
                    let old = e.value(node_key)?.int("custom2");
                    e.int(node_key, "custom2", if flag { old | bit } else { old & !bit })
                })?;
                Ok(true)
            }
            ("ShaderNodeBevel", "samples") => {
                let n = value.as_i64().ok_or_else(|| ShimError::value(path))?;
                self.edit(move |e| e.int(node_key, "custom1", n.clamp(2, 16)))?;
                Ok(true)
            }
            ("ShaderNodeWireframe", "use_pixel_size") => {
                let flag = value.as_bool().ok_or_else(|| ShimError::value(path))?;
                self.edit(move |e| e.int(node_key, "custom1", i64::from(flag)))?;
                Ok(true)
            }
            ("ShaderNodeSubsurfaceScattering", "falloff") => {
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "BURLEY" => 3,
                    "RANDOM_WALK" => 6,
                    "RANDOM_WALK_SKIN" => 5,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeBsdfMetallic", "distribution") => {
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "BECKMANN" => 0,
                    "GGX" => 2,
                    "MULTI_GGX" => 4,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeBsdfMetallic", "fresnel_type") => {
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "PHYSICAL_CONDUCTOR" => 0,
                    "F82" => 1,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom2", code))?;
                Ok(true)
            }
            ("ShaderNodeBsdfSheen", "distribution") => {
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "ASHIKHMIN" => 0,
                    "MICROFIBER" => 1,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeBsdfToon", "component") => {
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "DIFFUSE" => 0,
                    "GLOSSY" => 1,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeBsdfHair", "component") => {
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "Reflection" => 0,
                    "Transmission" => 1,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeOutputMaterial" | "ShaderNodeOutputWorld" | "ShaderNodeOutputLight" | "ShaderNodeOutputLineStyle", "target") => {
                let code = match value.as_str().ok_or_else(|| ShimError::value(path))? {
                    "ALL" => 0,
                    "EEVEE" => 1,
                    "CYCLES" => 2,
                    _ => return Err(ShimError::value(path)),
                };
                self.edit(move |e| e.int(node_key, "custom1", code))?;
                Ok(true)
            }
            ("ShaderNodeOutputMaterial" | "ShaderNodeOutputWorld" | "ShaderNodeOutputLight" | "ShaderNodeOutputLineStyle" | "NodeGroupOutput", "is_active_output") => {
                let flag = value.as_bool().ok_or_else(|| ShimError::value(path))?;
                // A tree has one active output of each type and target.
                let mut others = Vec::new();
                if flag {
                    for step in ["prev", "next"] {
                        let mut at = v.follow(step);
                        while let Some(node) = at {
                            if node.string("idname") == v.string("idname")
                                && (idname == "ShaderNodeOutputLineStyle" || node.int("custom1") == v.int("custom1"))
                                && node.int("flag") & (1 << 6) != 0
                            {
                                others.push(Key::data(node_key.owner, node.old()));
                            }
                            at = node.follow(step);
                        }
                    }
                }
                self.edit(move |e| {
                    for other in others {
                        let old = e.value(other)?.int("flag");
                        e.int(other, "flag", old & !(1 << 6))?;
                    }
                    let old = e.value(node_key)?.int("flag");
                    e.int(
                        node_key,
                        "flag",
                        if flag { old | (1 << 6) } else { old & !(1 << 6) },
                    )
                })?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{RNA_DRIVEN, RNA_READ_ONLY, ResetSpec};

    fn factory() -> Result<NativeEngine> {
        NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()?,
        )
    }

    /// A scene Blender 5.3 saved, with a material: the renderer's profile of the scene is
    /// recorded when a material is lowered.
    fn saved_by_blender() -> Result<NativeEngine> {
        let mut engine =
            NativeEngine::from_bytes(include_bytes!("../../../ba-blend/tests/cloth.blend"))?;
        engine.create(Kind::Material, "Paint")?;
        Ok(engine)
    }

    /// The Cycles numbers the renderer takes from the evaluated scene: bounces first, the
    /// film exposure tenth.
    fn render_profile(engine: &NativeEngine) -> Vec<String> {
        let scene = crate::scene::rebuild(&engine.snapshot()).unwrap();
        let line = scene
            .provenance
            .lines()
            .find_map(|line| line.strip_prefix("cycles-v1 "))
            .unwrap_or_else(|| panic!("no profile in {:?}", scene.provenance));
        line.split(' ').map(str::to_owned).collect()
    }

    fn system_cycles(engine: &NativeEngine) -> Vec<(String, i64, u64)> {
        let scene = engine.active_scene().unwrap();
        system_group(engine.value(scene).unwrap(), "cycles")
            .map(|group| {
                assert_eq!(group.int("len") as usize, group.list("data.group").count());
                group
                    .list("data.group")
                    .map(|p| (p.string("name").to_owned(), p.int("type"), p.old()))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn cycles_settings_of_a_blender_5_file_reach_the_renderer() -> Result<()> {
        let mut engine = saved_by_blender()?;
        let scene = engine.active_scene()?;
        // Blender 5 keeps the add-on's settings in the scene's system properties.
        let before = system_cycles(&engine);
        assert_eq!(before.len(), 1);
        assert_eq!((before[0].0.as_str(), before[0].1), ("sampling_pattern", 1));
        let custom = engine.idprop_keys(scene)?;
        assert!(!custom.iter().any(|key| key == "cycles"));
        let profile = render_profile(&engine);
        assert_eq!((profile[0].as_str(), profile[9].as_str()), ("12", "1"));

        engine.set_json(scene, "cycles.max_bounces", json!(3))?;
        engine.set_json(scene, "cycles.film_exposure", json!(2.5))?;
        engine.set_json(scene, "cycles.samples", json!(64))?;
        engine.set_json(scene, "cycles.use_denoising", json!(false))?;
        engine.set_json(scene, "cycles.device", json!("GPU"))?;
        engine.set_json(scene, "cycles.sampling_pattern", json!(2))?;
        let before_seed = crate::scene::rebuild(&engine.snapshot())?.render.seed;
        assert_eq!(before_seed,0);
        let seed = 2_147_483_646_u32;
        engine.set_json(scene, "cycles.seed", json!(seed))?;
        for engine in [&engine, &NativeEngine::from_bytes(engine.exact_save())?] {
            let scene = engine.active_scene()?;
            let profile = render_profile(engine);
            assert_eq!((profile[0].as_str(), profile[9].as_str()), ("3", "2.5"));
            assert_eq!(engine.get_json(scene, "cycles.max_bounces")?, json!(3));
            assert_eq!(engine.get_json(scene, "cycles.film_exposure")?, json!(2.5));
            assert_eq!(engine.get_json(scene, "cycles.samples")?, json!(64));
            assert_eq!(
                engine.get_json(scene, "cycles.use_denoising")?,
                json!(false)
            );
            assert_eq!(engine.get_json(scene, "cycles.device")?, json!("GPU"));
            assert_eq!(
                engine.get_json(scene, "cycles.sampling_pattern")?,
                json!("BLUE_NOISE")
            );
            assert_eq!(crate::scene::rebuild(&engine.snapshot())?.render.seed, seed);
            assert_eq!(
                engine.scene_cycles_setting(scene, "use_animated_seed")?,
                None,
                "a setting never stored"
            );
            // Nothing was written among the custom properties.
            assert_eq!(engine.idprop_keys(scene)?, custom);
        }
        // The existing member stays in place; registered floats use Blender's
        // single-precision tag whether or not the assigned number is whole.
        let after = system_cycles(&engine);
        assert_eq!(after[0], ("sampling_pattern".to_owned(), 1, before[0].2));
        let stored: Vec<_> = after.iter().map(|m| (m.0.as_str(), m.1)).collect();
        assert_eq!(
            stored[1..],
            [
                ("max_bounces", 1),
                ("film_exposure", IDP_FLOAT),
                ("samples", 1),
                ("use_denoising", 1),
                ("device", 1),
                ("seed", 1)
            ]
        );
        engine.set_json(scene, "cycles.film_exposure", json!(4))?;
        assert_eq!(system_cycles(&engine)[2].1, IDP_FLOAT);
        assert_eq!(engine.get_json(scene, "cycles.film_exposure")?, json!(4.0));
        assert_eq!(render_profile(&engine)[9], "4");
        Ok(())
    }

    #[test]
    fn a_cycles_setting_is_a_number_a_boolean_or_a_string_in_the_system_group() -> Result<()> {
        let mut engine = saved_by_blender()?;
        let scene = engine.active_scene()?;
        engine.set_json(scene, "cycles.note", json!("draft"))?;
        engine.set_json(scene, "cycles.flag", json!(true))?;
        assert_eq!(engine.get_json(scene, "cycles.note")?, json!("draft"));
        assert_eq!(engine.get_json(scene, "cycles.flag")?, json!(1));
        let members = system_cycles(&engine);
        assert_eq!((members[1].1, members[2].1), (0, 10));
        let text = engine
            .value(scene)
            .map(|id| group_member(system_group(id, "cycles").unwrap(), "note").unwrap())?
            .ptr("data.pointer");
        assert!(engine.value(scene)?.block(text).is_some());
        // Set to a number, the member is that number and its text is gone.
        engine.set_json(scene, "cycles.note", json!(7))?;
        assert_eq!(engine.get_json(scene, "cycles.note")?, json!(7));
        assert_eq!(system_cycles(&engine)[1].1, 1);
        assert!(engine.value(scene)?.block(text).is_none());
        // A boolean stays one.
        engine.set_json(scene, "cycles.flag", json!(0))?;
        assert_eq!(system_cycles(&engine)[2].1, 10);
        let before = engine.exact_save().to_vec();
        for refused in [json!([1, 2]), json!({"a": 1}), json!(null)] {
            assert!(engine.set_json(scene, "cycles.note", refused).is_err());
            assert_eq!(engine.exact_save(), before);
        }
        let long = format!("cycles.{}", "n".repeat(64));
        assert!(engine.set_json(scene, &long, json!(1)).is_err());
        assert_eq!(engine.exact_save(), before);
        Ok(())
    }

    #[test]
    fn a_copy_of_the_cycles_group_among_custom_properties_is_kept_in_step() -> Result<()> {
        let mut engine = saved_by_blender()?;
        let scene = engine.active_scene()?;
        // What a file from before the settings moved still carries.
        engine.idprop_set(scene, "cycles", json!({"max_bounces": 9, "samples": 7}))?;
        // The renderer and the getter read the system group, which holds neither.
        assert_eq!(render_profile(&engine)[0], "12");
        assert_eq!(engine.get_json(scene, "cycles.samples")?, json!(4096));
        engine.set_json(scene, "cycles.max_bounces", json!(3))?;
        assert_eq!(render_profile(&engine)[0], "3");
        assert_eq!(engine.get_json(scene, "cycles.max_bounces")?, json!(3));
        assert_eq!(
            engine.idprop_get(scene, "cycles")?,
            json!({"max_bounces": 3, "samples": 7})
        );
        // A value neither place can hold changes neither.
        let before = engine.exact_save().to_vec();
        assert!(
            engine
                .set_json(scene, "cycles.max_bounces", json!([1]))
                .is_err()
        );
        assert_eq!(engine.exact_save(), before);
        Ok(())
    }

    #[test]
    fn cycles_settings_author_system_properties_on_first_write() -> Result<()> {
        let mut engine = factory()?;
        let scene = engine.active_scene()?;
        assert!(system_cycles(&engine).is_empty());
        assert_eq!(render_profile(&engine)[0], "12");
        engine.set_json(scene, "cycles.samples", json!(32))?;
        engine.set_json(scene, "cycles.max_bounces", json!(5))?;
        let engine = NativeEngine::from_bytes(engine.exact_save())?;
        let scene = engine.active_scene()?;
        assert!(!engine.idprop_keys(scene)?.iter().any(|key| key == "cycles"));
        assert_eq!(system_cycles(&engine).len(), 2);
        assert_eq!(engine.get_json(scene, "cycles.samples")?, json!(32));
        assert_eq!(
            engine.scene_cycles_setting(scene, "max_bounces")?,
            Some(json!(5))
        );
        assert_eq!(render_profile(&engine)[0], "5");
        Ok(())
    }

    fn set_curve_path(
        engine: &mut NativeEngine,
        owner: u64,
        curve: Handle,
        path: &str,
        array_index: i32,
    ) -> Result<()> {
        let mut raw = path.as_bytes().to_vec();
        raw.push(0);
        let curve_old = curve.old();
        engine.edit(move |e| {
            let curve_key = Key::data(owner, curve_old);
            let old_path = e.value(curve_key)?.ptr("rna_path");
            let key = e.raw(owner, &raw)?;
            e.ptr(curve_key, "rna_path", key.old)?;
            e.int(curve_key, "array_index", i64::from(array_index))?;
            if old_path != 0 && old_path != key.old {
                let _ = e.delete(Key::data(owner, old_path));
            }
            Ok(())
        })
    }

    fn attach_tree_driver(
        engine: &mut NativeEngine,
        material: Handle,
        tree: Handle,
        path: &str,
    ) -> Result<()> {
        let owner = material.old();
        let mut raw = path.as_bytes().to_vec();
        raw.push(0);
        let tree_old = tree.old();
        engine.edit(move |e| {
            let tree_key = Key::data(owner, tree_old);
            let adt = e.add(owner, "AnimData", 1)?;
            e.ptr(tree_key, "adt", adt.old)?;
            let curve = e.add(owner, "FCurve", 1)?;
            let path_key = e.raw(owner, &raw)?;
            e.ptr(curve, "rna_path", path_key.old)?;
            e.int(curve, "array_index", 0)?;
            e.int(curve, "flag", 0)?;
            e.push(adt, "drivers", curve)?;
            Ok(())
        })
    }

    #[test]
    fn bone_rest_fields_reject_writes_as_read_only() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let arm = engine.create(Kind::Armature, "Rig")?;
        let bone = engine.create_bone(arm, "Root", [0., 0., 0.], [0., 0., 1.], None)?;
        let head = engine.get_json(bone, "head")?;
        assert_eq!(
            engine
                .set_json(bone, "head", json!([1.0, 0.0, 0.0]))
                .unwrap_err()
                .kind,
            RNA_READ_ONLY
        );
        assert_eq!(
            engine
                .set_json(bone, "tail", json!([0.0, 0.0, 2.0]))
                .unwrap_err()
                .kind,
            RNA_READ_ONLY
        );
        assert_eq!(
            engine.set_json(bone, "roll", json!(0.5)).unwrap_err().kind,
            RNA_READ_ONLY
        );
        assert_eq!(
            engine
                .set_vec(bone, "head", &[1., 0., 0.])
                .unwrap_err()
                .kind,
            RNA_READ_ONLY
        );
        assert_eq!(engine.get_json(bone, "head")?, head);
        Ok(())
    }

    #[test]
    fn object_local_matrices_follow_the_parent() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let parent = engine.create(Kind::Object, "Parent")?;
        let child = engine.create(Kind::Object, "Child")?;
        // Blender evaluates world matrices only for objects in the view layer.
        let scene = engine.active_scene()?;
        let master = engine
            .ptr(scene, "master_collection")?
            .ok_or_else(|| ShimError::missing("master collection"))?;
        engine.link_object(master, parent)?;
        engine.link_object(master, child)?;
        engine.set_vec(parent, "location", &[1.0, 2.0, 3.0])?;
        engine.set_vec(child, "location", &[3.0, 0.0, 0.0])?;
        engine.set_vec(child, "delta_location", &[2.0, 0.0, 0.0])?;
        engine.set_ptr(child, "parent", Some(parent))?;
        let inverse = Mat4::from_translation(Vec3::new(-1.0, 0.0, 0.0));
        engine.set_json(child, "matrix_parent_inverse", json!(inverse.to_cols_array()))?;
        let at = |engine: &NativeEngine, path: &str| -> Result<Vec3> {
            Ok(parse_flat_matrix(&engine.get_json(child, path)?)?.w_axis.truncate())
        };
        assert_eq!(at(&engine, "matrix_basis")?, Vec3::new(5.0, 0.0, 0.0));
        assert_eq!(at(&engine, "matrix_local")?, Vec3::new(4.0, 0.0, 0.0));
        assert_eq!(at(&engine, "matrix_world")?, Vec3::new(5.0, 2.0, 3.0));
        for path in ["matrix_basis", "matrix_local", "matrix_world"] {
            let value = engine.get_json(child, path)?;
            engine.set_vec(child, "location", &[9.0, 9.0, 9.0])?;
            engine.set_json(child, path, value)?;
            assert_eq!(at(&engine, "matrix_basis")?, Vec3::new(5.0, 0.0, 0.0), "{path}");
            assert_eq!(engine.get_json(child, "location")?, json!([3.0, 0.0, 0.0]), "{path}");
            assert_eq!(engine.get_json(child, "delta_location")?, json!([2.0, 0.0, 0.0]), "{path}");
        }
        Ok(())
    }

    #[test]
    fn applying_shared_geometry_keeps_selected_links_and_isolates_unselected_users() -> Result<()> {
        let mut engine = factory()?;
        let active = engine.find(Kind::Object, "Cube")?;
        let source = engine.ptr(active, "data")?.unwrap();
        let master = engine.ptr(engine.active_scene()?, "master_collection")?.unwrap();
        let peer = engine.create_unlinked_object("Selected", Some(source))?;
        let outside = engine.create_unlinked_object("Unselected", Some(source))?;
        engine.link_object(master, peer)?;
        engine.link_object(master, outside)?;
        engine.set_vec(active, "location", &[2., 0., 0.])?;
        engine.set_vec(peer, "location", &[7., 0., 0.])?;
        let positions = engine.mesh_read(source)?.positions;

        engine.apply_mesh_object_transforms(&[peer, active], Some(active), [true; 3], true, true)?;
        let transformed = engine.ptr(active, "data")?.unwrap();
        assert_ne!(transformed, source);
        assert_eq!(engine.ptr(peer, "data")?, Some(transformed));
        assert_eq!(engine.ptr(outside, "data")?, Some(source));
        assert_eq!(engine.get_json(active, "location")?, json!([0., 0., 0.]));
        assert_eq!(engine.get_json(peer, "location")?, json!([5., 0., 0.]));
        assert_eq!(engine.mesh_read(source)?.positions, positions);
        assert_eq!(engine.mesh_read(transformed)?.positions,
            positions.iter().map(|&[x, y, z]| [x + 2., y, z]).collect::<Vec<_>>());
        Ok(())
    }

    #[test]
    fn check_driven_honours_array_index_for_element_writes() -> Result<()> {
        let mut engine = factory()?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let curve = engine.driver_add(cube, "location", 0)?[0];
        set_curve_path(&mut engine, cube.old(), curve, "location", 0)?;
        engine.rna_set_f64("D.objects[\"Cube\"].location[1]", 3.0)?;
        assert_eq!(engine.get_json(cube, "location")?, json!([0.0, 3.0, 0.0]));
        assert_eq!(
            engine
                .rna_set_f64("D.objects[\"Cube\"].location[0]", 4.0)
                .unwrap_err()
                .kind,
            RNA_DRIVEN
        );
        assert_eq!(
            engine
                .set_vec(cube, "location", &[1., 2., 3.])
                .unwrap_err()
                .kind,
            RNA_DRIVEN
        );
        let mut engine = factory()?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let curve = engine.driver_add(cube, "location", 1)?[0];
        set_curve_path(&mut engine, cube.old(), curve, "location", 1)?;
        assert_eq!(
            engine
                .rna_set_f64("D.objects[\"Cube\"].location[1]", 5.0)
                .unwrap_err()
                .kind,
            RNA_DRIVEN
        );
        engine.rna_set_f64("D.objects[\"Cube\"].location[0]", 2.0)?;
        Ok(())
    }

    #[test]
    fn check_driven_resolves_nested_records_and_pointer_paths() -> Result<()> {
        let mut engine = factory()?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let _modifier = engine.create_modifier(cube, "SUBSURF", "Sub")?;
        let cube_curve = engine.driver_add(cube, "location", 0)?[0];
        set_curve_path(
            &mut engine,
            cube.old(),
            cube_curve,
            "modifiers[\"Sub\"].levels",
            0,
        )?;
        assert_eq!(
            engine
                .rna_set_i32("D.objects[\"Cube\"].modifiers[\"Sub\"].levels", 3)
                .unwrap_err()
                .kind,
            RNA_DRIVEN
        );
        let a = engine.create(Kind::Object, "A")?;
        let _b = engine.create(Kind::Object, "B")?;
        let _constraint = engine.create_constraint(a, "COPY_LOCATION", "CL")?;
        let a_curve = engine.driver_add(a, "location", 0)?[0];
        set_curve_path(
            &mut engine,
            a.old(),
            a_curve,
            "constraints[\"CL\"].influence",
            0,
        )?;
        assert_eq!(
            engine
                .rna_set_f64("D.objects[\"A\"].constraints[\"CL\"].influence", 0.5)
                .unwrap_err()
                .kind,
            RNA_DRIVEN
        );
        let long = format!("[\"{}\"]", "q".repeat(1100));
        set_curve_path(&mut engine, cube.old(), cube_curve, &long, 0)?;
        assert_eq!(
            engine.check_driven(cube, &long).unwrap_err().kind,
            RNA_DRIVEN
        );
        let mat = engine.create(Kind::Material, "Mat")?;
        engine.enable_nodes(mat)?;
        let tree = engine.node_tree(mat)?.unwrap();
        let bsdf = engine.find_node(tree, "Principled BSDF")?;
        let rough = engine.find_socket(bsdf, "Roughness")?;
        attach_tree_driver(
            &mut engine,
            mat,
            tree,
            "nodes[\"Principled BSDF\"].inputs[\"Roughness\"].default_value",
        )?;
        assert_eq!(
            engine
                .set_f64(rough, "default_value", 0.25)
                .unwrap_err()
                .kind,
            RNA_DRIVEN
        );
        let mat = engine.create(Kind::Material, "Mat2")?;
        engine.enable_nodes(mat)?;
        let tree = engine.node_tree(mat)?.unwrap();
        let node = engine.find_node(tree, "Principled BSDF")?;
        attach_tree_driver(&mut engine, mat, tree, "nodes[\"Principled BSDF\"].label")?;
        assert_eq!(
            engine.set_str(node, "label", "Renamed").unwrap_err().kind,
            RNA_DRIVEN
        );
        Ok(())
    }

    #[test]
    fn use_nodes_toggles_material_and_world() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let mat = engine.create(Kind::Material, "Mat")?;
        assert_eq!(engine.get_json(mat, "use_nodes")?, json!(true));
        assert_eq!(engine.value(mat)?.int("use_nodes"), 1);
        engine.set_bool(mat, "use_nodes", false)?;
        assert_eq!(engine.get_json(mat, "use_nodes")?, json!(false));
        assert_eq!(engine.value(mat)?.int("use_nodes"), 0);
        engine.set_bool(mat, "use_nodes", true)?;
        assert_eq!(engine.get_json(mat, "use_nodes")?, json!(true));
        let world = engine.create(Kind::World, "W")?;
        assert_eq!(engine.get_json(world, "use_nodes")?, json!(true));
        assert!(engine.node_tree(world)?.is_some());
        engine.set_bool(world, "use_nodes", false)?;
        assert_eq!(engine.get_json(world, "use_nodes")?, json!(false));
        engine.set_bool(world, "use_nodes", true)?;
        assert_eq!(engine.get_json(world, "use_nodes")?, json!(true));
        Ok(())
    }

    #[test]
    fn name_writes_deduplicate_siblings_and_rename_other_ids() -> Result<()> {
        let mut engine = factory()?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let first = engine.create_modifier(cube, "SUBSURF", "Sub")?;
        let second = engine.create_modifier(cube, "SUBSURF", "Sub")?;
        assert_eq!(engine.value(first)?.string("modifier.name"), "Sub");
        assert_eq!(engine.value(second)?.string("modifier.name"), "Sub.001");
        engine.set_str(second, "name", "Sub")?;
        assert_eq!(engine.value(second)?.string("modifier.name"), "Sub.001");

        let a = engine.create(Kind::Object, "A")?;
        let a1 = engine.create(Kind::Object, "A")?;
        let b = engine.create(Kind::Object, "B")?;
        engine.set_str(a1, "name", "A")?;
        assert_eq!(engine.value(a1)?.id_name(), "A.001");
        engine.set_str(b, "name", "A")?;
        assert_eq!(engine.value(b)?.id_name(), "A.002");
        engine.set_str(a1, "name", "Moved")?;
        engine.set_str(b, "name", "A")?;
        assert_eq!(engine.value(b)?.id_name(), "A.001");
        let _c1 = engine.create_constraint(a, "COPY_LOCATION", "CL")?;
        let c2 = engine.create_constraint(a, "COPY_LOCATION", "CL")?;
        assert_eq!(engine.value(c2)?.string("name"), "CL.001");
        engine.set_str(c2, "name", "CL")?;
        assert_eq!(engine.value(c2)?.string("name"), "CL.001");

        let mat = engine.create(Kind::Material, "Mat")?;
        engine.remove_node_tree(mat)?;
        let tree = engine.create_node_tree(mat, "Tree")?;
        let _n1 = engine.create_node(tree, "ShaderNodeBump", "N")?;
        let n2 = engine.create_node(tree, "ShaderNodeBump", "N")?;
        assert_eq!(engine.value(n2)?.string("name"), "N.001");
        engine.set_str(n2, "name", "N")?;
        assert_eq!(engine.value(n2)?.string("name"), "N.001");

        let arm = engine.create(Kind::Armature, "Rig")?;
        let b1 = engine.create_bone(arm, "B", [0., 0., 0.], [0., 0., 1.], None)?;
        let b2 = engine.create_bone(arm, "B", [0., 0., 1.], [0., 0., 2.], Some(b1))?;
        assert_eq!(engine.value(b2)?.string("name"), "B.001");
        engine.set_str(b2, "name", "B")?;
        assert_eq!(engine.value(b2)?.string("name"), "B.001");

        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ba-blend/tests/surfaces.blend"
        );
        let bytes = std::fs::read(path)?;
        let mut fixture = NativeEngine::from_bytes(&bytes)?;
        let curve = fixture.resolve("D.curves[0]")?;
        fixture.set_str(curve, "name", "RenamedCurve")?;
        assert_eq!(fixture.value(curve)?.id_name(), "RenamedCurve");
        assert!(fixture.value(curve)?.string("id.name").starts_with("CU"));
        Ok(())
    }

    #[test]
    fn socket_default_write_notes_animated_write() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let mat = engine.create(Kind::Material, "Mat")?;
        engine.remove_node_tree(mat)?;
        let tree = engine.create_node_tree(mat, "MatTree")?;
        let node = engine.create_node(tree, "ShaderNodeValue", "Value")?;
        let socket = engine.create_output_socket(node, "NodeSocketFloat", "Value", "Value")?;
        engine.set_socket_float(socket, 0.5)?;
        engine.keyframe_insert(socket, "default_value", 0, Some(1.0))?;
        assert!(engine.animated_writes().is_empty());
        engine.set_f64(socket, "default_value", 0.2)?;
        let report = engine.animated_writes();
        assert_eq!(report.len(), 1, "{report:?}");
        assert_eq!(
            report[0]["data_path"],
            json!("node_tree.nodes[\"Value\"].outputs[0].default_value")
        );
        Ok(())
    }

    #[test]
    fn check_driven_resolves_pose_channel_prefix() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let armature = engine.create(Kind::Armature, "Arm")?;
        let _bone = engine.create_bone(armature, "B", [0., 0., 0.], [0., 0., 1.], None)?;
        let rig = engine.create_object("Rig", Some(armature))?;
        let rig_old = rig.old();
        let channel_old = engine.edit(move |e| {
            let pose = e.add(rig_old, "bPose", 1)?;
            let channel = e.add(rig_old, "bPoseChannel", 1)?;
            e.string(channel, "name", "B")?;
            e.ptr(Key::id(rig_old), "pose", pose.old)?;
            e.push(Key::data(rig_old, pose.old), "chanbase", channel)?;
            Ok(channel.old)
        })?;
        let channel = engine.handle(Key::data(rig_old, channel_old))?;
        let curve = engine.driver_add(rig, "location", 0)?[0];
        set_curve_path(&mut engine, rig_old, curve, "pose.bones[\"B\"].location", 0)?;
        assert_eq!(
            engine.check_driven(channel, "location").unwrap_err().kind,
            RNA_DRIVEN
        );
        assert_eq!(
            engine
                .set_json(channel, "location", json!([1.0, 0.0, 0.0]))
                .unwrap_err()
                .kind,
            RNA_DRIVEN
        );
        Ok(())
    }

    #[test]
    fn socket_component_write_only_checks_target_component() -> Result<()> {
        let mut engine = factory()?;
        let mat = engine.create(Kind::Material, "Mat")?;
        engine.enable_nodes(mat)?;
        let tree = engine.node_tree(mat)?.unwrap();
        let bsdf = engine.find_node(tree, "Principled BSDF")?;
        let base = engine.find_socket(bsdf, "Base Color")?;
        let _curve = engine.driver_add(base, "default_value", 1)?;
        let path = "D.materials[\"Mat\"].node_tree.nodes[\"Principled BSDF\"].inputs[\"Base Color\"].default_value";
        engine.rna_set_f64(&format!("{path}[0]"), 0.25)?;
        assert_eq!(
            engine
                .rna_set_f64(&format!("{path}[1]"), 0.5)
                .unwrap_err()
                .kind,
            RNA_DRIVEN
        );
        assert_eq!(
            engine
                .set_vec(base, "default_value", &[0.1, 0.2, 0.3, 0.4])
                .unwrap_err()
                .kind,
            RNA_DRIVEN
        );
        Ok(())
    }

    #[test]
    fn node_location_uses_available_schema_fields() -> Result<()> {
        let mut engine = factory()?;
        let (has_location, has_locx, has_locy) = {
            let dna = engine.document().dna();
            let sdna = dna
                .find("bNode")
                .ok_or_else(|| ShimError::missing("bNode"))?;
            (
                dna.field(sdna, "location").is_some(),
                dna.field(sdna, "locx").is_some(),
                dna.field(sdna, "locy").is_some(),
            )
        };
        assert!(has_location || (has_locx && has_locy));
        let mat = engine.create(Kind::Material, "Mat")?;
        engine.remove_node_tree(mat)?;
        let tree = engine.create_node_tree(mat, "Tree")?;
        let node = engine.create_node_at(tree, "ShaderNodeMath", "Math", [1.0, 2.0])?;
        assert_eq!(engine.get_json(node, "location")?, json!([1.0, 2.0]));
        engine.set_json(node, "location", json!([5.0, 6.0]))?;
        assert_eq!(engine.get_json(node, "location")?, json!([5.0, 6.0]));
        if has_location {
            assert_eq!(engine.value(node)?.floats::<2>("location"), [5.0, 6.0]);
        }
        if has_locx {
            assert!((engine.value(node)?.float("locx") - 5.0).abs() < 1e-6);
        }
        if has_locy {
            assert!((engine.value(node)?.float("locy") - 6.0).abs() < 1e-6);
        }

        Ok(())
    }
}

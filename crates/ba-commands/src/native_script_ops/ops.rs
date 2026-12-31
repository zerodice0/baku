//! `bpy.ops` operators the host runs itself, on the document engine: the mesh primitives and
//! the object operators a program builds a scene with. An operator not listed here runs in the
//! `bl_ops` module when it has a body there, and is otherwise refused by name.

use super::origin::canonical_operator;
use super::rna::{not_serving, refused, thrown};
use super::scope::{Run, with_run};
use ba_core::dom::{
    Handle, Kind, MeshAttributeDomain, MeshAttributeType, MeshAttributeValues, NativeEngine,
    ShimError, mesh::MeshGeometry,
};
use ba_core::dom::screen_session::{ScriptOperatorReplay, ScriptOperatorTarget};
use ba_protocol::{CommandError, ErrorCode};
use psychoscript::{HostError, HostValue};
use serde_json::{Map, Value, json};
use std::time::Instant;

mod animation;
mod animation_editor;
mod undo;
mod armature_edit;
mod blender_random;
mod curve_edit;
mod curve_draw;
mod clipboard;
mod curve_primitives;
mod font_edit;
mod grease_pencil;
mod hair_edit;
mod lattice_meta_edit;
mod grease_pencil_selection;
mod mesh_edit;
mod mesh_tools;
mod object_edit;
pub(crate) mod transform;
mod object_author;
mod object_material;
mod object_shapes;
mod object_transform;
mod object_selection;
mod object_geometry;
mod object_paths;
mod object_hooks;
mod object_grease;
mod object_nodes;
mod object_transfer;
mod object_weights;
mod collection_author;
mod geometry_author;
mod scene_author;
mod uv;
mod uv_edit;
mod modifiers;
mod render;
mod simzone;
pub(super) mod vse;
mod vse_timeline;
mod wm_context;
mod freestyle;
mod particles;
mod parenting;
mod pose_edit;
mod pose_animation;
mod rigid;
mod scene_edit;
mod data_blocks;
mod editor_data;
mod mask_edit;
mod paint_edit;
mod image_edit;
mod editor_extra;
mod editor_navigation;
mod node_edit;
mod markers;
mod text_edit;
mod constraint_edit;
mod keying_sets;
mod mesh_topology;
mod uv_image;
pub(super) use uv_image::reload_tiled;
pub(super) mod sculpt_paint;
mod curve_points;
mod viewport;
mod grease_draw;
mod node_tree;
pub(super) use node_tree::studio_link_search;
mod anim_channels;
mod rig_library;
mod object_scene;
pub(super) use object_scene::file_object_paths;
mod physics_cache;
mod fluid_bake;
pub(super) use fluid_bake::replay_at_frame;
pub(super) mod clip_mask;
mod sequencer_media;
mod library_outliner;
pub(super) use library_outliner::{browser_listing as remote_asset_listing, read_online_asset};
pub(super) mod files_presets;
mod render_extra;
pub(super) mod python_host;
mod screen_view;
pub(super) use screen_view::update_region_view;
mod info;
mod spreadsheet;
mod window_manager;
pub(super) use window_manager::workspace_tool_state;
mod screen_history;

type Rna<T> = Result<T, ShimError>;

struct Op {
    id: &'static str,
    keys: &'static [&'static str],
    poll: fn(&NativeEngine, &Targets, &str) -> bool,
    run: fn(&mut NativeEngine, &Map<String, Value>, &Targets, &mut Vec<String>) -> Rna<&'static str>,
}

/// An operator whose body needs the run itself: it reads or writes files through the run's jail,
/// calls commands, or keeps session state. `op.run` is never called.
struct RunOp {
    op: Op,
    body: fn(&mut Run<'_>, &Map<String, Value>, &Targets, &mut Vec<String>) -> Rna<&'static str>,
}

impl RunOp {
    const fn new(
        id: &'static str,
        keys: &'static [&'static str],
        poll: fn(&NativeEngine, &Targets, &str) -> bool,
        body: fn(&mut Run<'_>, &Map<String, Value>, &Targets, &mut Vec<String>) -> Rna<&'static str>,
    ) -> Self {
        fn needs_run(_: &mut NativeEngine, _: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
            Err(ShimError::invalid("this operator runs through its run body"))
        }
        Self { op: Op { id, keys, poll, run: needs_run }, body }
    }
}

const RUN_OPS: &[&[RunOp]] = &[mesh_topology::RUN_OPS, uv_image::RUN_OPS, sculpt_paint::RUN_OPS, curve_points::RUN_OPS, grease_draw::RUN_OPS, node_tree::RUN_OPS, anim_channels::RUN_OPS, rig_library::RUN_OPS, object_scene::RUN_OPS, physics_cache::RUN_OPS, fluid_bake::RUN_OPS, clip_mask::RUN_OPS, sequencer_media::RUN_OPS, vse_timeline::RUN_OPS, library_outliner::RUN_OPS, files_presets::RUN_OPS, render_extra::RUN_OPS, python_host::RUN_OPS, window_manager::RUN_OPS, screen_history::RUN_OPS, screen_view::RUN_OPS, info::RUN_OPS, spreadsheet::RUN_OPS, particles::RUN_OPS];

fn run_operator(id: &str) -> Option<&'static RunOp> {
    RUN_OPS.iter().copied().flatten().find(|entry| entry.op.id == id)
}

fn extension(id: &str) -> Option<&'static Op> {
    if let Some(entry) = run_operator(id) {
        return Some(&entry.op);
    }
    [modifiers::OPS, mesh_edit::OPS, object_edit::OPS, uv::OPS, animation::OPS, render::OPS, simzone::OPS, vse::OPS, freestyle::OPS, particles::OPS, grease_pencil::OPS, parenting::OPS, rigid::OPS, scene_edit::OPS, animation_editor::OPS, data_blocks::OPS, markers::OPS, text_edit::OPS, constraint_edit::OPS, keying_sets::OPS, node_edit::OPS, armature_edit::OPS, pose_edit::OPS, curve_edit::OPS, font_edit::OPS, hair_edit::OPS, lattice_meta_edit::OPS, mesh_tools::OPS, transform::OPS, uv_edit::OPS, vse_timeline::OPS, wm_context::OPS, grease_pencil_selection::OPS, editor_data::OPS, editor_navigation::OPS, pose_animation::OPS, editor_extra::OPS, clipboard::OPS, mask_edit::OPS, paint_edit::OPS, image_edit::OPS]
        .into_iter()
        .chain([object_author::OPS, object_material::OPS, object_shapes::OPS, object_transform::OPS, object_weights::OPS, object_selection::OPS, object_geometry::OPS, object_paths::OPS, object_hooks::OPS, object_grease::OPS, object_nodes::OPS, object_transfer::OPS, collection_author::OPS, geometry_author::OPS, scene_author::OPS, undo::OPS])
        .chain([mesh_topology::OPS, uv_image::OPS, sculpt_paint::OPS, curve_points::OPS, grease_draw::OPS, node_tree::OPS, anim_channels::OPS, rig_library::OPS, object_scene::OPS, physics_cache::OPS, fluid_bake::OPS, clip_mask::OPS, sequencer_media::OPS, library_outliner::OPS, files_presets::OPS, render_extra::OPS, python_host::OPS, screen_view::OPS])
        .flatten()
        .find(|op| op.id == id)
}

/// The operators with a native body, each with the keywords it takes.
const NATIVE: &[(&str, &[&str])] = &[
    ("mesh.primitive_plane_add", &["size"]),
    ("mesh.primitive_cube_add", &["size"]),
    (
        "mesh.primitive_uv_sphere_add",
        &["segments", "ring_count", "radius"],
    ),
    (
        "mesh.primitive_cylinder_add",
        &["vertices", "radius", "depth", "end_fill_type"],
    ),
    (
        "mesh.primitive_cone_add",
        &["vertices", "radius1", "radius2", "depth", "end_fill_type"],
    ),
    (
        "mesh.primitive_grid_add",
        &["x_subdivisions", "y_subdivisions", "size"],
    ),
    (
        "mesh.primitive_circle_add",
        &["vertices", "radius", "fill_type"],
    ),
    (
        "mesh.primitive_ico_sphere_add",
        &["subdivisions", "radius"],
    ),
    (
        "mesh.primitive_torus_add",
        &[
            "major_segments",
            "minor_segments",
            "mode",
            "major_radius",
            "minor_radius",
            "abso_major_rad",
            "abso_minor_rad",
            "generate_uvs",
        ],
    ),
    ("mesh.primitive_monkey_add", &["size"]),
    ("object.mode_set", &["mode", "toggle"]),
    ("object.mode_set_with_submode", &["mode", "toggle", "mesh_select_mode"]),
    ("object.posemode_toggle", &[]),
    ("object.select_all", &["action"]),
    ("object.delete", &["use_global", "confirm"]),
    ("object.duplicate", &["linked", "mode"]),
    ("object.transform_apply", &["location", "rotation", "scale", "properties", "corrective_flip_normals", "isolate_users"]),
    ("image.new", &["name", "width", "height", "color", "alpha", "generated_type", "float", "use_stereo_3d", "tiled"]),
    ("file.make_paths_relative", &[]),
    ("file.make_paths_absolute", &[]),
    ("file.pack_all", &[]),
    ("outliner.orphans_purge", &["num_deleted", "do_local_ids", "do_linked_ids", "do_recursive"]),
];

/// Shared keywords accepted by the existing primitive, empty, camera and light operators.
const PLACEMENT: &[&str] = &[
    "location",
    "rotation",
    "scale",
    "align",
    "enter_editmode",
    "calc_uvs",
];

fn accepts_placement(id: &str) -> bool {
    id.starts_with("curve.primitive_") || id.starts_with("surface.primitive_") || matches!(
        id,
        "mesh.primitive_plane_add"
            | "mesh.primitive_cube_add"
            | "mesh.primitive_uv_sphere_add"
            | "mesh.primitive_cylinder_add"
            | "mesh.primitive_cone_add"
            | "mesh.primitive_grid_add"
            | "mesh.primitive_circle_add"
            | "mesh.primitive_ico_sphere_add"
            | "mesh.primitive_torus_add"
            | "mesh.primitive_monkey_add"
            | "object.empty_add"
            | "object.metaball_add"
            | "object.text_add"
            | "object.effector_add"
            | "object.camera_add"
            | "object.light_add"
            | "object.grease_pencil_add"
    )
}

fn spec(canonical: &str) -> Option<(&'static [&'static str], Option<&'static Op>)> {
    if let Some(op) = extension(canonical) {
        return Some((op.keys, Some(op)));
    }
    NATIVE
        .iter()
        .chain(curve_primitives::OPS)
        .find(|(id, _)| *id == canonical)
        .map(|(_, keys)| (*keys, None))
}

fn name_of(args: &[HostValue]) -> Option<String> {
    match args.first() {
        Some(HostValue::String(s)) => Some(canonical_operator(&s.to_string_lossy())),
        _ => None,
    }
}

// Sorted identifiers from Blender 5.3.0's Python operator registry (02f0899d78e3).
// Search the read-only bytes by line, without loading a runtime table.
fn blender_operator(id: &str) -> bool {
    let mut names = include_bytes!("ops/blender53_operators.txt").as_slice();
    while !names.is_empty() {
        let mid = names.len() / 2;
        let start = names[..mid]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        let end = mid + names[mid..].iter().position(|&b| b == b'\n').unwrap();
        match id.as_bytes().cmp(&names[start..end]) {
            std::cmp::Ordering::Equal => return true,
            std::cmp::Ordering::Less => names = &names[..start],
            std::cmp::Ordering::Greater => names = &names[end + 1..],
        }
    }
    false
}

pub(super) fn known(args: Vec<HostValue>) -> Result<HostValue, HostValue> {
    Ok(HostValue::Bool(name_of(&args).is_some_and(|id| blender_operator(&id))))
}

fn missing_operator(op: &str, name: &str) -> CommandError {
    if !blender_operator(op) {
        return CommandError::new(ErrorCode::NotFound, format!("Operator not found: {name} is not available"));
    }
    let hint = match op {
        "wm.save_mainfile" | "wm.save_as_mainfile" => Some("Use ba.session.save({path: ...})."),
        "wm.open_mainfile" => Some("Use ba.session.open({path: ...})."),
        "wm.read_factory_settings" => Some("Use ba.session.reset()."),
        "render.render" => Some("Use ba.render.frame() or ba.render.sequence()."),
        _ => None,
    };
    let message = if op.starts_with("fluid.") {
        format!("{name} is not available: Baku does not support Blender's Mantaflow solver")
    } else {
        format!("{name} is not available: Baku does not support this Blender operator")
    };
    let error = CommandError::new(ErrorCode::ValidationError, message);
    match hint {
        Some(hint) => error.with_hint(hint),
        None => error,
    }
}

/// `__rna.hasop(id)`: whether the host has a native body for the operator.
pub(super) fn has(args: Vec<HostValue>) -> Result<HostValue, HostValue> {
    Ok(HostValue::Bool(
        name_of(&args).is_some_and(|id| {
            spec(&id).is_some()
                || super::host_io::binding(&id).is_some_and(|binding| binding.bound.is_some())
        }),
    ))
}

fn number(kwargs: &Map<String, Value>, key: &str, default: f64, min: f64, max: f64) -> Rna<f32> {
    match kwargs.get(key) {
        None => Ok(default as f32),
        Some(value) => match value.as_f64() {
            Some(n) if n.is_finite() && (min..=max).contains(&n) => Ok(n as f32),
            Some(_) => Err(ShimError::range(format!("'{key}' is outside {min}..{max}"))),
            None => Err(ShimError::value(format!("'{key}' expects a number"))),
        },
    }
}

fn count(kwargs: &Map<String, Value>, key: &str, default: u32, min: u32, max: u32) -> Rna<usize> {
    let n = number(
        kwargs,
        key,
        f64::from(default),
        f64::from(min),
        f64::from(max),
    )?;
    if n.fract() != 0. {
        return Err(ShimError::value(format!("'{key}' expects a whole number")));
    }
    Ok(n as usize)
}

fn choice<'a>(
    kwargs: &'a Map<String, Value>,
    key: &str,
    default: &'a str,
    items: &[&str],
) -> Rna<&'a str> {
    let value = match kwargs.get(key) {
        None => default,
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err(ShimError::value(format!("'{key}' expects a string"))),
    };
    if !items.contains(&value) {
        return Err(ShimError::value(format!(
            "'{value}' is not an enum item of '{key}' (use {})",
            items.join(", ")
        )));
    }
    Ok(value)
}

/// Blender's own ranges for an added object's sizes and a primitive's vertex counts.
const SIZE_MAX: f64 = 1.0e12;

fn vector3(kwargs: &Map<String, Value>, key: &str) -> Rna<Option<Value>> {
    match kwargs.get(key) {
        None => Ok(None),
        Some(Value::Array(items))
            if items.len() == 3 && items.iter().all(|v| v.as_f64().is_some_and(f64::is_finite)) =>
        {
            Ok(Some(Value::Array(items.clone())))
        }
        Some(_) => Err(ShimError::value(format!("'{key}' expects 3 numbers"))),
    }
}

/// Where an operator that adds an object puts it, checked before anything is made.
struct Placement {
    location: Option<Value>,
    rotation: Option<Value>,
    scale: Option<Value>,
    matrix: Option<[f64; 16]>,
    enter_editmode: bool,
}

impl Placement {
    fn of(kwargs: &Map<String, Value>) -> Rna<Self> {
        if kwargs.get("align").is_some_and(|v| v != "WORLD") {
            return Err(ShimError::unsupported(
                "align: this engine places a new object in world space only",
            ));
        }
        Ok(Self {
            location: vector3(kwargs, "location")?,
            rotation: vector3(kwargs, "rotation")?,
            scale: vector3(kwargs, "scale")?,
            matrix: None,
            enter_editmode: match kwargs.get("enter_editmode") {
                None => false,
                Some(Value::Bool(enter)) => *enter,
                Some(_) => return Err(ShimError::value("'enter_editmode' expects a boolean")),
            },
        })
    }
}

/// A new object of `data`, placed, selected and active alone.
fn add_object(
    engine: &mut NativeEngine,
    name: &str,
    data: Option<Handle>,
    placement: &Placement,
) -> Rna<Handle> {
    let object = engine.create_object(name, data)?;
    if let Some(matrix) = &placement.matrix {
        engine.set_json(object, "matrix_world", json!(matrix))?;
    }
    for (value, property) in [
        (&placement.location, "location"),
        (&placement.rotation, "rotation_euler"),
        (&placement.scale, "scale"),
    ] {
        if let Some(value) = value {
            engine.set_json(object, property, value.clone())?;
        }
    }
    engine.select(&[object], Some(object))?;
    // Meshes and armatures have an edit mode here; Blender ignores the option for the rest.
    if placement.enter_editmode && matches!(engine.value(object)?.int("type"), 1 | 25) {
        engine.set_i32(object, "mode", 1)?;
    }
    Ok(object)
}

/// The objects an operator works on: the context override's when it names them, else the view
/// layer's selection.
#[derive(Clone, Default)]
struct Targets {
    selected: Option<Vec<Handle>>,
    explicit_selected: bool,
    override_active: Option<Handle>,
    constraint: Option<Handle>,
    active_pose_bone: Option<Handle>,
    light: Option<Handle>,
    node_tree: Option<Handle>,
    active_node: Option<Handle>,
    freestyle_module: Option<Handle>,
    freestyle_modifier: Option<Handle>,
    point_cache: Option<Handle>,
    particle_system: Option<Handle>,
    scene: Option<Handle>,
    sequencer_scene: Option<Handle>,
    area: Option<Handle>,
    region: Option<Handle>,
    edit_text: Option<Option<Handle>>,
    world: Option<Handle>,
    material: Option<Option<Handle>>,
    id: Option<Handle>,
    selected_ids: Option<Vec<Handle>>,
    collection: Option<Handle>,
    image: Option<Handle>,
    mask: Option<Handle>,
    members: std::collections::BTreeMap<String, Member>,
}

/// A context member an override names that has no field of its own in `Targets`.
#[derive(Clone, Debug)]
enum Member {
    Record(Handle),
    Records(Vec<Handle>),
    Value(Value),
}

pub(super) use anim_channels::StudioRow;

fn studio_animation_area(e:&NativeEngine,t:&Targets)->Rna<Option<(i64,Handle)>> {
    use animation_editor::{SPACE_ACTION,SPACE_GRAPH,SPACE_NLA};
    let Some((kind,space))=t.area_space(e) else {return Ok(None);};
    if !matches!(kind,SPACE_GRAPH|SPACE_ACTION|SPACE_NLA)
        || kind==SPACE_ACTION && e.value(space)?.int("mode")==6
    {
        return Ok(None);
    }
    Ok(Some((kind,space)))
}

/// The records the Graph, Dope Sheet and NLA editors give the context
/// (`screen_context.cc`); nothing where Blender has no such member.
pub(super) fn animation_context(e:&NativeEngine, area:Handle, member:&str) -> Rna<Vec<Handle>> {
    use animation_editor::{SPACE_ACTION,SPACE_GRAPH,SPACE_NLA};
    let t=Targets {area:Some(area),..Default::default()};
    let Some((kind,space))=t.area_space(e) else {return Ok(Vec::new());};
    match (kind,member) {
        (SPACE_NLA,"selected_nla_strips") => {
            let mut strips=animation_editor::nla_strips(e,&t,false)?;
            strips.retain(|&strip|e.value(strip).is_ok_and(|v|v.int("flag")&2!=0));
            Ok(strips)
        }
        (SPACE_NLA,"active_nla_track"|"active_nla_strip") => {
            let Some(track)=anim_channels::active_nla_track(e,&t,space)? else {return Ok(Vec::new());};
            if member=="active_nla_track" {return Ok(vec![track]);}
            Ok(e.collection_items(track,"strips")?.into_iter()
                .filter(|&strip|e.value(strip).is_ok_and(|v|v.int("flag")&1!=0)).take(1).collect())
        }
        (SPACE_GRAPH|SPACE_ACTION,"visible_fcurves"|"editable_fcurves"|"selected_visible_fcurves"|"selected_editable_fcurves") => {
            let edit=matches!(member,"editable_fcurves"|"selected_editable_fcurves");
            let mut curves=animation_editor::editor_curve_channels(e,&t,space,kind,edit,true)?;
            if member.starts_with("selected_") {
                let mut selected=Vec::with_capacity(curves.len());
                for curve in curves {
                    if anim_channels::curve_channel_selected(e,kind,curve)? {selected.push(curve);}
                }
                curves=selected;
            }
            Ok(curves)
        }
        (SPACE_GRAPH,"active_editable_fcurve") => Ok(animation_editor::editor_curve_channels(e,&t,space,kind,true,true)?
            .into_iter().find(|&curve|e.value(curve).is_ok_and(|v|v.int("flag")&4!=0)).into_iter().collect()),
        _ => Ok(Vec::new()),
    }
}

pub(super) fn studio_animation_rows(e:&NativeEngine, area:Handle) -> Rna<Option<Vec<StudioRow>>> {
    let t=Targets {area:Some(area),..Default::default()};
    studio_animation_area(e,&t)?.map(|(kind,space)|anim_channels::studio_rows(e,&t,kind,space)).transpose()
}

pub(super) fn studio_graph_curves(e: &NativeEngine, area: Handle) -> Rna<Vec<(Handle, [f32; 4])>> {
    let t = Targets { area: Some(area), ..Default::default() };
    let Some((animation_editor::SPACE_GRAPH, space)) = studio_animation_area(e, &t)? else {
        return Ok(Vec::new());
    };
    anim_channels::studio_graph_curves(e, &t, space)
}

pub(super) fn studio_animation_expand(e:&mut NativeEngine,area:Handle,row:usize,expand:bool)->Rna<()> {
    let t=Targets {area:Some(area),..Default::default()};
    let (kind,space)=studio_animation_area(e,&t)?.ok_or_else(||ShimError::missing("no animation editor"))?;
    anim_channels::studio_expand(e,&t,kind,space,row,expand)
}

pub(super) fn studio_animation_shift(e:&mut NativeEngine,area:Handle,delta:i32)->Rna<()> {
    let t=Targets{area:Some(area),..Default::default()};
    let (_,space)=studio_animation_area(e,&t)?.filter(|(kind,_)|*kind==animation_editor::SPACE_ACTION)
        .ok_or_else(||ShimError::value("expected a drawing or mask editor"))?;
    anim_channels::studio_shift_discrete(e,&t,space,delta)
}

impl Targets {
    /// The record an override gave for `name`.
    fn member(&self, name: &str) -> Option<Handle> {
        match self.members.get(name)? {
            Member::Record(handle) => Some(*handle),
            _ => None,
        }
    }

    /// Whether the call asked for the operator's invoke body: `bpy.ops.x.y("INVOKE_DEFAULT", {...})`.
    fn invoked(&self) -> bool {
        self.member_value("operator_context").and_then(Value::as_str).is_some_and(|c| c.starts_with("INVOKE"))
    }

    /// The list of records an override gave for `name`.
    fn member_list(&self, name: &str) -> Option<&[Handle]> {
        match self.members.get(name)? {
            Member::Records(handles) => Some(handles),
            _ => None,
        }
    }

    /// The string or number an override gave for `name`, such as `button_prop`.
    fn member_value(&self, name: &str) -> Option<&Value> {
        match self.members.get(name)? {
            Member::Value(value) => Some(value),
            _ => None,
        }
    }

    /// The override an operator call may carry: `selected_objects`, `active_object` and
    /// `object`, each the object itself (the program's own reference to it) or a local
    /// object's name, plus `constraint` and `active_pose_bone` by reference. Any other member is
    /// refused rather than ignored.
    fn of(run: &Run<'_>, overrides: &Map<String, Value>) -> Rna<Self> {
        let not_object = || ShimError::value("a context override names objects");
        let named = |value: &Value| -> Rna<Handle> {
            let handle = match value {
                Value::String(name) => run.engine.find(Kind::Object, name)?,
                Value::Object(fields) => {
                    let id = fields.get("__r").and_then(Value::as_f64);
                    run.refs.record(id.ok_or_else(not_object)?)?
                }
                _ => return Err(not_object()),
            };
            // A reference to an object that is gone fails as any other use of it does.
            run.engine.value(handle)?;
            if run.engine.kind(handle)? != Kind::Object {
                return Err(not_object());
            }
            Ok(handle)
        };
        let record = |key: &str, value: &Value, ty: &str| -> Rna<Handle> {
            let wrong = || ShimError::value(format!("context override '{key}': expected a {ty} reference"));
            let id = value.get("__r").and_then(Value::as_f64).ok_or_else(wrong)?;
            let handle = run.refs.record(id)?;
            if run.engine.value(handle)?.ty() != ty {
                return Err(wrong());
            }
            Ok(handle)
        };
        let datablock = |key: &str, value: &Value| -> Rna<Handle> {
            let wrong = || ShimError::value(format!("context override '{key}': expected an ID reference"));
            let id = value.get("__r").and_then(Value::as_f64).ok_or_else(wrong)?;
            let handle = run.refs.record(id)?;
            if handle.old() != handle.owner() || run.engine.value(handle)?.field("id.name").is_none() {
                return Err(wrong());
            }
            Ok(handle)
        };
        let mut selected: Option<Vec<Handle>> = None;
        let mut active = None;
        let mut constraint = None;
        let mut active_pose_bone = None;
        let mut light = None;
        let mut node_tree = None;
        let mut active_node = None;
        let mut freestyle_module = None;
        let mut freestyle_modifier = None;
        let mut point_cache = None;
        let mut particle_system = None;
        let mut particle_name = None;
        let mut context = Self::default();
        for (key, value) in overrides {
            match key.as_str() {
                "selected_objects" | "selected_editable_objects" => {
                    let list = value.as_array().ok_or_else(|| {
                        ShimError::value("selected_objects: expected a list of objects")
                    })?;
                    let mut objects = Vec::new();
                    for object in list.iter().map(named) {
                        let object = object?;
                        if !objects.contains(&object) {
                            objects.push(object);
                        }
                    }
                    selected = Some(objects);
                }
                "active_object" | "object" => active = Some(named(value)?),
                "constraint" => constraint = Some(record(key, value, "bConstraint")?),
                "active_pose_bone" => active_pose_bone = Some(record(key, value, "bPoseChannel")?),
                "light" if !value.is_null() => light = Some(record(key, value, "Lamp")?),
                "light" => light = None,
                "node_tree" => node_tree = Some(record(key, value, "bNodeTree")?),
                "active_node" => active_node = Some(record(key, value, "bNode")?),
                "freestyle_module" => freestyle_module = Some(record(key,value,"FreestyleModuleConfig")?),
                "modifier" => {
                    let id=value.get("__r").and_then(Value::as_f64).ok_or_else(||ShimError::value("expected a modifier reference"))?;
                    let handle=run.refs.record(id)?;
                    let ty=run.engine.value(handle)?.ty();
                    if ty.starts_with("LineStyle") {
                        freestyle_modifier=Some(handle);
                    } else if ty.ends_with("ModifierData") {
                        context.members.insert(key.clone(), Member::Record(handle));
                    } else {
                        return Err(ShimError::value("expected a modifier reference"));
                    }
                }
                "point_cache" => point_cache = Some(record(key, value, "PointCache")?),
                "particle_system" => match value.as_str() {
                    Some(name) => particle_name = Some(name),
                    None => particle_system = Some(record(key, value, "ParticleSystem")?),
                },
                "scene" => context.scene = Some(record(key, value, "Scene")?),
                "sequencer_scene" => context.sequencer_scene = Some(record(key, value, "Scene")?),
                "area" if !value.is_null() => context.area = Some(record(key, value, "ScrArea")?),
                "region" if !value.is_null() => context.region = Some(record(key, value, "ARegion")?),
                "world" if !value.is_null() => context.world = Some(record(key, value, "World")?),
                "material" => context.material = Some(if value.is_null() { None } else { Some(record(key, value, "Material")?) }),
                "edit_text" => {
                    context.edit_text = Some(if value.is_null() { None } else {
                        Some(record(key, value, "Text")?)
                    });
                }
                "id" if !value.is_null() => context.id = Some(datablock(key, value)?),
                "selected_ids" => {
                    let values = value.as_array().ok_or_else(|| ShimError::value("selected_ids expects a list of ID references"))?;
                    context.selected_ids = Some(values.iter().map(|v| datablock(key, v)).collect::<Rna<_>>()?);
                }
                "collection" if !value.is_null() => context.collection = Some(record(key, value, "Collection")?),
                "image" if !value.is_null() => context.image = Some(record(key, value, "Image")?),
                "mask" if !value.is_null() => context.mask = Some(record(key, value, "Mask")?),
                "area" | "region" | "world" | "id" | "collection" | "image" | "mask" => {}
                "view_layer" if !value.is_null() => {
                    context.members.insert(key.clone(), Member::Record(record(key, value, "ViewLayer")?));
                }
                // As in Blender, an override may name any context member.
                other => {
                    let reference = |v: &Value| -> Rna<Handle> {
                        let handle = run.refs.record(v["__r"].as_f64().ok_or_else(|| {
                            ShimError::value(format!("context override '{other}': expected a reference"))
                        })?)?;
                        run.engine.value(handle)?;
                        Ok(handle)
                    };
                    let refers = |v: &Value| v.get("__r").is_some();
                    let member = match value {
                        Value::Null => continue,
                        Value::Array(items) if !items.is_empty() && items.iter().all(refers) => {
                            Member::Records(items.iter().map(reference).collect::<Rna<_>>()?)
                        }
                        Value::Array(items) if items.is_empty() => Member::Records(Vec::new()),
                        Value::Object(_) if refers(value) => Member::Record(reference(value)?),
                        plain => Member::Value(plain.clone()),
                    };
                    context.members.insert(other.to_owned(), member);
                }
            }
        }
        if let Some(name) = particle_name {
            let object = active.or_else(|| run.engine.active_object())
                .ok_or_else(|| ShimError::missing("particle_system override requires an active object"))?;
            particle_system = run.engine.collection_items(object, "particle_systems")?.into_iter()
                .find(|&system| run.engine.value(system).is_ok_and(|v| v.string("name") == name));
            if particle_system.is_none() {
                return Err(ShimError::missing(format!("particle system '{name}' on the active object")));
            }
        }
        let explicit_selected = selected.is_some();
        // An override of the active object alone is the object the operator works on.
        if selected.is_none() {
            selected = active.map(|object| vec![object]);
        }
        Ok(Self {
            selected,
            explicit_selected,
            override_active: active,
            constraint,
            active_pose_bone,
            light,
            node_tree,
            active_node,
            freestyle_module,
            freestyle_modifier,
            point_cache,
            particle_system,
            ..context
        })
    }

    fn area_space(&self, engine: &NativeEngine) -> Option<(i64, Handle)> {
        let area = self.area?;
        let area_type = engine.value(area).ok()?.int("spacetype");
        let space = engine.ptr(area, "spacedata.first").ok().flatten()?;
        Some((area_type, space))
    }

    fn scene(&self, engine: &NativeEngine) -> Rna<Handle> {
        if self.area_space(engine).is_some_and(|(ty, _)| ty == 8) {
            if let Some(scene) = self.sequencer_scene {
                return Ok(scene);
            }
        }
        self.scene.map_or_else(|| engine.active_scene(), Ok)
    }

    fn active(&self, engine: &NativeEngine) -> Option<Handle> {
        self.override_active.or_else(|| engine.active_object())
    }

    fn selected(&self, engine: &NativeEngine) -> Rna<Vec<Handle>> {
        match &self.selected {
            Some(selected) => Ok(selected.clone()),
            None => engine.selected_objects(),
        }
    }
}

fn scene_objects(engine: &NativeEngine) -> Rna<Vec<Handle>> {
    engine.collection_items(engine.active_scene()?, "objects")
}

fn duplicate(
    engine: &mut NativeEngine,
    linked: bool,
    targets: &Targets,
    result: Option<&mut Vec<Handle>>,
) -> Rna<&'static str> {
    let objects = targets.selected(engine)?;
    if objects.is_empty() {
        return Ok("CANCELLED");
    }
    let previous = if targets.explicit_selected || targets.override_active.is_some() {
        Some((engine.selected_objects()?, engine.active_object()))
    } else {
        None
    };
    let mut copies = std::collections::HashMap::with_capacity(objects.len());
    let mut data_copies = std::collections::HashMap::new();
    for &object in &objects {
        let memberships = engine.object_collections(object)?;
        let copy = engine.copy_id(object)?;
        if !linked && let Some(data) = engine.ptr(object, "data")? {
            let new_data = match data_copies.entry(data.old()) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => *entry.insert(engine.copy_id(data)?),
            };
            engine.set_ptr(copy, "data", Some(new_data))?;
        }
        for collection in memberships {
            if engine.value(collection)?.ptr("id.lib") == 0 {
                engine.link_object(collection, copy)?;
            }
        }
        copies.insert(object.old(), copy);
    }
    for &object in &objects {
        if let Some(parent) = engine.ptr(object, "parent")?
            && let Some(&parent) = copies.get(&parent.old())
        {
            engine.set_ptr(copies[&object.old()], "parent", Some(parent))?;
        }
    }
    if let Some((selected, active)) = previous {
        engine.select(&selected, active)?;
    } else {
        let active = targets.active(engine).and_then(|object| copies.get(&object.old())).copied();
        let selected: Vec<_> = objects.iter().map(|object| copies[&object.old()]).collect();
        engine.select(&selected, active)?;
    }
    if let Some(result) = result {
        result.extend(objects.iter().map(|ob| copies[&ob.old()]));
    }
    Ok("FINISHED")
}

/// Blender's polls that no `Op` entry carries: those of the operators dispatched by name, and
/// the sequencer's, whose operators need the workspace's sequencer scene in their editor.
fn context_poll(id: &str, run: &Run<'_>, targets: &Targets) -> bool {
    let object_mode = || targets.active(run.engine).map_or("OBJECT", |active| run.object_mode(active)) == "OBJECT";
    match id {
        "object.select_all" => object_mode(),
        "object.delete" | "object.transform_apply" => object_mode()
            && targets.scene(run.engine).and_then(|s| Ok(run.engine.value(s)?.ptr("id.lib") == 0)).unwrap_or(false),
        _ if (id.starts_with("sequencer.") || id.starts_with("transform.") || id.ends_with("_vse"))
            && targets.area_space(run.engine).is_some_and(|(kind, _)| kind == 8) =>
        {
            targets.sequencer_scene.is_some() || run.engine.items(Kind::WindowManager).into_iter().next()
                .and_then(|wm| run.engine.value(wm).ok())
                .and_then(|wm| wm.list("windows").next()?.follow("workspace_hook")?.follow("active"))
                .is_some_and(|workspace| workspace.ptr("sequencer_scene") != 0)
        }
        _ => true,
    }
}

fn extension_poll(op: &Op, run: &Run<'_>, targets: &Targets) -> bool {
    if op.id == "ed.undo_redo" {
        return run.engine.editor_undo_initialized() && (targets.area.is_some() || targets.member("screen").is_some()
            || targets.member("window").is_some()) && run.operators.is_empty() && run.script_repeat.is_none()
            && run.redo_operator.as_ref().is_some_and(|last| last.current(run.engine));
    }
    let mode = targets.active(run.engine).map_or("OBJECT", |active| run.object_mode(active));
    (op.poll)(run.engine, targets, mode)
}

#[derive(Clone)]
pub(super) struct RedoOperator {
    id: String,
    arguments: Map<String, Value>,
    targets: RepeatTargets,
    before: ba_core::dom::Checkpoint,
    after: ba_core::dom::Checkpoint,
    generation: u64,
}

#[derive(Clone)]
enum RepeatTargets {
    Native(Targets),
    Script(std::sync::Arc<ScriptOperatorReplay>),
}

impl RedoOperator {
    pub(super) fn current(&self, engine: &NativeEngine) -> bool {
        engine.doc_generation() == self.generation
    }
}

fn redo_eligible(op: &str) -> bool {
    if let Some(spec) = ba_bl_ops::find_spec(op) {
        if spec.options.contains(&"REGISTER") && (spec.options.contains(&"UNDO") || spec.options.contains(&"UNDO_GROUPED")) {
            return !spec.requires_file_io;
        }
    }
    op.starts_with("mesh.primitive_") || op.starts_with("curve.primitive_") || op.starts_with("surface.primitive_")
        || matches!(op, "transform.translate" | "transform.rotate" | "transform.resize"
            | "object.duplicate" | "object.duplicate_move" | "object.delete"
            | "outliner.collection_new" | "outliner.collection_duplicate" | "outliner.collection_duplicate_linked"
            | "outliner.collection_color_tag_set" | "outliner.collection_drop" | "outliner.datastack_drop"
            | "outliner.material_drop" | "outliner.parent_drop" | "outliner.parent_clear" | "outliner.scene_drop")
}

fn repeat_operator(run: &mut Run<'_>, _: &Map<String, Value>, _: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let Some(mut last) = run.redo_operator.take() else { return Ok("CANCELLED"); };
    if !last.current(run.engine) { return Ok("CANCELLED"); }
    let entry = extension(&last.id);
    if !matches!(&last.targets, RepeatTargets::Native(_)) {
        run.redo_operator = Some(last);
        return Ok("CANCELLED");
    }
    std::sync::Arc::make_mut(&mut last).after = run.engine.checkpoint();
    let RepeatTargets::Native(targets) = &last.targets else { unreachable!() };
    run.engine.restore(&last.before)?;
    let result = (|| {
        if entry.is_some_and(|op| !extension_poll(op, run, targets)) { return Ok("CANCELLED"); }
        let status = reexecute_native(run, &last, targets, entry, warnings)?;
        if status.split('|').any(|part| part == "FINISHED") {
            run.engine.editor_undo_replace_repeated(&last.after)?;
        }
        Ok(status)
    })();
    if result.as_ref().is_ok_and(|status| status.split('|').any(|part| part == "FINISHED")) {
        let step = std::sync::Arc::make_mut(&mut last);
        step.after = run.engine.checkpoint();
        step.generation = run.engine.doc_generation();
        run.redo_operator = Some(last);
        run.held.clear();
        run.held_values.clear();
        return Ok("FINISHED");
    }
    run.engine.discard_pending_keyframes();
    run.engine.restore(&last.after)?;
    run.redo_operator = Some(last);
    result.map(|_| "CANCELLED")
}

fn reexecute_native(run: &mut Run<'_>, last: &RedoOperator, targets: &Targets, entry: Option<&Op>, warnings: &mut Vec<String>) -> Rna<&'static str> {
    if let Some(bound) = run_operator(&last.id) {
        (bound.body)(run, &last.arguments, targets, warnings)
    } else {
        run.engine.transaction(|engine| execute(engine, &last.id, entry, &last.arguments, targets, warnings))
    }
}

fn repeat_context_refs(value: &mut Value, map: &mut impl FnMut(u64) -> Option<u64>) {
    match value {
        Value::Object(values) if values.len() == 1 && values.contains_key("__r") => {
            if let Some(raw) = values["__r"].as_u64() {
                *value = map(raw).map_or(Value::Null, |id| json!({"__r": id}));
            }
        }
        Value::Object(values) => values.values_mut().for_each(|x| repeat_context_refs(x, map)),
        Value::Array(values) => values.iter_mut().for_each(|x| repeat_context_refs(x, map)),
        _ => {}
    }
}

pub(super) fn script_repeat_eligible(run: &Run<'_>, id: &str) -> bool {
    run.engine.editor_undo_initialized() && redo_eligible(id) && run.operators.is_empty() && run.script_repeat.is_none()
}

pub(super) fn remember_script_repeat(
    run: &mut Run<'_>, id: String, arguments: Value, context: Value,
    before: ba_core::dom::Checkpoint,
) -> Rna<()> {
    if !script_repeat_eligible(run,&id) {return Ok(());}
    record_script_repeat(run,id,arguments,context,before,false)
}

pub(super) fn remember_python_repeat(
    run: &mut Run<'_>, id: String, arguments: Value, context: Value,
    before: ba_core::dom::Checkpoint,
) -> Rna<()> {
    if !run.engine.editor_undo_initialized() || !run.operators.is_empty() || run.script_repeat.is_some() {return Ok(());}
    record_script_repeat(run,id,arguments,context,before,true)
}

fn record_script_repeat(
    run: &mut Run<'_>, id: String, mut arguments: Value, mut context: Value,
    before: ba_core::dom::Checkpoint, python: bool,
) -> Rna<()> {
    run.flush_keyframes()?;
    if !run.engine.authored_changed_since(&before) { return Ok(()); }
    let mut records=std::collections::HashMap::new();
    let mut capture=|raw| {
        if !records.contains_key(&raw) && let Ok(handle)=run.refs.record(raw as f64) {
            let id=(handle.old()==handle.owner()).then(||before.document().get(handle.old())).flatten().and_then(|v| {
                let kind=Kind::from_type(v.ty());
                (v.field("id.name").is_some() && !kind.code().is_empty()).then(||
                    (kind,v.id_name().to_owned(),v.follow("id.lib").map(|lib|lib.string("filepath").to_owned())))
            });
            records.insert(raw,ScriptOperatorTarget {handle,id});
        }
        Some(raw)
    };
    repeat_context_refs(&mut context,&mut capture);
    if !python {repeat_context_refs(&mut arguments,&mut capture);}
    let arguments_display=if python { arguments.as_object().cloned().unwrap_or_default() } else {
        arguments.get("__dict").and_then(Value::as_array).into_iter().flatten().filter_map(|pair| {
            let value=pair.get(1)?.as_object().is_none().then(||pair.get(1)).flatten()?;
            Some((pair.get(0)?.as_str()?.to_owned(),value.clone()))
        }).collect()
    };
    let replay=std::sync::Arc::new(ScriptOperatorReplay {python,context,arguments,records});
    run.engine.record_script_operator(id.clone(),arguments_display.clone(),replay.clone());
    run.redo_operator=Some(std::sync::Arc::new(RedoOperator {
        id, arguments:arguments_display, targets:RepeatTargets::Script(replay),before,
        after:run.engine.checkpoint(),generation:run.engine.doc_generation(),
    }));
    Ok(())
}

fn script_replay_payload(run:&mut Run<'_>,id:&str,replay:&ScriptOperatorReplay) -> Option<Value> {
    let (mut context,mut arguments)=(replay.context.clone(),replay.arguments.clone());
    let mut missing=None;
    let mut rebind=|raw| {
        let resolved=replay.records.get(&raw).and_then(|record| {
            if let Some((kind,name,library))=&record.id {
                run.engine.resolve_script_operator_id(*kind,name,library.as_deref())
            } else {
                run.engine.value(record.handle).ok().map(|_|record.handle)
            }
        });
        if resolved.is_none() && missing.is_none() {
            missing=Some(replay.records.get(&raw).and_then(|target|target.id.as_ref())
                .map_or_else(||"a context record".into(),|(_,name,_)|format!("data-block {name:?}")));
        }
        resolved.map(|handle|run.refs.intern(ba_core::dom::RnaRef::Record(handle)) as u64)
    };
    repeat_context_refs(&mut context,&mut rebind);
    if !replay.python {repeat_context_refs(&mut arguments,&mut rebind);}
    if let Some(missing)=missing {
        run.engine.record_info_report(format!("Cannot repeat bpy.ops.{id}: {missing} no longer exists"),"WARNING",None);
        return None;
    }
    if let Value::Object(context)=&mut context {
        context.remove("event");
        context.insert("operator_context".into(),json!("EXEC_DEFAULT"));
    }
    Some(json!({"id":id,"arguments":arguments,"context":context,"python":replay.python}))
}

pub(super) fn screen_script_repeat(
    run:&mut Run<'_>, id:&str, props:&Map<String,Value>, overrides:&Map<String,Value>,
) -> Rna<Option<Value>> {
    if props.keys().any(|key|id!="screen.repeat_history" || key!="index") {return Ok(None);}
    let targets=Targets::of(run,overrides)?;
    let Some((operator,replay))=screen_history::script_repeat_entry(run,id,props,&targets)? else {return Ok(None);};
    run.flush_keyframes()?;
    Ok(Some(script_replay_payload(run,&operator,&replay).unwrap_or_else(||json!({"cancelled":true}))))
}

pub(super) fn begin_script_repeat(run: &mut Run<'_>, overrides: &Map<String, Value>) -> Rna<Option<Value>> {
    let Some(mut last) = run.redo_operator.clone() else { return Ok(None); };
    if !matches!(&last.targets, RepeatTargets::Script(_)) { return Ok(None); }
    let targets = Targets::of(run, overrides)?;
    let op = extension("ed.undo_redo").ok_or_else(|| ShimError::missing("ed.undo_redo"))?;
    if !extension_poll(op, run, &targets) {
        return Err(ShimError::invalid("bpy.ops.ed.undo_redo: poll() failed, context is incorrect"));
    }
    run.flush_keyframes()?;
    if !last.current(run.engine) { return Ok(None); }
    std::sync::Arc::make_mut(&mut last).after = run.engine.checkpoint();
    run.engine.restore(&last.before)?;
    let RepeatTargets::Script(replay) = &last.targets else { unreachable!() };
    let Some(result)=script_replay_payload(run,&last.id,replay) else {
        run.engine.restore(&last.after)?;
        return Ok(Some(json!({"cancelled":true})));
    };
    run.held.clear();
    run.held_values.clear();
    run.pending_actions.clear();
    run.redo_operator = None;
    run.script_repeat = Some(last);
    Ok(Some(result))
}

pub(super) fn finish_script_repeat(run: &mut Run<'_>, finished: bool) -> Rna<()> {
    let Some(mut last) = run.script_repeat.take() else { return Ok(()); };
    let result = if finished {
        run.flush_keyframes()
            .and_then(|()| run.engine.editor_undo_replace_repeated(&last.after))
    } else { Ok(()) };
    if finished && result.is_ok() {
        let step = std::sync::Arc::make_mut(&mut last);
        step.after = run.engine.checkpoint();
        step.generation = run.engine.doc_generation();
        run.touched = true;
    } else {
        run.engine.discard_pending_keyframes();
        run.pending_actions.clear();
        run.engine.restore(&last.after)?;
    }
    run.held.clear();
    run.held_values.clear();
    run.redo_operator = Some(last);
    result
}

/// Run one operator on a staged document: an operator that fails leaves nothing of itself.
fn execute(
    engine: &mut NativeEngine,
    op: &str,
    extension: Option<&Op>,
    kwargs: &Map<String, Value>,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    if let Some(extension) = extension {
        return (extension.run)(engine, kwargs, targets, warnings);
    }
    if op.starts_with("curve.primitive_") || op.starts_with("surface.primitive_") {
        return curve_primitives::add(op, engine, kwargs, targets);
    }
    if op.starts_with("mesh.primitive_") {
        return mesh_topology::primitive::add(op, engine, kwargs, targets);
    }
    match op {
        "image.new" => {
            let name = kwargs
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Untitled");
            let w = count(kwargs, "width", 1024, 1, 32768)? as u32;
            let h = count(kwargs, "height", 1024, 1, 32768)? as u32;
            let alpha = kwargs.get("alpha").and_then(Value::as_bool).unwrap_or(true);
            let float_buf = kwargs.get("float").and_then(Value::as_bool).unwrap_or(false);
            let tiled = kwargs.get("tiled").and_then(Value::as_bool).unwrap_or(false);
            let mut color = [0.0_f32, 0.0, 0.0, 1.0];
            if let Some(arr) = kwargs.get("color").and_then(Value::as_array) {
                if arr.len() != 3 && arr.len() != 4 {
                    return Err(ShimError::value("color expects 3 or 4 numbers"));
                }
                for (i, item) in arr.iter().enumerate() {
                    color[i] = item
                        .as_f64()
                        .filter(|n| n.is_finite())
                        .ok_or_else(|| ShimError::value("color expects finite numbers"))?
                        as f32;
                }
            }
            let img = engine.create(Kind::Image, name)?;
            engine.set_image_generated_meta(img, w, h, color, float_buf, alpha)?;
            if tiled {
                engine.set_str(img, "source", "TILED")?;
            }
        }
        "file.make_paths_relative" => {
            let blend_path = engine.file_path();
            if !blend_path.is_empty()
                && let Some(base) = std::path::Path::new(&blend_path).parent()
                && let Ok(canon_base) = std::fs::canonicalize(base)
            {
                let to_rel = |raw: &str| -> Option<String> {
                    if raw.is_empty() || raw.starts_with("//") {
                        return None;
                    }
                    let p = std::path::Path::new(raw);
                    let canon = std::fs::canonicalize(p).unwrap_or_else(|_| {
                        if p.is_absolute() {
                            p.to_path_buf()
                        } else {
                            canon_base.join(p)
                        }
                    });
                    let base_comps: Vec<_> = canon_base.components().collect();
                    let tgt_comps: Vec<_> = canon.components().collect();
                    if base_comps.first() != tgt_comps.first() {
                        return None;
                    }
                    let mut common = 0;
                    while common < base_comps.len()
                        && common < tgt_comps.len()
                        && base_comps[common] == tgt_comps[common]
                    {
                        common += 1;
                    }
                    let mut rel = String::from("//");
                    let mut first = true;
                    for _ in common..base_comps.len() {
                        if !first {
                            rel.push('/');
                        }
                        rel.push_str("..");
                        first = false;
                    }
                    for comp in &tgt_comps[common..] {
                        if !first {
                            rel.push('/');
                        }
                        rel.push_str(&comp.as_os_str().to_string_lossy());
                        first = false;
                    }
                    Some(rel)
                };
                for img in engine.items(Kind::Image) {
                    if engine.value(img).is_ok_and(|v| v.ptr("id.lib") == 0)
                        && let Ok(fp) = engine.image_filepath(img)
                        && let Some(rel) = to_rel(&fp)
                    {
                        let _ = engine.set_image_filepath(img, &rel);
                    }
                }
                for vol in engine.items(Kind::Volume) {
                    if engine.value(vol).is_ok_and(|v| v.ptr("id.lib") == 0)
                        && let Ok(fp) = engine.volume_filepath(vol)
                        && let Some(rel) = to_rel(&fp)
                    {
                        let _ = engine.set_volume_filepath(vol, &rel);
                    }
                }
            }
        }
        "file.make_paths_absolute" => {
            let blend_path = engine.file_path();
            if !blend_path.is_empty() {
                for img in engine.items(Kind::Image) {
                    if engine.value(img).is_ok_and(|v| v.ptr("id.lib") == 0)
                        && let Ok(fp) = engine.image_filepath(img)
                        && fp.starts_with("//")
                        && let Ok(exp) = crate::expand_path(&fp, &blend_path)
                    {
                        let _ = engine.set_image_filepath(img, &exp);
                    }
                }
                for vol in engine.items(Kind::Volume) {
                    if engine.value(vol).is_ok_and(|v| v.ptr("id.lib") == 0)
                        && let Ok(fp) = engine.volume_filepath(vol)
                        && fp.starts_with("//")
                        && let Ok(exp) = crate::expand_path(&fp, &blend_path)
                    {
                        let _ = engine.set_volume_filepath(vol, &exp);
                    }
                }
            }
        }
        "file.pack_all" => {
            for img in engine.items(Kind::Image) {
                if engine.value(img).is_ok_and(|v| v.ptr("id.lib") == 0)
                    && engine.image_packed_bytes(img).ok().flatten().is_none()
                {
                    if let Ok(px) = engine.image_pixels(img) {
                        let is_float = engine.value(img).is_ok_and(|v| v.int("gen_flag") & 1 != 0);
                        let _ = engine.set_image_pixels_as(img, &px, if is_float { "OPEN_EXR" } else { "PNG" });
                        engine.image_clear_dirty(img, true);
                    } else if let Ok(raw) = engine.image_filepath(img)
                        && !raw.is_empty()
                        && let Ok(resolved) = super::rna::resolve_operator_media_path(engine, &raw, "file.pack_all")
                        && let Ok(bytes) = std::fs::read(&resolved)
                    {
                        let _ = engine.set_image_packed_bytes(img, &bytes);
                        engine.image_clear_dirty(img, true);
                    }
                }
            }
        }
        "outliner.orphans_purge" => {
            let do_local = kwargs.get("do_local_ids").and_then(Value::as_bool).unwrap_or(true);
            let do_linked = kwargs.get("do_linked_ids").and_then(Value::as_bool).unwrap_or(true);
            let do_rec = kwargs.get("do_recursive").and_then(Value::as_bool).unwrap_or(false);
            engine.orphans_purge(do_local, do_linked, do_rec)?;
        }
        "object.select_all" => {
            let action = choice(
                kwargs,
                "action",
                "TOGGLE",
                &["TOGGLE", "SELECT", "DESELECT", "INVERT"],
            )?;
            let layer = targets.member("view_layer").map_or_else(|| engine.view_layer(), Ok)?;
            let space = targets.area_space(engine).filter(|(kind, _)| *kind == 1).map(|(_, space)| space)
                .or_else(|| targets.member("space_data").filter(|&space| engine.value(space).is_ok_and(|value| value.ty() == "View3D")));
            return Ok(match engine.object_select_all_view(layer, space, action)? {
                Some(true) => "FINISHED", Some(false) => "CANCELLED", None => "PASS_THROUGH",
            });
        }
        "object.transform_apply" => {
            let flag = |key, default| match kwargs.get(key) {
                None => Ok(default),
                Some(Value::Bool(value)) => Ok(*value),
                _ => Err(ShimError::value(format!("'{key}' expects a boolean"))),
            };
            let (location, rotation, scale) = (flag("location", true)?, flag("rotation", true)?, flag("scale", true)?);
            let _ = flag("properties", true)?;
            let flip = flag("corrective_flip_normals", true)?;
            let isolate = flag("isolate_users", false)?;
            if !location && !rotation && !scale { return Ok("FINISHED"); }
            let active = targets.active(engine);
            let objects = object_edit::editable_selection(engine, targets)?;
            if !engine.apply_mesh_object_transforms(&objects, active, [location, rotation, scale], flip, isolate)? {
                return Ok("CANCELLED");
            }
        }
        "object.duplicate" => {
            // The hidden transform mode is passed to the macro's transform step, not used by Duplicate itself.
            choice(kwargs, "mode", "TRANSLATION", &[
                "INIT", "DUMMY", "TRANSLATION", "ROTATION", "RESIZE", "SKIN_RESIZE",
                "TOSPHERE", "SHEAR", "BEND", "SHRINKFATTEN", "TILT", "TRACKBALL", "PUSHPULL",
                "CREASE", "VERTEX_CREASE", "MIRROR", "BONE_SIZE", "BONE_ENVELOPE",
                "BONE_ENVELOPE_DIST", "CURVE_SHRINKFATTEN", "MASK_SHRINKFATTEN", "BONE_ROLL",
                "TIME_TRANSLATE", "TIME_SLIDE", "TIME_SCALE", "TIME_EXTEND", "BWEIGHT", "ALIGN",
                "EDGESLIDE", "SEQSLIDE", "GPENCIL_OPACITY",
            ])?;
            return duplicate(engine, object_author::flag(kwargs, "linked", false)?, targets, None);
        }
        "object.delete" => {
            if targets.active(engine).is_some_and(|object| engine.value(object).is_ok_and(|row| row.int("mode") & 1 != 0)) {
                return Ok("CANCELLED");
            }
            let doomed = targets.selected(engine)?;
            if doomed.is_empty() { return Ok("CANCELLED"); }
            let scene = if object_author::flag(kwargs, "use_global", false)? { None }
                else { Some(targets.scene(engine)?) };
            if engine.delete_objects_in_scene(&doomed, scene, warnings)? == 0 { return Ok("CANCELLED"); }
        }
        other => {
            return Err(ShimError::unsupported(format!(
                "bpy.ops.{other} has no native body"
            )));
        }
    }
    Ok("FINISHED")
}

fn object_of(name: &str, value: Option<&HostValue>) -> Result<Map<String, Value>, HostValue> {
    match value {
        Some(HostValue::String(text)) => serde_json::from_str::<Value>(&text.to_string_lossy())
            .ok()
            .and_then(|value| value.as_object().cloned())
            .ok_or_else(|| {
                thrown(&ShimError::invalid(format!(
                    "{name}: its arguments are not a JSON object"
                )))
            }),
        _ => Ok(Map::new()),
    }
}

/// `__rna.op(id, kwargs_json | null, override_json | null)`: poll (null kwargs) or run a native
/// operator.
pub(super) fn call(args: Vec<HostValue>) -> Result<HostValue, HostValue> {
    let Some(op) = name_of(&args) else {
        return Err(thrown(&ShimError::invalid(
            "bpy.ops: expected an operator id",
        )));
    };
    let name = format!("bpy.ops.{op}");
    let poll = !matches!(args.get(1), Some(HostValue::String(_)));
    let kwargs = object_of(&name, args.get(1))?;
    let overrides = object_of(&name, args.get(2))?;
    let outcome = with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        use super::host::{Boundary, publish};
        publish(run, Boundary::Document).map_err(|error| thrown(&error))?;
        let refusal = run.policy.operator_arguments_refusal(&op, &kwargs);
        let registered = spec(&op);
        let host_io = super::host_io::binding(&op);
        let library_targets = (op == "object.make_override_library").then(|| {
            let targets = Targets::of(run, &overrides).ok()?;
            let active = targets.active(run.engine)?;
            let selected = targets.selected(run.engine).ok()?;
            (run.object_mode(active) == "OBJECT" && selected.contains(&active)
                && crate::handlers::asset_operators::object_make_override_poll(run.engine, Some(active)))
                .then_some((active, selected))
        }).flatten();
        let export_targets = matches!(op.as_str(), "uv.export_layout" | "export_anim.bvh"
            | "object.multires_external_save" | "object.multires_external_pack")
            .then(|| Targets::of(run, &overrides).ok()).flatten();
        let export_active = export_targets.as_ref().and_then(|t| t.active(run.engine));
        let host_context_available = match op.as_str() {
            "object.make_override_library" => library_targets.is_some(),
            "object.posemode_toggle" => Targets::of(run, &overrides).ok().and_then(|t| t.active(run.engine))
                .is_some_and(|h| run.engine.value(h).is_ok_and(|v| v.int("visibility_flag") & 1 == 0
                    && (v.ptr("id.lib") == 0 || v.ptr("id.override_library") != 0))),
            "uv.export_layout" => crate::native_assets_ops::uv_layout::poll(run.engine, export_active),
            "export_anim.bvh" => crate::native_assets_ops::bvh::poll(run.engine, export_active),
            "object.multires_external_save" | "object.multires_external_pack" => {
                export_active.is_some_and(|object| run.engine.value(object).is_ok_and(|v| {
                    if v.int("type") != 1 || v.ptr("id.lib") != 0 { return false; }
                    if v.ptr("id.override_library") == 0 { return true; }
                    export_targets.as_ref().and_then(|t| t.member("modifier"))
                        .or_else(|| run.engine.active_modifier(object).ok().flatten())
                        .is_some_and(|modifier| run.engine.value(modifier).is_ok_and(|m| m.int("modifier.flag") & 1 != 0))
                }))
            }
            _ => true,
        };
        // A poll answers; it does not throw for an operator this run cannot call.
        if poll {
            let served = refusal.is_none()
                && host_context_available
                && match registered {
                    Some((_, extension)) => Targets::of(run, &overrides).is_ok_and(|targets| {
                        context_poll(&op, run, &targets)
                            && extension.is_none_or(|entry| extension_poll(entry, run, &targets))
                    }),
                    None => host_io.is_some_and(|binding| binding.bound.is_some()),
                };
            return Ok(HostValue::Bool(served));
        }
        if let Some(error) = refusal {
            return Err(refused(run, error));
        }
        // An operator whose body is the session's file reader or writer.
        if let Some(binding) = host_io {
            if !host_context_available {
                return Err(thrown(&ShimError::invalid(format!("{name}: poll() failed, context is incorrect"))));
            }
            let Some(entry) = binding.bound else {
                return Err(thrown(&ShimError::unsupported(binding.unavailable())));
            };
            let started = Instant::now();
            let jail = std::sync::Arc::clone(&run.jail);
            fn resolve_override_value(run: &super::scope::Run<'_>, v: &Value) -> Value {
                match v {
                    Value::Object(map) if map.len() == 1 && map.contains_key("__r") => map["__r"]
                        .as_f64()
                        .and_then(|id| run.refs.record(id).ok())
                        .and_then(|h| run.engine.value(h).ok())
                        .map(|rec| Value::String(rec.id_name().to_owned()))
                        .unwrap_or_else(|| v.clone()),
                    Value::Array(items) => Value::Array(
                        items
                            .iter()
                            .map(|item| resolve_override_value(run, item))
                            .collect(),
                    ),
                    _ => v.clone(),
                }
            }
            let resolved_overrides = if let Some((active, selected)) = library_targets {
                json!({
                    "active": active.old().to_string(),
                    "selected": selected.into_iter().map(|object| object.old().to_string()).collect::<Vec<_>>(),
                })
            } else if overrides.is_empty() {
                Value::Null
            } else {
                Value::Object(
                    overrides
                        .iter()
                        .map(|(k, v)| (k.clone(), resolve_override_value(run, v)))
                        .collect(),
                )
            };
            let result = entry(&mut super::host_io::HostIoCall {
                engine: &mut *run.engine,
                jail: &jail,
                files: run.commands.files(),
                kwargs: &kwargs,
                overrides: resolved_overrides,
                active_object: export_active,
                selected_objects: export_targets.and_then(|t| t.selected),
            });
            run.stats.record(&name, &result, None, started);
            if run.cancelled() {
                return Err(HostValue::Interrupt);
            }
            return match result {
                Ok(value) => {
                    run.touched = true;
                    let status = value["status"].as_str().unwrap_or("FINISHED").to_owned();
                    Ok(HostValue::array([HostValue::from(status)]))
                }
                Err(error) => Err(super::rna::command_thrown(&name, &error)),
            };
        }
        let Some((keys, extension)) = registered else {
            return Err(refused(run, missing_operator(&op, &name)));
        };
        let adds = accepts_placement(&op);
        if let Some(unknown) = kwargs.keys().find(|key| {
            !keys.contains(&key.as_str()) && !(adds && PLACEMENT.contains(&key.as_str()))
        }) {
            let message = format!(
                "{name}: Unknown operator argument '{unknown}' (unexpected keyword argument)"
            );
            return Err(HostValue::Error(Box::new(
                HostError::named("TypeError", message).with_field("code", ba_core::dom::RNA_TYPE),
            )));
        }
        let targets = match Targets::of(run, &overrides) {
            Ok(targets) => targets,
            Err(error) => {
                let message = error.message
                    .strip_prefix("context override '")
                    .and_then(|s| s.split_once("': "))
                    .map_or_else(|| error.message.clone(), |(key, why)| format!("context_override.{key}: {why}"));
                return Err(refused(run, CommandError::new(ErrorCode::ValidationError, format!("{name}: {message}"))));
            }
        };
        if op == "object.posemode_toggle" && !host_context_available
            || !context_poll(&op, run, &targets)
            || extension.is_some_and(|entry| !extension_poll(entry, run, &targets))
        {
            return Err(thrown(&ShimError::invalid(format!(
                "{name}: poll() failed, context is incorrect"
            ))));
        }
        if matches!(op.as_str(), "object.mode_set" | "object.mode_set_with_submode" | "object.editmode_toggle" | "object.posemode_toggle") {
            let started = Instant::now();
            let step = (|| -> Rna<&'static str> {
                let target = targets
                    .active(run.engine)
                    .ok_or_else(|| ShimError::invalid("context has no active object"))?;
                let ob_type = run.engine.value(target)?.int("type");
                let pose_toggle = op == "object.posemode_toggle";
                let pass_through = pose_toggle && ob_type != 25;
                if pass_through && run.object_mode(target) == "OBJECT" { return Ok("PASS_THROUGH"); }
                let requested = if op == "object.editmode_toggle" { "EDIT" } else if pass_through { "OBJECT" }
                    else if pose_toggle { "POSE" } else { choice(
                    &kwargs,
                    "mode",
                    "OBJECT",
                    &[
                        "OBJECT",
                        "EDIT",
                        "POSE",
                        "SCULPT",
                        "VERTEX_PAINT",
                        "WEIGHT_PAINT",
                        "TEXTURE_PAINT",
                        "SCULPT_CURVES",
                        "PARTICLE_EDIT",
                        "PAINT_GREASE_PENCIL",
                        "SCULPT_GREASE_PENCIL",
                        "WEIGHT_GREASE_PENCIL",
                        "VERTEX_GREASE_PENCIL",
                    ],
                )? };
                let toggle = matches!(op.as_str(), "object.editmode_toggle" | "object.posemode_toggle") || object_author::flag(&kwargs, "toggle", false)?;
                let next = if toggle && run.object_mode(target) == requested {
                    "OBJECT"
                } else {
                    requested
                };
                let mesh_select_mode = kwargs.get("mesh_select_mode").map(object_author::mesh_submode).transpose()?.unwrap_or(0);
                let ok = match next {
                    "OBJECT" => true,
                    "POSE" => ob_type == 25,
                    "EDIT" => matches!(ob_type, 1 | 2 | 3 | 4 | 5 | 22 | 25 | 27 | 28 | 30),
                    "SCULPT_CURVES" => ob_type == 27,
                    "SCULPT" | "VERTEX_PAINT" | "WEIGHT_PAINT" | "TEXTURE_PAINT" | "PARTICLE_EDIT" => ob_type == 1,
                    "PAINT_GREASE_PENCIL" | "SCULPT_GREASE_PENCIL" | "WEIGHT_GREASE_PENCIL" | "VERTEX_GREASE_PENCIL" => ob_type == 30,
                    _ => false,
                };
                if !ok {
                    return Err(ShimError::value(format!(
                        "object cannot enter mode '{next}'"
                    )));
                }
                if ob_type == 25 && run.engine.value(target)?.ptr("id.lib") == 0 {
                    let _ = run.engine.ensure_object_pose(target)?;
                }
                let mode_bits: i32 = match next {
                    "OBJECT" => 0,
                    "EDIT" => 1,
                    "SCULPT" => 2,
                    "VERTEX_PAINT" => 4,
                    "WEIGHT_PAINT" => 8,
                    "TEXTURE_PAINT" => 16,
                    "POSE" => 64,
                    "SCULPT_CURVES" => 1 << 12,
                    "PAINT_GREASE_PENCIL" => 1 << 8,
                    "SCULPT_GREASE_PENCIL" => 1 << 9,
                    "WEIGHT_GREASE_PENCIL" => 1 << 10,
                    "VERTEX_GREASE_PENCIL" => 1 << 11,
                    "PARTICLE_EDIT" => 32,
                    _ => 0,
                };
                let mut affected = vec![target];
                if next == "EDIT" {
                    for sel in targets.selected(run.engine).unwrap_or_default() {
                        if sel != target
                            && run.engine.value(sel).is_ok_and(|v| v.int("type") == ob_type)
                        {
                            affected.push(sel);
                        }
                    }
                } else if next == "POSE" && pose_toggle {
                    for sel in targets.selected(run.engine).unwrap_or_default() {
                        if sel != target && run.object_mode(sel) == "OBJECT"
                            && run.engine.value(sel).is_ok_and(|v| v.int("type") == 25 && v.ptr("id.lib") == 0)
                        {
                            let _ = run.engine.ensure_object_pose(sel)?;
                            affected.push(sel);
                        }
                    }
                } else if next == "OBJECT" {
                    for sel in run.engine.items(Kind::Object) {
                        if sel != target && (run.object_mode(sel) == "EDIT"
                            || pose_toggle && !pass_through && run.object_mode(sel) == "POSE")
                        {
                            affected.push(sel);
                        }
                    }
                }
                for ob in affected {
                    if run.engine.value(ob).is_ok_and(|v| v.ptr("id.lib") == 0) {
                        if mode_bits != 2 && run.object_mode(ob) == "SCULPT" {
                            run.engine.finish_sculpt_mode(ob)?;
                        }
                        if next != "EDIT" && run.object_mode(ob) == "EDIT"
                            && run.engine.value(ob).is_ok_and(|v| v.int("type") == 1)
                        {
                            run.engine.mesh_finish_edit_uv_selection(ob)?;
                        }
                        if run.object_mode(ob) == "PARTICLE_EDIT" || mode_bits == 32 {
                            run.engine.set_particle_edit_mode(ob, mode_bits == 32)?;
                        }
                        if matches!(mode_bits, 0 | 1) && run.engine.value(ob).is_ok_and(|v| v.int("type") == 1) {
                            let _ = run.engine.mesh_set_edit_mode(ob, mode_bits);
                        } else if mode_bits != 32 {
                            let _ = run.engine.set_i32(ob, "mode", mode_bits);
                        }
                        if mode_bits == 4 {
                            run.engine.mesh_color_ensure(ob)?;
                        }
                    }
                    if next == "OBJECT" {
                        run.modes.remove(&ob.old());
                    } else {
                        run.modes.insert(ob.old(), next.to_owned());
                    }
                }
                if next == "VERTEX_PAINT" { run.engine.mesh_ensure_active_color(target)?; }
                if mode_bits == 2 { run.engine.prepare_sculpt_surface(target); }
                if next == "EDIT" && ob_type == 1 && mesh_select_mode != 0 {
                    run.engine.mesh_set_select_mode(mesh_select_mode)?;
                }
                Ok(if pass_through { "PASS_THROUGH" } else { "FINISHED" })
            })()
            .map_err(|mut error| {
                if !(error.kind == ba_core::dom::RNA_TYPE
                    && error.message.starts_with("Converting py args to operator properties::"))
                {
                    error.message = format!("{name}: {}", error.message);
                }
                error
            });
            let recorded: Result<(), CommandError> = match &step {
                Ok(_) => Ok(()),
                Err(error) => Err(super::rna::shim_command_error(error.clone())),
            };
            run.stats.record(&name, &recorded, None, started);
            return match step {
                Ok(status) => Ok(HostValue::array([HostValue::from(status)])),
                Err(error) => Err(thrown(&error)),
            };
        }
        let started = Instant::now();
        let mut warnings = Vec::new();
        let remember = run.engine.editor_undo_initialized() && run.operators.is_empty()
            && run.script_repeat.is_none() && redo_eligible(&op);
        let before = remember.then(|| run.engine.checkpoint());
        let result = (|| {
            if let Some(entry) = run_operator(&op) {
                let before = run.engine.checkpoint();
                let result = (entry.body)(run, &kwargs, &targets, &mut warnings);
                if result.is_err() {
                    run.engine.restore(&before)?;
                }
                return result;
            }
            let previous=run.engine.frame();
            let status=run.engine.transaction(|engine| {
                match execute(engine, &op, extension, &kwargs, &targets, &mut warnings) {
                    // Import reports are emitted after valid strips and deselection
                    // have already been applied. Other errors still roll back.
                    Err(error) if error.kind == vse::MEDIA_REPORT => Ok(Err(error)),
                    other => other.map(Ok),
                }
            })?;
            let status = match status {
                Ok(status) => status,
                Err(mut report) => {
                    run.touched = true;
                    report.kind = ba_core::dom::RNA_ERROR;
                    return Err(report);
                }
            };
            if status=="FINISHED" && matches!(op.as_str(),"clip.change_frame"|"screen.frame_jump"|"screen.frame_offset"|"screen.time_jump"|"screen.marker_jump"|"screen.keyframe_jump") {
                replay_at_frame(run,previous);
            }
            Ok(status)
        })()
            .map_err(|mut error| {
                if !(error.kind == ba_core::dom::RNA_TYPE
                    && error.message.starts_with("Converting py args to operator properties::"))
                {
                    error.message = format!("{name}: {}", error.message);
                }
                error
            });
        let recorded: Result<(), CommandError> = match &result {
            Ok(_) => Ok(()),
            Err(error) => Err(super::rna::shim_command_error(error.clone())),
        };
        run.stats.record(&name, &recorded, None, started);
        match result {
            Ok(status) => {
                run.touched = true;
                if !run.policy.confined() && !run.policy.rollback {
                    if status.split('|').any(|part| part == "FINISHED") &&
                        (ba_bl_ops::find_spec(&op).is_some_and(|spec|spec.options.contains(&"REGISTER")) || redo_eligible(&op)) {
                        let summary = format!("{name}({})", Value::Object(kwargs.clone()));
                        run.engine.record_info_report(summary, "OPERATOR", Some((op.clone(), kwargs.clone())));
                    }
                    for warning in &warnings {
                        run.engine.record_info_report(warning.clone(), "WARNING", None);
                    }
                }
                if let Some(before) = before && status.split('|').any(|part| part == "FINISHED")
                    && run.engine.authored_changed_since(&before)
                {
                    run.redo_operator = Some(std::sync::Arc::new(RedoOperator { id: op.clone(), arguments: kwargs, targets: RepeatTargets::Native(targets),
                        before, after: run.engine.checkpoint(), generation: run.engine.doc_generation() }));
                }
                if matches!(op.as_str(), "ed.undo" | "ed.redo" | "ed.undo_history") && status == "FINISHED" {
                    run.redo_operator = None;
                    run.modes.clear();
                    run.held.clear();
                    run.held_values.clear();
                    run.pending_actions.clear();
                }
                for warning in warnings {
                    let line = format!("{name}: {warning}");
                    if run.warnings.len() < 20 && !run.warnings.contains(&line) {
                        run.warnings.push(line);
                    }
                }
                Ok(HostValue::array(status.split('|').map(HostValue::from)))
            }
            Err(error) => {
                if !run.policy.confined() && !run.policy.rollback {
                    run.engine.record_info_report(error.message.clone(), "ERROR", None);
                }
                Err(thrown(&error))
            }
        }
    });
    outcome.unwrap_or_else(|| Err(not_serving(&name)))
}

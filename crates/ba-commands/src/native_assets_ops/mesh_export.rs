//! OBJ/MTL, STL and PLY written from the document's mesh columns, as Blender's
//! exporters write them. Only the exported objects are read; their rows are
//! formatted in parallel and streamed to the file in order.

use super::export::{Format, dangling, sidecar, stage_encoded};
use super::files::{FileHost, Output};
use super::model::{Model, exchange_transform, z_up_to_y_up};
use super::ply::ColorMode;
use super::scene::{Selection, kind_of, socket_value, source_of};
use super::{NativeContext, elapsed_ms, failed, flag, invalid, text};
use ba_blend::mesh::{ColorAttribute, CustomNormals, Mesh, MeshDomain};
use ba_core::dom::{AuthoredMeshColumns, EditFaceGeometry, Handle, Kind, MeshAttributeColumn, NativeEngine};
use ba_imaging::blender_linear_to_srgb;
use ba_protocol::{CommandError, ErrorCode};
use glam::{Mat3, Mat4, Vec3};
use rayon::prelude::*;
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// Rows one job formats into its own buffer.
const CHUNK: usize = 8192;

/// `OB_MESH`, `OB_CURVES_LEGACY`, `OB_SURF`, `OB_FONT`, `OB_MBALL`.
const MESH: i64 = 1;
const CURVE: i64 = 2;
const MBALL: i64 = 5;
/// `OB_DUPLIVERTS | OB_DUPLICOLLECTION | OB_DUPLIFACES`.
const INSTANCING: i64 = (1 << 4) | (1 << 8) | (1 << 9);
/// `Entity::AUTHORED_HIDDEN`: a real object whose render rays are all off.
const AUTHORED_HIDDEN: u32 = 1;

/// One object's polygons in its own space and where the file puts them.
pub(super) struct Piece {
    name: String,
    data: String,
    mesh: Arc<Mesh>,
    packed_normals: Option<Vec<[i16; 2]>>,
    /// File from object.
    matrix: Mat4,
    /// Slot names as the file writes them; empty for an empty slot.
    materials: Vec<String>,
    uv_name: String,
    color_name: String,
    /// Point attributes by their index among the file's custom properties.
    custom: Vec<(usize, Column)>,
}

enum Column {
    Values { values: Vec<f32>, stride: usize, component: usize },
    /// A vertex group, read from the mesh's weights.
    Group(u32),
}

/// A legacy curve written as `cstype bspline`.
struct Nurbs {
    name: String,
    matrix: Mat4,
    splines: Vec<Spline>,
}

struct Spline {
    degree: usize,
    order: usize,
    cyclic: bool,
    /// `CU_NURB_ENDPOINT` and `CU_NURB_BEZIER`.
    flag: i64,
    points: Vec<[f32; 3]>,
    custom_knots: Option<Vec<f32>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathMode {
    Auto,
    Absolute,
    Relative,
    Match,
    Strip,
    Copy,
}

struct Options {
    ply: bool,
    apply: bool,
    render: bool,
    visible_only: bool,
    selected_only: bool,
    collection: Option<String>,
    uv: bool,
    normals: bool,
    materials: bool,
    obj_colors: bool,
    ply_colors: ColorMode,
    attributes: bool,
    triangulate: bool,
    nurbs: bool,
    object_groups: bool,
    material_groups: bool,
    vertex_groups: bool,
    smooth_groups: bool,
    bitflags: bool,
    pbr: bool,
    apply_transform: bool,
    /// Unset for the `asset.export` command, which copies every image beside
    /// the library, packed and generated ones included.
    path_mode: Option<PathMode>,
    ascii: bool,
    batch: bool,
    file_from_world: Mat4,
}

impl Options {
    fn read(engine: &NativeEngine, params: &Value, format: Format, selection: &Selection) -> Result<Self, CommandError> {
        let obj = format == Format::Obj;
        let eval_key = if obj { "export_eval_mode" } else { "evaluation_mode" };
        let render = match text(params, eval_key)? {
            None => !obj,
            Some("DAG_EVAL_RENDER") => true,
            Some("DAG_EVAL_VIEWPORT") => false,
            Some(_) => return Err(invalid(format!("Invalid {eval_key}"), "Use DAG_EVAL_RENDER or DAG_EVAL_VIEWPORT.")),
        };
        let path_mode = match text(params, "path_mode")? {
            None => None,
            Some("AUTO") => Some(PathMode::Auto),
            Some("ABSOLUTE") => Some(PathMode::Absolute),
            Some("RELATIVE") => Some(PathMode::Relative),
            Some("MATCH") => Some(PathMode::Match),
            Some("STRIP") => Some(PathMode::Strip),
            Some("COPY") => Some(PathMode::Copy),
            Some(_) => return Err(invalid("Invalid path_mode", "Use AUTO, ABSOLUTE, RELATIVE, MATCH, STRIP or COPY.")),
        };
        let adjust = exchange_transform(engine, params, obj, true)?;
        Ok(Self {
            ply: format == Format::Ply,
            apply: selection.apply_modifiers,
            render,
            visible_only: flag(params, "visible_only", false)?,
            selected_only: selection.selected_only,
            collection: text(params, "collection")?.filter(|name| !name.is_empty()).map(str::to_owned),
            uv: flag(params, "export_uv", true)? && flag(params, "export_uvmaps", true)?,
            normals: flag(params, "export_normals", format != Format::Ply)?,
            materials: flag(params, "export_materials", true)?,
            obj_colors: obj && flag(params, "export_colors", false)?,
            ply_colors: if format == Format::Ply { super::ply::color_mode(params.get("export_colors"))? } else { ColorMode::None },
            attributes: flag(params, "export_attributes", true)?,
            triangulate: flag(params, "export_triangulated_mesh", false)?,
            nurbs: flag(params, "export_curves_as_nurbs", false)?,
            object_groups: flag(params, "export_object_groups", false)?,
            material_groups: flag(params, "export_material_groups", false)?,
            vertex_groups: flag(params, "export_vertex_groups", false)?,
            smooth_groups: flag(params, "export_smooth_groups", false)?,
            bitflags: flag(params, "smooth_group_bitflags", false)?,
            pbr: flag(params, "export_pbr_extensions", false)?,
            apply_transform: flag(params, "apply_transform", true)?,
            path_mode,
            ascii: flag(params, "ascii", false)? || flag(params, "ascii_format", false)?,
            batch: format == Format::Stl && flag(params, "use_batch", false)?,
            file_from_world: if obj { z_up_to_y_up() * adjust } else { adjust },
        })
    }
}

#[derive(Default)]
struct Scene {
    pieces: Vec<Piece>,
    stl: Vec<StlPart>,
    nurbs: Vec<Nurbs>,
    /// Exported object names in file order.
    objects: Vec<String>,
    /// File names and materials, one per exported material.
    materials: Vec<(String, Handle)>,
    /// The file's custom PLY properties.
    properties: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn export(
    ctx: &mut NativeContext<'_>,
    path: PathBuf,
    path_text: &str,
    params: &Value,
    format: Format,
    selection: &Selection,
    span: (i64, i64),
    animate: bool,
    animations: Option<bool>,
    started: Instant,
) -> Result<Value, CommandError> {
    if animate && format == Format::Ply {
        return Err(invalid(
            "PLY exports a single frame",
            "Omit export_animations and frame_start/frame_end to export the current frame, or export to .glb, .gltf, .fbx or .obj.",
        ));
    }
    if animate && span.0 > span.1 {
        return Err(invalid(
            format!("The scene's frame range {} to {} is empty", span.0, span.1),
            "Pass frame_start and frame_end.",
        ));
    }
    let options = Options::read(ctx.engine, params, format, selection)?;
    let mut warnings = Vec::new();
    if animations.is_none() && !animate && !ctx.engine.items(Kind::Action).is_empty() {
        warnings.push("animation is not exported: the native writer writes the current frame".to_owned());
    }
    let mut outputs = Vec::new();
    let mut result = Map::new();
    let (bytes, objects) = if format == Format::Obj && animate && span.1 > span.0 {
        sequence(ctx, &path, &options, selection, span, &mut outputs, &mut warnings, &mut result)?
    } else {
        let scene = read_scene(ctx, format, &options, selection, &mut warnings)?;
        // The operators write whatever there is, down to an empty file.
        if scene.pieces.is_empty() && scene.stl.is_empty() && scene.nurbs.is_empty() && !options.visible_only {
            return Err(invalid(
                "Nothing to export: the selection has no mesh geometry",
                "Name mesh objects in 'objects', or omit it to export the whole scene.",
            ));
        }
        let bytes = match format {
            Format::Obj if scene.pieces.is_empty() && scene.nurbs.is_empty() => {
                warnings.push("OBJ Export: No information to write".to_owned());
                0
            }
            Format::Obj => write_obj_files(ctx, &path, &options, &scene, &mut outputs, &mut HashSet::new(), &mut warnings)?,
            Format::Stl if options.batch => {
                let mut total = 0;
                let mut files = Vec::with_capacity(scene.stl.len());
                let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                for piece in &scene.stl {
                    let safe: String = piece.name.chars()
                        .map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | ' ') { '_' } else { c })
                        .collect();
                    let file = path.with_file_name(format!("{stem}{safe}.stl"));
                    dangling(ctx, &file)?;
                    let destination = ctx.files.destination(&file)?;
                    let (output, len, ()) = stage_encoded(&destination, |out| {
                        write_stl(out, std::iter::once(piece.view()), options.ascii)
                    })?;
                    total += len;
                    files.push(destination.to_string_lossy().into_owned());
                    outputs.push(output);
                }
                result.insert("files".into(), json!(files));
                total
            }
            Format::Stl => {
                let (output, len, ()) = stage_encoded(&path, |out| {
                    write_stl(out, scene.stl.iter().map(StlPart::view), options.ascii)
                })?;
                outputs.push(output);
                len
            }
            _ => {
                let (output, len, ()) = stage_encoded(&path, |out| write_ply(out, &scene.pieces, &scene.properties, &options))?;
                outputs.push(output);
                len
            }
        };
        (bytes, scene.objects)
    };
    let publish = ba_core::dom::file_phase("model.publish");
    ctx.files.publish(outputs)?;
    drop(publish);
    result.insert("path".into(), json!(path_text));
    result.insert("format".into(), json!(format.name()));
    result.insert("bytes".into(), json!(bytes));
    result.insert("objects".into(), json!(objects));
    result.insert("apply_modifiers".into(), json!(selection.apply_modifiers));
    if !warnings.is_empty() {
        let mut seen = HashSet::new();
        let distinct: Vec<_> = warnings.iter().filter(|warning| seen.insert(warning.as_str())).collect();
        result.insert("warnings".into(), json!(distinct));
    }
    result.insert("elapsed_ms".into(), elapsed_ms(started));
    Ok(Value::Object(result))
}

/// One OBJ file and library per frame.
#[allow(clippy::too_many_arguments)]
fn sequence(
    ctx: &mut NativeContext<'_>,
    path: &Path,
    options: &Options,
    selection: &Selection,
    span: (i64, i64),
    outputs: &mut Vec<Output>,
    warnings: &mut Vec<String>,
    result: &mut Map<String, Value>,
) -> Result<(u64, Vec<String>), CommandError> {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "export".into());
    let base = stem.trim_end_matches('#');
    let digits = if base.len() == stem.len() { 4 } else { stem.len() - base.len() };
    let directory = path.parent().unwrap_or(Path::new("."));
    let checkpoint = ctx.engine.checkpoint();
    let mut total = 0;
    let mut files = Vec::new();
    let mut objects = Vec::new();
    let mut written = HashSet::new();
    let frames = (span.0..=span.1).try_for_each(|frame| {
        let frame = i32::try_from(frame).map_err(|_| failed("frame out of range"))?;
        ctx.engine.frame_set(frame)?;
        let scene = read_scene(ctx, Format::Obj, options, selection, warnings)?;
        let sign = if frame < 0 { "-" } else { "" };
        let number = frame.unsigned_abs();
        let file = ctx.files.destination(&directory.join(format!("{base}{sign}{number:0digits$}.obj")))?;
        if !scene.pieces.is_empty() || !scene.nurbs.is_empty() {
            total += write_obj_files(ctx, &file, options, &scene, outputs, &mut written, warnings)?;
            files.push(file.to_string_lossy().into_owned());
        }
        objects = scene.objects;
        Ok::<_, CommandError>(())
    });
    let restored = ctx.engine.restore(&checkpoint);
    frames?;
    restored?;
    result.insert("files".into(), json!(files));
    Ok((total, objects))
}

fn write_obj_files(
    ctx: &NativeContext<'_>,
    path: &Path,
    options: &Options,
    scene: &Scene,
    outputs: &mut Vec<Output>,
    written: &mut HashSet<PathBuf>,
    warnings: &mut Vec<String>,
) -> Result<u64, CommandError> {
    let directory = path.parent().unwrap_or(Path::new("."));
    let library = options.materials.then(|| sidecar(ctx, path, "mtl")).transpose()?;
    let mtl_name = library.as_ref().map_or("", |(_, name)| name.as_str());
    if !mtl_name.is_empty() && !super::obj::representable(mtl_name) {
        super::scene::append_warnings(
            warnings,
            [format!("an OBJ line cannot name '{mtl_name}': readers will not find the material library")],
        );
    }
    let (output, len, ()) = stage_encoded(path, |out| {
        out.write_all(b"# Baku OBJ\n")?;
        if !mtl_name.is_empty() {
            writeln!(out, "mtllib {}", super::obj::line_name(mtl_name))?;
        }
        if options.path_mode.is_some() {
            write_obj::<false>(out, &scene.pieces, &scene.nurbs, options)
        } else {
            write_obj::<true>(out, &scene.pieces, &scene.nurbs, options)
        }
    })?;
    outputs.push(output);
    if let Some((mtl_path, _)) = library {
        let blend = ctx.engine.file_path();
        let mut images = Images {
            blend_directory: Path::new(&blend).parent().map(Path::to_owned).unwrap_or_default(),
            directory: directory.to_owned(),
            mode: options.path_mode,
            names: HashMap::new(),
            sidecars: Vec::new(),
        };
        let blend_name = Path::new(&blend).file_name().map_or("None".into(), |n| n.to_string_lossy());
        let mut library = format!("# Baku MTL File: '{blend_name}'\n# www.blender.org\n");
        let mut materials: Vec<&(String, Handle)> = scene.materials.iter().collect();
        materials.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, material) in materials {
            library.push_str("\nnewmtl ");
            library.push_str(name);
            library.push('\n');
            library.push_str(&material_body(ctx.engine, &*ctx.files, *material, options.pbr, &mut images)?);
        }
        outputs.push(Output::bytes(mtl_path, library.into_bytes()));
        for (file, data) in images.sidecars {
            let destination = ctx.files.destination(&file)?;
            if destination != path && written.insert(destination.clone()) {
                outputs.push(Output::bytes(destination, data));
            }
        }
    }
    Ok(len)
}

// ---- reading the scene ----

/// The objects a render or viewport shows, by their view layer.
fn shown(engine: &NativeEngine, render: bool) -> Result<HashSet<u64>, CommandError> {
    let view = engine.value(engine.view_layer()?)?;
    let hidden_collection = if render { 4 } else { 1 };
    let mut todo: Vec<_> = view.list("layer_collections").map(|node| (node, 0, 0)).collect();
    let mut seen = HashSet::new();
    let mut visible = HashSet::new();
    while let Some((node, inherited, collection_flags)) = todo.pop() {
        if !seen.insert(node.old()) {
            continue;
        }
        let flags = node.int("flag") | inherited;
        if flags & 16 != 0 {
            continue;
        }
        let Some(collection) = node.follow("collection") else { continue };
        let collection_flags = collection_flags | collection.int("flag");
        if collection_flags & hidden_collection == 0 && (render || flags & 128 == 0) {
            visible.extend(collection.list("gobject").map(|entry| entry.ptr("ob")));
        }
        todo.extend(node.list("layer_collections").map(|child| (child, flags, collection_flags)));
    }
    if !render {
        for base in view.list("object_bases") {
            if base.int("flag") & (1 << 8) != 0 {
                visible.remove(&base.ptr("object"));
            }
        }
    }
    Ok(visible)
}

/// The scene's objects the request names, in view-layer order.
fn candidates(engine: &NativeEngine, options: &Options, selection: &Selection) -> Result<Vec<(Handle, String)>, CommandError> {
    let root = match &options.collection {
        Some(name) => engine.find(Kind::Collection, name)?,
        None => engine
            .ptr(engine.active_scene()?, "master_collection")?
            .ok_or_else(|| failed("the scene has no collection"))?,
    };
    let members = ba_core::dom::deformable::collection_objects(engine.value(root)?);
    let order: HashMap<u64, usize> = engine
        .value(engine.view_layer()?)?
        .list("object_bases")
        .enumerate()
        .map(|(at, base)| (base.ptr("object"), at))
        .collect();
    let selected = if options.selected_only {
        Some(engine.selected_objects()?.into_iter().map(|h| h.old()).collect::<HashSet<_>>())
    } else {
        None
    };
    let visible = if options.visible_only {
        let mut visible = shown(engine, options.render)?;
        let bit = if options.render { 4 } else { 1 };
        visible.retain(|&old| engine.document().get(old).is_some_and(|object| object.int("visibility_flag") & bit == 0));
        Some(visible)
    } else {
        None
    };
    let mut wanted: HashSet<&str> = selection.objects.iter().map(String::as_str).collect();
    let mut rows = Vec::new();
    for object in engine.items(Kind::Object) {
        let old = object.old();
        if !members.contains(&old) {
            continue;
        }
        let name = engine.value(object)?.id_name().to_owned();
        if !selection.objects.is_empty() && !wanted.remove(name.as_str()) {
            continue;
        }
        if selected.as_ref().is_some_and(|selected| !selected.contains(&old))
            || visible.as_ref().is_some_and(|visible| !visible.contains(&old))
        {
            continue;
        }
        rows.push((order.get(&old).copied().unwrap_or(usize::MAX), object, name));
    }
    if !wanted.is_empty() {
        let mut missing: Vec<&str> = wanted.into_iter().collect();
        missing.sort_unstable();
        return Err(CommandError::new(ErrorCode::NotFound, format!("Objects not found: {}", missing.join(", ")))
            .with_hint("Use scene.inspect to list exact object names, or omit 'objects' to export the whole scene.")
            .with_details(json!({"missing": missing})));
    }
    rows.sort_by_key(|row| row.0);
    Ok(rows.into_iter().map(|(_, object, name)| (object, name)).collect())
}

fn read_scene(
    ctx: &mut NativeContext<'_>,
    format: Format,
    options: &Options,
    selection: &Selection,
    warnings: &mut Vec<String>,
) -> Result<Scene, CommandError> {
    let _extract = ba_core::dom::file_phase("model.extract");
    let rows = candidates(ctx.engine, options, selection)?;
    // Instances exist only in the evaluated scene.
    let instancing = rows.iter().any(|(object, _)| {
        ctx.engine.value(*object).is_ok_and(|value| {
            value.int("transflag") & INSTANCING != 0
                || value.ptr("particlesystem.first") != 0
                || options.apply && value.list("modifiers").any(|m| m.ty() == "NodesModifierData")
        })
    });
    if instancing {
        ctx.engine.depsgraph_update()?;
    }
    let engine = &*ctx.engine;
    if !engine.is_dirty() {
        super::scene::append_warnings(warnings, engine.warnings());
    }
    let snapshot = instancing.then(|| engine.snapshot());
    let mut scene = Scene::default();
    let mut materials = HashMap::new();
    let mut authored = HashSet::new();
    for (object, name) in &rows {
        if let Some(snapshot) = &snapshot
            && let Some(id) = engine.object_entity_id(name)
        {
            authored.insert(id);
            // An object instanced by its parent is not drawn in its own place.
            if options.visible_only
                && snapshot.entity(id).is_some_and(|entity| entity.visibility == 0 && entity.flags & AUTHORED_HIDDEN == 0)
            {
                continue;
            }
        }
        let value = engine.value(*object)?;
        let kind = value.int("type");
        if !(MESH..=MBALL).contains(&kind) {
            continue;
        }
        if value.list("modifiers").any(|m| m.ty() == "ArmatureModifierData") {
            warnings.push(format!("'{name}': its skin is not exported; the mesh is written in its current pose"));
        }
        let matrix = if options.apply_transform {
            let world = match engine.standalone_world_matrix(*object)? {
                Some(world) => world,
                None => engine.object_world_matrix(*object)?,
            };
            options.file_from_world * Mat4::from_cols_array(&world)
        } else {
            options.file_from_world
        };
        if kind == CURVE && format == Format::Obj {
            let curve = value.follow("data");
            let count = curve.map_or(0, |c| c.list("nurb").count());
            let compatible = curve.is_some_and(|c| c.list("nurb").all(|nu| nu.int("type") & 7 != 1 && nu.int("pntsv") == 1));
            if options.nurbs && compatible {
                let world = if options.apply_transform {
                    matrix
                } else {
                    options.file_from_world * Mat4::from_cols_array(&engine.object_world_matrix(*object)?)
                };
                scene.nurbs.push(Nurbs { name: name.clone(), matrix: world, splines: splines(curve) });
                scene.objects.push(name.clone());
                continue;
            }
            if count == 0 {
                continue;
            }
        }
        if format == Format::Stl
            && let Some((_, columns)) = engine.object_authored_polygon_columns(*object, options.apply)?
            && StlView::packed(&columns).is_some_and(StlView::valid)
        {
            scene.stl.push(StlPart {
                name: super::obj::element_name(name),
                matrix,
                geometry: StlGeometry::Packed(columns),
            });
            scene.objects.push(name.clone());
            continue;
        }
        let mut slots = Vec::new();
        let slots_arg = (options.materials || options.material_groups).then_some(&mut slots);
        let read = if options.apply && options.render {
            engine.object_render_polygon_mesh(*object, warnings, slots_arg)?
        } else {
            engine.object_polygon_mesh_in(*object, options.apply, warnings, slots_arg)?
        };
        let Some(read) = read else { continue };
        // Only the OBJ writer takes the geometry of other object types whole.
        if kind != MESH && format != Format::Obj && read.mesh.face_count() == 0 {
            continue;
        }
        if format == Format::Stl {
            scene.stl.push(StlPart {
                name: super::obj::element_name(name),
                matrix,
                geometry: StlGeometry::Mesh(read.mesh),
            });
        } else {
            let data = value.follow("data").map(|d| d.id_name().to_owned()).unwrap_or_default();
            let piece = piece(engine, name, data, (read.mesh, read.source_old), matrix, &slots, options, &mut scene, &mut materials)?;
            scene.pieces.push(piece);
        }
        scene.objects.push(name.clone());
    }
    if let Some(snapshot) = &snapshot {
        instances(engine, snapshot, &authored, format, selection, options, &mut scene, &mut materials, warnings)?;
    }
    Ok(scene)
}

#[allow(clippy::too_many_arguments)]
fn piece(
    engine: &NativeEngine,
    name: &str,
    data: String,
    (mesh, source): (Arc<Mesh>, u64),
    matrix: Mat4,
    slots: &[Option<Handle>],
    options: &Options,
    scene: &mut Scene,
    materials: &mut HashMap<u64, String>,
) -> Result<Piece, CommandError> {
    let mut names = Vec::new();
    if options.materials || options.material_groups {
        for slot in slots {
            let Some(handle) = *slot else {
                names.push(String::new());
                continue;
            };
            let file_name = match materials.get(&handle.old()) {
                Some(found) => found.clone(),
                None => {
                    let file_name = super::obj::material_name(engine.value(handle)?.id_name());
                    materials.insert(handle.old(), file_name.clone());
                    scene.materials.push((file_name.clone(), handle));
                    file_name
                }
            };
            names.push(file_name);
        }
    }
    let source = engine.document().get(source).filter(|value| value.ty() == "Mesh");
    let uv_name = source.map(|s| s.string("active_uv_map_attribute").to_owned()).unwrap_or_default();
    let color_name = source.map(|s| s.string("active_color_attribute").to_owned()).unwrap_or_default();
    let mut custom = Vec::new();
    if options.ply && options.attributes {
        let property = |properties: &mut Vec<String>, name: String| {
            properties.iter().position(|p| *p == name).unwrap_or_else(|| {
                properties.push(name);
                properties.len() - 1
            })
        };
        for (group, group_name) in mesh.vertex_groups.iter().enumerate() {
            custom.push((property(&mut scene.properties, group_name.clone()), Column::Group(group as u32)));
        }
        if let Some(source) = source {
            for info in NativeEngine::mesh_attributes_from_data(source)? {
                if info.domain != "POINT"
                    || info.len != mesh.positions.len()
                    || info.name.starts_with('.')
                    || info.name == "position"
                    || info.name == color_name
                    || info.name == uv_name
                {
                    continue;
                }
                let (stride, suffixes): (usize, &[(&str, usize)]) = match info.data_type {
                    "FLOAT" | "INT8" | "INT" | "BOOLEAN" => (1, &[("", 0)]),
                    "INT16_2D" | "INT32_2D" | "FLOAT2" => (2, &[("_x", 0), ("_y", 1)]),
                    "FLOAT_VECTOR" => (3, &[("_x", 0), ("_y", 1), ("_z", 2)]),
                    "BYTE_COLOR" | "FLOAT_COLOR" => (4, &[("_r", 0), ("_g", 1), ("_b", 2), ("_a", 3)]),
                    "QUATERNION" => (4, &[("_x", 1), ("_y", 2), ("_z", 3), ("_w", 0)]),
                    _ => continue,
                };
                let values = match NativeEngine::mesh_attribute_column(source, &info.name)? {
                    Some(MeshAttributeColumn::Floats(values)) => values,
                    Some(MeshAttributeColumn::Ints(values)) => values.into_iter().map(|v| v as f32).collect(),
                    None => continue,
                };
                if values.len() != mesh.positions.len() * stride {
                    continue;
                }
                for &(suffix, component) in suffixes {
                    let name = format!("{}{suffix}", info.name);
                    custom.push((property(&mut scene.properties, name), Column::Values { values: values.clone(), stride, component }));
                }
            }
        }
    }
    let packed_normals = if !options.ply && options.triangulate && mesh.corner_verts.len() != 3 * mesh.face_count() {
        source_corner_normal_pairs(engine.document(), &mesh)?
    } else {
        None
    };
    Ok(Piece {
        name: super::obj::element_name(name),
        data: super::obj::element_name(&data),
        mesh,
        packed_normals,
        matrix,
        materials: names,
        uv_name,
        color_name,
        custom,
    })
}

/// Objects the evaluated scene adds: collection, vertex, face and particle
/// instances and those Geometry Nodes leaves unrealized.
#[allow(clippy::too_many_arguments)]
fn instances(
    engine: &NativeEngine,
    snapshot: &ba_scene_graph::Snapshot,
    authored: &HashSet<ba_scene_graph::Id>,
    format: Format,
    selection: &Selection,
    options: &Options,
    scene: &mut Scene,
    materials: &mut HashMap<u64, String>,
    warnings: &mut Vec<String>,
) -> Result<(), CommandError> {
    let selected = if options.selected_only {
        Some(
            engine
                .selected_objects()?
                .into_iter()
                .map(|h| engine.value(h).map(|v| v.id_name().to_owned()))
                .collect::<Result<HashSet<_>, _>>()?,
        )
    } else {
        None
    };
    let entity_name = |handle| super::scene::resource_name(snapshot.bytes(handle)).unwrap_or_default();
    let mut shared: HashMap<[u8; 16], Arc<Mesh>> = HashMap::new();
    for entity in ba_core::scene::entities(snapshot) {
        if authored.contains(&entity.id) || entity.visibility == 0 || entity.geometry == [0; 16] {
            continue;
        }
        let name = entity_name(entity.name);
        let owner = snapshot.entity(entity.parent).map(|parent| entity_name(parent.name));
        let chosen = |set: &dyn Fn(&str) -> bool| set(&name) || owner.as_deref().is_some_and(set);
        if !selection.objects.is_empty() && !chosen(&|n| selection.objects.iter().any(|o| o == n))
            || selected.as_ref().is_some_and(|selected| !chosen(&|n| selected.contains(n)))
        {
            continue;
        }
        let Some(view) = snapshot.mesh_view(entity.geometry) else { continue };
        let object = engine.find(Kind::Object, &name).ok();
        let mut slots = Vec::new();
        let authored_mesh = object
            .map(|object| {
                let slots = (options.materials || options.material_groups).then_some(&mut slots);
                engine.object_polygon_mesh_in(object, options.apply, warnings, slots)
            })
            .transpose()?
            .flatten()
            .map(|read| (read.mesh, read.source_old))
            .filter(|(mesh, _)| mesh.positions.len() == view.positions.len());
        let (mesh, source) = match authored_mesh {
            Some(found) => found,
            None => (match shared.get(&entity.geometry) {
                Some(mesh) => mesh.clone(),
                None => {
                    let words = |bytes: &[u8]| -> [[u8; 4]; 3] {
                        std::array::from_fn(|i| std::array::from_fn(|b| bytes[i * 4 + b]))
                    };
                    let positions: Vec<[f32; 3]> =
                        view.positions.iter().map(|p| words(p).map(f32::from_le_bytes)).collect();
                    let corner_verts: Vec<i32> =
                        view.indices.iter().flat_map(|t| words(t).map(i32::from_le_bytes)).collect();
                    let face_offsets: Vec<i32> = (0..=view.indices.len()).map(|i| (i * 3) as i32).collect();
                    let normals = if format == Format::Stl {
                        Vec::new()
                    } else {
                        ba_blend::mesh::vertex_normals(&positions, &corner_verts, &face_offsets, None)
                            .map_err(|error| failed(error.to_string()))?
                    };
                    let mesh = Arc::new(Mesh {
                        positions: positions.into(),
                        corner_verts: corner_verts.into(),
                        face_offsets: face_offsets.into(),
                        normals: normals.into(),
                        ..Mesh::default()
                    });
                    shared.insert(entity.geometry, mesh.clone());
                    mesh
                }
            }, 0),
        };
        let matrix = if options.apply_transform {
            options.file_from_world * super::model::matrix(&entity.transform)
        } else {
            options.file_from_world
        };
        if format == Format::Stl {
            scene.stl.push(StlPart {
                name: super::obj::element_name(&name),
                matrix,
                geometry: StlGeometry::Mesh(mesh),
            });
        } else {
            let piece = piece(engine, &name, name.clone(), (mesh, source), matrix, &slots, options, scene, materials)?;
            scene.pieces.push(piece);
        }
        scene.objects.push(name);
    }
    Ok(())
}

fn splines(curve: Option<ba_blend::Value<'_>>) -> Vec<Spline> {
    let Some(curve) = curve else { return Vec::new() };
    curve
        .list("nurb")
        .map(|nurb| {
            let kind = nurb.int("type") & 7;
            // CU_POLY draws straight segments whatever its stored order.
            let order = if kind == 0 { 2 } else { nurb.int("orderu").max(2) as usize };
            let count = nurb.int("pntsu").max(0) as usize;
            let cyclic = nurb.int("flagu") & 1 != 0;
            let points: Vec<[f32; 3]> = nurb
                .array("bp")
                .take(count)
                .map(|point| {
                    let [x, y, z, _] = point.floats::<4>("vec");
                    [x, y, z]
                })
                .collect();
            let knots = points.len() + order + usize::from(cyclic) * (order - 1);
            let custom_knots = (nurb.int("flagu") & 8 != 0)
                .then(|| nurb.data("knotsu"))
                .flatten()
                .map(|bytes| bytes.as_chunks::<4>().0.iter().take(knots).map(|b| f32::from_le_bytes(*b)).collect::<Vec<_>>())
                .filter(|values| values.len() == knots);
            Spline { degree: order - 1, order, cyclic, flag: nurb.int("flagu"), points, custom_knots }
        })
        .filter(|spline| !spline.points.is_empty())
        .collect()
}

// ---- materials ----

struct Images {
    blend_directory: PathBuf,
    directory: PathBuf,
    mode: Option<PathMode>,
    /// The path the library writes for each image.
    names: HashMap<u64, Option<String>>,
    /// Files written beside the library.
    sidecars: Vec<(PathBuf, Vec<u8>)>,
}

fn normalized(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// `BLI_path_relative_to` with walking up.
fn relative(path: &Path, base: &Path) -> Option<String> {
    let (mut path_parts, mut base_parts) = (path.components().peekable(), base.components().peekable());
    let mut common = 0;
    while path_parts.peek().is_some() && path_parts.peek() == base_parts.peek() {
        path_parts.next();
        base_parts.next();
        common += 1;
    }
    if common == 0 {
        return None;
    }
    let mut out = PathBuf::new();
    for _ in base_parts {
        out.push("..");
    }
    out.extend(path_parts);
    Some(out.to_string_lossy().into_owned())
}

/// The frame number Blender puts in an image sequence's file name.
fn sequence_frame(path: &str, frame: i64) -> String {
    let stem_end = path.rfind('.').filter(|&dot| !path[dot..].contains('/')).unwrap_or(path.len());
    let digits = path[..stem_end].bytes().rev().take_while(u8::is_ascii_digit).count();
    let start = stem_end - digits;
    format!("{}{frame:0digits$}{}", &path[..start], &path[stem_end..])
}

impl Images {
    fn name(
        &mut self,
        engine: &NativeEngine,
        files: &dyn FileHost,
        image: Handle,
        frame: i64,
    ) -> Result<Option<String>, CommandError> {
        if let Some(found) = self.names.get(&image.old()) {
            return Ok(found.clone());
        }
        let value = engine.value(image)?;
        let mut raw = engine.image_filepath(image)?;
        let packed = value.ptr("packedfiles.first") != 0 || value.ptr("packedfile") != 0;
        let found = match self.mode {
            None => {
                let bytes = super::export::portable_image(engine, files, image)
                    .map_err(|error| failed(format!("texture '{}': {}", value.id_name(), error.message)))?;
                let extension = match image::guess_format(&bytes) {
                    Ok(image::ImageFormat::Jpeg) => "jpg",
                    Ok(image::ImageFormat::WebP) => "webp",
                    _ => "png",
                };
                let clean = super::obj::line_name(value.id_name()).replace(['/', '\\', ' '], "_");
                let mut file = if clean.to_ascii_lowercase().ends_with(&format!(".{extension}")) {
                    clean
                } else {
                    format!("{clean}.{extension}")
                };
                if self.sidecars.iter().any(|(path, _)| path.file_name().is_some_and(|n| n == file.as_str())) {
                    file = format!("{}_{file}", self.sidecars.len());
                }
                self.sidecars.push((self.directory.join(&file), bytes));
                Some(file)
            }
            Some(_) if raw.is_empty() => None,
            Some(mode) => {
                if value.int("source") == 2 {
                    raw = sequence_frame(&raw, frame);
                }
                if packed {
                    // A packed image is named as a file beside the library.
                    raw = Path::new(&raw).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(raw);
                }
                let is_relative = raw.starts_with("//");
                let absolute = normalized(&match raw.strip_prefix("//") {
                    Some(rest) => self.blend_directory.join(rest),
                    None => self.blend_directory.join(&raw),
                });
                let base = |path: &Path| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let written = match mode {
                    PathMode::Copy => {
                        let name = base(&absolute);
                        let destination = self.directory.join(&name);
                        let data = if packed {
                            engine.image_packed_bytes(image)?
                        } else if absolute != destination && absolute.is_file() {
                            Some(files.read(&absolute)?)
                        } else {
                            None
                        };
                        if let Some(data) = data {
                            self.sidecars.push((destination, data));
                        }
                        name
                    }
                    PathMode::Strip => base(&absolute),
                    _ => {
                        let inside = absolute.starts_with(&self.directory);
                        let relative_path = mode == PathMode::Relative
                            || mode == PathMode::Match && is_relative
                            || mode == PathMode::Auto && inside;
                        relative_path
                            .then(|| relative(&absolute, &self.directory))
                            .flatten()
                            .unwrap_or_else(|| absolute.to_string_lossy().into_owned())
                    }
                };
                Some(written.replace('\\', "/"))
            }
        };
        self.names.insert(image.old(), found.clone());
        Ok(found)
    }
}

/// A material's `.mtl` statements after `newmtl`.
fn material_body(
    engine: &NativeEngine,
    files: &dyn FileHost,
    material: Handle,
    pbr: bool,
    images: &mut Images,
) -> Result<String, CommandError> {
    use std::fmt::Write as _;
    let value = engine.value(material)?;
    let mut roughness = value.float("roughness");
    let mut specular = value.float("spec");
    let mut metallic = value.float("metallic");
    let mut alpha = value.float("a");
    let mut color = [value.float("r"), value.float("g"), value.float("b")];
    let tree = engine.node_tree(material)?;
    let bsdf = match tree {
        Some(tree) => engine.nodes(tree)?.into_iter().find_map(|node| {
            if kind_of(engine, node) != "ShaderNodeOutputMaterial" {
                return None;
            }
            source_of(engine, tree, node, "Surface")
                .map(|(source, _)| source)
                .filter(|&source| kind_of(engine, source) == "ShaderNodeBsdfPrincipled")
        }),
        None => None,
    };
    let float = |node: Handle, socket: &str| socket_value(engine, node, socket).and_then(|v| v.as_f64()).map(|v| v as f32);
    let rgb = |node: Handle, socket: &str| super::scene::floats::<3>(socket_value(engine, node, socket));
    let (mut ior, mut emission, mut strength) = (1.0f32, [0.0f32; 3], 0.0f32);
    let [mut sheen, mut coat, mut coat_roughness, mut anisotropic, mut rotation, mut transmission] = [-1.0f32; 6];
    if let Some(bsdf) = bsdf {
        roughness = float(bsdf, "Roughness").unwrap_or(roughness);
        specular = float(bsdf, "Specular IOR Level").unwrap_or(specular);
        metallic = float(bsdf, "Metallic").unwrap_or(metallic);
        ior = float(bsdf, "IOR").unwrap_or(ior);
        alpha = float(bsdf, "Alpha").unwrap_or(alpha);
        color = rgb(bsdf, "Base Color").unwrap_or(color);
        strength = float(bsdf, "Emission Strength").unwrap_or(0.0);
        emission = rgb(bsdf, "Emission Color").unwrap_or(emission);
        sheen = float(bsdf, "Sheen Weight").unwrap_or(sheen);
        coat = float(bsdf, "Coat Weight").map_or(coat, |v| v * 4.0);
        coat_roughness = float(bsdf, "Coat Roughness").unwrap_or(coat_roughness);
        anisotropic = float(bsdf, "Anisotropic").unwrap_or(anisotropic);
        rotation = float(bsdf, "Anisotropic Rotation").unwrap_or(rotation);
        transmission = float(bsdf, "Transmission Weight").unwrap_or(transmission);
    }
    let emission = emission.map(|v| v * strength);
    let transparent = alpha != 1.0;
    let illum = if specular == 0.0 {
        1
    } else if metallic > 0.0 {
        if transparent { 6 } else { 3 }
    } else if transparent {
        9
    } else {
        2
    };

    // The linked image of each map, with its mapping and normal strength.
    const MAPS: [(&str, &str); 10] = [
        ("map_Kd", "Base Color"),
        ("map_Pm", "Metallic"),
        ("map_Ks", "Specular IOR Level"),
        ("map_Ns", "Roughness"),
        ("map_Pr", "Roughness"),
        ("map_Ps", "Sheen Weight"),
        ("map_refl", "Metallic"),
        ("map_Ke", "Emission Color"),
        ("map_d", "Alpha"),
        ("map_Bump", "Normal"),
    ];
    let mut maps: [Option<String>; 10] = Default::default();
    if let (Some(tree), Some(bsdf)) = (tree, bsdf) {
        for (slot, (key, socket)) in maps.iter_mut().zip(MAPS) {
            if pbr && matches!(key, "map_Ns" | "map_refl") || !pbr && matches!(key, "map_Pm" | "map_Pr" | "map_Ps") {
                continue;
            }
            if key == "map_Ke" && strength == 0.0 {
                continue;
            }
            let Some((mut texture, _)) = source_of(engine, tree, bsdf, socket) else { continue };
            let mut bump = None;
            if key == "map_Bump" {
                if kind_of(engine, texture) != "ShaderNodeNormalMap" {
                    continue;
                }
                bump = float(texture, "Strength");
                let Some((source, _)) = source_of(engine, tree, texture, "Color") else { continue };
                texture = source;
            }
            if kind_of(engine, texture) != "ShaderNodeTexImage" {
                continue;
            }
            let Some(image) = engine.ptr(texture, "image")? else { continue };
            let frame = engine.value(texture)?.follow("storage").map_or(0, |s| s.int("iuser.framenr"));
            let Some(path) = images.name(engine, files, image, frame)? else { continue };
            let mut options = String::new();
            if let Some((mapping, _)) = source_of(engine, tree, texture, "Vector")
                && kind_of(engine, mapping) == "ShaderNodeMapping"
            {
                let mut option = |flag: &str, socket: &str, default: [f32; 3]| {
                    if let Some(v) = rgb(mapping, socket)
                        && v != default
                    {
                        let _ = write!(options, " {flag} {} {} {}", v[0], v[1], v[2]);
                    }
                };
                option("-o", "Location", [0.0; 3]);
                option("-s", "Scale", [1.0; 3]);
            }
            if let Some(bump) = bump.filter(|&b| b > 0.0001) {
                let _ = write!(options, " -bm {bump:.6}");
            }
            *slot = Some(format!("{key}{options} {path}\n"));
        }
    }
    let mapped = |key: &str| MAPS.iter().zip(&maps).any(|(m, v)| m.0 == key && v.is_some());

    let mut out = String::new();
    let mut scalar = |out: &mut String, key: &str, v: f32| {
        let _ = writeln!(out, "{key} {v:.6}");
    };
    let triple = |out: &mut String, key: &str, v: [f32; 3]| {
        let _ = writeln!(out, "{key} {:.6} {:.6} {:.6}", v[0], v[1], v[2]);
    };
    if !pbr {
        if !mapped("map_Ns") {
            let exponent = 1.0 - roughness;
            scalar(&mut out, "Ns", exponent * (exponent * 1000.0));
        }
        triple(&mut out, "Ka", [if metallic != 0.0 { metallic } else { 1.0 }; 3]);
    }
    if !mapped("map_Kd") {
        triple(&mut out, "Kd", color);
    }
    if !mapped("map_Ks") {
        triple(&mut out, "Ks", [specular; 3]);
    }
    if !mapped("map_Ke") {
        triple(&mut out, "Ke", emission);
    }
    scalar(&mut out, "Ni", ior);
    if !mapped("map_d") {
        scalar(&mut out, "d", alpha);
    }
    let _ = writeln!(out, "illum {illum}");
    if pbr {
        for (key, map, v) in [
            ("Pr", "map_Pr", roughness),
            ("Pm", "map_Pm", metallic),
            ("Ps", "map_Ps", sheen),
            ("Pc", "", coat),
            ("Pcr", "", coat_roughness),
            ("aniso", "", anisotropic),
            ("anisor", "", rotation),
        ] {
            if !mapped(map) && v >= 0.0 {
                scalar(&mut out, key, v);
            }
        }
        if transmission > 0.0 {
            triple(&mut out, "Tf", [transmission; 3]);
        }
    }
    out.extend(maps.into_iter().flatten());
    Ok(out)
}

// ---- formatting ----

/// Format `jobs` in parallel rounds, each into its own buffer, and write them in order.
fn stream<J: Sync>(out: &mut impl Write, jobs: &[J], run: impl Fn(&J, &mut Vec<u8>) + Sync) -> io::Result<()> {
    let width = rayon::current_num_threads() * 2;
    let mut buffers = vec![Vec::new(); width.min(jobs.len())];
    for round in jobs.chunks(width) {
        round.par_iter().zip(&mut buffers[..round.len()]).for_each(|(job, buffer)| {
            buffer.clear();
            run(job, buffer);
        });
        for buffer in &buffers[..round.len()] {
            out.write_all(buffer)?;
        }
    }
    Ok(())
}

fn chunks(count: usize) -> impl Iterator<Item = Range<usize>> {
    (0..count).step_by(CHUNK).map(move |start| start..(start + CHUNK).min(count))
}

fn push_int(out: &mut Vec<u8>, mut value: u64) {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.extend_from_slice(&digits[at..]);
}

/// `value` with `DIGITS` decimals, rounded as `printf` rounds it: an `f32`
/// times a power of ten up to 1e6 is exact in `f64`.
fn push_fixed<const DIGITS: u32>(out: &mut Vec<u8>, value: f32) {
    let unit = 10u64.pow(DIGITS);
    let scaled = (f64::from(value).abs() * unit as f64).round_ties_even();
    if !(scaled < 9e15) {
        let _ = write!(out, "{:.*}", DIGITS as usize, value);
        return;
    }
    if value.is_sign_negative() {
        out.push(b'-');
    }
    let scaled = scaled as u64;
    push_int(out, scaled / unit);
    out.push(b'.');
    let mut fraction = scaled % unit;
    let start = out.len();
    out.resize(start + DIGITS as usize, b'0');
    for slot in out[start..].iter_mut().rev() {
        *slot = b'0' + (fraction % 10) as u8;
        fraction /= 10;
    }
}

// ---- mesh columns ----

fn face_range(mesh: &Mesh, face: usize) -> Range<usize> {
    mesh.face_offsets[face] as usize..mesh.face_offsets[face + 1] as usize
}

fn uv_values<'a>(piece: &'a Piece, mesh: &'a Mesh) -> &'a [[f32; 2]] {
    let values: &[[f32; 2]] = match mesh.uv_map(&piece.uv_name) {
        Some(layer) if !piece.uv_name.is_empty() => &layer.values,
        _ => &mesh.uvs,
    };
    if values.len() == mesh.corner_verts.len() { values } else { &[] }
}

/// The active colour per vertex; a corner colour is averaged.
fn point_colors<'a>(piece: &Piece, mesh: &'a Mesh) -> Option<Cow<'a, [[f32; 4]]>> {
    let layer: &ColorAttribute = mesh.colors.iter().find(|c| c.name == piece.color_name)?;
    match layer.domain {
        MeshDomain::Point if layer.values.len() == mesh.positions.len() => Some(Cow::Borrowed(&layer.values)),
        MeshDomain::Corner if layer.values.len() == mesh.corner_verts.len() => {
            let mut sums = vec![[0.0f32; 4]; mesh.positions.len()];
            let mut counts = vec![0u32; mesh.positions.len()];
            for (&vertex, color) in mesh.corner_verts.iter().zip(&layer.values) {
                for (sum, v) in sums[vertex as usize].iter_mut().zip(color) {
                    *sum += v;
                }
                counts[vertex as usize] += 1;
            }
            for (sum, &count) in sums.iter_mut().zip(&counts) {
                if count > 1 {
                    *sum = sum.map(|v| v / count as f32);
                }
            }
            Some(Cow::Owned(sums))
        }
        _ => None,
    }
}

/// Edges no face uses.
fn loose_edges(mesh: &Mesh) -> impl Iterator<Item = [i32; 2]> + '_ {
    let mut used = vec![false; mesh.edges.len()];
    for &edge in &mesh.corner_edges {
        if let Some(slot) = used.get_mut(edge as usize) {
            *slot = true;
        }
    }
    mesh.edges.iter().zip(used).filter(|(_, used)| !used).map(|(&edge, _)| edge)
}

fn vertex_normals(mesh: &Mesh) -> Result<Cow<'_, [[f32; 3]]>, CommandError> {
    Ok(match &mesh.custom_normals {
        Some(CustomNormals::Float(MeshDomain::Point, values)) => Cow::Borrowed(values),
        Some(_) => Cow::Owned(ba_core::dom::api_mesh_normals(mesh, "POINT")?),
        None if mesh.normals.len() == mesh.positions.len() => Cow::Borrowed(&mesh.normals),
        None => Cow::Owned(
            ba_blend::mesh::vertex_normals(&mesh.positions, &mesh.corner_verts, &mesh.face_offsets, None)
                .map_err(|error| failed(error.to_string()))?,
        ),
    })
}

/// The corner triples of one face, as Blender tessellates it.
fn face_triangles(mesh: &Mesh, face: usize, scratch: &mut Vec<[usize; 3]>) {
    let range = face_range(mesh, face);
    let point = |c: usize| mesh.positions[mesh.corner_verts[c] as usize];
    tessellate_face(range, point, scratch);
}

fn tessellate_face(range: Range<usize>, position: impl Fn(usize) -> [f32; 3], scratch: &mut Vec<[usize; 3]>) {
    scratch.clear();
    let point = |c: usize| position(range.start + c);
    if range.len() == 3 {
        scratch.push([0, 1, 2]);
    } else if range.len() > 3 && !ba_core::dom::apimesh::api_face_triangles(range.len(), &point, scratch) {
        scratch.clear();
        scratch.extend((2..range.len()).map(|i| [0, i - 1, i]));
    }
    for triangle in scratch {
        *triangle = triangle.map(|c| c + range.start);
    }
}

/// Recover the authored angle pairs only if they still describe this cage.
pub(super) fn source_corner_normal_pairs(
    file: &ba_blend::Blend<'_>, mesh: &Mesh,
) -> Result<Option<Vec<[i16; 2]>>, ba_core::dom::ShimError> {
    use ba_blend::mesh::CustomNormals;
    let Some(CustomNormals::Float(MeshDomain::Corner, normals)) = &mesh.custom_normals else {
        return Ok(None);
    };
    if raw_corner_normal_pairs(mesh, None).is_some() {
        return Ok(None);
    }
    let Some(source) = file.get(mesh.old).filter(|v| v.ty() == "Mesh") else { return Ok(None) };
    if usize::try_from(source.int("corners_num")) != Ok(mesh.corner_verts.len()) {
        return Ok(None);
    }
    let invalid = |err: ba_blend::Error| ba_core::dom::ShimError::value(err.to_string());
    let Some(packed) = file.encoded_corner_normals(mesh).map_err(invalid)? else { return Ok(None) };
    let matches = mesh.decode_corner_normal_pairs(&packed).map_err(invalid)?
        .is_some_and(|decoded| &decoded == normals);
    Ok(matches.then_some(packed))
}

/// The angle pairs before an exporter changes their corner fan space.
pub(super) fn raw_corner_normal_pairs<'a>(
    mesh: &'a Mesh, source: Option<&'a [[i16; 2]]>,
) -> Option<impl Fn(usize) -> [i16; 2] + 'a> {
    let encoded = match &mesh.custom_normals {
        Some(ba_blend::mesh::CustomNormals::Encoded(MeshDomain::Corner, values))
            if values.len() == mesh.corner_verts.len() => Some(values.as_slice()),
        _ => source,
    };
    let rows = mesh.layers.iter().find(|layer| {
        layer.name == "custom_normal" && layer.domain == MeshDomain::Corner
            && layer.data_type == ba_blend::mesh::ATTR_INT16_2D
            && layer.data.len() == mesh.corner_verts.len() * 4
    }).map(|layer| layer.data.as_chunks::<4>().0);
    (encoded.is_some() || rows.is_some()).then_some(move |index| {
        if let Some(pairs) = encoded {
            pairs[index]
        } else {
            let [a, b, c, d] = rows.unwrap()[index];
            [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])]
        }
    })
}

/// The Beauty quad method: split along corners 0-2, or 1-3 when `false`.
pub(super) fn beauty_first_diagonal([a, b, c, d]: [Vec3; 4]) -> bool {
    let on_primary = (b - a).cross(c - a).dot((c - a).cross(d - a));
    let on_alternate = (c - b).cross(d - b).dot((d - b).cross(a - b));
    if on_alternate < 0.0 {
        return true;
    }
    if on_primary < 0.0 {
        return false;
    }
    let n = ((b - a).cross(c - a) + (c - a).cross(d - a)).normalize_or_zero();
    let project = |v: Vec3| v - n * v.dot(n);
    let [b, c, d] = [project(b - a), project(c - a), project(d - a)];
    let [ab, bc, cd, da] = [b.length(), c.distance(b), d.distance(c), d.length()];
    let ac = c.length();
    let bd = b.distance(d);
    let score = |x: Vec3, y: Vec3, perimeter: f32| x.cross(y).length() / perimeter;
    score(b, c, ab + bc + ac) + score(c, d, ac + cd + da) > score(c - b, d - b, bc + cd + bd) + score(d - b, -b, bd + da + ab)
}

pub(super) struct FaceMap {
    offsets: Vec<i32>,
    pub corners: Vec<usize>,
    pub faces: Vec<usize>,
}

pub(super) fn quad_diagonal(points: [Vec3; 4], method: &str) -> bool {
    let [a, b, c, d] = points;
    match method {
        "FIXED" => true,
        "FIXED_ALTERNATE" => false,
        "LONGEST_DIAGONAL" => a.distance_squared(c) > b.distance_squared(d),
        "SHORTEST_DIAGONAL" => a.distance_squared(c) < b.distance_squared(d),
        _ => beauty_first_diagonal(points),
    }
}

pub(super) fn triangulated_faces(mesh: &Mesh, minimum: usize, quad: &str, beauty: bool) -> Option<FaceMap> {
    if !mesh.face_offsets.windows(2).any(|w| (w[1] - w[0]) as usize >= minimum) {
        return None;
    }
    let mut out = FaceMap {
        offsets: vec![0],
        corners: Vec::with_capacity(mesh.corner_verts.len()),
        faces: Vec::with_capacity(mesh.face_count()),
    };
    let mut tail = Vec::new();
    let mut scratch = Vec::new();
    for face in 0..mesh.face_count() {
        let range = face_range(mesh, face);
        if range.len() < minimum {
            out.corners.extend(range);
            out.faces.push(face);
            out.offsets.push(out.corners.len() as i32);
            continue;
        }
        let p = |c: usize| Vec3::from_array(mesh.positions[mesh.corner_verts[c] as usize]);
        if range.len() == 4 {
            let points = [0, 1, 2, 3].map(|i| p(range.start + i));
            let first = quad_diagonal(points, quad);
            let s = usize::from(!first);
            scratch.clear();
            scratch.extend([[s, s + 1, s + 2], [s, s + 2, (s + 3) % 4]]
                .map(|triangle| triangle.map(|c| range.start + c)));
        } else {
            if ba_blend::triangulate::triangles(range.len(), |c| p(range.start + c).to_array(), &mut scratch).is_err()
                || scratch.len() != range.len() - 2
            {
                face_triangles(mesh, face, &mut scratch);
            } else {
                for triangle in &mut scratch {
                    for c in triangle {
                        *c += range.start;
                    }
                }
            }
            if beauty {
                let a = p(range.start);
                let area = (range.start + 1..range.end - 1)
                    .map(|i| (p(i) - a).cross(p(i + 1) - a)).sum::<Vec3>();
                ba_core::bmesh::beautify_triangles(&mut scratch, p, area);
            }
        }
        if let Some(last) = scratch.pop() {
            out.corners.extend(last);
            out.faces.push(face);
            out.offsets.push(out.corners.len() as i32);
        }
        tail.extend(scratch.iter().map(|&tri| (face, tri)));
    }
    // BMesh leaves the last triangle in the original polygon's slot.
    for (face, triangle) in tail {
        out.corners.extend(triangle);
        out.faces.push(face);
        out.offsets.push(out.corners.len() as i32);
    }
    Some(out)
}

pub(super) fn triangulated(mesh: &Mesh, map: &FaceMap, packed: Option<&[[i16; 2]]>) -> Mesh {
    let FaceMap { offsets, corners, faces } = map;
    let mut out = Mesh {
        old: mesh.old,
        name: mesh.name.clone(),
        positions: mesh.positions.clone(),
        edges: mesh.edges.clone(),
        face_offsets: offsets.clone().into(),
        crease_edges: mesh.crease_edges.clone(),
        crease_vertices: mesh.crease_vertices.clone(),
        evaluated_material_slots: mesh.evaluated_material_slots.clone(),
        vertex_groups: mesh.vertex_groups.clone(),
        weights: mesh.weights.clone(),
        sharp_edge: mesh.sharp_edge.clone(),
        ..Mesh::default()
    };
    let key = |a: i32, b: i32| (a.min(b), a.max(b));
    let reserve = out.edges.len() + faces.len().saturating_sub(mesh.face_count());
    let mut indices = rustc_hash::FxHashMap::with_capacity_and_hasher(reserve, Default::default());
    indices.extend(out.edges.iter().enumerate().map(|(i, &[a, b])| (key(a, b), i as i32)));
    out.corner_edges.reserve(corners.len());
    for slice in out.face_offsets.windows(2) {
        let ring = &corners[slice[0] as usize..slice[1] as usize];
        for (&c, &next) in ring.iter().zip(ring[1..].iter().chain(&ring[..1])) {
            let (a, b) = (mesh.corner_verts[c], mesh.corner_verts[next]);
            out.corner_edges.push(*indices.entry(key(a, b)).or_insert_with(|| {
                let fresh = out.edges.len() as i32;
                out.edges.push([a, b]);
                fresh
            }));
        }
    }
    fn gather<T: Copy>(values: &[T], at: &[usize]) -> Vec<T> {
        if values.is_empty() { Vec::new() } else { at.iter().filter_map(|&i| values.get(i).copied()).collect() }
    }
    out.corner_verts = gather(&mesh.corner_verts, corners).into();
    out.uvs = gather(&mesh.uvs, &corners).into();
    out.uv_maps = mesh
        .uv_maps
        .iter()
        .map(|layer| ba_blend::mesh::Float2Attribute {
            name: layer.name.clone(),
            domain: layer.domain,
            values: gather(&layer.values, &corners).into(),
        })
        .collect();
    out.colors = mesh
        .colors
        .iter()
        .map(|layer| ColorAttribute {
            name: layer.name.clone(),
            domain: layer.domain,
            values: match layer.domain {
                MeshDomain::Corner => gather(&layer.values, &corners),
                _ => layer.values.clone(),
            },
        })
        .collect();
    out.float2_attributes = mesh.float2_attributes.iter().map(|attribute| {
        let mut attribute = attribute.clone();
        match attribute.domain {
            MeshDomain::Corner => attribute.values = gather(&attribute.values, corners).into(),
            MeshDomain::Face => attribute.values = gather(&attribute.values, faces).into(),
            MeshDomain::Edge => {
                let mut values = attribute.values.to_vec();
                values.resize(out.edges.len(), [0.; 2]);
                attribute.values = values.into();
            }
            _ => {}
        }
        attribute
    }).collect();
    if !out.crease_edges.is_empty() {
        out.crease_edges.resize(out.edges.len(), 0.);
    }
    out.material_indices = gather(&mesh.material_indices, faces).into();
    out.sharp_face = gather(&mesh.sharp_face, faces).into();
    if !out.sharp_edge.is_empty() {
        out.sharp_edge.resize(out.edges.len(), false);
    }
    out.custom_normals = raw_corner_normal_pairs(mesh, packed).map(|pairs| {
        CustomNormals::Encoded(MeshDomain::Corner, corners.iter().map(|&c| pairs(c)).collect())
    }).or_else(|| match &mesh.custom_normals {
        Some(CustomNormals::Float(MeshDomain::Corner, values)) => {
            Some(CustomNormals::Float(MeshDomain::Corner, gather(values, &corners)))
        }
        Some(CustomNormals::Float(MeshDomain::Face, values)) => {
            Some(CustomNormals::Float(MeshDomain::Face, gather(values, &faces)))
        }
        Some(CustomNormals::Float(domain, values)) => Some(CustomNormals::Float(*domain, values.clone())),
        _ => None,
    });
    out
}

// ---- OBJ ----

#[derive(Default)]
struct Unique<const N: usize> {
    values: Vec<[f32; N]>,
    seen: rustc_hash::FxHashMap<[u32; N], u32>,
}

impl<const N: usize> Unique<N> {
    fn add(&mut self, value: [f32; N]) -> u32 {
        let next = self.values.len() as u32;
        let key = value.map(f32::to_bits);
        if self.values.last().is_some_and(|last| last.map(f32::to_bits) == key) {
            return next - 1;
        }
        let index = *self.seen.entry(key).or_insert(next);
        if index == next {
            self.values.push(value);
        }
        index
    }
}

struct ObjPiece<'a> {
    piece: &'a Piece,
    mesh: Cow<'a, Mesh>,
    mirrored: bool,
    normals: Vec<[f32; 3]>,
    corner_normal: Vec<u32>,
    uvs: Vec<[f32; 2]>,
    corner_uv: Vec<u32>,
    /// Faces sorted by material; empty keeps the mesh order.
    order: Vec<u32>,
    smooth: Vec<i32>,
    colors: Option<Vec<[f32; 4]>>,
    vertex_base: u64,
    uv_base: u64,
    normal_base: u64,
}

fn prepare_obj<'a, const ROUND_TRIP: bool>(piece: &'a Piece, options: &Options) -> Result<ObjPiece<'a>, CommandError> {
    let mesh: Cow<'a, Mesh> = options.triangulate.then(|| triangulated_faces(&piece.mesh, 4, "SHORTEST_DIAGONAL", true))
        .flatten().map_or_else(|| Cow::Borrowed(&*piece.mesh), |map| {
            Cow::Owned(triangulated(&piece.mesh, &map, piece.packed_normals.as_deref()))
        });
    let corners = mesh.corner_verts.as_slice();
    let linear = Mat3::from_mat4(piece.matrix);
    let determinant = linear.determinant();
    let mirrored = determinant < 0.0;
    let (mut normals, mut corner_normal) = (Unique::<3>::default(), Vec::new());
    if options.normals && mesh.face_count() > 0 {
        let to_file = if determinant == 0.0 { Mat3::ZERO } else { linear.inverse().transpose() };
        let mut add = |n: [f32; 3]| {
            let n = (to_file * Vec3::from_array(n)).normalize_or_zero();
            if ROUND_TRIP {
                normals.add(n.to_array())
            } else {
                normals.add(n.to_array().map(|v| (10000.0 * v - 0.5).ceil() / 10000.0))
            }
        };
        match ba_core::dom::api_mesh_normals_domain(&mesh) {
            "FACE" => {
                corner_normal.reserve(mesh.corner_verts.len());
                for (face, n) in ba_core::dom::api_mesh_normals(&mesh, "FACE")?.into_iter().enumerate() {
                    let index = add(n);
                    corner_normal.extend(std::iter::repeat_n(index, face_range(&mesh, face).len()));
                }
            }
            "POINT" => {
                let values = vertex_normals(&mesh)?;
                let mut used = vec![false; values.len()];
                for &v in corners {
                    used[v as usize] = true;
                }
                let mut by_vertex = vec![0; values.len()];
                for ((slot, &n), used) in by_vertex.iter_mut().zip(values.iter()).zip(used) {
                    if used {
                        *slot = add(n);
                    }
                }
                corner_normal = corners.iter().map(|&v| by_vertex[v as usize]).collect();
            }
            _ => {
                let values = match &mesh.custom_normals {
                    Some(CustomNormals::Float(MeshDomain::Corner, values)) => Cow::Borrowed(values.as_slice()),
                    _ => Cow::Owned(ba_core::dom::api_mesh_normals(&mesh, "CORNER")?),
                };
                corner_normal = values.iter().map(|&n| add(n)).collect();
            }
        }
    }
    let (mut uvs, mut corner_uv) = (Unique::<2>::default(), Vec::new());
    if options.uv {
        corner_uv = uv_values(piece, &mesh).iter().map(|&uv| uvs.add(uv)).collect();
    }
    let mut order = Vec::new();
    if !ROUND_TRIP && options.materials
        && mesh.material_indices.iter().any(|&m| m != 0)
        && mesh.material_indices.len() == mesh.face_count()
    {
        order = (0..mesh.face_count() as u32).collect();
        order.sort_by_key(|&face| mesh.material_indices[face as usize]);
    }
    let smooth = if options.smooth_groups && mesh.face_count() > 0 && mesh.corner_edges.len() == mesh.corner_verts.len() {
        ba_core::dom::api_mesh_smooth_groups(&mesh, options.bitflags, true).0
    } else {
        Vec::new()
    };
    let colors = if options.obj_colors {
        point_colors(piece, &mesh).map(Cow::into_owned)
    } else {
        None
    };
    Ok(ObjPiece {
        piece,
        mirrored,
        normals: normals.values,
        corner_normal,
        uvs: uvs.values,
        corner_uv,
        order,
        smooth,
        colors,
        mesh,
        vertex_base: 0,
        uv_base: 0,
        normal_base: 0,
    })
}

enum ObjPart {
    Name,
    Vertices(Range<usize>),
    Normals(Range<usize>),
    Uvs(Range<usize>),
    Faces(Range<usize>),
    Edges,
}

// The model codec and generic asset command preserve polygon order and
// float precision; Blender's OBJ operator sorts materials and rounds columns.
fn write_obj<const ROUND_TRIP: bool>(out: &mut impl Write, pieces: &[Piece], nurbs: &[Nurbs], options: &Options) -> io::Result<()> {
    let mut prepared = pieces
        .par_iter()
        .map(|piece| prepare_obj::<ROUND_TRIP>(piece, options))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| io::Error::other(error.message))?;
    let (mut vertex, mut uv, mut normal) = (1, 1, 1);
    let mut jobs = Vec::new();
    for (at, piece) in prepared.iter_mut().enumerate() {
        (piece.vertex_base, piece.uv_base, piece.normal_base) = (vertex, uv, normal);
        vertex += piece.mesh.positions.len() as u64;
        uv += piece.uvs.len() as u64;
        normal += piece.normals.len() as u64;
        jobs.push((at, ObjPart::Name));
        jobs.extend(chunks(piece.mesh.positions.len()).map(|r| (at, ObjPart::Vertices(r))));
        if piece.mesh.face_count() > 0 {
            jobs.extend(chunks(piece.normals.len()).map(|r| (at, ObjPart::Normals(r))));
            jobs.extend(chunks(piece.uvs.len()).map(|r| (at, ObjPart::Uvs(r))));
            jobs.extend(chunks(piece.mesh.face_count()).map(|r| (at, ObjPart::Faces(r))));
        }
        jobs.push((at, ObjPart::Edges));
    }
    stream(out, &jobs, |(at, part), buffer| obj_part::<ROUND_TRIP>(&prepared[*at], part, options, buffer))?;
    let mut tail = Vec::new();
    for curve in nurbs {
        for spline in &curve.splines {
            write_spline(&mut tail, curve, spline);
        }
    }
    out.write_all(&tail)
}

fn obj_float<const ROUND_TRIP: bool, const DIGITS: u32>(out: &mut Vec<u8>, value: f32) {
    if ROUND_TRIP {
        let _ = write!(out, "{value}");
    } else {
        push_fixed::<DIGITS>(out, value);
    }
}

fn obj_part<const ROUND_TRIP: bool>(piece: &ObjPiece<'_>, part: &ObjPart, options: &Options, out: &mut Vec<u8>) {
    let mesh = &*piece.mesh;
    match part {
        ObjPart::Name => {
            let name = &piece.piece.name;
            if options.object_groups {
                let _ = writeln!(out, "g {name}_{}", piece.piece.data);
            } else {
                let _ = writeln!(out, "o {name}");
            }
        }
        ObjPart::Vertices(range) => {
            let start = range.start;
            for (index, &position) in mesh.positions[range.clone()].iter().enumerate() {
                out.push(b'v');
                for v in piece.piece.matrix.transform_point3(Vec3::from_array(position)).to_array() {
                    out.push(b' ');
                    obj_float::<ROUND_TRIP, 6>(out, v);
                }
                if let Some(colors) = &piece.colors {
                    let [r, g, b, _] = colors[start + index];
                    for v in [r, g, b].map(blender_linear_to_srgb) {
                        out.push(b' ');
                        push_fixed::<4>(out, v);
                    }
                }
                out.push(b'\n');
            }
        }
        ObjPart::Normals(range) => {
            for n in &piece.normals[range.clone()] {
                out.extend_from_slice(b"vn");
                for &v in n {
                    out.push(b' ');
                    obj_float::<ROUND_TRIP, 4>(out, v);
                }
                out.push(b'\n');
            }
        }
        ObjPart::Uvs(range) => {
            for uv in &piece.uvs[range.clone()] {
                out.extend_from_slice(b"vt");
                for &v in uv {
                    out.push(b' ');
                    obj_float::<ROUND_TRIP, 6>(out, v);
                }
                out.push(b'\n');
            }
        }
        ObjPart::Faces(range) => obj_faces(piece, range.clone(), options, out),
        ObjPart::Edges => {
            for edge in loose_edges(mesh) {
                out.push(b'l');
                for v in edge {
                    out.push(b' ');
                    push_int(out, v as u64 + piece.vertex_base);
                }
                out.push(b'\n');
            }
        }
    }
}

fn obj_faces(piece: &ObjPiece<'_>, range: Range<usize>, options: &Options, out: &mut Vec<u8>) {
    let mesh = &*piece.mesh;
    let corner_verts = mesh.corner_verts.as_slice();
    let sharp_face = mesh.sharp_face.as_slice();
    let material_indices = mesh.material_indices.as_slice();
    let face_at = |i: usize| piece.order.get(i).map_or(i, |&f| f as usize);
    let smooth = |face: usize| {
        if sharp_face.get(face) == Some(&true) {
            0
        } else {
            piece.smooth.get(face).copied().unwrap_or(1)
        }
    };
    let material = |face: usize| material_indices.get(face).copied().unwrap_or(0).max(0) as usize;
    let groups = mesh.vertex_groups.len();
    let mut weights = vec![0.0f32; if options.vertex_groups { groups } else { 0 }];
    // The group whose weight over the face's corners is largest.
    let mut group = |face: usize| -> Option<usize> {
        if mesh.weights.is_empty() {
            return None;
        }
        weights.fill(0.0);
        let mut found = false;
        for &vertex in &corner_verts[face_range(mesh, face)] {
            for &(group, weight) in &mesh.weights[vertex as usize] {
                if let Some(sum) = weights.get_mut(group as usize) {
                    *sum += weight;
                    found = true;
                }
            }
        }
        found.then(|| {
            weights
                .iter()
                .enumerate()
                .fold(0, |best, (i, &w)| if w > weights[best] { i } else { best })
        })
    };
    let normals = !piece.corner_normal.is_empty();
    let uvs = !piece.corner_uv.is_empty();
    for i in range {
        let face = face_at(i);
        let previous = i.checked_sub(1).map(face_at);
        if previous.map(smooth) != Some(smooth(face)) {
            let _ = writeln!(out, "s {}", smooth(face));
        }
        if options.vertex_groups {
            let current = group(face);
            if previous.map(&mut group) != Some(current) {
                let _ = writeln!(out, "g {}", current.map_or("off", |g| mesh.vertex_groups[g].as_str()));
            }
        }
        if (options.materials || options.material_groups)
            && !piece.piece.materials.is_empty()
            && previous.map(material) != Some(material(face))
        {
            let name = piece.piece.materials.get(material(face)).map_or("", String::as_str);
            if options.material_groups {
                let _ = writeln!(out, "g {}_{name}", piece.piece.name);
            }
            if options.materials {
                let _ = writeln!(out, "usemtl {name}");
            }
        }
        out.push(b'f');
        let corners = face_range(mesh, face);
        let count = corners.len();
        for k in 0..count {
            // A mirrored transform keeps the first corner and runs backwards.
            let corner = corners.start + if piece.mirrored && k != 0 { count - k } else { k };
            out.push(b' ');
            push_int(out, corner_verts[corner] as u64 + piece.vertex_base);
            if uvs {
                out.push(b'/');
                push_int(out, u64::from(piece.corner_uv[corner]) + piece.uv_base);
            }
            if normals {
                out.extend_from_slice(if uvs { b"/" } else { b"//" });
                push_int(out, u64::from(piece.corner_normal[corner]) + piece.normal_base);
            }
        }
        out.push(b'\n');
    }
}

/// `calculate_knots` for the knot modes a legacy spline has.
fn knots(spline: &Spline) -> Vec<f32> {
    if let Some(custom) = &spline.custom_knots {
        return custom.clone();
    }
    let order = spline.order;
    let count = spline.points.len() + order + usize::from(spline.cyclic) * (order - 1);
    let endpoint = spline.flag & 2 != 0;
    let bezier = spline.flag & 4 != 0;
    let repeat = if bezier { order - 1 } else { 1 };
    let head = if endpoint {
        order - usize::from(spline.cyclic)
    } else if bezier {
        repeat.min(2)
    } else {
        1
    };
    let tail = if spline.cyclic { 2 * order - 1 } else if endpoint { order } else { 0 };
    let offset = usize::from(endpoint && spline.cyclic);
    let mut values = vec![0.0f32; count];
    let mut current = offset as f32;
    let mut left = head;
    for slot in values.iter_mut().take(count.saturating_sub(tail)).skip(offset) {
        *slot = current;
        left -= 1;
        if left == 0 {
            current += 1.0;
            left = repeat;
        }
    }
    let start = count - tail.min(count);
    for i in 0..tail.min(count) {
        values[start + i] = current + (values[i] - values[0]);
    }
    values
}

fn write_spline(out: &mut Vec<u8>, curve: &Nurbs, spline: &Spline) {
    let degree = spline.degree;
    let order = spline.order;
    let knots = knots(spline);
    let points = spline.points.len();
    let count = if spline.cyclic { points + order - 1 } else { points };
    if knots.len() < 2 * order {
        return;
    }
    // Knot multiplicities beyond the order hide control points at either end.
    let multiplicities = |values: &[f32]| {
        let mut runs = vec![1usize];
        for pair in values.windows(2) {
            if pair[0] == pair[1] {
                *runs.last_mut().unwrap() += 1;
            } else {
                runs.push(1);
            }
        }
        runs
    };
    let reach = |runs: &mut dyn Iterator<Item = usize>| {
        let mut sum = 0;
        for run in runs {
            sum += run;
            if sum >= order {
                break;
            }
        }
        sum.saturating_sub(order)
    };
    let window = (2 * order).min(knots.len());
    let skip_start = reach(&mut multiplicities(&knots[..window]).into_iter()).min(count);
    let skip_end = reach(&mut multiplicities(&knots[knots.len() - window..]).into_iter().rev()).min(count - skip_start);
    let range = skip_start..count - skip_end;
    let knots = &knots[skip_start..knots.len() - skip_end];
    let _ = writeln!(out, "g {}", curve.name);
    let _ = writeln!(out, "cstype bspline");
    let _ = writeln!(out, "deg {degree}");
    let unique = range.len().min(points);
    for index in range.clone().take(unique) {
        out.push(b'v');
        for v in curve.matrix.transform_point3(Vec3::from_array(spline.points[index % points])).to_array() {
            out.push(b' ');
            push_fixed::<6>(out, v);
        }
        out.push(b'\n');
    }
    if unique == 0 || knots.len() <= degree {
        return;
    }
    out.extend_from_slice(b"curv");
    for v in [knots[degree], knots[knots.len() - 1 - degree]] {
        out.push(b' ');
        push_fixed::<6>(out, v);
    }
    for index in 0..range.len() {
        let _ = write!(out, " -{}", unique - index % unique);
    }
    out.extend_from_slice(b"\nparm u");
    for &v in knots {
        out.push(b' ');
        push_fixed::<6>(out, v);
    }
    out.extend_from_slice(b"\nend\n");
}

// ---- STL ----

enum StlGeometry {
    Packed(AuthoredMeshColumns),
    Mesh(Arc<Mesh>),
}

struct StlPart {
    name: String,
    matrix: Mat4,
    geometry: StlGeometry,
}

impl StlPart {
    fn view(&self) -> (Mat4, StlView<'_>) {
        let view = match &self.geometry {
            // The same immutable columns were checked before creating the part.
            StlGeometry::Packed(columns) => StlView::packed(columns).expect("validated packed STL view"),
            StlGeometry::Mesh(mesh) => StlView::mesh(mesh),
        };
        (self.matrix, view)
    }
}

#[derive(Clone, Copy)]
struct StlView<'a> {
    positions: &'a [[f32; 3]],
    face_offsets: &'a [i32],
    corners: &'a [i32],
}

impl<'a> StlView<'a> {
    fn mesh(mesh: &'a Mesh) -> Self {
        Self { positions: &mesh.positions, face_offsets: &mesh.face_offsets, corners: &mesh.corner_verts }
    }

    fn packed(columns: &'a AuthoredMeshColumns) -> Option<Self> {
        if !cfg!(target_endian = "little") {
            return None;
        }
        let EditFaceGeometry::Packed { positions, face_offsets, corner_verts, .. } = columns.edit_face_geometry()? else {
            return None;
        };
        Some(Self {
            positions: bytemuck::try_cast_slice(positions).ok()?,
            face_offsets: bytemuck::try_cast_slice(face_offsets).ok()?,
            corners: bytemuck::try_cast_slice(corner_verts).ok()?,
        })
    }

    fn valid(self) -> bool {
        self.face_offsets.first().is_none_or(|&start| start == 0)
            && self.face_offsets.last().copied().unwrap_or(0) as usize == self.corners.len()
            && self.face_offsets.windows(2).all(|w| w[0] >= 0 && w[1] >= w[0] && w[1] - w[0] >= 3)
            && self.corners.iter().all(|&index| (index as usize) < self.positions.len())
            && self.positions.iter().flatten().all(|v| v.is_finite())
    }

    fn triangle_count(self) -> usize {
        self.face_offsets.windows(2).map(|f| ((f[1] - f[0]) as usize).saturating_sub(2)).sum()
    }
}

fn write_stl<'a>(out: &mut impl Write, pieces: impl IntoIterator<Item = (Mat4, StlView<'a>)>, ascii: bool) -> io::Result<()> {
    let pieces: Vec<_> = pieces.into_iter().collect();
    if ascii {
        out.write_all(b"solid \n")?;
    } else {
        let count = u32::try_from(pieces.iter().map(|(_, view)| view.triangle_count()).sum::<usize>())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "an STL file holds at most 4294967295 triangles"))?;
        out.write_all(&[0; 80])?;
        out.write_all(&count.to_le_bytes())?;
    }
    let jobs: Vec<_> = pieces
        .into_iter()
        .flat_map(|(matrix, view)| chunks(view.face_offsets.len().saturating_sub(1)).map(move |range| (matrix, view, range)))
        .collect();
    stream(out, &jobs, |&(matrix, view, ref range), buffer| {
        let mirrored = Mat3::from_mat4(matrix).determinant() < 0.0;
        let identity = matrix == Mat4::IDENTITY;
        let position = |corner: usize| view.positions[view.corners[corner] as usize];
        if !ascii {
            buffer.reserve(range.len() * 50);
        }
        let mut triangle = |corners: [usize; 3]| {
                let [mut a, b, mut c] = corners.map(|corner| {
                    let position = Vec3::from_array(position(corner));
                    if identity { position } else { matrix.transform_point3(position) }
                });
                if mirrored {
                    std::mem::swap(&mut a, &mut c);
                }
                let normal = (a - b).cross(b - c).normalize_or_zero();
                if ascii {
                    let _ = writeln!(buffer, "facet normal {} {} {}\n outer loop", normal.x, normal.y, normal.z);
                    for v in [a, b, c] {
                        let _ = writeln!(buffer, "  vertex {} {} {}", v.x, v.y, v.z);
                    }
                    buffer.extend_from_slice(b" endloop\nendfacet\n");
                } else {
                    let values = [normal, a, b, c].map(|v| v.to_array());
                    if cfg!(target_endian = "little") {
                        buffer.extend_from_slice(bytemuck::cast_slice(&values));
                    } else {
                        for value in values.into_iter().flatten() {
                            buffer.extend_from_slice(&value.to_le_bytes());
                        }
                    }
                    buffer.extend_from_slice(&[0; 2]);
                }
        };
        let mut scratch = Vec::new();
        for face in range.clone() {
            let [start, end] = [view.face_offsets[face] as usize, view.face_offsets[face + 1] as usize];
            if end - start == 3 {
                triangle([start, start + 1, start + 2]);
            } else {
                tessellate_face(start..end, position, &mut scratch);
                for &corners in &scratch {
                    triangle(corners);
                }
            }
        }
    })?;
    if ascii {
        out.write_all(b"endsolid \n")?;
    }
    Ok(())
}

// ---- PLY ----

struct PlyPiece<'a> {
    piece: &'a Piece,
    /// The mesh vertex of each file vertex; empty when they are the same.
    vertex: Vec<u32>,
    /// The file vertex of each corner, or empty when it is the corner's vertex.
    corner: Vec<u32>,
    uvs: Vec<[f32; 2]>,
    count: usize,
    base: u64,
    /// Original corner indices in split-face order.
    face_map: Option<FaceMap>,
    normals: Vec<[f32; 3]>,
    colors: Option<Cow<'a, [[f32; 4]]>>,
    edges: Vec<[u64; 2]>,
}

fn prepare_ply<'a>(piece: &'a Piece, options: &Options) -> Result<PlyPiece<'a>, CommandError> {
    let mesh = &*piece.mesh;
    let face_map = if options.triangulate {
        triangulated_faces(mesh, 4, "BEAUTY", false)
    } else if mesh.face_offsets.windows(2).any(|w| w[1] - w[0] > 255) {
        triangulated_faces(mesh, 255, "BEAUTY", false)
    } else {
        None
    };
    let source_uvs = if options.uv { uv_values(piece, mesh) } else { &[] };
    let (mut vertex, mut corner, mut uvs) = (Vec::new(), Vec::new(), Vec::<[f32; 2]>::new());
    let mut vertex_to_file = Vec::new();
    let count = if source_uvs.is_empty() {
        mesh.positions.len()
    } else {
        corner = vec![u32::MAX; mesh.corner_verts.len()];
        vertex_to_file = vec![u32::MAX; mesh.positions.len()];
        let mut seen = rustc_hash::FxHashMap::default();
        let mut visit = |c: usize| {
            let v = mesh.corner_verts[c] as u32;
            let uv = source_uvs[c];
            let next = vertex.len() as u32;
            let last = &mut vertex_to_file[v as usize];
            let index = if *last == u32::MAX {
                next
            } else {
                let last_uv = uvs[*last as usize].map(f32::to_bits);
                let key = uv.map(f32::to_bits);
                if last_uv == key {
                    *last
                } else {
                    // Only seam vertices need a map: most point/UV pairs reuse
                    // the immediately available entry for their vertex.
                    seen.entry((v, last_uv)).or_insert(*last);
                    *seen.entry((v, key)).or_insert(next)
                }
            };
            if index == next {
                vertex.push(v);
                uvs.push(uv);
            }
            corner[c] = index;
            *last = index;
        };
        if let Some(map) = &face_map {
            map.corners.iter().copied().for_each(&mut visit);
        } else {
            (0..mesh.corner_verts.len()).for_each(&mut visit);
        }
        for (v, slot) in vertex_to_file.iter_mut().enumerate() {
            if *slot == u32::MAX {
                *slot = vertex.len() as u32;
                vertex.push(v as u32);
                uvs.push([0.0; 2]);
            }
        }
        vertex.len()
    };
    let normals = if options.normals {
        let linear = Mat3::from_mat4(piece.matrix);
        let to_file = if linear.determinant() == 0.0 { Mat3::ZERO } else { linear.inverse().transpose() };
        vertex_normals(mesh)?.iter().map(|&n| (to_file * Vec3::from_array(n)).normalize_or_zero().to_array()).collect()
    } else {
        Vec::new()
    };
    let colors = if options.ply_colors == ColorMode::None { None } else { point_colors(piece, mesh) };
    let edges = loose_edges(mesh)
        .map(|edge| edge.map(|v| u64::from(vertex_to_file.get(v as usize).copied().unwrap_or(v as u32))))
        .collect();
    Ok(PlyPiece { piece, vertex, corner, uvs, count, base: 0, face_map, normals, colors, edges })
}

enum PlyPart {
    Vertices(Range<usize>),
    Faces(Range<usize>),
    Edges,
}

fn write_ply(out: &mut impl Write, pieces: &[Piece], properties: &[String], options: &Options) -> io::Result<()> {
    let mut prepared = pieces
        .par_iter()
        .map(|piece| prepare_ply(piece, options))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| io::Error::other(error.message))?;
    let mut total = 0u64;
    let (mut faces, mut edges) = (0, 0);
    for piece in &mut prepared {
        piece.base = total;
        total += piece.count as u64;
        faces += piece.face_map.as_ref().map_or_else(|| piece.piece.mesh.face_count(), |map| map.faces.len());
        edges += piece.edges.len();
    }
    u32::try_from(total)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a PLY file holds at most 4294967295 vertices"))?;
    let normals = options.normals && total > 0;
    let colors = prepared.iter().any(|p| p.colors.is_some());
    let uvs = prepared.iter().any(|p| !p.uvs.is_empty());
    let format = if options.ascii { "ascii" } else { "binary_little_endian" };
    write!(out, "ply\nformat {format} 1.0\ncomment Baku PLY\nelement vertex {total}\n")?;
    out.write_all(b"property float x\nproperty float y\nproperty float z\n")?;
    if normals {
        out.write_all(b"property float nx\nproperty float ny\nproperty float nz\n")?;
    }
    if colors {
        out.write_all(b"property uchar red\nproperty uchar green\nproperty uchar blue\nproperty uchar alpha\n")?;
    }
    if uvs {
        out.write_all(b"property float s\nproperty float t\n")?;
    }
    for name in properties {
        writeln!(out, "property float {}", name.replace(char::is_control, "_"))?;
    }
    if faces > 0 {
        write!(out, "element face {faces}\nproperty list uchar uint vertex_indices\n")?;
    }
    if edges > 0 {
        write!(out, "element edge {edges}\nproperty int vertex1\nproperty int vertex2\n")?;
    }
    out.write_all(b"end_header\n")?;
    let mut jobs = Vec::new();
    for (at, piece) in prepared.iter().enumerate() {
        jobs.extend(chunks(piece.count).map(|r| (at, PlyPart::Vertices(r))));
    }
    for (at, piece) in prepared.iter().enumerate() {
        let count = piece.face_map.as_ref().map_or_else(|| piece.piece.mesh.face_count(), |map| map.faces.len());
        jobs.extend(chunks(count).map(|r| (at, PlyPart::Faces(r))));
    }
    jobs.extend((0..prepared.len()).map(|at| (at, PlyPart::Edges)));
    let ascii = options.ascii;
    stream(out, &jobs, |(at, part), buffer| {
        let ply = &prepared[*at];
        let mesh = &*ply.piece.mesh;
        match part {
            PlyPart::Vertices(range) => {
                // Columns of this piece by their place among the file's properties.
                let mut columns: Vec<Option<&Column>> = vec![None; properties.len()];
                for (at, column) in &ply.piece.custom {
                    columns[*at] = Some(column);
                }
                for row in range.clone() {
                    let v = ply.vertex.get(row).map_or(row, |&v| v as usize);
                    let mut first = true;
                    let mut float = |buffer: &mut Vec<u8>, value: f32| {
                        if ascii {
                            if !first {
                                buffer.push(b' ');
                            }
                            let _ = write!(buffer, "{value}");
                        } else {
                            buffer.extend_from_slice(&value.to_le_bytes());
                        }
                        first = false;
                    };
                    for value in ply.piece.matrix.transform_point3(Vec3::from_array(mesh.positions[v])).to_array() {
                        float(buffer, value);
                    }
                    if normals {
                        for value in ply.normals.get(v).copied().unwrap_or_default() {
                            float(buffer, value);
                        }
                    }
                    if colors {
                        let mut color = ply.colors.as_ref().and_then(|c| c.get(v).copied()).unwrap_or_default();
                        if options.ply_colors == ColorMode::Srgb && ply.colors.is_some() {
                            for channel in &mut color[..3] {
                                *channel = blender_linear_to_srgb(*channel);
                            }
                        }
                        for channel in color.map(|c| (c.clamp(0.0, 1.0) * 255.0) as u8) {
                            if ascii {
                                buffer.push(b' ');
                                push_int(buffer, u64::from(channel));
                            } else {
                                buffer.push(channel);
                            }
                        }
                    }
                    if uvs {
                        for value in ply.uvs.get(row).copied().unwrap_or_default() {
                            float(buffer, value);
                        }
                    }
                    for column in &columns {
                        let value = match column {
                            Some(Column::Values { values, stride, component }) => values[v * stride + component],
                            Some(Column::Group(group)) => mesh
                                .weights
                                .get(v)
                                .and_then(|w| w.iter().find(|(g, _)| g == group))
                                .map_or(0.0, |&(_, w)| w),
                            None => 0.0,
                        };
                        float(buffer, value);
                    }
                    if ascii {
                        buffer.push(b'\n');
                    }
                }
            }
            PlyPart::Faces(range) => {
                let index = |c: usize| {
                    ply.base + u64::from(ply.corner.get(c).map_or(mesh.corner_verts[c] as u32, |&v| v))
                };
                let mut face = |buffer: &mut Vec<u8>, count: usize, corners: &mut dyn Iterator<Item = usize>| {
                    if ascii {
                        push_int(buffer, count as u64);
                        for c in corners {
                            buffer.push(b' ');
                            push_int(buffer, index(c));
                        }
                        buffer.push(b'\n');
                    } else {
                        buffer.push(count as u8);
                        for c in corners {
                            buffer.extend_from_slice(&(index(c) as u32).to_le_bytes());
                        }
                    }
                };
                for at in range.clone() {
                    if let Some(map) = &ply.face_map {
                        let rows = &map.corners[map.offsets[at] as usize..map.offsets[at + 1] as usize];
                        face(buffer, rows.len(), &mut rows.iter().copied());
                    } else {
                        let mut corners = face_range(mesh, at);
                        face(buffer, corners.len(), &mut corners);
                    }
                }
            }
            PlyPart::Edges => {
                // Blender writes mesh-local indices for loose edges, unlike
                // its face indices, which use the merged vertex offset.
                for &[a, b] in &ply.edges {
                    if ascii {
                        let _ = writeln!(buffer, "{a} {b}");
                    } else {
                        buffer.extend_from_slice(&(a as i32).to_le_bytes());
                        buffer.extend_from_slice(&(b as i32).to_le_bytes());
                    }
                }
            }
        }
    })
}

// ---- in-memory models ----

/// A reader's [`Model`] as pieces, for writing it back out.
fn model_pieces(model: &Model, file_from_world: Mat4) -> Vec<Piece> {
    model
        .meshes
        .iter()
        .map(|mesh| {
            let face_offsets: Vec<i32> = if mesh.face_offsets.is_empty() {
                vec![0]
            } else {
                mesh.face_offsets.iter().map(|&i| i as i32).collect()
            };
            let corner_verts: Vec<i32> = mesh.corners.iter().map(|&v| v as i32).collect();
            let mut edges: Vec<[i32; 2]> = mesh.edges.iter().map(|e| e.map(|v| v as i32)).collect();
            let mut corner_edges = vec![0; corner_verts.len()];
            let expected = (corner_verts.len() / 2).min(mesh.positions.len().saturating_mul(3));
            let mut seen = rustc_hash::FxHashMap::with_capacity_and_hasher(edges.len().max(expected), Default::default());
            for (i, edge) in edges.iter().enumerate() {
                seen.insert((edge[0].min(edge[1]), edge[0].max(edge[1])), i as i32);
            }
            for face in mesh.faces() {
                for c in face.clone() {
                    let next = if c + 1 == face.end { face.start } else { c + 1 };
                    let (a, b) = (corner_verts[c], corner_verts[next]);
                    corner_edges[c] = *seen.entry((a.min(b), a.max(b))).or_insert_with(|| {
                        edges.push([a, b]);
                        edges.len() as i32 - 1
                    });
                }
            }
            let color_name = mesh.colors.first().map(|c| c.0.clone()).unwrap_or_default();
            let built = Mesh {
                positions: mesh.positions.clone().into(),
                edges: edges.into(),
                corner_verts: corner_verts.into(),
                corner_edges: corner_edges.into(),
                face_offsets: face_offsets.into(),
                uvs: mesh.uvs.clone().into(),
                material_indices: mesh.face_slots.iter().map(|&s| s as i32).collect(),
                sharp_face: mesh.sharp_faces.clone().unwrap_or_default().into(),
                custom_normals: (!mesh.normals.is_empty())
                    .then(|| CustomNormals::Float(MeshDomain::Corner, mesh.normals.clone())),
                colors: mesh
                    .colors
                    .iter()
                    .map(|(name, values)| ColorAttribute {
                        name: name.clone(),
                        domain: if values.len() == mesh.corners.len() { MeshDomain::Corner } else { MeshDomain::Point },
                        values: values.clone(),
                    })
                    .collect(),
                ..Mesh::default()
            };
            Piece {
                name: super::obj::element_name(&mesh.name),
                data: super::obj::element_name(&mesh.name),
                mesh: Arc::new(built),
                packed_normals: None,
                matrix: file_from_world * mesh.matrix(),
                materials: mesh
                    .slots
                    .iter()
                    .map(|slot| slot.map_or_else(|| "None".to_owned(), |m| super::obj::material_name(&model.materials[m].name)))
                    .collect(),
                uv_name: String::new(),
                color_name,
                custom: Vec::new(),
            }
        })
        .collect()
}

fn model_options(file_from_world: Mat4, ascii: bool) -> Options {
    Options {
        ply: false,
        apply: true,
        render: false,
        visible_only: false,
        selected_only: false,
        collection: None,
        uv: true,
        normals: true,
        materials: true,
        obj_colors: false,
        ply_colors: ColorMode::Srgb,
        attributes: false,
        triangulate: false,
        nurbs: false,
        object_groups: false,
        material_groups: false,
        vertex_groups: false,
        smooth_groups: false,
        bitflags: false,
        pbr: false,
        apply_transform: true,
        path_mode: None,
        ascii,
        batch: false,
        file_from_world,
    }
}

pub(super) fn model_obj(model: &Model, out: &mut Vec<u8>) -> io::Result<()> {
    let axis = z_up_to_y_up();
    let mut options = model_options(axis, false);
    options.normals = model.meshes.iter().any(|mesh| !mesh.normals.is_empty());
    write_obj::<true>(out, &model_pieces(model, axis), &[], &options)
}

pub(super) fn model_stl(model: &Model, out: &mut Vec<u8>) -> io::Result<()> {
    let pieces = model_pieces(model, Mat4::IDENTITY);
    write_stl(out, pieces.iter().map(|piece| (piece.matrix, StlView::mesh(&piece.mesh))), false)
}

#[cfg(test)]
pub(super) fn model_ply(model: &Model, ascii: bool, out: &mut Vec<u8>) -> io::Result<()> {
    let mut options = model_options(Mat4::IDENTITY, ascii);
    options.normals = false;
    write_ply(out, &model_pieces(model, Mat4::IDENTITY), &[], &options)
}

#[cfg(test)]
mod tests {
    use super::push_fixed;

    #[test]
    fn fixed_decimals_round_as_printf_does() {
        for value in [0.0f32, -0.0, 1.5, -2.000_000_5, 0.000_000_5, 123_456.79, -1e-9, 1e12, f32::MAX] {
            let mut out = Vec::new();
            push_fixed::<6>(&mut out, value);
            assert_eq!(String::from_utf8(out).unwrap(), format!("{:.6}", f64::from(value)), "{value}");
        }
    }
}

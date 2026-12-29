//! "asset.import": a glTF, OBJ, STL or FBX file as new editable objects.
use super::{
    NativeContext, elapsed_ms, failed, fbx, files::DirectFiles, flag, gltf, invalid, library,
    model::Model,
    obj, ply, required_text,
    scene::{self, BuildOptions},
    stl, usd,
};
use ba_core::dom::{Kind, NativeEngine};
use ba_protocol::CommandError;
use glam::{Mat4, Quat};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

const EXTENSIONS: &str = ".glb, .gltf, .obj, .stl, .ply, .fbx, .usd, .usda, .usdc, .usdz or .abc";

/// A resource a file names beside itself: a file in the asset's directory or
/// below it, also after every link on the way is followed.
pub(super) fn beside(dir: &Path, relative: &str) -> Result<PathBuf, String> {
    let outside = || format!("'{relative}' is outside the asset's directory");
    let parts = Path::new(relative).components();
    let named = parts
        .clone()
        .any(|part| matches!(part, Component::Normal(_)));
    let inside = parts
        .clone()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    if !named || !inside {
        return Err(outside());
    }
    let root = std::fs::canonicalize(dir).map_err(|e| format!("'{}': {e}", dir.display()))?;
    let file =
        std::fs::canonicalize(root.join(relative)).map_err(|e| format!("'{relative}': {e}"))?;
    if !file.starts_with(&root) {
        return Err(outside());
    }
    Ok(file)
}

/// Where resources are found: beside the file itself, not beside a link to it.
fn asset_dir(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .ok()
        .and_then(|file| file.parent().map(Path::to_owned))
        .unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).to_owned())
}

/// Runs `wm.usd_import` on a USD or USDZ file.
fn usd_import(
    ctx: &mut NativeContext<'_>,
    path: &Path,
    options: &usd::ImportOptions,
) -> Result<usd::Imported, CommandError> {
    let io = ba_core::dom::file_phase("usd.read");
    let bytes = ctx.files.read_input(path)?;
    drop(io);
    let dir = asset_dir(path);
    let name = path.file_name().unwrap_or_else(|| std::ffi::OsStr::new("stage.usd"));
    let files = &*ctx.files;
    let load = |relative: &str| -> Result<Vec<u8>, String> {
        let file = beside(&dir, relative)?;
        let file = files.source(&file).map_err(|e| e.message)?;
        files.read(&file).map_err(|e| e.message)
    };
    usd::import_stage(ctx.engine, bytes, &dir.join(name), &load, options).map_err(|e| {
        failed(format!("Cannot import '{}': {e}", path.display()))
            .with_hint("Nothing was added to the scene.")
    })
}

enum Imported {
    Model(Model),
    Splat(String, ba_core::ply::Splat),
}

/// Reads the model formats shared by `asset.import` and the script host.
fn read(
    ctx: &mut NativeContext<'_>,
    path: &Path,
    extension: &str,
    params: &Value,
) -> Result<Imported, CommandError> {
    let io = ba_core::dom::file_phase("model.read");
    let bytes = ctx.files.read_input(path)?;
    drop(io);
    let _decode = ba_core::dom::file_phase("model.decode");
    let dir = asset_dir(path);
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Mesh".into());
    let files = &*ctx.files;
    let load = |relative: &str| -> Result<Vec<u8>, String> {
        let file = beside(&dir, relative)?;
        let file = files.source(&file).map_err(|e| e.message)?;
        files.read(&file).map_err(|e| e.message)
    };
    let decoded = match extension {
        "glb" | "gltf" => {
            let scene = ctx.engine.active_scene()?;
            let number = |key: &str, fallback: f64| {
                ctx.engine.get_json(scene, key).ok().and_then(|v| v.as_f64()).unwrap_or(fallback)
            };
            // Blender's glTF importer uses this product when mapping seconds to keys.
            let fps = (number("render.fps", 24.) * number("render.fps_base", 1.)) as f32;
            gltf::read_at(&bytes, &load, fps)
        }
        "obj" => obj::read_with(&bytes, &stem, &|relative| load(relative).ok(), obj::ReadOptions {
            split_objects: flag(params, "use_split_objects", true)?,
            split_groups: flag(params, "use_split_groups", false)?,
            vertex_groups: flag(params, "import_vertex_groups", false)?,
            close_spline_loops: flag(params, "close_spline_loops", true)?,
        }),
        "stl" => stl::read_with_facets(&bytes,&stem,flag(params,"use_facet_normal",false)?),
        "ply" => match ba_core::ply::read(&bytes, ply::color_mode(params.get("import_colors"))?) {
            Ok(data) => match data.into_splat() {
                Ok(splat) => return Ok(Imported::Splat(stem, splat)),
                Err(data) => ply::mesh_model(data, &stem),
            },
            Err(error) => Err(error),
        },
        _ => {
            let offset = match params.get("anim_offset") {
                None => 0.,
                Some(value) => value.as_f64().filter(|offset| offset.is_finite()).ok_or_else(|| {
                    invalid("anim_offset must be a finite frame offset", "Use 0 for the FBX take's original timing.")
                })?,
            };
            let use_anim = flag(params, "use_anim", true)?;
            fbx::read_for_scene(&bytes, offset, use_anim, &|relative| load(relative).ok())
        }
    };
    decoded.map(Imported::Model).map_err(|e| {
        failed(format!("Cannot import '{}': {e}", path.display()))
            .with_hint("Nothing was added to the scene.")
    })
}

/// Adds the meshes of a file to the document for a script, with their rigs, materials and
/// animations. A script lights and films its scene itself, so lights and cameras stay out.
/// Nothing for a kind of file that this importer does not read.
pub fn objects(
    engine: &mut NativeEngine,
    path: &Path,
) -> Result<Option<ba_ffi::HostImport>, CommandError> {
    let extension = path.extension().and_then(|ext| ext.to_str());
    let extension = extension.unwrap_or_default().to_ascii_lowercase();
    if !is_model_extension(&extension) {
        return Ok(None);
    }
    let mut files = DirectFiles;
    let mut ctx = NativeContext {
        engine,
        files: &mut files,
    };
    if is_usd(&extension) {
        let mut options = usd::ImportOptions::from_params(&Value::Null)?;
        // Cameras and lights become empties, so their children keep their place.
        options.import_cameras = false;
        options.import_lights = false;
        options.set_frame_range = false;
        let imported = usd_import(&mut ctx, path, &options)?;
        let (parts, others): (Vec<_>, Vec<_>) = imported.objects.into_iter().partition(|(_, _, mesh)| *mesh);
        return Ok(Some(ba_ffi::HostImport {
            parts: parts.into_iter().map(|(name, handle, _)| (name, handle)).collect(),
            others: others.into_iter().map(|(_, handle, _)| handle).collect(),
            joints: Vec::new(),
        }));
    }
    let mut model = match read(&mut ctx, path, &extension, &Value::Null)? {
        Imported::Model(model) => model,
        Imported::Splat(name, splat) => {
            let collection = ctx.engine.active_collection()?;
            let (object, _) = splat.create(ctx.engine, &name, collection, true)?;
            return Ok(Some(ba_ffi::HostImport {
                parts: Vec::new(), others: vec![object], joints: Vec::new(),
            }));
        }
    };
    model.cameras.clear();
    model.lights.clear();
    let options = BuildOptions {
        merge_vertices: false,
        merge_material_slots: true,
    };
    let names: Vec<_> = model.meshes.iter().map(|mesh| mesh.name.clone()).collect();
    let built = scene::build(ctx.engine, &mut model, &options)?;
    let mut handles = Vec::with_capacity(built.objects.len());
    for name in &built.objects {
        handles.push(ctx.engine.find(Kind::Object, name)?);
    }
    let others = handles.split_off(names.len());
    let mut joints = Vec::new();
    for ((skin, names), &rig) in model.skins.iter().zip(built.bones).zip(&others) {
        if !skin.joints.iter().any(|joint| joint.axes.is_some()) {
            continue;
        }
        let armature = ctx.engine.ptr(rig, "data")?;
        let mut rest = HashMap::new();
        for bone in ctx.engine.bones(armature.ok_or_else(|| failed("an armature has no data"))?)? {
            let value = ctx.engine.value(bone)?;
            let matrix = Mat4::from_cols_array(&value.floats::<16>("arm_mat"));
            rest.insert(value.string("name").to_owned(), Quat::from_mat4(&matrix).normalize());
        }
        let own: Vec<_> = skin.joints.iter().zip(names).filter_map(|(joint, bone)| {
            let to_bone = rest.get(&bone)?.inverse() * Quat::from_array(joint.axes?);
            Some((joint.name.clone(), bone, to_bone.normalize().to_array()))
        }).collect();
        if !own.is_empty() {
            joints.push((rig, own));
        }
    }
    Ok(Some(ba_ffi::HostImport {
        parts: names.into_iter().zip(handles).collect(),
        others,
        joints,
    }))
}

/// Resolve every MTL map the way Blender searches for it (beside the file, then
/// as written, then with spaces for underscores, then by base name) and keep
/// only the materials a face uses.
fn obj_materials(ctx: &mut NativeContext<'_>, path: &Path, model: &mut Model, params: &Value) -> Result<(), CommandError> {
    let dir = std::fs::canonicalize(path)
        .ok()
        .and_then(|file| file.parent().map(Path::to_owned))
        .unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).to_owned());
    let reuse = params.get("mtl_name_collision_mode").and_then(Value::as_str) == Some("REFERENCE_EXISTING");
    let used: std::collections::HashSet<usize> = model.meshes.iter()
        .flat_map(|mesh| mesh.slots.iter().flatten().copied())
        .collect();
    let mut remap = vec![None; model.materials.len()];
    let mut kept = Vec::new();
    for (index, mut material) in std::mem::take(&mut model.materials).into_iter().enumerate() {
        if !used.contains(&index) {
            continue;
        }
        let mtl = material.mtl.get_or_insert_default();
        mtl.reuse_existing = reuse;
        for map in &mut mtl.maps {
            let raw = map.path.clone();
            let base = Path::new(&raw).file_name().map(Path::new).map(|name| dir.join(name));
            let spaced = raw.replace('_', " ");
            let found = [Some(dir.join(&raw)), Some(PathBuf::from(&raw)), Some(dir.join(&spaced)), base]
                .into_iter()
                .flatten()
                .filter(|candidate| candidate.is_file())
                .find_map(|candidate| ctx.files.source(&candidate).ok());
            match found {
                Some(file) => {
                    map.size = ctx.files.read(&file).ok()
                        .and_then(|bytes| ::image::ImageReader::new(std::io::Cursor::new(bytes))
                            .with_guessed_format().ok()?.into_dimensions().ok())
                        .map_or([0; 2], |(w, h)| [w, h]);
                    map.path = file.to_string_lossy().into_owned();
                }
                None => {
                    map.path = dir.join(&raw).to_string_lossy().into_owned();
                    model.warnings.push(format!("texture '{raw}' was not found"));
                }
            }
        }
        // The graph comes from the MTL values; drop the generic packed images.
        let mtl = material.mtl.take();
        material = super::model::Material::named(material.name);
        material.mtl = mtl;
        remap[index] = Some(kept.len());
        kept.push(material);
    }
    for mesh in &mut model.meshes {
        for slot in &mut mesh.slots {
            *slot = slot.and_then(|index| remap[index]);
        }
    }
    model.materials = kept;
    model.textures.clear();
    Ok(())
}

/// `merge_verts`: weld vertices closer than `distance`, averaging their
/// positions and point data, then drop the faces and edges that collapse.
fn merge_by_distance(model: &mut Model, distance: f32) {
    for (index, mesh) in model.meshes.iter_mut().enumerate() {
        let count = mesh.positions.len();
        let mut order: Vec<usize> = (0..count).collect();
        order.sort_by(|&a, &b| mesh.positions[a][0].total_cmp(&mesh.positions[b][0]));
        let mut target = vec![usize::MAX; count];
        for (at, &first) in order.iter().enumerate() {
            if target[first] != usize::MAX {
                continue;
            }
            target[first] = first;
            let origin = glam::Vec3::from_array(mesh.positions[first]);
            for &next in &order[at + 1..] {
                if mesh.positions[next][0] - origin.x > distance {
                    break;
                }
                if target[next] == usize::MAX && origin.distance(mesh.positions[next].into()) <= distance {
                    target[next] = first;
                }
            }
        }
        // Keep the file's vertex order.
        let mut compact = vec![0u32; count];
        let mut members = vec![0u32; count];
        for &to in &target {
            members[to] += 1;
        }
        let mut merged = 0u32;
        for vertex in 0..count {
            if target[vertex] == vertex {
                compact[vertex] = merged;
                merged += 1;
            }
        }
        if merged as usize == count {
            continue;
        }
        let map: Vec<u32> = target.iter().map(|&to| compact[to]).collect();
        let average = |values: &[f32], width: usize| {
            let mut out = vec![0.0f32; merged as usize * width];
            for (vertex, row) in values.chunks_exact(width).enumerate() {
                let share = 1.0 / members[target[vertex]] as f32;
                for (sum, v) in out[map[vertex] as usize * width..].iter_mut().zip(row) {
                    *sum += v * share;
                }
            }
            out
        };
        mesh.positions = average(mesh.positions.as_flattened(), 3)
            .as_chunks::<3>()
            .0
            .to_vec();
        if let Some(Some(colors)) = model.obj.point_colors.get_mut(index) {
            *colors = average(colors.as_flattened(), 4).as_chunks::<4>().0.to_vec();
        }
        if let Some(Some(normals)) = model.obj.point_normals.get_mut(index) {
            *normals = average(normals.as_flattened(), 3).as_chunks::<3>().0.to_vec();
        }
        if let Some(attributes) = model.obj.attributes.get_mut(index) {
            for (_, width, values) in attributes {
                *values = average(values, *width);
            }
        }
        let (mut corners, mut uvs, mut normals, mut face_slots) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut face_offsets = vec![0u32];
        let mut ring: Vec<usize> = Vec::new();
        for (face, range) in mesh.faces().enumerate() {
            ring.clear();
            for corner in range {
                let v = map[mesh.corners[corner] as usize];
                if ring.last().is_none_or(|&last| map[mesh.corners[last] as usize] != v) {
                    ring.push(corner);
                }
            }
            while ring.len() > 1 && map[mesh.corners[ring[0]] as usize] == map[mesh.corners[ring[ring.len() - 1]] as usize] {
                ring.pop();
            }
            if ring.len() < 3 {
                continue;
            }
            for &corner in &ring {
                corners.push(map[mesh.corners[corner] as usize]);
                uvs.extend(mesh.uvs.get(corner).copied());
                normals.extend(mesh.normals.get(corner).copied());
            }
            face_offsets.push(corners.len() as u32);
            face_slots.extend(mesh.face_slots.get(face).copied());
        }
        if !mesh.face_offsets.is_empty() {
            mesh.face_offsets = face_offsets;
        }
        (mesh.corners, mesh.uvs, mesh.normals, mesh.face_slots) = (corners, uvs, normals, face_slots);
        for edge in &mut mesh.edges {
            *edge = edge.map(|v| map[v as usize]);
        }
        mesh.edges.retain(|[a, b]| a != b);
    }
}

/// Blender's `clamp_size`: scale every object down when the whole import is larger.
fn clamp_objects(model: &mut Model, clamp: f32, global_scale: f32) {
    let mut low = [f32::MAX; 3];
    let mut high = [f32::MIN; 3];
    for mesh in &model.meshes {
        for p in &mesh.positions {
            for axis in 0..3 {
                low[axis] = low[axis].min(p[axis]);
                high[axis] = high[axis].max(p[axis]);
            }
        }
    }
    for p in model.obj.curves.iter().flat_map(|curve| &curve.points) {
        for axis in 0..3 {
            low[axis] = low[axis].min(p[axis]);
            high[axis] = high[axis].max(p[axis]);
        }
    }
    let size = (0..3).map(|axis| high[axis] - low[axis]).fold(0.0_f32, f32::max);
    if size > 0. && clamp < size * global_scale {
        let scale = Mat4::from_scale(glam::Vec3::splat(clamp / size / global_scale));
        for mesh in &mut model.meshes {
            mesh.set_matrix(mesh.matrix() * scale);
        }
        for curve in &mut model.obj.curves {
            curve.transform *= scale;
        }
    }
}

fn is_usd(extension: &str) -> bool {
    matches!(extension, "usd" | "usda" | "usdc" | "usdz")
}

fn is_model_extension(extension: &str) -> bool {
    matches!(extension, "glb" | "gltf" | "obj" | "stl" | "ply" | "fbx") || is_usd(extension)
}

pub fn asset_import(ctx: &mut NativeContext<'_>, params: &Value) -> Result<Value, CommandError> {
    let started = Instant::now();
    let raw = required_text(
        params,
        "path",
        "Pass the asset's path, e.g. {\"path\": \"/assets/hero.glb\"}.",
    )?;
    let path = ctx.files.source(Path::new(raw))?;
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if extension == "abc" {
        return super::alembic::import(ctx, path, params);
    }
    if !is_model_extension(&extension) {
        return Err(invalid(
            format!(
                "Cannot import '{}': the path must end in {EXTENSIONS}",
                path.display()
            ),
            "For a .blend library use asset.load with datablocks.",
        ));
    }
    if extension != "fbx"
        && (params.get("anim_offset").is_some_and(|value| value.as_f64() != Some(0.))
            || params.get("use_anim").is_some_and(|value| value.as_bool() != Some(true)))
    {
        return Err(invalid("anim_offset and use_anim are FBX import options", "Remove those options for other formats."));
    }
    if is_usd(&extension) {
        let options = usd::ImportOptions::from_params(params)?;
        let imported = usd_import(ctx, &path, &options)?;
        let loaded = imported.objects.len();
        return Ok(result(ctx, &path, &imported.datablocks, loaded, imported.warnings, started));
    }
    let mut options = BuildOptions {
        merge_vertices: flag(params, "merge_vertices", false)?,
        merge_material_slots: flag(params, "import_merge_material_slots", true)?,
    };
    let pointcloud = flag(params, "import_point_as_pointcloud", false)?;
    let pack = flag(params, "import_pack_images", true)?;
    let mut model = match read(ctx, &path, &extension, params)? {
        Imported::Model(model) => model,
        Imported::Splat(name, splat) => {
            let matrix = super::model::exchange_transform(ctx.engine, params, false, false)?;
            let (_, rotation, scale) = scene::decompose(matrix)
                .ok_or_else(|| invalid("invalid PLY object transform", "Check PLY import axes and scale."))?;
            let attrs = flag(params, "import_attributes", true)?;
            let collection = ctx.engine.active_collection()?;
            let (object_name, cloud_name) = ctx.engine.transaction(|e| {
                let (object, cloud) = splat.create(e, &name, collection, attrs)?;
                e.set_vec(object, "rotation_euler", &rotation)?;
                e.set_vec(object, "scale", &scale)?;
                Ok((e.value(object)?.id_name().to_owned(), e.value(cloud)?.id_name().to_owned()))
            })?;
            let datablocks = BTreeMap::from([
                ("objects".into(), vec![object_name]),
                ("pointclouds".into(), vec![cloud_name]),
            ]);
            return Ok(result(ctx, &path, &datablocks, 1, Vec::new(), started));
        }
    };
    if matches!(extension.as_str(),"obj"|"stl"|"ply") {
        let transform=super::model::exchange_transform(ctx.engine,params,extension=="obj",false)?;
        if transform!=Mat4::IDENTITY {
            for mesh in &mut model.meshes {mesh.set_matrix(transform*mesh.matrix());}
            for curve in &mut model.obj.curves { curve.transform = transform * curve.transform; }
        }
    }
    if extension == "obj" {
        obj_materials(ctx, &path, &mut model, params)?;
        for mesh in &mut model.meshes {
            // Point colours are written as a point attribute after the build.
            mesh.colors.clear();
        }
        let clamp = params.get("clamp_size").and_then(Value::as_f64).unwrap_or(0.) as f32;
        if clamp > 0. {
            clamp_objects(&mut model, clamp, params.get("global_scale").and_then(Value::as_f64).unwrap_or(1.) as f32);
        }
    }
    if extension == "ply" {
        if !flag(params, "import_attributes", true)? {
            model.obj.attributes.clear();
        }
        // Colours and attributes are point data, added after the build.
        for mesh in &mut model.meshes {
            mesh.colors.clear();
        }
        if std::mem::take(&mut options.merge_vertices) {
            merge_by_distance(&mut model, 0.0001);
        }
    }
    // `collection_separator` splits object names into nested collections.
    let separator = params.get("collection_separator").and_then(Value::as_str).and_then(|s| s.chars().next());
    let mut hierarchy = Vec::new();
    if extension == "obj"
        && let Some(separator) = separator
    {
        for (index, mesh) in model.meshes.iter_mut().enumerate() {
            if let Some((parents, name)) = mesh.name.rsplit_once(separator) {
                let parents: Vec<String> = parents.split(separator).filter(|p| !p.is_empty()).map(str::to_owned).collect();
                mesh.name = if name.is_empty() { "Untitled".into() } else { name.to_owned() };
                hierarchy.push((index, parents));
            }
        }
    }
    let point_colors = std::mem::take(&mut model.obj.point_colors);
    let attributes = std::mem::take(&mut model.obj.attributes);
    let groups = std::mem::take(&mut model.obj.groups);
    if pointcloud {
        model
            .warnings
            .push("point clouds are imported as mesh vertices".into());
    }
    if !pack && !model.textures.is_empty() {
        model.warnings.push(
            "images were packed: the native importer keeps no external image references".into(),
        );
    }
    let mesh_count = model.meshes.len();
    let built = scene::build(ctx.engine, &mut model, &options)?;
    if !hierarchy.is_empty() {
        let root = ctx.engine.active_collection()?;
        for (index, parents) in hierarchy {
            let Some(name) = built.objects.get(index) else { continue };
            let object = ctx.engine.find(Kind::Object, name)?;
            let mut target = root;
            for part in &parents {
                let existing = ctx.engine.value(target)?.list("children")
                    .filter_map(|child| child.follow("collection"))
                    .find(|child| child.id_name() == part)
                    .map(|child| child.id_name().to_owned());
                target = match existing {
                    Some(name) => ctx.engine.find(Kind::Collection, &name)?,
                    None => {
                        let collection = ctx.engine.create(Kind::Collection, &scene::id_name(ctx.engine, part, "Collection"))?;
                        ctx.engine.link_child(target, collection)?;
                        collection
                    }
                };
            }
            if target != root {
                ctx.engine.link_object(target, object)?;
                ctx.engine.unlink_object(root, object)?;
            }
        }
    }
    for (index, name) in built.objects.iter().take(mesh_count).enumerate() {
        let colors = point_colors.get(index).and_then(Option::as_ref);
        let vertex_groups = groups.get(index).filter(|groups| !groups.is_empty());
        let attributes = attributes.get(index).map_or(&[][..], Vec::as_slice);
        if colors.is_none() && vertex_groups.is_none() && attributes.is_empty() {
            continue;
        }
        let object = ctx.engine.find(Kind::Object, name)?;
        if let Some(colors) = colors
            && let Some(data) = ctx.engine.ptr(object, "data")?
        {
            use ba_core::dom::{MeshAttributeDomain, MeshAttributeType, MeshAttributeValues};
            let flat: Vec<f32> = colors.iter().flatten().copied().collect();
            let name = if extension == "ply" { "Col" } else { "Color" };
            ctx.engine.mesh_attribute_set(data, name, MeshAttributeDomain::Point,
                MeshAttributeType::FloatColor, MeshAttributeValues::Floats(&flat))?;
        }
        if !attributes.is_empty()
            && let Some(data) = ctx.engine.ptr(object, "data")?
        {
            use ba_core::dom::{MeshAttributeDomain, MeshAttributeType, MeshAttributeValues};
            for (name, width, values) in attributes {
                let kind = if *width == 3 { MeshAttributeType::FloatVector } else { MeshAttributeType::Float };
                ctx.engine.mesh_attribute_set(data, name, MeshAttributeDomain::Point, kind, MeshAttributeValues::Floats(values))?;
            }
        }
        if let Some(vertex_groups) = vertex_groups {
            let batch: Vec<_> = vertex_groups.iter().map(|(group, vertices)| {
                (group.clone(), vertices.iter().map(|&v| v as i32).collect(), vec![1.0; vertices.len()])
            }).collect();
            ctx.engine.vertex_groups_assign_batch(object, &batch)?;
        }
    }
    let loaded = built.objects.len();
    let mut warnings = model.warnings;
    warnings.extend(built.warnings);
    Ok(result(ctx, &path, &built.datablocks, loaded, warnings, started))
}

fn result(
    ctx: &NativeContext<'_>,
    path: &Path,
    datablocks: &BTreeMap<String, Vec<String>>,
    loaded: usize,
    warnings: Vec<String>,
    started: Instant,
) -> Value {
    let mut result = json!({
        "path": path.to_string_lossy(),
        "link": false,
        "override": false,
        "datablocks": datablocks,
        "loaded_count": loaded,
        "shadowed": [],
        "libraries": library::linked_libraries(ctx.engine),
        "elapsed_ms": elapsed_ms(started),
    });
    if !warnings.is_empty() {
        result["warnings"] = json!(warnings);
    }
    result
}

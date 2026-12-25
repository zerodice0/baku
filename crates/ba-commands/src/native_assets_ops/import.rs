//! "asset.import": a glTF, OBJ, STL or FBX file as new editable objects.
use super::{
    NativeContext, elapsed_ms, failed, fbx, files::DirectFiles, flag, gltf, invalid, library,
    model::{Model, Target},
    obj, ply, required_text,
    scene::{self, BuildOptions},
    stl, usd,
};
use ba_core::dom::{Kind, NativeEngine};
use ba_protocol::CommandError;
use glam::{Mat4, Quat};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

const EXTENSIONS: &str = ".glb, .gltf, .obj, .stl, .ply, .fbx, .usd, .usda, .usdc, .usdz or .abc";

/// A resource a file names beside itself: a file in the asset's directory or
/// below it, also after every link on the way is followed.
fn beside(dir: &Path, relative: &str) -> Result<PathBuf, String> {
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

/// Reads the model formats shared by `asset.import` and the script host.
fn read(
    ctx: &mut NativeContext<'_>,
    path: &Path,
    extension: &str,
    params: &Value,
) -> Result<Model, CommandError> {
    let bytes = ctx.files.read(path)?;
    // Resources are found beside the file itself, not beside a link to it.
    let dir = std::fs::canonicalize(path)
        .ok()
        .and_then(|file| file.parent().map(Path::to_owned))
        .unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).to_owned());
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
    match extension {
        "glb" | "gltf" => {
            let scene = ctx.engine.active_scene()?;
            let number = |key: &str, fallback: f64| {
                ctx.engine.get_json(scene, key).ok().and_then(|v| v.as_f64()).unwrap_or(fallback)
            };
            // Blender's glTF importer uses this product when mapping seconds to keys.
            let fps = (number("render.fps", 24.) * number("render.fps_base", 1.)) as f32;
            gltf::read_at(&bytes, &load, fps)
        }
        "obj" => obj::read(&bytes, &stem, &|relative| load(relative).ok()),
        "stl" => stl::read(&bytes, &stem),
        "ply" => ply::read(&bytes, &stem),
        "usd" | "usda" | "usdc" | "usdz" => {
            let name = path.file_name().unwrap_or_else(|| std::ffi::OsStr::new("stage.usd"));
            let fps = super::animation::fps(ctx.engine)? as f32;
            usd::read(bytes, dir.join(name), &load, fps)
        }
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
    }
    .map_err(|e| {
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
    let mut model = read(&mut ctx, path, &extension, &Value::Null)?;
    model.cameras.clear();
    model.lights.clear();
    for node in &mut model.usd.nodes {
        if matches!(node.target, Some(Target::Camera(_) | Target::Light(_))) {
            // Keep the namespace transform for children, but omit the optical data.
            node.target = None;
        }
    }
    let options = BuildOptions {
        merge_vertices: false,
        merge_material_slots: true,
    };
    let built = scene::build(ctx.engine, &model, &options)?;
    let mut handles = Vec::with_capacity(built.objects.len());
    for name in &built.objects {
        handles.push(ctx.engine.find(Kind::Object, name)?);
    }
    let others = handles.split_off(model.meshes.len());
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
    let names = model.meshes.into_iter().map(|mesh| mesh.name);
    Ok(Some(ba_ffi::HostImport {
        parts: names.zip(handles).collect(),
        others,
        joints,
    }))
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
    let options = BuildOptions {
        merge_vertices: flag(params, "merge_vertices", false)?,
        merge_material_slots: flag(params, "import_merge_material_slots", true)?,
    };
    let pointcloud = flag(params, "import_point_as_pointcloud", false)?;
    let pack = flag(params, "import_pack_images", true)?;
    let mut model = read(ctx, &path, &extension, params)?;
    if pointcloud && !is_usd(&extension) {
        model
            .warnings
            .push("point clouds are imported as mesh vertices".into());
    }
    if !pack && !model.textures.is_empty() {
        model.warnings.push(
            "images were packed: the native importer keeps no external image references".into(),
        );
    }
    let built = scene::build(ctx.engine, &model, &options)?;
    let loaded = built.objects.len();
    let mut warnings = model.warnings;
    warnings.extend(built.warnings);
    let mut result = json!({
        "path": path.to_string_lossy(),
        "link": false,
        "override": false,
        "datablocks": built.datablocks,
        "loaded_count": loaded,
        "shadowed": [],
        "libraries": library::linked_libraries(ctx.engine),
        "elapsed_ms": elapsed_ms(started),
    });
    if !warnings.is_empty() {
        result["warnings"] = json!(warnings);
    }
    Ok(result)
}

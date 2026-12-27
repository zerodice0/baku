use super::*;
use crate::native_script_ops::rna::{apidata, render};
use glam::{EulerRot, Mat4, Quat, Vec3};
use std::path::Path;

const SIZE: i32 = 128;
const GEOMETRY: &[i64] = &[1, 2, 3, 4, 5, 27, 28, 29, 30];
const INTERNAL: &[Kind] = &[Kind::Material, Kind::Texture, Kind::Image, Kind::World, Kind::Light];

fn geometry(e: &NativeEngine, id: Handle) -> bool {
    e.value(id).is_ok_and(|v| v.ty() == "Object" && GEOMETRY.contains(&v.int("type")))
}

fn collection_has_geometry(e: &NativeEngine, id: Handle) -> bool {
    let Ok(root) = e.value(id) else { return false; };
    let mut seen = std::collections::HashSet::new();
    let mut pending = vec![root];
    while let Some(collection) = pending.pop() {
        if !seen.insert(collection.old()) { continue; }
        for object in collection.list("gobject").filter_map(|link| link.follow("ob")) {
            if object.int("visibility_flag") & 4 != 0 { continue; }
            if GEOMETRY.contains(&object.int("type")) { return true; }
            if object.int("transflag") & (1 << 8) != 0 && let Some(instance) = object.follow("instance_collection") {
                pending.push(instance);
            }
        }
        pending.extend(collection.list("children").filter_map(|link| link.follow("collection"))
            .filter(|child| child.int("flag") & (1 << 3) == 0));
    }
    false
}

fn supported(e: &NativeEngine, id: Handle) -> bool {
    match e.kind(id).ok() {
        Some(Kind::Object) => geometry(e, id),
        Some(Kind::Scene) => e.value(id).is_ok_and(|v| v.ptr("camera") != 0),
        Some(Kind::Collection) => collection_has_geometry(e, id),
        Some(Kind::Action) => true,
        Some(kind) => INTERNAL.contains(&kind),
        None => false,
    }
}

pub(super) fn poll<const OBJECT: bool>(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    (t.area.is_some() || t.member("window").is_some())
        && (!OBJECT || t.active(e).is_some_and(|h| geometry(e, h)))
        && previews::preview_targets(t).any(|h| previews::editable(e, h) && (OBJECT || supported(e, h)))
}

// Blender release/datafiles preview scenes, migrated without changing their
// content in Blender 5.3.1 (upstream GPL-2.0-or-later).
const SHADER_SCENE: &[u8] = include_bytes!("preview_scene.blend");
const GREASE_SCENE: &[u8] = include_bytes!("preview_grease_pencil.blend");

fn render_pixels(e: &mut NativeEngine, renderer: &str, size: i32) -> Rna<image::RgbaImage> {
    let out = crate::handlers::render::render_id_preview(e, renderer, size)
        .map_err(|err| ShimError::value(err.message))?;
    image::RgbaImage::from_raw(out.width, out.height, out.rgba)
        .ok_or_else(|| ShimError::value("invalid preview render pixels"))
}

fn shader_previews(e: &NativeEngine, source: Handle) -> Rna<(image::RgbaImage, image::RgbaImage)> {
    let kind = e.kind(source)?;
    let value = e.value(source)?;
    let template = if kind == Kind::Material && value.ptr("gp_style") != 0 { GREASE_SCENE } else { SHADER_SCENE };
    let variant = match kind {
        Kind::Light => "Lamp",
        Kind::World => "Sky",
        _ => match value.int("pr_type") {
            0 => "Flat",
            1 => "Sphere",
            2 => "Cube",
            3 => "Shader Ball",
            4 => "World Sphere",
            6 => "Lamp",
            7 => "Sky",
            10 => "Hair",
            11 => "Atmosphere",
            12 => "Cloth",
            13 => "Fluid",
            _ => return Err(ShimError::value("unknown material preview object")),
        },
    };
    let current = e.active_scene()?;
    let renderer = e.value(current)?.string("r.engine");
    let eevee = renderer == "BLENDER_EEVEE";
    let path = e.file_path();
    let mut preview = NativeEngine::from_bytes_at(template, path.clone().into(), e.gpu_enabled())?;
    let imported = preview.load_ids(e.document(), &path, &[source.old()], ba_blend::linker::Mode::Append)?[0];
    let scene = preview.active_scene()?;
    preview.scene_set_frame(e.frame())?;
    preview.rna_set_bool("scene.render.film_transparent", kind != Kind::World)?;
    for prop in [
        "display_settings.display_device", "view_settings.view_transform",
        "view_settings.look", "view_settings.exposure", "view_settings.gamma",
    ] {
        preview.set_json(scene, prop, e.get_json(current, prop)?)?;
    }
    let master = preview.ptr(scene, "collection")?.ok_or_else(|| ShimError::missing("preview scene collection"))?;
    for collection in preview.collection_items(master, "children")? {
        let hidden = preview.value(collection)?.id_name() != variant;
        preview.set_bool(collection, "hide_render", hidden)?;
    }

    match kind {
        Kind::World => preview.set_ptr(scene, "world", Some(imported))?,
        Kind::Light => {
            let world = preview.create(Kind::World, "Preview Light World")?;
            preview.enable_world_nodes(world)?;
            let tree = preview.ptr(world, "node_tree")?.ok_or_else(|| ShimError::missing("preview world shader"))?;
            let node = preview.find_node(tree, "Background")?;
            let color = preview.collection_items(node, "inputs")?.into_iter().next()
                .ok_or_else(|| ShimError::missing("background color socket"))?;
            preview.set_socket_color(color, [0.; 4])?;
            preview.set_ptr(scene, "world", Some(world))?;
        }
        _ if eevee => {
            if let Ok(world) = preview.find(Kind::World, "WorldFloor") {
                preview.set_ptr(scene, "world", Some(world))?;
            }
        }
        _ => {}
    }
    let floor_material = if eevee { None } else { preview.find(Kind::Material, "FloorHidden").ok() };
    for object in preview.items(Kind::Object) {
        let value = preview.value(object)?;
        if value.id_name() == "Floor" {
            preview.set_bool(object, "hide_render", eevee)?;
            if let Some(material) = floor_material {
                let mesh = preview.ptr(object, "data")?.ok_or_else(|| ShimError::missing("preview floor mesh"))?;
                preview.set_material_slot(mesh, 0, Some(material))?;
            }
        } else if value.id_name().starts_with('p') {
            let slot = (value.int("actcol") - 1).max(0);
            if kind == Kind::Light && value.int("type") == 10 {
                preview.set_ptr(object, "data", Some(imported))?;
            } else if kind == Kind::Material && slot < value.int("totcol") {
                let data = preview.ptr(object, "data")?.ok_or_else(|| ShimError::missing("preview object data"))?;
                preview.set_vec(object, "color", &[0., 0., 0., 0.])?;
                preview.set_material_slot(data, slot as usize, Some(imported))?;
            }
        }
    }
    let icon = render_pixels(&mut preview, renderer, 32)?;
    let image = render_pixels(&mut preview, renderer, SIZE)?;
    Ok((icon, image))
}

fn fit_camera(e: &mut NativeEngine, scene: Handle, orientation: Quat) -> Rna<()> {
    let camera_data = e.create(Kind::Camera, "Preview Camera")?;
    e.set_f64(camera_data, "lens", 85.)?;
    let camera = e.create_object("Preview Camera", Some(camera_data))?;
    let matrix = Mat4::from_quat(orientation).to_cols_array();
    e.set_json(camera, "matrix_world", serde_json::json!(matrix))?;
    e.set_ptr(scene, "camera", Some(camera))?;
    e.rna_set_i32("scene.render.resolution_x", SIZE)?;
    e.rna_set_i32("scene.render.resolution_y", SIZE)?;

    let instances = e.apidata_graph_instances(e.view_layer()?)?;
    let mut points = Vec::with_capacity(instances.len() * 8);
    let mut near = f32::INFINITY;
    let mut far = f32::NEG_INFINITY;
    let forward = orientation * -Vec3::Z;
    for (ob, _, matrix, _, _, show_self, _) in instances {
        if !show_self || !geometry(e, ob) { continue; }
        let world = Mat4::from_cols_array(&matrix);
        for corner in e.object_bound_box(ob, true)? {
            let p = world.transform_point3(Vec3::from_array(corner));
            if !p.is_finite() { continue; }
            let distance = p.dot(forward);
            near = near.min(distance);
            far = far.max(distance);
            points.push(p.to_array());
        }
    }
    if points.len() < 2 { return Err(ShimError::value("no geometry to frame for the preview")); }
    let (position, _) = e.api_camera_fit(camera, &points)?;
    let distance = Vec3::from_array(position).dot(forward);
    const CLIP_MIN: f32 = 1e-6;
    let start = (near - distance).max(CLIP_MIN);
    let end = (far - distance).max(start + CLIP_MIN);
    e.set_vec(camera, "location", &position)?;
    e.set_f64(camera_data, "clip_start", f64::from(start))?;
    e.set_f64(camera_data, "clip_end", f64::from(end))
}

fn rendered(e: &mut NativeEngine, source: Handle, active: Option<Handle>, warnings: &mut Vec<String>) -> Rna<(image::RgbaImage, image::RgbaImage)> {
    let before = e.checkpoint();
    let result = (|| {
        let kind = e.kind(source)?;
        let frame = e.frame();
        let current = e.active_scene()?;
        if kind == Kind::Scene {
            e.activate_scene(source)?;
        } else if kind == Kind::Action {
            if e.ptr(current, "camera")?.is_none() {
                return Err(ShimError::value("the scene needs a camera to preview an Action"));
            }
            if let Some(armature) = active.filter(|&h| e.value(h).is_ok_and(|v| v.ptr("pose") != 0)) {
                if !e.apply_action_preview_pose(armature, source)? {
                    warnings.push("The Action has no pose slots".to_owned());
                }
            } else {
                warnings.push("No active posed armature; could not apply the Action for the preview".to_owned());
            }
        } else {
            let mut orientation = Quat::from_euler(EulerRot::XYZ, std::f32::consts::PI * 0.4, 0., std::f32::consts::PI * 0.1);
            if kind == Kind::Object {
                let (_, rotation, _) = Mat4::from_cols_array(&e.object_world_matrix(source)?).to_scale_rotation_translation();
                if rotation.is_finite() { orientation = rotation * orientation; }
            }
            let scene = e.create(Kind::Scene, "Preview Scene")?;
            e.activate_scene(scene)?;
            e.scene_set_frame(frame)?;
            let master = e.ptr(scene, "collection")?.ok_or_else(|| ShimError::missing("preview scene collection"))?;
            if kind == Kind::Collection {
                let empty = e.create_object("Preview Collection Instance", None)?;
                e.set_ptr(empty, "instance_collection", Some(source))?;
                e.set_json(empty, "instance_type", json!("COLLECTION"))?;
                e.link_object(master, empty)?;
            } else {
                e.link_object(master, source)?;
                if e.value(source)?.ptr("id.lib") == 0 {
                    e.set_bool(source, "hide_render", false)?;
                    e.set_bool(source, "hide_viewport", false)?;
                }
            }
            e.set_json(scene, "display.shading.color_type", json!("TEXTURE"))?;
            let flag = e.value(scene)?.int("display.shading.flag");
            e.set_json(scene, "display.shading.flag", json!(flag | (1 << 2)))?;
            fit_camera(e, scene, orientation)?;
        }
        e.rna_set_bool("scene.render.film_transparent", matches!(kind, Kind::Object | Kind::Collection))?;
        let icon = render_pixels(e, "BLENDER_WORKBENCH", 32)?;
        let image = render_pixels(e, "BLENDER_WORKBENCH", SIZE)?;
        Ok((icon, image))
    })();
    e.restore(&before)?;
    result
}

fn primary(run: &mut Run<'_>, id: Handle, active: Option<Handle>, warnings: &mut Vec<String>) -> Rna<()> {
    match run.engine.kind(id)? {
        Kind::Image => {
            let pixels = render::image_user_pixels(run, id, None, None)?;
            run.engine.apidata_generate_image_preview(id, &pixels)
        }
        Kind::Texture => apidata::texture_preview(run, id),
        _ => {
            if run.policy.confined() { return Err(ShimError::value("preview rendering may access external shader and image resources")); }
            store_rendered(run.engine, id, active, warnings)
        }
    }
}

fn store_rendered(e: &mut NativeEngine, id: Handle, active: Option<Handle>, warnings: &mut Vec<String>) -> Rna<()> {
    let (icon, image) = if matches!(e.kind(id)?, Kind::Light | Kind::World | Kind::Material) {
        shader_previews(e, id)?
    } else {
        rendered(e, id, active, warnings)?
    };
    e.editor_preview_store_rendered([id], icon, image)
}

pub(super) fn generate<const OBJECT: bool>(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let active = t.active(run.engine);
    let mut targets = previews::preview_targets(t).filter(|&h| previews::editable(run.engine, h)
        && (OBJECT || supported(run.engine, h))).peekable();
    if targets.peek().is_none() { return Ok(CANCELLED); }
    let targets: Vec<_> = targets.collect();
    if OBJECT {
        let Some(source) = active else { return Ok(CANCELLED); };
        if run.policy.confined() { return Err(ShimError::value("preview rendering may access external shader and image resources")); }
        let (icon, image) = rendered(run.engine, source, active, warnings)?;
        run.engine.editor_preview_store_rendered(targets, icon, image)?;
    } else {
        for id in targets {
            if run.cancelled() { return Err(ShimError::value("preview generation cancelled")); }
            primary(run, id, active, warnings)?;
        }
    }
    Ok(FINISHED)
}

fn ensure_id(e: &NativeEngine, id: Handle) -> bool {
    previews::editable(e, id) && e.value(id).is_ok_and(|v| v.int("id.us") != 0
        && !v.follow("preview").is_some_and(|p| p.pointers("rect").filter(|&x| x != 0).count() == 2))
}

pub(super) fn ensure(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let active = t.active(run.engine);
    for &kind in INTERNAL {
        for id in run.engine.items(kind) {
            if run.cancelled() { return Err(ShimError::value("preview generation cancelled")); }
            if ensure_id(run.engine, id) { primary(run, id, active, warnings)?; }
        }
    }
    Ok(FINISHED)
}

pub(super) fn batch(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Err(ShimError::invalid("choose .blend files before generating previews")); }
    if run.policy.confined() || run.policy.rollback { return Err(ShimError::value("batch preview generation writes .blend files and resolves their external resources")); }
    let backup = operator_bool(k, "use_backups", true)?;
    let directory = Path::new(operator_string(k, "directory", "")?);
    let mut kinds = Vec::new();
    for (key, kinds_for_option) in [
        ("use_scenes", &[Kind::Scene][..]), ("use_collections", &[Kind::Collection]),
        ("use_objects", &[Kind::Object]), ("use_intern_data", INTERNAL),
    ] {
        if operator_bool(k, key, true)? { kinds.extend_from_slice(kinds_for_option); }
    }
    let Some(files) = k.get("files") else { return Ok(FINISHED); };
    for file in files.as_array().ok_or_else(|| ShimError::value("'files' expects file elements"))? {
        let name = file.get("name").and_then(Value::as_str).ok_or_else(|| ShimError::value("file element needs a name"))?;
        let path = directory.join(name);
        let path = path.to_str().ok_or_else(|| ShimError::value("path is not UTF-8"))?;
        let dest = previews::write_path(run, path)?;
        let bytes = previews::read_file(run, path)?;
        let mut e = NativeEngine::from_bytes_at(&bytes, dest.clone(), run.engine.gpu_enabled())?;
        for &kind in &kinds {
            for id in e.items(kind) {
                if run.cancelled() { return Err(ShimError::value("preview generation cancelled")); }
                if !previews::editable(&e, id) || !supported(&e, id) { continue; }
                if INTERNAL.contains(&kind) && !ensure_id(&e, id) { continue; }
                match kind {
                    Kind::Image => {
                        let pixels = e.image_pixels(id)?;
                        e.apidata_generate_image_preview(id, &pixels)?;
                    }
                    Kind::Texture => {
                        let image = if e.value(id)?.int("type") == 8 { e.ptr(id, "image")? } else { None };
                        let image = image.map(|h| e.image_pixels(h)).transpose()?;
                        apidata::texture_preview_pixels(&mut e, id, image.as_ref())?;
                    }
                    _ => store_rendered(&mut e, id, None, warnings)?,
                }
            }
        }
        if backup {
            let backup = previews::write_path(run, &format!("{path}1"))?;
            ba_supervisor::durable::write_atomic(&backup, &bytes).map_err(ShimError::value)?;
        }
        e.file_save(&dest, true, false)?;
    }
    Ok(FINISHED)
}

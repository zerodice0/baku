use super::*;
use std::fmt::Write;

struct Preset {
    dir: &'static str,
    defines: &'static [&'static str],
    paths: &'static str,
}

const PRESETS: &[Preset] = &[
    Preset { dir:"camera", defines:&["cam = bpy.context.camera"], paths:"cam.sensor_width cam.sensor_height cam.sensor_fit" },
    Preset { dir:"safe_areas", defines:&["safe_areas = bpy.context.scene.safe_areas"], paths:"safe_areas.title safe_areas.action safe_areas.title_center safe_areas.action_center" },
    Preset { dir:"tracking_camera", defines:&["camera = bpy.context.edit_movieclip.tracking.camera"], paths:"camera.sensor_width camera.pixel_aspect camera.k1 camera.k2 camera.k3" },
    Preset { dir:"tracking_track_color", defines:&["track = bpy.context.edit_movieclip.tracking.tracks.active"], paths:"track.color track.use_custom_color" },
    Preset { dir:"tracking_settings", defines:&["settings = bpy.context.edit_movieclip.tracking.settings"], paths:"settings.default_correlation_min settings.default_pattern_size settings.default_search_size settings.default_frames_limit settings.default_pattern_match settings.default_margin settings.default_motion_model settings.use_default_brute settings.use_default_normalization settings.use_default_mask settings.use_default_red_channel settings.use_default_green_channel settings.use_default_blue_channel settings.default_weight" },
    Preset { dir:"cloth", defines:&["cloth = bpy.context.cloth"], paths:"cloth.settings.quality cloth.settings.mass cloth.settings.air_damping cloth.settings.bending_model cloth.settings.tension_stiffness cloth.settings.compression_stiffness cloth.settings.shear_stiffness cloth.settings.bending_stiffness cloth.settings.tension_damping cloth.settings.compression_damping cloth.settings.shear_damping cloth.settings.bending_damping cloth.settings.use_internal_springs cloth.settings.internal_spring_max_length cloth.settings.internal_spring_max_diversion cloth.settings.internal_spring_normal_check cloth.settings.internal_tension_stiffness cloth.settings.internal_compression_stiffness cloth.settings.internal_tension_stiffness_max cloth.settings.internal_compression_stiffness_max cloth.settings.use_pressure cloth.settings.uniform_pressure_force cloth.settings.use_pressure_volume cloth.settings.target_volume cloth.settings.pressure_factor cloth.settings.fluid_density" },
    Preset { dir:"node_color", defines:&["node = bpy.context.active_node"], paths:"node.color node.use_custom_color" },
    Preset { dir:"hair_dynamics", defines:&["psys = bpy.context.particle_system", "cloth = bpy.context.particle_system.cloth", "settings = bpy.context.particle_system.cloth.settings", "collision = bpy.context.particle_system.cloth.collision_settings"], paths:"settings.quality settings.mass settings.bending_stiffness psys.settings.bending_random settings.bending_damping settings.air_damping settings.internal_friction settings.density_target settings.density_strength settings.voxel_cell_size settings.pin_stiffness" },
    Preset { dir:"color_management/white_balance", defines:&["view_settings = bpy.context.scene.view_settings"], paths:"view_settings.white_balance_temperature view_settings.white_balance_tint" },
    Preset { dir:"cycles/integrator", defines:&["cycles = bpy.context.scene.cycles"], paths:"cycles.max_bounces cycles.diffuse_bounces cycles.glossy_bounces cycles.transmission_bounces cycles.volume_bounces cycles.transparent_max_bounces cycles.caustics_reflective cycles.caustics_refractive cycles.blur_glossy cycles.use_fast_gi cycles.ao_bounces cycles.ao_bounces_render" },
    Preset { dir:"cycles/performance", defines:&["render = bpy.context.scene.render", "cycles = bpy.context.scene.cycles"], paths:"render.threads_mode render.use_persistent_data cycles.debug_use_spatial_splits cycles.debug_use_compact_bvh cycles.debug_use_hair_bvh cycles.debug_bvh_time_steps cycles.tile_size" },
    Preset { dir:"cycles/sampling", defines:&["cycles = bpy.context.scene.cycles"], paths:"cycles.use_adaptive_sampling cycles.samples cycles.adaptive_threshold cycles.adaptive_min_samples cycles.time_limit cycles.use_denoising cycles.denoiser cycles.denoising_input_passes cycles.denoising_prefilter cycles.denoising_quality" },
    Preset { dir:"cycles/viewport_sampling", defines:&["cycles = bpy.context.scene.cycles"], paths:"cycles.use_preview_adaptive_sampling cycles.preview_samples cycles.preview_adaptive_threshold cycles.preview_adaptive_min_samples cycles.use_preview_denoising cycles.preview_denoiser cycles.preview_denoising_input_passes cycles.preview_denoising_prefilter cycles.preview_denoising_quality cycles.preview_denoising_start_sample" },
    Preset { dir:"eevee/raytracing", defines:&["eevee = bpy.context.scene.eevee", "options = eevee.ray_tracing_options"], paths:"eevee.ray_tracing_method options.resolution_scale options.trace_max_roughness options.screen_trace_quality options.screen_trace_thickness options.use_denoise options.denoise_spatial options.denoise_temporal options.denoise_bilateral eevee.fast_gi_method eevee.fast_gi_resolution eevee.fast_gi_ray_count eevee.fast_gi_step_count eevee.fast_gi_quality eevee.fast_gi_distance eevee.fast_gi_thickness_near eevee.fast_gi_bias" },
    Preset { dir:"gpencil_brush", defines:&["brush = bpy.context.tool_settings.gpencil_paint.brush", "settings = brush.gpencil_settings"], paths:"settings.input_samples settings.active_smooth_factor settings.angle settings.angle_factor settings.use_settings_stabilizer brush.smooth_stroke_radius brush.smooth_stroke_factor settings.pen_smooth_factor settings.pen_smooth_steps settings.pen_subdivision_steps settings.use_settings_random settings.random_pressure settings.random_strength settings.uv_random settings.pen_jitter settings.use_jitter_pressure settings.use_trim" },
    Preset { dir:"gpencil_material", defines:&["material = bpy.context.object.active_material", "gpcolor = material.grease_pencil"], paths:"gpcolor.mode gpcolor.stroke_style gpcolor.color gpcolor.stroke_image gpcolor.pixel_size gpcolor.mix_stroke_factor gpcolor.alignment_mode gpcolor.alignment_rotation gpcolor.fill_style gpcolor.fill_color gpcolor.fill_image gpcolor.gradient_type gpcolor.mix_color gpcolor.mix_factor gpcolor.flip gpcolor.texture_offset gpcolor.texture_scale gpcolor.texture_angle gpcolor.texture_clamp gpcolor.mix_factor gpcolor.show_stroke gpcolor.show_fill" },
    Preset { dir:"sequencer/text_style", defines:&["strip = bpy.context.active_strip"], paths:"strip.wrap_width strip.use_bold strip.use_italic strip.font_size strip.color strip.use_outline strip.outline_color strip.outline_width strip.use_shadow strip.shadow_color strip.shadow_angle strip.shadow_offset strip.shadow_blur strip.use_box strip.box_color strip.box_margin strip.box_roundness strip.alignment_x strip.anchor_x strip.anchor_y strip.location" },
];

/// The record `bpy.context.<head>` names, `head` being a preset's data path up to its
/// property.
pub(super) fn context(e: &NativeEngine, t: &Targets, head: &str) -> Rna<Handle> {
    let missing = || ShimError::missing(format!("context.{head}"));
    let obj = || t.active(e).ok_or_else(|| ShimError::missing("active object"));
    let modifier = |ty: &str| obj().ok().and_then(|o| {
        e.collection_items(o,"modifiers").ok()?.into_iter().find(|m| e.value(*m).is_ok_and(|v| v.ty()==ty))
    });
    let clip = || t.member("edit_movieclip").or_else(|| t.member("movieclip"))
        .or_else(|| t.area_space(e).and_then(|(_,s)| e.ptr(s,"clip").ok().flatten()))
        .ok_or_else(|| ShimError::missing("context.edit_movieclip"));
    let material = || t.material.flatten().or_else(|| {
        let object=obj().ok()?;
        let index=usize::try_from(e.value(object).ok()?.int("actcol")-1).ok()?;
        e.material_slots(object).ok()?.get(index).copied().flatten()
    }).ok_or_else(||ShimError::missing("context.object.active_material"));
    Ok(match head {
        "scene" => t.scene(e)?,
        "object" => obj()?,
        "camera" => t.member("camera")
            .or_else(|| obj().ok().and_then(|o| e.ptr(o,"data").ok().flatten()).filter(|d| e.value(*d).is_ok_and(|v| v.ty() == "Camera")))
            .ok_or_else(missing)?,
        "cloth" => t.member("cloth").or_else(|| modifier("ClothModifierData")).ok_or_else(missing)?,
        "fluid" => t.member("fluid").or_else(|| modifier("FluidModifierData")).ok_or_else(missing)?,
        "particle_system" => super::super::particles::context_system(e,t)?.ok_or_else(missing)?,
        "active_node" => t.active_node.or_else(|| t.member("node")).ok_or_else(missing)?,
        "edit_movieclip" => clip()?,
        "edit_movieclip.tracking.tracks.active" => {
            let clip=clip()?;
            t.member("active_track").or_else(||e.tracking_active(clip).ok().flatten().and_then(|obj|e.ptr(obj,"active_track").ok().flatten()))
                .ok_or_else(||ShimError::missing("active tracking track"))?
        }
        "object.active_material" => material()?,
        "object.active_material.grease_pencil" => e.ptr(material()?,"gp_style")?
            .ok_or_else(||ShimError::missing("Grease Pencil material settings"))?,
        "tool_settings.gpencil_paint.brush" => match t.member("brush") {
            Some(brush) => brush,
            None => e.ptr(t.scene(e)?,"toolsettings")?.and_then(|t|e.ptr(t,"gp_paint").ok().flatten())
                .and_then(|p|e.ptr(p,"paint.brush").ok().flatten()).ok_or_else(||ShimError::missing("active Grease Pencil brush"))?,
        },
        "active_strip" => t.member("active_strip").or_else(||t.member("strip")).or_else(||t.member("active_sequence_strip"))
            .or_else(||e.ptr(t.sequencer_scene.or(t.scene).or_else(||t.scene(e).ok())?,"ed").ok().flatten()
                .and_then(|ed|e.ptr(ed,"act_strip").ok().flatten())).ok_or_else(missing)?,
        _ => return Err(missing()),
    })
}

/// The record a preset's alias stands for, with the path below it.
fn binding(e: &NativeEngine, t: &Targets, n: usize, alias: &str) -> Rna<(Handle,&'static str)> {
    let of = |head| context(e,t,head);
    Ok(match n {
        0 => (of("camera")?,""),
        1 => (of("scene")?,"safe_areas."),
        2 => (of("edit_movieclip")?,"tracking.camera."),
        3 => (of("edit_movieclip.tracking.tracks.active")?,""),
        4 => (of("edit_movieclip")?,"tracking.settings."),
        5 => (of("cloth")?,""),
        6 => (of("active_node")?,""),
        7 => (of("particle_system")?, if alias == "psys" { "" } else { "cloth.settings." }),
        8 => (of("scene")?,"view_settings."),
        9..=12 => (of("scene")?,if alias == "render" { "render." } else { "cycles." }),
        13 => (of("scene")?,if alias == "eevee" { "eevee." } else { "eevee.ray_tracing_options." }),
        14 => {
            let brush=of("tool_settings.gpencil_paint.brush")?;
            if alias=="brush" { (brush,"") }
            else { (e.ptr(brush,"gpencil_settings")?.ok_or_else(||ShimError::missing("Grease Pencil brush settings"))?,"") }
        }
        15 => (of("object.active_material.grease_pencil")?,""),
        _ => (of("active_strip")?,""),
    })
}

pub(super) fn filename(name: &str) -> String {
    let name: String = name.trim().to_lowercase().chars().map(|c| {
        if " !@#$%^&*(){}:\";'[]<>,.\\/?".contains(c) { '_' } else { c }
    }).collect();
    name.trim_matches('_').to_owned()
}

pub(super) fn literal(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("None"),
        Value::Bool(v) => out.push_str(if *v { "True" } else { "False" }),
        Value::Number(n) => write!(out,"{n}").unwrap(),
        Value::String(text) => {
            out.push('\'');
            for c in text.chars() {
                match c {
                    '\'' => out.push_str("\\'"), '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"), '\r' => out.push_str("\\r"), '\t' => out.push_str("\\t"),
                    c if c.is_control() => write!(out,"\\u{:04x}",u32::from(c)).unwrap(),
                    c => out.push(c),
                }
            }
            out.push('\'');
        }
        Value::Array(list) => {
            out.push('[');
            for (i,item) in list.iter().enumerate() { if i != 0 { out.push_str(", "); } literal(item,out); }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i,(k,v)) in map.iter().enumerate() {
                if i != 0 { out.push_str(", "); }
                literal(&Value::String(k.clone()),out); out.push_str(": "); literal(v,out);
            }
            out.push('}');
        }
    }
}

/// The `presets/<dir>` folders of the user's and the system scripts that exist, each with its
/// file names, as `bpy.utils.preset_paths` and a preset menu's scan see them.
pub(in crate::native_script_ops) fn preset_folders(engine: &NativeEngine, dir: &str) -> Rna<Vec<(PathBuf, Vec<String>)>> {
    let mut folders = Vec::new();
    for root in preset_roots(engine)? {
        let folder = root.join("presets").join(dir);
        let Ok(entries) = fs::read_dir(&folder) else { continue };
        let mut names = entries
            .filter_map(|entry| {
                let entry = entry.ok()?;
                entry.file_type().ok()?.is_file().then(|| entry.file_name().into_string().ok()).flatten()
            })
            .collect::<Vec<_>>();
        names.sort_unstable();
        folders.push((folder, names));
    }
    // `BLENDER_SYSTEM_RESOURCES` replaces the bundled files.
    if session::env_path("BLENDER_SYSTEM_RESOURCES").is_none() && let Some(bundled) = super::builtin::folder(dir) {
        folders.push(bundled);
    }
    Ok(folders)
}

fn preset_roots(engine: &NativeEngine) -> Rna<Vec<PathBuf>> {
    let user=session::scripts()?;
    let builtins=session::env_path("BLENDER_SYSTEM_SCRIPTS")
        .or_else(||session::env_path("BLENDER_SYSTEM_RESOURCES").map(|r|r.join("scripts")));
    let mut roots=vec![user.clone(),user.join("addons"),user.join("addons_core")];
    if let Some(path)=builtins {
        roots.push(path.join("addons"));
        roots.push(path.join("addons_core"));
        roots.push(path);
    }
    roots.extend(engine.with_user_preferences(|u| Ok(u.list(u.root(),"extension_repos").filter_map(|id|{
        u.text(id,"custom_dirpath").filter(|p|!p.is_empty()).map(PathBuf::from)
    }).collect::<Vec<_>>()))?);
    Ok(roots)
}

pub(super) fn search_preset(engine: &NativeEngine, dir: &str, leaf: &str) -> Rna<Option<PathBuf>> {
    let candidate=|root:&Path| root.join("presets").join(dir).join(leaf);
    for root in preset_roots(engine)? {
        let path=candidate(&root);
        if path.is_file() {return Ok(Some(path));}
        if let Ok(entries)=fs::read_dir(root) {
            for entry in entries.flatten().filter(|e|e.file_type().is_ok_and(|m|m.is_dir())) {
                let path=candidate(&entry.path());
                if path.is_file() {return Ok(Some(path));}
            }
        }
    }
    Ok(super::builtin::find(dir,leaf))
}

pub(super) fn save(run: &mut Run<'_>, dir: &str, name: &str, body: &str) -> Rna<&'static str> {
    let base = session::scripts()?.join("presets").join(dir);
    let leaf=format!("{}.py",child(name)?);
    if search_preset(run.engine,dir,&leaf)?.is_some() {return Ok(CANCELLED);}
    let path = base.join(leaf);
    let status = create_user(&path,body.as_bytes())?;
    if status {
        run.engine.set_active_preset(dir,Some(name.into()));
        run.files.push(path.to_string_lossy().into_owned());
    }
    Ok(if status { FINISHED } else { CANCELLED })
}

pub(super) fn remove(run: &mut Run<'_>, dir: &str, name: &str, active: bool) -> Rna<&'static str> {
    let name = if active { run.engine.active_preset(dir).unwrap_or("").to_owned() } else { filename(name) };
    remove_exact(run,dir,&name)
}

pub(super) fn remove_exact(run: &mut Run<'_>, dir: &str, name: &str) -> Rna<&'static str> {
    if name.is_empty() { return Ok(CANCELLED); }
    let base = session::scripts()?.join("presets").join(dir);
    let path = base.join(format!("{}.py",child(name)?));
    // The application owns this location; only its own regular preset entries are removable.
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_file() => std::fs::remove_file(&path).map_err(io)?,
        Ok(_) => return Ok(CANCELLED),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(CANCELLED),
        Err(e) => return Err(io(e)),
    }
    if run.engine.active_preset(dir) == Some(name) { run.engine.set_active_preset(dir,None); }
    Ok(FINISHED)
}

pub(super) fn add<const N: usize>(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let preset = &PRESETS[N];
    let active = flag(k,"remove_active",false)?;
    let name = string(k,"name","")?;
    if active || flag(k,"remove_name",false)? { return remove(run,preset.dir,name,active); }
    if t.invoked() && name.is_empty() { return Ok(INTERFACE); }
    if name.trim().is_empty() { return Ok(FINISHED); }
    let name = filename(name);
    if name.is_empty() { return Ok(CANCELLED); }
    let extras = if N == 0 && flag(k,"use_focal_length",false)? { "cam.lens cam.lens_unit" }
        else if N == 2 && flag(k,"use_focal_length",true)? { "camera.units camera.focal_length" }
        else { "" };
    let mut body = String::from("import bpy\n");
    for define in preset.defines { writeln!(body,"{define}").unwrap(); }
    body.push('\n');
    for field in preset.paths.split_ascii_whitespace().chain(extras.split_ascii_whitespace()) {
        let (alias,key) = field.split_once('.').unwrap();
        let (id, prefix) = binding(run.engine,t,N,alias)?;
        let full = format!("{prefix}{key}");
        write!(body,"{field} = ").unwrap();
        if N == 15 && matches!(key,"stroke_image"|"fill_image") {
            // Unlike a Python object repr, a datablock lookup is valid source in Blender.
            let img=run.engine.ptr(id,if key=="stroke_image" {"sima"} else {"ima"})?;
            if let Some(image) = img {
                body.push_str("bpy.data.images.get(");
                literal(&run.engine.get_json(image,"name")?,&mut body); body.push(')');
            } else { body.push_str("None"); }
        } else {
            let value = run.engine.operator_path_get(id,&full).or_else(|_| run.engine.get_json(id,&full))?;
            literal(&value,&mut body);
        }
        body.push('\n');
    }
    if N == 16 {
        let (strip,_) = binding(run.engine,t,N,"strip")?;
        if let Ok(font) = run.engine.operator_path_get(strip,"font") && let Some(name) = font.as_str() {
            body.push_str("strip.font = bpy.data.fonts.get(");
            literal(&Value::String(name.into()),&mut body); body.push_str(")\n");
        }
    }
    save(run,preset.dir,&name,&body)
}

pub(in crate::native_script_ops) fn cleanup(run: &mut Run<'_>, k: &Kw, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if run.policy.confined() || run.policy.rollback { return Err(ShimError::read_only("preset cleanup needs a writable user session")); }
    let name = string(k,"operator","")?;
    let mut items = Vec::new();
    let defaults = ["filepath","directory","files","filename"];
    let operators = if name.is_empty() {
        items.extend(defaults);
        vec!["wm.alembic_export","wm.alembic_import","wm.obj_export","wm.obj_import","wm.ply_export","wm.ply_import",
            "wm.stl_export","wm.stl_import","wm.usd_export","wm.usd_import","export_scene.fbx","import_scene.fbx"]
    } else {
        let id = canonical_operator(name);
        let id = id.as_str();
        let properties = k.get("properties").and_then(Value::as_array);
        items.extend(properties.into_iter().flatten().filter_map(|p| p.get("name").and_then(Value::as_str)));
        return cleanup_paths([id],&items);
    };
    cleanup_paths(operators,&items)
}

fn cleanup_paths<'a>(operators: impl IntoIterator<Item = &'a str>, items: &[&str]) -> Rna<&'static str> {
    if items.is_empty() { return Ok(FINISHED); }
    let base = session::scripts()?.join("presets/operator");
    let Ok(root) = base.canonicalize() else { return Ok(FINISHED); };
    for id in operators {
        let dir = base.join(child(id)?);
        if dir.canonicalize().ok().is_none_or(|p| p.parent() != Some(root.as_path())) { continue; }
        for entry in fs::read_dir(dir).map_err(io)? {
            let entry = entry.map_err(io)?;
            if !entry.file_type().map_err(io)?.is_file() { continue; }
            let path = entry.path();
            if !path.extension().and_then(|p| p.to_str()).is_some_and(|p| p.eq_ignore_ascii_case("py")) { continue; }
            let old = read_optional(&path)?;
            let mut body = String::with_capacity(old.len());
            let mut collection = false;
            for line in old.split_inclusive('\n') {
                if let Some(op) = line.strip_prefix("op.") {
                    collection = false;
                    if let Some(tail) = items.iter().find_map(|key| op.strip_prefix(*key)
                        .filter(|s| !s.as_bytes().first().is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')))
                    {
                        collection = tail.starts_with(".clear()");
                        continue;
                    }
                }
                if !collection { body.push_str(line); }
            }
            if old != body { write_user(&path, body.as_bytes())?; }
        }
    }
    Ok(FINISHED)
}

pub(super) fn operator(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let operator = string(k,"operator","")?;
    let Some((ns,op)) = operator.split_once("_OT_") else { return Ok(CANCELLED); };
    let dir = format!("operator/{}.{}",child(ns)?.to_ascii_lowercase(),child(op)?);
    let name = string(k,"name","")?;
    let active = flag(k,"remove_active",false)?;
    if active || flag(k,"remove_name",false)? { return remove(run,&dir,name,active); }
    if t.invoked() && name.is_empty() { return Ok(INTERFACE); }
    if name.trim().is_empty() { return Ok(FINISHED); }
    let id = canonical_operator(operator);
    let report_args;
    let values = if let Some(values) = t.member_value("active_operator").and_then(|v| v.get("properties")).and_then(Value::as_object) {
        values
    } else if let Some(last) = run.redo_operator.as_ref().filter(|last| last.id == id && last.current(run.engine)) {
        &last.arguments
    } else {
        report_args = run.engine.info_reports().reports.iter().rev().find_map(|report| {
            report.operator.as_ref().filter(|(name, _)| name == &id).map(|(_, args)| args.clone())
        }).ok_or_else(|| ShimError::missing("active operator properties"))?;
        &report_args
    };
    let mut body = String::from("import bpy\nop = bpy.context.active_operator\n\n");
    for (name,value) in values {
        if !name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            || matches!(name.as_str(),"rna_type"|"filepath"|"directory"|"filename"|"files") { continue; }
        write!(body,"op.{name} = ").unwrap(); literal(value,&mut body); body.push('\n');
    }
    save(run,&dir,&filename(name),&body)
}

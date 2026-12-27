//! Render passes, view layers and compositor nodes.

use super::{Field, Handle, Key, NativeEngine, Record, Result, ShimError, Value, json};
use crate::dom::shader_nodes::{add_linear_curve_mapping, duplicate_curve_mapping, remove_curve_mapping};

pub(super) mod compositor;

pub(in crate::dom) fn image_format_enum(
    name: &str,
) -> Option<(&'static str, &'static [(&'static str, i64)])> {
    Some(match name {
        "media_type" => (
            "r.im_format.media_type",
            &[("IMAGE", 0), ("MULTI_LAYER_IMAGE", 1), ("VIDEO", 2)],
        ),
        "file_format" => (
            "r.im_format.imtype",
            &[
                ("TARGA", 0),
                ("IRIS", 1),
                ("JPEG", 4),
                ("TARGA_RAW", 14),
                ("PNG", 17),
                ("BMP", 20),
                ("HDR", 21),
                ("TIFF", 22),
                ("OPEN_EXR", 23),
                ("FFMPEG", 24),
                ("CINEON", 26),
                ("DPX", 27),
                ("OPEN_EXR_MULTILAYER", 28),
                ("JPEG2000", 30),
                ("WEBP", 35),
                ("AVIF", 37),
            ],
        ),
        "views_format" => (
            "r.im_format.views_format",
            &[("INDIVIDUAL", 0), ("STEREO_3D", 1), ("MULTIVIEW", 2)],
        ),
        "color_mode" => (
            "r.im_format.planes",
            &[("BW", 8), ("RGB", 24), ("RGBA", 32)],
        ),
        "color_depth" => (
            "r.im_format.depth",
            &[("8", 2), ("10", 4), ("12", 8), ("16", 16), ("32", 64)],
        ),
        "stereo_3d_format.display_mode" => (
            "r.im_format.stereo3d_format.display_mode",
            &[("ANAGLYPH",0),("INTERLACE",1),("TIMESEQUENTIAL",2),("SIDEBYSIDE",3),("TOPBOTTOM",4)],
        ),
        "stereo_3d_format.anaglyph_type" => (
            "r.im_format.stereo3d_format.anaglyph_type",
            &[("RED_CYAN",0),("GREEN_MAGENTA",1),("YELLOW_BLUE",2)],
        ),
        "stereo_3d_format.interlace_type" => (
            "r.im_format.stereo3d_format.interlace_type",
            &[("ROW_INTERLEAVED",0),("COLUMN_INTERLEAVED",1),("CHECKERBOARD_INTERLEAVED",2)],
        ),
        "exr_codec" => (
            "r.im_format.exr_codec",
            &[
                ("NONE", 0),
                ("PXR24", 1),
                ("ZIP", 2),
                ("PIZ", 3),
                ("RLE", 4),
                ("ZIPS", 5),
                ("B44", 6),
                ("B44A", 7),
                ("DWAA", 8),
                ("DWAB", 9),
                ("HTJ2K", 10),
            ],
        ),
        _ => return None,
    })
}

pub(super) fn mapping(record: Record<'_>, name: &str) -> Option<Field> {
    use Field::*;
    const MAX: f64 = f32::MAX as f64;
    if record.ty() == "ViewLayer"
        && let Some(pass) = crate::dom::render::LAYER_PASSES
            .iter()
            .find(|pass| pass.property == name)
    {
        return Some(Bit("passflag", pass.flag));
    }
    Some(match (record.ty(), name) {
        ("ViewLayer", "name") => Text("name"),
        ("ViewLayer", "use") => Bit("flag", 1),
        ("ViewLayer", "pass_alpha_threshold") => Number("pass_alpha_threshold", 0.0, 1.0),
        ("ViewLayer", "use_pass_cryptomatte_object") => Bit("cryptomatte_flag", 1),
        ("ViewLayer", "use_pass_cryptomatte_material") => Bit("cryptomatte_flag", 2),
        ("ViewLayer", "use_pass_cryptomatte_asset") => Bit("cryptomatte_flag", 4),
        ("ViewLayer", "pass_cryptomatte_depth") => Int("cryptomatte_levels", 2, 16),
        ("LayerCollection", "exclude") => Bit("flag", 1 << 4),
        ("LayerCollection", "holdout") => Bit("flag", 1 << 5),
        ("LayerCollection", "indirect_only") => Bit("flag", 1 << 6),
        ("LayerCollection", "hide_viewport") => Bit("flag", 1 << 7),
        ("ViewLayerAOV" | "ViewLayerLightgroup", "name") => Text("name"),
        ("ViewLayerAOV", "type") => Enum("type", &[("VALUE", 0), ("COLOR", 1)]),
        ("Scene", "render.resolution_x") => Int("r.xsch", 4, 65536),
        ("Scene", "render.resolution_y") => Int("r.ysch", 4, 65536),
        ("Scene", "render.resolution_percentage") => Int("r.size", 1, 32767),
        ("Scene", "render.fps") => Int("r.frs_sec", 1, 32767),
        ("Scene", "render.fps_base") => Number("r.frs_sec_base", 1e-5, 1e6),
        ("Scene", "render.pixel_aspect_x") => Number("r.xasp", 1., 200.),
        ("Scene", "render.pixel_aspect_y") => Number("r.yasp", 1., 200.),
        ("Scene", "render.engine") => Text("r.engine"),
        ("Scene", "render.filepath") => Text("r.pic"),
        ("Scene", "render.film_transparent") => Bit("r.alphamode", 1),
        ("Scene", "render.use_border") => Bit("r.mode", 1 << 9),
        ("Scene", "render.use_crop_to_border") => Bit("r.mode", 1 << 11),
        ("Scene", "render.use_motion_blur") => Bit("r.mode", 1 << 14),
        ("Scene", "render.motion_blur_shutter") => {
            let field = if record.field("r.motion_blur_shutter").is_some() { "r.motion_blur_shutter" } else { "r.blurfac" };
            Number(field, 0.0, MAX)
        }
        ("Scene", "render.motion_blur_position") => Enum(
            "r.motion_blur_position",
            &[("CENTER", 0), ("START", 1), ("END", 2)],
        ),
        ("Scene", "render.use_simplify") => Bit("r.mode", 1 << 24),
        ("Scene", "render.simplify_subdivision") => Int("r.simplify_subsurf", 0, 32767),
        ("Scene", "render.simplify_subdivision_render") => {
            Int("r.simplify_subsurf_render", 0, 32767)
        }
        ("Scene", "render.use_persistent_data") => Bit("r.mode", 1 << 26),
        ("Scene", "render.use_sequencer") => Bit("r.scemode", 1 << 0),
        ("Scene", "render.use_file_extension") => Bit("r.scemode", 1 << 4),
        ("Scene", "render.use_compositing") => Bit("r.scemode", 1 << 6),
        ("Scene", "render.use_multiview") => Bit("r.scemode", 1 << 21),
        ("Scene", "render.use_stamp") => Bit("r.stamp", 1 << 6),
        ("Scene", "render.border_min_x") => Number("r.border.xmin", 0.0, 1.0),
        ("Scene", "render.border_max_x") => Number("r.border.xmax", 0.0, 1.0),
        ("Scene", "render.border_min_y") => Number("r.border.ymin", 0.0, 1.0),
        ("Scene", "render.border_max_y") => Number("r.border.ymax", 0.0, 1.0),
        ("Scene", "render.frame_map_old") => Int("r.framapto", 1, 900),
        ("Scene", "render.frame_map_new") => Int("r.images", 1, 900),
        ("Scene", "render.image_settings.quality") => Int("r.im_format.quality", 0, 100),
        ("Scene", "render.image_settings.compression") => Int("r.im_format.compress", 0, 100),
        ("Scene", "render.image_settings.color_management") => Enum(
            "r.im_format.color_management", &[("FOLLOW_SCENE", 0), ("OVERRIDE", 1)],
        ),
        ("Scene", "render.image_settings.stereo_3d_format.use_interlace_swap") =>
            Bit("r.im_format.stereo3d_format.flag", 1),
        ("Scene", "render.image_settings.stereo_3d_format.use_sidebyside_crosseyed") =>
            Bit("r.im_format.stereo3d_format.flag", 2),
        ("Scene", "render.image_settings.stereo_3d_format.use_squeezed_frame") =>
            Bit("r.im_format.stereo3d_format.flag", 4),
        ("Scene", "render.image_settings.exr_codec") =>
            MaskedEnum("r.im_format.exr_codec", 0x0f, image_format_enum("exr_codec")?.1),
        ("Scene", name) if name.starts_with("render.image_settings.") => {
            let (field, values) = image_format_enum(name.strip_prefix("render.image_settings.")?)?;
            if field == "r.im_format.media_type" && record.field(field).is_none() {
                return None;
            }
            Enum(field, values)
        }
        ("Scene", "render.bake.margin") => Int("r.bake.margin", 0, 32767),
        ("Scene", "render.bake.margin_type") => Enum(
            "r.bake.margin_type",
            &[("ADJACENT_FACES", 0), ("EXTEND", 1)],
        ),
        ("Scene", "render.bake.width") => Int("r.bake.width", 4, 10000),
        ("Scene", "render.bake.height") => Int("r.bake.height", 4, 10000),
        ("Scene", "render.bake.filepath") => Text("r.bake.filepath"),
        ("Scene", "render.bake.type") => Enum(
            "r.bake.type",
            &[
                ("NORMALS", 0),
                ("DISPLACEMENT", 1),
                ("VECTOR_DISPLACEMENT", 3),
            ],
        ),
        ("Scene", "render.bake.target") => Enum(
            "r.bake.target",
            &[("IMAGE_TEXTURES", 0), ("VERTEX_COLORS", 1)],
        ),
        ("Scene", "render.bake.save_mode") => {
            Enum("r.bake.save_mode", &[("INTERNAL", 0), ("EXTERNAL", 1)])
        }
        ("Scene", "render.bake.view_from") => Enum(
            "r.bake.view_from",
            &[("ABOVE_SURFACE", 0), ("ACTIVE_CAMERA", 1)],
        ),
        ("Scene", "render.bake.normal_space") => {
            Enum("r.bake.normal_space", &[("OBJECT", 2), ("TANGENT", 3)])
        }
        ("Scene", "render.bake.displacement_space") => Enum(
            "r.bake.displacement_space",
            &[("OBJECT", 2), ("TANGENT", 3)],
        ),
        ("Scene", "render.bake.cage_extrusion") => Number("r.bake.cage_extrusion", 0.0, MAX),
        ("Scene", "render.bake.max_ray_distance") => Number("r.bake.max_ray_distance", 0.0, MAX),
        ("Scene", "render.bake.use_clear") => Bit("r.bake.flag", 1 << 0),
        ("Scene", "render.bake.use_selected_to_active") => Bit("r.bake.flag", 1 << 2),
        ("Scene", "render.bake.use_multires") => Bit("r.bake.flag", 1 << 4),
        ("Scene", "render.bake.use_lores_mesh") => Bit("r.bake.flag", 1 << 5),
        ("Scene", "render.bake.use_cage") => Bit("r.bake.flag", 1 << 8),
        ("Scene", "render.bake.use_split_materials") => Bit("r.bake.flag", 1 << 9),
        ("Scene", "render.bake.use_automatic_name") => Bit("r.bake.flag", 1 << 10),
        ("Scene", "render.bake.use_pass_emit") => Bit("r.bake.pass_filter", 1 << 1),
        ("Scene", "render.bake.use_pass_diffuse") => Bit("r.bake.pass_filter", 1 << 2),
        ("Scene", "render.bake.use_pass_glossy") => Bit("r.bake.pass_filter", 1 << 3),
        ("Scene", "render.bake.use_pass_transmission") => Bit("r.bake.pass_filter", 1 << 4),
        ("Scene", "render.bake.use_pass_direct") => Bit("r.bake.pass_filter", 1 << 6),
        ("Scene", "render.bake.use_pass_indirect") => Bit("r.bake.pass_filter", 1 << 7),
        ("Scene", "render.bake.use_pass_color") => Bit("r.bake.pass_filter", 1 << 8),
        ("Scene", "render.bake.pass_filter") => FlagSet(
            "r.bake.pass_filter",
            &[
                ("EMIT", 1 << 1),
                ("DIFFUSE", 1 << 2),
                ("GLOSSY", 1 << 3),
                ("TRANSMISSION", 1 << 4),
                ("DIRECT", 1 << 6),
                ("INDIRECT", 1 << 7),
                ("COLOR", 1 << 8),
            ],
        ),
        ("Scene", "render.compositor_device") if record.field("r.compositor_device").is_some() => {
            Enum("r.compositor_device", &[("CPU", 0), ("GPU", 1)])
        }
        ("Scene", "render.dither_intensity") if record.field("r.dither_intensity").is_some() => {
            Number("r.dither_intensity", 0.0, f64::from(f32::MAX))
        }
        _ => return None,
    })
}

const SHADING_TYPES: &[(&str, i64)] = &[("WIREFRAME", 2), ("SOLID", 3), ("MATERIAL", 4), ("RENDERED", 6)];

fn pass_list(path: &str) -> Option<(&'static str, &'static str)> {
    match path {
        "active_aov_index" => Some(("aovs", "active_aov")),
        "active_lightgroup_index" => Some(("lightgroups", "active_lightgroup")),
        _ => None,
    }
}

pub(super) fn get(e: &NativeEngine, h: Handle, path: &str) -> Result<Option<Value>> {
    let v = e.value(h)?;
    if v.ty() == "ViewLayer" && let Some((list, active)) = pass_list(path) {
        let old = v.ptr(active);
        let index = if old == 0 { None } else { v.list(list).position(|item| item.old() == old) };
        return Ok(Some(json!(index.map_or(-1, |i| i as i64))));
    }
    if (v.ty(), path) == ("Scene", "display.shading.type") {
        let raw = v.int("display.shading.type");
        let shading = if raw == 4 && v.string("r.engine") == "BLENDER_WORKBENCH" { 3 } else { raw };
        let name = SHADING_TYPES.iter().find(|&&(_, val)| val == shading).map_or("SOLID", |&(key, _)| key);
        return Ok(Some(json!(name)));
    }
    if v.ty() == "LayerCollection" && path == "name" {
        return Ok(Some(json!(
            v.follow("collection").map_or("", |c| c.id_name())
        )));
    }
    if v.ty() == "ViewLayerAOV" && path == "is_valid" {
        return Ok(Some(json!(v.int("flag") & 1 == 0)));
    }
    if matches!(v.ty(), "Object" | "World") && path == "lightgroup" {
        return Ok(Some(json!(
            v.follow("lightgroup").map_or("", |v| v.string("name"))
        )));
    }
    if v.ty() == "ViewLayer" && path == "cycles.use_pass_shadow_catcher" {
        return Ok(Some(json!(crate::dom::render::layer_shadow_catcher(e, h))));
    }
    if matches!(v.string("idname"), "ShaderNodeOutputAOV" | "OutputAOV") && path == "aov_name" {
        return Ok(Some(json!(
            v.follow("storage").map_or("", |s| s.string("name"))
        )));
    }
    if v.ty() == "Scene" && path == "render.image_settings.has_linear_colorspace" {
        return Ok(Some(json!(matches!(v.int("r.im_format.imtype"), 21 | 23 | 26 | 27 | 28))));
    }
    if v.ty() == "Scene" && path == "use_nodes" {
        return Ok(Some(json!(true)));
    }
    compositor::get(e, v, path)
}

pub(super) fn set(e: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    let v = e.value(h)?;
    if v.ty() == "ViewLayer" && let Some((list, active)) = pass_list(path) {
        let index = value.as_i64().ok_or_else(|| ShimError::value("expected an index"))?;
        let count = v.list(list).count();
        let target = v.list(list).nth(index.clamp(0, count.saturating_sub(1) as i64) as usize).map_or(0, |item| item.old());
        e.edit(|edit| edit.ptr(h.key, active, target))?;
        return Ok(true);
    }
    if (v.ty(), path) == ("Scene", "display.shading.type") {
        let name = value.as_str().ok_or_else(|| ShimError::rna_type("expected a shading mode"))?;
        let mode = SHADING_TYPES.iter().find(|&&(key, _)| key == name).map(|&(_, val)| val)
            .ok_or_else(|| ShimError::rna_type("unknown shading mode"))?;
        let old = v.int("display.shading.type");
        e.edit(|edit| {
            if mode == 6 && old != mode {
                edit.int(h.key, "display.shading.prev_type", old)?;
            }
            edit.int(h.key, "display.shading.type", mode)
        })?;
        return Ok(true);
    }
    if v.ty() == "LayerCollection" && path == "name" {
        return Err(ShimError::read_only("LayerCollection.name"));
    }
    if matches!(v.ty(), "Object" | "World") && path == "lightgroup" {
        let name = value
            .as_str()
            .filter(|s| !s.contains('\0') && s.len() <= 63)
            .ok_or_else(|| ShimError::value("expected a light group name of at most 63 bytes"))?;
        let old = v.ptr("lightgroup");
        e.edit(|edit| {
            if name.is_empty() {
                if old != 0 {
                    edit.ptr(h.key, "lightgroup", 0)?;
                    edit.delete(Key::data(h.owner(), old))?;
                }
                return Ok(());
            }
            let group = if old == 0 {
                let key = edit.add(h.owner(), "LightgroupMembership", 1)?;
                edit.ptr(h.key, "lightgroup", key.old())?;
                key
            } else {
                Key::data(h.owner(), old)
            };
            edit.string(group, "name", name)
        })?;
        return Ok(true);
    }
    if v.ty() == "Scene" {
        let curve = match path {
            "view_settings.use_curve_mapping" =>
                Some(("view_settings.flag", "view_settings.curve_mapping")),
            "render.image_settings.view_settings.use_curve_mapping" =>
                Some(("r.im_format.view_settings.flag", "r.im_format.view_settings.curve_mapping")),
            _ => None,
        };
        if let Some((flag_field, mapping_field)) = curve {
            let enable = value.as_bool().ok_or_else(|| ShimError::value("expected a boolean"))?;
            let flag = (v.int(flag_field) & !1) | i64::from(enable);
            let allocate = enable && v.ptr(mapping_field) == 0;
            e.edit(|edit| {
                if allocate {
                    let mapping = add_linear_curve_mapping(edit, h.owner(), 4, 0.0, 1.0)?;
                    edit.ptr(h.key, mapping_field, mapping.old())?;
                }
                edit.int(h.key, flag_field, flag)
            })?;
            return Ok(true);
        }
        if path == "render.image_settings.color_management" {
            let field = "r.im_format.color_management";
            let mode = match value.as_str() {
                Some("FOLLOW_SCENE") => 0,
                Some("OVERRIDE") => 1,
                _ => return Err(ShimError::rna_type("expected FOLLOW_SCENE or OVERRIDE")),
            };
            if mode == v.int(field) {
                return Ok(true);
            }
            let colorspace = (mode == 1).then(|| super::colorspace::scene_linear(e));
            e.edit(|edit| {
                edit.int(h.key, field, mode)?;
                if let Some((name, interop_id)) = colorspace {
                    let scene = edit.value(h.key)?;
                    for (src, dst) in [
                        ("display_settings", "r.im_format.display_settings"),
                        ("view_settings", "r.im_format.view_settings"),
                    ] {
                        let data = scene.field(src).ok_or_else(|| ShimError::missing(src))?;
                        edit.field(h.key, dst)?.copy_from_slice(data.bytes());
                    }
                    let field = "r.im_format.view_settings.curve_mapping";
                    let source = scene.follow("view_settings.curve_mapping");
                    let old = scene.ptr(field);
                    let copy = source
                        .map(|m| duplicate_curve_mapping(edit, h.owner(), m))
                        .transpose()?;
                    edit.ptr(h.key, field, copy.map_or(0, Key::old))?;
                    if old != 0 && source.is_none_or(|m| m.old() != old) {
                        remove_curve_mapping(edit, Key::data(h.owner(), old))?;
                    }
                    edit.string(h.key, "r.im_format.linear_colorspace_settings.name", &name)?;
                    let interop = "r.im_format.linear_colorspace_settings.interop_id";
                    if scene.field(interop).is_some() {
                        edit.string(h.key, interop, &interop_id)?;
                    }
                }
                Ok(())
            })?;
            return Ok(true);
        }
    }
    if v.ty() == "Scene" && v.field("r.im_format.media_type").is_some() {
        match path {
            "render.image_settings.media_type" => {
                let (media, format) = match value.as_str() {
                    Some("IMAGE") => (0, 17),
                    Some("MULTI_LAYER_IMAGE") => (1, 28),
                    Some("VIDEO") => (2, 24),
                    _ => {
                        return Err(ShimError::value(
                            "expected IMAGE, MULTI_LAYER_IMAGE, or VIDEO",
                        ));
                    }
                };
                if v.int("r.im_format.media_type") != media {
                    e.edit(|edit| {
                        edit.int(h.key, "r.im_format.media_type", media)?;
                        edit.int(h.key, "r.im_format.imtype", format)
                    })?;
                }
                return Ok(true);
            }
            "render.image_settings.file_format" => {
                if let Some(Field::Enum(_, formats)) = mapping(v, path) {
                    let format = formats
                        .iter()
                        .find_map(|(name, code)| (value.as_str() == Some(*name)).then_some(*code))
                        .ok_or_else(|| ShimError::value("unsupported file format"))?;
                    e.edit(|edit| {
                        let media = match format {
                            28 => 1,
                            24 => 2,
                            _ => 0,
                        };
                        edit.int(h.key, "r.im_format.media_type", media)?;
                        edit.int(h.key, "r.im_format.imtype", format)
                    })?;
                    return Ok(true);
                }
            }
            _ => {}
        }
    }
    if v.ty() == "ViewLayer"
        && let Some(pass) = crate::dom::render::LAYER_PASSES
            .iter()
            .find(|pass| pass.property == path)
    {
        let enabled = value
            .as_bool()
            .ok_or_else(|| ShimError::value("expected boolean"))?;
        let old = v.int("passflag");
        let flags = if enabled {
            old | pass.flag
        } else {
            old & !pass.flag
        };
        if old != flags {
            e.edit(|edit| edit.int(h.key, "passflag", flags))?;
            e.refresh_compositor_render_layers()?;
        }
        return Ok(true);
    }
    if matches!(v.ty(), "ViewLayerAOV" | "ViewLayerLightgroup") && matches!(path, "name" | "type") {
        match (v.ty(), path) {
            (_, "name") => {
                let name = value
                    .as_str()
                    .filter(|s| !s.is_empty() && !s.contains('\0') && s.len() <= 63)
                    .ok_or_else(|| {
                        ShimError::value("expected a nonempty render pass name of at most 63 bytes")
                    })?;
                e.edit(|edit| edit.string(h.key, "name", name))?;
            }
            ("ViewLayerAOV", "type") => {
                let code = match value.as_str() {
                    Some("VALUE") => 0,
                    Some("COLOR") => 1,
                    _ => return Err(ShimError::value("expected VALUE or COLOR")),
                };
                e.edit(|edit| edit.int(h.key, "type", code))?;
            }
            _ => return Ok(false),
        }
        e.refresh_compositor_render_layers()?;
        return Ok(true);
    }
    if matches!(v.string("idname"), "ShaderNodeOutputAOV" | "OutputAOV") && path == "aov_name" {
        let name = value
            .as_str()
            .filter(|s| !s.contains('\0') && s.len() <= 63)
            .ok_or_else(|| ShimError::value("expected an AOV name of at most 63 bytes"))?;
        let old = v.ptr("storage");
        e.edit(|edit| {
            let key = if old == 0 {
                let storage = edit.add(h.owner(), "NodeShaderOutputAOV", 1)?;
                edit.ptr(h.key, "storage", storage.old())?;
                storage
            } else {
                Key::data(h.owner(), old)
            };
            edit.string(key, "name", name)
        })?;
        return Ok(true);
    }
    if v.ty() == "ViewLayer" && path == "cycles.use_pass_shadow_catcher" {
        let enabled = value
            .as_bool()
            .ok_or_else(|| ShimError::value("expected boolean"))?;
        e.set_group_value(h, "cycles", "use_pass_shadow_catcher", json!(enabled))?;
        e.refresh_compositor_render_layers()?;
        return Ok(true);
    }
    if v.ty() == "Scene" && path == "use_nodes" {
        // Deprecated in 5.x: always reads true and assignments have no effect.
        value
            .as_bool()
            .ok_or_else(|| ShimError::value("expected boolean"))?;
        return Ok(true);
    }
    compositor::set(e, h, path, value)
}

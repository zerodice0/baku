use super::reader::{at, number, token, vec3};
use crate::native_assets_ops::model::{Material, Mesh, Model, Texture, UvTransform};
use openusd::{
    ar::{ResolvedPath, Resolver},
    sdf,
    usd::{Prim, Stage, TimeCode},
};
use std::{collections::HashMap, path::Path};

use crate::native_assets_ops::scene::{floats, kind_of, socket_value, source_of, texture_of};
use ba_core::dom::{Handle, Kind, NativeEngine};
use ba_protocol::CommandError;

fn channel(output: &str) -> Option<&'static str> {
    match output {
        "outputs:r" | "Red" => Some("r"),
        "outputs:g" | "Green" => Some("g"),
        "outputs:b" | "Blue" => Some("b"),
        "outputs:a" | "Alpha" => Some("a"),
        _ => None,
    }
}

fn same_uv(material: &Material, a: &str, b: &str) -> bool {
    material.uv_names.get(a) == material.uv_names.get(b)
        && material.uv_transforms.get(a) == material.uv_transforms.get(b)
        && material.uv_wrap.get(a) == material.uv_wrap.get(b)
}

fn authored_mapping(
    engine: &NativeEngine,
    tree: Handle,
    image: Handle,
    slot: &str,
    material: &mut Material,
) -> bool {
    if let Ok(value) = engine.get_json(image, "extension")
        && let Some(wrap) = value.as_str()
    {
        material.uv_wrap.insert(slot.into(), wrap.into());
    }
    let Some((mut node, mut output)) = source_of(engine, tree, image, "Vector") else {
        return true;
    };
    if kind_of(engine, node) == "ShaderNodeMapping" {
        let value = |key, default| floats::<3>(socket_value(engine, node, key)).unwrap_or(default);
        let [x, y, _] = value("Location", [0.; 3]);
        let [sx, sy, _] = value("Scale", [1.; 3]);
        let rotation = value("Rotation", [0.; 3]);
        if rotation[0] != 0. || rotation[1] != 0. {
            return false;
        }
        material.uv_transforms.insert(
            slot.into(),
            UvTransform {
                offset: [x, y],
                rotation: rotation[2],
                scale: [sx, sy],
            },
        );
        let Some((from, socket)) = source_of(engine, tree, node, "Vector") else {
            return false;
        };
        node = from;
        output = socket;
    }
    match kind_of(engine, node).as_str() {
        "ShaderNodeUVMap" => {
            if let Some(name) = engine
                .get_json(node, "uv_map")
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .filter(|s| !s.is_empty())
            {
                material.uv_names.insert(slot.into(), name);
            }
            true
        }
        "ShaderNodeTexCoord" => output == "UV",
        _ => false,
    }
}

pub(in super::super) fn capture(
    engine: &NativeEngine,
    model: &mut Model,
    warnings: &mut Vec<String>,
) -> Result<(), CommandError> {
    let mut materials = std::mem::take(&mut model.materials);
    for material in &mut materials {
        let Ok(handle) = engine.find(Kind::Material, &material.name) else {
            continue;
        };
        material.double_sided =
            engine.get_json(handle, "use_backface_culling")?.as_bool() != Some(true);
        let Some(tree) = engine.node_tree(handle)? else {
            continue;
        };
        let Some(node) = engine
            .nodes(tree)?
            .into_iter()
            .find(|&n| kind_of(engine, n) == "ShaderNodeBsdfPrincipled")
        else {
            warnings.push(format!(
                "'{}': USD exports only Principled BSDF as Preview Surface",
                material.name
            ));
            continue;
        };
        let scalar = |name| {
            socket_value(engine, node, name)
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
        };
        material.ior = scalar("IOR");
        material.clearcoat_factor = scalar("Coat Weight");
        material.clearcoat_roughness = scalar("Coat Roughness");
        if material.normal_texture.is_some() && material.normal_scale != 1. {
            warnings.push(format!(
                "'{}': USD does not export custom normal map strength",
                material.name
            ));
        }
        if material.base_color[3] < 1. {
            material.alpha_mode = "BLEND".into();
        }
        for (input, slot_key) in [
            ("Base Color", "base_color"),
            ("Normal", "normal"),
            ("Roughness", "roughness"),
            ("Metallic", "metallic"),
            ("Emission Color", "emissive"),
            ("Alpha", "alpha"),
        ] {
            let Some((mut src, mut output)) = source_of(engine, tree, node, input) else {
                continue;
            };
            let mut mask_cutoff = None;
            match kind_of(engine, src).as_str() {
                "ShaderNodeNormalMap" => {
                    let Some((inner, id)) = source_of(engine, tree, src, "Color") else {
                        continue;
                    };
                    src = inner;
                    output = id;
                }
                "ShaderNodeMath"
                    if input == "Alpha"
                        && engine
                            .get_json(src, "operation")
                            .ok()
                            .is_some_and(|v| v.as_str() == Some("GREATER_THAN")) =>
                {
                    mask_cutoff = socket_value(engine, src, "Value_001")
                        .and_then(|v| v.as_f64())
                        .map(|v| v as f32);
                    let Some((inner, id)) = source_of(engine, tree, src, "Value") else {
                        continue;
                    };
                    src = inner;
                    output = id;
                }
                _ => {}
            }
            let component = channel(&output);
            if kind_of(engine, src) == "ShaderNodeSeparateColor" {
                let Some((inner, _)) = source_of(engine, tree, src, "Color") else {
                    continue;
                };
                src = inner;
            }
            if kind_of(engine, src) != "ShaderNodeTexImage" {
                warnings.push(format!(
                    "'{}': USD cannot export the node driving '{input}'",
                    material.name
                ));
                continue;
            }
            let Some(image) = engine.ptr(src, "image")? else {
                continue;
            };
            let texture = match slot_key {
                "base_color" => material.texture,
                "normal" => material.normal_texture,
                "emissive" => material.emissive_texture,
                "roughness" | "metallic" if material.metallic_roughness_texture.is_some() => {
                    material.metallic_roughness_texture
                }
                _ => texture_of(engine, image, model),
            };
            let Some(texture) = texture else {
                warnings.push(format!(
                    "'{}': USD could not read a supported image for '{input}'",
                    material.name
                ));
                continue;
            };
            let mut slot_key = slot_key;
            match slot_key {
                "roughness" | "metallic" if material.metallic_roughness_texture.is_some() => {
                    slot_key = "metallic_roughness"
                }
                "roughness" => material.roughness_texture = Some(texture),
                "metallic" => material.metallic_texture = Some(texture),
                "alpha" => {
                    if let Some(cutoff) = mask_cutoff {
                        material.alpha_mode = "MASK".into();
                        material.alpha_cutoff = cutoff;
                    } else {
                        material.alpha_mode = "BLEND".into();
                    }
                    material.alpha_map_texture = Some(texture);
                }
                _ => {}
            }
            if !authored_mapping(engine, tree, src, slot_key, material) {
                warnings.push(format!(
                    "'{}': USD cannot export the texture coordinates driving '{input}'",
                    material.name
                ));
            }
            if matches!(slot_key, "roughness" | "metallic" | "alpha") {
                if let Some(component) = component {
                    material.image_channels.insert(slot_key.into(), component);
                } else {
                    warnings.push(format!(
                        "'{}': USD uses the red channel for RGB-to-scalar '{input}'",
                        material.name
                    ));
                }
            }
            if slot_key == "alpha"
                && component == Some("a")
                && material.texture == Some(texture)
                && same_uv(material, "base_color", "alpha")
            {
                material.alpha_texture = true;
                material.alpha_map_texture = None;
            }
        }
        for group in engine.nodes(tree)? {
            if kind_of(engine, group) != "ShaderNodeGroup"
                || !engine.ptr(group, "node_tree")?.is_some_and(|h| {
                    engine
                        .value(h)
                        .is_ok_and(|g| g.id_name() == "glTF Settings")
                })
            {
                continue;
            }
            let Some((mut image_node, output)) = source_of(engine, tree, group, "Occlusion") else {
                continue;
            };
            if kind_of(engine, image_node) == "ShaderNodeSeparateColor" {
                let Some((node, _)) = source_of(engine, tree, image_node, "Color") else {
                    continue;
                };
                image_node = node;
            }
            if kind_of(engine, image_node) != "ShaderNodeTexImage" {
                warnings.push(format!(
                    "'{}': USD cannot export the node driving 'Occlusion'",
                    material.name
                ));
                continue;
            }
            if let Some(image) = engine.ptr(image_node, "image")? {
                material.occlusion_texture = texture_of(engine, image, model);
                if let Some(component) = channel(&output) {
                    material
                        .image_channels
                        .insert("occlusion".into(), component);
                }
                if !authored_mapping(engine, tree, image_node, "occlusion", material) {
                    warnings.push(format!(
                        "'{}': USD cannot export the texture coordinates driving 'Occlusion'",
                        material.name
                    ));
                }
            }
            break;
        }
    }
    model.materials = materials;
    Ok(())
}

pub(super) fn uv_name(name: &str) -> &str {
    if name == "st" { "UVMap" } else { name }
}

pub(super) struct Materials<'a> {
    pub stage: &'a Stage,
    pub registry: &'a sdf::LayerRegistry,
    pub paths: HashMap<(sdf::Path, bool), usize>,
    pub images: HashMap<String, usize>,
}

fn source(prim: &Prim, name: &str) -> Result<Option<(Prim, String)>, String> {
    let mut current = prim.attribute(name);
    for _ in 0..32 {
        let paths = current
            .connections()
            .map_err(|e| format!("{}: {e}", current.path()))?;
        let Some(path) = paths.first() else {
            return Ok(None);
        };
        let target = prim
            .stage()
            .attribute(path.clone())
            .map_err(|e| e.to_string())?;
        let owner = target.prim();
        if owner
            .type_name()
            .map_err(|e| e.to_string())?
            .is_some_and(|ty| ty.as_str() == "Shader")
        {
            return Ok(Some((owner, target.name().to_owned())));
        }
        current = target;
    }
    Err(format!(
        "{}.{}: cyclic or too deeply nested shader connections",
        prim.path(),
        name
    ))
}

impl Materials<'_> {
    fn image(&mut self, shader: &Prim, time: TimeCode, model: &mut Model) -> Result<usize, String> {
        let attr = shader.attribute("inputs:file");
        let file = attr
            .get_at::<sdf::AssetPath>(time)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("{}: UsdUVTexture has no input file", shader.path()))?;
        let name = file.resolved_path().ok_or_else(|| {
            format!(
                "{}: cannot resolve confined texture '{}'",
                shader.path(),
                file.asset_path()
            )
        })?;
        if let Some(&index) = self.images.get(name) {
            return Ok(index);
        }
        let image = self
            .registry
            .open_asset(&ResolvedPath::new(name))
            .and_then(|asset| asset.into_buffer())
            .map_err(|e| format!("{}: texture '{}': {e}", shader.path(), file.asset_path()))?;
        let bytes = match image {
            openusd::ar::AssetBuffer::Owned(v) => v,
            view => view.to_vec(),
        };
        let label = Path::new(file.asset_path())
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Texture");
        let index = model.textures.len();
        model.textures.push(Texture {
            name: label.to_owned(),
            bytes,
        });
        self.images.insert(name.to_owned(), index);
        Ok(index)
    }

    fn index(
        &mut self,
        path: sdf::Path,
        double_sided: bool,
        time: TimeCode,
        model: &mut Model,
    ) -> Result<usize, String> {
        let key = (path.clone(), double_sided);
        if let Some(&index) = self.paths.get(&key) {
            return Ok(index);
        }
        let prim = self.stage.prim(path.clone()).map_err(|e| e.to_string())?;
        let mut material = Material::named(path.name().unwrap_or("Material"));
        material.double_sided = double_sided;
        material.base_color = [0.18, 0.18, 0.18, 1.];
        let surface =
            source(&prim, "outputs:surface")?.or(source(&prim, "outputs:preview:surface")?);
        if let Some((shader, _)) = surface {
            if token(&shader, "info:id", time)?.as_deref() == Some("UsdPreviewSurface") {
                let rgb = |input| -> Result<Option<[f32; 3]>, String> {
                    Ok(at(&shader, input, time)?
                        .and_then(vec3)
                        .map(|v| v.map(|v| v as f32)))
                };
                if let Some(rgb) = rgb("inputs:diffuseColor")? {
                    material.base_color[..3].copy_from_slice(&rgb);
                }
                if let Some(rgb) = rgb("inputs:emissiveColor")? {
                    material.emissive = rgb;
                }
                let numeric = |key| -> Result<Option<f32>, String> {
                    Ok(number(&shader, key, time)?.map(|v| v as f32))
                };
                material.metallic = numeric("inputs:metallic")?.unwrap_or(0.);
                material.roughness = numeric("inputs:roughness")?.unwrap_or(0.5);
                material.base_color[3] = numeric("inputs:opacity")?.unwrap_or(1.);
                material.ior = numeric("inputs:ior")?;
                material.clearcoat_factor = numeric("inputs:clearcoat")?;
                material.clearcoat_roughness = numeric("inputs:clearcoatRoughness")?;
                if let Some(factor) = numeric("inputs:useSpecularWorkflow")?
                    && factor != 0.
                {
                    model.warnings.push(format!(
                        "{path}: Preview Surface specular workflow is approximated"
                    ));
                    material.specular_color = rgb("inputs:specularColor")?;
                }
                if let Some(cutoff) = numeric("inputs:opacityThreshold")?
                    && cutoff > 0.
                {
                    material.alpha_mode = "MASK".into();
                    material.alpha_cutoff = cutoff;
                } else if material.base_color[3] < 1. {
                    material.alpha_mode = "BLEND".into();
                }
                let mut roughness = None;
                let mut metallic = None;
                for (key, slot) in [
                    ("diffuseColor", "base_color"),
                    ("emissiveColor", "emissive"),
                    ("normal", "normal"),
                    ("roughness", "roughness"),
                    ("metallic", "metallic"),
                    ("opacity", "alpha"),
                    ("occlusion", "occlusion"),
                ] {
                    let Some((image_shader, output)) = source(&shader, &format!("inputs:{key}"))?
                    else {
                        continue;
                    };
                    if token(&image_shader, "info:id", time)?.as_deref() != Some("UsdUVTexture") {
                        model
                            .warnings
                            .push(format!("{path}: unsupported shader driving '{key}'"));
                        continue;
                    }
                    let texture = match self.image(&image_shader, time, model) {
                        Ok(index) => index,
                        Err(error) => {
                            model.warnings.push(error);
                            continue;
                        }
                    };
                    let source_space = token(&image_shader, "inputs:sourceColorSpace", time)?;
                    if matches!(
                        (key, source_space.as_deref()),
                        ("diffuseColor" | "emissiveColor", Some("raw"))
                            | (
                                "normal" | "roughness" | "metallic" | "occlusion",
                                Some("sRGB")
                            )
                    ) {
                        model.warnings.push(format!("{path}: '{key}' texture color space is approximated by its Blender input role"));
                    }
                    let wrap_s = token(&image_shader, "inputs:wrapS", time)?
                        .unwrap_or_else(|| "useMetadata".into());
                    let wrap_t = token(&image_shader, "inputs:wrapT", time)?
                        .unwrap_or_else(|| "useMetadata".into());
                    let wrap = match (wrap_s.as_str(), wrap_t.as_str()) {
                        ("repeat" | "useMetadata", "repeat" | "useMetadata") => Some("REPEAT"),
                        ("mirror", "mirror") => Some("MIRROR"),
                        ("clamp", "clamp") => Some("EXTEND"),
                        ("black", "black") => Some("CLIP"),
                        _ => {
                            model.warnings.push(format!(
                                "{path}: distinct USD wraps on '{key}' are not imported"
                            ));
                            None
                        }
                    };
                    if let Some(wrap) = wrap {
                        material.uv_wrap.insert(slot.into(), wrap.into());
                    }
                    let mut reader = source(&image_shader, "inputs:st")?;
                    if let Some((transform, _)) = &reader
                        && token(transform, "info:id", time)?.as_deref() == Some("UsdTransform2d")
                    {
                        let pair = |key, fallback| -> Result<[f32; 2], String> {
                            Ok(at(transform, key, time)?
                                .and_then(super::reader::vec2)
                                .map(|v| v.map(|v| v as f32))
                                .unwrap_or(fallback))
                        };
                        material.uv_transforms.insert(
                            slot.into(),
                            UvTransform {
                                offset: pair("inputs:translation", [0.; 2])?,
                                scale: pair("inputs:scale", [1.; 2])?,
                                rotation: number(transform, "inputs:rotation", time)?
                                    .unwrap_or(0.)
                                    .to_radians() as f32,
                            },
                        );
                        reader = source(transform, "inputs:in")?;
                    }
                    if let Some((reader, _)) = reader {
                        if token(&reader, "info:id", time)?.as_deref()
                            == Some("UsdPrimvarReader_float2")
                        {
                            let name = token(&reader, "inputs:varname", time)?
                                .unwrap_or_else(|| "st".into());
                            material.uv_names.insert(slot.into(), uv_name(&name).into());
                        } else {
                            model
                                .warnings
                                .push(format!("{path}: unsupported coordinate input on '{key}'"));
                        }
                    }
                    match key {
                        "diffuseColor" => {
                            material.texture = Some(texture);
                            material.base_color[..3].fill(1.);
                            if output != "outputs:rgb" {
                                model.warnings.push(format!(
                                    "{path}: diffuseColor uses a non-RGB texture output"
                                ));
                            }
                        }
                        "emissiveColor" => material.emissive_texture = Some(texture),
                        "normal" => material.normal_texture = Some(texture),
                        "occlusion" => {
                            material.occlusion_texture = Some(texture);
                            if let Some(component) = channel(&output) {
                                material.image_channels.insert(slot.into(), component);
                            }
                        }
                        "roughness" => {
                            material.roughness = 1.;
                            roughness = Some((texture, output));
                        }
                        "metallic" => {
                            material.metallic = 1.;
                            metallic = Some((texture, output));
                        }
                        "opacity" => {
                            if material.alpha_mode != "MASK" {
                                material.alpha_mode = "BLEND".into();
                            }
                            material.base_color[3] = 1.;
                            if output == "outputs:a"
                                && material.texture == Some(texture)
                                && same_uv(&material, "base_color", "alpha")
                            {
                                material.alpha_texture = true;
                            } else {
                                if let Some(component) = channel(&output) {
                                    material.image_channels.insert(slot.into(), component);
                                } else {
                                    model.warnings.push(format!(
                                        "{path}: standalone opacity texture channel is approximated"
                                    ));
                                }
                                material.alpha_map_texture = Some(texture);
                            }
                        }
                        _ => unreachable!(),
                    }
                }
                if let (Some((r, rc)), Some((m, mc))) = (&roughness, &metallic)
                    && r == m
                    && rc == "outputs:g"
                    && mc == "outputs:b"
                    && same_uv(&material, "roughness", "metallic")
                {
                    material.metallic_roughness_texture = Some(*r);
                    if let Some(name) = material.uv_names.get("roughness").cloned() {
                        material.uv_names.insert("metallic_roughness".into(), name);
                    }
                    if let Some(transform) = material.uv_transforms.get("roughness").copied() {
                        material
                            .uv_transforms
                            .insert("metallic_roughness".into(), transform);
                    }
                    if let Some(wrap) = material.uv_wrap.get("roughness").cloned() {
                        material.uv_wrap.insert("metallic_roughness".into(), wrap);
                    }
                } else {
                    for (slot, texture) in [("roughness", roughness), ("metallic", metallic)] {
                        if let Some((index, output)) = texture {
                            if let Some(component) = channel(&output) {
                                material.image_channels.insert(slot.into(), component);
                            } else {
                                model.warnings.push(format!(
                                    "{path}: standalone {slot} texture channel is approximated"
                                ));
                            }
                            if slot == "roughness" {
                                material.roughness_texture = Some(index);
                            } else {
                                material.metallic_texture = Some(index);
                            }
                        }
                    }
                }
            } else {
                model.warnings.push(format!(
                    "{path}: only UsdPreviewSurface material outputs are imported"
                ));
            }
        } else {
            model.warnings.push(format!(
                "{path}: bound material has no supported surface output"
            ));
        }
        let index = model.materials.len();
        model.materials.push(material);
        self.paths.insert(key, index);
        Ok(index)
    }
}

fn binding(prim: &Prim) -> Result<Option<sdf::Path>, String> {
    for key in [
        "material:binding:full",
        "material:binding",
        "material:binding:preview",
    ] {
        let mut bound = None;
        let mut entry = Some(prim.clone());
        while let Some(p) = entry {
            let rel = p.relationship(key);
            let targets = rel.forwarded_targets().map_err(|e| e.to_string())?;
            if let Some(target) = targets.into_iter().next() {
                let strong = rel
                    .metadata::<openusd::tf::Token>("bindMaterialAs")
                    .map_err(|e| e.to_string())?
                    .is_some_and(|mode| mode.as_str() == "strongerThanDescendants");
                if bound.is_none() || strong {
                    bound = Some(target);
                }
            }
            entry = p.parent().filter(|p| !p.path().is_abs_root());
        }
        if bound.is_some() {
            return Ok(bound);
        }
    }
    Ok(None)
}

pub(super) fn bind(
    prim: &Prim,
    time: TimeCode,
    mesh: &mut Mesh,
    materials: &mut Materials<'_>,
    model: &mut Model,
) -> Result<(), String> {
    if prim
        .authored_relationships_in_namespace("material:binding:collection")
        .map_err(|e| e.to_string())?
        .first()
        .is_some()
    {
        model.warnings.push(format!(
            "{}: collection material bindings are not imported",
            prim.path()
        ));
    }
    let double_sided = prim
        .attribute("doubleSided")
        .get_at::<bool>(time)
        .map_err(|e| e.to_string())?
        .unwrap_or(false);
    let base = binding(prim)?
        .map(|path| materials.index(path, double_sided, time, model))
        .transpose()?;
    let mut slots = vec![base];
    let mut indices = vec![0; mesh.face_count()];
    let mut assigned = vec![false; mesh.face_count()];
    for subset in prim.children().map_err(|e| e.to_string())? {
        if !subset
            .type_name()
            .map_err(|e| e.to_string())?
            .is_some_and(|ty| ty.as_str() == "GeomSubset")
        {
            continue;
        }
        if token(&subset, "elementType", time)?
            .as_deref()
            .unwrap_or("face")
            != "face"
        {
            continue;
        }
        if token(&subset, "familyName", time)?.as_deref() != Some("materialBind") {
            continue;
        }
        let Some(path) = binding(&subset)? else {
            continue;
        };
        let bound = Some(materials.index(path, double_sided, time, model)?);
        let slot = slots.iter().position(|x| *x == bound).unwrap_or_else(|| {
            slots.push(bound);
            slots.len() - 1
        });
        for i in subset
            .attribute("indices")
            .get_at::<Vec<i32>>(time)
            .map_err(|e| e.to_string())?
            .unwrap_or_default()
        {
            let i = usize::try_from(i)
                .ok()
                .filter(|&i| i < mesh.face_count())
                .ok_or_else(|| format!("{}: subset face index out of range", subset.path()))?;
            if assigned[i] {
                return Err(format!(
                    "{}: material subsets overlap at face {i}",
                    subset.path()
                ));
            }
            indices[i] = slot as u32;
            assigned[i] = true;
        }
    }
    if base.is_none() && slots.len() > 1 && assigned.iter().all(|&x| x) {
        slots.remove(0);
        for slot in &mut indices {
            *slot -= 1;
        }
    }
    if slots.iter().any(Option::is_some) {
        mesh.slots = slots;
        if indices.iter().any(|&i| i != 0) {
            mesh.face_slots = indices;
        }
    }
    Ok(())
}

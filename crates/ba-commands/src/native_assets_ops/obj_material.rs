//! MTL materials as Blender's OBJ importer builds them (`obj_import_mtl.cc`):
//! the Principled values derived from the illumination model, the PBR
//! extensions, and one image texture per map, loaded from disk and not packed.
use super::model::{Mtl, MtlMap};
use ba_core::dom::{Handle, Kind, NativeEngine, Result as DomResult, ShimError, StorageField};
use serde_json::json;
use std::collections::HashMap;

/// The material Blender would add for one `newmtl` block; `images` shares a
/// datablock between maps that name the same file.
pub(super) fn create(
    engine: &mut NativeEngine,
    name: &str,
    mtl: &Mtl,
    images: &mut HashMap<String, Handle>,
) -> DomResult<Handle> {
    let handle = engine.create(Kind::Material, &super::scene::id_name(engine, name, "Material"))?;
    engine.enable_nodes(handle)?;
    let tree = engine
        .node_tree(handle)?
        .ok_or_else(|| ShimError::missing("material node tree"))?;
    let bsdf = engine
        .nodes(tree)?
        .into_iter()
        .find(|&node| {
            engine.value(node).is_ok_and(|v| v.string("idname") == "ShaderNodeBsdfPrincipled")
        })
        .ok_or_else(|| ShimError::missing("Principled BSDF"))?;

    let (mut highlight, mut transparency, mut reflection, mut glass) = (false, false, false, false);
    match mtl.illum {
        2 => highlight = true,
        3 | 5 | 8 => reflection = true,
        4 => (glass, reflection, transparency) = (true, true, true),
        6 | 7 => (reflection, transparency) = (true, true),
        9 => (glass, transparency) = (true, true),
        _ => {}
    }
    let average = |c: [f32; 3]| (c[0] + c[1] + c[2]) / 3.;
    let mut specular = average(mtl.specular);
    if specular < 0. {
        specular = f32::from(u8::from(highlight));
    }
    let mut roughness = if mtl.spec_exponent < 0. {
        if highlight { 0. } else { 1. }
    } else {
        1. - (mtl.spec_exponent.clamp(0., 1000.) / 1000.).sqrt()
    };
    let mut metallic = average(mtl.ambient);
    if reflection {
        if metallic < 0. {
            metallic = 1.;
        }
    } else {
        metallic = 0.;
    }
    let mut ior = mtl.ior;
    if ior < 0. {
        if transparency {
            ior = 1.;
        }
        if glass {
            ior = 1.5;
        }
    }
    let mut alpha = mtl.alpha;
    if transparency && alpha < 0. {
        alpha = 1.;
    }
    if mtl.roughness >= 0. {
        roughness = mtl.roughness;
    }
    if mtl.metallic >= 0. {
        metallic = mtl.metallic;
    }

    let set = |engine: &mut NativeEngine, socket: &str, value: f32| -> DomResult<()> {
        let socket = engine.find_socket(bsdf, socket)?;
        engine.set_socket_float(socket, value)
    };
    let color = mtl.color;
    if color.iter().all(|&c| c >= 0.) {
        let socket = engine.find_socket(bsdf, "Base Color")?;
        engine.set_socket_color(socket, [color[0], color[1], color[2], 1.])?;
        engine.set_json(handle, "diffuse_color", json!([color[0], color[1], color[2], 1.]))?;
    }
    if mtl.maps.iter().any(|map| map.socket == "Emission Color") {
        set(engine, "Emission Strength", 1.)?;
    }
    let emission = mtl.emission;
    if emission.iter().all(|&c| c >= 0.) {
        let strength = emission.iter().fold(0.0_f32, |m, &c| m.max(c));
        let scale = strength.max(1.);
        let socket = engine.find_socket(bsdf, "Emission Color")?;
        engine.set_socket_color(socket, [emission[0] / scale, emission[1] / scale, emission[2] / scale, 1.])?;
        set(engine, "Emission Strength", scale)?;
    }
    set(engine, "Specular IOR Level", specular)?;
    set(engine, "Roughness", roughness)?;
    engine.set_json(handle, "roughness", json!(roughness))?;
    set(engine, "Metallic", metallic)?;
    engine.set_json(handle, "metallic", json!(metallic))?;
    if ior > 0. {
        set(engine, "IOR", ior)?;
    }
    if alpha != -1. {
        set(engine, "Alpha", alpha)?;
    }
    if transparency || (0. ..1.).contains(&alpha) {
        engine.set_json(handle, "blend_method", json!("BLEND"))?;
    }
    for (socket, value) in [
        ("Sheen Weight", mtl.sheen),
        ("Coat Weight", if mtl.coat >= 0. { 0.25 * mtl.coat } else { -1. }),
        ("Coat Roughness", mtl.coat_roughness),
        ("Anisotropic", mtl.anisotropy),
        ("Anisotropic Rotation", mtl.anisotropy_rotation),
        ("Transmission Weight", average(mtl.transmission)),
    ] {
        if value >= 0. {
            set(engine, socket, value)?;
        }
    }

    let mut y = 300.;
    for map in &mtl.maps {
        texture(engine, tree, bsdf, handle, mtl, map, images, y)?;
        y -= 300.;
    }
    Ok(handle)
}

#[allow(clippy::too_many_arguments)]
fn texture(
    engine: &mut NativeEngine,
    tree: Handle,
    bsdf: Handle,
    material: Handle,
    mtl: &Mtl,
    map: &MtlMap,
    images: &mut HashMap<String, Handle>,
    y: f32,
) -> DomResult<()> {
    let image = match images.get(&map.path) {
        Some(&image) => image,
        None => {
            let path = std::path::Path::new(&map.path);
            let leaf = path.file_name().and_then(|n| n.to_str()).unwrap_or(&map.path);
            let image = engine.create(Kind::Image, &super::scene::id_name(engine, leaf, "Image"))?;
            let [width, height] = map.size;
            engine.set_image_external_meta(image, &map.path, width, height)?;
            images.insert(map.path.clone(), image);
            image
        }
    };
    let [node, color, alpha] = super::scene::image_node(engine, tree, image, [-480., y])?;
    if map.sphere {
        engine.set_json(node, "projection", json!("SPHERE"))?;
    }
    if map.offset != [0.; 3] || map.scale != [1.; 3] {
        let coord = engine.create_node_at(tree, "ShaderNodeTexCoord", "Texture Coordinate", [-880., y])?;
        let uv = engine.create_output_socket(coord, "NodeSocketVector", "UV", "UV")?;
        let mapping = engine.create_node_at(tree, "ShaderNodeMapping", "Mapping", [-680., y])?;
        let vector = engine.create_input_socket(mapping, "NodeSocketVector", "Vector", "Vector")?;
        let location = engine.create_input_socket(mapping, "NodeSocketVector", "Location", "Location")?;
        engine.create_input_socket(mapping, "NodeSocketVector", "Rotation", "Rotation")?;
        let scale = engine.create_input_socket(mapping, "NodeSocketVector", "Scale", "Scale")?;
        let out = engine.create_output_socket(mapping, "NodeSocketVector", "Vector", "Vector")?;
        engine.set_socket_vector(location, map.offset)?;
        engine.set_socket_vector(scale, map.scale)?;
        engine.create_link(tree, coord, uv, mapping, vector)?;
        let input = engine.find_socket(node, "Vector")?;
        engine.create_link(tree, mapping, out, node, input)?;
    }
    if map.socket == "Normal" {
        let normal = engine.create_node_at(tree, "ShaderNodeNormalMap", "Normal Map", [-200., y])?;
        let strength = engine.create_input_socket(normal, "NodeSocketFloat", "Strength", "Strength")?;
        let input = engine.create_input_socket(normal, "NodeSocketColor", "Color", "Color")?;
        let out = engine.create_output_socket(normal, "NodeSocketVector", "Normal", "Normal")?;
        engine.set_node_storage(normal, "NodeShaderNormalMap", &[] as &[StorageField])?;
        engine.set_socket_float(strength, mtl.bump.max(0.))?;
        engine.create_link(tree, node, color, normal, input)?;
        let target = engine.find_socket(bsdf, "Normal")?;
        engine.create_link(tree, normal, out, bsdf, target)?;
        return Ok(());
    }
    let target = engine.find_socket(bsdf, map.socket)?;
    let source = if map.socket == "Alpha" {
        engine.set_json(material, "blend_method", json!("BLEND"))?;
        alpha
    } else {
        color
    };
    engine.create_link(tree, node, source, bsdf, target)?;
    Ok(())
}

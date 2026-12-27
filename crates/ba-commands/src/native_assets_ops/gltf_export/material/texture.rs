//! `material/{texture_info,texture,image,sampler}.py`.

use super::graph::{self, Sock};
use super::{PointerKind, Shader, UvRef, Work};
use crate::native_assets_ops::gltf_export::image::{self, A, B, Fill, G, R, Recipe, Source};
use crate::native_assets_ops::gltf_export::{Exporter, doc};
use ba_core::dom::Handle;
use ba_protocol::CommandError;
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Default,
    /// Non-colour data.
    Data,
    Normal,
    Occlusion,
    /// Data that any of the sockets may supply.
    Anisotropy,
}

pub(super) fn image_of(shader: &Shader, socket: &Sock) -> Option<Handle> {
    let found = shader.graph.image_node(socket)?;
    shader.graph.node(found.tree, found.node).image
}

/// A texture info for `slot`, a path below the material.
pub(super) fn info(
    x: &mut Exporter<'_>,
    shader: &Shader,
    work: &mut Work,
    slot: &str,
    primary: &Sock,
    sockets: &[Sock],
    kind: Kind,
) -> Result<Option<Value>, CommandError> {
    if shader.graph.image_node(primary).is_none() || sockets.is_empty() {
        return Ok(None);
    }
    let any = kind == Kind::Anisotropy;
    let has = |s: &Sock| shader.graph.image_node(s).is_some();
    let complete = if any {
        sockets.iter().any(has)
    } else {
        sockets.iter().all(has)
    };
    if !complete {
        return Ok(None);
    }
    let (transform, uv) = transform_and_coord(shader, work, slot, primary);
    if x.udim_tile.is_none() && x.o.image_format != "NONE" {
        let count = work.udim.len();
        work.udim.extend(sockets.iter().filter_map(|s| image_of(shader, s)).filter(|&i| {
            x.engine.value(i).is_ok_and(|v| v.int("source") == 6)
        }).map(|i| (uv.clone(), i)));
        if work.udim.len() != count {
            work.uv.push((slot.to_owned(), uv));
            return Ok(None);
        }
    }
    let is_data = kind != Kind::Default;
    let Some(index) = gather(x, shader, sockets, is_data)? else {
        return Ok(None);
    };
    let mut info = Map::new();
    info.insert("index".into(), json!(index));
    if let Some(transform) = transform {
        info.insert(
            "extensions".into(),
            json!({"KHR_texture_transform": transform}),
        );
    }
    match kind {
        Kind::Normal => {
            if let Some((tree, node, stack)) = normal_map(shader, primary)
                && let Some(index) = shader.graph.input_named(tree, node, "Strength")
            {
                let strength = Sock {
                    tree,
                    node,
                    index,
                    output: false,
                    stack,
                };
                if !shader.linked(&strength) {
                    let value = shader.scalar(&strength);
                    if value != 1.0 {
                        info.insert("scale".into(), json!(value));
                    }
                    work.pointer(
                        &format!("{slot}/scale"),
                        PointerKind::Scalar(shader.graph.path_of(&strength)),
                    );
                }
            }
        }
        Kind::Occlusion => {
            if let Some(strength) = occlusion_strength(shader, work, slot, primary) {
                info.insert("strength".into(), json!(strength));
            }
        }
        _ => {}
    }
    work.uv.push((slot.to_owned(), uv));
    Ok(Some(Value::Object(info)))
}

/// The Normal Map node between a socket and its image.
fn normal_map(shader: &Shader, primary: &Sock) -> Option<(usize, usize, graph::Stack)> {
    let graph = &shader.graph;
    let mut queue = vec![primary.clone()];
    let mut steps = 0;
    while let Some(socket) = queue.pop() {
        steps += 1;
        if steps > 4096 {
            return None;
        }
        let Some(nav) = graph.previous(&socket) else {
            continue;
        };
        if graph.idname(&nav) == "ShaderNodeNormalMap" {
            return Some((nav.tree, nav.node, nav.stack));
        }
        let inputs = graph.node(nav.tree, nav.node).inputs.len();
        queue.extend((0..inputs).rev().map(|i| graph.input_of(&nav, i)));
    }
    None
}

/// The mix factor of a Mix node blending with white.
fn occlusion_strength(shader: &Shader, work: &mut Work, slot: &str, primary: &Sock) -> Option<f64> {
    let graph = &shader.graph;
    let nav = graph.previous(primary)?;
    let node = graph.idname(&nav);
    if !matches!(node, "ShaderNodeMix" | "ShaderNodeMixRGB")
        || graph.string(nav.tree, nav.node, "blend_type") != "MIX"
    {
        return None;
    }
    let constant = |name: &str, identifier: &str| {
        let index = graph
            .input_id(nav.tree, nav.node, identifier)
            .or_else(|| graph.input_named(nav.tree, nav.node, name))?;
        graph.constant(&nav, Some(index))
    };
    let (factor, path) = constant("Factor", "Factor_Float")?;
    let white = |v: &Option<(graph::Constant, super::PathRef)>| {
        v.as_ref().map(|c| c.0.color() == [1.0; 3])
    };
    let a = white(&constant("Color1", "A_Color"));
    let b = white(&constant("Color2", "B_Color"));
    let (strength, reverse) = match (a, b) {
        (Some(true), None) => (factor.scalar(), false),
        (None, Some(true)) => (1.0 - factor.scalar(), true),
        _ => return None,
    };
    work.pointer(
        &format!("{slot}/strength"),
        PointerKind::Occlusion(path, reverse),
    );
    Some(strength)
}

/// Math wrapping between Separate XYZ and Combine XYZ in front of an image.
pub(super) struct Wrapping {
    pub s: Option<u32>,
    pub t: Option<u32>,
    pub next: Sock,
}

const CLAMP: u32 = 33_071;
const MIRRORED: u32 = 33_648;
const REPEAT: u32 = 10_497;

fn manual_wrapping(shader: &Shader, texture: &Sock) -> Option<Wrapping> {
    let graph = &shader.graph;
    let combine = graph.previous(texture)?;
    if graph.idname(&combine) != "ShaderNodeCombineXYZ" {
        return None;
    }
    let mut wraps = [None, None];
    let mut separate: Option<(usize, usize, Sock)> = None;
    for (axis, name) in ["X", "Y"].into_iter().enumerate() {
        let input = graph.named_input(&combine, name)?;
        let node = graph.previous(&input)?;
        let (wrap, from) = match graph.idname(&node) {
            "ShaderNodeSeparateXYZ" => (None, graph.previous_socket(&input)?),
            "ShaderNodeMath" => {
                let value = |i: usize| graph.constant(&node, Some(i)).map(|c| c.0.scalar());
                let wrap = match graph.string(node.tree, node.node, "operation") {
                    "PINGPONG" if value(1) == Some(1.0) => MIRRORED,
                    // Min and max of the Wrap operation are its second and third inputs.
                    "WRAP" if value(1) == Some(1.0) && value(2) == Some(0.0) => REPEAT,
                    "WRAP" if value(1) == Some(0.0) && value(2) == Some(1.0) => REPEAT,
                    _ => return None,
                };
                let first = graph.input_of(&node, 0);
                (Some(wrap), graph.previous_socket(&first)?)
            }
            _ => return None,
        };
        if graph.node(from.tree, from.node).idname != "ShaderNodeSeparateXYZ"
            || graph.socket(&from).identifier != name
        {
            return None;
        }
        match &separate {
            None => {
                let next = Sock {
                    tree: from.tree,
                    node: from.node,
                    index: 0,
                    output: false,
                    stack: from.stack.clone(),
                };
                separate = Some((from.tree, from.node, next));
            }
            Some((tree, node, _)) if (*tree, *node) != (from.tree, from.node) => return None,
            Some(_) => {}
        }
        wraps[axis] = wrap;
    }
    Some(Wrapping {
        s: wraps[0],
        t: wraps[1],
        next: separate?.2,
    })
}

fn texture_vector(shader: &Shader, primary: &Sock) -> Option<(usize, usize, Sock)> {
    let found = shader.graph.image_node(primary)?;
    let index = shader.graph.input_named(found.tree, found.node, "Vector")?;
    Some((
        found.tree,
        found.node,
        Sock {
            tree: found.tree,
            node: found.node,
            index,
            output: false,
            stack: found.stack,
        },
    ))
}

/// `[UV Map] => [Mapping] => [wrapping] => [Image Texture]`.
fn transform_and_coord(
    shader: &Shader,
    work: &mut Work,
    slot: &str,
    primary: &Sock,
) -> (Option<Value>, UvRef) {
    let Some((tree, node, vector)) = texture_vector(shader, primary) else {
        return (None, UvRef::Render);
    };
    work.used_nodes.insert((tree, node));
    let graph = &shader.graph;
    let mut previous = match manual_wrapping(shader, &vector) {
        Some(wrapping) => graph.previous(&wrapping.next),
        None => graph.previous(&vector),
    };
    let mut transform = None;
    if let Some(mapping) = previous.clone()
        && graph.idname(&mapping) == "ShaderNodeMapping"
    {
        transform = mapping_transform(shader, work, slot, &mapping);
        previous = graph
            .named_input(&mapping, "Vector")
            .and_then(|s| graph.previous(&s));
    }
    let uv = previous
        .and_then(|nav| match graph.idname(&nav) {
            "ShaderNodeUVMap" => Some(graph.string(nav.tree, nav.node, "uv_map")),
            "ShaderNodeAttribute"
                if graph.string(nav.tree, nav.node, "attribute_type") == "GEOMETRY" =>
            {
                Some(graph.string(nav.tree, nav.node, "attribute_name"))
            }
            _ => None,
        })
        .filter(|name| !name.is_empty())
        .map_or(UvRef::Render, |name| UvRef::Named(name.to_owned()));
    (transform, uv)
}

/// `texture_transform_blender_to_gltf` over the Mapping node's inputs, after
/// inverting the TEXTURE type.
pub(crate) fn transform_values(
    vector_type: &str,
    location: [f64; 3],
    rotation: f64,
    scale: [f64; 3],
) -> Option<([f64; 2], f64, [f64; 2])> {
    let mut offset = if vector_type == "VECTOR" {
        [0.0, 0.0]
    } else {
        [location[0], location[1]]
    };
    let mut rotation = rotation;
    let mut scale = [scale[0], scale[1]];
    if vector_type == "TEXTURE" {
        if (rotation.abs() > 1e-5 && (scale[0] - scale[1]).abs() > 1e-5)
            || scale[0].abs() < 1e-5
            || scale[1].abs() < 1e-5
        {
            return None;
        }
        let (s, c) = (-rotation).sin_cos();
        let (x, y) = (-offset[0], -offset[1]);
        offset = [(c * x - s * y) / scale[0], (s * x + c * y) / scale[1]];
        rotation = -rotation;
        scale = [1.0 / scale[0], 1.0 / scale[1]];
    }
    let offset = [
        offset[0] - scale[1] * rotation.sin(),
        1.0 - offset[1] - scale[1] * rotation.cos(),
    ];
    Some((offset, rotation, scale))
}

fn mapping_transform(
    shader: &Shader,
    work: &mut Work,
    slot: &str,
    mapping: &graph::Nav,
) -> Option<Value> {
    let graph = &shader.graph;
    let vector_type = graph.string(mapping.tree, mapping.node, "vector_type").to_owned();
    if !matches!(vector_type.as_str(), "TEXTURE" | "POINT" | "VECTOR") {
        return None;
    }
    let sockets = ["Location", "Rotation", "Scale"].map(|name| graph.named_input(mapping, name));
    let [Some(location), Some(rotation), Some(scale)] = sockets else {
        return None;
    };
    let value = |s: &Sock| shader.color(s);
    let (location_value, rotation_value, scale_value) =
        (value(&location), value(&rotation), value(&scale));
    if rotation_value[0] != 0.0 || rotation_value[1] != 0.0 {
        return None;
    }
    let (offset, angle, size) =
        transform_values(&vector_type, location_value, rotation_value[2], scale_value)?;
    let paths = [&location, &rotation, &scale].map(|s| graph.path_of(s));
    let values = [location_value, rotation_value, scale_value];
    let prefix = format!("{slot}/extensions/KHR_texture_transform");
    let kinds = |component| {
        PointerKind::Transform(component, paths.clone(), values, vector_type.clone())
    };
    if vector_type != "VECTOR" {
        work.pointer(&format!("{prefix}/offset"), kinds(0));
    }
    work.pointer(&format!("{prefix}/scale"), kinds(1));
    work.pointer(&format!("{prefix}/rotation"), PointerKind::Rotation(paths[1].clone()));
    let mut out = Map::new();
    if offset != [0.0, 0.0] {
        out.insert("offset".into(), json!(offset));
    }
    if angle != 0.0 {
        out.insert("rotation".into(), json!(angle));
    }
    if size != [1.0, 1.0] {
        out.insert("scale".into(), json!(size));
    }
    Some(Value::Object(out))
}

fn sampler(x: &mut Exporter<'_>, shader: &Shader, sockets: &[Sock]) -> Option<usize> {
    let graph = &shader.graph;
    let found = sockets.iter().find_map(|s| graph.image_node(s))?;
    let nearest = graph.string(found.tree, found.node, "interpolation") == "Closest";
    let mut wrap_s = match graph.string(found.tree, found.node, "extension") {
        "EXTEND" | "CLIP" => CLAMP,
        "MIRROR" => MIRRORED,
        _ => REPEAT,
    };
    let mut wrap_t = wrap_s;
    let vector = graph.input_named(found.tree, found.node, "Vector").map(|index| Sock {
        tree: found.tree,
        node: found.node,
        index,
        output: false,
        stack: found.stack.clone(),
    });
    if let Some(wrapping) = vector.and_then(|v| manual_wrapping(shader, &v)) {
        wrap_s = wrapping.s.unwrap_or(wrap_s);
        wrap_t = wrapping.t.unwrap_or(wrap_t);
    }
    let mut sampler = json!({
        "magFilter": if nearest { 9728 } else { 9729 },
        "minFilter": if nearest { 9984 } else { 9987 },
    });
    if (wrap_s, wrap_t) != (REPEAT, REPEAT) {
        sampler["wrapS"] = json!(wrap_s);
        sampler["wrapT"] = json!(wrap_t);
    }
    Some(doc::unique(&mut x.doc.samplers, sampler))
}

/// `__get_image_data`: which channels of which images the sockets read.
fn recipe(x: &mut Exporter<'_>, shader: &Shader, sockets: &[Sock]) -> Option<Recipe> {
    let graph = &shader.graph;
    let identifier = |s: &Sock| graph.socket(s).identifier.as_str();
    let tiled = sockets.iter().filter_map(|s| image_of(shader, s)).any(|i| {
        x.engine
            .value(i)
            .is_ok_and(|v| v.int("source") == 6)
    });
    if let Some(tile) = x.udim_tile {
        if sockets.iter().filter_map(|s| image_of(shader, s)).any(|i| x.engine.value(i).is_ok_and(|v| {
            v.int("source") == 6 && !v.list("tiles").any(|t| t.int("tile_number") == i64::from(tile))
        })) {
            return None;
        }
    } else if tiled {
        return None;
    }
    let mut recipe = Recipe::default();
    let find = |name: &str| sockets.iter().find(|s| identifier(s) == name);
    if let (Some(strength), Some(rotation), Some(tangent)) = (
        find("Anisotropic"),
        find("Anisotropic Rotation"),
        find("Tangent"),
    ) && super::extensions::anisotropy_nodes(shader, strength, rotation, tangent).is_none()
    {
        let source = |s: &Sock| match image_of(shader, s) {
            Some(image) => Source::Image(image),
            None => Source::Value(shader.scalar(s) as f32),
        };
        recipe.anisotropy = Some((source(strength), source(rotation)));
        return Some(recipe);
    }
    for socket in sockets {
        let Some(found) = graph.image_node(socket) else {
            continue;
        };
        let Some(image) = graph.node(found.tree, found.node).image else {
            continue;
        };
        if x.o.keep_originals {
            recipe.original = Some(image);
            continue;
        }
        let mut source = None;
        for step in &found.path {
            if step.idname == "ShaderNodeSeparateColor" {
                source = match step.identifier.as_str() {
                    "Red" => Some(R),
                    "Green" => Some(G),
                    "Blue" => Some(B),
                    _ => source,
                };
            }
            if step.identifier == "Alpha" {
                source = Some(A);
            }
        }
        let socket_data = graph.socket(socket);
        let (name, id) = (socket_data.name.as_str(), socket_data.identifier.as_str());
        let mut luminance = false;
        if source.is_none() {
            source = match (id, name) {
                ("Metallic", _) => Some(B),
                ("Roughness", _) => Some(G),
                (_, "Occlusion") => Some(R),
                ("Alpha", _) => {
                    luminance = found.path.last().is_some_and(|s| s.kind == graph::RGBA);
                    Some(A)
                }
                ("Coat Weight", _) => Some(R),
                ("Coat Roughness", _) => Some(G),
                ("Thickness", _) => Some(G),
                ("Specular IOR Level" | "Sheen Roughness", _) => Some(A),
                _ => Some(R),
            };
        }
        let destination = match (id, name) {
            ("Metallic", _) => Some(B),
            ("Roughness", _) => Some(G),
            (_, "Occlusion") => Some(R),
            ("Alpha", _) => Some(A),
            ("Coat Weight", _) => Some(R),
            ("Coat Roughness", _) => Some(G),
            ("Thickness", _) => Some(G),
            ("Specular IOR Level" | "Sheen Roughness", _) => Some(A),
            _ => None,
        };
        let Some(destination) = destination else {
            recipe.fills = [R, G, B, A].map(|c| Some(Fill::Channel(image, c)));
            continue;
        };
        recipe.fills[destination] = Some(if luminance {
            Fill::Luminance(image)
        } else {
            Fill::Channel(image, source.unwrap_or(R))
        });
        if id == "Metallic" && recipe.fills[G].is_none() {
            recipe.fills[G] = Some(Fill::White);
        } else if id == "Roughness" && recipe.fills[B].is_none() {
            recipe.fills[B] = Some(Fill::White);
        } else if id == "Alpha" {
            for channel in [R, G, B] {
                recipe.fills[channel].get_or_insert(Fill::White);
            }
        }
    }
    Some(recipe)
}

/// A glTF texture of the sockets' images, sampled as the first one is.
pub(super) fn gather(
    x: &mut Exporter<'_>,
    shader: &Shader,
    sockets: &[Sock],
    is_data: bool,
) -> Result<Option<usize>, CommandError> {
    if x.o.image_format == "NONE" {
        return Ok(None);
    }
    let Some(recipe) = recipe(x, shader, sockets) else {
        return Ok(None);
    };
    if recipe.is_empty() {
        return Ok(None);
    }
    let alpha = sockets
        .iter()
        .any(|s| shader.graph.socket(s).identifier == "Alpha");
    let mime = image::mime_type(x, &recipe, alpha);
    let Some(mut source) = image::gather(x, &recipe, mime, is_data)? else {
        return Ok(None);
    };
    let keep = x.o.keep_originals;
    let format = x.o.image_format.clone();
    let add = x.o.add_compressed_images.then(|| x.o.compressed_type.clone());
    let fallback = x.o.compressed_fallback;
    let mut webp = None;
    let mut ktx2 = None;
    let mut required_webp = false;
    let mut required_ktx2 = false;
    let mut remove = false;
    // A source that is itself compressed, without the matching output format.
    let compressed = match mime {
        "image/webp" if format != "WEBP" => Some(false),
        "image/ktx2" if format != "KTX2" => Some(true),
        _ => None,
    };
    if let Some(is_ktx) = compressed {
        let slot = if is_ktx { &mut ktx2 } else { &mut webp };
        if fallback && !keep {
            // The PNG copy becomes the main source.
            *slot = Some(source);
            if let Some(png) = image::gather_copy(x, &recipe, "image/png", is_data)? {
                source = png;
            }
        } else {
            *slot = Some(source);
            remove = true;
            if is_ktx {
                required_ktx2 = true;
            } else {
                required_webp = true;
            }
        }
    }
    if format == "WEBP" || (keep && mime == "image/webp") {
        webp = Some(source);
        remove = true;
        required_webp = true;
    }
    if format == "KTX2" || (keep && mime == "image/ktx2") {
        ktx2 = Some(source);
        remove = true;
        required_ktx2 = true;
    }
    match add.as_deref() {
        Some("WEBP") if format != "WEBP" && mime != "image/webp" => {
            webp = image::gather_copy(x, &recipe, "image/webp", is_data)?;
        }
        Some("KTX2") if format != "KTX2" && mime != "image/ktx2" => {
            ktx2 = image::gather_copy(x, &recipe, "image/ktx2", is_data)?;
        }
        _ => {}
    }
    let mut texture = Map::new();
    if let Some(sampler) = sampler(x, shader, sockets) {
        texture.insert("sampler".into(), json!(sampler));
    }
    if !remove {
        texture.insert("source".into(), json!(source));
    }
    let mut extensions = Map::new();
    if let Some(webp) = webp {
        extensions.insert("EXT_texture_webp".into(), json!({"source": webp}));
        x.doc.uses("EXT_texture_webp", required_webp);
    }
    if let Some(ktx2) = ktx2 {
        extensions.insert("KHR_texture_basisu".into(), json!({"source": ktx2}));
        x.doc.uses("KHR_texture_basisu", required_ktx2);
    }
    if !extensions.is_empty() {
        texture.insert("extensions".into(), Value::Object(extensions));
    }
    Ok(Some(doc::unique(&mut x.doc.textures, Value::Object(texture))))
}

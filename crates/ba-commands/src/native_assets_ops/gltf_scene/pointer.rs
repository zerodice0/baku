//! `io_scene_gltf2/blender/imp/animation_pointer.py`: `KHR_animation_pointer`
//! channels on materials, cameras and lights. Node pointers are ordinary
//! channels by the time they reach the animation importer.
use super::anim::{Curve, Take, sampler, write};
use super::{Import, Lighting};
use ba_core::dom::{Handle, Result as DomResult};
use serde_json::{Value, json};

/// The sampled rows of one pointer channel.
struct Rows {
    times: Vec<f32>,
    values: Vec<f32>,
    width: usize,
    interpolation: u8,
}

impl Rows {
    fn get(&self, key: usize, component: usize) -> f32 {
        self.values[key * self.width + component]
    }
}

fn rows(import: &Import, animation: &Value, index: usize) -> DomResult<Rows> {
    let data = sampler(import, animation, &json!({"sampler": index}))?;
    let step = if data.interpolation == 2 { 3 } else { 1 };
    let count = data.times.len();
    // Morph-like outputs are flat scalars; vectors carry their own width.
    let width = data.values.values.len() / (count * step).max(1);
    let values = (0..count)
        .flat_map(|key| {
            let from = (key * step + usize::from(step == 3)) * width;
            data.values.values[from..from + width].iter().copied()
        })
        .collect();
    Ok(Rows { times: data.times, values, width, interpolation: data.interpolation })
}

fn curve(path: &str, component: i32, rows: &Rows, fps: f64, value: impl Fn(usize) -> f32) -> Curve {
    let keys = rows
        .times
        .iter()
        .enumerate()
        .map(|(key, &t)| [(f64::from(t) * fps) as f32, value(key)])
        .collect();
    (path.to_owned(), component, String::new(), rows.interpolation, keys)
}

/// The node and input index of a material socket, following a factor node.
struct Socket {
    name: String,
    index: usize,
}

impl Socket {
    fn path(&self) -> String {
        format!("nodes[\"{}\"].inputs[{}].default_value", super::anim::escape(&self.name), self.index)
    }
}

struct Graph {
    /// `(address, idname, name, input identifiers and addresses)`.
    nodes: Vec<(u64, String, String, Vec<(String, u64)>)>,
    /// `(from node, to node, to socket)`.
    links: Vec<(u64, u64, u64)>,
}

impl Graph {
    fn load(import: &Import, tree: Handle) -> DomResult<Self> {
        let value = import.engine.value(tree)?;
        let nodes = value
            .list("nodes")
            .map(|node| {
                let inputs = node
                    .list("inputs")
                    .map(|s| (s.string("identifier").to_owned(), s.old()))
                    .collect();
                (node.old(), node.string("idname").to_owned(), node.string("name").to_owned(), inputs)
            })
            .collect();
        let links = value
            .list("links")
            .map(|l| (l.ptr("fromnode"), l.ptr("tonode"), l.ptr("tosock")))
            .collect();
        Ok(Self { nodes, links })
    }

    fn of_type(&self, idname: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.1 == idname)
    }

    fn input(&self, node: usize, identifier: &str) -> Option<usize> {
        self.nodes[node].3.iter().position(|s| s.0 == identifier)
    }

    fn source(&self, node: usize, index: usize) -> Option<usize> {
        let (address, socket) = (self.nodes[node].0, self.nodes[node].3.get(index)?.1);
        let from = self.links.iter().find(|l| l.1 == address && l.2 == socket)?.0;
        self.nodes.iter().position(|n| n.0 == from)
    }

    /// The unlinked socket holding the factor of an input.
    fn factor(&self, node: usize, identifier: &str) -> Option<Socket> {
        let index = self.input(node, identifier)?;
        let found = |node: usize, index: usize| Socket { name: self.nodes[node].2.clone(), index };
        let Some(from) = self.source(node, index) else {
            return Some(found(node, index));
        };
        if !matches!(self.nodes[from].1.as_str(), "ShaderNodeMath" | "ShaderNodeMix") {
            return None;
        }
        ["Value", "Value_001", "A_Color", "B_Color"]
            .iter()
            .filter_map(|id| self.input(from, id))
            .find(|&i| self.source(from, i).is_none())
            .map(|i| found(from, i))
    }

    /// The Mapping node in front of the image that feeds an input.
    fn mapping(&self, node: usize, identifier: &str) -> Option<usize> {
        let index = self.input(node, identifier)?;
        let mut pending = vec![self.source(node, index)?];
        let mut seen = 0;
        while let Some(at) = pending.pop() {
            seen += 1;
            if seen > self.nodes.len() * 2 {
                break;
            }
            if self.nodes[at].1 == "ShaderNodeTexImage" {
                let vector = self.input(at, "Vector")?;
                let mapping = self.source(at, vector)?;
                return (self.nodes[mapping].1 == "ShaderNodeMapping").then_some(mapping);
            }
            pending.extend((0..self.nodes[at].3.len()).filter_map(|i| self.source(at, i)));
        }
        None
    }
}

/// The Principled input a texture slot feeds.
fn slot_input(slot: &str) -> Option<&'static str> {
    Some(match slot.rsplit('/').next()? {
        "baseColorTexture" | "diffuseTexture" => "Base Color",
        "metallicRoughnessTexture" => "Roughness",
        "normalTexture" => "Normal",
        "emissiveTexture" => "Emission Color",
        "transmissionTexture" => "Transmission Weight",
        "clearcoatTexture" => "Coat Weight",
        "clearcoatRoughnessTexture" => "Coat Roughness",
        "clearcoatNormalTexture" => "Coat Normal",
        "sheenColorTexture" => "Sheen Tint",
        "sheenRoughnessTexture" => "Sheen Roughness",
        "specularTexture" => "Specular IOR Level",
        "specularColorTexture" => "Specular Tint",
        "anisotropyTexture" => "Anisotropic",
        "iridescenceTexture" => "Thin Film Thickness",
        _ => return None,
    })
}

/// A material factor: the input it sets, its width and its scale.
fn factor_input(property: &str) -> Option<(&'static str, usize, f32)> {
    let turn = 1.0 / std::f32::consts::TAU;
    Some(match property.rsplit('/').next()? {
        "metallicFactor" => ("Metallic", 1, 1.0),
        "roughnessFactor" => ("Roughness", 1, 1.0),
        "emissiveFactor" => ("Emission Color", 3, 1.0),
        "emissiveStrength" => ("Emission Strength", 1, 1.0),
        "ior" => ("IOR", 1, 1.0),
        "transmissionFactor" => ("Transmission Weight", 1, 1.0),
        "clearcoatFactor" => ("Coat Weight", 1, 1.0),
        "clearcoatRoughnessFactor" => ("Coat Roughness", 1, 1.0),
        "sheenColorFactor" => ("Sheen Tint", 3, 1.0),
        "sheenRoughnessFactor" => ("Sheen Roughness", 1, 1.0),
        "specularFactor" => ("Specular IOR Level", 1, 0.5),
        "specularColorFactor" => ("Specular Tint", 3, 1.0),
        "anisotropyStrength" => ("Anisotropic", 1, 1.0),
        "anisotropyRotation" => ("Anisotropic Rotation", 1, turn),
        "iridescenceThicknessMaximum" => ("Thin Film Thickness", 1, 1.0),
        _ => return None,
    })
}

/// The pointer channels of one animation, split by the datablock kind.
pub(super) fn channels(
    import: &mut Import,
    take: &mut Take,
    name: &str,
    fps: f64,
    index: usize,
    animation: &Value,
) -> DomResult<()> {
    let mine: Vec<(String, usize)> = import
        .doc
        .pointers
        .iter()
        .filter(|p| p.animation == index)
        .map(|p| (p.pointer.clone(), p.sampler))
        .collect();
    let item = |pointer: &str, prefix: &str| -> Option<(usize, String)> {
        let (at, property) = pointer.strip_prefix(prefix)?.split_once('/')?;
        Some((at.parse().ok()?, property.to_owned()))
    };
    for (pointer, data) in &mine {
        let found = if let Some((at, property)) = item(pointer, "/materials/") {
            material(import, take, name, fps, animation, at, &property, *data, &mine)?
        } else if let Some((at, property)) = item(pointer, "/cameras/") {
            camera(import, take, name, fps, animation, at, &property, *data)?
        } else if let Some((at, property)) = item(pointer, "/extensions/KHR_lights_punctual/lights/") {
            light(import, take, name, fps, animation, at, &property, *data, &mine)?
        } else {
            false
        };
        if !found {
            import.doc.warn(format!("The animation pointer {pointer} is not imported"));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn material(
    import: &mut Import,
    take: &mut Take,
    name: &str,
    fps: f64,
    animation: &Value,
    at: usize,
    property: &str,
    data: usize,
    all: &[(String, usize)],
) -> DomResult<bool> {
    let mut found = false;
    for material in import.materials.created_for(at) {
        let Some(tree) = import.engine.node_tree(material)? else {
            continue;
        };
        let graph = Graph::load(import, tree)?;
        let Some(principled) = graph.of_type("ShaderNodeBsdfPrincipled") else {
            continue;
        };
        let mut curves = Vec::new();
        if let Some((slot, part)) = property.split_once("/extensions/KHR_texture_transform/") {
            let Some(mapping) = slot_input(slot).and_then(|input| graph.mapping(principled, input))
            else {
                continue;
            };
            transform(import, animation, fps, at, slot, part, data, all, &graph, mapping, &mut curves)?;
        } else {
            let values = rows(import, animation, data)?;
            let mut put = |socket: Socket, width: usize, component: &dyn Fn(usize, usize) -> f32| {
                if width == 1 {
                    curves.push(curve(&socket.path(), 0, &values, fps, |key| component(key, 0)));
                } else {
                    for c in 0..width {
                        curves.push(curve(&socket.path(), c as i32, &values, fps, |key| component(key, c)));
                    }
                }
            };
            if property == "pbrMetallicRoughness/baseColorFactor" && values.width == 4 {
                if let Some(socket) = graph.factor(principled, "Base Color") {
                    put(socket, 3, &|key, c| values.get(key, c));
                }
                if let Some(socket) = graph.factor(principled, "Alpha") {
                    put(socket, 1, &|key, _| values.get(key, 3));
                }
            } else if property == "normalTexture/scale" {
                if let Some(node) = graph.of_type("ShaderNodeNormalMap")
                    && let Some(socket) = graph.factor(node, "Strength")
                {
                    put(socket, 1, &|key, _| values.get(key, 0));
                }
            } else if let Some((input, width, scale)) = factor_input(property)
                && values.width == width
                && let Some(socket) = graph.factor(principled, input)
            {
                put(socket, width, &|key, c| values.get(key, c) * scale);
            }
        }
        if curves.is_empty() {
            continue;
        }
        let slot_name = import.engine.value(material)?.id_name().to_owned();
        let bag = take.bag(import, name, tree, "NODETREE", &slot_name)?;
        write(import, bag, curves)?;
        found = true;
    }
    Ok(found)
}

/// `KHR_texture_transform` channels onto a Mapping node of POINT type.
#[allow(clippy::too_many_arguments)]
fn transform(
    import: &Import,
    animation: &Value,
    fps: f64,
    at: usize,
    slot: &str,
    part: &str,
    data: usize,
    all: &[(String, usize)],
    graph: &Graph,
    mapping: usize,
    curves: &mut Vec<Curve>,
) -> DomResult<()> {
    let socket = |identifier: &str| graph.factor(mapping, identifier);
    let mut info = &import.doc.list("materials")[at];
    for key in slot.split('/') {
        info = &info[key];
    }
    let fixed = &info["extensions"]["KHR_texture_transform"];
    let pair = |key: &str, default: f32| {
        [0, 1].map(|i| fixed[key][i].as_f64().map_or(default, |v| v as f32))
    };
    let sibling = |wanted: &str| -> DomResult<Option<Rows>> {
        let pointer = format!("/materials/{at}/{slot}/extensions/KHR_texture_transform/{wanted}");
        all.iter()
            .find(|p| p.0 == pointer)
            .map(|p| rows(import, animation, p.1))
            .transpose()
    };
    let values = rows(import, animation, data)?;
    let offset = if part == "offset" { None } else { sibling("offset")? };
    // The location depends on all three, so it follows the offset channel, or
    // the rotation or scale channel when the offset is still.
    let leads = part == "offset" || (offset.is_none() && (part == "rotation" || sibling("rotation")?.is_none()));
    if part == "rotation" {
        if let Some(socket) = socket("Rotation") {
            curves.push(curve(&socket.path(), 2, &values, fps, |key| values.get(key, 0)));
        }
    } else if part == "scale"
        && let Some(socket) = socket("Scale")
    {
        for c in 0..2 {
            curves.push(curve(&socket.path(), c as i32, &values, fps, |key| values.get(key, c)));
        }
    }
    if !leads {
        return Ok(());
    }
    let (offsets, rotations, scales) = (sibling("offset")?, sibling("rotation")?, sibling("scale")?);
    let pick = |rows: &Option<Rows>, key: usize, c: usize, default: f32| {
        rows.as_ref()
            .filter(|r| !r.times.is_empty())
            .map_or(default, |r| r.get(key.min(r.times.len() - 1), c))
    };
    let still_offset = pair("offset", 0.0);
    let still_scale = pair("scale", 1.0);
    let still_rotation = fixed["rotation"].as_f64().unwrap_or(0.0) as f32;
    if let Some(socket) = socket("Location") {
        for c in 0..2 {
            curves.push(curve(&socket.path(), c as i32, &values, fps, |key| {
                let x = pick(&offsets, key, 0, still_offset[0]);
                let y = pick(&offsets, key, 1, still_offset[1]);
                let angle = pick(&rotations, key, 0, still_rotation);
                let height = pick(&scales, key, 1, still_scale[1]);
                if c == 0 {
                    x + angle.sin() * height
                } else {
                    1.0 - y - angle.cos() * height
                }
            }));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn camera(
    import: &mut Import,
    take: &mut Take,
    name: &str,
    fps: f64,
    animation: &Value,
    at: usize,
    property: &str,
    data: usize,
) -> DomResult<bool> {
    let cameras = import.cameras.get(&at).cloned().unwrap_or_default();
    let mut found = false;
    for camera in cameras {
        let values = rows(import, animation, data)?;
        let sensor = import.engine.get_json(camera, "sensor_height")?.as_f64().unwrap_or(24.) as f32;
        let (path, convert): (&str, Box<dyn Fn(f32) -> f32>) = match property {
            "perspective/yfov" => ("lens", Box::new(move |v| (sensor / 2.0) / (v * 0.5).tan())),
            "perspective/znear" | "orthographic/znear" => ("clip_start", Box::new(|v| v)),
            "perspective/zfar" | "orthographic/zfar" => ("clip_end", Box::new(|v| v)),
            "orthographic/xmag" | "orthographic/ymag" => ("ortho_scale", Box::new(|v| v * 2.0)),
            _ => return Ok(false),
        };
        let curves = vec![curve(path, 0, &values, fps, |key| convert(values.get(key, 0)))];
        let slot_name = import.engine.value(camera)?.id_name().to_owned();
        let bag = take.bag(import, name, camera, "CAMERA", &slot_name)?;
        write(import, bag, curves)?;
        found = true;
    }
    Ok(found)
}

#[allow(clippy::too_many_arguments)]
fn light(
    import: &mut Import,
    take: &mut Take,
    name: &str,
    fps: f64,
    animation: &Value,
    at: usize,
    property: &str,
    data: usize,
    all: &[(String, usize)],
) -> DomResult<bool> {
    let lights = import.lights.get(&at).cloned().unwrap_or_default();
    let fixed = import.doc.json["extensions"]["KHR_lights_punctual"]["lights"][at].clone();
    let mut found = false;
    for light in lights {
        let values = rows(import, animation, data)?;
        let mut curves = Vec::new();
        match property {
            "color" if values.width == 3 => {
                for c in 0..3 {
                    curves.push(curve("color", c as i32, &values, fps, |key| values.get(key, c)));
                }
            }
            "intensity" => {
                let pointlike = if fixed["type"] == "directional" { 1.0 } else { 4.0 * std::f32::consts::PI };
                let factor = match import.options.convert_lighting {
                    Lighting::Spec => pointlike / 683.0,
                    Lighting::Compat => pointlike,
                    Lighting::Raw => 1.0,
                };
                curves.push(curve("energy", 0, &values, fps, |key| values.get(key, 0) * factor));
            }
            "range" => {
                curves.push(curve("cutoff_distance", 0, &values, fps, |key| values.get(key, 0)));
            }
            "spot.outerConeAngle" => {
                curves.push(curve("spot_size", 0, &values, fps, |key| values.get(key, 0) * 2.0));
            }
            "spot.innerConeAngle" => {
                let pointer = format!("/extensions/KHR_lights_punctual/lights/{at}/spot.outerConeAngle");
                let outer = all
                    .iter()
                    .find(|p| p.0 == pointer)
                    .map(|p| rows(import, animation, p.1))
                    .transpose()?;
                let still = fixed["spot"]["outerConeAngle"]
                    .as_f64()
                    .map_or(std::f32::consts::FRAC_PI_4, |v| v as f32);
                curves.push(curve("spot_blend", 0, &values, fps, |key| {
                    let outer = outer
                        .as_ref()
                        .filter(|r| !r.times.is_empty())
                        .map_or(still, |r| r.get(key.min(r.times.len() - 1), 0));
                    1.0 - values.get(key, 0) / outer
                }));
            }
            _ => return Ok(false),
        }
        let slot_name = import.engine.value(light)?.id_name().to_owned();
        let bag = take.bag(import, name, light, "LIGHT", &slot_name)?;
        write(import, bag, curves)?;
        found = true;
    }
    Ok(found)
}

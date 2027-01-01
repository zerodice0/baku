//! Lower only the active surface DAG. Bind by the actual socket address,
//! not the (often repeated) UI label. Preserve authoring nodes in SDNA.
#[path = "eevee_shader.rs"]
mod eevee_shader;
#[path = "hair_shape.rs"]
pub(super) mod hair_shape;
#[path = "light_settings.rs"]
pub(super) mod light_settings;
#[path = "linked_material.rs"]
mod linked_material;
#[path = "linked_shading.rs"]
mod linked_shading;
#[path = "motion_samples.rs"]
pub(super) mod motion_samples;
#[path = "shader_attributes.rs"]
pub(super) mod shader_attributes;
#[path = "shader_closure.rs"]
mod shader_closure;
#[path = "shader_hair.rs"]
pub(super) mod shader_hair;
#[path = "shader_normals.rs"]
mod shader_normals;
#[path = "shader_inline.rs"]
pub(crate) mod shader_inline;
#[path = "sky.rs"]
mod sky;
#[path = "spectral.rs"]
pub(super) mod spectral;
#[path = "volume_grid.rs"]
pub(super) mod volume_grid;
pub(super) use volume_grid::volume_file_bytes;
pub(crate) use volume_grid::volume_bounds;
#[path = "world_settings.rs"]
pub(super) mod world_settings;
#[path = "world_view.rs"]
pub(super) mod world_view;

#[path = "eevee_variant.rs"]
pub(crate) mod eevee_variant;

pub fn paint_cavity_curve(map:ba_blend::Value<'_>) -> Option<impl Fn(f32)->f32+use<>> {
    let channel=world_view::channel(map,0)?;
    Some(move|v|channel.eval(v))
}

use super::{
    closures, coordinates, groups, operations,
    ramp::{interpolate, ramp},
    textures,
};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    material::{
        Material, Mix, Node as BlenderNode, NodeTree, SOCK_FLOAT, SOCK_RGBA, SOCK_VECTOR, Socket,
        SocketValue,
    },
    writer::Shader,
};
use ba_scene_graph::{
    MaterialGraph, Scene,
    shader::{Link, LinkKind, Node, Value},
};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

fn rgb([r, g, b, _]: [f32; 4]) -> Value {
    Value::F3([r, g, b])
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    Cycles = 2,
    Eevee = 1,
}

fn output<'a>(tree: &'a NodeTree, ty: &str, target: Target) -> Option<&'a BlenderNode> {
    let target = target as i16;
    tree.nodes
        .iter()
        .filter(|n| n.idname == ty && (n.custom1 == 0 || n.custom1 == target))
        .min_by_key(|n| (n.custom1 != target, n.flag & 0x40 == 0))
}

// Resolve the source's active socket bank before converting to the destination.
// Inactive Mix sockets still carry defaults in SDNA.
fn mix_value(m: &Mix, color: bool) -> Option<Value> {
    let mix = |a: f32, b: f32, f: f32| {
        let t = if m.clamp_factor { f.clamp(0., 1.) } else { f };
        a * (1. - t) + b * t
    };
    match m.data_type {
        SOCK_FLOAT => {
            let v = mix(m.a_float, m.b_float, m.factor);
            Some(if color {
                Value::F3([v; 3])
            } else {
                Value::F32(v)
            })
        }
        SOCK_RGBA if m.blend_type == 0 && color => Some(Value::F3(std::array::from_fn(|i| {
            let v = mix(m.a_color[i], m.b_color[i], m.factor);
            if m.clamp_result { v.clamp(0., 1.) } else { v }
        }))),
        SOCK_VECTOR => {
            let v = std::array::from_fn(|i| {
                let factor = if m.factor_mode == 0 {
                    m.factor
                } else {
                    m.factor_vector[i]
                };
                mix(m.a_vector[i], m.b_vector[i], factor)
            });
            Some(if color {
                Value::F3(v)
            } else {
                Value::F32(v.iter().sum::<f32>() / 3.)
            })
        }
        _ => None,
    }
}

const BSDF_INPUTS: &[(&str, &str)] = &[
    ("Base Color", "base_color"),
    ("Metallic", "metallic"),
    ("Roughness", "roughness"),
    ("IOR", "ior"),
    ("Alpha", "alpha"),
    ("Emission Color", "emission_color"),
    ("Emission Strength", "emission_strength"),
    ("Transmission Weight", "transmission"),
    ("Coat Weight", "coat"),
    ("Normal", "normal"),
];

enum Port {
    Name(&'static str),
    Index(usize),
}
impl Port {
    fn resolve<'a>(&self, sockets: &'a [Socket]) -> Option<&'a Socket> {
        match self {
            Self::Index(i) => sockets.get(*i),
            Self::Name(name) => sockets
                .iter()
                .find(|s| s.identifier == *name)
                .or_else(|| sockets.iter().find(|s| s.name == *name))
                .or_else(|| {
                    (*name == "Factor")
                        .then(|| sockets.iter().find(|s| s.identifier == "Fac"))
                        .flatten()
                }),
        }
    }
}

pub(super) struct Definition {
    node: Node,
    closure: Option<Vec<u8>>,
    curve: Option<Vec<u8>>,
    inputs: Vec<(Port, &'static str)>,
    outputs: Vec<(Port, &'static str)>,
}
impl Definition {
    pub(super) fn new(ty: &'static str) -> Self {
        let params = match ty {
            "principled_bsdf" => {
                MaterialGraph::principled([0.8; 3])
                    .nodes
                    .remove(&1)
                    .unwrap()
                    .params
            }
            // Older files can omit socket value blocks altogether.
            "background_shader" => {
                BTreeMap::from([("color", Value::F3([0.8; 3])), ("strength", Value::F32(1.))])
            }
            "noise_texture" => {
                BTreeMap::from([("detail", Value::F32(2.)), ("scale", Value::F32(5.))])
            }
            "bump" => BTreeMap::from([("height", Value::F32(1.)), ("strength", Value::F32(1.))]),
            "rgb_ramp" => BTreeMap::from([("fac", Value::F32(0.5))]),
            "clamp" => BTreeMap::from([
                ("value", Value::F32(1.)),
                ("min", Value::F32(0.)),
                ("max", Value::F32(1.)),
            ]),
            "invert" => BTreeMap::from([("fac", Value::F32(1.)), ("color", Value::F3([0.; 3]))]),
            _ => BTreeMap::new(),
        };
        Self {
            node: Node { ty, params },
            closure: None,
            curve: None,
            inputs: Vec::new(),
            outputs: Vec::new(),
        }
    }
    pub(super) fn input(mut self, source: &'static str, key: &'static str) -> Self {
        self.inputs.push((Port::Name(source), key));
        self
    }
    pub(super) fn at(mut self, index: usize, key: &'static str) -> Self {
        self.inputs.push((Port::Index(index), key));
        self
    }
    pub(super) fn out(mut self, source: &'static str, key: &'static str) -> Self {
        self.outputs.push((Port::Name(source), key));
        self
    }
    pub(super) fn output_at(mut self, index: usize, key: &'static str) -> Self {
        self.outputs.push((Port::Index(index), key));
        self
    }
    pub(super) fn param(mut self, key: &'static str, value: Value) -> Self {
        self.node.params.insert(key, value);
        self
    }
    fn outlet(&self, node: &BlenderNode, socket: &Socket) -> Option<&'static str> {
        self.outputs.iter().find_map(|(port, key)| {
            (port.resolve(&node.outputs)?.old == socket.old).then_some(*key)
        })
    }
}

struct TextureSettings {
    interpolation: i64,
    projection: i64,
    blend: f32,
    extension: i64,
}

fn texture_definition(
    env: bool,
    hash: ba_scene_graph::H,
    space: &str,
    alpha: Option<i64>,
    storage: Option<TextureSettings>,
) -> Definition {
    let space = match space {
        "" => "sRGB",
        "Non-Color" | "Non-Colour" | "Non-Color Data" | "Generic Data" | "Non-Colour Data" | "Raw" | "Utility - Raw" => "Non-Color",
        "Linear" => "Linear Rec.709",
        other => other,
    };
    let alpha = match alpha {
        Some(0) => "straight",
        Some(1) => "premul",
        _ => "auto",
    };
    let mut def = Definition::new(if env {
        "environment_texture"
    } else {
        "image_texture"
    })
    .param("filename", Value::Asset(hash))
    .param("colorspace", Value::Str(space.into()))
    .param("alpha_type", Value::Enum(alpha.into()))
    .input("Vector", "vector")
    .out("Color", "color")
    .out("Alpha", "alpha");
    if let Some(storage) = storage {
        let label = |index: i64, choices: &[&str]| {
            Value::Enum(
                choices
                    .get(index as usize)
                    .unwrap_or(&choices[0])
                    .to_string(),
            )
        };
        def = def.param(
            "interpolation",
            label(
                storage.interpolation,
                &["linear", "closest", "cubic", "smart"],
            ),
        );
        def = if env {
            def.param(
                "projection",
                label(storage.projection, &["equirectangular", "mirror_ball"]),
            )
        } else {
            def.param(
                "projection",
                label(storage.projection, &["flat", "box", "sphere", "tube"]),
            )
            .param("projection_blend", Value::F32(storage.blend))
            .param(
                "extension",
                label(storage.extension, &["periodic", "clamp", "black", "mirror"]),
            )
        };
    }
    def
}

#[cfg(test)]
fn describe(
    file: &Blend<'_>,
    n: &BlenderNode,
    scene: &mut Scene,
    dir: &Path,
) -> Result<Option<Definition>> {
    describe_with_sources(
        file,
        n,
        scene,
        dir,
        &linked_material::Sources::default(),
        None,
        crate::dom::render::active_render_view(super::source_scene(file)),
        Target::Cycles,
    )
}

fn describe_with_sources(
    file: &Blend<'_>,
    n: &BlenderNode,
    scene: &mut Scene,
    dir: &Path,
    libraries: &linked_material::Sources,
    worlds: Option<&std::collections::HashMap<u64, glam::Mat4>>,
    view: Option<&str>,
    target: Target,
) -> Result<Option<Definition>> {
    if target == Target::Eevee && let Some(def) = eevee_shader::describe(n) {
        return Ok(Some(def));
    }
    if n.idname == "ShaderNodeGeometry" {
        let mut node = n.clone();
        node.idname = "ShaderNodeNewGeometry".into();
        return describe_with_sources(file, &node, scene, dir, libraries, worlds, view, target);
    }
    Ok(match n.idname.as_str() {
        "ShaderNodeTexSky" => sky::environment(file, n, scene),
        "ShaderNodeRGBCurve" | "ShaderNodeVectorCurve" | "ShaderNodeFloatCurve" => {
            world_view::shader(file, n)
        }
        "ShaderNodeBlackbody" | "ShaderNodeWavelength" => spectral::constant(n),
        "FunctionNodeBooleanMath" => shader_inline::BOOL_OPS.get(n.custom1 as usize).map(|&op|
            Definition::new("boolean_math").param("math_type", Value::Enum(op.into()))
                .at(0,"boolean1").at(1,"boolean2").output_at(0,"boolean")),
        "FunctionNodeIntegerMath" => shader_inline::INT_OPS.get(n.custom1 as usize).map(|&op|
            Definition::new("integer_math").param("math_type", Value::Enum(op.into()))
                .at(0,"value1").at(1,"value2").at(2,"value3").output_at(0,"value")),
        "FunctionNodeGetVectorComponent" => Some(Definition::new("get_vector_component")
            .input("Vector","vector").input("Index","index").output_at(0,"value")),
        "GeometryNodeInputSceneTime" => Some(Definition::new("scene_time")
            .out("Frame","frame").out("Seconds","seconds")),
        "ShaderNodeVectorRotate" => shader_inline::ROTATE_TYPES.get(n.custom1 as usize).map(|&op|
            Definition::new("vector_rotate").param("rotate_type",Value::Enum(op.into()))
                .param("invert",Value::Bool(n.custom2 != 0))
                .input("Vector","vector").input("Center","center").input("Axis","axis")
                .input("Angle","angle").input("Rotation","rotation").output_at(0,"vector")),
        "ShaderNodeRadialTiling" => Some(Definition::new("radial_tiling")
            .param("use_normalize",Value::Bool(file.get(n.old).and_then(|v| v.follow("storage"))
                .is_some_and(|v| v.int("normalize") != 0)))
            .input("Vector","vector").input("Sides","r_gon_sides").input("Roundness","r_gon_roundness")
            .output_at(0,"segment_coordinates").output_at(1,"segment_id")
            .output_at(2,"max_unit_parameter").output_at(3,"x_axis_A_angle_bisector")),
        "ShaderNodePointInfo" => Some(Definition::new("point_info")
            .out("Position", "position").out("Radius", "radius").out("Random", "random")),
        "ShaderNodeVolumeInfo" => Some(Definition::new("volume_info")
            .out("Color", "color").out("Density", "density").out("Flame", "flame").out("Temperature", "temperature")),
        "ShaderNodeWireframe" => Some(Definition::new("wireframe")
            .param("use_pixel_size", Value::Bool(n.custom1 != 0)).input("Size", "size").output_at(0, "fac")),
        "ShaderNodeBsdfRayPortal" => Some(Definition::new("ray_portal_bsdf")
            .input("Color", "color").input("Position", "position").input("Direction", "direction").out("BSDF", "BSDF")),
        "ShaderNodeRaycast" => Some(Definition::new("raycast")
            .param("only_local", Value::Bool(n.custom1 != 0))
            .input("Position", "position").input("Direction", "direction").input("Length", "length")
            .out("Is Hit", "is_hit").out("Self Hit", "is_self_hit").out("Hit Distance", "hit_distance")
            .out("Hit Position", "hit_position").out("Hit Normal", "hit_normal")),
        "ShaderNodeTangent" => {
            let storage = file.get(n.old).and_then(|node| node.follow("storage"));
            let direction = if storage.is_some_and(|s| s.int("direction_type") == 1) { "uv_map" } else { "radial" };
            let axis = match storage.map_or(0, |s| s.int("axis")) { 1 => "y", 2 => "z", _ => "x" };
            let mut node = Definition::new("tangent").param("direction_type", Value::Enum(direction.into()))
                .param("axis", Value::Enum(axis.into())).out("Tangent", "tangent");
            let uv = storage.map_or("", |s| s.string("uv_map"));
            if direction == "uv_map" && !uv.is_empty() {
                node = node.param("attribute", Value::Str(shader_attributes::uv_label(uv)));
            }
            Some(node)
        }
        "ShaderNodeVolumeCoefficients" => {
            let phase = ["Henyey-Greenstein", "Fournier-Forand", "Draine", "Rayleigh", "Mie"];
            let phase = phase.get(n.custom1 as usize).copied().unwrap_or(phase[0]);
            Some(Definition::new("volume_coefficients").param("phase", Value::Enum(phase.into()))
                .input("Absorption Coefficients", "absorption_coeffs").input("Scatter Coefficients", "scatter_coeffs")
                .input("Emission Coefficients", "emission_coeffs").input("Anisotropy", "anisotropy")
                .input("IOR", "IOR").input("Backscatter", "backscatter").input("Alpha", "alpha")
                .input("Diameter", "diameter").out("Volume", "volume"))
        }
        "ShaderNodeVertexColor" => {
            let name = file
                .get(n.old)
                .and_then(|v| v.follow("storage"))
                .map(|s| s.string("layer_name"))
                .unwrap_or("");
            let attr = if name.is_empty() {
                ".cycles.default_color"
            } else {
                name
            };
            Some(
                Definition::new("attribute")
                    .param("attribute", Value::Str(attr.into()))
                    .param("missing_alpha", Value::F32(0.))
                    .out("Color", "color")
                    .out("Alpha", "alpha"),
            )
        }
        // A direct vector-to-float conversion averages components. RGB to
        // BW instead applies the scene-linear Rec.709 luminance weights.
        "ShaderNodeRGBToBW" => Some(
            Definition::new("vector_math")
                .param("math_type", Value::Enum("dot_product".into()))
                .param("vector2", Value::F3([0.212_639, 0.715_168_7, 0.072_192_32]))
                .input("Color", "vector1")
                .output_at(0, "value"),
        ),
        "ShaderNodeClamp" => {
            let mode = if n.custom1 == 1 { "range" } else { "minmax" };
            Some(
                Definition::new("clamp")
                    .param("clamp_type", Value::Enum(mode.into()))
                    .at(0, "value")
                    .at(1, "min")
                    .at(2, "max")
                    .output_at(0, "result"),
            )
        }
        "ShaderNodeValToRGB" => {
            let Some(band) = n.ramp() else {
                return Ok(None);
            };
            Some(
                Definition::new("rgb_ramp")
                    .input("Fac", "fac")
                    .param("color_ramp", ramp(scene, band)?)
                    .param("interpolate", Value::Bool(interpolate(band)))
                    .out("Color", "color")
                    .out("Alpha", "alpha"),
            )
        }
        "ShaderNodeTexImage" | "ShaderNodeTexEnvironment" => {
            let old = n.image().map_or(n.id, |i| i.image_old);
            let (source, base, old) = match libraries.image(file, old) {
                Some(found) => found,
                None => (file, libraries.override_base(file, old).unwrap_or(dir), old),
            };
            let image = source.get(old);
            let hash = if let Some(movie) = image.filter(|record| record.int("source") == 3) {
                let Ok(hash) = super::image::movie_texture(
                    movie, base, file.get(n.old), scene.frame, &mut scene.assets,
                ) else {
                    // The caller reports an unsupported connected shader instead
                    // of replacing a movie with a silent still.
                    return Ok(None);
                };
                hash
            } else {
                match super::image::texture_for_view(source, base, old, view, &mut scene.assets) {
                    Ok(hash) => hash,
                    Err(_) => super::image::missing(&mut scene.assets)?,
                }
            };
            let storage = file.get(n.old).and_then(|v| v.follow("storage"));
            Some(texture_definition(
                n.idname == "ShaderNodeTexEnvironment",
                hash,
                image.map_or("", |v| {
                    let cs = v.string("colorspace_settings.name");
                    if !cs.is_empty() {
                        cs
                    } else {
                        let fp = v.string("filepath");
                        let is_float = (v.int("gen_flag") & 1 != 0)
                            || fp.to_ascii_lowercase().ends_with(".exr")
                            || fp.to_ascii_lowercase().ends_with(".hdr");
                        if is_float { "Linear Rec.709" } else { "" }
                    }
                }),
                image.and_then(|v| v.field("alpha_mode")).map(|v| v.int("")),
                storage.map(|v| TextureSettings {
                    interpolation: v.int("interpolation"),
                    projection: v.int("projection"),
                    blend: v.float("projection_blend"),
                    extension: v.int("extension"),
                }),
            ))
        }
        "ShaderNodeTexIES" => textures::tex_ies(file, n, scene, dir),
        "ShaderNodeRGB" => n.outputs.first().map(|s| {
            Definition::new("color")
                .param("value", rgb(s.color()))
                .output_at(0, "color")
        }),
        "ShaderNodeValue" => n.outputs.first().map(|s| {
            Definition::new("value")
                .param("value", Value::F32(s.float()))
                .output_at(0, "value")
        }),
        "FunctionNodeInputBool" | "FunctionNodeInputInt" => {
            let raw = file.get(n.old).and_then(|node| node.follow("storage"));
            let value = if n.idname == "FunctionNodeInputBool" {
                u8::from(raw.is_some_and(|storage| storage.int("boolean") != 0)) as f32
            } else {
                raw.map_or(0, |storage| storage.int("integer")) as f32
            };
            Some(Definition::new("value").param("value", Value::F32(value)).output_at(0, "value"))
        }
        "FunctionNodeInputVector" => {
            let vector = file.get(n.old).and_then(|node| node.follow("storage"))
                .map_or([0.; 3], |storage| storage.floats("vector"));
            Some(Definition::new("color").param("value", Value::F3(vector)).output_at(0, "color"))
        }
        _ => shader_closure::describe(file, n)
            .or_else(|| closures::describe(file, n))
            .or_else(|| coordinates::describe(file, n, worlds, target == Target::Eevee))
            .or_else(|| operations::describe(file, n))
            .or_else(|| textures::describe(file, n)),
    })
}

// Blender's node_tree_update.cc: generic internal links prefer the
// highest compatible socket type, with linked sockets breaking ties.
fn mute_priority(from: i32, to: i32) -> Option<usize> {
    use ba_blend::material::SOCK_BOOLEAN;
    const SOCK_INT: i32 = 6;
    let order: &[i32] = match to {
        SOCK_RGBA | SOCK_VECTOR => &[SOCK_BOOLEAN, SOCK_INT, SOCK_FLOAT, to],
        SOCK_FLOAT => &[SOCK_VECTOR, SOCK_RGBA, SOCK_BOOLEAN, SOCK_INT, SOCK_FLOAT],
        SOCK_INT => &[SOCK_VECTOR, SOCK_RGBA, SOCK_BOOLEAN, SOCK_FLOAT, SOCK_INT],
        SOCK_BOOLEAN => &[SOCK_VECTOR, SOCK_RGBA, SOCK_FLOAT, SOCK_INT, SOCK_BOOLEAN],
        _ => &[to],
    };
    order.iter().position(|&v| v == from)
}

fn warn_unsupported(
    warnings: &mut Vec<String>,
    warned: &mut std::collections::HashSet<u64>,
    context: &str,
    source: &BlenderNode,
    target: &str,
    inlet: &str,
) {
    if !warned.insert(source.old) {
        return;
    }
    let message = format!(
        "{context}: unsupported shader node '{}' ({}) connected to '{target}.{inlet}' was skipped",
        source.name, source.idname
    );
    if !warnings.contains(&message) {
        warnings.push(message);
    }
}

struct Sources<'a> {
    nodes: HashMap<u64, &'a BlenderNode>,
    links: HashMap<(u64, u64), &'a ba_blend::material::Link>,
    target: Target,
}
impl<'a> Sources<'a> {
    fn upstream(
        &self,
        mut node: &'a BlenderNode,
        mut input: &'a Socket,
    ) -> Option<(&'a BlenderNode, &'a Socket)> {
        let mut seen = None;
        loop {
            if input.flag & (1 << 3) != 0 {
                return None;
            }
            if let Some(visited) = &mut seen
                && !std::collections::HashSet::insert(visited, (node.old, input.old))
            {
                return None;
            }
            let link = self.links.get(&(node.old, input.old))?;
            node = *self.nodes.get(&link.from_node)?;
            let socket = node.outputs.iter().find(|s| s.old == link.from_socket && s.flag & (1 << 3) == 0)?;
            if node.idname == "NodeReroute" {
                seen.get_or_insert_with(std::collections::HashSet::new);
                input = node.inputs.first()?;
                if !self.links.contains_key(&(node.old, input.old)) {
                    return Some((node, input));
                }
            } else if node.flag & (1 << 9) != 0 {
                seen.get_or_insert_with(std::collections::HashSet::new);
                let mut best = None;
                for s in &node.inputs {
                    // SOCK_UNAVAIL and legacy SOCK_NO_INTERNAL_LINK.
                    if s.flag & ((1 << 3) | (1 << 9)) != 0 {
                        continue;
                    }
                    let Some(rank) = mute_priority(s.type_code, socket.type_code) else {
                        continue;
                    };
                    let linked = self.links.contains_key(&(node.old, s.old));
                    if best.is_none_or(|(r, l, _): (usize, bool, _)| (rank, linked) > (r, l)) {
                        best = Some((rank, linked, s));
                    }
                }
                input = best?.2;
            } else {
                let id = node.idname.as_str();
                // Blender only creates input/output mappings for nodes
                // exported by the current renderer.
                let omitted = match self.target {
                    Target::Cycles => eevee_shader::eevee_only(id) || id == "ShaderNodeUVAlongStroke",
                    Target::Eevee => id == "ShaderNodeScript",
                };
                return (!omitted).then_some((node, socket));
            }
        }
    }
}

fn numeric(socket: &Socket, kind: LinkKind) -> Option<Value> {
    let scalar = match socket.default {
        SocketValue::Color([r, g, b, _]) => 0.2126 * r + 0.7152 * g + 0.0722 * b,
        SocketValue::Vector([x, y, z, _]) => (x + y + z) / 3.,
        SocketValue::Float(_) | SocketValue::Bool(_) | SocketValue::Int(_) => socket.float(),
        _ => return None,
    };
    Some(match kind {
        LinkKind::Integer => Value::I32(scalar as i32),
        LinkKind::Float => Value::F32(scalar),
        LinkKind::Vector | LinkKind::Color => Value::F3(match socket.default {
            SocketValue::Color(_) | SocketValue::Vector(_) => socket.vector(),
            _ => [scalar; 3],
        }),
        LinkKind::Closure => return None,
    })
}

fn default_value(
    _node: &BlenderNode,
    ty: &str,
    inlet: &str,
    socket: &Socket,
    kind: LinkKind,
) -> Option<Value> {
    if (inlet == "normal" && ty != "normal")
        || matches!(inlet, "coat_normal" | "clear_coat_normal" | "tangent" | "light_index")
        || (inlet == "vector" && ty.ends_with("_texture") && ty != "white_noise_texture")
        || (inlet == "position" && matches!(ty, "ray_portal_bsdf" | "raycast" | "light_evaluation" | "shadow_raycast"))
    {
        // Leave implicit Geometry.Normal and generated/UV coordinates to Cycles.
        return None;
    }
    numeric(socket, kind)
}

// ShaderGraph::connect promotes a numeric Surface or Mix Shader input to
// emission. Express that conversion explicitly so the portable graph can
// keep its strict closure boundary.
fn emit_numeric(graph: &mut MaterialGraph) -> Option<()> {
    for i in 0..graph.links.len() {
        let link = &graph.links[i];
        let closure_input = if link.dst == 0 {
            matches!(link.inlet, "surface" | "volume")
        } else {
            graph.nodes[&link.dst].input_kind(link.inlet) == Some(LinkKind::Closure)
        };
        if !closure_input {
            continue;
        }
        let kind = graph.nodes[&link.src].output_kind(link.out)?;
        if kind == LinkKind::Closure {
            continue;
        }
        let id = graph.nodes.len() as u32 + 1;
        let mut params =
            BTreeMap::from([("strength", Value::F32(1.)), ("color", Value::F3([1.; 3]))]);
        let inlet = if kind == LinkKind::Float {
            "strength"
        } else {
            "color"
        };
        params.remove(inlet);
        graph.nodes.insert(
            id,
            Node {
                ty: "emission",
                params,
            },
        );
        graph.links.push(Link {
            src: link.src,
            out: link.out,
            dst: id,
            inlet,
        });
        graph.links[i].src = id;
        graph.links[i].out = "emission";
    }
    Some(())
}

/// Motion vectors sample the adjacent frames, independently of beauty shutter blur.
pub(crate) fn stage_vector_motion(
    file: &Blend<'_>, scene: &mut Scene, base: &Path, namespace: ba_scene_graph::Id,
) -> Result<()> {
    scene.render.shutter = [-1., 1.];
    scene.provenance.push_str("\nba-motion-vector-pass");
    scene.assets.0.retain(|_, bytes| !bytes.starts_with(b"BAMOT001"));
    motion_samples::import(file, scene, base, None, Some(namespace))
}

pub(super) fn settings(
    file: &Blend<'_>,
    scene: &mut Scene,
    dir: &Path,
    caches: Option<&std::collections::HashMap<u64, super::eval::cache_geometry::StagedCache>>,
) -> Result<()> {
    if !scene.provenance.contains("\ncycles-v1 ") {
        world_settings::apply(file, scene)?;
        light_settings::apply(file, scene);
        motion_samples::import(file, scene, dir, caches, None)?;
        hair_shape::stage(file, scene);
        shader_normals::stage(file, scene);
        world_view::stage(file, scene);
        linked_material::stage(file, scene, dir)?;
        linked_shading::stage(file, dir, scene);
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn graph(
    file: &Blend<'_>,
    tree: &NodeTree,
    scene: &mut Scene,
    dir: &Path,
    output_type: &str,
) -> Result<Option<MaterialGraph>> {
    graph_method(file, tree, scene, dir, output_type, "bump")
}

#[cfg(test)]
pub(super) fn graph_method(
    file: &Blend<'_>,
    tree: &NodeTree,
    scene: &mut Scene,
    dir: &Path,
    output_type: &str,
    displacement_method: &'static str,
) -> Result<Option<MaterialGraph>> {
    let context = match output_type {
        "ShaderNodeOutputMaterial" => format!("Material '{}'", tree.name),
        "ShaderNodeOutputWorld" => format!("World '{}'", tree.name),
        "ShaderNodeOutputLight" => format!("Light '{}'", tree.name),
        _ => format!("Shader '{}'", tree.name),
    };
    graph_with_context(
        file,
        tree,
        scene,
        dir,
        output_type,
        displacement_method,
        None,
        &context,
        &mut Vec::new(),
        Target::Cycles,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn graph_with_context(
    file: &Blend<'_>,
    tree: &NodeTree,
    scene: &mut Scene,
    dir: &Path,
    output_type: &str,
    displacement_method: &'static str,
    worlds: Option<&std::collections::HashMap<u64, glam::Mat4>>,
    context: &str,
    warnings: &mut Vec<String>,
    target: Target,
) -> Result<Option<MaterialGraph>> {
    if output_type == "ShaderNodeOutputWorld" && target == Target::Cycles {
        settings(file, scene, dir, None)?;
    }
    let Some(active) = output(tree, output_type, target) else {
        return Ok(None);
    };
    let mut libraries = linked_material::Sources::for_tree(file, dir, tree);
    let flat = libraries.flatten(file, tree, active.old);
    let no_libraries = linked_material::Sources::default();
    let tree = flat.as_ref().map_or(tree, |f| &f.tree);
    let structural = if shader_inline::needed(tree) {
        let local;
        let zones = if let Some(flat) = &flat { &flat.zone_inputs } else {
            local = groups::paired_inputs(file, tree);
            &local
        };
        let storage = |old| {
            let id = flat.as_ref().and_then(|f| f.original.get(&old)).copied().unwrap_or(old);
            let source = libraries.owner(id).map_or(file,|(source,_)| source);
            source.get(id)?.follow("storage")
        };
        Some(shader_inline::expand(tree, active.old, zones, &storage).with_context(|| format!("{context}: inlining shader"))?)
    } else {
        None
    };
    let tree = structural.as_ref().map_or(tree, |pass| &pass.tree);
    let source_id = |old| structural.as_ref().and_then(|pass| pass.original.get(&old)).copied().unwrap_or(old);
    let mut staged = Vec::new();
    let view = crate::dom::render::active_render_view(super::source_scene(file));
    let definition = |node: &BlenderNode, scene: &mut Scene| {
        let original;
        let mut owner = (file, dir, &libraries);
        let source_id = source_id(node.old);
        let authored_id = flat.as_ref().and_then(|f| f.original.get(&source_id)).copied().unwrap_or(source_id);
        if let Some((source, base)) = libraries.owner(source_id) {
            owner = (source, base, &no_libraries);
        }
        let node = if node.old == authored_id { node } else {
            original = BlenderNode { old: authored_id, ..node.clone() };
            &original
        };
        if let Some(definition) = super::freestyle_graph::attribute(node) {
            return Ok(Some(definition));
        }
        if node.idname == "ShaderNodeUVMap"
            && let Some(uv) = shader_attributes::named_uv(owner.0, node)
        {
            return Ok(Some(uv));
        }
        if node.idname == "ShaderNodeTexSky" {
            if output_type == "ShaderNodeOutputWorld" {
                return Ok(sky::environment(owner.0, node, scene));
            }
            return Ok(sky::material(owner.0, node));
        }
        if node.idname == "ShaderNodeOutputAOV" {
            return Ok(shader_attributes::aov_output(owner.0, node));
        }
        describe_with_sources(owner.0, node, scene, owner.1, owner.2, worlds, view, target)
    };
    let sources = Sources {
        target,
        nodes: tree.nodes.iter().map(|n| (n.old, n)).collect(),
        links: tree
            .links
            .iter()
            .filter(|l| !l.muted && l.flag & (1 << 1) != 0)
            .map(|l| ((l.to_node, l.to_socket), l))
            .collect(),
    };
    let Some(active) = output(tree, output_type, target) else {
        return Ok(None);
    };
    let root = |name: &str| active.input(name).and_then(|s| sources.upstream(active, s));
    let is_volume = |node: &BlenderNode| {
        matches!(
            node.idname.as_str(),
            "ShaderNodeVolumePrincipled" | "ShaderNodeVolumeAbsorption" | "ShaderNodeVolumeScatter" | "ShaderNodeVolumeCoefficients"
        )
    };
    let surface_root = root("Surface");
    let volume_root = root("Volume");
    let mut warned_nodes = std::collections::HashSet::new();
    if let Some((node, _)) = surface_root
        && is_volume(node)
    {
        warn_unsupported(
            warnings,
            &mut warned_nodes,
            context,
            node,
            &active.name,
            "Surface",
        );
    }
    let force_osl_runtime = std::env::var_os("BAKU_FORCE_OSL")
        .is_some_and(|v| v == "1" || v == "true" || v == "TRUE");
    let expand_script = |node: &BlenderNode,
                         graph: &mut MaterialGraph,
                         next_id: &mut u32,
                         staged: &mut Vec<(ba_scene_graph::H, Vec<u8>)>|
     -> Option<super::osl::LoweredScript> {
        let original;
        let mut owner = (file, dir);
        let source_id = source_id(node.old);
        let authored_id = flat.as_ref().and_then(|f| f.original.get(&source_id)).copied().unwrap_or(source_id);
        if let Some((source, base)) = libraries.owner(source_id) {
            owner = (source, base);
        }
        let target = if node.old == authored_id { node } else {
            original = BlenderNode { old: authored_id, ..node.clone() };
            &original
        };
        let linked: std::collections::HashSet<u64> = node
            .inputs
            .iter()
            .filter(|s| sources.upstream(node, s).is_some())
            .map(|s| s.old)
            .collect();
        let mut lowered = super::osl::lower_script_node(
            owner.0,
            target,
            owner.1,
            &linked,
            graph,
            next_id,
            force_osl_runtime,
        )?;
        if let Some(asset) = lowered.asset.take() {
            staged.push(asset);
        }
        Some(lowered)
    };
    let mut lower = |root: Option<(&BlenderNode, Option<&Socket>)>,
                     inlet: &'static str,
                     method: &'static str,
                     volume_context: bool|
     -> Result<Option<MaterialGraph>> {
        let Some((root, socket)) = root else {
            return Ok(None);
        };
        let target_socket = if volume_context {
            "Volume"
        } else if inlet == "displacement" {
            "Displacement"
        } else {
            "Surface"
        };
        let mut graph = MaterialGraph {
            nodes: BTreeMap::new(),
            links: Vec::new(),
        };
        let mut next_id = 1u32;
        // Keep definitions, not just node IDs: one node can feed several
        // distinct outputs to different sockets in the same DAG.
        let mut ids: HashMap<(u64, Option<&'static str>), usize> = HashMap::new();
        let mut pending: Vec<(u32, &BlenderNode, Definition)> = Vec::new();
        let mut script_outputs: HashMap<u64, HashMap<String, (u32, &'static str)>> = HashMap::new();
        let mut script_sinks: Vec<(&BlenderNode, u64, u32, &'static str, LinkKind)> = Vec::new();
        let mut used_script = false;

        let (root_src, root_out) = if let Some(socket) = socket.filter(|_| root.idname == "ShaderNodeScript") {
            let Some(lowered) = expand_script(root, &mut graph, &mut next_id, &mut staged) else {
                warn_unsupported(
                    warnings,
                    &mut warned_nodes,
                    context,
                    root,
                    &active.name,
                    target_socket,
                );
                return Ok(None);
            };
            used_script = true;
            for (sock_old, dst, dst_inlet, kind) in lowered.input_sinks {
                script_sinks.push((root, sock_old, dst, dst_inlet, kind));
            }
            let found = lowered
                .outputs
                .get(&socket.identifier)
                .or_else(|| lowered.outputs.get(&socket.name))
                .copied();
            script_outputs.insert(root.old, lowered.outputs);
            let Some(pair) = found else {
                let message = format!(
                    "{context}: shader node '{}' ({}) output '{}' connected to '{}.{}' could not be lowered and was skipped",
                    root.name, root.idname, socket.name, active.name, target_socket
                );
                if !warnings.contains(&message) {
                    warnings.push(message);
                }
                return Ok(None);
            };
            pair
        } else {
            let auxiliary = socket.and_then(|socket| shader_attributes::geometry_output(root, &socket.identifier));
            let def = if let Some(out) = auxiliary {
                Some(shader_attributes::geometry_attribute(out))
            } else {
                definition(root, scene)?
            };
            let Some(def) = def else {
                warn_unsupported(
                    warnings,
                    &mut warned_nodes,
                    context,
                    root,
                    &active.name,
                    target_socket,
                );
                return Ok(None);
            };
            let out = if let Some(socket) = socket {
                let Some(out) = def.outlet(root, socket) else {
                    let message = format!(
                        "{context}: shader node '{}' ({}) output '{}' connected to '{}.{}' could not be lowered and was skipped",
                        root.name, root.idname, socket.name, active.name, target_socket
                    );
                    if !warnings.contains(&message) {
                        warnings.push(message);
                    }
                    return Ok(None);
                };
                Some(out)
            } else {
                None
            };
            let id = next_id;
            next_id += 1;
            ids.insert((root.old, auxiliary), 0);
            pending.push((id, root, def));
            (id, out.unwrap_or_default())
        };
        if socket.is_some() {
            graph.links.push(Link { src: root_src, out: root_out, dst: 0, inlet });
        }

        let mut index = 0usize;
        let mut sink_index = 0usize;
        while index < pending.len() || sink_index < script_sinks.len() {
            while index < pending.len() {
                let (node_id, node, def) = &mut pending[index];
                let node_id = *node_id;
                let node = *node;
                let inputs = std::mem::take(&mut def.inputs);
                let mut record = Node {
                    ty: def.node.ty,
                    params: std::mem::take(&mut def.node.params),
                };
                for (port, inlet) in inputs {
                    let Some(input) = port.resolve(&node.inputs).filter(|s| s.flag & (1 << 3) == 0) else {
                        continue;
                    };
                    let Some(kind) = record.input_kind(inlet) else {
                        continue;
                    };
                    if let Some(value) = default_value(node, record.ty, inlet, input, kind) {
                        record.params.insert(inlet, value);
                    }
                    let Some((source, socket)) = sources.upstream(node, input) else {
                        continue;
                    };
                    if is_volume(source) && !volume_context {
                        // A volume closure is not a surface or a numeric value.
                        continue;
                    }
                    // Fold simple constants, but let Cycles perform all changing
                    // or colour-space-dependent conversions via ShaderGraph::connect.
                    let color = matches!(kind, LinkKind::Color | LinkKind::Vector);
                    let value = match source.idname.as_str() {
                        "NodeReroute" | "ShaderNodeValue" => numeric(socket, kind),
                        "ShaderNodeRGB"
                            if color || matches!(socket.default, SocketValue::Vector(_)) =>
                        {
                            numeric(socket, kind)
                        }
                        "ShaderNodeMix" | "ShaderNodeMixRGB"
                            if !matches!(kind, LinkKind::Closure | LinkKind::Integer)
                                && flat.is_none()
                                && !source
                                    .inputs
                                    .iter()
                                    .any(|s| sources.links.contains_key(&(source.old, s.old))) =>
                        {
                            source.mix().and_then(|m| mix_value(m, color))
                        }
                        _ => None,
                    };
                    if let Some(value) = value {
                        record.params.insert(inlet, value);
                        continue;
                    }
                    let (src, out) = if source.idname == "ShaderNodeScript" {
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            script_outputs.entry(source.old)
                        {
                            let Some(lowered) =
                                expand_script(source, &mut graph, &mut next_id, &mut staged)
                            else {
                                warn_unsupported(
                                    warnings,
                                    &mut warned_nodes,
                                    context,
                                    source,
                                    &node.name,
                                    &input.name,
                                );
                                continue;
                            };
                            used_script = true;
                            for (sock_old, dst, dst_inlet, skind) in lowered.input_sinks {
                                script_sinks.push((source, sock_old, dst, dst_inlet, skind));
                            }
                            entry.insert(lowered.outputs);
                        }
                        let outs = &script_outputs[&source.old];
                        let Some(&pair) = outs
                            .get(&socket.identifier)
                            .or_else(|| outs.get(&socket.name))
                        else {
                            let message = format!(
                                "{context}: shader node '{}' ({}) output '{}' connected to '{}.{}' could not be lowered and was skipped",
                                source.name, source.idname, socket.name, node.name, input.name
                            );
                            if !warnings.contains(&message) {
                                warnings.push(message);
                            }
                            continue;
                        };
                        pair
                    } else {
                        let auxiliary =
                            shader_attributes::geometry_output(source, &socket.identifier);
                        if let Some(&pidx) = ids.get(&(source.old, auxiliary)) {
                            let (src_id, _, ref pdef) = pending[pidx];
                            let Some(out) = pdef.outlet(source, socket) else {
                                continue;
                            };
                            (src_id, out)
                        } else {
                            let definition = if let Some(out) = auxiliary {
                                Some(shader_attributes::geometry_attribute(out))
                            } else {
                                definition(source, scene)?
                            };
                            let Some(def) = definition else {
                                warn_unsupported(
                                    warnings,
                                    &mut warned_nodes,
                                    context,
                                    source,
                                    &node.name,
                                    &input.name,
                                );
                                continue;
                            };
                            let Some(out) = def.outlet(source, socket) else {
                                let message = format!(
                                    "{context}: shader node '{}' ({}) output '{}' connected to '{}.{}' could not be lowered and was skipped",
                                    source.name, source.idname, socket.name, node.name, input.name
                                );
                                if !warnings.contains(&message) {
                                    warnings.push(message);
                                }
                                continue;
                            };
                            let src = next_id;
                            next_id += 1;
                            let pidx = pending.len();
                            pending.push((src, source, def));
                            ids.insert((source.old, auxiliary), pidx);
                            (src, out)
                        }
                    };
                    record.params.remove(inlet);
                    graph.links.push(Link {
                        src,
                        out,
                        dst: node_id,
                        inlet,
                    });
                }
                graph.nodes.insert(node_id, record);
                index += 1;
            }
            while sink_index < script_sinks.len() {
                let (snode, sock_old, dst_id, dst_inlet, kind) = script_sinks[sink_index];
                sink_index += 1;
                let Some(input) = snode.inputs.iter().find(|s| s.old == sock_old) else {
                    continue;
                };
                let Some((source, socket)) = sources.upstream(snode, input) else {
                    continue;
                };
                if is_volume(source) && !volume_context {
                    continue;
                }
                let color = matches!(kind, LinkKind::Color | LinkKind::Vector);
                let folded = match source.idname.as_str() {
                    "NodeReroute" | "ShaderNodeValue" => numeric(socket, kind),
                    "ShaderNodeRGB"
                        if color || matches!(socket.default, SocketValue::Vector(_)) =>
                    {
                        numeric(socket, kind)
                    }
                    _ => None,
                };
                if let Some(value) = folded {
                    if let Some(dst_node) = graph.nodes.get_mut(&dst_id) {
                        dst_node.params.insert(dst_inlet, value);
                    }
                    continue;
                }
                let (src, out) = if source.idname == "ShaderNodeScript" {
                    if let std::collections::hash_map::Entry::Vacant(entry) =
                        script_outputs.entry(source.old)
                    {
                        let Some(lowered) =
                            expand_script(source, &mut graph, &mut next_id, &mut staged)
                        else {
                            warn_unsupported(
                                warnings,
                                &mut warned_nodes,
                                context,
                                source,
                                &snode.name,
                                &input.name,
                            );
                            continue;
                        };
                        used_script = true;
                        for (so, d, di, sk) in lowered.input_sinks {
                            script_sinks.push((source, so, d, di, sk));
                        }
                        entry.insert(lowered.outputs);
                    }
                    let outs = &script_outputs[&source.old];
                    let Some(&pair) = outs
                        .get(&socket.identifier)
                        .or_else(|| outs.get(&socket.name))
                    else {
                        continue;
                    };
                    pair
                } else {
                    let auxiliary =
                        shader_attributes::geometry_output(source, &socket.identifier);
                    if let Some(&pidx) = ids.get(&(source.old, auxiliary)) {
                        let (src_id, _, ref pdef) = pending[pidx];
                        let Some(out) = pdef.outlet(source, socket) else {
                            continue;
                        };
                        (src_id, out)
                    } else {
                        let definition = if let Some(out) = auxiliary {
                            Some(shader_attributes::geometry_attribute(out))
                        } else {
                            definition(source, scene)?
                        };
                        let Some(def) = definition else {
                            warn_unsupported(
                                warnings,
                                &mut warned_nodes,
                                context,
                                source,
                                &snode.name,
                                &input.name,
                            );
                            continue;
                        };
                        let Some(out) = def.outlet(source, socket) else {
                            continue;
                        };
                        let src = next_id;
                        next_id += 1;
                        let pidx = pending.len();
                        pending.push((src, source, def));
                        ids.insert((source.old, auxiliary), pidx);
                        (src, out)
                    }
                };
                if let Some(dst_node) = graph.nodes.get_mut(&dst_id) {
                    dst_node.params.remove(dst_inlet);
                }
                graph.links.push(Link {
                    src,
                    out,
                    dst: dst_id,
                    inlet: dst_inlet,
                });
            }
        }
        if inlet == "displacement" && method != "bump" {
            let root_ty = graph.nodes.get(&root_src).map(|n| n.ty).unwrap_or("");
            if matches!(root_ty, "displacement" | "vector_displacement") {
                graph
                    .nodes
                    .get_mut(&root_src)
                    .unwrap()
                    .params
                    .insert("displacement_method", Value::Enum(method.to_owned()));
            } else {
                let id = graph.nodes.len() as u32 + 1;
                graph.nodes.insert(
                    id,
                    Node {
                        ty: "vector_displacement",
                        params: BTreeMap::from([
                            ("displacement_method", Value::Enum(method.to_owned())),
                            ("midlevel", Value::F32(0.)),
                            ("scale", Value::F32(1.)),
                            ("space", Value::Enum("world".into())),
                        ]),
                    },
                );
                let out = graph
                    .links
                    .iter()
                    .find(|l| l.dst == 0 && l.inlet == "displacement")
                    .context("missing displacement output link")?
                    .out;
                graph.links.push(Link {
                    src: root_src,
                    out,
                    dst: id,
                    inlet: "vector",
                });
                let link = graph
                    .links
                    .iter_mut()
                    .find(|l| l.dst == 0 && l.inlet == "displacement")
                    .context("missing displacement output link")?;
                link.src = id;
                link.out = "displacement";
            }
        }
        for (node_id, _, def) in &mut pending {
            let node_id = *node_id;
            if let Some(bytes) = def.curve.take() {
                let hash = ba_scene_graph::wire::slab_hash(13, 1, 1, bytes.len() as u64, &bytes);
                staged.push((hash, bytes));
                let marker = graph.nodes.len() as u32 + 1;
                graph.nodes.insert(
                    marker,
                    texture_definition(true, hash, "Linear", None, None).node,
                );
                graph.links.push(Link {
                    src: marker,
                    out: if def.node.ty == "mix_float" {
                        "alpha"
                    } else {
                        "color"
                    },
                    dst: node_id,
                    inlet: "b",
                });
            }
            if let Some(mut bytes) = def.closure.take() {
                if matches!(bytes[8], 1..=3)
                    && output_type == "ShaderNodeOutputMaterial"
                    && file.ids("VO").next().is_some()
                {
                    let binding = volume_grid::binding(scene, tree.old);
                    bytes[..8].copy_from_slice(b"BACL0002");
                    bytes.extend(binding);
                }
                let Some(hash) = shader_closure::attach(&mut graph, node_id, &mut bytes) else {
                    return Ok(None);
                };
                staged.push((hash, bytes));
            }
        }
        if used_script {
            super::osl::prune_and_compact(&mut graph);
        }
        // A malformed material must not prevent other objects from importing.
        // The encoder checks exact socket tags, reachability, cycles and the
        // worker's bounded bump-refinement budget before publication.
        Ok((emit_numeric(&mut graph).is_some() && graph.encode().is_ok()).then_some(graph))
    };
    let surface = lower(
        surface_root.filter(|(node, _)| !is_volume(node)).map(|(node, socket)| (node, Some(socket))),
        "surface",
        "bump",
        false,
    )?;
    let volume = lower(volume_root.map(|(node, socket)| (node, Some(socket))), "volume", "bump", true)?;
    let displacement = if output_type == "ShaderNodeOutputMaterial" {
        lower(
            root("Displacement").map(|(node, socket)| (node, Some(socket))),
            "displacement",
            displacement_method,
            false,
        )?
    } else {
        None
    };
    let mut result = match (surface, volume) {
        (Some(mut surface), Some(volume)) => {
            shader_closure::extend(&mut surface, volume).context("shader node ID overflow")?;
            surface
        }
        (Some(graph), None) | (None, Some(graph)) => graph,
        (None, None)
            if output_type == "ShaderNodeOutputMaterial"
                && root("Surface").is_none()
                && root("Volume").is_some() =>
        {
            MaterialGraph {
                nodes: BTreeMap::from([(
                    1,
                    Node {
                        ty: "transparent_bsdf",
                        params: BTreeMap::from([("color", Value::F3([1.; 3]))]),
                    },
                )]),
                links: vec![Link {
                    src: 1,
                    out: "BSDF",
                    dst: 0,
                    inlet: "surface",
                }],
            }
        }
        // Cycles compiles an output without a Surface or Volume link to a
        // shader with no closure. A zero emission folds to the same graph.
        (None, None)
            if output_type == "ShaderNodeOutputMaterial"
                && root("Surface").is_none()
                && root("Volume").is_none() =>
        {
            unlit()
        }
        _ => return Ok(None),
    };
    if let Some(displacement) = displacement {
        let mut candidate = result.clone();
        if shader_closure::extend(&mut candidate, displacement).is_some() && candidate.encode().is_ok() {
            result = candidate;
        }
    }
    if output_type == "ShaderNodeOutputMaterial" {
        for sink in tree.nodes.iter().filter(|n| n.idname == "ShaderNodeOutputAOV" && n.flag & (1 << 9) == 0) {
            let Some(mut graph) = lower(Some((sink, None)), "aov", "bump", false)? else {
                continue;
            };
            let offset = result.nodes.last_key_value().map_or(0, |(&id, _)| id);
            result.nodes.extend(std::mem::take(&mut graph.nodes).into_iter().map(|(id, node)| (id + offset, node)));
            result.links.extend(graph.links.into_iter().map(|mut link| {
                link.src += offset;
                link.dst += offset;
                link
            }));
        }
    }
    // Only commit procedural assets reachable from the final validated DAG.
    for (hash, bytes) in staged {
        if result
            .nodes
            .values()
            .any(|n| n.params.get("filename") == Some(&Value::Asset(hash)))
        {
            scene
                .assets
                .0
                .entry(hash[..16].try_into().unwrap())
                .or_insert(bytes.into());
        }
    }
    Ok(Some(result))
}

#[cfg(test)]
pub(super) fn light_graph(
    file: &Blend<'_>,
    tree: &NodeTree,
    scene: &mut Scene,
    dir: &Path,
) -> Result<Option<MaterialGraph>> {
    light_graph_with_warnings(file, tree, scene, dir, &mut Vec::new())
}

pub(super) fn light_graph_with_warnings(
    file: &Blend<'_>,
    tree: &NodeTree,
    scene: &mut Scene,
    dir: &Path,
    warnings: &mut Vec<String>,
) -> Result<Option<MaterialGraph>> {
    if !scene.provenance.contains("\ncycles-v1 ") {
        settings(file, scene, dir, None)?;
    }
    let context = format!("Light '{}'", tree.name);
    graph_with_context(
        file,
        tree,
        scene,
        dir,
        "ShaderNodeOutputLight",
        "bump",
        None,
        &context,
        warnings,
        Target::Cycles,
    )
}

fn unlit() -> MaterialGraph {
    MaterialGraph {
        nodes: BTreeMap::from([(
            1,
            Node {
                ty: "emission",
                params: BTreeMap::from([
                    ("color", Value::F3([0.; 3])),
                    ("strength", Value::F32(0.)),
                ]),
            },
        )]),
        links: vec![Link {
            src: 1,
            out: "emission",
            dst: 0,
            inlet: "surface",
        }],
    }
}

pub(super) fn material_with_context(
    blend: &Blend<'_>,
    m: &Material,
    scene: &mut Scene,
    base: &Path,
    worlds: Option<&std::collections::HashMap<u64, glam::Mat4>>,
    defer_stage: bool,
    warnings: &mut Vec<String>,
) -> Result<MaterialGraph> {
    // Files without a world node tree still have saved scene settings.
    if scene.materials.is_empty() {
        settings(blend, scene, base, None)?;
    }
    material_graph_with_context(blend, m, scene, base, worlds, defer_stage, warnings)
}

pub(super) fn lower(
    blend: &Blend<'_>,
    m: &Material,
    scene: &mut Scene,
    base: &Path,
) -> Result<MaterialGraph> {
    material_with_context(blend, m, scene, base, None, false, &mut Vec::new())
}

fn displacement_method(blend: &Blend<'_>, m: &Material) -> &'static str {
    let value = || -> Option<i64> {
        let id = blend.get(m.old)?;
        if let Some(field) = id.field("displacement_method") {
            return Some(field.int(""));
        }
        for key in ["id.system_properties", "id.properties"] {
            let Some(root) = id
                .follow(key)
                .filter(|v| v.ty() == "IDProperty" && v.int("type") == 6)
            else {
                continue;
            };
            let Some(group) = root.list("data.group").find(|p| {
                p.ty() == "IDProperty" && p.int("type") == 6 && p.string("name") == "cycles"
            }) else {
                continue;
            };
            if let Some(prop) = group
                .list("data.group")
                .find(|p| p.ty() == "IDProperty" && p.string("name") == "displacement_method")
            {
                return Some(prop.int("data.val"));
            }
        }
        Some(0)
    };
    match value().unwrap_or(0) {
        1 => "true",
        2 => "both",
        _ => "bump",
    }
}

pub fn material_graph(
    blend: &Blend<'_>,
    m: &Material,
    scene: &mut Scene,
    base: &Path,
) -> Result<MaterialGraph> {
    material_graph_with_context(blend, m, scene, base, None, false, &mut Vec::new())
}

pub(super) fn material_graph_with_context(
    blend: &Blend<'_>,
    m: &Material,
    scene: &mut Scene,
    base: &Path,
    worlds: Option<&std::collections::HashMap<u64, glam::Mat4>>,
    defer_stage: bool,
    warnings: &mut Vec<String>,
) -> Result<MaterialGraph> {
    // Before 5.0.81 Use Nodes could be off; versioning then replaces the
    // active output, so an unlinked one says nothing about the material.
    let versioned = m.use_nodes
        || (
            blend.header().version,
            blend.ids("GLOB").next().map_or(0, |v| v.int("subversion")),
        ) >= (500, 81);
    if let Some(tree) = m.node_tree()
        && let Some(mut graph) = {
            let context = format!("Material '{}'", m.name);
            graph_with_context(
                blend,
                tree,
                scene,
                base,
                "ShaderNodeOutputMaterial",
                displacement_method(blend, m),
                worlds,
                &context,
                warnings,
                Target::Cycles,
            )?
        }
        && (versioned || graph != unlit())
    {
        if !defer_stage {
            shader_attributes::stage(blend, m, &mut graph, scene);
        }
        if graph.nodes.values().any(|node| {
            let Some(Value::Asset(h)) = node.params.get("filename") else {
                return false;
            };
            scene
                .assets
                .0
                .get(&<[u8; 16]>::try_from(&h[..16]).unwrap())
                .is_some_and(|bytes| bytes.starts_with(b"BACL0002"))
        }) {
            let binding = volume_grid::binding(scene, tree.old);
            volume_grid::import(blend, m, scene, base, binding)?;
        }
        return Ok(graph);
    }
    let [r, g, b, _] = m.base_color;
    let mut graph = MaterialGraph::principled([r, g, b]);
    let params = &mut graph.nodes.get_mut(&1).unwrap().params;
    params.insert("metallic", Value::F32(m.metallic));
    params.insert("roughness", Value::F32(m.roughness));
    Ok(graph)
}
/// Add a homogeneous medium to a compact surface, using the same closure
/// adapter as imported Principled Volume nodes. Coefficients are per metre.
pub fn add_medium(
    graph: &mut MaterialGraph,
    assets: &mut ba_scene_graph::AssetIndex,
    absorption: [f32; 3],
    scatter: [f32; 3],
    anisotropy: f32,
) -> Result<()> {
    let density = (0..3)
        .map(|i| scatter[i] + absorption[i])
        .fold(0f32, f32::max);
    if density == 0. {
        return Ok(());
    }
    let color = scatter.map(|s| s / density);
    let tint = std::array::from_fn::<_, 3, _>(|i| {
        let rest = density - scatter[i];
        if rest > 0. {
            (1. - (absorption[i] / rest).min(1.)).powi(2)
        } else {
            1.
        }
    });
    let volume = medium(assets, color, tint, density, anisotropy, None)?;
    shader_closure::add_volume(graph, volume).context("shader node ID overflow")?;
    Ok(())
}

/// Bind a world-space OpenVDB density grid to its own volume-only shader.
pub fn add_smoke(
    scene: &mut Scene,
    id: ba_scene_graph::Id,
    name: &str,
    bytes: Vec<u8>,
    color: [f32; 3],
    density: f32,
    anisotropy: f32,
) -> Result<()> {
    add_smoke_ex(
        scene, id, name, bytes, color, density, anisotropy, 0.0, [1.0; 3], 0.0, [1.0; 3], 1000.0,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn add_smoke_ex(
    scene: &mut Scene,
    id: ba_scene_graph::Id,
    name: &str,
    bytes: Vec<u8>,
    color: [f32; 3],
    density: f32,
    anisotropy: f32,
    emission_strength: f32,
    emission_color: [f32; 3],
    blackbody_intensity: f32,
    blackbody_tint: [f32; 3],
    temperature: f32,
) -> Result<()> {
    let key = generated_volume_material(scene,id,color,density,anisotropy,emission_strength,
        emission_color,blackbody_intensity,blackbody_tint,temperature)?;
    scene.assets.0.insert(id,volume_grid::generated(bytes,name,key)?.into());
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn generated_volume_material(
    scene: &mut Scene,
    id: ba_scene_graph::Id,
    color: [f32;3],
    density: f32,
    anisotropy: f32,
    emission_strength: f32,
    emission_color: [f32;3],
    blackbody_intensity: f32,
    blackbody_tint: [f32;3],
    temperature: f32,
) -> Result<ba_scene_graph::H> {
    let key = volume_grid::binding(scene, u64::from_le_bytes(id[8..].try_into().unwrap()));
    let mut bbytes = b"BACL0002".to_vec();
    bbytes.extend(3u32.to_le_bytes());
    for x in color
        .into_iter()
        .chain([
            anisotropy,
            emission_strength,
            blackbody_intensity,
            temperature,
        ])
        .chain([0.0f32; 3])
        .chain(emission_color)
        .chain(blackbody_tint)
    {
        bbytes.extend(super::geometry::color_bytes(x));
    }
    bbytes.extend(7u32.to_le_bytes());
    bbytes.extend(b"density");
    bbytes.extend(0u32.to_le_bytes());
    bbytes.extend(11u32.to_le_bytes());
    bbytes.extend(b"temperature");
    bbytes.extend(key);
    let mut volume = MaterialGraph {
        nodes: BTreeMap::new(),
        links: Vec::new(),
    };
    volume.nodes.insert(
        1,
        Node {
            ty: "emission",
            params: BTreeMap::from([("strength", Value::F32(density))]),
        },
    );
    volume.links.push(ba_scene_graph::shader::Link {
        src: 1,
        out: "emission",
        dst: 0,
        inlet: "surface",
    });
    shader_closure::attach(&mut volume, 1, &mut bbytes)
        .ok_or_else(|| anyhow::anyhow!("invalid smoke/fire volume medium"))?;
    scene.assets.intern_encoded(vec![bbytes.into()])?;
    scene.materials.insert(id,volume);
    Ok(key)
}

fn medium(
    assets: &mut ba_scene_graph::AssetIndex,
    color: [f32; 3],
    tint: [f32; 3],
    density: f32,
    anisotropy: f32,
    binding: Option<ba_scene_graph::H>,
) -> Result<MaterialGraph> {
    let mut bytes = b"BACL0001".to_vec();
    bytes.extend(3u32.to_le_bytes());
    for x in color
        .into_iter()
        .chain([anisotropy, 0., 0., 1000.])
        .chain(tint)
        .chain([1.; 6])
    {
        bytes.extend(super::geometry::color_bytes(x));
    }
    if let Some(key) = binding {
        bytes[..8].copy_from_slice(b"BACL0002");
        bytes.extend(7u32.to_le_bytes());
        bytes.extend(b"density");
        bytes.extend([0u8; 8]);
        bytes.extend(key);
    } else {
        bytes.extend([0u8; 12]);
    }
    let mut volume = MaterialGraph {
        nodes: BTreeMap::new(),
        links: Vec::new(),
    };
    volume.nodes.insert(
        1,
        Node {
            ty: "emission",
            params: BTreeMap::from([("strength", Value::F32(density))]),
        },
    );
    volume.links.push(ba_scene_graph::shader::Link {
        src: 1,
        out: "emission",
        dst: 0,
        inlet: "volume",
    });
    shader_closure::attach(&mut volume, 1, &mut bytes)
        .ok_or_else(|| anyhow::anyhow!("invalid medium"))?;
    assets.intern_encoded(vec![bytes.into()])?;
    Ok(volume)
}

pub(super) fn world(w: &ba_blend::scene::World, scene: &mut Scene) -> Result<()> {
    scene.world.shader = scene.resources.material(&MaterialGraph {
        nodes: BTreeMap::from([(
            1,
            Node {
                ty: "background_shader",
                params: BTreeMap::from([
                    ("color", Value::F3(w.color)),
                    ("strength", Value::F32(1.)),
                ]),
            },
        )]),
        links: vec![Link {
            src: 1,
            out: "background",
            dst: 0,
            inlet: "surface",
        }],
    })?;
    Ok(())
}

pub(super) fn world_with_warnings(
    blend: &Blend<'_>,
    w: &ba_blend::scene::World,
    scene: &mut Scene,
    base: &Path,
    warnings: &mut Vec<String>,
) -> Result<()> {
    if let Some(tree_val) = blend
        .get(w.old)
        .and_then(|world| world.follow("nodetree"))
        .filter(|tree| tree.ty() == "bNodeTree")
    {
        let mut tree = NodeTree::from_value(tree_val);
        let frame = scene.frame as f32 + scene.subframe;
        super::animation::sample_node_tree(blend, tree_val, frame, &mut tree);
        let context = format!("World '{}'", w.name);
        if let Some(graph) = graph_with_context(
            blend,
            &tree,
            scene,
            base,
            "ShaderNodeOutputWorld",
            "bump",
            None,
            &context,
            warnings,
            Target::Cycles,
        )? {
            scene.world.shader = scene.resources.material(&graph)?;
            return Ok(());
        }
    }
    world(w, scene)
}

pub(super) fn fresh(name: String, graph: &MaterialGraph) -> Result<Shader> {
    let bsdf = graph
        .nodes
        .values()
        .find(|n| n.ty == "principled_bsdf")
        .context("expected principled material")?;
    let mut shader = Shader {
        name,
        bump_strength: 0.,
        ..Shader::default()
    };
    if let Some(Value::F3([r, g, b])) = bsdf.params.get("base_color") {
        shader.base_color = [*r, *g, *b, 1.];
    }
    for node in graph.nodes.values() {
        for (inlet, value) in &node.params {
            if let Value::F32(v) = value {
                match (node.ty, *inlet) {
                    ("principled_bsdf", "roughness") => shader.roughness = *v,
                    ("principled_bsdf", "metallic") => shader.metallic = *v,
                    ("principled_bsdf", "alpha") => shader.base_color[3] = *v,
                    ("noise_texture", "scale") => shader.noise_scale = *v,
                    ("bump", "strength") => shader.bump_strength = *v,
                    _ => (),
                }
            }
        }
    }
    Ok(shader)
}

pub(super) fn patch(
    blend: &mut Blend<'_>,
    old: u64,
    before: &MaterialGraph,
    after: &MaterialGraph,
) -> Result<()> {
    ensure!(
        before.links == after.links && before.nodes.keys().eq(after.nodes.keys()),
        "changing shader links requires a fresh export"
    );
    for (&id, node) in &after.nodes {
        let prior = &before.nodes[&id];
        ensure!(
            node.ty == prior.ty && node.params.keys().eq(prior.params.keys()),
            "changing node types requires a fresh export"
        );
        for (&name, value) in &node.params {
            if value == &prior.params[name] {
                continue;
            }
            let material = blend.get(old).context("missing material")?;
            let alpha = material.float("a");
            let Some(tree) = material.follow("nodetree") else {
                if let ("base_color", Value::F3([r, g, b])) = (name, value) {
                    blend.set_base_color(old, [*r, *g, *b, alpha])?;
                    continue;
                }
                anyhow::bail!("missing node tree");
            };
            // Inlined nodes have instance-local IDs. Searching the outer
            // tree by node type could otherwise hit an unrelated namesake.
            ensure!(
                !tree
                    .list("nodes")
                    .any(|n| n.string("idname") == "ShaderNodeGroup"),
                "editing a group-derived graph requires a fresh export"
            );
            let (node_type, socket) = match (node.ty, name) {
                ("principled_bsdf", _) => (
                    "ShaderNodeBsdfPrincipled",
                    BSDF_INPUTS
                        .iter()
                        .find_map(|&(s, i)| (i == name).then_some(s))
                        .context("unsupported material edit")?,
                ),
                ("noise_texture", "scale") => ("ShaderNodeTexNoise", "Scale"),
                ("noise_texture", "detail") => ("ShaderNodeTexNoise", "Detail"),
                ("noise_texture", "roughness") => ("ShaderNodeTexNoise", "Roughness"),
                ("bump", "strength") => ("ShaderNodeBump", "Strength"),
                ("bump", "height") => ("ShaderNodeBump", "Height"),
                _ => anyhow::bail!("unsupported {} socket edit: {name}", node.ty),
            };
            let mut candidates = tree
                .list("nodes")
                .filter(|n| n.string("idname") == node_type);
            let target_node = candidates.next().context("missing shader node")?;
            ensure!(
                candidates.next().is_none(),
                "ambiguous shader node {node_type}"
            );
            drop(candidates);
            let socket = target_node
                .list("inputs")
                .find(|s| s.string("name") == socket)
                .context("missing socket")?;
            ensure!(
                !tree.list("links").any(|l| l.ptr("tosock") == socket.old()),
                "editing a linked shader input requires a fresh export"
            );
            if let ("base_color", Value::F3([r, g, b])) = (name, value) {
                blend.set_base_color(old, [*r, *g, *b, alpha])?;
                continue;
            }
            let target = socket
                .follow("default_value")
                .context("missing socket data")?;
            let field = target.field("value").context("missing socket value")?;
            let data: &[f32] = match value {
                Value::F32(v) => std::slice::from_ref(v),
                Value::F3(c) => c,
                _ => anyhow::bail!("unsupported edit"),
            };
            ensure!(
                field.bytes().len() >= std::mem::size_of_val(data),
                "invalid socket layout"
            );
            blend.patch_in(old, target.old(), field.offset(), data)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{Kind, NativeEngine};
    use serde_json::json;

    #[test]
    fn authored_dot_product_value_and_greater_than_threshold_survive_shader_lowering() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let material = engine.create(Kind::Material, "Operations")?;
        engine.enable_nodes(material)?;
        let tree = engine.node_tree(material)?.unwrap();
        let dot = engine.create_node_at(tree, "ShaderNodeVectorMath", "Dot", [0., 0.])?;
        let compare = engine.create_node_at(tree, "ShaderNodeMath", "Compare", [0., 0.])?;
        let emission = engine.create_node_at(tree, "ShaderNodeEmission", "Emit", [0., 0.])?;
        for node in [dot, compare, emission] {
            engine.populate_stock_node_sockets(tree, node)?;
        }
        let output = engine.nodes(tree)?.iter().copied().find(|&node| {
            engine.value(node).unwrap().string("idname") == "ShaderNodeOutputMaterial"
        }).unwrap();

        engine.set_json(dot, "operation", json!("DOT_PRODUCT"))?;
        engine.set_socket_vector(engine.inputs(dot)?[0], [0.2, 0.3, 0.4])?;
        engine.set_socket_vector(engine.inputs(dot)?[1], [0.5, 0.25, -0.25])?;
        let dot_value = engine.outputs(dot)?[1];
        assert_eq!(engine.get_json(dot_value, "enabled")?, json!(true));
        assert_eq!(engine.get_json(engine.outputs(dot)?[0], "enabled")?, json!(false));

        let threshold = engine.inputs(compare)?[1];
        engine.set_json(compare, "operation", json!("ABSOLUTE"))?;
        assert_eq!(engine.get_json(threshold, "enabled")?, json!(false));
        engine.set_json(compare, "operation", json!("GREATER_THAN"))?;
        engine.set_socket_float(threshold, 0.05)?;
        engine.create_link(tree, dot, dot_value, compare, engine.inputs(compare)?[0])?;
        engine.create_link(tree, compare, engine.outputs(compare)?[0], emission, engine.inputs(emission)?[0])?;
        engine.create_link(tree, emission, engine.outputs(emission)?[0], output, engine.inputs(output)?[0])?;

        let file = engine.document();
        let material = file.materials().find(|material| material.name == "Operations").unwrap();
        let graph = lower(file, &material, &mut Scene::default(), Path::new("."))?;
        let (dot, node) = graph.nodes.iter().find(|(_, node)| node.ty == "vector_math").unwrap();
        assert_eq!(node.params["math_type"], Value::Enum("dot_product".into()));
        let (compare, node) = graph.nodes.iter().find(|(_, node)| node.ty == "math").unwrap();
        assert_eq!(node.params["math_type"], Value::Enum("greater_than".into()));
        assert_eq!(node.params["value2"], Value::F32(0.05));
        assert!(graph.links.iter().any(|link| link.src == *dot && link.out == "value"
            && link.dst == *compare && link.inlet == "value1"));
        Ok(())
    }

    #[test]
    fn sidecar_never_patches_a_folded_link_or_an_outer_namesake() -> Result<()> {
        let mut file = Blend::parse(include_bytes!("../../tests/fixtures/eval/eval.blend"))?;
        let mut scene = Scene::default();
        let original = blake3::hash(file.as_bytes());
        for (name, roughness) in [("BumpMat", 0.25), ("Grouped", 0.375)] {
            let m = file.materials().find(|m| m.name == name).unwrap();
            let graph = lower(&file, &m, &mut scene, Path::new("."))?;
            graph.encode()?;
            assert_eq!(graph.nodes[&1].params["roughness"], Value::F32(roughness));
            if name == "Grouped" {
                assert_eq!(graph.nodes[&1].params["base_color"], Value::F3([1.; 3]));
            }
            let mut edited = graph.clone();
            edited
                .nodes
                .get_mut(&1)
                .unwrap()
                .params
                .insert("roughness", Value::F32(0.875));
            assert!(patch(&mut file, m.old, &graph, &edited).is_err());
            assert_eq!(original, blake3::hash(file.as_bytes()));
        }
        let m = file
            .materials()
            .find(|m| m.name == "ImplicitEmission")
            .unwrap();
        let graph = lower(&file, &m, &mut scene, Path::new("."))?;
        graph.encode()?;
        let output = graph.links.iter().find(|link| link.dst == 0).unwrap();
        assert_eq!(graph.nodes[&output.src].ty, "emission");
        assert!(
            graph
                .links
                .iter()
                .any(|l| l.dst == output.src && l.inlet == "color")
        );
        Ok(())
    }
}

#[cfg(all(test, feature = "standalone-mbt"))]
#[path = "../../../../tear/tests/pbt_parity_track5b.rs"]
mod pbt_parity_track5b;

#[cfg(all(test, feature = "standalone-mbt"))]
#[path = "../../../../tear/tests/pbt_parity_track6b.rs"]
mod pbt_parity_track6b;

#[cfg(all(test, feature = "standalone-mbt"))]
#[path = "../../../../tear/tests/pbt_parity_track7b.rs"]
mod pbt_parity_track7b;

//! What `PrincipledBSDFWrapper` reads of a material's node tree.

use ba_core::dom::{Handle, NativeEngine, Result};
use std::collections::HashMap;

/// An image texture linked into one input.
pub(super) struct Texture {
    pub image: Handle,
    pub translation: [f32; 3],
    pub rotation: [f32; 3],
    pub scale: [f32; 3],
    /// The output socket feeding the texture coordinates, `UV` when unlinked.
    pub texcoords: String,
    pub projection: String,
    pub extension: String,
}

pub(super) struct Principled {
    pub base_color: [f32; 3],
    pub emission_color: [f32; 3],
    pub emission_strength: f32,
    pub alpha: f32,
    pub specular: f32,
    pub roughness: f32,
    pub metallic: f32,
    pub normalmap_strength: f32,
    /// `(wrapper property, FBX material property, texture)`, in Blender's order.
    pub textures: Vec<(&'static str, &'static str, Texture)>,
}

/// `PRINCIPLED_TEXTURE_SOCKETS_TO_FBX` with each wrapper property's input.
const SOCKETS: [(&str, &str, &str); 9] = [
    ("base_color_texture", "DiffuseColor", "Base Color"),
    ("alpha_texture", "TransparencyFactor", "Alpha"),
    ("emission_strength_texture", "EmissiveFactor", "Emission Strength"),
    ("emission_color_texture", "EmissiveColor", "Emission Color"),
    ("normalmap_texture", "NormalMap", "Color"),
    ("specular_texture", "SpecularFactor", "Specular IOR Level"),
    ("roughness_texture", "Shininess", "Roughness"),
    ("roughness_texture", "ShininessExponent", "Roughness"),
    ("metallic_texture", "ReflectionFactor", "Metallic"),
];

struct Tree<'a> {
    engine: &'a NativeEngine,
    nodes: HashMap<u64, Handle>,
    /// Destination socket address to source node and socket addresses.
    into: HashMap<u64, (u64, u64)>,
}

impl Tree<'_> {
    fn idname(&self, node: Handle) -> Result<&str> {
        Ok(self.engine.value(node)?.string("idname"))
    }

    fn input(&self, node: Handle, identifier: &str) -> Result<Option<Handle>> {
        for socket in self.engine.inputs(node)? {
            if self.engine.value(socket)?.string("identifier") == identifier {
                return Ok(Some(socket));
            }
        }
        Ok(None)
    }

    /// The node and socket linked into `socket`.
    fn source(&self, socket: Handle) -> Option<(Handle, u64)> {
        let &(node, from) = self.into.get(&socket.old())?;
        Some((*self.nodes.get(&node)?, from))
    }

    fn linked(&self, node: Handle, identifier: &str, kind: &str) -> Result<Option<Handle>> {
        let Some(socket) = self.input(node, identifier)? else { return Ok(None) };
        Ok(match self.source(socket) {
            Some((source, _)) if self.idname(source)? == kind => Some(source),
            _ => None,
        })
    }

    fn default<const N: usize>(&self, node: Handle, identifier: &str) -> Result<Option<[f32; N]>> {
        let Some(socket) = self.input(node, identifier)? else { return Ok(None) };
        let value = self.engine.get_json(socket, "default_value")?;
        let mut out = [0.0; N];
        match value.as_array() {
            Some(items) => {
                for (slot, item) in out.iter_mut().zip(items) {
                    *slot = item.as_f64().unwrap_or(0.0) as f32;
                }
            }
            None => out[0] = value.as_f64().unwrap_or(0.0) as f32,
        }
        Ok(Some(out))
    }

    fn scalar(&self, node: Handle, identifier: &str, default: f32) -> Result<f32> {
        Ok(self.default::<1>(node, identifier)?.map_or(default, |v| v[0]))
    }

    fn color(&self, node: Handle, identifier: &str) -> Result<[f32; 3]> {
        Ok(self.default::<3>(node, identifier)?.unwrap_or_default())
    }

    fn texture(&self, node: Handle, identifier: &str) -> Result<Option<Texture>> {
        let Some(image_node) = self.linked(node, identifier, "ShaderNodeTexImage")? else { return Ok(None) };
        let Some(image) = self.engine.ptr(image_node, "image")? else { return Ok(None) };
        let mapping = self.linked(image_node, "Vector", "ShaderNodeMapping")?;
        let mut translation = [0.0; 3];
        let mut rotation = [0.0; 3];
        let mut scale = [1.0; 3];
        if let Some(mapping) = mapping {
            translation = self.default::<3>(mapping, "Location")?.unwrap_or(translation);
            rotation = self.default::<3>(mapping, "Rotation")?.unwrap_or(rotation);
            scale = self.default::<3>(mapping, "Scale")?.unwrap_or(scale);
        }
        let mut texcoords = "UV".to_owned();
        if let Some(socket) = self.input(mapping.unwrap_or(image_node), "Vector")?
            && let Some((_, from)) = self.source(socket)
        {
            for &source in self.nodes.values() {
                for output in self.engine.outputs(source)? {
                    if output.old() == from {
                        texcoords = self.engine.value(output)?.string("name").to_owned();
                    }
                }
            }
        }
        let text = |key| -> Result<String> {
            Ok(self.engine.get_json(image_node, key)?.as_str().unwrap_or_default().to_owned())
        };
        Ok(Some(Texture {
            image,
            translation,
            rotation,
            scale,
            texcoords,
            projection: text("projection")?,
            extension: text("extension")?,
        }))
    }
}

pub(super) fn principled(engine: &NativeEngine, material: Handle) -> Result<Principled> {
    let mut tree = Tree { engine, nodes: HashMap::new(), into: HashMap::new() };
    let mut order = Vec::new();
    let mut links = Vec::new();
    if let Some(handle) = engine.node_tree(material)? {
        for node in engine.nodes(handle)? {
            tree.nodes.insert(node.old(), node);
            order.push(node);
        }
        for link in engine.links(handle)? {
            let value = engine.value(link)?;
            if value.int("flag") & 16 == 0 {
                tree.into.insert(value.ptr("tosock"), (value.ptr("fromnode"), value.ptr("fromsock")));
                links.push((value.ptr("fromsock"), value.ptr("tonode")));
            }
        }
    }
    let mut principled = None;
    for &node in &order {
        let mut out = None;
        let mut shader = None;
        match tree.idname(node)? {
            "ShaderNodeOutputMaterial" => {
                if let Some(surface) = engine.inputs(node)?.first().copied()
                    && let Some((source, _)) = tree.source(surface)
                {
                    out = Some(node);
                    shader = Some(source);
                }
            }
            "ShaderNodeBsdfPrincipled" => {
                let socket = engine.outputs(node)?.first().map(|s| s.old());
                for &(from, to) in &links {
                    if Some(from) == socket {
                        shader = Some(node);
                        out = tree.nodes.get(&to).copied();
                        if let Some(out) = out
                            && tree.idname(out)? == "ShaderNodeOutputMaterial"
                        {
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
        if let (Some(out), Some(shader)) = (out, shader)
            && tree.idname(out)? == "ShaderNodeOutputMaterial"
            && tree.idname(shader)? == "ShaderNodeBsdfPrincipled"
        {
            principled = Some(shader);
            break;
        }
    }
    let number = |name: &str| -> Result<f32> {
        Ok(engine.get_json(material, name)?.as_f64().unwrap_or(0.0) as f32)
    };
    let Some(bsdf) = principled else {
        let diffuse = engine.get_json(material, "diffuse_color")?;
        return Ok(Principled {
            base_color: std::array::from_fn(|i| diffuse[i].as_f64().unwrap_or(0.0) as f32),
            emission_color: [0.0; 3],
            emission_strength: 1.0,
            alpha: 1.0,
            specular: number("specular_intensity")?,
            roughness: number("roughness")?,
            metallic: number("metallic")?,
            normalmap_strength: 0.0,
            textures: Vec::new(),
        });
    };
    let normal_map = tree.linked(bsdf, "Normal", "ShaderNodeNormalMap")?;
    let mut textures = Vec::new();
    for (property, fbx, socket) in SOCKETS {
        let node = if property == "normalmap_texture" { normal_map } else { Some(bsdf) };
        if let Some(node) = node
            && let Some(texture) = tree.texture(node, socket)?
        {
            textures.push((property, fbx, texture));
        }
    }
    Ok(Principled {
        base_color: tree.color(bsdf, "Base Color")?,
        emission_color: tree.color(bsdf, "Emission Color")?,
        emission_strength: tree.scalar(bsdf, "Emission Strength", 1.0)?,
        alpha: tree.scalar(bsdf, "Alpha", 1.0)?,
        specular: tree.scalar(bsdf, "Specular IOR Level", 0.5)?,
        roughness: tree.scalar(bsdf, "Roughness", 0.5)?,
        metallic: tree.scalar(bsdf, "Metallic", 0.0)?,
        normalmap_strength: match normal_map {
            Some(node) => tree.scalar(node, "Strength", 1.0)?,
            None => 0.0,
        },
        textures,
    })
}

//! `io_scene_gltf2/blender/imp`: materials (`material.py`,
//! `pbrMetallicRoughness.py`, `material_utils.py`, `texture.py`, `image.py`
//! and the unlit, specular-glossiness, anisotropy and iridescence extensions).
use super::super::scene::{id_name, image_node};
use super::super::{image as image_codec, import::beside, ktx2};
use super::Import;
use super::vnode::floats;
use ba_core::dom::{Handle, Kind, NativeEngine, Result as DomResult, ShimError};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::f32::consts::TAU;

#[derive(Default)]
pub(super) struct Materials {
    created: HashMap<(usize, bool), Handle>,
    images: HashMap<usize, Option<Handle>>,
}

impl Materials {
    /// The materials made for one glTF material, with and without vertex colors.
    pub fn created_for(&self, index: usize) -> Vec<Handle> {
        [false, true]
            .into_iter()
            .filter_map(|color| self.created.get(&(index, color)).copied())
            .collect()
    }

    pub fn used(&self, index: usize) -> bool {
        self.created.contains_key(&(index, false)) || self.created.contains_key(&(index, true))
    }

    pub fn has_image(&self, index: usize) -> bool {
        self.images.contains_key(&index)
    }
}

/// The material of glTF material `index` with or without vertex colours.
pub(super) fn cached(import: &mut Import, index: usize, color: bool) -> DomResult<Handle> {
    if let Some(&material) = import.materials.created.get(&(index, color)) {
        return Ok(material);
    }
    create(import, Some(index), Some(color))
}

#[derive(Clone, Copy)]
struct Socket {
    node: Handle,
    socket: Handle,
}

struct Builder<'a, 'b> {
    import: &'a mut Import<'b>,
    material: Handle,
    tree: Handle,
    json: Value,
    vertex_color: bool,
}

fn number(value: &Value, default: f32) -> f32 {
    value.as_f64().map_or(default, |v| v as f32)
}

fn some(value: &Value) -> Option<&Value> {
    (!value.is_null()).then_some(value)
}

impl Builder<'_, '_> {
    fn engine(&mut self) -> &mut NativeEngine {
        self.import.engine
    }

    fn ext(&self, name: &str) -> Value {
        self.json["extensions"][name].clone()
    }

    fn node(&mut self, idname: &str, name: &str, location: [f32; 2]) -> DomResult<Handle> {
        let tree = self.tree;
        let node = self.engine().create_node_at(tree, idname, name, location)?;
        self.engine().populate_stock_node_sockets(tree, node)?;
        Ok(node)
    }

    fn input(&mut self, node: Handle, index: usize) -> DomResult<Socket> {
        let socket = self.engine().inputs(node)?.get(index).copied()
            .ok_or_else(|| ShimError::missing("node input"))?;
        Ok(Socket { node, socket })
    }

    fn output(&mut self, node: Handle, index: usize) -> DomResult<Socket> {
        let socket = self.engine().outputs(node)?.get(index).copied()
            .ok_or_else(|| ShimError::missing("node output"))?;
        Ok(Socket { node, socket })
    }

    fn named(&mut self, node: Handle, name: &str) -> DomResult<Socket> {
        for socket in self.engine().inputs(node)? {
            let value = self.engine().value(socket)?;
            if value.string("identifier") == name || value.string("name") == name {
                return Ok(Socket { node, socket });
            }
        }
        Err(ShimError::missing(format!("node input {name}")))
    }

    fn link(&mut self, from: Socket, to: Socket) -> DomResult<()> {
        let tree = self.tree;
        self.engine().create_link(tree, from.node, from.socket, to.node, to.socket)?;
        Ok(())
    }

    fn float(&mut self, socket: Socket, value: f32) -> DomResult<()> {
        self.engine().set_socket_float(socket.socket, value)
    }

    fn color(&mut self, socket: Socket, value: [f32; 3]) -> DomResult<()> {
        self.engine().set_socket_color(socket.socket, [value[0], value[1], value[2], 1.])
    }

    fn vector(&mut self, socket: Socket, value: [f32; 3]) -> DomResult<()> {
        self.engine().set_socket_vector(socket.socket, value)
    }

    fn set(&mut self, node: Handle, field: &str, value: Value) -> DomResult<()> {
        self.engine().set_json(node, field, value)
    }

    fn math(&mut self, operation: &str, location: [f32; 2]) -> DomResult<Handle> {
        let node = self.node("ShaderNodeMath", "Math", location)?;
        self.set(node, "operation", json!(operation))?;
        Ok(node)
    }

    fn mix(&mut self, blend: &str, location: [f32; 2]) -> DomResult<Handle> {
        let node = self.node("ShaderNodeMix", "Mix", location)?;
        self.set(node, "data_type", json!("RGBA"))?;
        self.set(node, "blend_type", json!(blend))?;
        Ok(node)
    }

    /// `texture()`: an Image Texture node with its wrapping, transform and UV map.
    fn texture(
        &mut self,
        info: &Value,
        location: [f32; 2],
        color: Option<Socket>,
        alpha: Option<Socket>,
        data: bool,
        forced: Option<Handle>,
    ) -> DomResult<()> {
        let index = info["index"].as_u64().ok_or_else(|| ShimError::value("a texture info names no texture"))?;
        let texture = self.import.doc.list("textures").get(index as usize).cloned()
            .ok_or_else(|| ShimError::value("a material names a missing texture"))?;
        let sampler = texture["sampler"].as_u64()
            .and_then(|s| self.import.doc.list("samplers").get(s as usize).cloned())
            .unwrap_or(Value::Null);
        let [mut x, y] = location;
        let image = match forced {
            Some(image) => Some(image),
            None => match source(&self.import.options, &texture) {
                Some(source) => image(self.import, source)?,
                None => None,
            },
        };
        // `image_node` wants an image; a missing source leaves the node empty.
        let node = match image {
            Some(image) => {
                let tree = self.tree;
                image_node(self.engine(), tree, image, [x - 240., y])?[0]
            }
            None => self.node("ShaderNodeTexImage", "Image Texture", [x - 240., y])?,
        };
        if data && let Some(image) = image {
            self.engine().set_json(image, "colorspace_settings.name", json!("Non-Color"))?;
        }
        let min = sampler["minFilter"].as_u64().map(|f| match f {
            9984 | 9986 => 9728,
            9985 | 9987 => 9729,
            other => other,
        });
        let mag = sampler["magFilter"].as_u64();
        let nearest = matches!((min, mag), (Some(9728), Some(9728) | None) | (None, Some(9728)));
        self.set(node, "interpolation", json!(if nearest { "Closest" } else { "Linear" }))?;
        if let Some(socket) = color {
            let out = self.output(node, 0)?;
            self.link(out, socket)?;
        }
        if let Some(socket) = alpha {
            let out = self.output(node, 1)?;
            self.link(out, socket)?;
        }
        let mut uv = self.input(node, 0)?;
        let mut needs_uv_map = false;
        x -= 340.;

        const REPEAT: u64 = 10497;
        const CLAMP: u64 = 33071;
        const MIRROR: u64 = 33648;
        let wrap = [sampler["wrapS"].as_u64().unwrap_or(REPEAT), sampler["wrapT"].as_u64().unwrap_or(REPEAT)];
        match (wrap[0], wrap[1]) {
            (REPEAT, REPEAT) => self.set(node, "extension", json!("REPEAT"))?,
            (CLAMP, CLAMP) => self.set(node, "extension", json!("EXTEND"))?,
            (MIRROR, MIRROR) => self.set(node, "extension", json!("MIRROR"))?,
            _ => {
                self.set(node, "extension", json!("EXTEND"))?;
                let combine = self.node("ShaderNodeCombineXYZ", "Combine XYZ", [x - 140., y - 100.])?;
                let out = self.output(combine, 0)?;
                self.link(out, uv)?;
                let mut sockets = [self.input(combine, 0)?, self.input(combine, 1)?];
                x -= 200.;
                for (i, socket) in sockets.iter_mut().enumerate() {
                    let at = [x - 140., y + 30. - i as f32 * 200.];
                    let operation = match wrap[i] {
                        REPEAT => "WRAP",
                        MIRROR => "PINGPONG",
                        _ => continue,
                    };
                    let math = self.math(operation, at)?;
                    if operation == "WRAP" {
                        let (low, high) = (self.input(math, 1)?, self.input(math, 2)?);
                        self.float(low, 0.)?;
                        self.float(high, 1.)?;
                    } else {
                        let scale = self.input(math, 1)?;
                        self.float(scale, 1.)?;
                    }
                    let out = self.output(math, 0)?;
                    self.link(out, *socket)?;
                    *socket = self.input(math, 0)?;
                }
                x -= 200.;
                let separate = self.node("ShaderNodeSeparateXYZ", "Separate XYZ", [x - 140., y - 100.])?;
                for (i, socket) in sockets.into_iter().enumerate() {
                    let out = self.output(separate, i)?;
                    self.link(out, socket)?;
                }
                uv = self.input(separate, 0)?;
                x -= 200.;
                needs_uv_map = true;
            }
        }
        let transform = info["extensions"].get("KHR_texture_transform");
        if let Some(transform) = transform {
            let mapping = self.node("ShaderNodeMapping", "Mapping", [x - 160., y + 30.])?;
            self.set(mapping, "vector_type", json!("POINT"))?;
            let out = self.output(mapping, 0)?;
            self.link(out, uv)?;
            uv = self.named(mapping, "Vector")?;
            let offset = floats(&transform["offset"], [0.; 2]);
            let rotation = number(&transform["rotation"], 0.);
            let scale = floats(&transform["scale"], [1.; 2]);
            let location = self.named(mapping, "Location")?;
            self.vector(location, [
                offset[0] + scale[1] * rotation.sin(),
                1. - offset[1] - scale[1] * rotation.cos(),
                0.,
            ])?;
            let socket = self.named(mapping, "Rotation")?;
            self.vector(socket, [0., 0., rotation])?;
            let socket = self.named(mapping, "Scale")?;
            self.vector(socket, [scale[0], scale[1], 1.])?;
            x -= 260.;
            needs_uv_map = true;
        }
        let set = uv_set(info);
        if set != 0 || needs_uv_map {
            let map = self.node("ShaderNodeUVMap", "UV Map", [x - 160., y - 70.])?;
            self.engine().set_str(map, "uv_map", &uv_name(set))?;
            let out = self.output(map, 0)?;
            self.link(out, uv)?;
        }
        Ok(())
    }

    /// `scalar_factor_and_texture`; `channel` 4 is the image's alpha.
    fn scalar(
        &mut self,
        location: [f32; 2],
        mut socket: Socket,
        factor: f32,
        info: Option<&Value>,
        channel: usize,
    ) -> DomResult<()> {
        let Some(info) = info else {
            return self.float(socket, factor);
        };
        let [mut x, y] = location;
        if factor != 1. {
            let node = self.math("MULTIPLY", [x - 140., y])?;
            let out = self.output(node, 0)?;
            self.link(out, socket)?;
            socket = self.input(node, 0)?;
            let value = self.input(node, 1)?;
            self.float(value, factor)?;
            x -= 200.;
        }
        if channel != 4 {
            let node = self.node("ShaderNodeSeparateColor", "Separate Color", [x - 150., y - 75.])?;
            let out = self.output(node, channel)?;
            self.link(out, socket)?;
            socket = self.input(node, 0)?;
            x -= 200.;
        }
        let (color, alpha) = if channel == 4 { (None, Some(socket)) } else { (Some(socket), None) };
        self.texture(info, [x, y], color, alpha, channel < 4, None)
    }

    /// `color_factor_and_texture`.
    fn colored(
        &mut self,
        location: [f32; 2],
        mut socket: Socket,
        factor: [f32; 3],
        info: Option<&Value>,
    ) -> DomResult<()> {
        let Some(info) = info else {
            return self.color(socket, factor);
        };
        let [mut x, y] = location;
        if factor != [1.; 3] {
            let node = self.mix("MULTIPLY", [x - 140., y])?;
            let out = self.output(node, 2)?;
            self.link(out, socket)?;
            let mix = self.input(node, 0)?;
            self.float(mix, 1.)?;
            socket = self.input(node, 6)?;
            let value = self.input(node, 7)?;
            self.color(value, factor)?;
            x -= 200.;
        }
        self.texture(info, [x, y], Some(socket), None, false, None)
    }

    fn normal_map(&mut self, location: [f32; 2], socket: Socket, info: Option<&Value>) -> DomResult<()> {
        let Some(info) = info else { return Ok(()) };
        let [mut x, y] = location;
        let node = self.node("ShaderNodeNormalMap", "Normal Map", [x - 150., y - 40.])?;
        self.engine().set_str(node, "uv_map", &uv_name(uv_set(info)))?;
        let strength = self.named(node, "Strength")?;
        self.float(strength, number(&info["scale"], 1.))?;
        let out = self.output(node, 0)?;
        self.link(out, socket)?;
        x -= 200.;
        let color = self.named(node, "Color")?;
        self.texture(info, [x, y], Some(color), None, true, None)
    }

    fn emission(&mut self, location: [f32; 2], color: Socket, strength: Socket) -> DomResult<()> {
        let mut factor = floats(&self.json["emissiveFactor"], [0.; 3]);
        let mut value = number(&self.ext("KHR_materials_emissive_strength")["emissiveStrength"], 1.);
        if factor[0] == factor[1] && factor[1] == factor[2] {
            value *= factor[0];
            factor = [1.; 3];
        }
        let info = some(&self.json["emissiveTexture"]).cloned();
        self.colored(location, color, factor, info.as_ref())?;
        self.float(strength, value)
    }

    /// `base_color`: base colour texture, times vertex colour, times factor.
    fn base_color(
        &mut self,
        location: [f32; 2],
        mut color: Socket,
        alpha: Option<Socket>,
        diffuse: bool,
    ) -> DomResult<()> {
        let [mut x, y] = location;
        let (factor, info) = if diffuse {
            let ext = self.ext("KHR_materials_pbrSpecularGlossiness");
            (floats(&ext["diffuseFactor"], [1.; 4]), some(&ext["diffuseTexture"]).cloned())
        } else {
            let pbr = &self.json["pbrMetallicRoughness"];
            (floats(&pbr["baseColorFactor"], [1.; 4]), some(&pbr["baseColorTexture"]).cloned())
        };
        let rgb = [factor[0], factor[1], factor[2]];
        let mut alpha_factor = factor[3];
        let mode = self.json["alphaMode"].as_str().unwrap_or("OPAQUE").to_owned();
        let cutoff = number(&self.json["alphaCutoff"], 0.5);
        if info.is_none() && !self.vertex_color {
            self.color(color, rgb)?;
            if let Some(alpha) = alpha {
                alpha_factor = match mode.as_str() {
                    "OPAQUE" => 1.,
                    "MASK" => f32::from(u8::from(alpha_factor >= cutoff)),
                    _ => alpha_factor,
                };
                self.float(alpha, alpha_factor)?;
            }
            return Ok(());
        }
        let mut alpha = alpha;
        if mode == "OPAQUE"
            && let Some(socket) = alpha.take()
        {
            self.float(socket, 1.)?;
        }
        if mode == "MASK"
            && let Some(socket) = alpha
        {
            if cutoff == 0. {
                self.float(socket, 1.)?;
                alpha = None;
            } else if cutoff > 1. {
                self.float(socket, 0.)?;
                alpha = None;
            } else {
                let frame = self.node("NodeFrame", "Frame", [0.; 2])?;
                self.engine().set_str(frame, "label", "Alpha Clip")?;
                let subtract = self.math("SUBTRACT", [x - 140., y - 230.])?;
                self.engine().set_ptr(subtract, "parent", Some(frame))?;
                let out = self.output(subtract, 0)?;
                self.link(out, socket)?;
                let one = self.input(subtract, 0)?;
                self.float(one, 1.)?;
                let next = self.input(subtract, 1)?;
                x -= 200.;
                let less = self.math("LESS_THAN", [x - 140., y - 230.])?;
                self.engine().set_ptr(less, "parent", Some(frame))?;
                let out = self.output(less, 0)?;
                self.link(out, next)?;
                alpha = Some(self.input(less, 0)?);
                let value = self.input(less, 1)?;
                self.float(value, cutoff)?;
                x -= 200.;
            }
        }
        let color_factor = rgb != [1.; 3];
        let factor_alpha = alpha_factor != 1. && alpha.is_some();
        if color_factor || factor_alpha {
            if color_factor {
                let node = self.mix("MULTIPLY", [x - 140., y])?;
                let out = self.output(node, 2)?;
                self.link(out, color)?;
                let mix = self.input(node, 0)?;
                self.float(mix, 1.)?;
                color = self.input(node, 6)?;
                let value = self.input(node, 7)?;
                self.color(value, rgb)?;
            }
            if factor_alpha && let Some(socket) = alpha {
                let node = self.math("MULTIPLY", [x - 140., y - 230.])?;
                let out = self.output(node, 0)?;
                self.link(out, socket)?;
                alpha = Some(self.input(node, 0)?);
                let value = self.input(node, 1)?;
                self.float(value, alpha_factor)?;
            }
            x -= 200.;
        }
        let (mut texture_color, mut texture_alpha) = (color, alpha);
        let (mut paint_color, mut paint_alpha) = (color, alpha);
        if info.is_some() && self.vertex_color {
            let node = self.mix("MULTIPLY", [x - 140., y])?;
            let out = self.output(node, 2)?;
            self.link(out, color)?;
            let mix = self.input(node, 0)?;
            self.float(mix, 1.)?;
            texture_color = self.input(node, 6)?;
            paint_color = self.input(node, 7)?;
            if let Some(socket) = alpha {
                let node = self.math("MULTIPLY", [x - 140., y - 230.])?;
                let out = self.output(node, 0)?;
                self.link(out, socket)?;
                texture_alpha = Some(self.input(node, 0)?);
                paint_alpha = Some(self.input(node, 1)?);
            }
            x -= 200.;
        }
        if self.vertex_color {
            let node = self.node("ShaderNodeAttribute", "Attribute", [x - 250., y - 240.])?;
            self.engine().set_str(node, "attribute_name", "Color")?;
            let out = self.output(node, 0)?;
            self.link(out, paint_color)?;
            if let Some(socket) = paint_alpha {
                // Color, Vector, Fac, Alpha.
                let out = self.output(node, 3)?;
                self.link(out, socket)?;
            }
            x -= 280.;
        }
        if let Some(info) = info {
            self.texture(&info, [x, y], Some(texture_color), texture_alpha, false, None)?;
        }
        Ok(())
    }

    fn metallic_roughness(&mut self, location: [f32; 2], mut metallic: Socket, mut roughness: Socket) -> DomResult<()> {
        let [mut x, y] = location;
        let pbr = self.json["pbrMetallicRoughness"].clone();
        let metal = number(&pbr["metallicFactor"], 1.);
        let rough = number(&pbr["roughnessFactor"], 1.);
        let Some(info) = some(&pbr["metallicRoughnessTexture"]) else {
            self.float(metallic, metal)?;
            return self.float(roughness, rough);
        };
        let mut factored = false;
        for (socket, factor, at) in [(&mut metallic, metal, 0.), (&mut roughness, rough, 200.)] {
            if factor != 1. {
                let node = self.math("MULTIPLY", [x - 140., y - at])?;
                let out = self.output(node, 0)?;
                self.link(out, *socket)?;
                *socket = self.input(node, 0)?;
                let value = self.input(node, 1)?;
                self.float(value, factor)?;
                factored = true;
            }
        }
        if factored {
            x -= 200.;
        }
        let node = self.node("ShaderNodeSeparateColor", "Separate Color", [x - 150., y - 75.])?;
        let out = self.output(node, 2)?;
        self.link(out, metallic)?;
        let out = self.output(node, 1)?;
        self.link(out, roughness)?;
        let color = self.input(node, 0)?;
        x -= 200.;
        self.texture(info, [x, y], Some(color), None, true, None)
    }

    fn occlusion(&mut self, location: [f32; 2], mut socket: Socket) -> DomResult<()> {
        let [mut x, y] = location;
        let info = self.json["occlusionTexture"].clone();
        if info.is_null() {
            return Ok(());
        }
        let strength = number(&info["strength"], 1.);
        if strength != 1. {
            let node = self.mix("MIX", [x - 140., y])?;
            let out = self.output(node, 2)?;
            self.link(out, socket)?;
            let value = self.input(node, 0)?;
            self.float(value, strength)?;
            let white = self.input(node, 6)?;
            self.color(white, [1.; 3])?;
            socket = self.input(node, 7)?;
            x -= 200.;
        }
        let node = self.node("ShaderNodeSeparateColor", "Separate Color", [x - 150., y - 75.])?;
        let out = self.output(node, 0)?;
        self.link(out, socket)?;
        let color = self.input(node, 0)?;
        x -= 200.;
        self.texture(&info, [x, y], Some(color), None, true, None)
    }

    /// The group node the exporter reads occlusion, thickness and the rest from.
    fn settings(&mut self, location: [f32; 2], width: f32) -> DomResult<Handle> {
        const NAME: &str = "glTF Material Output";
        let existing = self.import.engine.find(Kind::ShaderNodeTree, NAME).ok();
        let group = match existing {
            Some(group) => group,
            None => {
                let group = self.engine().create_node_group(NAME, "ShaderNodeTree")?;
                for name in ["Occlusion", "Thickness", "Dispersion", "Iridescence Factor",
                    "Iridescence Thickness Minimum"]
                {
                    self.engine().tree_interface_new_socket(group, name, "INPUT", "NodeSocketFloat", "")?;
                }
                let output = self.engine().create_node_at(group, "NodeGroupOutput", "Group Output", [0.; 2])?;
                let input = self.engine().create_node_at(group, "NodeGroupInput", "Group Input", [-200., 0.])?;
                for node in [output, input] {
                    self.engine().sync_group_node_sockets(node, Some(group))?;
                }
                group
            }
        };
        let tree = self.tree;
        let node = self.engine().create_node_at(tree, "ShaderNodeGroup", "Group", location)?;
        self.engine().set_ptr(node, "node_tree", Some(group))?;
        self.engine().sync_group_node_sockets(node, Some(group))?;
        self.set(node, "width", json!(width))?;
        let minimum = self.named(node, "Iridescence Thickness Minimum")?;
        self.float(minimum, 100.)?;
        Ok(node)
    }

    /// `pbr_metallic_roughness`.
    fn principled(&mut self) -> DomResult<()> {
        let principled = self.node("ShaderNodeBsdfPrincipled", "Principled BSDF", [10., 300.])?;
        let output = self.node("ShaderNodeOutputMaterial", "Material Output", [300., 300.])?;
        let out = self.output(principled, 0)?;
        let surface = self.input(output, 0)?;
        self.link(out, surface)?;

        let occlusion = !self.json["occlusionTexture"].is_null();
        let volume = self.ext("KHR_materials_volume");
        let dispersion = self.ext("KHR_materials_dispersion");
        let iridescence = self.ext("KHR_materials_iridescence");
        let need_volume = number(&volume["thicknessFactor"], 0.) != 0.;
        let need_settings = occlusion || need_volume || number(&dispersion["dispersion"], 0.) != 0.
            || number(&iridescence["iridescenceFactor"], 0.) != 0.
            || number(&iridescence["iridescenceThickness"], 0.) != 0.;
        let settings = match need_settings {
            true => Some(self.settings([40., -370.], 180.)?),
            false => None,
        };
        let volume_node = match need_volume {
            true => {
                let at = [40., if need_settings { -520. } else { -370. }];
                let node = self.node("ShaderNodeVolumeAbsorption", "Volume Absorption", at)?;
                let out = self.output(node, 0)?;
                let target = self.input(output, 1)?;
                self.link(out, target)?;
                Some(node)
            }
            false => None,
        };
        let loc = self.locations();
        let (emission, strength) = (self.named(principled, "Emission Color")?, self.named(principled, "Emission Strength")?);
        self.emission(loc["emission"], emission, strength)?;
        let (color, alpha) = (self.named(principled, "Base Color")?, self.named(principled, "Alpha")?);
        self.base_color(loc["base_color"], color, Some(alpha), false)?;
        let (metallic, roughness) = (self.named(principled, "Metallic")?, self.named(principled, "Roughness")?);
        self.metallic_roughness(loc["metallic_roughness"], metallic, roughness)?;
        let normal = self.named(principled, "Normal")?;
        let info = some(&self.json["normalTexture"]).cloned();
        self.normal_map(loc["normal"], normal, info.as_ref())?;
        if occlusion && let Some(settings) = settings {
            let target = self.named(settings, "Occlusion")?;
            self.occlusion(loc["occlusion"], target)?;
        }

        // Clearcoat.
        let coat = self.ext("KHR_materials_clearcoat");
        let target = self.named(principled, "Coat Weight")?;
        self.scalar(loc["clearcoat"], target, number(&coat["clearcoatFactor"], 0.), some(&coat["clearcoatTexture"]), 0)?;
        let info = some(&coat["clearcoatRoughnessTexture"]);
        let target = self.named(principled, "Coat Roughness")?;
        let factor = number(&coat["clearcoatRoughnessFactor"], if info.is_none() { 0.03 } else { 0. });
        self.scalar(loc["clearcoat_roughness"], target, factor, info, 1)?;
        let target = self.named(principled, "Coat Normal")?;
        self.normal_map(loc["clearcoat_normal"], target, some(&coat["clearcoatNormalTexture"]))?;

        let transmission = self.ext("KHR_materials_transmission");
        let factor = number(&transmission["transmissionFactor"], 0.);
        if factor > 0. {
            let material = self.material;
            self.engine().set_json(material, "use_raytrace_refraction", json!(true))?;
        }
        let target = self.named(principled, "Transmission Weight")?;
        self.scalar(loc["transmission"], target, factor, some(&transmission["transmissionTexture"]), 0)?;

        if dispersion.is_object()
            && let Some(settings) = settings
        {
            let target = self.named(settings, "Dispersion")?;
            self.float(target, number(&dispersion["dispersion"], 0.))?;
        }

        if let Some(node) = volume_node {
            let color = self.input(node, 0)?;
            self.color(color, floats(&volume["attenuationColor"], [1.; 3]))?;
            let density = self.input(node, 1)?;
            let distance = number(&volume["attenuationDistance"], f32::INFINITY);
            self.float(density, 1. / distance)?;
            if let Some(settings) = settings {
                let target = self.named(settings, "Thickness")?;
                self.scalar(loc["volume_thickness"], target, number(&volume["thicknessFactor"], 0.),
                    some(&volume["thicknessTexture"]), 1)?;
            }
        }

        let specular = self.ext("KHR_materials_specular");
        let target = self.named(principled, "Specular IOR Level")?;
        self.scalar(loc["specularTexture"], target, 0.5 * number(&specular["specularFactor"], 1.),
            some(&specular["specularTexture"]), 4)?;
        let target = self.named(principled, "Specular Tint")?;
        self.colored(loc["specularColorTexture"], target, floats(&specular["specularColorFactor"], [1.; 3]),
            some(&specular["specularColorTexture"]))?;

        self.anisotropy(loc["anisotropy"], principled)?;

        let sheen = self.ext("KHR_materials_sheen");
        if sheen.is_object() {
            let weight = self.named(principled, "Sheen Weight")?;
            self.float(weight, 1.)?;
            let target = self.named(principled, "Sheen Tint")?;
            self.colored(loc["sheenColorTexture"], target, floats(&sheen["sheenColorFactor"], [0.; 3]),
                some(&sheen["sheenColorTexture"]))?;
            let target = self.named(principled, "Sheen Roughness")?;
            self.scalar(loc["sheenRoughnessTexture"], target, number(&sheen["sheenRoughnessFactor"], 0.),
                some(&sheen["sheenRoughnessTexture"]), 4)?;
        }

        if iridescence.is_object()
            && let Some(settings) = settings
        {
            let factor = self.named(settings, "Iridescence Factor")?;
            let minimum = self.named(settings, "Iridescence Thickness Minimum")?;
            let ior = self.named(principled, "Thin Film IOR")?;
            let maximum = self.named(principled, "Thin Film Thickness")?;
            self.iridescence(loc["iridescence"], &iridescence, factor, ior, maximum, minimum)?;
        }

        let ior = number(&self.ext("KHR_materials_ior")["ior"], 1.5);
        let target = self.named(principled, "IOR")?;
        self.float(target, ior)
    }

    fn anisotropy(&mut self, location: [f32; 2], principled: Handle) -> DomResult<()> {
        let ext = self.ext("KHR_materials_anisotropy");
        if !ext.is_object() {
            return Ok(());
        }
        let strength = number(&ext["anisotropyStrength"], 0.);
        let rotation = number(&ext["anisotropyRotation"], 0.);
        let weight = self.named(principled, "Anisotropic")?;
        let angle = self.named(principled, "Anisotropic Rotation")?;
        let Some(info) = some(&ext["anisotropyTexture"]) else {
            self.float(weight, strength)?;
            return self.float(angle, rotation / TAU);
        };
        let [x, y] = location;
        let tangent = self.node("ShaderNodeTangent", "Tangent", [x - 180., y - 200.])?;
        self.set(tangent, "direction_type", json!("UV_MAP"))?;
        let set = if self.json["normalTexture"].is_null() {
            info["texCoord"].as_u64().unwrap_or(0)
        } else {
            uv_set(info)
        };
        self.engine().set_str(tangent, "uv_map", &uv_name(set))?;
        let out = self.output(tangent, 0)?;
        let target = self.named(principled, "Tangent")?;
        self.link(out, target)?;

        let multiply = self.math("MULTIPLY", [x - 180., y + 200.])?;
        let out = self.output(multiply, 0)?;
        self.link(out, weight)?;
        let value = self.input(multiply, 1)?;
        self.float(value, strength)?;
        let divide = self.math("DIVIDE", [x - 180., y])?;
        let out = self.output(divide, 0)?;
        self.link(out, angle)?;
        let value = self.input(divide, 1)?;
        self.float(value, TAU)?;
        let add = self.math("ADD", [x - 360., y])?;
        let out = self.output(add, 0)?;
        let target = self.input(divide, 0)?;
        self.link(out, target)?;
        let value = self.input(add, 1)?;
        self.float(value, rotation)?;
        let arctan = self.math("ARCTAN2", [x - 540., y])?;
        let out = self.output(arctan, 0)?;
        let target = self.input(add, 0)?;
        self.link(out, target)?;
        let separate = self.node("ShaderNodeSeparateXYZ", "Separate XYZ", [x - 720., y])?;
        for (from, to, input) in [(1, arctan, 0), (0, arctan, 1), (2, multiply, 0)] {
            let out = self.output(separate, from)?;
            let target = self.input(to, input)?;
            self.link(out, target)?;
        }
        let remap = self.node("ShaderNodeVectorMath", "Vector Math", [x - 900., y])?;
        self.set(remap, "operation", json!("MULTIPLY_ADD"))?;
        let scale = self.input(remap, 1)?;
        self.vector(scale, [2., 2., 1.])?;
        let offset = self.input(remap, 2)?;
        self.vector(offset, [-1., -1., 0.])?;
        let out = self.output(remap, 0)?;
        let target = self.input(separate, 0)?;
        self.link(out, target)?;
        let color = self.input(remap, 0)?;
        self.texture(info, [x - 1080., y], Some(color), None, true, None)
    }

    fn iridescence(
        &mut self,
        location: [f32; 2],
        ext: &Value,
        factor: Socket,
        ior: Socket,
        maximum: Socket,
        minimum: Socket,
    ) -> DomResult<()> {
        let [x, y] = location;
        let weight = number(&ext["iridescenceFactor"], 0.);
        let high = number(&ext["iridescenceThickness"], 400.);
        let low = number(&ext["iridescenceThicknessMinimum"], 100.);
        let info = some(&ext["iridescenceTexture"]);
        let thickness = some(&ext["iridescenceThicknessTexture"]);
        if info.is_none() && thickness.is_none() {
            self.float(factor, weight)?;
            self.float(maximum, high)?;
            self.float(minimum, low)?;
            return self.float(ior, number(&ext["iridescenceIor"], 1.3));
        }
        if info.is_some() {
            self.scalar(location, factor, weight, info, 0)?;
        }
        let Some(thickness) = thickness else { return Ok(()) };
        let mix = self.node("ShaderNodeMix", "Mix", [x - 180., y - 300.])?;
        let out = self.output(mix, 0)?;
        self.link(out, maximum)?;
        let separate = self.node("ShaderNodeSeparateColor", "Separate Color", [x - 360., y - 300.])?;
        let out = self.output(separate, 1)?;
        let target = self.input(mix, 0)?;
        self.link(out, target)?;
        let color = self.input(separate, 0)?;
        self.texture(thickness, [x - 540., y - 600.], Some(color), None, true, None)?;
        for (value, input, at, extra) in [(low, 2, 500., Some(minimum)), (high, 3, 600., None)] {
            let node = self.node("ShaderNodeValue", "Value", [x - 360., y - at])?;
            let out = self.output(node, 0)?;
            self.engine().set_socket_float(out.socket, value)?;
            let target = self.input(mix, input)?;
            self.link(out, target)?;
            if let Some(extra) = extra {
                self.link(out, extra)?;
            }
        }
        Ok(())
    }

    /// `unlit`: an emission only camera rays see.
    fn unlit(&mut self) -> DomResult<()> {
        let emission = self.node("ShaderNodeEmission", "Emission", [10., 126.])?;
        let light_path = self.node("ShaderNodeLightPath", "Light Path", [10., 600.])?;
        let transparent = self.node("ShaderNodeBsdfTransparent", "Transparent BSDF", [10., 240.])?;
        let mix = self.node("ShaderNodeMixShader", "Mix Shader", [260., 320.])?;
        let camera = self.output(light_path, 0)?;
        let target = self.input(mix, 0)?;
        self.link(camera, target)?;
        for (from, input) in [(transparent, 1), (emission, 2)] {
            let out = self.output(from, 0)?;
            let target = self.input(mix, input)?;
            self.link(out, target)?;
        }
        let opaque = self.json["alphaMode"].as_str().is_none_or(|m| m == "OPAQUE");
        let mut alpha = None;
        if opaque {
            let output = self.node("ShaderNodeOutputMaterial", "Material Output", [490., 290.])?;
            let out = self.output(mix, 0)?;
            let target = self.input(output, 0)?;
            self.link(out, target)?;
        } else {
            let second = self.node("ShaderNodeMixShader", "Mix Shader", [490., -50.])?;
            alpha = Some(self.input(second, 0)?);
            let output = self.node("ShaderNodeOutputMaterial", "Material Output", [700., -70.])?;
            for (from, input) in [(transparent, 1), (mix, 2)] {
                let out = self.output(from, 0)?;
                let target = self.input(second, input)?;
                self.link(out, target)?;
            }
            let out = self.output(second, 0)?;
            let target = self.input(output, 0)?;
            self.link(out, target)?;
        }
        let color = self.input(emission, 0)?;
        self.base_color([-200., 380.], color, alpha, false)
    }

    /// `pbr_specular_glossiness`.
    fn specular_glossiness(&mut self) -> DomResult<()> {
        let ext = self.ext("KHR_materials_pbrSpecularGlossiness");
        let principled = self.node("ShaderNodeBsdfPrincipled", "Principled BSDF", [10., 300.])?;
        let output = self.node("ShaderNodeOutputMaterial", "Material Output", [300., 300.])?;
        let out = self.output(principled, 0)?;
        let surface = self.input(output, 0)?;
        self.link(out, surface)?;
        let occlusion = !self.json["occlusionTexture"].is_null();
        let gloss = number(&ext["glossinessFactor"], 1.);
        let mut loc = HashMap::new();
        let mut y = 0.;
        for (key, used) in [
            ("occlusion", occlusion),
            ("diffuse", !ext["diffuseTexture"].is_null() || self.vertex_color),
            ("glossiness", !ext["specularGlossinessTexture"].is_null() && gloss != 0.),
            ("normal", !self.json["normalTexture"].is_null()),
            ("specular", !ext["specularGlossinessTexture"].is_null()),
            ("emission", !self.json["emissiveTexture"].is_null()),
        ] {
            loc.insert(key, [-200., y]);
            if used {
                y -= 460.;
            }
        }
        let offset = -y / 2. - 20.;
        loc.values_mut().for_each(|at: &mut [f32; 2]| at[1] += offset);
        let color = self.named(principled, "Base Color")?;
        let alpha = self.named(principled, "Alpha")?;
        self.base_color(loc["diffuse"], color, Some(alpha), true)?;
        let emission = self.named(principled, "Emission Color")?;
        let strength = self.named(principled, "Emission Strength")?;
        self.emission(loc["emission"], emission, strength)?;
        let normal = self.named(principled, "Normal")?;
        let info = some(&self.json["normalTexture"]).cloned();
        self.normal_map(loc["normal"], normal, info.as_ref())?;
        if occlusion {
            let settings = self.settings([10., 425.], 240.)?;
            let target = self.named(settings, "Occlusion")?;
            self.occlusion(loc["occlusion"], target)?;
        }
        // IOR 1000 leaves the specular tint as the reflectance at normal incidence.
        let ior = self.named(principled, "IOR")?;
        self.float(ior, 1000.)?;
        let tint = self.named(principled, "Specular Tint")?;
        let info = some(&ext["specularGlossinessTexture"]);
        self.colored(loc["specular"], tint, floats(&ext["specularFactor"], [1.; 3]), info)?;
        let roughness = self.named(principled, "Roughness")?;
        match info {
            Some(info) if gloss != 0. => {
                if let Some(image) = self.roughness_image(info, gloss)? {
                    self.texture(info, loc["glossiness"], None, Some(roughness), false, Some(image))?;
                }
                Ok(())
            }
            _ => self.float(roughness, 1. - gloss),
        }
    }

    /// A copy of the specular-glossiness image with roughness in its alpha.
    fn roughness_image(&mut self, info: &Value, gloss: f32) -> DomResult<Option<Handle>> {
        let index = info["index"].as_u64().unwrap_or(0) as usize;
        let texture = self.import.doc.list("textures").get(index).cloned().unwrap_or(Value::Null);
        let Some(source) = source(&self.import.options, &texture) else { return Ok(None) };
        let Some(original) = image(self.import, source)? else { return Ok(None) };
        let Some(bytes) = self.import.engine.image_packed_bytes(original)? else { return Ok(None) };
        let mut pixels = match ::image::load_from_memory(&bytes) {
            Ok(decoded) => decoded.into_rgba8(),
            Err(error) => {
                self.import.doc.warn(format!("the specular-glossiness image was not decoded: {error}"));
                return Ok(None);
            }
        };
        for pixel in pixels.pixels_mut() {
            pixel.0[3] = ((1. - f32::from(pixel.0[3]) / 255. * gloss).clamp(0., 1.) * 255.).round() as u8;
        }
        let mut png = std::io::Cursor::new(Vec::new());
        pixels.write_to(&mut png, ::image::ImageFormat::Png)
            .map_err(|e| ShimError::value(e.to_string()))?;
        let name = self.import.engine.value(original)?.id_name().to_owned();
        let name = id_name(self.import.engine, &name, "Image");
        let copy = self.engine().create(Kind::Image, &name)?;
        self.engine().set_image_packed_bytes(copy, png.get_ref())?;
        self.engine().set_json(copy, "alpha_mode", json!("CHANNEL_PACKED"))?;
        Ok(Some(copy))
    }

    /// `calc_locations`: one 460-unit row per textured input, centred.
    fn locations(&self) -> HashMap<&'static str, [f32; 2]> {
        let has = |value: &Value| !value.is_null();
        let ext = |name: &str, key: &str| has(&self.json["extensions"][name][key]);
        let pbr = &self.json["pbrMetallicRoughness"];
        let rows = [
            ("base_color", has(&pbr["baseColorTexture"]) || self.vertex_color),
            ("metallic_roughness", has(&pbr["metallicRoughnessTexture"])),
            ("transmission", ext("KHR_materials_transmission", "transmissionTexture")),
            ("normal", has(&self.json["normalTexture"])),
            ("specularTexture", ext("KHR_materials_specular", "specularTexture")),
            ("specularColorTexture", ext("KHR_materials_specular", "specularColorTexture")),
            ("anisotropy", ext("KHR_materials_anisotropy", "anisotropyTexture")),
            ("sheenRoughnessTexture", ext("KHR_materials_sheen", "sheenRoughnessTexture")),
            ("sheenColorTexture", ext("KHR_materials_sheen", "sheenColorTexture")),
            ("clearcoat", ext("KHR_materials_clearcoat", "clearcoatTexture")),
            ("clearcoat_roughness", ext("KHR_materials_clearcoat", "clearcoatRoughnessTexture")),
            ("clearcoat_normal", ext("KHR_materials_clearcoat", "clearcoatNormalTexture")),
            ("emission", has(&self.json["emissiveTexture"])),
            ("iridescence", ext("KHR_materials_iridescence", "iridescenceTexture")),
            ("occlusion", has(&self.json["occlusionTexture"])),
            ("volume_thickness", ext("KHR_materials_volume", "thicknessTexture")),
        ];
        let mut y = 0.;
        let mut out = HashMap::new();
        for (key, used) in rows {
            out.insert(key, [-200., y]);
            if used {
                y -= 460.;
            }
        }
        let offset = -y / 2. - 20.;
        out.values_mut().for_each(|at: &mut [f32; 2]| at[1] += offset);
        out
    }
}

fn uv_set(info: &Value) -> u64 {
    info["extensions"]["KHR_texture_transform"]["texCoord"].as_u64()
        .or_else(|| info["texCoord"].as_u64())
        .unwrap_or(0)
}

fn uv_name(set: u64) -> String {
    if set == 0 { "UVMap".into() } else { format!("UVMap.{set:03}") }
}

/// `get_source`: the image a texture samples.
fn source(options: &super::Options, texture: &Value) -> Option<usize> {
    let at = |v: &Value| v.as_u64().map(|v| v as usize);
    let plain = at(&texture["source"]);
    let webp = at(&texture["extensions"]["EXT_texture_webp"]["source"]);
    let ktx = at(&texture["extensions"]["KHR_texture_basisu"]["source"]);
    if options.webp {
        webp
    } else if options.ktx {
        ktx
    } else {
        plain.or(webp).or(ktx)
    }
}

/// `BlenderImage.create`: one image data-block per glTF image.
pub(super) fn image(import: &mut Import, index: usize) -> DomResult<Option<Handle>> {
    if let Some(&image) = import.materials.images.get(&index) {
        return Ok(image);
    }
    let created = new_image(import, index)?;
    if let Some(handle) = created {
        import.engine.set_json(handle, "alpha_mode", json!("CHANNEL_PACKED"))?;
    }
    import.materials.images.insert(index, created);
    Ok(created)
}

fn new_image(import: &mut Import, index: usize) -> DomResult<Option<Handle>> {
    let Some(image) = import.doc.list("images").get(index).cloned() else { return Ok(None) };
    let given = image["name"].as_str().filter(|n| !n.is_empty()).map(str::to_owned);
    let decode = |import: &Import, bytes: Vec<u8>| -> Option<Vec<u8>> {
        let converted = if ktx2::is_ktx2(&bytes) {
            ktx2::to_png(&bytes)
        } else if image_codec::is_tiff(&bytes) {
            image_codec::tiff_to_png(&bytes)
        } else {
            Ok(bytes)
        };
        converted.map_err(|e| import.doc.warn(format!("image {index} was not imported: {e}"))).ok()
    };
    let uri = image["uri"].as_str();
    if let Some(uri) = uri.filter(|uri| !uri.starts_with("data:")) {
        let relative = percent_decode(uri);
        let wanted = import.doc.dir.join(&relative);
        let leaf = wanted.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let name = id_name(import.engine, given.as_deref().unwrap_or(&leaf), "Image");
        let handle = import.engine.create(Kind::Image, &name)?;
        let found = beside(&import.doc.dir, &relative)
            .ok()
            .and_then(|file| import.doc.files.source(&file).ok())
            .and_then(|file| import.doc.files.read(&file).ok().map(|bytes| (file, bytes)));
        match found {
            Some((file, bytes)) => {
                let size = ::image::ImageReader::new(std::io::Cursor::new(&bytes))
                    .with_guessed_format().ok()
                    .and_then(|r| r.into_dimensions().ok())
                    .unwrap_or_default();
                import.engine.set_image_external_meta(handle, &file.to_string_lossy(), size.0, size.1)?;
                if import.options.pack_images
                    && let Some(bytes) = decode(import, bytes)
                {
                    import.engine.set_image_packed_bytes(handle, &bytes)?;
                }
            }
            None => {
                // Blender's GLB exporter keeps the URI alongside its embedded
                // copy when retaining original textures. Use that copy if the
                // external file was moved or is outside the allowed file root.
                let embedded = image["bufferView"].as_u64()
                    .and_then(|view| import.doc.view(view as usize).ok())
                    .and_then(|(bytes, _)| decode(import, bytes.to_vec()));
                if let Some(bytes) = embedded {
                    let size = ::image::ImageReader::new(std::io::Cursor::new(&bytes))
                        .with_guessed_format().ok()
                        .and_then(|r| r.into_dimensions().ok())
                        .unwrap_or_default();
                    import.engine.set_image_external_meta(handle, &wanted.to_string_lossy(), size.0, size.1)?;
                    import.engine.set_image_packed_bytes(handle, &bytes)?;
                } else {
                    import.doc.warn(format!("Missing image file (index {index}): {}", wanted.display()));
                    import.engine.set_image_external_meta(handle, &wanted.to_string_lossy(), 128, 128)?;
                }
            }
        }
        return Ok(Some(handle));
    }
    let bytes = match image["bufferView"].as_u64() {
        Some(view) => import.doc.view(view as usize).map(|(data, _)| data.to_vec()).map_err(ShimError::value)?,
        None => match uri.and_then(|uri| uri.split_once(";base64,")) {
            Some((_, data)) => {
                use base64::Engine;
                base64::engine::general_purpose::STANDARD.decode(data)
                    .map_err(|e| ShimError::value(format!("image {index}: {e}")))?
            }
            None => return Ok(None),
        },
    };
    let Some(bytes) = decode(import, bytes) else { return Ok(None) };
    let name = given.unwrap_or_else(|| format!("Image_{index}"));
    let name = id_name(import.engine, &name, "Image");
    let handle = import.engine.create(Kind::Image, &name)?;
    import.engine.set_image_packed_bytes(handle, &bytes)?;
    Ok(Some(handle))
}

fn percent_decode(uri: &str) -> String {
    let bytes = uri.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| uri.get(i + 1..i + 3))
            .flatten()
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `BlenderMaterial.create`. `vertex_color` is `None` for no `COLOR_0`.
pub(super) fn create(import: &mut Import, index: Option<usize>, vertex_color: Option<bool>) -> DomResult<Handle> {
    let color = vertex_color.unwrap_or(false);
    let json = match index {
        Some(index) => import.doc.list("materials").get(index).cloned()
            .ok_or_else(|| ShimError::value("a primitive names a missing material"))?,
        None => Value::Null,
    };
    let label = match index {
        Some(index) => json["name"].as_str().filter(|n| !n.is_empty())
            .map_or_else(|| format!("Material_{index}"), str::to_owned),
        None => "DefaultMaterial".into(),
    };
    let name = id_name(import.engine, &label, "Material");
    let material = import.engine.create(Kind::Material, &name)?;
    // `mat.node_tree.nodes.clear()` on the new material's default graph.
    let tree = import.engine.node_tree(material)?.ok_or_else(|| ShimError::missing("material node tree"))?;
    for node in import.engine.nodes(tree)? {
        import.engine.remove_node(tree, node)?;
    }
    if let Some(index) = index {
        import.materials.created.insert((index, color), material);
        let extras = json["extras"].clone();
        import.set_extras(material, &extras, &[])?;
        let double_sided = json["doubleSided"].as_bool().unwrap_or(false);
        import.engine.set_json(material, "use_backface_culling", json!(!double_sided))?;
        let method = if json["alphaMode"] == "BLEND" { "BLENDED" } else { "DITHERED" };
        import.engine.set_json(material, "surface_render_method", json!(method))?;
        let pbr = &json["pbrMetallicRoughness"];
        if !color
            && json["extensions"].get("KHR_materials_pbrSpecularGlossiness").is_none()
            && !pbr.is_null()
            && pbr["baseColorTexture"].is_null()
        {
            let factor = floats(&pbr["baseColorFactor"], [1.; 4]);
            import.engine.set_json(material, "diffuse_color", json!(factor))?;
        }
    }
    let mut builder = Builder { import, material, tree, json, vertex_color: color };
    if index.is_none() {
        let output = builder.node("ShaderNodeOutputMaterial", "Material Output", [0.; 2])?;
        let principled = builder.node("ShaderNodeBsdfPrincipled", "Principled BSDF", [-200., 0.])?;
        let out = builder.output(principled, 0)?;
        let surface = builder.input(output, 0)?;
        builder.link(out, surface)?;
        if color {
            let attribute = builder.node("ShaderNodeAttribute", "Attribute", [-400., 0.])?;
            builder.engine().set_str(attribute, "attribute_name", "Color")?;
            let out = builder.output(attribute, 0)?;
            let base = builder.input(principled, 0)?;
            builder.link(out, base)?;
        }
        return Ok(material);
    }
    if builder.json["extensions"].get("KHR_materials_unlit").is_some() {
        builder.unlit()?;
    } else if builder.json["extensions"].get("KHR_materials_pbrSpecularGlossiness").is_some() {
        builder.specular_glossiness()?;
    } else {
        builder.principled()?;
    }
    Ok(material)
}

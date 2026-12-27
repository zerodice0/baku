//! `material/extensions/`: the KHR material extensions and Blender's rules for them.

use super::graph::{self, PathRef, Sock};
use super::texture::{self, Kind};
use super::{PointerKind, Shader, Work};
use crate::native_assets_ops::gltf_export::Exporter;
use ba_protocol::CommandError;
use serde_json::{Map, Value, json};

const COAT_ROUGHNESS: f64 = 0.03;
const IOR: f64 = 1.5;
const FILM_IOR: f64 = 1.3;

pub(super) struct Extensions {
    pub map: Map<String, Value>,
}

struct Builder<'a, 'b, 'e> {
    x: &'a mut Exporter<'e>,
    shader: &'b Shader,
    work: &'b mut Work,
}

impl Builder<'_, '_, '_> {
    fn texture(
        &mut self,
        out: &mut Map<String, Value>,
        extension: &str,
        key: &str,
        primary: &Sock,
        sockets: &[Sock],
        kind: Kind,
    ) -> Result<(), CommandError> {
        let slot = format!("extensions/{extension}/{key}");
        if let Some(info) =
            texture::info(self.x, self.shader, self.work, &slot, primary, sockets, kind)?
        {
            out.insert(key.into(), info);
        }
        Ok(())
    }

    fn scalar_pointer(&mut self, extension: &str, key: &str, path: Option<PathRef>) {
        self.work
            .scalar(&format!("extensions/{extension}/{key}"), path);
    }

    /// An unlinked factor is written when it differs from `default`; a textured
    /// one is its constant multiplier.
    fn factor(
        &mut self,
        out: &mut Map<String, Value>,
        extension: &str,
        key: &str,
        socket: &Sock,
        default: f64,
    ) -> bool {
        let shader = self.shader;
        if !shader.linked(socket) {
            let value = shader.scalar(socket);
            if (value - default).abs() > 1e-5 {
                out.insert(key.into(), json!(value));
            }
            self.scalar_pointer(extension, key, Some(shader.graph.path_of(socket)));
            false
        } else if shader.has_image(Some(socket)) {
            let found = shader.graph.factor(socket);
            out.insert(
                key.into(),
                json!(found.as_ref().map_or(1.0, |f| f.0.scalar())),
            );
            self.scalar_pointer(extension, key, found.map(|f| f.1));
            true
        } else {
            false
        }
    }

    fn clearcoat(&mut self) -> Result<Map<String, Value>, CommandError> {
        const NAME: &str = "KHR_materials_clearcoat";
        let shader = self.shader;
        let mut out = Map::new();
        let weight = shader.socket("Coat Weight");
        let roughness = shader.socket("Coat Roughness");
        let textured = match &weight {
            Some(s) => self.factor(&mut out, NAME, "clearcoatFactor", s, 0.0),
            None => false,
        };
        let rough_textured = match &roughness {
            Some(s) => self.factor(
                &mut out,
                NAME,
                "clearcoatRoughnessFactor",
                s,
                COAT_ROUGHNESS,
            ),
            None => false,
        };
        let slots: Vec<Sock> = weight
            .clone()
            .filter(|_| textured)
            .into_iter()
            .chain(roughness.clone().filter(|_| rough_textured))
            .collect();
        if let Some(weight) = weight.filter(|_| textured) {
            self.texture(&mut out, NAME, "clearcoatTexture", &weight, &slots, Kind::Data)?;
        }
        if let Some(roughness) = roughness.filter(|_| rough_textured) {
            self.texture(
                &mut out,
                NAME,
                "clearcoatRoughnessTexture",
                &roughness,
                &slots,
                Kind::Data,
            )?;
        }
        if let Some(normal) = shader.socket("Coat Normal")
            && shader.has_image(Some(&normal))
        {
            self.texture(
                &mut out,
                NAME,
                "clearcoatNormalTexture",
                &normal,
                std::slice::from_ref(&normal),
                Kind::Normal,
            )?;
        }
        Ok(out)
    }

    fn transmission(&mut self) -> Result<Map<String, Value>, CommandError> {
        const NAME: &str = "KHR_materials_transmission";
        let mut out = Map::new();
        if let Some(socket) = self.shader.socket("Transmission Weight")
            && self.factor(&mut out, NAME, "transmissionFactor", &socket, 0.0)
        {
            self.texture(
                &mut out,
                NAME,
                "transmissionTexture",
                &socket,
                std::slice::from_ref(&socket),
                Kind::Data,
            )?;
        }
        Ok(out)
    }

    fn volume(&mut self) -> Result<Option<Map<String, Value>>, CommandError> {
        const NAME: &str = "KHR_materials_volume";
        let shader = self.shader;
        let Some(thickness) = shader.gltf("Thickness") else {
            return Ok(None);
        };
        let mut out = Map::new();
        if let Some(color) = shader.find("ShaderNodeVolumeAbsorption", "Color")
            && shader.graph.socket(&color).kind == graph::RGBA
        {
            out.insert("attenuationColor".into(), json!(shader.color(&color)));
            self.work.pointer(
                &format!("extensions/{NAME}/attenuationColor"),
                PointerKind::Color(shader.graph.path_of(&color)),
            );
        }
        if let Some(density) = shader.find("ShaderNodeVolumeAbsorption", "Density") {
            let value = shader.scalar(&density);
            if value != 0.0 {
                out.insert("attenuationDistance".into(), json!(1.0 / value));
            }
            self.work.pointer(
                &format!("extensions/{NAME}/attenuationDistance"),
                PointerKind::Attenuation(shader.graph.path_of(&density)),
            );
        }
        if !shader.linked(&thickness) {
            let value = shader.scalar(&thickness);
            if value == 0.0 {
                return Ok(None);
            }
            out.insert("thicknessFactor".into(), json!(value));
            self.scalar_pointer(NAME, "thicknessFactor", Some(shader.graph.path_of(&thickness)));
        } else if shader.has_image(Some(&thickness)) {
            let found = shader.graph.factor(&thickness);
            out.insert(
                "thicknessFactor".into(),
                json!(found.as_ref().map_or(1.0, |f| f.0.scalar())),
            );
            self.scalar_pointer(NAME, "thicknessFactor", found.map(|f| f.1));
            self.texture(
                &mut out,
                NAME,
                "thicknessTexture",
                &thickness,
                std::slice::from_ref(&thickness),
                Kind::Data,
            )?;
        }
        Ok(Some(out))
    }

    fn specular(&mut self) -> Result<Option<Map<String, Value>>, CommandError> {
        const NAME: &str = "KHR_materials_specular";
        let shader = self.shader;
        let (Some(level), Some(tint)) = (
            shader.socket("Specular IOR Level"),
            shader.socket("Specular Tint"),
        ) else {
            return Ok(None);
        };
        let mut out = Map::new();
        let amount;
        if !shader.linked(&level) {
            let fac = shader.scalar(&level) * 2.0;
            if fac < 1.0 {
                out.insert("specularFactor".into(), json!(fac));
            }
            amount = Some(fac);
            self.work.pointer(
                &format!("extensions/{NAME}/specularFactor"),
                PointerKind::Specular(shader.graph.path_of(&level)),
            );
        } else {
            let found = shader.graph.factor(&level);
            amount = found.as_ref().map(|f| f.0.scalar()).map(|f| {
                if f != 1.0 { f * 2.0 } else { f }
            });
            if let Some(fac) = amount.filter(|&f| f < 1.0) {
                out.insert("specularFactor".into(), json!(fac));
            }
            if let Some(f) = found {
                self.work.pointer(
                    &format!("extensions/{NAME}/specularFactor"),
                    PointerKind::Specular(f.1),
                );
            }
            if shader.has_image(Some(&level)) {
                self.texture(
                    &mut out,
                    NAME,
                    "specularTexture",
                    &level,
                    std::slice::from_ref(&level),
                    Kind::Data,
                )?;
            }
        }
        let over = amount.filter(|&f| f > 1.0);
        if !shader.linked(&tint) {
            let mut color = shader.color(&tint);
            if let Some(f) = over {
                color = color.map(|c| c * f);
            }
            if color != [1.0; 3] {
                out.insert("specularColorFactor".into(), json!(color));
            }
            self.work.pointer(
                &format!("extensions/{NAME}/specularColorFactor"),
                PointerKind::Color(shader.graph.path_of(&tint)),
            );
        } else {
            let found = shader.graph.factor(&tint);
            let color = match (&found, over) {
                (Some(c), Some(f)) => Some(c.0.color().map(|v| v * f)),
                (Some(c), None) => Some(c.0.color()),
                (None, Some(f)) => Some([f; 3]),
                (None, None) => None,
            };
            if let Some(color) = color.filter(|&c| c != [1.0; 3]) {
                out.insert("specularColorFactor".into(), json!(color));
            }
            if let Some(f) = found {
                self.work.pointer(
                    &format!("extensions/{NAME}/specularColorFactor"),
                    PointerKind::Color(f.1),
                );
            }
            if shader.has_image(Some(&tint)) {
                self.texture(
                    &mut out,
                    NAME,
                    "specularColorTexture",
                    &tint,
                    std::slice::from_ref(&tint),
                    Kind::Default,
                )?;
            }
        }
        Ok(Some(out))
    }

    fn sheen(&mut self) -> Result<Option<Map<String, Value>>, CommandError> {
        const NAME: &str = "KHR_materials_sheen";
        let shader = self.shader;
        let (Some(tint), Some(roughness), Some(weight)) = (
            shader.socket("Sheen Tint"),
            shader.socket("Sheen Roughness"),
            shader.socket("Sheen Weight"),
        ) else {
            return Ok(None);
        };
        if !shader.linked(&weight) && shader.scalar(&weight) == 0.0 {
            return Ok(None);
        }
        let mut out = Map::new();
        if !shader.linked(&tint) {
            let color = shader.color(&tint);
            if color != [0.0; 3] {
                out.insert("sheenColorFactor".into(), json!(color));
            }
            self.work.pointer(
                &format!("extensions/{NAME}/sheenColorFactor"),
                PointerKind::Color(shader.graph.path_of(&tint)),
            );
        } else {
            let found = shader.graph.factor(&tint);
            let color = found.as_ref().map_or([1.0; 3], |f| f.0.color());
            if color != [0.0; 3] {
                out.insert("sheenColorFactor".into(), json!(color));
            }
            if let Some(f) = found {
                self.work.pointer(
                    &format!("extensions/{NAME}/sheenColorFactor"),
                    PointerKind::Color(f.1),
                );
            }
            if shader.has_image(Some(&tint)) {
                self.texture(
                    &mut out,
                    NAME,
                    "sheenColorTexture",
                    &tint,
                    std::slice::from_ref(&tint),
                    Kind::Default,
                )?;
            }
        }
        if !shader.linked(&roughness) {
            let value = shader.scalar(&roughness);
            if value != 0.0 {
                out.insert("sheenRoughnessFactor".into(), json!(value));
            }
            self.scalar_pointer(NAME, "sheenRoughnessFactor", Some(shader.graph.path_of(&roughness)));
        } else {
            let found = shader.graph.factor(&roughness);
            let value = found.as_ref().map_or(1.0, |f| f.0.scalar());
            if value != 0.0 {
                out.insert("sheenRoughnessFactor".into(), json!(value));
            }
            self.scalar_pointer(NAME, "sheenRoughnessFactor", found.map(|f| f.1));
            if shader.has_image(Some(&roughness)) {
                self.texture(
                    &mut out,
                    NAME,
                    "sheenRoughnessTexture",
                    &roughness,
                    std::slice::from_ref(&roughness),
                    Kind::Data,
                )?;
            }
        }
        Ok(Some(out))
    }

    fn anisotropy(&mut self) -> Result<Option<Map<String, Value>>, CommandError> {
        const NAME: &str = "KHR_materials_anisotropy";
        let shader = self.shader;
        let (Some(strength), Some(rotation), Some(tangent)) = (
            shader.socket("Anisotropic"),
            shader.socket("Anisotropic Rotation"),
            shader.socket("Tangent"),
        ) else {
            return Ok(None);
        };
        let turns = std::f64::consts::TAU;
        let mut out = Map::new();
        if !shader.linked(&strength) && !shader.linked(&rotation) {
            let value = shader.scalar(&strength);
            if value != 0.0 {
                out.insert("anisotropyStrength".into(), json!(value));
            }
            let angle = shader.scalar(&rotation) * turns;
            if angle != 0.0 {
                out.insert("anisotropyRotation".into(), json!(angle));
            }
            self.scalar_pointer(NAME, "anisotropyStrength", Some(shader.graph.path_of(&strength)));
            self.work.pointer(
                &format!("extensions/{NAME}/anisotropyRotation"),
                PointerKind::Rotation(shader.graph.path_of(&rotation)),
            );
            return Ok(Some(out));
        }
        let Some(found) = anisotropy_nodes(shader, &strength, &rotation, &tangent) else {
            // Grayscale strength and rotation textures pack into one.
            let primary = if shader.has_image(Some(&strength)) {
                strength.clone()
            } else {
                rotation.clone()
            };
            let sockets = [strength.clone(), rotation.clone(), tangent];
            let mut textured = Map::new();
            self.texture(
                &mut textured,
                NAME,
                "anisotropyTexture",
                &primary,
                &sockets,
                Kind::Anisotropy,
            )?;
            let Some(info) = textured.remove("anisotropyTexture") else {
                return Ok(None);
            };
            match shader.graph.factor(&strength) {
                None => {
                    out.insert("anisotropyStrength".into(), json!(1.0));
                }
                Some((value, path)) => {
                    if value.scalar() != 0.0 {
                        out.insert("anisotropyStrength".into(), json!(value.scalar()));
                    }
                    self.scalar_pointer(NAME, "anisotropyStrength", Some(path));
                }
            }
            if let Some((value, path)) = shader.graph.factor(&rotation) {
                if value.scalar() != 0.0 {
                    out.insert("anisotropyRotation".into(), json!(value.scalar() * turns));
                }
                self.work.pointer(
                    &format!("extensions/{NAME}/anisotropyRotation"),
                    PointerKind::Rotation(path),
                );
            }
            out.insert("anisotropyTexture".into(), info);
            return Ok(Some(out));
        };
        if let Some((value, path)) = found.strength
            && value != 0.0
        {
            out.insert("anisotropyStrength".into(), json!(value));
            self.scalar_pointer(NAME, "anisotropyStrength", Some(path));
        }
        if let Some((value, path)) = found.rotation
            && value != 0.0
        {
            out.insert("anisotropyRotation".into(), json!(value));
            self.scalar_pointer(NAME, "anisotropyRotation", Some(path));
        }
        self.texture(
            &mut out,
            NAME,
            "anisotropyTexture",
            &found.texture,
            std::slice::from_ref(&found.texture),
            Kind::Data,
        )?;
        Ok(Some(out))
    }

    fn iridescence(&mut self) -> Result<Option<Map<String, Value>>, CommandError> {
        const NAME: &str = "KHR_materials_iridescence";
        let shader = self.shader;
        let (Some(thickness), Some(factor), Some(minimum)) = (
            shader.socket("Thin Film Thickness"),
            shader.gltf("Iridescence Factor"),
            shader.gltf("Iridescence Thickness Minimum"),
        ) else {
            return Ok(None);
        };
        let mut out = Map::new();
        if let Some(ior) = shader.socket("Thin Film IOR") {
            let value = shader.scalar(&ior);
            if (value - FILM_IOR).abs() > 0.0001 {
                out.insert("iridescenceIor".into(), json!(value));
            }
            self.scalar_pointer(NAME, "iridescenceIor", Some(shader.graph.path_of(&ior)));
        }
        if let Some((value, path)) = shader.graph.factor(&factor) {
            if value.scalar() != 0.0 {
                out.insert("iridescenceFactor".into(), json!(value.scalar()));
            }
            self.scalar_pointer(NAME, "iridescenceFactor", Some(path));
        }
        if shader.has_image(Some(&factor)) {
            self.texture(
                &mut out,
                NAME,
                "iridescenceTexture",
                &factor,
                std::slice::from_ref(&factor),
                Kind::Data,
            )?;
        }
        if !shader.linked(&thickness) {
            let value = shader.scalar(&thickness);
            if (value - 400.0).abs() > 0.0001 {
                out.insert("iridescenceThicknessMaximum".into(), json!(value));
            }
            self.scalar_pointer(
                NAME,
                "iridescenceThicknessMaximum",
                Some(shader.graph.path_of(&thickness)),
            );
        } else if let Some(found) = film_texture(shader, &thickness, &minimum) {
            if (found.maximum - 400.0).abs() > 0.0001 {
                out.insert("iridescenceThicknessMaximum".into(), json!(found.maximum));
            }
            if (found.minimum - 100.0).abs() > 0.0001 {
                out.insert("iridescenceThicknessMinimum".into(), json!(found.minimum));
            }
            self.texture(
                &mut out,
                NAME,
                "iridescenceThicknessTexture",
                &found.texture,
                std::slice::from_ref(&found.texture),
                Kind::Data,
            )?;
        } else if let Some((value, path)) = shader.graph.factor(&thickness) {
            if value.scalar() != 400.0 {
                out.insert("iridescenceThicknessMaximum".into(), json!(value.scalar()));
            }
            self.scalar_pointer(NAME, "iridescenceThicknessMaximum", Some(path));
        }
        Ok(Some(out))
    }
}

pub(super) fn gather(
    x: &mut Exporter<'_>,
    shader: &Shader,
    work: &mut Work,
    emissive: Option<[f64; 3]>,
) -> Result<Extensions, CommandError> {
    let mut b = Builder { x, shader, work };
    let mut map = Map::new();
    let mut add = |name: &str, value: Option<Map<String, Value>>| {
        if let Some(value) = value {
            map.insert(name.into(), Value::Object(value));
        }
    };
    add("KHR_materials_clearcoat", Some(b.clearcoat()?));
    add("KHR_materials_transmission", Some(b.transmission()?));
    let strength = emissive
        .map(|f| f[0].max(f[1]).max(f[2]))
        .filter(|&top| top > 1.0)
        .map(|top| {
            let mut out = Map::new();
            out.insert("emissiveStrength".into(), json!(top));
            out
        });
    add(
        "KHR_materials_emissive_strength",
        Some(strength.unwrap_or_default()),
    );
    add("KHR_materials_volume", b.volume()?);
    add("KHR_materials_specular", b.specular()?);
    add("KHR_materials_sheen", b.sheen()?);
    let anisotropy = b.anisotropy()?;
    add("KHR_materials_anisotropy", anisotropy);
    add("KHR_materials_iridescence", b.iridescence()?);
    if map.contains_key("KHR_materials_volume")
        && let Some(socket) = shader.gltf("Dispersion")
    {
        let value = shader.scalar(&socket);
        let mut out = Map::new();
        if value != 0.0 {
            out.insert("dispersion".into(), json!(value));
        }
        work.scalar(
            "extensions/KHR_materials_dispersion/dispersion",
            Some(shader.graph.path_of(&socket)),
        );
        map.insert("KHR_materials_dispersion".into(), Value::Object(out));
    }
    // IOR is only meaningful with transmission, volume or specular.
    if let Some(socket) = shader.socket("IOR")
        && !shader.linked(&socket)
        && [
            "KHR_materials_transmission",
            "KHR_materials_volume",
            "KHR_materials_specular",
        ]
        .iter()
        .any(|e| map.contains_key(*e))
    {
        let value = shader.scalar(&socket);
        let mut out = Map::new();
        if value != IOR {
            out.insert("ior".into(), json!(value));
        }
        work.scalar(
            "extensions/KHR_materials_ior/ior",
            Some(shader.graph.path_of(&socket)),
        );
        map.insert("KHR_materials_ior".into(), Value::Object(out));
    }
    Ok(Extensions { map })
}

pub(super) struct Anisotropy {
    strength: Option<(f64, PathRef)>,
    rotation: Option<(f64, PathRef)>,
    texture: Sock,
}

/// The node setup the importer builds for an anisotropy texture.
pub(super) fn anisotropy_nodes(
    shader: &Shader,
    strength: &Sock,
    rotation: &Sock,
    tangent: &Sock,
) -> Option<Anisotropy> {
    let graph = &shader.graph;
    let tangent_node = graph.previous(tangent)?;
    if graph.idname(&tangent_node) != "ShaderNodeTangent"
        || graph.string(tangent_node.tree, tangent_node.node, "direction_type") != "UV_MAP"
        || !shader.linked(strength)
        || !shader.linked(rotation)
    {
        return None;
    }
    let math = |nav: &graph::Nav, operation: &str| {
        graph.idname(nav) == "ShaderNodeMath"
            && graph.string(nav.tree, nav.node, "operation") == operation
    };
    let multiply = graph.previous(strength).filter(|n| math(n, "MULTIPLY"))?;
    let z = graph.input_of(&multiply, 0);
    let separate = graph.previous(&z)?;
    if graph.idname(&separate) != "ShaderNodeSeparateXYZ"
        || graph.socket(&graph.previous_socket(&z)?).identifier != "Z"
    {
        return None;
    }
    let forward = |from: &graph::Nav, output: usize| -> Option<Sock> {
        // The node one link forward of an output, and the input it enters.
        shader.consumer(from, output)
    };
    let arctan = forward(&separate, 0)?;
    let arctan_nav = graph.nav(&arctan);
    if !math(&arctan_nav, "ARCTAN2") {
        return None;
    }
    for (input, axis) in [(0, "Y"), (1, "X")] {
        let from = graph.previous_socket(&graph.input_of(&arctan_nav, input))?;
        if graph.socket(&from).identifier != axis {
            return None;
        }
    }
    let add = forward(&arctan_nav, 0)?;
    let add_nav = graph.nav(&add);
    if !math(&add_nav, "ADD") {
        return None;
    }
    let divide = forward(&add_nav, 0)?;
    let divide_nav = graph.nav(&divide);
    if !math(&divide_nav, "DIVIDE")
        || (shader.scalar(&graph.input_of(&divide_nav, 1)) - 6.283185).abs() > 0.0001
    {
        return None;
    }
    let target = forward(&divide_nav, 0)?;
    if graph.socket(&target).identifier != "Anisotropic Rotation"
        || graph.node(target.tree, target.node).idname != "ShaderNodeBsdfPrincipled"
    {
        return None;
    }
    let multiply_add = graph.previous(&graph.input_of(&separate, 0))?;
    if graph.idname(&multiply_add) != "ShaderNodeVectorMath"
        || graph.string(multiply_add.tree, multiply_add.node, "operation") != "MULTIPLY_ADD"
        || shader.color(&graph.input_of(&multiply_add, 1)) != [2.0, 2.0, 1.0]
        || shader.color(&graph.input_of(&multiply_add, 2)) != [-1.0, -1.0, 0.0]
    {
        return None;
    }
    let texture = graph.input_of(&multiply_add, 0);
    if graph.previous(&texture).map(|n| graph.idname(&n) == "ShaderNodeTexImage") != Some(true)
        || !shader.has_image(Some(&texture))
    {
        return None;
    }
    let constant = |nav: &graph::Nav, input: usize| {
        graph
            .constant(&graph.nav(&graph.input_of(nav, input)), None)
            .map(|(v, p)| (v.scalar(), p))
    };
    Some(Anisotropy {
        strength: constant(&multiply, 1),
        rotation: constant(&add_nav, 1),
        texture,
    })
}

struct Film {
    minimum: f64,
    maximum: f64,
    texture: Sock,
}

/// A thickness mixed between two Value nodes by a texture channel.
fn film_texture(shader: &Shader, thickness: &Sock, minimum: &Sock) -> Option<Film> {
    let graph = &shader.graph;
    let mix = graph.previous(thickness)?;
    if graph.idname(&mix) != "ShaderNodeMix"
        || graph.string(mix.tree, mix.node, "data_type") != "FLOAT"
    {
        return None;
    }
    let input = |id: &str| {
        graph
            .input_id(mix.tree, mix.node, id)
            .map(|i| graph.input_of(&mix, i))
    };
    let separate = graph.previous(&input("Factor_Float")?)?;
    if graph.idname(&separate) != "ShaderNodeSeparateColor" {
        return None;
    }
    let texture = graph.input_of(&separate, 0);
    if graph.idname(&graph.previous(&texture)?) != "ShaderNodeTexImage" {
        return None;
    }
    let low = graph.previous(&input("A_Float")?)?;
    let high = graph.previous(&input("B_Float")?)?;
    let user = graph.previous(minimum)?;
    if graph.idname(&low) != "ShaderNodeValue"
        || graph.idname(&high) != "ShaderNodeValue"
        || (user.tree, user.node) != (low.tree, low.node)
    {
        return None;
    }
    let value = |nav: &graph::Nav| {
        graph
            .node(nav.tree, nav.node)
            .outputs
            .first()
            .and_then(|s| graph.value(s))
            .map(graph::Constant::scalar)
    };
    Some(Film {
        minimum: value(&low)?,
        maximum: value(&high)?,
        texture,
    })
}

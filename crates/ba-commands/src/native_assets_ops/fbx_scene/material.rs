//! `fbx_import_material.cc`: a Principled BSDF with the material's values and
//! one Image Texture node per textured input.
use super::{Import, name_or};
use ba_core::dom::{Handle, Kind, Result as DomResult, ShimError};
use serde_json::json;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const LOC_TEXCOORD: f32 = -880.;
const LOC_MAPPING: f32 = -680.;
const LOC_IMAGE: f32 = -480.;
const LOC_NORMAL: f32 = -200.;
const LOC_TOP: f32 = 300.;
const LOC_STEP: f32 = 300.;

struct Graph<'i, 'a> {
    import: &'i mut Import<'a>,
    tree: Handle,
}

impl Graph<'_, '_> {
    fn node(&mut self, idname: &str, name: &str, location: [f32; 2]) -> DomResult<Handle> {
        let node = self.import.engine.create_node_at(self.tree, idname, name, location)?;
        self.import.engine.populate_stock_node_sockets(self.tree, node)?;
        Ok(node)
    }

    fn socket(&mut self, sockets: Vec<Handle>, name: &str) -> DomResult<Handle> {
        for &socket in &sockets {
            if self.import.engine.value(socket)?.string("identifier") == name {
                return Ok(socket);
            }
        }
        for &socket in &sockets {
            if self.import.engine.value(socket)?.string("name") == name {
                return Ok(socket);
            }
        }
        Err(ShimError::missing(format!("node socket {name}")))
    }

    fn input(&mut self, node: Handle, name: &str) -> DomResult<Handle> {
        let sockets = self.import.engine.inputs(node)?;
        self.socket(sockets, name)
    }

    fn link(&mut self, from: Handle, output: &str, to: Handle, input: &str) -> DomResult<()> {
        let outputs = self.import.engine.outputs(from)?;
        let output = self.socket(outputs, output)?;
        let input = self.input(to, input)?;
        self.import.engine.create_link(self.tree, from, output, to, input)?;
        Ok(())
    }

    /// The map's value, clamped, or `default` when the file has none.
    fn float(
        &mut self,
        bsdf: Handle,
        map: &ufbx::MaterialMap,
        socket: &str,
        default: f64,
        range: [f64; 2],
        multiplier: f64,
    ) -> DomResult<f64> {
        if !map.has_value {
            return Ok(default * multiplier);
        }
        let value = (map.value_vec4.x * multiplier).clamp(range[0], range[1]);
        let socket = self.input(bsdf, socket)?;
        self.import.engine.set_socket_float(socket, value as f32)?;
        Ok(value)
    }

    fn unit(&mut self, bsdf: Handle, map: &ufbx::MaterialMap, socket: &str, default: f64) -> DomResult<f64> {
        self.float(bsdf, map, socket, default, [0., 1.], 1.)
    }

    fn color(
        &mut self,
        bsdf: Handle,
        map: &ufbx::MaterialMap,
        socket: &str,
        default: f32,
        max: f64,
    ) -> DomResult<[f32; 3]> {
        if !map.has_value || map.value_components < 3 {
            return Ok([default; 3]);
        }
        let v = map.value_vec4;
        let value = [v.x, v.y, v.z].map(|c| c.clamp(0., max) as f32);
        let socket = self.input(bsdf, socket)?;
        self.import.engine.set_socket_color(socket, [value[0], value[1], value[2], 1.])?;
        Ok(value)
    }

    fn values(&mut self, bsdf: Handle, material: Handle, source: &ufbx::Material) -> DomResult<()> {
        let pbr = &source.pbr;
        let base = self.color(bsdf, &pbr.base_color, "Base Color", 0.8, 1.)?;
        self.import.engine.set_json(material, "diffuse_color", json!([base[0], base[1], base[2], 1.]))?;
        let roughness = self.unit(bsdf, &pbr.roughness, "Roughness", 0.5)?;
        self.import.engine.set_json(material, "roughness", json!(roughness))?;
        let metallic = self.unit(bsdf, &pbr.metalness, "Metallic", 0.)?;
        self.import.engine.set_json(material, "metallic", json!(metallic))?;
        self.float(bsdf, &pbr.specular_ior, "IOR", 1.5, [1., 1000.], 1.)?;
        self.unit(bsdf, &pbr.opacity, "Alpha", 1.)?;
        self.unit(bsdf, &pbr.diffuse_roughness, "Diffuse Roughness", 0.)?;
        self.unit(bsdf, &pbr.subsurface_factor, "Subsurface Weight", 0.)?;
        self.unit(bsdf, &pbr.subsurface_scale, "Subsurface Scale", 0.05)?;
        self.unit(bsdf, &pbr.subsurface_anisotropy, "Subsurface Anisotropy", 0.)?;
        if source.features.specular.enabled {
            let specular = self.float(bsdf, &pbr.specular_factor, "Specular IOR Level", 0.25, [0., 1.], 2.)?;
            self.import.engine.set_json(material, "specular_intensity", json!(specular.min(1.)))?;
            self.color(bsdf, &pbr.specular_color, "Specular Tint", 1., 1.)?;
            self.unit(bsdf, &pbr.specular_anisotropy, "Anisotropic", 0.)?;
            self.unit(bsdf, &pbr.specular_rotation, "Anisotropic Rotation", 0.)?;
        }
        if matches!(
            source.shader_type,
            ufbx::ShaderType::OslStandardSurface
                | ufbx::ShaderType::ArnoldStandardSurface
                | ufbx::ShaderType::E3DsMaxPhysicalMaterial
                | ufbx::ShaderType::E3DsMaxPbrMetalRough
                | ufbx::ShaderType::E3DsMaxPbrSpecGloss
                | ufbx::ShaderType::GltfMaterial
                | ufbx::ShaderType::BlenderPhong
        ) && source.features.transmission.enabled
        {
            self.unit(bsdf, &pbr.transmission_factor, "Transmission Weight", 0.)?;
        }
        if source.features.coat.enabled {
            self.unit(bsdf, &pbr.coat_factor, "Coat Weight", 0.)?;
            self.unit(bsdf, &pbr.coat_roughness, "Coat Roughness", 0.03)?;
            self.float(bsdf, &pbr.coat_ior, "Coat IOR", 1.5, [1., 4.], 1.)?;
            self.color(bsdf, &pbr.coat_color, "Coat Tint", 1., 1.)?;
        }
        if source.features.sheen.enabled {
            self.unit(bsdf, &pbr.sheen_factor, "Sheen Weight", 0.)?;
            self.unit(bsdf, &pbr.sheen_roughness, "Sheen Roughness", 0.5)?;
            self.color(bsdf, &pbr.sheen_color, "Sheen Tint", 1., 1.)?;
        }
        self.float(bsdf, &pbr.emission_factor, "Emission Strength", 0., [0., 1e6], 1.)?;
        self.color(bsdf, &pbr.emission_color, "Emission Color", 0., 1e6)?;
        self.float(bsdf, &pbr.thin_film_thickness, "Thin Film Thickness", 0., [0., 1e5], 1.)?;
        self.float(bsdf, &pbr.thin_film_ior, "Thin Film IOR", 1.33, [1., 1000.], 1.)?;
        Ok(())
    }

    fn textures(&mut self, bsdf: Handle, source: &ufbx::Material) -> DomResult<()> {
        let pbr = &source.pbr;
        let fbx = &source.fbx;
        // The PBR mapping first, then the legacy FBX maps, as the Python
        // importer took them.
        let slots: [(&ufbx::MaterialMap, &str); 32] = [
            (&pbr.base_color, "Base Color"),
            (&pbr.roughness, "Roughness"),
            (&pbr.metalness, "Metallic"),
            (&pbr.diffuse_roughness, "Diffuse Roughness"),
            (&pbr.specular_factor, "Specular IOR Level"),
            (&pbr.specular_color, "Specular Tint"),
            (&pbr.specular_ior, "IOR"),
            (&pbr.specular_anisotropy, "Anisotropic"),
            (&pbr.specular_rotation, "Anisotropic Rotation"),
            (&pbr.transmission_factor, "Transmission Weight"),
            (&pbr.subsurface_factor, "Subsurface Weight"),
            (&pbr.subsurface_scale, "Subsurface Scale"),
            (&pbr.subsurface_anisotropy, "Subsurface Anisotropy"),
            (&pbr.sheen_factor, "Sheen Weight"),
            (&pbr.sheen_color, "Sheen Tint"),
            (&pbr.sheen_roughness, "Sheen Roughness"),
            (&pbr.coat_factor, "Coat Weight"),
            (&pbr.coat_color, "Coat Tint"),
            (&pbr.coat_roughness, "Coat Roughness"),
            (&pbr.coat_ior, "Coat IOR"),
            (&pbr.coat_normal, "Coat Normal"),
            (&pbr.thin_film_thickness, "Thin Film Thickness"),
            (&pbr.thin_film_ior, "Thin Film IOR"),
            (&pbr.emission_factor, "Emission Strength"),
            (&pbr.emission_color, "Emission Color"),
            (&pbr.opacity, "Alpha"),
            (&pbr.normal_map, "Normal"),
            (&pbr.tangent_map, "Tangent"),
            (&fbx.transparency_factor, "Alpha"),
            (&fbx.transparency_color, "Alpha"),
            (&fbx.bump, "Normal"),
            (&fbx.reflection_factor, "Metallic"),
        ];
        let mut y = LOC_TOP;
        let mut done: HashSet<&str> = HashSet::new();
        for (map, socket) in slots {
            if done.contains(socket) || !map.texture_enabled {
                continue;
            }
            let Some(texture) = map.texture.as_ref() else { continue };
            self.texture(bsdf, source, texture, socket, y, &mut done)?;
            y -= LOC_STEP;
        }
        if self.import.options.legacy && !done.contains("Normal") {
            self.normal_map(bsdf, source, y)?;
        }
        Ok(())
    }

    fn texture<'s>(
        &mut self,
        bsdf: Handle,
        source: &ufbx::Material,
        texture: &ufbx::Texture,
        socket: &'s str,
        y: f32,
        done: &mut HashSet<&'s str>,
    ) -> DomResult<()> {
        let (image, has_alpha) = self.image(texture)?;
        if !matches!(socket, "Base Color" | "Specular Tint" | "Sheen Tint" | "Coat Tint" | "Emission Color") {
            self.import.engine.set_json(image, "colorspace_settings.name", json!("Non-Color"))?;
        }
        let node = self.node("ShaderNodeTexImage", "Image Texture", [LOC_IMAGE, y])?;
        self.import.engine.set_ptr(node, "image", Some(image))?;
        let clamp = texture.wrap_u == ufbx::WrapMode::Clamp || texture.wrap_v == ufbx::WrapMode::Clamp;
        self.import.engine.set_json(node, "extension", json!(if clamp { "EXTEND" } else { "REPEAT" }))?;
        if texture.has_uv_transform {
            let uv = self.node("ShaderNodeUVMap", "UV Map", [LOC_TEXCOORD, y])?;
            let mapping = self.node("ShaderNodeMapping", "Mapping", [LOC_MAPPING, y])?;
            self.import.engine.set_json(mapping, "vector_type", json!("TEXTURE"))?;
            let transform = &texture.uv_transform;
            let t = transform.translation;
            let r = ufbx::quat_to_euler(transform.rotation, ufbx::RotationOrder::Xyz);
            let s = transform.scale;
            for (name, value) in [
                ("Location", [t.x, t.y, t.z]),
                // `ufbx`'s degrees go into the socket's radians, as Blender does.
                ("Rotation", [-r.x, -r.y, -r.z]),
                ("Scale", [1. / s.x, 1. / s.y, 1. / s.z]),
            ] {
                let input = self.input(mapping, name)?;
                self.import.engine.set_socket_vector(input, value.map(|v| v as f32))?;
            }
            self.link(uv, "UV", mapping, "Vector")?;
            self.link(mapping, "Vector", node, "Vector")?;
        }
        done.insert(socket);
        if socket == "Normal" {
            let normal = self.normal_map(bsdf, source, y)?;
            self.link(node, "Color", normal, "Color")?;
        } else {
            self.link(node, "Color", bsdf, socket)?;
            if socket == "Base Color" && !done.contains("Alpha") && has_alpha {
                self.link(node, "Alpha", bsdf, "Alpha")?;
                done.insert("Alpha");
            }
        }
        Ok(())
    }

    fn normal_map(&mut self, bsdf: Handle, source: &ufbx::Material, y: f32) -> DomResult<Handle> {
        let normal = self.node("ShaderNodeNormalMap", "Normal Map", [LOC_NORMAL, y])?;
        self.link(normal, "Normal", bsdf, "Normal")?;
        let strength = if source.fbx.bump_factor.has_value { source.fbx.bump_factor.value_vec4.x } else { 1. };
        let input = self.input(normal, "Strength")?;
        self.import.engine.set_socket_float(input, strength as f32)?;
        Ok(normal)
    }

    /// The image of a texture, loaded once per file, and whether it has alpha.
    fn image(&mut self, texture: &ufbx::Texture) -> DomResult<(Handle, bool)> {
        let filename: &str = &texture.filename;
        let absolute: &str = &texture.absolute_filename;
        let mut content: &[u8] = &texture.content;
        let mut element: &str = &texture.element.name;
        let (requested, found) = if self.import.options.legacy {
            let video = texture.video.as_ref();
            let path = |relative: &str, absolute: &str, fallback: &str| {
                let path = if relative.is_empty() { name_or(absolute, fallback) } else { relative };
                let path = path.replace('\\', "/");
                if relative.is_empty() {
                    PathBuf::from(path)
                } else {
                    self.import.dir.join(path.trim_start_matches('/'))
                }
            };
            let requested = path(&texture.relative_filename, absolute, element);
            if let Some(video) = video
                && path(&video.relative_filename, &video.absolute_filename, &video.element.name) == requested
            {
                element = &video.element.name;
                if !video.content.is_empty() {
                    content = &video.content;
                }
            }
            let found = self.locate_legacy(&requested);
            (requested, found)
        } else {
            (PathBuf::from(filename), self.locate(filename, absolute))
        };
        let path = found.as_ref().map_or_else(|| requested.clone(), |(path, _)| path.clone());
        let bytes: Option<&[u8]> = if !content.is_empty() {
            Some(content)
        } else {
            found.as_ref().map(|(_, bytes)| bytes.as_slice())
        };
        let (size, has_alpha) = bytes.map_or(((0, 0), false), image_info);
        let key = if self.import.options.legacy { requested } else { path.clone() };
        if let Some(&image) = self.import.map.images.get(&key) {
            return Ok((image, has_alpha));
        }
        let leaf = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let label = if self.import.options.legacy {
            element.rsplit(['/', '\\']).next().unwrap_or_default()
        } else {
            leaf
        };
        let name = super::id_name(self.import.engine, name_or(label, "Image"), "Image");
        let image = self.import.engine.create(Kind::Image, &name)?;
        self.import.engine.set_image_external_meta(image, &path.to_string_lossy(), size.0, size.1)?;
        if !content.is_empty() {
            self.import.engine.set_image_packed_bytes(image, content)?;
        } else if found.is_none() {
            self.import.warn(format!("missing image file: {filename}"));
        }
        self.import.map.images.insert(key, image);
        Ok((image, has_alpha))
    }

    /// The texture file: as named, beside the FBX, by its absolute path, or by
    /// ever longer tails of that path below the FBX's folder.
    fn locate(&mut self, filename: &str, absolute: &str) -> Option<(PathBuf, Vec<u8>)> {
        let filename = filename.replace('\\', "/");
        let absolute = absolute.replace('\\', "/");
        let dir = self.import.dir.clone();
        let mut candidates = vec![PathBuf::from(&filename), dir.join(&filename), PathBuf::from(&absolute)];
        let parts: Vec<&str> = absolute.split('/').filter(|p| !p.is_empty()).collect();
        for length in 1..parts.len() {
            candidates.push(dir.join(parts[parts.len() - length..].join("/")));
        }
        for candidate in candidates {
            if candidate.as_os_str().is_empty() || !candidate.is_file() {
                continue;
            }
            if let Some(found) = self.read(&candidate) {
                return Some(found);
            }
        }
        if self.import.options.image_search {
            let leaf = parts.last().copied().unwrap_or(&filename);
            if let Some(candidate) = search(&dir, leaf) {
                return self.read(&candidate);
            }
        }
        None
    }

    fn locate_legacy(&self, requested: &Path) -> Option<(PathBuf, Vec<u8>)> {
        let dir = &self.import.dir;
        let leaf = requested.file_name()?;
        for candidate in [requested.to_owned(), dir.join(requested), dir.join(leaf)] {
            if candidate.is_file()
                && let Some(found) = self.read(&candidate)
            {
                return Some(found);
            }
        }
        if self.import.options.image_search {
            let leaf = leaf.to_str()?;
            for root in [requested.parent().filter(|p| p.is_dir()), Some(dir.as_path())].into_iter().flatten() {
                if let Some(candidate) = search(root, leaf)
                    && let Some(found) = self.read(&candidate)
                {
                    return Some(found);
                }
            }
        }
        None
    }

    fn read(&self, path: &Path) -> Option<(PathBuf, Vec<u8>)> {
        let path = self.import.files.source(path).ok()?;
        let bytes = self.import.files.read(&path).ok()?;
        Some((path, bytes))
    }
}

fn search(dir: &Path, leaf: &str) -> Option<PathBuf> {
    let mut pending = vec![dir.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).ok()?.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                pending.push(entry.path());
            } else if entry.file_name().to_string_lossy().eq_ignore_ascii_case(leaf) {
                return Some(entry.path());
            }
        }
    }
    None
}

/// The pixel size, and whether the image carries an alpha channel.
fn image_info(bytes: &[u8]) -> ((u32, u32), bool) {
    use ::image::ImageDecoder;
    ::image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.into_decoder().ok())
        .map_or(((0, 0), false), |decoder| (decoder.dimensions(), decoder.color_type().has_alpha()))
}

pub(super) fn create(import: &mut Import, source: &ufbx::Material) -> DomResult<Handle> {
    let material = import.new_data(Kind::Material, &source.element.name, "Material")?;
    // Blender adds these nodes to the new material's default graph, which
    // holds the same two nodes; start from an empty one.
    let tree = import.engine.node_tree(material)?.ok_or_else(|| ShimError::missing("material node tree"))?;
    for node in import.engine.nodes(tree)? {
        import.engine.remove_node(tree, node)?;
    }
    let mut graph = Graph { import, tree };
    let bsdf = graph.node("ShaderNodeBsdfPrincipled", "Principled BSDF", [0., LOC_TOP])?;
    let output = graph.node("ShaderNodeOutputMaterial", "Material Output", [280., LOC_TOP])?;
    graph.values(bsdf, material, source)?;
    graph.textures(bsdf, source)?;
    graph.link(bsdf, "BSDF", output, "Surface")?;
    Ok(material)
}

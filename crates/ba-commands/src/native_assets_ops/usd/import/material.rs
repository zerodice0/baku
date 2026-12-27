//! `USDMaterialReader`: UsdPreviewSurface networks as Blender node graphs,
//! planned from the stage and written to the document later.
use super::values::{self, Props};
use super::{ImportOptions, MaterialPurpose, TextureCollision, TextureImport};
use openusd::{
    ar::Resolver as _,
    sdf,
    usd::{Attribute, CollectionAPI, Prim, Stage},
    vt::Value,
};
use serde_json::{Value as Json, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub(super) struct Node {
    pub idname: &'static str,
    pub name: &'static str,
    pub location: [f32; 2],
    pub floats: Vec<(&'static str, f32)>,
    pub vectors: Vec<(&'static str, [f32; 3])>,
    pub colors: Vec<(&'static str, [f32; 4])>,
    pub props: Vec<(&'static str, Json)>,
    pub image: Option<usize>,
}

pub(super) struct Link {
    pub from: usize,
    pub output: &'static str,
    pub to: usize,
    pub input: &'static str,
}

#[derive(Default)]
pub(super) struct Material {
    pub name: String,
    pub diffuse: Option<[f32; 3]>,
    pub metallic: Option<f32>,
    pub roughness: Option<f32>,
    pub nodes: Vec<Node>,
    pub links: Vec<Link>,
    pub displacement_both: bool,
    pub blended: bool,
    pub properties: Props,
    pub used: bool,
    /// Keep it through a save when nothing uses it.
    pub keep: bool,
}

pub(super) struct Image {
    pub name: String,
    pub filepath: String,
    pub packed: Option<Vec<u8>>,
    pub colorspace: String,
    pub udim_tiles: Vec<i64>,
    /// `usd_source_path` of a texture taken out of a package.
    pub source_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum MaterialRef {
    Planned(usize),
    Existing(String),
}

/// The materials and images the import creates, in creation order.
pub(super) struct Collector<'a> {
    pub materials: Vec<Material>,
    pub images: Vec<Image>,
    by_path: HashMap<sdf::Path, usize>,
    by_name: HashMap<String, usize>,
    images_by_path: HashMap<String, usize>,
    existing: &'a HashSet<String>,
}

const UDIM: [&str; 2] = ["<UDIM>", "%3CUDIM%3E"];

impl<'a> Collector<'a> {
    pub(super) fn new(existing: &'a HashSet<String>) -> Self {
        Self {
            materials: Vec::new(),
            images: Vec::new(),
            by_path: HashMap::new(),
            by_name: HashMap::new(),
            images_by_path: HashMap::new(),
            existing,
        }
    }

    fn find(&self, path: &sdf::Path, options: &ImportOptions) -> Option<MaterialRef> {
        if options.mtl_name_collision_make_unique {
            return self.by_path.get(path).map(|&i| MaterialRef::Planned(i));
        }
        let name = path.name().unwrap_or_default();
        if let Some(&i) = self.by_name.get(name) {
            return Some(MaterialRef::Planned(i));
        }
        self.existing.contains(name).then(|| MaterialRef::Existing(name.to_owned()))
    }

    /// The material for the prim at `path`, creating it on first use.
    pub(super) fn material(
        &mut self,
        source: &Source<'_>,
        path: &sdf::Path,
        warnings: &mut Vec<String>,
    ) -> Result<Option<MaterialRef>, String> {
        if let Some(found) = self.find(path, source.options) {
            if let MaterialRef::Planned(i) = &found {
                self.materials[*i].used = true;
            }
            return Ok(Some(found));
        }
        let index = self.add(source, path, warnings)?;
        if let Some(i) = index {
            self.materials[i].used = true;
        }
        Ok(index.map(MaterialRef::Planned))
    }

    /// `import_all_materials`: a material nothing binds keeps a fake user.
    pub(super) fn add_unbound(
        &mut self,
        source: &Source<'_>,
        path: &sdf::Path,
        warnings: &mut Vec<String>,
    ) -> Result<(), String> {
        if self.find(path, source.options).is_none()
            && let Some(index) = self.add(source, path, warnings)?
        {
            self.materials[index].keep = true;
        }
        Ok(())
    }

    fn add(
        &mut self,
        source: &Source<'_>,
        path: &sdf::Path,
        warnings: &mut Vec<String>,
    ) -> Result<Option<usize>, String> {
        let prim = source.stage.prim(path.clone()).map_err(|e| e.to_string())?;
        if !is_type(&prim, "Material")? {
            warnings.push(format!("Couldn't construct USD material from prim {path}"));
            return Ok(None);
        }
        let mut material = Material {
            name: path.name().unwrap_or("Material").to_owned(),
            properties: values::material_properties(&prim)?,
            ..Material::default()
        };
        if let Some(shader) = surface_source(source.stage, &prim, "outputs:surface")?
            && values::token(&shader, "info:id")?.as_deref() == Some("UsdPreviewSurface")
        {
            viewport(source.stage, &shader, &mut material)?;
            if source.options.import_usd_preview {
                Graph {
                    collector: self,
                    source,
                    material: &mut material,
                    placement: Placement::new(300.0),
                    warnings,
                }
                .preview(&prim, &shader)?;
            }
        }
        let index = self.materials.len();
        self.by_path.insert(path.clone(), index);
        self.by_name.entry(material.name.clone()).or_insert(index);
        self.materials.push(material);
        Ok(Some(index))
    }

    /// `BKE_image_load_exists`: one image per file.
    fn image(&mut self, key: String, make: impl FnOnce() -> Result<Option<Image>, String>) -> Result<Option<usize>, String> {
        if let Some(&index) = self.images_by_path.get(&key) {
            return Ok(Some(index));
        }
        let Some(image) = make()? else { return Ok(None) };
        let index = self.images.len();
        self.images.push(image);
        self.images_by_path.insert(key, index);
        Ok(Some(index))
    }

    /// The image of an environment or surface texture outside a preview network.
    pub(super) fn texture(
        &mut self,
        source: &Source<'_>,
        attr: &Attribute,
        colorspace: &str,
        warnings: &mut Vec<String>,
    ) -> Result<Option<usize>, String> {
        let Some(Value::AssetPath(asset)) = values::value(attr)? else {
            warnings.push(format!("{}: couldn't get the texture file", attr.path()));
            return Ok(None);
        };
        let resolved = source.asset(asset.resolved_path(), asset.asset_path());
        let Some(resolved) = resolved else {
            warnings.push(format!("Couldn't resolve image asset '{}'", asset.asset_path()));
            return Ok(None);
        };
        let index = self.load(source, &resolved, warnings)?;
        if let Some(index) = index {
            self.images[index].colorspace = colorspace.to_owned();
        }
        Ok(index)
    }

    /// Load `file`, taking it out of its package the way `import_textures_mode` asks.
    fn load(
        &mut self,
        source: &Source<'_>,
        file: &Asset,
        warnings: &mut Vec<String>,
    ) -> Result<Option<usize>, String> {
        let options = source.options;
        match file {
            Asset::File(path) => {
                let key = path.to_string_lossy().into_owned();
                let udim = UDIM.iter().any(|p| key.contains(p));
                let tiles = if udim { disk_tiles(path) } else { Vec::new() };
                if tiles.is_empty() && !path.is_file() {
                    warnings.push(format!("Couldn't open image file '{key}' for Texture Image node"));
                    return Ok(None);
                }
                self.image(key.clone(), || {
                    Ok(Some(Image {
                        name: file_name(&key),
                        filepath: key.clone(),
                        packed: None,
                        colorspace: String::new(),
                        udim_tiles: tiles,
                        source_path: None,
                    }))
                })
            }
            Asset::Packaged { id, display } => {
                if options.import_textures_mode == TextureImport::None {
                    warnings.push(format!("Couldn't open image file '{display}' for Texture Image node"));
                    return Ok(None);
                }
                let display = display.clone();
                let id = id.clone();
                let udim = UDIM.iter().any(|p| display.contains(p));
                let tiles: Vec<(i64, String)> = if udim {
                    (1001..=2000)
                        .filter_map(|n: i64| {
                            let tile = UDIM.iter().fold(id.clone(), |s, p| s.replace(p, &n.to_string()));
                            source.bytes(&tile).is_ok().then_some((n, tile))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let name = file_name(display.trim_end_matches(']'));
                let inner = id.rsplit_once('[').map_or(id.as_str(), |(_, inner)| inner.trim_end_matches(']'));
                let inner_name = file_name(inner);
                match options.import_textures_mode {
                    TextureImport::Pack => {
                        let bytes = match tiles.first() {
                            Some((_, tile)) => source.bytes(tile)?,
                            None => match source.bytes(&id) {
                                Ok(bytes) => bytes,
                                Err(e) => {
                                    warnings.push(e);
                                    return Ok(None);
                                }
                            },
                        };
                        self.image(display.clone(), || {
                            Ok(Some(Image {
                                name,
                                filepath: inner_name.clone(),
                                packed: Some(bytes),
                                colorspace: String::new(),
                                udim_tiles: tiles.iter().map(|t| t.0).collect(),
                                source_path: Some(display.clone()),
                            }))
                        })
                    }
                    _ => {
                        let Some(dir) = source.textures_dir(warnings) else { return Ok(None) };
                        std::fs::create_dir_all(&dir).map_err(|e| {
                            format!("Couldn't create texture import directory {}: {e}", dir.display())
                        })?;
                        let copy = |name: &str, id: &str| -> Result<PathBuf, String> {
                            let target = dir.join(name);
                            if options.tex_name_collision_mode == TextureCollision::UseExisting && target.exists() {
                                return Ok(target);
                            }
                            std::fs::write(&target, source.bytes(id)?)
                                .map_err(|e| format!("Couldn't write texture {}: {e}", target.display()))?;
                            Ok(target)
                        };
                        let target = if tiles.is_empty() {
                            copy(&inner_name, &id)?
                        } else {
                            for (n, tile) in &tiles {
                                let tile_name = UDIM.iter().fold(inner_name.clone(), |s, p| s.replace(p, &n.to_string()));
                                copy(&tile_name, tile)?;
                            }
                            dir.join(&inner_name)
                        };
                        let key = target.to_string_lossy().into_owned();
                        self.image(key.clone(), || {
                            Ok(Some(Image {
                                name: file_name(&key),
                                filepath: key.clone(),
                                packed: None,
                                colorspace: String::new(),
                                udim_tiles: tiles.iter().map(|t| t.0).collect(),
                                source_path: Some(display.clone()),
                            }))
                        })
                    }
                }
            }
        }
    }
}

/// A resolved asset: a file on disk, or an entry inside a USDZ package.
pub(super) enum Asset {
    File(PathBuf),
    Packaged { id: String, display: String },
}

pub(super) const RESOLVER_ROOT: &str = "/baku-usd/";

/// What material and volume reading needs of the open stage.
pub(super) struct Source<'a> {
    pub stage: &'a Stage,
    pub registry: &'a sdf::LayerRegistry,
    pub options: &'a ImportOptions,
    pub dir: &'a Path,
    /// The saved blend file's directory, for `//` paths.
    pub blend_dir: Option<&'a Path>,
}

impl Source<'_> {
    pub(super) fn path(&self, id: &str) -> PathBuf {
        match id.strip_prefix(RESOLVER_ROOT) {
            Some(rel) => self.dir.join(rel),
            None => PathBuf::from(id),
        }
    }

    pub(super) fn asset(&self, resolved: Option<&str>, authored: &str) -> Option<Asset> {
        match resolved.filter(|r| !r.is_empty()) {
            Some(id) => Some(match id.split_once('[') {
                Some((package, inner)) if id.ends_with(']') => Asset::Packaged {
                    id: id.to_owned(),
                    display: format!("{}[{inner}", self.path(package).display()),
                },
                _ => Asset::File(self.path(id)),
            }),
            None => {
                // Files outside the stage's folder, and UDIM patterns, stay
                // unresolved by the stage; Blender reads them from disk.
                if authored.is_empty() {
                    return None;
                }
                let path = Path::new(authored);
                let path = if path.is_absolute() { path.to_owned() } else { self.dir.join(path) };
                let udim = UDIM.iter().any(|p| authored.contains(p));
                (udim || path.is_file()).then_some(Asset::File(path))
            }
        }
    }

    pub(super) fn bytes(&self, id: &str) -> Result<Vec<u8>, String> {
        let buffer = self
            .registry
            .open_asset(&openusd::ar::ResolvedPath::new(id))
            .and_then(|asset| asset.into_buffer())
            .map_err(|e| format!("texture '{id}': {e}"))?;
        Ok(match buffer {
            openusd::ar::AssetBuffer::Owned(v) => v,
            view => view.to_vec(),
        })
    }

    fn textures_dir(&self, warnings: &mut Vec<String>) -> Option<PathBuf> {
        let dir = &self.options.import_textures_dir;
        match dir.strip_prefix("//") {
            None if dir.is_empty() => {
                warnings.push("Texture import directory path empty, couldn't import textures".into());
                None
            }
            None => Some(PathBuf::from(dir)),
            Some(rel) => match self.blend_dir {
                Some(blend) => Some(blend.join(rel)),
                None => {
                    warnings.push(
                        "import directory is relative but the blend file path is empty. Please save the blend file before importing the USD or provide an absolute import directory path.".into(),
                    );
                    None
                }
            },
        }
    }
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned())
}

fn disk_tiles(path: &Path) -> Vec<i64> {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return Vec::new() };
    let Some((pattern, at)) = UDIM.iter().find_map(|p| name.find(p).map(|at| (p, at))) else {
        return Vec::new();
    };
    let (head, tail) = (&name[..at], &name[at + pattern.len()..]);
    let Some(parent) = path.parent() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(parent) else { return Vec::new() };
    let mut tiles: Vec<i64> = entries
        .filter_map(|e| {
            let file = e.ok()?.file_name().into_string().ok()?;
            let number = file.strip_prefix(head)?.strip_suffix(tail)?;
            (number.len() == 4).then(|| number.parse::<i64>().ok()).flatten()
        })
        .filter(|n| (1001..=2000).contains(n))
        .collect();
    tiles.sort_unstable();
    tiles
}

pub(super) fn is_type(prim: &Prim, name: &str) -> Result<bool, String> {
    Ok(prim
        .type_name()
        .map_err(|e| e.to_string())?
        .is_some_and(|t| t.as_str() == name))
}

fn connections(attr: &Attribute) -> Result<Vec<sdf::Path>, String> {
    attr.connections().map_err(|e| format!("{}: {e}", attr.path()))
}

/// The prim and property (without `inputs:`/`outputs:`) a connection names.
fn endpoint(stage: &Stage, path: &sdf::Path) -> Result<(Prim, String, bool), String> {
    let prim = stage.prim(path.prim_path()).map_err(|e| e.to_string())?;
    let property = path.split_property().map_or("", |(_, p)| p);
    let output = property.starts_with("outputs:");
    let name = property
        .strip_prefix("outputs:")
        .or_else(|| property.strip_prefix("inputs:"))
        .unwrap_or(property)
        .to_owned();
    Ok((prim, name, output))
}

/// `GetValueProducingAttributes`: follow connections until a shader output or
/// an unconnected attribute.
fn value_source(stage: &Stage, attr: Attribute) -> Result<Attribute, String> {
    let mut attr = attr;
    for _ in 0..64 {
        let Some(path) = connections(&attr)?.into_iter().next() else {
            return Ok(attr);
        };
        let (prim, _, output) = endpoint(stage, &path)?;
        let next = stage.attribute(path).map_err(|e| e.to_string())?;
        if output && is_type(&prim, "Shader")? {
            return Ok(next);
        }
        attr = next;
    }
    Err(format!("{}: cyclic shader connections", attr.path()))
}

/// The shader feeding the named output of a material or node graph.
fn surface_source(stage: &Stage, prim: &Prim, output: &str) -> Result<Option<Prim>, String> {
    let attr = prim.attribute(output);
    if connections(&attr)?.is_empty() {
        return Ok(None);
    }
    let source = value_source(stage, attr)?;
    let (prim, _, is_output) = endpoint(stage, source.path())?;
    Ok((is_output && is_type(&prim, "Shader")?).then_some(prim))
}

fn produced(stage: &Stage, attr: Attribute) -> Result<(Attribute, Option<Value>), String> {
    let source = value_source(stage, attr)?;
    let value = values::value(&source)?;
    Ok((source, value))
}

fn color(attr: &Attribute, v: [f64; 3]) -> [f32; 3] {
    let v = v.map(|c| c as f32);
    if values::srgb_encoded(attr) { v.map(values::linear) } else { v }
}

fn viewport(stage: &Stage, shader: &Prim, material: &mut Material) -> Result<(), String> {
    let (attr, value) = produced(stage, shader.attribute("inputs:diffuseColor"))?;
    if let Some(v @ Value::Vec3f(_)) = &value
        && let Some(v) = values::vec3(v)
    {
        material.diffuse = Some(color(&attr, v));
    }
    if let (_, Some(Value::Float(v))) = produced(stage, shader.attribute("inputs:metallic"))? {
        material.metallic = Some(v);
    }
    if let (_, Some(Value::Float(v))) = produced(stage, shader.attribute("inputs:roughness"))? {
        material.roughness = Some(v);
    }
    Ok(())
}

/// `NodePlacementContext`: columns leftwards of the Principled BSDF.
struct Placement {
    origin_y: f32,
    offsets: Vec<f32>,
    cache: HashMap<(sdf::Path, &'static str), usize>,
}

impl Placement {
    fn new(origin_y: f32) -> Self {
        Self { origin_y, offsets: Vec::new(), cache: HashMap::new() }
    }

    fn location(&mut self, column: usize) -> [f32; 2] {
        if column >= self.offsets.len() {
            self.offsets.resize(column + 4, 0.0);
        }
        let loc = [-(column as f32) * 300.0, self.origin_y - self.offsets[column]];
        self.offsets[column] += 310.0;
        loc
    }
}

#[derive(Clone, Copy, Default)]
struct Extra {
    opacity_threshold: f32,
    inverted: bool,
    color_corrected: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Socket {
    Float,
    Color,
    Vector,
}

fn socket_kind(name: &str) -> Socket {
    match name {
        "Base Color" | "Emission Color" | "Specular Tint" => Socket::Color,
        "Normal" | "Vector" | "Location" => Socket::Vector,
        _ => Socket::Float,
    }
}

struct Graph<'g, 'c, 'a> {
    collector: &'g mut Collector<'c>,
    source: &'g Source<'a>,
    material: &'g mut Material,
    placement: Placement,
    warnings: &'g mut Vec<String>,
}

impl Graph<'_, '_, '_> {
    fn node(&mut self, idname: &'static str, name: &'static str, location: [f32; 2]) -> usize {
        self.material.nodes.push(Node {
            idname,
            name,
            location,
            floats: Vec::new(),
            vectors: Vec::new(),
            colors: Vec::new(),
            props: Vec::new(),
            image: None,
        });
        self.material.nodes.len() - 1
    }

    /// Only the first link into an input stays.
    fn link(&mut self, from: usize, output: &'static str, to: usize, input: &'static str) {
        if !self.material.links.iter().any(|l| l.to == to && l.input == input) {
            self.material.links.push(Link { from, output, to, input });
        }
    }

    fn preview(&mut self, material_prim: &Prim, shader: &Prim) -> Result<(), String> {
        let principled = self.node("ShaderNodeBsdfPrincipled", "Principled BSDF", [0.0, 300.0]);
        let output = self.node("ShaderNodeOutputMaterial", "Material Output", [300.0, 300.0]);
        self.link(principled, "BSDF", output, "Surface");
        self.principled_inputs(principled, shader)?;
        if let Some(displacement) = surface_source(self.source.stage, material_prim, "outputs:displacement")?
            && self.displacement(output, &displacement)?
        {
            self.material.displacement_both = true;
        }
        if self.source.options.set_material_blend && needs_blend(shader)? {
            self.material.blended = true;
        }
        Ok(())
    }

    fn principled_inputs(&mut self, principled: usize, shader: &Prim) -> Result<(), String> {
        let color_extra = Extra { color_corrected: true, ..Extra::default() };
        self.input(shader, "diffuseColor", principled, "Base Color", 0, color_extra)?;
        let emits = self.input(shader, "emissiveColor", principled, "Emission Color", 0, color_extra)?;
        self.material.nodes[principled]
            .floats
            .push(("Emission Strength", if emits { 1.0 } else { 0.0 }));
        let plain = Extra::default();
        self.input(shader, "specularColor", principled, "Specular Tint", 0, plain)?;
        self.input(shader, "metallic", principled, "Metallic", 0, plain)?;
        self.input(shader, "roughness", principled, "Roughness", 0, plain)?;
        self.input(shader, "clearcoat", principled, "Coat Weight", 0, plain)?;
        self.input(shader, "clearcoatRoughness", principled, "Coat Roughness", 0, plain)?;
        let opacity = shader.attribute("inputs:opacity");
        if values::authored(&opacity) || !connections(&opacity)?.is_empty() {
            let alpha = connections(&opacity)?
                .iter()
                .any(|path| path.split_property().is_some_and(|(_, p)| p == "outputs:a"));
            let threshold_attr = shader.attribute("inputs:opacityThreshold");
            let threshold = if values::authored(&threshold_attr) {
                values::value(&threshold_attr)?.as_ref().and_then(values::scalar).unwrap_or(0.0) as f32
            } else {
                0.0
            };
            if threshold == 0.0 && !alpha {
                let extra = Extra { inverted: true, ..plain };
                self.input(shader, "opacity", principled, "Transmission Weight", 0, extra)?;
            } else {
                let extra = Extra { opacity_threshold: threshold, ..plain };
                self.input(shader, "opacity", principled, "Alpha", 0, extra)?;
            }
        }
        self.input(shader, "ior", principled, "IOR", 0, plain)?;
        self.input(shader, "normal", principled, "Normal", 0, plain)?;
        Ok(())
    }

    fn displacement(&mut self, output: usize, shader: &Prim) -> Result<bool, String> {
        let attr = shader.attribute("inputs:displacement");
        let connected = !connections(&attr)?.is_empty();
        if !connected && !values::authored(&attr) {
            return Ok(false);
        }
        let node = self.node("ShaderNodeDisplacement", "Displacement", [0.0, -100.0]);
        let saved = std::mem::replace(&mut self.placement, Placement::new(-100.0));
        self.input(shader, "displacement", node, "Height", 0, Extra::default())?;
        self.placement = saved;
        if !connected {
            let height = self.material.nodes[node]
                .floats
                .iter()
                .find(|(n, _)| *n == "Height")
                .map_or(0.0, |(_, v)| *v);
            let floats = &mut self.material.nodes[node].floats;
            floats.retain(|(n, _)| *n != "Height");
            floats.extend([("Height", height + 0.5), ("Midlevel", 0.5), ("Scale", 1.0)]);
        }
        self.link(node, "Displacement", output, "Displacement");
        Ok(true)
    }

    /// `set_node_input`: follow a connected shader, or set the constant.
    fn input(
        &mut self,
        shader: &Prim,
        name: &str,
        node: usize,
        socket: &'static str,
        column: usize,
        extra: Extra,
    ) -> Result<bool, String> {
        let attr = shader.attribute(format!("inputs:{name}").as_str());
        self.attribute_input(attr, node, socket, column, extra)
    }

    fn attribute_input(
        &mut self,
        attr: Attribute,
        node: usize,
        socket: &'static str,
        column: usize,
        extra: Extra,
    ) -> Result<bool, String> {
        let sources = connections(&attr)?;
        if let Some(first) = sources.first() {
            if first.split_property().is_some_and(|(_, p)| p.starts_with("outputs:")) {
                return self.follow(first.clone(), node, socket, column, extra);
            }
        } else if !values::authored(&attr) {
            return Ok(false);
        }
        let (source, value) = produced(self.source.stage, attr)?;
        let Some(value) = value else {
            self.warnings.push(format!("{}: couldn't get value for usd shader input", source.path()));
            return Ok(false);
        };
        let target = &mut self.material.nodes[node];
        Ok(match socket_kind(socket) {
            Socket::Float => {
                if let Value::Float(v) = value {
                    target.floats.push((socket, if extra.inverted { 1.0 - v } else { v }));
                    true
                } else if let Value::Vec3f(v) = value {
                    target.floats.push((socket, (v.x + v.y + v.z) / 3.0));
                    true
                } else {
                    false
                }
            }
            Socket::Color => match value {
                Value::Vec3f(v) => {
                    let c = color(&source, [v.x.into(), v.y.into(), v.z.into()]);
                    target.colors.push((socket, [c[0], c[1], c[2], 1.0]));
                    true
                }
                _ => false,
            },
            Socket::Vector => match value {
                Value::Vec3f(v) => {
                    target.vectors.push((socket, [v.x, v.y, v.z]));
                    true
                }
                Value::Vec2f(v) => {
                    target.vectors.push((socket, [v.x, v.y, 0.0]));
                    true
                }
                _ => false,
            },
        })
    }

    fn follow(
        &mut self,
        path: sdf::Path,
        node: usize,
        socket: &'static str,
        column: usize,
        extra: Extra,
    ) -> Result<bool, String> {
        let stage = self.source.stage;
        let (prim, source_name, _) = endpoint(stage, &path)?;
        let shader = if is_type(&prim, "Shader")? {
            prim
        } else if is_type(&prim, "NodeGraph")? || is_type(&prim, "Material")? {
            match surface_source(stage, &prim, &format!("outputs:{source_name}"))? {
                Some(shader) => shader,
                None => return Ok(false),
            }
        } else {
            return Ok(false);
        };
        let Some(id) = values::token(&shader, "info:id")? else {
            self.warnings.push(format!("Couldn't get shader id for source shader {}", shader.path()));
            return Ok(false);
        };
        match id.as_str() {
            "UsdUVTexture" => self.uv_texture_chain(&shader, &source_name, node, socket, column, extra)?,
            "UsdPrimvarReader_float2" => self.uv_reader(&shader, node, socket, column + 1)?,
            "UsdTransform2d" => self.transform_2d(&shader, node, socket, column + 1)?,
            other => {
                if let Some(kind) = other.strip_prefix("UsdPrimvarReader_") {
                    self.attribute_reader(&shader, kind, node, socket, column + 1)?;
                }
            }
        }
        Ok(true)
    }

    fn cached(&self, shader: &Prim, tag: &'static str) -> Option<usize> {
        self.placement.cache.get(&(shader.path().clone(), tag)).copied()
    }

    fn cache(&mut self, shader: &Prim, tag: &'static str, node: usize) {
        self.placement.cache.insert((shader.path().clone(), tag), node);
    }

    fn uv_texture_chain(
        &mut self,
        shader: &Prim,
        source_name: &str,
        dest: usize,
        socket: &'static str,
        column: usize,
        extra: Extra,
    ) -> Result<(), String> {
        let mut shift = 1;
        let normal_map = (socket == "Normal").then(|| {
            let loc = self.placement.location(column + shift);
            shift += 1;
            self.node("ShaderNodeNormalMap", "Normal Map", loc)
        });
        let channel = match source_name {
            "r" => Some("Red"),
            "g" => Some("Green"),
            "b" => Some("Blue"),
            _ => None,
        };
        let separate = channel.map(|output| {
            let node = match self.cached(shader, "separate_color") {
                Some(node) => node,
                None => {
                    let loc = self.placement.location(column + shift);
                    let node = self.node("ShaderNodeSeparateColor", "Separate Color", loc);
                    self.cache(shader, "separate_color", node);
                    node
                }
            };
            (node, output)
        });
        if separate.is_some() {
            shift += 1;
        }
        let scale_bias = if socket == "Height" {
            self.configure_displacement(shader, dest)?;
            None
        } else {
            self.scale_bias(shader, column + shift, normal_map.is_some())?
        };

        let mut target = (dest, socket);
        if extra.inverted {
            let invert = self.one_minus(column + 1);
            self.link(invert, "Value", target.0, target.1);
            target = (invert, "Value_001");
        }
        if let Some(normal_map) = normal_map {
            if let Some(scale_bias) = scale_bias {
                let loc = self.placement.location(column + shift);
                let adjust = self.node("ShaderNodeVectorMath", "Vector Math", loc);
                self.material.nodes[adjust].props.push(("operation", json!("MULTIPLY_ADD")));
                self.material.nodes[adjust]
                    .vectors
                    .extend([("Vector_001", [0.5; 3]), ("Vector_002", [0.5; 3])]);
                self.link(scale_bias, "Vector", adjust, "Vector");
                self.link(adjust, "Vector", normal_map, "Color");
                target = (scale_bias, "Vector");
                shift += 2;
            } else {
                target = (normal_map, "Color");
            }
            self.link(normal_map, "Normal", dest, socket);
        } else if let Some(scale_bias) = scale_bias {
            if let Some((node, output)) = separate {
                self.link(node, output, target.0, target.1);
                self.link(scale_bias, "Vector", node, "Color");
            } else {
                self.link(scale_bias, "Vector", dest, socket);
            }
            target = (scale_bias, "Vector");
            shift += 1;
        } else if let Some((node, output)) = separate {
            if extra.opacity_threshold == 0.0 || socket != "Alpha" {
                self.link(node, output, target.0, target.1);
            }
            target = (node, "Color");
        }
        if extra.opacity_threshold > 0.0 {
            // USD keeps opacity at or above the threshold; Blender has only "less than".
            let loc = self.placement.location(column + 1);
            let less = self.node("ShaderNodeMath", "Math", loc);
            self.material.nodes[less].props.push(("operation", json!("LESS_THAN")));
            self.material.nodes[less].floats.push(("Value_001", extra.opacity_threshold));
            let invert = self.one_minus(column + 1);
            self.link(less, "Value", invert, "Value_001");
            self.link(invert, "Value", dest, socket);
            if let Some((node, output)) = separate {
                self.link(node, output, less, "Value");
            } else {
                target = (less, "Value");
            }
        }
        self.uv_texture(shader, source_name, target.0, target.1, column + shift, extra)
    }

    fn one_minus(&mut self, column: usize) -> usize {
        let loc = self.placement.location(column);
        let node = self.node("ShaderNodeMath", "Math", loc);
        self.material.nodes[node].props.push(("operation", json!("SUBTRACT")));
        self.material.nodes[node].floats.push(("Value", 1.0));
        node
    }

    fn scale_and_bias(&self, shader: &Prim) -> Result<([f32; 4], [f32; 4]), String> {
        let read = |name: &str, default: [f32; 4]| -> Result<[f32; 4], String> {
            let (_, value) = produced(self.source.stage, shader.attribute(name))?;
            Ok(match value {
                Some(Value::Vec4f(v)) => [v.x, v.y, v.z, v.w],
                Some(Value::Vec4d(v)) => [v.x as f32, v.y as f32, v.z as f32, v.w as f32],
                Some(Value::Vec4h(v)) => [v.x.to_f32(), v.y.to_f32(), v.z.to_f32(), v.w.to_f32()],
                _ => default,
            })
        };
        Ok((read("inputs:scale", [1.0; 4])?, read("inputs:bias", [0.0; 4])?))
    }

    fn scale_bias(&mut self, shader: &Prim, column: usize, normal_map: bool) -> Result<Option<usize>, String> {
        let (scale, bias) = self.scale_and_bias(shader)?;
        if scale == [1.0; 4] && bias == [0.0; 4]
            || normal_map && scale[..3] == [2.0; 3] && bias[..3] == [-1.0; 3]
        {
            return Ok(None);
        }
        let loc = self.placement.location(if normal_map { column + 1 } else { column });
        let node = match self.cached(shader, "scale_bias") {
            Some(node) => node,
            None => {
                let node = self.node("ShaderNodeVectorMath", "Vector Math", loc);
                self.material.nodes[node].props.push(("operation", json!("MULTIPLY_ADD")));
                self.material.nodes[node].vectors.extend([
                    ("Vector_001", [scale[0], scale[1], scale[2]]),
                    ("Vector_002", [bias[0], bias[1], bias[2]]),
                ]);
                self.cache(shader, "scale_bias", node);
                node
            }
        };
        Ok(Some(node))
    }

    fn configure_displacement(&mut self, shader: &Prim, node: usize) -> Result<(), String> {
        let (scale, bias) = self.scale_and_bias(shader)?;
        let scale = (scale[0] + scale[1] + scale[2]) / 3.0;
        let bias = (bias[0] + bias[1] + bias[2]) / 3.0;
        self.material.nodes[node]
            .floats
            .extend([("Midlevel", -(bias / scale)), ("Scale", scale)]);
        Ok(())
    }

    fn uv_texture(
        &mut self,
        shader: &Prim,
        source_name: &str,
        dest: usize,
        socket: &'static str,
        column: usize,
        extra: Extra,
    ) -> Result<(), String> {
        let node = match self.cached(shader, "") {
            Some(node) => node,
            None => {
                let loc = self.placement.location(column);
                let node = self.node("ShaderNodeTexImage", "Image Texture", loc);
                self.cache(shader, "", node);
                self.load_texture(shader, node, extra)?;
                node
            }
        };
        let output = if source_name == "a" { "Alpha" } else { "Color" };
        self.link(node, output, dest, socket);
        let st = shader.attribute("inputs:st");
        if values::authored(&st) || !connections(&st)?.is_empty() {
            self.attribute_input(st, node, "Vector", column, Extra::default())?;
        }
        Ok(())
    }

    fn load_texture(&mut self, shader: &Prim, node: usize, extra: Extra) -> Result<(), String> {
        let stage = self.source.stage;
        let mut attr = shader.attribute("inputs:file");
        if let Some(path) = connections(&attr)?.into_iter().next() {
            attr = stage.attribute(path).map_err(|e| e.to_string())?;
        }
        let Some(Value::AssetPath(asset)) = values::value(&attr)? else {
            self.warnings.push(format!("Couldn't get file input value for USD shader {}", shader.path()));
            return Ok(());
        };
        let Some(file) = self.source.asset(asset.resolved_path(), asset.asset_path()) else {
            self.warnings.push(format!("Couldn't resolve image asset '{}' for Texture Image node", asset.asset_path()));
            return Ok(());
        };
        let Some(image) = self.collector.load(self.source, &file, self.warnings)? else {
            return Ok(());
        };
        self.collector.images[image].colorspace = colorspace(shader, &attr, !extra.color_corrected)?;
        let wrap = match values::get(shader, "inputs:wrapS")? {
            Some(v) => values::text(&v),
            None => values::token(shader, "inputs:wrapT")?,
        };
        let extension = match wrap.as_deref() {
            Some("clamp") => "EXTEND",
            Some("black") => "CLIP",
            Some("mirror") => "MIRROR",
            _ => "REPEAT",
        };
        let target = &mut self.material.nodes[node];
        target.image = Some(image);
        target.props.push(("extension", json!(extension)));
        Ok(())
    }

    fn transform_2d(&mut self, shader: &Prim, dest: usize, socket: &'static str, column: usize) -> Result<(), String> {
        let node = match self.cached(shader, "") {
            Some(node) => node,
            None => {
                let loc = self.placement.location(column);
                let node = self.node("ShaderNodeMapping", "Mapping", loc);
                self.cache(shader, "", node);
                let stage = self.source.stage;
                let read = |name: &str| -> Result<Option<Value>, String> {
                    let mut attr = shader.attribute(format!("inputs:{name}").as_str());
                    if let Some(path) = connections(&attr)?.into_iter().next()
                        && path.split_property().is_some_and(|(_, p)| p.starts_with("inputs:"))
                    {
                        attr = stage.attribute(path).map_err(|e| e.to_string())?;
                    }
                    values::value(&attr)
                };
                let scale = read("scale")?.as_ref().and_then(values::vec2);
                let translation = read("translation")?.as_ref().and_then(values::vec2);
                let rotation = read("rotation")?.as_ref().and_then(values::scalar);
                let target = &mut self.material.nodes[node];
                if let Some(s) = scale {
                    target.vectors.push(("Scale", [s[0], s[1], 1.0]));
                }
                if let Some(t) = translation {
                    target.vectors.push(("Location", [t[0], t[1], 0.0]));
                }
                if let Some(r) = rotation {
                    target.vectors.push(("Rotation", [0.0, 0.0, (r as f32).to_radians()]));
                }
                node
            }
        };
        self.link(node, "Vector", dest, socket);
        let input = shader.attribute("inputs:in");
        if values::authored(&input) || !connections(&input)?.is_empty() {
            self.attribute_input(input, node, "Vector", column, Extra::default())?;
        }
        Ok(())
    }

    fn varname(&self, shader: &Prim) -> Result<Option<String>, String> {
        let mut attr = shader.attribute("inputs:varname");
        if let Some(path) = connections(&attr)?.into_iter().next() {
            attr = self.source.stage.attribute(path).map_err(|e| e.to_string())?;
        }
        Ok(values::value(&attr)?.as_ref().and_then(values::text).filter(|n| !n.is_empty()))
    }

    fn uv_reader(&mut self, shader: &Prim, dest: usize, socket: &'static str, column: usize) -> Result<(), String> {
        let node = match self.cached(shader, "") {
            Some(node) => node,
            None => {
                let loc = self.placement.location(column);
                let node = self.node("ShaderNodeUVMap", "UV Map", loc);
                self.cache(shader, "", node);
                if let Some(name) = self.varname(shader)? {
                    self.material.nodes[node].props.push(("uv_map", json!(name)));
                }
                node
            }
        };
        self.link(node, "UV", dest, socket);
        Ok(())
    }

    fn attribute_reader(
        &mut self,
        shader: &Prim,
        kind: &str,
        dest: usize,
        socket: &'static str,
        column: usize,
    ) -> Result<(), String> {
        let node = match self.cached(shader, "") {
            Some(node) => node,
            None => {
                let loc = self.placement.location(column);
                let node = self.node("ShaderNodeAttribute", "Attribute", loc);
                self.cache(shader, "", node);
                if let Some(name) = self.varname(shader)? {
                    self.material.nodes[node].props.push(("attribute_name", json!(name)));
                }
                node
            }
        };
        match kind {
            "float" | "int" => self.link(node, "Fac", dest, socket),
            "float3" | "float4" => self.link(node, "Color", dest, socket),
            "vector" | "normal" | "point" => self.link(node, "Vector", dest, socket),
            _ => {}
        }
        Ok(())
    }
}

fn needs_blend(shader: &Prim) -> Result<bool, String> {
    let opacity = shader.attribute("inputs:opacity");
    if !connections(&opacity)?.is_empty() {
        return Ok(true);
    }
    Ok(values::authored(&opacity)
        && values::value(&opacity)?.as_ref().and_then(values::scalar).is_some_and(|v| v < 1.0))
}

fn colorspace(shader: &Prim, file: &Attribute, is_data: bool) -> Result<String, String> {
    let mut name = values::token(shader, "inputs:sourceColorSpace")?;
    if name.is_none() {
        name = file.color_space().map_err(|e| e.to_string())?.map(|t| t.as_str().to_owned());
    }
    if name.is_none() {
        let mut prim = Some(shader.clone());
        while let Some(p) = prim {
            if let Some(found) = values::token(&p, "colorSpace:name")? {
                name = Some(found);
                break;
            }
            prim = p.parent();
        }
    }
    Ok(match name.as_deref() {
        None | Some("auto") => if is_data { "Non-Color" } else { "sRGB" }.into(),
        Some("sRGB") => "sRGB".into(),
        Some("data" | "raw" | "RAW") => "Non-Color".into(),
        Some(other) => other.to_owned(),
    })
}

/// Blender's `compute_bound_material`: `UsdShadeMaterialBindingAPI` resolution
/// with its `full` to `preview` fallback.
pub(super) fn bound_material(stage: &Stage, prim: &Prim, purpose: MaterialPurpose) -> Result<Option<sdf::Path>, String> {
    let purposes: &[&str] = match purpose {
        MaterialPurpose::Full => &["full", "", "preview"],
        MaterialPurpose::Preview => &["preview", ""],
        MaterialPurpose::All => &[""],
    };
    for &purpose in purposes {
        if let Some(path) = binding(stage, prim, purpose)? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn binding(stage: &Stage, prim: &Prim, purpose: &str) -> Result<Option<sdf::Path>, String> {
    let direct = if purpose.is_empty() {
        "material:binding".to_owned()
    } else {
        format!("material:binding:{purpose}")
    };
    let collections = if purpose.is_empty() {
        "material:binding:collection:".to_owned()
    } else {
        format!("material:binding:collection:{purpose}:")
    };
    let mut bound = None;
    let mut entry = Some(prim.clone());
    while let Some(level) = entry.filter(|p| !p.path().is_abs_root()) {
        let mut found = None;
        let mut rels = level
            .authored_relationships_in_namespace("material:binding:collection")
            .map_err(|e| e.to_string())?;
        rels.sort_by(|a, b| a.name().cmp(b.name()));
        for rel in rels {
            let Some(name) = rel.name().strip_prefix(&collections) else { continue };
            if name.contains(':') {
                continue;
            }
            let targets = rel.targets().map_err(|e| e.to_string())?;
            let (Some(collection), Some(material)) = (
                targets.iter().find(|t| t.split_property().is_some()),
                targets.iter().find(|t| t.split_property().is_none()),
            ) else {
                continue;
            };
            let property = collection.split_property().map_or("", |(_, p)| p);
            let Some(instance) = property.strip_prefix("collection:") else { continue };
            let owner = stage.prim(collection.prim_path()).map_err(|e| e.to_string())?;
            let query = CollectionAPI::from_prim_unchecked(owner, instance)
                .membership_query()
                .map_err(|e| e.to_string())?;
            if query.is_included(prim.path()) {
                found = Some((material.clone(), strong(&rel)?));
                break;
            }
        }
        if found.is_none() {
            let rel = level.relationship(direct.as_str());
            if let Some(target) = rel.forwarded_targets().map_err(|e| e.to_string())?.into_iter().next() {
                found = Some((target, strong(&rel)?));
            }
        }
        if let Some((target, stronger)) = found
            && (bound.is_none() || stronger)
        {
            bound = Some(target);
        }
        entry = level.parent();
    }
    Ok(bound)
}

fn strong(rel: &openusd::usd::Relationship) -> Result<bool, String> {
    Ok(rel
        .metadata::<openusd::tf::Token>("bindMaterialAs")
        .map_err(|e| e.to_string())?
        .is_some_and(|mode| mode.as_str() == "strongerThanDescendants"))
}

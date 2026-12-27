//! `blender/exp/material/`: a material's node tree as a glTF material.

mod extensions;
mod graph;
mod texture;

use super::{Exporter, Materials};
use ba_core::dom::{Handle, NativeEngine};
use ba_protocol::CommandError;
pub(super) use graph::PathRef;
pub(super) use texture::transform_values;
use graph::{Graph, Nav, Sock, Stack};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Which UV map a texture reads.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum UvRef {
    Named(String),
    Render,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum ColorSource {
    #[default]
    None,
    Active,
    Named,
}

/// The vertex colours a material reads.
#[derive(Clone, Debug)]
pub(super) struct VcInfo {
    pub color: String,
    pub color_type: ColorSource,
    pub alpha: String,
    pub alpha_type: ColorSource,
    pub alpha_mode: &'static str,
}

impl Default for VcInfo {
    fn default() -> Self {
        Self {
            color: String::new(),
            color_type: ColorSource::None,
            alpha: String::new(),
            alpha_type: ColorSource::None,
            alpha_mode: "OPAQUE",
        }
    }
}

/// A material property an animation of the node tree drives.
#[derive(Clone, Debug)]
pub(super) struct Pointer {
    /// Below `/materials/N/`.
    pub pointer: String,
    pub kind: PointerKind,
}

#[derive(Clone, Debug)]
pub(super) enum PointerKind {
    /// The colour part of a base colour factor.
    Color(PathRef),
    /// The alpha part of a base colour factor.
    Alpha(PathRef),
    Scalar(PathRef),
    /// `1 - value` when the mix inputs are reversed.
    Occlusion(PathRef, bool),
    /// The emission colour times its strength.
    Emissive(Option<PathRef>, Option<PathRef>, [f64; 3], f64),
    EmissiveStrength(Option<PathRef>, Option<PathRef>, [f64; 3], f64),
    Specular(PathRef),
    Attenuation(PathRef),
    Rotation(PathRef),
    /// A Mapping node's `offset` (0) or `scale` (1), from location, rotation and scale.
    Transform(usize, [PathRef; 3], [[f64; 3]; 3], String),
}

/// A material gathered apart from the UV maps of a particular mesh.
pub(super) struct Gathered {
    pub json: Value,
    /// Texture infos by their path below the material, and the UV map of each.
    pub uv: Vec<(String, UvRef)>,
    pub udim: Vec<(UvRef, Handle)>,
    tile: Option<u32>,
    pub vc: VcInfo,
    pub pointers: Vec<Pointer>,
}

#[derive(Default)]
pub(super) struct Cache {
    gathered: HashMap<(u64, Option<u32>), Rc<Gathered>>,
    finals: HashMap<(u64, Option<u32>, Vec<u32>), usize>,
    /// Written materials, for animation pointers: document index and source.
    pub written: Vec<(usize, Handle, Rc<Gathered>)>,
}

/// The nodes of one material, with the search results the Python exporter keeps.
struct Shader {
    graph: Graph,
    /// Unmuted nodes linked to the active output, in tree order.
    linked: Vec<(usize, usize, Stack)>,
    all: Vec<(usize, usize, Stack)>,
    gltf_node: Option<(usize, usize, Stack)>,
    output: Option<(usize, usize)>,
}

impl Shader {
    fn new(engine: &NativeEngine, tree: Option<Handle>) -> Result<Self, CommandError> {
        let mut graph = Graph::default();
        let mut shader_all = Vec::new();
        let mut gltf_node = None;
        let mut output = None;
        if let Some(tree) = tree {
            let root = graph.load(engine, tree)?;
            collect(&graph, root, &mut Vec::new(), &mut shader_all, &mut gltf_node, &mut output);
        }
        let mut shader = Self {
            graph,
            linked: Vec::new(),
            all: shader_all,
            gltf_node,
            output,
        };
        shader.linked = shader.reachable();
        Ok(shader)
    }

    /// The nodes the active output reads, through groups.
    fn reachable(&self) -> Vec<(usize, usize, Stack)> {
        let Some((tree, node)) = self.output else {
            return Vec::new();
        };
        let mut seen: HashSet<(usize, usize, Stack)> = HashSet::new();
        let mut queue = vec![(tree, node, Vec::new())];
        while let Some((tree, node, stack)) = queue.pop() {
            for input in 0..self.graph.node(tree, node).inputs.len() {
                let sock = Sock {
                    tree,
                    node,
                    index: input,
                    output: false,
                    stack: stack.clone(),
                };
                if let Some(from) = self.graph.previous(&sock) {
                    let key = (from.tree, from.node, from.stack);
                    // Groups passed on the way are linked too.
                    for depth in 0..key.2.len() {
                        let (t, n) = key.2[depth];
                        seen.insert((t, n, key.2[..depth].to_vec()));
                    }
                    if seen.insert(key.clone()) {
                        queue.push(key);
                    }
                }
            }
        }
        self.all
            .iter()
            .filter(|(t, n, s)| seen.contains(&(*t, *n, s.clone())))
            .cloned()
            .collect()
    }

    fn find(&self, idname: &str, name: &str) -> Option<Sock> {
        self.linked.iter().find_map(|(tree, node, stack)| {
            let n = self.graph.node(*tree, *node);
            if n.idname != idname {
                return None;
            }
            let index = self.graph.input_named(*tree, *node, name)?;
            Some(Sock {
                tree: *tree,
                node: *node,
                index,
                output: false,
                stack: stack.clone(),
            })
        })
    }

    /// `get_socket` with the Principled BSDF's names.
    fn socket(&self, name: &str) -> Option<Sock> {
        match name {
            "Emissive" => self
                .find("ShaderNodeEmission", "Color")
                .or_else(|| self.find("ShaderNodeBsdfPrincipled", "Emission Color")),
            "Background" => self.find("ShaderNodeBackground", "Color"),
            _ => self.find("ShaderNodeBsdfPrincipled", name),
        }
    }

    /// An input of the glTF Material Output group.
    fn gltf(&self, name: &str) -> Option<Sock> {
        let (tree, node, stack) = self.gltf_node.as_ref()?;
        let index = self.graph.input_named(*tree, *node, name)?;
        Some(Sock {
            tree: *tree,
            node: *node,
            index,
            output: false,
            stack: stack.clone(),
        })
    }

    fn socket_or_gltf(&self, name: &str, gltf: &str) -> Option<Sock> {
        self.socket(name).or_else(|| self.gltf(gltf))
    }

    fn has_image(&self, s: Option<&Sock>) -> bool {
        s.is_some_and(|s| self.graph.image_node(s).is_some())
    }

    fn linked(&self, s: &Sock) -> bool {
        self.graph.is_linked(s)
    }

    /// The input an output of the node at `from` feeds.
    fn consumer(&self, from: &Nav, output: usize) -> Option<Sock> {
        let (node, index) = self.graph.consumer(from.tree, from.node, output)?;
        Some(Sock {
            tree: from.tree,
            node,
            index,
            output: false,
            stack: from.stack.clone(),
        })
    }

    fn scalar(&self, s: &Sock) -> f64 {
        self.graph
            .value(self.graph.socket(s))
            .map_or(0.0, graph::Constant::scalar)
    }

    fn color(&self, s: &Sock) -> [f64; 3] {
        self.graph
            .value(self.graph.socket(s))
            .map_or([0.0; 3], graph::Constant::color)
    }
}

fn collect(
    graph: &Graph,
    tree: usize,
    stack: &mut Stack,
    all: &mut Vec<(usize, usize, Stack)>,
    gltf: &mut Option<(usize, usize, Stack)>,
    output: &mut Option<(usize, usize)>,
) {
    for (i, node) in graph.trees[tree].nodes.iter().enumerate() {
        if node.muted {
            continue;
        }
        if output.is_none() && node.idname == "ShaderNodeOutputMaterial" && node.active_output {
            *output = Some((tree, i));
        }
        all.push((tree, i, stack.clone()));
    }
    for (i, node) in graph.trees[tree].nodes.iter().enumerate() {
        let Some(group) = node.group.filter(|_| !node.muted) else {
            continue;
        };
        let name = graph.trees[group].name.to_lowercase();
        if gltf.is_none()
            && (name.starts_with("gltf material output") || name.starts_with("gltf settings"))
        {
            *gltf = Some((tree, i, stack.clone()));
        }
        if graph.trees[group].name != "glTF Settings" && !stack.iter().any(|&(t, _)| t == group) {
            stack.push((tree, i));
            collect(graph, group, stack, all, gltf, output);
            stack.pop();
        }
    }
}

struct ColorInfo {
    factor: Option<[f64; 3]>,
    path: Option<PathRef>,
    attribute: Option<String>,
}

fn color_info(graph: &Graph, mut nav: Nav) -> ColorInfo {
    let mut info = ColorInfo {
        factor: None,
        path: None,
        attribute: None,
    };
    // Twice, to take both a factor and an attribute.
    for _ in 0..2 {
        if info.factor.is_none() {
            if let Some((value, path)) = graph.constant(&nav, None) {
                info.factor = Some(value.color());
                info.path = Some(path);
                break;
            }
            if let Some((value, path)) = graph.multiply_by_constant(&mut nav) {
                info.factor = Some(value.color());
                info.path = Some(path);
                continue;
            }
        }
        if info.attribute.is_none() {
            if let Some(name) = graph.color_attribute(&nav) {
                info.attribute = Some(name);
                break;
            }
            if let Some(name) = graph.multiply_by_color_attribute(&mut nav) {
                info.attribute = Some(name);
                continue;
            }
        }
        break;
    }
    info
}

struct AlphaInfo {
    mode: Option<&'static str>,
    cutoff: f64,
    cutoff_path: Option<PathRef>,
    factor: Option<f64>,
    attribute: Option<String>,
    path: Option<PathRef>,
}

fn alpha_info(graph: &Graph, nav: Option<Nav>) -> AlphaInfo {
    let mut info = AlphaInfo {
        mode: None,
        cutoff: 0.5,
        cutoff_path: None,
        factor: None,
        attribute: None,
        path: None,
    };
    let Some(mut nav) = nav else {
        return info;
    };
    if let Some((value, path)) = graph.constant(&nav, None)
        && value.scalar() == 1.0
    {
        info.mode = Some("OPAQUE");
        info.path = Some(path);
        return info;
    }
    if let Some((cutoff, path)) = graph.alpha_clip(&mut nav) {
        info.mode = Some("MASK");
        info.cutoff = cutoff;
        info.cutoff_path = path;
    }
    for _ in 0..2 {
        if info.factor.is_none() {
            if let Some((value, path)) = graph.constant(&nav, None) {
                info.factor = Some(value.scalar());
                info.path = Some(path);
                break;
            }
            if let Some((value, path)) = graph.multiply_by_constant(&mut nav) {
                info.factor = Some(value.scalar());
                info.path = Some(path);
                continue;
            }
        }
        if info.attribute.is_none() {
            if let Some(name) = graph.color_attribute(&nav) {
                info.attribute = Some(name);
                break;
            }
            if let Some(name) = graph.multiply_by_color_attribute(&mut nav) {
                info.attribute = Some(name);
                continue;
            }
        }
        break;
    }
    if info.mode.is_none() {
        info.mode = Some(match info.factor {
            Some(0.0) => "MASK",
            Some(1.0) => "OPAQUE",
            _ => "BLEND",
        });
    }
    info
}

fn source_of(name: &Option<String>) -> ColorSource {
    match name.as_deref() {
        None => ColorSource::None,
        Some("") => ColorSource::Active,
        Some(_) => ColorSource::Named,
    }
}

fn apply_vc(vc: &mut VcInfo, color: &Option<String>, alpha: Option<&AlphaInfo>) {
    vc.color_type = source_of(color);
    vc.color = color.clone().unwrap_or_default();
    if let Some(alpha) = alpha {
        vc.alpha_type = source_of(&alpha.attribute);
        vc.alpha = alpha.attribute.clone().unwrap_or_default();
        vc.alpha_mode = alpha.mode.unwrap_or("OPAQUE");
    }
}

/// What one material's gathering accumulates.
#[derive(Default)]
struct Work {
    uv: Vec<(String, UvRef)>,
    udim: Vec<(UvRef, Handle)>,
    pointers: Vec<Pointer>,
    used_nodes: HashSet<(usize, usize)>,
}

impl Work {
    fn pointer(&mut self, pointer: &str, kind: PointerKind) {
        self.pointers.push(Pointer {
            pointer: pointer.to_owned(),
            kind,
        });
    }

    fn scalar(&mut self, pointer: &str, path: Option<PathRef>) {
        if let Some(path) = path {
            self.pointer(pointer, PointerKind::Scalar(path));
        }
    }
}

/// The material of one datablock, or `None` when materials are not exported.
pub(super) fn gather(
    x: &mut Exporter<'_>,
    material: Handle,
) -> Result<Option<Rc<Gathered>>, CommandError> {
    if !matches!(x.o.materials(), Materials::Export | Materials::Viewport) {
        return Ok(None);
    }
    let key = (material.old(), x.udim_tile);
    if let Some(found) = x.materials.gathered.get(&key) {
        return Ok(Some(found.clone()));
    }
    let gathered = if x.o.materials() == Materials::Viewport {
        viewport(x, material)?
    } else {
        nodes(x, material)?
    };
    let gathered = Rc::new(gathered);
    x.materials
        .gathered
        .insert(key, gathered.clone());
    Ok(Some(gathered))
}

pub(super) fn gather_tile(
    x: &mut Exporter<'_>, material: Handle, tile: u32,
) -> Result<Option<Rc<Gathered>>, CommandError> {
    let previous = x.udim_tile.replace(tile);
    let gathered = gather(x, material);
    x.udim_tile = previous;
    gathered
}

fn base(x: &Exporter<'_>, material: Handle) -> Map<String, Value> {
    let mut json = Map::new();
    json.insert("name".into(), json!(x.id_name(material)));
    if let Some(extras) = x.extras(material) {
        json.insert("extras".into(), extras);
    }
    json
}

fn viewport(x: &mut Exporter<'_>, material: Handle) -> Result<Gathered, CommandError> {
    let value = x.engine.value(material)?;
    let color = [
        value.float("r"),
        value.float("g"),
        value.float("b"),
        value.float("a"),
    ];
    let metallic = value.float("metallic");
    let roughness = value.float("roughness");
    let mut json = base(x, material);
    json.insert(
        "pbrMetallicRoughness".into(),
        json!({"baseColorFactor": color, "metallicFactor": metallic, "roughnessFactor": roughness}),
    );
    Ok(Gathered {
        json: Value::Object(json),
        uv: Vec::new(),
        udim: Vec::new(),
        tile: x.udim_tile,
        vc: VcInfo::default(),
        pointers: Vec::new(),
    })
}

fn nodes(x: &mut Exporter<'_>, material: Handle) -> Result<Gathered, CommandError> {
    let tree = x.engine.ptr(material, "node_tree")?;
    let culling = x
        .engine
        .get_json(material, "use_backface_culling")
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut json = base(x, material);
    let mut work = Work::default();
    let mut vc = VcInfo::default();
    let shader = &Shader::new(x.engine, tree)?;

    let mut alpha_mode = None;
    let mut cutoff = 0.5;
    if let Some(unlit) = unlit(shader) {
        let (rgb, alpha) = unlit;
        let info = alpha_info(&shader.graph, alpha.as_ref().map(|a| shader.graph.nav(a)));
        let color = color_info(&shader.graph, shader.graph.nav(&rgb));
        apply_vc(&mut vc, &color.attribute, alpha.as_ref().map(|_| &info));
        let sockets: Vec<Sock> = std::iter::once(rgb.clone()).chain(alpha.clone()).collect();
        let texture = texture::info(
            x,
            shader,
            &mut work,
            "pbrMetallicRoughness/baseColorTexture",
            &sockets[0],
            &sockets,
            texture::Kind::Default,
        )?;
        let rgb_factor = color.factor.unwrap_or([1.0; 3]);
        let rgba = [
            rgb_factor[0],
            rgb_factor[1],
            rgb_factor[2],
            info.factor.filter(|_| alpha.is_some()).unwrap_or(1.0),
        ];
        let mut pbr = Map::new();
        if let Some(texture) = texture {
            pbr.insert("baseColorTexture".into(), texture);
        }
        if rgba != [1.0; 4] {
            pbr.insert("baseColorFactor".into(), json!(rgba));
        }
        pbr.insert("metallicFactor".into(), json!(0));
        pbr.insert("roughnessFactor".into(), json!(0.9));
        if let Some(path) = color.path {
            work.pointer("pbrMetallicRoughness/baseColorFactor", PointerKind::Color(path));
        }
        if let Some(path) = info.path.clone().filter(|_| alpha.is_some()) {
            work.pointer("pbrMetallicRoughness/baseColorFactor", PointerKind::Alpha(path));
        }
        json.insert("pbrMetallicRoughness".into(), Value::Object(pbr));
        json.insert("extensions".into(), json!({"KHR_materials_unlit": {}}));
        if alpha.is_some() {
            alpha_mode = info.mode;
            cutoff = info.cutoff;
            work.scalar("alphaCutoff", info.cutoff_path);
        }
        if !culling {
            json.insert("doubleSided".into(), json!(true));
        }
    } else {
        let orm = orm_sockets(x, shader)?;

        // Emission.
        let emissive_socket = shader.socket_or_gltf("Emissive", "EmissiveFactor");
        let mut emissive = None;
        let mut emissive_parts = None;
        if let Some(socket) = &emissive_socket {
            let found = if x.o.image_format == "NONE" {
                (shader.graph.socket(socket).kind == graph::RGBA)
                    .then(|| {
                        (
                            graph::Constant::Color(shader.color(socket)),
                            shader.graph.path_of(socket),
                        )
                    })
            } else {
                shader.graph.factor(socket)
            };
            let (factor, path) = match found {
                Some((value, path)) => (value.color(), Some(path)),
                None if shader.linked(socket) => ([1.0; 3], None),
                None => ([0.0; 3], None),
            };
            let node = shader.graph.node(socket.tree, socket.node);
            let strength_name = if node.idname == "ShaderNodeEmission" {
                "Strength"
            } else {
                "Emission Strength"
            };
            let strength_socket = shader
                .graph
                .input_named(socket.tree, socket.node, strength_name)
                .map(|index| Sock {
                    index,
                    ..socket.clone()
                });
            let strength = strength_socket
                .as_ref()
                .and_then(|s| shader.graph.factor(s));
            let amount = strength.as_ref().map(|s| s.0.scalar());
            let product = factor.map(|f| f * amount.unwrap_or(1.0));
            if product != [0.0; 3] {
                emissive = Some(product);
            }
            emissive_parts = Some((path, strength.map(|s| s.1), factor, amount.unwrap_or(1.0)));
        }
        let emissive_texture = match shader.socket_or_gltf("Emissive", "Emissive") {
            Some(socket) => texture::info(
                x,
                shader,
                &mut work,
                "emissiveTexture",
                &socket,
                std::slice::from_ref(&socket),
                texture::Kind::Default,
            )?,
            None => None,
        };

        let ext = extensions::gather(x, shader, &mut work, emissive)?;

        // Normal.
        if let Some(socket) = shader.socket("Normal")
            && let Some(texture) = texture::info(
                x,
                shader,
                &mut work,
                "normalTexture",
                &socket,
                std::slice::from_ref(&socket),
                texture::Kind::Normal,
            )?
        {
            json.insert("normalTexture".into(), texture);
        }
        // Occlusion.
        if let Some(socket) = shader.socket_or_gltf("Occlusion", "Occlusion") {
            let sockets = orm.clone().unwrap_or_else(|| vec![socket.clone()]);
            if let Some(texture) = texture::info(
                x,
                shader,
                &mut work,
                "occlusionTexture",
                &socket,
                &sockets,
                texture::Kind::Occlusion,
            )? {
                json.insert("occlusionTexture".into(), texture);
            }
        }
        // Metallic-roughness and base colour.
        let mut pbr = Map::new();
        let alpha_socket = shader.socket("Alpha");
        let base_socket = shader
            .socket("Base Color")
            .or_else(|| shader.socket("BaseColor"))
            .or_else(|| shader.gltf("BaseColor"));
        let sockets: Vec<Sock> = [base_socket, alpha_socket.clone()]
            .into_iter()
            .flatten()
            .filter(|s| shader.has_image(Some(s)))
            .collect();
        if let Some(first) = sockets.first()
            && let Some(texture) = texture::info(
                x,
                shader,
                &mut work,
                "pbrMetallicRoughness/baseColorTexture",
                first,
                &sockets,
                texture::Kind::Default,
            )?
        {
            pbr.insert("baseColorTexture".into(), texture);
        }
        let metallic = shader.socket("Metallic");
        let roughness = shader.socket("Roughness");
        let has_metal = shader.has_image(metallic.as_ref());
        let has_rough = shader.has_image(roughness.as_ref());
        let inputs: Option<Vec<Sock>> = match (has_metal, has_rough) {
            (false, false) => shader
                .gltf("MetallicRoughness")
                .filter(|s| shader.has_image(Some(s)))
                .map(|s| vec![s.clone(), s]),
            (false, true) => roughness.clone().map(|s| vec![s]),
            (true, false) => metallic.clone().map(|s| vec![s]),
            (true, true) => metallic.clone().zip(roughness.clone()).map(|(m, r)| vec![m, r]),
        };
        if let Some(inputs) = inputs
            && let Some(texture) = texture::info(
                x,
                shader,
                &mut work,
                "pbrMetallicRoughness/metallicRoughnessTexture",
                &inputs[0],
                orm.as_deref().unwrap_or(&inputs),
                texture::Kind::Data,
            )?
        {
            pbr.insert("metallicRoughnessTexture".into(), texture);
        }

        let info = alpha_info(
            &shader.graph,
            alpha_socket.as_ref().map(|s| shader.graph.nav(s)),
        );
        let base_socket = shader
            .socket("Base Color")
            .or_else(|| shader.socket("BaseColor"))
            .or_else(|| shader.gltf("BaseColorFactor"));
        let mut color = None;
        let mut color_path = None;
        let mut attribute = None;
        if let Some(socket) = &base_socket {
            if x.o.image_format != "NONE" {
                let found = color_info(&shader.graph, shader.graph.nav(socket));
                color = found.factor;
                color_path = found.path;
                attribute = found.attribute;
            } else if shader.graph.socket(socket).kind == graph::RGBA {
                color = Some(shader.color(socket));
                color_path = Some(shader.graph.path_of(socket));
            }
        }
        apply_vc(&mut vc, &attribute, alpha_socket.as_ref().map(|_| &info));
        let color = color.unwrap_or([1.0; 3]).map(|c| c.clamp(0.0, 1.0));
        let alpha = info.factor.unwrap_or(1.0);
        let rgba = [color[0], color[1], color[2], alpha];
        if base_socket.is_some() || alpha_socket.is_some() {
            if rgba != [1.0; 4] {
                pbr.insert("baseColorFactor".into(), json!(rgba));
            }
        }
        if let Some(path) = color_path {
            work.pointer("pbrMetallicRoughness/baseColorFactor", PointerKind::Color(path));
        }
        if let Some(path) = info.path.clone() {
            work.pointer("pbrMetallicRoughness/baseColorFactor", PointerKind::Alpha(path));
        }
        for (socket, gltf, key) in [
            (&metallic, "MetallicFactor", "metallicFactor"),
            (&roughness, "RoughnessFactor", "roughnessFactor"),
        ] {
            let socket = socket.clone().or_else(|| shader.gltf(gltf));
            if let Some(socket) = socket
                && let Some((value, path)) = shader.graph.factor(&socket)
            {
                if value.scalar() != 1.0 {
                    pbr.insert(key.into(), json!(value.scalar()));
                }
                work.pointer(&format!("pbrMetallicRoughness/{key}"), PointerKind::Scalar(path));
            }
        }

        // Emission beyond 1 moves into the strength extension.
        if let Some(mut factor) = emissive {
            let top = factor[0].max(factor[1]).max(factor[2]);
            if top > 1.0 {
                factor = factor.map(|f| f / top);
            }
            json.insert("emissiveFactor".into(), json!(factor));
        }
        if let Some((color_path, strength_path, factor, strength)) = emissive_parts
            && (color_path.is_some() || strength_path.is_some())
        {
            work.pointer(
                "emissiveFactor",
                PointerKind::Emissive(color_path.clone(), strength_path.clone(), factor, strength),
            );
            work.pointer(
                "extensions/KHR_materials_emissive_strength/emissiveStrength",
                PointerKind::EmissiveStrength(color_path, strength_path, factor, strength),
            );
        }
        if let Some(texture) = emissive_texture {
            json.insert("emissiveTexture".into(), texture);
        }
        // A material that only emits reflects nothing.
        if emissive.is_some() && shader.socket("Base Color").is_none() {
            pbr = Map::new();
            pbr.insert("baseColorFactor".into(), json!([0, 0, 0, 1]));
        }
        json.insert("pbrMetallicRoughness".into(), Value::Object(pbr));
        if alpha_socket.is_some() {
            alpha_mode = info.mode;
            cutoff = info.cutoff;
            work.scalar("alphaCutoff", info.cutoff_path);
        }
        let volume = ext.map.contains_key("KHR_materials_volume");
        if volume {
            json.insert("doubleSided".into(), json!(false));
        } else if !culling {
            json.insert("doubleSided".into(), json!(true));
        }
        if !ext.map.is_empty() {
            json.insert("extensions".into(), Value::Object(ext.map));
        }
        if x.o.unused_textures {
            unused_textures(x, shader, &mut work)?;
        }
    }
    if let Some(mode) = alpha_mode
        && mode != "OPAQUE"
    {
        json.insert("alphaMode".into(), json!(mode));
        if mode == "MASK" && cutoff != 0.5 {
            json.insert("alphaCutoff".into(), json!(cutoff));
        }
    }
    Ok(Gathered {
        json: Value::Object(json),
        uv: work.uv,
        udim: work.udim,
        tile: x.udim_tile,
        vc,
        pointers: work.pointers,
    })
}

/// Colour and strength of the Emission node a light's active output reads.
pub(super) fn light_emission(
    engine: &NativeEngine,
    light: Handle,
) -> Result<Option<([f64; 3], Option<f64>)>, CommandError> {
    let Some(tree) = engine.ptr(light, "node_tree").ok().flatten() else {
        return Ok(None);
    };
    let mut graph = Graph::default();
    let root = graph.load(engine, tree)?;
    let Some(output) = graph.trees[root]
        .nodes
        .iter()
        .position(|n| n.idname == "ShaderNodeOutputLight" && n.active_output)
    else {
        return Ok(None);
    };
    let Some((from, _)) = graph.link(root, output, 0) else {
        return Ok(None);
    };
    let node = graph.node(root, from);
    if node.idname != "ShaderNodeEmission" {
        return Ok(None);
    }
    let value = |name: &str| {
        graph
            .input_named(root, from, name)
            .and_then(|i| graph.value(&node.inputs[i]))
    };
    let color = value("Color").map_or([1.0; 3], |c| c.color());
    let strength = value("Strength").map(|c| c.scalar());
    Ok(Some((color, strength)))
}

/// The colour and alpha inputs of a material that shows a colour unlit.
fn unlit(shader: &Shader) -> Option<(Sock, Option<Sock>)> {
    if let Some(background) = shader.socket("Background") {
        return Some((background, None));
    }
    let (tree, node) = shader.output?;
    let graph = &shader.graph;
    let mut socket = Sock {
        tree,
        node,
        index: 0,
        output: false,
        stack: Vec::new(),
    };
    if graph.node(tree, node).inputs.is_empty() {
        return None;
    }
    let mut alpha = None;
    let light_path = |socket: &Sock| -> Option<Sock> {
        let previous = graph.previous(socket)?;
        if graph.idname(&previous) != "ShaderNodeMixShader" {
            return None;
        }
        let factor = graph.previous_socket(&graph.input_of(&previous, 0))?;
        if graph.node(factor.tree, factor.node).idname != "ShaderNodeLightPath"
            || graph.socket(&factor).identifier != "Is Camera Ray"
        {
            return None;
        }
        let next = graph.input_of(&previous, 2);
        match graph.previous(&next) {
            Some(emission) if graph.idname(&emission) == "ShaderNodeEmission" => {
                Some(graph.input_of(&emission, 0))
            }
            _ => Some(next),
        }
    };
    if let Some(next) = light_path(&socket) {
        socket = next;
    } else {
        if let Some(previous) = graph.previous(&socket)
            && graph.idname(&previous) == "ShaderNodeMixShader"
            && graph
                .previous(&graph.input_of(&previous, 1))
                .is_some_and(|p| graph.idname(&p) == "ShaderNodeBsdfTransparent")
        {
            alpha = Some(graph.input_of(&previous, 0));
            socket = graph.input_of(&previous, 2);
        }
        if let Some(next) = light_path(&socket) {
            socket = next;
        }
    }
    if graph.socket(&socket).kind != graph::RGBA {
        let from = graph.previous_socket(&socket)?;
        if graph.socket(&from).kind != graph::RGBA {
            return None;
        }
    }
    Some((socket, alpha))
}

/// Occlusion, roughness and metallic sharing one texture.
fn orm_sockets(x: &mut Exporter<'_>, shader: &Shader) -> Result<Option<Vec<Sock>>, CommandError> {
    let occlusion = match shader.socket("Occlusion").filter(|s| shader.has_image(Some(s))) {
        Some(s) => s,
        None => match shader
            .gltf("Occlusion")
            .filter(|s| shader.has_image(Some(s)))
        {
            Some(s) => s,
            None => return Ok(None),
        },
    };
    let metallic = shader.socket("Metallic").filter(|s| shader.has_image(Some(s)));
    let roughness = shader.socket("Roughness").filter(|s| shader.has_image(Some(s)));
    let result = match (roughness, metallic) {
        (None, None) => match shader
            .gltf("MetallicRoughness")
            .filter(|s| shader.has_image(Some(s)))
        {
            Some(mr) => vec![occlusion, mr],
            None => return Ok(None),
        },
        (Some(r), None) => vec![occlusion, r],
        (None, Some(m)) => vec![occlusion, m],
        (Some(r), Some(m)) => vec![occlusion, r, m],
    };
    // Only images of one size pack together.
    let mut sizes = HashSet::new();
    for socket in &result {
        let Some(image) = texture::image_of(shader, socket) else {
            return Ok(None);
        };
        let pixels = super::image::pixels(x, image)?;
        sizes.insert((pixels.width, pixels.height));
    }
    Ok((sizes.len() == 1).then_some(result))
}

/// `export_unused_textures`: image nodes nothing else wrote.
fn unused_textures(
    x: &mut Exporter<'_>,
    shader: &Shader,
    work: &mut Work,
) -> Result<(), CommandError> {
    for (tree, node, stack) in &shader.all {
        if work.used_nodes.contains(&(*tree, *node))
            || shader.graph.node(*tree, *node).idname != "ShaderNodeTexImage"
            || shader.graph.node(*tree, *node).outputs.is_empty()
        {
            continue;
        }
        let socket = Sock {
            tree: *tree,
            node: *node,
            index: 0,
            output: true,
            stack: stack.clone(),
        };
        texture::gather(x, shader, std::slice::from_ref(&socket), false)?;
    }
    Ok(())
}

/// The document material of a gathered one with its UV maps resolved.
pub(super) fn place(
    x: &mut Exporter<'_>,
    material: Handle,
    gathered: &Rc<Gathered>,
    coords: Vec<u32>,
) -> usize {
    let key = (material.old(), gathered.tile, coords);
    if let Some(&found) = x.materials.finals.get(&key) {
        return found;
    }
    let mut json = gathered.json.clone();
    for ((slot, _), &coord) in gathered.uv.iter().zip(&key.2) {
        if coord != 0
            && let Some(info) = json.pointer_mut(&format!("/{slot}"))
        {
            info["texCoord"] = serde_json::json!(coord);
        }
    }
    let index = x.doc.materials.len();
    x.doc.materials.push(json);
    x.materials.finals.insert(key, index);
    x.materials
        .written
        .push((index, material, gathered.clone()));
    index
}

/// `__fix_json` and the material checks of `export.py`: empty extensions go
/// unless animated, and an extension that needs another goes without it.
pub(super) fn prune(x: &mut Exporter<'_>, animated: &HashSet<String>) {
    let mut used = Vec::new();
    for (index, material) in x.doc.materials.iter_mut().enumerate() {
        let is_animated = |name: &str| animated.contains(&format!("{index}/{name}"));
        let Some(map) = material.as_object_mut() else {
            continue;
        };
        if let Some(Value::Object(ext)) = map.get_mut("extensions") {
            ext.retain(|name, value| {
                name == "KHR_materials_unlit"
                    || value.as_object().is_some_and(|o| !o.is_empty())
                    || is_animated(name)
            });
            if !["transmission", "volume", "specular"]
                .iter()
                .any(|e| ext.contains_key(&format!("KHR_materials_{e}")))
            {
                ext.remove("KHR_materials_ior");
            }
            if !ext.contains_key("KHR_materials_transmission") {
                ext.remove("KHR_materials_volume");
            }
            if !ext.contains_key("KHR_materials_volume") {
                ext.remove("KHR_materials_dispersion");
            }
            if let Some(film) = ext.get("KHR_materials_iridescence") {
                let zero = |key: &str, default: f64| {
                    !is_animated("KHR_materials_iridescence")
                        && film.get(key).and_then(Value::as_f64).unwrap_or(default) == 0.0
                };
                if zero("iridescenceFactor", 0.0) || zero("iridescenceThicknessMaximum", 400.0) {
                    ext.remove("KHR_materials_iridescence");
                }
            }
            if ext.is_empty() {
                map.remove("extensions");
            }
        }
        if map
            .get("pbrMetallicRoughness")
            .and_then(Value::as_object)
            .is_some_and(Map::is_empty)
        {
            map.remove("pbrMetallicRoughness");
        }
        names(material, &mut used);
    }
    for name in used {
        x.doc.uses(name, false);
    }
}

const EXTENSIONS: [&str; 13] = [
    "KHR_materials_unlit",
    "KHR_materials_clearcoat",
    "KHR_materials_transmission",
    "KHR_materials_emissive_strength",
    "KHR_materials_volume",
    "KHR_materials_specular",
    "KHR_materials_sheen",
    "KHR_materials_anisotropy",
    "KHR_materials_iridescence",
    "KHR_materials_dispersion",
    "KHR_materials_ior",
    "KHR_texture_transform",
    "KHR_materials_variants",
];

fn names(value: &Value, out: &mut Vec<&'static str>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Object(ext)) = map.get("extensions") {
                for key in ext.keys() {
                    if let Some(name) = EXTENSIONS.iter().find(|e| *e == key)
                        && !out.contains(name)
                    {
                        out.push(name);
                    }
                }
            }
            for (key, value) in map {
                if key != "extras" {
                    names(value, out);
                }
            }
        }
        Value::Array(list) => list.iter().for_each(|v| names(v, out)),
        _ => {}
    }
}

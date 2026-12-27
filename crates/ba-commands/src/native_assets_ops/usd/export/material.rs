//! Materials as Blender writes them: a Preview Surface network (or the
//! viewport colours), an optional MaterialX network, their textures, and the
//! dome light of the world.
use super::graph::{Graph, Socket};
use super::layer::{Prim, Value};
use super::options::{Options, Textures};
use super::{Out, State, names};
use crate::native_assets_ops::{NativeContext, export::portable_image, failed};
use ba_core::dom::{Handle, NativeEngine, Result as DomResult, ShimError};
use ba_protocol::CommandError;
use glam::{DQuat, EulerRot};
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub(super) const SCOPE: &str = "_materials";

/// `eImageSource`.
const SOURCE_GENERATED: i64 = 4;
const SOURCE_TILED: i64 = 6;

enum Source {
    Image(Handle),
    /// A 1x1 image of the world colour.
    Color([f32; 3]),
}

struct Entry {
    handle: Handle,
    name: String,
    /// The first user's active UV map.
    uv: String,
}

pub(super) struct Materials {
    /// The stage file.
    stage: PathBuf,
    package: bool,
    list: Vec<Entry>,
    used: HashSet<String>,
    /// Files to write under `textures/`, by name.
    textures: Vec<(String, Source)>,
}

/// A shader child of the material being written.
struct Network<'a> {
    out: Out,
    path: &'a str,
}

impl Network<'_> {
    /// The shader called `name` of type `id`.
    fn shader(&mut self, name: &str, id: &'static str) -> String {
        self.out.child(name, "Shader");
        self.out.attr(Some(name), "info:id", "token", Value::Token(id.into()), None).uniform = true;
        format!("{}/{name}", self.path)
    }

    fn set(&mut self, shader: &str, input: &str, type_name: &'static str, value: Value<'static>) {
        self.out.attr(Some(shader), &format!("inputs:{input}"), type_name, value, None);
    }

    fn output(&mut self, shader: &str, output: &str, type_name: &'static str) -> String {
        self.out.child(shader, "Shader").declare(&format!("outputs:{output}"), type_name);
        format!("{}/{shader}.outputs:{output}", self.path)
    }

    fn connect(&mut self, shader: &str, input: &str, type_name: &'static str, source: String) {
        self.out.child(shader, "Shader").connect(&format!("inputs:{input}"), type_name, source);
    }
}

impl Materials {
    pub fn new(stage: &Path, package: bool) -> Self {
        Self {
            stage: stage.to_owned(),
            package,
            list: Vec::new(),
            used: HashSet::new(),
            textures: Vec::new(),
        }
    }

    /// The prim path `material` is bound at, registering it once.
    pub fn add(&mut self, engine: &NativeEngine, material: Handle, uv: &str, options: &Options) -> DomResult<String> {
        let name = match self.list.iter().find(|e| e.handle == material) {
            Some(entry) => entry.name.clone(),
            None => {
                let safe = names::safe(engine.value(material)?.id_name(), options.unicode);
                let name = names::unique(safe, &mut self.used);
                self.list.push(Entry { handle: material, name: name.clone(), uv: uv.to_owned() });
                name
            }
        };
        Ok(format!("{}/{SCOPE}/{name}", options.root))
    }

    pub fn scope(&mut self, engine: &NativeEngine, state_warnings: &mut Vec<String>, options: &Options, time: Option<f64>) -> DomResult<Option<Prim<'static>>> {
        if self.list.is_empty() {
            return Ok(None);
        }
        let mut scope = Prim::new(SCOPE, "Scope");
        for index in 0..self.list.len() {
            let entry = &self.list[index];
            let (handle, name, uv) = (entry.handle, entry.name.clone(), entry.uv.clone());
            let prim = self.material(engine, handle, &name, &uv, state_warnings, options, time)?;
            scope.children.push(prim);
        }
        Ok(Some(scope))
    }

    fn material(
        &mut self,
        engine: &NativeEngine,
        material: Handle,
        name: &str,
        uv: &str,
        warnings: &mut Vec<String>,
        options: &Options,
        time: Option<f64>,
    ) -> DomResult<Prim<'static>> {
        let path = format!("{}/{SCOPE}/{name}", options.root);
        let mut net = Network { out: Out::new(name, "Material"), path: &path };
        if options.materialx {
            net.out.prim.api("MaterialXConfigAPI");
        }
        net.out.prim.api("ColorSpaceAPI");
        net.out.attr(None, "colorSpace:name", "token", Value::Token("lin_rec709_scene".into()), None).uniform = true;
        let id_name = engine.value(material)?.id_name().to_owned();
        let properties = super::names::Properties {
            namespace: &options.namespace,
            blender_names: options.blender_names,
            custom: options.custom_properties,
        };
        properties.blender_name(&mut net.out.prim, "data_name", &id_name);
        properties.write(engine, material, &mut net.out.prim, time)?;

        let tree = engine.node_tree(material)?;
        match tree {
            Some(tree) if options.preview_surface => {
                let graph = Graph::read(engine, tree)?;
                self.preview_surface(&graph, &mut net, uv, warnings, options)?;
            }
            _ => viewport_surface(engine, material, &mut net)?,
        }
        if options.materialx {
            if let Some(tree) = tree {
                let graph = Graph::read(engine, tree)?;
                self.materialx(&graph, &mut net, warnings, options)?;
            }
        }
        Ok(net.out.finish())
    }

    fn preview_surface(
        &mut self,
        graph: &Graph<'_>,
        net: &mut Network<'_>,
        uv: &str,
        warnings: &mut Vec<String>,
        options: &Options,
    ) -> DomResult<()> {
        let Some(surface) = graph.first(&["ShaderNodeBsdfPrincipled", "ShaderNodeBsdfDiffuse"]) else {
            return Ok(());
        };
        let shader_name = names::safe(&graph.nodes[surface].name, options.unicode);
        net.shader(&shader_name, "UsdPreviewSurface");
        let output = net.output(&shader_name, "surface", "token");
        net.out.prim.connect("outputs:surface", "token", output);
        self.inputs(graph, net, &shader_name, surface, uv, warnings, options)?;

        let Some(displacement) = graph.first(&["ShaderNodeDisplacement"]) else {
            return Ok(());
        };
        if graph.text(displacement, "space") != "OBJECT" {
            warnings.push("Skipping displacement. Only Object Space displacement is supported by the UsdPreviewSurface.".into());
            return Ok(());
        }
        let node = &graph.nodes[displacement];
        let (Some(mid), Some(scale)) = (node.input("Midlevel"), node.input("Scale")) else {
            return Ok(());
        };
        if graph.link(mid).is_some() || graph.link(scale).is_some() {
            warnings.push("Skipping displacement. Midlevel and Scale must be constants.".into());
            return Ok(());
        }
        let output = net.output(&shader_name, "displacement", "token");
        net.out.prim.connect("outputs:displacement", "token", output);
        let Some(height) = node.input("Height") else {
            return Ok(());
        };
        if graph.link(height).is_some() {
            self.inputs(graph, net, &shader_name, displacement, uv, warnings, options)?;
        } else {
            let value = (graph.float(height) - graph.float(mid)) * graph.float(scale);
            net.set(&shader_name, "displacement", "float", Value::Float(value));
        }
        Ok(())
    }

    /// Blender's `process_inputs` over the sockets of `node`.
    #[allow(clippy::too_many_arguments)]
    fn inputs(
        &mut self,
        graph: &Graph<'_>,
        net: &mut Network<'_>,
        shader: &str,
        node: usize,
        uv: &str,
        warnings: &mut Vec<String>,
        options: &Options,
    ) -> DomResult<()> {
        for socket in &graph.nodes[node].inputs {
            let (input, type_name, default): (&str, &'static str, bool) = match socket.name.as_str() {
                "Base Color" | "Color" => ("diffuseColor", "color3f", true),
                "Emission Color" => ("emissiveColor", "color3f", true),
                "Roughness" => ("roughness", "float", true),
                "Metallic" => ("metallic", "float", true),
                "Specular IOR Level" => ("specular", "float", true),
                "Alpha" | "Transmission Weight" => ("opacity", "float", true),
                "IOR" => ("ior", "float", true),
                "Normal" => ("normal", "normal3f", false),
                "Coat Weight" => ("clearcoat", "float", true),
                "Coat Roughness" => ("clearcoatRoughness", "float", true),
                "Height" => ("displacement", "float", false),
                _ => continue,
            };
            let mut strength = 1.;
            if input == "emissiveColor" {
                let Some(socket) = graph.nodes[node].input("Emission Strength") else {
                    continue;
                };
                strength = graph.float(socket);
                if strength == 0. {
                    continue;
                }
            }
            if let Some((image_node, from)) = graph.traverse(socket, "ShaderNodeTexImage") {
                let from = from.to_owned();
                let texture = self.texture_shader(graph, net, image_node, options)?;
                let channel = if type_name == "float" {
                    match graph.traverse(socket, "ShaderNodeSeparateColor") {
                        Some((_, "Green")) => "g",
                        Some((_, "Blue")) => "b",
                        Some(_) => "r",
                        None if from == "Alpha" => "a",
                        None => "r",
                    }
                } else {
                    "rgb"
                };
                let source = net.output(&texture, channel, if channel == "rgb" { "float3" } else { "float" });
                net.connect(shader, input, type_name, source);
                if socket.name == "Transmission Weight" {
                    let (scale, bias) = match channel {
                        "r" => ([-1., 1., 1., 1.], [1., 0., 0., 0.]),
                        "g" => ([1., -1., 1., 1.], [0., 1., 0., 0.]),
                        "b" => ([1., 1., -1., 1.], [0., 0., 1., 0.]),
                        _ => ([-1., -1., -1., 1.], [1., 1., 1., 0.]),
                    };
                    scale_bias(net, &texture, scale, bias);
                }
                if input == "normal" && raw_colorspace(graph, image_node) {
                    scale_bias(net, &texture, [2.; 4], [-1.; 4]);
                }
                if input != "displacement" {
                    if let Some((mut math, _)) = graph.traverse(socket, "ShaderNodeVectorMath")
                        && graph.text(math, "operation") == "MULTIPLY_ADD"
                    {
                        if let Some(current) = graph.nodes[math].input("Vector")
                            && let Some((inner, _)) = graph.traverse(current, "ShaderNodeVectorMath")
                            && graph.text(inner, "operation") == "MULTIPLY_ADD"
                        {
                            math = inner;
                        }
                        let node = &graph.nodes[math];
                        if let (Some(scale), Some(bias)) = (node.input("Vector_001"), node.input("Vector_002")) {
                            let (s, b) = (graph.vector(scale), graph.vector(bias));
                            scale_bias(net, &texture, [s[0], s[1], s[2], 1.], [b[0], b[1], b[2], 0.]);
                        }
                    }
                } else if let (Some(mid), Some(scale)) =
                    (graph.nodes[node].input("Midlevel"), graph.nodes[node].input("Scale"))
                {
                    let (mid, s) = (graph.float(mid), graph.float(scale));
                    let bias = -mid * s;
                    scale_bias(net, &texture, [s, s, s, 1.], [bias, bias, bias, 0.]);
                }
                if let Some(vector) = graph.nodes[image_node].input("Vector") {
                    let source = self.uv_reader(graph, net, vector, uv, options);
                    net.connect(&texture, "st", "float2", source);
                }
                if input == "opacity" {
                    let threshold = opacity_threshold(graph, socket);
                    if threshold > 0. {
                        net.set(shader, "opacityThreshold", "float", Value::Float(threshold));
                    }
                }
                continue;
            }
            if let Some((attribute, from)) = graph.traverse(socket, "ShaderNodeAttribute")
                && graph.text(attribute, "attribute_type") == "GEOMETRY"
            {
                let (id, output_type) = match from {
                    "Color" => ("UsdPrimvarReader_float3", "float3"),
                    "Vector" => ("UsdPrimvarReader_vector", "float3"),
                    "Fac" => ("UsdPrimvarReader_float", "float"),
                    _ => {
                        warnings.push(format!("USD cannot read the '{from}' output of an Attribute node"));
                        continue;
                    }
                };
                let reader = names::safe(&graph.nodes[attribute].name, options.unicode);
                net.shader(&reader, id);
                let primvar = names::primvar(&graph.text(attribute, "attribute_name"), options.unicode);
                net.set(&reader, "varname", "string", Value::String(Cow::Owned(primvar)));
                let source = net.output(&reader, "result", output_type);
                net.connect(shader, input, type_name, source);
                continue;
            }
            if !default {
                continue;
            }
            match type_name {
                "float" => {
                    let mut value = graph.float(socket);
                    if input == "opacity" {
                        value = 1. - value;
                    }
                    net.set(shader, input, type_name, Value::Float(strength * value));
                }
                _ => {
                    let v = graph.vector(socket);
                    net.set(shader, input, type_name, Value::Float3(v.map(|c| strength * c)));
                }
            }
        }
        Ok(())
    }

    fn texture_shader(
        &mut self,
        graph: &Graph<'_>,
        net: &mut Network<'_>,
        node: usize,
        options: &Options,
    ) -> DomResult<String> {
        let engine = graph.engine;
        let shader = names::safe(&graph.nodes[node].name, options.unicode);
        net.shader(&shader, "UsdUVTexture");
        let Some(image) = engine.ptr(graph.nodes[node].handle, "image")? else {
            return Ok(shader);
        };
        if let Some(path) = self.asset(engine, image, options)? {
            net.set(&shader, "file", "asset", Value::Asset(Cow::Owned(path)));
        }
        let space = colorspace(engine, image);
        match space.as_str() {
            "Non-Color" | "Raw" => net.set(&shader, "sourceColorSpace", "token", Value::Token("raw".into())),
            "sRGB" => net.set(&shader, "sourceColorSpace", "token", Value::Token("sRGB".into())),
            _ => {}
        }
        if let Some(interop) = interop_id(&space) {
            net.out.child(&shader, "Shader").api("ColorSpaceAPI");
            net.out.attr(Some(&shader), "colorSpace:name", "token", Value::Token(interop.into()), None).uniform = true;
        }
        let wrap = match graph.text(node, "extension").as_str() {
            "REPEAT" => Some("repeat"),
            "EXTEND" => Some("clamp"),
            "CLIP" => Some("black"),
            "MIRROR" => Some("mirror"),
            _ => None,
        };
        if let Some(wrap) = wrap {
            net.set(&shader, "wrapS", "token", Value::Token(wrap.into()));
            net.set(&shader, "wrapT", "token", Value::Token(wrap.into()));
        }
        Ok(shader)
    }

    /// Blender's `create_uv_input`: the output a texture's `st` connects to.
    fn uv_reader(&mut self, graph: &Graph<'_>, net: &mut Network<'_>, socket: &Socket, uv: &str, options: &Options) -> String {
        if let Some((mapping, _)) = graph.traverse(socket, "ShaderNodeMapping") {
            let uv = if options.rename_uvmaps { "st" } else { uv };
            let node = &graph.nodes[mapping];
            let inner = node.input("Vector");
            if graph.text(mapping, "vector_type") != "POINT" {
                if let Some(inner) = inner {
                    return self.uv_reader(graph, net, inner, uv, options);
                }
            }
            let shader = names::safe(&node.name, options.unicode);
            net.shader(&shader, "UsdTransform2d");
            let vector = |name: &str, fallback: [f32; 3]| node.input(name).map_or(fallback, |s| graph.vector(s));
            let scale = vector("Scale", [1.; 3]);
            let translation = vector("Location", [0.; 3]);
            let rotation = vector("Rotation", [0.; 3]);
            net.set(&shader, "scale", "float2", Value::Float2([scale[0], scale[1]]));
            net.set(&shader, "translation", "float2", Value::Float2([translation[0], translation[1]]));
            net.set(&shader, "rotation", "float", Value::Float(rotation[2].to_degrees()));
            if let Some(inner) = inner {
                let source = self.uv_reader(graph, net, inner, uv, options);
                net.connect(&shader, "in", "float2", source);
            }
            return net.output(&shader, "result", "float2");
        }
        let (name, varname) = match graph.traverse(socket, "ShaderNodeUVMap") {
            Some((node, _)) => {
                let map = graph.text(node, "uv_map");
                let map = if map.is_empty() { uv.to_owned() } else { map };
                (names::safe(&graph.nodes[node].name, options.unicode), map)
            }
            None => ("uvmap".to_owned(), uv.to_owned()),
        };
        let varname = if options.rename_uvmaps && varname == uv { "st".to_owned() } else { varname };
        net.shader(&name, "UsdPrimvarReader_float2");
        net.set(&name, "varname", "string", Value::String(Cow::Owned(names::primvar(&varname, options.unicode))));
        net.output(&name, "result", "float2")
    }

    /// The asset path a shader refers to the image by, registering the file to
    /// write.
    pub fn asset(&mut self, engine: &NativeEngine, image: Handle, options: &Options) -> DomResult<Option<String>> {
        let value = engine.value(image)?;
        let source = value.int("source");
        let given = engine.image_filepath(image)?;
        let file = if given.is_empty() {
            None
        } else {
            let expanded = crate::expand_path(&given, &engine.file_path()).map_err(|e| ShimError::invalid(e.message))?;
            Some(PathBuf::from(expanded))
        };
        let packed = engine.image_packed_bytes(image)?;
        let generated = source == SOURCE_GENERATED || file.is_none() && packed.is_none();
        let file_name = match &file {
            Some(file) if !generated => file.file_name().map(|n| n.to_string_lossy().into_owned()),
            _ => None,
        };
        let file_name = file_name.unwrap_or_else(|| {
            let name = value.id_name();
            let extension = match &packed {
                Some(bytes) if bytes.starts_with(&[0xff, 0xd8]) => "jpg",
                _ => "png",
            };
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(&format!(".{extension}")) || extension == "jpg" && lower.ends_with(".jpeg") {
                name.to_owned()
            } else {
                format!("{name}.{extension}")
            }
        });
        let file_name = file_name.replace(['/', '\\'], "_");
        let stage_dir = self.stage.parent().unwrap_or(Path::new("."));
        // A package carries its textures.
        if options.textures == Textures::New || self.package {
            if !self.textures.iter().any(|(n, _)| *n == file_name) {
                self.textures.push((file_name.clone(), Source::Image(image)));
            }
            return Ok(Some(if options.relative_paths {
                format!("./textures/{file_name}")
            } else {
                format!("{}/textures/{file_name}", stage_dir.display())
            }));
        }
        Ok(Some(match file {
            Some(file) if !generated && packed.is_none() => {
                if options.relative_paths {
                    relative(&file, stage_dir)
                } else {
                    file.display().to_string()
                }
            }
            _ => format!("./textures/{file_name}"),
        }))
    }

    /// `file` as a path relative to the stage's directory.
    pub fn relative(&self, file: &Path) -> String {
        relative(file, self.stage.parent().unwrap_or(Path::new(".")))
    }

    /// The bytes of every texture written beside (or into) the stage.
    pub fn textures(
        &mut self,
        ctx: &mut NativeContext<'_>,
        warnings: &mut Vec<String>,
        options: &Options,
    ) -> Result<Vec<(String, Vec<u8>)>, CommandError> {
        let stage_dir = self.stage.parent().unwrap_or(Path::new(".")).to_owned();
        let mut out = Vec::new();
        for (name, source) in std::mem::take(&mut self.textures) {
            let image = match source {
                Source::Color(color) => {
                    out.push((format!("textures/{name}"), color_exr(color)?));
                    continue;
                }
                Source::Image(image) => image,
            };
            let value = ctx.engine.value(image)?;
            let tiled = value.int("source") == SOURCE_TILED;
            let tiles: Vec<i64> = if tiled { value.list("tiles").map(|t| t.int("tile_number")).collect() } else { Vec::new() };
            let given = ctx.engine.image_filepath(image)?;
            let packed = ctx.engine.image_packed_bytes(image)?;
            let file = if given.is_empty() {
                None
            } else {
                Some(PathBuf::from(crate::expand_path(&given, &ctx.engine.file_path())?))
            };
            let mut files = Vec::new();
            if tiled {
                for tile in tiles {
                    let number = tile.to_string();
                    let destination = name.replace("<UDIM>", &number);
                    let path = file.as_ref().map(|f| PathBuf::from(f.to_string_lossy().replace("<UDIM>", &number)));
                    files.push((destination, path));
                }
            } else {
                files.push((name.clone(), file.clone()));
            }
            for (destination, path) in files {
                let target = stage_dir.join("textures").join(&destination);
                if !self.package && !options.overwrite_textures && ctx.files.source(&target).is_ok_and(|p| p.exists()) {
                    continue;
                }
                // The source file itself is never overwritten.
                if !self.package && path.as_deref() == Some(target.as_path()) {
                    continue;
                }
                let bytes = if let Some(bytes) = &packed {
                    bytes.clone()
                } else {
                    let on_disk = path.as_deref().and_then(|p| ctx.files.source(p).ok()).filter(|p| p.is_file());
                    match on_disk {
                        Some(path) => match std::fs::read(&path) {
                            Ok(bytes) => bytes,
                            Err(error) => {
                                warnings.push(format!("could not copy texture '{}': {error}", path.display()));
                                continue;
                            }
                        },
                        None => match portable_image(ctx.engine, &*ctx.files, image) {
                            Ok(bytes) => bytes,
                            Err(error) => {
                                warnings.push(format!("could not export texture '{destination}': {}", error.message));
                                continue;
                            }
                        },
                    }
                };
                let bytes = if self.package && options.downscale > 0 {
                    downscale(&destination, bytes, options.downscale, warnings)
                } else {
                    bytes
                };
                out.push((format!("textures/{destination}"), bytes));
            }
        }
        Ok(out)
    }

    /// Blender's MaterialX network: an OpenPBR surface for a Principled BSDF.
    fn materialx(&mut self, graph: &Graph<'_>, net: &mut Network<'_>, warnings: &mut Vec<String>, options: &Options) -> DomResult<()> {
        let Some(surface) = graph.first(&["ShaderNodeBsdfPrincipled"]) else {
            warnings.push(format!("'{}': MaterialX export needs a Principled BSDF", net.out.prim.name));
            return Ok(());
        };
        let node = &graph.nodes[surface];
        net.out.attr(None, "config:mtlx:version", "string", Value::String("1.39".into()), None);
        let shader = format!("bnode__{}", names::safe(&node.name, options.unicode));
        net.shader(&shader, "ND_open_pbr_surface_surfaceshader");
        let output = net.output(&shader, "surface", "token");
        net.out.prim.connect("outputs:mtlx:surface", "token", output);
        let mut nodes = NodeGraph::default();
        let constant = |name: &str| node.input(name).map_or(0., |s| graph.float(s));
        let anisotropy = node.input("Anisotropic").map_or(0., |s| graph.float(s)) * 0.7;
        let anisotropy_linked = node.input("Anisotropic").is_some_and(|s| graph.link(s).is_some());
        // (input, type, source socket, factor)
        const COLOR: &str = "color3f";
        const FLOAT: &str = "float";
        let inputs: [(&str, &'static str, &str, f32); 34] = [
            ("base_weight", FLOAT, "", 1.),
            ("base_color", COLOR, "Base Color", 1.),
            ("base_diffuse_roughness", FLOAT, "Diffuse Roughness", 1.),
            ("base_metalness", FLOAT, "Metallic", 1.),
            ("specular_weight", FLOAT, "Specular IOR Level", 2.),
            ("specular_color", COLOR, "Specular Tint", 1.),
            ("specular_roughness", FLOAT, "Roughness", 1.),
            ("specular_ior", FLOAT, "IOR", 1.),
            ("specular_roughness_anisotropy", FLOAT, "Anisotropic", 0.7),
            ("transmission_weight", FLOAT, "Transmission Weight", 1.),
            ("transmission_color", COLOR, "Base Color", 1.),
            ("subsurface_weight", FLOAT, "Subsurface Weight", 1.),
            ("subsurface_color", COLOR, "Base Color", 1.),
            ("subsurface_radius_scale", COLOR, "Subsurface Radius", 1.),
            ("subsurface_radius", FLOAT, "Subsurface Scale", 1.),
            ("subsurface_scatter_anisotropy", FLOAT, "Subsurface Anisotropy", 1.),
            ("fuzz_weight", FLOAT, "Sheen Weight", 1.),
            ("fuzz_color", COLOR, "Sheen Tint", 1.),
            ("fuzz_roughness", FLOAT, "Sheen Roughness", 1.),
            ("coat_weight", FLOAT, "Coat Weight", 1.),
            ("coat_color", COLOR, "Coat Tint", 1.),
            ("coat_roughness", FLOAT, "Coat Roughness", 1.),
            ("coat_ior", FLOAT, "Coat IOR", 1.),
            ("emission_luminance", FLOAT, "Emission Strength", 1.),
            ("emission_color", COLOR, "Emission Color", 1.),
            ("thin_film_thickness", FLOAT, "Thin Film Thickness", 0.001),
            ("thin_film_ior", FLOAT, "Thin Film IOR", 1.),
            ("geometry_opacity", FLOAT, "Alpha", 1.),
            ("thin_film_weight", FLOAT, "", 1.),
            ("geometry_normal", "float3", "Normal", 1.),
            ("geometry_coat_normal", "float3", "Coat Normal", 1.),
            ("geometry_thin_walled", "bool", "Thin Wall", 1.),
            ("geometry_tangent", "float3", "Tangent", 1.),
            ("coat_darkening", FLOAT, "-", 1.),
        ];
        for (input, type_name, source, factor) in inputs {
            if input == "thin_film_weight" {
                let weight = if constant("Thin Film Thickness") > 0. { 1. } else { 0. };
                net.set(&shader, input, type_name, Value::Float(weight));
                continue;
            }
            if input == "geometry_tangent" {
                if let Some(socket) = node.input(source).filter(|s| graph.link(s).is_some()) {
                    if let Some(out) = self.mtlx_input(graph, &mut nodes, net, socket, type_name, 1., options)? {
                        net.connect(&shader, input, type_name, out);
                    }
                    continue;
                }
                let rotation = -(constant("Anisotropic Rotation") * 360. + 90.);
                let out = nodes.tangent(net, node.input("Normal").is_none_or(|s| graph.link(s).is_none()), rotation, anisotropy > 0. || anisotropy_linked);
                net.connect(&shader, input, type_name, out);
                continue;
            }
            let socket = node.input(source);
            match socket {
                Some(socket) if graph.link(socket).is_some() => {
                    match self.mtlx_input(graph, &mut nodes, net, socket, type_name, factor, options)? {
                        Some(out) => net.connect(&shader, input, type_name, out),
                        None => warnings.push(format!("MaterialX export cannot convert the node driving '{source}'")),
                    }
                }
                Some(_) if type_name == "float3" => {
                    net.out.child(&shader, "Shader").declare(&format!("inputs:{input}"), type_name);
                }
                Some(socket) if type_name == "bool" => {
                    let value = graph.default(socket).and_then(|v| v.as_bool()).unwrap_or(false);
                    net.set(&shader, input, type_name, Value::Bool(value));
                }
                Some(socket) if type_name == COLOR => {
                    let value = graph.vector(socket).map(|c| c * factor);
                    net.set(&shader, input, type_name, Value::Float3(value));
                }
                Some(socket) => {
                    net.set(&shader, input, type_name, Value::Float(graph.float(socket) * factor));
                }
                None if input == "base_weight" => net.set(&shader, input, type_name, Value::Float(1.)),
                None => net.out.child(&shader, "Shader").declare(&format!("inputs:{input}"), type_name),
            }
        }
        for (input, type_name) in [
            ("coat_roughness_anisotropy", FLOAT),
            ("geometry_coat_tangent", "float3"),
            ("transmission_depth", FLOAT),
            ("transmission_dispersion_abbe_number", FLOAT),
            ("transmission_dispersion_scale", FLOAT),
            ("transmission_scatter", COLOR),
            ("transmission_scatter_anisotropy", FLOAT),
        ] {
            net.out.child(&shader, "Shader").declare(&format!("inputs:{input}"), type_name);
        }
        if let Some(graph) = nodes.finish() {
            net.out.prim.children.push(graph);
        }
        Ok(())
    }

    /// A linked MaterialX input fed by an image texture, optionally through a
    /// Normal Map.
    #[allow(clippy::too_many_arguments)]
    fn mtlx_input(
        &mut self,
        graph: &Graph<'_>,
        nodes: &mut NodeGraph,
        net: &mut Network<'_>,
        socket: &Socket,
        type_name: &'static str,
        factor: f32,
        options: &Options,
    ) -> DomResult<Option<String>> {
        let normal = graph.traverse(socket, "ShaderNodeNormalMap").map(|(n, _)| n);
        let Some((image_node, from)) = graph.traverse(socket, "ShaderNodeTexImage") else {
            return Ok(None);
        };
        let channel = match graph.traverse(socket, "ShaderNodeSeparateColor") {
            Some((_, "Green")) => 1,
            Some((_, "Blue")) => 2,
            Some(_) => 0,
            None if from == "Alpha" => 3,
            None => 0,
        };
        let Some(image) = graph.engine.ptr(graph.nodes[image_node].handle, "image")? else {
            return Ok(None);
        };
        let Some(path) = self.asset(graph.engine, image, options)? else {
            return Ok(None);
        };
        let srgb = colorspace(graph.engine, image) == "sRGB";
        let interpolation = if graph.text(image_node, "interpolation") == "Closest" { "closest" } else { "linear" };
        let address = match graph.text(image_node, "extension").as_str() {
            "EXTEND" => "clamp",
            "CLIP" => "constant",
            "MIRROR" => "mirror",
            _ => "periodic",
        };
        let name = format!("bnode__{}_Color", names::safe(&graph.nodes[image_node].name, options.unicode));
        let vector = normal.is_some();
        let kind = if vector { "ND_image_vector3" } else { "ND_image_color4" };
        let texcoord = nodes.texcoord(net);
        let image = nodes.named(net, &name, kind);
        let attribute = nodes.out.attr(Some(&image), "inputs:file", "asset", Value::Asset(Cow::Owned(path)), None);
        if srgb {
            attribute.color_space = Some("srgb_texture");
        }
        nodes.set(&image, "filtertype", "string", Value::String(interpolation.into()));
        nodes.connect(&image, "texcoord", "float2", texcoord);
        nodes.set(&image, "uaddressmode", "string", Value::String(address.into()));
        nodes.set(&image, "vaddressmode", "string", Value::String(address.into()));
        let source = nodes.output(net, &image, if vector { "float3" } else { "color4f" });
        let mut result = match (vector, type_name) {
            (true, _) => {
                let node = nodes.unnamed(net, "ND_normalmap_float");
                nodes.connect(&node, "in", "float3", source);
                let strength = normal
                    .and_then(|n| graph.nodes[n].input("Strength"))
                    .map_or(1., |s| graph.float(s));
                nodes.set(&node, "scale", "float", Value::Float(strength));
                nodes.output(net, &node, "float3")
            }
            (false, "color3f") => {
                let node = nodes.unnamed(net, "ND_convert_color4_color3");
                nodes.connect(&node, "in", "color4f", source);
                nodes.output(net, &node, "color3f")
            }
            (false, _) => {
                let node = nodes.unnamed(net, "ND_extract_color4");
                nodes.connect(&node, "in", "color4f", source);
                nodes.set(&node, "index", "int", Value::Int(channel));
                nodes.output(net, &node, "float")
            }
        };
        if factor != 1. && type_name == "float" {
            let node = nodes.unnamed(net, "ND_multiply_float");
            nodes.connect(&node, "in1", "float", result);
            nodes.set(&node, "in2", "float", Value::Float(factor));
            result = nodes.output(net, &node, "float");
        }
        Ok(Some(nodes.promote(net, &result, type_name)))
    }
}

/// The `NodeGraphs` prim of a MaterialX network.
struct NodeGraph {
    out: Out,
    count: usize,
    texcoord: Option<String>,
}

impl Default for NodeGraph {
    fn default() -> Self {
        Self { out: Out::new("NodeGraphs", "NodeGraph"), count: 0, texcoord: None }
    }
}

impl NodeGraph {
    fn path(&self, net: &Network<'_>) -> String {
        format!("{}/NodeGraphs", net.path)
    }

    fn named(&mut self, _net: &Network<'_>, name: &str, id: &'static str) -> String {
        self.out.child(name, "Shader");
        self.out.attr(Some(name), "info:id", "token", Value::Token(id.into()), None).uniform = true;
        name.to_owned()
    }

    fn unnamed(&mut self, net: &Network<'_>, id: &'static str) -> String {
        let name = match self.count {
            0 => "node".to_owned(),
            n => format!("node_{n:03}"),
        };
        self.count += 1;
        self.named(net, &name, id)
    }

    fn set(&mut self, node: &str, input: &str, type_name: &'static str, value: Value<'static>) {
        self.out.attr(Some(node), &format!("inputs:{input}"), type_name, value, None);
    }

    fn connect(&mut self, node: &str, input: &str, type_name: &'static str, source: String) {
        self.out.child(node, "Shader").connect(&format!("inputs:{input}"), type_name, source);
    }

    fn output(&mut self, net: &Network<'_>, node: &str, type_name: &'static str) -> String {
        self.out.child(node, "Shader").declare("outputs:out", type_name);
        format!("{}/{node}.outputs:out", self.path(net))
    }

    /// Expose a node output on the graph for the surface shader.
    fn promote(&mut self, net: &Network<'_>, source: &str, type_name: &'static str) -> String {
        let node = source
            .strip_suffix(".outputs:out")
            .and_then(|p| p.rsplit_once('/'))
            .map_or("out", |(_, n)| n);
        let output = format!("outputs:{node}_out");
        self.out.prim.connect(&output, type_name, source.to_owned());
        format!("{}.{output}", self.path(net))
    }

    fn texcoord(&mut self, net: &Network<'_>) -> String {
        if let Some(path) = &self.texcoord {
            return path.clone();
        }
        let node = self.named(net, "node_texcoord", "ND_texcoord_vector2");
        let path = self.output(net, &node, "float2");
        self.texcoord = Some(path.clone());
        path
    }

    /// The default tangent Blender's export computes from the world frame.
    fn tangent(&mut self, net: &Network<'_>, own_normal: bool, rotation: f32, rotated: bool) -> String {
        let normal = own_normal.then(|| {
            let normal = self.unnamed(net, "ND_normal_vector3");
            self.set(&normal, "space", "string", Value::String("world".into()));
            let source = self.output(net, &normal, "float3");
            let unit = self.unnamed(net, "ND_normalize_vector3");
            self.connect(&unit, "in", "float3", source);
            self.output(net, &unit, "float3")
        });
        let tangent = self.unnamed(net, "ND_tangent_vector3");
        self.set(&tangent, "space", "string", Value::String("world".into()));
        let source = self.output(net, &tangent, "float3");
        let unit = self.unnamed(net, "ND_normalize_vector3");
        self.connect(&unit, "in", "float3", source);
        let mut result = self.output(net, &unit, "float3");
        if let Some(normal) = normal {
            let turn = self.unnamed(net, "ND_rotate3d_vector3");
            self.set(&turn, "amount", "float", Value::Float(rotation));
            self.connect(&turn, "axis", "float3", normal);
            self.connect(&turn, "in", "float3", result.clone());
            let source = self.output(net, &turn, "float3");
            let unit = self.unnamed(net, "ND_normalize_vector3");
            self.connect(&unit, "in", "float3", source);
            let turned = self.output(net, &unit, "float3");
            if rotated {
                result = turned;
            }
        }
        self.promote(net, &result, "float3")
    }

    fn finish(self) -> Option<Prim<'static>> {
        (!self.out.prim.children.is_empty()).then(|| self.out.finish())
    }
}

fn scale_bias(net: &mut Network<'_>, texture: &str, scale: [f32; 4], bias: [f32; 4]) {
    net.set(texture, "scale", "float4", Value::Float4(scale));
    net.set(texture, "bias", "float4", Value::Float4(bias));
}

fn viewport_surface(engine: &NativeEngine, material: Handle, net: &mut Network<'_>) -> DomResult<()> {
    let number = |key: &str, fallback: f32| {
        engine.get_json(material, key).ok().and_then(|v| v.as_f64()).map_or(fallback, |v| v as f32)
    };
    let color = crate::native_assets_ops::scene::floats::<4>(engine.get_json(material, "diffuse_color").ok())
        .map_or([0.8; 3], |c| [c[0], c[1], c[2]]);
    net.shader("previewShader", "UsdPreviewSurface");
    net.set("previewShader", "diffuseColor", "color3f", Value::Float3(color));
    net.set("previewShader", "roughness", "float", Value::Float(number("roughness", 0.4)));
    net.set("previewShader", "metallic", "float", Value::Float(number("metallic", 0.)));
    let output = net.output("previewShader", "surface", "token");
    net.out.prim.connect("outputs:surface", "token", output);
    Ok(())
}

fn colorspace(engine: &NativeEngine, image: Handle) -> String {
    engine
        .get_json(image, "colorspace_settings.name")
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "sRGB".to_owned())
}

fn raw_colorspace(graph: &Graph<'_>, node: usize) -> bool {
    graph
        .engine
        .ptr(graph.nodes[node].handle, "image")
        .ok()
        .flatten()
        .is_some_and(|image| matches!(colorspace(graph.engine, image).as_str(), "Non-Color" | "Raw"))
}

/// The color interop ids of Blender's builtin spaces.
fn interop_id(space: &str) -> Option<&'static str> {
    Some(match space {
        "sRGB" => "srgb_rec709_display",
        "Linear Rec.709" => "lin_rec709_scene",
        "Linear Rec.2020" => "lin_rec2020_scene",
        "ACEScg" => "lin_ap1_scene",
        "ACES2065-1" => "lin_ap0_scene",
        "Non-Color" => "data",
        _ => return None,
    })
}

/// The cutoff of Blender's two alpha-clip node patterns.
fn opacity_threshold(graph: &Graph<'_>, socket: &Socket) -> f32 {
    let Some((math, _)) = graph.traverse(socket, "ShaderNodeMath") else {
        return 0.;
    };
    match graph.text(math, "operation").as_str() {
        "ROUND" => 0.5,
        "SUBTRACT" => {
            let node = &graph.nodes[math];
            if node.input("Value").map(|s| graph.float(s)) != Some(1.) {
                return 0.;
            }
            let Some((less, _)) = node.input("Value_001").and_then(|s| graph.traverse(s, "ShaderNodeMath")) else {
                return 0.;
            };
            if graph.text(less, "operation") != "LESS_THAN" {
                return 0.;
            }
            graph.nodes[less].input("Value_001").map_or(0., |s| graph.float(s))
        }
        _ => 0.,
    }
}

/// `get_relative_path` from the stage's directory.
fn relative(file: &Path, stage_dir: &Path) -> String {
    let file_parts: Vec<_> = file.components().collect();
    let dir_parts: Vec<_> = stage_dir.components().collect();
    let common = file_parts.iter().zip(&dir_parts).take_while(|(a, b)| a == b).count();
    if common == 0 {
        return file.display().to_string();
    }
    let mut out = PathBuf::new();
    for _ in common..dir_parts.len() {
        out.push("..");
    }
    for part in &file_parts[common..] {
        out.push(part);
    }
    let text = out.to_string_lossy().replace('\\', "/");
    if text.starts_with("..") { text } else { format!("./{text}") }
}

fn color_exr(color: [f32; 3]) -> Result<Vec<u8>, CommandError> {
    use exr::prelude::*;
    let mut out = std::io::Cursor::new(Vec::new());
    Image::from_channels((1, 1), SpecificChannels::rgb(move |_: Vec2<usize>| (color[0], color[1], color[2])))
        .write()
        .to_buffered(&mut out)
        .map_err(|e| failed(format!("Cannot encode the world colour texture: {e}")))?;
    Ok(out.into_inner())
}

/// `usdz_downscale_size`: the longest side becomes `size`.
fn downscale(name: &str, bytes: Vec<u8>, size: u32, warnings: &mut Vec<String>) -> Vec<u8> {
    let Ok(image) = image::load_from_memory(&bytes) else {
        warnings.push(format!("could not downscale texture '{name}': unsupported image format"));
        return bytes;
    };
    let (width, height) = (image.width(), image.height());
    let longest = width.max(height);
    if longest <= size {
        return bytes;
    }
    let scaled = |side: u32| ((u64::from(side) * u64::from(size)) / u64::from(longest)).max(1) as u32;
    let resized = image.resize_exact(scaled(width), scaled(height), image::imageops::FilterType::Triangle);
    let format = image::ImageFormat::from_path(name).unwrap_or(image::ImageFormat::Png);
    let mut out = std::io::Cursor::new(Vec::new());
    match resized.write_to(&mut out, format) {
        Ok(()) => out.into_inner(),
        Err(error) => {
            warnings.push(format!("could not downscale texture '{name}': {error}"));
            bytes
        }
    }
}

/// `convert_world_material`: a dome light from the world's background or
/// environment texture.
pub(super) fn dome(engine: &NativeEngine, state: &mut State, used: &mut HashSet<String>) -> DomResult<Option<Prim<'static>>> {
    let scene = engine.active_scene()?;
    let Some(world) = engine.ptr(scene, "world")? else {
        return Ok(None);
    };
    let Some(tree) = engine.node_tree(world)? else {
        return Ok(None);
    };
    let graph = Graph::read(engine, tree)?;
    let output = graph
        .nodes
        .iter()
        .position(|n| {
            n.kind == "ShaderNodeOutputWorld"
                && engine.get_json(n.handle, "is_active_output").ok().and_then(|v| v.as_bool()) != Some(false)
        });
    let Some(output) = output else {
        return Ok(None);
    };
    let mut found = World::default();
    let mut seen = HashSet::new();
    search(&graph, output, &mut found, &mut seen)?;
    if found.color.is_none() && found.image.is_none() {
        return Ok(None);
    }
    let name = names::unique("env_light".to_owned(), used);
    let mut out = Out::new(name, "DomeLight");
    out.prim.api("ColorSpaceAPI");
    out.attr(None, "colorSpace:name", "token", Value::Token("lin_rec709_scene".into()), None).uniform = true;
    if let Some(image) = found.image {
        let Some(path) = state.materials.asset(engine, image, &state.options)? else {
            return Ok(None);
        };
        out.attr(None, "inputs:texture:file", "asset", Value::Asset(Cow::Owned(path)), None);
        if let Some(multiply) = found.multiply {
            out.attr(None, "inputs:color", "color3f", Value::Float3(multiply), None);
        }
        let turn = found.turn.unwrap_or(DQuat::IDENTITY);
        let (z, y, x) = turn.to_euler(EulerRot::ZYX);
        let angles = [x.to_degrees() as f32, y.to_degrees() as f32, z.to_degrees() as f32];
        out.attr(None, "xformOp:rotateXYZ", "float3", Value::Float3(angles), None);
        out.attr(None, "xformOpOrder", "token[]", Value::Tokens(vec!["xformOp:rotateXYZ".into()]), None).uniform = true;
    } else if let Some((color, strength)) = found.color {
        out.attr(None, "inputs:intensity", "float", Value::Float(strength), None);
        let byte = |c: f32| (c.clamp(0., 1.) * 255.) as u8;
        let file = format!("color_{:02x}{:02x}{:02x}.exr", byte(color[0]), byte(color[1]), byte(color[2]));
        if !state.materials.textures.iter().any(|(n, _)| *n == file) {
            state.materials.textures.push((file.clone(), Source::Color(color)));
        }
        let asset = format!("./textures/{file}");
        out.attr(None, "inputs:texture:file", "asset", Value::Asset(Cow::Owned(asset)), None);
    }
    Ok(Some(out.finish()))
}

#[derive(Default)]
struct World {
    /// Background colour and strength.
    color: Option<([f32; 3], f32)>,
    image: Option<Handle>,
    multiply: Option<[f32; 3]>,
    turn: Option<DQuat>,
}

/// Blender's `node_chain_iterator` from the output through its inputs.
fn search(graph: &Graph<'_>, node: usize, found: &mut World, seen: &mut HashSet<usize>) -> DomResult<()> {
    let sources: Vec<usize> = graph.nodes[node].inputs.iter().filter_map(|s| graph.link(s).map(|(n, _)| n)).collect();
    for source in sources {
        if !seen.insert(source) {
            continue;
        }
        let from = &graph.nodes[source];
        let kind = from.kind.as_str();
        if found.color.is_none() && kind == "ShaderNodeBackground" {
            let color = from.input("Color").map_or([0.; 3], |s| graph.vector(s));
            let strength = from.input("Strength").map_or(1., |s| graph.float(s));
            found.color = Some((color, strength));
        } else if found.image.is_none() && kind == "ShaderNodeTexEnvironment" {
            found.image = graph.engine.ptr(from.handle, "image")?;
            found.turn = Some(
                DQuat::from_rotation_z(std::f64::consts::FRAC_PI_2) * DQuat::from_rotation_x(std::f64::consts::FRAC_PI_2),
            );
        } else if found.image.is_none() && found.multiply.is_none() && kind == "ShaderNodeVectorMath" {
            if graph.text(source, "operation") == "MULTIPLY" {
                found.multiply = from.input("Vector_001").map(|s| graph.vector(s));
            }
        } else if found.image.is_some() && kind == "ShaderNodeMapping" {
            if let Some(rotation) = from.input("Rotation") {
                let [x, y, z] = graph.vector(rotation).map(f64::from);
                let turn = DQuat::from_rotation_x(-x) * DQuat::from_rotation_y(-y) * DQuat::from_rotation_z(-z);
                found.turn = Some(turn * found.turn.unwrap_or(DQuat::IDENTITY));
            }
        }
        search(graph, source, found, seen)?;
    }
    Ok(())
}

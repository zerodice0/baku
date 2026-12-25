use super::{Geometry, Node};
use crate::native_assets_ops::model::{
    LightKind, Material, Mesh, Model, Projection, Target, matrix,
};
use glam::Mat4;
use openusd::{sdf::{self, AbstractData}, usda, usdc, usdz, vt::Value};
use std::{
    collections::{HashMap, HashSet},
    fmt::{Display, Write},
    io::{self, Cursor, Seek},
};

type Textures = Vec<(String, Vec<u8>)>;
type ArrayFields = Vec<(String, Value)>;

struct MeshArrays<'a> {
    path: &'a str,
    fields: &'a mut ArrayFields,
}

impl MeshArrays<'_> {
    fn record(
        &mut self, out: &mut String, decl: &str, mode: Option<&str>, value: Value,
    ) {
        let (_, name) = decl.split_once(' ').unwrap();
        // The text describes the same property and metadata as USDA. Insert
        // its typed final value in place before the crate writer sees it.
        let _ = write!(out, "{decl} = []");
        if let Some(mode) = mode {
            let _ = write!(out, " (interpolation = \"{mode}\")");
        }
        out.push('\n');
        self.fields.push((format!("{}.{}", self.path, name), value));
    }

    fn tuples3(&mut self, out: &mut String, decl: &str, rows: &[[f32; 3]], mode: Option<&str>) {
        if rows.iter().flatten().all(|v| v.is_finite()) {
            self.record(out, decl, mode, Value::Vec3fVec(rows.iter().copied().map(Into::into).collect()));
        } else {
            attr_tuples(out, decl, rows, mode);
        }
    }

    fn tuples2(&mut self, out: &mut String, decl: &str, rows: &[[f32; 2]], mode: Option<&str>) {
        if rows.iter().flatten().all(|v| v.is_finite()) {
            self.record(out, decl, mode, Value::Vec2fVec(rows.iter().copied().map(Into::into).collect()));
        } else {
            attr_tuples(out, decl, rows, mode);
        }
    }

    fn ints<I: Iterator<Item = usize>>(&mut self, out: &mut String, decl: &str, values: impl Fn() -> I) {
        if let Ok(rows) = values().map(i32::try_from).collect::<Result<Vec<_>, _>>() {
            self.record(out, decl, None, Value::IntVec(rows));
        } else {
            attr_array(out, decl, values());
        }
    }
}

pub(super) fn ident(name: &str) -> String {
    let mut id = String::with_capacity(name.len());
    for (i, c) in name.chars().enumerate() {
        if i == 0 && c.is_ascii_digit() {
            id.push('_');
        }
        id.push(if c.is_ascii_alphanumeric() || c == '_' {
            c
        } else {
            '_'
        });
    }
    if id.is_empty() {
        id.push_str("Prim");
    }
    id
}

fn unique(name: &str, used: &mut HashSet<String>) -> String {
    let base = ident(name);
    if used.insert(base.clone()) {
        return base;
    }
    for i in 1.. {
        let name = format!("{base}_{i}");
        if used.insert(name.clone()) {
            return name;
        }
    }
    unreachable!()
}

pub(super) fn list<T: Display>(out: &mut String, values: impl IntoIterator<Item = T>) {
    out.push('[');
    for (i, value) in values.into_iter().enumerate() {
        if i != 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{value}");
    }
    out.push(']');
}

fn tuple<T: Display>(out: &mut String, values: &[T]) {
    out.push('(');
    for (i, value) in values.iter().enumerate() {
        if i != 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{value}");
    }
    out.push(')');
}

pub(super) fn tuples<T: Display, const N: usize>(out: &mut String, values: &[[T; N]]) {
    out.push('[');
    for (i, value) in values.iter().enumerate() {
        if i != 0 {
            out.push_str(", ");
        }
        tuple(out, value);
    }
    out.push(']');
}

pub(super) fn transform(out: &mut String, value: Mat4) {
    let cols = value.to_cols_array_2d();
    out.push('(');
    for (i, row) in cols.iter().enumerate() {
        if i != 0 {
            out.push_str(", ");
        }
        tuple(out, row);
    }
    out.push(')');
}

fn attr_array<T: Display>(out: &mut String, decl: &str, values: impl IntoIterator<Item = T>) {
    let _ = write!(out, "{decl} = ");
    list(out, values);
    out.push('\n');
}

fn attr_tuples<T: Display, const N: usize>(
    out: &mut String,
    decl: &str,
    values: &[[T; N]],
    mode: Option<&str>,
) {
    let _ = write!(out, "{decl} = ");
    tuples(out, values);
    if let Some(mode) = mode {
        let _ = write!(out, " (interpolation = \"{mode}\")");
    }
    out.push('\n');
}

fn mesh_body(
    out: &mut String,
    mesh: &Mesh,
    kind: &Geometry,
    model: &Model,
    material_paths: &[String],
    index: usize,
    mut arrays: Option<MeshArrays<'_>>,
) {
    let polygon = matches!(kind, Geometry::Polygon { .. });
    let animated = model.usd.mesh_samples.get(&index);
    let topology_moves = animated.is_some_and(|frames| {
        frames.windows(2).any(|pair| {
            pair[0].1.corners != pair[1].1.corners || pair[0].1.offsets != pair[1].1.offsets
        })
    });
    if let Some(frames) = animated {
        out.push_str("point3f[] points.timeSamples = {\n");
        for (frame, sample) in frames {
            let _ = write!(out, "{frame}: ");
            tuples(out, &sample.positions);
            out.push_str(",\n");
        }
        out.push_str("}\n");
    } else if let Some(arrays) = arrays.as_mut() {
        arrays.tuples3(out, "point3f[] points", &mesh.positions, None);
    } else {
        attr_tuples(out, "point3f[] points", &mesh.positions, None);
    }
    match kind {
        Geometry::Polygon { subdivision } => {
            let scheme = match *subdivision {
                Some("CATMULL_CLARK") => "catmullClark",
                Some("SIMPLE") => "bilinear",
                _ => "none",
            };
            let double_sided = mesh.slots.is_empty()
                || mesh
                    .slots
                    .iter()
                    .any(|&slot| slot.is_none_or(|i| model.materials[i].double_sided));
            let _ = writeln!(
                out,
                "uniform token subdivisionScheme = \"{scheme}\"\nuniform bool doubleSided = {double_sided}"
            );
            if let Some(frames) = animated.filter(|_| topology_moves) {
                out.push_str("int[] faceVertexCounts.timeSamples = {\n");
                for (frame, sample) in frames {
                    let _ = write!(out, "{frame}: ");
                    list(out, sample.offsets.windows(2).map(|w| w[1] - w[0]));
                    out.push_str(",\n");
                }
                out.push_str("}\nint[] faceVertexIndices.timeSamples = {\n");
                for (frame, sample) in frames {
                    let _ = write!(out, "{frame}: ");
                    list(out, &sample.corners);
                    out.push_str(",\n");
                }
                out.push_str("}\n");
            } else if let Some(arrays) = arrays.as_mut() {
                arrays.ints(out, "int[] faceVertexCounts", || mesh.faces().map(|f| f.len()));
                arrays.ints(out, "int[] faceVertexIndices", || mesh.corners.iter().map(|&v| v as usize));
            } else {
                attr_array(out, "int[] faceVertexCounts", mesh.faces().map(|f| f.len()));
                attr_array(out, "int[] faceVertexIndices", &mesh.corners);
            }
            if !mesh.normals.is_empty() {
                let decl = "normal3f[] normals";
                if let Some(arrays) = arrays.as_mut() {
                    arrays.tuples3(out, decl, &mesh.normals, Some("faceVarying"));
                } else {
                    attr_tuples(out, decl, &mesh.normals, Some("faceVarying"));
                }
            }
            if !mesh.uvs.is_empty() {
                let decl = "texCoord2f[] primvars:st";
                if let Some(arrays) = arrays.as_mut() {
                    arrays.tuples2(out, decl, &mesh.uvs, Some("faceVarying"));
                } else {
                    attr_tuples(out, decl, &mesh.uvs, Some("faceVarying"));
                }
            }
            let mut names = HashSet::from([
                "st".to_owned(),
                "displayColor".to_owned(),
                "displayOpacity".to_owned(),
            ]);
            for (name, uv) in &mesh.extra_uvs {
                let name = unique(name, &mut names);
                let decl = format!("texCoord2f[] primvars:{name}");
                if let Some(arrays) = arrays.as_mut() {
                    arrays.tuples2(out, &decl, uv, Some("faceVarying"));
                } else {
                    attr_tuples(out, &decl, uv, Some("faceVarying"));
                }
            }
            if let Some((_, values)) = mesh
                .colors
                .iter()
                .find(|(name, _)| name == "displayColor")
                .or(mesh.colors.first())
            {
                let colors: Vec<_> = values.iter().map(|v| [v[0], v[1], v[2]]).collect();
                attr_tuples(
                    out,
                    "color3f[] primvars:displayColor",
                    &colors,
                    Some("faceVarying"),
                );
                if values.iter().any(|c| c[3] != 1.) {
                    out.push_str("float[] primvars:displayOpacity = ");
                    list(out, values.iter().map(|c| c[3]));
                    out.push_str(" (interpolation = \"faceVarying\")\n");
                }
            }
            for (name, colors) in &mesh.colors {
                if name == "displayColor" {
                    continue;
                }
                let name = unique(name, &mut names);
                attr_tuples(
                    out,
                    &format!("color4f[] primvars:{name}"),
                    colors,
                    Some("faceVarying"),
                );
            }
            for (name, width, values) in &mesh.custom_attrs {
                let ty = match width {
                    1 => "float",
                    2 => "float2",
                    3 => "float3",
                    4 => "float4",
                    _ => continue,
                };
                let name = unique(name, &mut names);
                let _ = write!(out, "{ty}[] primvars:{name} = [");
                for (i, value) in values.chunks_exact(*width).enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    if *width == 1 {
                        let _ = write!(out, "{}", value[0]);
                    } else {
                        tuple(out, value);
                    }
                }
                out.push_str("] (interpolation = \"faceVarying\")\n");
            }
        }
        Geometry::Points { .. } => {}
        Geometry::Curves { counts, cyclic, .. } => {
            attr_array(out, "int[] curveVertexCounts", counts);
            let wrap = if *cyclic { "periodic" } else { "nonperiodic" };
            let _ = writeln!(
                out,
                "uniform token type = \"linear\"\nuniform token wrap = \"{wrap}\""
            );
        }
    }
    if let Geometry::Points { widths } | Geometry::Curves { widths, .. } = kind
        && !widths.is_empty()
    {
        out.push_str("float[] widths = ");
        list(out, widths);
        out.push_str(" (interpolation = \"vertex\")\n");
    }
    let bind_base = !polygon
        || (0..mesh.face_count()).all(|i| {
            mesh.slots
                .get(mesh.slot_of(i) as usize)
                .is_some_and(Option::is_some)
        });
    if bind_base
        && let Some(material) = mesh
            .slots
            .first()
            .and_then(|&slot| slot)
            .and_then(|i| material_paths.get(i))
    {
        let _ = writeln!(out, "rel material:binding = <{material}>");
    }
    if polygon && mesh.slots.len() > 1 {
        let mut faces = vec![Vec::new(); mesh.slots.len()];
        for i in 0..mesh.face_count() {
            if let Some(slot) = faces.get_mut(mesh.slot_of(i) as usize) {
                slot.push(i);
            }
        }
        out.push_str("uniform token subsetFamily:materialBind:familyType = \"nonOverlapping\"\n");
        // Blender uses the subset slots for all faces when subsets are present.
        for (i, (slot, faces)) in mesh.slots.iter().zip(faces).enumerate() {
            if faces.is_empty() {
                continue;
            }
            let Some(material) = slot.and_then(|i| material_paths.get(i)) else {
                continue;
            };
            let _ = writeln!(
                out,
                "def GeomSubset \"Material_{i}\" (prepend apiSchemas = [\"MaterialBindingAPI\"])\n{{\nuniform token elementType = \"face\"\nuniform token familyName = \"materialBind\"\nrel material:binding = <{material}>"
            );
            attr_array(out, "int[] indices", faces);
            out.push_str("}\n");
        }
    }
}

fn material_body(out: &mut String, material: &Material, name: &str, path: &str, images: &[String]) {
    let channel = |slot| material.image_channels.get(slot).copied().unwrap_or("r");
    let mut textures = [
        (
            "diffuseColor",
            "color3f",
            "base_color",
            material.texture,
            "rgb",
            "sRGB",
        ),
        (
            "emissiveColor",
            "color3f",
            "emissive",
            material.emissive_texture,
            "rgb",
            "sRGB",
        ),
        (
            "normal",
            "normal3f",
            "normal",
            material.normal_texture,
            "rgb",
            "raw",
        ),
        (
            "occlusion",
            "float",
            "occlusion",
            material.occlusion_texture,
            channel("occlusion"),
            "raw",
        ),
        (
            "roughness",
            "float",
            "roughness",
            material.roughness_texture,
            channel("roughness"),
            "raw",
        ),
        (
            "metallic",
            "float",
            "metallic",
            material.metallic_texture,
            channel("metallic"),
            "raw",
        ),
        (
            "opacity",
            "float",
            "alpha",
            material.alpha_map_texture,
            channel("alpha"),
            "raw",
        ),
    ];
    if material.metallic_roughness_texture.is_some() {
        textures[4] = (
            "roughness",
            "float",
            "metallic_roughness",
            material.metallic_roughness_texture,
            "g",
            "raw",
        );
        textures[5] = (
            "metallic",
            "float",
            "metallic_roughness",
            material.metallic_roughness_texture,
            "b",
            "raw",
        );
    }
    if material.alpha_texture && material.texture.is_some() {
        textures[6] = (
            "opacity",
            "float",
            "base_color",
            material.texture,
            "a",
            "sRGB",
        );
    }
    let _ = writeln!(
        out,
        "def Material \"{name}\"\n{{\ntoken outputs:surface.connect = <{path}/Preview.outputs:surface>\ndef Shader \"Preview\"\n{{\nuniform token info:id = \"UsdPreviewSurface\""
    );
    let [r, g, b, a] = material.base_color;
    let [er, eg, eb] = material.emissive;
    let _ = writeln!(
        out,
        "color3f inputs:diffuseColor = ({r}, {g}, {b})\ncolor3f inputs:emissiveColor = ({er}, {eg}, {eb})\nfloat inputs:metallic = {}\nfloat inputs:roughness = {}\nfloat inputs:opacity = {a}",
        material.metallic, material.roughness
    );
    if material.alpha_mode == "MASK" {
        let _ = writeln!(
            out,
            "float inputs:opacityThreshold = {}",
            material.alpha_cutoff
        );
    }
    for (input, value) in [
        ("ior", material.ior),
        ("clearcoat", material.clearcoat_factor),
        ("clearcoatRoughness", material.clearcoat_roughness),
    ] {
        if let Some(value) = value {
            let _ = writeln!(out, "float inputs:{input} = {value}");
        }
    }
    for (input, ty, _, texture, output, _) in &textures {
        if texture.is_some_and(|i| i < images.len()) {
            let _ = writeln!(
                out,
                "{ty} inputs:{input}.connect = <{path}/Tex_{input}.outputs:{output}>"
            );
        }
    }
    out.push_str("token outputs:surface\n}\n");
    for (input, _, slot, texture, output, color_space) in textures {
        let Some(image) = texture.and_then(|i| images.get(i)) else {
            continue;
        };
        let uv = material
            .uv_names
            .get(slot)
            .map(String::as_str)
            .map(|s| if s == "UVMap" { "st" } else { s });
        let uv = uv.map(ident).unwrap_or_else(|| {
            match material.tex_coords.get(slot).copied().unwrap_or(0) {
                0 => "st".into(),
                n => format!("UVMap_{n:03}"),
            }
        });
        let transform = material.uv_transforms.get(slot);
        let st = if transform.is_some() { "Map" } else { "UV" };
        let _ = writeln!(
            out,
            "def Shader \"Tex_{input}\"\n{{\nuniform token info:id = \"UsdUVTexture\"\nasset inputs:file = @./{image}@\ntoken inputs:sourceColorSpace = \"{color_space}\"\nfloat2 inputs:st.connect = <{path}/{st}_{input}.outputs:result>"
        );
        if let Some(wrap) = material.uv_wrap.get(slot).map(String::as_str) {
            let wrap = match wrap {
                "MIRROR" => "mirror",
                "EXTEND" => "clamp",
                "CLIP" => "black",
                _ => "repeat",
            };
            let _ = writeln!(
                out,
                "token inputs:wrapS = \"{wrap}\"\ntoken inputs:wrapT = \"{wrap}\""
            );
        }
        if input == "normal" {
            let _ = writeln!(
                out,
                "float4 inputs:scale = (2, 2, 2, 1)\nfloat4 inputs:bias = (-1, -1, -1, 0)"
            );
        }
        let ty = if output == "rgb" { "float3" } else { "float" };
        let _ = writeln!(
            out,
            "{ty} outputs:{output}\n}}\ndef Shader \"UV_{input}\"\n{{\nuniform token info:id = \"UsdPrimvarReader_float2\"\nstring inputs:varname = \"{uv}\"\nfloat2 outputs:result\n}}"
        );
        if let Some(transform) = transform {
            let [sx, sy] = transform.scale;
            let [x, y] = transform.offset;
            let angle = transform.rotation.to_degrees();
            let _ = writeln!(
                out,
                "def Shader \"Map_{input}\"\n{{\nuniform token info:id = \"UsdTransform2d\"\nfloat2 inputs:in.connect = <{path}/UV_{input}.outputs:result>\nfloat2 inputs:scale = ({sx}, {sy})\nfloat2 inputs:translation = ({x}, {y})\nfloat inputs:rotation = {angle}\nfloat2 outputs:result\n}}"
            );
        }
    }
    out.push_str("}\n");
}

fn camera_body(out: &mut String, model: &Model, index: usize) {
    let camera = &model.cameras[index];
    let optics = model.usd.cameras.get(index);
    let (kind, horizontal, vertical) = match camera.projection {
        Projection::Perspective { .. } => (
            "perspective",
            optics.map_or(0.36, |o| o.sensor[0] / 100.),
            optics.map_or(0.24, |o| o.sensor[1] / 100.),
        ),
        Projection::Orthographic { xmag, ymag } => ("orthographic", xmag * 20., ymag * 20.),
    };
    let focal = optics.map_or_else(
        || match camera.projection {
            Projection::Perspective { yfov } => vertical / (2. * (yfov * 0.5).tan()),
            Projection::Orthographic { .. } => 0.5,
        },
        |o| o.focal / 100.,
    );
    let _ = writeln!(
        out,
        "token projection = \"{kind}\"\nfloat horizontalAperture = {horizontal}\nfloat verticalAperture = {vertical}\nfloat focalLength = {focal}\nfloat2 clippingRange = ({}, {})",
        camera.near,
        camera.far.unwrap_or(1000.)
    );
    if let Some(o) = optics {
        let ap = horizontal.max(vertical);
        let _ = writeln!(
            out,
            "float horizontalApertureOffset = {}\nfloat verticalApertureOffset = {}\nfloat focusDistance = {}\nfloat fStop = {}",
            o.shift[0] * ap,
            o.shift[1] * ap,
            o.focus,
            o.f_stop
        );
    }
}

fn light_body(out: &mut String, model: &Model, index: usize) {
    let light = &model.lights[index];
    let [r, g, b] = light.color;
    let data = model.usd.lights.get(index);
    let intensity = light.intensity
        * if light.kind == LightKind::Sun {
            0.25 / 683.
        } else {
            4. / 683.
        };
    let _ = writeln!(
        out,
        "color3f inputs:color = ({r}, {g}, {b})\nfloat inputs:intensity = {intensity}"
    );
    match light.kind {
        LightKind::Sun => {
            let _ = writeln!(
                out,
                "float inputs:angle = {}",
                data.map_or(0.53, |d| d.angle.to_degrees() * 0.5)
            );
        }
        LightKind::Area => {
            let size = data.map_or([1.; 2], |d| d.size);
            if data.is_some_and(|d| matches!(d.shape, "DISK" | "ELLIPSE")) {
                let _ = writeln!(out, "float inputs:radius = {}", (size[0] + size[1]) * 0.25);
            } else {
                let _ = writeln!(
                    out,
                    "float inputs:width = {}\nfloat inputs:height = {}",
                    size[0], size[1]
                );
            }
            if let Some(d) = data
                && d.spread < std::f32::consts::PI
            {
                let _ = writeln!(
                    out,
                    "float inputs:shaping:cone:angle = {}",
                    d.spread.to_degrees() * 0.5
                );
            }
        }
        LightKind::Point | LightKind::Spot { .. } => {
            let radius = data.map_or(0., |d| d.radius);
            let _ = writeln!(
                out,
                "float inputs:radius = {radius}\nbool treatAsPoint = {}",
                radius == 0.
            );
            if let LightKind::Spot { inner, outer } = light.kind {
                let _ = writeln!(
                    out,
                    "float inputs:shaping:cone:angle = {}\nfloat inputs:shaping:cone:softness = {}",
                    outer.to_degrees(),
                    1. - inner / outer
                );
            }
        }
    }
    if let Some(d) = data {
        let _ = writeln!(
            out,
            "bool inputs:normalize = {}\nfloat inputs:exposure = {}\nbool inputs:enableColorTemperature = {}\nfloat inputs:colorTemperature = {}\nfloat inputs:diffuse = {}\nfloat inputs:specular = {}",
            d.normalize, d.exposure, d.use_temperature, d.temperature, d.diffuse, d.specular
        );
    }
}

fn stage(model: &Model, images: &[String], binary: bool) -> Result<(Vec<u8>, ArrayFields), String> {
    let mut arrays = Vec::new();
    let mut out =
        String::from("#usda 1.0\n(\ndefaultPrim = \"World\"\nmetersPerUnit = 1\nupAxis = \"Z\"\n");
    if let Some(rate) = model.usd.fps {
        let _ = writeln!(out, "timeCodesPerSecond = {rate}\nframesPerSecond = {rate}");
    }
    if let Some((start, end)) = model.usd.range {
        let _ = writeln!(out, "startTimeCode = {start}\nendTimeCode = {end}");
    }
    let root_schema = if super::skel_write::used(model) {
        "SkelRoot"
    } else {
        "Xform"
    };
    let _ = write!(
        out,
        ")\ndef {root_schema} \"World\" (\ncustomData = {{ dictionary Blender = {{ bool generated = true }} }}\n)\n{{\n"
    );
    super::skel_write::skeletons(&mut out, model)?;
    let mut material_names = HashSet::new();
    let mut material_paths = Vec::with_capacity(model.materials.len());
    if !model.materials.is_empty() {
        out.push_str("def Scope \"Materials\"\n{\n");
        for mat in &model.materials {
            let name = unique(&mat.name, &mut material_names);
            let path = format!("/World/Materials/{name}");
            material_body(&mut out, mat, &name, &path, images);
            material_paths.push(path);
        }
        out.push_str("}\n");
    }
    let nodes = &model.usd.nodes;
    let mut children = vec![Vec::new(); nodes.len() + 1];
    let root = nodes.len();
    for (i, node) in nodes.iter().enumerate() {
        let parent = node.parent.unwrap_or(root);
        if parent != root && parent >= i {
            return Err("invalid USD hierarchy".into());
        }
        children[parent].push(i);
    }
    let mut stack = Vec::new();
    let mut paths = if binary { vec![String::new(); nodes.len()] } else { Vec::new() };
    let mut names = HashMap::<usize, HashSet<String>>::new();
    names.entry(root).or_default().insert("Materials".into());
    if root_schema == "SkelRoot" {
        names.entry(root).or_default().insert("Armatures".into());
    }
    for &i in children[root].iter().rev() {
        stack.push((i, false));
    }
    while let Some((i, end)) = stack.pop() {
        if end {
            out.push_str("}\n");
            continue;
        }
        let node = &nodes[i];
        let used = names.entry(node.parent.unwrap_or(root)).or_default();
        let name = unique(&node.name, used);
        let mesh_arrays = if binary {
            let parent = node.parent.map_or("/World", |parent| paths[parent].as_str());
            paths[i] = format!("{parent}/{name}");
            Some(MeshArrays { path: &paths[i], fields: &mut arrays })
        } else {
            None
        };
        prim(&mut out, model, node, &name, &material_paths, mesh_arrays)?;
        stack.push((i, true));
        for &child in children[i].iter().rev() {
            stack.push((child, false));
        }
    }
    // The exchange model is also used directly by format tests and conversions.
    if nodes.is_empty() {
        let names = names.entry(root).or_default();
        let mut one = |target, name: &str, local, geometry| -> Result<(), String> {
            let node = Node {
                name: name.into(),
                parent: None,
                target: Some(target),
                local,
                reset: false,
                samples: Vec::new(),
                purpose: "default".into(),
                geometry,
            };
            let name = unique(name, names);
            let path = binary.then(|| format!("/World/{name}"));
            let mesh_arrays = path.as_deref().map(|path| MeshArrays { path, fields: &mut arrays });
            prim(&mut out, model, &node, &name, &material_paths, mesh_arrays)?;
            out.push_str("}\n");
            Ok(())
        };
        for (i, mesh) in model.meshes.iter().enumerate() {
            let kind = if mesh.face_count() == 0 && mesh.edges.is_empty() {
                Geometry::Points { widths: Vec::new() }
            } else {
                Geometry::default()
            };
            one(Target::Mesh(i), &mesh.name, mesh.matrix(), kind)?;
        }
        for (i, camera) in model.cameras.iter().enumerate() {
            one(
                Target::Camera(i),
                &camera.name,
                matrix(&camera.transform),
                Geometry::default(),
            )?;
        }
        for (i, light) in model.lights.iter().enumerate() {
            one(
                Target::Light(i),
                &light.name,
                matrix(&light.transform),
                Geometry::default(),
            )?;
        }
    }
    out.push_str("}\n");
    Ok((out.into_bytes(), arrays))
}

fn prim(
    out: &mut String,
    model: &Model,
    node: &Node,
    name: &str,
    material_paths: &[String],
    arrays: Option<MeshArrays<'_>>,
) -> Result<(), String> {
    let (schema, api) = match node.target {
        None => ("Xform", None),
        Some(Target::Mesh(i)) => {
            let schema = match node.geometry {
                Geometry::Polygon { .. } => "Mesh",
                Geometry::Points { .. } => "Points",
                Geometry::Curves { .. } => "BasisCurves",
            };
            (
                schema,
                (!model.meshes[i].slots.is_empty()).then_some("MaterialBindingAPI"),
            )
        }
        Some(Target::Camera(_)) => ("Camera", None),
        Some(Target::Light(i)) => {
            let data = model.usd.lights.get(i);
            match model.lights[i].kind {
                LightKind::Sun => ("DistantLight", None),
                LightKind::Area => (
                    if data.is_some_and(|d| matches!(d.shape, "DISK" | "ELLIPSE")) {
                        "DiskLight"
                    } else {
                        "RectLight"
                    },
                    data.filter(|d| d.spread < std::f32::consts::PI)
                        .map(|_| "ShapingAPI"),
                ),
                LightKind::Spot { .. } => ("SphereLight", Some("ShapingAPI")),
                LightKind::Point => ("SphereLight", None),
            }
        }
    };
    let _ = write!(out, "def {schema} \"{name}\"");
    let skeletal = matches!(node.target, Some(Target::Mesh(i)) if model.meshes[i].rig.is_some() || !model.meshes[i].morphs.is_empty());
    match (api, skeletal) {
        (Some(api), true) => {
            let _ = write!(
                out,
                " (prepend apiSchemas = [\"{api}\", \"SkelBindingAPI\"])"
            );
        }
        (Some(api), false) => {
            let _ = write!(out, " (prepend apiSchemas = [\"{api}\"])");
        }
        (None, true) => out.push_str(" (prepend apiSchemas = [\"SkelBindingAPI\"])"),
        (None, false) => {}
    }
    out.push_str("\n{\n");
    if !node.local.is_finite()
        || node
            .samples
            .iter()
            .any(|(frame, m)| !frame.is_finite() || !m.is_finite())
    {
        return Err(format!("'{name}': USD cannot write a non-finite transform"));
    }
    out.push_str("matrix4d xformOp:transform = ");
    transform(out, node.local);
    out.push('\n');
    if !node.samples.is_empty() {
        out.push_str("matrix4d xformOp:transform.timeSamples = {\n");
        for (frame, value) in &node.samples {
            let _ = write!(out, "{frame}: ");
            transform(out, *value);
            out.push_str(",\n");
        }
        out.push_str("}\n");
    }
    let reset = if node.reset {
        "\"!resetXformStack!\", "
    } else {
        ""
    };
    let _ = writeln!(
        out,
        "uniform token[] xformOpOrder = [{reset}\"xformOp:transform\"]"
    );
    if matches!(node.purpose.as_str(), "render" | "proxy" | "guide") {
        let _ = writeln!(out, "uniform token purpose = \"{}\"", node.purpose);
    }
    match node.target {
        Some(Target::Mesh(i)) => {
            mesh_body(
                out,
                &model.meshes[i],
                &node.geometry,
                model,
                material_paths,
                i,
                arrays,
            );
            if skeletal {
                super::skel_write::mesh(out, model, i)?;
            }
        }
        Some(Target::Camera(i)) => camera_body(out, model, i),
        Some(Target::Light(i)) => light_body(out, model, i),
        None => {}
    }
    Ok(())
}

#[test]
fn typed_mesh_fields_write_the_same_binary_as_usda_fields() {
    let mut mesh = Mesh::named("Triangle");
    mesh.positions = vec![[0., -0., f32::from_bits(1)], [2., 0., 0.], [0., 2.3, 0.]];
    mesh.face_offsets = vec![0, 3];
    mesh.corners = vec![0, 1, 2];
    mesh.normals = vec![[0., 0., 1.]; 3];
    mesh.uvs = vec![[0., 0.], [1., 0.], [0., 1.]];
    mesh.extra_uvs = vec![("UV 2".into(), mesh.uvs.clone())];
    let model = Model { meshes: vec![mesh], ..Default::default() };

    let (text, _) = stage(&model, &[], false).unwrap();
    let baseline = sdf::Layer::from_bytes("baku.usda", text).unwrap();
    let mut expected = Cursor::new(Vec::new());
    usdc::CrateWriter::write(baseline.data(), &mut expected).unwrap();
    let mut actual = Cursor::new(Vec::new());
    write(&model, "usdc", "triangle", &mut actual).unwrap();
    assert!(actual.into_inner() == expected.into_inner());
}

pub(in super::super) fn write(
    model: &Model,
    extension: &str,
    stem: &str,
    out: &mut (impl io::Write + Seek),
) -> io::Result<Textures> {
    let name = ident(stem);
    let image_names: Vec<_> = model
        .textures
        .iter()
        .enumerate()
        .map(|(i, image)| {
            let ext = if image.bytes.starts_with(&[0xff, 0xd8, 0xff]) {
                "jpg"
            } else if image.bytes.get(8..12) == Some(b"WEBP") {
                "webp"
            } else if image.bytes.starts_with(b"\x76\x2f\x31\x01") {
                "exr"
            } else {
                "png"
            };
            format!("{name}_texture_{i}.{ext}")
        })
        .collect();
    let (text, arrays) = stage(model, &image_names, extension != "usda").map_err(io::Error::other)?;
    if extension == "usda" {
        out.write_all(&text)?;
    } else {
        let text = std::str::from_utf8(&text).expect("USDA was generated as UTF-8");
        let mut data = usda::parse(text).map_err(|e| io::Error::other(e.to_string()))?;
        for (path, value) in arrays {
            let path = path.parse::<sdf::Path>().map_err(io::Error::other)?;
            data.set_field(&path, "default", value);
        }
        if extension == "usdz" {
            // The archive API needs the individual crate member as bytes,
            // but its output can go directly to the staging file.
            let mut binary = Cursor::new(Vec::new());
            usdc::CrateWriter::write(&data, &mut binary).map_err(|e| io::Error::other(e.to_string()))?;
            let mut archive = usdz::ArchiveWriter::new(out);
            archive.add_layer(&format!("{name}.usdc"), binary.get_ref()).map_err(|e| io::Error::other(e.to_string()))?;
            for (name, texture) in image_names.iter().zip(&model.textures) {
                archive.add_layer(name, &texture.bytes).map_err(|e| io::Error::other(e.to_string()))?;
            }
            archive.finish().map_err(|e| io::Error::other(e.to_string()))?;
            return Ok(Vec::new());
        }
        usdc::CrateWriter::write(&data, out).map_err(|e| io::Error::other(e.to_string()))?;
    }
    Ok(image_names.into_iter().zip(&model.textures)
        .map(|(name, texture)| (name, texture.bytes.clone())).collect())
}

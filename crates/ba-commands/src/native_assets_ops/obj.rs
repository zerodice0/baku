//! Wavefront OBJ and MTL. Polygons, corner normals, corner UVs and `usemtl`
//! groups are kept as written; the file is Y up with -Z forward, as Blender's
//! own OBJ operators read and write it by default.
use super::model::{Mesh, Model, Mtl, MtlMap, ObjCurve, Texture, y_up_to_z_up};
use std::{collections::HashMap, fmt::Write as _};

/// `wm.obj_import` options that change which objects and groups are read.
#[derive(Clone, Copy)]
pub struct ReadOptions {
    pub split_objects: bool,
    pub split_groups: bool,
    pub vertex_groups: bool,
    pub close_spline_loops: bool,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self { split_objects: true, split_groups: false, vertex_groups: false, close_spline_loops: true }
    }
}

/// A name on one OBJ line: a line break would start another statement, '#' a
/// comment and a trailing backslash a continuation.
pub(super) fn line_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '#' | '\\') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "unnamed".into()
    } else {
        cleaned.into()
    }
}

/// Whether a name can stand on an OBJ line as it is.
pub fn representable(name: &str) -> bool {
    line_name(name) == name
}

/// Object and material names in the file; Blender writes spaces as underscores.
pub(super) fn element_name(name: &str) -> String {
    line_name(name).replace(' ', "_")
}

/// A material's name in the file. "None" and "(null)" mean no material there.
pub(super) fn material_name(name: &str) -> String {
    let name = element_name(name);
    if matches!(name.as_str(), "None" | "(null)") {
        format!("{name}_")
    } else {
        name
    }
}

pub struct Written {
    pub obj: Vec<u8>,
    pub mtl: Vec<u8>,
    pub textures: Vec<(String, Vec<u8>)>,
}

/// A reader's model as an OBJ file, its material library and the images the
/// library names.
pub fn write(model: &Model, mtl_name: &str) -> Written {
    let mut obj = Vec::from(*b"# Baku OBJ\n");
    if !mtl_name.is_empty() {
        obj.extend_from_slice(format!("mtllib {}\n", line_name(mtl_name)).as_bytes());
    }
    super::mesh_export::model_obj(model, &mut obj).expect("writing to memory");
    let mut textures: Vec<(String, Vec<u8>)> = Vec::new();
    let mut tex_names: HashMap<usize, String> = HashMap::new();
    let mut register_tex = |idx: usize| -> Option<String> {
        if let Some(existing) = tex_names.get(&idx) {
            return Some(existing.clone());
        }
        let tex = model.textures.get(idx)?;
        let ext = match image::guess_format(&tex.bytes) {
            Ok(image::ImageFormat::Jpeg) => "jpg",
            Ok(image::ImageFormat::WebP) => "webp",
            _ => "png",
        };
        let clean = line_name(&tex.name).replace(['/', '\\', ' '], "_");
        let fname = if clean.to_ascii_lowercase().ends_with(&format!(".{ext}")) {
            clean
        } else {
            format!("{clean}.{ext}")
        };
        let unique = if textures.iter().any(|(n, _)| n == &fname) {
            format!("{idx}_{fname}")
        } else {
            fname
        };
        textures.push((unique.clone(), tex.bytes.clone()));
        tex_names.insert(idx, unique.clone());
        Some(unique)
    };
    let mtl = {
        let mut text = String::from("# Baku MTL\n");
        for material in &model.materials {
            let [r, g, b, a] = material.base_color;
            let [er, eg, eb] = material.emissive;
            let _ = write!(
                text,
                "newmtl {}\nKd {r} {g} {b}\nd {a}\nPr {}\nPm {}\nKe {er} {eg} {eb}\nillum 2\n",
                material_name(&material.name),
                material.roughness,
                material.metallic
            );
            if let Some(idx) = material.texture
                && let Some(file) = register_tex(idx)
            {
                let _ = writeln!(text, "map_Kd {file}");
                if material.alpha_texture {
                    let _ = writeln!(text, "map_d {file}");
                }
            }
            if let Some(idx) = material.normal_texture
                && let Some(file) = register_tex(idx)
            {
                let _ = writeln!(text, "map_Bump -bm {} {file}", material.normal_scale);
            } else if let Some(idx) = material.bump_texture
                && let Some(file) = register_tex(idx)
            {
                let _ = writeln!(text, "map_Bump {file}");
            }
            if let Some(idx) = material.emissive_texture
                && let Some(file) = register_tex(idx)
            {
                let _ = writeln!(text, "map_Ke {file}");
            }
            if let Some(idx) = material.roughness_texture
                && let Some(file) = register_tex(idx)
            {
                let _ = writeln!(text, "map_Pr {file}");
            }
            if let Some(idx) = material.metallic_texture
                && let Some(file) = register_tex(idx)
            {
                let _ = writeln!(text, "map_Pm {file}");
            }
            if let Some(idx) = material.alpha_map_texture
                && let Some(file) = register_tex(idx)
            {
                let _ = writeln!(text, "map_d {file}");
            }
        }
        text.into_bytes()
    };
    Written { obj, mtl, textures }
}

fn numbers<'a, const N: usize>(mut fields: impl Iterator<Item = &'a str>, line: usize) -> Result<[f32; N], String> {
    let mut out = [0.0; N];
    for slot in &mut out {
        let field = fields.next().ok_or_else(|| format!("OBJ line {line}: expected {N} numbers"))?;
        *slot = field.parse::<f32>().ok().filter(|v| v.is_finite())
            .ok_or_else(|| format!("OBJ line {line}: '{field}' is not a finite number"))?;
    }
    Ok(out)
}

/// A 1-based (or negative, relative) OBJ index as an offset into `len` items.
fn index(field: &str, len: usize, line: usize) -> Result<usize, String> {
    let n: i64 = field
        .parse()
        .map_err(|_| format!("OBJ line {line}: '{field}' is not an index"))?;
    let at = if n < 0 { len as i64 + n } else { n - 1 };
    usize::try_from(at)
        .ok()
        .filter(|&at| at < len)
        .ok_or_else(|| format!("OBJ line {line}: index {n} is outside 1..={len}"))
}

struct Pending {
    /// Corners and edges retain file vertex indices until this object is complete.
    mesh: Mesh,
    /// Vertex group names in first use and the group of each face.
    groups: Vec<String>,
    face_groups: Vec<Option<usize>>,
    slot_of: HashMap<usize, u32>,
    slot: u32,
}

impl Pending {
    fn new(name: &str) -> Self {
        Self {
            mesh: Mesh::named(name),
            groups: Vec::new(),
            face_groups: Vec::new(),
            slot_of: HashMap::new(),
            slot: 0,
        }
    }

    fn use_material(&mut self, material: Option<usize>) {
        let Some(material) = material else {
            // Faces without a usemtl reference slot zero, which is also where
            // Blender puts the first named material in the geometry.
            self.slot = 0;
            return;
        };
        if self.mesh.slots.get(self.slot as usize) == Some(&Some(material)) {
            return;
        }
        let next = self.mesh.slots.len() as u32;
        self.slot = *self.slot_of.entry(material).or_insert_with(|| {
            self.mesh.slots.push(Some(material));
            next
        });
    }

    fn is_empty(&self) -> bool {
        self.mesh.face_offsets.is_empty() && self.mesh.edges.is_empty()
    }

    fn finish(
        mut self, out: &mut Model, positions: &[[f32; 3]], colors: &HashMap<usize, [f32; 4]>,
        remap: &mut Vec<u32>,
    ) {
        if self.is_empty() {
            return;
        }
        let all_indices = || self.mesh.corners.iter().chain(self.mesh.edges.iter().flatten()).copied();
        let (first, last) = all_indices().fold((u32::MAX, 0), |(lo, hi), i| (lo.min(i), hi.max(i)));
        let span = last.checked_sub(first).map_or(0, |n| n as usize + 1);
        let dense = span <= self.mesh.corners.len().saturating_add(self.mesh.edges.len().saturating_mul(2));
        remap.clear();
        let count = if dense {
            remap.resize(span, u32::MAX);
            for index in all_indices() {
                remap[(index - first) as usize] = 0;
            }
            let mut count = 0usize;
            for value in remap.iter_mut().filter(|value| **value == 0) {
                *value = count as u32;
                count += 1;
            }
            count
        } else {
            remap.extend(all_indices());
            remap.sort_unstable();
            remap.dedup();
            remap.len()
        };
        let ids = self.mesh.corners.iter_mut().chain(self.mesh.edges.iter_mut().flatten());
        if !dense {
            for i in ids { *i = remap.binary_search(i).unwrap() as u32; }
        } else if first != 0 || count != span {
            for i in ids { *i = remap[(*i - first) as usize]; }
        }
        let source_vertices = || remap.iter().enumerate().filter_map(|(offset, &v)| {
            if dense { (v != u32::MAX).then(|| first as usize + offset) } else { Some(v as usize) }
        });
        self.mesh.positions = if count != 0 && count == span {
            positions[first as usize..=last as usize].to_vec()
        } else {
            let mut points = Vec::with_capacity(count);
            points.extend(source_vertices().map(|i| positions[i]));
            points
        };
        if !self.mesh.normals.is_empty() {
            self.mesh.sharp_faces = Some(self.mesh.faces().map(|face| {
                if face.len() < 3 { return true; }
                let p = |i: usize| glam::Vec3::from_array(self.mesh.positions[self.mesh.corners[i] as usize]);
                let start = p(face.start);
                (face.start + 1..face.end.saturating_sub(1)).fold(glam::Vec3::ZERO, |a, i| {
                    a + (p(i) - start).cross(p(i + 1) - start)
                }).length_squared() < 4e-24
            }).collect());
        }
        if self.mesh.slots.iter().all(Option::is_none) {
            self.mesh.slots.clear();
            self.mesh.face_slots.clear();
        }
        // Blender adds a point colour attribute only when every vertex has one.
        let point_colors: Option<Vec<[f32; 4]>> = (!colors.is_empty())
            .then(|| source_vertices().map(|i| colors.get(&i).copied()).collect())
            .flatten();
        if let Some(rows) = point_colors.as_ref().filter(|rows| !rows.is_empty()) {
            self.mesh.colors.push(("Color".into(),self.mesh.corners.iter().map(|&i|rows[i as usize]).collect()));
        }
        // The file's coordinates stay local; Blender turns the object instead.
        self.mesh.set_matrix(y_up_to_z_up());
        let mut group_vertices: Vec<_> = self.groups.into_iter().map(|name| (name, Vec::new())).collect();
        for (face, group) in self.face_groups.into_iter().enumerate() {
            if let Some(group) = group {
                let start = self.mesh.face_offsets[face] as usize;
                let end = self.mesh.face_offsets[face + 1] as usize;
                group_vertices[group].1.extend_from_slice(&self.mesh.corners[start..end]);
            }
        }
        for (_, vertices) in &mut group_vertices {
            vertices.sort_unstable();
            vertices.dedup();
        }
        out.obj.groups.push(group_vertices);
        out.obj.point_colors.push(point_colors);
        out.meshes.push(self.mesh);
    }
}

fn push_corner_column<const N: usize>(column: &mut Vec<[f32; N]>, corner: usize, value: Option<[f32; N]>) {
    if let Some(value) = value {
        if column.is_empty() {
            column.resize(corner, [0.; N]);
        }
        column.push(value);
    } else if !column.is_empty() {
        column.push([0.; N]);
    }
}

/// The text after its first word.
fn skip_word(words: &str) -> &str {
    words
        .trim_start()
        .split_once(char::is_whitespace)
        .map_or("", |(_, tail)| tail)
}

/// The socket a `map_*` statement feeds, in Blender's texture order.
fn map_socket(key: &str) -> Option<(usize, &'static str)> {
    Some(match key {
        "map_Kd" => (0, "Base Color"),
        "map_Ks" => (2, "Specular IOR Level"),
        "map_Ns" => (3, "Roughness"),
        "map_Pr" => (4, "Roughness"),
        "map_Ps" => (5, "Sheen Weight"),
        "refl" | "map_refl" => (6, "Metallic"),
        "map_Ke" => (7, "Emission Color"),
        "bump" | "map_Bump" | "map_bump" | "norm" => (8, "Normal"),
        "map_d" => (9, "Alpha"),
        "map_Pm" => (1, "Metallic"),
        _ => return None,
    })
}

/// A `map_*` statement's options and file name.
fn parse_map(rest: &str, mtl: &mut Mtl) -> (String, [f32; 3], [f32; 3], bool) {
    let (mut offset, mut scale, mut sphere) = ([0.; 3], [1.; 3], false);
    let mut words = rest;
    while let Some(option) = words.split_whitespace().next().filter(|w| w.starts_with('-')) {
        words = skip_word(words);
        let mut numbers = |count: usize, out: &mut [f32]| {
            for slot in out.iter_mut().take(count) {
                let Some(value) = words.split_whitespace().next().and_then(|w| w.parse::<f32>().ok()) else { break };
                *slot = value;
                words = skip_word(words);
            }
        };
        match option {
            "-o" => numbers(3, &mut offset),
            "-s" => numbers(3, &mut scale),
            "-t" => numbers(3, &mut [0.; 3]),
            "-mm" => numbers(2, &mut [0.; 2]),
            "-bm" => {
                let mut value = [1.];
                numbers(1, &mut value);
                mtl.bump = value[0];
            }
            "-type" => {
                sphere = true;
                words = skip_word(words);
            }
            _ => words = skip_word(words),
        }
    }
    (words.trim().replace('"', ""), offset, scale, sphere)
}

fn parse_mtl(text: &str, model: &mut Model, load: &dyn Fn(&str) -> Option<Vec<u8>>) {
    let mut current = None;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let (key, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let scalar = || fields.first().and_then(|f| f.parse::<f32>().ok());
        if key == "newmtl" {
            let index = model.material(rest);
            model.materials[index].mtl.get_or_insert_default();
            current = Some(index);
            continue;
        }
        let Some(index) = current else { continue };
        let mtl = model.materials[index].mtl.get_or_insert_default();
        // Blender reads missing numbers of a statement as its own default.
        let triple = |default: f32| {
            let mut out = [default; 3];
            for (slot, field) in out.iter_mut().zip(&fields) {
                *slot = field.parse().unwrap_or(default);
            }
            out
        };
        match key {
            "Kd" => mtl.color = triple(0.5),
            "Ka" => mtl.ambient = triple(0.),
            "Ks" => mtl.specular = triple(0.5),
            "Ke" => mtl.emission = triple(0.),
            "Tf" => mtl.transmission = triple(0.),
            "Ns" => mtl.spec_exponent = scalar().unwrap_or(324.),
            "Ni" => mtl.ior = scalar().unwrap_or(1.45),
            "d" => mtl.alpha = scalar().unwrap_or(1.),
            "illum" => mtl.illum = scalar().map_or(1, |v| v as i32),
            "Pr" => mtl.roughness = scalar().unwrap_or(0.5),
            "Pm" => mtl.metallic = scalar().unwrap_or(0.),
            "Ps" => mtl.sheen = scalar().unwrap_or(0.),
            "Pc" => mtl.coat = scalar().unwrap_or(0.),
            "Pcr" => mtl.coat_roughness = scalar().unwrap_or(0.),
            "aniso" => mtl.anisotropy = scalar().unwrap_or(0.),
            "anisor" => mtl.anisotropy_rotation = scalar().unwrap_or(0.),
            _ => {
                if let Some((order, socket)) = map_socket(key) {
                    let (path, offset, scale, sphere) = parse_map(rest, mtl);
                    let map = MtlMap { order, socket, path, offset, scale, sphere, size: [0; 2] };
                    match mtl.maps.binary_search_by_key(&order, |m| m.order) {
                        Ok(at) => mtl.maps[at] = map,
                        Err(at) => mtl.maps.insert(at, map),
                    }
                }
            }
        }
        match key {
            "Kd" => {
                if let Ok([r, g, b]) = numbers::<3>(fields.iter().copied(), 0) {
                    model.materials[index].base_color[..3].copy_from_slice(&[r, g, b]);
                }
            }
            "Ke" => {
                if let Ok(rgb) = numbers::<3>(fields.iter().copied(), 0) {
                    model.materials[index].emissive = rgb;
                }
            }
            "d" => {
                if let Some(v) = scalar() {
                    model.materials[index].base_color[3] = v;
                }
            }
            "Tr" => {
                if let Some(v) = scalar() {
                    model.materials[index].base_color[3] = 1.0 - v;
                }
            }
            "Pr" => {
                if let Some(v) = scalar() {
                    model.materials[index].roughness = v;
                }
            }
            "Pm" => {
                if let Some(v) = scalar() {
                    model.materials[index].metallic = v;
                }
            }
            "map_Kd" | "map_Bump" | "bump" | "norm" | "map_Ke" | "map_Pr" | "map_Pm" | "map_d" => {
                // Options and their arguments precede the file name, which may hold spaces.
                let mut words = rest;
                let mut bump_scale: Option<f32> = None;
                while let Some(option) = words
                    .split_whitespace()
                    .next()
                    .filter(|w| w.starts_with('-'))
                {
                    let numbers = match option {
                        "-s" | "-o" | "-t" => 3,
                        "-mm" => 2,
                        "-bm" => 1,
                        _ => 0,
                    };
                    words = skip_word(words);
                    if option == "-bm" {
                        bump_scale = words
                            .split_whitespace()
                            .next()
                            .and_then(|w| w.parse::<f32>().ok());
                    }
                    if numbers == 0 {
                        words = skip_word(words);
                    }
                    for _ in 0..numbers {
                        let numeric = words
                            .split_whitespace()
                            .next()
                            .is_some_and(|word| word.parse::<f32>().is_ok());
                        if !numeric {
                            break;
                        }
                        words = skip_word(words);
                    }
                }
                let file = words.trim().trim_matches('"');
                let known = model.textures.iter().position(|t| t.name == file);
                let texture = known.or_else(|| {
                    let bytes = load(file).filter(|bytes| {
                        matches!(
                            image::guess_format(bytes),
                            Ok(image::ImageFormat::Png
                                | image::ImageFormat::Jpeg
                                | image::ImageFormat::WebP)
                        )
                    })?;
                    model.textures.push(Texture {
                        name: file.to_owned(),
                        bytes,
                    });
                    Some(model.textures.len() - 1)
                });
                match key {
                    "map_Kd" => model.materials[index].texture = texture,
                    "norm" => {
                        model.materials[index].normal_texture = texture;
                        if let Some(bm) = bump_scale {
                            model.materials[index].normal_scale = bm;
                        }
                    }
                    "map_Bump" | "bump" => {
                        model.materials[index].normal_texture = texture;
                        if let Some(bm) = bump_scale {
                            model.materials[index].normal_scale = bm;
                        }
                    }
                    "map_Ke" => {
                        model.materials[index].emissive_texture = texture;
                        if texture.is_some() && model.materials[index].emissive == [0.0; 3] {
                            model.materials[index].emissive = [1.0; 3];
                        }
                    }
                    "map_Pr" => model.materials[index].roughness_texture = texture,
                    "map_Pm" => model.materials[index].metallic_texture = texture,
                    "map_d" => model.materials[index].alpha_map_texture = texture,
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// Read an OBJ into world-space mesh coordinates.
/// `load` returns a file named beside it (material library, texture).
pub fn read(
    bytes: &[u8],
    default_name: &str,
    load: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> Result<Model, String> {
    let mut model = read_with(bytes, default_name, load, ReadOptions::default())?;
    for mesh in &mut model.meshes {
        mesh.bake();
    }
    Ok(model)
}

/// [`read`] with the importer's object and group splitting options.
struct CurveStatement {
    name: String,
    degree: usize,
    points: Vec<usize>,
    knots: Vec<f32>,
}

impl CurveStatement {
    fn finish(self, positions: &[[f32; 3]], weights: &HashMap<usize, f32>, close: bool) -> Option<ObjCurve> {
        if self.points.is_empty() { return None; }
        let degree = self.degree.min(self.points.len() - 1).clamp(1, 126);
        let order = degree + 1;
        let mut multiplicity = Vec::<usize>::new();
        let mut last = None;
        for &k in &self.knots {
            if last == Some(k) { *multiplicity.last_mut().unwrap() += 1; }
            else { multiplicity.push(1); last = Some(k); }
        }
        let start = multiplicity.first().copied().unwrap_or(0);
        let end = multiplicity.last().copied().unwrap_or(0);
        let second = multiplicity.get(1).copied().unwrap_or(0);
        let penultimate = multiplicity.iter().rev().nth(1).copied().unwrap_or(0);
        let clamped = (start == order || start == 1 && second == degree)
            && (end == order || end == 1 && penultimate == degree);
        let bezier = degree > 1 && multiplicity.len() >= 2
            && (start >= order || start == 1 && second >= degree)
            && if multiplicity.len() == 2 { start == order } else {
                (end == order + (self.points.len() - 1) % degree || end == 1 && penultimate >= degree)
                    && multiplicity[1..multiplicity.len() - 1].iter().all(|&m| m == degree)
            };
        let clamp_offset = if clamped { 2 * degree - usize::from(start == 1) - usize::from(end == 1) } else { 0 };
        let unclamped = self.knots.get(clamp_offset..self.knots.len().saturating_sub(clamp_offset)).unwrap_or_default();
        let near = |a: f32, b: f32| (b - a).abs() < a * 1e-4;
        let uniform = self.knots.len() == multiplicity.len() + clamp_offset && match unclamped {
            [a, b, tail @ ..] if !tail.is_empty() => unclamped[1..].windows(2).all(|w| near(w[1] - w[0], b - a)),
            [_, _] => false,
            _ => true,
        };
        let repeat = self.knots.get(1..order).and_then(|k| {
            let first = *k.first()?;
            Some(order - k.iter().take_while(|&&v| v == first).count())
        }).unwrap_or(0);
        let cyclic = close && (bezier || uniform) && repeat > 0 && self.points.len() > repeat
            && self.points[..repeat] == self.points[self.points.len() - repeat..]
            && start <= order && end <= order
            && multiplicity.len() >= 2 && multiplicity[1..multiplicity.len() - 1].iter().all(|&m| m <= degree)
            && (clamped || self.knots.get(self.knots.len().saturating_sub(2 * degree + 1)..)
                .is_some_and(|tail| tail.len() == 2 * degree + 1
                    && self.knots.windows(2).zip(tail.windows(2)).all(|(a, b)| near(a[1] - a[0], b[1] - b[0]))));
        let count = self.points.len() - if cyclic { repeat } else { 0 };
        let custom = !bezier && !uniform && self.knots.len() == count + order;
        let flags = u8::from(cyclic) | (u8::from(clamped || bezier) << 1) | (u8::from(bezier) << 2)
            | (u8::from(custom) << 3);
        let points = self.points[..count].iter().map(|&i| {
            let [x, y, z] = positions[i];
            [x, y, z, weights.get(&i).copied().unwrap_or(1.0)]
        }).collect();
        Some(ObjCurve { name: self.name, points, order: order as u16, flags,
            knots: if custom { self.knots } else { Vec::new() }, transform: y_up_to_z_up() })
    }
}

pub fn read_with(
    bytes: &[u8],
    default_name: &str,
    load: &dyn Fn(&str) -> Option<Vec<u8>>,
    options: ReadOptions,
) -> Result<Model, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut model = Model::default();
    let (mut positions, mut uvs, mut normals) = (Vec::new(), Vec::new(), Vec::new());
    let mut colors=HashMap::new();
    let mut weights = HashMap::new();
    let mut remap = Vec::new();
    let mut curve: Option<CurveStatement> = None;
    let mut pending = Pending::new(default_name);
    let mut material = None;
    let mut smooth = false;
    let mut group_name = String::new();
    let mut skipped = 0usize;
    let mut joined = String::new();
    for (number, raw) in text.lines().enumerate() {
        let number = number + 1;
        let part = raw.split('#').next().unwrap_or("");
        if let Some(head) = part.trim_ascii_end().strip_suffix('\\') {
            joined.push_str(head);
            joined.push(' ');
            continue;
        }
        let line = if joined.is_empty() { part } else {
            joined.push_str(part);
            &joined
        }.trim_ascii();
        let (key, rest) = line.split_once(|c: char| c.is_ascii_whitespace()).unwrap_or((line, ""));
        let rest = rest.trim_ascii();
        let mut fields = rest.split_ascii_whitespace();
        match key {
            "v" => {
                let xyz = numbers::<3>(fields.by_ref(), number)?;
                let extra: [Option<&str>; 4] = std::array::from_fn(|_| fields.next());
                if let [Some(r), Some(g), Some(b), None] = extra {
                    let [r, g, b] = numbers::<3>([r, g, b].into_iter(), number)?.map(super::ply::srgb_to_linear);
                    colors.insert(positions.len(), [r, g, b, 1.0]);
                } else if let [Some(w), None, None, None] = extra
                    && let Ok([weight]) = numbers::<1>(std::iter::once(w), number)
                {
                    weights.insert(positions.len(), weight);
                }
                positions.push(xyz);
            }
            "vt" => uvs.push(numbers::<2>(fields, number)?),
            "vn" => {
                let v = numbers::<3>(fields, number)?;
                let squared: f32 = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
                let scale = if squared > 1e-35 { 1.0 / squared.sqrt() } else { 0.0 };
                normals.push(v.map(|x| x * scale));
            }
            "o" | "g" if key == "o" && options.split_objects || key == "g" && options.split_groups => {
                group_name = if key == "g" { rest.to_owned() } else { String::new() };
                smooth = false;
                if pending.is_empty() {
                    pending.mesh.name = line_name(rest);
                } else {
                    std::mem::replace(&mut pending, Pending::new(&line_name(rest)))
                        .finish(&mut model, &positions, &colors, &mut remap);
                }
            }
            // A group is part of its object: it names vertex groups.
            "g" => {
                if rest.contains("off") || rest.contains("null") || rest.contains("default") {
                    group_name.clear();
                } else {
                    group_name = rest.to_owned();
                }
            }
            "usemtl" => {
                material = (!matches!(rest, "" | "None" | "(null)")).then(|| model.material(rest));
                pending.use_material(material);
            }
            "s" => smooth = fields.next().and_then(|g| g.parse::<i64>().ok()).is_some_and(|g| g != 0),
            "mtllib" => match load(rest) {
                Some(data) => parse_mtl(&String::from_utf8_lossy(&data), &mut model, load),
                None => model
                    .warnings
                    .push(format!("material library '{rest}' not found")),
            },
            "f" => {
                pending.use_material(material);
                let group = (options.vertex_groups && !options.split_groups && !group_name.is_empty()).then(|| {
                    pending.groups.iter().position(|g| *g == group_name).unwrap_or_else(|| {
                        pending.groups.push(group_name.clone());
                        pending.groups.len() - 1
                    })
                });
                for field in fields {
                    let mut parts = field.split('/');
                    let v = index(parts.next().unwrap_or(""), positions.len(), number)?;
                    let v = u32::try_from(v).map_err(|_| format!("OBJ line {number}: vertex index out of range"))?;
                    let corner = pending.mesh.corners.len();
                    pending.mesh.corners.push(v);
                    let uv = parts.next().filter(|p| !p.is_empty())
                        .map(|p| index(p, uvs.len(), number).map(|i| uvs[i])).transpose()?;
                    push_corner_column(&mut pending.mesh.uvs, corner, uv);
                    let normal = parts.next().filter(|p| !p.is_empty())
                        .map(|p| index(p, normals.len(), number).map(|i| normals[i])).transpose()?;
                    push_corner_column(&mut pending.mesh.normals, corner, normal);
                }
                let face = pending.mesh.face_count();
                if pending.mesh.face_offsets.is_empty() {
                    pending.mesh.face_offsets.push(0);
                }
                pending.mesh.face_offsets.push(pending.mesh.corners.len() as u32);
                pending.mesh.sharp_faces.get_or_insert_with(Vec::new).push(!smooth);
                if group.is_some() || !pending.face_groups.is_empty() {
                    pending.face_groups.resize(face, None);
                    pending.face_groups.push(group);
                }
                if material.is_some() || !pending.mesh.face_slots.is_empty() {
                    pending.mesh.face_slots.resize(face, 0);
                    pending.mesh.face_slots.push(pending.slot);
                }
            }
            "l" => {
                let mut previous = None;
                for field in fields {
                    let v = index(field.split('/').next().unwrap_or(""), positions.len(), number)?;
                    let v = u32::try_from(v).map_err(|_| format!("OBJ line {number}: vertex index out of range"))?;
                    if let Some(a) = previous.replace(v) && a != v {
                        pending.mesh.edges.push([a, v]);
                    }
                }
            }
            "cstype" if matches!(rest, "bspline" | "rat bspline") => {
                if let Some(done) = curve.take().and_then(|c| c.finish(&positions, &weights, options.close_spline_loops)) {
                    model.obj.curves.push(done);
                }
                let name = if group_name.is_empty() { "Untitled".into() } else { line_name(&group_name) };
                curve = Some(CurveStatement { name, degree: 3, points: Vec::new(), knots: Vec::new() });
            }
            "deg" if curve.is_some() => {
                if let Some(d) = fields.next().and_then(|d| d.parse().ok()) { curve.as_mut().unwrap().degree = d; }
            }
            "curv" if curve.is_some() => {
                let _ = numbers::<2>(fields.by_ref(), number)?;
                for field in fields {
                    curve.as_mut().unwrap().points.push(index(field, positions.len(), number)?);
                }
            }
            "parm" if curve.is_some() => {
                if fields.next() == Some("u") {
                    for k in fields {
                        curve.as_mut().unwrap().knots.push(numbers::<1>(std::iter::once(k), number)?[0]);
                    }
                }
            }
            "end" => {
                if let Some(done) = curve.take().and_then(|c| c.finish(&positions, &weights, options.close_spline_loops)) {
                    model.obj.curves.push(done);
                }
            }
            "p" => skipped += 1,
            _ => {}
        }
        joined.clear();
    }
    pending.finish(&mut model, &positions, &colors, &mut remap);
    if let Some(done) = curve.and_then(|c| c.finish(&positions, &weights, options.close_spline_loops)) {
        model.obj.curves.push(done);
    }
    drop((positions, uvs, normals, colors, weights, remap));
    if skipped > 0 {
        model.warnings.push(format!("{skipped} point element(s) were not imported"));
    }
    model.sanitize()?;
    if model.obj.curves.is_empty() && model.meshes.iter().all(|mesh| mesh.face_count() == 0 && mesh.edges.is_empty()) {
        return Err("the OBJ file has no faces".into());
    }
    Ok(model)
}

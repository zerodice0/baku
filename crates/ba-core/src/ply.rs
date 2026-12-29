//! Stanford PLY geometry shared by file import and the Import PLY node.

use crate::dom::{Handle, Kind, NativeEngine, Result as DomResult};
use ba_blend::Endian;
use glam::Vec4;
use rayon::prelude::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Ascii,
    BinaryLe,
    BinaryBe,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScalarType {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl ScalarType {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "char" | "int8" => Ok(Self::I8),
            "uchar" | "uint8" => Ok(Self::U8),
            "short" | "int16" => Ok(Self::I16),
            "ushort" | "uint16" => Ok(Self::U16),
            "int" | "int32" => Ok(Self::I32),
            "uint" | "uint32" => Ok(Self::U32),
            "float" | "float32" => Ok(Self::F32),
            "double" | "float64" => Ok(Self::F64),
            other => Err(format!("PLY: unknown scalar type '{other}'")),
        }
    }

    fn size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    fn color_scale(self) -> f64 {
        match self {
            Self::I8 => 1.0 / 127.0,
            Self::U8 => 1.0 / 255.0,
            Self::I16 => 1.0 / 32767.0,
            Self::U16 => 1.0 / 65535.0,
            Self::I32 => 1.0 / 2_147_483_647.0,
            Self::U32 => 1.0 / 4_294_967_295.0,
            Self::F32 | Self::F64 => 1.0,
        }
    }

    fn read_bin(self, bytes: &[u8], pos: &mut usize, le: bool) -> Result<f64, String> {
        let sz = self.size();
        let slice = bytes
            .get(*pos..*pos + sz)
            .ok_or("PLY: unexpected end of binary data")?;
        *pos += sz;
        Ok(match (self, le) {
            (Self::I8, _) => f64::from(slice[0] as i8),
            (Self::U8, _) => f64::from(slice[0]),
            (Self::I16, true) => f64::from(i16::from_le_bytes([slice[0], slice[1]])),
            (Self::I16, false) => f64::from(i16::from_be_bytes([slice[0], slice[1]])),
            (Self::U16, true) => f64::from(u16::from_le_bytes([slice[0], slice[1]])),
            (Self::U16, false) => f64::from(u16::from_be_bytes([slice[0], slice[1]])),
            (Self::I32, true) => f64::from(i32::from_le_bytes(slice.try_into().unwrap())),
            (Self::I32, false) => f64::from(i32::from_be_bytes(slice.try_into().unwrap())),
            (Self::U32, true) => f64::from(u32::from_le_bytes(slice.try_into().unwrap())),
            (Self::U32, false) => f64::from(u32::from_be_bytes(slice.try_into().unwrap())),
            (Self::F32, true) => f64::from(f32::from_le_bytes(slice.try_into().unwrap())),
            (Self::F32, false) => f64::from(f32::from_be_bytes(slice.try_into().unwrap())),
            (Self::F64, true) => f64::from_le_bytes(slice.try_into().unwrap()),
            (Self::F64, false) => f64::from_be_bytes(slice.try_into().unwrap()),
        })
    }
}

enum Property {
    Scalar { name: String, ty: ScalarType },
    List {
        name: String,
        count_ty: ScalarType,
        item_ty: ScalarType,
    },
}

struct Element {
    name: String,
    count: usize,
    props: Vec<Property>,
}

pub fn srgb_to_linear(c: f32) -> f32 {
    if c < 0.040_45 {
        if c < 0.0 { 0.0 } else { c * (1.0 / 12.92) }
    } else {
        ((c + 0.055) * (1.0 / 1.055)).powf(2.4)
    }
}

#[derive(Clone,Copy,PartialEq,Eq)]
pub enum ColorMode { None, Srgb, Linear }

/// What a vertex property feeds, by Blender's names.
#[derive(Clone, Copy)]
enum Role {
    Position(usize),
    Normal(usize),
    Color(usize, f64),
    Uv(usize),
    Custom(usize),
    Skip,
}

#[derive(Default)]
struct Vertices {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    colors: Vec<[f32; 4]>,
    custom: Vec<(String, Vec<f32>)>,
}

/// The values of a file body, one scalar at a time.
enum Body<'a> {
    Ascii(std::str::SplitAsciiWhitespace<'a>),
    Binary { bytes: &'a [u8], at: usize, little: bool },
}

impl Body<'_> {
    fn next(&mut self, ty: ScalarType) -> Result<f64, String> {
        match self {
            Self::Ascii(words) => {
                let word = words.next().ok_or("PLY: unexpected end of data")?;
                word.parse().map_err(|_| format!("PLY: '{word}' is not a number"))
            }
            Self::Binary { bytes, at, little } => ty.read_bin(bytes, at, *little),
        }
    }

    fn count(&mut self, ty: ScalarType) -> Result<usize, String> {
        let value = self.next(ty)?;
        if value >= 0.0 && value.fract() == 0.0 && value <= f64::from(u32::MAX) {
            Ok(value as usize)
        } else {
            Err(format!("PLY: invalid list count {value}"))
        }
    }

    /// Bytes or words left, which bounds how much a count may reserve.
    fn remaining(&self) -> usize {
        match self {
            Self::Ascii(words) => words.clone().count(),
            Self::Binary { bytes, at, .. } => bytes.len().saturating_sub(*at),
        }
    }
}

fn read_vertex_columns(
    body: &mut Body<'_>, roles: &[Role], count: usize, normals: bool, uvs: bool,
    columns: &mut Vertices,
) -> Result<(), String> {
    let Body::Binary { bytes, at, little } = body else { unreachable!() };
    let size = count.checked_mul(roles.len()).and_then(|n| n.checked_mul(4))
        .and_then(|n| at.checked_add(n)).ok_or("PLY: vertex size overflow")?;
    let rows = bytes.get(*at..size).ok_or("PLY: unexpected end of binary data")?;
    *at = size;
    let little = *little;
    let stride = roles.len() * 4;
    let mut pos = [0; 3];
    let mut normal = [0; 3];
    let mut uv = [0; 2];
    for (index, role) in roles.iter().enumerate() {
        match *role {
            Role::Position(i) => pos[i] = 4 * index,
            Role::Normal(i) => normal[i] = 4 * index,
            Role::Uv(i) => uv[i] = 4 * index,
            _ => {}
        }
    }

    fn decode<const N: usize>(rows: &[u8], stride: usize, offsets: [usize; N], little: bool) -> Vec<[f32; N]> {
        let row = |bytes: &[u8]| offsets.map(|i| {
            let word: [u8; 4] = bytes[i..i + 4].try_into().unwrap();
            if little { f32::from_le_bytes(word) } else { f32::from_be_bytes(word) }
        });
        if rows.len() >= 1 << 18 {
            rows.par_chunks_exact(stride).with_min_len(2048).map(row).collect()
        } else {
            rows.chunks_exact(stride).map(row).collect()
        }
    }

    let (positions, (normals, uvs)) = rayon::join(
        || decode(rows, stride, pos, little),
        || rayon::join(
            || if normals { decode(rows, stride, normal, little) } else { Vec::new() },
            || if uvs { decode(rows, stride, uv, little) } else { Vec::new() },
        ),
    );
    columns.positions = positions;
    columns.normals = normals;
    columns.uvs = uvs;
    Ok(())
}

/// Parsed geometry in the PLY file's coordinate system.
#[derive(Default)]
pub struct PlyData {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub colors: Vec<[f32; 4]>,
    pub custom: Vec<(String, Vec<f32>)>,
    pub corners: Vec<u32>,
    pub face_offsets: Vec<u32>,
    pub edges: Vec<[u32; 2]>,
}

pub struct Splat {
    pub positions: Vec<[f32; 3]>,
    pub base: Vec<[f32; 4]>,
    pub scales: Vec<[f32; 3]>,
    pub rotations: Vec<[f32; 4]>,
    pub harmonics: Vec<Vec<[f32; 3]>>,
    pub custom: Vec<(String, Vec<f32>)>,
}

impl PlyData {
    pub fn into_splat(self) -> Result<Splat, Self> {
        const REQUIRED: [&str; 11] = [
            "f_dc_0", "f_dc_1", "f_dc_2", "opacity", "scale_0", "scale_1", "scale_2",
            "rot_0", "rot_1", "rot_2", "rot_3",
        ];
        if !self.face_offsets.is_empty() || !self.edges.is_empty() || !self.uvs.is_empty() {
            return Err(self);
        }
        let column = |name: &str| {
            self.custom.iter().find_map(|(key, data)| (key == name).then_some(data.as_slice()))
        };
        let required = REQUIRED.map(column);
        let [Some(r), Some(g), Some(b), Some(alpha), Some(sx), Some(sy), Some(sz),
            Some(qw), Some(qx), Some(qy), Some(qz)] = required else {
            return Err(self);
        };
        let count = self.positions.len();
        if required.iter().flatten().any(|values| values.len() != count) {
            return Err(self);
        }
        let mut rest = Vec::new();
        for i in 0..=72 {
            let Some(values) = column(&format!("f_rest_{i}")) else { break };
            rest.push(values);
        }
        let per_channel = rest.len() / 3;
        let dims = if rest.len() % 3 == 0 && rest.len() <= 72
            && rest.iter().all(|col| col.len() == count)
        {
            [0, 3, 8, 15, 24].into_iter().rfind(|&n| n <= per_channel).unwrap_or(0)
        } else {
            0
        };
        let mut result = Splat {
            positions: self.positions,
            base: Vec::with_capacity(count),
            scales: Vec::with_capacity(count),
            rotations: Vec::with_capacity(count),
            harmonics: (0..dims).map(|_| Vec::with_capacity(count)).collect(),
            custom: Vec::new(),
        };
        for i in 0..count {
            result.base.push([r[i], g[i], b[i], 1.0 / (1.0 + (-alpha[i]).exp())]);
            result.scales.push([sx[i].exp(), sy[i].exp(), sz[i].exp()]);
            let q = Vec4::new(qw[i], qx[i], qy[i], qz[i]);
            result.rotations.push(q.try_normalize().unwrap_or(Vec4::X).to_array());
            for (j, values) in result.harmonics.iter_mut().enumerate() {
                values.push([rest[j][i], rest[j + per_channel][i], rest[j + 2 * per_channel][i]]);
            }
        }
        result.custom = self.custom.into_iter().filter(|(name, _)| {
            !REQUIRED.contains(&name.as_str())
                && !matches!(name.as_str(), "position" | "radiance:base" | "scale" | "rotation")
                && !name.starts_with("f_rest_")
                && !name.starts_with("radiance:sh_")
        }).collect();
        Ok(result)
    }
}

impl Splat {
    pub fn create(
        self, engine: &mut NativeEngine, name: &str, collection: Handle, import_attributes: bool,
    ) -> DomResult<(Handle, Handle)> {
        engine.transaction(|e| {
            let cloud = e.create(Kind::PointCloud, name)?;
            let endian = e.value(cloud)?.file().header().endian;
            let custom = if import_attributes {
                self.custom.into_iter().map(|(name, col)| {
                    let bytes = col.into_iter().flat_map(|value| match endian {
                        Endian::Little => value.to_le_bytes(),
                        Endian::Big => value.to_be_bytes(),
                    }).collect();
                    (name, 5, bytes)
                }).collect()
            } else {
                Vec::new()
            };
            e.pointcloud_upload_gaussians(
                cloud, self.positions, self.base, self.scales, self.rotations, self.harmonics, custom,
            )?;
            let object = e.create_unlinked_object(name, Some(cloud))?;
            e.link_object(collection, object)?;
            e.select(&[object], Some(object))?;
            Ok((object, cloud))
        })
    }
}

pub fn read(bytes: &[u8], color_mode: ColorMode) -> Result<PlyData, String> {
    let marker = b"end_header";
    let header_pos = bytes
        .windows(marker.len())
        .position(|w| w == marker)
        .ok_or("PLY: missing 'end_header'")?;
    let mut body_start = header_pos + marker.len();
    if bytes.get(body_start) == Some(&b'\r') {
        body_start += 1;
    }
    if bytes.get(body_start) == Some(&b'\n') {
        body_start += 1;
    }
    let header_str = std::str::from_utf8(&bytes[..header_pos])
        .map_err(|_| "PLY: header is not valid UTF-8")?;
    let mut lines = header_str.lines();
    let first = lines.next().unwrap_or("").trim();
    if first != "ply" {
        return Err("not a PLY file (missing 'ply' magic)".into());
    }
    let mut format = None;
    let mut elements: Vec<Element> = Vec::new();
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("comment") || line.starts_with("obj_info") {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts.as_slice() {
            ["format", kind, ..] => {
                format = Some(match *kind {
                    "ascii" => Format::Ascii,
                    "binary_little_endian" => Format::BinaryLe,
                    "binary_big_endian" => Format::BinaryBe,
                    other => return Err(format!("PLY: unsupported format '{other}'")),
                });
            }
            ["element", name, count] => {
                let count: usize = count
                    .parse()
                    .map_err(|_| format!("PLY: invalid count '{count}'"))?;
                elements.push(Element {
                    name: (*name).to_owned(),
                    count,
                    props: Vec::new(),
                });
            }
            ["property", "list", count_ty, item_ty, name, ..] => {
                let el = elements
                    .last_mut()
                    .ok_or("PLY: property before element")?;
                el.props.push(Property::List {
                    name: (*name).to_owned(),
                    count_ty: ScalarType::parse(count_ty)?,
                    item_ty: ScalarType::parse(item_ty)?,
                });
            }
            ["property", ty, name, ..] => {
                let el = elements
                    .last_mut()
                    .ok_or("PLY: property before element")?;
                el.props.push(Property::Scalar {
                    name: (*name).to_owned(),
                    ty: ScalarType::parse(ty)?,
                });
            }
            _ => {}
        }
    }
    let format = format.ok_or("PLY: missing format declaration")?;
    let body = &bytes[body_start..];
    let mut body = match format {
        Format::Ascii => Body::Ascii(
            std::str::from_utf8(body).map_err(|_| "PLY: the ASCII body is not text")?.split_ascii_whitespace(),
        ),
        other => Body::Binary { bytes: body, at: 0, little: other == Format::BinaryLe },
    };

    let mut mesh = PlyData::default();
    let mut vertices = Vertices::default();
    let mut ring = Vec::new();
    for element in &elements {
        // Every row holds at least one byte or word, so a larger count is corrupt.
        if element.count > 0 && !element.props.is_empty() && element.count > body.remaining() {
            return Err(format!("PLY: element '{}' is longer than the file", element.name));
        }
        match element.name.as_str() {
            "vertex" => {
                let present = |wanted: &str| {
                    element.props.iter().any(|p| matches!(p, Property::Scalar { name, .. } if name == wanted))
                };
                let has_normals = present("nx") && present("ny") && present("nz");
                let has_uvs = present("s") && present("t");
                let has_colors = present("red") && present("green") && present("blue");
                let roles: Vec<Role> = element
                    .props
                    .iter()
                    .map(|property| {
                        let Property::Scalar { name, ty } = property else { return Role::Skip };
                        match name.as_str() {
                            "x" => Role::Position(0),
                            "y" => Role::Position(1),
                            "z" => Role::Position(2),
                            "nx" => Role::Normal(0),
                            "ny" => Role::Normal(1),
                            "nz" => Role::Normal(2),
                            "s" => Role::Uv(0),
                            "t" => Role::Uv(1),
                            "red" => Role::Color(0, ty.color_scale()),
                            "green" => Role::Color(1, ty.color_scale()),
                            "blue" => Role::Color(2, ty.color_scale()),
                            "alpha" => Role::Color(3, ty.color_scale()),
                            // Names Blender reserves for its own attributes.
                            name if name.is_empty() || name.starts_with('.') => Role::Skip,
                            name => {
                                vertices.custom.push((name.to_owned(), Vec::with_capacity(element.count)));
                                Role::Custom(vertices.custom.len() - 1)
                            }
                        }
                    })
                    .collect();
                if !(present("x") && present("y") && present("z")) {
                    return Err("PLY: vertex positions are not present in the file".into());
                }
                if vertices.positions.is_empty() && element.count >= 4096 && matches!(body, Body::Binary { .. })
                    && element.props.iter().zip(&roles).all(|(prop, role)| {
                        matches!(prop, Property::Scalar { ty: ScalarType::F32, .. })
                            && matches!(role, Role::Position(_) | Role::Normal(_) | Role::Uv(_) | Role::Skip)
                    })
                {
                    read_vertex_columns(&mut body, &roles, element.count, has_normals, has_uvs, &mut vertices)?;
                    continue;
                }
                vertices.positions.reserve(element.count);
                let read_colors = has_colors && color_mode != ColorMode::None;
                if has_normals { vertices.normals.reserve(element.count); }
                if has_uvs { vertices.uvs.reserve(element.count); }
                if read_colors { vertices.colors.reserve(element.count); }
                for _ in 0..element.count {
                    let (mut position, mut normal, mut uv, mut color) = ([0.0; 3], [0.0; 3], [0.0; 2], [1.0; 4]);
                    for (property, role) in element.props.iter().zip(&roles) {
                        match property {
                            Property::Scalar { ty, .. } => {
                                let value = body.next(*ty)?;
                                match *role {
                                    Role::Position(i) => position[i] = value as f32,
                                    Role::Normal(i) => normal[i] = value as f32,
                                    Role::Uv(i) => uv[i] = value as f32,
                                    Role::Color(i, scale) => color[i] = (value * scale) as f32,
                                    Role::Custom(i) => vertices.custom[i].1.push(value as f32),
                                    Role::Skip => {}
                                }
                            }
                            Property::List { count_ty, item_ty, .. } => {
                                for _ in 0..body.count(*count_ty)? {
                                    body.next(*item_ty)?;
                                }
                            }
                        }
                    }
                    vertices.positions.push(position);
                    if has_normals { vertices.normals.push(normal); }
                    if has_uvs { vertices.uvs.push(uv); }
                    if read_colors {
                        if color_mode == ColorMode::Srgb {
                            for channel in &mut color[..3] {
                                *channel = srgb_to_linear(*channel);
                            }
                        }
                        vertices.colors.push(color);
                    }
                }
            }
            name => {
                for _ in 0..element.count {
                    let mut edge = [0u32; 2];
                    for property in &element.props {
                        match property {
                            Property::Scalar { name: field, ty } => {
                                let value = body.next(*ty)?;
                                match field.as_str() {
                                    "vertex1" => edge[0] = value as u32,
                                    "vertex2" => edge[1] = value as u32,
                                    _ => {}
                                }
                            }
                            Property::List { name: field, count_ty, item_ty } => {
                                let count = body.count(*count_ty)?;
                                if name == "face" && matches!(field.as_str(), "vertex_indices" | "vertex_index") {
                                    ring.clear();
                                    for _ in 0..count {
                                        ring.push(body.next(*item_ty)? as u32);
                                    }
                                    if ring.len() >= 3 {
                                        if mesh.face_offsets.is_empty() {
                                            mesh.face_offsets.push(0);
                                        }
                                        mesh.corners.extend_from_slice(&ring);
                                        mesh.face_offsets.push(u32::try_from(mesh.corners.len())
                                            .map_err(|_| "PLY: too many face corners")?);
                                    }
                                } else {
                                    for _ in 0..count {
                                        body.next(*item_ty)?;
                                    }
                                }
                            }
                        }
                    }
                    if name == "edge" {
                        mesh.edges.push(edge);
                    }
                }
            }
        }
    }

    if vertices.positions.is_empty() {
        return Err("the PLY file has no vertices".into());
    }
    mesh.positions = vertices.positions;
    mesh.colors = vertices.colors;
    mesh.custom = vertices.custom;
    mesh.normals = vertices.normals;
    mesh.uvs = vertices.uvs;
    // An index outside the vertices reads the first, as Blender's importer does.
    let limit = mesh.positions.len();
    for index in mesh.corners.iter_mut().chain(mesh.edges.iter_mut().flatten()) {
        if *index as usize >= limit {
            *index = 0;
        }
    }
    Ok(mesh)
}

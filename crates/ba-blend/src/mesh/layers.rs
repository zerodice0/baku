//! Generic attribute layers carried through mesh evaluation in their stored
//! element form, with Blender's per-type mixing.

use super::{Mesh, MeshDomain, read_storage_attrs};
use crate::{Blend, Error, Result};
use std::sync::Arc;

/// `bke::AttrType` codes.
pub const ATTR_BOOL: i16 = 0;
pub const ATTR_INT8: i16 = 1;
pub const ATTR_INT16_2D: i16 = 2;
pub const ATTR_INT32: i16 = 3;
pub const ATTR_INT32_2D: i16 = 4;
pub const ATTR_FLOAT: i16 = 5;
pub const ATTR_FLOAT2: i16 = 6;
pub const ATTR_FLOAT3: i16 = 7;
pub const ATTR_FLOAT4X4: i16 = 8;
pub const ATTR_BYTE_COLOR: i16 = 9;
pub const ATTR_FLOAT_COLOR: i16 = 10;
pub const ATTR_QUATERNION: i16 = 11;
pub const ATTR_STRING: i16 = 12;
pub const ATTR_FLOAT4: i16 = 13;

/// How an operation combines the source elements of one destination element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeMix {
    /// `attribute_math::mix_indices`: normalized weights, booleans OR, integers rounded.
    Indices,
    /// `attribute_math::mix2`/`mix4` with weights that sum to one.
    Corners,
    /// `CustomData_interp` of BMesh tools: types without an `interp` callback
    /// keep the first source.
    CustomData,
}

/// A generic attribute of an evaluated mesh. Positions, topology,
/// `material_index`, `sharp_face`, `sharp_edge`, unpacked custom normals and the
/// `float2` layers of points, faces and corners live in the typed fields of
/// [`Mesh`] instead.
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeLayer {
    pub name: String,
    pub domain: MeshDomain,
    pub data_type: i16,
    /// Blender stores one value for the domain, independently of the expanded bytes.
    pub single: bool,
    /// `len() * stride()` little-endian bytes, shared until a modifier
    /// rewrites this domain.
    pub data: Arc<[u8]>,
}

/// Element size of an attribute type.
#[must_use]
pub fn attribute_stride(data_type: i16) -> Option<usize> {
    Some(match data_type {
        ATTR_BOOL | ATTR_INT8 => 1,
        ATTR_INT16_2D | ATTR_INT32 | ATTR_FLOAT | ATTR_BYTE_COLOR => 4,
        ATTR_INT32_2D | ATTR_FLOAT2 => 8,
        ATTR_FLOAT3 => 12,
        ATTR_FLOAT_COLOR | ATTR_QUATERNION | ATTR_FLOAT4 => 16,
        ATTR_FLOAT4X4 => 64,
        ATTR_STRING => 256,
        _ => return None,
    })
}

fn float(bytes: &[u8], index: usize) -> f32 {
    let at = index * 4;
    f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn int(bytes: &[u8], index: usize) -> i32 {
    float(bytes, index).to_bits() as i32
}

fn short(bytes: &[u8], index: usize) -> i16 {
    i16::from_le_bytes([bytes[index * 2], bytes[index * 2 + 1]])
}

pub fn linear_to_srgb(value: f32) -> f32 {
    if value <= 0.003_130_8 {
        value.max(0.0) * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

/// `linearrgb_to_srgb_uchar4`.
fn encode_byte_color([r, g, b, a]: [f32; 4]) -> [u8; 4] {
    let byte = |v: f32| (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
    [byte(linear_to_srgb(r)), byte(linear_to_srgb(g)), byte(linear_to_srgb(b)), byte(a)]
}

impl AttributeLayer {
    /// Bytes per element. Layers are only built from types [`attribute_stride`] knows.
    #[must_use]
    pub fn stride(&self) -> usize {
        attribute_stride(self.data_type).unwrap_or(1)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.data.len() / self.stride()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// The bytes of one element. `None` outside the layer, including the
    /// `usize::MAX` that marks an element without a source.
    #[must_use]
    pub fn element(&self, index: usize) -> Option<&[u8]> {
        let stride = self.stride();
        let start = index.checked_mul(stride)?;
        self.data.get(start..start.checked_add(stride)?)
    }

    /// The value of an element no source provides: white colors and the
    /// identity quaternion. A matrix is the identity for the elements a BMesh
    /// tool creates (`bmesh`) and zero in a new attribute array.
    #[must_use]
    pub fn default_element(&self, bmesh: bool) -> Vec<u8> {
        let floats = |values: &[f32]| values.iter().flat_map(|v| v.to_le_bytes()).collect();
        match self.data_type {
            ATTR_QUATERNION => floats(&[1.0, 0.0, 0.0, 0.0]),
            ATTR_FLOAT4X4 if bmesh => floats(&std::array::from_fn::<f32, 16, _>(|i| f32::from(u8::from(i % 5 == 0)))),
            ATTR_BYTE_COLOR => vec![255; 4],
            ATTR_FLOAT_COLOR => floats(&[1.0; 4]),
            _ => vec![0; self.stride()],
        }
    }

    fn with_data(&self, data: Vec<u8>) -> Self {
        Self { name: self.name.clone(), domain: self.domain, data_type: self.data_type, single: false, data: data.into() }
    }

    fn typed(name: &str, domain: MeshDomain, data_type: i16, data: Vec<u8>) -> Self {
        Self { name: name.to_owned(), domain, data_type, single: false, data: data.into() }
    }

    /// The RNA name of the attribute type.
    #[must_use]
    pub fn type_name(&self) -> &'static str {
        match self.data_type {
            ATTR_BOOL => "BOOLEAN",
            ATTR_INT8 => "INT8",
            ATTR_INT16_2D => "INT16_2D",
            ATTR_INT32 => "INT",
            ATTR_INT32_2D => "INT32_2D",
            ATTR_FLOAT => "FLOAT",
            ATTR_FLOAT2 => "FLOAT2",
            ATTR_FLOAT3 => "FLOAT_VECTOR",
            ATTR_FLOAT4X4 => "FLOAT4X4",
            ATTR_BYTE_COLOR => "BYTE_COLOR",
            ATTR_FLOAT_COLOR => "FLOAT_COLOR",
            ATTR_QUATERNION => "QUATERNION",
            ATTR_STRING => "STRING",
            _ => "FLOAT4",
        }
    }

    /// All components of an integer layer in element order.
    #[must_use]
    pub fn int_components(&self) -> Option<Vec<i32>> {
        Some(match self.data_type {
            ATTR_INT8 => self.data.iter().map(|&v| i32::from(v as i8)).collect(),
            ATTR_INT16_2D => (0..self.data.len() / 2).map(|i| i32::from(short(&self.data, i))).collect(),
            ATTR_INT32 | ATTR_INT32_2D => (0..self.data.len() / 4).map(|i| int(&self.data, i)).collect(),
            _ => return None,
        })
    }

    /// All components of a float layer in element order. Byte colors are linear.
    #[must_use]
    pub fn float_components(&self) -> Option<Vec<f32>> {
        Some(match self.data_type {
            ATTR_FLOAT | ATTR_FLOAT2 | ATTR_FLOAT3 | ATTR_FLOAT4X4 | ATTR_FLOAT_COLOR | ATTR_QUATERNION
            | ATTR_FLOAT4 => (0..self.data.len() / 4).map(|i| float(&self.data, i)).collect(),
            ATTR_BYTE_COLOR => self.data.iter().enumerate().map(|(i, &byte)| {
                if i % 4 == 3 {
                    f32::from(byte) / 255.0
                } else {
                    super::srgb_to_linear(byte)
                }
            }).collect(),
            _ => return None,
        })
    }

    /// The values of a string layer (`MStringProperty`: 255 bytes and a length).
    #[must_use]
    pub fn strings(&self) -> Option<Vec<String>> {
        if self.data_type != ATTR_STRING {
            return None;
        }
        Some(self.data.chunks_exact(256).map(|element| {
            String::from_utf8_lossy(&element[..usize::from(element[255])]).into_owned()
        }).collect())
    }

    #[must_use]
    pub fn from_bools(name: &str, domain: MeshDomain, values: &[bool]) -> Self {
        Self::typed(name, domain, ATTR_BOOL, values.iter().map(|&v| u8::from(v)).collect())
    }

    #[must_use]
    pub fn from_floats(name: &str, domain: MeshDomain, values: &[f32]) -> Self {
        Self::typed(name, domain, ATTR_FLOAT, values.iter().flat_map(|v| v.to_le_bytes()).collect())
    }

    #[must_use]
    pub fn from_ints(name: &str, domain: MeshDomain, values: &[i32]) -> Self {
        Self::typed(name, domain, ATTR_INT32, values.iter().flat_map(|v| v.to_le_bytes()).collect())
    }

    #[must_use]
    pub fn from_short_pairs(name: &str, domain: MeshDomain, values: &[[i16; 2]]) -> Self {
        Self::typed(name, domain, ATTR_INT16_2D, values.iter().flatten().flat_map(|v| v.to_le_bytes()).collect())
    }

    #[must_use]
    pub fn from_vectors(name: &str, domain: MeshDomain, values: &[[f32; 3]]) -> Self {
        Self::typed(name, domain, ATTR_FLOAT3, values.iter().flatten().flat_map(|v| v.to_le_bytes()).collect())
    }

    /// A color layer of `data_type` `ATTR_BYTE_COLOR` or `ATTR_FLOAT_COLOR` from linear values.
    #[must_use]
    pub fn from_colors(name: &str, domain: MeshDomain, data_type: i16, linear: &[[f32; 4]]) -> Self {
        let data = if data_type == ATTR_BYTE_COLOR {
            linear.iter().flat_map(|&c| encode_byte_color(c)).collect()
        } else {
            linear.iter().flatten().flat_map(|v| v.to_le_bytes()).collect()
        };
        let data_type = if data_type == ATTR_BYTE_COLOR { ATTR_BYTE_COLOR } else { ATTR_FLOAT_COLOR };
        Self::typed(name, domain, data_type, data)
    }

    /// Values of a boolean layer; empty for other types.
    #[must_use]
    pub fn bools(&self) -> Vec<bool> {
        if self.data_type != ATTR_BOOL { return Vec::new(); }
        self.data.iter().map(|&v| v != 0).collect()
    }

    /// Values of a float layer; empty for other types.
    #[must_use]
    pub fn floats(&self) -> Vec<f32> {
        if self.data_type != ATTR_FLOAT { return Vec::new(); }
        (0..self.len()).map(|i| float(&self.data, i)).collect()
    }

    /// Values of a 32-bit integer layer; empty for other types.
    #[must_use]
    pub fn ints(&self) -> Vec<i32> {
        if self.data_type != ATTR_INT32 { return Vec::new(); }
        (0..self.len()).map(|i| int(&self.data, i)).collect()
    }

    /// `out[i] = self[map[i]]`. An index outside the layer gives the default.
    /// An identity map shares the data.
    #[must_use]
    pub fn gather(&self, map: &[usize]) -> Self {
        self.gather_with(map, false)
    }

    /// [`Self::gather`] with the element defaults of [`Self::default_element`].
    #[must_use]
    pub fn gather_with(&self, map: &[usize], bmesh: bool) -> Self {
        let len = self.len();
        if map.len() == len && map.iter().enumerate().all(|(i, &source)| i == source) {
            let mut layer = self.clone();
            layer.single &= !bmesh;
            return layer;
        }
        let stride = self.stride();
        let mut data = Vec::with_capacity(map.len() * stride);
        let mut default = None;
        for &source in map {
            match self.element(source) {
                Some(element) => data.extend_from_slice(element),
                None => data.extend_from_slice(default.get_or_insert_with(|| self.default_element(bmesh))),
            }
        }
        let mut layer = self.with_data(data);
        layer.single = self.single && !bmesh && map.iter().all(|&source| source < len);
        layer
    }

    /// One destination element per row of `(source, weight)` terms. An empty
    /// row gives the default element.
    #[must_use]
    pub fn mix<'a>(&self, rows: impl IntoIterator<Item = &'a [(u32, f32)]>, rule: AttributeMix) -> Self {
        let mut data = Vec::new();
        for row in rows {
            self.mix_into(&mut data, row, rule);
        }
        self.with_data(data)
    }

    /// Append the element `terms` mix to `out`.
    pub fn mix_into(&self, out: &mut Vec<u8>, terms: &[(u32, f32)], rule: AttributeMix) {
        self.mix_elements(&self.data, out, terms, rule);
    }

    /// The values left by successive collapses `elements[u] = lerp(elements[u],
    /// elements[v], t)`, as `BM_data_interp_from_verts` mixes them.
    #[must_use]
    pub fn collapse(&self, steps: &[(usize, usize, f32)]) -> Self {
        let stride = self.stride();
        let mut data = self.data.to_vec();
        let mut element = Vec::with_capacity(stride);
        for &(u, v, t) in steps {
            if (u.max(v) + 1) * stride > data.len() {
                continue;
            }
            element.clear();
            self.mix_elements(&data, &mut element, &[(u as u32, 1.0 - t), (v as u32, t)], AttributeMix::CustomData);
            data[u * stride..(u + 1) * stride].copy_from_slice(&element);
        }
        self.with_data(data)
    }

    fn mix_elements(&self, data: &[u8], out: &mut Vec<u8>, terms: &[(u32, f32)], rule: AttributeMix) {
        let stride = self.stride();
        let len = data.len() / stride;
        let source = |i: u32| &data[i as usize * stride..(i as usize + 1) * stride];
        let mut valid = terms.iter().filter(|term| (term.0 as usize) < len);
        let Some(&(first, first_weight)) = valid.next() else {
            out.extend(self.default_element(rule == AttributeMix::CustomData));
            return;
        };
        let single = valid.next().is_none();
        // Subsurf always decomposes/interpolates corner matrices, even at
        // an original face corner. Its original point rows are copied.
        let corner_matrix = rule == AttributeMix::Corners
            && self.domain == MeshDomain::Corner && self.data_type == ATTR_FLOAT4X4;
        if single && !corner_matrix && (first_weight == 1.0 || rule == AttributeMix::Indices) {
            out.extend_from_slice(source(first));
            return;
        }
        let terms = || terms.iter().copied().filter(|term| (term.0 as usize) < len);
        let total: f32 = terms().map(|term| term.1).sum();
        let scale = if rule == AttributeMix::Indices && total != 0.0 { total.recip() } else { 1.0 };
        let sum = |component: &dyn Fn(&[u8]) -> f64| -> f64 {
            terms().map(|(i, w)| component(source(i)) * f64::from(w)).sum::<f64>() * f64::from(scale)
        };
        let floats = |out: &mut Vec<u8>, width: usize| {
            for k in 0..width {
                out.extend((sum(&|e| f64::from(float(e, k))) as f32).to_le_bytes());
            }
        };
        let custom = rule == AttributeMix::CustomData;
        let truncate = rule == AttributeMix::Corners;
        match self.data_type {
            ATTR_BOOL => out.push(u8::from(terms().any(|(i, w)| w > 0.0 && source(i)[0] != 0))),
            ATTR_INT8 | ATTR_INT16_2D | ATTR_INT32_2D | ATTR_STRING if custom => {
                out.extend_from_slice(source(first));
            }
            ATTR_STRING => out.extend_from_slice(source(first)),
            ATTR_INT8 => out.push(sum(&|e| f64::from(e[0] as i8)).round() as i8 as u8),
            ATTR_INT16_2D => {
                for k in 0..2 {
                    let value = sum(&|e| f64::from(short(e, k)));
                    let value = if truncate { value } else { value.round() };
                    out.extend((value as i16).to_le_bytes());
                }
            }
            ATTR_INT32 => out.extend((sum(&|e| f64::from(int(e, 0))).round() as i32).to_le_bytes()),
            ATTR_INT32_2D => {
                for k in 0..2 {
                    let value = sum(&|e| f64::from(int(e, k)));
                    let value = if truncate { value } else { value.round() };
                    out.extend((value as i32).to_le_bytes());
                }
            }
            ATTR_BYTE_COLOR => {
                for k in 0..4 {
                    let value = sum(&|e| f64::from(e[k])) as f32;
                    // `layerInterp_mloopcol` rounds; the attribute mixers truncate.
                    let value = if custom { (value + 0.5).floor() } else { value };
                    out.push(value.clamp(0.0, 255.0) as u8);
                }
            }
            ATTR_QUATERNION => {
                let mut map = [0.0; 3];
                for (i, w) in terms() {
                    let e = source(i);
                    accumulate(&mut map, expmap(std::array::from_fn(|k| float(e, k))), w * scale);
                }
                out.extend(from_expmap(map).into_iter().flat_map(f32::to_le_bytes));
            }
            ATTR_FLOAT4X4 if custom => out.extend_from_slice(source(first)),
            ATTR_FLOAT4X4 => {
                let (mut location, mut rotation, mut size) = ([0.0; 3], [0.0; 3], [0.0; 3]);
                for (i, w) in terms() {
                    let e = source(i);
                    let [x, y, z, t]: [[f32; 3]; 4] =
                        std::array::from_fn(|c| std::array::from_fn(|r| float(e, c * 4 + r)));
                    let determinant = x[0] * (y[1] * z[2] - y[2] * z[1])
                        - y[0] * (x[1] * z[2] - x[2] * z[1])
                        + z[0] * (x[1] * y[2] - x[2] * y[1]);
                    let sign = if determinant < 0.0 { -1.0 } else { 1.0 };
                    let lengths = [x, y, z].map(|v| sign * v.iter().map(|a| a * a).sum::<f32>().sqrt());
                    let basis: [[f32; 3]; 3] = std::array::from_fn(|c| {
                        let column = [x, y, z][c];
                        let length = if lengths[c] == 0.0 { 1.0 } else { lengths[c] };
                        column.map(|v| v / length)
                    });
                    accumulate(&mut location, t, w * scale);
                    accumulate(&mut rotation, expmap(rotation_quaternion(basis)), w * scale);
                    accumulate(&mut size, lengths, w * scale);
                }
                let [qw, qx, qy, qz] = from_expmap(rotation);
                let columns = [
                    [1.0 - 2.0 * (qy * qy + qz * qz), 2.0 * (qx * qy + qw * qz), 2.0 * (qx * qz - qw * qy)],
                    [2.0 * (qx * qy - qw * qz), 1.0 - 2.0 * (qx * qx + qz * qz), 2.0 * (qy * qz + qw * qx)],
                    [2.0 * (qx * qz + qw * qy), 2.0 * (qy * qz - qw * qx), 1.0 - 2.0 * (qx * qx + qy * qy)],
                ];
                for c in 0..3 {
                    out.extend(columns[c].iter().flat_map(|v| (v * size[c]).to_le_bytes()));
                    out.extend(0.0_f32.to_le_bytes());
                }
                out.extend(location.into_iter().chain([1.0]).flat_map(f32::to_le_bytes));
            }
            _ => floats(out, stride / 4),
        }
    }
}

fn accumulate(sum: &mut [f32; 3], value: [f32; 3], weight: f32) {
    for k in 0..3 {
        sum[k] += value[k] * weight;
    }
}

/// `math::Quaternion::expmap` of `(w, x, y, z)`: the rotation axis scaled by the angle.
fn expmap([w, x, y, z]: [f32; 4]) -> [f32; 3] {
    let sine = (x * x + y * y + z * z).sqrt();
    if sine == 0.0 {
        return [0.0; 3];
    }
    let scale = 2.0 * sine.atan2(w) / sine;
    [x * scale, y * scale, z * scale]
}

fn from_expmap(map: [f32; 3]) -> [f32; 4] {
    let angle = map.iter().map(|a| a * a).sum::<f32>().sqrt();
    if angle == 0.0 {
        return [1.0, 0.0, 0.0, 0.0];
    }
    let (sine, cosine) = (angle * 0.5).sin_cos();
    let scale = sine / angle;
    [cosine, map[0] * scale, map[1] * scale, map[2] * scale]
}

/// `(w, x, y, z)` of a rotation given as its three columns.
fn rotation_quaternion(m: [[f32; 3]; 3]) -> [f32; 4] {
    let trace = m[0][0] + m[1][1] + m[2][2];
    let q = if trace > 0.0 {
        let s = 2.0 * (1.0 + trace).sqrt();
        [0.25 * s, (m[1][2] - m[2][1]) / s, (m[2][0] - m[0][2]) / s, (m[0][1] - m[1][0]) / s]
    } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
        let s = 2.0 * (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt();
        [(m[1][2] - m[2][1]) / s, 0.25 * s, (m[1][0] + m[0][1]) / s, (m[2][0] + m[0][2]) / s]
    } else if m[1][1] > m[2][2] {
        let s = 2.0 * (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt();
        [(m[2][0] - m[0][2]) / s, (m[1][0] + m[0][1]) / s, 0.25 * s, (m[2][1] + m[1][2]) / s]
    } else {
        let s = 2.0 * (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt();
        [(m[0][1] - m[1][0]) / s, (m[2][0] + m[0][2]) / s, (m[2][1] + m[1][2]) / s, 0.25 * s]
    };
    let length = q.iter().map(|a| a * a).sum::<f32>().sqrt();
    if length == 0.0 { [1.0, 0.0, 0.0, 0.0] } else { q.map(|a| a / length) }
}

/// Gather every layer by the index map of its domain; `usize::MAX` marks a
/// new element. A map that is the identity shares the data.
#[must_use]
pub fn gather_layers(
    layers: &[AttributeLayer], point: &[usize], edge: &[usize], face: &[usize], corner: &[usize],
) -> Vec<AttributeLayer> {
    layers
        .iter()
        .map(|layer| match layer.domain {
            MeshDomain::Point => layer.gather(point),
            MeshDomain::Edge => layer.gather(edge),
            MeshDomain::Face => layer.gather(face),
            MeshDomain::Corner => layer.gather(corner),
            MeshDomain::Other => layer.clone(),
        })
        .collect()
}

impl Mesh {
    /// The carried generic layer of this name.
    #[must_use]
    pub fn layer(&self, name: &str) -> Option<&AttributeLayer> {
        self.layers.iter().find(|layer| layer.name == name)
    }

    /// Add or replace a carried layer.
    pub fn set_layer(&mut self, layer: AttributeLayer) {
        match self.layers.iter_mut().find(|existing| existing.name == layer.name) {
            Some(existing) => *existing = layer,
            None => self.layers.push(layer),
        }
    }

    /// Store a color an evaluation step wrote, from linear values. `colors`
    /// (what renderers read) is the caller's to update.
    pub fn set_color_layer(
        &mut self, name: &str, domain: MeshDomain, data_type: i16, linear: &[[f32; 4]],
    ) {
        self.set_layer(AttributeLayer::from_colors(name, domain, data_type, linear));
    }
}

impl Blend<'_> {
    /// The stored layers an evaluated mesh carries in [`Mesh::layers`].
    pub fn attribute_layers(&self, mesh: &Mesh) -> Result<Vec<AttributeLayer>> {
        let id = self
            .get(mesh.old)
            .filter(|v| v.ty() == "Mesh")
            .ok_or(Error::Invalid("missing mesh ID"))?;
        let mut out = Vec::new();
        for attr in read_storage_attrs(id)? {
            if matches!(
                attr.name,
                "position" | ".edge_verts" | ".corner_vert" | ".corner_edge" | "material_index"
                    | "sharp_face" | "sharp_edge"
            ) {
                continue;
            }
            let domain = MeshDomain::from_attr(attr.domain);
            // Packed corner normals are ordinary corner data to modifiers.
            if attr.name == "custom_normal" && (attr.data_type != ATTR_INT16_2D || domain != MeshDomain::Corner) {
                continue;
            }
            let count = match domain {
                MeshDomain::Point => mesh.positions.len(),
                MeshDomain::Edge => mesh.edges.len(),
                MeshDomain::Face => mesh.face_count(),
                MeshDomain::Corner => mesh.corner_verts.len(),
                MeshDomain::Other => continue,
            };
            if attr.data_type == ATTR_FLOAT2 && domain != MeshDomain::Edge {
                continue;
            }
            // A layer the current geometry no longer matches is not carried.
            let Ok(count) = attr.len(Some(count)) else { continue };
            let stride = attr.stride;
            let data = match (!attr.single).then(|| attr.bytes.get(..count * stride)).flatten() {
                Some(column) => column.to_vec(),
                None => {
                    let mut data = Vec::with_capacity(count * stride);
                    for index in 0..count {
                        data.extend_from_slice(attr.elem(index)?);
                    }
                    data
                }
            };
            out.push(AttributeLayer {
                name: attr.name.to_owned(),
                domain,
                data_type: attr.data_type,
                single: attr.single,
                data: data.into(),
            });
        }
        skin_layers(id, mesh.positions.len(), &mut out);
        Ok(out)
    }
}

/// `mesh_skin_to_generic`: files keep the Skin modifier's vertex data in a
/// legacy `CD_MVERT_SKIN` layer that Blender loads as attributes.
fn skin_layers(id: crate::Value<'_>, verts: usize, out: &mut Vec<AttributeLayer>) {
    const CD_MVERT_SKIN: i64 = 36;
    if out.iter().any(|layer| layer.name == "skin_modifier_radius") {
        return;
    }
    let Some(layer) = id.array("vert_data.layers").chain(id.array("vdata.layers"))
        .find(|layer| layer.int("type") == CD_MVERT_SKIN)
    else {
        return;
    };
    let (mut radius, mut root, mut loose) = (Vec::with_capacity(verts * 8), Vec::new(), Vec::new());
    for node in layer.array("data").take(verts) {
        if node.ty() != "MVertSkin" {
            return;
        }
        let [x, y, _] = node.floats::<3>("radius");
        radius.extend_from_slice(&x.to_le_bytes());
        radius.extend_from_slice(&y.to_le_bytes());
        root.push(node.int("flag") & 1 != 0);
        loose.push(node.int("flag") & 2 != 0);
    }
    if root.len() != verts {
        return;
    }
    out.push(AttributeLayer {
        name: "skin_modifier_radius".into(),
        domain: MeshDomain::Point,
        data_type: ATTR_FLOAT2,
        single: false,
        data: radius.into(),
    });
    out.push(AttributeLayer::from_bools("skin_modifier_root", MeshDomain::Point, &root));
    // Blender adds the loose column only once a vertex is marked.
    if loose.contains(&true) {
        out.push(AttributeLayer::from_bools("skin_modifier_loose", MeshDomain::Point, &loose));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixers_round_and_or_as_blender_does() {
        let terms: &[(u32, f32)] = &[(0, 0.5), (1, 0.5)];
        let ints = AttributeLayer::from_ints("i", MeshDomain::Point, &[1, 2]);
        assert_eq!(ints.mix([terms], AttributeMix::Indices).ints(), [2]);
        let bools = AttributeLayer::from_bools("b", MeshDomain::Point, &[false, true]);
        assert_eq!(bools.mix([terms], AttributeMix::Corners).bools(), [true]);
        let bytes = AttributeLayer::typed("c", MeshDomain::Point, ATTR_BYTE_COLOR,
            vec![0, 0, 0, 255, 255, 255, 255, 255]);
        assert_eq!(&bytes.mix([terms], AttributeMix::Indices).data[..], [127, 127, 127, 255]);
        assert_eq!(&bytes.mix([terms], AttributeMix::CustomData).data[..], [128, 128, 128, 255]);
    }

    #[test]
    fn subdivision_decomposes_corner_matrices_but_copies_coarse_point_matrices() {
        let matrix: [f32; 16] = [1., 0., 0., 0.25, 0., 1., 0., -0.5, 0., 0., 1., 0.75, 2., 3., 4., 1.];
        let data = matrix.into_iter().flat_map(f32::to_le_bytes).collect();
        let corner = AttributeLayer::typed("matrix", MeshDomain::Corner, ATTR_FLOAT4X4, data);
        let point = AttributeLayer { domain: MeshDomain::Point, ..corner.clone() };
        let row: &[(u32, f32)] = &[(0, 1.0)];
        let mixed = corner.mix([row], AttributeMix::Corners);
        let value = mixed.element(0).unwrap();
        assert_eq!([float(value, 3), float(value, 7), float(value, 11)], [0.; 3]);
        assert_eq!([float(value, 12), float(value, 13), float(value, 14)], [2., 3., 4.]);
        assert_eq!(point.mix([row], AttributeMix::Corners).data, point.data);
    }

    #[test]
    fn an_element_without_a_source_gathers_the_default() {
        let layer = AttributeLayer::from_floats("f", MeshDomain::Edge, &[1.0, 2.0]);
        assert_eq!(layer.gather(&[1, usize::MAX]).floats(), [2.0, 0.0]);
    }

    #[test]
    fn gathering_shares_identity_and_fills_new_elements() {
        let layer = AttributeLayer::from_floats("f", MeshDomain::Point, &[1.0, 2.0]);
        assert!(Arc::ptr_eq(&layer.data, &layer.gather(&[0, 1]).data));
        assert_eq!(layer.gather(&[1, usize::MAX]).floats(), [2.0, 0.0]);
    }
}

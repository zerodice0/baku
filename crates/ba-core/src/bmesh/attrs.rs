//! CustomData / AttributeStorage layers, vertex group weights, and shape keys
//! carried across `bmesh` topology and deformation operations.

use super::Edge;
use glam::{Quat, Vec3};
use std::collections::BTreeMap;

/// The point, edge and face layer in which a neighbourhood edit records each
/// element's row. Kernels copy it like any layer; only surviving elements are read back.
pub(crate) const ROW_TRACE: &str = "\u{1}row";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AttrElem {
    Bool(bool),
    Int8(i8),
    Int16_2([i16; 2]),
    Int(i32),
    Int2([i32; 2]),
    Float(f32),
    Float2([f32; 2]),
    Float3([f32; 3]),
    Float4x4([f32; 16]),
    ColorFloat([f32; 4]),
    ColorByte([u8; 4]),
}

impl AttrElem {
    pub(crate) fn layer_default(data_type: i16) -> Self {
        match data_type {
            0 => Self::Bool(false),
            1 => Self::Int8(0),
            2 => Self::Int16_2([0;2]),
            3 => Self::Int(0),
            4 => Self::Int2([0;2]),
            6 => Self::Float2([0.;2]),
            7 => Self::Float3([0.;3]),
            8 => Self::Float4x4(glam::Mat4::IDENTITY.to_cols_array()),
            9 => Self::ColorByte([255;4]),
            10 => Self::ColorFloat([1.;4]),
            11 => Self::ColorFloat([1.,0.,0.,0.]),
            13 => Self::ColorFloat([0.;4]),
            _ => Self::Float(0.),
        }
    }

    pub fn zero_like(self) -> Self {
        match self {
            Self::Bool(_) => Self::Bool(false),
            Self::Int8(_) => Self::Int8(0),
            Self::Int16_2(_) => Self::Int16_2([0, 0]),
            Self::Int(_) => Self::Int(0),
            Self::Int2(_) => Self::Int2([0, 0]),
            Self::Float(_) => Self::Float(0.0),
            Self::Float2(_) => Self::Float2([0.0, 0.0]),
            Self::Float3(_) => Self::Float3([0.0, 0.0, 0.0]),
            Self::Float4x4(_) => Self::Float4x4([0.0; 16]),
            Self::ColorFloat(_) => Self::ColorFloat([0.0, 0.0, 0.0, 1.0]),
            Self::ColorByte(_) => Self::ColorByte([0, 0, 0, 255]),
        }
    }

    pub fn lerp(a: Self, b: Self, t: f32, is_normal: bool) -> Self {
        match (a, b) {
            (Self::Bool(x), Self::Bool(y)) => Self::Bool(if t < 0.5 { x } else { y }),
            (Self::Int(x), Self::Int(y)) => {
                Self::Int(((x as f32) + ((y - x) as f32) * t).round() as i32)
            }
            (Self::Int2(x), Self::Int2(y)) => Self::Int2([
                ((x[0] as f32) + ((y[0] - x[0]) as f32) * t).round() as i32,
                ((x[1] as f32) + ((y[1] - x[1]) as f32) * t).round() as i32,
            ]),
            (Self::Float(x), Self::Float(y)) => Self::Float(x + (y - x) * t),
            (Self::Float2(x), Self::Float2(y)) => {
                Self::Float2([x[0] + (y[0] - x[0]) * t, x[1] + (y[1] - x[1]) * t])
            }
            (Self::Float3(x), Self::Float3(y)) => {
                let v = Vec3::from_array(x).lerp(Vec3::from_array(y), t);
                let out = if is_normal { v.normalize_or_zero() } else { v };
                Self::Float3(out.to_array())
            }
            (Self::ColorFloat(x), Self::ColorFloat(y)) => Self::ColorFloat([
                x[0] + (y[0] - x[0]) * t,
                x[1] + (y[1] - x[1]) * t,
                x[2] + (y[2] - x[2]) * t,
                x[3] + (y[3] - x[3]) * t,
            ]),
            (Self::ColorByte(x), Self::ColorByte(y)) => Self::ColorByte([0, 1, 2, 3].map(|i| {
                ((x[i] as f32) + ((y[i] as f32) - (x[i] as f32)) * t)
                    .round()
                    .clamp(0.0, 255.0) as u8
            })),
            _ => a,
        }
    }

    pub(crate) fn has_bmesh_interp(self) -> bool {
        !matches!(self, Self::Int8(_) | Self::Int16_2(_) | Self::Int2(_) | Self::Float4x4(_))
    }

    /// BMesh only updates layers with an interpolation callback; the other
    /// layers keep the value already copied into the destination.
    pub(crate) fn bmesh_interp(self, sources: impl Iterator<Item=(Self,f32)>) -> Self {
        macro_rules! blend {
            ($variant:ident, $dim:literal, $map:expr) => {{
                let mut acc = [0.; $dim];
                for (value, weight) in sources {
                    if let Self::$variant(v) = value {
                        for i in 0..$dim { acc[i] += v[i] as f32 * weight; }
                    }
                }
                Self::$variant(acc.map($map))
            }};
        }
        match self {
            Self::Bool(_) => Self::Bool(sources.into_iter().any(|(v,w)| v == Self::Bool(true) && w > 0.)),
            Self::Int(_) => Self::Int(sources.filter_map(|(v,w)| {
                if let Self::Int(v) = v { Some(v as f32 * w) } else { None }
            }).sum::<f32>().round() as i32),
            Self::Float(_) => Self::Float(sources.filter_map(|(v,w)| {
                if let Self::Float(v) = v { Some(v * w) } else { None }
            }).sum()),
            Self::Float2(_) => blend!(Float2, 2, |v| v),
            Self::Float3(_) => blend!(Float3, 3, |v| v),
            Self::ColorFloat(_) => blend!(ColorFloat, 4, |v| v),
            Self::ColorByte(_) => blend!(ColorByte, 4, |v: f32| v.round().clamp(0.,255.) as u8),
            _ => self,
        }
    }

    fn edge_cut(a: Self, b: Self, t: f32, copied: Self) -> Self {
        copied.bmesh_interp([(a,1. - t),(b,t)].into_iter())
    }

    pub fn bary(items: &[(Self, f32)], is_normal: bool) -> Option<Self> {
        let first = items.first()?.0;
        let wsum: f32 = items.iter().map(|(_, w)| *w).sum();
        if wsum <= 1e-12 {
            return Some(first);
        }
        let inv = 1.0 / wsum;
        Some(match first {
            Self::Bool(_) => {
                let mut t_w = 0.0f32;
                for &(el, w) in items {
                    if matches!(el, Self::Bool(true)) {
                        t_w += w;
                    }
                }
                Self::Bool(t_w * inv >= 0.5)
            }
            Self::Int(_) => {
                let sum: f32 = items
                    .iter()
                    .map(|&(el, w)| match el {
                        Self::Int(v) => v as f32 * w,
                        _ => 0.0,
                    })
                    .sum();
                Self::Int((sum * inv).round() as i32)
            }
            Self::Int2(_) => {
                let mut acc = [0.0f32; 2];
                for &(el, w) in items {
                    if let Self::Int2(v) = el {
                        acc[0] += v[0] as f32 * w;
                        acc[1] += v[1] as f32 * w;
                    }
                }
                Self::Int2([(acc[0] * inv).round() as i32, (acc[1] * inv).round() as i32])
            }
            Self::Float(_) => {
                let sum: f32 = items
                    .iter()
                    .map(|&(el, w)| match el {
                        Self::Float(v) => v * w,
                        _ => 0.0,
                    })
                    .sum();
                Self::Float(sum * inv)
            }
            Self::Float2(_) => {
                let mut acc = [0.0f32; 2];
                for &(el, w) in items {
                    if let Self::Float2(v) = el {
                        acc[0] += v[0] * w;
                        acc[1] += v[1] * w;
                    }
                }
                Self::Float2([acc[0] * inv, acc[1] * inv])
            }
            Self::Float3(_) => {
                let mut acc = Vec3::ZERO;
                for &(el, w) in items {
                    if let Self::Float3(v) = el {
                        acc += Vec3::from_array(v) * w;
                    }
                }
                let out = if is_normal {
                    acc.normalize_or_zero()
                } else {
                    acc * inv
                };
                Self::Float3(out.to_array())
            }
            Self::ColorFloat(_) => {
                let mut acc = [0.0f32; 4];
                for &(el, w) in items {
                    if let Self::ColorFloat(v) = el {
                        for k in 0..4 {
                            acc[k] += v[k] * w;
                        }
                    }
                }
                Self::ColorFloat(acc.map(|x| x * inv))
            }
            Self::Int8(_) | Self::Int16_2(_) | Self::Float4x4(_) => first,
            Self::ColorByte(_) => {
                let mut acc = [0.0f32; 4];
                for &(el, w) in items {
                    if let Self::ColorByte(v) = el {
                        for k in 0..4 {
                            acc[k] += v[k] as f32 * w;
                        }
                    }
                }
                Self::ColorByte(acc.map(|x| (x * inv).round().clamp(0.0, 255.0) as u8))
            }
        })
    }

    pub fn tangent_step(b: Self, a: Self, d: Self, w1: f32, w2: f32, is_normal: bool) -> Self {
        match (b, a, d) {
            (Self::Float(vb), Self::Float(va), Self::Float(vd)) => {
                Self::Float(vb + (va - vb) * w1 + (vd - vb) * w2)
            }
            (Self::Float2(vb), Self::Float2(va), Self::Float2(vd)) => Self::Float2([
                vb[0] + (va[0] - vb[0]) * w1 + (vd[0] - vb[0]) * w2,
                vb[1] + (va[1] - vb[1]) * w1 + (vd[1] - vb[1]) * w2,
            ]),
            (Self::Float3(vb), Self::Float3(va), Self::Float3(vd)) => {
                let v = Vec3::from_array(vb)
                    + (Vec3::from_array(va) - Vec3::from_array(vb)) * w1
                    + (Vec3::from_array(vd) - Vec3::from_array(vb)) * w2;
                let out = if is_normal { v.normalize_or_zero() } else { v };
                Self::Float3(out.to_array())
            }
            (Self::ColorFloat(vb), Self::ColorFloat(va), Self::ColorFloat(vd)) => {
                Self::ColorFloat([0, 1, 2, 3].map(|k| vb[k] + (va[k] - vb[k]) * w1 + (vd[k] - vb[k]) * w2))
            }
            (Self::ColorByte(vb), Self::ColorByte(va), Self::ColorByte(vd)) => {
                Self::ColorByte([0, 1, 2, 3].map(|k| {
                    let fb = vb[k] as f32;
                    let fa = va[k] as f32;
                    let fd = vd[k] as f32;
                    (fb + (fa - fb) * w1 + (fd - fb) * w2)
                        .round()
                        .clamp(0.0, 255.0) as u8
                }))
            }
            _ => b,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DomainAttr {
    pub name: String,
    pub data_type: i16,
    pub values: Vec<AttrElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EdgeDomainAttr {
    pub name: String,
    pub data_type: i16,
    pub default: AttrElem,
    pub values: BTreeMap<Edge, AttrElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CornerDomainAttr {
    pub name: String,
    pub data_type: i16,
    pub default: AttrElem,
    /// Outer index = face index, inner index = corner index within that face.
    pub values: Vec<Vec<AttrElem>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShapeKeyLayer {
    pub name: String,
    pub block_old: u64,
    pub is_basis: bool,
    /// Per-vertex offset relative to basis position (`key_pos - basis_pos`).
    pub deltas: Vec<Vec3>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshAttrs {
    pub vertex_group_names: Vec<String>,
    pub vertex_weights: Vec<Vec<(u32, f32)>>,
    pub shape_keys: Vec<ShapeKeyLayer>,
    pub point_attrs: Vec<DomainAttr>,
    pub edge_attrs: Vec<EdgeDomainAttr>,
    pub face_attrs: Vec<DomainAttr>,
    pub corner_attrs: Vec<CornerDomainAttr>,
}

pub(crate) fn bmesh_blend_weights<'a>(
    sources: impl IntoIterator<Item=(&'a [(u32,f32)],f32)>,
) -> Vec<(u32,f32)> {
    let mut row = Vec::<(u32,f32)>::new();
    for (weights, scale) in sources {
        for &(group, weight) in weights {
            let weight = scale * weight;
            if weight == 0. { continue; }
            if let Some((_, sum)) = row.iter_mut().find(|(g,_)| *g == group) { *sum += weight; }
            else { row.push((group,weight)); }
        }
    }
    // Blender inserts newly encountered groups at the head of its list.
    row.reverse();
    for (_, weight) in &mut row { *weight = weight.min(1.); }
    row
}

pub fn blend_weights(sources: &[(usize, f32)], all: &[Vec<(u32, f32)>]) -> Vec<(u32, f32)> {
    let wsum: f32 = sources.iter().map(|&(_, w)| w).sum();
    if wsum <= 1e-12 {
        return sources
            .first()
            .and_then(|&(v, _)| all.get(v))
            .cloned()
            .unwrap_or_default();
    }
    let inv = 1.0 / wsum;
    let mut acc: BTreeMap<u32, f32> = BTreeMap::new();
    for &(v, w) in sources {
        if let Some(row) = all.get(v) {
            for &(group, gw) in row {
                *acc.entry(group).or_insert(0.0) += gw * w * inv;
            }
        }
    }
    acc.into_iter().filter(|&(_, w)| w > 1e-6).collect()
}

impl MeshAttrs {
    pub(super) fn append_mesh(&mut self, src: &mut Self, points: usize, faces: &[super::Face],
                              more_points: &[Vec3], more_faces: &[super::Face]) {
        fn rename_conflict(name: &str, exists: impl Fn(&str) -> bool) -> Option<String> {
            if !exists(name) {return None;}
            let (base, first)=name.rsplit_once('.').and_then(|(base,suffix)|
                suffix.parse::<usize>().ok().map(|i|(base,i.saturating_add(1))))
                .unwrap_or((name,1));
            (first..).map(|i| {
                let suffix=format!(".{i:03}");
                format!("{}{}",&base[..base.floor_char_boundary(63-suffix.len())],suffix)
            }).find(|candidate|!exists(candidate))
        }
        fn append_domain(dst: &mut Vec<DomainAttr>, src: Vec<DomainAttr>, old: usize, added: usize) {
            for mut layer in src {
                let default = AttrElem::layer_default(layer.data_type);
                if let Some(out) = dst.iter_mut().find(|a| a.name == layer.name && a.data_type == layer.data_type) {
                    out.values.resize(old, default);
                    out.values.extend(layer.values);
                } else {
                    if let Some(name)=rename_conflict(&layer.name,|name|dst.iter().any(|a|a.name==name)) {
                        layer.name=name;
                        layer.values.clear();
                    } else if old != 0 {
                        layer.values=std::iter::repeat_n(default,old).chain(layer.values).collect();
                    }
                    dst.push(layer);
                }
            }
            for layer in dst {
                layer.values.resize(old + added, AttrElem::layer_default(layer.data_type));
            }
        }
        append_domain(&mut self.point_attrs, std::mem::take(&mut src.point_attrs), points, more_points.len());
        append_domain(&mut self.face_attrs, std::mem::take(&mut src.face_attrs), faces.len(), more_faces.len());
        for mut layer in src.edge_attrs.drain(..) {
            let mut values=std::mem::take(&mut layer.values);
            let out=if let Some(index)=self.edge_attrs.iter().position(|a|a.name==layer.name && a.data_type==layer.data_type) {
                &mut self.edge_attrs[index]
            } else {
                if let Some(name)=rename_conflict(&layer.name,|name|self.edge_attrs.iter().any(|a|a.name==name)) {
                    layer.name=name;
                    values.clear();
                }
                self.edge_attrs.push(layer);
                self.edge_attrs.last_mut().unwrap()
            };
            out.values.extend(values.into_iter().map(|([a,b],value)|([a+points,b+points],value)));
        }
        for mut layer in src.corner_attrs.drain(..) {
            let mut values=std::mem::take(&mut layer.values);
            let out=if let Some(index)=self.corner_attrs.iter().position(|a|a.name==layer.name && a.data_type==layer.data_type) {
                &mut self.corner_attrs[index]
            } else {
                if let Some(name)=rename_conflict(&layer.name,|name|self.corner_attrs.iter().any(|a|a.name==name)) {
                    layer.name=name;
                    values.clear();
                }
                self.corner_attrs.push(layer);
                self.corner_attrs.last_mut().unwrap()
            };
            out.values.resize_with(faces.len(), Vec::new);
            out.values.extend(values);
        }
        for layer in &mut self.corner_attrs {
            layer.values.resize_with(faces.len()+more_faces.len(), Vec::new);
            for (row, face) in layer.values.iter_mut().zip(faces.iter().chain(more_faces)) {
                row.resize(face.corners.len(), layer.default);
            }
        }
        if !self.vertex_weights.is_empty() || !src.vertex_weights.is_empty() {
            if self.vertex_group_names.is_empty() {
                self.vertex_group_names = std::mem::take(&mut src.vertex_group_names);
            }
            self.vertex_weights.resize_with(points, Vec::new);
            self.vertex_weights.append(&mut src.vertex_weights);
            self.vertex_weights.resize_with(points + more_points.len(), Vec::new);
        }
        // A populated BMesh only imports into its existing shape-key slots.
        for (i, layer) in self.shape_keys.iter_mut().enumerate() {
            layer.deltas.resize(points, Vec3::ZERO);
            if let Some(other) = src.shape_keys.get_mut(i) {
                layer.deltas.append(&mut other.deltas);
            }
            layer.deltas.resize(points + more_points.len(), Vec3::ZERO);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.vertex_group_names.is_empty()
            && self.vertex_weights.is_empty()
            && self.shape_keys.is_empty()
            && self.point_attrs.is_empty()
            && self.edge_attrs.is_empty()
            && self.face_attrs.is_empty()
            && self.corner_attrs.is_empty()
    }

    pub fn push_vert_default(&mut self) {
        if !self.vertex_weights.is_empty() || !self.vertex_group_names.is_empty() {
            self.vertex_weights.push(Vec::new());
        }
        for sk in &mut self.shape_keys {
            sk.deltas.push(Vec3::ZERO);
        }
        for attr in &mut self.point_attrs {
            let z = attr
                .values
                .first()
                .copied()
                .map(AttrElem::zero_like)
                .unwrap_or(AttrElem::Float(0.0));
            attr.values.push(z);
        }
    }

    pub fn push_vert_copy(&mut self, src: usize) {
        if !self.vertex_weights.is_empty() || !self.vertex_group_names.is_empty() {
            let row = self.vertex_weights.get(src).cloned().unwrap_or_default();
            self.vertex_weights.push(row);
        }
        for sk in &mut self.shape_keys {
            let d = sk.deltas.get(src).copied().unwrap_or(Vec3::ZERO);
            sk.deltas.push(d);
        }
        for attr in &mut self.point_attrs {
            let v = attr
                .values
                .get(src)
                .copied()
                .unwrap_or(AttrElem::Float(0.0));
            attr.values.push(v);
        }
    }

    pub fn push_vert_lerp(&mut self, a: usize, b: usize, t: f32) {
        self.push_vert_interpolated(a, b, t, false);
    }

    pub(super) fn push_vert_interpolated(&mut self, a: usize, b: usize, t: f32, split: bool) {
        if !self.vertex_weights.is_empty() || !self.vertex_group_names.is_empty() {
            let sources = [(a, 1.0 - t), (b, t)];
            let row = if split {
                bmesh_blend_weights(sources.iter().filter_map(|&(v,w)| Some((self.vertex_weights.get(v)?.as_slice(),w))))
            } else {
                blend_weights(&sources, &self.vertex_weights)
            };
            self.vertex_weights.push(row);
        }
        for sk in &mut self.shape_keys {
            let da = sk.deltas.get(a).copied().unwrap_or(Vec3::ZERO);
            let db = sk.deltas.get(b).copied().unwrap_or(Vec3::ZERO);
            sk.deltas.push(da.lerp(db, t));
        }
        for attr in &mut self.point_attrs {
            let is_normal = attr.name == "custom_normal";
            let va = attr.values.get(a).copied().unwrap_or(AttrElem::Float(0.0));
            let vb = attr.values.get(b).copied().unwrap_or(va);
            let v = if split { AttrElem::edge_cut(va,vb,t,va) } else { AttrElem::lerp(va,vb,t,is_normal) };
            attr.values.push(v);
        }
    }

    pub(super) fn push_interp_vert(
        &mut self, sources: &[(usize,f32)], positions: &[Vec3], position: Vec3, target: Option<usize>,
    ) {
        if !self.vertex_weights.is_empty() || !self.vertex_group_names.is_empty() {
            let row = bmesh_blend_weights(sources.iter().filter_map(|&(v,w)| Some((self.vertex_weights.get(v)?.as_slice(),w))));
            self.vertex_weights.push(row);
        }
        for layer in &mut self.shape_keys {
            let delta = if layer.is_basis { Vec3::ZERO } else {
                sources.iter().map(|&(i,w)| {
                    (positions[i] + layer.deltas.get(i).copied().unwrap_or_default()) * w
                }).sum::<Vec3>() - position
            };
            layer.deltas.push(delta);
        }
        for layer in &mut self.point_attrs {
            let default = AttrElem::layer_default(layer.data_type);
            let start = target.and_then(|i| layer.values.get(i).copied()).unwrap_or(default);
            // A region may move a surviving point. Its row identity is not
            // a user attribute and must not follow the interpolation.
            let value = if layer.name == ROW_TRACE { start } else {
                start.bmesh_interp(sources.iter().map(|&(i,w)| {
                    (layer.values.get(i).copied().unwrap_or(default),w)
                }))
            };
            layer.values.push(value);
        }
    }

    pub fn push_vert_bary(&mut self, sources: &[(usize, f32)]) {
        if sources.is_empty() {
            self.push_vert_default();
            return;
        }
        if !self.vertex_weights.is_empty() || !self.vertex_group_names.is_empty() {
            let row = blend_weights(sources, &self.vertex_weights);
            self.vertex_weights.push(row);
        }
        let wsum: f32 = sources.iter().map(|&(_, w)| w).sum();
        let inv = if wsum > 1e-12 { 1.0 / wsum } else { 0.0 };
        for sk in &mut self.shape_keys {
            let mut acc = Vec3::ZERO;
            for &(v, w) in sources {
                acc += sk.deltas.get(v).copied().unwrap_or(Vec3::ZERO) * w;
            }
            sk.deltas.push(acc * inv);
        }
        for attr in &mut self.point_attrs {
            let is_normal = attr.name == "custom_normal";
            let items: Vec<(AttrElem, f32)> = sources
                .iter()
                .filter_map(|&(v, w)| attr.values.get(v).copied().map(|el| (el, w)))
                .collect();
            let val = AttrElem::bary(&items, is_normal).unwrap_or(AttrElem::Float(0.0));
            attr.values.push(val);
        }
    }

    pub(super) fn blend_vert_into(&mut self, target: usize, sources: &[(usize, f32)]) {
        self.push_vert_bary(sources);
        if let Some(row) = self.vertex_weights.pop() {
            self.vertex_weights[target] = row;
        }
        for layer in &mut self.shape_keys {
            let value = layer.deltas.pop().unwrap();
            layer.deltas[target] = value;
        }
        for layer in &mut self.point_attrs {
            let value = layer.values.pop().unwrap();
            if layer.name != ROW_TRACE { layer.values[target] = value; }
        }
    }

    pub fn compact_verts(&mut self, keep: &[bool]) {
        if !self.vertex_weights.is_empty() {
            let limit = self.vertex_weights.len().min(keep.len());
            let mut n = 0;
            for (i, &k) in keep.iter().enumerate().take(limit) {
                if k {
                    self.vertex_weights.swap(n, i);
                    n += 1;
                }
            }
            self.vertex_weights.truncate(n);
        }
        for sk in &mut self.shape_keys {
            let mut n = 0;
            for i in 0..sk.deltas.len().min(keep.len()) {
                if keep[i] {
                    sk.deltas[n] = sk.deltas[i];
                    n += 1;
                }
            }
            sk.deltas.truncate(n);
        }
        for attr in &mut self.point_attrs {
            let mut n = 0;
            for i in 0..attr.values.len().min(keep.len()) {
                if keep[i] {
                    attr.values[n] = attr.values[i];
                    n += 1;
                }
            }
            attr.values.truncate(n);
        }
    }

    pub fn remap_edges(&mut self, map: &[usize]) {
        for attr in &mut self.edge_attrs {
            let old = std::mem::take(&mut attr.values);
            let trace = attr.name == ROW_TRACE;
            for ([a, b], v) in old {
                let na = map[a];
                let nb = map[b];
                if na != nb && na != usize::MAX && nb != usize::MAX {
                    let slot = attr.values.entry([na.min(nb), na.max(nb)]).or_insert(v);
                    // Merged edges keep the first of them in the edge list.
                    if trace && let (AttrElem::Int(held), AttrElem::Int(row)) = (slot, v) {
                        *held = (*held).min(row);
                    }
                }
            }
        }
    }

    pub fn propagate_edge_split(&mut self, orig: Edge, chain: &[usize]) {
        for attr in &mut self.edge_attrs {
            if let Some(&val) = attr.values.get(&orig) {
                for pair in chain.windows(2) {
                    let k = [pair[0].min(pair[1]), pair[0].max(pair[1])];
                    attr.values.insert(k, val);
                }
            }
        }
    }

    pub fn offset_untransformed_shape_keys(&mut self, vertex: usize, base_offset: Vec3) {
        for key in &mut self.shape_keys {
            if !key.is_basis { key.deltas[vertex] += base_offset; }
        }
    }

    pub(super) fn clear_skin_roots(&mut self, verts: impl Iterator<Item = usize>) {
        if let Some(skin) = self.point_attrs.iter_mut().find(|a| a.name == "skin_modifier_root") {
            for v in verts { skin.values[v] = AttrElem::Bool(false); }
        }
    }

    pub fn transform_linear(&mut self, ids: &std::collections::BTreeSet<usize>, rot: Quat, scale: Vec3) {
        for sk in &mut self.shape_keys {
            if sk.is_basis {
                continue;
            }
            for &i in ids {
                if let Some(d) = sk.deltas.get_mut(i) {
                    *d = rot * (*d * scale);
                }
            }
        }
        let inv_scale = Vec3::new(
            if scale.x.abs() > 1e-8 { 1.0 / scale.x } else { 1.0 },
            if scale.y.abs() > 1e-8 { 1.0 / scale.y } else { 1.0 },
            if scale.z.abs() > 1e-8 { 1.0 / scale.z } else { 1.0 },
        );
        for attr in &mut self.point_attrs {
            if attr.name == "custom_normal" {
                for &i in ids {
                    if let Some(AttrElem::Float3(n)) = attr.values.get_mut(i) {
                        let v = (rot * (Vec3::from_array(*n) * inv_scale)).normalize_or_zero();
                        *n = v.to_array();
                    }
                }
            }
        }
    }

    pub fn capture_face(&self, fi: usize) -> Vec<AttrElem> {
        self.face_attrs
            .iter()
            .map(|a| {
                a.values
                    .get(fi)
                    .copied()
                    .unwrap_or(AttrElem::Float(0.0))
            })
            .collect()
    }

    pub fn default_face(&self) -> Vec<AttrElem> {
        self.face_attrs
            .iter()
            .map(|a| {
                if a.name == ROW_TRACE {
                    return AttrElem::Int(-1);
                }
                a.values
                    .first()
                    .copied()
                    .map(AttrElem::zero_like)
                    .unwrap_or(AttrElem::Float(0.0))
            })
            .collect()
    }

    pub fn capture_face_corners(&self, fi: usize, len: usize) -> Vec<Vec<AttrElem>> {
        if self.corner_attrs.is_empty() {
            return vec![Vec::new(); len];
        }
        (0..len)
            .map(|ci| {
                self.corner_attrs
                    .iter()
                    .map(|a| {
                        a.values
                            .get(fi)
                            .and_then(|row| row.get(ci))
                            .copied()
                            .unwrap_or(a.default)
                    })
                    .collect()
            })
            .collect()
    }

    pub fn default_corner(&self) -> Vec<AttrElem> {
        self.corner_attrs.iter().map(|a| a.default).collect()
    }

    pub fn lerp_corner(&self, a: &[AttrElem], b: &[AttrElem], t: f32) -> Vec<AttrElem> {
        self.corner_attrs
            .iter()
            .enumerate()
            .map(|(k, layer)| {
                let va = a.get(k).copied().unwrap_or(layer.default);
                let vb = b.get(k).copied().unwrap_or(va);
                AttrElem::lerp(va, vb, t, layer.name == "custom_normal")
            })
            .collect()
    }

    pub(super) fn edge_cut_corner(&self, near: &[AttrElem], far: &[AttrElem], t: f32, forward: bool) -> Vec<AttrElem> {
        self.corner_attrs.iter().enumerate().map(|(i, layer)| {
            let a = near.get(i).copied().unwrap_or(layer.default);
            let b = far.get(i).copied().unwrap_or(a);
            AttrElem::edge_cut(a,b,t,if forward {a} else {b})
        }).collect()
    }

    pub fn bary_corner(&self, items: &[(&[AttrElem], f32)]) -> Vec<AttrElem> {
        self.corner_attrs
            .iter()
            .enumerate()
            .map(|(k, layer)| {
                let pairs: Vec<(AttrElem, f32)> = items
                    .iter()
                    .map(|&(row, w)| (row.get(k).copied().unwrap_or(layer.default), w))
                    .collect();
                AttrElem::bary(&pairs, layer.name == "custom_normal").unwrap_or(layer.default)
            })
            .collect()
    }

    pub fn tangent_corner(
        &self,
        b: &[AttrElem],
        a: &[AttrElem],
        d: &[AttrElem],
        w1: f32,
        w2: f32,
    ) -> Vec<AttrElem> {
        self.corner_attrs
            .iter()
            .enumerate()
            .map(|(k, layer)| {
                let vb = b.get(k).copied().unwrap_or(layer.default);
                let va = a.get(k).copied().unwrap_or(vb);
                let vd = d.get(k).copied().unwrap_or(vb);
                AttrElem::tangent_step(vb, va, vd, w1, w2, layer.name == "custom_normal")
            })
            .collect()
    }

    pub fn clear_faces(&mut self) {
        for attr in &mut self.face_attrs {
            attr.values.clear();
        }
        for attr in &mut self.corner_attrs {
            attr.values.clear();
        }
    }

    pub fn push_face(&mut self, face_vals: &[AttrElem], corner_vals: &[Vec<AttrElem>]) {
        self.push_face_rows(face_vals, corner_vals.iter().map(Vec::as_slice));
    }

    pub(super) fn push_face_rows<'a>(
        &mut self,
        face_vals: &[AttrElem],
        corner_vals: impl Iterator<Item = &'a [AttrElem]> + Clone,
    ) {
        for (k, attr) in self.face_attrs.iter_mut().enumerate() {
            let v = face_vals
                .get(k)
                .copied()
                .unwrap_or(AttrElem::Float(0.0));
            attr.values.push(v);
        }
        for (k, attr) in self.corner_attrs.iter_mut().enumerate() {
            let row: Vec<AttrElem> = corner_vals
                .clone()
                .map(|c| c.get(k).copied().unwrap_or(attr.default))
                .collect();
            attr.values.push(row);
        }
    }

    pub fn reverse_face_corners(&mut self, fi: usize) {
        for attr in &mut self.corner_attrs {
            if let Some(row) = attr.values.get_mut(fi) {
                row.reverse();
            }
        }
    }
}
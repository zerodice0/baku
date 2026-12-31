//! Geometry Nodes interpreter for mesh graphs that carry attributes.
//!
//! Sockets are evaluated lazily from the group output, descending through
//! nested node groups. Geometry is a `Geo`; fields are expression trees
//! evaluated on a mesh domain with Blender's implicit conversions and
//! attribute domain interpolation. Any node, socket type or option outside
//! the ported set is an error, so the caller keeps its fallback.

use super::charge;
use super::gn_drivers::{self, ModifierInputs};
use super::mesh_nodes::{self, Data, Domain, Geo, Kind, Storage, SurfaceTree};
use super::mesh_subdiv;
use simzone_components::{Component, select_component};
use anyhow::{Context, Result, bail, ensure};
use ba_blend::{
    Blend,
    material::{Link, Node, NodeTree, Socket, SocketValue},
    mesh::{AttributeValues, Mesh as BlendMesh},
    scene::Object,
};
use ba_scene_graph::MeshArray;
use glam::{Mat4, Quat, Vec3};

#[path = "gn_curves.rs"]
mod gn_curves;
#[path = "gn_math.rs"]
pub(crate) mod gn_math;
#[path = "gn_elements.rs"]
mod gn_elements;
#[path = "gn_queries.rs"]
mod gn_queries;
#[path = "gn_strings.rs"]
pub(in crate::blend_bridge) mod gn_strings;
#[path = "gn_pixels.rs"]
pub(crate) mod gn_pixels;
#[path = "gn_curve_nodes.rs"]
mod gn_curve_nodes;
#[path = "gn_fill.rs"]
mod gn_fill;
#[path = "gn_field_ops.rs"]
pub(super) mod gn_field_ops;
#[path = "gn_primitives.rs"]
mod gn_primitives;
#[path = "gn_topology.rs"]
pub(in crate::blend_bridge) mod gn_topology;
#[path = "gn_textures.rs"]
pub(crate) mod gn_textures;
#[path = "gn_texture_nodes.rs"]
pub(crate) mod gn_texture_nodes;
#[path = "gn_element_ops.rs"]
mod gn_element_ops;
#[path = "gn_normals.rs"]
pub(super) mod gn_normals;
#[path = "gn_interpolate.rs"]
mod gn_interpolate;
#[path = "gn_image.rs"]
mod gn_image;
#[path = "gn_sound.rs"]
mod gn_sound;
#[path = "gn_uv_sample.rs"]
mod gn_uv_sample;
#[path = "gn_uv.rs"]
mod gn_uv;
#[path = "gn_surface_curves.rs"]
pub(super) mod gn_surface_curves;
#[cfg(test)]
#[path = "gn_parity_tests.rs"]
mod gn_parity_tests;
#[path = "gn_volume.rs"]
pub(super) mod gn_volume;
#[path = "gn_volume_nodes.rs"]
mod gn_volume_nodes;
#[path = "gn_poisson.rs"]
mod gn_poisson;
#[path = "gn_grid_ops.rs"]
mod gn_grid_ops;
#[path = "gn_volume_codec.rs"]
pub(super) mod gn_volume_codec;
#[path = "simzone.rs"]
pub(crate) mod simzone;
#[path = "simzone_components.rs"]
mod simzone_components;
#[path = "simzone_foreach.rs"]
mod simzone_foreach;
#[path = "simzone_values.rs"]
mod simzone_values;
#[path = "gn_closure.rs"]
mod gn_closure;
#[path = "gn_list.rs"]
mod gn_list;
#[path = "gn_import_obj.rs"]
mod gn_import_obj;
#[path = "gn_import_points.rs"]
mod gn_import_points;
#[path = "gn_viewer.rs"]
pub(in crate::blend_bridge) mod gn_viewer;
#[path = "simzone_realize.rs"]
mod simzone_realize;
#[path = "simzone_splines.rs"]
mod simzone_splines;
pub(super) use simzone_splines::default_spline_attr;
#[path = "simzone_layers.rs"]
mod simzone_layers;
pub(super) use simzone_layers::Layers;
#[path = "grease_nodes.rs"]
pub(crate) mod grease_nodes;
#[path = "grease_node_modifiers.rs"]
mod grease_node_modifiers;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

const NODE_DO_OUTPUT: i32 = 1 << 6;
const NODE_MUTED: i32 = 512;
const SOCK_UNAVAIL: i32 = 8;
const LINK_VALID: i32 = 1 << 1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Scalar {
    Bool(bool),
    Int(i32),
    Float(f32),
    Vector([f32; 3]),
}

#[derive(Debug)]
pub(super) struct PointTreeNode {
    point: [f32; 3],
    index: i32,
    axis: u8,
    left: u32,
    right: u32,
}

pub(super) struct PointTree {
    nodes: Vec<PointTreeNode>,
    root: u32,
}

impl PointTree {
    pub(super) fn build(points: &[[f32; 3]]) -> Option<Self> {
        let mut items: Vec<(i32, [f32; 3])> = points
            .iter()
            .enumerate()
            .filter(|(_, p)| p.iter().all(|v| v.is_finite()))
            .map(|(i, &p)| (i as i32, p))
            .collect();
        if items.is_empty() {
            return None;
        }
        let mut nodes = Vec::with_capacity(items.len());
        fn rec(items: &mut [(i32, [f32; 3])], nodes: &mut Vec<PointTreeNode>) -> u32 {
            if items.is_empty() {
                return u32::MAX;
            }
            let mut lo = [f32::INFINITY; 3];
            let mut hi = [f32::NEG_INFINITY; 3];
            for &(_, p) in items.iter() {
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
            let ext = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
            let axis = if ext[0] >= ext[1] && ext[0] >= ext[2] {
                0
            } else if ext[1] >= ext[2] {
                1
            } else {
                2
            };
            let mid = items.len() / 2;
            items.select_nth_unstable_by(mid, |a, b| {
                a.1[axis].total_cmp(&b.1[axis]).then_with(|| a.0.cmp(&b.0))
            });
            let (index, point) = items[mid];
            let slot = nodes.len() as u32;
            nodes.push(PointTreeNode {
                point,
                index,
                axis: axis as u8,
                left: u32::MAX,
                right: u32::MAX,
            });
            let (left_slice, rest) = items.split_at_mut(mid);
            let right_slice = &mut rest[1..];
            let left = rec(left_slice, nodes);
            let right = rec(right_slice, nodes);
            nodes[slot as usize].left = left;
            nodes[slot as usize].right = right;
            slot
        }
        let root = rec(&mut items, &mut nodes);
        Some(Self { nodes, root })
    }

    fn nearest(&self, query: [f32; 3]) -> i32 {
        fn search(nodes: &[PointTreeNode], u: u32, q: [f32; 3], best: &mut (f32, i32)) {
            if u == u32::MAX {
                return;
            }
            let nd = &nodes[u as usize];
            let dx = q[0] - nd.point[0];
            let dy = q[1] - nd.point[1];
            let dz = q[2] - nd.point[2];
            let d2 = dx * dx + dy * dy + dz * dz;
            if d2 < best.0 || (d2 == best.0 && nd.index < best.1) {
                *best = (d2, nd.index);
            }
            let axis = nd.axis as usize;
            let diff = q[axis] - nd.point[axis];
            let (first, second) = if diff <= 0.0 {
                (nd.left, nd.right)
            } else {
                (nd.right, nd.left)
            };
            search(nodes, first, q, best);
            if diff * diff <= best.0 {
                search(nodes, second, q, best);
            }
        }
        let mut best = (f32::INFINITY, i32::MAX);
        search(&self.nodes, self.root, query, &mut best);
        if best.1 == i32::MAX { 0 } else { best.1 }
    }

    pub(super) fn for_each_in_radius(&self, query: [f32; 3], radius_sq: f32, mut visit: impl FnMut(usize)) {
        fn search(nodes: &[PointTreeNode], u: u32, q: [f32; 3], radius_sq: f32, visit: &mut impl FnMut(usize)) {
            if u == u32::MAX {
                return;
            }
            let node = &nodes[u as usize];
            let [dx, dy, dz] = std::array::from_fn(|i| q[i] - node.point[i]);
            if dx * dx + dy * dy + dz * dz <= radius_sq {
                visit(node.index as usize);
            }
            let delta = [dx, dy, dz][node.axis as usize];
            let (near, far) = if delta <= 0.0 { (node.left, node.right) } else { (node.right, node.left) };
            search(nodes, near, q, radius_sq, visit);
            if delta * delta <= radius_sq {
                search(nodes, far, q, radius_sq, visit);
            }
        }
        if query.iter().all(|v| v.is_finite()) {
            search(&self.nodes, self.root, query, radius_sq, &mut visit);
        }
    }
}

pub(super) enum Field {
    Const(Scalar),
    Position,
    Normal,
    LegacyNormal,
    TrueNormal,
    Index,
    Attribute(String, Kind),
    AttributeExists(String),
    FloatCurve(Rc<ba_blend::hair::curve::Curve>, Rc<Field>, Rc<Field>),
    ColorRamp(Rc<super::super::ramp::Evaluator>, Rc<Field>, bool),
    Color(Rc<Field>, Rc<Field>),
    Convert(Kind, Rc<Field>),
    FloatToInt(fn(f32) -> f32, Rc<Field>),
    Math(i32, bool, Vec<Rc<Field>>),
    VectorMath(i32, Vec<Rc<Field>>),
    Separate(usize, Rc<Field>),
    Combine([Rc<Field>; 3]),
    Compare {
        int: bool,
        op: i32,
        args: [Rc<Field>; 3],
    },
    BoolMath(i32, Rc<Field>, Rc<Field>),
    MapRange {
        interpolation: i32,
        clamp: bool,
        args: [Rc<Field>; 6],
    },
    Clamp(bool, [Rc<Field>; 3]),
    /// Sample Index: values of another geometry's domain, read at an index.
    SampleIndex {
        values: Rc<Data>,
        index: Rc<Field>,
        clamp: bool,
    },
    RotateVector(Quat, Rc<Field>),
    MixRotation { factor: Rc<Field>, a: Rc<Field>, b: Rc<Field>, clamp: bool },
    Mix {
        kind: Kind,
        factor: Rc<Field>,
        a: Rc<Field>,
        b: Rc<Field>,
        clamp_factor: bool,
        clamp_result: bool,
    },
    Proximity {
        tree: Option<Rc<SurfaceTree>>,
        position: Rc<Field>,
        output: ProximityOutput,
    },
    SampleNearest {
        tree: Option<Rc<PointTree>>,
        position: Rc<Field>,
    },
    SampleSurface {
        tree: Rc<SurfaceTree>,
        corners: Option<Rc<Vec<[usize; 3]>>>,
        output: SurfaceOutput,
        position: Rc<Field>,
        ray: Option<(Rc<Field>, Rc<Field>)>,
        groups: Option<Rc<SurfaceGroups>>,
    },
    IdOrIndex,
    Builtin(gn_field_ops::Builtin),
    Curve(gn_curve_nodes::CurveField),
    Texture(gn_texture_nodes::Texture),
    DomainField {
        domain: Option<Domain>,
        /// The domain is the curve domain, which only curves have.
        curves: bool,
        value: Rc<Field>,
        op: gn_field_ops::DomainOp,
    },
    Matrix(gn_field_ops::MatrixField),
    TransformVector(Rc<Field>, bool, Rc<Field>),
    RotationMap(gn_field_ops::RotationMap, Rc<Field>),
    MaskedRotation { angles: Rc<Field>, valid: Rc<Field> },
    SampleGrid(Option<Rc<gn_volume::FloatGrid>>, i32, Rc<Field>),
    SampleGridIndex(Option<Rc<gn_volume::FloatGrid>>, [Rc<Field>; 3]),
    VectorRotate {
        center: Rc<Field>,
        vector: Rc<Field>,
        rotation: gn_field_ops::VectorRotation,
        invert: bool,
    },
    RandomValue {
        kind: Kind,
        min: Rc<Field>,
        max: Rc<Field>,
        id: Rc<Field>,
        seed: Rc<Field>,
    },
    Noise {
        dimensions: usize,
        noise_type: i32,
        normalize: bool,
        color: bool,
        vector: Rc<Field>,
        w: Rc<Field>,
        scale: Rc<Field>,
        detail: Rc<Field>,
        roughness: Rc<Field>,
        lacunarity: Rc<Field>,
        offset: Rc<Field>,
        gain: Rc<Field>,
        distortion: Rc<Field>,
    },
    Switch {
        kind: Kind,
        condition: Rc<Field>,
        if_false: Rc<Field>,
        if_true: Rc<Field>,
    },
    IndexSwitch {
        kind: Kind,
        index: Rc<Field>,
        items: Vec<Rc<Field>>,
    },
    Blur {
        kind: Kind,
        value: Rc<Field>,
        weight: Rc<Field>,
        iterations: i32,
    },
    UV(gn_uv::UVField),
    /// A function of the evaluated geometry and domain.
    Query {
        kind: Kind,
        args: Vec<Rc<Field>>,
        op: gn_queries::QueryOp,
    },
    /// A row-wise function of other columns.
    Map {
        kind: Kind,
        args: Vec<Rc<Field>>,
        op: gn_math::MapOp,
    },
}

#[derive(Clone, Copy)]
pub(super) enum ProximityOutput { Position, Distance, Valid }

pub(super) struct SurfaceGroups {
    /// Per target Group ID: its tree and the full-tree index of each triangle.
    trees: std::collections::BTreeMap<i32, (SurfaceTree, Vec<u32>)>,
    sample: Rc<Field>,
}

pub(super) enum SurfaceOutput {
    Attribute(Rc<Data>, bool),
    Position, Normal, Distance, Valid,
}

impl Field {
    pub(super) fn kind(&self) -> Kind {
        match self {
            Field::Const(Scalar::Bool(_)) | Field::Compare { .. } | Field::BoolMath(..) | Field::AttributeExists(_) => {
                Kind::Bool
            }
            Field::Const(Scalar::Int(_)) | Field::Index | Field::FloatToInt(..) => Kind::Int,
            Field::Const(Scalar::Float(_))
            | Field::Math(..)
            | Field::Separate(..)
            | Field::MapRange { .. }
            | Field::Clamp(..) | Field::FloatCurve(..) => Kind::Float,
            Field::Const(Scalar::Vector(_))
            | Field::Position
            | Field::Normal
            | Field::LegacyNormal
            | Field::TrueNormal
            | Field::Combine(_) | Field::Color(..) | Field::UV(_) => Kind::Vector,
            Field::Attribute(_, kind) | Field::Convert(kind, _) => *kind,
            Field::SampleIndex { values, .. } => values.kind(),
            Field::RotateVector(_, _) => Kind::Vector,
            Field::Mix { kind, .. } => *kind,
            Field::MixRotation { .. } => Kind::Vector,
            Field::ColorRamp(_, _, alpha) => if *alpha {Kind::Float}else{Kind::Vector},
            Field::SampleNearest { .. } => Kind::Int,
            Field::SampleSurface { output, .. } => match output {
                SurfaceOutput::Attribute(data, _) => data.kind(),
                SurfaceOutput::Position | SurfaceOutput::Normal => Kind::Vector,
                SurfaceOutput::Distance => Kind::Float,
                SurfaceOutput::Valid => Kind::Bool,
            },
            Field::Proximity { output, .. } => match output {
                ProximityOutput::Position => Kind::Vector,
                ProximityOutput::Distance => Kind::Float,
                ProximityOutput::Valid => Kind::Bool,
            },
            Field::IdOrIndex => Kind::Int,
            Field::Builtin(builtin) => builtin.kind(),
            Field::Curve(op) => op.kind(),
            Field::Texture(texture) => texture.kind(),
            Field::DomainField { value, .. } => value.kind(),
            Field::TransformVector(..) | Field::RotationMap(..) | Field::MaskedRotation { .. } | Field::VectorRotate { .. } => Kind::Vector,
            Field::Matrix(op) => op.kind(),
            Field::SampleGrid(..) | Field::SampleGridIndex(..) => Kind::Float,
            Field::RandomValue { kind, .. } => *kind,
            Field::Noise { color, .. } => if *color { Kind::Vector } else { Kind::Float },
            Field::Switch { kind, .. } => *kind,
            Field::IndexSwitch { kind, .. } => *kind,
            Field::Blur { kind, .. } | Field::Map { kind, .. } | Field::Query { kind, .. } => *kind,
            Field::VectorMath(op, _) => {
                if matches!(op, 7..=9) {
                    Kind::Float
                } else {
                    Kind::Vector
                }
            }
        }
    }

    fn children(&self) -> Vec<&Rc<Field>> {
        match self {
            Field::Const(_)
            | Field::Position
            | Field::Normal
            | Field::LegacyNormal
            | Field::TrueNormal
            | Field::Index
            | Field::Attribute(..) | Field::AttributeExists(_) => Vec::new(),
            Field::Convert(_, a) | Field::Separate(_, a) | Field::FloatToInt(_, a) => vec![a],
            Field::Color(rgb,alpha)=>vec![rgb,alpha],
            Field::Math(_, _, args) | Field::VectorMath(_, args) => args.iter().collect(),
            Field::Combine(args) | Field::Compare { args, .. } | Field::Clamp(_, args) => {
                args.iter().collect()
            }
            Field::BoolMath(_, a, b) => vec![a, b],
            Field::MapRange { args, .. } => args.iter().collect(),
            Field::SampleIndex { index, .. } => vec![index],
            Field::RotateVector(_, v) => vec![v],
            Field::Mix { factor, a, b, .. } => vec![factor, a, b],
            Field::MixRotation { factor, a, b, .. } => vec![factor, a, b],
            Field::FloatCurve(_, factor, value) => vec![factor, value],
            Field::ColorRamp(_, value, _) => vec![value],
            Field::Proximity { position, .. } => vec![position],
            Field::SampleNearest { position, .. } => vec![position],
            Field::SampleSurface { position, ray, groups, .. } => match (ray, groups) {
                (Some((dir, length)), _) => vec![position, dir, length],
                (None, Some(groups)) => vec![position, &groups.sample],
                (None, None) => vec![position],
            },
            Field::IdOrIndex | Field::Builtin(_) => Vec::new(),
            Field::Curve(op) => op.children(),
            Field::UV(uv) => uv.children(),
            Field::Map { args, .. } | Field::Query { args, .. } => args.iter().collect(),
            Field::Texture(texture) => texture.children(),
            Field::DomainField { value, op, .. } => op.children(value),
            Field::Matrix(op) => op.children(),
            Field::TransformVector(matrix, _, vector) => vec![matrix, vector],
            Field::RotationMap(_, vector) => vec![vector],
            Field::MaskedRotation { angles, valid } => vec![angles, valid],
            Field::SampleGrid(_, _, position) => vec![position],
            Field::SampleGridIndex(_, coords) => coords.iter().collect(),
            Field::VectorRotate { center, vector, rotation, .. } => {
                let mut children = vec![center, vector];
                rotation.children(&mut children);
                children
            }
            Field::RandomValue {
                min, max, id, seed, ..
            } => vec![min, max, id, seed],
            Field::Noise {
                dimensions, noise_type, vector, w, scale, detail, roughness, lacunarity, offset, gain, distortion,
                ..
            } => {
                let mut out = vec![scale,detail,roughness,lacunarity,distortion];
                if *dimensions != 1 { out.push(vector); }
                if matches!(*dimensions,1|4) { out.push(w); }
                if (2..=4).contains(noise_type) { out.push(offset); }
                if matches!(*noise_type,2|3) { out.push(gain); }
                out
            }
            Field::Switch {
                condition,
                if_false,
                if_true,
                ..
            } => vec![condition, if_false, if_true],
            Field::IndexSwitch { index, items, .. } => {
                let mut out = vec![index];
                out.extend(items.iter());
                out
            }
            Field::Blur { value, weight, .. } => vec![value, weight],
        }
    }
}

fn rotate_vector(q: Quat, v: [f32; 3]) -> [f32; 3] {
    let s_w = -q.x * v[0] - q.y * v[1] - q.z * v[2];
    let s_x = q.w * v[0] + q.y * v[2] - q.z * v[1];
    let s_y = q.w * v[1] + q.z * v[0] - q.x * v[2];
    let s_z = q.w * v[2] + q.x * v[1] - q.y * v[0];
    [
        s_w * -q.x + s_x * q.w - s_y * q.z + s_z * q.y,
        s_w * -q.y + s_y * q.w - s_z * q.x + s_x * q.z,
        s_w * -q.z + s_z * q.w - s_x * q.y + s_y * q.x,
    ]
}

fn surface_attribute(data: &Data, corners: &[[usize; 3]], hits: &[Option<mesh_nodes::ClosestPoint>], nearest: Option<&SurfaceTree>) -> Data {
    let sample = |i: usize| {
        let hit=hits[i].as_ref()?;
        let mut weights=hit.bary;
        if let Some(tree)=nearest {
            weights=[0.0;3];
            weights[tree.nearest_corner(hit)]=1.0;
        }
        Some((corners[hit.tri],weights))
    };
    macro_rules! mix {
        ($variant:ident,$values:ident,$zero:expr,$blend:expr) => {
            Data::$variant((0..hits.len()).map(|i|sample(i).map_or($zero,|(indices,w)|{
                let [a,b,c]=indices.map(|j|$values[j]);
                ($blend)(a,b,c,w)
            })).collect())
        };
    }
    let weighted=|a:f32,b:f32,c:f32,w:[f32;3]|a*w[0]+b*w[1]+c*w[2];
    match data {
        Data::Float(v)=>mix!(Float,v,0.0,weighted),
        Data::Vector(v)=>mix!(Vector,v,[0.0;3],|a:[f32;3],b:[f32;3],c:[f32;3],w|std::array::from_fn(|i|weighted(a[i],b[i],c[i],w))),
        Data::Int(v)=>mix!(Int,v,0,|a:i32,b:i32,c:i32,w:[f32;3]|{
            (f64::from(a)*f64::from(w[0])+f64::from(b)*f64::from(w[1])+f64::from(c)*f64::from(w[2])).round() as i32
        }),
        Data::Bool(v)=>mix!(Bool,v,false,|a,b,c,w|weighted(u8::from(a) as f32,u8::from(b) as f32,u8::from(c) as f32,w)>=0.5),
        Data::Matrix(v) => mix!(Matrix, v, Mat4::ZERO, |a,b,c,w:[f32;3]| {
            if nearest.is_some() { [a,b,c][w.iter().position(|&v| v == 1.0).unwrap()] }
            else { mesh_nodes::mix_matrices([a,b,c].into_iter().zip(w)) }
        }),
    }
}

fn safe_divide(a: f32, b: f32) -> f32 {
    if b != 0.0 { a / b } else { 0.0 }
}

fn clamp(value: f32, min: f32, max: f32) -> f32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

/// The Clamp node's Min Max mode, `std::min(std::max(value, min), max)`:
/// the upper bound wins when the bounds are crossed.
fn clamp_min_max(value: f32, min: f32, max: f32) -> f32 {
    let value = if value < min { min } else { value };
    if max < value { max } else { value }
}

fn clamp_range(value: f32, min: f32, max: f32) -> f32 {
    if min > max {
        clamp(value, max, min)
    } else {
        clamp(value, min, max)
    }
}

/// `NOD_math_functions.hh`; `None` for operations that are not ported.
pub(crate) fn math(op: i32, a: f32, b: f32, c: f32) -> Option<f32> {
    Some(match op {
        0 => a + b,
        1 => a - b,
        2 => a * b,
        3 => safe_divide(a, b),
        4 => a.sin(),
        5 => a.cos(),
        6 => a.tan(),
        7 => a.clamp(-1.0, 1.0).asin(),
        8 => a.clamp(-1.0, 1.0).acos(),
        9 => a.atan(),
        10 => {
            if a < 0.0 && b != (b as i32) as f32 {
                0.0
            } else {
                a.powf(b)
            }
        }
        11 => if a > 0.0 && b > 0.0 { safe_divide(a.ln(), b.ln()) } else { 0.0 },
        12 => {
            if b < a {
                b
            } else {
                a
            }
        }
        13 => {
            if a < b {
                b
            } else {
                a
            }
        }
        14 => (a + 0.5).floor(),
        15 => f32::from(u8::from(a < b)),
        16 => f32::from(u8::from(a > b)),
        17 => if b == 0.0 { 0.0 } else { a % b },
        18 => a.abs(),
        19 => a.atan2(b),
        20 => a.floor(),
        21 => a.ceil(),
        22 => a - a.floor(),
        23 => {
            if a > 0.0 {
                a.sqrt()
            } else {
                0.0
            }
        }
        24 => if a > 0.0 { a.sqrt().recip() } else { 0.0 },
        25 => if a > 0.0 { 1.0 } else if a < 0.0 { -1.0 } else { 0.0 },
        26 => a.exp(),
        27 => a.to_radians(),
        28 => a.to_degrees(),
        29 => a.sinh(),
        30 => a.cosh(),
        31 => a.tanh(),
        32 => a.trunc(),
        33 => safe_divide(a, b).floor() * b,
        34 => if b == c { c } else { a - ((a - c) / (b - c)).floor() * (b - c) },
        35 => f32::from(u8::from(a == b || (a - b).abs() <= c.max(f32::EPSILON))),
        36 => a * b + c,
        37 => if b == 0.0 { 0.0 } else {
            let scale = b.abs();
            scale - (a.rem_euclid(2.0 * scale) - scale).abs()
        },
        38 | 39 => {
            let (a, b) = if op == 39 { (-a, -b) } else { (a, b) };
            let h = if c > 0.0 { (c - (a - b).abs()).max(0.0) / c } else { 0.0 };
            let min = a.min(b) - h * h * h * c / 6.0;
            if op == 39 { -min } else { min }
        }
        40 => if b == 0.0 { 0.0 } else { a - (a / b).floor() * b },
        _ => return None,
    })
}

pub(crate) fn math_arity(op: i32) -> Option<usize> {
    Some(match op {
        0..=3 | 10..=13 | 15..=17 | 19 | 33 | 37 | 40 => 2,
        4..=9 | 14 | 18 | 20..=32 => 1,
        34..=36 | 38 | 39 => 3,
        _ => return None,
    })
}

pub(crate) fn map_range(interpolation: i32, clamped: bool, v: [f32; 6]) -> f32 {
    let [value, from_min, from_max, to_min, to_max, steps] = v;
    let smooth = |edge0: f32, edge1: f32, smoother: bool| {
        let t = clamp(safe_divide(value - edge0, edge1 - edge0), 0.0, 1.0);
        if smoother {
            t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
        } else {
            (3.0 - 2.0 * t) * (t * t)
        }
    };
    match interpolation {
        0 | 1 => {
            let mut factor = safe_divide(value - from_min, from_max - from_min);
            if interpolation == 1 {
                factor = safe_divide((factor * (steps + 1.0)).floor(), steps);
            }
            let result = to_min + factor * (to_max - to_min);
            if clamped {
                clamp_range(result, to_min, to_max)
            } else {
                result
            }
        }
        _ => {
            let smoother = interpolation == 3;
            let factor = if from_min > from_max {
                1.0 - smooth(from_max, from_min, smoother)
            } else {
                smooth(from_min, from_max, smoother)
            };
            to_min + factor * (to_max - to_min)
        }
    }
}

type Held = (Rc<Geo>, Rc<Data>);

/// Normals of the geometries the interpreter holds, computed once for each
/// as Blender caches them on the mesh.
#[derive(Default)]
struct Normals {
    /// By geometry and domain; the geometry is held so its address stays
    /// its own.
    cache: HashMap<(*const Geo, Domain), Held>,
    /// Charged for the normals kept here; returned with them.
    charged: usize,
}

struct FieldEval<'g> {
    geo: &'g Geo,
    domain: Domain,
    list_len: Option<usize>,
    cache: HashMap<*const Field, (Rc<Field>, Rc<Data>)>,
    /// How the attribute a field reads directly is stored.
    stored: HashMap<*const Field, Storage>,
    budget: &'g mut usize,
    /// Charged for what this evaluation reads and keeps until it ends.
    charged: usize,
    normals: Option<(&'g Rc<Geo>, &'g mut Normals)>,
    domain_depth: usize,
}

impl Drop for FieldEval<'_> {
    /// Field buffers are charged to the stack budget while they are alive.
    fn drop(&mut self) {
        *self.budget = self.budget.saturating_add(self.charged);
    }
}

fn floats(data: &Data) -> Result<&[f32]> {
    match data {
        Data::Float(v) => Ok(v),
        _ => bail!("field type mismatch"),
    }
}

#[derive(Clone, Copy)]
enum FloatRows<'a> {
    Constant(f32),
    Array(&'a [f32]),
}

impl FloatRows<'_> {
    #[inline]
    fn at(self, i: usize) -> f32 {
        match self { Self::Constant(v) => v, Self::Array(values) => values[i] }
    }
}

fn float_rows<'a>(geo: &'a Geo, domain: Domain, field: &Field, data: Option<&'a Data>) -> Result<FloatRows<'a>> {
    if let Some(data) = data {
        return Ok(FloatRows::Array(floats(data)?));
    }
    match field {
        Field::Const(Scalar::Float(v)) => Ok(FloatRows::Constant(*v)),
        Field::Attribute(name,Kind::Float) => {
            let data = &geo.attr(name).filter(|attr| attr.domain == domain).context("missing float column")?.data;
            Ok(FloatRows::Array(floats(data)?))
        }
        _ => bail!("expected float column"),
    }
}

fn collect_rows<T: Send>(count: usize, calculate: impl Fn(usize) -> T + Send + Sync) -> Vec<T> {
    use rayon::prelude::*;
    if count < 32_768 { (0..count).map(calculate).collect() }
    else { (0..count).into_par_iter().with_min_len(4096).map(calculate).collect() }
}

fn parallel_noise_lanes<const N: usize>(
    count: usize, dimension: usize, position: impl Fn(usize) -> [f32; 4] + Sync,
    detail: f32, roughness: f32, lacunarity: f32, normalize: bool,
) -> Vec<[f32; N]> {
    use rayon::prelude::*;
    let mut output = vec![[0.0; N]; count];
    output.par_chunks_mut(4096).enumerate().for_each(|(block, rows)| {
        for (i, batch) in rows.chunks_mut(4).enumerate() {
            let start = block * 4096 + i * 4;
            let points = std::array::from_fn(|j| position((start + j).min(count - 1)));
            let result = if dimension == 3 {
                super::node_noise::fbm_lanes::<3, N>(points, detail, roughness, lacunarity, normalize)
            } else {
                super::node_noise::fbm_lanes::<4, N>(points, detail, roughness, lacunarity, normalize)
            };
            batch.copy_from_slice(&result[..batch.len()]);
        }
    });
    output
}

fn vectors(data: &Data) -> Result<&[[f32; 3]]> {
    match data {
        Data::Vector(v) => Ok(v),
        _ => bail!("field type mismatch"),
    }
}

fn bools(data: &Data) -> Result<&[bool]> {
    match data {
        Data::Bool(v) => Ok(v),
        _ => bail!("field type mismatch"),
    }
}

impl<'g> FieldEval<'g> {
    fn float_borrowed(&self, field: &Field) -> bool {
        matches!(field,Field::Const(Scalar::Float(_))) ||
            matches!(field,Field::Attribute(name,Kind::Float)
                if self.geo.attr(name).is_some_and(|attr| attr.domain == self.domain && attr.data.kind() == Kind::Float))
    }

    fn point_positions_borrowed(&self, field: &Field) -> bool {
        self.list_len.is_none() && self.domain == Domain::Point && matches!(field,Field::Position)
    }

    fn float_buffer(&mut self, field: &Rc<Field>) -> Result<Option<Rc<Data>>> {
        if self.float_borrowed(field) { Ok(None) } else { self.eval(field).map(Some) }
    }

    fn new(geo: &'g Geo, domain: Domain, budget: &'g mut usize) -> Self {
        Self {
            geo,
            domain,
            list_len: None,
            cache: HashMap::new(),
            stored: HashMap::new(),
            budget,
            charged: 0,
            normals: None,
            domain_depth: 0,
        }
    }

    fn len(&self) -> usize {
        self.list_len.unwrap_or_else(|| self.geo.domain_size(self.domain))
    }

    /// An evaluation on a geometry the interpreter holds, whose normals
    /// are kept with it.
    fn shared(
        geo: &'g Rc<Geo>,
        domain: Domain,
        budget: &'g mut usize,
        normals: &'g mut Normals,
    ) -> Self {
        let mut eval = Self::new(geo, domain, budget);
        eval.normals = Some((geo, normals));
        eval
    }

    /// Charge elements this evaluation reads or keeps until it ends.
    fn hold(&mut self, elements: usize) -> Result<()> {
        charge(self.budget, elements)?;
        self.charged += elements;
        Ok(())
    }

    fn eval(&mut self, field: &Rc<Field>) -> Result<Rc<Data>> {
        if let Some(entry) = self.cache.get(&Rc::as_ptr(field)) {
            return Ok(entry.1.clone());
        }
        // Operands first, on an explicit stack: the height of the
        // expression does not grow the native stack.
        let mut stack = vec![(field.clone(), false)];
        while let Some((field, ready)) = stack.pop() {
            let key = Rc::as_ptr(&field);
            if self.cache.contains_key(&key) {
                continue;
            }
            if ready {
                let data = self.compute(&field)?;
                self.cache.insert(key, (field, data));
            } else {
                stack.push((field.clone(), true));
                let children = match &*field {
                    Field::DomainField { domain, op, .. } if *domain != self.field_domain() => match op {
                        gn_field_ops::DomainOp::AtIndex(index) => vec![index],
                        _ => Vec::new(),
                    },
                    Field::Curve(op) => op.children_on(self.domain),
                    Field::UV(_) => Vec::new(),
                    _ => field.children(),
                };
                for child in children {
                    let borrowed = match &*field {
                        Field::Math(..) => self.float_borrowed(child),
                        Field::Noise { vector, .. } if Rc::ptr_eq(vector,child) =>
                            self.point_positions_borrowed(child) || matches!(&**child,Field::Const(Scalar::Vector(_))),
                        Field::Noise { .. } => self.float_borrowed(child),
                        Field::SampleNearest { .. } => self.point_positions_borrowed(child),
                        Field::SampleSurface { position,ray,.. } => {
                            if Rc::ptr_eq(position,child) { self.point_positions_borrowed(child) }
                            else if let Some((direction,_)) = ray {
                                if Rc::ptr_eq(direction,child) { matches!(&**child,Field::Const(Scalar::Vector(_))) }
                                else { self.float_borrowed(child) }
                            } else { false }
                        }
                        _ => false,
                    };
                    if !borrowed && !self.cache.contains_key(&Rc::as_ptr(child)) {
                        stack.push((child.clone(), false));
                    }
                }
            }
        }
        self.cache
            .get(&Rc::as_ptr(field))
            .map(|entry| entry.1.clone())
            .context("field evaluation")
    }

    fn bools(&mut self, field: &Rc<Field>) -> Result<Vec<bool>> {
        let data = self.eval(field)?;
        let values = bools(&data)?;
        self.hold(values.len())?;
        Ok(values.to_vec())
    }

    /// How the values of an evaluated field are stored. Blender evaluates
    /// a field once, to a single value, when everything it reads is a
    /// constant or stored as one value (`find_varying_fields`); an index,
    /// a normal or an array anywhere below makes it an array.
    fn storage(&self, field: &Rc<Field>) -> Storage {
        self.stored
            .get(&Rc::as_ptr(field))
            .copied()
            .unwrap_or_else(|| match &**field {
                Field::Const(_) => Storage::Single,
                Field::Attribute(name,Kind::Float) if self.float_borrowed(field) =>
                    self.geo.attr(name).map_or(Storage::Array,|attr| attr.storage),
                _ => Storage::Array,
            })
    }

    fn operands_storage(&self, field: &Field) -> Storage {
        let mut storage = Storage::Single;
        for child in field.children() {
            match self.storage(child) {
                Storage::Array => return Storage::Array,
                Storage::Unsure => storage = Storage::Unsure,
                Storage::Single => {}
            }
        }
        storage
    }

    /// The values of a field whose operands are evaluated.
    fn compute(&mut self, field: &Field) -> Result<Rc<Data>> {
        if let Field::Color(values, _) | Field::MaskedRotation { angles: values, .. } = field {
            self.stored.insert(field as *const Field,self.storage(values));
            return self.eval(values);
        }
        if let (Field::Normal, Some((shared, normals))) = (field, self.normals.as_mut()) {
            let key = (Rc::as_ptr(shared), self.domain);
            if let Some(entry) = normals.cache.get(&key) {
                return Ok(entry.1.clone());
            }
            // Kept with the geometry for as long as the interpreter runs.
            let result = self.geo.domain_size(self.domain);
            for part in normal_work(self.geo, self.domain)
                .into_iter()
                .chain([result])
            {
                charge(self.budget, part)?;
                normals.charged += part;
            }
            let data = Rc::new(Data::Vector(normal_values(self.geo, self.domain, field)?));
            normals.cache.insert(key, ((*shared).clone(), data.clone()));
            return Ok(data);
        }
        // Each evaluated field keeps one buffer of the domain's size.
        self.hold(self.len().max(1))?;
        let data = if let Some(len) = self.list_len {
            match field {
                Field::Position | Field::Normal | Field::LegacyNormal | Field::TrueNormal
                | Field::AttributeExists(_) | Field::Attribute(..) | Field::Builtin(_)
                | Field::Curve(gn_curve_nodes::CurveField::Local(_))
                | Field::DomainField { .. } | Field::Blur { .. } | Field::Query { .. } | Field::UV(_) => Data::zeros(field.kind(),len),
                _ => self.values(field)?,
            }
        } else { self.values(field)? };
        let storage = match field {
            Field::Const(_) => Storage::Single,
            Field::Index | Field::Normal | Field::LegacyNormal | Field::TrueNormal
                | Field::IdOrIndex | Field::Builtin(_) | Field::Curve(_)
            | Field::DomainField { .. } | Field::Blur { .. } | Field::Query { .. } | Field::UV(_) => Storage::Array,
            Field::Position => self.geo.position_storage(),
            // Set while the attribute was read.
            Field::Attribute(..) => self.storage_of(field),
            _ => self.operands_storage(field),
        };
        self.stored.insert(field as *const Field, storage);
        Ok(Rc::new(data))
    }

    fn storage_of(&self, field: &Field) -> Storage {
        self.stored
            .get(&(field as *const Field))
            .copied()
            .unwrap_or(Storage::Array)
    }

    fn values(&mut self, field: &Field) -> Result<Data> {
        // Keep debug stack use independent of the number of supported field
        // operators. Inlining these arms grows the frame even for Index.
        match field {
            Field::Const(_) | Field::Index | Field::Position | Field::Normal
            | Field::LegacyNormal | Field::TrueNormal | Field::AttributeExists(_)
            | Field::FloatCurve(..) | Field::Color(..) | Field::ColorRamp(..)
            | Field::Attribute(..) => self.input_values(field),
            Field::Convert(..) | Field::Math(..) | Field::VectorMath(..) | Field::Separate(..) | Field::FloatToInt(..)
            | Field::Combine(..) | Field::Compare { .. } | Field::BoolMath(..)
            | Field::MapRange { .. } | Field::SampleIndex { .. } | Field::Clamp(..)
            | Field::RotateVector(..) | Field::Mix { .. }
            | Field::MixRotation { .. } => self.numeric_values(field),
            Field::UV(uv) => self.uv_values(uv),
            Field::Query { args, op, .. } => {
                let columns = args.iter().map(|arg| self.eval(arg)).collect::<Result<Vec<_>>>()?;
                op(self, &columns)
            }
            Field::Map { args, op, .. } => {
                let columns = args.iter().map(|arg| self.eval(arg)).collect::<Result<Vec<_>>>()?;
                op(&columns, self.len())
            }
            Field::Proximity { .. } | Field::SampleNearest { .. } | Field::SampleSurface { .. }
            | Field::IdOrIndex | Field::Builtin(_) | Field::Curve(_) | Field::Texture(_)
            | Field::DomainField { .. } | Field::Matrix(..) | Field::TransformVector(..) | Field::RotationMap(..)
            | Field::MaskedRotation { .. } | Field::VectorRotate { .. }
            | Field::SampleGrid(..) | Field::SampleGridIndex(..) => self.geometry_values(field),
            Field::RandomValue { .. } | Field::Noise { .. } => self.noise_values(field),
            Field::Switch { .. } | Field::IndexSwitch { .. } | Field::Blur { .. } =>
                self.switch_blur_values(field),
        }
    }

    #[inline(never)]
    fn input_values(&mut self, field: &Field) -> Result<Data> {
        let geo = self.geo;
        let count = self.len();
        Ok(match field {
            Field::Const(Scalar::Bool(v)) => Data::Bool(vec![*v; count]),
            Field::Const(Scalar::Int(v)) => Data::Int(vec![*v; count]),
            Field::Const(Scalar::Float(v)) => Data::Float(vec![*v; count]),
            Field::Const(Scalar::Vector(v)) => Data::Vector(vec![*v; count]),
            Field::Index => Data::Int((0..count as i32).collect()),
            Field::Position => {
                for part in geo.adapt_work(Domain::Point, self.domain) {
                    self.hold(part)?;
                }
                geo.positions_on(self.domain)
            }
            Field::Normal | Field::LegacyNormal | Field::TrueNormal => {
                for part in normal_work(geo, self.domain) {
                    self.hold(part)?;
                }
                Data::Vector(normal_values(geo, self.domain, field)?)
            }
            Field::AttributeExists(name) => {
                let exists = name == "position"
                    || geo.attr(name).is_some()
                    || geo.groups.contains(name)
                    || geo.unmodeled.contains(name);
                ensure!(exists || geo.complete || name.is_empty(), "unknown attribute {name}");
                Data::Bool(vec![exists; count])
            }
            Field::FloatCurve(curve, factor, input) => {
                let factor=self.eval(factor)?;
                let input=self.eval(input)?;
                Data::Float(floats(&factor)?.iter().zip(floats(&input)?).map(|(&f,&v)| {
                    (1.0-f)*v+f*curve.eval(v)
                }).collect())
            }
            Field::Color(..)=>unreachable!("color vector resolved without copying"),
            Field::ColorRamp(ramp, input, alpha) => {
                let input=self.eval(input)?;
                let values=floats(&input)?;
                if *alpha {
                    Data::Float(values.iter().map(|&t|ramp.sample(t)[3]).collect())
                } else {
                    Data::Vector(values.iter().map(|&t|{
                        let [r,g,b,_]=ramp.sample(t);
                        [r,g,b]
                    }).collect())
                }
            }
            Field::Attribute(name, kind) => {
                let data = if let Some(attr) = geo.attr(name) {
                    for part in geo.adapt_work(attr.domain, self.domain) {
                        self.hold(part)?;
                    }
                    if attr.domain != self.domain && attr.storage != Storage::Array {
                        // Looking for loose elements walks the mesh.
                        self.hold(geo.size())?;
                    }
                    let (data, storage) = geo.read_attr(attr, self.domain)?;
                    // A lookup that converts the type hands on an array.
                    if data.kind() == *kind {
                        self.stored.insert(field as *const Field, storage);
                    }
                    data
                } else if name == "position" {
                    for part in geo.adapt_work(Domain::Point, self.domain) {
                        self.hold(part)?;
                    }
                    if *kind == Kind::Vector {
                        self.stored
                            .insert(field as *const Field, geo.position_storage());
                    }
                    geo.positions_on(self.domain)
                } else if let Some(g_idx) = geo.groups.iter().position(|g| g == name) {
                    let g_u = g_idx as u32;
                    let vals: Vec<f32> = (0..geo.positions.len())
                        .map(|i| {
                            geo.weights
                                .get(i)
                                .and_then(|l| {
                                    l.iter().find(|&&(idx, _)| idx == g_u).map(|&(_, w)| w)
                                })
                                .unwrap_or(0.0)
                        })
                        .collect();
                    let vg_attr = mesh_nodes::Attr {
                        name: name.clone(),
                        domain: Domain::Point,
                        data: Data::Float(vals),
                        storage: Storage::Array,
                    };
                    for part in geo.adapt_work(Domain::Point, self.domain) {
                        self.hold(part)?;
                    }
                    let (data, storage) = geo.read_attr(&vg_attr, self.domain)?;
                    if data.kind() == *kind {
                        self.stored.insert(field as *const Field, storage);
                    }
                    data
                } else {
                    ensure!(
                        geo.complete || name.starts_with(".anon."),
                        "unsupported attribute source"
                    );
                    // A missing attribute reads as one default value.
                    self.stored.insert(field as *const Field, Storage::Single);
                    Data::zeros(*kind, count)
                };
                if data.kind() == *kind {
                    data
                } else {
                    self.hold(count)?;
                    data.convert(*kind)
                }
            }
            _ => unreachable!("input field dispatch"),
        })
    }

    #[inline(never)]
    fn numeric_values(&mut self, field: &Field) -> Result<Data> {
        let count = self.len();
        Ok(match field {
            Field::Convert(kind, inner) => self.eval(inner)?.convert(*kind),
            Field::FloatToInt(round, inner) => {
                let values = self.eval(inner)?;
                Data::Int(floats(&values)?.iter().map(|&v| round(v) as i32).collect())
            }
            Field::Math(op, clamped, args) => {
                let a_data = self.float_buffer(&args[0])?;
                let b_data = args.get(1).map(|f| self.float_buffer(f)).transpose()?.flatten();
                let c_data = args.get(2).map(|f| self.float_buffer(f)).transpose()?.flatten();
                let rows = |index:usize,data| args.get(index).map_or(Ok(FloatRows::Constant(0.0)), |field|
                    float_rows(self.geo,self.domain,field,data));
                let a = rows(0,a_data.as_deref())?;
                let b = rows(1,b_data.as_deref())?;
                let c = rows(2,c_data.as_deref())?;
                let op = *op;
                let clamped = *clamped;
                let apply = |calculate: fn(f32,f32,f32) -> f32| collect_rows(count,|i| {
                    let value = calculate(a.at(i),b.at(i),c.at(i));
                    if clamped { clamp(value,0.0,1.0) } else { value }
                });
                Data::Float(match op {
                    0 => apply(|a,b,_| a+b),
                    1 => apply(|a,b,_| a-b),
                    2 => apply(|a,b,_| a*b),
                    36 => apply(|a,b,c| a*b+c),
                    _ => {
                        let out = (0..count).map(|i| math(op,a.at(i),b.at(i),c.at(i))
                            .map(|v| if clamped { clamp(v,0.0,1.0) } else { v })
                            .context("unsupported math operation")).collect::<Result<Vec<_>>>()?;
                        out
                    }
                })
            }
            Field::VectorMath(op, args) => {
                let a = self.eval(&args[0])?;
                let b = self.eval(&args[1])?;
                let s = self.eval(&args[2])?;
                let (a, b, s) = (vectors(&a)?, vectors(&b)?, floats(&s)?);
                let zip = |f: fn(f32, f32) -> f32| {
                    Data::Vector(
                        (0..count)
                            .map(|i| [0, 1, 2].map(|k| f(a[i][k], b[i][k])))
                            .collect(),
                    )
                };
                match op {
                    0 => zip(|a, b| a + b),
                    1 => zip(|a, b| a - b),
                    2 => zip(|a, b| a * b),
                    3 => zip(safe_divide),
                    4 => Data::Vector((0..count).map(|i| mesh_nodes::cross(a[i], b[i])).collect()),
                    7 => Data::Float((0..count).map(|i| mesh_nodes::dot(a[i], b[i])).collect()),
                    8 => Data::Float(
                        (0..count)
                            .map(|i| {
                                let d = mesh_nodes::sub(a[i], b[i]);
                                mesh_nodes::dot(d, d).sqrt()
                            })
                            .collect(),
                    ),
                    9 => Data::Float(
                        (0..count)
                            .map(|i| mesh_nodes::dot(a[i], a[i]).sqrt())
                            .collect(),
                    ),
                    10 => Data::Vector((0..count).map(|i| mesh_nodes::scale(a[i], s[i])).collect()),
                    11 => Data::Vector((0..count).map(|i| mesh_nodes::normalize(a[i])).collect()),
                    17 => Data::Vector(a.iter().map(|v| v.map(f32::abs)).collect()),
                    18 => zip(|a, b| if b < a { b } else { a }),
                    19 => zip(|a, b| if a < b { b } else { a }),
                    _ => bail!("unsupported vector math operation"),
                }
            }
            Field::Separate(axis, inner) => {
                let v = self.eval(inner)?;
                Data::Float(vectors(&v)?.iter().map(|v| v[*axis]).collect())
            }
            Field::Combine(args) => {
                let x = self.eval(&args[0])?;
                let y = self.eval(&args[1])?;
                let z = self.eval(&args[2])?;
                let (x, y, z) = (floats(&x)?, floats(&y)?, floats(&z)?);
                Data::Vector((0..count).map(|i| [x[i], y[i], z[i]]).collect())
            }
            Field::Compare { int, op, args } => {
                let a = self.eval(&args[0])?;
                let b = self.eval(&args[1])?;
                if *int {
                    let (Data::Int(a), Data::Int(b)) = (&*a, &*b) else {
                        bail!("field type mismatch");
                    };
                    let f: fn(&i32, &i32) -> bool = match op {
                        0 => |a, b| a < b,
                        1 => |a, b| a <= b,
                        2 => |a, b| a > b,
                        3 => |a, b| a >= b,
                        4 => |a, b| a == b,
                        5 => |a, b| a != b,
                        _ => bail!("unsupported comparison"),
                    };
                    Data::Bool(a.iter().zip(b).map(|(a, b)| f(a, b)).collect())
                } else {
                    let e = self.eval(&args[2])?;
                    let (a, b, e) = (floats(&a)?, floats(&b)?, floats(&e)?);
                    let f: fn(f32, f32, f32) -> bool = match op {
                        0 => |a, b, _| a < b,
                        1 => |a, b, _| a <= b,
                        2 => |a, b, _| a > b,
                        3 => |a, b, _| a >= b,
                        4 => |a, b, e| (a - b).abs() <= e,
                        5 => |a, b, e| (a - b).abs() > e,
                        _ => bail!("unsupported comparison"),
                    };
                    Data::Bool((0..count).map(|i| f(a[i], b[i], e[i])).collect())
                }
            }
            Field::BoolMath(op, a, b) => {
                let a = self.eval(a)?;
                let b = self.eval(b)?;
                let (a, b) = (bools(&a)?, bools(&b)?);
                let f: fn(bool, bool) -> bool = match op {
                    0 => |a, b| a && b,
                    1 => |a, b| a || b,
                    2 => |a, _| !a,
                    3 => |a, b| !(a && b),
                    4 => |a, b| !(a || b),
                    5 => |a, b| a == b,
                    6 => |a, b| a != b,
                    7 => |a, b| !a || b,
                    8 => |a, b| a && !b,
                    _ => bail!("unsupported boolean operation"),
                };
                Data::Bool((0..count).map(|i| f(a[i], b[i])).collect())
            }
            Field::MapRange {
                interpolation,
                clamp,
                args,
            } => {
                let mut columns = Vec::with_capacity(6);
                for arg in args {
                    columns.push(self.eval(arg)?);
                }
                let mut slices = Vec::with_capacity(6);
                for column in &columns {
                    slices.push(floats(column)?);
                }
                Data::Float(
                    (0..count)
                        .map(|i| {
                            map_range(
                                *interpolation,
                                *clamp,
                                [0, 1, 2, 3, 4, 5].map(|k| slices[k][i]),
                            )
                        })
                        .collect(),
                )
            }
            Field::SampleIndex {
                values,
                index,
                clamp,
            } => {
                let index = self.eval(index)?;
                let Data::Int(index) = &*index else {
                    bail!("field type mismatch");
                };
                let last = values.len() as i64 - 1;
                let source: Vec<Option<usize>> = index
                    .iter()
                    .map(|&i| {
                        let i = i64::from(i);
                        if *clamp && last >= 0 {
                            Some(i.clamp(0, last) as usize)
                        } else {
                            (0..=last).contains(&i).then_some(i as usize)
                        }
                    })
                    .collect();
                let mut out = Data::zeros(values.kind(), count);
                out.fill_from(values, &source);
                out
            }
            Field::Clamp(range, args) => {
                let v = self.eval(&args[0])?;
                let lo = self.eval(&args[1])?;
                let hi = self.eval(&args[2])?;
                let (v, lo, hi) = (floats(&v)?, floats(&lo)?, floats(&hi)?);
                Data::Float(
                    (0..count)
                        .map(|i| {
                            if *range {
                                clamp_range(v[i], lo[i], hi[i])
                            } else {
                                clamp_min_max(v[i], lo[i], hi[i])
                            }
                        })
                        .collect(),
                )
            }
            Field::RotateVector(rotation, inner) => {
                let values = self.eval(inner)?;
                let values = vectors(&values)?;
                let q = rotation;
                Data::Vector(values.iter().map(|v| rotate_vector(*q, *v)).collect())
            }
            Field::MixRotation { factor, a, b, clamp } => self.mix_rotation(factor, a, b, *clamp)?,
            Field::Mix { kind, factor, a, b, clamp_factor, clamp_result } => {
                let factor=self.eval(factor)?;
                let a=self.eval(a)?;
                let b=self.eval(b)?;
                let mix=|f:f32,a:f32,b:f32| {
                    let f=if *clamp_factor {f.clamp(0.0,1.0)} else {f};
                    let v=(1.0-f)*a+f*b;
                    if *clamp_result {v.clamp(0.0,1.0)}else{v}
                };
                if *kind==Kind::Float {
                    let f=floats(&factor)?;
                    let (a,b)=(floats(&a)?,floats(&b)?);
                    Data::Float((0..count).map(|i|mix(f[i],a[i],b[i])).collect())
                } else {
                    let (a,b)=(vectors(&a)?,vectors(&b)?);
                    Data::Vector(match &*factor {
                        Data::Vector(f)=>(0..count).map(|i|std::array::from_fn(|j|mix(f[i][j],a[i][j],b[i][j]))).collect(),
                        Data::Float(f)=>(0..count).map(|i|std::array::from_fn(|j|mix(f[i],a[i][j],b[i][j]))).collect(),
                        _=>bail!("unsupported Mix factor type"),
                    })
                }
            }
            _ => unreachable!("numeric field dispatch"),
        })
    }

    #[inline(never)]
    fn geometry_values(&mut self, field: &Field) -> Result<Data> {
        let geo = self.geo;
        let count = self.len();
        Ok(match field {
            Field::Proximity { tree, position, output } => {
                let values=self.eval(position)?;
                let positions=vectors(&values)?;
                let sample=|p|tree.as_ref().and_then(|t|t.nearest(p));
                match output {
                    ProximityOutput::Valid=>Data::Bool(vec![tree.is_some();count]),
                    ProximityOutput::Distance=>Data::Float(positions.iter().map(|&p|sample(p).map_or(0.0,|h|h.distance)).collect()),
                    ProximityOutput::Position=>Data::Vector(positions.iter().map(|&p|sample(p).map_or([0.0;3],|h|h.position)).collect()),
                }
            }
            Field::SampleNearest { tree, position } => {
                if let Some(tree) = tree.as_deref() {
                    let values = if self.point_positions_borrowed(position) {
                        None
                    } else { Some(self.eval(position)?) };
                    let positions = values.as_deref().map(vectors).transpose()?.unwrap_or(&geo.positions);
                    Data::Int(collect_rows(count,|i| tree.nearest(positions[i])))
                } else { Data::Int(vec![0;count]) }
            }
            Field::SampleSurface { tree, corners, position, ray, output, groups } => {
                let sample_ids = match groups {
                    Some(groups) => Some(self.eval(&groups.sample)?),
                    None => None,
                };
                let sample_ids = sample_ids.as_deref().map(gn_math::ints).transpose()?;
                let values = if self.point_positions_borrowed(position) {
                    None
                } else { Some(self.eval(position)?) };
                let positions = values.as_deref().map(vectors).transpose()?.unwrap_or(&geo.positions);
                let (direction_data,length_data) = if let Some((direction,length)) = ray {
                    let directions = if matches!(&**direction,Field::Const(Scalar::Vector(_))) {
                        None
                    } else { Some(self.eval(direction)?) };
                    (directions,self.float_buffer(length)?)
                } else { (None,None) };
                let directions = direction_data.as_deref().map(vectors).transpose()?;
                let (constant,lengths) = if let Some((direction,length)) = ray {
                    let constant = match &**direction { Field::Const(Scalar::Vector(v)) => *v, _ => [0.;3] };
                    (constant,float_rows(geo,self.domain,length,length_data.as_deref())?)
                } else { ([0.;3],FloatRows::Constant(0.0)) };
                let view = tree.view();
                let group_views: Option<std::collections::BTreeMap<i32, _>> = groups.as_ref().map(|groups| {
                    groups.trees.iter().map(|(&id, (tree, tris))| (id, (tree.view(), tris.as_slice()))).collect()
                });
                let is_ray = ray.is_some();
                let sample = |i:usize| {
                    if is_ray {
                        view.raycast(positions[i],directions.map_or(constant,|v| v[i]),lengths.at(i))
                    } else if let Some((groups, ids)) = group_views.as_ref().zip(sample_ids.as_ref()) {
                        let (tree, tris) = groups.get(&ids[i])?;
                        let mut hit = tree.nearest(positions[i])?;
                        hit.tri = tris[hit.tri] as usize;
                        Some(hit)
                    } else {
                        view.nearest(positions[i])
                    }
                };
                match output {
                    SurfaceOutput::Attribute(data,nearest) => {
                        let hits = collect_rows(count,sample);
                        surface_attribute(data,corners.as_deref().context("missing surface corners")?,&hits,nearest.then_some(tree.as_ref()))
                    }
                    SurfaceOutput::Valid => Data::Bool(collect_rows(count,|i| sample(i).is_some())),
                    SurfaceOutput::Position => Data::Vector(collect_rows(count,|i| sample(i).map_or([0.;3],|h| h.position))),
                    SurfaceOutput::Normal => Data::Vector(collect_rows(count,|i| sample(i).map_or([0.;3],|h| view.triangle_normal(h.tri)))),
                    SurfaceOutput::Distance => Data::Float(collect_rows(count,|i| sample(i).map_or_else(|| lengths.at(i),|h| h.distance))),
                }
            }
            Field::IdOrIndex => {
                if self.domain == Domain::Point
                    && let Some(attr) = geo.attr("id")
                {
                    let (data, _) = geo.read_attr(attr, self.domain)?;
                    data.convert(Kind::Int)
                } else {
                    Data::Int((0..count as i32).collect())
                }
            }
            Field::Builtin(builtin) => self.builtin(*builtin)?,
            Field::Curve(op) => self.curve_field(op)?,
            Field::Texture(texture) => self.texture(texture)?,
            Field::DomainField { domain, curves, value, op } => self.domain_field(*domain, *curves, value, op)?,
            Field::MaskedRotation { .. } => unreachable!("rotation wrapper evaluated directly"),
            Field::RotationMap(map, input) => {
                let values = self.eval(input)?;
                Data::Vector(vectors(&values)?.iter().map(|&value| map.apply(value)).collect())
            }
            Field::Matrix(op) => self.matrix_values(op)?,
            Field::TransformVector(matrix, direction, vector) => {
                let matrices = self.eval(matrix)?;
                let values = self.eval(vector)?;
                let apply: fn(&Mat4, Vec3) -> Vec3 = if *direction { Mat4::transform_vector3 } else {
                    |m, p| m.transform_vector3(p) + m.w_axis.truncate()
                };
                Data::Vector(vectors(&values)?.iter().zip(gn_field_ops::matrices(&matrices)?)
                    .map(|(&p, m)| apply(m, Vec3::from_array(p)).to_array()).collect())
            }
            Field::VectorRotate { center, vector, rotation, invert } =>
                self.vector_rotate(center, vector, rotation, *invert)?,
            Field::SampleGrid(grid, interpolation, position) =>
                self.sample_grid(grid.as_deref(), *interpolation, position)?,
            Field::SampleGridIndex(grid, coords) =>
                self.sample_grid_index(grid.as_deref(), coords)?,
            _ => unreachable!("geometry field dispatch"),
        })
    }

    #[inline(never)]
    fn noise_values(&mut self, field: &Field) -> Result<Data> {
        let count = self.len();
        Ok(match field {
            Field::RandomValue {
                kind,
                min,
                max,
                id,
                seed,
            } => {
                let id = self.eval(id)?;
                let seed = self.eval(seed)?;
                let Data::Int(id) = &*id else {
                    bail!("random id type");
                };
                let Data::Int(seed) = &*seed else {
                    bail!("random seed type");
                };
                match kind {
                    Kind::Float => {
                        let min = self.eval(min)?;
                        let max = self.eval(max)?;
                        let (min, max) = (floats(&min)?, floats(&max)?);
                        Data::Float(
                            (0..count)
                                .map(|i| {
                                    let value = super::node_noise::hash_to_float2(
                                        seed[i] as u32,
                                        id[i] as u32,
                                    );
                                    value * (max[i] - min[i]) + min[i]
                                })
                                .collect(),
                        )
                    }
                    Kind::Vector => {
                        let min = self.eval(min)?;
                        let max = self.eval(max)?;
                        let (min, max) = (vectors(&min)?, vectors(&max)?);
                        Data::Vector(
                            (0..count)
                                .map(|i| {
                                    [0, 1, 2].map(|axis| {
                                        let value = super::node_noise::hash_to_float3(
                                            seed[i] as u32,
                                            id[i] as u32,
                                            axis as u32,
                                        );
                                        value * (max[i][axis] - min[i][axis]) + min[i][axis]
                                    })
                                })
                                .collect(),
                        )
                    }
                    Kind::Int => {
                        let min = self.eval(min)?;
                        let max = self.eval(max)?;
                        let (Data::Int(min), Data::Int(max)) = (&*min, &*max) else {
                            bail!("random int bounds");
                        };
                        Data::Int(
                            (0..count)
                                .map(|i| {
                                    let (mut lo, mut hi) = (min[i], max[i]);
                                    if lo > hi {
                                        std::mem::swap(&mut lo, &mut hi);
                                    }
                                    let hash =
                                        super::node_noise::hash2(id[i] as u32, seed[i] as u32);
                                    let range = (hi as u32).wrapping_sub(lo as u32).wrapping_add(1);
                                    let modulo = if range == 0 { hash } else { hash % range };
                                    lo.wrapping_add(modulo as i32)
                                })
                                .collect(),
                        )
                    }
                    Kind::Matrix => bail!("unsupported Random Value type"),
                    Kind::Bool => {
                        let prob = self.eval(min)?;
                        let prob = floats(&prob)?;
                        Data::Bool(
                            (0..count)
                                .map(|i| {
                                    let value = super::node_noise::hash_to_float2(
                                        id[i] as u32,
                                        seed[i] as u32,
                                    );
                                    value <= prob[i]
                                })
                                .collect(),
                        )
                    }
                }
            }
            Field::Noise {
                dimensions,
                noise_type,
                normalize,
                color,
                vector,
                w,
                scale,
                detail,
                roughness,
                lacunarity,
                offset,
                gain,
                distortion,
            } => {
                let dimension = *dimensions;
                let noise_type = *noise_type;
                let normalize = *normalize;
                let default_position = self.point_positions_borrowed(vector);
                let uniform_position = match &**vector { Field::Const(Scalar::Vector(v)) => Some(*v), _ => None };
                let built = if dimension != 1 && !default_position && uniform_position.is_none() {
                    Some(self.eval(vector)?)
                } else { None };
                let vectors = if let Some(built) = &built { Some(vectors(built)?) }
                    else if default_position { Some(self.geo.positions.as_slice()) } else { None };
                let requested = [(w,matches!(dimension,1|4)),(scale,true),(detail,true),(roughness,true),
                    (lacunarity,true),(offset,(2..=4).contains(&noise_type)),(gain,matches!(noise_type,2|3)),(distortion,true)];
                let input = requested.map(|(field,used)| if used { self.float_buffer(field) } else { Ok(None) });
                let [w_buf,s_buf,d_buf,r_buf,l_buf,o_buf,g_buf,k_buf] = input;
                let (w_buf,s_buf,d_buf,r_buf,l_buf,o_buf,g_buf,k_buf) =
                    (w_buf?,s_buf?,d_buf?,r_buf?,l_buf?,o_buf?,g_buf?,k_buf?);
                let geo = self.geo;
                let domain = self.domain;
                let buffers = [&w_buf,&s_buf,&d_buf,&r_buf,&l_buf,&o_buf,&g_buf,&k_buf];
                let [w,s,d,r,l,o,g,k] = std::array::from_fn(|i| {
                    let (field,used) = requested[i];
                    if used { float_rows(geo,domain,field,buffers[i].as_deref()) } else { Ok(FloatRows::Constant(0.0)) }
                });
                let (w,s,d,r,l,o,g,k) = (w?,s?,d?,r?,l?,o?,g?,k?);
                let position = |i:usize| {
                    let scale = s.at(i);
                    if dimension == 1 { return [w.at(i)*scale,0.,0.,0.]; }
                    let [x,y,z] = vectors.map_or_else(|| uniform_position.unwrap_or_default(),|values| values[i]);
                    [x*scale,y*scale,z*scale,w.at(i)*scale]
                };
                let detail = |i:usize| d.at(i).clamp(0.0,15.0);
                let rough = |i:usize| r.at(i).max(0.0);
                if count >= 4096 && noise_type == 1 && matches!(dimension, 3 | 4)
                    && let (FloatRows::Constant(0.0), FloatRows::Constant(d), FloatRows::Constant(r), FloatRows::Constant(l)) = (k,d,r,l)
                    && d.is_finite() && r.is_finite() && l.is_finite()
                {
                    let d = d.clamp(0.0, 15.0);
                    let r = r.max(0.0);
                    if *color {
                        Data::Vector(parallel_noise_lanes::<3>(count, dimension, position, d, r, l, normalize))
                    } else {
                        Data::Float(parallel_noise_lanes::<1>(count, dimension, position, d, r, l, normalize).into_flattened())
                    }
                } else if *color {
                    Data::Vector(collect_rows(count,|i| super::node_noise::fractal_distorted_channels::<3>(
                        dimension,position(i),detail(i),rough(i),l.at(i),o.at(i),g.at(i),k.at(i),noise_type,normalize
                    )))
                } else {
                    Data::Float(collect_rows(count,|i| super::node_noise::fractal_distorted(
                        dimension,position(i),detail(i),rough(i),l.at(i),o.at(i),g.at(i),k.at(i),noise_type,normalize
                    )))
                }
            }
            _ => unreachable!("noise field dispatch"),
        })
    }

    #[inline(never)]
    fn switch_blur_values(&mut self, field: &Field) -> Result<Data> {
        let geo = self.geo;
        let count = self.len();
        Ok(match field {
            Field::Switch {
                kind,
                condition,
                if_false,
                if_true,
            } => {
                let cond = self.eval(condition)?;
                let cond = bools(&cond)?;
                let a = self.eval(if_false)?;
                let b = self.eval(if_true)?;
                match kind {
                    Kind::Bool => {
                        let (a, b) = (bools(&a)?, bools(&b)?);
                        Data::Bool(
                            (0..count)
                                .map(|i| if cond[i] { b[i] } else { a[i] })
                                .collect(),
                        )
                    }
                    Kind::Int => {
                        let (Data::Int(a), Data::Int(b)) = (&*a, &*b) else {
                            bail!("switch type");
                        };
                        Data::Int(
                            (0..count)
                                .map(|i| if cond[i] { b[i] } else { a[i] })
                                .collect(),
                        )
                    }
                    Kind::Float => {
                        let (a, b) = (floats(&a)?, floats(&b)?);
                        Data::Float(
                            (0..count)
                                .map(|i| if cond[i] { b[i] } else { a[i] })
                                .collect(),
                        )
                    }
                    Kind::Vector => {
                        let (a, b) = (vectors(&a)?, vectors(&b)?);
                        Data::Vector(
                            (0..count)
                                .map(|i| if cond[i] { b[i] } else { a[i] })
                                .collect(),
                        )
                    }
                    Kind::Matrix => {
                        let (a,b) = (gn_field_ops::matrices(&a)?,gn_field_ops::matrices(&b)?);
                        Data::Matrix((0..count).map(|i| if cond[i] { b[i] } else { a[i] }).collect())
                    }
                }
            }
            Field::IndexSwitch { kind, index, items } => {
                let index_data = self.eval(index)?;
                let Data::Int(indices) = &*index_data else {
                    bail!("index switch index type");
                };
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    values.push(self.eval(item)?);
                }
                match kind {
                    Kind::Bool => Data::Bool(
                        (0..count)
                            .map(|i| {
                                let idx = indices[i];
                                usize::try_from(idx)
                                    .ok()
                                    .and_then(|idx| values.get(idx))
                                    .and_then(|v| match &**v {
                                        Data::Bool(v) => Some(v[i]),
                                        _ => None,
                                    })
                                    .unwrap_or(false)
                            })
                            .collect(),
                    ),
                    Kind::Int => Data::Int(
                        (0..count)
                            .map(|i| {
                                let idx = indices[i];
                                usize::try_from(idx)
                                    .ok()
                                    .and_then(|idx| values.get(idx))
                                    .and_then(|v| match &**v {
                                        Data::Int(v) => Some(v[i]),
                                        _ => None,
                                    })
                                    .unwrap_or(0)
                            })
                            .collect(),
                    ),
                    Kind::Float => Data::Float(
                        (0..count)
                            .map(|i| {
                                let idx = indices[i];
                                usize::try_from(idx)
                                    .ok()
                                    .and_then(|idx| values.get(idx))
                                    .and_then(|v| match &**v {
                                        Data::Float(v) => Some(v[i]),
                                        _ => None,
                                    })
                                    .unwrap_or(0.0)
                            })
                            .collect(),
                    ),
                    Kind::Vector => Data::Vector(
                        (0..count)
                            .map(|i| {
                                let idx = indices[i];
                                usize::try_from(idx)
                                    .ok()
                                    .and_then(|idx| values.get(idx))
                                    .and_then(|v| match &**v {
                                        Data::Vector(v) => Some(v[i]),
                                        _ => None,
                                    })
                                    .unwrap_or([0.0; 3])
                            })
                            .collect(),
                    ),
                    Kind::Matrix => Data::Matrix(indices.iter().enumerate().map(|(i, &index)| {
                        values.get(index as usize).and_then(|v| gn_field_ops::matrices(v).ok())
                            .map_or(Mat4::ZERO, |v| v[i])
                    }).collect()),
                }
            }
            Field::Blur {
                kind,
                value,
                weight,
                iterations,
            } => {
                let values = self.eval(value)?;
                let weight_data = self.eval(weight)?;
                let weight_data = floats(&weight_data)?;
                self.hold(count)?;
                super::gn_blur::blur(geo, self.domain, *kind, &values, weight_data, *iterations)?
            }
            _ => unreachable!("switch/blur field dispatch"),
        })
    }
}

/// The elements a Normal field reads and builds besides its result: the
/// face normals, and for points the faces around each.
fn normal_work(geo: &Geo, domain: Domain) -> [usize; 3] {
    let corners = geo.corner_verts.len();
    match domain {
        Domain::Point | Domain::Corner => [geo.positions.len(), geo.face_count(), corners],
        _ => [corners, 0, 0],
    }
}

fn normal_values(geo: &Geo, domain: Domain, field: &Field) -> Result<Vec<[f32; 3]>> {
    if let Some(layout) = &geo.curves {
        let normals = (0..layout.ends.len()).flat_map(|i| gn_curve_nodes::curve_frames(geo,i).1)
            .map(|v| v.to_array()).collect::<Vec<_>>();
        if domain == Domain::Point { return Ok(normals); }
        let adapted = geo.adapt(&Data::Vector(normals),Domain::Point,domain)?;
        return Ok(vectors(&adapted)?.iter().copied().map(mesh_nodes::normalize).collect());
    }
    if geo.cloud { return Ok(vec![[0.0;3];geo.domain_size(domain)]); }
    if domain == Domain::Corner && matches!(field, Field::LegacyNormal | Field::TrueNormal) {
        let faces = if matches!(field, Field::LegacyNormal) && geo.attr("custom_normal").is_some() {
            gn_normals::custom_values(geo, Domain::Face)?
        } else {
            geo.face_normals()
        };
        return Ok(faces.into_iter().enumerate().flat_map(|(i, normal)| std::iter::repeat_n(normal, geo.face(i).len())).collect());
    }
    if !matches!(field, Field::TrueNormal) && (geo.custom_normals || geo.attr("custom_normal").is_some()) {
        return gn_normals::custom_values(geo, domain);
    }
    match domain {
        Domain::Point => Ok(geo.vert_normals()),
        Domain::Face => Ok(geo.face_normals()),
        Domain::Corner => {
            let sharp_edges=geo.attr("sharp_edge").map(|a|&a.data);
            let sharp_faces=geo.attr("sharp_face").map(|a|&a.data);
            if let Some(Data::Bool(sharp))=sharp_faces && sharp.iter().all(|&value|value) {
                let normals=geo.face_normals();
                return Ok((0..geo.face_count()).flat_map(|f|std::iter::repeat_n(normals[f],geo.face(f).len())).collect());
            }
            if [sharp_edges,sharp_faces].into_iter().flatten().any(|a| {
                !matches!(a, Data::Bool(v) if !v.contains(&true))
            }) { return gn_normals::auto_corners(geo); }
            let normals=geo.vert_normals();
            Ok(geo.corner_verts.iter().map(|&v|normals[v as usize]).collect())
        }
        other => match geo.adapt(&Data::Vector(geo.vert_normals()), Domain::Point, other)? {
            Data::Vector(v) => Ok(v.into_iter().map(mesh_nodes::normalize).collect()),
            _ => unreachable!("normal vectors"),
        },
    }
}

/// Evaluate one field on a domain of `geo`.
pub(super) fn evaluate_field(
    geo: &Geo,
    domain: Domain,
    field: &Rc<Field>,
    budget: &mut usize,
) -> Result<Rc<Data>> {
    FieldEval::new(geo, domain, budget).eval(field)
}

#[derive(Clone, Default)]
pub(super) struct GeometryBundle(Rc<simzone_values::Bundle>);

impl std::fmt::Debug for GeometryBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.iter().map(|(key,_,_)| key)).finish()
    }
}

impl PartialEq for GeometryBundle {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0,&other.0) || self.0.is_empty() && other.0.is_empty()
    }
}

#[derive(Clone)]
enum Value {
    Geo(Option<Rc<Geo>>),
    Field(Rc<Field>),
    Material(u64),
    Object(u64),
    Collection(u64),
    Font(u64),
    Image(u64),
    Sound(u64),
    Text(String),
    Rotation(Quat),
    Color([f32;4]),
    Matrix(Mat4),
    Bundle(Rc<simzone_values::Bundle>),
    List(Rc<Vec<Value>>, i32),
    Closure(Option<Rc<gn_closure::Closure>>),
    Grid(Option<Rc<gn_volume::FloatGrid>>),
    TypedGrid(Rc<gn_grid_ops::TypedGrid>),
}

fn literal(scalar: Scalar) -> Value {
    Value::Field(Rc::new(Field::Const(scalar)))
}

fn euler(v: [f32; 3]) -> Quat {
    Quat::from_euler(glam::EulerRot::XYZEx, v[0], v[1], v[2])
}

fn socket_default(
    socket: &Socket,
    raw: Option<ba_blend::Value<'_>>,
    interface: bool,
) -> Result<Value> {
    if let Some(raw) = raw {
        match raw.ty() {
            "bNodeSocketValueFloat" => return Ok(literal(Scalar::Float(raw.float("value")))),
            "bNodeSocketValueInt" | "bNodeSocketValueMenu" => {
                return Ok(literal(Scalar::Int(raw.int("value") as i32)));
            }
            "bNodeSocketValueBoolean" => return Ok(literal(Scalar::Bool(raw.int("value") != 0))),
            "bNodeSocketValueVector" | "bNodeSocketValueRGBA" => {
                return Ok(literal(Scalar::Vector(raw.floats::<3>("value"))));
            }
            "bNodeSocketValueIntVector" => {
                let vector = raw.field("value");
                return Ok(literal(Scalar::Vector(std::array::from_fn(|i| {
                    vector.and_then(|v| v.at(i)).map_or(0., |v| v.int("") as f32)
                }))));
            }
            "bNodeSocketValueMaterial" => return Ok(Value::Material(raw.ptr("value"))),
            "bNodeSocketValueObject" => return Ok(Value::Object(raw.ptr("value"))),
            "bNodeSocketValueCollection" => return Ok(Value::Collection(raw.ptr("value"))),
            "bNodeSocketValueFont" => return Ok(Value::Font(raw.ptr("value"))),
            "bNodeSocketValueImage" => return Ok(Value::Image(raw.ptr("value"))),
            "bNodeSocketValueSound" => return Ok(Value::Sound(raw.ptr("value"))),
            "bNodeSocketValueString" => return Ok(Value::Text(raw.string("value").to_owned())),
            "bNodeSocketValueRotation" => {
                return Ok(Value::Rotation(euler(raw.floats::<3>("value_euler"))));
            }
            _ => {}
        }
    }
    if !interface {
        match &socket.default {
            SocketValue::Float(v) => return Ok(literal(Scalar::Float(*v))),
            SocketValue::Int(v) | SocketValue::Menu(v) => return Ok(literal(Scalar::Int(*v))),
            SocketValue::Bool(v) => return Ok(literal(Scalar::Bool(*v))),
            SocketValue::Vector(v) | SocketValue::Color(v) => return Ok(literal(Scalar::Vector([v[0], v[1], v[2]]))),
            SocketValue::Material(id) => return Ok(Value::Material(*id)),
            SocketValue::Object(id) => return Ok(Value::Object(*id)),
            SocketValue::Collection(id) => return Ok(Value::Collection(*id)),
            SocketValue::String(text) => return Ok(Value::Text(text.clone())),
            _ => {}
        }
    }
    default_value(socket)
}

fn default_value(socket: &Socket) -> Result<Value> {
    Ok(match socket.type_code {
        0 => literal(Scalar::Float(0.0)),
        1 | 24 => literal(Scalar::Vector([0.0;3])),
        2 => Value::Color([0.0;4]),
        4 => literal(Scalar::Bool(false)),
        6 | 15 => literal(Scalar::Int(0)),
        7 => Value::Text(String::new()),
        8 => Value::Object(0),
        11 => Value::Collection(0),
        13 => Value::Material(0),
        14 => Value::Rotation(Quat::IDENTITY),
        16 => Value::Matrix(Mat4::IDENTITY),
        17 => Value::Bundle(Rc::default()),
        18 => Value::Closure(None),
        19 => Value::Font(0),
        23 => Value::Sound(0),
        _ if socket.idname == "NodeSocketImage" => Value::Image(0),
        _ if is_geometry(socket) => Value::Geo(None),
        _ => bail!("unsupported socket type {}", socket.idname),
    })
}

fn field_item(out: &Socket, value: Value) -> Result<(Kind,Rc<Field>)> {
    let kind = if out.type_code == 14 { Kind::Vector }
        else { socket_kind(out).context("switch selector cannot be a field for this socket type")? };
    Ok((kind,match value {
        Value::Field(f) => convert(f,kind),
        Value::Matrix(m) if kind == Kind::Matrix => gn_field_ops::matrix_const(m),
        Value::Rotation(q) if out.type_code == 14 =>
            Rc::new(Field::Const(Scalar::Vector(gn_field_ops::rotation_angles(q)))),
        _ => bail!("expected a switch field value"),
    }))
}

fn property_value(socket: &Socket, prop: ba_blend::Value<'_>) -> Result<Value> {
    let number = || gn_drivers::number(prop).context("expected numeric modifier input");
    let id = || {
        ensure!(prop.int("type") == 7, "expected modifier input ID");
        Ok(prop.ptr("data.pointer"))
    };
    Ok(match socket.type_code {
        0 => literal(Scalar::Float(number()? as f32)),
        1 => literal(Scalar::Vector(
            gn_drivers::vector(prop).context("expected modifier input vector")?,
        )),
        2 => {
            let [r,g,b,_] = gn_drivers::vector(prop).context("expected modifier input color")?;
            literal(Scalar::Vector([r,g,b]))
        }
        4 => literal(Scalar::Bool(number()? != 0.0)),
        6 | 15 => literal(Scalar::Int(number()? as i32)),
        7 if prop.int("type") == 0 => Value::Text(prop.string("data.pointer").to_owned()),
        8 => Value::Object(id()?),
        11 => Value::Collection(id()?),
        13 => Value::Material(id()?),
        14 => Value::Rotation(euler(
            gn_drivers::vector(prop).context("expected modifier input rotation")?,
        )),
        19 => Value::Font(id()?),
        23 => Value::Sound(id()?),
        _ => bail!("unsupported modifier input type {}", socket.idname),
    })
}

/// Interface items use an ordered array; traverse panels without reordering inputs.
fn interface_inputs<'a>(group: ba_blend::Value<'a>) -> Vec<ba_blend::Value<'a>> {
    let Some(root) = group.field("tree_interface.root_panel") else {
        return Vec::new();
    };
    let mut pending: Vec<_> = root.pointers("items_array").collect();
    pending.reverse();
    let mut seen = HashSet::new();
    let mut inputs = Vec::new();
    while let Some(address) = pending.pop() {
        if !seen.insert(address) {
            continue;
        }
        let Some(item) = group.get(address) else {
            continue;
        };
        match item.ty() {
            "bNodeTreeInterfacePanel" => {
                let start = pending.len();
                pending.extend(item.pointers("items_array"));
                pending[start..].reverse();
            }
            "bNodeTreeInterfaceSocket" if item.int("flag") & 1 != 0 => inputs.push(item),
            _ => {}
        }
    }
    inputs
}

pub(in crate::blend_bridge) struct EvaluatedPoints {
    pub positions: Vec<[f32; 3]>,
    pub radii: Vec<f32>,
    pub velocity: Option<Vec<[f32; 3]>>,
    pub material: Option<u64>,
    pub splat: Option<SplatAttrs>,
}

type SplatAttrs = Vec<(String, ba_blend::strands::PointAttrValues)>;

pub(super) fn read_point_cloud(file: &Blend<'_>, object: &Object, remaining: &mut usize) -> Result<Geo> {
    if file.get(object.data).is_some_and(|value| value.field("type").is_some() && value.int("type") == 1) {
        let data = ba_blend::strands::read_pointcloud_data(file, object.data)
            .context("missing Gaussian point cloud data")?;
        charge(remaining, data.count)?;
        let mut geo = gn_import_points::from_cloud(data);
        geo.materials = object.material_slots.iter().map(|slot| slot.material).collect();
        return Ok(geo);
    }
    let (positions, radii) = ba_blend::strands::point_cloud_points(file, object.data)
        .context("missing point cloud data")?;
    charge(remaining, positions.len())?;
    let mut geo = Geo {
        positions,
        cloud: true,
        materials: object.material_slots.iter().map(|slot| slot.material).collect(),
        ..Geo::default()
    };
    geo.set_attr("radius", Domain::Point, Data::Float(radii), Storage::Array);
    if let Some(velocity) = ba_blend::strands::point_cloud_velocity(file, object.data) {
        geo.set_attr("velocity", Domain::Point, Data::Vector(velocity), Storage::Array);
    }
    Ok(geo)
}

pub(super) fn render_points(geo: &Geo, remaining: &mut usize) -> Result<Option<EvaluatedPoints>> {
    let Some(cloud) = std::iter::once(geo).chain(geo.components.iter().map(Rc::as_ref))
        .find(|g| g.cloud && !g.positions.is_empty()) else { return Ok(None); };
    let count = cloud.positions.len();
    charge(remaining, count)?;
    if cloud.gaussian {
        return Ok(Some(EvaluatedPoints {
            positions: cloud.positions.clone(),
            radii: Vec::new(),
            velocity: None,
            material: cloud.materials.first().copied(),
            splat: Some(gn_import_points::splat_attributes(cloud)),
        }));
    }
    let radii = match cloud.attr("radius") {
        Some(a) if a.domain == Domain::Point => match &a.data {
            Data::Float(v) if v.len() == count => v.clone(),
            _ => anyhow::bail!("invalid point cloud radius"),
        },
        _ => vec![0.01; count],
    };
    ensure!(radii.iter().all(|&r| r.is_finite() && r >= 0.), "invalid point cloud radius");
    let velocity = cloud.attr("velocity").and_then(|a| match &a.data {
        Data::Vector(v) if a.domain == Domain::Point && v.len() == count
            && v.iter().flatten().all(|v| v.is_finite()) => Some(v.clone()),
        _ => None,
    });
    Ok(Some(EvaluatedPoints {
        positions: cloud.positions.clone(),
        radii,
        velocity,
        material: cloud.materials.first().copied(),
        splat: None,
    }))
}

pub(crate) struct NodesContext<'a> {
    pub objects: &'a [Object],
    pub skins: &'a HashMap<u64, MeshArray<[f32; 3]>>,
    pub worlds: &'a HashMap<u64, Mat4>,
    pub poses: &'a HashMap<u64, crate::blend_bridge::rigs::Pose>,
    pub cache_meshes:
        Option<&'a HashMap<u64, crate::blend_bridge::eval::cache_geometry::StagedCache>>,
    pub(in crate::blend_bridge) geometry_cache:
        Option<&'a crate::blend_bridge::eval::evaluated_geometry_cache::GeometryCache>,
    pub(in crate::blend_bridge) simzone_dir: Option<&'a std::path::Path>,
    pub(super) point_cache_stem: Option<&'a std::ffi::OsStr>,
    pub(super) paint_frame: Option<f32>,
    pub(super) vertex_parents: Option<&'a std::collections::HashSet<u64>>,
    pub(super) viewer: Option<&'a gn_viewer::Request>,
    /// When set, receives the geometry set of the owner's last Geometry Nodes modifier.
    pub(super) captured: Option<(u64, RefCell<Option<Geo>>)>,
    pub(super) paint_programs: Option<(u64, &'a std::sync::Mutex<super::cache_geometry::LivePhysics>)>,
    pub active: RefCell<Vec<u64>>,
    pub(in crate::blend_bridge) volume_outputs: RefCell<HashMap<u64, Vec<super::super::surface::volume_grid::EvaluatedVolume>>>,
    pub(in crate::blend_bridge) curve_outputs: RefCell<HashMap<u64,super::super::surface::shader_hair::EvaluatedHair>>,
    pub(in crate::blend_bridge) point_outputs: RefCell<HashMap<u64, EvaluatedPoints>>,
    pub(super) target_cache: std::cell::RefCell<
        std::collections::HashMap<u64, Option<std::sync::Arc<ba_blend::mesh::Mesh>>>,
    >,
}

impl<'a> NodesContext<'a> {
    pub(in crate::blend_bridge) fn new(
        objects: &'a [Object],
        skins: &'a HashMap<u64, MeshArray<[f32; 3]>>,
        worlds: &'a HashMap<u64, Mat4>,
        poses: &'a HashMap<u64, crate::blend_bridge::rigs::Pose>,
    ) -> Self {
        Self {
            objects,
            skins,
            worlds,
            poses,
            cache_meshes: None,
            geometry_cache: None,
            simzone_dir: None,
            point_cache_stem: None,
            paint_frame: None,
            vertex_parents: None,
            viewer: None,
            captured: None,
            paint_programs: None,
            active: Default::default(),
            volume_outputs: Default::default(),
            curve_outputs: Default::default(),
            point_outputs: Default::default(),
            target_cache: Default::default(),
        }
    }

    pub(in crate::blend_bridge) fn with_vertex_parents(mut self, parents: &'a std::collections::HashSet<u64>) -> Self {
        self.vertex_parents = Some(parents);
        self
    }

    pub(in crate::blend_bridge) fn with_geometry_cache(
        mut self,
        cache: Option<&'a crate::blend_bridge::eval::evaluated_geometry_cache::GeometryCache>,
    ) -> Self {
        self.geometry_cache = cache;
        self
    }

    pub(in crate::blend_bridge) fn with_simzone_dir(mut self, dir: &'a std::path::Path) -> Self {
        self.simzone_dir = Some(dir);
        self
    }

    pub(in crate::blend_bridge) fn with_point_cache_stem(mut self, stem: Option<&'a std::ffi::OsStr>) -> Self {
        self.point_cache_stem = stem;
        self
    }

    pub(in crate::blend_bridge) fn with_paint(
        mut self,
        frame: f32,
        programs: Option<(u64, &'a std::sync::Mutex<super::cache_geometry::LivePhysics>)>,
    ) -> Self {
        self.paint_frame = Some(frame);
        self.paint_programs = programs;
        self
    }

    pub(in crate::blend_bridge) fn with_cache_meshes(
        mut self,
        cache_meshes: &'a HashMap<u64, crate::blend_bridge::eval::cache_geometry::StagedCache>,
    ) -> Self {
        self.cache_meshes = Some(cache_meshes);
        self
    }
}

struct Tree {
    old: u64,
    nodes: Vec<Node>,
    by_old: HashMap<u64, usize>,
    /// The links into each input socket, in the order a multi-input
    /// socket reads them.
    links_to: HashMap<u64, Vec<Link>>,
    output: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TreeRevision {
    old: u64,
    revision: u64,
}

thread_local! {
    static COMPILED_TREES: RefCell<std::collections::VecDeque<(TreeRevision, Rc<Tree>)>> =
        const { RefCell::new(std::collections::VecDeque::new()) };
}

struct Frame {
    id: usize,
    /// Group nodes between the modifier's tree and this one.
    depth: usize,
    tree: Rc<Tree>,
    parent: Option<(Rc<Frame>, usize)>,
    repeat: Option<(Rc<Frame>, usize)>,
    closure: Option<Rc<gn_closure::Call>>,
}

struct RepeatState {
    iteration: i32,
    values: HashMap<String, Value>,
    body_frame: Option<Rc<Frame>>,
}

fn socket_kind(socket: &Socket) -> Option<Kind> {
    match socket.type_code {
        0 => Some(Kind::Float),
        1 | 2 | 24 => Some(Kind::Vector),
        4 => Some(Kind::Bool),
        6 | 15 => Some(Kind::Int),
        16 => Some(Kind::Matrix),
        _ => None,
    }
}

fn is_geometry(socket: &Socket) -> bool {
    socket.type_code == 10 || socket.idname == "NodeSocketGeometry"
}

fn named(socket: &Socket, name: &str) -> bool {
    socket.identifier == name || socket.name == name
}

fn find_input<'n>(node: &'n Node, ids: &[&str]) -> Result<&'n Socket> {
    let find = |available: bool| {
        ids.iter().find_map(|id| {
            node.inputs
                .iter()
                .find(|s| named(s, id) && (!available || s.flag & SOCK_UNAVAIL == 0))
        })
    };
    find(true)
        .or_else(|| find(false))
        .with_context(|| format!("missing {} input {ids:?}", node.idname))
}

fn convert(field: Rc<Field>, kind: Kind) -> Rc<Field> {
    if field.kind() == kind {
        field
    } else {
        Rc::new(Field::Convert(kind, field))
    }
}


type SurfaceLookup = (Rc<SurfaceTree>, Option<Rc<Vec<[usize; 3]>>>);

struct Interp<'f, 'a> {
    file: &'f Blend<'a>,
    trees: HashMap<u64, Rc<Tree>>,
    frames: HashMap<(usize, usize), Rc<Frame>>,
    closure_calls: HashMap<(usize, usize), Rc<Frame>>,
    closure_bodies: HashMap<(u64, usize), Rc<gn_closure::Body>>,
    closure_lists: HashMap<(usize,u64),gn_closure::ListRun>,
    obj_imports: HashMap<std::path::PathBuf, Rc<Geo>>,
    point_imports: HashMap<(std::path::PathBuf, bool), Rc<Geo>>,
    node_poses: HashMap<u64, Option<crate::blend_bridge::rigs::Pose>>,
    frame_count: usize,
    repeats: HashMap<(usize, usize), RepeatState>,
    poisson: HashMap<(usize, usize), gn_poisson::Poisson>,
    foreach: HashMap<(usize, usize), simzone_foreach::ElementLoop>,
    memo: HashMap<(usize, u64), Value>,
    visiting: HashSet<(usize, u64)>,
    input: Option<Rc<Geo>>,
    modifier_inputs: Option<ModifierInputs<'f>>,
    interfaces: HashMap<u64, Vec<ba_blend::Value<'f>>>,
    /// The modifier stack's work budget. Node runs, group frames, links
    /// read by a join, geometry and sampled values are charged for good;
    /// field buffers and normals for as long as they are kept.
    remaining: &'f mut usize,
    normals: Normals,
    surfaces: HashMap<(*const Geo, i64, bool), SurfaceLookup>,
    /// Height of every field a socket produced, with the field kept alive.
    heights: HashMap<*const Field, (usize, bool, Rc<Field>)>,
    /// Sockets a node asked for before they had a value.
    missing: Vec<Task>,
    synthetic: Option<&'f Synthetic>,
    context: Option<&'f NodesContext<'f>>,
    self_object: u64,
    simulation: Option<simzone::Step>,
    /// Sockets a pixel evaluation feeds from external sample columns.
    overrides: HashMap<u64, Value>,
    shader_images: HashMap<u64, Rc<gn_pixels::shader_image::ShaderImage>>,
    /// Pixel evaluation runs function nodes of any tree type.
    any_tree: bool,
}

/// An output socket to evaluate: its frame, node index and socket address.
type Task = (Rc<Frame>, usize, u64);

/// Node trees and node storage values supplied without a file, for tests.
#[derive(Default)]
pub(super) struct Synthetic {
    pub trees: HashMap<u64, NodeTree>,
    pub storage: HashMap<(u64, &'static str), i64>,
}

impl Drop for Interp<'_, '_> {
    /// Release fields from the tallest down and frames from the innermost
    /// out: each is then the last owner of nothing but leaves, so no release
    /// cascades through a chain of operands or parent frames. The normals
    /// kept for field evaluations go with them, and so does their charge.
    fn drop(&mut self) {
        *self.remaining = self.remaining.saturating_add(self.normals.charged);
        self.memo.clear();
        self.missing.clear();
        let mut fields: Vec<(usize, Rc<Field>)> = self
            .heights
            .drain()
            .map(|(_, (height, _, field))| (height, field))
            .collect();
        fields.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        drop(fields);
        let mut frames: Vec<Rc<Frame>> = self.frames.drain().map(|(_, frame)| frame).collect();
        frames.sort_by_key(|frame| std::cmp::Reverse(frame.id));
        drop(frames);
    }
}

impl<'f, 'a> Interp<'f, 'a> {
    fn surface_tree(&mut self, geo: &Rc<Geo>, element: i64, need_corners: bool) -> Result<Option<SurfaceLookup>> {
        ensure!(geo.curves.is_none()&&geo.instances.is_none(),"unsupported surface target component");
        let key=(Rc::as_ptr(geo),element,need_corners);
        if let Some(lookup)=self.surfaces.get(&key) {return Ok(Some(lookup.clone()));}
        let mut tris=Vec::new();
        let mut corners=need_corners.then(Vec::new);
        match element {
            0=>tris.extend((0..geo.positions.len() as u32).map(|v|[v;3])),
            1=>tris.extend(geo.edges.iter().map(|&[a,b]|[a as u32,b as u32,b as u32])),
            2=>{
                let mut face_tris=Vec::new();
                for face in 0..geo.face_count() {
                    let range=geo.face(face);
                    let verts=&geo.corner_verts[range.clone()];
                    if verts.len()==3 {
                        face_tris.clear();
                        face_tris.push([0,1,2]);
                    } else {
                        crate::triangulate::triangles(verts.len(),|i|geo.positions[verts[i] as usize],&mut face_tris)?;
                    }
                    tris.extend(face_tris.iter().map(|t|t.map(|i|verts[i] as u32)));
                    if let Some(corners)=&mut corners {
                        corners.extend(face_tris.iter().map(|t|t.map(|i|i+range.start)));
                    }
                }
            }
            _=>bail!("unsupported proximity target type"),
        }
        if tris.is_empty() {return Ok(None);}
        charge(self.remaining,tris.len())?;
        let tree=SurfaceTree::from_triangles(geo.clone(),tris).context("invalid surface topology")?;
        let lookup=(Rc::new(tree),corners.map(Rc::new));
        self.surfaces.insert(key,lookup.clone());
        Ok(Some(lookup))
    }

    fn tree(&mut self, old: u64) -> Result<Rc<Tree>> {
        if let Some(tree) = self.trees.get(&old) {
            return Ok(tree.clone());
        }
        let mut revision = None;
        let tree = match self.synthetic.and_then(|s| s.trees.get(&old)) {
            Some(tree) => tree.clone(),
            None => {
                let group = self
                    .file
                    .get(old)
                    .filter(|value| value.ty() == "bNodeTree")
                    .context("missing node group")?;
                let animated = group.ptr("adt") != 0;
                // A tree ID's revision covers its sockets and links, not an
                // external animation ID. Validate animated trees each run.
                if !animated && !self.any_tree && self.synthetic.is_none() {
                    revision = self.file.id_revision(old).map(|revision| TreeRevision { old, revision });
                    if let Some(key) = revision
                        && let Some(tree) = COMPILED_TREES.with_borrow_mut(|cache| {
                            let index = cache.iter().position(|(revision, _)| *revision == key)?;
                            let entry = cache.remove(index)?;
                            let tree = entry.1.clone();
                            cache.push_back(entry);
                            Some(tree)
                        })
                    {
                        self.trees.insert(old, tree.clone());
                        return Ok(tree);
                    }
                }
                let tree = NodeTree::from_value(group);
                if animated {
                    super::gn_drivers::validate(self.file, group, &tree)?;
                }
                tree
            }
        };
        ensure!(self.any_tree || tree.tree_type == 3, "unsupported node tree");
        // Blender ignores links that touch an unavailable socket.
        let unavailable: HashSet<u64> = tree
            .nodes
            .iter()
            .flat_map(|node| node.inputs.iter().chain(&node.outputs))
            .filter(|socket| socket.flag & SOCK_UNAVAIL != 0)
            .map(|socket| socket.old)
            .collect();
        let by_old: HashMap<u64, usize> = tree
            .nodes
            .iter()
            .enumerate()
            .map(|(i, node)| (node.old, i))
            .collect();
        ensure!(by_old.len() == tree.nodes.len(), "duplicate node");
        // Blender evaluates no tree in which the links between available
        // sockets, muted or not, close a cycle anywhere
        // (`has_available_link_cycle`): nodes are taken off in dependency
        // order, and a cycle leaves some behind.
        let mut pending = vec![0usize; tree.nodes.len()];
        let mut users: Vec<Vec<usize>> = vec![Vec::new(); tree.nodes.len()];
        for link in &tree.links {
            if unavailable.contains(&link.from_socket) || unavailable.contains(&link.to_socket) {
                continue;
            }
            if let (Some(&from), Some(&to)) =
                (by_old.get(&link.from_node), by_old.get(&link.to_node))
            {
                users[from].push(to);
                pending[to] += 1;
            }
        }
        let mut ready: Vec<usize> = (0..pending.len()).filter(|&n| pending[n] == 0).collect();
        let mut sorted = 0;
        while let Some(node) = ready.pop() {
            sorted += 1;
            for &user in &users[node] {
                pending[user] -= 1;
                if pending[user] == 0 {
                    ready.push(user);
                }
            }
        }
        ensure!(sorted == tree.nodes.len(), "cyclic node graph");
        let mut links_to: HashMap<u64, Vec<Link>> = HashMap::new();
        for link in tree.links {
            if !link.muted
                && (self.any_tree || link.flag & LINK_VALID != 0)
                && !unavailable.contains(&link.from_socket)
                && !unavailable.contains(&link.to_socket)
            {
                links_to.entry(link.to_socket).or_default().push(link);
            }
        }
        // A multi-input socket reads its links by descending sort ID; the
        // IDs are looked up once here, not on every evaluation.
        let file = self.file;
        let sort_id = |link: &Link| {
            file.get(link.old).map_or(link.multi_input_index, |value| {
                if value.field("multi_input_sort_id").is_some() {
                    value.int("multi_input_sort_id") as i32
                } else {
                    link.multi_input_index
                }
            })
        };
        for links in links_to.values_mut().filter(|links| links.len() > 1) {
            links.sort_by_cached_key(|link| std::cmp::Reverse(sort_id(link)));
        }
        let outputs: Vec<usize> = tree
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(i, node)| (node.idname == "NodeGroupOutput").then_some(i))
            .collect();
        let output = outputs
            .iter()
            .copied()
            .find(|&i| tree.nodes[i].flag & NODE_DO_OUTPUT != 0)
            .or_else(|| outputs.first().copied());
        let tree = Rc::new(Tree {
            old,
            nodes: tree.nodes,
            by_old,
            links_to,
            output,
        });
        if let Some(key) = revision {
            COMPILED_TREES.with_borrow_mut(|cache| {
                const CAPACITY: usize = 32;
                if cache.len() == CAPACITY { cache.pop_front(); }
                cache.push_back((key, tree.clone()));
            });
        }
        self.trees.insert(old, tree.clone());
        Ok(tree)
    }

    /// Whether `field` has one value for the whole domain. Fields that
    /// sockets produced are recorded; others are leaves or wrap such fields.
    fn is_const(&self, field: &Field) -> bool {
        match field {
            Field::Const(_) | Field::Matrix(gn_field_ops::MatrixField::Constant(_)) => true,
            Field::Position
            | Field::Normal
            | Field::LegacyNormal
            | Field::TrueNormal
            | Field::Index
            | Field::Attribute(..)
            | Field::AttributeExists(_)
            | Field::Builtin(_)
            | Field::DomainField { .. }
            | Field::Query { .. }
            | Field::UV(_)
            | Field::Curve(gn_curve_nodes::CurveField::Local(_))
            | Field::IdOrIndex => false,
            _ => field
                .children()
                .iter()
                .all(|child| match self.heights.get(&Rc::as_ptr(child)) {
                    Some(entry) => entry.1,
                    None => matches!(***child, Field::Const(_) | Field::Matrix(gn_field_ops::MatrixField::Constant(_))),
                }),
        }
    }

    /// Record a field a socket hands on: its height orders the release in
    /// `drop`, its constness answers `is_const` without walking it.
    fn register(&mut self, field: &Rc<Field>) {
        let height = 1 + field
            .children()
            .iter()
            .map(|child| {
                self.heights
                    .get(&Rc::as_ptr(child))
                    .map_or(1, |entry| entry.0)
            })
            .max()
            .unwrap_or(0);
        let constant = self.is_const(field);
        self.heights
            .insert(Rc::as_ptr(field), (height, constant, field.clone()));
    }

    /// The single value of a constant field.
    fn constant(&mut self, field: &Rc<Field>) -> Result<Scalar> {
        ensure!(self.is_const(field), "expected a constant input");
        let geo = Geo {
            positions: vec![[0.0; 3]],
            ..Geo::default()
        };
        let data = evaluate_field(&geo, Domain::Point, field, self.remaining)?;
        Ok(match &*data {
            Data::Bool(v) => Scalar::Bool(v[0]),
            Data::Int(v) => Scalar::Int(v[0]),
            Data::Float(v) => Scalar::Float(v[0]),
            Data::Vector(v) => Scalar::Vector(v[0]),
            Data::Matrix(_) => bail!("matrix cannot be converted to a scalar"),
        })
    }

    /// A copy of `geo` for a node to modify, charged before it is made.
    fn copy(&mut self, geo: &Geo) -> Result<Geo> {
        charge(&mut *self.remaining, geo.size())?;
        Ok(geo.clone())
    }

    fn interface(&mut self, tree: u64) -> &[ba_blend::Value<'f>] {
        let file = self.file;
        self.interfaces
            .entry(tree)
            .or_insert_with(|| file.get(tree).map_or_else(Vec::new, interface_inputs))
    }

    fn implicit_input(&self, interface: ba_blend::Value<'_>) -> Result<Option<Value>> {
        let field = |value| Ok(Some(Value::Field(Rc::new(value))));
        match interface.int("default_input") {
            0 => Ok(None),
            1 => field(Field::Index),
            2 => field(Field::IdOrIndex),
            3 => field(Field::Normal),
            4 => field(Field::Position),
            8 => field(Field::Const(Scalar::Float(saved_frame(self.file)?))),
            10 => Ok(Some(Value::Object(self.self_object))),
            input => bail!("unsupported implicit group input {input}"),
        }
    }

    fn root_input(&mut self, tree: u64, out: &Socket, first_output: bool) -> Result<Value> {
        let inputs = self.interface(tree);
        let first = inputs.first().is_some_and(|s| s.string("identifier") == out.identifier);
        let interface = inputs
            .iter()
            .copied()
            .find(|s| s.string("identifier") == out.identifier);
        if is_geometry(out) {
            let first = first || (interface.is_none() && first_output);
            return Ok(Value::Geo(if first { self.input.clone() } else { None }));
        }
        if let Some(overrides) = self.modifier_inputs {
            let (value, attribute, unsupported) = overrides.socket(&out.identifier);
            ensure!(!unsupported, "unsupported input mode for {}", out.identifier);
            if let Some(attribute) = attribute {
                let kind = socket_kind(out).context("unsupported modifier input attribute type")?;
                return Ok(Value::Field(Rc::new(Field::Attribute(attribute, kind))));
            }
            if let Some(value) = value {
                return property_value(out, value);
            }
        }
        if let Some(interface) = interface {
            let attribute = interface.string("default_attribute_name");
            if !attribute.is_empty() {
                let kind = socket_kind(out).context("unsupported modifier input attribute type")?;
                return Ok(Value::Field(Rc::new(Field::Attribute(attribute.to_owned(), kind))));
            }
            if let Some(value) = self.implicit_input(interface)? {
                return Ok(value);
            }
            return socket_default(out, interface.follow("socket_data"), true);
        }
        socket_default(out, None, false)
    }

    /// The value entering an input socket: its link, or its stored default.
    fn input(&mut self, frame: &Rc<Frame>, node: usize, socket: &Socket) -> Result<Value> {
        let tree = frame.tree.clone();
        if let Some(value) = self.overrides.get(&socket.old) {
            let value = value.clone();
            return self.adapt_link(&tree.nodes[node], socket, value);
        }
        let links = tree
            .links_to
            .get(&socket.old)
            .map_or(&[][..], Vec::as_slice);
        ensure!(links.len() <= 1, "several links into a single input");
        let Some(link) = links.first() else {
            let raw = self.file.get(socket.old).and_then(|s| s.follow("default_value"));
            if let Some(color)=simzone_values::socket_color(&tree.nodes[node],socket,raw) {return Ok(color);}
            return socket_default(socket, raw, false);
        };
        ensure!(link.to_node == tree.nodes[node].old, "inconsistent link");
        let from = *tree.by_old.get(&link.from_node).context("dangling link")?;
        let value = self.output(frame, from, link.from_socket)?;
        self.adapt_link(&tree.nodes[node], socket, value)
    }

    fn adapt_link(&mut self, node: &Node, socket: &Socket, value: Value) -> Result<Value> {
        if node.idname == "GeometryNodeFieldToGrid" && socket.identifier == "Topology"
            && matches!(value, Value::Grid(_) | Value::TypedGrid(_))
        {
            return Ok(value);
        }
        let value = match value {
            Value::Color(rgba)=>simzone_values::link_color(node,socket,rgba),
            Value::Field(f) if socket.type_code!=2 && matches!(&*f,Field::Color(..))=>{
                let Field::Color(rgb,_)=&*f else{unreachable!()};
                if matches!(socket.type_code, 0 | 4 | 6) {
                    let luminance = gn_math::luminance_field(rgb.clone());
                    self.register(&luminance);
                    Value::Field(luminance)
                } else {
                    Value::Field(rgb.clone())
                }
            }
            value=>value,
        };
        Ok(match (value, socket_kind(socket)) {
            (value @ Value::Color(_), _) if socket.type_code == 2 => value,
            (value @ Value::Matrix(_), Some(Kind::Matrix)) => value,
            (value @ (Value::Grid(_) | Value::TypedGrid(_)), Some(kind @ (Kind::Float | Kind::Bool | Kind::Vector | Kind::Int))) => {
                gn_volume_nodes::convert_grid(value, kind, self.remaining)?
            }
            (value @ Value::Bundle(_), None) if socket.type_code == 17 => value,
            (value @ Value::Closure(_), None) if socket.type_code == 18 => value,
            (value @ Value::List(_,ty), _) if ty == socket.type_code => value,
            (Value::Field(field), Some(kind)) => {
                ensure!((kind == Kind::Matrix) == (field.kind() == Kind::Matrix), "cannot implicitly convert matrix sockets");
                let field = convert(field, kind);
                self.register(&field);
                Value::Field(field)
            }
            (value @ Value::Geo(_), None) if is_geometry(socket) => value,
            (value @ Value::Material(_), None) if socket.type_code == 13 => value,
            (value @ Value::Text(_), None) if socket.type_code == 7 => value,
            (value @ Value::Object(_), None) if socket.type_code == 8 => value,
            (value @ Value::Collection(_), None) if socket.type_code == 11 => value,
            (value @ Value::Rotation(_), None) if socket.type_code == 14 => value,
            (Value::Field(f), None) if socket.type_code == 14 && f.kind() == Kind::Vector => Value::Field(f),
            (Value::Field(f), None) if socket.type_code == 14 && f.kind() == Kind::Float => {
                if self.is_const(&f) {
                    let Scalar::Float(angle) = self.constant(&f)? else { unreachable!() };
                    Value::Rotation(euler([angle; 3]))
                } else {
                    let field = convert(f, Kind::Vector);
                    self.register(&field);
                    Value::Field(field)
                }
            }
            (value @ Value::Font(_), None) if socket.type_code == 19 => value,
            (value @ Value::Image(_), None) if socket.idname == "NodeSocketImage" => value,
            (value @ Value::Sound(_), None) if socket.type_code == 23 => value,
            _ => bail!("unsupported link conversion"),
        })
    }

    fn field(&mut self, frame: &Rc<Frame>, node: usize, ids: &[&str]) -> Result<Rc<Field>> {
        let tree = frame.tree.clone();
        let socket = find_input(&tree.nodes[node], ids)?;
        match self.input(frame, node, socket)? {
            Value::Field(field) => Ok(field),
            Value::Matrix(matrix) => Ok(gn_field_ops::matrix_const(matrix)),
            // A list cannot drive a field; Blender leaves the socket's zero.
            Value::List(..) => Ok(Rc::new(Field::Const(match socket.type_code {
                0 => Scalar::Float(0.0),
                1 => Scalar::Vector([0.0; 3]),
                4 => Scalar::Bool(false),
                _ => Scalar::Int(0),
            }))),
            _ => bail!("expected a field input"),
        }
    }

    fn geo(&mut self, frame: &Rc<Frame>, node: usize, ids: &[&str]) -> Result<Option<Rc<Geo>>> {
        let tree = frame.tree.clone();
        let socket = find_input(&tree.nodes[node], ids)?;
        ensure!(is_geometry(socket), "expected a geometry input");
        match self.input(frame, node, socket)? {
            Value::Geo(geo) => Ok(geo),
            _ => bail!("expected a geometry input"),
        }
    }

    /// A field input whose unlinked socket means an implicit field.
    fn field_or(
        &mut self,
        frame: &Rc<Frame>,
        node: usize,
        id: &str,
        implicit: Field,
    ) -> Result<Rc<Field>> {
        let tree = frame.tree.clone();
        let socket = find_input(&tree.nodes[node], &[id])?;
        if tree.links_to.get(&socket.old).is_none_or(Vec::is_empty) {
            return Ok(Rc::new(implicit));
        }
        self.field(frame, node, &[id])
    }

    fn storage_int(&self, node: &Node, ty: &str, field: &'static str) -> Result<i64> {
        if let Some(synthetic) = self.synthetic {
            return synthetic
                .storage
                .get(&(node.old, field))
                .copied()
                .with_context(|| format!("missing {ty}"));
        }
        let storage = self
            .file
            .get(node.old)
            .and_then(|value| value.follow("storage"))
            .filter(|storage| storage.ty() == ty)
            .with_context(|| format!("missing {ty}"))?;
        Ok(storage.int(field))
    }

    /// The value of an output socket. One that has none yet is recorded as
    /// missing and reported as an error: `drive` evaluates it and runs the
    /// asking node again.
    fn output(&mut self, mut frame: &Rc<Frame>, node: usize, socket: u64) -> Result<Value> {
        if self.any_tree && let Some(value) = self.overrides.get(&socket) {
            return Ok(value.clone());
        }
        while let Some(call) = &frame.closure {
            if call.contains(node) { break; }
            frame = call.definition_frame();
        }
        match self.memo.get(&(frame.id, socket)) {
            Some(value) => Ok(value.clone()),
            None => {
                self.missing.push((frame.clone(), node, socket));
                bail!("input not evaluated yet")
            }
        }
    }

    /// Run `request` once every socket it reads has a value. Sockets are
    /// evaluated on an explicit stack, each after the ones it asks for, so
    /// link chains and group nesting do not grow the native stack.
    fn drive<T>(&mut self, mut request: impl FnMut(&mut Self) -> Result<T>) -> Result<T> {
        let profiling = crate::dom::captures_geometry_profile();
        loop {
            self.missing.clear();
            let error = match request(self) {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            if self.missing.is_empty() {
                return Err(error);
            }
            // Entries are a socket and whether its node has run. Those that
            // have wait for a socket above them, so reaching one again is a
            // cycle.
            let mut stack: Vec<(Task, bool)> = self
                .missing
                .drain(..)
                .rev()
                .map(|task| (task, false))
                .collect();
            while let Some(((frame, node, socket), started)) = stack.last().cloned() {
                let key = (frame.id, socket);
                if !started {
                    if self.memo.contains_key(&key) {
                        stack.pop();
                        continue;
                    }
                    ensure!(self.visiting.insert(key), "cyclic node graph");
                    if let Some(entry) = stack.last_mut() {
                        entry.1 = true;
                    }
                }
                // Each run of a node is one unit of the stack budget.
                charge(self.remaining, 1)?;
                self.missing.clear();
                let started = profiling.then(std::time::Instant::now);
                let result = self.compute(&frame, node, socket);
                if let Some(started) = started && (result.is_ok() || self.missing.is_empty()) {
                    let elapsed = started.elapsed();
                    crate::dom::record_geometry_node(
                        frame.tree.old, i64::from(frame.tree.nodes[node].identifier), elapsed,
                        result.as_ref().err().map(ToString::to_string),
                    );
                }
                match result {
                    Ok(value) => {
                        if let Value::Field(field) = &value {
                            self.register(field);
                        }
                        self.memo.insert(key, value);
                        self.visiting.remove(&key);
                        stack.pop();
                    }
                    Err(error) => {
                        if self.missing.is_empty() {
                            let node = &frame.tree.nodes[node];
                            return Err(error.context(format!("{} ({}): evaluation failed", node.name, node.idname)));
                        }
                        stack.extend(self.missing.drain(..).rev().map(|task| (task, false)));
                    }
                }
            }
        }
    }

    fn group_frame(&mut self,frame:&Rc<Frame>,index:usize)->Result<Rc<Frame>> {
        if let Some(child)=self.frames.get(&(frame.id,index)) {return Ok(child.clone());}
        let node=&frame.tree.nodes[index];
        ensure!(node.id != 0, "empty group node");
        let inner=self.tree(node.id)?;
        ensure!(frame.depth+1<self.trees.len(),"recursive node group");
        charge(self.remaining,1)?;
        self.frame_count+=1;
        let child=Rc::new(Frame {id:self.frame_count,depth:frame.depth+1,tree:inner,parent:Some((frame.clone(),index)),repeat:None,closure:None});
        self.frames.insert((frame.id,index),child.clone());
        Ok(child)
    }

    fn repeat_body(&mut self, frame: &Rc<Frame>, input: usize) -> Result<Rc<Frame>> {
        let key = (frame.id,input);
        if let Some(body) = self.repeats[&key].body_frame.clone() { return Ok(body); }
        charge(self.remaining,1)?;
        self.frame_count += 1;
        let body = Rc::new(Frame { id:self.frame_count,depth:frame.depth,tree:frame.tree.clone(),
            parent:frame.parent.clone(),repeat:Some((frame.clone(),input)),closure:frame.closure.clone() });
        self.repeats.get_mut(&key).expect("repeat state").body_frame = Some(body.clone());
        Ok(body)
    }

    fn repeat_scope(&mut self, frame: &Rc<Frame>, index: usize, inspect: Option<i32>) -> Result<usize> {
        let node=&frame.tree.nodes[index];
        let input=frame.tree.nodes.iter().position(|n|n.idname=="GeometryNodeRepeatInput"
            && self.storage_int(n,"NodeGeometryRepeatInput","output_node_id").ok()==Some(i64::from(node.identifier)))
            .context("unpaired repeat output")?;
        let input_node=&frame.tree.nodes[input];
        let key=(frame.id,input);
        let iterations=self.int_input(frame,input,"Iterations")?.max(0);
        let end = inspect.unwrap_or(iterations);
        ensure!(inspect.is_none_or(|i| (0..iterations).contains(&i)), "Viewer repeat iteration is outside the zone");
        if !self.repeats.contains_key(&key) {
            let mut values=HashMap::new();
            for socket in input_node.inputs.iter().filter(|s|s.identifier!="Iterations"&&s.identifier!="__extend__") {
                values.insert(socket.identifier.clone(),self.input(frame,input,socket)?);
            }
            self.repeats.insert(key,RepeatState {iteration:0,values,body_frame:None});
        }
        ensure!(self.repeats[&key].iteration <= end,"repeat state has advanced past the Viewer iteration");
        while self.repeats[&key].iteration<end {
            let body=self.repeat_body(frame,input)?;
            let mut updated=HashMap::new();
            for socket in node.inputs.iter().filter(|s|s.identifier!="__extend__") {
                updated.insert(socket.identifier.clone(),self.input(&body,index,socket)?);
            }
            let state=self.repeats.get_mut(&key).expect("repeat state");
            state.iteration+=1;
            state.values=updated;
            state.body_frame=None;
        }
        Ok(input)
    }

    fn repeat_viewer_frame(&mut self, frame: &Rc<Frame>, index: usize, iteration: i32) -> Result<Rc<Frame>> {
        let input = self.repeat_scope(frame,index,Some(iteration))?;
        self.repeat_body(frame,input)
    }

    fn repeat_output(&mut self, frame: &Rc<Frame>, index: usize, output: &Socket) -> Result<Value> {
        let input = self.repeat_scope(frame,index,None)?;
        self.repeats[&(frame.id,input)].values.get(&output.identifier).cloned().context("missing repeat output item")
    }

    fn compute(&mut self, frame: &Rc<Frame>, index: usize, socket: u64) -> Result<Value> {
        let tree = frame.tree.clone();
        let node = &tree.nodes[index];
        ensure!(node.flag & NODE_MUTED == 0, "muted node");
        let out = node
            .outputs
            .iter()
            .find(|s| s.old == socket)
            .context("missing output socket")?;
        ensure!(out.flag & SOCK_UNAVAIL == 0, "unavailable output socket");
        let field = |f: Field| Ok(Value::Field(Rc::new(f)));
        match node.idname.as_str() {
            "GeometryNodeSimulationInput" | "GeometryNodeSimulationOutput" | "GeometryNodeBake" => {
                self.stateful_node(frame, index, out)
            }
            "GeometryNodeRepeatInput" => {
                let mut scope=Some(frame);
                while let Some(body)=scope {
                    let Some((parent,input))=&body.repeat else {break;};
                    if *input==index {
                        let state=self.repeats.get(&(parent.id,index)).context("missing repeat state")?;
                        return if named(out,"Iteration") {
                            Ok(literal(Scalar::Int(state.iteration)))
                        } else {
                            state.values.get(&out.identifier).cloned().context("missing repeat input item")
                        };
                    }
                    scope=Some(parent);
                }
                bail!("repeat input used outside its zone");
            }
            "GeometryNodeRepeatOutput" => self.repeat_output(frame,index,out),
            "NodeClosureInput" => self.closure_input(frame, index, out),
            "NodeClosureOutput" => self.closure_output(frame, index),
            "NodeEvaluateClosure" => self.evaluate_closure(frame, index, out),
            "GeometryNodeClosureToList" => self.closure_to_list(frame,index,out),
            "GeometryNodeCombineList" | "GeometryNodeFieldToList" | "GeometryNodeFilterList" | "GeometryNodeSortList" =>
                self.list_node(frame,index,out),
            "GeometryNodeListLength" | "GeometryNodeListGetItem" => self.list_consumer(frame,index,out),
            "GeometryNodeGetGeometryBundle" | "GeometryNodeSetGeometryBundle" => self.geometry_bundle(frame,index,out),
            "GeometryNodeImportOBJ" => self.import_obj(frame, index),
            "GeometryNodeImportPLY" => self.import_points(frame, index, false),
            "GeometryNodeImportSPZ" => self.import_points(frame, index, true),
            "ShaderNodeRGB" | "NodeCombineBundle" | "NodeSeparateBundle" | "FunctionNodeCombineTransform" | "FunctionNodeSeparateTransform" | "FunctionNodeStringLength" | "FunctionNodeInputString" =>
                self.state_value_node(frame,index,out),
            "GeometryNodeForeachGeometryElementInput" | "GeometryNodeForeachGeometryElementOutput" => self.foreach_node(frame,index,out),
            "NodeGroupInput" => match &frame.parent {
                Some((parent, group)) => {
                    let outer = parent.tree.clone();
                    let target = outer.nodes[*group]
                        .inputs
                        .iter()
                        .find(|s| s.identifier == out.identifier)
                        .context("missing group input")?;
                    if outer.links_to.get(&target.old).is_none_or(Vec::is_empty)
                        && let Some(interface) = self.interface(tree.old).iter().copied()
                            .find(|s| s.string("identifier") == out.identifier)
                        && let Some(value) = self.implicit_input(interface)?
                    {
                        return Ok(value);
                    }
                    self.input(parent, *group, target)
                }
                None => self.root_input(
                    tree.old,
                    out,
                    node.outputs.first().is_some_and(|s| s.old == socket),
                ),
            },
            "NodeReroute" => {
                let input = node.inputs.first().context("reroute input")?;
                // Blender ignores the links leaving a reroute nothing enters.
                ensure!(
                    tree.links_to.get(&input.old).is_some_and(|l| !l.is_empty()),
                    "dangling reroute"
                );
                self.input(frame, index, input)
            }
            "GeometryNodeGroup" => {
                let child = self.group_frame(frame,index)?;
                let inner = child.tree.clone();
                let output = inner.output.context("group without output")?;
                ensure!(
                    inner.nodes[output].flag & NODE_MUTED == 0,
                    "muted group output"
                );
                let target = inner.nodes[output]
                    .inputs
                    .iter()
                    .find(|s| s.identifier == out.identifier)
                    .context("missing group output")?;
                self.input(&child, output, target)
            }
            "GeometryNodeStringJoin" | "FunctionNodeValueToString" | "FunctionNodeStringToValue"
            | "FunctionNodeSetStringCase" | "FunctionNodeSplitString" | "GeometryNodeGetAttributeNames"
            | "GeometryNodeGetGeometryComponent" | "GeometryNodeSetGeometryName" | "GeometryNodeWarning"
            | "GeometryNodeIsViewport" => self.string_node(frame, index, out),
            "GeometryNodeCornersOfFace" | "GeometryNodeCornersOfVertex" | "GeometryNodeCornersOfEdge"
            | "GeometryNodeEdgesOfVertex" | "GeometryNodeEdgesOfCorner" | "GeometryNodeFaceOfCorner"
            | "GeometryNodeVertexOfCorner" | "GeometryNodeOffsetCornerInFace" | "GeometryNodeInputMeshEdgeVertices"
            | "GeometryNodeInputMeshEdgeNeighbors" | "GeometryNodeInputMeshFaceNeighbors"
            | "GeometryNodeInputMeshVertexNeighbors" | "GeometryNodeInputMeshFaceIsPlanar"
            | "GeometryNodeIndexOfNearest" | "GeometryNodeMaterialSelection"
            | "GeometryNodeInputShortestEdgePaths" | "GeometryNodeEdgePathsToSelection"
            | "GeometryNodeOffsetPointInCurve" => self.query_node(frame, index, out),
            "GeometryNodeCurveArc" | "GeometryNodeCurvePrimitiveQuadrilateral" | "GeometryNodeCurveStar"
            | "GeometryNodeCurveSpiral" | "GeometryNodeCurveSetHandles" | "GeometryNodeCurveHandleTypeSelection"
            | "GeometryNodeSetCurveHandlePositions" | "GeometryNodeInputCurveHandlePositions"
            | "GeometryNodeInputInstanceScale" | "GeometryNodeInputInstanceRotation" | "GeometryNodeInstanceTransform"
            | "GeometryNodeSetInstanceTransform" | "GeometryNodeInstancesToPoints" | "GeometryNodeInputInstanceBounds"
            | "GeometryNodeSetPointRadius" | "GeometryNodeSplitToInstances" | "GeometryNodeReplaceMaterial"
            | "GeometryNodeRenameAttribute" | "GeometryNodeGizmoDial" | "GeometryNodeGizmoLinear"
            | "GeometryNodeGizmoTransform" | "GeometryNodeInputVoxelIndex" => self.element_node(frame, index, out),
            "GeometryNodeSortElements" => self.sort_elements(frame, index),
            "FunctionNodeInputSpecialCharacters" => match out.identifier.as_str() {
                "Line Break" => Ok(Value::Text("\n".to_owned())),
                "Tab" => Ok(Value::Text("\t".to_owned())),
                _ => bail!("unknown special character output {}", out.identifier),
            },
            "FunctionNodeReverseString" => {
                let text = self.text(frame, index, "String")?;
                let mut reversed = String::with_capacity(text.len());
                reversed.extend(text.chars().rev());
                Ok(Value::Text(reversed))
            }
            "FunctionNodeTrimString" => {
                let mut text = self.text(frame, index, "String")?;
                let chars = self.text(frame, index, "Characters")?;
                let whitespace = self.bool_input(frame, index, "Whitespace")?;
                let start = self.bool_input(frame, index, "Start")?;
                let end = self.bool_input(frame, index, "End")?;
                let trim = |c: char| chars.contains(c) || whitespace && matches!(c, ' ' | '\t' | '\r' | '\n');
                if end { text.truncate(text.trim_end_matches(trim).len()); }
                if start {
                    let prefix = text.len() - text.trim_start_matches(trim).len();
                    text.drain(..prefix);
                }
                Ok(Value::Text(text))
            }
            "FunctionNodeReplaceString" => {
                let text = self.text(frame, index, "String")?;
                let needle = self.text(frame, index, "Find")?;
                if needle.is_empty() { return Ok(Value::Text(text)); }
                let replacement = self.text(frame, index, "Replace")?;
                let hits = text.matches(&needle).count();
                if hits == 0 { return Ok(Value::Text(text)); }
                let len = text.len() - hits * needle.len();
                ensure!(replacement.len().checked_mul(hits).and_then(|bytes| len.checked_add(bytes))
                    .is_some_and(|bytes| bytes <= i32::MAX as usize), "replaced string exceeds the node string size limit");
                Ok(Value::Text(text.replace(&needle, &replacement)))
            }
            "FunctionNodeSliceString" => {
                let mut text = self.text(frame, index, "String")?;
                let start = self.int_input(frame, index, "Position")?.max(0) as usize;
                let length = self.int_input(frame, index, "Length")?.max(0) as usize;
                let mut chars = text.char_indices();
                let Some((begin, _)) = chars.nth(start) else { return Ok(Value::Text(String::new())); };
                let end = if length == 0 { begin } else { chars.nth(length - 1).map_or(text.len(), |(end, _)| end) };
                text.truncate(end);
                text.drain(..begin);
                Ok(Value::Text(text))
            }
            "FunctionNodeMatchString" => {
                let text = self.text(frame, index, "String")?;
                let key = self.text(frame, index, "Key")?;
                let matched = match self.int_input(frame, index, "Operation")? {
                    0 => text.starts_with(&key), 1 => text.ends_with(&key), 2 => text.contains(&key), _ => false,
                };
                Ok(literal(Scalar::Bool(matched)))
            }
            "FunctionNodeFindInString" => {
                let text = self.text(frame, index, "String")?;
                let needle = self.text(frame, index, "Search")?;
                let value = if needle.is_empty() || text.is_empty() { 0 }
                    else if named(out, "Count") { text.matches(&needle).count() }
                    else {
                        let end = self.int_input(frame, index, "Mode")? == 1;
                        let offset = if end { text.rfind(&needle) } else { text.find(&needle) };
                        text[..offset.unwrap_or(text.len())].chars().count()
                    };
                Ok(literal(Scalar::Int(i32::try_from(value)?)))
            }
            "FunctionNodeInputBool" => Ok(literal(Scalar::Bool(self.storage_int(node, "NodeInputBool", "boolean")? != 0))),
            "FunctionNodeInputInt" => Ok(literal(Scalar::Int(self.storage_int(node, "NodeInputInt", "integer")? as i32))),
            "FunctionNodeInputMenu" => Ok(literal(Scalar::Int(self.storage_int(node, "NodeInputMenu", "value")? as i32))),
            "FunctionNodeInputColor" | "FunctionNodeInputVector" | "FunctionNodeInputRotation" => {
                let storage = self.file.get(node.old).and_then(|raw| raw.follow("storage"))
                    .context("missing input node storage")?;
                match storage.ty() {
                    "NodeInputColor" => Ok(Value::Color(storage.floats::<4>("color"))),
                    "NodeInputVector" if out.type_code == 1 && storage.int("dimensions") == 3 => {
                        Ok(literal(Scalar::Vector(storage.floats::<3>("vector"))))
                    }
                    "NodeInputRotation" => Ok(Value::Rotation(euler(storage.floats::<3>("rotation_euler")))),
                    _ => bail!("unsupported input socket {}", out.idname),
                }
            }
            "GeometryNodeInputObject" => Ok(Value::Object(node.id)),
            "GeometryNodeInputCollection" => Ok(Value::Collection(node.id)),
            "GeometryNodeInputMaterial" => Ok(Value::Material(node.id)),
            "GeometryNodeInputImage" => Ok(Value::Image(node.id)),
            "GeometryNodeInputFont" => Ok(Value::Font(node.id)),
            "GeometryNodeInputActiveCamera" => Ok(Value::Object(crate::blend_bridge::source_scene(self.file).map_or(0, |scene| scene.ptr("camera")))),
            "GeometryNodeAttributeDomainSize" => {
                use self::simzone_components::{self as components, Component};
                let component = node.custom1;
                let geometry = self.geo(frame, index, &["Geometry"])?;
                let count = geometry.as_deref().map_or(0, |g| {
                    if component == 2 {
                        return g.instances.as_ref().map_or(0, |i| i.handles.len());
                    }
                    let kind = match component {
                        0 => Component::Mesh, 1 => Component::Points, 4 => Component::Curves,
                        6 => Component::Layers, _ => return 0,
                    };
                    let Some(data) = std::iter::once(g).chain(g.components.iter().map(Rc::as_ref))
                        .find(|data| components::has_component(data) && components::kind(data) == kind)
                    else { return 0; };
                    match (kind, out.identifier.as_str()) {
                        (Component::Mesh | Component::Points | Component::Curves, "Point Count") => data.positions.len(),
                        (Component::Mesh, "Edge Count") => data.edges.len(),
                        (Component::Mesh, "Face Count") => data.face_count(),
                        (Component::Mesh, "Face Corner Count") => data.corner_verts.len(),
                        (Component::Curves, "Spline Count") => data.curves.as_ref().map_or(0, |c| c.ends.len()),
                        (Component::Layers, "Layer Count") => data.layers.as_ref().map_or(0, |c| c.rows.len()),
                        _ => 0,
                    }
                });
                Ok(literal(Scalar::Int(i32::try_from(count)?)))
            }
            "GeometryNodeInputPosition" => field(Field::Position),
            "GeometryNodeInputNormal" => {
                if named(out, "True Normal") { field(Field::TrueNormal) }
                else {
                    ensure!(named(out, "Normal"), "unsupported normal output");
                    field(if node.custom1 != 0 { Field::LegacyNormal } else { Field::Normal })
                }
            }
            "GeometryNodeInputIndex" => field(Field::Index),
            "GeometryNodeInputID" => field(Field::IdOrIndex),
            "GeometryNodeCurveLength" | "GeometryNodeCurveOfPoint" | "GeometryNodeCurveEndpointSelection"
            | "GeometryNodeInputCurveTilt" | "GeometryNodeInputRadius" | "GeometryNodeInputSplineCyclic"
            | "GeometryNodeInputSplineResolution" | "GeometryNodeInputTangent" | "GeometryNodePointsOfCurve"
            | "GeometryNodeSampleCurve" | "GeometryNodeSplineLength" | "GeometryNodeSplineParameter" =>
                self.curve_field_node(frame, index, out),
            "GeometryNodeInputShadeSmooth" => field(Field::Builtin(gn_field_ops::Builtin::ShadeSmooth)),
            "GeometryNodeInputEdgeSmooth" => field(Field::Builtin(gn_field_ops::Builtin::EdgeSmooth)),
            "GeometryNodeInputMaterialIndex" => field(Field::Builtin(gn_field_ops::Builtin::MaterialIndex)),
            "GeometryNodeInputMeshEdgeAngle" => field(Field::Builtin(gn_field_ops::Builtin::EdgeAngle {
                signed: named(out, "Signed Angle"),
            })),
            "GeometryNodeInputMeshFaceArea" => field(Field::Builtin(gn_field_ops::Builtin::FaceArea)),
            "GeometryNodeInputMeshIsland" => field(Field::Builtin(gn_field_ops::Builtin::Island {
                count: named(out, "Island Count"),
            })),
            "GeometryNodeAccumulateField" | "GeometryNodeFieldAtIndex" | "GeometryNodeFieldOnDomain"
            | "GeometryNodeFieldMinAndMax" | "GeometryNodeFieldAverage" | "GeometryNodeFieldVariance" =>
                self.domain_node(frame, index, out),
            "ShaderNodeVectorRotate" => self.vector_rotate_node(frame, index),
            "ShaderNodeTexImage" if self.shader_images.contains_key(&node.old) => {
                gn_pixels::image_output(self, frame, index, out, self.shader_images[&node.old].clone())
            }
            "FunctionNodeIntegerMath" | "FunctionNodeBitMath" | "ShaderNodeVectorMath" | "FunctionNodeCompare"
            | "FunctionNodeHashValue" | "FunctionNodeSeparateColor" | "FunctionNodeCombineColor"
            | "FunctionNodeQuaternionToRotation" | "FunctionNodeRotationToQuaternion" | "FunctionNodeRotateEuler"
            | "FunctionNodeAlignEulerToVector" | "FunctionNodeSeparateMatrix" | "FunctionNodeTransposeMatrix"
            | "FunctionNodeMatrixDeterminant" | "FunctionNodeProjectPoint" | "FunctionNodeGetVectorComponent"
            | "ShaderNodeMixRGB" | "ShaderNodeGamma" | "ShaderNodeBlackbody" | "ShaderNodeRGBCurve"
            | "ShaderNodeVectorCurve" | "ShaderNodeValue" | "ShaderNodeTexGradient" | "ShaderNodeTexWhiteNoise"
            | "ShaderNodeTexChecker" | "ShaderNodeTexBrick" | "ShaderNodeTexMagic" | "FunctionNodeCombineMatrix"
            | "FunctionNodeMatrixSVD" | "FunctionNodeAxesToRotation" =>
                self.value_node(frame, index, out),
            "FunctionNodeAlignRotationToVector" | "FunctionNodeInvertMatrix" |
            "FunctionNodeMatrixMultiply" | "FunctionNodeRotateRotation" |
            "FunctionNodeTransformDirection" | "FunctionNodeTransformPoint" =>
                self.transform_value_node(frame, index, out),
            "GeometryNodeInputNamedAttribute" | "ShaderNodeMath"
            | "ShaderNodeSeparateXYZ" | "ShaderNodeCombineXYZ"
            | "ShaderNodeMapRange" | "ShaderNodeClamp"
            | "FunctionNodeBooleanMath" | "FunctionNodeRotateVector" | "FunctionNodeFloatToInt"
            | "ShaderNodeMix" => self.compute_numeric_node(frame, index, out),
            "ShaderNodeTexWave" | "ShaderNodeTexVoronoi" | "ShaderNodeTexGabor" | "ShaderNodeRadialTiling" | "ShaderNodeFloatCurve"
            | "ShaderNodeValToRGB" | "FunctionNodeEulerToRotation" | "FunctionNodeRotationToEuler"
            | "FunctionNodeAxisAngleToRotation" | "FunctionNodeRotationToAxisAngle"
            | "FunctionNodeInvertRotation" | "FunctionNodeRandomValue" | "ShaderNodeTexNoise" =>
                self.compute_procedural_node(frame, index, out),
            "GeometryNodeSwitch" | "GeometryNodeIndexSwitch" | "GeometryNodeMenuSwitch"
            | "GeometryNodeBlurAttribute" => self.compute_switch_blur_node(frame, index, out),
            _ => self.geometry_node(frame, index, out),
        }
    }

    #[inline(never)]
    fn compute_numeric_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let field = |f: Field| Ok(Value::Field(Rc::new(f)));
        match node.idname.as_str() {
            "FunctionNodeFloatToInt" => {
                let round: fn(f32) -> f32 = match node.custom1 {
                    0 => f32::round,
                    1 => f32::floor,
                    2 => f32::ceil,
                    3 => f32::trunc,
                    _ => bail!("invalid Float to Integer rounding mode"),
                };
                field(Field::FloatToInt(round, self.field(frame, index, &["Float"])?))
            }
            "GeometryNodeInputNamedAttribute" => {
                if named(out,"Exists") {
                    return field(Field::AttributeExists(self.text(frame,index,"Name")?));
                }
                ensure!(named(out, "Attribute"), "unsupported attribute output");
                let kind =
                    match self.storage_int(node, "NodeGeometryInputNamedAttribute", "data_type")? {
                        47 | 6 => {
                            let name=self.text(frame,index,"Name")?;
                            ensure!(!name.starts_with('.'),"unsupported color attribute name");
                            return field(simzone_values::color_attribute(&name));
                        }
                        10 => Kind::Float,
                        11 => Kind::Int,
                        48 => Kind::Vector,
                        50 => Kind::Bool,
                        20 => Kind::Matrix,
                        52 => {
                            let name = self.text(frame, index, "Name")?;
                            ensure!(!name.starts_with('.'), "unsupported attribute name");
                            return Ok(Value::Field(gn_math::quaternion_attribute(&name)));
                        }
                        _ => bail!("unsupported attribute type"),
                    };
                let name = self.text(frame, index, "Name")?;
                // Internal names are hidden from nodes, and custom normals
                // are not modelled.
                ensure!(
                    !name.starts_with('.') && name != "custom_normal",
                    "unsupported attribute name"
                );
                field(Field::Attribute(name, kind))
            }
            "ShaderNodeMath" => {
                let op = i32::from(node.custom1);
                let arity = math_arity(op).context("unsupported math operation")?;
                let mut args = Vec::with_capacity(arity);
                for id in &["Value", "Value_001", "Value_002"][..arity] {
                    args.push(self.field(frame, index, &[id])?);
                }
                field(Field::Math(op, node.custom2 != 0, args))
            }
            "ShaderNodeSeparateXYZ" => {
                let axis = ["X", "Y", "Z"]
                    .iter()
                    .position(|axis| named(out, axis))
                    .context("unsupported axis")?;
                field(Field::Separate(
                    axis,
                    self.field(frame, index, &["Vector"])?,
                ))
            }
            "ShaderNodeCombineXYZ" => field(Field::Combine([
                self.field(frame, index, &["X"])?,
                self.field(frame, index, &["Y"])?,
                self.field(frame, index, &["Z"])?,
            ])),
            "ShaderNodeMapRange" => {
                ensure!(
                    self.storage_int(node, "NodeMapRange", "data_type")? == 10
                        && named(out, "Result"),
                    "unsupported map range type"
                );
                let interpolation =
                    self.storage_int(node, "NodeMapRange", "interpolation_type")? as i32;
                ensure!((0..=3).contains(&interpolation), "unsupported map range");
                let clamp = self.storage_int(node, "NodeMapRange", "clamp")? != 0;
                let args = [
                    self.field(frame, index, &["Value"])?,
                    self.field(frame, index, &["From Min", "From_Min"])?,
                    self.field(frame, index, &["From Max", "From_Max"])?,
                    self.field(frame, index, &["To Min", "To_Min"])?,
                    self.field(frame, index, &["To Max", "To_Max"])?,
                    self.field(frame, index, &["Steps"])?,
                ];
                field(Field::MapRange {
                    interpolation,
                    clamp,
                    args,
                })
            }
            "ShaderNodeClamp" => {
                ensure!(matches!(node.custom1, 0 | 1), "unsupported clamp");
                field(Field::Clamp(
                    node.custom1 == 1,
                    [
                        self.field(frame, index, &["Value"])?,
                        self.field(frame, index, &["Min"])?,
                        self.field(frame, index, &["Max"])?,
                    ],
                ))
            }
            "FunctionNodeBooleanMath" => {
                ensure!(
                    (0..=8).contains(&node.custom1),
                    "unsupported boolean operation"
                );
                // Not has a single operand.
                let second = if node.custom1 == 2 {
                    Rc::new(Field::Const(Scalar::Bool(false)))
                } else {
                    self.field(frame, index, &["Boolean_001"])?
                };
                field(Field::BoolMath(
                    i32::from(node.custom1),
                    self.field(frame, index, &["Boolean"])?,
                    second,
                ))
            }
            "FunctionNodeRotateVector" => {
                let rotation_socket = find_input(node, &["Rotation"])?;
                let rotation = self.input(frame,index,rotation_socket)?;
                let vector = self.field(frame,index,&["Vector"])?;
                match rotation {
                    Value::Rotation(q) => field(Field::RotateVector(q,vector)),
                    Value::Field(f) => field(Field::VectorRotate {
                        center: Rc::new(Field::Const(Scalar::Vector([0.;3]))),
                        vector, rotation: gn_field_ops::VectorRotation::Euler(f), invert: false,
                    }),
                    _ => bail!("unsupported rotation input"),
                }
            }
            "ShaderNodeMix" => {
                let ty="NodeShaderMix";
                let (kind,a,b)=match self.storage_int(node,ty,"data_type")? {
                    0=>(Kind::Float,"A_Float","B_Float"),
                    1=>(Kind::Vector,"A_Vector","B_Vector"),
                    2 => return self.color_mix_node(frame, index),
                    14 => return self.mix_rotation_node(frame, index),
                    _=>bail!("unsupported Mix type"),
                };
                let factor = if a == "A_Vector" && self.storage_int(node, ty, "factor_mode")? == 1 {
                    "Factor_Vector"
                } else {
                    "Factor_Float"
                };
                field(Field::Mix {
                    kind,
                    factor:self.field(frame,index,&[factor,"Factor"])?,
                    a:self.field(frame,index,&[a,"A"])?,
                    b:self.field(frame,index,&[b,"B"])?,
                    clamp_factor:self.storage_int(node,ty,"clamp_factor")?!=0,
                    clamp_result:self.storage_int(node,ty,"clamp_result")?!=0,
                })
            }
            other => bail!("unsupported numeric node {other}"),
        }
    }

    #[inline(never)]
    fn compute_procedural_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let tree = &frame.tree;
        let field = |f: Field| Ok(Value::Field(Rc::new(f)));
        match node.idname.as_str() {
            "ShaderNodeTexWave" | "ShaderNodeTexVoronoi" | "ShaderNodeTexGabor" | "ShaderNodeRadialTiling" =>
                self.procedural_texture(frame, index, out),
            "ShaderNodeFloatCurve" => {
                let map=self.file.get(node.old).and_then(|n|n.follow("storage"))
                    .filter(|m|m.ty()=="CurveMapping").context("missing Float Curve mapping")?;
                let curve=ba_blend::hair::curve::read(map).context("invalid Float Curve mapping")?;
                field(Field::FloatCurve(Rc::new(curve),self.field(frame,index,&["Factor"])?,self.field(frame,index,&["Value"])?))
            }
            "ShaderNodeValToRGB" => {
                let ramp=node.color_ramp().context("missing color ramp")?;
                let factor=self.field(frame,index,&["Fac","Factor"])?;
                let ramp=Rc::new(super::super::ramp::Evaluator::new(ramp)?);
                if named(out,"Alpha"){field(Field::ColorRamp(ramp,factor,true))}
                else{field(Field::Color(Rc::new(Field::ColorRamp(ramp.clone(),factor.clone(),false)),
                    Rc::new(Field::ColorRamp(ramp,factor,true))))}
            }
            "FunctionNodeEulerToRotation" => {
                let angles = self.field(frame,index,&["Euler"])?;
                if !self.is_const(&angles) { return Ok(Value::Field(angles)); }
                let Scalar::Vector(v) = self.constant(&angles)? else { bail!("expected Euler angles"); };
                Ok(Value::Rotation(euler(v)))
            }
            "FunctionNodeRotationToEuler" => match self.input(frame,index,find_input(node,&["Rotation"])?)? {
                Value::Field(angles) => field(Field::RotationMap(gn_field_ops::RotationMap::Canonical, angles)),
                Value::Rotation(q) => Ok(literal(Scalar::Vector(gn_field_ops::rotation_angles(q)))),
                _ => bail!("expected Rotation input"),
            },
            "FunctionNodeAxisAngleToRotation" => {
                let axis=self.vector_input(frame,index,"Axis")?.normalize_or_zero();
                let angle=self.float_input(frame,index,"Angle")?;
                Ok(Value::Rotation(if axis==Vec3::ZERO {Quat::IDENTITY}else{Quat::from_axis_angle(axis,angle)}))
            }
            "FunctionNodeRotationToAxisAngle" => {
                let rotation = self.rotation_input(frame, index, "Rotation")?;
                let (axis, angle) = if rotation.x == 0. && rotation.y == 0. && rotation.z == 0. {
                    (Vec3::Y, if rotation.w < 0. { std::f32::consts::TAU } else { 0. })
                } else { rotation.to_axis_angle() };
                Ok(literal(if named(out,"Angle"){Scalar::Float(angle)}else{Scalar::Vector(axis.to_array())}))
            }
            "FunctionNodeInvertRotation" => Ok(Value::Rotation(self.rotation_input(frame,index,"Rotation")?.inverse())),
            "FunctionNodeRandomValue" => {
                let kind = match self.storage_int(node, "NodeRandomValue", "data_type")? {
                    10 => Kind::Float,
                    11 => Kind::Int,
                    48 => Kind::Vector,
                    50 => Kind::Bool,
                    _ => bail!("unsupported random type"),
                };
                let id = if self.file.get(frame.tree.old).is_some_and(|tree| tree.int("type") == 1) {
                    self.field(frame, index, &["ID"])?
                } else { self.field_or(frame, index, "ID", Field::IdOrIndex)? };
                let seed = self.field(frame, index, &["Seed"])?;
                let (min, max) = match kind {
                    Kind::Bool => (
                        self.field(frame, index, &["Probability"])?,
                        Rc::new(Field::Const(Scalar::Bool(true))),
                    ),
                    _ => (
                        self.field(frame, index, &["Min"])?,
                        self.field(frame, index, &["Max"])?,
                    ),
                };
                field(Field::RandomValue {
                    kind,
                    min,
                    max,
                    id,
                    seed,
                })
            }
            "ShaderNodeTexNoise" => {
                let color = named(out, "Color");
                ensure!(color || named(out,"Fac") || named(out,"Factor"),"unsupported noise output");
                let dimensions = self.storage_int(node, "NodeTexNoise", "dimensions")?;
                ensure!(
                    (1..=4).contains(&dimensions),
                    "unsupported noise dimensions"
                );
                let dimensions = dimensions as usize;
                let noise_type = self.storage_int(node, "NodeTexNoise", "type")? as i32;
                ensure!((0..=4).contains(&noise_type), "unsupported noise type");
                let normalize = self.storage_int(node, "NodeTexNoise", "normalize")? != 0;
                let input_or = |interp: &mut Self, id: &str, default: f32| -> Result<Rc<Field>> {
                    match find_input(node, &[id]) {
                        Ok(socket) if !tree.links_to.get(&socket.old).is_none_or(Vec::is_empty) => {
                            let value = interp.field(frame, index, &[id])?;
                            Ok(value)
                        }
                        Ok(socket) => match &socket.default {
                            SocketValue::Float(v) => Ok(Rc::new(Field::Const(Scalar::Float(*v)))),
                            _ => Ok(Rc::new(Field::Const(Scalar::Float(default)))),
                        },
                        Err(_) => Ok(Rc::new(Field::Const(Scalar::Float(default)))),
                    }
                };
                let vector = if dimensions == 1 {
                    Rc::new(Field::Const(Scalar::Vector([0.0; 3])))
                } else if find_input(node, &["Vector"])
                    .ok()
                    .is_some_and(|socket| tree.links_to.get(&socket.old).is_none_or(Vec::is_empty))
                {
                    Rc::new(Field::Position)
                } else {
                    self.field(frame, index, &["Vector"])?
                };
                let w = input_or(self, "W", 0.0)?;
                let scale = input_or(self, "Scale", 5.0)?;
                let detail = input_or(self, "Detail", 2.0)?;
                let roughness = input_or(self, "Roughness", 0.5)?;
                let lacunarity = input_or(self, "Lacunarity", 2.0)?;
                let offset = input_or(self, "Offset", 0.0)?;
                let gain = input_or(self, "Gain", 1.0)?;
                let distortion = input_or(self, "Distortion", 0.0)?;
                let noise = Field::Noise { dimensions, noise_type, normalize, color, vector, w, scale, detail, roughness, lacunarity, offset, gain, distortion };
                if color { field(Field::Color(Rc::new(noise),Rc::new(Field::Const(Scalar::Float(1.0))))) }
                else { field(noise) }
            }
            _ => unreachable!("procedural node dispatch"),
        }
    }

    #[inline(never)]
    fn compute_switch_blur_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let field = |f: Field| Ok(Value::Field(Rc::new(f)));
        match node.idname.as_str() {
            "GeometryNodeSwitch" => {
                let condition = self.field(frame, index, &["Switch"])?;
                if self.is_const(&condition) {
                    let Scalar::Bool(condition) = self.constant(&condition)? else {
                        bail!("expected a boolean switch");
                    };
                    let socket = find_input(node, &[if condition { "True" } else { "False" }])?;
                    return self.input(frame, index, socket);
                }
                let a = self.input(frame,index,find_input(node,&["False"])?)?;
                let b = self.input(frame,index,find_input(node,&["True"])?)?;
                let choose = |kind,if_false,if_true| Rc::new(Field::Switch { kind, condition:condition.clone(), if_false, if_true });
                if out.type_code == 2 {
                    let (a,alpha_a) = simzone_values::color_fields(a)?;
                    let (b,alpha_b) = simzone_values::color_fields(b)?;
                    field(Field::Color(choose(Kind::Vector,a,b),choose(Kind::Float,alpha_a,alpha_b)))
                } else {
                    let (kind,a) = field_item(out,a)?;
                    let (_,b) = field_item(out,b)?;
                    Ok(Value::Field(choose(kind,a,b)))
                }
            }
            "GeometryNodeIndexSwitch" => {
                ensure!(named(out, "Output"), "unsupported index switch output");
                let items = node.inputs.iter().filter(|s| {
                    s.flag & SOCK_UNAVAIL == 0 && s.identifier.starts_with("Item_")
                });
                let index_field = self.field(frame, index, &["Index"])?;
                if self.is_const(&index_field) {
                    let Scalar::Int(selected) = self.constant(&index_field)? else {
                        bail!("expected an integer switch index");
                    };
                    return match usize::try_from(selected).ok().and_then(|i| items.clone().nth(i)) {
                        Some(socket) => self.input(frame, index, socket),
                        None if out.type_code == 16 => Ok(Value::Matrix(Mat4::ZERO)),
                        None => default_value(out),
                    };
                }
                let values = items.map(|item| self.input(frame,index,item)).collect::<Result<Vec<_>>>()?;
                let choose = |kind,items| Rc::new(Field::IndexSwitch { kind, index:index_field.clone(), items });
                if out.type_code == 2 {
                    let (rgb,alpha) = values.into_iter().map(simzone_values::color_fields)
                        .collect::<Result<Vec<_>>>()?.into_iter().unzip();
                    return field(Field::Color(choose(Kind::Vector,rgb),choose(Kind::Float,alpha)));
                }
                let kind = if out.type_code == 14 { Kind::Vector }
                    else { socket_kind(out).context("switch index cannot be a field for this socket type")? };
                let values = values.into_iter().map(|v| Ok(field_item(out,v)?.1)).collect::<Result<Vec<_>>>()?;
                Ok(Value::Field(choose(kind,values)))
            }
            "GeometryNodeMenuSwitch" => {
                let menu = self.field(frame, index, &["Menu"])?;
                let Scalar::Int(selected) = self.constant(&menu)? else {
                    bail!("expected a constant menu item");
                };
                let item_id = format!("Item_{selected}");
                if out.type_code == 4 && !named(out, "Output") {
                    return Ok(literal(Scalar::Bool(out.identifier == item_id)));
                }
                match node.inputs.iter().find(|s| s.identifier == item_id && s.flag & SOCK_UNAVAIL == 0) {
                    Some(socket) => self.input(frame, index, socket),
                    None => default_value(out),
                }
            }
            "GeometryNodeBlurAttribute" => {
                ensure!(named(out, "Value"), "unsupported blur output");
                let kind = match node.custom1 {
                    10 => Kind::Float,
                    11 => Kind::Int,
                    48 => Kind::Vector,
                    _ => bail!("unsupported blur data type"),
                };
                let iterations_field = self.field(frame, index, &["Iterations"])?;
                let Scalar::Int(iterations) = self.constant(&iterations_field)? else {
                    bail!("unsupported blur iterations");
                };
                let value = convert(self.field(frame, index, &["Value"])?, kind);
                let weight = convert(self.field(frame, index, &["Weight"])?, Kind::Float);
                field(Field::Blur {
                    kind,
                    value,
                    weight,
                    iterations,
                })
            }
            _ => unreachable!("switch/blur node dispatch"),
        }
    }

    /// Split a surface target by its Group ID field, so that each query only
    /// searches the elements sharing its Sample Group ID.
    fn surface_groups(&mut self, frame: &Rc<Frame>, index: usize, geo: &Rc<Geo>, element: i64)
        -> Result<Option<(Rc<SurfaceTree>, Option<Rc<Vec<[usize; 3]>>>, Option<Rc<SurfaceGroups>>)>> {
        let node = &frame.tree.nodes[index];
        let grouped = if node.input("Group ID").is_some() && node.input("Sample Group ID").is_some() {
            let target = convert(self.field(frame, index, &["Group ID"])?, Kind::Int);
            let sample = convert(self.field(frame, index, &["Sample Group ID"])?, Kind::Int);
            let zero = |interp: &mut Self, field: &Rc<Field>| -> Result<bool> {
                Ok(interp.is_const(field) && interp.constant(field)? == Scalar::Int(0))
            };
            (!(zero(self, &target)? && zero(self, &sample)?)).then_some((target, sample))
        } else {
            None
        };
        let Some((tree, corners)) = self.surface_tree(geo, element, true)? else { return Ok(None) };
        let Some((target, sample)) = grouped else { return Ok(Some((tree, corners, None))) };
        let domain = match element {
            0 => Domain::Point,
            1 => Domain::Edge,
            _ => Domain::Face,
        };
        let ids = FieldEval::shared(geo, domain, self.remaining, &mut self.normals).eval(&target)?;
        let ids = gn_math::ints(&ids)?;
        let tris = tree.triangles();
        let mut face_of_corner = Vec::new();
        if element == 2 {
            face_of_corner = vec![0u32; geo.corner_verts.len()];
            for face in 0..geo.face_count() {
                face_of_corner[geo.face(face)].fill(face as u32);
            }
        }
        let mut members = std::collections::BTreeMap::<i32, Vec<u32>>::new();
        for tri in 0..tris.len() {
            let element = match (element, corners.as_deref()) {
                (2, Some(corners)) => face_of_corner[corners[tri][0]] as usize,
                _ => tri,
            };
            members.entry(ids[element]).or_default().push(tri as u32);
        }
        let mut trees = std::collections::BTreeMap::new();
        for (id, members) in members {
            charge(self.remaining, members.len())?;
            let group = SurfaceTree::from_triangles(geo.clone(), members.iter().map(|&t| tris[t as usize]).collect())
                .context("invalid surface topology")?;
            trees.insert(id, (group, members));
        }
        Ok(Some((tree, corners, Some(Rc::new(SurfaceGroups { trees, sample })))))
    }

    fn text(&mut self, frame: &Rc<Frame>, node: usize, id: &str) -> Result<String> {
        let tree = frame.tree.clone();
        let socket = find_input(&tree.nodes[node], &[id])?;
        match self.input(frame, node, socket)? {
            Value::Text(text) => Ok(text),
            _ => bail!("expected a string input"),
        }
    }

    fn int_input(&mut self, frame: &Rc<Frame>, node: usize, id: &str) -> Result<i32> {
        let field = self.field(frame, node, &[id])?;
        match self.constant(&field)? {
            Scalar::Int(n) => Ok(n),
            _ => bail!("expected integer input {id}"),
        }
    }

    fn float_input(&mut self, frame: &Rc<Frame>, node: usize, id: &str) -> Result<f32> {
        let field = self.field(frame, node, &[id])?;
        match self.constant(&field)? {
            Scalar::Float(n) => Ok(n),
            _ => bail!("expected float input {id}"),
        }
    }

    fn bool_input(&mut self, frame: &Rc<Frame>, node: usize, id: &str) -> Result<bool> {
        let field = self.field(frame, node, &[id])?;
        match self.constant(&field)? {
            Scalar::Bool(v) => Ok(v),
            _ => bail!("expected boolean input {id}"),
        }
    }

    fn rotation_input(&mut self, frame: &Rc<Frame>, index: usize, id: &str) -> Result<Quat> {
        let tree = frame.tree.clone();
        match self.input(frame, index, find_input(&tree.nodes[index], &[id])?)? {
            Value::Rotation(q) => Ok(q),
            Value::Field(f) if self.is_const(&f) => match self.constant(&f)? {
                Scalar::Vector(v) => Ok(euler(v)),
                _ => bail!("expected rotation input {id}"),
            },
            _ => bail!("expected rotation input {id}"),
        }
    }

    fn vector_input(&mut self, frame: &Rc<Frame>, node: usize, id: &str) -> Result<Vec3> {
        let field = self.field(frame, node, &[id])?;
        match self.constant(&field)? {
            Scalar::Vector(v) => Ok(Vec3::from_array(v)),
            _ => bail!("expected vector input {id}"),
        }
    }

    fn world(&mut self, object: u64) -> Result<Mat4> {
        let base=self.context
            .and_then(|ctx| ctx.worlds.get(&object).copied())
            .or_else(|| self.file.object_world(object).map(|m|Mat4::from_cols_array_2d(&m)))
            .context("missing object transform")?;
        if self.simulation.is_none(){return Ok(base);}
        self.simulation_world(object,base)
    }

    fn geometry_of_object(&mut self, object: u64) -> Result<Option<Rc<Geo>>> {
        if object == 0 { return Ok(None); }
        let value = self.file.get(object).filter(|value|value.ty()=="Object").context("missing object")?;
        if matches!(value.int("type"),0|30) && grease_nodes::has_nodes(value) {
            let context=self.context.context("missing target Geometry Nodes evaluation context")?;
            let frame=self.simulation.as_ref().map(|s|s.frame).unwrap_or(saved_frame(self.file)?);
            return Ok(grease_nodes::object_geometry(self.file,object,frame.floor() as i32,context,self.remaining)?.map(Rc::new));
        }
        if value.int("type") == 0 {
            if value.int("transflag")&(1<<8)!=0 && value.ptr("instance_collection")!=0 {
                let instances=self.collection_instances(value.ptr("instance_collection"),None,false,&mut Vec::new())?;
                return Ok(Some(Rc::new(Geo{instances:Some(instances),complete:true,..Geo::default()})));
            }
            return Ok(None);
        }
        let file = self.file;
        let context=self.context;
        if value.int("type") == 27 {
            let data = value.follow("data").context("missing Curves data")?;
            let mut geo = gn_surface_curves::read_controls(data,self.remaining)?;
            if value.ptr("modifiers.first") != 0 {
                let context = context.context("missing target Curves evaluation context")?;
                let target = context.objects.iter().find(|o|o.old==object).context("missing Curves object")?;
                ensure!(!context.active.borrow().contains(&object),"cyclic Curves object info dependency");
                context.active.borrow_mut().push(object);
                let result = (|| -> Result<Geo> {
                    for modifier in target.modifiers.iter().filter(|m|super::modifier_visible(file,m)) {
                        ensure!(modifier.kind=="NODES","unsupported Curves target modifier");
                        geo = evaluate(file,modifier.old,Input::Geo(Box::new(geo)),self.remaining,Some(context),object)
                            .context("target Curves modifier has no node group")??;
                    }
                    Ok(geo)
                })();
                context.active.borrow_mut().pop();
                geo = result?;
            }
            return Ok(Some(Rc::new(geo)));
        }
        if value.int("type")==29 && value.ptr("modifiers.first")==0 {
            let volume=value.follow("data").context("missing Volume data")?;
            let packed = volume.ptr("packedfile") != 0;
            ensure!(packed || simzone::external_reads_allowed(), "external OpenVDB access is disabled in file scripts");
            let path = context.and_then(|ctx| ctx.simzone_dir);
            ensure!(packed || path.is_some(), "external OpenVDB requires a saved scene directory");
            let frame = self.simulation.as_ref().map_or_else(|| saved_frame(file), |s| Ok(s.frame))?;
            let limit = simzone::volume_limit(*self.remaining);
            let bytes = path.filter(|_| simzone::external_reads_allowed())
                .and_then(|path| super::super::surface::volume_file_bytes(path, volume, frame.floor() as i32, limit));
            if packed && bytes.is_none() {
                return Ok(Some(Rc::new(Geo { complete: true, ..Geo::default() })));
            }
            let bytes = bytes.with_context(||format!("cannot read OpenVDB grids on '{}'",value.id_name()))?;
            charge(self.remaining,bytes.len().div_ceil(12))?;
            let materials=volume.pointers("mat").take(volume.int("totcol").clamp(0,32767) as usize).collect();
            return Ok(Some(Rc::new(Geo{
                volume: Some(gn_volume::VolumeComponent::Archive {
                    bytes:bytes.into(),source:Some(value.id_name().into()),
                }),
                materials, complete: true, ..Geo::default()
            })));
        }
        if value.int("type")==30 && value.ptr("modifiers.first")==0 {
            let frame=self.simulation.as_ref().map(|s|s.frame).unwrap_or(saved_frame(file)?);
            let (file,context)=(self.file,self.context);
            return Ok(Some(Rc::new(simzone_layers::read_layers(file,value,frame.floor() as i32,1,self.remaining,|id|
                context.and_then(|ctx|ctx.worlds.get(&id).copied())
                    .or_else(||file.object_world(id).map(|m|Mat4::from_cols_array_2d(&m))))?)));
        }
        let geometry = if let Some(context)=context {
            let target=context.objects.iter().find(|o|o.old==object);
            let authored=target.is_some_and(|o|!o.modifiers.iter().any(|m|m.show_render));
            if value.int("type")==1 {
                let mut mesh=super::target_mesh(file,object,self.remaining,context)?;
                super::stack_geometry::edges(&mut mesh)?;
                let slots;
                let materials=if let Some(slots)=mesh.evaluated_material_slots.as_deref() { slots } else {
                    slots=target.map_or_else(Vec::new,|o|o.material_slots.iter().map(|m|m.material).collect());
                    &slots
                };
                Geo::from_mesh(file,&mesh,materials,authored)?
            } else {
                geo_from_render(&super::target_geometry(file,object,self.remaining,context)?,None)?
            }
        } else {
            ensure!(value.int("type")==1&&value.ptr("modifiers.first")==0,"missing target evaluation context");
            let mut mesh=file.mesh(value.ptr("data"))?;
            if file.get(mesh.old).is_some_and(|data|data.ptr("key")!=0) {
                mesh.positions=super::super::shapes::positions_for_object(file,object,&mesh,saved_frame(file)?)?.into();
            }
            super::stack_geometry::edges(&mut mesh)?;
            Geo::from_mesh(file,&mesh,&mesh_materials(file,mesh.old)?,true)?
        };
        charge(self.remaining,geometry.size())?;
        Ok(Some(Rc::new(geometry)))
    }

    fn object_instance(&mut self, object: u64) -> Result<Option<Rc<Geo>>> {
        let mut geo = self.geometry_of_object(object)?;
        Rc::make_mut(geo.get_or_insert_with(||Rc::new(Geo::default()))).instance_origin=object;
        Ok(geo)
    }

    fn collection_instances(
        &mut self, collection: u64, relative: Option<Mat4>, reset: bool, stack: &mut Vec<u64>,
    ) -> Result<mesh_nodes::Instances> {
        ensure!(stack.len()<64&&!stack.contains(&collection),"cyclic collection");
        stack.push(collection);
        let value=self.file.get(collection).filter(|v|v.ty()=="Collection").context("missing collection")?;
        let origin=Vec3::from_array(value.floats::<3>("instance_offset"));
        let mut members:Vec<_>=value.list("children").filter_map(|item|item.follow("collection")).map(|v|(true,v)).collect();
        members.extend(value.list("gobject").filter_map(|item|item.follow("ob")).map(|v|(false,v)));
        members.sort_by(|a,b|natural_name_order(a.1.id_name(), b.1.id_name()));
        charge(self.remaining,members.len())?;
        let mut instances=mesh_nodes::Instances {
            handles:Vec::with_capacity(members.len()),
            transforms:Vec::with_capacity(members.len()),
            references:Vec::with_capacity(members.len()),
            attrs:Vec::new(),
        };
        for (is_collection, child) in members {
            let (geometry, world)=if is_collection {
                let child_instances=self.collection_instances(child.old(),None,false,stack)?;
                (Some(Rc::new(Geo {
                    instances:Some(child_instances), complete:true,..Geo::default()
                })),Mat4::from_translation(Vec3::from_array(child.floats::<3>("instance_offset"))))
            } else if child.int("type")==0 && child.int("transflag")&(1<<8)!=0
                && child.ptr("instance_collection")!=0 && !grease_nodes::has_nodes(child)
            {
                let child_instances=self.collection_instances(child.ptr("instance_collection"),None,false,stack)?;
                (Some(Rc::new(Geo{instances:Some(child_instances),instance_origin:child.old(),complete:true,..Geo::default()})),
                    self.world(child.old())?)
            } else {
                (self.object_instance(child.old())?,self.world(child.old())?)
            };
            let transform=if reset { Mat4::IDENTITY }
                else if let Some(relative)=relative {relative*world}
                else {Mat4::from_translation(-origin)*world};
            instances.handles.push(instances.references.len() as i32);
            instances.references.push(geometry);
            instances.transforms.push(transform);
        }
        stack.pop();
        Ok(instances)
    }

    fn curves_to_grease(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        use simzone_components::{Component, select_component};
        use simzone_layers::Layer;
        let Some(geo)=self.geo(frame,index,&["Curves"])? else {return Ok(Value::Geo(None));};
        let selection=self.field(frame,index,&["Selection"])?;
        let file=self.file;
        let layer_name=|origin| file.get(origin).map(|v|v.id_name().to_owned()).unwrap_or_default();
        let (layers,materials)=if self.bool_input(frame,index,"Instances as Layers")? {
            let Some(instances)=&geo.instances else {return Ok(Value::Geo(None));};
            if instances.handles.is_empty() {return Ok(Value::Geo(None));}
            charge(self.remaining,instances.handles.len())?;
            let proxy=Rc::new(simzone_realize::instance_proxy(instances));
            let selected=FieldEval::shared(&proxy,Domain::Point,self.remaining,&mut self.normals).bools(&selection)?;
            let rows:Vec<_>=selected.iter().enumerate().filter_map(|(i,&keep)|keep.then_some(i)).collect();
            if rows.is_empty() {return Ok(Value::Geo(None));}
            let opacity=instances.attrs.iter().find_map(|a| match &a.data {
                Data::Float(values) if a.name=="opacity"=>Some(values.as_slice()),
                _=>None,
            });
            let mut layers=Layers::default();
            let mut materials=Vec::new();
            // Keep a shared drawing for all selected instances of the same reference.
            let mut references=std::collections::HashMap::<usize,(String,Option<Rc<Geo>>)>::new();
            for &i in &rows {
                let handle=instances.handles[i] as usize;
                let (name,strokes)=match references.entry(handle) {
                    std::collections::hash_map::Entry::Occupied(entry)=>entry.get().clone(),
                    std::collections::hash_map::Entry::Vacant(entry)=>{
                        let reference=instances.references.get(handle).and_then(Option::as_ref);
                        let name=layer_name(reference.map_or(0,|g|g.instance_origin));
                        let strokes=if let Some(reference)=reference {
                            let curves=select_component(reference,Component::Curves,self.remaining)?;
                            if let Some(curves)=&curves {
                                for &mat in &curves.materials {if !materials.contains(&mat) {materials.push(mat);}}
                            }
                            curves
                        }else{None};
                        entry.insert((name,strokes)).clone()
                    }
                };
                layers.rows.push(Layer {
                    name, opacity:opacity.and_then(|v|v.get(i)).copied().unwrap_or(1.),
                    blend_mode:0, transform:instances.transforms[i], strokes, source:None,
                });
            }
            for attr in &instances.attrs {
                if matches!(attr.name.as_str(),"opacity"|"position"|"id") {continue;}
                charge(self.remaining,rows.len())?;
                layers.set(&attr.name,attr.data.gather(&rows),attr.storage);
            }
            (layers,materials)
        }else{
            let Some(curves)=select_component(&geo,Component::Curves,self.remaining)? else {return Ok(Value::Geo(None));};
            let selected=FieldEval::shared(&curves,Domain::Face,self.remaining,&mut self.normals).bools(&selection)?;
            let materials=curves.materials.clone();
            let strokes=simzone_layers::select_curves(curves,&selected,self.remaining)?;
            (Layers{rows:vec![Layer{name:layer_name(geo.instance_origin),opacity:1.,blend_mode:0,
                transform:Mat4::IDENTITY,strokes,source:None}],..Layers::default()},materials)
        };
        Ok(Value::Geo(Some(Rc::new(Geo{layers:Some(Rc::new(layers)),materials,complete:geo.complete,..Geo::default()}))))
    }

    fn geometry_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        // Each category has its own stack frame, including in unoptimized
        // builds on the evaluator's deliberately small-stack callers.
        let id = frame.tree.nodes[index].idname.as_str();
        let mut result = match id {
            "GeometryNodeGetNamedGrid" | "GeometryNodeStoreNamedGrid" | "GeometryNodeGridInfo"
            | "GeometryNodeGridToMesh" | "GeometryNodeGridToPoints" | "GeometryNodeMeshToDensityGrid"
            | "GeometryNodeMeshToSDFGrid" | "GeometryNodeMeshToVolume" | "GeometryNodePointsToSDFGrid"
            | "GeometryNodePointsToVolume" | "GeometryNodeSDFGridBoolean" | "GeometryNodeSDFGridFillet"
            | "GeometryNodeSDFGridLaplacian" | "GeometryNodeSDFGridMean" | "GeometryNodeSDFGridMeanCurvature"
            | "GeometryNodeSDFGridMedian" | "GeometryNodeSDFGridOffset" | "GeometryNodeSampleGrid"
            | "GeometryNodeSampleGridIndex" | "GeometryNodeSetGridBackground" | "GeometryNodeSetGridTransform"
            | "GeometryNodeCubeGridTopology" | "GeometryNodeFieldToGrid"
            | "GeometryNodeGridClip" | "GeometryNodeGridDeactivateVoxels" | "GeometryNodeGridDilateAndErode"
            | "GeometryNodeGridDivergence" | "GeometryNodeGridCurl" | "GeometryNodeGridGradient"
            | "GeometryNodeGridLaplacian" | "GeometryNodeGridMean" | "GeometryNodeGridMedian"
            | "GeometryNodeGridPrune" | "GeometryNodeGridSolvePoisson" | "GeometryNodeGridTopologyBoolean"
            | "GeometryNodeGridVoxelize" | "GeometryNodeGridAdvect"
            | "GeometryNodeVolumeCube" | "GeometryNodeVolumeToMesh" => self.volume_node(frame, index, out),
            "GeometryNodeTransform" | "GeometryNodeInputSceneTime" | "GeometryNodeSelfObject"
            | "GeometryNodeBoundBox" | "GeometryNodeScaleElements" | "GeometryNodeDuplicateElements"
            | "GeometryNodePointsToVertices" | "GeometryNodeSeparateComponents" | "GeometryNodeGeometryToInstance"
            | "GeometryNodeMeshToCurve" | "GeometryNodeMeshToPoints"
            | "GeometryNodeCurvePrimitiveLine" | "GeometryNodeInterpolateCurves" | "GeometryNodeDeformCurvesOnSurface"
            | "GeometryNodeCurvePrimitiveBezierSegment" | "GeometryNodeCurveSplineType"
            | "GeometryNodeCurveQuadraticBezier" | "GeometryNodeFillCurve" | "GeometryNodePoints"
            | "GeometryNodePointsToCurves" | "GeometryNodeReverseCurve" | "GeometryNodeSetCurveNormal"
            | "GeometryNodeSetSplineCyclic" | "GeometryNodeSetSplineResolution" | "GeometryNodeSubdivideCurve"
            | "GeometryNodeGreasePencilToCurves" | "GeometryNodeCurvesToGreasePencil" | "GeometryNodeCurvePrimitiveCircle"
            | "GeometryNodeResampleCurve" | "GeometryNodeCurveToPoints" | "GeometryNodeTrimCurve" | "GeometryNodeFilletCurve"
            | "GeometryNodeSetCurveRadius" | "GeometryNodeSetCurveTilt" | "GeometryNodeStringToCurves"
            | "GeometryNodeCurveToMesh" => self.compute_curve_component_node(frame, index, out),
            "GeometryNodeSetGreasePencilColor" | "GeometryNodeSetGreasePencilSoftness"
            | "GeometryNodeGreasePencilColor" | "GeometryNodeGreasePencilDrawTime"
            | "GeometryNodeGreasePencilOpacity" | "GeometryNodeGreasePencilFillID"
            | "GeometryNodeGreasePencilStrokeSoftness" | "GeometryNodeGreasePencilStrokeVisibility" =>
                self.grease_attribute_node(frame, index, out),
            "GeometryNodeSetGreasePencilDepth" | "GeometryNodeMergeLayers" =>
                self.grease_layer_node(frame, index),
            "GeometryNodeSetPosition" | "GeometryNodeSetID" | "GeometryNodeSetMaterialIndex"
            | "GeometryNodeRemoveAttribute" | "GeometryNodeCaptureAttribute" | "GeometryNodeAttributeStatistic"
            | "GeometryNodeStoreNamedAttribute" | "GeometryNodeSeparateGeometry" | "GeometryNodeDeleteGeometry" =>
                self.compute_attribute_node(frame, index, out),
            "GeometryNodeEdgePathsToCurves" => self.edge_paths_to_curves(frame, index),
            "GeometryNodeCameraInfo" => self.camera_info_node(frame, index, out),
            "GeometryNodeBoneInfo" => self.bone_info_node(frame, index, out),
            "GeometryNodeImageInfo" => self.image_info_node(frame, index, out),
            "GeometryNodeImageTexture" => self.image_texture_node(frame, index, out),
            "GeometryNodeSampleSoundFrequencies" => self.sample_sound(frame, index, out),
            "GeometryNodeSampleUVSurface" => self.sample_uv_surface(frame, index, out),
            "GeometryNodeUVUnwrap" | "GeometryNodeUVPackIslands" => self.uv_node(frame, index),
            "GeometryNodeCollectionInfo" | "GeometryNodeObjectInfo" | "GeometryNodeSampleIndex"
            | "GeometryNodeProximity" | "GeometryNodeSampleNearest" | "GeometryNodeSampleNearestSurface"
            | "GeometryNodeRaycast" => self.compute_lookup_node(frame, index, out),
            "GeometryNodeTriangulate" | "GeometryNodeSplitEdges" | "GeometryNodeDualMesh"
            | "GeometryNodeSubdivisionSurface" | "GeometryNodeConvexHull" | "GeometryNodeMeshBoolean"
            | "GeometryNodeMeshBevel"
            | "GeometryNodeSubdivideMesh" | "GeometryNodeExtrudeMesh" | "GeometryNodeSetMeshNormal"
            | "GeometryNodeSetShadeSmooth" => self.compute_topology_node(frame, index, out),
            "GeometryNodeSetMaterial" | "GeometryNodeJoinGeometry" | "GeometryNodeFlipFaces" =>
                self.compute_mesh_edit_node(frame, index),
            "GeometryNodeMeshCube" | "GeometryNodeMeshGrid" | "GeometryNodeMeshIcoSphere"
            | "GeometryNodeMeshCircle" | "GeometryNodeMeshLine" | "GeometryNodeMeshCylinder"
            | "GeometryNodeMeshCone" | "GeometryNodeMeshUVSphere" | "GeometryNodeDistributePointsOnFaces" =>
                self.compute_primitive_node(frame, index, out),
            "GeometryNodeInstanceOnPoints" | "GeometryNodeTranslateInstances" | "GeometryNodeRotateInstances"
            | "GeometryNodeScaleInstances" | "GeometryNodeRealizeInstances" | "GeometryNodeMergeByDistance" =>
                self.compute_instance_merge_node(frame, index, out),
            other => bail!("unsupported node {other}"),
        }?;
        if super::geometry_randomization::enabled()
            && matches!(id, "GeometryNodeMeshIcoSphere"|"GeometryNodeMeshBoolean"|"GeometryNodeConvexHull"
                |"GeometryNodeCurveToMesh"|"GeometryNodeDualMesh"|"GeometryNodeExtrudeMesh"
                |"GeometryNodeGridToMesh"|"GeometryNodeVolumeToMesh"|"GeometryNodeSubdivideMesh"
                |"GeometryNodeSubdivisionSurface"|"GeometryNodeMergeByDistance")
            && let Value::Geo(Some(geo)) = &mut result
        {
            super::geometry_randomization::geometry(Rc::make_mut(geo));
        }
        Ok(result)
    }

    #[inline(never)]
    fn compute_curve_component_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let done = |geo: Geo| -> Result<Value> { Ok(Value::Geo(Some(Rc::new(geo)))) };
        match node.idname.as_str() {
            "GeometryNodeTransform" => {
                let Some(geo) = self.geo(frame, index, &["Geometry"])? else {
                    return Ok(Value::Geo(None));
                };
                let transform=if node.input("Mode").is_some() && self.int_input(frame,index,"Mode")?==1 {
                    let transform = self.matrix_input(frame,index,&["Transform"])?;
                    transform
                } else {
                    let translation = self.vector_input(frame, index, "Translation")?;
                    let rotation = self.rotation_input(frame, index, "Rotation")?;
                    let scale = self.vector_input(frame, index, "Scale")?;
                    Mat4::from_scale_rotation_translation(scale, rotation, translation)
                };
                ensure!(transform.is_finite(), "non-finite geometry transform");
                done(simzone_components::transform_geometry(&geo,transform,self.remaining)?)
            }
            "GeometryNodeInputSceneTime" => {
                let value = self.simulation.as_ref().map_or_else(|| saved_frame(self.file), |step| Ok(step.frame))?;
                if named(out, "Frame") {
                    return Ok(literal(Scalar::Float(value)));
                }
                ensure!(named(out, "Seconds"), "unsupported scene time output");
                let scene = scene_record(self.file)?;
                let fps = scene.int("r.frs_sec") as f32;
                ensure!(fps > 0.0, "invalid frame rate");
                Ok(literal(Scalar::Float(value * scene.float("r.frs_sec_base") / fps)))
            }
            "GeometryNodeSelfObject" => Ok(Value::Object(self.self_object)),
            "GeometryNodeBoundBox" => self.bounding_box(frame, index, out),
            "GeometryNodeScaleElements" => self.scale_elements(frame, index),
            "GeometryNodeDuplicateElements" => self.duplicate_elements(frame, index, out),
            "GeometryNodePointsToVertices" => self.points_to_vertices(frame, index),
            "GeometryNodeSeparateComponents" => self.separate_components(frame,index,out),
            "GeometryNodeGeometryToInstance" => self.geometry_to_instance(frame,index),
            "GeometryNodeMeshToCurve" | "GeometryNodeMeshToPoints" => {
                let Some(geo) = self.geo(frame, index, &["Mesh"])? else {
                    return Ok(Value::Geo(None));
                };
                if geo.cloud || geo.curves.is_some() { return Ok(Value::Geo(None)); }
                ensure!(geo.instances.is_none(), "mesh conversion requires realized geometry");
                let to_curve = node.idname == "GeometryNodeMeshToCurve";
                let domain = if to_curve {
                    match node.custom1 {
                        0 => Domain::Edge,
                        1 => Domain::Face,
                        _ => bail!("unsupported Mesh to Curve mode"),
                    }
                } else {
                    match self.storage_int(node, "NodeGeometryMeshToPoints", "mode")? {
                        0 => Domain::Point,
                        1 => Domain::Edge,
                        2 => Domain::Face,
                        3 => Domain::Corner,
                        _ => bail!("unsupported Mesh to Points mode"),
                    }
                };
                let selection = self.field(frame, index, &["Selection"])?;
                let position = if to_curve { None }
                    else { Some(self.field_or(frame, index, "Position", Field::Position)?) };
                let radius = if to_curve { None } else { Some(self.field(frame, index, &["Radius"])?) };
                let mut eval = FieldEval::shared(&geo, domain, self.remaining, &mut self.normals);
                let selection = eval.bools(&selection)?;
                if to_curve {
                    drop(eval);
                    return done(gn_curves::mesh_to_curve(&geo,&selection,domain==Domain::Face,self.remaining)?);
                }
                let positions = eval.eval(&position.expect("point position input"))?;
                let radii = eval.eval(&radius.expect("point radius input"))?;
                drop(eval);
                let indices: Vec<_> = selection.iter().enumerate().filter_map(|(i,&s)| s.then_some(i)).collect();
                if indices.is_empty() { return Ok(Value::Geo(None)); }
                charge(self.remaining, indices.len())?;
                let positions = vectors(&positions)?;
                let mut points = Geo {
                    positions: indices.iter().map(|&i| positions[i]).collect(),
                    complete: geo.complete,
                    cloud: true,
                    ..Geo::default()
                };
                points.set_attr("radius",Domain::Point,radii.gather(&indices),Storage::Array);
                for attr in &geo.attrs {
                    if matches!(attr.name.as_str(),"radius"|"material_index"|"sharp_face"|"sharp_edge") || attr.name.starts_with(".ba_") { continue; }
                    let (data, storage) = geo.read_attr(attr,domain)?;
                    points.set_attr(&attr.name,Domain::Point,data.gather(&indices),storage);
                }
                done(points)
            }
            "GeometryNodeCurvePrimitiveLine" => {
                let start = self.vector_input(frame,index,"Start")?;
                let end = match self.storage_int(node,"NodeGeometryCurvePrimitiveLine","mode")? {
                    0 => self.vector_input(frame,index,"End")?,
                    1 => start + self.vector_input(frame,index,"Direction")?.normalize_or_zero()
                        * self.float_input(frame,index,"Length")?,
                    _ => bail!("unsupported curve line mode"),
                };
                charge(self.remaining,2)?;
                done(gn_curves::poly(vec![start.to_array(),end.to_array()],false))
            }
            "GeometryNodeInterpolateCurves" => self.interpolate_curves_node(frame,index,out),
            "GeometryNodeDeformCurvesOnSurface" => self.deform_surface_curves(frame,index),
            "GeometryNodeCurvePrimitiveBezierSegment"=>self.bezier_segment(frame,index),
            "GeometryNodeCurveSplineType"=>self.spline_type(frame,index),
            "GeometryNodeCurveQuadraticBezier" | "GeometryNodeFillCurve" | "GeometryNodePoints"
            | "GeometryNodePointsToCurves" | "GeometryNodeReverseCurve" | "GeometryNodeSetCurveNormal"
            | "GeometryNodeSetSplineCyclic" | "GeometryNodeSetSplineResolution" | "GeometryNodeSubdivideCurve" =>
                self.curve_geometry_node(frame, index, out),
            "GeometryNodeGreasePencilToCurves"=>self.grease_to_curves(frame,index),
            "GeometryNodeCurvesToGreasePencil"=>self.curves_to_grease(frame,index),
            "GeometryNodeCurvePrimitiveCircle" => {
                let count = self.int_input(frame,index,"Resolution")?.max(3) as usize;
                let mode = self.storage_int(node,"NodeGeometryCurvePrimitiveCircle","mode")?;
                let (origin, x, y, radius) = if mode == 1 {
                    (Vec3::ZERO, Vec3::X, Vec3::Y, self.float_input(frame,index,"Radius")?)
                } else {
                    ensure!(mode==0,"unsupported curve circle mode");
                    let a = self.vector_input(frame,index,"Point 1")?;
                    let b = self.vector_input(frame,index,"Point 2")?;
                    let c = self.vector_input(frame,index,"Point 3")?;
                    let first = (b-a).normalize_or_zero();
                    let second = (c-b).normalize_or_zero();
                    let normal = first.cross(second).normalize_or_zero();
                    if normal == Vec3::ZERO {
                        return if named(out,"Center") {
                            Ok(literal(Scalar::Vector([0.0;3])))
                        } else {
                            Ok(Value::Geo(None))
                        };
                    }
                    let q1 = (a + b) * 0.5;
                    let q2 = (b + c) * 0.5;
                    // Intersect the circle plane and the two perpendicular bisectors.
                    let x = normal.cross(first).normalize_or_zero();
                    let origin = q1 + x * (second.dot(q2 - q1) / second.dot(x));
                    (origin, x, first, a.distance(origin))
                };
                if named(out,"Center") { return Ok(literal(Scalar::Vector(origin.to_array()))); }
                charge(self.remaining,count)?;
                let positions=gn_primitives::circle_coords(count,radius)
                    .map(|[a,b,_]|(origin+x*a+y*b).to_array()).collect();
                done(gn_curves::poly(positions,true))
            }
            "GeometryNodeResampleCurve" | "GeometryNodeCurveToPoints"
            | "GeometryNodeTrimCurve" | "GeometryNodeFilletCurve" => self.rebuild_curves(frame, index, out),
            "GeometryNodeSetCurveRadius" | "GeometryNodeSetCurveTilt" => {
                let Some(geo)=self.geo(frame,index,&["Curve"])? else {return Ok(Value::Geo(None));};
                if geo.curves.is_none() { return Ok(Value::Geo(Some(geo))); }
                let (label, name) = if node.idname=="GeometryNodeSetCurveRadius" {("Radius","radius")}else{("Tilt","tilt")};
                let selection=self.field(frame,index,&["Selection"])?;
                let value=self.field(frame,index,&[label])?;
                let mut eval=FieldEval::shared(&geo,Domain::Point,self.remaining,&mut self.normals);
                let selected=eval.bools(&selection)?;
                let value=eval.eval(&value)?;
                drop(eval);
                let mut out=self.copy(&geo)?;
                let old=geo.attr(name).map_or_else(||Data::Float(vec![if name=="radius"{1.0}else{0.0};geo.positions.len()]),|a|a.data.clone());
                out.set_attr(name,Domain::Point,select(&selected,&value,&old),Storage::Array);
                done(out)
            }
            "GeometryNodeStringToCurves" => {
                let anonymous = |socket: &Socket| format!(".anon.{}.{:x}.{}", frame.id, node.old, socket.identifier);
                if !is_geometry(out) && !named(out, "Remainder") {
                    let kind = if named(out, "Pivot Point") { Kind::Vector } else { Kind::Int };
                    return Ok(Value::Field(Rc::new(Field::Attribute(anonymous(out), kind))));
                }
                let Value::Font(font) = self.input(frame, index, find_input(node, &["Font"])?)? else {
                    bail!("expected a font input");
                };
                let text = self.text(frame, index, "String")?;
                if text.is_empty() || font == 0 { return default_value(out); }
                let overflow = self.int_input(frame, index, "Overflow")?;
                let options = ba_blend::font::NodeTextSettings {
                    size: self.float_input(frame, index, "Size")?,
                    alignment: [self.int_input(frame, index, "Align X")?, self.int_input(frame, index, "Align Y")?],
                    spacing: [
                        self.float_input(frame, index, "Character Spacing")?,
                        self.float_input(frame, index, "Word Spacing")?,
                        self.float_input(frame, index, "Line Spacing")?,
                    ],
                    text_box: [
                        self.float_input(frame, index, "Text Box Width")?,
                        if overflow == 0 { 0.0 } else { self.float_input(frame, index, "Text Box Height")? },
                    ],
                    overflow,
                };
                let font = self.file.get(font).context("missing font data-block")?;
                let directory = self.context.and_then(|ctx| ctx.simzone_dir);
                let Some(text) = ba_blend::font::node_text_layout(
                    &text, Some(font), directory, simzone::disk_allowed(), options,
                ) else { return default_value(out); };
                if named(out, "Remainder") { return Ok(Value::Text(text.remainder)); }
                let attrs = ["Line", "Word", "Pivot Point"].map(|name| {
                    node.outputs.iter().find(|s| named(s, name) && frame.tree.links_to.values().flatten()
                        .any(|link| link.from_socket == s.old)).map(anonymous)
                });
                let pivot = if attrs[2].is_some() { self.int_input(frame, index, "Pivot Point")? } else { 0 };
                let instances = gn_curves::text_instances(text, pivot, attrs, self.remaining)?;
                done(Geo { instances: Some(instances), complete: true, ..Geo::default() })
            }
            "GeometryNodeCurveToMesh" => {
                let Some(curve)=self.geo(frame,index,&["Curve"])? else {return Ok(Value::Geo(None));};
                if curve.curves.is_none() { return Ok(Value::Geo(None)); }
                let profile = self.geo(frame,index,&["Profile Curve"])?;
                let Some(profile) = profile.as_deref().filter(|p| p.curves.is_some()) else {
                    return done(gn_curves::wire(&curve, self.remaining)?);
                };
                let scale = self.field(frame,index,&["Scale"])?;
                let caps=self.bool_input(frame,index,"Fill Caps")?;
                if node.input("Miter Scale").is_some() {
                    ensure!(!self.bool_input(frame,index,"Miter Scale")?,"unsupported curve miter scale");
                }
                let profile = simzone_splines::evaluated(profile,self.remaining)?;
                let scale = FieldEval::new(&curve,Domain::Point,self.remaining).eval(&scale)?;
                let mut controls = self.copy(&curve)?;
                controls.set_attr(gn_curves::SWEEP_SCALE, Domain::Point,
                    Rc::unwrap_or_clone(scale), Storage::Array);
                let evaluated = simzone_splines::evaluated(&controls,self.remaining)?;
                let scale = floats(&evaluated.attr(gn_curves::SWEEP_SCALE).unwrap().data)?;
                done(gn_curves::sweep(&curve,&evaluated,&profile,scale,caps,self.remaining)?)
            }
            _ => unreachable!("curve/component node dispatch"),
        }
    }

    #[inline(never)]
    fn compute_attribute_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let tree = &frame.tree;
        let node = &tree.nodes[index];
        let anonymous = |name: &str| format!(".anon.{}.{:x}.{name}", frame.id, node.old);
        let done = |geo: Geo| -> Result<Value> { Ok(Value::Geo(Some(Rc::new(geo)))) };
        match node.idname.as_str() {
            "GeometryNodeSetPosition" => {
                let Some(geo) = self.geo(frame, index, &["Geometry"])? else {
                    return Ok(Value::Geo(None));
                };
                let selection = self.field(frame, index, &["Selection"])?;
                let position = self.field_or(frame, index, "Position", Field::Position)?;
                let offset = self.field(frame, index, &["Offset"])?;
                Ok(Value::Geo(Some(self.set_positions(&geo,&selection,&position,&offset)?)))
            }
            "GeometryNodeSetID" => {
                let Some(geo) = self.geo(frame, index, &["Geometry"])? else {
                    return Ok(Value::Geo(None));
                };
                let selection = self.field(frame, index, &["Selection"])?;
                let id = self.field_or(frame, index, "ID", Field::Index)?;
                done(self.set_ids(&geo, &selection, &id)?)
            }
            "GeometryNodeSetMaterialIndex" => {
                let Some(geo)=self.geo(frame,index,&["Geometry"])? else {return Ok(Value::Geo(None));};
                ensure!(geo.instances.is_none()&&geo.curves.is_none(),"unsupported material index component");
                let selection=self.field(frame,index,&["Selection"])?;
                let value=self.field(frame,index,&["Material Index"])?;
                let mut eval=FieldEval::shared(&geo,Domain::Face,self.remaining,&mut self.normals);
                let chosen=eval.bools(&selection)?;
                let value=eval.eval(&value)?;
                drop(eval);
                if !chosen.contains(&true) { return Ok(Value::Geo(Some(geo))); }
                let mut dst=self.copy(&geo)?;
                let mut indices=geo.attr("material_index").map_or_else(||vec![0;geo.face_count()],|a|match &a.data {
                    Data::Int(v)=>v.clone(),_=>vec![0;geo.face_count()],
                });
                let Data::Int(source)=&*value else {bail!("expected material index field");};
                for (i,idx) in indices.iter_mut().enumerate() {
                    if chosen[i] {*idx=source[i];}
                }
                dst.set_attr("material_index",Domain::Face,Data::Int(indices),Storage::Array);
                done(dst)
            }
            "GeometryNodeRemoveAttribute" => {
                let Some(geo) = self.geo(frame,index,&["Geometry"])? else {return Ok(Value::Geo(None));};
                let name = self.text(frame,index,"Name")?;
                let is_pattern = node.input("Pattern Mode").is_some() && self.int_input(frame,index,"Pattern Mode")? != 0;
                done(self.remove_attributes(&geo, &name, is_pattern)?)
            }
            "GeometryNodeCaptureAttribute" => {
                if !is_geometry(out) {
                    let kind=socket_kind(out).context("unsupported captured socket type")?;
                    return Ok(Value::Field(Rc::new(Field::Attribute(anonymous(&out.identifier),kind))));
                }
                let Some(geo)=self.geo(frame,index,&["Geometry"])? else {return Ok(Value::Geo(None));};
                let raw_domain=self.storage_int(node,"NodeGeometryAttributeCapture","domain")?;
                let mut items=Vec::new();
                for (input, output) in node.inputs.iter().zip(&node.outputs) {
                    if is_geometry(output)||output.identifier=="__extend__"||input.flag&SOCK_UNAVAIL!=0 {continue;}
                    if !tree.links_to.values().flatten().any(|l|l.from_socket==output.old) {continue;}
                    let kind=socket_kind(output).context("unsupported captured field type")?;
                    let Value::Field(value)=self.input(frame,index,input)? else {bail!("expected captured field");};
                    let value=convert(value,kind);
                    self.register(&value);
                    items.push((anonymous(&output.identifier),value,named(output,"Selection")));
                }
                if items.is_empty() {return Ok(Value::Geo(Some(geo)));}
                let selection=match node.input("Selection").map(|s|self.input(frame,index,s)).transpose()? {
                    Some(Value::Field(f))=>f,
                    None=>Rc::new(Field::Const(Scalar::Bool(true))),
                    _=>bail!("invalid capture selection"),
                };
                let everything=Rc::new(Field::Const(Scalar::Bool(true)));
                let full=self.is_const(&selection) && self.constant(&selection)? == Scalar::Bool(true);
                if matches!(raw_domain,4..=6) {
                    let Some((source,domain))=self.extended_domain(&geo,raw_domain)? else {
                        return Ok(Value::Geo(Some(geo)));
                    };
                    let mut result=self.copy(&geo)?;
                    let mut eval=FieldEval::shared(&source,domain,self.remaining,&mut self.normals);
                    let selected=eval.bools(&selection)?;
                    let mut columns=Vec::new();
                    for (name,field,is_selection) in items {
                        let values=eval.eval(&field)?;
                        let data=if !is_selection && selected.contains(&false) {
                            select(&selected,&values,&Data::zeros(values.kind(),values.len()))
                        } else {(*values).clone()};
                        columns.push((name,data));
                    }
                    drop(eval);
                    for (name,data) in columns {
                        match raw_domain {
                            5 => result.instances.as_mut().expect("instance component").attrs.push(
                                mesh_nodes::Attr {name,domain,data,storage:Storage::Array}),
                            4 if result.curves.is_some() => result.set_attr(&name,domain,data,Storage::Array),
                            4 => for component in &mut result.components {
                                if component.curves.is_some() {
                                    Rc::make_mut(component).set_attr(&name,domain,data.clone(),Storage::Array);
                                }
                            },
                            _ => (),
                        }
                    }
                    return done(result);
                }
                let domain=attribute_domain(raw_domain)?;
                let columns: Vec<_> = items.iter().map(|(name, field, is_selection)| {
                    let (selection, full)=if *is_selection {(&everything,true)} else {(&selection,full)};
                    (name.as_str(), selection, field, full, self.is_const(field))
                }).collect();
                let result = self.store_attribute_tree(&geo, domain, &columns, &mut HashMap::new(), 0)?;
                Ok(Value::Geo(Some(result)))
            }
            "GeometryNodeAttributeStatistic" => {
                let Some(geo)=self.geo(frame,index,&["Geometry"])? else {return default_value(out);};
                let raw_domain=i64::from(node.custom2);
                let selection=self.field(frame,index,&["Selection"])?;
                let attribute=self.field(frame,index,&["Attribute"])?;
                let (geo,domain)=if matches!(raw_domain,4..=6) {
                    let Some(source)=self.extended_domain(&geo,raw_domain)? else {return default_value(out);};
                    source
                } else {
                    (geo,attribute_domain(raw_domain)?)
                };
                let mut eval=FieldEval::shared(&geo,domain,self.remaining,&mut self.normals);
                let selected=eval.bools(&selection)?;
                let values=eval.eval(&attribute)?;
                let kind=values.kind();
                let value=match &*values {
                    Data::Float(v)=>Scalar::Float(statistic(&out.identifier,
                        v.iter().zip(&selected).filter_map(|(&v,&s)|s.then_some(v)).collect())?),
                    Data::Vector(v)=>{
                        let mut output=[0.0;3];
                        for (i,c) in output.iter_mut().enumerate() {
                            *c=statistic(&out.identifier,v.iter().zip(&selected).filter_map(|(v,&s)|s.then_some(v[i])).collect())?;
                        }
                        Scalar::Vector(output)
                    }
                    _=>bail!("unsupported attribute statistic {kind:?}"),
                };
                Ok(literal(value))
            }
            "GeometryNodeStoreNamedAttribute" => {
                let Some(geo) = self.geo(frame, index, &["Geometry"])? else {
                    return Ok(Value::Geo(None));
                };
                let ty = "NodeGeometryStoreNamedAttribute";
                let data_type = self.storage_int(node, ty, "data_type")?;
                let kind = match data_type {
                    47 | 17 => return self.store_color(frame,index,&geo),
                    10 => Kind::Float,
                    11 => Kind::Int,
                    48 => Kind::Vector,
                    50 => Kind::Bool,
                    20 => Kind::Matrix,
                    52 | 49 | 46 | 45 | 24 | 22 => return self.store_component_attribute(frame,index,&geo,data_type),
                    _ => bail!("unsupported attribute type"),
                };
                let raw_domain=self.storage_int(node,ty,"domain")?;
                if matches!(raw_domain,4..=6){
                    return self.store_extended_attribute(frame,index,&geo,kind,raw_domain);
                }
                let domain = match raw_domain {
                    0 => Domain::Point,
                    1 => Domain::Edge,
                    2 => Domain::Face,
                    3 => Domain::Corner,
                    _ => bail!("unsupported attribute domain"),
                };
                let name = self.text(frame, index, "Name")?;
                if !procedural_attribute_name(&name) {
                    return Ok(Value::Geo(Some(geo)));
                }
                let builtin = match name.as_str() {
                    "position" => Some((Domain::Point, Kind::Vector)),
                    "material_index" => Some((Domain::Face, Kind::Int)),
                    "sharp_face" => Some((Domain::Face, Kind::Bool)),
                    "sharp_edge" => Some((Domain::Edge, Kind::Bool)),
                    "custom_normal" => Some((Domain::Corner, Kind::Vector)),
                    _ => None,
                };
                if builtin.is_some_and(|b| b != (domain, kind)) {
                    return Ok(Value::Geo(Some(geo)));
                }
                let selection = self.field(frame, index, &["Selection"])?;
                let value = convert(self.field(frame, index, &["Value"])?, kind);
                if name == "position" {
                    return Ok(Value::Geo(Some(self.set_positions(&geo, &selection, &value,
                        &Rc::new(Field::Const(Scalar::Vector([0.0; 3]))))?)));
                }
                let full =
                    self.is_const(&selection) && self.constant(&selection)? == Scalar::Bool(true);
                let constant = self.is_const(&value);
                self.store_attribute_tree(&geo, domain, &[(&name, &selection, &value, full, constant)],
                    &mut HashMap::new(), 0).map(|result| Value::Geo(Some(result)))
            }
            "GeometryNodeSeparateGeometry" | "GeometryNodeDeleteGeometry" => {
                let delete = node.idname == "GeometryNodeDeleteGeometry";
                let (ty,mode) = if delete {
                    let mode=self.storage_int(node,"NodeGeometryDeleteGeometry","mode")?;
                    ensure!(matches!(mode,0..=2),"unsupported delete mode");
                    ("NodeGeometryDeleteGeometry",mode)
                } else {
                    ("NodeGeometrySeparateGeometry",0)
                };
                let raw_domain = self.storage_int(node, ty, "domain")?;
                let invert = if delete {
                    true
                } else if named(out, "Selection") {
                    false
                } else {
                    ensure!(named(out, "Inverted"), "unsupported separate output");
                    true
                };
                let Some(geo) = self.geo(frame, index, &["Geometry"])? else {
                    return Ok(Value::Geo(None));
                };
                let selection = self.field(frame, index, &["Selection"])?;
                if matches!(raw_domain,4..=6) {
                    return self.separate_extended(geo,raw_domain,&selection,invert);
                }
                let domain = match raw_domain {
                    0 => Domain::Point,
                    1 => Domain::Edge,
                    2 => Domain::Face,
                    _ => bail!("unsupported selection domain"),
                };
                ensure!(geo.instances.is_none()&&geo.curves.is_none(),"unsupported selection component");
                // `mesh_copy_selection` leaves the mesh alone on an empty
                // domain or a constant true selection and removes it on a
                // constant false one, loose elements included.
                if geo.domain_size(domain) == 0 {
                    return Ok(Value::Geo(Some(geo)));
                }
                if mode==0 && self.is_const(&selection) {
                    let Scalar::Bool(keep) = self.constant(&selection)? else {
                        bail!("expected a boolean selection");
                    };
                    return Ok(Value::Geo((keep != invert).then_some(geo)));
                }
                let mut eval = FieldEval::shared(&geo, domain, self.remaining, &mut self.normals);
                let values = eval.bools(&selection)?;
                // A selection that evaluates to one value reaches
                // `mesh_copy_selection` as one value, negated or not: the
                // mesh is then kept or dropped whole, loose elements
                // included.
                let stored = eval.storage(&selection);
                drop(eval);
                let mut selection = values;
                if mode==0 && stored == Storage::Single {
                    let keep = selection.first().copied().unwrap_or(false);
                    return Ok(Value::Geo((keep != invert).then_some(geo)));
                }
                if invert {
                    selection.iter_mut().for_each(|s| *s = !*s);
                }
                if mode!=0 && !selection.contains(&false) {
                    return Ok(Value::Geo(Some(geo)));
                }
                let whole = mode==0 && stored == Storage::Unsure && !selection.contains(&false);
                let kept=if mode==0 || geo.cloud {
                    geo.copy_selection(&selection,domain,self.remaining)?
                } else {
                    geo.copy_selection_with_loose(&selection,domain,true,mode==2,self.remaining)?
                };
                match kept {
                    // One value would have kept the loose elements too.
                    mesh_nodes::Kept::Part(_) if whole => bail!("unsupported attribute storage"),
                    mesh_nodes::Kept::Part(part) => done(*part),
                    mesh_nodes::Kept::Everything => Ok(Value::Geo(Some(geo))),
                    mesh_nodes::Kept::Nothing => Ok(Value::Geo(None)),
                }
            }
            _ => unreachable!("attribute node dispatch"),
        }
    }

    /// Separate or delete instances, curves or layers. A geometry without the
    /// domain keeps everything on both outputs, as `separate_geometry` does.
    fn separate_extended(&mut self, geo: Rc<Geo>, raw_domain: i64, selection: &Rc<Field>, invert: bool) -> Result<Value> {
        let Some((source, domain)) = self.extended_domain(&geo, raw_domain)? else {
            return Ok(Value::Geo(Some(geo)));
        };
        let mut eval = FieldEval::shared(&source, domain, self.remaining, &mut self.normals);
        let mut keep = eval.bools(selection)?;
        drop(eval);
        if invert {
            keep.iter_mut().for_each(|v| *v = !*v);
        }
        if !keep.contains(&false) {
            return Ok(Value::Geo(Some(geo)));
        }
        let rows: Vec<usize> = keep.iter().enumerate().filter_map(|(i, &k)| k.then_some(i)).collect();
        let mut result = self.copy(&geo)?;
        match raw_domain {
            5 => {
                let instances = result.instances.as_mut().expect("instance component");
                instances.handles = rows.iter().map(|&i| instances.handles[i]).collect();
                instances.transforms = rows.iter().map(|&i| instances.transforms[i]).collect();
                for attr in &mut instances.attrs {
                    attr.data = attr.data.gather(&rows);
                }
                if rows.is_empty() {
                    result.instances = None;
                }
            }
            4 => {
                if result.curves.is_some() {
                    let selected = simzone_layers::select_curves(Rc::new(result), &keep, self.remaining)?;
                    return Ok(Value::Geo(selected));
                }
                let mut components = Vec::with_capacity(result.components.len());
                for component in result.components.drain(..) {
                    if component.curves.is_some() {
                        components.extend(simzone_layers::select_curves(component, &keep, self.remaining)?);
                    } else {
                        components.push(component);
                    }
                }
                result.components = components;
            }
            _ => {
                let layers = result.layers.as_ref().context("missing layers")?;
                let mut next = Layers::clone(layers);
                next.rows = rows.iter().map(|&i| next.rows[i].clone()).collect();
                for attr in &mut next.attrs {
                    attr.data = attr.data.gather(&rows);
                }
                result.layers = Some(Rc::new(next));
            }
        }
        Ok(Value::Geo(Some(Rc::new(result))))
    }

    /// The geometry and domain that evaluate the curve (4), instance (5) and
    /// layer (6) domains, when the geometry has one.
    fn extended_domain(&mut self, geo: &Rc<Geo>, raw_domain: i64) -> Result<Option<(Rc<Geo>, Domain)>> {
        use simzone_components::{Component, select_component};
        Ok(match raw_domain {
            5 => geo.instances.as_ref().map(|i| (Rc::new(simzone_realize::instance_proxy(i)), Domain::Point)),
            4 => select_component(geo, Component::Curves, self.remaining)?.map(|curves| (curves, Domain::Face)),
            _ => select_component(geo, Component::Layers, self.remaining)?
                .and_then(|g| g.layers.as_ref().map(|l| (l.proxy(), Domain::Point))),
        })
    }

    /// Store an attribute type fields hold as several columns: quaternions,
    /// 2D vectors and small integers.
    fn store_component_attribute(
        &mut self, frame: &Rc<Frame>, index: usize, geo: &Rc<Geo>, data_type: i64,
    ) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let raw_domain = self.storage_int(node, "NodeGeometryStoreNamedAttribute", "domain")?;
        let name = self.text(frame, index, "Name")?;
        if !procedural_attribute_name(&name) || matches!(name.as_str(),
            "position" | "material_index" | "sharp_face" | "sharp_edge" | "custom_normal")
        {
            return Ok(Value::Geo(Some(geo.clone())));
        }
        let selection = self.field(frame, index, &["Selection"])?;
        let columns = self.attribute_columns(frame, index, data_type, &name)?;
        self.store_named_columns(geo, raw_domain, &selection, &columns)
    }

    fn store_named_columns(&mut self, geo: &Rc<Geo>, raw_domain: i64, selection: &Rc<Field>,
        columns: &[(String, Rc<Field>)]) -> Result<Value> {
        if matches!(raw_domain, 4..=6) {
            return self.store_extended_columns(geo, raw_domain, selection, columns);
        }
        let domain = attribute_domain(raw_domain)?;
        let full = self.is_const(selection) && self.constant(selection)? == Scalar::Bool(true);
        for (_, field) in columns { self.register(field); }
        let columns: Vec<_> = columns.iter().map(|(column, field)|
            (column.as_str(), selection, field, full, self.is_const(field))).collect();
        let result = self.store_attribute_tree(geo, domain, &columns, &mut HashMap::new(), 0)?;
        Ok(Value::Geo(Some(result)))
    }

    fn store_attribute_tree(
        &mut self, src: &Rc<Geo>,
        domain: Domain,
        columns: &[(&str, &Rc<Field>, &Rc<Field>, bool, bool)],
        cache: &mut HashMap<*const Geo, Rc<Geo>>, depth: usize,
    ) -> Result<Rc<Geo>> {
        ensure!(depth < 64, "attribute instance nesting limit");
        let key = Rc::as_ptr(src);
        if let Some(out) = cache.get(&key) { return Ok(out.clone()); }
        let mut out = self.copy(src)?;
        if simzone_components::has_component(src)
            && src.volume.is_none() && src.layers.is_none()
            && (domain == Domain::Point || (!src.cloud && src.curves.is_none()))
        {
            let mut eval = FieldEval::shared(src, domain, self.remaining, &mut self.normals);
            for &(name, selection, field, full, constant) in columns {
                let kind = field.kind();
                let selected = (!full).then(|| eval.bools(selection)).transpose()?;
                let value = eval.eval(field)?;
                let storage = captured(src, name, domain, kind, constant, full, eval.storage(field));
                let mut data = if let Some(selected) = selected.as_ref().filter(|m| m.contains(&false)) {
                    let old = match src.attr(name) {
                        Some(attr) => src.read_attr(attr, domain)?.0.convert(kind),
                        None => Data::zeros(kind, src.domain_size(domain)),
                    };
                    select(selected, &value, &old)
                } else {
                    Rc::unwrap_or_clone(value)
                };
                if let (Data::Int(indices), "material_index") = (&mut data, name) {
                    for index in indices { *index = (*index).clamp(0, i32::from(i16::MAX)); }
                }
                out.clear_shadowed_attributes(name);
                out.set_attr(name, domain, data, storage);
            }
        }
        for part in &mut out.components {
            *part = self.store_attribute_tree(part, domain, columns, cache, depth + 1)?;
        }
        if let Some(instances) = &mut out.instances {
            for reference in instances.references.iter_mut().flatten() {
                *reference = self.store_attribute_tree(reference, domain, columns, cache, depth + 1)?;
            }
        }
        let result = Rc::new(out);
        cache.insert(key, result.clone());
        Ok(result)
    }

    #[inline(never)]
    fn compute_lookup_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let tree = &frame.tree;
        let node = &tree.nodes[index];
        let done = |geo: Geo| -> Result<Value> { Ok(Value::Geo(Some(Rc::new(geo)))) };
        match node.idname.as_str() {
            "GeometryNodeCollectionInfo" => {
                let Value::Collection(collection) = self.input(frame,index,find_input(node,&["Collection"])?)? else {
                    bail!("expected collection input");
                };
                if collection==0 {return Ok(Value::Geo(None));}
                let separate=self.bool_input(frame,index,"Separate Children")?;
                let reset=separate&&self.bool_input(frame,index,"Reset Children")?;
                let space=self.storage_int(node,"NodeGeometryCollectionInfo","transform_space")?;
                ensure!(matches!(space,0|1),"unsupported collection info transform space");
                let relative=if space==1 {Some(self.world(self.self_object)?.inverse())}else{None};
                let mut instances=self.collection_instances(collection,relative.filter(|_|separate),reset,&mut Vec::new())?;
                if !separate {
                    let transform=if let Some(matrix)=relative {
                        let origin=self.file.get(collection).context("missing collection")?.floats::<3>("instance_offset");
                        matrix*Mat4::from_translation(Vec3::from_array(origin))
                    } else {Mat4::IDENTITY};
                    instances=mesh_nodes::Instances {
                        references:vec![Some(Rc::new(Geo {instances:Some(instances),complete:true,..Geo::default()}))],
                        handles:vec![0],transforms:vec![transform],attrs:Vec::new(),
                    };
                }
                done(Geo {instances:Some(instances),complete:true,..Geo::default()})
            }
            "GeometryNodeObjectInfo" => {
                let space = self.storage_int(node, "NodeGeometryObjectInfo", "transform_space")?;
                ensure!(matches!(space, 0 | 1), "unsupported object info space");
                let socket = find_input(node, &["Object"])?;
                let Value::Object(object) = self.input(frame, index, socket)? else {
                    bail!("expected an object input");
                };
                let transform = if object == 0 { Mat4::IDENTITY }
                    else if space == 1 { self.world(self.self_object)?.inverse() * self.world(object)? }
                    else { self.world(object)? };
                if is_geometry(out) {
                    let as_instance = self.bool_input(frame,index,"As Instance")?;
                    if as_instance && object != 0 {
                        let target = self.object_instance(object)?;
                        return done(Geo {
                            complete:true,
                            instances:Some(mesh_nodes::Instances {
                                handles:vec![0],
                                references:vec![target],
                                transforms:vec![if space==1 {transform}else{Mat4::IDENTITY}],
                                attrs:Vec::new(),
                            }),
                            ..Geo::default()
                        });
                    }
                    let target = self.geometry_of_object(object)?;
                    if space == 1 && let Some(target)=target.as_ref() {
                        return done(simzone_components::transform_geometry(target,transform,self.remaining)?);
                    }
                    return Ok(Value::Geo(target));
                }
                let columns = [
                    transform.x_axis.truncate(),
                    transform.y_axis.truncate(),
                    transform.z_axis.truncate(),
                ];
                let mut scale = [
                    columns[0].length(),
                    columns[1].length(),
                    columns[2].length(),
                ];
                let normalized = Mat4::from_cols(
                    columns[0].normalize_or_zero().extend(0.0),
                    columns[1].normalize_or_zero().extend(0.0),
                    columns[2].normalize_or_zero().extend(0.0),
                    glam::Vec4::new(0.0, 0.0, 0.0, 1.0),
                );
                let rotation = if normalized.determinant() < 0.0 {
                    for s in &mut scale {
                        *s = -*s;
                    }
                    Quat::from_mat4(&-normalized)
                } else {
                    Quat::from_mat4(&normalized)
                };
                if named(out, "Transform") {
                    Ok(Value::Matrix(transform))
                } else if named(out, "Rotation") {
                    Ok(Value::Rotation(rotation))
                } else if named(out, "Location") {
                    let l = transform.w_axis.truncate();
                    Ok(Value::Field(Rc::new(Field::Const(Scalar::Vector([
                        l.x, l.y, l.z,
                    ])))))
                } else if named(out, "Scale") {
                    Ok(Value::Field(Rc::new(Field::Const(Scalar::Vector(scale)))))
                } else {
                    bail!("unsupported object info output")
                }
            }
            "GeometryNodeSampleIndex" => {
                let ty = "NodeGeometrySampleIndex";
                let raw_domain = self.storage_int(node, ty, "domain")?;
                let clamp = self.storage_int(node, ty, "clamp")? != 0;
                let Some(source) = self.geo(frame, index, &["Geometry"])? else { return default_value(out); };
                let target = if (4..=6).contains(&raw_domain) {
                    self.extended_domain(&source, raw_domain)?
                } else {
                    let domain = attribute_domain(raw_domain)?;
                    let mut target = None;
                    for component in [Component::Mesh, Component::Points, Component::Curves] {
                        if component != Component::Mesh && domain != Domain::Point { break; }
                        if let Some(geometry) = select_component(&source, component, self.remaining)?
                            && geometry.domain_size(domain) != 0
                        {
                            target = Some((geometry, domain));
                            break;
                        }
                    }
                    target
                };
                let Some((target, domain)) = target.filter(|(g, d)| g.domain_size(*d) > 0)
                    else { return default_value(out); };
                let index_field = self.field(frame, index, &["Index"])?;
                let value_socket = find_input(node, &["Value"])?;
                let value = self.input(frame, index, value_socket)?;
                let mut sample = |value: Rc<Field>| -> Result<Rc<Field>> {
                    let values = FieldEval::shared(&target, domain, self.remaining, &mut self.normals).eval(&value)?;
                    charge(self.remaining, values.len())?;
                    Ok(Rc::new(Field::SampleIndex { values, index: index_field.clone(), clamp }))
                };
                Ok(Value::Field(match out.type_code {
                    2 => {
                        let (rgb, alpha) = simzone_values::color_fields(value)?;
                        Rc::new(Field::Color(sample(rgb)?, sample(alpha)?))
                    }
                    14 => Rc::new(Field::RotationMap(gn_field_ops::RotationMap::FromExpMap,
                        sample(gn_field_ops::rotation_expmap_field(value)?)?)),
                    _ => {
                        let field = match value {
                            Value::Field(field) => field,
                            Value::Matrix(matrix) => gn_field_ops::matrix_const(matrix),
                            _ => bail!("expected a sample value field"),
                        };
                        sample(convert(field, socket_kind(out).context("unsupported sample socket")?))?
                    }
                }))
            }
            "GeometryNodeProximity" => {
                let element=self.storage_int(node,"NodeGeometryProximity","target_element")?;
                let target=self.geo(frame,index,&["Target","Geometry"])?;
                let position=convert(self.field_or(frame,index,"Source Position",Field::Position)?,Kind::Vector);
                let output=if named(out,"Distance"){ProximityOutput::Distance}
                    else if named(out,"Position"){ProximityOutput::Position}
                    else if named(out,"Is Valid"){ProximityOutput::Valid}
                    else {bail!("unsupported proximity output");};
                let found = match target {
                    Some(geo) => self.surface_groups(frame, index, &geo, element)?,
                    None => None,
                };
                Ok(Value::Field(Rc::new(match found {
                    Some((tree, _, Some(groups))) => Field::SampleSurface {
                        tree, corners: None, position, ray: None, groups: Some(groups),
                        output: match output {
                            ProximityOutput::Position => SurfaceOutput::Position,
                            ProximityOutput::Distance => SurfaceOutput::Distance,
                            ProximityOutput::Valid => SurfaceOutput::Valid,
                        },
                    },
                    found => Field::Proximity {tree: found.map(|(tree,_,_)|tree), position, output},
                })))
            }
            "GeometryNodeSampleNearest" => {
                ensure!(named(out, "Index"), "unsupported sample nearest output");
                let domain = match node.custom2 {
                    0 => Domain::Point,
                    1 => Domain::Edge,
                    2 => Domain::Face,
                    3 => Domain::Corner,
                    _ => bail!("unsupported sample nearest domain"),
                };
                for id in ["Group ID", "Sample Group ID"] {
                    if let Ok(socket) = find_input(node, &[id]) {
                        ensure!(
                            tree.links_to.get(&socket.old).is_none_or(Vec::is_empty),
                            "unsupported sample nearest group"
                        );
                    }
                }
                let target = self.geo(frame, index, &["Geometry"])?;
                let tree = match target {
                    Some(geo) => {
                        let Data::Vector(pts) = geo.positions_on(domain) else {
                            bail!("invalid sample nearest domain positions");
                        };
                        charge(self.remaining, pts.len().max(1))?;
                        PointTree::build(&pts).map(Rc::new)
                    }
                    None => None,
                };
                let position = self.field_or(frame, index, "Sample Position", Field::Position)?;
                Ok(Value::Field(Rc::new(Field::SampleNearest {
                    tree,
                    position,
                })))
            }
            "GeometryNodeSampleNearestSurface" | "GeometryNodeRaycast" => {
                let raycast=node.idname=="GeometryNodeRaycast";
                let Some(target)=self.geo(frame,index,&["Mesh","Target Geometry"])? else {return default_value(out);};
                if target.face_count()==0 {return default_value(out);}
                let position=convert(self.field_or(frame,index,if raycast {"Source Position"}else{"Sample Position"},Field::Position)?,Kind::Vector);
                let ray=if raycast {
                    Some((convert(self.field(frame,index,&["Ray Direction"])?,Kind::Vector),
                        convert(self.field(frame,index,&["Ray Length"])?,Kind::Float)))
                }else{None};
                let mut alpha = None;
                let output=if named(out,"Value")||named(out,"Attribute") {
                    let socket = find_input(node, &[if raycast { "Attribute" } else { "Value" }])?;
                    let value = self.input(frame, index, socket)?;
                    let (input, alpha_field) = match out.type_code {
                        2 => {
                            let (rgb, alpha) = simzone_values::color_fields(value)?;
                            (rgb, Some(alpha))
                        }
                        14 => (gn_field_ops::rotation_expmap_field(value)?, None),
                        _ => (field_item(out, value)?.1, None),
                    };
                    // Evaluate on Blender's corner domain before barycentric interpolation.
                    let mut fields = FieldEval::shared(&target,Domain::Corner,self.remaining,&mut self.normals);
                    let data = fields.eval(&input)?;
                    alpha = alpha_field.as_ref().map(|field| fields.eval(field)).transpose()?;
                    drop(fields);
                    charge(self.remaining, data.len().saturating_add(alpha.as_ref().map_or(0, |a| a.len())))?;
                    let nearest=if raycast {
                        let mode=if node.input("Interpolation").is_some() {
                            self.int_input(frame,index,"Interpolation")?
                        } else {
                            self.storage_int(node,"NodeGeometryRaycast","mapping")? as i32
                        };
                        ensure!(matches!(mode,0|1),"unsupported raycast interpolation");
                        mode==1
                    }else{false};
                    SurfaceOutput::Attribute(data,nearest)
                }else if named(out,"Is Hit")||named(out,"Is Valid"){SurfaceOutput::Valid}
                else if named(out,"Hit Position"){SurfaceOutput::Position}
                else if named(out,"Hit Normal"){SurfaceOutput::Normal}
                else if named(out,"Hit Distance"){SurfaceOutput::Distance}
                else {bail!("unsupported surface sample output");};
                let Some((tree,corners,groups))=self.surface_groups(frame,index,&target,2)? else {
                    return default_value(out);
                };
                let sample = |output| Rc::new(Field::SampleSurface {
                    tree: tree.clone(), corners: corners.clone(), output, position: position.clone(), ray: ray.clone(),
                    groups: groups.clone(),
                });
                let attribute = matches!(output, SurfaceOutput::Attribute(..));
                let nearest = matches!(output, SurfaceOutput::Attribute(_, true));
                let value = sample(output);
                Ok(Value::Field(if let Some(alpha) = alpha {
                    Rc::new(Field::Color(value, sample(SurfaceOutput::Attribute(alpha, nearest))))
                } else if attribute && out.type_code == 14 {
                    Rc::new(Field::RotationMap(gn_field_ops::RotationMap::FromExpMap, value))
                } else { value }))
            }

            _ => unreachable!("geometry lookup node dispatch"),
        }
    }

    fn mesh_bevel_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        use simzone_components::{Component, replace_component, select_component};
        let node = &frame.tree.nodes[index];
        let anonymous = |name: &str| format!(".anon.{}.{:x}.{name}", frame.id, node.old);
        if !is_geometry(out) {
            return Ok(Value::Field(Rc::new(Field::Attribute(anonymous(&out.identifier), Kind::Bool))));
        }
        let Some(input) = self.geo(frame, index, &["Mesh"])? else { return Ok(Value::Geo(None)); };
        let segments = self.int_input(frame, index, "Segments")?;
        if segments < 1 { return Ok(Value::Geo(Some(input))); }
        let shape = self.float_input(frame, index, "Shape")?.clamp(0.0, 1.0);
        let vertices = self.int_input(frame, index, "Affect Kind")? == 0;
        let selection = self.field(frame, index, &["Selection"])?;
        let selection_domain = if vertices { Domain::Point } else { Domain::Edge };
        let offset_names = if vertices {
            &["Offset"][..]
        } else {
            &["Start Left Offset", "Start Right Offset", "End Left Offset", "End Right Offset"][..]
        };
        let offsets = offset_names.iter().map(|name| self.field(frame, index, &[*name]))
            .collect::<Result<Vec<_>>>()?;
        let miter = self.field(frame, index, &["Miter"])?;
        let spread = self.field(frame, index, &["Spread"])?;
        let profile = self.geo(frame, index, &["Profile"])?
            .map(|geo| select_component(&geo, Component::Curves, self.remaining)).transpose()?.flatten();
        let evaluated = profile.as_ref()
            .map(|profile| simzone_splines::evaluated(profile, self.remaining)).transpose()?;
        let profile = evaluated.as_ref().and_then(|g| {
            Some(&g.positions[..*g.curves.as_ref()?.ends.first()? as usize])
        }).unwrap_or_default();
        let outputs = ["Vertex Face", "Edge Face", "Outer Edge", "Mid Edge"].map(|name| {
            node.outputs.iter().find(|socket| named(socket, name)).filter(|socket| {
                frame.tree.links_to.values().flatten().any(|link| link.from_socket == socket.old)
            }).map(|socket| anonymous(&socket.identifier))
        });

        fn modify(
            interp: &mut Interp<'_, '_>, input: &Rc<Geo>,
            visit: &mut impl FnMut(&mut Interp<'_, '_>, &Rc<Geo>) -> Result<Option<Geo>>,
        ) -> Result<Option<Rc<Geo>>> {
            let mesh = select_component(input, Component::Mesh, interp.remaining)?;
            let mut changed = match mesh {
                Some(mesh) => visit(interp, &mesh)?
                    .map(|output| replace_component(input, Component::Mesh, output, interp.remaining))
                    .transpose()?.flatten(),
                None => None,
            };
            if let Some(instances) = &input.instances {
                for (i, reference) in instances.references.iter().enumerate() {
                    if let Some(reference) = reference && let Some(new) = modify(interp, reference, visit)? {
                        let geometry = changed.get_or_insert_with(|| input.clone());
                        Rc::make_mut(geometry).instances.as_mut().unwrap().references[i] = Some(new);
                    }
                }
            }
            Ok(changed)
        }

        let mut visit = |interp: &mut Interp<'_, '_>, mesh: &Rc<Geo>| {
            let mut fields = FieldEval::shared(mesh, selection_domain, interp.remaining, &mut interp.normals);
            let selection = fields.bools(&selection)?;
            if !selection.contains(&true) { return Ok(None); }
            let mut values = std::array::from_fn(|_| Vec::new());
            for (dst, field) in values.iter_mut().zip(&offsets) {
                let data = fields.eval(field)?;
                dst.extend_from_slice(floats(&data)?);
            }
            drop(fields);
            if values.iter().flatten().all(|&v| v <= 0.0) { return Ok(None); }
            let mut fields = FieldEval::shared(mesh, Domain::Corner, interp.remaining, &mut interp.normals);
            let miter = fields.bools(&miter)?;
            let spread = if miter.contains(&true) {
                let data = fields.eval(&spread)?;
                floats(&data)?.to_vec()
            } else {
                Vec::new()
            };
            drop(fields);
            gn_topology::bevel(interp.file, mesh, super::bm_bevel::GeometryBevel {
                selection, offsets: values, miter, spread, outputs: outputs.clone(),
            }, vertices, segments as usize, shape, profile, interp.remaining)
        };
        Ok(Value::Geo(Some(modify(self, &input, &mut visit)?.unwrap_or(input))))
    }

    #[inline(never)]
    fn compute_topology_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let tree = &frame.tree;
        let node = &tree.nodes[index];
        let anonymous = |name: &str| format!(".anon.{}.{:x}.{name}", frame.id, node.old);
        let done = |geo: Geo| -> Result<Value> { Ok(Value::Geo(Some(Rc::new(geo)))) };
        match node.idname.as_str() {
            "GeometryNodeMeshBevel" => self.mesh_bevel_node(frame, index, out),
            "GeometryNodeTriangulate" | "GeometryNodeSplitEdges" | "GeometryNodeDualMesh"
            | "GeometryNodeSubdivisionSurface" | "GeometryNodeConvexHull" => {
                let Some(geo)=self.geo(frame,index,&["Mesh","Geometry"])? else {return Ok(Value::Geo(None));};
                ensure!(geo.instances.is_none(),"unsupported topology on instances");
                if node.idname!="GeometryNodeConvexHull" {
                    ensure!(geo.curves.is_none()&&!geo.cloud,"expected a mesh");
                }
                match node.idname.as_str() {
                    "GeometryNodeTriangulate" | "GeometryNodeSplitEdges" => {
                        let split=node.idname=="GeometryNodeSplitEdges";
                        let selected=self.field(frame,index,&["Selection"])?;
                        let domain=if split {Domain::Edge}else{Domain::Face};
                        let selection=FieldEval::shared(&geo,domain,self.remaining,&mut self.normals).bools(&selected)?;
                        if !selection.contains(&true) { return Ok(Value::Geo(Some(geo))); }
                        if split {
                            done(gn_topology::split_edges(&geo,&selection,self.remaining)?)
                        } else {
                            let quad=self.int_input(frame,index,"Quad Method")?;
                            let ngon=self.int_input(frame,index,"N-gon Method")?;
                            done(gn_topology::triangulate(&geo,&selection,quad,ngon,self.remaining)?)
                        }
                    }
                    "GeometryNodeDualMesh" => {
                        let boundaries=self.bool_input(frame,index,"Keep Boundaries")?;
                        done(gn_topology::dual(&geo,boundaries,self.remaining)?)
                    }
                    "GeometryNodeConvexHull" => done(gn_topology::hull(&geo,self.remaining)?),
                    _ => {
                        let levels=self.int_input(frame,index,"Level")?.max(0) as u32;
                        if levels==0 {return Ok(Value::Geo(Some(geo)));}
                        let limit=self.bool_input(frame,index,"Limit Surface")?;
                        if levels >= 16 || (!limit && levels >= 11) { return Ok(Value::Geo(None)); }
                        let quality=self.int_input(frame,index,"Quality")?.clamp(1,10) as u32;
                        let uv_smooth=self.int_input(frame,index,"UV Smooth")? as u8;
                        let preserve_corners=self.int_input(frame,index,"Boundary Smooth")? == 1;
                        let edge=self.field(frame,index,&["Edge Crease"])?;
                        let vert=self.field(frame,index,&["Vertex Crease"])?;
                        let mut zero = |field: &Rc<Field>| -> Result<bool> {
                            Ok(self.is_const(field) && matches!(self.constant(field)?, Scalar::Float(v) if v <= 0.0))
                        };
                        let creases = if zero(&edge)? && zero(&vert)? { None } else {
                            let mut evaluate = |domain, field: &Rc<Field>| -> Result<Vec<f32>> {
                                let data = FieldEval::shared(&geo, domain, self.remaining, &mut self.normals).eval(field)?;
                                Ok(floats(&data)?.iter().map(|&v| v.clamp(0.0, 1.0)).collect())
                            };
                            Some((evaluate(Domain::Point, &vert)?, evaluate(Domain::Edge, &edge)?))
                        };
                        done(gn_topology::subsurf(self.file, &geo, gn_topology::SubsurfOptions {
                            levels, quality, limit, uv_smooth, preserve_corners, creases,
                        }, self.remaining)?)
                    }
                }
            }
            "GeometryNodeMeshBoolean" => {
                use super::boolean::Solver;
                let edge_attr = anonymous("Intersecting Edges");
                if !is_geometry(out) {
                    ensure!(named(out,"Intersecting Edges"),"unsupported Boolean field");
                    return Ok(Value::Field(Rc::new(Field::Attribute(edge_attr,Kind::Bool))));
                }
                let solver = match node.custom2 {
                    0 => {
                        let option = |name| node.inputs.iter().any(|socket| named(socket,name));
                        Solver::Exact(super::boolean::exact::Options {
                            use_self: option("Self Intersection") && self.bool_input(frame,index,"Self Intersection")?,
                            hole_tolerant: option("Hole Tolerant") && self.bool_input(frame,index,"Hole Tolerant")?,
                        })
                    }
                    1 => Solver::Float(1e-6),
                    _ => Solver::Manifold,
                };
                let operation=match node.custom1 {
                    0=>super::boolean::Operation::Intersect,
                    1=>super::boolean::Operation::Union,
                    2=>super::boolean::Operation::Difference,
                    _=>bail!("unsupported Boolean operation"),
                };
                let base=if operation==super::boolean::Operation::Difference {
                    self.geo(frame,index,&["Mesh 1"])?
                } else {None};
                let socket=find_input(node,&["Mesh 2","Mesh"])?;
                let mut operands=Vec::new();
                let mut unresolved=false;
                if let Some(links)=tree.links_to.get(&socket.old) {
                    for link in links {
                        let from=*tree.by_old.get(&link.from_node).context("dangling Boolean link")?;
                        match self.output(frame,from,link.from_socket) {
                            Ok(Value::Geo(Some(mesh)))=>operands.push(mesh),
                            Ok(Value::Geo(None))=>{},
                            Ok(_)=>bail!("expected Boolean operand mesh"),
                            Err(_)=>unresolved=true,
                        }
                    }
                }
                ensure!(!unresolved,"Boolean inputs not evaluated yet");
                let parts: Vec<_> = operands.iter().map(Rc::as_ref).collect();
                Ok(Value::Geo(gn_topology::boolean_mesh(
                    base.as_deref(),&parts,operation,solver,&edge_attr,self.remaining,
                )?.map(Rc::new)))
            }
            "GeometryNodeSubdivideMesh" => {
                let geo = self.geo(frame, index, &["Mesh"])?;
                let level = self.field(frame, index, &["Level"])?;
                let Scalar::Int(level) = self.constant(&level)? else {
                    bail!("unsupported subdivision level");
                };
                match geo {
                    Some(geo) if level > 0 => {
                        ensure!(geo.curves.is_none()&&geo.instances.is_none()&&!geo.cloud,"subdivision requires a mesh");
                        ensure!(level <= 15, "unsupported subdivision level");
                        done(mesh_subdiv::subdivide(
                            &geo,
                            level as u32,
                            &mut *self.remaining,
                        )?)
                    }
                    geo => Ok(Value::Geo(geo)),
                }
            }
            "GeometryNodeExtrudeMesh" => {
                let (top, side) = (anonymous("Top"), anonymous("Side"));
                if !is_geometry(out) {
                    let name = if named(out, "Top") {
                        top
                    } else {
                        ensure!(named(out, "Side"), "unsupported extrude output");
                        side
                    };
                    return Ok(Value::Field(Rc::new(Field::Attribute(name, Kind::Bool))));
                }
                let Some(geo) = self.geo(frame, index, &["Mesh"])? else {
                    return Ok(Value::Geo(None));
                };
                ensure!(!geo.cloud && geo.instances.is_none() && geo.curves.is_none(), "extrusion requires a mesh");
                let mode = self.storage_int(node, "NodeGeometryExtrudeMesh", "mode")?;
                let domain = match mode {
                    0 => Domain::Point,
                    1 => Domain::Edge,
                    2 => Domain::Face,
                    _ => bail!("unsupported extrude mode {mode}"),
                };
                let individual = if domain == Domain::Face {
                    let input = self.field(frame, index, &["Individual"])?;
                    self.constant(&input)? == Scalar::Bool(true)
                } else {
                    false
                };
                let selection = self.field(frame, index, &["Selection"])?;
                let offset = self.field_or(frame, index, "Offset", Field::Normal)?;
                let scale = self.field(frame, index, &["Offset Scale", "Offset_Scale"])?;
                let single = self.is_const(&offset) && self.is_const(&scale);
                let mut eval = FieldEval::shared(&geo, domain, self.remaining, &mut self.normals);
                let selection = eval.bools(&selection)?;
                if !selection.contains(&true) {
                    return Ok(Value::Geo(Some(geo.clone())));
                }
                let offset = eval.eval(&offset)?;
                let scale = eval.eval(&scale)?;
                let offsets: Vec<[f32; 3]> = vectors(&offset)?
                    .iter()
                    .zip(floats(&scale)?)
                    .map(|(o, s)| mesh_nodes::scale(*o, *s))
                    .collect();
                drop(eval);
                let mut geo = self.copy(&geo)?;
                match domain {
                    Domain::Point => geo.extrude_vertices(&selection, &offsets, &top, &side, self.remaining)?,
                    Domain::Edge => geo.extrude_edges(&selection, &offsets, &top, &side, self.remaining)?,
                    Domain::Face if individual => {
                        geo.extrude_individual_faces(&selection, &offsets, &top, &side, self.remaining)?;
                    }
                    Domain::Face => geo.extrude_face_regions(
                        &selection, &offsets, single, Some(&top), Some(&side), self.remaining,
                    )?,
                    Domain::Corner => unreachable!(),
                }
                ensure!(
                    geo.positions.iter().flatten().all(|v| v.is_finite()),
                    "non-finite position"
                );
                done(geo)
            }
            "GeometryNodeSetMeshNormal" => self.set_mesh_normal(frame, index),
            "GeometryNodeSetShadeSmooth" => {
                let (domain, name) = match node.custom1 {
                    1 => (Domain::Edge, "sharp_edge"),
                    2 => (Domain::Face, "sharp_face"),
                    _ => bail!("unsupported shade smooth domain"),
                };
                let Some(geo) = self.geo(frame, index, &["Geometry", "Mesh"])? else {
                    return Ok(Value::Geo(None));
                };
                let selection = self.field(frame, index, &["Selection"])?;
                let smooth = self.field(frame, index, &["Shade Smooth", "Shade_Smooth"])?;
                // `set_sharp`: with constants, a false selection changes
                // nothing and smooth everywhere removes the attribute;
                // everything else is captured like a stored attribute.
                let constant = |interp: &mut Self, field: &Rc<Field>| -> Result<Option<bool>> {
                    if !interp.is_const(field) {
                        return Ok(None);
                    }
                    match interp.constant(field)? {
                        Scalar::Bool(value) => Ok(Some(value)),
                        _ => bail!("expected a boolean input"),
                    }
                };
                if geo.domain_size(domain) == 0 {
                    return Ok(Value::Geo(Some(geo)));
                }
                let chosen = (constant(self, &selection)?, constant(self, &smooth)?);
                match chosen {
                    (Some(false), Some(_)) => return Ok(Value::Geo(Some(geo))),
                    (Some(true), Some(true)) => {
                        if geo.attr(name).is_none() {
                            return Ok(Value::Geo(Some(geo)));
                        }
                        let mut geo = self.copy(&geo)?;
                        geo.attrs.retain(|attr| attr.name != name);
                        return done(geo);
                    }
                    _ => {}
                }
                let mut eval = FieldEval::shared(&geo, domain, self.remaining, &mut self.normals);
                let selection = eval.bools(&selection)?;
                let field = smooth;
                let smooth = eval.bools(&field)?;
                // Negating the field keeps how it is stored.
                let storage = captured(
                    &geo,
                    name,
                    domain,
                    Kind::Bool,
                    chosen.1.is_some(),
                    chosen.0 == Some(true),
                    eval.storage(&field),
                );
                let mut sharp = match geo.attr(name) {
                    Some(attr) => {
                        ensure!(attr.domain == domain, "unsupported sharpness attribute");
                        bools(&attr.data)?.to_vec()
                    }
                    None => vec![false; geo.domain_size(domain)],
                };
                for (i, value) in sharp.iter_mut().enumerate() {
                    if selection[i] {
                        *value = !smooth[i];
                    }
                }
                drop(eval);
                let mut geo = self.copy(&geo)?;
                geo.set_attr(name, domain, Data::Bool(sharp), storage);
                done(geo)
            }
            _ => unreachable!("topology node dispatch"),
        }
    }

    #[inline(never)]
    fn compute_mesh_edit_node(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let tree = &frame.tree;
        let node = &tree.nodes[index];
        let done = |geo: Geo| -> Result<Value> { Ok(Value::Geo(Some(Rc::new(geo)))) };
        match node.idname.as_str() {
            "GeometryNodeSetMaterial" => {
                let Some(geo) = self.geo(frame, index, &["Geometry"])? else {
                    return Ok(Value::Geo(None));
                };
                let socket = find_input(node, &["Material"])?;
                let Value::Material(material) = self.input(frame, index, socket)? else {
                    bail!("expected a material input");
                };
                let selection = self.field(frame, index, &["Selection"])?;
                let set_volume = self.is_const(&selection)
                    && matches!(self.constant(&selection)?,Scalar::Bool(true));
                let selection = FieldEval::shared(&geo,Domain::Face,self.remaining,&mut self.normals)
                    .eval(&selection)?;
                let selection = bools(&selection)?;
                if geo.face_count() == 0 && !set_volume {
                    return Ok(Value::Geo(Some(geo)));
                }
                let mut dst = self.copy(&geo)?;
                if geo.face_count() > 0 { dst.set_material(selection,material); }
                if set_volume {
                    if dst.volume.is_some() { dst.materials = vec![material]; }
                    if let Some(vol) = dst.components.iter_mut().find(|c| c.volume.is_some()) {
                        *vol = Rc::new(Geo { materials:vec![material], ..self.copy(vol)? });
                    }
                }
                done(dst)
            }
            "GeometryNodeJoinGeometry" => {
                let socket = find_input(node, &["Geometry"])?;
                let links = tree
                    .links_to
                    .get(&socket.old)
                    .map_or(&[][..], Vec::as_slice);
                // Reading an input is a unit of work, as running a node is.
                charge(self.remaining, links.len())?;
                let mut parts = Vec::with_capacity(links.len());
                // Ask for every input before giving up on the missing ones,
                // so a join with many inputs runs twice, not once per input.
                let asked = self.missing.len();
                for link in links {
                    let from = *tree.by_old.get(&link.from_node).context("dangling link")?;
                    match self.output(frame, from, link.from_socket) {
                        Ok(Value::Geo(Some(geo))) => parts.push(geo),
                        Ok(Value::Geo(None)) | Err(_) => {}
                        Ok(_) => bail!("expected a geometry input"),
                    }
                }
                ensure!(self.missing.len() == asked, "input not evaluated yet");
                if let [only] = parts.as_slice() {
                    return Ok(Value::Geo(Some(only.clone())));
                }
                if parts.iter().any(|part|!part.components.is_empty() || part.curves.is_some() || part.volume.is_some() || part.layers.is_some()) ||
                    parts.iter().any(|part|part.instances.is_some()) && parts.iter().any(|part|simzone_components::has_component(part)) ||
                    parts.iter().any(|part|part.curves.is_some()) && parts.iter().any(|part|part.curves.is_none()) ||
                    parts.iter().any(|part|part.cloud) && parts.iter().any(|part|!part.cloud)
                {
                    return Ok(Value::Geo(simzone_components::join_parts(&parts,self.remaining)?));
                }
                if parts.iter().any(|part|part.instances.is_some()) {
                    let sources:Vec<_>=parts.iter().filter_map(|part|part.instances.as_ref()).collect();
                    let instances=super::gn_instances::join(&sources,self.remaining)?;
                    return done(Geo {instances:Some(instances),complete:true,..Geo::default()});
                }
                // Several meshes are realized, which leaves out those
                // without vertices (`gather_meshes_to_realize`); a single
                // one left is copied as it is.
                let all_curves=parts.iter().all(|part|part.curves.is_some());
                let all_clouds=parts.iter().all(|part|part.cloud);
                ensure!(all_curves||parts.iter().all(|part|part.curves.is_none()),"joining mixed curves and meshes is unsupported");
                ensure!(all_clouds||parts.iter().all(|part|!part.cloud),"joining mixed point clouds and meshes is unsupported");
                let mut realized = parts.iter().filter(|part| !part.positions.is_empty());
                match (realized.next(), realized.next()) {
                    (None, _) => Ok(Value::Geo(None)),
                    (Some(only), None) => Ok(Value::Geo(Some(only.clone()))),
                    _ => {
                        let refs: Vec<&Geo> = parts.iter().map(|p| &**p).collect();
                        done(Geo::join(&refs,self.remaining)?)
                    }
                }
            }
            "GeometryNodeFlipFaces" => {
                let Some(geo) = self.geo(frame, index, &["Mesh"])? else {
                    return Ok(Value::Geo(None));
                };
                let selection = self.field(frame, index, &["Selection"])?;
                if geo.face_count() == 0 {
                    return Ok(Value::Geo(Some(geo)));
                }
                let selected = if self.is_const(&selection) {
                    match self.constant(&selection)? {
                        Scalar::Bool(value) => vec![value; geo.face_count()],
                        _ => bail!("expected a boolean selection"),
                    }
                } else {
                    let data =
                        FieldEval::shared(&geo, Domain::Face, self.remaining, &mut self.normals)
                            .eval(&selection)?;
                    bools(&data)?.to_vec()
                };
                if !selected.iter().any(|&value| value) {
                    return Ok(Value::Geo(Some(geo)));
                }
                let ranges: Vec<std::ops::Range<usize>> = geo
                    .face_offsets
                    .windows(2)
                    .map(|pair| pair[0] as usize..pair[1] as usize)
                    .collect();
                let mut geo = self.copy(&geo)?;
                for (range, &flip) in ranges.iter().zip(&selected) {
                    if !flip {
                        continue;
                    }
                    let size = range.len();
                    for j in 0..size / 2 {
                        let a = range.start + j + 1;
                        let b = range.end - 1 - j;
                        geo.corner_verts.swap(a, b);
                        geo.corner_edges.swap(a - 1, b);
                    }
                }
                for attr in &mut geo.attrs {
                    if attr.domain != Domain::Corner || attr.storage == Storage::Single {
                        continue;
                    }
                    for (range, &flip) in ranges.iter().zip(&selected) {
                        if !flip {
                            continue;
                        }
                        let start = range.start + 1;
                        let count = range.len().saturating_sub(1);
                        match &mut attr.data {
                            Data::Bool(values) => values[start..start + count].reverse(),
                            Data::Int(values) => values[start..start + count].reverse(),
                            Data::Float(values) => values[start..start + count].reverse(),
                            Data::Vector(values) => values[start..start + count].reverse(),
                            Data::Matrix(values) => values[start..start + count].reverse(),
                        }
                    }
                }
                geo.source = false;
                geo.check()?;
                done(geo)
            }
            _ => unreachable!("mesh edit node dispatch"),
        }
    }

    #[inline(never)]
    fn compute_primitive_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let tree = &frame.tree;
        let node = &tree.nodes[index];
        let anonymous = |name: &str| format!(".anon.{}.{:x}.{name}", frame.id, node.old);
        let done = |geo: Geo| -> Result<Value> { Ok(Value::Geo(Some(Rc::new(geo)))) };
        match node.idname.as_str() {
            "GeometryNodeMeshCube" | "GeometryNodeMeshGrid" => {
                let name = anonymous("UV Map");
                if !is_geometry(out) {
                    ensure!(named(out, "UV Map"), "unsupported primitive output");
                    return Ok(Value::Field(Rc::new(Field::Attribute(name, Kind::Vector))));
                }
                let uv = tree.links_to.values().flatten().any(|link| {
                    link.from_node == node.old && link.from_socket_identifier == "UV Map"
                }).then_some(name.as_str());
                let nx = self.int_input(frame, index, "Vertices X")?;
                let ny = self.int_input(frame, index, "Vertices Y")?;
                if node.idname == "GeometryNodeMeshCube" {
                    let nz = self.int_input(frame, index, "Vertices Z")?;
                    let size = self.vector_input(frame, index, "Size")?.to_array();
                    done(gn_primitives::cube([nx, ny, nz], size, uv, self.remaining)?)
                } else {
                    if nx < 1 || ny < 1 {
                        return Ok(Value::Geo(None));
                    }
                    let x = self.float_input(frame, index, "Size X")?;
                    let y = self.float_input(frame, index, "Size Y")?;
                    done(gn_primitives::grid([nx, ny], [x, y], uv, self.remaining)?)
                }
            }
            "GeometryNodeMeshIcoSphere" => {
                let name = anonymous("UV Map");
                if !is_geometry(out) {
                    ensure!(named(out, "UV Map"), "unsupported icosphere output");
                    return Ok(Value::Field(Rc::new(Field::Attribute(name, Kind::Vector))));
                }
                let uv = tree.links_to.values().flatten().any(|link| {
                    link.from_node == node.old && link.from_socket_identifier == "UV Map"
                }).then_some(name.as_str());
                let radius = self.float_input(frame, index, "Radius")?;
                let level = self.int_input(frame, index, "Subdivisions")?;
                done(gn_primitives::ico(level, radius, uv, self.remaining)?)
            }
            "GeometryNodeMeshCircle" => {
                let n = self.int_input(frame, index, "Vertices")?;
                if n < 3 { return Ok(Value::Geo(None)); }
                let r = self.float_input(frame, index, "Radius")?;
                let fill = self.storage_int(node, "NodeGeometryMeshCircle", "fill_type")?;
                done(gn_primitives::circle(n, r, fill, self.remaining)?)
            }
            "GeometryNodeMeshLine" => {
                let start = self.vector_input(frame, index, "Start Location")?;
                let offset = self.vector_input(frame, index, "Offset")?;
                let mode = self.storage_int(node, "NodeGeometryMeshLine", "mode")?;
                let (count, delta) = match mode {
                    0 => {
                        let total = offset - start;
                        match self.storage_int(node, "NodeGeometryMeshLine", "count_mode")? {
                            0 => {
                                let count = self.int_input(frame, index, "Count")?;
                                (count, total / count.saturating_sub(1).max(1) as f32)
                            }
                            1 => {
                                let resolution = self.float_input(frame, index, "Resolution")?.max(0.0001);
                                ((total.length() / resolution) as i32, total.normalize_or_zero() * resolution)
                            }
                            _ => bail!("unsupported mesh line count mode"),
                        }
                    }
                    1 => (self.int_input(frame, index, "Count")?, offset),
                    _ => bail!("unsupported mesh line mode"),
                };
                let count = if mode == 0 && self.storage_int(node, "NodeGeometryMeshLine", "count_mode")? == 1 {
                    count.checked_add(1).context("mesh line count overflow")?
                } else {
                    count
                };
                done(gn_primitives::line(count, start, delta, self.remaining)?)
            }
            "GeometryNodeMeshCylinder" | "GeometryNodeMeshCone" => {
                let names = ["Top", "Bottom", "Side"].map(anonymous);
                let uv = anonymous("UV Map");
                if !is_geometry(out) {
                    if named(out, "UV Map") {
                        return Ok(Value::Field(Rc::new(Field::Attribute(uv, Kind::Vector))));
                    }
                    let i = ["Top", "Bottom", "Side"].iter().position(|name| named(out, name))
                        .context("unsupported cone or cylinder output")?;
                    return Ok(Value::Field(Rc::new(Field::Attribute(names[i].clone(), Kind::Bool))));
                }
                let n = self.int_input(frame, index, "Vertices")?;
                let sides = self.int_input(frame, index, "Side Segments")?;
                let depth = self.float_input(frame, index, "Depth")?;
                let centered = node.idname == "GeometryNodeMeshCylinder";
                let (top, bottom, storage) = if centered {
                    let radius = self.float_input(frame, index, "Radius")?;
                    (radius, radius, "NodeGeometryMeshCylinder")
                } else {
                    (
                        self.float_input(frame, index, "Radius Top")?,
                        self.float_input(frame, index, "Radius Bottom")?,
                        "NodeGeometryMeshCone",
                    )
                };
                let fill = self.storage_int(node, storage, "fill_type")?;
                let caps = if fill != 0 { self.int_input(frame, index, "Fill Segments")? } else { 1 };
                if n < 3 || sides < 1 || caps < 1 { return Ok(Value::Geo(None)); }
                done(gn_primitives::cone(
                    n, sides, caps, top, bottom, depth, centered, fill,
                    std::array::from_fn(|i| tree.links_to.values().flatten().any(|link| {
                        link.from_node == node.old && link.from_socket_identifier == ["Top", "Bottom", "Side"][i]
                    }).then_some(names[i].as_str())),
                    tree.links_to.values().flatten().any(|link| link.from_node == node.old
                        && link.from_socket_identifier == "UV Map").then_some(uv.as_str()), self.remaining,
                )?)
            }
            "GeometryNodeMeshUVSphere" => {
                let uv = anonymous("UV Map");
                if !is_geometry(out) {
                    ensure!(named(out, "UV Map"), "unsupported sphere output");
                    return Ok(Value::Field(Rc::new(Field::Attribute(uv, Kind::Vector))));
                }
                let segments = self.field(frame, index, &["Segments"])?;
                let rings = self.field(frame, index, &["Rings"])?;
                let radius = self.field(frame, index, &["Radius"])?;
                let Scalar::Int(segments) = self.constant(&segments)? else {
                    bail!("expected integer segments");
                };
                let Scalar::Int(rings) = self.constant(&rings)? else {
                    bail!("expected integer rings");
                };
                let Scalar::Float(radius) = self.constant(&radius)? else {
                    bail!("expected float radius");
                };
                ensure!(segments >= 3 && rings >= 2, "invalid sphere resolution");
                let segments = segments as usize;
                let rings = rings as usize;
                let count = segments
                    .checked_mul(rings)
                    .and_then(|v| v.checked_mul(2))
                    .context("sphere size")?;
                charge(self.remaining, count)?;
                let mut sphere = mesh_nodes::uv_sphere(radius, segments, rings);
                sphere.materials.push(0);
                if tree.links_to.values().flatten().any(|link| {
                    link.from_node == node.old && link.from_socket_identifier == "UV Map"
                }) {
                    sphere.set_attr(&uv, Domain::Corner, Data::Vector(gn_primitives::sphere_uvs(segments,rings)), Storage::Array);
                }
                done(sphere)
            }
            "GeometryNodeDistributePointsOnFaces" => {
                let method = node.custom1;
                ensure!(matches!(method, 0 | 1), "unsupported distribute method");
                if !is_geometry(out) {
                    let name = if named(out, "Normal") { "Normal" } else { "Rotation" };
                    return Ok(Value::Field(Rc::new(Field::Attribute(anonymous(name), Kind::Vector))));
                }
                let Some(mesh) = self.geo(frame, index, &["Mesh"])? else {
                    return Ok(Value::Geo(None));
                };
                super::gn_distribute::ensure_mesh(&mesh)?;
                let selection = self.field(frame, index, &["Selection"])?;
                let seed_field = self.field(frame, index, &["Seed"])?;
                let Scalar::Int(seed_raw) = self.constant(&seed_field)? else {
                    bail!("expected a constant seed");
                };
                let seed = seed_raw.wrapping_mul(5_383_843);
                let linked = |name| tree.links_to.values().flatten().any(|link|
                    link.from_node == node.old && link.from_socket_identifier == name);
                let normal_used = linked("Normal");
                let rotation_used = linked("Rotation");
                let need_normals = normal_used || rotation_used;
                let sample = if method == 0 {
                    let density_field = self.field(frame, index, &["Density"])?;
                    if self.is_const(&selection) && self.is_const(&density_field) {
                        let Scalar::Bool(selected) = self.constant(&selection)? else {
                            bail!("expected a boolean selection");
                        };
                        if !selected { return Ok(Value::Geo(None)); }
                        let Scalar::Float(d) = self.constant(&density_field)? else {
                            bail!("expected a float density");
                        };
                        super::gn_distribute::sample_points(
                            &mesh,
                            None,
                            Some(d.max(0.0)),
                            seed,
                            None,
                            need_normals,
                        )?
                    } else {
                        let corners = mesh.domain_size(Domain::Corner);
                        let mut eval = FieldEval::shared(
                            &mesh,
                            Domain::Corner,
                            self.remaining,
                            &mut self.normals,
                        );
                        let sel = eval.bools(&selection)?;
                        let density = eval.eval(&density_field)?;
                        let density = floats(&density)?.to_vec();
                        drop(eval);
                        let mut factors = vec![0.0f32; corners];
                        for i in 0..corners {
                            if sel[i] {
                                factors[i] = density[i].max(0.0);
                            }
                        }
                        super::gn_distribute::sample_points(
                            &mesh,
                            Some(&factors),
                            None,
                            seed,
                            None,
                            need_normals,
                        )?
                    }
                } else {
                    let min_field = self.field(frame, index, &["Distance Min"])?;
                    let Scalar::Float(min_distance) = self.constant(&min_field)? else {
                        bail!("unsupported poisson distance");
                    };
                    let max_field = self.field(frame, index, &["Density Max"])?;
                    let Scalar::Float(density_max) = self.constant(&max_field)? else {
                        bail!("unsupported poisson density max");
                    };
                    if density_max <= 0.0 {
                        return Ok(Value::Geo(None));
                    }
                    let factor_field = self.field(frame, index, &["Density Factor"])?;
                    let corners = mesh.domain_size(Domain::Corner);
                    let mut eval =
                        FieldEval::shared(&mesh, Domain::Corner, self.remaining, &mut self.normals);
                    let sel = eval.bools(&selection)?;
                    let factors_data = eval.eval(&factor_field)?;
                    let factor_values = floats(&factors_data)?.to_vec();
                    drop(eval);
                    let mut factors = vec![0.0f32; corners];
                    for i in 0..corners {
                        if sel[i] {
                            factors[i] = factor_values[i].max(0.0);
                        }
                    }
                    super::gn_distribute::sample_points(
                        &mesh,
                        None,
                        Some(density_max),
                        seed,
                        Some((min_distance, &factors)),
                        need_normals,
                    )?
                };
                let Some(sample) = sample else {
                    return Ok(Value::Geo(None));
                };
                let normal = normal_used.then(|| anonymous("Normal"));
                let rotation = rotation_used.then(|| anonymous("Rotation"));
                done(super::gn_distribute::build_cloud(&mesh, sample, normal, rotation, node.custom2 != 0)?)
            }
            _ => unreachable!("primitive node dispatch"),
        }
    }

    #[inline(never)]
    fn compute_instance_merge_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let done = |geo: Geo| -> Result<Value> { Ok(Value::Geo(Some(Rc::new(geo)))) };
        match node.idname.as_str() {
            "GeometryNodeInstanceOnPoints" => {
                ensure!(named(out, "Instances"), "unsupported instance output");
                let Some(points) = self.geo(frame, index, &["Points"])? else {
                    return Ok(Value::Geo(None));
                };
                ensure!(
                    points.instances.is_none(),
                    "unsupported instance on instances"
                );
                let selection_field = self.field(frame, index, &["Selection"])?;
                let pick_field = self.field(frame, index, &["Pick Instance"])?;
                let index_field =
                    self.field_or(frame, index, "Instance Index", Field::IdOrIndex)?;
                let rotation = self.input(frame,index,find_input(node,&["Rotation"])?)?;
                let scale_field = self.field(frame, index, &["Scale"])?;
                let count = points.domain_size(Domain::Point);
                let selection_const = if self.is_const(&selection_field) {
                    let Scalar::Bool(v) = self.constant(&selection_field)? else {
                        bail!("expected a boolean selection");
                    };
                    Some(vec![v; count])
                } else {
                    None
                };
                let pick_const = if self.is_const(&pick_field) {
                    let Scalar::Bool(v) = self.constant(&pick_field)? else {
                        bail!("expected a boolean pick field");
                    };
                    Some(vec![v; count])
                } else {
                    None
                };
                let mut eval =
                    FieldEval::shared(&points, Domain::Point, self.remaining, &mut self.normals);
                let selection = match selection_const {
                    Some(v) => v,
                    None => eval.bools(&selection_field)?,
                };
                let pick = match pick_const {
                    Some(v) => v,
                    None => eval.bools(&pick_field)?,
                };
                let indices = if pick.iter().any(|&v| v) {
                    let data = eval.eval(&convert(index_field, Kind::Int))?;
                    match &*data {
                        Data::Int(v) => v.clone(),
                        _ => bail!("expected integer instance index"),
                    }
                } else {
                    vec![0; count]
                };
                let scale_data = eval.eval(&convert(scale_field, Kind::Vector))?;
                let scale = vectors(&scale_data)?;
                let (constant, angles) = match rotation {
                    Value::Rotation(q) => (q,None),
                    Value::Field(field) => (Quat::IDENTITY,Some(eval.eval(&field)?)),
                    _ => bail!("expected instance rotation"),
                };
                let angles = angles.as_deref().map(vectors).transpose()?;
                let rotation = |i:usize| angles.map_or(constant, |v| euler(v[i]));
                drop(eval);
                let instance = self.geo(frame, index, &["Instance"])?;
                let result = super::gn_instances::instance_on_points(
                    &points,
                    super::gn_instances::InstanceInput {
                        selection: &selection,
                        pick: &pick,
                        indices: &indices,
                        rotation,
                        scale,
                        instance,
                    },
                )?;
                if result
                    .instances
                    .as_ref()
                    .is_some_and(|instances| instances.handles.is_empty())
                {
                    return Ok(Value::Geo(None));
                }
                done(result)
            }
            "GeometryNodeTranslateInstances" | "GeometryNodeRotateInstances" | "GeometryNodeScaleInstances" => {
                let Some(geo) = self.geo(frame,index,&["Instances"])? else {return Ok(Value::Geo(None));};
                let Some(instances)=geo.instances.as_ref() else {return Ok(Value::Geo(Some(geo)));};
                let selection=self.field(frame,index,&["Selection"])?;
                let local=self.field(frame,index,&["Local Space"])?;
                let translating=node.idname=="GeometryNodeTranslateInstances";
                let rotating=node.idname=="GeometryNodeRotateInstances";
                let parameter=self.field(frame,index,&[if translating {"Translation"}else if rotating {"Pivot Point"}else{"Scale"}])?;
                let center=if translating||rotating {None}else{Some(self.field(frame,index,&["Center"])?)};
                let rotation=if rotating {Some(self.rotation_input(frame,index,"Rotation")?)} else {None};
                charge(self.remaining,instances.handles.len())?;
                let points=Geo {
                    positions:instances.transforms.iter().map(|m|m.w_axis.truncate().to_array()).collect(),
                    attrs:instances.attrs.clone(), complete:true, ..Geo::default()
                };
                let mut eval=FieldEval::new(&points,Domain::Point,self.remaining);
                let selection=eval.bools(&selection)?;
                let local=eval.bools(&local)?;
                let parameter=eval.eval(&parameter)?;
                let center=center.map(|field|eval.eval(&field)).transpose()?;
                drop(eval);
                let vector=vectors(&parameter)?;
                let centers=center.as_deref().map(vectors).transpose()?;
                let mut output=self.copy(&geo)?;
                let target=output.instances.as_mut().expect("instance component present");
                for (i, matrix) in target.transforms.iter_mut().enumerate() {
                    if !selection[i] {continue;}
                    let v=Vec3::from_array(vector[i]);
                    if let Some(rotation)=rotation {
                        let (rotation,pivot)=if local[i] {
                            let (rx,ry,rz)=rotation.to_euler(glam::EulerRot::XYZEx);
                            let axis=|v:Vec3,angle| {
                                let v=v.normalize_or_zero();
                                if v==Vec3::ZERO {Quat::IDENTITY}else{Quat::from_axis_angle(v,angle)}
                            };
                            (axis(matrix.z_axis.truncate(),rz)*axis(matrix.y_axis.truncate(),ry)*axis(matrix.x_axis.truncate(),rx),matrix.transform_point3(v))
                        } else {(rotation,v)};
                        *matrix=Mat4::from_translation(pivot)*Mat4::from_quat(rotation)*Mat4::from_translation(-pivot)* *matrix;
                    } else {
                        let delta=if translating {Mat4::from_translation(v)} else {
                            let pivot=Vec3::from_array(centers.expect("scale center")[i]);
                            Mat4::from_translation(pivot)*Mat4::from_scale(v)*Mat4::from_translation(-pivot)
                        };
                        *matrix=if local[i] {*matrix*delta}else{delta* *matrix};
                    }
                }
                done(output)
            }
            "GeometryNodeRealizeInstances" => self.realize_node(frame,index),
            "GeometryNodeMergeByDistance" => {
                ensure!(named(out, "Geometry"), "unsupported merge output");
                let Some(geo) = self.geo(frame, index, &["Geometry"])? else {
                    return Ok(Value::Geo(None));
                };
                ensure!(geo.instances.is_none()&&geo.curves.is_none(), "unsupported merge input");
                let mode = if node.input("Mode").is_some() {
                    self.int_input(frame,index,"Mode")?
                }else{self.storage_int(node,"NodeGeometryMergeByDistance","mode")? as i32};
                ensure!(matches!(mode,0|1),"unsupported merge mode");
                let distance_field = self.field(frame, index, &["Distance"])?;
                let Scalar::Float(distance) = self.constant(&distance_field)? else {
                    bail!("unsupported merge distance");
                };
                let selection_field = self.field(frame, index, &["Selection"])?;
                let count = geo.domain_size(Domain::Point);
                let selection = if self.is_const(&selection_field) {
                    let Scalar::Bool(v) = self.constant(&selection_field)? else {
                        bail!("expected a boolean selection");
                    };
                    vec![v; count]
                } else {
                    let mut eval =
                        FieldEval::shared(&geo, Domain::Point, self.remaining, &mut self.normals);
                    let result = eval.bools(&selection_field);
                    drop(eval);
                    result?
                };
                let result=if mode==0||geo.cloud {
                    super::gn_merge::merge_by_distance_all(&geo,&selection,distance)?
                }else{
                    super::gn_merge::merge_by_distance_connected(&geo,&selection,distance)?
                };
                let Some(result)=result
                else {
                    return Ok(Value::Geo(Some(geo)));
                };
                done(result)
            }
            other => bail!("unsupported node {other}"),
        }
    }
}

fn geo_from_render(mesh: &super::RenderMesh, transform: Option<Mat4>) -> Result<Geo> {
    ensure!(!mesh.corner_normals, "unsupported corner normals target");
    let positions: Vec<[f32; 3]> = mesh
        .positions
        .iter()
        .map(|p| match transform {
            Some(m) => m.transform_point3(glam::Vec3::from_array(*p)).to_array(),
            None => *p,
        })
        .collect();
    let mut corner_verts = Vec::with_capacity(mesh.indices.len() * 3);
    let mut corner_edges = Vec::with_capacity(mesh.indices.len() * 3);
    let mut edges: Vec<[i32; 2]> = Vec::new();
    let mut edge_map: HashMap<(i32, i32), i32> = HashMap::new();
    let mut face_offsets = Vec::with_capacity(mesh.indices.len() + 1);
    face_offsets.push(0);
    for tri in &mesh.indices {
        let tri = [tri[0] as i32, tri[1] as i32, tri[2] as i32];
        corner_verts.extend_from_slice(&tri);
        for i in 0..3 {
            let (a, b) = (tri[i], tri[(i + 1) % 3]);
            let key = if a < b { (a, b) } else { (b, a) };
            let edge = match edge_map.get(&key) {
                Some(&edge) => edge,
                None => {
                    let edge = edges.len() as i32;
                    edges.push([key.0, key.1]);
                    edge_map.insert(key, edge);
                    edge
                }
            };
            corner_edges.push(edge);
        }
        face_offsets.push(corner_verts.len() as i32);
    }
    Ok(Geo {
        positions,
        edges: edges.into(),
        corner_verts: corner_verts.into(),
        corner_edges: corner_edges.into(),
        face_offsets: face_offsets.into(),
        ..Geo::default()
    })
}

/// How `try_capture_fields_on_geometry` leaves the attribute `name` it
/// writes. `constant` says the value does not depend on the geometry,
/// `full` that the selection is a constant true, `evaluated` how the value
/// field's result is stored.
fn captured(
    geo: &Geo,
    name: &str,
    domain: Domain,
    kind: Kind,
    constant: bool,
    full: bool,
    evaluated: Storage,
) -> Storage {
    if !full {
        // Written through the selection, or added as a filled array.
        return Storage::Array;
    }
    if constant {
        return Storage::Single;
    }
    if evaluated == Storage::Array {
        return Storage::Array;
    }
    // A value that turns out to be single is assigned as one value to an
    // attribute of this domain and type, and added as an array otherwise.
    // Where the attribute may be there or not, so may the single value.
    match geo.attr(name) {
        Some(attr) if attr.domain == domain && attr.data.kind() == kind => {
            if attr.storage == Storage::Unsure {
                Storage::Unsure
            } else {
                evaluated
            }
        }
        Some(_) => Storage::Array,
        None if geo.complete => Storage::Array,
        None => Storage::Unsure,
    }
}

fn natural_name_order(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut x, mut y) = (a.as_bytes(), b.as_bytes());
    let mut zeros = Ordering::Equal;
    while let (Some(&c), Some(&d)) = (x.first(), y.first()) {
        if c.is_ascii_digit() && d.is_ascii_digit() {
            let nx = x.iter().take_while(|c| c.is_ascii_digit()).count();
            let ny = y.iter().take_while(|c| c.is_ascii_digit()).count();
            let zx = x[..nx].iter().take_while(|&&c| c == b'0').count();
            let zy = y[..ny].iter().take_while(|&&c| c == b'0').count();
            let order = (nx-zx).cmp(&(ny-zy)).then_with(|| x[zx..nx].cmp(&y[zy..ny]));
            if order != Ordering::Equal { return order; }
            zeros = zeros.then(zx.cmp(&zy));
            (x,y)=(&x[nx..],&y[ny..]);
        } else {
            let order = (c != b'.').cmp(&(d != b'.'))
                .then_with(|| c.to_ascii_lowercase().cmp(&d.to_ascii_lowercase()));
            if order != Ordering::Equal { return order; }
            (x,y)=(&x[1..],&y[1..]);
        }
    }
    zeros.then_with(|| a.cmp(b))
}

fn procedural_attribute_name(name: &str) -> bool {
    !name.is_empty() && name != ".reference_index"
        && ![".anon.", ".a_", ".ba_", ".corner", ".edge", ".select", ".sculpt", ".hide", ".uv"]
            .iter().any(|prefix| name.starts_with(prefix))
}

fn attribute_domain(value:i64) -> Result<Domain> {
    match value {
        0=>Ok(Domain::Point),1=>Ok(Domain::Edge),2=>Ok(Domain::Face),3=>Ok(Domain::Corner),
        _=>bail!("unsupported attribute domain {value}"),
    }
}

fn statistic(output:&str,mut samples:Vec<f32>)->Result<f32> {
    let n=samples.len();
    if n==0 {return Ok(0.0);}
    let sum=||samples.iter().copied().sum::<f32>();
    let result=match output {
        "Sum"=>sum(),
        "Mean"=>sum()/n as f32,
        "Median"=>{
            samples.sort_unstable_by(f32::total_cmp);
            if n%2==0 {(samples[n/2-1]+samples[n/2])*0.5}else{samples[n/2]}
        }
        "Min"=>samples.iter().copied().fold(f32::INFINITY,f32::min),
        "Max"=>samples.iter().copied().fold(f32::NEG_INFINITY,f32::max),
        "Range"=>{
            let (min,max)=samples.iter().fold((f32::INFINITY,f32::NEG_INFINITY),|(a,b),&v|(a.min(v),b.max(v)));
            max-min
        }
        "Variance"|"Standard Deviation"=>{
            let mean=sum()/n as f32;
            let variance=samples.iter().map(|v|(v-mean)*(v-mean)).sum::<f32>()/n as f32;
            if output=="Variance"{variance}else{variance.sqrt()}
        }
        _=>bail!("unsupported statistic output {output}"),
    };
    Ok(result)
}

fn select(selection: &[bool], new: &Data, old: &Data) -> Data {
    fn pick<T: Copy>(selection: &[bool], new: &[T], old: &[T]) -> Vec<T> {
        selection
            .iter()
            .enumerate()
            .map(|(i, &s)| if s { new[i] } else { old[i] })
            .collect()
    }
    match (new, old) {
        (Data::Bool(n), Data::Bool(o)) => Data::Bool(pick(selection, n, o)),
        (Data::Int(n), Data::Int(o)) => Data::Int(pick(selection, n, o)),
        (Data::Float(n), Data::Float(o)) => Data::Float(pick(selection, n, o)),
        (Data::Vector(n), Data::Vector(o)) => Data::Vector(pick(selection, n, o)),
        _ => unreachable!("same attribute kind"),
    }
}

fn scene_record<'a>(file: &'a Blend<'_>) -> Result<ba_blend::Value<'a>> {
    file
        .ids("GLOB")
        .next()
        .and_then(|value| value.follow("curscene"))
        .filter(|value| value.ty() == "Scene")
        .or_else(|| file.ids("SC").next())
        .context("missing scene")
}

pub(super) fn saved_frame(file: &Blend<'_>) -> Result<f32> {
    let scene = scene_record(file)?;
    Ok(scene.int("r.cfra") as i32 as f32 + scene.float("r.subframe"))
}

fn modifier_group(file: &Blend<'_>, modifier: u64) -> Option<u64> {
    let group = file.get(modifier)?.ptr("node_group");
    (group != 0).then_some(group)
}

/// The materials in a mesh data-block's own slots (`Mesh.mat`).
pub(super) fn mesh_materials(file: &Blend<'_>, mesh: u64) -> Result<Vec<u64>> {
    let data = file
        .get(mesh)
        .filter(|value| value.ty() == "Mesh")
        .context("missing mesh data")?;
    let count = usize::try_from(data.int("totcol"))
        .ok()
        .context("material slot count")?;
    let mut materials: Vec<u64> = data.pointers("mat").collect();
    ensure!(materials.len() >= count, "truncated material slots");
    materials.truncate(count);
    Ok(materials)
}

/// The material each evaluated slot shows (`BKE_object_material_get_eval`):
/// the object's own when its slot is linked to the object and holds one,
/// the data's otherwise. `object` lists the object's slots as (linked to
/// the object, its material).
pub(super) fn slot_materials(data: &[u64], object: &[(bool, u64)]) -> Vec<u64> {
    (0..data.len().max(object.len()))
        .map(|slot| match object.get(slot) {
            Some(&(true, material)) if material != 0 => material,
            _ => data.get(slot).copied().unwrap_or(0),
        })
        .collect()
}

/// The geometry a Geometry Nodes modifier receives.
pub(super) enum Input<'m> {
    EvaluatedMesh(&'m BlendMesh),
    /// A stack mesh, and the object's stored mesh when the stack has
    /// changed its topology.
    Mesh(&'m BlendMesh, Option<&'m BlendMesh>),
    /// The result of the previous Geometry Nodes modifier, attributes included.
    Geo(Box<Geo>),
}

/// Evaluate the modifier's node group on `input`. `None` when the modifier
/// has no node group; an error when the graph is outside the ported set.
pub(super) fn evaluate<'a>(
    file: &Blend<'_>,
    modifier: u64,
    input: Input<'_>,
    remaining: &mut usize,
    context: Option<&NodesContext<'a>>,
    self_object: u64,
) -> Option<Result<Geo>> {
    let group = modifier_group(file, modifier)?;
    let run = || -> Result<Geo> {
        let input = geometry_input(file, input, self_object)?;
        let inputs = file.get(modifier).and_then(ModifierInputs::read);
        evaluate_group_with_inputs(file, None, group, input, remaining, context, self_object, inputs, modifier)
    };
    Some(run())
}

fn geometry_input(file: &Blend<'_>, input: Input<'_>, self_object: u64) -> Result<Geo> {
    Ok(match input {
            Input::Mesh(mesh, stored) => {
                let authored = stored.is_none();
                // The nodes see the mesh's own slots, not the object's.
                let slots;
                let materials = if let Some(slots)=mesh.evaluated_material_slots.as_deref() { slots } else {
                    slots=mesh_materials(file,mesh.old)?;
                    &slots
                };
                // The stack mesh has material indices clamped to those
                // slots. The file's own are read for an unchanged mesh;
                // one an earlier modifier rebuilt from clamped indices is
                // declined when clamping changed any.
                if let Some(stored) = stored {
                    let (attrs, _) = file.generic_attributes(stored)?;
                    let last = materials.len().saturating_sub(1);
                    ensure!(
                        attrs.iter().all(|attr| match &attr.values {
                            AttributeValues::Int(values) if attr.name == "material_index" => values
                                .iter()
                                .all(|&index| usize::try_from(index).is_ok_and(|i| i <= last)),
                            _ => true,
                        }),
                        "unsupported input material slots"
                    );
                }
                ensure!(
                    mesh.material_indices
                        .iter()
                        .all(|&index| usize::try_from(index)
                            .is_ok_and(|index| index < materials.len().max(1))),
                    "unsupported input material slots"
                );
                let mut geo = Geo::from_mesh(file, mesh, materials, authored)?;
                if file.get(self_object).is_some_and(|o|o.int("modifier_flag")&1!=0) {
                    let positions=if let Some(stored)=stored {
                        ensure!(mesh.positions.len()==stored.positions.len() && mesh.corner_verts==stored.corner_verts,
                            "rest_position through topology-changing input modifiers");
                        stored.positions.clone()
                    } else {mesh.positions.clone()};
                    geo.set_attr("rest_position",Domain::Point,Data::Vector(positions.into_vec()),Storage::Array);
                }
                geo.source = true;
                geo
            }
            Input::EvaluatedMesh(mesh) => {
                let slots;
                let materials=if let Some(mats)=mesh.evaluated_material_slots.as_deref() { mats } else {
                    slots=mesh_materials(file,mesh.old)?;
                    &slots
                };
                let mut geo = Geo::from_mesh(file, mesh, materials, false)?;
                geo.source = true;
                geo
            }
            Input::Geo(geo) => *geo,
    })
}

/// Evaluate node group `group` on `input`, charging the stack budget for
/// every node run, group frame and geometry, and for field buffers and
/// normals while they are kept.
#[allow(dead_code)]
pub(super) fn evaluate_group<'f>(
    file: &'f Blend<'_>,
    synthetic: Option<&'f Synthetic>,
    group: u64,
    input: Geo,
    remaining: &mut usize,
) -> Result<Geo> {
    evaluate_group_in(file, synthetic, group, input, remaining, None, 0)
}

pub(super) fn evaluate_group_in<'f, 'c>(
    file: &'f Blend<'_>,
    synthetic: Option<&'f Synthetic>,
    group: u64,
    input: Geo,
    remaining: &mut usize,
    context: Option<&'f NodesContext<'c>>,
    self_object: u64,
) -> Result<Geo> {
    evaluate_group_with_inputs(file, synthetic, group, input, remaining, context, self_object, None, 0)
}

fn evaluate_group_with_inputs<'f, 'c>(
    file: &'f Blend<'_>,
    synthetic: Option<&'f Synthetic>,
    group: u64,
    input: Geo,
    remaining: &mut usize,
    context: Option<&'f NodesContext<'c>>,
    self_object: u64,
    modifier_inputs: Option<ModifierInputs<'f>>,
    modifier: u64,
) -> Result<Geo> {
    let (geo, _) = simzone::evaluate(
        file, synthetic, group, input, remaining, context, self_object, modifier_inputs, modifier,
    )?;
    Ok(geo)
}

fn evaluate_group_step<'f, 'c>(
    file: &'f Blend<'_>,
    synthetic: Option<&'f Synthetic>,
    group: u64,
    input: Rc<Geo>,
    remaining: &mut usize,
    context: Option<&'f NodesContext<'c>>,
    self_object: u64,
    modifier_inputs: Option<ModifierInputs<'f>>,
    simulation: Option<simzone::Step>,
) -> Result<(Option<Rc<Geo>>, Option<simzone::Step>)> {
    let mut interp = new_interpreter(file, synthetic, input, remaining, context, self_object, modifier_inputs, simulation)?;
    let root = interp.root_frame(group)?;
    let output = root.tree.output.context("group without output")?;
    let node = &root.tree.nodes[output];
    // Further outputs would store attributes on the result.
    ensure!(
        node.flag & NODE_MUTED == 0
            && node.inputs.iter().skip(1).all(|s| s.idname == "NodeSocketVirtual"),
        "unsupported modifier outputs"
    );
    let socket = node.inputs.first().filter(|s| is_geometry(s)).context("group output without geometry")?;
    let Value::Geo(geo) = interp.drive(|interp| interp.input(&root, output, socket))? else {
        bail!("group output without geometry");
    };
    interp.drive_bake_targets(&root)?;
    Ok((geo, interp.simulation.take()))
}

fn new_interpreter<'f, 'a>(
    file: &'f Blend<'a>,
    synthetic: Option<&'f Synthetic>,
    input: Rc<Geo>,
    remaining: &'f mut usize,
    context: Option<&'f NodesContext<'f>>,
    self_object: u64,
    modifier_inputs: Option<ModifierInputs<'f>>,
    simulation: Option<simzone::Step>,
) -> Result<Interp<'f, 'a>> {
    charge(remaining, input.size())?;
    Ok(Interp {
        file,
        trees: HashMap::new(),
        frames: HashMap::new(),
        closure_calls: HashMap::new(),
        closure_bodies: HashMap::new(),
        closure_lists: HashMap::new(),
        obj_imports: HashMap::new(),
        point_imports: HashMap::new(),
        node_poses: HashMap::new(),
        frame_count: 0,
        repeats: HashMap::new(),
        poisson: HashMap::new(),
        foreach: HashMap::new(),
        memo: HashMap::new(),
        visiting: HashSet::new(),
        input: Some(input),
        modifier_inputs,
        interfaces: HashMap::new(),
        remaining: &mut *remaining,
        normals: Normals::default(),
        surfaces: HashMap::new(),
        heights: HashMap::new(),
        missing: Vec::new(),
        synthetic,
        context,
        self_object,
        simulation,
        overrides: HashMap::new(),
        shader_images: HashMap::new(),
        any_tree: false,
    })
}

impl Interp<'_, '_> {
    fn root_frame(&mut self, group: u64) -> Result<Rc<Frame>> {
        Ok(Rc::new(Frame {
            id: 0,
            depth: 0,
            tree: self.tree(group)?,
            parent: None,
            repeat: None,
            closure: None,
        }))
    }
}

/// Lower an evaluated geometry to the stack mesh. Attributes of `source`
/// that the interpreter does not model survive only on its own elements.
pub(super) fn lower(
    geo: &mut Geo,
    source: &BlendMesh,
    render: bool,
    keep_topology: bool,
    remaining: &mut usize,
) -> Result<BlendMesh> {
    if render && gn_surface_curves::has_curves(geo) {
        ensure!(geo.positions.is_empty() || geo.curves.is_some(),"mixed polygon and strand output");
        ensure!(geo.components.iter().all(|c| c.volume.is_some() || c.cloud),
            "mixed strand output has unsupported components");
        return Ok(BlendMesh {old:source.old,name:source.name.clone(),..BlendMesh::default()});
    }
    let mut polygon;
    // The evaluated mesh of an object is the geometry set's mesh component; the
    // other components are read from the geometry set.
    let non_mesh = geo.instances.is_some() || geo.cloud || geo.curves.is_some() || geo.volume.is_some()
        || geo.layers.is_some() || !geo.components.is_empty();
    let geo = if !render && non_mesh {
        use simzone_components::{Component, has_component, kind};
        let mesh = std::iter::once(&*geo).chain(geo.components.iter().map(Rc::as_ref))
            .find(|g| has_component(g) && kind(g) == Component::Mesh);
        polygon = match mesh {
            Some(mesh) => {
                charge(remaining,mesh.size())?;
                let mut mesh = mesh.clone();
                mesh.instances = None;
                mesh.components.clear();
                mesh.volume = None;
                mesh
            }
            None => Geo::default(),
        };
        &mut polygon
    } else if render && (gn_volume_codec::contains_volume(geo)
        || geo.cloud || geo.components.iter().any(|g| g.cloud))
    {
        let kind = simzone_components::kind;
        use simzone_components::Component::Mesh;
        ensure!(
            geo.components.iter().all(|g| g.cloud || matches!(kind(g), Mesh | simzone_components::Component::Volume))
                && (geo.cloud || matches!(kind(geo), Mesh | simzone_components::Component::Volume)),
            "non-polygon Geometry Nodes result contains unsupported components"
        );
        let mesh = if kind(geo) == Mesh { Some(&*geo) } else {
            geo.components.iter().find(|g| kind(g) == Mesh).map(Rc::as_ref)
        };
        polygon = match mesh {
            Some(mesh) => {
                charge(remaining,mesh.size())?;
                let mut mesh = mesh.clone();
                mesh.instances = None;
                mesh.components.clear();
                mesh
            }
            None => Geo::default(),
        };
        &mut polygon
    } else { geo };
    ensure!(geo.components.is_empty(), "mixed Geometry Nodes output requires Separate Components before polygon lowering");
    let mut mesh = if keep_topology { geo.to_mesh(&geo.materials, &geo.materials)? } else { geo.take_mesh()? };
    mesh.evaluated_material_slots = Some(geo.materials.clone().into());
    mesh.old = source.old;
    mesh.name = source.name.clone();
    let missing_other = source
        .float2_attributes
        .iter()
        .any(|a| a.domain == ba_blend::mesh::MeshDomain::Other)
        || source
            .colors
            .iter()
            .any(|c| c.domain == ba_blend::mesh::MeshDomain::Other);
    if missing_other {
        ensure!(
            geo.source
                && mesh.positions.len() == source.positions.len()
                && mesh.corner_verts == source.corner_verts
                && mesh.face_offsets == source.face_offsets,
            "unsupported attribute propagation"
        );
        mesh.uvs = source.uvs.clone();
        mesh.uv_maps = source.uv_maps.clone();
        mesh.float2_attributes = source.float2_attributes.clone();
        let velocity = mesh.colors.iter().position(|a| a.name == ".ba_pv.velocity")
            .map(|i| mesh.colors.swap_remove(i));
        mesh.colors = source.colors.iter().filter(|a| a.name != ".ba_pv.velocity").cloned().collect();
        mesh.colors.extend(velocity);
    }
    let same = geo.source
        && mesh.positions.len() == source.positions.len()
        && mesh.edges == source.edges
        && mesh.corner_verts == source.corner_verts
        && mesh.face_offsets == source.face_offsets;
    geo.decode_layers(&source.layers, &mut mesh, same);
    Ok(mesh)
}

/// Geometry inputs can reference an object directly or through an entire
/// collection. Include nested groups and modifier overrides in that walk.
pub(in crate::blend_bridge) fn dependency_ids(
    file: &Blend<'_>,
    modifier: ba_blend::Value<'_>,
    ids: &mut Vec<u64>,
) {
    let root = modifier.ptr("node_group");
    if root == 0 {
        return;
    }
    let mut pending = vec![root];
    let mut visited = HashSet::new();
    let overrides = ModifierInputs::read(modifier);
    let socket = |value: ba_blend::Value<'_>| match value.ty() {
        "bNodeSocketValueObject" | "bNodeSocketValueCollection" => value.ptr("value"),
        _ => 0,
    };
    while let Some(old) = pending.pop() {
        if old == 0 || !visited.insert(old) {
            continue;
        }
        ids.push(old);
        let Some(value) = file.get(old) else { continue };
        match value.ty() {
            "Collection" => {
                pending.extend(value.list("gobject").map(|member| member.ptr("ob")));
                pending.extend(value.list("children").map(|child| child.ptr("collection")));
            }
            "bNodeTree" => {
                for input in interface_inputs(value) {
                    let Some(default) = input.follow("socket_data") else { continue };
                    if !matches!(default.ty(), "bNodeSocketValueObject" | "bNodeSocketValueCollection") {
                        continue;
                    }
                    let override_id = (old == root)
                        .then_some(overrides)
                        .flatten()
                        .and_then(|inputs| {
                            let (prop, attribute, unsupported) = inputs.socket(input.string("identifier"));
                            prop.filter(|p| attribute.is_none() && !unsupported && p.int("type") == 7)
                                .map(|p| p.ptr("data.pointer"))
                        });
                    pending.push(override_id.unwrap_or_else(|| socket(default)));
                }
                for node in value.list("nodes") {
                    if node.string("idname") == "GeometryNodeGroup" {
                        pending.push(node.ptr("id"));
                    }
                    pending.extend(node.list("inputs").filter_map(|input| {
                        input.follow("default_value").map(socket).filter(|&id| id != 0)
                    }));
                }
            }
            _ => {}
        }
    }
}

/// Discover IDs reachable through sockets without demanding their nodes.
pub(super) fn materials(file: &Blend<'_>, modifier: u64) -> Option<Vec<u64>> {
    let root=modifier_group(file,modifier)?;
    let mut pending=vec![root];
    let overrides=file.get(modifier).and_then(ModifierInputs::read);
    let mut seen=HashSet::new();
    let mut material_ids=HashSet::new();
    let mut out=Vec::new();
    let push=|pending:&mut Vec<u64>,id:u64|{if id!=0 {pending.push(id);}};
    let material=|seen:&mut HashSet<_>,out:&mut Vec<_>,id|{if seen.insert(id){out.push(id);}};
    while let Some(old)=pending.pop() {
        if !seen.insert(old) {continue;}
        if seen.len()>1_000_000 {return None;}
        let Some(value)=file.get(old) else {continue;};
        match value.ty() {
            "Material"=>material(&mut material_ids,&mut out,old),
            "Object"=>{
                material(&mut material_ids,&mut out,0);
                pending.extend(value.pointers("mat").filter(|&id|id!=0));
                if let Some(data)=value.follow("data") {
                    pending.extend(data.pointers("mat").filter(|&id|id!=0));
                }
                for modifier in value.list("modifiers") {
                    push(&mut pending,modifier.ptr("node_group"));
                }
            }
            "Collection"=>{
                for object in value.list("gobject") {push(&mut pending,object.ptr("ob"));}
                for child in value.list("children") {push(&mut pending,child.ptr("collection"));}
            }
            "bNodeTree"=>{
                let tree=NodeTree::from_value(value);
                if tree.tree_type!=3 {continue;}
                for socket in interface_inputs(value) {
                    if let Some(default)=socket.follow("socket_data")
                        && matches!(default.ty(),"bNodeSocketValueMaterial"|"bNodeSocketValueObject"|"bNodeSocketValueCollection")
                    {
                        push(&mut pending,default.ptr("value"));
                    } else {continue;}
                    if old==root && let Some(overrides)=overrides {
                        let (prop,attr,unsupported)=overrides.socket(socket.string("identifier"));
                        if let Some(prop)=prop && attr.is_none()&&!unsupported&&prop.int("type")==7 {
                            push(&mut pending,prop.ptr("data.pointer"));
                        }
                    }
                }
                for node in &tree.nodes {
                    if node.idname=="GeometryNodeGroup" {push(&mut pending,node.id);}
                    if matches!(node.idname.as_str(),"GeometryNodeMeshCube"|"GeometryNodeMeshGrid"|
                        "GeometryNodeMeshIcoSphere"|"GeometryNodeMeshUVSphere"|"GeometryNodeMeshCone"|
                        "GeometryNodeMeshCylinder"|"GeometryNodeMeshCircle"|"GeometryNodeBoundBox") {
                        material(&mut material_ids,&mut out,0);
                    }
                    for socket in &node.inputs {
                        match socket.default {
                            SocketValue::Material(id)|SocketValue::Object(id)|SocketValue::Collection(id)=>push(&mut pending,id),
                            _=>{}
                        }
                    }
                }
            }
            _=>{}
        }
    }
    Some(out)
}

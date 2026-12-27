//! Blender 5.3 `MOD_datatransfer.cc` live evaluator (`DataTransferModifierData`).
//!
//! Transfers vertex-group weights, face-corner UV layers, face-corner custom
//! split normals, polygon smooth/sharp flags, and polygon material indices
//! from a source mesh object using Blender's spatial remapping, coordinate
//! transforms, distance cutoffs, vertex-group masking, and mix modes.

use super::charge;
use crate::dom::geom::{PointHit, RayHit, TriBvh};

#[path = "data_transfer/nearest.rs"]
mod nearest;
#[path = "data_transfer/uv_islands.rs"]
mod uv_islands;
use ba_blend::{
    Blend, Value,
    mesh::{CustomNormals, Float2Attribute, Mesh, MeshDomain},
    scene::{Object, ObjectType},
};
use glam::{Mat3, Mat4, Vec2, Vec3};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

// DataTransferModifierFlag (DNA_modifier_types.h)
const MOD_DATATRANSFER_OBSRC_TRANSFORM: i64 = 1 << 0;
const MOD_DATATRANSFER_MAP_MAXDIST: i64 = 1 << 1;
const MOD_DATATRANSFER_INVERT_VGROUP: i64 = 1 << 2;
const MOD_DATATRANSFER_UI_MASK: i64 = (1 << 28) | (1 << 29) | (1 << 30) | (1i64 << 31);
const KNOWN_FLAGS_MASK: i64 = MOD_DATATRANSFER_OBSRC_TRANSFORM
    | MOD_DATATRANSFER_MAP_MAXDIST
    | MOD_DATATRANSFER_INVERT_VGROUP
    | MOD_DATATRANSFER_UI_MASK;

// eDTType (DNA_modifier_enums.h)
const DT_TYPE_MDEFORMVERT: u32 = 1 << 0;
const DT_TYPE_SKIN: u32 = 1 << 2;
const DT_TYPE_BWEIGHT_VERT: u32 = 1 << 3;
const DT_TYPE_SHARP_EDGE: u32 = 1 << 8;
const DT_TYPE_SEAM: u32 = 1 << 9;
const DT_TYPE_CREASE: u32 = 1 << 10;
const DT_TYPE_BWEIGHT_EDGE: u32 = 1 << 11;
const DT_TYPE_FREESTYLE_EDGE: u32 = 1 << 12;
const DT_TYPE_MPROPCOL_VERT: u32 = 1 << 16;
const DT_TYPE_LNOR: u32 = 1 << 17;
const DT_TYPE_FREESTYLE_FACE: u32 = 1 << 26;
const DT_TYPE_MLOOPCOL_VERT: u32 = 1 << 27;
const DT_TYPE_MPROPCOL_LOOP: u32 = 1 << 28;
const DT_TYPE_MLOOPCOL_LOOP: u32 = 1 << 29;
const DT_TYPES_VERT_LAYERS: u32 =
    DT_TYPE_SKIN | DT_TYPE_BWEIGHT_VERT | DT_TYPE_MPROPCOL_VERT | DT_TYPE_MLOOPCOL_VERT;
const DT_TYPES_EDGE_LAYERS: u32 = DT_TYPE_SHARP_EDGE | DT_TYPE_SEAM | DT_TYPE_CREASE
    | DT_TYPE_BWEIGHT_EDGE | DT_TYPE_FREESTYLE_EDGE;
const DT_TYPES_CORNER_COLORS: u32 = DT_TYPE_MPROPCOL_LOOP | DT_TYPE_MLOOPCOL_LOOP;
const DT_TYPE_UV: u32 = 1 << 24;
const DT_TYPE_SHARP_FACE: u32 = 1 << 25;
const DT_TYPE_MPOLY: u32 = 1 << 30;
const SUPPORTED_DT_TYPES: u32 = DT_TYPE_MDEFORMVERT | DT_TYPE_LNOR | DT_TYPE_UV | DT_TYPE_SHARP_FACE
    | DT_TYPE_MPOLY | DT_TYPES_VERT_LAYERS | DT_TYPES_EDGE_LAYERS | DT_TYPES_CORNER_COLORS
    | DT_TYPE_FREESTYLE_FACE;

// eDTMultilayerIndex
const DT_MULTILAYER_INDEX_MDEFORMVERT: usize = 0;
const DT_MULTILAYER_INDEX_VCOL_LOOP: usize = 2;
const DT_MULTILAYER_INDEX_UV: usize = 3;
const DT_MULTILAYER_INDEX_VCOL_VERT: usize = 4;

const MREMAP_MODE_EDGE_VERT_NEAREST: i64 = (1 << 25) | (1 << 4) | (1 << 8);
const MREMAP_MODE_EDGE_NEAREST: i64 = (1 << 25) | (1 << 5) | (1 << 8);
const MREMAP_MODE_EDGE_POLY_NEAREST: i64 = (1 << 25) | (1 << 7) | (1 << 8);
const MREMAP_MODE_EDGE_EDGEINTERP_VNORPROJ: i64 = (1 << 25) | (1 << 4) | (1 << 9) | (1 << 10);

// eDTLayersSrc / eDTLayersDst
const DT_LAYERS_ACTIVE_SRC: i32 = -1;
const DT_LAYERS_ALL_SRC: i32 = -2;
const DT_LAYERS_VGROUP_SRC_BONE_SELECT: i32 = -((1 << 8) | 1); // -257
const DT_LAYERS_VGROUP_SRC_BONE_DEFORM: i32 = -((1 << 8) | 2); // -258

const DT_LAYERS_ACTIVE_DST: i32 = -1;
const DT_LAYERS_NAME_DST: i32 = -2;
const DT_LAYERS_INDEX_DST: i32 = -3;

// eMRemapMode (DNA_modifier_enums.h)
const MREMAP_MODE_TOPOLOGY: i64 = (1 << 24) | (1 << 25) | (1 << 26) | (1 << 27); // 0x0F00_0000

const MREMAP_MODE_VERT_NEAREST: i64 = (1 << 24) | (1 << 4) | (1 << 8); // 0x0100_0110
const MREMAP_MODE_VERT_EDGE_NEAREST: i64 = (1 << 24) | (1 << 5) | (1 << 8); // 0x0100_0120
const MREMAP_MODE_VERT_EDGEINTERP_NEAREST: i64 = (1 << 24) | (1 << 5) | (1 << 8) | (1 << 10); // 0x0100_0520
const MREMAP_MODE_VERT_FACE_NEAREST: i64 = (1 << 24) | (1 << 7) | (1 << 8); // 0x0100_0180
const MREMAP_MODE_VERT_POLYINTERP_NEAREST: i64 = (1 << 24) | (1 << 7) | (1 << 8) | (1 << 10); // 0x0100_0580
const MREMAP_MODE_VERT_POLYINTERP_VNORPROJ: i64 = (1 << 24) | (1 << 7) | (1 << 9) | (1 << 10); // 0x0100_0680

const MREMAP_MODE_LOOP_NEAREST_LOOPNOR: i64 =
    (1 << 26) | (1 << 6) | (1 << 4) | (1 << 8) | (1 << 11); // 0x0400_0950
const MREMAP_MODE_LOOP_NEAREST_POLYNOR: i64 =
    (1 << 26) | (1 << 7) | (1 << 4) | (1 << 8) | (1 << 11); // 0x0400_0990
const MREMAP_MODE_LOOP_POLY_NEAREST: i64 = (1 << 26) | (1 << 7) | (1 << 8); // 0x0400_0180
const MREMAP_MODE_LOOP_POLYINTERP_NEAREST: i64 = (1 << 26) | (1 << 7) | (1 << 8) | (1 << 10); // 0x0400_0580
const MREMAP_MODE_LOOP_POLYINTERP_LNORPROJ: i64 = (1 << 26) | (1 << 7) | (1 << 9) | (1 << 10); // 0x0400_0680

const MREMAP_MODE_POLY_NEAREST: i64 = (1 << 27) | (1 << 7) | (1 << 8); // 0x0800_0180
const MREMAP_MODE_POLY_NOR: i64 = (1 << 27) | (1 << 7) | (1 << 11); // 0x0800_0880
const MREMAP_MODE_POLY_POLYINTERP_PNORPROJ: i64 = (1 << 27) | (1 << 7) | (1 << 9) | (1 << 10); // 0x0800_0680

// eCDTMixMode (DNA_modifier_enums.h)
const CDT_MIX_NOMIX: i64 = -1;
const CDT_MIX_TRANSFER: i64 = 0;
const CDT_MIX_REPLACE_ABOVE_THRESHOLD: i64 = 1;
const CDT_MIX_REPLACE_BELOW_THRESHOLD: i64 = 2;
const CDT_MIX_MIX: i64 = 16;
const CDT_MIX_ADD: i64 = 17;
const CDT_MIX_SUB: i64 = 18;
const CDT_MIX_MUL: i64 = 19;

const BONE_SELECTED: i32 = 1 << 0;
const BONE_NO_DEFORM: i32 = 1 << 12;
const POSE_SELECTED: i64 = 1 << 6;

#[derive(Clone, Debug)]
struct Settings {
    source_old: u64,
    data_types: u32,
    vmap_mode: i64,
    emap_mode: i64,
    lmap_mode: i64,
    pmap_mode: i64,
    max_distance: Option<f64>,
    ray_radius: f32,
    islands_precision: f32,
    layers_select_src: [i32; 5],
    layers_select_dst: [i32; 5],
    mix_mode: i64,
    mix_factor: f32,
    defgrp_name: String,
    use_object_transform: bool,
    invert_vgroup: bool,
    create_layers: bool,
}

fn decode(raw: Value<'_>) -> Option<Settings> {
    if raw.ty() != "DataTransferModifierData" {
        return None;
    }
    let data_types = raw.int("data_types") as i32 as u32;
    if data_types & !SUPPORTED_DT_TYPES != 0 {
        return None;
    }
    let flags_u32 = raw.int("flags") as i32 as u32;
    if i64::from(flags_u32) & !KNOWN_FLAGS_MASK != 0 {
        return None;
    }
    let map_max_distance = raw.float("map_max_distance");
    let map_ray_radius = raw.float("map_ray_radius");
    let islands_precision = raw.float("islands_precision");
    let mix_factor = raw.float("mix_factor");
    if !map_max_distance.is_finite()
        || !map_ray_radius.is_finite()
        || !islands_precision.is_finite()
        || !mix_factor.is_finite()
    {
        return None;
    }
    let use_max_distance = i64::from(flags_u32) & MOD_DATATRANSFER_MAP_MAXDIST != 0;
    if use_max_distance && map_max_distance < 0.0 {
        return None;
    }
    let mix_mode = raw.int("mix_mode");
    if !matches!(
        mix_mode,
        CDT_MIX_NOMIX
            | CDT_MIX_TRANSFER
            | CDT_MIX_REPLACE_ABOVE_THRESHOLD
            | CDT_MIX_REPLACE_BELOW_THRESHOLD
            | CDT_MIX_MIX
            | CDT_MIX_ADD
            | CDT_MIX_SUB
            | CDT_MIX_MUL
    ) {
        return None;
    }
    let read_arr5 = |name: &str, default: i32| -> [i32; 5] {
        let mut arr = [default; 5];
        if let Some(f) = raw.field(name) {
            for (slot, dst) in arr.iter_mut().enumerate() {
                if let Some(elem) = f.at(slot) {
                    *dst = elem.int("") as i32;
                }
            }
        }
        arr
    };
    let vmap_mode = raw.int("vmap_mode");
    let emap_mode = raw.int("emap_mode");
    let lmap_mode = raw.int("lmap_mode");
    let pmap_mode = raw.int("pmap_mode");
    if data_types & DT_TYPES_EDGE_LAYERS != 0 && edge_mapping(emap_mode).is_none() {
        return None;
    }
    if data_types & (DT_TYPE_MDEFORMVERT | DT_TYPES_VERT_LAYERS) != 0
        && !matches!(
            vmap_mode,
            MREMAP_MODE_TOPOLOGY
                | MREMAP_MODE_VERT_NEAREST
                | MREMAP_MODE_VERT_EDGE_NEAREST
                | MREMAP_MODE_VERT_EDGEINTERP_NEAREST
                | MREMAP_MODE_VERT_FACE_NEAREST
                | MREMAP_MODE_VERT_POLYINTERP_NEAREST
                | MREMAP_MODE_VERT_POLYINTERP_VNORPROJ
        )
    {
        return None;
    }
    if data_types & (DT_TYPE_UV | DT_TYPE_LNOR | DT_TYPES_CORNER_COLORS) != 0
        && !matches!(
            lmap_mode,
            MREMAP_MODE_TOPOLOGY
                | MREMAP_MODE_LOOP_NEAREST_LOOPNOR
                | MREMAP_MODE_LOOP_NEAREST_POLYNOR
                | MREMAP_MODE_LOOP_POLY_NEAREST
                | MREMAP_MODE_LOOP_POLYINTERP_NEAREST
                | MREMAP_MODE_LOOP_POLYINTERP_LNORPROJ
        )
    {
        return None;
    }
    if data_types & (DT_TYPE_SHARP_FACE | DT_TYPE_MPOLY | DT_TYPE_FREESTYLE_FACE) != 0
        && !matches!(
            pmap_mode,
            MREMAP_MODE_TOPOLOGY
                | MREMAP_MODE_POLY_NEAREST
                | MREMAP_MODE_POLY_NOR
                | MREMAP_MODE_POLY_POLYINTERP_PNORPROJ
        )
    {
        return None;
    }
    Some(Settings {
        source_old: raw.ptr("ob_source"),
        data_types,
        vmap_mode,
        emap_mode,
        lmap_mode,
        pmap_mode,
        max_distance: use_max_distance.then(|| f64::from(map_max_distance)),
        ray_radius: map_ray_radius,
        islands_precision,
        layers_select_src: read_arr5("layers_select_src", DT_LAYERS_ALL_SRC),
        layers_select_dst: read_arr5("layers_select_dst", DT_LAYERS_NAME_DST),
        mix_mode,
        mix_factor: mix_factor.clamp(0.0, 1.0),
        defgrp_name: raw.string("defgrp_name").to_owned(),
        use_object_transform: i64::from(flags_u32) & MOD_DATATRANSFER_OBSRC_TRANSFORM != 0,
        invert_vgroup: i64::from(flags_u32) & MOD_DATATRANSFER_INVERT_VGROUP != 0,
        // MOD_datatransfer never creates destination layers.
        create_layers: false,
    })
}

fn edge_mapping(mode: i64) -> Option<&'static str> {
    Some(match mode {
        MREMAP_MODE_TOPOLOGY => "TOPOLOGY",
        MREMAP_MODE_EDGE_VERT_NEAREST => "VERT_NEAREST",
        MREMAP_MODE_EDGE_NEAREST => "NEAREST",
        MREMAP_MODE_EDGE_POLY_NEAREST => "POLY_NEAREST",
        MREMAP_MODE_EDGE_EDGEINTERP_VNORPROJ => "EDGEINTERP_VNORPROJ",
        _ => return None,
    })
}

/// SpaceTransform matching Blender's `BLI_SPACE_TRANSFORM_SETUP(&data, ob_dst, ob_src)`.
#[derive(Clone, Copy)]
struct SpaceXform {
    enabled: bool,
    local2target: Mat4,
    dir2target: Mat3,
    normal2local: Mat3,
}

impl SpaceXform {
    fn identity() -> Self {
        Self {
            enabled: false,
            local2target: Mat4::IDENTITY,
            dir2target: Mat3::IDENTITY,
            normal2local: Mat3::IDENTITY,
        }
    }

    fn from_worlds(owner_world: Mat4, target_world: Mat4) -> Option<Self> {
        if !owner_world.is_finite() || !target_world.is_finite() {
            return None;
        }
        // Blender's matrix inverse stores zeros on failure, and SpaceTransform
        // still applies that result instead of rejecting the transfer.
        let inverse = if target_world.determinant() == 0.0 { Mat4::ZERO } else { target_world.inverse() };
        Self::from_local_to_src(inverse * owner_world)
    }

    fn from_local_to_src(local2target: Mat4) -> Option<Self> {
        if !local2target.is_finite() {
            return None;
        }
        let dir2target = Mat3::from_mat4(local2target);
        // BLI_space_transform_invert_normal multiplies by (Mat3(local2target))^T,
        // which equals ((Mat3(target2local))^-1)^T (exact covector transform).
        let normal2local = dir2target.transpose();
        Some(Self {
            enabled: true,
            local2target,
            dir2target,
            normal2local,
        })
    }

    #[inline]
    fn point_to_src(&self, p: [f32; 3]) -> [f64; 3] {
        let v = if self.enabled {
            self.local2target.transform_point3(Vec3::from(p))
        } else {
            Vec3::from(p)
        };
        [f64::from(v.x), f64::from(v.y), f64::from(v.z)]
    }

    #[inline]
    fn dir_to_src(&self, n: [f32; 3]) -> [f64; 3] {
        let v = if self.enabled {
            let v = self.dir2target * Vec3::from(n);
            let length_squared = v.length_squared();
            if length_squared > 1.0e-35 { v * length_squared.sqrt().recip() } else { Vec3::ZERO }
        } else {
            Vec3::from(n)
        };
        v.to_array().map(f64::from)
    }

    #[inline]
    fn normal_to_dst(&self, n_src: Vec3) -> Vec3 {
        if self.enabled {
            (self.normal2local * n_src).normalize_or_zero()
        } else {
            n_src.normalize_or_zero()
        }
    }
}

fn validate_mesh(m: &Mesh) -> bool {
    if m.positions.iter().flatten().any(|x| !x.is_finite()) {
        return false;
    }
    if m.face_offsets.is_empty() {
        if !m.corner_verts.is_empty() {
            return false;
        }
    } else {
        if m.face_offsets[0] != 0 {
            return false;
        }
        let Some(&last) = m.face_offsets.last() else {
            return false;
        };
        if last < 0 || last as usize != m.corner_verts.len() {
            return false;
        }
        for w in m.face_offsets.windows(2) {
            if w[0] < 0 || w[1] < w[0] || (w[1] - w[0]) < 3 {
                return false;
            }
        }
    }
    let nverts = m.positions.len();
    if m.corner_verts.iter().any(|&v| v < 0 || v as usize >= nverts) {
        return false;
    }
    if m.edges
        .iter()
        .any(|&[a, b]| a < 0 || b < 0 || a as usize >= nverts || b as usize >= nverts)
    {
        return false;
    }
    true
}

/// Remapped source elements for one destination element.
/// Inline storage avoids allocations for interpolation on triangles and quads.
#[derive(Clone)]
enum RemapEntry {
    None,
    One(usize),
    Two([usize; 2], [f32; 2]),
    Three([usize; 3], [f32; 3]),
    Four([usize; 4], [f32; 4]),
    Many(Box<(Vec<usize>, Vec<f32>)>),
}

impl RemapEntry {
    fn as_slices(&self) -> (&[usize], &[f32]) {
        const ONE_W: [f32; 1] = [1.0];
        match self {
            Self::None => (&[], &[]),
            Self::One(idx) => (std::slice::from_ref(idx), &ONE_W),
            Self::Two(idx, w) => (idx, w),
            Self::Three(idx, w) => (idx, w),
            Self::Four(idx, w) => (idx, w),
            Self::Many(pair) => (&pair.0, &pair.1),
        }
    }
}

#[derive(Clone, Copy)]
struct SrcTri {
    verts: [usize; 3],
    corners: [usize; 3],
    face: usize,
}

struct SrcSurface {
    positions_f64: std::sync::Arc<[[f64; 3]]>,
    tris: Vec<SrcTri>,
    bvh: TriBvh,
    near: std::cell::OnceCell<nearest::NearestTree>,
}

impl SrcSurface {
    fn build(mesh: &Mesh) -> Option<Self> {
        let positions_f64: std::sync::Arc<[[f64; 3]]> = mesh
            .positions
            .iter()
            .map(|&p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])])
            .collect();
        let mut tris = Vec::new();
        let mut tri_indices = Vec::new();
        let mut local = Vec::new();
        let mut exact = true;
        for face in 0..mesh.face_count() {
            let start = mesh.face_offsets[face] as usize;
            let end = mesh.face_offsets[face + 1] as usize;
            let verts = &mesh.corner_verts[start..end];
            local.clear();
            let mut done = false;
            if exact {
                if super::super::geometry::corner_tris::corner_tris(
                    verts.len(),
                    |i| mesh.positions[verts[i] as usize],
                    &mut local,
                ) {
                    done = true;
                } else {
                    exact = false;
                }
            }
            if !done {
                crate::triangulate::triangles(
                    verts.len(),
                    |i| mesh.positions[verts[i] as usize],
                    &mut local,
                )
                .ok()?;
            }
            for t in &local {
                let v0 = verts[t[0]] as usize;
                let v1 = verts[t[1]] as usize;
                let v2 = verts[t[2]] as usize;
                if v0 == v1 || v1 == v2 || v0 == v2 {
                    continue;
                }
                tris.push(SrcTri {
                    verts: [v0, v1, v2],
                    corners: [start + t[0], start + t[1], start + t[2]],
                    face,
                });
                tri_indices.push([v0 as u32, v1 as u32, v2 as u32]);
            }
        }
        let bvh = TriBvh::build(&positions_f64, &tri_indices);
        Some(Self {
            positions_f64,
            tris,
            bvh,
            near: Default::default(),
        })
    }

    fn subset(&self, tris: Vec<SrcTri>) -> Self {
        let indices: Vec<_> = tris.iter().map(|t| t.verts.map(|i| i as u32)).collect();
        let bvh = TriBvh::build(&self.positions_f64, &indices);
        Self { positions_f64: self.positions_f64.clone(), tris, bvh, near: Default::default() }
    }

    fn closest(&self, p: [f64; 3], max_dist: Option<f64>) -> Option<(SrcTri, PointHit)> {
        self.closest_next(p, max_dist, &mut None)
    }

    /// `previous` is Blender's reused `BVHTreeNearest`, which decides ties between
    /// consecutive vertex and face queries.
    fn closest_next(
        &self, p: [f64; 3], max_dist: Option<f64>, previous: &mut nearest::Previous,
    ) -> Option<(SrcTri, PointHit)> {
        let near = self.near.get_or_init(|| nearest::NearestTree::build(self.tris.iter()
            .map(|t| t.verts.map(|v| self.positions_f64[v].map(|c| c as f32))).collect()));
        let max_dist_sq = max_dist.map_or(f32::INFINITY, |d| (d as f32) * (d as f32));
        let (triangle, point, distance) = near.nearest(p.map(|c| c as f32), max_dist_sq, previous)?;
        let tri = *self.tris.get(triangle as usize)?;
        Some((tri, PointHit { point: point.map(f64::from), distance: f64::from(distance), triangle }))
    }

    /// Bidirectional raycast (`+dir` and `-dir`) matching `mesh_remap_bvhtree_query_raycast`.
    fn raycast_bidir(
        &self,
        origin: [f64; 3],
        dir: [f64; 3],
        max_dist: Option<f64>,
        radius: f32,
    ) -> Option<(SrcTri, RayHit)> {
        let len_sq = dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2];
        if !len_sq.is_finite() || len_sq <= 1e-24 {
            return None;
        }
        let inv_len = 1.0 / len_sq.sqrt();
        let unit = [dir[0] * inv_len, dir[1] * inv_len, dir[2] * inv_len];
        let limit = max_dist.unwrap_or(f64::INFINITY);
        let cast = |direction, bound| if radius > 0.0 {
            self.bvh.raycast_sphere(origin, direction, f64::from(radius), bound)
        } else {
            self.bvh.raycast(origin, direction, bound)
        };
        let pos_hit = cast(unit, limit);
        let neg_limit = pos_hit.map_or(limit, |h| h.t);
        let neg_hit = cast(unit.map(|n| -n), neg_limit);
        let chosen = match (pos_hit, neg_hit) {
            (Some(p), Some(n)) => {
                if n.t < p.t {
                    n
                } else {
                    p
                }
            }
            (Some(p), None) => p,
            (None, Some(n)) => n,
            (None, None) => return None,
        };
        if chosen.t > limit {
            return None;
        }
        let tri = *self.tris.get(chosen.triangle as usize)?;
        Some((tri, chosen))
    }

    fn approximate_ray(&self, origin: [f64; 3], dir: [f64; 3], max_dist: Option<f64>, radius: f32)
        -> Option<(SrcTri, RayHit, f32)>
    {
        let weights: &[f32] = if radius > 0.0 { &[1.0, 0.2, 0.04] } else { &[1.0] };
        weights.iter().find_map(|&weight| {
            self.raycast_bidir(origin, dir, max_dist, radius / weight).map(|(tri, hit)| (tri, hit, weight))
        })
    }

    fn interpolate(&self, mesh: &Mesh, tri: SrcTri, p: [f64; 3], use_corners: bool) -> RemapEntry {
        let start = mesh.face_offsets[tri.face] as usize;
        let end = mesh.face_offsets[tri.face + 1] as usize;
        let verts = &mesh.corner_verts[start..end];
        let index = |i: usize| if use_corners { start + i } else { verts[i] as usize };
        if verts.len() == 3 {
            let weights = clamped_barycentric(p, self.positions_f64[tri.verts[0]],
                self.positions_f64[tri.verts[1]], self.positions_f64[tri.verts[2]]);
            return RemapEntry::Three(if use_corners { tri.corners } else { tri.verts }, weights);
        }

        let p = Vec3::from_array(p.map(|v| v as f32));
        let point = |i: usize| Vec3::from(mesh.positions[verts[i] as usize]);
        let eps = 16.0 * f32::EPSILON * (0..verts.len())
            .map(|i| (point(i) - p).abs().max_element()).fold(0.0f32, f32::max);
        let half_tan = |a: Vec3, b: Vec3| {
            let cross = a.cross(b).length();
            if cross == 0.0 { return 0.0; }
            let w = (a.length() * b.length() - a.dot(b)) / cross;
            if w.is_finite() { w } else { 0.0 }
        };
        let mut quad = [0.0; 4];
        let mut ngon = if verts.len() > 4 { vec![0.0; verts.len()] } else { Vec::new() };
        let weights: &mut [f32] = if verts.len() == 4 { &mut quad } else { &mut ngon };
        let mut i = verts.len() - 1;
        let mut a = point(i) - p;
        let mut prev = half_tan(point(i - 1) - p, a);
        let mut sum = 0.0;
        for j in 0..verts.len() {
            let b = point(j) - p;
            let edge = b - a;
            let distance = a.length();
            if distance <= eps { return RemapEntry::One(index(i)); }
            let t = if edge.length_squared() == 0.0 { 0.0 } else {
                (-a.dot(edge) / edge.length_squared()).clamp(0.0, 1.0)
            };
            if (a + edge * t).length_squared() <= eps * eps {
                return RemapEntry::Two([index(i), index(j)], [1.0 - t, t]);
            }
            let next = half_tan(a, b);
            weights[i] = (prev + next) / distance;
            sum += weights[i];
            (i, a, prev) = (j, b, next);
        }
        if sum != 0.0 {
            for w in weights { *w /= sum; }
        }
        if verts.len() == 4 {
            RemapEntry::Four(std::array::from_fn(index), quad)
        } else {
            RemapEntry::Many(Box::new(((0..verts.len()).map(index).collect(), ngon)))
        }
    }
}

/// Exact clamped barycentric coordinates `(w0, w1, w2)` in `[0, 1]` with `w0 + w1 + w2 == 1`.
fn clamped_barycentric(p: [f64; 3], a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> [f32; 3] {
    let sub3 = |u: [f64; 3], v: [f64; 3]| [u[0] - v[0], u[1] - v[1], u[2] - v[2]];
    let dot3 = |u: [f64; 3], v: [f64; 3]| u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
    let cross3 = |u: [f64; 3], v: [f64; 3]| {
        [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ]
    };

    let ab = sub3(b, a);
    let ac = sub3(c, a);
    let ap = sub3(p, a);
    let n = cross3(ab, ac);
    let nn = dot3(n, n);
    let wide = nn > 1e-12 * dot3(ab, ab) * dot3(ac, ac);

    if wide {
        let d1 = dot3(ab, ap);
        let d2 = dot3(ac, ap);
        if d1 <= 0.0 && d2 <= 0.0 {
            return [1.0, 0.0, 0.0];
        }
        let bp = sub3(p, b);
        let d3 = dot3(ab, bp);
        let d4 = dot3(ac, bp);
        if d3 >= 0.0 && d4 <= d3 {
            return [0.0, 1.0, 0.0];
        }
        let cp = sub3(p, c);
        let d5 = dot3(ab, cp);
        let d6 = dot3(ac, cp);
        if d6 >= 0.0 && d5 <= d6 {
            return [0.0, 0.0, 1.0];
        }
        let vc = d1 * d4 - d3 * d2;
        if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 && (d1 - d3) > 0.0 {
            let v = (d1 / (d1 - d3)).clamp(0.0, 1.0) as f32;
            return [1.0 - v, v, 0.0];
        }
        let vb = d5 * d2 - d1 * d6;
        if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 && (d2 - d6) > 0.0 {
            let w = (d2 / (d2 - d6)).clamp(0.0, 1.0) as f32;
            return [1.0 - w, 0.0, w];
        }
        let va = d3 * d6 - d5 * d4;
        let edge_bc = (d4 - d3) + (d5 - d6);
        if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 && edge_bc > 0.0 {
            let w = ((d4 - d3) / edge_bc).clamp(0.0, 1.0) as f32;
            return [0.0, 1.0 - w, w];
        }
        let denom = va + vb + vc;
        if denom > 0.0 && denom.is_finite() {
            let mut v = (vb / denom).clamp(0.0, 1.0);
            let mut w = (vc / denom).clamp(0.0, 1.0);
            if v + w > 1.0 {
                let s = v + w;
                v /= s;
                w /= s;
            }
            let u = (1.0 - v - w).clamp(0.0, 1.0);
            return [u as f32, v as f32, w as f32];
        }
    }

    // Thin or collinear triangle fallback: project onto the closest edge.
    let seg_proj = |s: [f64; 3], e: [f64; 3]| -> (f64, f64) {
        let se = sub3(e, s);
        let l2 = dot3(se, se);
        let t = if l2 > 0.0 {
            (dot3(sub3(p, s), se) / l2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let q = [s[0] + se[0] * t, s[1] + se[1] * t, s[2] + se[2] * t];
        let dq = sub3(p, q);
        (dot3(dq, dq), t)
    };
    let (dab, tab) = seg_proj(a, b);
    let (dbc, tbc) = seg_proj(b, c);
    let (dca, tca) = seg_proj(c, a);
    if dab <= dbc && dab <= dca {
        let t = tab as f32;
        [1.0 - t, t, 0.0]
    } else if dbc <= dca {
        let t = tbc as f32;
        [0.0, 1.0 - t, t]
    } else {
        let t = tca as f32;
        [t, 0.0, 1.0 - t]
    }
}

// Fast AABB BVH over 3D points for O(log V) nearest-vertex lookups.
const POINT_LEAF: usize = 8;

#[derive(Clone, Copy)]
struct BoxNode {
    min: [f64; 3],
    max: [f64; 3],
    first: u32,
    second: u32,
    leaf: bool,
}

struct PointBvh {
    order: Vec<usize>,
    pts: Vec<[f64; 3]>,
    nodes: Vec<BoxNode>,
}

impl PointBvh {
    fn build(positions: &[[f32; 3]]) -> Self { Self::from_points(positions.iter().copied()) }

    fn from_points(positions: impl Iterator<Item = [f32; 3]>) -> Self {
        let pts: Vec<[f64; 3]> = positions.map(|p| p.map(f64::from)).collect();
        let mut order: Vec<usize> = (0..pts.len()).collect();
        let mut nodes = Vec::new();
        if !pts.is_empty() {
            Self::split_node(&mut nodes, &mut order, 0, pts.len(), &pts);
        }
        Self { order, pts, nodes }
    }

    fn split_node(
        nodes: &mut Vec<BoxNode>,
        order: &mut [usize],
        start: usize,
        end: usize,
        pts: &[[f64; 3]],
    ) -> u32 {
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        for &idx in &order[start..end] {
            let p = pts[idx];
            for k in 0..3 {
                min[k] = min[k].min(p[k]);
                max[k] = max[k].max(p[k]);
            }
        }
        let slot = nodes.len() as u32;
        nodes.push(BoxNode {
            min,
            max,
            first: start as u32,
            second: end as u32,
            leaf: true,
        });
        if end - start > POINT_LEAF {
            let ext = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
            let axis = if ext[0] >= ext[1] && ext[0] >= ext[2] {
                0
            } else if ext[1] >= ext[2] {
                1
            } else {
                2
            };
            let mid = start + (end - start) / 2;
            order[start..end].select_nth_unstable_by(mid - start, |&a, &b| {
                pts[a][axis]
                    .total_cmp(&pts[b][axis])
                    .then_with(|| a.cmp(&b))
            });
            let left = Self::split_node(nodes, order, start, mid, pts);
            let right = Self::split_node(nodes, order, mid, end, pts);
            nodes[slot as usize].first = left;
            nodes[slot as usize].second = right;
            nodes[slot as usize].leaf = false;
        }
        slot
    }

    fn nearest(&self, query: [f64; 3], max_dist: Option<f64>) -> Option<(usize, f64)> {
        let root = self.nodes.first()?;
        let mut best_d2 = max_dist.map_or(f64::INFINITY, |d| d * d);
        let mut best_idx = usize::MAX;
        let root_d2 = aabb_dist2(query, root.min, root.max);
        if root_d2 > best_d2 {
            return None;
        }
        let mut stack = vec![(0u32, root_d2)];
        while let Some((node_idx, bound_d2)) = stack.pop() {
            if bound_d2 > best_d2 {
                continue;
            }
            let node = &self.nodes[node_idx as usize];
            if node.leaf {
                for &v_idx in &self.order[node.first as usize..node.second as usize] {
                    let p = self.pts[v_idx];
                    let dx = query[0] - p[0];
                    let dy = query[1] - p[1];
                    let dz = query[2] - p[2];
                    let d2 = dx * dx + dy * dy + dz * dz;
                    if d2 < best_d2 || (d2 == best_d2 && v_idx < best_idx) {
                        best_d2 = d2;
                        best_idx = v_idx;
                    }
                }
            } else {
                let c0 = node.first;
                let c1 = node.second;
                let d0 = aabb_dist2(query, self.nodes[c0 as usize].min, self.nodes[c0 as usize].max);
                let d1 = aabb_dist2(query, self.nodes[c1 as usize].min, self.nodes[c1 as usize].max);
                if d0 <= d1 {
                    if d1 <= best_d2 {
                        stack.push((c1, d1));
                    }
                    if d0 <= best_d2 {
                        stack.push((c0, d0));
                    }
                } else {
                    if d0 <= best_d2 {
                        stack.push((c0, d0));
                    }
                    if d1 <= best_d2 {
                        stack.push((c1, d1));
                    }
                }
            }
        }
        (best_idx != usize::MAX).then(|| (best_idx, best_d2.sqrt()))
    }
}

struct EdgeBvh {
    edges: Vec<[usize; 2]>,
    pts: Vec<[f64; 3]>,
    order: Vec<usize>,
    nodes: Vec<BoxNode>,
}

impl EdgeBvh {
    fn build(mesh: &Mesh) -> Self {
        let pts: Vec<[f64; 3]> = mesh
            .positions
            .iter()
            .map(|&p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])])
            .collect();
        let edges: Vec<[usize; 2]> = if !mesh.edges.is_empty() {
            mesh.edges
                .iter()
                .map(|&[a, b]| [a as usize, b as usize])
                .collect()
        } else {
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for w in mesh.face_offsets.windows(2) {
                let (s, e) = (w[0] as usize, w[1] as usize);
                for c in s..e {
                    let a = mesh.corner_verts[c] as usize;
                    let b = mesh.corner_verts[if c + 1 == e { s } else { c + 1 }] as usize;
                    let key = (a.min(b), a.max(b));
                    if seen.insert(key) {
                        out.push([a, b]);
                    }
                }
            }
            out
        };
        let mut order: Vec<usize> = (0..edges.len()).collect();
        let mut nodes = Vec::new();
        if !edges.is_empty() {
            Self::split_node(&mut nodes, &mut order, 0, edges.len(), &edges, &pts);
        }
        Self {
            edges,
            pts,
            order,
            nodes,
        }
    }

    fn split_node(
        nodes: &mut Vec<BoxNode>,
        order: &mut [usize],
        start: usize,
        end: usize,
        edges: &[[usize; 2]],
        pts: &[[f64; 3]],
    ) -> u32 {
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        let mut cmin = [f64::INFINITY; 3];
        let mut cmax = [f64::NEG_INFINITY; 3];
        for &eidx in &order[start..end] {
            let [a, b] = edges[eidx];
            let (pa, pb) = (pts[a], pts[b]);
            for k in 0..3 {
                min[k] = min[k].min(pa[k].min(pb[k]));
                max[k] = max[k].max(pa[k].max(pb[k]));
                let mid_k = 0.5 * (pa[k] + pb[k]);
                cmin[k] = cmin[k].min(mid_k);
                cmax[k] = cmax[k].max(mid_k);
            }
        }
        let slot = nodes.len() as u32;
        nodes.push(BoxNode {
            min,
            max,
            first: start as u32,
            second: end as u32,
            leaf: true,
        });
        if end - start > POINT_LEAF {
            let ext = [cmax[0] - cmin[0], cmax[1] - cmin[1], cmax[2] - cmin[2]];
            let axis = if ext[0] >= ext[1] && ext[0] >= ext[2] {
                0
            } else if ext[1] >= ext[2] {
                1
            } else {
                2
            };
            let mid = start + (end - start) / 2;
            order[start..end].select_nth_unstable_by(mid - start, |&a, &b| {
                let ma = 0.5 * (pts[edges[a][0]][axis] + pts[edges[a][1]][axis]);
                let mb = 0.5 * (pts[edges[b][0]][axis] + pts[edges[b][1]][axis]);
                ma.total_cmp(&mb).then_with(|| a.cmp(&b))
            });
            let left = Self::split_node(nodes, order, start, mid, edges, pts);
            let right = Self::split_node(nodes, order, mid, end, edges, pts);
            nodes[slot as usize].first = left;
            nodes[slot as usize].second = right;
            nodes[slot as usize].leaf = false;
        }
        slot
    }

    fn nearest(&self, query: [f64; 3], max_dist: Option<f64>) -> Option<([usize; 2], f32)> {
        self.nearest_index(query, max_dist).map(|(edge, t)| (self.edges[edge], t))
    }

    fn nearest_index(&self, query: [f64; 3], max_dist: Option<f64>) -> Option<(usize, f32)> {
        let root = self.nodes.first()?;
        let mut best_d2 = max_dist.map_or(f64::INFINITY, |d| d * d);
        let mut best_e = usize::MAX;
        let mut best_t = 0.0f64;
        let root_d2 = aabb_dist2(query, root.min, root.max);
        if root_d2 > best_d2 {
            return None;
        }
        let mut stack = vec![(0u32, root_d2)];
        while let Some((node_idx, bound_d2)) = stack.pop() {
            if bound_d2 > best_d2 {
                continue;
            }
            let node = &self.nodes[node_idx as usize];
            if node.leaf {
                for &e_idx in &self.order[node.first as usize..node.second as usize] {
                    let [a, b] = self.edges[e_idx];
                    let (pa, pb) = (self.pts[a], self.pts[b]);
                    let ab = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
                    let l2 = ab[0] * ab[0] + ab[1] * ab[1] + ab[2] * ab[2];
                    let t = if l2 > 0.0 {
                        (((query[0] - pa[0]) * ab[0]
                            + (query[1] - pa[1]) * ab[1]
                            + (query[2] - pa[2]) * ab[2])
                            / l2)
                            .clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let dx = query[0] - (pa[0] + ab[0] * t);
                    let dy = query[1] - (pa[1] + ab[1] * t);
                    let dz = query[2] - (pa[2] + ab[2] * t);
                    let d2 = dx * dx + dy * dy + dz * dz;
                    if d2 < best_d2 || (d2 == best_d2 && e_idx < best_e) {
                        best_d2 = d2;
                        best_e = e_idx;
                        best_t = t;
                    }
                }
            } else {
                let c0 = node.first;
                let c1 = node.second;
                let d0 = aabb_dist2(query, self.nodes[c0 as usize].min, self.nodes[c0 as usize].max);
                let d1 = aabb_dist2(query, self.nodes[c1 as usize].min, self.nodes[c1 as usize].max);
                if d0 <= d1 {
                    if d1 <= best_d2 {
                        stack.push((c1, d1));
                    }
                    if d0 <= best_d2 {
                        stack.push((c0, d0));
                    }
                } else {
                    if d0 <= best_d2 {
                        stack.push((c0, d0));
                    }
                    if d1 <= best_d2 {
                        stack.push((c1, d1));
                    }
                }
            }
        }
        (best_e != usize::MAX).then_some((best_e, best_t as f32))
    }

    fn ray_nearest(&self, origin: Vec3, direction: Vec3, radius: f32, max_dist: f32, stack: &mut Vec<u32>) -> Option<usize> {
        if direction == Vec3::ZERO || self.nodes.is_empty() { return None; }
        let mut best = max_dist;
        let mut hit = None;
        stack.clear();
        stack.push(0);
        while let Some(id) = stack.pop() {
            let node = &self.nodes[id as usize];
            let mut near: f64 = -f64::from(best);
            let mut far: f64 = f64::from(best);
            for i in 0..3 {
                let min = node.min[i] - f64::from(radius) - f64::from(f32::EPSILON);
                let max = node.max[i] + f64::from(radius) + f64::from(f32::EPSILON);
                let p = f64::from(origin[i]);
                let d = f64::from(direction[i]);
                if d == 0.0 {
                    if p < min || p > max { near = f64::INFINITY; break; }
                } else {
                    let (a, b) = ((min - p) / d, (max - p) / d);
                    near = near.max(a.min(b));
                    far = far.min(a.max(b));
                }
            }
            if near > far { continue; }
            if !node.leaf {
                stack.extend([node.second, node.first]);
                continue;
            }
            for &id in &self.order[node.first as usize..node.second as usize] {
                let [a, b] = self.edges[id].map(|vertex| glam::DVec3::from(self.pts[vertex]).as_vec3());
                let v = b - a;
                let off = a - origin;
                let len = v.length_squared();
                let t = if len == 0.0 {
                    off.dot(direction).clamp(-1.0, 1.0)
                } else {
                    let project = v.dot(direction);
                    let den = v.cross(direction).length_squared();
                    if den <= f32::EPSILON.powi(2) * len { continue; }
                    let sv = (off.dot(direction) * project - off.dot(v)) / den;
                    let t = off.dot(direction) + sv * project;
                    let delta = off + sv.clamp(0.0, 1.0) * v - t * direction;
                    if delta.length_squared() > radius * radius { continue; }
                    t
                };
                let d = t.abs();
                let wins_tie = d == best && hit.is_some_and(|(previous_t, previous_id)| {
                    (t < 0.0, id) < (previous_t < 0.0, previous_id)
                });
                if (d < best || wins_tie) && d.is_finite() {
                    best = d;
                    hit = Some((t, id));
                }
            }
        }
        hit.map(|(_, id)| id)
    }
}

#[inline]
fn aabb_dist2(p: [f64; 3], min: [f64; 3], max: [f64; 3]) -> f64 {
    let mut sum = 0.0;
    for k in 0..3 {
        let d = (min[k] - p[k]).max(p[k] - max[k]).max(0.0);
        sum += d * d;
    }
    sum
}

fn corner_angle(dot: f32) -> f32 {
    use std::f32::consts::{FRAC_PI_2, PI};
    let m = 1.0 - (1.0 - dot.abs().min(1.0));
    let angle =
        (1.0 - m).sqrt() * (FRAC_PI_2 + m * (-0.213_300_99 + m * (0.077_980_48 - m * 0.021_640_95)));
    if dot < 0.0 { PI - angle } else { angle }
}

fn compute_vertex_normals(mesh: &Mesh, face_normals: &[[f32; 3]]) -> Vec<[f32; 3]> {
    let mut faces = face_normals;
    let mut corners = None;
    match mesh.custom_normals.as_ref() {
        Some(CustomNormals::Float(MeshDomain::Point, values)) if values.len() == mesh.positions.len() =>
            return values.clone(),
        Some(CustomNormals::Float(MeshDomain::Face, values)) if values.len() == mesh.face_count() =>
            faces = values,
        Some(CustomNormals::Float(MeshDomain::Corner, values)) if values.len() == mesh.corner_verts.len() =>
            corners = Some(std::borrow::Cow::Borrowed(values.as_slice())),
        Some(CustomNormals::Encoded(MeshDomain::Corner, pairs)) if pairs.len() == mesh.corner_verts.len() =>
            corners = fan_normals_ensured(mesh, face_normals, Some(pairs)).map(std::borrow::Cow::Owned),
        _ if mesh.normals.len() == mesh.positions.len() => return mesh.normals.clone(),
        _ => {}
    }
    let mut sums = vec![Vec3::ZERO; mesh.positions.len()];
    let mut used = vec![false; mesh.positions.len()];
    for (face, pair) in mesh.face_offsets.windows(2).enumerate() {
        let start = pair[0] as usize;
        let end = pair[1] as usize;
        let verts = &mesh.corner_verts[start..end];
        let fnor = Vec3::from(faces[face]);
        for (i, &vertex) in verts.iter().enumerate() {
            let idx = vertex as usize;
            let p = Vec3::from(mesh.positions[idx]);
            let prev = Vec3::from(mesh.positions[verts[(i + verts.len() - 1) % verts.len()] as usize]);
            let next = Vec3::from(mesh.positions[verts[(i + 1) % verts.len()] as usize]);
            let d_prev = (prev - p).normalize_or_zero();
            let d_next = (next - p).normalize_or_zero();
            let angle = corner_angle(d_prev.dot(d_next));
            used[idx] = true;
            let normal = corners.as_ref().map_or(fnor, |normals| Vec3::from(normals[start + i]));
            sums[idx] += normal * angle;
        }
    }
    sums.into_iter()
        .zip(used)
        .enumerate()
        .map(|(idx, (sum, is_used))| {
            let n = if is_used {
                sum.normalize_or_zero()
            } else {
                Vec3::from(mesh.positions[idx]).normalize_or_zero()
            };
            n.to_array()
        })
        .collect()
}

// Mesh::face_normals(), unlike face_normals_true(), mixes custom normals
// onto the face domain. Corner fan decoding must still use geometric normals.
fn compute_face_normals(mesh: &Mesh) -> Vec<[f32; 3]> {
    let faces = mesh.face_count();
    let mix = |normal: &dyn Fn(usize) -> [f32; 3]| {
        mesh.face_offsets.windows(2).map(|w| {
            let mut sum = Vec3::ZERO;
            for i in w[0] as usize..w[1] as usize {
                sum += Vec3::from(normal(i));
            }
            sum.normalize_or_zero().to_array()
        }).collect()
    };
    match mesh.custom_normals.as_ref() {
        Some(CustomNormals::Float(MeshDomain::Face, values)) if values.len() == faces => values.clone(),
        Some(CustomNormals::Float(MeshDomain::Point, values)) if values.len() == mesh.positions.len() =>
            mix(&|i| values[mesh.corner_verts[i] as usize]),
        Some(CustomNormals::Float(MeshDomain::Corner, values)) if values.len() == mesh.corner_verts.len() =>
            mix(&|i| values[i]),
        Some(CustomNormals::Encoded(MeshDomain::Corner, _)) => {
            let geom = super::super::geometry::face_normals(mesh, 1);
            compute_corner_normals(mesh, &geom).map_or(geom, |normals| mix(&|i| normals[i]))
        }
        _ => super::super::geometry::face_normals(mesh, 1),
    }
}

/// Resolve accurate face-corner normals for a mesh, respecting custom normals,
/// `sharp_face`, and `sharp_edge` fans.
pub(super) fn compute_corner_normals(mesh: &Mesh, face_normals: &[[f32; 3]]) -> Option<Vec<[f32; 3]>> {
    let corners = mesh.corner_verts.len();
    let faces = mesh.face_count();
    if corners == 0 {
        return Some(Vec::new());
    }
    if let Some(custom) = mesh.custom_normals.as_ref() {
        match custom {
            CustomNormals::Float(MeshDomain::Corner, values) if values.len() == corners => {
                let mut out = Vec::with_capacity(corners);
                for (f, w) in mesh.face_offsets.windows(2).enumerate() {
                    let fallback = Vec3::from(face_normals[f]);
                    for &raw_n in &values[(w[0] as usize)..(w[1] as usize)] {
                        let v = Vec3::from(raw_n).normalize_or_zero();
                        out.push(if v.length_squared() > 0.0 {
                            v.to_array()
                        } else {
                            fallback.to_array()
                        });
                    }
                }
                return Some(out);
            }
            CustomNormals::Float(MeshDomain::Face, values) if values.len() == faces => {
                let mut out = vec![[0.0; 3]; corners];
                for (f, w) in mesh.face_offsets.windows(2).enumerate() {
                    let v = Vec3::from(values[f]).normalize_or_zero();
                    let n = if v.length_squared() > 0.0 {
                        v.to_array()
                    } else {
                        face_normals[f]
                    };
                    out[(w[0] as usize)..(w[1] as usize)].fill(n);
                }
                return Some(out);
            }
            CustomNormals::Float(MeshDomain::Point, values)
                if values.len() == mesh.positions.len() =>
            {
                let mut out = Vec::with_capacity(corners);
                for &v_idx in &mesh.corner_verts {
                    let v = Vec3::from(values[v_idx as usize]).normalize_or_zero();
                    out.push(if v.length_squared() > 0.0 {
                        v.to_array()
                    } else {
                        [0.0, 0.0, 1.0]
                    });
                }
                return Some(out);
            }
            CustomNormals::Encoded(MeshDomain::Corner, pairs) if pairs.len() == corners => {
                if pairs.iter().any(|p| *p != [0, 0]) {
                    return if mesh.corner_edges.len() == corners {
                        mesh.decode_corner_normal_pairs(pairs).ok().flatten()
                    } else {
                        fan_normals_ensured(mesh, face_normals, Some(pairs))
                    };
                }
            }
            CustomNormals::Encoded(_, pairs) if pairs.iter().all(|p| *p == [0, 0]) => {}
            _ => return None,
        }
    }

    let any_flat = (0..faces).any(|f| mesh.sharp_face.get(f).copied().unwrap_or(false));
    let any_smooth = (0..faces).any(|f| !mesh.sharp_face.get(f).copied().unwrap_or(false));
    if any_flat && !any_smooth {
        let mut out = vec![[0.0; 3]; corners];
        for (f, w) in mesh.face_offsets.windows(2).enumerate() {
            out[(w[0] as usize)..(w[1] as usize)].fill(face_normals[f]);
        }
        return Some(out);
    }
    if mesh.sharp_edge.contains(&true) || any_flat {
        return fan_normals_ensured(mesh, face_normals, None);
    }
    let vnormals = compute_vertex_normals(mesh, face_normals);
    Some(
        mesh.corner_verts
            .iter()
            .map(|&v| vnormals[v as usize])
            .collect(),
    )
}

fn fan_normals_ensured(
    mesh: &Mesh,
    face_normals: &[[f32; 3]],
    pairs: Option<&[[i16; 2]]>,
) -> Option<Vec<[f32; 3]>> {
    if mesh.corner_edges.len() == mesh.corner_verts.len() {
        return super::super::geometry::fan_normals(mesh, face_normals, pairs).ok();
    }
    let mut tmp = Mesh {
        positions: mesh.positions.clone(),
        edges: mesh.edges.clone(),
        corner_verts: mesh.corner_verts.clone(),
        corner_edges: mesh.corner_edges.clone(),
        face_offsets: mesh.face_offsets.clone(),
        sharp_face: mesh.sharp_face.clone(),
        sharp_edge: mesh.sharp_edge.clone(),
        ..Mesh::default()
    };
    super::stack_geometry::edges(&mut tmp).ok()?;
    super::super::geometry::fan_normals(&tmp, face_normals, pairs).ok()
}

fn face_center(positions: &[[f32; 3]], verts: &[i32]) -> [f32; 3] {
    if verts.is_empty() {
        return [0.0; 3];
    }
    let mut sum = Vec3::ZERO;
    for &v in verts {
        sum += Vec3::from(positions[v as usize]);
    }
    (sum / (verts.len() as f32)).to_array()
}

// Build vertex remap table (`BKE_mesh_remap_calc_verts_from_mesh`).
fn remap_vertices(
    mode: i64,
    xform: &SpaceXform,
    max_dist: Option<f64>,
    ray_radius: f32,
    dst: &Mesh,
    src: &Mesh,
    src_surface: Option<&SrcSurface>,
) -> Vec<RemapEntry> {
    let dst_n = dst.positions.len();
    let src_n = src.positions.len();
    let mut out = vec![RemapEntry::None; dst_n];
    if dst_n == 0 || src_n == 0 {
        return out;
    }
    match mode {
        MREMAP_MODE_TOPOLOGY => {
            if dst_n == src_n {
                for (i, slot) in out.iter_mut().enumerate() {
                    *slot = RemapEntry::One(i);
                }
            }
        }
        MREMAP_MODE_VERT_NEAREST => {
            let bvh = PointBvh::build(&src.positions);
            for (i, &p) in dst.positions.iter().enumerate() {
                let q = xform.point_to_src(p);
                if let Some((idx, _)) = bvh.nearest(q, max_dist) {
                    out[i] = RemapEntry::One(idx);
                }
            }
        }
        MREMAP_MODE_VERT_EDGE_NEAREST | MREMAP_MODE_VERT_EDGEINTERP_NEAREST => {
            let ebvh = EdgeBvh::build(src);
            if ebvh.edges.is_empty() {
                return out;
            }
            for (i, &p) in dst.positions.iter().enumerate() {
                let q = xform.point_to_src(p);
                if let Some(([v0, v1], t)) = ebvh.nearest(q, max_dist) {
                    if mode == MREMAP_MODE_VERT_EDGE_NEAREST {
                        out[i] = RemapEntry::One(if t > 0.5 { v1 } else { v0 });
                    } else {
                        out[i] = RemapEntry::Two([v0, v1], [1.0 - t, t]);
                    }
                }
            }
        }
        MREMAP_MODE_VERT_FACE_NEAREST => {
            let Some(surface) = src_surface else {
                return out;
            };
            if src.face_count() == 0 {
                return out;
            }
            let mut previous = None;
            for (i, &p) in dst.positions.iter().enumerate() {
                let q = xform.point_to_src(p);
                if let Some((tri, hit)) = surface.closest_next(q, max_dist, &mut previous) {
                    let start = src.face_offsets[tri.face] as usize;
                    let end = src.face_offsets[tri.face + 1] as usize;
                    let mut best_v = tri.verts[0];
                    let mut best_d2 = f64::INFINITY;
                    for &cv in &src.corner_verts[start..end] {
                        let vp = surface.positions_f64[cv as usize];
                        let dx = hit.point[0] - vp[0];
                        let dy = hit.point[1] - vp[1];
                        let dz = hit.point[2] - vp[2];
                        let d2 = dx * dx + dy * dy + dz * dz;
                        if d2 < best_d2 {
                            best_d2 = d2;
                            best_v = cv as usize;
                        }
                    }
                    out[i] = RemapEntry::One(best_v);
                }
            }
        }
        MREMAP_MODE_VERT_POLYINTERP_NEAREST => {
            let Some(surface) = src_surface else {
                return out;
            };
            if src.face_count() == 0 {
                return out;
            }
            let mut previous = None;
            for (i, &p) in dst.positions.iter().enumerate() {
                let q = xform.point_to_src(p);
                if let Some((tri, hit)) = surface.closest_next(q, max_dist, &mut previous) {
                    out[i] = surface.interpolate(src, tri, hit.point, false);
                }
            }
        }
        MREMAP_MODE_VERT_POLYINTERP_VNORPROJ => {
            let Some(surface) = src_surface else {
                return out;
            };
            if src.face_count() == 0 {
                return out;
            }
            let dst_fnors = super::super::geometry::face_normals(dst, 1);
            let dst_vnors = compute_vertex_normals(dst, &dst_fnors);
            for (i, &p) in dst.positions.iter().enumerate() {
                let origin = xform.point_to_src(p);
                let dir = xform.dir_to_src(dst_vnors[i]);
                if let Some((tri, hit)) = surface.raycast_bidir(origin, dir, max_dist, ray_radius) {
                    out[i] = surface.interpolate(src, tri, hit.point, false);
                }
            }
        }
        _ => {}
    }
    out
}

fn mesh_principal_frame(positions: &[[f32; 3]]) -> Mat4 {
    use glam::DVec3;
    let center = positions.iter().map(|&p| Vec3::from(p).as_dvec3()).sum::<DVec3>() / positions.len() as f64;
    let mut covariance = [[0.0f64; 3]; 3];
    for &point in positions {
        let delta = Vec3::from(point).as_dvec3() - center;
        for i in 0..3 {
            for j in i..3 { covariance[i][j] += delta[i] * delta[j]; }
        }
    }
    let scale = (positions.len() - 1).max(1) as f64;
    for i in 0..3 {
        for j in i..3 {
            covariance[i][j] /= scale;
            covariance[j][i] = covariance[i][j];
        }
    }

    // Jacobi diagonalization of the symmetric 3x3 covariance matrix.
    let mut axes = [DVec3::X, DVec3::Y, DVec3::Z];
    for _ in 0..16 {
        let (p, q) = [(0, 1), (0, 2), (1, 2)].into_iter()
            .max_by(|&(p, q), &(r, s)| covariance[p][q].abs().total_cmp(&covariance[r][s].abs())).unwrap();
        let offdiag = covariance[p][q];
        if offdiag.abs() <= f64::EPSILON * covariance[p][p].abs().max(covariance[q][q].abs()) { break; }
        let (s, c) = (0.5 * (2.0 * offdiag).atan2(covariance[q][q] - covariance[p][p])).sin_cos();
        let (pp, qq) = (covariance[p][p], covariance[q][q]);
        covariance[p][p] = c*c*pp - 2.0*c*s*offdiag + s*s*qq;
        covariance[q][q] = s*s*pp + 2.0*c*s*offdiag + c*c*qq;
        covariance[p][q] = 0.0;
        covariance[q][p] = 0.0;
        let k = 3 - p - q;
        let (kp, kq) = (covariance[k][p], covariance[k][q]);
        let (kp, kq) = (c*kp - s*kq, s*kp + c*kq);
        covariance[k][p] = kp;
        covariance[p][k] = kp;
        covariance[k][q] = kq;
        covariance[q][k] = kq;
        (axes[p], axes[q]) = (c * axes[p] - s * axes[q], s * axes[p] + c * axes[q]);
    }
    let mut permutation = [0, 1, 2];
    permutation.sort_by(|&i, &j| covariance[i][i].total_cmp(&covariance[j][j]));
    let values = permutation.map(|i| covariance[i][i] as f32);
    let mut axes = permutation.map(|i| axes[i].as_vec3());
    let near = |a: f32, b: f32| (a-b).abs() <= f32::EPSILON
        || a.is_sign_positive() == b.is_sign_positive() && a.to_bits().abs_diff(b.to_bits()) <= 64;
    let basis = |n: Vec3| {
        let f = n.x*n.x + n.y*n.y;
        if f > f32::EPSILON {
            let a = Vec3::new(n.y, -n.x, 0.0) / f.sqrt();
            (a, n.cross(a))
        } else {
            (Vec3::X * if n.z < 0.0 { -1.0 } else { 1.0 }, Vec3::Y)
        }
    };
    if near(values[0], values[1]) {
        if near(values[0], values[2]) { axes = [Vec3::X, Vec3::Y, Vec3::Z]; }
        else { (axes[0], axes[1]) = basis(axes[2]); }
    } else if near(values[0], values[2]) {
        (axes[2], axes[0]) = basis(axes[1]);
    } else if near(values[1], values[2]) {
        (axes[1], axes[2]) = basis(axes[0]);
    }
    let scaled = |i: usize| (axes[i] * values[i].abs().max(1e-6).sqrt().copysign(values[i])).extend(0.0);
    Mat4::from_cols(scaled(0), scaled(1), scaled(2), center.as_vec3().extend(1.0))
}

fn automatic_transfer_transform(dst: &Mesh, src: &Mesh) -> Option<SpaceXform> {
    if dst.positions.is_empty() || src.positions.is_empty() { return None; }
    let src_frame = mesh_principal_frame(&src.positions);
    let inverse_dst = mesh_principal_frame(&dst.positions).inverse();
    let nearest = PointBvh::build(&src.positions);
    let mut best = None;
    let mut score = f32::NEG_INFINITY;
    for sign in [[1.0, 1.0, 1.0], [-1.0, 1.0, 1.0], [-1.0, -1.0, 1.0], [-1.0, -1.0, -1.0],
        [-1.0, 1.0, -1.0], [1.0, 1.0, -1.0], [1.0, -1.0, -1.0], [1.0, -1.0, 1.0]] {
        let xform = SpaceXform::from_local_to_src(src_frame * Mat4::from_scale(Vec3::from(sign)) * inverse_dst)?;
        let found: f32 = dst.positions.iter().map(|&p| {
            nearest.nearest(xform.point_to_src(p), None).map_or(1e-18, |(_, dist)| 1.0 / (dist as f32 + 1.0))
        }).sum();
        if found > score {
            best = Some(xform);
            score = found;
            if score == dst.positions.len() as f32 { break; }
        }
    }
    best
}

fn remap_edges(mode: &str, xform: &SpaceXform, max_dist: Option<f64>, ray_radius: f32, dst: &Mesh, src: &Mesh) -> Vec<RemapEntry> {
    let middle = |mesh: &Mesh, [a, b]: [i32; 2]| {
        Vec3::from(mesh.positions[a as usize]).lerp(Vec3::from(mesh.positions[b as usize]), 0.5).to_array()
    };
    match mode {
        "TOPOLOGY" => (0..dst.edges.len()).map(RemapEntry::One).collect(),
        "NEAREST" => {
            let edges = EdgeBvh::build(src);
            dst.edges.iter().map(|&edge| {
                edges.nearest_index(xform.point_to_src(middle(dst, edge)), max_dist)
                    .map_or(RemapEntry::None, |(id, _)| RemapEntry::One(id))
            }).collect()
        }
        "POLY_NEAREST" => {
            let surface = SrcSurface::build(src);
            dst.edges.iter().map(|&edge| {
                let q = xform.point_to_src(middle(dst, edge));
                let Some((triangle, _)) = surface.as_ref().and_then(|surface| surface.closest(q, max_dist)) else {
                    return RemapEntry::None;
                };
                let start = src.face_offsets[triangle.face] as usize;
                let end = src.face_offsets[triangle.face + 1] as usize;
                let dist = |edge: i32| {
                    middle(src, src.edges[edge as usize]).into_iter().zip(q).map(|(a, b)| (f64::from(a) - b).powi(2)).sum::<f64>()
                };
                src.corner_edges.get(start..end).and_then(|edges| {
                    edges.iter().copied().map(|edge| (dist(edge), edge)).min_by(|a, b| a.0.total_cmp(&b.0))
                }).map_or(RemapEntry::None, |(_, id)| RemapEntry::One(id as usize))
            }).collect()
        }
        "VERT_NEAREST" => {
            let vertices = PointBvh::build(&src.positions);
            let mut adjacent = vec![Vec::<(usize, usize)>::new(); src.positions.len()];
            for (index, &[a, b]) in src.edges.iter().enumerate().rev() {
                adjacent[a as usize].push((index, b as usize));
                adjacent[b as usize].push((index, a as usize));
            }
            let points: Vec<_> = dst.positions.iter().map(|&p| {
                let q = xform.point_to_src(p);
                (q, vertices.nearest(q, max_dist))
            }).collect();
            dst.edges.iter().map(|&[a, b]| {
                let (mut best, mut result) = (f64::INFINITY, RemapEntry::None);
                for (from, other) in [(a, b), (b, a)] {
                    let Some((vertex, distance)) = points[from as usize].1 else { continue; };
                    let q = points[other as usize].0;
                    for &(edge, endpoint) in &adjacent[vertex] {
                        let other_distance = src.positions[endpoint].into_iter().zip(q)
                            .map(|(a,b)| (f64::from(a) - b).powi(2)).sum::<f64>().sqrt();
                        if distance + other_distance < best {
                            best = distance + other_distance;
                            result = RemapEntry::One(edge);
                        }
                    }
                }
                result
            }).collect()
        }
        "EDGEINTERP_VNORPROJ" => {
            let edges = EdgeBvh::build(src);
            let normals = compute_vertex_normals(dst, &super::super::geometry::face_normals(dst, 1));
            let max_dist = max_dist.map_or(f32::MAX, |d| d as f32);
            let mut stack = Vec::new();
            let mut hits = Vec::<(usize, f32)>::with_capacity(100);
            dst.edges.iter().map(|&[a, b]| {
                let point = |i| glam::DVec3::from(xform.point_to_src(dst.positions[i as usize])).as_vec3();
                let normal = |i| glam::DVec3::from(xform.dir_to_src(normals[i as usize])).as_vec3();
                let (pa, pb) = (point(a), point(b));
                let (na, nb) = (normal(a), normal(b));
                let samples = if ray_radius == 0.0 { 5 }
                    else { (pa.distance(pb) / ray_radius).round().clamp(5.0, 100.0) as usize };
                let mut total = 0.0;
                hits.clear();
                for j in 0..samples {
                    let fraction = j as f32 / samples as f32;
                    let p = pa.lerp(pb, fraction);
                    let n = slerp_unit_safe(na, nb, fraction);
                    let weights = if ray_radius == 0.0 { &[1.0][..] } else { &[1.0, 0.2, 0.04][..] };
                    for &weight in weights {
                        if let Some(edge) = edges.ray_nearest(p, n, ray_radius / weight, max_dist, &mut stack) {
                            hits.push((edge, weight));
                            total += weight;
                            break;
                        }
                    }
                }
                if total <= samples as f32 * 0.5 { return RemapEntry::None; }
                weighted_hits(&mut hits, total)
            }).collect()
        }
        _ => unreachable!("validated edge mapping"),
    }
}

// Build loop/corner remap table (`BKE_mesh_remap_calc_loops_from_mesh`).
#[allow(clippy::too_many_arguments)]
fn remap_loops(
    mode: i64,
    xform: &SpaceXform,
    max_dist: Option<f64>,
    ray_radius: f32,
    dst: &Mesh,
    src: &Mesh,
    src_surface: Option<&SrcSurface>,
    src_fnors: &[[f32; 3]],
    src_lnors: Option<&[[f32; 3]]>,
    dst_fnors: &[[f32; 3]],
    dst_lnors: Option<&[[f32; 3]]>,
) -> Vec<RemapEntry> {
    let dst_n = dst.corner_verts.len();
    let src_n = src.corner_verts.len();
    let mut out = vec![RemapEntry::None; dst_n];
    if dst_n == 0 || src_n == 0 {
        return out;
    }
    match mode {
        MREMAP_MODE_TOPOLOGY => {
            if dst_n == src_n {
                for (i, slot) in out.iter_mut().enumerate() {
                    *slot = RemapEntry::One(i);
                }
            }
        }
        MREMAP_MODE_LOOP_NEAREST_POLYNOR | MREMAP_MODE_LOOP_NEAREST_LOOPNOR => {
            let pbvh = PointBvh::build(&src.positions);
            let src_faces = src.face_count();
            let mut src_face_of_corner = vec![0usize; src_n];
            let mut vert_to_corners = vec![Vec::<usize>::new(); src.positions.len()];
            let mut vert_to_faces = vec![Vec::<usize>::new(); src.positions.len()];
            let mut src_face_centers = Vec::with_capacity(src_faces);
            for f in 0..src_faces {
                let s = src.face_offsets[f] as usize;
                let e = src.face_offsets[f + 1] as usize;
                src_face_of_corner[s..e].fill(f);
                src_face_centers.push(face_center(&src.positions, &src.corner_verts[s..e]));
                for (c, &cv) in src.corner_verts.iter().enumerate().take(e).skip(s) {
                    let v = cv as usize;
                    vert_to_corners[v].push(c);
                    if vert_to_faces[v].last().copied() != Some(f) {
                        vert_to_faces[v].push(f);
                    }
                }
            }
            for (f_dst, w) in dst.face_offsets.windows(2).enumerate() {
                let s_dst = w[0] as usize;
                let e_dst = w[1] as usize;
                let pnor_dst_src = if mode == MREMAP_MODE_LOOP_NEAREST_POLYNOR {
                    Vec3::from_array(xform.dir_to_src(dst_fnors[f_dst]).map(|x| x as f32))
                } else {
                    Vec3::ZERO
                };
                // Blender breaks ties with the untransformed destination face center.
                let mut pcent_dst: Option<Vec3> = None;
                for c_dst in s_dst..e_dst {
                    let v_dst = dst.corner_verts[c_dst] as usize;
                    let q = xform.point_to_src(dst.positions[v_dst]);
                    let Some((v_src, _)) = pbvh.nearest(q, max_dist) else {
                        continue;
                    };
                    if mode == MREMAP_MODE_LOOP_NEAREST_LOOPNOR {
                        let Some(slnors) = src_lnors else {
                            continue;
                        };
                        let Some(dlnors) = dst_lnors else {
                            continue;
                        };
                        let d = xform.dir_to_src(dlnors[c_dst]);
                        let lnor_dst_src = Vec3::new(d[0] as f32, d[1] as f32, d[2] as f32);
                        let mut best_dot = -2.0f32;
                        let mut best_d2 = f32::INFINITY;
                        let mut best_c = None;
                        for &c_src in &vert_to_corners[v_src] {
                            let dot = Vec3::from(slnors[c_src]).dot(lnor_dst_src);
                            if dot > best_dot - 1e-6 {
                                let pcent = *pcent_dst.get_or_insert_with(|| {
                                    Vec3::from(face_center(&dst.positions, &dst.corner_verts[s_dst..e_dst]))
                                });
                                let f_src = src_face_of_corner[c_src];
                                let d2 = pcent.distance_squared(Vec3::from(src_face_centers[f_src]));
                                if dot > best_dot + 1e-6 || d2 < best_d2 {
                                    best_dot = dot;
                                    best_d2 = d2;
                                    best_c = Some(c_src);
                                }
                            }
                        }
                        if let Some(chosen) = best_c {
                            out[c_dst] = RemapEntry::One(chosen);
                        }
                    } else {
                        let mut best_dot = -2.0f32;
                        let mut best_d2 = f32::INFINITY;
                        let mut best_f = None;
                        for &f_src in &vert_to_faces[v_src] {
                            let dot = Vec3::from(src_fnors[f_src]).dot(pnor_dst_src);
                            if dot > best_dot - 1e-6 {
                                let pcent = *pcent_dst.get_or_insert_with(|| {
                                    Vec3::from(face_center(&dst.positions, &dst.corner_verts[s_dst..e_dst]))
                                });
                                let d2 = pcent.distance_squared(Vec3::from(src_face_centers[f_src]));
                                if dot > best_dot + 1e-6 || d2 < best_d2 {
                                    best_dot = dot;
                                    best_d2 = d2;
                                    best_f = Some(f_src);
                                }
                            }
                        }
                        if let Some(f_src) = best_f {
                            let fs = src.face_offsets[f_src] as usize;
                            let fe = src.face_offsets[f_src + 1] as usize;
                            if let Some(c_src) =
                                (fs..fe).find(|&c| src.corner_verts[c] as usize == v_src)
                            {
                                out[c_dst] = RemapEntry::One(c_src);
                            }
                        }
                    }
                }
            }
        }
        MREMAP_MODE_LOOP_POLY_NEAREST => {
            let Some(surface) = src_surface else {
                return out;
            };
            for (c_dst, &v_dst) in dst.corner_verts.iter().enumerate() {
                let q = xform.point_to_src(dst.positions[v_dst as usize]);
                if let Some((tri, hit)) = surface.closest(q, max_dist) {
                    let fs = src.face_offsets[tri.face] as usize;
                    let fe = src.face_offsets[tri.face + 1] as usize;
                    let mut best_c = tri.corners[0];
                    let mut best_d2 = f64::INFINITY;
                    for c_src in fs..fe {
                        let vp = surface.positions_f64[src.corner_verts[c_src] as usize];
                        let dx = hit.point[0] - vp[0];
                        let dy = hit.point[1] - vp[1];
                        let dz = hit.point[2] - vp[2];
                        let d2 = dx * dx + dy * dy + dz * dz;
                        if d2 < best_d2 {
                            best_d2 = d2;
                            best_c = c_src;
                        }
                    }
                    out[c_dst] = RemapEntry::One(best_c);
                }
            }
        }
        MREMAP_MODE_LOOP_POLYINTERP_NEAREST => {
            let Some(surface) = src_surface else {
                return out;
            };
            for (c_dst, &v_dst) in dst.corner_verts.iter().enumerate() {
                let q = xform.point_to_src(dst.positions[v_dst as usize]);
                if let Some((tri, hit)) = surface.closest(q, max_dist) {
                    out[c_dst] = surface.interpolate(src, tri, hit.point, true);
                }
            }
        }
        MREMAP_MODE_LOOP_POLYINTERP_LNORPROJ => {
            let Some(surface) = src_surface else {
                return out;
            };
            let Some(dlnors) = dst_lnors else {
                return out;
            };
            for face in dst.face_offsets.windows(2) {
                let range = face[0] as usize..face[1] as usize;
                let mut any_hit = false;
                for c in range.clone() {
                    let origin = xform.point_to_src(dst.positions[dst.corner_verts[c] as usize]);
                    let dir = xform.dir_to_src(dlnors[c]);
                    if let Some((tri, hit, _)) = surface.approximate_ray(origin, dir, max_dist, ray_radius) {
                        out[c] = surface.interpolate(src, tri, hit.point, true);
                        any_hit = true;
                    }
                }
                if any_hit {
                    for c in range {
                        if matches!(out[c], RemapEntry::None) {
                            let origin = xform.point_to_src(dst.positions[dst.corner_verts[c] as usize]);
                            if let Some((tri, hit)) = surface.closest(origin, max_dist) {
                                out[c] = surface.interpolate(src, tri, hit.point, true);
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    out
}

// Build polygon/face remap table (`BKE_mesh_remap_calc_faces_from_mesh`).
fn remap_polys(
    mode: i64,
    xform: &SpaceXform,
    max_dist: Option<f64>,
    ray_radius: f32,
    dst: &Mesh,
    src: &Mesh,
    src_surface: Option<&SrcSurface>,
    dst_fnors: &[[f32; 3]],
) -> Vec<RemapEntry> {
    let dst_faces = dst.face_count();
    let src_faces = src.face_count();
    let mut out = vec![RemapEntry::None; dst_faces];
    if dst_faces == 0 || src_faces == 0 {
        return out;
    }
    match mode {
        MREMAP_MODE_TOPOLOGY => {
            if dst_faces == src_faces {
                for (f, slot) in out.iter_mut().enumerate() {
                    *slot = RemapEntry::One(f);
                }
            }
        }
        MREMAP_MODE_POLY_NEAREST => {
            let Some(surface) = src_surface else {
                return out;
            };
            let mut previous = None;
            for (f_dst, slot) in out.iter_mut().enumerate() {
                let s = dst.face_offsets[f_dst] as usize;
                let e = dst.face_offsets[f_dst + 1] as usize;
                let fc = face_center(&dst.positions, &dst.corner_verts[s..e]);
                let q = xform.point_to_src(fc);
                if let Some((tri, _)) = surface.closest_next(q, max_dist, &mut previous) {
                    *slot = RemapEntry::One(tri.face);
                }
            }
        }
        MREMAP_MODE_POLY_NOR => {
            let Some(surface) = src_surface else {
                return out;
            };
            for (f_dst, slot) in out.iter_mut().enumerate() {
                let s = dst.face_offsets[f_dst] as usize;
                let e = dst.face_offsets[f_dst + 1] as usize;
                let fc = face_center(&dst.positions, &dst.corner_verts[s..e]);
                let origin = xform.point_to_src(fc);
                let dir = xform.dir_to_src(dst_fnors[f_dst]);
                if let Some((tri, _)) = surface.raycast_bidir(origin, dir, max_dist, ray_radius) {
                    *slot = RemapEntry::One(tri.face);
                }
            }
        }
        MREMAP_MODE_POLY_POLYINTERP_PNORPROJ => {
            if let Some(surface) = src_surface {
                project_faces(&mut out, surface, dst, dst_fnors, xform, max_dist, ray_radius);
            }
        }
        _ => {}
    }
    out
}

fn weighted_hits(hits: &mut [(usize, f32)], total: f32) -> RemapEntry {
    if hits.is_empty() { return RemapEntry::None; }
    hits.sort_unstable_by_key(|&(index, _)| index);
    let mut n = 0;
    for i in 0..hits.len() {
        let (index, weight) = hits[i];
        if n > 0 && hits[n - 1].0 == index {
            hits[n - 1].1 += weight;
        } else {
            hits[n] = (index, weight);
            n += 1;
        }
    }
    let hits = &hits[..n];
    match hits {
        &[(index, _)] => RemapEntry::One(index),
        &[(a, u), (b, v)] => RemapEntry::Two([a, b], [u / total, v / total]),
        &[(a, u), (b, v), (c, w)] => RemapEntry::Three([a, b, c], [u / total, v / total, w / total]),
        &[(a, u), (b, v), (c, w), (d, x)] => RemapEntry::Four([a, b, c, d], [u / total, v / total, w / total, x / total]),
        many => RemapEntry::Many(Box::new(many.iter().map(|&(i, w)| (i, w / total)).unzip())),
    }
}

fn project_faces(
    out: &mut [RemapEntry], surface: &SrcSurface, dst: &Mesh, normals: &[[f32; 3]],
    xform: &SpaceXform, max_dist: Option<f64>, radius: f32,
) {
    use glam::Vec2;
    let mut points = Vec::<Vec2>::new();
    let mut tris = Vec::<[usize; 3]>::new();
    let mut hits = Vec::new();
    let mut state = 0x330eu64;
    let mut random = || {
        state = state.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1 << 48) - 1);
        (state >> 17) as f32 * (1.0 / 2147483648.0)
    };
    for (face, row) in out.iter_mut().enumerate() {
        let start = dst.face_offsets[face] as usize;
        let end = dst.face_offsets[face + 1] as usize;
        let corners = &dst.corner_verts[start..end];
        let dir = xform.dir_to_src(normals[face]);
        let z = Vec3::from_array(dir.map(|v| v as f32));
        let horizontal = z.x * z.x + z.y * z.y;
        let x = if horizontal > f32::EPSILON {
            Vec3::new(z.y, -z.x, 0.0) * horizontal.sqrt().recip()
        } else if z.z < 0.0 { -Vec3::X } else { Vec3::X };
        let y = if horizontal > f32::EPSILON { z.cross(x) } else { Vec3::Y };
        let center = xform.point_to_src(face_center(&dst.positions, corners));
        let depth = Vec3::from_array(center.map(|v| v as f32)).dot(z);
        let mut min = Vec2::splat(f32::INFINITY);
        let mut max = Vec2::splat(f32::NEG_INFINITY);
        points.clear();
        for &v in corners {
            let p = Vec3::from_array(xform.point_to_src(dst.positions[v as usize]).map(|v| v as f32));
            let q = Vec2::new(p.dot(x), p.dot(y));
            min = min.min(q);
            max = max.max(q);
            points.push(q);
        }
        tris.clear();
        match points.len() {
            3 => tris.push([0, 1, 2]),
            4 => tris.extend([[0, 1, 2], [0, 2, 3]]),
            n if n > 4 => {
                if crate::triangulate::triangles(n, |i| points[i].extend(0.0).to_array(), &mut tris).is_err() {
                    continue;
                }
            }
            _ => continue,
        }
        let count = if radius > 0.0 { ((max - min).max_element() / radius + 0.5).clamp(4.0, 20.0) as usize } else { 4 };
        let total = (count * count) as f32;
        let area = (0..points.len()).map(|i| points[i].perp_dot(points[(i + 1) % points.len()]))
            .sum::<f32>().abs() * 0.5;
        let rays_per_area = total / area.max(1e-9);
        let mut accumulated = 0.0;
        let mut last = 0;
        let mut weight_sum = 0.0;
        hits.clear();
        for &[a, b, c] in &tris {
            let (a, b, c) = (points[a], points[b], points[c]);
            accumulated += (b - a).perp_dot(c - a).abs() * 0.5;
            let next = (accumulated * rays_per_area + 0.5) as usize;
            for _ in last..next {
                let (mut u, mut v) = (random(), random());
                if u + v > 1.0 { (u, v) = (1.0 - u, 1.0 - v); }
                let q = a + (b - a) * u + (c - a) * v;
                let origin = (x * q.x + y * q.y + z * depth).as_dvec3().to_array();
                if let Some((tri, _, w)) = surface.approximate_ray(origin, dir, max_dist, radius) {
                    hits.push((tri.face, w));
                    weight_sum += w;
                }
            }
            last = next;
        }
        *row = weighted_hits(&mut hits, weight_sum);
    }
}

/// Blender `data_transfer_interp_float_do` (`data_transfer.cc`).
#[inline]
fn interp_float_do(mix_mode: i64, val_dst: f32, val_src: f32, mix_factor: f32) -> f32 {
    if mix_mode == CDT_MIX_NOMIX {
        return val_src;
    }
    if (mix_mode == CDT_MIX_REPLACE_ABOVE_THRESHOLD && val_dst < mix_factor)
        || (mix_mode == CDT_MIX_REPLACE_BELOW_THRESHOLD && val_dst > mix_factor)
    {
        return val_dst;
    }
    let val_ret = match mix_mode {
        CDT_MIX_REPLACE_ABOVE_THRESHOLD | CDT_MIX_REPLACE_BELOW_THRESHOLD => return val_src,
        CDT_MIX_MIX => (val_dst + val_src) * 0.5,
        CDT_MIX_ADD => val_dst + val_src,
        CDT_MIX_SUB => val_dst - val_src,
        CDT_MIX_MUL => val_dst * val_src,
        _ => val_src,
    };
    val_dst + (val_ret - val_dst) * mix_factor
}

/// Blender `interp_v3_v3v3_slerp_safe` (`math_vector.cc`).
pub(super) fn slerp_unit_safe(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    let slerp_pair = |u: Vec3, v: Vec3, f: f32| -> Option<Vec3> {
        let cosom = u.dot(v).clamp(-1.0, 1.0);
        if cosom < -1.0 + f32::EPSILON {
            return None;
        }
        let (w0, w1) = if cosom < 0.9999 {
            let omega = cosom.acos();
            let sinom = omega.sin();
            if sinom.abs() <= 1e-12 {
                (1.0 - f, f)
            } else {
                (((1.0 - f) * omega).sin() / sinom, (f * omega).sin() / sinom)
            }
        } else {
            (1.0 - f, f)
        };
        let out = (u * w0 + v * w1).normalize_or_zero();
        (out.length_squared() > 0.0).then_some(out)
    };
    if let Some(res) = slerp_pair(a, b, t) {
        return res;
    }
    let ortho = a.any_orthonormal_vector();
    if t < 0.5 {
        slerp_pair(a, ortho, t * 2.0).unwrap_or(a)
    } else {
        slerp_pair(ortho, b, (t - 0.5) * 2.0).unwrap_or(b)
    }
}

/// Blender `layerCopyValue_normal` (`customdata.cc`).
fn mix_normal(dst: Vec3, src: Vec3, mix_mode: i64, mix_factor: f32) -> Vec3 {
    if matches!(
        mix_mode,
        CDT_MIX_NOMIX | CDT_MIX_REPLACE_ABOVE_THRESHOLD | CDT_MIX_REPLACE_BELOW_THRESHOLD
    ) {
        if mix_factor <= 0.0 && mix_mode != CDT_MIX_NOMIX {
            return dst;
        }
        return src;
    }
    let candidate = match mix_mode {
        CDT_MIX_MIX | CDT_MIX_ADD => (dst + src).normalize_or_zero(),
        CDT_MIX_SUB => (dst - src).normalize_or_zero(),
        CDT_MIX_MUL => (dst * src).normalize_or_zero(),
        _ => src,
    };
    let target = if candidate.length_squared() > 0.0 {
        candidate
    } else {
        dst
    };
    slerp_unit_safe(dst, target, mix_factor)
}

/// Extract per-vertex mask weights (`BKE_defvert_extract_vgroup_to_vertweights`).
fn extract_vert_mask(mesh: &Mesh, defgrp_name: &str, invert: bool) -> Option<Vec<f32>> {
    if defgrp_name.is_empty() {
        return None;
    }
    let vg_idx = mesh.vertex_groups.iter().position(|g| g == defgrp_name)? as u32;
    let n = mesh.positions.len();
    let mut out = Vec::with_capacity(n);
    for v in 0..n {
        let w = mesh
            .weights
            .get(v)
            .and_then(|list| list.iter().find(|&&(g, _)| g == vg_idx).map(|&(_, w)| w))
            .unwrap_or(0.0);
        out.push(if invert { 1.0 - w } else { w });
    }
    Some(out)
}

fn unique_layer_name(existing: &[String], base: &str) -> String {
    let base = if base.is_empty() { "Group" } else { base };
    if !existing.iter().any(|n| n == base) {
        return base.to_owned();
    }
    for i in 1..100_000 {
        let candidate = format!("{base}.{i:03}");
        if !existing.iter().any(|n| n == &candidate) {
            return candidate;
        }
    }
    base.to_owned()
}

fn object_vgroup_names(file: &Blend<'_>, obj_old: u64, mesh: &Mesh) -> Vec<String> {
    if !mesh.vertex_groups.is_empty() {
        return mesh.vertex_groups.clone();
    }
    file.get(obj_old)
        .map(|o| {
            o.list("defbase")
                .map(|g| g.string("name").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn active_vgroup_index(file: &Blend<'_>, obj_old: u64, mesh_old: u64, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let mesh_act = file
        .get(mesh_old)
        .map_or(0, |m| m.int("vertex_group_active_index"));
    if mesh_act > 0 && (mesh_act as usize) <= count {
        return Some((mesh_act - 1) as usize);
    }
    let obj_act = file.get(obj_old).map_or(0, |o| o.int("actdef"));
    if obj_act > 0 && (obj_act as usize) <= count {
        return Some((obj_act - 1) as usize);
    }
    Some(0)
}

/// Collect deform or selected bone names for `BONE_DEFORM` / `BONE_SELECT` on `ob_src`.
fn source_bone_vgroup_set(file: &Blend<'_>, src_obj: &Object, selected_only: bool) -> HashSet<String> {
    let mut arm_olds = Vec::new();
    for m in &src_obj.modifiers {
        if m.kind == "ARMATURE"
            && let Some(raw) = file.get(m.old)
        {
            if raw.int("modifier.mode") & 1 == 0 && !m.show_render {
                continue;
            }
            let arm_ob = raw.ptr("object");
            if arm_ob != 0 && !arm_olds.contains(&arm_ob) {
                arm_olds.push(arm_ob);
            }
        }
    }
    if src_obj.parent_old != 0
        && let Some(raw_ob) = file.get(src_obj.old)
        && raw_ob.int("partype") & 15 == 4
        && !arm_olds.contains(&src_obj.parent_old)
    {
        arm_olds.push(src_obj.parent_old);
    }

    let armatures: HashMap<u64, _> = file.armatures().map(|a| (a.old, a)).collect();
    let mut names = HashSet::new();
    for arm_ob_old in arm_olds {
        let Some(arm_ob) = file.get(arm_ob_old).filter(|v| v.ty() == "Object") else {
            continue;
        };
        let arm_data_old = arm_ob.ptr("data");
        let Some(arm) = armatures.get(&arm_data_old) else {
            continue;
        };
        if selected_only {
            let mut pose_selected = HashMap::<String, bool>::new();
            if let Some(pose) = arm_ob.follow("pose") {
                for pchan in pose.list("chanbase") {
                    let pname = pchan.string("name");
                    let is_sel = pchan.int("flag") & POSE_SELECTED != 0
                        || (pchan.field("selectflag").is_some() && pchan.int("selectflag") != 0);
                    if is_sel {
                        pose_selected.insert(pname.to_owned(), true);
                    }
                }
            }
            for bone in &arm.bones {
                if bone.flag & BONE_SELECTED != 0
                    || pose_selected.get(&bone.name).copied().unwrap_or(false)
                {
                    names.insert(bone.name.clone());
                }
            }
            // In Blender `BKE_object_pose_armature_get` uses the first pose armature only.
            break;
        } else {
            for bone in &arm.bones {
                if bone.flag & BONE_NO_DEFORM == 0 {
                    names.insert(bone.name.clone());
                }
            }
        }
    }
    names
}

#[allow(clippy::too_many_arguments)]
fn transfer_vgroups(
    file: &Blend<'_>,
    owner: &Object,
    target: &Object,
    src_mesh: &Mesh,
    out: &mut Mesh,
    vmap: &[RemapEntry],
    vert_mask: Option<&[f32]>,
    settings: &Settings,
) {
    let src_groups = object_vgroup_names(file, target.old, src_mesh);
    if src_groups.is_empty() || out.positions.is_empty() {
        return;
    }
    let fromlayers = settings.layers_select_src[DT_MULTILAYER_INDEX_MDEFORMVERT];
    let tolayers = settings.layers_select_dst[DT_MULTILAYER_INDEX_MDEFORMVERT];

    let selected_src: Vec<usize> = match fromlayers {
        DT_LAYERS_ALL_SRC => (0..src_groups.len()).collect(),
        DT_LAYERS_ACTIVE_SRC => active_vgroup_index(file, target.old, src_mesh.old, src_groups.len())
            .into_iter()
            .collect(),
        DT_LAYERS_VGROUP_SRC_BONE_SELECT => {
            let bones = source_bone_vgroup_set(file, target, true);
            (0..src_groups.len())
                .filter(|&i| bones.contains(&src_groups[i]))
                .collect()
        }
        DT_LAYERS_VGROUP_SRC_BONE_DEFORM => {
            let bones = source_bone_vgroup_set(file, target, false);
            (0..src_groups.len())
                .filter(|&i| bones.contains(&src_groups[i]))
                .collect()
        }
        idx if idx >= 0 => {
            let idx = idx as usize;
            if idx < src_groups.len() {
                vec![idx]
            } else {
                return;
            }
        }
        _ => return,
    };

    if out.weights.len() != out.positions.len() {
        out.weights.resize(out.positions.len(), Vec::new());
    }
    if selected_src.is_empty() {
        return;
    }

    let single_src = fromlayers == DT_LAYERS_ACTIVE_SRC || fromlayers >= 0;
    let original_groups = out.vertex_groups.len();
    let mut layer_pairs = Vec::<(u32, u32)>::with_capacity(selected_src.len());

    if single_src {
        let idx_src = selected_src[0];
        let idx_dst = match tolayers {
            DT_LAYERS_NAME_DST => {
                let name = &src_groups[idx_src];
                if let Some(pos) = out.vertex_groups.iter().position(|g| g == name) {
                    pos
                } else {
                    out.vertex_groups.push(name.clone());
                    out.vertex_groups.len() - 1
                }
            }
            DT_LAYERS_INDEX_DST => {
                while out.vertex_groups.len() <= idx_src {
                    let k = out.vertex_groups.len();
                    let name = unique_layer_name(
                        &out.vertex_groups,
                        src_groups.get(k).map_or("Group", String::as_str),
                    );
                    out.vertex_groups.push(name);
                }
                idx_src
            }
            DT_LAYERS_ACTIVE_DST => {
                if let Some(act) =
                    active_vgroup_index(file, owner.old, out.old, out.vertex_groups.len())
                {
                    act
                } else {
                    out.vertex_groups.push(src_groups[idx_src].clone());
                    out.vertex_groups.len() - 1
                }
            }
            dst_idx if dst_idx >= 0 => {
                let dst_idx = dst_idx as usize;
                while out.vertex_groups.len() <= dst_idx {
                    let k = out.vertex_groups.len();
                    let name = unique_layer_name(
                        &out.vertex_groups,
                        src_groups.get(k).map_or("Group", String::as_str),
                    );
                    out.vertex_groups.push(name);
                }
                dst_idx
            }
            _ => return,
        };
        if let (Ok(s), Ok(d)) = (u32::try_from(idx_src), u32::try_from(idx_dst)) {
            layer_pairs.push((s, d));
        }
    } else {
        match tolayers {
            DT_LAYERS_NAME_DST => {
                for &idx_src in &selected_src {
                    let name = &src_groups[idx_src];
                    let idx_dst =
                        if let Some(pos) = out.vertex_groups.iter().position(|g| g == name) {
                            pos
                        } else {
                            out.vertex_groups.push(name.clone());
                            out.vertex_groups.len() - 1
                        };
                    if let (Ok(s), Ok(d)) = (u32::try_from(idx_src), u32::try_from(idx_dst)) {
                        layer_pairs.push((s, d));
                    }
                }
            }
            DT_LAYERS_INDEX_DST => {
                let max_src = *selected_src.iter().max().unwrap();
                while out.vertex_groups.len() <= max_src {
                    let k = out.vertex_groups.len();
                    let name = unique_layer_name(
                        &out.vertex_groups,
                        src_groups.get(k).map_or("Group", String::as_str),
                    );
                    out.vertex_groups.push(name);
                }
                for &idx_src in &selected_src {
                    if let Ok(s) = u32::try_from(idx_src) {
                        layer_pairs.push((s, s));
                    }
                }
            }
            _ => return,
        }
    }

    if !settings.create_layers {
        out.vertex_groups.truncate(original_groups);
        layer_pairs.retain(|&(_, dest)| (dest as usize) < original_groups);
    }

    // Transfer weights per mapped layer pair (`vgroups_datatransfer_interp`).
    for (idx_src, idx_dst) in layer_pairs {
        for (v_dst, entry) in vmap.iter().enumerate() {
            let (indices, weights) = entry.as_slices();
            if indices.is_empty() {
                continue;
            }
            let factor = settings.mix_factor * vert_mask.map_or(1.0, |m| m[v_dst]);
            let mut weight_src = 0.0f32;
            let mut has_dw_sources = false;
            for (&v_src, &w_interp) in indices.iter().zip(weights) {
                if let Some(list) = src_mesh.weights.get(v_src)
                    && let Some(&(_, w)) = list.iter().find(|&&(g, _)| g == idx_src)
                {
                    weight_src += w * w_interp;
                    has_dw_sources = true;
                }
            }

            let dst_list = &mut out.weights[v_dst];
            let dst_pos = dst_list.iter().position(|&(g, _)| g == idx_dst);
            let weight_dst = if let Some(pos) = dst_pos {
                dst_list[pos].1
            } else if settings.mix_mode == CDT_MIX_REPLACE_ABOVE_THRESHOLD {
                continue;
            } else {
                0.0
            };

            let mixed =
                interp_float_do(settings.mix_mode, weight_dst, weight_src, factor).clamp(0.0, 1.0);
            if !has_dw_sources {
                if let Some(pos) = dst_pos {
                    dst_list[pos].1 = mixed;
                }
            } else if let Some(pos) = dst_pos {
                dst_list[pos].1 = mixed;
            } else {
                dst_list.push((idx_dst, mixed));
            }
        }
    }
}

struct UvLayer {
    name: String,
    values: Vec<[f32; 2]>,
}

fn collect_uv_layers(file: &Blend<'_>, mesh: &Mesh) -> (Vec<UvLayer>, Option<usize>) {
    let corners = mesh.corner_verts.len();
    let mut layers = Vec::new();
    let mut active = None;
    for attr in &mesh.uv_maps {
        if attr.domain == MeshDomain::Corner && attr.values.len() == corners {
            if active.is_none() && Arc::ptr_eq(&mesh.uvs, &attr.values) {
                active = Some(layers.len());
            }
            layers.push(UvLayer {
                name: attr.name.clone(),
                values: attr.values.to_vec(),
            });
        }
    }
    if layers.is_empty() && mesh.uvs.len() == corners && corners > 0 {
        active = Some(0);
        layers.push(UvLayer {
            name: "UVMap".to_owned(),
            values: mesh.uvs.to_vec(),
        });
    }
    if active.is_none() && !layers.is_empty() {
        if let Some(id) = file.get(mesh.old).filter(|v| v.ty() == "Mesh") {
            let act_name = id.string("active_uv_map_attribute");
            let def_name = id.string("default_uv_map_attribute");
            active = layers
                .iter()
                .position(|l| !act_name.is_empty() && l.name == act_name)
                .or_else(|| {
                    layers
                        .iter()
                        .position(|l| !def_name.is_empty() && l.name == def_name)
                });
        }
        if active.is_none() {
            active = layers.iter().position(|l| l.name == "UVMap").or(Some(0));
        }
    }
    (layers, active)
}

fn transfer_uvs(
    file: &Blend<'_>,
    src_mesh: &Mesh,
    out: &mut Mesh,
    lmap: &[RemapEntry],
    loop_mask: Option<&[f32]>,
    settings: &Settings,
) {
    let dst_corners = out.corner_verts.len();
    if dst_corners == 0 || src_mesh.corner_verts.is_empty() {
        return;
    }
    let (src_layers, src_active) = collect_uv_layers(file, src_mesh);
    if src_layers.is_empty() {
        return;
    }
    let (mut dst_layers, mut dst_active) = collect_uv_layers(file, out);
    let fromlayers = settings.layers_select_src[DT_MULTILAYER_INDEX_UV];
    let tolayers = settings.layers_select_dst[DT_MULTILAYER_INDEX_UV];

    let selected_src: Vec<usize> = match fromlayers {
        DT_LAYERS_ALL_SRC => (0..src_layers.len()).collect(),
        DT_LAYERS_ACTIVE_SRC => src_active.into_iter().collect(),
        idx if idx >= 0 => {
            let idx = idx as usize;
            if idx < src_layers.len() {
                vec![idx]
            } else {
                return;
            }
        }
        _ => return,
    };
    if selected_src.is_empty() {
        return;
    }

    let single_src = fromlayers == DT_LAYERS_ACTIVE_SRC || fromlayers >= 0;
    let original_layers = dst_layers.len();
    let mut pairs = Vec::<(usize, usize)>::new();

    if single_src {
        let idx_src = selected_src[0];
        let idx_dst = match tolayers {
            DT_LAYERS_NAME_DST => {
                let name = &src_layers[idx_src].name;
                if let Some(pos) = dst_layers.iter().position(|l| &l.name == name) {
                    pos
                } else {
                    dst_layers.push(UvLayer {
                        name: name.clone(),
                        values: vec![[0.0, 0.0]; dst_corners],
                    });
                    dst_layers.len() - 1
                }
            }
            DT_LAYERS_INDEX_DST => {
                while dst_layers.len() <= idx_src {
                    let k = dst_layers.len();
                    let existing: Vec<String> = dst_layers.iter().map(|l| l.name.clone()).collect();
                    let base = src_layers.get(k).map_or("UVMap", |l| l.name.as_str());
                    dst_layers.push(UvLayer {
                        name: unique_layer_name(&existing, base),
                        values: vec![[0.0, 0.0]; dst_corners],
                    });
                }
                idx_src
            }
            DT_LAYERS_ACTIVE_DST => {
                if let Some(act) = dst_active {
                    act
                } else {
                    dst_layers.push(UvLayer {
                        name: src_layers[idx_src].name.clone(),
                        values: vec![[0.0, 0.0]; dst_corners],
                    });
                    let pos = dst_layers.len() - 1;
                    dst_active = Some(pos);
                    pos
                }
            }
            dst_idx if dst_idx >= 0 => {
                let dst_idx = dst_idx as usize;
                while dst_layers.len() <= dst_idx {
                    let k = dst_layers.len();
                    let existing: Vec<String> = dst_layers.iter().map(|l| l.name.clone()).collect();
                    let base = src_layers.get(k).map_or("UVMap", |l| l.name.as_str());
                    dst_layers.push(UvLayer {
                        name: unique_layer_name(&existing, base),
                        values: vec![[0.0, 0.0]; dst_corners],
                    });
                }
                dst_idx
            }
            _ => return,
        };
        pairs.push((idx_src, idx_dst));
    } else {
        match tolayers {
            DT_LAYERS_NAME_DST => {
                for &idx_src in &selected_src {
                    let name = &src_layers[idx_src].name;
                    let idx_dst =
                        if let Some(pos) = dst_layers.iter().position(|l| &l.name == name) {
                            pos
                        } else {
                            dst_layers.push(UvLayer {
                                name: name.clone(),
                                values: vec![[0.0, 0.0]; dst_corners],
                            });
                            dst_layers.len() - 1
                        };
                    pairs.push((idx_src, idx_dst));
                }
            }
            DT_LAYERS_INDEX_DST => {
                let max_src = *selected_src.iter().max().unwrap();
                while dst_layers.len() <= max_src {
                    let k = dst_layers.len();
                    let existing: Vec<String> = dst_layers.iter().map(|l| l.name.clone()).collect();
                    let base = src_layers.get(k).map_or("UVMap", |l| l.name.as_str());
                    dst_layers.push(UvLayer {
                        name: unique_layer_name(&existing, base),
                        values: vec![[0.0, 0.0]; dst_corners],
                    });
                }
                for &idx_src in &selected_src {
                    pairs.push((idx_src, idx_src));
                }
            }
            _ => return,
        }
    }

    if !settings.create_layers {
        dst_layers.truncate(original_layers);
        pairs.retain(|&(_, dest)| dest < original_layers);
        dst_active = dst_active.filter(|&i| i < original_layers);
    }
    for (idx_src, idx_dst) in pairs {
        let src_vals = &src_layers[idx_src].values;
        let dst_vals = &mut dst_layers[idx_dst].values;
        for (c_dst, entry) in lmap.iter().enumerate() {
            let (indices, weights) = entry.as_slices();
            if indices.is_empty() {
                continue;
            }
            let factor = settings.mix_factor * loop_mask.map_or(1.0, |m| m[c_dst]);
            let mut uv_src = Vec2::ZERO;
            for (&c_src, &w) in indices.iter().zip(weights) {
                uv_src += Vec2::from(src_vals[c_src]) * w;
            }
            let uv_dst = Vec2::from(dst_vals[c_dst]);
            let mixed = if settings.mix_mode == CDT_MIX_NOMIX {
                uv_src
            } else if matches!(
                settings.mix_mode,
                CDT_MIX_MIX
                    | CDT_MIX_ADD
                    | CDT_MIX_SUB
                    | CDT_MIX_MUL
                    | CDT_MIX_REPLACE_ABOVE_THRESHOLD
                    | CDT_MIX_REPLACE_BELOW_THRESHOLD
            ) {
                Vec2::new(
                    interp_float_do(settings.mix_mode, uv_dst.x, uv_src.x, factor),
                    interp_float_do(settings.mix_mode, uv_dst.y, uv_src.y, factor),
                )
            } else {
                uv_dst.lerp(uv_src, factor)
            };
            dst_vals[c_dst] = mixed.to_array();
        }
    }

    // `transfer_active_uv_map_string`: when destination had no active UV map,
    // match source's active UV map name if present, else pick the first UV map.
    if dst_active.is_none() && !dst_layers.is_empty() {
        dst_active = src_active
            .and_then(|sa| {
                let sname = &src_layers[sa].name;
                dst_layers.iter().position(|l| &l.name == sname)
            })
            .or(Some(0));
    }

    // Commit updated UV maps back to `out.uv_maps`, `out.float2_attributes`, and `out.uvs`.
    let non_corner_f2: Vec<Float2Attribute> = out
        .float2_attributes
        .iter()
        .filter(|a| a.domain != MeshDomain::Corner)
        .cloned()
        .collect();
    out.uv_maps.clear();
    out.float2_attributes = non_corner_f2;
    for layer in dst_layers {
        let arc: Arc<[[f32; 2]]> = layer.values.into();
        let attr = Float2Attribute {
            name: layer.name,
            domain: MeshDomain::Corner,
            values: arc,
        };
        out.uv_maps.push(attr.clone());
        out.float2_attributes.push(attr);
    }
    if let Some(act) = dst_active
        && let Some(active_layer) = out.uv_maps.get(act)
    {
        out.uvs = active_layer.values.clone();
    }
}

fn transfer_custom_normals(
    xform: &SpaceXform,
    src_lnors: &[[f32; 3]],
    dst_lnors_init: &[[f32; 3]],
    out: &mut Mesh,
    lmap: &[RemapEntry],
    loop_mask: Option<&[f32]>,
    settings: &Settings,
) {
    let corners = out.corner_verts.len();
    if corners == 0 || src_lnors.is_empty() || dst_lnors_init.len() != corners {
        return;
    }
    // Blender starts with a zeroed temporary layer unless the mix needs
    // existing normals. Baking fills remaining zeros from the old layer.
    let keep_current = settings.mix_factor != 1.0 || loop_mask.is_some();
    let mut dst_normals: Vec<[f32; 3]> =
        if keep_current { dst_lnors_init.to_vec() } else { vec![[0.0; 3]; corners] };
    for (c_dst, entry) in lmap.iter().enumerate() {
        let (indices, weights) = entry.as_slices();
        if indices.is_empty() {
            continue;
        }
        let factor = settings.mix_factor * loop_mask.map_or(1.0, |m| m[c_dst]);
        let mut accum = Vec3::ZERO;
        for (&c_src, &w) in indices.iter().zip(weights) {
            accum += Vec3::from(src_lnors[c_src]) * w;
        }
        let src_unit = accum.normalize_or_zero();
        if src_unit.length_squared() == 0.0 {
            continue;
        }
        let in_dst = xform.normal_to_dst(src_unit);
        if in_dst.length_squared() == 0.0 {
            continue;
        }
        let cur_dst = Vec3::from(dst_normals[c_dst]).normalize_or_zero();
        let mixed = if cur_dst != Vec3::ZERO {
            mix_normal(cur_dst, in_dst, settings.mix_mode, factor)
        } else {
            match settings.mix_mode {
                CDT_MIX_SUB => -in_dst,
                CDT_MIX_MUL => Vec3::ZERO,
                _ => in_dst,
            }
        };
        dst_normals[c_dst] = mixed.normalize_or_zero().to_array();
    }
    for (normal, &previous) in dst_normals.iter_mut().zip(dst_lnors_init) {
        if *normal == [0.0; 3] { *normal = previous; }
    }
    out.custom_normals = Some(CustomNormals::Float(MeshDomain::Corner, dst_normals));
}

fn transfer_sharp_face(src_mesh: &Mesh, out: &mut Mesh, pmap: &[RemapEntry]) {
    let dst_faces = out.face_count();
    if dst_faces == 0 || src_mesh.face_count() == 0 {
        return;
    }
    if out.sharp_face.len() != dst_faces {
        out.sharp_face.resize(dst_faces, false);
    }
    for (f_dst, entry) in pmap.iter().enumerate() {
        let (indices, weights) = entry.as_slices();
        if indices.is_empty() {
            continue;
        }
        // CD_PROP_BOOL interpolates by OR and has no copyvalue mixing callback.
        out.sharp_face[f_dst] = indices.iter().zip(weights).any(|(&f_src, &w)| {
            w > 0.0 && src_mesh.sharp_face.get(f_src).copied().unwrap_or(false)
        });
    }
}

fn transfer_materials(
    src_mesh: &Mesh,
    out: &mut Mesh,
    pmap: &[RemapEntry],
    face_mask: Option<&[f32]>,
    settings: &Settings,
) {
    let dst_faces = out.face_count();
    if dst_faces == 0 || src_mesh.face_count() == 0 {
        return;
    }
    if out.material_indices.len() != dst_faces {
        out.material_indices.resize(dst_faces, 0);
    }
    for (f_dst, entry) in pmap.iter().enumerate() {
        let (indices, weights) = entry.as_slices();
        if indices.is_empty() {
            continue;
        }
        let mask_w = face_mask.map_or(1.0, |m| m[f_dst]);
        let factor = settings.mix_factor * mask_w;
        if face_mask.is_some() && mask_w <= 0.0 {
            continue;
        }
        // Generic non-interpolated data picks highest-weighted source polygon.
        let mut best_idx = indices[0];
        let mut best_w = weights[0];
        for (&f_src, &w) in indices.iter().zip(weights).skip(1) {
            if w > best_w {
                best_w = w;
                best_idx = f_src;
            }
        }
        let src_mat = src_mesh
            .material_indices
            .get(best_idx)
            .copied()
            .unwrap_or(0)
            .max(0);
        let dst_mat = out.material_indices[f_dst].max(0);
        let next_mat = match settings.mix_mode {
            CDT_MIX_NOMIX => src_mat,
            CDT_MIX_TRANSFER => {
                if factor >= 0.5 {
                    src_mat
                } else {
                    dst_mat
                }
            }
            CDT_MIX_REPLACE_ABOVE_THRESHOLD => {
                if (dst_mat as f32) >= factor {
                    src_mat
                } else {
                    dst_mat
                }
            }
            CDT_MIX_REPLACE_BELOW_THRESHOLD => {
                if (dst_mat as f32) <= factor {
                    src_mat
                } else {
                    dst_mat
                }
            }
            _ => interp_float_do(settings.mix_mode, dst_mat as f32, src_mat as f32, factor)
                .round()
                .max(0.0) as i32,
        };
        out.material_indices[f_dst] = next_mat;
    }
}

/// Evaluate a `DATA_TRANSFER` modifier on `mesh`.
pub(super) fn apply(
    file: &Blend<'_>,
    owner: &Object,
    old: u64,
    mesh: &Mesh,
    remaining: &mut usize,
    nodes: &super::nodes_mesh::NodesContext,
) -> Option<Mesh> {
    let raw = file.get(old)?;
    let settings = decode(raw)?;
    if settings.source_old == 0 {
        // Unset source object: modifier is disabled in Blender (`is_disabled`).
        return Some(mesh.clone());
    }
    if settings.source_old == owner.old {
        return None;
    }
    let target = file.object(settings.source_old)?;
    if target.ty != ObjectType::Mesh {
        return Some(mesh.clone());
    }
    if settings.data_types == 0 {
        return Some(mesh.clone());
    }
    if !validate_mesh(mesh) {
        return None;
    }

    let xform = if settings.use_object_transform {
        let owner_world = nodes
            .worlds
            .get(&owner.old)
            .copied()
            .or_else(|| file.object_world(owner.old).map(|m| Mat4::from_cols_array_2d(&m)))?;
        let target_world = nodes
            .worlds
            .get(&target.old)
            .copied()
            .or_else(|| file.object_world(target.old).map(|m| Mat4::from_cols_array_2d(&m)))?;
        SpaceXform::from_worlds(owner_world, target_world)?
    } else {
        SpaceXform::identity()
    };

    let target_data = file.get(target.data).filter(|v| v.ty() == "Mesh")?;
    let src_has_stack = target
        .modifiers
        .iter()
        .any(|m| m.show_render && !super::skip_in_stack(&m.kind))
        || target_data.ptr("key") != 0;
    let src_mesh = if src_has_stack {
        super::target_mesh(file, settings.source_old, remaining, nodes).ok()?
    } else {
        let points =
            usize::try_from(target_data.int("verts_num").max(target_data.int("totvert"))).ok()?;
        let corners = usize::try_from(
            target_data
                .int("corners_num")
                .max(target_data.int("totloop")),
        )
        .ok()?;
        let dst_work = mesh.positions.len().max(mesh.corner_verts.len());
        let work = points.checked_add(corners)?.checked_add(dst_work)?;
        charge(remaining, work).ok()?;
        file.mesh(target.data).ok()?
    };

    let mut out = transfer(file, owner, &target, mesh, &src_mesh, &settings, xform)?;
    // `data_transfer_dtdata_type_postprocess`: the vectors become fan-space custom
    // normals, splitting fans with sharp edges where the source disagrees.
    if settings.data_types & DT_TYPE_LNOR != 0 {
        if let Some(CustomNormals::Float(MeshDomain::Corner, values)) = out.custom_normals.take() {
            super::stack_geometry::edges(&mut out).ok()?;
            let (encoded, sharp) = out.encode_corner_normals(&values, false).ok()?;
            out.set_layer(ba_blend::mesh::AttributeLayer::from_short_pairs(
                "custom_normal", MeshDomain::Corner, &encoded,
            ));
            out.set_layer(ba_blend::mesh::AttributeLayer::from_bools(
                "sharp_edge", MeshDomain::Edge, &sharp,
            ));
            out.custom_normals = Some(CustomNormals::Encoded(MeshDomain::Corner, encoded));
            out.sharp_edge = sharp;
        } else {
            out.custom_normals.clone_from(&mesh.custom_normals);
        }
    }
    Some(out)
}

fn transfer(
    file: &Blend<'_>, owner: &Object, target: &Object, mesh: &Mesh, src_mesh: &Mesh,
    settings: &Settings, xform: SpaceXform,
) -> Option<Mesh> {
    if !validate_mesh(src_mesh) {
        return None;
    }

    let want_vgroups = settings.data_types & DT_TYPE_MDEFORMVERT != 0;
    let want_uv = settings.data_types & DT_TYPE_UV != 0;
    let want_lnor = settings.data_types & DT_TYPE_LNOR != 0;
    let has_sharp = |old| file.get(old).and_then(|data| {
        crate::dom::NativeEngine::mesh_attribute_column(data, "sharp_face").ok().flatten()
    }).is_some();
    let want_sharp = settings.data_types & DT_TYPE_SHARP_FACE != 0
        && (src_mesh.sharp_face.iter().any(|&v| v) || has_sharp(target.data))
        && (settings.create_layers || has_sharp(owner.data));
    let want_mat = settings.data_types & DT_TYPE_MPOLY != 0;
    let want_vert_layers = settings.data_types & DT_TYPES_VERT_LAYERS != 0;
    let want_corner_colors = settings.data_types & DT_TYPES_CORNER_COLORS != 0;
    let want_corners = want_uv || want_lnor || want_corner_colors;
    let want_freestyle_face = settings.data_types & DT_TYPE_FREESTYLE_FACE != 0;

    let need_surface = ((want_vgroups || want_vert_layers)
        && matches!(
            settings.vmap_mode,
            MREMAP_MODE_VERT_FACE_NEAREST
                | MREMAP_MODE_VERT_POLYINTERP_NEAREST
                | MREMAP_MODE_VERT_POLYINTERP_VNORPROJ
        ))
        || (want_corners
            && matches!(
                settings.lmap_mode,
                MREMAP_MODE_LOOP_POLY_NEAREST
                    | MREMAP_MODE_LOOP_POLYINTERP_NEAREST
                    | MREMAP_MODE_LOOP_POLYINTERP_LNORPROJ
            ))
        || ((want_sharp || want_mat || want_freestyle_face)
            && settings.pmap_mode != MREMAP_MODE_TOPOLOGY);

    let src_surface = if need_surface && src_mesh.face_count() > 0 {
        Some(SrcSurface::build(&src_mesh)?)
    } else {
        None
    };

    // Extract per-vertex mask weights BEFORE mutating `out.weights` so transferring
    // into the masking vertex group itself uses the pre-transfer mask weights, matching Blender.
    let vert_mask = extract_vert_mask(mesh, &settings.defgrp_name, settings.invert_vgroup);
    let loop_mask = if want_corners
        && let Some(vm) = vert_mask.as_deref()
    {
        Some(
            mesh.corner_verts
                .iter()
                .map(|&v| vm[v as usize])
                .collect::<Vec<f32>>(),
        )
    } else {
        None
    };
    let face_mask = if (want_sharp || want_mat)
        && let Some(vm) = vert_mask.as_deref()
    {
        let mut fm = Vec::with_capacity(mesh.face_count());
        for w in mesh.face_offsets.windows(2) {
            let s = w[0] as usize;
            let e = w[1] as usize;
            let sum: f32 = mesh.corner_verts[s..e]
                .iter()
                .map(|&v| vm[v as usize])
                .sum();
            fm.push(sum / ((e - s) as f32));
        }
        Some(fm)
    } else {
        None
    };

    let mut out = mesh.clone();
    let mut corner_map = None;

    let vert_map = (want_vgroups || want_vert_layers).then(|| {
        remap_vertices(
            settings.vmap_mode,
            &xform,
            settings.max_distance,
            settings.ray_radius,
            mesh,
            src_mesh,
            src_surface.as_ref(),
        )
    });
    if want_vgroups
        && let Some(vmap) = &vert_map
    {
        transfer_vgroups(
            file,
            owner,
            &target,
            &src_mesh,
            &mut out,
            vmap,
            vert_mask.as_deref(),
            &settings,
        );
    }

    if want_corners {
        let src_lnors = if want_lnor || settings.lmap_mode == MREMAP_MODE_LOOP_NEAREST_LOOPNOR {
            Some(compute_corner_normals(&src_mesh, &super::super::geometry::face_normals(&src_mesh, 1))?)
        } else {
            None
        };
        let dst_lnors = if want_lnor
            || matches!(
                settings.lmap_mode,
                MREMAP_MODE_LOOP_NEAREST_LOOPNOR | MREMAP_MODE_LOOP_POLYINTERP_LNORPROJ
            ) {
            Some(compute_corner_normals(mesh, &super::super::geometry::face_normals(mesh, 1))?)
        } else {
            None
        };
        let (src_fnors, dst_fnors) = if settings.lmap_mode == MREMAP_MODE_LOOP_NEAREST_POLYNOR {
            (compute_face_normals(&src_mesh), compute_face_normals(mesh))
        } else {
            (Vec::new(), Vec::new())
        };

        // Blender builds one corner map for the first corner layer type it
        // processes, so only UVs without custom normals use the UV islands.
        let islands = if want_uv && !want_lnor {
            uv_islands::remap(file.get(target.data), settings, &xform, mesh, src_mesh, src_surface.as_ref(),
                &src_fnors, src_lnors.as_deref(), &dst_fnors, dst_lnors.as_deref())
        } else { None };
        let lmap = islands.unwrap_or_else(|| remap_loops(
            settings.lmap_mode,
            &xform,
            settings.max_distance,
            settings.ray_radius,
            mesh,
            &src_mesh,
            src_surface.as_ref(),
            &src_fnors,
            src_lnors.as_deref(),
            &dst_fnors,
            dst_lnors.as_deref(),
        ));

        if want_lnor
            && let (Some(slnors), Some(dlnors)) = (src_lnors.as_deref(), dst_lnors.as_deref())
        {
            transfer_custom_normals(
                &xform,
                slnors,
                dlnors,
                &mut out,
                &lmap,
                loop_mask.as_deref(),
                &settings,
            );
        }
        if want_uv {
            transfer_uvs(
                file,
                &src_mesh,
                &mut out,
                &lmap,
                loop_mask.as_deref(),
                &settings,
            );
        }
        corner_map = Some(lmap);
    }

    if let Some(vmap) = &vert_map {
        transfer_colors(file, owner, target, src_mesh, &mut out, MeshDomain::Point, vmap,
            vert_mask.as_deref(), settings);
        for (kind, name) in [(DT_TYPE_BWEIGHT_VERT, "bevel_weight_vert")] {
            if settings.data_types & kind != 0 {
                transfer_float_layer(src_mesh, &mut out, MeshDomain::Point, name, vmap);
            }
        }
        if settings.data_types & DT_TYPE_SKIN != 0 {
            transfer_skin_radius(src_mesh, &mut out, vmap, vert_mask.as_deref(), settings);
        }
    }
    if let Some(lmap) = &corner_map {
        transfer_colors(file, owner, target, src_mesh, &mut out, MeshDomain::Corner, lmap,
            loop_mask.as_deref(), settings);
    }
    if settings.data_types & DT_TYPES_EDGE_LAYERS != 0 {
        transfer_edge_layers(file, owner, target, mesh, src_mesh, &mut out, settings, &xform)?;
    }

    if want_sharp || want_mat || want_freestyle_face {
        // If `out` carries tangent-space encoded custom normals that were not replaced by
        // `DT_TYPE_LNOR`, resolve them into explicit corner float normals before mutating
        // `sharp_face` so changing face smoothness does not corrupt existing split fans.
        if want_sharp
            && !want_lnor
            && matches!(
                &out.custom_normals,
                Some(CustomNormals::Encoded(MeshDomain::Corner, pairs))
                    if pairs.iter().any(|p| *p != [0, 0])
            )
        {
            let fnors = super::super::geometry::face_normals(&out, 1);
            let resolved = compute_corner_normals(&out, &fnors)?;
            out.custom_normals = Some(CustomNormals::Float(MeshDomain::Corner, resolved));
        }

        let dst_fnors = if matches!(
            settings.pmap_mode,
            MREMAP_MODE_POLY_NOR | MREMAP_MODE_POLY_POLYINTERP_PNORPROJ
        ) {
            compute_face_normals(mesh)
        } else {
            Vec::new()
        };
        let pmap = remap_polys(
            settings.pmap_mode,
            &xform,
            settings.max_distance,
            settings.ray_radius,
            mesh,
            &src_mesh,
            src_surface.as_ref(),
            &dst_fnors,
        );
        if want_sharp {
            transfer_sharp_face(src_mesh, &mut out, &pmap);
        }
        if want_mat {
            transfer_materials(&src_mesh, &mut out, &pmap, face_mask.as_deref(), &settings);
        }
        if want_freestyle_face {
            transfer_bool_layer(src_mesh, &mut out, MeshDomain::Face, "freestyle_face", &pmap);
        }
    }

    Some(out)
}

fn has_attribute(file: &Blend<'_>, data: u64, name: &str) -> bool {
    file.get(data).and_then(|data| {
        crate::dom::NativeEngine::mesh_attribute_column(data, name).ok().flatten()
    }).is_some()
}

fn find_layer(mesh: &Mesh, domain: MeshDomain, name: &str, data_type: i16) -> Option<usize> {
    mesh.layers.iter().position(|l| l.domain == domain && l.data_type == data_type && l.name == name)
}

/// `layerInterp_propbool`: any source with a positive weight. Bool layers have no
/// mix callback, so the mix mode and factor do not apply.
fn mapped_bools(source: &[bool], out: &mut [bool], map: &[RemapEntry]) {
    for (value, entry) in out.iter_mut().zip(map) {
        let (indices, weights) = entry.as_slices();
        if !indices.is_empty() {
            *value = indices.iter().zip(weights).any(|(&i, &w)| w > 0.0 && source[i]);
        }
    }
}

/// `layerInterp_propFloat`; float layers also have no mix callback.
fn mapped_floats(source: &[f32], out: &mut [f32], map: &[RemapEntry]) {
    for (value, entry) in out.iter_mut().zip(map) {
        let (indices, weights) = entry.as_slices();
        if !indices.is_empty() {
            *value = indices.iter().zip(weights).map(|(&i, &w)| source[i] * w).sum();
        }
    }
}

/// The modifier only writes layers the destination already has.
fn transfer_bool_layer(src: &Mesh, out: &mut Mesh, domain: MeshDomain, name: &str, map: &[RemapEntry]) {
    let (Some(from), Some(to)) = (find_layer(src, domain, name, 0), find_layer(out, domain, name, 0))
    else { return };
    let source = src.layers[from].bools();
    let mut values = out.layers[to].bools();
    mapped_bools(&source, &mut values, map);
    out.layers[to] = ba_blend::mesh::AttributeLayer::from_bools(name, domain, &values);
}

fn transfer_float_layer(src: &Mesh, out: &mut Mesh, domain: MeshDomain, name: &str, map: &[RemapEntry]) {
    let (Some(from), Some(to)) = (find_layer(src, domain, name, 5), find_layer(out, domain, name, 5))
    else { return };
    let source = src.layers[from].floats();
    let mut values = out.layers[to].floats();
    mapped_floats(&source, &mut values, map);
    out.layers[to] = ba_blend::mesh::AttributeLayer::from_floats(name, domain, &values);
}

fn transfer_skin_radius(
    src: &Mesh, out: &mut Mesh, map: &[RemapEntry], mask: Option<&[f32]>, settings: &Settings,
) {
    let named = |a: &Float2Attribute| a.domain == MeshDomain::Point && a.name == "skin_modifier_radius";
    let (Some(from), Some(to)) = (
        src.float2_attributes.iter().find(|a| named(a)),
        out.float2_attributes.iter().position(named),
    ) else { return };
    let mut values = out.float2_attributes[to].values.to_vec();
    for (i, (value, entry)) in values.iter_mut().zip(map).enumerate() {
        let (indices, weights) = entry.as_slices();
        if indices.is_empty() { continue; }
        let mut mixed = Vec2::ZERO;
        for (&s, &w) in indices.iter().zip(weights) { mixed += Vec2::from(from.values[s]) * w; }
        let factor = settings.mix_factor * mask.map_or(1.0, |m| m[i]);
        *value = if settings.mix_mode == CDT_MIX_NOMIX { mixed }
            else { Vec2::from(*value).lerp(mixed, factor) }.to_array();
    }
    out.float2_attributes[to].values = values.into();
}

/// `data_transfer_layersmapping_add_item_attr` over the edge domain. Typed
/// evaluated columns (sharp, crease) are written beside their generic layers.
fn transfer_edge_layers(
    file: &Blend<'_>, owner: &Object, target: &Object, mesh: &Mesh, src: &Mesh, out: &mut Mesh,
    settings: &Settings, xform: &SpaceXform,
) -> Option<()> {
    let mode = edge_mapping(settings.emap_mode)?;
    if src.edges.is_empty() || mesh.edges.is_empty() || (mode == "TOPOLOGY" && src.edges.len() != mesh.edges.len()) {
        return Some(());
    }
    let map = remap_edges(mode, xform, settings.max_distance, settings.ray_radius, mesh, src);
    let count = mesh.edges.len();
    if settings.data_types & DT_TYPE_SHARP_EDGE != 0
        && src.sharp_edge.len() == src.edges.len()
        && (src.sharp_edge.contains(&true) || has_attribute(file, target.data, "sharp_edge"))
        && (out.sharp_edge.contains(&true) || has_attribute(file, owner.data, "sharp_edge"))
    {
        out.sharp_edge.resize(count, false);
        mapped_bools(&src.sharp_edge, &mut out.sharp_edge, &map);
    }
    if settings.data_types & DT_TYPE_SEAM != 0 {
        transfer_bool_layer(src, out, MeshDomain::Edge, "uv_seam", &map);
    }
    if settings.data_types & DT_TYPE_FREESTYLE_EDGE != 0 {
        transfer_bool_layer(src, out, MeshDomain::Edge, "freestyle_edge", &map);
    }
    if settings.data_types & DT_TYPE_BWEIGHT_EDGE != 0 {
        transfer_float_layer(src, out, MeshDomain::Edge, "bevel_weight_edge", &map);
    }
    if settings.data_types & DT_TYPE_CREASE != 0 {
        transfer_float_layer(src, out, MeshDomain::Edge, "crease_edge", &map);
        if src.crease_edges.len() == src.edges.len() && out.crease_edges.len() == count {
            mapped_floats(&src.crease_edges, &mut out.crease_edges, &map);
        }
    }
    Some(())
}

/// Which (source, destination) colour layers of one storage type exchange data
/// when no layer may be created.
fn color_layer_pairs(
    source: &[&str], dest: &[&str], from: i32, to: i32, source_active: &str, dest_active: &str,
) -> Vec<(usize, usize)> {
    let at = |names: &[&str], name: &str| names.iter().position(|&n| n == name);
    if from == DT_LAYERS_ALL_SRC {
        return match to {
            DT_LAYERS_INDEX_DST => (0..source.len().min(dest.len())).map(|i| (i, i)).collect(),
            DT_LAYERS_NAME_DST => (0..source.len()).filter_map(|i| Some((i, at(dest, source[i])?))).collect(),
            _ => Vec::new(),
        };
    }
    let index = match from {
        DT_LAYERS_ACTIVE_SRC => at(source, source_active),
        i if i >= 0 && (i as usize) < source.len() => Some(i as usize),
        _ => None,
    };
    let Some(i) = index else { return Vec::new() };
    let j = match to {
        DT_LAYERS_ACTIVE_DST => at(dest, dest_active),
        DT_LAYERS_INDEX_DST => (i < dest.len()).then_some(i),
        DT_LAYERS_NAME_DST => at(dest, source[i]),
        j if j >= 0 => ((j as usize) < dest.len()).then_some(j as usize),
        _ => None,
    };
    j.map(|j| vec![(i, j)]).unwrap_or_default()
}

fn srgb_to_linear(value: u8) -> f32 {
    let v = f32::from(value) / 255.0;
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

/// Modifier colour transfer for one domain: float and byte layers separately.
fn transfer_colors(
    file: &Blend<'_>, owner: &Object, target: &Object, src: &Mesh, out: &mut Mesh, domain: MeshDomain,
    map: &[RemapEntry], mask: Option<&[f32]>, settings: &Settings,
) {
    let (kinds, slot) = if domain == MeshDomain::Point {
        ([(DT_TYPE_MPROPCOL_VERT, 10), (DT_TYPE_MLOOPCOL_VERT, 9)], DT_MULTILAYER_INDEX_VCOL_VERT)
    } else {
        ([(DT_TYPE_MPROPCOL_LOOP, 10), (DT_TYPE_MLOOPCOL_LOOP, 9)], DT_MULTILAYER_INDEX_VCOL_LOOP)
    };
    let active = |data: u64| file.get(data).map_or("", |data| data.string("active_color_attribute"));
    for (kind, data_type) in kinds {
        if settings.data_types & kind == 0 { continue; }
        let layers = |mesh: &Mesh| -> Vec<usize> {
            (0..mesh.layers.len())
                .filter(|&i| mesh.layers[i].domain == domain && mesh.layers[i].data_type == data_type)
                .collect()
        };
        let (from, to) = (layers(src), layers(out));
        let pairs = color_layer_pairs(
            &from.iter().map(|&i| src.layers[i].name.as_str()).collect::<Vec<_>>(),
            &to.iter().map(|&i| out.layers[i].name.as_str()).collect::<Vec<_>>(),
            settings.layers_select_src[slot], settings.layers_select_dst[slot],
            active(target.data), active(owner.data),
        );
        for (i, j) in pairs {
            let (source, dest) = (&src.layers[from[i]].data, &out.layers[to[j]].data);
            let stride = if data_type == 9 { 4 } else { 16 };
            let mut bytes = dest.to_vec();
            let mut linear = Vec::with_capacity(bytes.len() / stride);
            for (element, value) in bytes.chunks_exact_mut(stride).enumerate() {
                let (indices, weights) = map.get(element).map_or((&[][..], &[][..]), RemapEntry::as_slices);
                let factor = settings.mix_factor * mask.map_or(1.0, |m| m[element]);
                if data_type == 9 {
                    let mut color: [u8; 4] = [value[0], value[1], value[2], value[3]];
                    if !indices.is_empty() {
                        let mut sum = [0.0f32; 4];
                        for (&s, &w) in indices.iter().zip(weights) {
                            for c in 0..4 { sum[c] += f32::from(source[s * 4 + c]) * w; }
                        }
                        let mixed = sum.map(|v| v.round().clamp(0.0, 255.0) as u8);
                        color = mix_transfer_byte_color(color, mixed, settings.mix_mode, factor);
                        value.copy_from_slice(&color);
                    }
                    linear.push([srgb_to_linear(color[0]), srgb_to_linear(color[1]),
                        srgb_to_linear(color[2]), f32::from(color[3]) / 255.0]);
                } else {
                    let read = |data: &[u8], at: usize| {
                        f32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
                    };
                    let mut color: [f32; 4] = std::array::from_fn(|c| read(value, c * 4));
                    if !indices.is_empty() {
                        let mut sum = [0.0f32; 4];
                        for (&s, &w) in indices.iter().zip(weights) {
                            for c in 0..4 { sum[c] += read(source, s * 16 + c * 4) * w; }
                        }
                        color = mix_transfer_color(color, sum, settings.mix_mode, factor);
                        for c in 0..4 { value[c * 4..c * 4 + 4].copy_from_slice(&color[c].to_le_bytes()); }
                    }
                    linear.push(color);
                }
            }
            let name = out.layers[to[j]].name.clone();
            out.layers[to[j]].data = bytes.into();
            if let Some(color) = out.colors.iter_mut().find(|c| c.domain == domain && c.name == name) {
                color.values = linear;
            }
        }
    }
}

fn mix_transfer_color(dst: [f32; 4], src: [f32; 4], mode: i64, factor: f32) -> [f32; 4] {
    let brightness = (dst[0] + dst[1] + dst[2]) / 3.0;
    if mode == CDT_MIX_REPLACE_ABOVE_THRESHOLD { return if brightness < factor { dst } else { src }; }
    if mode == CDT_MIX_REPLACE_BELOW_THRESHOLD { return if brightness > factor { dst } else { src }; }
    if mode == CDT_MIX_NOMIX { return src; }
    let next = if src[3] == 0.0 && matches!(mode, CDT_MIX_MIX | CDT_MIX_ADD | CDT_MIX_SUB | CDT_MIX_MUL) {
        dst
    } else {
        std::array::from_fn(|i| match mode {
            CDT_MIX_MIX => (1.0 - src[3]) * dst[i] + src[i],
            CDT_MIX_ADD if i < 3 => dst[i] + src[i] * dst[3],
            CDT_MIX_SUB if i < 3 => (dst[i] - src[i] * dst[3]).max(0.0),
            CDT_MIX_MUL if i < 3 => (1.0 - src[3]) * dst[i] + dst[i] * src[i] * dst[3],
            CDT_MIX_ADD | CDT_MIX_SUB | CDT_MIX_MUL => dst[i],
            _ => src[i],
        })
    };
    std::array::from_fn(|i| (1.0 - factor) * dst[i] + factor * next[i])
}

fn byte_transfer_color(linear: [f32; 4]) -> [u8; 4] {
    std::array::from_fn(|i| {
        let value = linear[i];
        let value = if i == 3 { value } else if value <= 0.0031308 {
            12.92 * value
        } else {
            1.055 * value.powf(1.0 / 2.4) - 0.055
        };
        (255.0 * value).round().clamp(0.0, 255.0) as u8
    })
}

fn mix_transfer_byte_color(dst: [u8; 4], src: [u8; 4], mode: i64, factor: f32) -> [u8; 4] {
    let brightness = (f32::from(dst[0]) + f32::from(dst[1]) + f32::from(dst[2])) / 3.0;
    if mode == CDT_MIX_REPLACE_ABOVE_THRESHOLD { return if brightness < factor { dst } else { src }; }
    if mode == CDT_MIX_REPLACE_BELOW_THRESHOLD { return if brightness > factor { dst } else { src }; }
    if mode == CDT_MIX_NOMIX { return src; }
    let a = dst.map(i32::from);
    let b = src.map(i32::from);
    let opacity = b[3];
    let transparency = 255 - opacity;
    let div = |n: i32, d: i32| (n + d / 2) / d;
    let next: [i32; 4] = if opacity == 0 && matches!(mode, CDT_MIX_MIX | CDT_MIX_ADD | CDT_MIX_SUB | CDT_MIX_MUL) {
        a
    } else {
        let over_alpha = transparency * a[3] + opacity * 255;
        std::array::from_fn(|i| match mode {
            CDT_MIX_MIX if i < 3 => div(transparency * a[3] * a[i] + opacity * 255 * b[i], over_alpha),
            CDT_MIX_MIX => div(over_alpha, 255),
            CDT_MIX_ADD if i < 3 => div(a[i] * 255 + b[i] * opacity, 255).min(255),
            CDT_MIX_SUB if i < 3 => div(a[i] * 255 - b[i] * opacity, 255).max(0),
            CDT_MIX_MUL if i < 3 => div((transparency * 255 + opacity * b[i]) * a[i], 255 * 255),
            CDT_MIX_ADD | CDT_MIX_SUB | CDT_MIX_MUL => a[i],
            _ => b[i],
        })
    };
    let t = (255.0 * factor) as i32;
    let weight_a = (255 - t) * a[3];
    let weight_b = t * next[3];
    let alpha = weight_a + weight_b;
    if alpha == 0 { return [dst[0], dst[1], dst[2], 0]; }
    std::array::from_fn(|i| if i == 3 {
        div(alpha, 255) as u8
    } else {
        div(weight_a * a[i] + weight_b * next[i], alpha) as u8
    })
}

/// Native editor data-transfer settings; the modifier and operator share remapping and mixing.
pub struct MeshDataTransfer<'a> {
    pub data_type: &'a str,
    pub vert_map: &'a str,
    pub edge_map: &'a str,
    pub loop_map: &'a str,
    pub poly_map: &'a str,
    pub create_layers: bool,
    pub automatic: bool,
    pub world: bool,
    pub max_distance: Option<f32>,
    pub ray_radius: f32,
    pub islands_precision: f32,
    pub src_layer: &'a str,
    pub src_layer_index: Option<i32>,
    pub dst_layer: &'a str,
    pub mix_mode: &'a str,
    pub mix_factor: f32,
}

fn transfer_color_layers<'a>(
    mesh: &'a Mesh, attrs: &[crate::dom::MeshAttributeInfo], domain: &str,
) -> [Vec<&'a ba_blend::mesh::ColorAttribute>; 2] {
    let layers = mesh.colors.iter().filter(|color| color.domain.as_str() == domain);
    let metadata: rustc_hash::FxHashMap<_, _> = attrs.iter().filter(|a| a.domain == domain)
        .map(|a| (a.name.as_str(), a.data_type)).collect();
    let carrier_name = |name: &'a str| {
        [".ba_pf.", ".ba_pv.", ".ba_pi.", ".ba_pb."].into_iter().find_map(|prefix| name.strip_prefix(prefix))
    };
    let carriers: rustc_hash::FxHashSet<_> = layers.clone().filter_map(|color| carrier_name(&color.name)).collect();
    let mut output = [Vec::new(), Vec::new()];
    for color in layers {
        if carrier_name(&color.name).is_some() { continue; }
        let index = match metadata.get(color.name.as_str()).copied() {
            Some("BYTE_COLOR") => 1,
            Some("FLOAT_COLOR") => 0,
            _ if !carriers.contains(color.name.as_str()) => 0,
            _ => continue,
        };
        output[index].push(color);
    }
    output
}

impl crate::dom::NativeEngine {
    pub fn transfer_mesh_layer_index(
        &self, object: crate::dom::Handle, data_type: &str, name: &str, warnings: &mut Vec<String>,
    ) -> crate::dom::Result<i32> {
        let record = self.value(object)?;
        let index = match data_type {
            "VGROUP_WEIGHTS" => record.follow("data").into_iter().flat_map(|mesh| mesh.list("vertex_group_names"))
                .chain(record.list("defbase")).position(|layer| layer.string("name") == name),
            "UV" => self.object_polygon_columns(object, true, warnings, None)?
                .and_then(|read| read.mesh.uv_maps.iter().position(|layer| layer.name == name)),
            // The operator's 5.3 RNA enum still enumerates legacy CustomData color
            // layers, not the migrated attributes used by transfer itself.
            "COLOR_VERTEX" | "COLOR_CORNER" => None,
            _ => None,
        };
        index.and_then(|index| i32::try_from(index).ok()).ok_or_else(||
            crate::dom::ShimError::value(format!("'{name}' is not a source layer for {data_type}")))
    }

    pub fn transfer_mesh_data(
        &mut self, source: crate::dom::Handle, dest: crate::dom::Handle,
        options: &MeshDataTransfer<'_>, warnings: &mut Vec<String>,
    ) -> crate::dom::Result<()> {
        use crate::dom::{MeshAttributeDomain as Domain, MeshAttributeType as Type, MeshAttributeValues as Values, ShimError};
        let single = match options.data_type {
            "BEVEL_WEIGHT_VERT" => Some(("bevel_weight_vert", Domain::Point, Type::Float)),
            "SHARP_EDGE" => Some(("sharp_edge", Domain::Edge, Type::Bool)),
            "SEAM" => Some(("uv_seam", Domain::Edge, Type::Bool)),
            "CREASE" => Some(("crease_edge", Domain::Edge, Type::Float)),
            "BEVEL_WEIGHT_EDGE" => Some(("bevel_weight_edge", Domain::Edge, Type::Float)),
            "FREESTYLE_EDGE" => Some(("freestyle_edge", Domain::Edge, Type::Bool)),
            "FREESTYLE_FACE" => Some(("freestyle_face", Domain::Face, Type::Bool)),
            _ => None,
        };
        let color = match options.data_type {
            "COLOR_VERTEX" => Some(Domain::Point),
            "COLOR_CORNER" => Some(Domain::Corner),
            _ => None,
        };
        let data_types = match options.data_type {
            "VGROUP_WEIGHTS" => DT_TYPE_MDEFORMVERT,
            "UV" => DT_TYPE_UV,
            "CUSTOM_NORMAL" => DT_TYPE_LNOR,
            "SMOOTH" => DT_TYPE_SHARP_FACE,
            _ if single.is_some() || color.is_some() => 0,
            other => return Err(ShimError::unsupported(format!("data_type={other}: unsupported transfer data"))),
        };
        let vmap_mode = match options.vert_map {
            "TOPOLOGY" => MREMAP_MODE_TOPOLOGY,
            "NEAREST" => MREMAP_MODE_VERT_NEAREST,
            "EDGE_NEAREST" => MREMAP_MODE_VERT_EDGE_NEAREST,
            "EDGEINTERP_NEAREST" => MREMAP_MODE_VERT_EDGEINTERP_NEAREST,
            "POLY_NEAREST" => MREMAP_MODE_VERT_FACE_NEAREST,
            "POLYINTERP_NEAREST" => MREMAP_MODE_VERT_POLYINTERP_NEAREST,
            "POLYINTERP_VNORPROJ" => MREMAP_MODE_VERT_POLYINTERP_VNORPROJ,
            other => return Err(ShimError::unsupported(format!("vert_mapping={other}"))),
        };
        let lmap_mode = match options.loop_map {
            "TOPOLOGY" => MREMAP_MODE_TOPOLOGY,
            "NEAREST_NORMAL" => MREMAP_MODE_LOOP_NEAREST_LOOPNOR,
            "NEAREST_POLYNOR" => MREMAP_MODE_LOOP_NEAREST_POLYNOR,
            "NEAREST_POLY" => MREMAP_MODE_LOOP_POLY_NEAREST,
            "POLYINTERP_NEAREST" => MREMAP_MODE_LOOP_POLYINTERP_NEAREST,
            "POLYINTERP_LNORPROJ" => MREMAP_MODE_LOOP_POLYINTERP_LNORPROJ,
            other => return Err(ShimError::unsupported(format!("loop_mapping={other}"))),
        };
        let pmap_mode = match options.poly_map {
            "TOPOLOGY" => MREMAP_MODE_TOPOLOGY,
            "NEAREST" => MREMAP_MODE_POLY_NEAREST,
            "NORMAL" => MREMAP_MODE_POLY_NOR,
            "POLYINTERP_PNORPROJ" => MREMAP_MODE_POLY_POLYINTERP_PNORPROJ,
            other => return Err(ShimError::unsupported(format!("poly_mapping={other}"))),
        };
        let src_layer = match if single.is_some() || data_types == DT_TYPE_SHARP_FACE || data_types == DT_TYPE_LNOR { "ACTIVE" } else { options.src_layer } {
            "ACTIVE" => DT_LAYERS_ACTIVE_SRC,
            "ALL" => DT_LAYERS_ALL_SRC,
            "BONE_SELECT" if data_types == DT_TYPE_MDEFORMVERT => DT_LAYERS_VGROUP_SRC_BONE_SELECT,
            "BONE_DEFORM" if data_types == DT_TYPE_MDEFORMVERT => DT_LAYERS_VGROUP_SRC_BONE_DEFORM,
            other => options.src_layer_index.ok_or_else(|| ShimError::value(format!("Invalid source layer '{other}'")))?,
        };
        let dst_layer = match if single.is_some() || data_types == DT_TYPE_SHARP_FACE || data_types == DT_TYPE_LNOR { "ACTIVE" } else { options.dst_layer } {
            "ACTIVE" => DT_LAYERS_ACTIVE_DST,
            "NAME" => DT_LAYERS_NAME_DST,
            "INDEX" => DT_LAYERS_INDEX_DST,
            other => return Err(ShimError::unsupported(format!("layers_select_dst={other}"))),
        };
        let mix_mode = match options.mix_mode {
            "REPLACE" => CDT_MIX_TRANSFER,
            "ABOVE_THRESHOLD" => CDT_MIX_REPLACE_ABOVE_THRESHOLD,
            "BELOW_THRESHOLD" => CDT_MIX_REPLACE_BELOW_THRESHOLD,
            "MIX" => CDT_MIX_MIX,
            "ADD" => CDT_MIX_ADD,
            "SUB" => CDT_MIX_SUB,
            "MUL" => CDT_MIX_MUL,
            other => return Err(ShimError::unsupported(format!("mix_mode={other}"))),
        };
        let settings = Settings {
            source_old: source.old(), data_types, vmap_mode, emap_mode: 0, lmap_mode, pmap_mode,
            max_distance: options.max_distance.map(f64::from), ray_radius: options.ray_radius,
            islands_precision: options.islands_precision,
            layers_select_src: [src_layer; 5],
            layers_select_dst: [dst_layer; 5], mix_mode, mix_factor: options.mix_factor,
            defgrp_name: String::new(), use_object_transform: options.world, invert_vgroup: false,
            create_layers: options.create_layers,
        };
        let src_mesh = self.object_polygon_mesh_in(source, true, warnings, None)?
            .ok_or_else(|| ShimError::missing("transfer source mesh"))?;
        let mesh = self.mesh_read(dest)?;
        let file = self.document();
        let owner = file.object(dest.old()).ok_or_else(|| ShimError::missing("transfer destination object"))?;
        let target = file.object(source.old()).ok_or_else(|| ShimError::missing("transfer source object"))?;
        let domain = if let Some((_, domain, _)) = single { domain }
            else if let Some(domain) = color { domain }
            else if data_types == DT_TYPE_MDEFORMVERT { Domain::Point }
            else if data_types == DT_TYPE_SHARP_FACE { Domain::Face }
            else { Domain::Corner };
        let topology = match domain {
            Domain::Point => vmap_mode == MREMAP_MODE_TOPOLOGY,
            Domain::Edge => options.edge_map == "TOPOLOGY",
            Domain::Face => pmap_mode == MREMAP_MODE_TOPOLOGY,
            Domain::Corner => lmap_mode == MREMAP_MODE_TOPOLOGY,
        };
        let xform = if topology && data_types != DT_TYPE_LNOR {
            SpaceXform::identity()
        } else if let Some(xform) = options.automatic.then(|| automatic_transfer_transform(&mesh, &src_mesh.mesh)).flatten() {
            xform
        } else if options.world || options.automatic {
            let dest = Mat4::from_cols_array(&self.object_world_matrix(dest)?);
            let source = Mat4::from_cols_array(&self.object_world_matrix(source)?);
            SpaceXform::from_worlds(dest, source)
                .ok_or_else(|| ShimError::value("transfer requires finite object transforms"))?
        } else { SpaceXform::identity() };
        let count = |mesh: &Mesh| match domain {
            Domain::Point => mesh.positions.len(),
            Domain::Edge => mesh.edges.len(),
            Domain::Face => mesh.face_count(),
            Domain::Corner => mesh.corner_verts.len(),
        };
        if topology && count(&mesh) != count(&src_mesh.mesh) {
            let label = match domain { Domain::Point => "vertices", Domain::Edge => "edges", Domain::Face => "faces", Domain::Corner => "face corners" };
            return Err(ShimError::value(format!("Source and destination meshes do not have the same number of {label}, 'Topology' mapping cannot be used in this case")));
        }
        if let Some((name, _, ty)) = single {
            use crate::dom::MeshAttributeColumn as Column;
            let src = &*src_mesh.mesh;
            let src_data = file.get(target.data).ok_or_else(|| ShimError::missing("transfer source mesh attributes"))?;
            let dst_data = file.get(owner.data).ok_or_else(|| ShimError::missing("transfer destination mesh attributes"))?;
            let dst_attrs = Self::mesh_attributes_from_data(dst_data)?;
            let have_dest = dst_attrs.iter().find(|attribute| attribute.name == name);
            let expected_type = if ty == Type::Bool { "BOOLEAN" } else { "FLOAT" };
            let expected_domain = match domain { Domain::Point => "POINT", Domain::Edge => "EDGE", Domain::Face => "FACE", Domain::Corner => "CORNER" };
            if have_dest.map_or(!options.create_layers, |attribute| attribute.domain != expected_domain || attribute.data_type != expected_type) {
                return Ok(());
            }
            let Some(source_values) = (match name {
                "sharp_edge" if src.sharp_edge.len() == src.edges.len() && !src.sharp_edge.is_empty() =>
                    Some(Column::Ints(src.sharp_edge.iter().copied().map(i32::from).collect())),
                "crease_edge" if src.crease_edges.len() == src.edges.len() && !src.crease_edges.is_empty() =>
                    Some(Column::Floats(src.crease_edges.clone())),
                _ => Self::mesh_attribute_column(src_data, name)?,
            }) else { return Ok(()); };
            let n = count(src);
            if match &source_values { Column::Floats(values) => values.len(), Column::Ints(values) => values.len() } != n {
                return Err(ShimError::unsupported(format!("evaluated source does not carry {name} on the mapped domain")));
            }
            if n == 0 || count(&mesh) == 0 { return Ok(()); }
            let surface = match domain {
                Domain::Point if matches!(vmap_mode, MREMAP_MODE_VERT_FACE_NEAREST | MREMAP_MODE_VERT_POLYINTERP_NEAREST | MREMAP_MODE_VERT_POLYINTERP_VNORPROJ) => SrcSurface::build(src),
                Domain::Face if !topology => SrcSurface::build(src),
                _ => None,
            };
            let map = match domain {
                Domain::Point => remap_vertices(vmap_mode, &xform, settings.max_distance, settings.ray_radius, &mesh, src, surface.as_ref()),
                Domain::Edge => remap_edges(options.edge_map, &xform, settings.max_distance, options.ray_radius, &mesh, src),
                Domain::Face => {
                    let normals = if matches!(pmap_mode, MREMAP_MODE_POLY_NOR | MREMAP_MODE_POLY_POLYINTERP_PNORPROJ) {
                        super::super::geometry::face_normals(&mesh, 1)
                    } else { Vec::new() };
                    remap_polys(pmap_mode, &xform, settings.max_distance, settings.ray_radius, &mesh, src, surface.as_ref(), &normals)
                }
                Domain::Corner => unreachable!("single-layer mappings have no corner domain"),
            };
            let dest_values = Self::mesh_attribute_column(dst_data, name)?;
            match (source_values, dest_values) {
                (Column::Floats(src), dst) if ty == Type::Float => {
                    let mut out = match dst { Some(Column::Floats(values)) => values, _ => vec![0.0; map.len()] };
                    for (val, entry) in out.iter_mut().zip(map) {
                        let (indices, weights) = entry.as_slices();
                        if !indices.is_empty() { *val = indices.iter().zip(weights).map(|(&i, &w)| src[i] * w).sum(); }
                    }
                    self.mesh_attribute_set(dest, name, domain, ty, Values::Floats(&out))?;
                }
                (Column::Ints(src), dst) if ty == Type::Bool => {
                    let mut out = match dst { Some(Column::Ints(values)) => values, _ => vec![0; map.len()] };
                    for (val, entry) in out.iter_mut().zip(map) {
                        let (indices, weights) = entry.as_slices();
                        if !indices.is_empty() { *val = i32::from(indices.iter().zip(weights).any(|(&i, &w)| src[i] != 0 && w > 0.0)); }
                    }
                    self.mesh_attribute_set(dest, name, domain, ty, Values::Ints(&out))?;
                }
                _ => (),
            }
            return Ok(());
        }
        if let Some(domain) = color {
            let src = &*src_mesh.mesh;
            let domain_name = if domain == Domain::Point { "POINT" } else { "CORNER" };
            let src_data = file.get(target.data).ok_or_else(|| ShimError::missing("transfer source colors"))?;
            let dst_data = file.get(owner.data).ok_or_else(|| ShimError::missing("transfer destination colors"))?;
            let src_attrs = Self::mesh_attributes_from_data(src_data)?;
            let dst_attrs = Self::mesh_attributes_from_data(dst_data)?;
            let src_active = src_data.string("active_color_attribute");
            let dst_active = dst_data.string("active_color_attribute");
            let surface = (!topology).then(|| SrcSurface::build(src)).flatten();
            let map = if domain == Domain::Point {
                remap_vertices(vmap_mode, &xform, settings.max_distance, settings.ray_radius, &mesh, src, surface.as_ref())
            } else {
                let corner_normals = |mesh: &Mesh| {
                    compute_corner_normals(mesh, &super::super::geometry::face_normals(mesh, 1))
                };
                let src_l = (lmap_mode == MREMAP_MODE_LOOP_NEAREST_LOOPNOR).then(|| corner_normals(src)).flatten();
                let dst_l = matches!(lmap_mode, MREMAP_MODE_LOOP_NEAREST_LOOPNOR | MREMAP_MODE_LOOP_POLYINTERP_LNORPROJ)
                    .then(|| corner_normals(&mesh)).flatten();
                let (src_f, dst_f) = if lmap_mode == MREMAP_MODE_LOOP_NEAREST_POLYNOR {
                    (compute_face_normals(src), compute_face_normals(&mesh))
                } else { (Vec::new(), Vec::new()) };
                remap_loops(lmap_mode, &xform, settings.max_distance, settings.ray_radius, &mesh, src, surface.as_ref(),
                    &src_f, src_l.as_deref(), &dst_f, dst_l.as_deref())
            };
            enum Colors { Float(Vec<[f32; 4]>), Byte(Vec<[u8; 4]>) }
            let empty = |ty| if ty == Type::ByteColor { Colors::Byte(vec![[255; 4]; map.len()]) }
                else { Colors::Float(vec![[1.0; 4]; map.len()]) };
            let mut writes = Vec::new();
            let layers = transfer_color_layers(src, &src_attrs, domain_name);
            for ((kind, ty), src_layers) in [("FLOAT_COLOR", Type::FloatColor), ("BYTE_COLOR", Type::ByteColor)]
                .into_iter().zip(layers)
            {
                let mut dst_names: Vec<_> = dst_attrs.iter().filter(|a| a.domain == domain_name && a.data_type == kind).map(|a| a.name.as_str()).collect();
                for (i, layer) in src_layers.iter().enumerate() {
                    let name = layer.name.as_str();
                    // Blender passes the enum's index independently to each
                    // CustomData color storage type, including in reverse transfer.
                    if src_layer == DT_LAYERS_ACTIVE_SRC && name != src_active
                        || src_layer >= 0 && src_layer as usize != i
                        || src_layer == DT_LAYERS_ALL_SRC && dst_layer == DT_LAYERS_ACTIVE_DST
                    { continue; }
                    let src_vals = &layer.values;
                    if src_vals.len() != count(src) { continue; }
                    let chosen = match dst_layer {
                        DT_LAYERS_ACTIVE_DST if !dst_active.is_empty() => {
                            if !dst_names.contains(&dst_active) { continue; }
                            dst_active
                        }
                        DT_LAYERS_INDEX_DST => {
                            if i >= dst_names.len() {
                                if !options.create_layers { continue; }
                                let before = dst_names.len();
                                for layer in &src_layers[before..=i] {
                                    let missing = layer.name.as_str();
                                    if dst_attrs.iter().any(|a| a.name == missing) { break; }
                                    if dst_names.len() < i {
                                        writes.push((missing.to_owned(), empty(ty)));
                                    }
                                    dst_names.push(missing);
                                }
                            }
                            let Some(&name) = dst_names.get(i) else { continue; };
                            name
                        }
                        _ => {
                            if !dst_names.contains(&name)
                                && (!options.create_layers || dst_attrs.iter().any(|a| a.name == name)) { continue; }
                            name
                        }
                    };
                    let existing = mesh.colors.iter().find(|c| c.domain.as_str() == domain_name && c.name == chosen);
                    let values = if ty == Type::ByteColor {
                        let src: Vec<_> = src_vals.iter().copied().map(byte_transfer_color).collect();
                        let mut out = existing.map_or_else(|| vec![[255; 4]; map.len()],
                            |c| c.values.iter().copied().map(byte_transfer_color).collect());
                        for (color, entry) in out.iter_mut().zip(&map) {
                            let (indices, weights) = entry.as_slices();
                            if indices.is_empty() { continue; }
                            let mut rgba = [0.0; 4];
                            for (&i, &weight) in indices.iter().zip(weights) {
                                for j in 0..4 { rgba[j] += f32::from(src[i][j]) * weight; }
                            }
                            let rgba = rgba.map(|v| v.round().clamp(0.0, 255.0) as u8);
                            *color = mix_transfer_byte_color(*color, rgba, mix_mode, options.mix_factor);
                        }
                        Colors::Byte(out)
                    } else {
                        let mut out = existing.map_or_else(|| vec![[1.0; 4]; map.len()], |c| c.values.clone());
                        for (color, entry) in out.iter_mut().zip(&map) {
                            let (indices, weights) = entry.as_slices();
                            if indices.is_empty() { continue; }
                            let mut rgba = [0.0; 4];
                            for (&i, &weight) in indices.iter().zip(weights) {
                                for j in 0..4 { rgba[j] += src_vals[i][j] * weight; }
                            }
                            *color = mix_transfer_color(*color, rgba, mix_mode, options.mix_factor);
                        }
                        Colors::Float(out)
                    };
                    writes.push((chosen.to_owned(), values));
                }
            }
            for (dest_name, values) in writes {
                let (ty, values) = match &values {
                    Colors::Float(values) => (Type::FloatColor, Values::Floats(values.as_flattened())),
                    Colors::Byte(values) => (Type::ByteColor, Values::Bytes(values.as_flattened())),
                };
                self.mesh_attribute_set(dest, &dest_name, domain, ty, values)?;
            }
            return Ok(());
        }
        let out = transfer(file, &owner, &target, &mesh, &src_mesh.mesh, &settings, xform)
            .ok_or_else(|| ShimError::unsupported("mesh data transfer could not remap this geometry"))?;
        match data_types {
            DT_TYPE_MDEFORMVERT => {
                for name in &out.vertex_groups[mesh.vertex_groups.len()..] { self.vertex_group_new(dest, name)?; }
                self.replace_object_weights(dest, &out.weights)?;
            }
            DT_TYPE_UV => {
                for layer in &out.uv_maps {
                    if !mesh.uv_maps.iter().any(|old| old.name == layer.name && old.values == layer.values) {
                        self.mesh_attribute_set(dest, &layer.name, Domain::Corner, Type::Float2, Values::Floats(layer.values.as_flattened()))?;
                    }
                }
            }
            DT_TYPE_SHARP_FACE => {
                let smooth: Vec<_> = out.sharp_face.iter().map(|&v| i32::from(!v)).collect();
                if out.sharp_face != mesh.sharp_face && smooth.len() == out.face_count() {
                    self.foreach_set_ints(dest, "polygons", "use_smooth", &smooth)?;
                }
            }
            DT_TYPE_LNOR => {
                let Some(CustomNormals::Float(MeshDomain::Corner, data)) = out.custom_normals else { return Ok(()); };
                self.api_mesh_set_custom_normals(dest, &data, false)?;
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn barycentric_clamps_to_vertices_edges_and_interior() {
        let a = [0.0, 0.0, 0.0];
        let b = [2.0, 0.0, 0.0];
        let c = [0.0, 2.0, 0.0];

        assert_eq!(clamped_barycentric([-1.0, -1.0, 0.0], a, b, c), [1.0, 0.0, 0.0]);
        assert_eq!(clamped_barycentric([3.0, -0.5, 0.0], a, b, c), [0.0, 1.0, 0.0]);
        assert_eq!(clamped_barycentric([-0.5, 4.0, 0.0], a, b, c), [0.0, 0.0, 1.0]);

        let edge = clamped_barycentric([1.0, 0.0, 0.0], a, b, c);
        assert!((edge[0] - 0.5).abs() < 1e-6);
        assert!((edge[1] - 0.5).abs() < 1e-6);
        assert!(edge[2].abs() < 1e-6);

        let inside = clamped_barycentric([0.5, 0.5, 0.0], a, b, c);
        assert!((inside[0] - 0.5).abs() < 1e-6);
        assert!((inside[1] - 0.25).abs() < 1e-6);
        assert!((inside[2] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn point_bvh_matches_exact_nearest_and_distance_cutoff() {
        let mut pts = Vec::new();
        for ix in 0..12 {
            for iy in 0..12 {
                pts.push([ix as f32 * 0.5, iy as f32 * 0.5, 0.0]);
            }
        }
        let bvh = PointBvh::build(&pts);
        let q = [2.1, 3.4, 0.2];
        let (got_idx, got_dist) = bvh.nearest(q, None).unwrap();
        let (exp_idx, exp_d2) = pts
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let dx = q[0] - f64::from(p[0]);
                let dy = q[1] - f64::from(p[1]);
                let dz = q[2] - f64::from(p[2]);
                (i, dx * dx + dy * dy + dz * dz)
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        assert_eq!(got_idx, exp_idx);
        assert!((got_dist - exp_d2.sqrt()).abs() < 1e-9);
        assert!(bvh.nearest(q, Some(0.15)).is_none());
        assert_eq!(bvh.nearest(q, Some(0.35)).unwrap().0, exp_idx);
    }

    #[test]
    fn float_mix_modes_match_blender_formulas() {
        assert!((interp_float_do(CDT_MIX_TRANSFER, 0.2, 0.8, 0.5) - 0.5).abs() < 1e-6);
        assert!((interp_float_do(CDT_MIX_MIX, 0.2, 0.8, 1.0) - 0.5).abs() < 1e-6);
        assert!((interp_float_do(CDT_MIX_ADD, 0.2, 0.5, 0.5) - 0.45).abs() < 1e-6);
        assert!((interp_float_do(CDT_MIX_SUB, 0.8, 0.2, 0.5) - 0.7).abs() < 1e-6);
        assert!((interp_float_do(CDT_MIX_MUL, 0.8, 0.25, 1.0) - 0.2).abs() < 1e-6);
        assert!((interp_float_do(CDT_MIX_REPLACE_ABOVE_THRESHOLD, 0.3, 0.9, 0.5) - 0.3).abs() < 1e-6);
        assert!((interp_float_do(CDT_MIX_REPLACE_ABOVE_THRESHOLD, 0.6, 0.9, 0.5) - 0.9).abs() < 1e-6);
        assert!((interp_float_do(CDT_MIX_REPLACE_BELOW_THRESHOLD, 0.3, 0.9, 0.5) - 0.9).abs() < 1e-6);
        assert!((interp_float_do(CDT_MIX_REPLACE_BELOW_THRESHOLD, 0.6, 0.9, 0.5) - 0.6).abs() < 1e-6);
    }

    #[test]
    fn slerp_unit_safe_handles_collinear_and_antipodal_normals() {
        let mid = slerp_unit_safe(Vec3::X, Vec3::Y, 0.5);
        assert!((mid.length() - 1.0).abs() < 1e-5);
        assert!((mid.x - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);
        assert!((mid.y - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);

        let opp = slerp_unit_safe(Vec3::Z, Vec3::NEG_Z, 0.5);
        assert!((opp.length() - 1.0).abs() < 1e-5);
        assert!(opp.z.abs() < 1e-5);
    }
}
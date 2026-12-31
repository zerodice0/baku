//! Display lists of legacy curve objects, their filling, and conversion to a
//! mesh in the element order of Blender's `mesh_nurbs_displist_to_mesh`.

use super::{cdt, compute_normals, scanfill};
use crate::mesh::{Float2Attribute, Mesh, MeshDomain};
use std::{hash::Hasher, sync::{Arc, Mutex}};

pub(super) const DL_FRONT_CURVE: u32 = 1 << 0;
pub(super) const DL_BACK_CURVE: u32 = 1 << 1;
pub(super) const DL_CYCL_U: u32 = 1 << 2;
pub(super) const DL_CYCL_V: u32 = 1 << 3;
pub(super) const DL_REVERSED: u32 = 1 << 4;
const CU_SMOOTH: i64 = 1 << 0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Segm,
    Poly,
    Surf,
    Index3,
}

#[derive(Clone)]
pub(crate) struct DispList {
    pub kind: Kind,
    pub verts: Vec<[f32; 3]>,
    pub parts: usize,
    pub nr: usize,
    pub flags: u32,
    pub col: i32,
    pub rt: i64,
    pub tris: Vec<[u32; 3]>,
}

/// Curve datablock fill settings (`fill_solver`, `fill_rule`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct FillSettings {
    pub cdt: bool,
    pub nonzero: bool,
}

/// Fill one character and material group of cyclic polygons.
pub(super) fn fill_group(
    polys: &[&DispList],
    normal: [f32; 3],
    flip: bool,
    settings: FillSettings,
    col: i32,
) -> Option<DispList> {
    if polys.is_empty() {
        return None;
    }
    let mut flags = 0;
    let mut rt = 0;
    for p in polys {
        flags |= p.flags;
        rt |= p.rt;
    }
    let (verts, tris) = if settings.cdt {
        let fill = fill_cdt(polys, flip, settings.nonzero)?;
        (fill.verts, fill.tris)
    } else {
        let contours: Vec<&[[f32; 3]]> = polys.iter().map(|p| p.verts.as_slice()).collect();
        let (verts, mut tris) = scanfill::fill(&contours, normal)?;
        if flip {
            for t in &mut tris {
                t.swap(1, 2);
            }
        }
        (verts, tris)
    };
    Some(DispList {
        kind: Kind::Index3,
        parts: tris.len(),
        nr: verts.len(),
        verts,
        flags: flags & (DL_FRONT_CURVE | DL_BACK_CURVE),
        col,
        rt: rt & CU_SMOOTH,
        tris,
    })
}

struct CdtFill {
    verts: Vec<[f32; 3]>,
    tris: Vec<[u32; 3]>,
    translation_invariant: bool,
}

fn fill_cdt(polys: &[&DispList], flip: bool, nonzero: bool) -> Option<CdtFill> {
    let total: usize = polys.iter().map(|p| p.verts.len()).sum();
    let mut input = Vec::with_capacity(total);
    let mut poly_of = Vec::with_capacity(total);
    let mut faces = Vec::with_capacity(polys.len());
    let mut starts = Vec::with_capacity(polys.len());
    let first_z = polys[0].verts.first().map_or(0.0, |v| v[2]);
    let mut uniform_z = true;
    for (i, p) in polys.iter().enumerate() {
        let start = input.len() as u32;
        starts.push(start);
        let end = start + p.verts.len() as u32;
        // Holes have reversed winding from the bevel list; restore it.
        faces.push(if p.flags & DL_REVERSED != 0 {
            (start..end).rev().collect::<Vec<_>>()
        } else {
            (start..end).collect()
        });
        for v in &p.verts {
            input.push([f64::from(v[0]), f64::from(v[1])]);
            poly_of.push(i as u32);
            uniform_z &= v[2] == first_z;
        }
    }
    let out = cdt::triangulate(&input, &faces, nonzero, !uniform_z);
    if out.faces.is_empty() {
        return None;
    }
    let mut isect_edge = Vec::new();
    if !uniform_z {
        isect_edge.resize(out.verts.len(), usize::MAX);
        for (e, (ends, _)) in out.edges.iter().enumerate() {
            for &v in ends {
                if out.vert_orig[v as usize].is_none() {
                    isect_edge[v as usize] = e;
                }
            }
        }
    }
    let mut verts = Vec::with_capacity(out.verts.len());
    for (i, co) in out.verts.iter().enumerate() {
        verts.push(match out.vert_orig[i] {
            Some(orig) => {
                let p = poly_of[orig as usize] as usize;
                polys[p].verts[(orig - starts[p]) as usize]
            }
            None => {
                let z = if uniform_z {
                    first_z
                } else {
                    intersection_z(*co, isect_edge[i], &out, polys, &starts, &input)
                };
                [co[0] as f32, co[1] as f32, z]
            }
        });
    }
    let tris = out
        .faces
        .iter()
        .map(|&[a, b, c]| if flip { [a, b, c] } else { [a, c, b] })
        .collect();
    Some(CdtFill {
        verts, tris,
        translation_invariant: out.translation_invariant && out.vert_orig.iter().all(Option::is_some),
    })
}
/// Height of an intersection vertex, interpolated along an input edge.
fn intersection_z(
    co: [f64; 2],
    edge: usize,
    out: &cdt::Output,
    polys: &[&DispList],
    starts: &[u32],
    input: &[[f64; 2]],
) -> f32 {
    let Some((_, ids)) = out.edges.get(edge) else {
        return 0.0;
    };
    for &id in ids {
        if out.face_edge_offset == 0 || id < out.face_edge_offset {
            continue;
        }
        let face = (id / out.face_edge_offset - 1) as usize;
        let local = (id % out.face_edge_offset) as usize;
        let Some(poly) = polys.get(face) else {
            continue;
        };
        let count = poly.verts.len();
        if local >= count {
            continue;
        }
        let next = (local + 1) % count;
        let start = starts[face] as usize;
        let (p0, p1) = (input[start + local], input[start + next]);
        let d = [p1[0] - p0[0], p1[1] - p0[1]];
        let len = d[0] * d[0] + d[1] * d[1];
        let t = if len < 1e-16 {
            0.5
        } else {
            (((co[0] - p0[0]) * d[0] + (co[1] - p0[1]) * d[1]) / len).clamp(0.0, 1.0)
        };
        let (z0, z1) = (poly.verts[local][2], poly.verts[next][2]);
        return z0 + (t as f32) * (z1 - z0);
    }
    0.0
}

/// Order in which Blender's `Map` of `(charidx, col)` fill groups is visited
/// after inserting `keys` (distinct) one by one.
pub(super) fn cdt_group_order(keys: &[(i32, i32)]) -> Vec<usize> {
    let mut slots: Vec<usize> = vec![usize::MAX];
    let mut usable = 0usize;
    let hash = |k: (i32, i32)| (k.0 as u64) ^ 19_349_669u64.wrapping_mul(k.1 as i64 as u64);
    let place = |slots: &mut [usize], i: usize| {
        let mask = slots.len() as u64 - 1;
        let mut h = hash(keys[i]);
        let mut perturb = h;
        loop {
            let at = (h & mask) as usize;
            if slots[at] == usize::MAX {
                slots[at] = i;
                return;
            }
            perturb >>= 5;
            h = h.wrapping_mul(5).wrapping_add(1).wrapping_add(perturb);
        }
    };
    for i in 0..keys.len() {
        if i >= usable {
            let needed = (i + 1).max(i * 2);
            let total = (needed * 2).next_power_of_two();
            usable = total / 2;
            let mut grown = vec![usize::MAX; total];
            for &old in slots.iter().filter(|&&s| s != usize::MAX) {
                place(&mut grown, old);
            }
            slots = grown;
        }
        place(&mut slots, i);
    }
    slots.into_iter().filter(|&s| s != usize::MAX).collect()
}

/// The default UV map of a piece's faces, a function of the corner vertices.
#[derive(Clone, Copy)]
enum PieceUv {
    /// Filled triangles: the vertex index along U.
    Fan { denom: f32 },
    /// Surface quads: the grid position, wrapping to 1 at the seam corners.
    Grid { nr: u32, orco_u: f32, orco_v: f32 },
}

impl PieceUv {
    /// UV of corner `i` of a face at vertex `v`.
    fn at(self, i: usize, v: u32) -> [f32; 2] {
        match self {
            Self::Fan { denom } => [v as f32 / denom, 0.0],
            Self::Grid { nr, orco_u, orco_v } => {
                let mut u = (v / nr) as f32 / orco_v;
                let mut w = (v % nr) as f32 / orco_u;
                if (i == 1 || i == 2) && u == 0.0 {
                    u = 1.0;
                }
                if (i == 0 || i == 1) && w == 0.0 {
                    w = 1.0;
                }
                [u, w]
            }
        }
    }
}

#[derive(Default)]
struct Topology<I> {
    corners: Vec<I>,
    /// Edges of the faces as `(low, high)` in first appearance order.
    edges: Vec<[I; 2]>,
    corner_edges: Vec<I>,
}

enum PieceTopology {
    Compact(Topology<u16>),
    Wide(Topology<u32>),
}

impl PieceTopology {
    fn new(topology: Topology<u32>, vertex_count: usize) -> Self {
        let n = u16::MAX as usize + 1;
        if vertex_count <= n && topology.edges.len() <= n {
            Self::Compact(Topology {
                corners: topology.corners.into_iter().map(|v| v as u16).collect(),
                edges: topology.edges.into_iter().map(|edge| edge.map(|v| v as u16)).collect(),
                corner_edges: topology.corner_edges.into_iter().map(|e| e as u16).collect(),
            })
        } else {
            Self::Wide(topology)
        }
    }

    fn corners(&self) -> usize {
        match self {
            Self::Compact(t) => t.corners.len(),
            Self::Wide(t) => t.corners.len(),
        }
    }
}

enum PieceNormals {
    Vertical(Vec<f32>),
    Full(Vec<[f32; 3]>),
}

impl PieceNormals {
    fn new(normals: Vec<[f32; 3]>) -> Self {
        if normals.iter().all(|n| n[0] == 0.0 && n[1] == 0.0) {
            Self::Vertical(normals.into_iter().map(|n| n[2]).collect())
        } else {
            Self::Full(normals)
        }
    }

    fn write(&self, dst: &mut [[f32; 3]]) {
        match self {
            Self::Vertical(values) => {
                for (slot, &z) in dst.iter_mut().zip(values) {
                    *slot = [0.0, 0.0, z];
                }
            }
            Self::Full(normals) => dst.copy_from_slice(normals),
        }
    }
}

/// Mesh elements of one display list, with indices local to it.
pub(crate) struct Piece {
    geometry: PieceGeometry,
    size: u32,
    uv: PieceUv,
    /// Loose edges of wire lists.
    segments: Vec<[u32; 2]>,
    normals: PieceNormals,
    col: i32,
    sharp: bool,
    finite: bool,
}

struct LocalGeometry {
    positions: Vec<[f32; 3]>,
    topology: PieceTopology,
    /// Edge counts by the low vertex's low bits.
    edge_bins: [u32; EDGE_MAPS],
}

enum PieceGeometry {
    Owned(LocalGeometry),
    Glyph { geometry: Arc<LocalGeometry>, from: [f64; 2], to: [f64; 2] },
}

impl PieceGeometry {
    fn local(&self) -> &LocalGeometry {
        match self {
            Self::Owned(geometry) => geometry,
            Self::Glyph { geometry, .. } => geometry,
        }
    }

    fn write_positions(&self, dst: &mut [[f32; 3]]) {
        if let Self::Glyph { geometry, from, to } = self
            && from != to
        {
            for (slot, &point) in dst.iter_mut().zip(&geometry.positions) {
                *slot = placed_point(point, *from, *to);
            }
            return;
        }
        dst.copy_from_slice(&self.local().positions);
    }
}

fn placed_point(point: [f32; 3], from: [f64; 2], to: [f64; 2]) -> [f32; 3] {
    [
        (f64::from(point[0]) - from[0] + to[0]) as f32,
        (f64::from(point[1]) - from[1] + to[1]) as f32,
        point[2],
    ]
}

impl Piece {
    pub(crate) fn vertex_count(&self) -> usize {
        self.geometry.local().positions.len()
    }

    /// `filled_2d`: closed wire polygons are replaced by their fill.
    pub(super) fn new(dl: DispList, filled_2d: bool) -> Option<Self> {
        let nr = dl.nr;
        let parts = dl.parts;
        let mut topology = Topology::default();
        let mut segments = Vec::new();
        let mut size = 0;
        let mut uv = PieceUv::Fan { denom: 1.0 };
        let mut finite = true;
        match dl.kind {
            Kind::Poly if filled_2d => return None,
            Kind::Segm | Kind::Poly => {
                let closed = dl.kind == Kind::Poly;
                for a in 0..parts {
                    let ofs = (a * nr) as u32;
                    for b in 1..nr as u32 {
                        segments.push([ofs + b - 1, ofs + b]);
                    }
                    if closed {
                        segments.push([ofs + nr as u32 - 1, ofs]);
                    }
                }
            }
            Kind::Index3 => {
                size = 3;
                topology.corners.reserve_exact(3 * dl.tris.len());
                for [a, b, c] in dl.tris {
                    topology.corners.extend([a, c, b]);
                }
                uv = PieceUv::Fan { denom: dl.nr as f32 - 1.0 };
                finite = topology.corners.is_empty() || dl.nr != 1;
            }
            Kind::Surf => {
                if parts == 0 || nr == 0 {
                    return None;
                }
                size = 4;
                let cyc_u = dl.flags & DL_CYCL_U != 0;
                let cyc_v = dl.flags & DL_CYCL_V != 0;
                let mut orco_u = nr as i64 - 1;
                let mut orco_v = parts as i64 - 1;
                if cyc_u {
                    orco_u += 1;
                }
                if cyc_v {
                    orco_v += 1;
                }
                uv = PieceUv::Grid { nr: nr as u32, orco_u: orco_u as f32, orco_v: orco_v as f32 };
                for a in 0..parts {
                    if !cyc_v && a == parts - 1 {
                        break;
                    }
                    let (mut p1, mut p2, mut p3, mut p4, first) = if cyc_u {
                        let p1 = nr * a;
                        let p2 = p1 + nr - 1;
                        (p1, p2, p1 + nr, p2 + nr, 0)
                    } else {
                        let p2 = nr * a;
                        let p1 = p2 + 1;
                        (p1, p2, p1 + nr, p2 + nr, 1)
                    };
                    if cyc_v && a == parts - 1 {
                        p3 -= parts * nr;
                        p4 -= parts * nr;
                    }
                    for _ in first..nr {
                        topology.corners.extend([p1, p3, p4, p2].map(|v| v as u32));
                        p4 = p3;
                        p3 += 1;
                        p2 = p1;
                        p1 += 1;
                    }
                }
            }
        }
        let positions = dl.verts;
        finite &= positions.iter().all(|p| p.iter().all(|x| x.is_finite()));
        let edge_bins = topology.build_edges(size as usize, nr, positions.len());
        let normals = compute_normals(&positions, &topology.corners, size as usize);
        Some(Self {
            geometry: PieceGeometry::Owned(LocalGeometry {
                topology: PieceTopology::new(topology, positions.len()),
                positions, edge_bins,
            }),
            size, uv, segments,
            normals: PieceNormals::new(normals),
            col: dl.col, sharp: dl.rt & CU_SMOOTH == 0, finite,
        })
    }

    fn face_count(&self) -> usize {
        self.geometry.local().topology.corners().checked_div(self.size as usize).unwrap_or(0)
    }
}

/// Share only exact translated inputs that did not need a reconstructed
/// intersection during triangulation. Rounded Bézier samples remain the
/// authority; a different sample sequence is a different fill.
#[derive(Default)]
pub(crate) struct GlyphFillCache([Mutex<GlyphFillShard>; 32]);

#[derive(Default)]
struct GlyphFillShard {
    templates: rustc_hash::FxHashMap<u64, GlyphFill>,
    samples: usize,
}

struct GlyphFill {
    relative: Box<[[f64; 2]]>,
    lengths: Box<[usize]>,
    origin: [f64; 2],
    geometry: Arc<LocalGeometry>,
}

// Verify the subtraction's error term before using it as an exact cache key.
fn exact_delta(a: f64, b: f64) -> Option<f64> {
    let d = a - b;
    let bv = a - d;
    let av = d + bv;
    (d.is_finite() && ((a - av) + (bv - b)) == 0.0).then_some(d)
}

impl GlyphFillCache {
    pub(super) fn fill(&self, polygons: &[&DispList], nonzero: bool) -> Option<Piece> {
        let first = *polygons.first()?.verts.first()?;
        let origin = [f64::from(first[0]), f64::from(first[1])];
        let positions = || polygons.iter().flat_map(|polygon| polygon.verts.iter());
        let delta = |point: &[f32; 3]| -> Option<[f64; 2]> {
            Some([exact_delta(f64::from(point[0]), origin[0])?, exact_delta(f64::from(point[1]), origin[1])?])
        };
        let mut hash = rustc_hash::FxHasher::default();
        hash.write_u8(u8::from(nonzero));
        for p in polygons {
            hash.write_usize(p.verts.len());
        }
        let mut exact = true;
        for p in positions() {
            let Some(d) = delta(p).filter(|_| p[2] == first[2]) else { exact = false; break; };
            for v in d {
                hash.write_u64(if v == 0.0 { 0 } else { v.to_bits() });
            }
        }
        let col = polygons[0].col;
        let rt = polygons.iter().fold(0, |flags, p| flags | p.rt);
        let piece = |fill: CdtFill| Piece::new(DispList {
            kind: Kind::Index3, nr: fill.verts.len(), parts: fill.tris.len(),
            verts: fill.verts, flags: 0, col, rt, tris: fill.tris,
        }, false);
        if !exact {
            return piece(fill_cdt(polygons, false, nonzero)?);
        }

        let key = hash.finish();
        let mut shard = self.0[key as usize % self.0.len()].lock().unwrap_or_else(|e| e.into_inner());
        if let Some(template) = shard.templates.get(&key) {
            if template.lengths.iter().copied().eq(polygons.iter().map(|p| p.verts.len()))
                && template.relative.iter().copied().map(Some).eq(positions().map(delta))
            {
                let geometry = Arc::clone(&template.geometry);
                let from = template.origin;
                drop(shard);
                let placed: Vec<_> = geometry.positions.iter().map(|&p| placed_point(p, from, origin)).collect();
                let normals = match &geometry.topology {
                    PieceTopology::Compact(t) => compute_normals(&placed, &t.corners, 3),
                    PieceTopology::Wide(t) => compute_normals(&placed, &t.corners, 3),
                };
                return Some(Piece {
                    uv: PieceUv::Fan { denom: geometry.positions.len() as f32 - 1.0 },
                    geometry: PieceGeometry::Glyph { geometry, from, to: origin },
                    size: 3, segments: Vec::new(), normals: PieceNormals::new(normals),
                    col, sharp: rt & CU_SMOOTH == 0, finite: true,
                });
            }
            drop(shard);
            return piece(fill_cdt(polygons, false, nonzero)?);
        }
        let count = polygons.iter().map(|p| p.verts.len()).sum::<usize>();
        if shard.samples + count > 32768 {
            drop(shard);
            return piece(fill_cdt(polygons, false, nonzero)?);
        }
        let filled = fill_cdt(polygons, false, nonzero)?;
        let safe = filled.translation_invariant;
        let mut piece = piece(filled)?;
        if safe && piece.finite {
            let relative = positions().map(delta).collect::<Option<Box<_>>>()?;
            let lengths = polygons.iter().map(|p| p.verts.len()).collect();
            let PieceGeometry::Owned(geometry) = piece.geometry else { unreachable!() };
            let geometry = Arc::new(geometry);
            piece.geometry = PieceGeometry::Glyph { geometry: Arc::clone(&geometry), from: origin, to: origin };
            shard.samples += count;
            shard.templates.insert(key, GlyphFill { relative, lengths, origin, geometry });
        }
        Some(piece)
    }
}

impl Topology<u32> {
    fn build_edges(&mut self, size: usize, nr: usize, vertices: usize) -> [u32; EDGE_MAPS] {
        let mut bins = [0; EDGE_MAPS];
        if size == 0 {
            return bins;
        }
        let boundary = if size == 3 { vertices } else { nr + vertices / nr };
        let estimate = (self.corners.len() + boundary) / 2;
        let mut map = rustc_hash::FxHashMap::<[u32; 2], u32>::default();
        map.reserve(estimate);
        self.edges.reserve_exact(estimate);
        self.corner_edges.reserve_exact(self.corners.len());
        for face in self.corners.chunks_exact(size) {
            let mut first = 0;
            let mut a = face[size - 1];
            for (i, &b) in face.iter().enumerate() {
                let key = [a.min(b), a.max(b)];
                let next = self.edges.len() as u32;
                let index = *map.entry(key).or_insert(next);
                if index == next {
                    self.edges.push(key);
                    bins[key[0] as usize & (EDGE_MAPS - 1)] += 1;
                }
                if i == 0 {
                    first = index;
                } else {
                    self.corner_edges.push(index);
                }
                a = b;
            }
            // The edge from the last vertex to the first is discovered first,
            // but attached to the last corner.
            self.corner_edges.push(first);
        }
        bins
    }
}

/// Element counts of a run of pieces.
#[derive(Clone, Copy, Default)]
struct Counts {
    verts: usize,
    corners: usize,
    faces: usize,
    wires: usize,
    edges: [usize; EDGE_MAPS],
}

/// Most maps `mesh_calc_edges` splits its edges into.
const EDGE_MAPS: usize = 8;

/// The output slices a run of pieces fills.
struct Run<'a, 'p> {
    pieces: &'a [&'p Piece],
    /// Index of the run's first vertex and corner, and of its first edge in
    /// each map's block.
    vert: usize,
    corner: usize,
    edge: [usize; EDGE_MAPS],
    positions: &'a mut [[f32; 3]],
    normals: &'a mut [[f32; 3]],
    uvs: &'a mut [[f32; 2]],
    corner_verts: &'a mut [i32],
    corner_edges: &'a mut [i32],
    face_offsets: &'a mut [i32],
    material_indices: &'a mut [i32],
    sharp_face: &'a mut [bool],
    wires: &'a mut [[i32; 2]],
    edges: [&'a mut [[i32; 2]]; EDGE_MAPS],
}

impl Run<'_, '_> {
    fn write(&mut self, mask: usize) {
        let mut at = Counts::default();
        let mut global = Vec::new();
        for p in self.pieces {
            let base = self.vert + at.verts;
            let geometry = p.geometry.local();
            let verts = at.verts..at.verts + geometry.positions.len();
            p.geometry.write_positions(&mut self.positions[verts.clone()]);
            p.normals.write(&mut self.normals[verts]);
            match &geometry.topology {
                PieceTopology::Compact(t) => self.write_topology(t, p, base, mask, &mut at, &mut global),
                PieceTopology::Wide(t) => self.write_topology(t, p, base, mask, &mut at, &mut global),
            }
            let size = p.size as usize;
            let faces = at.faces..at.faces + p.face_count();
            for (f, offset) in self.face_offsets[faces.clone()].iter_mut().enumerate() {
                *offset = (self.corner + at.corners + (f + 1) * size) as i32;
            }
            self.material_indices[faces.clone()].fill(p.col);
            self.sharp_face[faces].fill(p.sharp);
            for &[a, b] in &p.segments {
                self.wires[at.wires] = [base as i32 + a as i32, base as i32 + b as i32];
                at.wires += 1;
            }
            at.verts += geometry.positions.len();
            at.corners += geometry.topology.corners();
            at.faces += p.face_count();
        }
    }

    fn write_topology<I: Copy + Into<u32>>(
        &mut self, t: &Topology<I>, p: &Piece, base: usize, mask: usize, at: &mut Counts, global: &mut Vec<i32>,
    ) {
        global.clear();
        for &[a, b] in &t.edges {
            let a = base + a.into() as usize;
            let b = base + b.into() as usize;
            let map = a & mask;
            let index = at.edges[map];
            at.edges[map] += 1;
            self.edges[map][index] = [a as i32, b as i32];
            global.push((self.edge[map] + index) as i32);
        }
        let size = p.size as usize;
        for (k, (&v, &e)) in t.corners.iter().zip(&t.corner_edges).enumerate() {
            let c = at.corners + k;
            let v = v.into();
            self.corner_verts[c] = base as i32 + v as i32;
            self.corner_edges[c] = global[e.into() as usize];
            self.uvs[c] = p.uv.at(k % size, v);
        }
    }
}

/// Split the first `n` elements off `rest`.
fn take<'a, T>(rest: &mut &'a mut [T], n: usize) -> &'a mut [T] {
    let (head, tail) = std::mem::take(rest).split_at_mut(n);
    *rest = tail;
    head
}

/// Join pieces in display-list order into one mesh, numbering edges like
/// `mesh_calc_edges` keeping the wire edges first.
pub(crate) fn compose(pieces: &[&Piece]) -> Option<Mesh> {
    use rayon::prelude::*;
    let mut face_count = 0usize;
    for p in pieces {
        if !p.finite {
            return None;
        }
        face_count += p.face_count();
    }
    // Large meshes hash edges into several maps by their low vertex, and each
    // map's edges are appended as a block.
    let maps = if face_count < 1000 {
        1
    } else {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(EDGE_MAPS);
        1usize << (usize::BITS - 1 - threads.leading_zeros())
    };
    let mask = maps - 1;
    // Runs of pieces large enough to be worth a task, with their counts.
    let mut runs: Vec<(std::ops::Range<usize>, Counts, Counts)> = Vec::new();
    let mut total = Counts::default();
    let mut start = total;
    let mut first = 0;
    for (i, p) in pieces.iter().enumerate() {
        let geometry = p.geometry.local();
        for (bin, &count) in geometry.edge_bins.iter().enumerate() {
            total.edges[(total.verts + bin) & mask] += count as usize;
        }
        total.verts += geometry.positions.len();
        total.corners += geometry.topology.corners();
        total.faces += p.face_count();
        total.wires += p.segments.len();
        if i + 1 == pieces.len() || total.verts - start.verts >= 1 << 14 {
            let counts = Counts {
                verts: total.verts - start.verts,
                corners: total.corners - start.corners,
                faces: total.faces - start.faces,
                wires: total.wires - start.wires,
                edges: std::array::from_fn(|m| total.edges[m] - start.edges[m]),
            };
            runs.push((first..i + 1, start, counts));
            first = i + 1;
            start = total;
        }
    }
    let edge_count = total.wires + total.edges.iter().sum::<usize>();
    i32::try_from(total.verts).ok()?;
    i32::try_from(total.corners).ok()?;
    i32::try_from(edge_count).ok()?;

    let mut positions = vec![[0.0f32; 3]; total.verts];
    let mut normals = vec![[0.0f32; 3]; total.verts];
    let mut uvs: Arc<[[f32; 2]]> = std::iter::repeat_n([0.0f32; 2], total.corners).collect();
    let mut corner_verts = vec![0i32; total.corners];
    let mut corner_edges = vec![0i32; total.corners];
    let mut face_offsets = vec![0i32; total.faces + 1];
    let mut material_indices = vec![0i32; total.faces];
    let mut sharp_face = vec![false; total.faces];
    let mut edges = vec![[0i32; 2]; edge_count];
    {
        let mut positions = positions.as_mut_slice();
        let mut normals = normals.as_mut_slice();
        let mut uvs = Arc::get_mut(&mut uvs)?;
        let mut corner_verts = corner_verts.as_mut_slice();
        let mut corner_edges = corner_edges.as_mut_slice();
        let mut face_offsets = &mut face_offsets[1..];
        let mut material_indices = material_indices.as_mut_slice();
        let mut sharp_face = sharp_face.as_mut_slice();
        let mut blocks = edges.as_mut_slice();
        let mut wires = take(&mut blocks, total.wires);
        let mut maps: [&mut [[i32; 2]]; EDGE_MAPS] = std::array::from_fn(|m| take(&mut blocks, total.edges[m]));
        let mut block_start = [0usize; EDGE_MAPS];
        let mut next = total.wires;
        for (start, &count) in block_start.iter_mut().zip(&total.edges) {
            *start = next;
            next += count;
        }
        let jobs: Vec<Run<'_, '_>> = runs
            .into_iter()
            .map(|(range, start, counts)| Run {
                pieces: &pieces[range],
                vert: start.verts,
                corner: start.corners,
                edge: std::array::from_fn(|m| block_start[m] + start.edges[m]),
                positions: take(&mut positions, counts.verts),
                normals: take(&mut normals, counts.verts),
                uvs: take(&mut uvs, counts.corners),
                corner_verts: take(&mut corner_verts, counts.corners),
                corner_edges: take(&mut corner_edges, counts.corners),
                face_offsets: take(&mut face_offsets, counts.faces),
                material_indices: take(&mut material_indices, counts.faces),
                sharp_face: take(&mut sharp_face, counts.faces),
                wires: take(&mut wires, counts.wires),
                edges: std::array::from_fn(|m| take(&mut maps[m], counts.edges[m])),
            })
            .collect();
        jobs.into_par_iter().for_each(|mut run| run.write(mask));
    }

    let float2_attributes = if face_count > 0 {
        vec![Float2Attribute { name: "UVMap".to_string(), domain: MeshDomain::Corner, values: uvs.clone() }]
    } else {
        Vec::new()
    };
    Some(Mesh {
        positions: positions.into(),
        edges: edges.into(),
        corner_verts: corner_verts.into(),
        corner_edges: corner_edges.into(),
        face_offsets: face_offsets.into(),
        uvs,
        uv_maps: float2_attributes.clone(),
        float2_attributes,
        material_indices: material_indices.into(),
        sharp_face: sharp_face.into(),
        normals: normals.into(),
        ..Mesh::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_instances_preserve_translated_mesh_columns() {
        let polygon = |x, y, col| DispList {
            kind: Kind::Poly, parts: 1, nr: 4, flags: 0, rt: 0, col, tris: Vec::new(),
            verts: vec![[x, y, 0.0], [x + 1.0, y, 0.0], [x + 1.25, y + 0.5, 0.0], [x, y + 0.75, 0.0]],
        };
        let base = polygon(0.0, 0.0, 0);
        let moved = polygon(16.0, -24.0, 1);
        let cache = GlyphFillCache::default();
        let first = cache.fill(&[&base], true).unwrap();
        let placed = cache.fill(&[&moved], true).unwrap();
        let fill = FillSettings { cdt: true, nonzero: true };
        let expected = Piece::new(fill_group(&[&moved], [0.0, 0.0, -1.0], false, fill, 1).unwrap(), false).unwrap();
        let cached = compose(&[&first, &placed]).unwrap();
        let exact = compose(&[&first, &expected]).unwrap();
        assert_eq!(cached.positions, exact.positions);
        assert_eq!(cached.normals, exact.normals);
        assert_eq!(cached.corner_verts, exact.corner_verts);
        assert_eq!(cached.corner_edges, exact.corner_edges);
        assert_eq!(cached.material_indices, exact.material_indices);
        assert_eq!(cached.uvs, exact.uvs);
    }
}

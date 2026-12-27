use super::*;
use crate::blend_bridge::{exact_geometry as exact, interp_weights_poly};
use crate::blend_bridge::exact_geometry::{Point, Triangle};
use super::intersect_edit::{FloatIntersection as Action, IntersectionSeparation as Separation};
use rayon::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub(super) mod bounds;
mod cdt;
mod cells;
mod edit;
mod merge;
mod nary;
mod open;
pub(crate) use nary::ExactOverlapCache;

pub(crate) const IGNORE: usize = usize::MAX;

pub(super) struct Groups(Vec<AtomicUsize>);

impl Groups {
    pub(super) fn new(n: usize) -> Self { Self((0..n).map(AtomicUsize::new).collect()) }

    pub(super) fn find(&mut self, mut i: usize) -> usize {
        loop {
            let parent = *self.0[i].get_mut();
            if parent == i { break; }
            let grandparent = *self.0[parent].get_mut();
            *self.0[i].get_mut() = grandparent;
            i = grandparent;
        }
        i
    }

    pub(super) fn join(&mut self, a: usize, b: usize) {
        let (a,b) = (self.find(a),self.find(b));
        *self.0[a.max(b)].get_mut() = a.min(b);
    }

    fn root(&self, mut i: usize) -> usize {
        loop {
            let p = self.0[i].load(Relaxed);
            if i == p { return i; }
            let g = self.0[p].load(Relaxed);
            if p != g { self.0[i].fetch_min(g,Relaxed); }
            i = g;
        }
    }

    fn join_shared(&self, mut a: usize, mut b: usize) {
        loop {
            (a,b) = (self.root(a),self.root(b));
            if a == b { return; }
            let (lo,hi) = (a.min(b),a.max(b));
            // Links always decrease. A concurrently attached low root is
            // still in the correct set; only the high root must be checked.
            if self.0[hi].compare_exchange_weak(hi,lo,Relaxed,Relaxed).is_ok() { return; }
        }
    }
}

/// Blender's serial sort partitions runs larger than 16 before insertion sort.
/// Equal keys do not in general retain their encounter order.
fn reference_sort<T: Copy,K: Ord>(order: &mut [T], key: impl Fn(T) -> K + Copy) {
    fn partition<T: Copy,K: Ord>(mut rows: &mut [T], key: impl Fn(T) -> K + Copy, mut depth: u32) {
        while rows.len() > 16 {
            if depth == 0 {
                rows.sort_unstable_by_key(|&v| key(v));
                break;
            }
            depth -= 1;
            let (a, b, c) = (1, rows.len()/2, rows.len()-1);
            let (ka,kb,kc) = (key(rows[a]), key(rows[b]), key(rows[c]));
            let median = if ka < kb {
                if kb < kc {b} else if ka < kc {c} else {a}
            } else if ka < kc {a} else if kb < kc {c} else {b};
            rows.swap(0,median);
            let pivot = key(rows[0]);
            let (mut lo, mut hi) = (1,rows.len());
            loop {
                while key(rows[lo]) < pivot { lo+=1; }
                hi-=1;
                while pivot < key(rows[hi]) { hi-=1; }
                if lo >= hi { break; }
                rows.swap(lo,hi);
                lo+=1;
            }
            let (left,right) = rows.split_at_mut(lo);
            partition(right,key,depth);
            rows = left;
        }
    }

    if order.is_empty() { return; }
    let depth = order.len().ilog2()*2;
    partition(order,key,depth);
    for i in 1..order.len() {
        let item = order[i];
        let k = key(item);
        let mut j = i;
        while j > 0 && k < key(order[j-1]) {
            order[j] = order[j-1];
            j-=1;
        }
        order[j] = item;
    }
}

/// The input triangles, for ray casting and as the cells' shells.
struct Arrangement {
    /// The operand of each input polygon.
    shape: Vec<usize>,
    points: Vec<Point>,
    triangles: Vec<Triangle>,
    faces: Vec<usize>,
    shapes: usize,
    tree: std::sync::OnceLock<bounds::Tree>,
}

impl Arrangement {
    fn cast(&self, winding: &mut exact::Winding, point: &Point, tri: &Triangle) {
        let tree = self.tree.get_or_init(|| bounds::Tree::new(self.triangles.iter().map(|t| {
            bounds::Bounds::triangle(t.vertices.map(|v| self.points[v].to_vec()))
        }).collect()));
        winding.cast(point, tri, &self.points,
            |p,d,out| tree.ray(p,d,out),
            |i| (&self.triangles[i], self.shape[self.faces[i]], self.faces[i]),
        );
    }
}

/// Provenance indices refer to the concatenated input vertex, face and edge
/// domains, before welding. New vertices and edges have no source.
pub(crate) struct ExactBoolean {
    pub positions: Vec<[f32; 3]>,
    pub face_offsets: Vec<usize>,
    pub corner_verts: Vec<usize>,
    pub face_sources: Vec<(usize, bool)>,
    pub vertex_sources: Vec<Option<usize>>,
    pub corner_sources: Vec<usize>,
    pub cut_corners: Vec<bool>,
}

impl ExactBoolean {
    pub(crate) fn solve(
        mesh: &Mesh,
        shape: Vec<usize>,
        vertex_starts: &[usize],
        action: Action,
        use_self: bool,
        hole_tolerant: bool,
    ) -> Result<Self> {
        let edge_ids: FxHashMap<_,_> = mesh.edges.iter().enumerate().map(|(i,&[a,b])| (key(a,b),i)).collect();
        Self::solve_faces(mesh.positions.iter().copied(),shape,vertex_starts,action,use_self,hole_tolerant,None,
            |f, corners, sides| {
                let face = &mesh.faces[f];
                corners.extend(face.corners.iter().map(|c| c.vertex));
                sides.extend(face.pairs().map(|(a,b)| edge_ids.get(&key(a.vertex,b.vertex)).copied().unwrap_or(IGNORE)));
            })
    }

    pub(crate) fn solve_faces(
        positions: impl Iterator<Item=Vec3>,
        shape: Vec<usize>,
        vertex_starts: &[usize],
        action: Action,
        use_self: bool,
        hole_tolerant: bool,
        overlap_cache: Option<&ExactOverlapCache>,
        mut add_face: impl FnMut(usize,&mut Vec<usize>,&mut Vec<usize>),
    ) -> Result<Self> {
        let mut perf = exact::BooleanTrace::start();
        let points: Vec<_> = positions.map(Point::from_vec).collect();
        let original = points.len();
        let (mut arena, canonical) = nary::Arena::new(points);
        // Each polygon's welded corners and sides.
        let mut starts = Vec::with_capacity(shape.len()+1);
        let (mut corners, mut sides) = (Vec::new(), Vec::new());
        let mut input = Vec::with_capacity(shape.len());
        starts.push(0);
        for f in 0..shape.len() {
            add_face(f,&mut corners,&mut sides);
            for v in &mut corners[starts[f]..] { *v = canonical[*v]; }
            let start = starts[f];
            starts.push(corners.len());
            if shape[f]!=IGNORE {
                nary::triangulate(&arena.points,f,&corners[start..],&sides[start..],&mut input)?;
            }
        }
        drop(canonical);
        let plane = |t: &mut nary::Tri| {
            let plane = Triangle::new(t.verts,&arena.points);
            if plane.is_none() { t.face = IGNORE; }
            plane
        };
        let triangles: Vec<_> = if input.len() >= 32_768 {
            input.par_iter_mut().filter_map(plane).collect()
        } else {
            input.iter_mut().filter_map(plane).collect()
        };
        if input.len() != triangles.len() { input.retain(|t| t.face != IGNORE); }
        let shapes = vertex_starts.len()-1;
        let faces: Vec<_> = input.iter().map(|t| t.face).collect();
        perf.phase("exact prepare");
        let pieces = nary::intersect(&mut arena,input,&triangles,&shape,shapes,use_self,overlap_cache);
        perf.phase("exact intersect");
        let points = arena.into_points();
        let a = Arrangement { shape, points, triangles, faces, shapes, tree: Default::default() };
        let (keep,flip,mut sheets) = if matches!(action,Action::Knife {..}) {
            (vec![true;pieces.len()],vec![false;pieces.len()],Vec::new())
        } else {
            cells::classify(&a,&pieces,action,hole_tolerant)
        };
        drop(a.tree);
        drop(a.triangles);
        drop(a.faces);
        perf.phase("exact classify");

        let mut merger = merge::Merger::default();
        let kept_count = keep.iter().filter(|&&k| k).count()+sheets.len();
        // Blender appends triangles on zero-volume cell boundaries after the
        // regular surface. Stable grouping gives that order within each face.
        sheets.sort_by_key(|&i| pieces[i].face);
        let mut sheets = sheets.into_iter().peekable();
        let oriented = |i: usize| {
            let mut tri = pieces[i];
            if flip[i] {
                tri.verts.swap(1,2);
                tri.edges.swap(0,2);
                tri.cut.swap(0,2);
            }
            (tri,flip[i])
        };
        let mut polygons = merge::Polygons::new(kept_count.min(a.shape.len()),kept_count*3);
        let mut kept = Vec::new();
        let mut next = 0;
        for f in 0..a.shape.len() {
            let range = starts[f]..starts[f+1];
            if a.shape[f]==IGNORE {
                polygons.push(&corners[range.clone()],&sides[range.clone()],std::iter::repeat_n(false,range.len()),(f,false));
                continue;
            }
            kept.clear();
            while pieces.get(next).is_some_and(|t| t.face==f) {
                if keep[next] { kept.push(oriented(next)); }
                next += 1;
            }
            while let Some(i) = sheets.next_if(|&i| pieces[i].face==f) {
                kept.push(oriented(i));
            }
            merger.face(&a.points,f,&corners[range.clone()],&sides[range],&kept,&mut polygons);
        }
        drop(pieces);
        drop(corners);
        drop(sides);
        drop(starts);
        drop(kept);
        merge::dissolve_vertices(&a.points,original,&mut polygons);
        perf.phase("exact dissolve");

        let mut used = vec![false; a.points.len()];
        let mut order = Vec::with_capacity(a.points.len().min(polygons.verts.len()));
        for &v in &polygons.verts {
            if !std::mem::replace(&mut used[v], true) {
                order.push(v);
            }
        }
        if vertex_starts.len() <= 2 {
            order.sort_unstable();
        } else if let [_,first, _] = vertex_starts {
            // Both operands' original indices start at zero.
            reference_sort(&mut order, |i| if i>=*first && i<original {i-first} else {i});
        } else {
            let source = |i| {
                if i >= original { return i; }
                let shape = vertex_starts.partition_point(|&start| start <= i) - 1;
                i-vertex_starts[shape]
            };
            reference_sort(&mut order, source);
        }
        let mut remap = vec![usize::MAX; a.points.len()];
        for (i,&v) in order.iter().enumerate() { remap[v] = i; }
        for v in &mut polygons.verts { *v = remap[*v]; }
        Ok(Self {
            positions: order.iter().map(|&v| a.points[v].to_vec().to_array()).collect(),
            vertex_sources: order.into_iter().map(|v| (v<original).then_some(v)).collect(),
            face_sources: polygons.sources,
            face_offsets: polygons.offsets,
            corner_verts: polygons.verts,
            corner_sources: polygons.edges,
            cut_corners: polygons.cut,
        })
    }
}

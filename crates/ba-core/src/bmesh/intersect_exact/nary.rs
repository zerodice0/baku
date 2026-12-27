//! Blender's `trimesh_nary_intersect` (`mesh_intersect.cc`). Vertices are made in
//! Blender's order, so their ids order the Boolean's new vertices.
use super::{IGNORE, Point, bounds::{Bounds, Tree}, cdt, exact, key};
use crate::blend_bridge::solver_triangles;
use anyhow::Result;
use glam::{DVec3, Vec3};
use parry3d::{bounding_volume::Aabb,math::Vector as BvhVector,partitioning::{Bvh,BvhBuildStrategy}};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::{cmp::Ordering,sync::{Arc,Mutex}};

#[derive(Clone, Copy)]
pub(super) struct Tri {
    pub verts: [usize; 3],
    /// The input polygon.
    pub face: usize,
    /// The input edge of each side, `IGNORE` for sides made here.
    pub edges: [usize; 3],
    /// Sides made by an intersection.
    pub cut: [bool; 3],
    /// Only CDT replacements can introduce new degeneracy after preparation.
    pub split: bool,
}

/// Coincident points share one id (`IMeshArena`).
pub(super) struct Arena {
    pub points: Vec<Point>,
    originals: FxHashMap<[u32;3],usize>,
    cuts: FxHashMap<Point,usize>,
}

fn float_key(point: &Point) -> [u32;3] {
    point.to_vec().to_array().map(|v| if v==0.0 {0} else {v.to_bits()})
}

impl Arena {
    /// Keeps the input ids and returns the first id of each input position.
    pub fn new(points: Vec<Point>) -> (Self, Vec<usize>) {
        let mut originals = FxHashMap::with_capacity_and_hasher(points.len(),Default::default());
        let canonical = points.iter().enumerate().map(|(i,p)| *originals.entry(float_key(p)).or_insert(i)).collect();
        (Self { points, originals, cuts: FxHashMap::default() }, canonical)
    }

    pub(super) fn into_points(self) -> Vec<Point> { self.points }

    fn add(&mut self, point: &Point) -> usize {
        // A rounded cut point is not necessarily equal to the authored vertex.
        if let Some(&id) = self.originals.get(&float_key(point))
            && self.points[id]==*point { return id; }
        if let Some(&id) = self.cuts.get(point) { return id; }
        let id = self.points.len();
        self.points.push(point.clone());
        self.cuts.insert(point.clone(),id);
        id
    }
}

fn degenerate_fast(points: &[Point], verts: [usize; 3]) -> bool {
    let [a, b, c] = verts;
    if a == b || a == c || b == c { return true; }
    let [a, b, c] = verts.map(|v| points[v].to_double());
    let (u, v) = (c - a, c - b);
    let (lu, lv) = (u.length_squared(), v.length_squared());
    lu == 0.0 || lv == 0.0 || u.cross(v).length_squared() / (lu * lv) < 1e-8
}

fn newell(points: &[Point], verts: &[usize]) -> DVec3 {
    let mut normal = DVec3::ZERO;
    let mut previous = points[verts[verts.len() - 1]].to_double();
    for &v in verts {
        let current = points[v].to_double();
        normal += DVec3::new(
            (previous.y - current.y) * (previous.z + current.z),
            (previous.z - current.z) * (previous.x + current.x),
            (previous.x - current.x) * (previous.y + current.y),
        );
        previous = current;
    }
    normal
}

/// The two coordinates left after projecting along `axis`.
fn projection(axis: usize) -> [usize; 2] {
    match axis { 0 => [1, 2], 1 => [0, 2], _ => [0, 1] }
}

fn side_edges(verts: &[usize], edges: &[usize], tri: [usize; 3]) -> [usize; 3] {
    std::array::from_fn(|k| {
        let (a, b) = (tri[k], tri[(k + 1) % 3]);
        if (a + 1) % verts.len() == b { edges[a] } else { IGNORE }
    })
}

/// `triangulate_poly`: polyfill, or an exact triangulation where that would
/// make slivers. `edges[i]` joins corner `i` to the next one.
pub(super) fn triangulate(
    points: &[Point],
    face: usize,
    verts: &[usize],
    edges: &[usize],
    out: &mut Vec<Tri>,
) -> Result<()> {
    let tri = |corners: [usize; 3]| Tri {
        verts: corners.map(|l| verts[l]),
        face,
        edges: side_edges(verts, edges, corners),
        cut: [false; 3],
        split: false,
    };
    if verts.len() == 3 {
        out.push(tri([0, 1, 2]));
        return Ok(());
    }
    let columns: Vec<_> = verts.iter().map(|&v| points[v].to_vec().to_array()).collect();
    let mut filled = Vec::new();
    solver_triangles(&columns, &mut filled)?;
    if filled.iter().any(|&t| degenerate_fast(points, t.map(|l| verts[l])))
        && triangulate_exact(points, face, verts, edges, out)
    {
        return Ok(());
    }
    out.extend(filled.into_iter().map(tri));
    Ok(())
}

fn triangulate_exact(
    points: &[Point],
    face: usize,
    verts: &[usize],
    edges: &[usize],
    out: &mut Vec<Tri>,
) -> bool {
    let normal = newell(points, verts);
    let axis = (0..3).max_by(|&a, &b| normal[a].abs().total_cmp(&normal[b].abs())).unwrap();
    let reverse = (axis == 1) != (normal[axis] < 0.0);
    let n = verts.len();
    let cdt = cdt::triangulate(
        verts.iter().map(|&v| points[v].clone()).collect(),
        projection(axis),
        &[],
        &[(0..n).collect()],
    );
    // Self-intersecting faces need new points; polyfill handles those.
    if cdt.faces.iter().any(|(f, _)| f.iter().any(|&v| v >= n)) { return false; }
    for (corners, _) in &cdt.faces {
        let &[a, b, c] = corners.as_slice() else { return false; };
        let corners = [a, b, c];
        let sides: [usize; 3] = std::array::from_fn(|i| {
            cdt.edges.get(&key(corners[i], corners[(i + 1) % 3]))
                .and_then(|ids| ids.iter().find(|&&id| id >= cdt.face_edge_offset))
                .map_or(IGNORE, |&id| edges[(id % cdt.face_edge_offset) as usize])
        });
        let (tri, sides) = if reverse {
            ([a, c, b], [sides[2], sides[1], sides[0]])
        } else {
            (corners, sides)
        };
        out.push(Tri { verts: tri.map(|l| verts[l]), face, edges: sides, cut: [false; 3], split: false });
    }
    true
}

enum Itt {
    None,
    Point(Point),
    Segment(Point, Point),
    Coplanar(usize),
}

/// `itt_canon2`: how the intervals the two triangles cut from the shared line
/// overlap.
fn overlap_interval(
    [p1, q1, r1]: [&Point; 3],
    [p2, q2, r2]: [&Point; 3],
    t1: &exact::Triangle,
    t2: &exact::Triangle,
    points: &[Point],
) -> Itt {
    // `interpolate(a, b, t)` is where `ab` crosses the plane of `t`.
    let interpolate = |a: &Point, b: &Point, plane: &exact::Triangle| {
        exact::Triangle::crossing(plane, a, b, points)
    };
    let above = |a: &Point, b: &Point| exact::orient_point([p1, a, b], p2);
    let (first, second) = if above(q1, r2) > 0 {
        if above(r1, r2) > 0 { return Itt::None; }
        if above(r1, q2) > 0 {
            (interpolate(p1, r1, t2), interpolate(p2, r2, t1))
        } else {
            (interpolate(p2, q2, t1), interpolate(p2, r2, t1))
        }
    } else {
        if above(q1, q2) < 0 { return Itt::None; }
        if above(r1, q2) >= 0 {
            (interpolate(p1, r1, t2), interpolate(p1, q1, t2))
        } else {
            (interpolate(p2, q2, t1), interpolate(p1, q1, t2))
        }
    };
    if first == second { Itt::Point(first) } else { Itt::Segment(first, second) }
}

/// `intersect_tri_tri` for `a < b`.
fn intersect_triangles(
    tris: &[Tri],
    planes: &[exact::Triangle],
    points: &[Point],
    a: usize,
    b: usize,
) -> Itt {
    let (t1, t2) = (&planes[a], &planes[b]);
    let [p1, q1, r1] = tris[a].verts.map(|v| &points[v]);
    let [p2, q2, r2] = tris[b].verts.map(|v| &points[v]);
    let separate = |s: [i8; 3]| s[0] != 0 && s[0] == s[1] && s[0] == s[2];
    let first = [p1, q1, r1].map(|p| t2.side_of(p, points));
    if separate(first) { return Itt::None; }
    let second = [p2, q2, r2].map(|p| t1.side_of(p, points));
    if separate(second) { return Itt::None; }
    let [sp1, sq1, sr1] = first;
    let [sp2, sq2, sr2] = second;
    // `itt_canon1`: rotate the second triangle like the first.
    let canon = |one: [&Point; 3], two: [&Point; 3], [sp2, sq2, sr2]: [i8; 3]| {
        let [p, q, r] = one;
        let [u, v, w] = two;
        let meet = |one, two| overlap_interval(one, two, t1, t2, points);
        match sp2.cmp(&0) {
            Ordering::Greater => {
                if sq2 > 0 { meet([p, r, q], [w, u, v]) }
                else if sr2 > 0 { meet([p, r, q], [v, w, u]) }
                else { meet([p, q, r], [u, v, w]) }
            }
            Ordering::Less => {
                if sq2 < 0 { meet([p, q, r], [w, u, v]) }
                else if sr2 < 0 { meet([p, q, r], [v, w, u]) }
                else { meet([p, r, q], [u, v, w]) }
            }
            Ordering::Equal => match (sq2.cmp(&0), sr2.cmp(&0)) {
                (Ordering::Less, Ordering::Less) => meet([p, q, r], [u, v, w]),
                (Ordering::Less, _) => meet([p, r, q], [v, w, u]),
                (Ordering::Greater, Ordering::Greater) => meet([p, r, q], [u, v, w]),
                (Ordering::Greater, _) => meet([p, q, r], [v, w, u]),
                (Ordering::Equal, Ordering::Greater) => meet([p, q, r], [w, u, v]),
                (Ordering::Equal, Ordering::Less) => meet([p, r, q], [w, u, v]),
                (Ordering::Equal, Ordering::Equal) => Itt::Coplanar(b),
            },
        }
    };
    if sp1 > 0 {
        if sq1 > 0 { canon([r1, p1, q1], [p2, r2, q2], [sp2, sr2, sq2]) }
        else if sr1 > 0 { canon([q1, r1, p1], [p2, r2, q2], [sp2, sr2, sq2]) }
        else { canon([p1, q1, r1], [p2, q2, r2], [sp2, sq2, sr2]) }
    } else if sp1 < 0 {
        if sq1 < 0 { canon([r1, p1, q1], [p2, q2, r2], [sp2, sq2, sr2]) }
        else if sr1 < 0 { canon([q1, r1, p1], [p2, q2, r2], [sp2, sq2, sr2]) }
        else { canon([p1, q1, r1], [p2, r2, q2], [sp2, sr2, sq2]) }
    } else if sq1 < 0 {
        if sr1 >= 0 { canon([q1, r1, p1], [p2, r2, q2], [sp2, sr2, sq2]) }
        else { canon([p1, q1, r1], [p2, q2, r2], [sp2, sq2, sr2]) }
    } else if sq1 > 0 {
        if sr1 > 0 { canon([p1, q1, r1], [p2, r2, q2], [sp2, sr2, sq2]) }
        else { canon([q1, r1, p1], [p2, q2, r2], [sp2, sq2, sr2]) }
    } else if sr1 > 0 {
        canon([r1, p1, q1], [p2, q2, r2], [sp2, sq2, sr2])
    } else if sr1 < 0 {
        canon([r1, p1, q1], [p2, r2, q2], [sp2, sr2, sq2])
    } else {
        Itt::Coplanar(b)
    }
}

/// The input of one constrained triangulation (`CDT_data`).
#[derive(Default)]
struct Patch {
    points: Vec<Point>,
    constraints: Vec<[usize; 2]>,
    faces: Vec<Vec<usize>>,
    tris: Vec<usize>,
    reversed: Vec<bool>,
    axis: usize,
}

impl Patch {
    fn point(&mut self, p: &Point) -> usize {
        self.points.push(p.clone());
        self.points.len() - 1
    }

    fn triangle(&mut self, t: usize, tris: &[Tri], planes: &[exact::Triangle], points: &[Point]) {
        let [a, b, c] = tris[t].verts.map(|v| self.point(&points[v]));
        let reversed = planes[t].component_positive(self.axis, points) == (self.axis == 1);
        self.faces.push(if reversed { vec![a, c, b] } else { vec![a, b, c] });
        self.tris.push(t);
        self.reversed.push(reversed);
    }

    fn meet(&mut self, itt: &Itt) {
        match itt {
            Itt::Point(p) => {
                self.point(p);
            }
            Itt::Segment(a, b) => {
                let edge = [self.point(a), self.point(b)];
                self.constraints.push(edge);
            }
            Itt::None | Itt::Coplanar(_) => {}
        }
    }

    fn solve(&mut self) -> cdt::Triangulation {
        cdt::triangulate(std::mem::take(&mut self.points), projection(self.axis), &self.constraints, &self.faces)
    }

    /// `cdt_tri_as_imesh_face` for the output face `corners` of input `from`.
    fn output(
        &self,
        cdt: &cdt::Triangulation,
        corners: &[usize],
        from: usize,
        tris: &[Tri],
        arena: &mut Arena,
    ) -> Tri {
        let corners = [corners[0], corners[1], corners[2]];
        let verts = corners.map(|v| arena.add(&cdt.points[v]));
        let source = |a: usize, b: usize| {
            let Some(ids) = cdt.edges.get(&key(a, b)) else { return (IGNORE, false); };
            let mut loose = false;
            for &id in ids {
                if id < cdt.face_edge_offset {
                    loose = true;
                    continue;
                }
                let input = (id / cdt.face_edge_offset) as usize - 1;
                let at = (id % cdt.face_edge_offset) as usize;
                let edges = tris[self.tris[input]].edges;
                let edge = edges[if self.reversed[input] { 2 - at } else { at }];
                if edge != IGNORE { return (edge, false); }
            }
            (IGNORE, loose)
        };
        let [a, b, c] = corners;
        let (verts, sides) = if self.reversed[from] {
            ([verts[0], verts[2], verts[1]], [source(a, c), source(c, b), source(b, a)])
        } else {
            (verts, [source(a, b), source(b, c), source(c, a)])
        };
        Tri {
            verts,
            face: tris[self.tris[from]].face,
            edges: sides.map(|s| s.0),
            cut: sides.map(|s| s.1),
            split: true,
        }
    }
}

struct Cluster {
    tris: Vec<usize>,
    bounds: Bounds,
}

/// Iteration order of Blender's reserved open-addressed Map. Cluster order
/// feeds the CDT and, later, the arena IDs of vertices created by the CDT.
fn map_order(reserved: usize, hashes: impl Iterator<Item=u64>) -> impl Iterator<Item=usize> {
    let mut slots = vec![IGNORE;(2*reserved).next_power_of_two()];
    let mask = slots.len()-1;
    for (i,mut hash) in hashes.enumerate() {
        let mut perturb = hash;
        loop {
            let entry = &mut slots[hash as usize&mask];
            if *entry==IGNORE { *entry=i; break; }
            perturb >>= 5;
            hash = hash.wrapping_mul(5).wrapping_add(1).wrapping_add(perturb);
        }
    }
    slots.into_iter().filter(|&i| i!=IGNORE)
}

/// `find_clusters`: coplanar triangles that overlap are triangulated together.
fn clusters(
    pairs: &[(usize, usize)],
    itts: &[Itt],
    planes: &[exact::Triangle],
    bounds: impl Fn(usize) -> Bounds,
    points: &[Point],
) -> Vec<Vec<usize>> {
    if !itts.iter().any(|itt| matches!(itt,Itt::Coplanar(_))) { return Vec::new(); }
    let mut seen = rustc_hash::FxHashSet::default();
    let mut coplanar = Vec::new();
    for i in map_order(2*pairs.len(),pairs.iter().map(|&(a,b)| a as u64^(b as u64).wrapping_mul(19_349_669))) {
        if matches!(itts[i],Itt::Coplanar(_)) {
            let (a,b) = pairs[i];
            coplanar.extend([a,b].into_iter().filter(|&t| seen.insert(t)));
        }
    }
    let mut hashes = Vec::new();
    let reserve_planes = coplanar.len();
    let mut ids = FxHashMap::default();
    let mut planes_of = Vec::<Vec<Cluster>>::new();
    let strictly = |a: Bounds, b: Bounds| a.lo.cmplt(b.hi).all() && b.lo.cmplt(a.hi).all();
    for t in coplanar {
        let key = planes[t].plane_key(points);
        let plane = if let Some(&at) = ids.get(&key) { at } else {
            let at = planes_of.len();
            hashes.push(exact::plane_hash(&key));
            ids.insert(key,at);
            planes_of.push(Vec::new());
            at
        };
        let row = &mut planes_of[plane];
        let this = bounds(t);
        let mut hits = row.iter().enumerate().filter_map(|(i,c)| strictly(this,c.bounds).then_some(i));
        let first = hits.next();
        let second = hits.next();
        let grow = |c: &mut Cluster, t: usize| {
            c.tris.push(t);
            c.bounds = Bounds { lo: c.bounds.lo.min(this.lo), hi: c.bounds.hi.max(this.hi) };
        };
        match (first,second) {
            (None,_) => row.push(Cluster { tris: vec![t], bounds: this }),
            (Some(i),None) => grow(&mut row[i], t),
            _ => {
                let mut merged = Cluster { tris: vec![t], bounds: this };
                row.retain_mut(|cluster| {
                    if !strictly(this,cluster.bounds) { return true; }
                    merged.tris.append(&mut cluster.tris);
                    merged.bounds.lo = merged.bounds.lo.min(cluster.bounds.lo);
                    merged.bounds.hi = merged.bounds.hi.max(cluster.bounds.hi);
                    false
                });
                row.insert(0,merged);
            }
        }
    }
    map_order(reserve_planes,hashes.into_iter())
        .flat_map(|i| std::mem::take(&mut planes_of[i]))
        .filter(|c| c.tris.len()>1).map(|c| c.tris).collect()
}

#[derive(Default)]
pub(crate) struct ExactOverlapCache(Mutex<Option<(blake3::Hash,Arc<Bvh>)>>);

impl ExactOverlapCache {
    pub(crate) fn clear(&self) {
        *self.0.lock().unwrap_or_else(|e|e.into_inner()) = None;
    }
}

fn expanded(b: Bounds, amount: Vec3) -> Bounds {
    Bounds {lo:b.lo-amount,hi:b.hi+amount}
}

fn aabb(b: Bounds) -> Aabb {
    Aabb::new(BvhVector::new(b.lo.x,b.lo.y,b.lo.z), BvhVector::new(b.hi.x,b.hi.y,b.hi.z))
}

fn parry_tree(bounds: &[Bounds], indexed: &[usize], cache: Option<&ExactOverlapCache>) -> Arc<Bvh> {
    let build = || {
        let leaves: Vec<_> = indexed.iter().map(|&t| aabb(bounds[t])).collect();
        Arc::new(Bvh::from_leaves(BvhBuildStrategy::Binned, &leaves))
    };
    // Retain only one bounded tree per document and do not hash tiny inputs.
    let Some(cache) = cache.filter(|_| (1_024..=1_048_576).contains(&indexed.len())) else {return build();};
    let mut trace = exact::BooleanTrace::start();
    let mut hash = blake3::Hasher::new();
    for &at in indexed {
        let b = bounds[at];
        hash.update(bytemuck::cast_slice(&[b.lo.to_array(),b.hi.to_array()]));
    }
    let key = hash.finalize();
    {
        let mut entry = cache.0.lock().unwrap_or_else(|e|e.into_inner());
        if let Some((old,tree)) = &*entry && *old==key {
            trace.phase("exact target BVH cache hit");
            return Arc::clone(tree);
        }
        *entry = None;
    }
    let tree = build();
    trace.phase("exact target BVH build");
    *cache.0.lock().unwrap_or_else(|e|e.into_inner()) = Some((key,Arc::clone(&tree)));
    tree
}

/// The triangle pairs whose padded boxes overlap, as CSR rows in triangle order.
fn overlaps(
    tris: &[Tri],
    bounds: &[Bounds],
    shape: &[usize],
    shapes: usize,
    use_self: bool,
    largest: f32,
    pad: Vec3,
    cache: Option<&ExactOverlapCache>,
) -> (Vec<usize>, Vec<usize>) {
    let epsilon = Vec3::splat(f32::EPSILON);
    let padded = |b| expanded(expanded(b,pad),epsilon);
    // Parry scores split boxes in binary32. Keep centers, extents and
    // three-axis products finite; the exact solver handles larger inputs.
    let wide = f64::from(largest)*4.0;
    if shapes==2 && !use_self && u32::try_from(bounds.len()).is_ok()
        && wide*wide*wide < f64::from(f32::MAX)
    {
        return opposite_overlaps(tris,bounds,shape,pad,cache);
    }
    let boxes: Vec<_> = bounds.iter().copied().map(padded).collect();
    let tree = Tree::new(boxes);
    let row = |i: usize, out: &mut Vec<usize>| {
        tree.overlaps(i,None,out);
        out.retain(|&j| j != i && (shapes == 1 || tris[i].face != tris[j].face));
    };
    const CHUNK: usize = 1024;
    let chunks: Vec<_> = (0..tris.len().div_ceil(CHUNK))
        .into_par_iter()
        .map(|chunk| {
            let (mut counts, mut all, mut found) = (Vec::new(), Vec::new(), Vec::new());
            for i in chunk * CHUNK..((chunk + 1) * CHUNK).min(tris.len()) {
                row(i, &mut found);
                counts.push(found.len());
                all.extend_from_slice(&found);
            }
            (counts, all)
        })
        .collect();
    let mut offsets = Vec::with_capacity(tris.len() + 1);
    offsets.push(0);
    let mut others = Vec::new();
    for (counts, all) in chunks {
        for n in counts { offsets.push(offsets.last().unwrap() + n); }
        others.extend(all);
    }
    (offsets, others)
}

/// Query each two-operand pair once. Transpose the row into the other operand
/// instead of walking and sorting a second set of BVH queries.
fn opposite_overlaps(
    tris: &[Tri], bounds: &[Bounds], shape: &[usize], pad: Vec3, cache: Option<&ExactOverlapCache>,
) -> (Vec<usize>,Vec<usize>) {
    let count = tris.iter().filter(|t| shape[t.face]==0).count();
    let mut groups = [Vec::with_capacity(count),Vec::with_capacity(tris.len()-count)];
    for (t,tri) in tris.iter().enumerate() { groups[shape[tri.face]].push(t); }
    let [mut indexed,mut queries] = groups;
    if cache.is_none() && queries.len()>indexed.len() { std::mem::swap(&mut queries,&mut indexed); }
    if queries.is_empty() || indexed.is_empty() { return (vec![0;tris.len()+1],Vec::new()); }

    const CHUNK: usize = 1024;
    let tree = parry_tree(bounds,&indexed,cache);
    let epsilon = Vec3::splat(f32::EPSILON);
    let padded = |b| expanded(expanded(b,pad),epsilon);
    // Invert both outward expansions conservatively. The tree itself need
    // not be rebuilt when movement changes the pair's global padding.
    let wider = |b: Bounds| aabb(Bounds {
        lo: Vec3::from_array(std::array::from_fn(|k| ((b.lo[k].next_down()-epsilon[k]).next_down()-pad[k]).next_down())),
        hi: Vec3::from_array(std::array::from_fn(|k| ((b.hi[k].next_up()+epsilon[k]).next_up()+pad[k]).next_up())),
    });
    let chunks: Vec<_> = queries.par_chunks(CHUNK).map(|rows| {
        let mut counts = Vec::with_capacity(rows.len());
        let mut hits = Vec::new();
        let mut found = Vec::new();
        for &t in rows {
            let query = padded(bounds[t]);
            let broad = wider(query);
            found.clear();
            found.extend(tree.intersect_aabb(&broad).map(|i| indexed[i as usize]).filter(|&i| {
                let b = padded(bounds[i]);
                query.lo.cmple(b.hi).all() && b.lo.cmple(query.hi).all()
            }));
            found.sort_unstable();
            counts.push(found.len());
            hits.extend_from_slice(&found);
        }
        (counts,hits)
    }).collect();
    drop(tree);
    let mut offsets = vec![0;tris.len()+1];
    for (rows,(counts,hits)) in queries.chunks(CHUNK).zip(&chunks) {
        for (&t,&count) in rows.iter().zip(counts) { offsets[t+1] = count; }
        for &t in hits { offsets[t+1] += 1; }
    }
    let mut total = 0;
    for count in &mut offsets[1..] {
        total += *count;
        *count = total;
    }
    let mut others = vec![0;total];
    let mut write = offsets[..tris.len()].to_vec();
    for (rows,(counts,hits)) in queries.chunks(CHUNK).zip(chunks) {
        let mut start = 0;
        for (&t,count) in rows.iter().zip(counts) {
            let end = start+count;
            let row = &hits[start..end];
            others[offsets[t]..offsets[t+1]].copy_from_slice(row);
            for &u in row {
                others[write[u]] = t;
                write[u] += 1;
            }
            start=end;
        }
    }
    (offsets,others)
}

#[cfg(test)]
mod overlap_tests {
    use super::*;

    #[test]
    fn moving_query_reuses_unpadded_bvh_without_losing_touching_bounds() {
        let bounds = |x:f32| Bounds {lo:Vec3::new(x,0.0,0.0),hi:Vec3::new(x+1.0,1.0,1.0)};
        let mut boxes: Vec<_> = (0..1024).map(|i| bounds(4.0*i as f32)).collect();
        boxes.push(bounds(2.0));
        let tris: Vec<_> = (0..boxes.len()).map(|face|Tri {
            verts:[0;3],face,edges:[IGNORE;3],cut:[false;3],split:false,
        }).collect();
        let mut shape = vec![0;1025];
        shape[1024]=1;
        let cache = ExactOverlapCache::default();
        let small_pad = Vec3::splat(f32::EPSILON);
        let first = opposite_overlaps(&tris,&boxes,&shape,small_pad,Some(&cache));
        assert!(first.1.is_empty());
        let (key,tree) = cache.0.lock().unwrap().as_ref().map(|(k,t)|(*k,Arc::clone(t))).unwrap();

        let pad = Vec3::splat(2.0*f32::EPSILON);
        boxes[1024]=bounds(1.0+pad.x);
        let (offsets,pairs) = opposite_overlaps(&tris,&boxes,&shape,pad,Some(&cache));
        assert_eq!(&pairs[offsets[0]..offsets[1]],&[1024]);
        assert_eq!(&pairs[offsets[1024]..offsets[1025]],&[0]);
        assert_eq!(pairs.len(),2);
        let entry = cache.0.lock().unwrap();
        let (reuse_key,reuse_tree) = entry.as_ref().unwrap();
        assert_eq!(key,*reuse_key);
        assert!(Arc::ptr_eq(&tree,reuse_tree));
    }
}

/// Split `tris` where they cross. The result is in input triangle order.
pub(super) fn intersect(
    arena: &mut Arena,
    input: Vec<Tri>,
    planes: &[exact::Triangle],
    shape: &[usize],
    shapes: usize,
    use_self: bool,
    cache: Option<&ExactOverlapCache>,
) -> Vec<Tri> {
    let mut perf = exact::BooleanTrace::start();
    let tris = input.as_slice();
    let points = &arena.points;
    let boxes: Vec<_> = tris.iter()
        .map(|t| Bounds::triangle(t.verts.map(|v| points[v].to_vec())))
        .collect();
    let largest = boxes.iter().fold(0.0_f32, |m, b| m.max(b.lo.abs().max_element()).max(b.hi.abs().max_element()));
    let pad = Vec3::splat(if largest == 0.0 { f32::EPSILON } else { 2.0 * f32::EPSILON * largest } * 10.0);
    let (offsets, others) = overlaps(tris, &boxes, shape, shapes, use_self,largest,pad,cache);
    perf.phase("exact BVH overlap");
    let row = |t: usize| &others[offsets[t]..offsets[t + 1]];
    let mut pairs = Vec::with_capacity(others.len()/2);
    let mut directed = vec![0;others.len()];
    // Both query rows contain an overlapping pair and are sorted by triangle.
    for t in 0..tris.len() {
        let neighbors = row(t);
        for (i,&other) in neighbors.iter().enumerate().skip(neighbors.partition_point(|&o| o<t)) {
            let back = row(other).binary_search(&t).unwrap();
            directed[offsets[t]+i] = pairs.len();
            directed[offsets[other]+back] = pairs.len();
            pairs.push((t,other));
        }
    }
    let itts: Vec<_> = pairs.par_iter()
        .map(|&(a, b)| intersect_triangles(tris, planes, points, a, b))
        .collect();
    perf.phase("exact triangle intersections");
    let groups = clusters(&pairs, &itts, planes, |i|expanded(boxes[i],pad), points);
    let mut cluster_of = vec![IGNORE; tris.len()];
    for (c, group) in groups.iter().enumerate() {
        for &t in group { cluster_of[t] = c; }
    }
    let meetings = |t: usize| row(t).iter().zip(&directed[offsets[t]..offsets[t+1]])
        .map(|(&other,&pair)| (other,&itts[pair]));
    let mut patches: Vec<_> = (0..tris.len())
        .filter(|&t| cluster_of[t] == IGNORE && offsets[t] != offsets[t + 1])
        .filter_map(|t| {
            if meetings(t).all(|(_,i)| matches!(i, Itt::None)) { return None; }
            let mut patch = Patch { axis: planes[t].axis, ..Patch::default() };
            patch.triangle(t, tris, planes, points);
            for (_,meeting) in meetings(t) {
                match meeting {
                    &Itt::Coplanar(source) => patch.triangle(source, tris, planes, points),
                    found => patch.meet(found),
                }
            }
            Some(patch)
        })
        .collect();
    let mut grouped: Vec<_> = groups.iter().enumerate().map(|(c, group)| {
        let mut patch = Patch { axis: planes[group[0]].axis, ..Patch::default() };
        for &t in group { patch.triangle(t, tris, planes, points); }
        for &t in group {
            for (other,meeting) in meetings(t) {
                if cluster_of[other] != c { patch.meet(meeting); }
            }
        }
        patch
    }).collect();
    drop(directed);
    drop(others);
    drop(offsets);
    drop(itts);
    drop(pairs);
    drop(boxes);
    perf.phase("exact patch inputs");
    let solved: Vec<_> = patches.par_iter_mut().map(Patch::solve).collect();
    let cluster_solved: Vec<_> = grouped.par_iter_mut().map(Patch::solve).collect();
    perf.phase("exact CDT");
    // Vertex ids follow this order: the lone triangles, then the clusters.
    let mut split = Vec::<(usize,Vec<Tri>)>::with_capacity(patches.len()+groups.iter().map(Vec::len).sum::<usize>());
    for (patch, cdt) in patches.iter().zip(&solved) {
        let t = patch.tris[0];
        let from = patch.tris.iter().rposition(|&i| i == t).unwrap();
        let pieces: Vec<_> = cdt.faces.iter()
            .filter(|(_, origins)| origins.contains(&(from as u32)))
            .map(|(corners, _)| patch.output(cdt, corners, from, tris, arena))
            .collect();
        if !pieces.is_empty() { split.push((t,pieces)); }
    }
    for (patch, cdt) in grouped.iter().zip(&cluster_solved) {
        let mut pieces: Vec<Vec<Tri>> = patch.tris.iter().map(|_| Vec::new()).collect();
        for (corners, origins) in &cdt.faces {
            for &from in origins {
                pieces[from as usize].push(patch.output(cdt, corners, from as usize, tris, arena));
            }
        }
        split.extend(patch.tris.iter().copied().zip(pieces));
    }
    drop(solved);
    drop(cluster_solved);
    drop(patches);
    drop(grouped);
    replace_triangles(input,split)
}

fn replace_triangles(mut input: Vec<Tri>, mut split: Vec<(usize,Vec<Tri>)>) -> Vec<Tri> {
    if split.is_empty() { return input; }
    split.sort_unstable_by_key(|&(t,_)| t);
    let len = input.len()-split.len()+split.iter().map(|(_,row)| row.len()).sum::<usize>();
    if split.iter().all(|(_,row)| !row.is_empty()) {
        // Every replacement either leaves the count unchanged or grows it.
        // Work back to front so untouched triangles need no second buffer.
        let mut read = input.len();
        let mut write = len;
        input.reserve_exact(len-read);
        input.resize(len,input[0]);
        for (t,row) in split.into_iter().rev() {
            let end = write-(read-t-1);
            if end != t+1 { input.copy_within(t+1..read,end); }
            write = end-row.len();
            input[write..end].copy_from_slice(&row);
            read = t;
        }
        input
    } else {
        let mut out = Vec::with_capacity(len);
        let mut start = 0;
        for (t,row) in split {
            out.extend_from_slice(&input[start..t]);
            out.extend(row);
            start=t+1;
        }
        out.extend_from_slice(&input[start..]);
        out
    }
}

//! `polymesh_from_trimesh_with_dissolve` (`mesh_boolean.cc`): the triangles of
//! each input polygon are joined back and the vertices that only existed for the
//! triangulation are removed.
use super::{IGNORE, Point, key, nary::Tri};
use glam::DVec3;
use rustc_hash::FxHashMap;

pub(super) struct Polygons {
    pub offsets: Vec<usize>,
    pub verts: Vec<usize>,
    pub edges: Vec<usize>,
    pub cut: Vec<bool>,
    pub sources: Vec<(usize, bool)>,
}

impl Polygons {
    pub fn new(faces: usize, corners: usize) -> Self {
        let mut offsets = Vec::with_capacity(faces+1);
        offsets.push(0);
        Self { offsets, verts: Vec::with_capacity(corners), edges: Vec::with_capacity(corners),
            cut: Vec::with_capacity(corners), sources: Vec::with_capacity(faces) }
    }

    pub fn push(&mut self, verts: &[usize], edges: &[usize], cut: impl IntoIterator<Item=bool>, source: (usize,bool)) {
        self.verts.extend_from_slice(verts);
        self.edges.extend_from_slice(edges);
        self.cut.extend(cut);
        self.offsets.push(self.verts.len());
        self.sources.push(source);
    }
}

/// `left` runs the edge from the lower vertex id.
struct Shared {
    ends: [usize; 2],
    left: usize,
    right: usize,
    orig: usize,
    cut: bool,
    dissolvable: bool,
}

struct Part {
    verts: Vec<usize>,
    edges: Vec<usize>,
    flipped: bool,
    merged: bool,
}

#[derive(Default)]
pub(super) struct Merger {
    ids: FxHashMap<[usize; 2], usize>,
    edges: Vec<Shared>,
    parts: Vec<Part>,
    order: Vec<(f64, usize)>,
}

fn normal(points: &[Point], [a, b, c]: [usize; 3]) -> DVec3 {
    let [a, b, c] = [a, b, c].map(|v| points[v].to_double());
    (b - a).cross(c - a)
}

fn cyclic_equal(a: &[usize], b: &[usize]) -> bool {
    a.len() == b.len()
        && (0..a.len()).any(|start| (0..a.len()).all(|i| a[(start + i) % a.len()] == b[i]))
}

/// The input polygon, when its two untouched halves are still here.
fn restored_quad(a: &Tri, b: &Tri, polygon: &[usize]) -> bool {
    if polygon.len() != 4 { return false; }
    for i in 0..3 {
        for j in 0..3 {
            if a.verts[(i + 1) % 3] != b.verts[j] || a.verts[i] != b.verts[(j + 1) % 3] { continue; }
            return a.edges[i] == IGNORE
                && cyclic_equal(
                    &[a.verts[(i + 1) % 3], a.verts[(i + 2) % 3], a.verts[i], b.verts[(j + 2) % 3]],
                    polygon,
                );
        }
    }
    false
}

impl Merger {
    /// `merge_tris_for_face`; `flipped[i]` marks triangles the Boolean turned.
    pub(super) fn face(
        &mut self,
        points: &[Point],
        face: usize,
        polygon: &[usize],
        polygon_edges: &[usize],
        tris: &[(Tri, bool)],
        out: &mut Polygons,
    ) {
        let [first, rest @ ..] = tris else { return; };
        if rest.is_empty() {
            out.push(&first.0.verts,&first.0.edges,first.0.cut,(face,first.1));
            return;
        }
        let first_normal = normal(points, first.0.verts);
        if let [second] = rest
            && first_normal.dot(normal(points, second.0.verts)) > 0.0
            && restored_quad(&first.0, &second.0, polygon)
        {
            out.push(polygon,polygon_edges,[false;4],(face,false));
            return;
        }
        for facing in [first_normal, -first_normal] {
            self.collect(points, tris, facing);
            self.dissolve(points);
            for part in self.parts.drain(..).filter(|p| !p.merged) {
                out.verts.extend(part.verts);
                out.edges.extend(part.edges.iter().map(|&e| self.edges[e].orig));
                out.cut.extend(part.edges.iter().map(|&e| self.edges[e].cut));
                out.offsets.push(out.verts.len());
                out.sources.push((face,part.flipped));
            }
        }
    }

    fn collect(&mut self, points: &[Point], tris: &[(Tri, bool)], facing: DVec3) {
        self.ids.clear();
        self.edges.clear();
        self.parts.clear();
        for (tri, flipped) in tris {
            if facing.dot(normal(points, tri.verts)) <= 0.0 { continue; }
            let f = self.parts.len();
            let sides = std::array::from_fn::<_, 3, _>(|i| {
                let (u, v) = (tri.verts[i], tri.verts[(i + 1) % 3]);
                let ends = key(u, v);
                let id = *self.ids.entry(ends).or_insert_with(|| {
                    self.edges.push(Shared {
                        ends,
                        left: IGNORE,
                        right: IGNORE,
                        orig: tri.edges[i],
                        cut: tri.cut[i],
                        dissolvable: tri.edges[i] == IGNORE && !tri.cut[i],
                    });
                    self.edges.len() - 1
                });
                let edge = &mut self.edges[id];
                if edge.dissolvable && tri.edges[i] != IGNORE {
                    edge.dissolvable = false;
                    edge.orig = tri.edges[i];
                }
                if edge.dissolvable && tri.cut[i] {
                    edge.dissolvable = false;
                    edge.cut = true;
                }
                let slot = if ends[0] == u { &mut edge.left } else { &mut edge.right };
                if *slot == IGNORE { *slot = f; } else { edge.dissolvable = false; }
                id
            });
            self.parts.push(Part {
                verts: tri.verts.to_vec(),
                edges: sides.to_vec(),
                flipped: *flipped,
                merged: false,
            });
        }
    }

    /// Longest first, while the result keeps one boundary and no repeated vertex.
    fn dissolve(&mut self, points: &[Point]) {
        self.order.clear();
        self.order.extend(self.edges.iter().enumerate().filter(|(_, e)| e.dissolvable).map(|(i, e)| {
            let [u, v] = e.ends;
            (points[u].to_double().distance_squared(points[v].to_double()), i)
        }));
        super::reference_sort(&mut self.order, |edge| std::cmp::Reverse(edge.0.to_bits()));
        for &(_, me) in &self.order {
            let (left, right) = (self.edges[me].left, self.edges[me].right);
            if left == IGNORE || right == IGNORE || left == right { continue; }
            let ends = self.edges[me].ends;
            let (a, b) = (&self.parts[left], &self.parts[right]);
            let (Some(a_at), Some(b_at)) = (
                a.edges.iter().position(|&e| e == me),
                b.edges.iter().position(|&e| e == me),
            ) else { continue; };
            if a.edges.iter().any(|&e| e != me && self.edges[e].right == right)
                || a.verts.iter().any(|v| !ends.contains(v) && b.verts.contains(v))
            {
                continue;
            }
            let (a_len, b_len) = (a.verts.len(), b.verts.len());
            let mut verts = Vec::with_capacity(a_len + b_len - 2);
            let mut edges = Vec::with_capacity(a_len + b_len - 2);
            verts.extend_from_slice(&a.verts[..a_at]);
            edges.extend_from_slice(&a.edges[..a_at]);
            for step in 1..b_len {
                let i = (b_at + step) % b_len;
                let e = b.edges[i];
                verts.push(b.verts[i]);
                edges.push(e);
                let edge = &mut self.edges[e];
                if b.verts[i] == edge.ends[0] { edge.left = left; } else { edge.right = left; }
            }
            verts.extend_from_slice(&a.verts[a_at + 1..]);
            edges.extend_from_slice(&a.edges[a_at + 1..]);
            self.parts[right].merged = true;
            self.parts[left].verts = verts;
            self.parts[left].edges = edges;
            self.edges[me].left = IGNORE;
            self.edges[me].right = IGNORE;
        }
    }
}

/// `find_dissolve_verts` and `dissolve_verts`: drop new vertices that sit on a
/// straight line between the same two neighbours in every face.
pub(super) fn dissolve_vertices(points: &[Point], originals: usize, faces: &mut Polygons) {
    if points.len()==originals { return; }
    let mut neighbors = vec![None; points.len() - originals];
    for span in faces.offsets.windows(2) {
        let verts = &faces.verts[span[0]..span[1]];
        let n = verts.len();
        for (i,&v) in verts.iter().enumerate() {
            if v < originals { continue; }
            let ends = key(verts[(i+n-1)%n],verts[(i+1)%n]);
            let slot = &mut neighbors[v - originals];
            match *slot {
                None => *slot = Some(ends),
                Some(seen) if seen != ends => *slot = Some([IGNORE; 2]),
                _ => {}
            }
        }
    }
    let straight: Vec<_> = neighbors.into_iter().enumerate().map(|(i, row)| {
        row.is_some_and(|[u, w]| {
            if u == IGNORE { return false; }
            let v = points[originals + i].to_double();
            let left = (v - points[u].to_double()).normalize_or_zero();
            let right = (points[w].to_double() - v).normalize_or_zero();
            (left.dot(right) - 1.0).abs() < 1e-4
        })
    }).collect();
    if !straight.contains(&true) { return; }
    let removed = |v: usize| v >= originals && straight[v - originals];
    let (mut out_face, mut out_corner) = (0,0);
    let mut read_corner = 0;
    for f in 0..faces.sources.len() {
        let end = faces.offsets[f+1];
        let write_start = out_corner;
        for i in read_corner..end {
            if removed(faces.verts[i]) { continue; }
            faces.verts[out_corner] = faces.verts[i];
            faces.edges[out_corner] = faces.edges[i];
            faces.cut[out_corner] = faces.cut[i];
            out_corner += 1;
        }
        read_corner = end;
        if out_corner-write_start < 3 {
            out_corner = write_start;
        } else {
            faces.sources[out_face] = faces.sources[f];
            out_face += 1;
            faces.offsets[out_face] = out_corner;
        }
    }
    faces.sources.truncate(out_face);
    faces.offsets.truncate(out_face+1);
    faces.verts.truncate(out_corner);
    faces.edges.truncate(out_corner);
    faces.cut.truncate(out_corner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;

    #[test]
    fn dissolve_keeps_the_next_polygons_read_offset() {
        let points = [
            Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z, Vec3::Y+Vec3::Z, Vec3::X*0.5,
        ].map(Point::from_vec);
        let mut polygons = Polygons::new(2,7);
        polygons.push(&[0,5,1,2], &[10,11,12,13], [false;4], (0,false));
        polygons.push(&[2,3,4], &[20,21,22], [true,false,false], (1,false));
        dissolve_vertices(&points,5,&mut polygons);
        assert_eq!(polygons.offsets,[0,3,6]);
        assert_eq!(polygons.verts,[0,1,2,2,3,4]);
        assert_eq!(polygons.edges,[10,12,13,20,21,22]);
        assert_eq!(polygons.cut,[false,false,false,true,false,false]);
    }
}

//! UV charts on face corners. Neither editing nor cutting a chart changes mesh topology.

mod pack;
mod clipboard;
pub use clipboard::ClipboardIsland;
mod project;
mod solve;

pub use pack::{Box2, Island, Margin, PackOptions, Rotation, Transform, pack};
pub use project::{
    Bounds, Projection, bound_projection, correct_face_aspect, project, reset, smart_project,
};
pub use solve::{UnwrapMethod, minimize_stretch, unwrap};

use anyhow::{Result, ensure};
use ba_blend::mesh::Mesh;
use glam::{DVec2, DVec3};
use std::ops::Range;

pub type Chart = Vec<usize>;

#[derive(Clone, Copy)]
struct Loop {
    face: usize,
    next: usize,
    vert: usize,
    edge: usize,
}

/// Validated polygon/corner references and the two-sided edge adjacency.
pub struct Topology<'a> {
    mesh: &'a Mesh,
    loops: Vec<Loop>,
    radial: Vec<Option<usize>>,
    first: Vec<Option<usize>>,
    edge_use: Vec<usize>,
    pub selected: &'a [bool],
    pub seams: &'a [bool],
}

fn point(co: [f32; 3]) -> DVec3 {
    DVec3::new(co[0].into(), co[1].into(), co[2].into())
}

impl<'a> Topology<'a> {
    pub fn new(mesh: &'a Mesh, selected: &'a [bool], seams: &'a [bool]) -> Result<Self> {
        let n = mesh.corner_verts.len();
        ensure!(
            mesh.face_count() == selected.len() && mesh.edges.len() == seams.len(),
            "invalid UV selection or seam buffer"
        );
        ensure!(mesh.corner_edges.len() == n, "invalid mesh corner edges");
        ensure!(
            mesh.positions.iter().flatten().all(|v| v.is_finite()),
            "non-finite mesh coordinates"
        );
        let mut this = Self {
            mesh,
            loops: Vec::with_capacity(n),
            radial: vec![None; n],
            first: vec![None; seams.len()],
            edge_use: vec![0; seams.len()],
            selected,
            seams,
        };
        for f in 0..selected.len() {
            let r = this.face(f);
            ensure!(
                r.start == this.loops.len() && r.start <= r.end && r.end <= n,
                "invalid mesh face offsets"
            );
            for l in r.clone() {
                let vert = mesh.corner_verts[l] as usize;
                let edge = mesh.corner_edges[l] as usize;
                ensure!(
                    vert < mesh.positions.len() && edge < seams.len(),
                    "invalid UV corner reference"
                );
                let next = if l + 1 == r.end { r.start } else { l + 1 };
                this.loops.push(Loop {
                    face: f,
                    next,
                    vert,
                    edge,
                });
                if let Some(other) = this.first[edge] {
                    match this.edge_use[edge] {
                        1 if this.loops[other].face != f => {
                            this.radial[l] = Some(other);
                            this.radial[other] = Some(l);
                        }
                        2 => {
                            if let Some(prev) = this.radial[other].take() {
                                this.radial[prev] = None;
                            }
                        }
                        _ => (),
                    }
                } else {
                    this.first[edge] = Some(l);
                }
                this.edge_use[edge] += 1;
            }
        }
        ensure!(this.loops.len() == n, "invalid mesh corner count");
        Ok(this)
    }

    pub fn face(&self, face: usize) -> Range<usize> {
        self.mesh.face_offsets[face] as usize..self.mesh.face_offsets[face + 1] as usize
    }

    pub fn selected_faces(&self) -> impl Iterator<Item = usize> + '_ {
        self.selected
            .iter()
            .enumerate()
            .filter_map(|(f, &on)| on.then_some(f))
    }

    pub fn corners<'b>(&'b self, chart: &'b [usize]) -> impl Iterator<Item = usize> + Clone + 'b {
        chart.iter().flat_map(|&f| self.face(f))
    }

    fn position(&self, l: usize) -> DVec3 {
        point(self.mesh.positions[self.loops[l].vert])
    }

    fn normal(&self, f: usize) -> DVec3 {
        let r = self.face(f);
        if r.is_empty() {
            return DVec3::ZERO;
        }
        let origin = self.position(r.start);
        r.map(|l| (self.position(l) - origin).cross(self.position(self.loops[l].next) - origin))
            .sum()
    }

    fn pair(&self, l: usize) -> Option<[(usize, usize); 2]> {
        let m = self.radial[l]?;
        let (a, b) = (self.loops[l].next, self.loops[m].next);
        let vert = |c: usize| self.loops[c].vert;
        if vert(l) == vert(a) {
            return None;
        }
        if vert(l) == vert(b) && vert(a) == vert(m) {
            Some([(l, b), (a, m)])
        } else if vert(l) == vert(m) && vert(a) == vert(b) {
            Some([(l, m), (a, b)])
        } else {
            None
        }
    }

    fn joined(
        &self,
        loop_id: usize,
        uvs: Option<&[DVec2]>,
        pins: Option<(&[DVec2], &[bool])>,
        labels: Option<&[usize]>,
    ) -> bool {
        let l = self.loops[loop_id];
        if self.seams[l.edge] {
            return false;
        }
        let Some(m) = self.radial[loop_id] else {
            return false;
        };
        let other = self.loops[m].face;
        if !self.selected[other] || labels.is_some_and(|v| v[l.face] != v[other]) {
            return false;
        }
        self.pair(loop_id).is_some_and(|pairs| {
            pairs.into_iter().all(|(a, b)| {
                uvs.is_none_or(|uv| uv[a] == uv[b])
                    && pins.is_none_or(|(uv, pin)| !(pin[a] && pin[b]) || uv[a] == uv[b])
            })
        })
    }

    fn groups(
        &self,
        uvs: Option<&[DVec2]>,
        pins: Option<(&[DVec2], &[bool])>,
        labels: Option<&[usize]>,
    ) -> Vec<Chart> {
        let mut visited = vec![false; self.selected.len()];
        let mut charts = Vec::new();
        for seed in self.selected_faces() {
            if visited[seed] {
                continue;
            }
            visited[seed] = true;
            let mut chart = vec![seed];
            let mut cursor = 0;
            while cursor < chart.len() {
                for l in self.face(chart[cursor]) {
                    if self.joined(l, uvs, pins, labels) {
                        let f = self.loops[self.radial[l].unwrap()].face;
                        if !std::mem::replace(&mut visited[f], true) {
                            chart.push(f);
                        }
                    }
                }
                cursor += 1;
            }
            charts.push(chart);
        }
        charts
    }

    /// Charts are connected across complete, UV-continuous edges, never by touching corners.
    pub fn charts(&self, uvs: &[DVec2]) -> Vec<Chart> {
        self.groups(Some(uvs), None, None)
    }

    /// Mesh and unsigned UV areas, using the same polygon tessellation for both.
    pub fn areas(&self, chart: &[usize], uv: &[DVec2]) -> (f64, f64) {
        let mut tris = Vec::new();
        let (mut mesh, mut mapped) = (0., 0.);
        for &f in chart {
            self.triangles(f, &mut tris);
            for [a, b, c] in &tris {
                mesh += (self.position(*b) - self.position(*a))
                    .cross(self.position(*c) - self.position(*a))
                    .length()
                    * 0.5;
                mapped += (uv[*b] - uv[*a]).perp_dot(uv[*c] - uv[*a]).abs() * 0.5;
            }
        }
        (mesh, mapped)
    }

    /// Triangulate the UV polygons themselves, which need not be concave in
    /// the same places as their 3D counterparts.
    pub fn packing_triangles(&self, chart: &[usize], uv: &[DVec2]) -> Vec<Vec<DVec2>> {
        let mut shapes = Vec::new();
        let mut tris = Vec::new();
        for &f in chart {
            let r = self.face(f);
            if r.len() < 3 {
                continue;
            }
            tris.clear();
            if r.len() == 3 {
                tris.push([0, 1, 2]);
            } else if crate::triangulate::checked_triangles(
                r.len(),
                |i| {
                    let p = uv[r.start + i];
                    [p.x as f32, p.y as f32, 0.]
                },
                &mut tris,
            )
            .is_err()
            {
                return Vec::new();
            }
            for tri in &tris {
                shapes.push(tri.map(|i| uv[r.start + i]).to_vec());
            }
        }
        shapes
    }

    fn triangles(&self, face: usize, out: &mut Vec<[usize; 3]>) {
        let r = self.face(face);
        out.clear();
        if r.len() < 3 {
            return;
        }
        if r.len() == 3 {
            out.push([r.start, r.start + 1, r.start + 2]);
            return;
        }
        if crate::triangulate::triangles(
            r.len(),
            |i| self.mesh.positions[self.loops[r.start + i].vert],
            out,
        )
        .is_ok()
        {
            for t in out {
                for l in t {
                    *l += r.start;
                }
            }
        } else {
            out.clear();
        }
    }

    /// Existing mesh edges across which UV coordinates are discontinuous.
    /// Blender does not mark a physical boundary: it has no opposite UVs.
    pub fn island_boundaries(
        &self,
        uv: &[DVec2],
        edge_selected: impl Fn(usize, usize) -> bool,
    ) -> Vec<bool> {
        let mut eligible = vec![false; self.seams.len()];
        for f in self.selected_faces() {
            for l in self.face(f) {
                let e = self.loops[l].edge;
                eligible[e] |= edge_selected(l, e);
            }
        }
        let mut edges = vec![false; self.seams.len()];
        for (l, item) in self.loops.iter().enumerate() {
            if !eligible[item.edge] || self.edge_use[item.edge] < 2 {
                continue;
            }
            let m = self.first[item.edge].unwrap();
            if l == m {
                continue;
            }
            let (a, b) = (item.next, self.loops[m].next);
            let (m, b) = if item.vert == self.loops[m].vert {
                (m, b)
            } else {
                (b, m)
            };
            edges[item.edge] |= uv[l] != uv[m] || uv[a] != uv[b];
        }
        edges
    }
}

#[derive(Debug)]
struct Union(Vec<usize>);
impl Union {
    fn new(n: usize) -> Self {
        Self((0..n).collect())
    }
    fn root(&mut self, mut a: usize) -> usize {
        while self.0[a] != a {
            self.0[a] = self.0[self.0[a]];
            a = self.0[a];
        }
        a
    }
    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.root(a), self.root(b));
        self.0[a.max(b)] = a.min(b);
    }
}

#[cfg(test)]
mod tests;

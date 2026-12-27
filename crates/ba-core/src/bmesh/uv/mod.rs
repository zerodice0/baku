//! UV charts on face corners. Neither editing nor cutting a chart changes mesh topology.

mod pack;
mod clipboard;
pub use clipboard::ClipboardIsland;
pub mod editor_topology;
mod project;
mod solve;

pub(super) use pack::blenlib::beautify as beautify_polygon;
pub use pack::{Box2, IslandTransform, Margin, PackIsland, PackParams, Pin, Rotation, Shape, pack_islands};
pub use project::{
    Bounds, Projection, bound_projection, correct_face_aspect, project, reset, smart_project,
};
pub use solve::{LiveUnwrap, UnwrapMethod, UnwrapOptions, minimize_stretch, unwrap, unwrap_charts_with_options, unwrap_with_options};

use anyhow::{Result, ensure};
use ba_blend::mesh::Mesh;
use glam::{DVec2, DVec3};
use std::ops::Range;

pub type Chart = Vec<usize>;

const NO_CORNER: u32 = u32::MAX;

/// Validated polygon/corner references and circular edge adjacency.
pub struct Topology<'a> {
    positions: &'a [[f32; 3]],
    face_offsets: &'a [i32],
    corner_verts: &'a [i32],
    corner_edges: &'a [i32],
    face_of: Vec<u32>,
    radial_next: Vec<u32>,
    first: Vec<u32>,
    pub selected: &'a [bool],
    pub seams: &'a [bool],
}

fn point(co: [f32; 3]) -> DVec3 {
    DVec3::new(co[0].into(), co[1].into(), co[2].into())
}

impl<'a> Topology<'a> {
    pub fn new(mesh: &'a Mesh, selected: &'a [bool], seams: &'a [bool]) -> Result<Self> {
        ensure!(mesh.edges.len() == seams.len(), "invalid UV seam buffer");
        Self::from_columns(&mesh.positions, &mesh.face_offsets, &mesh.corner_verts, &mesh.corner_edges, selected, seams)
    }

    pub(crate) fn from_columns(
        positions: &'a [[f32; 3]], face_offsets: &'a [i32], corner_verts: &'a [i32],
        corner_edges: &'a [i32], selected: &'a [bool], seams: &'a [bool],
    ) -> Result<Self> {
        let n = corner_verts.len();
        ensure!(face_offsets.len().saturating_sub(1) == selected.len(), "invalid UV selection buffer");
        ensure!(corner_edges.len() == n, "invalid mesh corner edges");
        ensure!(n < NO_CORNER as usize && u32::try_from(selected.len()).is_ok(),
            "mesh is not representable by 32-bit corner and face indices");
        ensure!(
            positions.iter().flatten().all(|v| v.is_finite()),
            "non-finite mesh coordinates"
        );
        let mut this = Self {
            positions, face_offsets, corner_verts, corner_edges,
            face_of: Vec::with_capacity(n),
            radial_next: vec![0; n],
            first: vec![NO_CORNER; seams.len()],
            selected,
            seams,
        };
        for f in 0..selected.len() {
            let r = this.face(f);
            ensure!(
                r.start == this.face_of.len() && r.start <= r.end && r.end <= n,
                "invalid mesh face offsets"
            );
            this.face_of.resize(r.end, f as u32);
            for l in r {
                let vert = corner_verts[l] as usize;
                let edge = corner_edges[l] as usize;
                ensure!(
                    vert < positions.len() && edge < seams.len(),
                    "invalid UV corner reference"
                );
                // Append after the tail and preserve face/corner iteration order.
                let tail = std::mem::replace(&mut this.first[edge], l as u32);
                this.radial_next[l] = if tail == NO_CORNER {
                    l as u32
                } else {
                    std::mem::replace(&mut this.radial_next[tail as usize], l as u32)
                };
            }
        }
        ensure!(this.face_of.len() == n, "invalid mesh corner count");
        for corner in &mut this.first {
            if *corner != NO_CORNER {
                *corner = this.radial_next[*corner as usize];
            }
        }
        Ok(this)
    }

    pub fn face(&self, face: usize) -> Range<usize> {
        self.face_offsets[face] as usize..self.face_offsets[face + 1] as usize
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

    #[inline]
    fn vert(&self, l: usize) -> usize { self.corner_verts[l] as usize }

    #[inline]
    fn edge(&self, l: usize) -> usize { self.corner_edges[l] as usize }

    #[inline]
    fn corner_face(&self, l: usize) -> usize { self.face_of[l] as usize }

    #[inline]
    fn next(&self, l: usize) -> usize {
        let f = self.corner_face(l);
        if l + 1 == self.face_offsets[f + 1] as usize {
            self.face_offsets[f] as usize
        } else {
            l + 1
        }
    }

    #[inline]
    fn radial(&self, l: usize) -> Option<usize> {
        let m = self.radial_next[l] as usize;
        (m != l && self.radial_next[m] as usize == l && self.corner_face(l) != self.corner_face(m))
            .then_some(m)
    }

    fn position(&self, l: usize) -> DVec3 {
        point(self.positions[self.vert(l)])
    }

    fn normal(&self, f: usize) -> DVec3 {
        let r = self.face(f);
        if r.is_empty() {
            return DVec3::ZERO;
        }
        let origin = self.position(r.start);
        r.map(|l| (self.position(l) - origin).cross(self.position(self.next(l)) - origin))
            .sum()
    }

    fn pair(&self, l: usize) -> Option<[(usize, usize); 2]> {
        let m = self.radial(l)?;
        let (a, b) = (self.next(l), self.next(m));
        let vert = |c: usize| self.vert(c);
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
    ) -> bool {
        if self.seams[self.edge(loop_id)] {
            return false;
        }
        let Some(m) = self.radial(loop_id) else {
            return false;
        };
        let other = self.corner_face(m);
        if !self.selected[other] {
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
                    if self.joined(l, uvs, pins) {
                        let f = self.corner_face(self.radial_next[l] as usize);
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

    /// Both sides of a changed seam are seeds: opening a seam can split an
    /// island, and closing it can connect a previously separate island.
    pub fn unwrap_charts_near(
        &self, edges: &[usize], corners: &[usize], uv: &[DVec2], pin: &[bool],
    ) -> Vec<Chart> {
        let mut seeds = Vec::new();
        for &edge in edges {
            if let Some(&l) = self.first.get(edge)
                && l != NO_CORNER
                && let Some(other) = self.radial(l as usize)
            {
                seeds.extend([self.corner_face(l as usize), self.corner_face(other)]);
            }
        }
        seeds.extend(corners.iter().map(|&l| self.corner_face(l)));
        seeds.sort_unstable();
        seeds.dedup();
        let mut visited = vec![false; self.selected.len()];
        let walk = |seed: usize, visited: &mut [bool], chart: &mut Chart| {
            chart.push(seed);
            visited[seed] = true;
            let mut cursor = 0;
            while cursor < chart.len() {
                for l in self.face(chart[cursor]) {
                    if self.joined(l, None, Some((uv, pin))) {
                        let f = self.corner_face(self.radial_next[l] as usize);
                        if !std::mem::replace(&mut visited[f], true) { chart.push(f); }
                    }
                }
                cursor += 1;
            }
        };
        let mut charts = Vec::new();
        for seed in seeds {
            if !self.selected[seed] || visited[seed] { continue; }
            let mut chart = Vec::new();
            walk(seed, &mut visited, &mut chart);
            let first = *chart.iter().min().unwrap();
            if first != seed {
                for &face in &chart { visited[face] = false; }
                chart.clear();
                walk(first, &mut visited, &mut chart);
            }
            charts.push(chart);
        }
        charts.sort_unstable_by_key(|chart| chart[0]);
        charts
    }

    /// Charts are connected across complete, UV-continuous edges, never by touching corners.
    pub fn charts(&self, uvs: &[DVec2]) -> Vec<Chart> {
        self.groups(Some(uvs), None)
    }

    /// The UV islands packing works on (`bm_mesh_calc_uv_islands`): selected
    /// faces joined across edges whose UVs agree, in Blender's face order.
    pub fn uv_islands(&self, uv: &[DVec2], use_seams: bool) -> Vec<Chart> {
        let mut visited = vec![false; self.selected.len()];
        let mut stack = Vec::new();
        let mut charts = Vec::new();
        for seed in self.selected_faces() {
            if std::mem::replace(&mut visited[seed], true) {
                continue;
            }
            let mut chart = Vec::new();
            stack.push(seed);
            while let Some(f) = stack.pop() {
                chart.push(f);
                for l in self.face(f) {
                    if use_seams && self.seams[self.edge(l)] {
                        continue;
                    }
                    let mut m = self.radial_next[l] as usize;
                    while m != l {
                        let other = self.corner_face(m);
                        if self.selected[other] && !visited[other] {
                            let (mut a, mut b) = (uv[m], uv[self.next(m)]);
                            if self.vert(m) != self.vert(l) {
                                std::mem::swap(&mut a, &mut b);
                            }
                            if uv[l] == a && uv[self.next(l)] == b {
                                visited[other] = true;
                                stack.push(other);
                            }
                        }
                        m = self.radial_next[m] as usize;
                    }
                }
            }
            charts.push(chart);
        }
        charts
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

    /// Unit-determinant correction of the chart's U/V stretch and shear.
    pub fn average_scale_transform(&self,chart:&[usize],uv:&[DVec2],scale_uv:bool,shear:bool) -> glam::DMat2 {
        use glam::DMat2;
        let mut faces=Vec::new();
        let mut tris=Vec::new();
        for &face in chart {
            self.triangles(face,&mut tris);
            for &[a,b,c] in &tris {
                let p=self.position(a)-self.position(c);
                let q=self.position(b)-self.position(c);
                let area=p.cross(q).length()*0.5;
                if area>0. {faces.push((uv[a]-uv[c],uv[b]-uv[c],p,q,area));}
            }
        }
        let mut transform=DMat2::IDENTITY;
        for _ in 0..10 {
            let (mut u,mut v,mut cross,mut weight)=(0.,0.,0.,0.);
            for &(a,b,p,q,area) in &faces {
                let a=transform*a;
                let b=transform*b;
                let det=a.perp_dot(b);
                if det==0. {continue;}
                let du=(p*b.y-q*a.y)/det;
                let dv=(q*a.x-p*b.x)/det;
                u+=du.length()*area;
                v+=dv.length()*area;
                if shear {cross+=du.normalize_or_zero().dot(dv.normalize_or_zero())*area;}
                weight+=area;
            }
            if u*v<1e-10 {break;}
            let r=if scale_uv {(u/v).sqrt()}else{1.};
            let skew=(cross/weight).clamp(-0.5,0.5);
            transform=DMat2::from_cols(DVec2::new(r,0.),DVec2::new(skew,1./r))*transform;
            if (r-1.).abs()+skew.abs()+(1./r-1.).abs()<1e-6 {break;}
        }
        transform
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

    pub(crate) fn triangles(&self, face: usize, out: &mut Vec<[usize; 3]>) {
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
            |i| self.positions[self.vert(r.start + i)],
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
                let e = self.edge(l);
                eligible[e] |= edge_selected(l, e);
            }
        }
        let mut edges = vec![false; self.seams.len()];
        for l in 0..self.face_of.len() {
            let edge = self.edge(l);
            let m = self.first[edge] as usize;
            if !eligible[edge] || edges[edge] || l == m {
                continue;
            }
            let (a, b) = (self.next(l), self.next(m));
            let (m, b) = if self.vert(l) == self.vert(m) {
                (m, b)
            } else {
                (b, m)
            };
            edges[edge] = uv[l] != uv[m] || uv[a] != uv[b];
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

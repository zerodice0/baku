use super::{ChartMesh, ParamFaceOrder, index_chart};
use crate::bmesh::uv::Topology;
use ba_blend::hair::particle_birth::Rng;
use glam::{DVec2, Vec2, Vec3};

struct Chart {
    mesh: ChartMesh,
    verts: Vec<usize>,
    offsets: Vec<usize>,
    wheel: Vec<usize>,
    points: Vec<Vec3>,
    uv: Vec<Vec2>,
}

impl Chart {
    fn new(mesh: ChartMesh, selected: Vec<bool>) -> Self {
        let n = mesh.points.len();
        let mut offsets = vec![0; n + 1];
        for ids in &mesh.tris {
            for &i in ids { offsets[i + 1] += 1; }
        }
        for i in 1..offsets.len() { offsets[i] += offsets[i - 1]; }
        let mut write = offsets[..n].to_vec();
        let mut wheel = vec![0; *offsets.last().unwrap()];
        let mut faces: Vec<_> = (0..mesh.parametric_order.len()).collect();
        faces.sort_unstable_by_key(|&i| mesh.parametric_order[i]);
        let mut verts = Vec::new();
        for i in faces {
            for (j, &v) in mesh.tris[i].iter().enumerate() {
                if write[v] == offsets[v] && selected[v] && !mesh.boundary[v] { verts.push(v); }
                wheel[write[v]] = 3 * i + j;
                write[v] += 1;
            }
        }
        verts.reverse();
        for i in mesh.parametric_order.len()..mesh.tris.len() {
            for (j, &v) in mesh.tris[i].iter().enumerate() {
                wheel[write[v]] = 3 * i + j;
                write[v] += 1;
            }
        }
        let corner = |i: usize, advance: usize| mesh.tris[i / 3][(i + advance) % 3];
        for &v in &verts {
            let fan = &mut wheel[offsets[v]..offsets[v + 1]];
            for i in 1..fan.len() {
                let previous = corner(fan[i - 1], 2);
                if let Some(j) = fan[i..].iter().position(|&e| corner(e, 1) == previous) {
                    fan.swap(i, i + j);
                }
            }
        }
        let points = mesh.points.iter().map(|p| p.as_vec3()).collect();
        let uv = mesh.coords.iter().map(|p| p.as_vec2()).collect();
        Self { mesh, verts, offsets, wheel, points, uv }
    }

    fn energy(&self, fan: &[usize]) -> f32 {
        let mut sum = 0.;
        for &edge in fan {
            let i = edge / 3;
            let ids = self.mesh.tris[i];
            let [a, b, c] = ids.map(|v| self.uv[v]);
            let det = (b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y);
            if det <= 0. {
                sum += 1e8 * (1. + a.distance(b) + b.distance(c) + c.distance(a));
            } else {
                let [pa, pb, pc] = ids.map(|v| self.points[v]);
                let s = (pa * (b.y - c.y) + pb * (c.y - a.y) + pc * (a.y - b.y)) / det;
                let t = (pa * (c.x - b.x) + pb * (a.x - c.x) + pc * (b.x - a.x)) / det;
                let weight = if i >= self.mesh.parametric_order.len() { 0.2 } else { 1. };
                sum += weight * (0.5 * (s.length_squared() + t.length_squared())).sqrt();
            }
        }
        sum
    }

    fn step(&mut self, rng: &mut Rng) {
        for &v in &self.verts {
            let fan = &self.wheel[self.offsets[v]..self.offsets[v + 1]];
            let orig = self.uv[v];
            let orig_energy = self.energy(fan);
            let radius = fan.iter().map(|&e| orig.distance(self.uv[self.mesh.tris[e / 3][(e + 1) % 3]]))
                .sum::<f32>() / (2 * fan.len()) as f32;
            let theta = rng.get_float() * 2. * std::f32::consts::PI;
            let dir = Vec2::new(theta.cos(), theta.sin()) * radius;
            let (mut lo, mut hi) = (0., 1.);
            self.uv[v] = orig + dir;
            let (mut e_lo, mut e_hi) = (orig_energy, self.energy(fan));
            let mut last = e_hi;
            for _ in 0..20 {
                let mid = 0.5 * (lo + hi);
                self.uv[v] = orig + dir * mid;
                last = self.energy(fan);
                if e_lo < e_hi { hi = mid; e_hi = last; } else { lo = mid; e_lo = last; }
            }
            if last >= orig_energy { self.uv[v] = orig; }
        }
    }
}

/// Relax only selected UV vertices not on an island boundary.
pub fn minimize_stretch(t: &Topology<'_>, uv: &mut [DVec2], pin: &[bool], selected: &[bool],
                        iterations: usize, blend: f64, fill_holes: bool) -> usize {
    let mut slots = vec![0; t.selected.len()];
    let ranks = ParamFaceOrder::new(t);
    let mut failed = 0;
    let mut charts: Vec<_> = t.charts(uv).into_iter().filter_map(|faces| {
        index_chart(t, &faces, &mut slots);
        let Some(mesh) = ChartMesh::new(t, &faces, &slots, uv, pin, true, fill_holes, Some(&ranks)) else {
            failed += 1;
            return None;
        };
        let mut nodes = vec![false; mesh.coords.len()];
        for (l, &v) in t.corners(&faces).zip(&mesh.nodes) { nodes[v] |= selected.is_empty() || selected[l]; }
        Some((faces, Chart::new(mesh, nodes)))
    }).collect();
    charts.sort_unstable_by_key(|(_, c)| c.mesh.parametric_order.iter().min().copied().unwrap_or(u32::MAX));
    let mut rng = Rng::new(31415926);
    for _ in 0..iterations {
        for (_, c) in &mut charts { c.step(&mut rng); }
    }
    let blend = blend as f32;
    for (faces, c) in charts {
        for (l, &v) in t.corners(&faces).zip(&c.mesh.nodes) {
            uv[l] = (c.uv[v] * (1. - blend) + uv[l].as_vec2() * blend).as_dvec2();
        }
    }
    failed
}

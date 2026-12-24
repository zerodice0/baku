//! Blender legacy particle fluids: double-density relaxation and classical
//! SPH (Wendland kernel) from particle_system.cc.
use super::{Alive, Particle, coupling::Snapshot};
use anyhow::{Result, ensure};
use ba_blend::Value;
use glam::Vec3;
use std::collections::HashMap;

const MAX_NEIGHBORS: usize = 512;

fn kernel_density(grid: &Grid, rows: &[Particle], predicted: &[Vec3], point: Vec3, h: f32) -> f32 {
    let radius = h * 2.;
    let mut total = 0.;
    grid.nearby(point, radius, |i| {
        let distance = predicted[i].distance(point);
        if rows[i].position.distance_squared(point) <= radius * radius && distance <= radius {
            let q = distance / h;
            total += (2. - q).powi(4) * (1. + 2. * q);
        }
    });
    total * 21. / (256. * std::f32::consts::PI * h.powi(3))
}

pub(super) struct Fluid<'a> {
    spec: Value<'a>,
    pub classical: bool,
    mass: f32,
    base_size: f32,
    size_mass: bool,
}

struct Grid {
    size: f32,
    cells: HashMap<[i32; 3], Vec<usize>>,
}
fn cell(p: Vec3, size: f32) -> [i32; 3] {
    (p / size).floor().to_array().map(|x| x as i32)
}
impl Grid {
    fn new(particles: &[Particle], size: f32) -> Self {
        let mut cells: HashMap<[i32; 3], Vec<usize>> = HashMap::new();
        for (i, p) in particles.iter().enumerate() {
            if p.alive == Alive::Alive {
                cells.entry(cell(p.position, size)).or_default().push(i);
            }
        }
        Self { size, cells }
    }
    fn nearby(&self, co: Vec3, radius: f32, mut visit: impl FnMut(usize)) {
        let [x0, y0, z0] = cell(co - Vec3::splat(radius), self.size);
        let [x1, y1, z1] = cell(co + Vec3::splat(radius), self.size);
        // Cell width covers the maximum interaction radius. Clamp ranges at
        // extrema so overflow in malformed coordinates cannot expand work.
        for x in x0..=x1.min(x0.saturating_add(3)) {
            for y in y0..=y1.min(y0.saturating_add(3)) {
                for z in z0..=z1.min(z0.saturating_add(3)) {
                    if let Some(entries) = self.cells.get(&[x, y, z]) {
                        for &i in entries {
                            visit(i);
                        }
                    }
                }
            }
        }
    }
}

struct Peer<'a> {
    grid: Grid,
    rows: &'a [Particle],
    mass: f32,
    size_mass: bool,
    predicted: Vec<Vec3>,
    rest_density: f32,
}

pub(super) struct Step<'a> {
    grid: Grid,
    tree: &'a [Particle],
    peers: Vec<Peer<'a>>,
    density: Vec<f32>,
    state: Vec<Vec3>,
    pub courant: f32,
}

impl Step<'_> {
    fn search(
        &self,
        co: Vec3,
        radius: f32,
        mut search: impl FnMut(usize, usize, Particle, f32, bool, Vec3),
    ) {
        self.grid.nearby(co, radius, |i| {
            search(
                0,
                i,
                self.tree[i],
                0.,
                false,
                self.state.get(i).copied().unwrap_or(self.tree[i].position),
            )
        });
        for (i, p) in self.peers.iter().enumerate() {
            p.grid.nearby(co, radius, |j| {
                search(
                    i + 1,
                    j,
                    p.rows[j],
                    p.mass,
                    p.size_mass,
                    p.predicted.get(j).copied().unwrap_or(p.rows[j].position),
                )
            });
        }
    }

    fn neighbor(&self, source: usize, i: usize) -> (Particle, Option<&Peer<'_>>, f32) {
        if source == 0 {
            (
                self.tree[i],
                None,
                self.density.get(i).copied().unwrap_or(0.),
            )
        } else {
            let p = &self.peers[source - 1];
            let row = p.rows[i];
            let density = if row.sph_density > 0. {
                row.sph_density
            } else {
                p.rest_density
            };
            (row, Some(p), density)
        }
    }

    pub(super) fn density(&self, i: usize) -> f32 {
        self.density.get(i).copied().unwrap_or(0.)
    }

    pub(super) fn update(&mut self, i: usize, p: Vec3) {
        if let Some(state) = self.state.get_mut(i) {
            *state = p;
        }
    }
}

impl<'a> Fluid<'a> {
    pub(super) fn new(part: Value<'a>) -> Result<Self> {
        let spec = part
            .follow("fluid")
            .ok_or_else(|| anyhow::anyhow!("missing SPH fluid settings"))?;
        ensure!(
            spec.float("radius").is_finite()
                && spec.float("radius") > 0.
                && spec.float("rest_density").is_finite()
                && spec.float("rest_density") > 0.,
            "invalid SPH fluid settings"
        );
        Ok(Self {
            spec,
            classical: spec.int("solver") == 1,
            mass: part.float("mass"),
            base_size: part.float("size"),
            size_mass: part.int("flag") & (1 << 16) != 0,
        })
    }

    fn radius(&self, size: f32) -> f32 {
        self.spec.float("radius")
            * if self.spec.int("flag") & (1 << 4) != 0 {
                4. * size
            } else {
                1.
            }
    }

    pub(super) fn step<'b>(
        &self,
        tree: &'b [Particle],
        predicted: &[Particle],
        peers: impl Iterator<Item = &'b Snapshot<'b>>,
        adaptive: bool,
        frame_delta: f32,
    ) -> Step<'b> {
        let maximum_radius = self.radius(self.base_size).max(1e-8);
        let grid = Grid::new(tree, maximum_radius);
        let peers: Vec<_> = peers
            .filter(|p| !p.rows.is_empty())
            .map(|p| {
                let dt = p.part.float("timetweak") * 0.04 * frame_delta;
                Peer {
                    grid: Grid::new(&p.rows, maximum_radius),
                    rows: &p.rows,
                    mass: p.part.float("mass"),
                    size_mass: p.part.int("flag") & (1 << 16) != 0,
                    predicted: if self.classical {
                        p.rows
                            .iter()
                            .map(|p| p.position + p.velocity * dt)
                            .collect()
                    } else {
                        Vec::new()
                    },
                    rest_density: p
                        .part
                        .follow("fluid")
                        .map_or(self.spec.float("rest_density"), |f| f.float("rest_density"))
                        .max(f32::EPSILON),
                }
            })
            .collect();
        let density = if self.classical {
            let radius = self.radius(self.base_size);
            let h = radius * 0.5;
            let factor = 21. / (256. * std::f32::consts::PI) * self.mass / h.powi(3);
            let rest = self.spec.float("rest_density");
            predicted
                .iter()
                .map(|p| {
                    let mut density = 0.;
                    grid.nearby(p.position, radius, |i| {
                        let orig = tree[i].position.distance_squared(p.position);
                        let q = predicted[i].position.distance(p.position) / h;
                        if orig <= radius * radius && q <= 2. {
                            density += factor * (2. - q).powi(4) * (1. + 2. * q);
                        }
                    });
                    if self.size_mass {
                        density *= p.size;
                    }
                    for peer in &peers {
                        density +=
                            kernel_density(&peer.grid, peer.rows, &peer.predicted, p.position, h)
                                * peer.mass
                                * if peer.size_mass { p.size } else { 1. };
                    }
                    density.clamp(rest * 0.9, rest * 1.1)
                })
                .collect()
        } else {
            Vec::new()
        };
        Step {
            grid,
            tree,
            peers,
            density,
            state: if self.classical {
                predicted.iter().map(|p| p.position).collect()
            } else {
                Vec::new()
            },
            courant: if adaptive { 0. } else { -1. },
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn force(
        &self,
        step: &mut Step<'_>,
        i: usize,
        p: Particle,
        co: Vec3,
        velocity: Vec3,
        stage: f32,
        dt: f32,
        gravity: Vec3,
    ) -> Vec3 {
        let radius = self.radius(p.size);
        if radius <= 0.0 || !radius.is_finite() {
            return Vec3::ZERO;
        }
        let flags = self.spec.int("flag");
        let factor = |bit: u32, n: f32| if flags & (1_i64 << bit) != 0 { n } else { 1. };
        let mass = self.mass * if self.size_mass { p.size } else { 1. };
        if mass <= 0. {
            return Vec3::ZERO;
        }
        let rest = self.spec.float("rest_density") * factor(3, 4.77);
        let stiffness = self.spec.float("stiffness_k");
        let visc = self.spec.float("viscosity_omega");
        let visc2 = self.spec.float("viscosity_beta") * factor(5, visc);
        let mut neighbors = [(0usize, 0usize); MAX_NEIGHBORS];
        let mut n = 0;
        let radius_sq = radius * radius;
        let mut rho = 0.;
        let mut rho_near = 0.;
        let mut flow = Vec3::ZERO;
        let mut scale = self.spec.float("radius");
        step.search(
            co,
            radius,
            |source, j, other, other_mass, size_mass, predicted| {
                if n == MAX_NEIGHBORS || source == 0 && j == i {
                    return;
                }
                let q = other.position.distance_squared(co);
                if q > radius_sq
                    || if self.classical {
                        predicted.distance_squared(co) > radius_sq
                    } else {
                        q < f32::EPSILON
                    }
                {
                    return;
                }
                neighbors[n] = (source, j);
                n += 1;
                if !self.classical {
                    let (other_mass, size_mass) = if source == 0 {
                        (self.mass, self.size_mass)
                    } else {
                        (other_mass, size_mass)
                    };
                    let q = (1. - q.sqrt() / radius) * other_mass / mass
                        * if size_mass { other.size } else { 1. };
                    rho += q * q;
                    rho_near += q * q * q;
                }
                if step.courant >= 0. && stage == 0. {
                    flow += other.velocity;
                    scale += p.position.distance(other.position);
                }
            },
        );
        if step.courant >= 0. && stage == 0. && n > 0 && scale > 0. {
            step.courant = step
                .courant
                .max((p.velocity - flow / n as f32).length() * dt * n as f32 / scale);
        }
        let mut force = Vec3::ZERO;
        if self.classical {
            rho = step.density[i];
            let pressure = stiffness * stiffness * ((rho / rest).powi(7) - 1.) / rho.powi(2);
            let hinv = 2. / radius;
            let deriv = 42. * mass * hinv.powi(3) / (256. * std::f32::consts::PI);
            for &(source, j) in &neighbors[..n] {
                let (other, peer, density) = step.neighbor(source, j);
                let delta = other.position + other.velocity * stage - co;
                let r = delta.length();
                let u = r * hinv;
                if u > 2. || r == 0. {
                    continue;
                }
                let direction = delta / r;
                let pressure2 =
                    stiffness * stiffness * ((density / rest).powi(7) - 1.) / density.powi(2);
                let q = deriv
                    * (2. * (2. - u).powi(4) - 4. * (2. - u).powi(3) * (1. + 2. * u))
                    * if peer.map_or(self.size_mass, |x| x.size_mass) {
                        other.size
                    } else {
                        1.
                    };
                let damping = if visc > 0. {
                    (other.velocity - p.velocity).dot(direction) * (-q * hinv * visc)
                        / (0.5 * (rho + density))
                } else {
                    0.
                };
                force += direction * ((pressure + pressure2) * q + damping);
            }
        } else {
            let pressure = stiffness * (rho - rest);
            let pressure_near =
                self.spec.float("stiffness_knear") * factor(2, stiffness) * rho_near;
            let spring = self.spec.float("spring_k");
            let length = self.spec.float("rest_length") * factor(6, 2.588 * p.size);
            for &(source, j) in &neighbors[..n] {
                let (other, peer, _) = step.neighbor(source, j);
                let delta = other.position + other.velocity * stage - co;
                let r = delta.length();
                if r == 0. {
                    continue;
                }
                let direction = delta / r;
                let w = 1. - r / radius;
                let q = w * peer.map_or(self.mass, |x| x.mass) / mass
                    * if peer.map_or(self.size_mass, |x| x.size_mass) {
                        other.size
                    } else {
                        1.
                    };
                let mut magnitude = -(pressure + pressure_near * q) * q;
                let u = (other.velocity - velocity).dot(direction);
                if u < 0. && visc > 0. {
                    magnitude += 0.5 * q * visc * u;
                }
                if u > 0. && visc2 > 0. {
                    magnitude += 0.5 * q * visc2 * u;
                }
                // Blender 5.3.1 discards the DDR reduction result containing new
                // viscoelastic springs; freshly evaluated systems only apply Hooke springs.
                if spring > 0. && (flags & 1 == 0 || source != 0) {
                    magnitude -= 10. * spring * w * (length - r);
                }
                force += direction * magnitude;
            }
        }
        if self.spec.float("buoyancy") > 0. {
            force += gravity * (self.spec.float("buoyancy") * (rho - rest));
        }
        force / mass
    }
}

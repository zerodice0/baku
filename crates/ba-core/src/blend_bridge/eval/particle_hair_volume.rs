use super::Chain;
use glam::{IVec3, Vec3};
use std::collections::HashMap;

const EMPTY: usize = usize::MAX;
const DENSITY_THRESHOLD: f32 = 0.001;
const NEIGHBORS: [IVec3; 6] = [IVec3::NEG_X, IVec3::X, IVec3::NEG_Y, IVec3::Y, IVec3::NEG_Z, IVec3::Z];

#[derive(Default)]
struct Cell {
    density: f32,
    velocity: Vec3,
    smooth: Vec3,
}

struct Equation {
    neighbors: [usize; 6],
    diagonal: f32,
    p: f32,
    r: f32,
    direction: f32,
    product: f32,
}

#[derive(Default)]
pub(super) struct Volume {
    origin: Vec3,
    resolution: IVec3,
    cell: f32,
    cells: HashMap<IVec3, Cell>,
    lookup: HashMap<IVec3, usize>,
    keys: Vec<IVec3>,
    equations: Vec<Equation>,
}

fn floor_index(x: f32) -> i32 {
    if x > 0. { x as i32 } else { (x as i32).saturating_sub(1) }
}

impl Volume {
    pub(super) fn step(&mut self, chains: &mut [Chain], cell: f32, smoothing: f32, target: f32, strength: f32) {
        let cell = if cell > 0. { cell } else { 1. };
        let inv = cell.recip();
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for &point in chains.iter().flat_map(|chain| &chain.x) {
            lo = lo.min(point);
            hi = hi.max(point);
        }
        let lo = IVec3::from_array((lo*inv).to_array().map(|x| floor_index(x).saturating_sub(1)));
        let hi = IVec3::from_array((hi*inv).to_array().map(|x| floor_index(x).saturating_add(2)));
        self.origin = lo.as_vec3()*cell;
        self.resolution = IVec3::from_array(std::array::from_fn(|i| hi[i].saturating_sub(lo[i]).saturating_add(1).clamp(4,256)));
        self.cell = cell;
        self.cells.clear();
        for chain in chains.iter().rev() {
            for i in (1..chain.x.len()).rev() {
                let a = (chain.x[i]-self.origin)*inv;
                let b = (chain.x[i-1]-self.origin)*inv;
                for sample in 0..10 {
                    let t = sample as f32 / 9.;
                    let p = a.lerp(b,t);
                    let velocity = chain.v[i].lerp(chain.v[i-1],t);
                    let from = (p - Vec3::splat(1.5)).ceil().as_ivec3().max(IVec3::ZERO);
                    let to = (p + Vec3::splat(1.5)).floor().as_ivec3().min(self.resolution-IVec3::ONE);
                    for z in from.z..=to.z { for y in from.y..=to.y { for x in from.x..=to.x {
                        let corner = IVec3::new(x,y,z);
                        let w = (1.5 - p.distance(corner.as_vec3())) * inv;
                        if w > 0. {
                            let cell = self.cells.entry(corner).or_default();
                            cell.velocity += velocity*w;
                            cell.density += w;
                        }
                    }}}
                }
            }
        }
        self.solve(target, strength);
        for chain in chains {
            for (&point,velocity) in chain.x.iter().zip(&mut chain.v) {
                let (grid,smooth) = self.interpolate(point, inv);
                let flip = smooth-grid+*velocity;
                *velocity = velocity.lerp(smooth.lerp(flip,0.95),smoothing);
            }
        }
    }

    fn solve(&mut self, target: f32, strength: f32) {
        self.lookup.clear();
        self.keys.clear();
        self.equations.clear();
        let resolution = self.resolution;
        let inside = |p: IVec3| p.cmpge(IVec3::ZERO).all() && p.cmplt(resolution).all();
        for (&key,cell) in &mut self.cells {
            cell.velocity /= cell.density;
            self.lookup.insert(key, 0);
            for delta in NEIGHBORS {
                let neighbor = key+delta;
                if inside(neighbor) { self.lookup.insert(neighbor, 0); }
            }
        }
        self.keys.extend(self.lookup.keys().copied());
        self.keys.sort_unstable_by_key(|p| (p.z,p.y,p.x));
        for (i,key) in self.keys.iter().enumerate() { self.lookup.insert(*key,i); }
        for key in &self.keys {
            let current = self.cells.get(key);
            let density = current.map_or(0., |cell| cell.density);
            let active = density > DENSITY_THRESHOLD;
            let v = current.map_or(Vec3::ZERO, |cell| cell.velocity);
            let mut divergence = 0.;
            let mut neighbors = [EMPTY; 6];
            for (i,delta) in NEIGHBORS.into_iter().enumerate() {
                let neighbor = *key+delta;
                if !inside(neighbor) { continue; }
                let other = self.cells.get(&neighbor);
                let dv = other.map_or(0., |cell| cell.velocity[i/2]) - v[i/2];
                divergence += if i%2 == 0 { -dv } else { dv };
                if active && other.is_some_and(|cell| cell.density > DENSITY_THRESHOLD) {
                    neighbors[i] = self.lookup[&neighbor];
                }
            }
            let target = if active && density > target { strength*(target/density).ln() } else { 0. };
            let r = -0.5*self.cell*divergence - target;
            let diagonal = if active { 6. } else { 1. };
            self.equations.push(Equation { neighbors, diagonal, p: 0., r, direction: r/diagonal, product: 0. });
        }
        let rows = &mut self.equations;
        let tolerance = rows.iter().map(|r| r.r*r.r).sum::<f32>() * 0.01 * 0.01;
        let mut residual = rows.iter().map(|r| r.r*r.direction).sum::<f32>();
        let mut converged = tolerance == 0.;
        for _ in 0..100 {
            if converged { break; }
            let mut energy = 0.;
            for i in 0..rows.len() {
                let row = &rows[i];
                let product = row.diagonal*row.direction - row.neighbors.iter().filter_map(|&j| rows.get(j)).map(|r| r.direction).sum::<f32>();
                energy += row.direction*product;
                rows[i].product = product;
            }
            let alpha = residual / energy;
            if !alpha.is_finite() { break; }
            let mut norm = 0.;
            let mut next = 0.;
            for row in &mut *rows {
                row.p += alpha*row.direction;
                row.r -= alpha*row.product;
                let r2 = row.r*row.r;
                norm += r2;
                next += r2/row.diagonal;
            }
            converged = norm <= tolerance;
            if converged { break; }
            let beta = next/residual;
            for row in &mut *rows { row.direction = row.r/row.diagonal + beta*row.direction; }
            residual = next;
        }
        if !converged { return; }
        for (&key,cell) in &mut self.cells {
            if cell.density <= DENSITY_THRESHOLD { continue; }
            let pressure = |i: usize| self.lookup.get(&(key+NEIGHBORS[i])).map_or(0., |&j| rows[j].p);
            let gradient = Vec3::new(pressure(1)-pressure(0),pressure(3)-pressure(2),pressure(5)-pressure(4));
            cell.smooth = cell.velocity - gradient*(0.5/self.cell);
        }
    }

    fn interpolate(&self, point: Vec3, scale: f32) -> (Vec3,Vec3) {
        let q = (point-self.origin)*scale;
        let base = q.as_ivec3().clamp(IVec3::ZERO,self.resolution-IVec3::splat(2));
        let frac = q-base.as_vec3();
        let mut velocity = Vec3::ZERO;
        let mut smooth = Vec3::ZERO;
        for z in 0..2 { for y in 0..2 { for x in 0..2 {
            let offset = IVec3::new(x,y,z);
            let Some(cell) = self.cells.get(&(base+offset)) else { continue; };
            let mask = offset.cmpeq(IVec3::ONE);
            let w = Vec3::select(mask, frac, Vec3::ONE-frac);
            let weight = w.x*w.y*w.z;
            velocity += cell.velocity*weight;
            smooth += cell.smooth*weight;
        }}}
        (velocity,smooth)
    }
}

use super::{Capture, Grid, Result, ShimError, basis, clamp, halton};
use crate::dom::render::{ProbeEvaluator, ProbeMaterial, ProbeSample, is_volume_only_material};
use ba_scene_graph::{Id, Snapshot};
use glam::{Mat4, Vec2, Vec3, Vec4};
use rustc_hash::{FxHashMap, FxHashSet};
use std::f32::consts::{FRAC_1_SQRT_2, PI, TAU};

pub(super) struct Settings {
    pub size: [usize; 3],
    pub samples: usize,
    pub flags: i64,
    pub direct_limit: f32,
    pub indirect_limit: f32,
    pub matrix: Mat4,
    pub density: f32,
    pub clip: f32,
    pub bias: f32,
    pub escape: f32,
    pub epsilon: f32,
}

struct Surfel {
    position: Vec3,
    normal: Vec3,
    albedo: Vec4,
    direct: [Vec3; 2],
    double_sided: bool,
}

#[derive(Clone, Copy, Default)]
struct Accumulation {
    sum: Vec4,
    count: u32,
}

type Sides = [Accumulation; 2];

fn matrix(a: [f32; 12]) -> Mat4 {
    Mat4::from_cols(
        Vec4::new(a[0], a[4], a[8], 0.0), Vec4::new(a[1], a[5], a[9], 0.0),
        Vec4::new(a[2], a[6], a[10], 0.0), Vec4::new(a[3], a[7], a[11], 1.0),
    )
}

fn dominant(n: Vec3) -> usize {
    let n = n.abs();
    if n.x > n.y && n.x > n.z { 0 } else if n.y > n.z { 1 } else { 2 }
}

fn project(p: Vec3, u: usize, v: usize) -> Vec2 { Vec2::new(p[u], p[v]) }

// With a consistent winding, a triangle owns exactly one side of each shared edge.
fn covers(a: Vec2, b: Vec2, p: Vec2) -> bool {
    let edge = b - a;
    let cross = edge.perp_dot(p - a);
    cross > 0.0 || cross == 0.0 && (edge.y > 0.0 || edge.y == 0.0 && edge.x < 0.0)
}

fn included(entity: &ba_scene_graph::Entity, excluded: &FxHashSet<Id>) -> bool {
    entity.geometry != [0; 16] && entity.visibility != 0 && !excluded.contains(&entity.id)
}

struct Raster {
    view: Mat4,
    min: Vec3,
    max: Vec3,
    pixels: [usize; 3],
    sphere_center: Vec3,
    sphere_radius: f32,
    density: f32,
}

impl Raster {
    fn new(snapshot: &Snapshot, settings: &Settings, excluded: &FxHashSet<Id>) -> Option<Self> {
        let (scale, rotation, location) = settings.matrix.to_scale_rotation_translation();
        let scale = scale.abs();
        let density = settings.density / scale.max_element().max(f32::EPSILON);
        let world = Mat4::from_rotation_translation(rotation, location);
        let view = world.inverse();
        let mut world_min = Vec3::splat(f32::INFINITY);
        let mut world_max = Vec3::splat(f32::NEG_INFINITY);
        for entity in crate::scene::entities(snapshot).filter(|entity| included(entity, excluded)) {
            let Some(mesh) = snapshot.mesh_view(entity.geometry).filter(|mesh| !mesh.indices.is_empty()) else { continue; };
            let transform = matrix(entity.transform);
            for index in 0..mesh.positions.len() {
                let Some(p) = mesh.position(index) else { continue; };
                let p = transform.transform_point3(Vec3::from_array(p));
                world_min = world_min.min(p);
                world_max = world_max.max(p);
            }
        }
        if !world_min.is_finite() || !world_max.is_finite() { return None; }
        world_min -= Vec3::splat(density.recip());
        world_max += Vec3::splat(density.recip());
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for k in 0..8 {
            let p = view.transform_point3(Vec3::new(
                if k & 1 == 0 { world_min.x } else { world_max.x },
                if k & 2 == 0 { world_min.y } else { world_max.y },
                if k & 4 == 0 { world_min.z } else { world_max.z },
            ));
            min = min.min(p);
            max = max.max(p);
        }
        let target = scale + Vec3::splat(settings.clip);
        min = min.max(-target);
        max = max.min(target);
        let extent = max - min;
        if extent.min_element() <= 0.0 { return None; }
        Some(Self { view, min, max, pixels: (extent * density).to_array().map(|x| (x as usize).clamp(1, 16384)),
            sphere_center: world.transform_point3((max + min) * 0.5), sphere_radius: extent.length() * 0.5, density })
    }

    fn triangle(&self, mut p: [Vec3; 3], mut uv: [Vec2; 3], reflected: bool, mut emit: impl FnMut(ProbeSample) -> Result<()>) -> Result<()> {
        let normal = (p[1] - p[0]).cross(p[2] - p[0]).normalize_or_zero() * if reflected { -1.0 } else { 1.0 };
        if normal == Vec3::ZERO { return Ok(()); }
        let mut local = p.map(|p| self.view.transform_point3(p));
        let axis = dominant(self.view.transform_vector3(normal));
        let [u, v] = [(axis + 1) % 3, (axis + 2) % 3];
        let mut q = local.map(|p| project(p, u, v));
        let mut area = (q[1] - q[0]).perp_dot(q[2] - q[0]);
        if area < 0.0 {
            q.swap(1, 2); p.swap(1, 2); uv.swap(1, 2); local.swap(1, 2);
            area = -area;
        }
        if !(area > 0.0) { return Ok(()); }
        let inv_area = area.recip();
        let origin = project(self.min, u, v);
        let pixel_count = Vec2::new(self.pixels[u] as f32, self.pixels[v] as f32);
        let pixel = project(self.max - self.min, u, v) / pixel_count;
        let low = ((q[0].min(q[1]).min(q[2]) - origin) / pixel - Vec2::splat(0.5)).ceil().max(Vec2::ZERO);
        let high = ((q[0].max(q[1]).max(q[2]) - origin) / pixel - Vec2::splat(0.5)).floor().min(pixel_count - Vec2::ONE);
        if low.x > high.x || low.y > high.y { return Ok(()); }
        for y in low.y as usize..=high.y as usize {
            for x in low.x as usize..=high.x as usize {
                let sample = origin + pixel * Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                if !covers(q[0], q[1], sample) || !covers(q[1], q[2], sample) || !covers(q[2], q[0], sample) { continue; }
                let w0 = (q[2] - q[1]).perp_dot(sample - q[1]) * inv_area;
                let w1 = (q[0] - q[2]).perp_dot(sample - q[2]) * inv_area;
                let w2 = 1.0 - w0 - w1;
                let depth = local[0][axis] * w0 + local[1][axis] * w1 + local[2][axis] * w2;
                if depth < self.min[axis] || depth > self.max[axis] { continue; }
                emit(ProbeSample { position: (p[0] * w0 + p[1] * w1 + p[2] * w2).to_array(),
                    normal: normal.to_array(), uv: (uv[0] * w0 + uv[1] * w1 + uv[2] * w2).to_array() })?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Entry { bin: [u32; 2], depth: f32, surfel: usize }

struct RayGrid { direction: Vec3, x: Vec3, y: Vec3, min: Vec2, scale: f32, size: u32 }

impl RayGrid {
    fn new(raster: &Raster, sample: usize) -> Self {
        let z = halton(sample, 5) * 2.0 - 1.0;
        let (sin, cos) = (halton(sample, 7) * TAU).sin_cos();
        let radius = (1.0 - z * z).max(0.0).sqrt();
        let direction = Vec3::new(cos * radius, sin * radius, z);
        let [a, b, c] = direction.to_array();
        let orthogonal = Vec3::from_array(match dominant(direction) { 0 => [-b-c,a,a], 1 => [b,-a-c,b], _ => [c,c,-a-b] });
        let x = direction.cross(orthogonal.normalize());
        let y = direction.cross(x);
        let pixel_size = (raster.density * (FRAC_1_SQRT_2 - 1e-4)).recip();
        let jitter = (Vec2::new((halton(sample, 2) + 0.5).fract(), (halton(sample, 3) + 2.0/3.0).fract()) - 0.5) * 0.499;
        let center = Vec2::new(raster.sphere_center.dot(x), raster.sphere_center.dot(y));
        let edge = raster.sphere_radius + 2.0 * pixel_size;
        let size = ((2.0 * raster.sphere_radius / pixel_size) as u32).clamp(1, u32::MAX - 4) + 4;
        let min = center - edge + jitter * pixel_size;
        let scale = size as f32 / (2.0 * edge);
        Self { direction, x, y, min, scale, size }
    }

    fn bin(&self, position: Vec3) -> [u32; 2] {
        ((Vec2::new(position.dot(self.x), position.dot(self.y)) - self.min) * self.scale)
            .to_array().map(|n| (n as u32).min(self.size - 1))
    }
}

fn sender(s: &Surfel, a: Sides, incoming: Vec3, samples: f32) -> Vec4 {
    let i = usize::from(s.normal.dot(incoming) >= 0.0);
    s.direct[i].extend(0.0) + a[i].sum / samples
}

fn transport(s: &Surfel, state: &mut Sides, incoming: Vec3, signal: Vec4, limit: f32) {
    let cosine = s.normal.dot(incoming);
    let side = usize::from(cosine <= 0.0);
    if side == 0 || s.double_sided {
        state[side].sum += clamp(signal.truncate(), limit).extend(signal.w) * s.albedo * (2.0 * cosine.abs());
        state[side].count += 1;
    }
}

fn offset_half(value: f32) -> f32 {
    // Match the SFLOAT_16 virtual-offset image, including subnormal spacing.
    let exponent = ((value.to_bits() >> 23) & 255) as i32;
    let step = f32::from_bits(((exponent - 10).max(103) as u32) << 23);
    let rounded = (value / step).round_ties_even() * step;
    if rounded.abs() > 65504.0 { f32::INFINITY.copysign(value) } else { rounded }
}

fn cluster_positions(positions: &mut [Vec3], surfels: &[Surfel], settings: &Settings, radius: f32, next: &mut [usize]) {
    if settings.escape == 0.0 || surfels.is_empty() || settings.matrix.determinant() == 0.0 { return; }
    let inverse = settings.matrix.inverse();
    let [x, y, z] = settings.size;
    let dimensions = Vec3::new(x as f32, y as f32, z as f32);
    let mut heads = vec![usize::MAX; positions.len()];
    for (i, surfel) in surfels.iter().enumerate() {
        let coord = (inverse.transform_point3(surfel.position) * 0.5 + 0.5) * dimensions;
        let [i_x, i_y, i_z] = coord.to_array().map(|axis| axis as usize);
        let index = i_x.min(x - 1) + x * (i_y.min(y - 1) + y * i_z.min(z - 1));
        next[i] = std::mem::replace(&mut heads[index], i);
    }
    let search = settings.bias.max(settings.escape);
    let threshold = (settings.bias + settings.escape).powi(2);
    let front = |d: f32| if d.abs() > settings.bias { 0.0 } else { d - if d > 0.0 { settings.bias } else { -settings.bias } };
    let back = |d: f32| if d > settings.escape { 0.0 } else { d + if d > 0.0 { settings.bias } else { -settings.bias } };
    for (p, first) in positions.iter_mut().zip(heads) {
        let group = || std::iter::successors((first != usize::MAX).then_some(first), |&i|
            (next[i] != usize::MAX).then_some(next[i])).map(|i| &surfels[i]);
        let Some(closest) = group().map(|s| (s, s.position.distance_squared(*p)))
            .filter(|(_, distance)| *distance <= threshold).min_by(|a,b| a.1.total_cmp(&b.1)).map(|pair| pair.0)
        else { continue; };
        let axis = if (closest.position - *p).dot(closest.normal) < 0.0 { -closest.normal } else { closest.normal };
        let mut positive: Option<(f32, bool)> = None;
        let mut negative: Option<(f32, bool)> = None;
        for s in group() {
            let delta = s.position - *p;
            let d = axis.dot(delta);
            if d.abs() > search || (delta - axis * d).length_squared() > radius * radius { continue; }
            if d > 0.0 {
                if positive.is_none_or(|(near, _)| d < near) { positive = Some((d, axis.dot(s.normal) < 0.0)); }
            } else if negative.is_none_or(|(near, _)| d > near) { negative = Some((d, axis.dot(s.normal) > 0.0)); }
        }
        let offset = match (positive, negative) {
            (Some((p, true)), Some((n, true))) => if p - n < settings.bias * 2.0 { (p + n) * 0.5 } else { front(p) },
            (Some((p, is_front)), Some((n, _))) => {
                let (f,b) = if is_front { (front(p),back(n)) } else { (front(n),back(p)) };
                if f.abs() < b.abs() { f } else { b }
            }
            (Some((d, true)), None) | (None, Some((d, true))) => front(d),
            (Some((d, false)), None) | (None, Some((d, false))) => back(d),
            (None, None) => 0.0,
        };
        if offset != 0.0 {
            *p += Vec3::from_array((offset * axis).to_array().map(offset_half));
        }
    }
}

pub(super) fn bake(
    snapshot: &Snapshot, evaluator: &mut ProbeEvaluator, material_sides: &FxHashMap<Id, bool>,
    excluded: &FxHashSet<Id>, capture: &Capture<'_>,
    settings: &Settings, memory_budget: u64, cancelled: &impl Fn() -> bool,
) -> Result<Option<Grid>> {
    let Some(raster) = Raster::new(snapshot, settings, excluded) else { return Ok(None); };
    let [x, y, z] = settings.size;
    let n = x.checked_mul(y).and_then(|xy| xy.checked_mul(z)).ok_or_else(|| ShimError::range("light probe grid size"))?;
    let grid_bytes = (n as u64).saturating_mul(160);
    let surfel_bytes = (size_of::<Surfel>() + 2 * size_of::<Sides>() + size_of::<Entry>() + 2 * size_of::<usize>() + 24) as u64;
    if grid_bytes > memory_budget { return Err(ShimError::range("light probe grid exceeds this program's memory budget")); }
    let max_surfels = (memory_budget - grid_bytes) / surfel_bytes;
    let stop = || if cancelled() { Err(ShimError::invalid("Light probe bake cancelled")) } else { Ok(()) };
    let mut surfels = Vec::new();
    let mut points = Vec::new();
    let mut materials = Vec::new();
    let mut volume = FxHashMap::default();
    for entity in crate::scene::entities(snapshot).filter(|entity| included(entity, excluded)) {
        stop()?;
        let Some(mesh) = snapshot.mesh_view(entity.geometry) else { continue; };
        let transform = matrix(entity.transform);
        let reflected = transform.determinant() < 0.0;
        let overrides = snapshot.bytes(entity.override_slots).map(|data| data.as_chunks::<16>().0).unwrap_or_default();
        let mut last_material = None;
        let mut volume_only = false;
        let mut flush = |material: Id, points: &mut Vec<ProbeSample>| -> Result<()> {
            if points.is_empty() { return Ok(()); }
            materials.resize_with(points.len(), ProbeMaterial::default);
            evaluator.evaluate(material, entity.geometry, transform.to_cols_array(), points, &mut materials)?;
            let double_sided = material_sides.get(&material).copied().unwrap_or(false);
            for (point, result) in points.drain(..).zip(&materials) {
                if surfels.len() as u64 == max_surfels { return Err(ShimError::range("light probe surfels exceed this program's memory budget")); }
                if surfels.len() == surfels.capacity() {
                    let capacity = ((surfels.len() as u64).saturating_mul(2)).max(1).min(max_surfels) as usize;
                    surfels.try_reserve_exact(capacity - surfels.len())
                        .map_err(|_| ShimError::range("not enough memory for light probe surfels"))?;
                }
                let position = Vec3::from_array(point.position);
                let normal = Vec3::from_array(point.normal);
                let albedo = Vec3::from_array(result.diffuse);
                let emission = if settings.flags & 4 != 0 { Vec3::from_array(result.emission) } else { Vec3::ZERO };
                let direct = |normal| -> Result<Vec3> {
                    let light = if settings.flags & 2 != 0 && albedo != Vec3::ZERO {
                        capture.direct_light(position, normal, albedo, settings.epsilon)?
                    } else { Vec3::ZERO };
                    Ok(emission + light)
                };
                surfels.push(Surfel { position, normal, albedo: albedo.extend((albedo.element_sum() / 3.0).clamp(0.0, 1.0)),
                    direct: [direct(normal)?, if double_sided { direct(-normal)? } else { Vec3::ZERO }], double_sided });
            }
            Ok(())
        };
        for i in 0..mesh.indices.len() {
            if i % 256 == 0 { stop()?; }
            let Some(indices) = mesh.triangle(i) else { continue; };
            let [Some(a), Some(b), Some(c)] = indices.map(|id| mesh.position(id as usize)) else { continue; };
            let slot = mesh.tri_material.get(i).map_or(0, |row| u32::from_le_bytes(*row) as usize);
            let material = overrides.get(slot).copied().filter(|id| *id != [0; 16])
                .or_else(|| mesh.slots.get(slot).copied()).unwrap_or([0; 16]);
            if last_material != Some(material) {
                if let Some(previous) = last_material { flush(previous, &mut points)?; }
                last_material = Some(material);
                volume_only = *volume.entry(material).or_insert_with(|| is_volume_only_material(snapshot, material));
            }
            if volume_only { continue; }
            let uv = [0, 1, 2].map(|j| mesh.uv.and_then(|uv| uv.get(i * 3 + j))
                .map_or(Vec2::ZERO, |row| Vec2::from_array(row.as_chunks::<4>().0.first_chunk::<2>().unwrap().map(f32::from_le_bytes))));
            raster.triangle([a, b, c].map(|p| transform.transform_point3(Vec3::from_array(p))), uv, reflected, |point| {
                points.push(point);
                if points.len() == 256 { stop()?; flush(material, &mut points)?; }
                Ok(())
            })?;
        }
        if let Some(material) = last_material { flush(material, &mut points)?; }
    }
    let [width, height, depth] = settings.size;
    let step = 2.0 * Vec3::new((width + 1) as f32, (height + 1) as f32, (depth + 1) as f32).recip();
    let mut positions = Vec::with_capacity(n);
    for i in 0..n {
        if i % 256 == 0 { stop()?; }
        let coord = Vec3::new((i % x + 1) as f32, ((i / x) % y + 1) as f32, (i / (x * y) + 1) as f32);
        positions.push(settings.matrix.transform_point3(coord * step - Vec3::ONE));
    }
    let mut next = vec![usize::MAX; surfels.len()];
    cluster_positions(&mut positions, &surfels, settings, FRAC_1_SQRT_2 / raster.density, &mut next);
    let mut bands = vec![[Vec4::ZERO; 4]; n];
    let mut validity = vec![0u32; n];
    let mut entries = Vec::with_capacity(surfels.len());
    let mut ranges = FxHashMap::default();
    let mut prev = vec![usize::MAX; surfels.len()];
    let mut state = vec![Sides::default(); surfels.len()];
    let mut output = state.clone();
    let world = settings.flags & 1 != 0;
    let indirect = settings.flags & 2 != 0;
    let samples = settings.samples as f32;
    let rotation = Mat4::from_cols(settings.matrix.x_axis.normalize_or_zero(), settings.matrix.y_axis.normalize_or_zero(),
        settings.matrix.z_axis.normalize_or_zero(), Vec4::W);
    let inverse_rotation = if rotation.determinant() == 0.0 { Mat4::IDENTITY } else { rotation.inverse() };
    for sample in 1..=settings.samples {
        stop()?;
        let rays = RayGrid::new(&raster, sample);
        entries.clear();
        entries.extend(surfels.iter().enumerate().map(|(surfel, s)| Entry {
            bin: rays.bin(s.position), depth: s.position.dot(rays.direction), surfel,
        }));
        entries.sort_unstable_by(|a, b| a.bin.cmp(&b.bin).then_with(|| b.depth.total_cmp(&a.depth)).then(a.surfel.cmp(&b.surfel)));
        ranges.clear();
        let mut start = 0;
        for group in entries.chunk_by(|a, b| a.bin == b.bin) {
            ranges.insert(group[0].bin, start);
            for (i, entry) in group.iter().enumerate() {
                let s = entry.surfel;
                prev[s] = if i == 0 { usize::MAX } else { group[i - 1].surfel };
                next[s] = group.get(i + 1).map_or(usize::MAX, |entry| entry.surfel);
            }
            let mut budget = 2000;
            for entry in group {
                let i = entry.surfel;
                let s = &surfels[i];
                let valid = |j: usize| s.normal.dot((surfels[j].position - s.position).normalize_or_zero()).abs() >= 0.05;
                let mut a = next[i];
                while budget != 0 && a != usize::MAX && !valid(a) { a = next[a]; budget -= 1; }
                next[i] = a;
                let mut b = prev[i];
                while budget != 0 && b != usize::MAX && !valid(b) { b = prev[b]; budget -= 1; }
                prev[i] = b;
            }
            start += group.len();
        }
        let sky = [-rays.direction, rays.direction].map(|direction| if world {
            Vec3::from_array(evaluator.world_radiance(direction.to_array()))
        } else { Vec3::ZERO });
        let sky_bounce = sky.map(|rgb| if world && indirect { rgb.extend(0.0) } else { Vec4::W });
        for (i, surfel) in surfels.iter().enumerate() {
            let mut outgoing = state[i];
            for (side, neighbor) in [next[i], prev[i]].into_iter().enumerate() {
                let (direction, signal) = if neighbor == usize::MAX {
                    (if side == 0 { -rays.direction } else { rays.direction }, sky_bounce[side])
                } else {
                    let s = &surfels[neighbor];
                    let ray = (s.position - surfel.position).normalize_or_zero();
                    let signal = sender(s, state[neighbor], ray, samples);
                    (ray, if indirect { signal } else { Vec4::W * signal.w })
                };
                transport(surfel, &mut outgoing, direction, signal, settings.indirect_limit);
            }
            output[i] = outgoing;
        }
        std::mem::swap(&mut state, &mut output);
        for (i, &p) in positions.iter().enumerate() {
            let mut before = usize::MAX;
            let mut after = ranges.get(&rays.bin(p)).map_or(usize::MAX, |&start| entries[start].surfel);
            let depth = p.dot(rays.direction);
            for _ in 0..9999 {
                if after == usize::MAX || surfels[after].position.dot(rays.direction) < depth { break; }
                before = after;
                after = next[after];
            }
            for (side, hit) in [after, before].into_iter().enumerate() {
                let (direction, signal, valid) = if hit == usize::MAX {
                    (if side == 0 { -rays.direction } else { rays.direction },
                        clamp(sky[side], settings.direct_limit).extend(if world { 0.0 } else { 1.0 }), true)
                } else {
                    let s = &surfels[hit];
                    let direction = (s.position - p).normalize_or_zero();
                    let side = usize::from(s.normal.dot(direction) >= 0.0);
                    let b = state[hit][side];
                    let reflected = if b.count == 0 { Vec4::ZERO } else { b.sum / b.count as f32 };
                    (direction, clamp(s.direct[side], settings.direct_limit).extend(0.0) + reflected, s.double_sided || side == 0)
                };
                validity[i] += u32::from(valid);
                for (band, weight) in bands[i].iter_mut().zip(basis(inverse_rotation.transform_vector3(direction))) {
                    *band += signal * weight;
                }
            }
        }
    }
    let factor = 2.0 * PI / samples;
    let mut grid = Grid { size: settings.size, irradiance: std::array::from_fn(|_| Vec::with_capacity(n * 3)),
        visibility: std::array::from_fn(|_| Vec::with_capacity(n)), validity: Vec::with_capacity(n) };
    for (row, valid) in bands.into_iter().zip(validity) {
        for (i, band) in row.into_iter().enumerate() {
            grid.irradiance[i].extend((band.truncate() * factor).to_array());
            grid.visibility[i].push(band.w * factor);
        }
        grid.validity.push((valid as f32 * (127.5 / samples)).round() as u8);
    }
    Ok(Some(grid))
}

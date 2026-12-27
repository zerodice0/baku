use super::*;
use crate::dom::transform::{Mode, Transform};
use ba_blend::hair::{KdTree3, particle_cloth_rest::emitter_face_corners};
use glam::{DMat3, DVec3};

fn relax_lengths(keys: &mut [KeyData], lengths: &[f32], fixed_root: bool) {
    let rate = 1. / keys.len() as f32;
    let correction = |delta: Vec3, length| delta.normalize_or_zero() * (rate * (delta.length() - length));
    let mut next = Vec3::ZERO;
    for _ in 1..keys.len() {
        let mut previous = Vec3::ZERO;
        for i in usize::from(fixed_root)..keys.len() {
            let prior = if i != 0 { correction(keys[i - 1].co - keys[i].co, lengths[i - 1]) } else { Vec3::ZERO };
            if i + 1 < keys.len() { next = correction(keys[i + 1].co - keys[i].co, lengths[i]); }
            if i != 0 { keys[i - 1].co += previous; }
            previous = prior + next;
        }
    }
}

fn constrain_lengths(keys: &mut [KeyData], lengths: &[f32]) {
    for (i, &length) in lengths.iter().enumerate() {
        let p = keys[i].co;
        keys[i + 1].co = p + (keys[i + 1].co - p).normalize_or_zero() * length;
    }
}

struct EmitterField {
    tree: KdTree3,
    samples: Vec<(Vec3, Vec3)>,
    distance: f32,
}

impl EmitterField {
    fn new(mesh: &Mesh, distance: f32) -> Option<Self> {
        let samples = emitter_face_corners(mesh)?.into_iter().map(|(_, corners, count)| {
            let mut center = Vec3::ZERO;
            let mut normal = Vec3::ZERO;
            for &corner in &corners[..count] {
                let v = mesh.corner_verts[corner as usize] as usize;
                center += Vec3::from_array(mesh.positions[v]);
                normal += mesh.normals.get(v).copied().map_or(Vec3::ZERO, Vec3::from_array);
            }
            (center / count as f32, normal.normalize_or_zero())
        }).collect::<Vec<_>>();
        if samples.is_empty() { return None; }
        let tree = KdTree3::build(samples.iter().enumerate().map(|(i, &(p, _))| (p.to_array(), i as u32)).collect());
        Some(Self { tree, samples, distance })
    }

    fn deflect(&self, keys: &mut [KeyData], hair: Mat4) -> bool {
        if keys.len() < 2 { return false; }
        let inverse = hair.inverse();
        let clear = hair.transform_vector3(keys[1].co - keys[0].co).length() * self.distance;
        let mut moved = false;
        for (i, key) in keys.iter_mut().enumerate().skip(1) {
            let p = hair.transform_point3(key.co);
            let Some(nearest) = self.tree.find_nearest(p.to_array()) else { continue; };
            let (center, normal) = self.samples[nearest as usize];
            let target = if i == 1 { clear } else { clear * 1.3333 };
            let distance = (p - center).dot(normal);
            if distance < target {
                let next = inverse.transform_point3(p + normal * (target - distance));
                moved |= next != key.co;
                key.co = next;
            }
        }
        moved
    }
}

impl NativeEngine {
    pub fn transform_particle_hair(&mut self, system: Handle, scene: Handle, basis: DMat3, pivot: Option<DVec3>, median: bool, mode: Mode, proportional: Option<(f64, &str)>, snap: &dyn Fn(DVec3, DVec3) -> DVec3) -> Result<bool> {
        self.writable(system)?;
        let ps = self.value(system)?;
        // Baked emitter keys are selectable only through a session's point-cache edit, so none are selected here.
        let Some(part) = ps.follow("part").filter(|p| p.int("type") == 2) else { return Ok(false); };
        let flags = ps.int("flag");
        let mut hair = Hair::read(ps);
        if !hair.keys.iter().any(|k| k.flags & (SELECT | HIDE) == SELECT) { return Ok(false); }
        let (object, mesh) = self.particle_hair_mesh(system)?;
        let world = Mat4::from_cols_array(&self.object_world_matrix(object)?);
        let frames = if flags & GLOBAL == 0 { hair.roots(&mesh, part.int("from") == 0)? } else { Vec::new() };
        let settings = self.value(scene)?.follow("toolsettings");
        if settings.is_some_and(|s| s.int("particle.selectmode") == 1) { return Ok(false); }
        let lock = settings.map_or(0, |s| s.int("particle.flag"));
        let keep_lengths = lock & 1 != 0 && flags & GLOBAL == 0;
        let fixed_root = lock & 2 != 0 && flags & GLOBAL == 0;
        let emitter = if lock & 4 != 0 && flags & GLOBAL == 0 {
            EmitterField::new(&mesh, settings.map_or(0.25, |s| s.float("particle.emitterdist")) * 0.75)
        } else { None };
        let mirror = if flags & GLOBAL == 0 && self.value(object)?.follow("data").is_some_and(|m| m.int("symmetry") & 1 != 0) {
            Some(mirrored_rows(&hair, &frames))
        } else { None };
        let mut recalc = if mirror.is_some() { vec![false; hair.rows.len()] } else { Vec::new() };
        let mut points = vec![DVec3::ZERO; hair.keys.len()];
        let mut sum = DVec3::ZERO;
        let mut lo = DVec3::splat(f64::INFINITY);
        let mut hi = DVec3::splat(f64::NEG_INFINITY);
        let mut count = 0;
        let frame = |i| if flags & GLOBAL != 0 { Mat4::IDENTITY } else { to_world(world, frames[i]) };
        for (i, row) in hair.rows.iter().enumerate() {
            if row.hidden { continue; }
            let m = frame(i);
            for (j, key) in hair.coordinates(row).iter().enumerate() {
                let p = m.transform_point3(key.co).as_dvec3();
                points[row.start + j] = p;
                if key.flags & (SELECT | HIDE) != SELECT { continue; }
                sum += p;
                lo = lo.min(p);
                hi = hi.max(p);
                count += 1;
            }
        }
        if count == 0 { return Ok(false); }
        let pivot = pivot.unwrap_or_else(|| if median { sum / count as f64 } else { (lo + hi) * 0.5 });
        let mode = if let Mode::ToSphere { factor, .. } = mode {
            let radius = points.iter().zip(&hair.keys).filter(|(_, k)| k.flags & (SELECT | HIDE) == SELECT)
                .map(|(p,_)| p.distance(pivot)).sum::<f64>() / count as f64;
            Mode::ToSphere { radius, factor }
        } else { mode };
        let transform = Transform { mode, basis, pivot };
        let mut changed = false;
        let mut lengths = Vec::new();
        let mut distances = Vec::new();
        for (i, row) in hair.rows.iter().enumerate() {
            if row.hidden || row.len == 0 { continue; }
            let range = row.start..row.start + row.len;
            if !hair.keys[range.clone()].iter().any(|k| k.flags & (SELECT | HIDE) == SELECT) { continue; }
            let inverse = frame(i).inverse();
            if proportional.is_some() {
                distances.resize(row.len, f64::INFINITY);
                let p = &points[range.clone()];
                let mut d = f64::INFINITY;
                for j in 0..row.len {
                    if hair.keys[row.start+j].flags & (SELECT | HIDE) == SELECT { d = 0.; }
                    else if j > 0 { d += p[j].distance(p[j-1]); }
                    distances[j] = d;
                }
                let mut d = f64::INFINITY;
                for j in (0..row.len).rev() {
                    if hair.keys[row.start+j].flags & (SELECT | HIDE) == SELECT { d = 0.; }
                    else if j + 1 < row.len { d += p[j].distance(p[j+1]); }
                    distances[j] = distances[j].min(d);
                }
            }
            let keys = &mut hair.keys[range];
            if keep_lengths {
                lengths.clear();
                lengths.extend(keys.windows(2).map(|w| w[0].co.distance(w[1].co)));
            }
            let mut moved = false;
            for (j, key) in keys.iter_mut().enumerate() {
                if key.flags & HIDE != 0 || j == 0 && fixed_root { continue; }
                let weight = if key.flags & SELECT != 0 { 1. } else if let Some((radius, falloff)) = proportional {
                    let d = distances[j];
                    if d > radius { continue; }
                    let x = 1. - d / radius;
                    match falloff {
                        "SPHERE" => (2. * x - x*x).sqrt(),
                        "ROOT" => x.sqrt(),
                        "INVERSE_SQUARE" => x * (2. - x),
                        "SHARP" => x*x,
                        "LINEAR" => x,
                        "CONSTANT" => 1.,
                        _ => x*x*(3. - 2.*x),
                    }
                } else { continue; };
                let p = points[row.start + j];
                let next = snap(p, transform.map_point(p, weight));
                if next == p { continue; }
                let next = inverse.transform_point3(next.as_vec3());
                if !next.is_finite() { return Err(ShimError::value("non-finite particle transform")); }
                moved |= key.co != next;
                key.co = next;
            }
            let update = moved || proportional.is_none();
            if update {
                if keep_lengths { relax_lengths(keys, &lengths, fixed_root); }
                if let Some(emitter) = &emitter { moved |= emitter.deflect(keys, to_world(Mat4::IDENTITY, frames[i])); }
                if keep_lengths { constrain_lengths(keys, &lengths); }
            }
            if mirror.is_some() { recalc[i] = update; }
            changed |= moved || update && keep_lengths;
        }
        if let Some(mirror) = mirror {
            for (i, target) in mirror.into_iter().enumerate() {
                if !recalc[i] { continue; }
                let Some(target) = target else { continue; };
                recalc[target] = false;
                let source = hair.rows[i];
                let dest = hair.rows[target];
                let to_object = to_world(Mat4::IDENTITY, frames[i]);
                let from_object = to_world(Mat4::IDENTITY, frames[target]).inverse();
                let reflect = |p| from_object.transform_point3(reflect_x(to_object.transform_point3(p)));
                if source.len == dest.len {
                    for j in 0..source.len {
                        let p = reflect(hair.keys[source.start + j].co);
                        changed |= p != hair.keys[dest.start + j].co;
                        hair.keys[dest.start + j].co = p;
                    }
                } else {
                    let start = hair.keys.len();
                    hair.keys.extend_from_within(source.start..source.start + source.len);
                    for key in &mut hair.keys[start..] {
                        key.co = reflect(key.co);
                        key.flags &= !SELECT;
                    }
                    hair.rows[target].start = start;
                    hair.rows[target].len = source.len;
                    changed = true;
                }
            }
        }
        if changed { self.edit(|edit| hair.write(edit, system.key, flags | EDITED))?; }
        Ok(true)
    }
}

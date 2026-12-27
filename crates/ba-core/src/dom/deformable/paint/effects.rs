use super::{Options, Pigment};
use glam::{Vec3, Vec4};
use rayon::prelude::*;

pub(super) fn each_pigment(points: &mut [Pigment], edit: impl Fn(usize, &mut Pigment) + Send + Sync) {
    if points.len() >= 4096 {
        points.par_iter_mut().enumerate().with_min_len(1024).for_each(|(i, p)| edit(i, p));
    } else {
        for (i, p) in points.iter_mut().enumerate() { edit(i, p); }
    }
}

#[derive(Default)]
pub(super) struct Buffers {
    previous: Vec<Pigment>,
    previous_velocity: Vec<Vec3>,
    force: Vec<Vec3>,
    links: Vec<Link>,
}

#[derive(Clone, Copy)]
struct Link { target: usize, direction: Vec3, distance: f32 }

/// Blender's alpha-weighted pigment interpolation does not use the same
/// weights for RGB as a direct RGBA lerp.
fn mix(a: Vec4, b: Vec4, ratio: f32) -> Vec4 {
    if b.w == 0. { return a.truncate().extend(a.w * (1. - ratio)); }
    if a.w == 0. { return b.truncate().extend(b.w * ratio); }
    let weight = b.w / (a.w + b.w);
    let t = if ratio <= 0.5 { weight * 2. * ratio } else { let r = 2. * ratio - 1.; weight * (1. - r) + r };
    a.lerp(b, t)
}

fn targets(links: &[Link], force: Vec3) -> [Option<(Link, f32)>; 2] {
    let mut first = None;
    let mut second = None;
    let mut a = 0.;
    let mut b = 0.;
    for &link in links {
        let dot = link.direction.dot(force);
        if dot > a { a = dot; first = Some(link); }
    }
    let Some(first) = first else { return [None, None]; };
    for &link in links {
        if link.target == first.target { continue; }
        let dot = link.direction.dot(force);
        if dot > b && link.direction.dot(first.direction) < a { b = dot; second = Some(link); }
    }
    if let Some(second) = second {
        let angle = first.direction.dot(second.direction).clamp(-1., 1.).acos();
        let normal = first.direction.cross(second.direction).normalize_or_zero();
        let intersection = force.dot(normal);
        let projected = (force - normal * intersection).normalize_or_zero();
        let frac = first.direction.dot(projected).clamp(-1., 1.).acos() / angle;
        let scale = intersection.abs().clamp(0., 1.).acos() / std::f32::consts::FRAC_PI_2;
        [Some((first, (1. - frac) * scale)), Some((second, frac * scale))]
    } else {
        [Some((first, 1. - a.clamp(0., 1.).acos() / std::f32::consts::FRAC_PI_2)), None]
    }
}

impl Buffers {
    fn prepare_links(
        &mut self, positions: &[Vec3], aa: usize, targets_at: &[usize], offsets: &[usize],
    ) -> f32 {
        self.links.clear();
        let mut sum = 0_f64;
        for (i, range) in offsets.windows(2).enumerate() {
            for &j in &targets_at[range[0]..range[1]] {
                let offset = positions[j*aa] - positions[i*aa];
                let distance = offset.length();
                sum += f64::from(distance);
                self.links.push(Link { target: j, direction: offset.normalize_or_zero(), distance });
            }
        }
        (sum / self.links.len() as f64) as f32
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn smudge(
        &mut self, points: &mut [Pigment], velocity: &[Vec3], positions: &[Vec3],
        aa: usize, adjacency: &[usize], offsets: &[usize], border: &[usize], strength: f32, time: f32,
    ) {
        if adjacency.is_empty() || strength == 0. { return; }
        let highest = velocity.iter().map(|v| v.length_squared()).fold(0., f32::max).sqrt();
        if highest == 0. { return; }
        let distance = self.prepare_links(positions, aa, adjacency, offsets);
        let steps = (highest / distance * time).ceil().clamp(0., 12.) as u32;
        if steps == 0 { return; }
        let scale = strength * time / steps as f32;
        for _ in 0..steps {
            for (i, range) in offsets.windows(2).enumerate() {
                if border.binary_search(&i).is_ok() { continue; }
                let v = velocity[i];
                let speed = v.length();
                if speed == 0. { continue; }
                let source = points[i];
                for (link, dot) in targets(&self.links[range[0]..range[1]], v / speed).into_iter().flatten() {
                    if dot <= 0. || link.distance == 0. { continue; }
                    let ratio = (dot * scale * speed / link.distance).min(strength);
                    let p = &mut points[link.target];
                    let a = p.dry.w + (source.dry.w - p.dry.w) * ratio;
                    let b = p.wet.w + (source.wet.w - p.wet.w) * ratio;
                    p.dry = mix(p.dry, source.dry, ratio).truncate().extend(a);
                    p.wet = mix(p.wet, source.wet, ratio).truncate().extend(b);
                    points[i].wetness *= 1. - ratio;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn step(
        &mut self, points: &mut [Pigment], options: Options, timestep: f32, positions: &[Vec3],
        previous_positions: &[Vec3], polygon_positions: &[Vec3], aa: usize, targets_at: &[usize],
        offsets: &[usize], border: &[usize], gravity: Vec3, mut effect: impl FnMut(usize, Vec3) -> Vec3,
    ) {
        if targets_at.is_empty() { return; }
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for &p in polygon_positions { min = min.min(p); max = max.max(p); }
        let dimension = (max-min).max_element();
        if dimension <= 0. { return; }
        let distance_scale = dimension * 0.2;
        let average = self.prepare_links(positions, aa, targets_at, offsets) / distance_scale;
        let mut speed: f32 = 0.;
        if options.effect & 1 != 0 { speed = speed.max(options.spread); }
        if options.effect & 4 != 0 { speed = speed.max(options.shrink); }
        if options.effect & 2 != 0 {
            self.force.resize(points.len(), Vec3::ZERO);
            if options.drip_acc != 0. { self.previous_velocity.resize(points.len(), Vec3::ZERO); }
            let mut average = 0_f64;
            for (i, f) in self.force.iter_mut().enumerate() {
                let p = positions[i*aa];
                let velocity = p - previous_positions[i];
                let mut value = gravity + effect(i, p) - velocity * options.drip_vel;
                if let Some(before) = self.previous_velocity.get_mut(i) {
                    value -= (velocity - *before) * options.drip_acc;
                    *before = velocity;
                }
                average += f64::from(value.length());
                *f = value;
            }
            speed = speed.max((average / points.len() as f64) as f32);
        }
        let steps = (0.075 * speed / average * timestep).ceil().clamp(1., 20.) as u32;
        let movement = 0.05 * distance_scale * timestep / steps as f32;
        self.previous.resize(points.len(), Pigment::default());
        for _ in 0..steps {
            if options.effect & 1 != 0 {
                let limit = movement * options.spread;
                self.previous.copy_from_slice(points);
                each_pigment(points, |i, p| {
                    if border.binary_search(&i).is_ok() { return; }
                    let links = &self.links[offsets[i]..offsets[i+1]];
                    let factor = 1. / links.len() as f32;
                    for l in links {
                        let q = self.previous[l.target];
                        let color = q.wetness.min(p.wetness).min(1.) * 0.25 * options.color_spread;
                        if color != 0. { p.wet = mix(p.wet, q.wet, color).truncate().extend(p.wet.w); }
                        if q.wetness < p.wetness || q.wetness < 0.001 { continue; }
                        let scale = if l.distance < limit { 1. } else { limit / l.distance };
                        let w = (factor * q.wetness.min(1.) * scale).clamp(0., 1.);
                        p.wetness += w * (q.wetness - p.wetness);
                        p.wet = mix(p.wet, q.wet, w);
                    }
                });
            }
            if options.effect & 4 != 0 {
                let limit = movement * options.shrink;
                self.previous.copy_from_slice(points);
                each_pigment(points, |i, p| {
                    if border.binary_search(&i).is_ok() { return; }
                    let links = &self.links[offsets[i]..offsets[i+1]];
                    for l in links {
                        if p.dry.w <= 0. && p.wet.w <= 0. && p.wetness <= 0. { break; }
                        let q = self.previous[l.target];
                        let scale = if l.distance < limit { 1. } else { limit / l.distance };
                        let reduce = |a: f32, b: f32, divisor: f32| (a - ((1. - b) / divisor * (a - b) * scale).max(0.)).max(0.);
                        p.dry.w = reduce(p.dry.w, q.dry.w, links.len() as f32);
                        p.wet.w = reduce(p.wet.w, q.wet.w, 8.);
                        p.wetness = reduce(p.wetness, q.wetness, 8.);
                    }
                });
            }
            if options.effect & 2 != 0 {
                self.previous.copy_from_slice(points);
                for (i, range) in offsets.windows(2).enumerate() {
                    if border.binary_search(&i).is_ok() { continue; }
                    let source = self.previous[i];
                    let available = (source.wetness - 0.025).clamp(0., 1.);
                    if available <= 0. { continue; }
                    let f = self.force[i];
                    let strength = f.length();
                    if strength <= 0. { continue; }
                    let mut lost = 0.;
                    for (link, influence) in targets(&self.links[range[0]..range[1]], f / strength).into_iter().flatten() {
                        if influence <= 0. || link.distance == 0. { continue; }
                        let amount = (influence * (movement * 0.5 * strength / link.distance).min(1.) * available).min(0.5);
                        let p = &mut points[link.target];
                        let old_wet = p.wetness;
                        p.wetness = (p.wetness + amount).min(5.);
                        let alpha = (amount / source.wetness).clamp(0., 1.);
                        let blended = mix(p.wet, source.wet, alpha).truncate();
                        let a = if source.wet.w > p.wet.w { (p.wet.w + alpha * source.wet.w).min(source.wet.w) } else { p.wet.w };
                        p.wet = blended.extend(a);
                        lost += p.wetness - old_wet;
                    }
                    points[i].wetness = (points[i].wetness - lost).clamp(0., 5.);
                }
            }
        }
    }
}

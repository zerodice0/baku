use super::{Alive, Particle, Rng, history, world};
use anyhow::{Context, Result, ensure};
use ba_blend::{Blend, Value, scene::Object};
use glam::Vec3;

#[derive(Clone, Copy)]
struct Triangle {
    points: [Vec3; 3],
    normal: Vec3,
}
pub(super) struct Collider<'a> {
    spec: Value<'a>,
    spec_owner: u64,
    triangles: Vec<Triangle>,
    hair_tree: Option<ba_softcpu::contact::Tree>,
    min: Vec3,
    max: Vec3,
    motion: Option<Motion>,
}

struct Motion {
    old: u64,
    modifier: u64,
    frame: f32,
    triangles: Vec<[Vec3; 3]>,
}

fn from_mesh(
    mesh: &ba_blend::mesh::Mesh,
    world: glam::Mat4,
) -> Option<(Vec<Triangle>, Vec3, Vec3)> {
    if mesh.corner_verts.len() > 2_000_000 {
        return None;
    }
    let mut indices = Vec::new();
    let mut triangles = Vec::new();
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for face in 0..mesh.face_count() {
        let vertices = mesh.face_verts(face)?;
        let vertex = |i: usize| mesh.positions[vertices[i] as usize];
        ba_blend::triangulate::triangles(vertices.len(), vertex, &mut indices).ok()?;
        for &tri in &indices {
            let points = tri.map(|i| world.transform_point3(vertex(i).into()));
            if !points.iter().all(|p| p.is_finite()) {
                return None;
            }
            let normal = (points[1] - points[0])
                .cross(points[2] - points[0])
                .normalize_or_zero();
            for p in points {
                min = min.min(p);
                max = max.max(p);
            }
            triangles.push(Triangle { points, normal });
        }
    }
    (!triangles.is_empty()).then_some((triangles, min, max))
}

impl<'a> Collider<'a> {
    pub(super) fn with_hair_tree(mut self) -> Self {
        self.hair_tree = Some(ba_softcpu::contact::Tree::from_triangles(
            self.triangles.len(), |i| self.triangles[i].points,
        ));
        self
    }

    pub(super) fn hair_contacts(
        &self, edge: [Vec3; 2], epsilon: f32, time: [f32; 2], mut hit: impl FnMut(f32, Vec3, Vec3, f32, f32),
    ) {
        let margin = epsilon + self.spec.float("pdef_sboft");
        let bounds = Vec3::splat(margin);
        let lo = edge[0].min(edge[1])-bounds;
        let hi = edge[0].max(edge[1])+bounds;
        if lo.cmpgt(self.max).any() || hi.cmplt(self.min).any() { return; }
        let flags = self.spec.int("flag");
        let cull = flags & (1 << 19) != 0;
        let use_normal = flags & (1 << 20) != 0;
        let friction = self.spec.float("pdef_cfrict")*0.01;
        let Some(tree) = &self.hair_tree else { return; };
        tree.overlap_box(lo, hi, |i| {
            let triangle = &self.triangles[i];
            let mut from = triangle.points;
            let mut to = from;
            if let Some(target) = self.motion.as_ref().and_then(|motion| motion.triangles.get(i)) {
                for j in 0..3 {
                    from[j] = triangle.points[j].lerp(target[j],time[0]);
                    to[j] = triangle.points[j].lerp(target[j],time[1]);
                }
            }
            if lo.cmpgt(to[0].max(to[1]).max(to[2])).any() || hi.cmplt(to[0].min(to[1]).min(to[2])).any() { return; }
            if let Some((t,weights,normal,distance)) = ba_softcpu::contact::segment_triangle_contact(edge, from, to, cull, use_normal, margin) {
                let travel = (0..3).map(|j| (to[j]-from[j])*weights[j]).sum();
                hit(t, normal, travel, margin*(8./9.)-distance, friction);
            }
        });
    }

    pub(super) fn ray_surface(
        &self,
        start: Vec3,
        end: Vec3,
        radius: f32,
    ) -> Option<(f32, Vec3, Vec3, u64)> {
        self.first_contact(start, end, radius).map(|h| (h.t, h.normal, h.at, self.spec_owner))
    }

    pub(super) fn ground_ray(&self, start: Vec3, end: Vec3) -> Option<(f32, Vec3, Vec3, u64)> {
        if start.min(end).cmpgt(self.max).any() || start.max(end).cmplt(self.min).any() {
            return None;
        }
        self.triangles.iter()
            .filter_map(|&triangle| ground_contact(start, end, triangle))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(t, at, normal)| (t, at, normal, self.spec_owner))
    }

    fn first_contact(&self, start: Vec3, end: Vec3, radius: f32) -> Option<Hit> {
        let r = Vec3::splat(radius);
        if (start.min(end) - r).cmpgt(self.max).any() || (start.max(end) + r).cmplt(self.min).any()
        {
            return None;
        }
        self.triangles.iter().filter_map(|&t| hit_triangle(start,end,t,radius)).min_by(|a, b| a.t.total_cmp(&b.t))
    }

    pub(super) fn new(file: &Blend<'_>, object: &Object, spec: Value<'a>) -> Option<Self> {
        let mesh = file.mesh(object.data).ok()?;
        let (triangles, min, max) = from_mesh(&mesh, world(file, object.old))?;
        let motion =
            (history::moving(file, object) || history::deforming(file, object)).then(|| Motion {
                old: object.old,
                modifier: object
                    .modifiers
                    .iter()
                    .find(|m| m.kind == "COLLISION" && m.show_viewport)
                    .map_or(0, |m| m.old),
                frame: f32::NAN,
                triangles: Vec::new(),
            });
        Some(Self {
            spec,
            spec_owner: object.old,
            triangles,
            hair_tree: None,
            min,
            max,
            motion,
        })
    }

    pub(super) fn obscures(&self, origin: Vec3, target: Vec3, skip: u64) -> Option<f32> {
        if skip == self.spec_owner || self.spec.float("absorption") == 0. {
            return None;
        }
        let d = target - origin;
        self.triangles.iter().enumerate().any(|(i, triangle)| {
                let [a, b, c] = self.motion.as_ref().and_then(|m| m.triangles.get(i)).copied().unwrap_or(triangle.points);
                let u = b - a;
                let v = c - a;
                let h = d.cross(v);
                let det = u.dot(h);
                if det.abs() <= f32::EPSILON {
                    return false;
                }
                let s = origin - a;
                let x = s.dot(h) / det;
                let q = s.cross(u);
                let y = d.dot(q) / det;
                let t = v.dot(q) / det;
                x >= 0. && y >= 0. && x + y <= 1. && t >= 0. && t <= 1.
            })
            .then(|| (1. - self.spec.float("absorption")).clamp(0., 1.))
    }

    pub(super) fn motion_object(&self) -> Option<u64> {
        self.motion.as_ref().map(|m| m.old)
    }

    pub(super) fn sample_occluder(&mut self, file: &Blend<'_>, frame: &history::Frame) -> Result<()> {
        let Some(motion) = &mut self.motion else { return Ok(()); };
        let mesh = frame.cage(file, motion.old, motion.modifier, true)?;
        let (triangles, min, max) = from_mesh(&mesh, frame.world(file, motion.old))
            .context("invalid force-field occluder")?;
        self.triangles = triangles;
        self.min = min;
        self.max = max;
        motion.triangles.clear();
        Ok(())
    }

    pub(super) fn sample_motion(
        &mut self,
        file: &Blend<'_>,
        before: &history::Frame,
        after: &history::Frame,
        frame: f32,
    ) -> Result<()> {
        let Some(motion) = &mut self.motion else {
            return Ok(());
        };
        let source = before.cage(file, motion.old, motion.modifier, true)?;
        let target = after.cage(file, motion.old, motion.modifier, true)?;
        ensure!(
            source.corner_verts == target.corner_verts
                && source.face_offsets == target.face_offsets,
            "particle collider '{}' changes topology during simulation",
            file.object(motion.old).map_or_else(String::new, |o| o.name)
        );
        let (triangles, min, max) = from_mesh(&source, before.world(file, motion.old))
            .ok_or_else(|| anyhow::anyhow!("invalid previous particle collider cage"))?;
        let (updated, nmin, nmax) = from_mesh(&target, after.world(file, motion.old))
            .ok_or_else(|| anyhow::anyhow!("invalid current particle collider cage"))?;
        ensure!(
            triangles.len() == updated.len(),
            "particle collider triangulation changes during simulation"
        );
        self.triangles = triangles;
        self.min = min.min(nmin);
        self.max = max.max(nmax);
        motion.frame = frame;
        motion.triangles.clear();
        motion.triangles.extend(updated.into_iter().map(|triangle| triangle.points));
        if let Some(tree) = &mut self.hair_tree {
            tree.refit_triangles(|i| (self.triangles[i].points, motion.triangles[i]));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Hit {
    t: f32,
    normal: Vec3,
    at: Vec3,
    motion: Vec3,
}
fn time_of_impact(origin: Vec3, delta: Vec3, radius: f32) -> Option<f32> {
    let sq = origin.length_squared() - radius * radius;
    if sq <= 0. {
        return Some(0.);
    }
    let a = delta.length_squared();
    let b = origin.dot(delta);
    let dis = b * b - a * sq;
    if a <= 0. || b >= 0. || dis < 0. {
        return None;
    }
    let t = sq / (-b + dis.sqrt());
    (t <= 1.).then_some(t)
}

fn ground_contact(start: Vec3, end: Vec3, triangle: Triangle) -> Option<(f32, Vec3, Vec3)> {
    let [a, b, c] = triangle.points;
    let low = a.min(b).min(c);
    let high = a.max(b).max(c);
    if start.min(end).cmpgt(high).any() || start.max(end).cmplt(low).any() {
        return None;
    }
    let mut normal = triangle.normal;
    if (start - a).dot(normal) < 0. { normal = -normal; }
    let point = |t: f32| start * (1. - t) + end * t;
    let distance = |p: Vec3| (p - a).dot(normal);
    let mut last = 0.;
    let mut previous = distance(start);
    let mut t = 0.001;
    // The long Boid ground ray uses Blender's finite-difference contact
    // solver. An analytical intersection can succeed where this ray does not
    // converge in single precision.
    for iteration in 0..10 {
        let p = point(t);
        let current = distance(p);
        if current == previous {
            if iteration != 0 { return None; }
            last = 1.;
            previous = distance(end);
            t = 0.999;
            continue;
        }
        let step = (t - last) / (current - previous);
        last = t;
        previous = current;
        t -= current * step;
        if iteration == 0 && t < 0. {
            last = 1.;
            previous = distance(end);
            t = 0.999;
            continue;
        }
        if iteration == 1 && !(-1e-5..=1.).contains(&t) { return None; }
        if current.abs() <= 1e-5 {
            if !(-1e-5..1.).contains(&t) { return None; }
            let u = b - a;
            let v = c - a;
            let r = p - a;
            let (uu, uv, vv) = (u.dot(u), u.dot(v), v.dot(v));
            let inverse = (uu * vv - uv * uv).recip();
            let (ur, vr) = (u.dot(r), v.dot(r));
            let s = (vv * ur - uv * vr) * inverse;
            let q = (uu * vr - uv * ur) * inverse;
            let t = t.max(0.);
            return (s >= 0. && q >= 0. && s + q <= 1.).then(|| (t, point(t), normal));
        }
    }
    None
}

fn hit_triangle(start: Vec3, end: Vec3, tri: Triangle, radius: f32) -> Option<Hit> {
    let [a, b, c] = tri.points;
    let mut normal = tri.normal;
    let mut d0 = (start - a).dot(normal);
    if d0 < 0. {
        normal = -normal;
        d0 = -d0;
    }
    let d1 = (end - a).dot(normal);
    let delta = end - start;
    let mut hit = None;
    if d1 < d0 && d1 <= radius {
        let t = ((d0 - radius) / (d0 - d1)).max(0.);
        let q = start.lerp(end, t);
        let u = b - a;
        let v = c - a;
        let r = q - a;
        let den = u.length_squared() * v.length_squared() - u.dot(v).powi(2);
        let dot = u.dot(v);
        let p = (v.length_squared() * u.dot(r) - dot * v.dot(r)) / den;
        let s = (u.length_squared() * v.dot(r) - dot * u.dot(r)) / den;
        if p >= 0. && s >= 0. && p + s <= 1. {
            hit = Some(Hit {
                t,
                normal,
                at: a,
                motion: Vec3::ZERO,
            });
        }
    }
    if hit.is_some() {
        return hit;
    }
    for (a, b) in [(a, b), (b, c), (c, a)] {
        let e = b - a;
        let pa = start - a;
        let sq = e.length_squared();
        let perpendicular = |v: Vec3| v - e * (v.dot(e) / sq);
        if sq > 0.
            && let Some(t) = time_of_impact(perpendicular(pa), perpendicular(delta), radius)
            && hit.is_none_or(|h| t < h.t)
        {
            let q = start.lerp(end, t);
            let f = (q - a).dot(e) / sq;
            if (0.0..=1.0).contains(&f) {
                let at = a + e * f;
                let normal = (q - at).normalize_or_zero();
                if delta.dot(normal) < 0. {
                    hit = Some(Hit {
                        t,
                        normal,
                        at,
                        motion: Vec3::ZERO,
                    });
                }
            }
        }
        if let Some(t) = time_of_impact(pa, delta, radius)
            && hit.is_none_or(|h| t < h.t)
        {
            let normal = (start.lerp(end, t) - a).normalize_or_zero();
            if delta.dot(normal) < 0. {
                hit = Some(Hit {
                    t,
                    normal,
                    at: a,
                    motion: Vec3::ZERO,
                });
            }
        }
    }
    hit
}

// Closest point on a triangle, with coordinates to interpolate surface motion.
pub(super) fn closest(p: Vec3, v: [Vec3; 3]) -> (Vec3, [f32; 3]) {
    let [a, b, c] = v;
    let u = b - a;
    let w = c - a;
    let h = p - a;
    let uu = u.length_squared();
    let uw = u.dot(w);
    let ww = w.length_squared();
    let den = uu * ww - uw * uw;
    if den > 0. {
        let s = (ww * u.dot(h) - uw * w.dot(h)) / den;
        let t = (uu * w.dot(h) - uw * u.dot(h)) / den;
        if s >= 0. && t >= 0. && s + t <= 1. {
            return (a + u * s + w * t, [1. - s - t, s, t]);
        }
    }
    let mut best = (a, [1., 0., 0.]);
    let mut dist = p.distance_squared(a);
    for (i, j) in [(0, 1), (1, 2), (2, 0)] {
        let e = v[j] - v[i];
        let k = ((p - v[i]).dot(e) / e.length_squared().max(f32::MIN_POSITIVE)).clamp(0., 1.);
        let co = v[i] + e * k;
        let d = p.distance_squared(co);
        if d < dist {
            dist = d;
            let mut weights = [0.; 3];
            weights[i] = 1. - k;
            weights[j] = k;
            best = (co, weights);
        }
    }
    best
}

fn moving_triangle(
    start: Vec3,
    end: Vec3,
    tri: Triangle,
    target: [Vec3; 3],
    from: f32,
    to: f32,
    radius: f32,
) -> Option<Hit> {
    let motion = std::array::from_fn::<_, 3, _>(|i| target[i] - tri.points[i]);
    let base = std::array::from_fn(|i| tri.points[i] + motion[i] * from);
    let delta = end - start;
    let span = to - from;
    if motion[0] == motion[1] && motion[1] == motion[2] {
        let translate = motion[0] * span;
        let normal = (base[1] - base[0])
            .cross(base[2] - base[0])
            .normalize_or_zero();
        let mut hit = hit_triangle(
            start,
            end - translate,
            Triangle {
                points: base,
                normal,
            },
            radius,
        )?;
        hit.at += translate * hit.t;
        hit.motion = motion[0];
        return Some(hit);
    }
    // Distance to the moving triangle is Lipschitz continuous. A conservative
    // advance cannot cross the contact before taking the next distance sample.
    let speed = motion
        .iter()
        .map(|&v| (delta - v * span).length())
        .fold(0., f32::max);
    if speed == 0. {
        return None;
    }
    let tolerance = 0.000001;
    let mut t = 0.;
    for _ in 0..48 {
        let p = start + delta * t;
        let vertices = std::array::from_fn(|i| base[i] + motion[i] * (span * t));
        let (at, weights) = closest(p, vertices);
        let offset = p - at;
        let len = offset.length();
        if len <= radius + tolerance {
            let mut normal = offset.normalize_or_zero();
            if normal == Vec3::ZERO {
                normal = (vertices[1] - vertices[0])
                    .cross(vertices[2] - vertices[0])
                    .normalize_or_zero();
            }
            let velocity = motion[0] * weights[0] + motion[1] * weights[1] + motion[2] * weights[2];
            if (delta - velocity * span).dot(normal) >= 0. {
                return None;
            }
            return Some(Hit {
                t,
                normal,
                at,
                motion: velocity,
            });
        }
        t += (len - radius) / speed;
        if t > 1. {
            return None;
        }
    }
    None
}

pub(super) fn check(
    colliders: &[Collider<'_>],
    particle: &mut Particle,
    previous: Particle,
    radius: f32,
    dt: f32,
    old_frame: f32,
    frame: f32,
    timestep: f32,
    settings: i64,
    landed: Option<bool>,
    rng: &mut Rng,
) {
    if colliders.is_empty() || dt <= 0. {
        return;
    }
    let body_z = particle.position.z;
    let ground = landed.map(|_| particle.boid_ground);
    let acc = (particle.velocity - previous.velocity) * (1. / dt);
    let mut start = previous.position;
    let mut vstart = previous.velocity;
    let mut elapsed = 0.;
    let mut permeable = [usize::MAX; 10];
    for iteration in 0..10 {
        let mut best = None;
        let (min, max) = (
            start.min(particle.position) - Vec3::splat(radius),
            start.max(particle.position) + Vec3::splat(radius),
        );
        for (i, c) in colliders.iter().enumerate() {
            if ground == Some(c.spec_owner)
                || permeable[..iteration].contains(&i)
                || min.cmpgt(c.max).any()
                || max.cmplt(c.min).any()
            {
                continue;
            }
            for (j, &tri) in c.triangles.iter().enumerate() {
                let hit = if let Some(motion) = &c.motion {
                    let from = (old_frame - motion.frame + 1.).clamp(0., 1.);
                    let to = (frame - motion.frame + 1.).clamp(0., 1.);
                    moving_triangle(
                        start,
                        particle.position,
                        tri,
                        motion.triangles[j],
                        from + (to - from) * elapsed,
                        to,
                        radius,
                    )
                } else if tri.normal != Vec3::ZERO {
                    hit_triangle(start, particle.position, tri, radius)
                } else {
                    None
                };
                if let Some(hit) = hit
                    && best.is_none_or(|(old, _): (Hit, usize)| hit.t < old.t)
                {
                    best = Some((hit, i));
                }
            }
        }
        let Some((hit, i)) = best else {
            return;
        };
        let pd = colliders[i].spec;
        let normal = hit.normal;
        let mut point = start.lerp(particle.position, hit.t);
        if iteration == 9 {
            particle.position = point + normal * (radius - (point - hit.at).dot(normal));
            particle.velocity = Vec3::ZERO;
            return;
        }
        let next = elapsed + hit.t * (1. - elapsed);
        let dt1 = (next - elapsed) * dt;
        let dt2 = (1. - next) * dt;
        let through = rng.get_float() < pd.float("pdef_perm");
        if !through && (settings & (1 << 12) != 0 || pd.int("flag") & (1 << 4) != 0) {
            particle.death = old_frame + (frame - old_frame) * next;
            particle.alive = Alive::Dying;
            particle.position = point;
            particle.velocity = previous.velocity.lerp(particle.velocity, next);
            return;
        }
        let damping = (pd.float("pdef_damp")
            + pd.float("pdef_rdamp") * 2. * (rng.get_float() - 0.5))
            .clamp(0., 1.);
        let friction = (pd.float("pdef_frict")
            + pd.float("pdef_rfrict") * 2. * (rng.get_float() - 0.5))
            .clamp(0., 1.);
        let sticky = pd.float("pdef_stickness");
        let before = vstart + acc * dt1;
        let surface = hit.motion / timestep;
        let sv = surface.dot(normal);
        let surface_tangent = surface - normal * sv;
        let mut vn = before.dot(normal);
        let mut tangent = before - normal * vn;
        if settings & (1 << 14) != 0 && friction > 0. {
            let rotational = normal.cross(particle.angular) * particle.size;
            let slide = (tangent - surface_tangent - rotational * 0.4)
                * (1. / 1.4)
                * (1. - 0.01 * friction);
            particle.angular = particle
                .angular
                .lerp((-slide).cross(normal) / particle.size.max(0.001), friction);
            tangent = tangent.lerp(slide + surface_tangent, friction);
        } else {
            tangent = tangent.lerp(surface_tangent, friction);
        }
        if vn < 0. {
            vn = (vn + sticky).min(0.);
        }
        vn *= 1. - damping;
        vn = if through {
            vn + sv * damping
        } else if (sv > vn && vn > 0.) || (sv < vn && vn < 0.) {
            sv
        } else {
            sv + vn.abs()
        };
        let mut outgoing = tangent + normal * vn;
        if landed.is_some_and(|landed| landed || point.z <= body_z) {
            point.z = body_z;
            outgoing.z = 0.;
        }
        particle.position = point + outgoing * dt2 + acc * (0.5 * dt2 * dt2);
        particle.velocity = outgoing + acc * dt2;
        if !through {
            let separate = |v: &mut Vec3, at: Vec3| {
                let d = (radius + 0.0001 - (*v - at).dot(normal)).max(0.);
                *v += normal * d;
            };
            separate(&mut point, hit.at);
            separate(&mut particle.position, hit.at + surface * dt2);
            outgoing -= normal * (outgoing.dot(normal) - sv).min(0.);
            particle.velocity -= normal * (particle.velocity.dot(normal) - sv).min(0.);
        } else {
            permeable[iteration] = i;
        }
        particle.velocity -= normal * sticky;
        vstart = outgoing;
        start = point;
        elapsed = next;
    }
}

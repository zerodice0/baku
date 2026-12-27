//! Scene-specific Line Art inputs and shadow projection. Kept out of the Freestyle style pipeline.
use super::{
    freestyle_stroke::{Chain, Knot, chain_lineart, simplify},
    view_map::{
        CONTOUR, Edge, INTERSECTION, LIGHT_CONTOUR, LOOSE, PROJECTED_SHADOW, Projector, edge,
    },
};
use crate::dom::geom::bvh::TriBvh;
use ba_blend::Value;
use ba_scene_graph::Snapshot;
use glam::DVec3;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

#[derive(Clone, Copy, Default)]
pub(super) struct ObjectOptions {
    pub intersection: u8,
    pub usage: u8,
}
impl ObjectOptions {
    pub fn occludes(self) -> bool {
        self.usage != 8
    }
    pub fn features(self) -> bool {
        self.usage & (2 | 8) == 0
    }
    pub fn intersects(self) -> bool {
        self.usage & (2 | 16) == 0
    }
}

/// Collections are visited deepest first, giving a child's nonzero intersection
/// mask precedence. An explicit object usage overrides collection usage.
pub(super) fn object_options(root: Value<'_>) -> HashMap<u64, ObjectOptions> {
    fn visit(
        c: Value<'_>,
        mask: u8,
        inherited: u8,
        seen: &mut HashSet<u64>,
        output: &mut HashMap<u64, ObjectOptions>,
    ) {
        if !seen.insert(c.old()) {
            return;
        }
        let own = if c.int("lineart_flags") & 1 != 0 {
            c.int("lineart_intersection_mask") as u8
        } else {
            0
        };
        let mask = if own != 0 { own } else { mask };
        let usage = match c.int("lineart_usage") as u8 {
            0 => inherited,
            value => value << 1,
        };
        for child in c.list("children").filter_map(|p| p.follow("collection")) {
            visit(child, mask, usage, seen, output);
        }
        for ob in c.list("gobject").filter_map(|p| p.follow("ob")) {
            let own = ob.int("lineart.usage") as u8;
            let settings = output.entry(ob.old()).or_insert(ObjectOptions {
                intersection: mask,
                usage: if own == 0 { usage } else { own },
            });
            if settings.intersection == 0 {
                settings.intersection = mask;
            }
        }
    }
    let mut out = HashMap::new();
    visit(root, 0, 0, &mut HashSet::new(), &mut out);
    out
}

#[derive(Clone, Copy)]
pub(super) struct Light {
    pub parallel: bool,
    origin: DVec3,
    toward_light: DVec3,
    max_distance: f64,
}
impl Light {
    pub fn find(snapshot: &Snapshot, name: &str, limit: f32) -> Option<Self> {
        for id in crate::scene::ids(snapshot, snapshot.root_record().lights) {
            let Some(light) = snapshot.light(id) else {
                continue;
            };
            let Some(entity) = snapshot.entity(light.entity) else {
                continue;
            };
            if snapshot
                .bytes(entity.name)
                .and_then(|b| crate::scene::decode_string(b, "Line Art light").ok())
                .as_deref()
                != Some(name)
            {
                continue;
            }
            let columns = super::affine_columns(&entity.transform);
            return Some(Self {
                parallel: light.kind == 2,
                origin: super::transform_point(&entity.transform, [0.; 3]).as_dvec3(),
                toward_light: columns[2].as_dvec3().normalize_or_zero(),
                max_distance: f64::from(limit.max(0.1)),
            });
        }
        None
    }
    pub fn toward(self, pos: DVec3) -> DVec3 {
        if self.parallel {
            self.toward_light
        } else {
            (self.origin - pos).normalize_or_zero()
        }
    }
    /// Stage two of Blender's enclosed-shape filter: cast the camera-visible
    /// contour onto the first receiver behind it, then test that point in
    /// light space. A visible receiver changes which edge bounds the shape.
    pub fn lit_backdrop(
        self,
        tree: &TriBvh,
        materials: &[(u8, u8)],
        world: DVec3,
        look: DVec3,
        limit: f64,
        mut valid_receiver: impl FnMut(u32) -> bool,
    ) -> bool {
        let origin = world + look * epsilon(world);
        let receiver = tree
            .raycast_all(origin.to_array(), look.to_array(), limit)
            .into_iter()
            .find(|h| materials[h.triangle as usize].0 != 0 && valid_receiver(h.triangle));
        receiver.is_some_and(|hit| {
            let normal = DVec3::from_array(hit.normal);
            let pos = DVec3::from_array(hit.point);
            // The projected segment is hidden from the light camera if it
            // reaches the opposite side of the receiver triangle.
            normal.dot(-look) * normal.dot(self.toward(pos)) >= 0. && !self.blocked(tree, pos)
        })
    }
    pub fn blocked(self, tree: &TriBvh, pos: DVec3) -> bool {
        let shift = epsilon(pos);
        let toward = self.toward(pos);
        let limit = if self.parallel {
            self.max_distance
        } else {
            pos.distance(self.origin).min(self.max_distance)
        };
        tree.raycast(
            (pos + toward * shift).to_array(),
            toward.to_array(),
            (limit - shift).max(0.),
        )
        .is_some()
    }
}
fn epsilon(p: DVec3) -> f64 {
    5e-6 * (1. + p.abs().max_element())
}

/// The cast is an interval in the camera plane, not a collection of
/// independent receiver hits. Intersect the camera line with the triangle
/// sides and reject the zero-depth intervals discarded by Blender's
/// closest-shadow-segment calculation.
pub(super) fn shadow_receiver(p: &Projector, [a, b]: [DVec3; 2], tri: [DVec3; 3]) -> bool {
    let projected = tri.map(|v| p.shadow_projection(v));
    let edge_delta = (b - a).truncate();
    let edge_axis = usize::from(edge_delta.x.abs() <= edge_delta.y.abs());
    let edge_cross = b.truncate().perp_dot(a.truncate());
    let mut hits = [(0f64, 0f64); 2];
    let mut count = 0;
    for i in 0..3 {
        let j = (i + 1) % 3;
        let [u, v] = [projected[i], projected[j]];
        let delta = (v - u).truncate();
        let det = delta.perp_dot(edge_delta);
        if det == 0. {
            continue;
        }
        let axis = usize::from(delta.x.abs() <= delta.y.abs());
        let cross = v.truncate().perp_dot(u.truncate());
        let xy = (edge_delta[axis] * cross - delta[axis] * edge_cross) / det;
        let s = (xy - u[axis]) / delta[axis];
        if !(-1e-9..=1. + 1e-9).contains(&s) {
            continue;
        }
        let s = if p.is_perspective() {
            u.z * s / (u.z * s + v.z * (1. - s))
        } else {
            s
        };
        let hit = p.shadow_projection(tri[i] * (1. - s) + tri[j] * s);
        let t = (hit[edge_axis] - a[edge_axis]) / edge_delta[edge_axis];
        if count == 1 && (hits[0].0 - t).abs() < 1e-9 {
            continue;
        }
        hits[count] = (t, hit.z);
        count += 1;
        if count == 2 {
            break;
        }
    }
    if count != 2 {
        return false;
    }
    if hits[0].0 > hits[1].0 {
        hits.swap(0, 1);
    }
    let [(a, za), (b, zb)] = hits;
    let start = a.max(0.);
    let end = b.min(1.);
    if end - start < 1e-9 {
        return false;
    }
    let depth = |x| {
        let t = (x - a) / (b - a);
        if p.is_perspective() {
            za * zb / ((1. - t) * zb + t * za)
        } else {
            za * (1. - t) + zb * t
        }
    };
    depth(start) != depth(end)
}

pub(super) struct ViewOptions<'a> {
    pub settings: &'a HashMap<u64, ObjectOptions>,
    pub flags: i64,
    pub light: Option<Light>,
    pub shadows: bool,
    pub light_contours: bool,
    pub shadow_selection: i64,
    pub classify_backdrop: bool,
}

pub(super) fn mask_matches(bits: u8, required: u8, exact: bool) -> bool {
    if exact {
        bits == required
    } else {
        bits & required != 0
    }
}

pub(super) fn chains(edges: &[Edge], settings: Value<'_>, size: [u32; 2]) -> Vec<Vec<Knot>> {
    let flags = settings.int("calculation_flags");
    let fuzzy = flags & 3 != 0;
    let loose = flags & (1 << 12) != 0;
    let mut groups = BTreeMap::<_, Vec<&Edge>>::new();
    for e in edges {
        let group = if flags & 2 != 0 || (flags & 1 != 0 && e.nature & INTERSECTION != 0) {
            CONTOUR
        } else if flags & (1 << 14) != 0 {
            e.nature
        } else {
            1 << e.nature.trailing_zeros()
        };
        groups
            .entry((
                group,
                e.qi,
                e.occlusion_mask,
                e.intersection_mask,
                e.shadowed,
            ))
            .or_default()
            .push(e);
    }
    let angle = settings.float("angle_splitting_threshold").cos() as f64;
    let split = settings.float("angle_splitting_threshold") > f32::EPSILON;
    let tolerance = settings.float("chain_smooth_tolerance") / 100. * size[0] as f32;
    let threshold = f64::from(settings.float("chaining_image_threshold").max(0.));
    let geometry = flags & (1 << 13) != 0;
    let mut result = Vec::new();
    for ((kind, _, _, _, _), edges) in groups {
        let paths = chain_lineart(&edges, !fuzzy);
        let paths = if threshold >= 0.0001 && (kind != LOOSE || loose) {
            // Independent chains represent different feature loops. Blender
            // only joins these within one tenth of the same-loop threshold.
            join_nearby(paths, threshold * 0.1, geometry, size)
        } else {
            paths.into_iter().map(|p| p.points).collect()
        };
        for mut points in paths {
            if tolerance > 0. {
                simplify(&mut points, tolerance);
            }
            let mut start = 0;
            if split {
                for (i, w) in points.windows(3).enumerate() {
                    let a = (w[0].p.image - w[1].p.image).normalize_or_zero();
                    let b = (w[2].p.image - w[1].p.image).normalize_or_zero();
                    if a.dot(b) > angle {
                        result.push(points[start..=i + 1].to_vec());
                        start = i + 1;
                    }
                }
            }
            if start != 0 {
                points.drain(..start);
            }
            if points.len() >= 2 {
                result.push(points);
            }
        }
    }
    result
}

/// Each endpoint is indexed once. Joining only removes endpoints from active
/// chains, so the original index is sufficient throughout a join pass.
fn join_nearby(
    paths: Vec<Chain>,
    threshold: f64,
    geometry: bool,
    size: [u32; 2],
) -> Vec<Vec<Knot>> {
    type Cell = [i64; 3];
    let coordinate = |k: Knot| {
        if geometry {
            k.p.world.as_dvec3()
        } else {
            DVec3::new(
                k.p.image.x * 2. / f64::from(size[0]),
                k.p.image.y * 2. / f64::from(size[1]),
                0.,
            )
        }
    };
    let key = |pos: DVec3| (pos / threshold).floor().to_array().map(|x| x as i64);
    let mut index = HashMap::<Cell, Vec<(usize, Knot, bool)>>::new();
    let mut parts = Vec::with_capacity(paths.len());
    let mut result = Vec::new();
    for path in paths {
        if path.cyclic {
            result.push(path.points);
            continue;
        }
        let i = parts.len();
        for (reverse, k) in [
            (false, path.points[0]),
            (true, *path.points.last().unwrap()),
        ] {
            index
                .entry(key(coordinate(k)))
                .or_default()
                .push((i, k, reverse));
        }
        parts.push(Some(path.points));
    }
    let limit = threshold * threshold;
    for seed in 0..parts.len() {
        let Some(points) = parts[seed].take() else {
            continue;
        };
        let mut path = VecDeque::from(points);
        for prepend in [false, true] {
            loop {
                let endpoint = *if prepend {
                    path.front().unwrap()
                } else {
                    path.back().unwrap()
                };
                let p = coordinate(endpoint);
                let [a, b, c] = key(p);
                let mut best = (limit, usize::MAX, false);
                for x in a.saturating_sub(1)..=a.saturating_add(1) {
                    for y in b.saturating_sub(1)..=b.saturating_add(1) {
                        for z in c.saturating_sub(1)..=c.saturating_add(1) {
                            for &(id, k, reverse) in index.get(&[x, y, z]).into_iter().flatten() {
                                if parts[id].is_none() {
                                    continue;
                                }
                                let d = coordinate(k).distance_squared(p);
                                if (d, id, reverse) < best {
                                    best = (d, id, reverse);
                                }
                            }
                        }
                    }
                }
                if best.1 == usize::MAX {
                    break;
                }
                let mut next = parts[best.1].take().unwrap();
                if best.2 {
                    next.reverse();
                }
                let mut next = next.into_iter();
                let linked = next.next().unwrap();
                if linked.p.world.distance_squared(endpoint.p.world) >= 1e-10 {
                    if prepend {
                        path.push_front(linked);
                    } else {
                        path.push_back(linked);
                    }
                }
                if prepend {
                    for k in next {
                        path.push_front(k);
                    }
                } else {
                    path.extend(next);
                }
            }
        }
        result.push(path.into());
    }
    result
}

/// Project light-visible caster boundaries onto their first receiver. Refine
/// triangle changes independently instead of connecting disjoint receivers.
pub(super) fn project_shadows(
    light: Light,
    edges: &[Edge],
    projector: &Projector,
    tree: &TriBvh,
    ranges: &[usize],
) -> Vec<Edge> {
    let mut out = Vec::new();
    for caster in edges.iter().filter(|e| e.nature & LIGHT_CONTOUR != 0) {
        let image_len = caster.points[0].image.distance(caster.points[1].image);
        let samples = (image_len * 2.).ceil().clamp(16., 8192.) as u32;
        let [a, b] = caster.points.map(|p| p.world.as_dvec3());
        let hit = |t: f64| {
            let from = a + (b - a) * t;
            if light.blocked(tree, from) {
                return None;
            }
            let direction = -light.toward(from);
            let step = epsilon(from);
            let ray = from + direction * step;
            tree.raycast(ray.to_array(), direction.to_array(), light.max_distance)
                .map(|h| (h.triangle, ray + direction * h.t))
        };
        let id = |v: Option<(u32, DVec3)>| v.map(|v| v.0);
        let mut previous = hit(0.);
        let mut start = previous;
        let mut t0 = 0.;
        let append = |out: &mut Vec<Edge>, a: Option<(u32, DVec3)>, b: Option<(u32, DVec3)>| {
            let (Some((i, a)), Some((_, b))) = (a, b) else {
                return;
            };
            if a.distance_squared(b) < 1e-12 {
                return;
            }
            let points = [a.as_vec3(), b.as_vec3()];
            let receiver = ranges.partition_point(|&end| end <= i as usize);
            let mut result = edge(
                projector,
                receiver,
                points,
                PROJECTED_SHADOW,
                points[0],
                0.,
                0,
                [false; 2],
            );
            result.other_object = caster.object;
            out.push(result);
        };
        for i in 1..=samples {
            let t1 = f64::from(i) / f64::from(samples);
            let next = hit(t1);
            if id(next) != id(previous) {
                let (mut lo, mut hi) = (t0, t1);
                let (mut left, mut right) = (previous, next);
                for _ in 0..20 {
                    let mid = (lo + hi) * 0.5;
                    let value = hit(mid);
                    if id(value) == id(previous) {
                        lo = mid;
                        left = value;
                    } else {
                        hi = mid;
                        right = value;
                    }
                }
                append(&mut out, start, left);
                start = right.filter(|v| Some(v.0) == id(next)).or(next);
            }
            previous = next;
            t0 = t1;
        }
        append(&mut out, start, previous);
    }
    out
}

//! Feature edges and quantitative invisibility, following Blender's
//! FEdgeXDetector and ViewMapBuilder. Distances are in world units; projected
//! positions are image-edge coordinates, top-left first.
use super::line_art::{Light, ViewOptions, project_shadows};
use crate::{
    dom::geom::bvh::{TriBvh, intersecting_pairs, tri_tri_intersection},
    preview_raster::{Camera, Projection},
};
use glam::{DMat4, DVec2, DVec3, Mat4, Vec3};
use std::collections::{BTreeMap, HashMap};

pub(super) const SILHOUETTE: u16 = 1;
pub(super) const BORDER: u16 = 2;
pub(super) const CREASE: u16 = 4;
pub(super) const RIDGE: u16 = 8;
pub(super) const SUGGESTIVE: u16 = 32;
pub(super) const MATERIAL: u16 = 64;
pub(super) const CONTOUR: u16 = 128;
pub(super) const EXTERNAL: u16 = 256;
pub(super) const MARK: u16 = 512;
pub(super) const INTERSECTION: u16 = 1024;
pub(super) const LOOSE: u16 = 2048;
pub(super) const PROJECTED_SPLITS: u16 = 4096;
pub(super) const LIGHT_CONTOUR: u16 = 8192;
pub(super) const PROJECTED_SHADOW: u16 = 16384;

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Point {
    pub world: Vec3,
    pub image: DVec2,
    pub depth: f32,
    pub crease: f32,
    pub curvature: f32,
    pub material: u64,
    pub vertex: Option<(usize, u32)>,
}
impl Point {
    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            // Keep constant coordinates exact so rays on a projected edge do not
            // alternate between the inside and outside of an occluding triangle.
            world: self.world + (other.world - self.world) * t,
            image: self.image + (other.image - self.image) * f64::from(t),
            depth: self.depth + (other.depth - self.depth) * t,
            crease: self.crease + (other.crease - self.crease) * t,
            curvature: self.curvature + (other.curvature - self.curvature) * t,
            material: if t < 0.5 {
                self.material
            } else {
                other.material
            },
            vertex: if t < 0.5 { self.vertex } else { other.vertex },
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Edge {
    pub points: [Point; 2],
    pub object: usize,
    pub other_object: usize,
    pub nature: u16,
    pub face_marks: [bool; 2],
    pub qi: u32,
    pub occlusion_mask: u8,
    pub intersection_mask: u8,
    pub shadowed: Option<bool>,
    pub shadow_selected: bool,
    pub light_facing: Option<bool>,
    pub backdrop: Option<usize>,
    /// Facing polygon lies to the left (positive perpendicular) in image coordinates.
    pub front_left: bool,
}

pub(super) struct Face {
    pub vertices: Vec<u32>,
    pub normals: Option<[Vec3; 3]>,
    pub smooth: bool,
    pub marked: bool,
    pub material: u64,
}

pub(super) struct Surface {
    pub name: String,
    pub source: u64,
    pub points: Vec<Vec3>,
    pub triangles: Vec<[u32; 3]>,
    pub triangle_materials: Vec<(u8, u8)>,
    pub faces: Vec<Face>,
    pub marked_edges: Vec<[u32; 2]>,
    pub sharp_edges: Vec<[u32; 2]>,
    pub loose_edges: Vec<[u32; 2]>,
}

#[derive(Clone, Copy)]
pub(super) struct Options {
    pub crease: f32,
    pub smooth: bool,
    pub cull: bool,
    pub extra: u16,
    pub sphere_radius: f32,
    pub derivative_epsilon: f32,
    pub lineart: bool,
}

pub(super) struct Projector {
    camera: Camera,
    view: DMat4,
    half: DVec2,
    scale: DVec2,
    forward: Vec3,
    perspective: bool,
}
impl Projector {
    pub fn new(camera: Camera, size: [u32; 2]) -> Self {
        let half = DVec2::new(f64::from(size[0]), f64::from(size[1])) * 0.5;
        let extent = match camera.projection {
            Projection::Perspective { vertical_fov } => (vertical_fov * 0.5).tan(),
            Projection::Orthographic { height } => height * 0.5,
        };
        Self {
            camera,
            half,
            view: Mat4::look_at_rh(camera.eye, camera.target, camera.up).as_dmat4(),
            scale: (glam::Vec2::new((half.y / half.x) as f32 / camera.pixel_aspect, 1.) / extent)
                .as_dvec2(),
            forward: (camera.target - camera.eye).normalize(),
            perspective: matches!(camera.projection, Projection::Perspective { .. }),
        }
    }
    /// XY in normalized camera coordinates, with the depth that the
    /// shadow projection uses to resolve competing receivers.
    pub(super) fn shadow_projection(&self, world: DVec3) -> DVec3 {
        let pos = self.view.transform_point3(world);
        let shift = self.camera.shift.as_dvec2() * 2.;
        match self.camera.projection {
            Projection::Perspective { .. } => {
                (pos.truncate() * self.scale / -pos.z - shift).extend(-pos.z)
            }
            Projection::Orthographic { height } => {
                let far = f64::from(self.camera.far);
                let near = f64::from(self.camera.near);
                let z_scale = -2. / (far - near);
                let z_offset = z_scale * self.view.w_axis.z - (far + near) / (far - near);
                let depth = self.view.transpose().z_axis.truncate().dot(world) * z_scale + z_offset;
                let y = 2. / f64::from(height);
                let x = y * (self.half.y / self.half.x) / f64::from(self.camera.pixel_aspect);
                (pos.truncate() * DVec2::new(x, y) - shift).extend(depth)
            }
        }
    }

    pub(super) fn is_perspective(&self) -> bool {
        self.perspective
    }

    pub(super) fn offset_toward_camera(&self, point: Point, delta: f32) -> Vec3 {
        let distance = if self.perspective {
            self.camera.eye.distance(point.world)
        } else {
            self.point(point.world).depth
        };
        point.world + self.toward(point.world) * delta.min(distance - self.camera.near)
    }

    pub(super) fn toward(&self, p: Vec3) -> Vec3 {
        if self.perspective {
            (self.camera.eye - p).normalize_or_zero()
        } else {
            -self.forward
        }
    }
    fn point(&self, world: Vec3) -> Point {
        let p = self.view.transform_point3(world.as_dvec3());
        let depth = -p.z;
        let ndc = p.truncate() * self.scale / if self.perspective { depth } else { 1. }
            - self.camera.shift.as_dvec2() * 2.;
        Point {
            world,
            image: (DVec2::ONE + DVec2::new(ndc.x, -ndc.y)) * self.half,
            depth: depth as f32,
            ..Point::default()
        }
    }
    fn slice(&self, points: [Point; 2], t: f32) -> Point {
        if !self.perspective {
            return points[0].lerp(points[1], t);
        }
        let [a, b] = points;
        let depth = (b.depth + (a.depth - b.depth) * t).max(f32::MIN_POSITIVE);
        let mut p = a.lerp(b, a.depth * t / depth);
        p.image = a.image + (b.image - a.image) * f64::from(t);
        p
    }
    fn clip(&self, edge: &mut Edge, screen: bool, margin: f64) -> bool {
        let [a, b] = edge.points;
        let (mut start, mut end) = (0f32, 1f32);
        if !halfspace(
            a.depth - self.camera.near,
            b.depth - self.camera.near,
            &mut start,
            &mut end,
        ) || !halfspace(
            self.camera.far - a.depth,
            self.camera.far - b.depth,
            &mut start,
            &mut end,
        ) {
            return false;
        }
        edge.points = [start, end].map(|t| {
            let p = a.lerp(b, t);
            Point {
                crease: p.crease,
                curvature: p.curvature,
                material: p.material,
                vertex: p.vertex,
                ..self.point(p.world)
            }
        });
        if !screen {
            return edge.points.iter().all(|p| p.image.is_finite());
        }
        let [a, b] = edge.points;
        let (mut start, mut end) = (0f32, 1f32);
        for axis in 0..2 {
            // Retain a small off-screen margin for caps and screen-space modifiers.
            let limit = self.half[axis] * 2. + margin;
            if !halfspace(
                (a.image[axis] + margin) as f32,
                (b.image[axis] + margin) as f32,
                &mut start,
                &mut end,
            ) || !halfspace(
                (limit - a.image[axis]) as f32,
                (limit - b.image[axis]) as f32,
                &mut start,
                &mut end,
            ) {
                return false;
            }
        }
        edge.points = [start, end].map(|t| self.slice([a, b], t));
        edge.points.iter().all(|p| p.image.is_finite())
    }
    fn qi(&self, p: Point, tree: &TriBvh, materials: &[(u8, u8)], sharp: Option<&Edge>) -> (u32, u8) {
        let backward = -self.toward(p.world);
        let world = p.world.as_dvec3();
        let dir = backward.as_dvec3();
        let distance = if self.perspective {
            self.camera.eye.distance(p.world)
        } else {
            p.depth
        };
        // Exclude incident faces, and ignore crossings in front of the near clip.
        let epsilon = 5e-6 * (1. + p.world.abs().max_element()) as f64;
        let clip = if self.perspective {
            f64::from(self.camera.near) * (distance / p.depth) as f64
        } else {
            f64::from(self.camera.near)
        };
        let origin = world - (f64::from(distance) - clip).max(0.) * dir;
        let mut previous = f64::NEG_INFINITY;
        let mut level = 0u32;
        let mut mask = 0;
        for hit in tree.raycast_all(
            origin.to_array(),
            dir.to_array(),
            (f64::from(distance) - clip - epsilon).max(0.),
        ) {
            if let Some(edge) = sharp {
                let a = edge.points[0].world.as_dvec3();
                let tangent = (edge.points[1].world.as_dvec3() - a).normalize_or_zero();
                let normal = DVec3::from_array(hit.normal);
                if normal.dot(dir).abs() <= 0.0001 || (normal.dot(tangent).abs() <= 1e-6
                    && normal.dot(DVec3::from_array(hit.point) - a).abs() <= epsilon) {
                    continue;
                }
                level += 1;
                continue;
            }
            let (increment, bits) = materials
                .get(hit.triangle as usize)
                .copied()
                .unwrap_or((1, 0));
            if hit.t - previous > epsilon {
                level = level.saturating_add(u32::from(increment));
            }
            mask |= bits;
            previous = hit.t;
        }
        (level, mask)
    }
}

fn halfspace(a: f32, b: f32, start: &mut f32, end: &mut f32) -> bool {
    if a < 0. && b < 0. {
        return false;
    }
    if a < 0. {
        *start = start.max(a / (a - b));
    }
    if b < 0. {
        *end = end.min(a / (a - b));
    }
    *start <= *end
}
fn id(a: u32, b: u32) -> (u32, u32) {
    (a.min(b), a.max(b))
}

fn normals(s: &Surface) -> (Vec<Vec3>, Vec<Vec3>) {
    let mut vertex = vec![Vec3::ZERO; s.points.len()];
    let mut face = Vec::with_capacity(s.faces.len());
    for f in &s.faces {
        let mut area = Vec3::ZERO;
        for (&a, &b) in f.vertices.iter().zip(f.vertices.iter().cycle().skip(1)) {
            area += s.points[a as usize].cross(s.points[b as usize]);
        }
        let normal = area.normalize_or_zero();
        for (i, &v) in f.vertices.iter().enumerate() {
            let a = s.points[f.vertices[(i + f.vertices.len() - 1) % f.vertices.len()] as usize]
                - s.points[v as usize];
            let b =
                s.points[f.vertices[(i + 1) % f.vertices.len()] as usize] - s.points[v as usize];
            vertex[v as usize] += normal
                * a.normalize_or_zero()
                    .dot(b.normalize_or_zero())
                    .clamp(-1., 1.)
                    .acos();
        }
        face.push(normal);
    }
    for n in &mut vertex {
        *n = n.normalize_or_zero();
    }
    (face, vertex)
}

pub(super) fn edge(
    p: &Projector,
    object: usize,
    world: [Vec3; 2],
    nature: u16,
    front: Vec3,
    crease: f32,
    material: u64,
    marks: [bool; 2],
) -> Edge {
    let points = world.map(|w| Point {
        crease,
        material,
        ..p.point(w)
    });
    let front_left =
        (points[1].image - points[0].image).perp_dot(p.point(front).image - points[0].image) > 0.;
    Edge {
        points,
        object,
        other_object: object,
        nature,
        face_marks: marks,
        qi: 0,
        occlusion_mask: 0,
        intersection_mask: 0,
        light_facing: None,
        shadowed: None,
        shadow_selected: true,
        backdrop: None,
        front_left,
    }
}

fn features(
    s: &Surface,
    object: usize,
    p: &Projector,
    opts: Options,
    light: Option<Light>,
    line_flags: i64,
    out: &mut Vec<Edge>,
) {
    let (n, vn) = normals(s);
    let corner_normal = |face: usize, vertex: usize| {
        let f = &s.faces[face];
        if opts.smooth && f.smooth {
            if let Some(corners) = f.normals
                && let Some(corner) = f.vertices.iter().position(|&v| v as usize == vertex)
            {
                return corners[corner];
            }
            return vn[vertex];
        }
        n[face]
    };
    let mut adjacent = BTreeMap::<_, ([Option<usize>; 2], usize, bool)>::new();
    let mut centroids = Vec::with_capacity(s.faces.len());
    for (i, f) in s.faces.iter().enumerate() {
        let c = f
            .vertices
            .iter()
            .map(|&v| s.points[v as usize])
            .sum::<Vec3>()
            / f.vertices.len() as f32;
        centroids.push(c);
        for (&a, &b) in f.vertices.iter().zip(f.vertices.iter().cycle().skip(1)) {
            let order = adjacent.len();
            let entry = &mut adjacent
                .entry(id(a, b))
                .or_insert(([None; 2], order, a > b))
                .0;
            let slot = usize::from(a > b);
            if entry[slot].is_none() {
                entry[slot] = Some(i);
            } else if entry[1 - slot].is_none() {
                entry[1 - slot] = Some(i);
            }
        }
    }
    let marked = s
        .marked_edges
        .iter()
        .map(|[a, b]| id(*a, *b))
        .collect::<std::collections::HashSet<_>>();
    let sharp = s
        .sharp_edges
        .iter()
        .map(|[a, b]| id(*a, *b))
        .collect::<std::collections::HashSet<_>>();
    if opts.extra & LOOSE != 0 {
        for [a, b] in &s.loose_edges {
            if let (Some(&wa), Some(&wb)) = (s.points.get(*a as usize), s.points.get(*b as usize)) {
                let mut e = edge(p, object, [wa, wb], LOOSE, wa, 0., 0, [false; 2]);
                e.points[0].vertex = Some((object, *a));
                e.points[1].vertex = Some((object, *b));
                out.push(e);
            }
        }
    }
    let mut curvature = None;
    if opts.extra & (RIDGE | SUGGESTIVE) != 0 {
        curvature = Some(super::freestyle_curvature::estimate(
            &s.points,
            &vn,
            adjacent.keys().copied(),
            p,
            opts.sphere_radius,
        ));
    }
    if opts.lineart {
        // Blender emits a paired triangle edge at the second triangle corner
        // that references it. This order also sets the seed of a closed stroke.
        for (i, &[a,b,c]) in s.triangles.iter().enumerate() {
            for (j, (a,b)) in [(a,b),(b,c),(c,a)].into_iter().enumerate() {
                if let Some((_,order,_)) = adjacent.get_mut(&id(a,b)) {
                    *order = i * 3 + j;
                }
            }
        }
    }
    let mut ordered = adjacent.into_iter().collect::<Vec<_>>();
    ordered.sort_unstable_by_key(|(_, (_, order, _))| *order);
    for ((a, b), (mut faces, _, reverse)) in ordered {
        let (mut a, mut b) = (a as usize, b as usize);
        if !opts.lineart && reverse {
            std::mem::swap(&mut a, &mut b);
            faces.swap(0, 1);
        }
        let mut w = [s.points[a], s.points[b]];
        let sharp_edge = sharp.contains(&id(a as u32, b as u32));
        let anchor = faces.iter().flatten().copied().next().unwrap();
        let (mut nature, mut crease, mut front, mut material) =
            (0, 0., centroids[anchor], s.faces[anchor].material);
        let facing = p.toward(w[0]);
        let light_dir = light.map(|l| l.toward(w[0].as_dvec3()).as_vec3());
        let mut light_facing = light_dir.map(|l| n[anchor].dot(l) > 0.);
        if let [Some(i), Some(j)] = faces {
            let n0 = corner_normal(i, a);
            let n1 = corner_normal(j, a);
            let f0 = n[i].dot(facing) > 0.;
            let f1 = n[j].dot(facing) > 0.;
            if !f0 && f1 {
                front = centroids[j];
                material = s.faces[j].material;
            }
            if f0 != f1 && (opts.lineart || n0.distance_squared(n1) > 1e-12) {
                nature |= SILHOUETTE | CONTOUR;
                // WXEdge follows the incident front face around a silhouette.
                if !opts.lineart && !f0 {
                    w.swap(0, 1);
                    faces.swap(0, 1);
                    std::mem::swap(&mut a, &mut b);
                }
            }
            let dot = n0.dot(n1).clamp(-1., 1.);
            if (dot <= (std::f32::consts::PI - opts.crease).cos()
                && (!opts.lineart
                    || line_flags & (1 << 15) != 0
                    || !(s.faces[i].smooth && s.faces[j].smooth)))
                || (opts.lineart && sharp_edge && line_flags & (1 << 16) != 0)
            {
                nature |= CREASE;
                crease = std::f32::consts::PI - dot.acos();
            }
            if let Some(l) = light_dir {
                let lit0 = n[i].dot(l) > 0.;
                let lit1 = n[j].dot(l) > 0.;
                if lit0 != lit1 {
                    nature |= LIGHT_CONTOUR;
                }
                light_facing = Some((lit0 && f0) || (lit1 && f1));
            }
            if s.faces[i].material != s.faces[j].material && opts.extra & MATERIAL != 0 {
                nature |= MATERIAL;
            }
        } else {
            nature |= BORDER | CONTOUR;
            if light_facing == Some(true) {
                nature |= LIGHT_CONTOUR;
            }
        }
        if marked.contains(&id(a as u32, b as u32)) {
            nature |= MARK;
        }
        if nature != 0 {
            let mut result = edge(
                p,
                object,
                w,
                nature,
                front,
                crease,
                material,
                faces.map(|i| i.is_some_and(|j| s.faces[j].marked)),
            );
            result.light_facing = light_facing;
            for (pt, i) in result.points.iter_mut().zip([a, b]) {
                pt.vertex = Some((object, i as u32));
                if let Some(c) = &curvature {
                    pt.curvature = c[i].radial;
                }
            }
            out.push(result);
        }
    }
    if opts.smooth || curvature.is_some() {
        for (i, f) in s.faces.iter().enumerate() {
            if !f.smooth && curvature.is_none() {
                continue;
            }
            // Silhouette and curvature fields are linearly interpolated on a face.
            // Quads are split by the same two triangles used to build the local field.
            for corners in f.vertices[1..].windows(2) {
                let vertices = [f.vertices[0], corners[0], corners[1]].map(|k| k as usize);
                let xyz = vertices.map(|k| s.points[k]);
                if opts.smooth && f.smooth {
                    let d = vertices.map(|k| corner_normal(i, k).dot(p.toward(s.points[k])));
                    if let Some(world) = isoline(xyz, d) {
                        let front = xyz[d
                            .iter()
                            .enumerate()
                            .max_by(|a, b| a.1.total_cmp(b.1))
                            .unwrap()
                            .0];
                        out.push(edge(
                            p,
                            object,
                            world,
                            SILHOUETTE | CONTOUR,
                            front,
                            0.,
                            f.material,
                            [f.marked; 2],
                        ));
                    }
                }
                if let Some(c) = &curvature {
                    if opts.extra & SUGGESTIVE != 0
                        && vertices
                            .iter()
                            .any(|&v| c[v].radial_derivative > opts.derivative_epsilon)
                    {
                        if let Some(world) = isoline(xyz, vertices.map(|v| c[v].radial)) {
                            out.push(edge(
                                p,
                                object,
                                world,
                                SUGGESTIVE,
                                centroids[i],
                                0.,
                                f.material,
                                [f.marked; 2],
                            ));
                        }
                    }
                    if opts.extra & RIDGE != 0 {
                        let anchor = c[vertices[0]].axis;
                        let fields =
                            vertices.map(|v| c[v].derivative * c[v].axis.dot(anchor).signum());
                        if vertices.iter().any(|&v| c[v].convex)
                            && let Some(world) = isoline(xyz, fields)
                        {
                            out.push(edge(
                                p,
                                object,
                                world,
                                RIDGE,
                                centroids[i],
                                0.,
                                f.material,
                                [f.marked; 2],
                            ));
                        }
                    }
                }
            }
        }
    }
}

fn isoline(xyz: [Vec3; 3], field: [f32; 3]) -> Option<[Vec3; 2]> {
    let mut points = [Vec3::ZERO; 2];
    let mut count = 0;
    for i in 0..3 {
        let j = (i + 1) % 3;
        if (field[i] > 0.) != (field[j] > 0.) {
            let p = xyz[i].lerp(xyz[j], field[i] / (field[i] - field[j]));
            if count == 1 && points[0].distance_squared(p) < 1e-16 {
                return None;
            }
            points[count] = p;
            count += 1;
        }
    }
    (count == 2).then_some(points)
}

/// Freestyle's sweep separates feature edges at screen-space crossings even when
/// their world-space depths are different and their visibility stays unchanged.
fn split_projected(edges: Vec<Edge>, p: &Projector) -> Vec<Edge> {
    let mut entries = edges
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let [a, b] = e.points.map(|p| p.image);
            (i, a.min(b), a.max(b))
        })
        .collect::<Vec<_>>();
    entries.sort_by(|a, b| a.1.x.total_cmp(&b.1.x));
    let mut active = Vec::<(usize, DVec2, DVec2)>::new();
    let mut cuts = vec![Vec::<f32>::new(); edges.len()];
    for (i, lo, hi) in entries {
        active.retain(|&(_, _, b)| b.x >= lo.x);
        let [a, b] = edges[i].points.map(|p| p.image);
        let d = b - a;
        for &(j, l, r) in &active {
            if r.y < lo.y || hi.y < l.y {
                continue;
            }
            let [c, f] = edges[j].points.map(|p| p.image);
            let e = f - c;
            let denom = d.perp_dot(e);
            if denom.abs() < 1e-5 {
                continue;
            }
            let t = (c - a).perp_dot(e) / denom;
            let u = (c - a).perp_dot(d) / denom;
            let within = |t| (-1e-5..=1.00001).contains(&t);
            let inside = |t| (1e-5..0.99999).contains(&t);
            if within(u) && inside(t) {
                cuts[i].push(t as f32);
            }
            if within(t) && inside(u) {
                cuts[j].push(u as f32);
            }
        }
        active.push((i, lo, hi));
    }
    let mut out = Vec::with_capacity(edges.len());
    for (edge, mut cut) in edges.into_iter().zip(cuts) {
        if cut.is_empty() {
            out.push(edge);
            continue;
        }
        cut.sort_unstable_by(f32::total_cmp);
        cut.dedup_by(|a, b| (*a - *b).abs() < 1e-5);
        let mut start = edge.points[0];
        for t in cut {
            let end = p.slice(edge.points, t);
            out.push(Edge {
                points: [start, end],
                ..edge
            });
            start = end;
        }
        out.push(Edge {
            points: [start, edge.points[1]],
            ..edge
        });
    }
    out
}

pub(super) fn build(
    surfaces: &[Surface],
    p: &Projector,
    opts: Options,
    lineart: Option<&ViewOptions<'_>>,
) -> Vec<Edge> {
    let object_options = |i: usize| {
        lineart
            .and_then(|l| l.settings.get(&surfaces[i].source))
            .copied()
            .unwrap_or_default()
    };
    let mut xyz = Vec::new();
    let mut tris = Vec::new();
    let mut ranges = Vec::with_capacity(surfaces.len());
    let mut raw = Vec::new();
    let mut materials = Vec::new();
    for (i, s) in surfaces.iter().enumerate() {
        let base = xyz.len() as u32;
        xyz.extend(s.points.iter().map(|p| p.as_dvec3().to_array()));
        tris.extend(s.triangles.iter().map(|t| t.map(|v| v + base)));
        ranges.push(tris.len());
        let config = object_options(i);
        if lineart.is_some() {
            materials.extend(s.triangle_materials.iter().map(|&(opacity, mask)| {
                if config.occludes() {
                    (opacity, mask)
                } else {
                    (0, 0)
                }
            }));
        }
        if config.features() {
            features(
                s,
                i,
                p,
                opts,
                lineart.and_then(|l| l.light),
                lineart.map_or(0, |l| l.flags),
                &mut raw,
            );
        }
    }
    let tree = TriBvh::build(&xyz, &tris);
    if opts.extra & INTERSECTION != 0 {
        for (a, b) in intersecting_pairs(&tree, &tree, 1_000_000) {
            if a >= b {
                continue;
            }
            let object = ranges.partition_point(|&end| end <= a as usize);
            let other = ranges.partition_point(|&end| end <= b as usize);
            if object == other
                || !object_options(object).intersects()
                || !object_options(other).intersects()
            {
                continue;
            }
            let (Some(a), Some(b)) = (tree.triangle(a), tree.triangle(b)) else {
                continue;
            };
            if let Some(points) = tri_tri_intersection(a, b) {
                let world = points.map(|p| Vec3::new(p[0] as f32, p[1] as f32, p[2] as f32));
                let mut e = edge(p, object, world, INTERSECTION, world[0], 0., 0, [false; 2]);
                e.other_object = other;
                e.intersection_mask =
                    object_options(object).intersection | object_options(other).intersection;
                raw.push(e);
            }
        }
    }
    if let Some(line) = lineart
        && let Some(light) = line.light
        && line.shadows
    {
        let shadow = project_shadows(light, &raw, p, &tree, &ranges);
        raw.extend(shadow);
    }
    if let Some(line) = lineart {
        // Blender's light camera creates a separate edge, even at the same
        // position as a contour in the view camera.
        let feature_count = raw.len();
        for i in 0..feature_count {
            if raw[i].nature & LIGHT_CONTOUR == 0 {
                continue;
            }
            let mut light = raw[i];
            raw[i].nature &= !LIGHT_CONTOUR;
            if line.light_contours {
                light.nature = LIGHT_CONTOUR;
                raw.push(light);
            }
        }
        raw.retain(|e| e.nature != 0);
    }
    let mut out = Vec::new();
    raw.retain_mut(|edge| p.clip(edge, opts.cull, if opts.lineart { 0. } else { 32. }));
    if !opts.lineart || opts.extra & PROJECTED_SPLITS != 0 {
        raw = split_projected(raw, p);
    }
    for e in raw {
        let length = e.points[0].image.distance(e.points[1].image);
        if !length.is_finite() || length < 1e-4 {
            continue;
        }
        let backdrop_edge = lineart
            .filter(|l| l.shadow_selection == 3 && e.nature & (CONTOUR | LOOSE) != 0)
            .map(|_| e.points.map(|pt| p.shadow_projection(pt.world.as_dvec3())));
        let mut receivers = HashMap::new();
        let mut classify = |t| {
            let point = p.slice(e.points, t);
            let sharp_freestyle = !opts.lineart && e.points.iter().all(|point| point.vertex.is_some());
            let (qi, mask) = p.qi(point, &tree, &materials, sharp_freestyle.then_some(&e));
            let mut nature = e.nature;
            let mut backdrop = None;
            if ((!opts.lineart && opts.extra & (CONTOUR | EXTERNAL) != 0)
                || lineart.is_some_and(|l| l.classify_backdrop))
                && e.nature & CONTOUR != 0
            {
                let tangent = (e.points[1].world - e.points[0].world).normalize_or_zero();
                let direction = -p.toward(point.world);
                let side = direction.cross(tangent).normalize_or_zero();
                let epsilon = 2e-5 * (1. + point.world.abs().max_element());
                let origin = point.world
                    + direction * epsilon
                    + if e.front_left {
                        -side * epsilon
                    } else {
                        side * epsilon
                    };
                let behind = tree.raycast(
                    origin.as_dvec3().to_array(),
                    direction.as_dvec3().to_array(),
                    f64::from((p.camera.far - point.depth).max(0.)),
                );
                backdrop =
                    behind.map(|hit| ranges.partition_point(|&end| end <= hit.triangle as usize));
                if !opts.lineart {
                    match backdrop {
                        None => nature |= EXTERNAL,
                        Some(object) if object == e.object => nature &= !CONTOUR,
                        _ => {}
                    }
                }
            }
            let mut shadowed = None;
            let mut shadow_selected = true;
            if let Some(config) = lineart.filter(|l| l.shadow_selection != 0)
                && let Some(light) = config.light
                && e.nature & (PROJECTED_SHADOW | LIGHT_CONTOUR) == 0
            {
                let world = point.world.as_dvec3();
                let shade = e.light_facing == Some(false) || light.blocked(&tree, world);
                shadowed = Some(shade);
                shadow_selected = match config.shadow_selection {
                    1 => !shade,
                    2 => shade,
                    3 => {
                        let enclosed = qi == 0
                            && backdrop_edge.is_some_and(|edge| {
                                light.lit_backdrop(
                                    &tree,
                                    &materials,
                                    world,
                                    -p.toward(point.world).as_dvec3(),
                                    f64::from((p.camera.far - point.depth).max(0.)),
                                    |triangle| {
                                        *receivers.entry(triangle).or_insert_with(|| {
                                            tree.triangle(triangle).is_some_and(|tri| {
                                                super::line_art::shadow_receiver(
                                                    p,
                                                    edge,
                                                    tri.map(DVec3::from_array),
                                                )
                                            })
                                        })
                                    },
                                )
                            });
                        shade == enclosed
                    }
                    _ => true,
                };
            }
            (qi, nature, mask, shadowed, backdrop, shadow_selected)
        };
        // Freestyle tests the center of each sharp ViewEdge after projected intersections.
        // Line Art instead resolves visibility boundaries along the entire segment.
        let samples = if !opts.lineart { 1 } else { (length * 1.5).ceil().clamp(1., 32768.) as usize };
        let mut start = 0.;
        let step = 1. / samples as f32;
        let mut previous = classify(if opts.lineart || !p.perspective { step * 0.5 } else {
            e.points[1].depth / (e.points[0].depth + e.points[1].depth)
        });
        for i in 1..samples {
            let x = (i as f32 + 0.5) * step;
            let next = classify(x);
            if next != previous {
                let (mut a, mut b) = (x - step, x);
                for _ in 0..8 {
                    let mid = (a + b) * 0.5;
                    if classify(mid) == previous {
                        a = mid;
                    } else {
                        b = mid;
                    }
                }
                let end = (a + b) * 0.5;
                out.push(Edge {
                    points: [start, end].map(|t| p.slice(e.points, t)),
                    qi: previous.0,
                    nature: previous.1,
                    occlusion_mask: previous.2,
                    shadowed: previous.3,
                    backdrop: previous.4,
                    shadow_selected: previous.5,
                    ..e
                });
                start = end;
                previous = next;
            }
        }
        out.push(Edge {
            points: [p.slice(e.points, start), e.points[1]],
            qi: previous.0,
            nature: previous.1,
            occlusion_mask: previous.2,
            shadowed: previous.3,
            backdrop: previous.4,
            shadow_selected: previous.5,
            ..e
        });
    }
    out
}

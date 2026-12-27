use super::{Kind, Kw, NativeEngine, Rna, Targets, array, choice, coords, object_world_dmat4, prepare_edit};
use crate::native_script_ops::ops::viewport::Viewport;
use super::snapping::{SnapTrees, snap_triangles};
use ba_core::dom::geom::{RayHit, TriBvh};
use glam::{DMat4, DVec3, Vec2};
use std::sync::Arc;

const VERT: u16 = (1 << 0) | (1 << 2);
const MID: u16 = 1 << 1;
const PERP: u16 = 1 << 3;
const EDGE: u16 = 1 << 4;
const FACE: u16 = 1 << 5;
const VOLUME: u16 = 1 << 6;
const GEOMETRY: u16 = VERT | MID | PERP | EDGE | FACE | VOLUME;
const RADIUS_SQ: f32 = 30. * 30.;

#[derive(Clone, Copy, PartialEq)]
enum Source { Closest, Center, Median, Active }

struct Target {
    verts: Vec<DVec3>,
    normals: Vec<DVec3>,
    points: Vec<usize>,
    edges: Vec<[usize; 2]>,
    faces: Arc<TriBvh>,
    inverse: DMat4,
    orientation: f64,
}

pub(super) struct SnapGeometry {
    view: Viewport,
    elements: u16,
    source: Source,
    pivot: DVec3,
    median: DVec3,
    active: DVec3,
    sources: Vec<DVec3>,
    targets: Vec<Target>,
    explicit: Option<(DVec3, DVec3)>,
    backface: bool,
    peel: bool,
}

fn elements(kwargs: &Kw, defaults: u16) -> u16 {
    let Some(modes) = kwargs.get("snap_elements").and_then(|v| v.as_array()) else { return defaults; };
    modes.iter().filter_map(|v| v.as_str()).fold(0, |bits, s| bits | match s {
        "VERTEX" => VERT, "EDGE" => EDGE, "EDGE_MIDPOINT" => MID, "EDGE_PERPENDICULAR" => PERP,
        "FACE" => FACE, "VOLUME" => VOLUME, _ => 0,
    })
}

impl SnapGeometry {
    pub(super) fn read(e: &NativeEngine, t: &Targets, view: Viewport, kwargs: &Kw, pivot: DVec3, kind: Kind, trees: &mut SnapTrees) -> Rna<Option<Self>> {
        let tool = e.value(t.scene(e)?)?.follow("toolsettings");
        let align = kind == Kind::Translate && super::snap_align_edit(e, t, kwargs)?;
        let explicit = if kwargs.contains_key("snap_point") {
            let normal = if align { DVec3::from(array(kwargs, "snap_normal", [0.; 3])?) } else { DVec3::ZERO };
            Some((DVec3::from(array(kwargs, "snap_point", [0.; 3])?), normal))
        } else { None };
        let flags = tool.map_or((1 << 8) | (1 << 9), |s| s.int("snap_flag"));
        let modes = elements(kwargs, tool.map_or(0, |s| s.int("snap_mode") as u16));
        if explicit.is_none() && (modes & GEOMETRY == 0 || !super::flag(kwargs, "snap")?) { return Ok(None); }
        let policy = ["CLOSEST", "CENTER", "MEDIAN", "ACTIVE"];
        let selected_policy = choice(kwargs, "snap_target", policy.get(tool.map_or(0, |s| s.int("snap_target") as usize)).copied().unwrap_or(policy[0]), &policy)?;
        let source = match selected_policy {
            "CLOSEST" => Source::Closest,
            "CENTER" if kind == Kind::Translate => Source::Center,
            "ACTIVE" => Source::Active,
            _ => Source::Median,
        };
        let active_object = t.active(e);
        let edit = active_object.is_some_and(|h| e.value(h).is_ok_and(|v| v.int("mode") == 1 && v.int("type") == 1));
        let selected = t.selected(e)?;
        let mut sources = Vec::new();
        let mut count = 0;
        let mut sum = DVec3::ZERO;
        let mut center = |p| { sum += p; count += 1; };
        if edit {
            for mesh in prepare_edit(e, t, None)? {
                for (i, p) in mesh.coords.chunks_exact(3).enumerate() {
                    if mesh.hidden[i] != 0 || mesh.selected[i] == 0 { continue; }
                    let p = mesh.world.transform_point3(coords(p));
                    center(p);
                    if source == Source::Closest { sources.push(p); }
                }
            }
        } else {
            for &object in &selected {
                let world = object_world_dmat4(e, object)?;
                let p = world.w_axis.truncate();
                center(p);
                if source != Source::Closest { continue; }
                if let Some(read) = e.object_polygon_columns(object, true, &mut Vec::new(), None)?
                    && let Some(&first) = read.mesh.positions.first()
                {
                    let first = glam::Vec3::from_array(first);
                    let (lo, hi) = read.mesh.positions.iter().skip(1).map(|&p| glam::Vec3::from_array(p))
                        .fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p)));
                    for x in [lo.x, hi.x] { for y in [lo.y, hi.y] { for z in [lo.z, hi.z] {
                        sources.push(world.transform_point3(DVec3::new(x.into(), y.into(), z.into())));
                    } } }
                } else { sources.push(p); }
            }
        }
        let median = if count > 0 { sum / f64::from(count) } else { pivot };
        let active = if edit { super::mesh_space::active_pivot(e, t)?.unwrap_or(median) }
        else { active_object.map(|h| object_world_dmat4(e, h).map(|m| m.w_axis.truncate())).transpose()?.unwrap_or(median) };
        let mut targets = Vec::new();
        if explicit.is_none() && let Some(layer) = view.view_layer() {
            let ([local, local_collections], excluded) = view.view_visibility().unwrap_or_default();
            let policy = |name: &str, default| kwargs.get(name).and_then(|v| v.as_bool()).unwrap_or(default);
            let self_snap = policy("use_snap_self", flags & (1 << 4) == 0);
            let edit_snap = policy("use_snap_edit", flags & (1 << 8) != 0);
            let nonedit_snap = policy("use_snap_nonedit", flags & (1 << 9) != 0);
            let selectable = policy("use_snap_selectable", flags & (1 << 10) != 0);
            let visible_local: Option<std::collections::HashSet<_>> = (local != 0 || local_collections != 0).then(|| {
                e.value(layer).map(|v| v.list("object_bases").filter(|base| {
                    (local == 0 || i64::from(local) & base.int("local_view_bits") != 0)
                        && (local_collections == 0 || i64::from(local_collections) & base.int("local_collections_bits") != 0)
                }).map(|base| base.ptr("object")).collect())
            }).transpose()?;
            let filter = if selectable { "selectable_objects" } else if local_collections != 0 { "depsgraph" } else { "visible_objects" };
            for object in e.apidata_context_objects(layer, filter)? {
                if visible_local.as_ref().is_some_and(|objects| !objects.contains(&object.old())) { continue; }
                let ob = e.value(object)?;
                let ty = ob.int("type") as u32;
                if ob.int("visibility_flag") & 1 != 0 || excluded & 1u32.checked_shl(ty).unwrap_or(0) != 0 { continue; }
                let edited = ob.int("mode") & 1 != 0;
                if !self_snap && Some(object) == active_object || edited && !edit_snap || !edited && !nonedit_snap
                    || !edit && selected.contains(&object) { continue; }
                let world = object_world_dmat4(e, object)?;
                let inverse = world.inverse();
                let local_tree = inverse.is_finite();
                let wants_edges = modes & (EDGE | MID | PERP) != 0;
                let wants_points = modes & VERT != 0;
                let orientation = if local_tree { world.determinant().signum() } else { 1. };
                let inverse = if local_tree { inverse } else { DMat4::IDENTITY };
                if !edited && local_tree && !wants_points && !wants_edges {
                    if let Some(faces) = trees.evaluated(e, object)? {
                        targets.push(Target { verts: Vec::new(), normals: Vec::new(), points: Vec::new(),
                            edges: Vec::new(), faces, inverse, orientation });
                    }
                    continue;
                }
                let mut warnings = Vec::new();
                let read = if wants_edges { e.object_polygon_mesh_in(object, !edited, &mut warnings, None)? }
                    else { e.object_polygon_columns(object, !edited, &mut warnings, None)? };
                let Some(read) = read else { continue; };
                let m = &read.mesh;
                let masks = if edited { e.ptr(object, "data")?.map(|h| e.mesh_edit_selection(h)).transpose()? } else { None };
                let visible = |domain: usize, i| masks.as_ref().is_none_or(|s| {
                    s.hidden[domain].get(i).copied().unwrap_or(0) == 0 && s.flags[domain].get(i).copied().unwrap_or(0) == 0
                });
                let verts: Vec<_> = if wants_points || wants_edges || !local_tree {
                    m.positions.iter().map(|p| world.transform_point3(DVec3::from_array(p.map(f64::from)))).collect()
                } else { Vec::new() };
                let mut points = Vec::new();
                if wants_points { points.extend((0..verts.len()).filter(|&i| visible(0, i))); }
                let mut edges = Vec::new();
                if wants_edges {
                    edges.extend(m.edges.iter().enumerate().filter_map(|(i, &[a, b])| {
                        let [a, b] = [usize::try_from(a).ok()?, usize::try_from(b).ok()?];
                        (a < verts.len() && b < verts.len() && visible(1, i) && visible(0, a) && visible(0, b)).then_some([a, b])
                    }));
                }
                let faces = if local_tree && !edited { trees.for_mesh(object, m)? }
                else {
                    let triangles = snap_triangles(m, |f| visible(2, f), |indices|
                        indices.iter().all(|&i| visible(0, i as usize)))?;
                    Arc::new(if local_tree { TriBvh::build_f32(&m.positions, &triangles) }
                        else { TriBvh::build(&verts.iter().map(|p| p.to_array()).collect::<Vec<_>>(), &triangles) })
                };
                let normals = if align && modes & (VERT | EDGE | PERP | MID) != 0 {
                    let normal_matrix = super::linear(world).inverse().transpose();
                    m.normals.iter().map(|n| (normal_matrix * super::coords(n)).normalize_or_zero()).collect()
                } else { Vec::new() };
                targets.push(Target { verts, normals, points, edges, faces, inverse, orientation });
            }
        }
        Ok(Some(Self { view, elements: modes, source, pivot, median, active, sources, targets, explicit,
            backface: flags & (1 << 6) != 0, peel: flags & (1 << 2) != 0 }))
    }

    pub(super) fn pair(&self, cursor: DVec3) -> Option<(DVec3, DVec3, DVec3)> {
        let (target, normal) = match self.explicit { Some(hit) => hit, None => self.target(cursor)? };
        Some((self.source_point(target), target, normal))
    }

    fn source_point(&self, target: DVec3) -> DVec3 {
        match self.source {
            Source::Closest => self.sources.iter().copied().min_by(|a, b| {
                a.distance_squared(target).total_cmp(&b.distance_squared(target))
            }).unwrap_or(self.median),
            Source::Center => self.pivot,
            Source::Median => self.median,
            Source::Active => self.active,
        }
    }

    fn target(&self, cursor: DVec3) -> Option<(DVec3, DVec3)> {
        let pixel = self.view.project(cursor.as_vec3())?;
        let (a, b) = self.view.clipped_ray(pixel)?;
        let origin = a.as_dvec3();
        let ray = (b - a).as_dvec3();
        let length = ray.length();
        let direction = ray.try_normalize()?;
        let mut surface: Option<(RayHit, DVec3)> = None;
        for object in &self.targets {
            let limit = surface.map_or(length, |(hit, _)| hit.t);
            let local_origin = object.inverse.transform_point3(origin).to_array();
            // Keep the world-space ray parameter under nonuniform object scaling.
            let local_dir = object.inverse.transform_vector3(direction);
            let local_vector = local_dir.to_array();
            let best = if self.elements & VOLUME != 0 {
                let hits = object.faces.raycast_all(local_origin, local_vector, length);
                hits.first().map(|&first| {
                    let second = if self.peel { hits.last() } else { hits.get(1) }.unwrap_or(&first);
                    (first, (first.t + second.t) * 0.5)
                })
            } else {
                object.faces.raycast_where(local_origin, local_vector, limit, |tri| {
                    !self.backface || object.faces.triangle(tri).is_some_and(|[a, b, c]| {
                        let [a, b, c] = [a, b, c].map(DVec3::from_array);
                        object.orientation * (b - a).cross(c - a).dot(local_dir) < 0.
                    })
                }).map(|h| (h, h.t))
            };
            if let Some((mut hit, t)) = best && hit.t < limit {
                hit.point = (origin + direction * hit.t).to_array();
                hit.normal = (object.orientation * object.inverse.transpose().transform_vector3(DVec3::from_array(hit.normal)))
                    .normalize_or_zero().to_array();
                surface = Some((hit, origin + direction * t));
            }
        }
        let front = surface.and_then(|(h, _)| self.view.project_depth(DVec3::from_array(h.point).as_vec3())).map_or(1., |p| p.z + 1e-4);
        let mut best = None;
        let mut distance = RADIUS_SQ;
        let mut consider = |p: DVec3, normal: DVec3| {
            if self.view.clipped(p.as_vec3()) { return; }
            if let Some(screen) = self.view.project_depth(p.as_vec3()) {
                let d = screen.truncate().distance_squared(pixel);
                if screen.z >= -1. && screen.z <= front && d < distance { best = Some((p, normal)); distance = d; }
            }
        };
        let perpendicular = self.source_point(surface.map_or(cursor, |(_, p)| p));
        for object in &self.targets {
            let normal = |i| object.normals.get(i).copied().unwrap_or(DVec3::ZERO);
            for &i in &object.points { consider(object.verts[i], normal(i)); }
            for &[i, j] in &object.edges {
                let [a, b] = [object.verts[i], object.verts[j]];
                let axis = b - a;
                let fraction = |p| if axis.length_squared() > 0. { axis.dot(p - a) / axis.length_squared() } else { 0. };
                let at = |f| normal(i).lerp(normal(j), f).normalize_or_zero();
                if self.elements & MID != 0 { consider((a + b) * 0.5, at(0.5)); }
                if self.elements & PERP != 0 {
                    let f = fraction(perpendicular);
                    if (0. ..=1.).contains(&f) { consider(a + axis * f, at(f)); }
                }
                if self.elements & EDGE != 0 && let Some(p) = screen_edge(self.view, pixel, a, b) {
                    consider(p, at(fraction(p)));
                }
            }
        }
        best.or_else(|| (self.elements & (FACE | VOLUME) != 0).then_some(surface).flatten().map(|(h, p)| (p, DVec3::from_array(h.normal))))
    }
}

fn screen_edge(view: Viewport, pixel: Vec2, a: DVec3, b: DVec3) -> Option<DVec3> {
    let (pa, pb) = (view.project(a.as_vec3())?, view.project(b.as_vec3())?);
    let d = pb - pa;
    let denom = d.length_squared();
    if denom == 0. { return Some(a); }
    let f = f64::from(((pixel - pa).dot(d) / denom).clamp(0., 1.));
    let wa = f64::from(view.clip(a.as_vec3()).w);
    let wb = f64::from(view.clip(b.as_vec3()).w);
    let amount = f * wa / ((1. - f) * wb + f * wa);
    Some(a.lerp(b, amount))
}

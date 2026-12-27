//! Snapping as `transform_snap.cc` applies it to a confirmed (non-modal) transform: value
//! increments and the individual face project and face nearest elements.

use super::*;
use crate::native_script_ops::ops::viewport::Viewport;
use glam::{Vec2, Vec3};
use rayon::prelude::*;
use std::{collections::HashMap, ops::Range, sync::Arc};
use ba_blend::mesh::Mesh;
use ba_core::dom::{apimesh::api_face_triangles, geom::TriBvh};

pub(super) const VERTEX: u16 = 1;
pub(super) const EDGE_MIDPOINT: u16 = 1 << 1;
pub(super) const EDGE_PERPENDICULAR: u16 = 1 << 3;
pub(super) const EDGE: u16 = 1 << 4;
pub(super) const FACE: u16 = 1 << 5;
pub(super) const VOLUME: u16 = 1 << 6;
pub(super) const GRID: u16 = 1 << 7;
pub(super) const INCREMENT: u16 = 1 << 8;
const NEAREST: u16 = 1 << 9;
const PROJECT: u16 = 1 << 10;

pub(super) fn element_bits(value: &Value) -> u16 {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).fold(0, |bits, name| bits | match name {
        "VERTEX" => VERTEX,
        "EDGE" => EDGE,
        "FACE" => FACE,
        "VOLUME" => VOLUME,
        "GRID" => GRID,
        "INCREMENT" => INCREMENT,
        "EDGE_MIDPOINT" => EDGE_MIDPOINT,
        "EDGE_PERPENDICULAR" => EDGE_PERPENDICULAR,
        "FACE_PROJECT" => PROJECT,
        "FACE_NEAREST" => NEAREST,
        "FACE_MIDPOINT" => 1 << 11,
        _ => 0,
    })
}

/// Which `snap_transform_mode_flag` bit a mode obeys.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Motion {
    Translate,
    Rotate,
    Resize,
    /// Edge and vertex slide, which always use the snap elements.
    Slide,
    /// Modes that only ever snap to increments.
    Other,
}

pub(super) struct Snapping {
    pub active: bool,
    pub modes: u16,
}

/// `initSnapping` of an exec call: snapping is on only when `snap` is passed.
pub(super) fn snapping(e: &NativeEngine, t: &Targets, k: &Kw, motion: Motion) -> Rna<Snapping> {
    let space = t.area_space(e).map_or(1, |(kind, _)| kind);
    let scene = e.value(t.scene(e)?)?;
    let settings = scene.follow("toolsettings");
    let field = |name: &str| settings.map_or(0, |s| s.int(name));
    let uses = match motion {
        Motion::Translate => field("snap_transform_mode_flag") & 1 != 0,
        Motion::Rotate => field("snap_transform_mode_flag") & 2 != 0,
        Motion::Resize => field("snap_transform_mode_flag") & 4 != 0,
        Motion::Slide => true,
        Motion::Other => false,
    };
    let mut modes = match space {
        6 => field("snap_uv_mode") as u16,
        16 => field("snap_node_mode") as u16,
        _ => field("snap_mode") as u16,
    };
    if !uses { modes = INCREMENT; }
    if let Some(elements) = k.get("snap_elements") { modes = element_bits(elements); }
    if k.contains_key("use_snap_project") {
        modes = if flag(k, "use_snap_project")? { modes | PROJECT } else { modes & !PROJECT };
    }
    if !matches!(space, 1 | 8) { modes &= !(PROJECT | NEAREST); }
    Ok(Snapping { active: flag(k, "snap")?, modes })
}

/// `transform_snap_increment` of one value in steps of `step`.
pub(super) fn increment(e: &NativeEngine, t: &Targets, k: &Kw, motion: Motion, value: f64, step: f64) -> Rna<f64> {
    let snap = snapping(e, t, k, motion)?;
    let step = step as f32;
    if !snap.active || snap.modes & INCREMENT == 0 || step == 0. { return Ok(value); }
    Ok(f64::from(step * (value as f32 / step).round()))
}

/// `initSnapAngleIncrements`.
pub(super) fn angle_step(e: &NativeEngine, t: &Targets) -> Rna<f64> {
    let field = if t.area_space(e).is_none_or(|(kind, _)| kind == 1) { "snap_angle_increment_3d" } else { "snap_angle_increment_2d" };
    Ok(e.value(t.scene(e)?)?.follow("toolsettings").map_or(5_f64.to_radians(), |s| f64::from(s.float(field))))
}

/// The angle of `value` after increment snapping.
pub(super) fn angle(e: &NativeEngine, t: &Targets, k: &Kw, motion: Motion, value: f64) -> Rna<f64> {
    // The Graph editor's snapping only moves keys to frames.
    if t.area_space(e).is_some_and(|(space, _)| space == 2) { return Ok(value); }
    let step = angle_step(e, t)?;
    increment(e, t, k, motion, value, step)
}

/// `snapFrameTransform` as the time editors apply it to every moved key.
pub(super) struct FrameSnap {
    mode: u16,
    absolute: bool,
    fps: f64,
    markers: Vec<i64>,
}

impl FrameSnap {
    /// `kind` is the editor's space type; the Graph editor snaps only with `snap`, the dope
    /// sheet whenever animation snapping is on.
    pub(super) fn read(e: &NativeEngine, scene: Handle, kind: i64, drivers: bool, snap: bool, elements: Option<u16>) -> Rna<Option<Self>> {
        let value = e.value(scene)?;
        let settings = value.follow("toolsettings");
        let field = |name: &str| settings.map_or(0, |s| s.int(name));
        let flags = field(if drivers { "snap_flag_driver" } else { "snap_flag_anim" });
        let active = match kind {
            2 => snap,
            12 => flags & 1 != 0,
            _ => false,
        };
        if !active { return Ok(None); }
        let mode = elements.unwrap_or_else(|| if drivers { 1 } else { field("snap_anim_mode") as u16 });
        let markers = if mode == 4 {
            e.collection_items(scene, "timeline_markers")?.into_iter()
                .map(|m| e.value(m).map(|m| m.int("frame"))).collect::<Result<_, _>>()?
        } else { Vec::new() };
        let fps = f64::from(value.int("r.frs_sec") as f32 / value.float("r.frs_sec_base"));
        Ok(Some(Self { mode, absolute: flags & (1 << 5) != 0, fps, markers }))
    }

    pub(super) fn apply(&self, initial: f64, value: f64) -> f64 {
        let (initial, value) = (initial as f32, value as f32);
        let delta = value - initial;
        let fps = self.fps as f32;
        f64::from(match self.mode {
            1 if self.absolute => (value + 0.5).floor(),
            1 => initial + (delta + 0.5).floor(),
            2 if self.absolute => (f64::from(value / fps) + 0.5).floor() as f32 * fps,
            2 => initial + (f64::from(delta / fps) + 0.5).floor() as f32 * fps,
            4 => self.markers.iter().map(|&m| m as f32)
                .min_by(|a, b| (a - value).abs().total_cmp(&(b - value).abs()))
                .unwrap_or(value),
            _ => value,
        })
    }
}

/// Evaluated surfaces have the same triangles for individual and mixed snapping.
#[derive(Default)]
pub(super) struct SnapTrees(HashMap<Handle, Arc<TriBvh>>);

impl SnapTrees {
    pub(super) fn evaluated(&mut self, e: &NativeEngine, object: Handle) -> Rna<Option<Arc<TriBvh>>> {
        if let Some(tree) = self.0.get(&object) { return Ok(Some(Arc::clone(tree))); }
        let Some(read) = e.object_polygon_columns(object, true, &mut Vec::new(), None)? else { return Ok(None); };
        Ok(Some(self.for_mesh(object, &read.mesh)?))
    }

    pub(super) fn for_mesh(&mut self, object: Handle, mesh: &Mesh) -> Rna<Arc<TriBvh>> {
        use std::collections::hash_map::Entry;
        match self.0.entry(object) {
            Entry::Occupied(tree) => Ok(Arc::clone(tree.get())),
            Entry::Vacant(slot) => {
                let triangles = snap_triangles(mesh, |_| true, |_| true)?;
                let tree = Arc::new(TriBvh::build_f32(&mesh.positions, &triangles));
                Ok(Arc::clone(slot.insert(tree)))
            }
        }
    }
}

pub(super) fn snap_triangles(
    mesh: &Mesh, face_enabled: impl Fn(usize) -> bool + Sync,
    triangle_enabled: impl Fn([u32; 3]) -> bool + Sync,
) -> Rna<Vec<[u32; 3]>> {
    let faces = mesh.face_offsets.len().saturating_sub(1);
    if faces == 0 { return Ok(Vec::new()); }
    let collect = |range: Range<usize>| -> Rna<Vec<_>> {
        let corners = (mesh.face_offsets[range.end] - mesh.face_offsets[range.start]) as usize;
        let mut triangles = Vec::with_capacity(corners.saturating_sub(2 * range.len()));
        let mut local = Vec::new();
        for face in range {
            if !face_enabled(face) { continue; }
            let start = mesh.face_offsets[face] as usize;
            let end = mesh.face_offsets[face + 1] as usize;
            let corners = &mesh.corner_verts[start..end];
            local.clear();
            if !api_face_triangles(corners.len(), &|i| mesh.positions[corners[i] as usize], &mut local) {
                return Err(ShimError::range("polygon tessellation work limit exceeded"));
            }
            triangles.extend(local.iter().map(|tri| tri.map(|i| corners[i] as u32))
                .filter(|&verts| triangle_enabled(verts)));
        }
        Ok(triangles)
    };
    const CHUNK: usize = 32_768;
    if faces <= CHUNK { return collect(0..faces); }
    let chunks: Vec<_> = (0..faces.div_ceil(CHUNK)).into_par_iter()
        .map(|n| collect(n * CHUNK..((n + 1) * CHUNK).min(faces))).collect::<Rna<_>>()?;
    let mut out = Vec::with_capacity(chunks.iter().map(Vec::len).sum());
    for mut chunk in chunks { out.append(&mut chunk); }
    Ok(out)
}

#[derive(Clone)]
struct Surface {
    tris: Arc<TriBvh>,
    edit: Option<(u64, Arc<[[u32; 3]]>)>,
    matrix: DMat4,
    inverse: DMat4,
}

impl Surface {
    fn length_squared(&self, local: DVec3) -> f64 {
        self.matrix.transform_vector3(local).length_squared()
    }
}

/// The geometry individual snapping projects transformed elements onto.
#[derive(Clone)]
pub(super) struct FaceSnap {
    view: Viewport,
    surfaces: Vec<Surface>,
    project: bool,
    nearest: bool,
    steps: u32,
    keep_same: bool,
    backface: bool,
    pub align: bool,
}

/// `eSnapTargetOP` bits.
const NOT_ACTIVE: u8 = 1;
const NOT_SELECTED: u8 = 2;
const NOT_EDITED: u8 = 4;
const NOT_NONEDITED: u8 = 8;
const ONLY_SELECTABLE: u8 = 16;

fn target_operation(e: &NativeEngine, active: Option<Handle>, k: &Kw, proportional: bool) -> Rna<u8> {
    let (mode, kind) = match active {
        Some(object) => {
            let value = e.value(object)?;
            (value.int("mode"), value.int("type"))
        }
        None => (0, 0),
    };
    let keeps_data = ["cursor_transform", "gpencil_strokes", "translate_origin"].iter().any(|key| k.get(*key) == Some(&Value::Bool(true)));
    let mut op = if mode & 32 != 0 || keeps_data {
        0
    } else if mode & 1 != 0 {
        match kind {
            1 => if proportional { NOT_EDITED } else { 0 },
            25 | 2 | 3 | 22 | 5 => NOT_SELECTED,
            _ => 0,
        }
    } else {
        NOT_SELECTED | NOT_ACTIVE
    };
    for (key, bit, when) in [("use_snap_self", NOT_ACTIVE, false), ("use_snap_edit", NOT_EDITED, false),
        ("use_snap_nonedit", NOT_NONEDITED, false), ("use_snap_selectable", ONLY_SELECTABLE, true)]
    {
        if k.contains_key(key) {
            op = if flag(k, key)? == when { op | bit } else { op & !bit };
        }
    }
    Ok(op)
}

/// Whether an object is transformed along with a selected one (`BA_SNAP_FIX_DEPS_FIASCO`).
fn follows_selection(e: &NativeEngine, object: Handle, selected: &HashSet<Handle>) -> Rna<bool> {
    let mut seen = HashSet::new();
    let mut current = Some(object);
    while let Some(object) = current.filter(|&o| seen.insert(o)) {
        for constraint in e.value(object)?.list("constraints") {
            let target = constraint.follow("data").map_or(0, |data| data.ptr("tar"));
            if target != 0 && selected.iter().any(|h| h.old() == target) { return Ok(true); }
        }
        current = e.ptr(object, "parent")?;
        if current.is_some_and(|parent| selected.contains(&parent)) { return Ok(true); }
    }
    Ok(false)
}

impl FaceSnap {
    /// `None` when no individual snap element is enabled for this call.
    pub(super) fn read(e: &NativeEngine, t: &Targets, k: &Kw, motion: Motion, proportional: bool) -> Rna<Option<Self>> {
        Self::read_cached(e, t, k, motion, proportional, &mut SnapTrees::default())
    }

    pub(super) fn read_cached(e: &NativeEngine, t: &Targets, k: &Kw, motion: Motion, proportional: bool, trees: &mut SnapTrees) -> Rna<Option<Self>> {
        let Some((1, space)) = t.area_space(e) else { return Ok(None); };
        let snap = snapping(e, t, k, motion)?;
        if !snap.active || snap.modes & (PROJECT | NEAREST) == 0 { return Ok(None); }
        let Ok(view) = Viewport::from_context(e, t) else { return Ok(None); };
        let settings = e.value(t.scene(e)?)?.follow("toolsettings");
        let flags = settings.map_or(0, |s| s.int("snap_flag"));
        let align = if k.contains_key("snap_align") { flag(k, "snap_align")? } else { flags & 2 != 0 };
        let shading = e.value(space)?;
        let backface = flags & (1 << 6) != 0
            || shading.int("shading.type") == 3 && shading.int("shading.flag") & (1 << 10) != 0;
        let mut out = Self {
            view,
            surfaces: Vec::new(),
            project: snap.modes & PROJECT != 0,
            nearest: snap.modes & NEAREST != 0,
            steps: settings.map_or(1, |s| s.int("snap_face_nearest_steps").max(1) as u32),
            keep_same: flags & (1 << 7) != 0,
            backface,
            align,
        };
        out.collect(e, t, k, proportional, trees)?;
        Ok(Some(out))
    }

    fn collect(&mut self, e: &NativeEngine, t: &Targets, k: &Kw, proportional: bool, trees: &mut SnapTrees) -> Rna<()> {
        let Some(layer) = self.view.view_layer() else { return Ok(()); };
        let active = t.active(e);
        let active_mode = active.map_or(Ok(0), |o| e.value(o).map(|v| v.int("mode")))?;
        let edit_mesh = active_mode & 1 != 0 && active.is_some_and(|o| e.value(o).is_ok_and(|v| v.int("type") == 1));
        let op = target_operation(e, active, k, proportional)?;
        let mut moving: HashSet<Handle> = t.selected(e)?.into_iter().collect();
        if proportional && active_mode == 0 {
            moving.extend(super::proportional_objects(e, t, &moving, false)?);
        }
        let ([local, local_collections], excluded) = self.view.view_visibility().unwrap_or_default();
        let mut bases = Vec::new();
        for base in e.value(layer)?.list("object_bases") {
            let flags = base.int("flag");
            let Some(object) = base.follow("object") else { continue; };
            let kind = 1u32.checked_shl(object.int("type") as u32).unwrap_or(0);
            if flags & 2 == 0 || excluded & kind != 0
                || local != 0 && base.int("local_view_bits") as u16 & local == 0
                || if local_collections != 0 { base.int("local_collections_bits") as u16 & local_collections == 0 } else { flags & (1 << 4) == 0 }
            { continue; }
            bases.push((base.ptr("object"), flags));
        }
        let mut handles: std::collections::HashMap<u64, Handle> = std::collections::HashMap::new();
        for object in e.apidata_context_objects(layer, "visible_objects")? {
            handles.insert(object.old(), object);
        }
        for (old, flags) in bases {
            let Some(&object) = handles.get(&old) else { continue; };
            let value = e.value(object)?;
            let is_active = Some(object) == active;
            let is_selected = flags & 1 != 0;
            let edited = value.int("mode") == 1;
            if op != 0 {
                if active_mode == 0 {
                    if moving.contains(&object) || follows_selection(e, object, &moving)? { continue; }
                    if op & NOT_SELECTED != 0 && is_selected { continue; }
                } else if op & NOT_ACTIVE != 0 && is_active
                    || op & NOT_EDITED != 0 && edited && !is_active
                    || op & NOT_NONEDITED != 0 && !edited
                {
                    continue;
                }
                if op & ONLY_SELECTABLE != 0 && flags & 4 == 0 { continue; }
            }
            if value.int("visibility_flag") & (1 << 14) != 0 { continue; }
            let world = object_world_dmat4(e, object)?;
            if value.int("transflag") & (1 << 8) != 0
                && let Some(collection) = e.ptr(object, "instance_collection")?
            {
                let offset = DVec3::from_array(e.value(collection)?.floats::<3>("instance_offset").map(f64::from));
                let base = world * DMat4::from_translation(-offset);
                for member in e.collection_items(collection, "all_objects")? {
                    if e.value(member)?.int("visibility_flag") & (1 | 1 << 14) != 0 { continue; }
                    self.add_surface(e, member, base * object_world_dmat4(e, member)?, false, false, trees)?;
                }
            }
            self.add_surface(e, object, world, edited && edit_mesh, proportional, trees)?;
        }
        Ok(())
    }

    /// Edited surfaces are filtered separately: individual snapping excludes the
    /// entire polygon when any of its vertices is selected.
    fn add_surface(&mut self, e: &NativeEngine, object: Handle, matrix: DMat4, edit: bool, proportional: bool, trees: &mut SnapTrees) -> Rna<()> {
        if !matches!(e.value(object)?.int("type"), 1..=5) { return Ok(()); }
        let inverse = matrix.inverse();
        if !inverse.is_finite() { return Ok(()); }
        let (tris, edit) = if edit {
            let Some(data) = e.ptr(object, "data")? else { return Ok(()); };
            let s = e.mesh_edit_selection(data)?;
            let mesh = e.mesh_read(data)?;
            let triangles = snap_triangles(&mesh, |face| {
                s.hidden[2][face] == 0 && s.flags[2][face] == 0
                    && mesh.corner_verts[mesh.face_offsets[face] as usize..mesh.face_offsets[face + 1] as usize]
                        .iter().all(|&v| s.flags[0][v as usize] == 0)
            }, |_| true)?;
            let tris = Arc::new(TriBvh::build_f32(&mesh.positions, &triangles));
            (tris, proportional.then(|| (object.old(), Arc::from(triangles))))
        } else {
            let Some(tris) = trees.evaluated(e, object)? else { return Ok(()); };
            (tris, None)
        };
        if !tris.is_empty() { self.surfaces.push(Surface { tris, edit, matrix, inverse }); }
        Ok(())
    }

    pub(super) fn tracks_edit_positions(&self) -> bool {
        self.surfaces.iter().any(|surface| surface.edit.is_some())
    }

    /// The edit-mesh snap cache is first populated after applying the proportional transform.
    pub(super) fn update_edit_positions(&mut self, object: u64, coords: &[f32], updates: &[(usize, [f32; 3])]) {
        let Some(surface) = self.surfaces.iter_mut().find(|s| s.edit.as_ref().is_some_and(|(id, _)| *id == object)) else { return; };
        let (_, triangles) = surface.edit.as_ref().unwrap();
        let mut positions = coords.as_chunks::<3>().0.to_vec();
        for &(i, p) in updates { positions[i] = p; }
        surface.tris = Arc::new(TriBvh::build_f32(&positions, triangles));
    }

    /// The first face the view ray through `point` hits, with its world normal.
    /// `ED_view3d_win_to_ray_clipped` in its float precision: unprojecting through `persinv`
    /// turns the ray enough to move hits.
    fn view_ray(&self, point: Vec3) -> Option<(Vec3, Vec3)> {
        let view = &self.view;
        let projected = view.clip(point);
        if projected.w <= f32::EPSILON || !projected.is_finite() { return None; }
        let scale = 1. / projected.w;
        let pixel = Vec2::new(view.size.x / 2. * (1. + projected.x * scale), view.size.y / 2. * (1. + projected.y * scale));
        let unproject = |p: Vec3| {
            let q = view.inverse_perspective * p.extend(1.);
            q.truncate() / q.w.abs()
        };
        let normalize = |v: Vec3| v * (1. / v.dot(v).sqrt());
        let (x, y) = (pixel.x / view.size.x, pixel.y / view.size.y);
        let [clip_start, clip_end] = view.clip_range;
        let (origin, direction, start, end) = if view.is_perspective {
            let eye = view.inverse_view.w_axis.truncate();
            let direction = normalize(unproject(Vec3::new(2. * x - 1., 2. * y - 1., -0.5)) - eye);
            (eye, direction, clip_start, clip_end)
        } else {
            let camera = view.camera.is_some();
            let origin = unproject(Vec3::new(2. * x - 1., 2. * y - 1., if camera { -1. } else { 0. }));
            let direction = normalize(-view.inverse_view.z_axis.truncate());
            let (start, end) = if camera { (clip_start, clip_end) } else { (-clip_end / 2., clip_end / 2.) };
            (origin, direction, start, end)
        };
        let (near, _) = view.clip_segment(origin + direction * start, origin + direction * end)?;
        Some((near, direction))
    }

    fn ray(&self, point: DVec3) -> Option<(DVec3, DVec3)> {
        let (origin, direction) = self.view_ray(point.as_vec3())?;
        let (origin, direction) = (origin.as_dvec3(), direction.as_dvec3());
        let mut limit = f64::INFINITY;
        let mut best = None;
        for surface in &self.surfaces {
            let local_origin = surface.inverse.transform_point3(origin);
            let local_direction = surface.inverse.transform_vector3(direction);
            let hit = surface.tris.raycast_where(local_origin.to_array(), local_direction.to_array(), limit, |triangle| {
                !self.backface || surface.tris.triangle(triangle).is_some_and(|[a, b, c]| {
                    let [a, b, c] = [a, b, c].map(DVec3::from_array);
                    (b - a).cross(c - a).dot(local_direction) < 0.
                })
            });
            if let Some(hit) = hit && hit.t < limit {
                limit = hit.t;
                let normal = surface.inverse.transpose().transform_vector3(DVec3::from_array(hit.normal)).normalize_or_zero();
                best = Some((origin + direction * hit.t, normal));
            }
        }
        best
    }

    /// `nearest_world_tree` over every surface.
    fn closest(&self, initial: DVec3, current: DVec3) -> Option<DVec3> {
        let mut best = f64::from(f32::MAX);
        let mut found = None;
        for surface in &self.surfaces {
            let init = surface.inverse.transform_point3(initial);
            let curr = surface.inverse.transform_point3(current);
            let from = if self.keep_same { init } else { curr };
            let Some(first) = surface.tris.closest_point(from.to_array()) else { continue; };
            let original = surface.length_squared(DVec3::from_array(first.point) - from);
            if best <= original { continue; }
            let delta = (curr - init) / f64::from(self.steps);
            let mut co = init;
            let mut local = 0.;
            for _ in 0..self.steps {
                co += delta;
                let Some(hit) = surface.tris.closest_point(co.to_array()) else { break; };
                co = DVec3::from_array(hit.point);
                local = hit.distance * hit.distance;
            }
            best = if self.keep_same {
                original
            } else if self.steps > 1 {
                surface.length_squared(co - curr)
            } else {
                local
            };
            found = Some(surface.matrix.transform_point3(co));
        }
        found
    }

    pub(super) fn projects(&self) -> bool { self.project }

    /// `applyFaceProject`: where the view ray through `point` lands, with the face normal.
    pub(super) fn project(&self, point: DVec3) -> Option<(DVec3, DVec3)> {
        if self.project { self.ray(point) } else { None }
    }

    /// `applyFaceNearest` of an element moved from `initial` to `current`.
    pub(super) fn nearest(&self, initial: DVec3, current: DVec3) -> Option<DVec3> {
        if self.nearest { self.closest(initial, current) } else { None }
    }

    /// Both elements in Blender's order for a data element.
    pub(super) fn apply(&self, initial: DVec3, current: DVec3) -> DVec3 {
        self.project(current).map(|hit| hit.0)
            .or_else(|| self.nearest(initial, current))
            .unwrap_or(current)
    }
}

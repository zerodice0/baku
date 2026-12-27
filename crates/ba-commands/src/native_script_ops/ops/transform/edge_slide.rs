use super::super::viewport::Viewport;
use super::{slide_rails, *};
use glam::Vec3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Slide {
    Edge,
    Vertex,
}

pub(super) struct Plan {
    kind: Slide,
    meshes: Vec<MeshRails>,
    clamp: bool,
    even: bool,
    flipped: bool,
    correct_uv: bool,
}

pub(super) struct MeshRails {
    pub(super) object: Handle,
    pub(super) mesh: Handle,
    pub(super) world: DMat4,
    pub(super) original: Vec<f32>,
    pub(super) rails: Vec<Rail>,
    pub(super) cursor_ref: usize,
    /// Mesh symmetry copies, applied after the selected side slid.
    pub(super) mirror: Option<mesh_space::Mirror>,
}

pub(super) struct Rail {
    pub(super) vertex: usize,
    pub(super) directions: Directions,
}

pub(super) enum Directions {
    Edge([Vec3; 2]),
    Vertex(Vec<Vec3>),
}

pub(super) fn arg(k: &Kw, key: &str, default: bool) -> Rna<bool> {
    k.get(key).map_or(Ok(default), |v| v.as_bool().ok_or_else(|| ShimError::value(format!("'{key}={v}' expects a boolean"))))
}

pub(super) fn slide(e: &mut NativeEngine, k: &Kw, t: &Targets, kind: Slide) -> Rna<&'static str> {
    if let Some((area, space)) = t.area_space(e) {
        match area {
            6 if e.value(space)?.int("mode") == 3 => return super::editor::slide_uv(e, k, t, space, kind),
            1 => {}
            _ => return CANCELLED,
        }
    }
    let value = snapping::increment(e, t, k, Motion::Slide, scalar(k, "value", 0.)?, 0.1)?;
    // Without a mouse movement Blender picks each vertex's edge along world +X.
    let direction = if k.contains_key("direction") { DVec3::from_array(array(k, "direction", [0.; 3])?) } else { DVec3::X };
    let Some(plan) = Plan::read(e, k, t, kind, None, value == 0.)? else { return CANCELLED; };
    plan.write(e, value, direction)
}

impl Plan {
    pub(super) fn from_uv(k: &Kw, kind: Slide, meshes: Vec<MeshRails>) -> Rna<Option<Self>> {
        if meshes.is_empty() { return Ok(None); }
        Ok(Some(Self {
            kind, meshes, clamp: arg(k, "use_clamp", true)?, even: flag(k, "use_even")?,
            flipped: flag(k, "flipped")? ^ (kind == Slide::Edge && flag(k, "single_side")?), correct_uv: false,
        }))
    }
    pub(super) fn read(e: &NativeEngine, k: &Kw, t: &Targets, kind: Slide, cursor: Option<DVec3>, zero_only: bool) -> Rna<Option<Self>> {
        let single = kind == Slide::Edge && flag(k, "single_side")?;
        let mut plan = Self { kind, meshes: Vec::new(), clamp: arg(k, "use_clamp", true)?, even: flag(k, "use_even")?,
            flipped: flag(k, "flipped")? ^ single, correct_uv: arg(k, "correct_uv", true)? };
        let zero_only = zero_only && !plan.even;
        let mirrored = arg(k, "mirror", true)?;
        for work in prepare_edit(e, t, None)? {
            let data = e.value(work.handle)?;
            let axes = if mirrored { data.int("symmetry") as u8 & 7 } else { 0 };
            let topology = data.int("editflag") & 16 != 0;
            let mirror = match axes {
                0 => None,
                _ if topology => Some(mesh_space::Mirror::topological(&work, axes, false, &e.mesh_read(work.handle)?)),
                _ => Some(mesh_space::Mirror::new(&work, axes, false)),
            };
            let (mut rails, current) = match kind {
                Slide::Edge => { let (rails, current) = edge_rails(e, t, &work, single, zero_only, cursor)?; (rails, Some(current)) }
                Slide::Vertex if zero_only => (vertex_rails(e, &work)?.into_iter().take(1).collect(), None),
                Slide::Vertex => (vertex_rails(e, &work)?, None),
            };
            if let Some(mirror) = &mirror { rails.retain(|rail| !mirror.is_destination(rail.vertex)); }
            if rails.is_empty() { continue; }
            let cursor_ref = if let Some(current) = current {
                rails.iter().position(|r| r.vertex == current).unwrap_or(0)
            } else if let Some(p) = cursor {
                rails.iter().enumerate().min_by(|(_, a), (_, b)| {
                    let dist = |r: &Rail| work.world.transform_point3(coords(&work.coords[r.vertex * 3..])).distance_squared(p);
                    dist(a).total_cmp(&dist(b))
                }).map_or(0, |(i, _)| i)
            } else { 0 };
            plan.meshes.push(MeshRails { object: work.object, mesh: work.handle, world: work.world, original: work.coords, rails, cursor_ref, mirror });
        }
        Ok((!plan.meshes.is_empty()).then_some(plan))
    }

    pub(super) fn cursor_value(&self, delta: DVec3, normal: DVec3, explicit_direction: DVec3) -> (f64, DVec3) {
        let m = &self.meshes[0];
        let r = &m.rails[m.cursor_ref];
        let direction = if explicit_direction == DVec3::ZERO { delta } else { explicit_direction };
        let project = |d: Vec3| {
            let d = m.world.transform_vector3(d.as_dvec3());
            d - normal * d.dot(normal)
        };
        let factor = |d: DVec3| if d.length_squared() > 1e-20 { delta.dot(d) / d.length_squared() } else { 0. };
        let value = match self.kind {
            Slide::Vertex => {
                let d = project(vertex_direction(m.world, r, direction));
                let raw = factor(d);
                if self.even && self.flipped { -raw } else { raw }
            }
            Slide::Edge => {
                let Directions::Edge([u, v]) = r.directions else { unreachable!() };
                let a = project(u);
                let b = project(v);
                if self.even {
                    let raw = factor(a - b) * 2.;
                    let d = u - v;
                    let at = if d.length_squared() > 0. { f64::from(-v.dot(d) / d.length_squared()) } else { 0.5 };
                    raw + 2. * at - 1.
                } else if self.clamp && delta.dot(b.normalize_or_zero()) > delta.dot(a.normalize_or_zero()) {
                    -factor(b)
                } else if a.length_squared() > 1e-20 { factor(a) } else { -factor(b) }
            }
        };
        (self.clamp_value(value), direction)
    }

    pub(super) fn clamp_value(&self, value: f64) -> f64 {
        if !self.clamp { return value; }
        value.clamp(if self.kind == Slide::Vertex { 0. } else { -1. }, 1.)
    }

    pub(super) fn positions(&self, value: f64, direction: DVec3) -> Rna<Vec<(u64, Vec<(usize, [f32; 3])>)>> {
        self.meshes.iter().map(|m| Ok((m.object.old(), self.rows(m, value, direction)?))).collect()
    }

    fn rows(&self, m: &MeshRails, value: f64, direction: DVec3) -> Rna<Vec<(usize, [f32; 3])>> {
        let value = value as f32;
        if value == 0. && !self.even { return Ok(Vec::new()); }
        let r = &m.rails[m.cursor_ref];
        let edge_ref = &self.meshes[0];
        let edge_ref = &edge_ref.rails[edge_ref.cursor_ref];
        let distance = if !self.even { 0. } else if self.kind == Slide::Vertex {
            vertex_direction(m.world, r, direction).length() * value
        } else {
            let Directions::Edge([a, b]) = edge_ref.directions else { unreachable!() };
            a.distance(b) * ((if self.flipped { value } else { -value }) + 1.) * 0.5
        };
        let mut rows = Vec::with_capacity(m.rails.len());
        for r in &m.rails {
            let delta = match self.kind {
                Slide::Vertex => vertex_delta(vertex_direction(m.world, r, direction), value, self.even.then_some(distance), self.flipped),
                Slide::Edge => {
                    let Directions::Edge(rail) = r.directions else { unreachable!() };
                    edge_delta(rail, value, self.even.then_some(distance), self.flipped, self.clamp)
                }
            };
            let original = m.original.as_chunks::<3>().0[r.vertex];
            let next = (Vec3::from_array(original) + delta).to_array();
            if !next.iter().all(|v| v.is_finite()) { return Err(ShimError::value("slide result is out of range")); }
            if next != original { rows.push((r.vertex, next)); }
        }
        if let Some(mirror) = &m.mirror {
            let original = m.original.as_chunks::<3>().0;
            let mut slid = original.to_vec();
            for &(i, p) in &rows { slid[i] = p; }
            rows = (0..original.len()).filter_map(|i| {
                let next = if mirror.is_destination(i) || slid[i] != original[i] {
                    mirror.destination(i, &original[i], &slid)
                } else { slid[i] };
                (next != original[i]).then_some((i, next))
            }).collect();
        }
        Ok(rows)
    }

    fn write(&self, e: &mut NativeEngine, value: f64, direction: DVec3) -> Rna<&'static str> {
        let positions = self.positions(self.clamp_value(value), direction)?;
        self.write_positions(e, &positions)
    }

    pub(super) fn write_positions(&self, e: &mut NativeEngine, positions: &[(u64, Vec<(usize, [f32; 3])>)]) -> Rna<&'static str> {
        e.transaction(|e| {
            for (m, (_, rows)) in self.meshes.iter().zip(positions) {
                if rows.is_empty() { continue; }
                let original = m.original.as_chunks::<3>().0;
                if self.correct_uv { e.correct_transform_uvs(m.mesh, original, rows, true)?; }
                e.write_edit_transform_positions(m.object, m.mesh, original, rows)?;
            }
            FINISHED
        })
    }
}

pub(super) fn vertex_delta(d: Vec3, value: f32, distance: Option<f32>, flipped: bool) -> Vec3 {
    if let Some(distance) = distance {
        let v = d.normalize_or_zero() * distance;
        if flipped { d - v } else { v }
    } else { d * value }
}

pub(super) fn edge_delta([a, b]: [Vec3; 2], value: f32, distance: Option<f32>, flipped: bool, clamp: bool) -> Vec3 {
    if let Some(distance) = distance {
        let length = a.distance(b);
        if length <= f32::EPSILON { return Vec3::ZERO; }
        let (start, end) = if flipped { (b, a) } else { (a, b) };
        let fraction = distance.min(length) / length;
        let mid = ((-start).dot(end - start) / (length * length)).clamp(0., 1.);
        if fraction < mid && mid > 0. { start * (1. - fraction / mid) }
        else if mid < 1. { end * ((fraction - mid) / (1. - mid)) }
        else { end }
    } else if clamp {
        if value < 0. { b * -value } else { a * value }
    } else if a != Vec3::ZERO { a * value } else { b * -value }
}

fn vertex_direction(world: DMat4, rail: &Rail, direction: DVec3) -> Vec3 {
    let Directions::Vertex(directions) = &rail.directions else { unreachable!() };
    directions.iter().copied().map(|d| (world.transform_vector3(d.as_dvec3()).normalize_or_zero().dot(direction), d))
        .reduce(|a, b| if b.0 > a.0 { b } else { a }).map_or(Vec3::ZERO, |(_, d)| d)
}

fn vertex_rails(e: &NativeEngine, m: &EditWork) -> Rna<Vec<Rail>> {
    let edges = e.foreach_get_ints(m.handle, "edges", "vertices", 2)?;
    let state = e.mesh_edit_selection(m.handle)?;
    let mut rails = (0..m.selected.len()).map(|_| Vec::new()).collect::<Vec<_>>();
    for (i, &[a, b]) in edges.as_chunks::<2>().0.iter().enumerate() {
        let [a, b] = [a as usize, b as usize];
        if state.hidden[1][i] != 0 || m.hidden[a] != 0 || m.hidden[b] != 0 { continue; }
        for (a, b) in [(a, b), (b, a)] {
            if m.selected[a] != 0 {
                rails[a].push((coords(&m.coords[b * 3..]) - coords(&m.coords[a * 3..])).as_vec3());
            }
        }
    }
    Ok(rails.into_iter().enumerate().filter_map(|(vertex, directions)| {
        (!directions.is_empty()).then_some(Rail { vertex, directions: Directions::Vertex(directions) })
    }).collect())
}

fn edge_rails(e: &NativeEngine, t: &Targets, work: &EditWork, single: bool, zero_only: bool, cursor: Option<DVec3>) -> Rna<(Vec<Rail>, usize)> {
    let mesh = e.bmesh_read(work.handle)?;
    let state = e.mesh_edit_selection(work.handle)?;
    let selected = state.domain_ids(0).collect::<Vec<_>>();
    if selected.is_empty() { return Ok((Vec::new(), 0)); }
    let points: Vec<Vec3> = work.coords.as_chunks::<3>().0.iter().map(|&p| Vec3::from_array(p)).collect();
    let view = Viewport::from_context(e, t).ok();
    let pointer = view.as_ref().zip(cursor).and_then(|(v, p)| v.project(p.as_vec3())).unwrap_or_default();
    let occlude = view.as_ref().is_some_and(|v| !v.xray) && e.value(work.object)?.int("dt") > 2;
    let edges = state.domain_ids(1).collect::<Vec<_>>();
    let Some(found) = slide_rails::edge_rails(&mesh, &points, &selected, &edges, &state.hidden[1], &state.hidden[2], single,
        &slide_rails::SlideView { view, world: work.world, pointer, occlude }) else { return Ok((Vec::new(), 0)); };
    let rails = if zero_only { vec![Rail { vertex: selected[0], directions: Directions::Edge([Vec3::ZERO; 2]) }] }
        else { found.rails.into_iter().map(|(vertex, sides)| Rail { vertex, directions: Directions::Edge(sides) }).collect() };
    Ok((rails, found.current))
}

use super::*;
use crate::native_script_ops::ops::blender_random::{BlenderRandom, seed};
use crate::native_script_ops::ops::viewport::{Viewport, region_data};
use glam::Vec3;

/// Object types Blender's edit-vertex operators accept.
const TRANSVERT_TYPES: [i64; 8] = [1, 2, 3, 5, 22, 25, 27, 28];

pub(super) fn vertex_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|object| e.value(object).is_ok_and(|v| v.int("mode") & 1 != 0 && TRANSVERT_TYPES.contains(&v.int("type"))))
}

fn shape_locked(e: &NativeEngine, object: Handle) -> Rna<bool> {
    let index = e.value(object)?.int("shapenr").max(1) as usize - 1;
    let Some(data) = e.ptr(object, "data")? else { return Ok(false); };
    let value = e.value(data)?;
    Ok(value.follow("key").and_then(|key| key.list("block").nth(index)).is_some_and(|block| block.int("flag") & (1 << 3) != 0))
}

struct Randomize {
    rng: BlenderRandom,
    amount: f32,
    uniform: f32,
    normal: f32,
}

impl Randomize {
    fn displace(&mut self, position: Vec3, normal: Option<Vec3>) -> Vec3 {
        let magnitude = self.uniform + (1. - self.uniform) * self.rng.probability();
        let z = 2. * self.rng.probability() - 1.;
        let r2 = 1. - z * z;
        let mut direction = if r2 > 0. {
            let (s, c) = (std::f32::consts::TAU * self.rng.probability()).sin_cos();
            let r = r2.sqrt();
            Vec3::new(r * c, r * s, z)
        } else { Vec3::Z };
        if let Some(n) = normal.map(Vec3::normalize_or_zero).filter(|&n| n != Vec3::ZERO && self.normal != 0.) {
            let dot = direction.dot(n);
            let n = if dot < 0. { -n } else { n };
            let angle = dot.abs().min(1.).acos();
            if angle > 1e-6 {
                direction = (direction * ((1. - self.normal) * angle).sin() + n * (self.normal * angle).sin()) / angle.sin();
            }
        }
        position + direction * (self.amount * magnitude)
    }
}

pub(super) fn random(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let amount = scalar(k, "offset", 0.)? as f32;
    let uniform = scalar(k, "uniform", 0.)?.clamp(0.,1.) as f32;
    let normal = scalar(k, "normal", 0.)?.clamp(0.,1.) as f32;
    let seed = seed(k)?.min(10000);
    let Some(active) = t.active(e) else { return CANCELLED; };
    let typ = e.value(active)?.int("type");
    // Blender's edit-vertex store has no point clouds; the operators finish without them.
    if typ == 28 { return FINISHED; }
    let mut objects = Vec::new();
    let mut seen = HashSet::new();
    for object in std::iter::once(active).chain(t.selected(e)?) {
        let v = e.value(object)?;
        if v.int("type") != typ || v.int("mode") & 1 == 0 { continue; }
        if let Some(data) = e.ptr(object, "data")? && seen.insert(data) { objects.push((object, data)); }
    }
    let scene = t.scene(e)?;
    let mut work = if typ == 1 { prepare_edit(e, t, None)? } else { Vec::new() };
    let mut changed = false;
    for (index, (object, data)) in objects.into_iter().enumerate() {
        if shape_locked(e, object)? { continue; }
        // Objects after the first derive their seed from the ID name, so results ignore order.
        let seed = if index == 0 { seed } else {
            let name = e.value(object)?.id_name();
            let hash = b"OB".iter().chain(name.as_bytes()).fold(5381u32, |h, &c| h.wrapping_mul(33).wrapping_add(c as i8 as u32));
            seed.wrapping_add(hash)
        };
        let mut jitter = Randomize { rng: BlenderRandom::new(seed), amount, uniform, normal };
        if typ == 1 {
            let Some(at) = work.iter().position(|m| m.object == object) else { continue; };
            let mesh = work.swap_remove(at);
            changed = true;
            if amount == 0. { continue; }
            let inv = inverse(mesh.world)?;
            let normals = if normal != 0. {
                ba_core::dom::api_mesh_normals(&e.mesh_read(mesh.handle)?, "POINT")?
            } else { Vec::new() };
            apply_vertices(e, mesh, |i, world, selected| {
                if !selected { return Ok(None); }
                let normal = normals.get(i).map(|&n| Vec3::from_array(n));
                Ok(Some(jitter.displace(inv.transform_point3(world).as_vec3(), normal).as_dvec3()))
            })?;
        } else {
            for group in e.transvert_geometry(object, scene, false)? {
                let normals: Vec<_> = if normal != 0. {
                    (0..group.points.len()).map(|i| NativeEngine::transvert_normal(&group, i)).collect()
                } else { Vec::new() };
                let mut any = false;
                let positions: Vec<_> = group.points.iter().enumerate().map(|(i, p)| {
                    if p.hidden || !p.selected { return None; }
                    any = true;
                    let next = jitter.displace(Vec3::from_array(p.position), normals.get(i).copied().flatten()).to_array();
                    (next != p.position).then_some(next)
                }).collect();
                changed |= any;
                if any && amount != 0. { e.write_transvert_geometry(data, group, positions, false)?; }
            }
        }
    }
    if changed { FINISHED } else { CANCELLED }
}

/// Bends edit points around the view's Z axis through `center`, between two view-space X bounds.
struct Warp {
    center: DVec3,
    angle: f64,
    min: f64,
    max: f64,
}

impl Warp {
    fn map(&self, p: DVec3) -> DVec3 {
        let x = p.x.clamp(self.min, self.max);
        let theta = ((self.min + self.max) * 0.5 - x) / (self.max - self.min) * self.angle;
        DMat3::from_rotation_z(theta) * DVec3::new(p.x - x, p.y - self.center.y, 0.)
            + DVec3::new(self.center.x, self.center.y, p.z)
    }
}

pub(super) fn warp(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let angle = scalar(k, "warp_angle", std::f64::consts::TAU)?;
    let offset = scalar(k, "offset_angle", 0.)?;
    let Some(object) = t.active(e) else { return CANCELLED; };
    if shape_locked(e, object)? {
        return Err(ShimError::value("the active shape key is locked"));
    }
    if e.value(object)?.int("type") == 28 { return FINISHED; }
    let view = match k.get("viewmat") {
        Some(value) => DMat4::from_cols_array_2d(&matrix(value, "viewmat")?),
        None if region_data(e, t).is_some() => DMat4::from_cols_array(&Viewport::from_authored_context(e, t)?.view.to_cols_array().map(f64::from)),
        None => DMat4::IDENTITY,
    };
    let view = DMat4::from_rotation_z(offset) * view;
    let scene = t.scene(e)?;
    let cursor = match k.get("center") {
        Some(_) => array(k, "center", [0.; 3])?,
        None => e.value(scene)?.floats::<3>("cursor.location").map(f64::from),
    };
    let center = view.transform_point3(DVec3::from_array(cursor));
    let Some(data) = e.ptr(object, "data")? else { return CANCELLED; };
    let mesh = if e.value(object)?.int("type") == 1 {
        let Some(mesh) = prepare_edit(e, t, None)?.into_iter().find(|m| m.object == object) else { return CANCELLED; };
        Some(mesh)
    } else { None };
    let groups = if mesh.is_none() { e.transvert_geometry(object, scene, true)? } else { Vec::new() };
    let world = object_world_dmat4(e, object)?;
    let mut bounds = Bounds::default();
    if let Some(m) = &mesh {
        let projection = view * m.world;
        for (i, p) in m.coords.chunks_exact(3).enumerate() {
            if m.selected[i] != 0 && m.hidden[i] == 0 { bounds.add(projection.transform_point3(coords(p))); }
        }
    }
    for group in &groups {
        let projection = view * world * group.local_to_object;
        for p in group.points.iter().filter(|p| p.selected && !p.hidden) {
            bounds.add(projection.transform_point3(DVec3::from_array(p.position.map(f64::from))));
        }
    }
    let Some((low, high)) = bounds.0 else { return CANCELLED; };
    let (mut min, mut max) = if k.contains_key("min") || k.contains_key("max") {
        (scalar(k, "min", -1.)? + center.x, scalar(k, "max", 1.)? + center.x)
    } else {
        (low.x, high.x)
    };
    if min > max { std::mem::swap(&mut min, &mut max); }
    if min == max { return FINISHED; }
    let warp = Warp { center, angle, min, max };
    let unproject = inverse(view)?;
    if let Some(mesh) = mesh {
        let to_local = inverse(mesh.world)? * unproject;
        apply_vertices(e, mesh, |_, p, selected| {
            Ok(selected.then(|| to_local.transform_point3(warp.map(view.transform_point3(p)))))
        })?;
    }
    for group in groups {
        let projection = view * world * group.local_to_object;
        let to_local = inverse(projection)?;
        let positions = group.points.iter().map(|p| {
            if p.hidden || !p.selected { return Ok(None); }
            let local = DVec3::from_array(p.position.map(f64::from));
            let next = float3(to_local.transform_point3(warp.map(projection.transform_point3(local))))?;
            Ok((next != p.position).then_some(next))
        }).collect::<Rna<Vec<_>>>()?;
        e.write_transvert_geometry(data, group, positions, true)?;
    }
    FINISHED
}

pub(super) fn shear(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let angle = snapping::angle(e, t, k, Motion::Other, scalar(k,"angle",0.)?)?;
    let axis = |name,default| -> Rna<usize> {
        Ok(match choice(k,name,default,&["X","Y","Z"])? {"X"=>0,"Y"=>1,_=>2})
    };
    let mut n = axis("orient_axis","Z")?;
    let mut to = axis("orient_axis_ortho","X")?;
    // `initShear` separates equal axes before the explicitly set ones are applied again.
    if n == to {
        if !k.contains_key("orient_axis") { n = 2; }
        if !k.contains_key("orient_axis_ortho") { to = 1; }
    }
    let options=Options::parse(Kind::Translate,k)?;
    let axes = [DVec3::X, DVec3::Y, DVec3::Z];
    // Equal axes leave a singular frame, whose zero matrix moves everything to the center.
    let mode = if n == to { Mode::Collapse } else {
        Mode::Shear { direction: axes[to], across: axes[to].cross(axes[n]), factor: angle.tan() }
    };
    dispatch(e, t, &options, mode)
}

pub(super) fn vert_slide(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    edge_slide::slide(e, k, t, edge_slide::Slide::Vertex)
}


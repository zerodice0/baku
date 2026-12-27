use super::*;

struct Batch {
    data: ba_core::dom::transform::Geometry,
    world: DMat4,
    basis: DMat3,
}

fn grease_inverse(world: DMat4) -> DMat4 {
    let model = linear(world);
    let mut a = [model.x_axis, model.y_axis, model.z_axis];
    let mut v = [DVec3::X, DVec3::Y, DVec3::Z];
    // One-sided Jacobi SVD. Rotating columns in A and V together yields
    // orthogonal A*V columns without squaring the condition number.
    for _ in 0..12 {
        let mut changed = false;
        for (p, q) in [(0, 1), (0, 2), (1, 2)] {
            let (u, w) = (a[p], a[q]);
            let (aa, bb, ab) = (u.length_squared(), w.length_squared(), u.dot(w));
            if ab.abs() <= f64::EPSILON * (aa * bb).sqrt() { continue; }
            let tau = (bb - aa) / (2. * ab);
            let t = tau.signum() / (tau.abs() + tau.hypot(1.));
            let c = 1. / t.hypot(1.);
            let s = c * t;
            let (x, y) = (v[p], v[q]);
            a[p] = c * u - s * w;
            a[q] = s * u + c * w;
            v[p] = c * x - s * y;
            v[q] = s * x + c * y;
            changed = true;
        }
        if !changed { break; }
    }
    let mut inverse = DMat3::ZERO;
    for (a, v) in a.into_iter().zip(v) {
        let square = a.length_squared();
        if square > 1e-16 {
            let v = v / square;
            inverse += DMat3::from_cols(v * a.x, v * a.y, v * a.z);
        }
    }
    DMat4::from_cols(inverse.x_axis.extend(0.), inverse.y_axis.extend(0.), inverse.z_axis.extend(0.),
        (-inverse * world.w_axis.truncate()).extend(1.))
}

fn edit_space_inverse(world: DMat4, grease: bool) -> Rna<(DMat4, bool)> {
    match inverse(world) {
        Ok(inverse) => Ok((inverse, false)),
        Err(_) if grease => Ok((grease_inverse(world), true)),
        Err(error) => Err(error),
    }
}

/// Skin resize on edit data without skin radii: selected local `x` and `y` are scaled
/// about the object origin.
pub(super) fn skin_geometry(e: &mut NativeEngine, t: &Targets, active: Handle, values: DVec3) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let typ = e.value(active)?.int("type");
    let mut seen = HashSet::new();
    let mut batches = Vec::new();
    for object in std::iter::once(active).chain(t.selected(e)?) {
        let v = e.value(object)?;
        if v.int("type") != typ || v.int("mode") & 1 == 0 { continue; }
        if let Some(data) = e.ptr(object, "data")? && !seen.insert(data) { continue; }
        for data in e.transform_geometry(object, scene)? {
            if !data.points.iter().any(|p| !p.hidden && p.selected) { continue; }
            let model = linear(object_world_dmat4(e, object)? * data.local_to_object);
            let size = mesh_space::skin_space_inverse(model) * DMat3::from_diagonal(values) * model;
            batches.push((data, [size.x_axis.length(), size.y_axis.length()]));
        }
    }
    if batches.is_empty() { return CANCELLED; }
    for (data, [x, y]) in batches {
        let positions: Vec<_> = data.points.iter().map(|p| {
            if p.hidden || !p.selected { return None; }
            let [px, py, pz] = p.position;
            let next = [(f64::from(px) * x) as f32, (f64::from(py) * y) as f32, pz];
            (next != p.position).then_some(next)
        }).collect();
        e.write_transform_geometry(data, &positions, None)?;
    }
    FINISHED
}

pub(super) fn edit_geometry(e: &mut NativeEngine, t: &Targets, active: Handle, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let typ = e.value(active)?.int("type");
    // Blender's edit-bone conversion has no proportional editing.
    let options = &Options { proportional: options.proportional.filter(|_| typ != 25), ..*options };
    let mut seen = HashSet::new();
    let mut batches = Vec::new();
    for object in std::iter::once(active).chain(t.selected(e)?) {
        let v = e.value(object)?;
        if v.int("type") != typ || v.int("mode") & 1 == 0 { continue; }
        if let Some(data) = e.ptr(object, "data")? {
            if !seen.insert(data) { continue; }
        }
        for data in e.transform_geometry(object, scene)? {
            if !data.points.iter().any(|p| !p.hidden && p.selected) && options.proportional.is_none() { continue; }
            let world = object_world_dmat4(e, object)? * data.local_to_object;
            let basis = orientation(e, t, object, options, true)?;
            batches.push(Batch { data, world, basis });
        }
    }
    let mut centers = Centers::default();
    let mut sources = Vec::new();
    for batch in &batches {
        let world = |p: &[f32; 3]| batch.world.transform_point3(DVec3::from_array(p.map(f64::from)));
        for (index, p) in batch.data.points.iter().enumerate() {
            if p.hidden || !p.selected { continue; }
            if let Some(center) = batch.data.center_source(index) { centers.add(world(&batch.data.points[center].position)); }
            // `prop_dist_loc_get` measures from the point a handle turns around.
            if options.proportional.is_some() { sources.push(world(&batch.data.points[batch.data.center_source(index).unwrap_or(index)].position)); }
        }
    }
    let Some(pivot) = centers.resolve(e, t, options.center, None)? else { return CANCELLED; };
    let connected = if options.connected && options.proportional.is_some() {
        let groups: Vec<_> = batches.iter().map(|b| &b.data).collect();
        let spaces: Vec<_> = batches.iter().map(|b| linear(b.world)).collect();
        e.transform_connected_distances(&groups, &spaces)?
    } else { vec![None; batches.len()] };
    let weigh = |batch: &Batch, row: Option<&[f64]>, index: usize| -> f64 {
        let p = batch.data.points[index];
        if p.selected { return 1.; }
        match (row, options.proportional) {
            (Some(row), Some((radius, falloff))) => proportional_weight(row[index] * row[index], radius, falloff),
            _ => {
                let measured = batch.data.points[batch.data.center_source(index).unwrap_or(index)].position;
                let measured = batch.world.transform_point3(DVec3::from_array(measured.map(f64::from)));
                influence(measured, false, &sources, options.proportional)
            }
        }
    };
    let mut radius = 0.;
    if matches!(mode, Mode::ToSphere { .. }) {
        let mut total = 0.;
        for (batch, row) in batches.iter().zip(&connected) {
            let local_pivot = edit_space_inverse(batch.world, typ == 30)?.0.transform_point3(pivot);
            for (index, p) in batch.data.points.iter().enumerate() {
                if p.hidden { continue; }
                let local = DVec3::from_array(p.position.map(f64::from));
                let weight = weigh(batch, row.as_deref(), index);
                radius += local.distance(local_pivot) * weight;
                total += weight;
            }
        }
        if total != 0. { radius /= total; }
    }
    let mode = match mode {
        Mode::ToSphere { factor, .. } => Mode::ToSphere { radius, factor },
        _ => mode,
    };
    for (mut batch, row) in batches.into_iter().zip(&connected) {
        if options.trackball { batch.data.align_auto_handles(); }
        let (from_world, projected) = edit_space_inverse(batch.world, typ == 30)?;
        let local = matches!(mode, Mode::PushPull { .. } | Mode::ToSphere { .. });
        let transform = Transform {
            mode,
            pivot: if local { from_world.transform_point3(pivot) } else { pivot },
            basis: if local { linear(from_world) * batch.basis } else { batch.basis },
        };
        let positions = batch.data.points.iter().enumerate().map(|(index, p)| {
            if p.hidden { return Ok(None); }
            let position = DVec3::from_array(p.position.map(f64::from));
            let world = batch.world.transform_point3(position);
            let w = weigh(&batch, row.as_deref(), index);
            let original = if local { position } else { world };
            let next = if matches!(mode, Mode::Align) && w != 0. {
                if let Some(axis) = batch.data.alignment_axis(e, index)? {
                    let pivot = from_world.transform_point3(pivot);
                    let rotate = linear(from_world) * batch.basis * axis.transpose() * linear(batch.world);
                    batch.world.transform_point3(position.lerp(pivot + rotate * (position - pivot), w))
                } else if typ == 5 {
                    world
                } else { transform.map_point(original, w) }
            } else { transform.map_point(original, w) };
            let next = match options.face.filter(|_| w != 0.) {
                Some(face) => {
                    let current = if local { batch.world.transform_point3(next) } else { next };
                    let snapped = face.apply(world, current);
                    if snapped == current { next } else if local { from_world.transform_point3(snapped) } else { snapped }
                }
                None => next,
            };
            if next == original { return Ok(None); }
            let next = float3(if local {
                next
            } else if projected {
                // The inverse only maps the world-space change. Preserve the
                // original coordinates along collapsed axes in the drawing.
                position + from_world.transform_vector3(next - world)
            } else {
                from_world.transform_point3(next)
            })?;
            Ok((next != p.position).then_some(next))
        }).collect::<Rna<Vec<_>>>()?;
        let affine = if let Mode::Affine(change) = mode {
            Some((linear(from_world) * change.linear(batch.basis, 1.) * linear(batch.world), change, options.constrained))
        } else { None };
        e.write_transform_geometry(batch.data, &positions, affine)?;
    }
    FINISHED
}

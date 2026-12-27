use super::*;

#[derive(Clone, Copy)]
pub(super) enum ShapeChange { PushPull, Sphere, Shrink }

pub(super) fn reshape(e: &mut NativeEngine, k: &Kw, t: &Targets, kind: ShapeChange) -> Rna<&'static str> {
    let step = match kind { ShapeChange::Sphere => 0.1, _ => 1. };
    let value = snapping::increment(e, t, k, Motion::Other, scalar(k,"value",0.)?, step)?;
    if !matches!(kind,ShapeChange::Shrink) {
        let mut args = k.clone();
        args.remove("value");
        let options = Options::parse(Kind::Translate, &args)?;
        let mode = match kind {
            ShapeChange::PushPull => Mode::PushPull { distance: value, axes: constraint(k)? },
            ShapeChange::Sphere => Mode::ToSphere { factor: value, radius: 0. },
            ShapeChange::Shrink => unreachable!(),
        };
        return dispatch(e, t, &options, mode);
    }
    if !t.active(e).is_some_and(|object| e.value(object).is_ok_and(|o| o.int("type") == 1 && o.int("mode") == 1)) {
        return CANCELLED;
    }
    // The UV editor converts UVs, which have no normals to move along.
    if t.area_space(e).is_some_and(|(space, _)| space == 6) { return idle(e, t, k.clone()); }
    let mut args = k.clone();
    args.remove("value");
    let options = Options::parse(Kind::Translate, &args)?;
    edit(e, t, &options, Mode::Affine(Change::Move(DVec3::ZERO)), Some((value, flag(k, "use_even_offset")?)))
}

pub(super) fn shrink_normals(e: &NativeEngine, m: &EditWork, source: &ba_blend::mesh::Mesh, even: bool) -> Rna<Vec<DVec3>> {
    let state = e.mesh_edit_selection(m.object)?;
    let face_mode = e.mesh_select_mode()? & 4 != 0;
    let positions = m.coords.as_chunks::<3>().0;
    let mut normals = ba_blend::mesh::vertex_normals(positions, &source.corner_verts, &source.face_offsets, None)?
        .into_iter().map(|p| coords(&p)).collect::<Vec<_>>();
    if !face_mode && !even { return Ok(normals); }
    let faces = source.face_offsets.windows(2).map(|range| &source.corner_verts[range[0] as usize..range[1] as usize]);
    let face_normals = faces.clone().map(|v| ba_blend::mesh::face_normal(positions, v)).collect::<Result<Vec<_>, _>>()?;
    let visit = |apply: &mut dyn FnMut(usize, bool, DVec3, f64)| {
        for (f, (vertices, &n)) in faces.clone().zip(&face_normals).enumerate() {
            if vertices.len() < 3 { continue; }
            let selected = state.flags[2][f] != 0;
            let normal = coords(&n);
            for (i, &vertex) in vertices.iter().enumerate() {
                let at = |i: usize| coords(&positions[vertices[i] as usize]);
                let p = at(i);
                let a = (at((i + vertices.len() - 1) % vertices.len()) - p).normalize_or_zero();
                let b = (at((i + 1) % vertices.len()) - p).normalize_or_zero();
                apply(vertex as usize, selected, normal, a.dot(b).clamp(-1., 1.).acos());
            }
        }
    };
    if face_mode {
        let mut selected = vec![None; positions.len()];
        visit(&mut |v, face_selected, n, angle| {
            if face_selected && m.selected[v] != 0 { *selected[v].get_or_insert(DVec3::ZERO) += n * angle; }
        });
        for (n, selected) in normals.iter_mut().zip(selected) {
            if let Some(selected) = selected { *n = selected.normalize_or_zero(); }
        }
    }
    if even {
        let mut shell = vec![[[0.; 2]; 2]; positions.len()];
        visit(&mut |v, selected, n, angle| {
            let d = normals[v].dot(n).abs();
            let scale = if d < 1e-8 { 1. } else { 1. / d };
            shell[v][0][0] += angle * scale;
            shell[v][0][1] += angle;
            if selected {
                shell[v][1][0] += angle * scale;
                shell[v][1][1] += angle;
            }
        });
        for (n, [all, selected]) in normals.iter_mut().zip(shell) {
            let [weighted, angles] = if selected[1] != 0. { selected } else { all };
            if angles != 0. { *n *= weighted / angles; }
        }
    }
    Ok(normals)
}

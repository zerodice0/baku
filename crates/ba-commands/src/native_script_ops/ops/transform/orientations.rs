use super::*;

pub(super) fn scene_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.area_space(e).is_some_and(|(kind,_)|kind==1)
}
pub(super) fn create_poll(_: &NativeEngine,t:&Targets,_:&str)->bool {t.area.is_some()}
pub(super) fn delete_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.area.is_some() && t.scene(e).and_then(|scene|e.can_delete_transform_orientation(scene)).unwrap_or(false)
}

fn name<'a>(k:&'a Kw,key:&str,default:&'a str)->Rna<&'a str> {
    k.get(key).map_or(Ok(default),|v|v.as_str().ok_or_else(||ShimError::value(format!("'{key}={v}' expects an orientation name"))))
}

pub(super) fn create(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str> {
    let use_after=flag(k,"use")?;
    if use_after && !scene_poll(e,t,"") {
        return Err(ShimError::value("create orientation's 'use' parameter is only valid in a 3D View"));
    }
    let (basis, default) = if flag(k, "use_view")? {
        let view = super::super::viewport::Viewport::from_context(e, t)
            .map_err(|_| ShimError::value("unable to create orientation without a 3D View region"))?;
        let frame = frame(linear(DMat4::from_cols_array(&view.inverse_view.to_cols_array().map(f64::from))))?;
        let camera = t.area_space(e).filter(|_| super::super::viewport::region_data(e, t).is_some_and(|r| r.int("persp") == 2))
            .and_then(|(_, space)| e.value(space).ok()?.follow("camera"));
        (frame, camera.map_or("Custom View", |c| c.id_name()))
    } else {
        let Some(object) = t.active(e) else { return Err(ShimError::value("unable to create orientation without an active object")); };
        let raw = e.value(object)?;
        if raw.int("mode") & (1 | 64) != 0 {
            selection_frame(e, object, false)?.ok_or_else(|| ShimError::value("unable to create orientation from the current selection"))?
        } else { (object_frame(e, object)?, raw.id_name()) }
    };
    let fixed = name(k, "name", default)?;
    let fixed = if fixed.is_empty() { default } else { fixed };
    let fixed = fixed.to_owned();
    let scene = t.scene(e)?;
    e.create_transform_orientation(scene, &fixed, &basis.to_cols_array().map(|v| v as f32), flag(k, "overwrite")?, use_after)?;
    FINISHED
}

fn normal_space(normal: DVec3, tangent: Option<DVec3>) -> Option<DMat3> {
    let z = normal.try_normalize()?;
    let x = if let Some(tangent) = tangent { z.cross(-tangent).try_normalize()? }
        else { z.cross(DVec3::Z).try_normalize().unwrap_or_else(|| DVec3::X.cross(z).normalize()) };
    Some(DMat3::from_cols(x, z.cross(x).normalize(), z))
}

fn face_tangents(vertices: &[i32], p: impl Fn(i32) -> DVec3) -> [DVec3; 2] {
    if let &[a, b, c, d] = vertices {
        let mut tangents = [p(d) - p(c) + p(a) - p(b), p(a) - p(d) + p(b) - p(c)];
        if tangents[0].length_squared() < tangents[1].length_squared() { tangents.swap(0, 1); }
        return tangents.map(DVec3::normalize_or_zero);
    }
    let n = vertices.len();
    if n < 3 { return [DVec3::ZERO; 2]; }
    let point = |i| p(vertices[i % n]);
    let score = |i| if n == 3 {
        let a = point(i);
        let b = point(i + 1);
        let dir = ((a + b) * 0.5 - point(i + 2)).normalize_or_zero();
        -(b - a).dot(dir).powi(2)
    } else { point(i).distance_squared(point(i + 1)) };
    let index = (1..n).fold(0, |best, i| if score(i) > score(best) { i } else { best });
    let a = (point(index) - point(index + 1)).normalize_or_zero();
    let prev = point(index + n - 1) - point(index);
    let next = point(index + 1) - point(index + 2);
    let b = if a.cross(next).length_squared() > a.cross(prev).length_squared() { next } else { prev };
    [a, b.normalize_or_zero()]
}

pub(super) fn gimbal(e: &NativeEngine, handle: Handle) -> Rna<Option<DMat3>> {
    let r = Rotation::read(e, handle)?;
    if r.mode == 0 { return Ok(None); }
    if r.mode == -1 {
        let v = e.value(handle)?;
        let z = coords(&v.floats::<3>("rotAxis")).normalize_or_zero();
        let Some(z) = z.try_normalize() else { return Ok(None); };
        let cross = DVec3::new(z.y, z.z, z.x);
        let x = cross.cross(z).try_normalize().unwrap_or_else(|| z.any_orthonormal_vector());
        let x = r.q * x;
        return Ok(Some(DMat3::from_cols(x, z.cross(x), z)));
    }
    let (order, [a, b, c]) = euler_order(r.mode);
    let mut axis = [DVec3::X, DVec3::Y, DVec3::Z];
    // `c` is applied to the vector first: its axis is local, `b` drops that turn and `a` is global.
    axis[c] = r.q * axis[c];
    let reduced = DQuat::from_euler(order, r.previous[a], r.previous[b], 0.);
    axis[b] = reduced * axis[b];
    Ok(Some(DMat3::from_cols(axis[0], axis[1], axis[2])))
}

/// The normal and plane sums of `getTransformOrientation_ex` for selected curve points.
fn curve_axes(e: &NativeEngine, data: Handle) -> Rna<(DVec3, DVec3)> {
    let mut normal = DVec3::ZERO;
    let mut plane = DVec3::ZERO;
    let unit = |v: DVec3| v.normalize_or_zero();
    for spline in e.collection_items(data, "splines")? {
        let spline = e.legacy_edit_spline(spline)?;
        let n = spline.points.len();
        let cyclic = spline.flags[0] & 1 != 0;
        let neighbors = |i: usize| (
            i.checked_sub(1).or_else(|| (cyclic && n > 1).then(|| n - 1)),
            (i + 1 < n).then_some(i + 1).or_else(|| (cyclic && n > 1).then_some(0)),
        );
        let at = |i: usize| spline.points[i].co.as_dvec3();
        for (i, p) in spline.points.iter().enumerate() {
            let [left, knot, right] = p.selection;
            let (previous, next) = neighbors(i);
            if spline.kind == 1 {
                if !(left || knot || right) { continue; }
                let mut before = unit(p.handles[0].as_dvec3() - at(i));
                let mut after = unit(at(i) - p.handles[1].as_dvec3());
                // A lone handle, or two of a triple without both ends, contribute their own side.
                if knot && !left && !right || left && right {
                    normal += unit(before + after);
                } else {
                    if left { normal += before; }
                    if right { normal += after; }
                }
                let mut cross = before.cross(after);
                if cross.length() < f64::from(f32::EPSILON) {
                    if let Some(j) = previous { before = unit(at(j) - at(i)); }
                    if let Some(j) = next { after = unit(at(i) - at(j)); }
                    cross = before.cross(after);
                } else {
                    cross = unit(cross);
                }
                plane += unit(cross.cross(before + after));
            } else if spline.size[1] == 1 && left {
                let before = previous.map_or(DVec3::ZERO, |j| unit(at(j) - at(i)));
                let after = next.map_or(DVec3::ZERO, |j| unit(at(i) - at(j)));
                let selected = |j: Option<usize>| j.is_some_and(|j| spline.points[j].selection[0]);
                if !selected(previous) && !selected(next) {
                    normal += unit(before + after);
                } else if selected(next) {
                    normal += after;
                }
                plane += unit(before.cross(after).cross(before + after));
            }
        }
    }
    Ok((normal, plane))
}

pub(super) fn selection_frame(e: &NativeEngine, object: Handle, active_only: bool) -> Rna<Option<(DMat3, &'static str)>> {
    let raw = e.value(object)?;
    let world = linear(object_world_dmat4(e, object)?);
    let normal_matrix = world.inverse().transpose();
    let Some(data) = e.ptr(object, "data")? else { return Ok(None); };
    let mode = raw.int("mode");
    if mode == 64 || mode == 1 && raw.int("type") == 25 {
        let mut axes = (DVec3::ZERO, DVec3::ZERO);
        if mode == 64 {
            let active = if active_only { e.armature_active_bone(data)?.map(|h| e.value(h).map(|b| b.string("name"))).transpose()? } else { None };
            for row in e.pose_transform_rows(object, true)? {
                let m = row.matrix.to_cols_array().map(f64::from);
                let m = DMat4::from_cols_array(&m);
                if active.is_some_and(|n| e.value(row.channel).is_ok_and(|row| row.string("name") == n)) {
                    axes = (m.z_axis.truncate(), m.y_axis.truncate());
                    break;
                }
                axes.0 += m.z_axis.truncate().normalize_or_zero();
                axes.1 += m.y_axis.truncate().normalize_or_zero();
            }
        } else {
            for bone in e.bones(data)? {
                let flags = e.value(bone)?.int("flag");
                if flags & (1 | (1 << 10)) != 1 || !e.bone_visible_in_collections(bone)? { continue; }
                let m = e.api_edit_bone_matrix(bone)?;
                axes.0 += m.z_axis.truncate().as_dvec3();
                axes.1 += m.y_axis.truncate().as_dvec3();
            }
        }
        return Ok(normal_space(normal_matrix * axes.0, Some(normal_matrix * axes.1)).map(|m| (m, "Bone")));
    }
    if mode == 1 && matches!(raw.int("type"), 2 | 3) {
        let (normal, plane) = curve_axes(e, data)?;
        let plane = (normal_matrix * plane).try_normalize();
        return Ok(normal_space(normal_matrix * normal, plane).map(|m| (m, if plane.is_some() { "Face" } else { "Vertex" })));
    }
    if mode != 1 || raw.int("type") != 1 { return Ok(None); }
    let mesh = e.mesh_read(data)?;
    let selected = e.mesh_edit_selection(data)?;
    let shape = e.edit_transform_shape_coordinates(object, data)?;
    let points = shape.as_deref().map_or(mesh.positions.as_ref(), |p| p.as_chunks::<3>().0);
    let point = |i: i32| coords(&points[i as usize]);
    let face = |i: usize| &mesh.corner_verts[mesh.face_offsets[i] as usize..mesh.face_offsets[i + 1] as usize];
    let active = active_only.then(|| selected.history.last().copied().or_else(|| selected.active_face.map(|i| [2, i]))).flatten();
    let mut face_ids = selected.domain_ids(2).peekable();
    let (normal, tangent, kind) = if matches!(active, Some([2, _])) || active.is_none() && face_ids.peek().is_some() {
        let mut normal = DVec3::ZERO;
        let mut tangents = [DVec3::ZERO; 2];
        let mut count = 0;
        let ids = face_ids.filter(|&f| active.is_none_or(|[_, i]| f == i));
        for f in ids {
            let verts = face(f);
            normal += coords(&ba_blend::mesh::face_normal(points, verts)?);
            let pair = face_tangents(verts, point);
            tangents[0] += pair[0];
            tangents[1] += pair[1];
            count += 1;
        }
        let z = normal.normalize_or_zero();
        let choose = |t: DVec3| z.cross(t.normalize_or_zero()).length_squared();
        let t = if count == 1 || choose(tangents[0]) > choose(tangents[1]) { tangents[0] } else { tangents[1] };
        (normal_matrix * normal, Some(-(normal_matrix * t)), "Face")
    } else {
        let normals = ba_blend::mesh::vertex_normals(points, &mesh.corner_verts, &mesh.face_offsets, None)?;
        let normal = |i: i32| coords(&normals[i as usize]);
        let verts: Vec<_> = selected.domain_ids(0).map(|i| i as i32).collect();
        let mut edges = selected.domain_ids(1);
        let edge = edges.next().filter(|_| edges.next().is_none());
        if let Some([0, i]) = active { (normal_matrix * normal(i as i32), None, "Vertex") }
        else if let Some(pair) = active.filter(|[kind, _]| *kind == 1).map(|[_, i]| mesh.edges[i])
            .or_else(|| (verts.len() != 3).then(|| edge.map(|i| mesh.edges[i])).flatten())
            .or_else(|| (verts.len() == 2).then(|| [verts[0], verts[1]]))
        {
            let [a, b] = pair;
            let dir = (world * (point(b) - point(a))).normalize_or_zero();
            let n = world * (normal(a) + normal(b));
            let n = (n - dir * n.dot(dir)).try_normalize().or_else(|| dir.try_normalize().map(|v|v.any_orthonormal_vector())).unwrap_or(DVec3::ZERO);
            (n, Some(-dir), "Edge")
        } else if let &[a, b, c] = verts.as_slice() {
            let mut n = (point(b) - point(a)).cross(point(c) - point(a));
            if n.dot(normal(a) + normal(b) + normal(c)) < 0. { n = -n; }
            let tangent = face_tangents(&verts, point)[0];
            (normal_matrix * n, Some(-(normal_matrix * tangent)), "Face")
        } else { (normal_matrix * verts.iter().map(|&i| normal(i)).sum::<DVec3>(), None, "Vertex") }
    };
    let tangent = tangent.filter(|t| t.length_squared() > 0.);
    Ok(normal_space(normal, tangent).map(|m| (m, kind)))
}

pub(super) fn select(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    let orientation=name(k,"orientation","GLOBAL")?;
    e.apidata_orientation(t.scene(e)?,0,Some(orientation)).map_err(|err|{
        if err.message=="unknown transform orientation" {ShimError::value(format!("unknown 'orientation={orientation}'"))}else{err}
    })?;
    FINISHED
}

pub(super) fn delete(e:&mut NativeEngine,t:&Targets)->Rna<&'static str> {
    e.delete_transform_orientation(t.scene(e)?)?;
    FINISHED
}

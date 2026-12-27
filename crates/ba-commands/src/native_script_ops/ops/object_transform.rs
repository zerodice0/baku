use super::{Op, Rna, Targets, choice, object_edit::editable_selection};
use ba_core::dom::{Handle, NativeEngine, ShimError};
use glam::{Mat4, Vec3};
use serde_json::{Map, Value};

pub(super) const OPS: &[Op] = &[
    Op { id: "object.origin_clear", keys: &[], poll: editable_scene, run: |e, _, t, _| origin_clear(e, t) },
    Op { id: "object.origin_set", keys: &["type", "center"], poll: editable_scene, run: |e, a, t, _| origin_set(e, a, t) },
    Op { id: "object.parent_clear", keys: &["type"], poll: |_, _, _| true, run: |e, a, t, _| parent_clear(e, a, t) },
    Op { id: "object.parent_inverse_apply", keys: &[], poll: object_mode, run: |e, _, t, _| parent_inverse(e, t, None, true) },
    Op { id: "object.parent_no_inverse_set", keys: &["keep_transform"], poll: |e, t, _| {
        t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|row| row.ptr("id.lib") == 0))
    }, run: |e, a, t, _| {
        let keep = super::object_author::flag(a, "keep_transform", false)?;
        let active = t.active(e);
        parent_inverse(e, t, active, keep)
    } },
    Op { id: "object.visual_transform_apply", keys: &[], poll: editable_scene, run: |e, _, t, _| visual_transform(e, t) },
];

fn object_mode(e: &NativeEngine, _: &Targets, mode: &str) -> bool {
    mode == "OBJECT" && e.active_scene().is_ok()
}

fn editable_scene(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.scene(e).is_ok_and(|scene| e.value(scene).is_ok_and(|row| row.ptr("id.lib") == 0))
}

pub(super) fn matrix(e: &NativeEngine, h: Handle, property: &str) -> Rna<Mat4> {
    let value = e.get_json(h, property)?;
    let array = value.as_array().filter(|a| a.len() == 16)
        .ok_or_else(|| ShimError::missing(format!("object {property}")))?;
    Ok(Mat4::from_cols_array(&std::array::from_fn(|i| array[i].as_f64().unwrap_or_default() as f32)))
}

fn invert(m: Mat4, operation: &str) -> Rna<Mat4> {
    let inverse = m.inverse();
    if inverse.is_finite() { Ok(inverse) } else { Err(ShimError::value(format!("{operation} requires an invertible transform"))) }
}

fn origin_clear(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    for ob in editable_selection(e, t)? {
        let object = e.value(ob)?;
        if object.ptr("parent") == 0 { continue; }
        let location = Vec3::from_array(object.floats::<3>("loc"));
        let mut inverse = matrix(e, ob, "matrix_parent_inverse")?;
        inverse.w_axis = (-inverse.transform_vector3(location)).extend(1.0);
        e.set_vec(ob, "matrix_parent_inverse", &inverse.to_cols_array())?;
    }
    Ok("FINISHED")
}

fn origin_set(e: &mut NativeEngine, args: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let kind = choice(args, "type", "GEOMETRY_ORIGIN", &["GEOMETRY_ORIGIN", "ORIGIN_GEOMETRY", "ORIGIN_CURSOR", "ORIGIN_CENTER_OF_MASS", "ORIGIN_CENTER_OF_VOLUME"])?;
    let center = choice(args, "center", "MEDIAN", &["MEDIAN", "BOUNDS"])?;
    let cursor = Vec3::from_array(e.value(e.active_scene()?)?.floats::<3>("cursor.location"));
    let moving = kind != "GEOMETRY_ORIGIN";
    let mut geometry = Vec::new();
    let mut origins = Vec::new();
    let mut centers = std::collections::HashMap::new();
    let mut objects = editable_selection(e, t)?;
    if let Some(active) = t.active(e)
        && let Some(index) = objects.iter().position(|&object| object == active)
    {
        objects[..=index].rotate_right(1);
    }
    for ob in objects {
        let v = e.value(ob)?;
        let edit = v.int("mode") == 1;
        if edit && kind != "GEOMETRY_ORIGIN" {
            return Err(ShimError::unsupported(format!("type={kind} in Edit Mode")));
        }
        let ty = v.int("type");
        if ty != 1 {
            if v.ptr("data") == 0 && kind != "ORIGIN_CURSOR" { continue; }
            if v.ptr("data") != 0 && !matches!(ty, 2 | 3 | 22) {
                return Err(ShimError::unsupported(format!("type={kind}: setting the origin of this object type is not supported")));
            }
        }
        let data = e.ptr(ob, "data")?;
        let shared_center = data.and_then(|data| centers.get(&data).copied());
        let point = if let Some(point) = shared_center {
            if !moving { continue; }
            point
        } else if kind == "ORIGIN_CURSOR" {
            invert(matrix(e, ob, "matrix_world")?, kind)?.transform_point3(cursor)
        } else if ty != 1 {
            let Some(data) = data else { continue; };
            let Some(point) = point_center(e, data, ty, center == "BOUNDS")? else { continue; };
            point
        } else {
            let mesh = e.mesh_read(ob)?;
            if mesh.positions.is_empty() { continue; }
            match kind {
                "ORIGIN_CENTER_OF_MASS" | "ORIGIN_CENTER_OF_VOLUME" =>
                    mesh_mass_center(&mesh, kind == "ORIGIN_CENTER_OF_VOLUME"),
                _ if center == "BOUNDS" => {
                    let first = Vec3::from_array(mesh.positions[0]);
                    let (min, max) = mesh.positions.iter().copied().map(Vec3::from_array)
                        .fold((first, first), |(min, max), p| (min.min(p), max.max(p)));
                    (min + max) * 0.5
                }
                _ => mesh.positions.iter().copied().map(Vec3::from_array).sum::<Vec3>() / mesh.positions.len() as f32,
            }
        };
        if let Some(data) = data && shared_center.is_none() {
            centers.insert(data, point);
            geometry.push((ty, data, point));
        }
        if moving && point != Vec3::ZERO {
            let use_world = shared_center.is_some()
                && ["parent", "constraints.first", "adt", "rigidbody_object"].iter().any(|field| v.ptr(field) != 0);
            let basis = matrix(e, ob, if use_world { "matrix_world" } else { "matrix_basis" })?;
            let offset = basis.transform_vector3(point);
            origins.push((ob, Vec3::from_array(v.floats::<3>("loc")) + offset, offset));
        }
    }
    for (ty, data, point) in geometry {
        if point != Vec3::ZERO {
            match ty {
                2 | 3 => for handle in e.collection_items(data, "splines")? {
                    let mut spline = e.legacy_edit_spline(handle)?;
                    for control in &mut spline.points { control.translate(-point); }
                    e.legacy_write_edit_spline(data, Some(handle), &spline, false)?;
                },
                22 => {
                    let count = e.apidata_lattice_dims(data)?.into_iter().product::<usize>();
                    let moved: Vec<_> = e.value(data)?.array("def").take(count)
                        .map(|p| (Some((Vec3::from_array(p.floats::<3>("vec")) - point).to_array()), p.int("f1") & 1 != 0))
                        .collect();
                    e.lattice_write_edit_points(data, &moved)?;
                }
                _ => e.api_mesh_transform(data, Mat4::from_translation(-point), true)?,
            }
        }
    }
    // The same geometry moves once, while each selected user's origin moves
    // in its own basis. The unselected users retain their object transforms.
    e.relocate_object_origins(&origins)?;
    Ok("FINISHED")
}

fn mesh_mass_center(mesh: &ba_blend::mesh::Mesh, volume: bool) -> Vec3 {
    if mesh.corner_verts.is_empty() { return Vec3::ZERO; }
    let point = |index: i32| Vec3::from_array(mesh.positions[index as usize]);
    let reference = if volume {
        mesh.corner_verts.iter().copied().map(point).sum::<Vec3>() / mesh.corner_verts.len() as f32
    } else { Vec3::ZERO };
    let mut total = 0.0_f32;
    let mut center = Vec3::ZERO;
    for face in 0..mesh.face_count() {
        let Some(face) = mesh.face_verts(face) else { continue; };
        let &[pivot, second, ref rest @ ..] = face else { continue; };
        let pivot = point(pivot) - reference;
        let mut previous = point(second) - reference;
        let normal = if volume { Vec3::ZERO } else {
            face.iter().copied().zip(face.iter().copied().cycle().skip(1))
                .map(|(a, b)| point(a).cross(point(b))).sum::<Vec3>().normalize_or_zero()
        };
        let mut weight = 0.0;
        let mut weighted_center = Vec3::ZERO;
        for &next in rest {
            let next = point(next) - reference;
            let w = if volume { pivot.dot(previous.cross(next)) } else {
                let cross = (previous - pivot).cross(next - pivot);
                cross.length().copysign(cross.dot(normal)) * 0.5
            };
            weighted_center += (pivot + previous + next) * (if volume { w } else { w / 3.0 });
            weight += w;
            previous = next;
        }
        if volume { center += weighted_center; } else { center += weighted_center / weight * weight; }
        total += weight;
    }
    if volume {
        if total != 0.0 { center *= 0.25 / total; }
        reference + if center.is_finite() { center } else { Vec3::ZERO }
    } else {
        center /= total;
        if center.is_finite() { center }
        else { mesh.positions.iter().copied().map(Vec3::from_array).sum::<Vec3>() / mesh.positions.len() as f32 }
    }
}

/// The median or bounds center of curve, surface or lattice control points, as
/// `object.origin_set` measures it. 2D curves keep their Z.
fn point_center(e: &NativeEngine, data: Handle, ty: i64, bounds: bool) -> Rna<Option<Vec3>> {
    let row = e.value(data)?;
    if row.ptr("key") != 0 {
        return Err(ShimError::unsupported("setting the origin of curve or lattice data with shape keys is not supported"));
    }
    let mut min = Vec3::INFINITY;
    let mut max = Vec3::NEG_INFINITY;
    let mut sum = glam::DVec3::ZERO;
    let mut count = 0usize;
    let mut add = |p: Vec3, radius: f32| {
        min = min.min(p - radius);
        max = max.max(p + radius);
    };
    if ty == 22 {
        let total = e.apidata_lattice_dims(data)?.into_iter().product::<usize>();
        for p in row.array("def").take(total) {
            let p = Vec3::from_array(p.floats::<3>("vec"));
            add(p, 0.0);
            sum += p.as_dvec3();
            count += 1;
        }
    } else {
        for handle in e.collection_items(data, "splines")? {
            let spline = e.legacy_edit_spline(handle)?;
            let bezier = spline.kind == 1;
            for p in &spline.points {
                if bezier {
                    add(p.co, p.radius);
                    for h in p.handles { add(h, 0.0); sum += h.as_dvec3(); }
                    count += 2;
                } else {
                    add(p.co, if spline.size[1] <= 1 { p.radius } else { 0.0 });
                }
                sum += p.co.as_dvec3();
                count += 1;
            }
        }
    }
    if count == 0 { return Ok(None); }
    let mut center = if bounds { (min + max) * 0.5 } else { (sum / count as f64).as_vec3() };
    if ty == 2 && row.int("flag") & 1 == 0 { center.z = 0.0; }
    Ok(Some(center))
}

fn parent_clear(e: &mut NativeEngine, args: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let kind = choice(args, "type", "CLEAR", &["CLEAR", "CLEAR_KEEP_TRANSFORM", "CLEAR_INVERSE"])?;
    let selected = editable_selection(e, t)?;
    e.clear_objects_parent(&selected, kind == "CLEAR_KEEP_TRANSFORM", kind == "CLEAR_INVERSE")?;
    Ok("FINISHED")
}

fn parent_inverse(e: &mut NativeEngine, t: &Targets, new_parent: Option<Handle>, keep: bool) -> Rna<&'static str> {
    let mut changes = Vec::new();
    for ob in editable_selection(e, t)? {
        if Some(ob) == new_parent { continue; }
        let Some(parent) = new_parent.or(e.ptr(ob, "parent")?) else { continue; };
        if new_parent.is_none() && e.value(ob)?.int("partype") & 15 != 0 {
            return Err(ShimError::unsupported("apply parent inverse for bone or vertex parenting"));
        }
        let keep_data = if keep {
            let parent_world = matrix(e, parent, "matrix_world")?;
            let world = matrix(e, ob, "matrix_world")?;
            let normalized = Mat4::from_cols(parent_world.x_axis.normalize(), parent_world.y_axis.normalize(), parent_world.z_axis.normalize(), parent_world.w_axis);
            Some((invert(normalized, "parent inverse")? * world, invert(parent_world, "parent inverse")? * world))
        } else { None };
        changes.push((ob, parent, keep_data));
    }
    for (ob, parent, data) in changes {
        if new_parent.is_some() {
            e.set_ptr(ob, "parent", Some(parent))?;
            e.set_str(ob, "parent_type", "OBJECT")?;
            e.set_str(ob, "parent_bone", "")?;
        }
        let inverse = if let Some((basis, local)) = data {
            e.set_vec(ob, "matrix_basis", &basis.to_cols_array())?;
            local * invert(matrix(e, ob, "matrix_basis")?, "parent inverse")?
        } else {
            e.set_vec(ob, "location", &[0.0; 3])?;
            Mat4::IDENTITY
        };
        e.set_vec(ob, "matrix_parent_inverse", &inverse.to_cols_array())?;
    }
    Ok("FINISHED")
}

fn visual_transform(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let mut worlds = Vec::new();
    for ob in editable_selection(e, t)? {
        worlds.push((ob, matrix(e, ob, "matrix_world")?));
    }
    for (ob, world) in worlds {
        e.set_vec(ob, "matrix_world", &world.to_cols_array())?;
    }
    Ok("FINISHED")
}

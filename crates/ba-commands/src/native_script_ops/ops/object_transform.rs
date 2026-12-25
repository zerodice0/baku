use super::{Op, Rna, Targets, choice, object_edit::editable_selection};
use ba_core::dom::{Handle, NativeEngine, ShimError};
use glam::{Mat4, Vec3};
use serde_json::{Map, Value};

pub(super) const OPS: &[Op] = &[
    Op { id: "object.origin_clear", keys: &[], poll: object_mode, run: |e, _, t, _| origin_clear(e, t) },
    Op { id: "object.origin_set", keys: &["type", "center"], poll: origin_poll, run: |e, a, t, _| origin_set(e, a, t) },
    Op { id: "object.parent_clear", keys: &["type"], poll: object_mode, run: |e, a, t, _| parent_clear(e, a, t) },
    Op { id: "object.parent_inverse_apply", keys: &[], poll: object_mode, run: |e, _, t, _| parent_inverse(e, t, None, true) },
    Op { id: "object.parent_no_inverse_set", keys: &["keep_transform"], poll: |e, t, m| object_mode(e, t, m) && t.active(e).is_some(), run: |e, a, t, _| {
        let keep = super::object_author::flag(a, "keep_transform", false)?;
        let active = t.active(e);
        parent_inverse(e, t, active, keep)
    } },
    Op { id: "object.visual_transform_apply", keys: &[], poll: object_mode, run: |e, _, t, _| visual_transform(e, t) },
];

fn object_mode(e: &NativeEngine, _: &Targets, mode: &str) -> bool {
    mode == "OBJECT" && e.active_scene().is_ok()
}

fn origin_poll(e: &NativeEngine, _: &Targets, mode: &str) -> bool {
    matches!(mode, "OBJECT" | "EDIT") && e.active_scene().is_ok()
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
    let mut changes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for ob in editable_selection(e, t)? {
        let v = e.value(ob)?;
        let edit = v.int("mode") == 1;
        if edit && kind != "GEOMETRY_ORIGIN" {
            return Err(ShimError::unsupported(format!("type={kind} in Edit Mode")));
        }
        if v.int("type") != 1 {
            if v.ptr("data") == 0 && kind != "ORIGIN_CURSOR" { continue; }
            if v.ptr("data") != 0 {
                return Err(ShimError::unsupported(format!("type={kind}: only mesh geometry supports setting an origin")));
            }
        }
        let data = e.ptr(ob, "data")?;
        let point = if kind == "ORIGIN_CURSOR" {
            invert(matrix(e, ob, "matrix_world")?, kind)?.transform_point3(cursor)
        } else {
            let mesh = e.mesh_read(ob)?;
            if mesh.positions.is_empty() { continue; }
            match kind {
                "ORIGIN_CENTER_OF_MASS" | "ORIGIN_CENTER_OF_VOLUME" => {
                    let volume = kind == "ORIGIN_CENTER_OF_VOLUME";
                    let mut sum = glam::DVec3::ZERO;
                    let mut total = 0.0;
                    for (triangle, _) in ba_core::dom::apimesh::api_mesh_triangles(&mesh)? {
                        let [a, b, c] = triangle.map(|i| Vec3::from_array(mesh.positions[mesh.corner_verts[i] as usize]).as_dvec3());
                        let w = if volume { a.dot(b.cross(c)) } else { (b - a).cross(c - a).length() };
                        sum += (a + b + c) * w;
                        total += w;
                    }
                    if total.abs() > f64::EPSILON {
                        (sum / (total * if volume { 4.0 } else { 3.0 })).as_vec3()
                    } else {
                        mesh.positions.iter().copied().map(Vec3::from_array).sum::<Vec3>() / mesh.positions.len() as f32
                    }
                }
                _ if center == "BOUNDS" => {
                    let first = Vec3::from_array(mesh.positions[0]);
                    let (min, max) = mesh.positions.iter().copied().map(Vec3::from_array)
                        .fold((first, first), |(min, max), p| (min.min(p), max.max(p)));
                    (min + max) * 0.5
                }
                _ => mesh.positions.iter().copied().map(Vec3::from_array).sum::<Vec3>() / mesh.positions.len() as f32,
            }
        };
        if let Some(data) = data {
            if kind != "GEOMETRY_ORIGIN" && e.value(data)?.int("id.us") > 1 {
                return Err(ShimError::unsupported(format!("type={kind}: moving origins with shared mesh data")));
            }
            if !seen.insert(data) { continue; }
        }
        let moving = kind != "GEOMETRY_ORIGIN";
        if moving && v.list("constraints").next().is_some() {
            return Err(ShimError::unsupported(format!("type={kind}: moving the origin of a constrained object")));
        }
        let loc = if moving {
            let offset = matrix(e, ob, "matrix_basis")?.transform_vector3(point);
            Some(Vec3::from_array(v.floats::<3>("loc")) + offset)
        } else { None };
        changes.push((ob, data, point, loc));
    }
    for (ob, data, point, location) in changes {
        let shift = Mat4::from_translation(-point);
        if let Some(data) = data {
            e.api_mesh_transform(data, shift, true)?;
        }
        if let Some(location) = location {
            e.set_vec(ob, "location", &location.to_array())?;
            for child in e.collection_items(ob, "children")? {
                if e.value(child)?.int("partype") & 15 != 0 { continue; }
                let inverse = shift * matrix(e, child, "matrix_parent_inverse")?;
                e.set_vec(child, "matrix_parent_inverse", &inverse.to_cols_array())?;
            }
        }
    }
    Ok("FINISHED")
}

fn parent_clear(e: &mut NativeEngine, args: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let kind = choice(args, "type", "CLEAR", &["CLEAR", "CLEAR_KEEP_TRANSFORM", "CLEAR_INVERSE"])?;
    let mut changes = Vec::new();
    for ob in editable_selection(e, t)? {
        if e.value(ob)?.ptr("parent") == 0 { continue; }
        let world = (kind == "CLEAR_KEEP_TRANSFORM").then(|| matrix(e, ob, "matrix_world")).transpose()?;
        changes.push((ob, world));
    }
    for (ob, world) in changes {
        if kind != "CLEAR_INVERSE" {
            e.set_ptr(ob, "parent", None)?;
        }
        e.set_vec(ob, "matrix_parent_inverse", &Mat4::IDENTITY.to_cols_array())?;
        if let Some(world) = world {
            e.set_vec(ob, "matrix_basis", &world.to_cols_array())?;
        }
    }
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

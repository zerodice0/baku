use super::*;
use ba_core::dom::{
    api_mesh_normals, api_mesh_normals_domain, api_mesh_smooth_groups, api_mesh_tangents,
    api_mesh_triangles, MeshAttributeDomain,
};
use glam::{Mat4, Vec3};

#[cfg(test)]
#[path = "apimesh_tests.rs"]
mod tests;

pub(super) const PLAIN: &[(&str, Plain)] = &[
    ("apimesh", mesh),
    ("apimeshSnapshot", snapshot),
    ("apimeshAnim", animation),
    ("apimeshCurve", curve),
    ("apimeshRig", rig),
    ("apimeshObject", object),
];

fn value<T: serde::de::DeserializeOwned>(args: &[HostValue], index: usize) -> Rna<T> {
    let input = args
        .get(index)
        .ok_or_else(|| ShimError::value(format!("missing argument {}", index + 1)))?;
    serde_json::from_value(to_json(input)?).map_err(ShimError::rna_type)
}

fn index(args: &[HostValue], at: usize) -> Rna<usize> {
    let n = number(args, at)?;
    if n < 0. || n.fract() != 0. || n > i32::MAX as f64 {
        return Err(ShimError::range("index outside RNA range"));
    }
    Ok(n as usize)
}

fn mat4(args: &[HostValue], at: usize) -> Rna<Mat4> {
    let data: [[f32; 4]; 4] = value(args, at)?;
    Ok(Mat4::from_cols_array_2d(&data).transpose())
}

fn matrix_json(m: Mat4) -> Value {
    json!(m.transpose().to_cols_array_2d())
}
fn mat3(args: &[HostValue], at: usize) -> Rna<glam::Mat3> {
    let rows: [[f32; 3]; 3] = value(args, at)?;
    Ok(glam::Mat3::from_cols_array_2d(&rows).transpose())
}
fn transform_matrix(args: &[HostValue], at: usize) -> Rna<Mat4> {
    if to_json(
        args.get(at)
            .ok_or_else(|| ShimError::value("expected a matrix"))?,
    )?
    .as_array()
    .is_some_and(|r| r.len() == 3)
    {
        Ok(Mat4::from_mat3(mat3(args, at)?))
    } else {
        mat4(args, at)
    }
}
fn rig(args: Vec<HostValue>) -> Host {
    step("Armature RNA", |run| {
        let op = text(&args, 1)?;
        if op == "from_axis" {
            let m = ba_anim::retarget::vec_roll_to_mat3(
                Vec3::from_array(value(&args, 2)?),
                value(&args, 3)?,
            );
            return Ok(HostValue::from_json(&json!(
                m.transpose().to_cols_array_2d()
            )));
        }
        if op == "axis_roll" {
            let a = arg(&args, 3)
                .then(|| value(&args, 3).map(Vec3::from_array))
                .transpose()?;
            let (a, r) = ba_core::dom::apimesh::api_axis_roll(mat3(&args, 2)?, a);
            return Ok(HostValue::from_json(&json!([a.to_array(), r])));
        }
        let h = run.refs.record(number(&args, 0)?)?;
        let p = |at| value(&args, at).map(Vec3::from_array);
        let out = match op.as_str() {
            "bones" => {
                let name = text(&args, 2)?;
                let list = run.engine.api_bone_links(h, &name)?;
                if name == "children" {
                    return Ok(HostValue::Array(
                        list.into_iter()
                            .map(|b| Some(wrap_record(run, b)))
                            .collect(),
                    ));
                }
                return Ok(list
                    .first()
                    .map_or(HostValue::Null, |&b| wrap_record(run, b)));
            }
            "bone" => run.engine.api_bone_member(h, &text(&args, 2)?)?,
            "parameter" => {
                let set = arg(&args, 3).then(|| value(&args, 3)).transpose()?;
                run.touched |= set.is_some();
                run.engine
                    .api_bone_parameter(h, &text(&args, 2)?, set, flag(&args, 4))?
            }
            "custom_handle" => {
                let set = if args.len() > 3 {
                    Some(
                        arg(&args, 3)
                            .then(|| number(&args, 3).and_then(|v| run.refs.record(v)))
                            .transpose()?,
                    )
                } else {
                    None
                };
                run.touched |= set.is_some();
                return Ok(run
                    .engine
                    .api_bone_custom_handle(h, flag(&args, 2), set)?
                    .map_or(HostValue::Null, |b| wrap_record(run, b)));
            }
            "pose" => run.engine.api_pose_member(h, &text(&args, 2)?)?,
            "envelope" => json!(run.engine.api_bone_envelope(h, p(2)?)?),
            "convert" => {
                let a = arg(&args, 4).then(|| mat4(&args, 4)).transpose()?;
                let b = arg(&args, 5).then(|| mat4(&args, 5)).transpose()?;
                matrix_json(run.engine.api_bone_convert(
                    h,
                    mat4(&args, 2)?,
                    mat4(&args, 3)?,
                    a.zip(b),
                    flag(&args, 6),
                )?)
            }
            "segment_index" => json!(run.engine.api_bbone_index(h, p(2)?)?),
            "segment_matrix" => matrix_json(run.engine.api_bbone_matrix(
                h,
                index(&args, 2)?,
                flag(&args, 3),
            )?),
            "handles" => {
                run.engine
                    .api_bbone_handles(h, flag(&args, 2), flag(&args, 3), flag(&args, 4))?
            }
            "arm_transform" => {
                run.engine.api_armature_transform(h, mat4(&args, 2)?)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "pose_matrix_set" => {
                run.engine.api_pose_matrix_set(h, mat4(&args, 2)?)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "pose_basis_set" => {
                run.engine.api_pose_basis_set(h, mat4(&args, 2)?)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "edit_matrix" if arg(&args, 2) => {
                run.engine.api_edit_bone_matrix_set(h, mat4(&args, 2)?)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "edit_matrix" => matrix_json(run.engine.api_edit_bone_matrix(h)?),
            "edit_align" => {
                run.engine.api_edit_bone_align(h, p(2)?)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "edit_transform" => {
                run.engine.api_edit_bone_transform(
                    h,
                    transform_matrix(&args, 2)?,
                    flag(&args, 3),
                    flag(&args, 4),
                )?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            _ => return Err(ShimError::invalid("unknown armature RNA operation")),
        };
        Ok(HostValue::from_json(&out))
    })
}
fn object(args: Vec<HostValue>) -> Host {
    step("Object RNA", |run| {
        let h = run.refs.record(number(&args, 0)?)?;
        let op = text(&args, 1)?;
        let reference = |at| {
            arg(&args, at)
                .then(|| number(&args, at).and_then(|r| run.refs.record(r)))
                .transpose()
        };
        let mut warnings = Vec::new();
        let out = match op.as_str() {
            "selection_sets" | "active_selection_set" => {
                let set = arg(&args, 2).then(|| value(&args, 2)).transpose()?;
                run.touched |= set.is_some();
                run.engine.api_selection_sets(h, &op, set)?
            }
            "crazyspace" => json!(run.engine.api_object_crazyspace(h, &mut warnings)?),
            "cache_release" => {
                run.engine.api_object_cache_release(h)?;
                return Ok(HostValue::Undefined);
            }
            "modified" => {
                let mode = text(&args, 2)?;
                if !matches!(mode.as_str(), "PREVIEW" | "RENDER") {
                    return Err(ShimError::value("expected PREVIEW or RENDER"));
                }
                json!(
                    run.engine
                        .api_object_is_modified(h, mode == "RENDER", flag(&args, 3))?
                )
            }
            "armature" => {
                return Ok(run
                    .engine
                    .api_find_armature(h, None)?
                    .map_or(HostValue::Null, |h| wrap_record(run, h)));
            }
            "property" => {
                let set = arg(&args, 3).then(|| value(&args, 3)).transpose()?;
                run.touched |= set.is_some();
                run.engine
                    .api_object_transform_property(h, &text(&args, 2)?, set)?
            }
            "visibility" => {
                let layer = reference(3)?;
                let hide = arg(&args, 4).then(|| flag(&args, 4));
                run.touched |= hide.is_some();
                json!(
                    run.engine
                        .api_object_visibility(h, layer, &text(&args, 2)?, hide)?
                )
            }
            "convert_space" => matrix_json(run.engine.api_object_convert_space(
                h,
                reference(2)?,
                mat4(&args, 3)?,
                &text(&args, 4)?,
                &text(&args, 5)?,
            )?),
            "rotation_mode" => {
                run.engine.api_object_rot_mode(
                    h,
                    &text(&args, 2)?,
                    flag(&args, 3),
                    &mut warnings,
                )?;
                run.touched = true;
                Value::Null
            }
            "camera_matrix" => matrix_json(run.engine.camera_projection(
                h,
                [value(&args, 2)?, value(&args, 3)?],
                [value(&args, 4)?, value(&args, 5)?],
            )?),
            "camera_fit" => {
                let numbers: Vec<f32> = value(&args, 2)?;
                let points = numbers.as_chunks::<3>().0;
                json!(run.engine.api_camera_fit(h, points)?)
            }
            "geometry_report" => {
                let object = run.engine.value(h)?;
                let ty = object.int("type");
                for m in object
                    .list("modifiers")
                    .filter(|m| m.int("modifier.mode") & 1 != 0)
                {
                    if m.ty() == "NodesModifierData"
                        || (ty != 1 && !matches!(m.ty(), "HookModifierData"))
                    {
                        warnings.push(format!("Object '{}': evaluated_geometry does not expose every evaluated component of {}",object.id_name(),m.string("modifier.name")));
                    }
                }
                Value::Null
            }
            "to_curve" => {
                let curve = run.engine.api_to_curve(h)?;
                super::mesh_edit::mesh_warnings(run, warnings);
                return Ok(curve.map_or(HostValue::Null, |h| wrap_record(run, h)));
            }
            "curve_controls" => json!(run.engine.api_curve_deformed_controls(h, &mut warnings)?),
            "text_splines" => {
                let object = run.engine.value(h)?;
                if object.int("type") != 4 {
                    return Ok(HostValue::Null);
                }
                let data = object
                    .follow("data")
                    .ok_or_else(|| ShimError::missing("TextCurve data"))?;
                let curves = ba_blend::font::text_splines(data, std::path::Path::new(&run.engine.file_path()).parent()).ok_or_else(|| {
                    ShimError::unsupported(format!(
                        "Object '{}': to_curve cannot convert this font or its text layout",
                        object.id_name()
                    ))
                })?;
                json!(
                    curves
                        .into_iter()
                        .map(|s| s
                            .into_iter()
                            .map(|p| json!([p.vectors, p.vector_left, p.vector_right]))
                            .collect::<Vec<_>>())
                        .collect::<Vec<_>>()
                )
            }
            _ => return Err(ShimError::invalid("unknown Object RNA operation")),
        };
        super::mesh_edit::mesh_warnings(run, warnings);
        if op == "rotation_mode" {
            return Ok(HostValue::Undefined);
        }
        Ok(HostValue::from_json(&out))
    })
}

fn animation(args: Vec<HostValue>) -> Host {
    step("Animation RNA", |run| {
        let h = run.refs.record(number(&args, 0)?)?;
        let op = text(&args, 1)?;
        let result = match op.as_str() {
            "action_range" => json!(run.engine.api_action_range(h, flag(&args, 2))?),
            "action_empty" => json!(run.engine.api_action_empty(h)?),
            "set_range" => {
                run.engine.api_action_set_range(h, value(&args, 2)?)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "deselect" => {
                run.engine.api_action_deselect(h)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "flip" => {
                let ob = run.refs.record(number(&args, 2)?)?;
                run.engine.api_action_flip(h, ob)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "curve_range" => json!(run.engine.api_fcurve_range(h)?),
            "curve_empty" => json!(run.engine.api_fcurve_empty(h)?),
            "samples" => json!(run.engine.api_fcurve_samples(h)?),
            "set_sample" => {
                run.engine
                    .api_fcurve_set_sample(h, index(&args, 2)?, value(&args, 3)?)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "autoflags" => {
                let id = run.refs.record(number(&args, 2)?)?;
                run.engine.api_fcurve_autoflags(h, id)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "shape_normals" => json!(run.engine.api_shape_normals(h, &text(&args, 2)?)?),
            "relative" if arg(&args, 2) => {
                let relative = run.refs.record(number(&args, 2)?)?;
                run.engine.api_shape_set_relative(h, relative)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "relative" => {
                return Ok(run
                    .engine
                    .api_shape_relative(h)?
                    .map_or(HostValue::Null, |r| wrap_record(run, r)));
            }
            "shape_property" => {
                if arg(&args, 3) {
                    run.touched = true;
                }
                run.engine.api_shape_property(
                    h,
                    &text(&args, 2)?,
                    arg(&args, 3).then(|| flag(&args, 3)),
                )?
            }
            _ => return Err(ShimError::invalid("unknown animation RNA operation")),
        };
        Ok(HostValue::from_json(&result))
    })
}

fn curve(args: Vec<HostValue>) -> Host {
    step("Curve RNA", |run| {
        let h = run.refs.record(number(&args, 0)?)?;
        let op = text(&args, 1)?;
        let result = match op.as_str() {
            "valid_message" => json!(run.engine.api_spline_valid(h, index(&args, 2)?)?),
            "legacy_transform" => {
                run.engine
                    .api_legacy_transform(h, mat4(&args, 2)?, flag(&args, 3))?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "text_format_len" => json!(run.engine.api_text_format_len(h, &text(&args, 2)?)?),
            "text_format" => {
                let set = arg(&args, 5).then(|| value(&args, 5)).transpose()?;
                run.touched |= set.is_some();
                run.engine.api_text_format(
                    h,
                    &text(&args, 2)?,
                    index(&args, 3)?,
                    &text(&args, 4)?,
                    set,
                )?
            }
            "validate_material_indices" => {
                let changed = run.engine.api_validate_material_indices(h)?;
                run.touched |= changed;
                json!(changed)
            }
            "colors" => json!(run.engine.api_curves_colors(h)?),
            "color_new" => {
                let name = run.engine.api_curves_color_new(
                    h,
                    &text(&args, 2)?,
                    &text(&args, 3)?,
                    &text(&args, 4)?,
                )?;
                run.touched = true;
                json!(name)
            }
            "color_remove" => {
                run.engine.api_curves_color_remove(h, &text(&args, 2)?)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "color_active" => {
                let set = arg(&args, 2).then(|| value(&args, 2)).transpose()?;
                let active = run.engine.api_curves_color_active(h, set)?;
                run.touched |= set.is_some();
                json!(active)
            }
            "color" => {
                let set = arg(&args, 5).then(|| value(&args, 5)).transpose()?;
                let color = run.engine.api_curves_color(
                    h,
                    &text(&args, 2)?,
                    index(&args, 3)?,
                    flag(&args, 4),
                    set,
                )?;
                run.touched |= set.is_some();
                json!(color)
            }
            "motion_path_len" => json!(run.engine.api_motion_path_len(h)?),
            "motion_path_point" => {
                let set = arg(&args, 4).then(|| value(&args, 4)).transpose()?;
                run.touched |= set.is_some();
                run.engine
                    .api_motion_path_point(h, index(&args, 2)?, &text(&args, 3)?, set)?
            }
            "offsets" => json!(run.engine.api_curves_offsets(h)?),
            "normals" => json!(run.engine.api_curves_normals(h)?),
            "point_value" => {
                let set = arg(&args, 4).then(|| value(&args, 4)).transpose()?;
                run.touched |= set.is_some();
                json!(
                    run.engine
                        .api_curves_value(h, index(&args, 2)?, &text(&args, 3)?, set)?
                )
            }
            "set_types" => {
                let kind = match text(&args, 2)?.as_str() {
                    "CATMULL_ROM" => 0,
                    "POLY" => 1,
                    "BEZIER" => 2,
                    "NURBS" => 3,
                    _ => return Err(ShimError::value("invalid curve type")),
                };
                let indices: Option<Vec<usize>> =
                    arg(&args, 3).then(|| value(&args, 3)).transpose()?;
                run.engine
                    .api_curves_set_types(h, kind, indices.as_deref())?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "add" | "resize" | "reorder" | "remove" => {
                let sizes: Vec<usize> = if arg(&args, 2) {
                    value(&args, 2)?
                } else {
                    Vec::new()
                };
                let indices: Option<Vec<usize>> =
                    arg(&args, 3).then(|| value(&args, 3)).transpose()?;
                run.engine
                    .api_curves_edit(h, &op, &sizes, indices.as_deref())?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            _ => return Err(ShimError::invalid("unknown curve RNA operation")),
        };
        Ok(HostValue::from_json(&result))
    })
}

fn flag(args: &[HostValue], at: usize) -> bool {
    matches!(args.get(at), Some(HostValue::Bool(true)))
}
fn arg(args: &[HostValue], at: usize) -> bool {
    args.get(at)
        .is_some_and(|v| !matches!(v, HostValue::Undefined | HostValue::Null))
}

fn triangle_rows(m: &ba_blend::mesh::Mesh, op: &str) -> Rna<Value> {
    let triangles = api_mesh_triangles(m)?;
    if op == "triangle_polygons" {
        return Ok(json!(triangles.iter().map(|&(_, f)| f).collect::<Vec<_>>()));
    }
    let normals = api_mesh_normals(m, "CORNER")?;
    Ok(json!(
        triangles
            .into_iter()
            .map(|(corners, polygon)| {
                let verts = corners.map(|c| m.corner_verts[c]);
                let [a, b, c] = verts.map(|v| Vec3::from_array(m.positions[v as usize]));
                let cross = (b - a).cross(c - a);
                json!([
                    corners,
                    verts,
                    polygon,
                    cross.normalize_or_zero().to_array(),
                    corners.map(|c| normals[c]),
                    cross.length() * 0.5,
                    m.material_indices.get(polygon).copied().unwrap_or(0),
                    m.sharp_face.get(polygon) != Some(&true),
                    ((a + b + c) / 3.0).to_array()
                ])
            })
            .collect::<Vec<_>>()
    ))
}
fn read_snapshot(raw: &Value) -> Rna<ba_blend::mesh::Mesh> {
    use ba_blend::mesh::{CustomNormals, Float2Attribute, Mesh, MeshDomain};
    let read = |name: &str| {
        raw.get(name)
            .cloned()
            .ok_or_else(|| ShimError::value(format!("mesh has no {name}")))
    };
    let load = |name: &str| {
        serde_json::from_value(read(name)?).map_err(|e| ShimError::value(e.to_string()))
    };
    let field = |name: &str| read(name).unwrap_or(Value::Null);
    let m = Mesh {
        positions: load("positions")?,
        edges: serde_json::from_value(field("edges"))
            .map_err(|e| ShimError::value(e.to_string()))?,
        face_offsets: serde_json::from_value(field("offsets"))
            .map_err(|e| ShimError::value(e.to_string()))?,
        corner_verts: serde_json::from_value(field("corners"))
            .map_err(|e| ShimError::value(e.to_string()))?,
        corner_edges: serde_json::from_value(field("cornerEdges"))
            .map_err(|e| ShimError::value(e.to_string()))?,
        normals: load("normals")?,
        sharp_edge: serde_json::from_value(field("sharpEdges"))
            .map_err(|e| ShimError::value(e.to_string()))?,
        sharp_face: serde_json::from_value(field("sharpFaces"))
            .map_err(|e| ShimError::value(e.to_string()))?,
        material_indices: serde_json::from_value(field("materialIndices"))
            .map_err(|e| ShimError::value(e.to_string()))?,
        custom_normals: serde_json::from_value::<Option<Vec<[f32; 3]>>>(field("customNormals"))
            .ok()
            .flatten()
            .map(|v| CustomNormals::Float(MeshDomain::Corner, v)),
        ..Default::default()
    };
    let mut m = m;
    if m.face_offsets.first().copied().unwrap_or(0) != 0
        || m.face_offsets.last().copied().unwrap_or(0) != m.corner_verts.len() as i32
        || m.face_offsets
            .windows(2)
            .any(|r| r[1].checked_sub(r[0]).is_none_or(|n| n < 3))
        || matches!(&m.custom_normals,Some(CustomNormals::Float(_,v)) if v.len()!=m.corner_verts.len())
        || m.corner_verts
            .iter()
            .any(|&v| v < 0 || v as usize >= m.positions.len())
        || m.corner_edges.len() != m.corner_verts.len()
        || m.corner_edges
            .iter()
            .any(|&v| v < 0 || v as usize >= m.edges.len())
        || m.edges
            .iter()
            .flatten()
            .any(|&v| v < 0 || v as usize >= m.positions.len())
    {
        return Err(ShimError::value("invalid temporary mesh topology"));
    }
    let maps: Vec<(String, Vec<[f32; 2]>)> = match raw.get("uvs") {
        Some(maps) => serde_json::from_value(maps.clone())
            .map_err(|e| ShimError::value(e.to_string()))?,
        None => Vec::new(),
    };
    for (name, values) in maps {
        if values.len() != m.corner_verts.len() {
            return Err(ShimError::value("invalid temporary mesh UV count"));
        }
        m.uv_maps.push(Float2Attribute {
            name,
            domain: MeshDomain::Corner,
            values: values.into(),
        });
    }
    m.normals = ba_blend::mesh::vertex_normals(
        &m.positions,
        &m.corner_verts,
        &m.face_offsets,
        m.custom_normals.as_ref(),
    )
    .map_err(|e| ShimError::value(e.to_string()))?.into();
    Ok(m)
}
fn comparison_snapshot(raw: &Value) -> Rna<ba_core::bmesh::Mesh> {
    use ba_core::bmesh::attrs::{AttrElem, CornerDomainAttr, DomainAttr, EdgeDomainAttr};
    let mesh = read_snapshot(raw)?;
    let mut out = ba_core::dom::apimesh::comparison_mesh(&mesh);
    if let Some(attrs) = raw.get("attrs").and_then(Value::as_array) {
        for attr in attrs {
            let row = attr
                .as_array()
                .filter(|a| a.len() == 4)
                .ok_or_else(|| ShimError::value("invalid mesh attribute"))?;
            let name = row[0]
                .as_str()
                .ok_or_else(|| ShimError::value("invalid mesh attribute name"))?
                .to_owned();
            let values = row[3]
                .as_array()
                .ok_or_else(|| ShimError::value("invalid mesh attribute values"))?;
            fn elements<T: serde::de::DeserializeOwned>(
                values: &[Value],
                create: impl Fn(T) -> AttrElem,
            ) -> Rna<Vec<AttrElem>> {
                values
                    .iter()
                    .map(|v| {
                        T::deserialize(v)
                            .map(&create)
                            .map_err(|e| ShimError::value(e.to_string()))
                    })
                    .collect()
            }
            let (data_type, values) = match row[1].as_str() {
                Some("BOOLEAN") => (0, elements(values, AttrElem::Bool)?),
                Some("INT") => (3, elements(values, AttrElem::Int)?),
                Some("FLOAT") => (5, elements(values, AttrElem::Float)?),
                Some("FLOAT2") => (6, elements(values, AttrElem::Float2)?),
                Some("FLOAT_VECTOR") => (7, elements(values, AttrElem::Float3)?),
                Some("FLOAT_COLOR") => (10, elements(values, AttrElem::ColorFloat)?),
                _ => {
                    return Err(ShimError::value(
                        "unsupported mesh attribute comparison type",
                    ));
                }
            };
            let fallback = values
                .first()
                .copied()
                .unwrap_or(AttrElem::Float(0.))
                .zero_like();
            match row[2].as_str() {
                Some("POINT") if values.len() == out.positions.len() => {
                    out.attrs.point_attrs.push(DomainAttr {
                        name,
                        data_type,
                        values,
                    })
                }
                Some("FACE") if values.len() == out.faces.len() => {
                    out.attrs.face_attrs.push(DomainAttr {
                        name,
                        data_type,
                        values,
                    })
                }
                Some("EDGE") if values.len() == out.edges.len() => {
                    out.attrs.edge_attrs.push(EdgeDomainAttr {
                        name,
                        data_type,
                        default: fallback,
                        values: out.edges.iter().copied().zip(values).collect(),
                    })
                }
                Some("CORNER") if values.len() == mesh.corner_verts.len() => {
                    out.attrs.corner_attrs.push(CornerDomainAttr {
                        name,
                        data_type,
                        default: fallback,
                        values: mesh
                            .face_offsets
                            .windows(2)
                            .map(|r| values[r[0] as usize..r[1] as usize].to_vec())
                            .collect(),
                    })
                }
                _ => return Err(ShimError::value("mesh attribute domain length mismatch")),
            }
        }
    }
    Ok(out)
}

fn copy_snapshot(run: &mut Run<'_>, raw: &Value, mut mesh: ba_blend::mesh::Mesh) -> Rna<HostValue> {
    use ba_core::dom::{MeshAttributeDomain as Domain, MeshAttributeType as Type, MeshAttributeValues as Values};
    let name = raw.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()).unwrap_or("Mesh");
    let materials = raw.get("materials").and_then(Value::as_array).into_iter().flatten()
        .map(|value| value.as_f64().map(|id| run.refs.record(id)).transpose())
        .collect::<Rna<Vec<_>>>()?;
    if let Some(active) = raw.get("activeUV").and_then(Value::as_str)
        && let Some(index) = mesh.uv_maps.iter().position(|layer| layer.name == active)
    {
        mesh.uv_maps.swap(0, index);
    }
    if let Some(weights) = raw.get("weights").filter(|value| !value.is_null()) {
        mesh.weights = serde::Deserialize::deserialize(weights).map_err(ShimError::rna_type)?;
    }
    let copied = run.engine.transaction(|engine| {
        let id = engine.mesh_from_polygon_result(name, &mesh, 0, &materials)?;
        if let Some(rows) = raw.get("attrs").and_then(Value::as_array) {
            for row in rows {
                let row = row.as_array().filter(|row| row.len() == 4)
                    .ok_or_else(|| ShimError::value("invalid mesh attribute"))?;
                let name = row[0].as_str().ok_or_else(|| ShimError::value("invalid mesh attribute name"))?;
                let ty = row[1].as_str().and_then(Type::from_name)
                    .ok_or_else(|| ShimError::value("unsupported mesh attribute type"))?;
                let domain = row[2].as_str().and_then(Domain::from_name)
                    .ok_or_else(|| ShimError::value("unsupported mesh attribute domain"))?;
                let values = row[3].as_array().ok_or_else(|| ShimError::value("invalid mesh attribute values"))?;
                if matches!(ty, Type::Int | Type::Bool) {
                    let values = values.iter().map(|value| {
                        value.as_bool().map(i32::from).or_else(|| value.as_i64().and_then(|n| i32::try_from(n).ok()))
                            .ok_or_else(|| ShimError::value("invalid integer mesh attribute value"))
                    }).collect::<Rna<Vec<_>>>()?;
                    engine.mesh_attribute_set(id, name, domain, ty, Values::Ints(&values))?;
                } else {
                    let mut buffer = Vec::with_capacity(values.len() * ty.width());
                    for value in values {
                        let values = if ty.width() == 1 { std::slice::from_ref(value) } else {
                            value.as_array().filter(|row| row.len() == ty.width())
                                .ok_or_else(|| ShimError::value("invalid mesh attribute vector"))?
                        };
                        for value in values {
                            buffer.push(value.as_f64().ok_or_else(|| ShimError::value("invalid mesh attribute number"))? as f32);
                        }
                    }
                    engine.mesh_attribute_set(id, name, domain, ty, Values::Floats(&buffer))?;
                }
            }
        }
        Ok(id)
    })?;
    run.touched = true;
    Ok(wrap_record(run, copied))
}

fn snapshot(args: Vec<HostValue>) -> Host {
    step("Temporary mesh RNA", |run| {
        use ba_blend::mesh::{CustomNormals, MeshDomain};
        let op = text(&args, 1)?;
        let raw = to_json(
            args.first()
                .ok_or_else(|| ShimError::value("expected mesh geometry"))?,
        )?;
        if op == "compare" {
            let get = |value: &Value| -> Rna<_> {
                if let Some(id) = value.as_f64() {
                    run.engine.bmesh_read(run.refs.record(id)?)
                } else {
                    comparison_snapshot(value)
                }
            };
            let second = to_json(
                args.get(2)
                    .ok_or_else(|| ShimError::value("expected another mesh"))?,
            )?;
            let (a, b) = (get(&raw)?, get(&second)?);
            let result = ba_core::dom::apimesh::compare_bmeshes(&a, &b, number(&args, 3)? as f32);
            return Ok(HostValue::String(result.into()));
        }
        let mut m = read_snapshot(&raw)?;
        if op == "copy" {
            return copy_snapshot(run, &raw, m);
        }
        let out = match op.as_str() {
            "triangles" | "triangle_polygons" | "triangulate" => triangle_rows(&m, &op)?,
            "face_geometry_normals" => {
                let normals = m.face_offsets.windows(2).map(|range| {
                    ba_blend::mesh::face_normal(&m.positions, &m.corner_verts[range[0] as usize..range[1] as usize])
                }).collect::<ba_blend::Result<Vec<_>>>()?;
                json!(normals)
            }
            "normals" => json!(api_mesh_normals(&m, &text(&args, 2)?)?),
            "has_custom_normals" => json!(m.custom_normals.is_some()),
            "normals_domain" => json!(api_mesh_normals_domain(&m)),
            "smooth_groups" => json!(api_mesh_smooth_groups(&m, flag(&args, 2), flag(&args, 3))),
            "sharp_from_angle" => json!(ba_core::dom::apimesh::mesh_sharp_from_angle(
                &m,
                value(&args, 2)?
            )?),
            "split" => {
                if let Some(split) = ba_core::dom::mesh_split_mapping(&m) {
                    json!([
                        split.vertex_sources,
                        split.edges,
                        split.edge_sources,
                        split.corner_verts,
                        split.corner_edges
                    ])
                } else {
                    Value::Null
                }
            }
            "tangents" => {
                let name = text(&args, 2)?;
                let name = if name.is_empty() {
                    raw.get("activeUV")
                        .and_then(Value::as_str)
                        .filter(|n| m.uv_map(n).is_some())
                        .unwrap_or_else(|| m.uv_maps.first().map_or("", |m| m.name.as_str()))
                } else {
                    &name
                };
                json!(api_mesh_tangents(&m, name)?)
            }
            "set_normals" => {
                let normals: Vec<[f32; 3]> = value(&args, 2)?;
                let (pairs, sharp) = m
                    .encode_corner_normals(&normals, flag(&args, 3))
                    .map_err(|e| ShimError::value(e.to_string()))?;
                m.custom_normals = Some(CustomNormals::Encoded(MeshDomain::Corner, pairs));
                m.sharp_edge = sharp.into();
                m.decode_corner_normals()
                    .map_err(|e| ShimError::value(e.to_string()))?;
                json!([api_mesh_normals(&m, "CORNER")?, m.sharp_edge])
            }
            _ => return Err(ShimError::invalid("unknown temporary mesh calculation")),
        };
        Ok(HostValue::from_json(&out))
    })
}

fn mesh(args: Vec<HostValue>) -> Host {
    step("Mesh RNA", |run| {
        let h = run.refs.record(number(&args, 0)?)?;
        let op = text(&args, 1)?;
        let e = &mut run.engine;
        let result = match op.as_str() {
            "add_rows" => {
                let domain = MeshAttributeDomain::from_name(text(&args, 2)?.as_str())
                    .ok_or_else(|| ShimError::value("unknown mesh domain"))?;
                let count = index(&args, 3)?;
                e.mesh_add_rows(h, domain, count)?;
                run.touched |= count != 0;
                return Ok(HostValue::Undefined);
            }
            "update" => {
                let record = e.value(h)?;
                let calc_edges = flag(&args, 2) || (record.int("faces_num") != 0 && record.int("edges_num") == 0);
                if calc_edges {
                    let expected = record.int("edges_num");
                    let mesh = e.bmesh_read(h)?;
                    let mut edges = std::collections::HashSet::with_capacity(mesh.edges.len());
                    for [a,b] in &mesh.edges { edges.insert(((*a).min(*b),(*a).max(*b))); }
                    if expected != mesh.edges.len() as i64 || mesh.faces.iter().any(|face| face.pairs().any(|(a,b)| {
                        !edges.contains(&(a.vertex.min(b.vertex),a.vertex.max(b.vertex)))
                    })) {
                        e.bmesh_write(h, &mesh)?;
                        run.touched = true;
                    }
                }
                if calc_edges || !e.update_local_position_viewport() {
                    e.flush_deferred_eval()?;
                }
                return Ok(HostValue::Undefined);
            }
            "validate" => {
                // Blender 5.3 retains but does not use clean_customdata.
                let changed = e.mesh_validate(h,flag(&args,2),!arg(&args,3)||flag(&args,3))?;
                run.touched |= changed;
                json!(changed)
            }
            "triangles" | "triangulate" | "triangle_polygons" => {
                let m = e.mesh_read(h)?;
                if op == "triangulate" {
                    api_mesh_triangles(&m)?;
                    return Ok(HostValue::Undefined);
                }
                triangle_rows(&m, &op)?
            }
            "normals" => json!(api_mesh_normals(&e.mesh_read(h)?, &text(&args, 2)?)?),
            "epoch" => json!(e.doc_generation()),
            "normals_domain" => json!(api_mesh_normals_domain(&e.mesh_read(h)?)),
            "has_custom_normals" => json!(e.mesh_read(h)?.custom_normals.is_some()),
            "weights" => json!(e.mesh_read(h)?.weights),
            "weight_set" => {
                e.apidata_set_vertex_weight(
                    h, index(&args, 2)?, index(&args, 3)?, &value(&args, 4)?,
                )?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "undeformed" => json!(e.api_mesh_undeformed(h, index(&args, 2)?)?),
            "loose_edges" => {
                let mesh = e.mesh_read(h)?;
                let mut loose = vec![true; mesh.edges.len()];
                for i in mesh.corner_edges {
                    if let Some(v) = loose.get_mut(i as usize) {
                        *v = false;
                    }
                }
                json!(loose)
            }
            "tangents" => {
                let named = text(&args, 2)?;
                let mesh = e.mesh_read(h)?;
                let uv = if !named.is_empty() {
                    named.as_str()
                } else {
                    let name = e.value(h)?.string("active_uv_map_attribute");
                    if name.is_empty() {
                        mesh.uv_maps.first().map_or("", |a| a.name.as_str())
                    } else {
                        name
                    }
                };
                json!(api_mesh_tangents(&mesh, uv)?)
            }
            "smooth_groups" => json!(api_mesh_smooth_groups(
                &e.mesh_read(h)?,
                flag(&args, 2),
                flag(&args, 3)
            )),
            "selection" => json!(e.api_mesh_selection(h)?),
            "compare" => json!(e.api_mesh_compare(
                h,
                run.refs.record(number(&args, 2)?)?,
                number(&args, 3)? as f32
            )?),
            "texspace" => {
                let (auto, location, size) = e.api_mesh_texspace(h)?;
                match text(&args, 2)?.as_str() {
                    "auto_texspace" => json!(auto),
                    "texspace_location" => json!(location),
                    _ => json!(size),
                }
            }
            "texspace_set" => {
                e.api_mesh_set_texspace(h, &text(&args, 2)?, value(&args, 3)?)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "flip" => {
                e.api_mesh_flip(
                    h,
                    if arg(&args, 2) {
                        Some(index(&args, 2)?)
                    } else {
                        None
                    },
                )?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "split" => {
                e.api_mesh_split(h)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "clear" => {
                e.api_mesh_clear(h)?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "transform" => {
                e.api_mesh_transform(h, mat4(&args, 2)?, flag(&args, 3))?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "sharp_from_angle" => {
                e.api_mesh_sharp_from_angle(
                    h,
                    (number(&args, 2)? as f32).clamp(0., std::f32::consts::PI),
                )?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "set_normals" => {
                let rows: Vec<[f32; 3]> = value(&args, 2)?;
                e.api_mesh_set_custom_normals(h, &rows, flag(&args, 3))?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            _ => return Err(ShimError::invalid("unknown mesh RNA operation")),
        };
        Ok(HostValue::from_json(&result))
    })
}

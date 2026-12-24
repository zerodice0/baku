use super::{
    Geometry,
    reader::{at, token},
    shading,
};
use crate::native_assets_ops::model::Mesh;
use openusd::{
    usd::{Prim, TimeCode},
    vt::Value,
};

pub(super) fn tuples(value: Value) -> Option<(usize, Vec<f32>)> {
    macro_rules! vectors {
        ($values:ident, $($axis:ident),+) => {{
            let width = [$({ let _ = stringify!($axis); 0_u8 }),+].len();
            (width, $values.into_iter().flat_map(|v| [$(v.$axis as f32),+]).collect())
        }};
    }
    macro_rules! halves {
        ($values:ident, $($axis:ident),+) => {{
            let width = [$({ let _ = stringify!($axis); 0_u8 }),+].len();
            (width, $values.into_iter().flat_map(|v| [$(v.$axis.to_f32()),+]).collect())
        }};
    }
    Some(match value {
        Value::FloatVec(v) => (1, v),
        Value::DoubleVec(v) => (1, v.into_iter().map(|v| v as f32).collect()),
        Value::IntVec(v) => (1, v.into_iter().map(|v| v as f32).collect()),
        Value::HalfVec(v) => (1, v.into_iter().map(|v| v.to_f32()).collect()),
        Value::Vec2fVec(v) => vectors!(v, x, y),
        Value::Vec2dVec(v) => vectors!(v, x, y),
        Value::Vec2hVec(v) => halves!(v, x, y),
        Value::Vec2iVec(v) => vectors!(v, x, y),
        Value::Vec3fVec(v) => vectors!(v, x, y, z),
        Value::Vec3dVec(v) => vectors!(v, x, y, z),
        Value::Vec3hVec(v) => halves!(v, x, y, z),
        Value::Vec3iVec(v) => vectors!(v, x, y, z),
        Value::Vec4fVec(v) => vectors!(v, x, y, z, w),
        Value::Vec4dVec(v) => vectors!(v, x, y, z, w),
        Value::Vec4hVec(v) => halves!(v, x, y, z, w),
        Value::Vec4iVec(v) => vectors!(v, x, y, z, w),
        _ => return None,
    })
}

fn corners(
    mesh: &Mesh,
    width: usize,
    values: &[f32],
    indices: Option<&[i32]>,
    interpolation: &str,
) -> Result<Vec<f32>, &'static str> {
    let domain_size = match interpolation {
        "constant" => 1,
        "uniform" => mesh.face_count(),
        "vertex" | "varying" => mesh.positions.len(),
        "faceVarying" => mesh.corners.len(),
        _ => return Err("unknown primvar interpolation"),
    };
    if indices.map_or(values.len() / width, <[i32]>::len) != domain_size {
        return Err("primvar has the wrong number of values or indices for its interpolation");
    }
    let mut out = Vec::with_capacity(mesh.corners.len() * width);
    for (face, range) in mesh.faces().enumerate() {
        for corner in range {
            let index = match interpolation {
                "constant" => 0,
                "uniform" => face,
                "vertex" | "varying" => mesh.corners[corner] as usize,
                _ => corner,
            };
            let index = if let Some(i) = indices {
                usize::try_from(i[index]).ok()
            } else {
                Some(index)
            };
            let array = index
                .and_then(|i| {
                    values.get(i.checked_mul(width)?..i.checked_add(1)?.checked_mul(width)?)
                })
                .ok_or("primvar index is out of range")?;
            out.extend_from_slice(array);
        }
    }
    Ok(out)
}

fn interpolation(prim: &Prim, key: &str, default: &'static str) -> Result<String, String> {
    prim.attribute(key)
        .metadata::<openusd::tf::Token>("interpolation")
        .map(|value| value.map_or_else(|| default.into(), |t| t.as_str().to_owned()))
        .map_err(|e| format!("{}.{key}: {e}", prim.path()))
}

fn primvar(
    prim: &Prim,
    key: &str,
    value: Value,
    time: TimeCode,
    mesh: &Mesh,
) -> Result<Option<(usize, Vec<f32>)>, String> {
    let Some((width, values)) = tuples(value) else {
        return Ok(None);
    };
    let default = if key == "normals" {
        "vertex"
    } else {
        "constant"
    };
    let interpolation = interpolation(prim, key, default)?;
    let indices = prim
        .attribute(format!("{key}:indices"))
        .get_at::<Vec<i32>>(time)
        .map_err(|e| e.to_string())?;
    let corners = corners(mesh, width, &values, indices.as_deref(), &interpolation)
        .map_err(|e| format!("{}.{key}: {e}", prim.path()))?;
    Ok(Some((width, corners)))
}

pub(super) fn points(prim: &Prim, time: TimeCode, metres: f64) -> Result<Vec<[f32; 3]>, String> {
    let Some(value) = at(prim, "points", time)? else {
        return Ok(Vec::new());
    };
    let rescale = |x, y, z| {
        [
            (x * metres) as f32,
            (y * metres) as f32,
            (z * metres) as f32,
        ]
    };
    let points = match value {
        Value::Vec3dVec(points) if points.len() <= 16_000_000 => {
            points.into_iter().map(|p| rescale(p.x, p.y, p.z)).collect()
        }
        Value::Vec3fVec(points) if points.len() <= 16_000_000 => points
            .into_iter()
            .map(|p| rescale(p.x.into(), p.y.into(), p.z.into()))
            .collect(),
        Value::Vec3hVec(points) if points.len() <= 16_000_000 => points
            .into_iter()
            .map(|p| rescale(p.x.to_f64(), p.y.to_f64(), p.z.to_f64()))
            .collect(),
        _ => {
            return Err(format!(
                "{}.points: invalid or oversized point3 array",
                prim.path()
            ));
        }
    };
    Ok(points)
}

pub(super) fn widths(
    prim: &Prim,
    time: TimeCode,
    metres: f64,
    counts: &[usize],
) -> Result<Vec<f32>, String> {
    let Some(value) = at(prim, "widths", time)? else {
        return Ok(Vec::new());
    };
    let Some((1, values)) = tuples(value) else {
        return Err(format!("{}.widths: expected scalar array", prim.path()));
    };
    let mode = interpolation(prim, "widths", "vertex")?;
    let size: usize = counts.iter().sum();
    let scale = |v: f32| (f64::from(v) * metres) as f32;
    Ok(match mode.as_str() {
        "constant" if values.len() == 1 => vec![scale(values[0]); size],
        "uniform" if values.len() == counts.len() => counts
            .iter()
            .zip(values)
            .flat_map(|(&count, v)| std::iter::repeat_n(scale(v), count))
            .collect(),
        "vertex" | "varying" if values.len() == size => values.into_iter().map(scale).collect(),
        _ => {
            return Err(format!(
                "{}.widths: wrong sample count for {mode}",
                prim.path()
            ));
        }
    })
}

pub(super) fn read(
    prim: &Prim,
    time: TimeCode,
    metres: f64,
    name: &str,
    kind: &str,
    materials: &mut shading::Materials<'_>,
    model: &mut crate::native_assets_ops::model::Model,
) -> Result<(Mesh, Geometry), String> {
    let mut mesh = Mesh::named(name);
    mesh.positions = points(prim, time, metres)?;
    let mut geometry = Geometry::Polygon { subdivision: None };
    let path = prim.path();
    if kind == "Mesh" {
        let counts = prim
            .attribute("faceVertexCounts")
            .get_at::<Vec<i32>>(time)
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        let indices = prim
            .attribute("faceVertexIndices")
            .get_at::<Vec<i32>>(time)
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        if indices.len() > 32_000_000 {
            return Err(format!("{path}: too many polygon corners"));
        }
        if indices
            .iter()
            .any(|&i| i < 0 || i as usize >= mesh.positions.len())
        {
            return Err(format!("{path}: face vertex index out of range"));
        }
        let mut offsets = Vec::with_capacity(counts.len() + 1);
        if !counts.is_empty() {
            offsets.push(0);
        }
        for count in counts {
            let end = usize::try_from(count)
                .ok()
                .and_then(|c| (offsets.last().copied().unwrap_or(0) as usize).checked_add(c))
                .filter(|&end| end <= indices.len())
                .ok_or_else(|| format!("{path}: invalid faceVertexCounts"))?;
            offsets.push(end as u32);
        }
        if offsets.last().copied().unwrap_or(0) as usize != indices.len() {
            return Err(format!(
                "{path}: faceVertexCounts does not match faceVertexIndices"
            ));
        }
        mesh.face_offsets = offsets;
        mesh.corners = indices.into_iter().map(|i| i as u32).collect();

        let scheme =
            token(prim, "subdivisionScheme", time)?.unwrap_or_else(|| "catmullClark".into());
        geometry = Geometry::Polygon {
            subdivision: match scheme.as_str() {
                "none" => None,
                "catmullClark" => Some("CATMULL_CLARK"),
                "bilinear" => Some("SIMPLE"),
                _ => {
                    model.warnings.push(format!(
                        "{path}: subdivision scheme '{scheme}' is not imported"
                    ));
                    None
                }
            },
        };
        for key in [
            "holeIndices",
            "cornerIndices",
            "creaseIndices",
            "faceVaryingLinearInterpolation",
            "interpolateBoundary",
            "triangleSubdivisionRule",
        ] {
            if prim
                .attribute(key)
                .has_authored_value()
                .map_err(|e| e.to_string())?
            {
                model.warnings.push(format!(
                    "{path}: subdivision attribute '{key}' is not imported"
                ));
            }
        }
        let mut alpha = Vec::new();
        let mut opacity_present = false;
        let mut seen = std::collections::HashSet::new();
        let mut owner = Some(prim.clone());
        while let Some(p) = owner {
            let is_local = p.path() == prim.path();
            for attr in p
                .authored_attributes_in_namespace("primvars")
                .map_err(|e| e.to_string())?
            {
                let key = attr.name();
                let Some(name) = key.strip_prefix("primvars:") else {
                    continue;
                };
                if name.ends_with(":indices") || name.starts_with("skel:") {
                    continue;
                }
                if !is_local && interpolation(&p, key, "constant")? != "constant" {
                    continue;
                }
                if !seen.insert(name.to_owned()) {
                    continue;
                }
                let Some(value) = at(&p, key, time)? else {
                    continue;
                };
                let ty = attr.type_name().map_err(|e| e.to_string())?;
                let ty = ty.as_ref().map_or("", |ty| ty.as_str());
                let is_uv = ty.starts_with("texCoord2") || matches!(name, "st" | "UVMap");
                let Some((width, values)) = primvar(&p, key, value, time, &mesh)? else {
                    model
                        .warnings
                        .push(format!("{path}: unsupported primvar '{name}'"));
                    continue;
                };
                match (name, width) {
                    ("normals", 3) => {
                        mesh.normals = values.chunks_exact(3).map(|a| [a[0], a[1], a[2]]).collect()
                    }
                    ("displayOpacity", 1) => {
                        alpha = values;
                        opacity_present = true;
                    }
                    ("displayColor", 3) => mesh.colors.push((
                        name.into(),
                        values
                            .chunks_exact(3)
                            .map(|a| [a[0], a[1], a[2], 1.])
                            .collect(),
                    )),
                    (_, 2) if is_uv => {
                        let uv = values.chunks_exact(2).map(|a| [a[0], a[1]]).collect();
                        if name == "st" || name == "UVMap" && mesh.uvs.is_empty() {
                            mesh.uvs = uv;
                        } else {
                            mesh.extra_uvs.push((name.into(), uv));
                        }
                    }
                    (_, 3) if ty.starts_with("color3") => {
                        mesh.colors.push((
                            name.into(),
                            values
                                .chunks_exact(3)
                                .map(|a| [a[0], a[1], a[2], 1.])
                                .collect(),
                        ));
                    }
                    (_, 4) if ty.starts_with("color4") => {
                        mesh.colors.push((
                            name.into(),
                            values
                                .chunks_exact(4)
                                .map(|a| [a[0], a[1], a[2], a[3]])
                                .collect(),
                        ));
                    }
                    _ => mesh.custom_attrs.push((name.into(), width, values)),
                }
            }
            owner = p.parent().filter(|parent| !parent.path().is_abs_root());
        }
        if opacity_present {
            if let Some((_, colors)) = mesh
                .colors
                .iter_mut()
                .find(|(name, _)| name == "displayColor")
            {
                for (c, a) in colors.iter_mut().zip(alpha) {
                    c[3] = a;
                }
            } else {
                mesh.colors.push((
                    "displayColor".into(),
                    alpha.into_iter().map(|a| [1., 1., 1., a]).collect(),
                ));
            }
        }
        if mesh.normals.is_empty()
            && let Some(value) = at(prim, "normals", time)?
        {
            let Some((3, values)) = primvar(prim, "normals", value, time, &mesh)? else {
                return Err(format!("{path}: invalid normals"));
            };
            mesh.normals = values.chunks_exact(3).map(|a| [a[0], a[1], a[2]]).collect();
        }
        if token(prim, "orientation", time)?.as_deref() == Some("leftHanded") {
            for range in mesh.face_offsets.windows(2) {
                let start = range[0] as usize;
                let end = range[1] as usize;
                mesh.corners[start..end].reverse();
                if !mesh.normals.is_empty() {
                    mesh.normals[start..end].reverse();
                }
                if !mesh.uvs.is_empty() {
                    mesh.uvs[start..end].reverse();
                }
                for (_, values) in &mut mesh.extra_uvs {
                    values[start..end].reverse();
                }
                for (_, values) in &mut mesh.colors {
                    values[start..end].reverse();
                }
                for (_, width, values) in &mut mesh.custom_attrs {
                    for b in 0..(end - start) / 2 {
                        for c in 0..*width {
                            values.swap((start + b) * *width + c, (end - b - 1) * *width + c);
                        }
                    }
                }
            }
        }
    } else if kind == "Points" {
        let count = mesh.positions.len();
        geometry = Geometry::Points {
            widths: widths(prim, time, metres, &[count])?,
        };
    } else {
        let curve_type = token(prim, "type", time)?.unwrap_or_else(|| "cubic".into());
        let wrap = token(prim, "wrap", time)?.unwrap_or_else(|| "nonperiodic".into());
        if curve_type != "linear" || !matches!(wrap.as_str(), "nonperiodic" | "periodic") {
            model.warnings.push(format!(
                "{path}: only linear periodic and nonperiodic BasisCurves are imported"
            ));
            mesh.positions.clear();
            return Ok((mesh, geometry));
        }
        let counts = prim
            .attribute("curveVertexCounts")
            .get_at::<Vec<i32>>(time)
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        if counts.iter().any(|&n| n < 2)
            || counts
                .iter()
                .try_fold(0_usize, |sum, &n| sum.checked_add(n as usize))
                != Some(mesh.positions.len())
        {
            return Err(format!("{path}: invalid curveVertexCounts"));
        }
        let sizes: Vec<_> = counts.iter().map(|&n| n as usize).collect();
        geometry = Geometry::Curves {
            counts,
            cyclic: wrap == "periodic",
            widths: widths(prim, time, metres, &sizes)?,
        };
    }
    shading::bind(prim, time, &mut mesh, materials, model)?;
    for key in if kind == "Mesh" {
        &[][..]
    } else {
        &["points", "widths"][..]
    } {
        if prim
            .attribute(*key)
            .num_time_samples()
            .map_err(|e| e.to_string())?
            > 1
        {
            model.warnings.push(format!(
                "{path}: animated geometry is sampled at the initial frame"
            ));
            break;
        }
    }
    Ok((mesh, geometry))
}

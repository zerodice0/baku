use super::reader::{at, scalar, vec3};
use glam::{DMat4, DQuat, DVec3};
use openusd::{
    usd::{Prim, TimeCode},
    vt::Value,
};

pub(super) fn order(prim: &Prim, time: TimeCode) -> Result<Vec<openusd::tf::Token>, String> {
    prim.attribute("xformOpOrder")
        .get_at(time)
        .map(|v| v.unwrap_or_default())
        .map_err(|e| format!("{}.xformOpOrder: {e}", prim.path()))
}

fn operation(name: &str, value: Value) -> Option<DMat4> {
    let rotate = |axis, angle: f64| match axis {
        b'X' => DMat4::from_rotation_x(angle.to_radians()),
        b'Y' => DMat4::from_rotation_y(angle.to_radians()),
        _ => DMat4::from_rotation_z(angle.to_radians()),
    };
    Some(match name {
        "transform" => match value {
            // Gf matrices use row vectors; their storage is our column matrix.
            Value::Matrix4d(m) => DMat4::from_cols_array(&m.0),
            _ => return None,
        },
        "translate" => DMat4::from_translation(vec3(value)?.into()),
        "scale" => DMat4::from_scale(vec3(value)?.into()),
        "translateX" | "translateY" | "translateZ" | "scaleX" | "scaleY" | "scaleZ" => {
            let axis = (*name.as_bytes().last()? - b'X') as usize;
            let v = scalar(value)?;
            if name.starts_with("translate") {
                let mut xyz = [0.; 3];
                xyz[axis] = v;
                DMat4::from_translation(DVec3::from_array(xyz))
            } else {
                let mut xyz = [1.; 3];
                xyz[axis] = v;
                DMat4::from_scale(DVec3::from_array(xyz))
            }
        }
        "orient" => {
            let q = match value {
                Value::Quatd(q) => DQuat::from_xyzw(q.x, q.y, q.z, q.w),
                Value::Quatf(q) => DQuat::from_xyzw(q.x.into(), q.y.into(), q.z.into(), q.w.into()),
                Value::Quath(q) => {
                    DQuat::from_xyzw(q.x.to_f64(), q.y.to_f64(), q.z.to_f64(), q.w.to_f64())
                }
                _ => return None,
            };
            if !q.is_finite() || q.length_squared() == 0. {
                return None;
            }
            DMat4::from_quat(q.normalize())
        }
        "rotateX" | "rotateY" | "rotateZ" => rotate(name.as_bytes()[6], scalar(value)?),
        "rotateXYZ" | "rotateXZY" | "rotateYXZ" | "rotateYZX" | "rotateZXY" | "rotateZYX" => {
            let xyz = vec3(value)?;
            name.as_bytes()[6..]
                .iter()
                .fold(DMat4::IDENTITY, |m, &axis| {
                    rotate(axis, xyz[(axis - b'X') as usize]) * m
                })
        }
        _ => return None,
    })
}

pub(super) fn local(prim: &Prim, time: TimeCode) -> Result<(DMat4, bool), String> {
    let order = order(prim, time)?;
    let reset = order
        .iter()
        .rposition(|op| op.as_str() == "!resetXformStack!");
    let mut transform = DMat4::IDENTITY;
    for op in &order[reset.map_or(0, |i| i + 1)..] {
        let (name, inverse) = op
            .as_str()
            .strip_prefix("!invert!")
            .map_or((op.as_str(), false), |op| (op, true));
        let kind = name
            .strip_prefix("xformOp:")
            .and_then(|op| op.split(':').next())
            .ok_or_else(|| format!("{}: invalid xformOpOrder entry '{op}'", prim.path()))?;
        let value = at(prim, name, time)?.ok_or_else(|| {
            format!(
                "{}: USD transform operation '{name}' has no value",
                prim.path()
            )
        })?;
        let mut matrix = operation(kind, value).ok_or_else(|| {
            format!(
                "{}: unsupported or invalid USD transform operation '{name}'",
                prim.path()
            )
        })?;
        if inverse {
            if matrix.determinant() == 0. {
                return Err(format!(
                    "{}: inverse of a singular USD transform '{name}'",
                    prim.path()
                ));
            }
            matrix = matrix.inverse();
        }
        transform *= matrix;
    }
    if !transform.is_finite()
        || transform.x_axis.w != 0.
        || transform.y_axis.w != 0.
        || transform.z_axis.w != 0.
        || transform.w_axis.w != 1.
    {
        return Err(format!("{}: invalid affine USD transform", prim.path()));
    }
    Ok((transform, reset.is_some()))
}

pub(super) fn convert(mut transform: DMat4, metres: f64, axis: DMat4, root: bool) -> glam::Mat4 {
    transform.w_axis = (transform.w_axis.truncate() * metres).extend(1.);
    if root {
        transform = axis * transform;
    }
    transform.as_mat4()
}

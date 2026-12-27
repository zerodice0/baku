//! `UsdGeomXformable` transforms, shared by the importer and the Transform
//! Cache constraint.
use glam::{DMat4, DQuat, DVec3};
use openusd::{
    usd::{Prim, TimeCode},
    vt::Value,
};
use std::path::Path;

/// Whether the type derives from `UsdGeomImageable`.
pub fn imageable(type_name: &str) -> bool {
    matches!(
        type_name,
        "Xform" | "Scope" | "Mesh" | "Points" | "BasisCurves" | "NurbsCurves" | "HermiteCurves" | "NurbsPatch"
            | "TetMesh" | "Cube" | "Sphere" | "Cylinder" | "Cylinder_1" | "Cone" | "Capsule" | "Capsule_1"
            | "Plane" | "PointInstancer" | "Camera" | "SkelRoot" | "Skeleton" | "SphereLight" | "DiskLight"
            | "RectLight" | "CylinderLight" | "PortalLight" | "DistantLight" | "GeometryLight" | "DomeLight"
            | "DomeLight_1" | "PluginLight" | "Volume" | "OpenVDBAsset" | "Field3DAsset"
            | "ParticleField3DGaussianSplat" | "LightFilter" | "PluginLightFilter"
    )
}

pub fn xformable(type_name: &str) -> bool {
    imageable(type_name) && type_name != "Scope"
}

fn order(prim: &Prim, time: TimeCode) -> Result<Vec<String>, String> {
    let value = prim
        .attribute("xformOpOrder")
        .get_at::<Value>(time)
        .map_err(|e| format!("{}.xformOpOrder: {e}", prim.path()))?;
    Ok(match value {
        Some(Value::TokenVec(v)) => v.into_iter().map(|t| t.as_str().to_owned()).collect(),
        _ => Vec::new(),
    })
}

/// `GetOrderedXformOps`: the ops after the last `!resetXformStack!`.
fn ops(order: &[String]) -> &[String] {
    let reset = order.iter().rposition(|op| op == "!resetXformStack!");
    &order[reset.map_or(0, |i| i + 1)..]
}

pub fn has_ops(prim: &Prim, time: TimeCode) -> Result<bool, String> {
    Ok(!ops(&order(prim, time)?).is_empty())
}

pub fn resets_stack(prim: &Prim, time: TimeCode) -> Result<bool, String> {
    Ok(order(prim, time)?.iter().any(|op| op == "!resetXformStack!"))
}

fn scalar(value: &Value) -> Option<f64> {
    Some(match value {
        Value::Float(v) => f64::from(*v),
        Value::Double(v) => *v,
        Value::Half(v) => v.to_f64(),
        _ => return None,
    })
}

fn vec3(value: &Value) -> Option<[f64; 3]> {
    Some(match value {
        Value::Vec3f(v) => [v.x.into(), v.y.into(), v.z.into()],
        Value::Vec3d(v) => [v.x, v.y, v.z],
        Value::Vec3h(v) => [v.x.to_f64(), v.y.to_f64(), v.z.to_f64()],
        _ => return None,
    })
}

fn operation(name: &str, value: &Value) -> Option<DMat4> {
    let rotate = |axis, angle: f64| match axis {
        b'X' => DMat4::from_rotation_x(angle.to_radians()),
        b'Y' => DMat4::from_rotation_y(angle.to_radians()),
        _ => DMat4::from_rotation_z(angle.to_radians()),
    };
    Some(match name {
        // Gf matrices use row vectors; their storage is our column matrix.
        "transform" => match value {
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
                Value::Quath(q) => DQuat::from_xyzw(q.x.to_f64(), q.y.to_f64(), q.z.to_f64(), q.w.to_f64()),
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
                .fold(DMat4::IDENTITY, |m, &axis| rotate(axis, xyz[(axis - b'X') as usize]) * m)
        }
        _ => return None,
    })
}

/// `GetLocalTransformation` at `time`, and whether it might vary over time.
/// An op without a value is the identity, as USD composes it.
pub fn local_transform(prim: &Prim, time: TimeCode) -> Result<(DMat4, bool), String> {
    let order = order(prim, time)?;
    let mut transform = DMat4::IDENTITY;
    let mut varying = false;
    for op in ops(&order) {
        let (name, inverse) = op
            .strip_prefix("!invert!")
            .map_or((op.as_str(), false), |op| (op, true));
        let Some(kind) = name.strip_prefix("xformOp:").and_then(|op| op.split(':').next()) else {
            continue;
        };
        let attr = prim.attribute(name);
        varying |= attr.num_time_samples().is_ok_and(|n| n > 1);
        let value = attr
            .get_at::<Value>(time)
            .map_err(|e| format!("{}.{name}: {e}", prim.path()))?;
        let Some(mut matrix) = value.and_then(|v| operation(kind, &v)) else {
            continue;
        };
        if inverse {
            if matrix.determinant() == 0. {
                continue;
            }
            matrix = matrix.inverse();
        }
        transform *= matrix;
    }
    Ok((if transform.is_finite() { transform } else { DMat4::IDENTITY }, varying))
}

/// `USD_get_transform`: the local matrix of the prim at `object_path`, with the
/// cache scale and the stage's up axis applied when it has no Xformable
/// ancestor.
pub fn read_composed_transform(
    bytes: Vec<u8>,
    origin: &Path,
    load: &impl Fn(&str) -> Result<Vec<u8>, String>,
    object_path: &str,
    time: f64,
    scale: f64,
) -> Result<DMat4, String> {
    super::with_stage(bytes, origin, load, |stage, _| {
        let prim = stage.prim(object_path).map_err(|e| e.to_string())?;
        let type_of = |p: &Prim| -> Result<String, String> {
            Ok(p.type_name()
                .map_err(|e| e.to_string())?
                .map(|t| t.as_str().to_owned())
                .unwrap_or_default())
        };
        let kind = type_of(&prim)?;
        if !xformable(&kind) {
            return Err(format!("'{object_path}' is not an Xformable prim"));
        }
        let (mut matrix, _) = local_transform(&prim, TimeCode::new(time))?;
        let mut parent = prim.parent();
        while let Some(p) = parent.filter(|p| !p.path().is_abs_root()) {
            if xformable(&type_of(&p)?) {
                return Ok(matrix);
            }
            parent = p.parent();
        }
        matrix = DMat4::from_scale(DVec3::splat(scale)) * matrix;
        let up = stage.stage_metadata("upAxis").map_err(|e| e.to_string())?;
        if !matches!(&up, Some(Value::Token(t)) if t.as_str() == "Z") {
            matrix = DMat4::from_rotation_x(std::f64::consts::FRAC_PI_2) * matrix;
        }
        Ok(matrix)
    })
}

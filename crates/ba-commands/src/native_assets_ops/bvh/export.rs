use super::{DMat3, DVec3, EulerRot, Handle, NativeEngine, ShimError};
use ba_protocol::{CommandError, ErrorCode};
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use std::fmt::Write as _;

pub(super) fn euler_order(order: &str) -> Option<EulerRot> {
    Some(match order {
        "XYZ" => EulerRot::XYZ,
        "XZY" => EulerRot::XZY,
        "YXZ" => EulerRot::YXZ,
        "YZX" => EulerRot::YZX,
        "ZXY" => EulerRot::ZXY,
        "ZYX" => EulerRot::ZYX,
        _ => return None,
    })
}

// The stock add-on uses Python mathutils, not Blender's SIMD rig matrix helpers.
// Matrix @ Matrix rounds products to float, then sums them in double precision.
fn mathutils_mul(a: Mat4, b: Mat4) -> Mat4 {
    let a = a.to_cols_array_2d();
    let b = b.to_cols_array_2d();
    Mat4::from_cols_array_2d(&std::array::from_fn(|col| {
        std::array::from_fn(|row| {
            (f64::from(a[0][row] * b[col][0]) + f64::from(a[1][row] * b[col][1])
                + f64::from(a[2][row] * b[col][2]) + f64::from(a[3][row] * b[col][3])) as f32
        })
    }))
}

// Matrix.inverted() divides the scalar adjugate by the scalar determinant.
fn mathutils_inverse(matrix: Mat4) -> Option<Mat4> {
    const OTHER: [[usize; 3]; 4] = [[1, 2, 3], [0, 2, 3], [0, 1, 3], [0, 1, 2]];
    let m = matrix.to_cols_array_2d();
    let adj: [[f32; 4]; 4] = std::array::from_fn(|col| {
        std::array::from_fn(|row| {
            let [i, j, k] = OTHER[row];
            let [x, y, z] = OTHER[col];
            let minor = m[i][x] * (m[j][y] * m[k][z] - m[k][y] * m[j][z])
                - m[i][y] * (m[j][x] * m[k][z] - m[k][x] * m[j][z])
                + m[i][z] * (m[j][x] * m[k][y] - m[k][x] * m[j][y]);
            if (col + row) % 2 == 0 { minor } else { -minor }
        })
    });
    let det = m[0][0] * adj[0][0] + m[0][1] * adj[1][0]
        + m[0][2] * adj[2][0] + m[0][3] * adj[3][0];
    if det == 0.0 || !det.is_finite() {
        return None;
    }
    let inverse = Mat4::from_cols_array_2d(&adj.map(|column| column.map(|v| v / det)));
    inverse.is_finite().then_some(inverse)
}

pub(super) fn compatible_euler(matrix: DMat3, order: EulerRot, prev: DVec3) -> DVec3 {
    // Blender's matrix-to-Euler conversion uses extrinsic axes and returns two possible
    // solutions. Reverse the intrinsic order, then return angles in channel order.
    let [k, j, i] = match order {
        EulerRot::XYZ => [0, 1, 2],
        EulerRot::XZY => [0, 2, 1],
        EulerRot::YXZ => [1, 0, 2],
        EulerRot::YZX => [1, 2, 0],
        EulerRot::ZXY => [2, 0, 1],
        EulerRot::ZYX => [2, 1, 0],
        _ => unreachable!("BVH supports six Euler orders"),
    };
    let matrix = matrix.as_mat3();
    let m = [matrix.x_axis, matrix.y_axis, matrix.z_axis].map(Vec3::normalize_or_zero);
    let cy = m[i][i].hypot(m[i][j]);
    let (first, second) = if cy > 0.0000375 {
        (
            Vec3::new(
                m[i][j].atan2(m[i][i]),
                (-m[i][k]).atan2(cy),
                m[j][k].atan2(m[k][k]),
            ),
            Vec3::new(
                (-m[i][j]).atan2(-m[i][i]),
                (-m[i][k]).atan2(-cy),
                (-m[j][k]).atan2(-m[k][k]),
            ),
        )
    } else {
        let first = Vec3::new(0.0, (-m[i][k]).atan2(cy), (-m[k][j]).atan2(m[j][j]));
        (first, first)
    };
    let prev = prev.as_vec3();
    let compatible = |angles: Vec3| {
        let mut angles = if (i + 1) % 3 == j { angles } else { -angles };
        let mut delta = angles - prev;
        use std::f32::consts::{FRAC_PI_2, PI, TAU};
        for i in 0..3 {
            if delta[i].abs() > PI {
                angles[i] -= delta[i].signum() * (delta[i].abs() / TAU + 0.5).floor() * TAU;
                delta[i] = angles[i] - prev[i];
            }
        }
        for i in 0..3 {
            if f64::from(delta[i].abs()) > std::f64::consts::PI
                && delta[(i + 1) % 3].abs() < FRAC_PI_2
                && delta[(i + 2) % 3].abs() < FRAC_PI_2
            {
                angles[i] -= delta[i].signum() * TAU;
            }
        }
        angles
    };
    let first = compatible(first);
    let second = compatible(second);
    if (second - prev).abs().element_sum() < (first - prev).abs().element_sum() {
        second.as_dvec3()
    } else {
        first.as_dvec3()
    }
}

pub(super) struct Options<'a> {
    pub frames: std::ops::RangeInclusive<i32>,
    pub scale: f32,
    pub root_transform_only: bool,
    pub rotate_mode: &'a str,
    pub sort_children: bool,
}

struct Bone {
    name: String,
    head: Vec3,
    tail: Vec3,
    rest: Mat4,
    inverse_rest: Mat4,
    order: String,
    rotation: EulerRot,
    skip_position: bool,
    parent: Option<usize>,
    children: Vec<usize>,
}

fn offset(out: &mut String, indent: &str, v: Vec3, scale: f32) {
    let v = v * scale;
    let _ = writeln!(out, "{indent}\tOFFSET {:.6} {:.6} {:.6}", v.x, v.y, v.z);
}

fn emit(
    bones: &[Bone],
    index: usize,
    depth: usize,
    scale: f32,
    order: &mut Vec<usize>,
    out: &mut String,
) {
    order.push(index);
    let bone = &bones[index];
    let indent = "\t".repeat(depth);
    let kind = if depth == 0 { "ROOT" } else { "JOINT" };
    let _ = writeln!(out, "{indent}{kind} {}\n{indent}{{", bone.name);
    let local = bone
        .parent
        .map_or(bone.head, |parent| bone.head - bones[parent].head);
    offset(out, &indent, local, scale);
    let prefix = if bone.skip_position {
        "3"
    } else {
        "6 Xposition Yposition Zposition"
    };
    let [a, b, c]: [u8; 3] = bone
        .order
        .as_bytes()
        .try_into()
        .expect("validated BVH rotation order");
    let _ = writeln!(
        out,
        "{indent}\tCHANNELS {prefix} {}rotation {}rotation {}rotation",
        a as char, b as char, c as char
    );
    if bone.children.is_empty() {
        let _ = writeln!(out, "{indent}\tEnd Site\n{indent}\t{{");
        offset(out, &format!("{indent}\t"), bone.tail - bone.head, scale);
        let _ = writeln!(out, "{indent}\t}}");
    } else {
        for &child in &bone.children {
            emit(bones, child, depth + 1, scale, order, out);
        }
    }
    let _ = writeln!(out, "{indent}}}");
}

pub(super) fn write(
    engine: &NativeEngine,
    object: Handle,
    options: Options<'_>,
) -> Result<String, CommandError> {
    let invalid = |message: &str| CommandError::new(ErrorCode::ValidationError, message);
    let armature = engine
        .ptr(object, "data")
        .map_err(ShimError::command_error)?
        .ok_or_else(|| invalid("Armature has no data"))?;
    let handles = engine.bones(armature).map_err(ShimError::command_error)?;
    if handles.is_empty() {
        return Err(invalid("Armature has no bones"));
    }
    let indices: HashMap<_, _> = handles
        .iter()
        .enumerate()
        .map(|(i, h)| (h.old(), i))
        .collect();
    let pose = engine
        .ptr(object, "pose")
        .map_err(ShimError::command_error)?;
    let mut modes = HashMap::new();
    if options.rotate_mode == "NATIVE"
        && let Some(pose) = pose
    {
        for channel in engine
            .collection_items(pose, "bones")
            .map_err(ShimError::command_error)?
        {
            let value = engine.value(channel).map_err(ShimError::command_error)?;
            let mode = engine
                .get_json(channel, "rotation_mode")
                .map_err(ShimError::command_error)?;
            modes.insert(value.string("name").to_owned(), mode);
        }
    }
    let mut bones = Vec::with_capacity(handles.len());
    let mut roots = Vec::new();
    for (i, handle) in handles.into_iter().enumerate() {
        let (head, tail, _, _, connected, parent) = engine
            .edit_bone_info(handle)
            .map_err(ShimError::command_error)?;
        let value = engine.value(handle).map_err(ShimError::command_error)?;
        let name = value.string("name").to_owned();
        let parent = parent.and_then(|p| indices.get(&p.old()).copied());
        let mode = if options.rotate_mode == "NATIVE" {
            modes
                .get(&name)
                .and_then(serde_json::Value::as_str)
                .unwrap_or("XYZ")
                .to_owned()
        } else {
            options.rotate_mode.to_owned()
        };
        let (order, rotation) =
            euler_order(&mode).map_or(("XYZ".to_owned(), EulerRot::XYZ), |order| (mode, order));
        let rest = Mat4::from_cols_array(&value.floats("arm_mat"));
        let bone = Bone {
            name,
            head: Vec3::from_array(head),
            tail: Vec3::from_array(tail),
            rest,
            inverse_rest: mathutils_inverse(rest).ok_or_else(|| invalid("Singular BVH bone rest matrix"))?,
            order,
            rotation,
            skip_position: parent.is_some() && (connected || options.root_transform_only),
            parent,
            children: Vec::new(),
        };
        if parent.is_none() {
            roots.push(i);
        }
        bones.push(bone);
    }
    for index in 0..bones.len() {
        if let Some(parent) = bones[index].parent {
            bones[parent].children.push(index);
        }
    }
    if options.sort_children {
        let names: Vec<_> = bones.iter().map(|b| b.name.clone()).collect();
        for bone in &mut bones {
            bone.children.sort_by(|&a, &b| names[a].cmp(&names[b]));
        }
        roots.sort_by(|&a, &b| names[a].cmp(&names[b]));
    }
    let mut out = String::from("HIERARCHY\n");
    let mut order = Vec::with_capacity(bones.len());
    if roots.len() == 1 {
        emit(&bones, roots[0], 0, options.scale, &mut order, &mut out);
    } else {
        let key = (0..)
            .map(|i| format!("__{i}"))
            .find(|key| !bones.iter().any(|b| b.name == *key))
            .unwrap();
        let _ = writeln!(out, "ROOT {key}\n{{\n\tOFFSET 0.0 0.0 0.0\n\tCHANNELS 0");
        for root in roots {
            emit(&bones, root, 1, options.scale, &mut order, &mut out);
        }
        let _ = writeln!(out, "}}");
    }
    let scene = engine.active_scene().map_err(ShimError::command_error)?;
    let fps = engine
        .get_json(scene, "render.fps")
        .map_err(ShimError::command_error)?
        .as_f64()
        .unwrap_or(24.0);
    let fps_base = engine
        .get_json(scene, "render.fps_base")
        .map_err(ShimError::command_error)?
        .as_f64()
        .unwrap_or(1.0);
    let count = (i64::from(*options.frames.end()) - i64::from(*options.frames.start()) + 1).max(0);
    let _ = writeln!(
        out,
        "MOTION\nFrames: {count}\nFrame Time: {:.6}",
        fps_base / fps
    );
    let mut prev = vec![DVec3::ZERO; bones.len()];
    let sample = engine.pose_sampler(object).map_err(ShimError::command_error)?;
    options.frames.into_iter().try_for_each(|frame| {
        let pose = sample(frame as f32).map_err(ShimError::command_error)?;
        let poses: HashMap<_, _> = pose
            .bones
            .iter()
            .map(|b| (b.name.as_str(), b.matrix))
            .collect();
        for &i in &order {
            let b = &bones[i];
            let p = *poses
                .get(b.name.as_str())
                .ok_or_else(|| invalid("Missing evaluated pose bone"))?;
            let transform = if let Some(parent) = b.parent {
                let parent = &bones[parent];
                let inverse_pose = mathutils_inverse(poses[parent.name.as_str()])
                    .ok_or_else(|| invalid("Singular BVH parent pose matrix"))?;
                mathutils_mul(mathutils_mul(parent.rest, inverse_pose), p)
            } else {
                p
            };
            let transform = mathutils_mul(transform, b.inverse_rest);
            let transform = mathutils_mul(
                mathutils_mul(Mat4::from_translation(-b.head), transform),
                Mat4::from_translation(b.head),
            );
            if !b.skip_position {
                let offset = b.parent.map_or(b.head, |parent| b.head - bones[parent].head);
                let d = (transform.w_axis.truncate() + offset) * options.scale;
                let _ = write!(out, "{:.6} {:.6} {:.6} ", d.x, d.y, d.z);
            }
            let rot = compatible_euler(DMat3::from_mat4(transform.as_dmat4()), b.rotation, prev[i]);
            prev[i] = rot;
            let _ = write!(
                out,
                "{:.6} {:.6} {:.6} ",
                rot.x.to_degrees(),
                rot.y.to_degrees(),
                rot.z.to_degrees()
            );
        }
        out.push('\n');
        Ok::<_, CommandError>(())
    })?;
    Ok(out)
}

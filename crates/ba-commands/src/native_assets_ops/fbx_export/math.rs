//! The `mathutils` operations Blender's exporter relies on, in Blender's
//! single precision and with its branch choices.

use glam::{DVec3, Mat3, Mat4, Quat, Vec3, Vec4};

/// `axis_conversion` from (forward `Y`, up `Z`) style axis names; `None` when
/// forward and up lie on one axis.
pub(super) fn axis_conversion(from: (&str, &str), to: (&str, &str)) -> Option<Mat4> {
    if from == to {
        return Some(Mat4::IDENTITY);
    }
    let basis = |(forward, up): (&str, &str)| -> Option<Mat3> {
        let (forward, up) = (axis(forward)?, axis(up)?);
        (forward.dot(up) == 0.0).then(|| Mat3::from_cols(forward, up, forward.cross(up)))
    };
    Some(Mat4::from_mat3(basis(to)? * basis(from)?.transpose()))
}

pub(super) fn axis(name: &str) -> Option<Vec3> {
    Some(match name {
        "X" => Vec3::X,
        "Y" => Vec3::Y,
        "Z" => Vec3::Z,
        "-X" => Vec3::NEG_X,
        "-Y" => Vec3::NEG_Y,
        "-Z" => Vec3::NEG_Z,
        _ => return None,
    })
}

/// `Matrix.inverted_safe`: a singular matrix gets a tiny diagonal first.
pub(super) fn inverted_safe(matrix: Mat4) -> Mat4 {
    let mut matrix = matrix;
    if matrix.determinant() == 0.0 {
        matrix += Mat4::from_diagonal(Vec4::splat(1e-8));
        if matrix.determinant() == 0.0 {
            return Mat4::IDENTITY;
        }
    }
    matrix.inverse()
}

/// `Matrix.median_scale` (`mat3_to_scale`).
pub(super) fn median_scale(matrix: Mat4) -> f32 {
    (Mat3::from_mat4(matrix) * Vec3::splat(3.0f32.sqrt().recip())).length()
}

/// `Matrix.decompose`: location, rotation and scale.
pub(super) fn decompose(matrix: Mat4) -> (Vec3, Quat, Vec3) {
    let linear = Mat3::from_mat4(matrix);
    let lengths = Vec3::new(linear.x_axis.length(), linear.y_axis.length(), linear.z_axis.length());
    let unit = |axis: Vec3, length: f32| if length > 0.0 { axis / length } else { Vec3::ZERO };
    let mut rotation = Mat3::from_cols(
        unit(linear.x_axis, lengths.x),
        unit(linear.y_axis, lengths.y),
        unit(linear.z_axis, lengths.z),
    );
    let mut scale = lengths;
    if rotation.determinant() < 0.0 {
        rotation = rotation * -1.0;
        scale = -scale;
    }
    (matrix.w_axis.truncate(), quat_from_unit(rotation), scale)
}

/// `mat3_normalized_to_quat_fast`.
fn quat_from_unit(m: Mat3) -> Quat {
    let at = |column: usize, row: usize| m.col(column)[row];
    let (w, x, y, z);
    if at(2, 2) < 0.0 {
        if at(0, 0) > at(1, 1) {
            let mut s = 2.0 * (1.0 + at(0, 0) - at(1, 1) - at(2, 2)).max(0.0).sqrt();
            if at(1, 2) < at(2, 1) {
                s = -s;
            }
            x = 0.25 * s;
            let s = 1.0 / s;
            w = (at(1, 2) - at(2, 1)) * s;
            y = (at(0, 1) + at(1, 0)) * s;
            z = (at(2, 0) + at(0, 2)) * s;
        } else {
            let mut s = 2.0 * (1.0 - at(0, 0) + at(1, 1) - at(2, 2)).max(0.0).sqrt();
            if at(2, 0) < at(0, 2) {
                s = -s;
            }
            y = 0.25 * s;
            let s = 1.0 / s;
            w = (at(2, 0) - at(0, 2)) * s;
            x = (at(0, 1) + at(1, 0)) * s;
            z = (at(1, 2) + at(2, 1)) * s;
        }
    } else if at(0, 0) < -at(1, 1) {
        let mut s = 2.0 * (1.0 - at(0, 0) - at(1, 1) + at(2, 2)).max(0.0).sqrt();
        if at(0, 1) < at(1, 0) {
            s = -s;
        }
        z = 0.25 * s;
        let s = 1.0 / s;
        w = (at(0, 1) - at(1, 0)) * s;
        x = (at(2, 0) + at(0, 2)) * s;
        y = (at(1, 2) + at(2, 1)) * s;
    } else {
        let s = 2.0 * (1.0 + at(0, 0) + at(1, 1) + at(2, 2)).max(0.0).sqrt();
        w = 0.25 * s;
        let s = 1.0 / s;
        x = (at(1, 2) - at(2, 1)) * s;
        y = (at(2, 0) - at(0, 2)) * s;
        z = (at(0, 1) - at(1, 0)) * s;
    }
    let q = Quat::from_xyzw(x, y, z, w);
    if q.length_squared() > 0.0 { q.normalize() } else { Quat::IDENTITY }
}

/// `Quaternion.to_euler('XYZ')`, staying close to `previous` when given.
pub(super) fn euler_xyz(rotation: Quat, previous: Option<[f32; 3]>) -> [f32; 3] {
    let m = Mat3::from_quat(rotation);
    let at = |column: usize, row: usize| m.col(column)[row];
    let cy = at(0, 0).hypot(at(0, 1));
    let (mut first, mut second);
    if cy > 16.0 * f32::EPSILON {
        first = [at(1, 2).atan2(at(2, 2)), (-at(0, 2)).atan2(cy), at(0, 1).atan2(at(0, 0))];
        second = [(-at(1, 2)).atan2(-at(2, 2)), (-at(0, 2)).atan2(-cy), (-at(0, 1)).atan2(-at(0, 0))];
    } else {
        first = [(-at(2, 1)).atan2(at(1, 1)), (-at(0, 2)).atan2(cy), 0.0];
        second = first;
    }
    let distance = |angles: [f32; 3], old: [f32; 3]| (0..3).map(|i| (angles[i] - old[i]).abs()).sum::<f32>();
    let old = match previous {
        Some(old) => {
            compatible(&mut first, old);
            compatible(&mut second, old);
            old
        }
        None => [0.0; 3],
    };
    if distance(first, old) > distance(second, old) { second } else { first }
}

/// `compatible_eul`.
fn compatible(angles: &mut [f32; 3], old: [f32; 3]) {
    use std::f32::consts::{FRAC_PI_2, PI, TAU};
    let mut delta = [0.0f32; 3];
    for i in 0..3 {
        delta[i] = angles[i] - old[i];
        if delta[i] > PI {
            angles[i] -= (delta[i] / TAU + 0.5).floor() * TAU;
            delta[i] = angles[i] - old[i];
        } else if delta[i] < -PI {
            angles[i] += (-delta[i] / TAU + 0.5).floor() * TAU;
            delta[i] = angles[i] - old[i];
        }
    }
    for i in 0..3 {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        if delta[i].abs() > PI && delta[j].abs() < FRAC_PI_2 && delta[k].abs() < FRAC_PI_2 {
            angles[i] += if delta[i] > 0.0 { -TAU } else { TAU };
        }
    }
}

pub(super) fn degrees(radians: f32) -> f64 {
    f64::from(radians) * (360.0 / (std::f64::consts::PI * 2.0))
}

pub(super) fn dvec(v: Vec3) -> [f64; 3] {
    [f64::from(v.x), f64::from(v.y), f64::from(v.z)]
}

/// `matrix4_to_array`: column by column, as FBX stores matrices.
pub(super) fn matrix_array(matrix: Mat4) -> [f64; 16] {
    matrix.to_cols_array().map(f64::from)
}

/// A column-major `Matrix @ Vector` in double precision, translation included.
pub(super) fn transform_point(matrix: Mat4, v: [f32; 3]) -> DVec3 {
    let m = matrix.to_cols_array().map(f64::from);
    let v = v.map(f64::from);
    DVec3::new(
        m[0] * v[0] + m[4] * v[1] + m[8] * v[2] + m[12],
        m[1] * v[0] + m[5] * v[1] + m[9] * v[2] + m[13],
        m[2] * v[0] + m[6] * v[1] + m[10] * v[2] + m[14],
    )
}

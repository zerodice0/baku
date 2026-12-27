//! The parts of iTaSC's bundled KDL and its `svd_eigen_HH` that the solver
//! uses. A rotation is a `DMat3` whose columns are the rotated axes.

use glam::{DMat3, DVec3, Mat4, Vec4};
use std::f64::consts::PI;
use std::ops::{Index, IndexMut, Mul};

/// `KDL::epsilon`.
pub(super) const EPSILON: f64 = 0.000001;

/// `KDL::Vector::Norm`.
pub(super) fn norm(v: DVec3) -> f64 {
    let (a, b, c) = (v.x.abs(), v.y.abs(), v.z.abs());
    if a >= b {
        if a >= c {
            if a == 0.0 {
                return 0.0;
            }
            a * (1.0 + (v.y / v.x).powi(2) + (v.z / v.x).powi(2)).sqrt()
        } else {
            c * (1.0 + (v.x / v.z).powi(2) + (v.y / v.z).powi(2)).sqrt()
        }
    } else if b > c {
        b * (1.0 + (v.x / v.y).powi(2) + (v.z / v.y).powi(2)).sqrt()
    } else {
        c * (1.0 + (v.x / v.z).powi(2) + (v.y / v.z).powi(2)).sqrt()
    }
}

/// `KDL::Vector::Normalize`: a vector below `eps` becomes the X axis.
pub(super) fn normalize(v: DVec3, eps: f64) -> (DVec3, f64) {
    let length = norm(v);
    if length < eps { (DVec3::X, length) } else { (v / length, length) }
}

pub(super) fn element(m: DMat3, row: usize, column: usize) -> f64 {
    m.col(column)[row]
}

pub(super) fn rows(r0: [f64; 3], r1: [f64; 3], r2: [f64; 3]) -> DMat3 {
    DMat3::from_cols_array(&[r0[0], r1[0], r2[0], r0[1], r1[1], r2[1], r0[2], r1[2], r2[2]])
}

pub(super) fn rot_x(angle: f64) -> DMat3 {
    let (s, c) = angle.sin_cos();
    rows([1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c])
}

pub(super) fn rot_y(angle: f64) -> DMat3 {
    let (s, c) = angle.sin_cos();
    rows([c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c])
}

pub(super) fn rot_z(angle: f64) -> DMat3 {
    let (s, c) = angle.sin_cos();
    rows([c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0])
}

fn axis_rotation(axis: DVec3, angle: f64) -> DMat3 {
    let (st, ct) = angle.sin_cos();
    let vt = 1.0 - ct;
    let (x, y, z) = (axis.x, axis.y, axis.z);
    rows(
        [ct + vt * x * x, -z * st + vt * x * y, y * st + vt * x * z],
        [z * st + vt * y * x, ct + vt * y * y, -x * st + vt * y * z],
        [-y * st + vt * z * x, x * st + vt * z * y, ct + vt * z * z],
    )
}

/// `KDL::Rot`: the rotation of a rotation vector.
pub(super) fn rot_vec(v: DVec3) -> DMat3 {
    let (axis, angle) = normalize(v, 1e-10);
    axis_rotation(axis, angle)
}

/// `KDL::Rotation::Rot`: about an axis of any length.
pub(super) fn rot_axis(axis: DVec3, angle: f64) -> DMat3 {
    axis_rotation(normalize(axis, EPSILON).0, angle)
}

/// `KDL::Rotation::GetRot`: the rotation vector.
pub(super) fn get_rot(m: DMat3) -> DVec3 {
    let e = |r, c| element(m, r, c);
    let mut axis = DVec3::new(e(2, 1) - e(1, 2), e(0, 2) - e(2, 0), e(1, 0) - e(0, 1)) / 2.0;
    let sa = norm(axis);
    let ca = (e(0, 0) + e(1, 1) + e(2, 2) - 1.0) / 2.0;
    let angle = if sa > EPSILON {
        sa.atan2(ca) / sa
    } else if ca < 0.0 {
        axis = if e(0, 0) > 0.0 {
            DVec3::X
        } else if e(1, 1) > 0.0 {
            DVec3::Y
        } else {
            DVec3::Z
        };
        PI
    } else {
        0.0
    };
    axis * angle
}

/// `KDL::Rotation::GetXZRot`: the swing as a rotation vector in the XZ plane.
pub(super) fn get_xz_rot(m: DMat3) -> [f64; 2] {
    let (x, y) = (element(m, 2, 1), -element(m, 0, 1));
    // `KDL::Vector2::Norm` is zero whenever the smaller component is exactly
    // zero and is Y, as Blender's build has it.
    let length = if x.abs() >= y.abs() {
        if y == 0.0 { 0.0 } else { x.abs() * (1.0 + (y / x).powi(2)).sqrt() }
    } else {
        y.abs() * (1.0 + (x / y).powi(2)).sqrt()
    };
    if length < EPSILON {
        [if element(m, 1, 1) < 0.0 { PI } else { 0.0 }, 0.0]
    } else {
        let angle = element(m, 1, 1).acos();
        [x / length * angle, y / length * angle]
    }
}

/// `KDL::Rotation::RPY`.
pub(super) fn rpy(roll: f64, pitch: f64, yaw: f64) -> DMat3 {
    let (sa, ca) = yaw.sin_cos();
    let (sb, cb) = pitch.sin_cos();
    let (sc, cc) = roll.sin_cos();
    rows(
        [ca * cb, ca * sb * sc - sa * cc, ca * sb * cc + sa * sc],
        [sa * cb, sa * sb * sc + ca * cc, sa * sb * cc - ca * sc],
        [-sb, cb * sc, cb * cc],
    )
}

/// `KDL::Rotation::GetRPY` as `(roll, pitch, yaw)`.
pub(super) fn get_rpy(m: DMat3) -> (f64, f64, f64) {
    let e = |r, c| element(m, r, c);
    if e(2, 0).abs() > 1.0 - EPSILON {
        let sign = if e(2, 0) < 0.0 { -1.0 } else { 1.0 };
        (-sign * e(0, 1).atan2(e(1, 1)), -sign * PI / 2.0, 0.0)
    } else {
        (
            e(2, 1).atan2(e(2, 2)),
            (-e(2, 0)).atan2((e(0, 0).powi(2) + e(1, 0).powi(2)).sqrt()),
            e(1, 0).atan2(e(0, 0)),
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Frame {
    pub m: DMat3,
    pub p: DVec3,
}

impl Frame {
    pub const IDENTITY: Self = Self { m: DMat3::IDENTITY, p: DVec3::ZERO };

    /// `KDL::Frame::setValue`: the axes are normalized, so scale is dropped.
    pub fn from_mat4(m: Mat4) -> Self {
        let column = |c: Vec4| {
            let v = c.truncate().as_dvec3();
            let length = v.length();
            if length > 1e-10 { v / length } else { DVec3::ZERO }
        };
        Self {
            m: DMat3::from_cols(column(m.x_axis), column(m.y_axis), column(m.z_axis)),
            p: m.w_axis.truncate().as_dvec3(),
        }
    }

    pub fn to_mat4(self) -> Mat4 {
        let m = self.m.as_mat3();
        Mat4::from_cols(
            m.x_axis.extend(0.0),
            m.y_axis.extend(0.0),
            m.z_axis.extend(0.0),
            self.p.as_vec3().extend(1.0),
        )
    }

    pub fn inverse(self) -> Self {
        let m = self.m.transpose();
        Self { m, p: -(m * self.p) }
    }

    /// `KDL::Equal` on two frames.
    pub fn equals(self, other: Self, eps: f64) -> bool {
        let near = |a: f64, b: f64| eps > a - b && a - b > -eps;
        self.p.to_array().into_iter().zip(other.p.to_array()).all(|(a, b)| near(a, b))
            && self.m.to_cols_array().into_iter().zip(other.m.to_cols_array()).all(|(a, b)| near(a, b))
    }

    /// `KDL::Frame * Twist`: moves base and reference point.
    pub fn apply(self, t: Twist) -> Twist {
        let rot = self.m * t.rot;
        Twist { vel: self.m * t.vel + self.p.cross(rot), rot }
    }
}

impl Mul for Frame {
    type Output = Self;
    fn mul(self, rhs: Self) -> Self {
        Self { m: self.m * rhs.m, p: self.m * rhs.p + self.p }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Twist {
    pub vel: DVec3,
    pub rot: DVec3,
}

impl Twist {
    pub fn ref_point(self, base: DVec3) -> Self {
        Self { vel: self.vel + self.rot.cross(base), rot: self.rot }
    }

    pub fn get(self, i: usize) -> f64 {
        if i < 3 { self.vel[i] } else { self.rot[i - 3] }
    }

    pub fn from_column(c: &[f64]) -> Self {
        Self { vel: DVec3::new(c[0], c[1], c[2]), rot: DVec3::new(c[3], c[4], c[5]) }
    }

    pub fn to_array(self) -> [f64; 6] {
        [self.vel.x, self.vel.y, self.vel.z, self.rot.x, self.rot.y, self.rot.z]
    }
}

/// `KDL::diff` of two frames over `dt`.
pub(super) fn diff(a: Frame, b: Frame, dt: f64) -> Twist {
    Twist { vel: (b.p - a.p) / dt, rot: a.m * get_rot(a.m.transpose() * b.m) / dt }
}

/// Column-major dense matrix.
#[derive(Debug, Clone, Default)]
pub(super) struct Mat {
    pub rows: usize,
    pub cols: usize,
    data: Vec<f64>,
}

impl Mat {
    pub fn zeros(rows: usize, cols: usize) -> Self {
        Self { rows, cols, data: vec![0.0; rows * cols] }
    }

    pub fn identity(n: usize) -> Self {
        let mut m = Self::zeros(n, n);
        for i in 0..n {
            m[(i, i)] = 1.0;
        }
        m
    }

    pub fn fill_zero(&mut self) {
        self.data.fill(0.0);
    }

    pub fn col(&self, j: usize) -> &[f64] {
        &self.data[j * self.rows..(j + 1) * self.rows]
    }

    pub fn col_mut(&mut self, j: usize) -> &mut [f64] {
        &mut self.data[j * self.rows..(j + 1) * self.rows]
    }

    fn swap_cols(&mut self, a: usize, b: usize) {
        for i in 0..self.rows {
            self.data.swap(a * self.rows + i, b * self.rows + i);
        }
    }

    /// `self = a * b`.
    pub fn set_product(&mut self, a: &Mat, b: &Mat) {
        debug_assert!(a.cols == b.rows && self.rows == a.rows && self.cols == b.cols);
        self.fill_zero();
        for j in 0..b.cols {
            for k in 0..a.cols {
                let factor = b[(k, j)];
                if factor != 0.0 {
                    for (out, value) in self.col_mut(j).iter_mut().zip(a.col(k)) {
                        *out += value * factor;
                    }
                }
            }
        }
    }

    pub fn set_transpose(&mut self, a: &Mat) {
        for j in 0..a.cols {
            for i in 0..a.rows {
                self[(j, i)] = a[(i, j)];
            }
        }
    }
}

impl Index<(usize, usize)> for Mat {
    type Output = f64;
    fn index(&self, (i, j): (usize, usize)) -> &f64 {
        &self.data[j * self.rows + i]
    }
}

impl IndexMut<(usize, usize)> for Mat {
    fn index_mut(&mut self, (i, j): (usize, usize)) -> &mut f64 {
        &mut self.data[j * self.rows + i]
    }
}

fn pythag(a: f64, b: f64) -> f64 {
    let (at, bt) = (a.abs(), b.abs());
    if at > bt {
        let ct = bt / at;
        at * (1.0 + ct * ct).sqrt()
    } else if bt == 0.0 {
        0.0
    } else {
        let ct = at / bt;
        bt * (1.0 + ct * ct).sqrt()
    }
}

fn sign(a: f64, b: f64) -> f64 {
    if b >= 0.0 { a.abs() } else { -a.abs() }
}

/// `KDL::svd_eigen_HH`: `a = u * diag(s) * v^T` with the singular values
/// sorted. `a.rows >= a.cols`. Returns false when it does not converge.
pub(super) fn svd(a: &Mat, u: &mut Mat, s_out: &mut [f64], v: &mut Mat, tmp: &mut [f64]) -> bool {
    const MAX_ITER: i32 = 150;
    let (rows, cols) = (a.rows, a.cols);
    u.clone_from(a);
    let (mut g, mut scale, mut anorm) = (0.0f64, 0.0f64, 0.0f64);
    let mut s: f64;
    for i in 0..cols {
        let ppi = i + 1;
        tmp[i] = scale * g;
        g = 0.0;
        s = 0.0;
        scale = 0.0;
        if i < rows {
            for k in i..rows {
                scale += u[(k, i)].abs();
            }
            if scale != 0.0 {
                for k in i..rows {
                    u[(k, i)] /= scale;
                    s += u[(k, i)] * u[(k, i)];
                }
                let f = u[(i, i)];
                g = -sign(s.sqrt(), f);
                let h = f * g - s;
                u[(i, i)] = f - g;
                for j in ppi..cols {
                    let mut dot = 0.0;
                    for k in i..rows {
                        dot += u[(k, i)] * u[(k, j)];
                    }
                    let f = dot / h;
                    for k in i..rows {
                        u[(k, j)] += f * u[(k, i)];
                    }
                }
                for k in i..rows {
                    u[(k, i)] *= scale;
                }
            }
        }
        s_out[i] = scale * g;
        g = 0.0;
        s = 0.0;
        scale = 0.0;
        if i < rows && i + 1 != cols {
            for k in ppi..cols {
                scale += u[(i, k)].abs();
            }
            if scale != 0.0 {
                for k in ppi..cols {
                    u[(i, k)] /= scale;
                    s += u[(i, k)] * u[(i, k)];
                }
                let f = u[(i, ppi)];
                g = -sign(s.sqrt(), f);
                let h = f * g - s;
                u[(i, ppi)] = f - g;
                for k in ppi..cols {
                    tmp[k] = u[(i, k)] / h;
                }
                for j in ppi..rows {
                    let mut dot = 0.0;
                    for k in ppi..cols {
                        dot += u[(j, k)] * u[(i, k)];
                    }
                    for k in ppi..cols {
                        u[(j, k)] += dot * tmp[k];
                    }
                }
                for k in ppi..cols {
                    u[(i, k)] *= scale;
                }
            }
        }
        anorm = anorm.max(s_out[i].abs() + tmp[i].abs());
    }
    for i in (0..cols).rev() {
        let ppi = i + 1;
        if i + 1 < cols {
            if g != 0.0 {
                for j in ppi..cols {
                    v[(j, i)] = (u[(i, j)] / u[(i, ppi)]) / g;
                }
                for j in ppi..cols {
                    let mut dot = 0.0;
                    for k in ppi..cols {
                        dot += u[(i, k)] * v[(k, j)];
                    }
                    for k in ppi..cols {
                        v[(k, j)] += dot * v[(k, i)];
                    }
                }
            }
            for j in ppi..cols {
                v[(i, j)] = 0.0;
                v[(j, i)] = 0.0;
            }
        }
        v[(i, i)] = 1.0;
        g = tmp[i];
    }
    for i in (0..cols.min(rows)).rev() {
        let ppi = i + 1;
        g = s_out[i];
        for j in ppi..cols {
            u[(i, j)] = 0.0;
        }
        if g != 0.0 {
            g = 1.0 / g;
            for j in ppi..cols {
                let mut dot = 0.0;
                for k in ppi..rows {
                    dot += u[(k, i)] * u[(k, j)];
                }
                let f = (dot / u[(i, i)]) * g;
                for k in i..rows {
                    u[(k, j)] += f * u[(k, i)];
                }
            }
            for j in i..rows {
                u[(j, i)] *= g;
            }
        } else {
            for j in i..rows {
                u[(j, i)] = 0.0;
            }
        }
        u[(i, i)] += 1.0;
    }
    let mut converged = true;
    for k in (0..cols).rev() {
        let mut iterations = 1;
        while iterations <= MAX_ITER {
            let mut cancel = true;
            let mut ppi = k;
            loop {
                if tmp[ppi].abs() + anorm == anorm {
                    cancel = false;
                    break;
                }
                // `tmp[0]` is zero, so `ppi` is positive here.
                if (s_out[ppi - 1] + anorm).abs() == anorm {
                    break;
                }
                ppi -= 1;
            }
            if cancel {
                let nm = ppi - 1;
                let (mut c, mut sn) = (0.0f64, 1.0f64);
                for i in ppi..=k {
                    let f = sn * tmp[i];
                    tmp[i] *= c;
                    if f.abs() + anorm == anorm {
                        break;
                    }
                    let gi = s_out[i];
                    let mut h = pythag(f, gi);
                    s_out[i] = h;
                    h = 1.0 / h;
                    c = gi * h;
                    sn = -f * h;
                    for j in 0..rows {
                        let (y, z) = (u[(j, nm)], u[(j, i)]);
                        u[(j, nm)] = y * c + z * sn;
                        u[(j, i)] = z * c - y * sn;
                    }
                }
            }
            let z = s_out[k];
            if ppi == k {
                if z < 0.0 {
                    s_out[k] = -z;
                    for j in 0..cols {
                        v[(j, k)] = -v[(j, k)];
                    }
                }
                break;
            }
            let mut x = s_out[ppi];
            let nm = k - 1;
            let mut y = s_out[nm];
            let mut gk = tmp[nm];
            let mut h = tmp[k];
            let mut f = ((y - z) * (y + z) + (gk - h) * (gk + h)) / (2.0 * h * y);
            gk = pythag(f, 1.0);
            f = ((x - z) * (x + z) + h * ((y / (f + sign(gk, f))) - h)) / x;
            let (mut c, mut sn) = (1.0f64, 1.0f64);
            for j in ppi..=nm {
                let i = j + 1;
                gk = tmp[i];
                y = s_out[i];
                h = sn * gk;
                gk *= c;
                let mut zr = pythag(f, h);
                tmp[j] = zr;
                c = f / zr;
                sn = h / zr;
                f = x * c + gk * sn;
                gk = gk * c - x * sn;
                h = y * sn;
                y *= c;
                for jj in 0..cols {
                    let (a0, a1) = (v[(jj, j)], v[(jj, i)]);
                    v[(jj, j)] = a0 * c + a1 * sn;
                    v[(jj, i)] = a1 * c - a0 * sn;
                }
                zr = pythag(f, h);
                s_out[j] = zr;
                if zr != 0.0 {
                    zr = 1.0 / zr;
                    c = f * zr;
                    sn = h * zr;
                }
                f = c * gk + sn * y;
                x = c * y - sn * gk;
                for jj in 0..rows {
                    let (a0, a1) = (u[(jj, j)], u[(jj, i)]);
                    u[(jj, j)] = a0 * c + a1 * sn;
                    u[(jj, i)] = a1 * c - a0 * sn;
                }
            }
            tmp[ppi] = 0.0;
            tmp[k] = f;
            s_out[k] = x;
            iterations += 1;
        }
        converged = iterations != MAX_ITER;
    }
    for i in 0..cols {
        let mut largest = s_out[i];
        let mut at = i;
        for j in i + 1..cols {
            if s_out[j] > largest {
                largest = s_out[j];
                at = j;
            }
        }
        if at != i {
            s_out.swap(i, at);
            u.swap_cols(i, at);
            v.swap_cols(i, at);
        }
    }
    converged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svd_reconstructs_and_sorts() {
        let mut a = Mat::zeros(4, 3);
        for (i, value) in [2.0, -1.0, 0.5, 3.0, 0.0, 4.0, 1.0, -2.0, 1.5, 0.25, -3.0, 1.0].into_iter().enumerate() {
            a[(i % 4, i / 4)] = value;
        }
        let (mut u, mut v, mut s, mut tmp) = (Mat::zeros(4, 3), Mat::zeros(3, 3), [0.0; 3], [0.0; 3]);
        assert!(svd(&a, &mut u, &mut s, &mut v, &mut tmp));
        assert!(s[0] >= s[1] && s[1] >= s[2] && s[2] > 0.0);
        for i in 0..4 {
            for j in 0..3 {
                let value: f64 = (0..3).map(|k| u[(i, k)] * s[k] * v[(j, k)]).sum();
                assert!((value - a[(i, j)]).abs() < 1e-10);
            }
        }
    }

    #[test]
    fn rotation_vector_round_trips() {
        let v = DVec3::new(0.4, -1.1, 0.7);
        assert!((get_rot(rot_vec(v)) - v).length() < 1e-12);
        let (roll, pitch, yaw) = get_rpy(rpy(0.3, -0.5, 1.2));
        assert!((roll - 0.3).abs() < 1e-12 && (pitch + 0.5).abs() < 1e-12 && (yaw - 1.2).abs() < 1e-12);
    }
}

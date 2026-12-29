//! Light Evaluation's isotropic GGX LTC matrix and horizon-clipped form factor.
//! Follows Blender 5.3's eevee_ltc_lib.bsl.hh and eevee_ltc_lut_lib.bsl.hh.
use glam::{Mat3, Vec3, Vec4};
use std::f32::consts::PI;

// Blender's eevee_lut.cc, ltc_mat_ggx followed by ltc_disk_integral, stored
// as little-endian f32 after the reference RGBA16F texture quantization.
pub(super) const LUT: &[u8; 64 * 64 * 5 * 4] = include_bytes!("ltc_light.lut");
const DISK: usize = 64 * 64 * 16;

fn lookup<const N: usize>(offset: usize, u: f32, v: f32) -> [f32; N] {
    let x = u.clamp(0., 1.) * 63.;
    let y = v.clamp(0., 1.) * 63.;
    let (i, j) = (x as usize, y as usize);
    let (s, t) = (x.fract(), y.fract());
    let read = |i, j, k| {
        let a = offset + ((j * 64 + i) * N + k) * 4;
        f32::from_le_bytes(LUT[a..a + 4].try_into().unwrap())
    };
    std::array::from_fn(|k| {
        let k0 = read(i, j, k);
        let k1 = read((i + 1).min(63), j, k);
        let k2 = read(i, (j + 1).min(63), k);
        let k3 = read((i + 1).min(63), (j + 1).min(63), k);
        let a = k0 + (k1 - k0) * s;
        let b = k2 + (k3 - k2) * s;
        a + (b - a) * t
    })
}

pub(super) struct Ltc {
    inverse: Mat3,
    attenuation: f32,
}

impl Ltc {
    fn new(n: Vec3, view: Vec3, glossy: Option<(f32, f32)>) -> Self {
        let cosine = n.dot(view);
        let (x, y) = if cosine > 0.999999 {
            super::lighting_nodes::basis(n)
        } else {
            let tangent = (view - n * cosine).normalize_or_zero();
            if tangent != Vec3::ZERO { (tangent,n.cross(tangent)) } else { super::lighting_nodes::basis(n) }
        };
        let basis = Mat3::from_cols(x, y, n).transpose();
        let Some((roughness, lookup_cosine)) = glossy else {
            return Self { inverse: basis, attenuation: 1. };
        };
        let [a, b, c, d] = lookup::<4>(0, roughness, (1. - lookup_cosine).clamp(0., 1.).sqrt());
        let matrix = Mat3::from_cols(Vec3::new(a, 0., b), Vec3::Y, Vec3::new(c, 0., d));
        Self { inverse: matrix * basis, attenuation: ((roughness - 0.15) * 2.5).clamp(0., 1.) }
    }

    /// Blender 5.3's transmission LTC orients its frame with the view
    /// refracted at the first interface, not the original camera vector.
    pub(super) fn transmission(n: Vec3, view: Vec3, ior: f32, eta: f32, roughness: f32) -> Self {
        let (cosine, perceived) = if ior == 0. { (n.dot(view), roughness) } else {
            ((-n).dot(super::refraction::refract(-view,n,eta)), super::refraction_roughness(roughness,ior))
        };
        Self::new(-n,view,Some((perceived,cosine)))
    }

    fn apply(&self, direction: Vec3, normal: Vec3, radius: f32, avg: Vec3, form: f32) -> f32 {
        if !(form > 0.) { return 0.; }
        let inverse = self.inverse;
        let adjoint_z = inverse.row(0).cross(inverse.row(1)).normalize_or_zero();
        let t = (adjoint_z * direction.dot(normal) - direction * adjoint_z.dot(normal)).normalize_or_zero();
        let td = t.dot(adjoint_z);
        let divisor = 1. - td * td;
        let x = if divisor != 0. { (adjoint_z.dot(direction) * td - t.dot(direction)) / divisor } else { 0. };
        let attenuation = if x >= 0. && x < radius { 1. } else {
            let h = (inverse * (direction + t * x.abs().min(radius))).normalize_or_zero().z;
            let h = (h / 0.5).clamp(0., 1.);
            let fit = ((h * 0.15 + h) / (0.15 + h)).clamp(0., 1.);
            fit + (1. - fit) * self.attenuation
        };
        let factor = form * attenuation;
        factor * lookup::<1>(DISK, 0.5 + avg.z * 0.5, factor)[0]
    }
}

fn edge(v: Vec3, w: Vec3) -> Vec3 {
    let x = v.dot(w);
    let y = x.abs();
    let a = 0.8543985 + (0.4965155 + 0.0145206 * y) * y;
    let b = 3.417594 + (4.1616724 + y) * y;
    let t = a / b;
    v.cross(w) * if x > 0. { t } else { 0.5 / (1. - x * x).max(1e-7).sqrt() - t }
}

// Numerically stable A/D split for the three real roots of the projected disk.
fn cubic(coefs: Vec4) -> Vec3 {
    let a = coefs.w;
    let [d, c, b] = (coefs.truncate() / a).to_array();
    let (b, c) = (b / 3., c / 3.);
    let dx = c - b * b;
    let dy = d - c * b;
    let dz = b * d - c * c;
    let disc = (4. * dx * dz - dy * dy).max(0.).sqrt();
    let theta_a = disc.atan2(2. * b * dx - dy) / 3.;
    let base_a = 2. * (-dx).max(0.).sqrt();
    let (a1, a3) = (base_a * theta_a.cos(), base_a * (theta_a + (2. / 3.) * PI).cos());
    let xl = (if a1 + a3 > 2. * b { a1 } else { a3 }) - b;
    let theta_d = (d * disc).atan2(d * dy - 2. * c * dz) / 3.;
    let base_d = 2. * (-dz).max(0.).sqrt();
    let (d1, d3) = (base_d * theta_d.cos(), base_d * (theta_d + (2. / 3.) * PI).cos());
    let xs = (if d1 + d3 < 2. * c { d1 } else { d3 }) + c;
    let (e, f, g) = (a * xs, -xl * xs + a * d, -xl * d);
    let mut roots = Vec3::new(-d / xs, (c * f - b * g) / (-b * f + c * e), xl / a);
    if roots.x < roots.y && roots.x < roots.z { roots = Vec3::new(roots.y, roots.x, roots.z); }
    else if roots.z < roots.x && roots.z < roots.y { roots = Vec3::new(roots.x, roots.z, roots.y); }
    roots
}

fn disk(center: Vec3, u: Vec3, v: Vec3) -> (Vec3, f32) {
    let (mut x, mut y) = (u, v);
    let (xx, yy, xy) = (x.length_squared(), y.length_squared(), x.dot(y));
    let (a, mut inv_b);
    if xy.abs() > 0.0007 * (xx * yy).sqrt() {
        let tr = xx + yy;
        let determinant = (xx * yy - xy * xy).max(0.).sqrt();
        let p = 0.5 * (tr - 2. * determinant).max(0.).sqrt();
        let q = 0.5 * (tr + 2. * determinant).sqrt();
        let (max, min) = ((p + q).powi(2), (p - q).powi(2));
        let eigenvector = |e| if xx > yy { xy*x + (e - xx)*y } else { xy*y + (e - yy)*x };
        (x, y) = (eigenvector(max).normalize_or_zero(), eigenvector(min).normalize_or_zero());
        a = max.recip();
        inv_b = min;
    } else {
        a = xx.recip();
        inv_b = yy;
        x *= a.sqrt();
        y *= inv_b.sqrt().recip();
    }
    let mut z = x.cross(y).normalize_or_zero();
    if center.dot(z) < 0. { z = -z; }
    let inv_l = z.dot(center).recip();
    let x0 = center.dot(x) * inv_l;
    let y0 = center.dot(y) * inv_l;
    let ab = a * inv_b;
    inv_b *= inv_l * inv_l;
    let t = 1. + x0*x0;
    let c0 = ab * inv_b;
    let c1 = ab * (t + y0*y0) - c0 - inv_b;
    let c2 = inv_b - ab * t - (1. + y0*y0);
    let [e1, e2, e3] = cubic(Vec4::new(c0,c1,c2,1.)).to_array();
    let avg = (x * (ab * x0 / (ab - e2)) + y * (y0 / (1. - e2)) + z).normalize_or_zero();
    let l1 = (-e3 / e2).sqrt().recip();
    let l2 = (-e1 / e2).sqrt().recip();
    (avg, (l1 * l2 / ((1. + l1*l1) * (1. + l2*l2)).sqrt()).clamp(0., 1.))
}

/// Integrate a centered rectangle or ellipse over the shading frame.
pub(super) fn evaluate(center: Vec3, u: Vec3, v: Vec3, n: Vec3, view: Vec3,
    roughness: Option<f32>, rectangle: bool,
) -> f32 {
    let ltc = Ltc::new(n, view, roughness.map(|value| (value, n.dot(view))));
    evaluate_in_frame(center,u,v,&ltc,rectangle)
}

pub(super) fn evaluate_in_frame(center: Vec3, u: Vec3, v: Vec3, ltc: &Ltc, rectangle: bool) -> f32 {
    let distance = center.length();
    if distance == 0. || u == Vec3::ZERO || v == Vec3::ZERO { return 0.; }
    let direction = center / distance;
    let normal = u.cross(v).normalize_or_zero();
    let (avg, factor, radius) = if rectangle {
        let [a,b,c,d] = [center+u-v,center+u+v,center-u+v,center-u-v]
            .map(|p| (ltc.inverse*p).normalize_or_zero());
        let sum = edge(a,b) + edge(b,c) + edge(c,d) + edge(d,a);
        (sum.normalize_or_zero(), sum.length().min(1.), (u-v).length() / distance)
    } else {
        let (avg, factor) = disk(ltc.inverse*center, ltc.inverse*(-v), ltc.inverse*u);
        (avg, factor, u.length().max(v.length()) / distance)
    };
    ltc.apply(direction, normal, radius, avg, factor)
}

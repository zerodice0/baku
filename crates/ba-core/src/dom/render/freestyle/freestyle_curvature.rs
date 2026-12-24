//! A local shape operator from normal variation across the one-ring.
//! Its eigenvalues and directional derivatives define the ridge and radial
//! curvature zero crossings used by the view-map feature detector.
use super::view_map::Projector;
use glam::{Mat3, Vec2, Vec3};

#[derive(Clone, Copy, Default)]
pub(super) struct Curvature {
    pub axis: Vec3,
    principal: Vec2,
    pub radial: f32,
    pub radial_derivative: f32,
    pub derivative: f32,
    pub convex: bool,
}

pub(super) fn estimate(
    points: &[Vec3],
    normals: &[Vec3],
    edges: impl Iterator<Item = (u32, u32)>,
    view: &Projector,
    radius: f32,
) -> Vec<Curvature> {
    let mut neighbors = vec![Vec::new(); points.len()];
    for (a, b) in edges {
        neighbors[a as usize].push(b as usize);
        neighbors[b as usize].push(a as usize);
    }
    let mut result = vec![Curvature::default(); points.len()];
    let radial_view = |i: usize| {
        let view = view.toward(points[i]);
        (view - normals[i] * view.dot(normals[i])).normalize_or_zero()
    };
    for (i, near) in neighbors.iter().enumerate() {
        let n = normals[i];
        if n.length_squared() == 0. {
            continue;
        }
        let x = n.any_orthonormal_vector();
        let y = n.cross(x);
        let mut ata = Mat3::ZERO;
        let mut atb = Vec3::ZERO;
        for &j in near {
            let dp = points[j] - points[i];
            let dn = normals[j] - n;
            let length = dp.length();
            if length < 1e-7 {
                continue;
            }
            let w = (1. + (length / radius.max(1e-6)).powi(2)).sqrt().recip() / length;
            let (u, v) = (dp.dot(x) * w, dp.dot(y) * w);
            for (row, sample) in [
                (Vec3::new(u, v, 0.), dn.dot(x) * w),
                (Vec3::new(0., u, v), dn.dot(y) * w),
            ] {
                ata += Mat3::from_cols(row * row.x, row * row.y, row * row.z);
                atb += row * sample;
            }
        }
        if ata.determinant().abs() < 1e-20 {
            continue;
        }
        let symmetric = ata.inverse() * atb;
        if !symmetric.is_finite() {
            continue;
        }
        let angle = 0.5 * (2. * symmetric.y).atan2(symmetric.x - symmetric.z);
        let (sin, cos) = angle.sin_cos();
        let axis = cos * x + sin * y;
        let mid = (symmetric.x + symmetric.z) * 0.5;
        let diff = (Vec2::new((symmetric.x - symmetric.z) * 0.5, symmetric.y)).length();
        let principal = Vec2::new(mid + diff, mid - diff);
        let r = radial_view(i).dot(axis);
        result[i] = Curvature {
            axis,
            principal,
            radial: principal.y + (principal.x - principal.y) * r * r,
            convex: principal.x > principal.y.abs() * 1.01,
            ..Curvature::default()
        };
    }
    for (i, near) in neighbors.iter().enumerate() {
        let mut accum = Vec2::ZERO;
        let mut total = Vec2::ZERO;
        let radial = radial_view(i);
        for &j in near {
            let delta = points[j] - points[i];
            let d2 = delta.length_squared();
            if d2 < 1e-14 {
                continue;
            }
            let u = delta.dot(result[i].axis);
            let v = delta.dot(radial);
            accum += Vec2::new(
                u * (result[j].principal.x - result[i].principal.x),
                v * (result[j].radial - result[i].radial),
            ) / d2;
            total += Vec2::new(u * u, v * v) / d2;
        }
        result[i].derivative = accum.x / total.x.max(1e-8);
        result[i].radial_derivative = accum.y / total.y.max(1e-8);
    }
    result
}

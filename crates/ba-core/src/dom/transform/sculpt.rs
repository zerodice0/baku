use super::*;
use crate::dom::{Handle, NativeEngine, Result, ShimError};
use glam::{DMat4, Mat3, Mat4, Quat, Vec3};

impl NativeEngine {
    /// Blender transforms the sculpt pivot and moves the surface by the pivot's change.
    /// `radius` is the elastic radius in object space for a pivot given in world space.
    pub fn transform_sculpt(&mut self, object: Handle, scene: Handle, basis: DMat3, center: Option<DVec3>, mode: Mode,
        radius: Option<&dyn Fn(DVec3) -> f32>) -> Result<bool> {
        let settings = self.value(scene)?.follow("toolsettings");
        let pivot_only = settings.is_some_and(|s| s.int("transform_flag") & 8 != 0);
        let Some(mesh) = self.ptr(object, "data")? else { return Ok(false); };
        if self.value(mesh)?.ty() != "Mesh" { return Ok(false); }
        if let Some(key) = self.ptr(mesh, "key")? {
            let i = self.value(object)?.int("shapenr").saturating_sub(1) as usize;
            if self.value(key)?.list("block").nth(i).is_some_and(|b| b.int("flag") & 8 != 0) { return Ok(false); }
        }
        let axes = self.value(mesh)?.int("symmetry") as u8 & 7;
        let world = DMat4::from_cols_array(&self.object_world_matrix(object)?.map(f64::from));
        if !world.determinant().is_finite() || world.determinant().abs() < 1e-24 {
            return Err(ShimError::invalid("singular sculpt transform"));
        }
        let inverse = world.inverse();
        let pivot = self.sculpt_pivots.get(&object).copied().unwrap_or_default();
        let pivot_world = world.transform_point3(DVec3::from_array(pivot.map(f64::from)));
        let center = center.unwrap_or(pivot_world);
        // The pivot is the only transformed element, so To Sphere keeps its distance.
        let mode = match mode {
            Mode::ToSphere { factor, .. } => Mode::ToSphere { factor, radius: pivot_world.distance(center) },
            mode => mode,
        };
        let next_world = Transform { mode, basis, pivot: center }.map_point(pivot_world, 1.);
        let pivot = Vec3::from_array(pivot);
        let next = if next_world == pivot_world {
            pivot
        } else if matches!(mode, Mode::Affine(Affine::Scale(..))) {
            // Blender adds a resize offset to the local pivot without leaving world space.
            pivot + (next_world - pivot_world).as_vec3()
        } else {
            inverse.transform_point3(next_world).as_vec3()
        };
        let frame = DMat3::from_cols(world.x_axis.truncate(), world.y_axis.truncate(), world.z_axis.truncate());
        let (mut rotation, mut scale) = (Quat::IDENTITY, Vec3::ONE);
        match mode {
            Mode::Affine(change @ Affine::Rotate(..)) => {
                let local = frame.inverse() * change.linear(basis, 1.) * frame;
                rotation = Quat::from_mat3(&Mat3::from_cols(local.x_axis.as_vec3().normalize(), local.y_axis.as_vec3().normalize(),
                    local.z_axis.as_vec3().normalize())).normalize();
            }
            Mode::Affine(change @ Affine::Scale(..)) => {
                let axis = DMat3::from_cols(frame.x_axis.normalize(), frame.y_axis.normalize(), frame.z_axis.normalize());
                let scaled = change.linear(basis, 1.) * axis;
                let mut size = DVec3::new(scaled.x_axis.length(), scaled.y_axis.length(), scaled.z_axis.length());
                let mut columns = [scaled.x_axis / size.x, scaled.y_axis / size.y, scaled.z_axis / size.z];
                if DMat3::from_cols(columns[0], columns[1], columns[2]).determinant() < 0. {
                    columns = columns.map(|c| -c);
                    size = -size;
                }
                for i in 0..3 { if columns[i].dot(axis.col(i)) < 0. { size[i] = -size[i]; } }
                scale = size.as_vec3();
            }
            _ => {}
        }
        if !pivot_only && (rotation != Quat::IDENTITY || scale != Vec3::ONE || next != pivot) {
            // One matrix per symmetry area; mirrored areas reflect the pivot motion.
            let matrices: [Mat4; 8] = std::array::from_fn(|area| {
                let (mut delta, mut turn, mut to) = (next - pivot, rotation, next);
                for i in 0..3 {
                    if axes & (1 << i) == 0 { continue; }
                    for flip in [area & (1 << i) != 0, pivot[i] < 0.] {
                        if !flip { continue; }
                        delta[i] = -delta[i];
                        to[i] = -to[i];
                        let mut q = turn.to_array();
                        q[(i + 1) % 3] = -q[(i + 1) % 3];
                        q[(i + 2) % 3] = -q[(i + 2) % 3];
                        turn = Quat::from_array(q);
                    }
                }
                Mat4::from_translation(to) * Mat4::from_quat(turn) * Mat4::from_translation(delta)
                    * Mat4::from_scale(scale) * Mat4::from_translation(-to)
            });
            let area = |p: Vec3| usize::from(p.x < 0.) | usize::from(p.y < 0.) << 1 | usize::from(p.z < 0.) << 2;
            if let Some(radius) = radius {
                let radius = radius(pivot_world);
                let passes: Vec<_> = (0..=axes).filter(|&i| i == 0 || (axes & i != 0 && (axes != 5 || i != 3)
                    && (axes != 6 || (i != 3 && i != 5)))).map(|i| {
                    let at = Vec3::from_array(std::array::from_fn(|a| if i & (1 << a) != 0 { -next[a] } else { next[a] }));
                    (at, matrices[area(at)])
                }).collect();
                let kelvinlet = Kelvinlet::triscale(radius);
                self.sculpt_apply_positions(object, |surface| surface.transform_positions(|before, weight| {
                    let mut p = Vec3::from_array(before);
                    for &(at, matrix) in &passes {
                        let moved = (matrix.transform_point3(p) - p) * kelvinlet.fade(at.distance(p));
                        p += moved * (weight * 20.);
                    }
                    p.to_array()
                }))?;
            } else {
                self.sculpt_apply_positions(object, |surface| surface.transform_positions(|before, weight| {
                    let p = Vec3::from_array(before);
                    let delta = (matrices[area(p)].transform_point3(p) - p) * weight;
                    std::array::from_fn(|i| if axes & (1 << i) != 0 && p[i].abs() < 0.00002 { p[i] } else { p[i] + delta[i] })
                }))?;
            }
        }
        if next != pivot { self.sculpt_pivots.insert(object, next.to_array()); }
        Ok(true)
    }
}

/// Regularized Kelvinlets grab with Blender's three-scale falloff.
struct Kelvinlet { a: f32, b: f32, c: f32, radius: [f32; 3], weight: [f32; 3] }

impl Kelvinlet {
    fn triscale(radius: f32) -> Self {
        let a = 1. / (4. * std::f32::consts::PI);
        let b = a / (4. * (1. - 0.4));
        let radius = [radius, radius * 2., radius * 4.];
        let [r0, r1, r2] = radius.map(|r| r * r);
        Self { a, b, c: 2. * (3. * a - 2. * b), radius, weight: [1., -((r2 - r0) / (r2 - r1)), (r1 - r0) / (r2 - r1)] }
    }

    fn fade(&self, distance: f32) -> f32 {
        let (mut sum, mut norm) = (0., 0.);
        for i in 0..3 {
            let scaled = self.radius[i];
            let r = (distance * distance + scaled * scaled).sqrt();
            let k = (self.a - self.b) / r + self.b * (distance * distance) / (r * r * r) + self.a * (scaled * scaled) / (2. * (r * r * r));
            sum += self.weight[i] * k;
            norm += self.weight[i] / scaled;
        }
        sum * self.c / norm
    }
}

#[cfg(test)]
mod tests {
    use super::Kelvinlet;

    /// Blender 5.3.1: a unit-radius elastic move of 0.5 along X moves the cube corner (1, 1, 1) to x = 1.06589.
    #[test]
    fn elastic_grab_falloff_matches_blender() {
        let fade = Kelvinlet::triscale(1.).fade(1.5);
        assert!((1. + 0.5 * fade * 20. - 1.06589).abs() < 2e-5, "{fade}");
    }
}

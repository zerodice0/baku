//! All placement happens in scene coordinates; we bake the transform once
//! so subsequent booleans, alignment, and inspection agree on the bounds.
use super::{bounds, check_size, count, num, point, positive};
use crate::{Geometry, boolean, topology::{PARALLEL_MESH, is_watertight}};
use rayon::prelude::*;
use anyhow::{Context, Result, bail, ensure};
use glam::{EulerRot, Mat4, Quat, Vec3};
use serde_json::Value;

fn axis(v: &Value) -> Result<usize> {
    match v.as_str() {
        Some("x") => Ok(0),
        Some("y") => Ok(1),
        Some("z") => Ok(2),
        _ => bail!("choose axis 'x', 'y' or 'z'"),
    }
}

fn map(g: &mut Geometry, f: impl Fn(Vec3) -> Vec3 + Sync) {
    let update = |p: &mut [f32; 3]| *p = f(Vec3::from_array(*p)).to_array();
    if g.positions.len() >= PARALLEL_MESH {
        g.positions.par_iter_mut().with_min_len(4096).for_each(update);
    } else {
        g.positions.iter_mut().for_each(update);
    }
}

pub fn positions(points: &[[f32; 3]], f: impl Fn(Vec3) -> Vec3 + Sync) -> Vec<[f32; 3]> {
    let update = |&p: &[f32; 3]| f(Vec3::from_array(p)).to_array();
    if points.len() >= PARALLEL_MESH {
        points.par_iter().with_min_len(4096).map(update).collect()
    } else {
        points.iter().map(update).collect()
    }
}

fn rotate(g: &mut Geometry, degrees: Vec3, origin: Vec3) {
    let [x, y, z] = degrees.to_array().map(f32::to_radians);
    let q = Quat::from_euler(EulerRot::ZYX, z, y, x);
    map(g, |v| origin + q * (v - origin));
}

fn translate(g: &mut Geometry, offset: Vec3) {
    map(g, |v| v + offset);
}

fn ground(g: &mut Geometry, z: f32) {
    let bottom = bounds(g).0.z;
    map(g, |v| Vec3::new(v.x, v.y, (v.z - bottom) + z));
}

fn append(out: &mut Geometry, g: &Geometry, matrix: Mat4) -> Result<()> {
    check_size(
        out.positions.len().checked_add(g.positions.len()).context("vertex count overflow")?,
        out.indices.len().checked_add(g.indices.len()).context("triangle count overflow")?,
    )?;
    let base = out.positions.len() as u32;
    out.positions.extend(
        g.positions
            .iter()
            .map(|p| matrix.transform_point3(Vec3::from_array(*p)).to_array()),
    );
    out.indices
        .extend(g.indices.iter().map(|t| t.map(|v| v + base)));
    Ok(())
}

pub fn join(parts: &[&Geometry]) -> Result<Geometry> {
    let mut out = Geometry::default();
    for g in parts {
        append(&mut out, g, Mat4::IDENTITY)?;
    }
    Ok(out)
}

fn copies(g: &Geometry, n: usize, f: impl Fn(usize) -> Result<Mat4>) -> Result<Geometry> {
    let verts = g.positions.len().checked_mul(n).context("vertex count overflow")?;
    let tris = g.indices.len().checked_mul(n).context("triangle count overflow")?;
    check_size(verts, tris)?;
    let mut out = Geometry {
        positions: Vec::with_capacity(verts),
        indices: Vec::with_capacity(tris),
    };
    let transforms = (0..n).map(f).collect::<Result<Vec<_>>>()?;
    // Only inspect a mesh for solid connectivity if a union is needed.
    // Open surfaces such as uncapped sweeps have no interior to merge.
    let groups = boolean::copy_groups(g, &transforms);
    if groups.as_ref().is_ok_and(|groups| groups.disjoint) || !is_watertight(g) {
        for matrix in transforms {
            append(&mut out, g, matrix)?;
        }
        return Ok(out);
    }
    for group in groups?.iter() {
        if let &[i] = group {
            append(&mut out, g, transforms[i])?;
        } else {
            let merged = boolean::union_copies(g, &transforms, group)
                .and_then(|s| super::require_solid(s, "coplanar overlap"));
            if let Ok(solid) = merged {
                append(&mut out, &solid, Mat4::IDENTITY)?;
            } else {
                for &idx in group {
                    append(&mut out, g, transforms[idx])?;
                }
            }
        }
    }
    Ok(out)
}

pub fn place(mut g: Geometry, o: &Value) -> Result<Geometry> {
    if let Some(v) = o.get("rot") {
        rotate(&mut g, point(v, "rot")?, Vec3::ZERO);
    }
    if let Some(v) = o.get("z0") {
        ground(&mut g, num(v, "z0")?);
    }
    if let Some(at) = o.get("at") {
        let list = at
            .as_array()
            .filter(|a| !a.is_empty())
            .context("use at:[x,y,z] or at:[[x,y,z],...]")?;
        if list[0].is_array() {
            return copies(&g, list.len(), |i| {
                Ok(Mat4::from_translation(point(&list[i], "at")?))
            });
        }
        translate(&mut g, point(at, "at")?);
    }
    Ok(g)
}

pub enum Placement {
    Transformed { positions: Vec<[f32; 3]>, mirrored: bool },
    Rebuilt(Geometry),
}

pub fn prepare(
    g: &Geometry,
    kind: &str,
    a: &[Value],
    o: &Value,
    bounds: impl Fn() -> (Vec3, Vec3),
    target_bounds: Option<impl Fn() -> (Vec3, Vec3)>,
) -> Result<Placement> {
    if matches!(kind, "array" | "radial") {
        let n = count(&a[0], 0, 1, usize::MAX, "copies")?;
        ensure!(n > 0, "use a positive copy count");
        if kind == "array" {
            let step = point(&a[1], "step")?;
            ensure!(
                n == 1 || step != Vec3::ZERO,
                "use a nonzero step for multiple copies"
            );
            return copies(g, n, |i| Ok(Mat4::from_translation(step * i as f32))).map(Placement::Rebuilt);
        }
        let r = a
            .get(1)
            .map(|v| num(v, "radius"))
            .transpose()?
            .unwrap_or_default();
        ensure!(r >= 0., "use a nonnegative radius");
        let ax = a.get(2).map(axis).transpose()?.unwrap_or(2);
        let (u, v) = ((ax + 1) % 3, (ax + 2) % 3);
        return copies(g, n, |i| {
            // Compute only the first quadrant so opposite copies agree
            // exactly. Tiny residual rotations create sliver faces in CSG.
            let angle = std::f64::consts::FRAC_PI_2 * (4 * i % n) as f64 / n as f64;
            let (s, c) = angle.sin_cos();
            let (s, c) = match 4 * i / n {
                0 => (s, c),
                1 => (c, -s),
                2 => (-s, -c),
                _ => (-c, s),
            };
            let mut m = Mat4::IDENTITY;
            m.col_mut(u)[u] = c as f32;
            m.col_mut(u)[v] = s as f32;
            m.col_mut(v)[u] = -s as f32;
            m.col_mut(v)[v] = c as f32;
            m.w_axis += m.col(u) * r;
            Ok(m)
        }).map(Placement::Rebuilt);
    }
    let mut mirrored = false;
    let positions = match kind {
        "mirror" => {
            let i = axis(&a[0])?;
            mirrored = true;
            positions(&g.positions, |mut v| { v[i] = -v[i]; v })
        }
        "move" | "rot" => {
            let xyz = Vec3::new(num(&a[0], "x")?, num(&a[1], "y")?, num(&a[2], "z")?);
            if kind == "move" {
                positions(&g.positions, |v| v + xyz)
            } else {
                let origin = a
                    .get(3)
                    .map(|v| point(v, "origin"))
                    .transpose()?
                    .unwrap_or_default();
                let [x, y, z] = xyz.to_array().map(f32::to_radians);
                let q = Quat::from_euler(EulerRot::ZYX, z, y, x);
                positions(&g.positions, |v| origin + q * (v - origin))
            }
        }
        "scale" => {
            let x = positive(&a[0], "sx")?;
            let y = a
                .get(1)
                .map(|v| positive(v, "sy"))
                .transpose()?
                .unwrap_or(x);
            let z = a
                .get(2)
                .map(|v| positive(v, "sz"))
                .transpose()?
                .unwrap_or(y);
            positions(&g.positions, |v| v * Vec3::new(x, y, z))
        }
        "z0" => {
            let z = num(&a[0], "z0")?;
            let bottom = bounds().0.z;
            positions(&g.positions, |v| Vec3::new(v.x, v.y, (v.z - bottom) + z))
        }
        "on" => {
            let gap = o
                .get("gap")
                .map(|v| num(v, "gap"))
                .transpose()?
                .unwrap_or_default();
            let top = target_bounds.context("supply a base shape")?().1.z;
            let bottom = bounds().0.z;
            let z = top + gap;
            positions(&g.positions, |v| Vec3::new(v.x, v.y, (v.z - bottom) + z))
        }
        "align" => {
            let i = axis(&a[0])?;
            let anchor = |(lo, hi): (Vec3, Vec3)| -> Result<f32> {
                match a[1].as_str() {
                    Some("min") => Ok(lo[i]),
                    Some("max") => Ok(hi[i]),
                    Some("center") => Ok(lo[i] * 0.5 + hi[i] * 0.5),
                    _ => bail!("use 'min', 'center' or 'max'"),
                }
            };
            let dst = match target_bounds {
                Some(t) => anchor(t())?,
                None => num(&a[2], "target")?,
            };
            let src = anchor(bounds())?;
            positions(&g.positions, |mut v| {
                v[i] = (v[i] - src) + dst;
                v
            })
        }
        _ => bail!("use a transform from ba guide shape"),
    };
    Ok(Placement::Transformed { positions, mirrored })
}

pub fn apply(g: &Geometry, kind: &str, a: &[Value], target: Option<&Geometry>, o: &Value) -> Result<Geometry> {
    match prepare(g, kind, a, o, || bounds(g), target.map(|mesh| move || bounds(mesh)))? {
        Placement::Rebuilt(geometry) => Ok(geometry),
        Placement::Transformed { positions, mirrored } => {
            let mut indices = g.indices.clone();
            if mirrored {
                for triangle in &mut indices {
                    triangle.swap(1, 2);
                }
            }
            Ok(Geometry { positions, indices })
        }
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use serde_json::json;

    #[test]
    fn touching_faces_do_not_leave_an_internal_partition() -> Result<()> {
        let g = super::super::solids::build("box", &[json!(1)], &json!({}))?;
        let geometry = super::place(g, &json!({"at":[[0,0,0],[1,0,0],[4,0,0]]}))?;
        let t = crate::topology::inspect("", &geometry, &crate::Transform::default());
        assert_eq!(t["connected_components"], 2);
        assert_eq!(t["watertight"], true);
        Ok(())
    }

    #[test]
    fn large_disjoint_column_bypasses_the_overlap_budget() -> Result<()> {
        let g = super::super::solids::build("box", &[json!(1)], &json!({}))?;
        let column = super::copies(&g, 8192, |i| {
            Ok(glam::Mat4::from_translation(glam::Vec3::Y * (i * 2) as f32))
        })?;
        assert_eq!(column.indices.len(), 8192 * g.indices.len());
        let err = super::copies(&g, 8192, |_| Ok(glam::Mat4::IDENTITY)).unwrap_err();
        assert!(
            err.to_string().contains("reduce overlapping copies"),
            "{err}"
        );
        Ok(())
    }
}

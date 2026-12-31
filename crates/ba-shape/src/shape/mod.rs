//! Pure-Rust modeling kernel (solids, sweep, bevel/fillet, extrude, SDF, rulers, model entry points).
pub mod diag;
pub mod edges;
pub mod extrude;
pub mod model;
pub mod modify;
pub mod placement;
pub mod round;
pub mod rulers;
pub mod sdf;
pub mod solids;
pub mod sweep;

use crate::{Geometry, Transform, topology::{self, PARALLEL_MESH}};
use anyhow::{Result, ensure};
use glam::{DVec3, Vec3};
use rayon::prelude::*;
use serde_json::{Value, json};

pub fn num(v: &Value, label: &str) -> Result<f32> {
    v.as_f64()
        .map(|x| x as f32)
        .filter(|x| x.is_finite())
        .ok_or_else(|| {
            diag::err(
                "BA302",
                format!("{label} must be a finite number"),
                Some(&v.to_string()),
                "pass a finite number",
                None,
            )
        })
}

pub fn positive(v: &Value, label: &str) -> Result<f32> {
    let n = num(v, label)?;
    if n <= 0. {
        return Err(diag::err(
            "BA302",
            format!("{label} must be a positive number"),
            Some(&n.to_string()),
            "pass a number strictly greater than 0",
            None,
        ));
    }
    Ok(n)
}

pub fn count(
    v: &Value,
    default: usize,
    min: usize,
    max: usize,
    label: &str,
) -> Result<usize> {
    if v.is_null() {
        return Ok(default);
    }
    v.as_f64()
        .filter(|x| x.is_finite() && x.fract() == 0. && *x >= min as f64 && *x <= max as f64)
        .map(|x| x as usize)
        .ok_or_else(|| {
            let range = if max == usize::MAX {
                format!("an integer >= {min}")
            } else {
                format!("an integer in {min}..={max}")
            };
            diag::err(
                "BA302",
                format!("{label} must be {range}"),
                Some(&v.to_string()),
                "",
                None,
            )
        })
}

pub fn point(v: &Value, label: &str) -> Result<Vec3> {
    if let Some(obj) = v.as_object()
        && let Some(pos) = obj.get("pos")
    {
        return point(pos, label);
    }
    ensure!(
        v.as_array().is_some_and(|a| a.len() == 3),
        diag::Diagnostic::new("BA302", format!("{label} must be [x, y, z], got {v}"))
    );
    Ok(Vec3::new(
        num(&v[0], label)?,
        num(&v[1], label)?,
        num(&v[2], label)?,
    ))
}

pub fn flag(v: &Value, default: bool, label: &str) -> Result<bool> {
    if v.is_null() {
        return Ok(default);
    }
    v.as_bool().ok_or_else(|| {
        diag::err(
            "BA302",
            format!("{label} must be true or false"),
            Some(&v.to_string()),
            "",
            None,
        )
    })
}

pub fn bounds(g: &Geometry) -> (Vec3, Vec3) {
    g.positions.iter().map(|&p| Vec3::from_array(p)).fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(lo, hi), p| (lo.min(p), hi.max(p)),
    )
}

/// Signed distance between two axis-aligned bounding boxes (negative when overlapping).
pub fn aabb_gap(a0: Vec3, a1: Vec3, b0: Vec3, b1: Vec3) -> f32 {
    let sep = (a0 - b1).max(b0 - a1);
    let outside = sep.max(Vec3::ZERO);
    if outside.length_squared() > 0. {
        outside.length()
    } else {
        sep.max_element()
    }
}

/// Auto-orient a closed mesh outward: flip all triangles when signed volume is negative.
pub fn orient(g: &mut Geometry) {
    let Some(&p) = g.positions.first() else {
        return;
    };
    let origin = Vec3::from_array(p).as_dvec3();
    let volume: f64 = g
        .indices
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|i| DVec3::from(Vec3::from_array(g.positions[i as usize])) - origin);
            a.dot(b.cross(c))
        })
        .sum();
    if volume < 0. {
        let flip = |face: &mut [u32; 3]| face.swap(1, 2);
        if g.indices.len() >= PARALLEL_MESH {
            g.indices.par_iter_mut().with_min_len(4096).for_each(flip);
        } else {
            g.indices.iter_mut().for_each(flip);
        }
    }
}

/// Guard against real `u32` vertex-index and byte-size integer overflow.
pub fn check_size(verts: usize, tris: usize) -> Result<()> {
    ensure!(
        u32::try_from(verts).is_ok()
            && verts.checked_mul(std::mem::size_of::<[f32; 3]>()).is_some()
            && tris.checked_mul(std::mem::size_of::<[u32; 3]>()).is_some()
            && tris
                .checked_mul(3)
                .and_then(|c| u32::try_from(c).ok())
                .is_some(),
        diag::Diagnostic::new("BA302", format!("the mesh would have {verts} vertices and {tris} triangles, more than a mesh can hold | fix: lower the segment count"))
    );
    Ok(())
}

/// Box UV projection per triangle with independent seams on the dominant normal axis.
pub fn uv(g: &Geometry, (lo, hi): (Vec3, Vec3)) -> Vec<[f32; 2]> {
    let size = (hi - lo).max(Vec3::splat(f32::MIN_POSITIVE));
    let project = |face: &[u32; 3]| {
        let xyz = face.map(|i| Vec3::from_array(g.positions[i as usize]));
        let [a, b, c] = xyz;
        let n = (b.as_dvec3() - a.as_dvec3()).cross(c.as_dvec3() - a.as_dvec3());
        let axis = n.abs().max_position();
        xyz.map(|v| {
            let p = (v - lo) / size;
            let u = p[(axis + 1) % 3];
            [if n[axis] < 0. { 1. - u } else { u }, p[(axis + 2) % 3]]
        })
    };
    if g.indices.len() >= PARALLEL_MESH {
        let mut uv = vec![[0.; 2]; 3 * g.indices.len()];
        uv.par_chunks_exact_mut(3).zip(&g.indices).with_min_len(4096)
            .for_each(|(dst, face)| dst.copy_from_slice(&project(face)));
        uv
    } else {
        let mut uv = Vec::with_capacity(3 * g.indices.len());
        uv.extend(g.indices.iter().flat_map(project));
        uv
    }
}

pub fn require_solid(geometry: Geometry, fix: &str) -> Result<Geometry> {
    check_size(geometry.positions.len(), geometry.indices.len())?;
    let report = topology::inspect("", &geometry, &Transform::default());
    if report["watertight"] != true || !report["signed_volume"].as_f64().is_some_and(|v| v > 0.) {
        return Err(diag::err(
            "BA305",
            "not a closed positive-volume solid at mesh precision",
            None,
            fix,
            None,
        ));
    }
    Ok(geometry)
}


/// Shape validation leaves a valid input borrowed and returns a replacement only
/// when welding f32-collapsed triangles repaired the solid.
pub struct Validation {
    pub repaired: Option<Geometry>,
    pub bounds: (Vec3, Vec3),
    pub exact_identity: Option<bool>,
}

pub fn validate(g: &Geometry) -> Result<Validation> {
    check_size(g.positions.len(), g.indices.len())?;
    let degenerate = topology::has_degenerate_triangles(g);
    let repaired = if degenerate {
        crate::boolean::repair_degenerates(g).filter(|mesh| !mesh.indices.is_empty())
    } else {
        None
    };
    let g = repaired.as_ref().unwrap_or(g);
    ensure!(!g.indices.is_empty() && !g.positions.is_empty(), diag::Diagnostic::new("BA303", "the mesh is empty | fix: check dimensions and overlap"));
    // IEEE-754 f32 precision check: ensure coordinates can be squared in f32 without overflow.
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    let mut exact_identity = true;
    for &p in &g.positions {
        let p = Vec3::from_array(p);
        ensure!(
            p.is_finite() && (p * p).is_finite(),
            diag::Diagnostic::new("BA302", format!("coordinates {p} exceed f32 finite squared precision | fix: use smaller coordinates"))
        );
        exact_identity &= p.to_array().into_iter().all(|v| {
            let bits = v.to_bits();
            bits == 0 || (bits & 0x7fff_ffff) >= f32::MIN_POSITIVE.to_bits()
        });
        lo = lo.min(p);
        hi = hi.max(p);
    }
    let max_dim = (hi - lo).max_element();
    ensure!(
        max_dim > 0. && (max_dim * max_dim) >= f32::MIN_POSITIVE,
        diag::Diagnostic::new("BA302", format!("part size {max_dim} underflows normal f32 area precision | fix: use larger dimensions"))
    );
    Ok(Validation {
        repaired,
        bounds: (lo, hi),
        // Leave negative zero and subnormals to the original matrix path.
        // An unrepaired input must also be free of degenerates.
        exact_identity: (!degenerate).then_some(exact_identity),
    })
}

pub fn decal_quad(g: &Geometry, opts: &Value) -> Result<Geometry> {
    let side = opts.get("face").and_then(Value::as_str).unwrap_or("front");
    let (origin, u, v, n, fw, fh) = modify::face_frame(g, side)?;
    let (au, av) = match opts.get("at") {
        None | Some(Value::Null) => (0.5, 0.5),
        Some(Value::Array(arr)) if arr.len() == 2 => (num(&arr[0], "at[0]")?, num(&arr[1], "at[1]")?),
        Some(other) => return Err(diag::err("BA104", "decal 'at' must be [u, v] in 0..1", Some(&other.to_string()), "", None)),
    };
    let w = positive(&opts["w"], "decal width")?;
    let h = positive(&opts["h"], "decal height")?;
    let rot_deg = opts.get("rot").filter(|x| !x.is_null()).map(|x| num(x, "rot")).transpose()?.unwrap_or(0.);
    let offset = opts.get("offset").filter(|x| !x.is_null()).map(|x| num(x, "offset")).transpose()?.unwrap_or(0.0005);
    let (s, c) = rot_deg.to_radians().sin_cos();
    let ru = u * c + v * s;
    let rv = -u * s + v * c;
    let center = origin + u * ((au - 0.5) * fw) + v * ((av - 0.5) * fh) + n * offset;
    let hw = w * 0.5;
    let hh = h * 0.5;
    let positions = vec![
        (center - ru * hw - rv * hh).to_array(),
        (center + ru * hw - rv * hh).to_array(),
        (center + ru * hw + rv * hh).to_array(),
        (center - ru * hw + rv * hh).to_array(),
    ];
    let indices = vec![[0, 1, 2], [0, 2, 3]];
    Ok(Geometry { positions, indices })
}

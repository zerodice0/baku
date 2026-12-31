use super::{UsdMeshFrame, with_stage};
use crate::mesh::Mesh;
use crate::strands::alembic::{self, CurveControls};
use openusd::{tf::Token, usd::{InterpolationType, Prim, TimeCode}, vt::Value};
use std::path::Path;

/// Sample a point or curve primitive through the composed stage. The resulting
/// render cage is object-local; the cache's scale belongs to its transform.
pub fn read_composed_cache_nonmesh(
    bytes: Vec<u8>,
    origin: &Path,
    load: &impl Fn(&str) -> Result<Vec<u8>, String>,
    object_path: &str,
    time: f64,
    interpolate: bool,
    render: bool,
) -> Result<UsdMeshFrame, String> {
    with_stage(bytes, origin, load, |stage, _| {
        let prim = stage.prim(object_path).map_err(|e| e.to_string())?;
        let kind = prim.type_name().map_err(|e| e.to_string())?;
        let time = TimeCode::new(time);
        let sample = Sample { prim: &prim, time };
        let varying = match kind.as_ref().map(|k| k.as_str()) {
            Some("BasisCurves" | "NurbsCurves") => {
                let counts = prim.attribute("curveVertexCounts");
                let range = counts.bracketing_time_samples(time).map_err(|e| e.to_string())?;
                if let Some((lo, hi)) = range.filter(|(lo, hi)| lo != hi) {
                    counts.get_at::<Vec<i32>>(TimeCode::new(lo)).map_err(|e| e.to_string())?
                        != counts.get_at::<Vec<i32>>(TimeCode::new(hi)).map_err(|e| e.to_string())?
                } else { false }
            }
            Some("Points") => {
                let attr = prim.attribute("points");
                let range = attr.bracketing_time_samples(time).map_err(|e| e.to_string())?;
                let count = |frame| -> Result<usize, String> {
                    Ok(match attr.get_at::<Value>(TimeCode::new(frame)).map_err(|e| e.to_string())? {
                        Some(Value::Vec3fVec(v)) => v.len(),
                        _ => 0,
                    })
                };
                if let Some((lo, hi)) = range.filter(|(lo, hi)| lo != hi) {
                    count(lo)? != count(hi)?
                } else { false }
            }
            _ => false,
        };
        if !interpolate || varying {
            stage.set_interpolation(InterpolationType::Held);
        }
        let positions = sample.points()?;
        let mesh = match kind.as_ref().map(|k| k.as_str()) {
            Some("Points") => {
                let (widths, interpolation) = sample.widths()?;
                let radii = if interpolation == "constant" {
                    vec![widths.first().map_or(0.01, |w| w * 0.5); positions.len()]
                } else {
                    (0..positions.len()).map(|i| widths.get(i).map_or(0.01, |w| w * 0.5)).collect()
                };
                alembic::points(&positions, &radii)
            }
            Some("BasisCurves" | "NurbsCurves") if positions.is_empty() => Some(Mesh {
                face_offsets: vec![0].into(), ..Default::default()
            }),
            Some("BasisCurves") => alembic::sampled_mesh(&sample.basis(positions)?, render, 64_000_000),
            Some("NurbsCurves") => alembic::sampled_mesh(&sample.nurbs(positions)?, render, 64_000_000),
            _ => return Err(format!("'{object_path}' is not a USD point or curve primitive")),
        }.ok_or("cannot tessellate USD cache geometry within the render budget")?;
        Ok(UsdMeshFrame { mesh, generic_attributes: Vec::new(), velocities: None, topology_varying: varying })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_files_usd_nonmesh_frames_move_points_and_curve_controls() {
        let bytes = br#"#usda 1.0
def Points "P" {
    point3f[] points.timeSamples = { 1: [(0, 0, 0)], 3: [(4, 0, 0)] }
    float[] widths = [2] ( interpolation = "constant" )
}
def BasisCurves "C" {
    uniform token type = "linear"
    int[] curveVertexCounts = [2]
    point3f[] points.timeSamples = { 1: [(0, 0, 0), (0, 1, 0)], 3: [(4, 0, 0), (4, 1, 0)] }
    float[] widths = [2] ( interpolation = "constant" )
}
"#;
        for object in ["/P", "/C"] {
            let mesh = |time, interpolate| read_composed_cache_nonmesh(
                bytes.to_vec(), Path::new("fixture.usda"), &|_| Err("unexpected dependency".into()),
                object, time, interpolate, false,
            ).unwrap().mesh;
            let a = mesh(1., true);
            let b = mesh(2., true);
            let held = mesh(2., false);
            assert!(!a.positions.is_empty());
            assert_eq!(a.positions, held.positions);
            assert_eq!(a.face_offsets, b.face_offsets);
            for (p, q) in a.positions.iter().zip(&b.positions) {
                assert!((q[0] - p[0] - 2.).abs() < 1e-5, "{object}: {p:?} {q:?}");
                assert!((q[1] - p[1]).abs() < 1e-5 && (q[2] - p[2]).abs() < 1e-5);
            }
        }
    }
}

struct Sample<'a> {
    prim: &'a Prim,
    time: TimeCode,
}

impl Sample<'_> {
    fn value(&self, name: &str) -> Result<Option<Value>, String> {
        self.prim.attribute(name).get_at::<Value>(self.time).map_err(|e| e.to_string())
    }

    fn token(&self, name: &str, default: &str) -> Result<String, String> {
        Ok(self.prim.attribute(name).get_at::<Token>(self.time).map_err(|e| e.to_string())?
            .map_or_else(|| default.to_owned(), |t| t.as_str().to_owned()))
    }

    fn points(&self) -> Result<Vec<[f32; 3]>, String> {
        match self.value("points")? {
            Some(Value::Vec3fVec(v)) => Ok(v.into_iter().map(|p| [p.x, p.y, p.z]).collect()),
            None => Ok(Vec::new()),
            _ => Err("invalid USD points".into()),
        }
    }

    fn counts(&self, name: &str) -> Result<Vec<u32>, String> {
        match self.value(name)? {
            Some(Value::IntVec(v)) => v.into_iter().map(|i| u32::try_from(i).map_err(|e| e.to_string())).collect(),
            _ => Err(format!("missing USD {name}")),
        }
    }

    fn floats(&self, name: &str) -> Result<Vec<f32>, String> {
        Ok(match self.value(name)? {
            Some(Value::FloatVec(v)) => v,
            Some(Value::DoubleVec(v)) => v.into_iter().map(|x| x as f32).collect(),
            _ => Vec::new(),
        })
    }

    fn widths(&self) -> Result<(Vec<f32>, String), String> {
        let attr = self.prim.attribute("widths");
        let interp = attr.metadata::<Token>("interpolation").map_err(|e| e.to_string())?
            .map_or_else(|| "vertex".to_owned(), |t| t.as_str().to_owned());
        Ok((self.floats("widths")?, interp))
    }

    fn basis(&self, positions: Vec<[f32; 3]>) -> Result<CurveControls, String> {
        let counts = self.counts("curveVertexCounts")?;
        let kind = if self.token("type", "cubic")? == "cubic" {
            match self.token("basis", "bezier")?.as_str() { "bezier" => 2, "bspline" => 3, "catmullRom" => 0, _ => 1 }
        } else { 1 };
        let cyclic = self.token("wrap", "nonperiodic")? == "periodic";
        let orders = vec![if kind == 1 { 2 } else { 4 }; counts.len()];
        let controls = alembic::archive_controls(&positions, &counts, kind, &orders, cyclic)
            .ok_or("invalid USD basis curve control points")?;
        let (widths, interpolation) = self.widths()?;
        let mut radii = vec![0.01; controls.indices.len()];
        if let Some(&first) = widths.first() {
            if interpolation == "constant" || widths.len() == 1 {
                radii.fill(first * 0.5);
            } else if interpolation == "vertex" && kind == 2 {
                for (r, &j) in radii.iter_mut().zip(&controls.indices) { *r = widths[j.min(widths.len() - 1)] * 0.5; }
            } else if interpolation == "varying" && !cyclic && matches!(kind, 0 | 3) {
                let (mut at, mut input) = (0, 0);
                for &count in &controls.counts {
                    let count = count as usize;
                    let n = count.saturating_sub(2).max(2);
                    let Some(w) = widths.get(input..input + n) else { break; };
                    for (i, r) in radii[at..at + count].iter_mut().enumerate() { *r = w[i.saturating_sub(1).min(n - 1)] * 0.5; }
                    at += count;
                    input += n;
                }
            } else {
                for (r, w) in radii.iter_mut().zip(widths) { *r = w * 0.5; }
            }
        }
        let len = controls.counts.len();
        Ok(CurveControls {
            positions: controls.indices.into_iter().map(|i| positions[i]).collect(), radii,
            counts: controls.counts, kinds: vec![kind; len], cyclic: vec![cyclic; len],
            resolution: vec![12; len], left: controls.left, right: controls.right,
            weights: Vec::new(), orders: controls.orders, knot_modes: vec![0; len], custom_knots: Vec::new(),
        })
    }

    fn nurbs(&self, positions: Vec<[f32; 3]>) -> Result<CurveControls, String> {
        let counts = self.counts("curveVertexCounts")?;
        let orders = self.counts("order")?;
        if counts.len() != orders.len() { return Err("invalid USD NURBS order count".into()); }
        let weights = self.floats("pointWeights")?;
        let knots = self.floats("knots")?;
        let (widths, interpolation) = self.widths()?;
        let n = counts.len();
        let mut out = CurveControls {
            positions: Vec::new(), radii: Vec::new(), counts: Vec::with_capacity(n),
            kinds: vec![3; n], cyclic: Vec::with_capacity(n), resolution: vec![12; n],
            left: Vec::new(), right: Vec::new(), weights: Vec::new(), orders: Vec::with_capacity(n),
            knot_modes: Vec::with_capacity(n), custom_knots: Vec::new(),
        };
        let (mut offset, mut knot) = (0, 0);
        for (i, (count, order)) in counts.into_iter().zip(orders).enumerate() {
            let (count, order) = (count as usize, order as usize);
            let p = positions.get(offset..offset + count).ok_or("invalid USD NURBS control point count")?;
            let k = knots.get(knot..knot + count + order).ok_or("invalid USD NURBS knot count")?;
            let degree = order.saturating_sub(1);
            let cyclic = degree != 0 && degree < count && p[..degree] == p[count - degree..];
            let keep = if cyclic { count - degree } else { count };
            out.positions.extend_from_slice(&p[..keep]);
            if weights.len() == positions.len() { out.weights.extend_from_slice(&weights[offset..offset + keep]); }
            out.radii.extend((0..keep).map(|j| {
                let width = if interpolation == "constant" || widths.len() == 1 { widths.first() }
                    else if interpolation == "varying" { widths.get(i) }
                    else if interpolation == "vertex" { widths.get(offset + j) }
                    else { None };
                width.map_or(0.01, |w| w * 0.5)
            }));
            out.counts.push(keep as u32);
            out.orders.push(order.clamp(2, 127) as i8);
            out.cyclic.push(cyclic);
            out.knot_modes.push(4);
            out.custom_knots.extend(k[..keep + order].iter().map(|&k| k.max(0.0)));
            offset += count;
            knot += count + order;
        }
        Ok(out)
    }
}

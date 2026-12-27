//! Scalar point channels (radius, tilt, opacity) edited by the value transform modes.

use super::{Geometry, Storage};
use crate::dom::{NativeEngine, Result, ShimError};
use ba_blend::grease_pencil as gp;

/// Which kind of point a [`Geometry`] entry exposes to the value modes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ValueTarget {
    /// The control point of a legacy Bezier key.
    Knot,
    /// A legacy poly or NURBS point.
    SplinePoint,
    Curves,
    GreasePencil,
    Meta,
    /// Selectable data without an editable channel.
    Inert,
}

impl Geometry {
    pub fn value_target(&self, engine: &NativeEngine, point: usize) -> Result<ValueTarget> {
        Ok(match &self.storage {
            Storage::Spline { bezier: true, .. } if point % 3 == 1 => ValueTarget::Knot,
            Storage::Spline { bezier: false, .. } => ValueTarget::SplinePoint,
            Storage::Meta(_) => ValueTarget::Meta,
            Storage::Attribute { owner, handle: false, .. } => match engine.value(*owner)?.ty() {
                gp::DRAWING => ValueTarget::GreasePencil,
                "Curves" => ValueTarget::Curves,
                _ => ValueTarget::Inert,
            },
            _ => ValueTarget::Inert,
        })
    }

    pub fn is_cyclic(&self) -> bool {
        matches!(&self.storage, Storage::Spline { spline, .. } if spline.flags[0] & 1 != 0)
    }

    /// Points per control point: Bezier keys expose both handles around the knot.
    pub fn stride(&self) -> usize {
        if matches!(&self.storage, Storage::Spline { bezier: true, .. }) { 3 } else { 1 }
    }
}

impl NativeEngine {
    /// The current `field` value of every point; missing channels read as Blender's initial value.
    pub fn transform_values(&self, data: &Geometry, field: &str) -> Result<Vec<f32>> {
        let n = data.points.len();
        Ok(match &data.storage {
            Storage::Spline { spline, bezier, .. } => (0..n).map(|i| {
                let p = &spline.points[if *bezier { i / 3 } else { i }];
                if field == "tilt" { p.tilt } else { p.radius }
            }).collect(),
            Storage::Meta(handles) => handles.iter().map(|&h| {
                let v = self.value(h)?;
                Ok(v.float(if v.int("flag") & 16 != 0 { "rad" } else { "s" }))
            }).collect::<Result<_>>()?,
            Storage::Attribute { owner, .. } => {
                let raw = self.value(*owner)?;
                let default = match field { "opacity" => 1., "radius" => 0.01, _ => 0. };
                let attribute = gp::attr(raw, gp::GEOMETRY, field);
                (0..n).map(|i| attribute.and_then(|a| a.float::<1>(i)).map_or(default, |v| v[0])).collect()
            }
            Storage::Lattice(_) | Storage::Bones(_) => vec![0.; n],
        })
    }

    /// Stores changed values. A Curves channel is created even when no value changes, as
    /// Blender adds it when the transform starts.
    pub fn write_transform_values(&mut self, data: &Geometry, field: &str, updates: &[(usize, f32)]) -> Result<()> {
        match &data.storage {
            Storage::Spline { data: curve, handle, spline, bezier, .. } => {
                if updates.is_empty() { return Ok(()); }
                let mut spline = spline.clone();
                for &(i, value) in updates {
                    let p = spline.points.get_mut(if *bezier { i / 3 } else { i }).ok_or_else(|| ShimError::invalid("spline point"))?;
                    if field == "tilt" { p.tilt = value; } else { p.radius = value; }
                }
                self.legacy_write_edit_spline(*curve, Some(*handle), &spline, false).map(|_| ())
            }
            Storage::Meta(handles) => {
                if updates.is_empty() { return Ok(()); }
                for &(i, _) in updates { self.writable(handles[i])?; }
                self.edit(|edit| {
                    for &(i, value) in updates {
                        let key = handles[i].key;
                        let name = if edit.value(key)?.int("flag") & 16 != 0 { "rad" } else { "s" };
                        edit.floats(key, name, &[value])?;
                    }
                    Ok(())
                })
            }
            Storage::Attribute { owner, .. } => {
                let raw = self.value(*owner)?;
                let drawing = raw.ty() == gp::DRAWING;
                if !drawing && raw.ty() != "Curves" { return Ok(()); }
                let missing = gp::attr(raw, gp::GEOMETRY, field).is_none();
                if drawing {
                    let default = match field { "opacity" => 1., "radius" => 0.01, _ => 0. };
                    let rows: Vec<_> = updates.iter().map(|&(i, v)| (i, [v])).collect();
                    if rows.is_empty() { return Ok(()); }
                    self.gp_patch_samples::<1, 4>(*owner, field, gp::AttrType(5), false, [default], &rows)
                } else {
                    if updates.is_empty() && !missing { return Ok(()); }
                    let mut values = self.transform_values(data, field)?;
                    for &(i, value) in updates { values[i] = value; }
                    self.curves_attribute_set_floats(*owner, field, "POINT", 1, &values)
                }
            }
            Storage::Lattice(_) | Storage::Bones(_) => Ok(()),
        }
    }
}

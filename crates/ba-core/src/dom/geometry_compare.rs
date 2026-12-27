//! `bke::compare_geometry::compare_curves`, for `Curves.unit_test_compare` and Grease Pencil
//! drawings.

use super::{Handle, NativeEngine, Result, ShimError};
use ba_blend::{Endian, Value};

struct Attribute<'a> {
    name: &'a str,
    domain: i64,
    data_type: i64,
    values: &'a [u8],
    single: bool,
}

impl Attribute<'_> {
    fn stride(&self) -> usize {
        match self.data_type {
            0 | 1 => 1,
            2 | 3 | 5 | 9 => 4,
            4 | 6 => 8,
            7 => 12,
            8 => 64,
            _ => 16,
        }
    }

    fn element(&self, index: usize) -> Result<&[u8]> {
        let stride = self.stride();
        let start = if self.single { 0 } else { index * stride };
        self.values.get(start..start + stride).ok_or_else(|| ShimError::invalid("truncated attribute"))
    }

    /// Whether two elements differ by more than `compare_threshold_relative` allows.
    fn differs(&self, a: &[u8], b: &[u8], endian: Endian, threshold: f32) -> bool {
        // Float, Float2, Float3, Float4x4, ColorFloat, Quaternion and Float4.
        if !matches!(self.data_type, 5 | 6 | 7 | 8 | 10 | 11 | 13) {
            return a != b;
        }
        let float = |bytes: &[u8]| {
            let bytes = [bytes[0], bytes[1], bytes[2], bytes[3]];
            match endian { Endian::Little => f32::from_le_bytes(bytes), Endian::Big => f32::from_be_bytes(bytes) }
        };
        a.chunks_exact(4).zip(b.chunks_exact(4)).any(|(a, b)| {
            let (a, b) = (float(a), float(b));
            let scale = if b.abs() < 1. { 1. } else { a.abs().max(b.abs()) };
            (a - b).abs() > threshold * scale
        })
    }
}

/// The attributes `verify_attributes_compatible` compares, by name.
fn attributes<'a>(geometry: Value<'a>) -> Result<Vec<Attribute<'a>>> {
    let count = geometry.int("attribute_storage.dna_attributes_num").max(0) as usize;
    let mut result = Vec::with_capacity(count);
    for row in geometry.array("attribute_storage.dna_attributes").take(count) {
        let name = row.string("name");
        if name.starts_with(".a_") || name.starts_with(".pn.")
            || matches!(name, ".uv_select_vert" | ".uv_select_edge" | ".uv_select_face")
        {
            continue;
        }
        let data = row.follow("data").ok_or_else(|| ShimError::missing("attribute storage"))?;
        result.push(Attribute {
            name,
            domain: row.int("domain"),
            data_type: row.int("data_type"),
            values: data.data("data").unwrap_or_default(),
            single: row.int("storage_type") == 1,
        });
    }
    result.sort_by_key(|a| a.name);
    Ok(result)
}

impl NativeEngine {
    /// `mismatch_to_string` of comparing the `geometry` of two Curves or drawings, "Same"
    /// when they match.
    pub fn compare_curves_geometry(&self, a: Handle, b: Handle, threshold: f32) -> Result<&'static str> {
        let geometry = |h| -> Result<Value<'_>> {
            self.value(h)?.field("geometry").ok_or_else(|| ShimError::value("expected curves geometry"))
        };
        let (a, b) = (geometry(a)?, geometry(b)?);
        let points = a.int("point_num").max(0) as usize;
        let curves = a.int("curve_num").max(0) as usize;
        if points != b.int("point_num").max(0) as usize {
            return Ok("The number of points is different");
        }
        if curves != b.int("curve_num").max(0) as usize {
            return Ok("The number of curves is different");
        }
        let (first, second) = (attributes(a)?, attributes(b)?);
        if first.iter().map(|a| a.name).ne(second.iter().map(|a| a.name)) {
            return Ok("The sets of attribute ids are different");
        }
        if first.iter().zip(&second).any(|(a, b)| (a.domain, a.data_type) != (b.domain, b.data_type)) {
            return Ok("Some attributes with the same name have different types");
        }
        let endian = self.document().header().endian;
        // Point (0) and curve (4) domains, in Blender's order.
        for (domain, len, message) in [
            (0, points, "Some values of the point attributes are different"),
            (4, curves, "Some values of the curve attributes are different"),
        ] {
            let columns: Vec<_> = first.iter().zip(&second).filter(|(a, _)| a.domain == domain).collect();
            let row = |second: bool, index: usize| -> Result<Vec<&[u8]>> {
                columns.iter().map(|(a, b)| if second { b.element(index) } else { a.element(index) }).collect()
            };
            let mut differs = false;
            for index in 0..len {
                for (a, b) in &columns {
                    differs |= a.differs(a.element(index)?, b.element(index)?, endian, threshold);
                }
            }
            if differs {
                // The same elements in another order.
                let sorted = |second| -> Result<Vec<Vec<&[u8]>>> {
                    let mut rows = (0..len).map(|i| row(second, i)).collect::<Result<Vec<_>>>()?;
                    rows.sort_unstable();
                    Ok(rows)
                };
                return Ok(if sorted(false)? == sorted(true)? {
                    "The geometries are the same up to a change of indices"
                } else {
                    message
                });
            }
        }
        if curves > 0 && a.data("curve_offsets") != b.data("curve_offsets") {
            return Ok("The curve topology is different");
        }
        Ok("Same")
    }
}

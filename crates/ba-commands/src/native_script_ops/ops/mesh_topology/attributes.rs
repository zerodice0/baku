use super::*;
use ba_core::dom::MeshAttributeInfo;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Float(usize), Int(usize), Short2, Byte, Bool, Color, ByteColor,
}

impl Kind {
    fn of(name: &str) -> Option<Self> {
        Some(match name {
            "FLOAT" => Self::Float(1), "FLOAT2" => Self::Float(2), "FLOAT_VECTOR" => Self::Float(3),
            "FLOAT4" => Self::Float(4), "INT" => Self::Int(1), "INT32_2D" => Self::Int(2),
            "INT16_2D" => Self::Short2, "INT8" => Self::Byte, "BOOLEAN" => Self::Bool,
            "FLOAT_COLOR" => Self::Color, "BYTE_COLOR" => Self::ByteColor,
            _ => return None,
        })
    }

    fn width(self) -> usize {
        match self {
            Self::Float(n) | Self::Int(n) => n,
            Self::Short2 => 2, Self::Byte | Self::Bool => 1, Self::Color | Self::ByteColor => 4,
        }
    }

    fn color(self) -> bool { matches!(self, Self::Color | Self::ByteColor) }
    fn integer(self) -> bool { matches!(self, Self::Int(_) | Self::Short2 | Self::Byte | Self::Bool) }

    fn key(self) -> &'static str {
        match self {
            Self::Float(1) => "value_float", Self::Float(2) => "value_float_vector_2d",
            Self::Float(3) => "value_float_vector_3d", Self::Float(_) => "value_float_vector_4d",
            Self::Int(2) | Self::Short2 => "value_int_vector_2d", Self::Int(_) | Self::Byte => "value_int",
            Self::Bool => "value_bool", Self::Color | Self::ByteColor => "value_color",
        }
    }

    fn read(self, kw: &Kw) -> Rna<[f64; 4]> {
        let key = self.key();
        let Some(value) = kw.get(key) else { return Ok(if self.color() { [1.0; 4] } else { [0.0; 4] }); };
        let invalid = || ShimError::value(format!("invalid '{key}' attribute value"));
        let number = |v: &Value| v.as_f64().filter(|v| v.is_finite() && (!self.integer() || v.fract() == 0.0)).ok_or_else(invalid);
        let mut out = [0.0; 4];
        if self == Self::Bool { out[0] = f64::from(u8::from(value.as_bool().ok_or_else(invalid)?)); }
        else if self.width() == 1 { out[0] = number(value)?; }
        else {
            let row = value.as_array().filter(|row| row.len() == self.width()).ok_or_else(invalid)?;
            for (dst, v) in out.iter_mut().zip(row) { *dst = number(v)?; }
        }
        match self {
            Self::Int(_) | Self::Short2 | Self::Byte => {
                for v in &mut out { *v = v.clamp(i32::MIN as f64, i32::MAX as f64); }
                if self == Self::Short2 { out = out.map(|v| (v as i32 as i16) as f64); }
                if self == Self::Byte { out[0] = (out[0] as i32 as i8) as f64; }
            }
            Self::ByteColor => {
                for i in 0..4 {
                    let byte = if i < 3 { encode_srgb(out[i]) } else { unit_byte(out[i]) };
                    let v = f64::from(byte) / 255.0;
                    out[i] = if i == 3 { v } else if v < 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

fn unit_byte(v: f64) -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 }

fn encode_srgb(v: f64) -> u8 {
    unit_byte(if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 })
}

fn convert(value: [f64; 4], src: Kind, dst: Kind) -> [f64; 4] {
    if src == dst { return value; }
    let n = src.width();
    let avg = if src.color() {
        value[0] * 0.2126 + value[1] * 0.7152 + value[2] * 0.0722
    } else { value[..n].iter().sum::<f64>() / n as f64 };
    if dst == Kind::Bool {
        let on = if src == Kind::ByteColor { value[..3].iter().any(|&x| x > 0.0) }
            else if n == 1 || src.color() { avg > 0.0 }
            else { value[..n].iter().any(|&x| x != 0.0) };
        return [f64::from(u8::from(on)), 0.0, 0.0, 0.0];
    }
    if dst.width() == 1 {
        let scalar = if src.integer() && n == 2 && dst.integer() {
            let [a, b, ..] = value.map(|v| v as i64);
            (a + (b - a) / 2) as f64
        } else { avg };
        return [if dst == Kind::Byte { scalar.clamp(-128.0, 127.0) } else { scalar }, 0.0, 0.0, 0.0];
    }
    let mut result = if n == 1 { [value[0]; 4] } else { value };
    if dst.color() && n < 4 { result[3] = 1.0; }
    if src == Kind::ByteColor && dst.integer() {
        for i in 0..dst.width() { result[i] = f64::from(encode_srgb(result[i])); }
    }
    if dst == Kind::Short2 { result = result.map(|v| (v as i32 as i16) as f64); }
    result
}

fn active(e: &NativeEngine, t: &Targets) -> Rna<Option<MeshAttributeInfo>> {
    let Some(data) = t.active(e).map(|o| e.ptr(o, "data")).transpose()?.flatten() else { return Ok(None); };
    let index = e.value(data)?.int("attributes_active_index");
    let Ok(index) = usize::try_from(index) else { return Ok(None); };
    Ok(e.mesh_attributes(data)?.into_iter().nth(index))
}

pub(super) fn poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    edit_poll(e, t, mode) && active(e, t).is_ok_and(|a| a.is_some_and(|a| Kind::of(a.data_type).is_some()))
}

pub(super) fn set(e: &mut NativeEngine, kw: &Kw, t: &Targets) -> Rna<&'static str> {
    let Some(active) = active(e, t)? else { return Ok("CANCELLED"); };
    let Some(src) = Kind::of(active.data_type) else { return Ok("CANCELLED"); };
    let value = src.read(kw)?;
    let mode = e.mesh_select_mode()?;
    let mut applied = false;
    for object in edit_objects(e, t)? {
        let Some(attribute) = e.mesh_attributes(object)?.into_iter().find(|a| a.name == active.name) else { continue; };
        let Some(dst) = Kind::of(attribute.data_type) else { continue; };
        let converted = convert(value, src, dst);
        let state = e.mesh_edit_selection(object)?;
        let selected = match attribute.domain {
            "POINT" => state.domain_ids(0).collect::<Vec<_>>(),
            "EDGE" => state.domain_ids(1).collect(),
            "FACE" => state.domain_ids(2).collect(),
            "CORNER" => {
                let mesh = e.mesh_read(object)?;
                let mut corners = Vec::new();
                for (i, range) in mesh.face_offsets.windows(2).enumerate() {
                    let face = mode & 4 != 0 && state.flags[2][i] != 0 && state.hidden[2][i] == 0;
                    for j in range[0] as usize..range[1] as usize {
                        let v = mesh.corner_verts[j] as usize;
                        if face || mode & 3 != 0 && state.flags[0][v] != 0 && state.hidden[0][v] == 0 { corners.push(j); }
                    }
                }
                corners
            }
            _ => continue,
        };
        applied = true;
        if selected.is_empty() { continue; }
        let n = dst.width();
        if attribute.name == "position" {
            let mut positions = e.foreach_get_floats(object, "vertices", "co", 3)?;
            fill_rows(&mut positions, &selected, &converted.map(|v| v as f32)[..3]);
            e.foreach_set_floats(object, "vertices", "co", &positions)?;
        } else if dst.integer() {
            let mut rows = e.foreach_get_ints(object, "attributes", &attribute.name, n)?;
            fill_rows(&mut rows, &selected, &converted.map(|v| v as i32)[..n]);
            e.foreach_set_ints(object, "attributes", &attribute.name, &rows)?;
        } else {
            let mut rows = e.foreach_get_floats(object, "attributes", &attribute.name, n)?;
            fill_rows(&mut rows, &selected, &converted.map(|v| v as f32)[..n]);
            e.foreach_set_floats(object, "attributes", &attribute.name, &rows)?;
        }
    }
    Ok(if applied { "FINISHED" } else { "CANCELLED" })
}

fn fill_rows<T: Copy>(rows: &mut [T], selected: &[usize], value: &[T]) {
    let n = value.len();
    for &i in selected.iter() { rows[i * n..(i + 1) * n].copy_from_slice(value); }
}

pub(super) fn colors(e: &mut NativeEngine, kw: &Kw, t: &Targets, reverse: bool) -> Rna<&'static str> {
    let ccw = flag(kw, "use_ccw", false)?;
    for object in edit_objects(e, t)? {
        let Some(data) = e.ptr(object, "data")? else { continue; };
        let name = e.value(data)?.string("active_color_attribute").to_owned();
        let Some(attr) = e.mesh_attributes(data)?.into_iter().find(|a| a.name == name && a.domain == "CORNER" && Kind::of(a.data_type).is_some_and(Kind::color)) else { continue; };
        let state = e.mesh_edit_selection(object)?;
        if state.domain_ids(2).next().is_none() { continue; }
        let mesh = e.mesh_read(object)?;
        let mut colors = e.foreach_get_floats(data, "color_attributes", &name, 4)?;
        let rows = colors.as_chunks_mut::<4>().0;
        for f in state.domain_ids(2) {
            let row = &mut rows[mesh.face_offsets[f] as usize..mesh.face_offsets[f + 1] as usize];
            if reverse { row.reverse(); } else if ccw { row.rotate_left(1); } else { row.rotate_right(1); }
        }
        if attr.data_type == "BYTE_COLOR" {
            use ba_core::dom::{MeshAttributeDomain, MeshAttributeType, MeshAttributeValues};
            let bytes: Vec<_> = rows.iter().flat_map(|&[r, g, b, a]| [encode_srgb(r.into()), encode_srgb(g.into()), encode_srgb(b.into()), unit_byte(a.into())]).collect();
            e.mesh_attribute_set(data, &name, MeshAttributeDomain::Corner, MeshAttributeType::ByteColor, MeshAttributeValues::Bytes(&bytes))?;
        } else {
            e.foreach_set_floats(data, "color_attributes", &name, &colors)?;
        }
    }
    Ok("FINISHED")
}

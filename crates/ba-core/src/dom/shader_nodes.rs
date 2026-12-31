//! Shader node storage and the evaluated frame's id of a material.
use super::edit::{Edit, Key};
use super::nested::freestyle::{color_ramp_field, curve_mapping_field};
use super::{Handle, Kind, NativeEngine, Result, ShimError};
use crate::blend_bridge::ViewCurves;
use ba_blend::Endian;
use ba_scene_graph::Id;

/// Apply Blender's socket declaration changes after writing the RNA property.
pub(super) fn update_socket_availability(
    edit: &mut Edit<'_>,
    key: Key,
    path: &str,
    value: &serde_json::Value,
    authored_scalar: Option<(&str, i64)>,
) -> Result<bool> {
    let node = edit.value(key)?;
    let storage = node.follow("storage");
    // The storage view is from before this edit. Overlay the encoded RNA
    // value so a transition uses the new enum and unchanged sibling fields.
    let read = |field: &str| authored_scalar
        .filter(|(path, _)| *path == field)
        .map_or_else(|| storage.map_or(0, |s| s.int(field)), |(_, value)| value);
    let operation = value.as_str().unwrap_or_default();
    let kind = (node.string("idname"), path);
    if !matches!(kind,
        ("ShaderNodeMath" | "ShaderNodeVectorMath", "operation")
        | ("ShaderNodeMix", "data_type" | "factor_mode")
        | ("ShaderNodeMapRange", "data_type" | "interpolation_type")
        | ("ShaderNodeTexNoise", "noise_dimensions" | "noise_type")
        | ("ShaderNodeTexWhiteNoise", "noise_dimensions")
        | ("ShaderNodeTexVoronoi", "voronoi_dimensions" | "distance" | "feature")
        | ("ShaderNodeTexGabor", "gabor_type")
    ) {
        return Ok(false);
    }
    let available = |input, index, socket: ba_blend::Value<'_>| match kind.0 {
            "ShaderNodeMath" => match (input, index) {
                (true, 1) => Some(!matches!(
                    operation,
                    "SQRT" | "SIGN" | "CEIL" | "SINE" | "ROUND" | "FLOOR" | "COSINE"
                    | "ARCSINE" | "TANGENT" | "ABSOLUTE" | "RADIANS" | "DEGREES" | "FRACT"
                    | "ARCCOSINE" | "ARCTANGENT" | "INVERSE_SQRT" | "TRUNC" | "EXPONENT"
                    | "COSH" | "SINH" | "TANH"
                )),
                (true, 2) => Some(matches!(
                    operation, "COMPARE" | "MULTIPLY_ADD" | "WRAP" | "SMOOTH_MIN" | "SMOOTH_MAX" | "SMOOTHMIN" | "SMOOTHMAX"
                )),
                _ => None,
            },
            "ShaderNodeVectorMath" => {
                let scalar = matches!(operation, "DOT_PRODUCT" | "DISTANCE" | "LENGTH");
                match (input, index, socket.string("identifier")) {
                    (true, 1, _) => Some(!matches!(
                        operation,
                        "SINE" | "COSINE" | "TANGENT" | "CEIL" | "SCALE" | "FLOOR" | "LENGTH"
                        | "ABSOLUTE" | "FRACTION" | "NORMALIZE" | "SIGN" | "ROUND"
                    )),
                    (true, 2, _) => Some(matches!(operation, "WRAP" | "FACEFORWARD" | "MULTIPLY_ADD")),
                    (true, _, "Scale") => Some(matches!(operation, "SCALE" | "REFRACT")),
                    (false, _, "Vector") => Some(!scalar),
                    (false, _, "Value") => Some(scalar),
                    _ => None,
                }
            },
            "ShaderNodeMix" => {
                let kind = read("data_type");
                let vector_factor = kind == 1 && read("factor_mode") == 1;
                let name = socket.string("identifier");
                Some(match name {
                    "Factor_Float" => !vector_factor,
                    "Factor_Vector" => vector_factor,
                    _ => name.ends_with(match kind {
                        1 => "_Vector",
                        2 => "_Color",
                        14 | 16 => "_Rotation",
                        _ => "_Float",
                    }),
                })
            },
            "ShaderNodeMapRange" => {
                let socket_type = i64::from(read("data_type") == 48);
                Some(socket.int("type") == socket_type
                    && (!input || socket.string("name") != "Steps" || read("interpolation_type") == 1))
            },
            "ShaderNodeTexNoise" => {
                match (input, socket.string("identifier")) {
                    (true, "Vector") => Some(read("dimensions") != 1),
                    (true, "W") => Some(matches!(read("dimensions"), 1 | 4)),
                    (true, "Offset") => Some(!matches!(read("type"), 0 | 1)),
                    (true, "Gain") => Some(matches!(read("type"), 2 | 3)),
                    _ => None,
                }
            },
            "ShaderNodeTexWhiteNoise" => match (input, socket.string("identifier")) {
                (true, "Vector") => Some(read("custom1") != 1),
                (true, "W") => Some(matches!(read("custom1"), 1 | 4)),
                _ => None,
            },
            "ShaderNodeTexVoronoi" => {
                let dimensions = read("dimensions");
                let feature = read("feature");
                let point = feature < 3;
                match (input, socket.string("identifier")) {
                    (true, "Vector") => Some(dimensions != 1),
                    (true, "W") => Some(matches!(dimensions, 1 | 4)),
                    (true, "Detail" | "Roughness" | "Lacunarity") => Some(feature != 4),
                    (true, "Smoothness") => Some(feature == 2),
                    (true, "Exponent") => Some(read("distance") == 3 && dimensions != 1 && point),
                    (false, "Distance") => Some(feature != 4),
                    (false, "Color") => Some(point),
                    (false, "Position") => Some(point && dimensions != 1),
                    (false, "W") => Some(point && matches!(dimensions, 1 | 4)),
                    (false, "Radius") => Some(feature == 4),
                    _ => None,
                }
            },
            "ShaderNodeTexGabor" => match (input, socket.string("identifier")) {
                (true, "Orientation 2D") => Some(read("type") == 0),
                (true, "Orientation 3D") => Some(read("type") == 1),
                _ => None,
            },
            _ => unreachable!(),
        };
    let unavailable = super::nested::geometry::SOCK_UNAVAILABLE;
    for (input, field) in [(true, "inputs"), (false, "outputs")] {
        for (index, socket) in node.list(field).enumerate() {
            if let Some(enabled) = available(input, index, socket) {
                let old = socket.int("flag");
                let new = if enabled { old & !unavailable } else { old | unavailable };
                if old != new {
                    edit.int(Key::data(key.owner, socket.old()), "flag", new)?;
                }
            }
        }
    }
    Ok(true)
}

/// Update point blocks for both pointed-to node mappings and inline modifier mappings.
pub(super) fn write_curve_points(
    e: &mut Edit<'_>,
    key: Key,
    prefix: &str,
    curves: &[impl AsRef<[(f32, f32, i16)]>],
    default_handle: Option<i16>,
) -> Result<()> {
    let dna = e.file.dna();
    let schema = |ty| dna.find(ty).ok_or_else(|| ShimError::missing(ty));
    let cm = schema("CurveMap")?;
    let pt = schema("CurveMapPoint")?;
    let field = |ty, name| dna.field(ty, name).ok_or_else(|| ShimError::missing(name));
    let stride = dna.structure(cm).unwrap().size;
    let pt_stride = dna.structure(pt).unwrap().size;
    let count = field(cm, "totpoint")?.offset;
    let ptr = field(cm, "curve")?.offset;
    let default = field(cm, "default_handle_type")?.offset;
    let table = field(cm, "table")?.offset;
    let premul_table = field(cm, "premultable")?.offset;
    let [x, y, flag] = [
        field(pt, "x")?.offset,
        field(pt, "y")?.offset,
        field(pt, "flag")?.offset,
    ];
    let maps = format!("{prefix}cm");
    let old = e.value(key).ok().and_then(|value| value.field(&maps));
    if curves.len() > 4 {
        return Err(ShimError::range("at most four curves in a mapping"));
    }
    let width = e.file.header().pointer_size;
    let little = e.file.header().endian == Endian::Little;
    let short = |v: i16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
    let float = |v: f32| if little { v.to_le_bytes() } else { v.to_be_bytes() };
    for (i, pts) in curves.iter().enumerate() {
        let pts = pts.as_ref();
        let map = old.and_then(|m| m.at(i));
        let len = map.map_or(0, |m| m.int("totpoint"));
        if default_handle.is_none()
            && len == pts.len() as i64
            && map.is_some_and(|m| {
                m.array("curve")
                    .take(pts.len())
                    .map(|p| (p.float("x"), p.float("y"), p.int("flag") as i16))
                    .eq(pts.iter().copied())
            })
        {
            continue;
        }
        if !(2..=2048).contains(&pts.len()) {
            return Err(ShimError::range("a curve requires 2 to 2048 control points"));
        }
        let points = e.add(key.owner, "CurveMapPoint", pts.len())?;
        for (p, &(vx, vy, vf)) in e.bytes_mut(points)?.chunks_exact_mut(pt_stride).zip(pts) {
            p[x..x + 4].copy_from_slice(&float(vx));
            p[y..y + 4].copy_from_slice(&float(vy));
            p[flag..flag + 2].copy_from_slice(&short(vf));
        }
        let dst = &mut e.field(key, &maps)?[i * stride..][..stride];
        dst[count..count + 2].copy_from_slice(&short(pts.len() as i16));
        let ptr_bytes = if little { points.old.to_le_bytes() } else { points.old.to_be_bytes() };
        let ptr_bytes = if little { &ptr_bytes[..width] } else { &ptr_bytes[8 - width..] };
        dst[ptr..ptr + width].copy_from_slice(ptr_bytes);
        dst[table..table + width].fill(0);
        dst[premul_table..premul_table + width].fill(0);
        if let Some(h) = default_handle {
            dst[default..default + 2].copy_from_slice(&short(h));
        }
        if let Some(old) = map.map(|m| m.ptr("curve")).filter(|&addr| addr != 0) {
            e.delete(Key::data(key.owner, old))?;
        }
    }
    Ok(())
}

pub(super) fn add_linear_curve_mapping(
    e: &mut Edit<'_>,
    owner: u64,
    channels: usize,
    min: f32,
    max: f32,
) -> Result<Key> {
    let mapping = e.add(owner, "CurveMapping", 1)?;
    e.int(mapping, "flag", 17)?; // CUMA_DO_CLIP | CUMA_EXTEND_EXTRAPOLATE
    if channels == 4 {
        e.int(mapping, "cur", 3)?;
    }
    for (field, value) in [
        ("curr.xmin", min), ("curr.xmax", max), ("curr.ymin", min), ("curr.ymax", max),
        ("clipr.xmin", min), ("clipr.xmax", max), ("clipr.ymin", min), ("clipr.ymax", max),
    ] {
        e.floats(mapping, field, &[value])?;
    }
    e.floats(mapping, "black", &[0.0; 3])?;
    e.floats(mapping, "white", &[1.0; 3])?;
    e.floats(mapping, "bwmul", &[1.0; 3])?;
    let points = [(min, min, 0), (max, max, 0)];
    write_curve_points(e, mapping, "", &[points; 4][..channels], None)?;
    Ok(mapping)
}

pub(super) fn duplicate_curve_mapping(
    e: &mut Edit<'_>,
    owner: u64,
    source: ba_blend::Value<'_>,
) -> Result<Key> {
    let mapping = e.add(owner, "CurveMapping", 1)?;
    e.bytes_mut(mapping)?.copy_from_slice(source.bytes());
    let endian = e.file.header().endian;
    let maps = source.field("cm").ok_or_else(|| ShimError::missing("CurveMapping.cm"))?;
    for curve in (0..4).filter_map(|i| maps.at(i)) {
        let copy = if let Some(points) = curve.data("curve") {
            let data = e.add(owner, "CurveMapPoint", curve.int("totpoint").max(0) as usize)?;
            let dst = e.bytes_mut(data)?;
            let src = points.get(..dst.len()).ok_or_else(|| ShimError::range("truncated curve points"))?;
            dst.copy_from_slice(src);
            data.old()
        } else {
            0
        };
        for (field, target) in [("curve", copy), ("table", 0), ("premultable", 0)] {
            let field = curve.field(field).ok_or_else(|| ShimError::missing(field))?;
            let start = field.offset() - source.offset();
            let len = field.bytes().len();
            super::edit::write_uint(endian, &mut e.bytes_mut(mapping)?[start..start + len], target)?;
        }
    }
    Ok(mapping)
}

pub(super) fn remove_curve_mapping(e: &mut Edit<'_>, key: Key) -> Result<()> {
    let source = e.value(key)?;
    let maps = source.field("cm").ok_or_else(|| ShimError::missing("CurveMapping.cm"))?;
    for curve in (0..4).filter_map(|i| maps.at(i)) {
        let points = curve.ptr("curve");
        if points != 0 {
            e.delete(Key::data(key.owner, points))?;
        }
    }
    e.delete(key)
}

fn curve_mapping<'a>(
    record: ba_blend::Value<'a>,
    inline_field: Option<&str>,
) -> Option<ba_blend::Value<'a>> {
    if record.ty() == "CurveMapping" {
        return Some(record);
    }
    let field = inline_field.unwrap_or("curve_mapping");
    record.field(field).filter(|value| value.ty() == "CurveMapping")
        .or_else(|| record.follow(curve_mapping_field(record)).filter(|value| value.ty() == "CurveMapping"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::Kind;
    use serde_json::json;

    #[test]
    fn generated_shader_enums_refresh_typed_and_dimensional_sockets() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let material = engine.create(Kind::Material, "Variants")?;
        engine.enable_nodes(material)?;
        let tree = engine.node_tree(material)?.unwrap();
        let range = engine.create_node_at(tree, "ShaderNodeMapRange", "Range", [0., 0.])?;
        let noise = engine.create_node_at(tree, "ShaderNodeTexNoise", "Noise", [0., 0.])?;
        for node in [range, noise] {
            engine.populate_stock_node_sockets(tree, node)?;
        }
        engine.set_json(range, "data_type", json!("FLOAT_VECTOR"))?;
        engine.set_json(range, "interpolation_type", json!("STEPPED"))?;
        engine.set_json(noise, "noise_dimensions", json!("1D"))?;
        engine.set_json(noise, "noise_type", json!("HYBRID_MULTIFRACTAL"))?;
        for (node, inputs, outputs) in [
            (range, &[false, false, false, false, false, false, true, true, true, true, true, true][..], &[false, true][..]),
            (noise, &[false, true, true, true, true, true, true, true, true], &[true, true]),
        ] {
            for (sockets, expected) in [(engine.inputs(node)?, inputs), (engine.outputs(node)?, outputs)] {
                let actual = sockets.iter().map(|&socket| engine.get_json(socket, "enabled").map(|v| v == json!(true)))
                    .collect::<Result<Vec<_>>>()?;
                assert_eq!(actual.as_slice(), expected);
            }
        }
        Ok(())
    }
}

fn curve_count(record: ba_blend::Value<'_>) -> usize {
    match (record.ty(), record.string("idname")) {
        ("CurvesModifierData", _) | (_, "ShaderNodeRGBCurve" | "CompositorNodeCurveRGB" | "TextureNodeCurveRGB") => 4,
        ("HueCorrectModifierData", _) | (_, "ShaderNodeVectorCurve" | "CompositorNodeHueCorrect") => 3,
        _ => 1,
    }
}

/// A field of a storage record to set when the document's SDNA has it.
pub enum StorageField<'a> {
    Int(&'a str, i64),
    Floats(&'a str, &'a [f32]),
}

impl NativeEngine {
    /// Set fields of a typed node storage record, allocating a zeroed record
    /// if absent. Keep all other fields of an existing record intact; its
    /// SDNA type must match `ty`.
    pub fn set_node_storage(
        &mut self,
        node: Handle,
        ty: &str,
        fields: &[StorageField<'_>],
    ) -> Result<()> {
        let view = self.value(node)?;
        if view.ty() != "bNode" {
            return Err(ShimError::invalid("expected a node"));
        }
        let old = view.ptr("storage");
        if old != 0 {
            let storage = Key::data(node.owner(), old).value(self.document())?;
            if storage.ty() != ty {
                return Err(ShimError::invalid(format!(
                    "expected node storage {ty}, found {}", storage.ty()
                )));
            }
        }
        let record = self.document().dna().find(ty)
            .ok_or_else(|| ShimError::unsupported(format!("this document has no {ty}")))?;
        let textured = old == 0
            && ty.starts_with("NodeTex")
            && self.document().dna().field(record, "base").is_some();
        self.writable(node)?;
        if old != 0 && fields.is_empty() {
            return Ok(());
        }
        self.edit(|e| {
            let storage = if old == 0 {
                e.add(node.owner(), ty, 1)?
            } else {
                Key::data(node.owner(), old)
            };
            if textured {
                // Newly allocated texture storage needs Blender's identity mappings.
                e.floats(storage, "base.tex_mapping.size", &[1.0; 3])?;
                e.floats(storage, "base.tex_mapping.max", &[1.0; 3])?;
                for (axis, value) in ["projx", "projy", "projz"].into_iter().zip(1..) {
                    e.int(storage, &format!("base.tex_mapping.{axis}"), value)?;
                }
                for level in ["bright", "contrast", "saturation"] {
                    e.floats(storage, &format!("base.color_mapping.{level}"), &[1.0])?;
                }
                e.floats(storage, "base.color_mapping.blend_color", &[0.8; 3])?;
            }
            for field in fields {
                let (StorageField::Int(path, _) | StorageField::Floats(path, _)) = field;
                // Older SDNA may omit optional fields.
                let head = path.split('.').next().unwrap_or(path);
                if e.file.dna().field(record, head).is_none() {
                    continue;
                }
                match field {
                    StorageField::Int(path, value) => e.int(storage, path, *value)?,
                    StorageField::Floats(path, values) => e.floats(storage, path, values)?,
                }
            }
            if old == 0 {
                e.ptr(node.key, "storage", storage.old)?;
            }
            Ok(())
        })
    }

    /// Populate or update the `ColorBand` storage of a `ShaderNodeValToRGB` node.
    pub fn set_color_ramp(
        &mut self,
        node: Handle,
        interpolation: &str,
        stops: &[(f32, [f32; 4])],
    ) -> Result<()> {
        let view = self.value(node)?;
        let storage_field = color_ramp_field(view)?;
        if stops.is_empty() || stops.len() > 32 {
            return Err(ShimError::range("ColorBand requires 1..=32 stops"));
        }
        if !stops
            .iter()
            .all(|(pos, rgba)| pos.is_finite() && rgba.iter().all(|c| c.is_finite()))
        {
            return Err(ShimError::value("non-finite color ramp stop"));
        }
        let ipotype = match interpolation {
            "LINEAR" => 0i64,
            "EASE" => 1,
            "B_SPLINE" => 2,
            "CARDINAL" => 3,
            "CONSTANT" => 4,
            _ => {
                return Err(ShimError::value(format!(
                    "invalid color ramp interpolation '{interpolation}'"
                )));
            }
        };
        let storage_old = view.ptr(storage_field);
        let endian = self.document().header().endian;
        let (elem_size, max_stops, offsets) = {
            let dna = self.document().dna();
            let band = dna
                .find("ColorBand")
                .ok_or_else(|| ShimError::unsupported("this document has no ColorBand"))?;
            let cbdata = dna
                .find("CBData")
                .ok_or_else(|| ShimError::unsupported("this document has no CBData"))?;
            let data_field = dna
                .field(band, "data")
                .ok_or_else(|| ShimError::missing("ColorBand.data"))?;
            let count = data_field.count.max(1);
            let elem_size = data_field.size / count;
            let off = |name: &str| -> Result<usize> {
                let f = dna
                    .field(cbdata, name)
                    .ok_or_else(|| ShimError::missing(format!("CBData.{name}")))?;
                if f.size != 4 || f.offset + 4 > elem_size {
                    return Err(ShimError::invalid(format!("invalid CBData.{name} layout")));
                }
                Ok(f.offset)
            };
            (
                elem_size,
                count,
                [off("pos")?, off("r")?, off("g")?, off("b")?, off("a")?],
            )
        };
        if stops.len() > max_stops {
            return Err(ShimError::range("too many color ramp stops"));
        }
        self.writable(node)?;
        let (owner, key) = (node.key.owner, node.key);
        let stops = stops.to_vec();
        self.edit(move |e| {
            let storage = if storage_old == 0 {
                let created = e.add(owner, "ColorBand", 1)?;
                e.ptr(key, storage_field, created.old)?;
                created
            } else {
                Key::data(owner, storage_old)
            };
            e.int(storage, "tot", stops.len() as i64)?;
            e.int(storage, "cur", 0)?;
            e.int(storage, "ipotype", ipotype)?;
            e.int(storage, "ipotype_hue", 0)?;
            e.int(storage, "color_mode", 0)?;
            let buf = e.field(storage, "data")?;
            buf.fill(0);
            for (index, &(pos, [r, g, b, a])) in stops.iter().enumerate() {
                let base = index * elem_size;
                for (&off, val) in offsets.iter().zip([pos, r, g, b, a]) {
                    let bytes = match endian {
                        Endian::Little => val.to_bits().to_le_bytes(),
                        Endian::Big => val.to_bits().to_be_bytes(),
                    };
                    buf[base + off..base + off + 4].copy_from_slice(&bytes);
                }
            }
            Ok(())
        })
    }

    /// Read the `ColorBand` storage of a `ShaderNodeValToRGB` node:
    /// `(interpolation, color_mode, hue_interpolation, stops)`.
    #[allow(clippy::type_complexity)]
    pub fn read_color_ramp(
        &self,
        node: Handle,
    ) -> Result<(String, String, String, Vec<(f32, [f32; 4])>)> {
        let view = self.value(node)?;
        let Some(band) = view.follow(color_ramp_field(view)?) else {
            return Ok((
                "LINEAR".into(),
                "RGB".into(),
                "NEAR".into(),
                vec![(0.0, [0.0, 0.0, 0.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 1.0])],
            ));
        };
        let interp = match band.int("ipotype") {
            1 => "EASE",
            2 => "B_SPLINE",
            3 => "CARDINAL",
            4 => "CONSTANT",
            _ => "LINEAR",
        };
        let mode = match band.int("color_mode") {
            1 => "HSV",
            2 => "HSL",
            _ => "RGB",
        };
        let hue = match band.int("ipotype_hue") {
            1 => "FAR",
            2 => "CW",
            3 => "CCW",
            _ => "NEAR",
        };
        let tot = band.int("tot").clamp(0, 32) as usize;
        let mut stops = Vec::with_capacity(tot);
        if let Some(data_arr) = band.field("data") {
            for i in 0..tot {
                if let Some(item) = data_arr.at(i) {
                    stops.push((
                        item.float("pos"),
                        [
                            item.float("r"),
                            item.float("g"),
                            item.float("b"),
                            item.float("a"),
                        ],
                    ));
                }
            }
        }
        Ok((interp.into(), mode.into(), hue.into(), stops))
    }

    /// Update `ColorBand` mode/interpolation/hue_interpolation + stops on `ShaderNodeValToRGB`.
    pub fn set_color_ramp_full(
        &mut self,
        node: Handle,
        interpolation: &str,
        color_mode: &str,
        hue_interpolation: &str,
        stops: &[(f32, [f32; 4])],
    ) -> Result<()> {
        let mode_code = match color_mode {
            "RGB" => 0i64,
            "HSV" => 1,
            "HSL" => 2,
            _ => {
                return Err(ShimError::value(format!(
                    "invalid color ramp color_mode '{color_mode}'"
                )));
            }
        };
        let hue_code = match hue_interpolation {
            "NEAR" => 0i64,
            "FAR" => 1,
            "CW" => 2,
            "CCW" => 3,
            _ => {
                return Err(ShimError::value(format!(
                    "invalid color ramp hue_interpolation '{hue_interpolation}'"
                )));
            }
        };
        self.set_color_ramp(node, interpolation, stops)?;
        let view = self.value(node)?;
        let st_old = view.ptr(color_ramp_field(view)?);
        if st_old != 0 {
            let sk = Key::data(node.key.owner, st_old);
            self.edit(move |e| {
                e.int(sk, "color_mode", mode_code)?;
                e.int(sk, "ipotype_hue", hue_code)?;
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Initialize default `CurveMapping` storage on a curve shader node
    /// (`ShaderNodeRGBCurve`, `ShaderNodeVectorCurve`, `ShaderNodeFloatCurve`).
    pub fn init_curve_mapping(
        &mut self,
        node: Handle,
        curve_count: usize,
        min_v: f32,
        max_v: f32,
    ) -> Result<()> {
        let view = self.value(node)?;
        if view.ty() != "bNode" {
            return Err(ShimError::invalid("expected a node"));
        }
        if view.ptr("storage") != 0 {
            return Ok(());
        }
        let dna = self.document().dna();
        if dna.find("CurveMapping").is_none() || dna.find("CurveMapPoint").is_none() {
            return Ok(());
        }
        let cm_count = curve_count.clamp(1, 4);
        let owner = node.key.owner;
        let node_key = node.key;
        self.writable(node)?;
        self.edit(move |e| {
            let mapping = add_linear_curve_mapping(e, owner, cm_count, min_v, max_v)?;
            e.ptr(node_key, "storage", mapping.old)
        })
    }

    /// Turn the curves of a scene's colour management on with these, or off. Off keeps the
    /// curves in the file, as Blender does.
    pub fn set_view_curves(&mut self, scene: Handle, curves: Option<&ViewCurves>) -> Result<()> {
        if self.kind(scene)? != Kind::Scene {
            return Err(ShimError::invalid("expected a scene"));
        }
        const USE_CURVES: i64 = 1;
        let flag = self.value(scene)?.int("view_settings.flag");
        let Some(curves) = curves else {
            if flag & USE_CURVES == 0 {
                return Ok(());
            }
            self.writable(scene)?;
            return self.edit(move |e| e.int(scene.key, "view_settings.flag", flag & !USE_CURVES));
        };
        curves.bake().map_err(ShimError::value)?;
        let old = self.value(scene)?.ptr("view_settings.curve_mapping");
        let owner = scene.key.owner;
        let points: Vec<_> = (0..4).map(|i| curves.stored(i)).collect();
        let (black, white) = (curves.black_level, curves.white_level);
        let scale: [f32; 3] = std::array::from_fn(|i| 1. / (white[i] - black[i]).max(1e-5));
        let tone = if curves.film_like { 2 } else { 0 };
        // CUMA_DO_CLIP and CUMA_EXTEND_EXTRAPOLATE.
        let map_flag = i64::from(curves.clipped()) | if curves.extrapolate { 16 } else { 0 };
        self.writable(scene)?;
        self.edit(move |e| {
            let map = if old == 0 {
                let map = add_linear_curve_mapping(e, owner, 4, 0., 1.)?;
                e.ptr(scene.key, "view_settings.curve_mapping", map.old)?;
                map
            } else {
                Key::data(owner, old)
            };
            write_curve_points(e, map, "", &points, None)?;
            e.int(map, "flag", map_flag)?;
            e.int(map, "tone", tone)?;
            for rect in ["curr", "clipr"] {
                for (side, v) in [("xmin", 0.), ("xmax", 1.), ("ymin", 0.), ("ymax", 1.)] {
                    e.floats(map, &format!("{rect}.{side}"), &[v])?;
                }
            }
            e.floats(map, "black", &black)?;
            e.floats(map, "white", &white)?;
            // Blender applies this factor as it finds it.
            e.floats(map, "bwmul", &scale)?;
            e.int(scene.key, "view_settings.flag", flag | USE_CURVES)
        })
    }

    /// Read control points, extension mode and clipping bounds from a node or modifier mapping.
    #[allow(clippy::type_complexity)]
    pub fn read_curve_mapping(
        &self,
        node: Handle,
    ) -> Result<(bool, &'static str, [f32; 4], Vec<Vec<(f32, f32, i16)>>)> {
        self.read_curve_mapping_at(node, None)
    }

    #[allow(clippy::type_complexity)]
    pub fn read_curve_mapping_at(
        &self,
        node: Handle,
        field: Option<&str>,
    ) -> Result<(bool, &'static str, [f32; 4], Vec<Vec<(f32, f32, i16)>>)> {
        let view = self.value(node)?;
        let default_curves = curve_count(view);
        let Some(cm) = curve_mapping(view, field) else {
            if field.is_some() {
                return Err(ShimError::missing("CurveMapping"));
            }
            return Ok((
                true,
                "EXTRAPOLATED",
                [0., 1., 0., 1.],
                vec![vec![(0.0, 0.0, 0), (1.0, 1.0, 0)]; default_curves],
            ));
        };
        let flag = cm.int("flag");
        let use_clip = flag & 1 != 0;
        let extend = if flag & 16 == 0 {
            "HORIZONTAL"
        } else {
            "EXTRAPOLATED"
        };
        let mut curves = Vec::with_capacity(default_curves);
        if let Some(cm_arr) = cm.field("cm") {
            for i in 0..4 {
                if let Some(c) = cm_arr.at(i) {
                    if c.ptr("curve") == 0 {
                        break;
                    }
                    let n = c.int("totpoint").max(0) as usize;
                    let mut pts = Vec::with_capacity(n);
                    for pt in c.array("curve").take(n) {
                        pts.push((pt.float("x"), pt.float("y"), pt.int("flag") as i16));
                    }
                    curves.push(pts);
                }
            }
        }
        let clip =
            ["clipr.xmin", "clipr.xmax", "clipr.ymin", "clipr.ymax"].map(|field| cm.float(field));
        Ok((use_clip, extend, clip, curves))
    }

    /// Ensure the mapping has control points. Evaluation tables remain runtime-only.
    pub fn ensure_curve_mapping(&mut self, h: Handle) -> Result<()> {
        let v = self.value(h)?;
        if v.ty() == "CurveMapping" || v.follow(curve_mapping_field(v)).is_some_and(|v| v.ty() == "CurveMapping") {
            return Ok(());
        }
        let Some(inline) = v.field("curve_mapping") else {
            let (n, lo, hi) = match v.string("idname") {
                "ShaderNodeRGBCurve" | "CompositorNodeCurveRGB" | "TextureNodeCurveRGB" => (4, 0., 1.),
                "ShaderNodeVectorCurve" => (3, -1., 1.),
                _ => (1, 0., 1.),
            };
            return self.init_curve_mapping(h, n, lo, hi);
        };
        if inline.field("cm").is_some_and(|maps| {
            (0..curve_count(v)).all(|i| {
                maps.at(i)
                    .is_some_and(|cm| cm.int("totpoint") >= 2 && cm.ptr("curve") != 0)
            })
        }) {
            return Ok(());
        }
        let kind = v.ty();
        let (use_clip, extend, clip, mut curves) = self.read_curve_mapping(h)?;
        let [lo, hi, bottom, top] = clip;
        let default = match kind {
            "HueCorrectModifierData" => (0..8)
                .map(|i| (lo + (hi - lo) * i as f32 / 8., 0.5, 0))
                .collect(),
            "EQCurveMappingData" => vec![(lo, 0., 4), (hi, 0., 4)],
            _ => vec![(lo, bottom, 0), (hi, top, 0)],
        };
        let extend = if inline.int("flag") == 0 { "EXTRAPOLATED" } else { extend };
        curves.resize_with(curve_count(v), || default.clone());
        for curve in &mut curves {
            if curve.len() < 2 {
                curve.clone_from(&default);
            }
        }
        self.write_curve_mapping(h, use_clip, extend, &curves)
    }

    /// Write control points and flags back into a node or modifier mapping.
    pub fn write_curve_mapping(
        &mut self,
        node: Handle,
        use_clip: bool,
        extend: &str,
        curves: &[Vec<(f32, f32, i16)>],
    ) -> Result<()> {
        self.write_curve_mapping_at(node, None, use_clip, extend, curves)
    }

    pub fn write_curve_mapping_at(
        &mut self,
        node: Handle,
        inline_field: Option<&str>,
        use_clip: bool,
        extend: &str,
        curves: &[Vec<(f32, f32, i16)>],
    ) -> Result<()> {
        let extend_horiz = match extend {
            "HORIZONTAL" => true,
            "EXTRAPOLATED" => false,
            _ => return Err(ShimError::value(format!("invalid extend '{extend}'"))),
        };
        self.writable(node)?;
        if curve_mapping(self.value(node)?, inline_field).is_none() && inline_field.is_none() {
            self.ensure_curve_mapping(node)?;
        }
        let (key, prefix) = self.curve_mapping_write_target(node, inline_field)?;
        self.edit(|e| {
            let flag = format!("{prefix}flag");
            let value = e.value(key)?;
            let previous = value.int(&flag);
            // Wrapped hue curves always retain clipping in Blender.
            let use_clip = if previous & 32 != 0 { previous & 1 != 0 } else { use_clip };
            let next = (previous & !17) | i64::from(use_clip) | (i64::from(!extend_horiz) << 4);
            let timestamp = format!("{prefix}changed_timestamp");
            let changed = value.int(&timestamp).saturating_add(1);
            write_curve_points(e, key, &prefix, curves, None)?;
            e.int(key, &flag, next)?;
            e.int(key, &timestamp, changed)
        })
    }

    /// `CurveMapping.evaluate` of the curve map at `channel`.
    pub fn evaluate_curve_mapping(&self, node: Handle, field: Option<&str>, channel: usize, x: f32) -> Result<f32> {
        let record = self.value(node)?;
        let mapping = curve_mapping(record, field).ok_or_else(|| ShimError::missing("CurveMapping"))?;
        let curve = ba_blend::hair::curve::read_channel(mapping, channel)
            .ok_or_else(|| ShimError::value("the curve has no points to evaluate"))?;
        Ok(curve.eval(x))
    }

    /// `CurveMapping.reset_view`: show the clipping rectangle.
    pub fn reset_curve_mapping_view(&mut self, node: Handle, field: Option<&str>) -> Result<()> {
        let (key, prefix) = self.curve_mapping_write_target(node, field)?;
        self.edit(|e| {
            for side in ["xmin", "xmax", "ymin", "ymax"] {
                let source = e.value(key)?.field(&format!("{prefix}clipr.{side}"))
                    .ok_or_else(|| ShimError::missing("CurveMapping clip rectangle"))?.bytes().to_vec();
                e.field(key, &format!("{prefix}curr.{side}"))?.copy_from_slice(&source);
            }
            Ok(())
        })
    }

    fn curve_mapping_write_target(&self, node: Handle, field: Option<&str>) -> Result<(Key, String)> {
        let record = self.value(node)?;
        let mapping = curve_mapping(record, field).ok_or_else(|| ShimError::missing("CurveMapping"))?;
        if mapping.old() != record.old() {
            return Ok((Key::data(node.owner(), mapping.old()), String::new()));
        }
        let prefix = if record.ty() == "CurveMapping" {
            String::new()
        } else {
            format!("{}.", field.unwrap_or("curve_mapping"))
        };
        Ok((node.key, prefix))
    }

    pub fn curve_mapping_property(
        &mut self,
        node: Handle,
        field: Option<&str>,
        property: &str,
        set: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value> {
        use serde_json::json;
        let mapping = curve_mapping(self.value(node)?, field).ok_or_else(|| ShimError::missing("CurveMapping"))?;
        // Blender's initialize() builds transient interpolation tables, not persistent data.
        // Baku samples the stored curve points directly, so only the mapped curves are needed.
        if property == "initialize" {
            let curves = mapping.field("cm").ok_or_else(|| ShimError::missing("CurveMapping.cm"))?;
            for curve in (0..4).filter_map(|i| curves.at(i)) {
                let count = curve.int("totpoint");
                if count != 0 && (count < 2 || curve.ptr("curve") == 0) {
                    return Err(ShimError::value("CurveMapping has invalid curve points"));
                }
            }
            return Ok(serde_json::Value::Null);
        }
        let (rna_field, bound) = match property {
            "tone" => ("tone", None),
            "black_level" => ("black", None),
            "white_level" => ("white", None),
            "clip_min_x" => ("clipr.xmin", Some((-100.0, mapping.float("clipr.xmax")))),
            "clip_min_y" => ("clipr.ymin", Some((-100.0, mapping.float("clipr.ymax")))),
            "clip_max_x" => ("clipr.xmax", Some((mapping.float("clipr.xmin"), 100.0))),
            "clip_max_y" => ("clipr.ymax", Some((mapping.float("clipr.ymin"), 100.0))),
            _ => return Err(ShimError::missing(property)),
        };
        if let Some(value) = set {
            self.writable(node)?;
            let (key, prefix) = self.curve_mapping_write_target(node, field)?;
            let path = format!("{prefix}{rna_field}");
            let number = |v: &serde_json::Value| {
                v.as_f64().map(|n| n as f32).filter(|n| n.is_finite())
                    .ok_or_else(|| ShimError::value("expected a finite number"))
            };
            if let Some((min, max)) = bound {
                let n = number(value)?.max(min).min(max);
                self.edit(|e| e.floats(key, &path, &[n]))?;
            } else if property == "tone" {
                let tone = match value.as_str() {
                    Some("STANDARD") => 0,
                    Some("FILMLIKE") => 2,
                    _ => return Err(ShimError::value("expected STANDARD or FILMLIKE")),
                };
                self.edit(|e| e.int(key, &path, tone))?;
            } else {
                let values = value.as_array().filter(|v| v.len() == 3)
                    .ok_or_else(|| ShimError::value("expected three color components"))?;
                let rgb = [number(&values[0])?, number(&values[1])?, number(&values[2])?];
                let (black, white) = if property == "black_level" {
                    (rgb, mapping.floats::<3>("white"))
                } else {
                    (mapping.floats::<3>("black"), rgb)
                };
                let multiplier: [f32; 3] = std::array::from_fn(|i| {
                    (white[i] - black[i]).max(1e-5).recip()
                });
                let changed = mapping.int("changed_timestamp").saturating_add(1);
                self.edit(|e| {
                    e.floats(key, &path, &rgb)?;
                    e.floats(key, &format!("{prefix}bwmul"), &multiplier)?;
                    e.int(key, &format!("{prefix}changed_timestamp"), changed)
                })?;
            }
            return Ok(serde_json::Value::Null);
        }
        Ok(if bound.is_some() {
            json!(mapping.float(rna_field))
        } else if property == "tone" {
            json!(if mapping.int(rna_field) == 2 { "FILMLIKE" } else { "STANDARD" })
        } else {
            json!(mapping.floats::<3>(rna_field))
        })
    }

    /// Evaluated material IDs by authored address. Linked materials may share a name.
    pub fn material_frame_ids(&self) -> Result<std::collections::HashMap<u64, Id>> {
        Ok(self.doc.evaluation()?.evaluated().material_ids_by_old())
    }

    /// The material's id in the evaluated frame, where it is drawn.
    pub fn material_frame_id(&self, material: Handle) -> Result<Option<Id>> {
        let old = self.value(material)?.old();
        Ok(self.doc.evaluation()?.evaluated().material_id_by_old(old))
    }
}

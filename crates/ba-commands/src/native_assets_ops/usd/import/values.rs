//! Reading attribute values the way Blender's USD readers do: statically at
//! time code 0, with primvar indices flattened.
use openusd::{
    tf,
    usd::{Attribute, Prim, TimeCode},
    vt::Value,
};
use serde_json::json;

pub(super) fn now() -> TimeCode {
    TimeCode::new(0.0)
}

pub(super) fn value(attr: &Attribute) -> Result<Option<Value>, String> {
    attr.get_at::<Value>(now())
        .map_err(|e| format!("{}: {e}", attr.path()))
}

pub(super) fn get(prim: &Prim, name: &str) -> Result<Option<Value>, String> {
    value(&prim.attribute(name))
}

pub(super) fn at(attr: &Attribute, time: f64) -> Result<Option<Value>, String> {
    attr.get_at::<Value>(TimeCode::new(time))
        .map_err(|e| format!("{}: {e}", attr.path()))
}

pub(super) fn authored(attr: &Attribute) -> bool {
    attr.has_authored_value().unwrap_or(false)
}

pub(super) fn varies(attr: &Attribute) -> bool {
    attr.num_time_samples().is_ok_and(|n| n > 1)
}

pub(super) fn samples(attr: &Attribute) -> Result<Vec<f64>, String> {
    attr.time_sample_times()
        .map_err(|e| format!("{}: {e}", attr.path()))
}

pub(super) fn type_name(attr: &Attribute) -> String {
    attr.type_name()
        .ok()
        .flatten()
        .map(|t| t.as_str().to_owned())
        .unwrap_or_default()
}

pub(super) fn interpolation(attr: &Attribute, default: &str) -> String {
    attr.metadata::<tf::Token>("interpolation")
        .ok()
        .flatten()
        .map_or_else(|| default.to_owned(), |t| t.as_str().to_owned())
}

pub(super) fn element_size(attr: &Attribute) -> usize {
    attr.metadata::<i32>("elementSize")
        .ok()
        .flatten()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(1)
        .max(1)
}

pub(super) fn scalar(value: &Value) -> Option<f64> {
    Some(match value {
        Value::Float(v) => f64::from(*v),
        Value::Double(v) => *v,
        Value::Half(v) => v.to_f64(),
        Value::Int(v) => f64::from(*v),
        Value::Int64(v) => *v as f64,
        Value::Uint(v) => f64::from(*v),
        Value::Uchar(v) => f64::from(*v),
        Value::Bool(v) => f64::from(u8::from(*v)),
        _ => return None,
    })
}

pub(super) fn vec2(value: &Value) -> Option<[f32; 2]> {
    Some(match value {
        Value::Vec2f(v) => [v.x, v.y],
        Value::Vec2d(v) => [v.x as f32, v.y as f32],
        Value::Vec2h(v) => [v.x.to_f32(), v.y.to_f32()],
        Value::Vec2i(v) => [v.x as f32, v.y as f32],
        _ => return None,
    })
}

pub(super) fn vec3(value: &Value) -> Option<[f64; 3]> {
    Some(match value {
        Value::Vec3f(v) => [v.x.into(), v.y.into(), v.z.into()],
        Value::Vec3d(v) => [v.x, v.y, v.z],
        Value::Vec3h(v) => [v.x.to_f64(), v.y.to_f64(), v.z.to_f64()],
        Value::Vec3i(v) => [v.x.into(), v.y.into(), v.z.into()],
        _ => return None,
    })
}

pub(super) fn text(value: &Value) -> Option<String> {
    Some(match value {
        Value::Token(t) => t.as_str().to_owned(),
        Value::String(s) => s.clone(),
        _ => return None,
    })
}

pub(super) fn number(prim: &Prim, name: &str) -> Result<Option<f64>, String> {
    Ok(get(prim, name)?.as_ref().and_then(scalar))
}

pub(super) fn token(prim: &Prim, name: &str) -> Result<Option<String>, String> {
    Ok(get(prim, name)?.as_ref().and_then(text))
}

pub(super) fn ints(value: Value) -> Option<Vec<i32>> {
    Some(match value {
        Value::IntVec(v) => v,
        Value::Int64Vec(v) => v.into_iter().map(|v| v as i32).collect(),
        Value::UintVec(v) => v.into_iter().map(|v| v as i32).collect(),
        Value::UcharVec(v) => v.into_iter().map(i32::from).collect(),
        Value::BoolVec(v) => v.into_iter().map(i32::from).collect(),
        _ => return None,
    })
}

pub(super) fn floats(value: Value) -> Option<Vec<f32>> {
    Some(match value {
        Value::FloatVec(v) => v,
        Value::DoubleVec(v) => v.into_iter().map(|v| v as f32).collect(),
        Value::HalfVec(v) => v.into_iter().map(|v| v.to_f32()).collect(),
        Value::IntVec(v) => v.into_iter().map(|v| v as f32).collect(),
        _ => return None,
    })
}

pub(super) fn float2s(value: Value) -> Option<Vec<[f32; 2]>> {
    Some(match value {
        Value::Vec2fVec(v) => v.into_iter().map(|v| [v.x, v.y]).collect(),
        Value::Vec2dVec(v) => v.into_iter().map(|v| [v.x as f32, v.y as f32]).collect(),
        Value::Vec2hVec(v) => v.into_iter().map(|v| [v.x.to_f32(), v.y.to_f32()]).collect(),
        // Three-component texture coordinates keep their first two.
        Value::Vec3fVec(v) => v.into_iter().map(|v| [v.x, v.y]).collect(),
        Value::Vec3dVec(v) => v.into_iter().map(|v| [v.x as f32, v.y as f32]).collect(),
        Value::Vec3hVec(v) => v.into_iter().map(|v| [v.x.to_f32(), v.y.to_f32()]).collect(),
        _ => return None,
    })
}

pub(super) fn float3s(value: Value) -> Option<Vec<[f32; 3]>> {
    Some(match value {
        Value::Vec3fVec(v) => v.into_iter().map(|v| [v.x, v.y, v.z]).collect(),
        Value::Vec3dVec(v) => v.into_iter().map(|v| [v.x as f32, v.y as f32, v.z as f32]).collect(),
        Value::Vec3hVec(v) => v.into_iter().map(|v| [v.x.to_f32(), v.y.to_f32(), v.z.to_f32()]).collect(),
        _ => return None,
    })
}

/// Quaternions as Blender stores them: w, x, y, z.
pub(super) fn quats(value: Value) -> Option<Vec<[f32; 4]>> {
    Some(match value {
        Value::QuatfVec(v) => v.into_iter().map(|q| [q.w, q.x, q.y, q.z]).collect(),
        Value::QuatdVec(v) => v.into_iter().map(|q| [q.w as f32, q.x as f32, q.y as f32, q.z as f32]).collect(),
        Value::QuathVec(v) => v
            .into_iter()
            .map(|q| [q.w.to_f32(), q.x.to_f32(), q.y.to_f32(), q.z.to_f32()])
            .collect(),
        _ => return None,
    })
}

fn colors(value: Value) -> Option<Vec<[f32; 4]>> {
    Some(match value {
        Value::Vec3fVec(v) => v.into_iter().map(|v| [v.x, v.y, v.z, 1.0]).collect(),
        Value::Vec3dVec(v) => v.into_iter().map(|v| [v.x as f32, v.y as f32, v.z as f32, 1.0]).collect(),
        Value::Vec3hVec(v) => v.into_iter().map(|v| [v.x.to_f32(), v.y.to_f32(), v.z.to_f32(), 1.0]).collect(),
        Value::Vec4fVec(v) => v.into_iter().map(|v| [v.x, v.y, v.z, v.w]).collect(),
        Value::Vec4dVec(v) => v
            .into_iter()
            .map(|v| [v.x as f32, v.y as f32, v.z as f32, v.w as f32])
            .collect(),
        Value::Vec4hVec(v) => v
            .into_iter()
            .map(|v| [v.x.to_f32(), v.y.to_f32(), v.z.to_f32(), v.w.to_f32()])
            .collect(),
        _ => return None,
    })
}

/// One attribute's values in the layout Blender gives its type.
pub(super) enum Column {
    Float(Vec<f32>),
    Int8(Vec<i32>),
    Int(Vec<i32>),
    Bool(Vec<i32>),
    Float2(Vec<[f32; 2]>),
    Float3(Vec<[f32; 3]>),
    Color(Vec<[f32; 4]>),
    Quat(Vec<[f32; 4]>),
    Matrix(Vec<[f32; 16]>),
}

/// The Blender attribute type of an array-valued USD type.
pub(super) fn is_convertible(type_name: &str) -> bool {
    column_kind(type_name).is_some()
}

pub(super) fn is_color(type_name: &str) -> bool {
    type_name.starts_with("color") && type_name.ends_with("[]")
}

pub(super) fn is_float2(type_name: &str) -> bool {
    column_kind(type_name) == Some(3)
}

fn column_kind(type_name: &str) -> Option<u8> {
    Some(match type_name {
        "float[]" => 0,
        "uchar[]" => 1,
        "int[]" => 2,
        "float2[]" | "texCoord2d[]" | "texCoord2f[]" | "texCoord2h[]" | "texCoord3d[]"
        | "texCoord3f[]" | "texCoord3h[]" => 3,
        "float3[]" | "point3f[]" | "point3d[]" | "point3h[]" | "normal3f[]" | "normal3d[]"
        | "normal3h[]" | "vector3f[]" | "vector3h[]" | "vector3d[]" => 4,
        "color3f[]" | "color3h[]" | "color3d[]" | "color4f[]" | "color4h[]" | "color4d[]" => 5,
        "bool[]" => 6,
        "quatf[]" | "quatd[]" | "quath[]" => 7,
        "matrix4d[]" => 8,
        _ => return None,
    })
}

impl Column {
    pub(super) fn new(value: Value, type_name: &str) -> Option<Self> {
        Some(match column_kind(type_name)? {
            0 => Self::Float(floats(value)?),
            1 => Self::Int8(ints(value)?),
            2 => Self::Int(ints(value)?),
            3 => Self::Float2(float2s(value)?),
            4 => Self::Float3(float3s(value)?),
            5 => Self::Color(colors(value)?),
            6 => Self::Bool(ints(value)?),
            7 => Self::Quat(quats(value)?),
            8 => {
                let Value::Matrix4dVec(v) = value else { return None };
                // USD stores rows; Blender stores columns.
                Self::Matrix(v.into_iter().map(|m| {
                    std::array::from_fn(|i| m.0[4 * (i % 4) + i / 4] as f32)
                }).collect())
            }
            _ => unreachable!(),
        })
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::Float(v) => v.len(),
            Self::Int8(v) | Self::Int(v) | Self::Bool(v) => v.len(),
            Self::Float2(v) => v.len(),
            Self::Float3(v) => v.len(),
            Self::Color(v) | Self::Quat(v) => v.len(),
            Self::Matrix(v) => v.len(),
        }
    }

    /// The values at `indices`, the type's default where an index is out of range.
    pub(super) fn gather(&self, indices: impl Iterator<Item = usize>) -> Self {
        fn pick<T: Copy + Default>(v: &[T], indices: impl Iterator<Item = usize>) -> Vec<T> {
            indices.map(|i| v.get(i).copied().unwrap_or_default()).collect()
        }
        match self {
            Self::Float(v) => Self::Float(pick(v, indices)),
            Self::Int8(v) => Self::Int8(pick(v, indices)),
            Self::Int(v) => Self::Int(pick(v, indices)),
            Self::Bool(v) => Self::Bool(pick(v, indices)),
            Self::Float2(v) => Self::Float2(pick(v, indices)),
            Self::Float3(v) => Self::Float3(pick(v, indices)),
            Self::Color(v) => Self::Color(pick(v, indices)),
            Self::Quat(v) => Self::Quat(pick(v, indices)),
            Self::Matrix(v) => Self::Matrix(pick(v, indices)),
        }
    }

    /// `size` values: these when the count matches, zeros otherwise.
    pub(super) fn fit(self, size: usize) -> Self {
        if self.len() == size { self } else { self.gather((0..size).map(|_| usize::MAX)) }
    }
}

/// A primvar with its indices applied.
pub(super) struct Primvar {
    pub name: String,
    pub attr: Attribute,
    pub type_name: String,
    pub interpolation: String,
    pub column: Column,
}

pub(super) fn flattened(attr: &Attribute, value: Value) -> Result<Option<Column>, String> {
    let type_name = type_name(attr);
    let Some(column) = Column::new(value, &type_name) else {
        return Ok(None);
    };
    let prim = attr.prim();
    let indices = get(&prim, &format!("{}:indices", attr.name()))?.and_then(ints);
    Ok(Some(match indices {
        Some(indices) => column.gather(indices.into_iter().map(|i| usize::try_from(i).unwrap_or(usize::MAX))),
        None => column,
    }))
}

/// The prim's authored primvar attributes with a value, in property order.
pub(super) fn primvar_attributes(prim: &Prim) -> Result<Vec<Attribute>, String> {
    let mut list = prim
        .authored_attributes_in_namespace("primvars")
        .map_err(|e| format!("{}: {e}", prim.path()))?;
    list.retain(|attr| !attr.name().ends_with(":indices"));
    list.sort_by(|a, b| a.name().cmp(b.name()));
    Ok(list)
}

pub(super) fn stripped(attr: &Attribute) -> &str {
    let name = attr.name();
    name.strip_prefix("primvars:").unwrap_or(name)
}

/// `UsdGeomPrimvar::ComputeFlattened` for every array primvar of a type Blender
/// holds; others are reported.
pub(super) fn primvars(prim: &Prim, warnings: &mut Vec<String>) -> Result<Vec<Primvar>, String> {
    let mut out = Vec::new();
    for attr in primvar_attributes(prim)? {
        let type_name = type_name(&attr);
        if !type_name.ends_with("[]") {
            continue;
        }
        let name = stripped(&attr).to_owned();
        let Some(value) = value(&attr)? else { continue };
        let interpolation = interpolation(&attr, "constant");
        let Some(column) = flattened(&attr, value)? else {
            warnings.push(format!(
                "Primvar '{name}' (interpolation {interpolation}, type {type_name}) cannot be converted to Blender"
            ));
            continue;
        };
        out.push(Primvar { name, attr, type_name, interpolation, column });
    }
    Ok(out)
}

/// The color space Blender reads a color value in; `true` for sRGB-encoded.
pub(super) fn srgb_encoded(attr: &Attribute) -> bool {
    let named = attr
        .color_space()
        .ok()
        .flatten()
        .map(|t| t.as_str().to_owned())
        .or_else(|| {
            let mut prim = Some(attr.prim());
            while let Some(p) = prim {
                if let Ok(Some(Value::Token(t))) = p.attribute("colorSpace:name").get_at::<Value>(now()) {
                    return Some(t.as_str().to_owned());
                }
                prim = p.parent();
            }
            None
        });
    named.is_some_and(|name| name.to_ascii_lowercase().starts_with("srgb"))
}

pub(super) fn linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// Which custom attributes become ID properties.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in super::super::super) enum PropertyMode {
    #[default]
    All,
    User,
    None,
}

pub(super) type Props = Vec<(String, serde_json::Value)>;

/// Blender's `set_id_props_from_prim`.
pub(super) fn properties(prim: &Prim, mode: PropertyMode) -> Result<Props, String> {
    properties_at(prim, mode, Some(now()))
}

/// Material IDs use the reader's default time code and import all custom attributes.
pub(super) fn material_properties(prim: &Prim) -> Result<Props, String> {
    properties_at(prim, PropertyMode::All, None)
}

fn properties_at(prim: &Prim, mode: PropertyMode, time: Option<TimeCode>) -> Result<Props, String> {
    let mut out = Vec::new();
    if mode == PropertyMode::None {
        return Ok(out);
    }
    let mut attrs = prim
        .authored_attributes()
        .map_err(|e| format!("{}: {e}", prim.path()))?;
    attrs.sort_by(|a, b| a.name().cmp(b.name()));
    for attr in attrs {
        let name = attr.name();
        let accessibility = name.starts_with("accessibility:");
        if !accessibility && !attr.is_custom().unwrap_or(false) {
            continue;
        }
        let user = name.strip_prefix("userProperties:");
        if !accessibility {
            if user.is_some_and(|rest| rest.starts_with("blender:")) {
                continue;
            }
            if mode != PropertyMode::All && user.is_none() {
                continue;
            }
        }
        let key = user.unwrap_or(name).to_owned();
        let type_name = type_name(&attr);
        let Some(value) = attr.get_at::<Value>(time)
            .map_err(|e| format!("{}: {e}", attr.path()))? else { continue };
        let json = match (type_name.as_str(), &value) {
            ("int", Value::Int(v)) => json!(v),
            ("bool", Value::Bool(v)) => json!(v),
            ("float" | "half" | "double", v) => json!(scalar(v).unwrap_or_default()),
            ("string" | "token", v) => match text(v) {
                Some(s) => json!(s),
                None => continue,
            },
            ("asset", Value::AssetPath(p)) => json!(p.asset_path()),
            (_, v) if !type_name.ends_with("[]") => {
                if let Value::Vec2i(v) = v {
                    json!([v.x, v.y])
                } else if let Value::Vec3i(v) = v {
                    json!([v.x, v.y, v.z])
                } else if let Value::Vec4i(v) = v {
                    json!([v.x, v.y, v.z, v.w])
                } else if let Some(v) = vec2(v) {
                    json!(v)
                } else if let Some(v) = vec3(v) {
                    json!(v)
                } else {
                    match v {
                        Value::Vec4f(v) => json!([v.x, v.y, v.z, v.w]),
                        Value::Vec4d(v) => json!([v.x, v.y, v.z, v.w]),
                        Value::Vec4h(v) => json!([v.x.to_f64(), v.y.to_f64(), v.z.to_f64(), v.w.to_f64()]),
                        _ => continue,
                    }
                }
            }
            _ => continue,
        };
        out.push((key, json));
    }
    Ok(out)
}

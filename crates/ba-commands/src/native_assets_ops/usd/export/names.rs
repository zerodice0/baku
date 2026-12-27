//! Blender's prim names and `userProperties` for custom properties.
use super::layer::{Prim, Value};
use ba_core::dom::{Handle, NativeEngine, Result as DomResult};
use serde_json::Value as Json;
use std::borrow::Cow;
use std::collections::HashSet;

/// `make_safe_identifier`.
pub(super) fn safe(name: &str, unicode: bool) -> String {
    if name.is_empty() {
        return "_".into();
    }
    let mut out = String::with_capacity(name.len() + 1);
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        out.push('_');
    }
    for c in name.chars() {
        let first = out.is_empty();
        let allowed = c == '_'
            || if unicode {
                c.is_alphabetic() || !first && c.is_alphanumeric()
            } else {
                c.is_ascii_alphabetic() || !first && c.is_ascii_digit()
            };
        out.push(if allowed { c } else { '_' });
    }
    out
}

/// `make_safe_primvar_name`: `:` namespaces are kept.
pub(super) fn primvar(name: &str, unicode: bool) -> String {
    let parts: Vec<String> = name.split(':').map(|p| safe(p, unicode)).collect();
    parts.join(":")
}

/// `BLI_uniquename` with `_`: a taken `name` or `name_007` counts on.
pub(super) fn unique(name: String, used: &mut HashSet<String>) -> String {
    if used.insert(name.clone()) {
        return name;
    }
    let (stem, mut number) = match name.rsplit_once('_') {
        Some((stem, digits)) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
            digits.parse::<u64>().map_or((name.as_str(), 0), |n| (stem, n))
        }
        _ => (name.as_str(), 0),
    };
    loop {
        number += 1;
        let candidate = format!("{stem}_{number:03}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
}

fn number(v: &Json) -> Option<f64> {
    v.as_f64()
}

fn small_int(v: &Json) -> Option<i32> {
    v.as_i64().and_then(|v| i32::try_from(v).ok())
}

fn array(items: &[Json]) -> Option<(&'static str, Value<'static>)> {
    let n = items.len();
    if !(2..=4).contains(&n) {
        return None;
    }
    if let Some(ints) = items.iter().map(small_int).collect::<Option<Vec<_>>>() {
        return Some(match ints[..] {
            [a, b] => ("int2", Value::Int2([a, b])),
            [a, b, c] => ("int3", Value::Int3([a, b, c])),
            [a, b, c, d] => ("int4", Value::Int4([a, b, c, d])),
            _ => return None,
        });
    }
    let numbers = items.iter().map(number).collect::<Option<Vec<_>>>()?;
    Some(match numbers[..] {
        [a, b] => ("double2", Value::Double2([a, b])),
        [a, b, c] => ("double3", Value::Double3([a, b, c])),
        [a, b, c, d] => ("double4", Value::Double4([a, b, c, d])),
        _ => return None,
    })
}

/// `userProperties:blender:<kind>` and the ID's custom properties.
pub(super) struct Properties<'a> {
    /// `wm.usd_export`'s `custom_properties_namespace`.
    pub namespace: &'a str,
    pub blender_names: bool,
    pub custom: bool,
}

impl Properties<'_> {
    pub fn blender_name(&self, prim: &mut Prim<'static>, kind: &str, name: &str) {
        if self.blender_names {
            prim.custom(
                &format!("userProperties:blender:{kind}"),
                "string",
                Value::String(Cow::Owned(name.to_owned())),
            );
        }
    }

    /// `(attribute name, type, value)` of each custom property Blender writes.
    pub fn values(&self, engine: &NativeEngine, id: Handle) -> DomResult<Vec<(String, &'static str, Value<'static>)>> {
        let mut out = Vec::new();
        if !self.custom {
            return Ok(out);
        }
        for key in engine.idprop_keys(id)? {
            if key == "cycles" || key == "alembic_subd_holes" || key.starts_with("usd_") || key == "displayName" {
                continue;
            }
            let value = engine.idprop_get(id, &key)?;
            let typed = match &value {
                Json::Bool(v) => Some(("bool", Value::Bool(*v))),
                Json::Number(v) if v.is_f64() => v.as_f64().map(|v| ("double", Value::Double(v))),
                Json::Number(_) => small_int(&value).map(|v| ("int", Value::Int(v))),
                Json::String(v) => Some(("string", Value::String(Cow::Owned(v.clone())))),
                Json::Array(items) => array(items),
                _ => None,
            };
            let Some((type_name, value)) = typed else {
                continue;
            };
            let name = if key.contains(':') || self.namespace.is_empty() {
                key
            } else {
                format!("{}:{key}", self.namespace)
            };
            out.push((name, type_name, value));
        }
        Ok(out)
    }

    pub fn write(&self, engine: &NativeEngine, id: Handle, prim: &mut Prim<'static>, time: Option<f64>) -> DomResult<()> {
        if self.custom
            && let Ok(Json::String(display)) = engine.idprop_get(id, "displayName")
        {
            prim.display_name = Some(display);
        }
        for (name, type_name, value) in self.values(engine, id)? {
            if let Some(time) = time {
                let attribute = prim.attribute(&name, type_name);
                attribute.custom = true;
                attribute.samples.push((time, value));
            } else {
                prim.custom(&name, type_name, value);
            }
        }
        Ok(())
    }
}

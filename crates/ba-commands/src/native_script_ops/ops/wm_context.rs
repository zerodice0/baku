use super::data_blocks::{operator_bool, operator_int, operator_string};
use super::*;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const PASS: &str = "PASS_THROUGH";

macro_rules! op {
    ($name:literal, $run:expr $(, $key:literal)*) => {
        Op { id: concat!("wm.context_", $name), keys: &["data_path", $($key),*], poll: available, run: $run }
    };
}

pub(super) const OPS: &[Op] = &[
    Op { id: "wm.context_collection_boolean_set", keys: &["data_path_iter", "data_path_item", "type"], poll: available, run: collection_boolean },
    op!("cycle_array", cycle_array, "reverse"),
    op!("cycle_enum", cycle_enum, "reverse", "wrap"),
    op!("cycle_int", numeric::<4>, "reverse", "wrap"),
    op!("scale_float", numeric::<2>, "value"),
    op!("scale_int", numeric::<3>, "value", "always_step"),
    op!("set_boolean", assign::<0>, "value"),
    op!("set_enum", assign::<1>, "value"),
    op!("set_float", numeric::<0>, "value", "relative"),
    op!("set_id", set_id, "value"),
    op!("set_int", numeric::<1>, "value", "relative"),
    op!("set_string", assign::<2>, "value"),
    op!("set_value", assign::<3>, "value"),
    op!("toggle", toggle, "module"),
    op!("toggle_enum", toggle_enum, "value_1", "value_2"),
];

fn available(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }

pub(super) fn target<'a>(e: &NativeEngine, t: &Targets, path: &'a str) -> Rna<Option<(Handle, &'a str)>> {
    if path.is_empty() { return Ok(None); }
    let root_end = path.find(['.', '[']).unwrap_or(path.len());
    let root = &path[..root_end];
    let rest = path[root_end..].strip_prefix('.').unwrap_or(&path[root_end..]);
    let handle = if let Some(handle) = t.member(root) { Some(handle) } else { match root {
        "scene" => Some(t.scene(e)?),
        "sequencer_scene" => t.sequencer_scene,
        "object" | "active_object" | "edit_object" => t.active(e),
        "view_layer" => Some(e.view_layer()?),
        "tool_settings" => e.ptr(t.scene(e)?, "tool_settings")?,
        "collection" => e.ptr(t.scene(e)?, "collection")?,
        "camera" => e.ptr(t.scene(e)?, "camera")?,
        "world" => t.world.or(e.ptr(t.scene(e)?, "world")?),
        "area" => t.area,
        "region" => t.region,
        "space_data" => t.area_space(e).map(|(_, h)| h),
        "active_pose_bone" => t.active_pose_bone,
        "active_node" => t.active_node,
        "light" => t.light,
        "id" => t.id,
        "image" => t.image,
        "mask" => t.mask,
        "material" => t.material.flatten(),
        "particle_system" => t.particle_system,
        "window" => e.screen_window(),
        "workspace" => e.screen_workspace(t.member("window")),
        "screen" => e.screen_active(t.member("window")),
        "window_manager" => e.items(Kind::WindowManager).into_iter().next(),
        _ => None,
    }};
    Ok(handle.map(|h| (h, rest)))
}

pub(super) fn property<'a>(e: &NativeEngine, t: &Targets, kw: &'a Map<String, Value>) -> Rna<Option<(Handle, &'a str)>> {
    target(e, t, operator_string(kw, "data_path", "")?)
}

fn write(e: &mut NativeEngine, h: Handle, path: &str, value: Value) -> Rna<&'static str> {
    Ok(if e.operator_path_set(h, path, value)? { FINISHED } else { CANCELLED })
}

fn kind(e: &NativeEngine, h: Handle, path: &str) -> Rna<&'static str> {
    Ok(match e.operator_path_get(h, path)? {
        Value::Bool(_) => "bool",
        Value::String(_) => "string",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        _ => "other",
    })
}

fn assign<const KIND: u8>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some((h, path)) = property(e, t, k)? else { return Ok(PASS); };
    if KIND == 1 && matches!(path, "type" | "ui_type") && e.value(h)?.ty() == "ScrArea" {
        let scene = t.scene(e)?;
        let name = operator_string(k, "value", "")?;
        return Ok(if e.screen_set_space(h, scene, name, path == "ui_type", false)? { FINISHED } else { CANCELLED });
    }
    let value = match KIND {
        0 => json!(operator_bool(k, "value", true)?),
        1 | 2 => json!(operator_string(k, "value", "")?),
        _ => literal(operator_string(k, "value", "")?)?,
    };
    write(e, h, path, value)
}

fn literal(text: &str) -> Rna<Value> {
    let text = text.trim();
    if let Ok(value) = serde_json::from_str(text) { return Ok(value); }
    match text {
        "True" => return Ok(Value::Bool(true)),
        "False" => return Ok(Value::Bool(false)),
        "None" => return Ok(Value::Null),
        _ => {}
    }
    if let Some(tuple) = text.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        if !tuple.contains(',') && !tuple.trim().is_empty() { return literal(tuple); }
        let array = format!("[{}]", tuple.trim().trim_end_matches(','));
        if let Ok(value) = serde_json::from_str(&array) { return Ok(value); }
    }
    Err(ShimError::unsupported(format!("'value' {text:?} is not a supported scalar, tuple, or list literal; Python expressions are not executed")))
}

fn numeric<const MODE: u8>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some((h, path)) = property(e, t, k)? else { return Ok(PASS); };
    let int = matches!(MODE, 1 | 3 | 4);
    let expected = if int { "int" } else { "float" };
    if kind(e, h, path)? != expected { return Err(ShimError::value(format!("'{path}' expects a {expected} property"))); }
    let old = e.operator_path_get(h, path)?;
    let n = old.as_f64().ok_or_else(|| ShimError::value(format!("'{path}' is not numeric")))?;
    let next = match MODE {
        0 | 1 => {
            let delta = if int { f64::from(operator_int(k, "value", 0)?) }
                else { f64::from(number(k, "value", 0., f32::MIN.into(), f32::MAX.into())?) };
            if operator_bool(k, "relative", false)? { n + delta } else { delta }
        }
        2 | 3 => {
            let scale = f64::from(number(k, "value", 1., f32::MIN.into(), f32::MAX.into())?);
            if scale == 1. { return Ok(CANCELLED); }
            let scaled = n * scale;
            if int {
                if !operator_bool(k, "always_step", true)? {
                    return Err(ShimError::value("'always_step'=false assigns a float to an integer RNA property"));
                }
                if scale > 1. { scaled.round().max(n + 1.) } else { scaled.round().min(n - 1.) }
            } else { scaled }
        }
        _ => {
            let reverse = operator_bool(k, "reverse", false)?;
            let wrap = operator_bool(k, "wrap", false)?;
            let (min, max) = e.operator_path_int_bounds(h, path)?
                .unwrap_or((i64::from(i32::MIN), i64::from(i32::MAX)));
            let old = old.as_i64().ok_or_else(|| ShimError::value(format!("'{path}' is not an integer")))?;
            let next = if reverse {
                if wrap && old <= min { max } else { old.saturating_sub(1).max(min) }
            } else if wrap && old >= max { min } else { old.saturating_add(1).min(max) };
            return write(e, h, path, json!(next));
        }
    };
    if !next.is_finite() { return Err(ShimError::range(format!("'{path}' numeric result is not finite"))); }
    write(e, h, path, if int { json!(next as i64) } else { json!(next) })
}

fn cycle_array(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some((h, path)) = property(e, t, k)? else { return Ok(PASS); };
    let Value::Array(mut array) = e.operator_path_get(h, path)? else {
        return Err(ShimError::value(format!("'{path}' is not an array")));
    };
    if array.is_empty() { return Err(ShimError::value(format!("'{path}' is empty"))); }
    if operator_bool(k, "reverse", false)? { array.rotate_right(1); } else { array.rotate_left(1); }
    write(e, h, path, Value::Array(array))
}

fn cycle_enum(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some((h, path)) = property(e, t, k)? else { return Ok(PASS); };
    let items = e.operator_path_enum(h, path)?;
    let mut ids = Vec::with_capacity(items.len());
    for &(id, _) in items { if !ids.contains(&id) { ids.push(id); } }
    let value = e.operator_path_get(h, path)?;
    let index = ids.iter().position(|id| Some(*id) == value.as_str()).ok_or_else(|| ShimError::value(format!("unknown enum value {value} at '{path}'")))?;
    let step = if operator_bool(k, "reverse", false)? { -1 } else { 1 };
    let next = index as isize + step;
    let index = if operator_bool(k, "wrap", false)? { next.rem_euclid(ids.len() as isize) }
        else { next.clamp(0, ids.len() as isize - 1) };
    write(e, h, path, json!(ids[index as usize]))
}

fn set_id(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some((h, path)) = property(e, t, k)? else { return Err(ShimError::value("'data_path' needs an ID pointer")); };
    e.operator_path_set_id(h, path, operator_string(k, "value", "")?)?;
    Ok(FINISHED)
}

fn toggle(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !operator_string(k, "module", "")?.is_empty() { return Ok(PASS); }
    let Some((h, path)) = property(e, t, k)? else { return Ok(PASS); };
    let value = match e.operator_path_get(h, path) {
        Err(e) if e.code == ba_core::dom::BA_ERR_NOT_FOUND || matches!(e.kind, ba_core::dom::RNA_ERROR | ba_core::dom::RNA_TYPE) => return Ok(PASS),
        Err(e) => return Err(e),
        Ok(Value::Bool(v)) => json!(!v),
        Ok(Value::Number(v)) if v.is_f64() => json!(if v.as_f64() == Some(0.0) { 1.0 } else { 0.0 }),
        Ok(Value::Number(v)) => json!(i64::from(v.as_i64() == Some(0))),
        Ok(v) => {
            let kind = if v.is_string() { "a string" } else { "an RNA property of its declared type" };
            return Err(ShimError::new(ba_core::dom::BA_ERR_INVALID_ARG, ba_core::dom::RNA_CALL,
                format!("'{path}' expected {kind}, not bool")));
        }
    };
    write(e, h, path, value)
}

fn toggle_enum(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some((h, path)) = property(e, t, k)? else { return Ok(PASS); };
    let a = operator_string(k, "value_1", "")?;
    let b = operator_string(k, "value_2", "")?;
    let current = e.operator_path_get(h, path)?;
    write(e, h, path, json!(if current.as_str() == Some(b) { a } else { b }))
}

fn collection_boolean(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let items = operator_string(k, "data_path_iter", "")?;
    let path = operator_string(k, "data_path_item", "")?;
    if items.is_empty() || path.is_empty() { return Err(ShimError::value("'data_path_iter' and 'data_path_item' must name a collection and a boolean property")); }
    let action = choice(k, "type", "TOGGLE", &["TOGGLE", "ENABLE", "DISABLE"])?;
    let handles = if let Some(handles) = t.member_list(items) { handles.to_vec() } else { match items {
        "selected_objects" | "selected_editable_objects" => t.selected(e)?,
        "visible_objects" | "selectable_objects" | "editable_objects" =>
            e.apidata_context_objects(t.member("view_layer").map(Ok).unwrap_or_else(|| e.view_layer())?, items)?,
        _ => {
            let Some((h, path)) = target(e, t, items)? else { return Ok(PASS); };
            e.collection_items(h, path)?
        }
    }};
    let mut eligible = Vec::new();
    let mut any_enabled = false;
    for h in handles {
        match e.operator_path_get(h, path) {
            Ok(Value::Bool(enabled)) => {
                eligible.push(h);
                any_enabled |= enabled;
            }
            Ok(_) => {
                warnings.push(format!("Non boolean value found: {items}[ ].{path}"));
                return Ok(CANCELLED);
            }
            Err(_) => {}
        }
    }
    if eligible.is_empty() { return Ok(CANCELLED); }
    let enabled = action == "ENABLE" || (action == "TOGGLE" && !any_enabled);
    for h in eligible { e.operator_path_set(h, path, json!(enabled))?; }
    Ok(FINISHED)
}

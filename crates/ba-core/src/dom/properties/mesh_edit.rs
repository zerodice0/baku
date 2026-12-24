//! Mesh editing and UV state.

use super::{Field, Handle, Key, NativeEngine, Record, Result, ShimError, Value, json};

pub(super) fn mapping(v: Record<'_>, path: &str) -> Option<Field> {
    match (v.ty(), path) {
        ("Object", "mode") => Some(Field::Int("mode", 0, i32::MAX.into())),
        ("ToolSettings", "selectmode") => Some(Field::Int("selectmode", 1, 7)),
        ("ToolSettings", "use_uv_select_sync") => Some(Field::Bit("uv_flag", 1 << 0)),
        _ => None,
    }
}

pub(super) fn get(e: &NativeEngine, h: Handle, path: &str) -> Result<Option<Value>> {
    if path == "mode" && e.value(h)?.ty() == "Object" {
        return Ok(Some(json!(match e.value(h)?.int("mode") {
            1 => "EDIT",
            2 => "SCULPT",
            4 => "VERTEX_PAINT",
            8 => "WEIGHT_PAINT",
            16 => "TEXTURE_PAINT",
            32 => "PARTICLE_EDIT",
            64 => "POSE",
            _ => "OBJECT",
        })));
    }
    if path == "cursor.location" && e.value(h)?.ty() == "Scene" {
        return Ok(Some(json!(e.value(h)?.floats::<3>("cursor.location"))));
    }
    if path == "mesh_select_mode" && e.value(h)?.ty() == "ToolSettings" {
        let mask = (e.value(h)?.int("selectmode") as u8 & 7).max(1);
        return Ok(Some(json!([mask & 1 != 0, mask & 2 != 0, mask & 4 != 0])));
    }
    if !matches!(
        path,
        "active_uv_map_attribute"
            | "default_uv_map_attribute"
            | "clone_uv_map_attribute"
            | "stencil_uv_map_attribute"
    ) {
        return Ok(None);
    }
    let v = e.value(h)?;
    if v.ty() != "Mesh" {
        return Ok(None);
    }
    let stored = if v.field(path).is_some() {
        let p = v.ptr(path);
        if p != 0 {
            v.data(path)
                .map(|b| {
                    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                    String::from_utf8_lossy(&b[..end]).into_owned()
                })
                .unwrap_or_default()
        } else {
            v.string(path).to_owned()
        }
    } else {
        String::new()
    };
    Ok(Some(json!(stored)))
}

pub(super) fn set(e: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    if path == "cursor.location" && e.value(h)?.ty() == "Scene" {
        let position: [f32; 3] = serde_json::from_value(value.clone())
            .map_err(|_| ShimError::value("cursor.location expects three finite numbers"))?;
        if !position.iter().all(|x| x.is_finite()) {
            return Err(ShimError::value(
                "cursor.location expects three finite numbers",
            ));
        }
        e.writable(h)?;
        e.edit(|edit| edit.floats(h.key, path, &position))?;
        return Ok(true);
    }
    if path == "mesh_select_mode" && e.value(h)?.ty() == "ToolSettings" {
        let a = value
            .as_array()
            .filter(|a| a.len() == 3 && a.iter().all(Value::is_boolean))
            .ok_or_else(|| ShimError::value("mesh_select_mode expects three booleans"))?;
        let mask = a.iter().enumerate().fold(0u8, |mask, (i, v)| {
            mask | (u8::from(v.as_bool().unwrap()) << i)
        });
        if mask != 0 {
            e.mesh_set_select_mode(mask)?;
            if let Some(o) = e.active_object().filter(|&o| {
                e.value(o)
                    .is_ok_and(|v| v.int("type") == 1 && v.int("mode") == 1)
            }) {
                let mesh = e.bmesh_read(o)?;
                let mut state = e.mesh_edit_selection(o)?;
                state.reconcile(&mesh, mask);
                e.mesh_write_edit_selection(o, &state)?;
            }
        }
        return Ok(true);
    }
    if !matches!(
        path,
        "active_uv_map_attribute"
            | "default_uv_map_attribute"
            | "clone_uv_map_attribute"
            | "stencil_uv_map_attribute"
    ) || e.value(h)?.ty() != "Mesh"
    {
        return Ok(false);
    }
    let text = value
        .as_str()
        .ok_or_else(|| ShimError::value("expected string"))?
        .to_owned();
    let key = h.key;
    let owner = h.old();
    let old = e.value(h)?.ptr(path);
    let field_name = path.to_owned();
    e.edit(move |e| {
        let dna = e.file.dna();
        let sdna = dna.find("Mesh").ok_or_else(|| ShimError::missing("Mesh"))?;
        let Some(f) = dna.field(sdna, &field_name) else {
            return Ok(());
        };
        if f.pointer {
            if text.is_empty() {
                e.ptr(key, &field_name, 0)?;
            } else {
                let mut cstr = text.into_bytes();
                cstr.push(0);
                let raw = e.raw(owner, &cstr)?;
                e.ptr(key, &field_name, raw.old)?;
            }
            if old != 0 {
                e.delete(Key::data(owner, old))?;
            }
        } else {
            e.string(key, &field_name, &text)?;
        }
        Ok(())
    })?;
    Ok(true)
}

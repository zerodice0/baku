//! Linked libraries and ID overrides.

use super::{Field, Handle, NativeEngine, Record, Result, Value};

pub(super) fn mapping(_v: Record<'_>, _path: &str) -> Option<Field> {
    None
}

pub(super) fn get(e: &NativeEngine, h: Handle, path: &str) -> Result<Option<Value>> {
    let v = e.value(h)?;
    Ok(Some(match (v.ty(), path) {
        ("Library", "filepath") => Value::from(v.string(if v.field("filepath").is_some() {
            "filepath"
        } else {
            "name"
        })),
        ("IDOverrideLibrary", "is_system_override") => Value::Bool(v.int("flag") & 2 != 0),
        ("IDOverrideLibraryProperty", "rna_path") => Value::from(v.string("rna_path")),
        ("IDOverrideLibraryPropertyOperation", "operation") => {
            Value::from(match v.int("operation") {
                0 => "NOOP",
                1 => "REPLACE",
                101 => "ADD",
                102 => "SUBTRACT",
                103 => "MULTIPLY",
                201 => "INSERT_AFTER",
                202 => "INSERT_BEFORE",
                255 => "CUSTOM",
                _ => return Err(super::ShimError::unsupported("unknown override operation")),
            })
        }
        (
            "IDOverrideLibraryPropertyOperation",
            "subitem_reference_index" | "subitem_local_index",
        ) => Value::from(v.int(path)),
        ("IDOverrideLibraryPropertyOperation", "subitem_reference_name" | "subitem_local_name") => {
            Value::from(v.string(path))
        }
        _ => return Ok(None),
    }))
}

pub(super) fn set(e: &mut NativeEngine, h: Handle, path: &str, new: &Value) -> Result<bool> {
    let v = e.value(h)?;
    if v.ty() == "IDOverrideLibrary" && path == "is_system_override" {
        let enabled = new
            .as_bool()
            .ok_or_else(|| super::ShimError::value("expected a boolean"))?;
        let flags = (v.int("flag") & !2) | if enabled { 2 } else { 0 };
        e.edit(|edit| edit.int(h.key, "flag", flags))?;
        return Ok(true);
    }
    if let Some(over) = v.follow("id.override_library") {
        if over.int("flag") & 2 != 0 {
            return Err(super::ShimError::read_only(
                "system library overrides are not editable",
            ));
        }
        if !super::super::library::supports_override_value(v.ty(), path) {
            return Err(super::ShimError::unsupported(format!(
                "cannot record a library override of {}.{path}; make the data-block local first",
                v.ty()
            )));
        }
    }
    Ok(false)
}

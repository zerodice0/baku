//! Linked libraries and ID overrides.

use super::{Handle, NativeEngine, Result, TargetCheck, Value};

pub(super) fn pointer_field(v: Value<'_>, key: &str) -> Option<String> {
    let field = match key {
        "override_library" if v.field("id.override_library").is_some() => "id.override_library",
        "override_library" if v.ty() == "ID" => "override_library",
        "library" if v.ty() == "ID" => "lib",
        _ => return None,
    };
    Some(field.to_owned())
}

pub(super) fn pointer_check(_ty: &str, _key: &str) -> Option<(TargetCheck, bool)> {
    None
}

pub(super) fn items(e: &NativeEngine, h: Handle, key: &str) -> Result<Option<Vec<Handle>>> {
    match (e.value(h)?.ty(), key) {
        ("IDOverrideLibrary", "properties") | ("IDOverrideLibraryProperty", "operations") => {
            Ok(Some(e.paths_list_handles(h, key)?))
        }
        _ => Ok(None),
    }
}

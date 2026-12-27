//! Mesh editing and UV state.

use super::{Handle, Key, NativeEngine, Result, TargetCheck, Value};

pub(super) fn pointer_field(_v: Value<'_>, _key: &str) -> Option<String> {
    None
}

pub(super) fn pointer_check(_ty: &str, _key: &str) -> Option<(TargetCheck, bool)> {
    None
}

pub(super) fn items(e: &NativeEngine, h: Handle, key: &str) -> Result<Option<Vec<Handle>>> {
    Ok(match (e.value(h)?.ty(), key) {
        ("Object", "vertex_groups") => {
            let defbase = e.paths_list_handles(h, "defbase")?;
            if !defbase.is_empty() {
                Some(defbase)
            } else if let Some(data) = e
                .value(h)?
                .follow("data")
                .filter(|d| matches!(d.ty(),"Mesh"|"Lattice"|"GreasePencil") && d.field("vertex_group_names").is_some())
            {
                let mesh_h = e.handle(Key::id(data.old()))?;
                Some(e.paths_list_handles(mesh_h, "vertex_group_names")?)
            } else {
                Some(defbase)
            }
        }
        ("Mesh", "vertex_group_names") => Some(e.paths_list_handles(h, "vertex_group_names")?),
        _ => None,
    })
}

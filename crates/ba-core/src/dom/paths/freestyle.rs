use super::{
    COLLECTION_KINDS, Handle, Kind, NativeEngine, OBJECT_KINDS, Result, TargetCheck, Value,
};
use crate::dom::nested::freestyle::{LINESETS, MODIFIER_LISTS, MODULES};

pub(super) fn pointer_field(v: Value<'_>, key: &str) -> Option<String> {
    match (v.ty(), key) {
        ("FreestyleLineSet", "collection") => Some("group".into()),
        ("FreestyleLineStyle", "node_tree") => Some("nodetree".into()),
        ("GreasePencilLineartModifierData", "source_collection") => {
            Some("source_collection".into())
        }
        _ => None,
    }
}

pub(super) fn pointer_check(ty: &str, key: &str) -> Option<(TargetCheck, bool)> {
    let kinds = match (ty, key) {
        ("FreestyleLineSet", "collection" | "group") => COLLECTION_KINDS,
        ("FreestyleLineSet", "linestyle") => &[Kind::LineStyle],
        ("FreestyleModuleConfig", "script") => &[Kind::Text],
        (ty, "target") if ty.starts_with("LineStyle") && ty.ends_with("DistanceFromObject") => {
            OBJECT_KINDS
        }
        ("GreasePencilLineartModifierData", "source_collection") => COLLECTION_KINDS,
        (
            "GreasePencilLineartModifierData",
            "source_object" | "source_camera" | "light_contour_object",
        ) => OBJECT_KINDS,
        ("GreasePencilLineartModifierData", "target_material") => &[Kind::Material],
        _ => return None,
    };
    Some((TargetCheck::Kinds(kinds), false))
}

pub(super) fn items(e: &NativeEngine, h: Handle, key: &str) -> Result<Option<Vec<Handle>>> {
    let list = match (e.value(h)?.ty(), key) {
        ("ViewLayer", "freestyle_settings.linesets") => LINESETS,
        ("ViewLayer", "freestyle_settings.modules") => MODULES,
        ("FreestyleLineStyle", list) if MODIFIER_LISTS.contains(&list) => list,
        _ => return Ok(None),
    };
    e.paths_list_handles(h, list).map(Some)
}

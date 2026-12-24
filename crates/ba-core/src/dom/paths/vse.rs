use super::{Handle, Key, NativeEngine, Result, Value};
use crate::dom::nested::vse::{MODS, record_type, tree};

pub(super) fn pointer_field(v: Value<'_>, key: &str) -> Option<String> {
    Some(
        match (record_type(v), key) {
            ("Scene", "sequence_editor") => "ed",
            ("Editing", "active_strip") => "act_strip",
            ("Strip", "input_1") => "input1",
            ("Strip", "input_2") => "input2",
            ("Strip", "font" | "node_group") => "effectdata",
            ("Strip", "crop" | "transform" | "proxy") => "data",
            (ty, "input_mask_strip") if MODS.iter().any(|m| m.2 == ty) => "modifier.mask_strip",
            (ty, "input_mask_id") if MODS.iter().any(|m| m.2 == ty) => "modifier.mask_id",
            _ => return None,
        }
        .to_owned(),
    )
}

pub(super) fn pointer(
    engine: &NativeEngine,
    h: Handle,
    v: Value<'_>,
    key: &str,
) -> Result<Option<Option<Handle>>> {
    let target = match (record_type(v), key) {
        ("Strip", "crop" | "transform" | "proxy") => v.follow("data").map_or(0, |d| d.ptr(key)),
        ("Strip", "font") if v.int("type") == 41 => {
            v.follow("effectdata").map_or(0, |d| d.ptr("text_font"))
        }
        ("Strip", "node_group") if v.int("type") == 16 => {
            v.follow("effectdata").map_or(0, |d| d.ptr("node_group"))
        }
        _ => return Ok(None),
    };
    Ok(Some(if target == 0 {
        None
    } else {
        Some(engine.paths_pointer_target_handle(h.owner(), target)?)
    }))
}

pub(super) fn items(
    engine: &NativeEngine,
    h: Handle,
    ty: &str,
    key: &str,
) -> Result<Option<Vec<Handle>>> {
    let ty = if ty == "Sequence" { "Strip" } else { ty };
    let list = match (ty, key) {
        ("Mask", "layers") => "masklayers",
        ("MaskLayer", "splines") => "splines",
        ("Editing", "strips") => "seqbase",
        ("Editing", "meta_stack") => {
            return engine
                .value(h)?
                .list("metastack")
                .filter_map(|m| m.follow("parent_strip"))
                .map(|s| engine.handle(Key::data(h.owner(), s.old())))
                .collect::<Result<Vec<_>>>()
                .map(Some);
        }
        ("Editing" | "Strip", "channels") => "channels",
        ("Strip", "strips") if engine.value(h)?.int("type") == 1 => "seqbase",
        ("Strip", "modifiers") => "modifiers",
        ("SoundEqualizerModifierData", "graphics") => "graphics",
        ("Editing", "strips_all") => {
            return tree(engine.value(h)?)
                .into_iter()
                .map(|(_, s)| engine.handle(Key::data(h.owner(), s.old())))
                .collect::<Result<Vec<_>>>()
                .map(Some);
        }
        _ => return Ok(None),
    };
    engine.paths_list_handles(h, list).map(Some)
}

//! Scene keying-set and path maintenance from the animation namespace.

use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value};

pub(super) const OPS: &[Op] = &[
    Op { id: "anim.keying_set_add", keys: &[], poll: |e, t, _| scene(e, t).is_ok(), run: add_set },
    Op { id: "anim.keying_set_remove", keys: &[], poll: has_set, run: remove_set },
    Op { id: "anim.keying_set_path_add", keys: &[], poll: has_set, run: add_path },
    Op { id: "anim.keying_set_path_remove", keys: &[], poll: has_path, run: remove_path },
];

fn scene(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    t.scene.map_or_else(|| e.active_scene(), Ok)
}

fn active(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    e.apidata_active_keying_set(scene(e, t)?)
}

fn has_set(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active(e, t).is_ok_and(|set| set.is_some())
}

fn has_path(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active(e, t).ok().flatten().and_then(|set| e.value(set).ok())
        .is_some_and(|v| v.int("active_path") > 0 && v.ptr("paths.first") != 0)
}

fn add_set(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    e.apidata_keying_set_new(scene(e, t)?, "", "")?;
    Ok("FINISHED")
}

fn remove_set(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    e.apidata_keying_set_remove_active(scene(e, t)?)?;
    Ok("FINISHED")
}

fn add_path(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    e.apidata_keying_path_add_empty(active(e, t)?.ok_or_else(|| ShimError::missing("no active keying set"))?)?;
    Ok("FINISHED")
}

fn remove_path(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    e.apidata_keying_path_remove_active(active(e, t)?.ok_or_else(|| ShimError::missing("no active keying set"))?)?;
    Ok("FINISHED")
}

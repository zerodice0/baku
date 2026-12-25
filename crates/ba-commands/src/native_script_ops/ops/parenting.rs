use super::{Op, Rna, Targets, choice};
use ba_core::dom::{NativeEngine, ShimError};
use serde_json::{Map, Value};

pub(super) const OPS: &[Op] = &[Op {
    id: "object.parent_set",
    keys: &["type", "xmirror", "keep_transform"],
    poll: |engine, targets, mode| mode == "OBJECT" && targets.active(engine).is_some(),
    run: parent_set,
}];

fn parent_set(
    engine: &mut NativeEngine,
    args: &Map<String, Value>,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let kind = choice(args, "type", "OBJECT", &["OBJECT", "ARMATURE", "ARMATURE_NAME", "ARMATURE_AUTO"])?;
    let get_flag = |name| args.get(name).map_or(Ok(false), |value| {
        value.as_bool().ok_or_else(|| ShimError::value(format!("{name}: expected a boolean")))
    });
    let mirror = get_flag("xmirror")?;
    let keep_transform = get_flag("keep_transform")?;
    let parent = targets.active(engine).ok_or_else(|| ShimError::missing("active object"))?;
    if kind != "OBJECT" && engine.value(parent)?.int("type") != 25 {
        return Ok("CANCELLED");
    }
    for child in targets.selected(engine)? {
        let object = engine.value(child)?;
        if child == parent || object.ptr("id.lib") != 0 {
            continue;
        }
        if kind != "OBJECT" && object.int("type") == 1 {
            engine.parent_mesh_armature(child, parent, kind, mirror, keep_transform, warnings)?;
        } else if kind == "OBJECT" {
            engine.set_object_parent(child, parent, keep_transform)?;
        } else {
            return Err(ShimError::unsupported("armature parenting currently expects mesh children"));
        }
    }
    Ok("FINISHED")
}

use super::{Op, Rna, Targets, choice};
use ba_core::dom::{NativeEngine, ShimError};
use serde_json::{Map, Value};

pub(super) const OPS: &[Op] = &[Op {
    id: "object.parent_set",
    keys: &["type", "xmirror", "keep_transform"],
    poll: |engine, targets, _| targets.active(engine).is_some(),
    run: parent_set,
}, Op {
    id: "object.vertex_parent_set",
    keys: &[],
    poll: |engine, targets, mode| mode == "EDIT" && targets.active(engine).is_some_and(|h|
        engine.value(h).is_ok_and(|v| matches!(v.int("type"), 1 | 2 | 3 | 22))),
    run: |e, _, t, reports| {
        let parent = super::object_author::require_active(e, t)?;
        let handles_visible = t.area_space(e).and_then(|(kind,h)| (kind==1).then_some(h))
            .and_then(|h| e.value(h).ok()).is_none_or(|v| v.int("overlay.handle_display")!=2);
        let indices = e.vertex_parent_selection(parent, handles_visible)?;
        if !matches!(indices.len(), 1 | 3) {
            reports.push("ERROR: Select either 1 or 3 vertices to parent to".into());
            return Ok("CANCELLED");
        }
        let mut children = super::object_edit::editable_selection(e, t)?;
        children.retain(|&child| child != parent);
        if !children.is_empty() { e.set_selected_vertex_parent(parent, &children, &indices)?; }
        Ok("FINISHED")
    },
}];

fn parent_set(
    engine: &mut NativeEngine,
    args: &Map<String, Value>,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    if targets.invoked() && !args.contains_key("type") { return Ok("INTERFACE"); }
    let kind = choice(args, "type", "OBJECT", &[
        "OBJECT", "ARMATURE", "ARMATURE_NAME", "ARMATURE_ENVELOPE", "ARMATURE_AUTO",
        "BONE", "BONE_RELATIVE", "CURVE", "FOLLOW", "PATH_CONST", "LATTICE", "VERTEX", "VERTEX_TRI",
    ])?;
    let get_flag = |name| args.get(name).map_or(Ok(false), |value| {
        value.as_bool().ok_or_else(|| ShimError::value(format!("{name}: expected a boolean")))
    });
    let mirror = get_flag("xmirror")?;
    let keep_transform = get_flag("keep_transform")?;
    let parent = targets.active(engine).ok_or_else(|| ShimError::missing("active object"))?;
    let mut children = super::object_edit::editable_selection(engine, targets)?;
    children.retain(|&child| child != parent);
    if kind == "OBJECT" {
        engine.set_objects_parent(&children, parent, keep_transform)?;
        return Ok("FINISHED");
    }
    if matches!(kind, "VERTEX" | "VERTEX_TRI") {
        engine.set_nearest_vertex_parent(parent, &children, if kind == "VERTEX" { 1 } else { 3 }, keep_transform)?;
        return Ok("FINISHED");
    }
    for child in children {
        let child_type = engine.value(child)?.int("type");
        let deformable = matches!(child_type, 1 | 2 | 3 | 4 | 22 | 30);
        match kind {
            "BONE" | "BONE_RELATIVE" => engine.set_object_bone_parent(child, parent, kind == "BONE_RELATIVE", keep_transform)?,
            "FOLLOW" | "PATH_CONST" => {
                if engine.value(parent)?.int("type") != 2 { return Ok("CANCELLED") }
                engine.set_path_parent(child, parent, kind == "PATH_CONST", keep_transform)?;
            }
            "ARMATURE" | "ARMATURE_NAME" | "ARMATURE_AUTO" | "ARMATURE_ENVELOPE" if deformable =>
                engine.parent_mesh_armature(child, parent, kind, mirror, keep_transform, warnings)?,
            "CURVE" | "LATTICE" if deformable => {
                engine.set_object_parent(child, parent, keep_transform)?;
                let modifier_kind = if kind == "LATTICE" && child_type == 30 { "GREASE_PENCIL_LATTICE" } else { kind };
                if !engine.modifiers(child)?.into_iter().any(|m| {
                    engine.modifier_kind(m).is_ok_and(|k| k == modifier_kind)
                        && engine.value(m).is_ok_and(|v| v.ptr("object") == parent.old())
                }) {
                    let modifier = engine.create_modifier(child, modifier_kind, if kind == "CURVE" { "Curve" } else { "Lattice" })?;
                    engine.set_ptr(modifier, "object", Some(parent))?;
                }
            }
            _ => engine.set_object_parent(child, parent, keep_transform)?,
        }
    }
    Ok("FINISHED")
}

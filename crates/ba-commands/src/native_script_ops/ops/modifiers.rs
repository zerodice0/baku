//! Native modifier stack operators.

use super::{Op, Rna, Targets};
use ba_core::dom::{Handle, NativeEngine, ShimError};
use serde_json::{Map, Value};

type Kwargs = Map<String, Value>;
const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";

macro_rules! modifier_op {
    ($name:ident, $poll:ident, [$($key:literal),*]) => {
        Op {
            id: concat!("object.modifier_", stringify!($name)),
            keys: &[$($key),*],
            poll: $poll,
            run: $name,
        }
    };
}

pub(super) const OPS: &[Op] = &[
    modifier_op!(add, editable, ["type", "use_selected_objects"]),
    modifier_op!(
        remove,
        editable,
        ["modifier", "report", "use_selected_objects"]
    ),
    modifier_op!(move_up, editable, ["modifier"]),
    modifier_op!(move_down, editable, ["modifier"]),
    modifier_op!(
        move_to_index,
        editable,
        ["modifier", "index", "use_selected_objects"]
    ),
    modifier_op!(
        apply,
        can_apply,
        [
            "modifier",
            "report",
            "merge_customdata",
            "single_user",
            "all_keyframes",
            "use_selected_objects"
        ]
    ),
    modifier_op!(
        apply_as_shapekey,
        can_apply,
        [
            "modifier",
            "report",
            "keep_modifier",
            "use_selected_objects"
        ]
    ),
    modifier_op!(copy_to_selected, can_copy, ["modifier"]),
    modifier_op!(set_active, active, ["modifier"]),
    Op {
        id: "dpaint.type_toggle",
        keys: &["type"],
        poll: editable,
        run: paint_type_toggle,
    },
    Op {
        id: "object.multires_subdivide",
        keys: &["modifier", "mode"],
        poll: super::object_geometry::multires_poll,
        run: multires_subdivide,
    },
];

fn active(engine: &NativeEngine, targets: &Targets, _: &str) -> bool {
    targets.active(engine).is_some()
}

fn local(engine: &NativeEngine, h: Handle) -> bool {
    engine
        .value(h)
        .is_ok_and(|ob| ob.ty() == "Object" && ob.ptr("id.lib") == 0)
}

fn editable(engine: &NativeEngine, targets: &Targets, _: &str) -> bool {
    targets.active(engine).is_some_and(|h| local(engine, h))
}

fn can_apply(engine: &NativeEngine, targets: &Targets, mode: &str) -> bool {
    mode != "EDIT"
        && targets.active(engine).is_some_and(|h| {
            engine.value(h).is_ok_and(|ob| {
                ob.int("type") == 1
                    && ob.ptr("id.lib") == 0
                    && ob.ptr("id.override_library") == 0
                    && ob.follow("data").is_some_and(|data| {
                        data.ptr("id.lib") == 0 && data.ptr("id.override_library") == 0
                    })
            })
        })
}

fn can_copy(engine: &NativeEngine, targets: &Targets, _: &str) -> bool {
    targets.active(engine).is_some_and(|source| {
        supports_modifiers(engine, source)
            && targets.selected(engine).is_ok_and(|selected| {
                selected
                    .into_iter()
                    .any(|h| h != source && supports_modifiers(engine, h))
            })
    })
}

fn supports_modifiers(engine: &NativeEngine, h: Handle) -> bool {
    engine.accepts_object_modifier(h, "NODES") || engine.accepts_object_modifier(h, "LATTICE")
}

fn text<'a>(args: &'a Kwargs, key: &str, default: &'a str) -> Rna<&'a str> {
    args.get(key).map_or(Ok(default), |v| {
        v.as_str()
            .ok_or_else(|| ShimError::value(format!("{key}: expected a string")))
    })
}

fn flag(args: &Kwargs, key: &str, default: bool) -> Rna<bool> {
    args.get(key).map_or(Ok(default), |v| {
        v.as_bool()
            .ok_or_else(|| ShimError::value(format!("{key}: expected a boolean")))
    })
}

fn active_object(engine: &NativeEngine, targets: &Targets) -> Rna<Handle> {
    targets
        .active(engine)
        .ok_or_else(|| ShimError::invalid("No active object"))
}

fn edit_targets(engine: &NativeEngine, targets: &Targets, args: &Kwargs) -> Rna<Vec<Handle>> {
    if flag(args, "use_selected_objects", false)? {
        Ok(targets
            .selected(engine)?
            .into_iter()
            .filter(|&h| local(engine, h))
            .collect())
    } else {
        Ok(vec![active_object(engine, targets)?])
    }
}

fn status(changed: bool) -> &'static str {
    if changed { FINISHED } else { CANCELLED }
}

fn paint_type_toggle(
    engine: &mut NativeEngine,
    args: &Kwargs,
    targets: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let object = active_object(engine, targets)?;
    Ok(status(engine.dynamic_paint_type_toggle(
        object,
        text(args, "type", "CANVAS")?,
    )?))
}

fn add(
    engine: &mut NativeEngine,
    args: &Kwargs,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let kind = text(args, "type", "SUBSURF")?;
    let mut changed = false;
    for object in edit_targets(engine, targets, args)? {
        if !engine.accepts_object_modifier(object, kind) {
            warnings.push(format!(
                "Modifiers cannot be added to object '{}'",
                engine.value(object)?.id_name()
            ));
            continue;
        }
        if engine.modifier_limit_reached(object, kind)? {
            warnings.push("Only one modifier of this type is allowed".into());
            continue;
        }
        engine.add_object_modifier(object, kind, None)?;
        changed = true;
    }
    Ok(status(changed))
}

fn remove(
    engine: &mut NativeEngine,
    args: &Kwargs,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let name = text(args, "modifier", "")?;
    let report = flag(args, "report", false)?;
    let mut changed = false;
    for ob in edit_targets(engine, targets, args)? {
        if let Some(h) = engine.modifier_named(ob, name)? {
            engine.remove_object_modifier(ob, h)?;
            changed = true;
        }
    }
    if changed && report {
        warnings.push(format!("Removed modifier: {name}"));
    }
    Ok(status(changed))
}

fn multires_subdivide(
    engine: &mut NativeEngine,
    args: &Kwargs,
    targets: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let object = active_object(engine, targets)?;
    let Some(modifier) = super::object_geometry::multires_modifier(engine, object, args, targets)? else {
        return Ok(CANCELLED);
    };
    match text(args, "mode", "CATMULL_CLARK")? {
        "CATMULL_CLARK" => engine.multires_subdivide(object, modifier)?,
        "SIMPLE" | "LINEAR" => {
            return Err(ShimError::unsupported(
                "Multires subdivision with linear displacement reshape",
            ));
        }
        _ => return Err(ShimError::value("invalid Multires subdivision mode")),
    }
    Ok(FINISHED)
}

fn modifier_index(
    engine: &NativeEngine,
    object: Handle,
    name: &str,
) -> Rna<Option<(usize, usize)>> {
    let Some(modifier) = engine.modifier_named(object, name)? else {
        return Ok(None);
    };
    let stack = engine.modifiers(object)?;
    Ok(stack
        .iter()
        .position(|h| *h == modifier)
        .map(|index| (index, stack.len())))
}

fn move_adjacent(
    engine: &mut NativeEngine,
    args: &Kwargs,
    targets: &Targets,
    warnings: &mut Vec<String>,
    down: bool,
) -> Rna<&'static str> {
    let ob = active_object(engine, targets)?;
    let name = text(args, "modifier", "")?;
    let Some((index, len)) = modifier_index(engine, ob, name)? else {
        return Ok(CANCELLED);
    };
    let dest = if down {
        (index + 1 < len).then_some(index + 1)
    } else {
        index.checked_sub(1)
    };
    let Some(dest) = dest else {
        let end = if down { "end" } else { "start" };
        warnings.push(format!("Cannot move modifier beyond the {end} of the list"));
        return Ok(CANCELLED);
    };
    match engine.move_modifier_partial(ob, index, dest) {
        Ok(_) => Ok(FINISHED),
        Err(error) => {
            if error.message != "Cannot move past a pinned modifier" {
                warnings.push(error.message);
            }
            Ok(CANCELLED)
        }
    }
}

fn move_up(
    engine: &mut NativeEngine,
    args: &Kwargs,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    move_adjacent(engine, args, targets, warnings, false)
}

fn move_down(
    engine: &mut NativeEngine,
    args: &Kwargs,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    move_adjacent(engine, args, targets, warnings, true)
}

fn move_to_index(
    engine: &mut NativeEngine,
    args: &Kwargs,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let name = text(args, "modifier", "")?;
    let to = args.get("index").map_or(Ok(0), |v| {
        v.as_i64()
            .or_else(|| {
                v.as_f64()
                    .filter(|x| x.fract() == 0.0 && x.abs() <= i32::MAX as f64)
                    .map(|x| x as i64)
            })
            .map(|i| i.clamp(0, i64::from(i32::MAX)) as usize)
            .ok_or_else(|| ShimError::value("index: expected an integer"))
    })?;
    let mut changed = false;
    for ob in edit_targets(engine, targets, args)? {
        let Some((index, _)) = modifier_index(engine, ob, name)? else {
            continue;
        };
        match engine.move_modifier_partial(ob, index, to) {
            Ok(warning) => {
                changed = true;
                if let Some(warning) =
                    warning.filter(|w| *w != "Cannot move past a pinned modifier")
                {
                    warnings.push(warning.into());
                }
            }
            Err(error) if error.message != "Cannot move past a pinned modifier" => {
                warnings.push(error.message)
            }
            Err(_) => (),
        }
    }
    Ok(status(changed))
}

fn apply_to_targets(
    engine: &mut NativeEngine,
    args: &Kwargs,
    targets: &Targets,
    warnings: &mut Vec<String>,
    checks_users: bool,
    bake: impl Fn(&mut NativeEngine, Handle, Handle) -> Rna<Option<&'static str>>,
) -> Rna<&'static str> {
    let name = text(args, "modifier", "")?;
    let report = flag(args, "report", false)?;
    let before = warnings.len();
    let mut changed = false;
    let objects = edit_targets(engine, targets, args)?;
    if checks_users {
        engine.prepare_modifier_apply_users(&objects, name);
    }
    for object in objects {
        if let Some(h) = engine.modifier_named(object, name)? {
            if let Some(warning) = bake(engine, object, h)? {
                warnings.push(warning.into());
            }
            changed = true;
        }
    }
    if changed && report && warnings.len() == before {
        warnings.push(format!("Applied modifier: {name}"));
    }
    Ok(status(changed))
}

fn apply(
    engine: &mut NativeEngine,
    args: &Kwargs,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let single_user = flag(args, "single_user", false)?;
    let merge = flag(args, "merge_customdata", true)?;
    let _ = flag(args, "all_keyframes", false)?;
    apply_to_targets(engine, args, targets, warnings, true, |engine, object, h| {
        engine.apply_modifier(object, h, single_user, merge)
    })
}

fn apply_as_shapekey(
    engine: &mut NativeEngine,
    args: &Kwargs,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let keep = flag(args, "keep_modifier", false)?;
    apply_to_targets(engine, args, targets, warnings, false, |engine, object, h| {
        engine.apply_modifier_as_shapekey(object, h, keep)
    })
}

fn set_active(
    engine: &mut NativeEngine,
    args: &Kwargs,
    targets: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let ob = active_object(engine, targets)?;
    let modifier = engine.modifier_named(ob, text(args, "modifier", "")?)?;
    engine.set_active_modifier(ob, modifier)?;
    Ok(FINISHED)
}

fn copy_to_selected(
    engine: &mut NativeEngine,
    args: &Kwargs,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let source = active_object(engine, targets)?;
    let name = text(args, "modifier", "")?;
    let Some(h) = engine.modifier_named(source, name)? else {
        return Ok(CANCELLED);
    };
    let kind = engine.modifier_kind(h)?;
    let mut changed = false;
    for object in targets.selected(engine)? {
        if object == source || !local(engine, object) {
            continue;
        }
        if !engine.accepts_object_modifier(object, kind) {
            warnings.push(format!(
                "Object '{}' does not support {kind} modifiers",
                engine.value(object)?.id_name()
            ));
            continue;
        }
        engine.copy_modifier_to_object(source, h, object)?;
        changed = true;
    }
    if !changed {
        return Err(ShimError::invalid(format!(
            "Modifier '{name}' was not copied to any objects"
        )));
    }
    Ok(FINISHED)
}

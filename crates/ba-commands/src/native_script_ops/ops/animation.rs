//! Native animation and rig-authoring operators.

use super::{
    Handle, Map, NativeEngine, Op, Rna, SIZE_MAX, ShimError, Targets, Value, add_object, number,
};
use ba_core::dom::Kind;

pub(super) const OPS: &[Op] = &[
    Op {
        id: "constraint.childof_set_inverse",
        keys: &["constraint", "owner"],
        poll: child_of_poll,
        run: child_of_inverse::<false>,
    },
    Op {
        id: "constraint.childof_clear_inverse",
        keys: &["constraint", "owner"],
        poll: child_of_poll,
        run: child_of_inverse::<true>,
    },
    Op {
        id: "object.armature_add",
        keys: &[
            "radius",
            "location",
            "rotation",
            "scale",
            "align",
            "enter_editmode",
            "calc_uvs",
        ],
        poll: |e, t, mode| mode == "OBJECT" && t.scene(e).is_ok_and(|s| e.value(s).is_ok_and(|v| v.ptr("id.lib") == 0)),
        run: armature_add,
    },
    Op {
        id: "anim.keyframe_insert",
        keys: &["type"],
        // `modify_key_op_poll` needs an editor and a scene; without one, an object to key.
        poll: |engine, targets, mode| {
            targets.area.is_some() || matches!(mode, "OBJECT" | "POSE") && targets.active(engine).is_some()
        },
        run: keyframe_insert,
    },
    Op {
        id: "nla.bake",
        keys: &[
            "frame_start",
            "frame_end",
            "step",
            "only_selected",
            "visual_keying",
            "clear_constraints",
            "clear_parents",
            "use_current_action",
            "clean_curves",
            "bake_types",
            "channel_types",
        ],
        poll: |_, _, _| true,
        run: bake,
    },
    Op {
        id: "nla.tweakmode_enter",
        keys: &["isolate_action", "use_upper_stack_evaluation"],
        poll: tweak_poll::<false>,
        run: tweak_enter,
    },
    Op {
        id: "nla.tweakmode_exit",
        keys: &["isolate_action"],
        poll: tweak_poll::<true>,
        run: tweak_exit,
    },
];

fn child_of_poll(engine: &NativeEngine, targets: &Targets, mode: &str) -> bool {
    matches!(mode, "OBJECT" | "POSE")
        && (targets.active(engine).is_some() || targets.constraint.is_some())
}

fn child_of_inverse<const CLEAR: bool>(
    engine: &mut NativeEngine,
    kwargs: &Map<String, Value>,
    targets: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let explicit_name = kwargs
        .get("constraint")
        .map(|v| {
            v.as_str()
                .ok_or_else(|| ShimError::value("constraint: expected a name"))
        })
        .transpose()?;
    let owner_type = kwargs
        .get("owner")
        .map(|v| {
            v.as_str()
                .ok_or_else(|| ShimError::value("owner: expected OBJECT or BONE"))
        })
        .transpose()?;
    if owner_type.is_some_and(|ty| !matches!(ty, "OBJECT" | "BONE")) {
        return Err(ShimError::value("owner: expected OBJECT or BONE"));
    }

    let override_constraint = targets.constraint.filter(|_| explicit_name.is_none());
    let object = if let Some(c) = override_constraint {
        let name = engine
            .document()
            .get(c.owner())
            .filter(|o| o.ty() == "Object")
            .ok_or_else(|| ShimError::invalid("constraint has no Object owner"))?
            .id_name();
        engine.find(Kind::Object, name)?
    } else {
        targets
            .active(engine)
            .ok_or_else(|| ShimError::missing("Child Of needs an active object"))?
    };
    let owner = if let Some(c) = override_constraint
        && engine.constraints(object)?.contains(&c)
    {
        object
    } else if owner_type == Some("BONE") || override_constraint.is_some() {
        let pose = engine
            .ptr(object, "pose")?
            .ok_or_else(|| ShimError::missing("object has no pose"))?;
        let bones = engine.collection_items(pose, "bones")?;
        if let Some(c) = override_constraint {
            bones
                .into_iter()
                .find(|&b| engine.constraints(b).is_ok_and(|list| list.contains(&c)))
                .ok_or_else(|| ShimError::missing("no bone owns this Child Of constraint"))?
        } else if let Some(bone) = targets.active_pose_bone {
            if !bones.contains(&bone) {
                return Err(ShimError::invalid("active pose bone is not on this object"));
            }
            bone
        } else {
            let active = engine
                .value(object)?
                .follow("data")
                .and_then(|a| a.follow("act_bone"))
                .ok_or_else(|| ShimError::missing("no active pose bone"))?
                .string("name");
            bones
                .into_iter()
                .find(|&b| engine.value(b).is_ok_and(|v| v.string("name") == active))
                .ok_or_else(|| ShimError::missing("no active pose bone"))?
        }
    } else {
        object
    };
    let constraint = if let Some(c) = override_constraint {
        c
    } else {
        let name =
            explicit_name.ok_or_else(|| ShimError::missing("no Child Of constraint specified"))?;
        engine
            .constraints(owner)?
            .into_iter()
            .find(|&c| engine.value(c).is_ok_and(|v| v.string("name") == name))
            .ok_or_else(|| ShimError::missing(format!("Child Of constraint '{name}' not found")))?
    };
    engine.constraint_child_of_inverse(owner, constraint, CLEAR)?;
    Ok("FINISHED")
}

fn bool_arg(kwargs: &Map<String, Value>, name: &str, default: bool) -> Rna<bool> {
    kwargs.get(name).map_or(Ok(default), |v| {
        v.as_bool()
            .ok_or_else(|| ShimError::value(format!("{name}: expected a boolean")))
    })
}

fn names(kwargs: &Map<String, Value>, name: &str, allowed: &[&str], default: u32) -> Rna<u32> {
    let Some(v) = kwargs.get(name) else {
        return Ok(default);
    };
    let parse = |v: &Value| -> Rna<u32> {
        let s = v
            .as_str()
            .ok_or_else(|| ShimError::value(format!("{name}: expected enum names")))?;
        allowed
            .iter()
            .position(|n| *n == s)
            .map(|i| 1 << i)
            .ok_or_else(|| ShimError::value(format!("{name}: unknown option {s}")))
    };
    if let Some(items) = v.as_array() {
        items.iter().try_fold(0, |mask, v| Ok(mask | parse(v)?))
    } else {
        parse(v)
    }
}

fn bake(
    engine: &mut NativeEngine,
    kwargs: &Map<String, Value>,
    targets: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let integer = |name: &str, default, low, high| {
        let n = number(kwargs, name, default, low, high)?;
        if n.fract() != 0.0 {
            return Err(ShimError::value(format!("{name}: expected an integer")));
        }
        Ok(n as i32)
    };
    let start = integer("frame_start", 1., -1_048_574., 1_048_574.)?;
    let end = integer("frame_end", 250., -1_048_574., 1_048_574.)?;
    let step = integer("step", 1., 1., 120.)?;
    let mut flags = names(kwargs, "bake_types", &["OBJECT", "POSE"], 2)?;
    for (i, (name, default)) in [
        ("only_selected", true),
        ("visual_keying", false),
        ("clear_constraints", false),
        ("clear_parents", false),
        ("use_current_action", false),
        ("clean_curves", false),
    ]
    .into_iter()
    .enumerate()
    {
        if bool_arg(kwargs, name, default)? {
            flags |= 1 << (i + 2);
        }
    }
    let channels = names(
        kwargs,
        "channel_types",
        &["LOCATION", "ROTATION", "SCALE", "BBONE", "PROPS"],
        31,
    )?;
    let mut selected = targets.selected(engine)?;
    if flags & 2 != 0
        && let Some(object) = targets.active(engine)
        && engine.value(object)?.int("mode") & (1 << 6) != 0
        && !selected.contains(&object)
    {
        selected.push(object);
    }
    Ok(
        if engine.native_nla_bake(&selected, [start, end, step], flags, channels)? {
            "FINISHED"
        } else {
            "CANCELLED"
        },
    )
}

fn keyframe_insert(
    engine: &mut NativeEngine,
    kwargs: &Map<String, Value>,
    targets: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let kind = kwargs.get("type").map_or(Ok("DEFAULT"), |v| {
        v.as_str()
            .ok_or_else(|| ShimError::value("expected a keying set name"))
    })?;
    super::animation_editor::deselect_editor_keys(engine, targets)?;
    if targets.area_space(engine).is_some_and(|(ty, _)| ty == SPACE_SEQUENCE) {
        let scene = targets.scene(engine)?;
        let raw = engine.value(scene)?;
        if kind == "DEFAULT" && raw.int("active_keyingset") == 0 {
            return insert_strip_keys(engine, scene);
        }
    }
    let pose = if let Some(active) = targets.active(engine) {
        engine.value(active)?.int("mode") & (1 << 6) != 0
    } else {
        false
    };
    let objects = if pose {
        targets.active(engine).into_iter().collect()
    } else {
        targets.selected(engine)?
    };
    Ok(if engine.native_anim_keying_set(&objects, pose, kind, false)? {
        "FINISHED"
    } else {
        "CANCELLED"
    })
}

const SPACE_SEQUENCE: i64 = 8;

/// In the Sequencer the selected strips are keyed, on their transform channels.
fn insert_strip_keys(engine: &mut NativeEngine, scene: Handle) -> Rna<&'static str> {
    let Some(editor) = engine.ptr(scene, "sequence_editor")? else { return Ok("CANCELLED"); };
    let mut strips = engine.collection_items(editor, "strips")?;
    strips.retain(|&strip| engine.value(strip).is_ok_and(|v| v.int("flag") & 1 != 0));
    if strips.is_empty() { return Ok("CANCELLED"); }
    let raw = engine.value(scene)?;
    let frame = f64::from(raw.int("r.cfra") as f32 + raw.float("r.subframe"));
    for strip in strips {
        for path in ["transform.offset_x", "transform.offset_y", "transform.rotation", "transform.scale_x", "transform.scale_y"] {
            engine.keyframe_insert(strip, path, -1, Some(frame))?;
        }
    }
    Ok("FINISHED")
}

fn tweak_poll<const ON: bool>(engine: &NativeEngine, targets: &Targets, mode: &str) -> bool {
    super::animation_editor::nla_area(engine, targets, mode)
        && targets.scene(engine).and_then(|scene| engine.value(scene)).is_ok_and(|scene| (scene.int("flag") & 4 != 0) == ON)
}

fn tweak_enter(
    engine: &mut NativeEngine,
    kwargs: &Map<String, Value>,
    targets: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let isolate = bool_arg(kwargs, "isolate_action", false)?;
    let upper = bool_arg(kwargs, "use_upper_stack_evaluation", false)?;
    let scene = targets.scene(engine)?;
    let data = super::animation_editor::nla_data(engine, targets)?;
    if data.is_empty() { return Err(ShimError::value("No AnimData blocks to enter tweak mode for")); }
    engine.transaction(|e| {
        let mut entered = false;
        for (_, adt) in data {
            let raw = e.value(adt)?;
            let track = raw.list("nla_tracks").find(|t| t.int("flag") & 1 != 0).or_else(|| {
                raw.list("nla_tracks").filter(|t| t.int("flag") & 2 != 0).last()
            });
            if track.is_none_or(|t| !t.list("strips").any(|s| s.ptr("act") != 0 && s.int("type") == 0 && s.int("flag") & 3 != 0)) {
                continue;
            }
            e.nla_tweak(adt, true, upper)?;
            if isolate { e.editor_nla_tweak_solo(adt, true)?; }
            entered = true;
        }
        if !entered { return Err(ShimError::value("No active strip(s) to enter tweak mode on")); }
        e.editor_animation_set_bits(scene, "flag", 4, true)?;
        Ok("FINISHED")
    })
}

fn tweak_exit(
    engine: &mut NativeEngine,
    kwargs: &Map<String, Value>,
    targets: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let isolate = bool_arg(kwargs, "isolate_action", false)?;
    let scene = targets.scene(engine)?;
    let data = super::animation_editor::nla_data(engine, targets)?;
    if data.is_empty() { return Err(ShimError::value("No AnimData blocks in tweak mode to exit from")); }
    engine.transaction(|e| {
        for (_, adt) in data {
            if e.value(adt)?.int("flag") & 4 == 0 { continue; }
            if isolate { e.editor_nla_tweak_solo(adt, false)?; }
            e.nla_tweak(adt, false, false)?;
        }
        e.editor_animation_set_bits(scene, "flag", 4, false)?;
        Ok("FINISHED")
    })
}

fn armature_add(
    engine: &mut NativeEngine,
    kwargs: &Map<String, Value>,
    targets: &Targets,
    _warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let mut placement = super::object_author::placement(engine, kwargs, targets)?;
    placement.scale = None;
    let radius = number(kwargs, "radius", 1., 0., SIZE_MAX)?;
    let arm = engine.create(Kind::Armature, "Armature")?;
    let collection = engine.bone_collection_new(arm, "Bones", None)?;
    engine.set_active_bone_collection(arm, Some(collection))?;
    let bone = engine.create_bone(arm, "Bone", [0.; 3], [0., 0., radius], None)?;
    engine.bone_collection_assign(collection, bone, true)?;
    engine.set_armature_bone_focus(arm, Some(bone))?;
    let ob = add_object(engine, "Armature", Some(arm), &placement)?;
    engine.set_bool(ob, "use_simulation_cache", true)?;
    engine.set_f64(ob, "shadow_terminator_geometry_offset", 0.1)?;
    let _ = engine.ensure_object_pose(ob)?;
    Ok("FINISHED")
}

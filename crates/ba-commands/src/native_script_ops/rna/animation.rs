//! Animation, constraints and armature RNA extensions.

use super::*;

pub(super) const PLAIN: &[(&str, Plain)] = &[
    ("drvexpr", driver_expression),
    ("kf", keyframe_insert),
    ("kfd", keyframe_delete),
    ("drvadd", driver_add),
    ("drvrem", driver_remove),
    ("frame", frame_set),
    ("adtmake", anim_data_create),
    ("actfc", action_fcurve_ensure),
    ("fckplen", fcurve_kp_len),
    ("fckpadd", fcurve_kp_add),
    ("fckpget", fcurve_kp_get),
    ("fckpset", fcurve_kp_set),
    ("fcupd", fcurve_update_fn),
    ("fceval", fcurve_evaluate),
    ("fcpoint", fcurve_point),
    ("fcpointedit", fcurve_point_edit),
    ("fcbake", fcurve_bake),
    ("fcconvert", fcurve_convert),
    ("fmenv", fmodifier_envelope),
    ("actbag", action_channelbag),
    ("actbind", action_binding),
    ("bonecollparent", bone_collection_parent),
    ("bonecollactive", bone_collection_active),
    ("bonecollsolo", bone_collections_solo),
    ("armboneactive", armature_active_bone),
    ("bonecollassign", bone_collection_assign),
    ("drvtype", driver_type),
    ("drvvalid", driver_is_valid),
    ("drvsimple", driver_is_simple),
    ("drvself", driver_use_self),
    ("drvvars", driver_variables),
    ("drvvarnew", driver_variable_new),
    ("drvvarrem", driver_variable_remove),
    ("drvvarname", driver_variable_name),
    ("drvvartype", driver_variable_type),
    ("drvtgtlen", driver_target_len),
    ("drvtgtid", driver_target_id),
    ("drvtgtpath", driver_target_path),
    ("drvtgtbone", driver_target_bone),
    ("drvtgtprop", driver_target_prop),
    ("ebget", edit_bone_get),
    ("ebset", edit_bone_set),
    ("skadd", shape_key_add_fn),
    ("skrem", shape_key_remove_fn),
    ("skclear", shape_key_clear_fn),
    ("sklen", shape_key_len_fn),
    ("skget", shape_key_get_fn),
    ("skset", shape_key_set_fn),
    ("constraintmove", constraint_move),
];
pub(super) const DIRECT: &[(&str, Direct)] = &[
    ("fckpforeach", fcurve_kp_foreach),
    ("skforeach", shape_key_foreach),
];

pub(super) fn create(
    run: &mut Run<'_>,
    owner: &Handle,
    key: &str,
    args: &[HostValue],
) -> Rna<Option<Handle>> {
    let ty = run.engine.value(*owner)?.ty().to_owned();
    let handle = match (ty.as_str(), key) {
        (_, "constraints") => {
            let kind = text(args, 1)?;
            let name = match args.get(2) {
                None | Some(HostValue::Undefined | HostValue::Null) => String::new(),
                _ => text(args, 2)?,
            };
            let name = if name.is_empty() {
                constraint_display_name(&kind).map_or_else(|| kind.clone(), str::to_owned)
            } else {
                name
            };
            run.engine.create_constraint(*owner, &kind, &name)?
        }
        ("bConstraint", "targets") => run.engine.create_constraint_target(*owner)?,
        ("bArmature", "edit_bones") => run.engine.create_edit_bone(*owner, &text_ref(args, 1)?)?,
        ("FCurve" | "NlaStrip", "modifiers") => {
            let kind = text(args, 1)?;
            let checkpoint = action_edit_checkpoint(run, *owner);
            let modifier = run.engine.fmodifier_new(*owner, &kind)?;
            note_action_edit(run, *owner, checkpoint, false);
            modifier
        }
        ("bAction", "slots") => {
            run.engine
                .action_slot_new(*owner, &text(args, 1)?, &text(args, 2)?)?
        }
        ("bAction", "layers") => run.engine.action_layer_new(*owner, &text(args, 1)?)?,
        ("bAction", "pose_markers") => {
            let name = args
                .get(1)
                .and_then(|v| v.get("name"))
                .and_then(HostValue::as_str)
                .map(str::to_owned)
                .map_or_else(|| text(args, 1), Ok)?;
            run.engine.timeline_marker_new(*owner, &name, 1)?
        }
        ("ActionChannelBag", "groups") => {
            let name = args
                .get(1)
                .and_then(|v| v.get("name"))
                .and_then(HostValue::as_str)
                .map(str::to_owned)
                .map_or_else(|| text(args, 1), Ok)?;
            run.engine.api_action_group_new(*owner, &name)?
        }
        ("ActionLayer", "strips") => run.engine.action_strip_new(*owner, &text(args, 1)?)?,
        ("ActionStrip", "channelbags") => {
            let slot = record_of(run, args.get(1))?;
            if run.engine.action_channelbag(*owner, slot, false)?.is_some() {
                return Err(ShimError::value(
                    "A channelbag for this slot already exists",
                ));
            }
            run.engine
                .action_channelbag(*owner, slot, true)?
                .ok_or_else(|| ShimError::missing("action channelbag"))?
        }
        ("ActionChannelBag", "fcurves") => {
            run.engine
                .action_channelbag_fcurve_new(
                    *owner,
                    &text(args, 1)?,
                    int_arg(args, 2)?.max(0),
                    optional_text(args, 3).as_deref(),
                )?
        }
        ("AnimData", "drivers") => {
            let id = run.engine.animation_data_owner(*owner)?;
            let index = int_arg(args, 2)?;
            if index < 0 {
                return Err(ShimError::value(
                    "AnimDataDrivers.new: index must be nonnegative",
                ));
            }
            run.engine
                .driver_add(id, &text(args, 1)?, index)?
                .into_iter()
                .next()
                .ok_or_else(|| ShimError::invalid("no driver was created"))?
        }
        ("AnimData", "nla_tracks") => {
            let previous = optional_record(run, args.get(1))?;
            run.engine.nla_track_new(*owner, previous)?
        }
        ("NlaTrack", "strips") => {
            let action = record_of(run, args.get(3))?;
            run.engine
                .nla_strip_new(*owner, &text(args, 1)?, int_arg(args, 2)?, action)?
        }
        ("NlaStrip", "fcurves") => run
            .engine
            .nla_control_curve(*owner, &text(args, 1)?, false)?,
        ("bArmature", "collections") => {
            let parent = optional_record(run, args.get(2))?;
            run.engine
                .bone_collection_new(*owner, &text(args, 1)?, parent)?
        }
        _ => return Ok(None),
    };
    Ok(Some(handle))
}

pub(super) fn remove(run: &mut Run<'_>, owner: Handle, key: &str, item: Handle) -> Rna<bool> {
    let ty = run.engine.value(owner)?.ty().to_owned();
    match (ty.as_str(), key) {
        (_, "constraints") => run.engine.remove_constraint(owner, item)?,
        ("bConstraint", "targets") => run.engine.remove_constraint_target(owner, item)?,
        ("bArmature", "edit_bones") => run.engine.transaction(|engine| {
            engine.remove_bone(owner, item)?;
            engine.sync_armature_poses(owner)
        })?,
        ("FCurve" | "NlaStrip", "modifiers") => {
            let checkpoint = action_edit_checkpoint(run, owner);
            run.engine.fmodifier_remove(owner, item)?;
            note_action_edit(run, owner, checkpoint, true);
        }
        ("AnimData", "nla_tracks") => run.engine.nla_track_remove(owner, item)?,
        ("NlaTrack", "strips") => run.engine.nla_strip_remove(owner, item)?,
        ("NlaStrip", "fcurves") => run.engine.nla_control_remove(owner, item)?,
        ("ActionChannelBag", "fcurves") => {
            run.engine.action_channelbag_fcurve_remove(owner, item)?
        }
        ("bAction", "slots") => run.engine.action_slot_remove(owner, item)?,
        ("bAction", "layers") => run.engine.action_layer_remove(owner, item)?,
        ("bAction", "pose_markers") => run.engine.timeline_marker_remove(owner, item)?,
        ("ActionChannelBag", "groups") => run.engine.api_action_group_remove(owner, item)?,
        ("ActionLayer", "strips") => run.engine.action_strip_remove(owner, item)?,
        ("ActionStrip", "channelbags") => run.engine.action_channelbag_remove(owner, item)?,
        ("bArmature", "collections") => run.engine.bone_collection_remove(owner, item)?,
        _ => return Ok(false),
    }
    Ok(true)
}

fn optional_record(run: &Run<'_>, value: Option<&HostValue>) -> Rna<Option<Handle>> {
    match reference_of(run, value)? {
        Some(RnaRef::Record(handle)) => Ok(Some(handle)),
        Some(_) => Err(ShimError::value("expected an RNA record")),
        None => Ok(None),
    }
}

fn boolean(args: &[HostValue], position: usize) -> Rna<bool> {
    match args.get(position) {
        Some(HostValue::Bool(value)) => Ok(*value),
        _ => Err(ShimError::value("expected a boolean")),
    }
}

fn int_arg(args: &[HostValue], position: usize) -> Rna<i32> {
    let n = number(args, position)?;
    if n.fract() != 0.0 || n < i32::MIN as f64 || n > i32::MAX as f64 {
        return Err(ShimError::range("expected an integer"));
    }
    Ok(n as i32)
}

fn point_index(args: &[HostValue], position: usize) -> Rna<usize> {
    usize::try_from(int_arg(args, position)?).map_err(|_| ShimError::range("keyframe index"))
}

fn fcurve_evaluate(args: Vec<HostValue>) -> Host {
    step("FCurve.evaluate", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        let value = run
            .engine
            .fcurve_evaluate(curve, number(&args, 1)? as f32)?;
        Ok(HostValue::Number(f64::from(value)))
    })
}

fn fcurve_point(args: Vec<HostValue>) -> Host {
    step("Keyframe", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        let index = point_index(&args, 1)?;
        let property = text(&args, 2)?;
        if let Some(value) = args.get(3) {
            run.engine
                .fcurve_point_set(curve, index, &property, &to_json(value)?)?;
            run.touched = true;
            Ok(HostValue::Undefined)
        } else {
            Ok(HostValue::from_json(
                &run.engine.fcurve_point_get(curve, index, &property)?,
            ))
        }
    })
}

fn fcurve_point_edit(args: Vec<HostValue>) -> Host {
    step("keyframe_points", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        let insert = boolean(&args, 1)?;
        run.touched = true;
        let checkpoint = action_edit_checkpoint(run, curve);
        if insert {
            let index = run.engine.fcurve_insert_key(
                curve,
                number(&args, 2)? as f32,
                number(&args, 3)? as f32,
            )?;
            note_action_edit(run, curve, checkpoint, true);
            Ok(HostValue::Number(index as f64))
        } else {
            run.engine
                .fcurve_remove_key(curve, point_index(&args, 2)?)?;
            note_action_edit(run, curve, checkpoint, true);
            Ok(HostValue::Undefined)
        }
    })
}

fn fcurve_bake(args: Vec<HostValue>) -> Host {
    step("FCurve.bake", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        run.engine.fcurve_bake(
            curve,
            int_arg(&args, 1)?,
            int_arg(&args, 2)?,
            number(&args, 3)? as f32,
            &text(&args, 4)?,
        )?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn fcurve_convert(args: Vec<HostValue>) -> Host {
    step("FCurve.convert", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        run.engine.fcurve_convert(
            curve,
            int_arg(&args, 1)?,
            int_arg(&args, 2)?,
            boolean(&args, 3)?,
        )?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn fmodifier_envelope(args: Vec<HostValue>) -> Host {
    step("FModifierEnvelope.control_points", |run| {
        let modifier = run.refs.record(number(&args, 0)?)?;
        let op = text(&args, 1)?;
        let index = point_index(&args, 2)?;
        let field = text(&args, 3)?;
        let x = (args.len() > 4)
            .then(|| number(&args, 4).map(|x| x as f32))
            .transpose()?;
        let result = run
            .engine
            .fmodifier_envelope_point(modifier, &op, index, &field, x)?;
        if op != "get" && op != "len" {
            run.touched = true;
        }
        Ok(HostValue::from_json(&result))
    })
}

fn action_channelbag(args: Vec<HostValue>) -> Host {
    step("ActionStrip.channelbag", |run| {
        let strip = run.refs.record(number(&args, 0)?)?;
        let slot = record_of(run, args.get(1))?;
        let ensure = boolean(&args, 2)?;
        let bag = run.engine.action_channelbag(strip, slot, ensure)?;
        run.touched |= ensure;
        Ok(bag.map_or(HostValue::Null, |b| wrap_record(run, b)))
    })
}

fn action_binding(args: Vec<HostValue>) -> Host {
    step("action_slot", |run| {
        let parent = run.refs.record(number(&args, 0)?)?;
        let slot = boolean(&args, 1)?;
        if args.len() > 2 {
            let target = optional_record(run, args.get(2))?;
            run.engine.action_binding_set(parent, target, slot)?;
            run.touched = true;
            Ok(HostValue::Undefined)
        } else {
            Ok(run
                .engine
                .action_binding_get(parent, slot)?
                .map_or(HostValue::Null, |h| wrap_record(run, h)))
        }
    })
}

fn armature_active_bone(args: Vec<HostValue>) -> Host {
    step("Armature.bones.active", |run| {
        let RnaRef::Children(armature, _) = run.refs.get(number(&args, 0)?)? else {
            return Err(ShimError::rna_type(
                "Armature.bones.active expects a bone collection",
            ));
        };
        if args.len() > 1 {
            let bone = optional_record(run, args.get(1))?;
            run.engine.armature_set_active_bone(armature, bone)?;
            run.touched = true;
            Ok(HostValue::Undefined)
        } else {
            Ok(run
                .engine
                .armature_active_bone(armature)?
                .map_or(HostValue::Null, |bone| wrap_record(run, bone)))
        }
    })
}

fn bone_collection_parent(args: Vec<HostValue>) -> Host {
    step("BoneCollection.parent", |run| {
        let collection = run.refs.record(number(&args, 0)?)?;
        if args.len() > 1 {
            let parent = optional_record(run, args.get(1))?;
            run.engine.bone_collection_set_parent(collection, parent)?;
            run.touched = true;
            Ok(HostValue::Undefined)
        } else {
            Ok(run
                .engine
                .bone_collection_parent(collection)?
                .map_or(HostValue::Null, |h| wrap_record(run, h)))
        }
    })
}

fn bone_collection_active(args: Vec<HostValue>) -> Host {
    step("BoneCollections.active", |run| {
        let RnaRef::Children(armature, key) = run.refs.get(number(&args, 0)?)? else {
            return Err(ShimError::rna_type("expected armature bone collections"));
        };
        if key != "collections" || run.engine.kind(armature)? != Kind::Armature {
            return Err(ShimError::rna_type("expected armature bone collections"));
        }
        let index = boolean(&args, 1)?;
        if args.len() > 2 {
            let collection = if index {
                let value = number(&args, 2)?;
                if !value.is_finite() || value.fract() != 0.0 {
                    return Err(ShimError::value("active_index expects an integer"));
                }
                let all = run.engine.bone_collection_items(armature, "collections_all")?;
                usize::try_from(value as i64).ok().and_then(|i| all.get(i).copied())
            } else {
                optional_record(run, args.get(2))?
            };
            run.engine.set_active_bone_collection(armature, collection)?;
            run.touched = true;
            Ok(HostValue::Undefined)
        } else {
            let active = run.engine.active_bone_collection(armature)?;
            if index {
                let all = run.engine.bone_collection_items(armature, "collections_all")?;
                Ok(HostValue::Number(active.and_then(|active| all.iter().position(|&h| h == active))
                    .map_or(-1.0, |i| i as f64)))
            } else {
                Ok(active.map_or(HostValue::Null, |h| wrap_record(run, h)))
            }
        }
    })
}

fn bone_collection_assign(args: Vec<HostValue>) -> Host {
    step("BoneCollection.assign", |run| {
        let collection = run.refs.record(number(&args, 0)?)?;
        let bone = record_of(run, args.get(1))?;
        let changed = run
            .engine
            .bone_collection_assign(collection, bone, boolean(&args, 2)?)?;
        run.touched |= changed;
        Ok(HostValue::Bool(changed))
    })
}

pub(super) fn clear(run: &mut Run<'_>, owner: Handle, key: &str) -> Rna<bool> {
    match key {
        "constraints" => {
            for item in run.engine.constraints(owner)?.into_iter().rev() {
                run.engine.remove_constraint(owner, item)?;
            }
        }
        "targets" if run.engine.value(owner)?.ty() == "bConstraint" => {
            for item in run.engine.collection_items(owner, key)?.into_iter().rev() {
                run.engine.remove_constraint_target(owner, item)?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn constraint_move(args: Vec<HostValue>) -> Host {
    step("constraints.move", |run| {
        let RnaRef::Children(owner, key) = run.refs.get(number(&args, 0)?)? else {
            return Err(ShimError::invalid("expected a constraint collection"));
        };
        if key != "constraints" {
            return Err(ShimError::invalid("expected a constraint collection"));
        }
        let index = |arg| {
            let i = number(&args, arg)?;
            if i.fract() != 0. || !(0. ..=i32::MAX as f64).contains(&i) {
                return Err(ShimError::range(
                    "constraint index must be a non-negative integer",
                ));
            }
            Ok(i as usize)
        };
        run.engine.move_constraint(owner, index(1)?, index(2)?)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

pub(super) fn item_named(
    run: &Run<'_>,
    owner: Handle,
    key: &str,
    name: &str,
) -> Rna<Option<Handle>> {
    for item in run.engine.collection_items(owner, key)? {
        if run.engine.get_json(item, "name")?.as_str() == Some(name) {
            return Ok(Some(item));
        }
    }
    Ok(None)
}

/// A driver's expression by its F-curve: read, or written when a second argument is given.
/// Null for a curve that is not a driver's.
fn driver_expression(args: Vec<HostValue>) -> Host {
    step("driver", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        match args.get(1) {
            None | Some(HostValue::Undefined) => Ok(match run.engine.ptr(curve, "driver")? {
                Some(driver) => HostValue::from(run.engine.value(driver)?.string("expression")),
                None => HostValue::Null,
            }),
            Some(_) => {
                run.engine
                    .driver_store_expression(curve, &text(&args, 1)?)?;
                run.touched = true;
                Ok(HostValue::Undefined)
            }
        }
    })
}

fn bone_collections_solo(args: Vec<HostValue>) -> Host {
    step("BoneCollections.is_solo_active", |run| {
        let RnaRef::Children(arm, key) = run.refs.get(number(&args, 0)?)? else {
            return Err(ShimError::invalid("expected a bone collection list"));
        };
        if key != "collections" {
            return Err(ShimError::invalid("expected the armature's root collections"));
        }
        // ARM_BCOLLECTION_SOLO_ACTIVE is maintained when a collection's solo flag is set.
        Ok(HostValue::Bool(run.engine.value(arm)?.int("flag") & 64 != 0))
    })
}

fn keyframe_insert(args: Vec<HostValue>) -> Host {
    step("keyframe_insert", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let path = text(&args, 1)?;
        let index = number(&args, 2)? as i32;
        let frame = frame_of(args.get(3))?;
        run.touched = true;
        let mut sample_held = false;
        if let Some((h, p, i)) = run.engine.pending_keyframe_target() {
            if h != handle || p != path || i != index || !run.keyframe_value_is_held(h, p, i) {
                run.flush_keyframes()?;
            } else {
                sample_held = run.pending_actions.is_empty() && run.engine.pending_keyframes_cover_sample();
            }
        }
        if !sample_held {
            settle(run, handle, &path)?;
        }
        let mut overwritten = None;
        run.clobbered.retain(|(h, p, component), written| {
            if *h != handle || *p != path || (index >= 0 && *component != index) {
                return true;
            }
            if overwritten.is_none_or(|(previous, _)| *component < previous) {
                overwritten = Some((*component, *written));
            }
            false
        });
        let values = overwritten.and_then(|(component, written)| {
            let value = run.engine.get_json(handle, &path).ok()?;
            let keyed = if component >= 0 {
                value.as_array()?.get(component as usize)?.as_f64()?
            } else {
                value.as_f64()?
            };
            Some((written, keyed))
        });
        let inserted = run.engine.append_keyframe_buffered(handle, &path, index, frame)?;
        if inserted && let Some((set_v, k_v)) = values
            && (set_v - k_v).abs() > 1e-6
        {
            let target_frame = frame.unwrap_or_else(|| f64::from(run.engine.frame()));
            let owner = run.engine.value(handle).ok().and_then(|v| {
                if v.field("id.name").is_some() {
                    Some((type_name(v.ty()), v.id_name().to_owned()))
                } else {
                    v.get(handle.owner())
                        .filter(|o| o.field("id.name").is_some())
                        .map(|o| (type_name(o.ty()), o.id_name().to_owned()))
                }
            });
            let id_label = match owner {
                Some((ty, nm)) => format!("{ty} '{nm}'"),
                None => "ID".to_owned(),
            };
            run.clobber_events
                .push((id_label, path, index, target_frame, set_v, k_v));
        }
        Ok(HostValue::Bool(inserted))
    })
}

fn keyframe_delete(args: Vec<HostValue>) -> Host {
    step("keyframe_delete", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let path = text(&args, 1)?;
        let index = number(&args, 2)? as i32;
        run.touched = true;
        Ok(HostValue::Bool(run.engine.keyframe_delete(
            handle,
            &path,
            index,
            frame_of(args.get(3))?,
        )?))
    })
}

fn driver_add(args: Vec<HostValue>) -> Host {
    step("driver_add", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        run.touched = true;
        let key = text(&args, 1)?;
        let curves = run.engine.driver_add(handle, &key, number(&args, 2)? as i32)?;
        run.driven_writes.insert((handle, key));
        Ok(HostValue::array(
            curves.into_iter().map(|curve| wrap_record(run, curve)),
        ))
    })
}

fn driver_remove(args: Vec<HostValue>) -> Host {
    step("driver_remove", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        run.touched = true;
        Ok(HostValue::Bool(run.engine.driver_remove(
            handle,
            &text(&args, 1)?,
            number(&args, 2)? as i32,
        )?))
    })
}

fn frame_set(args: Vec<HostValue>) -> Host {
    step("frame_set", |run| {
        let frame = number(&args, 0)?;
        if !frame.is_finite() || frame.fract() != 0. || frame.abs() > f64::from(i32::MAX) {
            return Err(ShimError::value(
                "frame_set(frame): frame is a whole number",
            ));
        }
        let subframe = match args.get(1) {
            Some(HostValue::Number(n)) => *n as f32,
            _ => 0.,
        };
        run.touched = true;
        let previous=run.engine.frame();
        run.engine.frame_set_subframe(frame as i32, subframe)?;
        super::super::ops::replay_at_frame(run,previous);
        // A new frame consumes pending animation tags, but does not recopy
        // an Action whose authored edits did not tag it.
        run.pending_actions.retain(|_, (_, tagged)| !*tagged);
        run.engine.append_driver_warnings(&mut run.warnings);
        // The frame's evaluation writes every animated property over what was written.
        capture_clobbered_on_eval(run, None);
        Ok(HostValue::Undefined)
    })
}

fn anim_data_create(args: Vec<HostValue>) -> Host {
    step("animation_data_create", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        run.touched = true;
        let adt = run.engine.animation_data_create(handle)?;
        Ok(wrap_record(run, adt))
    })
}

fn action_fcurve_ensure(args: Vec<HostValue>) -> Host {
    step("fcurve_ensure_for_datablock", |run| {
        let action = run.refs.record(number(&args, 0)?)?;
        let datablock = run.refs.record(number(&args, 1)?)?;
        let path = text(&args, 2)?;
        let index = number(&args, 3)? as i32;
        run.touched = true;
        let fc = run
            .engine
            .action_fcurve_ensure_for_datablock(action, datablock, &path, index)?;
        Ok(wrap_record(run, fc))
    })
}

fn fcurve_kp_len(args: Vec<HostValue>) -> Host {
    step("keyframe_points", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        Ok(HostValue::Number(
            run.engine.fcurve_keyframe_count(curve)? as f64
        ))
    })
}

fn fcurve_kp_add(args: Vec<HostValue>) -> Host {
    step("keyframe_points", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        let count = number(&args, 1)?;
        if !count.is_finite() || count.fract() != 0. || count < 0. {
            return Err(ShimError::value(
                "keyframe_points.add(count): count is a non-negative integer",
            ));
        }
        run.touched = true;
        let checkpoint = (count != 0.)
            .then(|| action_edit_checkpoint(run, curve))
            .flatten();
        run.engine
            .fcurve_keyframe_points_add(curve, count as usize)?;
        if count != 0. {
            note_action_edit(run, curve, checkpoint, true);
        }
        Ok(HostValue::Undefined)
    })
}

fn fcurve_kp_get(args: Vec<HostValue>) -> Host {
    step("keyframe_points", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        let idx = number(&args, 1)?;
        if !idx.is_finite() || idx.fract() != 0. || idx < 0. {
            return Err(ShimError::range("keyframe index out of range"));
        }
        let i = idx as usize;
        let co = run.engine.fcurve_keyframe_points_get_co(curve)?;
        if i * 2 + 2 > co.len() {
            return Err(ShimError::range("keyframe index out of range"));
        }
        Ok(HostValue::from_json(&json!([co[i * 2], co[i * 2 + 1]])))
    })
}

fn fcurve_kp_set(args: Vec<HostValue>) -> Host {
    step("keyframe_points", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        let idx = number(&args, 1)?;
        if !idx.is_finite() || idx.fract() != 0. || idx < 0. {
            return Err(ShimError::range("keyframe index out of range"));
        }
        let i = idx as usize;
        let val = to_json(
            args.get(2)
                .ok_or_else(|| ShimError::value("expected 2 numbers"))?,
        )?;
        let arr = val
            .as_array()
            .filter(|a| a.len() == 2)
            .ok_or_else(|| ShimError::value("expected [frame, value]"))?;
        let f = arr[0]
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| ShimError::value("non-finite frame"))? as f32;
        let v = arr[1]
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| ShimError::value("non-finite value"))? as f32;
        let mut co = run.engine.fcurve_keyframe_points_get_co(curve)?;
        if i * 2 + 2 > co.len() {
            return Err(ShimError::range("keyframe index out of range"));
        }
        co[i * 2] = f;
        co[i * 2 + 1] = v;
        run.touched = true;
        run.engine.fcurve_keyframe_points_set_co(curve, &co)?;
        Ok(HostValue::Undefined)
    })
}

fn fcurve_update_fn(args: Vec<HostValue>) -> Host {
    step("FCurve", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        run.touched = true;
        let checkpoint = action_edit_checkpoint(run, curve);
        run.engine.fcurve_update(curve)?;
        note_action_edit(run, curve, checkpoint, true);
        Ok(HostValue::Undefined)
    })
}

fn driver_type(args: Vec<HostValue>) -> Host {
    step("driver", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        match args.get(1) {
            None | Some(HostValue::Undefined) => {
                Ok(HostValue::from(run.engine.driver_type_name(curve)?))
            }
            Some(_) => {
                run.engine.driver_set_type_name(curve, &text(&args, 1)?)?;
                run.touched = true;
                Ok(HostValue::Undefined)
            }
        }
    })
}

fn driver_use_self(args: Vec<HostValue>) -> Host {
    step("driver", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        if let Some(HostValue::Bool(enabled)) = args.get(1) {
            run.engine.driver_set_use_self(curve, *enabled)?;
            run.touched = true;
            Ok(HostValue::Undefined)
        } else {
            Ok(HostValue::Bool(run.engine.driver_use_self(curve)?))
        }
    })
}

fn driver_is_simple(args: Vec<HostValue>) -> Host {
    step("driver", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        Ok(HostValue::Bool(run.engine.driver_is_simple(curve)?))
    })
}
fn driver_is_valid(args: Vec<HostValue>) -> Host {
    step("driver", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        if let Some(HostValue::Bool(value)) = args.get(1) {
            run.engine.driver_set_valid(curve, *value)?;
            return Ok(HostValue::Null);
        }
        Ok(HostValue::Bool(run.engine.driver_is_valid(curve)?))
    })
}

fn driver_variables(args: Vec<HostValue>) -> Host {
    step("driver", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        let vars = run.engine.driver_variables(curve)?;
        Ok(HostValue::array(
            vars.into_iter().map(|v| wrap_record(run, v)),
        ))
    })
}

fn driver_variable_new(args: Vec<HostValue>) -> Host {
    step("driver", |run| {
        let curve = run.refs.record(number(&args, 0)?)?;
        run.touched = true;
        let var = run.engine.driver_variable_new(curve)?;
        Ok(wrap_record(run, var))
    })
}

fn driver_variable_remove(args: Vec<HostValue>) -> Host {
    step("driver", |run| {
        let var = run.refs.record(number(&args, 0)?)?;
        run.touched = true;
        run.engine.driver_variable_remove(var)?;
        Ok(HostValue::Undefined)
    })
}

fn driver_variable_name(args: Vec<HostValue>) -> Host {
    step("DriverVariable", |run| {
        let var = run.refs.record(number(&args, 0)?)?;
        match args.get(1) {
            None | Some(HostValue::Undefined) => {
                Ok(HostValue::from(run.engine.value(var)?.string("name")))
            }
            Some(_) => {
                run.engine.driver_set_variable_name(var, &text(&args, 1)?)?;
                run.touched = true;
                Ok(HostValue::Undefined)
            }
        }
    })
}

fn driver_variable_type(args: Vec<HostValue>) -> Host {
    step("DriverVariable", |run| {
        let var = run.refs.record(number(&args, 0)?)?;
        match args.get(1) {
            None | Some(HostValue::Undefined) => {
                Ok(HostValue::from(run.engine.driver_variable_type_name(var)?))
            }
            Some(_) => {
                run.engine
                    .driver_set_variable_type_name(var, &text(&args, 1)?)?;
                run.touched = true;
                Ok(HostValue::Undefined)
            }
        }
    })
}

fn driver_target_len(args: Vec<HostValue>) -> Host {
    step("DriverVariable", |run| {
        let var = run.refs.record(number(&args, 0)?)?;
        Ok(HostValue::Number(
            run.engine.driver_target_count(var)? as f64
        ))
    })
}

fn driver_target_id(args: Vec<HostValue>) -> Host {
    step("DriverTarget", |run| {
        let var = run.refs.record(number(&args, 0)?)?;
        let idx = number(&args, 1)? as usize;
        if args.len() <= 2 || matches!(args.get(2), Some(HostValue::Undefined)) {
            return Ok(match run.engine.driver_target_id(var, idx)? {
                Some(id) => wrap_record(run, id),
                None => HostValue::Number(-1.0),
            });
        }
        let target = match args.get(2) {
            Some(HostValue::Null) => None,
            Some(HostValue::Number(id)) => Some(run.refs.record(*id)?),
            other => Some(record_of(run, other)?),
        };
        run.engine.driver_set_target_id(var, idx, target)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn driver_target_path(args: Vec<HostValue>) -> Host {
    step("DriverTarget", |run| {
        let var = run.refs.record(number(&args, 0)?)?;
        let idx = number(&args, 1)? as usize;
        match args.get(2) {
            None | Some(HostValue::Undefined) => {
                Ok(HostValue::from(run.engine.driver_target_path(var, idx)?))
            }
            Some(_) => {
                run.engine
                    .driver_set_target_path(var, idx, &text(&args, 2)?)?;
                run.touched = true;
                Ok(HostValue::Undefined)
            }
        }
    })
}

fn driver_target_bone(args: Vec<HostValue>) -> Host {
    step("DriverTarget", |run| {
        let var = run.refs.record(number(&args, 0)?)?;
        let idx = number(&args, 1)? as usize;
        match args.get(2) {
            None | Some(HostValue::Undefined) => {
                Ok(HostValue::from(run.engine.driver_target_bone(var, idx)?))
            }
            Some(_) => {
                run.engine
                    .driver_set_target_bone(var, idx, &text(&args, 2)?)?;
                run.touched = true;
                Ok(HostValue::Undefined)
            }
        }
    })
}

fn driver_target_prop(args: Vec<HostValue>) -> Host {
    step("DriverTarget", |run| {
        let var = run.refs.record(number(&args, 0)?)?;
        let idx = number(&args, 1)? as usize;
        let prop = text(&args, 2)?;
        if matches!(prop.as_str(), "fallback_value" | "use_fallback_value" | "is_fallback_used") {
            let value = args.get(3)
                .filter(|v| !matches!(v, HostValue::Undefined))
                .map(to_json)
                .transpose()?;
            let result = run.engine.driver_target_fallback(var, idx, &prop, value.as_ref())?;
            run.touched |= value.is_some();
            return Ok(HostValue::from_json(&result));
        }
        match args.get(3) {
            None | Some(HostValue::Undefined) => {
                let val = match prop.as_str() {
                    "transform_type" => run.engine.driver_target_transform_type(var, idx)?,
                    "transform_space" => run.engine.driver_target_transform_space(var, idx)?,
                    "rotation_mode" => run.engine.driver_target_rotation_mode(var, idx)?,
                    "id_type" => run.engine.driver_target_id_type(var, idx)?,
                    "context_property" => run.engine.driver_target_context_property(var, idx)?,
                    _ => return Err(ShimError::invalid("unknown DriverTarget property")),
                };
                Ok(HostValue::from(val))
            }
            Some(_) => {
                let v = text(&args, 3)?;
                match prop.as_str() {
                    "transform_type" => {
                        run.engine.driver_set_target_transform_type(var, idx, &v)?
                    }
                    "transform_space" => {
                        run.engine.driver_set_target_transform_space(var, idx, &v)?
                    }
                    "rotation_mode" => run.engine.driver_set_target_rotation_mode(var, idx, &v)?,
                    "id_type" => run.engine.driver_set_target_id_type(var, idx, &v)?,
                    "context_property" => run
                        .engine
                        .driver_set_target_context_property(var, idx, &v)?,
                    _ => return Err(ShimError::invalid("unknown DriverTarget property")),
                }
                run.touched = true;
                Ok(HostValue::Undefined)
            }
        }
    })
}

pub(crate) fn constraint_display_name(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "CAMERA_SOLVER" => "Camera Solver", "FOLLOW_TRACK" => "Follow Track", "OBJECT_SOLVER" => "Object Solver",
        "COPY_LOCATION" => "Copy Location", "COPY_ROTATION" => "Copy Rotation", "COPY_SCALE" => "Copy Scale",
        "COPY_TRANSFORMS" => "Copy Transforms", "LIMIT_DISTANCE" => "Limit Distance", "LIMIT_LOCATION" => "Limit Location",
        "LIMIT_ROTATION" => "Limit Rotation", "LIMIT_SCALE" => "Limit Scale",
        "MAINTAIN_VOLUME" | "SAME_VOLUME" => "Maintain Volume", "TRANSFORM" => "Transformation",
        "TRANSFORM_CACHE" => "Transform Cache", "CLAMP_TO" => "Clamp To", "DAMPED_TRACK" => "Damped Track",
        "IK" => "IK", "LOCKED_TRACK" | "LOCK_TRACK" => "Locked Track", "SPLINE_IK" => "Spline IK",
        "STRETCH_TO" => "Stretch To", "TRACK_TO" => "Track To", "ACTION" => "Action", "ARMATURE" => "Armature",
        "CHILD_OF" => "Child Of", "FLOOR" | "MIN_MAX" => "Floor", "FOLLOW_PATH" => "Follow Path",
        "PIVOT" => "Pivot", "SHRINKWRAP" => "Shrinkwrap", "GEOMETRY_ATTRIBUTE" => "Geometry Attribute",
        _ => return None,
    })
}

fn edit_bone_get(args: Vec<HostValue>) -> Host {
    step("EditBone", |run| {
        let bone = run.refs.record(number(&args, 0)?)?;
        let key = text(&args, 1)?;
        let (head, tail, roll, length, use_connect, parent) = run.engine.edit_bone_info(bone)?;
        Ok(match key.as_str() {
            "head" => HostValue::from_json(&json!(head)),
            "tail" => HostValue::from_json(&json!(tail)),
            "roll" => HostValue::Number(f64::from(roll)),
            "length" => HostValue::Number(f64::from(length)),
            "use_connect" => HostValue::Bool(use_connect),
            "use_deform" => HostValue::Bool(run.engine.edit_bone_use_deform_get(bone)?),
            "parent" => match parent {
                Some(p) => wrap_record(run, p),
                None => HostValue::Number(-1.0),
            },
            _ => HostValue::Undefined,
        })
    })
}

fn edit_bone_set(args: Vec<HostValue>) -> Host {
    step("EditBone", |run| {
        let bone = run.refs.record(number(&args, 0)?)?;
        let key = text_ref(&args, 1)?;
        let parse_vec3 = |v: Option<&HostValue>| -> Rna<[f32; 3]> {
            let val = v.ok_or_else(|| ShimError::value("expected 3 numbers"))?;
            if let HostValue::Array(items) = val {
                let [x, y, z] = items.as_slice() else {
                    return Err(ShimError::value("expected 3 numbers"));
                };
                let mut out = [0.; 3];
                for (out, item) in out.iter_mut().zip([x, y, z]) {
                    let Some(HostValue::Number(value)) = item else {
                        return Err(ShimError::value("non-finite coordinate"));
                    };
                    if !value.is_finite() {
                        return Err(ShimError::value("non-finite number"));
                    }
                    *out = if *value == 0.0 { 0.0 } else { *value as f32 };
                }
                return Ok(out);
            }
            let j = to_json(val)?;
            let arr = j
                .as_array()
                .filter(|a| a.len() == 3)
                .ok_or_else(|| ShimError::value("expected 3 numbers"))?;
            let mut out = [0.0_f32; 3];
            for (i, item) in arr.iter().enumerate() {
                out[i] = item
                    .as_f64()
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| ShimError::value("non-finite coordinate"))?
                    as f32;
            }
            Ok(out)
        };
        let key = key.as_ref();
        run.touched = true;
        match key {
            "head" | "tail" | "roll" | "length" => {
                let (mut head, mut tail, mut roll, _, _, _) = run.engine.edit_bone_info(bone)?;
                match key {
                    "head" => head = parse_vec3(args.get(2))?,
                    "tail" => tail = parse_vec3(args.get(2))?,
                    "roll" => {
                        let r = number(&args, 2)?;
                        if !r.is_finite() {
                            return Err(ShimError::value("non-finite roll"));
                        }
                        roll = r as f32;
                    }
                    _ => {
                        let l = number(&args, 2)?;
                        if !l.is_finite() || l <= 0.0 {
                            return Err(ShimError::range("bone length must be positive"));
                        }
                        let d = [tail[0] - head[0], tail[1] - head[1], tail[2] - head[2]];
                        let cur = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                        let dir = if cur > 1e-8 {
                            [d[0] / cur, d[1] / cur, d[2] / cur]
                        } else {
                            [0.0, 1.0, 0.0]
                        };
                        tail = std::array::from_fn(|i| head[i] + dir[i] * l as f32);
                    }
                }
                run.engine.set_edit_bone_geometry(bone, head, tail, roll)?;
            }
            "use_connect" => {
                let on = match args.get(2) {
                    Some(HostValue::Bool(b)) => *b,
                    _ => return Err(ShimError::value("use_connect expects a boolean")),
                };
                run.engine.set_edit_bone_use_connect(bone, on)?;
            }
            "use_deform" => {
                let on = match args.get(2) {
                    Some(HostValue::Bool(b)) => *b,
                    _ => return Err(ShimError::value("use_deform expects a boolean")),
                };
                run.engine.edit_bone_use_deform_set(bone, on)?;
            }
            "parent" => {
                let parent = match args.get(2) {
                    None | Some(HostValue::Null | HostValue::Undefined) => None,
                    other => Some(record_of(run, other)?),
                };
                run.engine.set_edit_bone_parent(bone, parent)?;
            }
            other => return Err(ShimError::read_only(other)),
        }
        Ok(HostValue::Undefined)
    })
}

fn shape_key_add_fn(args: Vec<HostValue>) -> Host {
    step("Object", |run| {
        let object = run.refs.record(number(&args, 0)?)?;
        let name = optional_text(&args, 1).unwrap_or_else(|| "Key".to_owned());
        let from_mix = match args.get(2) {
            Some(HostValue::Bool(value)) => *value,
            _ => true,
        };
        run.touched = true;
        let kb = run.engine.shape_key_add(object, &name, from_mix)?;
        Ok(wrap_record(run, kb))
    })
}

fn shape_key_remove_fn(args: Vec<HostValue>) -> Host {
    step("Object", |run| {
        let object = run.refs.record(number(&args, 0)?)?;
        let kb = record_of(run, args.get(1))?;
        run.touched = true;
        run.engine.shape_key_remove(object, kb)?;
        Ok(HostValue::Undefined)
    })
}

fn shape_key_clear_fn(args: Vec<HostValue>) -> Host {
    step("Object", |run| {
        let object = run.refs.record(number(&args, 0)?)?;
        run.touched = true;
        run.engine.shape_key_clear(object)?;
        Ok(HostValue::Undefined)
    })
}

fn shape_key_len_fn(args: Vec<HostValue>) -> Host {
    step("ShapeKey", |run| {
        let kb = run.refs.record(number(&args, 0)?)?;
        Ok(HostValue::Number(
            run.engine.key_block_points(kb)?.len() as f64
        ))
    })
}

fn shape_key_get_fn(args: Vec<HostValue>) -> Host {
    step("ShapeKey", |run| {
        let kb = run.refs.record(number(&args, 0)?)?;
        let idx = number(&args, 1)? as usize;
        let pts = run.engine.key_block_points(kb)?;
        let pt = pts
            .get(idx)
            .ok_or_else(|| ShimError::range("ShapeKey index out of range"))?;
        Ok(HostValue::from_json(&json!(pt)))
    })
}

fn shape_key_set_fn(args: Vec<HostValue>) -> Host {
    step("ShapeKey", |run| {
        let kb = run.refs.record(number(&args, 0)?)?;
        let idx = number(&args, 1)? as usize;
        let val = to_json(
            args.get(2)
                .ok_or_else(|| ShimError::value("expected 3 numbers"))?,
        )?;
        let arr = val
            .as_array()
            .filter(|a| a.len() == 3)
            .ok_or_else(|| ShimError::value("expected [x, y, z]"))?;
        let co = [
            arr[0]
                .as_f64()
                .ok_or_else(|| ShimError::value("expected number"))? as f32,
            arr[1]
                .as_f64()
                .ok_or_else(|| ShimError::value("expected number"))? as f32,
            arr[2]
                .as_f64()
                .ok_or_else(|| ShimError::value("expected number"))? as f32,
        ];
        run.touched = true;
        run.engine.key_block_set_point(kb, idx, co)?;
        Ok(HostValue::Undefined)
    })
}

fn fcurve_kp_foreach<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let fail = |cx: &mut HostCtx<'a>, error: &ShimError| {
        let thrown = cx.error(&error.message);
        let code = cx.string(error.kind);
        let _ = cx.set(thrown, "code", code);
        thrown
    };
    let (Some(id), Some(attr), Some(kind)) = (
        args.get(0).as_f64(),
        cx.text(args.get(1)).map(|t| t.into_owned()),
        cx.text(args.get(4)).map(|t| t.into_owned()),
    ) else {
        return Err(cx.error("keyframe_points.foreach: invalid arguments"));
    };
    let write = args.get(3).as_bool() == Some(true);
    if kind != "Float32Array" {
        return Err(fail(
            cx,
            &ShimError::value("keyframe_points.foreach_get/set requires a Float32Array"),
        ));
    }
    let Some(bytes) = cx.bytes_mut(args.get(2)) else {
        return Err(fail(cx, &ShimError::value("expected a Float32Array")));
    };
    let outcome = with_run(|run| {
        if run.cancelled() {
            return Err(ShimError::invalid("script.run cancelled"));
        }
        let curve = run.refs.record(id)?;
        if write { run.touched = true; }
        run.engine.fcurve_foreach_key_points(curve, &attr, bytes, write)
    });
    match outcome {
        Some(Ok(())) => Ok(Val::undefined()),
        Some(Err(e)) => Err(fail(cx, &e)),
        None => Err(cx.error("keyframe_points: session not serving")),
    }
}

fn shape_key_foreach<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let fail = |cx: &mut HostCtx<'a>, error: &ShimError| {
        let thrown = cx.error(&error.message);
        let code = cx.string(error.kind);
        let _ = cx.set(thrown, "code", code);
        thrown
    };
    let (Some(id), Some(attr), Some(kind)) = (
        args.get(0).as_f64(),
        cx.text(args.get(1)).map(|t| t.into_owned()),
        cx.text(args.get(4)).map(|t| t.into_owned()),
    ) else {
        return Err(cx.error("skforeach: invalid arguments"));
    };
    if attr != "co" || kind != "Float32Array" {
        return Err(fail(
            cx,
            &ShimError::value("ShapeKey.data.foreach_get/set requires ('co', Float32Array)"),
        ));
    }
    let write = args.get(3).as_bool() == Some(true);
    let Some(bytes) = cx.bytes_mut(args.get(2)) else {
        return Err(fail(cx, &ShimError::value("expected a Float32Array")));
    };
    let outcome = with_run(|run| {
        let kb = run.refs.record(id)?;
        if write {
            let values = float_column(bytes);
            run.engine
                .key_block_set_points_flat(kb, &values)
                .map_err(|mut error| {
                    error.message = format!("foreach_set('co'): {}", error.message);
                    error
                })?;
            run.touched = true;
            Ok(())
        } else {
            let pts = run.engine.key_block_points(kb)?;
            if bytes.len() != pts.len() * 12 {
                return Err(ShimError::value(format!(
                    "expected {} floats, got {}",
                    pts.len() * 3,
                    bytes.len() / 4
                )));
            }
            for (slot, val) in bytes
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(pts.iter().flatten())
            {
                *slot = val.to_le_bytes();
            }
            Ok(())
        }
    });
    match outcome {
        Some(Ok(())) => Ok(Val::undefined()),
        Some(Err(e)) => Err(fail(cx, &e)),
        None => Err(cx.error("ShapeKey: session not serving")),
    }
}

fn frame_of(value: Option<&HostValue>) -> Rna<Option<f64>> {
    match value {
        None | Some(HostValue::Undefined | HostValue::Null) => Ok(None),
        Some(HostValue::Number(frame)) => Ok(Some(*frame)),
        _ => Err(ShimError::value("frame is a number")),
    }
}

fn action_edit_checkpoint(run: &Run<'_>, curve: Handle) -> Option<ba_core::dom::Checkpoint> {
    let owner = curve.owner();
    (!run.pending_actions.contains_key(&owner)
        && run
            .engine
            .document()
            .get(owner)
            .is_some_and(|id| id.ty() == "bAction"))
    .then(|| run.engine.checkpoint())
}

fn note_action_edit(
    run: &mut Run<'_>,
    curve: Handle,
    checkpoint: Option<ba_core::dom::Checkpoint>,
    tagged: bool,
) {
    let owner = curve.owner();
    if let Some(checkpoint) = checkpoint {
        run.pending_actions.insert(owner, (checkpoint, tagged));
    } else if let Some((_, pending)) = run.pending_actions.get_mut(&owner) {
        *pending |= tagged;
    }
}

pub(super) fn evaluate_tagged_actions(run: &mut Run<'_>) {
    let driven = std::mem::take(&mut run.driven_writes);
    if !driven.is_empty() {
        let mut names = driven.into_iter().collect::<Vec<_>>();
        names.retain(|(handle, key)| run.engine.is_driven(*handle, key));
        let names = names.into_iter().collect::<std::collections::HashSet<_>>();
        run.held.retain(|(handle, key, _)| !names.contains(&(*handle, key.clone())));
        run.held_values.retain(|(handle, key, _), _| !names.contains(&(*handle, key.clone())));
    }
    while let Some(action) = run
        .pending_actions
        .iter()
        .find_map(|(&id, (_, tagged))| tagged.then_some(id))
    {
        run.pending_actions.remove(&action);
        run.engine.expire_action_writes(action);
        capture_clobbered_on_eval(run, Some(action));
    }
}

pub(in crate::native_script_ops) fn capture_clobbered_on_eval(run: &mut Run<'_>, action: Option<u64>) {
    // Keep unkeyed writes in the run's report even when evaluation replaces
    // them. An F-Curve update only re-evaluates users of its tagged Action.
    let engine = &*run.engine;
    let affected = |h, key: &str| action.is_none_or(|id| engine.animation_uses_action(h, key, id));
    run.held.retain(|(h, key, _)| !affected(*h, key));
    run.held_values.retain(|(h, key, idx), written| {
        if !affected(*h, key) {
            return true;
        }
        let slot = (*idx).max(0) as usize;
        if let Ok(Some(sampled)) =
            engine.animated_values_with_actions(*h, key, (slot + 1).max(4), |action| {
                run.pending_actions
                    .get(&action)
                    .map(|(previous, _)| previous.document())
            })
            && let Some(Some(anim_v)) = sampled.get(slot)
            && (f64::from(*anim_v) - *written).abs() > 1e-6
        {
            run.clobbered.insert((*h, key.clone(), *idx), *written);
        }
        false
    });
}

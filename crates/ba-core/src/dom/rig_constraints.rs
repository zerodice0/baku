// SPDX-License-Identifier: GPL-2.0-or-later
use super::{Handle, Key, Kind, NativeEngine, Result, ShimError, edit::Edit, nested::unique_child_name};
use ba_anim::{armature::convert_bone_space, rig::Rig};
use glam::Mat4;
use std::{collections::HashMap, path::Path};

/// Blender validates the custom-space object along with the curve target.
pub(super) fn update_curve_constraint_flag(
    edit: &mut Edit<'_>, key: Key, changed: &str, value: u64,
) -> Result<()> {
    use ba_anim::constraints::rig_constraints::{CLAMP_TO, FOLLOW_PATH, SPLINE_IK};
    let constraint = edit.value(key)?;
    let kind = constraint.int("type") as i32;
    if constraint.ty() != "bConstraint" || !matches!(kind, FOLLOW_PATH | CLAMP_TO | SPLINE_IK) {
        return Ok(());
    }
    let Some(data) = constraint.follow("data") else { return Ok(()); };
    let field = |name: &str, old| if changed == name { value } else { old };
    let curve = |addr| addr != key.owner && edit.value(Key::id(addr)).is_ok_and(|target| {
        target.ty() == "Object" && target.int("type") == 2
    });
    let owner_space = field("ownspace", constraint.int("ownspace") as u64);
    let target_space = field("tarspace", constraint.int("tarspace") as u64);
    let custom_space = owner_space == 5 || target_space == 5;
    let track_axis = data.int("trackflag");
    let up_axis = data.int("upflag");
    let valid = curve(field("target", data.ptr("tar")))
        && (!custom_space || curve(field("space_object", constraint.ptr("space_object"))))
        && (kind != FOLLOW_PATH || (track_axis != up_axis && track_axis != up_axis + 3));
    let flags = constraint.int("flag");
    let next = if valid { flags & !4 } else { flags | 4 };
    if next != flags {
        edit.int(key, "flag", next)?;
    }
    Ok(())
}

pub(super) struct ObjectSolverWriteback {
    key: Key,
    inverse: Mat4,
}

fn pending_object_solvers<'a, 'b: 'a>(file: &'a ba_blend::Blend<'b>)
    -> impl Iterator<Item = (u64, ba_blend::Value<'a>, f32)> + use<'a, 'b>
{
    use crate::blend_bridge::OBJECT_SOLVER_SET_INVERSE;
    file.ids("OB").filter(|o| o.ptr("id.lib") == 0).flat_map(|object| {
        let bones = object.follow("pose").into_iter().flat_map(|pose| pose.list("chanbase"));
        object.list("constraints").chain(bones.flat_map(|bone| bone.list("constraints")))
            .filter_map(move |constraint| {
                if constraint.int("type") != 28 || constraint.int("flag") & ((1 << 2) | (1 << 9)) != 0 {
                    return None;
                }
                let data = constraint.follow("data")?;
                (data.int("flag") & OBJECT_SOLVER_SET_INVERSE != 0).then_some((object.old(), data, constraint.float("enforce")))
            })
    })
}

pub(super) fn tracking_has_pending(file: &ba_blend::Blend<'_>) -> bool {
    file.ids("MC").next().is_some() && pending_object_solvers(file).next().is_some()
}

pub(super) fn tracking_writebacks(file: &ba_blend::Blend<'_>, path: &Path) -> Vec<ObjectSolverWriteback> {
    use crate::blend_bridge::{evaluate_constraint_object, object_solver_inverse, tracking_camera};
    if file.ids("MC").next().is_none() { return Vec::new(); }
    let Some(scene) = super::scene(file) else { return Vec::new(); };
    let frame = scene.int("r.cfra") as f32 + scene.float("r.subframe");
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut cameras = HashMap::new();
    pending_object_solvers(file).filter_map(|(owner, data, influence)| {
        if influence <= 0. || tracking_camera(data, scene) == owner { return None; }
        let inverse = object_solver_inverse(data, scene, frame, |camera| {
            *cameras.entry(camera).or_insert_with(|| evaluate_constraint_object(file, dir, camera, frame).ok())
        })?;
        Some(ObjectSolverWriteback { key: Key::data(owner, data.old()), inverse })
    }).collect()
}

pub(super) fn tracking_writeback_delta(file: &ba_blend::Blend<'static>, updates: &[ObjectSolverWriteback])
    -> Result<ba_blend::BlockDelta>
{
    use crate::blend_bridge::OBJECT_SOLVER_SET_INVERSE;
    let mut edit = Edit::new(file);
    for ObjectSolverWriteback { key, inverse } in updates {
        let flag = edit.value(*key)?.int("flag") & !OBJECT_SOLVER_SET_INVERSE;
        edit.floats(*key, "invmat", &inverse.to_cols_array())?;
        edit.int(*key, "flag", flag)?;
    }
    Ok(edit.finish_meta()?.delta)
}

pub(super) struct StretchWriteback {
    key: Key,
    length: f32,
}

/// Rigs with an enabled Stretch To constraint that has no rest length yet.
fn pending_pose_stretches<'a, 'b: 'a>(file: &'a ba_blend::Blend<'b>)
    -> impl Iterator<Item = (u64, &'a str, ba_blend::Value<'a>)> + use<'a, 'b>
{
    file.ids("OB").filter(|o| o.ptr("id.lib") == 0).filter_map(|object| {
        let pose = object.follow("pose")?;
        pose.list("chanbase").filter(|bone| bone.ptr("constraints.first") != 0)
            .flat_map(|bone| bone.list("constraints"))
            .any(|c| {
                c.int("type") == 15
                    && c.int("flag") & ((1 << 2) | (1 << 9)) == 0
                    && c.follow("data").is_some_and(|d| {
                        d.ty() == "bStretchToConstraint" && d.float("orglength") == 0.0
                    })
            })
            .then(|| (object.old(), object.id_name(), object))
    })
}

pub(super) fn stretch_has_pending(file: &ba_blend::Blend<'_>) -> bool {
    pending_pose_stretches(file).next().is_some()
}

pub(super) fn stretch_writebacks(
    file: &ba_blend::Blend<'_>,
    path: &Path,
) -> Vec<StretchWriteback> {
    let Some(scene) = super::scene(file) else { return Vec::new(); };
    let frame = scene.int("r.cfra") as f32 + scene.float("r.subframe");
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut out = Vec::new();
    for (owner, name, object) in pending_pose_stretches(file) {
        let Ok(rig) = Rig::read(file, name, &[]) else { continue; };
        let Ok(sample) = crate::blend_bridge::rigs::evaluate_rig_with_path(file, dir, &rig, owner, frame)
        else { continue; };
        if sample.stretch_lengths.is_empty() { continue; }
        let Some(pose) = object.follow("pose") else { continue; };
        for (bone_name, constraint_name, length) in sample.stretch_lengths {
            let Some(channel) = pose.list("chanbase").find(|b| b.string("name") == bone_name) else {
                continue;
            };
            let Some(constraint) = channel.list("constraints").find(|c| {
                c.int("type") == 15
                    && c.string("name") == constraint_name
                    && c.follow("data").is_some_and(|d| {
                        d.ty() == "bStretchToConstraint" && d.float("orglength") == 0.0
                    })
            }) else { continue; };
            out.push(StretchWriteback {
                key: Key::data(owner, constraint.ptr("data")),
                length,
            });
        }
    }
    out
}

pub(super) fn stretch_writeback_delta(
    file: &ba_blend::Blend<'static>,
    updates: &[StretchWriteback],
) -> Result<ba_blend::BlockDelta> {
    let mut edit = Edit::new(file);
    for StretchWriteback { key, length } in updates {
        edit.floats(*key, "orglength", &[*length])?;
    }
    Ok(edit.finish_meta()?.delta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;

    #[test]
    fn pending_inverse_is_written_back_when_the_tracking_object_exists() -> Result<()> {
        let mut e = NativeEngine::new()?;
        let scene = e.active_scene()?;
        let clip = e.create(Kind::MovieClip, "Tracking")?;
        let camera_data = e.create(Kind::Camera, "Tracking Camera")?;
        let camera = e.create_object("Tracking Camera", Some(camera_data))?;
        let owner = e.create_object("Tracked Actor", None)?;
        let solver = e.create_constraint(owner, "OBJECT_SOLVER", "Object Solver")?;
        let read_inverse = |e: &NativeEngine, solver| -> Result<(i64, f32)> {
            let data = e.value(solver)?.follow("data").ok_or_else(|| ShimError::missing("solver"))?;
            Ok((data.int("flag") & 2, data.floats::<16>("invmat")[12]))
        };
        let data = Key::data(owner.old(), e.value(solver)?.ptr("data"));
        e.edit(|edit| {
            edit.ptr(scene.key, "camera", camera.old())?;
            edit.ptr(scene.key, "clip", clip.old())?;
            edit.floats(camera.key, "loc", &[10., 0., 0.])?;
            edit.int(clip.key, "start_frame", 1)?;
            edit.ptr(data, "clip", clip.old())?;
            edit.string(data, "object", "Actor")
        })?;
        e.edit_object_solver_inverse(scene, solver, false)?;
        assert_eq!(read_inverse(&e, solver)?.0, 2);
        let tracked = e.edit(|edit| {
            let tracked = edit.add(clip.old(), "MovieTrackingObject", 1)?;
            edit.string(tracked, "name", "Actor")?;
            edit.floats(tracked, "scale", &[1.])?;
            edit.ptr(clip.key, "tracking.objects.first", tracked.old)?;
            edit.ptr(clip.key, "tracking.objects.last", tracked.old)?;
            Ok(tracked)
        })?;
        // Blender uses identity reconstruction when the named object has no samples.
        e.file_save_exact_bytes("")?;
        assert_eq!(read_inverse(&e, solver)?, (0, -10.));
        e.edit(|edit| {
            let sample = edit.add(clip.old(), "MovieReconstructedCamera", 1)?;
            edit.int(sample, "framenr", 1)?;
            edit.floats(sample, "mat", &Mat4::from_translation(Vec3::X * 3.).to_cols_array())?;
            edit.int(tracked, "reconstruction.camnr", 1)?;
            edit.ptr(tracked, "reconstruction.cameras", sample.old)
        })?;
        e.edit_object_solver_inverse(scene, solver, false)?;
        let saved = e.file_save_exact_bytes("")?;
        assert_eq!(read_inverse(&e, solver)?, (0, -7.));
        let reopened = NativeEngine::from_bytes(&saved)?;
        let owner = reopened.find(Kind::Object, "Tracked Actor")?;
        assert_eq!(read_inverse(&reopened, reopened.constraints(owner)?[0])?, (0, -7.));
        Ok(())
    }
}

impl NativeEngine {
    /// Copy one constraint and its owned payload, leaving every other stack entry in place.
    pub fn duplicate_rig_constraint(&mut self, source: Handle, destinations: &[Handle], adjacent: bool) -> Result<()> {
        let source_flags = self.value(source)?.int("flag");
        let value = self.value(source)?;
        let name = value.string("name").to_owned();
        let data = value.follow("data").ok_or_else(|| ShimError::missing("constraint data"))?;
        let body = value.bytes().to_vec();
        // The copy is only readable after the edit lands, so its type is taken from the source.
        let kind = value.int("type");
        let ty = data.ty();
        let payload = data.bytes().to_vec();
        let (target_type, raw_child, reference) = match ty {
            "bArmatureConstraint" | "bPythonConstraint" => (Some("bConstraintTarget"), None, ""),
            "bSplineIKConstraint" => (None, Some("points"), ""),
            "bGeometryAttributeConstraint" => (None, Some("attribute_name"), ""),
            "bActionConstraint" => (None, None, "act"),
            "bTransformCacheConstraint" => (None, None, "cache_file"),
            _ => (None, None, ""),
        };
        let ty = ty.to_owned();
        let reference = if reference.is_empty() { 0 } else { data.ptr(reference) };
        let targets = target_type.map(|_| data.list("targets").map(|v| v.bytes().to_vec()).collect::<Vec<_>>());
        let raw = raw_child.and_then(|field| data.data(field)).map(<[u8]>::to_vec);
        let mut work = Vec::with_capacity(destinations.len());
        for &destination in destinations {
            self.writable(destination)?;
            let value = self.value(destination)?;
            let is_pose = value.ty() == "bPoseChannel";
            if !is_pose && value.ty() != "Object" { return Err(ShimError::invalid("expected a constraint owner")); }
            let list = self.constraints(destination)?;
            let index = if adjacent { list.iter().position(|&item| item == source).map(|i| i + 1) } else { None };
            let used = value.list("constraints").map(|v| v.string("name").to_owned()).collect::<Vec<_>>();
            let unique = unique_child_name(&name, 63, &used);
            work.push((destination.key, list, index, unique, is_pose));
        }
        self.edit(|e| {
            for (destination, stack, after, name, is_pose) in work {
                let owner = destination.owner;
                let constraint = e.add(owner, "bConstraint", 1)?;
                e.bytes_mut(constraint)?.copy_from_slice(&body);
                e.ptr(constraint, "next", 0)?;
                e.ptr(constraint, "prev", 0)?;
                e.string(constraint, "name", &name)?;
                e.int(constraint, "flag", source_flags | (1 << 11) | (1 << 4))?;
                let data = e.add(owner, &ty, 1)?;
                e.bytes_mut(data)?.copy_from_slice(&payload);
                if let (Some(target_type), Some(targets)) = (target_type, &targets) {
                    e.ptr(data, "targets.first", 0)?;
                    e.ptr(data, "targets.last", 0)?;
                    for bytes in targets {
                        let target = e.add(owner, target_type, 1)?;
                        e.bytes_mut(target)?.copy_from_slice(bytes);
                        e.ptr(target, "next", 0)?;
                        e.ptr(target, "prev", 0)?;
                        e.push(data, "targets", target)?;
                    }
                }
                if let Some(field) = raw_child {
                    let addr = raw.as_deref().map(|bytes| e.raw(owner, bytes)).transpose()?.map_or(0, |key| key.old);
                    e.ptr(data, field, addr)?;
                }
                if ty == "bTransformCacheConstraint" {
                    e.ptr(data, "reader", 0)?;
                    e.string(data, "reader_object_path", "")?;
                }
                if reference != 0 {
                    let key = Key::id(reference);
                    let users = e.value(key)?.int("id.us");
                    e.int(key, "id.us", users + 1)?;
                }
                e.ptr(constraint, "data", data.old)?;
                for item in &stack {
                    let flag = e.value(item.key)?.int("flag");
                    if flag & 16 != 0 { e.int(item.key, "flag", flag & !16)?; }
                }
                if let Some(index) = after.filter(|&index| index < stack.len()) {
                    for item in &stack[index..] { e.unlink(destination, "constraints", item.key)?; }
                    e.push(destination, "constraints", constraint)?;
                    for item in &stack[index..] { e.push(destination, "constraints", item.key)?; }
                } else { e.push(destination, "constraints", constraint)?; }
                if is_pose {
                    let constflag = e.value(destination)?.int("constflag");
                    let flags = constflag | 2 | if kind == 3 { 1 } else if kind == 22 { 32 } else { 0 };
                    if constflag != flags { e.int(destination, "constflag", flags)?; }
                }
            }
            Ok(())
        })
    }

    /// Evaluate only the chosen stack entry, then bake its transform and remove it.
    pub fn apply_rig_constraint(&mut self, owner: Handle, constraint: Handle, frame: f32) -> Result<()> {
        self.writable(owner)?;
        let kind = self.value(constraint)?.int("type");
        let raw_owner = self.value(owner)?;
        let file = self.document();
        let mut edit = Edit::new(file);
        for item in self.constraints(owner)? {
            if item != constraint || matches!(kind, 3 | 22) {
                let flag = self.value(item)?.int("flag");
                if flag & 512 == 0 { edit.int(item.key, "flag", flag | 512)?; }
            }
        }
        let filtered = file.with_delta(edit.finish_meta()?.delta)?;
        let dir = self.doc.path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let object = file.get(owner.owner()).ok_or_else(|| ShimError::missing("constraint object"))?;
        let (transform, pose) = if raw_owner.ty() == "bPoseChannel" {
            let rig = Rig::read(&filtered, object.id_name(), &[]).map_err(ShimError::invalid)?;
            let sample = crate::blend_bridge::rigs::evaluate_rig_with_path(&filtered, dir, &rig, owner.owner(), frame).map_err(ShimError::invalid)?;
            if let Some(w) = sample.warnings.iter().find(|w| w.starts_with("using the saved pose:")) { return Err(ShimError::unsupported(w)); }
            let arm = rig.pose().armature();
            let i = arm.bones.iter().position(|b| b.name == raw_owner.string("name")).ok_or_else(|| ShimError::missing("pose bone"))?;
            let bone = &arm.bones[i];
            let mut matrix = sample.bones[i];
            if bone.flag & (1 << 4) != 0 {
                let original = Rig::read(file, object.id_name(), &[]).map_err(ShimError::invalid)?;
                let original = crate::blend_bridge::rigs::evaluate_rig_with_path(file, dir, &original, owner.owner(), frame).map_err(ShimError::invalid)?;
                matrix.w_axis = original.bones[i].w_axis;
            }
            let rest = |j: usize| Mat4::from_cols_array_2d(&arm.bones[j].rest);
            let transform = convert_bone_space(bone, matrix, rest(i), bone.parent.map(|p| (sample.bones[p], rest(p))), true).map_err(ShimError::invalid)?;
            (transform, true)
        } else {
            let matrix = crate::blend_bridge::evaluate_constraint_object(&filtered, dir, owner.old(), frame).map_err(ShimError::invalid)?;
            (matrix, false)
        };
        self.transaction(|e| {
            if pose { e.api_pose_basis_set(owner, transform)?; }
            else { e.set_json(owner, "matrix_world", serde_json::json!(transform.to_cols_array()))?; }
            e.remove_constraint(owner, constraint)
        })
    }

    pub fn object_solver_inverse_is_set(&self, constraint: Handle) -> bool {
        self.value(constraint).ok().and_then(|v| v.follow("data")).is_some_and(|v| {
            v.ty() == "bObjectSolverConstraint" && Mat4::from_cols_array(&v.floats::<16>("invmat")) != Mat4::IDENTITY
        })
    }

    pub fn edit_object_solver_inverse(&mut self, scene: Handle, constraint: Handle, clear: bool) -> Result<()> {
        self.writable(constraint)?;
        let data = self.value(constraint)?.follow("data").filter(|v| v.ty() == "bObjectSolverConstraint").ok_or_else(|| ShimError::missing("Object Solver constraint"))?;
        let key = Key::data(constraint.owner(), data.old());
        use crate::blend_bridge::{OBJECT_SOLVER_SET_INVERSE, object_solver_inverse};
        let mut flags = data.int("flag");
        let transform = if clear { Some(Mat4::IDENTITY) } else {
            let scene = self.value(scene)?;
            let frame = scene.int("r.cfra") as f32 + scene.float("r.subframe");
            object_solver_inverse(data, scene, frame, |old| {
                let h = self.handle(Key::id(old)).ok()?;
                self.object_world_matrix(h).ok().map(|m| Mat4::from_cols_array(&m))
            })
        };
        if !clear {
            if transform.is_none() { flags |= OBJECT_SOLVER_SET_INVERSE; }
            else { flags &= !OBJECT_SOLVER_SET_INVERSE; }
        }
        self.edit(|e| {
            if let Some(transform) = transform { e.floats(key, "invmat", &transform.to_cols_array())?; }
            e.int(key, "flag", flags)
        })
    }

    /// Add the linear Generator used for Follow Path animation, not a pair of invented keys.
    pub fn animate_follow_path(&mut self, owner: Handle, constraint: Handle, start: i32, length: i32) -> Result<bool> {
        let raw = self.value(constraint)?;
        let path_data = raw.follow("data").filter(|v| v.ty() == "bFollowPathConstraint").ok_or_else(|| ShimError::missing("Follow Path constraint"))?;
        let data_key = Key::data(constraint.owner(), path_data.old());
        let flags = path_data.int("followflag");
        let targeted = path_data.ptr("tar") != 0;
        let (datablock, path, range) = if targeted {
            let curve = path_data.follow("tar").and_then(|o| o.follow("data")).filter(|d| d.ty() == "Curve").ok_or_else(|| ShimError::invalid("Follow Path target must be a curve"))?;
            (self.handle(Key::id(curve.old()))?, "eval_time".to_owned(), 100.0)
        } else {
            let name = serde_json::to_string(raw.string("name")).map_err(ShimError::invalid)?;
            let prefix = if self.value(owner)?.ty() == "bPoseChannel" {
                let bone = serde_json::to_string(self.value(owner)?.string("name")).map_err(ShimError::invalid)?;
                format!("pose.bones[{bone}].")
            } else { String::new() };
            (self.handle(Key::id(owner.owner()))?, format!("{prefix}constraints[{name}].offset_factor"), 1.0)
        };
        if targeted {
            let exists = self.value(datablock)?.follow("adt").is_some_and(|adt| {
                adt.follow("action").and_then(ba_blend::rig::action).is_some_and(|action| {
                    let slot = if adt.field("slot_handle").is_some() { adt.int("slot_handle") } else { adt.int("action_slot_handle") } as i32;
                    action.fcurves.iter().chain(action.slot_fcurves(slot)).any(|c| c.rna_path == "eval_time" && c.array_index == 0)
                })
            });
            if exists { return Ok(false); }
        }
        self.transaction(|e| {
            let adt = e.animation_data_create(datablock)?;
            let action = match e.action_binding_get(adt, false)? {
                Some(action) => action,
                None => {
                    let name = format!("{}Action", e.value(datablock)?.id_name());
                    let action = e.create(Kind::Action, &name)?;
                    e.action_binding_set(adt, Some(action), false)?;
                    action
                }
            };
            let curve = e.action_fcurve_ensure_for_datablock(action, datablock, &path, 0)?;
            let raw = e.value(curve)?;
            let empty = raw.ptr("bezt") == 0 && raw.ptr("fpt") == 0 && raw.ptr("modifiers.first") == 0;
            if !targeted { e.edit(|e| e.int(data_key, "followflag", flags | 2))?; }
            if empty {
                let slope = range / length as f32;
                let m = e.fmodifier_new(curve, "GENERATOR")?;
                let generator = e.value(m)?.follow("data").ok_or_else(|| ShimError::missing("Generator data"))?;
                let key = Key::data(m.owner(), generator.old());
                let old = generator.ptr("coefficients");
                e.edit(|e| super::animation::author::write_coefficients(e, key, old, &[-(start as f32) * slope, slope]))?;
            }
            Ok(true)
        })
    }
}

//! Pose application samples an action without changing its binding or the scene time.

use super::{
    Handle, Key, NativeEngine, Result, RnaStep, ShimError, custom_property_key, parse_rna_steps,
};
use ba_anim::armature::Transform;
use glam::{Quat, Vec3};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

const FCURVE_MUTED_OR_DISABLED: i32 = (1 << 4) | (1 << 10);
const ACTION_GROUP_MUTED: i64 = 1 << 4;
const POSE_SELECTED: i64 = 1 << 6;

fn rotation_mode(path: &str) -> Option<i32> {
    match path {
        "rotation_axis_angle" => Some(-1),
        "rotation_quaternion" => Some(0),
        "rotation_euler" => Some(1),
        _ => None,
    }
}

fn converted_rotation(mode: i32, source: i32, values: &[f32]) -> Result<(&'static str, Value)> {
    let mut transform = Transform {
        rotation_mode: source,
        ..Transform::default()
    };
    match (source, values) {
        (-1, [angle, x, y, z]) => {
            transform.angle = *angle;
            transform.axis = Vec3::new(*x, *y, *z);
        }
        (0, [w, x, y, z]) => transform.rotation_quaternion = Quat::from_xyzw(*x, *y, *z, *w),
        (1, [x, y, z]) => transform.rotation_euler = Vec3::new(*x, *y, *z),
        _ => return Err(ShimError::invalid("invalid action rotation channels")),
    }
    let matrix = transform
        .matrix()
        .map_err(|error| ShimError::value(error.to_string()))?;
    let (_, _, euler, quat, (axis, angle)) =
        crate::dom::properties::decompose_matrix(&matrix, mode)?;
    Ok(match mode {
        -1 => (
            "rotation_axis_angle",
            json!([angle, axis[0], axis[1], axis[2]]),
        ),
        0 => (
            "rotation_quaternion",
            json!([quat.w, quat.x, quat.y, quat.z]),
        ),
        _ => ("rotation_euler", json!(euler)),
    })
}

fn sample_components(current: &mut Value, samples: &[(i32, f32)]) {
    for &(index, value) in samples {
        let Ok(index) = usize::try_from(index) else {
            continue;
        };
        let component = match current {
            Value::Array(items) => items.get_mut(index),
            _ if index == 0 => Some(&mut *current),
            _ => None,
        };
        if let Some(component) = component {
            *component = match component {
                Value::Bool(_) => json!(value.round() >= 1.),
                Value::Number(number) if number.is_i64() => json!(value.round() as i64),
                Value::Number(number) if number.is_u64() => json!(value.round() as u64),
                Value::Number(_) => json!(value),
                _ => continue,
            };
        }
    }
}

impl NativeEngine {
    pub fn apply_pose_from_action(
        &mut self,
        pose: Handle,
        action: Handle,
        time: f32,
    ) -> Result<()> {
        if !time.is_finite() {
            return Err(ShimError::value("evaluation_time must be finite"));
        }
        let value = self.value(pose)?;
        if value.ty() != "bPose" {
            return Err(ShimError::value("expected a Pose"));
        }
        let owner = self.handle(Key::id(pose.owner()))?;
        self.writable(owner)?;
        let action = ba_blend::rig::action(self.value(action)?)
            .ok_or_else(|| ShimError::value("expected an Action"))?;
        let Some(first_slot) = action.slots.first() else {
            return Ok(());
        };
        let owner_name = format!("OB{}", self.value(owner)?.id_name());
        let slot = action
            .slot_named(&owner_name)
            .filter(|slot| slot.idtype == 0 || slot.idtype == i16::from_le_bytes(*b"OB"))
            .unwrap_or(first_slot);
        let selected: HashSet<_> = value
            .list("chanbase")
            .filter(|channel| channel.int("flag") & POSE_SELECTED != 0)
            .map(|channel| channel.string("name"))
            .collect();

        let mut samples = BTreeMap::<&str, Vec<_>>::new();
        for curve in action.slot_fcurves(slot.handle) {
            if curve.flag & FCURVE_MUTED_OR_DISABLED != 0
                || !ba_anim::fcurve::can_evaluate(curve)
                || self
                    .document()
                    .get(curve.old)
                    .and_then(|v| v.follow("grp"))
                    .is_some_and(|group| group.int("flag") & ACTION_GROUP_MUTED != 0)
            {
                continue;
            }
            let path = curve.path();
            if !selected.is_empty()
                && let Ok(steps) = parse_rna_steps(path)
                && let [
                    RnaStep::Field(pose),
                    RnaStep::Field(bones),
                    RnaStep::Key(bone),
                    ..,
                ] = steps.as_slice()
                && pose == "pose"
                && bones == "bones"
                && !selected.contains(bone.as_str())
            {
                continue;
            }
            let value = ba_anim::fcurve::evaluate(curve, time)
                .map_err(|error| ShimError::value(error.to_string()))?;
            samples
                .entry(path)
                .or_default()
                .push((curve.array_index, value));
        }

        let mut writes = Vec::with_capacity(samples.len());
        for (path, samples) in samples {
            // Blender skips channels whose paths cannot resolve on the destination.
            let Ok((target, property)) = self.resolve_record(owner, path) else {
                continue;
            };
            let custom = custom_property_key(&property);
            let Ok(mut value) = (match &custom {
                Some(key) => self.idprop_get(target, key),
                None => self.get_json(target, &property),
            }) else {
                continue;
            };
            let mut property = property;
            let data = self.value(target)?;
            if matches!(data.ty(), "bPoseChannel" | "Object")
                && let Some(source) = rotation_mode(&property)
            {
                let mode = data.int("rotmode") as i32;
                if mode != source && !(mode > 0 && source > 0) {
                    let mut angles = match source {
                        0 => [1., 0., 0., 0.],
                        _ => [0.; 4],
                    };
                    for (index, value) in samples {
                        if let Some(component) = angles.get_mut(index as usize) {
                            *component = value;
                        }
                    }
                    let (field, converted) = converted_rotation(
                        mode,
                        source,
                        &angles[..if source > 0 { 3 } else { 4 }],
                    )?;
                    property = field.into();
                    value = converted;
                } else if source == 0 {
                    let mut components = [1., 0., 0., 0.];
                    for &(index, sample) in &samples {
                        if let Some(component) = components.get_mut(index as usize) {
                            *component = sample;
                        }
                    }
                    if samples.len() < 4 {
                        let norm = components.iter().map(|x| x * x).sum::<f32>().sqrt();
                        components = if norm > 0. {
                            components.map(|component| component / norm)
                        } else {
                            [0., 1., 0., 0.]
                        };
                    }
                    value = json!(components);
                } else {
                    sample_components(&mut value, &samples);
                }
            } else {
                sample_components(&mut value, &samples);
            }
            writes.push((target, property, custom, value));
        }
        if writes.is_empty() {
            return Ok(());
        }
        self.transaction(|engine| {
            engine.defer_evaluation(|engine| {
                for (target, property, custom, value) in writes {
                    if let Some(key) = custom {
                        engine.idprop_set(target, &key, value)?;
                    } else {
                        engine.set_json(target, &property, value)?;
                    }
                }
                Ok(())
            })
        })
    }
}

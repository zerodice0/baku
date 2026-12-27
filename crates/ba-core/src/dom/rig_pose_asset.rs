// SPDX-License-Identifier: GPL-2.0-or-later
use super::{Handle, Key, NativeEngine, Result, animation::pose_action::{best_slot, decode_pose_action}};
use ba_blend::rig::Action;
use serde_json::{Value, json};
use std::collections::HashMap;

const BBONE: &[&str] = &["bbone_curveinx", "bbone_curveoutx", "bbone_curveinz", "bbone_curveoutz", "bbone_rollin", "bbone_rollout", "bbone_scalein", "bbone_scaleout", "bbone_easein", "bbone_easeout"];

fn numeric(value: &Value) -> Option<f32> {
    value.as_f64().map(|x| x as f32).or_else(|| value.as_bool().map(|b| u8::from(b) as f32))
}

fn rotation(mode: i64) -> &'static str {
    match mode { -1 => "rotation_axis_angle", 0 => "rotation_quaternion", _ => "rotation_euler" }
}

type PoseValue = ((String, i32), f32);

impl NativeEngine {
    pub fn pose_asset_channels(&self, object: Handle) -> Result<Vec<PoseValue>> {
        let mut out = Vec::new();
        let raw = self.value(object)?;
        let Some(armature) = self.ptr(object, "data")? else { return Ok(out); };
        let mut rest = HashMap::new();
        for handle in self.bones(armature)? { rest.insert(self.value(handle)?.string("name"), handle); }
        for bone in raw.follow("pose").into_iter().flat_map(|pose| pose.list("chanbase")) {
            if bone.int("flag") & 64 == 0 || bone.int("drawflag") & 2 != 0 { continue; }
            let Some(&rest) = rest.get(bone.string("name")) else { continue; };
            if !self.bone_visible_in_collections(rest)? { continue; }
            let channel = self.handle(Key::data(object.old(), bone.old()))?;
            let mut add = |property: &str, value: Value| {
                let path = if property.starts_with('[') { format!("pose.bones[{}]{property}", json!(bone.string("name"))) }
                    else { format!("pose.bones[{}].{property}", json!(bone.string("name"))) };
                if let Some(items) = value.as_array() {
                    out.extend(items.iter().enumerate().filter_map(|(i, v)| numeric(v).map(|v| ((path.clone(), i as i32), v))));
                } else if let Some(v) = numeric(&value) { out.push(((path, 0), v)); }
            };
            for property in ["location", "scale", rotation(bone.int("rotmode"))].into_iter().chain(BBONE.iter().copied()) {
                if let Ok(value) = self.get_json(channel, property) { add(property, value); }
            }
            for key in self.idprop_keys(channel)? {
                add(&format!("[{}]", json!(&key)), self.idprop_get(channel, &key)?);
            }
        }
        Ok(out)
    }

    pub fn modify_pose_asset(&mut self, action: Handle, object_name: &str, paths: &[PoseValue], mode: &str) -> Result<bool> {
        let Some(decoded) = decode_pose_action(self.value(action)?) else { return Ok(false); };
        let Some(slot) = best_slot(&decoded, object_name) else { return Ok(false); };
        let Some(strip) = decoded.layers.first().and_then(|layer| layer.strips.first()) else { return Ok(false); };
        let strip = self.handle(Key::data(action.old(), strip.old))?;
        let slot = self.handle(Key::data(action.old(), slot.old))?;
        self.transaction(|engine| engine.defer_evaluation(|engine| {
            let ensure = mode == "ADD" && !paths.is_empty();
            let Some(bag) = engine.action_channelbag(strip, slot, ensure)? else { return Ok(true); };
            let mut curves = HashMap::new();
            for curve in engine.collection_items(bag, "fcurves")? {
                let v = engine.value(curve)?;
                if mode == "REPLACE" { engine.action_channelbag_fcurve_remove(bag, curve)?; }
                else {
                    let path = if v.field("rna_path_ptr").is_some() { v.string("rna_path_ptr") } else { v.string("rna_path") };
                    curves.insert((path.to_owned(), v.int("array_index") as i32), curve);
                }
            }
            let mut keys = Vec::new();
            for ((path, index), value) in paths {
                let curve = curves.remove(&(path.clone(), *index));
                if mode == "REMOVE" {
                    if let Some(curve) = curve { engine.action_channelbag_fcurve_remove(bag, curve)?; }
                    continue;
                }
                let curve = match curve {
                    Some(curve) => curve,
                    None if mode != "ADJUST" => engine.action_channelbag_fcurve_new(bag, path, *index, None)?,
                    None => continue,
                };
                keys.push((curve, *value));
            }
            if !keys.is_empty() { engine.replace_pose_asset_keys(&keys)?; }
            Ok(true)
        }))
    }

    pub fn apply_pose_asset(
        &mut self, objects: &[Handle], scene: Handle, action: &Action, factor: f32, flipped: bool,
    ) -> Result<()> {
        let scene = self.value(scene)?;
        let tool = scene.follow("toolsettings");
        let autokey = tool.map_or(0, |t| t.int("autokey_mode"));
        let frame = scene.int("r.cfra") as f64;
        let mask = objects.iter().any(|&object| self.value(object).is_ok_and(|v| {
            v.follow("pose").is_some_and(|p| p.list("chanbase").any(|bone| bone.int("flag") & 64 != 0))
        }));
        self.transaction(|engine| engine.defer_evaluation(|engine| {
            let mut allow_key = autokey & 1 != 0;
            for &object in objects {
                let touched = engine.apply_pose_action(object, action, 0., factor, mask, flipped)?;
                if !allow_key { continue; }
                let ob = engine.value(object)?;
                let animated = ob.follow("adt");
                let assigned = animated.and_then(|adt| adt.follow("action"));
                if assigned.is_some_and(|a| a.ptr("id.lib") != 0) {
                    allow_key = false;
                    continue;
                }
                if autokey == 5 {
                    let exists = assigned.and_then(ba_blend::rig::action).is_some_and(|a| {
                        let handle = animated.map_or(0, |d| d.int("slot_handle") as i32);
                        a.slot_fcurves(handle).chain(a.fcurves.iter()).any(|curve| curve.keyframes.iter().any(|k| (f64::from(k.frame) - frame).abs() < 0.01))
                    });
                    if !exists { allow_key = false; continue; }
                }
                for channel in touched {
                    let mode = engine.value(channel)?.int("rotmode");
                    for path in ["location", rotation(mode), "scale"] {
                        engine.keyframe_insert(channel, path, -1, Some(frame))?;
                    }
                    for key in engine.idprop_keys(channel)? {
                        let value = engine.idprop_get(channel, &key)?;
                        if numeric(&value).is_some() || value.as_array().is_some_and(|v| v.iter().all(|v| numeric(v).is_some())) {
                            engine.keyframe_insert(channel, &format!("[{}]", json!(key)), -1, Some(frame))?;
                        }
                    }
                }
            }
            Ok(())
        }))
    }
}

//! `io_scene_gltf2/blender/imp/animation*.py`: one layered action per glTF
//! animation with a slot per animated object or key block, stashed on NLA tracks.
use super::super::scene::id_name;
use super::vnode::Kind as Node;
use super::{Import, mesh};
use ba_core::dom::{Handle, Kind, Result as DomResult, ShimError};
use glam::{Quat, Vec3};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// The action being filled for one glTF animation.
#[derive(Default)]
pub(super) struct Take {
    action: Option<(Handle, Handle)>,
    /// Slot and channelbag of each animated ID.
    slots: HashMap<Handle, (i32, Handle)>,
    stash: Vec<Handle>,
}

impl Take {
    pub(super) fn bag(&mut self, import: &mut Import, name: &str, owner: Handle, kind: &str, slot_name: &str) -> DomResult<Handle> {
        if let Some(&(_, bag)) = self.slots.get(&owner) {
            return Ok(bag);
        }
        let (action, strip) = match self.action {
            Some(action) => action,
            None => {
                let name = id_name(import.engine, name, "Action");
                let action = import.engine.create(Kind::Action, &name)?;
                let layer = import.engine.action_layer_new(action, "layer0")?;
                let strip = import.engine.action_strip_new(layer, "KEYFRAME")?;
                *self.action.insert((action, strip))
            }
        };
        let slot = import.engine.action_slot_new(action, kind, slot_name)?;
        let handle = import.engine.value(slot)?.int("handle") as i32;
        let bag = import.engine.action_channelbag(strip, slot, true)?
            .ok_or_else(|| ShimError::missing("channelbag"))?;
        self.slots.insert(owner, (handle, bag));
        self.stash.push(owner);
        Ok(bag)
    }
}

pub(super) type Curve = (String, i32, String, u8, Vec<[f32; 2]>);

pub(super) struct Sampler {
    pub times: Vec<f32>,
    pub values: super::doc::Accessor,
    /// 0 constant, 1 linear, 2 bezier.
    pub interpolation: u8,
}

pub(super) fn sampler(import: &Import, animation: &Value, channel: &Value) -> DomResult<Sampler> {
    let sampler = &animation["samplers"][channel["sampler"].as_u64().unwrap_or(u64::MAX) as usize];
    let accessor = |key: &str| -> DomResult<super::doc::Accessor> {
        let index = sampler[key].as_u64().ok_or_else(|| ShimError::value("an animation sampler has no accessor"))?;
        import.doc.accessor(index as usize).map_err(ShimError::value)
    };
    let interpolation = match sampler["interpolation"].as_str() {
        Some("STEP") => 0,
        Some("CUBICSPLINE") => 2,
        _ => 1,
    };
    Ok(Sampler { times: accessor("input")?.values, values: accessor("output")?, interpolation })
}

pub(super) fn write(import: &mut Import, bag: Handle, curves: Vec<Curve>) -> DomResult<()> {
    let mut existing = HashSet::new();
    for curve in import.engine.collection_items(bag, "fcurves")? {
        let value = import.engine.value(curve)?;
        existing.insert((value.string("rna_path").to_owned(), value.int("array_index") as i32));
    }
    // A file may target one property twice; the first channel keeps it.
    let curves: Vec<Curve> = curves.into_iter().filter(|c| existing.insert((c.0.clone(), c.1))).collect();
    let made = import.engine.action_channelbag_fcurves_bake(bag, &curves)?;
    for (curve, row) in made.into_iter().zip(&curves) {
        if row.3 == 2 {
            import.engine.fcurve_update(curve)?;
        }
    }
    Ok(())
}

pub(super) fn escape(name: &str) -> String {
    name.replace('\\', r"\\").replace('"', r#"\""#)
}

/// `BlenderNodeAnim.do_channel`: the translation, rotation or scale of one node.
fn node_channel(
    import: &mut Import,
    take: &mut Take,
    name: &str,
    fps: f64,
    animation: &Value,
    channel: &Value,
    id: usize,
) -> DomResult<()> {
    let path = channel["target"]["path"].as_str().unwrap_or("");
    let width = match path {
        "translation" | "scale" => 3,
        "rotation" => 4,
        _ => return Ok(()),
    };
    let target = if import.tree.get(id).kind == Node::Bone { import.tree.get(id).bone_arma } else { id };
    let Some(object) = import.objects.get(target).copied().flatten() else { return Ok(()) };
    let data = sampler(import, animation, channel)?;
    let step = if data.interpolation == 2 { 3 } else { 1 };
    let count = data.times.len();
    if data.values.width != width || data.values.count() < count * step {
        return Err(ShimError::value("an animation output does not match its input"));
    }
    let vnode = import.tree.get(id);
    let row = |i: usize| i * step + usize::from(step == 3);
    let parent = vnode.parent.map(|p| import.tree.get(p));
    let bone = vnode.kind == Node::Bone;
    let inverse = vnode.edit_rot.conjugate();
    let mut values: Vec<[f32; 4]> = Vec::with_capacity(count);
    match path {
        "translation" => {
            let offset = match parent {
                Some(parent) if vnode.kind == Node::Object && parent.kind == Node::Bone => {
                    Vec3::new(0., -parent.bone_length, 0.)
                }
                _ => Vec3::ZERO,
            };
            for i in 0..count {
                let mut v = vnode.final_loc(import.doc.loc(data.values.array(row(i)))) + offset;
                if bone {
                    v = inverse * (v - vnode.edit_trans);
                }
                values.push([v.x, v.y, v.z, 0.]);
            }
        }
        "rotation" => {
            let mut previous: Option<Quat> = None;
            for i in 0..count {
                let mut q = vnode.final_rot(import.doc.quat(data.values.array(row(i))));
                if bone {
                    q = inverse * q;
                }
                // Adjacent antipodal quaternions would take the long way round.
                if previous.is_some_and(|p| q.dot(p) < 0.) {
                    q = -q;
                }
                previous = Some(q);
                values.push([q.w, q.x, q.y, q.z]);
            }
        }
        _ => {
            for i in 0..count {
                let v = vnode.final_scale(import.doc.scale(data.values.array(row(i))));
                values.push([v.x, v.y, v.z, 0.]);
            }
        }
    }
    let property = match path {
        "translation" => "location",
        "rotation" => "rotation_quaternion",
        _ => "scale",
    };
    let (data_path, group) = if bone {
        let bone = import.bone_names[id].clone();
        (format!("pose.bones[\"{}\"].{property}", escape(&bone)), bone)
    } else {
        (property.to_owned(), "Object Transforms".to_owned())
    };
    let curves: Vec<Curve> = (0..width)
        .map(|component| {
            let keys = data.times.iter().zip(&values)
                .map(|(&t, v)| [(f64::from(t) * fps) as f32, v[component]])
                .collect();
            (data_path.clone(), component as i32, group.clone(), data.interpolation, keys)
        })
        .collect();
    let object_name = import.engine.value(object)?.id_name().to_owned();
    let bag = take.bag(import, name, object, "OBJECT", &object_name)?;
    write(import, bag, curves)
}

/// `BlenderWeightAnim`: the morph weights of one mesh node.
fn weights(
    import: &mut Import,
    take: &mut Take,
    name: &str,
    fps: f64,
    animation: &Value,
    id: usize,
) -> DomResult<()> {
    let Some(node) = import.tree.get(id).mesh_node else { return Ok(()) };
    let channel = animation["channels"].as_array().into_iter().flatten().find(|c| {
        c["target"]["node"].as_u64() == Some(node as u64) && c["target"]["path"] == "weights"
    });
    let Some(channel) = channel else { return Ok(()) };
    let Some(object) = import.objects.get(id).copied().flatten() else { return Ok(()) };
    let Some(mesh) = import.engine.ptr(object, "data")? else { return Ok(()) };
    let Some(key) = import.engine.ptr(mesh, "key")? else { return Ok(()) };
    let index = import.doc.list("nodes")[node]["mesh"].as_u64().unwrap_or(0) as usize;
    let Some(pymesh) = import.doc.list("meshes").get(index) else { return Ok(()) };
    let names = mesh::shape_key_names(&import.doc, pymesh);
    let data = sampler(import, animation, channel)?;
    let targets = names.len();
    let count = data.times.len();
    let (offset, stride) = if data.interpolation == 2 { (targets, 3 * targets) } else { (0, targets) };
    if count > 0 && data.values.values.len() < stride * count {
        return Err(ShimError::value("a weight animation has too few values"));
    }
    let mut blocks = HashMap::new();
    for block in import.engine.collection_items(key, "key_blocks")? {
        blocks.insert(import.engine.value(block)?.string("name").to_owned(), block);
    }
    let object_name = import.engine.value(object)?.id_name().to_owned();
    let bag = take.bag(import, name, key, "KEY", &object_name)?;
    let mut curves = Vec::new();
    for (sk, block_name) in names.iter().enumerate() {
        let Some(block_name) = block_name else { continue };
        let keys: Vec<[f32; 2]> = data.times.iter().enumerate()
            .map(|(i, &t)| [(f64::from(t) * fps) as f32, data.values.values[offset + stride * i + sk]])
            .collect();
        // The range grows by the first key only, as Blender's slice does.
        let first = keys.first().map(|k| f64::from(k[1]));
        curves.push((format!("key_blocks[\"{}\"].value", escape(block_name)), 0, String::new(), data.interpolation, keys));
        if let (Some(&block), Some(first)) = (blocks.get(block_name), first) {
            let limit = |import: &Import, field: &str| import.engine.get_json(block, field).ok().and_then(|v| v.as_f64());
            if limit(import, "slider_min").is_some_and(|min| first < min) {
                import.engine.set_json(block, "slider_min", json!(first))?;
            }
            if limit(import, "slider_max").is_some_and(|max| first > max) {
                import.engine.set_json(block, "slider_max", json!(first))?;
            }
        }
    }
    write(import, bag, curves)
}

pub(super) fn create(import: &mut Import) -> DomResult<()> {
    let animations = import.doc.list("animations").to_vec();
    if animations.is_empty() {
        return Ok(());
    }
    let scene = import.engine.active_scene()?;
    let number = |import: &Import, path: &str, default: f64| {
        import.engine.get_json(scene, path).ok().and_then(|v| v.as_f64()).unwrap_or(default)
    };
    let fps = number(import, "render.fps", 24.) * number(import, "render.fps_base", 1.);
    let start = number(import, "frame_start", 1.) as i32;
    let mut used = HashSet::new();
    let names: Vec<String> = animations.iter().enumerate()
        .map(|(i, a)| {
            let wanted = a["name"].as_str().filter(|n| !n.is_empty())
                .map_or_else(|| format!("Anim_{i}"), str::to_owned);
            let mut name = wanted.clone();
            let mut number = 0;
            while used.contains(&name) {
                number += 1;
                name = format!("{wanted}.{number:03}");
            }
            used.insert(name.clone());
            name
        })
        .collect();
    // The action each animated ID ends up playing: the first animation's, if it moves it.
    let mut playing: HashMap<Handle, Option<(Handle, i32)>> = HashMap::new();
    // NLA tracks stack bottom to top, so the first animation goes last.
    for (index, animation) in animations.iter().enumerate().rev() {
        #[cfg(feature = "script")]
        if crate::native_script_ops::budget_expired() {
            return Err(ShimError::invalid("import timed out (timeout_ms budget exceeded)"));
        }
        let name = &names[index];
        let mut take = Take::default();
        let mut channels: HashMap<usize, Vec<&Value>> = HashMap::new();
        for channel in animation["channels"].as_array().into_iter().flatten() {
            if let Some(node) = channel["target"]["node"].as_u64() {
                channels.entry(node as usize).or_default().push(channel);
            }
        }
        for id in 0..import.tree.nodes.len() {
            if let Some(node) = import.tree.get(id).node {
                for channel in channels.get(&node).into_iter().flatten() {
                    node_channel(import, &mut take, name, fps, animation, channel, id)?;
                }
            }
            weights(import, &mut take, name, fps, animation, id)?;
        }
        super::pointer::channels(import, &mut take, name, fps, index, animation)?;
        let Some((action, _)) = take.action else { continue };
        for owner in take.stash {
            let Some(&(slot, _)) = take.slots.get(&owner) else { continue };
            let adt = import.engine.animation_data_create(owner)?;
            // The new strip takes the slot the data-block last played.
            import.engine.bind_action(owner, Some((action, slot)))?;
            let track = import.engine.nla_track_new(adt, None)?;
            import.engine.set_str(track, "name", name)?;
            let action_name = import.engine.value(action)?.id_name().to_owned();
            import.engine.nla_strip_try_new(track, &action_name, start, action)?;
            import.engine.set_json(track, "lock", json!(true))?;
            import.engine.set_json(track, "mute", json!(true))?;
            let first = playing.entry(owner).or_insert(None);
            if index == 0 {
                *first = Some((action, slot));
            }
        }
    }
    for (owner, action) in playing {
        import.engine.bind_action(owner, action)?;
    }
    Ok(())
}

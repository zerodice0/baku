//! `fbx_animations`: actions, NLA strips and the scene sampled into curves and
//! simplified as `AnimationCurveNodeWrapper` does.

use super::Settings;
use super::document::{CameraData, ShapeData};
use super::math::{degrees, dvec};
use super::mesh::MeshStore;
use super::scene::{ARMATURE, Tag, Wrappers, instances};
use ba_core::dom::{Handle, Kind, NativeEngine, Result, ShimError};
use std::collections::HashMap;

/// FBX ticks per second.
pub(super) const KTIME: f64 = 46_186_158_000.0;

pub(super) struct Curve {
    pub item: String,
    pub key: String,
    pub default: f64,
    pub times: Vec<i64>,
    pub values: Vec<f64>,
}

pub(super) struct CurveNode {
    pub property: String,
    pub key: String,
    pub name: String,
    pub curves: Vec<Curve>,
}

pub(super) struct Take {
    pub key: String,
    pub layer: String,
    pub name: String,
    pub start: f64,
    pub end: f64,
    /// Animated element keys and their curve nodes.
    pub elements: Vec<(String, Vec<CurveNode>)>,
}

/// One `(element, property)` a set of channels is written to.
struct Group {
    element: String,
    property: String,
    name: String,
    items: Vec<String>,
}

struct Channels {
    groups: Vec<Group>,
    force_keying: bool,
    defaults: Vec<f64>,
    values: Vec<Vec<f64>>,
}

impl Channels {
    fn new(element: String, property: &str, name: &str, items: &[&str], force_keying: bool, defaults: &[f64]) -> Self {
        let group = Group {
            element,
            property: property.to_owned(),
            name: name.to_owned(),
            items: items.iter().map(|&s| s.to_owned()).collect(),
        };
        Self { groups: vec![group], force_keying, defaults: defaults.to_vec(), values: vec![Vec::new(); items.len()] }
    }

    /// `simplify`: which samples to write, or `None` for no channel at all.
    fn simplify(&self, factor: f64, force_keep: bool, force_startend: bool) -> Option<Vec<Vec<bool>>> {
        if self.values.first().is_none_or(Vec::is_empty) {
            return None;
        }
        if factor == 0.0 {
            return Some(self.values.iter().map(|v| vec![true; v.len()]).collect());
        }
        let relative = factor * 1.0e-3;
        let differs = |a: f64, b: f64| (a - b).abs() > relative * (a.abs() + b.abs()).max(0.1);
        let mut masks: Vec<Vec<bool>> = self
            .values
            .iter()
            .map(|values| {
                let mut mask = vec![false; values.len()];
                for i in 1..values.len() {
                    if differs(values[i], values[i - 1]) {
                        mask[i - 1] = true;
                        mask[i] = true;
                    }
                }
                let mut last = 0;
                for i in 1..values.len() {
                    if mask[i] {
                        last = i;
                    } else if values[i] != values[i - 1] && differs(values[i], values[last]) {
                        mask[i] = true;
                        last = i;
                    }
                }
                mask
            })
            .collect();
        let any: Vec<bool> = masks.iter().map(|m| m.contains(&true)).collect();
        let key_all = self.force_keying || force_keep && !any.contains(&true);
        if force_startend {
            for (mask, any) in masks.iter_mut().zip(any) {
                if key_all || any {
                    if let Some(first) = mask.first_mut() {
                        *first = true;
                    }
                    if let Some(last) = mask.last_mut() {
                        *last = true;
                    }
                }
            }
        }
        masks.iter().any(|m| m.contains(&true)).then_some(masks)
    }
}

/// What the bake samples besides object transforms.
pub(super) struct Inputs<'a> {
    pub settings: &'a Settings,
    pub store: &'a MeshStore,
    pub shapes: &'a [ShapeData],
    pub cameras: &'a [CameraData],
    pub scene_name: &'a str,
    pub fps: f64,
}

/// `fbx_animations_do`: one stack sampled over `[start, end]`.
#[allow(clippy::too_many_arguments)]
fn bake(
    engine: &mut NativeEngine,
    wrappers: &mut Wrappers,
    inputs: &Inputs<'_>,
    reference: Option<(&str, &str)>,
    start: f64,
    end: f64,
    start_zero: bool,
    objects: Option<usize>,
    force_keep: bool,
    activate: &dyn Fn(&mut NativeEngine) -> Result<()>,
    warnings: &mut Vec<String>,
) -> Result<Option<Take>> {
    let settings = inputs.settings;
    let step = settings.bake_step;
    if !start.is_finite() || !end.is_finite() || start < -1_048_574.0 || end > 1_048_574.0 {
        return Err(ShimError::range("animation frame range outside scene limits"));
    }
    let force_startend = settings.bake_force_startend;
    let list: Vec<usize> = match objects {
        Some(w) => {
            let mut list = vec![w];
            if wrappers.ty(w) == Some(ARMATURE) {
                let object = wrappers.list[w].object;
                for bone in 0..wrappers.bones(engine, object)?.len() {
                    let bone = wrappers.wrap_bone(engine, object, bone)?;
                    if wrappers.contains(bone) {
                        list.push(bone);
                    }
                }
            }
            list.extend(
                wrappers
                    .exported
                    .iter()
                    .copied()
                    .filter(|&d| matches!(wrappers.list[d].tag, Tag::Dupli { instancer } if instancer == w)),
            );
            list
        }
        None => wrappers.exported.clone(),
    };
    let list: Vec<usize> = list.into_iter().filter(|&w| !wrappers.list[w].parented_to_armature).collect();
    let has_duplis = list.iter().any(|&w| matches!(wrappers.list[w].tag, Tag::Dupli { .. }));

    wrappers.clear_frame();
    let mut channels = Vec::new();
    let mut previous = Vec::with_capacity(list.len());
    for &w in &list {
        let (location, rotation, scale, _) = wrappers.transform(engine, settings, w, None)?;
        let force = settings.bake_simplify == 0.0 || wrappers.is_bone(w) && settings.bake_all_bones;
        let key = wrappers.list[w].key.clone();
        for (property, name, defaults) in [
            ("Lcl Translation", "T", dvec(location)),
            ("Lcl Rotation", "R", rotation.map(degrees)),
            ("Lcl Scaling", "S", dvec(scale)),
        ] {
            channels.push(Channels::new(key.clone(), property, name, &["X", "Y", "Z"], force, &defaults));
        }
        previous.push(rotation);
    }
    let force = settings.bake_simplify == 0.0;
    let mut shapes = Vec::new();
    for data in inputs.shapes {
        let mesh = &inputs.store.meshes[data.mesh];
        if !mesh.keys.as_ref().is_some_and(|keys| keys.relative) {
            continue;
        }
        for shape in &data.shapes {
            let mut channel = Channels::new(shape.channel.clone(), "DeformPercent", "DeformPercent", &["DeformPercent"], force, &[0.0]);
            // The shape's value is also written as a property of the geometry.
            channel.groups.push(Group {
                element: mesh.key(),
                property: shape.name.clone(),
                name: shape.name.clone(),
                items: vec![shape.name.clone()],
            });
            shapes.push((channels.len(), data.mesh, shape.block));
            channels.push(channel);
        }
    }
    let mut cameras = Vec::new();
    for camera in inputs.cameras {
        let value = engine.value(camera.data)?;
        let defaults = [f64::from(value.float("lens")), f64::from(value.float("dof.focus_distance"))];
        cameras.push((channels.len(), camera.data));
        channels.push(Channels::new(camera.key.clone(), "FocalLength", "FocalLength", &["FocalLength"], force, &defaults[..1]));
        channels.push(Channels::new(
            camera.key.clone(),
            "FocusDistance",
            "FocusDistance",
            &["FocusDistance"],
            force,
            &defaults[1..],
        ));
    }

    // The initial values above are the document's state before the take's
    // action or strip plays, as Blender reads them before evaluating it.
    activate(engine)?;
    // `np.arange(start, nextafter(end, inf), step)`.
    let count = ((end.next_up() - start) / step).ceil().max(0.0) as usize;
    let mut times = Vec::new();
    times.try_reserve_exact(count).map_err(|_| ShimError::range("too many animation samples"))?;
    for index in 0..count {
        let current = start + index as f64 * step;
        let mut whole = current.trunc();
        let mut sub = (current - whole) as f32;
        if sub < 0.0 {
            whole -= 1.0;
            sub += 1.0;
        }
        engine.frame_set_subframe(whole as i32, sub.min(1.0))?;
        wrappers.clear_frame();
        if has_duplis {
            let found = instances(engine, warnings)?;
            for &w in &list {
                let Tag::Dupli { instancer } = wrappers.list[w].tag else { continue };
                let handle = wrappers.objects[wrappers.list[instancer].object].handle;
                for instance in found.get(&handle.old()).into_iter().flatten() {
                    // Wrapping again records the instance's matrix of this frame.
                    wrappers.wrap_instance(engine, instancer, instance)?;
                }
            }
        }
        for (slot, &w) in list.iter().enumerate() {
            let (location, rotation, scale, _) = wrappers.transform(engine, settings, w, Some(previous[slot]))?;
            previous[slot] = rotation;
            let rows = [dvec(location), rotation.map(f64::from).map(f64::to_degrees), dvec(scale)];
            for (channel, row) in channels[slot * 3..slot * 3 + 3].iter_mut().zip(rows) {
                for (values, v) in channel.values.iter_mut().zip(row) {
                    values.push(v);
                }
            }
        }
        // A mesh's channels follow each other; its weights are read once.
        let mut weights: Option<(usize, Vec<f32>)> = None;
        for &(at, mesh, block) in &shapes {
            let Some(keys) = &inputs.store.meshes[mesh].keys else { continue };
            let value = if keys.copied || keys.source.blocks.get(block).is_some_and(|source| source.muted) {
                keys.blocks[block].value
            } else {
                if weights.as_ref().is_none_or(|(of, _)| *of != mesh) {
                    weights = Some((mesh, engine.evaluated_shape_weights(&keys.source, warnings)?));
                }
                weights.as_ref().and_then(|(_, values)| values.get(block)).copied().unwrap_or(0.0)
            };
            channels[at].values[0].push(f64::from(value) * 100.0);
        }
        for &(at, data) in &cameras {
            let value = engine.evaluated_value(data)?;
            let (lens, focus) = (f64::from(value.float("lens")), f64::from(value.float("dof.focus_distance")));
            channels[at].values[0].push(lens);
            channels[at + 1].values[0].push(focus * (1000.0 * settings.global_scale));
        }
        let time = if start_zero { current - start } else { current };
        times.push((time / inputs.fps * KTIME) as i64);
    }

    let base = match reference {
        Some((key, _)) => format!("Scene#{}|{key}", inputs.scene_name),
        None => format!("Scene#{}", inputs.scene_name),
    };
    let mut elements: Vec<(String, Vec<CurveNode>)> = Vec::new();
    let mut element_at: HashMap<String, usize> = HashMap::new();
    for channel in &channels {
        let Some(masks) = channel.simplify(settings.bake_simplify, force_keep, force_startend) else { continue };
        for group in &channel.groups {
            let curves = group
                .items
                .iter()
                .zip(&channel.values)
                .zip(&masks)
                .zip(&channel.defaults)
                .map(|(((item, values), mask), &default)| {
                    let item = format!("d|{item}");
                    Curve {
                        key: format!("{base}|{}|{}|{item}|AnimCurve", group.element, group.property),
                        item,
                        default,
                        times: times.iter().zip(mask).filter(|(_, keep)| **keep).map(|(&t, _)| t).collect(),
                        values: values.iter().zip(mask).filter(|(_, keep)| **keep).map(|(&v, _)| v).collect(),
                    }
                })
                .collect();
            let node = CurveNode {
                property: group.property.clone(),
                key: format!("{base}|{}|{}|AnimCurveNode", group.element, group.property),
                name: group.name.clone(),
                curves,
            };
            let at = *element_at.entry(group.element.clone()).or_insert_with(|| {
                elements.push((group.element.clone(), Vec::new()));
                elements.len() - 1
            });
            match elements[at].1.iter_mut().find(|n| n.property == node.property) {
                Some(existing) => *existing = node,
                None => elements[at].1.push(node),
            }
        }
    }
    if elements.is_empty() {
        return Ok(None);
    }
    let (start, end) = if start_zero { (0.0, end - start) } else { (start, end) };
    Ok(Some(Take {
        key: format!("{base}|AnimStack"),
        layer: format!("{base}|AnimLayer"),
        name: reference.map_or_else(|| inputs.scene_name.to_owned(), |(_, name)| name.to_owned()),
        start,
        end,
        elements,
    }))
}

struct Strip {
    handle: Handle,
    name: String,
    start: f64,
    end: f64,
}

struct Animated {
    wrapper: usize,
    handle: Handle,
    adt: Handle,
    tweak: bool,
}

/// The exported objects that have animation data.
fn animated_objects(engine: &NativeEngine, wrappers: &Wrappers) -> Result<Vec<Animated>> {
    let mut out = Vec::new();
    for &w in &wrappers.exported {
        if wrappers.list[w].tag != Tag::Object {
            continue;
        }
        let handle = wrappers.objects[wrappers.list[w].object].handle;
        let Some(adt) = engine.ptr(handle, "adt")? else { continue };
        let tweak = engine.get_json(adt, "use_tweak_mode")?.as_bool().unwrap_or(false);
        out.push(Animated { wrapper: w, handle, adt, tweak });
    }
    Ok(out)
}

/// The first channel bag slot of `action` whose curves all resolve on `owner`.
fn action_slot(engine: &NativeEngine, owner: Handle, action: &ba_blend::rig::Action) -> Option<i32> {
    let resolves = |curve: &ba_blend::rig::FCurve| {
        if curve.array_index > 0 {
            engine.operator_path_get(owner, &format!("{}[{}]", curve.path(), curve.array_index)).is_ok()
        } else {
            engine.operator_path_get(owner, curve.path()).is_ok()
        }
    };
    action
        .channelbags()
        .find(|bag| !bag.fcurves.is_empty() && bag.fcurves.iter().all(resolves))
        .map(|bag| bag.slot_handle)
}

fn action_range(engine: &NativeEngine, handle: Handle, action: &ba_blend::rig::Action) -> Result<[f64; 2]> {
    if engine.get_json(handle, "use_frame_range")?.as_bool() == Some(true) {
        return Ok([action.frame_start.into(), action.frame_end.into()]);
    }
    let mut frames = action.all_fcurves().flat_map(|curve| curve.keys().iter().map(|key| f64::from(key.frame)));
    let Some(first) = frames.next() else { return Ok([0.0; 2]) };
    Ok(frames.fold([first; 2], |[lo, hi], frame| [lo.min(frame), hi.max(frame)]))
}

/// `fbx_animations`. The document is left as it was.
pub(super) fn collect(
    engine: &mut NativeEngine,
    wrappers: &mut Wrappers,
    inputs: &Inputs<'_>,
    scene_range: [f64; 2],
    warnings: &mut Vec<String>,
) -> Result<Vec<Take>> {
    let settings = inputs.settings;
    let original = engine.checkpoint();
    let result = (|| -> Result<Vec<Take>> {
        let mut takes = Vec::new();
        if settings.bake_nla {
            let owners = animated_objects(engine, wrappers)?;
            let mut strips = Vec::new();
            for owner in &owners {
                for track in engine.collection_items(owner.adt, "nla_tracks")? {
                    if engine.get_json(track, "mute")? == true {
                        continue;
                    }
                    for handle in engine.collection_items(track, "strips")? {
                        if engine.get_json(handle, "mute")? == true {
                            continue;
                        }
                        let number = |name: &str| -> Result<f64> {
                            engine.get_json(handle, name)?.as_f64().ok_or_else(|| ShimError::missing(name))
                        };
                        let start = number("frame_start")?;
                        let end = number("frame_end")?;
                        strips.push(Strip { handle, name: engine.value(handle)?.string("name").to_owned(), start, end });
                    }
                }
            }
            if !strips.is_empty() {
                for owner in &owners {
                    if owner.tweak {
                        engine.set_json(owner.adt, "use_tweak_mode", false.into())?;
                    }
                    // The active action would override the strips.
                    engine.bind_action(owner.handle, None)?;
                }
                for strip in &strips {
                    engine.set_json(strip.handle, "mute", true.into())?;
                }
                for (index, strip) in strips.iter().enumerate() {
                    let key = format!("Strip#{index}#{}", strip.name);
                    let take = bake(
                        engine,
                        wrappers,
                        inputs,
                        Some((&key, &strip.name)),
                        strip.start,
                        strip.end,
                        true,
                        None,
                        true,
                        &|engine| engine.set_json(strip.handle, "mute", false.into()),
                        warnings,
                    )?;
                    takes.extend(take);
                    engine.set_json(strip.handle, "mute", true.into())?;
                }
                engine.restore(&original)?;
                wrappers.clear_frame();
            }
        }
        if settings.bake_all_actions {
            let mut actions = Vec::new();
            for handle in engine.items(Kind::Action) {
                if let Some(action) = ba_blend::rig::action(engine.value(handle)?) {
                    actions.push((engine.value(handle)?.id_name().to_owned(), handle, action));
                }
            }
            actions.sort_by(|a, b| a.0.cmp(&b.0));
            for owner in animated_objects(engine, wrappers)? {
                if owner.tweak {
                    continue;
                }
                let name = engine.value(owner.handle)?.id_name().to_owned();
                let active = engine.bound_action(owner.handle)?;
                for (action_name, handle, action) in &actions {
                    let slot = match active {
                        Some((current, slot)) if current == *handle => (slot != 0).then_some(slot),
                        _ => action_slot(engine, owner.handle, action),
                    };
                    let Some(slot) = slot else { continue };
                    let [start, end] = action_range(engine, *handle, action)?;
                    let label = format!("{name}|{action_name}");
                    let take = bake(
                        engine,
                        wrappers,
                        inputs,
                        Some((&label, &label)),
                        start,
                        end,
                        true,
                        Some(owner.wrapper),
                        true,
                        &|engine| engine.bind_action(owner.handle, Some((*handle, slot))),
                        warnings,
                    )?;
                    takes.extend(take);
                    engine.restore(&original)?;
                    wrappers.clear_frame();
                }
            }
        }
        if !settings.bake_nla && !settings.bake_all_actions {
            let [start, end] = scene_range;
            takes.extend(bake(engine, wrappers, inputs, None, start, end, false, None, false, &|_| Ok(()), warnings)?);
        }
        Ok(takes)
    })();
    engine.restore(&original)?;
    wrappers.clear_frame();
    result
}

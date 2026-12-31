//! Export keyed clips without evaluating the scene graph at every key.
use super::{Channels, Writer, decompose, matrix};
use crate::native_assets_ops::{deform::Deformations, failed, scene::ObjectIndex};
use ba_anim::{armature::Transform, binding::apply_transform, fcurve};
use ba_blend::{Value, rig::{Action, FCurve, NlaStrip}, shape::ShapeKeys};
use ba_core::dom::{Handle, NativeEngine};
use ba_protocol::CommandError;
use ba_scene_graph::Id;
use glam::{DMat4, DQuat, DVec3, Mat4, Quat, Vec3};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::native_assets_ops) enum AnimationMode {
    Actions,
    ActiveActions,
    NlaTracks,
    Scene,
}

// Each output accessor shares an input with all channels with the same timeline,
// including channels in different actions on the same rig.
pub(super) struct Clips {
    owners: Vec<Owner>,
    actions: Vec<Action>,
    by_action: HashMap<u64, usize>,
    input_cache: HashMap<Vec<u32>, usize>,
    fps: f64,
    /// Blender's `export_force_sampling`: sample curves per frame and name clips after their action.
    sampled: bool,
}

#[derive(Default)]
pub(super) struct Clip {
    channels: Channels,
    targets: HashSet<(usize, &'static str)>,
}

impl Clip {
    pub(super) fn finish(self, name: &str, writer: &mut Writer<'_>) -> bool {
        self.channels.finish(name, writer)
    }

    fn channel(
        &mut self, writer: &mut Writer<'_>, cache: &mut HashMap<Vec<u32>, usize>,
        node: usize, path: &'static str, kind: &str, times: &[f32], values: &[f32], interp: Interpolation,
    ) {
        if times.is_empty() || !self.targets.insert((node, path)) {
            return;
        }
        let bits = times.iter().map(|t| t.to_bits()).collect::<Vec<_>>();
        let input = *cache.entry(bits).or_insert_with(|| writer.accessor(times, "SCALAR", true));
        let output = writer.accessor(values, kind, false);
        self.channels.push(input, output, json!({"node": node, "path": path}), interp.name());
    }
}

fn export_error(error: impl std::fmt::Display) -> CommandError {
    failed(format!("glTF animation export failed: {error}"))
}

struct Owner {
    handle: Handle,
    name: String,
    aliases: Vec<String>,
    active: Option<(u64, i32)>,
    stashed: HashSet<(u64, i32)>,
    evaluated_nla: bool,
    targets: Vec<Target>,
}

struct MorphBlock {
    path: String,
    base: f32,
    limits: (f32, f32),
    muted: bool,
}

enum ShapeChannels {
    Relative(Vec<MorphBlock>),
    Absolute(ShapeKeys, Vec<usize>),
}

struct Morph {
    node: usize,
    shapes: ShapeChannels,
}

struct TransformTarget {
    node: usize,
    base: Transform,
    delta: Option<Transform>,
    before: DMat4,
    after: DMat4,
    matrix_node: bool,
}

enum Target {
    Object(TransformTarget),
    Bone(String, TransformTarget),
    Morph(Morph),
}

fn with_owner<'a>(
    engine: &NativeEngine, owners: &'a mut Vec<Owner>, index: &mut HashMap<Handle, usize>, handle: Handle,
) -> Result<&'a mut Owner, CommandError> {
    let slot = match index.entry(handle) {
        std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
        std::collections::hash_map::Entry::Vacant(entry) => {
            let value = engine.value(handle)?;
            let anim = ba_blend::rig::anim_data(value);
            let active = anim.as_ref().filter(|a| a.action != 0).map(|a| (a.action, a.slot_handle));
            let stashed = anim.as_ref().into_iter().flat_map(|a| &a.tracks)
                .flat_map(|t| &t.strips).filter(|s| s.action != 0)
                .map(|s| (s.action, s.slot_handle)).collect();
            let slot = owners.len();
            let evaluated_nla = value.ptr("parent") != 0 || value.ptr("constraints.first") != 0
                || value.follow("adt").is_some_and(|adt| adt.ptr("drivers.first") != 0);
            owners.push(Owner {
                handle, active, stashed, evaluated_nla, name: value.id_name().to_owned(),
                aliases: Vec::new(), targets: Vec::new(),
            });
            *entry.insert(slot)
        }
    };
    Ok(&mut owners[slot])
}

fn raw_vec<const N: usize>(value: Value<'_>, field: &str, default: [f32; N]) -> [f32; N] {
    value.field(field).map_or(default, |field| field.floats(""))
}

fn object_basis(value: Value<'_>, delta: bool) -> Transform {
    let rotation_mode = value.field("rotmode").map_or(1, |mode| mode.int("") as i32);
    let [w, x, y, z] = raw_vec(value, if delta { "dquat" } else { "quat" }, [1., 0., 0., 0.]);
    let scale = if delta { "dscale" } else if value.field("scale").is_some() { "scale" } else { "size" };
    Transform {
        location: raw_vec(value, if delta { "dloc" } else { "loc" }, [0.; 3]).into(),
        scale: raw_vec(value, scale, [1.; 3]).into(),
        rotation_mode,
        rotation_euler: raw_vec(value, if delta { "drot" } else { "rot" }, [0.; 3]).into(),
        rotation_quaternion: Quat::from_xyzw(x, y, z, w),
        axis: raw_vec(value, if delta { "drotAxis" } else { "rotAxis" }, [0., 1., 0.]).into(),
        angle: value.float(if delta { "drotAngle" } else { "rotAngle" }),
    }
}

fn raw_world(value: Value<'_>, evaluated: &HashMap<u64, DMat4>, parents: &mut HashSet<u64>) -> DMat4 {
    if let Some(&world) = evaluated.get(&value.old()) {
        return world;
    }
    let local = Mat4::from_cols_array_2d(&ba_blend::scene::local_matrix(value)).as_dmat4();
    if !parents.insert(value.old()) {
        return local;
    }
    value.follow("parent").map_or(local, |parent| {
        raw_world(parent, evaluated, parents)
            * Mat4::from_cols_array_2d(&ba_blend::scene::read_parent_inverse(value)).as_dmat4()
            * local
    })
}

impl Clips {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        engine: &NativeEngine, objects: &ObjectIndex, doc: &Json, deform: &Deformations,
        mesh_nodes: &[(usize, Id)], node_ids: &[Id], rig_nodes: &[usize], axes: DMat4,
        sampled: bool,
    ) -> Result<Self, CommandError> {
        let mut owners = Vec::new();
        let mut index = HashMap::new();
        let snapshot = engine.snapshot();
        let evaluated = ba_core::scene::entities(&snapshot).filter_map(|e| {
            let name = super::super::scene::resource_name(snapshot.bytes(e.name))?;
            Some((objects.get(&name)?.old(), matrix(&e.transform)))
        }).collect::<HashMap<_, _>>();
        let from_object = |value: Value<'_>, node, after, matrix_node| {
            let mut parents = HashSet::new();
            let before = value.follow("parent").map_or(axes, |parent| {
                axes * raw_world(parent, &evaluated, &mut parents)
                    * Mat4::from_cols_array_2d(&ba_blend::scene::read_parent_inverse(value)).as_dmat4()
            });
            Target::Object(TransformTarget {
                node, before, after, matrix_node,
                base: object_basis(value, false), delta: Some(object_basis(value, true)),
            })
        };
        for (node, &id) in node_ids.iter().enumerate() {
            let data = &doc["nodes"][node];
            if data.get("skin").is_some() {
                continue;
            }
            let Some(handle) = data["name"].as_str().and_then(|name| objects.get(name)) else { continue };
            let Some(entity) = snapshot.entity(id) else { continue };
            let after = if data.get("mesh").is_none() { DMat4::IDENTITY }
                else if deform.meshes.contains_key(&id) { (axes * matrix(&entity.transform)).inverse() }
                else { axes.transpose() };
            let target = from_object(engine.value(handle)?, node, after, data.get("matrix").is_some());
            with_owner(engine, &mut owners, &mut index, handle)?.targets.push(target);
        }
        for (rig_index, (rig, &node)) in deform.rigs.iter().zip(rig_nodes).enumerate() {
            let loose = deform.is_loose(rig_index);
            let after = if loose { axes.transpose() } else { DMat4::IDENTITY };
            let Some(handle) = objects.get(&rig.name) else { continue };
            let object = engine.value(handle)?;
            let owner = with_owner(engine, &mut owners, &mut index, handle)?;
            if let Some(data) = object.follow("data") {
                if data.int("flag") & 1 != 0 { // ARM_RESTPOS
                    owner.targets.push(from_object(object, node, after, false));
                    continue;
                }
                owner.aliases.push(data.id_name().to_owned());
            }
            owner.targets.push(from_object(object, node, after, false));
            let pose = ba_blend::pose::pose(object).map_err(export_error)?;
            owner.evaluated_nla |= pose.as_ref().is_some_and(|p| p.channels.iter().any(|c| !c.constraints.is_empty()));
            let channels = pose.as_ref().into_iter().flat_map(|pose| &pose.channels)
                .map(|channel| (channel.name.as_str(), channel)).collect::<HashMap<_, _>>();
            for (joint, bone) in rig.joints.iter().enumerate() {
                let Some(channel) = channels.get(bone.name.as_str()) else { continue };
                let parent = bone.parent.map_or(rig.world, |p| rig.joints[p].rest);
                let before = parent.as_dmat4().inverse() * bone.rest.as_dmat4();
                let before = if loose && bone.parent.is_none() { axes * before } else { before };
                owner.targets.push(Target::Bone(bone.name.clone(), TransformTarget {
                    node: node + 1 + joint, before,
                    after: DMat4::IDENTITY, matrix_node: false,
                    base: Transform::from_channel(channel), delta: None,
                }));
            }
        }
        for &(node, id) in mesh_nodes {
            let mesh = &deform.meshes[&id];
            let Some((keys, indices)) = mesh.shape_animation() else { continue };
            let Some(object) = objects.get(&mesh.name) else { continue };
            let Some(data) = engine.ptr(object, "data")? else { continue };
            let Some(key) = engine.ptr(data, "key")? else { continue };
            let shapes = if keys.relative {
                ShapeChannels::Relative(indices.iter().zip(&mesh.morphs).map(|(&index, morph)| {
                    let block = &keys.blocks[index];
                    let (min, max) = (block.slider_min, block.slider_max);
                    MorphBlock {
                        path: escaped(&block.name).into_owned(),
                        base: morph.weight,
                        limits: if min == 0. && max == 0. { (0., 1.) } else { (min, max) },
                        muted: block.muted,
                    }
                }).collect())
            } else {
                // Bind evaluation has already discarded the key position arrays.
                ShapeChannels::Absolute(keys.clone(), indices.to_vec())
            };
            let owner = with_owner(engine, &mut owners, &mut index, key)?;
            owner.aliases.push(mesh.name.clone());
            owner.aliases.push(format!("{}_Key", mesh.name));
            owner.targets.push(Target::Morph(Morph { node, shapes }));
        }
        let actions = engine.document().actions().collect::<Vec<_>>();
        let by_action = actions.iter().enumerate().map(|(index, action)| (action.old, index)).collect();
        let fps = super::fps(engine)?;
        Ok(Self { owners, actions, by_action, input_cache: HashMap::new(), fps: if fps.is_finite() && fps > 0. { fps } else { 24. }, sampled })
    }

    pub(super) fn supports_strip(&self, owner: Handle, strip: &NlaStrip) -> bool {
        self.by_action.contains_key(&strip.action)
            && self.owners.iter().any(|entry| entry.handle == owner && !entry.evaluated_nla)
    }

    pub(super) fn strip(
        &mut self, owner: Handle, strip: &NlaStrip, origin: f32, writer: &mut Writer<'_>,
        clip: &mut Clip, warnings: &mut Vec<String>,
    ) -> Result<(), CommandError> {
        let Some(&index) = self.by_action.get(&strip.action) else { return Ok(()) };
        let Some(owner) = self.owners.iter().find(|entry| entry.handle == owner) else { return Ok(()) };
        let action = &self.actions[index];
        let curves = bound_curves(action, strip.slot_handle);
        let timing = Timing::strip(strip, origin, self.fps, self.sampled);
        emit(owner, &curves, timing, writer, &mut self.input_cache, clip, warnings)
    }

    fn action_label(&self, name: &str) -> String {
        let owners = self.owners.iter().flat_map(|owner| std::iter::once(&owner.name).chain(&owner.aliases));
        let mut prefix: Option<&str> = None;
        let mut auto = false;
        for owner in owners.filter(|name| !name.is_empty()) {
            if let Some(label) = name.strip_suffix(owner.as_str()).and_then(|label| label.strip_suffix('_'))
                && !label.is_empty() && prefix.is_none_or(|p| label.len() < p.len())
            {
                prefix = Some(label);
            }
            auto |= name.strip_prefix(owner.as_str()).and_then(|tail| tail.strip_prefix("Action"))
                .is_some_and(|tail| tail.is_empty() || tail.starts_with('.'));
        }
        prefix.unwrap_or(if auto || name.is_empty() { "Animation" } else { name }).to_owned()
    }

    fn write(
        &mut self, writer: &mut Writer<'_>, mode: AnimationMode, range: Option<(i64, i64)>,
        warnings: &mut Vec<String>,
    ) -> Result<bool, CommandError> {
        let mut written = false;
        let mut groups = Vec::<(String, Vec<usize>)>::new();
        let mut names = HashMap::new();
        for (index, action) in self.actions.iter().enumerate() {
            let name = if mode == AnimationMode::Actions && !self.sampled { self.action_label(&action.name) } else { action.name.clone() };
            let group = *names.entry(name.clone()).or_insert_with(|| {
                groups.push((name, Vec::new()));
                groups.len() - 1
            });
            groups[group].1.push(index);
        }
        for (label, indices) in groups {
            let mut clip = Clip::default();
            let origin = range.map_or_else(|| indices.iter().flat_map(|&i| self.actions[i].all_fcurves())
                .flat_map(|c| &c.keyframes).map(|k| k.frame).fold(0., f32::min), |r| (r.0 as f32).min(0.));
            let timing = Timing { range: range.map(|(a, b)| (a as f32, b as f32)), frame0: 0., time0: 0., scale: 1., origin, fps: self.fps, sampled: self.sampled };
            for index in indices {
                let action = &self.actions[index];
                if mode == AnimationMode::ActiveActions {
                    for owner in &self.owners {
                        let Some((old, slot)) = owner.active else { continue };
                        if old == action.old {
                            emit(owner, &bound_curves(action, slot), timing, writer, &mut self.input_cache, &mut clip, warnings)?;
                        }
                    }
                    continue;
                }
                let slots = action.channelbags().map(|bag| bag.slot_handle)
                    .chain((!action.fcurves.is_empty()).then_some(0)).collect::<std::collections::BTreeSet<_>>();
                for slot in slots {
                    let curves = bound_curves(action, slot);
                    let slot_name = action.slot(slot).map_or("", |slot| slot.identifier());
                    let owner_name = slot_name.get(2..).unwrap_or("");
                    let mut best = None;
                    let mut compatible = 0;
                    let mut bound = false;
                    for owner in &self.owners {
                        if !owner.targets.iter().any(|target| target.has_curves(&curves)) { continue; }
                        compatible += 1;
                        if owner.active.is_some_and(|(old, current)| old == action.old && (slot == 0 || slot == current))
                            || owner.stashed.contains(&(action.old, slot))
                        {
                            emit(owner, &curves, timing, writer, &mut self.input_cache, &mut clip, warnings)?;
                            bound = true;
                            continue;
                        }
                        let names = std::iter::once(&owner.name).chain(&owner.aliases);
                        let score = names.map(|name| {
                            if name.is_empty() { 0 }
                            else if name == owner_name { 2 }
                            else if action.name.strip_suffix(name.as_str()).is_some_and(|prefix| prefix.ends_with('_')) { 1 }
                            else { 0 }
                        }).max().unwrap_or(0);
                        if best.is_none_or(|(_, prior)| score > prior) {
                            best = Some((owner, score));
                        }
                    }
                    if !bound && let Some((owner, score)) = best
                        && (score > 0 || (owner_name.is_empty() && compatible == 1)
                            || owner.targets.iter().any(|t| !matches!(t, Target::Object(_)) && t.has_curves(&curves)))
                    {
                        emit(owner, &curves, timing, writer, &mut self.input_cache, &mut clip, warnings)?;
                    }
                }
            }
            written |= clip.finish(&label, writer);
        }
        Ok(written)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn write_actions(
    engine: &NativeEngine, objects: &ObjectIndex, writer: &mut Writer<'_>, deform: &Deformations,
    mesh_nodes: &[(usize, Id)], node_ids: &[Id], rig_nodes: &[usize], axes: DMat4,
    mode: AnimationMode, sampled: bool, range: Option<(i64, i64)>, warnings: &mut Vec<String>,
) -> Result<bool, CommandError> {
    let mut clips = Clips::new(engine, objects, writer.json, deform, mesh_nodes, node_ids, rig_nodes, axes, sampled)?;
    clips.write(writer, mode, range, warnings)
}

type TransformCurves<'a> = Vec<(&'a str, &'a FCurve)>;

#[derive(Default)]
struct Curves<'a> {
    object: TransformCurves<'a>,
    bones: HashMap<&'a str, TransformCurves<'a>>,
    morphs: HashMap<&'a str, &'a FCurve>,
    absolute_time: Option<&'a FCurve>,
}

fn bound_curves(action: &Action, slot: i32) -> Curves<'_> {
    let slot = if action.slot(slot).is_some() || action.slots.len() != 1 || (slot == 0 && !action.fcurves.is_empty()) {
        slot
    } else {
        action.slots[0].handle
    };
    let mut unique = BTreeMap::new();
    let legacy = action.layers.is_empty() || slot == 0;
    for curve in action.fcurves.iter().filter(|_| legacy).chain(action.slot_fcurves(slot)) {
        if curve.flag & ((1 << 4) | (1 << 10)) == 0 && fcurve::can_evaluate(curve) {
            unique.insert((curve.path(), curve.array_index), curve);
        }
    }
    let mut indexed = Curves::default();
    for ((path, index), curve) in unique {
        if curve_group(path).is_some() {
            indexed.object.push((path, curve));
        } else if let Some((name, property)) = path.strip_prefix(r#"pose.bones[""#)
            .and_then(|rest| rest.rsplit_once(r#""]."#))
            && curve_group(property).is_some()
        {
            indexed.bones.entry(name).or_default().push((property, curve));
        } else if matches!(index, -1 | 0) {
            let path = path.strip_prefix("data.shape_keys.").or_else(|| path.strip_prefix("shape_keys.")).unwrap_or(path);
            if let Some(name) = path.strip_prefix(r#"key_blocks[""#).and_then(|rest| rest.strip_suffix(r#""].value"#)) {
                indexed.morphs.insert(name, curve);
            } else if matches!(path, "eval_time" | "time" | "ctime" | "frame") {
                indexed.absolute_time = Some(curve);
            }
        }
    }
    indexed
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Interpolation { Step, Linear, CubicSpline, Bake }

impl Interpolation {
    fn name(self) -> &'static str {
        match self {
            Self::Step => "STEP",
            Self::CubicSpline => "CUBICSPLINE",
            Self::Linear | Self::Bake => "LINEAR",
        }
    }
}

#[derive(Clone, Copy)]
struct Sample {
    time: f32,
    frame: f32,
    left_limit: bool,
}

fn discontinuous(curve: &FCurve, key: &ba_blend::rig::Keyframe) -> bool {
    !key.sampled && (key.interpolation == 0 || curve.flag & (1 << 12) != 0)
}

impl Sample {
    fn evaluate(self, curve: &FCurve) -> Result<f32, CommandError> {
        if self.left_limit && curve.modifiers.is_empty() && curve.cycles.is_none()
            && let Ok(i @ 1..) = curve.keyframes.binary_search_by(|k| k.frame.total_cmp(&self.frame))
            && discontinuous(curve, &curve.keyframes[i - 1])
        {
            return fcurve::evaluate(curve, curve.keyframes[i - 1].frame).map_err(export_error);
        }
        fcurve::evaluate(curve, self.frame).map_err(export_error)
    }
}

#[derive(Clone, Copy)]
struct Timing {
    range: Option<(f32, f32)>,
    frame0: f32,
    time0: f32,
    scale: f32,
    origin: f32,
    fps: f64,
    sampled: bool,
}

impl Timing {
    fn strip(strip: &NlaStrip, origin: f32, fps: f64, sampled: bool) -> Self {
        let reverse = strip.flags & (1 << 11) != 0;
        let scale = strip.scale.abs();
        Self {
            range: Some((strip.actstart, strip.actend)), frame0: strip.actstart,
            time0: if reverse { strip.end } else { strip.start }, scale: if reverse { -scale } else { scale },
            origin, fps, sampled,
        }
    }

    fn seconds(self, frame: f32) -> f32 {
        ((f64::from(self.time0 - self.origin) + f64::from(frame - self.frame0) * f64::from(self.scale)) / self.fps) as f32
    }

    fn keys(self, curves: &[&FCurve], can_cubic: bool, force_bake: bool) -> (Vec<Sample>, Interpolation) {
        let mut frames = curves.iter().flat_map(|c| &c.keyframes).map(|k| k.frame)
            .filter(|f| f.is_finite() && self.range.is_none_or(|(lo, hi)| (lo..=hi).contains(f)))
            .collect::<Vec<_>>();
        if let Some((start, end)) = self.range {
            frames.extend([start, end]);
        }
        frames.sort_unstable_by(f32::total_cmp);
        frames.dedup();
        let Some((&first, &last)) = frames.first().zip(frames.last()) else { return (Vec::new(), Interpolation::Linear) };
        let unmodified = curves.iter().all(|curve| curve.modifiers.is_empty() && curve.cycles.is_none() && curve.flag & ((1 << 11) | (1 << 12)) == 0);
        let segments = || curves.iter().flat_map(|c| c.keyframes.windows(2)).map(|pair| pair[0]);
        let interp = if unmodified && self.scale > 0. && segments().next().is_some()
            && segments().all(|k| !k.sampled && k.interpolation == 0)
        {
            Interpolation::Step
        } else if unmodified && !force_bake && segments().all(|k| k.sampled || k.interpolation == 1) {
            Interpolation::Linear
        } else if unmodified && can_cubic && !self.sampled && exact_cubic(curves, &frames) {
            Interpolation::CubicSpline
        } else {
            Interpolation::Bake
        };
        if interp == Interpolation::Bake {
            let first_integer = first.ceil().max(-1_048_574.) as i32;
            let last_integer = last.floor().min(1_048_574.) as i32;
            frames.extend((first_integer..=last_integer).map(|frame| frame as f32));
            frames.sort_unstable_by(f32::total_cmp);
            frames.dedup();
        }
        let mut samples = frames.into_iter().map(|frame| Sample {
            time: self.seconds(frame), frame, left_limit: false,
        }).collect::<Vec<_>>();
        if interp == Interpolation::Bake {
            // Mixed interpolation (or reversed STEP) needs the left limit at
            // the adjacent glTF timestamp. Blender's key lookup snaps nearby
            // times to the exact key, so frame.next_down() cannot sample it.
            for curve in curves.iter().filter(|c| c.modifiers.is_empty() && c.cycles.is_none()) {
                for pair in curve.keyframes.windows(2) {
                    let frame = pair[1].frame;
                    if discontinuous(curve, &pair[0]) && first < frame && frame <= last {
                        let t = self.seconds(frame);
                        samples.push(Sample {
                            time: if self.scale < 0. { t.next_up() } else { t.next_down() },
                            frame, left_limit: true,
                        });
                    }
                }
            }
        }
        if self.scale < 0. || interp == Interpolation::Bake {
            samples.sort_unstable_by(|a, b| a.time.total_cmp(&b.time).then(a.left_limit.cmp(&b.left_limit)));
        }
        samples.dedup_by(|a, b| a.time == b.time);
        (samples, interp)
    }
}

// A Blender Bezier is a Hermite cubic in time only when its horizontal handles
// are at the segment thirds; arbitrary Bezier time curves are baked instead.
fn exact_cubic(curves: &[&FCurve], frames: &[f32]) -> bool {
    frames.len() > 1 && curves.iter().any(|curve| curve.keyframes.len() > 1)
        && curves.iter().all(|curve| curve.keyframes.len() <= 1 || (
            curve.keyframes.len() == frames.len()
                && curve.keyframes.iter().zip(frames).all(|(key, frame)| key.frame == *frame)
                && curve.keyframes.windows(2).all(|pair| {
                    let (a, b) = (&pair[0], &pair[1]);
                    let third = (b.frame - a.frame) / 3.;
                    let epsilon = 1e-5 * third.max(1.);
                    third > 0. && !a.sampled && a.interpolation == 2
                        && (a.handle_right[0] - a.frame - third).abs() <= epsilon
                        && (b.frame - b.handle_left[0] - third).abs() <= epsilon
                })
        ))
}

fn slope(curve: &FCurve, frame: f32, outgoing: bool) -> f64 {
    if curve.keyframes.len() < 2 { return 0.; }
    let Ok(index) = curve.keyframes.binary_search_by(|k| k.frame.total_cmp(&frame)) else { return 0. };
    if (!outgoing && index == 0) || (outgoing && index + 1 == curve.keyframes.len()) { return 0.; }
    let k = &curve.keyframes[index];
    let h = if outgoing { k.handle_right } else { k.handle_left };
    (f64::from(h[1]) - f64::from(k.value)) / (f64::from(h[0]) - f64::from(k.frame))
}

fn escaped(name: &str) -> std::borrow::Cow<'_, str> {
    if name.contains(['\\', '"']) {
        name.replace('\\', r"\\").replace('"', r#"\""#).into()
    } else {
        name.into()
    }
}

fn curve_group(property: &str) -> Option<usize> {
    match property {
        "location" | "delta_location" => Some(0),
        "rotation_euler" | "rotation_quaternion" | "rotation_axis_angle" | "rotation_mode"
        | "delta_rotation_euler" | "delta_rotation_quaternion" | "delta_rotation_axis_angle" => Some(1),
        "scale" | "delta_scale" => Some(2),
        _ => None,
    }
}

impl Target {
    fn has_curves(&self, curves: &Curves<'_>) -> bool {
        match self {
            Self::Object(_) => !curves.object.is_empty(),
            Self::Bone(name, _) => curves.bones.contains_key(escaped(name).as_ref()),
            Self::Morph(morph) => match &morph.shapes {
                ShapeChannels::Relative(blocks) => blocks.iter().any(|block| curves.morphs.contains_key(block.path.as_str())),
                ShapeChannels::Absolute(..) => curves.absolute_time.is_some(),
            },
        }
    }
}

fn emit(
    owner: &Owner, curves: &Curves<'_>, timing: Timing, writer: &mut Writer<'_>, cache: &mut HashMap<Vec<u32>, usize>,
    clip: &mut Clip, warnings: &mut Vec<String>,
) -> Result<(), CommandError> {
    for target in &owner.targets {
        match target {
            Target::Object(target) => target.emit(&curves.object, timing, &owner.name, writer, cache, clip, warnings)?,
            Target::Bone(bone, target) => {
                if let Some(curves) = curves.bones.get(escaped(bone).as_ref()) {
                    target.emit(curves, timing, bone, writer, cache, clip, warnings)?;
                }
            }
            Target::Morph(morph) => morph.emit(curves, timing, writer, cache, clip)?,
        }
    }
    Ok(())
}

impl TransformTarget {
    fn local(&self, curves: &[(&str, &FCurve)], sample: Sample) -> Result<DMat4, CommandError> {
        let mut base = self.base;
        let mut delta = self.delta;
        for &(property, curve) in curves {
            let value = sample.evaluate(curve)?;
            if let Some(property) = property.strip_prefix("delta_") {
                if let Some(delta) = &mut delta {
                    apply_transform(delta, property, curve.array_index, value).map_err(export_error)?;
                }
            } else {
                apply_transform(&mut base, property, curve.array_index, value).map_err(export_error)?;
            }
        }
        let local = if let Some(delta) = delta {
            let rotation = |value: Transform| {
                Transform { location: Vec3::ZERO, scale: Vec3::ONE, ..value }.matrix()
                    .map(|matrix| matrix.as_dmat4()).map_err(export_error)
            };
            DMat4::from_translation((base.location + delta.location).as_dvec3())
                * rotation(delta)? * rotation(base)? * DMat4::from_scale((base.scale * delta.scale).as_dvec3())
        } else {
            base.matrix().map_err(export_error)?.as_dmat4()
        };
        Ok(self.before * local * self.after)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit(
        &self, curves: &[(&str, &FCurve)], timing: Timing, name: &str, writer: &mut Writer<'_>,
        cache: &mut HashMap<Vec<u32>, usize>, clip: &mut Clip, warnings: &mut Vec<String>,
    ) -> Result<(), CommandError> {
        if curves.is_empty() { return Ok(()); }
        if self.matrix_node {
            super::super::scene::append_warnings(warnings, &[format!("'{name}': a node with a sheared transform cannot be animated")]);
            return Ok(());
        }
        // A world-space mesh's inverse bind offset can couple rotation and
        // scale with translation. Include those keys for that translation.
        let offset = self.after.w_axis.truncate().length_squared() > 1e-16;
        for (group, (path, kind)) in [("translation", "VEC3"), ("rotation", "VEC4"), ("scale", "VEC3")].into_iter().enumerate() {
            let selected = curves.iter().filter(|&&(prop, _)| curve_group(prop) == Some(group) || (group == 0 && offset))
                .map(|&(_, c)| c).collect::<Vec<_>>();
            if selected.is_empty() { continue; }
            let can_cubic = group == 0 && !offset;
            let force_bake = group == 1 && curves.iter().any(|&(prop, _)| curve_group(prop) == Some(1) && !prop.ends_with("quaternion"));
            let (keys, interp) = timing.keys(&selected, can_cubic, force_bake);
            let mut times = Vec::with_capacity(keys.len());
            let mut output = Vec::with_capacity(keys.len() * if group == 1 { 4 } else if interp == Interpolation::CubicSpline { 9 } else { 3 });
            let mut previous = DQuat::IDENTITY;
            for sample in keys {
                let Some((t, r, s)) = decompose(self.local(curves, sample)?) else {
                    super::super::scene::append_warnings(warnings, &[format!("'{name}': its motion shears and is exported at the current frame only")]);
                    times.clear();
                    break;
                };
                times.push(sample.time);
                let tangent = |outgoing| {
                    let mut v = DVec3::ZERO;
                    for curve in &selected {
                        if let Ok(axis @ 0..=2) = usize::try_from(curve.array_index) {
                            v[axis] += slope(curve, sample.frame, outgoing);
                        }
                    }
                    self.before.transform_vector3(v * (timing.fps / f64::from(timing.scale))).as_vec3().to_array()
                };
                match group {
                    0 if interp == Interpolation::CubicSpline => {
                        output.extend(tangent(timing.scale < 0.));
                        output.extend(t.as_vec3().to_array());
                        output.extend(tangent(timing.scale > 0.));
                    }
                    0 => output.extend(t.as_vec3().to_array()),
                    1 => {
                        previous = if r.dot(previous) < 0. { -r } else { r };
                        output.extend(previous.as_quat().to_array());
                    }
                    _ => output.extend(s.as_vec3().to_array()),
                }
            }
            clip.channel(writer, cache, self.node, path, kind, &times, &output, interp);
        }
        Ok(())
    }
}

impl Morph {
    fn emit(
        &self, curves: &Curves<'_>, timing: Timing, writer: &mut Writer<'_>, cache: &mut HashMap<Vec<u32>, usize>, clip: &mut Clip,
    ) -> Result<(), CommandError> {
        let blocks = match &self.shapes {
            ShapeChannels::Relative(blocks) => blocks,
            ShapeChannels::Absolute(shapes, indices) => {
                let Some(curve) = curves.absolute_time else { return Ok(()); };
                let (keys, interp) = timing.keys(&[curve], false, true);
                let mut times = Vec::with_capacity(keys.len());
                let mut weights = Vec::with_capacity(keys.len() * indices.len());
                for sample in keys {
                    let eval_time = sample.evaluate(curve)?;
                    let coefficients = ba_anim::shape::coefficients(shapes, &[], eval_time).map_err(export_error)?;
                    times.push(sample.time);
                    weights.extend(indices.iter().map(|&index| coefficients[index]));
                }
                clip.channel(writer, cache, self.node, "weights", "SCALAR", &times, &weights, interp);
                return Ok(());
            }
        };
        let matched = blocks.iter().map(|block| curves.morphs.get(block.path.as_str()).copied()).collect::<Vec<_>>();
        let selected = matched.iter().copied().flatten().collect::<Vec<_>>();
        if selected.is_empty() { return Ok(()); }
        // Clamping a Bezier through a slider limit is not a cubic spline.
        let can_cubic = blocks.iter().zip(&matched).all(|(block, curve)| {
            let range = block.limits.0..=block.limits.1;
            block.muted || curve.is_none_or(|c| c.keyframes.iter().all(|k| [k.value, k.handle_left[1], k.handle_right[1]].iter().all(|v| range.contains(v))))
        });
        let (keys, interp) = timing.keys(&selected, can_cubic, false);
        let mut times = Vec::with_capacity(keys.len());
        let mut values = Vec::with_capacity(keys.len() * blocks.len() * if interp == Interpolation::CubicSpline { 3 } else { 1 });
        for sample in keys {
            times.push(sample.time);
            let tangent = |outgoing| blocks.iter().zip(&matched).map(move |(block, curve)| {
                if block.muted { 0. } else { curve.map_or(0., |c| (slope(c, sample.frame, outgoing) * timing.fps / f64::from(timing.scale)) as f32) }
            });
            if interp == Interpolation::CubicSpline { values.extend(tangent(timing.scale < 0.)); }
            for (block, curve) in blocks.iter().zip(&matched) {
                values.push(if block.muted { 0. } else if let Some(curve) = curve {
                    sample.evaluate(curve)?.clamp(block.limits.0, block.limits.1)
                } else { block.base });
            }
            if interp == Interpolation::CubicSpline { values.extend(tangent(timing.scale > 0.)); }
        }
        clip.channel(writer, cache, self.node, "weights", "SCALAR", &times, &values, interp);
        Ok(())
    }
}

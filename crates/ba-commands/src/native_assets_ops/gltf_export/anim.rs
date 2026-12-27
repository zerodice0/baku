//! Animations: `exp/animation/` of the Python exporter. Sampled channels read the
//! evaluated scene frame by frame; without forced sampling, F-Curve keys are
//! written directly where glTF can express them.

use super::material::{PathRef, Pointer, PointerKind, transform_values};
use super::tree::{self, Type, axis_basis, decompose, inverse};
use super::{AnimationMode, Exporter, Lighting, nodes};
use super::super::failed;
use ba_blend::rig::{FCurve, Keyframe};
use ba_blend::Value as Data;
use ba_core::dom::{Handle, Kind};
use ba_protocol::CommandError;
use glam::{EulerRot, Mat4, Quat, Vec3};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

const STRIP_MUTED: i32 = 1 << 12;
const TRACK_MUTED: i32 = 1 << 2;
const USE_FRAME_RANGE: i64 = 1 << 12;

struct Channel {
    node: Option<usize>,
    path: String,
    input: usize,
    output: usize,
    interpolation: &'static str,
}

struct Anim {
    name: String,
    extras: Option<Value>,
    channels: Vec<Channel>,
}

#[derive(Clone, Copy)]
struct Strip {
    action: u64,
    start: f32,
    end: f32,
}

struct Track {
    handle: Handle,
    name: String,
    strips: Vec<Strip>,
    slots: Vec<i32>,
}

struct Owner {
    handle: Handle,
    adt: Handle,
    action: Option<(usize, i32)>,
    tracks: Vec<Track>,
    has_drivers: bool,
}

struct Action {
    handle: Handle,
    data: ba_blend::rig::Action,
    range: (f32, f32),
}

impl Action {
    fn curves(&self, slot: i32) -> Vec<&FCurve> {
        if self.data.slots.is_empty() {
            self.data.fcurves.iter().collect()
        } else {
            self.data.slot_fcurves(slot).collect()
        }
    }

    /// The ID code a slot animates, as its identifier prefix.
    fn slot_code(&self, slot: i32) -> Option<&str> {
        self.data.slot(slot).and_then(|s| s.name.get(..2))
    }

    fn slot_display(&self, slot: i32) -> &str {
        self.data.slot(slot).and_then(|s| s.name.get(2..)).unwrap_or("")
    }

    fn has_slot(&self, slot: i32) -> bool {
        self.data.slots.is_empty() || self.data.slot(slot).is_some()
    }

    fn animates_bones(&self, slot: i32) -> bool {
        self.curves(slot)
            .iter()
            .any(|c| c.rna_path.starts_with("pose.bones"))
    }
}

#[derive(Clone)]
struct Slot {
    action: usize,
    handle: i32,
    on_key: bool,
    track: Option<String>,
}

struct ActionData {
    action: usize,
    name: String,
    active: bool,
    slots: Vec<Slot>,
}

#[derive(Default)]
struct Actions(Vec<ActionData>);

impl Actions {
    fn add(&mut self, slot: Slot, name: String, force: bool) {
        let found = self
            .0
            .iter_mut()
            .find(|a| a.action == slot.action && a.active);
        match found {
            Some(data) if !force => {
                data.slots
                    .retain(|s| !(s.handle == slot.handle && s.on_key == slot.on_key && s.track.is_none()));
                data.slots.push(slot);
            }
            _ => self.0.push(ActionData {
                action: slot.action,
                name,
                active: !force,
                slots: vec![slot],
            }),
        }
    }

    fn contains(&self, action: usize) -> bool {
        self.0.iter().any(|a| a.action == action)
    }

    fn has(&self, action: usize, handle: i32) -> bool {
        self.0
            .iter()
            .filter(|a| a.action == action)
            .any(|a| a.slots.iter().any(|s| s.handle == handle))
    }

    fn has_other_slot(&self, action: usize, handle: i32, on_key: bool) -> bool {
        self.0
            .iter()
            .filter(|a| a.action == action)
            .any(|a| a.slots.iter().any(|s| s.handle != handle && s.on_key == on_key))
    }
}

/// What one pass over the frames must read.
#[derive(Default)]
struct Request {
    objects: Vec<usize>,
    armatures: Vec<usize>,
    weights: Vec<(usize, ba_blend::shape::ShapeKeys, Vec<usize>)>,
}

#[derive(Default)]
struct Sampled {
    frames: Vec<i32>,
    matrices: HashMap<usize, Vec<Mat4>>,
    weights: HashMap<usize, Vec<f32>>,
}

/// One datablock whose values `KHR_animation_pointer` can drive.
struct DataTarget {
    name: String,
    owners: Vec<Handle>,
    paths: Vec<DataPath>,
}

struct DataPath {
    pointer: String,
    width: usize,
    source: Source,
}

enum Source {
    BaseColor(Option<PathRef>, Option<PathRef>),
    Material(Pointer, Option<String>),
    Camera(Handle, CameraValue),
    Light(Handle, LightValue),
}

#[derive(Clone, Copy)]
enum CameraValue {
    Yfov,
    Near,
    Far,
    Xmag,
    Ymag,
}

#[derive(Clone, Copy)]
enum LightValue {
    Color,
    Intensity(bool),
    Range,
    Inner,
    Outer,
}

struct Gather<'a, 'x> {
    x: &'a mut Exporter<'x>,
    actions: Vec<Action>,
    by_old: HashMap<u64, usize>,
    owners: HashMap<u64, Option<std::rc::Rc<Owner>>>,
    times: HashMap<Vec<u32>, usize>,
    animations: Vec<Anim>,
    /// Animations to merge, by track or action name, in first-use order.
    merges: Vec<(String, Vec<usize>)>,
    /// Seconds per frame of object channels and of pointer channels.
    fps: f32,
    pointer_fps: f32,
    range: (i32, i32),
}

pub(super) fn gather(
    x: &mut Exporter<'_>,
    scene: Handle,
    animated: &mut HashSet<String>,
) -> Result<(), CommandError> {
    let number = |x: &Exporter<'_>, key: &str, default: f64| {
        x.engine
            .get_json(scene, key)
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(default)
    };
    let rate = number(x, "render.fps", 24.0);
    let base = number(x, "render.fps_base", 1.0);
    let range = (
        number(x, "frame_start", 1.0) as i32,
        number(x, "frame_end", 250.0) as i32,
    );
    let frame = x.engine.frame();
    let mut actions = Vec::new();
    for handle in x.engine.items(Kind::Action) {
        let value = x.engine.value(handle)?;
        let manual = value.int("flag") & USE_FRAME_RANGE != 0;
        let Some(data) = ba_blend::rig::action(value) else {
            continue;
        };
        let range = if manual {
            (data.frame_start, data.frame_end)
        } else {
            key_range(&data)
        };
        actions.push(Action { handle, data, range });
    }
    let by_old = actions
        .iter()
        .enumerate()
        .map(|(i, a)| (a.handle.old(), i))
        .collect();
    let mut g = Gather {
        x,
        actions,
        by_old,
        owners: HashMap::new(),
        times: HashMap::new(),
        animations: Vec::new(),
        merges: Vec::new(),
        fps: (rate * base).max(1e-6) as f32,
        pointer_fps: rate.max(1e-6) as f32,
        range,
    };
    g.reset_pose()?;
    match g.x.o.animation_mode() {
        AnimationMode::Scene => g.scene_mode(scene)?,
        AnimationMode::NlaTracks => g.track_mode()?,
        _ => g.action_mode()?,
    }
    g.x.engine.frame_set(frame)?;
    g.finish(animated);
    Ok(())
}

fn key_range(action: &ba_blend::rig::Action) -> (f32, f32) {
    let mut range = (f32::MAX, f32::MIN);
    let mut visit = |curve: &FCurve| {
        for key in &curve.keyframes {
            range = (range.0.min(key.frame), range.1.max(key.frame));
        }
    };
    action.fcurves.iter().for_each(&mut visit);
    for slot in &action.slots {
        action.slot_fcurves(slot.handle).for_each(&mut visit);
    }
    if range.0 > range.1 {
        (0.0, 0.0)
    } else if range.0 == range.1 {
        (range.0, range.0 + 1.0)
    } else {
        range
    }
}

/// The first frame of a range on the step grid of the first range.
fn align(reference: Option<i32>, frame: i32, step: i32) -> i32 {
    match reference {
        Some(reference) if step > 1 => {
            reference + step * (f64::from(frame - reference) / f64::from(step)).ceil() as i32
        }
        _ => frame,
    }
}

/// Every component stays within 1e-4 across the keys.
fn constant(values: &[f32], width: usize) -> bool {
    (0..width).all(|c| {
        let mut low = f32::MAX;
        let mut high = f32::MIN;
        for row in values.chunks_exact(width) {
            low = low.min(row[c]);
            high = high.max(row[c]);
        }
        high - low < 1e-4
    })
}

fn default_track(name: &str) -> bool {
    name.starts_with("NlaTrack") || name.starts_with("[Action Stash]")
}

/// The keys a sampled node channel keeps, or none for a dropped channel.
fn kept(values: &[f32], width: usize, animated: bool, keep: bool, optimize: bool) -> Option<Vec<usize>> {
    let count = values.len() / width;
    if count == 0 {
        return None;
    }
    let all = || Some((0..count).collect());
    let still = constant(values, width);
    if !animated && !keep && still {
        return None;
    }
    if optimize && still && count >= 2 {
        return Some(vec![0, count - 1]);
    }
    all()
}

fn interpolation(
    animated: bool,
    channel: &'static str,
    values: &[f32],
    width: usize,
    fallback: &'static str,
) -> &'static str {
    match values.len() / width {
        1 => {
            if !animated {
                "STEP"
            } else if channel == "CUBICSPLINE" {
                fallback
            } else {
                channel
            }
        }
        2 => {
            if !animated || values[..width] == values[width..] {
                "STEP"
            } else {
                fallback
            }
        }
        _ => {
            if channel == "STEP" {
                "STEP"
            } else {
                fallback
            }
        }
    }
}

/// The pose bone an animation data path names, and the property below it.
fn split_path(path: &str) -> (Option<&str>, &str) {
    if let Some(rest) = path.strip_prefix("pose.bones[\"")
        && let Some(end) = rest.find("\"].")
    {
        return (Some(&rest[..end]), &rest[end + 3..]);
    }
    (None, path)
}

fn gltf_property(property: &str) -> Option<&'static str> {
    Some(match property {
        "location" | "delta_location" => "translation",
        "rotation_quaternion" | "rotation_euler" | "rotation_axis_angle"
        | "delta_rotation_euler" | "delta_rotation_quaternion" => "rotation",
        "scale" | "delta_scale" => "scale",
        _ => return None,
    })
}

fn rotation_fits(property: &str, mode: &str) -> bool {
    match property {
        "rotation_euler" | "delta_rotation_euler" => !matches!(mode, "QUATERNION" | "AXIS_ANGLE"),
        "rotation_quaternion" | "delta_rotation_quaternion" => mode == "QUATERNION",
        "rotation_axis_angle" => mode == "AXIS_ANGLE",
        _ => true,
    }
}

impl Gather<'_, '_> {
    fn owner(&mut self, handle: Handle) -> Result<Option<std::rc::Rc<Owner>>, CommandError> {
        if let Some(found) = self.owners.get(&handle.old()) {
            return Ok(found.clone());
        }
        let owner = self.load_owner(handle)?.map(std::rc::Rc::new);
        self.owners.insert(handle.old(), owner.clone());
        Ok(owner)
    }

    fn load_owner(&mut self, handle: Handle) -> Result<Option<Owner>, CommandError> {
        let engine = &mut *self.x.engine;
        let value = engine.value(handle)?;
        if value.field("adt").is_none() || value.ptr("adt") == 0 {
            return Ok(None);
        }
        let Some(adt) = engine.ptr(handle, "adt")? else {
            return Ok(None);
        };
        let track_handles = engine.collection_items(adt, "nla_tracks")?;
        let value = engine.value(adt)?;
        let has_drivers = value.list("drivers").next().is_some();
        let Some(data) = ba_blend::rig::anim_data(value) else {
            return Ok(None);
        };
        let mut tracks = Vec::new();
        for (track, parsed) in track_handles.into_iter().zip(&data.tracks) {
            if parsed.flags & TRACK_MUTED != 0 {
                continue;
            }
            let mut strips = Vec::new();
            let mut slots = Vec::new();
            for strip in &parsed.strips {
                if strip.action != 0 && strip.flags & STRIP_MUTED == 0 {
                    strips.push(Strip {
                        action: strip.action,
                        start: strip.start,
                        end: strip.end,
                    });
                    slots.push(strip.slot_handle);
                }
            }
            if !strips.is_empty() {
                tracks.push(Track {
                    handle: track,
                    name: engine.value(track)?.string("name").to_owned(),
                    strips,
                    slots,
                });
            }
        }
        let action = self
            .by_old
            .get(&data.action)
            .copied()
            .filter(|&a| self.actions[a].has_slot(data.slot_handle))
            .map(|a| (a, data.slot_handle));
        Ok(Some(Owner {
            handle,
            adt,
            action,
            tracks,
            has_drivers,
        }))
    }

    /// `export_reset_pose_bones`: bones an action leaves unkeyed stand at rest.
    fn reset_pose(&mut self) -> Result<(), CommandError> {
        if !self.x.o.reset_pose_bones {
            return Ok(());
        }
        for armature in self.x.tree.all_of(Type::Armature) {
            let Some(object) = self.x.tree.info(armature).map(|i| i.handle) else {
                continue;
            };
            for bone in self.x.engine.pose_bones(object)? {
                for (key, value) in [
                    ("location", json!([0.0, 0.0, 0.0])),
                    ("rotation_quaternion", json!([1.0, 0.0, 0.0, 0.0])),
                    ("rotation_euler", json!([0.0, 0.0, 0.0])),
                    ("rotation_axis_angle", json!([0.0, 0.0, 1.0, 0.0])),
                    ("scale", json!([1.0, 1.0, 1.0])),
                ] {
                    self.x.engine.set_json(bone, key, value)?;
                }
            }
        }
        Ok(())
    }

    /// Kept object nodes that can carry channels.
    fn animatable(&self) -> Vec<usize> {
        self.x
            .tree
            .objects()
            .into_iter()
            .filter(|&v| {
                let n = &self.x.tree.nodes[v];
                !matches!(n.kind, Type::Collection | Type::InstCollection)
                    && n.instance.is_none()
                    && n.object.is_some()
                    && (n.node.is_some() || self.x.o.armature_object_remove)
            })
            .collect()
    }

    fn handle(&self, v: usize) -> Option<Handle> {
        self.x.tree.info(v).map(|i| i.handle)
    }

    fn is_mesh(&self, v: usize) -> bool {
        self.x.tree.info(v).is_some_and(|i| i.kind == tree::OBJ_MESH)
    }

    /// The `Key` datablock of a mesh node.
    fn key_owner(&mut self, v: usize) -> Result<Option<Handle>, CommandError> {
        if !self.x.o.morph_animation || !self.is_mesh(v) {
            return Ok(None);
        }
        let Some(data) = self.x.tree.info(v).and_then(|i| i.data) else {
            return Ok(None);
        };
        if self.x.engine.value(data)?.ptr("key") == 0 {
            return Ok(None);
        }
        Ok(self.x.engine.ptr(data, "key")?)
    }

    /// The written morph targets of a mesh node and their key blocks.
    fn morphs(
        &mut self,
        v: usize,
    ) -> Result<Option<(usize, ba_blend::shape::ShapeKeys, Vec<usize>)>, CommandError> {
        if !self.x.o.morph_animation || !self.is_mesh(v) {
            return Ok(None);
        }
        let n = &self.x.tree.nodes[v];
        let (Some(_), Some(mesh)) = (n.node, n.mesh) else {
            return Ok(None);
        };
        let Some(data) = self.x.tree.info(v).and_then(|i| i.data) else {
            return Ok(None);
        };
        let set = ba_blend::shape::shape_keys(self.x.engine.value(data)?)
            .map_err(|e| failed(format!("glTF shape key animation: {e}")))?;
        let Some(set) = set else {
            return Ok(None);
        };
        let Some(names) = self.x.mesh_shape_keys.get(&mesh) else {
            return Ok(None);
        };
        let blocks: Vec<usize> = names
            .iter()
            .filter_map(|name| set.blocks.iter().position(|b| &b.name == name))
            .collect();
        if blocks.is_empty() || blocks.len() != names.len() {
            return Ok(None);
        }
        Ok(Some((v, set, blocks)))
    }

    /// Meshes below an armature whose shape keys are driven: they follow its actions.
    fn driven(&mut self, armature: usize) -> Result<Vec<usize>, CommandError> {
        if !self.x.o.morph_animation {
            return Ok(Vec::new());
        }
        let mut children = self.x.tree.nodes[armature].children.clone();
        for &bone in &self.x.tree.nodes[armature].bones {
            children.extend_from_slice(&self.x.tree.nodes[bone].children);
        }
        let mut out = Vec::new();
        for child in children {
            if self.x.tree.nodes[child].kind == Type::Bone {
                continue;
            }
            if let Some(key) = self.key_owner(child)?
                && self.owner(key)?.is_some_and(|o| o.has_drivers)
            {
                out.push(child);
            }
        }
        Ok(out)
    }

    fn driven_by_parent(&mut self, v: usize) -> Result<bool, CommandError> {
        let mut parent = self.x.tree.nodes[v].parent;
        while let Some(p) = parent {
            match self.x.tree.nodes[p].kind {
                Type::Bone => parent = self.x.tree.nodes[p].parent,
                Type::Armature => return Ok(self.driven(p)?.contains(&v)),
                _ => return Ok(false),
            }
        }
        Ok(false)
    }

    /// The world matrix a node's channels are relative to.
    fn parent_world(
        &self,
        v: usize,
        poses: &HashMap<usize, HashMap<String, Mat4>>,
    ) -> Result<Mat4, CommandError> {
        let Some(parent) = self.x.tree.nodes[v].parent else {
            return Ok(Mat4::IDENTITY);
        };
        let p = &self.x.tree.nodes[parent];
        Ok(match p.kind {
            Type::Bone => {
                let (Some(object), Some(armature)) = (self.handle(parent), p.armature) else {
                    return Ok(p.world);
                };
                let name = self.x.tree.name(parent);
                let pose = poses
                    .get(&armature)
                    .and_then(|bones| bones.get(&name))
                    .copied()
                    .unwrap_or(Mat4::IDENTITY);
                self.x.world(object)? * pose * axis_basis(true)
            }
            Type::Collection => p.world,
            Type::InstCollection => Mat4::IDENTITY,
            _ => match self.handle(parent) {
                Some(object) => self.x.world(object)?,
                None => p.world,
            },
        })
    }

    fn pose(&self, armature: usize) -> Result<HashMap<String, Mat4>, CommandError> {
        let Some(object) = self.handle(armature) else {
            return Ok(HashMap::new());
        };
        Ok(self
            .x
            .engine
            .evaluated_bone_matrices(object)?
            .bones
            .into_iter()
            .map(|b| (b.name, b.matrix))
            .collect())
    }

    /// Read local matrices and morph weights at each frame of `start..=end`.
    fn sample(&mut self, start: i32, end: i32, request: &Request) -> Result<Sampled, CommandError> {
        let step = self.x.o.frame_step.max(1) as usize;
        let mut out = Sampled {
            frames: (start..=end).step_by(step).collect(),
            ..Sampled::default()
        };
        let count = out.frames.len();
        let axis = axis_basis(self.x.o.yup);
        let mut needed: Vec<usize> = request.armatures.clone();
        for &v in &request.objects {
            if let Some(parent) = self.x.tree.nodes[v].parent
                && let Some(armature) = self.x.tree.nodes[parent].armature
                && self.x.tree.nodes[parent].kind == Type::Bone
                && !needed.contains(&armature)
            {
                needed.push(armature);
            }
        }
        for index in 0..count {
            self.x.engine.frame_set(out.frames[index])?;
            let mut poses = HashMap::new();
            for &armature in &needed {
                poses.insert(armature, self.pose(armature)?);
            }
            for &v in &request.objects {
                let Some(object) = self.handle(v) else {
                    continue;
                };
                let local = inverse(self.parent_world(v, &poses)?) * self.x.world(object)?;
                out.matrices.entry(v).or_insert_with(|| Vec::with_capacity(count)).push(local);
            }
            for &armature in &request.armatures {
                let Some(pose) = poses.get(&armature) else {
                    continue;
                };
                let world = match self.handle(armature) {
                    Some(object) if self.x.o.armature_object_remove => Some(self.x.world(object)?),
                    _ => None,
                };
                for &bone in &self.x.tree.nodes[armature].bones {
                    let n = &self.x.tree.nodes[bone];
                    if n.leaf_of.is_some() {
                        continue;
                    }
                    let matrix = pose
                        .get(&self.x.tree.name(bone))
                        .copied()
                        .unwrap_or(Mat4::IDENTITY);
                    let parent = n.parent.filter(|&p| self.x.tree.nodes[p].kind == Type::Bone);
                    let local = match parent {
                        Some(parent) => {
                            let above = pose
                                .get(&self.x.tree.name(parent))
                                .copied()
                                .unwrap_or(Mat4::IDENTITY);
                            inverse(above) * matrix
                        }
                        None => axis * matrix * world.unwrap_or(Mat4::IDENTITY),
                    };
                    out.matrices.entry(bone).or_insert_with(|| Vec::with_capacity(count)).push(local);
                }
            }
            for (v, set, blocks) in &request.weights {
                let values = self
                    .x
                    .engine
                    .evaluated_shape_weights(set, &mut self.x.warnings)?;
                out.weights
                    .entry(*v)
                    .or_insert_with(|| Vec::with_capacity(count * blocks.len()))
                    .extend(blocks.iter().map(|&b| values.get(b).copied().unwrap_or(0.0)));
            }
        }
        Ok(out)
    }

    fn input(&mut self, times: Vec<f32>) -> usize {
        let key: Vec<u32> = times.iter().map(|t| t.to_bits()).collect();
        if let Some(&found) = self.times.get(&key) {
            return found;
        }
        let index = self.x.doc.floats(&times, 1, true, None);
        self.times.insert(key, index);
        index
    }

    /// The three channels of one node from its local matrices.
    #[allow(clippy::too_many_arguments)]
    fn node_channels(
        &mut self,
        v: usize,
        sampled: &Sampled,
        slide: f32,
        animated: &HashMap<&'static str, &'static str>,
        only: Option<&[&'static str]>,
        out: &mut Vec<Channel>,
    ) {
        let Some(matrices) = sampled.matrices.get(&v) else {
            return;
        };
        let n = &self.x.tree.nodes[v];
        let Some(node) = n.node else {
            return;
        };
        let bone = n.kind == Type::Bone;
        let yup = self.x.o.yup && !bone;
        let correction = ((n.kind == Type::Camera && self.x.o.cameras)
            || (n.kind == Type::Light && self.x.o.lights))
            .then(|| Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2));
        let keep = if bone {
            self.x.o.keep_armature_channels
        } else {
            self.x.o.keep_object_channels
        };
        let parts: Vec<(Vec3, Quat, Vec3)> = matrices.iter().map(|&m| decompose(m)).collect();
        for path in ["translation", "rotation", "scale"] {
            if only.is_some_and(|only| !only.contains(&path)) {
                continue;
            }
            let width = if path == "rotation" { 4 } else { 3 };
            let mut values = Vec::with_capacity(parts.len() * width);
            for &(t, r, s) in &parts {
                match path {
                    "translation" => values.extend(if yup { [t.x, t.z, -t.y] } else { t.to_array() }),
                    "scale" => values.extend(if yup { [s.x, s.z, s.y] } else { s.to_array() }),
                    _ => {
                        let q = correction.map_or(r, |c| r * c).normalize();
                        values.extend(if yup { [q.x, q.z, -q.y, q.w] } else { q.to_array() });
                    }
                }
            }
            let is_animated = animated.contains_key(path);
            let Some(keys) = kept(&values, width, is_animated, keep, self.x.o.optimize) else {
                continue;
            };
            let chosen: Vec<f32> = keys
                .iter()
                .flat_map(|&k| values[k * width..(k + 1) * width].iter().copied())
                .collect();
            let fallback = self.x.o.interpolation_fallback;
            let kind = interpolation(
                is_animated,
                animated.get(path).copied().unwrap_or(fallback),
                &chosen,
                width,
                fallback,
            );
            let times = keys
                .iter()
                .map(|&k| (sampled.frames[k] as f32 - slide) / self.fps)
                .collect();
            let input = self.input(times);
            let output = self.x.doc.floats(&chosen, width, false, None);
            out.push(Channel {
                node: Some(node),
                path: path.into(),
                input,
                output,
                interpolation: kind,
            });
        }
    }

    fn weight_channel(&mut self, v: usize, sampled: &Sampled, slide: f32, out: &mut Vec<Channel>) {
        let Some(values) = sampled.weights.get(&v) else {
            return;
        };
        let (Some(node), false) = (self.x.tree.nodes[v].node, sampled.frames.is_empty()) else {
            return;
        };
        let width = values.len() / sampled.frames.len();
        if width == 0 {
            return;
        }
        let count = sampled.frames.len();
        let keys: Vec<usize> = if self.x.o.optimize && count >= 2 && constant(values, width) {
            vec![0, count - 1]
        } else {
            (0..count).collect()
        };
        let chosen: Vec<f32> = keys
            .iter()
            .flat_map(|&k| values[k * width..(k + 1) * width].iter().copied())
            .collect();
        let times = keys
            .iter()
            .map(|&k| (sampled.frames[k] as f32 - slide) / self.fps)
            .collect();
        let input = self.input(times);
        let output = self.x.doc.floats(&chosen, 1, false, None);
        out.push(Channel {
            node: Some(node),
            path: "weights".into(),
            input,
            output,
            interpolation: self.x.o.interpolation_fallback,
        });
    }

    /// Armature bones, the armature object and driven weights.
    #[allow(clippy::too_many_arguments)]
    fn armature_channels(
        &mut self,
        armature: usize,
        driven: &[usize],
        sampled: &Sampled,
        slide: f32,
        bones_animated: &HashMap<String, HashMap<&'static str, &'static str>>,
        object_animated: Option<&HashMap<&'static str, &'static str>>,
        out: &mut Vec<Channel>,
    ) {
        let empty = HashMap::new();
        for bone in self.x.tree.nodes[armature].bones.clone() {
            let name = self.x.tree.name(bone);
            let animated = bones_animated.get(&name).unwrap_or(&empty);
            self.node_channels(bone, sampled, slide, animated, None, out);
        }
        match object_animated {
            Some(animated) => {
                let only: Vec<&'static str> = animated.keys().copied().collect();
                self.node_channels(armature, sampled, slide, animated, Some(&only), out);
            }
            None => self.node_channels(armature, sampled, slide, &empty, None, out),
        }
        for &mesh in driven {
            self.weight_channel(mesh, sampled, slide, out);
        }
    }

    fn armature_request(&mut self, armature: usize, driven: &[usize]) -> Result<Request, CommandError> {
        let mut request = Request {
            objects: vec![armature],
            armatures: vec![armature],
            weights: Vec::new(),
        };
        for &mesh in driven {
            if let Some(morphs) = self.morphs(mesh)? {
                request.weights.push(morphs);
            }
        }
        Ok(request)
    }

    /// The channels an action's curves animate, with their interpolation.
    fn animated_channels(
        &mut self,
        v: usize,
        action: usize,
        slot: i32,
    ) -> Result<
        (
            HashMap<&'static str, &'static str>,
            HashMap<String, HashMap<&'static str, &'static str>>,
        ),
        CommandError,
    > {
        let mode = self.rotation_mode(v);
        let mut object = HashMap::new();
        let mut bones: HashMap<String, HashMap<&'static str, &'static str>> = HashMap::new();
        let fallback = self.x.o.interpolation_fallback;
        for curve in self.actions[action].curves(slot) {
            let Some(first) = curve.keyframes.first() else {
                continue;
            };
            let (bone, property) = split_path(&curve.rna_path);
            let Some(path) = gltf_property(property) else {
                continue;
            };
            let interpolation = if first.interpolation == 0 { "STEP" } else { fallback };
            match bone {
                Some(bone) => {
                    bones
                        .entry(bone.to_owned())
                        .or_default()
                        .entry(path)
                        .or_insert(interpolation);
                }
                None if rotation_fits(property, &mode) => {
                    object.entry(path).or_insert(interpolation);
                }
                None => {}
            }
        }
        Ok((object, bones))
    }

    fn rotation_mode(&self, v: usize) -> String {
        self.handle(v)
            .and_then(|h| self.x.engine.get_json(h, "rotation_mode").ok())
            .and_then(|m| m.as_str().map(str::to_owned))
            .unwrap_or_else(|| "XYZ".into())
    }

    fn extras(&self, action: usize) -> Option<Value> {
        self.x.extras(self.actions[action].handle)
    }

    fn push(&mut self, name: String, extras: Option<Value>, channels: Vec<Channel>) -> Option<usize> {
        if channels.is_empty() {
            return None;
        }
        self.animations.push(Anim { name, extras, channels });
        Some(self.animations.len() - 1)
    }

    fn merge(&mut self, key: &str, animation: usize) {
        match self.merges.iter_mut().find(|(name, _)| name == key) {
            Some((_, list)) => list.push(animation),
            None => self.merges.push((key.to_owned(), vec![animation])),
        }
    }

    fn set_binding(&mut self, owner: &Owner, binding: Option<(usize, i32)>) -> Result<(), CommandError> {
        let binding = binding.map(|(a, slot)| (self.actions[a].handle, slot));
        self.x.engine.bind_action(owner.handle, binding)?;
        Ok(())
    }

    fn set_nla(&mut self, owner: &Owner, enabled: bool) -> Result<(), CommandError> {
        self.x.engine.set_json(owner.adt, "use_nla", json!(enabled))?;
        Ok(())
    }

    /// Run `body` with the owners' NLA state and bound action changed, then
    /// restore the document.
    fn restoring<T>(
        &mut self,
        body: impl FnOnce(&mut Self) -> Result<T, CommandError>,
    ) -> Result<T, CommandError> {
        let checkpoint = self.x.engine.checkpoint();
        let result = body(self);
        self.x.engine.restore(&checkpoint)?;
        result
    }

    /// The actions that animate an object in `ACTIONS`, `ACTIVE_ACTIONS` and
    /// `BROADCAST` modes.
    fn object_actions(&mut self, v: usize) -> Result<Actions, CommandError> {
        let mut actions = Actions::default();
        let Some(object) = self.handle(v) else {
            return Ok(actions);
        };
        let armature = self.x.tree.nodes[v].kind == Type::Armature;
        let owner = self.owner(object)?;
        let key = match self.key_owner(v)? {
            Some(key) => self.owner(key)?,
            None => None,
        };
        let mode = self.x.o.animation_mode();
        if mode == AnimationMode::Broadcast {
            let mesh = self.is_mesh(v);
            for a in 0..self.actions.len() {
                let mut taken = [false; 2];
                let slots: Vec<i32> = self.actions[a].data.slots.iter().map(|s| s.handle).collect();
                for handle in slots {
                    let on_key = match self.actions[a].slot_code(handle) {
                        Some("OB") => {
                            if owner.is_none() {
                                continue;
                            }
                            let bones = self.actions[a].animates_bones(handle);
                            if !(armature && bones || mesh && !bones) {
                                continue;
                            }
                            false
                        }
                        Some("KE") if key.is_some() => true,
                        _ => continue,
                    };
                    let forced = std::mem::replace(&mut taken[usize::from(on_key)], true);
                    let name = self.action_name(a, handle, forced);
                    actions.add(Slot { action: a, handle, on_key, track: None }, name, forced);
                }
            }
        } else {
            for (owner, on_key) in [(&owner, false), (&key, true)] {
                let Some(owner) = owner else {
                    continue;
                };
                if let Some((action, handle)) = owner.action {
                    let name = self.actions[action].data.name.clone();
                    actions.add(Slot { action, handle, on_key, track: None }, name, false);
                }
                if mode != AnimationMode::Actions {
                    continue;
                }
                for track in &owner.tracks {
                    if track.strips.len() > 1 {
                        self.x.warn(format!(
                            "NLA track '{}' has {} strips, but only single-strip tracks are supported in 'actions' mode.",
                            track.name,
                            track.strips.len()
                        ));
                        continue;
                    }
                    let (Some(&action), Some(&handle)) =
                        (self.by_old.get(&track.strips[0].action), track.slots.first())
                    else {
                        continue;
                    };
                    if !self.actions[action].has_slot(handle) {
                        continue;
                    }
                    let forced = actions.has_other_slot(action, handle, on_key);
                    let name = self.action_name(action, handle, forced);
                    let slot = Slot { action, handle, on_key, track: Some(track.name.clone()) };
                    actions.add(slot, name, forced);
                }
            }
        }
        // A lone armature also receives every other action that moves bones.
        if self.x.o.single_armature
            && armature
            && let Some(owner) = &owner
            && self.x.tree.all_of(Type::Armature).len() == 1
        {
            let mut added = false;
            for a in 0..self.actions.len() {
                if owner.action.is_some_and(|(active, _)| active == a) || actions.contains(a) {
                    continue;
                }
                let slots: Vec<i32> = self.actions[a].data.slots.iter().map(|s| s.handle).collect();
                for handle in slots {
                    if self.actions[a].slot_code(handle) != Some("OB")
                        || !self.actions[a].animates_bones(handle)
                        || actions.has(a, handle)
                    {
                        continue;
                    }
                    let name = self.action_name(a, handle, added);
                    actions.add(Slot { action: a, handle, on_key: false, track: None }, name, added);
                    added = true;
                }
            }
        }
        actions
            .0
            .sort_by_cached_key(|a| self.actions[a.action].data.name.to_lowercase());
        for data in &mut actions.0 {
            data.slots.sort_by_key(|s| s.on_key);
        }
        Ok(actions)
    }

    fn action_name(&self, action: usize, slot: i32, forced: bool) -> String {
        let action = &self.actions[action];
        if forced {
            format!("{}-{}", action.data.name, action.slot_display(slot))
        } else {
            action.data.name.clone()
        }
    }

    /// `__range_set`: the sampled frames of one action.
    fn action_range(&self, slot: &Slot) -> (i32, i32) {
        let action = &self.actions[slot.action];
        let mut start = action.range.0 as i32;
        let mut end = action.range.1 as i32;
        if end - start == 1 {
            let frames = action
                .curves(slot.handle)
                .into_iter()
                .flat_map(|c| c.keyframes.iter().map(|k| k.frame));
            let (mut low, mut high) = (f32::MAX, f32::MIN);
            for frame in frames {
                low = low.min(frame);
                high = high.max(frame);
            }
            if low <= high {
                (start, end) = (low as i32, high as i32);
            }
        }
        self.clamp_range(start, end)
    }

    fn clamp_range(&self, mut start: i32, mut end: i32) -> (i32, i32) {
        if start < 0 && !self.x.o.negative_slide {
            start = 0;
        }
        if self.x.o.frame_range {
            start = start.max(self.range.0);
            end = end.min(self.range.1);
        }
        (start, end)
    }

    /// The frames a range is shifted back by.
    fn slide_of(&self, start: i32) -> f32 {
        if (self.x.o.negative_slide && start < 0) || (self.x.o.slide_to_zero && start > 0) {
            start as f32
        } else {
            0.0
        }
    }

    fn action_mode(&mut self) -> Result<(), CommandError> {
        let objects = self.animatable();
        let mut planned = Vec::with_capacity(objects.len());
        for &v in &objects {
            planned.push((v, self.object_actions(v)?));
        }
        // Named tracks (and the whole set of active actions) share one shift.
        let active_mode = self.x.o.animation_mode() == AnimationMode::ActiveActions;
        let shared = |slot: &Slot| match &slot.track {
            Some(track) if !default_track(track) => Some(Some(track.clone())),
            None if active_mode => Some(None),
            _ => None,
        };
        let mut slides: HashMap<Option<String>, i32> = HashMap::new();
        let mut reference = None;
        for (_, actions) in &planned {
            for slot in actions.0.iter().flat_map(|a| &a.slots) {
                let (start, _) = self.action_range(slot);
                reference.get_or_insert(start);
                if let Some(key) = shared(slot)
                    && self.slide_of(start) != 0.0
                {
                    let low = slides.entry(key).or_insert(start);
                    *low = (*low).min(start);
                }
            }
        }
        let step = self.x.o.frame_step.max(1);
        for (v, actions) in planned {
            if actions.0.is_empty() {
                self.bake(v, align(reference, self.range.0, step))?;
                continue;
            }
            let object_slots = actions.0.iter().any(|a| a.slots.iter().any(|s| !s.on_key));
            let key_slots = actions.0.iter().any(|a| a.slots.iter().any(|s| s.on_key));
            let mut has_extra_samplers = false;
            for data in &actions.0 {
                let channels = self.restoring(|g| {
                    let mut channels = Vec::new();
                    let mut last = (g.range.0, g.range.1, 0.0);
                    for slot in &data.slots {
                        // In Blender's sampled branch a shape-key slot does not
                        // initialize extra samplers; the extra-animation hook
                        // errors if no object or armature slot preceded it.
                        has_extra_samplers |= !g.x.o.force_sampling || !slot.on_key || g.x.tree.nodes[v].kind == Type::Armature;
                        if g.x.o.extra_animations && !has_extra_samplers {
                            return Err(failed("Cannot export extra animations: sampled shape-key action has no extra samplers"));
                        }
                        let (start, end) = g.action_range(slot);
                        let slide = shared(slot)
                            .and_then(|key| slides.get(&key).map(|&s| s as f32))
                            .unwrap_or_else(|| {
                                if shared(slot).is_some() { 0.0 } else { g.slide_of(start) }
                            });
                        let start = align(reference, start, step);
                        last = (start, end, slide);
                        g.slot_channels(v, slot, start, end, slide, &mut channels)?;
                    }
                    if g.x.o.bake_animation {
                        let (start, end, slide) = last;
                        if !object_slots && key_slots && g.x.tree.nodes[v].skin.is_none() {
                            let request = Request { objects: vec![v], ..Request::default() };
                            let sampled = g.sample(start, end, &request)?;
                            g.node_channels(v, &sampled, slide, &HashMap::new(), None, &mut channels);
                        }
                        if !key_slots
                            && !g.driven_by_parent(v)?
                            && let Some(morphs) = g.morphs(v)?
                        {
                            let request = Request { weights: vec![morphs], ..Request::default() };
                            let sampled = g.sample(start, end, &request)?;
                            g.weight_channel(v, &sampled, slide, &mut channels);
                        }
                    }
                    Ok(channels)
                });
                // The restored document invalidates what was read through it.
                let channels = channels?;
                let extras = self.extras(data.action);
                let name = self.actions[data.action].data.name.clone();
                if let Some(index) = self.push(name, extras, channels) {
                    match self.x.o.merge_animation {
                        "NLA_TRACK" => {
                            if let Some(track) = data.slots.last().and_then(|s| s.track.clone())
                                && !default_track(&track)
                            {
                                self.merge(&track, index);
                            }
                        }
                        "ACTION" => self.merge(&data.name, index),
                        _ => {}
                    }
                }
            }
        }
        self.pointer_animations()?;
        if active_mode {
            let name = if self.x.o.merged_name.is_empty() {
                "Animation".to_owned()
            } else {
                self.x.o.merged_name.clone()
            };
            self.merges = vec![(name, (0..self.animations.len()).collect())];
        }
        Ok(())
    }

    /// Bind one slot and gather what it animates.
    fn slot_channels(
        &mut self,
        v: usize,
        slot: &Slot,
        start: i32,
        end: i32,
        slide: f32,
        out: &mut Vec<Channel>,
    ) -> Result<(), CommandError> {
        let target = if slot.on_key {
            self.key_owner(v)?
        } else {
            self.handle(v)
        };
        let Some(target) = target else {
            return Ok(());
        };
        let Some(owner) = self.owner(target)? else {
            return Ok(());
        };
        self.set_nla(&owner, false)?;
        self.set_binding(&owner, Some((slot.action, slot.handle)))?;
        let direct = !self.x.o.force_sampling;
        if slot.on_key {
            if direct && self.weight_curves(v, slot, slide, out)? {
                return Ok(());
            }
            if let Some(morphs) = self.morphs(v)? {
                let request = Request { weights: vec![morphs], ..Request::default() };
                let sampled = self.sample(start, end, &request)?;
                self.weight_channel(v, &sampled, slide, out);
            }
            return Ok(());
        }
        let armature = self.x.tree.nodes[v].kind == Type::Armature;
        let (object_animated, bones_animated) =
            self.animated_channels(v, slot.action, slot.handle)?;
        if direct {
            return self.curve_channels(v, slot, start, end, slide, out);
        }
        if armature {
            let driven = self.driven(v)?;
            let request = self.armature_request(v, &driven)?;
            let sampled = self.sample(start, end, &request)?;
            self.armature_channels(
                v,
                &driven,
                &sampled,
                slide,
                &bones_animated,
                Some(&object_animated),
                out,
            );
        } else {
            let request = Request { objects: vec![v], ..Request::default() };
            let sampled = self.sample(start, end, &request)?;
            self.node_channels(v, &sampled, slide, &object_animated, None, out);
        }
        Ok(())
    }

    /// `bake_animation`: an object without actions over the scene range.
    fn bake(&mut self, v: usize, start: i32) -> Result<(), CommandError> {
        let nla = self.x.o.animation_mode() == AnimationMode::NlaTracks;
        if !(self.x.o.bake_animation || nla) || self.actions.is_empty() {
            return Ok(());
        }
        let Some(name) = self.x.tree.info(v).map(|i| i.name.clone()) else {
            return Ok(());
        };
        let end = self.range.1;
        let slide = self.slide_of(start);
        let mut channels = Vec::new();
        let empty = HashMap::new();
        if self.x.tree.nodes[v].kind == Type::Armature {
            let driven = self.driven(v)?;
            let request = self.armature_request(v, &driven)?;
            let sampled = self.sample(start, end, &request)?;
            self.armature_channels(v, &driven, &sampled, slide, &HashMap::new(), None, &mut channels);
        } else if self.x.o.force_sampling {
            let mut request = Request::default();
            if self.x.tree.nodes[v].skin.is_none() {
                request.objects.push(v);
            }
            if !self.driven_by_parent(v)?
                && let Some(morphs) = self.morphs(v)?
            {
                request.weights.push(morphs);
            }
            let sampled = self.sample(start, end, &request)?;
            self.node_channels(v, &sampled, slide, &empty, None, &mut channels);
            self.weight_channel(v, &sampled, slide, &mut channels);
        }
        self.push(name, None, channels);
        Ok(())
    }

    /// Mute every track of the owner except those named `keep`.
    fn solo(&mut self, owner: &Owner, keep: &str) -> Result<(), CommandError> {
        self.set_binding(owner, None)?;
        self.set_nla(owner, true)?;
        for track in &owner.tracks {
            if self.x.engine.value(track.handle)?.int("flag") & (1 << 3) != 0 {
                self.x.engine.nla_track_solo(track.handle, false)?;
            }
            self.x
                .engine
                .set_json(track.handle, "mute", json!(track.name != keep))?;
        }
        Ok(())
    }

    fn track_mode(&mut self) -> Result<(), CommandError> {
        let step = self.x.o.frame_step.max(1);
        let mut reference = None;
        for v in self.animatable() {
            let Some(object) = self.handle(v) else {
                continue;
            };
            let mut owners = Vec::new();
            owners.extend(self.owner(object)?);
            if let Some(key) = self.key_owner(v)? {
                owners.extend(self.owner(key)?);
            }
            let mut names: Vec<String> = Vec::new();
            for track in owners.iter().flat_map(|o| &o.tracks) {
                if !names.contains(&track.name) {
                    names.push(track.name.clone());
                }
            }
            for name in names {
                let (mut low, mut high) = (f32::MAX, f32::MIN);
                for strip in owners
                    .iter()
                    .flat_map(|o| &o.tracks)
                    .filter(|t| t.name == name)
                    .flat_map(|t| &t.strips)
                {
                    low = low.min(strip.start);
                    high = high.max(strip.end);
                }
                let (start, end) = self.clamp_range(low as i32, high as i32);
                reference.get_or_insert(start);
                let slide = self.slide_of(start);
                let start = align(reference, start, step);
                let channels = self.restoring(|g| {
                    let mut has_object = false;
                    let mut has_key = false;
                    for owner in &owners {
                        g.solo(owner, &name)?;
                        if owner.tracks.iter().any(|t| t.name == name) {
                            if owner.handle.old() == object.old() {
                                has_object = true;
                            } else {
                                has_key = true;
                            }
                        }
                    }
                    let mut channels = Vec::new();
                    let empty = HashMap::new();
                    if g.x.tree.nodes[v].kind == Type::Armature {
                        let driven = g.driven(v)?;
                        let request = g.armature_request(v, &driven)?;
                        let sampled = g.sample(start, end, &request)?;
                        g.armature_channels(
                            v,
                            &driven,
                            &sampled,
                            slide,
                            &HashMap::new(),
                            None,
                            &mut channels,
                        );
                    } else {
                        let mut request = Request::default();
                        if has_object {
                            request.objects.push(v);
                        }
                        if has_key && let Some(morphs) = g.morphs(v)? {
                            request.weights.push(morphs);
                        }
                        let sampled = g.sample(start, end, &request)?;
                        g.node_channels(v, &sampled, slide, &empty, None, &mut channels);
                        g.weight_channel(v, &sampled, slide, &mut channels);
                    }
                    Ok(channels)
                })?;
                if let Some(index) = self.push(name.clone(), None, channels) {
                    self.merge(&name, index);
                }
            }
        }
        self.pointer_animations()
    }

    fn scene_mode(&mut self, scene: Handle) -> Result<(), CommandError> {
        let (start, end) = self.range;
        let slide = if self.x.o.slide_to_zero && start > 0 { start as f32 } else { 0.0 };
        let empty = HashMap::new();
        let mut request = Request::default();
        let mut per_object = Vec::new();
        for v in self.animatable() {
            let armature = self.x.tree.nodes[v].kind == Type::Armature;
            let mut driven = Vec::new();
            if armature {
                driven = self.driven(v)?;
                request.armatures.push(v);
                request.objects.push(v);
                for &mesh in &driven {
                    request.weights.extend(self.morphs(mesh)?);
                }
            } else {
                if self.x.tree.nodes[v].skin.is_none() {
                    request.objects.push(v);
                }
                if !self.driven_by_parent(v)? {
                    request.weights.extend(self.morphs(v)?);
                }
            }
            per_object.push((v, armature, driven));
        }
        let sampled = self.sample(start, end, &request)?;
        let mut all = Vec::new();
        for (v, armature, driven) in per_object {
            let mut channels = Vec::new();
            if armature {
                self.armature_channels(
                    v,
                    &driven,
                    &sampled,
                    slide,
                    &HashMap::new(),
                    None,
                    &mut channels,
                );
            } else {
                self.node_channels(v, &sampled, slide, &empty, None, &mut channels);
                self.weight_channel(v, &sampled, slide, &mut channels);
            }
            if self.x.o.scene_split_object {
                let name = self.x.tree.name(v);
                self.push(name, None, channels);
            } else {
                all.append(&mut channels);
            }
        }
        for target in self.data_targets()? {
            let mut channels = self.data_channels(&target, start, end, slide)?;
            if self.x.o.scene_split_object {
                self.push(target.name, None, channels);
            } else {
                all.append(&mut channels);
            }
        }
        if !self.x.o.scene_split_object {
            let name = self.x.id_name(scene);
            self.push(name, None, all);
        }
        Ok(())
    }

    // ---- F-Curve keys without sampling ----

    /// Key frames of a curve group that glTF can express, or none to sample it.
    fn curve_frames(&self, curves: &[&FCurve]) -> Option<Vec<f32>> {
        let first = curves.first()?;
        let mode = first.keyframes.first()?.interpolation;
        if mode > 2 || first.keyframes.len() <= 1 {
            return None;
        }
        let same = curves.iter().all(|c| {
            c.keyframes.len() == first.keyframes.len()
                && c.keyframes
                    .iter()
                    .zip(&first.keyframes)
                    .all(|(a, b)| a.frame == b.frame && a.interpolation == mode)
        });
        same.then(|| first.keyframes.iter().map(|k| k.frame).collect())
    }

    /// Frames inside the exported range, as indices into the keys.
    fn curve_keys(&self, action: usize, frames: &[f32]) -> Vec<usize> {
        let a = &self.actions[action];
        let manual = self
            .x
            .engine
            .value(a.handle)
            .is_ok_and(|v| v.int("flag") & USE_FRAME_RANGE != 0);
        (0..frames.len())
            .filter(|&i| {
                let f = frames[i];
                (self.x.o.negative_slide || f >= 0.0)
                    && (!self.x.o.frame_range
                        || (f >= self.range.0 as f32 && f <= self.range.1 as f32))
                    && (!manual || (f >= a.range.0 && f <= a.range.1))
            })
            .collect()
    }

    fn curve_channels(
        &mut self,
        v: usize,
        slot: &Slot,
        start: i32,
        end: i32,
        slide: f32,
        out: &mut Vec<Channel>,
    ) -> Result<(), CommandError> {
        let mode = self.rotation_mode(v);
        let mut groups: BTreeMap<(Option<String>, &'static str), Vec<(String, FCurve)>> =
            BTreeMap::new();
        for curve in self.actions[slot.action].curves(slot.handle) {
            if curve.keyframes.is_empty() {
                continue;
            }
            let (bone, property) = split_path(&curve.rna_path);
            let Some(path) = gltf_property(property) else {
                continue;
            };
            if bone.is_none() && !rotation_fits(property, &mode) {
                continue;
            }
            groups
                .entry((bone.map(str::to_owned), path))
                .or_default()
                .push((property.to_owned(), curve.clone()));
        }
        let object = self.handle(v);
        let mut bones = HashMap::new();
        if let Some(object) = object
            && self.x.tree.nodes[v].kind == Type::Armature
        {
            for bone in self.x.engine.pose_bones(object)? {
                let value = self.x.engine.value(bone)?;
                bones.insert(
                    value.string("name").to_owned(),
                    value.list("constraints").next().is_some(),
                );
            }
        }
        let mut sampled: Option<Sampled> = None;
        for ((bone, path), curves) in groups {
            let target = match &bone {
                Some(name) => {
                    let found = self.x.tree.nodes[v]
                        .bones
                        .iter()
                        .copied()
                        .find(|&b| &self.x.tree.name(b) == name);
                    match found {
                        Some(found) => found,
                        None => continue,
                    }
                }
                None => v,
            };
            let property = curves[0].0.clone();
            let refs: Vec<&FCurve> = curves.iter().map(|c| &c.1).collect();
            let mixed = curves.iter().any(|c| c.0 != property);
            let constrained = bone
                .as_ref()
                .is_some_and(|name| bones.get(name) == Some(&true));
            let frames = (!mixed && !constrained && !property.starts_with("delta_"))
                .then(|| self.curve_frames(&refs))
                .flatten();
            let Some(frames) = frames else {
                if sampled.is_none() {
                    let request = Request {
                        objects: vec![v],
                        armatures: if self.x.tree.nodes[v].kind == Type::Armature {
                            vec![v]
                        } else {
                            Vec::new()
                        },
                        weights: Vec::new(),
                    };
                    sampled = Some(self.sample(start, end, &request)?);
                }
                let animated = HashMap::from([(path, self.x.o.interpolation_fallback)]);
                if let Some(sampled) = &sampled {
                    self.node_channels(target, sampled, slide, &animated, Some(&[path]), out);
                }
                continue;
            };
            self.curve_channel(v, target, bone.is_some(), path, &property, &refs, &frames, slot, slide, out)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn curve_channel(
        &mut self,
        v: usize,
        target: usize,
        is_bone: bool,
        path: &'static str,
        property: &str,
        curves: &[&FCurve],
        frames: &[f32],
        slot: &Slot,
        slide: f32,
        out: &mut Vec<Channel>,
    ) -> Result<(), CommandError> {
        let keys = self.curve_keys(slot.action, frames);
        let (Some(node), Some(object)) = (self.x.tree.nodes[target].node, self.handle(v)) else {
            return Ok(());
        };
        if keys.is_empty() {
            return Ok(());
        }
        let components = match property {
            "rotation_quaternion" | "rotation_axis_angle" => 4,
            _ => 3,
        };
        // Components without a curve keep the authored value.
        let mut authored = [0.0f32; 4];
        let source = if is_bone {
            let name = self.x.tree.name(target);
            let mut found = None;
            for bone in self.x.engine.pose_bones(object)? {
                if self.x.engine.value(bone)?.string("name") == name {
                    found = Some(bone);
                }
            }
            found
        } else {
            Some(object)
        };
        if let Some(source) = source
            && let Ok(Value::Array(list)) = self.x.engine.get_json(source, property)
        {
            for (slot, value) in authored.iter_mut().zip(list) {
                *slot = value.as_f64().unwrap_or(0.0) as f32;
            }
        }
        let axis = axis_basis(self.x.o.yup);
        let correction = if is_bone {
            let parent = self.x.tree.nodes[target]
                .parent
                .filter(|&p| self.x.tree.nodes[p].kind == Type::Bone);
            let rest = |g: &Self, bone: usize| {
                let n = &g.x.tree.nodes[bone];
                n.object
                    .zip(n.bone)
                    .map_or(Mat4::IDENTITY, |(o, b)| g.x.tree.armatures[&o].bones[b].rest)
            };
            match parent {
                Some(parent) => inverse(rest(self, parent)) * rest(self, target),
                None => axis * rest(self, target),
            }
        } else if self.x.tree.info(v).is_some_and(|i| i.parent != 0) {
            let matrix = self.x.engine.value(object)?.floats::<16>("parentinv");
            Mat4::from_cols_array(&matrix)
        } else {
            Mat4::IDENTITY
        };
        let kind = &self.x.tree.nodes[target].kind;
        let turn = (!is_bone
            && ((*kind == Type::Camera && self.x.o.cameras)
                || (*kind == Type::Light && self.x.o.lights)))
        .then(|| Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2));
        let yup = self.x.o.yup && !is_bone;
        let base = decompose(correction).1;
        let convert = |value: [f32; 4]| -> [f32; 4] {
            match path {
                "translation" => {
                    let t = correction.transform_point3(Vec3::new(value[0], value[1], value[2]));
                    if yup { [t.x, t.z, -t.y, 0.0] } else { [t.x, t.y, t.z, 0.0] }
                }
                "scale" => {
                    let diagonal = Mat4::from_scale(Vec3::new(value[0], value[1], value[2]));
                    let s = decompose(correction * diagonal).2;
                    if yup { [s.x, s.z, s.y, 0.0] } else { [s.x, s.y, s.z, 0.0] }
                }
                _ => {
                    let q = match property {
                        "rotation_euler" => Quat::from_euler(EulerRot::ZYX, value[2], value[1], value[0]),
                        "rotation_axis_angle" => Vec3::new(value[1], value[2], value[3])
                            .try_normalize()
                            .map_or(Quat::IDENTITY, |a| Quat::from_axis_angle(a, value[0])),
                        _ => {
                            let q = Quat::from_xyzw(value[1], value[2], value[3], value[0]);
                            if q.length_squared() > 0.0 { q.normalize() } else { Quat::IDENTITY }
                        }
                    };
                    let q = (base * turn.map_or(q, |c| q * c)).normalize();
                    if yup { [q.x, q.z, -q.y, q.w] } else { q.to_array() }
                }
            }
        };
        let component = |index: usize| curves.iter().find(|c| c.array_index as usize == index);
        let value_at = |key: usize, pick: &dyn Fn(&Keyframe) -> f32| -> [f32; 4] {
            let mut out = authored;
            for (index, slot) in out.iter_mut().enumerate().take(components) {
                if let Some(curve) = component(index) {
                    *slot = pick(&curve.keyframes[key]);
                }
            }
            out
        };
        let mode = curves[0].keyframes[0].interpolation;
        let cubic = mode == 2;
        let width = if path == "rotation" { 4 } else { 3 };
        let tangent = |k: &Keyframe, handle: [f32; 2]| {
            let run = handle[0] - k.co[0];
            if run == 0.0 { k.co[1] } else { k.co[1] + (handle[1] - k.co[1]) / run }
        };
        let mut values = Vec::new();
        for &key in &keys {
            let value = convert(value_at(key, &|k| k.co[1]));
            let spread = |raw: [f32; 4]| {
                let raw = convert(raw);
                std::array::from_fn::<f32, 4, _>(|i| self.fps * (raw[i] - value[i]))
            };
            if cubic {
                let incoming = if key == 0 {
                    value_at(key, &|k| k.co[1])
                } else {
                    value_at(key, &|k| tangent(k, k.handle_left))
                };
                values.extend_from_slice(&spread(incoming)[..width]);
            }
            values.extend_from_slice(&value[..width]);
            if cubic {
                let outgoing = if key + 1 == frames.len() {
                    value_at(key, &|k| k.co[1])
                } else {
                    value_at(key, &|k| tangent(k, k.handle_right))
                };
                values.extend_from_slice(&spread(outgoing)[..width]);
            }
        }
        let times = keys.iter().map(|&k| (frames[k] - slide) / self.fps).collect();
        let input = self.input(times);
        let output = self.x.doc.floats(&values, width, false, None);
        out.push(Channel {
            node: Some(node),
            path: path.into(),
            input,
            output,
            interpolation: match mode {
                0 => "STEP",
                1 => "LINEAR",
                _ => "CUBICSPLINE",
            },
        });
        Ok(())
    }

    /// Weights straight from the shape key curves; false asks for sampling.
    fn weight_curves(
        &mut self,
        v: usize,
        slot: &Slot,
        slide: f32,
        out: &mut Vec<Channel>,
    ) -> Result<bool, CommandError> {
        let Some((_, set, blocks)) = self.morphs(v)? else {
            return Ok(true);
        };
        let curves: Vec<FCurve> = self.actions[slot.action]
            .curves(slot.handle)
            .into_iter()
            .filter(|c| !c.keyframes.is_empty())
            .cloned()
            .collect();
        let targets: Vec<Option<&FCurve>> = blocks
            .iter()
            .map(|&b| {
                let name = set.blocks[b].name.replace('\\', "\\\\").replace('"', "\\\"");
                let path = format!("key_blocks[\"{name}\"].value");
                curves.iter().find(|c| c.rna_path == path)
            })
            .collect();
        let present: Vec<&FCurve> = targets.iter().flatten().copied().collect();
        let Some(frames) = self.curve_frames(&present) else {
            return Ok(present.is_empty());
        };
        let keys = self.curve_keys(slot.action, &frames);
        let Some(node) = self.x.tree.nodes[v].node else {
            return Ok(true);
        };
        if keys.is_empty() {
            return Ok(true);
        }
        let mode = present[0].keyframes[0].interpolation;
        let tangent = |k: &Keyframe, handle: [f32; 2]| {
            let run = handle[0] - k.co[0];
            if run == 0.0 { k.co[1] } else { k.co[1] + (handle[1] - k.co[1]) / run }
        };
        let mut values = Vec::new();
        for &key in &keys {
            let row = |pick: &dyn Fn(&Keyframe) -> f32, out: &mut Vec<f32>, base: Option<&Vec<f32>>| {
                for (i, curve) in targets.iter().enumerate() {
                    let raw = curve.map_or(set.blocks[blocks[i]].value, |c| pick(&c.keyframes[key]));
                    out.push(base.map_or(raw, |base| self.fps * (raw - base[i])));
                }
            };
            let mut value = Vec::with_capacity(targets.len());
            row(&|k| k.co[1], &mut value, None);
            if mode == 2 {
                if key == 0 {
                    row(&|k| k.co[1], &mut values, Some(&value));
                } else {
                    row(&|k| tangent(k, k.handle_left), &mut values, Some(&value));
                }
            }
            values.extend_from_slice(&value);
            if mode == 2 {
                if key + 1 == frames.len() {
                    row(&|k| k.co[1], &mut values, Some(&value));
                } else {
                    row(&|k| tangent(k, k.handle_right), &mut values, Some(&value));
                }
            }
        }
        let times = keys.iter().map(|&k| (frames[k] - slide) / self.fps).collect();
        let input = self.input(times);
        let output = self.x.doc.floats(&values, 1, false, None);
        out.push(Channel {
            node: Some(node),
            path: "weights".into(),
            input,
            output,
            interpolation: match mode {
                0 => "STEP",
                1 => "LINEAR",
                _ => "CUBICSPLINE",
            },
        });
        Ok(true)
    }

    // ---- KHR_animation_pointer ----

    /// Written materials, lights and cameras with the values they can animate.
    fn data_targets(&mut self) -> Result<Vec<DataTarget>, CommandError> {
        let mut targets = Vec::new();
        if !self.x.o.pointer_animation {
            return Ok(targets);
        }
        for (index, material, gathered) in &self.x.materials.written {
            let mut owners = Vec::new();
            let mut paths = Vec::new();
            let mut color = None;
            let mut alpha = None;
            for pointer in &gathered.pointers {
                let refs: Vec<&PathRef> = match &pointer.kind {
                    PointerKind::Color(p)
                    | PointerKind::Alpha(p)
                    | PointerKind::Scalar(p)
                    | PointerKind::Occlusion(p, _)
                    | PointerKind::Specular(p)
                    | PointerKind::Attenuation(p)
                    | PointerKind::Rotation(p) => vec![p],
                    PointerKind::Emissive(a, b, ..) | PointerKind::EmissiveStrength(a, b, ..) => {
                        a.iter().chain(b.iter()).collect()
                    }
                    PointerKind::Transform(_, refs, ..) => refs.iter().collect(),
                };
                for path in refs {
                    if !owners.contains(&path.tree) {
                        owners.push(path.tree);
                    }
                }
                let base = pointer.pointer == "pbrMetallicRoughness/baseColorFactor";
                match &pointer.kind {
                    PointerKind::Color(p) if base => color = Some(p.clone()),
                    PointerKind::Alpha(p) if base => alpha = Some(p.clone()),
                    kind => {
                        let width = match kind {
                            PointerKind::Color(_) | PointerKind::Emissive(..) => 3,
                            PointerKind::Transform(..) => 2,
                            _ => 1,
                        };
                        // A texture rotation shares the conversion of its Mapping node.
                        let prefix = pointer.pointer.rsplit_once('/').map_or("", |p| p.0);
                        let vector_type = gathered.pointers.iter().find_map(|p| match &p.kind {
                            PointerKind::Transform(_, _, _, t) if p.pointer.starts_with(prefix) => {
                                Some(t.clone())
                            }
                            _ => None,
                        });
                        paths.push(DataPath {
                            pointer: format!("/materials/{index}/{}", pointer.pointer),
                            width,
                            source: Source::Material(pointer.clone(), vector_type),
                        });
                    }
                }
            }
            if color.is_some() || alpha.is_some() {
                paths.push(DataPath {
                    pointer: format!("/materials/{index}/pbrMetallicRoughness/baseColorFactor"),
                    width: 4,
                    source: Source::BaseColor(color, alpha),
                });
            }
            if !paths.is_empty() {
                targets.push(DataTarget {
                    name: self.x.id_name(*material),
                    owners,
                    paths,
                });
            }
        }
        for (index, data) in self.x.cameras.clone() {
            let value = self.x.engine.value(data)?;
            let ortho = value.int("type") == 1;
            let rows: &[(&str, CameraValue)] = if ortho {
                &[
                    ("orthographic/xmag", CameraValue::Xmag),
                    ("orthographic/ymag", CameraValue::Ymag),
                    ("orthographic/zfar", CameraValue::Far),
                    ("orthographic/znear", CameraValue::Near),
                ]
            } else {
                &[
                    ("perspective/zfar", CameraValue::Far),
                    ("perspective/znear", CameraValue::Near),
                    ("perspective/yfov", CameraValue::Yfov),
                ]
            };
            targets.push(DataTarget {
                name: self.x.id_name(data),
                owners: vec![data],
                paths: rows
                    .iter()
                    .map(|&(path, value)| DataPath {
                        pointer: format!("/cameras/{index}/{path}"),
                        width: 1,
                        source: Source::Camera(data, value),
                    })
                    .collect(),
            });
        }
        for (index, data) in self.x.light_data.clone() {
            let value = self.x.engine.value(data)?;
            let kind = value.int("type");
            let custom = self
                .x
                .engine
                .get_json(data, "use_custom_distance")
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let tree = if value.ptr("nodetree") != 0 {
                self.x.engine.ptr(data, "nodetree")?
            } else {
                None
            };
            let mut rows = vec![
                ("color", 3, LightValue::Color),
                ("intensity", 1, LightValue::Intensity(kind == 1)),
            ];
            if custom {
                rows.push(("range", 1, LightValue::Range));
            }
            if kind == 2 {
                rows.push(("spot.innerConeAngle", 1, LightValue::Inner));
                rows.push(("spot.outerConeAngle", 1, LightValue::Outer));
            }
            targets.push(DataTarget {
                name: self.x.id_name(data),
                owners: std::iter::once(data).chain(tree).collect(),
                paths: rows
                    .into_iter()
                    .map(|(path, width, value)| DataPath {
                        pointer: format!(
                            "/extensions/KHR_lights_punctual/lights/{index}/{path}"
                        ),
                        width,
                        source: Source::Light(data, value),
                    })
                    .collect(),
            });
        }
        Ok(targets)
    }

    /// One animation per action (or track) of each pointer datablock.
    fn pointer_animations(&mut self) -> Result<(), CommandError> {
        let mode = self.x.o.animation_mode();
        for target in self.data_targets()? {
            let mut owners = Vec::new();
            for &handle in &target.owners {
                owners.extend(self.owner(handle)?);
            }
            let mut takes: Vec<(String, Option<(usize, i32)>, Option<String>, usize)> = Vec::new();
            for (o, owner) in owners.iter().enumerate() {
                if mode == AnimationMode::NlaTracks {
                    for track in &owner.tracks {
                        takes.push((track.name.clone(), None, Some(track.name.clone()), o));
                    }
                    continue;
                }
                if let Some((action, slot)) = owner.action {
                    let name = self.actions[action].data.name.clone();
                    takes.push((name, Some((action, slot)), None, o));
                }
                if mode == AnimationMode::Actions {
                    for track in owner.tracks.iter().filter(|t| t.strips.len() == 1) {
                        if let (Some(&action), Some(&slot)) =
                            (self.by_old.get(&track.strips[0].action), track.slots.first())
                        {
                            let name = self.actions[action].data.name.clone();
                            takes.push((name, Some((action, slot)), Some(track.name.clone()), o));
                        }
                    }
                }
            }
            for (name, binding, track, o) in takes {
                let owner = owners[o].clone();
                let (start, end) = match binding {
                    Some((action, handle)) => self.action_range(&Slot {
                        action,
                        handle,
                        on_key: false,
                        track: None,
                    }),
                    None => {
                        let strips = owner.tracks.iter().filter(|t| t.name == name);
                        let (mut low, mut high) = (f32::MAX, f32::MIN);
                        for strip in strips.flat_map(|t| &t.strips) {
                            low = low.min(strip.start);
                            high = high.max(strip.end);
                        }
                        self.clamp_range(low as i32, high as i32)
                    }
                };
                let slide = self.slide_of(start);
                let channels = self.restoring(|g| {
                    match binding {
                        Some(binding) => {
                            g.set_nla(&owner, false)?;
                            g.set_binding(&owner, Some(binding))?;
                        }
                        None => g.solo(&owner, &name)?,
                    }
                    g.data_channels(&target, start, end, slide)
                })?;
                let extras = binding.and_then(|(action, _)| self.extras(action));
                if let Some(index) = self.push(name.clone(), extras, channels) {
                    match (self.x.o.merge_animation, &track) {
                        ("NLA_TRACK", Some(track)) if !default_track(track) => {
                            self.merge(track, index);
                        }
                        ("ACTION", _) => self.merge(&name, index),
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }

    /// Sample every path of a datablock; constant ones are not channels.
    fn data_channels(
        &mut self,
        target: &DataTarget,
        start: i32,
        end: i32,
        slide: f32,
    ) -> Result<Vec<Channel>, CommandError> {
        let step = self.x.o.frame_step.max(1) as usize;
        let frames: Vec<i32> = (start..=end).step_by(step).collect();
        let mut columns: Vec<Vec<f32>> = target
            .paths
            .iter()
            .map(|p| Vec::with_capacity(frames.len() * p.width))
            .collect();
        for &frame in &frames {
            self.x.engine.frame_set(frame)?;
            for (path, column) in target.paths.iter().zip(&mut columns) {
                let value = self.data_value(&path.source)?;
                column.extend((0..path.width).map(|i| value[i]));
            }
        }
        let mut channels = Vec::new();
        for (path, values) in target.paths.iter().zip(columns) {
            if values.is_empty() || constant(&values, path.width) {
                continue;
            }
            let times = frames
                .iter()
                .map(|&f| (f as f32 - slide) / self.pointer_fps)
                .collect();
            let input = self.input(times);
            let output = self.x.doc.floats(&values, path.width, false, None);
            channels.push(Channel {
                node: None,
                path: path.pointer.clone(),
                input,
                output,
                interpolation: self.x.o.interpolation_fallback,
            });
        }
        Ok(channels)
    }

    fn socket(&self, path: &PathRef) -> Result<[f32; 4], CommandError> {
        let tree = self.x.engine.evaluated_value(path.tree)?;
        let found = tree
            .list("nodes")
            .find(|n| {
                let name = n.string("name").replace('\\', "\\\\").replace('"', "\\\"");
                path.path.starts_with(&format!("nodes[\"{name}\"]."))
            })
            .and_then(|node| {
                let (rest, _) = path.path.rsplit_once("].default_value")?;
                let (list, index) = rest.rsplit_once('[')?;
                let list = if list.ends_with("outputs") { "outputs" } else { "inputs" };
                node.list(list).nth(index.parse().ok()?)?.follow("default_value")
            });
        Ok(found.map_or([0.0; 4], socket_value))
    }

    fn data_value(&mut self, source: &Source) -> Result<[f32; 4], CommandError> {
        let one = |v: f32| [v, 0.0, 0.0, 0.0];
        Ok(match source {
            Source::BaseColor(color, alpha) => {
                let mut out = [1.0; 4];
                if let Some(color) = color {
                    out[..3].copy_from_slice(&self.socket(color)?[..3]);
                }
                if let Some(alpha) = alpha {
                    out[3] = self.socket(alpha)?[0];
                }
                out
            }
            Source::Material(pointer, vector_type) => match &pointer.kind {
                PointerKind::Color(p) | PointerKind::Alpha(p) | PointerKind::Scalar(p) => {
                    self.socket(p)?
                }
                PointerKind::Occlusion(p, reverse) => {
                    let v = self.socket(p)?[0];
                    one(if *reverse { 1.0 - v } else { v })
                }
                PointerKind::Specular(p) => one((self.socket(p)?[0] * 2.0).min(1.0)),
                PointerKind::Attenuation(p) => {
                    let v = self.socket(p)?[0];
                    one(if v != 0.0 { 1.0 / v } else { 1e13 })
                }
                PointerKind::Rotation(p) => {
                    let v = self.socket(p)?;
                    match vector_type {
                        // A Mapping rotation is a vector turning about Z.
                        Some(t) if pointer.pointer.ends_with("KHR_texture_transform/rotation") => {
                            one(if t == "TEXTURE" { -v[2] } else { v[2] })
                        }
                        _ => one(v[0]),
                    }
                }
                PointerKind::Emissive(color, strength, factor, fixed)
                | PointerKind::EmissiveStrength(color, strength, factor, fixed) => {
                    let color = match color {
                        Some(p) => {
                            let v = self.socket(p)?;
                            [v[0], v[1], v[2]]
                        }
                        None => factor.map(|f| f as f32),
                    };
                    let strength = match strength {
                        Some(p) => self.socket(p)?[0],
                        None => *fixed as f32,
                    };
                    let scaled = color.map(|c| c * strength);
                    let top = scaled.into_iter().fold(0.0f32, f32::max);
                    if matches!(pointer.kind, PointerKind::EmissiveStrength(..)) {
                        one(if top > 1.0 { top } else { 1.0 })
                    } else {
                        let divide = if top > 1.0 { top } else { 1.0 };
                        [scaled[0] / divide, scaled[1] / divide, scaled[2] / divide, 0.0]
                    }
                }
                PointerKind::Transform(component, paths, stored, vector_type) => {
                    let mut values = *stored;
                    for (value, path) in values.iter_mut().zip(paths) {
                        let v = self.socket(path)?;
                        *value = [v[0], v[1], v[2]].map(f64::from);
                    }
                    let [location, rotation, scale] = values;
                    let (offset, _, size) =
                        transform_values(vector_type, location, rotation[2], scale)
                            .unwrap_or(([0.0, 0.0], 0.0, [1.0, 1.0]));
                    let v = if *component == 0 { offset } else { size };
                    [v[0] as f32, v[1] as f32, 0.0, 0.0]
                }
            },
            Source::Camera(data, value) => {
                let camera = self.x.engine.evaluated_value(*data)?;
                let angle = || {
                    let fit = camera.int("sensor_fit");
                    let sensor = camera.float(if fit == 2 { "sensor_y" } else { "sensor_x" });
                    f64::from(2.0 * (sensor / (2.0 * camera.float("lens"))).atan())
                };
                let ortho = |wide: bool| {
                    let (width, height) = nodes::render_size(self.x);
                    let side = if wide { width } else { height };
                    camera.float("ortho_scale") * (side / width.max(height)) as f32 / 2.0
                };
                one(match value {
                    CameraValue::Near => camera.float("clipsta"),
                    CameraValue::Far => camera.float("clipend"),
                    CameraValue::Yfov => angle() as f32,
                    CameraValue::Xmag => ortho(true),
                    CameraValue::Ymag => ortho(false),
                })
            }
            Source::Light(data, value) => {
                let light = self.x.engine.evaluated_value(*data)?;
                let emission = |input: &str| {
                    light
                        .follow("nodetree")?
                        .list("nodes")
                        .find(|n| n.string("idname") == "ShaderNodeEmission")?
                        .list("inputs")
                        .find(|s| s.string("identifier") == input)?
                        .follow("default_value")
                        .map(socket_value)
                };
                match value {
                    LightValue::Color => {
                        let mut color = [light.float("r"), light.float("g"), light.float("b"), 0.0];
                        if let Some(e) = emission("Color") {
                            for i in 0..3 {
                                color[i] *= e[i];
                            }
                        }
                        color
                    }
                    LightValue::Intensity(sun) => {
                        let mut v = light.float("energy");
                        if let Some(strength) = emission("Strength")
                            && *sun
                        {
                            v *= strength[0];
                        }
                        if !*sun && self.x.o.lighting() == Lighting::Spec {
                            v *= 683.0;
                        }
                        one(v)
                    }
                    LightValue::Range => one(light.float("att_dist")),
                    LightValue::Outer => one(light.float("spotsize") * 0.5),
                    LightValue::Inner => {
                        let half = light.float("spotsize") * 0.5;
                        one(half - half * light.float("spotblend"))
                    }
                }
            }
        })
    }

    /// Merge, apply the pointer conversion and write the JSON records.
    fn finish(mut self, animated: &mut HashSet<String>) {
        let mut removed = HashSet::new();
        for (name, list) in std::mem::take(&mut self.merges) {
            let Some(&base) = list.first() else {
                continue;
            };
            self.animations[base].name = name;
            let mut seen: HashSet<(Option<usize>, String)> = self.animations[base]
                .channels
                .iter()
                .map(|c| (c.node, c.path.clone()))
                .collect();
            for &other in &list[1..] {
                if other == base || !removed.insert(other) {
                    continue;
                }
                let channels = std::mem::take(&mut self.animations[other].channels);
                if let Some(extras) = self.animations[other].extras.take() {
                    match (&mut self.animations[base].extras, extras) {
                        (Some(Value::Object(into)), Value::Object(from)) => into.extend(from),
                        (slot, extras) => *slot = Some(extras),
                    }
                }
                for channel in channels {
                    if seen.insert((channel.node, channel.path.clone())) {
                        self.animations[base].channels.push(channel);
                    }
                }
            }
        }
        let convert = self.x.o.convert_to_pointer;
        for (index, animation) in std::mem::take(&mut self.animations).into_iter().enumerate() {
            if removed.contains(&index) {
                continue;
            }
            let mut channels = Vec::with_capacity(animation.channels.len());
            let mut samplers = Vec::with_capacity(animation.channels.len());
            for channel in animation.channels {
                let pointer = match channel.node {
                    None => Some(channel.path.clone()),
                    Some(node) if convert => Some(format!("/nodes/{node}/{}", channel.path)),
                    Some(_) => None,
                };
                let target = match pointer {
                    Some(pointer) => {
                        self.x.doc.uses("KHR_animation_pointer", false);
                        if let Some(rest) = pointer.strip_prefix("/materials/")
                            && let Some((material, path)) = rest.split_once('/')
                            && let Some((_, below)) = path.split_once("extensions/")
                        {
                            let extension = below.split('/').next().unwrap_or(below);
                            animated.insert(format!("{material}/{extension}"));
                        }
                        json!({"path": "pointer", "extensions": {"KHR_animation_pointer": {"pointer": pointer}}})
                    }
                    None => json!({"node": channel.node, "path": channel.path}),
                };
                channels.push(json!({"sampler": samplers.len(), "target": target}));
                samplers.push(json!({
                    "input": channel.input,
                    "interpolation": channel.interpolation,
                    "output": channel.output,
                }));
            }
            let mut record = Map::new();
            record.insert("name".into(), json!(animation.name));
            record.insert("channels".into(), Value::Array(channels));
            record.insert("samplers".into(), Value::Array(samplers));
            if let Some(extras) = animation.extras {
                record.insert("extras".into(), extras);
            }
            self.x.doc.animations.push(Value::Object(record));
        }
    }
}

/// The stored value of a node socket.
fn socket_value(value: Data<'_>) -> [f32; 4] {
    match value.ty() {
        "bNodeSocketValueRGBA" => value.floats::<4>("value"),
        "bNodeSocketValueVector" => {
            let v = value.floats::<3>("value");
            [v[0], v[1], v[2], 0.0]
        }
        _ => [value.float("value"), 0.0, 0.0, 0.0],
    }
}

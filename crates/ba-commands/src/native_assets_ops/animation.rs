//! glTF skin nodes and animation channels. Mesh positions are already in world
//! space, so their nodes are either identity skins or relative object motion.
use super::{deform::Deformations, gltf};
use ba_core::dom::{Handle, NativeEngine};
use ba_protocol::CommandError;
use ba_scene_graph::Id;
use glam::{DMat4, DQuat, DVec3, Mat4};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

mod clips;

pub(super) use clips::AnimationMode;

pub(super) type Affine = [f32; 12];
type Trs = (DVec3, DQuat, DVec3);

pub(super) struct Frame {
    pub transforms: HashMap<Id, Affine>,
    camera_fovs: HashMap<Id, f32>,
}

impl Frame {
    pub(super) fn transforms(transforms: HashMap<Id, Affine>) -> Self {
        Self { transforms, camera_fovs: HashMap::new() }
    }

    pub(super) fn capture(engine: &NativeEngine, camera_fovs: bool) -> Self {
        let snapshot = engine.snapshot();
        let transforms = ba_core::scene::entities(&snapshot)
            .map(|entity| (entity.id, entity.transform))
            .collect();
        let camera_fovs = if camera_fovs {
            let render = snapshot.render_settings();
            let width = f64::from(render.width) * f64::from(render.aspect[0]);
            let height = f64::from(render.height) * f64::from(render.aspect[1]);
            let aspect = width / height;
            ba_core::scene::ids(&snapshot, snapshot.root_record().cameras)
                .filter_map(|id| {
                    let camera = snapshot.camera(id)?;
                    if camera.projection != 1 || camera.lens_mm <= 0. || !aspect.is_finite() {
                        return None;
                    }
                    let sensor = if camera.fit == 2 {
                        camera.sensor_y_mm
                    } else {
                        camera.sensor_x_mm
                    };
                    let horizontal = camera.fit == 1 || (camera.fit == 0 && width >= height);
                    let tangent = f64::from(sensor) / (2. * f64::from(camera.lens_mm));
                    let vertical = if horizontal { tangent / aspect } else { tangent };
                    let yfov = (2. * vertical.atan()) as f32;
                    (yfov.is_finite() && yfov > 0.).then_some((camera.entity, yfov))
                })
                .collect()
        } else {
            HashMap::new()
        };
        Self { transforms, camera_fovs }
    }
}

pub(super) fn fps(engine: &NativeEngine) -> Result<f64, CommandError> {
    let scene = engine.active_scene()?;
    let number = |key, fallback| {
        engine
            .get_json(scene, key)
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(fallback)
    };
    Ok(number("render.fps", 24.) / number("render.fps_base", 1.))
}

fn matrix(t: &Affine) -> DMat4 {
    let t = t.map(f64::from);
    DMat4::from_cols_array(&[
        t[0], t[4], t[8], 0., t[1], t[5], t[9], 0., t[2], t[6], t[10], 0., t[3], t[7], t[11], 1.,
    ])
}

fn axes(y_up: bool) -> DMat4 {
    if !y_up {
        return DMat4::IDENTITY;
    }
    // Blender Z-up to glTF Y-up: (x, y, z) becomes (x, z, -y).
    DMat4::from_cols_array(&[
        1., 0., 0., 0., 0., 0., -1., 0., 0., 1., 0., 0., 0., 0., 0., 1.,
    ])
}

fn decompose(m: DMat4) -> Option<Trs> {
    let (scale, rotation, translation) = m.to_scale_rotation_translation();
    let rebuilt = DMat4::from_scale_rotation_translation(scale, rotation, translation);
    let size = m
        .to_cols_array()
        .iter()
        .fold(1.0_f64, |a, v| a.max(v.abs()));
    let close = rebuilt
        .to_cols_array()
        .iter()
        .zip(m.to_cols_array())
        .all(|(a, b)| (a - b).abs() <= 1e-5 * size);
    (close && rotation.is_finite() && scale.is_finite()).then_some((
        translation,
        rotation.normalize(),
        scale,
    ))
}

fn approx_trs(m: DMat4) -> Trs {
    let (mut scale, mut rotation, translation) = m.to_scale_rotation_translation();
    if !scale.is_finite() {
        scale = DVec3::ONE;
    }
    if !rotation.is_finite() || rotation.length_squared() == 0. {
        rotation = DQuat::IDENTITY;
    }
    (translation, rotation.normalize(), scale)
}

fn floats<const N: usize>(value: &Value, fallback: [f64; N]) -> [f64; N] {
    let Some(list) = value.as_array().filter(|list| list.len() == N) else {
        return fallback;
    };
    std::array::from_fn(|i| list[i].as_f64().unwrap_or(fallback[i]))
}

fn node_trs(node: &Value) -> Trs {
    (
        DVec3::from_array(floats(&node["translation"], [0.; 3])),
        DQuat::from_array(floats(&node["rotation"], [0., 0., 0., 1.])),
        DVec3::from_array(floats(&node["scale"], [1.; 3])),
    )
}

fn pose_node(name: &str, matrix: DMat4, warnings: &mut Vec<String>) -> (Value, DMat4) {
    let (t, r, s) = decompose(matrix).unwrap_or_else(|| {
        warnings.push(format!("'{name}': its local armature transform shears; approximated by translation, rotation and scale"));
        approx_trs(matrix)
    });
    (
        json!({"name":name,"translation":t.to_array(),"rotation":r.to_array(),"scale":s.to_array()}),
        DMat4::from_scale_rotation_translation(s, r, t),
    )
}

fn list<'a>(root: &'a mut Value, key: &str) -> &'a mut Vec<Value> {
    if !root[key].is_array() {
        root[key] = json!([]);
    }
    root[key].as_array_mut().expect("an array was just ensured")
}

fn push(root: &mut Value, key: &str, value: Value) -> usize {
    let list = list(root, key);
    list.push(value);
    list.len() - 1
}

struct Writer<'a> {
    json: &'a mut Value,
    bin: &'a mut Vec<u8>,
    base_len: usize,
}

impl Writer<'_> {
    fn accessor(&mut self, values: &[f32], kind: &str, bounds: bool) -> usize {
        self.bin.resize(self.bin.len().next_multiple_of(4), 0);
        let offset = self.base_len + self.bin.len();
        for value in values {
            self.bin.extend(value.to_le_bytes());
        }
        let width = match kind {
            "SCALAR" => 1,
            "VEC3" => 3,
            "VEC4" => 4,
            "MAT4" => 16,
            _ => unreachable!(),
        };
        let view = push(
            self.json,
            "bufferViews",
            json!({"buffer":0,"byteOffset":offset,"byteLength":values.len() * 4}),
        );
        let mut accessor = json!({"bufferView":view,"componentType":5126,"count":values.len() / width,"type":kind});
        if bounds {
            let low = values.iter().copied().fold(f32::INFINITY, f32::min);
            let high = values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            accessor["min"] = json!([low]);
            accessor["max"] = json!([high]);
        }
        push(self.json, "accessors", accessor)
    }

    fn finish(&mut self) {
        self.bin.resize(self.bin.len().next_multiple_of(4), 0);
        if !self.json["buffers"].is_array() {
            self.json["buffers"] = json!([{}]);
        }
        self.json["buffers"][0]["byteLength"] = json!(self.base_len + self.bin.len());
    }

    fn append_deformations(
        &mut self,
        deform: &Deformations,
        mesh_nodes: &[(usize, Id)],
        axes: DMat4,
        warnings: &mut Vec<String>,
    ) -> Vec<usize> {
        for &(index, id) in mesh_nodes {
            let d = &deform.meshes[&id];
            if let Some(skin) = d.rig {
                self.json["nodes"][index]["skin"] = json!(skin);
            }
            let mesh_index = self.json["nodes"][index]["mesh"].as_u64().unwrap() as usize;
            let mesh = &mut self.json["meshes"][mesh_index];
            // Importers that move a skinned mesh off its node name it by this.
            mesh["name"] = json!(d.name);
            if !d.morphs.is_empty() {
                mesh["weights"] = json!(d.morphs.iter().map(|m| m.weight).collect::<Vec<_>>());
                mesh["extras"]["targetNames"] =
                    json!(d.morphs.iter().map(|m| &m.name).collect::<Vec<_>>());
            }
        }
        let mut rig_nodes = Vec::with_capacity(deform.rigs.len());
        for (rig_index,rig) in deform.rigs.iter().enumerate() {
            let loose = deform.is_loose(rig_index);
            let world = axes * rig.world.as_dmat4();
            // Unbound armatures retain their object basis. Their inverse binds
            // describe each joint relative to that skeleton, not a mesh's world bind.
            let armature_world = if loose { world * axes.transpose() } else { world };
            let bind = rig
                .joints
                .iter()
                .flat_map(|b| {
                    let inverse = (axes * b.rest.as_dmat4()).inverse();
                    let inverse = if loose { inverse * armature_world } else { inverse };
                    inverse.as_mat4().to_cols_array()
                })
                .collect::<Vec<_>>();
            let ibm = self.accessor(&bind, "MAT4", false);
            let (mut armature, written_world) = pose_node(&rig.name, armature_world, warnings);
            if let Some(extras)=deform.armature_extras.get(&rig_index) {
                armature["extras"]=extras.clone();
            }
            let index = push(self.json, "nodes", armature);
            rig_nodes.push(index);
            list(&mut self.json["scenes"][0], "nodes").push(json!(index));
            let mut parents = Vec::with_capacity(rig.joints.len());
            for joint in &rig.joints {
                let parent = joint.parent.map_or(index, |p| index + 1 + p);
                let world = joint.parent.map_or(written_world, |p| parents[p]);
                let (mut node, local) = pose_node(
                    &joint.name,
                    world.inverse() * axes * joint.pose.as_dmat4(),
                    warnings,
                );
                if let Some(extras)=deform.bone_extras.get(&rig_index).and_then(|bones|bones.get(&joint.name)) {
                    node["extras"]=extras.clone();
                }
                let child = push(self.json, "nodes", node);
                list(&mut self.json["nodes"][parent], "children").push(json!(child));
                parents.push(world * local);
            }
            let joints = (index + 1..=index + rig.joints.len()).collect::<Vec<_>>();
            push(
                self.json,
                "skins",
                json!({"name":rig.name,"skeleton":index,"joints":joints,"inverseBindMatrices":ibm}),
            );
        }
        rig_nodes
    }
}

#[derive(Default)]
struct Channels {
    channels: Vec<Value>,
    samplers: Vec<Value>,
}

impl Channels {
    fn push(&mut self, input: usize, output: usize, target: Value, interpolation: &str) {
        self.channels.push(json!({"sampler": self.samplers.len(), "target": target}));
        self.samplers.push(json!({"input": input, "output": output, "interpolation": interpolation}));
    }

    fn finish(self, name: &str, writer: &mut Writer<'_>) -> bool {
        if self.channels.is_empty() {
            return false;
        }
        push(writer.json, "animations", json!({"name": name, "channels": self.channels, "samplers": self.samplers}));
        true
    }
}

struct Tracks<'a, 'b> {
    writer: &'a mut Writer<'b>,
    span: (i32, i32),
    fps: f64,
    input: Option<usize>,
    channels: Channels,
}

impl Tracks<'_, '_> {
    fn push(&mut self, node: usize, path: &str, kind: &str, values: &[f32]) {
        self.channel(json!({"node": node, "path": path}), kind, values);
    }

    fn camera_fov(&mut self, camera: u64, values: &[f32]) {
        const EXTENSION: &str = "KHR_animation_pointer";
        gltf::add_extension_used(self.writer.json, EXTENSION);
        self.channel(json!({"path": "pointer", "extensions": {
            (EXTENSION): {"pointer": format!("/cameras/{camera}/perspective/yfov")}
        }}), "SCALAR", values);
    }

    fn channel(&mut self, target: Value, kind: &str, values: &[f32]) {
        let input = *self.input.get_or_insert_with(|| {
            let (first, last) = self.span;
            let origin = first.min(0);
            let times = (first..=last)
                .map(|f| ((f64::from(f) - f64::from(origin)) / self.fps) as f32)
                .collect::<Vec<_>>();
            self.writer.accessor(&times, "SCALAR", true)
        });
        let output = self.writer.accessor(values, kind, false);
        self.channels.push(input, output, target, "LINEAR");
    }

    fn transform(
        &mut self,
        index: usize,
        name: &str,
        worlds: impl Iterator<Item = DMat4>,
        warnings: &mut Vec<String>,
    ) {
        let Some(series) = worlds.map(decompose).collect::<Option<Vec<_>>>() else {
            warnings.push(format!(
                "'{name}': its motion shears and is exported at the current frame only"
            ));
            return;
        };
        let node = &self.writer.json["nodes"][index];
        let (t, r, s) = node_trs(node);
        let translates = series.iter().any(|(v, _, _)| !v.abs_diff_eq(t, 1e-6));
        let rotates = series
            .iter()
            .any(|(_, v, _)| !v.abs_diff_eq(if v.dot(r) < 0. { -r } else { r }, 1e-6));
        let scales = series.iter().any(|(_, _, v)| !v.abs_diff_eq(s, 1e-6));
        if (translates || rotates || scales) && node.get("matrix").is_some() {
            warnings.push(format!(
                "'{name}': a node with a sheared transform cannot be animated"
            ));
            return;
        }
        if translates {
            let values = series
                .iter()
                .flat_map(|(t, _, _)| t.as_vec3().to_array())
                .collect::<Vec<_>>();
            self.push(index, "translation", "VEC3", &values);
        }
        if rotates {
            let mut previous = r;
            let values = series
                .iter()
                .flat_map(|(_, r, _)| {
                    let rotation = if r.dot(previous) < 0. { -*r } else { *r };
                    previous = rotation;
                    rotation.as_quat().to_array()
                })
                .collect::<Vec<_>>();
            self.push(index, "rotation", "VEC4", &values);
        }
        if scales {
            let values = series
                .iter()
                .flat_map(|(_, _, s)| s.as_vec3().to_array())
                .collect::<Vec<_>>();
            self.push(index, "scale", "VEC3", &values);
        }
    }
}

/// Complete the bind geometry with skin nodes and one optional animation.
#[allow(clippy::too_many_arguments)]
pub(super) fn write(
    engine: &NativeEngine,
    json: &mut Value,
    bin: &mut Vec<u8>,
    base_len: usize,
    deform: &Deformations,
    mesh_nodes: &[(usize, Id)],
    node_ids: &[Id],
    samples: &[Frame],
    mode: Option<AnimationMode>,
    sampled: bool,
    range: Option<(i64, i64)>,
    objects: &super::scene::ObjectIndex,
    y_up: bool,
    warnings: &mut Vec<String>,
) -> Result<bool, CommandError> {
    let mut writer = Writer { json, bin, base_len };
    let axes = axes(y_up);
    let rig_nodes = writer.append_deformations(deform, mesh_nodes, axes, warnings);
    let animated = if let Some(mode @ (AnimationMode::Actions | AnimationMode::ActiveActions)) = mode {
        clips::write_actions(engine, objects, &mut writer, deform, mesh_nodes, node_ids,
            &rig_nodes, axes, mode, sampled, range, warnings)?
    } else {
        append_take(engine, &mut writer, deform, mesh_nodes, node_ids, &rig_nodes,
            samples, axes, "Animation", warnings)?
    };
    if animated || !deform.rigs.is_empty() {
        writer.finish();
    }
    Ok(animated)
}

#[allow(clippy::too_many_arguments)]
fn append_take(
    engine: &NativeEngine,
    writer: &mut Writer<'_>,
    deform: &Deformations,
    mesh_nodes: &[(usize, Id)],
    node_ids: &[Id],
    rig_nodes: &[usize],
    samples: &[Frame],
    axes: DMat4,
    name: &str,
    warnings: &mut Vec<String>,
) -> Result<bool, CommandError> {
    if let Some(span) = deform.frames {
        let snapshot = engine.snapshot();
        let mut tracks = Tracks {
            writer,
            span,
            fps: fps(engine)?,
            input: None,
            channels: Channels::default(),
        };
        for (index, &id) in node_ids.iter().enumerate() {
            let node = &tracks.writer.json["nodes"][index];
            if node.get("skin").is_some() {
                continue;
            }
            let Some(rest) = snapshot.entity(id) else {
                continue;
            };
            let rest = rest.transform;
            let name = node["name"].as_str().unwrap_or_default().to_owned();
            let camera = node["camera"].as_u64();
            let undo = if node.get("mesh").is_some() {
                if deform.meshes.contains_key(&id) { (axes * matrix(&rest)).inverse() }
                else { axes.transpose() }
            } else {
                DMat4::IDENTITY
            };
            tracks.transform(
                index,
                &name,
                samples.iter().map(|sample| {
                    axes * matrix(sample.transforms.get(&id).unwrap_or(&rest)) * undo
                }),
                warnings,
            );
            if let Some(camera) = camera
                && let Some(base) = tracks.writer.json["cameras"][camera as usize]["perspective"]["yfov"].as_f64()
                && samples.iter().any(|s| s.camera_fovs.get(&id).is_some_and(|&f| (f - base as f32).abs() > 1e-6))
                && let Some(values) = samples.iter().map(|s| s.camera_fovs.get(&id).copied()).collect::<Option<Vec<_>>>()
            {
                tracks.camera_fov(camera, &values);
            }
        }
        for (rig_index, (rig, &index)) in deform.rigs.iter().zip(rig_nodes).enumerate() {
            let loose = deform.is_loose(rig_index);
            tracks.transform(
                index,
                &rig.name,
                rig.frames.iter().map(|w| {
                    let world = axes * w.as_dmat4();
                    if loose { world * axes.transpose() } else { world }
                }),
                warnings,
            );
            for (j, joint) in rig.joints.iter().enumerate() {
                let parents = joint.parent.map_or(&rig.frames, |p| &rig.joints[p].frames);
                let local =
                    joint
                        .frames
                        .iter()
                        .zip(parents)
                        .map(|(world, parent): (&Mat4, &Mat4)| {
                            let local = parent.as_dmat4().inverse() * world.as_dmat4();
                            if loose && joint.parent.is_none() { axes * local } else { local }
                        });
                tracks.transform(index + 1 + j, &joint.name, local, warnings);
            }
        }
        for &(index, id) in mesh_nodes {
            let morphs = &deform.meshes[&id].morphs;
            if morphs.iter().any(|m| !m.weights.is_empty()) {
                let weights = (0..samples.len())
                    .flat_map(|f| {
                        morphs
                            .iter()
                            .map(move |m| m.weights.get(f).copied().unwrap_or(m.weight))
                    })
                    .collect::<Vec<_>>();
                tracks.push(index, "weights", "SCALAR", &weights);
            }
        }
        return Ok(tracks.channels.finish(name, tracks.writer));
    }
    Ok(false)
}

struct NlaTake {
    name: String,
    tracks: Vec<Handle>,
    span: (i64, i64),
    direct: Option<Vec<(Handle, ba_blend::rig::NlaStrip)>>,
}

fn simple_strip(strip: &ba_blend::rig::NlaStrip) -> bool {
    const EVALUATE: i32 = (1 << 5) | (1 << 6) | (1 << 7) | (1 << 29);
    let length = (strip.actend - strip.actstart) * strip.scale.abs();
    strip.action != 0 && strip.strip_type == 0 && strip.flags & EVALUATE == 0
        && strip.blend_mode == 0 && strip.blend_in == 0. && strip.blend_out == 0.
        && strip.fcurves.is_empty() && strip.modifiers.is_empty()
        && (strip.repeat == 1. || strip.repeat == 0.)
        && length.is_finite() && length > 0.
        && (strip.end - strip.start - length).abs() <= 1e-4 * length.max(1.)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn write_nla(
    engine: &mut NativeEngine,
    objects: &super::scene::ObjectIndex,
    json: &mut Value,
    bin: &mut Vec<u8>,
    base_len: usize,
    deform: &mut Deformations,
    mesh_nodes: &[(usize, Id)],
    node_ids: &[Id],
    y_up: bool,
    camera_fovs: bool,
    sampled: bool,
    warnings: &mut Vec<String>,
) -> Result<bool, CommandError> {
    let mut writer = Writer { json, bin, base_len };
    let axes = axes(y_up);
    let rig_nodes = writer.append_deformations(deform, mesh_nodes, axes, warnings);
    let mut takes = Vec::<NlaTake>::new();
    let mut merge = BTreeMap::<String, usize>::new();
    let mut owners = Vec::new();
    let mut seen = HashSet::new();
    let names: Vec<_> = writer.json["nodes"].as_array().into_iter().flatten().take(node_ids.len())
        .filter_map(|node| node["name"].as_str()).collect();
    for name in names.into_iter().chain(deform.rigs.iter().map(|rig| rig.name.as_str())) {
        let Some(object) = objects.get(name) else { continue };
        let data = engine.ptr(object, "data").ok().flatten();
        let shape = data.and_then(|data| engine.ptr(data, "key").ok().flatten());
        let optic = data.filter(|&data| camera_fovs && engine.kind(data).ok() == Some(ba_core::dom::Kind::Camera));
        for owner in [Some(object), shape, optic].into_iter().flatten() {
            if !seen.insert(owner) || engine.value(owner)?.ptr("adt") == 0 {
                continue;
            }
            let Some(adt) = engine.ptr(owner, "adt")? else { continue };
            let tracks = engine.collection_items(adt, "nla_tracks")?;
            let Some(anim) = ba_blend::rig::anim_data(engine.value(adt)?) else { continue };
            let mut stack = None::<NlaTake>;
            for (&track, parsed) in tracks.iter().zip(anim.tracks) {
                if parsed.flags & ((1 << 2) | (1 << 10)) != 0 {
                    continue;
                }
                let mut strips = parsed.strips.into_iter().filter(|strip| strip.flags & (1 << 12) == 0).peekable();
                if strips.peek().is_none() {
                    continue;
                }
                let mut span = (i64::MAX, i64::MIN);
                let mut blends = false;
                let mut direct = None;
                let single = strips.peek().is_some_and(simple_strip);
                for (i, strip) in strips.enumerate() {
                    span.0 = span.0.min(strip.start as i64);
                    span.1 = span.1.max(strip.end as i64);
                    blends |= strip.blend_mode != 0;
                    direct = (i == 0 && single).then_some(strip);
                }
                if !blends && let Some(former) = stack.take() {
                    add_take(&mut takes, &mut merge, former);
                }
                if stack.is_none() {
                    stack = Some(NlaTake {
                        name: engine.value(track)?.string("name").to_owned(), tracks: Vec::new(),
                        span, direct: (!camera_fovs).then(Vec::new),
                    });
                }
                let take = stack.as_mut().unwrap();
                take.tracks.push(track);
                take.span = (take.span.0.min(span.0), take.span.1.max(span.1));
                if let Some(direct) = direct && let Some(strips) = &mut take.direct {
                    strips.push((owner, direct));
                } else {
                    take.direct = None;
                }
            }
            if let Some(take) = stack {
                add_take(&mut takes, &mut merge, take);
            }
            owners.push((owner, adt, tracks));
        }
    }
    let mut clips = if takes.iter().any(|take| take.direct.is_some()) {
        Some(clips::Clips::new(engine, objects, writer.json, deform, mesh_nodes, node_ids, &rig_nodes, axes, sampled)?)
    } else {
        None
    };
    let mut checkpoint = None;
    let result = (|| {
        let mut animated = false;
        for take in takes {
            if let Some(strips) = &take.direct && let Some(clips) = &mut clips
                && strips.iter().all(|(owner, strip)| clips.supports_strip(*owner, strip))
            {
                let origin = strips.iter().map(|(_, strip)| strip.start).fold(0., f32::min);
                let mut clip = clips::Clip::default();
                for (owner, strip) in strips {
                    clips.strip(*owner, strip, origin, &mut writer, &mut clip, warnings)?;
                }
                animated |= clip.finish(&take.name, &mut writer);
                continue;
            }
            let original = checkpoint.get_or_insert_with(|| engine.checkpoint());
            let active: HashSet<_> = take.tracks.into_iter().collect();
            for (owner, adt, tracks) in &owners {
                engine.bind_action(*owner, None)?;
                engine.set_json(*adt, "use_nla", json!(true))?;
                for &track in tracks {
                    if engine.get_json(track, "is_solo")? == json!(true) {
                        engine.nla_track_solo(track, false)?;
                    }
                    engine.set_json(track, "mute", json!(!active.contains(&track)))?;
                }
            }
            let samples = deform.sample(engine, take.span, camera_fovs, warnings)?;
            animated |= append_take(engine, &mut writer, deform, mesh_nodes, node_ids, &rig_nodes,
                &samples, axes, &take.name, warnings)?;
            engine.restore(original)?;
        }
        Ok::<_, CommandError>(animated)
    })();
    if result.is_err() && let Some(original) = &checkpoint {
        engine.restore(original)?;
    }
    let animated = result?;
    if animated || !deform.rigs.is_empty() {
        writer.finish();
    }
    Ok(animated)
}

fn add_take(takes: &mut Vec<NlaTake>, merge: &mut BTreeMap<String, usize>, take: NlaTake) {
    let mergeable = !take.name.starts_with("NlaTrack") && !take.name.starts_with("[Action Stash]");
    if mergeable {
        if let Some(&index) = merge.get(&take.name) {
            let existing = &mut takes[index];
            existing.span = (existing.span.0.min(take.span.0), existing.span.1.max(take.span.1));
            existing.tracks.extend(take.tracks);
            if let (Some(strips), Some(more)) = (&mut existing.direct, take.direct) {
                strips.extend(more);
            } else {
                existing.direct = None;
            }
            return;
        }
        merge.insert(take.name.clone(), takes.len());
    }
    takes.push(take);
}

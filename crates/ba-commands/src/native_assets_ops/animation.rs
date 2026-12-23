//! glTF skin nodes and sampled channels. Mesh positions are already in world
//! space, so their nodes are either identity skins or relative object motion.
use super::{deform::Deformations, scene::resource_name};
use ba_core::dom::NativeEngine;
use ba_protocol::CommandError;
use ba_scene_graph::Id;
use glam::{DMat4, DQuat, DVec3, Mat4};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

pub(super) type Affine = [f32; 12];
type Trs = (DVec3, DQuat, DVec3);

pub(super) fn transforms(engine: &NativeEngine) -> Result<HashMap<String, Affine>, CommandError> {
    let snapshot = engine.snapshot();
    Ok(ba_core::scene::entities(&snapshot)
        .filter(|entity| entity.name != ba_scene_graph::NULL)
        .filter_map(|entity| {
            resource_name(snapshot.bytes(entity.name)).map(|name| (name, entity.transform))
        })
        .collect())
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
}

impl Writer<'_> {
    fn accessor(&mut self, values: &[f32], kind: &str, bounds: bool) -> usize {
        self.bin.resize(self.bin.len().next_multiple_of(4), 0);
        let offset = self.bin.len();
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

    fn finish(self) {
        self.bin.resize(self.bin.len().next_multiple_of(4), 0);
        if !self.json["buffers"].is_array() {
            self.json["buffers"] = json!([{}]);
        }
        self.json["buffers"][0]["byteLength"] = json!(self.bin.len());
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
            let mesh = &mut self.json["meshes"][index];
            // Importers that move a skinned mesh off its node name it by this.
            mesh["name"] = json!(d.name);
            if !d.morphs.is_empty() {
                mesh["weights"] = json!(d.morphs.iter().map(|m| m.weight).collect::<Vec<_>>());
                mesh["extras"]["targetNames"] =
                    json!(d.morphs.iter().map(|m| &m.name).collect::<Vec<_>>());
            }
        }
        let mut rig_nodes = Vec::with_capacity(deform.rigs.len());
        for rig in &deform.rigs {
            let bind = rig
                .joints
                .iter()
                .flat_map(|b| {
                    (axes * b.rest.as_dmat4())
                        .inverse()
                        .as_mat4()
                        .to_cols_array()
                })
                .collect::<Vec<_>>();
            let ibm = self.accessor(&bind, "MAT4", false);
            let (armature, written_world) =
                pose_node(&rig.name, axes * rig.world.as_dmat4(), warnings);
            let index = push(self.json, "nodes", armature);
            rig_nodes.push(index);
            list(&mut self.json["scenes"][0], "nodes").push(json!(index));
            let mut parents = Vec::with_capacity(rig.joints.len());
            for joint in &rig.joints {
                let parent = joint.parent.map_or(index, |p| index + 1 + p);
                let world = joint.parent.map_or(written_world, |p| parents[p]);
                let (node, local) = pose_node(
                    &joint.name,
                    world.inverse() * axes * joint.pose.as_dmat4(),
                    warnings,
                );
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

struct Tracks<'a, 'b> {
    writer: &'a mut Writer<'b>,
    span: (i32, i32),
    fps: f64,
    input: Option<usize>,
    channels: Vec<Value>,
    samplers: Vec<Value>,
}

impl Tracks<'_, '_> {
    fn push(&mut self, node: usize, path: &str, kind: &str, values: &[f32]) {
        let input = *self.input.get_or_insert_with(|| {
            let (first, last) = self.span;
            let origin = first.min(0);
            let times = (first..=last)
                .map(|f| (f64::from(f - origin) / self.fps) as f32)
                .collect::<Vec<_>>();
            self.writer.accessor(&times, "SCALAR", true)
        });
        let output = self.writer.accessor(values, kind, false);
        self.channels
            .push(json!({"sampler":self.samplers.len(),"target":{"node":node,"path":path}}));
        self.samplers
            .push(json!({"input":input,"output":output,"interpolation":"LINEAR"}));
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
    deform: &Deformations,
    mesh_nodes: &[(usize, Id)],
    samples: &[HashMap<String, Affine>],
    y_up: bool,
    warnings: &mut Vec<String>,
) -> Result<bool, CommandError> {
    let count = json["nodes"].as_array().map_or(0, Vec::len);
    let mut writer = Writer { json, bin };
    let axes = axes(y_up);
    let rig_nodes = writer.append_deformations(deform, mesh_nodes, axes, warnings);
    let mut animated = false;
    if let Some(span) = deform.frames {
        let base = transforms(engine)?;
        let mut seen = BTreeMap::new();
        for index in 0..count {
            let node = &writer.json["nodes"][index];
            if node.get("skin").is_none()
                && let Some(name) = node["name"].as_str()
                && seen
                    .insert(name.to_owned(), (index, node.get("mesh").is_some()))
                    .is_some()
            {
                warnings.push(format!(
                    "'{name}' names more than one node: only the last is animated"
                ));
            }
        }
        let mut tracks = Tracks {
            writer: &mut writer,
            span,
            fps: fps(engine)?,
            input: None,
            channels: Vec::new(),
            samplers: Vec::new(),
        };
        for (name, (index, mesh)) in seen {
            let Some(rest) = base.get(&name) else {
                continue;
            };
            let undo = if mesh {
                (axes * matrix(rest)).inverse()
            } else {
                DMat4::IDENTITY
            };
            tracks.transform(
                index,
                &name,
                samples
                    .iter()
                    .map(|sample| axes * matrix(sample.get(&name).unwrap_or(rest)) * undo),
                warnings,
            );
        }
        for (rig, index) in deform.rigs.iter().zip(rig_nodes) {
            tracks.transform(
                index,
                &rig.name,
                rig.frames.iter().map(|w| axes * w.as_dmat4()),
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
                            parent.as_dmat4().inverse() * world.as_dmat4()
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
        if !tracks.channels.is_empty() {
            writer.json["animations"] =
                json!([{"name":"Animation","channels":tracks.channels,"samplers":tracks.samplers}]);
            animated = true;
        }
    }
    if animated || !deform.rigs.is_empty() {
        writer.finish();
    }
    Ok(animated)
}

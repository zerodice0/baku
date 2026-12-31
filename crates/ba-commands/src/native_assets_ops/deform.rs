//! Bind geometry, bone poses and shape keys shared by glTF and FBX.
use super::{
    animation, failed,
    model::{self, Morph, Rig, RigJoint, Weights},
    scene,
};
use ba_blend::{rig::Armature, shape::ShapeKeys};
use ba_core::dom::{Handle, NativeEngine};
use ba_protocol::CommandError;
use ba_scene_graph::{Entity, Id, Mesh, NULL, Scene};
use glam::Mat4;
use std::collections::{BTreeMap, HashMap, HashSet};

pub(super) struct DeformedMesh {
    pub name: String,
    pub bind: Option<Mesh>,
    pub rig: Option<usize>,
    pub weights: Weights,
    pub morphs: Vec<Morph>,
    keys: Option<ShapeKeys>,
    key_indices: Vec<usize>,
    world: Mat4,
}

impl DeformedMesh {
    pub(super) fn shape_animation(&self) -> Option<(&ShapeKeys, &[usize])> {
        Some((self.keys.as_ref()?, &self.key_indices))
    }
}

#[derive(Default)]
pub(super) struct Deformations {
    pub meshes: BTreeMap<Id, DeformedMesh>,
    pub rigs: Vec<Rig>,
    pub frames: Option<(i32, i32)>,
    pub armature_extras: HashMap<usize,serde_json::Value>,
    pub bone_extras: HashMap<usize,HashMap<String,serde_json::Value>>,
    armatures: Vec<Handle>,
    first_loose: Option<usize>,
}

impl Deformations {
    pub(super) fn loose_rigs(&self) -> &[Rig] {
        &self.rigs[self.first_loose.unwrap_or(self.rigs.len())..]
    }

    pub(super) fn is_loose(&self, index: usize) -> bool {
        self.first_loose.is_some_and(|first| index >= first)
    }
    pub(super) fn capture_gltf_extras(&mut self,engine:&NativeEngine)->Result<(),CommandError> {
        for (index,&object) in self.armatures.iter().enumerate() {
            if let Some(extras)=super::export::collect_extras(engine,object) {
                self.armature_extras.insert(index,extras);
            }
            let Some(armature)=engine.ptr(object,"data")? else {continue;};
            for bone in engine.bones(armature)? {
                if let Some(extras)=super::export::collect_extras(engine,bone) {
                    self.bone_extras.entry(index).or_default().insert(engine.value(bone)?.string("name").to_owned(),extras);
                }
            }
        }
        Ok(())
    }
}

struct Modifier {
    handle: Handle,
    name: String,
    kind: &'static str,
}

struct Binding {
    rig: usize,
    mask: String,
    invert: bool,
    deform_bones: HashMap<String, u32>,
    modifier_name: String,
}

struct Candidate {
    id: Id,
    name: String,
    object: Handle,
    world: Mat4,
    binding: Option<Binding>,
    modifiers: Vec<Modifier>,
    key: Option<(Handle, ShapeKeys)>,
}

fn static_mesh(warnings: &mut Vec<String>, name: &str, reason: &str) {
    warnings.push(format!(
        "'{name}': {reason}; the mesh is written in its current pose"
    ));
}

/// Whether two triangle lists cut the same polygons. The evaluator picks a
/// face's diagonals by its shape, so a shape key can move them without
/// touching the vertices; each run of `n` triangles must then still cover the
/// same `n + 2` corners.
fn same_faces(a: &[[u32; 3]], b: &[[u32; 3]]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let (mut left, mut right) = (Vec::new(), Vec::new());
    let mut start = 0;
    while start < a.len() {
        if a[start] == b[start] {
            start += 1;
            continue;
        }
        let mut end = start;
        left.clear();
        right.clear();
        loop {
            if end == a.len() {
                return false;
            }
            for (corners, indices) in [(&mut left, a), (&mut right, b)] {
                corners.extend(indices[end]);
                corners.sort_unstable();
                corners.dedup();
            }
            end += 1;
            let corners = end - start + 2;
            // A run of one polygon's triangles never has more corners.
            if left.len() > corners || right.len() > corners {
                return false;
            }
            if left == right && left.len() == corners {
                break;
            }
        }
        start = end;
    }
    true
}

fn mesh_in(scene: &Scene, id: Id) -> Option<&Mesh> {
    let geometry = scene.entities.get(&id)?.geometry;
    scene.meshes.get(&geometry)
}

fn make_rig(engine: &NativeEngine, armature: Handle, arm: &Armature) -> Result<Rig, CommandError> {
    let name = engine.value(armature)?.id_name().to_owned();
    let posed = engine.evaluated_bone_matrices(armature)?;
    let at_rest = engine.evaluated_rest_bone_matrices(armature)?;
    let pose: HashMap<_, _> = posed
        .bones
        .iter()
        .map(|b| (b.name.as_str(), b.matrix))
        .collect();
    let rest: HashMap<_, _> = at_rest
        .bones
        .iter()
        .map(|b| (b.name.as_str(), b.matrix))
        .collect();
    let missing = || {
        failed(format!(
            "'{name}': a bone is missing from the evaluated pose"
        ))
    };
    let joints = arm
        .bones
        .iter()
        .map(|bone| {
            let rel = |map: &HashMap<&str, Mat4>| {
                map.get(bone.name.as_str()).copied().ok_or_else(missing)
            };
            Ok(RigJoint {
                name: bone.name.clone(),
                parent: bone.parent,
                length: bone.length,
                rest: at_rest.world * rel(&rest)?,
                pose: posed.world * rel(&pose)?,
                frames: Vec::new(),
            })
        })
        .collect::<Result<Vec<_>, CommandError>>()?;
    if !posed.world.is_finite()
        || joints.iter().any(|joint| {
            let inverse = joint.rest.inverse();
            !inverse.is_finite() || !joint.pose.is_finite()
        })
    {
        return Err(failed(format!(
            "'{name}': the evaluated armature transform is singular or non-finite"
        )));
    }
    Ok(Rig {
        name,
        world: posed.world,
        frames: Vec::new(),
        joints,
    })
}

fn unweighted_joint(rig: &mut Rig, bones: usize) -> u32 {
    if rig.joints.len() == bones {
        let base = "Unweighted";
        let mut name = base.to_owned();
        let mut suffix = 2;
        while rig.joints.iter().any(|joint| joint.name == name) {
            name = format!("{base} {suffix}");
            suffix += 1;
        }
        rig.joints.push(RigJoint {
            name,
            parent: None,
            length: 0.,
            rest: rig.world,
            pose: rig.world,
            frames: Vec::new(),
        });
    }
    bones as u32
}

fn normalize(
    rig: &mut Rig,
    bone_count: usize,
    binding: &Binding,
    groups: &[String],
    source: Weights,
) -> Weights {
    let by_group: Vec<_> = groups
        .iter()
        .map(|g| binding.deform_bones.get(g).copied())
        .collect();
    let mask = groups
        .iter()
        .position(|g| *g == binding.mask)
        .map(|i| i as u32);
    source
        .into_iter()
        .map(|vertex| {
            let mut blend = 1.;
            if let Some(mask) = mask {
                blend = vertex
                    .iter()
                    .find(|&&(g, _)| g == mask)
                    .map_or(0., |&(_, w)| w)
                    .clamp(0., 1.);
                if binding.invert {
                    blend = 1. - blend;
                }
            }
            let mut out = Vec::new();
            let mut sum = 0.;
            if blend > 0. {
                for (g, weight) in vertex {
                    if weight.is_finite()
                        && weight > 0.
                        && let Some(joint) = by_group.get(g as usize).copied().flatten()
                    {
                        if let Some((_, previous)) = out.iter_mut().find(|(i, _)| *i == joint) {
                            *previous += weight;
                        } else {
                            out.push((joint, weight));
                        }
                        sum += weight;
                    }
                }
            }
            // Match the evaluator's cutoff for negligible bone weights.
            if sum > 1e-4 {
                for (_, weight) in &mut out {
                    *weight = (*weight / sum) * blend;
                }
            } else {
                out.clear();
                blend = 0.;
            }
            if blend < 1. {
                out.push((unweighted_joint(rig, bone_count), 1. - blend));
            }
            out.sort_unstable_by_key(|&(joint, _)| joint);
            out
        })
        .collect()
}

fn original_groups(
    engine: &NativeEngine,
    object: Handle,
    count: usize,
) -> Result<(Vec<String>, Weights), CommandError> {
    let names = engine.mesh_vertex_group_names(object)?;
    let mesh = engine.mesh_read(object)?;
    if mesh.positions.len() != count {
        return Err(failed(
            "the bind mesh does not match its authored vertex domain",
        ));
    }
    if mesh.vertex_groups == names && mesh.weights.len() == count {
        return Ok((names, mesh.weights.to_rows()));
    }
    let mut weights = vec![Vec::new(); count];
    for (group, name) in names.iter().enumerate() {
        for (list, weight) in weights
            .iter_mut()
            .zip(engine.mesh_vertex_group_weights(object, name)?)
        {
            if weight > 0. {
                list.push((group as u32, weight));
            }
        }
    }
    Ok((names, weights))
}

/// Bind evaluation is private; untouched objects always use the current graph.
pub(super) fn collect(
    engine: &NativeEngine,
    objects: &scene::ObjectIndex,
    wanted: Option<&HashSet<String>>,
    apply_modifiers: bool,
    warnings: &mut Vec<String>,
) -> Result<Deformations, CommandError> {
    let snapshot = engine.snapshot();
    let mut result = Deformations::default();
    let mut chosen = Vec::new();
    let mut armatures = None;
    let mut rig_by_handle = HashMap::new();
    let mut bone_counts = Vec::new();
    let mut disabled = Vec::new();
    let mut keys = Vec::new();
    let mut capture = Vec::new();
    let modifier_mode = match engine.document().evaluation() {
        ba_blend::scene::InstanceMode::Render => 2,
        _ => 1,
    };
    for entity in ba_core::scene::entities(&snapshot) {
        if entity.geometry == [0; 16]
            || entity.name == NULL
            || (entity.visibility == 0 && entity.flags & Entity::AUTHORED_HIDDEN == 0)
        {
            continue;
        }
        let Some(name) = scene::resource_name(snapshot.bytes(entity.name)) else {
            continue;
        };
        if wanted.is_some_and(|wanted| !wanted.contains(&name)) {
            continue;
        }
        let Some(object) = objects.get(&name) else {
            continue;
        };
        let Some(data) = engine
            .value(object)?
            .follow("data")
            .filter(|data| data.ty() == "Mesh")
        else {
            continue;
        };
        if engine.object_entity_id(&name) != Some(entity.id) {
            continue;
        }
        // The native evaluator binds vertex groups through Armature modifiers,
        // not through an armature parent alone.
        let mut armature_mods = Vec::new();
        let mut extra = Vec::new();
        for modifier in engine.modifiers(object)? {
            let raw = engine.value(modifier)?;
            let mode = raw.int("modifier.mode");
            if mode & modifier_mode == 0 || mode & (1 << 31) != 0 {
                continue;
            }
            let kind = engine.modifier_kind(modifier)?;
            if kind == "ARMATURE" {
                if let Some(target) = engine.ptr(modifier, "object")?
                    && let Some(arm) = engine
                        .value(target)?
                        .follow("data")
                        .filter(|data| data.ty() == "bArmature")
                {
                    armature_mods.push((modifier, target, arm.old(), extra.len()));
                }
            } else {
                extra.push(Modifier {
                    handle: modifier,
                    name: raw.string("modifier.name").to_owned(),
                    kind,
                });
            }
        }
        if armature_mods.len() > 1 {
            static_mesh(
                warnings,
                &name,
                "multiple enabled Armature modifiers cannot be exported",
            );
            continue;
        }
        let mut binding = None;
        let mut disable_armature = None;
        if let Some((modifier, target, arm_old, stack_index)) = armature_mods.pop() {
            let raw = engine.value(modifier)?;
            let flags = raw.int("deformflag");
            if raw.int("multi") != 0 {
                static_mesh(
                    warnings,
                    &name,
                    "multi-modifier Armature deformation cannot be exported",
                );
                continue;
            }
            if flags & 3 != 1 {
                static_mesh(
                    warnings,
                    &name,
                    "Armature binding requires vertex groups without bone envelopes",
                );
                continue;
            }
            if flags & 4 != 0 {
                static_mesh(
                    warnings,
                    &name,
                    "preserve-volume Armature deformation cannot be exported as linear skinning",
                );
                continue;
            }
            let by_old = armatures.get_or_insert_with(|| {
                engine
                    .document()
                    .armatures()
                    .map(|arm| (arm.old, arm))
                    .collect::<HashMap<_, _>>()
            });
            let Some(arm) = by_old.get(&arm_old) else {
                static_mesh(warnings, &name, "armature bone data is unavailable");
                continue;
            };
            let group_names = engine.mesh_vertex_group_names(object)?;
            let groups: HashSet<_> = group_names.iter().map(String::as_str).collect();
            let bones: HashMap<_, _> = arm
                .bones
                .iter()
                .enumerate()
                .filter(|(_, b)| b.flag & (1 << 12) == 0)
                .map(|(i, b)| (b.name.clone(), i as u32))
                .collect();
            if bones.keys().any(|name| groups.contains(name.as_str())) {
                if arm.bones.iter().any(|bone| {
                    bone.segments > 1
                        && bones.contains_key(&bone.name)
                        && groups.contains(bone.name.as_str())
                }) {
                    static_mesh(
                        warnings,
                        &name,
                        "segmented B-Bone deformation cannot be exported as one joint per bone",
                    );
                    continue;
                }
                if apply_modifiers
                    && let Some(after) = extra[stack_index..].iter().find(|m| {
                        !matches!(
                            m.kind,
                            "TRIANGULATE"
                                | "WEIGHTED_NORMAL"
                                | "NORMAL_EDIT"
                                | "COLLISION"
                                | "SUBSURF"
                                | "SOLIDIFY"
                        )
                    })
                {
                    static_mesh(
                        warnings,
                        &name,
                        &format!(
                            "modifier '{}' ({}) follows the Armature and cannot be baked before skinning",
                            after.name, after.kind
                        ),
                    );
                    continue;
                }
                // Both average or offset the skinned surface, so applying them
                // to the bind mesh differs only where the weights bend it.
                if apply_modifiers {
                    for after in extra[stack_index..]
                        .iter()
                        .filter(|m| matches!(m.kind, "SUBSURF" | "SOLIDIFY"))
                    {
                        warnings.push(format!(
                            "'{name}': modifier '{}' ({}) follows the Armature and was applied before skinning; bent areas are approximate",
                            after.name, after.kind
                        ));
                    }
                }
                let rig = if let Some(&rig) = rig_by_handle.get(&target.old()) {
                    rig
                } else {
                    let rig = match make_rig(engine, target, arm) {
                        Ok(rig) => rig,
                        Err(error) => {
                            static_mesh(
                                warnings,
                                &name,
                                &format!("the armature could not be evaluated ({})", error.message),
                            );
                            continue;
                        }
                    };
                    let index = result.rigs.len();
                    result.rigs.push(rig);
                    result.armatures.push(target);
                    bone_counts.push(arm.bones.len());
                    rig_by_handle.insert(target.old(), index);
                    index
                };
                binding = Some(Binding {
                    rig,
                    mask: raw.string("defgrp_name").to_owned(),
                    invert: flags & 16 != 0,
                    deform_bones: bones,
                    modifier_name: raw.string("modifier.name").to_owned(),
                });
                disable_armature = Some(modifier);
            }
        }
        let key = if data.ptr("key") != 0 {
            let data_handle = engine.ptr(object, "data")?;
            match ba_blend::shape::shape_keys(data) {
                Ok(Some(set)) if set.blocks.len() > 1 => data_handle
                    .and_then(|mesh| engine.ptr(mesh, "key").ok().flatten())
                    .map(|key| (key, set)),
                Err(error) => {
                    warnings.push(format!("'{name}': shape keys could not be read ({error})"));
                    None
                }
                _ => None,
            }
        } else {
            None
        };
        if binding.is_none() && key.is_none() {
            continue;
        }
        if let Some(modifier) = disable_armature {
            disabled.push(modifier);
        }
        if apply_modifiers {
            if binding.is_some() && !extra.is_empty() {
                capture.push(object);
            }
        } else {
            disabled.extend(extra.iter().map(|m| m.handle));
            extra.clear();
        }
        if let Some((handle, _)) = &key
            && !keys
                .iter()
                .any(|(existing, _): &(Handle, Option<usize>)| existing.old() == handle.old())
        {
            keys.push((*handle, None));
        }
        chosen.push(Candidate {
            id: entity.id,
            name,
            object,
            world: model::matrix(&entity.transform),
            binding,
            modifiers: extra,
            key,
        });
    }
    if chosen.is_empty() {
        return Ok(result);
    }
    let mut bind = engine.evaluate_export_bind(&disabled, &keys, &capture)?;
    scene::append_warnings(warnings, std::mem::take(&mut bind.warnings));
    let mut users = HashMap::<Id, usize>::new();
    for candidate in &chosen {
        if let Some(entity) = bind.scene.entities.get(&candidate.id) {
            *users.entry(entity.geometry).or_default() += 1;
        }
    }
    for candidate in chosen {
        let Candidate {
            id,
            name,
            object,
            world,
            binding,
            modifiers,
            key,
        } = candidate;
        let geometry = bind.scene.entities.get(&id).map(|entity| entity.geometry);
        let last = geometry
            .and_then(|id| users.get_mut(&id))
            .is_some_and(|users| {
                *users -= 1;
                *users == 0
            });
        let Some(base) = mesh_in(&bind.scene, id).filter(|mesh| !mesh.indices.is_empty()) else {
            static_mesh(warnings, &name, "the bind geometry has no triangles");
            continue;
        };
        let mut weights = Vec::new();
        if let Some(binding) = &binding {
            let groups = if modifiers.is_empty() {
                original_groups(engine, object, base.positions.len()).ok()
            } else {
                bind.groups.remove(&id)
            };
            let Some((groups, list)) = groups else {
                let why = if modifiers.is_empty() {
                    "the bind vertex groups are unavailable".to_owned()
                } else {
                    let names: Vec<_> = modifiers
                        .iter()
                        .map(|m| format!("'{}' ({})", m.name, m.kind))
                        .collect();
                    format!(
                        "evaluated vertex groups are unavailable after {}",
                        names.join(", ")
                    )
                };
                static_mesh(warnings, &name, &why);
                continue;
            };
            // The evaluator also skips a rig that was never posed, whose rest
            // pose deforms nothing.
            let posed = engine
                .value(result.armatures[binding.rig])?
                .follow("pose")
                .is_some();
            if apply_modifiers && posed {
                let rejected = format!(
                    "Object '{name}': unsupported modifier '{}' (ARMATURE):",
                    binding.modifier_name
                );
                if engine
                    .warnings()
                    .iter()
                    .any(|warning| warning.starts_with(&rejected))
                {
                    static_mesh(
                        warnings,
                        &name,
                        "the native evaluator could not apply the Armature modifier",
                    );
                    continue;
                }
            }
            let rig = &mut result.rigs[binding.rig];
            weights = normalize(rig, bone_counts[binding.rig], binding, &groups, list);
        }
        let mut morphs = Vec::new();
        let mut key_indices = Vec::new();
        let mut saved_keys = None;
        if let Some((key, mut authored)) = key {
            let coefficients = engine.evaluated_shape_weights(&authored, warnings)?;
            let mut active = keys.clone();
            if let Some(slot) = active
                .iter()
                .position(|(handle, _)| handle.old() == key.old())
            {
                for (index, block) in authored.blocks.iter().enumerate() {
                    if index == authored.basis {
                        continue;
                    }
                    active[slot].1 = Some(index);
                    let sampled = engine.evaluate_export_bind(&disabled, &active, &[])?;
                    scene::append_warnings(warnings, sampled.warnings);
                    let Some(target) = mesh_in(&sampled.scene, id).filter(|target| {
                        target.positions.len() == base.positions.len()
                            && same_faces(&base.indices, &target.indices)
                    }) else {
                        warnings.push(format!(
                            "'{name}': shape key '{}' changes evaluated topology and was skipped",
                            block.name
                        ));
                        continue;
                    };
                    let offsets = target
                        .positions
                        .iter()
                        .zip(&base.positions)
                        .map(|(a, b)| std::array::from_fn(|i| a[i] - b[i]))
                        .collect();
                    morphs.push(Morph {
                        name: block.name.clone(),
                        offsets,
                        weight: coefficients[index],
                        weights: Vec::new(),
                    });
                    key_indices.push(index);
                }
            }
            if !morphs.is_empty() {
                for block in &mut authored.blocks {
                    block.positions = Vec::new();
                }
                saved_keys = Some(authored);
            }
        }
        let rig = binding.map(|b| b.rig);
        if rig.is_some() || !morphs.is_empty() {
            let bind = if last {
                geometry.and_then(|id| bind.scene.meshes.remove(&id))
            } else {
                Some(base.clone())
            };
            result.meshes.insert(
                id,
                DeformedMesh {
                    bind,
                    rig,
                    weights,
                    morphs,
                    name,
                    world,
                    keys: saved_keys,
                    key_indices,
                },
            );
        }
    }
    result.remove_unused_rigs();
    Ok(result)
}

impl Deformations {
    pub(super) fn collect_loose_rigs(
        &mut self,
        engine: &NativeEngine,
        objects: &scene::ObjectIndex,
        wanted: Option<&HashSet<String>>,
    ) -> Result<(), CommandError> {
        let mut by_data = None;
        for name in scene::object_names(engine) {
            if wanted.is_some_and(|wanted| !wanted.contains(&name)) {
                continue;
            }
            let Some(object) = objects.get(&name) else { continue };
            if self.armatures.contains(&object) || engine.value(object)?.int("type") != 25 {
                continue;
            }
            let Some(data) = engine.ptr(object, "data")? else { continue };
            let armatures = by_data.get_or_insert_with(|| {
                engine.document().armatures().map(|arm| (arm.old, arm)).collect::<HashMap<_, _>>()
            });
            let Some(armature) = armatures.get(&data.old()) else { continue };
            if armature.bones.is_empty() {
                continue;
            }
            self.first_loose.get_or_insert(self.rigs.len());
            self.rigs.push(make_rig(engine, object, armature)?);
            self.armatures.push(object);
        }
        Ok(())
    }

    fn remove_unused_rigs(&mut self) {
        let used: HashSet<_> = self.meshes.values().filter_map(|mesh| mesh.rig).collect();
        if used.len() == self.rigs.len() {
            return;
        }
        let mut new_indices = Vec::with_capacity(self.rigs.len());
        let mut next = 0;
        for (index, _) in self.rigs.iter().enumerate() {
            let keep = used.contains(&index);
            new_indices.push(keep.then_some(next));
            next += usize::from(keep);
        }
        let mut index = 0;
        self.rigs.retain(|_| {
            let keep = new_indices[index].is_some();
            index += 1;
            keep
        });
        index = 0;
        self.armatures.retain(|_| {
            let keep = new_indices[index].is_some();
            index += 1;
            keep
        });
        for mesh in self.meshes.values_mut() {
            mesh.rig = mesh.rig.and_then(|i| new_indices[i]);
        }
    }

    pub(super) fn sample(
        &mut self,
        engine: &mut NativeEngine,
        span: (i64, i64),
        camera_fovs: bool,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<animation::Frame>, CommandError> {
        let to_frame = |f| {
            i32::try_from(f).map_err(|_| failed(format!("frame {f} is outside the frame range")))
        };
        let first = to_frame(span.0)?;
        let last = to_frame(span.1)?;
        if self.rigs.is_empty()
            && self.meshes.values().all(|mesh| mesh.keys.is_none())
            && !camera_fovs
            && let Some((samples, diagnostics)) = engine.sample_export_transforms(first..=last)?
        {
            scene::append_warnings(warnings, diagnostics);
            self.frames = Some((first, last));
            return Ok(samples.into_iter().map(animation::Frame::transforms).collect());
        }
        let checkpoint = engine.checkpoint();
        for rig in &mut self.rigs {
            rig.frames.clear();
            for joint in &mut rig.joints {
                joint.frames.clear();
            }
        }
        for mesh in self.meshes.values_mut() {
            for morph in &mut mesh.morphs {
                morph.weights.clear();
            }
        }
        let mut transforms = Vec::new();
        let mut relative_motion = HashSet::new();
        let sampled = (first..=last).try_for_each(|frame| {
            engine.frame_set(frame)?;
            scene::append_warnings(warnings, engine.warnings());
            let sample = animation::Frame::capture(engine, camera_fovs);
            for (&armature, rig) in self.armatures.iter().zip(&mut self.rigs) {
                let pose = engine.evaluated_bone_matrices(armature)?;
                let by_name: HashMap<_, _> = pose
                    .bones
                    .iter()
                    .map(|bone| (bone.name.as_str(), bone.matrix))
                    .collect();
                rig.frames.push(pose.world);
                for (index, joint) in rig.joints.iter_mut().enumerate() {
                    let local = if index == pose.bones.len() {
                        Mat4::IDENTITY
                    } else {
                        *by_name.get(joint.name.as_str()).ok_or_else(|| {
                            failed(format!(
                                "'{}': bone '{}' is missing at frame {frame}",
                                rig.name, joint.name
                            ))
                        })?
                    };
                    joint.frames.push(pose.world * local);
                }
            }
            for (id, mesh) in &mut self.meshes {
                if let Some(rig) = mesh.rig.map(|index| &self.rigs[index])
                    && !relative_motion.contains(id)
                    && let Some(matrix) = sample.transforms.get(id)
                    && let Some(&armature) = rig.frames.last()
                    && !(armature.inverse() * model::matrix(matrix))
                        .abs_diff_eq(rig.world.inverse() * mesh.world, 1e-5)
                {
                    relative_motion.insert(*id);
                }
                if let Some(keys) = &mesh.keys {
                    let values = engine.evaluated_shape_weights(keys, warnings)?;
                    for (&i, morph) in mesh.key_indices.iter().zip(&mut mesh.morphs) {
                        morph.weights.push(values[i]);
                    }
                }
            }
            transforms.push(sample);
            Ok::<_, CommandError>(())
        });
        engine.restore(&checkpoint)?;
        sampled?;
        self.frames = Some((first, last));
        for (id, mesh) in &mut self.meshes {
            if relative_motion.contains(id) {
                warnings.push(format!("'{}': the mesh moves relative to its armature; its relative transform animation is not exported", mesh.name));
            }
            for morph in &mut mesh.morphs {
                if morph
                    .weights
                    .iter()
                    .all(|weight| (weight - morph.weight).abs() <= 1e-6)
                {
                    morph.weights.clear();
                }
            }
        }
        Ok(transforms)
    }

    pub(super) fn moves(&self) -> bool {
        self.rigs.iter().any(|rig| {
            rig.frames
                .iter()
                .any(|world| !world.abs_diff_eq(rig.world, 1e-6))
                || rig.joints.iter().any(|joint| {
                    joint
                        .frames
                        .iter()
                        .any(|pose| !pose.abs_diff_eq(joint.pose, 1e-6))
                })
        }) || self
            .meshes
            .values()
            .any(|mesh| mesh.morphs.iter().any(|morph| !morph.weights.is_empty()))
    }
}

#[cfg(test)]
mod face_tests {
    use super::same_faces;

    #[test]
    fn moved_diagonals_are_the_same_faces_but_other_corners_are_not() {
        let quads = [[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]];
        let flipped = [[0, 1, 2], [0, 2, 3], [5, 6, 7], [5, 7, 4]];
        assert!(same_faces(&quads, &flipped));
        let pentagon = [[0, 1, 2], [0, 2, 3], [0, 3, 4]];
        assert!(same_faces(&pentagon, &[[1, 2, 3], [1, 3, 4], [1, 4, 0]]));
        let swapped = [[4, 5, 6], [4, 6, 7], [0, 1, 2], [0, 2, 3]];
        assert!(!same_faces(&quads, &swapped));
        assert!(!same_faces(&quads, &quads[..2]));
        assert!(!same_faces(
            &quads,
            &[[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 8]]
        ));
    }
}

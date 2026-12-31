//! UsdSkel as Blender's armature writer and skel chaser lay it out: skeletons
//! and their animation, skinning weights, blend shape weights and `SkelRoot`s.
use super::layer::{Layer, Prim, Property, Value};
use super::{Out, State, decompose, mesh, names};
use ba_blend::mesh::Mesh;
use ba_blend::rig::Armature;
use ba_core::dom::{Handle, NativeEngine, Result as DomResult, ShimError};
use glam::{DMat4, Mat4};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

/// `eBone_Flag::BONE_NO_DEFORM`.
const NO_DEFORM: i32 = 1 << 12;

fn armature(engine: &NativeEngine, object: Handle) -> DomResult<Armature> {
    let data = engine.ptr(object, "data")?.ok_or_else(|| ShimError::missing("armature data"))?;
    engine
        .document()
        .armatures()
        .find(|a| a.old == data.old())
        .ok_or_else(|| ShimError::missing("armature data"))
}

/// Bones written, in armature order: all, or deforming bones and their parents.
fn chosen(armature: &Armature, deform_only: bool) -> Vec<usize> {
    if !deform_only {
        return (0..armature.bones.len()).collect();
    }
    let mut keep = vec![false; armature.bones.len()];
    for (i, bone) in armature.bones.iter().enumerate() {
        if bone.flag & NO_DEFORM != 0 {
            continue;
        }
        let mut next = Some(i);
        while let Some(j) = next {
            if keep[j] {
                break;
            }
            keep[j] = true;
            next = armature.bones[j].parent;
        }
    }
    (0..keep.len()).filter(|&i| keep[i]).collect()
}

pub(super) fn bone_names(engine: &NativeEngine, object: Handle, deform_only: bool) -> DomResult<Vec<String>> {
    let armature = armature(engine, object)?;
    Ok(chosen(&armature, deform_only).into_iter().map(|i| armature.bones[i].name.clone()).collect())
}

/// `Root/Child` joint paths of safe names.
fn joint_paths(state: &State, armature: &Armature, bones: &[usize]) -> Vec<String> {
    bones
        .iter()
        .map(|&i| {
            let mut path = state.safe(&armature.bones[i].name);
            let mut next = armature.bones[i].parent;
            while let Some(parent) = next {
                path = format!("{}/{path}", state.safe(&armature.bones[parent].name));
                next = armature.bones[parent].parent;
            }
            path
        })
        .collect()
}

#[derive(Default)]
pub(super) struct ArmatureState {
    /// Joint bone names and parent bone names.
    bones: Vec<(String, Option<String>)>,
    animation: Option<String>,
    initialized: bool,
}

/// Each joint's pose relative to its parent, from the evaluated pose.
fn local_pose(engine: &NativeEngine, object: Handle, bones: &[(String, Option<String>)]) -> DomResult<Vec<DMat4>> {
    let posed = engine.evaluated_bone_matrices(object)?;
    let matrices: HashMap<&str, Mat4> = posed.bones.iter().map(|b| (b.name.as_str(), b.matrix)).collect();
    let get = |name: &str| matrices.get(name).map_or(DMat4::IDENTITY, |m| m.as_dmat4());
    Ok(bones
        .iter()
        .map(|(name, parent)| match parent {
            Some(parent) => get(parent).inverse() * get(name),
            None => get(name),
        })
        .collect())
}

pub(super) fn sample(
    engine: &NativeEngine,
    state: &mut State,
    object: Handle,
    path: &str,
    out: &mut Out,
    skeleton: &mut ArmatureState,
    time: Option<f64>,
) -> DomResult<()> {
    if !skeleton.initialized {
        skeleton.initialized = true;
        let armature = armature(engine, object)?;
        let chosen = chosen(&armature, state.options.only_deform_bones);
        skeleton.bones = chosen
            .iter()
            .map(|&i| {
                let bone = &armature.bones[i];
                (bone.name.clone(), bone.parent.map(|p| armature.bones[p].name.clone()))
            })
            .collect();
        let joints = joint_paths(state, &armature, &chosen);
        let lengths = chosen.iter().map(|&i| armature.bones[i].length).collect();
        let binds = chosen
            .iter()
            .map(|&i| {
                let rest = armature.bones[i].rest;
                let mut m = [0.; 16];
                for (slot, &v) in m.iter_mut().zip(rest.as_flattened()) {
                    *slot = f64::from(v);
                }
                m
            })
            .collect();
        let rests = local_pose(engine, object, &skeleton.bones)?.iter().map(DMat4::to_cols_array).collect();
        out.prim.api("SkelBindingAPI");
        out.attr(None, "joints", "token[]", Value::Tokens(joints.clone()), None).uniform = true;
        out.attr(None, "bindTransforms", "matrix4d[]", Value::Matrices(binds), None).uniform = true;
        out.attr(None, "restTransforms", "matrix4d[]", Value::Matrices(rests), None).uniform = true;
        out.attr(None, "primvars:blender:bone_lengths", "float[]", Value::Floats(Cow::Owned(lengths)), None)
            .interpolation = Some("uniform");
        if time.is_some() || state.options.animation {
            let action = engine
                .value(object)?
                .follow("adt")
                .and_then(|adt| adt.follow("action"))
                .map(|a| a.id_name().to_owned());
            let name = action.map_or_else(|| "Action".to_owned(), |a| state.safe(&a));
            out.child(&name, "SkelAnimation");
            out.attr(Some(&name), "joints", "token[]", Value::Tokens(joints), None).uniform = true;
            out.prim.relate("skel:animationSource", vec![format!("{path}/{name}")]);
            skeleton.animation = Some(name);
        }
    }
    let Some(animation) = &skeleton.animation else {
        return Ok(());
    };
    let locals = local_pose(engine, object, &skeleton.bones)?;
    let mut translations = Vec::with_capacity(locals.len());
    let mut rotations = Vec::with_capacity(locals.len());
    let mut scales = Vec::with_capacity(locals.len());
    for local in locals {
        let (t, r, s) = decompose(local);
        translations.push(t.as_vec3().to_array());
        rotations.push([r.w as f32, r.x as f32, r.y as f32, r.z as f32]);
        scales.push(s.as_vec3().to_array());
    }
    out.attr(Some(animation), "translations", "float3[]", Value::Float3s(Cow::Owned(translations)), time);
    out.attr(Some(animation), "rotations", "quatf[]", Value::Quatfs(rotations), time);
    out.attr(Some(animation), "scales", "half3[]", Value::Half3s(scales), time);
    Ok(())
}

/// Joint indices and normalized weights of a skinned mesh.
pub(super) fn influences(
    engine: &NativeEngine,
    state: &mut State,
    object: Handle,
    armature: Handle,
    mesh: &Mesh,
    out: &mut Out,
    time: Option<f64>,
) -> DomResult<()> {
    let bones = bone_names(engine, armature, state.options.only_deform_bones)?;
    if bones.is_empty() || mesh.vertex_groups.is_empty() {
        state.warn(format!("'{}': no armature bones or vertex groups to skin with", engine.value(object)?.id_name()));
        return Ok(());
    }
    let index: HashMap<&str, i32> = bones.iter().enumerate().map(|(i, n)| (n.as_str(), i as i32)).collect();
    let joints: Vec<Option<i32>> = mesh.vertex_groups.iter().map(|g| index.get(g.as_str()).copied()).collect();
    let count = mesh.positions.len();
    let size = mesh.weights.iter().map(<[_]>::len).max().unwrap_or(0).max(1);
    let mut indices = vec![0i32; count * size];
    let mut weights = vec![0f32; count * size];
    for (vertex, row) in mesh.weights.iter().take(count).enumerate() {
        let base = vertex * size;
        for (j, &(group, weight)) in row.iter().enumerate() {
            if let Some(Some(joint)) = joints.get(group as usize) {
                indices[base + j] = *joint;
                weights[base + j] = weight;
            }
        }
        let block = &mut weights[base..base + size];
        let sum: f32 = block.iter().sum();
        if sum > f32::EPSILON {
            block.iter_mut().for_each(|w| *w /= sum);
        }
    }
    out.prim.api("SkelBindingAPI");
    let size = i32::try_from(size).unwrap_or(1);
    let attribute = out.attr(None, "primvars:skel:jointIndices", "int[]", Value::Ints(Cow::Owned(indices)), time);
    attribute.interpolation = Some("vertex");
    attribute.element_size = Some(size);
    let attribute = out.attr(None, "primvars:skel:jointWeights", "float[]", Value::Floats(Cow::Owned(weights)), time);
    attribute.interpolation = Some("vertex");
    attribute.element_size = Some(size);
    Ok(())
}

pub(super) enum Part<'a> {
    Mesh(&'a mut mesh::MeshState),
    Armature(&'a mut ArmatureState),
}

/// A data prim taking part in skeleton binding.
pub(super) struct Member<'a> {
    pub object: Handle,
    /// The object's prim path.
    pub path: &'a str,
    pub out: &'a mut Out,
    pub part: Part<'a>,
    pub xform: &'a mut Out,
    pub merged: bool,
}

impl Member<'_> {
    fn data_path(&self) -> String {
        if self.merged {
            self.path.to_owned()
        } else {
            format!("{}/{}", self.path, self.out.prim.name)
        }
    }
}

fn weights_at(samples: &[(Option<f64>, Vec<f32>)], index: usize) -> (Option<f64>, &[f32]) {
    samples.get(index).or_else(|| samples.last()).map_or((None, &[][..]), |(t, w)| (*t, w.as_slice()))
}

/// Bind skinned and blend-shape meshes to skeletons, merging the weights of
/// all meshes of a skeleton onto its animation.
pub(super) fn bind(engine: &NativeEngine, state: &mut State, members: &mut [Member<'_>]) -> DomResult<()> {
    let skeletons: HashMap<Handle, usize> = members
        .iter()
        .enumerate()
        .filter(|(_, m)| matches!(m.part, Part::Armature(_)))
        .map(|(i, m)| (m.object, i))
        .collect();
    let mut merges: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut unbound = Vec::new();
    for i in 0..members.len() {
        let Part::Mesh(mesh) = &members[i].part else {
            continue;
        };
        let (skin, geom, shaped) = (mesh.skin, mesh.skin_bind, mesh.shapes.is_some());
        let skeleton = skin.and_then(|a| skeletons.get(&a).copied());
        if let Some(geom) = geom {
            match skeleton {
                Some(index) => {
                    let target = members[index].data_path();
                    let out = &mut members[i].out;
                    out.prim.relate("skel:skeleton", vec![target]);
                    out.attr(None, "primvars:skel:geomBindTransform", "matrix4d", Value::Matrix(Box::new(geom.to_cols_array())), None);
                }
                None => {
                    let name = engine.value(members[i].object)?.id_name().to_owned();
                    state.warn(format!("'{name}': its armature is not exported, the mesh is not bound to a skeleton"));
                }
            }
        }
        if shaped {
            match skeleton {
                Some(index) => merges.entry(index).or_default().push(i),
                None => unbound.push(i),
            }
        }
    }
    for i in unbound {
        let member = &mut members[i];
        let Part::Mesh(mesh) = &member.part else {
            continue;
        };
        let Some(shapes) = &mesh.shapes else {
            continue;
        };
        let parent = member.path.to_owned();
        let skeleton = format!("{parent}/Skel");
        member.out.prim.relate("skel:skeleton", vec![skeleton.clone()]);
        let mut skel = Out::new("Skel", "Skeleton");
        skel.prim.api("SkelBindingAPI");
        let identity = DMat4::IDENTITY.to_cols_array();
        skel.attr(None, "joints", "token[]", Value::Tokens(vec!["joint1".into()]), None).uniform = true;
        skel.attr(None, "bindTransforms", "matrix4d[]", Value::Matrices(vec![identity]), None).uniform = true;
        skel.attr(None, "restTransforms", "matrix4d[]", Value::Matrices(vec![identity]), None).uniform = true;
        skel.child("Anim", "SkelAnimation");
        skel.attr(Some("Anim"), "blendShapes", "token[]", Value::Tokens(shapes.names.clone()), None).uniform = true;
        for (time, weights) in &shapes.samples {
            skel.attr(Some("Anim"), "blendShapeWeights", "float[]", Value::Floats(Cow::Owned(weights.clone())), *time);
        }
        skel.prim.relate("skel:animationSource", vec![format!("{skeleton}/Anim")]);
        member.xform.prim.children.push(skel.finish());
    }
    let mut ordered: Vec<(usize, Vec<usize>)> = merges.into_iter().collect();
    ordered.sort_unstable();
    for (skeleton, meshes) in ordered {
        let mut used = HashSet::new();
        let mut all_names = Vec::new();
        let mut samples = Vec::new();
        for &i in &meshes {
            let member = &mut members[i];
            let Part::Mesh(mesh) = &member.part else {
                continue;
            };
            let Some(shapes) = &mesh.shapes else {
                continue;
            };
            let unique: Vec<String> = shapes.names.iter().map(|n| names::unique(n.clone(), &mut used)).collect();
            member.out.attr(None, "skel:blendShapes", "token[]", Value::Tokens(unique.clone()), None);
            all_names.extend(unique);
            samples.push(shapes.samples.clone());
        }
        let member = &mut members[skeleton];
        let path = member.data_path();
        let animation = match &member.part {
            Part::Armature(state) => state.animation.clone(),
            Part::Mesh(_) => None,
        };
        let animation = animation.unwrap_or_else(|| {
            member.out.child("Anim", "SkelAnimation");
            member.out.prim.relate("skel:animationSource", vec![format!("{path}/Anim")]);
            "Anim".to_owned()
        });
        member.out.attr(Some(&animation), "blendShapes", "token[]", Value::Tokens(all_names), None).uniform = true;
        let times = samples.iter().map(Vec::len).max().unwrap_or(0);
        for index in 0..times {
            let time = samples.first().map_or(None, |s| weights_at(s, index).0);
            let weights: Vec<f32> = samples.iter().flat_map(|s| weights_at(s, index).1.iter().copied()).collect();
            member.out.attr(Some(&animation), "blendShapeWeights", "float[]", Value::Floats(Cow::Owned(weights)), time);
        }
    }
    Ok(())
}

fn bindings(prim: &Prim<'static>, path: &str, out: &mut Vec<(String, String)>) {
    for (name, property) in &prim.props {
        if name == "skel:skeleton"
            && let Property::Relationship { targets, .. } = property
            && let Some(target) = targets.first()
        {
            out.push((path.to_owned(), target.clone()));
        }
    }
    for child in &prim.children {
        bindings(child, &format!("{path}/{}", child.name), out);
    }
}

fn unnest(prim: &mut Prim<'static>, inside: bool) {
    let skel_root = prim.type_name == "SkelRoot";
    if skel_root && inside {
        prim.type_name = "Xform";
    }
    for child in &mut prim.children {
        unnest(child, inside || skel_root);
    }
}

/// Type the common ancestor of every bound mesh and its skeleton `SkelRoot`.
pub(super) fn promote_roots(layer: &mut Layer<'static>) {
    let mut bound = Vec::new();
    for prim in &layer.prims {
        bindings(prim, &format!("/{}", prim.name), &mut bound);
    }
    for (mesh, skeleton) in bound {
        let common: Vec<&str> = mesh
            .split('/')
            .skip(1)
            .zip(skeleton.split('/').skip(1))
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a)
            .collect();
        if common.is_empty() {
            continue;
        }
        if let Some(prim) = layer.prim_mut(&format!("/{}", common.join("/")))
            && (prim.type_name == "Xform" || prim.type_name.is_empty())
        {
            prim.type_name = "SkelRoot";
        }
    }
    for prim in &mut layer.prims {
        unnest(prim, false);
    }
}

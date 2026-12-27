//! `usd_skel_convert.cc`: skeletons as armatures, blendshapes as shape keys and
//! joint weights as vertex groups.
use super::Reading;
use super::mesh::Mesh;
use super::values::{self, Column};
use glam::{DMat3, DMat4, DQuat, DVec3, Mat3, Vec3};
use ba_core::dom::NativeEngine;
use openusd::{
    sdf,
    usd::{Prim, Stage},
    vt::Value,
};
use std::collections::{HashMap, HashSet};

/// Location, rotation (w, x, y, z) and scale of a pose channel.
pub(super) type Channel = ([f32; 3], [f32; 4], [f32; 3]);

pub(super) struct Bone {
    pub name: String,
    pub parent: Option<usize>,
    pub head: [f32; 3],
    pub tail: [f32; 3],
    pub roll: f32,
}

#[derive(Default)]
pub(super) struct Armature {
    pub bones: Vec<Bone>,
    /// The rest pose relative to the bind pose.
    pub pose: Option<Vec<Channel>>,
    /// Action name, frames, and per bone one channel per frame.
    pub action: Option<(String, Vec<f64>, Vec<Vec<Channel>>)>,
}

#[derive(Default)]
pub(super) struct Skinning {
    /// The bound skeleton's prim path, for the Armature modifier.
    pub skeleton: Option<sdf::Path>,
    /// The object of that skeleton, set once all objects are known.
    pub armature: Option<usize>,
    pub armature_modifier: bool,
    pub groups: Vec<(String, Vec<i32>, Vec<f32>)>,
    /// Shape keys after `Basis`, with their positions; `None` adds no key.
    pub keys: Option<Vec<(String, Vec<[f32; 3]>)>>,
    /// Keyed values per shape key name.
    pub key_anim: Vec<(String, Vec<(f64, f32)>)>,
}

fn tokens(prim: &Prim, name: &str) -> Result<Vec<String>, String> {
    Ok(match values::get(prim, name)? {
        Some(Value::TokenVec(v)) => v.into_iter().map(|t| t.as_str().to_owned()).collect(),
        Some(Value::StringVec(v)) => v,
        _ => Vec::new(),
    })
}

fn matrices(prim: &Prim, name: &str) -> Result<Vec<DMat4>, String> {
    Ok(match values::get(prim, name)? {
        // Gf matrices use row vectors; their storage is our column matrix.
        Some(Value::Matrix4dVec(v)) => v.into_iter().map(|m| DMat4::from_cols_array(&m.0)).collect(),
        _ => Vec::new(),
    })
}

/// The first target of a relationship on the prim or its nearest ancestor.
pub(super) fn inherited(stage: &Stage, prim: &Prim, name: &str) -> Result<Option<Prim>, String> {
    let mut current = Some(prim.clone());
    while let Some(p) = current.filter(|p| !p.path().is_abs_root()) {
        let targets = p.relationship(name).forwarded_targets().map_err(|e| e.to_string())?;
        if let Some(target) = targets.into_iter().next() {
            return stage.prim(target).map(Some).map_err(|e| e.to_string());
        }
        current = p.parent();
    }
    Ok(None)
}

/// The skeleton a mesh is skinned by; instance proxies are not bound.
pub(super) fn bound_skeleton(stage: &Stage, prim: &Prim) -> Result<Option<sdf::Path>, String> {
    if prim.is_instance_proxy().map_err(|e| e.to_string())? {
        return Ok(None);
    }
    Ok(inherited(stage, prim, "skel:skeleton")?.map(|p| p.path().clone()))
}

fn leaf(joint: &str) -> &str {
    joint.rsplit('/').next().unwrap_or(joint)
}

/// `UsdSkelTopology`: the parent is the nearest ancestor path in the list.
fn parents(joints: &[String]) -> Vec<Option<usize>> {
    let index: HashMap<&str, usize> = joints.iter().enumerate().map(|(i, j)| (j.as_str(), i)).collect();
    joints
        .iter()
        .map(|joint| {
            let mut path = joint.as_str();
            while let Some((parent, _)) = path.rsplit_once('/') {
                if let Some(&i) = index.get(parent) {
                    return Some(i);
                }
                path = parent;
            }
            None
        })
        .collect()
}

/// `GfMatrix3d::ExtractRotationQuat` of the normalized axes, as w, x, y, z.
fn gf_quat(m: DMat3) -> [f64; 4] {
    let e = |i: usize, j: usize| m.col(i)[j];
    let i = if e(0, 0) > e(1, 1) {
        if e(0, 0) > e(2, 2) { 0 } else { 2 }
    } else if e(1, 1) > e(2, 2) {
        1
    } else {
        2
    };
    let trace = e(0, 0) + e(1, 1) + e(2, 2);
    let mut q = [0.0; 4];
    if trace > e(i, i) {
        let r = 0.5 * (trace + 1.0).sqrt();
        q = [
            r,
            (e(1, 2) - e(2, 1)) / (4.0 * r),
            (e(2, 0) - e(0, 2)) / (4.0 * r),
            (e(0, 1) - e(1, 0)) / (4.0 * r),
        ];
    } else {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        let s = 0.5 * (e(i, i) - e(j, j) - e(k, k) + 1.0).sqrt();
        q[1 + i] = s;
        q[1 + j] = (e(i, j) + e(j, i)) / (4.0 * s);
        q[1 + k] = (e(k, i) + e(i, k)) / (4.0 * s);
        q[0] = (e(j, k) - e(k, j)) / (4.0 * s);
    }
    q[0] = q[0].clamp(-1.0, 1.0);
    q
}

/// Location, normalized rotation and signed scale of an affine matrix.
pub(super) fn decompose(m: DMat4) -> (DVec3, DMat3, DVec3) {
    let mut axes = [m.x_axis.truncate(), m.y_axis.truncate(), m.z_axis.truncate()];
    let mut size = DVec3::new(axes[0].length(), axes[1].length(), axes[2].length());
    for (axis, len) in axes.iter_mut().zip(size.to_array()) {
        *axis = if len > 0.0 { *axis / len } else { DVec3::ZERO };
    }
    let mut rotation = DMat3::from_cols(axes[0], axes[1], axes[2]);
    if rotation.determinant() < 0.0 {
        rotation = rotation * -1.0;
        size = -size;
    }
    (m.w_axis.truncate(), rotation, size)
}

fn channel(t: DVec3, q: [f64; 4], s: DVec3) -> Channel {
    (t.as_vec3().to_array(), q.map(|v| v as f32), s.as_vec3().to_array())
}

pub(super) fn skeleton(prim: &Prim, reading: &mut Reading<'_>) -> Result<Armature, String> {
    let joints = tokens(prim, "joints")?;
    let mut armature = Armature::default();
    let mut unique = HashSet::new();
    let valid = |j: &str| j.strip_prefix('/').unwrap_or(j).split('/').all(|s| !s.is_empty() && !s.contains('.'));
    if !joints.iter().all(|j| valid(j) && unique.insert(j.as_str())) {
        reading.warnings.push(format!(
            "USD joint order array contains invalid or duplicated paths for skeleton {}",
            prim.path()
        ));
        return Ok(armature);
    }
    let bind = matrices(prim, "bindTransforms")?;
    if bind.len() != joints.len() {
        reading.warnings.push(format!("Mismatch in bind xforms and joint counts for skeleton {}", prim.path()));
        return Ok(armature);
    }
    let parents = parents(&joints);
    let heads: Vec<DVec3> = bind.iter().map(|m| m.w_axis.truncate()).collect();
    let axes: Vec<DVec3> = bind.iter().map(|m| m.y_axis.truncate().normalize_or(DVec3::Y)).collect();
    let negative = bind.iter().any(|m| m.determinant() < 0.0);
    if negative {
        reading.warnings.push(format!(
            "USD Skeleton Import: bone matrices with negative determinants detected in prim {}. The skeletal animation won't be imported",
            prim.path()
        ));
    }
    let stored = values::get(prim, "primvars:blender:bone_lengths")?.and_then(values::floats);
    let lengths: Vec<f64> = match stored {
        Some(lengths) if lengths.len() == joints.len() => lengths.into_iter().map(f64::from).collect(),
        _ => {
            let mut lengths = vec![1.0; joints.len()];
            let mut children = vec![Vec::new(); joints.len()];
            for (i, parent) in parents.iter().enumerate() {
                if let Some(p) = *parent {
                    children[p].push(i);
                }
            }
            let significant = |len: f64, head: DVec3| len > 0.00001 * head.abs().max_element();
            let mut total = 0.0;
            for (i, list) in children.iter().enumerate() {
                if list.is_empty() {
                    continue;
                }
                let average = list.iter().map(|&c| heads[c]).sum::<DVec3>() / list.len() as f64;
                let len = (average - heads[i]).length();
                if significant(len, heads[i]) {
                    lengths[i] = len;
                    total += len;
                }
            }
            total /= joints.len().max(1) as f64;
            for (i, list) in children.iter().enumerate() {
                if list.is_empty() && significant(total, heads[i]) {
                    lengths[i] = total;
                }
            }
            lengths
        }
    };
    for (i, joint) in joints.iter().enumerate() {
        let head = heads[i].as_vec3();
        let axis = axes[i].as_vec3();
        let tail = head + axis * lengths[i] as f32;
        let zero = Mat3::from_cols_array(&NativeEngine::bone_rest_matrix(axis.to_array(), 0.));
        let z = bind[i].z_axis.truncate().normalize_or(DVec3::Z).as_vec3();
        let local_z: Vec3 = zero.transpose() * z;
        armature.bones.push(Bone {
            name: leaf(joint).to_owned(),
            parent: parents[i],
            head: head.to_array(),
            tail: tail.to_array(),
            roll: local_z.x.atan2(local_z.z),
        });
    }
    let rest = matrices(prim, "restTransforms")?;
    let bind_local: Vec<DMat4> = bind
        .iter()
        .enumerate()
        .map(|(i, m)| parents[i].map_or(*m, |p| bind[p].inverse() * *m))
        .collect();
    let has_rest = rest.len() == joints.len();
    if has_rest {
        armature.pose = Some(
            rest.iter()
                .zip(&bind_local)
                .map(|(r, b)| {
                    let (t, rot, s) = decompose(b.inverse() * *r);
                    let q = DQuat::from_mat3(&rot).normalize();
                    let q = if q.w < 0.0 { -q } else { q };
                    channel(t, [q.w, q.x, q.y, q.z], s)
                })
                .collect(),
        );
    }
    if negative {
        return Ok(armature);
    }
    let Some(anim) = inherited(reading.source.stage, prim, "skel:animationSource")? else {
        return Ok(armature);
    };
    let attrs = ["translations", "rotations", "scales"].map(|n| anim.attribute(n));
    let mut frames = Vec::new();
    for attr in &attrs {
        frames.extend(values::samples(attr)?);
    }
    frames.sort_by(f64::total_cmp);
    frames.dedup();
    if frames.is_empty() {
        return Ok(armature);
    }
    let anim_joints = tokens(&anim, "joints")?;
    let mapping: Vec<Option<usize>> = {
        let index: HashMap<&str, usize> =
            anim_joints.iter().enumerate().map(|(i, j)| (j.as_str(), i)).collect();
        joints.iter().map(|j| index.get(j.as_str()).copied()).collect()
    };
    if !has_rest && mapping.iter().any(Option::is_none) {
        reading.warnings.push(format!("Couldn't compute joint local transforms for {}", anim.path()));
        return Ok(armature);
    }
    let mut channels: Vec<Vec<Channel>> = joints.iter().map(|_| Vec::with_capacity(frames.len())).collect();
    let mut previous: Vec<Option<[f64; 4]>> = vec![None; joints.len()];
    let mut kept = Vec::with_capacity(frames.len());
    for &frame in &frames {
        let translations = values::at(&attrs[0], frame)?.and_then(values::float3s).unwrap_or_default();
        let rotations = values::at(&attrs[1], frame)?.and_then(values::quats).unwrap_or_default();
        let scales = values::at(&attrs[2], frame)?.and_then(values::float3s).unwrap_or_default();
        if translations.len() != anim_joints.len()
            || rotations.len() != anim_joints.len()
            || scales.len() != anim_joints.len()
        {
            reading.warnings.push(format!("Couldn't compute joint local transforms on frame {frame}"));
            continue;
        }
        for (i, list) in channels.iter_mut().enumerate() {
            let local = match mapping[i] {
                Some(k) => {
                    let [w, x, y, z] = rotations[k].map(f64::from);
                    let q = DQuat::from_xyzw(x, y, z, w);
                    let q = if q.length_squared() > 0.0 { q.normalize() } else { DQuat::IDENTITY };
                    DMat4::from_scale_rotation_translation(
                        DVec3::from(scales[k].map(f64::from)),
                        q,
                        DVec3::from(translations[k].map(f64::from)),
                    )
                }
                None => rest[i],
            };
            let (t, rot, s) = decompose(bind_local[i].inverse() * local);
            let mut q = gf_quat(rot);
            if let Some(prev) = previous[i]
                && prev.iter().zip(&q).map(|(a, b)| a * b).sum::<f64>() < 0.0
            {
                q = q.map(|v| -v);
            }
            previous[i] = Some(q);
            list.push(channel(t, q, s));
        }
        kept.push(frame);
    }
    if !kept.is_empty() {
        let name = anim.path().name().unwrap_or("Action").to_owned();
        armature.action = Some((name, kept, channels));
    }
    Ok(armature)
}

/// `import_blendshapes` and `import_mesh_skel_bindings`.
pub(super) fn bind_mesh(prim: &Prim, mesh: &mut Mesh, reading: &mut Reading<'_>) -> Result<(), String> {
    if prim.is_instance_proxy().map_err(|e| e.to_string())? {
        return Ok(());
    }
    if reading.options.import_blendshapes {
        blendshapes(prim, mesh, reading)?;
    }
    if reading.options.import_skeletons {
        weights(prim, mesh, reading)?;
    }
    Ok(())
}

fn blendshapes(prim: &Prim, mesh: &mut Mesh, reading: &mut Reading<'_>) -> Result<(), String> {
    let targets = prim
        .relationship("skel:blendShapeTargets")
        .targets()
        .map_err(|e| e.to_string())?;
    let names = tokens(prim, "skel:blendShapes")?;
    if targets.is_empty() || names.is_empty() {
        return Ok(());
    }
    if targets.len() != names.len() {
        reading.warnings.push(format!(
            "Number of blendshapes does not match number of blendshape targets for prim {}",
            prim.path()
        ));
        return Ok(());
    }
    let mut keys = Vec::new();
    let mut added = HashSet::new();
    for (name, path) in names.iter().zip(&targets) {
        let shape = reading.source.stage.prim(path.clone()).map_err(|e| e.to_string())?;
        if !super::material::is_type(&shape, "BlendShape")? {
            continue;
        }
        let offsets = values::get(&shape, "offsets")?.and_then(values::float3s).unwrap_or_default();
        if offsets.is_empty() {
            reading.warnings.push(format!("No offsets for blend shape {path}"));
            continue;
        }
        added.insert(name.as_str());
        let mut positions = mesh.positions.clone();
        let add = |p: &mut [f32; 3], o: [f32; 3]| {
            for (a, b) in p.iter_mut().zip(o) {
                *a += b;
            }
        };
        let points = values::get(&shape, "pointIndices")?.and_then(values::ints).unwrap_or_default();
        if points.is_empty() {
            for (p, &o) in positions.iter_mut().zip(&offsets) {
                add(p, o);
            }
        } else {
            for (&point, &o) in points.iter().zip(&offsets) {
                if let Some(p) = usize::try_from(point).ok().and_then(|i| positions.get_mut(i)) {
                    add(p, o);
                } else {
                    reading.warnings.push(format!("Out of bounds point index {point} for blendshape {path}"));
                }
            }
        }
        keys.push((name.clone(), positions));
    }
    mesh.skinning.keys = Some(keys);
    let Some(skeleton) = inherited(reading.source.stage, prim, "skel:skeleton")? else {
        return Ok(());
    };
    let Some(anim) = inherited(reading.source.stage, &skeleton, "skel:animationSource")? else {
        return Ok(());
    };
    let anim_names = tokens(&anim, "blendShapes")?;
    let weights = anim.attribute("blendShapeWeights");
    let times = values::samples(&weights)?;
    if anim_names.is_empty() || times.is_empty() {
        return Ok(());
    }
    let mut seen = HashSet::new();
    let slots: Vec<Option<usize>> = anim_names
        .iter()
        .map(|name| {
            (added.contains(name.as_str()) && seen.insert(name.as_str())).then(|| {
                mesh.skinning.key_anim.push((name.clone(), Vec::with_capacity(times.len())));
                mesh.skinning.key_anim.len() - 1
            })
        })
        .collect();
    for &time in &times {
        let values = values::at(&weights, time)?.and_then(values::floats).unwrap_or_default();
        if values.len() != anim_names.len() {
            reading.warnings.push(format!(
                "Number of weight samples does not match number of shapekey curve entries for frame {time}"
            ));
            continue;
        }
        for (slot, value) in slots.iter().zip(values) {
            if let Some(slot) = *slot {
                mesh.skinning.key_anim[slot].1.push((time, value));
            }
        }
    }
    Ok(())
}

fn weights(prim: &Prim, mesh: &mut Mesh, reading: &mut Reading<'_>) -> Result<(), String> {
    let Some(skeleton) = inherited(reading.source.stage, prim, "skel:skeleton")? else {
        return Ok(());
    };
    mesh.skinning.skeleton = Some(skeleton.path().clone());
    let mut joints = tokens(prim, "skel:joints")?;
    if joints.is_empty() {
        joints = tokens(&skeleton, "joints")?;
    }
    if joints.is_empty() {
        return Ok(());
    }
    let indices_attr = prim.attribute("primvars:skel:jointIndices");
    let weights_attr = prim.attribute("primvars:skel:jointWeights");
    let (Some(indices), Some(weights)) = (values::value(&indices_attr)?, values::value(&weights_attr)?) else {
        return Ok(());
    };
    let size = values::element_size(&weights_attr);
    if values::element_size(&indices_attr) != size {
        reading.warnings.push(format!(
            "Joint weights and joint indices element size mismatch for prim {}",
            prim.path()
        ));
        return Ok(());
    }
    let (Some(Column::Int(indices)), Some(Column::Float(weights))) = (
        values::flattened(&indices_attr, indices)?,
        values::flattened(&weights_attr, weights)?,
    ) else {
        return Ok(());
    };
    if indices.is_empty() || weights.is_empty() {
        return Ok(());
    }
    if indices.len() != weights.len() {
        reading.warnings.push(format!("Joint weights and joint indices size mismatch for prim {}", prim.path()));
        return Ok(());
    }
    let interpolation = values::interpolation(&weights_attr, "constant");
    let verts = mesh.positions.len();
    let expected = match interpolation.as_str() {
        "vertex" => verts * size,
        "constant" => size,
        _ => {
            reading.warnings.push(format!(
                "Unexpected joint weights interpolation type {interpolation} for prim {}",
                prim.path()
            ));
            return Ok(());
        }
    };
    if weights.len() != expected {
        reading.warnings.push(format!(
            "Joint weights of unexpected size for {interpolation} interpolation for prim {}",
            prim.path()
        ));
        return Ok(());
    }
    // Check every joint before committing anything to the mesh.
    if let Some(&index) = indices.iter().find(|&&i| i < 0 || i as usize >= joints.len()) {
        reading.warnings.push(format!("Out of bound joint index {index} for mesh {}", prim.path()));
        return Ok(());
    }
    // Groups follow the order in which the joints first appear.
    let mut group_of: Vec<Option<Option<usize>>> = vec![None; joints.len()];
    let mut used = false;
    for &index in &indices {
        let slot = index as usize;
        if group_of[slot].is_none() {
            used = true;
            let name = leaf(&joints[slot]);
            let fresh = !mesh.skinning.groups.iter().any(|g| g.0 == name);
            group_of[slot] = Some(fresh.then(|| {
                mesh.skinning.groups.push((name.to_owned(), Vec::new(), Vec::new()));
                mesh.skinning.groups.len() - 1
            }));
        }
    }
    if !used {
        return Ok(());
    }
    mesh.skinning.armature_modifier = true;
    for vertex in 0..verts {
        let offset = if interpolation == "vertex" { vertex * size } else { 0 };
        for k in offset..offset + size {
            let w = weights[k];
            if w < 0.00001 {
                continue;
            }
            let Some(Some(group)) = group_of[indices[k] as usize] else { continue };
            let (_, list, values) = &mut mesh.skinning.groups[group];
            if list.last() == Some(&(vertex as i32)) {
                if let Some(last) = values.last_mut() {
                    *last = w;
                }
            } else {
                list.push(vertex as i32);
                values.push(w);
            }
        }
    }
    Ok(())
}

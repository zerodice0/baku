//! Saved-frame shutter motion for transforms, camera lenses and deformation.
//! Ordinary samples use the worker's BAMOT001 sidecar. A Vector pass also
//! has the expanded entities, so each collection occurrence gets its own track.
use crate::blend_bridge::{animation, constraints, key, matrix, members, rigs, shapes, world_transform};
use crate::dom::frame_data::{self, DeformSample};
use anyhow::Result;
use ba_blend::{
    Blend,
    mesh::Mesh,
    scene::{InstanceLimits, InstanceMode, LinkedFiles, Object, ObjectType},
};
use ba_scene_graph::{Entity, Id, MeshArray, Motion, Scene, wire};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

// Cycles Object::MAX_MOTION_STEPS is 129 (2^7 intervals + the endpoint).
const MOTION_EXPONENT: usize = 7;
const MAGIC: &[u8; 8] = b"BAMOT001";
const GEOMETRY: Id = [1; 16];

struct Record {
    name: String,
    center: [f32; 12],
    transform: Option<Vec<[f32; 12]>>,
    lens: Option<[f32; 3]>,
    deform: Option<(u32, Vec<f32>)>,
    subdivision_cage: bool,
    normals: Vec<f32>,
    // Triangle corners per step, or zero for one normal per vertex.
    corners: u32,
    stride: u8,
}

struct Frame {
    transforms: HashMap<u64, [f32; 12]>,
    deform: HashMap<u64, Vec<[f32; 3]>>,
    cages: HashMap<u64, Mesh>,
    instances: HashMap<Id, [f32; 12]>,
}

struct CollectionMotion<'a> {
    sources: LinkedFiles<'a>,
    namespace: Id,
    roots: HashSet<u64>,
}

impl CollectionMotion<'_> {
    fn sample(&self, objects: &mut [Object], transforms: &HashMap<u64, [f32; 12]>) -> HashMap<Id, [f32; 12]> {
        for object in objects.iter_mut() {
            if let Some(&transform) = transforms.get(&object.old) {
                object.matrix_world = matrix(transform).to_cols_array_2d();
            }
            // The instance resolver uses authored flags, not the flags
            // propagated to ordinary objects by scene membership.
            object.visibility.hide_render = object.hide_render;
            object.visibility.hide_camera = object.hide_camera;
            object.visibility.holdout = object.holdout;
        }
        self.sources.collection_instances_with(
            objects, &self.roots, InstanceMode::Render, InstanceLimits::default(),
        ).unwrap_or_default().into_iter().map(|instance| {
            let id = instance.path[1..].iter().fold(
                key(self.namespace, b"OB", instance.path[0]),
                |scope, &old| key(scope, b"instance", old),
            );
            (id, world_transform(&instance.object))
        }).collect()
    }
}

fn temp_id(old: u64) -> Id {
    let mut id = [0; 16];
    id[..8].copy_from_slice(&old.to_le_bytes());
    id[8] = 0x42;
    id
}

fn finite(value: f32) -> bool {
    value.is_finite()
}

fn determinant(r0: &[f32; 12], r1: &[f32; 12], r2: &[f32; 12]) -> f64 {
    let [a, b, c, ..] = r0.map(f64::from);
    let [_, _, _, _, d, e, f, ..] = r1.map(f64::from);
    let [.., g, h, i, _] = r2.map(f64::from);
    a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
}

pub(super) fn certifies(a: &[f32; 12], b: &[f32; 12]) -> bool {
    let start = determinant(a, a, a);
    let end = determinant(b, b, b);
    let first = determinant(b, a, a) + determinant(a, b, a) + determinant(a, a, b);
    let second = determinant(a, b, b) + determinant(b, a, b) + determinant(b, b, a);
    let sign = if start < 0.0 { -1.0 } else { 1.0 };
    end * sign > 0.0 && first * sign >= 0.0 && second * sign >= 0.0
}

fn deform_positions(
    file: &Blend<'_>,
    dir: &Path,
    object: &Object,
    frame: f32,
    skins: &HashMap<u64, MeshArray<[f32; 3]>>,
    computed: &DeformSample,
) -> Option<Vec<[f32; 3]>> {
    if object.ty != ObjectType::Mesh {
        return None;
    }
    if let Some(points) = computed.get(&object.old) {
        if object.modifiers.iter().all(|m| !m.show_render) {
            return Some(points.as_ref().clone());
        }
        // The worker refits the evaluated surface, so carry the moved cage
        // through the same stack the still frame used.
        let mut mesh: Mesh = file.mesh(object.data).ok()?;
        if mesh.positions.len() != points.len() {
            return None;
        }
        mesh.positions = std::sync::Arc::clone(points).into();
        mesh.normals.clear();
        mesh.custom_normals = None;
        let slots = vec![GEOMETRY; object.material_slots.len().max(1)];
        let mut budget = usize::MAX;
        let lowered = crate::blend_bridge::eval::lower(
            file,
            &mut mesh,
            object,
            &slots,
            None,
            &mut budget,
        )
        .ok()?;
        return Some(lowered.positions.into_vec());
    }
    let mut active = object.modifiers.iter().filter(|m| m.show_render
        && !crate::blend_bridge::eval::skip_in_stack(&m.kind));
    let first = active.next();
    if active.next().is_none() && let Some(modifier) = first {
        match modifier.kind.as_str() {
            "ARMATURE" => return skins.get(&object.old).map(|points| points.to_vec()),
            "MESH_CACHE" => {
                use crate::blend_bridge::eval::{cache_geometry, external_reads_allowed};
                if !external_reads_allowed() { return None; }
                let mesh = file.mesh(object.data).ok()?;
                return cache_geometry::mesh_cache_positions(
                    file.get(modifier.old)?, &mesh, &mesh, dir, f64::from(frame),
                    cache_geometry::saved_fps(file),
                );
            }
            _ => {}
        }
    }
    if first.is_some() {
        return None;
    }
    let value = file.get(object.data)?;
    if value.ty() != "Mesh" || value.ptr("key") == 0 {
        return None;
    }
    let mesh: Mesh = file.mesh(object.data).ok()?;
    shapes::positions_for_object(file, object.old, &mesh, frame).ok()
}

fn sample_frame(
    file: &Blend<'_>,
    dir: &Path,
    membership: Option<&HashSet<u64>>,
    frame: f32,
    raw: &[Object],
    computed: &DeformSample,
    collections: Option<&CollectionMotion<'_>>,
) -> Result<Frame> {
    let mut objects = raw.to_vec();
    let influences = animation::sample(file, &mut objects, frame);
    let rigs::Sample {
        skins,
        poses,
        linked,
        ..
    } = rigs::evaluate_pose(file, dir, &objects, frame);
    let mut scene = Scene::default();
    for object in &objects {
        if collections.is_none() && membership.is_some_and(|set| !set.contains(&object.old)) {
            continue;
        }
        let id = temp_id(object.old);
        let mut entity = Entity::new(id);
        entity.transform = world_transform(object);
        if matrix(entity.transform).determinant() == 0. {
            entity.transform = ba_scene_graph::IDENTITY;
            for i in 0..3 {
                entity.transform[i * 4 + 3] = object.matrix_world[3][i];
            }
        }
        if object.ty == ObjectType::Mesh
            && (linked.contains_key(&object.data)
                || file
                    .get(object.data)
                    .is_some_and(|value| value.ty() == "Mesh"))
        {
            entity.geometry = GEOMETRY;
        }
        scene.entities.insert(id, entity);
    }
    scene.frame = frame.floor() as i32;
    scene.subframe = frame - scene.frame as f32;
    constraints::apply(file, dir, &mut scene, &poses, &influences, temp_id);
    let mut transforms = HashMap::new();
    let mut deform = HashMap::new();
    let mut cages = HashMap::new();
    let worlds = HashMap::new();
    let nodes = crate::blend_bridge::eval::NodesContext::new(&objects, &skins, &worlds, &poses);
    for object in &objects {
        if let Some(entity) = scene.entities.get(&temp_id(object.old)) {
            transforms.insert(object.old, entity.transform);
        }
        if membership.is_some_and(|set| !set.contains(&object.old)) {
            continue;
        }
        if object.ty == ObjectType::Mesh
            && crate::blend_bridge::eval::adaptive_subdivision_modifier(file, object).is_some()
        {
            let known = computed.get(&object.old);
            let skin = skins.get(&object.old);
            let has_keys = file.get(object.data).is_some_and(|id| id.ptr("key") != 0);
            if (known.is_some() || skin.is_some() || has_keys)
                && let Ok(mut mesh) = file.mesh(object.data)
            {
                let positions = if let Some(points) = known {
                    if points.len() != mesh.positions.len() { continue; }
                    Some(points.as_ref().clone())
                } else if has_keys {
                    shapes::positions_for_object(file, object.old, &mesh, frame).ok()
                } else {
                    None
                };
                if let Some(positions) = positions {
                    mesh.positions = positions.into();
                    mesh.normals.clear();
                    mesh.custom_normals = None;
                }
                let slots = vec![GEOMETRY; object.material_slots.len().max(1)];
                let mut budget = usize::MAX;
                if let Some((cage, _)) = crate::blend_bridge::eval::adaptive_subdivision_cage(
                    file, &mut mesh, object, &slots, skin.map(|points| points.to_vec()), &mut budget, &nodes,
                )? {
                    cages.insert(object.old, cage);
                    continue;
                }
            }
        }
        if let Some(positions) = deform_positions(file, dir, object, frame, &skins, computed) {
            deform.insert(object.old, positions);
        }
    }
    let instances = collections.map_or_else(HashMap::new, |collections| collections.sample(&mut objects, &transforms));
    Ok(Frame { transforms, deform, cages, instances })
}

fn put_f32(out: &mut Vec<u8>, value: f32) {
    let bits = if value == 0. { 0 } else { value.to_bits() };
    out.extend_from_slice(&bits.to_le_bytes());
}

fn put_affine(out: &mut Vec<u8>, affine: &[f32; 12]) {
    for &value in affine {
        put_f32(out, value);
    }
}

pub(super) fn sample_offsets([open, close]: [f32; 2], steps: usize) -> Vec<f32> {
    let last = 1usize << steps.clamp(1, MOTION_EXPONENT);
    (0..=last)
        .map(|i| {
            if i == 0 {
                open
            } else if i == last {
                close
            } else {
                open + (close - open) * (i as f32 / last as f32)
            }
        })
        .collect()
}

/// The current, previous and next perspective lenses use the same frame
/// times as the camera's motion pass transforms.
fn camera_lenses(
    file: &Blend<'_>,
    camera: ba_blend::Value<'_>,
    frames: [f32; 3],
) -> Option<[f32; 3]> {
    if camera.int("type") != 0 || camera.ptr("adt") == 0 {
        return None;
    }
    let channel = ("lens".to_owned(), 0);
    let lenses = frames.map(|frame| {
        animation::eval_owner_channels(file, camera, frame)
            .and_then(|(action, drivers)| drivers.get(&channel).or_else(|| action.get(&channel)).copied())
            .unwrap_or_else(|| camera.float("lens"))
    });
    (lenses.iter().all(|v| v.is_finite() && *v > 0.) && (lenses[0] != lenses[1] || lenses[0] != lenses[2]))
        .then_some(lenses)
}

// Cycles otherwise derives off-center normals by averaging triangles.
// Blender recomputes angle-weighted normals from the original polygons.
// Without a moving corner stream Cycles also discards the static corner
// normals of a flat or split mesh and shades it as one smooth surface.
pub(in crate::blend_bridge) fn normals(
    file: &Blend<'_>,
    object: &Object,
    positions: &[&Vec<[f32; 3]>],
    center: usize,
    limit: usize,
) -> Option<(u32, Vec<f32>)> {
    let mut mesh = file.mesh(object.data).ok()?;
    let position_cache = object.modifiers.iter()
        .find(|m| m.show_render && !crate::blend_bridge::eval::skip_in_stack(&m.kind))
        .is_some_and(|m| matches!(m.kind.as_str(), "MESH_CACHE" | "MESH_SEQUENCE_CACHE"));
    if position_cache {
        if let Some(encoded) = crate::blend_bridge::eval::cache_geometry::authored_cache_normal_pairs(file, &mesh) {
            mesh.custom_normals = Some(encoded);
        }
    } else {
        mesh.custom_normals = None;
    }
    normals_for_mesh(mesh, positions, center, limit)
}

fn normals_for_mesh(
    mut mesh: Mesh,
    positions: &[&Vec<[f32; 3]>],
    center: usize,
    limit: usize,
) -> Option<(u32, Vec<f32>)> {
    if mesh.positions.len() != positions.first()?.len()
        || mesh
            .positions
            .len()
            .checked_mul(positions.len())?
            .checked_mul(12)?
            > limit
    {
        return None;
    }
    mesh.normals.clear();
    let offsets = mesh.face_offsets.clone();
    let corner_verts = mesh.corner_verts.clone();
    let mut lower = |points: &Vec<[f32; 3]>| {
        mesh.positions = points.clone().into();
        crate::blend_bridge::geometry::lower(&mesh, vec![GEOMETRY]).ok()
    };
    // The worker's static triangles come from the center sample.
    let reference = lower(positions.get(center)?)?;
    let corner = reference.corner_normals;
    let expected = if corner {
        reference.indices.len().checked_mul(3)?
    } else {
        positions[center].len()
    };
    if reference.normals.len() != expected
        || expected.checked_mul(positions.len())?.checked_mul(12)? > limit
    {
        return None;
    }
    // Lowering validated the polygon spans. For a corner stream, each
    // entry is a polygon's triangle count and whether one vertex appears
    // at several corners. A vertex is stamped with the polygon last seen.
    let vertices = if corner { positions[center].len() } else { 0 };
    let mut stamp = vec![0usize; vertices];
    let mut first = vec![[0f32; 3]; vertices];
    let mut faces: Vec<(usize, bool)> = Vec::new();
    if corner {
        for (index, pair) in offsets.windows(2).enumerate() {
            let face = corner_verts.get(pair[0] as usize..pair[1] as usize)?;
            let mut repeated = false;
            for &vertex in face {
                let slot = stamp.get_mut(usize::try_from(vertex).ok()?)?;
                repeated |= *slot == index + 1;
                *slot = index + 1;
            }
            faces.push((face.len().checked_sub(2)?, repeated));
        }
    }
    let mut generation = faces.len();
    let mut values = Vec::new();
    values
        .try_reserve_exact(expected.checked_mul(positions.len())?.checked_mul(3)?)
        .ok()?;
    for points in positions {
        let lowered = lower(points)?;
        if lowered.corner_normals != corner
            || lowered.normals.len() != expected
            || lowered.indices.len() != reference.indices.len()
        {
            return None;
        }
        if !corner || lowered.indices == reference.indices {
            values.extend(lowered.normals.into_iter().flatten());
            continue;
        }
        // A corner stream is indexed by triangle, and a deforming quad may
        // change its diagonal. A loop normal belongs to the polygon corner,
        // so look it up by vertex inside the same polygon's triangles.
        let mut start = 0;
        for &(count, repeated) in &faces {
            let end = start + count;
            if lowered.indices.get(start..end)? == reference.indices.get(start..end)? {
                let same = lowered.normals.get(3 * start..3 * end)?;
                values.extend(same.iter().flatten());
                start = end;
                continue;
            }
            // Two corners on one vertex cannot be told apart by vertex.
            if repeated {
                return None;
            }
            // The first corner that carries each vertex in this polygon.
            generation += 1;
            for t in start..end {
                for (k, &vertex) in lowered.indices[t].iter().enumerate() {
                    let slot = stamp.get_mut(vertex as usize)?;
                    if *slot != generation {
                        *slot = generation;
                        first[vertex as usize] = lowered.normals[3 * t + k];
                    }
                }
            }
            for tri in reference.indices.get(start..end)? {
                for &vertex in tri {
                    if *stamp.get(vertex as usize)? != generation {
                        return None;
                    }
                    values.extend(first[vertex as usize]);
                }
            }
            start = end;
        }
    }
    let corners = if corner {
        u32::try_from(expected).ok()?
    } else {
        0
    };
    Some((corners, values))
}
fn has_solo_render_modifier(object: &Object, kind: &str) -> bool {
    if object.ty != ObjectType::Mesh {
        return false;
    }
    let mut active = object
        .modifiers
        .iter()
        .filter(|m| m.show_render && !crate::blend_bridge::eval::skip_in_stack(&m.kind));
    active
        .next()
        .is_some_and(|m| m.kind == kind)
        && active.next().is_none()
}

fn is_solo_seq_cache(object: &Object) -> bool {
    has_solo_render_modifier(object, "MESH_SEQUENCE_CACHE")
}

struct PackedDeform {
    vertices: u32,
    positions: Vec<f32>,
    corners: u32,
    normals: Vec<f32>,
}

fn pack(steps: &[Vec<[f32; 3]>], corners: u32, shading: Vec<f32>) -> Result<PackedDeform> {
        let vertices = steps[0].len();
        let mut flat = Vec::new();
        flat.try_reserve_exact(
            steps
                .len()
                .checked_mul(vertices)
                .and_then(|n| n.checked_mul(3))
                .ok_or_else(|| anyhow::anyhow!("motion vertex count overflow"))?,
        )?;
        for pts in steps {
            for p in pts {
                flat.extend_from_slice(p);
            }
        }
        Ok(PackedDeform {
            vertices: u32::try_from(vertices)?,
            positions: flat,
            corners,
            normals: shading,
        })
}

fn seq_cache_deform(
    file: &Blend<'_>,
    dir: &Path,
    object: &Object,
    base_frame: f32,
    step_rel_frames: &[f32],
    center_idx: usize,
) -> Result<Option<PackedDeform>> {
    use crate::blend_bridge::eval::cache_geometry::{SeqCacheOutcome, stage_sequence_cache_for_object};
    let Some(center_out) =
        stage_sequence_cache_for_object(file, dir, object, f64::from(base_frame))
    else {
        return Ok(None);
    };
    match center_out {
        SeqCacheOutcome::FullMesh(staged) => {
            if staged.mesh.positions.is_empty() {
                return Ok(None);
            }
            let mut sampled: Option<Vec<Vec<[f32; 3]>>> = None;
            // Final evaluated velocity is consumed by the worker, even for a
            // zero-valued field. Only caches without it need frame sampling.
            if staged.motion_velocities().is_some() {
                return Ok(None);
            }
            if !staged.topology_varying {
                let mut steps = Vec::with_capacity(step_rel_frames.len());
                let mut all_same_topo = true;
                let mut differs = false;
                for (i, &rel) in step_rel_frames.iter().enumerate() {
                    if i == center_idx {
                        steps.push(staged.mesh.positions.to_vec());
                        continue;
                    }
                    match stage_sequence_cache_for_object(
                        file,
                        dir,
                        object,
                        f64::from(base_frame + rel),
                    ) {
                        Some(SeqCacheOutcome::FullMesh(other))
                            if other.mesh.positions.len() == staged.mesh.positions.len()
                                && other.mesh.face_offsets == staged.mesh.face_offsets
                                && other.mesh.corner_verts == staged.mesh.corner_verts
                                && other.mesh.positions.iter().flatten().all(|&c| finite(c)) =>
                        {
                            differs |= other.mesh.positions != staged.mesh.positions;
                            steps.push(other.mesh.positions.into_vec());
                        }
                        _ => {
                            all_same_topo = false;
                            break;
                        }
                    }
                }
                if all_same_topo && differs {
                    sampled = Some(steps);
                }
            }
            let Some(steps) = sampled else {
                return Ok(None);
            };
            let refs: Vec<&Vec<[f32; 3]>> = steps.iter().collect();
            let (corners, shading) = normals_for_mesh(
                staged.mesh,
                &refs,
                center_idx,
                usize::MAX,
            )
            .unwrap_or_default();
            Ok(Some(pack(&steps, corners, shading)?))
        }
        SeqCacheOutcome::Positions(center_pts) => {
            if center_pts.is_empty() {
                return Ok(None);
            }
            let mut steps = Vec::with_capacity(step_rel_frames.len());
            let mut differs = false;
            for (i, &rel) in step_rel_frames.iter().enumerate() {
                if i == center_idx {
                    steps.push(center_pts.clone());
                    continue;
                }
                match stage_sequence_cache_for_object(
                    file,
                    dir,
                    object,
                    f64::from(base_frame + rel),
                ) {
                    Some(SeqCacheOutcome::Positions(pts))
                        if pts.len() == center_pts.len()
                            && pts.iter().flatten().all(|&c| finite(c)) =>
                    {
                        differs |= pts != center_pts;
                        steps.push(pts);
                    }
                    _ => return Ok(None),
                }
            }
            if !differs {
                return Ok(None);
            }
            let refs: Vec<&Vec<[f32; 3]>> = steps.iter().collect();
            let (corners, shading) =
                normals(file, object, &refs, center_idx, usize::MAX).unwrap_or_default();
            Ok(Some(pack(&steps, corners, shading)?))
        }
        SeqCacheOutcome::Warn(_) | SeqCacheOutcome::Disabled => Ok(None),
    }
}

fn stage_instance_transforms(scene: &mut Scene, frames: &[Frame], times: &[f32], zero: usize) -> Result<()> {
    let (last, post) = frames.iter().enumerate().next_back().unwrap();
    let mut timing = None;
    for (&id, &center) in &frames[zero].instances {
        let Some(entity) = scene.entities.get_mut(&id) else { continue; };
        let Some(&previous) = frames[0].instances.get(&id) else { continue; };
        let Some(&next) = post.instances.get(&id) else { continue; };
        if entity.transform != center || entity.motion != ba_scene_graph::NULL
            || previous == center && next == center
            || !previous.iter().chain(&next).all(|v| v.is_finite())
            || !certifies(&previous, &center) || !certifies(&center, &next)
        {
            continue;
        }
        let timing = match timing {
            Some(timing) => timing,
            None => {
                let mut bytes = Vec::with_capacity(12);
                for time in [times[0], times[zero], times[last]] {
                    put_f32(&mut bytes, time);
                }
                let stream = scene.resources.raw(5, bytes)?;
                timing = Some(stream);
                stream
            }
        };
        let mut matrices = Vec::with_capacity(144);
        for sample in [previous, center, next] {
            put_affine(&mut matrices, &sample);
        }
        let values = scene.resources.raw(10, matrices)?;
        entity.motion = scene.resources.motion(&Motion {
            n: 3, mode: 1, open: times[0], close: times[last], times: timing, values,
        })?;
    }
    Ok(())
}

pub(super) fn import(
    file: &Blend<'_>,
    scene: &mut Scene,
    dir: &Path,
    caches: Option<&HashMap<u64, crate::blend_bridge::eval::cache_geometry::StagedCache>>,
    vector_namespace: Option<Id>,
) -> Result<()> {
    let [open, close] = scene.render.shutter;
    if !(open.is_finite() && close.is_finite())
        || open == close
        || !(open <= 0. && close >= 0.)
        || scene.assets.0.values().any(|data| data.starts_with(MAGIC))
    {
        return Ok(());
    }
    if !file.ids("AC").any(|value| value.ty() == "bAction")
        && !file.ids("CA").any(|camera| camera.ptr("adt") != 0)
        && !frame_data::has_bindings(file)
        && !file.objects().any(|o| has_solo_render_modifier(&o, "MESH_CACHE")
            || (is_solo_seq_cache(&o) && caches.and_then(|caches| caches.get(&o.old))
                .and_then(|cache| cache.motion_velocities()).is_none()))
    {
        return Ok(());
    }
    let [fps_num, fps_den] = scene.fps;
    if fps_num == 0 || fps_den == 0 {
        return Ok(());
    }
    let source = file
        .ids("GLOB")
        .next()
        .and_then(|value| value.follow("curscene"))
        .filter(|value| value.ty() == "Scene")
        .or_else(|| file.ids("SC").next());
    let membership = source.and_then(members);
    let subframe = source.map_or(0., |value| value.float("r.subframe"));
    let base_frame = scene.frame as f32 + subframe;
    let options: HashMap<_, _> = file
        .ids("OB")
        .filter_map(|o| {
            let group = super::light_settings::properties(o, "cycles")?;
            let get = |name| super::light_settings::number(Some(group), name);
            let steps = get("motion_steps").unwrap_or(1.) as usize;
            Some((
                o.old(),
                (
                    get("use_motion_blur") != Some(0.),
                    get("use_deform_motion") != Some(0.),
                    steps.clamp(1, MOTION_EXPONENT),
                ),
            ))
        })
        .collect();
    let steps = options
        .values()
        .filter(|v| v.0)
        .map(|v| v.2)
        .max()
        .unwrap_or(1);
    let relative = sample_offsets([open, close], steps);
    let seconds_per_frame = fps_den as f32 / fps_num as f32;
    let times: Vec<f32> = relative
        .iter()
        .map(|value| value * seconds_per_frame)
        .collect();
    if !times.iter().all(|&value| finite(value))
        || times.windows(2).any(|pair| pair[0] >= pair[1])
        || !times.contains(&0.)
    {
        return Ok(());
    }
    let zero = times
        .iter()
        .position(|&value| value == 0.)
        .unwrap_or_default();
    let objects: Vec<Object> = file.objects().collect();
    let collections = vector_namespace.and_then(|namespace| {
        let roots: HashSet<_> = objects.iter().filter(|o| {
            o.is_collection_instance() && !o.hide_render
                && scene.entities.contains_key(&key(namespace, b"OB", o.old))
        }).map(|o| o.old).collect();
        (!roots.is_empty()).then(|| CollectionMotion { sources: file.open_linked_files(dir), namespace, roots })
    });
    let mut names = HashMap::<&str, usize>::new();
    for object in &objects {
        *names.entry(object.name.as_str()).or_default() += 1;
    }
    let cameras: HashSet<u64> = file.cameras().map(|camera| camera.old).collect();
    let moments: Vec<f32> = relative.iter().map(|value| base_frame + value).collect();
    let lens_frames = [base_frame, moments[0], moments[moments.len() - 1]];
    let computed = frame_data::sample(file, &moments)?;
    let last = times.len() - 1;
    let frames: Vec<Frame> = (moments.into_iter().zip(computed))
        .enumerate()
        .map(|(step, (at, computed))| {
            let collection_motion = if step == 0 || step == zero || step == last {
                collections.as_ref()
            } else {
                None
            };
            sample_frame(file, dir, membership.as_ref(), at, &objects, &computed, collection_motion)
        })
        .collect::<Result<_>>()?;
    if collections.is_some() {
        // A Vector pass uses the neighboring frames, independently of how
        // many shutter samples individual objects use for beauty blur.
        stage_instance_transforms(scene, &frames, &times, zero)?;
    }
    let samples = times.len() as u32;
    let mut records = Vec::new();
    for object in &objects {
        if object.name.is_empty()
            || names.get(object.name.as_str()) != Some(&1)
            || membership
                .as_ref()
                .is_some_and(|set| !set.contains(&object.old))
        {
            continue;
        }
        let (enabled, deform_enabled, object_steps) =
            options.get(&object.old).copied().unwrap_or((true, true, 1));
        if !enabled {
            continue;
        }
        let supported = match object.ty {
            ObjectType::Mesh
            | ObjectType::Curve
            | ObjectType::Surface
            | ObjectType::Font
            | ObjectType::Metaball
            | ObjectType::Curves
            | ObjectType::PointCloud => true,
            ObjectType::Camera => cameras.contains(&object.data),
            _ => false,
        };
        if !supported {
            continue;
        }
        let Some(&center) = frames[zero].transforms.get(&object.old) else {
            continue;
        };
        let stride = 1usize << (steps - object_steps);
        let samples = frames.iter().step_by(stride);
        let mut affines = Vec::with_capacity(samples.len());
        let mut valid = true;
        for frame in samples.clone() {
            let Some(&affine) = frame.transforms.get(&object.old) else {
                valid = false;
                break;
            };
            if !affine.iter().all(|&value| finite(value)) {
                valid = false;
                break;
            }
            affines.push(affine);
        }
        if !valid {
            continue;
        }
        let moving = affines.iter().any(|affine| affine != &center);
        let transform = if moving {
            let certified = affines.windows(2).all(|pair| certifies(&pair[0], &pair[1]));
            if certified
                && affines
                    .iter()
                    .all(|affine| determinant(affine, affine, affine) != 0.)
            {
                Some(affines)
            } else {
                None
            }
        } else {
            None
        };
        let mut deform = None;
        let mut shading = Vec::new();
        let mut corners = 0;
        let mut subdivision_cage = false;
        if deform_enabled && let Some(center_cage) = frames[zero].cages.get(&object.old) {
            // A mismatched step uses the center cage, not a regular mesh sample.
            let cages = samples.clone().map(|frame| {
                frame.cages.get(&object.old).filter(|cage| {
                    cage.positions.len() == center_cage.positions.len()
                        && cage.positions.iter().flatten().all(|&value| finite(value))
                }).unwrap_or(center_cage)
            }).collect::<Vec<_>>();
            if cages.iter().any(|cage| cage.positions != center_cage.positions) {
                let values = cages.len().checked_mul(center_cage.positions.len())
                    .and_then(|n| n.checked_mul(3))
                    .ok_or_else(|| anyhow::anyhow!("motion vertex count overflow"))?;
                let mut flat = Vec::new();
                flat.try_reserve_exact(values)?;
                shading.try_reserve_exact(values)?;
                for cage in cages {
                    flat.extend(cage.positions.iter().flatten().copied());
                    if cage.normals.len() == cage.positions.len() {
                        shading.extend(cage.normals.iter().flatten().copied());
                    } else {
                        shading.extend(ba_blend::mesh::vertex_normals(
                            &cage.positions, &cage.corner_verts, &cage.face_offsets,
                            cage.custom_normals.as_ref(),
                        )?.into_iter().flatten());
                    }
                }
                deform = Some((u32::try_from(center_cage.positions.len())?, flat));
                subdivision_cage = true;
            }
        } else if deform_enabled
            && let Some(center_positions) = frames[zero].deform.get(&object.old)
            && !center_positions.is_empty()
        {
            let mut samples_positions = Vec::with_capacity(samples.len());
            let mut differs = false;
            let mut all_valid = true;
            for frame in samples.clone() {
                let Some(positions) = frame.deform.get(&object.old) else {
                    all_valid = false;
                    break;
                };
                if positions.len() != center_positions.len()
                    || positions.iter().flatten().any(|&value| !finite(value))
                {
                    all_valid = false;
                    break;
                }
                differs |= positions != center_positions;
                samples_positions.push(positions);
            }
            if all_valid && differs {
                let vertices = center_positions.len();
                let mut flat = Vec::new();
                flat.try_reserve_exact(
                    samples
                        .len()
                        .checked_mul(vertices)
                        .and_then(|n| n.checked_mul(3))
                        .ok_or_else(|| anyhow::anyhow!("motion vertex count overflow"))?,
                )?;
                (corners, shading) =
                    normals(file, object, &samples_positions, zero / stride, usize::MAX)
                        .unwrap_or_default();
                for positions in samples_positions {
                    for point in positions {
                        flat.extend_from_slice(point);
                    }
                }
                deform = Some((u32::try_from(vertices)?, flat));
            }
        } else if deform_enabled && is_solo_seq_cache(object)
            && caches.and_then(|caches| caches.get(&object.old))
                .and_then(|cache| cache.motion_velocities()).is_none()
        {
            let step_rel: Vec<f32> = relative.iter().copied().step_by(stride).collect();
            if let Some(packed) = seq_cache_deform(
                file,
                dir,
                object,
                base_frame,
                &step_rel,
                zero / stride,
            )? {
                deform = Some((packed.vertices, packed.positions));
                corners = packed.corners;
                shading = packed.normals;
            }
        }
        let lens = if object.ty == ObjectType::Camera {
            file.get(object.data).and_then(|data| camera_lenses(file, data, lens_frames))
        } else {
            None
        };
        if transform.is_none() && deform.is_none() && lens.is_none() {
            continue;
        }
        records.push(Record {
            name: object.name.clone(),
            normals: shading,
            subdivision_cage,
            corners,
            stride: stride as u8,
            center,
            transform,
            deform,
            lens,
        });
    }
    if records.is_empty() {
        return Ok(());
    }
    let mut payload = Vec::new();
    payload.extend_from_slice(MAGIC);
    payload.extend_from_slice(&scene.frame.to_le_bytes());
    put_f32(&mut payload, subframe);
    payload.extend_from_slice(&samples.to_le_bytes());
    for &time in &times {
        put_f32(&mut payload, time);
    }
    payload.extend_from_slice(&u32::try_from(records.len())?.to_le_bytes());
    for record in records {
        payload.extend_from_slice(&u32::try_from(record.name.len())?.to_le_bytes());
        payload.extend_from_slice(record.name.as_bytes());
        let flags = u8::from(record.transform.is_some()) | (u8::from(record.deform.is_some()) << 1);
        payload.push(
            flags
                | (u8::from(!record.normals.is_empty()) << 2)
                | (u8::from(record.corners != 0) << 3)
                | (u8::from(record.subdivision_cage) << 4)
                | (u8::from(record.lens.is_some()) << 5),
        );
        payload.push(record.stride);
        put_affine(&mut payload, &record.center);
        if let Some(affines) = record.transform {
            for affine in affines {
                put_affine(&mut payload, &affine);
            }
        }
        if let Some((vertices, positions)) = record.deform {
            payload.extend_from_slice(&vertices.to_le_bytes());
            for value in positions {
                put_f32(&mut payload, value);
            }
            if record.corners != 0 {
                payload.extend_from_slice(&record.corners.to_le_bytes());
            }
            for value in record.normals {
                put_f32(&mut payload, value);
            }
        }
        if let Some(lenses) = record.lens {
            for lens in lenses {
                put_f32(&mut payload, lens);
            }
        }
    }
    let hash = wire::slab_hash(13, 1, 1, payload.len() as u64, &payload);
    let id: Id = hash[..16].try_into().unwrap();
    scene.assets.0.insert(id, payload);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{Kind, NativeEngine};
    use serde_json::json;

    #[test]
    fn animated_camera_lens_samples_both_neighboring_frames() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let camera = engine.create(Kind::Camera, "Animated lens")?;
        for (frame, focal_length) in [(1., 28.), (2., 35.), (3., 45.)] {
            engine.set_json(camera, "lens", json!(focal_length))?;
            engine.keyframe_insert(camera, "lens", -1, Some(frame))?;
        }
        let camera_object = engine.create_object("Animated camera", Some(camera))?;
        engine.scene_set_frame(2)?;
        let mut scene = Scene::default();
        scene.frame = 2;
        scene.render.shutter = [-1., 1.];
        let file = engine.document();
        assert_eq!(file.object(camera_object.old()).unwrap().name, "Animated camera");
        import(file, &mut scene, Path::new("."), None, None)?;
        let asset = scene.assets.0.values().find(|asset| asset.starts_with(MAGIC)).unwrap();
        assert_eq!(&asset[asset.len() - 12..], [35f32, 28., 45.].map(f32::to_le_bytes).concat().as_slice());
        Ok(())
    }

    #[test]
    fn collection_occurrence_motion_includes_empty_and_member_transforms() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let main = engine.active_collection()?;
        let collection = engine.create(Kind::Collection, "Prototype collection")?;
        let mesh = engine.create(Kind::Mesh, "Prototype mesh")?;
        let member = engine.create_object("Prototype", Some(mesh))?;
        engine.link_object(collection, member)?;
        engine.unlink_object(main, member)?;
        let root = engine.create_object("Instances", None)?;
        engine.set_json(root, "instance_type", json!("COLLECTION"))?;
        engine.set_ptr(root, "instance_collection", Some(collection))?;
        for (frame, offset) in [(1., -1.), (2., 0.), (3., 1.)] {
            engine.set_vec(root, "location", &[offset, 0., 0.])?;
            engine.keyframe_insert(root, "location", -1, Some(frame))?;
            engine.set_vec(member, "location", &[0., offset * 2., 0.])?;
            engine.keyframe_insert(member, "location", -1, Some(frame))?;
        }
        engine.scene_set_frame(2)?;
        let namespace = [7; 16];
        let root_id = key(namespace, b"OB", root.old());
        let instance_id = key(key(root_id, b"instance", collection.old()), b"instance", member.old());
        let mut scene = Scene::default();
        scene.frame = 2;
        scene.entities.insert(root_id, Entity::new(root_id));
        scene.entities.insert(instance_id, Entity::new(instance_id));
        super::super::stage_vector_motion(engine.document(), &mut scene, Path::new("."), namespace)?;
        // The record holds n, mode, open and close, then the times and values hashes.
        let motion = scene.resources.bytes(scene.entities[&instance_id].motion).unwrap();
        let samples = scene.resources.bytes(motion[48..80].try_into().unwrap()).unwrap();
        let channel = |step: usize, axis: usize| {
            let offset = step * 48 + (axis * 4 + 3) * 4;
            f32::from_le_bytes(samples[offset..offset + 4].try_into().unwrap())
        };
        assert_eq!([channel(0, 0), channel(1, 0), channel(2, 0)], [-1., 0., 1.]);
        assert_eq!([channel(0, 1), channel(1, 1), channel(2, 1)], [-2., 0., 2.]);
        Ok(())
    }
}

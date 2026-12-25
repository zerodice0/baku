//! Blender's FBX action and NLA-strip takes, sampled without changing the scene.
use super::*;
use ba_core::dom::Handle;
use crate::native_assets_ops::deform::Deformations;
use ba_protocol::CommandError;
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq)]
enum NodeTarget {
    Object(Target),
    Empty(usize),
    Rig(usize),
    Bone(usize, usize),
}

#[derive(Clone, Debug, PartialEq)]
struct Track {
    target: NodeTarget,
    poses: Vec<[Vec3; 3]>,
}

#[derive(Clone, Debug, PartialEq)]
pub(in super::super) struct Take {
    name: String,
    duration: f64,
    tracks: Vec<Track>,
    cameras: Vec<Vec<[f64; 2]>>,
    morphs: Vec<Vec<f32>>,
}

#[derive(Clone, Copy)]
struct Source {
    handle: Handle,
    target: NodeTarget,
    entity: ba_scene_graph::Id,
    parent: Option<ba_scene_graph::Id>,
    rig_parent: Option<(Handle, RigParent)>,
}

struct Strip {
    handle: Handle,
    span: [f64; 2],
    name: String,
    enabled: bool,
}

struct Owner {
    index: usize,
    adt: Handle,
    active: Option<(Handle, i32)>,
    strips: Vec<Strip>,
    tweak: bool,
}

fn action_slot(engine: &NativeEngine, owner: Handle, action: &ba_blend::rig::Action) -> Option<i32> {
    let resolves = |curve: &ba_blend::rig::FCurve| {
        if curve.array_index > 0 {
            engine.operator_path_get(owner, &format!("{}[{}]", curve.path(), curve.array_index)).is_ok()
        } else {
            engine.operator_path_get(owner, curve.path()).is_ok()
        }
    };
    action.channelbags().find(|bag| !bag.fcurves.is_empty() && bag.fcurves.iter().all(resolves))
        .map(|bag| bag.slot_handle)
        .or_else(|| (!action.fcurves.is_empty() && action.fcurves.iter().all(resolves)).then_some(0))
}

fn span(engine: &NativeEngine, handle: Handle, action: &ba_blend::rig::Action) -> Option<[f64; 2]> {
    if engine.get_json(handle, "use_frame_range").is_ok_and(|v| v == true) {
        return Some([action.frame_start.into(), action.frame_end.into()]);
    }
    let mut frames = action.all_fcurves().flat_map(|curve| curve.keys().iter().map(|key| f64::from(key.frame)));
    let first = frames.next()?;
    Some(frames.fold([first; 2], |[lo, hi], frame| [lo.min(frame), hi.max(frame)]))
}

fn transform_err(error: String) -> ShimError {
    ShimError::value(error)
}

fn sample(
    engine: &mut NativeEngine,
    model: &Model,
    sources: &[Source],
    cameras: &[ba_scene_graph::Id],
    shapes: &[Option<(&ba_blend::shape::ShapeKeys, &[usize])>],
    warnings: &mut Vec<String>,
    only: Option<usize>,
    name: String,
    [start, end]: [f64; 2],
) -> Result<Take, CommandError> {
    if !start.is_finite() || !end.is_finite() || start > end || start < -1_048_574. || end > 1_048_574. {
        return Err(ShimError::range("invalid FBX take range").command_error());
    }
    let count = (end - start).floor() as usize + 1;
    let mut take = Take {
        name, duration: end - start, tracks: Vec::new(),
        cameras: (0..cameras.len()).map(|_| Vec::with_capacity(count)).collect(),
        morphs: model.meshes.iter().flat_map(|mesh| mesh.morphs.iter().map(|_| Vec::new())).collect(),
    };
    let tracks = sources.iter().enumerate().filter(|(i, _)| only.is_none_or(|only| *i == only));
    let mut first_track = Vec::new();
    for (i, source) in tracks {
        first_track.push((i, take.tracks.len()));
        take.tracks.push(Track { target: source.target, poses: Vec::new() });
        if let NodeTarget::Rig(rig) = source.target {
            take.tracks.extend((0..model.rigs[rig].joints.len()).map(|joint| Track {
                target: NodeTarget::Bone(rig, joint), poses: Vec::new(),
            }));
        }
    }
    for offset in 0..count {
        let frame = start + offset as f64;
        let whole = frame.floor();
        engine.frame_set_subframe(whole as i32, (frame - whole) as f32)?;
        let snapshot = engine.snapshot();
        for (&id, values) in cameras.iter().zip(&mut take.cameras) {
            let camera = snapshot.camera(id).ok_or_else(|| ShimError::missing("FBX animated camera"))?;
            values.push([camera.lens_mm.into(), f64::from(camera.focus_m) * 100_000.]);
        }
        let mut morphs = take.morphs.iter_mut();
        for (mesh, shape) in model.meshes.iter().zip(shapes) {
            let output = morphs.by_ref().take(mesh.morphs.len());
            if let Some((keys, indices)) = shape {
                let values = engine.evaluated_shape_weights(keys, warnings)?;
                for (track, &index) in output.zip(*indices) {
                    track.push(values[index]);
                }
            }
        }
        for &(index, track) in &first_track {
            let source = sources[index];
            if let NodeTarget::Rig(rig) = source.target {
                let pose = engine.evaluated_bone_matrices(source.handle)?;
                let root = rig_pose(y_up(pose.world)).map_err(transform_err)?;
                take.tracks[track].poses.push(object_pose(root, false));
                let bones: HashMap<_, _> = pose.bones.iter().map(|b| (b.name.as_str(), b.matrix)).collect();
                let rest = &model.rigs[rig].joints;
                let bone_matrix = |joint: usize| {
                    bones.get(rest[joint].name.as_str()).copied().unwrap_or(Mat4::IDENTITY)
                };
                for (joint, info) in rest.iter().enumerate() {
                    let parent = info.parent.map_or(Mat4::IDENTITY, bone_matrix);
                    let trs = rig_pose(joint_local(parent, bone_matrix(joint))).map_err(transform_err)?;
                    take.tracks[track + joint + 1].poses.push(object_pose(trs, true));
                }
                continue;
            }
            let entity = snapshot.entity(source.entity).ok_or_else(|| ShimError::missing("FBX animated object"))?;
            let parent = if let Some((armature, binding)) = source.rig_parent {
                let pose = engine.evaluated_bone_matrices(armature)?;
                let transform = binding.joint.map_or(pose.world, |joint| pose.world * pose.bones[joint].matrix);
                Some(transform)
            } else {
                source.parent.and_then(|parent| snapshot.entity(parent)).map(|parent| matrix(&parent.transform))
            };
            let world = matrix(&entity.transform);
            let local = parent.map_or(world, |parent| {
                let correction = source.rig_parent.map_or(Mat4::IDENTITY, |(_, binding)| binding.correction);
                (correction.as_dmat4() * joint_local(parent, world)).as_mat4()
            });
            let transform = match source.target {
                NodeTarget::Object(target) => object_transform(model, target, &rows(local)),
                _ if parent.is_some() => local.as_dmat4(),
                _ => y_up(local),
            };
            let local = pose(transform).ok_or_else(|| ShimError::value("invalid FBX animated object transform"))?;
            take.tracks[track].poses.push(object_pose(local, parent.is_some()));
        }
    }
    Ok(take)
}

pub(in super::super) fn collect(
    engine: &mut NativeEngine,
    model: &mut Model,
    mesh_names: &[String],
    wanted: Option<&HashSet<String>>,
    deform: &Deformations,
    warnings: &mut Vec<String>,
    all_actions: bool,
    nla_strips: bool,
) -> Result<(), CommandError> {
    let items = mesh_names.iter().enumerate().filter(|&(i, _)| model.meshes[i].rig.is_none())
        .map(|(i, name)| (name, NodeTarget::Object(Target::Mesh(i))))
        .chain(model.cameras.iter().enumerate().map(|(i, c)| (&c.name, NodeTarget::Object(Target::Camera(i)))))
        .chain(model.lights.iter().enumerate().map(|(i, l)| (&l.name, NodeTarget::Object(Target::Light(i)))))
        .chain(model.import_parents.iter().enumerate().map(|(i, n)| (&n.name, NodeTarget::Empty(i))))
        .chain(model.rigs.iter().enumerate().map(|(i, r)| (&r.name, NodeTarget::Rig(i))));
    let mut sources = Vec::new();
    for (name, target) in items {
        let Some(entity) = engine.object_entity_id(name) else { continue };
        let parent = match target {
            NodeTarget::Object(target) => model.fbx_parents.get(&target).copied(),
            NodeTarget::Empty(index) => model.import_parents[index].parent,
            _ => None,
        }.and_then(|index| engine.object_entity_id(&model.import_parents[index].name));
        let rig_parent = match target {
            NodeTarget::Object(target) => model.fbx_rig_parents.get(&target).copied(),
            _ => None,
        }.map(|binding| {
            engine.find(Kind::Object, &model.rigs[binding.rig].name).map(|handle| (handle, binding))
        }).transpose()?;
        sources.push(Source { handle: engine.find(Kind::Object, name)?, target, entity, parent, rig_parent });
    }
    let cameras = model.cameras.iter().map(|camera| {
        engine.object_entity_id(&camera.name).ok_or_else(|| ShimError::missing("FBX camera object"))
    }).collect::<Result<Vec<_>, _>>()?;
    let shapes: Vec<_> = mesh_names.iter().map(|name| {
        let mesh = deform.meshes.get(&engine.object_entity_id(name)?)?;
        mesh.shape_animation().filter(|(keys, _)| keys.relative)
    }).collect();
    let actions: Vec<_> = if all_actions {
        engine.items(Kind::Action).into_iter().filter_map(|handle| {
            Some((handle, ba_blend::rig::action(engine.value(handle).ok()?)?))
        }).collect()
    } else { Vec::new() };
    let mut owners = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        if wanted.is_some_and(|wanted| {
            !matches!(source.target, NodeTarget::Rig(_))
                && engine.value(source.handle).is_ok_and(|v| !wanted.contains(v.id_name()))
        }) {
            continue;
        }
        let Some(adt) = engine.ptr(source.handle, "adt")? else { continue };
        let active = engine.bound_action(source.handle)?;
        let tweak = engine.get_json(adt, "use_tweak_mode").is_ok_and(|v| v == true);
        let mut strips = Vec::new();
        if nla_strips {
            for track in engine.collection_items(adt, "nla_tracks")? {
                if engine.get_json(track, "mute")? == true { continue; }
                for handle in engine.collection_items(track, "strips")? {
                    let number = |name| -> Result<f64, ShimError> {
                        engine.get_json(handle, name)?.as_f64().ok_or_else(|| ShimError::missing(name))
                    };
                    strips.push(Strip { handle,
                        name: engine.value(handle)?.string("name").to_owned(),
                        span: [number("frame_start")?, number("frame_end")?],
                        enabled: engine.get_json(handle, "mute")? != true,
                    });
                }
            }
        }
        owners.push(Owner { index, adt, active, strips, tweak });
    }
    let original = engine.checkpoint();
    let sampled = (|| {
        let mut takes = Vec::new();
        for strip in owners.iter().flat_map(|owner| &owner.strips).filter(|strip| strip.enabled) {
            for owner in &owners {
                if owner.tweak {
                    engine.set_json(owner.adt, "use_tweak_mode", json!(false))?;
                }
                engine.bind_action(sources[owner.index].handle, None)?;
                for candidate in &owner.strips {
                    engine.set_json(candidate.handle, "mute", json!(candidate.handle != strip.handle))?;
                }
            }
            takes.push(sample(engine, model, &sources, &cameras, &shapes, warnings, None, strip.name.clone(), strip.span)?);
            engine.restore(&original)?;
        }
        for owner in &owners {
            if owner.tweak { continue; }
            let source = sources[owner.index].handle;
            let name = engine.value(source)?.id_name().to_owned();
            for (handle, action) in &actions {
                let slot = match owner.active {
                    Some((active, slot)) if active == *handle => Some(slot),
                    _ => action_slot(engine, source, action),
                };
                let Some((slot, span)) = slot.zip(span(engine, *handle, action)) else { continue };
                engine.bind_action(source, Some((*handle, slot)))?;
                takes.push(sample(engine, model, &sources, &cameras, &shapes, warnings, Some(owner.index), format!("{name}|{}", action.name), span)?);
                engine.restore(&original)?;
            }
        }
        Ok::<_, CommandError>(takes)
    })();
    engine.restore(&original)?;
    model.fbx_takes = sampled?;
    Ok(())
}

pub(super) fn write(
    fbx: &mut Scene,
    takes: &[Take],
    nodes: &HashMap<Target, Node>,
    empties: &[Node],
    rigs: &[RigNodes],
    cameras: &[ufbx_write::Camera],
    morphs: &[(BlendChannel, &Morph)],
    fps: f64,
    force_startend: bool,
) -> Result<(), String> {
    for (index, take) in takes.iter().enumerate() {
        let mut timeline = Timeline { name: &take.name, layer_name: &take.name, fps, begin: 0., end: take.duration, stack: None };
        for track in &take.tracks {
            let node = match track.target {
                NodeTarget::Object(target) => {
                    let Some(&node) = nodes.get(&target) else { continue; };
                    node
                }
                NodeTarget::Empty(index) => empties[index],
                NodeTarget::Rig(index) => rigs[index].armature,
                NodeTarget::Bone(rig, joint) => rigs[rig].joints[joint].node,
            };
            // Blender's per-action/strip bake forces the start and end keys,
            // including channels that stay constant throughout the take.
            let current = if force_startend || matches!(track.target, NodeTarget::Bone(..)) {
                None
            } else {
                track.poses.first().copied()
            };
            write_node_motion(fbx, &mut timeline, node, 0, &track.poses, current)?;
        }
        let mut scalar = |fbx: &mut Scene, id, property, values: &[f64], default| -> Result<(), String> {
            if values.is_empty() || (!force_startend && values.iter().all(|&value| value == default)) {
                return Ok(());
            }
            let layer = timeline.layer(fbx, 0, values.len());
            let prop = fbx.animate_prop(id, property, layer)?;
            for (frame, &value) in values.iter().enumerate() {
                fbx.anim_add_keyframe_real(prop, timeline.ticks(frame as f64), value, KEYFRAME_LINEAR);
            }
            fbx.anim_finish_keyframes(prop);
            Ok(())
        };
        let mut values = Vec::new();
        for (&camera, samples) in cameras.iter().zip(&take.cameras) {
            for (channel, property) in ["FocalLength", "FocusDistance"].into_iter().enumerate() {
                values.clear();
                values.extend(samples.iter().map(|v| v[channel]));
                scalar(fbx, camera.0, property, &values, values.first().copied().unwrap_or_default())?;
            }
        }
        for (&(channel, morph), samples) in morphs.iter().zip(&take.morphs) {
            values.clear();
            values.extend(samples.iter().map(|&v| f64::from(v) * 100.));
            scalar(fbx, channel.0, "DeformPercent", &values, f64::from(morph.weight) * 100.)?;
        }
        if let Some((stack, _)) = timeline.stack {
            fbx.anim_stack_set_time_range(stack, 0, timeline.ticks(take.duration));
            if index == 0 { fbx.set_active_anim_stack(stack); }
        }
    }
    Ok(())
}

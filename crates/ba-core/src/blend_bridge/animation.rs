//! Sample action slots at the saved frame before constraint targets, camera
//! focus and instance transforms are resolved. Keep the SDNA sidecar authored.
#[path = "layer_geometry.rs"]
pub(in crate::blend_bridge) mod layer_geometry;
use ba_anim::{action, armature::Transform, binding, fmodifier};
use ba_blend::{Blend, Value, scene::Object};
use ba_scene_graph::{self as graph, Entity, Id, Scene};
use glam::{Mat4, Quat, Vec3};
use std::{collections::HashMap, path::Path};

#[derive(Default)]
pub(super) struct ConstraintControls {
    pub influence: Option<f32>,
    pub eval_time: Option<f32>,
}

pub(super) type Influences = HashMap<u64, HashMap<String, ConstraintControls>>;

enum ConstraintChannel {
    Influence,
    EvalTime,
}

fn constraint_channel(path: &str) -> Option<(String, ConstraintChannel)> {
    let mut input = path.strip_prefix("constraints[\"")?;
    let mut name = String::new();
    loop {
        let mut chars = input.char_indices();
        let (at, ch) = chars.next()?;
        match ch {
            '\\' => {
                let (_, escaped) = chars.next()?;
                name.push(escaped);
                input = &input[at + 1 + escaped.len_utf8()..];
            }
            '"' => {
                let after = input[at + 1..].strip_prefix("].")?;
                let channel = match after {
                    "influence" => ConstraintChannel::Influence,
                    "eval_time" => ConstraintChannel::EvalTime,
                    _ => return None,
                };
                return Some((name, channel));
            }
            _ => {
                name.push(ch);
                input = &input[at + ch.len_utf8()..];
            }
        }
    }
}

pub(super) fn local_matrix(
    raw: Value<'_>,
    o: &Object,
    values: Option<&action::Values>,
) -> Option<(Mat4, bool)> {
    let [w, x, y, z] = o.quat;
    let mut t = Transform {
        location: o.loc.into(),
        rotation_mode: o.rotmode,
        rotation_euler: o.rot.into(),
        rotation_quaternion: Quat::from_xyzw(x, y, z, w),
        axis: raw.floats::<3>("rotAxis").into(),
        angle: raw.float("rotAngle"),
        scale: o.scale.into(),
    };
    let [w, x, y, z] = raw.floats("dquat");
    let mut delta = Transform {
        location: raw.floats::<3>("dloc").into(),
        scale: if raw.field("dscale").is_some() {raw.floats::<3>("dscale").into()}else{Vec3::ONE},
        rotation_mode: t.rotation_mode,
        rotation_euler: raw.floats::<3>("drot").into(),
        rotation_quaternion: Quat::from_xyzw(x, y, z, w),
        axis: raw.floats::<3>("drotAxis").into(),
        angle: raw.float("drotAngle"),
    };
    let mut changed = false;
    if let Some(values) = values {
        for ((name, index), &v) in values {
            if let Some(name)=name.strip_prefix("delta_") {
                changed |= binding::apply_transform(&mut delta,name,*index,v).ok()?;
            } else {
                changed |= binding::apply_transform(&mut t,name,*index,v).ok()?;
            }
        }
    }
    t.location += delta.location;
    t.scale *= delta.scale;
    delta.location=Vec3::ZERO;
    delta.scale=Vec3::ONE;
    let m = t.matrix().ok()?;
    let local = Mat4 {
        w_axis: m.w_axis,
        ..delta.matrix().ok()? * m
    };
    let inv = raw.floats("parentinv");
    let out = if o.parent.is_some() && inv != [0.; 16] {
        Mat4::from_cols_array(&inv) * local
    } else {
        local
    };
    Some((out, changed))
}

/// A sampled object-local transform, including the parent inverse if present.
pub fn vse_audio_local_matrix(raw: Value<'_>, values: Option<&action::Values>) -> Option<Mat4> {
    let object = raw.file().object(raw.old())?;
    let (matrix, _) = local_matrix(raw, &object, values)?;
    matrix.is_finite().then_some(matrix)
}

fn local(raw: Value<'_>, o: &Object, values: &action::Values) -> Option<Mat4> {
    let (m, changed) = local_matrix(raw, o, Some(values))?;
    changed.then_some(m)
}

/// Sampled `parentinv * BKE_object_to_mat4(ob)` at `frame`, used by bone and
/// vertex parenting so saved `obmat` poses are never applied twice.
pub(super) fn parent_local(file: &Blend<'_>, raw: Value<'_>, frame: f32) -> Option<Mat4> {
    let o = file.object(raw.old())?;
    if let Some(data) = action::anim_data(raw)
        && (data.action != 0 || !data.tracks.is_empty())
    {
        let actions: Vec<_> = file.actions().collect();
        let stacks = fmodifier::stacks(file, &actions);
        if let Ok(values) =
            action::evaluate_with(&data, &actions, frame, &action::Values::new(), &stacks)
            && let Some((m, _)) = local_matrix(raw, &o, Some(&values))
            && m.is_finite()
            && m.determinant().abs() > 1e-20
        {
            return Some(m);
        }
    }
    let (m, _) = local_matrix(raw, &o, None)?;
    (m.is_finite() && m.determinant().abs() > 1e-20).then_some(m)
}

pub(crate) fn eval_owner_channels(
    file: &Blend<'_>,
    owner: Value<'_>,
    frame: f32,
) -> Option<(action::Values, action::Values)> {
    eval_owner_channels_with_actions(file, owner, frame, None)
}

pub(super) fn eval_owner_channels_with_actions(
    file: &Blend<'_>,
    owner: Value<'_>,
    frame: f32,
    cached_actions: Option<(&[ba_blend::rig::Action], &fmodifier::Stacks)>,
) -> Option<(action::Values, action::Values)> {
    let adt = owner.follow("adt")?;
    let mut action_vals = action::Values::new();
    if let Some(data) = action::anim_data(owner)
        && (data.action != 0 || !data.tracks.is_empty())
    {
        let owned;
        let (actions, stacks) = if let Some(pair) = cached_actions {
            pair
        } else {
            let acts: Vec<_> = file.actions().collect();
            let st = fmodifier::stacks(file, &acts);
            owned = (acts, st);
            (owned.0.as_slice(), &owned.1)
        };
        if let Ok(sampled) =
            action::evaluate_with(&data, actions, frame, &action::Values::new(), stacks)
        {
            action_vals = sampled;
        }
    }
    let mut driver_vals = action::Values::new();
    if adt.ptr("drivers.first") != 0
        && let Ok(drivers) = ba_anim::driver::Drivers::read_at(owner, frame)
    {
        let mut driven = action_vals.clone();
        if drivers.evaluate(frame, &mut driven).is_ok() {
            for (dpath, dindex) in drivers.driven_channels() {
                if let Some(&val) = driven.get(&(dpath.to_owned(), dindex)) {
                    driver_vals.insert((dpath.to_owned(), dindex), val);
                }
            }
        }
    }
    Some((action_vals, driver_vals))
}

pub(super) fn sample_node_tree(
    file: &Blend<'_>,
    tree_val: Value<'_>,
    frame: f32,
    tree: &mut ba_blend::material::NodeTree,
) {
    sample_node_tree_with_actions(file, tree_val, frame, tree, None);
}

pub(super) fn sample_node_tree_with_actions(
    file: &Blend<'_>,
    tree_val: Value<'_>,
    frame: f32,
    tree: &mut ba_blend::material::NodeTree,
    cached_actions: Option<(&[ba_blend::rig::Action], &fmodifier::Stacks)>,
) {
    if let Some((action_vals, driver_vals)) =
        eval_owner_channels_with_actions(file, tree_val, frame, cached_actions)
    {
        for values in [action_vals, driver_vals] {
            for ((path, index), value) in values {
                let _ = binding::apply_node_tree(tree, &path, index, value);
            }
        }
    }
}

pub(super) fn sample_material(
    file: &Blend<'_>,
    mat_val: Value<'_>,
    frame: f32,
    mat: &mut ba_blend::material::Material,
) {
    sample_material_with_actions(file, mat_val, frame, mat, None);
}

pub(super) fn sample_material_with_actions(
    file: &Blend<'_>,
    mat_val: Value<'_>,
    frame: f32,
    mat: &mut ba_blend::material::Material,
    cached_actions: Option<(&[ba_blend::rig::Action], &fmodifier::Stacks)>,
) {
    if let Some((action_vals, driver_vals)) =
        eval_owner_channels_with_actions(file, mat_val, frame, cached_actions)
    {
        for values in [action_vals, driver_vals] {
            for ((path, index), value) in values {
                let _ = binding::apply_material(mat, &path, index, value);
            }
        }
    }
    if let Some(tree_val) = mat_val.follow("nodetree").filter(|t| t.ty() == "bNodeTree")
        && let Some(tree) = mat.node_tree.as_mut()
    {
        sample_node_tree_with_actions(file, tree_val, frame, tree, cached_actions);
    }
}

pub(super) fn sample(file: &Blend<'_>, objects: &mut [Object], frame: f32) -> Influences {
    sample_with_warnings(file, objects, frame, &mut Vec::new())
}

pub(super) fn sample_with_warnings(
    file: &Blend<'_>,
    objects: &mut [Object],
    frame: f32,
    warnings: &mut Vec<String>,
) -> Influences {
    sample_with_actions(file, objects, frame, warnings, None)
}

/// Sample the object against its already resolved parent, without walking the scene.
pub(super) fn sample_object(
    file: &Blend<'_>,
    object: &mut Object,
    parent_world: Mat4,
    frame: f32,
    warnings: &mut Vec<String>,
    held: Option<&HeldChannel<'_>>,
    inputs: (&[ba_blend::rig::Action], &fmodifier::Stacks),
) {
    let raw = file.get(object.old).expect("decoded object");
    let Some(data) = action::anim_data(raw) else { return; };
    let Ok(mut values) = action::evaluate_with_warnings(
        &data, inputs.0, frame, &action::Values::new(), inputs.1, warnings,
    ) else { return; };
    if let Some(held) = held {
        values.retain(|(path, index), _| !held(object.old, path, *index));
    }
    if let Some(pose) = local(raw, object, &values).filter(|pose| pose.is_finite()) {
        let world = parent_world * pose;
        if world.is_finite() {
            object.matrix_world = world.to_cols_array_2d();
        }
    }
}

pub(super) fn sample_with_actions(
    file: &Blend<'_>,
    objects: &mut [Object],
    frame: f32,
    warnings: &mut Vec<String>,
    cached_actions: Option<(&[ba_blend::rig::Action], &fmodifier::Stacks)>,
) -> Influences {
    sample_filtered(file, objects, frame, warnings, None, cached_actions, None)
}

pub(super) fn sample_frame_objects(
    file: &Blend<'_>,
    objects: &mut [Object],
    frame: f32,
    warnings: &mut Vec<String>,
    actions: (&[ba_blend::rig::Action], &fmodifier::Stacks),
    layers: Option<&layer_geometry::Visibility>,
) -> Influences {
    sample_filtered(file, objects, frame, warnings, None, Some(actions), layers)
}

type HeldChannel<'a> = dyn Fn(u64, &str, i32) -> bool + 'a;

fn sample_filtered(
    file: &Blend<'_>,
    objects: &mut [Object],
    frame: f32,
    warnings: &mut Vec<String>,
    held: Option<&HeldChannel<'_>>,
    cached_actions: Option<(&[ba_blend::rig::Action], &fmodifier::Stacks)>,
    layers: Option<&layer_geometry::Visibility>,
) -> Influences {
    let influences = sample_actions(file, objects, frame, warnings, held, cached_actions);
    if file.evaluation() == ba_blend::scene::InstanceMode::Viewport {
        for object in objects.iter_mut() {
            viewport_stack(object);
        }
    }
    super::eval::nonmesh::prepare(file, objects);
    super::eval::surface_geometry::bind(file, objects);
    if let Some(layers) = layers {
        layers.apply(file, objects);
    } else {
        layer_geometry::apply(file, objects);
    }
    influences
}

pub(super) fn posed_scene(
    blend: &Blend<'_>,
    dir: &Path,
    frame: f32,
    key: impl Fn(u64) -> Id,
    held: Option<&HeldChannel<'_>>,
) -> (Scene, Vec<Object>, super::rigs::Sample, Vec<String>) {
    let membership = super::source_scene(blend).and_then(super::members);
    let mut objects: Vec<_> = blend.objects().collect();
    let mut warnings = Vec::new();
    let (influences, rig) = if held.is_some() {
        // This override is consumed only by the RNA transform reader, not
        // by the scene pose/skin fingerprint used by render evaluation.
        let influences = sample_actions(blend, &mut objects, frame, &mut warnings, held, None);
        let poses = super::rigs::transform_poses(blend, dir, &objects, frame);
        (influences, super::rigs::Sample { poses, ..Default::default() })
    } else {
        let influences = sample_filtered(blend, &mut objects, frame, &mut warnings, None, None, None);
        (influences, super::rigs::evaluate(blend, dir, &objects, frame))
    };
    let mut scene = Scene::default();
    scene.frame = frame.floor() as i32;
    scene.subframe = frame - scene.frame as f32;
    for object in &objects {
        if membership.as_ref().is_some_and(|ids| !ids.contains(&object.old)) {
            continue;
        }
        let id = key(object.old);
        let mut entity = Entity::new(id);
        entity.visibility = super::visibility(object);
        entity.transform = super::world_transform(object);
        if super::matrix(entity.transform).determinant() == 0. {
            entity.visibility = 0;
            entity.transform = graph::IDENTITY;
            for i in 0..3 {
                entity.transform[i * 4 + 3] = object.matrix_world[3][i];
            }
        } else if entity.visibility == 0 {
            entity.flags |= Entity::AUTHORED_HIDDEN;
        }
        scene.entities.insert(id, entity);
    }
    super::constraints::solve(blend, dir, &mut scene, &rig.poses, &influences, &key, &mut warnings);
    (scene, objects, rig, warnings)
}

pub(crate) fn rna_world_with_holds(
    blend: &Blend<'_>,
    dir: &Path,
    namespace: Id,
    object: u64,
    frame: f32,
    held: &HeldChannel<'_>,
) -> Option<Mat4> {
    let key = |old| super::key(namespace, b"OB", old);
    let (scene, _, _, _) = posed_scene(blend, dir, frame, key, Some(held));
    scene.entities.get(&key(object)).map(|entity| super::matrix(entity.transform))
}

// Bind the selected graph once on the sampled copy. This must happen
// before mesh-user keys, armature groups and modifier budgets are assigned.
// Particle paths are a separate component in the viewport mesh domain.
pub(super) fn viewport_stack(object: &mut Object) {
    object.visibility.hide_render = object.hide_viewport;
    object.visible = !object.hide_viewport;
    for modifier in &mut object.modifiers {
        modifier.show_render = modifier.show_viewport && modifier.kind != "PARTICLE_SYSTEM";
        if modifier.kind == "SUBSURF" {
            modifier.render_levels = modifier.levels;
            if modifier.levels == Some(0) {
                modifier.show_render = false;
            }
        }
    }
}

pub(super) fn sample_actions(
    file: &Blend<'_>,
    objects: &mut [Object],
    frame: f32,
    warnings: &mut Vec<String>,
    held: Option<&HeldChannel<'_>>,
    cached_actions: Option<(&[ba_blend::rig::Action], &fmodifier::Stacks)>,
) -> Influences {
    let mut influences = Influences::new();
    let mut owned_actions = None;
    let mut animated = HashMap::new();
    for o in objects.iter() {
        let Some(raw) = file.get(o.old) else { continue };
        let has_drivers = raw
            .follow("adt")
            .is_some_and(|adt| adt.ptr("drivers.first") != 0);
        let data = action::anim_data(raw);
        let has_action = data
            .as_ref()
            .is_some_and(|d| d.action != 0 || !d.tracks.is_empty());
        if !has_action && !has_drivers {
            continue;
        }
        let (actions, stacks): (&[ba_blend::rig::Action], &fmodifier::Stacks) =
            if let Some(pair) = cached_actions {
                pair
            } else {
                let (acts, st) = owned_actions.get_or_insert_with(|| {
                    let actions: Vec<_> = file.actions().collect();
                    let stacks = fmodifier::stacks(file, &actions);
                    (actions, stacks)
                });
                (acts.as_slice(), st)
            };
        let mut values = if has_action && let Some(data) = &data {
            let Ok(values) = action::evaluate_with_warnings(data, actions, frame, &action::Values::new(), stacks, warnings) else {
                continue;
            };
            values
        } else {
            action::Values::new()
        };
        if let Some(held) = held {
            values.retain(|(path, index), _| !held(o.old, path, *index));
        }
        if raw.ptr("constraints.first") != 0 {
            for ((path, index), &value) in &values {
                if matches!(*index, 0 | -1)
                    && let Some((name, channel)) = constraint_channel(path)
                {
                    let controls = influences.entry(o.old).or_default().entry(name).or_default();
                    match channel {
                        ConstraintChannel::Influence => controls.influence = Some(value),
                        ConstraintChannel::EvalTime => controls.eval_time = Some(value),
                    }
                }
            }
        }
        if let Some(m) = local(raw, o, &values)
            && m.is_finite()
        {
            animated.insert(o.old, m);
        }
    }
    let mut path_parents = HashMap::new();
    for o in objects.iter().filter(|ob| ob.parent.is_some()) {
        let Some(raw) = file.get(o.old).filter(|r| r.int("partype") & 15 == 0) else { continue };
        let Some(parent) = raw.follow("parent").filter(|p| p.int("type") == 2) else { continue };
        let Some(curve) = parent.follow("data").filter(|c| c.int("flag") & 8 != 0) else { continue };
        let path = path_parents.entry(parent.old())
            .or_insert_with(|| ba_anim::constraints::rig_constraints::CurvePath::read(parent).ok());
        let Some(path) = path else { continue };
        let Ok(bind) = path.parent_transform(frame, curve.int("flag"), raw.int("trackflag"), raw.int("upflag")) else { continue };
        let local = animated.get(&o.old).copied().or_else(|| parent_local(file, raw, frame));
        if let Some(local) = local { animated.insert(o.old, bind * local); }
    }
    if animated.is_empty() {
        return influences;
    }
    // Walk parent before child, skipping cycles. Descendants without an
    // action inherit just the parent's change of world space.
    let mut children = HashMap::<u64, Vec<usize>>::new();
    let mut stack = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        if let Some(parent) = o.parent {
            children.entry(parent).or_default().push(i)
        } else {
            stack.push((i, Mat4::IDENTITY, None));
        }
    }
    while let Some((index, parent, change)) = stack.pop() {
        let o = &mut objects[index];
        let old = Mat4::from_cols_array_2d(&o.matrix_world);
        let pose = if let Some(local) = animated.get(&o.old) {
            parent * *local
        } else if let Some(delta) = change {
            delta * old
        } else {
            old
        };
        let pose = if pose.is_finite() { pose } else { old };
        o.matrix_world = pose.to_cols_array_2d();
        if let Some(indices) = children.remove(&o.old) {
            let change =
                (pose != old && old.determinant().abs() > 1e-20).then(|| pose * old.inverse());
            stack.extend(indices.into_iter().map(|i| (i, pose, change)));
        }
    }
    influences
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constraint_influence_paths_unescape_quoted_names() {
        assert!(matches!(constraint_channel("constraints[\"ChildOf_A\"].influence"),
            Some((name, ConstraintChannel::Influence)) if name == "ChildOf_A"));
        assert!(matches!(constraint_channel("constraints[\"A\\\"B\"].eval_time"),
            Some((name, ConstraintChannel::EvalTime)) if name == "A\"B"));
        assert!(constraint_channel("constraints[\"A\"].owner_space").is_none());
        assert!(constraint_channel("pose.bones[\"Bone\"].location").is_none());
    }
}

//! Blender rigid-body world playback. Only evaluated transforms change;
//! authoring data is never updated by advancing the simulation.
use super::{
    animation, constraints, matrix,
    rigid_solver::{Axis, Body, Joint, JointProperties, Pose, Shape, Solver},
    rigs, source_scene, world_transform,
};
#[path = "rigid_cache.rs"]
mod cache;
#[path = "rigid_fields.rs"]
mod fields;
#[path = "rigid_fluid_field.rs"]
pub(super) mod fluid_field;
#[path = "rigid_geometry.rs"]
mod geometry;
use ba_anim::{action, fmodifier};
use ba_blend::{Blend, Value, scene::Object};
use ba_scene_graph::{Entity, Id, Scene};
pub(super) use geometry::deform_only;
use glam::{Mat4, Vec3};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Mutex,
};
use super::{CacheInputCapture, ExternalCacheInputs};

#[derive(Default)]
pub(super) struct Playback(Mutex<Option<Snapshot>>);

struct Snapshot {
    revision: u64,
    mode: ba_blend::scene::InstanceMode,
    scene: u64,
    dir: PathBuf,
    state: State,
    warnings: Vec<String>,
    inputs: ExternalCacheInputs,
}

struct State {
    frame: i32,
    solver: Solver,
    bodies: Vec<Body>,
}

const FRAME_LIMIT: i32 = 1_048_574;

pub(super) fn has_world(scene: Option<Value<'_>>) -> bool {
    scene
        .and_then(|s| s.follow("rigidbody_world"))
        .is_some_and(|world| world.ptr("group") != 0 && world.int("flag") & 1 == 0)
}

fn members(root: Option<Value<'_>>) -> Vec<Value<'_>> {
    let mut stack = root.into_iter().collect::<Vec<_>>();
    let mut collections = HashSet::new();
    let mut objects = HashSet::new();
    let mut result = Vec::new();
    while let Some(collection) = stack.pop() {
        if !collections.insert(collection.old()) {
            continue;
        }
        for object in collection
            .list("gobject")
            .filter_map(|link| link.follow("ob"))
        {
            if objects.insert(object.old()) {
                result.push(object);
            }
        }
        let start = stack.len();
        stack.extend(
            collection
                .list("children")
                .filter_map(|link| link.follow("collection")),
        );
        stack[start..].reverse();
    }
    result
}

fn compound_child(object: Value<'_>) -> bool {
    object
        .follow("parent")
        .and_then(|parent| parent.follow("rigidbody_object"))
        .is_some_and(|body| body.int("shape") == 7)
}

type CompoundChildren<'a> = HashMap<u64, Vec<Value<'a>>>;

fn compound_poses(
    children: &CompoundChildren<'_>,
    authored: &HashMap<u64, Mat4>,
    output: &mut Vec<(u64, Mat4)>,
) {
    if children.is_empty() {
        return;
    }
    let mut i = 0;
    while let Some(&(parent, simulated)) = output.get(i) {
        i += 1;
        if let Some(children) = children.get(&parent)
            && let Some(&parent) = authored.get(&parent)
            && parent.determinant().abs() > 1e-15
        {
            let delta = simulated * parent.inverse();
            output.extend(children.iter().filter_map(|child| {
                authored
                    .get(&child.old())
                    .map(|matrix| (child.old(), delta * *matrix))
            }));
        }
    }
}

fn affine(m: Mat4) -> [f32; 12] {
    let cols = m.to_cols_array_2d();
    std::array::from_fn(|i| cols[i % 4][i / 4])
}

fn input_worlds(
    file: &Blend<'_>,
    dir: &Path,
    objects: &[Object],
    frame: f32,
    constrained: bool,
    warnings: &mut Vec<String>,
) -> HashMap<u64, Mat4> {
    let mut objects = objects.to_vec();
    let controls = animation::sample(file, &mut objects, frame);
    if !constrained {
        return objects
            .iter()
            .map(|o| (o.old, matrix(world_transform(o))))
            .collect();
    }
    let poses = rigs::evaluate(file, dir, &objects, frame).poses;
    let id = |old: u64| {
        let mut id = [0; 16];
        id[..8].copy_from_slice(&old.to_le_bytes());
        id
    };
    let mut scene = Scene::default();
    for o in &objects {
        let id = id(o.old);
        let mut e = Entity::new(id);
        e.transform = world_transform(o);
        scene.entities.insert(id, e);
    }
    constraints::solve(file, dir, &mut scene, &poses, &controls, &id, warnings);
    objects
        .iter()
        .filter_map(|o| {
            scene
                .entities
                .get(&id(o.old))
                .map(|e| (o.old, matrix(e.transform)))
        })
        .collect()
}

fn collision_shape(
    file: &Blend<'_>,
    dir: &Path,
    object: Value<'_>,
    settings: Value<'_>,
    input: &HashMap<u64, Mat4>,
    children: &CompoundChildren<'_>,
    frame: f32,
    warnings: &mut Vec<String>,
) -> Shape {
    if settings.int("shape") != 7 {
        let mesh = geometry::mesh(file, dir, object, settings, frame, warnings);
        return geometry::shape(mesh.as_ref(), settings);
    }
    let mut shape = geometry::shape(None, settings);
    if let Some(compound) = children.get(&object.old())
        && let Some(parent) = input.get(&object.old())
    {
        let inverse = parent.inverse();
        for &child in compound {
            if let (Some(settings), Some((offset, _))) = (
                child.follow("rigidbody_object"),
                input.get(&child.old()).and_then(|m| Pose::matrix(inverse * *m)),
            ) {
                shape.add(collision_shape(file, dir, child, settings, input, children, frame, warnings), offset);
            }
        }
    }
    shape
}

fn animation_values(
    _file: &Blend<'_>,
    object: Value<'_>,
    actions: &[ba_blend::rig::Action],
    stacks: &fmodifier::Stacks,
    frame: f32,
    warnings: &mut Vec<String>,
) -> action::Values {
    let Some(data) = action::anim_data(object) else {
        return action::Values::new();
    };
    let mut values = action::evaluate_with_warnings(
        &data,
        actions,
        frame,
        &action::Values::new(),
        stacks,
        warnings,
    )
    .unwrap_or_default();
    if object.ptr("adt") != 0
        && object
            .follow("adt")
            .is_some_and(|adt| adt.ptr("drivers.first") != 0)
    {
        if let Err(error) = ba_anim::driver::Drivers::read_at(object, frame)
            .and_then(|drivers| drivers.evaluate(frame, &mut values))
        {
            warnings.push(format!(
                "Object '{}': rigid-body driver: {error:#}",
                object.id_name()
            ));
        }
    }
    values
}

fn channel(values: &action::Values, prefix: &str, name: &str) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    values.get(&(format!("{prefix}.{name}"), 0)).copied()
}

fn body_controls(body: &mut Body, settings: Value<'_>, values: &action::Values) {
    let flag = settings.int("flag");
    let bit =
        |name, mask| channel(values, "rigid_body", name).map_or(flag & mask != 0, |v| v != 0.);
    let float =
        |name, dna| channel(values, "rigid_body", name).unwrap_or_else(|| settings.float(dna));
    body.kinematic = bit("kinematic", 1);
    body.disabled = channel(values, "rigid_body", "enabled").map_or(flag & 32 != 0, |v| v == 0.);
    body.mass = float("mass", "mass").max(0.001);
    body.damping = [
        float("linear_damping", "lin_damping").clamp(0., 1.),
        float("angular_damping", "ang_damping").clamp(0., 1.),
    ];
    body.friction = float("friction", "friction").max(0.);
    body.restitution = float("restitution", "restitution").max(0.);
    body.deactivation = bit("use_deactivation", 8);
    body.thresholds = [
        float("deactivate_linear_velocity", "lin_sleep_thresh"),
        float("deactivate_angular_velocity", "ang_sleep_thresh"),
    ];
}

fn joint_axes(joint: &mut Joint, settings: Value<'_>, values: &action::Values) {
    let flag = settings.int("flag");
    let bit = |name: &str, mask| {
        channel(values, "rigid_body_constraint", name).map_or(flag & mask != 0, |v| v != 0.)
    };
    let float = |name: &str, dna: &str| {
        channel(values, "rigid_body_constraint", name).unwrap_or_else(|| settings.float(dna))
    };
    joint.props.enabled = bit("enabled", 1).into();
    joint.props.suppress_contact = bit("disable_collisions", 4).into();
    joint.props.threshold = if bit("use_breaking", 8) { float("breaking_threshold", "breaking_threshold") } else { f32::MAX };
    joint.props.iterations = if bit("use_override_solver_iterations", 16) {
        channel(values, "rigid_body_constraint", "solver_iterations")
            .map_or(settings.int("num_solver_iterations") as i32, |v| v as i32)
    } else { -1 };
    for (i, axis) in joint.props.axes.iter_mut().enumerate() {
        let name = ["x", "y", "z"][i % 3];
        let suffix = if i < 3 {
            ["lin_x", "lin_y", "lin_z"][i % 3]
        } else {
            ["ang_x", "ang_y", "ang_z"][i % 3]
        };
        let limits = || {
            let use_limit = format!("use_limit_{suffix}");
            if !bit(&use_limit, 1 << (i + 5)) {
                return Axis::FREE;
            }
            let low = format!("limit_{suffix}_lower");
            let high = format!("limit_{suffix}_upper");
            Axis {
                limits: [float(&low, &low), float(&high, &high)],
                ..Axis::FREE
            }
        };
        *axis = match joint.kind {
            1 if i == 5 => limits(),
            3 | 9 if i == 0 || joint.kind == 9 && i == 3 => limits(),
            5 | 6 => limits(),
            _ => Axis::FREE,
        };
        if joint.kind == 6 {
            let spring = if i < 3 { name } else { suffix };
            let use_spring = format!("use_spring_{spring}");
            if bit(&use_spring, 1 << if i < 3 { 11 + i } else { 13 + i }) {
                let stiffness = format!("spring_stiffness_{spring}");
                let damping = format!("spring_damping_{spring}");
                axis.spring = 1;
                axis.stiffness = float(&stiffness, &stiffness);
                axis.damping = float(&damping, &damping);
            }
        }
        if joint.kind == 11 && matches!(i, 0 | 3) {
            let suffix = if i == 0 { "lin" } else { "ang" };
            let enabled = format!("use_motor_{suffix}");
            if bit(&enabled, 1 << if i == 0 { 14 } else { 15 }) {
                let speed = format!("motor_{suffix}_target_velocity");
                let limit = format!("motor_{suffix}_max_impulse");
                axis.motor = 1;
                axis.velocity = float(&speed, &speed);
                axis.max_force = float(&limit, &limit);
            }
        }
    }
}

struct Item<'a> {
    raw: Value<'a>,
    settings: Value<'a>,
    scale: Vec3,
    from_scale: Vec3,
    target: Pose,
    from: Pose,
    live_mesh: bool,
    receives_fields: bool,
}

fn sample(
    file: &Blend<'_>,
    dir: &Path,
    stem: Option<&std::ffi::OsStr>,
    scene: Option<Value<'_>>,
    requests: &[i32],
    use_baked: bool,
    warnings: &mut Vec<String>,
    mut state: Option<&mut Option<State>>,
    mut cancelled: impl FnMut() -> bool,
    mut emit: impl FnMut(i32, &[(u64, Mat4)]),
) {
    let Some(scene) = scene else {
        return;
    };
    let Some(world) = scene.follow("rigidbody_world") else {
        return;
    };
    if world.int("flag") & 1 != 0 {
        return;
    }
    let Some(last) = requests.last().copied() else {
        return;
    };
    let cache = world
        .follow("shared")
        .and_then(|s| s.follow("pointcache"))
        .or_else(|| world.follow("pointcache"));
    let cache_frame = |key: &str, default| {
        cache
            .map_or(default, |c| c.int(key))
            .clamp(i64::from(-FRAME_LIMIT), i64::from(FRAME_LIMIT)) as i32
    };
    let start = cache_frame("startframe", 1);
    let end = cache_frame("endframe", 250).max(start);
    let end = if use_baked { end } else { end.max(last) };
    let group = members(world.follow("group"));
    if group.is_empty() {
        return;
    }
    let substeps = world.int("steps_per_second").clamp(1, i64::from(i16::MAX)) as usize;
    let iterations = world.int("num_solver_iterations") as i32;
    let split = world.int("flag") & 4 != 0;
    let final_frame = last.clamp(start, end);
    let constrained = file
        .ids("OB")
        .any(|v| v.ptr("constraints.first") != 0 || v.int("partype") & 15 == 7);
    let mut compound_children = CompoundChildren::new();
    for &object in &group {
        if let Some(parent) = object.follow("parent")
            && parent
                .follow("rigidbody_object")
                .is_some_and(|body| body.int("shape") == 7)
        {
            compound_children
                .entry(parent.old())
                .or_default()
                .push(object);
        }
    }
    if use_baked
        && let Some(cache) = cache.filter(|c| c.int("flag") & (cache::CACHE_BAKED | (1 << 9)) != 0)
    {
        let order = group
            .iter()
            .copied()
            .filter(|&o| !compound_child(o))
            .collect::<Vec<_>>();
        let objects = file.objects().collect::<Vec<_>>();
        cache::sample(
            file,
            dir,
            stem,
            &objects,
            &order,
            &compound_children,
            cache,
            requests,
            constrained,
            warnings,
            &mut emit,
        );
        return;
    }
    let fps = (scene.int("r.frs_sec").max(1) as f64 /
        f64::from(scene.float("r.frs_sec_base").max(1e-6))) as f32;
    let dt = (1. / fps * world.float("time_scale")) / substeps as f32;
    let weights = world.follow("effector_weights");
    let field_weights = weights.map_or([1.; 14], |w| w.floats::<14>("weight"));
    let gravity = if scene.int("physics_settings.flag") & 1 != 0 {
        Vec3::from_array(scene.floats::<3>("physics_settings.gravity"))
            * weights.map_or(1., |w| w.float("global_gravity"))
            * field_weights[0]
    } else {
        Vec3::ZERO
    };
    let all: Vec<_> = file.objects().collect();
    let animated = file
        .ids("OB")
        .any(|v| v.ptr("adt") != 0 || v.ptr("constraints.first") != 0);
    let actions: Vec<_> = if animated {
        file.actions().collect()
    } else {
        Vec::new()
    };
    let stacks = fmodifier::stacks(file, &actions);
    let mut authored = input_worlds(file, dir, &all, start as f32, constrained, warnings);
    let mut body_ids = HashMap::<u64, usize>::new();
    let restored = state.as_mut().and_then(|s| s.take())
        .filter(|s| requests[0].clamp(start, end) >= s.frame);
    let resuming = restored.is_some();
    let (mut current, mut solver, mut bodies) = if let Some(s) = restored {
        (s.frame, s.solver, s.bodies)
    } else {
        (start - 1, Solver::new(gravity, iterations, split, group.len()), Vec::with_capacity(group.len()))
    };
    let mut items = Vec::with_capacity(group.len());
    for &raw in &group {
        if compound_child(raw) {
            continue;
        }
        let Some(settings) = raw.follow("rigidbody_object") else {
            if raw.int("type") == 1 {
                warnings.push(format!(
                    "Object '{}': rigid-body collection member has no body settings",
                    raw.id_name()
                ));
            }
            continue;
        };
        let Some((pose, scale)) = authored.get(&raw.old()).and_then(|m| Pose::matrix(*m)) else {
            warnings.push(format!(
                "Object '{}': rigid-body transform is singular",
                raw.id_name()
            ));
            continue;
        };
        let flag = settings.int("flag");
        let live_mesh = settings.int("shape") == 6 && flag & 128 != 0;
        if !resuming {
            let shape = collision_shape(file, dir, raw, settings, &authored, &compound_children,
                                        start as f32, warnings);
            let values = animation_values(file, raw, &actions, &stacks, start as f32, warnings);
            let mut body = Body {
                pose,
                mass: 1.,
                active: settings.int("type") == 0,
                kinematic: false,
                disabled: false,
                damping: [0.; 2],
                friction: 0.,
                restitution: 0.,
                sleeping: flag & 16 != 0,
                deactivation: false,
                thresholds: [0.; 2],
                v: Vec3::ZERO,
            };
            body_controls(&mut body, settings, &values);
            solver.add_body(&body, shape, raw.int("protectflag") as i32, settings.int("col_groups") as i32,
                            settings.int("shape") == 5 && flag & 64 == 0);
            bodies.push(body);
        }
        body_ids.insert(raw.old(), items.len());
        items.push(Item {
            raw,
            settings,
            scale,
            from_scale: Vec3::ONE,
            target: pose,
            from: pose,
            live_mesh,
            receives_fields: raw
                .follow("pd")
                .is_none_or(|field| field.int("forcefield") == 0),
        });
    }
    let mut joints = Vec::new();
    let mut joint_items = Vec::new();
    for object in members(world.follow("constraints")) {
        let Some(settings) = object.follow("rigidbody_constraint") else {
            continue;
        };
        let (Some(&a), Some(&b)) = (
            body_ids.get(&settings.ptr("ob1")),
            body_ids.get(&settings.ptr("ob2")),
        ) else {
            if settings.ptr("ob1") != 0 && settings.ptr("ob2") != 0 {
                warnings.push(format!(
                    "Object '{}': rigid-body constraint endpoints are not both simulated",
                    object.id_name()
                ));
            }
            continue;
        };
        let kind = settings.int("type");
        if a == b || !matches!(kind, 0 | 1 | 3 | 5 | 6 | 8 | 9 | 11) {
            warnings.push(format!(
                "Object '{}': unsupported rigid-body constraint (type {kind})",
                object.id_name()
            ));
            continue;
        }
        let Some((pose, _)) = authored.get(&object.old()).and_then(|m| Pose::matrix(*m)) else {
            warnings.push(format!(
                "Object '{}': rigid-body constraint has a singular transform",
                object.id_name()
            ));
            continue;
        };
        let mut joint = Joint {
            a,
            b,
            pivot: pose,
            kind,
            legacy: settings.int("spring_type") == 0,
            props: JointProperties {
                axes: [Axis::FREE; 6],
                threshold: f32::MAX,
                iterations: -1,
                enabled: 0,
                suppress_contact: 0,
            },
        };
        joint_axes(
            &mut joint,
            settings,
            &animation_values(file, object, &actions, &stacks, start as f32, warnings),
        );
        if !resuming { solver.add_joint(&joint); }
        joints.push(joint);
        joint_items.push((object, settings));
    }
    let mut field_items = Vec::new();
    let effectors = weights
        .and_then(|w| w.follow("group"))
        .or_else(|| scene.follow("master_collection"));
    let effector_members = members(effectors);
    let mut particle_effectors = super::DeformableFields::particle_emitters(
        file, weights, effector_members.iter().filter_map(|o| file.object(o.old())), dir, warnings,
    );
    let mut particle_history = (particle_effectors.has_particle_sources() && particle_effectors.animated(file))
        .then(|| super::PhysicsHistory::new(file, dir));
    let mut particle_forces = if particle_effectors.has_particle_sources() {
        vec![Vec3::ZERO; bodies.len()]
    } else { Vec::new() };
    for object in effector_members {
        let Some(pd) = object.follow("pd") else {
            continue;
        };
        let ty = pd.int("forcefield");
        if ty == 0 {
            continue;
        }
        let weight = field_weights.get(ty as usize).copied().unwrap_or(0.) * field_weights[0];
        if weight == 0. {
            continue;
        }
        if let Some(unsupported) = fields::Field::unsupported(pd) {
            warnings.push(format!(
                "Object '{}': unsupported rigid-body {unsupported} (type {ty})",
                object.id_name(),
            ));
            continue;
        }
        let fluid = if ty == 13 {
            match fluid_field::Source::new(pd, dir) {
                Ok(source) => source,
                Err(error) => {
                    warnings.push(format!("Object '{}': {error}", object.id_name()));
                    continue;
                }
            }
        } else {
            None
        };
        field_items.push((object, pd, weight, fluid));
    }
    let mut output = Vec::new();
    let mut forces = vec![Vec3::ZERO; bodies.len()];
    let mut resolved_fields = Vec::new();
    let blocker_objects: Vec<_> = if field_items
        .iter()
        .any(|(_, pd, _, _)| pd.int("flag") & (1 << 13) != 0)
    {
        members(scene.follow("master_collection"))
    } else {
        Vec::new()
    };
    let mut blockers = Vec::new();
    let mut pending = requests.iter().copied().peekable();
    let first = if resuming && requests[0].clamp(start, end) == current { current } else { current + 1 };
    if resuming && first == current && animated {
        authored = input_worlds(file, dir, &all, current as f32, constrained, warnings);
        for item in &mut items {
            if let Some((pose, scale)) = authored.get(&item.raw.old()).and_then(|m| Pose::matrix(*m)) {
                item.target = pose;
                item.scale = scale;
            }
        }
    }
    for frame in first..=final_frame {
        if cancelled() { break; }
        if frame > start && frame > current {
            if animated {
                authored = input_worlds(file, dir, &all, frame as f32, constrained, warnings);
            }
            for (i, item) in items.iter_mut().enumerate() {
                let body = &mut bodies[i];
                if item.raw.ptr("adt") != 0 {
                    body_controls(
                        body,
                        item.settings,
                        &animation_values(
                            file,
                            item.raw,
                            &actions,
                            &stacks,
                            frame as f32,
                            warnings,
                        ),
                    );
                    solver.sync_body(i, body);
                }
                if let Some((pose, scale)) =
                    authored.get(&item.raw.old()).and_then(|m| Pose::matrix(*m))
                {
                    item.target = pose;
                    item.scale = scale;
                }
                item.from = body.pose;
                item.from_scale = solver.scale(i);
                if item.live_mesh
                    && let Some(mesh) = geometry::mesh(file, dir, item.raw, item.settings,
                                                      frame as f32, warnings)
                    && let Some((min, max)) = geometry::bounds(&mesh)
                {
                    solver.shape(i).update_mesh(&mesh.positions, min, max);
                }
                if !body.kinematic && !item.from_scale.abs_diff_eq(item.scale, 0.001) {
                    solver.set_scale(i, item.scale.abs());
                }
            }
            for (i, (j, (raw, settings))) in joints.iter_mut().zip(&joint_items).enumerate() {
                if raw.ptr("adt") != 0 {
                    joint_axes(
                        j,
                        *settings,
                        &animation_values(file, *raw, &actions, &stacks, frame as f32, warnings),
                    );
                    solver.sync_joint(i, j);
                }
            }
            resolved_fields.clear();
            for &(raw, pd, weight, ref source) in &field_items {
                if let Some(&world) = authored.get(&raw.old())
                    && let Some((pose, _)) = Pose::matrix(world)
                {
                    let values =
                        animation_values(file, raw, &actions, &stacks, frame as f32, warnings);
                    let float = |name, dna| {
                        channel(&values, "field", name).unwrap_or_else(|| pd.float(dna))
                    };
                    let geometry = matches!(pd.int("shape"), 2 | 3)
                        .then(|| {
                            fields::FieldMesh::new(
                                file,
                                dir,
                                raw,
                                pd,
                                world,
                                frame as f32,
                                warnings,
                            )
                        })
                        .flatten();
                    if pd.int("shape") == 2 && raw.int("type") != 0 && geometry.is_none() {
                        let warning = format!(
                            "Object '{}': rigid-body field cannot sample its non-mesh surface",
                            raw.id_name()
                        );
                        if !warnings.contains(&warning) {
                            warnings.push(warning);
                        }
                    }
                    let fluid = source.as_ref().and_then(|source| {
                        let world = *authored.get(&source.object.old())?;
                        // The rigid-body step depends on the field object's transform, not
                        // the fluid domain's evaluation. It consumes the preceding fluid grid.
                        source.frame(frame - 1, world, pd.int("flag") & (1 << 17) != 0)
                    });
                    if source.is_some() && fluid.is_none() {
                        let warning = format!(
                            "Object '{}': a fluid-flow cache frame is missing or invalid",
                            raw.id_name()
                        );
                        if !warnings.contains(&warning) {
                            warnings.push(warning);
                        }
                    }
                    resolved_fields.push(fields::Field {
                        object: raw.old(),
                        data: pd,
                        pose,
                        world,
                        geometry,
                        fluid,
                        frame,
                        strength: float("strength", "f_strength"),
                        damping: float("damping", "f_damp"),
                        flow: float("flow", "f_flow"),
                        weight,
                    });
                }
            }
            if !blocker_objects.is_empty() {
                fields::blockers(
                    file,
                    dir,
                    &blocker_objects,
                    &authored,
                    frame as f32,
                    warnings,
                    &mut blockers,
                );
            }
            if !particle_forces.is_empty() {
                let sample = match &mut particle_history {
                    Some(history) => history.sample(frame as f32).and_then(|pose|
                        particle_effectors.prepare_at(file, &pose, frame as f32)),
                    None => particle_effectors.prepare(frame as f32),
                };
                if let Err(error) = sample {
                    let warning = format!("rigid-body particle force fields: {error:#}");
                    if !warnings.contains(&warning) { warnings.push(warning); }
                    particle_forces.fill(Vec3::ZERO);
                } else {
                    for ((body,item),force) in bodies.iter().zip(&items).zip(&mut particle_forces) {
                        *force = if item.receives_fields && !body.driven() {
                            particle_effectors.rigid_force(item.raw.old(), body.pose.p, body.v)
                        } else { Vec3::ZERO };
                    }
                }
            }
            let active_steps = if dt == 0. { 0 } else { substeps };
            let interp_step = 1. / substeps as f32;
            let mut factor = interp_step;
            let sample_forces = !resolved_fields.is_empty() || !particle_forces.is_empty();
            for step in 1..=active_steps {
                for (i, ((body, item), force)) in bodies.iter().zip(&items).zip(&mut forces).enumerate() {
                    if body.kinematic {
                        solver.drive(i, Pose {
                            p: self_lerp(item.from.p, item.target.p, factor),
                            q: item.from.q.slerp(item.target.q, factor),
                        });
                        if !item.from_scale.abs_diff_eq(item.scale, 0.001) {
                            solver.set_scale(i, self_lerp(item.from_scale, item.scale, factor).abs());
                        }
                    }
                    if sample_forces {
                        *force = if item.receives_fields && !body.driven() {
                            resolved_fields
                                .iter()
                                .filter(|field| field.object != item.raw.old())
                                .map(|field| field.force(body, fps, &blockers))
                                .sum::<Vec3>() + particle_forces.get(i).copied().unwrap_or(Vec3::ZERO)
                        } else {
                            Vec3::ZERO
                        };
                    }
                }
                solver.step(&mut bodies, &forces, dt, sample_forces || step == active_steps, sample_forces);
                factor += interp_step;
            }
        }
        current = frame;
        while pending
            .peek()
            .is_some_and(|&requested| requested.clamp(start, end) <= frame)
        {
            let requested = pending.next().unwrap();
            output.clear();
            let off_range = (animated && requested != frame)
                .then(|| input_worlds(file, dir, &all, requested as f32, constrained, warnings));
            output.extend(items.iter().zip(&bodies).map(|(item, body)| {
                let id = item.raw.old();
                let input = off_range
                    .as_ref()
                    .and_then(|objects| objects.get(&id))
                    .copied();
                let matrix = match input {
                    Some(input) if requested < start || body.driven() => input,
                    Some(input) => Pose::matrix(input).map_or_else(
                        || body.pose.scaled(item.scale),
                        |(_, scale)| body.pose.scaled(scale),
                    ),
                    None if body.driven() => item.target.scaled(item.scale),
                    None => body.pose.scaled(item.scale),
                };
                (id, matrix)
            }));
            compound_poses(
                &compound_children,
                off_range.as_ref().unwrap_or(&authored),
                &mut output,
            );
            emit(requested, &output);
        }
    }
    if let Some(state) = state {
        *state = Some(State { frame: current, solver, bodies });
    }
}

fn self_lerp(from: Vec3, to: Vec3, factor: f32) -> Vec3 {
    from * (1. - factor) + to * factor
}

/// Apply simulation poses to graph entities and propagate the new parent transform to
/// objects that don't have their own simulation state.
pub(super) fn apply(
    file: &Blend<'_>,
    dir: &Path,
    stem: Option<&std::ffi::OsStr>,
    source: Option<Value<'_>>,
    objects: &[Object],
    scene: &mut Scene,
    id: &impl Fn(u64) -> Id,
    warnings: &mut Vec<String>,
    playback: Option<(&Playback, u64)>,
) {
    if !has_world(source) {
        return;
    }
    let n = scene.frame;
    let sub = scene.subframe;
    let start = source
        .and_then(|s| s.follow("rigidbody_world"))
        .and_then(|w| w.follow("shared"))
        .and_then(|s| s.follow("pointcache"))
        .map_or(1, |c| c.int("startframe"));
    if i64::from(n) < start || i64::from(n) == start && sub == 0. {
        return;
    }
    let mut transforms = HashMap::new();
    let frame_pair = [n, n.saturating_add(1)];
    let frames = &frame_pair[..if sub > 0. { 2 } else { 1 }];
    let mut fill = |frame, poses: &[(u64, Mat4)]| {
            if frame == n {
                transforms.extend(poses.iter().copied());
            } else {
                for &(old, m) in poses {
                    if let Some(previous) = transforms.get_mut(&old)
                        && let Some((a, s0)) = Pose::matrix(*previous)
                        && let Some((b, s1)) = Pose::matrix(m)
                    {
                        *previous = Pose {
                            p: a.p.lerp(b.p, sub),
                            q: a.q.slerp(b.q, sub),
                        }
                        .scaled(s0.lerp(s1, sub));
                    }
                }
            }
    };
    if let Some((playback, revision)) = playback {
        let mode = file.evaluation();
        let scene = source.map_or(0, Value::old);
        let mut slot = playback.0.lock().expect("rigid playback lock");
        let previous = slot.take().filter(|p| p.revision == revision && p.scene == scene
            && p.mode == mode && p.dir == dir && p.inputs.replay_if_current());
        let begin = warnings.len();
        let (mut state, mut inputs) = previous.map_or_else(|| (None, ExternalCacheInputs::default()), |p| {
            for warning in p.warnings {
                if !warnings.contains(&warning) { warnings.push(warning); }
            }
            (Some(p.state), p.inputs)
        });
        let capture = CacheInputCapture::begin(true);
        sample(file, dir, stem, source, frames, true, warnings, Some(&mut state), || false, &mut fill);
        inputs.extend(capture.finish());
        if let Some(state) = state {
            let snapshot = Snapshot { revision, mode, scene, dir: dir.to_owned(), state,
                warnings: warnings[begin..].to_vec(), inputs };
            *slot = Some(snapshot);
        }
    } else {
        sample(file, dir, stem, source, frames, true, warnings, None, || false, &mut fill);
    }
    if transforms.is_empty() {
        return;
    }
    let mut children = HashMap::<u64, Vec<u64>>::new();
    for o in objects {
        if let Some(parent) = o.parent {
            children.entry(parent).or_default().push(o.old);
        }
    }
    let mut inherited = Vec::new();
    for (&object, &transform) in &transforms {
        if let Some(entity) = scene.entities.get_mut(&id(object)) {
            let before = matrix(entity.transform);
            if before.determinant().abs() > 1e-12 && !transform.abs_diff_eq(before, 1e-8) {
                entity.transform = affine(transform);
                inherited.push((object, transform * before.inverse()));
            }
        }
    }
    let mut seen = HashSet::new();
    while let Some((parent, delta)) = inherited.pop() {
        if !seen.insert(parent) {
            continue;
        }
        for &child in children.get(&parent).into_iter().flatten() {
            if transforms.contains_key(&child) {
                continue;
            }
            if let Some(entity) = scene.entities.get_mut(&id(child)) {
                entity.transform = affine(delta * matrix(entity.transform));
            }
            inherited.push((child, delta));
        }
    }
}

impl crate::dom::NativeEngine {
    pub fn rigid_volume(
        &self,
        object: crate::dom::Handle,
        warnings: &mut Vec<String>,
    ) -> crate::dom::Result<f32> {
        let raw = self.value(object)?;
        let body = raw
            .follow("rigidbody_object")
            .ok_or_else(|| crate::dom::ShimError::missing("no rigid body"))?;
        if body.int("shape") == 7 {
            return Ok(0.);
        }
        let matrix = self.get_json(object, "matrix_world")?;
        let matrix = Mat4::from_cols_array(&std::array::from_fn(|i| {
            matrix[i].as_f64().unwrap_or_default() as f32
        }));
        geometry::mesh(
            self.document(),
            Path::new(&self.file_path())
                .parent()
                .unwrap_or(Path::new(".")),
            raw,
            body,
            self.frame() as f32,
            warnings,
        )
        .and_then(|mesh| geometry::volume(&mesh, body.int("shape"), matrix))
        .ok_or_else(|| {
            crate::dom::ShimError::value(format!(
                "Object '{}': rigid-body volume could not be calculated",
                raw.id_name()
            ))
        })
    }

    pub fn rigid_cache_order(&self) -> Vec<Option<String>> {
        self.rigid_cache_order_for(source_scene(self.document()))
    }

    pub(crate) fn rigid_cache_order_for(&self, scene: Option<Value<'_>>) -> Vec<Option<String>> {
        let world = scene.and_then(|s| s.follow("rigidbody_world"));
        members(world.and_then(|w| w.follow("group")))
            .into_iter()
            .filter(|&o| !compound_child(o))
            .map(|o| o.follow("rigidbody_object").map(|_| o.id_name().to_owned()))
            .collect()
    }

    pub fn rigid_frames(
        &self,
        requests: &[i32],
        warnings: &mut Vec<String>,
    ) -> BTreeMap<String, Vec<[[f64; 4]; 4]>> {
        self.rigid_frames_from_world(requests, true, warnings)
    }

    pub fn rigid_frames_from_world(
        &self,
        requests: &[i32],
        use_baked: bool,
        warnings: &mut Vec<String>,
    ) -> BTreeMap<String, Vec<[[f64; 4]; 4]>> {
        self.rigid_frames_for(source_scene(self.document()), requests, use_baked, warnings, || false)
    }

    pub(crate) fn rigid_frames_for(
        &self, scene: Option<Value<'_>>, requests: &[i32], use_baked: bool,
        warnings: &mut Vec<String>, cancelled: impl FnMut() -> bool,
    ) -> BTreeMap<String, Vec<[[f64; 4]; 4]>> {
        let file = self.document();
        let mut frames = BTreeMap::<String, Vec<[[f64; 4]; 4]>>::new();
        let path = self.file_path();
        let path = Path::new(&path);
        sample(
            file,
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
            path.file_stem(),
            scene,
            requests,
            use_baked,
            warnings,
            None,
            cancelled,
            |_, poses| {
                for &(id, matrix) in poses {
                    let Some(object) = file.get(id) else {
                        continue;
                    };
                    let cols = matrix.to_cols_array_2d();
                    frames.entry(object.id_name().to_owned()).or_default().push(
                        std::array::from_fn(|row| {
                            std::array::from_fn(|col| f64::from(cols[col][row]))
                        }),
                    );
                }
            },
        );
        frames
    }
}

use super::super::model::{Mesh, Model, Morph, Motion, Rig, RigJoint, Target, rows};
use super::{read, write_at};
use glam::{DVec3, Mat4, Quat, Vec3};

const FIRST: i32 = 7;
const FPS: f64 = 30.;

fn mesh(name: &str) -> Mesh {
    let mut mesh = Mesh::named(name);
    mesh.positions = vec![
        [0.1, 0.2, 0.3],
        [0.9, -0.1, 0.3],
        [0.3, 0.8, 0.6],
        [0.7, 0.4, -0.1],
    ];
    mesh.push_face(&[0, 1, 2]);
    mesh.push_face(&[2, 1, 3]);
    mesh
}

fn rigged_model() -> Model {
    let world = Mat4::from_rotation_translation(
        Quat::from_rotation_z(0.7) * Quat::from_rotation_x(-0.3),
        Vec3::new(1.4, -0.7, 2.3),
    );
    let base = Mat4::from_translation(Vec3::new(0.1, 0.05, -0.2));
    let tail = Mat4::from_translation(Vec3::Y * 0.6);
    let armature: Vec<_> = [0., 0.2, 0.6]
        .map(|offset| {
            Mat4::from_translation(Vec3::new(offset, -0.4 * offset, 0.7 * offset))
                * world
                * Mat4::from_rotation_y(offset)
        })
        .into();
    let parents: Vec<_> = armature.iter().map(|&m| m * base).collect();
    let children = parents
        .iter()
        .zip([165_f32, 180., 195.])
        .map(|(&m, bend)| m * tail * Mat4::from_rotation_z(bend.to_radians()))
        .collect();
    let mut body = mesh("Ribbon");
    body.set_matrix(Mat4::from_scale_rotation_translation(
        Vec3::new(0.8, 1.2, 0.9),
        Quat::from_rotation_x(0.4),
        Vec3::new(1.3, -0.5, 2.6),
    ));
    body.rig = Some(0);
    body.weights = vec![
        vec![(0, 1.)],
        vec![(0, 0.25), (1, 0.75)],
        vec![(1, 1.)],
        vec![],
    ];
    body.morphs = vec![Morph {
        name: "Flare".into(),
        offsets: vec![[0.; 3], [0.27, -0.11, 0.17], [0.; 3], [-0.05, 0.1, 0.2]],
        weight: 0.35,
        weights: vec![0., 0.5, 1.],
    }];
    Model {
        meshes: vec![body],
        rigs: vec![Rig {
            name: "Armature".into(),
            world,
            frames: armature,
            joints: vec![
                RigJoint {
                    name: "Ribbon".into(),
                    parent: None,
                    length: 0.6,
                    rest: world * base,
                    pose: world * base,
                    frames: parents,
                },
                RigJoint {
                    name: "Tip".into(),
                    parent: Some(0),
                    length: 0.4,
                    rest: world * base * tail,
                    pose: world * base * tail * Mat4::from_rotation_z(0.6),
                    frames: children,
                },
            ],
        }],
        rig_frames: Some((FIRST, FIRST + 2)),
        ..Model::default()
    }
}

fn export(model: &Model) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ribbon.fbx");
    write_at(model, &path, FPS).unwrap();
    std::fs::read(path).unwrap()
}

fn file_point(p: DVec3) -> DVec3 {
    DVec3::new(p.x, p.z, -p.y) * 100.
}

fn point(p: ufbx::Vec3) -> DVec3 {
    DVec3::new(p.x, p.y, p.z)
}

fn skinned_point(p: DVec3, weights: &[(u32, f32)], rig: &Rig, frame: Option<usize>) -> DVec3 {
    if weights.is_empty() {
        return file_point(p);
    }
    weights
        .iter()
        .map(|&(joint, weight)| {
            let joint = &rig.joints[joint as usize];
            let pose = frame
                .map_or(joint.pose, |frame| joint.frames[frame])
                .as_dmat4();
            (pose * joint.rest.as_dmat4().inverse()).transform_point3(p) * f64::from(weight)
        })
        .map(file_point)
        .sum()
}

fn check_vertices(model: &Model, scene: &ufbx::Scene, frame: Option<usize>) {
    let body = &model.meshes[0];
    let rig = &model.rigs[0];
    let morph = &body.morphs[0];
    let factor = f64::from(frame.map_or(morph.weight, |frame| morph.weights[frame]));
    let transform = body.matrix().as_dmat4();
    for (vertex, &base) in body.positions.iter().enumerate() {
        let base = DVec3::from(base.map(f64::from));
        let delta = DVec3::from(morph.offsets[vertex].map(f64::from));
        let p = transform.transform_point3(base + delta * factor);
        let expected = skinned_point(p, &body.weights[vertex], rig, frame);
        let actual = point(scene.meshes[0].skinned_position.values[vertex]);
        assert!(
            actual.distance(expected) < 1e-3,
            "frame {frame:?}, vertex {vertex}: {actual:?} != {expected:?}"
        );
    }
}

#[test]
fn fbx_rigged_mesh_round_trip_and_animation() {
    let mut model = rigged_model();
    model.animations.push("Bend".into());
    model.meshes.push(mesh("Moving"));
    for target in [Target::Mesh(0), Target::Mesh(1)] {
        model.motions.push(Motion {
            animation: 0,
            target,
            first_frame: FIRST,
            transforms: [0., 0.3, 0.6]
                .map(|x| {
                    let Target::Mesh(index) = target else {
                        unreachable!()
                    };
                    rows(Mat4::from_translation(Vec3::X * x) * model.meshes[index].matrix())
                })
                .into(),
        });
    }
    let bytes = export(&model);
    let scene = ufbx::load_memory(
        &bytes,
        ufbx::LoadOpts {
            evaluate_skinning: true,
            ..Default::default()
        },
    )
    .unwrap();
    check_vertices(&model, &scene, None);
    let mesh_node = &scene.meshes[0].element.instances[0];
    let root_joint = scene.skin_clusters[0].bone_node.as_ref().unwrap();
    let child_joint = scene.skin_clusters[1].bone_node.as_ref().unwrap();
    assert_eq!(
        mesh_node.element.name.as_ref() as &str,
        root_joint.element.name.as_ref() as &str
    );
    assert_ne!(mesh_node.element.element_id, root_joint.element.element_id);
    assert_eq!(
        child_joint.parent.as_ref().unwrap().element.element_id,
        root_joint.element.element_id
    );
    assert_eq!(
        root_joint.parent.as_ref().unwrap().element.name.as_ref() as &str,
        "Armature"
    );
    assert_eq!(scene.anim_stacks.len(), 1);
    let stack = &scene.anim_stacks[0];
    assert_eq!(stack.element.name.as_ref() as &str, "Bend");
    assert!((stack.time_begin - f64::from(FIRST) / FPS).abs() < 1e-8);
    assert!((stack.time_end - f64::from(FIRST + 2) / FPS).abs() < 1e-8);
    let properties = &stack.layers[0].anim_props;
    assert!(
        !properties
            .iter()
            .any(|p| p.element.element_id == mesh_node.element.element_id)
    );
    assert!(
        !properties
            .iter()
            .any(|p| p.element.element_id == root_joint.element.element_id)
    );
    let rotation = properties
        .iter()
        .find(|p| p.element.element_id == child_joint.element.element_id)
        .unwrap();
    assert_eq!(rotation.prop_name.as_ref() as &str, "Lcl Rotation");
    let z = rotation.anim_value.curves[2].as_ref().unwrap();
    let final_angle = z.keyframes[2].value;
    assert!((final_angle - z.keyframes[0].value - 30.).abs() < 1e-3);
    for frame in 0..3 {
        let eval = ufbx::evaluate_scene(
            &scene,
            &stack.anim,
            f64::from(FIRST + frame as i32) / FPS,
            ufbx::EvaluateOpts {
                evaluate_skinning: true,
                ..Default::default()
            },
        )
        .unwrap();
        check_vertices(&model, &eval, Some(frame));
        let moving = &eval.meshes[1].element.instances[0];
        assert!((moving.node_to_world.m03 - 30. * frame as f64).abs() < 1e-3);
    }

    let imported = read(&bytes).unwrap();
    let mesh = &imported.meshes[0];
    let skin = &imported.skins[mesh.skin.unwrap()];
    assert_eq!(skin.joints[0].name, "Ribbon");
    assert_eq!(skin.joints[1].parent, Some(0));
    assert_eq!(mesh.weights, model.meshes[0].weights);
    for (&actual, &original) in mesh.positions.iter().zip(&model.meshes[0].positions) {
        let actual = skin.transform.transform_point3(Vec3::from_array(actual));
        let expected = model.meshes[0]
            .matrix()
            .transform_point3(Vec3::from_array(original));
        assert!(actual.distance(expected) < 1e-5);
    }
}

#[test]
fn fbx_bone_motion_without_object_motion_creates_stack() {
    let mut model = rigged_model();
    let rig = &mut model.rigs[0];
    rig.frames.fill(rig.world);
    rig.joints[0]
        .frames
        .fill(rig.world * Mat4::from_translation(Vec3::new(0.1, 0.05, -0.2)));
    let [root, tip] = rig.joints.as_mut_slice() else {
        unreachable!()
    };
    for (frame, bend) in tip.frames.iter_mut().zip([0.1, 0.4, 0.8]) {
        *frame = root.pose * Mat4::from_translation(Vec3::Y * 0.6) * Mat4::from_rotation_z(bend);
    }
    model.meshes[0].morphs.clear();
    let scene = ufbx::load_memory(&export(&model), ufbx::LoadOpts::default()).unwrap();
    assert_eq!(scene.anim_stacks.len(), 1);
    let stack = &scene.anim_stacks[0];
    assert_eq!(stack.layers[0].anim_props.len(), 1);
    let prop = &stack.layers[0].anim_props[0];
    assert_eq!(prop.element.name.as_ref() as &str, "Tip");
    assert_eq!(prop.prop_name.as_ref() as &str, "Lcl Rotation");
}

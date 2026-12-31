//! FBX through the vendored writer and the `ufbx` reader. Geometry uses
//! centimetres and Y-up node transforms, and reads back into Z-up metres
//! whatever the file's own axes and units are. Cameras and
//! lights are nodes of their own; motion is one animation stack per
//! animation, keyed or baked once a frame.
use super::model::{
    ArmatureMotion, BoneMotion, Camera, IDENTITY, Joint, Light, LightKind, Material, Mesh, Model,
    Morph, MorphMotion, MorphTarget, Motion, Projection, Rig, Skin, Target, Texture, Weights, matrix,
    rows, take_frames, z_up_to_y_up,
};
use ba_core::dom::{Kind, NativeEngine, ShimError};
use glam::{DMat4, Mat4};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
pub(super) mod takes;
use ufbx_write::{
    AnimLayer, AnimStack, AttributeMapping, BLENDER_COMPAT_CREATOR, BlendChannel, BoneType,
    CoordinateAxes, CoordinateAxis, FBX_VERSION_7400, KEYFRAME_LINEAR, KTIME_SECOND, LightDecay,
    LightType, MaterialType, Matrix, Node, PropType, Scene, SkinningType, TimeMode, Vec2, Vec3, Vec4,
};

#[cfg(test)]
#[path = "fbx_rig_tests.rs"]
mod rig_tests;

fn phong(fbx: &mut Scene, material: &Material) -> Result<ufbx_write::Material, String> {
    let handle = fbx.create_material(MaterialType::FbxPhong, &material.name);
    let id = handle.0;
    let [r, g, b, a] = material.base_color.map(f64::from);
    let [er, eg, eb] = material.emissive.map(f64::from);
    let color = Vec3 { x: r, y: g, z: b };
    let white = Vec3 {
        x: 1.0,
        y: 1.0,
        z: 1.0,
    };
    fbx.set_vec3(id, "DiffuseColor", color)?;
    fbx.set_real(id, "DiffuseFactor", 1.0)?;
    fbx.set_vec3(
        id,
        "EmissiveColor",
        Vec3 {
            x: er,
            y: eg,
            z: eb,
        },
    )?;
    fbx.set_real(id, "EmissiveFactor", 1.0)?;
    fbx.set_vec3(id, "TransparentColor", white)?;
    fbx.set_real(id, "TransparencyFactor", 1.0 - a)?;
    fbx.add_real(id, "Opacity", PropType::Number, a)?;
    // Blender's Phong mapping: shininess from roughness, reflection from metallic.
    let shininess = ((1.0 - f64::from(material.roughness)) * 10.0).powi(2);
    fbx.add_real(id, "Shininess", PropType::Number, shininess)?;
    fbx.set_real(id, "ShininessExponent", shininess)?;
    fbx.set_vec3(id, "ReflectionColor", color)?;
    fbx.set_real(id, "ReflectionFactor", f64::from(material.metallic))?;
    Ok(handle)
}

/// Blender's Z-up metres as FBX's Y-up: (x, y, z) becomes (x, z, -y).
fn y_up(m: Mat4) -> DMat4 {
    z_up_to_y_up().as_dmat4() * m.as_dmat4()
}

/// Translation in centimetres, XYZ Euler rotation in degrees and scale.
fn pose(m: DMat4) -> Option<[Vec3; 3]> {
    let (scale, rotation, translation) = m.to_scale_rotation_translation();
    if !(scale.is_finite() && rotation.is_finite() && translation.is_finite()) {
        return None;
    }
    let (z, y, x) = rotation.normalize().to_euler(glam::EulerRot::ZYX);
    let vec3 = |v: glam::DVec3| Vec3 {
        x: v.x,
        y: v.y,
        z: v.z,
    };
    Some([
        vec3(translation * 100.),
        vec3(glam::DVec3::new(x, y, z).map(f64::to_degrees)),
        vec3(scale),
    ])
}

fn pose_matrix([t, r, s]: [Vec3; 3]) -> DMat4 {
    let rotation = glam::DQuat::from_euler(
        glam::EulerRot::ZYX, r.z.to_radians(), r.y.to_radians(), r.x.to_radians(),
    );
    DMat4::from_scale_rotation_translation(
        glam::DVec3::new(s.x, s.y, s.z), rotation, glam::DVec3::new(t.x, t.y, t.z) / 100.,
    )
}

fn matrix_matches(a: DMat4, b: DMat4) -> bool {
    a.to_cols_array().iter().zip(b.to_cols_array()).all(|(&a, b)| {
        (a - b).abs() <= 1e-6 * a.abs().max(b.abs()).max(1.)
    })
}

/// The centimetre conversion lives above the object hierarchy, just as in Blender's
/// FBX exporter: it scales each root's basis and translation, not its mesh data.
fn object_pose([mut translation, rotation, mut scale]: [Vec3; 3], parented: bool) -> [Vec3; 3] {
    if parented {
        translation.x /= 100.;
        translation.y /= 100.;
        translation.z /= 100.;
    } else {
        scale.x *= 100.;
        scale.y *= 100.;
        scale.z *= 100.;
    }
    [translation, rotation, scale]
}

fn place(fbx: &mut Scene, node: Node, m: DMat4, parented: bool) -> Result<(), String> {
    let trs = pose(m).ok_or("an object has a non-finite transform")?;
    place_pose(fbx, node, object_pose(trs, parented));
    Ok(())
}

fn place_pose(fbx: &mut Scene, node: Node, [translation, rotation, scale]: [Vec3; 3]) {
    fbx.node_set_translation(node, translation);
    fbx.node_set_rotation(node, rotation);
    fbx.node_set_scaling(node, scale);
}

/// An FBX camera looks down its +X and a light down its -Y, where Blender's
/// look down -Z.
fn camera_axes() -> DMat4 {
    DMat4::from_rotation_y(std::f64::consts::FRAC_PI_2)
}

fn light_axes() -> DMat4 {
    DMat4::from_rotation_x(std::f64::consts::FRAC_PI_2)
}

const MM_TO_INCH: f64 = 1.0 / 25.4;
/// The film a camera is written with, in millimetres.
const FILM: (f64, f64) = (36., 24.);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CameraOptics {
    pub(super) lens: f64,
    pub(super) sensor: [f64; 2],
    resolution: [f64; 2],
    pixel_aspect: f64,
    ortho_scale: f64,
}

fn write_camera(
    fbx: &mut Scene, camera: &Camera, transform: DMat4, parented: bool,
    optics: Option<CameraOptics>,
) -> Result<(Node, ufbx_write::Camera), String> {
    let node = fbx.create_node(&camera.name);
    place(fbx, node, transform, parented)?;
    let attribute = fbx.create_camera(node, &camera.name);
    let id = attribute.0;
    let [sensor_x, sensor_y] = optics.map_or([FILM.0, FILM.1], |o| o.sensor);
    let [width, height] = optics.map_or([FILM.0, FILM.1], |o| o.resolution);
    fbx.set_real(id, "FilmWidth", sensor_x * MM_TO_INCH)?;
    fbx.set_real(id, "FilmHeight", sensor_y * MM_TO_INCH)?;
    fbx.set_real(id, "FilmAspectRatio", sensor_x / sensor_y)?;
    fbx.set_int(id, "AspectRatioMode", 2)?;
    fbx.set_real(id, "AspectWidth", width)?;
    fbx.set_real(id, "AspectHeight", height)?;
    fbx.set_real(id, "PixelAspectRatio", optics.map_or(1., |o| o.pixel_aspect))?;
    fbx.set_int(id, "ApertureMode", 3)?;
    fbx.set_int(id, "GateFit", 2)?;
    let ortho_scale = optics.map_or_else(|| match camera.projection {
        Projection::Perspective { .. } => 6.,
        Projection::Orthographic { xmag, ymag } => 2. * f64::from(xmag.max(ymag)),
    }, |o| o.ortho_scale);
    fbx.set_real(id, "OrthoZoom", ortho_scale)?;
    match camera.projection {
        Projection::Perspective { yfov } => {
            // The lens that sees `yfov` over the film's height.
            let lens = optics.map_or_else(|| sensor_y * 0.5 / (f64::from(yfov) * 0.5).tan(), |o| o.lens);
            let angle = |sensor: f64| (2. * (sensor / (2. * lens)).atan()).to_degrees();
            fbx.set_int(id, "CameraProjectionType", 0)?;
            fbx.set_real(id, "FocalLength", lens)?;
            fbx.set_real(id, "FieldOfView", angle(sensor_x))?;
            fbx.set_real(id, "FieldOfViewX", angle(sensor_x))?;
            fbx.set_real(id, "FieldOfViewY", angle(sensor_y))?;
        }
        Projection::Orthographic { .. } => {
            fbx.set_int(id, "CameraProjectionType", 1)?;
            fbx.set_real(id, "FocalLength", optics.map_or(50., |o| o.lens))?;
        }
    }
    fbx.set_real(id, "NearPlane", f64::from(camera.near) * 100.)?;
    if let Some(far) = camera.far {
        fbx.set_real(id, "FarPlane", f64::from(far) * 100.)?;
    }
    Ok((node, attribute))
}

/// Watts over 4π steradians, or over a square metre for a sun, at 683 lm/W.
fn watts(light: &Light) -> f64 {
    let sphere = if light.kind == LightKind::Sun {
        1.
    } else {
        4. * std::f64::consts::PI
    };
    f64::from(light.intensity) * sphere / 683.
}

fn write_light(fbx: &mut Scene, light: &Light, transform: DMat4, parented: bool) -> Result<Node, String> {
    let node = fbx.create_node(&light.name);
    place(fbx, node, transform, parented)?;
    let handle = fbx.create_light(node, &light.name);
    fbx.light_set_type(
        handle,
        match light.kind {
            LightKind::Point => LightType::Point,
            LightKind::Sun => LightType::Directional,
            LightKind::Spot { .. } => LightType::Spot,
            LightKind::Area => LightType::Area,
        },
    );
    let [r, g, b] = light.color.map(f64::from);
    fbx.light_set_color(handle, Vec3 { x: r, y: g, z: b });
    // Blender's convention: a watt is 100 units of FBX intensity.
    fbx.light_set_intensity(handle, watts(light) * 100.);
    fbx.light_set_decay(handle, LightDecay::Quadratic);
    if let LightKind::Spot { inner, outer } = light.kind {
        fbx.light_set_outer_angle(handle, f64::from(outer * 2.).to_degrees());
        fbx.light_set_inner_angle(handle, f64::from(inner * 2.).to_degrees());
    }
    Ok(node)
}

struct JointNode {
    node: Node,
    bind: Matrix,
    inverse_bind: DMat4,
}

struct RigNodes {
    armature: Node,
    joints: Vec<JointNode>,
}

/// World-space bind matrix after the unit conversion at the hierarchy root.
fn file_bind(m: Mat4) -> DMat4 {
    DMat4::from_scale(glam::DVec3::splat(100.)) * y_up(m)
}

fn rig_pose(m: DMat4) -> Result<[Vec3; 3], String> {
    let [x, y, z] = [m.x_axis, m.y_axis, m.z_axis].map(|v| v.truncate().normalize_or_zero());
    if x == glam::DVec3::ZERO
        || y == glam::DVec3::ZERO
        || z == glam::DVec3::ZERO
        || x.dot(y).abs().max(y.dot(z).abs()).max(z.dot(x).abs()) > 1e-5
    {
        return Err("an FBX rig node has a singular or sheared local transform".into());
    }
    pose(m).ok_or_else(|| "an FBX rig node has a non-finite transform".into())
}

fn joint_local(parent: Mat4, world: Mat4) -> DMat4 {
    parent.as_dmat4().inverse() * world.as_dmat4()
}

fn write_rig(fbx: &mut Scene, rig: &Rig, add_leaf_bones: bool) -> Result<RigNodes, String> {
    let armature = fbx.create_node(&rig.name);
    place_pose(fbx, armature, object_pose(rig_pose(y_up(rig.world))?, false));
    let mut joints: Vec<JointNode> = Vec::with_capacity(rig.joints.len());
    for joint in &rig.joints {
        let (parent, parent_world) = if let Some(index) = joint.parent {
            let parent = joints
                .get(index)
                .ok_or("an FBX joint precedes its parent")?;
            (parent.node, rig.joints[index].pose)
        } else {
            (armature, rig.world)
        };
        let node = fbx.create_node(&joint.name);
        fbx.node_set_parent(node, parent);
        // Blender's default FBX basis is +Y along the bone and +X secondary.
        fbx.create_bone(BoneType::LimbNode, node, &joint.name);
        place_pose(fbx, node, object_pose(rig_pose(joint_local(parent_world, joint.pose))?, true));
        let bind = file_bind(joint.rest);
        if !bind.is_finite() || bind.determinant() == 0. {
            return Err(format!(
                "the FBX bind transform of '{}' is not invertible",
                joint.name
            ));
        }
        joints.push(JointNode {
            node,
            bind: Matrix {
                m: bind.to_cols_array(),
            },
            inverse_bind: bind.inverse(),
        });
    }
    if add_leaf_bones {
        let mut terminal = vec![true; joints.len()];
        for parent in rig.joints.iter().filter_map(|joint| joint.parent) {
            terminal[parent] = false;
        }
        for ((joint, parent), leaf) in rig.joints.iter().zip(&joints).zip(terminal) {
            if !leaf {
                continue;
            }
            let name = format!("{}_end", joint.name);
            let node = fbx.create_node(&name);
            fbx.node_set_parent(node, parent.node);
            fbx.create_bone(BoneType::LimbNode, node, &name);
            fbx.node_set_translation(node, Vec3 { x: 0., y: f64::from(joint.length), z: 0. });
        }
    }
    Ok(RigNodes { armature, joints })
}

fn write_skin(
    fbx: &mut Scene,
    mesh: &Mesh,
    data: ufbx_write::Mesh,
    node: Node,
    rig: &Rig,
    nodes: &RigNodes,
) -> Result<(), String> {
    let mut held = vec![(Vec::new(), Vec::new()); nodes.joints.len()];
    for (vertex, weights) in mesh.weights.iter().enumerate() {
        for &(joint, weight) in weights {
            if weight <= 0. {
                continue;
            }
            let (indices, values) = held
                .get_mut(joint as usize)
                .ok_or_else(|| format!("the skin of '{}' weights an unknown joint", mesh.name))?;
            indices.push(vertex as i32);
            values.push(f64::from(weight));
        }
    }
    let skin = fbx.create_skin_deformer(data, "");
    fbx.skin_deformer_set_skinning_type(skin, SkinningType::Linear);
    let mesh_matrix = file_bind(mesh.matrix());
    let mesh_bind = Matrix { m: mesh_matrix.to_cols_array() };
    fbx.skin_deformer_set_mesh_bind_transform(skin, mesh_bind);
    let bind_pose = fbx.create_bind_pose("BindPose");
    fbx.bind_pose_add_node(bind_pose, node, mesh_bind);
    fbx.bind_pose_add_node(
        bind_pose,
        nodes.armature,
        Matrix {
            m: file_bind(rig.world).to_cols_array(),
        },
    );
    for ((joint, bone), (indices, weights)) in rig.joints.iter().zip(&nodes.joints).zip(held) {
        fbx.bind_pose_add_node(bind_pose, bone.node, bone.bind);
        if indices.is_empty() {
            continue;
        }
        let cluster = fbx.create_skin_cluster(skin, bone.node, &joint.name);
        fbx.skin_cluster_set_weights(cluster, &indices, &weights)?;
        // FBX stores Transform as inverse(TransformLink) * mesh bind.
        fbx.skin_cluster_set_transform(cluster, Matrix { m: (bone.inverse_bind * mesh_matrix).to_cols_array() });
        fbx.skin_cluster_set_link_transform(cluster, bone.bind);
    }
    fbx.skin_deformer_set_bind_pose(skin, bind_pose);
    Ok(())
}

fn write_morphs<'a>(
    fbx: &mut Scene,
    mesh: &'a Mesh,
    data: ufbx_write::Mesh,
    to_centimetres: Mat4,
    has_takes: bool,
    animated: &mut Vec<(BlendChannel, &'a Morph)>,
) -> Result<(), String> {
    if mesh.morphs.is_empty() {
        return Ok(());
    }
    let deformer = fbx.create_blend_deformer(data, "");
    let transform = to_centimetres;
    let (mut indices, mut offsets) = (Vec::new(), Vec::new());
    for morph in &mesh.morphs {
        indices.clear();
        offsets.clear();
        for (vertex, &offset) in morph.offsets.iter().enumerate() {
            if offset == [0.; 3] {
                continue;
            }
            let [x, y, z] = transform
                .transform_vector3(glam::Vec3::from_array(offset))
                .to_array()
                .map(f64::from);
            indices.push(vertex as i32);
            offsets.push(Vec3 { x, y, z });
        }
        // An empty shape cannot be read by some FBX importers.
        if indices.is_empty() {
            indices.push(0);
            offsets.push(Vec3::default());
        }
        let channel = fbx.create_blend_channel(deformer, &morph.name);
        let shape = fbx.create_blend_shape(&morph.name);
        fbx.blend_shape_set_offsets(shape, &indices, &offsets)?;
        fbx.blend_channel_set_shape(channel, shape);
        fbx.blend_channel_set_weight(channel, f64::from(morph.weight) * 100.);
        if has_takes || !morph.weights.is_empty() {
            animated.push((channel, morph));
        }
    }
    Ok(())
}

struct Timeline<'a> {
    name: &'a str,
    layer_name: &'a str,
    fps: f64,
    begin: f64,
    end: f64,
    stack: Option<(AnimStack, AnimLayer)>,
}

impl Timeline<'_> {
    fn ticks(&self, frame: f64) -> i64 {
        (frame / self.fps * KTIME_SECOND as f64).round() as i64
    }

    fn layer(&mut self, fbx: &mut Scene, first: i32, count: usize) -> AnimLayer {
        let first = f64::from(first);
        self.begin = self.begin.min(first);
        self.end = self.end.max(first + count.saturating_sub(1) as f64);
        self.stack
            .get_or_insert_with(|| {
                let stack = fbx.create_anim_stack(self.name);
                (stack, fbx.create_anim_layer(stack, self.layer_name))
            })
            .1
    }
}

fn unroll(before: Vec3, angle: Vec3) -> Vec3 {
    let near = |angle: f64, before: f64| angle - ((angle - before) / 360.).round() * 360.;
    Vec3 {
        x: near(angle.x, before.x),
        y: near(angle.y, before.y),
        z: near(angle.z, before.z),
    }
}

fn write_node_motion(
    fbx: &mut Scene,
    timeline: &mut Timeline<'_>,
    node: Node,
    first: i32,
    poses: &[[Vec3; 3]],
    current: Option<[Vec3; 3]>,
) -> Result<(), String> {
    let mut layer = None;
    for (channel, epsilon) in [1e-4, 1e-4, 1e-6].into_iter().enumerate() {
        if let Some(current) = current {
            let differs = |a: Vec3, b: Vec3| {
                (a.x - b.x)
                    .abs()
                    .max((a.y - b.y).abs())
                    .max((a.z - b.z).abs())
                    > epsilon
            };
            let Some(start) = poses.first() else { break };
            let mut fallback = current[channel];
            if channel == 1 {
                fallback = unroll(start[channel], fallback);
            }
            if !differs(start[channel], fallback)
                && !poses
                    .iter()
                    .any(|pose| {
                        let value = if channel == 1 { unroll(start[channel], pose[channel]) } else { pose[channel] };
                        differs(value, start[channel])
                    })
            {
                continue;
            }
        }
        let layer = *layer.get_or_insert_with(|| timeline.layer(fbx, first, poses.len()));
        let prop = match channel {
            0 => fbx.node_animate_translation(node, layer)?,
            1 => fbx.node_animate_rotation(node, layer)?,
            _ => fbx.node_animate_scaling(node, layer)?,
        };
        let mut previous = None;
        for (offset, pose) in poses.iter().enumerate() {
            let time = timeline.ticks(f64::from(first) + offset as f64);
            let mut value = pose[channel];
            if channel == 1 {
                value = previous.map_or(value, |before| unroll(before, value));
                previous = Some(value);
            }
            fbx.anim_add_keyframe_vec3(prop, time, value, KEYFRAME_LINEAR);
        }
        fbx.anim_finish_keyframes(prop);
    }
    Ok(())
}

fn write_rig_motions(
    fbx: &mut Scene,
    timeline: &mut Timeline<'_>,
    rigs: &[Rig],
    nodes: &[RigNodes],
    morphs: &[(BlendChannel, &Morph)],
    (first, last): (i32, i32),
) -> Result<(), String> {
    if last < first {
        return Err("the FBX rig frame range is reversed".into());
    }
    let count = (i64::from(last) - i64::from(first) + 1) as usize;
    let check_count = |len| {
        if len != 0 && len != count {
            return Err("the FBX rig animation sample count does not match its frame range");
        }
        Ok(())
    };
    for (rig, nodes) in rigs.iter().zip(nodes) {
        check_count(rig.frames.len())?;
        if !rig.frames.is_empty() {
            let poses: Vec<_> = rig
                .frames
                .iter()
                .map(|&m| rig_pose(y_up(m)).map(|trs| object_pose(trs, false)))
                .collect::<Result<_, _>>()?;
            write_node_motion(
                fbx,
                timeline,
                nodes.armature,
                first,
                &poses,
                Some(object_pose(rig_pose(y_up(rig.world))?, false)),
            )?;
        }
        for (joint, node) in rig.joints.iter().zip(&nodes.joints) {
            check_count(joint.frames.len())?;
            if joint.frames.is_empty() {
                continue;
            }
            let (parent_pose, parent_frames) =
                joint.parent.map_or((rig.world, &rig.frames), |index| {
                    let parent = &rig.joints[index];
                    (parent.pose, &parent.frames)
                });
            let poses: Vec<_> = joint
                .frames
                .iter()
                .enumerate()
                .map(|(offset, &world)| {
                    let parent = parent_frames.get(offset).copied().unwrap_or(parent_pose);
                    rig_pose(joint_local(parent, world)).map(|trs| object_pose(trs, true))
                })
                .collect::<Result<_, _>>()?;
            let current = object_pose(rig_pose(joint_local(parent_pose, joint.pose))?, true);
            write_node_motion(fbx, timeline, node.node, first, &poses, Some(current))?;
        }
    }
    for &(channel, morph) in morphs {
        check_count(morph.weights.len())?;
        if morph.weights.iter().all(|&weight| weight == morph.weight) {
            continue;
        }
        let layer = timeline.layer(fbx, first, count);
        let prop = fbx.animate_prop(channel.0, "DeformPercent", layer)?;
        for (offset, &weight) in morph.weights.iter().enumerate() {
            let time = timeline.ticks(f64::from(first) + offset as f64);
            fbx.anim_add_keyframe_real(prop, time, f64::from(weight) * 100., KEYFRAME_LINEAR);
        }
        fbx.anim_finish_keyframes(prop);
    }
    Ok(())
}

/// Key each moved node once a frame, one animation stack per animation.
fn write_motions(
    fbx: &mut Scene,
    model: &Model,
    nodes: &HashMap<Target, Node>,
    residuals: &HashMap<Target, DMat4>,
    empties: &[Node],
    rig_nodes: &[RigNodes],
    morphs: &[(BlendChannel, &Morph)],
    fps: f64,
) -> Result<(), String> {
    let animation_count = model
        .animations
        .len()
        .max(usize::from(model.rig_frames.is_some()));
    for index in 0..animation_count {
        let mut timeline = Timeline {
            layer_name: "Layer",
            name: model
                .animations
                .get(index)
                .map(String::as_str)
                .unwrap_or("Scene"),
            fps,
            begin: f64::INFINITY,
            end: f64::NEG_INFINITY,
            stack: None,
        };
        for motion in model
            .motions
            .iter()
            .filter(|motion| motion.animation == index)
        {
            let Some(&node) = nodes.get(&motion.target) else {
                continue;
            };
            let frame_matrix = |transform| object_transform(model, motion.target, transform);
            let residual = residuals.get(&motion.target).copied().unwrap_or(DMat4::IDENTITY);
            let inverse = residual.inverse();
            let poses: Vec<_> = motion
                .transforms
                .iter()
                .map(|transform| {
                    let original = frame_matrix(transform);
                    let trs = pose(original * inverse)
                        .ok_or("an animated object has a singular or non-finite transform")?;
                    if matches!(motion.target, Target::Mesh(_)) && !matrix_matches(pose_matrix(trs) * residual, original) {
                        return Err("an animated mesh has changing shear that FBX cannot store as node transform keys");
                    }
                    Ok(object_pose(trs, has_parent(model, motion.target)))
                })
                .collect::<Result<_, _>>()?;
            write_node_motion(fbx, &mut timeline, node, motion.first_frame, &poses, None)?;
        }
        for (empty, &node) in model.import_parents.iter().zip(empties) {
            let convert = |local: Mat4| if empty.parent.is_some() { local.as_dmat4() } else { y_up(local) };
            for motion in empty.motions.iter().filter(|motion| motion.animation == index) {
                let poses: Vec<_> = motion.transforms.iter().map(|transform| {
                    let transform = convert(matrix(transform));
                    pose(transform).filter(|&p| matrix_matches(pose_matrix(p), transform))
                        .map(|trs| object_pose(trs, empty.parent.is_some()))
                        .ok_or("an animated FBX empty has a singular or sheared transform")
                }).collect::<Result<_, _>>()?;
                let current = pose(convert(empty.transform)).map(|trs| object_pose(trs, empty.parent.is_some()));
                write_node_motion(fbx, &mut timeline, node, motion.first_frame, &poses, current)?;
            }
        }
        if index == 0 {
            if let Some(frames) = model.rig_frames {
                write_rig_motions(fbx, &mut timeline, &model.rigs, rig_nodes, morphs, frames)?;
            }
        }
        if let Some((stack, _)) = timeline.stack {
            fbx.anim_stack_set_time_range(
                stack,
                timeline.ticks(timeline.begin),
                timeline.ticks(timeline.end),
            );
            if index == 0 {
                fbx.set_active_anim_stack(stack);
            }
        }
    }
    Ok(())
}
pub(super) fn texture_name(texture: &Texture) -> String {
    let extension = image::guess_format(&texture.bytes).ok()
        .and_then(|format| format.extensions_str().first().copied()).unwrap_or("png");
    let name = texture.name.rsplit(['/', '\\']).next().unwrap_or(&texture.name);
    let name: String = name.chars().map(|c| {
        if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c }
    }).collect();
    let name = name.trim_matches([' ', '.']);
    let name = if name.is_empty() { "Image" } else { name };
    if name.rsplit_once('.').is_some_and(|(_, tail)| tail.eq_ignore_ascii_case(extension)) {
        name.to_owned()
    } else {
        format!("{name}.{extension}")
    }
}

fn has_parent(model: &Model, target: Target) -> bool {
    model.fbx_parents.contains_key(&target) || model.fbx_rig_parents.contains_key(&target)
}

fn object_transform(model: &Model, target: Target, transform: &[f32; 12]) -> DMat4 {
    let m = matrix(transform);
    let m = if has_parent(model, target) { m.as_dmat4() } else { y_up(m) };
    match target {
        Target::Mesh(_) => m,
        Target::Camera(_) => m * camera_axes(),
        Target::Light(_) => m * light_axes(),
    }
}

fn object_transform_mut(model: &mut Model, target: Target) -> &mut [f32; 12] {
    match target {
        Target::Mesh(index) => &mut model.meshes[index].transform,
        Target::Camera(index) => &mut model.cameras[index].transform,
        Target::Light(index) => &mut model.lights[index].transform,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RigParent {
    rig: usize,
    joint: Option<usize>,
    correction: Mat4,
}

pub(super) fn collect_rig_children(
    engine: &NativeEngine,
    model: &mut Model,
    mesh_names: &[String],
    samples: &[super::animation::Frame],
) -> Result<(), ShimError> {
    if model.rigs.is_empty() {
        return Ok(());
    }
    let rigs = model.rigs.iter().enumerate().filter_map(|(i, rig)| {
        Some((engine.find(Kind::Object, &rig.name).ok()?, i))
    }).collect::<HashMap<_, _>>();
    let targets = mesh_names.iter().enumerate().filter(|&(i, _)| model.meshes[i].rig.is_none())
        .map(|(i, name)| (Target::Mesh(i), name))
        .chain(model.cameras.iter().enumerate().map(|(i, camera)| (Target::Camera(i), &camera.name)))
        .chain(model.lights.iter().enumerate().map(|(i, light)| (Target::Light(i), &light.name)));
    let mut children = Vec::new();
    for (target, name) in targets {
        let Ok(object) = engine.find(Kind::Object, name) else { continue };
        let Some(armature) = engine.ptr(object, "parent")? else { continue };
        let Some(&rig) = rigs.get(&armature) else { continue };
        let (joint, correction) = if engine.get_json(object, "parent_type")? == "BONE" {
            let bone = engine.get_json(object, "parent_bone")?;
            let Some(joint) = model.rigs[rig].joints.iter().position(|joint| bone == joint.name) else { continue };
            let info = &model.rigs[rig].joints[joint];
            let file = engine.document();
            let record = engine.value(object)?;
            let subversion = file.ids("GLOB").next().map_or(0, |v| v.int("subversion"));
            let current = if (file.header().version, subversion) >= (502, 35)
                && record.field("parent_bone_head_tail_factor").is_some()
            {
                record.float("parent_bone_head_tail_factor")
            } else {
                1.
            };
            let armature_data = engine.value(armature)?.ptr("data");
            let relative = file.armatures().find(|arm| arm.old == armature_data)
                .and_then(|arm| arm.bones.into_iter().find(|b| b.name == info.name))
                .filter(|b| b.flag & (1 << 23) != 0);
            // Blender's FBX exporter always adds the rest bone length to the
            // object matrix already expressed relative to the actual parent.
            let translate = |y| Mat4::from_translation(glam::Vec3::new(0., y, 0.));
            let correction = relative.map_or_else(
                || translate(info.length * (1. - current)),
                |bone| translate(info.length) * Mat4::from_cols_array_2d(&bone.rest),
            );
            (Some(joint), correction)
        } else {
            (None, Mat4::IDENTITY)
        };
        children.push((target, engine.object_entity_id(name), RigParent { rig, joint, correction }));
    }
    for (target, child, binding) in children {
        let world = *object_transform_mut(model, target);
        let armature = &model.rigs[binding.rig];
        let (parent, frames) = binding.joint.map_or((armature.world, &armature.frames), |joint| {
            let joint = &armature.joints[joint];
            (joint.pose, &joint.frames)
        });
        let relative = |transform, parent: Mat4| {
            let local = binding.correction.as_dmat4() * joint_local(parent, matrix(transform));
            local.is_finite().then(|| rows(local.as_mat4()))
                .ok_or_else(|| ShimError::value("an FBX armature parent has a singular transform"))
        };
        let local = relative(&world, parent)?;
        if let Some((first_frame, _)) = model.rig_frames {
            let transforms = samples.iter().enumerate().map(|(offset, frame)| {
                let transform = child.and_then(|id| frame.transforms.get(&id)).unwrap_or(&world);
                relative(transform, frames.get(offset).copied().unwrap_or(parent))
            }).collect::<Result<Vec<_>, _>>()?;
            model.motions.retain(|motion| motion.target != target);
            if transforms.iter().any(|transform| !matrix_matches(matrix(transform).as_dmat4(), matrix(&local).as_dmat4())) {
                if model.animations.is_empty() {
                    model.animations.push(engine.value(engine.active_scene()?)?.id_name().to_owned());
                }
                model.motions.push(Motion { animation: 0, target, first_frame, transforms });
            }
        }
        *object_transform_mut(model, target) = local;
        model.fbx_rig_parents.insert(target, binding);
    }
    Ok(())
}

/// Keep empty ancestors of exported objects, including ancestors outside the selection.
pub(super) fn collect_empty_hierarchy(
    engine: &NativeEngine,
    model: &mut Model,
    mesh_names: &[String],
    wanted: Option<&HashSet<String>>,
    samples: &[super::animation::Frame],
) -> Result<(), ShimError> {
    let scene = engine.active_scene()?;
    let number = |object, property, default| {
        engine.get_json(object, property).ok().and_then(|v| v.as_f64()).unwrap_or(default)
    };
    let resolution = [number(scene, "render.resolution_x", 1920.), number(scene, "render.resolution_y", 1080.)];
    let pixel_aspect = number(scene, "render.pixel_aspect_x", 1.) / number(scene, "render.pixel_aspect_y", 1.);
    let snapshot = engine.snapshot();
    for camera in &model.cameras {
        let object = engine.find(Kind::Object, &camera.name)?;
        let data = engine.ptr(object, "data")?.ok_or_else(|| ShimError::missing("FBX camera data"))?;
        let evaluated = engine.object_entity_id(&camera.name).and_then(|id| snapshot.camera(id));
        model.fbx_camera_optics.push(CameraOptics {
            lens: evaluated.map_or_else(|| number(data, "lens", 50.), |camera| camera.lens_mm.into()),
            sensor: [number(data, "sensor_width", 36.), number(data, "sensor_height", 24.)],
            resolution, pixel_aspect,
            ortho_scale: number(data, "ortho_scale", 6.),
        });
    }
    let mut sources = Vec::new();
    let mut indices = HashMap::new();
    for object in engine.items(Kind::Object) {
        if engine.ptr(object, "data")?.is_some() {
            continue;
        }
        let value = engine.value(object)?;
        let name = value.id_name();
        if let Some(id) = engine.object_entity_id(name)
            && let Some(entity) = snapshot.entity(id)
        {
            indices.insert(object, sources.len());
            sources.push((object, name.to_owned(), id, entity.transform));
        }
    }
    if sources.is_empty() {
        return Ok(());
    }

    let parents: Vec<_> = sources.iter().map(|&(object, ..)| {
        Ok(engine.ptr(object, "parent")?.and_then(|p| indices.get(&p).copied()))
    }).collect::<Result<_, ShimError>>()?;
    let parent_inverse = |transform: &[f32; 12]| {
        let inverse = matrix(transform).as_dmat4().inverse();
        if !inverse.is_finite() {
            return Err(ShimError::value("an FBX empty parent has a singular transform"));
        }
        Ok(inverse)
    };
    let relative = |transform: &[f32; 12], parent: Option<&[f32; 12]>| {
        if let Some(parent) = parent {
            Ok(rows((parent_inverse(parent)? * matrix(transform).as_dmat4()).as_mat4()))
        } else {
            Ok(*transform)
        }
    };
    let mut local = Vec::with_capacity(sources.len());
    for (index, (_, _, _, world)) in sources.iter().enumerate() {
        local.push(matrix(&relative(world, parents[index].map(|p| &sources[p].3))?));
    }
    let targets = mesh_names.iter().enumerate().filter(|&(i, _)| model.meshes[i].rig.is_none())
        .map(|(i, name)| (Target::Mesh(i), name))
        .chain(model.cameras.iter().enumerate().map(|(i, c)| (Target::Camera(i), &c.name)))
        .chain(model.lights.iter().enumerate().map(|(i, l)| (Target::Light(i), &l.name)));
    let mut children = Vec::new();
    for (target, name) in targets {
        if let Ok(object) = engine.find(Kind::Object, name)
            && let Some(parent) = engine.ptr(object, "parent")?.and_then(|p| indices.get(&p).copied())
        {
            children.push((target, engine.object_entity_id(name), parent, [0.; 12]));
        }
    }
    let mut mapping = BTreeMap::new();
    let read = |index: usize| (sources[index].1.clone(), local[index], parents[index]);
    for (index, (_, name, _, _)) in sources.iter().enumerate() {
        if wanted.is_none_or(|names| names.contains(name)) {
            model.import_parent(index, &mut mapping, read);
        }
    }
    for (target, _, source, world) in &mut children {
        let parent = model.import_parent(*source, &mut mapping, read);
        model.fbx_parents.insert(*target, parent);
        let transform = object_transform_mut(model, *target);
        *world = *transform;
        *transform = relative(transform, Some(&sources[*source].3))?;
    }
    let Some((first_frame, _)) = model.rig_frames else { return Ok(()) };
    let still = |frames: &[[f32; 12]]| frames.first().is_none_or(|first| {
        frames.iter().all(|frame| matrix_matches(matrix(first).as_dmat4(), matrix(frame).as_dmat4()))
    });
    let frames = |child: Option<ba_scene_graph::Id>, world: &[f32; 12], parent: Option<usize>| {
        samples.iter().map(|frame| {
            let parent = parent.map(|p| frame.transforms.get(&sources[p].2).unwrap_or(&sources[p].3));
            let world = child.and_then(|id| frame.transforms.get(&id)).unwrap_or(world);
            relative(world, parent)
        }).collect::<Result<Vec<_>, ShimError>>()
    };
    for (&source, &index) in &mapping {
        let transforms = frames(Some(sources[source].2), &sources[source].3, parents[source])?;
        if !still(&transforms) {
            model.import_parents[index].motions.push(ArmatureMotion { animation: 0, first_frame, transforms });
        }
    }
    model.motions.retain(|motion| !model.fbx_parents.contains_key(&motion.target));
    for (target, child, parent, world) in children {
        let transforms = frames(child, &world, Some(parent))?;
        if !still(&transforms) {
            model.motions.push(Motion { animation: 0, target, first_frame, transforms });
        }
    }
    if model.motions.is_empty() && model.import_parents.iter().all(|node| node.motions.is_empty()) {
        model.animations.clear();
    } else if model.animations.is_empty() {
        model.animations.push("Animation".into());
    }
    Ok(())
}

/// Write the model as FBX and return the file's size in bytes.
pub fn write(model: &Model, path: &Path) -> Result<u64, String> {
    write_at(model, path, 24.)
}

/// [`write`], with the frame rate the model's motions are keyed at.
pub fn write_at(model: &Model, path: &Path, fps: f64) -> Result<u64, String> {
    write_at_with_textures(model, path, fps, &[])
}

pub(super) fn write_at_with_textures(
    model: &Model, path: &Path, fps: f64, files: &[Option<String>],
) -> Result<u64, String> {
    if !(fps.is_finite() && fps > 0.) {
        return Err("the frame rate is not positive".into());
    }
    let mut fbx = Scene::new(true)?;
    fbx.set_coordinate_axes(CoordinateAxes {
        right: CoordinateAxis::PositiveX,
        up: CoordinateAxis::PositiveY,
        front: CoordinateAxis::PositiveZ,
    });
    fbx.set_unit_scale_factor(1.0);
    let time_mode = if (fps - 24.0).abs() < 1e-3 {
        TimeMode::Fps24
    } else if (fps - 25.0).abs() < 1e-3 {
        TimeMode::Pal
    } else if (fps - 30.0).abs() < 1e-3 {
        TimeMode::Fps30
    } else if (fps - 60.0).abs() < 1e-3 {
        TimeMode::Fps60
    } else {
        TimeMode::Custom
    };
    fbx.set_time_mode(time_mode);
    if matches!(time_mode, TimeMode::Custom) {
        fbx.set_custom_frame_rate(fps);
    }
    fbx.set_save_info("", "Baku", "Baku", "5.3.0")?;
    let mut videos = Vec::with_capacity(model.textures.len());
    for (i, texture) in model.textures.iter().enumerate() {
        let external = files.get(i).and_then(Option::as_deref);
        let embedded_name;
        let file = if let Some(external) = external {
            external
        } else {
            embedded_name = texture_name(texture);
            &embedded_name
        };
        let video = fbx.create_video(&texture.name);
        fbx.video_set_filename(video, file);
        fbx.video_set_relative_filename(video, file);
        if external.is_none() {
            fbx.video_set_content(video, &texture.bytes);
        }
        videos.push((video, file.to_owned()));
    }
    let mut materials = Vec::with_capacity(model.materials.len());
    for material in &model.materials {
        let handle = phong(&mut fbx, material)?;
        for (property, image) in [
            ("DiffuseColor", material.texture),
            ("NormalMap", material.normal_texture),
            ("EmissiveColor", material.emissive_texture),
        ] {
            let Some((video, file)) = image.and_then(|index| videos.get(index)) else {
                continue;
            };
            let texture = fbx.create_texture(&format!("{}_{property}", material.name));
            fbx.texture_set_video(texture, *video);
            fbx.texture_set_filename(texture, file);
            fbx.texture_set_relative_filename(texture, file);
            if let Some(&[offset, rotation, scale]) = material.fbx_texture_mapping.get(property) {
                let vec3 = |[x, y, z]: [f32; 3]| Vec3 { x: x.into(), y: y.into(), z: z.into() };
                fbx.set_vec3(texture.0, "Translation", vec3(offset))?;
                fbx.set_vec3(texture.0, "Rotation", vec3(rotation.map(|axis| -axis)))?;
                fbx.set_vec3(texture.0, "Scaling", vec3(scale.map(|axis| if axis == 0. { 1. } else { axis.recip() })))?;
            }
            fbx.material_set_texture(handle, property, texture);
        }
        materials.push(handle);
    }
    // Faces without a material share one neutral material where others have one.
    let mut neutral = None;
    let mut nodes: HashMap<Target, Node> = HashMap::new();
    let mut residuals = HashMap::new();
    let mut empties = Vec::with_capacity(model.import_parents.len());
    for empty in &model.import_parents {
        let node = fbx.create_node(&empty.name);
        let transform = if let Some(parent) = empty.parent {
            fbx.node_set_parent(node, empties[parent]);
            empty.transform.as_dmat4()
        } else {
            y_up(empty.transform)
        };
        let trs = pose(transform).filter(|&p| matrix_matches(pose_matrix(p), transform))
            .ok_or_else(|| format!("FBX empty '{}' has a singular or sheared transform", empty.name))?;
        place_pose(&mut fbx, node, object_pose(trs, empty.parent.is_some()));
        empties.push(node);
    }
    let rig_nodes = model
        .rigs
        .iter()
        .map(|rig| write_rig(&mut fbx, rig, model.fbx_add_leaf_bones))
        .collect::<Result<Vec<_>, _>>()?;
    let mut morphs = Vec::new();
    for (index, source) in model.meshes.iter().enumerate() {
        if source.face_count() == 0 {
            continue;
        }
        let mut mesh = Mesh {
            positions: source.positions.clone(),
            face_offsets: source.face_offsets.clone(),
            corners: source.corners.clone(),
            normals: source.normals.clone(),
            uvs: source.uvs.clone(),
            extra_uvs: source.extra_uvs.clone(),
            colors: source.colors.clone(),
            ..Mesh::named("")
        };
        let node = fbx.create_node(&source.name);
        let geometry_transform = if source.rig.is_some() {
            let world = y_up(source.matrix());
            place_pose(&mut fbx, node, object_pose(rig_pose(world)?, false));
            Mat4::IDENTITY
        } else {
            let target = Target::Mesh(index);
            let parented = has_parent(model, target);
            let world = object_transform(model, target, &source.transform);
            if !world.is_finite() {
                return Err(format!("mesh '{}' has a non-finite transform", source.name));
            }
            let residual = if let Some(trs) = pose(world) {
                let reconstructed = pose_matrix(trs);
                place_pose(&mut fbx, node, object_pose(trs, parented));
                if matrix_matches(reconstructed, world) { DMat4::IDENTITY }
                else { reconstructed.inverse() * world }
            } else {
                // A singular static transform can still be baked into the polygon data.
                place(&mut fbx, node, DMat4::IDENTITY, parented)?;
                world
            };
            if residual != DMat4::IDENTITY {
                residuals.insert(Target::Mesh(index), residual);
            }
            residual.as_mat4()
        };
        mesh.apply(geometry_transform);
        let data = fbx.create_mesh(&source.name);
        let vec3 = |p: &[f32; 3]| Vec3 {
            x: f64::from(p[0]),
            y: f64::from(p[1]),
            z: f64::from(p[2]),
        };
        fbx.mesh_write_vertices(data, mesh.positions.iter().map(vec3));
        let indices: Vec<i32> = mesh.corners.iter().map(|&v| v as i32).collect();
        let offsets: Vec<i32> = mesh.face_offsets.iter().map(|&o| o as i32).collect();
        fbx.mesh_set_polygons(data, &indices, &offsets)?;
        if !mesh.normals.is_empty() {
            fbx.mesh_write_normals(data, mesh.normals.iter().map(vec3), AttributeMapping::PolygonVertex);
        }
        let uv_layers = std::iter::once(("UVMap", mesh.uvs.as_slice()))
            .chain(mesh.extra_uvs.iter().map(|(name, values)| (name.as_str(), values.as_slice())));
        let tangent_supported = mesh.normals.len() == mesh.corners.len()
            && mesh.face_offsets.windows(2).all(|face| face[1] - face[0] <= 4);
        for (index, (name, uvs)) in uv_layers.filter(|(_, uv)| uv.len() == mesh.corners.len()).enumerate() {
            let set = index as i32;
            let mapping = AttributeMapping::PolygonVertex;
            let coords: Vec<_> = uvs.iter().map(|&[x, y]| Vec2 { x: f64::from(x), y: f64::from(y) }).collect();
            fbx.mesh_set_uvs(data, set, name, &coords, mapping);
            if tangent_supported {
                let tangents = ba_core::dom::apimesh::corner_tangents(
                    &mesh.positions, &mesh.face_offsets, &mesh.corners, &mesh.normals, uvs,
                ).map_err(|e| e.message)?;
                fbx.mesh_write_tangent_frame(
                    data,
                    set,
                    name,
                    tangents.iter().map(|&[x, y, z, _]| vec3(&[x, y, z])),
                    tangents.iter().zip(&mesh.normals).map(|(&[x, y, z, sign], &normal)| {
                        let tangent = glam::Vec3::new(x, y, z);
                        let bitangent = glam::Vec3::from_array(normal).cross(tangent) * sign;
                        vec3(&bitangent.to_array())
                    }),
                    mapping,
                );
            }
        }
        for (col_ch, (col_name, col_vals)) in mesh.colors.iter().enumerate() {
            if col_vals.len() == mesh.corners.len() {
                let cols: Vec<Vec4> = col_vals
                    .iter()
                    .map(|c| Vec4 {
                        x: f64::from(ba_blend::mesh::linear_to_srgb(c[0])),
                        y: f64::from(ba_blend::mesh::linear_to_srgb(c[1])),
                        z: f64::from(ba_blend::mesh::linear_to_srgb(c[2])),
                        w: f64::from(c[3]),
                    })
                    .collect();
                fbx.mesh_set_colors(
                    data,
                    col_ch as i32,
                    col_name,
                    &cols,
                    AttributeMapping::PolygonVertex,
                );
            }
        }
        // A node lists each material once, in the order faces first use it.
        if source.slots.iter().any(Option::is_some) {
            let mut on_node: HashMap<Option<usize>, i32> = HashMap::new();
            let mut per_face = Vec::with_capacity(source.face_count());
            for face in 0..source.face_count() {
                let material = source
                    .slots
                    .get(source.slot_of(face) as usize)
                    .copied()
                    .flatten();
                let next = on_node.len() as i32;
                let index = match on_node.get(&material) {
                    Some(&index) => index,
                    None => {
                        let handle = match material {
                            Some(material) => materials[material],
                            None => match neutral {
                                Some(handle) => handle,
                                None => {
                                    let handle =
                                        phong(&mut fbx, &Material::named("DefaultMaterial"))?;
                                    *neutral.insert(handle)
                                }
                            },
                        };
                        fbx.node_set_material(node, next as usize, handle);
                        on_node.insert(material, next);
                        next
                    }
                };
                per_face.push(index);
            }
            fbx.mesh_set_face_material(data, &per_face);
        }
        fbx.mesh_add_instance(data, node);
        if let Some(rig) = source.rig {
            let handles = rig_nodes
                .get(rig)
                .ok_or_else(|| format!("the skin of '{}' names an unknown rig", source.name))?;
            write_skin(&mut fbx, source, data, node, &model.rigs[rig], handles)?;
        } else {
            nodes.insert(Target::Mesh(index), node);
        }
        write_morphs(&mut fbx, source, data, geometry_transform, !model.fbx_takes.is_empty(), &mut morphs)?;
    }
    let mut camera_attributes = Vec::with_capacity(model.cameras.len());
    for (index, camera) in model.cameras.iter().enumerate() {
        let target = Target::Camera(index);
        let (node, attribute) = write_camera(
            &mut fbx, camera, object_transform(model, target, &camera.transform),
            has_parent(model, target), model.fbx_camera_optics.get(index).copied(),
        )?;
        nodes.insert(target, node);
        camera_attributes.push(attribute);
    }
    for (index, light) in model.lights.iter().enumerate() {
        let target = Target::Light(index);
        nodes.insert(target, write_light(&mut fbx, light, object_transform(model, target, &light.transform), has_parent(model, target))?);
    }
    for (target, &parent) in &model.fbx_parents {
        if let Some(&node) = nodes.get(target) {
            fbx.node_set_parent(node, empties[parent]);
        }
    }
    for (&target, binding) in &model.fbx_rig_parents {
        if let Some(&node) = nodes.get(&target) {
            let rig = &rig_nodes[binding.rig];
            fbx.node_set_parent(node, binding.joint.map_or(rig.armature, |joint| rig.joints[joint].node));
        }
    }
    if model.fbx_takes.is_empty() {
        write_motions(&mut fbx, model, &nodes, &residuals, &empties, &rig_nodes, &morphs, fps)?;
    } else {
        takes::write(&mut fbx, &model.fbx_takes, &nodes, &empties, &rig_nodes, &camera_attributes, &morphs, fps, model.fbx_force_startend)?;
    }
    fbx.prepare(false);
    let errors = fbx.take_errors();
    if let Some(error) = fbx.fatal_error().or_else(|| errors.into_iter().next()) {
        return Err(error);
    }
    fbx.save_file(path, FBX_VERSION_7400, false, Some(BLENDER_COMPAT_CREATOR))
}

fn affine(m: &ufbx::Matrix) -> [f32; 12] {
    [
        m.m00, m.m01, m.m02, m.m03, m.m10, m.m11, m.m12, m.m13, m.m20, m.m21, m.m22, m.m23,
    ]
    .map(|v| v as f32)
}

/// The node's camera or light, with the transform Blender's axes give it.
fn read_optics(node: &ufbx::Node, index: usize, file_to_scene: f64, model: &mut Model) -> Option<Target> {
    let name: &str = node.element.name.as_ref();
    let transform = affine(&node.node_to_world);
    if let Some(camera) = node.camera.as_ref() {
        model.fbx_camera_optics.push(CameraOptics {
            lens: camera.focal_length_mm,
            sensor: [camera.film_size_inch.x / MM_TO_INCH, camera.film_size_inch.y / MM_TO_INCH],
            resolution: [camera.resolution.x, camera.resolution.y],
            pixel_aspect: 1.,
            ortho_scale: camera.orthographic_size.x * file_to_scene,
        });
        let projection = if camera.projection_mode == ufbx::ProjectionMode::Orthographic {
            Projection::Orthographic {
                xmag: (camera.orthographic_size.x * file_to_scene * 0.5) as f32,
                ymag: (camera.orthographic_size.y * file_to_scene * 0.5) as f32,
            }
        } else {
            Projection::Perspective {
                yfov: camera.field_of_view_deg.y.to_radians() as f32,
            }
        };
        model.cameras.push(Camera {
            name: if name.is_empty() {
                format!("Camera_{index}")
            } else {
                name.to_owned()
            },
            transform,
            projection,
            near: (camera.near_plane * file_to_scene) as f32,
            far: Some((camera.far_plane * file_to_scene) as f32),
        });
        return Some(Target::Camera(model.cameras.len() - 1));
    }
    let light = node.light.as_ref()?;
    let kind = match light.type_ {
        ufbx::LightType::Directional => LightKind::Sun,
        ufbx::LightType::Spot => {
            let outer = (light.outer_angle * 0.5).to_radians() as f32;
            LightKind::Spot {
                inner: ((light.inner_angle * 0.5).to_radians() as f32).min(outer),
                outer,
            }
        }
        ufbx::LightType::Area => LightKind::Area,
        _ => LightKind::Point,
    };
    let sphere = if kind == LightKind::Sun {
        1.
    } else {
        4. * std::f64::consts::PI
    };
    model.lights.push(Light {
        name: if name.is_empty() {
            format!("Light_{index}")
        } else {
            name.to_owned()
        },
        transform,
        kind,
        color: [light.color.x, light.color.y, light.color.z].map(|v| v as f32),
        // One unit of intensity is Blender's watt.
        intensity: (light.intensity * 683. / sphere) as f32,
        range: None,
    });
    Some(Target::Light(model.lights.len() - 1))
}

fn dmat(m: &ufbx::Matrix) -> DMat4 {
    DMat4::from_cols_array(&[
        m.m00, m.m10, m.m20, 0., m.m01, m.m11, m.m21, 0., m.m02, m.m12, m.m22, 0., m.m03, m.m13,
        m.m23, 1.,
    ])
}

/// Move positions and normals to the armature's local bind space. A vertex
/// without weights still follows the bound mesh object.
fn bind(mesh: &mut Mesh, bound: &[DMat4], unheld: DMat4) -> Result<(), String> {
    let mut blends = Vec::with_capacity(mesh.weights.len());
    for held in &mesh.weights {
        let total: f64 = held.iter().map(|(_, weight)| f64::from(*weight)).sum();
        let mut blend = if total > 0. { DMat4::ZERO } else { unheld };
        if total > 0. {
            for &(joint, weight) in held {
                blend += bound[joint as usize] * (f64::from(weight) / total);
            }
        }
        if !blend.is_finite() {
            return Err(format!(
                "the skin of '{}' has a non-finite bind matrix",
                mesh.name
            ));
        }
        blends.push(blend);
    }
    for (position, blend) in mesh.positions.iter_mut().zip(&blends) {
        let moved = blend.transform_point3(glam::DVec3::from(position.map(f64::from)));
        *position = moved.as_vec3().to_array();
    }
    for (normal, &corner) in mesh.normals.iter_mut().zip(&mesh.corners) {
        let blend = blends[corner as usize];
        let turned = blend.inverse().transpose()
            .transform_vector3(glam::DVec3::from(normal.map(f64::from)));
        *normal = turned.normalize_or_zero().as_vec3().to_array();
    }
    for target in &mut mesh.morph_targets {
        for (delta, blend) in target.deltas.iter_mut().zip(&blends) {
            *delta = blend
                .transform_vector3(glam::DVec3::from(delta.map(f64::from)))
                .as_vec3()
                .to_array();
        }
    }
    mesh.transform = IDENTITY;
    Ok(())
}

struct RigSource {
    armature: Option<usize>,
    bones: Vec<usize>,
    orphan_unit: f64,
    /// Convert source parent-relative matrices with Blender's rigid edit-bone rest.
    pose_corrections: Vec<DMat4>,
}

fn node_index(node: &ufbx::Node) -> usize {
    node.element.typed_id as usize
}

/// A skeleton without an FBX armature node gets an identity armature. Convert
/// its bone coordinates to scene units, rather than inheriting a root scale
/// from a container that does not exist. Root translation is already converted.
fn bone_local_units(mut matrix: DMat4, orphan_unit: f64, has_parent: bool) -> DMat4 {
    if orphan_unit != 1. {
        if has_parent {
            matrix.w_axis = (matrix.w_axis.truncate() * orphan_unit).extend(1.);
        } else {
            matrix.x_axis /= orphan_unit;
            matrix.y_axis /= orphan_unit;
            matrix.z_axis /= orphan_unit;
        }
    }
    matrix
}

fn parent_pose(
    scene: &ufbx::Scene,
    source: &RigSource,
    skin: &Skin,
    joint: usize,
) -> Result<DMat4, String> {
    let get = |index: usize| scene.nodes.get(index).map(|node| dmat(&node.node_to_world))
        .ok_or("an animated FBX scene lost a bone");
    let parent = skin.joints[joint].parent.map(|p| source.bones[p]).or(source.armature);
    let parent_world = parent.map(get).transpose()?.unwrap_or(DMat4::IDENTITY);
    let local = bone_local_units(
        parent_world.inverse() * get(source.bones[joint])?, source.orphan_unit, parent.is_some(),
    );
    let pose = source.pose_corrections[joint] * local;
    if !pose.is_finite() {
        return Err(format!("bone '{}' has a non-finite pose", skin.joints[joint].name));
    }
    Ok(pose)
}

/// FBX stores a cluster's mesh bind relative to its bone, not in world space.
fn read_skin(
    scene: &ufbx::Scene,
    name: &str,
    deformer: &ufbx::SkinDeformer,
    vertices: usize,
) -> Result<(Skin, Weights, Vec<DMat4>, RigSource), String> {
    let clusters: Vec<_> = deformer.clusters.iter()
        .filter_map(|cluster| cluster.bone_node.as_ref().map(|bone| (cluster, bone)))
        .collect();
    if deformer.clusters.iter().any(|cluster| cluster.bone_node.is_none() && cluster.num_weights != 0) {
        return Err(format!("skin '{name}' has a weighted cluster without a bone"));
    }
    let bones: Vec<_> = clusters.iter().map(|(_, bone)| node_index(bone)).collect();
    let slots: HashMap<_, _> = bones.iter().copied().enumerate().map(|(i, n)| (n, i)).collect();
    if slots.len() != bones.len() {
        return Err(format!("skin '{name}' binds more than one cluster to the same bone"));
    }
    let armature_of = |node: &ufbx::Node| {
        let mut parent = node.parent.as_ref();
        while let Some(p) = parent {
            if p.is_root {
                break;
            }
            if p.bone.is_none() && !slots.contains_key(&node_index(p)) {
                return Some(node_index(p));
            }
            parent = p.parent.as_ref();
        }
        None
    };
    let mut roots = clusters.iter().map(|(_, bone)| armature_of(bone));
    let candidate = roots.next().flatten();
    let armature = candidate.filter(|&root| roots.all(|other| other == Some(root)));
    let bind_overrides = clusters.iter().map(|(cluster, bone)| (node_index(bone), dmat(&cluster.bind_to_world)));
    let (skin, armature_inverse, source) =
        read_skeleton(scene, format!("{name}_Armature"), bones, slots, armature, bind_overrides)?;
    let mut weights = vec![Vec::new(); vertices];
    for (slot, (cluster, _)) in clusters.iter().enumerate() {
        for (&vertex, &weight) in cluster.vertices.iter().zip(cluster.weights.iter()) {
            let held = weights.get_mut(vertex as usize)
                .ok_or_else(|| format!("the skin of '{name}' weights a vertex it has not got"))?;
            if weight.is_finite() && weight > 0. {
                held.push((slot as u32, weight.min(1.) as f32));
            }
        }
    }
    let bound = clusters.iter().map(|(cluster, _)| {
        armature_inverse * dmat(&cluster.bind_to_world) * dmat(&cluster.geometry_to_bone)
    }).collect();
    Ok((skin, weights, bound, source))
}

fn read_skeleton(
    scene: &ufbx::Scene,
    name: String,
    mut bones: Vec<usize>,
    mut slots: HashMap<usize, usize>,
    armature: Option<usize>,
    bind_overrides: impl Iterator<Item = (usize, DMat4)>,
) -> Result<(Skin, DMat4, RigSource), String> {
    let armature_node = armature.map(|i| &scene.nodes[i]);
    let orphan_unit = if armature.is_none() { scene.metadata.root_scale } else { 1. };
    let armature_world = armature_node
        .map_or(DMat4::IDENTITY, |node| dmat(&node.node_to_world));
    let mut bind_pose = HashMap::new();
    for pose in scene.poses.iter().filter(|pose| pose.is_bind_pose) {
        for bone in pose.bone_poses.iter() {
            bind_pose.entry(node_index(&bone.bone_node)).or_insert_with(|| dmat(&bone.bone_to_world));
        }
    }
    // Cluster TransformLink overrides the corresponding entry in a bind Pose.
    bind_pose.extend(bind_overrides);
    let armature_bind = armature.and_then(|i| bind_pose.get(&i).copied()).unwrap_or(armature_world);
    let armature_inverse = armature_bind.inverse();
    if !armature_inverse.is_finite() {
        return Err(format!("skin '{name}' has a singular armature bind"));
    }
    // The cluster list may omit unweighted limbs and hierarchy nodes.
    let supplied_bones = bones.len();
    for slot in 0..supplied_bones {
        let mut node = scene.nodes[bones[slot]].parent.as_ref();
        while let Some(parent) = node.filter(|p| !p.is_root && Some(node_index(p)) != armature) {
            let id = node_index(parent);
            if slots.contains_key(&id) {
                break;
            }
            slots.insert(id, bones.len());
            bones.push(id);
            node = parent.parent.as_ref();
        }
    }
    let mut next = 0;
    while next < bones.len() {
        let node = &scene.nodes[bones[next]];
        for child in node.children.iter().filter(|child| child.bone.is_some()) {
            let id = node_index(child);
            if let std::collections::hash_map::Entry::Vacant(slot) = slots.entry(id) {
                slot.insert(bones.len());
                bones.push(id);
            }
        }
        next += 1;
    }
    let parents: Vec<_> = bones.iter().map(|&idx| {
        scene.nodes[idx].parent.as_ref().and_then(|p| slots.get(&node_index(p)).copied())
    }).collect();
    let mut children = vec![Vec::new(); bones.len()];
    let mut pending = Vec::new();
    for (joint, &parent) in parents.iter().enumerate() {
        if let Some(parent) = parent {
            children[parent].push(joint);
        } else {
            pending.push(joint);
        }
    }
    let mut bind = vec![DMat4::IDENTITY; bones.len()];
    let mut local_bind = vec![DMat4::IDENTITY; bones.len()];
    let mut rest = vec![DMat4::IDENTITY; bones.len()];
    let mut pose_corrections = vec![DMat4::IDENTITY; bones.len()];
    let mut order = Vec::with_capacity(bones.len());
    while let Some(joint) = pending.pop() {
        let idx = bones[joint];
        let parent = parents[joint];
        let parent_bind = parent.map_or(armature_bind, |p| bind[p]);
        bind[joint] = bind_pose.get(&idx).copied()
            .unwrap_or_else(|| parent_bind * dmat(&scene.nodes[idx].node_to_parent));
        let local = bone_local_units(parent_bind.inverse() * bind[joint], orphan_unit, parent.is_some());
        let (_, rotation, translation) = local.to_scale_rotation_translation();
        if !rotation.is_finite() || !translation.is_finite() || !local.inverse().is_finite() {
            return Err(format!("skin '{name}' has a singular bone bind"));
        }
        let rigid = DMat4::from_rotation_translation(rotation.normalize(), translation);
        local_bind[joint] = local;
        rest[joint] = parent.map_or(rigid, |p| rest[p] * rigid);
        pose_corrections[joint] = rigid * local.inverse();
        order.push(joint);
        pending.extend(children[joint].iter().copied());
    }
    let mut lengths = vec![0.1_f64; bones.len()];
    for joint in order {
        lengths[joint] = if children[joint].is_empty() {
            parents[joint].map_or(0.1, |p| lengths[p])
        } else {
            let total: f64 = children[joint].iter()
                .map(|&child| local_bind[child].w_axis.truncate().length()).sum();
            (total / children[joint].len() as f64).max(0.0001)
        };
    }
    let mut skin = Skin {
        name,
        joints: bones.iter().enumerate().map(|(joint, &node)| {
            let label: &str = scene.nodes[node].element.name.as_ref();
            let label = if label.is_empty() { format!("Bone_{joint}") } else { label.to_owned() };
            Joint::from_rest(label, parents[joint], rest[joint].as_mat4(), lengths[joint] as f32, Mat4::IDENTITY)
        }).collect(),
        transform: armature_node.map_or(Mat4::IDENTITY, |node| dmat(&node.node_to_parent).as_mat4()),
        parent: None,
        motions: Vec::new(),
    };
    let source = RigSource { armature, bones, orphan_unit, pose_corrections };
    for joint in 0..skin.joints.len() {
        let local = parent_pose(scene, &source, &skin, joint)?;
        skin.joints[joint].pose_local = local.as_mat4();
    }
    Ok((skin, armature_inverse, source))
}
fn local_object_transform(target: Target, node: &ufbx::Node, parented: bool) -> [f32; 12] {
    let transform = match target {
        Target::Mesh(_) => &node.geometry_to_world,
        Target::Camera(_) | Target::Light(_) => &node.node_to_world,
    };
    if parented && let Some(parent) = node.parent.as_ref() {
        let inverse = dmat(&parent.node_to_world).inverse();
        if inverse.is_finite() {
            return rows((inverse * dmat(transform)).as_mat4());
        }
        return match target {
            Target::Mesh(_) => rows((dmat(&node.node_to_parent) * dmat(&node.geometry_to_node)).as_mat4()),
            _ => affine(&node.node_to_parent),
        };
    }
    affine(transform)
}

/// Bake each animation stack to the transforms and morph channels it moves.
#[allow(clippy::too_many_arguments)]
fn read_motions(
    scene: &ufbx::Scene,
    placed: &[(usize, Target)],
    rigs: &[RigSource],
    import_parents: &std::collections::BTreeMap<usize, usize>,
    morph_refs: &[(usize, usize, usize)],
    fps: f64,
    offset: f64,
    model: &mut Model,
) -> Result<(), String> {
    fn changed<const N: usize>(base: &[f32; N], samples: &[[f32; N]]) -> bool {
        samples.iter().any(|sample| base.iter().zip(sample).any(|(a, b)| {
            (a - b).abs() > 2e-7 * a.abs().max(1.)
        }))
    }
    let bone_refs: Vec<_> = rigs.iter().enumerate().flat_map(|(skin, rig)| {
        (0..rig.bones.len()).map(move |joint| (skin, joint))
    }).collect();
    for stack in scene.anim_stacks.iter() {
        let name: &str = stack.element.name.as_ref();
        if stack.layers.len() > 1 {
            model.warnings.push(format!("FBX take '{name}' imports its animation layers as one mixed action"));
        }
        let (begin, end) = (stack.time_begin, stack.time_end);
        if !(begin.is_finite() && end.is_finite() && end >= begin) {
            return Err(format!("FBX take '{name}' has an invalid time span"));
        }
        let key_times = || stack.layers.iter()
            .flat_map(|layer| layer.anim_values.iter())
            .flat_map(|value| value.curves.iter().flatten())
            .flat_map(|curve| curve.keyframes.iter().map(move |key| key.time * fps + offset));
        let (first, last) = key_times().fold(
            (begin * fps + offset, end * fps + offset),
            |(first, last), time| (first.min(time), last.max(time)),
        );
        let frames = take_frames(first, last, key_times())
            .map_err(|e| format!("FBX take '{name}': {e}"))?;
        let first = frames[0].floor() as i32;
        let index = model.animations.len();
        let motion_before = (model.motions.len(), model.bone_motions.len(), model.morph_motions.len());
        let keyed: std::collections::HashSet<u32> = stack.layers.iter()
            .flat_map(|layer| layer.anim_props.iter().map(|prop| prop.element.element_id))
            .collect();
        let mut series = vec![Vec::new(); placed.len()];
        let mut bone_series = vec![Vec::new(); bone_refs.len()];
        let mut rig_series = vec![Vec::new(); rigs.len()];
        let mut parent_series: Vec<_> = import_parents.iter()
            .map(|(&node, &parent)| (node, parent, Vec::new())).collect();
        let mut morph_series = vec![Vec::new(); morph_refs.len()];
        for &frame in &frames {
            let time = (f64::from(frame) - offset) / fps;
            let pose = ufbx::evaluate_scene(scene, &stack.anim, time, ufbx::EvaluateOpts::default())
                .map_err(|e| format!("cannot evaluate FBX take '{name}': {}", e.description.as_ref() as &str))?;
            for ((node, target), transforms) in placed.iter().zip(&mut series) {
                let node = pose.nodes.get(*node).ok_or("an animated FBX scene lost a node")?;
                transforms.push(local_object_transform(*target, node, model.fbx_parents.contains_key(target)));
            }
            for (&(skin, joint), transforms) in bone_refs.iter().zip(&mut bone_series) {
                transforms.push(rows(parent_pose(&pose, &rigs[skin], &model.skins[skin], joint)?.as_mat4()));
            }
            for (source, transforms) in rigs.iter().zip(&mut rig_series) {
                if let Some(node) = source.armature {
                    let node = pose.nodes.get(node).ok_or("an animated FBX scene lost an armature")?;
                    transforms.push(affine(&node.node_to_parent));
                }
            }
            for (node, parent, transforms) in &mut parent_series {
                let node = pose.nodes.get(*node).ok_or("an animated FBX scene lost an armature parent")?;
                let source = &model.import_parents[*parent];
                transforms.push(affine(if source.parent.is_some() { &node.node_to_parent } else { &node.node_to_world }));
            }
            for (&(channel, _, _), weights) in morph_refs.iter().zip(&mut morph_series) {
                let channel = pose.blend_channels.get(channel).ok_or("an animated FBX scene lost a blend shape")?;
                weights.push(channel.weight as f32);
            }
        }
        if series.iter().chain(&bone_series).chain(&rig_series)
            .chain(parent_series.iter().map(|(_, _, transforms)| transforms))
            .flat_map(|t| t.iter().flatten()).chain(morph_series.iter().flatten()).any(|v| !v.is_finite())
        {
            return Err(format!("FBX take '{name}' has non-finite animation"));
        }
        for ((node, target), transforms) in placed.iter().zip(series) {
            let node = &scene.nodes[*node];
            let base = local_object_transform(*target, node, model.fbx_parents.contains_key(target));
            if keyed.contains(&node.element.element_id) || changed(&base, &transforms) {
                model.motions.push(Motion { animation: index, target: *target, first_frame: first, transforms });
            }
        }
        for (&(skin, joint), transforms) in bone_refs.iter().zip(bone_series) {
            let node = &scene.nodes[rigs[skin].bones[joint]];
            let base = rows(model.skins[skin].joints[joint].pose_local);
            if keyed.contains(&node.element.element_id) || changed(&base, &transforms) {
                model.bone_motions.push(BoneMotion {
                    animation: index, skin, joint, first_frame: first, transforms,
                });
            }
        }
        let mut moved_armature = false;
        for ((skin, transforms), source) in model.skins.iter_mut().zip(rig_series).zip(rigs) {
            if let Some(node) = source.armature
                && (keyed.contains(&scene.nodes[node].element.element_id)
                    || changed(&rows(skin.transform), &transforms))
            {
                skin.motions.push(ArmatureMotion { animation: index, first_frame: first, transforms });
                moved_armature = true;
            }
        }
        for (node, parent, transforms) in parent_series {
            let source = &mut model.import_parents[parent];
            if keyed.contains(&scene.nodes[node].element.element_id) || changed(&rows(source.transform), &transforms) {
                source.motions.push(ArmatureMotion { animation: index, first_frame: first, transforms });
                moved_armature = true;
            }
        }
        for (&(channel, mesh, target), weights) in morph_refs.iter().zip(morph_series) {
            let source = &scene.blend_channels[channel];
            if keyed.contains(&source.element.element_id)
                || weights.iter().any(|w| (f64::from(*w) - source.weight).abs() > 2e-7)
            {
                model.morph_motions.push(MorphMotion { animation: index, mesh, target, first_frame: first, weights });
            }
        }
        if moved_armature || motion_before != (model.motions.len(), model.bone_motions.len(), model.morph_motions.len()) {
            model.animations.push(if name.is_empty() { format!("Animation_{index}") } else { name.to_owned() });
            model.import_frames.push(frames);
        }
    }
    Ok(())
}

/// Read every mesh instance of a binary or ASCII FBX file.
pub fn read(bytes: &[u8]) -> Result<Model, String> {
    read_at(bytes, 24.)
}

/// [`read`], with the frame rate the file's animation is baked at.
pub fn read_at(bytes: &[u8], fps: f64) -> Result<Model, String> {
    read_at_with(bytes, fps, &|_| None)
}

/// [`read_at`], with a relative file loader for external disk textures beside the FBX.
pub fn read_at_with(
    bytes: &[u8],
    fps: f64,
    load: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> Result<Model, String> {
    decode(bytes, Some(fps), 0., true, load)
}

pub(super) fn read_for_scene(
    bytes: &[u8],
    offset: f64,
    use_anim: bool,
    load: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> Result<Model, String> {
    decode(bytes, None, offset, use_anim, load)
}

fn decode(
    bytes: &[u8],
    bake_fps: Option<f64>,
    offset: f64,
    use_anim: bool,
    load: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> Result<Model, String> {
    // Blender's camera and light look down -Z with +Y up.
    let optic_axes = ufbx::CoordinateAxes {
        right: ufbx::CoordinateAxis::PositiveX,
        up: ufbx::CoordinateAxis::PositiveY,
        front: ufbx::CoordinateAxis::PositiveZ,
    };
    let options = ufbx::LoadOpts {
        target_axes: ufbx::CoordinateAxes::right_handed_z_up(),
        target_unit_meters: 1.0,
        // Blender's default importer applies the unit conversion to the hierarchy
        // roots, leaving vertex coordinates and child-local transforms untouched.
        space_conversion: ufbx::SpaceConversion::AdjustTransforms,
        index_error_handling: ufbx::IndexErrorHandling::AbortLoading,
        use_blender_pbr_material: true,
        target_camera_axes: optic_axes,
        target_light_axes: optic_axes,
        ..Default::default()
    };
    let scene = ufbx::load_memory(bytes, options)
        .map_err(|e| format!("cannot read FBX: {}", e.description.as_ref() as &str))?;
    let mut model = Model::default();
    // An embedded image is imported once, whichever materials sample it.
    let mut embedded: Vec<(u32, usize)> = Vec::new();
    let mut external = 0usize;
    let mut image_of = |map: &ufbx::MaterialMap, model: &mut Model| -> Option<usize> {
        let texture = map.texture.as_ref()?;
        // A layered texture reads through to the file it holds.
        let texture = texture.file_textures.iter().next().unwrap_or(texture);
        let id = texture.element.element_id;
        if let Some((_, index)) = embedded.iter().find(|(known, _)| *known == id) {
            return Some(*index);
        }
        let embedded_bytes: &[u8] = texture.content.as_ref();
        let rel_file: &str = texture.relative_filename.as_ref();
        let full_file: &str = texture.filename.as_ref();
        let ext_bytes: Option<Vec<u8>> = if embedded_bytes.is_empty() {
            let candidates = [
                rel_file,
                rel_file.rsplit(['/', '\\']).next().unwrap_or(""),
                full_file.rsplit(['/', '\\']).next().unwrap_or(""),
            ];
            candidates
                .into_iter()
                .filter(|c| !c.is_empty())
                .find_map(load)
        } else {
            None
        };
        let bytes: &[u8] = ext_bytes.as_deref().unwrap_or(embedded_bytes);
        // A TIFF is kept as the PNG a document's image can be read from.
        let converted = super::image::is_tiff(bytes)
            .then(|| super::image::tiff_to_png(bytes).ok())
            .flatten();
        let bytes = converted.as_deref().unwrap_or(bytes);
        let readable = matches!(
            image::guess_format(bytes),
            Ok(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP)
        );
        if !readable {
            external += 1;
            return None;
        }
        let file: &str = texture.relative_filename.as_ref();
        let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
        let name = if name.is_empty() {
            texture.element.name.as_ref()
        } else {
            name
        };
        let name = match (&converted, name.rsplit_once('.')) {
            (Some(_), Some((stem, _))) => format!("{stem}.png"),
            _ => name.to_owned(),
        };
        model.textures.push(Texture {
            name,
            bytes: bytes.to_vec(),
        });
        embedded.push((id, model.textures.len() - 1));
        Some(model.textures.len() - 1)
    };
    for source in scene.materials.iter() {
        let mut material = Material::named(source.element.name.as_ref() as &str);
        let pbr = &source.pbr;
        if pbr.base_color.has_value {
            let factor = if pbr.base_factor.has_value {
                pbr.base_factor.value_vec4.x
            } else {
                1.0
            };
            let c = &pbr.base_color.value_vec4;
            material.base_color = [c.x * factor, c.y * factor, c.z * factor, 1.0].map(|v| v as f32);
        }
        if pbr.opacity.has_value {
            material.base_color[3] = pbr.opacity.value_vec4.x as f32;
        } else if pbr.transmission_factor.has_value {
            material.base_color[3] = (1.0 - pbr.transmission_factor.value_vec4.x) as f32;
        }
        if pbr.roughness.has_value {
            material.roughness = pbr.roughness.value_vec4.x as f32;
        }
        if pbr.metalness.has_value {
            material.metallic = pbr.metalness.value_vec4.x as f32;
        }
        if pbr.emission_color.has_value {
            let factor = if pbr.emission_factor.has_value {
                pbr.emission_factor.value_vec4.x
            } else {
                1.0
            };
            let c = &pbr.emission_color.value_vec4;
            material.emissive = [c.x, c.y, c.z].map(|v| (v * factor) as f32);
        }
        material.texture = image_of(&pbr.base_color, &mut model);
        material.normal_texture = image_of(&pbr.normal_map, &mut model);
        material.emissive_texture = image_of(&pbr.emission_color, &mut model);
        if material.emissive_texture.is_some() && material.emissive == [0.; 3] {
            material.emissive = [1.; 3];
        }
        model.materials.push(material);
    }
    if external > 0 {
        model.warnings.push(format!(
            "{external} FBX texture(s) not imported: the file names them without embedding a PNG, JPEG or WebP image"
        ));
    }
    let material_index = |material: &ufbx::Material| {
        scene
            .materials
            .iter()
            .position(|other| other.element.element_id == material.element.element_id)
    };
    let mut placed: Vec<(usize, Target)> = Vec::new();
    let mut rigs: Vec<RigSource> = Vec::new();
    let mut import_parents = std::collections::BTreeMap::new();
    let parent = |node: usize| scene.nodes[node].parent.as_ref()
        .filter(|node| !node.is_root).map(|node| node_index(node));
    let mut morph_refs: Vec<(usize, usize, usize)> = Vec::new();
    for (index, node) in scene.nodes.iter().enumerate() {
        if let Some(target) = read_optics(node, index, scene.metadata.root_scale, &mut model) {
            placed.push((index, target));
        }
        let Some(source) = node.mesh.as_ref() else {
            continue;
        };
        let name: &str = node.element.name.as_ref();
        let mut mesh = Mesh::named(if name.is_empty() { "Mesh" } else { name });
        let m = &node.geometry_to_world;
        mesh.transform = [
            m.m00, m.m01, m.m02, m.m03, m.m10, m.m11, m.m12, m.m13, m.m20, m.m21, m.m22, m.m23,
        ]
        .map(|v| v as f32);
        mesh.positions = source
            .vertices
            .iter()
            .map(|p| [p.x as f32, p.y as f32, p.z as f32])
            .collect();
        let normals = source.vertex_normal.exists && !source.generated_normals;
        let uvs = source.vertex_uv.exists;
        for (index, face) in source.faces.iter().enumerate() {
            let range = face.index_begin as usize..(face.index_begin + face.num_indices) as usize;
            if range.len() < 3 {
                continue;
            }
            let ring: Vec<u32> = range.clone().map(|i| source.vertex_indices[i]).collect();
            mesh.push_face(&ring);
            for i in range {
                if normals {
                    let n = &source.vertex_normal[i];
                    mesh.normals.push([n.x as f32, n.y as f32, n.z as f32]);
                }
                if uvs {
                    let uv = &source.vertex_uv[i];
                    mesh.uvs.push([uv.x as f32, uv.y as f32]);
                }
            }
            mesh.face_slots
                .push(source.face_material.get(index).copied().unwrap_or(0));
        }
        let materials = if node.materials.is_empty() {
            &source.materials
        } else {
            &node.materials
        };
        mesh.slots = materials.iter().map(|m| material_index(m)).collect();
        if mesh.slots.is_empty() {
            mesh.face_slots.clear();
        } else {
            let last = mesh.slots.len() as u32 - 1;
            for slot in &mut mesh.face_slots {
                *slot = (*slot).min(last);
            }
        }
        // Read extra UV sets (1+) and vertex color sets (0+)
        for (set_i, uv_set) in source.uv_sets.iter().enumerate().skip(1) {
            if uv_set.vertex_uv.exists {
                let mut vals = Vec::with_capacity(mesh.corners.len());
                for face in source.faces.iter() {
                    let range = face.index_begin as usize..(face.index_begin + face.num_indices) as usize;
                    if range.len() < 3 {
                        continue;
                    }
                    for i in range {
                        let uv = &uv_set.vertex_uv[i];
                        vals.push([uv.x as f32, uv.y as f32]);
                    }
                }
                if vals.len() == mesh.corners.len() {
                    let sname: &str = uv_set.name.as_ref();
                    let name = if sname.is_empty() {
                        format!("UVMap.{set_i:03}")
                    } else {
                        sname.to_owned()
                    };
                    mesh.extra_uvs.push((name, vals));
                }
            }
        }
        for (set_i, col_set) in source.color_sets.iter().enumerate() {
            if col_set.vertex_color.exists {
                let mut vals = Vec::with_capacity(mesh.corners.len());
                for face in source.faces.iter() {
                    let range = face.index_begin as usize..(face.index_begin + face.num_indices) as usize;
                    if range.len() < 3 {
                        continue;
                    }
                    for i in range {
                        let c = &col_set.vertex_color[i];
                        vals.push([
                            super::ply::srgb_to_linear(c.x as f32),
                            super::ply::srgb_to_linear(c.y as f32),
                            super::ply::srgb_to_linear(c.z as f32),
                            c.w as f32,
                        ]);
                    }
                }
                if vals.len() == mesh.corners.len() {
                    let sname: &str = col_set.name.as_ref();
                    let name = if sname.is_empty() {
                        if set_i == 0 {
                            "Color".into()
                        } else {
                            format!("Color.{set_i:03}")
                        }
                    } else {
                        sname.to_owned()
                    };
                    mesh.colors.push((name, vals));
                }
            }
        }
        if mesh.face_count() == 0 {
            continue;
        }
        // Read BlendDeformer / BlendShape morph targets.
        let model_mesh_idx = model.meshes.len();
        for bdef in source.blend_deformers.iter() {
            for chan in bdef.channels.iter() {
                let Some(shape) = chan.target_shape.as_ref() else {
                    continue;
                };
                if chan.keyframes.len() > 1 {
                    return Err(format!("mesh '{}': FBX in-between blend shapes are not supported", mesh.name));
                }
                let mut deltas = vec![[0.0f32; 3]; mesh.positions.len()];
                for (index, (&vi, off)) in shape.offset_vertices.iter().zip(shape.position_offsets.iter()).enumerate() {
                    let slot = deltas.get_mut(vi as usize).ok_or_else(|| {
                        format!("mesh '{}': a blend shape indexes a missing vertex", mesh.name)
                    })?;
                    // Blender stores optional per-vertex shape group weights in FullWeights.
                    let weight = shape.offset_weights.get(index).copied().unwrap_or(1.);
                    *slot = [(off.x * weight) as f32, (off.y * weight) as f32, (off.z * weight) as f32];
                }
                let cname: &str = chan.element.name.as_ref();
                let sname: &str = shape.element.name.as_ref();
                let name = if !sname.is_empty() {
                    sname.to_owned()
                } else if !cname.is_empty() {
                    cname.to_owned()
                } else {
                    format!("Key_{}", mesh.morph_targets.len())
                };
                let target_idx = mesh.morph_targets.len();
                mesh.morph_targets.push(MorphTarget {
                    name,
                    deltas,
                    default_weight: chan.weight as f32,
                });
                morph_refs.push((chan.element.typed_id as usize, model_mesh_idx, target_idx));
            }
        }
        let mut deformers = source.skin_deformers.iter()
            .filter(|deformer| deformer.clusters.iter().any(|cluster| cluster.bone_node.is_some()));
        if let Some(deformer) = deformers.next() {
            if deformers.next().is_some() {
                return Err(format!("mesh '{}': multiple FBX skin deformers are not supported", mesh.name));
            }
            if !matches!(deformer.skinning_method, ufbx::SkinningMethod::Linear | ufbx::SkinningMethod::Rigid) {
                model.warnings.push(format!("mesh '{}': FBX dual-quaternion skinning is imported as linear", mesh.name));
            }
            let (mut skin, weights, bound, rig) = read_skin(&scene, &mesh.name, deformer, mesh.positions.len())?;
            if let Some(source) = rig.armature.and_then(parent) {
                skin.parent = Some(model.import_parent(source, &mut import_parents, |index| {
                    let node = &scene.nodes[index];
                    let name: &str = node.element.name.as_ref();
                    (name.to_owned(), dmat(&node.node_to_parent).as_mat4(), parent(index))
                }));
            }
            // Share only the same source skeleton and bind data, not look-alike names.
            let skin_idx = rigs.iter().zip(&model.skins).position(|(other, candidate)| {
                rig.armature == other.armature && rig.bones == other.bones
                    && skin.joints == candidate.joints
            }).unwrap_or_else(|| {
                let idx = model.skins.len();
                model.skins.push(skin);
                rigs.push(rig);
                idx
            });
            mesh.skin = Some(skin_idx);
            mesh.weights = weights;
            let mesh_bind = bound[0];
            if bound.iter().skip(1).any(|other| {
                other.to_cols_array().into_iter().zip(mesh_bind.to_cols_array())
                    .any(|(a, b)| (a - b).abs() > 1e-6 * a.abs().max(1.))
            }) {
                model.warnings.push(format!(
                    "mesh '{}': FBX clusters disagree on its bind transform; the weighted bind is approximate",
                    mesh.name
                ));
            }
            bind(&mut mesh, &bound, mesh_bind)?;
        } else {
            // A skinned mesh is placed by its joints, not by its node.
            placed.push((index, Target::Mesh(model_mesh_idx)));
        }
        model.meshes.push(mesh);
    }
    model.sanitize()?;
    // A mesh left without faces is dropped; what named it follows.
    let mut kept = Vec::with_capacity(model.meshes.len());
    let mut next = 0;
    for mesh in &model.meshes {
        kept.push((mesh.face_count() > 0).then_some(next));
        next += usize::from(mesh.face_count() > 0);
    }
    model.meshes.retain(|mesh| mesh.face_count() > 0);
    placed.retain_mut(|(_, target)| match target {
        Target::Mesh(index) => match kept[*index] {
            Some(now) => {
                *index = now;
                true
            }
            None => false,
        },
        _ => true,
    });
    morph_refs.retain_mut(|(_, mesh_idx, _)| match kept[*mesh_idx] {
        Some(now) => {
            *mesh_idx = now;
            true
        }
        None => false,
    });
    if model.meshes.is_empty() && rigs.is_empty() {
        let mut skeletons = BTreeMap::<Option<usize>, Vec<usize>>::new();
        for (index, node) in scene.nodes.iter().enumerate() {
            if node.bone.is_some() {
                let mut owner = parent(index);
                while let Some(bone) = owner.filter(|&node| scene.nodes[node].bone.is_some()) {
                    owner = parent(bone);
                }
                skeletons.entry(owner).or_default().push(index);
            }
        }
        for (armature, bones) in skeletons {
            let name = armature.map(|index| scene.nodes[index].element.name.as_ref() as &str)
                .filter(|name| !name.is_empty()).unwrap_or("Armature").to_owned();
            let slots = bones.iter().copied().enumerate().map(|(slot, node)| (node, slot)).collect();
            let (mut skin, _, rig) = read_skeleton(
                &scene, name, bones, slots, armature, std::iter::empty(),
            )?;
            if let Some(source) = armature.and_then(parent) {
                skin.parent = Some(model.import_parent(source, &mut import_parents, |index| {
                    let node = &scene.nodes[index];
                    let name: &str = node.element.name.as_ref();
                    (name.to_owned(), dmat(&node.node_to_parent).as_mat4(), parent(index))
                }));
            }
            model.skins.push(skin);
            rigs.push(rig);
        }
    }
    let armatures: HashSet<_> = rigs.iter().filter_map(|rig| rig.armature).collect();
    let is_empty = |index: usize| {
        let node = &scene.nodes[index];
        !node.is_root && !armatures.contains(&index)
            && (node.attrib.is_none() || node.attrib_type == ufbx::ElementType::Empty)
    };
    let read_empty = |index: usize| {
        let node = &scene.nodes[index];
        let name: &str = node.element.name.as_ref();
        let parent = parent(index).filter(|&p| is_empty(p));
        let transform = if parent.is_some() { &node.node_to_parent } else { &node.node_to_world };
        (name.to_owned(), dmat(transform).as_mat4(), parent)
    };
    // The same source empty may already have been created as an armature ancestor.
    for (index, _) in scene.nodes.iter().enumerate() {
        if is_empty(index) {
            model.import_parent(index, &mut import_parents, read_empty);
        }
    }
    for &(index, target) in &placed {
        if let Some(parent) = parent(index).and_then(|p| import_parents.get(&p).copied()) {
            model.fbx_parents.insert(target, parent);
            *object_transform_mut(&mut model, target) = local_object_transform(target, &scene.nodes[index], true);
        }
    }
    if model.meshes.is_empty() && model.cameras.is_empty() && model.lights.is_empty()
        && model.import_parents.is_empty() && model.skins.is_empty()
    {
        return Err("the FBX file has no polygon mesh, camera, light, empty node or armature".into());
    }
    if use_anim && !scene.anim_stacks.is_empty() {
        let source_rate = scene.settings.frames_per_second;
        let fps = bake_fps.unwrap_or_else(|| source_rate.round());
        if !(fps.is_finite() && fps > 0.) {
            return Err("the frame rate to bake the animation at is not positive".into());
        }
        read_motions(&scene, &placed, &rigs, &import_parents, &morph_refs, fps, offset, &mut model)?;
        if bake_fps.is_none() && !model.animations.is_empty() {
            model.import_fps = Some(source_rate);
        }
    }
    Ok(model)
}

#[cfg(test)]
mod import_tests {
    use super::*;
    use crate::native_assets_ops::scene;
    use ba_core::dom::NativeEngine;
    use glam::Vec3 as Point;

    #[test]
    fn parity_library_fbx_take_offset_and_centimetre_bind() {
        let mut fbx = Scene::new(true).unwrap();
        fbx.set_unit_scale_factor(1.);
        fbx.set_time_mode(ufbx_write::TimeMode::Fps30);
        let armature = fbx.create_node("ArmatureRoot");
        let limb = fbx.create_node("SkinBox");
        fbx.node_set_parent(limb, armature);
        fbx.create_bone(BoneType::LimbNode, limb, "SkinBox");
        let surface = fbx.create_node("SkinBox");
        let mesh = fbx.create_mesh("Triangle");
        let v = |x, y, z| Vec3 { x, y, z };
        fbx.mesh_set_vertices(mesh, &[v(0., 0., 0.), v(100., 0., 0.), v(0., 100., 0.)]);
        fbx.mesh_set_polygons(mesh, &[0, 1, 2], &[0, 3]).unwrap();
        fbx.mesh_add_instance(mesh, surface);
        let skin = fbx.create_skin_deformer(mesh, "Skin");
        let cluster = fbx.create_skin_cluster(skin, limb, "Cluster");
        fbx.skin_cluster_set_weights(cluster, &[0, 1, 2], &[1.; 3]).unwrap();
        fbx.skin_cluster_set_link_transform(cluster, Matrix::IDENTITY);
        fbx.skin_cluster_set_transform(cluster, Matrix::IDENTITY);

        let take = fbx.create_anim_stack("Take");
        let layer = fbx.create_anim_layer(take, "BaseLayer");
        let translate = fbx.node_animate_translation(armature, layer).unwrap();
        let begin = ufbx_write::KTIME_SECOND / 20;
        let end = 3 * begin;
        fbx.anim_add_keyframe_vec3(translate, begin, v(25., 0., 0.), KEYFRAME_LINEAR);
        fbx.anim_add_keyframe_vec3(translate, end, v(115., 0., 0.), KEYFRAME_LINEAR);
        fbx.anim_finish_keyframes(translate);
        fbx.anim_stack_set_time_range(take, begin, end);
        fbx.set_active_anim_stack(take);
        fbx.prepare(true);
        let bytes = fbx.save_memory(FBX_VERSION_7400, false, Some(BLENDER_COMPAT_CREATOR)).unwrap();

        let mut model = read_for_scene(&bytes, 2.25, true, &|_| None).unwrap();
        let mut engine = NativeEngine::new().unwrap();
        scene::build(
            &mut engine,
            &mut model,
            &scene::BuildOptions { merge_vertices: false, merge_material_slots: false },
        ).unwrap();
        // At 30 fps an offset of 2.25 puts the keys at 3.75 and 6.75.
        // The first vertex is at 62.5 cm on frame 5, in scene metres.
        engine.frame_set(5).unwrap();
        let mesh = engine.evaluated_mesh_named("SkinBox").unwrap();
        let world = matrix(&mesh.transform);
        let minimum = mesh.positions.iter()
            .map(|p| world.transform_point3(Point::from_array(*p)).x)
            .fold(f32::INFINITY, f32::min);
        assert!((minimum - 0.625).abs() < 1e-5, "world x = {minimum}");
    }
}

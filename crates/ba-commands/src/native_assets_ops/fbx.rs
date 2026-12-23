//! FBX through the vendored writer and the `ufbx` reader. Geometry is written
//! in world space, Y up, in centimetres as FBX tools expect, and read back
//! into Z-up metres whatever the file's own axes and units are. Cameras and
//! lights are nodes of their own; motion is one animation stack per
//! animation, keyed or baked once a frame.
use super::model::{
    BoneMotion, Camera, IDENTITY, Joint, Light, LightKind, Material, Mesh, Model, Morph, MorphMotion,
    MorphTarget, Motion, Projection, Rig, Skin, Target, Texture, Weights, matrix, z_up_to_y_up,
};
use glam::{DMat4, Mat4};
use std::collections::HashMap;
use std::path::Path;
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

fn place(fbx: &mut Scene, node: Node, m: DMat4) -> Result<(), String> {
    place_pose(
        fbx,
        node,
        pose(m).ok_or("an object has a non-finite transform")?,
    );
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

fn write_camera(fbx: &mut Scene, camera: &Camera) -> Result<Node, String> {
    let node = fbx.create_node(&camera.name);
    place(fbx, node, y_up(matrix(&camera.transform)) * camera_axes())?;
    let id = fbx.create_camera(node, &camera.name).0;
    fbx.set_real(id, "FilmWidth", FILM.0 * MM_TO_INCH)?;
    fbx.set_real(id, "FilmHeight", FILM.1 * MM_TO_INCH)?;
    fbx.set_real(id, "FilmAspectRatio", FILM.0 / FILM.1)?;
    fbx.set_int(id, "AspectRatioMode", 2)?;
    fbx.set_real(id, "AspectWidth", FILM.0)?;
    fbx.set_real(id, "AspectHeight", FILM.1)?;
    match camera.projection {
        Projection::Perspective { yfov } => {
            // The lens that sees `yfov` over the film's height.
            let tangent = (f64::from(yfov) * 0.5).tan();
            let across = 2. * (tangent * FILM.0 / FILM.1).atan();
            fbx.set_int(id, "CameraProjectionType", 0)?;
            fbx.set_int(id, "ApertureMode", 3)?;
            fbx.set_real(id, "FocalLength", FILM.1 * 0.5 / tangent)?;
            fbx.set_real(id, "FieldOfView", across.to_degrees())?;
            fbx.set_real(id, "FieldOfViewX", across.to_degrees())?;
            fbx.set_real(id, "FieldOfViewY", f64::from(yfov).to_degrees())?;
        }
        Projection::Orthographic { xmag, ymag } => {
            fbx.set_int(id, "CameraProjectionType", 1)?;
            fbx.set_real(id, "OrthoZoom", 2. * f64::from(xmag.max(ymag)))?;
        }
    }
    fbx.set_real(id, "NearPlane", f64::from(camera.near) * 100.)?;
    if let Some(far) = camera.far {
        fbx.set_real(id, "FarPlane", f64::from(far) * 100.)?;
    }
    Ok(node)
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

fn write_light(fbx: &mut Scene, light: &Light) -> Result<Node, String> {
    let node = fbx.create_node(&light.name);
    place(fbx, node, y_up(matrix(&light.transform)) * light_axes())?;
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
    inverse_bind: Matrix,
}

struct RigNodes {
    armature: Node,
    joints: Vec<JointNode>,
}

/// Change the world axes and the translation units, not the node's scale.
fn file_bind(m: Mat4) -> DMat4 {
    let mut m = y_up(m);
    m.w_axis = (m.w_axis.truncate() * 100.).extend(1.);
    m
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

fn write_rig(fbx: &mut Scene, rig: &Rig) -> Result<RigNodes, String> {
    let armature = fbx.create_node(&rig.name);
    place_pose(fbx, armature, rig_pose(y_up(rig.world))?);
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
        place_pose(fbx, node, rig_pose(joint_local(parent_world, joint.pose))?);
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
            inverse_bind: Matrix {
                m: bind.inverse().to_cols_array(),
            },
        });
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
    // Geometry is baked in world space, so its node has an identity bind.
    let mesh_bind = Matrix::IDENTITY;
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
        fbx.skin_cluster_set_transform(cluster, bone.inverse_bind);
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
    animated: &mut Vec<(BlendChannel, &'a Morph)>,
) -> Result<(), String> {
    if mesh.morphs.is_empty() {
        return Ok(());
    }
    let deformer = fbx.create_blend_deformer(data, "");
    let transform = to_centimetres * mesh.matrix();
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
        if !morph.weights.is_empty() {
            animated.push((channel, morph));
        }
    }
    Ok(())
}

struct Timeline<'a> {
    name: &'a str,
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
                (stack, fbx.create_anim_layer(stack, "Layer"))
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
    mut poses: Vec<[Vec3; 3]>,
    current: Option<[Vec3; 3]>,
) -> Result<(), String> {
    let mut previous = None;
    for [_, rotation, _] in &mut poses {
        if let Some(before) = previous {
            *rotation = unroll(before, *rotation);
        }
        previous = Some(*rotation);
    }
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
                    .any(|pose| differs(pose[channel], start[channel]))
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
        for (offset, pose) in poses.iter().enumerate() {
            let time = timeline.ticks(f64::from(first) + offset as f64);
            fbx.anim_add_keyframe_vec3(prop, time, pose[channel], KEYFRAME_LINEAR);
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
            let poses = rig
                .frames
                .iter()
                .map(|&m| rig_pose(y_up(m)))
                .collect::<Result<_, _>>()?;
            write_node_motion(
                fbx,
                timeline,
                nodes.armature,
                first,
                poses,
                Some(rig_pose(y_up(rig.world))?),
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
            let poses = joint
                .frames
                .iter()
                .enumerate()
                .map(|(offset, &world)| {
                    let parent = parent_frames.get(offset).copied().unwrap_or(parent_pose);
                    rig_pose(joint_local(parent, world))
                })
                .collect::<Result<_, _>>()?;
            let current = rig_pose(joint_local(parent_pose, joint.pose))?;
            write_node_motion(fbx, timeline, node.node, first, poses, Some(current))?;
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
            // A mesh's vertices are already where its rest transform puts
            // them: its node carries only the motion away from there.
            let frame_matrix = |transform: &[f32; 12]| match motion.target {
                Target::Mesh(mesh) => {
                    let rest = y_up(model.meshes[mesh].matrix());
                    y_up(matrix(transform)) * rest.inverse()
                }
                Target::Camera(_) => y_up(matrix(transform)) * camera_axes(),
                Target::Light(_) => y_up(matrix(transform)) * light_axes(),
            };
            let poses = motion
                .transforms
                .iter()
                .map(|transform| {
                    pose(frame_matrix(transform))
                        .ok_or("an animated object has a non-finite transform")
                })
                .collect::<Result<_, _>>()?;
            write_node_motion(fbx, &mut timeline, node, motion.first_frame, poses, None)?;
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
/// Write the model's meshes, cameras, lights, rigs and motions.
/// Returns the file's size in bytes.
pub fn write(model: &Model, path: &Path) -> Result<u64, String> {
    write_at(model, path, 24.)
}

/// [`write`], with the frame rate the model's motions are keyed at.
pub fn write_at(model: &Model, path: &Path, fps: f64) -> Result<u64, String> {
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
    // Each image is embedded once, under a file name its bytes can be saved as.
    let mut videos = Vec::with_capacity(model.textures.len());
    for texture in &model.textures {
        let extension = match image::guess_format(&texture.bytes) {
            Ok(format) => format.extensions_str().first().copied().unwrap_or("png"),
            Err(_) => "png",
        };
        let file = if texture
            .name
            .to_ascii_lowercase()
            .ends_with(&format!(".{extension}"))
        {
            texture.name.clone()
        } else {
            format!("{}.{extension}", texture.name)
        };
        let video = fbx.create_video(&texture.name);
        fbx.video_set_filename(video, &file);
        fbx.video_set_relative_filename(video, &file);
        fbx.video_set_content(video, &texture.bytes);
        videos.push((video, file));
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
            fbx.material_set_texture(handle, property, texture);
        }
        materials.push(handle);
    }
    // Faces without a material share one neutral material where others have one.
    let mut neutral = None;
    let to_centimetres = Mat4::from_scale(glam::Vec3::splat(100.0)) * z_up_to_y_up();
    let mut nodes: HashMap<Target, Node> = HashMap::new();
    let rig_nodes = model
        .rigs
        .iter()
        .map(|rig| write_rig(&mut fbx, rig))
        .collect::<Result<Vec<_>, _>>()?;
    let mut morphs = Vec::new();
    for (index, source) in model.meshes.iter().enumerate() {
        if source.face_count() == 0 {
            continue;
        }
        let mut mesh = Mesh {
            transform: source.transform,
            positions: source.positions.clone(),
            face_offsets: source.face_offsets.clone(),
            corners: source.corners.clone(),
            normals: source.normals.clone(),
            uvs: source.uvs.clone(),
            extra_uvs: source.extra_uvs.clone(),
            colors: source.colors.clone(),
            ..Mesh::named("")
        };
        mesh.bake();
        mesh.apply(to_centimetres);
        let node = fbx.create_node(&source.name);
        let data = fbx.create_mesh(&source.name);
        let vec3 = |p: &[f32; 3]| Vec3 {
            x: f64::from(p[0]),
            y: f64::from(p[1]),
            z: f64::from(p[2]),
        };
        let vertices: Vec<Vec3> = mesh.positions.iter().map(vec3).collect();
        fbx.mesh_set_vertices(data, &vertices);
        let indices: Vec<i32> = mesh.corners.iter().map(|&v| v as i32).collect();
        let offsets: Vec<i32> = mesh.face_offsets.iter().map(|&o| o as i32).collect();
        fbx.mesh_set_polygons(data, &indices, &offsets)?;
        if !mesh.normals.is_empty() {
            let normals: Vec<Vec3> = mesh.normals.iter().map(vec3).collect();
            fbx.mesh_set_normals(data, &normals, AttributeMapping::PolygonVertex);
        }
        if !mesh.uvs.is_empty() {
            let uvs: Vec<Vec2> = mesh
                .uvs
                .iter()
                .map(|uv| Vec2 {
                    x: f64::from(uv[0]),
                    y: f64::from(uv[1]),
                })
                .collect();
            fbx.mesh_set_uvs(data, 0, "UVMap", &uvs, AttributeMapping::PolygonVertex);
        }
        for (uv_ch, (uv_name, uv_vals)) in mesh.extra_uvs.iter().enumerate() {
            if uv_vals.len() == mesh.corners.len() {
                let uvs: Vec<Vec2> = uv_vals
                    .iter()
                    .map(|uv| Vec2 {
                        x: f64::from(uv[0]),
                        y: f64::from(uv[1]),
                    })
                    .collect();
                fbx.mesh_set_uvs(
                    data,
                    (uv_ch + 1) as i32,
                    uv_name,
                    &uvs,
                    AttributeMapping::PolygonVertex,
                );
            }
        }
        for (col_ch, (col_name, col_vals)) in mesh.colors.iter().enumerate() {
            if col_vals.len() == mesh.corners.len() {
                let cols: Vec<Vec4> = col_vals
                    .iter()
                    .map(|c| Vec4 {
                        x: f64::from(c[0]),
                        y: f64::from(c[1]),
                        z: f64::from(c[2]),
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
        write_morphs(&mut fbx, source, data, to_centimetres, &mut morphs)?;
    }
    for (index, camera) in model.cameras.iter().enumerate() {
        nodes.insert(Target::Camera(index), write_camera(&mut fbx, camera)?);
    }
    for (index, light) in model.lights.iter().enumerate() {
        nodes.insert(Target::Light(index), write_light(&mut fbx, light)?);
    }
    write_motions(&mut fbx, model, &nodes, &rig_nodes, &morphs, fps)?;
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
fn read_optics(node: &ufbx::Node, index: usize, model: &mut Model) -> Option<Target> {
    let name: &str = node.element.name.as_ref();
    let transform = affine(&node.node_to_world);
    if let Some(camera) = node.camera.as_ref() {
        let projection = if camera.projection_mode == ufbx::ProjectionMode::Orthographic {
            Projection::Orthographic {
                xmag: (camera.orthographic_size.x * 0.5) as f32,
                ymag: (camera.orthographic_size.y * 0.5) as f32,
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
            near: camera.near_plane as f32,
            far: Some(camera.far_plane as f32),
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

/// Move a skinned mesh's vertices and normals to where the bind pose holds
/// them in the world, by the weighted sum of its bones' bind matrices, and
/// leave the mesh no transform of its own. A vertex no bone holds stays where
/// `unheld`, the mesh node's transform, puts it.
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
        let turned = blend.transform_vector3(glam::DVec3::from(normal.map(f64::from)));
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

/// The deformer's bones at their bind pose as a [`Skin`], each vertex's
/// joints and weights, and each bone's matrix from the geometry to the world
/// at the bind pose.
fn read_skin(
    name: &str,
    deformer: &ufbx::SkinDeformer,
    vertices: usize,
) -> Result<(Skin, Weights, Vec<DMat4>), String> {
    let clusters: Vec<_> = deformer
        .clusters
        .iter()
        .filter_map(|cluster| cluster.bone_node.as_ref().map(|bone| (cluster, bone)))
        .collect();
    let slot_of = |id: u32| {
        clusters
            .iter()
            .position(|(_, bone)| bone.element.element_id == id)
    };
    let head = |slot: usize| {
        let m = &clusters[slot].0.bind_to_world;
        glam::DVec3::new(m.m03, m.m13, m.m23)
    };
    let mut parents = Vec::with_capacity(clusters.len());
    for (_, bone) in &clusters {
        // The nearest ancestor that is a bone of this skin.
        let mut ancestor = bone.parent.as_ref();
        let mut parent = None;
        while let Some(node) = ancestor {
            if let Some(slot) = slot_of(node.element.element_id) {
                parent = Some(slot);
                break;
            }
            ancestor = node.parent.as_ref();
        }
        parents.push(parent);
    }
    let mut joints = Vec::with_capacity(clusters.len());
    for (slot, (cluster, bone)) in clusters.iter().enumerate() {
        let start = head(slot);
        let children: Vec<usize> = (0..clusters.len())
            .filter(|&other| parents[other] == Some(slot))
            .collect();
        // A bone reaches its only child; otherwise it runs along its own Y
        // for as far as its parent is away.
        let tail = match children[..] {
            [child] if head(child).distance(start) > 1e-4 => head(child),
            _ => {
                let reach = parents[slot]
                    .map(|parent| head(parent).distance(start))
                    .filter(|reach| *reach > 1e-4)
                    .unwrap_or(0.1);
                let m = &cluster.bind_to_world;
                let along = glam::DVec3::new(m.m01, m.m11, m.m21).normalize_or_zero();
                let along = if along == glam::DVec3::ZERO {
                    glam::DVec3::Z
                } else {
                    along
                };
                start + along * reach
            }
        };
        if !(start.is_finite() && tail.is_finite()) {
            return Err(format!("the skin of '{name}' has a non-finite bone"));
        }
        let label: &str = bone.element.name.as_ref();
        joints.push(Joint {
            name: if label.is_empty() {
                format!("Bone_{slot}")
            } else {
                label.to_owned()
            },
            head: start.as_vec3().to_array(),
            tail: tail.as_vec3().to_array(),
            parent: parents[slot],
        });
    }
    let mut weights = vec![Vec::new(); vertices];
    for (slot, (cluster, _)) in clusters.iter().enumerate() {
        for (&vertex, &weight) in cluster.vertices.iter().zip(cluster.weights.iter()) {
            let held = weights
                .get_mut(vertex as usize)
                .ok_or_else(|| format!("the skin of '{name}' weights a vertex it has not got"))?;
            if weight.is_finite() && weight > 0. {
                held.push((slot as u32, weight.min(1.) as f32));
            }
        }
    }
    let skin = Skin {
        name: format!("{name}_Armature"),
        joints,
    };
    // Where each bone held the geometry when it was bound.
    let bound = clusters
        .iter()
        .map(|(cluster, _)| dmat(&cluster.bind_to_world) * dmat(&cluster.geometry_to_bone))
        .collect();
    Ok((skin, weights, bound))
}
/// Bake each animation stack to the world transform of every object, bone and morph channel it moves,
/// once a frame.
#[allow(clippy::too_many_arguments)]
fn read_motions(
    scene: &ufbx::Scene,
    placed: &[(usize, Target)],
    bone_refs: &[(u32, usize, usize)],
    morph_refs: &[(u32, usize, usize)],
    fps: f64,
    model: &mut Model,
) -> Result<(), String> {
    // Map element_id -> index in scene.nodes and scene.blend_channels
    let node_by_id: HashMap<u32, usize> = scene
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.element.element_id, i))
        .collect();
    let chan_by_id: HashMap<u32, usize> = scene
        .blend_channels
        .iter()
        .enumerate()
        .map(|(i, c)| (c.element.element_id, i))
        .collect();
    let resolved_bones: Vec<(usize, usize, usize)> = bone_refs
        .iter()
        .filter_map(|&(eid, skin, joint)| node_by_id.get(&eid).map(|&ni| (ni, skin, joint)))
        .collect();
    let resolved_morphs: Vec<(usize, usize, usize)> = morph_refs
        .iter()
        .filter_map(|&(eid, mesh, target)| chan_by_id.get(&eid).map(|&ci| (ci, mesh, target)))
        .collect();

    for stack in scene.anim_stacks.iter() {
        let name: &str = stack.element.name.as_ref();
        let (begin, end) = (stack.time_begin, stack.time_end);
        if !(begin.is_finite() && end.is_finite() && end >= begin) {
            continue;
        }
        let first = (begin * fps + 1e-3).floor() as i64;
        let last = ((end * fps - 1e-3).ceil() as i64).max(first);
        let first_frame = i32::try_from(first)
            .map_err(|_| format!("animation '{name}' starts outside the frame range"))?;
        i32::try_from(last)
            .map_err(|_| format!("animation '{name}' ends outside the frame range"))?;
        let mut series: Vec<Vec<[f32; 12]>> = vec![Vec::new(); placed.len()];
        let mut bone_series: Vec<Vec<[f32; 12]>> = vec![Vec::new(); resolved_bones.len()];
        let mut morph_series: Vec<Vec<f32>> = vec![Vec::new(); resolved_morphs.len()];
        for frame in first..=last {
            let pose = ufbx::evaluate_scene(
                scene,
                &stack.anim,
                frame as f64 / fps,
                ufbx::EvaluateOpts::default(),
            )
            .map_err(|e| {
                format!(
                    "cannot evaluate animation '{name}': {}",
                    e.description.as_ref() as &str
                )
            })?;
            for ((node, target), transforms) in placed.iter().zip(&mut series) {
                let node = pose
                    .nodes
                    .get(*node)
                    .ok_or("an animated FBX scene lost a node")?;
                transforms.push(affine(match target {
                    Target::Mesh(_) => &node.geometry_to_world,
                    Target::Camera(_) | Target::Light(_) => &node.node_to_world,
                }));
            }
            for (&(node_idx, _, _), transforms) in resolved_bones.iter().zip(&mut bone_series) {
                if let Some(node) = pose.nodes.get(node_idx) {
                    transforms.push(affine(&node.node_to_world));
                }
            }
            for (&(chan_idx, _, _), weights) in resolved_morphs.iter().zip(&mut morph_series) {
                if let Some(ch) = pose.blend_channels.get(chan_idx) {
                    weights.push(ch.weight as f32);
                }
            }
        }
        let index = model.animations.len();
        let mut moved = false;
        for ((_, target), transforms) in placed.iter().zip(series) {
            if transforms.iter().flatten().any(|v| !v.is_finite()) {
                return Err(format!("animation '{name}' has a non-finite transform"));
            }
            let still = transforms.windows(2).all(|pair| {
                pair[0]
                    .iter()
                    .zip(pair[1])
                    .all(|(a, b)| (a - b).abs() <= 1e-6 * a.abs().max(1.))
            });
            if !still {
                moved = true;
                model.motions.push(Motion {
                    animation: index,
                    target: *target,
                    first_frame,
                    transforms,
                });
            }
        }
        for (&(_, skin, joint), transforms) in resolved_bones.iter().zip(bone_series) {
            if transforms.len() < 2 || transforms.iter().flatten().any(|v| !v.is_finite()) {
                continue;
            }
            let still = transforms.windows(2).all(|pair| {
                pair[0]
                    .iter()
                    .zip(pair[1])
                    .all(|(a, b)| (a - b).abs() <= 1e-6 * a.abs().max(1.))
            });
            if !still {
                moved = true;
                model.bone_motions.push(BoneMotion {
                    animation: index,
                    skin,
                    joint,
                    first_frame,
                    transforms,
                });
            }
        }
        for (&(_, mesh, target), weights) in resolved_morphs.iter().zip(morph_series) {
            if weights.len() < 2 || weights.iter().any(|v| !v.is_finite()) {
                continue;
            }
            let still = weights.windows(2).all(|pair| (pair[0] - pair[1]).abs() <= 1e-5);
            if !still {
                moved = true;
                model.morph_motions.push(MorphMotion {
                    animation: index,
                    mesh,
                    target,
                    first_frame,
                    weights,
                });
            }
        }
        if moved {
            model.animations.push(if name.is_empty() {
                format!("Animation_{index}")
            } else {
                name.to_owned()
            });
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
    // Blender's camera and light look down -Z with +Y up.
    let optic_axes = ufbx::CoordinateAxes {
        right: ufbx::CoordinateAxis::PositiveX,
        up: ufbx::CoordinateAxis::PositiveY,
        front: ufbx::CoordinateAxis::PositiveZ,
    };
    let options = ufbx::LoadOpts {
        target_axes: ufbx::CoordinateAxes::right_handed_z_up(),
        target_unit_meters: 1.0,
        // Geometry is converted, so nodes carry only their own transforms.
        space_conversion: ufbx::SpaceConversion::ModifyGeometry,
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
    let mut bone_refs: Vec<(u32, usize, usize)> = Vec::new();
    let mut morph_refs: Vec<(u32, usize, usize)> = Vec::new();
    let mut skins_by_bones: HashMap<Vec<u32>, usize> = HashMap::new();
    for (node_index, node) in scene.nodes.iter().enumerate() {
        if let Some(target) = read_optics(node, node_index, &mut model) {
            placed.push((node_index, target));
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
                        vals.push([c.x as f32, c.y as f32, c.z as f32, c.w as f32]);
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
                let mut deltas = vec![[0.0f32; 3]; mesh.positions.len()];
                for (&vi, off) in shape.offset_vertices.iter().zip(shape.position_offsets.iter()) {
                    if let Some(slot) = deltas.get_mut(vi as usize) {
                        *slot = [off.x as f32, off.y as f32, off.z as f32];
                    }
                }
                let cname: &str = chan.element.name.as_ref();
                let sname: &str = shape.element.name.as_ref();
                let name = if !cname.is_empty() {
                    cname.to_owned()
                } else if !sname.is_empty() {
                    sname.to_owned()
                } else {
                    format!("Key_{}", mesh.morph_targets.len())
                };
                let target_idx = mesh.morph_targets.len();
                mesh.morph_targets.push(MorphTarget {
                    name,
                    deltas,
                    default_weight: chan.weight as f32,
                });
                morph_refs.push((chan.element.element_id, model_mesh_idx, target_idx));
            }
        }
        if let Some(deformer) = source.skin_deformers.iter().next()
            && deformer.clusters.iter().any(|c| c.bone_node.is_some())
        {
            let (skin, weights, bound) = read_skin(&mesh.name, deformer, mesh.positions.len())?;
            // Deduplicate shared armatures across multiple skinned meshes!
            let bone_ids: Vec<u32> = deformer
                .clusters
                .iter()
                .filter_map(|c| c.bone_node.as_ref().map(|b| b.element.element_id))
                .collect();
            let skin_idx = if let Some(&existing) = skins_by_bones.get(&bone_ids) {
                existing
            } else {
                let idx = model.skins.len();
                for (ji, &eid) in bone_ids.iter().enumerate() {
                    bone_refs.push((eid, idx, ji));
                }
                model.skins.push(skin);
                skins_by_bones.insert(bone_ids, idx);
                idx
            };
            mesh.skin = Some(skin_idx);
            mesh.weights = weights;
            bind(&mut mesh, &bound, dmat(&node.geometry_to_world))?;
        } else {
            // A skinned mesh is placed by its joints, not by its node.
            placed.push((node_index, Target::Mesh(model_mesh_idx)));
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
    if model.meshes.is_empty() && model.cameras.is_empty() && model.lights.is_empty() {
        return Err("the FBX file has no polygon mesh, camera or light".into());
    }
    if !(fps.is_finite() && fps > 0.) {
        return Err("the frame rate to bake the animation at is not positive".into());
    }
    read_motions(&scene, &placed, &bone_refs, &morph_refs, fps, &mut model)?;
    Ok(model)
}

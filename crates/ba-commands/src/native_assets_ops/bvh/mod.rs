//! Native Blender 5.3 `import_anim.bvh` and `export_anim.bvh` over `NativeEngine`.

mod export;

#[cfg(feature = "script")]
use crate::handlers::assets::{Journal, SessionFiles};
#[cfg(feature = "script")]
use crate::native_assets_ops::files::{FileHost, Output};
#[cfg(feature = "script")]
use crate::native_script_ops::HostIoCall;
use ba_core::dom::{Handle, Kind, NativeEngine, ShimError, file_phase};
use ba_protocol::{CommandError, ErrorCode};
use glam::{DMat3, DMat4, DQuat, DVec3, EulerRot, Mat3, Mat4, Quat, Vec3};
#[cfg(feature = "script")]
use serde_json::Value;
use serde_json::json;
#[cfg(feature = "script")]
use std::path::Path;

/// Axis conversion matrix from source (forward, up) into Blender (+Y forward, +Z up).
pub fn axis_conversion(forward: &str, up: &str) -> Result<DMat4, String> {
    let parse = |s: &str| -> Result<(usize, f64), String> {
        let (sign, ch) = match s.as_bytes() {
            [b'-', c] => (-1.0, *c),
            [c] => (1.0, *c),
            _ => return Err(format!("invalid axis '{s}'")),
        };
        let idx = match ch {
            b'X' => 0,
            b'Y' => 1,
            b'Z' => 2,
            _ => return Err(format!("invalid axis '{s}'")),
        };
        Ok((idx, sign))
    };
    let (fa, fs) = parse(forward)?;
    let (ua, us) = parse(up)?;
    if fa == ua {
        return Err("axis_forward and axis_up cannot be the same axis".into());
    }
    let mut cols = [DVec3::ZERO; 3];
    cols[fa] = DVec3::new(0.0, fs, 0.0);
    cols[ua] = DVec3::new(0.0, 0.0, us);
    let rem = 3 - fa - ua;
    let (j, k) = if (rem + 1) % 3 == fa { (fa, ua) } else { (ua, fa) };
    cols[rem] = cols[j].cross(cols[k]);
    Ok(DMat4::from_cols(
        cols[0].extend(0.0),
        cols[1].extend(0.0),
        cols[2].extend(0.0),
        DVec3::ZERO.extend(1.0),
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Channel {
    XPos,
    YPos,
    ZPos,
    XRot,
    YRot,
    ZRot,
}

#[derive(Clone, Debug)]
struct BvhNode {
    name: String,
    parent: Option<usize>,
    offset: DVec3,
    end_site: Option<DVec3>,
    channels: Vec<Channel>,
    children: Vec<usize>,
}

#[derive(Clone, Debug)]
struct BvhFile {
    nodes: Vec<BvhNode>,
    frame_time: Option<f64>,
    frames: Vec<Vec<f64>>,
}

fn parse_bvh(text: &str) -> Result<BvhFile, String> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut pos = 0usize;
    let next = |pos: &mut usize| -> Result<&str, String> {
        let t = tokens
            .get(*pos)
            .copied()
            .ok_or_else(|| "unexpected end of BVH file".to_owned())?;
        *pos += 1;
        Ok(t)
    };
    let expect = |pos: &mut usize, word: &str| -> Result<(), String> {
        let t = next(pos)?;
        if !t.eq_ignore_ascii_case(word) {
            return Err(format!("BVH: expected '{word}', got '{t}'"));
        }
        Ok(())
    };
    let parse_f64 = |pos: &mut usize| -> Result<f64, String> {
        let t = next(pos)?;
        let number = t.parse::<f64>().map_err(|_| format!("BVH: invalid number '{t}'"))?;
        if !number.is_finite() {
            return Err(format!("BVH: non-finite number '{t}'"));
        }
        Ok(number)
    };

    expect(&mut pos, "HIERARCHY")?;
    let mut nodes: Vec<BvhNode> = Vec::new();
    let mut names = std::collections::HashSet::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut total_channels = 0usize;

    while pos < tokens.len() {
        let kw = tokens[pos];
        if kw.eq_ignore_ascii_case("MOTION") {
            pos += 1;
            break;
        }
        if kw.eq_ignore_ascii_case("ROOT") || kw.eq_ignore_ascii_case("JOINT") {
            pos += 1;
            let mut name = match tokens.get(pos) {
                Some(&word) if word != "{" && word != "}" => next(&mut pos)?.to_owned(),
                _ => return Err(format!("BVH: {kw} is missing its joint name")),
            };
            while tokens.get(pos).is_some_and(|&word| word != "{" && word != "}") {
                name.push('_');
                name.push_str(next(&mut pos)?);
            }
            expect(&mut pos, "{")?;
            if !names.insert(name.clone()) {
                name = (1..)
                    .map(|i| format!("{name}.{i:03}"))
                    .find(|name| names.insert(name.clone()))
                    .expect("finite BVH names");
            }
            let parent = stack.last().copied();
            let idx = nodes.len();
            nodes.push(BvhNode {
                name,
                parent,
                offset: DVec3::ZERO,
                end_site: None,
                channels: Vec::new(),
                children: Vec::new(),
            });
            if let Some(p) = parent {
                nodes[p].children.push(idx);
            }
            stack.push(idx);
        } else if kw.eq_ignore_ascii_case("OFFSET") {
            pos += 1;
            let x = parse_f64(&mut pos)?;
            let y = parse_f64(&mut pos)?;
            let z = parse_f64(&mut pos)?;
            let cur = *stack.last().ok_or("BVH: OFFSET outside joint")?;
            nodes[cur].offset = DVec3::new(x, y, z);
        } else if kw.eq_ignore_ascii_case("CHANNELS") {
            pos += 1;
            let count: usize = next(&mut pos)?
                .parse()
                .map_err(|_| "BVH: invalid CHANNELS count")?;
            let cur = *stack.last().ok_or("BVH: CHANNELS outside joint")?;
            let joint = &mut nodes[cur];
            if !joint.channels.is_empty() {
                return Err(format!("BVH: joint '{}' declares CHANNELS more than once", joint.name));
            }
            let mut seen = 0u8;
            let mut rotations = 0;
            for _ in 0..count {
                let cname = next(&mut pos)
                    .map_err(|error| format!("BVH: joint '{}': invalid CHANNELS: {error}", joint.name))?;
                let (ch, index) = match cname.to_ascii_lowercase().as_str() {
                    "xposition" => (Channel::XPos, 0),
                    "yposition" => (Channel::YPos, 1),
                    "zposition" => (Channel::ZPos, 2),
                    "xrotation" => (Channel::XRot, 3),
                    "yrotation" => (Channel::YRot, 4),
                    "zrotation" => (Channel::ZRot, 5),
                    other => return Err(format!("BVH: unknown channel '{other}' in CHANNELS for joint '{}'", joint.name)),
                };
                let bit = 1 << index;
                if seen & bit != 0 {
                    return Err(format!("BVH: joint '{}' declares channel '{cname}' more than once", joint.name));
                }
                seen |= bit;
                if index >= 3 {
                    rotations += 1;
                }
                joint.channels.push(ch);
            }
            if rotations != 0 && rotations != 3 {
                return Err(format!("BVH: joint '{}' must declare all three rotation channels or none", joint.name));
            }
            total_channels += count;
        } else if kw.eq_ignore_ascii_case("End") {
            pos += 1;
            expect(&mut pos, "Site")?;
            expect(&mut pos, "{")?;
            expect(&mut pos, "OFFSET")?;
            let x = parse_f64(&mut pos)?;
            let y = parse_f64(&mut pos)?;
            let z = parse_f64(&mut pos)?;
            expect(&mut pos, "}")?;
            let cur = *stack.last().ok_or("BVH: End Site outside joint")?;
            nodes[cur].end_site = Some(DVec3::new(x, y, z));
        } else if kw == "}" {
            pos += 1;
            stack.pop().ok_or("BVH: unmatched '}'")?;
        } else {
            return Err(format!("BVH: unexpected token '{kw}' in HIERARCHY"));
        }
    }
    if nodes.is_empty() {
        return Err("BVH: no joints found".into());
    }
    // Parse MOTION header
    let mut frame_count = 0usize;
    let mut frame_time = None;
    if pos < tokens.len() {
        let tok = next(&mut pos)?;
        if tok.eq_ignore_ascii_case("Frames:") {
            frame_count = next(&mut pos)?
                .parse()
                .map_err(|_| "BVH: invalid Frames count")?;
        } else if let Some(rest) = tok.strip_prefix("Frames:") {
            frame_count = rest.parse().map_err(|_| "BVH: invalid Frames count")?;
        }
    }
    if pos < tokens.len() && tokens[pos].eq_ignore_ascii_case("Frame") {
        pos += 1;
        let tok = next(&mut pos)?;
        if tok.eq_ignore_ascii_case("Time:") {
            frame_time = Some(parse_f64(&mut pos)?);
        }
    }
    if frame_count > 1_000_000 || frame_count.saturating_mul(total_channels) > 32_000_000 {
        return Err("BVH: motion sample limit exceeded".into());
    }
    let mut frames = Vec::with_capacity(frame_count.min(
        tokens.len().saturating_sub(pos) / total_channels.max(1)
    ));
    for _ in 0..frame_count {
        if pos + total_channels > tokens.len() {
            break;
        }
        let mut row = Vec::with_capacity(total_channels);
        for _ in 0..total_channels {
            row.push(parse_f64(&mut pos)?);
        }
        frames.push(row);
    }
    Ok(BvhFile {
        nodes,
        frame_time,
        frames,
    })
}

impl BvhNode {
    fn rotation_order(&self) -> String {
        let order: String = self.channels.iter().filter_map(|channel| Some(match channel {
            Channel::XRot => 'X',
            Channel::YRot => 'Y',
            Channel::ZRot => 'Z',
            _ => return None,
        })).collect();
        if export::euler_order(&order).is_some() { order } else { "XYZ".into() }
    }

    fn has_location(&self) -> bool {
        self.channels.iter().any(|c| matches!(c, Channel::XPos | Channel::YPos | Channel::ZPos))
    }

    fn has_rotation(&self) -> bool {
        self.channels.iter().any(|c| matches!(c, Channel::XRot | Channel::YRot | Channel::ZRot))
    }

    fn motion(&self, samples: &[f64], scale: f32) -> (Vec3, Vec3, DMat3) {
        let mut location = Vec3::ZERO;
        let mut euler = Vec3::ZERO;
        let mut rotation = DMat3::IDENTITY;
        for (&channel, &sample) in self.channels.iter().zip(samples) {
            let angle = sample.to_radians() as f32;
            match channel {
                Channel::XPos => location.x = sample as f32 * scale,
                Channel::YPos => location.y = sample as f32 * scale,
                Channel::ZPos => location.z = sample as f32 * scale,
                Channel::XRot => { euler.x = angle; rotation *= DMat3::from_rotation_x(f64::from(angle)); }
                Channel::YRot => { euler.y = angle; rotation *= DMat3::from_rotation_y(f64::from(angle)); }
                Channel::ZRot => { euler.z = angle; rotation *= DMat3::from_rotation_z(f64::from(angle)); }
            }
        }
        (location, euler, rotation)
    }
}

struct ImportOptions<'a> {
    scale: f32,
    frame_start: i32,
    forward: &'a str,
    up: &'a str,
    rotate_mode: &'a str,
    target: &'a str,
    scale_fps: bool,
    update_fps: bool,
    extend_scene: bool,
}

/// Import BVH text directly into `engine` as a rigged, animated Armature.
#[allow(clippy::too_many_arguments)]
pub fn import_bvh_str(
    engine: &mut NativeEngine,
    text: &str,
    name: &str,
    global_scale: f64,
    frame_start: i32,
    axis_forward: &str,
    axis_up: &str,
    update_scene_fps: bool,
    update_scene_duration: bool,
) -> Result<String, CommandError> {
    let options = ImportOptions {
        scale: global_scale as f32,
        frame_start,
        forward: axis_forward,
        up: axis_up,
        rotate_mode: "NATIVE",
        target: "ARMATURE",
        scale_fps: false,
        update_fps: update_scene_fps,
        extend_scene: update_scene_duration,
    };
    import_clip(engine, text, name, options).map(|mut names| names.remove(0))
}

fn rotation_mode_code(mode: &str) -> Result<i64, ShimError> {
    Ok(match mode {
        "AXIS_ANGLE" => -1,
        "QUATERNION" => 0,
        "XYZ" => 1,
        "XZY" => 2,
        "YXZ" => 3,
        "YZX" => 4,
        "ZXY" => 5,
        "ZYX" => 6,
        _ => return Err(ShimError::value(format!("invalid rotation mode '{mode}'"))),
    })
}

fn import_clip(engine: &mut NativeEngine, text: &str, name: &str, options: ImportOptions<'_>) -> Result<Vec<String>, CommandError> {
    let bvh = {
        let _phase = file_phase("bvh.parse");
        parse_bvh(text).map_err(|e| CommandError::new(ErrorCode::BlenderError, e))?
    };
    let _prepare_phase = file_phase("bvh.prepare");
    let axis = axis_conversion(options.forward, options.up)
        .map_err(|e| CommandError::new(ErrorCode::ValidationError, e))?;
    if !options.scale.is_finite() || options.scale <= 0.0 {
        return Err(CommandError::new(ErrorCode::ValidationError, "BVH requires a positive global scale"));
    }
    let mut heads = Vec::with_capacity(bvh.nodes.len());
    let mut tails = Vec::with_capacity(bvh.nodes.len());
    let mut local_tails = Vec::with_capacity(bvh.nodes.len());
    let mut offsets = Vec::with_capacity(bvh.nodes.len());
    let mut columns = 0;
    for node in &bvh.nodes {
        let offset = node.offset.as_vec3() * options.scale;
        heads.push(node.parent.map_or(offset, |parent| heads[parent] + offset));
        offsets.push(columns);
        columns += node.channels.len();
    }
    for (i, node) in bvh.nodes.iter().enumerate() {
        let head = heads[i];
        let local_head = node.offset.as_vec3() * options.scale;
        let (mut tail, mut local_tail) = if let Some(end) = node.end_site {
            let relative = end.as_vec3() * options.scale;
            (head + relative, local_head + relative)
        } else if node.children.is_empty() {
            (head, local_head)
        } else {
            let inverse = (1.0 / node.children.len() as f64) as f32;
            let world = node.children.iter().map(|&c| heads[c]).sum::<Vec3>() * inverse;
            let local = node.children.iter()
                .map(|&c| bvh.nodes[c].offset.as_vec3() * options.scale).sum::<Vec3>() * inverse;
            (world, local_head + local)
        };
        if (local_tail - local_head).length() <= 0.001 * options.scale {
            tail.y += options.scale / 10.0;
            local_tail.y += options.scale / 10.0;
        }
        tails.push(tail);
        local_tails.push(local_tail);
    }
    drop(_prepare_phase);

    let _transaction_phase = file_phase("bvh.transaction");
    let result = engine.transaction(|engine| {
        let scene = engine.active_scene()?;
        let integer_fps = engine.get_json(scene, "render.fps")?.as_f64().unwrap_or(24.0);
        let mut rate = integer_fps / engine.get_json(scene, "render.fps_base")?.as_f64().unwrap_or(1.0);
        let dt = bvh.frame_time.unwrap_or(1.0 / rate);
        if options.update_fps && dt > 0.0 {
            rate = dt.recip();
            let rounded = rate.round_ties_even().clamp(1.0, 32767.0);
            engine.set_json(scene, "render.fps", json!(rounded as i64))?;
            engine.set_json(scene, "render.fps_base", json!(rounded / rate))?;
        }
        let scaled = options.scale_fps && !options.update_fps && bvh.frame_time.is_some();
        let len = bvh.frames.len() as f64;
        if options.extend_scene && len > 0.0 {
            let end = f64::from(options.frame_start) - 1.0 + if scaled { (len * dt * rate).ceil() } else { len };
            let before = engine.get_json(scene, "frame_end")?.as_f64().unwrap_or(250.0);
            if end > before { engine.set_json(scene, "frame_end", json!(end as i64))?; }
        }
        let result = if options.target == "OBJECT" {
            import_objects(engine, &bvh, &heads, &tails, &offsets, &options)?
        } else {
            let data = engine.create(Kind::Armature, name)?;
            let object = engine.create_object(name, Some(data))?;
            let mut bones = Vec::with_capacity(heads.len());
            let mut rest = Vec::with_capacity(heads.len());
            let mut short = vec![false; heads.len()];
            let (length_sum, count) = bvh.nodes.iter().zip(&local_tails)
                .map(|(node, &tail)| (tail - node.offset.as_vec3() * options.scale).length())
                .filter(|&length| length > 0.0)
                .fold((0.0, 0), |(sum, count), length| (sum + f64::from(length), count + 1));
            let average = if count == 0 { 0.1 } else { (length_sum / f64::from(count)) as f32 };
            for (i, node) in bvh.nodes.iter().enumerate() {
                let mut source_head = heads[i];
                let mut source_tail = tails[i];
                if (source_tail - source_head).length() < 0.001 {
                    short[i] = true;
                    let parent_axis = node.parent.map_or(Vec3::ZERO, |p| {
                        local_tails[p] - bvh.nodes[p].offset.as_vec3() * options.scale
                    });
                    source_tail += if parent_axis.length_squared() > 0.0 {
                        parent_axis
                    } else {
                        Vec3::Y * average
                    };
                }
                let connected = !node.has_location() && node.parent.is_some_and(|p| {
                    !short[p] && local_tails[p] == node.offset.as_vec3() * options.scale
                });
                if connected {
                    source_head = tails[node.parent.unwrap()];
                }
                let bone = engine.create_bone_with_roll(
                    data, &node.name, source_head.to_array(), source_tail.to_array(),
                    node.parent.map(|p| bones[p]), 0.0,
                )?;
                if connected {
                    engine.set_edit_bone_use_connect(bone, true)?;
                }
                bones.push(bone);
                rest.push(Mat3::from_mat4(Mat4::from_cols_array(
                    &engine.value(bone)?.floats("arm_mat"),
                )).as_dmat3());
            }
            let pose = engine.ensure_object_pose(object)?.ok_or_else(|| ShimError::missing("missing BVH pose"))?;
            let channels = engine.collection_items(pose, "bones")?;
            let action = engine.create(Kind::Action, name)?;
            let slot = engine.action_slot_new(action, "OBJECT", "Slot")?;
            let layer = engine.action_layer_new(action, "Layer")?;
            let strip = engine.action_strip_new(layer, "KEYFRAME")?;
            let bag = engine.action_channelbag(strip, slot, true)?.ok_or_else(|| ShimError::missing("missing BVH channel bag"))?;
            let adt = engine.animation_data_create(object)?;
            engine.action_binding_set(adt, Some(action), false)?;
            engine.action_binding_set(adt, Some(slot), true)?;
            let step = if scaled && dt > 0.0 { integer_fps * dt } else { 1.0 };
            let mut modes = Vec::with_capacity(bones.len());
            {
                let _phase = file_phase("bvh.modes");
                for (node, &channel) in bvh.nodes.iter().zip(&channels) {
                    let native = node.rotation_order();
                    let mode = if options.rotate_mode == "NATIVE" { &native } else { options.rotate_mode };
                    modes.push(rotation_mode_code(mode)?);
                }
                engine.set_pose_rotation_modes(&channels, &modes)?;
            }
            let mut groups = Vec::with_capacity(bones.len());
            {
                let _phase = file_phase("bvh.keys");
                for (i, (node, &bone)) in bvh.nodes.iter().zip(&bones).enumerate() {
                    let bone_name = engine.value(bone)?.string("name").to_owned();
                    let native = node.rotation_order();
                    let mode = if options.rotate_mode == "NATIVE" { &native } else { options.rotate_mode };
                    let mut locations = Vec::new();
                    let mut rotations = Vec::new();
                    let mut prev = DVec3::ZERO;
                    let order: String = mode.chars().rev().collect();
                    let euler = export::euler_order(&order);
                    for (frame, row) in bvh.frames.iter().enumerate() {
                        let time = f64::from(options.frame_start.max(1)) + frame as f64 * step;
                        let (loc, _, rotation) = node.motion(&row[offsets[i]..], options.scale);
                        if node.has_location() {
                            let offset = node.offset.as_vec3() * options.scale;
                            let delta = rest[i].transpose() * (loc - offset).as_dvec3();
                            locations.push((time, delta.as_vec3().to_array().to_vec()));
                        }
                        if node.has_rotation() {
                            let matrix = rest[i].transpose() * rotation * rest[i];
                            let values = if let Some(euler) = euler {
                                // Blender Euler modes are extrinsic; Glam takes the reverse
                                // intrinsic order and returns angles in that order.
                                prev = export::compatible_euler(matrix, euler, prev);
                                xyz(&order, prev).to_vec()
                            } else {
                                let q = DQuat::from_mat3(&matrix).normalize();
                                let q = if q.w < 0.0 { -q } else { q };
                                vec![q.w as f32, q.x as f32, q.y as f32, q.z as f32]
                            };
                            rotations.push((time, values));
                        }
                    }
                    let path = format!("pose.bones[{}]", serde_json::to_string(&bone_name).unwrap());
                    let position_path = format!("{path}.location");
                    let rotation_path = format!("{path}.{}", if euler.is_none() { "rotation_quaternion" } else { "rotation_euler" });
                    if !locations.is_empty() || !rotations.is_empty() {
                        groups.push((node.name.clone(), vec![
                            (position_path, locations),
                            (rotation_path, rotations),
                        ]));
                    }
                }
            }
            {
                let _phase = file_phase("bvh.groups");
                engine.action_channelbag_append_sampled_groups(bag, &groups, true)?;
            }
            // Blender keys the source-space bones, then assigns the axis matrix
            // to an Euler object and applies its rotation. The f32 quaternion
            // round-trip matters even for a right angle.
            let orientation = Mat3::from_quat(Quat::from_mat3(&Mat3::from_mat4(axis.as_mat4())));
            let [x, y, z] = ba_anim::constraints::rotation_matrix_to_euler(orientation, 1, None);
            let rotation = Mat3::from_euler(EulerRot::ZYX, z, y, x);
            engine.api_armature_transform(data, Mat4::from_mat3(rotation))?;
            engine.select(&[object], Some(object))?;
            vec![engine.value(object)?.id_name().to_owned()]
        };
        {
            let _phase = file_phase("bvh.frame");
            engine.frame_set_subframe(engine.frame(), engine.subframe())?;
        }
        Ok(result)
    }).map_err(ShimError::command_error)?;
    drop(_transaction_phase);
    Ok(result)
}

fn xyz(order: &str, angles: DVec3) -> [f32; 3] {
    let mut xyz = [0.0; 3];
    for (axis, angle) in order.bytes().zip(angles.to_array()) {
        xyz[usize::from(axis - b'X')] = angle as f32;
    }
    xyz
}

fn import_objects(
    engine: &mut NativeEngine,
    bvh: &BvhFile,
    heads: &[Vec3],
    tails: &[Vec3],
    offsets: &[usize],
    options: &ImportOptions<'_>,
) -> ba_core::dom::Result<Vec<String>> {
    let active = engine.active_object();
    let mut objects = Vec::with_capacity(bvh.nodes.len());
    let display = |engine: &mut NativeEngine, object| {
        engine.set_json(object, "empty_display_type", json!("CUBE"))?;
        engine.set_json(object, "empty_display_size", json!(0.1))
    };
    for node in &bvh.nodes {
        let object = engine.create_object(&node.name, None)?;
        display(engine, object)?;
        let rotation: String = node.rotation_order().chars().rev().collect();
        engine.set_json(object, "rotation_mode", json!(rotation))?;
        objects.push(object);
    }
    for (i, node) in bvh.nodes.iter().enumerate() {
        let object = objects[i];
        if let Some(p) = node.parent { engine.set_ptr(object, "parent", Some(objects[p]))?; }
        engine.set_json(object, "location", json!((node.offset.as_vec3() * options.scale).to_array()))?;
        if node.children.is_empty() {
            let tail = engine.create_object(&format!("{}_end", node.name), None)?;
            display(engine, tail)?;
            engine.set_ptr(tail, "parent", Some(object))?;
            engine.set_json(tail, "location", json!((tails[i] - heads[i]).to_array()))?;
            objects.push(tail);
        }
    }
    for (i, node) in bvh.nodes.iter().enumerate() {
        let mut location = Vec::new();
        let mut rotation = Vec::new();
        // The object importer includes the synthetic rest sample before the first motion row.
        for (j, row) in std::iter::once(None).chain(bvh.frames.iter().map(Some)).enumerate() {
            let time = f64::from(options.frame_start.max(1)) + j as f64;
            let (loc, euler, _) = row.map_or((Vec3::ZERO, Vec3::ZERO, DMat3::IDENTITY),
                |row| node.motion(&row[offsets[i]..], options.scale));
            if node.has_location() { location.push((time, (loc - heads[i]).to_array().to_vec())); }
            if node.has_rotation() { rotation.push((time, euler.to_array().to_vec())); }
        }
        if !location.is_empty() || !rotation.is_empty() {
            let object = objects[i];
            let name = engine.value(object)?.id_name().to_owned();
            let action = engine.create(Kind::Action, &format!("{name}Action"))?;
            let slot = engine.action_slot_new(action, "OBJECT", &name)?;
            let layer = engine.action_layer_new(action, "Layer")?;
            let strip = engine.action_strip_new(layer, "KEYFRAME")?;
            let bag = engine.action_channelbag(strip, slot, true)?
                .ok_or_else(|| ShimError::missing("missing BVH channel bag"))?;
            let adt = engine.animation_data_create(object)?;
            engine.action_binding_set(adt, Some(action), false)?;
            engine.action_binding_set(adt, Some(slot), true)?;
            engine.action_channelbag_append_sampled_group(
                bag, "Object Transforms",
                &[("delta_location", &location), ("delta_rotation_euler", &rotation)],
                false,
            )?;
        }
    }
    engine.select(&objects, active)?;
    objects.into_iter().map(|object| Ok(engine.value(object)?.id_name().to_owned())).collect()
}

pub(crate) fn poll(engine: &NativeEngine, active: Option<Handle>) -> bool {
    active.and_then(|object| engine.ptr(object, "data").ok().flatten())
        .is_some_and(|data| engine.value(data).is_ok_and(|value| value.ty() == "bArmature"))
}

/// Export the active Armature object in `engine` as a BVH string.
#[allow(clippy::too_many_arguments)]
pub fn export_bvh_str(
    engine: &mut NativeEngine,
    frame_start: i32,
    frame_end: i32,
    global_scale: f64,
    root_transform_only: bool,
) -> Result<String, CommandError> {
    let object = engine.active_object().filter(|&object| poll(engine, Some(object)))
        .ok_or_else(|| CommandError::new(ErrorCode::ValidationError,
            "export_anim.bvh requires an active Armature object"))?;
    export::write(engine, object, export::Options {
        frames: frame_start..=frame_end,
        scale: global_scale as f32,
        root_transform_only,
        rotate_mode: "NATIVE",
        sort_children: false,
    })
}

/// Host I/O binding for `bpy.ops.import_anim.bvh`.
#[cfg(feature = "script")]
pub fn import(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    let raw = call
        .kwargs
        .get("filepath")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CommandError::new(
                ErrorCode::ValidationError,
                "Operator 'import_anim.bvh' requires 'filepath'",
            )
        })?;
    let global_scale = call
        .kwargs
        .get("global_scale")
        .and_then(Value::as_f64)
        .unwrap_or(1.0);
    let frame_start = call
        .kwargs
        .get("frame_start")
        .and_then(Value::as_i64)
        .unwrap_or(1) as i32;
    let axis_forward = call
        .kwargs
        .get("axis_forward")
        .and_then(Value::as_str)
        .unwrap_or("-Z");
    let axis_up = call
        .kwargs
        .get("axis_up")
        .and_then(Value::as_str)
        .unwrap_or("Y");
    let update_scene_fps = call
        .kwargs
        .get("update_scene_fps")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let update_scene_duration = call
        .kwargs
        .get("update_scene_duration")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let expanded = crate::expand_path(raw, &call.engine.file_path())?;
    let files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    let source = files.source(Path::new(&expanded))?;
    let bytes = files.read(&source)?;
    let text = String::from_utf8_lossy(&bytes);
    let name = source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "BVH".into());
    let objects = import_clip(call.engine, &text, &name, ImportOptions {
        scale: global_scale as f32,
        frame_start,
        forward: axis_forward,
        up: axis_up,
        rotate_mode: call.kwargs.get("rotate_mode").and_then(Value::as_str).unwrap_or("NATIVE"),
        target: call.kwargs.get("target").and_then(Value::as_str).unwrap_or("ARMATURE"),
        scale_fps: call.kwargs.get("use_fps_scale").and_then(Value::as_bool).unwrap_or(false),
        update_fps: update_scene_fps,
        extend_scene: update_scene_duration,
    })?;
    Ok(json!({
        "status": "FINISHED",
        "path": source.to_string_lossy(),
        "objects": objects,
    }))
}

/// Host I/O binding for `bpy.ops.export_anim.bvh`.
#[cfg(feature = "script")]
pub fn export(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    let raw = call
        .kwargs
        .get("filepath")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CommandError::new(
                ErrorCode::ValidationError,
                "Operator 'export_anim.bvh' requires 'filepath'",
            )
        })?;
    let scene = call.engine.active_scene().map_err(ShimError::command_error)?;
    let default_start = call
        .engine
        .get_json(scene, "frame_start")
        .ok()
        .and_then(|v| v.as_i64())
        .unwrap_or(1) as i32;
    let default_end = call
        .engine
        .get_json(scene, "frame_end")
        .ok()
        .and_then(|v| v.as_i64())
        .unwrap_or(default_start as i64) as i32;
    let mut frame_start = call.kwargs.get("frame_start").and_then(Value::as_i64).unwrap_or(0) as i32;
    let mut frame_end = call.kwargs.get("frame_end").and_then(Value::as_i64).unwrap_or(0) as i32;
    if frame_start == 0 && frame_end == 0 {
        frame_start = default_start;
        frame_end = default_end;
    }
    let global_scale = call
        .kwargs
        .get("global_scale")
        .and_then(Value::as_f64)
        .unwrap_or(1.0);
    let root_transform_only = call
        .kwargs
        .get("root_transform_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let expanded = crate::expand_path(raw, &call.engine.file_path())?;
    let mut files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    let dest = files.destination(Path::new(&expanded))?;
    let object = call.active_object.ok_or_else(|| CommandError::new(
        ErrorCode::ValidationError, "export_anim.bvh requires an active Armature object"))?;
    let text = export::write(call.engine, object, export::Options {
        frames: frame_start..=frame_end,
        scale: global_scale as f32,
        root_transform_only,
        rotate_mode: call.kwargs.get("rotate_mode").and_then(Value::as_str).unwrap_or("NATIVE"),
        sort_children: call.kwargs.get("sort_children_by_names").and_then(Value::as_bool).unwrap_or(false),
    })?;
    let bytes = text.into_bytes();
    let len = bytes.len() as u64;
    files.publish(vec![Output::bytes(dest.clone(), bytes)])?;
    Ok(json!({
        "status": "FINISHED",
        "path": dest.to_string_lossy(),
        "bytes": len,
    }))
}
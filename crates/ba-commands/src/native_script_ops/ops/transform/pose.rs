use super::*;
use crate::native_script_ops::ops::armature_edit::flipped_name;
use glam::{DVec4, Mat3, Quat};

/// `BKE_pchan_to_mat4`: the channel transform, whose location a connected bone ignores.
fn channel_matrix(e: &NativeEngine, channel: Handle, connected: bool) -> Rna<DMat4> {
    let value = e.value(channel)?;
    let rotation = Rotation::read(e, channel)?.q;
    let scale = DVec3::from_array(value.floats::<3>("size").map(f64::from));
    let location = if connected { DVec3::ZERO } else { DVec3::from_array(value.floats::<3>("loc").map(f64::from)) };
    let basis = DMat3::from_quat(rotation) * DMat3::from_diagonal(scale);
    Ok(DMat4::from_cols(basis.x_axis.extend(0.), basis.y_axis.extend(0.), basis.z_axis.extend(0.), location.extend(1.)))
}

/// `mat3_normalized_to_eulO`: of the two solutions, the one with the smaller angle sum.
fn euler_of(mode: i64, m: Mat3) -> [f32; 3] {
    let (axes, parity) = match mode {
        2 => ([0, 2, 1], true),
        3 => ([1, 0, 2], true),
        4 => ([1, 2, 0], false),
        5 => ([2, 0, 1], false),
        6 => ([2, 1, 0], true),
        _ => ([0, 1, 2], false),
    };
    let [i, j, k] = axes;
    let at = |column: usize, row: usize| m.col(column)[row];
    let cy = at(i, i).hypot(at(i, j));
    let (mut a, mut b) = ([0.; 3], [0.; 3]);
    if cy > 16. * f32::EPSILON {
        a[i] = at(j, k).atan2(at(k, k));
        a[j] = (-at(i, k)).atan2(cy);
        a[k] = at(i, j).atan2(at(i, i));
        b[i] = (-at(j, k)).atan2(-at(k, k));
        b[j] = (-at(i, k)).atan2(-cy);
        b[k] = (-at(i, j)).atan2(-at(i, i));
    } else {
        a[i] = (-at(k, j)).atan2(at(j, j));
        a[j] = (-at(i, k)).atan2(cy);
        b = a;
    }
    if parity {
        a = a.map(|v| -v);
        b = b.map(|v| -v);
    }
    let size = |v: [f32; 3]| v[0].abs() + v[1].abs() + v[2].abs();
    if size(a) > size(b) { b } else { a }
}

/// `BKE_pchan_mat3_to_rot`: writes the channel's rotation mode without its locks.
fn write_rotation_matrix(e: &mut NativeEngine, channel: Handle, m: Mat3) -> Rna<()> {
    let mode = e.value(channel)?.int("rotmode");
    let mut q = Quat::from_mat3(&m).normalize();
    if q.w < 0. { q = -q; }
    match mode {
        0 => e.set_vec(channel, "rotation_quaternion", &[q.w, q.x, q.y, q.z])?,
        -1 => {
            let (axis, angle) = q.to_axis_angle();
            let axis = if angle.abs() < 1e-7 { glam::Vec3::Y } else { axis };
            e.set_vec(channel, "rotation_axis_angle", &[angle, axis.x, axis.y, axis.z])?;
        }
        _ => e.set_vec(channel, "rotation_euler", &euler_of(mode, m))?,
    }
    Ok(())
}

struct Mirrored {
    source: Handle,
    target: Handle,
    /// `POSE_MIRROR_RELATIVE` keeps the target's offset from the mirrored source.
    offset: DMat4,
}

fn flip() -> DMat4 {
    DMat4::from_scale(DVec3::new(-1., 1., 1.))
}

fn mirrored_pairs(
    e: &NativeEngine, object: Handle, rows: &[ba_core::dom::transform::PoseTransform], relative: bool,
) -> Rna<Vec<Mirrored>> {
    let channels = e.pose_bones(object)?;
    let mut names = std::collections::HashMap::with_capacity(channels.len());
    for (order, &channel) in channels.iter().enumerate() {
        names.insert(e.value(channel)?.string("name").to_owned(), (order, channel));
    }
    let mut ordered = Vec::with_capacity(rows.len());
    for row in rows {
        let name = e.value(row.channel)?.string("name").to_owned();
        let flipped = flipped_name(&name, false);
        let Some(&(order, _)) = names.get(&name) else { continue; };
        if flipped != name && let Some(&(_, target)) = names.get(&flipped) {
            let connected = bone_connected(e, object, &flipped)?;
            let offset = if relative {
                channel_matrix(e, target, connected)?
                    * (flip() * channel_matrix(e, row.channel, row.connected)? * flip()).inverse()
            } else { DMat4::IDENTITY };
            ordered.push((order, Mirrored { source: row.channel, target, offset }));
        }
    }
    ordered.sort_by_key(|(order, _)| *order);
    Ok(ordered.into_iter().map(|(_, pair)| pair).collect())
}

fn bone_connected(e: &NativeEngine, object: Handle, name: &str) -> Rna<bool> {
    let Some(armature) = e.ptr(object, "data")? else { return Ok(false); };
    for bone in e.bones(armature)? {
        let value = e.value(bone)?;
        if value.string("name") == name { return Ok(value.int("flag") & (1 << 4) != 0); }
    }
    Ok(false)
}

/// The mirrored rest bone takes the source's B-Bone display size.
fn mirror_bbone_size(e: &mut NativeEngine, object: Handle, source: &str, target: &str) -> Rna<()> {
    let Some(armature) = e.ptr(object, "data")? else { return Ok(()); };
    let (mut from, mut to) = (None, None);
    for bone in e.bones(armature)? {
        let value = e.value(bone)?;
        let name = value.string("name");
        if name == source { from = Some([value.float("xwidth"), value.float("zwidth")]); }
        if name == target { to = Some((bone, [value.float("xwidth"), value.float("zwidth")])); }
    }
    let (Some([x, z]), Some((bone, [tx, tz]))) = (from, to) else { return Ok(()); };
    if x != tx { e.set_f64(bone, "bbone_x", f64::from(x))?; }
    if z != tz { e.set_f64(bone, "bbone_z", f64::from(z))?; }
    Ok(())
}

/// `pose_transform_mirror_update`.
fn apply_mirror(e: &mut NativeEngine, object: Handle, pairs: &[Mirrored]) -> Rna<()> {
    let mut written = HashSet::new();
    for pair in pairs {
        // A selected pair mirrors once, from the first of the two.
        if written.contains(&pair.source) { continue; }
        let source = e.value(pair.source)?;
        let source_name = source.string("name").to_owned();
        let curves = [source.float("curve_in_x"), source.float("curve_out_x"), source.float("roll1"), source.float("roll2")];
        let connected = bone_connected(e, object, &source_name)?;
        let matrix = pair.offset * flip() * channel_matrix(e, pair.source, connected)? * flip();
        let mut basis = DMat3::from_cols(matrix.x_axis.truncate(), matrix.y_axis.truncate(), matrix.z_axis.truncate());
        let mut scale = DVec3::new(basis.x_axis.length(), basis.y_axis.length(), basis.z_axis.length());
        basis = DMat3::from_cols(basis.x_axis.normalize_or_zero(), basis.y_axis.normalize_or_zero(), basis.z_axis.normalize_or_zero());
        if basis.determinant() < 0. {
            basis = -basis;
            scale = -scale;
        }
        let location: DVec4 = matrix.w_axis;
        let target = e.value(pair.target)?;
        let locks = target.int("protectflag");
        let mut loc = target.floats::<3>("loc");
        let mut size = target.floats::<3>("size");
        let mode = target.int("rotmode");
        let quat = target.floats::<4>("quat");
        let axis = target.floats::<3>("rotAxis");
        let angle = target.float("rotAngle");
        for i in 0..3 {
            if locks & (1 << i) == 0 { loc[i] = location[i] as f32; }
            if locks & (64 << i) == 0 { size[i] = scale[i] as f32; }
        }
        let q = DQuat::from_mat3(&basis).normalize();
        let q = if q.w < 0. { -q } else { q };
        e.set_vec(pair.target, "location", &loc)?;
        match mode {
            0 => {
                let next = [q.w, q.x, q.y, q.z];
                let out = std::array::from_fn::<_, 4, _>(|i| if locks & [512, 8, 16, 32][i] != 0 { quat[i] } else { next[i] as f32 });
                e.set_vec(pair.target, "rotation_quaternion", &out)?;
            }
            -1 => {
                let (next, turn) = q.to_axis_angle();
                let out = [
                    if locks & 512 != 0 { angle } else { turn as f32 },
                    if locks & 8 != 0 { axis[0] } else { next.x as f32 },
                    if locks & 16 != 0 { axis[1] } else { next.y as f32 },
                    if locks & 32 != 0 { axis[2] } else { next.z as f32 },
                ];
                e.set_vec(pair.target, "rotation_axis_angle", &out)?;
            }
            _ => Rotation::read(e, pair.target)?.write(e, pair.target, q, locks & (8 | 16 | 32))?,
        }
        e.set_vec(pair.target, "scale", &size)?;
        for (property, field, value) in [("bbone_curveinx", "curve_in_x", curves[0]), ("bbone_curveoutx", "curve_out_x", curves[1]),
            ("bbone_rollin", "roll1", curves[2]), ("bbone_rollout", "roll2", curves[3])]
        {
            if e.value(pair.target)?.float(field) != -value { e.set_f64(pair.target, property, f64::from(-value))?; }
        }
        mirror_bbone_size(e, object, &source_name, &flipped_name(&source_name, false))?;
        written.insert(pair.target);
    }
    Ok(())
}

fn matrix(m: glam::Mat4) -> DMat4 { DMat4::from_cols_array(&m.to_cols_array().map(f64::from)) }

fn bone_frame(e: &NativeEngine, row: &ba_core::dom::transform::PoseTransform, world: DMat4, options: &Options<'_>, fallback: DMat3) -> Rna<DMat3> {
    if options.explicit_frame.is_some() { return Ok(fallback); }
    if options.orientation == "GIMBAL" && let Some(gimbal) = orientations::gimbal(e, row.channel)? {
        return frame(linear(world * matrix(row.local_to_pose)) * gimbal);
    }
    if matches!(options.orientation, "LOCAL" | "GIMBAL") { return frame(linear(world * matrix(row.matrix))); }
    Ok(fallback)
}

pub(super) fn width(e: &mut NativeEngine, t: &Targets, active: Handle, options: &Options<'_>) -> Rna<&'static str> {
    let mut seen = HashSet::new();
    let mut objects = Vec::new();
    for object in std::iter::once(active).chain(t.selected(e)?) {
        if !seen.insert(object) || e.value(object)?.int("mode") != 64 { continue; }
        let Some(arm) = e.ptr(object, "data")? else { continue; };
        let rows = e.pose_transform_rows(object, false)?;
        if rows.is_empty() { continue; }
        let world = object_world_dmat4(e, object)?;
        let fallback = orientation(e, t, object, options, false)?;
        let flags = e.value(object)?.follow("pose").map_or(0, |p| p.int("flag"));
        let mirrors = if flags & (1 << 9) != 0 || e.value(arm)?.int("flag") & (1 << 8) != 0 {
            mirrored_pairs(e, object, &rows, false)?
        } else { Vec::new() };
        let mut updates = Vec::with_capacity(rows.len());
        for row in rows {
            let name = e.value(row.channel)?.string("name");
            let bone = e.find_bone(arm, name)?;
            let raw = e.value(bone)?;
            let basis = bone_frame(e, &row, world, options, fallback)?;
            let to_world = linear(world * matrix(row.local_to_pose));
            let scale = to_world.inverse() * options.change.linear(basis, 1.) * to_world;
            updates.push((bone, f64::from(raw.float("xwidth")) * scale.x_axis.length(),
                f64::from(raw.float("zwidth")) * scale.z_axis.length()));
        }
        objects.push((object, updates, mirrors));
    }
    if objects.is_empty() { return CANCELLED; }
    e.transaction(|e| {
        for (object, updates, mirrors) in objects {
            for (bone, x, z) in updates {
                e.set_f64(bone, "bbone_x", x)?;
                e.set_f64(bone, "bbone_z", z)?;
            }
            apply_mirror(e, object, &mirrors)?;
        }
        FINISHED
    })
}

pub(super) fn pose(e: &mut NativeEngine, t: &Targets, object: Handle, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    let individual = options.center.is_none() && pivot_kind(e, t)? == 2;
    let moving = matches!(mode, Mode::Affine(Change::Move(_)));
    let active = if options.center.is_none() && pivot_kind(e, t)? == 4 {
        e.ptr(object, "data")?.map(|arm| e.armature_active_bone(arm)).transpose()?.flatten()
            .map(|bone| e.value(bone).map(|b| b.string("name"))).transpose()?
    } else { None };
    let mut seen = HashSet::new();
    let mut objects = Vec::new();
    let mut centers = Centers::default();
    let mut active_center = None;
    for object_id in std::iter::once(object).chain(t.selected(e)?) {
        if !seen.insert(object_id) || e.value(object_id)?.int("mode") != 64 { continue; }
        let rows = e.pose_transform_rows(object_id, !individual || moving)?;
        if rows.is_empty() { continue; }
        let world = object_world_dmat4(e, object_id)?;
        let basis = orientation(e, t, object_id, options, false)?;
        for row in &rows {
            let p = (world * matrix(row.matrix)).w_axis.truncate();
            centers.add(p);
            if object_id == object && active.is_some_and(|name| e.value(row.channel).is_ok_and(|b| b.string("name") == name)) {
                active_center = Some(p);
            }
        }
        objects.push((object_id, world, basis, rows));
    }
    let Some(pivot) = centers.resolve(e, t, options.center, active_center)? else { return CANCELLED; };
    let mode = match mode {
        Mode::ToSphere { factor, .. } => {
            let radius = objects.iter().flat_map(|(_, world, _, rows)| rows.iter().map(|r| (*world * matrix(r.matrix)).w_axis.truncate().distance(pivot)))
                .sum::<f64>() / centers.count as f64;
            Mode::ToSphere { factor, radius }
        }
        _ => mode,
    };
    let settings = e.value(t.scene(e)?)?.follow("toolsettings");
    let auto_key = settings.map_or(0, |s| s.int("autokey_mode"));
    let key_flags = settings.map_or(0, |s| s.int("keying_flag"));
    if auto_key & 1 != 0 && (auto_key & 4 != 0 || key_flags & ((1 << 6) | 1) != 0) {
        return Err(ShimError::unsupported("pose transform auto-key requires normal insertion without keying-set or available-only filtering"));
    }
    let key_changed = key_flags & 2 != 0;
    let should_key = auto_key & 1 != 0;
    e.transaction(|e| {
        for (object, world, frame_object, rows) in objects {
            let pose_flags = e.value(object)?.follow("pose").map_or(0, |p| p.int("flag"));
            let mirror = if pose_flags & (1 << 9) != 0 {
                mirrored_pairs(e, object, &rows, pose_flags & (1 << 10) != 0)?
            } else { Vec::new() };
            let auto_ik = moving && e.value(object)?.follow("pose").is_some_and(|p| p.int("flag") & (1 << 8) != 0);
            let ik = if auto_ik {
                let inverse = inverse(world)?;
                let deltas = rows.iter().map(|row| {
                    let basis = bone_frame(e, row, world, options, frame_object)?;
                    Ok((row.channel, inverse.transform_vector3(options.change.offset(basis, 1.)).as_vec3()))
                }).collect::<Rna<Vec<_>>>()?;
                let pairs = mirror.iter().map(|pair| (pair.source, pair.target)).collect::<Vec<_>>();
                e.solve_pose_transform_ik(object, &deltas, &pairs)?
            } else { Vec::new() };
            let ik_bones: HashSet<_> = ik.iter().map(|&(h, ..)| h).collect();
            let mut translating = false;
            if moving {
                for row in &rows {
                    translating |= !row.connected && e.value(row.channel)?.int("protectflag") & 7 != 7
                        || e.pose_channel_uses_targetless_ik(row.channel)?;
                }
            }
            for row in rows {
            let h = row.channel;
            let raw = e.value(h)?;
            let locks = raw.int("protectflag");
            let loc = DVec3::from_array(raw.floats::<3>("loc").map(f64::from));
            let scale = DVec3::from_array(raw.floats::<3>("size").map(f64::from));
            let rotation = Rotation::read(e, h)?;
            let pose = world * matrix(row.matrix);
            let position = pose.w_axis.truncate();
            let basis = bone_frame(e, &row, world, options, frame_object)?;
            let transform = Transform { mode, pivot: if individual || matches!(mode, Mode::Align) { position } else { pivot }, basis };
            let mut next = transform.map_point(position, 1.);
            let mut changed = [false; 3];
            if let Some((normal, source)) = options.alignment {
                let rotation_snap = align_rotation(pose.y_axis.truncate(), normal);
                let offset = position - source.unwrap_or(pivot);
                next += rotation_snap * offset - offset;
                let parent = proper(frame_mat(linear(world * matrix(row.local_to_pose)))?);
                let delta = parent.transpose() * DMat3::from_quat(rotation_snap) * parent;
                rotation.write(e, h, DQuat::from_mat3(&delta) * rotation.q, locks)?;
                changed[1] = true;
            }
            if (!row.connected || translating && !ik_bones.contains(&h))
                && next != position && !(moving && e.pose_channel_uses_targetless_ik(h)?)
            {
                let location = world * matrix(row.location_space);
                let mut moved = loc + inverse(location)?.transform_vector3(next - position);
                for axis in 0..3 { if locks & (1 << axis) != 0 { moved[axis] = loc[axis]; } }
                if moved != loc {
                    e.set_vec(h, "location", &float3(moved)?)?;
                    changed[0] = true;
                }
            }
            let parent = world * matrix(row.local_to_pose);
            match mode {
                Mode::Align => {
                    let p = proper(frame_mat(linear(parent))?);
                    let axis = proper(frame_mat(linear(pose))?);
                    let delta = p.transpose() * proper(frame_mat(basis)?) * axis.transpose() * p;
                    rotation.write(e, h, DQuat::from_mat3(&delta) * rotation.q, locks)?;
                    changed[1] = true;
                }
                Mode::Affine(change @ Change::Rotate(_, angle)) if angle != 0. => {
                    let r = proper(frame_mat(linear(parent))?);
                    let delta = r.transpose() * change.linear(basis, 1.) * r;
                    rotation.write(e, h, DQuat::from_mat3(&delta) * rotation.q, locks)?;
                    changed[1] = true;
                }
                Mode::Affine(change @ Change::Scale(_, _)) => {
                    let rest = linear(parent) * DMat3::from_quat(rotation.q);
                    let new = rest.inverse() * change.linear(basis, 1.) * rest;
                    let mut sizes = scale;
                    for j in 0..3 {
                        if locks & (64 << j) == 0 { sizes[j] *= new.col(j).length().copysign(new.col(j)[j]); }
                    }
                    if sizes != scale {
                        e.set_vec(h, "scale", &float3(sizes)?)?;
                        changed[2] = true;
                    }
                }
                _ => (),
            }
            if should_key && !ik_bones.contains(&h) {
                for (path, changed) in ["location", rotation.property(), "scale"].into_iter().zip(changed) {
                    if changed || !key_changed { e.keyframe_insert(h, path, -1, None)?; }
                }
            }
            }
            apply_mirror(e, object, &mirror)?;
            for (h, rotation, scale) in ik {
                write_rotation_matrix(e, h, rotation)?;
                if let Some(scale) = scale { e.set_vec(h, "scale", &scale.to_array())?; }
                if should_key {
                    e.keyframe_insert(h, Rotation::read(e, h)?.property(), -1, None)?;
                    if scale.is_some() { e.keyframe_insert(h, "scale", -1, None)?; }
                }
            }
            if should_key {
                for pair in &mirror {
                    for path in ["location", Rotation::read(e, pair.target)?.property(), "scale"] {
                        e.keyframe_insert(pair.target, path, -1, None)?;
                    }
                }
            }
        }
        FINISHED
    })
}

use super::{Handle, Key, NativeEngine, Result, ShimError, invalid};
use ba_anim::{
    armature::convert_bone_space,
    retarget::vec_roll_to_mat3,
    rig::{Frame, Rig},
};
use ba_blend::{Value, rig::Armature};
use glam::{Mat3, Mat4, Quat, Vec3};
use serde_json::{Value as Json, json};

pub fn axis_roll(matrix: Mat3, axis: Option<Vec3>) -> (Vec3, f32) {
    let m = unit_columns(matrix);
    let axis = axis
        .filter(|v| *v != Vec3::ZERO)
        .unwrap_or(m.y_axis)
        .normalize_or_zero();
    let twist = unit_columns(vec_roll_to_mat3(axis, 0.).transpose() * m);
    let mut q = Quat::from_mat3(&twist).normalize();
    if q.w < 0. {
        q = -q;
    }
    (axis, 2. * q.y.atan2(q.w))
}
fn unit_columns(m: Mat3) -> Mat3 {
    Mat3::from_cols(
        m.x_axis.normalize_or_zero(),
        m.y_axis.normalize_or_zero(),
        m.z_axis.normalize_or_zero(),
    )
}
fn mean_scale(m: Mat3) -> f32 {
    (m * Vec3::splat(1. / 3.0f32.sqrt())).length()
}
fn bone_matrix(head: Vec3, tail: Vec3, roll: f32) -> Mat4 {
    // EditBone.matrix exposes Blender's raw basis, including roundoff from normalizing
    // the direction. Normalizing the columns again changes subsequent axis alignment.
    let basis = super::super::nested::vec_roll_to_mat3((tail - head).to_array(), roll);
    let mut m = Mat4::from_mat3(Mat3::from_cols_array(&basis));
    m.w_axis = head.extend(1.);
    m
}
fn aligned_roll(head: Vec3, tail: Vec3, axis: Vec3) -> f32 {
    let delta = tail - head;
    let y = delta.normalize_or_zero();
    let axis = axis.normalize_or_zero();
    if delta.length() <= f32::EPSILON || axis.dot(y).abs() >= 1. - f32::EPSILON {
        return 0.;
    }
    let m = vec_roll_to_mat3(y, 0.);
    axis.dot(m.x_axis).atan2(axis.dot(m.z_axis))
}
pub(super) fn envelope_factor(bone: Value<'_>, head: Vec3, tail: Vec3, p: Vec3) -> f32 {
    let delta = tail - head;
    let length = delta.length();
    let height = (p - head).dot(delta.normalize_or_zero());
    let head_radius = bone.float("rad_head");
    let tail_radius = bone.float("rad_tail");
    let (d, r) = if height < 0. {
        (p.distance_squared(head), head_radius)
    } else if height > length {
        (p.distance_squared(tail), tail_radius)
    } else {
        (
            (p - head).length_squared() - height * height,
            if length != 0. {
                head_radius + (tail_radius - head_radius) * (height / length)
            } else {
                head_radius
            },
        )
    };
    let falloff = bone.float("dist");
    if d < r * r {
        1.
    } else if falloff == 0. || d >= (r + falloff) * (r + falloff) {
        0.
    } else {
        1. - ((d.sqrt() - r) / falloff).powi(2)
    }
}
fn envelope(bone: Value<'_>, head: Vec3, tail: Vec3, p: Vec3) -> f32 {
    let scale = if bone.int("flag") & (1 << 11) != 0 {
        bone.float("weight")
    } else {
        1.
    };
    let delta = tail - head;
    let axis = delta.normalize_or_zero();
    let height = (p - head).dot(axis);
    let length = delta.length();
    let head_radius = bone.float("rad_head") * scale;
    let tail_radius = bone.float("rad_tail") * scale;
    let (d, r) = if height < 0. {
        (p.distance_squared(head), head_radius)
    } else if height > length {
        (p.distance_squared(tail), tail_radius)
    } else {
        let t = if length == 0. { 0. } else { height / length };
        (
            p.distance_squared(head) - height * height,
            head_radius * (1. - t) + tail_radius * t,
        )
    };
    let falloff = bone.float("dist") * scale;
    if d < r * r {
        1.
    } else if falloff == 0. || d >= (r + falloff).powi(2) {
        0.
    } else {
        1. - (d.sqrt() - r).powi(2) / falloff.powi(2)
    }
}

impl NativeEngine {
    fn api_armature_record(&self, old: u64) -> Result<Armature> {
        self.document()
            .armatures()
            .find(|a| a.old == old)
            .ok_or_else(|| ShimError::missing("armature"))
    }
    fn api_pose_rig(&self, h: Handle) -> Result<(Rig, Frame, usize)> {
        let v = self.value(h)?;
        if v.ty() != "bPoseChannel" {
            return Err(ShimError::invalid("expected a PoseBone"));
        }
        let object = self
            .document()
            .get(h.owner())
            .ok_or_else(|| ShimError::removed("pose owner"))?;
        let rig = Rig::read(self.document(), object.id_name(), &[]).map_err(invalid)?;
        let index = *rig
            .pose()
            .names()
            .get(v.string("name"))
            .ok_or_else(|| ShimError::missing("pose bone"))?;
        let frame = crate::blend_bridge::rigs::evaluate_rig_with_path(
            self.document(),
            self.doc.path.parent().unwrap_or_else(|| std::path::Path::new(".")),
            &rig,
            h.owner(),
            self.frame() as f32 + self.subframe(),
        )
        .map_err(|e| {
            ShimError::unsupported(format!(
                "armature '{}' pose bone '{}': {e:#}",
                object.id_name(),
                v.string("name")
            ))
        })?;
        if let Some(warning) = frame
            .warnings
            .iter()
            .find(|w| w.starts_with("using the saved pose:"))
        {
            return Err(ShimError::unsupported(format!(
                "armature '{}' pose bone '{}': {warning}",
                object.id_name(),
                v.string("name")
            )));
        }
        Ok((rig, frame, index))
    }
    pub fn api_bone_parameter(
        &mut self,
        h: Handle,
        name: &str,
        set: Option<Json>,
        edit_bone: bool,
    ) -> Result<Json> {
        let v = self.value(h)?;
        let (field, kind) = match name {
            "bbone_segments" => ("segments", 1),
            "bbone_curveinx" => ("curveInX", 0),
            "bbone_curveinz" => ("curveInY", 0),
            "bbone_curveoutx" => ("curveOutX", 0),
            "bbone_curveoutz" => ("curveOutY", 0),
            "bbone_rollin" => ("roll1", 0),
            "bbone_rollout" => ("roll2", 0),
            "bbone_easein" => ("ease1", 0),
            "bbone_easeout" => ("ease2", 0),
            "bbone_scalein" => ("scale_in", 3),
            "bbone_scaleout" => ("scale_out", 3),
            "head_radius" => ("rad_head", 0),
            "tail_radius" => ("rad_tail", 0),
            "envelope_distance" => ("dist", 0),
            "envelope_weight" => ("weight", 0),
            "bbone_x" => ("xwidth", 0),
            "bbone_z" => ("zwidth", 0),
            "bbone_mapping_mode" => ("bbone_mapping_mode", 2),
            "bbone_handle_type_start" => ("bbone_prev_type", 2),
            "bbone_handle_type_end" => ("bbone_next_type", 2),
            "use_endroll_as_inroll" | "use_scale_easing" => ("bbone_flag", 4),
            "bbone_handle_use_scale_start" => ("bbone_prev_flag", 5),
            "bbone_handle_use_scale_end" => ("bbone_next_flag", 5),
            "bbone_handle_use_ease_start" => ("bbone_prev_flag", 6),
            "bbone_handle_use_ease_end" => ("bbone_next_flag", 6),
            _ => return Err(ShimError::invalid("unknown bone parameter")),
        };
        let enums: &[&str] = if name == "bbone_mapping_mode" {
            &["STRAIGHT", "CURVED"]
        } else {
            &["AUTO", "ABSOLUTE", "RELATIVE", "TANGENT"]
        };
        let flags = v.int(field);
        let bit = if name == "use_endroll_as_inroll" {
            1
        } else if name == "use_scale_easing" {
            2
        } else {
            8
        };
        if let Some(set) = set {
            self.writable(h)?;
            self.edit(|e| match kind {
                0 => {
                    let a: f32 = serde_json::from_value(set).map_err(invalid)?;
                    e.floats(
                        h.key,
                        field,
                        &[
                            if matches!(
                                field,
                                "rad_head" | "rad_tail" | "dist" | "weight" | "xwidth" | "zwidth"
                            ) {
                                a.max(0.)
                            } else {
                                a
                            },
                        ],
                    )?;
                    if edit_bone && matches!(field, "rad_head" | "rad_tail") {
                        Self::sync_edit_bone_radii(e, h.key)?;
                    }
                    Ok(())
                }
                1 => e.int(
                    h.key,
                    field,
                    set.as_i64()
                        .ok_or_else(|| ShimError::value("expected an integer"))?
                        .clamp(1, 32),
                ),
                2 => e.int(
                    h.key,
                    field,
                    enums
                        .iter()
                        .position(|&x| set.as_str() == Some(x))
                        .ok_or_else(|| ShimError::value("invalid bone parameter enum"))?
                        as i64,
                ),
                3 => {
                    let a: [f32; 3] = serde_json::from_value(set).map_err(invalid)?;
                    e.floats(h.key, field, &a)
                }
                5 => {
                    let a: [bool; 3] = serde_json::from_value(set).map_err(invalid)?;
                    e.int(
                        h.key,
                        field,
                        (flags & !7)
                            | a.into_iter()
                                .enumerate()
                                .fold(0, |b, (i, x)| b | i64::from(x) << i),
                    )
                }
                _ => e.int(
                    h.key,
                    field,
                    if set
                        .as_bool()
                        .ok_or_else(|| ShimError::value("expected a boolean"))?
                    {
                        flags | bit
                    } else {
                        flags & !bit
                    },
                ),
            })?;
            return Ok(Json::Null);
        }
        Ok(match kind {
            0 => json!(v.float(field)),
            1 => json!(flags),
            2 => json!(enums.get(flags as usize).unwrap_or(&enums[0])),
            3 => json!(v.floats::<3>(field)),
            5 => json!([flags & 1 != 0, flags & 2 != 0, flags & 4 != 0]),
            _ => json!(flags & bit != 0),
        })
    }
    pub fn api_bone_custom_handle(
        &mut self,
        h: Handle,
        start: bool,
        set: Option<Option<Handle>>,
    ) -> Result<Option<Handle>> {
        let field = if start { "bbone_prev" } else { "bbone_next" };
        if let Some(set) = set {
            self.writable(h)?;
            let mut addr = 0;
            if let Some(target) = set {
                if target.owner() != h.owner() || self.value(target)?.ty() != "Bone" {
                    return Err(ShimError::value(
                        "custom handle must be a bone from the same armature",
                    ));
                }
                addr = target.old();
            }
            self.edit(|e| e.ptr(h.key, field, addr))?;
        }
        let addr = self.value(h)?.ptr(field);
        (addr != 0)
            .then(|| self.handle(Key::data(h.owner(), addr)))
            .transpose()
    }

    pub fn api_bone_member(&self, h: Handle, name: &str) -> Result<Json> {
        let b = self.value(h)?;
        let v3 = |name| Vec3::from_array(b.floats(name));
        let head = v3("head");
        let tail = v3("tail");
        Ok(match name {
            "head" => json!(head.to_array()),
            "tail" => json!(tail.to_array()),
            "vector" => json!((tail - head).to_array()),
            "head_local" => json!(b.floats::<3>("arm_head")),
            "tail_local" => json!(b.floats::<3>("arm_tail")),
            "matrix" => json!(
                Mat3::from_cols_array(&b.floats("bone_mat"))
                    .transpose()
                    .to_cols_array_2d()
            ),
            "matrix_local" => json!(
                Mat4::from_cols_array(&b.floats("arm_mat"))
                    .transpose()
                    .to_cols_array_2d()
            ),
            _ => return Err(ShimError::invalid("unknown bone property")),
        })
    }
    pub fn api_bone_links(&self, h: Handle, name: &str) -> Result<Vec<Handle>> {
        let v = self.value(h)?;
        if v.ty() == "Bone" {
            return match name {
                "children" => self.bone_children(h),
                "parent" => self.edit_bone_info(h).map(|v| v.5.into_iter().collect()),
                _ => Err(ShimError::invalid("unknown bone relationship")),
            };
        }
        let old = h.owner();
        let object = self
            .document()
            .get(old)
            .ok_or_else(|| ShimError::removed("pose owner"))?;
        let arm = self.handle(Key::id(object.ptr("data")))?;
        let bone = self.find_bone(arm, v.string("name"))?;
        if name == "bone" {
            return Ok(vec![bone]);
        }
        let pose = object
            .follow("pose")
            .ok_or_else(|| ShimError::missing("pose"))?;
        self.api_bone_links(bone, name)?
            .into_iter()
            .map(|bone| {
                let n = self.value(bone)?.string("name");
                let channel = pose
                    .list("chanbase")
                    .find(|c| c.string("name") == n)
                    .ok_or_else(|| ShimError::missing("pose bone"))?;
                self.handle(Key::data(old, channel.old()))
            })
            .collect()
    }
    pub fn api_bone_envelope(&self, h: Handle, point: Vec3) -> Result<f32> {
        let v = self.value(h)?;
        if v.ty() == "Bone" {
            return Ok(envelope(
                v,
                Vec3::from_array(v.floats("arm_head")),
                Vec3::from_array(v.floats("arm_tail")),
                point,
            ));
        }
        let bone = self.value(self.api_bone_links(h, "bone")?[0])?;
        let (_, frame, i) = self.api_pose_rig(h)?;
        let m = frame.bones[i];
        Ok(envelope(
            bone,
            m.w_axis.truncate(),
            m.transform_point3(Vec3::Y * bone.float("length")),
            point,
        ))
    }
    pub fn api_bone_convert(
        &self,
        b: Handle,
        m: Mat4,
        rest: Mat4,
        parent: Option<(Mat4, Mat4)>,
        invert: bool,
    ) -> Result<Mat4> {
        let arm = self.api_armature_record(b.owner())?;
        let bone = arm
            .bones
            .iter()
            .find(|bone| bone.old == b.old())
            .ok_or_else(|| ShimError::missing("bone"))?;
        convert_bone_space(
            bone,
            m,
            rest,
            parent.filter(|(a, b)| *a != Mat4::ZERO && *b != Mat4::ZERO),
            invert,
        )
        .map_err(invalid)
    }
    pub(in crate::dom) fn armature_enter_edit_mode(&mut self, object: Handle) -> Result<()> {
        self.writable(object)?;
        let ob = self.value(object)?;
        let saved = Rig::read(self.document(), ob.id_name(), &[]).ok().and_then(|rig| {
            let frame = crate::blend_bridge::rigs::evaluate_rig_with_path(
                self.document(), self.doc.path.parent().unwrap_or_else(|| std::path::Path::new(".")),
                &rig, object.old(), self.frame() as f32 + self.subframe(),
            ).ok()?;
            let bones = &rig.pose().armature().bones;
            let index: std::collections::HashMap<_, _> =
                bones.iter().enumerate().map(|(i, b)| (b.name.as_str(), i)).collect();
            Some(ob.follow("pose").into_iter().flat_map(|p| p.list("chanbase")).filter_map(|channel| {
                let i = *index.get(channel.string("name"))?;
                let matrix = *frame.bones.get(i)?;
                let chan = matrix * Mat4::from_cols_array_2d(&bones[i].rest).inverse();
                let tail = matrix.transform_point3(Vec3::Y * bones[i].length);
                Some((Key::data(object.old(), channel.old()), matrix, chan, tail))
            }).collect::<Vec<_>>())
        });
        self.edit(|edit| {
            if let Some(saved) = saved {
                for (channel, pose, local, tail) in saved {
                    edit.floats(channel, "pose_mat", &pose.to_cols_array())?;
                    edit.floats(channel, "chan_mat", &local.to_cols_array())?;
                    edit.floats(channel, "pose_head", &pose.w_axis.truncate().to_array())?;
                    edit.floats(channel, "pose_tail", &tail.to_array())?;
                }
            }
            edit.int(object.key, "mode", 1)
        })
    }

    pub fn api_pose_member(&self, h: Handle, name: &str) -> Result<Json> {
        if name == "matrix_basis" {
            let pose = self.value(h)?;
            let bone = self.api_bone_links(h, "bone")?[0];
            let offset = if self.value(bone)?.int("flag") & (1 << 4) != 0 {
                Vec3::ZERO
            } else {
                Vec3::from_array(pose.floats("loc"))
            };
            let axis: [f32; 3] = pose.floats("rotAxis");
            let rotation = super::animation::rotation_quat(
                pose.int("rotmode") as i32,
                pose.floats("eul"),
                pose.floats("quat"),
                [pose.float("rotAngle"), axis[0], axis[1], axis[2]],
            );
            let basis = Mat4::from_scale_rotation_translation(
                Vec3::from_array(pose.floats("size")),
                rotation,
                offset,
            );
            return Ok(json!(basis.transpose().to_cols_array_2d()));
        }
        if name == "is_in_ik_chain" {
            let mut pending = vec![(h, 0)];
            while let Some((bone, level)) = pending.pop() {
                if self.value(bone)?.list("constraints").any(|c| {
                    c.int("type") == i64::from(ba_blend::pose::IK)
                        && c.follow("data").is_some_and(|d| {
                            let root = d.int("rootbone");
                            d.int("flag") & 4 == 0 && (root == 0 || root > level)
                        })
                }) {
                    return Ok(json!(true));
                }
                pending.extend(
                    self.api_bone_links(bone, "children")?
                        .into_iter()
                        .map(|h| (h, level + 1)),
                );
            }
            return Ok(json!(false));
        }
        // The armature's edit bones can move without evaluating its pose channels.
        if self.document().get(h.owner()).is_some_and(|o| o.int("mode") & 1 != 0) {
            let pose = self.value(h)?;
            let head = Vec3::from_array(pose.floats("pose_head"));
            let tail = Vec3::from_array(pose.floats("pose_tail"));
            return Ok(match name {
                "head" => json!(head.to_array()),
                "tail" => json!(tail.to_array()),
                "vector" => json!((tail - head).to_array()),
                "length" => json!(head.distance(tail)),
                "matrix" => json!(Mat4::from_cols_array(&pose.floats("pose_mat")).transpose().to_cols_array_2d()),
                "matrix_channel" => json!(Mat4::from_cols_array(&pose.floats("chan_mat")).transpose().to_cols_array_2d()),
                _ => return Err(ShimError::invalid("unknown pose bone property")),
            });
        }
        let (rig, frame, i) = self.api_pose_rig(h)?;
        let bone = &rig.pose().armature().bones[i];
        let m = frame.bones[i];
        let head = m.w_axis.truncate();
        let tail = m.transform_point3(Vec3::Y * bone.length);
        Ok(match name {
            "head" => json!(head.to_array()),
            "tail" => json!(tail.to_array()),
            "vector" => json!((tail - head).to_array()),
            "length" => json!((tail - head).length()),
            "matrix" => json!(m.transpose().to_cols_array_2d()),
            "matrix_channel" => json!(
                (m * Mat4::from_cols_array_2d(&bone.rest).inverse())
                    .transpose()
                    .to_cols_array_2d()
            ),
            _ => return Err(ShimError::invalid("unknown pose bone property")),
        })
    }
    fn pose_matrix_basis_for(&self, h: Handle, m: Mat4) -> Result<Mat4> {
        let (rig, frame, i) = self.api_pose_rig(h)?;
        let arm = rig.pose().armature();
        let b = &arm.bones[i];
        let rest = |j: usize| Mat4::from_cols_array_2d(&arm.bones[j].rest);
        convert_bone_space(
            b,
            m,
            rest(i),
            b.parent.map(|j| (frame.bones[j], rest(j))),
            true,
        )
        .map_err(invalid)
    }
    pub fn api_pose_matrix_set(&mut self, h: Handle, m: Mat4) -> Result<()> {
        let local = self.pose_matrix_basis_for(h, m)?;
        self.api_pose_basis_set(h, local)
    }
    /// Convert a point from evaluated armature space into a pose channel's location space.
    pub fn api_pose_local_location(&self, h: Handle, point: Vec3) -> Result<Vec3> {
        Ok(self.pose_matrix_basis_for(h, Mat4::from_translation(point))?.w_axis.truncate())
    }
    /// Bake final evaluated armature-space matrices into the selected local channels.
    pub fn api_pose_visual_apply(&mut self, object: Handle, selected: &[Handle]) -> Result<()> {
        let Some(&first) = selected.first() else { return Ok(()) };
        if first.owner() != object.old() {
            return Err(ShimError::invalid("expected pose bones of the active armature"));
        }
        let (rig, frame, _) = self.api_pose_rig(first)?;
        let arm = rig.pose().armature();
        let rest = |i: usize| Mat4::from_cols_array_2d(&arm.bones[i].rest);
        let mut values = Vec::with_capacity(selected.len());
        for &h in selected {
            let name = self.value(h)?.string("name");
            let Some(&i) = rig.pose().names().get(name) else {
                return Err(ShimError::missing(format!("evaluated bone {name:?}")));
            };
            let b = &arm.bones[i];
            let basis = convert_bone_space(
                b,
                frame.bones[i],
                rest(i),
                b.parent.map(|j| (frame.bones[j], rest(j))),
                true,
            ).map_err(invalid)?;
            values.push((h, basis));
        }
        for (h, basis) in values {
            self.api_pose_basis_set(h, basis)?;
        }
        Ok(())
    }

    pub fn api_pose_basis_set(&mut self, h: Handle, basis: Mat4) -> Result<()> {
        if !basis.is_finite() {
            return Err(ShimError::value("matrix_basis must be finite"));
        }
        let value = self.value(h)?;
        let mode = value.int("rotmode");
        let size_field = if value.field("scale").is_some() { "scale" } else { "size" };
        let (location, scale, euler, quat, (axis, angle)) =
            super::super::properties::decompose_matrix(&basis, mode as i32)?;
        self.writable(h)?;
        self.edit(|e| {
            e.floats(h.key, "loc", &location)?;
            e.floats(h.key, size_field, &scale)?;
            match mode {
                -1 => {
                    e.floats(h.key, "rotAngle", &[angle])?;
                    e.floats(h.key, "rotAxis", &axis)
                }
                0 => e.floats(h.key, "quat", &[quat.w, quat.x, quat.y, quat.z]),
                _ => e.floats(h.key, "eul", &euler),
            }
        })
    }
    pub fn api_bbone_matrix(&self, h: Handle, index: usize, rest: bool) -> Result<Mat4> {
        self.api_bbone_joints(h, rest)?
            .get(index)
            .copied()
            .ok_or_else(|| ShimError::range("B-Bone segment index"))
    }

    pub(crate) fn api_bbone_joints(&self, h: Handle, rest: bool) -> Result<Vec<Mat4>> {
        let (rig, frame, i) = self.api_pose_rig(h)?;
        rig.bbone_joints(&frame, i, rest).map_err(invalid)
    }
    pub fn api_bbone_index(&self, h: Handle, point: Vec3) -> Result<(usize, f32)> {
        let (rig, _, i) = self.api_pose_rig(h)?;
        rig.bbone_index(i, point).map_err(invalid)
    }
    pub fn api_bbone_handles(
        &self,
        h: Handle,
        rest: bool,
        ease: bool,
        offsets: bool,
    ) -> Result<Json> {
        let (rig, frame, i) = self.api_pose_rig(h)?;
        let [(a, r0), (b, r1)] = rig
            .bbone_handles(&frame, i, rest, ease, offsets)
            .map_err(invalid)?;
        Ok(json!([a.to_array(), r0, b.to_array(), r1]))
    }
    pub fn api_edit_bone_matrix(&self, h: Handle) -> Result<Mat4> {
        let (a, b, r, _, _, _) = self.edit_bone_info(h)?;
        Ok(bone_matrix(Vec3::from_array(a), Vec3::from_array(b), r))
    }
    pub fn api_edit_bone_matrix_set(&mut self, h: Handle, m: Mat4) -> Result<()> {
        let (_, _, _, len, _, _) = self.edit_bone_info(h)?;
        let head = m.w_axis.truncate();
        let (axis, roll) = axis_roll(Mat3::from_mat4(m), None);
        self.set_edit_bone_geometry(h, head.to_array(), (head + len * axis).to_array(), roll)
    }
    pub fn api_edit_bone_align(&mut self, h: Handle, axis: Vec3) -> Result<()> {
        let (a, b, _, _, _, _) = self.edit_bone_info(h)?;
        let roll = aligned_roll(Vec3::from_array(a), Vec3::from_array(b), axis);
        self.set_edit_bone_geometry(h, a, b, roll)
    }
    pub fn api_edit_bone_transform(
        &mut self,
        h: Handle,
        m: Mat4,
        scale: bool,
        roll: bool,
    ) -> Result<()> {
        let (a, b, r, _, _, _) = self.edit_bone_info(h)?;
        let (a, b) = (Vec3::from_array(a), Vec3::from_array(b));
        let axis = vec_roll_to_mat3(b - a, r).z_axis;
        let (head, tail) = (m.transform_point3(a), m.transform_point3(b));
        let r = if roll {
            aligned_roll(head, tail, m.transform_point3(axis))
        } else {
            r
        };
        self.set_edit_bone_geometry(h, head.to_array(), tail.to_array(), r)?;
        if scale {
            let b = self.value(h)?;
            let scale = mean_scale(Mat3::from_mat4(m));
            let props = [
                ("rad_head", b.float("rad_head") * scale),
                ("rad_tail", b.float("rad_tail") * scale),
            ];
            self.edit(|e| {
                for (key, value) in props {
                    e.floats(h.key, key, &[value])?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }
    pub fn api_armature_transform(&mut self, h: Handle, m: Mat4) -> Result<()> {
        self.writable(h)?;
        let arm = self.api_armature_record(h.old())?;
        let rot3 = unit_columns(Mat3::from_mat4(m));
        let scale = mean_scale(Mat3::from_mat4(m));
        self.edit(move |e| {
            let mut pending: Vec<_> = arm
                .bones
                .iter()
                .enumerate()
                .filter(|(_, b)| b.parent.is_none())
                .map(|(i, _)| (i, None))
                .collect();
            while let Some((i, parent)) = pending.pop() {
                let b = &arm.bones[i];
                let key = Key::data(h.old(), b.old);
                let (head, tail) = (
                    m.transform_point3(Vec3::from_array(b.arm_head)),
                    m.transform_point3(Vec3::from_array(b.arm_tail)),
                );
                let pre = Mat3::from_cols_array_2d(&b.bone_mat);
                let (local_head, local_tail, pre) = if let Some((tail_parent, inverse, _, _)) = parent {
                    let inverse: Mat3 = inverse;
                    (
                        inverse * (head - tail_parent),
                        inverse * (tail - tail_parent),
                        pre,
                    )
                } else {
                    (head, tail, rot3 * pre)
                };
                let direction = local_tail - local_head;
                let zero = Mat3::from_cols_array(&Self::bone_rest_matrix(direction.to_array(), 0.0));
                let relative = zero.inverse() * pre;
                let roll = relative.z_axis.x.atan2(relative.z_axis.z);
                let local = Mat3::from_cols_array(&Self::bone_rest_matrix(direction.to_array(), roll));
                let length = direction.length();
                let mut offset = local_head;
                let mut world = Mat4::from_mat3(local);
                if let Some((_, _, parent_world, parent_length)) = parent {
                    offset.y += parent_length;
                    world.w_axis = offset.extend(1.0);
                    world = ba_anim::rig::matrix::mul_m4_m4m4(parent_world, world);
                } else {
                    world.w_axis = offset.extend(1.0);
                }
                let (_, world_roll) = axis_roll(Mat3::from_mat4(world), None);
                let props = ["rad_head", "rad_tail", "dist", "xwidth", "zwidth"]
                    .map(|f| (f, e.value(key).map(|b| b.float(f) * scale)));
                for (f, v) in props {
                    e.floats(key, f, &[v?])?;
                }
                for (f, v) in [
                    ("head", local_head),
                    ("tail", local_tail),
                    ("arm_head", head),
                    ("arm_tail", tail),
                ] {
                    e.floats(key, f, &v.to_array())?;
                }
                e.floats(key, "roll", &[roll])?;
                e.floats(key, "arm_roll", &[world_roll])?;
                e.floats(key, "length", &[length])?;
                e.floats(key, "bone_mat", &local.to_cols_array())?;
                e.floats(key, "arm_mat", &world.to_cols_array())?;
                if !b.children.is_empty() {
                    let inverse = ba_anim::rig::matrix::invert_m4_m4(world)
                        .ok_or_else(|| ShimError::invalid("singular armature bone matrix"))?;
                    pending.extend(b.children.iter().map(|&j| {
                        (j, Some((tail, Mat3::from_mat4(inverse), world, length)))
                    }));
                }
            }
            Ok(())
        })
    }
    pub(super) fn api_pose_convert_space(
        &self,
        h: Handle,
        object: Handle,
        m: Mat4,
        from: &str,
        to: &str,
    ) -> Result<Mat4> {
        if h.owner() != object.old() {
            return Err(ShimError::invalid("pose bone belongs to another object"));
        }
        let (rig, frame, i) = self.api_pose_rig(h)?;
        let arm = rig.pose().armature();
        let b = &arm.bones[i];
        let rest = |j: usize| Mat4::from_cols_array_2d(&arm.bones[j].rest);
        let local = |m, invert| {
            convert_bone_space(
                b,
                m,
                rest(i),
                b.parent.map(|j| (frame.bones[j], rest(j))),
                invert,
            )
            .map_err(invalid)
        };
        let m = match from {
            "WORLD" => frame.world.inverse() * m,
            "POSE" => m,
            "LOCAL_WITH_PARENT" => rest(i) * m,
            "LOCAL" => local(m, false)?,
            _ => return Err(ShimError::value("invalid source space")),
        };
        match to {
            "WORLD" => Ok(frame.world * m),
            "POSE" => Ok(m),
            "LOCAL_WITH_PARENT" => Ok(rest(i).inverse() * m),
            "LOCAL" => local(m, true),
            _ => Err(ShimError::value("invalid destination space")),
        }
    }
}

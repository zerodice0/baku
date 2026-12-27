use super::authoring::write_array_elem_uint;
use super::edit::{Edit, Key};
use super::{Handle, NativeEngine, Result, ShimError};
use glam::Vec3;
use std::collections::{BTreeSet, HashMap};

const BAKE_HEADS: i64 = 1 << 1;
const HAS_PATHS: i64 = 1 << 2;
const BAKE_CAMERA: i64 = 1 << 3;
const PATH_HEAD: i64 = 1;
const PATH_LINES: i64 = 1 << 3;
const PATH_CAMERA: i64 = 1 << 4;

fn pose_handle(engine: &NativeEngine, object: Handle) -> Result<Handle> {
    engine.ptr(object, "pose")?.ok_or_else(|| ShimError::missing("pose"))
}

fn scene_range(engine: &NativeEngine, scene: Handle) -> Result<[i64; 2]> {
    let scene = engine.value(scene)?;
    Ok(if scene.int("r.flag") & 1 != 0 {
        [scene.int("r.psfra"), scene.int("r.pefra")]
    } else {
        [scene.int("r.sfra"), scene.int("r.efra")]
    })
}

fn delete_path(edit: &mut Edit<'_>, path: Key) -> Result<()> {
    let points = edit.value(path)?.ptr("points");
    if points != 0 {
        edit.delete(Key::data(path.owner, points))?;
    }
    edit.delete(path)
}

struct Path {
    bone: Handle,
    old: Option<Handle>,
    range: [i64; 2],
    flags: i64,
    reuse: bool,
    name: String,
    len: f32,
    frames: BTreeSet<i64>,
    samples: Vec<[f32; 3]>,
}

impl NativeEngine {
    pub fn pose_slide_channels(&mut self, updates: &[(Handle, &'static str, Vec<f32>)]) -> Result<()> {
        for &(bone, _, ref values) in updates {
            self.writable(bone)?;
            if !values.iter().all(|v| v.is_finite()) {
                return Err(ShimError::value("non-finite pose slide result"));
            }
        }
        self.edit(|e| {
            for (bone, field, values) in updates { e.floats(bone.key, field, values)?; }
            Ok(())
        })?;
        for &(bone, field, _) in updates {
            let path = match field {
                "loc" => "location",
                "scale" | "size" => "scale",
                "eul" => "rotation_euler",
                "quat" => "rotation_quaternion",
                _ => unreachable!(),
            };
            self.note_animated_write(bone, path, -1);
        }
        Ok(())
    }

    /// F-Curves assigned to this object's active action slot, in channel order.
    pub fn pose_action_curves(&self, object: Handle) -> Result<Vec<Handle>> {
        let raw = self.value(object)?;
        let Some(adt) = raw.follow("adt") else { return Ok(Vec::new()) };
        let Some(action) = adt.follow("action") else { return Ok(Vec::new()) };
        let parsed = ba_blend::rig::action(action).ok_or_else(|| ShimError::invalid("invalid pose action"))?;
        let slot = if adt.field("slot_handle").is_some() { "slot_handle" } else { "action_slot_handle" };
        let slot = adt.int(slot) as i32;
        let legacy = parsed.layers.is_empty();
        parsed.fcurves.iter().filter(|_| legacy)
            .chain(parsed.slot_fcurves(slot))
            .map(|curve| self.handle(Key::data(action.old(), curve.old)))
            .collect()
    }

    pub fn pose_motion_paths_range_from_scene(&mut self, object: Handle, scene: Handle) -> Result<()> {
        let pose = pose_handle(self, object)?;
        self.writable(pose)?;
        let [start, end] = scene_range(self, scene)?;
        self.edit(|e| {
            e.int(pose.key, "avs.path_sf", start)?;
            e.int(pose.key, "avs.path_ef", end)
        })
    }

    pub fn pose_motion_paths_clear(&mut self, object: Handle, only_selected: bool) -> Result<()> {
        let pose = pose_handle(self, object)?;
        self.writable(pose)?;
        let flags = self.value(pose)?.int("avs.path_bakeflag");
        let mut keep = false;
        let mut remove = Vec::new();
        for bone in self.pose_bones(object)? {
            if let Some(path) = self.ptr(bone, "mpath")? {
                if only_selected && self.value(bone)?.int("flag") & 64 == 0 {
                    keep = true;
                } else {
                    remove.push((bone.key, path.key));
                }
            }
        }
        self.edit(move |e| {
            for (bone, path) in remove {
                e.ptr(bone, "mpath", 0)?;
                delete_path(e, path)?;
            }
            if !keep { e.int(pose.key, "avs.path_bakeflag", flags & !HAS_PATHS)?; }
            Ok(())
        })
    }

    /// Bake head or tail samples without replacing unselected cache ranges.
    pub fn pose_motion_paths_bake(
        &mut self, object: Handle, scene: Handle, bones: &[(Handle, Handle, bool)],
        settings: Option<(i64, i64, bool)>,
    ) -> Result<()> {
        self.pose_motion_paths_sample(object, scene, bones, settings, false)
    }

    /// Refresh existing visible caches without changing how their ranges were defined.
    pub fn pose_motion_paths_update_visible(
        &mut self, object: Handle, scene: Handle, bones: &[(Handle, Handle, bool)],
    ) -> Result<()> {
        self.pose_motion_paths_sample(object, scene, bones, None, true)
    }

    fn pose_motion_paths_sample(
        &mut self, object: Handle, scene: Handle, bones: &[(Handle, Handle, bool)],
        settings: Option<(i64, i64, bool)>, existing_only: bool,
    ) -> Result<()> {
        let pose = pose_handle(self, object)?;
        self.writable(pose)?;
        let raw = self.value(pose)?;
        let mut bake = raw.int("avs.path_bakeflag");
        let camera_space = bake & BAKE_CAMERA != 0;
        let (display, range, heads) = settings.unwrap_or_else(|| {
            (raw.int("avs.path_type"), raw.int("avs.path_range"), bake & BAKE_HEADS != 0)
        });
        bake = if heads { bake | BAKE_HEADS } else { bake & !BAKE_HEADS };
        let mapping = self.ptr(object, "adt")?.map(|ad| self.nla_edit_time(ad)).transpose()?.flatten();
        let scene_frames = scene_range(self, scene)?;
        let action = self.pose_action_curves(object)?;
        let mut keys = Vec::new();
        for curve in action {
            let raw = self.value(curve)?;
            let path = raw.string(if raw.field("rna_path_ptr").is_some() { "rna_path_ptr" } else { "rna_path" });
            for point in raw.array("bezt") {
                let [_, _, _, frame, _, _, _, _, _] = point.floats::<9>("vec");
                let selected = ["f1", "f2", "f3"].iter().any(|f| point.int(f) & 1 != 0);
                let frame = mapping.map_or(frame, |m| m.scene(frame));
                keys.push((path, raw.follow("grp").map_or("", |g| g.string("name")), frame, selected));
            }
        }
        let extents = |selected: bool| {
            let mut frames = keys.iter().filter(|k| !selected || k.3).map(|k| k.2);
            let first = frames.next()?;
            let (min, max) = frames.fold((first, first), |(min, max), v| (min.min(v), max.max(v)));
            Some([min as i64, max as i64])
        };
        let [start, end] = match range {
            0 => scene_frames,
            1 => extents(true).or_else(|| extents(false)).unwrap_or(scene_frames),
            2 => extents(false).unwrap_or(scene_frames),
            3 => [raw.int("avs.path_sf"), raw.int("avs.path_ef")],
            _ => scene_frames,
        };
        let whole_action = raw.int("avs.path_viewflag") & 8 != 0;
        let mut paths = Vec::new();
        for &(bone, rest_bone, selected) in bones {
            let selected = selected && !existing_only;
            let old = self.ptr(bone, "mpath")?;
            if !selected && old.is_none() { continue; }
            let previous = old.map(|h| self.value(h)).transpose()?;
            let old_flag = previous.map_or(0, |v| v.int("flag"));
            let camera = if selected { camera_space } else { old_flag & PATH_CAMERA != 0 };
            let points = if selected {
                [start, end + 1]
            } else {
                let v = previous.unwrap();
                [v.int("start_frame"), v.int("end_frame")]
            };
            if points[1] - points[0] < 2 {
                return Err(ShimError::value(format!("motion path frame extents invalid ({start} to {end}); a path needs at least two frames")));
            }
            let reuse = previous.is_some_and(|p| p.int("length") == points[1] - points[0]
                && p.int("start_frame") != p.int("end_frame") && p.ptr("points") != 0);
            let flags = if reuse { old_flag } else { (old_flag & !PATH_HEAD) | PATH_LINES | if heads { PATH_HEAD } else { 0 } };
            let flags = (flags & !PATH_CAMERA) | if camera { PATH_CAMERA } else { 0 };
            let name = self.value(bone)?.string("name").to_owned();
            let prefix = format!("pose.bones[{}]", serde_json::json!(name));
            let frames = keys.iter().filter(|(path, group, _, _)| {
                if whole_action { path.starts_with(&prefix) } else { *group == name }
            }).filter_map(|k| (k.2 == k.2.trunc()).then_some(k.2 as i64)).collect();
            paths.push(Path { bone, old, range: points, flags, reuse, name,
                len: self.value(rest_bone)?.float("length"), frames,
                samples: Vec::with_capacity((points[1] - points[0]) as usize), });
        }
        if !paths.is_empty() {
            bake |= HAS_PATHS;
            let frames: BTreeSet<_> = paths.iter().flat_map(|p| p.range[0]..p.range[1]).collect();
            let any_camera = paths.iter().any(|p| p.flags & PATH_CAMERA != 0);
            let cameras = if any_camera {
                let saved = (self.frame(), self.subframe());
                let mut cameras = HashMap::new();
                for &frame in &frames {
                    self.frame_set(frame as i32)?;
                    if let Some(matrix) = self.motion_path_camera_matrix(scene)? { cameras.insert(frame, matrix); }
                }
                self.frame_set_subframe(saved.0, saved.1)?;
                cameras
            } else { HashMap::new() };
            let pose_at = self.pose_sampler(object)?;
            for frame in frames {
                let sample = pose_at(frame as f32)?;
                let bones: HashMap<_, _> = sample.bones.iter().map(|b| (b.name.as_str(), b.matrix)).collect();
                for path in paths.iter_mut().filter(|p| (p.range[0]..p.range[1]).contains(&frame)) {
                    let bone = bones.get(path.name.as_str()).ok_or_else(|| ShimError::missing("evaluated pose bone"))?;
                    let point = if path.flags & PATH_HEAD != 0 { Vec3::ZERO } else { Vec3::Y * path.len };
                    let point = sample.world.transform_point3(bone.transform_point3(point));
                    let point = if path.flags & PATH_CAMERA != 0 && let Some(camera) = cameras.get(&frame) {
                        let clip = camera * point.extend(1.);
                        clip.truncate() / clip.w.abs().max(0.0001)
                    } else { point };
                    path.samples.push(point.to_array());
                }
            }
        }
        self.edit(move |e| {
            if !existing_only {
                e.int(pose.key, "avs.path_type", display)?;
                e.int(pose.key, "avs.path_range", range)?;
                e.int(pose.key, "avs.path_sf", start)?;
                e.int(pose.key, "avs.path_ef", end)?;
                e.int(pose.key, "avs.path_bakeflag", bake)?;
            }
            for path in paths {
                let owner = path.bone.owner();
                let key = match path.old {
                    Some(old) => old.key,
                    None => e.add(owner, "bMotionPath", 1)?,
                };
                let points = if path.reuse {
                    Key::data(owner, e.value(key)?.ptr("points"))
                } else {
                    let old_points = if path.old.is_some() { e.value(key)?.ptr("points") } else { 0 };
                    if old_points != 0 { e.delete(Key::data(owner, old_points))?; }
                    e.floats(key, "color", &[1., 0., 0.])?;
                    e.floats(key, "color_post", &[0.1, 1., 0.1])?;
                    e.int(key, "line_thickness", 2)?;
                    e.add(owner, "bMotionPathVert", path.samples.len())?
                };
                let layout = e.file.dna();
                let schema = layout.find("bMotionPathVert").ok_or_else(|| ShimError::missing("bMotionPathVert"))?;
                let stride = layout.structure(schema).ok_or_else(|| ShimError::missing("bMotionPathVert layout"))?.size;
                let offset = layout.field(schema, "co").ok_or_else(|| ShimError::missing("bMotionPathVert.co"))?.offset;
                let endian = e.file.header().endian;
                for (i, co) in path.samples.iter().enumerate() {
                    let flag = if path.reuse {
                        e.value(key)?.array("points").nth(i).map_or(0, |v| v.int("flag") & 1)
                    } else { 0 };
                    for (axis, value) in co.iter().enumerate() {
                        super::animation::put_f32(e.bytes_mut(points)?, i * stride + offset + axis * 4, *value, endian)?;
                    }
                    let is_key = path.frames.contains(&(path.range[0] + i as i64));
                    write_array_elem_uint(e, points, "bMotionPathVert", i, "flag", (flag | 4 | if is_key { 2 } else { 0 }) as u64)?;
                }
                e.ptr(key, "points", points.old)?;
                e.int(key, "start_frame", path.range[0])?;
                e.int(key, "end_frame", path.range[1])?;
                e.int(key, "length", path.samples.len() as i64)?;
                e.int(key, "flag", path.flags)?;
                e.ptr(path.bone.key, "mpath", key.old)?;
            }
            Ok(())
        })
    }

    /// Replace destination stacks with independently owned copies of one pose bone's constraints.
    pub fn pose_copy_constraints(&mut self, source: Handle, destinations: &[Handle]) -> Result<()> {
        let source_flags = self.value(source)?.int("constflag");
        let constraints = self.constraints(source)?;
        if constraints.is_empty() {
            return Err(ShimError::value("No active bone with constraints for copying"));
        }
        if destinations.is_empty() { return Ok(()); }
        let mut records = Vec::new();
        for constraint in constraints {
            let c = self.value(constraint)?;
            let data = c.follow("data").ok_or_else(|| ShimError::missing("constraint data"))?;
            match data.ty() {
                "bArmatureConstraint" | "bChildOfConstraint" | "bTrackToConstraint" |
                "bKinematicConstraint" | "bLocateLikeConstraint" | "bRotateLikeConstraint" |
                "bSizeLikeConstraint" | "bMinMaxConstraint" | "bDistLimitConstraint" |
                "bLocLimitConstraint" | "bRotLimitConstraint" | "bSizeLimitConstraint" |
                "bTransLikeConstraint" | "bTransformConstraint" | "bDampTrackConstraint" |
                "bLockedTrackConstraint" | "bStretchToConstraint" | "bFloorConstraint" |
                "bFollowPathConstraint" | "bPivotConstraint" | "bMaintainVolumeConstraint" |
                "bSameVolumeConstraint" | "bShrinkwrapConstraint" => {},
                kind => return Err(ShimError::unsupported(format!("copying {kind} constraints is not supported"))),
            }
            let targets: Vec<_> = if data.ty() == "bArmatureConstraint" {
                data.list("targets").map(|t| t.bytes().to_vec()).collect()
            } else { Vec::new() };
            records.push((c.bytes().to_vec(), data.ty().to_owned(), data.bytes().to_vec(), targets));
        }
        let mut replace = Vec::new();
        for &target in destinations {
            self.writable(target)?;
            let flags = self.value(target)?.int("constflag") | source_flags;
            let old = self.constraints(target)?.into_iter().map(|c| {
                self.value(c).map(|v| (c.key, v.ptr("data")))
            }).collect::<Result<Vec<_>>>()?;
            replace.push((target.key, flags, old));
        }
        self.edit(move |e| {
            for (target, flags, old) in replace {
                for (constraint, data) in old {
                    e.unlink(target, "constraints", constraint)?;
                    if data != 0 {
                        let key = Key::data(target.owner, data);
                        super::nested::animation::delete_constraint_children(e, key)?;
                        e.delete(key)?;
                    }
                    e.delete(constraint)?;
                }
                for (body, ty, payload, targets) in &records {
                    let constraint = e.add(target.owner, "bConstraint", 1)?;
                    e.bytes_mut(constraint)?.copy_from_slice(body);
                    e.ptr(constraint, "next", 0)?;
                    e.ptr(constraint, "prev", 0)?;
                    let data = e.add(target.owner, ty, 1)?;
                    e.bytes_mut(data)?.copy_from_slice(payload);
                    if ty == "bArmatureConstraint" {
                        e.ptr(data, "targets.first", 0)?;
                        e.ptr(data, "targets.last", 0)?;
                        for bytes in targets {
                            let child = e.add(target.owner, "bConstraintTarget", 1)?;
                            e.bytes_mut(child)?.copy_from_slice(bytes);
                            e.ptr(child, "next", 0)?;
                            e.ptr(child, "prev", 0)?;
                            e.push(data, "targets", child)?;
                        }
                    }
                    e.ptr(constraint, "data", data.old)?;
                    e.push(target, "constraints", constraint)?;
                }
                e.int(target, "constflag", flags)?;
            }
            Ok(())
        })
    }
}

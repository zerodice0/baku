use super::*;
use crate::dom::properties::decompose_matrix;
use ba_blend::{Value, rig::driver_curve};
use glam::{Mat4, Quat, Vec3};
use serde_json::json;

fn fcurve_range(v: Value<'_>) -> Option<[f32; 2]> {
    let at = if v.ptr("bezt") != 0 { "bezt" } else { "fpt" };
    let count = v.int("totvert").max(0) as usize;
    let frames = v
        .array(at)
        .take(count)
        .map(|p| p.floats::<9>("vec")[if at == "bezt" { 3 } else { 0 }]);
    let mut frames = frames;
    let first = frames.next()?;
    Some([first, frames.last().unwrap_or(first)])
}

pub(in crate::dom) fn flip_side(name: &str) -> String {
    let (base, suffix) = name
        .rsplit_once('.')
        .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|x| x.is_ascii_digit()))
        .map_or((name, ""), |(base, suffix)| {
            (base, &name[name.len() - suffix.len() - 1..])
        });
    for (a, b) in [
        ("L", "R"),
        ("R", "L"),
        ("l", "r"),
        ("r", "l"),
        ("Left", "Right"),
        ("Right", "Left"),
        ("left", "right"),
        ("right", "left"),
        ("LEFT", "RIGHT"),
        ("RIGHT", "LEFT"),
    ] {
        for sep in ['.', '_', '-', ' '] {
            if let Some(s) = base.strip_suffix(&format!("{sep}{a}")) {
                return format!("{s}{sep}{b}{suffix}");
            }
            if let Some(s) = base.strip_prefix(&format!("{a}{sep}")) {
                return format!("{b}{sep}{s}{suffix}");
            }
        }
        if a.len() > 1 {
            if let Some(s) = base.strip_suffix(a) {
                return format!("{s}{b}{suffix}");
            }
            if let Some(s) = base.strip_prefix(a) {
                return format!("{b}{s}{suffix}");
            }
        }
    }
    name.into()
}

pub(in crate::dom) fn pose_path(path: &str) -> Option<(String, &str)> {
    let rest = path.strip_prefix("pose.bones[")?;
    let mut json = serde_json::Deserializer::from_str(rest).into_iter::<String>();
    let name = json.next()?.ok()?;
    let rest = rest[json.byte_offset()..].strip_prefix(']')?;
    Some((name, rest))
}

impl NativeEngine {
    pub fn api_action_range(&self, h: Handle, manual: bool) -> Result<[f32; 2]> {
        let a = self.value(h)?;
        if manual && a.int("flag") & (1 << 12) != 0 {
            return Ok([a.float("frame_start"), a.float("frame_end")]);
        }
        let mut range = [f32::INFINITY, f32::NEG_INFINITY];
        for h in self.collection_items(h, "fcurves")? {
            if let Some([lo, hi]) = fcurve_range(self.value(h)?) {
                range = [range[0].min(lo), range[1].max(hi)];
            }
        }
        Ok(if range[0].is_finite() {
            [range[0].max(-1048574.), range[1].min(1048574.)]
        } else {
            [0.; 2]
        })
    }
    pub fn api_action_set_range(&mut self, h: Handle, range: [f32; 2]) -> Result<()> {
        self.writable(h)?;
        self.edit(|e| {
            let flag = e.value(h.key)?.int("flag") | (1 << 12);
            e.int(h.key, "flag", flag)?;
            e.floats(h.key, "frame_start", &range[..1])?;
            e.floats(h.key, "frame_end", &[range[0].max(range[1])])
        })
    }
    pub fn api_action_empty(&self, h: Handle) -> Result<bool> {
        let a = self.value(h)?;
        Ok(a.int("layer_array_num") == 0
            && a.int("slot_array_num") == 0
            && a.ptr("curves.first") == 0
            && a.ptr("groups.first") == 0)
    }
    pub fn api_action_deselect(&mut self, h: Handle) -> Result<()> {
        self.writable(h)?;
        let mut edits = Vec::new();
        for curve in self.collection_items(h, "fcurves")? {
            let v = self.value(curve)?;
            let ptr = v.ptr("bezt");
            if ptr != 0 {
                edits.push((
                    Key::data(curve.owner(), ptr),
                    v.int("totvert").max(0) as usize,
                ));
            }
        }
        self.edit(|e| {
            let dna = e.file.dna();
            let id = dna
                .find("BezTriple")
                .ok_or_else(|| ShimError::invalid("missing BezTriple"))?;
            let stride = dna
                .structure(id)
                .ok_or_else(|| ShimError::invalid("missing BezTriple layout"))?
                .size;
            let offsets = ["f1", "f2", "f3"].map(|f| dna.field(id, f).map_or(0, |f| f.offset));
            for &(key, count) in &edits {
                for p in e.bytes_mut(key)?.chunks_exact_mut(stride).take(count) {
                    for off in offsets {
                        p[off] &= !1;
                    }
                }
            }
            Ok(())
        })
    }
    pub fn api_fcurve_range(&self, h: Handle) -> Result<[f32; 2]> {
        Ok(fcurve_range(self.value(h)?).unwrap_or([0.; 2]))
    }
    pub fn api_fcurve_empty(&self, h: Handle) -> Result<bool> {
        let v = self.value(h)?;
        Ok(v.int("totvert") == 0
            && v.ptr("driver") == 0
            && !v
                .list("modifiers")
                .any(|m| matches!(m.int("type"), 1 | 2 | 8 | 9) && m.int("flag") & 9 == 0))
    }
    pub fn api_fcurve_samples(&self, h: Handle) -> Result<Vec<[f32; 2]>> {
        let v = self.value(h)?;
        Ok(v.array("fpt")
            .take(v.int("totvert").max(0) as usize)
            .map(|p| p.floats("vec"))
            .collect())
    }
    pub fn api_fcurve_set_sample(&mut self, h: Handle, i: usize, xy: [f32; 2]) -> Result<()> {
        self.writable(h)?;
        let v = self.value(h)?;
        if v.array("fpt")
            .take(v.int("totvert").max(0) as usize)
            .nth(i)
            .is_none()
        {
            return Err(ShimError::range("sample index"));
        }
        let ptr = Key::data(h.owner(), v.ptr("fpt"));
        self.edit(|e| {
            let dna = e.file.dna();
            let id = dna
                .find("FPoint")
                .ok_or_else(|| ShimError::invalid("missing FPoint"))?;
            let stride = dna.structure(id).unwrap().size;
            let off = dna.field(id, "vec").unwrap().offset;
            let endian = e.file.header().endian;
            let raw = e.bytes_mut(ptr)?;
            for (axis, x) in xy.into_iter().enumerate() {
                let pos = i * stride + off + axis * 4;
                raw[pos..pos + 4].copy_from_slice(&match endian {
                    ba_blend::Endian::Little => x.to_le_bytes(),
                    ba_blend::Endian::Big => x.to_be_bytes(),
                });
            }
            Ok(())
        })
    }
    pub fn api_fcurve_autoflags(&mut self, h: Handle, owner: Handle) -> Result<()> {
        let curve = self.value(h)?;
        let path = curve.string("rna_path");
        let (record, property) = self.resolve_record(owner, path)?;
        let val = self.get_json(record, &property)?;
        let sample = val
            .as_array()
            .and_then(|v| v.get(curve.int("array_index").max(0) as usize))
            .unwrap_or(&val);
        let old = curve.int("flag") & !((1 << 11) | (1 << 12));
        let bits = if sample.is_f64() {
            0
        } else if sample.is_i64() || sample.is_u64() {
            1 << 11
        } else {
            (1 << 11) | (1 << 12)
        };
        self.writable(h)?;
        self.edit(|e| e.int(h.key, "flag", old | bits))
    }
    pub fn api_shape_relative(&self, h: Handle) -> Result<Option<Handle>> {
        let key = self.handle(Key::id(h.owner()))?;
        let idx = self.value(h)?.int("relative").max(0) as usize;
        Ok(self.collection_items(key, "key_blocks")?.get(idx).copied())
    }
    pub fn api_shape_set_relative(&mut self, h: Handle, relative: Handle) -> Result<()> {
        self.writable(h)?;
        let key = self.handle(Key::id(h.owner()))?;
        let idx = self
            .collection_items(key, "key_blocks")?
            .iter()
            .position(|&v| v == relative)
            .ok_or_else(|| ShimError::value("relative key does not belong to this Key"))?;
        self.edit(|e| e.int(h.key, "relative", idx as i64))
    }
    pub fn api_shape_normals(&self, h: Handle, domain: &str) -> Result<Vec<f32>> {
        let key = self.value(self.handle(Key::id(h.owner()))?)?;
        let Some(mesh) = key.follow("from").filter(|v| v.ty() == "Mesh") else {
            return Ok(Vec::new());
        };
        let target = self.handle(Key::id(mesh.old()))?;
        let mut mesh = self.mesh_read(target)?;
        let points = self.key_block_points(h)?;
        for (dst, src) in mesh.positions.iter_mut().zip(points) {
            *dst = src;
        }
        mesh.custom_normals = None;
        let values = match domain {
            "POINT" => ba_blend::mesh::vertex_normals(
                &mesh.positions,
                &mesh.corner_verts,
                &mesh.face_offsets,
                None,
            )
            .map_err(invalid)?,
            "FACE" => api_mesh_normals(&mesh, "FACE")?,
            _ => {
                if let Some(layer) = self
                    .bmesh_read(target)?
                    .attrs
                    .corner_attrs
                    .into_iter()
                    .find(|v| v.name == "custom_normal" && v.data_type == 2)
                {
                    let encoded = layer
                        .values
                        .into_iter()
                        .flatten()
                        .map(|v| match v {
                            AttrElem::Int2(x) => x.map(|x| x as i16),
                            _ => [0; 2],
                        })
                        .collect();
                    mesh.custom_normals = Some(CustomNormals::Encoded(MeshDomain::Corner, encoded));
                    mesh.decode_corner_normals().map_err(invalid)?;
                }
                match mesh.custom_normals {
                    Some(CustomNormals::Float(_, value)) => value,
                    _ => mesh.auto_corner_normals().map_err(invalid)?,
                }
            }
        };
        Ok(values.into_iter().flatten().collect())
    }
    pub fn api_shape_property(
        &mut self,
        h: Handle,
        field: &str,
        set: Option<bool>,
    ) -> Result<serde_json::Value> {
        let shape = self.value(h)?;
        if field == "frame" {
            return Ok(json!(shape.float("pos") * 100.));
        }
        let bit = if field == "select" { 1 << 1 } else { 1 << 3 };
        let flags = shape.int("flag");
        if let Some(on) = set {
            self.writable(h)?;
            self.edit(|e| e.int(h.key, "flag", (flags & !bit) | if on { bit } else { 0 }))?;
        }
        Ok(json!(set.unwrap_or(flags & bit != 0)))
    }

    pub fn api_action_flip(&mut self, h: Handle, object: Handle) -> Result<()> {
        self.writable(h)?;
        let rig = self.value(object)?;
        if rig.follow("data").is_none_or(|v| v.ty() != "bArmature") {
            return Err(ShimError::value("expected an armature object"));
        }
        let arm = self.ptr(object, "data")?.unwrap();
        let bones: HashMap<_, _> = self
            .collection_items(arm, "bones")?
            .into_iter()
            .map(|b| {
                let v = self.value(b).unwrap();
                (
                    v.string("name").to_owned(),
                    (
                        Mat4::from_cols_array(&v.floats("arm_mat")),
                        v.int("flag") & (1 << 4) != 0,
                    ),
                )
            })
            .collect();
        let channels: HashMap<_, _> = rig
            .follow("pose")
            .into_iter()
            .flat_map(|p| p.list("chanbase"))
            .map(|b| (b.string("name"), b))
            .collect();
        let slots = self.collection_items(h, "slots")?;
        let Some(first) = slots.first().copied() else {
            return Ok(());
        };
        let identifier = format!("OB{}", rig.id_name());
        let picked = slots
            .into_iter()
            .find(|&slot| {
                self.value(slot).is_ok_and(|v| {
                    v.string("identifier") == identifier || v.string("name") == identifier
                })
            })
            .unwrap_or(first);
        let slot = self.value(picked)?.int("handle");
        let mut selected = std::collections::HashSet::new();
        for bag in self.collection_items(h, "channelbags")? {
            if self.value(bag)?.int("slot_handle") == slot {
                selected.extend(self.collection_items(bag, "fcurves")?);
            }
        }
        let reflect = Mat4::from_scale(Vec3::new(-1., 1., 1.));
        let mut paths = Vec::new();
        let mut groups = HashMap::new();
        let mut by_bone = HashMap::<String, Vec<_>>::new();
        for fc in self.collection_items(h, "fcurves")? {
            let v = self.value(fc)?;
            let rna_path = if v.field("rna_path").is_some() {
                v.string("rna_path")
            } else {
                v.string("rna_path_ptr")
            };
            let Some((bone, path)) = pose_path(rna_path) else {
                continue;
            };
            let flipped = flip_side(&bone);
            if flipped != bone {
                paths.push((fc, format!("pose.bones[{}]{}", json!(flipped), path)));
                if let Some(group) = v.follow("grp") {
                    groups
                        .entry(Key::data(h.owner(), group.old()))
                        .or_insert_with(|| flip_side(group.string("name")));
                }
            }
            if !selected.contains(&fc) {
                continue;
            }
            let name = match path {
                ".location" => 0,
                ".rotation_euler" => 1,
                ".rotation_quaternion" => 2,
                ".rotation_axis_angle" => 3,
                ".scale" => 4,
                ".rotation_mode" => 5,
                _ => continue,
            };
            let Some(mut curve) = driver_curve(v) else {
                continue;
            };
            let index = curve.array_index as usize;
            if index > 3 || scale_width(name) <= index || v.ptr("bezt") == 0 {
                continue;
            }
            curve.modifiers.clear();
            curve.cycles = None;
            by_bone
                .entry(bone)
                .or_default()
                .push((fc, curve, name, index));
        }
        let mut edits = Vec::new();
        for (bone, curves) in by_bone {
            let Some(&(rest, connected)) = bones.get(&bone) else {
                continue;
            };
            let opposite = bones
                .get(&flip_side(&bone))
                .filter(|_| flip_side(&bone) != bone);
            let dst = opposite.map_or(rest, |(m, _)| *m);
            let p = channels.get(bone.as_str()).copied();
            let mut times: Vec<_> = curves
                .iter()
                .flat_map(|(_, curve, _, _)| curve.keyframes.iter().map(|k| k.frame.round()))
                .collect();
            times.sort_by(f32::total_cmp);
            times.dedup();
            for frame in times {
                let mut loc = p.map_or([0.; 3], |v| v.floats("loc"));
                let mut eul = p.map_or([0.; 3], |v| v.floats("eul"));
                let mut q = p.map_or([1., 0., 0., 0.], |v| v.floats("quat"));
                let mut aa = p.map_or([0., 0., 1., 0.], |v| {
                    let [x, y, z] = v.floats("rotAxis");
                    [v.float("rotAngle"), x, y, z]
                });
                let mut scale = p.map_or([1.; 3], |v| {
                    v.floats(if v.field("scale").is_some() {
                        "scale"
                    } else {
                        "size"
                    })
                });
                let mut mode = p.map_or(0, |v| v.int("rotmode") as i32);
                for (_, curve, kind, i) in &curves {
                    let val = ba_anim::fcurve::evaluate(curve, frame).map_err(invalid)?;
                    match kind {
                        0 => loc[*i] = val,
                        1 => eul[*i] = val,
                        2 => q[*i] = val,
                        3 => aa[*i] = val,
                        4 => scale[*i] = val,
                        _ => mode = (val + 0.5).floor() as i32,
                    }
                }
                let rotation = rotation_quat(mode, eul, q, aa);
                let mut matrix = dst.inverse()
                    * reflect
                    * rest
                    * Mat4::from_scale_rotation_translation(
                        scale.into(),
                        rotation,
                        if connected { Vec3::ZERO } else { loc.into() },
                    )
                    * reflect;
                if opposite.is_none() && rest.x_axis.x.abs() <= 1e-6 {
                    matrix = Mat4::from_scale(Vec3::new(-1., 1., -1.)) * matrix;
                }
                let (location, scale, euler, quaternion, (axis, angle)) =
                    decompose_matrix(&matrix, mode)?;
                let quaternion = [quaternion.w, quaternion.x, quaternion.y, quaternion.z];
                let axis_angle = [angle, axis[0], axis[1], axis[2]];
                for (fc, curve, kind, i) in &curves {
                    let Some((k, key)) = curve
                        .keyframes
                        .iter()
                        .enumerate()
                        .find(|(_, k)| k.frame.round() == frame)
                    else {
                        continue;
                    };
                    let target = match (kind, mode) {
                        (0, _) => location[*i],
                        (1, 1..=6) => euler[*i],
                        (2, 0) => quaternion[*i],
                        (3, -1) => axis_angle[*i],
                        (4, _) => scale[*i],
                        (1, _) => eul[*i],
                        (2, _) => q[*i],
                        (3, _) => aa[*i],
                        _ => continue,
                    };
                    edits.push((*fc, k, [key.frame, target]));
                }
            }
        }
        self.transaction(|e| {
            let mut touched = std::collections::HashSet::new();
            for (fc, i, p) in edits {
                e.fcurve_point_set(fc, i, "co_ui", &json!(p))?;
                touched.insert(fc);
            }
            for fc in touched {
                e.fcurve_update(fc)?;
            }
            for (fc, path) in paths {
                e.set_fcurve_data_path(fc, &path)?;
            }
            e.edit(|edit| {
                for (group, name) in groups {
                    edit.string(group, "name", &name)?;
                }
                Ok(())
            })?;
            Ok(())
        })
    }
}

fn scale_width(kind: usize) -> usize {
    match kind {
        2 | 3 => 4,
        5 => 1,
        _ => 3,
    }
}

pub(super) fn rotation_quat(mode: i32, eul: [f32; 3], q: [f32; 4], a: [f32; 4]) -> Quat {
    match mode {
        0 => {
            let q = Quat::from_xyzw(q[1], q[2], q[3], q[0]);
            if q.length_squared() > 1e-20 {
                q.normalize()
            } else {
                Quat::IDENTITY
            }
        }
        -1 => Quat::from_axis_angle(
            Vec3::from_array([a[1], a[2], a[3]])
                .try_normalize()
                .unwrap_or(Vec3::Y),
            a[0],
        ),
        _ => {
            let mode = i64::from(mode);
            let [a, b, c] = super::object::permute(mode).map(|i| eul[i]);
            Quat::from_euler(super::object::order(mode), a, b, c)
        }
    }
}

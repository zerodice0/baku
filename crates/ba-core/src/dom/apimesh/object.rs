use super::{Handle, Key, NativeEngine, Result, ShimError, invalid};
use crate::dom::edit::Edit;
use ba_blend::Value;
use glam::{EulerRot, Mat3, Mat4, Quat, Vec3};
use serde_json::{Value as Json, json};
use std::path::Path;

const MODES: [&str; 8] = [
    "AXIS_ANGLE",
    "QUATERNION",
    "XYZ",
    "XZY",
    "YXZ",
    "YZX",
    "ZXY",
    "ZYX",
];
pub(super) fn order(mode: i64) -> EulerRot {
    match mode {
        2 => EulerRot::YZX,
        3 => EulerRot::ZXY,
        4 => EulerRot::XZY,
        5 => EulerRot::YXZ,
        6 => EulerRot::XYZ,
        _ => EulerRot::ZYX,
    }
}
pub(super) fn permute(mode: i64) -> [usize; 3] {
    match mode {
        2 => [1, 2, 0],
        3 => [2, 0, 1],
        4 => [0, 2, 1],
        5 => [1, 0, 2],
        6 => [0, 1, 2],
        _ => [2, 1, 0],
    }
}
fn read_rot(v: Value<'_>, mode: i64, delta: bool) -> Quat {
    match mode {
        -1 if !delta => {
            let axis = Vec3::from_array(v.floats("rotAxis")).normalize_or_zero();
            if axis == Vec3::ZERO {
                Quat::IDENTITY
            } else {
                Quat::from_axis_angle(axis, v.float("rotAngle"))
            }
        }
        0 => {
            let [w, x, y, z] = v.floats(if delta { "dquat" } else { "quat" });
            let q = Quat::from_xyzw(x, y, z, w);
            if q.length_squared() < 1e-20 {
                Quat::IDENTITY
            } else {
                q.normalize()
            }
        }
        _ => {
            let d = v.floats::<3>(if delta {
                "drot"
            } else if v.ty() == "Object" {
                "rot"
            } else {
                "eul"
            });
            let [a, b, c] = permute(mode);
            Quat::from_euler(order(mode), d[a], d[b], d[c])
        }
    }
}
fn write_rot(e: &mut Edit<'_>, key: Key, mode: i64, q: Quat, object: bool) -> Result<()> {
    match mode {
        -1 => {
            let (axis, angle) = q.to_axis_angle();
            e.floats(key, "rotAxis", &axis.to_array())?;
            e.floats(key, "rotAngle", &[angle])
        }
        0 => e.floats(key, "quat", &[q.w, q.x, q.y, q.z]),
        _ => {
            let (a, b, c) = q.to_euler(order(mode));
            let mut d = [0.; 3];
            for (i, x) in permute(mode).into_iter().zip([a, b, c]) {
                d[i] = x;
            }
            e.floats(key, if object { "rot" } else { "eul" }, &d)
        }
    }
}
impl NativeEngine {
    pub fn clear_object_transforms(&mut self, objects: &[Handle], component: &str, delta: bool) -> Result<()> {
        for &object in objects { self.writable(object)?; }
        self.edit(|edit| {
            for &object in objects { Self::clear_object_transform(edit, object.key, component, delta)?; }
            Ok(())
        })
    }

    fn clear_object_transform(e: &mut Edit<'_>, key: Key, component: &str, delta: bool) -> Result<()> {
        let object = e.value(key)?;
        let locks = object.int("protectflag");
        let mode = object.int("rotmode");
        let masked3 = |field, shift, identity| {
            let mut value = object.floats::<3>(field);
            for (i, x) in value.iter_mut().enumerate() {
                if locks & (1_i64 << (shift + i)) == 0 {
                    *x = identity;
                }
            }
            value
        };
        if component == "rotation" && locks & (7 << 3 | 1 << 9) != 0
            && locks & (1 << 10) == 0 && mode <= 0
        {
            let rotation = read_rot(object, mode, false);
            let (z, y, x) = rotation.to_euler(EulerRot::ZYX);
            let [x, y, z] = std::array::from_fn(|i| {
                if locks & (1 << (3 + i)) == 0 { 0.0 } else { [x, y, z][i] }
            });
            let mut rotation = Quat::from_euler(EulerRot::ZYX, z, y, x);
            if mode == 0 && object.floats::<4>("quat")[0].is_sign_negative() != rotation.w.is_sign_negative() {
                rotation = -rotation;
            }
            return write_rot(e, key, mode, rotation, true);
        }
        let (normal, offset, shift, identity) = match component {
            "location" => ("loc", "dloc", 0, 0.0),
            "scale" => (if object.field("scale").is_some() { "scale" } else { "size" }, "dscale", 6, 1.0),
            "rotation" if mode > 0 => ("rot", "drot", 3, 0.0),
            "rotation" if mode == 0 => {
                let zero = |field| {
                    let mut q = object.floats::<4>(field);
                    if locks & (1 << 9) == 0 { q[0] = 1.0; }
                    for (i, x) in q[1..].iter_mut().enumerate() {
                        if locks & (1 << (3 + i)) == 0 { *x = 0.0; }
                    }
                    q
                };
                let q = zero("quat");
                let dq = delta.then(|| zero("dquat"));
                e.floats(key, "quat", &q)?;
                if let Some(dq) = dq { e.floats(key, "dquat", &dq)?; }
                return Ok(());
            }
            "rotation" => {
                let axis = |field| {
                    let mut axis = masked3(field, 3, 0.0);
                    if (axis[0] - axis[1]).abs() <= f32::EPSILON
                        && (axis[1] - axis[2]).abs() <= f32::EPSILON
                    {
                        axis[1] = 1.0;
                    }
                    axis
                };
                let normal = axis("rotAxis");
                let offset = delta.then(|| axis("drotAxis"));
                e.floats(key, "rotAxis", &normal)?;
                if locks & (1 << 9) == 0 { e.floats(key, "rotAngle", &[0.0])?; }
                if let Some(offset) = offset {
                    e.floats(key, "drotAxis", &offset)?;
                    if locks & (1 << 9) == 0 { e.floats(key, "drotAngle", &[0.0])?; }
                }
                return Ok(());
            }
            _ => return Err(ShimError::value("unknown transform component")),
        };
        let value = masked3(normal, shift, identity);
        let delta = delta.then(|| masked3(offset, shift, identity));
        e.floats(key, normal, &value)?;
        if let Some(delta) = delta { e.floats(key, offset, &delta)?; }
        Ok(())
    }
}

fn flag_spec(name: &str) -> Option<(&'static str, i64, usize, bool)> {
    Some(match name {
        "add_rest_position_attribute" => ("modifier_flag", 1, 1, false),
        "lock_location" => ("protectflag", 1, 3, false),
        "lock_rotation" => ("protectflag", 1 << 3, 3, false),
        "lock_scale" => ("protectflag", 1 << 6, 3, false),
        "lock_rotation_w" => ("protectflag", 1 << 9, 1, false),
        "lock_rotations_4d" => ("protectflag", 1 << 10, 1, false),
        _ => return None,
    })
}
fn def_modifier(ty: &str) -> bool {
    matches!(
        ty,
        "ArmatureModifierData"
            | "LatticeModifierData"
            | "CurveModifierData"
            | "WaveModifierData"
            | "SmoothModifierData"
            | "CastModifierData"
            | "DisplaceModifierData"
            | "HookModifierData"
            | "SoftbodyModifierData"
            | "MeshDeformModifierData"
            | "SimpleDeformModifierData"
            | "ShrinkwrapModifierData"
            | "WarpModifierData"
            | "CorrectiveSmoothModifierData"
            | "LaplacianSmoothModifierData"
            | "LaplacianDeformModifierData"
            | "SurfaceDeformModifierData"
            | "MeshCacheModifierData"
            | "MeshSequenceCacheModifierData"
            | "ClothModifierData"
    )
}
fn moves(v: Value<'_>) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut object = Some(v);
    while let Some(o) = object {
        if !seen.insert(o.old()) {
            break;
        }
        if o.follow("adt").is_some_and(|v| {
            v.ptr("action") != 0 || v.ptr("nla_tracks.first") != 0 || v.ptr("drivers.first") != 0
        }) || o.ptr("constraints.first") != 0
        {
            return true;
        }
        object = o.follow("parent");
    }
    false
}
impl NativeEngine {
    pub fn api_object_cache_release(&self, h: Handle) -> Result<()> {
        if self.value(h)?.ty() != "Object" {
            return Err(ShimError::value("expected an Object"));
        }
        // The lowering cache owns a single shared scene snapshot. The authored and
        // currently published documents must survive a render cache release.
        self.doc.eval_cache.clear();
        Ok(())
    }

    fn object_animation_bags(&self, h: Handle) -> Result<Vec<Handle>> {
        let Some(adt) = self.value(h)?.follow("adt") else {
            return Ok(Vec::new());
        };
        let mut uses = std::collections::BTreeSet::new();
        uses.insert((adt.ptr("action"), adt.int("slot_handle")));
        let mut strips: Vec<_> = adt
            .list("nla_tracks")
            .flat_map(|tr| tr.list("strips"))
            .collect();
        while let Some(strip) = strips.pop() {
            uses.insert((strip.ptr("act"), strip.int("action_slot_handle")));
            strips.extend(strip.list("strips"));
        }
        let mut bags = Vec::new();
        for (old, slot) in uses {
            let Some(action) = self.document().get(old) else {
                continue;
            };
            let action = self.handle(Key::id(action.old()))?;
            for layer in self.collection_items(action, "layers")? {
                for strip in self.collection_items(layer, "strips")? {
                    for bag in self.collection_items(strip, "channelbags")? {
                        if self.value(bag)?.int("slot_handle") == slot {
                            bags.push(bag);
                        }
                    }
                }
            }
        }
        Ok(bags)
    }
    fn api_object_has_modifier_animation(&self, h: Handle) -> Result<bool> {
        let has_animation = |curves: &[Handle]| {
            curves.iter().any(|&fc| {
                self.value(fc)
                    .is_ok_and(|fc| fc.string("rna_path").starts_with("modifiers["))
            })
        };
        for bag in self.object_animation_bags(h)? {
            if has_animation(&self.collection_items(bag, "fcurves")?) {
                return Ok(true);
            }
        }
        Ok(self.value(h)?.follow("adt").is_some_and(|a| {
            a.list("drivers")
                .any(|fc| fc.string("rna_path").starts_with("modifiers["))
        }))
    }
    fn api_convert_rotation_curves(
        &mut self,
        h: Handle,
        old: i64,
        new: i64,
        bake: bool,
        warnings: &mut Vec<String>,
    ) -> Result<bool> {
        const PATHS: [&str; 3] = [
            "rotation_axis_angle",
            "rotation_quaternion",
            "rotation_euler",
        ];
        let idx = |m: i64| (m + 1).clamp(0, 2) as usize;
        let object = self.value(h)?;
        let is_pose = object.ty() == "bPoseChannel";
        let owner = if is_pose {
            self.handle(Key::id(h.owner()))?
        } else {
            h
        };
        let group = if is_pose {
            object.string("name")
        } else {
            "Object Transforms"
        }
        .to_owned();
        let prefix = if is_pose {
            format!("pose.bones[{}].", json!(group))
        } else {
            String::new()
        };
        let mut converted = false;
        let base = [
            {
                let [x, y, z] = object.floats("rotAxis");
                [object.float("rotAngle"), x, y, z]
            },
            object.floats("quat"),
            {
                let [x, y, z] = object.floats(if is_pose { "eul" } else { "rot" });
                [x, y, z, 0.]
            },
        ];
        for bag in self.object_animation_bags(owner)? {
            if self.writable(bag).is_err() {
                continue;
            }
            let mut curves: [Vec<_>; 3] = [Vec::new(), Vec::new(), Vec::new()];
            let mut mode_curve = None;
            for f in self.collection_items(bag, "fcurves")? {
                let v = self.value(f)?;
                let Some(path) = v.string("rna_path").strip_prefix(&prefix) else {
                    continue;
                };
                if let Some(i) = PATHS.iter().position(|&s| s == path) {
                    curves[i].push(f);
                } else if path == "rotation_mode" {
                    mode_curve = Some(f);
                }
            }
            let mut samples = Vec::new();
            let mut frames = Vec::new();
            let read = |h| -> Result<_> {
                ba_blend::rig::driver_curve(self.value(h)?)
                    .ok_or_else(|| ShimError::invalid("invalid rotation F-Curve"))
            };
            let all = curves
                .iter()
                .map(|list| list.iter().copied().map(read).collect::<Result<Vec<_>>>())
                .collect::<Result<Vec<_>>>()?;
            let mode = mode_curve.map(read).transpose()?;
            for (source, channel) in all.iter().enumerate() {
                for curve in channel {
                    let keys = curve.keys();
                    if bake && let (Some(first), Some(last)) = (keys.first(), keys.last()) {
                        let (lo, hi) = (first.co[0].trunc(), last.co[0].trunc());
                        if hi - lo > 1_000_000. {
                            return Err(ShimError::range("rotation bake frame limit exceeded"));
                        }
                        frames.extend((lo as i32..=hi as i32).map(|f| f as f32).filter(|&f| {
                            idx(mode
                                .as_ref()
                                .map_or(Ok(old), |m| {
                                    ba_anim::fcurve::evaluate(m, f).map(|v| v.round() as i64)
                                })
                                .unwrap_or(old))
                                == source
                        }));
                    } else {
                        frames.extend(keys.iter().map(|key| key.co[0]));
                    }
                }
            }
            if let Some(curve) = &mode {
                frames.extend(curve.keys().iter().map(|key| key.co[0]));
            }
            frames.sort_unstable_by(f32::total_cmp);
            frames.dedup();
            let sample = |curve: &ba_blend::rig::FCurve, frame| {
                ba_anim::fcurve::evaluate(curve, frame).map_err(invalid)
            };
            for frame in frames {
                let m = if let Some(curve) = &mode {
                    sample(curve, frame)?.round() as i64
                } else {
                    old
                };
                let source = idx(m);
                if all[source].is_empty() {
                    continue;
                }
                let mut axes = base[source];
                for curve in &all[source] {
                    if let Some(ax) = axes.get_mut(curve.array_index as usize) {
                        *ax = sample(curve, frame)?;
                    }
                }
                let q = match m {
                    -1 => {
                        let axis =
                            Vec3::from_array([axes[1], axes[2], axes[3]]).normalize_or_zero();
                        if axis == Vec3::ZERO {
                            Quat::IDENTITY
                        } else {
                            Quat::from_axis_angle(axis, axes[0])
                        }
                    }
                    0 => Quat::from_xyzw(axes[1], axes[2], axes[3], axes[0]).normalize(),
                    _ => {
                        let [a, b, c] = permute(m);
                        Quat::from_euler(order(m), axes[a], axes[b], axes[c])
                    }
                };
                let mut axes = match new {
                    -1 => {
                        let (v, r) = q.to_axis_angle();
                        [r, v.x, v.y, v.z]
                    }
                    0 => [q.w, q.x, q.y, q.z],
                    _ => {
                        let [i, j, k] = permute(new);
                        let (a, b, c) = q.to_euler(order(new));
                        let mut r = [0.; 4];
                        r[i] = a;
                        r[j] = b;
                        r[k] = c;
                        r
                    }
                };
                if let Some((_, prev)) = samples.last() {
                    let prev: &[f32; 4] = prev;
                    if new == 0 && axes.iter().zip(prev).map(|(a, b)| a * b).sum::<f32>() < 0. {
                        axes = axes.map(|x| -x);
                    }
                    if new > 0 {
                        for (a, p) in axes[..3].iter_mut().zip(prev) {
                            *a +=
                                ((*p - *a) / std::f32::consts::TAU).round() * std::f32::consts::TAU;
                        }
                    }
                }
                samples.push((frame, axes));
            }
            if !samples.is_empty() {
                converted = true;
                let target_group = self
                    .collection_items(bag, "groups")?
                    .into_iter()
                    .find(|&g| self.value(g).is_ok_and(|v| v.string("name") == group));
                let target_group = match target_group {
                    Some(g) => g,
                    None => self.api_action_group_new(bag, &group)?,
                };
                let path = format!("{prefix}{}", PATHS[idx(new)]);
                for curve in curves.into_iter().flatten() {
                    self.action_channelbag_fcurve_remove(bag, curve)?;
                }
                for i in 0..if new > 0 { 3 } else { 4 } {
                    let curve = self.action_channelbag_fcurve_new(bag, &path, i as i32, None)?;
                    self.api_fcurve_assign_group(curve, Some(target_group))?;
                    self.fcurve_keyframe_points_add(curve, samples.len())?;
                    let coords: Vec<_> = samples
                        .iter()
                        .flat_map(|(frame, axes)| [*frame, axes[i]])
                        .collect();
                    self.fcurve_keyframe_points_set_co(curve, &coords)?;
                    self.fcurve_update(curve)?;
                }
            }
            if let Some(fc) = mode_curve {
                let mut co = self.fcurve_keyframe_points_get_co(fc)?;
                for v in co.iter_mut().skip(1).step_by(2) {
                    *v = new as f32;
                }
                if !co.is_empty() {
                    self.fcurve_keyframe_points_set_co(fc, &co)?;
                    self.fcurve_update(fc)?;
                }
            }
        }
        if self.value(owner)?.follow("adt").is_some_and(|d| {
            d.list("drivers").any(|v| {
                v.string("rna_path")
                    .strip_prefix(&prefix)
                    .is_some_and(|path| PATHS.contains(&path))
            })
        }) {
            warnings.push(format!(
                "Object '{}': rotation-mode conversion does not change drivers",
                self.value(owner)?.id_name()
            ));
        }
        Ok(converted)
    }
    pub fn api_object_rot_mode(
        &mut self,
        h: Handle,
        target: &str,
        bake: bool,
        warnings: &mut Vec<String>,
    ) -> Result<()> {
        let mode = MODES
            .iter()
            .position(|&x| x == target)
            .ok_or_else(|| ShimError::value("invalid rotation mode"))? as i64
            - 1;
        self.writable(h)?;
        let v = self.value(h)?;
        let original = v.int("rotmode");
        let is_object = v.ty() == "Object";
        if !is_object && v.ty() != "bPoseChannel" {
            return Err(ShimError::value("expected an Object or PoseBone"));
        }
        let rot = read_rot(v, original, false);
        self.transaction(|e| {
            let converted = e.api_convert_rotation_curves(h, original, mode, bake, warnings)?;
            e.edit(|e| {
                e.int(h.key, "rotmode", mode)?;
                if !converted {
                    write_rot(e, h.key, mode, rot, is_object)?;
                }
                Ok(())
            })
        })
    }
    pub fn api_object_transform_property(
        &mut self,
        h: Handle,
        name: &str,
        set: Option<Json>,
    ) -> Result<Json> {
        let v = self.value(h)?;
        if let Some((field, mask, n, invert)) = flag_spec(name) {
            let flags = v.int(field);
            if let Some(set) = set {
                self.writable(h)?;
                let row: Vec<bool> = if n == 1 {
                    vec![
                        set.as_bool()
                            .ok_or_else(|| ShimError::value("expected a boolean"))?,
                    ]
                } else {
                    serde_json::from_value(set).map_err(invalid)?
                };
                if row.len() != n {
                    return Err(ShimError::value("expected three boolean axes"));
                }
                let f = row.into_iter().enumerate().fold(flags, |f, (i, b)| {
                    if b ^ invert {
                        f | mask << i
                    } else {
                        f & !(mask << i)
                    }
                });
                self.edit(|e| e.int(h.key, field, f))?;
                return Ok(Json::Null);
            }
            return Ok(if n == 1 {
                json!((flags & mask != 0) ^ invert)
            } else {
                json!(std::array::from_fn::<_, 3, _>(|i| (flags & (mask << i)
                    != 0)
                    ^ invert))
            });
        }
        let field = match name {
            "delta_rotation_quaternion" => "dquat",
            "rotation_axis_angle" => "rotAxis",
            _ => return Err(ShimError::invalid("unknown transform property")),
        };
        if let Some(set) = set {
            self.writable(h)?;
            let a: [f32; 4] = serde_json::from_value(set).map_err(invalid)?;
            if a.iter().any(|v| !v.is_finite()) {
                return Err(ShimError::value("invalid transform vector"));
            }
            self.edit(|e| {
                if name == "rotation_axis_angle" {
                    e.floats(h.key, "rotAngle", &a[..1])?;
                    e.floats(h.key, field, &a[1..])
                } else {
                    e.floats(h.key, field, &a)
                }
            })?;
            return Ok(Json::Null);
        }
        Ok(if name == "rotation_axis_angle" {
            let [x, y, z] = v.floats(field);
            json!([v.float("rotAngle"), x, y, z])
        } else {
            json!(v.floats::<4>(field))
        })
    }
    pub fn api_find_armature(&self, h: Handle, layer: Option<Handle>) -> Result<Option<Handle>> {
        let v = self.value(h)?;
        let selection = self.value(layer.unwrap_or(self.view_layer()?))?;
        let virtual_arm = v
            .follow("parent")
            .filter(|p| p.int("type") == 25 && v.int("partype") & 15 == 4);
        let mut last = virtual_arm;
        let selected = |a: Value<'_>| {
            selection
                .list("object_bases")
                .any(|b| b.ptr("object") == a.old() && b.int("flag") & 1 != 0)
        };
        if !virtual_arm.is_some_and(selected) {
            for m in v.list("modifiers") {
                if !matches!(
                    m.ty(),
                    "ArmatureModifierData" | "GreasePencilArmatureModifierData"
                ) {
                    continue;
                }
                last = m.follow("object");
                if last.is_some_and(selected) {
                    break;
                }
            }
        }
        last.map(|a| self.handle(Key::id(a.old()))).transpose()
    }
    pub fn api_object_is_modified(&self, h: Handle, render: bool, deform: bool) -> Result<bool> {
        let object = self.value(h)?;
        let data = object.follow("data");
        if data.is_some_and(|d| d.ptr("key") != 0) {
            return Ok(true);
        }
        if object.follow("parent").is_some_and(|p| {
            matches!(p.int("type"), 2 | 22 | 25) && object.int("partype") & 15 == 4
        }) {
            return Ok(true);
        }
        let mode = if render { 2 } else { 1 };
        let animated = self.api_object_has_modifier_animation(h)?;
        if deform
            && object.int("type") == 2
            && data
                .and_then(|d| d.follow("taperobj"))
                .is_some_and(|o| moves(o) || o.ptr("modifiers.first") != 0)
        {
            return Ok(true);
        }
        Ok(object.list("modifiers").any(|m| {
            if m.int("modifier.mode") & mode == 0 || !modifier_enabled(m) {
                return false;
            }
            if !deform || animated || def_modifier(m.ty()) {
                return true;
            }
            match m.ty() {
                "ArrayModifierData" => ["start_cap", "end_cap", "curve_ob", "offset_ob"]
                    .into_iter()
                    .any(|f| m.follow(f).is_some_and(moves)),
                "MirrorModifierData" => m
                    .follow("mirror_ob")
                    .is_some_and(|p| moves(p) || moves(object)),
                "ScrewModifierData" => m.follow("ob_axis").is_some_and(moves),
                "NodesModifierData" => true,
                _ => false,
            }
        }))
    }
    pub fn api_object_visibility(
        &mut self,
        h: Handle,
        view: Option<Handle>,
        name: &str,
        hide: Option<bool>,
    ) -> Result<bool> {
        if name != "hide" || hide.is_none() {
            return self.api_object_visibility_get(h, view, name);
        }
        self.value(h)?;
        let layer = view.unwrap_or(self.view_layer()?);
        let base = self.value(layer)?.list("object_bases")
            .find(|b| b.ptr("object") == h.old())
            .ok_or_else(|| ShimError::value("object is not in the view layer"))?;
        let hide = hide.unwrap();
        let flags = base.int("flag");
        let key = Key::data(layer.owner(), base.old());
        self.edit(|e| e.int(key, "flag", if hide { flags | 1 << 8 } else { flags & !(1 << 8) }))?;
        Ok(hide)
    }

    pub fn api_object_visibility_get(&self, h: Handle, view: Option<Handle>, name: &str) -> Result<bool> {
        let ob = self.value(h)?;
        let layer = match view { Some(layer) => layer, None => self.view_layer()? };
        let view = self.value(layer)?;
        let data = crate::dom::view_data(Some(&self.doc.cache), layer.key, view);
        let base = data.bases_for(h.old()).first().and_then(|&old| view.local_get(old));
        if name == "hide" {
            return Ok(base.is_some_and(|b| b.int("flag") & (1 << 8) != 0));
        }
        let mut visible = false;
        let mut present = false;
        let mut holdout = false;
        let mut indirect = false;
        let mut selectable = false;
        let mut todo: Vec<_> = view.list("layer_collections").map(|v| (v, 0, 0)).collect();
        let master = self.document().get(layer.owner()).map_or(0, |scene| scene.ptr("master_collection"));
        let mut seen = std::collections::HashSet::new();
        while let Some((node, inherited, col_flags)) = todo.pop() {
            if !seen.insert(node.old()) {
                continue;
            }
            let flags = node.int("flag") | inherited;
            if flags & 16 != 0 {
                continue;
            }
            let Some(c) = node.follow("collection") else {
                continue;
            };
            let col_flags = col_flags | c.int("flag");
            let key = if c.old() == master { Key::data(layer.owner(), master) } else { Key::id(c.old()) };
            if !self.doc.collection_data(key, c).object_links(h.old()).is_empty() {
                present = true;
                let show = flags & 128 == 0 && col_flags & 1 == 0;
                visible |= show;
                selectable |= show && col_flags & 2 == 0;
                holdout |= flags & 32 != 0;
                indirect |= flags & 64 != 0;
            }
            todo.extend(
                node.list("layer_collections")
                    .map(|n| (n, flags, col_flags)),
            );
        }
        if !present {
            return Ok(false);
        }
        let visibility = ob.int(if ob.field("visibility_flag").is_some() {
            "visibility_flag"
        } else {
            "restrictflag"
        });
        Ok(match name {
            "holdout" => holdout || visibility & (1 << 9) != 0,
            "indirect" => indirect,
            "selectable" => selectable && visibility & 3 == 0
                && base.is_some_and(|b| b.int("flag") & (1 << 8) == 0),
            _ => {
                visible && visibility & 1 == 0 && base.is_none_or(|b| b.int("flag") & (1 << 8) == 0)
            }
        })
    }
    pub fn api_object_convert_space(
        &self,
        h: Handle,
        pose: Option<Handle>,
        m: Mat4,
        from: &str,
        to: &str,
    ) -> Result<Mat4> {
        if from == to {
            return Ok(m);
        }
        if let Some(pose) = pose {
            return self.api_pose_convert_space(pose, h, m, from, to);
        }
        if !matches!(from, "WORLD" | "LOCAL") || !matches!(to, "WORLD" | "LOCAL") {
            return Err(ShimError::value(
                "object coordinates must be WORLD or LOCAL",
            ));
        }
        let object = self.value(h)?;
        let basis = if let Some(parent) = object.follow("parent") {
            self.api_object_world(parent.old()) * Mat4::from_cols_array(&object.floats("parentinv"))
        } else {
            let mode = object.int("rotmode");
            Mat4::from_quat(read_rot(object, mode, true) * read_rot(object, mode, false))
        };
        Ok(if from == "WORLD" {
            basis.inverse() * m
        } else {
            basis * m
        })
    }
    fn api_object_world(&self, old: u64) -> Mat4 {
        self.document()
            .get(old)
            .and_then(|v| self.object_entity_id(v.id_name()))
            .and_then(|id| self.snapshot().entity(id))
            .map(|ent| {
                let t = ent.transform;
                Mat4::from_cols_array(&[
                    t[0], t[4], t[8], 0., t[1], t[5], t[9], 0., t[2], t[6], t[10], 0., t[3], t[7],
                    t[11], 1.,
                ])
            })
            .or_else(|| {
                self.document()
                    .object_world(old)
                    .map(|m| Mat4::from_cols_array_2d(&m))
            })
            .unwrap_or(Mat4::IDENTITY)
    }
    pub fn api_camera_fit(&self, h: Handle, points: &[[f32; 3]]) -> Result<([f32; 3], f32)> {
        if points.len() < 2 {
            return Ok(([0.; 3], 1.));
        }
        let scene = self.value(self.active_scene()?)?;
        let object = self.value(h)?;
        let snapshot = self.snapshot();
        let camera = snapshot
            .camera(
                self.object_entity_id(object.id_name())
                    .ok_or_else(|| ShimError::missing("camera outside scene"))?,
            )
            .ok_or_else(|| ShimError::missing("evaluated camera"))?;
        let proj = self.camera_projection(
            h,
            [scene.int("r.xsch") as u32, scene.int("r.ysch") as u32],
            [scene.float("r.xasp"), scene.float("r.yasp")],
        )?;
        let matrix = self.api_object_world(h.old());
        let r = Mat3::from_cols(
            matrix.x_axis.truncate().normalize_or_zero(),
            matrix.y_axis.truncate().normalize_or_zero(),
            matrix.z_axis.truncate().normalize_or_zero(),
        );
        let rotate = r.inverse().transpose();
        let p = proj.transpose();
        let planes = [
            p.w_axis + p.x_axis,
            p.w_axis - p.x_axis,
            p.w_axis + p.y_axis,
            p.w_axis - p.y_axis,
        ];
        let mut normals = [Vec3::ZERO; 4];
        let mut d = [f32::MAX; 4];
        let mut z0 = f32::MAX;
        for (i, p) in planes.into_iter().enumerate() {
            let n = rotate * p.truncate();
            let len = n.length();
            normals[i] = n / len;
            for &pt in points {
                d[i] = d[i].min(normals[i].dot(Vec3::from_array(pt)) + p.w / len);
            }
        }
        if camera.projection == 2 {
            for &pt in points {
                z0 = z0.min(-r.z_axis.dot(Vec3::from_array(pt)));
            }
            let ratio = proj.y_axis.y / proj.x_axis.x;
            let horizontal = d[0] + d[1];
            let vertical = d[2] + d[3];
            let diff = if vertical < horizontal {
                vertical * ratio
            } else {
                horizontal / ratio
            };
            let co = r * Vec3::new(
                (d[0] - d[1]) * 0.5 + camera.shift_x * diff,
                (d[2] - d[3]) * 0.5 + camera.shift_y * diff,
                1. + camera.near - z0,
            );
            return Ok((co.to_array(), camera.ortho_scale - diff));
        }
        let line = |i: usize| {
            let (n, m) = (normals[i], normals[i + 1]);
            let dir = n.cross(m);
            (
                (m.cross(dir) * d[i] + dir.cross(n) * d[i + 1]) / dir.length_squared(),
                dir,
            )
        };
        let (a, u) = line(0);
        let (b, v) = line(2);
        let dv = b - a;
        let uu = u.dot(u);
        let vv = v.dot(v);
        let uv = u.dot(v);
        let den = uu * vv - uv * uv;
        if !den.is_finite() || den.abs() <= f32::MIN_POSITIVE {
            return Ok(([0.; 3], 1.));
        }
        let (du, ddv) = (dv.dot(u), dv.dot(v));
        let q1 = a + u * ((du * vv - ddv * uv) / den);
        let q2 = b + v * ((du * uv - ddv * uu) / den);
        let shift = (if camera.fit == 2 {
            camera.sensor_y_mm
        } else {
            camera.sensor_x_mm
        }) / camera.lens_mm;
        let gap = q2 - q1;
        let co = if gap.dot(-r.z_axis) > 0. {
            q1 + u.normalize() * (camera.shift_y * gap.length() * shift)
        } else {
            q2 + v.normalize() * (camera.shift_x * gap.length() * shift)
        };
        Ok((co.to_array(), 1.))
    }
    /// Per-vertex transform spaces used by edit tools that transform local
    /// attributes rather than positions. No mesh columns are read on undeformed cages.
    pub fn object_edit_deform_spaces(
        &self,h:Handle,object_space:glam::DMat3,warnings:&mut Vec<String>,
    )->Result<Option<Vec<glam::DMat3>>> {
        let object=self.value(h)?;
        let active=|m:Value<'_>|m.int("modifier.mode")&0x8000_0005==5&&modifier_enabled(m);
        let Some(last)=object.list("modifiers").enumerate()
            .filter(|(_,m)|active(*m)&&m.int("modifier.mode")&8!=0).map(|(i,_)|i).last()
        else{return Ok(None);};
        let modifiers=||object.list("modifiers").take(last+1).filter(|m|active(*m));
        let key=object.follow("data").and_then(|m|m.follow("key"));
        let key_index=object.int("shapenr").saturating_sub(1).max(0) as usize;
        let active_key=key.and_then(|key|key.list("block").nth(key_index));
        if active_key.is_none()&&!modifiers().any(|m|m.ty()=="ArmatureModifierData"){return Ok(None);}
        let mesh=self.document().mesh_for_edit(object.ptr("data"))?;
        let frame=self.frame() as f32+self.subframe();
        let file=self.document().clone_shared().with_evaluation(ba_blend::scene::InstanceMode::Viewport);
        let mut coords=mesh.positions.iter().copied().map(Vec3::from_array).collect::<Vec<_>>();
        let edited=active_key.filter(|b|b.int("totelem")==coords.len() as i64&&key.is_some_and(|k|b.old()!=k.ptr("refkey")));
        if let Some(raw)=edited.and_then(|b|b.data("data")) {
            let endian=file.header().endian;
            for (p,row) in coords.iter_mut().zip(raw.chunks_exact(12)) {
                *p=Vec3::from_array(std::array::from_fn(|i|f32::from_bits(endian.u32(row[4*i..4*i+4].try_into().unwrap()))));
            }
        }
        let scale=edited.map_or(1.,|b|b.float("curval"));
        let mut matrices=vec![Mat3::from_diagonal(Vec3::splat(scale));coords.len()];
        let mut prefix=true;
        let mut direct=active_key.is_some();
        let mut remaining=false;
        for modifier in modifiers() {
            if modifier.ty()=="ArmatureModifierData" {
                if prefix {
                    crazyspace_armature(&file,self.doc.path.parent().unwrap_or_else(|| Path::new(".")),modifier,self.api_object_world(h.old()),frame,&mesh,
                        &mut coords,&mut matrices,warnings)
                        .map_err(|error|ShimError::value(format!("edit cage armature: {error:#}")))?;
                    direct=true;
                } else {remaining=true;}
            } else {prefix=false;}
        }
        let mut spaces=matrices.iter().map(|m|object_space*m.as_dmat3()).collect::<Vec<_>>();
        if remaining && let Some(mapped)=self.object_edit_cage_positions(h,&mesh)? {
            let basis=|p:Vec3,n:Vec3,b:Vec3| {
                let u=p-n;
                let v=p-b;
                let z=u.cross(v);
                if z.length()<=f32::EPSILON {return Mat3::IDENTITY;}
                let z=z.normalize();
                let x=u.normalize();
                Mat3::from_cols(x,z.cross(x),z)
            };
            let mut seen=vec![false;coords.len()];
            for range in mesh.face_offsets.windows(2) {
                let face=&mesh.corner_verts[range[0] as usize..range[1] as usize];
                for (j,&i) in face.iter().enumerate() {
                    let i=i as usize;
                    if std::mem::replace(&mut seen[i],true) {continue;}
                    let n=face[(j+1)%face.len()] as usize;
                    let b=face[(j+face.len()-1)%face.len()] as usize;
                    let new=basis(mapped[i].into(),mapped[n].into(),mapped[b].into());
                    let rotate=(new*basis(coords[i],coords[n],coords[b]).transpose()).as_dmat3();
                    spaces[i]=if direct {matrices[i].as_dmat3()*rotate*object_space}
                        else {object_space*rotate};
                }
            }
        }
        Ok(Some(spaces))
    }

    pub fn api_object_crazyspace(
        &self,
        h: Handle,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<[[f32; 3]; 3]>> {
        if self.value(h)?.int("type")!=1 {return Err(ShimError::value("Crazyspace is only available for mesh objects"));}
        let mesh = self.mesh_read(h)?;
        Ok(self.object_crazyspace_cage(h,&mesh,false,warnings)?
            .map_or_else(||vec![Mat3::IDENTITY.to_cols_array_2d();mesh.positions.len()],|(_,matrices)|
                matrices.into_iter().map(|m|m.to_cols_array_2d()).collect()))
    }

    pub(in crate::dom) fn object_crazyspace_cage(
        &self,h:Handle,mesh:&ba_blend::mesh::Mesh,shapes:bool,warnings:&mut Vec<String>,
    )->Result<Option<(Vec<[f32;3]>,Vec<Mat3>)>> {
        let object=self.value(h)?;
        if object.int("type")!=1 {return Err(ShimError::value("Crazyspace is only available for mesh objects"));}
        let sculpt=object.int("mode")&2!=0;
        let active=||object.list("modifiers").filter(|m|m.int("modifier.mode")&1!=0 && modifier_enabled(*m));
        if sculpt && active().find(|m|m.ty()=="MultiresModifierData")
            .is_some_and(|m|m.int("sculptlvl")>0 && m.int("flags")&(1<<4)==0){
            return Ok(None);
        }
        let mods:Vec<_>=active().filter(|m|def_modifier(m.ty()) || m.ty()=="SubsurfModifierData" ||
            (!sculpt && m.ty()=="MultiresModifierData")).collect();
        if mods.is_empty(){return Ok(None);}
        let mut matrices=vec![Mat3::IDENTITY;mesh.positions.len()];
        let frame = self.frame() as f32 + self.subframe();
        let name = object.id_name();
        let file = self.document();
        let path = self.file_path();
        let dir = std::path::Path::new(&path)
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        let scene_view=file.clone_shared().with_evaluation(ba_blend::scene::InstanceMode::Viewport);
        let leading = mods
            .iter()
            .take_while(|m| matches!(m.ty(),"ArmatureModifierData"|"SubsurfModifierData"|"MultiresModifierData"))
            .count();
        let mut coords: Vec<_> = mesh
            .positions
            .iter()
            .copied()
            .map(Vec3::from_array)
            .collect();
        let object_world = self.api_object_world(h.old());
        let mut coarse=false;
        for modifier in &mods[..leading] {
            if modifier.ty()=="SubsurfModifierData" {
                if modifier.int("levels")>0 && modifier.int("subdivType")==0 {
                    coords=crate::blend_bridge::coarse_limit_coordinates(mesh,coords.into_iter(),modifier.int("flags")&16!=0)
                        .map_err(|e|ShimError::invalid(format!("sculpt subdivision cage: {e:#}")))?
                        .into_iter().map(Vec3::from_array).collect();
                    coarse=true;
                }
                continue;
            }
            if modifier.ty()=="MultiresModifierData" {
                let settings=ba_blend::multires::MultiresSettings::read(*modifier)
                    .ok_or_else(||ShimError::invalid("invalid crazyspace Multires settings"))?;
                let level=settings.active_level(false);
                if level>0 {
                    let mut source=mesh.clone();
                    source.positions=coords.iter().map(|p|p.to_array()).collect();
                    source.normals.clear();
                    let mut work=usize::MAX;
                    let stage=crate::blend_bridge::multires_geometry::Multires{
                        settings,grids:scene_view.multires_displacements(mesh)?,
                    };
                    let evaluated=stage.evaluate_level(&source,level,&mut work)
                        .map_err(|e|ShimError::invalid(format!("crazyspace Multires cage: {e:#}")))?;
                    coords=evaluated.positions.into_iter().take(coords.len()).map(Vec3::from_array).collect();
                    coarse=true;
                }
                continue;
            }
            crazyspace_armature(
                &scene_view,
                self.doc.path.parent().unwrap_or_else(|| Path::new(".")),
                *modifier,
                object_world,
                frame,
                mesh,
                &mut coords,
                &mut matrices,
                warnings,
            )
            .map_err(|e| {
                ShimError::unsupported(format!("Object '{name}': crazyspace armature: {e}"))
            })?;
        }
        if leading == mods.len() {
            return Ok(Some((coords.into_iter().map(|p|p.to_array()).collect(),matrices)));
        }
        let eval=if coarse {
            let mut cage=mesh.clone();
            cage.positions=coords.iter().map(|v|v.to_array()).collect();
            cage.normals.clear();
            for modifier in mods[leading..].iter().filter(|modifier|def_modifier(modifier.ty())){
                cage=crate::blend_bridge::apply_modifier_cage(&scene_view,h.old(),modifier.old(),&cage)
                    .map_err(|e|ShimError::unsupported(format!("Object '{name}': crazyspace modifier evaluation failed: {e:#}")))?;
            }
            cage
        }else{
        let picked: std::collections::HashSet<_> = mods.into_iter().filter(|m|def_modifier(m.ty())).map(|m| m.old()).collect();
        crate::blend_bridge::evaluate_polygon_mesh_filtered(
            &scene_view,
            dir,
            h.old(),
            warnings,
            shapes,
            |m| picked.contains(&m.old),
        )
        .map_err(|error| {
            ShimError::unsupported(format!(
                "Object '{name}': crazyspace modifier evaluation failed: {error:#}"
            ))
        })?
        };
        let source: Vec<_> = coords.into_iter().map(|v| v.to_array()).collect();
        if eval.positions.len() != source.len() {
            return Err(ShimError::unsupported(format!(
                "Object '{name}': crazyspace modifier changed vertex topology"
            )));
        }
        let frame = |points: &[[f32; 3]], i: usize, next: usize, prev: usize| {
            let p = Vec3::from_array(points[i]);
            let a = p - Vec3::from_array(points[next]);
            let b = p - Vec3::from_array(points[prev]);
            let z = a.cross(b);
            if z.length() <= f32::EPSILON {
                return Mat3::IDENTITY;
            }
            let z = z.normalize();
            let x = a.normalize_or_zero();
            Mat3::from_cols(x, z.cross(x), z)
        };
        let mut seen = vec![false; source.len()];
        for face in mesh.face_offsets.windows(2) {
            let f = &mesh.corner_verts[face[0] as usize..face[1] as usize];
            for (j, &i) in f.iter().enumerate() {
                let i = i as usize;
                if std::mem::replace(&mut seen[i], true) {
                    continue;
                }
                let (n, p) = (
                    f[(j + 1) % f.len()] as usize,
                    f[(j + f.len() - 1) % f.len()] as usize,
                );
                matrices[i] = frame(&eval.positions, i, n, p)
                    * frame(&source, i, n, p).transpose()
                    * matrices[i];
            }
        }
        Ok(Some((eval.positions.into_vec(),matrices)))
    }

    pub fn api_to_curve(&self, h: Handle) -> Result<Option<Handle>> {
        if !matches!(self.value(h)?.int("type"), 2 | 4) {
            return Ok(None);
        }
        self.ptr(h, "data")
    }

    pub fn api_curve_deformed_controls(
        &self,
        h: Handle,
        warnings: &mut Vec<String>,
    ) -> Result<Option<Vec<[f32; 3]>>> {
        let object = self.value(h)?;
        let Some(curve) = object.follow("data").filter(|_| object.int("type") == 2) else {
            return Ok(None);
        };
        let active = object
            .list("modifiers")
            .filter(|m| m.int("modifier.mode") & 1 != 0 && modifier_enabled(*m));
        let mut pre = Vec::new();
        let mut end = 0;
        for modifier in active {
            let ty = modifier.ty();
            if !def_modifier(ty) || ty == "SmoothModifierData" {
                break;
            }
            pre.push(modifier);
            if matches!(
                ty,
                "HookModifierData" | "SoftbodyModifierData" | "MeshDeformModifierData"
            ) || modifier.int("modifier.mode") & (1 << 6) != 0
            {
                end = pre.len();
            }
        }
        if curve.ptr("key") != 0 {
            warnings.push(format!(
                "Object '{}': Object.to_curve does not yet evaluate legacy curve shape keys",
                object.id_name()
            ));
        }
        if end == 0 {
            return Ok(None);
        }
        let mut controls = Vec::new();
        let mut remaining = 3_000_000usize;
        for spline in curve.list("nurb") {
            let count = usize::try_from(spline.int("pntsu"))
                .ok()
                .and_then(|u| u.checked_mul(spline.int("pntsv").max(1) as usize))
                .ok_or_else(|| ShimError::range("invalid spline control point count"))?;
            let bezier = spline.int("type") == 1;
            remaining = remaining
                .checked_sub(
                    count
                        .checked_mul(if bezier { 3 } else { 1 })
                        .ok_or_else(|| ShimError::range("spline control point count overflow"))?,
                )
                .ok_or_else(|| ShimError::range("too many spline control points"))?;
            let field = if bezier { "bezt" } else { "bp" };
            let before = controls.len();
            for p in spline.array(field).take(count) {
                if bezier {
                    controls.extend(
                        p.floats::<9>("vec")
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .copied()
                            .map(Vec3::from_array),
                    );
                } else {
                    controls.push(Vec3::from_array(p.floats("vec")));
                }
            }
            if controls.len() - before != count * if bezier { 3 } else { 1 } {
                return Err(ShimError::invalid(
                    "missing legacy curve control point data",
                ));
            }
        }
        let inverse = self.api_object_world(h.old()).inverse();
        for m in &pre[..end] {
            if m.ty() == "HookModifierData" {
                let result = self.api_apply_curve_hook(*m, inverse, &mut controls);
                if result.is_ok() {
                    continue;
                }
            }
            warnings.push(format!(
                "Object '{}': Object.to_curve cannot evaluate {} on control points",
                object.id_name(),
                m.string("modifier.name")
            ));
        }
        let is_2d = curve.int("flag") & 1 == 0;
        Ok(Some(
            controls
                .into_iter()
                .map(|mut p| {
                    if is_2d {
                        p.z = 0.;
                    }
                    p.to_array()
                })
                .collect(),
        ))
    }

    fn api_apply_curve_hook(
        &self,
        m: Value<'_>,
        inverse: Mat4,
        controls: &mut [Vec3],
    ) -> Result<()> {
        let target = m
            .follow("object")
            .ok_or_else(|| ShimError::missing("Hook object"))?;
        let mut target_world = self.api_object_world(target.old());
        let name = m.string("subtarget");
        if target.int("type") == 25 && !name.is_empty() {
            let file = self.document();
            let rig = ba_anim::rig::Rig::read(file, target.id_name(), &[]).map_err(invalid)?;
            if let Some(&index) = rig.pose().names().get(name) {
                let sample = crate::blend_bridge::rigs::evaluate_rig_with_path(
                    file,
                    self.doc.path.parent().unwrap_or_else(|| Path::new(".")),
                    &rig,
                    target.old(),
                    self.frame() as f32 + self.subframe(),
                )
                .map_err(invalid)?;
                target_world = sample.world * sample.bones[index];
            }
        }
        let force = m.float("force");
        if force == 0. || m.ptr("indexar") == 0 {
            return Ok(());
        }
        let falloff_type = m.int("falloff_type");
        let falloff = if falloff_type == 0 {
            0.
        } else {
            m.float("falloff")
        };
        if falloff != 0. && falloff_type == 1 {
            return Err(ShimError::unsupported("custom Hook falloff curve"));
        }
        let old = m.floats("parentinv");
        let parent_inv = Mat4::from_cols_array(&old);
        let matrix = inverse * target_world * parent_inv;
        if !matrix.is_finite() {
            return Err(ShimError::value("singular Hook transform"));
        }
        let uniform = (m.int("flag") & 1 != 0).then(|| Mat3::from_mat4(parent_inv));
        let center = Vec3::from_array(m.floats("cent"));
        let count = usize::try_from(m.int(if m.field("indexar_num").is_some() {
            "indexar_num"
        } else {
            "totindex"
        }))
        .map_err(|_| ShimError::value("invalid Hook point count"))?;
        let bytes = m
            .data("indexar")
            .ok_or_else(|| ShimError::missing("Hook point indices"))?;
        let indices = bytes
            .as_chunks::<4>()
            .0
            .get(..count)
            .ok_or_else(|| ShimError::invalid("short Hook point index data"))?;
        let endian = m.header().endian;
        for &chunk in indices {
            let i = endian.u32(chunk) as usize;
            let Some(co) = controls.get_mut(i) else {
                continue;
            };
            let fac = if falloff != 0. {
                let delta = *co - center;
                let squared = uniform.map_or(delta, |m| m * delta).length_squared();
                crate::blend_bridge::hook_falloff(
                    falloff_type,
                    falloff,
                    falloff * falloff,
                    force,
                    squared,
                )
            } else {
                force
            };
            if fac != 0. {
                *co = co.lerp(matrix.transform_point3(*co), fac);
            }
        }
        Ok(())
    }
}
/// Armature modifiers compute an exact local displaced frame; successive
/// modifiers sample each B-Bone at the coordinate produced by their predecessor.
fn crazyspace_armature(
    file: &ba_blend::Blend<'_>,
    dir: &Path,
    modifier: Value<'_>,
    object_world: Mat4,
    frame: f32,
    mesh: &ba_blend::mesh::Mesh,
    points: &mut [Vec3],
    matrices: &mut [Mat3],
    warnings: &mut Vec<String>,
) -> anyhow::Result<()> {
    let target = modifier
        .follow("object")
        .ok_or_else(|| anyhow::anyhow!("missing armature target"))?;
    let data = target
        .follow("data")
        .ok_or_else(|| anyhow::anyhow!("missing armature data"))?;
    let rig = ba_anim::rig::Rig::read(file, target.id_name(), &[])?;
    let sample = crate::blend_bridge::rigs::evaluate_rig_with_path(file, dir, &rig, target.old(), frame)?;
    let palette = rig.deformation_palette(&sample)?;
    warnings.extend(sample.warnings);
    let post = object_world.inverse() * sample.world;
    anyhow::ensure!(
        post.is_finite() && post.determinant().abs() > 1e-20,
        "singular armature transform"
    );
    let pre = post.inverse();
    let linear_out = Mat3::from_mat4(post);
    let linear_in = Mat3::from_mat4(pre);
    let arm = rig.pose().armature();
    let bones = arm
        .bones
        .iter()
        .map(|bone| {
            data.get(bone.old)
                .ok_or_else(|| anyhow::anyhow!("missing bone {}", bone.name))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let names = mesh
        .vertex_groups
        .iter()
        .map(|name| {
            rig.pose()
                .names()
                .get(name)
                .copied()
                .filter(|&i| arm.bones[i].flag & (1 << 12) == 0)
        })
        .collect::<Vec<_>>();
    let flags = modifier.int("deformflag");
    let mask = ba_anim::armature::modifier_mask(
        mesh,
        modifier.string("defgrp_name"),
        flags & (1 << 4) != 0,
    )?;
    for p in points.iter_mut() {
        *p = pre.transform_point3(*p);
    }
    let mut weights = Vec::with_capacity(points.len());
    for (i, &point) in points.iter().enumerate() {
        let factor = |j: usize| {
            super::rig::envelope_factor(
                bones[j],
                arm.bones[j].arm_head.into(),
                arm.bones[j].arm_tail.into(),
                point,
            )
        };
        let mut vertex = Vec::new();
        if flags & 1 != 0 {
            for &(group, weight) in mesh.weights.get(i).into_iter().flatten() {
                if let Some(j) = names.get(group as usize).copied().flatten() {
                    let w = if arm.bones[j].flag & (1 << 11) != 0 {
                        weight * factor(j)
                    } else {
                        weight
                    };
                    vertex.push((j as u32, w));
                }
            }
        }
        if vertex.is_empty() && flags & 2 != 0 {
            for (j, bone) in bones.iter().enumerate() {
                if arm.bones[j].flag & (1 << 12) != 0 {
                    continue;
                }
                let w = bone.float("weight") * factor(j);
                if w != 0. {
                    vertex.push((j as u32, w));
                }
            }
        }
        weights.push(vertex);
    }
    let mut weights = weights.into();
    rig.split_armature_weights(points, &mut weights);
    let dq = (flags & 4 != 0).then(|| {
        palette
            .iter()
            .zip(rig.palette_rest())
            .map(|(&deform, &rest)| decompose_dual(deform, rest))
            .collect::<Vec<_>>()
    });
    for (i, ((point, matrix), weights)) in points.iter_mut().zip(matrices).zip(&weights).enumerate()
    {
        let sum: f32 = weights.iter().map(|&(_, w)| w).sum();
        let mask = mask.as_ref().map_or(1., |m| m.influence(i));
        if sum > 1e-4 && mask != 0. {
            let (delta, m) = if let Some(dq) = &dq {
                let (position, m) = blend_dual(dq, &weights, *point, sum);
                ((position - *point) * mask, m)
            } else {
                let mut delta = Vec3::ZERO;
                let mut m = Mat3::ZERO;
                for &(bone, w) in weights {
                    let p = palette[bone as usize];
                    delta += (p.transform_point3(*point) - *point) * w;
                    m += Mat3::from_mat4(p) * w;
                }
                let scale = mask / sum;
                (delta * scale, m * scale)
            };
            *point += delta;
            *matrix = linear_out * m * linear_in * *matrix;
        }
        *point = post.transform_point3(*point);
    }
    Ok(())
}

fn decompose_dual(deform: Mat4, rest: Mat4) -> (Quat, Vec3, Mat4) {
    let m = Mat3::from_mat4(deform);
    let posed = deform * rest;
    let x = posed.x_axis.truncate();
    let y = posed.y_axis.truncate();
    let z = posed.z_axis.truncate();
    let scale_error = (Vec3::new(x.length(), y.length(), z.length()) - Vec3::ONE).length_squared();
    let gram = m.transpose() * m - Mat3::IDENTITY;
    if scale_error <= 1e-8
        && gram.to_cols_array().iter().all(|v| v.abs() <= 1e-4)
        && m.determinant() > 0.
    {
        return (
            Quat::from_mat3(&m).normalize(),
            deform.w_axis.truncate(),
            Mat4::IDENTITY,
        );
    }
    let y = y.normalize_or_zero();
    let z = x
        .cross(y)
        .try_normalize()
        .or_else(|| y.cross(z).try_normalize())
        .unwrap_or(Vec3::Z);
    let rotation = Mat3::from_cols(y.cross(z), y, z);
    let mut rigid = Mat4::from_mat3(rotation);
    rigid.w_axis = posed.w_axis;
    let rigid = rigid * rest.inverse();
    (
        Quat::from_mat4(&rigid).normalize(),
        rigid.w_axis.truncate(),
        rigid.inverse() * deform,
    )
}

fn blend_dual(
    palette: &[(Quat, Vec3, Mat4)],
    weights: &[(u32, f32)],
    point: Vec3,
    sum: f32,
) -> (Vec3, Mat3) {
    let zero = Quat::from_xyzw(0., 0., 0., 0.);
    let mut q = zero;
    let mut dual = zero;
    let mut scale = Mat3::ZERO;
    for &(i, w) in weights {
        let (r, t, s) = palette[i as usize];
        let t = t + r * (s.transform_point3(point) - point);
        let t = Quat::from_xyzw(t.x, t.y, t.z, 0.);
        let signed = if q.dot(r) < 0. { -w } else { w };
        q = q + r * signed;
        dual = dual + (t * r) * (0.5 * signed);
        scale += Mat3::from_mat4(s) * w;
    }
    let length = q.length();
    let r = q * (1. / length);
    let t = (dual * r.conjugate()) * (2. / length);
    (
        r * point + Vec3::new(t.x, t.y, t.z),
        Mat3::from_quat(r) * (scale * (1. / sum)),
    )
}

fn modifier_enabled(m: Value<'_>) -> bool {
    match m.ty() {
        "ArmatureModifierData"
        | "LatticeModifierData"
        | "CurveModifierData"
        | "MeshDeformModifierData"
        | "HookModifierData"
        | "SurfaceDeformModifierData"
        | "ShrinkwrapModifierData" => m.ptr("object") != 0 || m.ptr("target") != 0,
        "NodesModifierData" => m.ptr("node_group") != 0,
        "BooleanModifierData" => m.ptr("object") != 0 || m.ptr("collection") != 0,
        _ => true,
    }
}

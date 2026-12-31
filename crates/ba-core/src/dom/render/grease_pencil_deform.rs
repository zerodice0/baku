use super::*;
use ba_anim::rig::{Frame, Rig};
use ba_geonodes_gpu::{Armature, Engine, Mesh, Topology};
use std::path::Path;

pub(super) struct PoseCache<'a> {
    file: &'a Blend<'a>,
    dir: &'a Path,
    frame: f32,
    poses: HashMap<u64, Option<(Rig, Frame)>>,
}
impl<'a> PoseCache<'a> {
    pub(super) fn new(file: &'a Blend<'a>, dir: &'a Path, frame: f32) -> Self {
        Self {
            file,
            dir,
            frame,
            poses: HashMap::new(),
        }
    }

    fn get(&mut self, target: u64) -> Option<&(Rig, Frame)> {
        self.poses
            .entry(target)
            .or_insert_with(|| {
                let obj = self.file.get(target).filter(|v| v.int("type") == 25)?;
                let rig = Rig::read(self.file, obj.id_name(), &[]).ok()?;
                let pose =
                    crate::blend_bridge::rigs::evaluate_rig_with_path(self.file, self.dir, &rig, target, self.frame)
                        .ok()?;
                Some((rig, pose))
            })
            .as_ref()
    }

    pub(super) fn bone(&mut self, target: u64, name: &str) -> Option<Mat4> {
        if name.is_empty() {
            return None;
        }
        let (rig, pose) = self.get(target)?;
        pose.bones.get(*rig.pose().names().get(name)?).copied()
    }

    pub(super) fn deform(
        &mut self,
        strokes: &mut [Stroke],
        modifier: Value<'_>,
        point_groups: &[&str],
        model: Mat4,
        arm_world: Mat4,
        filter: impl Fn(&Stroke) -> bool,
        mask: impl Fn(&Point) -> f32,
    ) -> Option<()> {
        let file = self.file;
        let (rig, pose) = self.get(modifier.ptr("object"))?;
        let pre = arm_world.inverse() * model;
        let post = pre.inverse();
        if !pre.is_finite() || !post.is_finite() {
            return None;
        }
        let mut indices = Vec::new();
        let mut positions = Vec::new();
        let mut weights: Vec<Vec<(u32, f32)>> = Vec::new();
        for (i, s) in strokes.iter().enumerate() {
            if !filter(s) {
                continue;
            }
            indices.push(i);
            for p in &s.points {
                positions.push(p.xyz);
                weights.push(p.weights.iter().map(|&(i, w)| (i as u32, w)).collect());
            }
        }
        if positions.is_empty() {
            return Some(());
        }
        let flag = modifier.int("deformflag");
        let bones = &rig.pose().armature().bones;
        let mut names = point_groups
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        let use_envelopes = flag & 2 != 0;
        let mixed_envelopes = flag & 1 != 0 && bones.iter().any(|b| b.flag & 2048 != 0);
        if use_envelopes || mixed_envelopes {
            let groups = names
                .iter()
                .map(|g| rig.pose().names().get(g).copied())
                .collect::<Vec<_>>();
            let records = bones.iter().map(|b| file.get(b.old)).collect::<Vec<_>>();
            let first = names.len();
            if use_envelopes {
                names.extend(bones.iter().map(|b| b.name.clone()));
            }
            let envelope = |index: usize, point: Vec3| {
                let Some(raw) = records[index] else { return 0. };
                let bone = &bones[index];
                let from = Vec3::from_array(bone.arm_head);
                let tip = Vec3::from_array(bone.arm_tail);
                let axis = tip - from;
                let d = axis.length_squared();
                let t = if d > 0. {
                    ((point - from).dot(axis) / d).clamp(0., 1.)
                } else {
                    0.
                };
                let distance = point.distance_squared(from + axis * t);
                let radius =
                    raw.float("rad_head") + (raw.float("rad_tail") - raw.float("rad_head")) * t;
                let falloff = raw.float("dist");
                if distance < radius * radius {
                    1.
                } else if falloff <= 0. || distance >= (radius + falloff).powi(2) {
                    0.
                } else {
                    1. - ((distance.sqrt() - radius) / falloff).powi(2)
                }
            };
            for (w, &co) in weights.iter_mut().zip(&positions) {
                let x = pre.transform_point3(co);
                let mut bound = false;
                if flag & 1 != 0 {
                    w.retain_mut(|(i, w)| {
                        let Some(bone) = groups
                            .get(*i as usize)
                            .copied()
                            .flatten()
                            .filter(|&b| bones[b].flag & 4096 == 0)
                        else {
                            return false;
                        };
                        bound = true;
                        if bones[bone].flag & 2048 != 0 {
                            *w *= envelope(bone, x);
                        }
                        *w > 0.
                    });
                } else {
                    w.clear();
                }
                if !bound && use_envelopes {
                    for (i, _) in bones.iter().enumerate().filter(|(_, b)| b.flag & 4096 == 0) {
                        if let Some(raw) = records[i] {
                            let wgt = envelope(i, x) * raw.float("weight");
                            if wgt > 0. {
                                w.push(((first + i) as u32, wgt));
                            }
                        }
                    }
                }
            }
        }
        let weights = rig
            .bind_point_weights(pre, &names, &weights.into(), &positions)
            .ok()?;
        let engine = Engine::cpu();
        let mesh = Mesh::new(
            &engine,
            &positions,
            Topology {
                indices: Vec::new(),
                face_offsets: vec![0],
            },
            &[],
        )
        .ok()?;
        let arm = Armature {
            bones: pose.deform_palette.clone(),
            weights,
            dual_quaternion: modifier.int("deformflag") & 4 != 0,
        };
        let mut program = arm.prepare_deform(&engine, &mesh, &[]).ok()?;
        program.bind_rest(rig.palette_rest().iter().copied());
        let geometry = program
            .run_in_space(&engine, &pose.deform_palette, &[], pre, post)
            .ok()?;
        let points = geometry.positions.cpu().ok()?;
        if !points.iter().all(|p| p.is_finite()) {
            return None;
        }
        let mut src = points.iter();
        for i in indices {
            for p in &mut strokes[i].points {
                let co = src.next()?.truncate();
                p.xyz = p.xyz.lerp(co, mask(p));
            }
        }
        Some(())
    }
}

pub(super) fn lattice(
    strokes: &mut [Stroke],
    modifier: Value<'_>,
    model: Mat4,
    cage_world: Mat4,
    driver: impl Fn(u64) -> Option<Mat4>,
    poses: &mut PoseCache<'_>,
    filter: impl Fn(&Stroke) -> bool,
    weight: impl Fn(&Point) -> f32,
) -> Option<()> {
    let points: Vec<_> = strokes
        .iter()
        .filter(|s| filter(s))
        .flat_map(|s| s.points.iter().map(|p| p.xyz.to_array()))
        .collect();
    if points.is_empty() {
        return Some(());
    }
    let poses = std::cell::RefCell::new(poses);
    let resolve = |target, bone: &str| {
        let world = driver(target)?;
        if bone.is_empty() {
            Some(world)
        } else {
            poses.borrow_mut().bone(target, bone).map(|p| world * p)
        }
    };
    let pts =
        crate::blend_bridge::grease_pencil_lattice(modifier, model, cage_world, points, &resolve)?;
    let mut src = pts.into_iter();
    for s in strokes.iter_mut().filter(|s| filter(s)) {
        for p in &mut s.points {
            p.xyz = p.xyz.lerp(Vec3::from_array(src.next()?), weight(p));
        }
    }
    Some(())
}

// Blender's non-cryptographic Lookup3 mixer supplies deterministic visual noise.
pub(super) fn mix_seed(x: u32, y: u32) -> u32 {
    const INIT: u32 = 0xdeadbeef + 21;
    let mut a = INIT.wrapping_add(x);
    let mut b = INIT.wrapping_add(y);
    let mut c = INIT;
    c = (c ^ b).wrapping_sub(b.rotate_left(14));
    a = (a ^ c).wrapping_sub(c.rotate_left(11));
    b = (b ^ a).wrapping_sub(a.rotate_left(25));
    c = (c ^ b).wrapping_sub(b.rotate_left(16));
    a = (a ^ c).wrapping_sub(c.rotate_left(4));
    b = (b ^ a).wrapping_sub(a.rotate_left(14));
    (c ^ b).wrapping_sub(b.rotate_left(24))
}
pub(super) fn hash_name(s: &str) -> u32 {
    s.bytes()
        .fold(0u32, |h, c| h.wrapping_mul(37).wrapping_add(c as i8 as u32))
}

pub(super) fn noise(
    stroke: &mut Stroke,
    i: usize,
    m: Value<'_>,
    name: &str,
    frame: i32,
    key: i32,
    weight: impl Fn(&Point, usize, usize) -> f32,
) {
    let mut seed = (m.int("seed") as u32)
        .wrapping_add(hash_name(name))
        .wrapping_add(hash_name(m.string("modifier.name")))
        .wrapping_add(i as u32);
    if m.int("flag") & 1 != 0 {
        let step = m.int("step").clamp(1, i32::MAX as i64) as i32;
        seed = seed.wrapping_add(if m.int("noise_mode") == 1 {
            key as u32
        } else {
            (frame / step) as u32
        });
    }
    let offset = m.float("noise_offset");
    let scale = m.float("noise_scale").clamp(0., 1.);
    let xy = m.float("factor");
    let radius = m.float("factor_thickness");
    let opacity = m.float("factor_strength");
    let rotation = m.float("factor_uvs");
    let t = |p: usize, k: u32| {
        let q = p as f32 * scale + offset - offset.floor();
        let index = (offset.floor() as i32 as u32)
            .wrapping_add(q.floor() as u32)
            .wrapping_add(1);
        let sample = |i| mix_seed(mix_seed(seed.wrapping_add(k), i), 0) as f32 / u32::MAX as f32;
        let a = sample(index);
        a + (sample(index.wrapping_add(1)) - a) * q.fract()
    };
    let n = stroke.points.len();
    if xy > 0. {
        let normal = super::topology::plane_normal(&stroke.points);
        let dirs: Vec<_> = (0..stroke.points.len())
            .map(|i| {
                super::topology::tangent(&stroke.points, i, stroke.cyclic)
                    .cross(normal)
                    .normalize_or_zero()
            })
            .collect();
        for (i, (p, dir)) in stroke.points.iter_mut().zip(dirs).enumerate() {
            p.xyz += dir * (t(i, 2) * 2. - 1.) * xy * 0.1 * weight(p, i, n);
        }
    }
    for (i, p) in stroke.points.iter_mut().enumerate() {
        let w = weight(p, i, n);
        if radius > 0. {
            p.radius *= (1. + (t(i, 0) * 2. - 1.) * radius * w).max(0.);
        }
        if opacity > 0. {
            p.opacity *= (1. - t(i, 3) * opacity * w).max(0.);
        }
        if rotation > 0. {
            let half = std::f32::consts::FRAC_PI_2;
            p.rotation =
                (p.rotation + (t(i, 4) * 2. - 1.) * rotation * half * w).clamp(-half, half);
        }
    }
}

pub(super) fn hook(
    s: &mut Stroke,
    m: Value<'_>,
    object_world: Mat4,
    driver_world: Mat4,
    weight: impl Fn(&Point) -> f32,
) -> Option<()> {
    let bind = Mat4::from_cols_array(&m.floats("parentinv"));
    let xform = object_world.inverse() * driver_world * bind;
    if !xform.is_finite() {
        return None;
    }
    let uniform = m.int("flag") & 1 != 0;
    let center = Vec3::from_array(m.floats("cent"));
    let force = m.float("force");
    let kind = m.int("falloff_type");
    let r = m.float("falloff");
    let curve = if kind == 1 && r > 0. {
        Some(
            m.follow("influence.custom_curve")
                .and_then(super::influence::Curve::read)?,
        )
    } else {
        None
    };
    for p in &mut s.points {
        let delta = p.xyz - center;
        let dist = if uniform {
            bind.transform_vector3(delta).length()
        } else {
            delta.length()
        };
        // Blender 5.3's Grease Pencil Hook passes distance to the falloff
        // routine that consumes a squared distance. Match the stock evaluation.
        let a = if r == 0. || kind == 0 {
            1.
        } else if dist > r * r {
            0.
        } else if dist == 0. || kind == 6 {
            1.
        } else {
            let f = 1. - dist.sqrt() / r;
            match kind {
                1 => curve.as_ref().map_or(f, |c| c.at(f)),
                2 => f * f,
                3 => f * f * (3. - 2. * f),
                4 => f.sqrt(),
                7 => (2. * f - f * f).sqrt(),
                8 => 1. - dist / (r * r),
                _ => f,
            }
        };
        p.xyz = p
            .xyz
            .lerp(xform.transform_point3(p.xyz), force * a * weight(p));
    }
    Some(())
}

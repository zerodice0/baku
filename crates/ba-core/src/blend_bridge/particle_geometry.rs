//! A particle system emits a second surface, not an edit to the emitter's
//! polygon cage. Merge only after both surfaces are in triangle space.
//!
//! Legacy hair and emitter instances use the same SDNA settings as Blender.
//! Emitter states come from baked frames or the native particle solver.
use super::{Mesh, RenderMesh, geometry};
use anyhow::{Context, Result, ensure};
use ba_blend::{Blend, Value, hair::particle_birth::{self, Rng, psys_frand}, scene::Object};
use ba_scene_graph::{Entity, Id, MaterialGraph, Scene};
use glam::{Mat3, Mat4, Quat, Vec3, Vec4};
use std::collections::{HashMap, HashSet};

const PART_EMITTER: i64 = 0;
const PART_HAIR: i64 = 2;
const PART_DRAW_PATH: i64 = 6;
const PART_DRAW_OB: i64 = 7;
const PART_DRAW_GR: i64 = 8;
const PART_DRAW_GLOBAL_OB: i64 = 1 << 1;
const PART_DRAW_COUNT_GR: i64 = 1 << 6;
const PART_DRAW_ROTATE_OB: i64 = 1 << 7;
const PSYS_GLOBAL_HAIR: i64 = 1 << 1;
const PART_DRAW_RAND_GR: i64 = 1 << 10;
const PART_DRAW_WHOLE_GR: i64 = 1 << 14;
const PART_DRAW_NO_SCALE_OB: i64 = 1 << 16;
const PART_ROT_VEL: i64 = 2;
const PSYS_HAIR_DYNAMICS: i64 = 1 << 2;
const PSYS_DISABLED: i64 = 1 << 13;
const COLLECTION_HIDE_RENDER: i64 = 1 << 3;
const OB_DUPLI_FLAG_RENDER: u8 = 1 << 1;

// Renamed from `dup_ob` and `dup_group` in 2.80.
fn instance_object(part: Value<'_>) -> u64 {
    match part.field("instance_object") {
        Some(_) => part.ptr("instance_object"),
        None => part.ptr("dup_ob"),
    }
}

fn instance_collection(part: Value<'_>) -> Option<Value<'_>> {
    match part.field("instance_collection") {
        Some(_) => part.follow("instance_collection"),
        None => part.follow("dup_group"),
    }
}

fn prototype_ids(file: &Blend<'_>, part: Value<'_>) -> Result<Vec<u64>> {
    let mut ids = Vec::new();
    match part.int("ren_as") {
        PART_DRAW_OB => ids.push(instance_object(part)),
        PART_DRAW_GR => {
            ensure!(
                part.int("draw") & PART_DRAW_COUNT_GR == 0,
                "weighted particle groups"
            );
            collection_members(
                file,
                instance_collection(part).map_or(0, |v| v.old()),
                &mut ids,
                &mut HashSet::new(),
            )?;
        }
        _ => {}
    }
    Ok(ids)
}

pub(in crate::blend_bridge) fn bind(file: &Blend<'_>, objects: &mut [Object]) {
    for object in objects {
        let mut active = object
            .modifiers
            .iter()
            .filter(|m| m.show_render && m.kind != "COLLISION");
        let Some(m) = active.next() else {
            continue;
        };
        if m.kind != "PARTICLE_SYSTEM" || active.next().is_some() {
            continue;
        }
        let Some(part) = file
            .get(m.old)
            .and_then(|m| m.follow("psys"))
            .and_then(|s| s.follow("part"))
        else {
            continue;
        };
        let Ok(ids) = prototype_ids(file, part) else {
            continue;
        };
        if ids.is_empty() {
            continue;
        }
        let mut materials: HashSet<_> = object.material_slots.iter().map(|s| s.material).collect();
        if materials.is_empty() {
            materials.insert(0);
            object.material_slots.push(ba_blend::scene::MaterialSlot {
                index: 0,
                material: 0,
                name: String::new(),
                linked_to_object: true,
            });
        }
        for id in ids {
            let Some(source) = render_visible_object(file, id) else {
                continue;
            };
            for material in source
                .material_slots
                .iter()
                .map(|s| s.material)
                .chain(source.material_slots.is_empty().then_some(0))
            {
                if materials.insert(material) {
                    object.material_slots.push(ba_blend::scene::MaterialSlot {
                        index: object.material_slots.len(),
                        material,
                        name: String::new(),
                        linked_to_object: true,
                    });
                }
            }
        }
    }
}

pub(super) fn is_path_hair(file: &Blend<'_>, modifier_old: u64) -> bool {
    file.get(modifier_old)
        .and_then(|m| m.follow("psys"))
        .and_then(|s| s.follow("part"))
        .is_some_and(|p| p.int("type") == PART_HAIR && p.int("ren_as") == PART_DRAW_PATH)
}

pub(super) fn lower(
    modifier: Value<'_>,
    owner: &Object,
    source: &Mesh,
    slots: &[Id],
    remaining: &mut usize,
) -> Result<RenderMesh> {
    ensure!(source.colors.is_empty(), "particle emitter color domain");
    super::charge(
        remaining,
        source.corner_verts.len().max(source.positions.len()),
    )?;
    let system = modifier.follow("psys").context("missing particle system")?;
    let part = system.follow("part").context("missing particle settings")?;
    ensure!(
        modifier.ty() == "ParticleSystemModifierData"
            && system.ty() == "ParticleSystem"
            && part.ty() == "ParticleSettings",
        "invalid particle system"
    );
    let mut mesh = geometry::lower(source, slots.to_vec())?;
    // `BKE_object_visibility`: the emitter itself can be hidden in renders.
    if owner.duplicator_visibility_flag & OB_DUPLI_FLAG_RENDER == 0 {
        mesh.positions.clear();
        mesh.indices.clear();
        mesh.normals.clear();
        mesh.corner_normals = false;
        mesh.uv.clear();
        mesh.tri_material.clear();
        mesh.tri_flags.clear();
    }
    if part.int("type") == PART_HAIR && part.int("ren_as") == PART_DRAW_PATH {
        let hair = ba_blend::strands::particle_paths(modifier, source, remaining)
            .context("unsupported hair paths")?;
        let hair = geometry::lower_owned(hair, slots.to_vec())?;
        append(&mut mesh, &hair, Mat4::IDENTITY)?;
    } else {
        ensure!(
            matches!(part.int("type"), PART_HAIR | PART_EMITTER)
                && matches!(part.int("ren_as"), PART_DRAW_GR | PART_DRAW_OB),
            "unsupported particle render mode"
        );
        particle_instances(owner, system, part, source, &mut mesh, remaining)?;
    }
    Ok(mesh)
}

fn append(mesh: &mut RenderMesh, extra: &RenderMesh, matrix: Mat4) -> Result<()> {
    let start = u32::try_from(mesh.positions.len())?;
    let det = matrix.determinant();
    let normal = matrix.inverse().transpose();
    ensure!(
        normal.is_finite() && det.is_finite() && det != 0.,
        "invalid particle matrix"
    );
    if !mesh.corner_normals && extra.corner_normals {
        mesh.normals = mesh
            .indices
            .iter()
            .flat_map(|tri| tri.map(|i| mesh.normals[i as usize]))
            .collect();
        mesh.corner_normals = true;
    }
    for &p in &extra.positions {
        let q = matrix.transform_point3(p.into());
        ensure!(q.is_finite(), "invalid particle position");
        mesh.positions.push(q.to_array());
    }
    let transform = |p: [f32; 3]| {
        normal
            .transform_vector3(p.into())
            .normalize_or_zero()
            .to_array()
    };
    if !mesh.corner_normals {
        mesh.normals
            .extend(extra.normals.iter().copied().map(transform));
    }
    let uv = !mesh.uv.is_empty() || !extra.uv.is_empty();
    if uv {
        mesh.uv.resize(3 * mesh.indices.len(), [0.; 2]);
    }
    let order = if det < 0. { [0, 2, 1] } else { [0, 1, 2] };
    for (f, tri) in extra.indices.iter().enumerate() {
        mesh.indices.push(order.map(|i| tri[i] + start));
        for k in order {
            let l = f * 3 + k;
            if uv {
                mesh.uv.push(extra.uv.get(l).copied().unwrap_or_default());
            }
            if mesh.corner_normals {
                let i = if extra.corner_normals {
                    l
                } else {
                    tri[k] as usize
                };
                mesh.normals.push(transform(extra.normals[i]));
            }
        }
    }
    mesh.tri_flags.extend_from_slice(&extra.tri_flags);
    mesh.tri_material.extend_from_slice(&extra.tri_material);
    Ok(())
}
fn polygon_normal(positions: &[[f32; 3]], verts: &[i32]) -> Option<Vec3> {
    if verts.len() < 3 {
        return None;
    }
    let mut normal = Vec3::ZERO;
    let mut a = Vec3::from(positions[*verts.last()? as usize]);
    for &vertex in verts {
        let b = Vec3::from(positions[vertex as usize]);
        normal.x += (a.y - b.y) * (a.z + b.z);
        normal.y += (a.z - b.z) * (a.x + b.x);
        normal.z += (a.x - b.x) * (a.y + b.y);
        a = b;
    }
    normal.try_normalize()
}

fn particle_face(pa: Value<'_>, mesh: &Mesh, face: Option<usize>) -> Option<usize> {
    let face = match face {
        Some(face) => face as i64,
        None => match pa.int("num_dmcache") {
            -1 | -2 => pa.int("num"),
            i => i,
        },
    };
    usize::try_from(face)
        .ok()
        .filter(|&f| f < mesh.face_count())
}

/// Convert a stored HairKey path from face-local coordinates to a path in
/// the emitter's object space.
fn hair_points(pa: Value<'_>, mesh: &Mesh, face: Option<usize>) -> Option<Vec<[f32; 3]>> {
    let face = particle_face(pa, mesh, face)?;
    let verts = mesh.face_verts(face)?;
    if !matches!(verts.len(), 3 | 4) {
        return None;
    }
    let co = |i: usize| {
        verts
            .get(i)
            .and_then(|&v| mesh.positions.get(v as usize))
            .copied()
    };
    let a = Vec3::from(co(0)?);
    let b = Vec3::from(co(1)?);
    let c = Vec3::from(co(2)?);
    let y = (b - a).try_normalize()?;
    let z = y.cross(c - a).try_normalize()?;
    let x = y.cross(z);
    let weights = pa.floats::<4>("fuv");
    let mut origin = Vec3::ZERO;
    for (i, &w) in weights.iter().enumerate().take(verts.len()) {
        origin += Vec3::from(co(i)?) * w;
    }
    let count = usize::try_from(pa.int("totkey")).ok()?;
    if count < 2 {
        return None;
    }
    let mut path = Vec::with_capacity(count);
    for key in pa.array("hair").take(count) {
        if key.ty() != "HairKey" {
            return None;
        }
        let [u, v, w] = key.floats::<3>("co");
        let point = origin + x * u + y * v + z * w;
        if !point.is_finite() {
            return None;
        }
        path.push(point.to_array());
    }
    (path.len() == count).then_some(path)
}

fn render_visible_object(file: &Blend<'_>, old: u64) -> Option<Object> {
    let object = file.object(old)?;
    (!object.hide_render).then_some(object)
}

fn collection_members(
    file: &Blend<'_>,
    collection: u64,
    out: &mut Vec<u64>,
    seen: &mut HashSet<u64>,
) -> Result<()> {
    let mut pending = vec![collection];
    while let Some(collection) = pending.pop() {
        if collection == 0 || !seen.insert(collection) {
            continue;
        }
        let Some(coll) = file
            .get(collection)
            .filter(|v| matches!(v.ty(), "Collection" | "Group"))
        else {
            continue;
        };
        if coll.int("flag") & COLLECTION_HIDE_RENDER != 0 {
            continue;
        }
        for link in coll.list("gobject") {
            if !matches!(link.ty(), "CollectionObject" | "GroupObject") {
                continue;
            }
            let object = link.ptr("ob");
            if object != 0 && !seen.contains(&object) {
                seen.insert(object);
                out.push(object);
            }
        }
        let children: Vec<u64> = coll
            .list("children")
            .filter(|link| link.ty() == "CollectionChild")
            .map(|link| link.ptr("collection"))
            .filter(|&old| old != 0)
            .collect();
        pending.extend(children.into_iter().rev());
    }
    Ok(())
}

struct Prototype {
    mesh: RenderMesh,
    world: Mat4,
    translation: Vec3,
    track: i16,
    up: i16,
}

impl Prototype {
    fn new(
        file: &Blend<'_>,
        old: u64,
        owner: &Object,
        slots: &[Id],
        remaining: &mut usize,
    ) -> Option<Self> {
        let object = render_visible_object(file, old)?;
        if object
            .modifiers
            .iter()
            .any(|m| m.show_render && m.kind == "PARTICLE_SYSTEM")
        {
            return None;
        }
        let raw = file.get(object.data)?;
        let cost = raw
            .int("corners_num")
            .max(raw.int("totloop"))
            .max(raw.int("verts_num"))
            .max(raw.int("totvert"));
        super::charge(remaining, usize::try_from(cost).ok()?).ok()?;
        let mut base = file.mesh(object.data).ok()?;
        if !base.colors.is_empty() {
            return None;
        }
        // Keep duplicates and empty slots in the prototype's domain
        // through modifier evaluation. Only the final binding deduplicates.
        let ids = object
            .material_slots
            .iter()
            .map(|s| s.material)
            .chain(object.material_slots.is_empty().then_some(0));
        let remap = ids
            .map(|id| owner.material_slots.iter().position(|s| s.material == id))
            .collect::<Option<Vec<_>>>()?;
        let bindings = remap
            .iter()
            .map(|&i| slots.get(i).copied())
            .collect::<Option<Vec<_>>>()?;
        let mut mesh = super::lower(file, &mut base, &object, &bindings, None, remaining).ok()?;
        for m in &mut mesh.tri_material {
            *m = *remap.get(*m as usize)? as u32;
        }
        let world = Mat4::from_cols_array_2d(&file.object_world(old)?);
        if !world.is_finite() || world.determinant() == 0. {
            return None;
        }
        let raw = file.get(old)?;
        let track = if raw.field("trackflag").is_some() {
            raw.int("trackflag") as i16
        } else {
            1
        };
        let up = if raw.field("upflag").is_some() {
            raw.int("upflag") as i16
        } else {
            2
        };
        Some(Self {
            mesh,
            world,
            translation: world.w_axis.truncate(),
            track,
            up,
        })
    }
}

/// Blender's `vec_to_quat` used to align an instanced object to a particle.
pub(super) fn vec_to_quat(vec: Vec3, track: i16, upflag: i16) -> Quat {
    let eps = 1e-4f32;
    let mut q = Quat::IDENTITY;
    let len = vec.length();
    if len == 0. {
        return q;
    }
    let (mut tvec, mut axis) = if track > 2 {
        (vec, track - 3)
    } else {
        (-vec, track)
    };
    if !(0..=2).contains(&axis) {
        axis = 1;
    }
    let upflag = if (0..=2).contains(&upflag) { upflag } else { 2 };
    let mut nor;
    let mut co;
    if axis == 0 {
        nor = Vec3::new(0., -tvec.z, tvec.y);
        if tvec.y.abs() + tvec.z.abs() < eps {
            nor = Vec3::new(0., 1., 0.);
        }
        co = tvec.x;
    } else if axis == 1 {
        nor = Vec3::new(tvec.z, 0., -tvec.x);
        if tvec.x.abs() + tvec.z.abs() < eps {
            nor = Vec3::new(0., 0., 1.);
        }
        co = tvec.y;
    } else {
        nor = Vec3::new(-tvec.y, tvec.x, 0.);
        if tvec.x.abs() + tvec.y.abs() < eps {
            nor = Vec3::new(1., 0., 0.);
        }
        co = tvec.z;
    }
    co /= len;
    nor = nor.try_normalize().unwrap_or(Vec3::Z);
    q = Quat::from_axis_angle(nor, co.clamp(-1., 1.).acos());
    if axis != upflag {
        let mat = Mat3::from_quat(q);
        let fp = mat.col(2);
        let angle = match axis {
            0 => {
                if upflag == 1 {
                    0.5 * fp.z.atan2(fp.y)
                } else {
                    -0.5 * fp.y.atan2(fp.z)
                }
            }
            1 => {
                if upflag == 0 {
                    -0.5 * fp.z.atan2(fp.x)
                } else {
                    0.5 * fp.x.atan2(fp.z)
                }
            }
            _ => {
                if upflag == 0 {
                    0.5 * (-fp.y).atan2(-fp.x)
                } else {
                    -0.5 * (-fp.x).atan2(-fp.y)
                }
            }
        };
        let co = angle.cos();
        let si = angle.sin() / len;
        tvec *= si;
        let q2 = Quat::from_xyzw(tvec.x, tvec.y, tvec.z, co);
        q = q2 * q;
    }
    q
}

fn instance_basis_matrix(world: Mat4, track: i16, up: i16, draw: i64) -> Mat4 {
    let scale = Vec3::new(
        world.x_axis.truncate().length(),
        world.y_axis.truncate().length(),
        world.z_axis.truncate().length(),
    );
    let mut obmat = world;
    obmat.w_axis = Vec4::new(0., 0., 0., 1.);
    if draw & PART_DRAW_ROTATE_OB == 0 {
        let mut basis = Mat4::from_quat(vec_to_quat(Vec3::new(-1., 0., 0.), track, up));
        if draw & PART_DRAW_NO_SCALE_OB == 0 {
            basis *= Mat4::from_scale(scale);
        }
        obmat = basis;
    } else if draw & PART_DRAW_NO_SCALE_OB != 0 {
        let inv = Vec3::new(
            1. / scale.x.max(f32::EPSILON),
            1. / scale.y.max(f32::EPSILON),
            1. / scale.z.max(f32::EPSILON),
        );
        obmat *= Mat4::from_scale(inv);
    }
    obmat
}

fn place_instance(
    pamat: Mat4,
    proto: &Prototype,
    draw: i64,
    size: f32,
    path_scale: f32,
    collection_offset: Option<[f32; 3]>,
) -> Mat4 {
    place_instance_matrix(
        pamat,
        proto.world,
        proto.translation,
        proto.track,
        proto.up,
        draw,
        size,
        path_scale,
        collection_offset,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn place_instance_matrix(
    pamat: Mat4,
    world: Mat4,
    translation: Vec3,
    track: i16,
    up: i16,
    draw: i64,
    size: f32,
    path_scale: f32,
    collection_offset: Option<[f32; 3]>,
) -> Mat4 {
    let factor = size * path_scale;
    let mut matrix = if draw & PART_DRAW_WHOLE_GR != 0 && collection_offset.is_some() {
        let offset = collection_offset.unwrap_or([0.; 3]);
        let mut member = world;
        member.w_axis.x -= offset[0];
        member.w_axis.y -= offset[1];
        member.w_axis.z -= offset[2];
        member.x_axis *= factor;
        member.y_axis *= factor;
        member.z_axis *= factor;
        member.w_axis.x *= factor;
        member.w_axis.y *= factor;
        member.w_axis.z *= factor;
        pamat * member
    } else {
        let mut tmat = pamat * instance_basis_matrix(world, track, up, draw);
        tmat.x_axis *= factor;
        tmat.y_axis *= factor;
        tmat.z_axis *= factor;
        tmat.w_axis.w = 1.;
        if draw & PART_DRAW_GLOBAL_OB != 0 {
            tmat.w_axis.x += translation.x;
            tmat.w_axis.y += translation.y;
            tmat.w_axis.z += translation.z;
        }
        tmat
    };
    matrix.w_axis.w = 1.;
    matrix
}

fn normalize_state_quat(rot: [f32; 4]) -> Option<Quat> {
    let q = Quat::from_xyzw(rot[1], rot[2], rot[3], rot[0]);
    if !q.is_finite() || q.length_squared() <= f32::EPSILON * f32::EPSILON {
        return None;
    }
    Some(q.normalize())
}

fn face_normal(mesh: &Mesh, face: usize, fuv: &[f32]) -> Option<Vec3> {
    let verts = mesh.face_verts(face)?;
    if !mesh.sharp_face.get(face).copied().unwrap_or(false)
        && matches!(verts.len(), 3 | 4)
        && mesh.normals.len() == mesh.positions.len()
    {
        let mut normal = Vec3::ZERO;
        for (i, &vertex) in verts.iter().enumerate() {
            normal += Vec3::from(mesh.normals[vertex as usize]) * fuv.get(i).copied().unwrap_or(0.);
        }
        if let Some(normal) = normal.try_normalize() {
            return Some(normal);
        }
    }
    polygon_normal(&mesh.positions, verts)
}

fn interp_quat(a: Quat, b: Quat, t: f32) -> Quat {
    let mut cosom = a.dot(b);
    let a = if cosom < 0. {
        cosom = -cosom;
        -a
    } else {
        a
    };
    let (w0, w1) = if cosom.abs() < 1.0 - 1e-4 {
        let omega = cosom.clamp(-1., 1.).acos();
        let sinom = omega.sin();
        (((1. - t) * omega).sin() / sinom, (t * omega).sin() / sinom)
    } else {
        (1. - t, t)
    };
    Quat::from_xyzw(
        w0 * a.x + w1 * b.x,
        w0 * a.y + w1 * b.y,
        w0 * a.z + w1 * b.z,
        w0 * a.w + w1 * b.w,
    )
}

fn hair_birth_rotation(
    mesh: &Mesh,
    face: usize,
    fuv: &[f32],
    part: Value<'_>,
    emitter: &Mat4,
    particle_index: usize,
    system_seed: i64,
) -> Option<Quat> {
    let local_normal = face_normal(mesh, face, fuv)?;
    let normal = emitter.transform_vector3(local_normal).try_normalize()?;
    let (_, object_rot, _) = emitter.to_scale_rotation_translation();
    let rotmode = part.int("rotmode");
    let randrotfac = part.float("randrotfac");
    let random_rotation = if randrotfac != 0. {
        let mut r = [0f32; 4];
        for (i, slot) in r.iter_mut().enumerate() {
            *slot = 2. * (psys_frand(system_seed, particle_index as u32 + 16 + i as u32) - 0.5);
        }
        let q = Quat::from_xyzw(r[1], r[2], r[3], r[0]).normalize();
        Some(q * object_rot)
    } else {
        None
    };
    let mut rot = match rotmode {
        1 | 9 | 6 | 7 | 8 => {
            let local_normal = if rotmode == 1 || rotmode == 9 {
                -normal
            } else {
                match rotmode {
                    6 => emitter.x_axis.truncate(),
                    7 => emitter.y_axis.truncate(),
                    _ => emitter.z_axis.truncate(),
                }
            };
            let local = object_rot.inverse() * local_normal;
            let q2 = vec_to_quat(local.try_normalize()?, 0, 2);
            let mut rot = q2;
            if let Some(random) = random_rotation {
                let random = random * object_rot.inverse();
                rot = interp_quat(q2, random, randrotfac).normalize();
            }
            object_rot * rot
        }
        3..=5 => {
            let axis = match rotmode {
                3 => Vec3::X,
                4 => Vec3::Y,
                _ => Vec3::Z,
            };
            let q2 = vec_to_quat(-axis, 0, 2);
            if let Some(random) = random_rotation {
                interp_quat(q2, random, randrotfac).normalize()
            } else {
                q2
            }
        }
        2 => return None,
        _ => Quat::IDENTITY,
    };
    let phase = part.float("phasefac")
        + part.float("randphasefac") * psys_frand(system_seed, particle_index as u32 + 20);
    let q_phase = Quat::from_axis_angle(Vec3::X, phase * std::f32::consts::PI);
    rot *= q_phase;
    Some(rot.normalize())
}

fn hair_particle_world(
    pa: Value<'_>,
    source: &Mesh,
    part: Value<'_>,
    emitter: &Mat4,
    face: Option<usize>,
    particle_index: usize,
    system_seed: i64,
) -> Option<(Mat4, f32)> {
    let path = hair_points(pa, source, face)?;
    let mut world_path = Vec::with_capacity(path.len());
    for &p in &path {
        world_path.push(emitter.transform_point3(Vec3::from(p)));
    }
    let root = *world_path.first()?;
    let tip = *world_path.last()?;
    let delta = tip - root;
    let length = delta.length();
    if !length.is_finite() || length <= f32::EPSILON {
        return None;
    }
    let vec = delta / length;
    let rotmode = part.int("rotmode");
    let mut pamat = if rotmode == PART_ROT_VEL {
        let face = particle_face(pa, source, face)?;
        let verts = source.face_verts(face)?;
        let fuv = pa.floats::<4>("fuv");
        let local_normal =
            face_normal(source, face, &fuv).or_else(|| polygon_normal(&source.positions, verts))?;
        let mut nor = emitter.transform_vector3(local_normal).try_normalize()?;
        if nor.dot(vec).abs() > 0.999_999 {
            nor = if Vec3::X.dot(vec).abs() > 0.999_999 {
                Vec3::new(0., 1., 0.)
            } else {
                Vec3::new(1., 0., 0.)
            };
        }
        let mut side = nor.cross(vec).try_normalize()?;
        let mut phasefac = part.float("phasefac");
        if part.float("randphasefac") != 0. {
            phasefac +=
                part.float("randphasefac") * psys_frand(system_seed, particle_index as u32 + 20);
        }
        if phasefac != 0. {
            let phase = phasefac * std::f32::consts::PI;
            side = Quat::from_axis_angle(vec, phase) * side;
        }
        let nor = vec.cross(side).try_normalize()?;
        let mut m = Mat4::from_cols(
            Vec4::new(vec.x, vec.y, vec.z, 0.),
            Vec4::new(side.x, side.y, side.z, 0.),
            Vec4::new(nor.x, nor.y, nor.z, 0.),
            Vec4::new(root.x, root.y, root.z, 1.),
        );
        m.w_axis.w = 1.;
        m
    } else {
        let face = particle_face(pa, source, face)?;
        let fuv = pa.floats::<4>("fuv");
        let q = hair_birth_rotation(
            source,
            face,
            &fuv,
            part,
            emitter,
            particle_index,
            system_seed,
        )?;
        let mut m = Mat4::from_quat(q);
        m.w_axis = Vec4::new(root.x, root.y, root.z, 1.);
        m
    };
    pamat.w_axis.w = 1.;
    Some((pamat, length))
}

fn visible_state(alive: i64, settings: i64) -> bool {
    match alive {
        3 | 4 => true,
        2 => settings & (1 << 5) != 0,
        1 => settings & (1 << 6) != 0,
        _ => false,
    }
}

fn particle_instances(
    owner: &Object,
    system: Value<'_>,
    part: Value<'_>,
    source: &Mesh,
    mesh: &mut RenderMesh,
    remaining: &mut usize,
) -> Result<()> {
    let file = system.file();
    let draw = part.int("draw");
    let kind = part.int("type");
    let count = usize::try_from(system.int("totpart"))?;
    ensure!(
        system.int("flag") & (PSYS_DISABLED | PSYS_HAIR_DYNAMICS) == 0
            && system.int("totchild") == 0
            && part.int("childtype") == 0,
        "unsupported particle system"
    );
    if kind == PART_HAIR {
        ensure!(
            part.int("from") == 1
                && system.int("flag") & PSYS_GLOBAL_HAIR == 0
                && source
                    .face_offsets
                    .windows(2)
                    .all(|w| matches!(w[1] - w[0], 3 | 4)),
            "hair instances require local triangle or quad face emission"
        );
    }
    super::charge(remaining, count)?;
    let emitter = Mat4::from_cols_array_2d(&owner.matrix_world);
    let inverse = emitter.inverse();
    ensure!(
        inverse.is_finite() && file.object_world(owner.old).is_some(),
        "unsupported animated particle emitter"
    );
    let collection_offset = instance_collection(part).map(|v| {
        v.floats::<3>(if v.field("instance_offset").is_some() {
            "instance_offset"
        } else {
            "dupli_ofs"
        })
    });
    let mut prototypes = Vec::new();
    for old in prototype_ids(file, part)? {
        if render_visible_object(file, old).is_none() {
            continue;
        }
        prototypes.push(
            Prototype::new(file, old, owner, &mesh.slots, remaining)
                .context("unsupported particle prototype")?,
        );
    }
    ensure!(!prototypes.is_empty(), "missing particle prototypes");
    // Blender BLI_rng_new_srandom: two warm-up draws, then the seeded stream.
    let reseed = |v: u32| {
        ((v.wrapping_add(u32::from(super::noise_geometry::HASH[(v & 255) as usize])) as u64) << 16)
            | 0x330e
    };
    let draw_int = |r: &mut u64| {
        *r = r.wrapping_mul(0x5deece66d).wrapping_add(11) & 0xffff_ffff_ffff;
        (*r >> 17) as u32
    };
    let mut random = reseed(31415926u32.wrapping_add(system.int("seed") as u32));
    for _ in 0..2 {
        random = reseed(draw_int(&mut random));
    }
    let mut records = system.array("particles");
    for particle_index in 0..count {
        let pa = records
            .next()
            .filter(|v| v.ty() == "ParticleData")
            .context("invalid particle records")?;
        // PARS_NO_DISP is a viewport-only thinning mask. Render
        // omission is PARS_UNEXIST plus the saved lifecycle policy.
        if pa.int("flag") & 1 != 0
            || (kind == PART_EMITTER && !visible_state(pa.int("alive"), part.int("flag")))
        {
            continue;
        }
        let size = pa.float("size");
        if !size.is_finite() || size <= 0. {
            continue;
        }
        let (pamat, path_scale) = if kind == PART_HAIR {
            super::charge(remaining, usize::try_from(pa.int("totkey"))?)?;
            hair_particle_world(
                pa,
                source,
                part,
                &emitter,
                None,
                particle_index,
                system.int("seed"),
            )
            .context("missing particle hair transform")?
        } else {
            let co = pa.floats::<3>("state.co");
            let rot = pa.floats::<4>("state.rot");
            if !co.iter().all(|v| v.is_finite()) {
                continue;
            }
            let Some(q) = normalize_state_quat(rot) else {
                continue;
            };
            let mut m = Mat4::from_quat(q);
            m.w_axis = Vec4::new(co[0], co[1], co[2], 1.);
            (m, 1.0)
        };
        let whole = draw & PART_DRAW_WHOLE_GR != 0;
        if whole && collection_offset.is_some() {
            for proto in &prototypes {
                let world = place_instance(pamat, proto, draw, size, path_scale, collection_offset);
                let local = inverse * world;
                super::charge(
                    remaining,
                    proto
                        .mesh
                        .positions
                        .len()
                        .max(3 * proto.mesh.indices.len())
                        .max(1),
                )?;
                append(mesh, &proto.mesh, local)?;
            }
        } else {
            let count = prototypes.len();
            let pick = if draw & PART_DRAW_RAND_GR != 0 {
                draw_int(&mut random) as usize % count
            } else {
                particle_index % count
            };
            let proto = &prototypes[pick];
            let world = place_instance(pamat, proto, draw, size, path_scale, collection_offset);
            let local = inverse * world;
            super::charge(
                remaining,
                proto
                    .mesh
                    .positions
                    .len()
                    .max(3 * proto.mesh.indices.len())
                    .max(1),
            )?;
            append(mesh, &proto.mesh, local)?;
        }
    }
    Ok(())
}

const PSYS_DELETE: i64 = 1 << 8;

/// Child count percentage in render mode. Old files store the values as
/// child_nbr / ren_child_nbr (dna_rename_defs.h).
fn render_child_percent(part: Value<'_>) -> i64 {
    if part.field("ren_child_nbr").is_some() {
        part.int("ren_child_nbr")
    } else {
        part.int("child_render_percent")
    }
}

fn collection_order(file: &Blend<'_>, collection: u64, hide_flag: i64) -> Vec<(u64, bool)> {
    fn visit(
        file: &Blend<'_>,
        collection: u64,
        hidden: bool,
        hide_flag: i64,
        order: &mut Vec<(u64, bool)>,
        index: &mut HashMap<u64, usize>,
        path: &mut HashSet<u64>,
    ) {
        let Some(coll) = file
            .get(collection)
            .filter(|v| matches!(v.ty(), "Collection" | "Group"))
        else {
            return;
        };
        if !path.insert(collection) {
            return;
        }
        let hidden = hidden || coll.int("flag") & hide_flag != 0;
        for link in coll.list("gobject") {
            if !matches!(link.ty(), "CollectionObject" | "GroupObject") {
                continue;
            }
            let old = link.ptr("ob");
            if old == 0 {
                continue;
            }
            if let Some(&slot) = index.get(&old) {
                order[slot].1 |= !hidden;
            } else {
                index.insert(old, order.len());
                order.push((old, !hidden));
            }
        }
        let children: Vec<u64> = coll
            .list("children")
            .filter(|link| link.ty() == "CollectionChild")
            .map(|link| link.ptr("collection"))
            .filter(|&old| old != 0)
            .collect();
        for child in children {
            visit(file, child, hidden, hide_flag, order, index, path);
        }
        path.remove(&collection);
    }
    let mut order = Vec::new();
    let mut index = HashMap::new();
    let mut path = HashSet::new();
    visit(file, collection, false, hide_flag, &mut order, &mut index, &mut path);
    order
}

/// Original object IDs of emitted viewport duplis, without loading prototype
/// meshes or allocating an entity and transform for each particle.
pub(crate) fn viewport_particle_sources(file:&Blend<'_>,dir:&std::path::Path,object:u64,frame:f32) -> Result<Vec<u64>> {
    let owner=file.object(object).context("missing particle emitter")?;
    let mut result=Vec::new();
    let mut seen=HashSet::new();
    viewport_particle_visit(file,dir,&owner,frame,false,|id,_| {
        if seen.insert(id) {result.push(id);}
    })?;
    Ok(result)
}

pub(crate) fn viewport_particle_placements(
    file: &Blend<'_>, dir: &std::path::Path, object: u64, frame: f32,
) -> Result<Vec<(u64, [f32; 16], [i32; 8])>> {
    let owner=file.object(object).context("missing particle emitter")?;
    let mut result=Vec::new();
    viewport_particle_visit(file,dir,&owner,frame,true,|id,instance| {
        if let Some((system, particle, world))=instance {
            let mut path=[i32::MAX;8];
            path[0]=particle as i32;
            path[1]=system as i32;
            result.push((id,world.to_cols_array(),path));
        }
    })?;
    Ok(result)
}

fn viewport_particle_visit(
    file: &Blend<'_>, dir: &std::path::Path, owner: &Object, frame: f32, transforms: bool,
    mut visit: impl FnMut(u64, Option<(usize, usize, Mat4)>),
) -> Result<()> {
    let object=owner.old;
    let mut remaining=4_000_000;
    for (system_index,modifier) in owner.modifiers.iter().enumerate() {
        if modifier.kind!="PARTICLE_SYSTEM" || !modifier.show_viewport {continue;}
        let Some(system)=file.get(modifier.old).and_then(|m|m.follow("psys")) else{continue;};
        if system.int("flag") & (PSYS_DISABLED|PSYS_DELETE)!=0 {continue;}
        let Some(part)=system.follow("part") else{continue;};
        let mode=part.int("ren_as");
        if part.int("draw_as")!=10 || !matches!(mode,PART_DRAW_OB|PART_DRAW_GR) {continue;}
        let draw=part.int("draw");
        let whole=mode==PART_DRAW_GR && draw & PART_DRAW_WHOLE_GR!=0;
        let mut members=Vec::new();
        if mode==PART_DRAW_OB {
            let old=instance_object(part);
            if old==0 || old==object {continue;}
            members.push((old,1usize));
        }else{
            let Some(collection)=instance_collection(part) else{continue;};
            let order=collection_order(file,collection.old(),1);
            if order.iter().any(|&(id,_)|id==object) {continue;}
            let visible=|&(id,shown):&(u64,bool)|shown && file.get(id).is_some_and(|o|o.int("visibility_flag")&1==0);
            let mut weights=part.list("instance_weights").peekable();
            if !whole && draw & PART_DRAW_COUNT_GR!=0 && weights.peek().is_some() {
                let ids:HashSet<_>=order.iter().filter(|row|visible(row)).map(|&(id,_)|id).collect();
                for w in weights {
                    let id=match w.ptr("ob") {
                        0=>order.get(w.int("index") as usize).map_or(0,|row|row.0),
                        id=>id,
                    };
                    if ids.contains(&id) && w.int("count")>0 {
                        members.push((id,w.int("count") as usize));
                    }
                }
            }else{
                members.extend(order.iter().filter(|row|visible(row)).map(|&(id,_)|(id,1)));
            }
        }
        let count=members.iter().map(|(_,n)|*n).sum::<usize>();
        if count==0 {continue;}
        if part.int("totpart")<=0 && system.int("totpart")<=0 {continue;}
        let kind=part.int("type");
        if !matches!(kind,PART_EMITTER|PART_HAIR){continue;}
        let child_count=if part.int("childtype")==0 {0}else{part.int("child_percent").max(0) as usize};
        let mut warnings=Vec::new();
        let flags=part.int("flag");
        let display=if system.follow("pointcache").is_some_and(|c|c.int("flag")&(1<<3)!=0) {
            1.
        } else {part.int("disp") as f32/100.};
        let seed=system.int("seed");
        let mut rng=Rng::from_random(31415926u32.wrapping_add(seed as u32));
        let mut prototypes=HashMap::new();
        let offset=instance_collection(part).map(|v|v.floats::<3>(
            if v.field("instance_offset").is_some() {"instance_offset"}else{"dupli_ofs"}));
        let mut emit=|i:usize,alive:bool,placement:Option<(Mat4,f32,f32)>| -> Result<()> {
            let mut member=|id| -> Result<()> {
                if transforms {
                    let Some((state,size,length))=placement else {return Ok(());};
                    let proto=prototypes.entry(id).or_insert_with(|| {
                        let raw=file.get(id)?;
                        let world=Mat4::from_cols_array_2d(&file.object_world(id)?);
                        Some((world,raw.int("trackflag") as i16,raw.int("upflag") as i16))
                    });
                    let Some((world,track,up))=*proto else {return Ok(());};
                    let world=place_instance_matrix(state,world,world.w_axis.truncate(),track,up,
                        draw,size,length,offset);
                    if world.is_finite() {
                        super::charge(&mut remaining,1)?;
                        visit(id,Some((system_index,i,world)));
                    }
                }else{
                    visit(id,None);
                }
                Ok(())
            };
            if whole && alive {
                for &(id,_) in &members {member(id)?;}
            }else if !whole {
                // Blender picks the prototype before checking the particle's lifetime.
                let mut slot=member_pick(draw,i,count,&mut rng);
                if !alive {return Ok(());}
                for &(id,weight) in &members {
                    if slot<weight {
                        member(id)?;
                        break;
                    }
                    slot-=weight;
                }
            }
            Ok(())
        };
        if kind==PART_HAIR {
            let source=file.mesh(owner.data)?;
            let empty_objs=[];
            let empty_skins=HashMap::new();let empty_worlds=HashMap::new();let empty_poses=HashMap::new();
            let nodes=super::NodesContext::new(&empty_objs,&empty_skins,&empty_worlds,&empty_poses);
            let (emit_mesh,deformed_only)=super::hair_emitter_pair(file,&source,owner,modifier.old,
                part.int("use_modifier_stack")!=0,&mut 4_000_000,&nodes)?;
            let emitter=Mat4::from_cols_array_2d(&owner.matrix_world);
            let rotation=[emitter.x_axis,emitter.y_axis,emitter.z_axis].map(|v|v.truncate().to_array());
            let mapping=super::particles::influences::Influences::new(part,&emit_mesh,Some(dir),&mut warnings);
            let sampler=|face,corners,weights:&[f32;4],length|mapping.hair(&emit_mesh,emitter,face,corners,weights,length);
            let sampler:Option<ba_blend::hair::HairTexSampler<'_>>=mapping.has_hair().then_some(&sampler);
            let positions=super::particles::hair_dynamics::playback(file,dir,owner,system,part,&source,frame,&mut warnings)?;
            let modifier=file.get(modifier.old).context("missing viewport hair modifier")?;
            let Some(strands)=ba_blend::hair::viewport_particle_dupli_strands(modifier,&emit_mesh,&source,
                deformed_only,&rotation,sampler,(system.int("flag")&(PSYS_HAIR_DYNAMICS|2)!=0).then(||ba_blend::hair::HairFrame {
                    frame,world_to_local:emitter.inverse().to_cols_array_2d(),positions:positions.as_deref(),
                })) else{continue;};
            let parents=system.int("totpart").max(0) as usize;
            for (curve,p) in strands.dupli.iter().enumerate() {
                let i=p.particle_index;
                if i<parents && psys_frand(seed,i as u32)>display{continue;}
                if !p.size.is_finite(){continue;}
                let a=strands.offsets[curve] as usize;let b=strands.offsets[curve+1] as usize;
                if b<=a+1 || strands.positions[a]==strands.positions[b-1]{continue;}
                let placement=transforms.then(|| {
                    let root=emitter.transform_point3(Vec3::from(strands.positions[a]));
                    let tip=emitter.transform_point3(Vec3::from(strands.positions[b-1]));
                    hair_strand_transform(&emit_mesh,part,emitter,*p,root,tip,seed)
                        .map(|(matrix,length)|(matrix,p.size,length))
                }).flatten();
                emit(i,true,placement)?;
                if whole && !transforms{break;}
            }
        }else if let Some(mut states)=match super::particles::render_states(file,dir,owner,system,part,frame,&mut warnings)? {
            Some(states)=>Some(states),
            None if child_count>0 && part.int("childtype")==1 && part.int("phystype")!=2 =>
                Some(super::particles::stored_instance_states(system)?),
            None=>None,
        } {
            let parents=super::particles::paths::append_children(&mut states,system,part,child_count,frame,&mut warnings)?;
            let skip_parents=child_count!=0 && draw&(1<<8)==0;
            for (i,p) in states.iter().enumerate() {
                if i<parents && (skip_parents || psys_frand(seed,i as u32)>display){continue;}
                let alive=p.alive.visible(flags) && p.size.is_finite();
                let placement=(transforms && alive).then(|| (Mat4::from_rotation_translation(p.rotation,p.position),p.size,1.));
                emit(i,alive,placement)?;
                if whole && alive && !transforms {break;}
            }
        }else{
            ensure!(child_count==0 || part.int("phystype")!=2,"stored viewport emitter data does not contain keyed child particle paths");
            for (i,p) in system.array("particles").enumerate() {
                if p.int("flag")&1!=0 || psys_frand(seed,i as u32)>display {continue;}
                let alive=(frame>=p.float("time") || flags&(1<<5)!=0)
                    && (frame<p.float("dietime") || flags&(1<<6)!=0);
                let placement=(transforms && alive).then(|| {
                    let position=Vec3::from_array(p.floats("state.co"));
                    let rotation=normalize_state_quat(p.floats("state.rot"))?;
                    Some((Mat4::from_rotation_translation(rotation,position),p.float("size"),1.))
                }).flatten();
                emit(i,alive,placement)?;
                if whole && alive && !transforms {break;}
            }
        }
    }
    Ok(())
}

fn hair_strand_transform(
    mesh: &Mesh, part: Value<'_>, emitter: Mat4, strand: ba_blend::hair::DupliStrand,
    root: Vec3, tip: Vec3, seed: i64,
) -> Option<(Mat4,f32)> {
    let delta=tip-root;
    let length=delta.length();
    if !length.is_finite() || length<=f32::EPSILON {return None;}
    let direction=delta/length;
    let matrix=if part.int("rotmode")==PART_ROT_VEL {
        let vertices=mesh.face_verts(strand.parent_face)?;
        let normal=face_normal(mesh,strand.parent_face,&strand.parent_fuv)
            .or_else(||polygon_normal(&mesh.positions,vertices))?;
        let mut normal=emitter.transform_vector3(normal).try_normalize()?;
        if normal.dot(direction).abs()>0.999_999 {
            normal=if Vec3::X.dot(direction).abs()>0.999_999 {Vec3::Y}else{Vec3::X};
        }
        let mut side=normal.cross(direction).try_normalize()?;
        let phase=part.float("phasefac")+part.float("randphasefac")*psys_frand(seed,strand.parent_index as u32+20);
        if phase!=0. {side=Quat::from_axis_angle(direction,phase*std::f32::consts::PI)*side;}
        let normal=direction.cross(side).try_normalize()?;
        Mat4::from_cols(direction.extend(0.),side.extend(0.),normal.extend(0.),root.extend(1.))
    }else{
        let rotation=hair_birth_rotation(mesh,strand.parent_face,&strand.parent_fuv,part,&emitter,strand.parent_index,seed)?;
        Mat4::from_rotation_translation(rotation,root)
    };
    Some((matrix,length))
}

pub(super) fn member_pick(draw: i64, particle_index: usize, len: usize, rng: &mut Rng) -> usize {
    if draw & PART_DRAW_RAND_GR != 0 {
        rng.get_uint32() as usize % len
    } else {
        particle_index % len
    }
}

struct InstanceProto {
    geometry: Id,
    name: ba_scene_graph::H,
    world: Mat4,
    translation: Vec3,
    track: i16,
    up: i16,
    visibility: u32,
}

fn affine(m: Mat4) -> [f32; 12] {
    let c = m.to_cols_array();
    std::array::from_fn(|i| c[(i % 4) * 4 + i / 4])
}

fn load_proto(
    file: &Blend<'_>,
    scene: &mut Scene,
    key: &impl Fn(&[u8], u64) -> Id,
    objects: &HashMap<u64, &Object>,
    old: u64,
    remaining: &mut usize,
) -> Result<InstanceProto> {
    let object = *objects.get(&old).context("missing prototype object")?;
    ensure!(!object.hide_render && object.ty == ba_blend::scene::ObjectType::Mesh, "prototype is hidden or not a mesh");
    let lowered = scene.entities.get(&key(b"OB", old)).map(|entity| entity.geometry)
        .filter(|geometry| scene.meshes.get(geometry).is_some_and(|mesh| !mesh.indices.is_empty()));
    let geometry = match lowered {
        Some(geometry) => geometry,
        None => lower_proto_geometry(file, scene, key, object, remaining)?,
    };
    let world = scene.entities.get(&key(b"OB", old)).map_or_else(
        || Mat4::from_cols_array_2d(&object.matrix_world),
        |entity| {
            let t = entity.transform;
            Mat4::from_cols_array(&[
                t[0], t[4], t[8], 0., t[1], t[5], t[9], 0., t[2], t[6], t[10], 0.,
                t[3], t[7], t[11], 1.,
            ])
        },
    );
    ensure!(world.is_finite() && world.determinant() != 0., "prototype has a singular transform {world:?}");
    let raw = file.get(old).context("missing prototype data")?;
    let track = raw.field("trackflag").map_or(1, |v| v.int("") as i16);
    let up = raw.field("upflag").map_or(2, |v| v.int("") as i16);
    let name = scene.resources.string(&object.name)?;
    Ok(InstanceProto { geometry, name, world, translation: world.w_axis.truncate(), track, up,
        visibility: super::super::visibility(object) })
}

fn lower_proto_geometry(
    file: &Blend<'_>,
    scene: &mut Scene,
    key: &impl Fn(&[u8], u64) -> Id,
    object: &Object,
    remaining: &mut usize,
) -> Result<Id> {
    let mut source = file.mesh(object.data)?;
    let mut slots: Vec<Id> = object
        .material_slots
        .iter()
        .map(|s| key(b"MA", s.material))
        .collect();
    if slots.is_empty() {
        slots.push(key(b"MA", 0));
    }
    for &slot in &slots {
        scene
            .materials
            .entry(slot)
            .or_insert_with(|| MaterialGraph::principled([0.8; 3]));
    }
    let empty_objs = [];
    let empty_skins = HashMap::new();
    let empty_worlds = HashMap::new();
    let empty_poses = HashMap::new();
    let empty_nodes = super::NodesContext::new(&empty_objs, &empty_skins, &empty_worlds, &empty_poses);
    let mut eval_cage = None;
    let mut mesh = match super::lower_in_with_cage(
        file,
        &mut source,
        object,
        &slots,
        None,
        remaining,
        &empty_nodes,
        Some(&mut eval_cage),
    ) {
        Ok(mesh) => mesh,
        Err(_) => geometry::lower(&file.mesh(object.data)?, slots.clone())?,
    };
    ensure!(!mesh.indices.is_empty(), "prototype mesh has no faces");
    let color_src = eval_cage.as_ref().unwrap_or(&source);
    if !color_src.colors.is_empty() {
        let _ = geometry::colors(color_src, &mut mesh, scene);
    }
    if mesh.uv.is_empty()
        && slots.iter().any(|slot| {
            scene.materials.get(slot).is_some_and(|material| {
                material
                    .nodes
                    .values()
                    .any(|n| matches!(n.ty, "image_texture" | "normal_map"))
                    || material.links.iter().any(|link| link.out == "UV")
            })
        })
    {
        mesh.uv.resize(mesh.indices.len() * 3, [0.; 2]);
    }
    let geometry = key(b"PT", object.old);
    scene.meshes.entry(geometry).or_insert(mesh);
    Ok(geometry)
}

fn emit_instance(
    scene: &mut Scene,
    scope: Id,
    serial: u64,
    proto: &InstanceProto,
    world: Mat4,
    motion: Option<(Vec3,f32)>,
    emitted: &mut Vec<Id>,
) -> Result<()> {
    if !world.is_finite() {
        return Ok(());
    }
    let mut entity = Entity::new(super::super::key(scope, b"I", serial));
    entity.name = proto.name;
    entity.geometry = proto.geometry;
    entity.visibility = proto.visibility;
    entity.transform = affine(world);
    if let Some((velocity,timestep)) = motion {
        super::particle_points::set_motion(scene,&mut entity,velocity,timestep)?;
    }
    let id = entity.id;
    scene.entities.entry(id).or_insert(entity);
    emitted.push(id);
    Ok(())
}

pub(super) fn instances(
    file: &Blend<'_>,
    dir: &std::path::Path,
    scene: &mut Scene,
    key: &impl Fn(&[u8], u64) -> Id,
    objects: &[Object],
    remaining: &mut usize,
    dupli_order: &mut HashMap<u64, Vec<Id>>,
    nodes: &super::NodesContext<'_>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    if file.evaluation() != ba_blend::scene::InstanceMode::Render {
        return Ok(());
    }
    let by_old: HashMap<u64, &Object> = objects.iter().map(|o| (o.old, o)).collect();
    let mut protos = HashMap::new();
    for owner in objects {
        if owner.hide_render || owner.modifiers.is_empty() {
            continue;
        }
        let owner_key = key(b"OB", owner.old);
        if !scene.entities.contains_key(&owner_key) {
            continue;
        }
        for modifier in &owner.modifiers {
            if modifier.kind != "PARTICLE_SYSTEM" || !modifier.show_render {
                continue;
            }
            let Some(mv) = file.get(modifier.old) else {
                continue;
            };
            let Some(system) = mv.follow("psys") else {
                continue;
            };
            let Some(part) = system.follow("part") else {
                continue;
            };
            if mv.ty() != "ParticleSystemModifierData"
                || system.ty() != "ParticleSystem"
                || part.ty() != "ParticleSettings"
            {
                continue;
            }
            if system.int("flag") & (PSYS_DISABLED | PSYS_DELETE) != 0 {
                continue;
            }
            let draw = part.int("draw");
            let ren_as = part.int("ren_as");
            let kind = part.int("type");
            let scope = super::super::key(owner_key, b"psys", modifier.old);
            if kind == PART_EMITTER && ren_as == 6 {
                let material = super::particle_points::material(scene, owner, part, key);
                let start = warnings.len();
                if let Err(error) = super::particles::paths::stage(file, dir, scene, owner, owner_key, material, system, part, warnings) {
                    warnings.push(format!("{error:#}"));
                }
                for reason in &mut warnings[start..] {
                    *reason = format!("Object '{}': particle path '{}': {reason}", owner.name, system.string("name"));
                }
                continue;
            }
            let mut simulated = if kind == PART_EMITTER && ren_as != 0 {
                match super::particles::render_states(file, dir, owner, system, part, scene.frame as f32 + scene.subframe, warnings) {
                    Ok(data) => data,
                    Err(error) => {
                        warnings.push(format!("Object '{}': particle system '{}': {error:#}",owner.name,system.string("name")));
                        continue;
                    }
                }
            } else { None };
            if kind == PART_EMITTER && matches!(ren_as,1|5) {
                if let Some(states) = &simulated {
                    super::particle_points::render(file,scene,owner,owner_key,scope,part,states,remaining,key)?;
                }
                continue;
            }
            if !matches!(ren_as, PART_DRAW_OB | PART_DRAW_GR)
                || !matches!(kind, PART_HAIR | PART_EMITTER)
            {
                continue;
            }
            let child_percent = if part.int("childtype")==0 {0}else{render_child_percent(part)};
            let mut start=0;
            if simulated.is_none() && kind==PART_EMITTER && child_percent>0 && part.int("childtype")==1 && part.int("phystype")!=2{
                simulated=Some(super::particles::stored_instance_states(system)?);
            }
            if let Some(states)=&mut simulated {
                let first_notice=warnings.len();
                let parent_count=super::particles::paths::append_children(
                    states,system,part,child_percent.max(0) as usize,scene.frame as f32+scene.subframe,warnings)?;
                for reason in &mut warnings[first_notice..] {
                    *reason=format!("Object '{}': particle system '{}': {reason}",owner.name,system.string("name"));
                }
                if child_percent>0 && draw&(1<<8)==0 {
                    start=parent_count;
                }
            } else if kind==PART_EMITTER && child_percent>0 && part.int("phystype")==2 {
                warnings.push(format!("Object '{}': stored keyed emitter snapshots do not include evaluated child paths",owner.name));
            }
            let totpart = if let Some(states) = &simulated { states.len() } else {
                let count = if kind == PART_HAIR && system.ptr("particles") == 0 {
                    part.int("totpart")
                } else { system.int("totpart") };
                let Ok(count) = usize::try_from(count) else { continue; };
                count
            };
            if totpart == 0 {
                continue;
            }
            let totchild = if kind==PART_HAIR {totpart.saturating_mul(child_percent.max(0) as usize)}else{0};
            let whole = draw & PART_DRAW_WHOLE_GR != 0;
            let use_count = draw & PART_DRAW_COUNT_GR != 0 && !whole;
            let collection_offset = instance_collection(part).map(|v| {
                v.floats::<3>(if v.field("instance_offset").is_some() {
                    "instance_offset"
                } else {
                    "dupli_ofs"
                })
            });
            let mut oblist: Vec<u64> = Vec::new();
            if ren_as == PART_DRAW_GR {
                let Some(collection) = instance_collection(part) else {
                    continue;
                };
                let order = collection_order(file, collection.old(), COLLECTION_HIDE_RENDER);
                if order.iter().any(|&(old, _)| old == owner.old) {
                    continue;
                }
                let visible: Vec<u64> = order
                    .iter()
                    .filter(|&&(old, shown)| {
                        shown && by_old.get(&old).is_some_and(|o| !o.hide_render)
                    })
                    .map(|&(old, _)| old)
                    .collect();
                if visible.is_empty() {
                    continue;
                }
                if use_count {
                    let name = if part.field("instance_weights").is_some() { "instance_weights" } else { "dupliweights" };
                    let mut weights = part.list(name).peekable();
                    if weights.peek().is_none() {
                        oblist.extend_from_slice(&visible);
                    } else {
                        let visible_set: HashSet<u64> = visible.iter().copied().collect();
                        let cache: Vec<u64> = order.iter().map(|&(old, _)| old).collect();
                        for weight in weights {
                            let pointer = weight.ptr("ob");
                            let old = if pointer != 0 {
                                pointer
                            } else {
                                usize::try_from(weight.int("index"))
                                    .ok()
                                    .and_then(|i| cache.get(i).copied())
                                    .unwrap_or(0)
                            };
                            let count = weight.int("count");
                            if old == 0 || count <= 0 || !visible_set.contains(&old) {
                                continue;
                            }
                            let count = usize::try_from(count)?;
                            for _ in 0..count {
                                oblist.push(old);
                            }
                        }
                    }
                } else {
                    oblist = visible;
                }
            } else {
                let old = instance_object(part);
                if old == 0 || old == owner.old {
                    continue;
                }
                oblist.push(old);
            }
            if oblist.is_empty() {
                continue;
            }
            for &old in &oblist {
                protos
                    .entry(old)
                    .or_insert_with(|| match load_proto(file, scene, key, &by_old, old, remaining) {
                        Ok(proto) => Some(proto),
                        Err(error) => {
                            warnings.push(format!("Object '{}': particle instance prototype '{}': {error:#}",
                                owner.name, by_old.get(&old).map_or("", |o| o.name.as_str())));
                            None
                        }
                    });
            }
            if oblist.iter().all(|old| protos.get(old).is_none_or(Option::is_none)) {
                continue;
            }
            let Some(source) = file.mesh(owner.data).ok() else {
                continue;
            };
            let emitter = scene
                .entities
                .get(&owner_key)
                .map(|e| {
                    let t = e.transform;
                    Mat4::from_cols_array(&[
                        t[0], t[4], t[8], 0., t[1], t[5], t[9], 0., t[2], t[6], t[10], 0., t[3],
                        t[7], t[11], 1.,
                    ])
                })
                .unwrap_or_else(|| Mat4::from_cols_array_2d(&owner.matrix_world));
            let inverse = emitter.inverse();
            if !inverse.is_finite() || emitter.determinant() == 0. {
                continue;
            }
            let has_prior_mods = owner
                .modifiers
                .iter()
                .take_while(|m| m.old != modifier.old)
                .any(|m| {
                    m.show_render && !matches!(m.kind.as_str(), "COLLISION" | "PARTICLE_SYSTEM")
                });
            let mut rng = Rng::from_random(31415926u32.wrapping_add(system.int("seed") as u32));
            let owner_emitted = dupli_order.entry(owner.old).or_default();

            if kind == PART_HAIR && (has_prior_mods || totchild > 0 || system.ptr("particles") == 0) {
                let empty_objs = [];
                let empty_skins = HashMap::new();
                let empty_worlds = HashMap::new();
                let empty_poses = HashMap::new();
                let empty_nodes = super::NodesContext::new(&empty_objs, &empty_skins, &empty_worlds, &empty_poses);
                let use_mod_stack = part.int("use_modifier_stack") != 0;
                let Ok((emit_mesh, deformed_only)) = super::hair_emitter_pair(
                    file,
                    &source,
                    owner,
                    modifier.old,
                    use_mod_stack,
                    remaining,
                    &empty_nodes,
                ) else {
                    continue;
                };
                let render = file
                    .ids("GLOB")
                    .next()
                    .and_then(|v| v.follow("curscene"))
                    .or_else(|| file.ids("SC").next())
                    .and_then(|sc| sc.field("r"));
                let (use_simplify, simplify_child) = match render {
                    Some(r) => (
                        r.int("mode") & (1 << 24) != 0,
                        if r.field("simplify_particles_render").is_some() {
                            r.float("simplify_particles_render")
                        } else {
                            0.
                        },
                    ),
                    None => (false, 0.),
                };
                let obmat_rot = [
                    emitter.x_axis.truncate().to_array(),
                    emitter.y_axis.truncate().to_array(),
                    emitter.z_axis.truncate().to_array(),
                ];
                let mapping=super::particles::influences::Influences::new(part,&emit_mesh,Some(dir),warnings);
                let sampler=|face,corners,weights:&[f32;4],length|mapping.hair(&emit_mesh,emitter,face,corners,weights,length);
                let sampler_opt:Option<ba_blend::hair::HairTexSampler<'_>>=mapping.has_hair().then_some(&sampler);
                let frame = scene.frame as f32 + scene.subframe;
                let positions = match super::particles::hair_dynamics::playback_in(
                    file, dir, owner, system, part, &source, frame, warnings, nodes.paint_programs,
                ) {
                    Ok(points) => points,
                    Err(error) => { warnings.push(format!("Object '{}': {error:#}", owner.name)); continue; }
                };
                let Some(strands) = ba_blend::hair::particle_dupli_strands(
                    mv,
                    &emit_mesh,
                    &source,
                    deformed_only,
                    simplify_child,
                    use_simplify,
                    &obmat_rot,
                    sampler_opt,
                    (system.int("flag") & (PSYS_HAIR_DYNAMICS | 2) != 0).then(||ba_blend::hair::HairFrame {
                        frame,
                        world_to_local:emitter.inverse().to_cols_array_2d(),
                        positions: positions.as_deref(),
                    }),
                ) else {
                    if system.int("flag")&PSYS_HAIR_DYNAMICS!=0 {
                        warnings.push(format!("Object '{}': particle system '{}': hair cloth topology or cache could not be evaluated",owner.name,system.string("name")));
                    }
                    continue;
                };
                let psys_seed = system.int("seed");
                let curves = strands.offsets.len().saturating_sub(1);
                for curve_idx in 0..curves {
                    let Some(&ds) = strands.dupli.get(curve_idx) else {
                        continue;
                    };
                    if !ds.size.is_finite() {
                        continue;
                    }
                    let start_k = strands.offsets[curve_idx] as usize;
                    let end_k = strands.offsets[curve_idx + 1] as usize;
                    if end_k <= start_k + 1 {
                        continue;
                    }
                    let root = emitter.transform_point3(Vec3::from(strands.positions[start_k]));
                    let tip = emitter.transform_point3(Vec3::from(strands.positions[end_k - 1]));
                    let Some((pamat,length))=hair_strand_transform(&emit_mesh,part,emitter,ds,root,tip,psys_seed) else {
                        continue;
                    };
                    if whole && collection_offset.is_some() {
                        for &old in &oblist {
                            let Some(proto) = protos.get(&old).and_then(Option::as_ref) else {
                                continue;
                            };
                            let world = place_instance_matrix(
                                pamat,
                                proto.world,
                                proto.translation,
                                proto.track,
                                proto.up,
                                draw,
                                ds.size,
                                length,
                                collection_offset,
                            );
                            emit_instance(
                                scene,
                                super::super::key(scope, b"PR", old),
                                ds.particle_index as u64,
                                proto,
                                world,
                                None,
                                owner_emitted,
                            )?;
                        }
                    } else {
                        let pick = member_pick(draw, ds.particle_index, oblist.len(), &mut rng);
                        let old = oblist[pick];
                        let Some(proto) = protos.get(&old).and_then(Option::as_ref) else {
                            continue;
                        };
                        let world = place_instance_matrix(
                            pamat,
                            proto.world,
                            proto.translation,
                            proto.track,
                            proto.up,
                            draw,
                            ds.size,
                            length,
                            collection_offset,
                        );
                        emit_instance(
                            scene,
                            super::super::key(scope, b"PR", old),
                            ds.particle_index as u64,
                            proto,
                            world,
                            None,
                            owner_emitted,
                        )?;
                    }
                }
                continue;
            }

            let emitter_mesh =
                match super::emitter_mesh(file, &source, owner, modifier.old, remaining) {
                    Ok(mesh) => mesh,
                    Err(_) => continue,
                };
            let faces = if kind == PART_HAIR {
                let distribution = if part.int("use_modifier_stack") != 0 {
                    &emitter_mesh
                } else {
                    &source
                };
                particle_birth::roots(distribution, system, part, totpart)
            } else {
                None
            };
            let mut records = system.array("particles");
            let timestep = part.float("timetweak") * 0.04;
            for index in start..totpart {
                let motion = simulated.as_ref().map(|states| (states[index].velocity,timestep));
                let (pa, size, visible) = if let Some(states) = &simulated {
                    let p = states[index];
                    (None, p.size, p.alive.visible(part.int("flag")))
                } else {
                    let pa = records.next().filter(|v| v.ty() == "ParticleData").context("invalid particle records")?;
                    if pa.int("flag") & 1 != 0 { continue; }
                    let visible = kind != PART_EMITTER || visible_state(pa.int("alive"), part.int("flag"));
                    (Some(pa), pa.float("size"), visible)
                };
                // Blender selects the member before requesting the particle's
                // state. A dead particle must not shift later random picks.
                let picked = (!whole && ren_as == PART_DRAW_GR)
                    .then(|| member_pick(draw, index, oblist.len(), &mut rng));
                if !visible || !size.is_finite() { continue; }
                let (pamat, path_scale) = if let Some(states) = &simulated {
                    let p = states[index];
                    (Mat4::from_rotation_translation(p.rotation,p.position),1.)
                } else if kind == PART_HAIR {
                    match hair_particle_world(
                        pa.expect("stored hair particle"),
                        &emitter_mesh,
                        part,
                        &emitter,
                        faces.as_ref().and_then(|f| f.get(index).map(|root| root.element)),
                        index,
                        system.int("seed"),
                    ) {
                        Some(value) => value,
                        None => continue,
                    }
                } else {
                    let pa = pa.expect("stored emitter particle");
                    let co = pa.floats::<3>("state.co");
                    let rot = pa.floats::<4>("state.rot");
                    if !co.iter().all(|v| v.is_finite()) {
                        continue;
                    }
                    let Some(q) = normalize_state_quat(rot) else {
                        continue;
                    };
                    let mut m = Mat4::from_quat(q);
                    m.w_axis = Vec4::new(co[0], co[1], co[2], 1.);
                    (m, 1.0)
                };
                if whole && collection_offset.is_some() {
                    for &old in &oblist {
                        let Some(proto) = protos.get(&old).and_then(Option::as_ref) else {
                            continue;
                        };
                        let world = place_instance_matrix(
                            pamat,
                            proto.world,
                            proto.translation,
                            proto.track,
                            proto.up,
                            draw,
                            size,
                            path_scale,
                            collection_offset,
                        );
                        emit_instance(scene,super::super::key(scope,b"PR",old),index as u64,proto,world,motion,owner_emitted)?;
                    }
                } else {
                    let old = oblist[picked.unwrap_or(0)];
                    let Some(proto) = protos.get(&old).and_then(Option::as_ref) else {
                        continue;
                    };
                    let world = place_instance_matrix(
                        pamat,
                        proto.world,
                        proto.translation,
                        proto.track,
                        proto.up,
                        draw,
                        size,
                        path_scale,
                        collection_offset,
                    );
                    emit_instance(scene,super::super::key(scope,b"PR",old),index as u64,proto,world,motion,owner_emitted)?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vec_to_quat_matches_blender_default_axis_basis() {
        let q = vec_to_quat(Vec3::new(-1., 0., 0.), 1, 2);
        let got = [q.w, q.x, q.y, q.z];
        let want = [
            std::f32::consts::FRAC_1_SQRT_2,
            0.,
            0.,
            -std::f32::consts::FRAC_1_SQRT_2,
        ];
        for (a, b) in got.into_iter().zip(want) {
            assert!((a - b).abs() < 1e-5, "{got:?} vs {want:?}");
        }
    }

    #[test]
    fn instance_matrix_matches_blender_object_scale_and_rotation() {
        let proto = Prototype {
            mesh: RenderMesh::default(),
            world: Mat4::from_cols_array(&[
                0.8091, 0., 0., 0., 0., 0.8091, 0., 0., 0., 0., 0.8091, 0., 36., 0.04, -24.95, 1.,
            ]),
            translation: Vec3::new(36., 0.04, -24.95),
            track: 1,
            up: 2,
        };
        let mut pamat = Mat4::IDENTITY;
        pamat.w_axis = Vec4::new(-3.4756, 37.4851, 13.4474, 1.);
        let m = place_instance(pamat, &proto, 0, 0.03358, 1., None);
        let t = m.w_axis.truncate();
        assert!((t - Vec3::new(-3.4756, 37.4851, 13.4474)).length() < 1e-4);
        let scale = m.x_axis.truncate().length();
        assert!((scale - 0.8091 * 0.03358).abs() < 1e-5);
        let q = m.to_scale_rotation_translation().1;
        assert!((q.w.abs() - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-4);
        assert!((q.z.abs() - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-4);
        // Global object coordinates add the object's world translation.
        let global = place_instance(pamat, &proto, PART_DRAW_GLOBAL_OB, 0.03358, 1., None);
        let gt = global.w_axis.truncate();
        assert!((gt - (t + proto.translation)).length() < 1e-4);
    }

    #[test]
    fn hair_emitter_lowers_stored_strands() -> Result<()> {
        let bytes = include_bytes!("../../../ba-blend/tests/surfaces.blend");
        let file = Blend::parse(bytes)?;
        let emitter = file
            .objects()
            .find(|o| o.name == "Emitter")
            .context("emitter")?;
        let source = file.mesh(emitter.data)?;
        let modifier = emitter.modifiers[0].old;
        let mut remaining = 100_000usize;
        let render = lower(
            file.get(modifier).unwrap(),
            &emitter,
            &source,
            &[[1; 16]],
            &mut remaining,
        )?;
        assert_eq!(render.positions.len(), source.positions.len() + 54);
        assert!(render.indices.len() > 12);
        Ok(())
    }
}

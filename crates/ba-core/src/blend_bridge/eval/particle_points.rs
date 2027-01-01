//! Legacy particles use native Cycles point clouds for HALO and moving
//! two-key curves for LINE.
use super::particles::Particle;
use anyhow::{Result, ensure};
use ba_blend::{Value, scene::Object};
use ba_scene_graph::{Entity, Id, MaterialGraph, Motion, Scene, wire};
use glam::{Mat4, Vec3};

pub(super) fn affine(mat: Mat4) -> [f32; 12] {
    let cols = mat.to_cols_array_2d();
    std::array::from_fn(|i| cols[i % 4][i / 4])
}

pub(super) fn set_motion(
    scene: &mut Scene,
    entity: &mut Entity,
    velocity: Vec3,
    timestep: f32,
) -> Result<()> {
    let open = scene.render.shutter[0];
    let close = scene.render.shutter[1];
    if open >= close || velocity.length_squared() == 0. {
        return Ok(());
    }
    let seconds = scene.fps[1] as f32 / scene.fps[0].max(1) as f32;
    let mut matrices = Vec::with_capacity(3 * 48);
    let mut timing = Vec::with_capacity(3 * 4);
    for time in (open < 0.)
        .then_some(open)
        .into_iter()
        .chain([0.])
        .chain((close > 0.).then_some(close))
    {
        let xyz = velocity * (time * timestep);
        let mut mat = entity.transform;
        mat[3] += xyz.x;
        mat[7] += xyz.y;
        mat[11] += xyz.z;
        matrices.extend(mat.into_iter().flat_map(f32::to_le_bytes));
        timing.extend((time * seconds).to_le_bytes());
    }
    let n = (timing.len() / 4) as u32;
    let times = scene.resources.raw(5, timing)?;
    let values = scene.resources.raw(10, matrices)?;
    entity.motion = scene.resources.motion(&Motion {
        n,
        mode: 1,
        open: open.min(0.) * seconds,
        close: close.max(0.) * seconds,
        times,
        values,
    })?;
    Ok(())
}

pub(super) fn material(
    scene: &mut Scene,
    owner: &Object,
    settings: Value<'_>,
    key: &impl Fn(&[u8], u64) -> Id,
) -> Id {
    usize::try_from(settings.int("omat").saturating_sub(1)).ok()
        .and_then(|i| owner.material_slots.get(i))
        .map(|s| key(b"MA", s.material))
        .filter(|m| scene.materials.contains_key(m))
        .unwrap_or_else(|| {
            let id = key(b"MA", 0);
            scene.materials.entry(id).or_insert_with(|| MaterialGraph::principled([0.8; 3]));
            id
        })
}

pub(in crate::blend_bridge) fn stage_cloud(
    scene: &mut Scene,
    owner: Id,
    material: Id,
    visibility: u8,
    world_space: bool,
    count: usize,
    points: impl Iterator<Item = ([f32; 3], f32)>,
    velocity: Option<impl Iterator<Item = [f32; 3]>>,
) -> Result<()> {
    if count == 0 {
        return Ok(());
    }
    ensure!(count <= i32::MAX as usize, "point cloud exceeds Cycles limit");
    let mut bytes = Vec::with_capacity(48 + count * if velocity.is_some() { 28 } else { 16 });
    bytes.extend_from_slice(b"BAPCLD01");
    bytes.extend_from_slice(&owner);
    bytes.extend_from_slice(&material);
    bytes.extend_from_slice(&[
        visibility,
        u8::from(world_space) | (u8::from(velocity.is_some()) << 1),
        0,
        0,
    ]);
    bytes.extend_from_slice(&(count as u32).to_le_bytes());
    for ([x, y, z], radius) in points {
        bytes.extend([x, y, z, radius].into_iter().flat_map(super::geometry::color_bytes));
    }
    if let Some(velocity) = velocity {
        bytes.extend(velocity.flatten().flat_map(super::geometry::color_bytes));
    }
    let digest = wire::slab_hash(13, 1, 1, bytes.len() as u64, &bytes);
    scene.assets.0.entry(digest[..16].try_into().unwrap()).or_insert(bytes.into());
    Ok(())
}

pub(super) fn render(
    file: &ba_blend::Blend<'_>,
    scene: &mut Scene,
    owner: &Object,
    owner_id: Id,
    scope: Id,
    settings: Value<'_>,
    particles: &[Particle],
    remaining: &mut usize,
    key: &impl Fn(&[u8], u64) -> Id,
) -> Result<()> {
    let flags = settings.int("flag");
    let visible = |p: &Particle| p.alive.visible(flags) && p.position.is_finite() && p.size > 0. && p.size.is_finite();
    if !particles.iter().any(visible) {
        return Ok(());
    }
    let material = material(scene, owner, settings, key);
    if settings.int("ren_as") == 1 {
        let visible_particles = || particles.iter().filter(|p| visible(p));
        let count = visible_particles().count();
        super::charge(remaining, count)?;
        let timestep = settings.float("timetweak") * 0.04;
        let fps = scene.fps[0] as f32 / scene.fps[1].max(1) as f32;
        let velocity = visible_particles().all(|p| (p.velocity * (timestep * fps)).is_finite())
            .then(|| visible_particles().map(|p| (p.velocity * (timestep * fps)).to_array()));
        let visibility = 0x80 | (super::super::visibility(owner) as u8 & 0x3f);
        return stage_cloud(
            scene, owner_id, material, visibility, true, count,
            visible_particles().map(|p| (p.position.to_array(), p.size)), velocity,
        );
    }
    let carrier = super::super::key(scope, b"particle-line", 0);
    let name = scene.resources.string(&format!("{} particles", owner.name))?;
    let length = settings.field("draw_line").map_or([0.5; 2], |_| settings.floats::<2>("draw_line"));
    let timestep = settings.float("timetweak") * 0.04;
    let velocity_length = settings.int("draw") & (1 << 12) != 0;
    let radius_scale = settings.field("rad_scale").map_or(0.005, |v| v.float("").max(0.) * 0.5);
    let shape = super::super::surface::hair_shape::shape(file);
    let mesh = ba_blend::mesh::Mesh::default();
    let source = [(usize::MAX, [0.; 4])];
    let blurred = scene.render.shutter[0] < scene.render.shutter[1];
    let owner_inverse = {
        let t = scene.entities[&owner_id].transform;
        Mat4::from_cols_array(&[
            t[0], t[4], t[8], 0., t[1], t[5], t[9], 0., t[2], t[6], t[10], 0.,
            t[3], t[7], t[11], 1.,
        ]).inverse()
    };
    let mut positions = Vec::new();
    let mut radii = Vec::new();
    let mut offsets = vec![0];
    for p in particles.iter().filter(|p| visible(p)) {
        let direction = if velocity_length { p.velocity } else {
            p.velocity.try_normalize().unwrap_or(Vec3::Z)
        };
        let endpoints = [p.position - direction * length[0], p.position + direction * length[1]];
        if !endpoints.iter().all(|p| p.is_finite()) { continue; }
        let radius = (p.size * radius_scale).max(1e-4);
        super::charge(remaining, 2)?;
        if blurred && p.velocity.length_squared() != 0. {
            let id = super::super::key(scope, b"particle-line-motion", p.index.into());
            let mut actor = Entity::new(id);
            actor.geometry = carrier;
            actor.name = name;
            actor.transform = affine(Mat4::IDENTITY);
            set_motion(scene, &mut actor, p.velocity, timestep)?;
            scene.entities.insert(id, actor);
            scene.meshes.entry(carrier).or_default();
            super::particle_hair::stage_curves_asset(
                file, scene, id, material, owner, shape, &mesh, &mesh,
                &endpoints.map(|p| p.to_array()), &[radius; 2], &[0, 2], &source, &[],
            );
        } else if owner_inverse.is_finite() {
            positions.extend(endpoints.map(|p| owner_inverse.transform_point3(p).to_array()));
            radii.extend([radius; 2]);
            offsets.push(positions.len() as u32);
        }
    }
    let sources = vec![source[0]; offsets.len() - 1];
    super::particle_hair::stage_curves_asset(
        file, scene, owner_id, material, owner, shape, &mesh, &mesh, &positions, &radii, &offsets,
        &sources, &[],
    );
    Ok(())
}

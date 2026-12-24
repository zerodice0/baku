//! Legacy HALO and LINE particle render proxies. This is triangle geometry
//! for the same reason the scene graph's PointCloud lowers to spheres.
use super::particles::Particle;
use anyhow::Result;
use ba_blend::{Value, scene::Object};
use ba_scene_graph::{Entity, Id, MaterialGraph, Mesh, Motion, Scene};
use glam::{Mat4, Quat, Vec3};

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

pub(super) fn render(
    scene: &mut Scene,
    owner: &Object,
    scope: Id,
    settings: Value<'_>,
    particles: &[Particle],
    remaining: &mut usize,
    key: &impl Fn(&[u8], u64) -> Id,
) -> Result<()> {
    let flags = settings.int("flag");
    let visible = |p: &Particle| p.alive.visible(flags) && p.size > 0. && p.size.is_finite();
    if !particles.iter().any(visible) {
        return Ok(());
    }
    let mesh_id = super::super::key(scope, b"particle-point", 0);
    let material = usize::try_from(settings.int("omat").saturating_sub(1)).ok();
    let material = material
        .and_then(|i| owner.material_slots.get(i))
        .map(|s| key(b"MA", s.material))
        .filter(|m| scene.materials.contains_key(m))
        .unwrap_or_else(|| {
            let id = key(b"MA", 0);
            scene
                .materials
                .entry(id)
                .or_insert_with(|| MaterialGraph::principled([0.8; 3]));
            id
        });
    let mut proto = Mesh::default();
    proto.positions = vec![
        [1., 0., 0.],
        [-1., 0., 0.],
        [0., 1., 0.],
        [0., -1., 0.],
        [0., 0., 1.],
        [0., 0., -1.],
    ];
    proto.indices = vec![
        [0, 2, 4],
        [2, 1, 4],
        [1, 3, 4],
        [3, 0, 4],
        [2, 0, 5],
        [1, 2, 5],
        [3, 1, 5],
        [0, 3, 5],
    ];
    proto.slots = vec![material];
    proto.tri_material = vec![0; 8];
    proto.tri_flags = vec![0; 8];
    scene.meshes.insert(mesh_id, proto);
    let name = scene
        .resources
        .string(&format!("{} particles", owner.name))?;
    let line = settings.int("ren_as") == 5;
    let length = settings.floats::<2>("draw_line");
    let timestep = settings.float("timetweak") * 0.04;
    let velocity_length = settings.int("draw") & (1 << 12) != 0;
    let rays = super::super::visibility(owner);
    for (i, p) in particles.iter().enumerate() {
        if !visible(p) {
            continue;
        }
        super::charge(remaining, 1)?;
        let (scale, rotation, position) = if line && let Some(v) = p.velocity.try_normalize() {
            let factor = if velocity_length {
                p.velocity.length()
            } else {
                1.
            };
            let half = (length[0] + length[1]) * factor * 0.5;
            (
                Vec3::new(p.size * 0.1, p.size * 0.1, half.max(p.size * 0.1)),
                Quat::from_rotation_arc(Vec3::Z, v),
                p.position + v * ((length[1] - length[0]) * factor * 0.5),
            )
        } else {
            (Vec3::splat(p.size), Quat::IDENTITY, p.position)
        };
        let mut entity = Entity::new(super::super::key(scope, b"point", i as u64));
        entity.geometry = mesh_id;
        entity.name = name;
        entity.visibility = rays;
        entity.transform = affine(Mat4::from_scale_rotation_translation(
            scale, rotation, position,
        ));
        set_motion(scene, &mut entity, p.velocity, timestep)?;
        scene.entities.insert(entity.id, entity);
    }
    Ok(())
}

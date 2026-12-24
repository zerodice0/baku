//! Unresampled particle keys and cloth root transforms.
use super::{Mesh, V3, Value, emission_mat, faces, map_hair, particle_birth};

pub struct Strand {
    pub particle: usize,
    pub face: usize,
    pub fuv: [f32; 4],
    pub size: f32,
    pub keys: Vec<HairKey>,
}

pub struct HairKey {
    pub co: V3,
    pub time: f32,
    pub weight: f32,
}

type Roots = Vec<([V3; 3], V3)>;

pub fn rest_keys(mesh: &Mesh, system: Value<'_>, part: Value<'_>) -> Option<Vec<Strand>> {
    if system.int("flag") & super::PSYS_GLOBAL_HAIR != 0 {
        return None;
    }
    if system.ptr("particles") == 0 {
        let count = particle_birth::distribution_count(part)?;
        return particle_birth::grow_hair(mesh, system, part, count).map(|parents| {
            parents
                .into_iter()
                .enumerate()
                .map(|(particle, p)| Strand {
                    particle,
                    face: p.face,
                    fuv: p.fuv,
                    size: p.size,
                    keys: p
                        .keys
                        .into_iter()
                        .map(|(co, time)| HairKey {
                            co,
                            time,
                            weight: 1. - time / 100.,
                        })
                        .collect(),
                })
                .collect()
        });
    }
    let from_vert = part.int("from") == 0;
    let face_count = if from_vert { mesh.positions.len() } else { faces(mesh)?.len() };
    let count = usize::try_from(system.int("totpart")).ok()?;
    if count > particle_birth::MAX_PARTICLES {
        return None;
    }
    let mut strands = Vec::with_capacity(count);
    let mut points = 0usize;
    for (particle, p) in system.array("particles").take(count).enumerate() {
        if p.int("flag") & 1 != 0 {
            continue;
        }
        let face = usize::try_from(match p.int("num_dmcache") {
            -1 | -2 => p.int("num"),
            n if part.int("use_modifier_stack") != 0 => n,
            _ => p.int("num"),
        })
        .ok()?;
        let n = usize::try_from(p.int("totkey")).ok()?;
        points = points.checked_add(n + 1)?;
        if face >= face_count || !(2..=4096).contains(&n) || points > 4_000_000 {
            return None;
        }
        let keys = p
            .array("hair")
            .take(n)
            .map(|k| HairKey {
                co: k.floats::<3>("co"),
                time: k.float("time"),
                weight: k.float("weight"),
            })
            .collect::<Vec<_>>();
        if keys.len() != n
            || keys
                .iter()
                .any(|k| !k.co.iter().all(|v| v.is_finite()) || !k.weight.is_finite())
        {
            return None;
        }
        strands.push(Strand {
            particle,
            face,
            fuv: if from_vert { [1., 0., 0., 0.] } else { p.floats::<4>("fuv") },
            size: p.float("size"),
            keys,
        });
    }
    Some(strands)
}

pub fn root_transforms(mesh: &Mesh, strands: &[Strand], from_vert: bool) -> Option<Roots> {
    let triangles = faces(mesh)?;
    if from_vert {
        let normals = super::vertex_normals(mesh, &triangles);
        return strands.iter().map(|strand| {
            Some((super::vert_frame(*normals.get(strand.face)?), *mesh.positions.get(strand.face)?))
        }).collect();
    }
    strands
        .iter()
        .map(|strand| {
            Some(emission_mat(
                &mesh.positions,
                triangles.get(strand.face)?,
                &strand.fuv,
            ))
        })
        .collect()
}

impl Strand {
    pub fn cloth_positions(&self, axes: &[V3; 3], origin: V3) -> impl Iterator<Item = V3> + '_ {
        let axes = *axes;
        let fake = std::array::from_fn(|i| 2. * self.keys[0].co[i] - self.keys[1].co[i]);
        std::iter::once(fake)
            .chain(self.keys.iter().map(|k| k.co))
            .map(move |co| map_hair(&axes, origin, co))
    }
}

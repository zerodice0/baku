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

/// Vertex order of Blender's legacy particle tessfaces, including the quad sentinel rotation.
pub fn emitter_face_vertices(mesh: &Mesh) -> Option<Vec<([usize; 4], usize)>> {
    Some(faces(mesh)?.into_iter().map(|face| (face.v, face.n)).collect())
}

pub fn emitter_face_corners(mesh:&Mesh)->Option<Vec<(usize,[u32;4],usize)>> {
    Some(faces(mesh)?.into_iter().map(|face|(face.poly,face.corners,face.n)).collect())
}

pub fn rest_keys(mesh: &Mesh, system: Value<'_>, part: Value<'_>) -> Option<Vec<Strand>> {
    if system.ptr("particles") == 0 {
        if system.int("flag") & (super::PSYS_GLOBAL_HAIR | (1 << 11)) != 0 {
            return Some(Vec::new());
        }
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
    let global = system.int("flag") & super::PSYS_GLOBAL_HAIR != 0;
    let face_count = if from_vert { mesh.positions.len() } else { faces(mesh)?.len() };
    let count = usize::try_from(system.int("totpart")).ok()?;
    if count > particle_birth::MAX_PARTICLES {
        return None;
    }
    let mut strands = Vec::with_capacity(count);
    for (particle, p) in system.array("particles").take(count).enumerate() {
        if p.int("flag") & 1 != 0 {
            continue;
        }
        let face_index = match p.int("num_dmcache") {
            -1 | -2 => p.int("num"),
            n if part.int("use_modifier_stack") != 0 => n,
            _ => p.int("num"),
        };
        let face = if global {usize::try_from(face_index).unwrap_or(usize::MAX)} else {usize::try_from(face_index).ok()?};
        let n = usize::try_from(p.int("totkey")).ok()?;
        if (!global && face >= face_count) || n < 2 {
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

pub struct EmissionFrames<'a> {
    mesh: &'a Mesh,
    faces: Vec<super::Face>,
    normals: Option<std::borrow::Cow<'a,[V3]>>,
}

impl<'a> EmissionFrames<'a> {
    pub fn new(mesh:&'a Mesh, from_vert:bool) -> Option<Self> {
        let faces=faces(mesh)?;
        let normals=from_vert.then(||super::vertex_normals(mesh,&faces));
        Some(Self{mesh,faces,normals})
    }

    pub fn frame(&self,element:usize,weights:&[f32;4])->Option<([V3;3],V3,[u32;4])>{
        if let Some(normals)=&self.normals {
            Some((super::vert_frame(*normals.get(element)?),*self.mesh.positions.get(element)?,[u32::MAX;4]))
        } else if let Some(f)=self.faces.get(element) {
            let (axes,co)=emission_mat(&self.mesh.positions,f,weights);
            Some((axes,co,f.corners))
        } else if self.faces.is_empty() && element<self.mesh.edges.len() {
            Some(([[1.,0.,0.],[0.,1.,0.],[0.,0.,1.]],[0.;3],[u32::MAX;4]))
        } else {None}
    }
}

pub fn root_transforms(mesh: &Mesh, strands: &[Strand], from_vert: bool) -> Option<Roots> {
    let frames=EmissionFrames::new(mesh,from_vert)?;
    strands.iter().map(|strand|{
        let (axes,root,_)=frames.frame(strand.face,&strand.fuv)?;
        Some((axes,root))
    }).collect()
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

use super::{nodes_geometry, stack_geometry, subdivision};
use crate::blend_bridge::corner_uv;
use ba_blend::mesh::Mesh;
use ba_geonodes_gpu::{Engine, Modifier, Subsurf};
use std::collections::HashSet;

pub struct UnwrapSurface {
    pub mesh: Mesh,
    pub face_owner: Vec<u32>,
    pub corner_owner: Vec<Option<usize>>,
    pub seams: Vec<bool>,
    pub weights: Vec<f32>,
}

pub fn unwrap_surface(
    mesh: &Mesh, seams: &[bool], weights: &[f32], levels: u32,
    quality: u32, simple: bool,
) -> anyhow::Result<UnwrapSurface> {
    let engine = Engine::cpu();
    let cage = nodes_geometry::build_input(&engine, mesh, 1)?;
    let op = Subsurf { levels, simple };
    let (mut surface, manifold) = op.apply_with_source_domain(&engine, &cage)?;
    if !simple {
        subdivision::project(&engine, &mut surface, Some((&cage, levels, quality)), manifold)?;
    }
    let face_owner = op.face_owner(&cage)?;
    let op = Modifier::Subsurf(op);
    let mut out = nodes_geometry::lower_output(&engine, &surface)?;
    stack_geometry::edges(&mut out)?;

    let key = |a: u32, b: u32| (a.min(b), a.max(b));
    let mut split: HashSet<_> = mesh.edges.iter().zip(seams).filter_map(|(&[a,b],&seam)|
        seam.then(||key(a as u32,b as u32))).collect();
    if !split.is_empty() {
        let mut refined:Option<(Vec<u32>,Vec<u32>)>=None;
        let mut verts = mesh.positions.len();
        for _ in 0..levels {
            let (idx,offsets)=refined.as_ref().map_or((cage.topology.indices.as_slice(),cage.topology.face_offsets.as_slice()),
                |(i,o)|(i.as_slice(),o.as_slice()));
            let (edges, next, next_offsets, count) = corner_uv::subsurf_step_topology(verts,idx,offsets);
            let mut next_seams = HashSet::with_capacity(split.len() * 2);
            for (i,(a,b)) in edges.into_iter().enumerate() {
                if split.contains(&key(a,b)) {
                    let center = (verts+i) as u32;
                    next_seams.insert(key(a,center));
                    next_seams.insert(key(center,b));
                }
            }
            split = next_seams;
            refined = Some((next,next_offsets));
            verts = count;
        }
    }
    let seams = out.edges.iter().map(|&[a,b]|split.contains(&key(a as u32,b as u32))).collect();
    let mut corner_owner = vec![None;out.corner_verts.len()];
    for (ends,&f) in out.face_offsets.windows(2).zip(&face_owner) {
        let key=f as usize;
        let source = mesh.face_offsets[key] as usize..mesh.face_offsets[key+1] as usize;
        for c in ends[0] as usize..ends[1] as usize {
            let vert=out.corner_verts[c];
            if (vert as usize)<mesh.positions.len() {
                corner_owner[c]=source.clone().find(|&i|mesh.corner_verts[i]==vert);
            }
        }
    }
    let weights = if weights.is_empty() {Vec::new()}else{
        let values:Vec<_>=weights.iter().map(|&w|[w]).collect();
        corner_uv::remap_points(&op,&cage,&surface,&values)?.into_iter().map(|[w]|w).collect()
    };
    Ok(UnwrapSurface {mesh:out,face_owner,corner_owner,seams,weights})
}

use std::sync::atomic::{AtomicBool, Ordering};

use ba_blend::mesh::{CustomNormals, Mesh, MeshDomain};
use super::mesh_nodes::{Data,Domain,Geo,Storage};

static ENABLED: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_enabled(enable: bool) -> bool { ENABLED.swap(enable, Ordering::Relaxed) }
pub(super) fn enabled() -> bool { ENABLED.load(Ordering::Relaxed) }

fn permutation(len: usize, seed: usize) -> Vec<usize> {
    const MODULUS: u64 = 2_147_483_647;
    const RANGE: u64 = MODULUS - 1;
    let mut rng = (seed as u64 % MODULUS).max(1);
    let mut next = || { rng = (rng*16_807) % MODULUS; rng-1 };
    let mut uniform = |width: usize| -> usize {
        let width = width as u64;
        if width > RANGE {
            let max = (RANGE as u128).pow(2);
            let scale = max / u128::from(width);
            loop {
                let r = u128::from(next()) * u128::from(RANGE) + u128::from(next());
                if r < scale * u128::from(width) { return (r/scale) as usize; }
            }
        }
        let scale = RANGE/width;
        loop {
            let r = next();
            if r < scale*width { return (r/scale) as usize; }
        }
    };
    let mut order: Vec<_> = (0..len).collect();
    // The reference Linux build uses libstdc++'s minstd_rand0 and
    // std::shuffle, which batches two draws when both ranges fit.
    if len > 1 && RANGE / len as u64 >= len as u64 {
        let mut i = 1;
        if len.is_multiple_of(2) { order.swap(i,uniform(2)); i += 1; }
        while i < len {
            let j = uniform((i+1)*(i+2));
            order.swap(i,j/(i+2));
            order.swap(i+1,j%(i+2));
            i += 2;
        }
    } else {
        for i in 1..len { order.swap(i,uniform(i+1)); }
    }
    order
}

struct Permutations {
    // All maps gather from old rows into new order.
    point: Vec<usize>, edge: Vec<usize>, face: Vec<usize>, corner: Vec<usize>,
}

fn gather<T: Clone, R: std::ops::Deref<Target = [T]> + FromIterator<T>>(rows: &mut R, p: &[usize]) {
    if !rows.is_empty() && rows.len() == p.len() { *rows = p.iter().map(|&i| rows[i].clone()).collect(); }
}

fn mesh_columns<E, I>(
    positions: &mut Vec<[f32; 3]>, edges: &mut E, corner_verts: &mut I, corner_edges: &mut I, offsets: &mut I,
) -> Permutations
where
    E: std::ops::DerefMut<Target = [[i32; 2]]> + FromIterator<[i32; 2]>,
    I: std::ops::DerefMut<Target = [i32]> + FromIterator<i32> + From<Vec<i32>>,
{
    let seed = positions.len();
    let points = permutation(seed,seed);
    let es = permutation(edges.len(),seed);
    let invert = |p: &[usize]| {
        let mut map = vec![0;p.len()];
        for (i,&j) in p.iter().enumerate() { map[j]=i; }
        map
    };
    let fs = invert(&permutation(offsets.len().saturating_sub(1),seed));
    let mut corners = Vec::with_capacity(corner_verts.len());
    if !fs.is_empty() {
        let mut out = Vec::with_capacity(offsets.len());
        out.push(0);
        for &i in &fs {
            corners.extend(offsets[i] as usize..offsets[i+1] as usize);
            out.push(corners.len() as i32);
        }
        *offsets = out.into();
    }
    // The source treats the shuffled arrays as new-by-old maps.
    let point = invert(&points);
    let edge = invert(&es);
    gather(positions,&point);
    gather(edges,&edge);
    gather(corner_verts,&corners);
    gather(corner_edges,&corners);
    for i in edges.iter_mut().flatten().chain(corner_verts.iter_mut()) { *i = points[*i as usize] as i32; }
    for i in corner_edges.iter_mut() { *i = es[*i as usize] as i32; }
    Permutations { point, edge, face:fs, corner:corners }
}

pub(super) fn mesh(mesh: &mut Mesh, face_strength: Option<&mut Vec<i32>>) {
    if !enabled() { return; }
    let p = mesh_columns(mesh.positions.make_mut(),&mut mesh.edges,&mut mesh.corner_verts,&mut mesh.corner_edges,&mut mesh.face_offsets);
    let domain = |d| -> &[usize] {
        match d {
            MeshDomain::Point => &p.point, MeshDomain::Edge => &p.edge,
            MeshDomain::Face => &p.face, MeshDomain::Corner => &p.corner,
            MeshDomain::Other => &[],
        }
    };
    if mesh.weights.len() == p.point.len() {
        mesh.weights = p.point.iter().map(|&i| &mesh.weights[i]).collect();
    }
    gather(&mut mesh.normals,&p.point);
    gather(&mut mesh.crease_vertices,&p.point);
    gather(&mut mesh.crease_edges,&p.edge);
    gather(&mut mesh.sharp_edge,&p.edge);
    gather(&mut mesh.sharp_face,&p.face);
    gather(&mut mesh.material_indices,&p.face);
    if let Some(strength) = face_strength { gather(strength,&p.face); }
    if let Some(normals) = &mut mesh.custom_normals {
        match normals {
            CustomNormals::Float(d,v) => gather(v,domain(*d)),
            CustomNormals::Encoded(d,v) => gather(v,domain(*d)),
        }
    }
    for color in &mut mesh.colors { gather(&mut color.values,domain(color.domain)); }
    for layer in &mut mesh.layers { *layer = layer.gather(domain(layer.domain)); }
    let gather_uv = |uv: &mut std::sync::Arc<Vec<[f32; 2]>>, order: &[usize]| {
        if !uv.is_empty() && uv.len() == order.len() {
            *uv = order.iter().map(|&i| uv[i]).collect::<Vec<_>>().into();
        }
    };
    for attr in mesh.uv_maps.iter_mut().chain(&mut mesh.float2_attributes) { gather_uv(&mut attr.values,domain(attr.domain)); }
    gather_uv(&mut mesh.uvs,&p.corner);
}

pub(super) fn geometry(geo: &mut Geo) {
    if geo.curves.is_none() && !geo.cloud && geo.instances.is_none() && geo.volume.is_none() {
        let p = mesh_columns(&mut geo.positions,&mut geo.edges,&mut geo.corner_verts,&mut geo.corner_edges,&mut geo.face_offsets);
        gather(&mut geo.weights,&p.point);
        for attr in &mut geo.attrs {
            if attr.storage == Storage::Single { continue; }
            let order = match attr.domain { Domain::Point=>&p.point,Domain::Edge=>&p.edge,Domain::Face=>&p.face,Domain::Corner=>&p.corner };
            match &mut attr.data {
                Data::Bool(v) => gather(v,order), Data::Int(v)=>gather(v,order), Data::Float(v)=>gather(v,order),
                Data::Vector(v)=>gather(v,order), Data::Matrix(v)=>gather(v,order),
            }
        }
        geo.source = false;
    }
    for inner in &mut geo.components { geometry(std::rc::Rc::make_mut(inner)); }
}

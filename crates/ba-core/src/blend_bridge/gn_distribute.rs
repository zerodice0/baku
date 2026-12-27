//! Distribute Points on Faces: the corner-triangle sampling, Poisson
//! elimination and attribute propagation of
//! `node_geo_distribute_points_on_faces.cc`.

use super::mesh_nodes::{self, Attr, Data, Domain, Geo, Kind, Storage};
use super::node_noise;
use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;

pub(super) struct Rng {
    x: u64,
}

impl Rng {
    pub(super) fn new(seed: u32) -> Self {
        Self {
            x: ((seed as u64) << 16) | 0x330E,
        }
    }

    fn step(&mut self) {
        self.x = (0x5DEECE66Du64.wrapping_mul(self.x).wrapping_add(0xB)) & 0x0000_FFFF_FFFF_FFFF;
    }

    pub(super) fn skip(&mut self, mut n: usize) {
        if n < 16 {
            for _ in 0..n { self.step(); }
            return;
        }
        let (mut factor, mut offset) = (0x5DEECE66Du64, 0xBu64);
        while n != 0 {
            if n & 1 != 0 { self.x = self.x.wrapping_mul(factor).wrapping_add(offset); }
            offset = offset.wrapping_mul(factor.wrapping_add(1));
            factor = factor.wrapping_mul(factor);
            n >>= 1;
        }
        self.x &= 0x0000_FFFF_FFFF_FFFF;
    }

    pub(super) fn get_float(&mut self) -> f32 {
        self.step();
        let value = (self.x >> 17) as i32 as u32;
        value as f32 / 0x8000_0000u32 as f32
    }

    pub(super) fn round_probabilistic(&mut self, x: f32) -> i32 {
        let fract = x - x.floor();
        let round_up = fract > self.get_float();
        x as i32 + i32::from(round_up)
    }

    pub(super) fn barycentric(&mut self) -> [f32; 3] {
        let mut rand1 = self.get_float();
        let mut rand2 = self.get_float();
        if rand1 + rand2 > 1.0f32 {
            rand1 = 1.0f32 - rand1;
            rand2 = 1.0f32 - rand2;
        }
        [rand1, rand2, 1.0f32 - rand1 - rand2]
    }
}

/// Triangle corners of a mesh, as `Mesh::corner_tris` caches them.
pub(super) fn corner_tris(geo: &Geo) -> Result<Vec<[usize; 3]>> {
    let mut out = Vec::new();
    let mut local = Vec::new();
    for face in 0..geo.face_count() {
        let range = geo.face(face);
        let count = range.len();
        let point = |i: usize| geo.positions[geo.corner_verts[range.start + i] as usize];
        if !super::geometry::corner_tris::corner_tris(count, point, &mut local) {
            bail!("unsupported face triangulation");
        }
        for tri in &local {
            out.push([
                range.start + tri[0],
                range.start + tri[1],
                range.start + tri[2],
            ]);
        }
    }
    Ok(out)
}

/// Same as `corner_tris`, paired with the face each triangle belongs to.
pub(super) fn corner_tris_with_faces(geo: &Geo) -> Result<(Vec<[usize; 3]>, Vec<usize>)> {
    let mut out = Vec::new();
    let mut faces = Vec::new();
    let mut local = Vec::new();
    for face in 0..geo.face_count() {
        let range = geo.face(face);
        let count = range.len();
        let point = |i: usize| geo.positions[geo.corner_verts[range.start + i] as usize];
        if !super::geometry::corner_tris::corner_tris(count, point, &mut local) {
            bail!("unsupported face triangulation");
        }
        for tri in &local {
            out.push([
                range.start + tri[0],
                range.start + tri[1],
                range.start + tri[2],
            ]);
            faces.push(face);
        }
    }
    Ok((out, faces))
}

fn area_tri_v3(v1: [f32; 3], v2: [f32; 3], v3: [f32; 3]) -> f32 {
    let n1 = [v1[0] - v2[0], v1[1] - v2[1], v1[2] - v2[2]];
    let n2 = [v2[0] - v3[0], v2[1] - v3[1], v2[2] - v3[2]];
    let n = [
        n1[1] * n2[2] - n1[2] * n2[1],
        n1[2] * n2[0] - n1[0] * n2[2],
        n1[0] * n2[1] - n1[1] * n2[0],
    ];
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    len * 0.5
}

fn mix3_vec(w: [f32; 3], v0: [f32; 3], v1: [f32; 3], v2: [f32; 3]) -> [f32; 3] {
    let mut out = [0.0f32; 3];
    for k in 0..3 {
        out[k] = w[0] * v0[k] + w[1] * v1[k] + w[2] * v2[k];
    }
    out
}

fn round_i32(x: f32) -> i32 {
    // C++ `std::round`: halfway cases away from zero.
    if x >= 0.0 {
        (x + 0.5).floor() as i32
    } else {
        (x - 0.5).ceil() as i32
    }
}

pub(super) struct PointSample {
    positions: Vec<[f32; 3]>,
    ids: Vec<i32>,
    bary: Vec<[f32; 3]>,
    tri: Vec<usize>,
    triangles: Vec<[usize; 3]>,
    faces: Vec<usize>,
}

/// `calc_tri_point_offsets`, `sample_bary_coords`, Poisson elimination.
pub(super) fn sample_points(
    geo: &Geo,
    densities: Option<&[f32]>,
    constant_density: Option<f32>,
    seed: i32,
    poisson: Option<(f32, &[f32])>,
    normals: bool,
) -> Result<Option<PointSample>> {
    let (tris, tri_faces) = corner_tris_with_faces(geo)?;
    let mut offsets = Vec::with_capacity(tris.len()+1);
    offsets.push(0usize);
    let seed_u = seed as u32;
    for (tri_i, tri) in tris.iter().enumerate() {
        let density = match (densities, constant_density) {
            (Some(d), _) => (d[tri[0]] + d[tri[1]] + d[tri[2]]) / 3.0f32,
            (None, Some(d)) => d,
            _ => bail!("missing density"),
        };
        let area = area_tri_v3(
            geo.positions[geo.corner_verts[tri[0]] as usize],
            geo.positions[geo.corner_verts[tri[1]] as usize],
            geo.positions[geo.corner_verts[tri[2]] as usize],
        );
        let tri_seed = node_noise::hash2(tri_i as u32, seed_u);
        let mut rng = Rng::new(tri_seed);
        let n = rng.round_probabilistic(area * density).max(0) as usize;
        offsets.push(offsets.last().unwrap().checked_add(n).context("point count overflow")?);
    }
    let total = *offsets.last().unwrap();
    if total == 0 {
        return Ok(None);
    }
    let mut positions = vec![[0.0; 3]; total];
    let keep_rows = normals || poisson.is_some()
        || geo.attrs.iter().any(|attr| transfer_name(attr).is_some() && attr.storage != Storage::Single);
    let mut ids = vec![0; total];
    let mut bary = if keep_rows { vec![[0.0; 3]; total] } else { Vec::new() };
    let mut tri_indices = if keep_rows { vec![0usize; total] } else { Vec::new() };
    let mesh_positions = geo.positions.as_slice();
    let corners = geo.corner_verts.as_slice();
    let fill = |first: usize, pos: &mut [[f32; 3]], ids: &mut [i32], mut rows: Option<(&mut [[f32; 3]], &mut [usize])>| {
        let mut tri_i = offsets.partition_point(|&o| o <= first) - 1;
        let mut at = first;
        let end = first + pos.len();
        while at < end {
            let next = offsets[tri_i + 1].min(end);
            let [v0,v1,v2] = tris[tri_i].map(|c| mesh_positions[corners[c] as usize]);
            let mut rng = Rng::new(node_noise::hash2(tri_i as u32, seed_u));
            rng.skip(1 + 2 * (at - offsets[tri_i]));
            for i in at-first..next-first {
                let b = rng.barycentric();
                pos[i] = mix3_vec(b, v0, v1, v2);
                ids[i] = node_noise::hash2(node_noise::hash_float3(b), tri_i as u32) as i32;
                if let Some((bary, indices)) = &mut rows {
                    bary[i] = b;
                    indices[i] = tri_i;
                }
            }
            at = next;
            tri_i += 1;
        }
    };
    const BLOCK: usize = 4096;
    if total >= 16 * BLOCK {
        // Chunk scheduling does not alter the triangle's RNG stream.
        let outputs = positions.par_chunks_mut(BLOCK).zip(ids.par_chunks_mut(BLOCK));
        if keep_rows {
            outputs.zip(bary.par_chunks_mut(BLOCK).zip(tri_indices.par_chunks_mut(BLOCK)))
                .enumerate().for_each(|(i, ((pos, ids), rows))| fill(i * BLOCK, pos, ids, Some(rows)));
        } else {
            outputs.enumerate().for_each(|(i, (pos, ids))| fill(i * BLOCK, pos, ids, None));
        }
    } else {
        let rows = keep_rows.then_some((bary.as_mut_slice(), tri_indices.as_mut_slice()));
        fill(0, &mut positions, &mut ids, rows);
    }
    if let Some((min_dist, density_factors)) = poisson {
        let mut elim = vec![false; positions.len()];
        if min_dist > 0.0 && let Some(tree) = super::nodes_mesh::PointTree::build(&positions) {
            let radius_sq = min_dist * min_dist;
            for (i, &point) in positions.iter().enumerate() {
                if !elim[i] {
                    tree.for_each_in_radius(point, radius_sq, |j| {
                        if i != j { elim[j] = true; }
                    });
                }
            }
        }
        for i in 0..positions.len() {
            if elim[i] {
                continue;
            }
            let tri = tris[tri_indices[i]];
            let b = bary[i];
            let v0 = density_factors[tri[0]];
            let v1 = density_factors[tri[1]];
            let v2 = density_factors[tri[2]];
            let probability = v0 * b[0] + v1 * b[1] + v2 * b[2];
            let hash = node_noise::hash_float_to_float3(b);
            if hash > probability {
                elim[i] = true;
            }
        }
        for i in (0..positions.len()).rev() {
            if elim[i] {
                positions.swap_remove(i);
                ids.swap_remove(i);
                bary.swap_remove(i);
                tri_indices.swap_remove(i);
            }
        }
        if positions.is_empty() {
            return Ok(None);
        }
    }
    Ok(Some(PointSample {
        positions,
        ids,
        bary,
        tri: tri_indices,
        triangles: tris,
        faces: tri_faces,
    }))
}

fn is_mesh_builtin(name: &str) -> bool {
    matches!(
        name,
        "position"
            | "material_index"
            | ".edge_verts"
            | ".corner_vert"
            | ".corner_edge"
            | "sharp_face"
            | "sharp_edge"
    )
}

fn transfer_name(attr: &Attr) -> Option<&str> {
    let name = attr.name.as_str();
    if attr.domain == Domain::Edge || is_mesh_builtin(name)
        || matches!(name, ".select_vert" | "id")
    {
        return None;
    }
    Some(if name == ".select_poly" { ".selection" } else { name })
}

pub(super) fn normal_domain(geo: &Geo) -> Result<u8> {
    if geo.face_count() == 0 {
        return Ok(0);
    }
    if let Some(attr) = geo.attr("custom_normal") {
        match attr.domain {
            Domain::Point => return Ok(0),
            Domain::Face => return Ok(1),
            Domain::Corner => return Ok(2),
            Domain::Edge => {}
        }
    }
    let all = |name: &str, domain: Domain, count: usize| -> Result<bool> {
        match geo.attr(name) {
            Some(Attr {
                domain: d,
                data: Data::Bool(v),
                ..
            }) if *d == domain => Ok(!v.is_empty() && v.iter().all(|&b| b)),
            Some(Attr {
                domain: d,
                data: Data::Bool(_),
                ..
            }) if *d == domain => Ok(false),
            Some(_) => bail!("unsupported sharpness attribute"),
            None => {
                let _ = count;
                Ok(false)
            }
        }
    };
    if all("sharp_face", Domain::Face, geo.face_count())? {
        return Ok(1);
    }
    if all("sharp_edge", Domain::Edge, geo.edges.len())? {
        return Ok(1);
    }
    let faces_any = match geo.attr("sharp_face") {
        Some(Attr {
            data: Data::Bool(v),
            ..
        }) => v.iter().any(|&b| b),
        _ => false,
    };
    let edges_any = match geo.attr("sharp_edge") {
        Some(Attr {
            data: Data::Bool(v),
            ..
        }) => v.iter().any(|&b| b),
        _ => false,
    };
    if !faces_any && !edges_any {
        Ok(0)
    } else {
        Ok(2)
    }
}

pub(super) fn build_cloud(
    mesh: &Geo, sample: PointSample, normal: Option<String>, rotation: Option<String>, legacy: bool,
) -> Result<Geo> {
    let n = sample.positions.len();
    let tris = &sample.triangles;
    let tri_faces = &sample.faces;
    let mut attrs = Vec::new();
    attrs.push(Attr {
        name: "radius".into(),
        domain: Domain::Point,
        data: Data::Float(vec![0.05; n]),
        storage: Storage::Single,
    });
    for attr in &mesh.attrs {
        let Some(dst_name) = transfer_name(attr) else { continue };
        if attr.storage == Storage::Single {
            let value = match attr.data.kind() {
                Kind::Bool => Data::Bool(vec![
                    match &attr.data {
                        Data::Bool(v) => v.first().copied().unwrap_or(false),
                        _ => false,
                    };
                    n
                ]),
                Kind::Int => Data::Int(vec![
                    match &attr.data {
                        Data::Int(v) => v.first().copied().unwrap_or(0),
                        _ => 0,
                    };
                    n
                ]),
                Kind::Float => Data::Float(vec![
                    match &attr.data {
                        Data::Float(v) => v.first().copied().unwrap_or(0.0),
                        _ => 0.0,
                    };
                    n
                ]),
                Kind::Vector => Data::Vector(vec![
                    match &attr.data {
                        Data::Vector(v) => v.first().copied().unwrap_or([0.0; 3]),
                        _ => [0.0; 3],
                    };
                    n
                ]),
                Kind::Matrix => Data::Matrix(vec![
                    match &attr.data {
                        Data::Matrix(v) => v.first().copied().unwrap_or_default(),
                        _ => glam::Mat4::IDENTITY,
                    };
                    n
                ]),
            };
            attrs.push(Attr {
                name: dst_name.to_owned(),
                domain: Domain::Point,
                data: value,
                storage: Storage::Single,
            });
            continue;
        }
        let domain = attr.domain;
        let corners = mesh.corner_verts.as_slice();
        let rows = || (0..n).into_par_iter().with_min_len(16_384).map(|i| {
            let triangle = sample.tri[i];
            let tri = tris[triangle];
            let ids = match domain {
                Domain::Point => tri.map(|j| corners[j] as usize),
                Domain::Corner => tri,
                Domain::Face => [tri_faces[triangle]; 3],
                Domain::Edge => unreachable!(),
            };
            (sample.bary[i], ids)
        });
        let data = match &attr.data {
            Data::Bool(v) => Data::Bool(rows().map(|(w, [a,b,c])|
                w[0]*f32::from(u8::from(v[a])) + w[1]*f32::from(u8::from(v[b])) + w[2]*f32::from(u8::from(v[c])) >= 0.5).collect()),
            Data::Int(v) => Data::Int(rows().map(|(w, [a,b,c])|
                round_i32(w[0]*v[a] as f32 + w[1]*v[b] as f32 + w[2]*v[c] as f32)).collect()),
            Data::Float(v) => Data::Float(rows().map(|(w, [a,b,c])| w[0]*v[a] + w[1]*v[b] + w[2]*v[c]).collect()),
            Data::Vector(v) => Data::Vector(rows().map(|(w, [a,b,c])| mix3_vec(w, v[a], v[b], v[c])).collect()),
            Data::Matrix(v) => Data::Matrix(rows().map(|(w, [a,b,c])|
                mesh_nodes::mix_matrices([v[a],v[b],v[c]].into_iter().zip(w))).collect()),
        };
        attrs.push(Attr {
            name: dst_name.to_owned(),
            domain: Domain::Point,
            data,
            storage: Storage::Array,
        });
    }
    attrs.push(Attr {
        name: "id".into(),
        domain: Domain::Point,
        data: Data::Int(sample.ids),
        storage: Storage::Array,
    });
    if normal.is_some() || rotation.is_some() {
        use super::nodes_mesh::{gn_field_ops::rotation_angles, gn_normals};
        use glam::Vec3;
        let normals = if legacy {
            sample.tri.iter().map(|&tri_i| {
                let [a, b, c] = tris[tri_i].map(|corner| Vec3::from_array(mesh.positions[mesh.corner_verts[corner] as usize]));
                (b - a).cross(c - a).normalize_or_zero().to_array()
            }).collect::<Vec<_>>()
        } else {
            let domain = normal_domain(mesh)?;
            let custom = mesh.attr("custom_normal").is_some();
            let values = match (domain, custom) {
                (0, false) => mesh.vert_normals(),
                (1, false) => mesh.face_normals(),
                (0, true) => gn_normals::custom_values(mesh, Domain::Point)?,
                (1, true) => gn_normals::custom_values(mesh, Domain::Face)?,
                (_, true) => gn_normals::custom_values(mesh, Domain::Corner)?,
                (_, false) => gn_normals::auto_corners(mesh)?,
            };
            sample.tri.iter().zip(&sample.bary).map(|(&tri_i, &b)| {
                if domain == 1 { return values[tri_faces[tri_i]]; }
                let row = |corner| values[if domain == 0 { mesh.corner_verts[corner] as usize } else { corner }];
                let [v0, v1, v2] = tris[tri_i].map(row);
                mesh_nodes::normalize(mix3_vec(b, v0, v1, v2))
            }).collect()
        };
        if let Some(name) = rotation {
            // Blender tracks -Z with +Y as the up axis.
            let rotations = normals.iter().map(|&n| rotation_angles(
                super::particle_geometry::vec_to_quat(Vec3::from_array(n), 5, 1).normalize(),
            )).collect();
            attrs.push(Attr { name, domain: Domain::Point, data: Data::Vector(rotations), storage: Storage::Array });
        }
        if let Some(name) = normal {
            attrs.push(Attr { name, domain: Domain::Point, data: Data::Vector(normals), storage: Storage::Array });
        }
    }
    Ok(Geo {
        positions: sample.positions,
        cloud: true,
        attrs,
        complete: true,
        ..Geo::default()
    })
}

pub(super) fn ensure_mesh(geo: &Geo) -> Result<()> {
    ensure!(
        geo.instances.is_none() && !geo.cloud,
        "unsupported distribute input"
    );
    Ok(())
}

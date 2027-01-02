use super::{
    Handle, MeshAttributeDomain as Domain, MeshAttributeType as Type, MeshAttributeValues,
    NativeEngine, Result, ShimError, edit::Key,
};
use crate::bmesh::attrs::AttrElem;
use ba_blend::mesh::{CustomNormals, Mesh, MeshDomain, face_normal};
use bevy_mikktspace::{Geometry, TangentSpace};
use glam::{Mat4, Vec3};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub(super) mod animation;
pub use animation::flip_side;
mod camera;
mod curves;
mod legacy;
mod object;
mod rig;
pub(in crate::dom) use legacy::curve_texspace;
pub use rig::axis_roll as api_axis_roll;

fn invalid(error: impl std::fmt::Display) -> ShimError {
    ShimError::invalid(error.to_string())
}

fn faces(mesh: &Mesh) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    mesh.face_offsets
        .windows(2)
        .map(|p| p[0] as usize..p[1] as usize)
}

/// One face of `count` corners as Blender tessellates it, as local corner
/// triples in `out`; `false` when the polygon exceeds the tessellation work limit.
pub fn api_face_triangles(count: usize, point: &dyn Fn(usize) -> [f32; 3], out: &mut Vec<[usize; 3]>) -> bool {
    crate::blend_bridge::apimesh_corner_tris(count, point, out)
}

pub fn api_mesh_triangles(mesh: &Mesh) -> Result<Vec<([usize; 3], usize)>> {
    let mut output = Vec::with_capacity(
        mesh.corner_verts
            .len()
            .saturating_sub(mesh.face_count() * 2),
    );
    let mut scratch = Vec::new();
    for (f, range) in faces(mesh).enumerate() {
        scratch.clear();
        let point = |c: usize| mesh.positions[mesh.corner_verts[range.start + c] as usize];
        if !crate::blend_bridge::apimesh_corner_tris(range.len(), &point, &mut scratch) {
            return Err(ShimError::range("polygon tessellation work limit exceeded"));
        }
        output.extend(scratch.iter().map(|tri| (tri.map(|c| c + range.start), f)));
    }
    Ok(output)
}

fn decoded_corner_normals(mesh: &Mesh) -> Result<Vec<[f32; 3]>> {
    if let Some(CustomNormals::Encoded(MeshDomain::Corner, pairs)) = &mesh.custom_normals
        && let Some(values) = mesh.decode_corner_normal_pairs(pairs).map_err(invalid)?
    {
        return Ok(values);
    }
    mesh.auto_corner_normals().map_err(invalid)
}

pub fn api_mesh_normals(mesh: &Mesh, domain: &str) -> Result<Vec<[f32; 3]>> {
    let normalized = |n: Vec3| n.normalize_or_zero().to_array();
    match domain {
        "POINT" => match &mesh.custom_normals {
            Some(c @ CustomNormals::Float(MeshDomain::Corner, _)) => {
                ba_blend::mesh::vertex_normals(
                    &mesh.positions,
                    &mesh.corner_verts,
                    &mesh.face_offsets,
                    Some(c),
                )
                .map_err(invalid)
            }
            Some(CustomNormals::Encoded(MeshDomain::Corner, _)) => {
                let custom = CustomNormals::Float(
                    MeshDomain::Corner,
                    decoded_corner_normals(mesh)?,
                );
                ba_blend::mesh::vertex_normals(
                    &mesh.positions,
                    &mesh.corner_verts,
                    &mesh.face_offsets,
                    Some(&custom),
                )
                .map_err(invalid)
            }
            _ => Ok(mesh.normals.to_vec()),
        },
        "FACE" => match &mesh.custom_normals {
            Some(CustomNormals::Float(MeshDomain::Face, values)) => Ok(values.clone()),
            Some(CustomNormals::Float(MeshDomain::Point, values)) => Ok(faces(mesh)
                .map(|r| {
                    normalized(
                        mesh.corner_verts[r]
                            .iter()
                            .map(|&i| Vec3::from_array(values[i as usize]))
                            .sum(),
                    )
                })
                .collect()),
            Some(CustomNormals::Float(MeshDomain::Corner, values)) => Ok(faces(mesh)
                .map(|r| normalized(values[r].iter().copied().map(Vec3::from_array).sum()))
                .collect()),
            Some(CustomNormals::Encoded(MeshDomain::Corner, _)) => {
                let corners = decoded_corner_normals(mesh)?;
                Ok(faces(mesh)
                    .map(|r| normalized(corners[r].iter().copied().map(Vec3::from_array).sum()))
                    .collect())
            }
            _ => faces(mesh)
                .map(|r| face_normal(&mesh.positions, &mesh.corner_verts[r]).map_err(invalid))
                .collect(),
        },
        "CORNER" if mesh.corner_verts.is_empty() => Ok(Vec::new()),
        "CORNER" => match normals_domain(mesh) {
            "POINT" => Ok(mesh
                .corner_verts
                .iter()
                .map(|&v| mesh.normals[v as usize])
                .collect()),
            "FACE" => {
                let values = api_mesh_normals(mesh, "FACE")?;
                Ok(faces(mesh)
                    .zip(values)
                    .flat_map(|(r, n)| std::iter::repeat_n(n, r.len()))
                    .collect())
            }
            _ => match &mesh.custom_normals {
                Some(CustomNormals::Float(MeshDomain::Corner, values)) => Ok(values.clone()),
                _ => decoded_corner_normals(mesh),
            },
        },
        _ => Err(ShimError::value("invalid mesh normals domain")),
    }
}

pub fn normals_domain(mesh: &Mesh) -> &'static str {
    if mesh.face_count() == 0 {
        return "POINT";
    }
    let domain = match &mesh.custom_normals {
        Some(CustomNormals::Float(d, _) | CustomNormals::Encoded(d, _)) => Some(d),
        None => None,
    };
    match domain {
        Some(MeshDomain::Point) => "POINT",
        Some(MeshDomain::Face) => "FACE",
        Some(MeshDomain::Corner) => "CORNER",
        _ if (!mesh.sharp_face.is_empty() && mesh.sharp_face.iter().all(|&v| v))
            || (!mesh.sharp_edge.is_empty() && mesh.sharp_edge.iter().all(|&v| v)) =>
        {
            "FACE"
        }
        _ if mesh.sharp_face.iter().chain(&mesh.sharp_edge).any(|&v| v) => "CORNER",
        _ => "POINT",
    }
}

pub fn texture_space(positions: &[[f32; 3]]) -> ([f32; 3], [f32; 3]) {
    let Some(&first) = positions.first() else {
        return ([0.; 3], [1.; 3]);
    };
    let (lo, hi) = positions[1..].iter().fold(
        (Vec3::from_array(first), Vec3::from_array(first)),
        |(lo, hi), &p| {
            let p = Vec3::from_array(p);
            (lo.min(p), hi.max(p))
        },
    );
    (
        ((lo + hi) * 0.5).to_array(),
        ((hi - lo) * 0.5)
            .to_array()
            .map(|x| if x == 0. { 1. } else { x.max(1e-5) }),
    )
}

struct MeshTangents<'a> {
    positions: &'a [[f32; 3]],
    face_offsets: &'a [u32],
    corners: &'a [u32],
    uv: &'a [[f32; 2]],
    normals: &'a [[f32; 3]],
    values: Vec<[f32; 4]>,
}
impl Geometry for MeshTangents<'_> {
    fn num_faces(&self) -> usize {
        self.face_offsets.len().saturating_sub(1)
    }
    fn num_vertices_of_face(&self, f: usize) -> usize {
        (self.face_offsets[f + 1] - self.face_offsets[f]) as usize
    }
    fn position(&self, f: usize, v: usize) -> [f32; 3] {
        self.positions[self.corners[self.face_offsets[f] as usize + v] as usize]
    }
    fn normal(&self, f: usize, v: usize) -> [f32; 3] {
        self.normals[self.face_offsets[f] as usize + v]
    }
    fn tex_coord(&self, f: usize, v: usize) -> [f32; 2] {
        self.uv[self.face_offsets[f] as usize + v]
    }
    fn set_tangent(&mut self, t: Option<TangentSpace>, f: usize, v: usize) {
        if let Some(t) = t {
            self.values[self.face_offsets[f] as usize + v] = t.tangent_encoded();
        }
    }
}

pub fn tangents(mesh: &Mesh, uv: &str) -> Result<Vec<[f32; 4]>> {
    let uv = mesh.uv_map(uv).ok_or_else(|| {
        ShimError::value(format!(
            "Tangent space computation needs a UV Map, {uv:?} not found, aborting"
        ))
    })?;
    corner_tangents(
        &mesh.positions,
        bytemuck::cast_slice(&mesh.face_offsets),
        bytemuck::cast_slice(&mesh.corner_verts),
        &api_mesh_normals(mesh, "CORNER")?,
        &uv.values,
    )
}

/// MikkTSpace tangents for a validated polygon mesh with one normal and UV per corner.
pub fn corner_tangents(
    positions: &[[f32; 3]],
    face_offsets: &[u32],
    corners: &[u32],
    normals: &[[f32; 3]],
    uv: &[[f32; 2]],
) -> Result<Vec<[f32; 4]>> {
    if face_offsets.windows(2).any(|face| face[1] - face[0] > 4) {
        return Err(ShimError::value(
            "Tangent space can only be computed for tris/quads",
        ));
    }
    // Corners MikkTSpace gives no tangent space keep Blender's default.
    let mut data = MeshTangents {
        positions, face_offsets, corners, uv, normals,
        values: vec![[1., 0., 0., -1.]; corners.len()],
    };
    bevy_mikktspace::generate_tangents(&mut data)
        .map_err(|_| ShimError::invalid("MikkTSpace tangent computation failed"))?;
    Ok(data.values)
}

fn uses(mesh: &Mesh) -> Vec<Vec<(usize, usize)>> {
    let mut by_edge = vec![Vec::new(); mesh.edges.len()];
    for (f, range) in faces(mesh).enumerate() {
        for c in range {
            by_edge[mesh.corner_edges[c] as usize].push((f, c));
        }
    }
    by_edge
}

pub fn smooth_groups(mesh: &Mesh, bitflags: bool, boundary_verts: bool) -> (Vec<i32>, usize) {
    let by_edge = uses(mesh);
    let is_boundary = |e: usize| {
        let u = &by_edge[e];
        mesh.sharp_edge.get(e) == Some(&true)
            || u.len() != 2
            || u.iter()
                .any(|&(f, _)| mesh.sharp_face.get(f) == Some(&true))
    };
    let mut group = vec![0i32; mesh.face_count()];
    let mut done = vec![false; mesh.face_count()];
    let mut stack = Vec::new();
    let mut pending = Vec::new();
    let mut total = 0;
    let mut vertex_flags = if bitflags && boundary_verts {
        vec![0u32; mesh.positions.len()]
    } else {
        Vec::new()
    };
    for seed in 0..mesh.face_count() {
        if done[seed] {
            continue;
        }
        stack.push(seed);
        pending.clear();
        done[seed] = true;
        let mut taken = 0u32;
        while let Some(f) = stack.pop() {
            pending.push(f);
            let corners = mesh.face_offsets[f] as usize..mesh.face_offsets[f + 1] as usize;
            for c in corners {
                let edge = mesh.corner_edges[c] as usize;
                let boundary = is_boundary(edge);
                if boundary {
                    if bitflags {
                        for &(other, _) in &by_edge[edge] {
                            taken |= group[other] as u32;
                        }
                    }
                    if !vertex_flags.is_empty() {
                        for &v in &mesh.edges[edge] {
                            taken |= vertex_flags[v as usize];
                        }
                    }
                } else {
                    for &(other, _) in &by_edge[edge] {
                        if !done[other] {
                            done[other] = true;
                            stack.push(other);
                        }
                    }
                }
            }
        }
        let id = if bitflags {
            let bit = taken.trailing_ones();
            if bit == 32 {
                0
            } else {
                total = total.max(bit as usize + 1);
                (1u32 << bit) as i32
            }
        } else {
            total += 1;
            total as i32
        };
        for &f in &pending {
            group[f] = id;
            if !vertex_flags.is_empty() {
                for c in mesh.face_offsets[f] as usize..mesh.face_offsets[f + 1] as usize {
                    let e = mesh.corner_edges[c] as usize;
                    if is_boundary(e) {
                        for &v in &mesh.edges[e] {
                            vertex_flags[v as usize] |= id as u32;
                        }
                    }
                }
            }
        }
    }
    if bitflags && group.contains(&0) {
        total += 1;
    }
    (group, total)
}

impl NativeEngine {
    pub fn api_mesh_compare(&self, a: Handle, b: Handle, threshold: f32) -> Result<&'static str> {
        let a_mesh = self.mesh_read(a)?;
        let b_mesh = self.mesh_read(b)?;
        for (a, b, message) in [
            (
                a_mesh.positions.len(),
                b_mesh.positions.len(),
                "The number of points is different",
            ),
            (
                a_mesh.edges.len(),
                b_mesh.edges.len(),
                "The number of edges is different",
            ),
            (
                a_mesh.corner_verts.len(),
                b_mesh.corner_verts.len(),
                "The number of corners is different",
            ),
            (
                a_mesh.face_count(),
                b_mesh.face_count(),
                "The number of faces is different",
            ),
        ] {
            if a != b {
                return Ok(message);
            }
        }
        let attrs = |h| -> Result<_> {
            Ok(self
                .mesh_attributes(h)?
                .into_iter()
                .map(|a| (a.name, (a.domain, a.data_type)))
                .collect::<std::collections::BTreeMap<_, _>>())
        };
        let (aa, ab) = (attrs(a)?, attrs(b)?);
        if aa.keys().ne(ab.keys()) {
            return Ok("The sets of attribute ids are different");
        }
        if aa != ab {
            return Ok("Some attributes with the same name have different types");
        }
        let (am, bm) = (self.bmesh_read(a)?, self.bmesh_read(b)?);
        Ok(compare_bmeshes(&am, &bm, threshold))
    }
}

/// Converts a checked mesh snapshot to the same representation used for ID comparison.
pub fn comparison_mesh(mesh: &Mesh) -> crate::bmesh::Mesh {
    let mut out = crate::bmesh::Mesh {
        positions: mesh
            .positions
            .iter()
            .copied()
            .map(Vec3::from_array)
            .collect(),
        edges: mesh
            .edges
            .iter()
            .map(|&[a, b]| [a.min(b) as usize, a.max(b) as usize])
            .collect(),
        faces: faces(mesh)
            .enumerate()
            .map(|(i, corners)| {
                let mut face =
                    crate::bmesh::Face::new(corners.clone().map(|c| mesh.corner_verts[c] as usize));
                face.smooth = mesh.sharp_face.get(i) != Some(&true);
                face.material = mesh
                    .material_indices
                    .get(i)
                    .copied()
                    .unwrap_or_default()
                    .max(0) as u32;
                if let Some(uv) = mesh.uv_maps.first() {
                    for (dst, c) in face.corners.iter_mut().zip(corners) {
                        if let Some(&value) = uv.values.get(c) {
                            dst.uv = glam::Vec2::from_array(value);
                        }
                    }
                }
                face
            })
            .collect(),
        ..Default::default()
    };
    if !mesh.sharp_edge.is_empty() {
        out.attrs
            .edge_attrs
            .push(crate::bmesh::attrs::EdgeDomainAttr {
                name: "sharp_edge".into(),
                data_type: 0,
                default: AttrElem::Bool(false),
                values: out
                    .edges
                    .iter()
                    .copied()
                    .zip(mesh.sharp_edge.iter().copied().map(AttrElem::Bool))
                    .collect(),
            });
    }
    for uv in &mesh.uv_maps {
        out.attrs
            .corner_attrs
            .push(crate::bmesh::attrs::CornerDomainAttr {
                name: uv.name.clone(),
                data_type: 6,
                default: AttrElem::Float2([0.; 2]),
                values: faces(mesh)
                    .map(|range| range.map(|c| AttrElem::Float2(uv.values[c])).collect())
                    .collect(),
            });
    }
    out
}

pub fn compare_bmeshes(
    am: &crate::bmesh::Mesh,
    bm: &crate::bmesh::Mesh,
    threshold: f32,
) -> &'static str {
    for (a, b, msg) in [
        (
            am.positions.len(),
            bm.positions.len(),
            "The number of points is different",
        ),
        (
            am.edges.len(),
            bm.edges.len(),
            "The number of edges is different",
        ),
        (
            am.faces.iter().map(|f| f.corners.len()).sum::<usize>(),
            bm.faces.iter().map(|f| f.corners.len()).sum(),
            "The number of corners is different",
        ),
        (
            am.faces.len(),
            bm.faces.len(),
            "The number of faces is different",
        ),
    ] {
        if a != b {
            return msg;
        }
    }
    let schema = |m: &crate::bmesh::Mesh| {
        let mut result = BTreeMap::new();
        for (domain, layers) in [(0, &m.attrs.point_attrs), (2, &m.attrs.face_attrs)] {
            result.extend(
                layers
                    .iter()
                    .map(|a| (a.name.clone(), (domain, a.data_type))),
            );
        }
        result.extend(
            m.attrs
                .edge_attrs
                .iter()
                .map(|a| (a.name.clone(), (1, a.data_type))),
        );
        result.extend(
            m.attrs
                .corner_attrs
                .iter()
                .map(|a| (a.name.clone(), (3, a.data_type))),
        );
        result
    };
    let (a, b) = (schema(am), schema(bm));
    if a.keys().ne(b.keys()) {
        return "The sets of attribute ids are different";
    }
    if a != b {
        return "Some attributes with the same name have different types";
    }
    let near = |a: f32, b: f32| (a - b).abs() <= threshold * a.abs().max(b.abs()).max(1.);
    let same = |x: AttrElem, y: AttrElem| match (x, y) {
        (AttrElem::Float(x), AttrElem::Float(y)) => near(x, y),
        (AttrElem::Float2(x), AttrElem::Float2(y)) => x.into_iter().zip(y).all(|(x, y)| near(x, y)),
        (AttrElem::Float3(x), AttrElem::Float3(y)) => x.into_iter().zip(y).all(|(x, y)| near(x, y)),
        (AttrElem::ColorFloat(x), AttrElem::ColorFloat(y)) => {
            x.into_iter().zip(y).all(|(x, y)| near(x, y))
        }
        _ => x == y,
    };
    let ordered = |mesh: &crate::bmesh::Mesh| {
        let mut ids: Vec<_> = (0..mesh.positions.len()).collect();
        ids.sort_by(|&x, &y| {
            mesh.positions[x]
                .to_array()
                .iter()
                .zip(mesh.positions[y].to_array())
                .map(|(a, b)| a.total_cmp(&b))
                .find(|o| !o.is_eq())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        ids
    };
    let near_vec = |a: Vec3, b: Vec3| {
        a.to_array()
            .into_iter()
            .zip(b.to_array())
            .all(|(a, b)| near(a, b))
    };
    let (va, vb) = if am
        .positions
        .iter()
        .zip(&bm.positions)
        .all(|(&a, &b)| near_vec(a, b))
    {
        (
            (0..am.positions.len()).collect(),
            (0..bm.positions.len()).collect(),
        )
    } else {
        (ordered(am), ordered(bm))
    };
    let mut map = vec![0; va.len()];
    for (&a, &b) in va.iter().zip(&vb) {
        if !near_vec(am.positions[a], bm.positions[b]) {
            return "Some values of the point attributes are different";
        }
        map[a] = b;
    }
    let check = |a: &[crate::bmesh::attrs::DomainAttr],
                 b: &[crate::bmesh::attrs::DomainAttr],
                 remap: &[usize]| {
        a.iter().all(|a| {
            b.iter().find(|b| b.name == a.name).is_some_and(|b| {
                remap
                    .iter()
                    .enumerate()
                    .all(|(i, &j)| same(a.values[i], b.values[j]))
            })
        })
    };
    if !check(&am.attrs.point_attrs, &bm.attrs.point_attrs, &map) {
        return "Some values of the point attributes are different";
    }
    let edge = |a: usize, b: usize| [a.min(b), a.max(b)];
    let edges: BTreeSet<_> = bm.edges.iter().map(|&[a, b]| edge(a, b)).collect();
    for &[a, b] in &am.edges {
        let dst = edge(map[a], map[b]);
        if !edges.contains(&dst) {
            return "The edge topology is different";
        }
        for layer in &am.attrs.edge_attrs {
            let other = bm.attrs.edge_attrs.iter().find(|b| b.name == layer.name);
            if !other.is_some_and(|other| {
                same(
                    *layer.values.get(&edge(a, b)).unwrap_or(&layer.default),
                    *other.values.get(&dst).unwrap_or(&other.default),
                )
            }) {
                return "Some values of the edge attributes are different";
            }
        }
    }
    let mut unmatched: HashMap<Vec<usize>, Vec<(usize, usize)>> = HashMap::new();
    let rotate = |v: &mut Vec<usize>| {
        let start = v
            .iter()
            .enumerate()
            .min_by_key(|(_, v)| *v)
            .map_or(0, |(i, _)| i);
        v.rotate_left(start);
        start
    };
    for (i, face) in bm.faces.iter().enumerate().rev() {
        let mut v = face.corners.iter().map(|c| c.vertex).collect();
        let start = rotate(&mut v);
        unmatched.entry(v).or_default().push((i, start));
    }
    let mut fm = Vec::with_capacity(am.faces.len());
    let mut reordered = map.iter().enumerate().any(|(i, &j)| i != j);
    for (i, face) in am.faces.iter().enumerate() {
        let mut v = face.corners.iter().map(|c| map[c.vertex]).collect();
        let start = rotate(&mut v);
        let Some((j, offset)) = unmatched.get_mut(&v).and_then(Vec::pop) else {
            return "The face topology is different";
        };
        reordered |= i != j || start != offset;
        fm.push(j);
        let other = &bm.faces[j];
        if face.smooth != other.smooth || face.material != other.material {
            return "Some values of the face attributes are different";
        }
        let pairs = (0..v.len()).map(|n| ((n + start) % v.len(), (n + offset) % v.len()));
        for (a, b) in pairs {
            let (ua, ub) = (face.corners[a].uv, other.corners[b].uv);
            if !near(ua.x, ub.x)
                || !near(ua.y, ub.y)
                || am.attrs.corner_attrs.iter().any(|aa| {
                    bm.attrs
                        .corner_attrs
                        .iter()
                        .find(|bb| bb.name == aa.name)
                        .is_none_or(|bb| !same(aa.values[i][a], bb.values[j][b]))
                })
            {
                return "Some values of the corner attributes are different";
            }
        }
    }
    if !check(&am.attrs.face_attrs, &bm.attrs.face_attrs, &fm) {
        return "Some values of the face attributes are different";
    }
    if reordered {
        "The geometries are the same up to a change of indices"
    } else {
        "Same"
    }
}

impl NativeEngine {
    pub fn api_mesh_undeformed(&self, h: Handle, index: usize) -> Result<[f32; 3]> {
        let v = self.value(h)?;
        let pos = self
            .mesh_read(h)?
            .positions
            .get(index)
            .copied()
            .ok_or_else(|| ShimError::range("vertex index"))?;
        let Some(layer) = v.array("vert_data.layers").find(|v| v.int("type") == 14) else {
            return Ok(pos);
        };
        let bytes = layer
            .data("data")
            .and_then(|b| b.get(index * 12..index * 12 + 12))
            .ok_or_else(|| ShimError::invalid("ORCO data is shorter than the positions"))?;
        let tex = v
            .follow("texcomesh")
            .map_or(h, |v| self.handle(Key::id(v.old())).unwrap_or(h));
        let (_, loc, size) = self.api_mesh_texspace(tex)?;
        let endian = v.header().endian;
        Ok(std::array::from_fn(|i| {
            loc[i] + endian.f32(bytes[4 * i..4 * i + 4].try_into().unwrap()) * size[i]
        }))
    }

    pub fn api_mesh_selection(&self, h: Handle) -> Result<[usize; 3]> {
        let mesh = self.value(h)?.old();
        if !self
            .document()
            .ids("OB")
            .any(|ob| ob.ptr("data") == mesh && ob.int("mode") & 1 != 0)
        {
            return Ok([0; 3]);
        }
        let mut count = [0; 3];
        for (i, collection) in ["vertices", "edges", "polygons"].into_iter().enumerate() {
            count[i] = self
                .foreach_get_ints(h, collection, "select", 1)?
                .into_iter()
                .filter(|&v| v != 0)
                .count();
        }
        Ok(count)
    }

    pub fn api_mesh_texspace(&self, h: Handle) -> Result<(bool, [f32; 3], [f32; 3])> {
        let value = self.value(h)?;
        let auto = value.int("texflag") & 1 != 0;
        let (location, size) = if auto {
            texture_space(&self.mesh_read(h)?.positions)
        } else {
            (value.floats("loc"), value.floats("size"))
        };
        Ok((auto, location, size))
    }

    pub fn api_mesh_set_texspace(
        &mut self,
        h: Handle,
        field: &str,
        values: [f32; 3],
    ) -> Result<()> {
        self.writable(h)?;
        let (auto, loc, size) = self.api_mesh_texspace(h)?;
        let key = Key::id(self.value(h)?.old());
        self.edit(|e| {
            if field == "auto_texspace" {
                if auto && values[0] == 0. {
                    e.floats(key, "loc", &loc)?;
                    e.floats(key, "size", &size)?;
                }
                return e.int(key, "texflag", i64::from(values[0] != 0.));
            }
            if auto {
                return Err(ShimError::read_only("automatic texture space is enabled"));
            }
            e.floats(
                key,
                if field == "texspace_location" {
                    "loc"
                } else {
                    "size"
                },
                &values,
            )
        })
    }

    pub fn api_mesh_set_custom_normals(
        &mut self,
        h: Handle,
        values: &[[f32; 3]],
        from_vertices: bool,
    ) -> Result<()> {
        let source = self.mesh_read(h)?;
        self.store_encoded_corner_normals(h, &source, values, from_vertices)
    }

    /// Encode normals on the mesh columns an importer has just written.
    pub fn mesh_set_import_normals(&mut self, h: Handle, values: &[[f32; 3]], from_vertices: bool) -> Result<()> {
        let phase = super::file_phase("mesh.normals");
        let source = self.document().mesh_for_normal_encoding(h.old())?;
        let result = self.store_encoded_corner_normals(h, &source, values, from_vertices);
        drop(phase);
        result
    }

    fn store_encoded_corner_normals(
        &mut self, h: Handle, source: &Mesh, values: &[[f32; 3]], from_vertices: bool,
    ) -> Result<()> {
        let (normals, sharp) = source
            .encode_corner_normals(values, from_vertices)
            .map_err(invalid)?;
        let values: Vec<_> = sharp.into_iter().map(i32::from).collect();
        self.transaction(|e| {
            e.mesh_set_packed_corner_normals(h, &normals)?;
            e.mesh_attribute_set(
                h,
                "sharp_edge",
                Domain::Edge,
                Type::Bool,
                MeshAttributeValues::Ints(&values),
            )
        })
    }

    pub fn api_mesh_sharp_from_angle(&mut self, h: Handle, angle: f32) -> Result<()> {
        let (edges, faces) = mesh_sharp_from_angle(&self.mesh_read(h)?, angle)?;
        self.transaction(|e| {
            for (name, domain, values) in [
                ("sharp_edge", Domain::Edge, edges),
                ("sharp_face", Domain::Face, faces),
            ] {
                if e.mesh_attributes(h)?.iter().any(|a| a.name == name) {
                    e.mesh_attribute_remove(h, name)?;
                }
                if !values.is_empty() {
                    let values: Vec<_> = values.into_iter().map(i32::from).collect();
                    e.mesh_attribute_set(
                        h,
                        name,
                        domain,
                        Type::Bool,
                        MeshAttributeValues::Ints(&values),
                    )?;
                }
            }
            Ok(())
        })
    }

    pub fn api_mesh_flip(&mut self, h: Handle, face: Option<usize>) -> Result<()> {
        let mut mesh = self.bmesh_read(h)?;
        if face.is_some_and(|f| f >= mesh.faces.len()) {
            return Err(ShimError::range("polygon index out of range"));
        }
        for (f, polygon) in mesh.faces.iter_mut().enumerate() {
            if face.is_some_and(|idx| f != idx) {
                continue;
            }
            polygon.corners[1..].reverse();
            for attr in &mut mesh.attrs.corner_attrs {
                attr.values[f][1..].reverse();
            }
        }
        self.bmesh_write(h, &mesh)
    }

    pub fn api_mesh_transform(&mut self, h: Handle, matrix: Mat4, keys: bool) -> Result<()> {
        let mesh = self.mesh_read(h)?;
        let transformed: Vec<_> = mesh
            .positions
            .iter()
            .flat_map(|&v| matrix.transform_point3(Vec3::from_array(v)).to_array())
            .collect();
        let key = self.value(h)?.ptr("key");
        self.transaction(|e| {
            e.foreach_set_floats(h, "vertices", "co", &transformed)?;
            if keys && key != 0 {
                let key = e.handle(Key::id(key))?;
                for block in e.collection_items(key, "key_blocks")? {
                    let points: Vec<_> = e
                        .key_block_points(block)?
                        .into_iter()
                        .flat_map(|v| matrix.transform_point3(Vec3::from_array(v)).to_array())
                        .collect();
                    e.key_block_set_points_flat(block, &points)?;
                }
            }
            Ok(())
        })
    }

    pub fn api_mesh_clear(&mut self, h: Handle) -> Result<()> {
        self.transaction(|e| {
            for a in e.mesh_attributes(h)? {
                if !matches!(
                    a.name.as_str(),
                    "position" | ".edge_verts" | ".corner_vert" | ".corner_edge"
                ) {
                    e.mesh_attribute_remove(h, &a.name)?;
                }
            }
            let me = e.value(h)?;
            let key = me.ptr("key");
            let old = me.old();
            let vdata = me
                .field("vdata")
                .is_some_and(|data| data.ptr("layers") != 0);
            let dvert = me.ptr("dvert");
            let groups: Vec<_> = me.list("vertex_group_names").map(|g| g.old()).collect();
            let fields: Vec<_> = [
                "key",
                "adt",
                "vertex_group_names.first",
                "vertex_group_names.last",
                "active_color_attribute",
                "default_color_attribute",
                "active_uv_map_attribute",
                "default_uv_map_attribute",
                "stencil_uv_map_attribute",
                "clone_uv_map_attribute",
            ]
            .into_iter()
            .filter(|name| me.ptr(name) != 0)
            .collect();
            if dvert != 0 || vdata {
                e.replace_mesh_weights(h, &[])?;
            }
            e.edit(|edit| {
                for field in fields {
                    edit.ptr(Key::id(old), field, 0)?;
                }
                for group in groups {
                    edit.delete(Key::data(old, group))?;
                }
                Ok(())
            })?;
            e.mesh_replace_dropping_attrs(h, &super::mesh::MeshGeometry::default())?;
            if key != 0 {
                e.edit(|edit| edit.ptr(Key::id(old), "key", key))?;
            }
            Ok(())
        })
    }

    pub fn api_mesh_split(&mut self, h: Handle) -> Result<()> {
        let source = self.mesh_read(h)?;
        let Some(split) = mesh_split_mapping(&source) else {
            return Ok(());
        };
        let mut mesh = self.bmesh_read(h)?;
        for v in split.vertex_sources {
            mesh.positions.push(mesh.positions[v]);
            if !mesh.attrs.vertex_weights.is_empty() {
                mesh.attrs
                    .vertex_weights
                    .push(mesh.attrs.vertex_weights[v].clone());
            }
            for attr in &mut mesh.attrs.point_attrs {
                attr.values.push(attr.values[v]);
            }
            for key in &mut mesh.attrs.shape_keys {
                key.deltas.push(key.deltas[v]);
            }
        }
        for attr in &mut mesh.attrs.edge_attrs {
            let attrs = &attr.values;
            let original = &mesh.edges;
            attr.values = split
                .edges
                .iter()
                .zip(&split.edge_sources)
                .filter_map(|(&dst, &src)| {
                    let [a, b] = original[src];
                    attrs.get(&[a.min(b), a.max(b)]).map(|&val| (dst, val))
                })
                .collect();
        }
        mesh.edges = split.edges;
        for (corner, vertex) in mesh
            .faces
            .iter_mut()
            .flat_map(|f| &mut f.corners)
            .zip(split.corner_verts)
        {
            corner.vertex = vertex;
        }
        self.bmesh_write(h, &mesh)
    }
}

pub fn mesh_sharp_from_angle(mesh: &Mesh, angle: f32) -> Result<(Vec<bool>, Vec<bool>)> {
    if angle <= 0. {
        return Ok((Vec::new(), vec![true; mesh.face_count()]));
    }
    if angle >= std::f32::consts::PI {
        return Ok((Vec::new(), Vec::new()));
    }
    let normals: Vec<_> = faces(mesh)
        .map(|r| {
            face_normal(&mesh.positions, &mesh.corner_verts[r])
                .map(Vec3::from_array)
                .map_err(invalid)
        })
        .collect::<Result<_>>()?;
    let threshold = angle.cos();
    let edges = uses(mesh)
        .into_iter()
        .map(|u| match u.as_slice() {
            [(a, ca), (b, cb)] => {
                mesh.corner_verts[*ca] == mesh.corner_verts[*cb]
                    || normals[*a].dot(normals[*b]) < threshold
            }
            [_, _, _, ..] => true,
            _ => false,
        })
        .collect();
    Ok((edges, Vec::new()))
}

pub struct MeshSplitMapping {
    pub vertex_sources: Vec<usize>,
    pub edges: Vec<[usize; 2]>,
    pub edge_sources: Vec<usize>,
    pub corner_verts: Vec<usize>,
    pub corner_edges: Vec<usize>,
}

pub fn mesh_split_mapping(source: &Mesh) -> Option<MeshSplitMapping> {
    let incidence = uses(source);
    let split: Vec<_> = incidence
        .iter()
        .enumerate()
        .map(|(e, fs)| {
            source.sharp_edge.get(e) == Some(&true)
                || fs
                    .iter()
                    .any(|&(f, _)| source.sharp_face.get(f) == Some(&true))
        })
        .collect();
    if !split.iter().any(|&v| v) {
        return None;
    }
    let mut parent: Vec<_> = (0..source.corner_verts.len()).collect();
    fn root(parent: &mut [usize], mut c: usize) -> usize {
        while parent[c] != c {
            parent[c] = parent[parent[c]];
            c = parent[c];
        }
        c
    }
    let next = |f: usize, c: usize| {
        if c + 1 == source.face_offsets[f + 1] as usize {
            source.face_offsets[f] as usize
        } else {
            c + 1
        }
    };
    for (e, incident) in incidence.iter().enumerate() {
        if split[e] {
            continue;
        }
        let Some(&(f, c)) = incident.first() else {
            continue;
        };
        let a = root(&mut parent, c);
        let b = root(&mut parent, next(f, c));
        for &(f2, c2) in &incident[1..] {
            let n2 = next(f2, c2);
            let (u, v) = if source.corner_verts[c] == source.corner_verts[c2] {
                (c2, n2)
            } else {
                (n2, c2)
            };
            let r = root(&mut parent, u);
            parent[r] = a;
            let r = root(&mut parent, v);
            parent[r] = b;
        }
    }
    let mut first = vec![false; source.positions.len()];
    let mut remap = vec![usize::MAX; parent.len()];
    let mut vertex_sources = Vec::new();
    let corner_verts: Vec<_> = source
        .corner_verts
        .iter()
        .enumerate()
        .map(|(c, &v)| {
            let v = v as usize;
            let i = root(&mut parent, c);
            if remap[i] == usize::MAX {
                remap[i] = if std::mem::replace(&mut first[v], true) {
                    let out = source.positions.len() + vertex_sources.len();
                    vertex_sources.push(v);
                    out
                } else {
                    v
                };
            }
            remap[i]
        })
        .collect();
    let ordered = |[a, b]: [usize; 2]| [a.min(b), a.max(b)];
    let mut edges: Vec<_> = source
        .edges
        .iter()
        .map(|v| ordered(v.map(|v| v as usize)))
        .collect();
    let mut edge_sources: Vec<_> = (0..edges.len()).collect();
    let mut corner_edges = vec![0; corner_verts.len()];
    let mut additional = HashMap::new();
    for (e, incident) in incidence.iter().enumerate() {
        for (idx, &(f, c)) in incident.iter().enumerate() {
            let edge = ordered([corner_verts[c], corner_verts[next(f, c)]]);
            corner_edges[c] = if idx == 0 {
                edges[e] = edge;
                e
            } else if edge == edges[e] {
                e
            } else {
                *additional.entry((e, edge)).or_insert_with(|| {
                    let i = edges.len();
                    edges.push(edge);
                    edge_sources.push(e);
                    i
                })
            };
        }
    }
    Some(MeshSplitMapping {
        vertex_sources,
        edges,
        edge_sources,
        corner_verts,
        corner_edges,
    })
}

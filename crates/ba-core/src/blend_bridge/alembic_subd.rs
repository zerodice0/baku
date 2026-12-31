//! OpenSubdiv uniform semi-sharp masks and crease limit projection.
use anyhow::{Result, ensure};
use ba_blend::mesh::Mesh;
use ba_geonodes_gpu::{Engine, Mesh as Cage, Topology};
use glam::Vec3;
use std::collections::HashMap;

const INFINITE: f32 = 10.;
pub(super) const USE_CREASES: u8 = 1 << 3;
pub(super) const PRESERVE_BOUNDARY_CORNERS: u8 = 1 << 4;
pub(super) const RECURSIVE: u8 = 1 << 5;
pub(super) const CUSTOM_NORMALS: u8 = 1 << 6;
type EdgeKey = (u32, u32);
fn key(a: u32, b: u32) -> EdgeKey {
    (a.min(b), a.max(b))
}
pub(in crate::blend_bridge) fn sharpness(w: f32) -> f32 {
    (10. * w * w).clamp(0., INFINITE)
}
fn decay(w: f32) -> f32 {
    decay_after(w, 1)
}
pub(in crate::blend_bridge) fn decay_after(w: f32, n: u32) -> f32 {
    if w >= INFINITE { w } else { (w - n as f32).max(0.) }
}

struct Edge {
    key: EdgeKey,
    faces: [u32; 2],
    count: u8,
    weight: f32,
}
impl Edge {
    fn other(&self, v: u32) -> usize {
        if v == self.key.0 {
            self.key.1 as usize
        } else {
            self.key.0 as usize
        }
    }
}

struct Connectivity {
    edges: Vec<Edge>,
    at_corner: Vec<u32>,
    at_vertex: Vec<Vec<u32>>,
    faces: Vec<Vec<u32>>,
}
impl Connectivity {
    fn new(t: &Topology, nv: usize, sharp: &HashMap<EdgeKey, f32>) -> Result<Self> {
        let mut lookup = HashMap::<EdgeKey, u32>::default();
        let mut edges = Vec::<Edge>::new();
        let mut at_vertex = vec![Vec::new(); nv];
        let mut faces = vec![Vec::new(); nv];
        let mut at_corner = Vec::with_capacity(t.indices.len());
        for (face, loop_) in t.faces().enumerate() {
            for (&a, &b) in loop_.iter().zip(loop_.iter().cycle().skip(1)) {
                ensure!(
                    a != b && (a as usize) < nv && (b as usize) < nv,
                    "invalid subdivision crease cage"
                );
                let k = key(a, b);
                let i = *lookup.entry(k).or_insert_with(|| {
                    let i = edges.len() as u32;
                    edges.push(Edge {
                        key: k,
                        faces: [0; 2],
                        count: 0,
                        weight: sharp.get(&k).copied().unwrap_or(0.),
                    });
                    at_vertex[a as usize].push(i);
                    at_vertex[b as usize].push(i);
                    i
                });
                let e = &mut edges[i as usize];
                ensure!(
                    e.count < 2,
                    "semi-sharp subdivision on non-manifold edges is not supported"
                );
                e.faces[e.count as usize] = face as u32;
                e.count += 1;
                at_corner.push(i);
                faces[a as usize].push(face as u32);
            }
        }
        for edge in &mut edges {
            if edge.count == 1 {
                edge.weight = INFINITE;
            }
        }
        Ok(Self {
            edges,
            at_corner,
            at_vertex,
            faces,
        })
    }
}

#[derive(PartialEq, Eq)]
enum Rule {
    Smooth,
    Crease(usize, usize),
    Corner,
}
fn rule(vertex: f32, edges: impl Iterator<Item = (usize, f32)>) -> Rule {
    if vertex > 0. {
        return Rule::Corner;
    }
    let mut sharp = edges.filter(|(_, w)| *w > 0.).map(|(i, _)| i);
    match (sharp.next(), sharp.next(), sharp.next()) {
        (_, _, Some(_)) => Rule::Corner,
        (Some(a), Some(b), None) => Rule::Crease(a, b),
        _ => Rule::Smooth,
    }
}

fn vertex_step(
    p: Vec3,
    corner: f32,
    edges: impl Iterator<Item = (Vec3, f32)> + Clone,
    faces: impl Iterator<Item = Vec3>,
) -> Vec3 {
    let tags = || edges.clone().enumerate().map(|(i, (_, w))| (i, w));
    let before = rule(corner, tags());
    let after = rule(decay(corner), tags().map(|(i, w)| (i, decay(w))));
    let mut faces = faces;
    let mask = |r: &Rule, faces: &mut dyn Iterator<Item = Vec3>| match *r {
        Rule::Corner => p,
        Rule::Crease(a, b) => {
            let mut es = edges.clone();
            (6. * p + es.nth(a).unwrap().0 + es.nth(b - a - 1).unwrap().0) * 0.125
        }
        Rule::Smooth => {
            let (nf, centers) = faces.fold((0, Vec3::ZERO), |(n, s), q| (n + 1, s + q));
            let n = nf as f32;
            if nf == 0 {
                return p;
            }
            ((n - 2.) * p) / n + (centers + edges.clone().map(|(q, _)| q).sum::<Vec3>()) / (n * n)
        }
    };
    let parent = mask(&before, &mut faces);
    if before == after || before == Rule::Smooth {
        return parent;
    }
    let (mut sum, mut count) = (0., 0);
    for w in edges.clone().map(|(_, w)| w).chain([corner]) {
        if w > 0. && decay(w) == 0. {
            sum += w;
            count += 1;
        }
    }
    let blend = if count == 0 {
        1.
    } else {
        (sum / count as f32).min(1.)
    };
    mask(&after, &mut faces).lerp(parent, blend)
}

fn edge_point(p: Vec3, q: Vec3, faces: [Vec3; 2], weight: f32) -> Vec3 {
    let mid = (p + q) * 0.5;
    if weight >= 1. {
        mid
    } else {
        ((p + q + faces[0] + faces[1]) * 0.25).lerp(mid, weight)
    }
}

struct Level {
    positions: Vec<Vec3>,
    topology: Topology,
    edges: HashMap<EdgeKey, f32>,
    vertices: Vec<f32>,
}
impl Level {
    fn refine(&self, c: &Connectivity) -> Self {
        let p = &self.positions;
        let centers: Vec<Vec3> = self
            .topology
            .faces()
            .map(|f| f.iter().map(|&v| p[v as usize]).sum::<Vec3>() / f.len() as f32)
            .collect();
        let nv = p.len() as u32;
        let nf = centers.len();
        let ep = c.edges.len() as u32;
        let mut positions = Vec::with_capacity(p.len() + ep as usize + nf);
        let mut edges = HashMap::default();
        for (v, &pos) in p.iter().enumerate() {
            let ev = c.at_vertex[v].iter().map(|&i| {
                let e = &c.edges[i as usize];
                (p[e.other(v as u32)], e.weight)
            });
            positions.push(vertex_step(
                pos,
                self.vertices[v],
                ev,
                c.faces[v].iter().map(|&f| centers[f as usize]),
            ));
        }
        for (i, e) in c.edges.iter().enumerate() {
            let (a, b) = e.key;
            positions.push(edge_point(
                p[a as usize],
                p[b as usize],
                e.faces.map(|f| centers[f as usize]),
                e.weight,
            ));
            let child = decay(e.weight);
            if child > 0. {
                let v = nv + i as u32;
                edges.insert(key(a, v), child);
                edges.insert(key(b, v), child);
            }
        }
        positions.extend(centers);
        let mut vertices: Vec<_> = self.vertices.iter().copied().map(decay).collect();
        vertices.resize(positions.len(), 0.);
        let mut topology = Topology {
            indices: Vec::with_capacity(self.topology.indices.len() * 4),
            face_offsets: vec![0],
        };
        for (f, vs) in self.topology.faces().enumerate() {
            let start = self.topology.face_offsets[f] as usize;
            let face_edges = &c.at_corner[start..start + vs.len()];
            let face_pt = nv + ep + f as u32;
            for (j, &v) in vs.iter().enumerate() {
                topology.indices.extend([
                    v,
                    nv + face_edges[j],
                    face_pt,
                    nv + face_edges[(j + vs.len() - 1) % vs.len()],
                ]);
                topology.face_offsets.push(topology.indices.len() as u32);
            }
        }
        Self {
            positions,
            vertices,
            edges,
            topology,
        }
    }
}

struct Spoke {
    pos: Vec3,
    sharpness: f32,
    faces: [usize; 2],
}
struct Sector {
    diag: Vec3,
    spokes: [usize; 2],
}

/// The one-ring around an emitted vertex is closed under further refinement:
/// each new neighbor is an edge point, and each new diagonal is a face point.
/// That evaluates strong semi-sharp tags without growing the whole surface.
fn limit(l: &Level, c: &Connectivity, v: usize, extra: usize) -> Vec3 {
    let mut p = l.positions[v];
    let mut corner = l.vertices[v];
    let incident = &c.at_vertex[v];
    let faces = &c.faces[v];
    if incident.is_empty() {
        return p;
    }
    let edge_sharpness = |e: u32| c.edges[e as usize].weight;
    if corner == 0. && incident.iter().all(|&e| edge_sharpness(e) == 0.) {
        let n = faces.len() as f32;
        let neighbors = incident
            .iter()
            .map(|&i| l.positions[c.edges[i as usize].other(v as u32)])
            .sum::<Vec3>();
        let diag = faces
            .iter()
            .map(|&i| {
                let start = l.topology.face_offsets[i as usize] as usize;
                let quad = &l.topology.indices[start..start + 4];
                l.positions
                    [quad[(quad.iter().position(|&x| x == v as u32).unwrap() + 2) % 4] as usize]
            })
            .sum::<Vec3>();
        return (p * (n * n) + 4. * neighbors + diag) / (n * (n + 5.));
    }
    let mut spokes = Vec::with_capacity(incident.len());
    let mut sectors = Vec::with_capacity(faces.len());
    for &i in incident {
        let e = &c.edges[i as usize];
        spokes.push(Spoke {
            pos: l.positions[e.other(v as u32)],
            sharpness: e.weight,
            faces: e
                .faces
                .map(|f| faces.iter().position(|&x| x == f).unwrap_or(0)),
        });
    }
    for &f in faces {
        let start = l.topology.face_offsets[f as usize] as usize;
        let quad = &l.topology.indices[start..start + 4];
        let j = quad.iter().position(|&x| x == v as u32).unwrap();
        let spoke = |i| {
            incident
                .iter()
                .position(|&e| e == c.at_corner[start + i])
                .unwrap()
        };
        sectors.push(Sector {
            diag: l.positions[quad[(j + 2) % 4] as usize],
            spokes: [spoke(j), spoke((j + 3) % 4)],
        });
    }
    let mut centers = vec![Vec3::ZERO; sectors.len()];
    // OpenSubdiv's end cap at a single-face corner interpolates the vertex of
    // the isolation level instead of taking the smooth boundary limit.
    let held = faces.len() == 1;
    for _ in 0..extra {
        if !held
            && !(0. < corner && corner < INFINITE)
            && !spokes
                .iter()
                .any(|e| 0. < e.sharpness && e.sharpness < INFINITE)
        {
            break;
        }
        for (face, out) in sectors.iter().zip(&mut centers) {
            let [a, b] = face.spokes;
            *out = (p + face.diag + spokes[a].pos + spokes[b].pos) * 0.25;
        }
        let next = vertex_step(
            p,
            corner,
            spokes.iter().map(|e| (e.pos, e.sharpness)),
            centers.iter().copied(),
        );
        for e in &mut spokes {
            e.pos = edge_point(p, e.pos, e.faces.map(|i| centers[i]), e.sharpness);
            e.sharpness = decay(e.sharpness);
        }
        for (face, &center) in sectors.iter_mut().zip(&centers) {
            face.diag = center;
        }
        p = next;
        corner = decay(corner);
    }
    if held {
        return p;
    }
    // OpenSubdiv's Gregory endcaps smooth any finite sharpness that
    // remains at the modifier's isolation depth. Infinite tags keep
    // their boundary/corner limits.
    match rule(
        if corner >= INFINITE { corner } else { 0. },
        spokes.iter().enumerate().map(|(i, e)| {
            (
                i,
                if e.sharpness >= INFINITE {
                    e.sharpness
                } else {
                    0.
                },
            )
        }),
    ) {
        Rule::Corner => p,
        Rule::Crease(a, b) => (4. * p + spokes[a].pos + spokes[b].pos) / 6.,
        Rule::Smooth => {
            let n = sectors.len() as f32;
            (p * (n * n)
                + 4. * spokes.iter().map(|e| e.pos).sum::<Vec3>()
                + sectors.iter().map(|f| f.diag).sum::<Vec3>())
                / (n * (n + 5.))
        }
    }
}

pub(crate) fn coarse_limit_positions(mesh: &Mesh) -> Result<Vec<[f32; 3]>> {
    coarse_limit_coordinates(mesh,mesh.positions.iter().copied().map(Vec3::from_array),true)
}

pub(crate) fn coarse_limit_coordinates(mesh:&Mesh,positions:impl ExactSizeIterator<Item=Vec3>,use_creases:bool)->Result<Vec<[f32;3]>> {
    let n = positions.len();
    let mut level = Level {
        positions: positions.collect(),
        topology: Topology {
            indices: mesh.corner_verts.iter().map(|&i| i as u32).collect(),
            face_offsets: mesh.face_offsets.iter().map(|&i| i as u32).collect(),
        },
        edges: if use_creases {mesh.edges.iter().zip(&mesh.crease_edges)
            .filter(|(_, w)| w.is_finite() && **w > 0.)
            .map(|(&[a, b], &w)| (key(a as u32, b as u32), sharpness(w))).collect()}else{HashMap::new()},
        vertices: if use_creases{mesh.crease_vertices.iter().map(|&w| if w.is_finite() { sharpness(w) } else { 0. }).collect()}
            else{Vec::new()},
    };
    level.vertices.resize(n, 0.);
    let Ok(connectivity) = Connectivity::new(&level.topology, n, &level.edges) else {
        // An invalid OpenSubdiv topology leaves the authored positions in the output.
        return Ok(level.positions.into_iter().map(|p|p.to_array()).collect());
    };
    let level = level.refine(&connectivity);
    let connectivity = Connectivity::new(&level.topology, level.positions.len(), &level.edges)?;
    Ok((0..n).map(|v| limit(&level, &connectivity, v, 0).to_array()).collect())
}

pub(super) fn project(
    engine: &Engine,
    mesh: &Mesh,
    coarse: &Cage,
    output: &mut Cage,
    levels: u32,
    quality: u32,
    flags: u8,
) -> Result<bool> {
    let use_creases = flags & USE_CREASES != 0
        && mesh
            .crease_edges
            .iter()
            .chain(&mesh.crease_vertices)
            .any(|w| w.is_finite() && *w > 0.);
    let preserve_boundary_corners = flags & PRESERVE_BOUNDARY_CORNERS != 0;
    if !use_creases && !preserve_boundary_corners {
        return Ok(false);
    }
    ensure!(
        coarse.vertex_count() == mesh.positions.len()
            && coarse
                .topology
                .indices
                .iter()
                .map(|&v| v as i32)
                .eq(mesh.corner_verts.iter().copied()),
        "semi-sharp subdivision after a topology-changing modifier is not supported"
    );
    let mut level = Level {
        positions: coarse
            .positions
            .cpu()?
            .iter()
            .map(|p| p.truncate())
            .collect(),
        topology: coarse.topology.as_ref().clone(),
        edges: mesh
            .edges
            .iter()
            .zip(&mesh.crease_edges)
            .filter(|(_, w)| use_creases && **w > 0. && w.is_finite())
            .map(|(&[a, b], &w)| (key(a as u32, b as u32), sharpness(w)))
            .collect(),
        vertices: mesh
            .crease_vertices
            .iter()
            .map(|&w| {
                if use_creases && w.is_finite() {
                    sharpness(w)
                } else {
                    0.
                }
            })
            .collect(),
    };
    level.vertices.resize(level.positions.len(), 0.);
    let mut connectivity = Connectivity::new(&level.topology, level.positions.len(), &level.edges)?;
    if preserve_boundary_corners {
        for (v, faces) in connectivity.faces.iter().enumerate() {
            if faces.len() == 1 {
                level.vertices[v] = INFINITE;
            }
        }
    }
    let mut isolated = Vec::new();
    for depth in 0..levels {
        if flags & RECURSIVE == 0 && depth == quality {
            isolated.extend(
                connectivity
                    .faces
                    .iter()
                    .enumerate()
                    .filter(|(_, faces)| faces.len() == 1)
                    .map(|(v, _)| (v, level.positions[v])),
            );
            level
                .vertices
                .iter_mut()
                .filter(|s| **s < INFINITE)
                .for_each(|s| *s = 0.);
            connectivity
                .edges
                .iter_mut()
                .filter(|e| e.weight < INFINITE)
                .for_each(|e| e.weight = 0.);
        }
        level = level.refine(&connectivity);
        connectivity = Connectivity::new(&level.topology, level.positions.len(), &level.edges)?;
    }
    ensure!(
        level.topology.indices == output.topology.indices
            && level.positions.len() == output.vertex_count(),
        "subdivision crease topology mismatch"
    );
    let positions = if flags & RECURSIVE != 0 {
        level.positions.into_iter().map(|p| p.extend(1.)).collect::<Vec<_>>()
    } else {
        let mut positions = (0..level.positions.len())
            .map(|v| {
                limit(&level, &connectivity, v, quality.saturating_sub(levels) as usize).extend(1.)
            })
            .collect::<Vec<_>>();
        for (v, p) in isolated {
            positions[v] = p.extend(1.);
        }
        positions
    };
    ensure!(
        positions.iter().all(|p| p.is_finite()),
        "non-finite subdivision crease limit"
    );
    *output = output.with_positions(engine, engine.upload_owned(positions)?)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::super::{Step, polygon_mesh};
    use super::*;
    use ba_geonodes_gpu::{Modifier, Subsurf};

    #[test]
    fn parity_alembic_creased_cube_blender_endcaps() {
        let mesh = Mesh {
            positions: vec![
                [-1., -1., -1.],
                [-1., -1., 1.],
                [-1., 1., -1.],
                [-1., 1., 1.],
                [1., -1., -1.],
                [1., -1., 1.],
                [1., 1., -1.],
                [1., 1., 1.],
            ].into(),
            edges: vec![
                [2, 0],
                [0, 1],
                [1, 3],
                [3, 2],
                [6, 2],
                [3, 7],
                [7, 6],
                [4, 6],
                [7, 5],
                [5, 4],
                [0, 4],
                [5, 1],
            ].into(),
            corner_verts: vec![
                0, 1, 3, 2, 2, 3, 7, 6, 6, 7, 5, 4, 4, 5, 1, 0, 2, 6, 4, 0, 7, 3, 1, 5,
            ].into(),
            face_offsets: vec![0, 4, 8, 12, 16, 20, 24].into(),
            crease_edges: vec![0.7, 0., 0., 0.43, 0.24, 0., 0., 0., 0., 0., 0., 0.].into(),
            crease_vertices: vec![0., 0., 0., 0., 0., 0., 0.5, 0.].into(),
            ..Default::default()
        };
        for (level, target) in [
            (1, [-0.84022266, 0.8242505, -0.0518851]),
            (2, [0.5729328, 0.29664996, 0.57293284]),
            (3, [-0.96582127, 0.46960798, -0.2539641]),
        ] {
            let m = polygon_mesh(
                &mesh,
                &[Step::SubdivisionUv(
                    Modifier::Subsurf(Subsurf {
                        levels: level,
                        simple: false,
                    }),
                    3,
                    USE_CREASES,
                )],
                &mut 100_000,
            )
            .unwrap();
            for (a, b) in m.positions[6]
                .into_iter()
                .zip([0.81901056, 0.83138543, -0.83138543])
            {
                assert!(
                    (a - b).abs() < 2e-6,
                    "level {level}: vertex crease {a} != {b}"
                );
            }
            assert!(
                m.positions
                    .iter()
                    .any(|&p| (Vec3::from(p) - Vec3::from(target)).abs().max_element() < 2e-6),
                "level {level}: missing Blender edge sample {target:?}"
            );
        }
    }
}

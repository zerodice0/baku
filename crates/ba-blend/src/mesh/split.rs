//! Blender corner-normal spaces. A short2 encodes angles relative to the
//! ordered smooth fan at a vertex, not an octahedral world-space vector.
use super::{CustomNormals, Mesh, MeshDomain, corner_angle, dot, face_normal, normalize, sub};
use crate::{Error, Result};
use rayon::prelude::*;
use std::{f32::consts::TAU, sync::atomic::{AtomicBool, Ordering}};

type Vec3 = [f32; 3];
const NONE: u32 = u32::MAX;
const SHARP: u32 = NONE - 1;

pub(super) fn decode(n: Vec3, first: Vec3, last: Vec3, alpha: f32, pair: [i16; 2]) -> Vec3 {
    const LIMIT: f32 = 1. - 1e-4;
    let a = dot(n, first);
    let b = dot(n, last);
    if pair[0] == 0 || a.abs() >= LIMIT || b.abs() >= LIMIT || alpha == 0. {
        return n;
    }
    let x = normalize(sub(first, n.map(|v| v * a)));
    let y = normalize([
        n[1] * x[2] - n[2] * x[1],
        n[2] * x[0] - n[0] * x[2],
        n[0] * x[1] - n[1] * x[0],
    ]);
    let end = normalize(sub(last, n.map(|v| v * b)));
    let cos = dot(x, end);
    let beta = if cos >= LIMIT {
        TAU
    } else if dot(y, end) < 0. {
        TAU - corner_angle(cos)
    } else {
        corner_angle(cos)
    };
    let angle =
        |q: i16, limit: f32| f32::from(q) / 32767. * if q > 0 { limit } else { TAU - limit };
    let (sa, ca) = angle(pair[0], alpha).sin_cos();
    let (sb, cb) = angle(pair[1], beta).sin_cos();
    std::array::from_fn(|k| ca * n[k] + sa * (cb * x[k] + sb * y[k]))
}

pub(super) fn resolve(m: &mut Mesh) -> Result<()> {
    let Some(CustomNormals::Encoded(MeshDomain::Corner, pairs)) = &m.custom_normals else {
        return Ok(());
    };
    if let Some(result) = decode_pairs(m, pairs)? {
        m.custom_normals = Some(CustomNormals::Float(MeshDomain::Corner, result));
    }
    Ok(())
}

pub(super) fn decode_pairs(m: &Mesh, pairs: &[[i16; 2]]) -> Result<Option<Vec<[f32; 3]>>> {
    if pairs.iter().all(|p| *p == [0, 0]) {
        return Ok(None);
    }
    let count = m.corner_verts.len();
    if pairs.len() != count {
        return Err(Error::Invalid("invalid custom normal count"));
    }
    let mut result = vec![[0.; 3]; count];
    let mut topology = FanTopology::new(m, &m.sharp_edge)?;
    let normal = |topology: &FanTopology<'_>, fan: &[usize]| {
        let mut sum = [0i64; 2];
        for &c in fan {
            for (s, q) in sum.iter_mut().zip(pairs[c]) {
                *s += i64::from(q);
            }
        }
        let pair = sum.map(|x| (x / fan.len() as i64) as i16);
        let n = topology.normal(fan);
        if pair[0] == 0 { n } else {
            let (first, last, alpha) = topology.basis(fan, n);
            decode(n, first, last, alpha, pair)
        }
    };
    if count < 32 * 1024 || m.positions.len() < 32 || m.face_offsets.first() != Some(&0) {
        topology.visit(|topology, fan| {
            let value = normal(topology, fan);
            for &i in fan { result[i] = value; }
        })?;
    } else {
        topology.decode_parallel(&mut result, normal)?;
    }
    Ok(Some(result))
}

pub(super) fn visit_fans(
    m: &Mesh,
    sharp: &[bool],
    with_edges: bool,
    mut visit: impl FnMut(&[usize], &[[usize; 2]], &FanTopology<'_>),
) -> Result<()> {
    if m.corner_verts.is_empty() { return Ok(()); }
    let mut topology = FanTopology::new(m, sharp)?;
    let corner_edges = m.corner_edges.as_slice();
    let mut edges = Vec::new();
    topology.visit(|topology, fan| {
        edges.clear();
        if with_edges {
            edges.extend(fan.iter().map(|&c| [corner_edges[c] as usize, corner_edges[topology.prev(c)] as usize]));
        }
        visit(fan, &edges, topology);
    })
}

pub(super) struct FanTopology<'a> {
    positions: &'a [Vec3],
    corners: &'a [i32],
    offsets: &'a [i32],
    faces: Vec<Vec3>,
    owner: Vec<u32>,
    link: Vec<u32>,
    boundary: Vec<bool>,
}

impl<'a> FanTopology<'a> {
    fn new(m: &'a Mesh, sharp: &[bool]) -> Result<Self> {
        let positions = m.positions.as_slice();
        let corners = m.corner_verts.as_slice();
        let offsets = m.face_offsets.as_slice();
        let corner_edges = m.corner_edges.as_slice();
        let sharp_faces = m.sharp_face.as_slice();
        let count = corners.len();
        if corner_edges.len() != count
            || offsets.len() < 2
            || offsets.last().copied() != i32::try_from(count).ok()
        {
            return Err(Error::Invalid("missing custom normal topology"));
        }
        let mut faces = Vec::with_capacity(m.face_count());
        let mut owner = vec![0u32; count];
        let mut sides = vec![[NONE; 2]; m.edges.len()];
        for (f, pair) in offsets.windows(2).enumerate() {
            let start = pair[0] as usize;
            let end = pair[1] as usize;
            faces.push(face_normal(positions, &corners[start..end])?);
            owner[start..end].fill(f as u32);
            let face_is_sharp = sharp_faces.get(f) == Some(&true);
            for (c, &edge) in (start..end).zip(&corner_edges[start..end]) {
                let edge = edge as usize;
                let side = sides
                    .get_mut(edge)
                    .ok_or(Error::Invalid("invalid custom normal edge"))?;
                if face_is_sharp
                    || sharp.get(edge) == Some(&true)
                    || side[1] != NONE
                {
                    *side = [SHARP; 2];
                } else if side[0] == NONE {
                    side[0] = c as u32;
                } else {
                    side[1] = c as u32;
                }
            }
        }
        // Link a corner across its incoming edge to the adjacent face. Walking
        // from an outgoing boundary gives Blender's reference edge; a closed fan
        // starts at the smallest corner number.
        let mut topology = Self {
            positions,
            corners,
            offsets,
            faces,
            owner,
            link: vec![NONE; count],
            boundary: vec![true; count],
        };
        for [a, b] in sides {
            if b >= SHARP {
                continue;
            }
            let (a, b) = (a as usize, b as usize);
            let next_a = topology.next(a);
            let next_b = topology.next(b);
            if corners[a] == corners[next_b] && corners[b] == corners[next_a]
            {
                topology.link[next_a] = b as u32;
                topology.link[next_b] = a as u32;
                topology.boundary[a] = false;
                topology.boundary[b] = false;
            }
        }
        Ok(topology)
    }

    fn next(&self, c: usize) -> usize {
        let f = self.owner[c] as usize;
        if c + 1 == self.offsets[f + 1] as usize {
            self.offsets[f] as usize
        } else {
            c + 1
        }
    }

    fn prev(&self, c: usize) -> usize {
        let f = self.owner[c] as usize;
        if c == self.offsets[f] as usize {
            self.offsets[f + 1] as usize - 1
        } else {
            c - 1
        }
    }

    fn point(&self, c: usize) -> Vec3 {
        self.positions[self.corners[c] as usize]
    }

    fn visit(&mut self, mut visit: impl FnMut(&Self, &[usize])) -> Result<()> {
        let count = self.link.len();
        let mut fan = Vec::new();
        for open in [true, false] {
            for start in 0..count {
                if self.boundary[start] != open || self.link[start] == SHARP {
                    continue;
                }
                fan.clear();
                let mut c = start;
                loop {
                    fan.push(c);
                    let other = std::mem::replace(&mut self.link[c], SHARP);
                    if other == NONE || other as usize == start {
                        break;
                    }
                    if other == SHARP || fan.len() > count {
                        return Err(Error::Invalid("invalid corner fan"));
                    }
                    c = other as usize;
                }
                visit(self, &fan);
            }
        }
        Ok(())
    }

    fn decode_parallel(
        &self,
        result: &mut [Vec3],
        normal: impl Fn(&Self, &[usize]) -> Vec3 + Sync,
    ) -> Result<()> {
        let corners = self.corners;
        let mut heads = vec![NONE; self.positions.len()];
        let mut next = vec![NONE; corners.len()];
        for (i, &v) in corners.iter().enumerate().rev() {
            // Geometry was checked before the links were built.
            next[i] = std::mem::replace(&mut heads[v as usize], i as u32);
        }
        let visited: Vec<_> = (0..corners.len()).map(|_| AtomicBool::new(false)).collect();
        let batch = heads.len().div_ceil(32).max(32);
        let chunks: Vec<Result<Vec<_>>> = heads
            .par_chunks(batch)
            .map(|vertices| {
                let mut fan = Vec::new();
                let mut decoded = Vec::new();
                for &head in vertices {
                    // Every link stays at its vertex. Within that vertex, visit the
                    // same boundary seeds first, then closed seeds in corner order.
                    for open in [true, false] {
                        let mut seed = head;
                        while seed != NONE {
                            let start = seed as usize;
                            seed = next[start];
                            if self.boundary[start] != open
                                || visited[start].load(Ordering::Relaxed)
                            {
                                continue;
                            }
                            fan.clear();
                            let mut c = start;
                            loop {
                                fan.push(c);
                                visited[c].store(true, Ordering::Relaxed);
                                let other = self.link[c];
                                if other == NONE || other as usize == start {
                                    break;
                                }
                                c = other as usize;
                                if visited[c].load(Ordering::Relaxed) {
                                    return Err(Error::Invalid("invalid corner fan"));
                                }
                            }
                            let value = normal(self, &fan);
                            decoded.extend(fan.iter().map(|&c| (c as u32, value)));
                        }
                    }
                }
                Ok(decoded)
            })
            .collect();
        for chunk in chunks {
            for (corner, value) in chunk? {
                result[corner as usize] = value;
            }
        }
        Ok(())
    }

    pub(super) fn normal(&self, fan: &[usize]) -> Vec3 {
        let start = fan[0];
        let normal = self.faces[self.owner[start] as usize];
        if fan.len() == 1 {
            return normal;
        }
        // Even a fan of identical normals must be normalized after summing.
        let center = self.point(start);
        let direction = |i| normalize(sub(self.point(i), center));
        let mut sum = [0.; 3];
        let mut outgoing = direction(self.next(start));
        for &i in fan {
            let incoming = direction(self.prev(i));
            let angle = corner_angle(dot(incoming, outgoing));
            // Links cross the incoming edge, which is outgoing on the next face.
            outgoing = incoming;
            let n = self.faces[self.owner[i] as usize];
            for k in 0..3 {
                sum[k] += n[k] * angle;
            }
        }
        if dot(sum, sum) == 0. {
            normal
        } else {
            normalize(sum)
        }
    }

    pub(super) fn basis(&self, fan: &[usize], n: Vec3) -> (Vec3, Vec3, f32) {
        let start = fan[0];
        let center = self.point(start);
        let direction = |i| normalize(sub(self.point(i), center));
        let next = self.next(start);
        let prev = self.prev(*fan.last().unwrap());
        let first = direction(next);
        let last = direction(prev);
        let mut alpha = fan
            .iter()
            .map(|&i| corner_angle(dot(n, direction(self.next(i)))))
            .sum::<f32>();
        // A sharp seam may end at the same radial edge that started the fan.
        let extra = self.boundary[start]
            && (fan.len() == 1 || self.corners[prev] != self.corners[next]);
        if extra {
            alpha += corner_angle(dot(n, last));
        }
        (first, last, alpha / (fan.len() + usize::from(extra)) as f32)
    }
}

pub(super) fn encode_normals(
    m: &Mesh,
    input: &[Vec3],
    from_vertices: bool,
    normalized: bool,
) -> Result<(Vec<[i16; 2]>, Vec<bool>)> {
    let count = m.corner_verts.len();
    if input.len() != if from_vertices { m.positions.len() } else { count } {
        return Err(Error::Invalid("invalid custom normal count"));
    }
    let mut sharp = m.sharp_edge.clone();
    sharp.resize(m.edges.len(), false);
    // Identical authored and geometric normals need neither a normalized
    // input column nor corner fan adjacency.
    if let Some(&first) = input.first() {
        let normal = if normalized { first } else { normalize(first) };
        let offsets = m.face_offsets.as_slice();
        let face = |w: &[i32]| {
            let verts = m.corner_verts.get(w[0] as usize..w[1] as usize)?;
            face_normal(&m.positions, verts).ok()
        };
        if normal != [0.; 3]
            && dot(normal, normal) >= 1. - 1e-4
            && offsets.first() == Some(&0)
            && offsets.last().copied() == i32::try_from(count).ok()
            && offsets.len() >= 2
            && m.corner_edges.len() == count
            && let Some(geometric) = face(&offsets[..2])
            && normal_is_default(geometric, normal)
            && input[1..].iter().all(|&v| v == first)
            && offsets[1..].windows(2).all(|w| face(w) == Some(geometric))
            && m.corner_edges.iter().all(|&e| (e as usize) < m.edges.len())
        {
            return Ok((vec![[0; 2]; count], sharp.into_vec()));
        }
    }
    let mut normals = if normalized {
        std::borrow::Cow::Borrowed(input)
    } else {
        std::borrow::Cow::Owned(input.iter().copied().map(normalize).collect::<Vec<_>>())
    };
    if from_vertices {
        if normals.contains(&[0.; 3]) {
            let fallback = super::vertex_normals(&m.positions, &m.corner_verts, &m.face_offsets, None)?;
            for (n, base) in normals.to_mut().iter_mut().zip(fallback) {
                if *n == [0.; 3] {
                    *n = base;
                }
            }
        }
    } else {
        if normals.contains(&[0.; 3]) {
            let normals = normals.to_mut();
            visit_fans(m, &m.sharp_edge, false, |fan, _, topology| {
                let n = topology.normal(fan);
                for &c in fan {
                    if normals[c] == [0.; 3] {
                        normals[c] = n;
                    }
                }
            })?;
        }
        if normals.first().is_some_and(|&first| {
            dot(first, first) < 1. - 1e-4 || normals.iter().any(|&normal| normal != first)
        }) {
            visit_fans(m, &m.sharp_edge, true, |fan, edges, _| {
                let Some(&last) = fan.last() else { return };
                let mut reference = normals[last];
                let mut prev = edges.len() - 1;
                for i in (0..prev).rev().chain(std::iter::once(fan.len() - 1)) {
                    let normal = normals[fan[i]];
                    if dot(reference, normal) < 1. - 1e-4 {
                        let [edge, incoming] = edges[i];
                        let previous = edges[prev][0];
                        sharp[if previous == incoming { previous } else { edge }] = true;
                        reference = normal;
                    }
                    prev = i;
                }
            })?;
        }
    }
    let mut result = vec![[0; 2]; count];
    let corners = m.corner_verts.as_slice();
    visit_fans(m, &sharp, false, |fan, _, topology| {
        let normal = |c| normals[if from_vertices { corners[c] as usize } else { c }];
        let mean = if fan.len() == 1 {
            normal(fan[0])
        } else {
            let mut mean = [0.; 3];
            for &c in fan {
                for (sum, component) in mean.iter_mut().zip(normal(c)) {
                    *sum += component;
                }
            }
            let scale = 1. / fan.len() as f32;
            mean.map(|x| x * scale)
        };
        let n = topology.normal(fan);
        if normal_is_default(n, mean) {
            return;
        }
        let (first, last, alpha) = topology.basis(fan, n);
        let pair = encode(n, first, last, alpha, mean);
        for &c in fan {
            result[c] = pair;
        }
    })?;
    Ok((result, sharp.into_vec()))
}

fn normal_is_default(n: Vec3, custom: Vec3) -> bool {
    custom == [0.; 3] || sub(n, custom).iter().all(|x| x.abs() < 1e-4)
}

pub(super) fn encode(n: Vec3, first: Vec3, last: Vec3, alpha: f32, custom: Vec3) -> [i16; 2] {
    const LIMIT: f32 = 1. - 1e-4;
    let a = dot(n, first);
    let b = dot(n, last);
    if normal_is_default(n, custom)
        || a.abs() >= LIMIT
        || b.abs() >= LIMIT
        || alpha == 0.
    {
        return [0; 2];
    }
    let x = normalize(sub(first, n.map(|v| v * a)));
    let y = normalize([
        n[1] * x[2] - n[2] * x[1],
        n[2] * x[0] - n[0] * x[2],
        n[0] * x[1] - n[1] * x[0],
    ]);
    let end = normalize(sub(last, n.map(|v| v * b)));
    let cos = dot(x, end);
    let beta = if cos >= LIMIT {
        TAU
    } else if dot(y, end) < 0. {
        TAU - corner_angle(cos)
    } else {
        corner_angle(cos)
    };
    let factor = |angle: f32, limit: f32| {
        let v = if angle > limit { -(TAU - angle) / (TAU - limit) } else { angle / limit };
        (v * 32767. + 0.5).floor() as i16
    };
    let alpha_dot = dot(n, custom);
    let p = normalize(sub(custom, n.map(|v| v * alpha_dot)));
    let beta_dot = dot(x, p);
    [
        factor(corner_angle(alpha_dot), alpha),
        if beta_dot >= LIMIT { 0 } else {
            let angle = corner_angle(beta_dot);
            factor(if dot(p, y) < 0. { TAU - angle } else { angle }, beta)
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn corners_without_faces_are_invalid() {
        let mut m = Mesh {
            positions: vec![[0.; 3]; 3].into(),
            edges: vec![[0, 1], [1, 2], [2, 0]].into(),
            corner_verts: vec![0, 1, 2].into(),
            corner_edges: vec![0, 1, 2].into(),
            custom_normals: Some(CustomNormals::Encoded(
                MeshDomain::Corner,
                vec![[1000, 0]; 3],
            )),
            ..Default::default()
        };
        assert!(resolve(&mut m).is_err());
    }

    #[test]
    fn terminating_sharp_edge_is_counted_once() {
        let mut m = Mesh {
            positions: vec![
                [0., 0., 0.4],
                [1., 0., 0.4],
                [0., 1., -0.5],
                [-1., 0., -0.5],
                [0., -1., -0.5],
            ].into(),
            face_offsets: vec![0, 3, 6, 9, 12].into(),
            corner_verts: vec![0, 1, 2, 0, 2, 3, 0, 3, 4, 0, 4, 1].into(),
            edges: vec![
                [0, 2],
                [0, 1],
                [1, 2],
                [0, 3],
                [2, 3],
                [0, 4],
                [3, 4],
                [1, 4],
            ].into(),
            corner_edges: vec![1, 2, 0, 0, 4, 3, 3, 6, 5, 5, 7, 1].into(),
            sharp_edge: vec![false, true, false, false, false, false, false, false].into(),
            custom_normals: Some(CustomNormals::Encoded(
                MeshDomain::Corner,
                [[11395, 30757], [0, 0], [0, 0]].repeat(4),
            )),
            ..Default::default()
        };
        resolve(&mut m).unwrap();
        let Some(CustomNormals::Float(_, values)) = m.custom_normals else {
            panic!()
        };
        // Stock Blender 5.3.1 corner_normals at the dart vertex.
        for v in values.iter().step_by(3) {
            for (actual, expected) in v.iter().zip([0.3509629, -0.25058722, 0.9022367]) {
                assert!((actual - expected).abs() < 1e-6, "{v:?}");
            }
        }
    }
    #[test]
    fn right_angle_fan() {
        let mut m = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]].into(),
            face_offsets: vec![0, 3, 6].into(),
            corner_verts: vec![0, 1, 2, 0, 2, 3].into(),
            edges: vec![[0, 1], [1, 2], [2, 0], [2, 3], [3, 0]].into(),
            corner_edges: vec![0, 1, 2, 2, 3, 4].into(),
            custom_normals: Some(CustomNormals::Encoded(
                MeshDomain::Corner,
                vec![
                    [32767, 32767],
                    [0, 0],
                    [0, 0],
                    [32767, 32767],
                    [0, 0],
                    [0, 0],
                ],
            )),
            ..Default::default()
        };
        resolve(&mut m).unwrap();
        let Some(CustomNormals::Float(_, values)) = m.custom_normals else {
            panic!()
        };
        assert_eq!(values[0], values[3]);
        assert!(values[0][1] > 0.99999);
        assert_eq!(values[1], [0., 0., 1.]);
    }
}

use super::*;
use ba_blend::mesh::Mesh;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

pub(super) fn active_pivot(e: &NativeEngine, t: &Targets) -> Rna<Option<DVec3>> {
    let Some(object) = t.active(e) else { return Ok(None); };
    let state = e.mesh_edit_selection(object)?;
    let Some(mesh) = e.ptr(object, "data")? else { return Ok(None); };
    let mesh = e.mesh_read(mesh)?;
    let id = state.history.last().copied().or_else(|| state.active_face.map(|f| [2,f]));
    let Some([kind, id]) = id else { return Ok(None); };
    let p = |i| mesh.positions.get(i).map(|p: &[f32; 3]| DVec3::from_array(p.map(f64::from)));
    let pivot = match kind {
        0 => p(id),
        1 => mesh.edges.get(id).and_then(|&[a,b]| Some((p(a as usize)? + p(b as usize)?) * 0.5)),
        2 => mesh.face_offsets.get(id..id + 2).and_then(|r| {
            let vertices = mesh.corner_verts.get(r[0] as usize..r[1] as usize)?;
            (!vertices.is_empty()).then(|| vertices.iter().filter_map(|&v| p(v as usize)).sum::<DVec3>() / vertices.len() as f64)
        }),
        _ => None,
    };
    let world = object_world_dmat4(e, object)?;
    Ok(pivot.map(|p| world.transform_point3(p)))
}

fn root(parents: &mut [usize], mut value: usize) -> usize {
    while parents[value] != value {
        let p = parents[value];
        parents[value] = parents[p];
        value = parents[value];
    }
    value
}

pub(super) fn individual(e: &NativeEngine, work: &EditWork, m: &Mesh, sources: Option<&[usize]>) -> Rna<Vec<DVec3>> {
    let state = e.mesh_edit_selection(work.object)?;
    let mode = e.mesh_select_mode()?;
    let domain = if mode & 3 != 0 { 1 } else { 2 };
    let vertices = |id: usize| -> &[i32] {
        if domain == 1 { &m.edges[id] }
        else { &m.corner_verts[m.face_offsets[id] as usize..m.face_offsets[id + 1] as usize] }
    };
    let point = |i| coords(&work.coords[3*i..3*i+3]);
    let mut parents: Vec<_> = (0..m.positions.len()).collect();
    for id in state.domain_ids(domain) {
        let Some((&first, tail)) = vertices(id).split_first() else { continue; };
        let a = root(&mut parents, first as usize);
        for &v in tail {
            let b = root(&mut parents, v as usize);
            parents[b] = a;
        }
    }
    let mut centers = vec![(DVec3::ZERO, 0usize); m.positions.len()];
    for id in state.domain_ids(domain) {
        let vs = vertices(id);
        let Some(&first) = vs.first() else { continue; };
        let r = root(&mut parents, first as usize);
        centers[r].0 += vs.iter().map(|&v| point(v as usize)).sum::<DVec3>() / vs.len() as f64;
        centers[r].1 += 1;
    }
    Ok((0..m.positions.len()).map(|i| {
        let s = sources.map_or(i, |source| source[i]);
        let (sum, count) = centers[root(&mut parents, s)];
        work.world.transform_point3(if count == 0 { point(s) } else { sum / count as f64 })
    }).collect())
}

#[derive(Clone, Copy, PartialEq)]
struct Search { distance: f64, i: usize }
impl Eq for Search {}
impl PartialOrd for Search { fn partial_cmp(&self, b: &Self) -> Option<Ordering> { Some(self.cmp(b)) } }
impl Ord for Search {
    fn cmp(&self, b: &Self) -> Ordering { b.distance.total_cmp(&self.distance).then_with(|| self.i.cmp(&b.i)) }
}

fn geodesic(p: DVec3, a: DVec3, b: DVec3, da: f64, db: f64) -> f64 {
    let edge = b - a;
    let v = p - a;
    let edge_sq = edge.length_squared();
    if da > 0. && db > 0. && edge_sq > 0. {
        let len = edge_sq.sqrt();
        let x = v.dot(edge) / len;
        let y = v.cross(edge).length() / len;
        let sx = 0.5 * len * (1. + (da * da - db * db) / edge_sq);
        let h2 = da * da - sx * sx;
        if h2 > 0. {
            let h = h2.sqrt();
            let intercept = sx + h * (x - sx) / (y + h);
            if (0. ..=len).contains(&intercept) {
                let d = (x - sx).hypot(y + h);
                if d >= da.min(db) { return d; }
            }
        }
    }
    (da + v.length()).min(db + p.distance(b))
}

pub(super) fn connected(e: &NativeEngine, work: &EditWork, mesh: &Mesh, radius: f64, individual: bool) -> Rna<(Vec<f64>, Vec<usize>)> {
    let state = e.mesh_edit_selection(work.object)?;
    let visible_edge = |i| state.hidden[1].get(i).is_none_or(|v| *v == 0);
    let visible_face = |i| state.hidden[2].get(i).is_none_or(|v| *v == 0);
    let n = mesh.positions.len();
    let mut starts = vec![0usize; n + 1];
    for (i, &[a,b]) in mesh.edges.iter().enumerate() {
        if visible_edge(i) { starts[a as usize + 1] += 1; starts[b as usize + 1] += 1; }
    }
    for i in 1..=n { starts[i] += starts[i - 1]; }
    let mut next = starts[..n].to_vec();
    let mut links = vec![(0usize, 0usize); starts[n]];
    for (i, &[a,b]) in mesh.edges.iter().enumerate().filter(|(i, _)| visible_edge(*i)) {
        let (a,b) = (a as usize,b as usize);
        links[next[a]] = (b, i);
        links[next[b]] = (a, i);
        next[a] += 1;
        next[b] += 1;
    }
    let mut edge_faces = vec![Vec::new(); mesh.edges.len()];
    for (i, range) in mesh.face_offsets.windows(2).enumerate().filter(|(i,_)| visible_face(*i)) {
        for &edge in &mesh.corner_edges[range[0] as usize..range[1] as usize] { edge_faces[edge as usize].push(i); }
    }
    let to_world = linear(work.world);
    let points = work.coords.as_chunks::<3>().0.iter().map(|p| to_world * coords(p)).collect::<Vec<_>>();
    let mut distances = vec![f64::INFINITY; n];
    let mut sources: Vec<_> = if individual { (0..n).collect() } else { Vec::new() };
    let mut queue = BinaryHeap::new();
    for (i, d) in distances.iter_mut().enumerate() {
        if work.hidden[i] == 0 && work.selected[i] != 0 {
            *d = 0.;
            queue.push(Search { i, distance: 0. });
        }
    }
    let relax = |distances: &mut [f64], sources: &mut [usize], queue: &mut BinaryHeap<_>, i: usize, q: usize, d: f64| {
        if work.hidden[q] == 0 && d <= radius && d < distances[q] {
            distances[q] = d;
            if individual { sources[q] = sources[i]; }
            queue.push(Search { i: q, distance: d });
        }
    };
    while let Some(Search { i, distance }) = queue.pop() {
        if distance != distances[i] { continue; }
        for &(q, edge) in &links[starts[i]..starts[i + 1]] {
            if work.hidden[q] != 0 { continue; }
            let d = distance + points[i].distance(points[q]);
            relax(&mut distances, &mut sources, &mut queue, i, q, d);
            if distances[q] == f64::INFINITY { continue; }
            let dq = distances[q];
            for &f in &edge_faces[edge] {
                for &v in &mesh.corner_verts[mesh.face_offsets[f] as usize..mesh.face_offsets[f+1] as usize] {
                    let v = v as usize;
                    if distances[v] <= distance.max(dq) { continue; }
                    let d = geodesic(points[v], points[i], points[q], distance, dq);
                    relax(&mut distances, &mut sources, &mut queue, i, v, d);
                }
            }
        }
    }
    Ok((distances, sources))
}

pub(super) fn skin_space_inverse(model:DMat3)->DMat3 {
    let inv=model.inverse();
    if inv.is_finite() {return inv;}
    // A zero object scale still permits transforms on the remaining axes.
    // Form a thin orthonormal basis for the image before inverting on it.
    let axes=[model.x_axis,model.y_axis,model.z_axis];
    let longest=|v:[DVec3;3]|v.into_iter().max_by(|a,b|a.length_squared().total_cmp(&b.length_squared())).unwrap();
    let u=longest(axes);
    if u.length()<1e-8 {return DMat3::ZERO;}
    let u=u.normalize();
    let v=longest(axes.map(|a|a-u*a.dot(u)));
    let r=model.transpose()*u;
    let rr=r.length_squared();
    let outer=|a:DVec3,b:DVec3|DMat3::from_cols(a*b.x,a*b.y,a*b.z);
    if v.length()<1e-8 {return outer(r/rr,u);}
    let v=v.normalize();
    let s=model.transpose()*v;
    let ss=s.length_squared();
    let rs=r.dot(s);
    let det=rr*ss-rs*rs;
    outer((r*ss-s*rs)/det,u)+outer((s*rr-r*rs)/det,v)
}

const MIRROR_EPSILON: f32 = 0.00002;

pub(super) struct Mirror {
    axis: u8,
    mapped: Vec<Option<(usize, u8)>>,
}
impl Mirror {
    pub(super) fn new(work: &EditWork, axis: u8, proportional: bool) -> Self {
        let points = work.coords.as_chunks::<3>().0;
        let cell = |p: [f32;3]| p.map(|x| (x / MIRROR_EPSILON).floor() as i64);
        let mut grid: HashMap<_, Vec<_>> = HashMap::new();
        let mut sum = glam::Vec3::ZERO;
        for (i, &point) in points.iter().enumerate() {
            if work.hidden[i] != 0 { continue; }
            grid.entry(cell(point)).or_default().push(i);
            if work.selected[i] != 0 { sum += glam::Vec3::from_array(point); }
        }
        let direction = [sum.x, sum.y, sum.z].map(|x| if x < 0. { -1. } else { 1. });
        let mut mapped = vec![None; points.len()];
        for (i, &p) in points.iter().enumerate() {
            if work.hidden[i] != 0 || !proportional && work.selected[i] == 0 { continue; }
            let in_quadrant = |j: usize| axis & (1 << j) == 0 || direction[j] * p[j] >= -MIRROR_EPSILON;
            if !(0..3).all(in_quadrant) { continue; }
            for mask in (1u8..8).filter(|m| m & axis == *m) {
                let q = std::array::from_fn(|j| if mask & (1 << j) != 0 { -p[j] } else { p[j] });
                let at = cell(q);
                let mut closest = None;
                let mut d = MIRROR_EPSILON * MIRROR_EPSILON;
                for a in -1..=1 { for b in -1..=1 { for c in -1..=1 {
                    let cell = [at[0].saturating_add(a), at[1].saturating_add(b), at[2].saturating_add(c)];
                    for &j in grid.get(&cell).into_iter().flatten() {
                        if i == j || (0..3).all(|k| mask & (1 << k) == 0 || p[k].abs() <= MIRROR_EPSILON) { continue; }
                        let dd = glam::Vec3::from_array(q).distance_squared(glam::Vec3::from_array(points[j]));
                        if dd <= d { d = dd; closest = Some(j); }
                    }
                } } }
                if let Some(j) = closest && mapped[j].is_none() { mapped[j] = Some((i, mask)); }
            }
        }
        Self { axis, mapped }
    }

    pub(super) fn for_skin(
        work: &EditWork, mesh: Option<&ba_core::bmesh::Mesh>, axis: u8, proportional: bool,
    ) -> Self {
        let Some(mesh)=mesh else{return Self::new(work,axis,proportional);};
        let mut state=ba_core::bmesh::EditSelection::default();
        state.flags[0]=work.hidden.iter().map(|&h|i32::from(h==0)).collect();
        let n=mesh.positions.len();
        let pair=mesh.edit_mirror_map(&state,0,true,MIRROR_EPSILON,vec![-1;n]);
        let sum=mesh.positions.iter().zip(&work.selected).zip(&work.hidden)
            .filter_map(|((&p,&s),&h)|(s!=0&&h==0).then_some(p)).sum::<glam::Vec3>();
        let mut mapped=vec![None;n];
        for (i,&p) in mesh.positions.iter().enumerate() {
            if work.hidden[i]!=0||(!proportional&&work.selected[i]==0) {continue;}
            let in_quadrant=(0..3).all(|a|axis&(1<<a)==0||p[a]*(if sum[a]<0. {-1.}else{1.})>=-MIRROR_EPSILON);
            let Ok(j)=usize::try_from(pair[i]) else{continue;};
            if in_quadrant&&i!=j&&work.hidden[j]==0&&mapped[i].is_none()&&mapped[j].is_none() {
                mapped[j]=Some((i,axis));
            }
        }
        Self{axis,mapped}
    }

    pub(super) fn copies(&self)->impl Iterator<Item=(usize,usize)>+'_ {
        self.mapped.iter().enumerate().filter_map(|(dst,entry)|entry.map(|(src,_)|(dst,src)))
    }

    pub(super) fn topological(work: &EditWork, axis: u8, proportional: bool, mesh: &Mesh) -> Self {
        let points = work.coords.as_chunks::<3>().0;
        let sum = points.iter().enumerate().filter(|&(i, _)| work.hidden[i] == 0 && work.selected[i] != 0)
            .map(|(_, p)| glam::Vec3::from_array(*p)).sum::<glam::Vec3>();
        let direction = sum.to_array().map(|x| if x < 0. { -1. } else { 1. });
        let mut indices = ba_core::dom::topology_mirror_vertices(mesh);
        let single = axis.count_ones() == 1;
        for (i, partner) in indices.iter_mut().enumerate() {
            *partner = partner.filter(|&j| i != j && work.hidden[i] == 0 && work.hidden[j] == 0
                && (!single || proportional || work.selected[i] != 0));
        }
        let mut mapped = vec![None; points.len()];
        for a in 0..3 {
            let flag = 1 << a;
            if axis & flag == 0 { continue; }
            for (i, &partner) in indices.iter().enumerate() {
                let Some(j) = partner else { continue; };
                if !proportional && work.selected[i] == 0 || mapped[j].is_some()
                    || mapped[i].is_some_and(|(_, mask)| mask & flag != 0)
                    || !(0..3).all(|b| axis & (1 << b) == 0 || direction[b] * points[i][b] >= -MIRROR_EPSILON)
                { continue; }
                mapped[j] = Some((i, flag));
            }
        }
        if !single && mapped.iter().any(Option::is_some) {
            for a in 0..3 {
                let flag = 1 << a;
                if axis & flag == 0 { continue; }
                for (i, &partner) in indices.iter().enumerate() {
                    if let (Some(j), Some((source, mask))) = (partner, mapped[i]) && mask & flag == 0 {
                        mapped[j] = Some((source, mask | flag | mapped[j].map_or(0, |(_, mask)| mask)));
                    }
                }
            }
        }
        Self { axis, mapped }
    }

    pub(super) fn destination(&self, i: usize, original: &[f32; 3], output: &[[f32; 3]]) -> [f32; 3] {
        if let Some((source, mask)) = self.mapped[i] {
            return std::array::from_fn(|j| if mask & (1 << j) != 0 { -output[source][j] } else { output[source][j] });
        }
        std::array::from_fn(|j| if self.axis & (1 << j) != 0 && original[j].abs() < MIRROR_EPSILON { 0. } else { output[i][j] })
    }

    pub(super) fn is_destination(&self, i: usize) -> bool { self.mapped[i].is_some() }
}

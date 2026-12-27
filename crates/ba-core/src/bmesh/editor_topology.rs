use super::*;
use std::{cmp::Ordering, collections::BinaryHeap, ops::Range};

pub(super) fn swap_order(order: &[usize]) -> (Vec<usize>, Vec<(usize, usize)>) {
    let mut inverse = vec![0; order.len()];
    for (new, &old) in order.iter().enumerate() { inverse[old] = new; }
    let mut work = inverse.clone();
    let mut swaps = Vec::new();
    for i in 0..work.len() {
        while work[i] != i {
            let j = work[i];
            swaps.push((i, j));
            work.swap(i, j);
        }
    }
    (inverse, swaps)
}

pub(super) fn apply_swaps<T>(values: &mut [T], swaps: &[(usize, usize)]) {
    for &(a, b) in swaps { values.swap(a, b); }
}

fn dominant(p: Vec3) -> usize {
    if p.x > p.y { if p.x > p.z { 0 } else { 2 } }
    else if p.y > p.z { 1 } else { 2 }
}

struct Group {
    faces: Range<usize>,
    leaf: bool,
}

fn partition<T>(values: &mut [T], test: impl Fn(&T) -> bool) -> usize {
    let (mut a, mut b) = (0, values.len());
    while a < b {
        if test(&values[a]) { a += 1; continue; }
        loop {
            b -= 1;
            if a == b { return a; }
            if test(&values[b]) { break; }
        }
        values.swap(a, b);
        a += 1;
    }
    a
}

fn split_groups(
    mesh: &Mesh, order: &mut [usize], centers: &[Vec3], bounds: Option<(Vec3, Vec3)>,
    groups: &mut Vec<Group>, i: usize, depth: usize,
) {
    let range = groups[i].faces.clone();
    let faces = &mut order[range.clone()];
    if faces.is_empty() { return; }
    let split = if faces.len() <= 2500 || depth >= 99 {
        let material = mesh.faces[faces[0]].material;
        if faces.iter().all(|&f| mesh.faces[f].material == material) { return; }
        partition(faces, |&f| mesh.faces[f].material == material)
    } else {
        let (min, max) = bounds.unwrap_or_else(|| faces.iter().fold(
            (Vec3::splat(f32::MAX), Vec3::splat(-f32::MAX)),
            |(a, b), &f| (a.min(centers[f]), b.max(centers[f])),
        ));
        let axis = dominant(max - min);
        let mid = (min[axis] + max[axis]) * 0.5;
        partition(faces, |&f| centers[f][axis] >= mid)
    };
    let child = groups.len();
    groups[i].leaf = false;
    groups.push(Group { faces: range.start..range.start + split, leaf: true });
    groups.push(Group { faces: range.start + split..range.end, leaf: true });
    split_groups(mesh, order, centers, None, groups, child, depth + 1);
    split_groups(mesh, order, centers, None, groups, child + 1, depth + 1);
}

impl Mesh {
    /// Organize polygons into spatial PBVH leaves and points by their first leaf.
    pub fn reorder_edit_mesh_spatially(&mut self, state: &mut EditSelection) -> bool {
        if self.positions.is_empty() || self.faces.is_empty() { return false; }
        let mut lo = Vec3::splat(f32::MAX);
        let mut hi = Vec3::splat(-f32::MAX);
        let centers: Vec<_> = self.faces.iter().map(|f| {
            let (min, max) = f.corners.iter().fold((Vec3::splat(f32::MAX), Vec3::splat(-f32::MAX)), |(a, b), c| {
                let p = self.positions[c.vertex];
                (a.min(p), b.max(p))
            });
            lo = lo.min(min);
            hi = hi.max(max);
            (min + max) * 0.5
        }).collect();
        let mut face_ids: Vec<_> = (0..self.faces.len()).collect();
        let mut groups = vec![Group { faces: 0..face_ids.len(), leaf: true }];
        split_groups(self, &mut face_ids, &centers, Some((lo, hi)), &mut groups, 0, 0);
        let mut local = Vec::new();
        let mut face_order = Vec::with_capacity(self.faces.len());
        let mut vert_order = Vec::with_capacity(self.positions.len());
        let mut seen = vec![false; self.positions.len()];
        for group in groups.into_iter().filter(|g| g.leaf) {
            let faces = &face_ids[group.faces];
            face_order.extend_from_slice(faces);
            local.clear();
            for &f in faces {
                for c in &self.faces[f].corners {
                    if !std::mem::replace(&mut seen[c.vertex], true) { local.push(c.vertex); }
                }
            }
            local.sort_unstable();
            vert_order.extend_from_slice(&local);
        }
        vert_order.extend(seen.into_iter().enumerate().filter_map(|(i, seen)| (!seen).then_some(i)));
        let (v, vs) = swap_order(&vert_order);
        let (f, fs) = swap_order(&face_order);
        if vs.is_empty() && fs.is_empty() { return false; }
        apply_swaps(&mut self.positions, &vs);
        if !self.attrs.vertex_weights.is_empty() { apply_swaps(&mut self.attrs.vertex_weights, &vs); }
        for shape in &mut self.attrs.shape_keys { apply_swaps(&mut shape.deltas, &vs); }
        for attr in &mut self.attrs.point_attrs { apply_swaps(&mut attr.values, &vs); }
        for attr in &mut self.attrs.face_attrs { apply_swaps(&mut attr.values, &fs); }
        for attr in &mut self.attrs.corner_attrs { apply_swaps(&mut attr.values, &fs); }
        apply_swaps(&mut self.faces, &fs);
        self.attrs.remap_edges(&v);
        for edge in &mut self.edges { *edge = edge.map(|i| v[i]); }
        for face in &mut self.faces { for c in &mut face.corners { c.vertex = v[c.vertex]; } }
        for values in [&mut state.flags[0], &mut state.hidden[0]] { apply_swaps(values, &vs); }
        for values in [&mut state.flags[2], &mut state.hidden[2]] { apply_swaps(values, &fs); }
        for [d, i] in &mut state.history { *i = match d { 0 => v[*i], 2 => f[*i], _ => *i }; }
        state.active_face = state.active_face.map(|i| f[i]);
        true
    }

    pub fn polybuild_vertex_pair(&self, state: &EditSelection, vertex: usize) -> Option<[usize; 2]> {
        let mut boundary = Vec::new();
        let mut wire = Vec::new();
        let uses = self.uses();
        for (i, edge) in self.edges.iter().enumerate() {
            if !edge.contains(&vertex) || state.hidden[1][i] != 0 { continue; }
            match uses.get(&key(edge[0], edge[1])).map(Vec::len) {
                None => wire.push(i),
                Some(1) => boundary.push(i),
                _ => {}
            }
        }
        let mut pair: [usize; 2] = boundary.try_into().or_else(|_| wire.try_into()).ok()?;
        let length = |i: usize| {
            let [a,b] = self.edges[i];
            self.positions[a].distance_squared(self.positions[b])
        };
        if length(pair[0]) < length(pair[1]) { pair.swap(0, 1); }
        Some(pair)
    }

    pub fn polybuild_face(
        &mut self, state: &EditSelection, element: Option<[usize; 2]>, position: Vec3, quads: bool,
    ) -> (usize, bool) {
        let uses = self.uses();
        let mut template = None;
        let mut verts = Vec::new();
        let mut clear = true;
        let new = self.positions.len();
        match element {
            Some([1, i]) => {
                let [a, b] = self.edges[i];
                let k = key(a, b);
                if let Some(&(f, corner)) = uses.get(&k).and_then(|row| row.first()) {
                    if quads && self.faces[f].corners.len() == 3 {
                        let edge = self.positions[b] - self.positions[a];
                        let len = edge.length_squared();
                        let factor = if len != 0.0 { (position - self.positions[a]).dot(edge) / len } else { 0.0 };
                        let v = self.split_edge_radial(i, a, factor.clamp(0.0, 1.0), position, &uses[&k]);
                        return (v, true);
                    }
                    template = Some((f, self.faces[f].corners[corner].vertex == a));
                }
                verts.extend([a, b, new]);
                if template.is_some_and(|(_, flip)| flip) { verts.swap(0, 1); }
            }
            Some([0, v]) => {
                if let Some([edge_a, edge_b]) = self.polybuild_vertex_pair(state, v) {
                    let other = |i: usize| { let [a,b] = self.edges[i]; if a == v { b } else { a } };
                    let (mut a, mut b) = (other(edge_a), other(edge_b));
                    template = uses.get(&key(v,a)).and_then(|row| row.first())
                        .map(|&(f,c)| (f, self.faces[f].corners[c].vertex == v));
                    if template.is_some_and(|(_, flip)| flip) { std::mem::swap(&mut a, &mut b); }
                    verts.extend([v, a, new, b]);
                } else {
                    self.edges.push([v, new]);
                    clear = false;
                }
            }
            _ => {}
        }
        self.positions.push(position);
        self.attrs.push_vert_default();
        if !verts.is_empty() {
            let mut face = Face::new(verts);
            if let Some((f, _)) = template {
                face.material = self.faces[f].material;
                face.smooth = self.faces[f].smooth;
                let data = self.attrs.capture_face(f);
                let rows = vec![self.attrs.corner_attrs.iter().map(|a| a.default).collect(); face.corners.len()];
                self.attrs.push_face(&data, &rows);
                self.faces.push(face);
            } else {
                self.push_blank_face(face);
            }
            self.rebuild(&FxHashSet::default());
        }
        (new, clear)
    }

    pub fn polybuild_remove(&mut self, domain: usize, index: usize, dissolve: bool) -> Result<bool> {
        use serde_json::json;
        let ids = BTreeSet::from([index]);
        match (domain, dissolve) {
            (2, false) => {
                self.delete_selected(&json!({"type": "FACE"}), &Selection { domain: Domain::Face, ids })?;
            }
            (1, true) => {
                let [a, b] = self.edges[index];
                if self.uses().get(&key(a, b)).is_none_or(|row| row.len() != 2) { return Ok(false); }
                self.dissolve(&json!({"op": "dissolve_edges", "use_verts": false}), &Selection { domain: Domain::Edge, ids })?;
            }
            (0, _) => {
                let pair: Vec<_> = self.edges.iter().filter(|e| e.contains(&index)).take(3).collect();
                let uses = self.uses();
                if pair.len() == 2 && (dissolve || pair.iter().any(|&&[a, b]| uses.contains_key(&key(a, b)))) {
                    let [a, b] = *pair[0];
                    let target = if a == index { b } else { a };
                    self.weld_explicit(&json!({"targetmap": [[index, target]]}))?;
                } else {
                    self.dissolve(&json!({"op": "dissolve_verts", "use_face_split": false, "use_boundary_tear": false}), &Selection { domain: Domain::Vert, ids })?;
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Insert one vertex in an existing edge and all radial face loops.
    pub fn split_editor_edge(&mut self, edge: usize, from: usize, factor: f32, position: Vec3) -> usize {
        let [a, b] = self.edges[edge];
        let k = key(a, b);
        let faces = self.uses().remove(&k).unwrap_or_default();
        self.split_edge_radial(edge, from, factor, position, &faces)
    }

    pub(super) fn split_edge_radial(&mut self, edge: usize, from: usize, factor: f32, position: Vec3, faces: &[(usize, usize)]) -> usize {
        let [a, b] = self.edges[edge];
        let k = key(a, b);
        let to = if from == a { b } else { a };
        let v = self.add_lerp(from, to, factor, position);
        self.edges[edge] = if from == a { [v, b] } else { [a, v] };
        self.edges.push([from, v]);
        self.attrs.propagate_edge_split(k, &[from, v, to]);
        for attr in &mut self.attrs.edge_attrs { attr.values.remove(&k); }
        for &(f, _) in faces {
            let face = &mut self.faces[f];
            let Some(i) = face.pairs().position(|(a, b)| key(a.vertex, b.vertex) == k) else { continue; };
            let j = (i + 1) % face.corners.len();
            let t = if face.corners[i].vertex == from { factor } else { 1.0 - factor };
            let uv = face.corners[i].uv.lerp(face.corners[j].uv, t);
            face.corners.insert(i + 1, Corner { vertex: v, uv });
            for attr in &mut self.attrs.corner_attrs {
                let row = &mut attr.values[f];
                let value = attrs::AttrElem::lerp(row[i], row[j], t, attr.name == "custom_normal");
                row.insert(i + 1, value);
            }
        }
        v
    }

    /// Extend selected ends by splitting the edge nearest to the mouse ray.
    pub fn rip_edit_edges(&mut self, state: &mut EditSelection, world: glam::Mat4, origin: Vec3, dir: Vec3, mode: u8) -> bool {
        let selected: Vec<_> = state.domain_ids(0).collect();
        if selected.is_empty() { return false; }
        let uses = self.uses();
        let mut edges = vec![Vec::new(); self.positions.len()];
        let mut initial = Vec::with_capacity(self.edges.len());
        for (i, &[a, b]) in self.edges.iter().enumerate() {
            initial.push(key(a, b));
            if state.hidden[1][i] != 0 { continue; }
            edges[a].push(i);
            edges[b].push(i);
        }
        let dir = dir.normalize_or_zero();
        let size = self.positions.len();
        for v in selected {
            let mut selected_edges = edges[v].iter().copied().filter(|&i| state.flags[1][i] != 0);
            let explicit = selected_edges.next();
            if selected_edges.next().is_some() { continue; }
            let nearest = explicit.or_else(|| {
                let p = world.transform_point3(self.positions[v]);
                let ray = (origin + dir * dir.dot(p - origin) - p).normalize_or_zero();
                let mut best = None;
                let mut dot = f32::NEG_INFINITY;
                for &edge in &edges[v] {
                    let [a, b] = self.edges[edge];
                    let other = if a == v { b } else { a };
                    let q = (world.transform_point3(self.positions[other]) - p).normalize_or_zero();
                    let candidate = q.dot(ray);
                    if candidate > dot { dot = candidate; best = Some(edge); }
                }
                best
            });
            let Some(edge) = nearest else { continue; };
            self.split_edge_radial(edge, v, 0.0, self.positions[v], uses.get(&initial[edge]).map_or(&[], Vec::as_slice));
            state.flags[0][v] = 0;
            state.flags[0].push(1);
            state.hidden[0].push(0);
            state.flags[1].push(0);
            state.hidden[1].push(0);
        }
        if self.positions.len() == size { return false; }
        state.history.clear();
        state.reconcile(self, mode);
        true
    }

    /// Rotate only selected, manifold diagonals shared by two selected triangles.
    pub fn beautify_edit_triangles(&mut self, state: &mut EditSelection, angle: f32) -> bool {
        self.beautify_edit_triangles_between(state,angle,None)
    }

    pub(super) fn beautify_edit_triangles_between(
        &mut self,state:&EditSelection,angle:f32,side:Option<&FxHashSet<usize>>,
    )->bool {
        let mut lookup: FxHashMap<_, _> = self.edges.iter().enumerate().map(|(i, &[a, b])| (key(a, b), i)).collect();
        let mut radial = vec![Vec::new(); self.edges.len()];
        for (i, face) in self.faces.iter().enumerate() {
            for (a, b) in face.pairs() { radial[lookup[&key(a.vertex, b.vertex)]].push(i); }
        }
        let mut candidates = vec![false; self.edges.len()];
        let mut versions = vec![0; self.edges.len()];
        let mut heap = BinaryHeap::new();
        let mut visited: FxHashSet<(usize, Edge, Edge)> = FxHashSet::default();
        for edge in state.domain_ids(1) {
            let [a, b] = self.edges[edge];
            let [f, g] = radial[edge].as_slice() else { continue; };
            let (f, g) = (*f, *g);
            if self.faces[f].corners.len() != 3 || self.faces[g].corners.len() != 3 || state.flags[2][f] == 0 || state.flags[2][g] == 0 { continue; }
            if angle < std::f32::consts::PI {
                let f = self.faces[f].area(&self.positions).normalize_or_zero();
                let g = self.faces[g].area(&self.positions).normalize_or_zero();
                if f.angle_between(g) >= angle { continue; }
            }
            if a == b { continue; }
            candidates[edge] = true;
            if let Some((cost, _)) = self.diagonal_cost(edge, &radial,side) { heap.push(Rotation(cost, edge, 0)); }
        }
        let mut changed = false;
        while let Some(Rotation(_, edge, version)) = heap.pop() {
            if versions[edge] != version { continue; }
            let Some((_, [x, a, y, b])) = self.diagonal_cost(edge, &radial,side) else { continue; };
            let current = key(a, b);
            let next = key(x, y);
            if lookup.contains_key(&next) || !visited.insert((edge, next, current)) { continue; }
            let (f, g) = (radial[edge][0], radial[edge][1]);
            let order = [[x, a, y], [x, y, b]];
            let old_faces = [self.faces[f].clone(), self.faces[g].clone()];
            let old_data = [self.attrs.capture_face_corners(f, 3), self.attrs.capture_face_corners(g, 3)];
            for index in [f, g] {
                for (a, b) in self.faces[index].pairs() {
                    let e = lookup[&key(a.vertex, b.vertex)];
                    radial[e].retain(|&i| i != index);
                }
            }
            lookup.remove(&current);
            lookup.insert(next, edge);
            self.edges[edge] = [x, y];
            for attr in &mut self.attrs.edge_attrs {
                if let Some(value) = attr.values.remove(&current) { attr.values.insert(next, value); }
            }
            for (j, index) in [f, g].into_iter().enumerate() {
                for (i, v) in order[j].into_iter().enumerate() {
                    let (s, corner) = [j, 1 - j].into_iter().find_map(|s|
                        old_faces[s].corners.iter().position(|c| c.vertex == v).map(|i| (s, i))).unwrap();
                    self.faces[index].corners[i] = old_faces[s].corners[corner];
                    for (layer, &value) in self.attrs.corner_attrs.iter_mut().zip(&old_data[s][corner]) {
                        layer.values[index][i] = value;
                    }
                }
                for (a, b) in self.faces[index].pairs() { radial[lookup[&key(a.vertex, b.vertex)]].push(index); }
            }
            for endpoints in [key(x, a), key(a, y), key(y, b), key(b, x)] {
                let i = lookup[&endpoints];
                if !candidates[i] { continue; }
                versions[i] += 1;
                if let Some((cost, [xa, va, xb, vb])) = self.diagonal_cost(i, &radial,side)
                    && !visited.contains(&(i, key(xa, xb), key(va, vb)))
                { heap.push(Rotation(cost, i, versions[i])); }
            }
            changed = true;
        }
        changed
    }

    fn diagonal_cost(
        &self,index:usize,radial:&[Vec<usize>],side:Option<&FxHashSet<usize>>,
    )->Option<(f32,[usize;4])> {
        let [f, g] = radial[index].as_slice() else { return None; };
        let [p, q] = self.edges[index];
        let f = &self.faces[*f];
        let g = &self.faces[*g];
        let (a, b) = f.pairs().find_map(|(a, b)| (key(a.vertex, b.vertex) == key(p, q)).then_some((a.vertex, b.vertex)))?;
        let y = f.corners.iter().find(|c| c.vertex != a && c.vertex != b)?.vertex;
        let x = g.corners.iter().find(|c| c.vertex != a && c.vertex != b)?.vertex;
        if x == y || !g.pairs().any(|(v, w)| v.vertex == b && w.vertex == a) { return None; }
        let order = [x, a, y, b];
        let [x, a, y, b] = order.map(|i| self.positions[i]);
        if let Some(side)=side {
            if side.contains(&order[0])==side.contains(&order[2]) {return None;}
            let normal=|a:Vec3,b:Vec3,c:Vec3|(b-a).cross(c-a).try_normalize();
            let [n1,n2]=[normal(x,a,y)?,normal(x,y,b)?];
            let old1=normal(a,y,b).unwrap_or(Vec3::ZERO);
            let old2=normal(a,b,x).unwrap_or(Vec3::ZERO);
            let angle=|u:Vec3,v:Vec3|u.dot(v).clamp(-1.,1.).acos();
            let cost=angle(n1,n2)-angle(old1,old2);
            return (cost<0.).then_some((cost,order));
        }
        let normal = (y - a).cross(b - a) + (b - a).cross(x - a);
        let size = normal.length();
        if size == 0.0 { return None; }
        let normal = normal / size;
        let u = normal.any_orthonormal_vector();
        let v = normal.cross(u);
        let [x, a, y, b] = [x, a, y, b].map(|p| Vec2::new(u.dot(p), v.dot(p)));
        let area = |p: Vec2, q: Vec2, r: Vec2| (q - p).perp_dot(r - p);
        let old = [area(a, y, b), area(a, b, x)];
        let new = [area(x, a, y), area(x, y, b)];
        let sign = |x| if x > 1e-5 { 1 } else if x < -1e-5 { -1 } else { 0 };
        if sign(old[0] / size) + sign(old[1] / size) == 0
            || (old[0] >= 0.0) != (old[1] >= 0.0) || (new[0] >= 0.0) != (new[1] >= 0.0)
            || new.iter().any(|a| a.abs() <= 1e-12)
        { return None; }
        if old.iter().any(|a| a.abs() <= 1e-12) { return Some((-f32::MAX, order)); }
        let ring = [x.distance(a), a.distance(y), y.distance(b), b.distance(x)];
        let diagonal = a.distance(b);
        let old_cost = old[0].abs() / (ring[1] + ring[2] + diagonal) + old[1].abs() / (ring[3] + ring[0] + diagonal);
        let diagonal = x.distance(y);
        let new_cost = new[0].abs() / (ring[0] + ring[1] + diagonal) + new[1].abs() / (ring[2] + ring[3] + diagonal);
        (old_cost < new_cost).then_some((old_cost - new_cost, order))
    }
}

struct Rotation(f32, usize, usize);
impl Eq for Rotation {}
impl PartialEq for Rotation { fn eq(&self, other: &Self) -> bool { self.cmp(other) == Ordering::Equal } }
impl PartialOrd for Rotation { fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) } }
impl Ord for Rotation {
    fn cmp(&self, other: &Self) -> Ordering {
        other.0.total_cmp(&self.0).then_with(|| other.1.cmp(&self.1)).then_with(|| self.2.cmp(&other.2))
    }
}

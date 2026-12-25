use super::*;

#[derive(Hash, Eq, PartialEq)]
enum FaceKey {
    Short([usize; 4]),
    Long(Vec<usize>),
}

fn face_key(face: &Face) -> FaceKey {
    if face.corners.len() <= 4 {
        let mut vertices = [usize::MAX; 4];
        for (slot, c) in vertices.iter_mut().zip(&face.corners) { *slot = c.vertex; }
        vertices.sort_unstable();
        FaceKey::Short(vertices)
    } else {
        let mut vertices: Vec<_> = face.corners.iter().map(|c| c.vertex).collect();
        vertices.sort_unstable();
        FaceKey::Long(vertices)
    }
}

impl Mesh {
    pub(super) fn loose(&self) -> Vec<bool> {
        let mut loose = vec![true; self.positions.len()];
        for &i in self.edges.iter().flatten() {
            loose[i] = false;
        }
        loose
    }
    pub(super) fn remove_unused(&mut self, keep: Vec<bool>) {
        self.compact_vertices(keep);
    }

    pub(super) fn compact_vertices(&mut self, mut keep: Vec<bool>) -> Option<Vec<usize>> {
        keep.resize(self.positions.len(), false);
        for &i in self.edges.iter().flatten() {
            keep[i] = true;
        }
        for f in &self.faces {
            for c in &f.corners { keep[c.vertex] = true; }
        }
        if keep.iter().all(|&used| used) {
            return None;
        }
        let mut map = vec![usize::MAX; keep.len()];
        let mut n = 0;
        for (i, &k) in keep.iter().enumerate() {
            if k {
                map[i] = n;
                self.positions[n] = self.positions[i];
                n += 1;
            }
        }
        self.positions.truncate(n);
        self.attrs.compact_verts(&keep);
        self.remap(&map);
        Some(map)
    }
    fn remap(&mut self, map: &[usize]) {
        for i in self.edges.iter_mut().flatten() {
            *i = map[*i];
        }
        for f in &mut self.faces {
            for c in &mut f.corners {
                c.vertex = map[c.vertex];
            }
        }
        self.attrs.remap_edges(map);
    }

    // BMesh remove_doubles preserves the target; the Edit Mode operator can
    // explicitly snap it to the centroid and average its point data.
    pub(super) fn weld(
        &mut self,
        ids: &BTreeSet<usize>,
        radius: f32,
        use_centroid: bool,
    ) -> Result<()> {
        ensure!(radius.is_finite() && radius >= 0., "invalid weld distance");
        let mut cells = FxHashMap::<[i64; 3], usize>::with_capacity_and_hasher(ids.len(), Default::default());
        let mut next = vec![usize::MAX; self.positions.len()];
        let mut map = (0..self.positions.len()).collect::<Vec<_>>();
        let mut keep = self.loose();
        let mut clusters: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &i in ids {
            let p = self.positions[i].as_dvec3();
            let (cell, reach) = if radius == 0. {
                (self.positions[i].to_array().map(|v| if v == 0. { 0 } else { i64::from(v.to_bits()) }), 0)
            } else {
                ((p / radius as f64).floor().as_i64vec3().to_array(), 1)
            };
            let mut target = i;
            for x in -reach..=reach {
                for y in -reach..=reach {
                    for z in -reach..=reach {
                        let at = [
                            cell[0].saturating_add(x),
                            cell[1].saturating_add(y),
                            cell[2].saturating_add(z),
                        ];
                        if let Some(&head) = cells.get(&at) {
                            let mut j = head;
                            while j != usize::MAX {
                                if p.distance(self.positions[j].as_dvec3()) <= radius as f64 {
                                    target = target.min(j);
                                }
                                j = next[j];
                            }
                        }
                    }
                }
            }
            if target == i {
                if let Some(head) = cells.insert(cell, i) { next[i] = head; }
            } else {
                map[i] = target;
                keep[target] |= keep[i];
                keep[i] = false;
                clusters.entry(target).or_insert_with(|| vec![target]).push(i);
            }
        }
        if clusters.is_empty() {
            let mut seen = FxHashSet::with_capacity_and_hasher(self.faces.len(), Default::default());
            if self.faces.iter().all(|face| seen.insert(face_key(face))) {
                return Ok(());
            }
        }
        for (anchor, members) in clusters {
            let inv = 1.0 / members.len() as f32;
            let centroid = members.iter().map(|&v| self.positions[v]).sum::<Vec3>() * inv;
            let rep = if members.len() == 2 {
                anchor
            } else {
                // On equal distances Blender retains the earlier mesh vertex.
                members.iter().copied().min_by(|&a, &b| {
                    self.positions[a].distance_squared(centroid)
                        .total_cmp(&self.positions[b].distance_squared(centroid))
                        .then(a.cmp(&b))
                }).unwrap()
            };
            if rep != anchor {
                keep[rep] = keep[anchor];
                keep[anchor] = false;
                for &v in &members {
                    map[v] = rep;
                }
            }
            if !use_centroid {
                continue;
            }
            self.positions[rep] = centroid;
            let sources: Vec<(usize, f32)> = members.iter().map(|&v| (v, inv)).collect();
            if !self.attrs.vertex_weights.is_empty() {
                self.attrs.vertex_weights[rep] =
                    attrs::blend_weights(&sources, &self.attrs.vertex_weights);
            }
            for sk in &mut self.attrs.shape_keys {
                let d = members
                    .iter()
                    .map(|&v| sk.deltas.get(v).copied().unwrap_or(Vec3::ZERO))
                    .sum::<Vec3>()
                    * inv;
                if let Some(slot) = sk.deltas.get_mut(rep) {
                    *slot = d;
                }
            }
            for attr in &mut self.attrs.point_attrs {
                let is_normal = attr.name == "custom_normal";
                let items: Vec<(attrs::AttrElem, f32)> = members
                    .iter()
                    .filter_map(|&v| attr.values.get(v).copied().map(|el| (el, inv)))
                    .collect();
                if let Some(val) = attrs::AttrElem::bary(&items, is_normal)
                    && let Some(slot) = attr.values.get_mut(rep)
                {
                    *slot = val;
                }
            }
        }
        self.weld_map(&map, keep);
        Ok(())
    }

    pub(super) fn weld_connected(&mut self, ids: Option<&[i32]>, distance: f32) -> Result<()> {
        let n = self.positions.len();
        let count = ids.map_or(n, <[i32]>::len);
        let selected = || (0..count).map(move |i| ids.map_or(i, |ids| ids[i] as usize));
        ensure!(selected().all(|i| i < n), "BMesh element index out of bounds");
        if count < 2 || distance <= 0. {
            return Ok(());
        }
        let mut pending = vec![false; n];
        for i in selected() { pending[i] = true; }
        let mut links = vec![(Vec::new(), Vec::new()); n];
        for &[a, b] in &self.edges {
            if pending[a] && pending[b] {
                links[a].0.push(b);
                links[b].0.push(a);
            }
        }
        for (i, face) in self.faces.iter().enumerate().filter(|(_, face)| face.corners.len() > 3) {
            for c in &face.corners {
                if pending[c.vertex] { links[c.vertex].1.push(i); }
            }
        }
        let mut map: Vec<_> = (0..n).collect();
        let mut keep = vec![true; n];
        let mut seen_faces = vec![usize::MAX; self.faces.len()];
        let mut stack = Vec::new();
        let mut changed = false;
        let distance_squared = distance * distance;
        for root in selected() {
            if !std::mem::take(&mut pending[root]) { continue; }
            let origin = self.positions[root];
            stack.push(root);
            while let Some(vertex) = stack.pop() {
                let mut visit = |other: usize| {
                    if pending[other] && origin.distance_squared(self.positions[other]) < distance_squared {
                        pending[other] = false;
                        map[other] = root;
                        keep[other] = false;
                        changed = true;
                        stack.push(other);
                    }
                };
                for &other in &links[vertex].0 { visit(other); }
                for &i in &links[vertex].1 {
                    if seen_faces[i] == root { continue; }
                    seen_faces[i] = root;
                    for c in &self.faces[i].corners { visit(c.vertex); }
                }
            }
        }
        if changed { self.weld_map(&map, keep); }
        Ok(())
    }

    pub(super) fn weld_map(&mut self, map: &[usize], keep: Vec<bool>) {
        self.weld_map_with_wires(map, keep, false);
    }

    pub(super) fn weld_map_with_wires(&mut self, map: &[usize], keep: Vec<bool>, preserve_wires: bool) {
        // Merge operators strip collapsed polygon edges; the edge-collapse operator keeps them.
        let old = if preserve_wires {
            FxHashSet::default()
        } else {
            self.face_edges()
                .into_iter()
                .map(|[a, b]| key(map[a], map[b]))
                .collect()
        };
        self.remap(map);
        self.edges.retain(|[a, b]| a != b);
        let mut seen = FxHashSet::with_capacity_and_hasher(self.faces.len(), Default::default());
        let mut removed = FxHashSet::default();
        let mut local = FxHashSet::default();
        for (i, face) in self.faces.iter_mut().enumerate() {
            let corners = &mut face.corners;
            if corners.len() <= 8 {
                let mut j = 0;
                while j < corners.len() {
                    if corners[..j].iter().any(|c| c.vertex == corners[j].vertex) {
                        corners.remove(j);
                        for layer in &mut self.attrs.corner_attrs { layer.values[i].remove(j); }
                    } else { j += 1; }
                }
            } else {
                local.clear();
                let mut dropped = Vec::new();
                let mut j = 0;
                corners.retain(|c| {
                    let unique = local.insert(c.vertex);
                    if !unique { dropped.push(j); }
                    j += 1;
                    unique
                });
                for layer in &mut self.attrs.corner_attrs {
                    let mut j = 0;
                    let mut next = dropped.iter().peekable();
                    layer.values[i].retain(|_| {
                        let keep = next.next_if(|&&i| i == j).is_none();
                        j += 1;
                        keep
                    });
                }
            }
            if corners.len() < 3 || !seen.insert(face_key(face)) { removed.insert(i); }
        }
        if !removed.is_empty() { self.retain_faces(|i| !removed.contains(&i)); }
        self.rebuild(&old);
        self.remove_unused(keep);
    }

    pub(super) fn triangulate(&mut self, op: &Value, ids: &BTreeSet<usize>) -> Result<()> {
        let old_faces = std::mem::take(&mut self.faces);
        let old_face_attrs: Vec<_> = (0..old_faces.len())
            .map(|fi| self.attrs.capture_face(fi))
            .collect();
        let old_corner_attrs: Vec<_> = old_faces
            .iter()
            .enumerate()
            .map(|(fi, f)| self.attrs.capture_face_corners(fi, f.corners.len()))
            .collect();
        self.attrs.clear_faces();

        let mut tris = vec![];
        for (i, ((f, f_attr), c_attrs)) in old_faces
            .into_iter()
            .zip(old_face_attrs)
            .zip(old_corner_attrs)
            .enumerate()
        {
            let c = &f.corners;
            if !ids.contains(&i) || c.len() == 3 {
                self.faces.push(f);
                self.attrs.push_face(&f_attr, &c_attrs);
                continue;
            }
            let p = |i: usize| self.positions[c[i].vertex];
            crate::triangulate::triangles(c.len(), |i| p(i).to_array(), &mut tris)?;
            if c.len() == 4 {
                let primary = p(0).distance_squared(p(2));
                let alternate = p(1).distance_squared(p(3));
                let alternate = match op["quad_method"].as_str() {
                    Some("FIXED") => false,
                    Some("ALTERNATE") => true,
                    Some("LONG_EDGE") => alternate >= primary,
                    Some("SHORT_EDGE") => alternate <= primary,
                    _ => {
                        let area = f.area(&self.positions);
                        let convex = (0..4).all(|j| {
                            (p((j + 1) % 4) - p(j))
                                .cross(p((j + 2) % 4) - p(j))
                                .dot(area)
                                > 0.
                        });
                        if convex { alternate <= primary } else { tris[0][2] == 3 }
                    }
                };
                tris = if alternate {
                    vec![[0, 1, 3], [1, 2, 3]]
                } else {
                    vec![[0, 1, 2], [0, 2, 3]]
                };
            }
            if c.len() > 4 && op["ngon_method"] != "EAR_CLIP" {
                improve(&mut tris, p, f.area(&self.positions));
            }
            for t in &tris {
                self.faces.push(f.child(t.map(|j| c[j])));
                let tri_ca: Vec<_> = t.iter().map(|&j| c_attrs[j].clone()).collect();
                self.attrs.push_face(&f_attr, &tri_ca);
            }
        }
        Ok(())
    }

    // Transport orientation across paired half-edges. Decide "out" per
    // connected component, using local coordinates for translated meshes.
    // Reverses all CORNER attributes in lockstep with reversed face corners!
    pub(super) fn orient(&mut self, ids: &BTreeSet<usize>) -> Result<()> {
        const MISSING: u32 = u32::MAX;
        const NONMANIFOLD: u32 = u32::MAX - 1;
        let mut first = FxHashMap::with_capacity_and_hasher(self.edges.len(), Default::default());
        let mut offsets = Vec::with_capacity(self.faces.len() + 1);
        let corners: usize = self.faces.iter().map(|f| f.corners.len()).sum();
        ensure!(corners < NONMANIFOLD as usize, "too many mesh corners");
        let mut opposite = Vec::<u32>::with_capacity(corners);
        let mut tags = Vec::with_capacity(corners);
        for (i, face) in self.faces.iter().enumerate() {
            offsets.push(opposite.len());
            for (a, b) in face.pairs() {
                let here = opposite.len() as u32;
                tags.push(((i as u32) << 1) | u32::from(a.vertex < b.vertex));
                let edge = packed_edge(key(a.vertex, b.vertex));
                match first.entry(edge) {
                    std::collections::hash_map::Entry::Vacant(row) => {
                        row.insert(here);
                        opposite.push(MISSING);
                    }
                    std::collections::hash_map::Entry::Occupied(row) => {
                        let a = *row.get();
                        let b = opposite[a as usize];
                        match b {
                            MISSING => {
                                opposite[a as usize] = here;
                                opposite.push(a);
                            }
                            NONMANIFOLD => opposite.push(NONMANIFOLD),
                            _ => {
                                opposite[a as usize] = NONMANIFOLD;
                                opposite[b as usize] = NONMANIFOLD;
                                opposite.push(NONMANIFOLD);
                            }
                        }
                    }
                }
            }
        }
        offsets.push(opposite.len());
        drop(first);
        const OUTSIDE: u8 = 0;
        const UNVISITED: u8 = 1;
        const FORWARD: u8 = 2;
        const FLIP: u8 = 3;
        let mut flips = vec![OUTSIDE; self.faces.len()];
        for &i in ids { flips[i] = UNVISITED; }
        let mut reverse = Vec::new();
        for &root in ids {
            if flips[root] != UNVISITED {
                continue;
            }
            let mut component = vec![root];
            flips[root] = FORWARD;
            let mut closed = true;
            let mut anchors = 0isize;
            let mut at = 0;
            while at < component.len() {
                let i = component[at];
                at += 1;
                let flip = flips[i] == FLIP;
                for k in offsets[i]..offsets[i + 1] {
                    let mate = opposite[k];
                    ensure!(mate != NONMANIFOLD, "nonmanifold edge");
                    if mate == MISSING {
                        closed = false;
                        continue;
                    }
                    let tag = tags[mate as usize];
                    let j = (tag >> 1) as usize;
                    let invert = flip ^ ((tag ^ tags[k]) & 1 == 0);
                    match flips[j] {
                        OUTSIDE => {
                            closed = false;
                            anchors += if invert { 1 } else { -1 };
                        }
                        UNVISITED => {
                            component.push(j);
                            flips[j] = if invert { FLIP } else { FORWARD };
                        }
                        direction => ensure!((direction == FLIP) == invert, "non-orientable surface"),
                    }
                }
            }
            let invert = if closed {
                let origin = self.positions[self.faces[root].corners[0].vertex].as_dvec3();
                let p = |c: Corner| self.positions[c.vertex].as_dvec3() - origin;
                let mut volume = 0.;
                for &i in &component {
                    let face = &self.faces[i];
                    let sign = if flips[i] == FLIP { -1. } else { 1. };
                    for (a, b) in face.pairs() {
                        volume += p(face.corners[0]).dot(p(a).cross(p(b))) * sign;
                    }
                }
                volume < 0.
            } else {
                anchors > 0
            };
            reverse.extend(component.into_iter().filter(|&i| (flips[i] == FLIP) ^ invert));
        }
        for i in reverse {
            self.faces[i].corners.reverse();
            self.attrs.reverse_face_corners(i);
        }
        Ok(())
    }
}

fn improve(tris: &mut [[usize; 3]], position: impl Fn(usize) -> Vec3, normal: Vec3) {
    let mut edges = BTreeMap::<Edge, (usize, usize)>::new();
    let mut used = vec![false; tris.len()];
    for i in 0..tris.len() {
        let t = tris[i];
        for k in 0..3 {
            let (a, b, c) = (t[k], t[(k + 1) % 3], t[(k + 2) % 3]);
            if let Some(&(j, d)) = edges.get(&[b, a]) {
                if used[j] {
                    continue;
                }
                let positive = |x, y, z| {
                    (position(y) - position(x))
                        .cross(position(z) - position(x))
                        .dot(normal)
                        > 0.
                };
                if position(c).distance_squared(position(d))
                    < position(a).distance_squared(position(b))
                    && positive(c, a, d)
                    && positive(d, b, c)
                {
                    tris[i] = [c, a, d];
                    tris[j] = [d, b, c];
                    used[i] = true;
                    used[j] = true;
                    break;
                }
            } else {
                edges.insert([a, b], (i, c));
            }
        }
    }
}
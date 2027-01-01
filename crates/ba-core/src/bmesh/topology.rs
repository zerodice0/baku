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

fn quad_triangles(p: impl Fn(usize) -> Vec3, quad: &str) -> [[usize; 3]; 2] {
    let [a,b,c,d]=[p(0),p(1),p(2),p(3)];
    let use_primary=match quad {
        "FIXED"=>true,
        "ALTERNATE"=>false,
        "LONG_EDGE"|"LONGEST_DIAGONAL"=>a.distance_squared(c)>b.distance_squared(d),
        "SHORT_EDGE"|"SHORTEST_DIAGONAL"=>a.distance_squared(c)<b.distance_squared(d),
        _=>{
            let on_primary=(b-a).cross(c-a).dot((c-a).cross(d-a));
            let on_alternate=(c-b).cross(d-b).dot((d-b).cross(a-b));
            if on_alternate<0. {true}
            else if on_primary<0. {false}
            else {
                let normal=(b-a).cross(c-a)+(c-a).cross(d-a);
                let n=normal.normalize_or_zero();
                let project=|v:Vec3|v-n*v.dot(n);
                let [b,c,d]=[project(b-a),project(c-a),project(d-a)];
                let [ab,bc,cd,da]=[b.length(),c.distance(b),d.distance(c),d.length()];
                let ac=c.length();
                let bd=b.distance(d);
                let score=|x:Vec3,y:Vec3,perimeter:f32|x.cross(y).length()/perimeter;
                score(b,c,ab+bc+ac)+score(c,d,ac+cd+da)
                    >score(c-b,d-b,bc+cd+bd)+score(d-b,-b,bd+da+ab)
            }
        }
    };
    let a=usize::from(!use_primary);
    [[a,a+1,a+2],[a,a+2,(a+3)%4]]
}

// Blender 5.3's `find_doubles` visits the balanced KD array in storage
// order, not input order. Its equal-coordinate partition swaps are visible
// in the surviving vertex, so a generic median partition changes results.
fn balance_weld_order(order: &mut [usize], point: &impl Fn(usize) -> Vec3, axis: usize) {
    if order.len() < 2 {
        return;
    }
    let mid = order.len() / 2;
    let (mut lo, mut hi) = (0, order.len() - 1);
    // The last-position pivot leaves strictly ascending input untouched.
    // Skip its quadratic partition loop without disturbing equal-key order.
    if order.windows(2).all(|w| point(w[0])[axis] < point(w[1])[axis]) {
        lo = hi;
    }
    while lo < hi {
        let pivot = point(order[hi])[axis];
        let (mut i, mut j) = (lo, hi);
        loop {
            while point(order[i])[axis] < pivot {
                i += 1;
            }
            j -= 1;
            while j > lo && point(order[j])[axis] > pivot {
                j -= 1;
            }
            if i >= j {
                break;
            }
            order.swap(i, j);
            i += 1;
        }
        order.swap(i, hi);
        if i >= mid {
            hi = i - 1;
        }
        if i <= mid {
            lo = i + 1;
        }
    }
    let (left, right) = order.split_at_mut(mid);
    let next = (axis + 1) % 3;
    balance_weld_order(left, point, next);
    balance_weld_order(&mut right[1..], point, next);
}

fn weld_neighbors(
    order: &[usize],
    point: &impl Fn(usize) -> Vec3,
    center: Vec3,
    radius: f32,
    radius_sq: f32,
    axis: usize,
    visit: &mut impl FnMut(usize, f32),
) {
    if order.is_empty() {
        return;
    }
    let (left, rest) = order.split_at(order.len() / 2);
    let (&node, right) = rest.split_first().unwrap();
    let p = point(node);
    let lower = center[axis] - radius <= p[axis];
    let upper = center[axis] + radius >= p[axis];
    if lower && upper {
        let d = p.distance_squared(center);
        if d <= radius_sq {
            visit(node, d);
        }
    }
    let next = (axis + 1) % 3;
    if upper {
        weld_neighbors(right, point, center, radius, radius_sq, next, visit);
    }
    if lower {
        weld_neighbors(left, point, center, radius, radius_sq, next, visit);
    }
}

fn weld_targets(
    positions: &[Vec3],
    verts: &[usize],
    radius: f32,
    anchors: Option<&BTreeSet<usize>>,
) -> Vec<usize> {
    let unset = usize::MAX;
    let point = |slot| positions[verts[slot]];
    let mut targets = vec![unset; verts.len()];
    if verts.len() < 2 {
        return targets;
    }
    let mut order: Vec<_> = (0..verts.len()).collect();
    balance_weld_order(&mut order, &point, 0);
    let radius_sq = radius * radius;
    if let Some(anchors) = anchors.filter(|anchors| !anchors.is_empty()) {
        let mut nearest = vec![f32::INFINITY; verts.len()];
        for (i, &v) in verts.iter().enumerate() {
            if anchors.contains(&v) {
                targets[i] = i;
            }
        }
        for &root in &order {
            if targets[root] != root {
                continue;
            }
            weld_neighbors(&order, &point, point(root), radius, radius_sq, 0, &mut |other, d| {
                if targets[other] != other
                    && (d < nearest[other] || (d == nearest[other] && root < targets[other]))
                {
                    nearest[other] = d;
                    targets[other] = root;
                }
            });
        }
    }

    let mut cluster = Vec::new();
    for &root in &order {
        if targets[root] != unset {
            continue;
        }
        weld_neighbors(&order, &point, point(root), radius, radius_sq, 0, &mut |other, _| {
            if targets[other] == unset {
                cluster.push(other);
            }
        });
        if cluster.len() > 1 {
            // The inclusive query already found root. Blender adds it once
            // more before choosing the point nearest the cluster centroid.
            cluster.push(root);
            let centroid = cluster.iter().map(|&i| point(i)).sum::<Vec3>() / cluster.len() as f32;
            let target = cluster.iter().copied().min_by(|&a, &b| {
                point(a).distance_squared(centroid)
                    .total_cmp(&point(b).distance_squared(centroid))
                    .then(a.cmp(&b))
            }).unwrap();
            for &i in &cluster {
                targets[i] = target;
            }
        }
        cluster.clear();
    }
    targets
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
    pub(super) fn remap(&mut self, map: &[usize]) {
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

    // BMesh preserves the target; the Edit Mode operator can also average
    // position and point data. Anchors are present in verts but cannot be removed.
    pub(super) fn weld(
        &mut self,
        verts: &[usize],
        radius: f32,
        use_centroid: bool,
        anchors: Option<&BTreeSet<usize>>,
    ) -> Result<()> {
        ensure!(radius.is_finite() && radius >= 0., "invalid weld distance");
        let targets = weld_targets(&self.positions, verts, radius, anchors);
        let pairs = || targets.iter().enumerate().filter_map(|(i, &target)| {
            (target != usize::MAX && target != i).then(|| (verts[i], verts[target]))
        });
        if pairs().next().is_none() {
            let mut seen = FxHashSet::with_capacity_and_hasher(self.faces.len(), Default::default());
            if self.faces.iter().all(|face| seen.insert(face_key(face))) {
                return Ok(());
            }
        }
        let mut map = (0..self.positions.len()).collect::<Vec<_>>();
        let mut keep = self.loose();
        let mut clusters: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (from, target) in pairs() {
            map[from] = target;
            keep[target] |= keep[from];
            keep[from] = false;
            if use_centroid {
                clusters.entry(target).or_insert_with(|| vec![target]).push(from);
            }
        }
        for (rep, members) in clusters {
            let inv = 1.0 / members.len() as f32;
            let centroid = members.iter().map(|&v| self.positions[v]).sum::<Vec3>() * inv;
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
        self.weld_connected_keep(ids,None,distance).map(|_|())
    }

    pub fn weld_connected_keep(&mut self, ids: Option<&[i32]>, protected: Option<&[i32]>, distance: f32) -> Result<bool> {
        let n = self.positions.len();
        let count = ids.map_or(n, <[i32]>::len);
        let selected = || (0..count).map(move |i| ids.map_or(i, |ids| ids[i] as usize));
        ensure!(selected().all(|i| i < n), "BMesh element index out of bounds");
        if count < 2 || distance <= 0. {
            return Ok(false);
        }
        let mut allowed=vec![false;n];
        for i in selected() {allowed[i]=true;}
        let mut pending=allowed.clone();
        let protect=|i:usize|protected.is_some_and(|flags|flags[i]!=0);
        if protected.is_some() {
            for i in selected() {pending[i]=!protect(i);}
        }
        let mut links = vec![(Vec::new(), Vec::new()); n];
        for &[a, b] in &self.edges {
            if allowed[a] && allowed[b] {
                links[a].0.push(b);
                links[b].0.push(a);
            }
        }
        for (i, face) in self.faces.iter().enumerate().filter(|(_, face)| face.corners.len() > 3) {
            for c in &face.corners {
                if allowed[c.vertex] { links[c.vertex].1.push(i); }
            }
        }
        let mut map: Vec<_> = (0..n).collect();
        let mut keep = vec![true; n];
        let mut seen_faces = vec![usize::MAX; self.faces.len()];
        let mut stack = Vec::new();
        let mut changed = false;
        let distance_squared = distance * distance;
        for root in selected() {
            if !std::mem::take(&mut pending[root])&&!protect(root) {continue;}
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
        Ok(changed)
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
        // `weld_verts` appends the redirected edges after the ones it leaves alone.
        self.edges.sort_by_key(|&[a,b]| map[a]!=a || map[b]!=b);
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

    pub(crate) fn sculpt_face_triangles(points:&[[f32;3]],ring:&[i32],triangles:&mut Vec<[usize;3]>)->Result<()> {
        triangles.clear();
        let p=|j:usize|Vec3::from(points[ring[j] as usize]);
        match ring.len() {
            0..=2=>{},
            3=>triangles.push([0,1,2]),
            4=>triangles.extend(quad_triangles(p,"BEAUTY")),
            n=>crate::triangulate::triangles(n,|j|p(j).to_array(),triangles)?,
        }
        Ok(())
    }

    pub(crate) fn triangulate_sculpt(&mut self) -> Result<()> {
        if self.faces.iter().all(|f|f.corners.len()==3){return Ok(());}
        self.triangulate(&serde_json::json!({"quad_method":"BEAUTY","ngon_method":"EAR_CLIP"}),
            &(0..self.faces.len()).collect())
    }

    pub(super) fn triangulate(&mut self, op: &Value, ids: &BTreeSet<usize>) -> Result<()> {
        if ids.is_empty() { return Ok(()); }
        let repack = flag(op, "edit_triangulate", false) && self.normals_to_vectors()?.is_some();
        let mut edges:FxHashSet<_>=self.edges.iter().map(|&[a,b]|key(a,b)).collect();
        self.triangulate_faces(ids.iter().copied(),op["quad_method"].as_str().unwrap_or("BEAUTY"),
            op["ngon_method"]!="EAR_CLIP",&mut edges, true)?;
        if repack { self.normals_from_vectors(false)?; }
        Ok(())
    }

    pub(super) fn triangulate_faces(
        &mut self, ids:impl IntoIterator<Item=usize>, quad:&str, beauty:bool, edges:&mut FxHashSet<Edge>,
        remove_duplicates: bool,
    )->Result<()> {
        let triangle_key = |mut verts: [usize; 3]| { verts.sort_unstable(); verts };
        let mut existing: FxHashSet<_> = if remove_duplicates {
            self.faces.iter().filter_map(|f| {
                let [a,b,c] = f.corners[..] else { return None; };
                Some(triangle_key([a.vertex,b.vertex,c.vertex]))
            }).collect()
        } else { FxHashSet::default() };
        let mut duplicates = FxHashSet::default();
        let mut tris=Vec::new();
        for i in ids {
            let f=&self.faces[i];
            let c=&f.corners;
            if c.len()<4 {continue;}
            let p=|j:usize|self.positions[c[j].vertex];
            tris.clear();
            if c.len()==4 {
                tris.extend(quad_triangles(p,quad));
            }else{
                if !crate::blend_bridge::apimesh_corner_tris(c.len(), |j| p(j).to_array(), &mut tris) {
                    crate::triangulate::triangles(c.len(), |j| p(j).to_array(), &mut tris)?;
                }
                if beauty {
                    let normal = f.area(&self.positions).try_normalize().unwrap_or(Vec3::Z);
                    let [x,y] = ortho_basis(-normal);
                    let coords: Vec<_> = (0..c.len()).map(|i| {
                        let p = p(i);
                        Vec2::new(x.dot(p),y.dot(p))
                    }).collect();
                    uv::beautify_polygon(&coords, &mut tris);
                }
            }
            ensure!(self.faces.len()+tris.len()-1<=LIMIT,"triangulation exceeds mesh budget");
            let last=tris.len()-1;
            for (j,&tri) in tris.iter().enumerate() {
                let corners=tri.map(|k|self.faces[i].corners[k]);
                let verts=corners.map(|c|c.vertex);
                if remove_duplicates && !existing.insert(triangle_key(verts)) {
                    // BMesh schedules duplicate triangles for removal after
                    // putting the last triangle in the source polygon's slot.
                    duplicates.insert(if j==last { i } else { self.faces.len() });
                }
                for (a,b) in [(verts[2],verts[0]),(verts[0],verts[1]),(verts[1],verts[2])] {
                    if edges.insert(key(a,b)) {self.edges.push([a,b]);}
                }
                if j==last {
                    let source = &mut self.faces[i].corners;
                    source.clear();
                    source.extend(corners);
                } else {
                    self.faces.push(self.faces[i].child(corners));
                    for layer in &mut self.attrs.face_attrs {
                        let value = layer.values.get(i).copied().unwrap_or(attrs::AttrElem::Float(0.0));
                        layer.values.push(value);
                    }
                }
                for layer in &mut self.attrs.corner_attrs {
                    let source = layer.values.get(i);
                    let values = tri.map(|k| {
                        source.and_then(|row| row.get(k)).copied().unwrap_or(layer.default)
                    });
                    if j==last {
                        let source = &mut layer.values[i];
                        source.clear();
                        source.extend(values);
                    } else {
                        layer.values.push(values.into());
                    }
                }
            }
        }
        if !duplicates.is_empty() { self.retain_faces(|i| !duplicates.contains(&i)); }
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
                    // Only manifold edges transport orientation between faces.
                    if mate==MISSING || mate==NONMANIFOLD {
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
                        direction => {
                            if (direction == FLIP) != invert {
                                closed=false;
                            }
                        }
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

pub(super) fn improve(tris: &mut [[usize; 3]], position: impl Fn(usize) -> Vec3, normal: Vec3) {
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
//! Blender's script-facing BMesh operator results. The mesh kernels also serve
//! the Edit Mode and native command APIs, which do not need to collect these slots.
use super::*;
use std::ops::Range;

// The result is a list of named output slots, each split into vertex/edge/face indices.
type Elements = [Vec<usize>; 3];
type Outputs = Vec<(&'static str, Elements)>;

#[derive(Default)]
pub(super) struct SubdivisionTags {
    pub split_vert_end: usize,
    pub split_edges: FxHashSet<Edge>,
    pub face_groups: Vec<Range<usize>>,
}

pub(super) struct BisectTags {
    pub edges: Vec<bool>,
    pub faces: Vec<bool>,
    pub geom: Elements,
    pub cut: Elements,
}

pub(super) fn selection_mask(size: usize, ids: impl IntoIterator<Item = usize>) -> Vec<bool> {
    let mut mask = vec![false; size];
    for id in ids { mask[id] = true; }
    mask
}

impl BisectTags {
    pub(super) fn from_edit(state: &EditSelection) -> Self {
        Self {
            edges: selection_mask(state.flags[1].len(), state.domain_ids(1)),
            faces: selection_mask(state.flags[2].len(), state.domain_ids(2)),
            geom: Default::default(),
            cut: Default::default(),
        }
    }
}

fn selection(indices: Option<&[i32]>, n: usize) -> Result<BTreeSet<usize>> {
    if let Some(indices) = indices {
        indices.iter().map(|&i| {
            let i = i as usize;
            ensure!(i < n, "BMesh element index out of bounds");
            Ok(i)
        }).collect()
    } else {
        Ok((0..n).collect())
    }
}

impl Mesh {
    /// Index a face's boundary in the mesh's edge order without changing it.
    pub fn stock_face_edges(&self, face: usize) -> Option<Vec<usize>> {
        let face = self.faces.get(face)?;
        let boundary: Vec<_> = face.pairs().map(|(a, b)| key(a.vertex, b.vertex)).collect();
        let mut result = vec![usize::MAX; boundary.len()];
        let mut missing = result.len();
        for (i, &[a, b]) in self.edges.iter().enumerate() {
            if let Some(j) = boundary.iter().position(|&edge| edge == key(a, b)) {
                result[j] = i;
                missing -= 1;
                if missing == 0 { break; }
            }
        }
        (missing == 0).then_some(result)
    }

    pub fn append_vert(&mut self, point: Vec3) -> Result<usize> {
        ensure!(point.is_finite() && self.positions.len() < LIMIT, "invalid BMesh position");
        let index = self.positions.len();
        self.attrs.push_vert_default();
        self.positions.push(point);
        Ok(index)
    }

    pub fn append_edge(&mut self, [a,b]: Edge) -> Result<usize> {
        ensure!(a < self.positions.len() && b < self.positions.len() && a != b, "invalid BMesh edge");
        let pair = key(a,b);
        ensure!(self.edges.len() < LIMIT * 3 && !self.edges.iter().any(|&[a,b]| key(a,b)==pair), "BMesh edge already exists or exceeds budget");
        let index = self.edges.len();
        self.edges.push([a,b]);
        Ok(index)
    }

    pub fn append_face(&mut self, vertices: &[usize]) -> Result<usize> {
        ensure!(vertices.len() >= 3 && self.faces.len() < LIMIT, "invalid BMesh face");
        let mut distinct = FxHashSet::with_capacity_and_hasher(vertices.len(),Default::default());
        ensure!(vertices.iter().all(|&i| i < self.positions.len() && distinct.insert(i)), "invalid or repeated BMesh face vertex");
        let boundary: FxHashSet<_> = vertices.iter().copied().zip(vertices.iter().copied().cycle().skip(1))
            .map(|(a,b)|key(a,b)).collect();
        ensure!(!self.faces.iter().any(|f| f.corners.len()==vertices.len()
            && f.pairs().all(|(a,b)|boundary.contains(&key(a.vertex,b.vertex)))), "BMesh face already exists");
        let mut missing = boundary;
        for &[a,b] in &self.edges { missing.remove(&key(a,b)); }
        ensure!(self.edges.len()+missing.len() <= LIMIT*3, "BMesh face boundary exceeds edge budget");
        let face = Face::new(vertices.iter().copied());
        self.edges.extend(face.pairs().filter_map(|(a,b)| missing.contains(&key(a.vertex,b.vertex)).then_some([a.vertex,b.vertex])));
        self.attrs.push_face(&self.attrs.default_face(), &vec![self.attrs.default_corner();vertices.len()]);
        let index = self.faces.len();
        self.faces.push(face);
        Ok(index)
    }

    pub fn stock_operator(&mut self, name: &str, op: &Value, indices: [Option<&[i32]>; 3]) -> Result<Outputs> {
        let verts = || selection(indices[0], self.positions.len());
        let edges = || selection(indices[1], self.edges.len());
        let faces = || selection(indices[2], self.faces.len());
        let blank = || std::array::from_fn(|_| Vec::new());
        match name {
            "create_cube" => {
                let mut half = number(op, "size", 0.) * 0.5;
                if half == 0. { half = 0.5; }
                let matrix = match op.get("matrix") {
                    Some(rows) => {
                        let rows: [[f32; 4]; 4] = serde_json::from_value(rows.clone())?;
                        glam::Mat4::from_cols_array_2d(&rows).transpose()
                    }
                    None => glam::Mat4::IDENTITY,
                };
                let mut input = Mesh::default();
                for x in [-half, half] {
                    for y in [-half, half] {
                        for z in [-half, half] {
                            input.positions.push(matrix.transform_point3(Vec3::new(x, y, z)));
                        }
                    }
                }
                input.faces.extend([[0, 1, 3, 2], [2, 3, 7, 6], [6, 7, 5, 4], [4, 5, 1, 0], [2, 6, 4, 0], [7, 3, 1, 5]].map(Face::new));
                let start = self.positions.len();
                self.append_geometry(input)?;
                let mut result = blank();
                result[0].extend(start..self.positions.len());
                Ok(vec![("verts", result)])
            }
            "translate" => {
                let verts = verts()?;
                let mut delta = vector(op, "vec", Vec3::ZERO)?;
                if let Some(space) = op.get("space") {
                    let rows: [[f32; 4]; 4] = serde_json::from_value(space.clone())?;
                    let matrix = glam::Mat4::from_cols_array_2d(&rows).transpose();
                    delta = matrix.inverse().transform_vector3(delta);
                }
                ensure!(delta.is_finite() && verts.iter().all(|&i| (self.positions[i] + delta).is_finite()), "nonfinite position");
                for &i in &verts { self.positions[i] += delta; }
               // Stored shape coordinates are relative to the base position.
               if !flag(op, "use_shapekey", false) {
                    for sk in &mut self.attrs.shape_keys {
                        if !sk.is_basis {
                            for &i in &verts { sk.deltas[i] -= delta; }
                        }
                    }
                }
                Ok(Vec::new())
            }
            "spin" => {
                let mut vertices = verts()?;
                let edges = edges()?;
                let faces = faces()?;
                vertices.extend(edges.iter().flat_map(|&i| self.edges[i]));
                vertices.extend(faces.iter().flat_map(|&i| self.faces[i].corners.iter().map(|c| c.vertex)));
                Ok(vec![("geom_last", self.spin(op, &vertices, None, Some((&edges, &faces)))?)])
            }
            "recalc_face_normals" => {
                let faces = faces()?;
                if !faces.is_empty() { self.orient(&faces)?; }
                Ok(Vec::new())
            }
            "remove_doubles" => {
                let distance = number(op, "distance", 0.);
                if flag(op, "use_connected", false) {
                    self.weld_connected(indices[0], distance)?;
                } else {
                    let verts: Vec<_> = if let Some(ids) = indices[0] {
                        let mut seen = FxHashSet::default();
                        let n = self.positions.len();
                        let mut verts = Vec::with_capacity(ids.len());
                        for &i in ids {
                            let i = i as usize;
                            ensure!(i < n, "BMesh element index out of bounds");
                            if seen.insert(i) {
                                verts.push(i);
                            }
                        }
                        verts
                    } else {
                        (0..self.positions.len()).collect()
                    };
                    if verts.len() > 1 && distance >= 0. {
                        self.weld(&verts, distance, false, None)?;
                    }
                }
                Ok(Vec::new())
            }
            "inset_individual" | "extrude_face_region" => {
                let inset = name == "inset_individual";
                let mut domain = Domain::Face;
                let mut ids = faces()?;
                if !inset && ids.is_empty() {
                    ids = edges()?;
                    domain = Domain::Edge;
                    if ids.is_empty() {
                        ids = verts()?;
                        domain = Domain::Vert;
                    }
                }
                let mut result = blank();
                if ids.is_empty() {
                    return Ok(vec![(if inset { "faces" } else { "geom" }, result)]);
                }
                let sel = Selection { domain, ids };
                self.check_growth(if inset { "inset" } else { "extrude" }, op, &sel)?;
                let start = self.faces.len();
                let start_vert = self.positions.len();
                if domain == Domain::Vert {
                    // Standalone input vertices duplicate and get a connecting
                    // edge; that edge is not part of Blender's output slot.
                    self.region_faces(op, &sel, None, None)?;
                    result[0].extend(start_vert..self.positions.len());
                    return Ok(vec![("geom", result)]);
                }
                let stock_faces = !inset && domain == Domain::Face;
                let mut input_edges = FxHashMap::default();
                let keep_originals = if stock_faces && !flag(op, "use_keep_orig", false) {
                    // Only explicitly provided edges participate in Blender's
                    // original-geometry deletion decision, not implied edges.
                    for i in edges()? {
                        let [a, b] = self.edges[i];
                        input_edges.insert(packed_edge(key(a, b)), 0usize);
                    }
                    if !input_edges.is_empty() {
                        for (i, f) in self.faces.iter().enumerate() {
                            let input = sel.ids.contains(&i);
                            for (a, b) in f.pairs() {
                                if let Some(users) = input_edges.get_mut(&packed_edge(key(a.vertex, b.vertex))) {
                                    *users = if input { users.saturating_add(1) } else { usize::MAX };
                                }
                            }
                        }
                    }
                    !input_edges.values().any(|&users| users == usize::MAX)
                } else {
                    true
                };
                let loose = (inset || (stock_faces && !keep_originals)).then(|| self.loose());
                let old = if stock_faces { FxHashSet::default() } else { self.face_edges() };
                let mut tops = Vec::new();
                self.region_faces(op, &sel, (!inset).then_some(&mut tops), stock_faces.then_some(keep_originals))?;
                if stock_faces && !keep_originals {
                    self.retain_faces(|i| !sel.ids.contains(&i));
                    for i in &mut tops { *i -= sel.ids.len(); }
                    self.edges.retain(|&[a, b]| {
                        !input_edges.get(&packed_edge(key(a, b))).is_some_and(|&users| (2..usize::MAX).contains(&users))
                    });
                }
                self.rebuild(&old);
                if inset {
                    result[2].extend(start..self.faces.len());
                    self.remove_unused(loose.unwrap());
                } else if domain == Domain::Face {
                    let mut boundary = FxHashSet::default();
                    let mut vertices = BTreeSet::new();
                    for &i in &tops {
                        for (a, b) in self.faces[i].pairs() {
                            vertices.insert(a.vertex);
                            boundary.insert(key(a.vertex, b.vertex));
                        }
                    }
                    let remap = loose.and_then(|loose| self.compact_vertices(loose));
                    let vertex = |i| remap.as_ref().map_or(i, |m| m[i]);
                    result[0].extend(vertices.into_iter().map(vertex));
                    let boundary: FxHashSet<_> = boundary.into_iter().map(|[a,b]| key(vertex(a), vertex(b))).collect();
                    result[1].extend(self.edges.iter().enumerate().filter_map(|(i, &[a,b])| boundary.contains(&key(a,b)).then_some(i)));
                    tops.sort_unstable();
                    result[2] = tops;
                } else {
                    result[0].extend(start_vert..self.positions.len());
                    result[1].extend(self.edges.iter().enumerate().filter_map(|(i, &[a,b])| (a >= start_vert && b >= start_vert).then_some(i)));
                }
                Ok(vec![(if inset { "faces" } else { "geom" }, result)])
            }
            "subdivide_edges" => {
                let mut inner = blank();
                let mut split = blank();
                let mut all = blank();
                let ids = edges()?;
                if !ids.is_empty() {
                    let start = self.positions.len();
                    let sel = Selection { domain: Domain::Edge, ids };
                    self.check_growth("subdivide", op, &sel)?;
                    // A kernel failure after splitting an edge must not change the live BMesh.
                    let mut staged = self.clone();
                    let old = staged.face_edges();
                    let loose = staged.loose();
                    let mut tags = SubdivisionTags::default();
                    staged.subdivide_tagged(op, &sel.ids, None, Some(&mut tags))?;
                    let split_cage_edges = staged.edges.len();
                    staged.rebuild(&old);
                    for (i, &[a,b]) in staged.edges.iter().enumerate() {
                        if tags.split_edges.contains(&key(a,b)) { split[1].push(i); }
                        else if i >= split_cage_edges { inner[1].push(i); }
                        else { continue; }
                        all[1].push(i);
                    }
                    let end = staged.positions.len();
                    let remap = staged.compact_vertices(loose);
                    let vertex = |i| remap.as_ref().map_or(i, |m| m[i]);
                    split[0].extend((start..tags.split_vert_end).map(vertex));
                    inner[0].extend((start..end).map(vertex));
                    all[0].extend_from_slice(&inner[0]);
                    for group in tags.face_groups {
                        inner[2].extend(group.start + 1..group.end);
                        all[2].extend(group);
                    }
                    staged.validate()?;
                    *self = staged;
                }
                Ok(vec![("geom_inner", inner), ("geom_split", split), ("geom", all)])
            }
            "dissolve_faces" => {
                let mut result = blank();
                let ids = faces()?;
                if ids.len() > 1 {
                    let mut staged = self.clone();
                    staged.dissolve_tagged(op, &Selection { domain: Domain::Face, ids }, Some(&mut result[2]))?;
                    *self = staged;
                }
                Ok(vec![("region", result)])
            }
            "bisect_plane" => {
                let mut ids = verts()?;
                let mut edges = edges()?;
                let faces = faces()?;
                if indices[1].is_some() && !faces.is_empty() {
                    let boundary = self.face_edges_for(&faces);
                    edges.extend(self.edges.iter().enumerate().filter_map(|(i, &[a,b])| boundary.contains(&key(a,b)).then_some(i)));
                }
                if indices[0].is_some() {
                    ids.extend(edges.iter().flat_map(|&i| self.edges[i]));
                }
                let mut tags = BisectTags {
                    edges: selection_mask(self.edges.len(), edges),
                    faces: selection_mask(self.faces.len(), faces),
                    geom: blank(),
                    cut: blank(),
                };
                if !ids.is_empty() {
                    let mut staged = self.clone();
                    staged.bisect_tagged(op, &selection_mask(self.positions.len(), ids), Some(&mut tags))?;
                    staged.validate()?;
                    *self = staged;
                }
                Ok(vec![("geom_cut", tags.cut), ("geom", tags.geom)])
            }
            _ => bail!("unknown BMesh operator {name}"),
        }
    }
}

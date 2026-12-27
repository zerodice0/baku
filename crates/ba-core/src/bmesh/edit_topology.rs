use super::*;
use attrs::AttrElem;

/// An inline BMesh operator edge occupies 80 bytes. Within the first pool chunk
/// the shifted addresses are congruent modulo the five initial hash buckets.
/// Without a resize (at four entries), the newest boundary entry comes first.
pub(super) fn single_wire_bucket(entries: usize, edges: usize) -> bool {
    entries <= 3 && edges <= 1024
}

impl Mesh {
    pub(super) fn flip_face(&mut self, id: usize) {
        // Blender keeps the first loop when reversing a polygon.
        self.faces[id].corners[1..].reverse();
        for layer in &mut self.attrs.corner_attrs {
            layer.values[id][1..].reverse();
        }
    }

    pub(super) fn flip_faces(&mut self, ids: &BTreeSet<usize>) {
        for &id in ids { self.flip_face(id); }
    }

    pub(super) fn retain_faces(&mut self, keep: impl Fn(usize) -> bool) {
        fn retain<T>(items: &mut Vec<T>, keep: &impl Fn(usize) -> bool) {
            let mut i = 0;
            items.retain(|_| {
                let ok = keep(i);
                i += 1;
                ok
            });
        }
        retain(&mut self.faces, &keep);
        for attr in &mut self.attrs.face_attrs {
            retain(&mut attr.values, &keep);
        }
        for attr in &mut self.attrs.corner_attrs {
            retain(&mut attr.values, &keep);
        }
    }

    pub(super) fn retain_edges(&mut self, mut keep: impl FnMut(usize, Edge) -> bool) {
        let mut i = 0;
        self.edges.retain(|&[a, b]| {
            let ok = keep(i, key(a, b));
            i += 1;
            ok
        });
        if !self.attrs.edge_attrs.is_empty() {
            let edges: FxHashSet<_> = self.edges.iter().map(|&[a, b]| key(a, b)).collect();
            for attr in &mut self.attrs.edge_attrs {
                attr.values.retain(|k, _| edges.contains(k));
            }
        }
    }

    pub(super) fn delete_selected(&mut self, op: &Value, sel: &Selection) -> Result<()> {
        let kind = op["type"].as_str().unwrap_or("VERT");
        let wanted_edges: BTreeSet<_> = if sel.domain == Domain::Edge {
            sel.ids
                .iter()
                .map(|&i| {
                    let [a, b] = self.edges[i];
                    key(a, b)
                })
                .collect()
        } else {
            BTreeSet::new()
        };
        let drop_faces: BTreeSet<_> = match sel.domain {
            Domain::Vert => self
                .faces
                .iter()
                .enumerate()
                .filter_map(|(i, f)| {
                    f.corners
                        .iter()
                        .any(|c| sel.ids.contains(&c.vertex))
                        .then_some(i)
                })
                .collect(),
            Domain::Edge => self
                .faces
                .iter()
                .enumerate()
                .filter_map(|(i, f)| {
                    f.pairs()
                        .any(|(a, b)| wanted_edges.contains(&key(a.vertex, b.vertex)))
                        .then_some(i)
                })
                .collect(),
            Domain::Face => sel.ids.clone(),
        };
        let old = self.face_edges_for(&drop_faces);
        let mut keep = vec![true; self.positions.len()];
        self.retain_faces(|i| !drop_faces.contains(&i));
        match kind {
            "VERT" => {
                self.retain_edges(|_, [a, b]| !sel.ids.contains(&a) && !sel.ids.contains(&b));
                for &i in &sel.ids {
                    keep[i] = false;
                }
            }
            "EDGE" | "EDGE_FACE" | "ONLY_EDGE" => {
                self.retain_edges(|_, e| !wanted_edges.contains(&e));
                if kind == "EDGE" {
                    for [a, b] in wanted_edges {
                        keep[a] = false;
                        keep[b] = false;
                    }
                }
            }
            "FACE" => {
                let used = self.face_edges();
                for &[a, b] in &old {
                    keep[a] = false;
                    keep[b] = false;
                }
                self.retain_edges(|_, e| !old.contains(&e) || used.contains(&e));
            }
            "ONLY_FACE" => {}
            _ => bail!("unsupported delete type '{kind}'"),
        }
        self.remove_unused(keep);
        Ok(())
    }

    pub(super) fn weld_explicit(&mut self, op: &Value) -> Result<()> {
        let pairs = op["targetmap"]
            .as_array()
            .filter(|rows| !rows.is_empty())
            .context("expected targetmap: [[source, target], ...]")?;
        let n = self.positions.len();
        let mut map: Vec<_> = (0..n).collect();
        let mut seen = vec![0u8; n];
        for pair in pairs {
            let row = pair
                .as_array()
                .filter(|r| r.len() == 2)
                .context("expected weld index pair")?;
            let from = usize::try_from(integer(&row[0])?)?;
            let to = usize::try_from(integer(&row[1])?)?;
            ensure!(
                from < n && to < n && seen[from] == 0,
                "invalid or repeated weld source"
            );
            seen[from] = 1;
            map[from] = to;
        }
        seen.fill(0);
        let mut path = Vec::new();
        for i in 0..n {
            let mut at = i;
            while seen[at] != 2 && map[at] != at {
                ensure!(seen[at] != 1, "cyclic weld targetmap");
                seen[at] = 1;
                path.push(at);
                at = map[at];
            }
            let target = map[at];
            seen[at] = 2;
            for from in path.drain(..) {
                map[from] = target;
                seen[from] = 2;
            }
        }
        self.weld_preserving_targets(&map);
        Ok(())
    }

    pub(crate) fn weld_preserving_targets(&mut self, map: &[usize]) {
        let mut keep = vec![false; map.len()];
        for &i in map {
            keep[i] = true;
        }
        self.weld_map(map, keep);
    }

    pub(super) fn merge_selected(&mut self, op: &Value, ids: &BTreeSet<usize>) -> Result<()> {
        if ids.len() < 2 {
            return Ok(());
        }
        let kind = op["type"].as_str().unwrap_or("CENTER");
        let mut map: Vec<_> = (0..self.positions.len()).collect();
        if kind == "COLLAPSE" {
            let edges = op["edges"].as_array().context("collapse edges")?.iter()
                .map(|v| Ok(usize::try_from(integer(v)?)?)).collect::<Result<Vec<_>>>()?;
            if flag(op, "uvs", false) {
                let collapsed = edges.iter().filter_map(|&e| self.edges.get(e)).map(|&[a, b]| key(a, b)).collect();
                self.collapse_corner_data(&collapsed);
            }
            self.collapse_islands(&edges, &mut map)?;
        } else {
            let group: Vec<_> = ids.iter().copied().collect();
            let rep = match kind {
                "CENTER" | "CURSOR" => group[0],
                "FIRST" | "LAST" => {
                    let i = usize::try_from(integer(&op["target"])?)?;
                    ensure!(ids.contains(&i), "merge target is not selected");
                    i
                }
                _ => bail!("unsupported merge type '{kind}'"),
            };
            if flag(op, "uvs", false) {
                self.merge_face_data(ids, matches!(kind, "FIRST" | "LAST").then_some(rep));
            }
            if !matches!(kind, "FIRST" | "LAST") {
                let center = if kind == "CURSOR" {
                    vector(op, "cursor", Vec3::ZERO)?
                } else {
                    group.iter().map(|&i| self.positions[i]).sum::<Vec3>() / group.len() as f32
                };
                self.average_vert_data(&group);
                self.positions[rep] = center;
            }
            for i in group {
                map[i] = rep;
            }
        }
        self.weld_preserving_targets(&map);
        Ok(())
    }

    /// `average_vert_data` of a weld: the first vertex takes the mean data of the
    /// group. Selection and visibility merge separately.
    fn average_vert_data(&mut self, group: &[usize]) {
        let inv = 1. / group.len() as f32;
        let sources: Vec<(usize, f32)> = group.iter().map(|&v| (v, inv)).collect();
        let target = group[0];
        if !self.attrs.vertex_weights.is_empty() {
            self.attrs.vertex_weights[target] = attrs::blend_weights(&sources, &self.attrs.vertex_weights);
        }
        // Averaged offsets from the basis follow the merged position.
        for key in &mut self.attrs.shape_keys {
            key.deltas[target] = group.iter().map(|&v| key.deltas[v]).sum::<Vec3>() * inv;
        }
        for attr in &mut self.attrs.point_attrs {
            if attr.name.starts_with('.') || attr.name == attrs::ROW_TRACE {
                continue;
            }
            let items: Vec<(attrs::AttrElem, f32)> = group.iter().map(|&v| (attr.values[v], inv)).collect();
            if let Some(value) = attrs::AttrElem::bary(&items, attr.name == "custom_normal") {
                attr.values[target] = value;
            }
        }
    }

    /// `bmo_collapse`: each island of marked edges welds into `v1` of its last
    /// edge in breadth-first order, at the edge-endpoint weighted center.
    pub(super) fn collapse_islands(&mut self, edges: &[usize], map: &mut [usize]) -> Result<()> {
        let marked: BTreeSet<usize> = edges.iter().copied().collect();
        let mut disk = BTreeMap::<usize, Vec<usize>>::new();
        for &e in &marked {
            ensure!(e < self.edges.len(), "collapse edge out of range");
            for v in self.edges[e] {
                disk.entry(v).or_default().push(e);
            }
        }
        let mut visited = BTreeSet::new();
        for &start in &marked {
            if visited.contains(&start) {
                continue;
            }
            let mut queue: Vec<_> = disk[&self.edges[start][0]].iter().copied().filter(|&e| visited.insert(e)).collect();
            let mut at = 0;
            while at < queue.len() {
                for v in self.edges[queue[at]] {
                    queue.extend(disk[&v].iter().copied().filter(|&e| visited.insert(e)));
                }
                at += 1;
            }
            let center = queue.iter().flat_map(|&e| self.edges[e]).map(|v| self.positions[v]).sum::<Vec3>()
                / (2 * queue.len()) as f32;
            let target = self.edges[*queue.last().unwrap()][0];
            for &e in &queue {
                for v in self.edges[e] {
                    map[v] = target;
                    self.positions[v] = center;
                }
            }
        }
        Ok(())
    }

    /// `average_vert_facedata` (bounding-box center) or, with a target vertex,
    /// `pointmerge_facedata` (mean of the target's corners).
    fn merge_face_data(&mut self, ids: &BTreeSet<usize>, target: Option<usize>) {
        let corners: Vec<(usize, usize)> = self.faces.iter().enumerate()
            .flat_map(|(f, face)| face.corners.iter().enumerate()
                .filter(|(_, c)| ids.contains(&c.vertex)).map(move |(c, _)| (f, c)))
            .collect();
        let sources: Vec<(usize, usize)> = match target {
            Some(v) => corners.iter().copied().filter(|&(f, c)| self.faces[f].corners[c].vertex == v).collect(),
            None => corners.clone(),
        };
        if sources.is_empty() {
            return;
        }
        let merge = |values: &mut dyn Iterator<Item = [f32; 4]>| -> [f32; 4] {
            if target.is_some() {
                let fac = 1. / sources.len() as f32;
                values.fold([0.; 4], |sum, v| std::array::from_fn(|i| sum[i] + v[i] * fac))
            } else {
                let (lo, hi) = values.fold(([f32::INFINITY; 4], [f32::NEG_INFINITY; 4]), |(lo, hi), v| {
                    (std::array::from_fn(|i| lo[i].min(v[i])), std::array::from_fn(|i| hi[i].max(v[i])))
                });
                std::array::from_fn(|i| lo[i] * 0.5 + hi[i] * 0.5)
            }
        };
        let uv = merge(&mut sources.iter().map(|&(f, c)| {
            let uv = self.faces[f].corners[c].uv;
            [uv.x, uv.y, 0., 0.]
        }));
        for &(f, c) in &corners {
            self.faces[f].corners[c].uv = Vec2::new(uv[0], uv[1]);
        }
        for attr in &mut self.attrs.corner_attrs {
            let wide = |value: attrs::AttrElem| match value {
                attrs::AttrElem::Float2([x, y]) => Some([x, y, 0., 0.]),
                attrs::AttrElem::ColorFloat(v) => Some(v),
                attrs::AttrElem::ColorByte(v) => Some(v.map(f32::from)),
                _ => None,
            };
            if wide(attr.default).is_none() {
                continue;
            }
            let value = merge(&mut sources.iter().filter_map(|&(f, c)| wide(attr.values[f][c])));
            for &(f, c) in &corners {
                attr.values[f][c] = match attr.default {
                    attrs::AttrElem::Float2(_) => attrs::AttrElem::Float2([value[0], value[1]]),
                    attrs::AttrElem::ColorFloat(_) => attrs::AttrElem::ColorFloat(value),
                    _ => attrs::AttrElem::ColorByte(value.map(|v| v as u8)),
                };
            }
        }
    }

    pub(super) fn uses(&self) -> BTreeMap<Edge, Vec<(usize, usize)>> {
        let mut uses = BTreeMap::<_, Vec<_>>::new();
        for (i, f) in self.faces.iter().enumerate() {
            for (j, (a, b)) in f.pairs().enumerate() {
                uses.entry(key(a.vertex, b.vertex))
                    .or_default()
                    .push((i, j));
            }
        }
        uses
    }

    pub(super) fn join_faces_across(&mut self, edges: &BTreeSet<Edge>) -> Result<BTreeSet<Edge>> {
        self.join_faces_tagged(edges, &self.uses(), None)
    }

    fn join_faces_tagged(
        &mut self, edges: &BTreeSet<Edge>, uses: &BTreeMap<Edge, Vec<(usize, usize)>>,
        mut output: Option<&mut Vec<usize>>,
    ) -> Result<BTreeSet<Edge>> {
        // Merge only the incident regions, then trace each outer boundary once.
        let mut parents = BTreeMap::new();
        fn root(parents: &mut BTreeMap<usize, usize>, mut i: usize) -> usize {
            while let Some(&parent) = parents.get(&i) {
                if parent == i { break; }
                let grandparent = parents.get(&parent).copied().unwrap_or(parent);
                parents.insert(i, grandparent);
                i = grandparent;
            }
            i
        }
        let mut touched = BTreeSet::new();
        for e in edges {
            let Some(&[(a, ai), (b, bi)]) = uses.get(e).map(Vec::as_slice) else {
                continue;
            };
            ensure!(
                self.faces[a].corners[ai].vertex != self.faces[b].corners[bi].vertex,
                "cannot dissolve an edge between inconsistently oriented faces"
            );
            touched.extend([a, b]);
            let (a, b) = (root(&mut parents, a), root(&mut parents, b));
            parents.insert(a.max(b), a.min(b));
        }
        let mut faces = BTreeMap::<usize, Vec<usize>>::new();
        for i in touched {
            faces.entry(root(&mut parents, i)).or_default().push(i);
        }
        let mut removed = BTreeSet::new();
        let mut internal = BTreeSet::new();
        for group in faces.values().filter(|g| g.len() > 1) {
            let members: BTreeSet<_> = group.iter().copied().collect();
            let mut boundary = BTreeMap::new();
            let mut removed_edges = BTreeSet::new();
            let mut valid = true;
            for &i in group {
                for (j, (a, b)) in self.faces[i].pairs().enumerate() {
                    let e = key(a.vertex, b.vertex);
                    if uses[&e].len() == 2 && uses[&e].iter().all(|&(f, _)| members.contains(&f)) {
                        removed_edges.insert(e);
                    } else if boundary.insert(a.vertex, (i, j, b.vertex)).is_some() {
                        valid = false;
                    }
                }
            }
            ensure!(
                valid && boundary.len() >= 3,
                "dissolve region has a non-manifold boundary"
            );
            let start = self.faces[group[0]]
                .corners
                .iter()
                .find(|c| boundary.contains_key(&c.vertex))
                .map(|c| c.vertex)
                .unwrap_or_else(|| *boundary.first_key_value().unwrap().0);
            let mut chain = Vec::with_capacity(boundary.len());
            let mut at = start;
            while let Some((i, j, next)) = boundary.remove(&at) {
                chain.push((i, j));
                at = next;
            }
            ensure!(
                at == start && boundary.is_empty(),
                "dissolve region must have one closed boundary"
            );
            let first = group[0];
            let corners = chain
                .iter()
                .map(|&(i, j)| self.faces[i].corners[j])
                .collect::<Vec<_>>();
            let data: Vec<_> = chain
                .iter()
                .map(|&(i, j)| {
                    self.attrs
                        .corner_attrs
                        .iter()
                        .map(|a| a.values[i][j])
                        .collect::<Vec<_>>()
                })
                .collect();
            self.faces[first].corners = corners;
            for (i, a) in self.attrs.corner_attrs.iter_mut().enumerate() {
                a.values[first] = data.iter().map(|d| d[i]).collect();
            }
            removed.extend(group[1..].iter().copied());
            internal.extend(removed_edges);
            if let Some(out) = &mut output {
                out.push(first);
            }
        }
        if !removed.is_empty() {
            if let Some(out) = output {
                let mut deleted = removed.iter().peekable();
                let mut offset = 0;
                for i in out {
                    while deleted.next_if(|&&j| j < *i).is_some() {
                        offset += 1;
                    }
                    *i -= offset;
                }
            }
            self.retain_faces(|i| !removed.contains(&i));
            self.retain_edges(|_, e| !internal.contains(&e));
        }
        Ok(internal)
    }

    pub(super) fn dissolve(&mut self, op: &Value, sel: &Selection) -> Result<()> {
        let packed = if flag(op, "edit_dissolve", false) { self.normals_to_vectors()? } else { None };
        let counts = [self.positions.len(), self.edges.len(), self.faces.len()];
        self.dissolve_tagged(op, sel, None)?;
        if packed.is_some() {
            if op["op"] == "dissolve_edges"
                && counts == [self.positions.len(), self.edges.len(), self.faces.len()]
            {
                self.normals_restore_packed(packed);
            } else {
                self.normals_from_vectors(false)?;
            }
        }
        Ok(())
    }

    pub(super) fn dissolve_tagged(
        &mut self, op: &Value, sel: &Selection, out: Option<&mut Vec<usize>>,
    ) -> Result<()> {
        use crate::blend_bridge::BmEditOp;
        let name = op["op"].as_str().unwrap_or("");
        if name == "dissolve_limited" {
            return self.dissolve_planar(op, sel);
        }
        let ids: Vec<usize> = sel.ids.iter().copied().collect();
        let edit = match name {
            "dissolve_edges" => BmEditOp::DissolveEdges {
                edges: &ids,
                use_verts: flag(op, "use_verts", true),
                face_split: flag(op, "use_face_split", false),
                angle: number(op, "angle_threshold", std::f32::consts::PI),
                preserve_quads: flag(op, "use_preserve_quads", false),
            },
            "dissolve_verts" => BmEditOp::DissolveVerts {
                verts: &ids,
                face_split: flag(op, "use_face_split", false),
                boundary_tear: flag(op, "use_boundary_tear", false),
            },
            "dissolve_faces" => BmEditOp::DissolveFaces { faces: &ids, use_verts: flag(op, "use_verts", false) },
            _ => unreachable!(),
        };
        let region = self.apply_bm(edit)?.region;
        // A joined face starts unselected; the dissolve faces operator then selects the region.
        let selected = AttrElem::Bool(flag(op, "select_region", false));
        if let Some(attr) = self.attrs.face_attrs.iter_mut().find(|a| a.name == ".select_poly") {
            for &face in &region {
                attr.values[face] = selected;
            }
        }
        if let Some(out) = out {
            *out = region;
        }
        Ok(())
    }

    /// Run a BMesh operator, keeping the active face marker on the face Blender would.
    pub(super) fn apply_bm(&mut self, edit: crate::blend_bridge::BmEditOp<'_>) -> Result<crate::blend_bridge::BmEdited> {
        let marker = self.attrs.face_attrs.iter().position(|a| a.name.is_empty());
        let active = marker.and_then(|i| {
            self.attrs.face_attrs[i].values.iter().position(|v| *v == AttrElem::Bool(true))
        });
        let mut result = crate::blend_bridge::bm_edit(self, edit, active)
            .context("mesh cannot be edited as a BMesh")?;
        *self = std::mem::take(&mut result.mesh);
        if let Some(i) = marker {
            let values = &mut self.attrs.face_attrs[i].values;
            values.iter_mut().for_each(|v| *v = AttrElem::Bool(false));
            if let Some(active) = result.active {
                values[active] = AttrElem::Bool(true);
            }
        }
        Ok(result)
    }

    /// `mesh.fill`: triangulate the selected edge loops and select the result.
    pub(super) fn triangle_fill_edit(&mut self, beauty: bool, ids: &BTreeSet<usize>) -> Result<()> {
        let edges: Vec<usize> = ids.iter().copied().collect();
        let done = self.apply_bm(crate::blend_bridge::BmEditOp::TriangleFill { edges: &edges, beauty })?;
        if done.region.is_empty() {
            return Ok(());
        }
        let mut out = EditSelection::from_mesh(self);
        let mut selected: Vec<Edge> = done.edges.iter().map(|&e| key(self.edges[e][0], self.edges[e][1])).collect();
        for f in done.region {
            out.flags[2][f] = 1;
            selected.extend(self.faces[f].pairs().map(|(a, b)| key(a.vertex, b.vertex)));
        }
        let selected: FxHashSet<Edge> = selected.into_iter().collect();
        for (e, &[a, b]) in self.edges.iter().enumerate() {
            if selected.contains(&key(a, b)) {
                out.flags[1][e] = 1;
                out.flags[0][a] = 1;
                out.flags[0][b] = 1;
            }
        }
        out.attach(self);
        Ok(())
    }

    pub(super) fn dissolve_degenerate(&mut self, op: &Value, ids: &BTreeSet<usize>) -> Result<()> {
        let d = number(op, "distance", 0.0001);
        ensure!(d.is_finite() && d >= 0., "invalid dissolve distance");
        let mut map: Vec<_> = (0..self.positions.len()).collect();
        for &[a, b] in &self.edges {
            if ids.contains(&a)
                && ids.contains(&b)
                && self.positions[a].distance_squared(self.positions[b]) <= d * d
            {
                let (mut a, mut b) = (a, b);
                while map[a] != a {
                    a = map[a];
                }
                while map[b] != b {
                    b = map[b];
                }
                map[a.max(b)] = a.min(b);
            }
        }
        let drop: BTreeSet<_> = self
            .faces
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                (f.corners.iter().all(|c| ids.contains(&c.vertex))
                    && f.area(&self.positions).length_squared() <= d * d * d * d)
                    .then_some(i)
            })
            .collect();
        let old = self.face_edges_for(&drop);
        self.retain_faces(|i| !drop.contains(&i));
        self.rebuild(&old);
        for i in 0..map.len() {
            map[i] = map[map[i]];
        }
        self.weld_preserving_targets(&map);
        Ok(())
    }

    pub fn bisect_edit(&mut self, op:&Value, state:&EditSelection, mode:u8) -> Result<EditSelection> {
        let mut tags = super::stock::BisectTags::from_edit(state);
        let vertices = super::stock::selection_mask(self.positions.len(), state.domain_ids(0));
        self.bisect_tagged(op,&vertices,Some(&mut tags))?;
        let mut selection=EditSelection::from_mesh(self);
        selection.flags.iter_mut().for_each(|row| row.fill(0));
        for (flags,row) in selection.flags.iter_mut().zip(tags.cut) {
            for i in row { flags[i]=1; }
        }
        if mode&3!=0 {
            // A new vertex on a wire stays selected even when no edge does.
            let cut = selection.flags[0].clone();
            selection.reconcile(self,mode);
            for (out,cut) in selection.flags[0].iter_mut().zip(cut) { *out |= cut; }
        }
        Ok(selection)
    }

    pub(super) fn bisect(&mut self, op: &Value, ids: &BTreeSet<usize>) -> Result<()> {
        self.bisect_tagged(op, &super::stock::selection_mask(self.positions.len(), ids.iter().copied()), None)
    }

    pub(super) fn bisect_tagged(
        &mut self, op: &Value, selected_vert: &[bool],
        mut tags: Option<&mut super::stock::BisectTags>,
    ) -> Result<()> {
        let origin = vector(op, "plane_co", Vec3::ZERO)?;
        let normal = vector(op,"plane_no",Vec3::Z)?;
        ensure!(normal!=Vec3::ZERO,"bisect normal is zero");
        let eps = number(op, "threshold", 0.0001);
        ensure!(eps.is_finite() && eps >= 0., "invalid bisect threshold");
        let inner = flag(op, "clear_inner", false);
        let outer = flag(op, "clear_outer", false);
        let remove = |d: f32| (inner && d < 0.) || (outer && d > 0.);
        let plane_offset = -normal.dot(origin);
        let d: Vec<f32> = self
            .positions
            .iter()
            .map(|&p| {
                let v = normal.dot(p) + plane_offset;
                if v.abs() <= eps { 0. } else { v }
            })
            .collect();
        if flag(op, "use_snap_center", false) {
            let length_squared = normal.length_squared();
            for ((p, &d), &selected) in self.positions.iter_mut().zip(&d).zip(selected_vert) {
                if selected && d == 0. {
                    *p -= normal * (normal.dot(*p-origin)/length_squared);
                }
            }
        }
        // Radial traversal only schedules faces incident to a cut edge or an
        // existing vertex on the plane. Do not build radial rows elsewhere.
        let mut incidence = FxHashMap::<u64, Vec<_>>::default();
        for (i, face) in self.faces.iter().enumerate() {
            for (j, (a, b)) in face.pairs().enumerate() {
                let [a, b] = [a.vertex, b.vertex];
                if (selected_vert[a] && d[a] == 0.) || (selected_vert[b] && d[b] == 0.)
                    || (d[a] < 0.) != (d[b] < 0.)
                {
                    incidence.entry(packed_edge(key(a, b))).or_default().push((i, j));
                }
            }
        }
        let orig_edges = std::mem::take(&mut self.edges);
        self.edges.reserve(orig_edges.len());
        let mut half_edges=Vec::new();
        let mut cuts = FxHashMap::default();
        let mut cut_edges = FxHashSet::default();
        let mut output_edges = FxHashSet::default();
        let mut affected=vec![usize::MAX;self.faces.len()];
        let mut stack=Vec::new();
        let mut disk=FxHashMap::<usize,Vec<usize>>::default();
        if d.iter().zip(selected_vert).any(|(&d, &selected)| selected && d == 0.) {
            for &[a,b] in &orig_edges {
                if d[a]!=0.&&d[b]!=0. {continue;}
                let Some((last,rest))=incidence.get(&packed_edge(key(a,b))).and_then(|r|r.split_last()) else {continue;};
                // BM_LOOPS_OF_VERT visits the outgoing corners in disk then radial order.
                for &(f,j) in std::iter::once(last).chain(rest) {
                    let v=self.faces[f].corners[j].vertex;
                    if d[v]==0.&&selected_vert[v] {disk.entry(v).or_default().push(f);}
                }
            }
        }
        let mut scheduled_verts=FxHashSet::default();
        let mut schedule=|f| {
            if affected[f]==usize::MAX {
                affected[f]=stack.len();
                stack.push(f);
            }
        };
        for (i, [a, b]) in orig_edges.into_iter().enumerate() {
            let selected = tags.as_ref().map_or(selected_vert[a] && selected_vert[b], |tag| tag.edges[i]);
            if selected && d[a] != 0. && d[b] != 0. && (d[a] < 0.) != (d[b] < 0.) {
                if let Some((last,rest))=incidence.get(&packed_edge(key(a,b))).and_then(|r|r.split_last()) {
                    for &(f,_) in std::iter::once(last).chain(rest) {schedule(f);}
                }
                ensure!(self.positions.len() < LIMIT, "bisect exceeds mesh budget");
                let t = d[a] / (d[a] - d[b]);
                let v = self.positions.len();
                self.positions.push(self.positions[a] + (self.positions[b] - self.positions[a]) * t);
                self.attrs.push_vert_interpolated(a, b, t, true);
                self.attrs.propagate_edge_split(key(a, b), &[a, v, b]);
                cuts.insert(packed_edge(key(a, b)), (v, a, t));
                if !remove(d[b]) {
                    self.edges.push([v, b]);
                    if tags.is_some() { output_edges.insert(packed_edge(key(v, b))); }
                }
                if !remove(d[a]) {
                    half_edges.push([a, v]);
                    if tags.is_some() { output_edges.insert(packed_edge(key(a, v))); }
                }
            } else {
                if selected {
                    for v in [a,b] {
                        if d[v]==0. && selected_vert[v] && scheduled_verts.insert(v) {
                            for &f in disk.get(&v).into_iter().flatten() {schedule(f);}
                        }
                    }
                }
                if ![a,b].into_iter().any(|v| selected_vert[v] && remove(d[v])) {
                    self.edges.push([a, b]);
                    if selected && (tags.is_some()||d[a]==0.&&d[b]==0.) { output_edges.insert(packed_edge(key(a, b))); }
                }
            }
        }
        self.edges.extend(half_edges);
        let old_faces = std::mem::take(&mut self.faces);
        self.faces.reserve(old_faces.len());
        let mut face_layers: Vec<_> = self.attrs.face_attrs.iter_mut()
            .map(|layer| std::mem::take(&mut layer.values)).collect();
        let mut corner_layers: Vec<_> = self.attrs.corner_attrs.iter_mut()
            .map(|layer| std::mem::take(&mut layer.values)).collect();
        let mut split_faces:Vec<Vec<(Face,Vec<AttrElem>,Vec<Vec<AttrElem>>)>>=(0..stack.len()).map(|_|Vec::new()).collect();
        let mut split_edges:Vec<Vec<Edge>>=(0..stack.len()).map(|_|Vec::new()).collect();
        for (i, face) in old_faces.into_iter().enumerate() {
            let selected = tags.as_ref().map_or_else(
                || face.corners.iter().all(|c| selected_vert[c.vertex]),
                |tag| tag.faces[i],
            );
            let side=|v|if selected_vert[v] {d[v]}else{0.};
            let positive = face.corners.iter().any(|c| side(c.vertex) > 0.);
            let negative = face.corners.iter().any(|c| side(c.vertex) < 0.);
            let slot = affected[i];
            let split = slot != usize::MAX && positive && negative;
            if !split && (cuts.is_empty() || !face.pairs().any(|(a, b)| cuts.contains_key(&packed_edge(key(a.vertex, b.vertex))))) {
                if !(inner && negative || outer && positive) {
                    if selected && let Some(tags) = &mut tags { tags.geom[2].push(self.faces.len()); }
                    self.faces.push(face);
                    for (layer, old) in self.attrs.face_attrs.iter_mut().zip(&mut face_layers) {
                        layer.values.push(old.get(i).copied().unwrap_or(AttrElem::Float(0.)));
                    }
                    for (layer, old) in self.attrs.corner_attrs.iter_mut().zip(&mut corner_layers) {
                        let len = self.faces.last().unwrap().corners.len();
                        let mut row = old.get_mut(i).map(std::mem::take).unwrap_or_default();
                        row.resize(len, layer.default);
                        layer.values.push(row);
                    }
                }
                continue;
            }
            let fa: Vec<_> = face_layers.iter()
                .map(|rows| rows.get(i).copied().unwrap_or(AttrElem::Float(0.))).collect();
            let ca: Vec<Vec<_>> = (0..face.corners.len()).map(|j| {
                corner_layers.iter().zip(&self.attrs.corner_attrs).map(|(rows, layer)| {
                    rows.get(i).and_then(|row| row.get(j)).copied().unwrap_or(layer.default)
                }).collect()
            }).collect();
            let mut poly = Vec::with_capacity(face.corners.len() + 2);
            let mut data = Vec::with_capacity(face.corners.len() + 2);
            for (j, (a, b)) in face.pairs().enumerate() {
                poly.push((a, side(a.vertex)));
                data.push(ca[j].clone());
                if let Some(&(v, start, t)) = cuts.get(&packed_edge(key(a.vertex, b.vertex))) {
                    let next = (j + 1) % ca.len();
                    let forward = a.vertex == start;
                    let (u, w, near, far) = if forward { (a.uv,b.uv,j,next) } else { (b.uv,a.uv,next,j) };
                    poly.push((Corner { vertex: v, uv: u * (1. - t) + w * t }, 0.));
                    data.push(self.attrs.edge_cut_corner(&ca[near], &ca[far], t, forward));
                }
            }
            let loops=split.then(|| {
                bisect_face_loops(&poly,&self.positions,face.area(&self.positions).cross(normal),
                    |v| v>=d.len()||scheduled_verts.contains(&v),&mut split_edges[slot])
            });
            let mut add = |corners: Vec<_>, rows: Vec<_>| -> Result<()> {
                if corners.len() >= 3 {
                    ensure!(self.faces.len() < LIMIT, "bisect exceeds mesh budget");
                    if selected && let Some(tags) = &mut tags {
                        tags.geom[2].push(self.faces.len());
                    }
                    self.faces.push(face.child(corners));
                    self.attrs.push_face(&fa, &rows);
                }
                Ok(())
            };
            let Some(loops)=loops else {
                if !poly.iter().any(|&(_,x)|remove(x)) {
                    add(poly.into_iter().map(|(c, _)| c).collect(), data)?;
                }
                continue;
            };
            for (j,ring) in loops.into_iter().enumerate() {
                if ring.iter().any(|&x|remove(poly[x].1)) {continue;}
                let corners=ring.iter().map(|&x|poly[x].0).collect();
                let rows=ring.iter().map(|&x|data[x].clone()).collect();
                if j==0 {add(corners,rows)?;}
                else {split_faces[slot].push((face.child(corners),fa.clone(),rows));}
            }
        }
        let mut edge_ids:FxHashSet<_>=self.edges.iter().map(|&[a,b]|packed_edge(key(a,b))).collect();
        for edges in split_edges.into_iter().rev() {
            for [a,b] in edges {
                let k=packed_edge(key(a,b));
                cut_edges.insert(k);
                if edge_ids.insert(k) {self.edges.push([a,b]);}
            }
        }
        for batch in split_faces.into_iter().rev() {
            for (face,fa,ca) in batch {
                ensure!(self.faces.len()<LIMIT,"bisect exceeds mesh budget");
                if let Some(tags)=&mut tags {tags.geom[2].push(self.faces.len());}
                self.faces.push(face);
                self.attrs.push_face(&fa,&ca);
            }
        }
        if flag(op,"use_fill",false) {
            cut_edges.extend(output_edges.iter().copied().filter(|&k| {
                let [a,b]=[(k>>32) as usize,(k&0xffff_ffff) as usize];
                d.get(a).copied().unwrap_or(0.)==0. && d.get(b).copied().unwrap_or(0.)==0.
            }));
            let first=self.faces.len();
            self.bisect_fill_caps(&cut_edges,normal)?;
            if let Some(tags)=&mut tags {tags.cut[2].extend(first..self.faces.len());}
        }
        let mut keep: Vec<_> = d
            .iter()
            .enumerate()
            .map(|(i, &x)| !selected_vert[i] || !remove(x))
            .collect();
        keep.resize(self.positions.len(), true);
        self.rebuild(&FxHashSet::default());
        if let Some(tags) = tags {
            for (i, &[a, b]) in self.edges.iter().enumerate() {
                let edge = packed_edge(key(a, b));
                let on_plane = |v| d.get(v).copied().unwrap_or(0.) == 0.;
                if cut_edges.contains(&edge) || (output_edges.contains(&edge) && on_plane(a) && on_plane(b)) {
                    tags.cut[1].push(i);
                    tags.geom[1].push(i);
                } else if output_edges.contains(&edge) {
                    tags.geom[1].push(i);
                }
            }
            let size = self.positions.len();
            let map = self.compact_vertices(keep);
            for i in selected_vert.iter().enumerate().filter_map(|(i, &on)| on.then_some(i)).chain(d.len()..size) {
                let next = map.as_ref().map_or(i, |m| m[i]);
                if next != usize::MAX {
                    tags.geom[0].push(next);
                    if d.get(i).copied().unwrap_or(0.) == 0. {
                        tags.cut[0].push(next);
                    }
                }
            }
        } else {
            self.remove_unused(keep);
        }
        Ok(())
    }

    fn bisect_fill_caps(&mut self,cut:&FxHashSet<u64>,normal:Vec3)->Result<()> {
        if cut.is_empty() {return Ok(());}
        let ordered: BTreeSet<Edge> = cut.iter().map(|&k| [(k>>32) as usize,(k&0xffff_ffff) as usize]).collect();
        let first=self.faces.len();
        let mut sides=FxHashMap::<Edge,Vec<(usize,usize)>>::default();
        for (f,face) in self.faces.iter().enumerate() {
            for (j,(a,b)) in face.pairs().enumerate() {
                let e=key(a.vertex,b.vertex);
                if cut.contains(&packed_edge(key(e[0],e[1]))) {sides.entry(e).or_default().push((f,j));}
            }
        }
        for ring in bisect_cap_rings(&self.positions,&ordered,normal)? {
            let mut face=Face::new(ring);
            let edge=key(face.corners[0].vertex,face.corners[1].vertex);
            let duplicate=sides.get(&edge).is_some_and(|row|row.iter().any(|&(f,_)| {
                let src=&self.faces[f];
                src.corners.len()==face.corners.len()&&face.pairs().all(|(a,b)| {
                    src.pairs().any(|(x,y)|key(a.vertex,b.vertex)==key(x.vertex,y.vertex))
                })
            }));
            if duplicate {continue;}
            if face.area(&self.positions).dot(normal)<0. {face.corners[1..].reverse();}
            ensure!(self.faces.len()<LIMIT,"bisect exceeds mesh budget");
            for (j,(a,b)) in face.pairs().enumerate() {
                sides.entry(key(a.vertex,b.vertex)).or_default().push((self.faces.len(),j));
            }
            self.push_blank_face(face);
        }
        let corner_index=|face:&Face,j:usize,v| {
            if face.corners[j].vertex==v {j}else{(j+1)%face.corners.len()}
        };
        let mut pending=Vec::new();
        for (f,face) in self.faces.iter().enumerate().skip(first) {
            for (a,b) in face.pairs() {
                let edge=key(a.vertex,b.vertex);
                if sides[&edge].iter().any(|&(other,_)|other<first) {pending.push((f,edge));}
            }
        }
        let mut assigned=vec![false;self.faces.len()-first];
        let mut next=Vec::new();
        // Where both halves stay, Blender's radial order hands the cap the data of
        // the face that kept its slot.
        let source=|sides:&FxHashMap<Edge,Vec<(usize,usize)>>,f,edge,assigned:&[bool]| {
            sides[&edge].iter().copied().find(|&(other,_)|other!=f&&(other<first||assigned[other-first]))
        };
        while !pending.is_empty() {
            while let Some((f,edge))=pending.pop() {
                if assigned[f-first] {continue;}
                let Some((src,src_j))=source(&sides,f,edge,&assigned) else{continue;};
                let matches=self.faces[f].pairs().find(|&(a,b)|key(a.vertex,b.vertex)==edge).unwrap().0.vertex
                    ==self.faces[src].corners[src_j].vertex;
                let attrs=self.attrs.capture_face(src);
                self.faces[f].material=self.faces[src].material;
                self.faces[f].smooth=self.faces[src].smooth;
                for (layer,value) in self.attrs.face_attrs.iter_mut().zip(attrs) {layer.values[f]=value;}
                let len=self.faces[f].corners.len();
                let mut copied=vec![false;len];
                for j in 0..len {
                    let k=(j+1)%len;
                    let (a,b)=(self.faces[f].corners[j].vertex,self.faces[f].corners[k].vertex);
                    let edge=key(a,b);
                    for &(other,_) in &sides[&edge] {
                        if other>=first&&other!=f&&!assigned[other-first] {next.push((other,edge));}
                    }
                    let Some((other,slot))=source(&sides,f,edge,&assigned) else{continue;};
                    for (dst,v) in [(j,a),(k,b)] {
                        if copied[dst] {continue;}
                        copied[dst]=true;
                        let i=corner_index(&self.faces[other],slot,v);
                        self.faces[f].corners[dst].uv=self.faces[other].corners[i].uv;
                        for layer in &mut self.attrs.corner_attrs {layer.values[f][dst]=layer.values[other][i];}
                    }
                }
                if matches {
                    self.faces[f].corners[1..].reverse();
                    for layer in &mut self.attrs.corner_attrs {layer.values[f][1..].reverse();}
                    // Reversal changes the loop index that owns each side.
                    for (j,(a,b)) in self.faces[f].pairs().enumerate() {
                        sides.get_mut(&key(a.vertex,b.vertex)).unwrap().iter_mut()
                            .find(|(other,_)|*other==f).unwrap().1=j;
                    }
                }
                assigned[f-first]=true;
            }
            std::mem::swap(&mut pending,&mut next);
        }
        Ok(())
    }

    pub(super) fn connect_loops(&mut self, op: &Value, ids: &BTreeSet<usize>) -> Result<()> {
        if op["op"]=="bridge_loops" {
            let mut state=EditSelection::from_mesh(self);
            for flags in &mut state.flags {flags.fill(0);}
            for &i in ids {state.flags[1][i]=1;}
            state.reconcile(self,2);
            self.bridge_edit(op,&state,2)?;
            return Ok(());
        }
        if op["op"]=="grid_fill" {
            let mut state=EditSelection::from_mesh(self);
            for flags in &mut state.flags {flags.fill(0);}
            for &i in ids {state.flags[1][i]=1;}
            self.grid_fill_edit(op,&state,0)?;
            return Ok(());
        }
        let edges = ids
            .iter()
            .map(|&i| {
                let [a, b] = self.edges[i];
                key(a, b)
            })
            .collect();
        let mut paths = edge_paths(&edges)?;
        let uses = self.uses();
        let orient = |row: &mut Vec<usize>, closed: bool, opposite: bool| {
            let n = if closed { row.len() } else { row.len() - 1 };
            for j in 0..n {
                let a = row[j];
                let b = row[(j + 1) % row.len()];
                if let Some(&[(f, k)]) = uses.get(&key(a, b)).map(Vec::as_slice) {
                    if (self.faces[f].corners[k].vertex == a) == opposite {
                        if closed {
                            row[1..].reverse();
                        } else {
                            row.reverse();
                        }
                    }
                    return true;
                }
            }
            false
        };
        let directed: BTreeMap<_, _> = ids
            .iter()
            .map(|&i| {
                let [a, b] = self.edges[i];
                (key(a, b), (i, [a, b]))
            })
            .collect();
        for (path, closed) in &mut paths {
            ensure!(*closed, "fill requires a closed boundary");
            ensure!(path.len() >= 3, "fill requires at least three vertices");
            if !orient(path, true, true) {
                // Without an adjacent face, the authored edge directions supply winding.
                let n = path.len();
                if let Some((at, (_, seed))) = (0..n)
                    .filter_map(|j| {
                        let [a, b] = [path[j], path[(j + 1) % n]];
                        directed.get(&key(a, b)).map(|&edge| (j, edge))
                    })
                    .min_by_key(|&(_, (i, _))| i)
                    && path[at] != seed[0]
                {
                    path[1..].reverse();
                }
            }
        }
        let mut tris = Vec::new();
        for (row, _) in paths {
            crate::triangulate::triangles(row.len(), |i| self.positions[row[i]].to_array(), &mut tris)?;
            for t in &tris {
                self.push_blank_face(Face::new(t.map(|i| row[i])));
            }
            tris.clear();
        }
        self.rebuild(&FxHashSet::default());
        Ok(())
    }

    pub(super) fn loop_cut(&mut self, op: &Value, ids: &BTreeSet<usize>) -> Result<()> {
        let seed: Vec<_> = ids.iter().map(|&i| self.edges[i]).collect();
        let ring = self.directed_edge_ring(seed);
        let cuts = self
            .edges
            .iter()
            .enumerate()
            .filter_map(|(i, &[a, b])| ring.contains_key(&key(a, b)).then_some(i))
            .collect();
        let mut opts = op.clone();
        opts["ring_only"] = Value::Bool(true);
        self.subdivide_directed(&opts, &cuts, Some(&ring))?;
        self.rebuild(&FxHashSet::default());
        Ok(())
    }

    fn directed_edge_ring(&self, mut queue: Vec<Edge>) -> BTreeMap<Edge, Edge> {
        let mut ring: BTreeMap<_, _> = queue.iter().map(|&[a, b]| (key(a, b), [a, b])).collect();
        let uses = self.uses();
        let mut at = 0;
        while at < queue.len() {
            let e = queue[at];
            at += 1;
            let Some(row) = uses.get(&key(e[0], e[1])).filter(|r| r.len() <= 2) else {
                continue;
            };
            for &(f, k) in row {
                let p = &self.faces[f].corners;
                if p.len() != 4 {
                    continue;
                }
                let (c, d) = (p[(k + 2) % 4].vertex, p[(k + 3) % 4].vertex);
                let next = if p[k].vertex == e[0] { [d, c] } else { [c, d] };
                if let std::collections::btree_map::Entry::Vacant(slot) = ring.entry(key(c, d)) {
                    slot.insert(next);
                    queue.push(next);
                }
            }
        }
        ring
    }

    pub(super) fn edit_duplicate(&mut self, op: &Value, sel: &Selection) -> Result<()> {
        match op["op"].as_str().unwrap_or("") {
            "solidify" => self.solidify(op, &sel.ids)?,
            "spin" => { self.spin(op, &sel.ids, None, None)?; }
            "symmetrize" => {
                let mut state=EditSelection::from_mesh(self);
                for flags in &mut state.flags {flags.fill(0);}
                for &i in &sel.ids { state.flags[0][i]=1; }
                state.reconcile(self,1);
                self.symmetrize_edit(op,&state,1)?;
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn solidify(&mut self, op: &Value, ids: &BTreeSet<usize>) -> Result<()> {
        let thickness = number(op, "thickness", 0.01);
        ensure!(thickness.is_finite(), "invalid solidify thickness");
        let mut normals = BTreeMap::<usize, Vec<Vec3>>::new();
        let mut boundary = BTreeMap::<Edge, Vec<(usize, usize)>>::new();
        let mut order = Vec::new();
        for &i in ids {
            let face = &self.faces[i];
            let normal = face.area(&self.positions).normalize_or_zero();
            for c in face.corners[..1]
                .iter()
                .chain(face.corners[1..].iter().rev())
            {
                let row = normals.entry(c.vertex).or_default();
                if row.is_empty() {
                    order.push(c.vertex);
                }
                row.push(normal);
            }
            for (j, (a, b)) in face.pairs().enumerate() {
                boundary
                    .entry(key(a.vertex, b.vertex))
                    .or_default()
                    .push((i, j));
            }
        }
        ensure!(
            self.positions.len() + order.len() <= LIMIT
                && self.faces.len() + ids.len() + boundary.len() <= LIMIT,
            "solidify exceeds mesh budget"
        );
        let mut copies = BTreeMap::new();
        for i in order {
            let row = &normals[&i];
            let average = row.iter().copied().sum::<Vec3>().normalize_or_zero();
            let cosine = row.iter().map(|n| average.dot(*n)).sum::<f32>() / row.len() as f32;
            let distance = if cosine > 1e-6 {
                thickness / cosine
            } else {
                0.
            };
            copies.insert(i, self.add_copy(i, self.positions[i] - average * distance));
        }
        for &i in ids {
            let mut face = self.faces[i].clone();
            let data = self.attrs.capture_face(i);
            let mut rows = self.attrs.capture_face_corners(i, face.corners.len());
            for c in &mut face.corners {
                c.vertex = copies[&c.vertex];
            }
            face.corners[1..].reverse();
            rows[1..].reverse();
            self.attrs.push_face(&data, &rows);
            self.faces.push(face);
        }
        for (edge, uses) in boundary {
            let &[a, b] = &edge;
            for attr in &mut self.attrs.edge_attrs {
                if let Some(&value) = attr.values.get(&edge) {
                    attr.values.insert(key(copies[&a], copies[&b]), value);
                }
            }
            if uses.len() != 1 {
                continue;
            }
            let (i, j) = uses[0];
            let face = &self.faces[i];
            let next = (j + 1) % face.corners.len();
            let (a, b) = (face.corners[j], face.corners[next]);
            let mut inner_a = a;
            let mut inner_b = b;
            inner_a.vertex = copies[&a.vertex];
            inner_b.vertex = copies[&b.vertex];
            let wall = face.child([b, a, inner_a, inner_b]);
            let data = self.attrs.capture_face(i);
            let rows = self.attrs.capture_face_corners(i, face.corners.len());
            self.attrs.push_face(
                &data,
                &[
                    rows[next].clone(),
                    rows[j].clone(),
                    rows[j].clone(),
                    rows[next].clone(),
                ],
            );
            self.faces.push(wall);
        }
        self.rebuild(&FxHashSet::default());
        Ok(())
    }

    /// `mesh.screw`: spin the selection with a step along the profile, whose two ends
    /// are the only verts with a single selected edge.
    pub fn screw_edit_profile(&mut self,s:&EditSelection,steps:usize,turns:usize,axis:Vec3,center:Vec3,world:glam::Mat4)->Result<bool> {
        let ids:BTreeSet<_>=s.domain_ids(0).collect();
        if ids.len()<2{return Ok(false);}
        ensure!(axis.length_squared()>0.,"Invalid/unset axis");
        let mut degree=vec![0u32;self.positions.len()];
        for i in s.domain_ids(1) {
            for v in self.edges[i] {degree[v]+=1;}
        }
        let mut ends=degree.iter().enumerate().filter_map(|(v,&n)|(n==1).then_some(v));
        let (Some(a),Some(b),None)=(ends.next(),ends.next(),ends.next()) else {
            anyhow::bail!("You have to select a string of connected vertices too");
        };
        let mut d=(world.transform_point3(self.positions[a])-world.transform_point3(self.positions[b]))/(steps as f32);
        if world.z_axis.truncate().dot(d)>0. {d=-d;}
        let total=steps.checked_mul(turns).context("screw step count overflow")?;
        if total==0{return Ok(false);}
        let opts=serde_json::json!({"steps":total,"angle":std::f32::consts::TAU*turns as f32,
            "axis":axis.to_array(),"center":center.to_array(),"use_auto_merge":false,"edit_selection":true});
        self.spin(&opts,&ids,Some((world,d)),None)?;
        Ok(true)
    }

    pub(super) fn spin(
        &mut self, op: &Value, ids: &BTreeSet<usize>, screw: Option<(glam::Mat4, Vec3)>,
        explicit: Option<(&BTreeSet<usize>, &BTreeSet<usize>)>,
    ) -> Result<[Vec<usize>; 3]> {
        let stock = explicit.is_some();
        let steps = if stock {
            op.get("steps").map(integer).transpose()?.unwrap_or_default().max(0) as usize
        } else {
            count(op, "steps", 12, 10_000)?
        };
        let theta = number(op, "angle", if stock { 0.0 } else { std::f32::consts::FRAC_PI_2 });
        let center = vector(op, if stock { "cent" } else { "center" }, Vec3::ZERO)?;
        let axis = vector(op, "axis", if stock { Vec3::ZERO } else { Vec3::Z })?;
        let axis = if stock { axis.normalize_or_zero() } else { axis.try_normalize().context("spin axis is zero")? };
        let duplicate = flag(op, "use_duplicate", false);
        let spin_space = if let Some((matrix, delta)) = screw {
            Some((matrix, delta))
        } else if stock || op.get("space").is_some() {
            let matrix = if let Some(space) = op.get("space") {
                let rows: [[f32; 4]; 4] = serde_json::from_value(space.clone())?;
                glam::Mat4::from_cols_array_2d(&rows).transpose()
            } else { glam::Mat4::IDENTITY };
            Some((matrix, vector(op, "dvec", Vec3::ZERO)?))
        } else { None };
        let edit_flags = op.get("edit_selection").and_then(Value::as_bool).unwrap_or(false)
            .then(|| EditSelection::from_mesh(self));
        let faces: BTreeSet<_> = if let Some((_, faces)) = explicit {
            faces.clone()
        } else if let Some(state) = &edit_flags {
            state.domain_ids(2).collect()
        } else {
            self.faces.iter().enumerate().filter_map(|(i, f)|
                f.corners.iter().all(|c| ids.contains(&c.vertex)).then_some(i)).collect()
        };
        let face_edges = self.face_edges_for(&faces);
        let selected_edge = |i: usize| {
            explicit.map_or_else(|| edit_flags.as_ref().map_or_else(
                || self.edges[i].iter().all(|v| ids.contains(v)),
                |s| s.flags[1][i] != 0 && s.hidden[1][i] == 0,
            ), |(edges, _)| edges.contains(&i))
        };
        let uses = self.uses();
        let mut drop_original_faces = false;
        let mut interior = FxHashSet::default();
        let mut boundary = Vec::new();
        let mut sources = Vec::new();
        for (i, &e) in self.edges.iter().enumerate() {
            let k = key(e[0], e[1]);
            let explicit = selected_edge(i);
            if !explicit && !face_edges.contains(&k) { continue; }
            let radial = uses.get(&k).map(Vec::as_slice).unwrap_or_default();
            let in_faces = radial.iter().filter(|&&(f, _)| faces.contains(&f)).count();
            if explicit && in_faces < radial.len() { drop_original_faces = true; }
            if in_faces > 1 && in_faces == radial.len() { interior.insert(k); }
            sources.push(e);
            if in_faces <= 1 {
                let adjacent = radial.iter().copied().find(|&(f, _)| faces.contains(&f)).or_else(|| radial.first().copied());
                let mut flip = if let Some((f, c)) = adjacent {
                    let along_edge = self.faces[f].corners[c].vertex == e[0];
                    if in_faces != 0 { !along_edge } else { along_edge }
                } else { false };
                flip ^= flag(op, "use_normal_flip", false);
                boundary.push((e, adjacent, flip));
            }
        }
        let wire = faces.is_empty() && boundary.iter().all(|(_, adjacent, _)| adjacent.is_none());
        if wire && single_wire_bucket(boundary.len(), self.edges.len()) {
            boundary.reverse();
        }
        let connected: BTreeSet<_> = sources.iter().flatten().copied().collect();
        if steps == 0 || ids.is_empty() {
            return Ok(if let Some((edges, faces)) = explicit {
                [ids.iter().copied().collect(), edges.iter().copied().collect(), faces.iter().copied().collect()]
            } else { Default::default() });
        }
        let starts = [self.positions.len(), self.faces.len()];
        let merge_end = !duplicate && steps >= 3 && if stock {
            flag(op, "use_merge", false)
        } else {
            flag(op, "use_auto_merge", true)
                && (theta.abs() - std::f32::consts::TAU).abs() <= 1e-6
        };
        let mut previous: BTreeMap<_, _> = ids.iter().map(|&v| (v, v)).collect();
        let back = spin_space.map(|(world, _)| world.inverse());
        ensure!(back.is_none_or(|m| m.is_finite()), "spin space matrix is singular");
        let mut last_edges = FxHashSet::default();
        let mut last_faces = Vec::new();
        let keep_caps = duplicate || merge_end || boundary.is_empty();
        let drop_original_faces = !duplicate && !merge_end && drop_original_faces;
        let flip_original_faces = !drop_original_faces && flag(op, "flip_original_faces", false);
        // The merge step splices the final extrusion into the input and
        // leaves geom_last pointing at the preceding extrusion.
        let result_step = steps - usize::from(merge_end);
        let mut last_vertices = Vec::with_capacity(ids.len());
        for step in 1..=steps {
            let angle = theta * (step as f32 / steps as f32);
            let rotation = if axis == Vec3::ZERO { glam::Quat::IDENTITY } else {
                glam::Quat::from_axis_angle(axis, angle)
            };
            let current: BTreeMap<_, _> = ids
                .iter()
                .map(|&v| {
                    (
                        v,
                        if merge_end && step == steps {
                            v
                        } else {
                            let p=self.positions[v];
                            let q = if let Some((world, d)) = spin_space {
                                back.unwrap().transform_point3(center + rotation * (world.transform_point3(p) - center + d * step as f32))
                            } else { center + rotation * (p - center) };
                            let source = if duplicate { v } else { previous[&v] };
                            let old_position = self.positions[source];
                            let new = self.add_copy(source, q);
                            // Spin transforms the base, not copied absolute
                            // shape-key coordinates.
                            self.attrs.offset_untransformed_shape_keys(new, old_position - q);
                            new
                        },
                    )
                })
                .collect();
            if !duplicate {
                self.attrs.clear_skin_roots(previous.values().copied());
            }
            if step == result_step {
                last_vertices.extend(current.values().copied());
            }
            if !merge_end || step != steps {
                for &[a, b] in &sources {
                    let old = key(a, b);
                    if !keep_caps && step != steps && interior.contains(&old) { continue; }
                    let e = [current[&a], current[&b]];
                    self.edges.push(e);
                    self.attrs.propagate_edge_split(old, &e);
                    if step == result_step { last_edges.insert(key(e[0], e[1])); }
                }
            }
            if !duplicate {
                let mut rails = FxHashSet::default();
                for &([a, b], adjacent, flip) in &boundary {
                    let mut wall = [previous[&a], previous[&b], current[&b], current[&a]];
                    if flip { wall = [wall[1], wall[0], wall[3], wall[2]]; }
                    if wire {
                        for [u, v] in [[wall[1], wall[2]], [wall[3], wall[0]]] {
                            if rails.insert(key(u, v)) { self.edges.push([u, v]); }
                        }
                    }
                    let mut face = Face::new(wall);
                    if let Some((f, j)) = adjacent {
                        let src = &self.faces[f];
                        let mut corners = [j, (j + 1) % src.corners.len()];
                        if src.corners[j].vertex != a { corners.swap(0, 1); }
                        if flip { corners.swap(0, 1); }
                        let indices = [corners[0], corners[1], corners[1], corners[0]];
                        let rows = self.attrs.capture_face_corners(f, src.corners.len());
                        for (c, i) in face.corners.iter_mut().zip(indices) { c.uv = src.corners[i].uv; }
                        let rows = indices.map(|i| rows[i].clone());
                        face.material = src.material;
                        face.smooth = src.smooth;
                        self.attrs.push_face(&self.attrs.capture_face(f), &rows);
                        self.faces.push(face);
                    } else {
                        self.push_blank_face(face);
                    }
                }
            }
            if (!merge_end || step != steps) && (keep_caps || step == steps) {
                for &i in &faces {
                    let mut f = self.faces[i].clone();
                    let data = self.attrs.capture_face(i);
                    let rows = self.attrs.capture_face_corners(i, f.corners.len());
                    for c in &mut f.corners {
                        c.vertex = current[&c.vertex];
                    }
                    self.attrs.push_face(&data, &rows);
                    if step == result_step {
                        last_faces.push(self.faces.len());
                        last_edges.extend(f.pairs().map(|(a, b)| key(a.vertex, b.vertex)));
                    }
                    self.faces.push(f);
                }
            }
            if !duplicate {
                for &v in ids {
                    if !connected.contains(&v) {
                        self.edges.push([previous[&v], current[&v]]);
                    }
                }
            }
            if merge_end && step == steps && let Some((_, d)) = spin_space.filter(|(_, d)| *d != Vec3::ZERO) {
                let delta = back.unwrap().transform_vector3(rotation * d * steps as f32);
                for &v in &last_vertices {
                    self.positions[v] += delta;
                    self.attrs.offset_untransformed_shape_keys(v, -delta);
                }
            }
            previous = current;
        }
        if flip_original_faces { self.flip_faces(&faces); }
        if !keep_caps && !interior.is_empty() || drop_original_faces {
            if drop_original_faces {
                let n = faces.len();
                self.retain_faces(|i| i >= starts[1] || !faces.contains(&i));
                for face in &mut last_faces { *face -= n; }
                self.retain_edges(|_, e| !interior.contains(&e));
            }
            let mut keep = vec![true; self.positions.len()];
            if drop_original_faces { for &i in ids { keep[i] = false; } }
            let last_start = last_vertices[0];
            if !keep_caps { keep[starts[0]..last_start].fill(false); }
            for &[a, b] in &self.edges { keep[a] = true; keep[b] = true; }
            for f in &self.faces { for c in &f.corners { keep[c.vertex] = true; } }
            if keep.contains(&false) {
                let mut map = Vec::with_capacity(keep.len());
                let mut end = 0;
                for &keep in &keep { map.push(end); end += usize::from(keep); }
                for v in &mut last_vertices { *v = map[*v]; }
                last_edges = last_edges.into_iter().map(|[a, b]| key(map[a], map[b])).collect();
                self.remove_unused(keep);
            }
        }
        self.rebuild(&FxHashSet::default());
        let last_edges: Vec<_> = self.edges.iter().enumerate().filter_map(|(i, &[a, b])|
            last_edges.contains(&key(a, b)).then_some(i)).collect();
        if edit_flags.is_some() && !merge_end {
            let mut state = EditSelection::from_mesh(self);
            state.flags.iter_mut().for_each(|f| f.fill(0));
            for (f, ids) in state.flags.iter_mut().zip([&last_vertices, &last_edges, &last_faces]) {
                for &i in ids { f[i] = 1; }
            }
            state.attach(self);
        }
        Ok([last_vertices, last_edges, last_faces])
    }

    pub fn symmetrize_edit(&mut self, op:&Value, state:&EditSelection, mode:u8) -> Result<EditSelection> {
        self.symmetrize_geometry(op,state,Some(mode))
    }

    pub(crate) fn symmetrize_sculpt(&mut self,direction:&str,threshold:f32)->Result<()> {
        let lengths=[self.positions.len(),self.edges.len(),self.faces.len()];
        let all=EditSelection {
            flags:lengths.map(|n|vec![1;n]),hidden:lengths.map(|n|vec![0;n]),..Default::default()
        };
        let order=self.symmetrize_slot_order(direction,threshold);
        self.symmetrize_geometry(&serde_json::json!({"direction":direction,"threshold":threshold,"use_shapekey":true}),
            &all,None)?;
        if let Some([vertices,edges,faces])=order {
            self.reorder_edit_elements(&vertices,&edges,&faces);
        }
        Ok(())
    }

    /// Blender symmetrizes a BMesh whose killed elements leave mempool slots that the mirrored copies
    /// reuse newest-first, and mirrored edges welded to the centre are recreated afterwards. Returns,
    /// for the element order `symmetrize_geometry` produces, the order Blender writes. `None` when an
    /// edge crosses the plane, where the split order is not reproduced.
    fn symmetrize_slot_order(&self,direction:&str,threshold:f32)->Option<[Vec<usize>;3]> {
        let axis=match direction.as_bytes().last(){Some(b'X')=>0,Some(b'Y')=>1,Some(b'Z')=>2,_=>return None};
        let sign=if direction.starts_with("NEGATIVE"){1.}else{-1.};
        let side=self.positions.iter().map(|p|{
            let v=sign*p[axis];
            if v.abs()<=threshold{0.}else{v}
        }).collect::<Vec<f32>>();
        if self.edges.iter().any(|&[a,b]|side[a]*side[b]<0.){return None;}
        let removed=side.iter().map(|&v|v>0.).collect::<Vec<_>>();
        let mut disk=vec![Vec::new();self.positions.len()];
        for (e,&[a,b]) in self.edges.iter().enumerate(){disk[a].push(e);disk[b].push(e);}
        let uses=self.uses();
        let mut alive_edge=vec![true;self.edges.len()];
        let mut alive_face=vec![true;self.faces.len()];
        let [mut free_vert,mut free_edge,mut free_face]:[Vec<usize>;3]=Default::default();
        // bisect_plane kills the outer vertices from the last one down.
        for v in (0..self.positions.len()).rev().filter(|&v|removed[v]) {
            for &e in &disk[v] {
                if !std::mem::replace(&mut alive_edge[e],false){continue;}
                let [a,b]=self.edges[e];
                if let Some(radial)=uses.get(&key(a,b)) {
                    for &(f,_) in radial.iter().rev() {
                        if std::mem::replace(&mut alive_face[f],false){free_face.push(f);}
                    }
                }
                free_edge.push(e);
            }
            free_vert.push(v);
        }
        let allocate=|free:&mut Vec<usize>,next:&mut usize|free.pop().unwrap_or_else(||{*next+=1;*next-1});
        let ordered=|mut slots:Vec<(usize,usize)>|{
            slots.sort_unstable();
            slots.into_iter().map(|(_,i)|i).collect::<Vec<_>>()
        };

        let survivors=(0..self.positions.len()).filter(|&v|!removed[v]).collect::<Vec<_>>();
        let mut next=self.positions.len();
        let mut verts=survivors.iter().enumerate().map(|(i,&v)|(v,i)).collect::<Vec<_>>();
        let mut mirrored=survivors.len();
        for &v in &survivors {
            let slot=allocate(&mut free_vert,&mut next);
            if side[v]!=0. {verts.push((slot,mirrored));mirrored+=1;}
        }

        let survivors=(0..self.edges.len()).filter(|&e|alive_edge[e]).collect::<Vec<_>>();
        let mut next=self.edges.len();
        let mut edges=survivors.iter().enumerate().map(|(i,&e)|(e,i)).collect::<Vec<_>>();
        let mut mirrored=survivors.len();
        let mut welded=Vec::new();
        for &e in &survivors {
            let slot=allocate(&mut free_edge,&mut next);
            let [a,b]=self.edges[e];
            if side[a]==0. && side[b]==0. {continue;}
            if side[a]==0. || side[b]==0. {welded.push((slot,mirrored));}
            else{edges.push((slot,mirrored));}
            mirrored+=1;
        }
        welded.sort_unstable();
        for (_,i) in welded {edges.push((allocate(&mut free_edge,&mut next),i));}

        let survivors=(0..self.faces.len()).filter(|&f|alive_face[f]).collect::<Vec<_>>();
        let mut next=self.faces.len();
        let mut faces=survivors.iter().enumerate().map(|(i,&f)|(f,i)).collect::<Vec<_>>();
        let mut mirrored=survivors.len();
        for &f in &survivors {
            let slot=allocate(&mut free_face,&mut next);
            if self.faces[f].corners.iter().any(|c|side[c.vertex]!=0.) {faces.push((slot,mirrored));mirrored+=1;}
        }
        Some([ordered(verts),ordered(edges),ordered(faces)])
    }

    fn symmetrize_geometry(&mut self, op:&Value,state:&EditSelection,mode:Option<u8>)->Result<EditSelection> {
        let dir = op["direction"].as_str().unwrap_or("NEGATIVE_X");
        let (axis, sign) = match dir {
            "NEGATIVE_X" => (0, 1.),
            "NEGATIVE_Y" => (1, 1.),
            "NEGATIVE_Z" => (2, 1.),
            "POSITIVE_X" => (0, -1.),
            "POSITIVE_Y" => (1, -1.),
            "POSITIVE_Z" => (2, -1.),
            _ => bail!("invalid symmetrize direction"),
        };
        let threshold = number(op, "threshold", 0.0001);
        let mut normal = Vec3::ZERO;
        normal[axis] = sign;
        let mut tags = super::stock::BisectTags::from_edit(state);
        let vertices = super::stock::selection_mask(self.positions.len(), state.domain_ids(0));
        self.bisect_tagged(&serde_json::json!({
            "plane_no":normal.to_array(),"threshold":threshold,"clear_outer":true,"use_snap_center":true,
        }),&vertices,Some(&mut tags))?;
        ensure!(self.positions.len()+tags.geom[0].len()<=LIMIT &&
            self.faces.len()+tags.geom[2].len()<=LIMIT,"symmetrize exceeds mesh budget");
        let starts=[self.positions.len(),self.edges.len(),self.faces.len()];
        let all_edges = tags.geom[1].len() == starts[1];
        let mut mirrors=vec![usize::MAX;starts[0]];
        let mut mirrored=BTreeSet::new();
        let use_shapekey=flag(op,"use_shapekey",false);
        for &v in &tags.geom[0] {
            let p=self.positions[v];
            if p[axis]==0. {
                mirrors[v]=v;
            } else {
                let mut q=p;
                q[axis]=-q[axis];
                let i=self.add_copy(v,q);
                if use_shapekey {mirrored.insert(i);}
                else {self.attrs.offset_untransformed_shape_keys(i,p-q);}
                mirrors[v]=i;
            }
        }
        if use_shapekey {
            let mut scale=Vec3::ONE;
            scale[axis]=-1.;
            self.attrs.transform_linear(&mirrored,glam::Quat::IDENTITY,scale);
        }
        let mirrored_vertex = |v| if mirrors[v] == usize::MAX { v } else { mirrors[v] };
        for &i in &tags.geom[1] {
            let [a,b]=self.edges[i];
            let row=[mirrored_vertex(a),mirrored_vertex(b)];
            if row==[a,b] {continue;}
            for attr in &mut self.attrs.edge_attrs {
                if let Some(&v)=attr.values.get(&key(a,b)) {
                    attr.values.insert(key(row[0],row[1]),v);
                }
            }
            self.edges.push(row);
        }
        for &i in &tags.geom[2] {
            let src=&self.faces[i];
            if !src.corners.iter().any(|c|mirrored_vertex(c.vertex)!=c.vertex) {continue;}
            let mut f=src.clone();
            for c in &mut f.corners {c.vertex=mirrored_vertex(c.vertex);}
            f.corners[1..].reverse();
            for layer in &mut self.attrs.face_attrs {
                layer.values.push(layer.values.get(i).copied().unwrap_or(AttrElem::Float(0.)));
            }
            for layer in &mut self.attrs.corner_attrs {
                let mut row=layer.values.get(i).cloned().unwrap_or_default();
                row.resize(f.corners.len(), layer.default);
                row[1..].reverse();
                layer.values.push(row);
            }
            self.faces.push(f);
        }
        let Some(mode)=mode else{
            if !all_edges { self.rebuild(&FxHashSet::default()); }
            return Ok(EditSelection::default());
        };
        let mut out=EditSelection::from_mesh(self);
        // Welding recreates the mirrored elements on a center vert, which drops them
        // from Blender's output.
        let whole=|v:usize|v>=starts[0];
        let [verts,edges,faces]=&mut out.flags;
        for (i,flag) in verts.iter_mut().enumerate() {*flag=i32::from(whole(i));}
        for (i,flag) in edges.iter_mut().enumerate() {
            *flag=i32::from(i>=starts[1] && self.edges[i].into_iter().all(whole));
        }
        for (i,flag) in faces.iter_mut().enumerate() {
            *flag=i32::from(i>=starts[2] && self.faces[i].corners.iter().all(|c|whole(c.vertex)));
        }
        for (flags,geom) in out.flags.iter_mut().zip(&tags.geom) {
            for &j in geom {flags[j]=1;}
        }
        // If every retained edge was duplicated, each mirrored face already has
        // its full boundary, and every selected face already has selected edges.
        if !all_edges {
            self.rebuild(&FxHashSet::default());
            out.flags[1].resize(self.edges.len(),0);
            out.hidden[1].resize(self.edges.len(),0);
            let picked:FxHashSet<Edge>=out.flags[2].iter().zip(&self.faces).filter(|&(&on,_)|on!=0)
                .flat_map(|(_,f)|f.pairs().map(|(a,b)|key(a.vertex,b.vertex))).collect();
            for (flag,&[a,b]) in out.flags[1].iter_mut().zip(&self.edges) {
                if picked.contains(&key(a,b)) {*flag=1;}
            }
        }
        let [verts,edges,_]=&mut out.flags;
        for (&flag,&[a,b]) in edges.iter().zip(&self.edges) {
            if flag!=0 {verts[a]=1;verts[b]=1;}
        }
        // Face mode flushes nothing more.
        if mode&3==0 {out.validate_history();} else {out.reconcile(self,mode);}
        Ok(out)
    }

    pub fn keep_sculpt_faces(self,faces:&[usize])->Self {
        let used=self.uses();
        let loose:Vec<_>=self.edges.iter().enumerate().filter_map(|(i,&[a,b])|(!used.contains_key(&key(a,b))).then_some(i)).collect();
        let mut linked=vec![false;self.positions.len()];
        for &[a,b] in &self.edges{linked[a]=true;linked[b]=true;}
        let isolated:Vec<_>=linked.iter().enumerate().filter_map(|(i,&linked)|(!linked).then_some(i)).collect();
        self.retain_geometry(&isolated,&loose,faces)
    }

    pub fn sculpt_boundary_loop(&mut self,smoothing:usize) {
        let used=self.uses();
        let boundary:Vec<_>=self.edges.iter().copied().filter(|&[a,b]|
            used.get(&key(a,b)).is_some_and(|rows|rows.len()==1)).collect();
        let mut duplicate=vec![usize::MAX;self.positions.len()];
        for [a,b] in &boundary{duplicate[*a]=0;duplicate[*b]=0;}
        for (v,out) in duplicate.iter_mut().enumerate(){
            if *out==0{*out=self.add_copy(v,self.positions[v]);}
        }
        for &[a,b] in &boundary{
            let (p,q)=(duplicate[a],duplicate[b]);
            self.edges.push([p,q]);
            for attr in &mut self.attrs.edge_attrs{
                if let Some(value)=attr.values.get(&key(a,b)).copied(){attr.values.insert(key(p,q),value);}
            }
        }
        if let Some(root)=self.attrs.point_attrs.iter_mut().find(|a|a.name=="skin_modifier_root"){
            for (v,&duplicate) in duplicate.iter().enumerate(){
                if duplicate!=usize::MAX {root.values[v]=attrs::AttrElem::Bool(false);}
            }
        }
        for [a,b] in boundary{
            let Some(&[(face,loop_id)])=used.get(&key(a,b)).map(Vec::as_slice)else{continue;};
            let first=self.faces[face].corners[loop_id];
            let next_id=(loop_id+1)%self.faces[face].corners.len();
            let next=self.faces[face].corners[next_id];
            let p=Corner{vertex:duplicate[first.vertex],..first};
            let q=Corner{vertex:duplicate[next.vertex],..next};
            let mut attrs=self.attrs.capture_face(face);
            if let Some(i)=self.attrs.face_attrs.iter().position(|a|a.name==".hide_poly"){
                attrs[i]=attrs::AttrElem::Bool(false);
            }
            let corners=self.attrs.capture_face_corners(face,self.faces[face].corners.len());
            let rows=[corners[next_id].clone(),corners[loop_id].clone(),corners[loop_id].clone(),corners[next_id].clone()];
            self.faces.push(self.faces[face].child(vec![next,first,p,q]));
            self.attrs.push_face(&attrs,&rows);
        }
        self.rebuild(&FxHashSet::default());
        if smoothing==0{return;}
        let mut adjacency=vec![Vec::new();self.positions.len()];
        let mut boundary=vec![false;self.positions.len()];
        let used=self.uses();
        for &[a,b] in &self.edges {
            adjacency[a].push(b);
            adjacency[b].push(a);
            if used.get(&key(a,b)).is_some_and(|uses|uses.len()==1){boundary[a]=true;boundary[b]=true;}
        }
        let mut next=self.positions.clone();
        for _ in 0..smoothing {
            for boundary_step in [false,false,false,true] {
                for (i,to) in next.iter_mut().enumerate(){
                    *to=self.positions[i];
                    if boundary[i]==boundary_step && !adjacency[i].is_empty(){
                        let sum=adjacency[i].iter().map(|&v|self.positions[v]).sum::<Vec3>();
                        *to=sum*(1./adjacency[i].len() as f32);
                    }
                }
                std::mem::swap(&mut self.positions,&mut next);
            }
        }
    }

    /// Extract a face/edge/vertex subset, retaining the chosen faces' boundaries.
    pub fn extract_geometry(&self, verts: &[usize], edges: &[usize], faces: &[usize]) -> Mesh {
        let faces: BTreeSet<_> = faces.iter().copied().collect();
        let boundary = self.face_edges_for(&faces);
        let wanted_edges: FxHashSet<_> = edges.iter().copied().collect();
        let edges: Vec<_> = self.edges.iter().enumerate().filter_map(|(i, &[a,b])| {
            (wanted_edges.contains(&i) || boundary.contains(&key(a,b))).then_some(i)
        }).collect();
        let verts: BTreeSet<_> = verts.iter().copied().chain(edges.iter().flat_map(|&i| self.edges[i]))
            .chain(faces.iter().flat_map(|&i| self.faces[i].corners.iter().map(|c| c.vertex))).collect();
        self.extract_geometry_ordered(&verts.into_iter().collect::<Vec<_>>(), &edges, &faces.into_iter().collect::<Vec<_>>())
    }

    /// Extract a closed subset, with every domain in the supplied order.
    pub fn extract_geometry_ordered(&self, verts: &[usize], edges: &[usize], faces: &[usize]) -> Mesh {
        let indices: FxHashMap<_, _> = verts.iter().enumerate().map(|(i, &old)| (old,i)).collect();
        let positions = verts.iter().map(|&i| self.positions[i]).collect();
        let faces_out = faces.iter().map(|&i| {
            let mut face = self.faces[i].clone();
            for c in &mut face.corners { c.vertex = indices[&c.vertex]; }
            face
        }).collect();
        let rows = |a: &attrs::DomainAttr, members: &[usize]| attrs::DomainAttr {
            name: a.name.clone(), data_type: a.data_type,
            values: members.iter().filter_map(|&i| a.values.get(i).copied()).collect(),
        };
        let attrs = MeshAttrs {
            vertex_group_names: self.attrs.vertex_group_names.clone(),
            vertex_weights: verts.iter().filter_map(|&i| self.attrs.vertex_weights.get(i).cloned()).collect(),
            shape_keys: self.attrs.shape_keys.iter().map(|sk| attrs::ShapeKeyLayer {
                name: sk.name.clone(), block_old: sk.block_old, is_basis: sk.is_basis,
                deltas: verts.iter().filter_map(|&i| sk.deltas.get(i).copied()).collect(),
            }).collect(),
            point_attrs: self.attrs.point_attrs.iter().map(|a| rows(a, verts)).collect(),
            face_attrs: self.attrs.face_attrs.iter().map(|a| rows(a, faces)).collect(),
            corner_attrs: self.attrs.corner_attrs.iter().map(|a| attrs::CornerDomainAttr {
                name: a.name.clone(), data_type: a.data_type, default: a.default,
                values: faces.iter().filter_map(|&i| a.values.get(i).cloned()).collect(),
            }).collect(),
            edge_attrs: self.attrs.edge_attrs.iter().map(|a| attrs::EdgeDomainAttr {
                name: a.name.clone(), data_type: a.data_type, default: a.default,
                values: edges.iter().filter_map(|&i| {
                    let [p,q] = self.edges[i];
                    a.values.get(&key(p,q)).map(|&v| (key(indices[&p],indices[&q]),v))
                }).collect(),
            }).collect(),
        };
        Mesh { positions, edges: edges.iter().map(|&i| {
            let [a,b] = self.edges[i];
            [indices[&a],indices[&b]]
        }).collect(), faces: faces_out, attrs }
    }

    /// Component rows in the order visited by `BM_mesh_calc_edge_groups_as_arrays`.
    pub fn loose_separate_groups(&self) -> Vec<[Vec<usize>; 3]> {
        const END: usize = usize::MAX;
        let mut disk = vec![[END; 2]; self.positions.len()];
        let mut next = vec![END; 2 * self.edges.len()];
        for (e, &[a,b]) in self.edges.iter().enumerate() {
            for (side, v) in [a,b].into_iter().enumerate().take(if a == b { 1 } else { 2 }) {
                let link = 2*e+side;
                let [head, tail] = &mut disk[v];
                if *tail == END { *head = link; } else { next[*tail] = link; }
                *tail = link;
            }
        }
        let radial = self.uses();
        let mut seen_verts = vec![false; self.positions.len()];
        let mut seen_edges = vec![false; self.edges.len()];
        let mut seen_faces = vec![false; self.faces.len()];
        let mut groups = Vec::new();
        let mut stack = Vec::new();
        for root in 0..self.positions.len() {
            if std::mem::replace(&mut seen_verts[root], true) { continue; }
            let mut group = [vec![root], Vec::new(), Vec::new()];
            stack.push(root);
            while let Some(v) = stack.pop() {
                let mut link = disk[v][0];
                while link != END {
                    let e = link/2;
                    link = next[link];
                    if std::mem::replace(&mut seen_edges[e], true) { continue; }
                    group[1].push(e);
                    let [a,b] = self.edges[e];
                    if let Some((last, rest)) = radial.get(&key(a,b)).and_then(|rows| rows.split_last()) {
                        for &(f, _) in std::iter::once(last).chain(rest) {
                            if !std::mem::replace(&mut seen_faces[f], true) { group[2].push(f); }
                        }
                    }
                    let other = if a == v { b } else { a };
                    if !std::mem::replace(&mut seen_verts[other], true) {
                        group[0].push(other);
                        stack.push(other);
                    }
                }
            }
            groups.push(group);
        }
        groups
    }

    /// Compact the original cage in place after copying the other parts.
    pub fn retain_geometry(mut self, verts: &[usize], edges: &[usize], faces: &[usize]) -> Mesh {
        let mut face_keep = vec![false; self.faces.len()];
        for &i in faces { face_keep[i] = true; }
        let mut edge_keep = vec![false; self.edges.len()];
        for &i in edges { edge_keep[i] = true; }
        let face_edges = || faces.iter().flat_map(|&i| {
            self.faces[i].pairs().map(|(a, b)| key(a.vertex, b.vertex))
        });
        if edges.len() > self.edges.len() / 2 {
            // For a small split, only the excluded edges need a boundary lookup.
            let mut pending: FxHashMap<_, _> = self.edges.iter().enumerate()
                .filter_map(|(i, &[a, b])| (!edge_keep[i]).then(|| (key(a, b), i)))
                .collect();
            if !pending.is_empty() {
                for edge in face_edges() {
                    if let Some(i) = pending.remove(&edge) {
                        edge_keep[i] = true;
                        if pending.is_empty() { break; }
                    }
                }
            }
            self.retain_edges(|i, _| edge_keep[i]);
        } else {
            let boundary: FxHashSet<_> = face_edges().collect();
            self.retain_edges(|i, e| edge_keep[i] || boundary.contains(&e));
        }
        self.retain_faces(|i| face_keep[i]);
        let mut keep = vec![false; self.positions.len()];
        for &i in verts { keep[i] = true; }
        self.remove_unused(keep);
        self
    }

    /// `mesh.unsubdivide` over the selected `verts`, in Blender's element order.
    pub fn unsubdivide_edit(&mut self, verts: &[usize], iterations: usize) -> Result<()> {
        self.apply_bm(crate::blend_bridge::BmEditOp::Unsubdivide { verts, iterations })?;
        Ok(())
    }

    /// `mesh.edge_face_add` in Blender's element order; returns the resulting
    /// selection and whether geometry changed. A lone vertex or edge may extend
    /// the selection even when nothing is added.
    pub fn edge_face_add(&mut self, selection: &EditSelection, mode: u8, material: i32) -> Result<(EditSelection, bool)> {
        let edit = crate::blend_bridge::BmEditOp::EdgeFaceAdd { selection, mode, material };
        let done = crate::blend_bridge::bm_edit(self, edit, selection.active_face)
            .context("mesh cannot be edited as a BMesh")?;
        *self = done.mesh;
        done.selection.context("edge_face_add returned no selection")
    }

    pub(super) fn push_blank_face(&mut self, face: Face) {
        let attrs = self.attrs.default_face();
        let rows = vec![self.attrs.default_corner(); face.corners.len()];
        self.attrs.push_face(&attrs, &rows);
        self.faces.push(face);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn panels() -> Mesh {
        let positions = (0..6)
            .map(|i| Vec3::new((i % 3) as f32, (i / 3) as f32, 0.))
            .collect::<Vec<_>>();
        let mut faces = vec![Face::new([0, 1, 4, 3]), Face::new([1, 2, 5, 4])];
        for (i, f) in faces.iter_mut().enumerate() {
            f.material = i as u32 + 2;
            for c in &mut f.corners {
                c.uv = positions[c.vertex].truncate() + Vec2::splat(i as f32 * 10.);
            }
        }
        Mesh {
            positions,
            faces,
            ..Default::default()
        }
    }

    #[test]
    fn separate_retains_shared_boundary_and_authored_wires_in_order() {
        let mut mesh = panels();
        mesh.positions.push(Vec3::new(3., 0., 0.));
        mesh.edges.push([5, 6]);
        mesh.rebuild(&FxHashSet::default());
        let shared = key(1, 4);
        let other_edges: Vec<_> = mesh.edges.iter().enumerate()
            .filter_map(|(i, &[a, b])| (key(a, b) != shared).then_some(i))
            .collect();
        let expected = mesh.extract_geometry(&[], &other_edges, &[1]);
        let actual = mesh.clone().retain_geometry(&[], &other_edges, &[1]);
        assert_eq!(actual, expected);
        let wire = mesh.extract_geometry(&[], &[0], &[1]);
        assert_eq!(mesh.retain_geometry(&[], &[0], &[1]), wire);
    }

    #[test]
    fn parity_mesh_edit_delete_faces_preserves_neighbor() {
        let mesh = panels();
        let out = mesh
            .apply(&[json!({"op":"delete","type":"FACE","selection":{"faces":[0]}})])
            .unwrap();
        assert_eq!(
            (out.positions.len(), out.edges.len(), out.faces.len()),
            (4, 4, 1)
        );
        let f = &out.faces[0];
        assert_eq!(f.material, 3);
        assert_eq!(f.area(&out.positions), Vec3::Z * 2.);
        assert_eq!(
            f.corners.iter().map(|c| c.uv).collect::<Vec<_>>(),
            mesh.faces[1]
                .corners
                .iter()
                .map(|c| c.uv)
                .collect::<Vec<_>>()
        );
        let only_face = mesh
            .apply(&[json!({"op":"delete","type":"ONLY_FACE","selection":{"faces":[0]}})])
            .unwrap();
        assert_eq!(
            (
                only_face.positions.len(),
                only_face.edges.len(),
                only_face.faces.len()
            ),
            (6, 7, 1)
        );
        assert_eq!(only_face.faces[0], mesh.faces[1]);
    }

    #[test]
    fn parity_mesh_edit_dissolve_shared_edge_removes_degree_two_vertices() {
        let mut mesh = panels();
        mesh.rebuild(&FxHashSet::default());
        let seam = mesh
            .edges
            .iter()
            .position(|&[a, b]| key(a, b) == [1, 4])
            .unwrap();
        mesh.attrs.edge_attrs.push(attrs::EdgeDomainAttr {
            name: "uv_seam".into(),
            data_type: 0,
            default: AttrElem::Bool(false),
            values: BTreeMap::from([
                ([0, 1], AttrElem::Bool(true)),
                ([1, 4], AttrElem::Bool(true)),
            ]),
        });
        let out = mesh
            .apply(&[json!({"op":"dissolve_edges","selection":{"edges":[seam]},"use_verts":true})])
            .unwrap();
        assert_eq!(
            (out.positions.len(), out.edges.len(), out.faces.len()),
            (4, 4, 1)
        );
        assert_eq!(out.faces[0].area(&out.positions), Vec3::Z * 4.);
        assert_eq!(
            out.faces[0]
                .corners
                .iter()
                .map(|v| out.positions[v.vertex])
                .collect::<Vec<_>>(),
            [Vec3::ZERO, Vec3::X * 2., Vec3::X * 2. + Vec3::Y, Vec3::Y]
        );
        assert_eq!(
            out.faces[0]
                .corners
                .iter()
                .map(|c| c.uv)
                .collect::<Vec<_>>(),
            [[0., 0.], [12., 10.], [12., 11.], [0., 1.]].map(Vec2::from_array)
        );
        let edges = &out.attrs.edge_attrs[0].values;
        assert_eq!(edges.get(&[0, 1]), Some(&AttrElem::Bool(true)));
        assert_ne!(edges.get(&[0, 2]), Some(&AttrElem::Bool(true)));
    }

    #[test]
    fn parity_mesh_edit_bridge_two_square_wires_winds_outward() {
        let mut mesh = Mesh::default();
        for z in [0., 2.] {
            let start = mesh.positions.len();
            mesh.positions
                .extend([[0., 0., z], [1., 0., z], [1., 1., z], [0., 1., z]].map(Vec3::from_array));
            mesh.edges
                .extend((0..4).map(|i| [start + i, start + (i + 1) % 4]));
        }
        let out = mesh.apply(&[json!({"op":"bridge_loops"})]).unwrap();
        assert_eq!(
            (out.positions.len(), out.edges.len(), out.faces.len()),
            (8, 12, 4)
        );
        for f in &out.faces {
            let c = f
                .corners
                .iter()
                .map(|v| out.positions[v.vertex])
                .sum::<Vec3>()
                * 0.25;
            assert!(f.area(&out.positions).dot(c - Vec3::new(0.5, 0.5, 1.)) > 0.);
        }
    }

    #[test]
    fn parity_mesh_edit_bisect_preserves_quad_winding_and_material() {
        let positions = (0..8)
            .map(|i| {
                Vec3::new(
                    if i & 4 == 0 { -1. } else { 1. },
                    if i & 2 == 0 { -1. } else { 1. },
                    if i & 1 == 0 { -1. } else { 1. },
                )
            })
            .collect();
        let faces = [
            [0, 1, 3, 2],
            [2, 3, 7, 6],
            [6, 7, 5, 4],
            [4, 5, 1, 0],
            [2, 6, 4, 0],
            [7, 3, 1, 5],
        ]
        .into_iter()
        .enumerate()
        .map(|(i, v)| {
            let mut f = Face::new(v);
            f.material = i as u32;
            f
        })
        .collect();
        let mesh = Mesh {
            positions,
            faces,
            ..Default::default()
        };
        let out = mesh
            .apply(&[json!({"op":"bisect","plane_no":[1,0,0]})])
            .unwrap();
        assert_eq!(
            (out.positions.len(), out.edges.len(), out.faces.len()),
            (12, 20, 10)
        );
        assert_eq!(out.positions.iter().filter(|p| p.x == 0.).count(), 4);
        for f in &out.faces {
            assert_eq!(f.corners.len(), 4);
            assert!(
                f.area(&out.positions)
                    .dot(mesh.faces[f.material as usize].area(&mesh.positions))
                    > 0.
            );
        }
    }

    #[test]
    fn parity_mesh_edit_single_loop_cut_slides_both_sides_of_a_quad() {
        let mut mesh = panels();
        mesh.faces.truncate(1);
        mesh.rebuild(&FxHashSet::default());
        let edge = mesh.edges.iter().position(|&e| e == [0, 1]).unwrap();
        let out = mesh
            .apply(&[json!({"op":"loop_cut","selection":{"edges":[edge]},"slide":0.5})])
            .unwrap();
        assert_eq!(out.faces.len(), 2);
        assert_eq!(
            &out.positions[6..],
            &[Vec3::new(0.75, 0., 0.), Vec3::new(0.75, 1., 0.)]
        );
        for f in &out.faces {
            assert_eq!(f.corners.len(), 4);
        }
    }

    #[test]
    fn parity_mesh_edit_grid_fill_opposes_the_first_wire_edge() {
        let mesh = Mesh {
            positions: vec![Vec3::ZERO, Vec3::X, Vec3::X + Vec3::Y, Vec3::Y],
            edges: vec![[0, 1], [1, 2], [2, 3], [3, 0]],
            ..Default::default()
        };
        let grid = mesh.apply(&[json!({"op":"grid_fill"})]).unwrap();
        assert_eq!(grid.faces[0].area(&grid.positions), -2. * Vec3::Z);
        let mut reversed = mesh;
        reversed.edges.iter_mut().for_each(|edge| edge.reverse());
        let grid = reversed.apply(&[json!({"op":"grid_fill"})]).unwrap();
        assert_eq!(grid.faces[0].area(&grid.positions), 2. * Vec3::Z);
    }

    #[test]
    fn parity_mesh_edit_extruded_wire_face_opposes_the_authored_edge() {
        let mesh = Mesh {
            positions: vec![Vec3::ZERO, Vec3::X],
            edges: vec![[0, 1]],
            ..Default::default()
        };
        let extrusion = mesh
            .apply(&[json!({"op":"extrude","selection":{"edges":[0]},"offset":[0,0,1]})])
            .unwrap();
        assert_eq!(extrusion.faces[0].area(&extrusion.positions), 2. * Vec3::Y);
    }

    #[test]
    fn parity_mesh_edit_spin_advances_about_the_positive_axis() {
        let mesh = Mesh {
            positions: vec![Vec3::X, Vec3::X + Vec3::Z],
            edges: vec![[0, 1]],
            ..Default::default()
        };
        let out = mesh
            .apply(&[json!({"op":"spin","angle":std::f32::consts::FRAC_PI_2,"steps":4})])
            .unwrap();
        assert_eq!((out.positions.len(), out.edges.len(), out.faces.len()), (10, 13, 4));
        for (ring, [x, y]) in [
            [1.0, 0.0],
            [0.923_879_5, 0.382_683_46],
            [0.707_106_77, 0.707_106_77],
            [0.382_683_43, 0.923_879_5],
            [0.0, 1.0],
        ]
        .into_iter()
        .enumerate()
        {
            assert!(out.positions[ring * 2].abs_diff_eq(Vec3::new(x, y, 0.), 1e-6));
            assert!(out.positions[ring * 2 + 1].abs_diff_eq(Vec3::new(x, y, 1.), 1e-6));
        }
    }

    #[test]
    fn parity_mesh_edit_explicit_weld_uses_target_position_without_centroid() {
        let mut mesh = panels();
        mesh.faces.truncate(1);
        mesh.positions.push(Vec3::new(5., 5., 3.));
        let out = mesh
            .apply(&[json!({"op":"weld_verts","targetmap":[[0,6]]})])
            .unwrap();
        assert_eq!(
            (out.positions.len(), out.edges.len(), out.faces.len()),
            (6, 4, 1)
        );
        assert_eq!(
            out.positions[out.faces[0].corners[0].vertex],
            Vec3::new(5., 5., 3.)
        );
        assert_eq!(out.faces[0].corners[0].uv, Vec2::ZERO);
        assert!(
            mesh.apply(&[json!({"op":"weld_verts","targetmap":[[0,1],[1,0]]})])
                .is_err()
        );
    }
}

/// `BM_face_split`: the old face always owns the forward arc. The first
/// original loop picks a start on the other arc based on its new neighbors.
pub(super) fn face_split_first_loops(n:usize, a:usize, b:usize) -> (usize,usize) {
    let arc=(b+n-a)%n;
    let relative=(n-a)%n;
    let other=|first, len, rest| if first==0 {rest-1} else if first==len-1 {0}else{rest};
    if relative<arc {
        (relative,other(relative,arc,n-arc))
    } else {
        let relative=(n-b)%n;
        (other(relative,n-arc,arc),relative)
    }
}

fn bisect_face_loops(
    poly:&[(Corner,f32)],positions:&[Vec3],dir:Vec3,center:impl Fn(usize)->bool,edges:&mut Vec<Edge>,
)->Vec<Vec<usize>> {
    let n=poly.len();
    let centered=|i:usize|center(poly[i].0.vertex);
    let mut aligned:Vec<_>=(0..n).filter(|&i|centered(i)).collect();
    let mut paths=vec![(0..n).collect::<Vec<_>>()];
    if aligned.len()<2 {return paths;}
    let adjacent=|a,b|(a+1)%n==b||(b+1)%n==a;
    let mut pairs=Vec::new();
    if aligned.len()==2 {
        pairs.push([aligned[0],aligned[1]]);
    }else{
        let vertex=|i:usize|positions[poly[i].0.vertex];
        let dir=if dir.length_squared()>0. {dir}
        else if let Some(d)=aligned.iter().map(|&v|vertex(aligned[0])-vertex(v)).find(|d|d.length_squared()>0.) {d}
        else {return paths;};
        let side=|i:usize|if poly[i].1<0. {-1}else if poly[i].1>0. {1}else{0};
        let mut skip:Vec<_>=(0..n).map(|i|side((i+n-1)%n)==side((i+1)%n)).collect();
        if let Some(first)=(0..n).find(|&i|!centered(i)) {
            let mut i=(first+1)%n;
            while i!=first {
                if !centered(i) {i=(i+1)%n;continue;}
                let start=i;
                while centered(i) {i=(i+1)%n;}
                if side((start+n-1)%n)==side(i) {
                    let mut j=start;
                    while j!=i {skip[j]=true;j=(j+1)%n;}
                }
            }
        }
        aligned.sort_by(|&a,&b|dir.dot(vertex(a)).total_cmp(&dir.dot(vertex(b))));
        let mut inside=false;
        for pair in aligned.windows(2) {
            let (a,b)=(pair[0],pair[1]);
            if adjacent(a,b) {continue;}
            if !skip[a] {inside=!inside;}
            if inside {pairs.push([a,b]);}
        }
    }
    for [a,b] in pairs {
        let Some((slot,ia,ib))=paths.iter().enumerate().find_map(|(j,ring)|{
            Some((j,ring.iter().position(|&i|i==a)?,ring.iter().position(|&i|i==b)?))
        }) else {continue;};
        let row=&paths[slot];
        let n=row.len();
        let distance=(ib+n-ia)%n;
        if distance<2||distance+1==n {continue;}
        let mut f1:Vec<_>=row.iter().copied().cycle().skip(ia).take(distance+1).collect();
        let mut f2:Vec<_>=row.iter().copied().cycle().skip(ib).take(n-distance+1).collect();
        let (start1,start2)=face_split_first_loops(n,ia,ib);
        f1.rotate_left(start1);
        f2.rotate_left(start2);
        paths[slot]=f1;
        paths.push(f2);
        edges.push([poly[a].0.vertex,poly[b].0.vertex]);
    }
    paths
}

fn bisect_cap_rings(positions:&[Vec3],edges:&BTreeSet<Edge>,normal:Vec3)->Result<Vec<Vec<usize>>> {
    use spade::{ConstrainedDelaunayTriangulation,Point2,Triangulation};
    let (u,v)=normal.normalize().any_orthonormal_pair();
    let project=|i:usize| {
        let p=positions[i];
        Point2::new(u.as_dvec3().dot(p.as_dvec3()),v.as_dvec3().dot(p.as_dvec3()))
    };
    let crosses=|p:Point2<f64>,a:Point2<f64>,b:Point2<f64>| {
        (a.y>p.y)!=(b.y>p.y) && p.x<a.x+(p.y-a.y)*(b.x-a.x)/(b.y-a.y)
    };
    if let Ok(paths)=edge_paths(edges) {
        let rings:Vec<_>=paths.into_iter().filter_map(|(path,closed)|closed.then_some(path)).collect();
        let nested=rings.iter().enumerate().any(|(i,r)| {
            let p=project(r[0]);
            rings.iter().enumerate().any(|(j,s)|i!=j&&s.iter().zip(s.iter().cycle().skip(1))
                .filter(|&(&a,&b)|crosses(p,project(a),project(b))).count()%2!=0)
        });
        if !nested {return Ok(rings);}
    }
    let mut neighbors=FxHashMap::<usize,Vec<usize>>::default();
    for &[a,b] in edges {
        neighbors.entry(a).or_default().push(b);
        neighbors.entry(b).or_default().push(a);
    }
    let mut leaves:Vec<_>=neighbors.iter().filter_map(|(&i,row)|(row.len()<2).then_some(i)).collect();
    while let Some(i)=leaves.pop() {
        if let Some(row)=neighbors.remove(&i) {
            for j in row {
                let row=neighbors.get_mut(&j).unwrap();
                row.retain(|&k|k!=i);
                if row.len()<2 {leaves.push(j);}
            }
        }
    }
    let mut cdt=ConstrainedDelaunayTriangulation::<Point2<f64>>::new();
    let mut verts=Vec::new();
    let mut handles=FxHashMap::default();
    let mut constraints=Vec::new();
    for &[a,b] in edges {
        if !neighbors.contains_key(&a)||!neighbors.contains_key(&b) {continue;}
        let mut insert=|i|->Result<_> {
            if let Some(&h)=handles.get(&i) {return Ok(h);}
            let h=cdt.insert(project(i))?;
            if h.index()==verts.len() {verts.push(i);}
            handles.insert(i,h);
            Ok(h)
        };
        let (i,j)=(insert(a)?,insert(b)?);
        if i!=j {constraints.push([i,j]);}
    }
    for &[i,j] in &constraints {cdt.try_add_constraint(i,j);}
    let rows:Vec<_>=constraints.iter().map(|&[i,j]|[project(verts[i.index()]),project(verts[j.index()])]).collect();
    let mut faces=Vec::new();
    let mut diagonal=FxHashMap::default();
    let mut joins=Vec::new();
    for f in cdt.inner_faces() {
        let [a,b,c]=f.positions();
        let p=Point2::new((a.x+b.x+c.x)/3.,(a.y+b.y+c.y)/3.);
        if rows.iter().filter(|&&[a,b]|crosses(p,a,b)).count()%2==0 {continue;}
        for e in f.adjacent_edges() {
            if e.as_undirected().is_constraint_edge() {continue;}
            let [a,b]=e.vertices().map(|v|verts[v.index()]);
            if let Some(j)=diagonal.remove(&[b,a]) {joins.push((faces.len(),j,a,b));}
            else {diagonal.insert([a,b],faces.len());}
        }
        faces.push(f.vertices().map(|v|verts[v.index()]).to_vec());
    }
    let mut parents:Vec<_>=(0..faces.len()).collect();
    fn root(parents:&mut [usize],mut x:usize)->usize {
        while parents[x]!=x {parents[x]=parents[parents[x]];x=parents[x];}
        x
    }
    for (i,j,a,b) in joins {
        let (i,j)=(root(&mut parents,i),root(&mut parents,j));
        if i==j {continue;}
        let [p,q]=[&faces[i],&faces[j]];
        let slot=|path:&[usize],a,b|path.iter().zip(path.iter().cycle().skip(1)).position(|(&x,&y)|x==a&&y==b);
        let (Some(x),Some(y))=(slot(p,a,b),slot(q,b,a)) else {continue;};
        if p.iter().any(|&v|v!=a&&v!=b&&q.contains(&v)) {continue;}
        faces[i]=p.iter().cycle().skip(x+1).take(p.len())
            .chain(q.iter().cycle().skip(y+2).take(q.len()-2)).copied().collect();
        faces[j].clear();parents[j]=i;
    }
    faces.retain(|r|!r.is_empty());
    Ok(faces)
}

fn edge_paths(edges: &BTreeSet<Edge>) -> Result<Vec<(Vec<usize>, bool)>> {
    let mut neighbors = BTreeMap::<usize, Vec<usize>>::new();
    for &[a, b] in edges {
        neighbors.entry(a).or_default().push(b);
        neighbors.entry(b).or_default().push(a);
    }
    ensure!(
        neighbors.values().all(|v| v.len() <= 2),
        "edges must form unbranched paths"
    );
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    let roots = neighbors
        .iter()
        .filter_map(|(&i, v)| (v.len() == 1).then_some(i))
        .chain(neighbors.keys().copied());
    for root in roots {
        if !seen.insert(root) {
            continue;
        }
        let mut path = vec![root];
        let (mut prev, mut at) = (usize::MAX, root);
        let mut closed = false;
        while let Some(&next) = neighbors[&at].iter().find(|&&n| n != prev) {
            if !seen.insert(next) {
                closed = next == root;
                break;
            }
            path.push(next);
            (prev, at) = (at, next);
        }
        result.push((path, closed));
    }
    Ok(result)
}

use super::*;
use attrs::AttrElem;

impl Mesh {
    pub(super) fn flip_faces(&mut self, ids: &BTreeSet<usize>) {
        for &id in ids {
            // Blender keeps the first loop when reversing a polygon.
            self.faces[id].corners[1..].reverse();
            for layer in &mut self.attrs.corner_attrs {
                layer.values[id][1..].reverse();
            }
        }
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

    pub(super) fn retain_edges(&mut self, keep: impl Fn(usize, Edge) -> bool) {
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

    fn weld_preserving_targets(&mut self, map: &[usize]) {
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
        let mut groups = Vec::<Vec<usize>>::new();
        if kind == "COLLAPSE" {
            let mut adjacency = vec![Vec::new(); self.positions.len()];
            for &[a, b] in &self.edges {
                if ids.contains(&a) && ids.contains(&b) {
                    adjacency[a].push(b);
                    adjacency[b].push(a);
                }
            }
            let mut pending = ids.clone();
            while let Some(root) = pending.pop_first() {
                let mut part = vec![root];
                let mut at = 0;
                while at < part.len() {
                    for &next in &adjacency[part[at]] {
                        if pending.remove(&next) {
                            part.push(next);
                        }
                    }
                    at += 1;
                }
                groups.push(part);
            }
        } else {
            groups.push(ids.iter().copied().collect());
        }
        let mut map: Vec<_> = (0..self.positions.len()).collect();
        for group in groups {
            if group.len() < 2 {
                continue;
            }
            let rep = match kind {
                "CENTER" | "CURSOR" | "COLLAPSE" => group[0],
                "FIRST" | "LAST" => {
                    let i = usize::try_from(integer(&op["target"])?)?;
                    ensure!(ids.contains(&i), "merge target is not selected");
                    i
                }
                _ => bail!("unsupported merge type '{kind}'"),
            };
            if !matches!(kind, "FIRST" | "LAST") {
                let inv = 1. / group.len() as f32;
                let center = if kind == "CURSOR" {
                    vector(op, "cursor", Vec3::ZERO)?
                } else {
                    group.iter().map(|&i| self.positions[i]).sum::<Vec3>() * inv
                };
                self.positions[rep] = center;
                let sources: Vec<_> = group.iter().map(|&i| (i, inv)).collect();
                self.attrs.blend_vert_into(rep, &sources);
            }
            for i in group {
                map[i] = rep;
            }
        }
        self.weld_preserving_targets(&map);
        Ok(())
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
        self.dissolve_tagged(op, sel, None)
    }

    pub(super) fn dissolve_tagged(
        &mut self, op: &Value, sel: &Selection, out: Option<&mut Vec<usize>>,
    ) -> Result<()> {
        let name = op["op"].as_str().unwrap_or("");
        if name == "dissolve_limited" {
            return self.dissolve_planar(op, sel);
        }
        let uses = self.uses();
        let edges = match name {
            "dissolve_edges" => sel
                .ids
                .iter()
                .map(|&i| {
                    let [a, b] = self.edges[i];
                    key(a, b)
                })
                .collect(),
            "dissolve_faces" => uses.iter().filter_map(|(&e, f)| {
                (f.len() == 2 && f.iter().all(|&(i, _)| sel.ids.contains(&i))).then_some(e)
            }).collect(),
            "dissolve_verts" => uses.keys().filter(|e| e.iter().any(|i| sel.ids.contains(i))).copied().collect(),
            _ => unreachable!(),
        };
        let removed = self.join_faces_tagged(&edges, &uses, out)?;
        if op["op"] == "dissolve_verts" {
            self.dissolve_corners(&sel.ids, flag(op, "use_face_split", false));
        } else if flag(op, "use_verts", op["op"] != "dissolve_faces") && !removed.is_empty() {
            let mut degree = vec![0; self.positions.len()];
            for &[a, b] in &self.edges {
                degree[a] += 1;
                degree[b] += 1;
            }
            let corners = removed
                .iter()
                .flatten()
                .filter(|&&v| degree[v] <= 2)
                .copied()
                .collect();
            self.dissolve_corners(&corners, false);
        }
        Ok(())
    }

    fn dissolve_corners(&mut self, ids: &BTreeSet<usize>, face_split: bool) {
        let old = self.face_edges();
        let mut adjacency = vec![Vec::new(); self.positions.len()];
        for &[a, b] in &self.edges {
            adjacency[a].push(b);
            adjacency[b].push(a);
        }
        let mut keep = vec![true; self.positions.len()];
        let mut dropped_faces = BTreeSet::new();
        for (i, f) in self.faces.iter_mut().enumerate() {
            if face_split && f.corners.iter().filter(|c| ids.contains(&c.vertex)).count() > 1 {
                continue;
            }
            for j in (0..f.corners.len()).rev() {
                if ids.contains(&f.corners[j].vertex) {
                    f.corners.remove(j);
                    for a in &mut self.attrs.corner_attrs {
                        a.values[i].remove(j);
                    }
                }
            }
            if f.corners.len() < 3 {
                dropped_faces.insert(i);
            }
        }
        self.retain_faces(|i| !dropped_faces.contains(&i));
        let used: BTreeSet<_> = self
            .faces
            .iter()
            .flat_map(|f| f.corners.iter().map(|c| c.vertex))
            .collect();
        for &i in ids {
            keep[i] = used.contains(&i);
        }
        // A replacement edge inherits flags from the dissolved path.
        let mut paths = BTreeMap::<Edge, BTreeSet<Edge>>::new();
        let mut processed = BTreeSet::new();
        for &i in ids {
            if keep[i] || adjacency[i].len() != 2 || processed.contains(&i) {
                continue;
            }
            let ends = &adjacency[i];
            let walk =
                |mut from: usize, mut to: usize, sources: &mut BTreeSet<Edge>| -> Option<usize> {
                    sources.insert(key(from, to));
                    while !keep[to] && adjacency[to].len() == 2 {
                        let next = *adjacency[to].iter().find(|&&v| v != from)?;
                        (from, to) = (to, next);
                        if to == i {
                            return None;
                        }
                        sources.insert(key(from, to));
                    }
                    keep[to].then_some(to)
                };
            let mut sources = BTreeSet::new();
            let endpoints = (
                walk(i, ends[0], &mut sources),
                walk(i, ends[1], &mut sources),
            );
            processed.extend(sources.iter().flatten().filter(|&&v| !keep[v]).copied());
            if let (Some(a), Some(b)) = endpoints
                && a != b
            {
                if sources.iter().all(|e| !old.contains(e)) {
                    self.edges.push([a, b]);
                }
                paths.entry(key(a, b)).or_insert(sources);
            }
        }
        let edge_data: Vec<Vec<_>> = self
            .attrs
            .edge_attrs
            .iter()
            .map(|attr| {
                paths
                    .iter()
                    .filter_map(|(&edge, source)| {
                        let mut values = source.iter().filter_map(|e| attr.values.get(e)).copied();
                        let first = values.next()?;
                        let value = if let AttrElem::Bool(on) = first {
                            AttrElem::Bool(on || values.any(|x| x == AttrElem::Bool(true)))
                        } else {
                            first
                        };
                        Some((edge, value))
                    })
                    .collect()
            })
            .collect();
        self.retain_edges(|_, [a, b]| keep[a] && keep[b]);
        for (attr, values) in self.attrs.edge_attrs.iter_mut().zip(edge_data) {
            attr.values.extend(values);
        }
        self.rebuild(&FxHashSet::default());
        self.remove_unused(keep);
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

    pub(super) fn bisect(&mut self, op: &Value, ids: &BTreeSet<usize>) -> Result<()> {
        self.bisect_tagged(op, ids, None)
    }

    pub(super) fn bisect_tagged(
        &mut self, op: &Value, ids: &BTreeSet<usize>,
        mut tags: Option<&mut super::stock::BisectTags>,
    ) -> Result<()> {
        let origin = vector(op, "plane_co", Vec3::ZERO)?;
        let normal = vector(op, "plane_no", Vec3::Z)?
            .try_normalize()
            .context("bisect normal is zero")?;
        let eps = number(op, "threshold", 0.0001);
        ensure!(eps.is_finite() && eps >= 0., "invalid bisect threshold");
        let inner = flag(op, "clear_inner", false);
        let outer = flag(op, "clear_outer", false);
        let remove = |d: f32| (inner && d < 0.) || (outer && d > 0.);
        let d: Vec<f32> = self
            .positions
            .iter()
            .map(|&p| {
                let v = normal.dot(p - origin);
                if v.abs() <= eps { 0. } else { v }
            })
            .collect();
        if flag(op, "use_snap_center", false) && normal.abs().max_element() == 1. {
            for &i in ids {
                if d[i] == 0. {
                    let p = &mut self.positions[i];
                    *p -= normal * normal.dot(*p - origin);
                }
            }
        }
        let orig_edges = std::mem::take(&mut self.edges);
        let mut cuts = FxHashMap::default();
        let mut cut_edges = BTreeSet::new();
        let mut output_edges = FxHashSet::default();
        for (i, [a, b]) in orig_edges.into_iter().enumerate() {
            let selected = tags.as_ref().map_or_else(
                || ids.contains(&a) && ids.contains(&b),
                |tags| tags.edges.contains(&i),
            );
            if selected && d[a] * d[b] < 0. {
                ensure!(self.positions.len() < LIMIT, "bisect exceeds mesh budget");
                let t = d[a] / (d[a] - d[b]);
                let v = self.add_lerp(a, b, t, self.positions[a].lerp(self.positions[b], t));
                self.attrs.propagate_edge_split(key(a, b), &[a, v, b]);
                cuts.insert(key(a, b), v);
                if !remove(d[a]) {
                    self.edges.push([a, v]);
                    if tags.is_some() { output_edges.insert(key(a, v)); }
                }
                if !remove(d[b]) {
                    self.edges.push([v, b]);
                    if tags.is_some() { output_edges.insert(key(v, b)); }
                }
            } else if !selected || (!remove(d[a]) && !remove(d[b])) {
                self.edges.push([a, b]);
                if selected && tags.is_some() { output_edges.insert(key(a, b)); }
            }
        }
        let old_faces = std::mem::take(&mut self.faces);
        let face_attrs: Vec<_> = old_faces
            .iter()
            .enumerate()
            .map(|(i, f)| {
                (
                    self.attrs.capture_face(i),
                    self.attrs.capture_face_corners(i, f.corners.len()),
                )
            })
            .collect();
        self.attrs.clear_faces();
        for (i, (face, (fa, ca))) in old_faces.into_iter().zip(face_attrs).enumerate() {
            let selected = tags.as_ref().map_or_else(
                || face.corners.iter().all(|c| ids.contains(&c.vertex)),
                |tags| tags.faces.contains(&i),
            );
            let positive = face.corners.iter().any(|c| d[c.vertex] > 0.);
            let negative = face.corners.iter().any(|c| d[c.vertex] < 0.);
            let mut poly = Vec::with_capacity(face.corners.len() + 2);
            let mut data = Vec::with_capacity(face.corners.len() + 2);
            for (j, (a, b)) in face.pairs().enumerate() {
                poly.push((a, d[a.vertex]));
                data.push(ca[j].clone());
                if let Some(&v) = cuts.get(&key(a.vertex, b.vertex)) {
                    let t = d[a.vertex] / (d[a.vertex] - d[b.vertex]);
                    poly.push((
                        Corner {
                            vertex: v,
                            uv: a.uv.lerp(b.uv, t),
                        },
                        0.,
                    ));
                    data.push(self.attrs.lerp_corner(&ca[j], &ca[(j + 1) % ca.len()], t));
                }
            }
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
            if !selected || !(positive && negative) {
                if !selected || !((positive && outer) || (negative && inner)) {
                    add(poly.into_iter().map(|(c, _)| c).collect(), data)?;
                }
                continue;
            }
            let crossings: Vec<_> = poly
                .iter()
                .enumerate()
                .filter_map(|(j, &(c, x))| {
                    let prev = poly[(j + poly.len() - 1) % poly.len()].1;
                    let next = poly[(j + 1) % poly.len()].1;
                    (x == 0. && prev * next < 0.).then_some(c.vertex)
                })
                .collect();
            ensure!(
                crossings.len() == 2,
                "bisect requires two distinct crossings per cut face"
            );
            cut_edges.insert(key(crossings[0], crossings[1]));
            for (sign, clear) in [(-1., inner), (1., outer)] {
                if clear {
                    continue;
                }
                let (c, rows): (Vec<_>, Vec<_>) = poly
                    .iter()
                    .zip(&data)
                    .filter(|((_, x), _)| *x * sign >= 0.)
                    .map(|(&(c, _), row)| (c, row.clone()))
                    .unzip();
                add(c, rows)?;
            }
        }
        if flag(op, "use_fill", false) {
            ensure!(
                inner != outer,
                "bisect fill requires clearing exactly one side"
            );
            let rings = edge_paths(&cut_edges)?;
            for (mut ring, closed) in rings {
                if !closed {
                    continue;
                }
                let face = Face::new(ring.iter().copied());
                let target = if inner { -normal } else { normal };
                if face.area(&self.positions).dot(target) < 0. {
                    ring.reverse();
                }
                self.push_blank_face(Face::new(ring));
            }
        }
        let mut keep: Vec<_> = d
            .iter()
            .enumerate()
            .map(|(i, &x)| !ids.contains(&i) || !remove(x))
            .collect();
        keep.resize(self.positions.len(), true);
        self.rebuild(&FxHashSet::default());
        if let Some(tags) = tags {
            for (i, &[a, b]) in self.edges.iter().enumerate() {
                let edge = key(a, b);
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
            for i in ids.iter().copied().chain(d.len()..size) {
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

    pub(super) fn connect_loops(&mut self, op: &Value, ids: &BTreeSet<usize>) -> Result<()> {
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
        match op["op"].as_str().unwrap_or("") {
            "bridge_loops" => {
                ensure!(paths.len() == 2, "bridge requires two edge paths");
                let (mut b, b_closed) = paths.pop().unwrap();
                let (mut a, a_closed) = paths.pop().unwrap();
                ensure!(
                    a_closed == b_closed && a.len() == b.len(),
                    "bridge requires edge paths of equal length and closure"
                );
                let fixed_a = orient(&mut a, a_closed, true);
                let fixed_b = orient(&mut b, b_closed, false);
                if a_closed && !fixed_a && !fixed_b {
                    let center = |row: &[usize]| {
                        row.iter().map(|&i| self.positions[i]).sum::<Vec3>() / row.len() as f32
                    };
                    if Face::new(a.iter().copied())
                        .area(&self.positions)
                        .dot(center(&b) - center(&a))
                        < 0.
                    {
                        a[1..].reverse();
                    }
                }
                if a_closed {
                    let p = self.positions[a[0]];
                    let nearest = b
                        .iter()
                        .enumerate()
                        .min_by(|&(_, i), &(_, j)| {
                            p.distance_squared(self.positions[*i])
                                .total_cmp(&p.distance_squared(self.positions[*j]))
                        })
                        .map_or(0, |(i, _)| i);
                    let twist = op
                        .get("twist_offset")
                        .map(integer)
                        .transpose()?
                        .unwrap_or(0);
                    let shift =
                        (nearest as i64 + twist.rem_euclid(b.len() as i64)) as usize % b.len();
                    b.rotate_left(shift);
                }
                if !fixed_b {
                    let cost = |row: &[usize]| {
                        a.iter()
                            .zip(row)
                            .map(|(&i, &j)| {
                                self.positions[i].distance_squared(self.positions[j]) as f64
                            })
                            .sum::<f64>()
                    };
                    let orig = cost(&b);
                    if a_closed {
                        b[1..].reverse();
                    } else {
                        b.reverse();
                    }
                    if cost(&b) > orig {
                        if a_closed {
                            b[1..].reverse();
                        } else {
                            b.reverse();
                        }
                    }
                }
                if flag(op, "use_merge", false) {
                    let t = number(op, "merge_factor", 0.5);
                    ensure!((0. ..=1.).contains(&t), "invalid bridge merge factor");
                    let mut map: Vec<_> = (0..self.positions.len()).collect();
                    for (&i, &j) in a.iter().zip(&b) {
                        self.positions[i] = self.positions[i].lerp(self.positions[j], t);
                        self.attrs.blend_vert_into(i, &[(i, 1. - t), (j, t)]);
                        map[j] = i;
                    }
                    self.weld_preserving_targets(&map);
                    return Ok(());
                }
                let n = a.len() - usize::from(!a_closed);
                ensure!(self.faces.len() + n <= LIMIT, "bridge exceeds mesh budget");
                for i in 0..n {
                    let j = (i + 1) % a.len();
                    let panel = [(a[i], a[j]), (a[j], a[i]), (b[j], b[i]), (b[i], b[j])];
                    let mut f = Face::new(panel.map(|(v, _)| v));
                    let source = |v, w| {
                        uses.get(&key(v, w))
                            .and_then(|row| row.first())
                            .map(|&(id, k)| {
                                let face = &self.faces[id];
                                (
                                    id,
                                    if face.corners[k].vertex == v {
                                        k
                                    } else {
                                        (k + 1) % face.corners.len()
                                    },
                                )
                            })
                    };
                    let mut rows = Vec::with_capacity(4);
                    let mut face_data = None;
                    for (k, (v, w)) in panel.into_iter().enumerate() {
                        if let Some((id, c)) = source(v, w) {
                            f.corners[k].uv = self.faces[id].corners[c].uv;
                            if face_data.is_none() {
                                f.material = self.faces[id].material;
                                f.smooth = self.faces[id].smooth;
                                face_data = Some(self.attrs.capture_face(id));
                            }
                            rows.push(
                                self.attrs
                                    .corner_attrs
                                    .iter()
                                    .map(|attr| attr.values[id][c])
                                    .collect(),
                            );
                        } else {
                            rows.push(self.attrs.default_corner());
                        }
                    }
                    let face_data = face_data.unwrap_or_else(|| self.attrs.default_face());
                    self.attrs.push_face(&face_data, &rows);
                    self.faces.push(f);
                }
            }
            "fill" | "grid_fill" => {
                let edge_face_add = flag(op, "edge_face_add", false);
                let opposite_wire = op["op"] == "grid_fill" || edge_face_add;
                let directed: BTreeMap<_, _> = ids
                    .iter()
                    .map(|&i| {
                        let [a, b] = self.edges[i];
                        (key(a, b), (i, [a, b]))
                    })
                    .collect();
                for (path, closed) in &mut paths {
                    ensure!(*closed || edge_face_add, "fill requires a closed boundary");
                    ensure!(path.len() >= 3, "fill requires at least three vertices");
                    if !orient(path, *closed, true) {
                        // Without an adjacent face, the authored edge directions supply winding.
                        let n = path.len() - usize::from(!*closed);
                        if let Some((at, (_, seed))) = (0..n)
                            .filter_map(|j| {
                                let [a, b] = [path[j], path[(j + 1) % path.len()]];
                                directed.get(&key(a, b)).map(|&edge| (j, edge))
                            })
                            .min_by_key(|&(_, (i, _))| i)
                        {
                            let forward = path[at] == seed[0];
                            if *closed && opposite_wire {
                                path.rotate_left((at + usize::from(!forward)) % n);
                            }
                            if forward == opposite_wire {
                                if *closed {
                                    path[1..].reverse();
                                } else {
                                    path.reverse();
                                }
                            }
                        }
                    }
                }
                if op["op"] == "grid_fill" {
                    ensure!(
                        paths.len() == 1 && paths[0].0.len().is_multiple_of(2),
                        "grid fill requires one even closed loop"
                    );
                    let mut ring = paths.pop().unwrap().0;
                    let half = ring.len() / 2;
                    let span = op
                        .get("span")
                        .map(integer)
                        .transpose()?
                        .unwrap_or_else(|| (half as f32 / 2.).round() as i64);
                    let nx = usize::try_from(span)
                        .ok()
                        .filter(|&x| x > 0 && x < half)
                        .context("invalid grid span")?;
                    let ny = half - nx;
                    ensure!(
                        nx.saturating_mul(ny) + self.faces.len() <= LIMIT
                            && nx.saturating_mul(ny) + self.positions.len() <= LIMIT,
                        "grid fill exceeds mesh budget"
                    );
                    let off = op
                        .get("offset")
                        .map(integer)
                        .transpose()?
                        .unwrap_or(0)
                        .rem_euclid(ring.len() as i64);
                    ring.rotate_left(off as usize);
                    let corners = [ring[0], ring[nx], ring[nx + ny], ring[2 * nx + ny]];
                    let mut previous = ring[..=nx].to_vec();
                    for y in 1..=ny {
                        let mut row = Vec::with_capacity(nx + 1);
                        let left = ring[(ring.len() - y) % ring.len()];
                        let right = ring[nx + y];
                        row.push(left);
                        for x in 1..nx {
                            let top = ring[nx + ny + nx - x];
                            let vertex = if y == ny {
                                top
                            } else {
                                let u = x as f32 / nx as f32;
                                let v = y as f32 / ny as f32;
                                let p = |i| self.positions[i];
                                let vertical = p(left).lerp(p(right), u);
                                let horizontal = p(ring[x]).lerp(p(top), v);
                                let bilinear = p(corners[0])
                                    .lerp(p(corners[1]), u)
                                    .lerp(p(corners[3]).lerp(p(corners[2]), u), v);
                                let sources =
                                    [(left, 1. - u), (right, u), (ring[x], 1. - v), (top, v)];
                                self.add_bary(&sources, vertical + horizontal - bilinear)
                            };
                            row.push(vertex);
                        }
                        row.push(right);
                        for x in 0..nx {
                            self.push_blank_face(Face::new([
                                previous[x],
                                previous[x + 1],
                                row[x + 1],
                                row[x],
                            ]));
                        }
                        previous = row;
                    }
                } else {
                    let mut tris = Vec::new();
                    for (row, _) in paths {
                        if edge_face_add {
                            self.push_blank_face(Face::new(row));
                        } else {
                            crate::triangulate::triangles(
                                row.len(),
                                |i| self.positions[row[i]].to_array(),
                                &mut tris,
                            )?;
                            for t in &tris {
                                self.push_blank_face(Face::new(t.map(|i| row[i])));
                            }
                            tris.clear();
                        }
                    }
                }
            }
            _ => unreachable!(),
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

    pub(super) fn edge_ring(&self, queue: Vec<Edge>) -> BTreeSet<Edge> {
        self.directed_edge_ring(queue).into_keys().collect()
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
            "spin" => self.spin(op, &sel.ids,None)?,
            "symmetrize" => self.symmetrize(op, &sel.ids)?,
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

    pub fn screw_edit_profile(&mut self,s:&EditSelection,steps:usize,turns:usize,axis:Vec3,center:Vec3,world:glam::Mat4)->Result<bool> {
        let ids:BTreeSet<_>=s.domain_ids(0).collect();
        if ids.len()<2{return Ok(false);}
        ensure!(axis.length_squared()>0.,"'axis={axis}': Invalid/unset axis");
        let edge_ids:BTreeSet<_>=s.domain_ids(1).collect();
        let mut degree=vec![0u8;self.positions.len()];
        let uses=self.uses();
        for (i,&[a,b]) in self.edges.iter().enumerate() {
            if edge_ids.contains(&i) {
                ensure!(!uses.contains_key(&key(a,b)),"'axis={axis}' screw currently requires a wire profile");
                degree[a]=degree[a].saturating_add(1);degree[b]=degree[b].saturating_add(1);
            } else {
                ensure!(!ids.contains(&a)||!ids.contains(&b),"'axis={axis}' screw needs the entire connected profile selected");
            }
        }
        let ends=ids.iter().copied().filter(|&i|degree[i]==1).collect::<Vec<_>>();
        let [a,b]=ends.as_slice() else {anyhow::bail!("select a string of connected vertices for 'axis={axis}'");};
        ensure!(ids.iter().all(|&i|(1..=2).contains(&degree[i])) && edge_ids.len()+1==ids.len(),
            "select one connected wire profile for 'axis={axis}'");
        let mut d=world.transform_vector3(self.positions[*a]-self.positions[*b])/(steps as f32);
        if world.z_axis.truncate().dot(d)>0. {d=-d;}
        let total=steps.checked_mul(turns).context("screw step count overflow")?;
        if total==0{return Ok(false);}
        let opts=serde_json::json!({"steps":total,"angle":std::f32::consts::TAU*turns as f32,
            "axis":axis.to_array(),"center":center.to_array(),"use_auto_merge":false});
        self.spin(&opts,&ids,Some((world,d)))?;
        let mut out=EditSelection::from_mesh(self);
        for row in &mut out.flags {row.fill(0);}
        for i in self.positions.len()-ids.len()..self.positions.len() {out.flags[0][i]=1;}
        out.reconcile(self,1);
        out.attach(self);
        Ok(true)
    }

    fn spin(&mut self, op: &Value, ids: &BTreeSet<usize>, screw:Option<(glam::Mat4,Vec3)>) -> Result<()> {
        let steps = count(op, "steps", 12, 10_000)?;
        let theta = number(op, "angle", std::f32::consts::FRAC_PI_2);
        let center = vector(op, "center", Vec3::ZERO)?;
        let axis = vector(op, "axis", Vec3::Z)?
            .try_normalize()
            .context("spin axis is zero")?;
        let duplicate = flag(op, "use_duplicate", false);
        let mut sources = self
            .edges
            .iter()
            .copied()
            .filter(|e| e.iter().all(|v| ids.contains(v)))
            .collect::<Vec<_>>();
        let connected: BTreeSet<_> = sources.iter().flatten().copied().collect();
        let faces: Vec<_> = self
            .faces
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                f.corners
                    .iter()
                    .all(|c| ids.contains(&c.vertex))
                    .then_some(i)
            })
            .collect();
        if !duplicate && !faces.is_empty() {
            let selected: BTreeSet<_> = faces.iter().copied().collect();
            let uses = self.uses();
            sources.retain(|&[a, b]| {
                uses.get(&key(a, b)).map_or(true, |row| {
                    row.iter().filter(|&&(i, _)| selected.contains(&i)).count() <= 1
                })
            });
        }
        ensure!(
            self.positions.len() + steps * ids.len() <= LIMIT
                && self.faces.len() + steps * (faces.len() + sources.len()) <= LIMIT,
            "spin exceeds mesh budget"
        );
        let merge_end = !duplicate
            && flag(op, "use_auto_merge", true)
            && (theta.abs() - std::f32::consts::TAU).abs() < 1e-5;
        let mut previous: BTreeMap<_, _> = ids.iter().map(|&v| (v, v)).collect();
        let back=screw.map(|(world,_)|world.inverse());
        ensure!(back.is_none_or(|m|m.is_finite()),"screw object transform is singular");
        for step in 1..=steps {
            let rotation = glam::Quat::from_axis_angle(axis, theta * step as f32 / steps as f32);
            let current: BTreeMap<_, _> = ids
                .iter()
                .map(|&v| {
                    (
                        v,
                        if merge_end && step == steps {
                            v
                        } else {
                            let p=self.positions[v];
                            let q=if let Some((world,d))=screw {
                                back.unwrap().transform_point3(center+rotation*(world.transform_point3(p)-center+d*step as f32))
                            } else {center + rotation * (p - center)};
                            self.add_copy(v,q)
                        },
                    )
                })
                .collect();
            let generated = current
                .iter()
                .filter_map(|(&v, &i)| (v != i).then_some(i))
                .collect();
            self.attrs.transform_linear(&generated, rotation, Vec3::ONE);
            for &[a, b] in &sources {
                let e = [current[&a], current[&b]];
                self.edges.push(e);
                if !duplicate {
                    self.push_blank_face(Face::new([previous[&a], previous[&b], e[1], e[0]]));
                }
            }
            if duplicate || (!merge_end && step == steps) {
                for &i in &faces {
                    let mut f = self.faces[i].clone();
                    let data = self.attrs.capture_face(i);
                    let rows = self.attrs.capture_face_corners(i, f.corners.len());
                    for c in &mut f.corners {
                        c.vertex = current[&c.vertex];
                    }
                    self.attrs.push_face(&data, &rows);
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
            previous = current;
        }
        self.rebuild(&FxHashSet::default());
        Ok(())
    }

    fn symmetrize(&mut self, op: &Value, ids: &BTreeSet<usize>) -> Result<()> {
        ensure!(
            ids.len() == self.positions.len(),
            "symmetrize currently requires the whole mesh selected"
        );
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
        self.bisect(&serde_json::json!({"plane_no":normal.to_array(),"threshold":threshold,"clear_outer":true}),ids)?;
        let mut mirrors = Vec::with_capacity(self.positions.len());
        let mut mirrored = BTreeSet::new();
        ensure!(
            self.positions.len() * 2 <= LIMIT && self.faces.len() * 2 <= LIMIT,
            "symmetrize exceeds mesh budget"
        );
        for v in 0..self.positions.len() {
            let mut p = self.positions[v];
            if p[axis].abs() <= threshold {
                self.positions[v][axis] = 0.;
                mirrors.push(v);
            } else {
                p[axis] = -p[axis];
                let i = self.add_copy(v, p);
                mirrors.push(i);
                mirrored.insert(i);
            }
        }
        let mut scale = Vec3::ONE;
        scale[axis] = -1.;
        self.attrs
            .transform_linear(&mirrored, glam::Quat::IDENTITY, scale);
        for i in 0..self.edges.len() {
            let [a, b] = self.edges[i];
            let row = [mirrors[a], mirrors[b]];
            if row != [a, b] {
                for attr in &mut self.attrs.edge_attrs {
                    if let Some(&v) = attr.values.get(&key(a, b)) {
                        attr.values.insert(key(row[0], row[1]), v);
                    }
                }
                self.edges.push(row);
            }
        }
        let start = self.faces.len();
        for i in 0..start {
            if !self.faces[i]
                .corners
                .iter()
                .any(|c| mirrored.contains(&mirrors[c.vertex]))
            {
                continue;
            }
            let mut f = self.faces[i].clone();
            let data = self.attrs.capture_face(i);
            let mut rows = self.attrs.capture_face_corners(i, f.corners.len());
            for c in &mut f.corners {
                c.vertex = mirrors[c.vertex];
            }
            f.corners[1..].reverse();
            rows[1..].reverse();
            self.attrs.push_face(&data, &rows);
            self.faces.push(f);
        }
        self.rebuild(&FxHashSet::default());
        Ok(())
    }

    /// Extract a face/edge/vertex subset, retaining the chosen faces' boundaries.
    pub fn extract_geometry(&self, verts: &[usize], edges: &[usize], faces: &[usize]) -> Mesh {
        let faces: BTreeSet<_> = faces.iter().copied().collect();
        let boundary = self.face_edges_for(&faces);
        let wanted_edges: FxHashSet<_> = edges.iter().copied().collect();
        let edges: Vec<_> = self.edges.iter().enumerate().filter_map(|(i, &[a,b])| {
            (wanted_edges.contains(&i) || boundary.contains(&key(a,b))).then_some([a,b])
        }).collect();
        let verts: BTreeSet<_> = verts.iter().copied().chain(edges.iter().flatten().copied())
            .chain(faces.iter().flat_map(|&i| self.faces[i].corners.iter().map(|c| c.vertex))).collect();
        let indices: FxHashMap<_, _> = verts.iter().enumerate().map(|(i, &old)| (old,i)).collect();
        let positions = verts.iter().map(|&i| self.positions[i]).collect();
        let faces_out = faces.iter().map(|&i| {
            let mut face = self.faces[i].clone();
            for c in &mut face.corners { c.vertex = indices[&c.vertex]; }
            face
        }).collect();
        let rows = |a: &attrs::DomainAttr, members: &BTreeSet<usize>| attrs::DomainAttr {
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
            point_attrs: self.attrs.point_attrs.iter().map(|a| rows(a, &verts)).collect(),
            face_attrs: self.attrs.face_attrs.iter().map(|a| rows(a, &faces)).collect(),
            corner_attrs: self.attrs.corner_attrs.iter().map(|a| attrs::CornerDomainAttr {
                name: a.name.clone(), data_type: a.data_type, default: a.default,
                values: faces.iter().filter_map(|&i| a.values.get(i).cloned()).collect(),
            }).collect(),
            edge_attrs: self.attrs.edge_attrs.iter().map(|a| attrs::EdgeDomainAttr {
                name: a.name.clone(), data_type: a.data_type, default: a.default,
                values: edges.iter().filter_map(|&[p,q]| {
                    a.values.get(&key(p,q)).map(|&v| (key(indices[&p],indices[&q]),v))
                }).collect(),
            }).collect(),
        };
        Mesh { positions, edges: edges.into_iter().map(|[a,b]| [indices[&a],indices[&b]]).collect(), faces: faces_out, attrs }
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

    pub(super) fn contextual_create(&mut self, verts: &BTreeSet<usize>) -> Result<()> {
        if verts.len() < 2 {
            return Ok(());
        }
        if verts.len() == 2 {
            let mut iter = verts.iter().copied();
            let [a, b] = [iter.next().unwrap(), iter.next().unwrap()];
            self.edges.push([a, b]);
            self.rebuild(&FxHashSet::default());
            return Ok(());
        }
        // Order isolated coplanar points radially in their own plane.
        let center = verts.iter().map(|&i| self.positions[i]).sum::<Vec3>() / verts.len() as f32;
        let first = *verts.first().unwrap();
        let x = (self.positions[first] - center)
            .try_normalize()
            .context("coincident fill vertices")?;
        let n = verts
            .iter()
            .map(|&i| x.cross(self.positions[i] - center))
            .max_by(|a, b| a.length_squared().total_cmp(&b.length_squared()))
            .and_then(Vec3::try_normalize)
            .context("collinear fill vertices")?;
        let y = n.cross(x);
        let mut row: Vec<_> = verts.iter().copied().collect();
        let angle = |i: usize| {
            let p = self.positions[i] - center;
            y.dot(p).atan2(x.dot(p))
        };
        row.sort_by(|&a, &b| angle(a).total_cmp(&angle(b)));
        self.push_blank_face(Face::new(row));
        self.rebuild(&FxHashSet::default());
        Ok(())
    }

    fn push_blank_face(&mut self, face: Face) {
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

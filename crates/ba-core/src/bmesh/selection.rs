use super::*;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditSelection {
    pub flags: [Vec<i32>; 3],
    pub hidden: [Vec<i32>; 3],
    /// Pairs of (domain, index) in oldest-first order.
    pub history: Vec<[usize; 2]>,
    pub active_face: Option<usize>,
}

type ElementSignature = (usize, usize, Vec<[u32; 3]>);

pub struct EditHistory {
    elements: Vec<ElementSignature>,
    active_face: Option<ElementSignature>,
}

pub(super) fn signature(mesh: &Mesh, domain: usize, index: usize) -> Option<Vec<[u32; 3]>> {
    let vertices: Vec<_> = match domain {
        0 => vec![index],
        1 => mesh.edges.get(index)?.to_vec(),
        _ => mesh.faces.get(index)?.corners.iter().map(|c| c.vertex).collect(),
    };
    let mut coords = vertices.into_iter().map(|j| {
        mesh.positions.get(j).map(|p| p.to_array().map(f32::to_bits))
    }).collect::<Option<Vec<_>>>()?;
    coords.sort_unstable();
    Some(coords)
}

impl EditSelection {
    pub fn domain_ids(&self, domain: usize) -> impl Iterator<Item = usize> + '_ {
        self.flags[domain]
            .iter()
            .zip(&self.hidden[domain])
            .enumerate()
            .filter_map(|(i, (&s, &h))| (s != 0 && h == 0).then_some(i))
    }

    pub fn reconcile(&mut self, mesh: &Mesh, mode: u8) {
        let [verts, edges, faces] = &mut self.flags;
        let [hv, he, hf] = &self.hidden;
        if mode == 4 {
            verts.fill(0);
            edges.fill(0);
            let mut boundary = FxHashSet::default();
            for (i, flag) in faces.iter_mut().enumerate() {
                if hf[i] != 0 { *flag = 0; }
                if *flag == 0 { continue; }
                for (a,b) in mesh.faces[i].pairs() {
                    if hv[a.vertex] == 0 { verts[a.vertex] = 1; }
                    boundary.insert(key(a.vertex,b.vertex));
                }
            }
            if !boundary.is_empty() {
                for (i, &[a,b]) in mesh.edges.iter().enumerate() {
                    edges[i] = i32::from(he[i] == 0 && boundary.contains(&key(a,b)));
                }
            }
            self.validate_history();
            return;
        }
        let edge_index: FxHashMap<_, _> = mesh
            .edges
            .iter()
            .enumerate()
            .map(|(i, &[a, b])| (key(a, b), i))
            .collect();
        if mode & 1 == 0 {
            verts.fill(0);
        }
        if mode & 2 == 0 {
            edges.fill(0);
        }
        if mode & 4 == 0 {
            faces.fill(0);
        }
        for (i, flag) in faces.iter_mut().enumerate() {
            if hf[i] != 0 {
                *flag = 0;
            }
            if *flag == 0 {
                continue;
            }
            for (a, b) in mesh.faces[i].pairs() {
                if let Some(&j) = edge_index.get(&key(a.vertex, b.vertex)) {
                    edges[j] = 1;
                }
                verts[a.vertex] = 1;
            }
        }
        for (i, &[a, b]) in mesh.edges.iter().enumerate() {
            if he[i] != 0 {
                edges[i] = 0;
                continue;
            }
            if mode & 1 != 0 && verts[a] != 0 && verts[b] != 0 && hv[a] == 0 && hv[b] == 0 {
                edges[i] = 1;
            }
            if edges[i] != 0 {
                verts[a] = 1;
                verts[b] = 1;
            }
        }
        for (flag, &hide) in verts.iter_mut().zip(hv) {
            if hide != 0 {
                *flag = 0;
            }
        }
        if mode & 3 != 0 {
            for (i, f) in mesh.faces.iter().enumerate() {
                if hf[i] == 0
                    && f.pairs().all(|(a, b)| {
                        edge_index
                            .get(&key(a.vertex, b.vertex))
                            .is_some_and(|&j| edges[j] != 0)
                    })
                {
                    faces[i] = 1;
                }
            }
        }
        self.validate_history();
    }

    /// Reconcile vertex mode on a rebuilt cage with every face edge present.
    pub fn reconcile_rebuilt_vertices(&mut self, mesh: &Mesh) {
        if self.hidden[1].iter().any(|&hide| hide != 0) {
            self.reconcile(mesh, 1);
            return;
        }
        let [verts, edges, faces] = &mut self.flags;
        for (flag, &hide) in verts.iter_mut().zip(&self.hidden[0]) {
            if hide != 0 { *flag = 0; }
        }
        for (flag, &[a, b]) in edges.iter_mut().zip(&mesh.edges) {
            *flag = i32::from(verts[a] != 0 && verts[b] != 0);
            if *flag != 0 { verts[a] = 1; verts[b] = 1; }
        }
        for ((flag, face), &hide) in faces.iter_mut().zip(&mesh.faces).zip(&self.hidden[2]) {
            *flag = i32::from(hide == 0 && face.corners.iter().all(|c| verts[c.vertex] != 0));
        }
        self.validate_history();
    }

    pub fn validate_history(&mut self) {
        let flags = &self.flags;
        let mut seen = BTreeSet::new();
        self.history.retain(|&[d, i]| {
            d < 3 && flags[d].get(i).is_some_and(|&x| x != 0) && seen.insert([d, i])
        });
        self.active_face = self.active_face.filter(|&i| i < flags[2].len());
    }

    pub fn select_element(
        &mut self,
        mesh: &Mesh,
        domain: usize,
        index: usize,
        on: bool,
    ) -> Result<()> {
        let flag = self.flags[domain]
            .get_mut(index)
            .context("selection index out of range")?;
        *flag = i32::from(on);
        self.history.retain(|&x| x != [domain, index]);
        if on && self.hidden[domain][index] == 0 {
            self.history.push([domain, index]);
            if domain == 2 {
                self.active_face = Some(index);
            }
        }
        match domain {
            0 if !on => {
                for (i, e) in mesh.edges.iter().enumerate() {
                    if e.contains(&index) {
                        self.flags[1][i] = 0;
                    }
                }
                for (i, f) in mesh.faces.iter().enumerate() {
                    if f.corners.iter().any(|c| c.vertex == index) {
                        self.flags[2][i] = 0;
                    }
                }
            }
            1 if !on => {
                let [a, b] = mesh.edges[index];
                for (i, f) in mesh.faces.iter().enumerate() {
                    if f.pairs().any(|(p, q)| key(p.vertex, q.vertex) == key(a, b)) {
                        self.flags[2][i] = 0;
                    }
                }
                let vertices: BTreeSet<_> = mesh
                    .edges
                    .iter()
                    .zip(&self.flags[1])
                    .filter(|(_, x)| **x != 0)
                    .flat_map(|(e, _)| e)
                    .copied()
                    .collect();
                for v in [a, b] {
                    self.flags[0][v] = i32::from(vertices.contains(&v));
                }
            }
            2 if !on => {
                let edges: BTreeSet<_> = mesh
                    .faces
                    .iter()
                    .zip(&self.flags[2])
                    .filter(|(_, x)| **x != 0)
                    .flat_map(|(f, _)| f.pairs().map(|(a, b)| key(a.vertex, b.vertex)))
                    .collect();
                let verts: BTreeSet<_> = edges.iter().flatten().copied().collect();
                for (a, b) in mesh.faces[index].pairs() {
                    self.flags[0][a.vertex] = i32::from(verts.contains(&a.vertex));
                    for (j, &[x, y]) in mesh.edges.iter().enumerate() {
                        if key(a.vertex, b.vertex) == key(x, y) {
                            self.flags[1][j] = i32::from(edges.contains(&key(x, y)));
                            break;
                        }
                    }
                }
            }
            1 | 2 if on => {
                if domain == 1 {
                    for &v in &mesh.edges[index] {
                        self.flags[0][v] = 1;
                    }
                } else {
                    let edges = mesh.face_edges_for(&[index].into_iter().collect());
                    for (j, &[a, b]) in mesh.edges.iter().enumerate() {
                        if edges.contains(&key(a, b)) {
                            self.flags[1][j] = 1;
                            self.flags[0][a] = 1;
                            self.flags[0][b] = 1;
                        }
                    }
                }
            }
            _ => {}
        }
        self.validate_history();
        Ok(())
    }

    pub fn step_history(&mut self, mesh: &Mesh, next: bool, mode: u8) -> bool {
        let Some(&[domain, tip]) = self.history.last() else {
            return false;
        };
        if !next {
            self.flags[domain][tip] = 0;
            self.history.pop();
            match (mode & 1 != 0, domain) {
                (true, 1) => {
                    for &vertex in &mesh.edges[tip] {
                        self.flags[0][vertex] = 0;
                    }
                }
                (true, 2) => {
                    for corner in &mesh.faces[tip].corners {
                        self.flags[0][corner.vertex] = 0;
                    }
                }
                (false, 2) if mode & 2 != 0 => {
                    let boundary = mesh.face_edges_for(&[tip].into_iter().collect());
                    for (i, &[a, b]) in mesh.edges.iter().enumerate() {
                        if boundary.contains(&key(a, b)) {
                            self.flags[1][i] = 0;
                        }
                    }
                }
                (false, _) => {
                    if self.select_element(mesh, domain, tip, false).is_err() {
                        return false;
                    }
                }
                _ => {}
            }
            if domain == 2 {
                self.active_face = Some(
                    self.history
                        .iter()
                        .rev()
                        .find_map(|&[d, i]| (d == 2).then_some(i))
                        .unwrap_or(tip),
                );
            }
            self.flush_history_mode(mesh, mode);
            return true;
        }
        if self.history.len() < 2 {
            return false;
        }
        let [prev_domain, prev] = self.history[self.history.len() - 2];
        if domain != prev_domain {
            return false;
        }
        let center = |d: usize, i: usize| match d {
            0 => mesh.positions[i],
            1 => {
                let [a, b] = mesh.edges[i];
                (mesh.positions[a] + mesh.positions[b]) * 0.5
            }
            _ => {
                let face = &mesh.faces[i];
                face.corners
                    .iter()
                    .map(|c| mesh.positions[c.vertex])
                    .sum::<Vec3>()
                    / face.corners.len() as f32
            }
        };
        let adjacent = |i: usize| match domain {
            0 => mesh
                .edges
                .iter()
                .any(|e| e.contains(&tip) && e.contains(&i)),
            1 => mesh.edges[i].iter().any(|v| mesh.edges[tip].contains(v)),
            _ => mesh.faces[i].pairs().any(|(a, b)| {
                mesh.faces[tip]
                    .pairs()
                    .any(|(x, y)| key(a.vertex, b.vertex) == key(x.vertex, y.vertex))
            }),
        };
        let base = center(domain, tip);
        let dir = (base - center(domain, prev)).normalize_or_zero();
        let score = |i| (center(domain, i) - base).normalize_or_zero().dot(dir);
        let best = (0..self.flags[domain].len())
            .filter(|&i| self.flags[domain][i] == 0 && self.hidden[domain][i] == 0 && adjacent(i))
            .max_by(|&a, &b| score(a).total_cmp(&score(b)).then_with(|| b.cmp(&a)));
        if let Some(i) = best {
            if self.select_element(mesh, domain, i, true).is_err() {
                return false;
            }
            self.flush_history_mode(mesh, mode);
            return true;
        }
        false
    }

    fn flush_history_mode(&mut self, mesh: &Mesh, mode: u8) {
        let [verts, edges, faces] = &mut self.flags;
        let [hv, he, hf] = &self.hidden;
        if mode & 1 != 0 {
            for (i, &[a, b]) in mesh.edges.iter().enumerate() {
                edges[i] = i32::from(
                    he[i] == 0 && hv[a] == 0 && hv[b] == 0 && verts[a] != 0 && verts[b] != 0,
                );
            }
        } else if mode & 2 != 0 {
            verts.fill(0);
            for (&[a, b], &selected) in mesh.edges.iter().zip(edges.iter()) {
                if selected != 0 {
                    verts[a] = 1;
                    verts[b] = 1;
                }
            }
        }
        if mode & 3 != 0 {
            let selected_edges: BTreeSet<_> = mesh
                .edges
                .iter()
                .zip(edges.iter())
                .filter_map(|(&[a, b], &s)| (s != 0).then_some(key(a, b)))
                .collect();
            for (i, f) in mesh.faces.iter().enumerate() {
                faces[i] = i32::from(
                    hf[i] == 0
                        && f.pairs()
                            .all(|(a, b)| selected_edges.contains(&key(a.vertex, b.vertex))),
                );
            }
        }
        self.validate_history();
    }

    pub fn attach(&self, mesh: &mut Mesh) {
        self.attach_domains(mesh, 7);
    }

    pub fn attach_domains(&self, mesh: &mut Mesh, domains: u8) {
        use attrs::{AttrElem, DomainAttr, EdgeDomainAttr};
        mesh.attrs.point_attrs.retain(|a| a.name != ".select_vert");
        mesh.attrs.edge_attrs.retain(|a| a.name != ".select_edge");
        mesh.attrs.face_attrs.retain(|a| a.name != ".select_poly");
        if domains & 1 != 0 && self.flags[0].iter().any(|&v| v != 0) {
            mesh.attrs.point_attrs.push(DomainAttr {
                name: ".select_vert".into(),
                data_type: 0,
                values: self.flags[0]
                    .iter()
                    .map(|&x| AttrElem::Bool(x != 0))
                    .collect(),
            });
        }
        if domains & 2 != 0 && self.flags[1].iter().any(|&v| v != 0) {
            mesh.attrs.edge_attrs.push(EdgeDomainAttr {
                name: ".select_edge".into(),
                data_type: 0,
                default: AttrElem::Bool(false),
                values: mesh
                    .edges
                    .iter()
                    .zip(&self.flags[1])
                    .filter_map(|(&[a, b], &x)| {
                        (x != 0).then_some((key(a, b), AttrElem::Bool(true)))
                    })
                    .collect(),
            });
        }
        if domains & 4 != 0 && self.flags[2].iter().any(|&v| v != 0) {
            mesh.attrs.face_attrs.push(DomainAttr {
                name: ".select_poly".into(),
                data_type: 0,
                values: self.flags[2]
                    .iter()
                    .map(|&x| AttrElem::Bool(x != 0))
                    .collect(),
            });
        }
    }

    pub fn from_mesh(mesh: &Mesh) -> Self {
        use attrs::AttrElem::Bool;
        let flag = |v: Option<&attrs::AttrElem>| i32::from(v == Some(&Bool(true)));
        let read = |names: [&str; 3]| {
            let p = mesh.attrs.point_attrs.iter().find(|a| a.name == names[0]);
            let e = mesh.attrs.edge_attrs.iter().find(|a| a.name == names[1]);
            let f = mesh.attrs.face_attrs.iter().find(|a| a.name == names[2]);
            [
                p.map_or_else(|| vec![0; mesh.positions.len()], |a| {
                    (0..mesh.positions.len()).map(|i| flag(a.values.get(i))).collect()
                }),
                e.map_or_else(|| vec![0; mesh.edges.len()], |a| {
                    mesh.edges.iter().map(|&[x,y]| flag(a.values.get(&key(x,y)))).collect()
                }),
                f.map_or_else(|| vec![0; mesh.faces.len()], |a| {
                    (0..mesh.faces.len()).map(|i| flag(a.values.get(i))).collect()
                }),
            ]
        };
        Self {
            flags: read([".select_vert", ".select_edge", ".select_poly"]),
            hidden: read([".hide_vert", ".hide_edge", ".hide_poly"]),
            ..Self::default()
        }
    }

    pub fn capture_history(&self, before: &Mesh, preserve_active: bool) -> EditHistory {
        let capture = |d, i| signature(before, d, i).map(|coords| (d, i, coords));
        EditHistory {
            elements: self.history.iter().filter_map(|&[d, i]| capture(d, i)).collect(),
            active_face: preserve_active.then_some(self.active_face).flatten().and_then(|i| capture(2, i)),
        }
    }

    pub fn remap_captured_history(&mut self, after: &Mesh, previous: EditHistory) {
        let remap = |(d, i, sig): ElementSignature| {
            if signature(after, d, i).as_ref() == Some(&sig) {
                return Some(i);
            }
            (0..self.flags[d].len()).find(|&j| signature(after, d, j).as_ref() == Some(&sig))
        };
        self.history = previous.elements.into_iter()
            .filter_map(|row| {
                let d = row.0;
                remap(row).map(|j| [d, j])
            }).collect();
        self.active_face = previous.active_face.and_then(remap);
        self.validate_history();
    }

    pub fn remap_history(&mut self, before: &Mesh, after: &Mesh, previous: &Self) {
        self.remap_captured_history(after, previous.capture_history(before, true));
    }

    pub fn non_manifold(&mut self, mesh: &Mesh, options: &Value) {
        let uses = mesh.uses();
        let extend = flag(options, "extend", true);
        if !extend {
            self.flags.iter_mut().for_each(|f| f.fill(0));
            self.history.clear();
        }
        let mut degree = vec![0; mesh.positions.len()];
        for (i, &[a, b]) in mesh.edges.iter().enumerate() {
            degree[a] += 1;
            degree[b] += 1;
            if self.hidden[1][i] != 0 {
                continue;
            }
            let matched = match uses.get(&key(a, b)).map(Vec::as_slice).unwrap_or_default() {
                [] => flag(options, "use_wire", true),
                [_] => flag(options, "use_boundary", true),
                &[(x, j), (y, k)] => {
                    flag(options, "use_non_contiguous", true)
                        && mesh.faces[x].corners[j].vertex == mesh.faces[y].corners[k].vertex
                }
                _ => flag(options, "use_multi_face", true),
            };
            if matched {
                self.flags[1][i] = 1;
                self.flags[0][a] = 1;
                self.flags[0][b] = 1;
            }
        }
        if flag(options, "use_verts", true) {
            for (i, d) in degree.into_iter().enumerate() {
                if d == 0 && self.hidden[0][i] == 0 {
                    self.flags[0][i] = 1;
                }
            }
        }
    }

    pub fn linked(&mut self, mesh: &Mesh, options: &Value, mode: u8) -> Result<()> {
        let delimit = options["delimit"].as_array();
        let has = |name: &str| delimit.is_some_and(|d| d.iter().any(|v| v == name));
        let seam = |edge, name| {
            mesh.attrs
                .edge_attrs
                .iter()
                .find(|a| a.name == name)
                .is_some_and(|a| a.values.get(&edge) == Some(&attrs::AttrElem::Bool(true)))
        };
        let mut graph = vec![Vec::new(); mesh.positions.len()];
        for (i, &[a, b]) in mesh.edges.iter().enumerate() {
            if self.hidden[1][i] != 0
                || (has("SEAM") && seam(key(a, b), "uv_seam"))
                || (has("SHARP") && seam(key(a, b), "sharp_edge"))
            {
                continue;
            }
            graph[a].push(b);
            graph[b].push(a);
        }
        if mode & 4 != 0 || has("MATERIAL") || has("NORMAL") || has("UV") {
            let mut adjacency = vec![Vec::new(); mesh.faces.len()];
            for (e, used) in mesh.uses() {
                if used.len() != 2
                    || (has("SEAM") && seam(e, "uv_seam"))
                    || (has("SHARP") && seam(e, "sharp_edge"))
                {
                    continue;
                }
                let [(a, ai), (b, bi)] = [used[0], used[1]];
                let (p, q) = (&mesh.faces[a], &mesh.faces[b]);
                if (has("MATERIAL") && p.material != q.material)
                    || (has("NORMAL") && p.corners[ai].vertex == q.corners[bi].vertex)
                    || (has("UV")
                        && e.iter().any(|v| {
                            p.corners.iter().find(|c| c.vertex == *v).unwrap().uv
                                != q.corners.iter().find(|c| c.vertex == *v).unwrap().uv
                        }))
                {
                    continue;
                }
                adjacency[a].push(b);
                adjacency[b].push(a);
            }
            let mut queue: Vec<_> = self.domain_ids(2).collect();
            if mode & 4 == 0 && queue.is_empty() {
                queue.extend(mesh.faces.iter().enumerate().filter_map(|(i, f)| {
                    f.corners
                        .iter()
                        .any(|c| self.flags[0][c.vertex] != 0)
                        .then_some(i)
                }));
            }
            flood(&mut self.flags[2], &self.hidden[2], &adjacency, queue);
            self.reconcile(mesh, mode | 4);
        } else {
            let queue = self.domain_ids(0).collect();
            flood(&mut self.flags[0], &self.hidden[0], &graph, queue);
            self.reconcile(mesh, mode | 1);
        }
        Ok(())
    }

    pub fn loops(&mut self, mesh: &Mesh, ring: bool, seed: Option<usize>) -> Result<()> {
        let ids: Vec<_> = if let Some(i) = seed {
            vec![i]
        } else {
            self.domain_ids(1).collect()
        };
        ensure!(
            ids.iter().all(|&i| i < mesh.edges.len()),
            "edge index out of range"
        );
        let pure: Vec<_> = ids
            .into_iter()
            .map(|i| {
                let [a, b] = mesh.edges[i];
                key(a, b)
            })
            .collect();
        let keys = if ring {
            mesh.edge_ring(pure)
        } else {
            let mut around = vec![Vec::<usize>::new(); mesh.positions.len()];
            for &[a, b] in &mesh.edges {
                around[a].push(b);
                around[b].push(a);
            }
            let uses = mesh.uses();
            let mut marked: BTreeSet<_> = pure.iter().copied().collect();
            for [a, b] in pure {
                for (mut p, mut q) in [(a, b), (b, a)] {
                    while around[q].len() == 4 {
                        let Some(row) = uses.get(&key(p, q)).filter(|r| r.len() == 2) else {
                            break;
                        };
                        let next = around[q].iter().copied().find(|&v| {
                            v != p
                                && !row.iter().any(|&(i, _)| {
                                    mesh.faces[i]
                                        .pairs()
                                        .any(|(a, b)| key(a.vertex, b.vertex) == key(q, v))
                                })
                        });
                        let Some(r) = next else {
                            break;
                        };
                        if !marked.insert(key(q, r)) {
                            break;
                        }
                        (p, q) = (q, r);
                    }
                }
            }
            marked
        };
        for (i, &[a, b]) in mesh.edges.iter().enumerate() {
            if self.hidden[1][i] == 0 && keys.contains(&key(a, b)) {
                self.flags[1][i] = 1;
                self.flags[0][a] = 1;
                self.flags[0][b] = 1;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuilt_vertex_selection_respects_hidden_vertices_and_edges() {
        let mut mesh = Mesh {
            positions: vec![Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::X + Vec3::Y],
            faces: vec![Face::new([0, 1, 2]), Face::new([1, 3, 2])],
            ..Mesh::default()
        };
        mesh.rebuild(&FxHashSet::default());
        let mut previous = EditSelection::from_mesh(&mesh);
        previous.flags[0].fill(1);
        previous.hidden[0][3] = 1;
        let mut direct = previous.clone();
        previous.reconcile(&mesh, 1);
        direct.reconcile_rebuilt_vertices(&mesh);
        assert_eq!(direct, previous);
        assert_eq!(direct.flags[2], [1, 0]);
        direct.hidden[1][0] = 1;
        direct.reconcile_rebuilt_vertices(&mesh);
        assert_eq!(direct.flags[2], [0, 0]);
    }

    #[test]
    fn parity_mesh_edit_face_history_steps_remove_the_tip() {
        let mut mesh = Mesh {
            positions: (0..10)
                .map(|i| Vec3::new((i % 5) as f32, (i / 5) as f32, 0.))
                .collect(),
            faces: (0..4)
                .map(|i| Face::new([i, i + 1, i + 6, i + 5]))
                .collect(),
            ..Default::default()
        };
        mesh.rebuild(&FxHashSet::default());
        let mut sel = EditSelection::from_mesh(&mesh);
        sel.select_element(&mesh, 2, 0, true).unwrap();
        sel.select_element(&mesh, 2, 1, true).unwrap();
        assert!(sel.step_history(&mesh, true, 4));
        assert!(sel.step_history(&mesh, true, 4));
        assert!(sel.step_history(&mesh, false, 4));
        assert_eq!(sel.active_face, Some(2));
        assert_eq!(sel.flags[2], [1, 1, 1, 0]);
        assert!(sel.step_history(&mesh, false, 4));
        assert_eq!(sel.active_face, Some(1));
        assert_eq!(sel.flags[2], [1, 1, 0, 0]);
        assert!(sel.step_history(&mesh, false, 4));
        assert_eq!(sel.active_face, Some(0));
        assert_eq!(sel.flags[2], [1, 0, 0, 0]);
        assert!(sel.step_history(&mesh, false, 4));
        assert_eq!(sel.flags[2], [0, 0, 0, 0]);
        assert!(!sel.step_history(&mesh, true, 4));
    }
}

fn flood(flags: &mut [i32], hidden: &[i32], graph: &[Vec<usize>], mut queue: Vec<usize>) {
    for &i in &queue {
        flags[i] = 1;
    }
    let mut at = 0;
    while at < queue.len() {
        for &j in &graph[queue[at]] {
            if flags[j] == 0 && hidden[j] == 0 {
                flags[j] = 1;
                queue.push(j);
            }
        }
        at += 1;
    }
}

use super::{EditSelection, Mesh, key};
use std::collections::BTreeMap;

struct Neighbors {
    vertex_edges: Vec<Vec<usize>>,
    vertex_faces: Vec<Vec<usize>>,
    edge_faces: Vec<Vec<usize>>,
    face_edges: Vec<Vec<usize>>,
}

impl Neighbors {
    fn new(mesh: &Mesh) -> Self {
        let mut links = Self {
            vertex_edges: vec![Vec::new(); mesh.positions.len()],
            vertex_faces: vec![Vec::new(); mesh.positions.len()],
            edge_faces: vec![Vec::new(); mesh.edges.len()],
            face_edges: Vec::with_capacity(mesh.faces.len()),
        };
        let mut edges = BTreeMap::new();
        for (i, &[a, b]) in mesh.edges.iter().enumerate() {
            links.vertex_edges[a].push(i);
            links.vertex_edges[b].push(i);
            edges.insert(key(a, b), i);
        }
        for (i, face) in mesh.faces.iter().enumerate() {
            links.face_edges.push(face.pairs().filter_map(|(a, b)| {
                links.vertex_faces[a.vertex].push(i);
                let edge = *edges.get(&key(a.vertex, b.vertex))?;
                links.edge_faces[edge].push(i);
                Some(edge)
            }).collect());
        }
        links
    }
}

impl EditSelection {
    fn clear(&mut self) {
        self.flags.iter_mut().for_each(|domain| domain.fill(0));
        self.history.clear();
    }

    /// `EDBM_selectmode_convert` between two single select modes, which
    /// `select_mode` with `use_expand` applies before the new mode flushes.
    pub fn convert_mode(&mut self, mesh: &Mesh, from: u8, to: u8) {
        let index: rustc_hash::FxHashMap<_, _> =
            mesh.edges.iter().enumerate().map(|(i, &[a, b])| (key(a, b), i)).collect();
        let face_edges = |f: usize| mesh.faces[f].pairs().filter_map(|(a, b)| index.get(&key(a.vertex, b.vertex)).copied());
        if to > from {
            // Tag on the incoming selection, then select: no feedback between elements.
            if to == 2 {
                let tagged: Vec<usize> = mesh.edges.iter().enumerate()
                    .filter_map(|(i, e)| (self.hidden[1][i] == 0 && e.iter().any(|&v| self.flags[0][v] != 0)).then_some(i))
                    .collect();
                for i in tagged {
                    self.flags[1][i] = 1;
                    for v in mesh.edges[i] {
                        self.flags[0][v] = 1;
                    }
                }
                return;
            }
            let tagged: Vec<usize> = (0..mesh.faces.len())
                .filter(|&f| {
                    self.hidden[2][f] == 0
                        && if from == 1 {
                            mesh.faces[f].corners.iter().any(|c| self.flags[0][c.vertex] != 0)
                        } else {
                            face_edges(f).any(|e| self.flags[1][e] != 0)
                        }
                })
                .collect();
            for f in tagged {
                self.flags[2][f] = 1;
                for c in &mesh.faces[f].corners {
                    self.flags[0][c.vertex] = 1;
                }
                for e in face_edges(f) {
                    self.flags[1][e] = 1;
                }
            }
            return;
        }
        if to == from {
            return;
        }
        if from == 2 {
            // Verts keep their selection only when every visible edge has it.
            let mut partial = vec![false; mesh.positions.len()];
            for (i, e) in mesh.edges.iter().enumerate() {
                if self.hidden[1][i] == 0 && self.flags[1][i] == 0 {
                    for &v in e {
                        partial[v] = true;
                    }
                }
            }
            for (flag, off) in self.flags[0].iter_mut().zip(partial) {
                if off {
                    *flag = 0;
                }
            }
        } else if to == 2 {
            let mut partial = vec![false; mesh.edges.len()];
            for f in 0..mesh.faces.len() {
                if self.hidden[2][f] == 0 && self.flags[2][f] == 0 {
                    for e in face_edges(f) {
                        partial[e] = true;
                    }
                }
            }
            let mut lost = vec![false; mesh.positions.len()];
            for (i, e) in mesh.edges.iter().enumerate() {
                if partial[i] {
                    self.flags[1][i] = 0;
                    for &v in e {
                        lost[v] = true;
                    }
                }
            }
            for (i, e) in mesh.edges.iter().enumerate() {
                if self.flags[1][i] != 0 {
                    for &v in e {
                        lost[v] = false;
                    }
                }
            }
            for (flag, off) in self.flags[0].iter_mut().zip(lost) {
                if off {
                    *flag = 0;
                }
            }
        } else {
            let mut partial = vec![false; mesh.positions.len()];
            for (f, face) in mesh.faces.iter().enumerate() {
                if self.hidden[2][f] == 0 && self.flags[2][f] == 0 {
                    for c in &face.corners {
                        partial[c.vertex] = true;
                    }
                }
            }
            for (flag, off) in self.flags[0].iter_mut().zip(partial) {
                if off {
                    *flag = 0;
                }
            }
        }
        for (i, e) in mesh.edges.iter().enumerate() {
            if e.iter().any(|&v| self.flags[0][v] == 0) {
                self.flags[1][i] = 0;
            }
        }
        for (f, face) in mesh.faces.iter().enumerate() {
            if face.corners.iter().any(|c| self.flags[0][c.vertex] == 0) {
                self.flags[2][f] = 0;
            }
        }
    }

    /// Expand or contract one ring, using the input selection throughout.
    pub fn step_region(&mut self, mesh: &Mesh, mode: u8, face_step: bool, expand: bool) {
        let links = Neighbors::new(mesh);
        let original = self.flags.clone();
        if mode == 4 {
            for (i, face) in mesh.faces.iter().enumerate() {
                if original[2][i] == 0 || self.hidden[2][i] != 0 {
                    continue;
                }
                let mut visit = |other: usize| {
                    if original[2][other] == 0 {
                        if expand && self.hidden[2][other] == 0 {
                            self.flags[2][other] = 1;
                        } else if !expand {
                            self.flags[2][i] = 0;
                        }
                    }
                };
                if face_step {
                    for corner in &face.corners {
                        links.vertex_faces[corner.vertex].iter().copied().for_each(&mut visit);
                    }
                } else {
                    for &edge in &links.face_edges[i] {
                        links.edge_faces[edge].iter().copied().for_each(&mut visit);
                    }
                }
            }
        } else {
            for (i, &selected) in original[0].iter().enumerate() {
                if selected == 0 || self.hidden[0][i] != 0 {
                    continue;
                }
                let edges = &links.vertex_edges[i];
                let faces = &links.vertex_faces[i];
                if expand {
                    if !edges.iter().any(|&e| original[1][e] == 0 && self.hidden[1][e] == 0) {
                        continue;
                    }
                    if face_step {
                        for &f in faces {
                            if self.hidden[2][f] == 0 {
                                for &e in &links.face_edges[f] {
                                    self.flags[1][e] = 1;
                                    for v in mesh.edges[e] { self.flags[0][v] = 1; }
                                }
                                self.flags[2][f] = 1;
                            }
                        }
                    }
                    for &e in edges {
                        if self.hidden[1][e] == 0 && (!face_step || links.edge_faces[e].is_empty()) {
                            self.flags[1][e] = 1;
                            for v in mesh.edges[e] { self.flags[0][v] = 1; }
                        }
                    }
                } else if (face_step && faces.iter().any(|&f| original[2][f] == 0))
                    || edges.iter().any(|&e| original[1][e] == 0 && (!face_step || links.edge_faces[e].is_empty()))
                {
                    self.flags[0][i] = 0;
                    for &e in edges { self.flags[1][e] = 0; }
                    for &f in faces { self.flags[2][f] = 0; }
                }
            }
        }
        self.reconcile(mesh, mode);
    }

    pub fn select_loose(&mut self, mesh: &Mesh, mode: u8, extend: bool) {
        if !extend { self.clear(); }
        let links = Neighbors::new(mesh);
        for domain in 0..3 {
            if mode & (1 << domain) == 0 { continue; }
            for (i, flag) in self.flags[domain].iter_mut().enumerate() {
                let loose = match domain {
                    0 => links.vertex_edges[i].is_empty(),
                    1 => links.edge_faces[i].is_empty(),
                    _ => links.face_edges[i].iter().all(|&e| links.edge_faces[e].len() == 1),
                };
                if loose && self.hidden[domain][i] == 0 { *flag = 1; }
            }
        }
        self.reconcile(mesh, mode);
    }

    pub fn select_face_sides(&mut self, mesh: &Mesh, mode: u8, extend: bool, matches: impl Fn(usize) -> bool) {
        if !extend { self.clear(); }
        for (i, face) in mesh.faces.iter().enumerate() {
            if self.hidden[2][i] == 0 && matches(face.corners.len()) {
                self.flags[2][i] = 1;
            }
        }
        self.reconcile(mesh, mode | 4);
    }

    pub fn region_boundary(&mut self, mesh: &Mesh) -> bool {
        if self.domain_ids(2).next().is_none() { return false; }
        let links = Neighbors::new(mesh);
        for (i, faces) in links.edge_faces.iter().enumerate() {
            let selected = faces.iter().filter(|&&f| self.flags[2][f] != 0).count();
            self.flags[1][i] = i32::from(selected != 0 && (selected != faces.len() || selected == 1));
        }
        self.flags[0].fill(0);
        self.flags[2].fill(0);
        self.history.clear();
        let changed = self.flags[1].contains(&1);
        if changed {
            // The resulting edges supply vertex selection even if only vertices remain enabled.
            self.reconcile(mesh, 2);
            // The operator selects a loop, not its enclosed polygon(s).
            self.flags[2].fill(0);
        }
        changed
    }

    pub fn hide_region(&mut self, mesh: &Mesh, mode: u8, unselected: bool) -> bool {
        let links = Neighbors::new(mesh);
        let domain = mode.trailing_zeros() as usize;
        let mut changed = false;
        for i in 0..self.flags[domain].len() {
            if self.hidden[domain][i] != 0 || (self.flags[domain][i] == 0) != unselected { continue; }
            self.hidden[domain][i] = 1;
            changed = true;
            match domain {
                0 => for &e in &links.vertex_edges[i] {
                    self.hidden[1][e] = 1;
                    for &f in &links.edge_faces[e] { self.hidden[2][f] = 1; }
                },
                1 => {
                    for &f in &links.edge_faces[i] { self.hidden[2][f] = 1; }
                    for v in mesh.edges[i] {
                        if links.vertex_edges[v].iter().all(|&e| self.hidden[1][e] != 0) { self.hidden[0][v] = 1; }
                    }
                }
                _ => {
                    for &e in &links.face_edges[i] {
                        if links.edge_faces[e].iter().all(|&f| self.hidden[2][f] != 0) { self.hidden[1][e] = 1; }
                    }
                    for c in &mesh.faces[i].corners {
                        if links.vertex_edges[c.vertex].iter().all(|&e| self.hidden[1][e] != 0) { self.hidden[0][c.vertex] = 1; }
                    }
                }
            }
        }
        if unselected && domain == 2 {
            for (i, faces) in links.edge_faces.iter().enumerate() {
                if faces.is_empty() && self.flags[1][i] == 0 && self.hidden[1][i] == 0 {
                    self.hidden[1][i] = 1;
                    changed = true;
                    for v in mesh.edges[i] {
                        if links.vertex_edges[v].iter().all(|&e| self.hidden[1][e] != 0) { self.hidden[0][v] = 1; }
                    }
                }
            }
        }
        if unselected && domain != 0 {
            for (i, edges) in links.vertex_edges.iter().enumerate() {
                if edges.is_empty() && self.flags[0][i] == 0 && self.hidden[0][i] == 0 {
                    self.hidden[0][i] = 1;
                    changed = true;
                }
            }
        }
        if changed { self.reconcile(mesh, mode); }
        changed
    }

    pub fn reveal_region(&mut self, mesh: &Mesh, mode: u8, select: bool) {
        for d in 0..3 {
            for (hidden, selected) in self.hidden[d].iter_mut().zip(&mut self.flags[d]) {
                if *hidden != 0 {
                    *hidden = 0;
                    if mode & (1 << d) != 0 { *selected = i32::from(select); }
                }
            }
        }
        self.reconcile(mesh, mode);
    }
}

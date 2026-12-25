//! One editable cage for consecutive face edits. Face slots stay stable while
//! editing; deletion compacts them in order only when the DOM needs the cage.
use super::{selection::signature, *};

#[derive(Clone, Copy)]
struct EdgeInfo {
    index: u32,
    faces: u32,
}

pub struct EditCage {
    mesh: Mesh,
    edges: FxHashMap<u64, EdgeInfo>,
    removed: FxHashSet<usize>,
    face: Option<usize>,
    history: Vec<[usize; 2]>,
    active: Option<usize>,
    dirty: bool,
    appended: bool,
}

impl EditCage {
    pub fn new(mut mesh: Mesh, selection: EditSelection) -> Option<Self> {
        let face = {
            let mut faces = selection.domain_ids(2);
            let face = faces.next()?;
            if faces.next().is_some() { return None; }
            face
        };
        clear_selection_layers(&mut mesh);
        Some(Self {
            mesh, edges: FxHashMap::default(), removed: FxHashSet::default(), face: Some(face),
            history: selection.history, active: selection.active_face, dirty: false, appended: false,
        })
    }

    pub fn mesh(&self) -> &Mesh { &self.mesh }
    pub fn face(&self) -> Option<usize> { self.face }

    pub(crate) fn resident_bytes(&self) -> usize {
        fn cap<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(std::mem::size_of::<T>()) }
        let mesh = &self.mesh;
        let a = &mesh.attrs;
        // Include allocated capacity (and allocator/node overhead, rather than
        // just the serialized element sizes) in the cache admission bound.
        let mut bytes = cap(&mesh.positions)
            + cap(&mesh.edges)
            + cap(&mesh.faces)
            + mesh.faces.iter().map(|f| cap(&f.corners) + 16).sum::<usize>()
            + cap(&self.history)
            + self.edges.capacity() * (2 * std::mem::size_of::<(u64, EdgeInfo)>() + 2)
            + self.removed.capacity() * (2 * std::mem::size_of::<usize>() + 2)
            + cap(&a.vertex_group_names)
            + a.vertex_group_names.iter().map(|n| n.capacity() + 16).sum::<usize>()
            + cap(&a.vertex_weights)
            + a.vertex_weights.iter().filter(|r| r.capacity() != 0).map(|r| cap(r) + 16).sum::<usize>()
            + cap(&a.shape_keys)
            + a.shape_keys.iter().map(|k| k.name.capacity() + cap(&k.deltas) + 32).sum::<usize>()
            + cap(&a.edge_attrs)
            + cap(&a.corner_attrs);
        for attrs in [&a.point_attrs, &a.face_attrs] {
            bytes += cap(attrs);
            bytes += attrs.iter().map(|a| a.name.capacity() + cap(&a.values) + 32).sum::<usize>();
        }
        for a in &a.edge_attrs {
            bytes += a.name.capacity() + a.values.len() * (2 * std::mem::size_of::<(Edge, attrs::AttrElem)>() + 64);
        }
        for a in &a.corner_attrs {
            bytes += a.name.capacity() + cap(&a.values)
                + a.values.iter().map(|row| cap(row) + 16).sum::<usize>();
        }
        bytes
    }

    fn index_boundary(&mut self, face: usize) -> bool {
        // Only the original boundary can be shared with preexisting faces.
        // Subsequent selected faces use those edges or vertices added here.
        let mut boundary: FxHashMap<_, _> = self.mesh.faces[face].pairs()
            .map(|(a, b)| (packed_edge(key(a.vertex, b.vertex)), EdgeInfo { index: u32::MAX, faces: 0 }))
            .collect();
        let mut missing = boundary.len();
        for (i, &[a, b]) in self.mesh.edges.iter().enumerate() {
            if let Some(edge) = boundary.get_mut(&packed_edge(key(a, b))) {
                edge.index = i as u32;
                missing -= 1;
                if missing == 0 { break; }
            }
        }
        if missing != 0 { return false; }
        for face in &self.mesh.faces {
            for (a, b) in face.pairs() {
                if let Some(edge) = boundary.get_mut(&packed_edge(key(a.vertex, b.vertex))) {
                    edge.faces += 1;
                }
            }
        }
        self.edges = boundary;
        true
    }

    pub fn apply(&mut self, op: &Value) -> Result<bool> {
        let Some(face) = self.face else { return Ok(false); };
        let name = op["op"].as_str().unwrap_or_default();
        if name == "delete" && op["type"] == "ONLY_FACE" {
            self.removed.insert(face);
            if let Some(active) = self.active {
                self.active = self.remap(2, active, &signature(&self.mesh, 2, active).unwrap());
            }
            self.face = None;
            self.history.clear(); // Face-only reconciliation deselects all remaining elements.
        } else if matches!(name, "extrude" | "inset") && !flag(op, "blender_side_uv", false) {
            if self.edges.is_empty() && !self.index_boundary(face) { return Ok(false); }
            let vertex_start = self.mesh.positions.len();
            let face_start = self.mesh.faces.len();
            let old = self.mesh.faces[face].clone();
            let corners = old.corners.len();
            ensure!(vertex_start + corners <= LIMIT && face_start + corners + 1 <= LIMIT, "{name} exceeds mesh budget");
            let old_uv = self.mesh.attrs.capture_face_corners(face, corners);
            let history: Vec<_> = self.history.iter().filter_map(|&[d, i]| {
                signature(&self.mesh, d, i).map(|sig| (d, i, sig))
            }).collect();
            let mut top = Vec::with_capacity(1);
            self.mesh.offset_region(op, &[face], |e| self.edges[&packed_edge(e)].faces as usize, Some(&mut top), None)?;
            if !self.mesh.positions[vertex_start..].iter().all(|p| p.is_finite())
                || std::iter::once(face).chain(face_start..self.mesh.faces.len())
                    .any(|i| self.mesh.faces[i].corners.iter().any(|c| !c.uv.is_finite()))
            {
                let mut new_edges = FxHashSet::default();
                for i in std::iter::once(face).chain(face_start..self.mesh.faces.len()) {
                    new_edges.extend(self.mesh.faces[i].pairs().filter_map(|(a,b)| {
                        (a.vertex >= vertex_start || b.vertex >= vertex_start).then_some(key(a.vertex,b.vertex))
                    }));
                }
                for attr in &mut self.mesh.attrs.edge_attrs {
                    for edge in &new_edges { attr.values.remove(edge); }
                }
                self.mesh.positions.truncate(vertex_start);
                self.mesh.attrs.vertex_weights.truncate(vertex_start);
                for sk in &mut self.mesh.attrs.shape_keys { sk.deltas.truncate(vertex_start); }
                for a in &mut self.mesh.attrs.point_attrs { a.values.truncate(vertex_start); }
                for a in &mut self.mesh.attrs.face_attrs { a.values.truncate(face_start); }
                for (i, a) in self.mesh.attrs.corner_attrs.iter_mut().enumerate() {
                    a.values.truncate(face_start);
                    a.values[face] = old_uv.iter().map(|row| row[i]).collect();
                }
                self.mesh.faces.truncate(face_start);
                self.mesh.faces[face] = old;
                bail!("nonfinite position or corner UV");
            }
            for (a,b) in old.pairs() {
                self.edges.get_mut(&packed_edge(key(a.vertex,b.vertex))).unwrap().faces -= 1;
            }
            for i in std::iter::once(face).chain(face_start..self.mesh.faces.len()) {
                for (a,b) in self.mesh.faces[i].pairs() {
                    let edge = packed_edge(key(a.vertex,b.vertex));
                    let row = self.edges.entry(edge).or_insert_with(|| {
                        let index = self.mesh.edges.len() as u32;
                        self.mesh.edges.push([a.vertex,b.vertex]);
                        EdgeInfo { index, faces: 0 }
                    });
                    row.faces += 1;
                }
            }
            self.appended = true;
            let top = top[0];
            self.face = Some(top);
            if self.active == Some(face) {
                self.active = if name == "extrude" && flag(op, "individual", false) { None } else { Some(top) };
            }
            let boundary = &self.mesh.faces[top];
            self.history = history.into_iter().filter_map(|(d, i, sig)| {
                let j = self.remap(d, i, &sig)?;
                let selected = match d {
                    0 => boundary.corners.iter().any(|c| c.vertex == j),
                    1 => boundary.pairs().any(|(a,b)| self.edges[&packed_edge(key(a.vertex,b.vertex))].index as usize == j),
                    _ => top == j,
                };
                (selected && !self.hidden(d, j)).then_some([d,j])
            }).collect();
        } else {
            return Ok(false);
        }
        self.dirty = true;
        Ok(true)
    }

    fn remap(&self, domain: usize, index: usize, sig: &[[u32; 3]]) -> Option<usize> {
        let count = [self.mesh.positions.len(), self.mesh.edges.len(), self.mesh.faces.len()][domain];
        let matched = |i| (domain != 2 || !self.removed.contains(&i))
            && signature(&self.mesh, domain, i).as_deref() == Some(sig);
        if matched(index) { Some(index) } else { (0..count).find(|&i| matched(i)) }
    }

    fn hidden(&self, domain: usize, i: usize) -> bool {
        use attrs::AttrElem::Bool;
        let value = match domain {
            0 => self.mesh.attrs.point_attrs.iter().find(|a| a.name == ".hide_vert").and_then(|a| a.values.get(i)),
            1 => { let [a,b] = self.mesh.edges[i]; self.mesh.attrs.edge_attrs.iter().find(|a| a.name == ".hide_edge").and_then(|a2| a2.values.get(&key(a,b))) },
            _ => self.mesh.attrs.face_attrs.iter().find(|a| a.name == ".hide_poly").and_then(|a| a.values.get(i)),
        };
        value == Some(&Bool(true))
    }

    pub fn finish(&mut self) -> Option<(EditSelection, bool)> {
        if !std::mem::take(&mut self.dirty) { return None; }
        if !self.removed.is_empty() {
            let mut deleted: Vec<_> = self.removed.iter().copied().collect();
            deleted.sort_unstable();
            let compact = |i| i - deleted.partition_point(|&j| j < i);
            self.face = self.face.map(compact);
            self.active = self.active.map(compact);
            for row in &mut self.history {
                if row[0] == 2 { row[1] = compact(row[1]); }
            }
            self.mesh.retain_faces(|i| !self.removed.contains(&i));
            self.removed.clear();
            self.edges.clear();
        }
        let mut selection = EditSelection::from_mesh(&self.mesh);
        selection.history = self.history.clone();
        selection.active_face = self.active;
        if let Some(face) = self.face { selection.flags[2][face] = 1; }
        selection.reconcile(&self.mesh, 4);
        self.history.clone_from(&selection.history);
        self.active = selection.active_face;
        Some((selection, !std::mem::take(&mut self.appended)))
    }
}

fn clear_selection_layers(mesh: &mut Mesh) {
    mesh.attrs.face_attrs.retain(|a| a.name != ".select_poly");
    mesh.attrs.edge_attrs.retain(|a| a.name != ".select_edge");
    mesh.attrs.point_attrs.retain(|a| a.name != ".select_vert");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deferred_face_edits_keep_dense_mesh_order_and_attributes() {
        let mesh = Mesh {
            positions: vec![Vec3::ZERO, Vec3::X, Vec3::X * 2., Vec3::Y, Vec3::X + Vec3::Y,
                Vec3::X * 2. + Vec3::Y],
            faces: vec![Face::new([0, 1, 4, 3]), Face::new([1, 2, 5, 4])],
            attrs: MeshAttrs {
                point_attrs: vec![attrs::DomainAttr {
                    name: "weight".into(), data_type: 5,
                    values: (0..6).map(|i| attrs::AttrElem::Float(i as f32)).collect(),
                }],
                corner_attrs: vec![attrs::CornerDomainAttr {
                    name: "UV".into(), data_type: 6, default: attrs::AttrElem::Float2([0.; 2]),
                    values: vec![
                        vec![[0.,0.], [1.,0.], [1.,1.], [0.,1.]],
                        vec![[1.,0.], [2.,0.], [2.,1.], [1.,1.]],
                    ].into_iter().map(|face| face.into_iter().map(attrs::AttrElem::Float2).collect()).collect(),
                }],
                ..MeshAttrs::default()
            },
            ..Mesh::default()
        };
        let mut reference = mesh.apply(&[json!({"op":"set_smooth_shading"})]).unwrap();
        let mut selection = EditSelection::from_mesh(&reference);
        selection.select_element(&reference, 2, 0, true).unwrap();
        let mut cage = EditCage::new(reference.clone(), selection).unwrap();
        let mut expected_face = 0;
        let sequence = [true, false, false, true, true, false, true, false, false, true];
        for extrude in sequence {
            let op = if extrude {
                json!({"op":"extrude","selection":{"faces":[expected_face]},"offset":[0,0,0.125]})
            } else {
                json!({"op":"inset","selection":{"faces":[expected_face]},"individual":true,"thickness":0.001})
            };
            reference = reference.apply(&[op.clone()]).unwrap();
            assert!(cage.apply(&op).unwrap());
            expected_face = cage.face().unwrap();
        }
        let delete = json!({"op":"delete","selection":{"faces":[expected_face]},"type":"ONLY_FACE"});
        assert!(cage.apply(&delete).unwrap());
        let reference = reference.apply(&[delete]).unwrap();
        let (selection, _) = cage.finish().unwrap();
        assert_eq!(cage.mesh(), &reference);
        assert!(selection.flags.iter().flatten().all(|&flag| flag == 0));
        assert!(selection.history.is_empty());
    }
}

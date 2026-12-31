//! BMesh element pools and adjacency cycles with Blender's allocation,
//! iteration and Mesh conversion order. Freed slots are reused last-in
//! first-out, as in BLI_mempool, and iteration walks slots in address order.
use ba_blend::mesh::{Float2Attribute, Mesh};
use crate::bmesh::attrs::{AttrElem, CornerDomainAttr, DomainAttr, EdgeDomainAttr, MeshAttrs, ROW_TRACE};

#[path = "bm_edit.rs"]
pub(super) mod ops;
#[path = "bm_split_fans.rs"]
mod split_fans;

pub(super) type V3 = [f32; 3];
pub(super) const NIL: u32 = u32::MAX;

#[derive(Clone, Default)]
pub(super) struct Vert {
    pub co: V3,
    pub no: V3,
    pub e: u32,
    pub tag: bool,
    pub original: bool,
    pub src: u32,
}

#[derive(Clone, Default)]
pub(super) struct Edge {
    pub v: [u32; 2],
    // [end][0] is the previous and [end][1] the next edge around that end.
    pub disk: [[u32; 2]; 2],
    pub l: u32,
    pub tag: bool,
    pub profile_out: bool,
    pub bevel_kind: u8,
    pub smooth: bool,
    pub seam: bool,
    pub original: bool,
    pub weight: f32,
    pub src: u32,
}

#[derive(Clone, Default)]
pub(super) struct Loop {
    pub v: u32,
    pub e: u32,
    pub f: u32,
    pub next: u32,
    pub prev: u32,
    pub radial_next: u32,
    pub radial_prev: u32,
    pub long_tag: bool,
    pub custom_no: Option<V3>,
}

#[derive(Clone, Default)]
pub(super) struct Face {
    pub l_first: u32,
    pub len: u32,
    pub no: V3,
    pub mat: i32,
    pub smooth: bool,
    pub index: u32,
    pub fkind: u8,
    pub original: bool,
    pub src: u32,
}

pub(super) struct Pool<T> {
    pub items: Vec<T>,
    pub alive: Vec<bool>,
    free: Vec<u32>,
}

impl<T> Pool<T> {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            alive: Vec::new(),
            free: Vec::new(),
        }
    }

    fn alloc(&mut self, item: T) -> u32 {
        if let Some(slot) = self.free.pop() {
            self.items[slot as usize] = item;
            self.alive[slot as usize] = true;
            slot
        } else {
            self.items.push(item);
            self.alive.push(true);
            (self.items.len() - 1) as u32
        }
    }

    fn release(&mut self, slot: u32) {
        self.alive[slot as usize] = false;
        self.free.push(slot);
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }
}

pub(super) struct BMesh {
    pub geometry_order: bool,
    pub verts: Pool<Vert>,
    pub edges: Pool<Edge>,
    pub faces: Pool<Face>,
    pub loops: Pool<Loop>,
    // One value per loop slot for every corner float2 layer.
    pub uv: Vec<Vec<[f32; 2]>>,
    pub corner_data: Vec<CornerData>,
    // Editable point attributes that have a BMesh interpolation callback.
    point_data: Vec<Option<PointData>>,
    // Deform weights and shape keys per vert slot.
    pub vert_data: Vec<VertData>,
}

#[derive(Clone, Default)]
pub(super) struct VertData {
    pub weights: Vec<(u32, f32)>,
    // Absolute shape key coordinates.
    pub keys: Vec<V3>,
}

struct PointData {
    default: AttrElem,
    values: Vec<AttrElem>,
}

pub(super) struct CornerData {
    pub values: Vec<AttrElem>,
    pub default: AttrElem,
    pub normal: bool,
}

impl CornerData {
    fn set(&mut self, corner: u32, value: AttrElem) {
        let index = corner as usize;
        if self.values.len() <= index { self.values.resize(index + 1, self.default); }
        self.values[index] = value;
    }
}

pub(super) fn normalize(v: &mut V3) -> f32 {
    let d = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if d > 1.0e-35 {
        let d = d.sqrt();
        let s = 1. / d;
        *v = [v[0] * s, v[1] * s, v[2] * s];
        d
    } else {
        *v = [0.; 3];
        0.
    }
}

pub(super) fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub(super) fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn face_normal(co: &[V3]) -> V3 {
    let mut n = match co.len() {
        3 => cross(sub(co[0], co[1]), sub(co[1], co[2])),
        4 => cross(sub(co[0], co[2]), sub(co[1], co[3])),
        _ => {
            let mut n = [0f32; 3];
            let mut prev = co[co.len() - 1];
            for &cur in co {
                n[0] += (prev[1] - cur[1]) * (prev[2] + cur[2]);
                n[1] += (prev[2] - cur[2]) * (prev[0] + cur[0]);
                n[2] += (prev[0] - cur[0]) * (prev[1] + cur[1]);
                prev = cur;
            }
            if normalize(&mut n) == 0. {
                n[2] = 1.;
            }
            return n;
        }
    };
    normalize(&mut n);
    n
}

impl BMesh {
    /// Recover the face slots released by a preceding operation in the same BMesh.
    /// Source rows still index the compact input geometry and custom data.
    pub(super) fn restore_face_vacancies(&mut self, vacant: &[usize]) -> Vec<u32> {
        let mut alive = vec![true; self.faces.len() + vacant.len()];
        for &slot in vacant { alive[slot] = false; }
        let mut original = std::mem::take(&mut self.faces.items).into_iter();
        let mut slots = Vec::with_capacity(original.len());
        self.faces.items = alive.iter().enumerate().map(|(slot, &live)| {
            if live {
                slots.push(slot as u32);
                original.next().unwrap()
            } else {
                Face::default()
            }
        }).collect();
        self.faces.alive = alive;
        self.faces.free.extend(vacant.iter().map(|&slot| slot as u32));
        for corner in &mut self.loops.items { corner.f = slots[corner.f as usize]; }
        slots
    }

    /// BM_mesh_bm_from_me: verts, edges and faces in Mesh order.
    pub fn from_mesh(mesh: &Mesh, vert_normals: &[V3], layers: &[&[[f32; 2]]]) -> Option<Self> {
        let mut bm = Self {
            geometry_order: false,
            verts: Pool::new(),
            edges: Pool::new(),
            faces: Pool::new(),
            loops: Pool::new(),
            uv: vec![Vec::new(); layers.len()],
            corner_data: Vec::new(),
            point_data: Vec::new(),
            vert_data: Vec::new(),
        };
        let nv = mesh.positions.len();
        for (i, &co) in mesh.positions.iter().enumerate() {
            bm.verts.alloc(Vert {
                co,
                no: vert_normals[i],
                e: NIL,
                tag: false,
                original: true,
                src: i as u32,
            });
        }
        let seams = mesh.layers.iter()
            .find(|l| l.domain == ba_blend::mesh::MeshDomain::Edge && l.name == "uv_seam")
            .map(|l| l.bools())
            .unwrap_or_default();
        let mut pairs = std::collections::HashSet::with_capacity(mesh.edges.len());
        for (i, edge) in mesh.edges.iter().enumerate() {
            let [a, b] = edge.map(|v| v as u32);
            if a as usize >= nv || b as usize >= nv || a == b || !pairs.insert((a.min(b), a.max(b)))
            {
                return None;
            }
            let e = bm.edge_create(a, b);
            bm.edges.items[e as usize].smooth = !mesh.sharp_edge.get(i).copied().unwrap_or(false);
            bm.edges.items[e as usize].src = i as u32;
            bm.edges.items[e as usize].original = true;
            bm.edges.items[e as usize].seam = seams.get(i).copied().unwrap_or(false);
        }
        if mesh.corner_edges.len() != mesh.corner_verts.len() {
            return None;
        }
        let mut verts = Vec::new();
        let mut edges = Vec::new();
        let mut corner_of = vec![usize::MAX; nv];
        for (i, w) in mesh.face_offsets.windows(2).enumerate() {
            let range = w[0] as usize..w[1] as usize;
            verts.clear();
            edges.clear();
            for c in range.clone() {
                let v = *mesh.corner_verts.get(c)? as u32;
                let e = *mesh.corner_edges.get(c)? as u32;
                if v as usize >= nv || e as usize >= bm.edges.len() {
                    return None;
                }
                verts.push(v);
                edges.push(e);
            }
            if verts.len() < 3 {
                return None;
            }
            // Every corner edge joins its corner to the next one, and a face
            // visits a vertex once; the cycles below rely on both.
            for (k, (&v, &e)) in verts.iter().zip(&edges).enumerate() {
                let next = verts[(k + 1) % verts.len()];
                let ends = bm.edges.items[e as usize].v;
                if !(ends == [v, next] || ends == [next, v]) || corner_of[v as usize] == i {
                    return None;
                }
                corner_of[v as usize] = i;
            }
            let f = bm.face_create(&verts, &edges);
            let co: Vec<V3> = verts.iter().map(|&v| mesh.positions[v as usize]).collect();
            let face = &mut bm.faces.items[f as usize];
            face.no = face_normal(&co);
            face.mat = mesh.material_indices.get(i).copied().unwrap_or(0);
            face.smooth = !mesh.sharp_face.get(i).copied().unwrap_or(false);
            face.index = i as u32;
            face.src = i as u32;
            face.original = true;
            let mut l = face.l_first;
            for c in range {
                for (layer, values) in layers.iter().enumerate() {
                    bm.set_uv(layer, l, values[c]);
                }
                l = bm.loops.items[l as usize].next;
            }
        }
        Some(bm)
    }

    pub fn attach_edit_data(&mut self, attrs: &MeshAttrs) {
        self.point_data = attrs.point_attrs.iter().map(|a| {
            let default = a.values.first().copied()?.zero_like();
            (default.has_bmesh_interp() && !matches!(a.name.as_str(), ROW_TRACE | ".select_vert" | ".hide_vert"))
                .then(|| {
                    let mut values = a.values.clone();
                    values.resize(self.verts.len(), default);
                    PointData { default, values }
                })
        }).collect();
        if !attrs.vertex_weights.is_empty() || !attrs.shape_keys.is_empty() {
            // Slots still match source verts right after `from_mesh`.
            self.vert_data = self.verts.items.iter().enumerate().map(|(i, v)| VertData {
                weights: attrs.vertex_weights.get(i).cloned().unwrap_or_default(),
                keys: attrs.shape_keys.iter().map(|key| {
                    let d = key.deltas.get(i).copied().unwrap_or_default();
                    [v.co[0] + d.x, v.co[1] + d.y, v.co[2] + d.z]
                }).collect(),
            }).collect();
        }
        self.corner_data = attrs.corner_attrs.iter().map(|a| {
            let mut values = Vec::with_capacity(self.loops.len());
            for row in &a.values { values.extend_from_slice(row); }
            CornerData { values, default: a.default, normal: a.name == "custom_normal" }
        }).collect();
    }

    /// Transfer edit-mesh domains from the same source elements used to build the bevel.
    pub fn custom_data(&self, out: &Mesh, mesh: &Mesh, src: &MeshAttrs) -> MeshAttrs {
        let verts = self.verts.items.iter().zip(&self.verts.alive).filter_map(|(v, &alive)| alive.then_some(v.src as usize));
        let faces = self.faces.items.iter().zip(&self.faces.alive).filter_map(|(f, &alive)| alive.then_some(f));
        let domain_values = |attr: &DomainAttr, indices: &mut dyn Iterator<Item = usize>| {
            let default = attr.values.first().copied().map_or(AttrElem::Float(0.0), AttrElem::zero_like);
            DomainAttr { name: attr.name.clone(), data_type: attr.data_type,
                values: indices.map(|i| attr.values.get(i).copied().unwrap_or(default)).collect() }
        };
        let edge_sources = self.edges.items.iter().zip(&self.edges.alive).filter_map(|(e,&alive)| alive.then_some(e.src as usize));
        let key = |[a,b]: [i32; 2]| [a.min(b) as usize, a.max(b) as usize];
        let has_weights = !src.vertex_weights.is_empty() || !src.vertex_group_names.is_empty();
        let alive_slots = self.verts.alive.iter().enumerate().filter_map(|(slot, &alive)| alive.then_some(slot));
        // A neighbourhood edit places a new element in the freed slot it took, not beside
        // the element it was built from.
        let slot_rows = |alive: &[bool]| DomainAttr {
            name: ROW_TRACE.into(),
            data_type: 3,
            values: alive.iter().enumerate()
                .filter_map(|(slot, &alive)| alive.then_some(AttrElem::Int(slot as i32))).collect(),
        };
        MeshAttrs {
            vertex_group_names: src.vertex_group_names.clone(),
            vertex_weights: if has_weights {
                alive_slots.clone().map(|slot| self.vert_data.get(slot).map(|d| d.weights.clone()).unwrap_or_default()).collect()
            } else { Vec::new() },
            shape_keys: src.shape_keys.iter().enumerate().map(|(k, key)| crate::bmesh::attrs::ShapeKeyLayer {
                name: key.name.clone(), block_old: key.block_old, is_basis: key.is_basis,
                deltas: alive_slots.clone().map(|slot| {
                    let co = self.verts.items[slot].co;
                    self.vert_data.get(slot).and_then(|d| d.keys.get(k))
                        .map_or_else(Default::default, |p| glam::Vec3::new(p[0] - co[0], p[1] - co[1], p[2] - co[2]))
                }).collect(),
            }).collect(),
            point_attrs: src.point_attrs.iter().enumerate().map(|(i,a)| if a.name == ROW_TRACE {
                slot_rows(&self.verts.alive)
            } else if let Some(layer) = self.point_data.get(i).and_then(Option::as_ref) {
                DomainAttr { name: a.name.clone(), data_type: a.data_type,
                    values: alive_slots.clone().map(|slot| layer.values.get(slot).copied().unwrap_or(layer.default)).collect() }
            } else {
                domain_values(a, &mut verts.clone())
            }).collect(),
            edge_attrs: src.edge_attrs.iter().map(|a| EdgeDomainAttr {
                name: a.name.clone(), data_type: a.data_type, default: a.default,
                values: if a.name == ROW_TRACE {
                    out.edges.iter().zip(slot_rows(&self.edges.alive).values)
                        .map(|(&edge, row)| (key(edge), row)).collect()
                } else {
                    let mut values: std::collections::BTreeMap<_, _> = out.edges.iter().zip(edge_sources.clone()).filter_map(|(&edge,i)|
                        mesh.edges.get(i).and_then(|e| a.values.get(&key(*e))).copied().map(|v| (key(edge), v))
                    ).collect();
                    // Marks the kernel itself set on new edges.
                    if matches!(a.name.as_str(), "uv_seam" | "sharp_edge") {
                        let alive = self.edges.items.iter().zip(&self.edges.alive).filter_map(|(e,&alive)| alive.then_some(e));
                        for (&edge, e) in out.edges.iter().zip(alive) {
                            if if a.name == "uv_seam" { e.seam } else { !e.smooth } {
                                values.insert(key(edge), AttrElem::Bool(true));
                            }
                        }
                    }
                    values.into_iter().collect()
                },
            }).collect(),
            face_attrs: src.face_attrs.iter().map(|a| if a.name == ROW_TRACE {
                slot_rows(&self.faces.alive)
            } else {
                domain_values(a, &mut faces.clone().map(|f| f.src as usize))
            }).collect(),
            corner_attrs: src.corner_attrs.iter().zip(&self.corner_data).map(|(a, layer)| CornerDomainAttr {
                name: a.name.clone(), data_type: a.data_type, default: a.default,
                values: faces.clone().map(|f| {
                    let mut corner = f.l_first;
                    (0..f.len).map(|_| {
                        let value = layer.values[corner as usize];
                        corner = self.loops.items[corner as usize].next;
                        value
                    }).collect()
                }).collect(),
            }).collect(),
        }
    }

    pub fn interp_corner_data(&mut self, dest: u32, loops: &[u32], weights: &[f32]) {
        if self.corner_data.is_empty() { return; }
        let mut pairs = Vec::with_capacity(loops.len());
        for layer in &mut self.corner_data {
            pairs.clear();
            pairs.extend(loops.iter().zip(weights).map(|(&l, &w)| (layer.values[l as usize], w)));
            if let Some(value) = AttrElem::bary(&pairs, layer.normal) { layer.set(dest, value); }
        }
    }

    /// BM_mesh_bm_to_me: every pool in slot order, loops from each l_first.
    pub fn to_mesh(&self, src: &Mesh, layers: &[usize]) -> Mesh {
        let mut out = Mesh {
            old: src.old,
            name: src.name.clone(),
            // Weights are not interpolated onto the new vertices, so a
            // weighted mesh hands on no groups at all: a modifier below
            // that names one declines.
            vertex_groups: if src.weights.iter().any(|w| !w.is_empty()) {
                Vec::new()
            } else {
                src.vertex_groups.clone()
            },
            face_offsets: vec![0].into(),
            ..Mesh::default()
        };
        let mut vert_index = vec![NIL; self.verts.len()];
        for (slot, v) in self.verts.items.iter().enumerate() {
            if self.verts.alive[slot] {
                vert_index[slot] = out.positions.len() as u32;
                out.positions.push(v.co);
            }
        }
        let mut edge_index = vec![NIL; self.edges.len()];
        let mut any_sharp = false;
        for (slot, e) in self.edges.items.iter().enumerate() {
            if self.edges.alive[slot] {
                edge_index[slot] = out.edges.len() as u32;
                let mut verts = e.v.map(|v| vert_index[v as usize] as i32);
                if self.geometry_order && !e.original && verts[0] > verts[1] {
                    verts.swap(0, 1);
                }
                out.edges.push(verts);
                out.sharp_edge.push(!e.smooth);
                any_sharp |= !e.smooth;
            }
        }
        if !any_sharp {
            out.sharp_edge.clear();
        }
        let any_custom_no = self
            .faces
            .items
            .iter()
            .enumerate()
            .filter(|&(slot, _)| self.faces.alive[slot])
            .any(|(_, f)| {
                let mut l = f.l_first;
                for _ in 0..f.len {
                    if self.loops.items[l as usize].custom_no.is_some() {
                        return true;
                    }
                    l = self.loops.items[l as usize].next;
                }
                false
            });
        let mut corner_normals = Vec::new();
        let mut uv = vec![Vec::new(); self.uv.len()];
        for (slot, f) in self.faces.items.iter().enumerate() {
            if !self.faces.alive[slot] {
                continue;
            }
            let mut l = f.l_first;
            for _ in 0..f.len {
                let lp = &self.loops.items[l as usize];
                out.corner_verts.push(vert_index[lp.v as usize] as i32);
                out.corner_edges.push(edge_index[lp.e as usize] as i32);
                if any_custom_no {
                    corner_normals.push(lp.custom_no.unwrap_or(f.no));
                }
                for (layer, values) in uv.iter_mut().enumerate() {
                    values.push(self.uv[layer][l as usize]);
                }
                l = lp.next;
            }
            out.face_offsets.push(out.corner_verts.len() as i32);
            out.material_indices.push(f.mat);
            out.sharp_face.push(!f.smooth);
        }
        if any_custom_no {
            out.custom_normals = Some(ba_blend::mesh::CustomNormals::Float(
                ba_blend::mesh::MeshDomain::Corner,
                corner_normals,
            ));
        }
        if layers.is_empty() {
            // A generated cage carries only the active map.
            if let Some(values) = uv.pop() {
                out.uvs = values.into();
            }
            return out;
        }
        for (values, &layer) in uv.into_iter().zip(layers) {
            let source = &src.uv_maps[layer];
            if *source.values == *src.uvs {
                out.uvs = values.clone().into();
            }
            out.uv_maps.push(Float2Attribute {
                name: source.name.clone(),
                domain: source.domain,
                values: values.into(),
            });
        }
        out.float2_attributes.clone_from(&out.uv_maps);
        out
    }

    pub fn set_uv(&mut self, layer: usize, l: u32, value: [f32; 2]) {
        let values = &mut self.uv[layer];
        if values.len() <= l as usize {
            values.resize(l as usize + 1, [0.; 2]);
        }
        values[l as usize] = value;
    }

    pub fn vert_create(&mut self, co: V3, example: u32) -> u32 {
        let (no, src) = if example == NIL {
            ([0.; 3], NIL)
        } else {
            let v = &self.verts.items[example as usize];
            (v.no, v.src)
        };
        let slot = self.verts.alloc(Vert {
            co,
            no,
            e: NIL,
            tag: false,
            original: false,
            src,
        });
        for layer in self.point_data.iter_mut().flatten() {
            let value = layer.values.get(example as usize).copied().unwrap_or(layer.default);
            if layer.values.len() <= slot as usize { layer.values.resize(slot as usize + 1, layer.default); }
            layer.values[slot as usize] = value;
        }
        if !self.vert_data.is_empty() {
            let data = self.vert_data.get(example as usize).cloned().unwrap_or_default();
            if slot as usize >= self.vert_data.len() {
                self.vert_data.resize_with(slot as usize + 1, VertData::default);
            }
            self.vert_data[slot as usize] = data;
        }
        slot
    }

    pub fn has_vert_data(&self) -> bool {
        !self.vert_data.is_empty() || self.point_data.iter().any(Option::is_some)
    }

    /// CustomData_bmesh_interp on vertex data: MDeformVert keeps first-seen groups in reverse order.
    pub fn interp_vert_data(&mut self, dest: u32, sources: &[u32], weights: &[f32]) {
        for layer in self.point_data.iter_mut().flatten() {
            let value = layer.values[dest as usize].bmesh_interp(
                sources.iter().zip(weights).map(|(&v,&w)| (layer.values[v as usize], w)));
            layer.values[dest as usize] = value;
        }
        if self.vert_data.is_empty() { return; }
        let mut groups: Vec<(u32, f32)> = Vec::new();
        let mut keys = vec![[0f32; 3]; self.vert_data[dest as usize].keys.len()];
        for (&v, &w) in sources.iter().zip(weights) {
            let data = &self.vert_data[v as usize];
            for &(group, value) in &data.weights {
                let value = value * w;
                if value == 0. { continue; }
                match groups.iter_mut().find(|g| g.0 == group) {
                    Some(g) => g.1 += value,
                    None => groups.push((group, value)),
                }
            }
            for (out, p) in keys.iter_mut().zip(&data.keys) {
                for i in 0..3 { out[i] += p[i] * w; }
            }
        }
        groups.reverse();
        for g in &mut groups { g.1 = g.1.min(1.); }
        self.vert_data[dest as usize] = VertData { weights: groups, keys };
    }

    fn disk_side(&self, e: u32, v: u32) -> usize {
        usize::from(self.edges.items[e as usize].v[1] == v)
    }

    pub fn disk_next(&self, e: u32, v: u32) -> u32 {
        self.edges.items[e as usize].disk[self.disk_side(e, v)][1]
    }

    fn disk_append(&mut self, e: u32, v: u32) {
        let side = self.disk_side(e, v);
        let first = self.verts.items[v as usize].e;
        if first == NIL {
            self.verts.items[v as usize].e = e;
            self.edges.items[e as usize].disk[side] = [e, e];
        } else {
            let first_side = self.disk_side(first, v);
            let last = self.edges.items[first as usize].disk[first_side][0];
            self.edges.items[e as usize].disk[side] = [last, first];
            self.edges.items[first as usize].disk[first_side][0] = e;
            let last_side = self.disk_side(last, v);
            self.edges.items[last as usize].disk[last_side][1] = e;
        }
    }

    fn disk_remove(&mut self, e: u32, v: u32) {
        let side = self.disk_side(e, v);
        let [prev, next] = self.edges.items[e as usize].disk[side];
        let prev_side = self.disk_side(prev, v);
        self.edges.items[prev as usize].disk[prev_side][1] = next;
        let next_side = self.disk_side(next, v);
        self.edges.items[next as usize].disk[next_side][0] = prev;
        if self.verts.items[v as usize].e == e {
            self.verts.items[v as usize].e = if next != e { next } else { NIL };
        }
    }

    pub fn edge_exists(&self, a: u32, b: u32) -> u32 {
        let first = self.verts.items[a as usize].e;
        if first == NIL || self.verts.items[b as usize].e == NIL {
            return NIL;
        }
        let mut e = first;
        loop {
            if self.edges.items[e as usize].v.contains(&b) {
                return e;
            }
            e = self.disk_next(e, a);
            if e == first {
                return NIL;
            }
        }
    }

    pub fn edge_create(&mut self, a: u32, b: u32) -> u32 {
        let e = self.edges.alloc(Edge {
            v: [a, b],
            disk: [[NIL; 2]; 2],
            l: NIL,
            tag: false,
            profile_out: false,
            bevel_kind: 0,
            smooth: true,
            seam: false,
            original: false,
            weight: 0.,
            src: NIL,
        });
        self.disk_append(e, a);
        self.disk_append(e, b);
        e
    }

    fn radial_append(&mut self, e: u32, l: u32) {
        let first = self.edges.items[e as usize].l;
        if first == NIL {
            self.loops.items[l as usize].radial_next = l;
            self.loops.items[l as usize].radial_prev = l;
        } else {
            let next = self.loops.items[first as usize].radial_next;
            self.loops.items[l as usize].radial_prev = first;
            self.loops.items[l as usize].radial_next = next;
            self.loops.items[next as usize].radial_prev = l;
            self.loops.items[first as usize].radial_next = l;
        }
        self.edges.items[e as usize].l = l;
    }

    fn radial_remove(&mut self, e: u32, l: u32) {
        let (next, prev) = {
            let lp = &self.loops.items[l as usize];
            (lp.radial_next, lp.radial_prev)
        };
        if next != l {
            if self.edges.items[e as usize].l == l {
                self.edges.items[e as usize].l = next;
            }
            self.loops.items[next as usize].radial_prev = prev;
            self.loops.items[prev as usize].radial_next = next;
        } else {
            self.edges.items[e as usize].l = NIL;
        }
    }

    /// BM_face_create with one edge per vertex, edge i joining verts i and i + 1.
    pub fn face_create(&mut self, verts: &[u32], edges: &[u32]) -> u32 {
        let f = self.faces.alloc(Face {
            l_first: NIL,
            len: verts.len() as u32,
            no: [0.; 3],
            mat: 0,
            smooth: false,
            index: NIL,
            fkind: 0,
            original: false,
            src: NIL,
        });
        let mut first = NIL;
        let mut last = NIL;
        for (&v, &e) in verts.iter().zip(edges) {
            let l = self.loops.alloc(Loop {
                v,
                e,
                f,
                next: NIL,
                prev: last,
                radial_next: NIL,
                radial_prev: NIL,
                long_tag: false,
                custom_no: None,
            });
            for values in &mut self.uv {
                if values.len() <= l as usize {
                    values.resize(l as usize + 1, [0.; 2]);
                }
                values[l as usize] = [0.; 2];
            }
            for layer in &mut self.corner_data { layer.set(l, layer.default); }
            self.radial_append(e, l);
            if first == NIL {
                first = l;
            } else {
                self.loops.items[last as usize].next = l;
            }
            last = l;
        }
        self.loops.items[first as usize].prev = last;
        self.loops.items[last as usize].next = first;
        self.faces.items[f as usize].l_first = first;
        f
    }

    /// BM_face_create_verts with create_edges: missing edges are made from
    /// the pair before each vertex, starting with the closing edge.
    pub fn face_create_verts(&mut self, verts: &[u32]) -> u32 {
        let len = verts.len();
        let mut edges = vec![NIL; len];
        for i in 0..len {
            let (from, to) = if self.geometry_order {
                (i, (i + 1) % len)
            } else {
                ((i + len - 1) % len, i)
            };
            let (a, b) = (verts[from], verts[to]);
            let mut e = self.edge_exists(a, b);
            if e == NIL {
                e = self.edge_create(a, b);
            }
            edges[from] = e;
        }
        self.face_create(verts, &edges)
    }

    /// BM_face_split through bmesh_kernel_split_face_make_edge: a new edge
    /// between the verts of two loops of f; returns the new face and its
    /// loop on that edge.
    pub fn face_split(&mut self, f: u32, l_v1: u32, l_v2: u32) -> (u32, u32) {
        let v1 = self.loops.items[l_v1 as usize].v;
        let v2 = self.loops.items[l_v2 as usize].v;
        let e = self.edge_create(v1, v2);
        let mut face = self.faces.items[f as usize].clone();
        face.l_first = NIL;
        face.len = 0;
        face.index = NIL;
        face.original = false;
        let f2 = self.faces.alloc(face);
        let make = |bm: &mut Self, v: u32, face: u32, example: u32| {
            let l = bm.loops.alloc(Loop {
                v,
                e,
                f: face,
                next: NIL,
                prev: NIL,
                radial_next: NIL,
                radial_prev: NIL,
                long_tag: false,
                custom_no: None,
            });
            for layer in 0..bm.uv.len() {
                let value = bm.uv[layer][example as usize];
                bm.set_uv(layer, l, value);
            }
            for layer in &mut bm.corner_data {
                let value = layer.values[example as usize];
                layer.set(l, value);
            }
            l
        };
        let l_f1 = make(self, v2, f, l_v2);
        let l_f2 = make(self, v1, f2, l_v1);
        let prev2 = self.loops.items[l_v2 as usize].prev;
        let prev1 = self.loops.items[l_v1 as usize].prev;
        self.loops.items[l_f1 as usize].prev = prev2;
        self.loops.items[l_f2 as usize].prev = prev1;
        self.loops.items[prev2 as usize].next = l_f1;
        self.loops.items[prev1 as usize].next = l_f2;
        self.loops.items[l_f1 as usize].next = l_v1;
        self.loops.items[l_f2 as usize].next = l_v2;
        self.loops.items[l_v1 as usize].prev = l_f1;
        self.loops.items[l_v2 as usize].prev = l_f2;
        let old_first = self.faces.items[f as usize].l_first;
        let mut first_loop_f1 = false;
        let mut l = l_f1;
        loop {
            first_loop_f1 |= l == old_first;
            l = self.loops.items[l as usize].next;
            if l == l_f1 {
                break;
            }
        }
        let first = &self.loops.items[old_first as usize];
        if first_loop_f1 {
            self.faces.items[f2 as usize].l_first = if first.prev == l_f1 {
                self.loops.items[l_f2 as usize].prev
            } else if first.next == l_f1 {
                self.loops.items[l_f2 as usize].next
            } else {
                l_f2
            };
        } else {
            self.faces.items[f2 as usize].l_first = old_first;
            self.faces.items[f as usize].l_first = if first.prev == l_f2 {
                self.loops.items[l_f1 as usize].prev
            } else if first.next == l_f2 {
                self.loops.items[l_f1 as usize].next
            } else {
                l_f1
            };
        }
        for (face, start) in [(f2, l_f2), (f, l_f1)] {
            let mut len = 0;
            let mut l = start;
            loop {
                self.loops.items[l as usize].f = face;
                len += 1;
                l = self.loops.items[l as usize].next;
                if l == start {
                    break;
                }
            }
            self.faces.items[face as usize].len = len;
        }
        self.radial_append(e, l_f1);
        self.radial_append(e, l_f2);
        (f2, l_f2)
    }

    pub fn face_kill(&mut self, f: u32) {
        let first = self.faces.items[f as usize].l_first;
        let mut l = first;
        loop {
            let (next, e) = {
                let lp = &self.loops.items[l as usize];
                (lp.next, lp.e)
            };
            self.radial_remove(e, l);
            self.loops.release(l);
            l = next;
            if l == first {
                break;
            }
        }
        self.faces.release(f);
    }

    pub fn edge_kill(&mut self, e: u32) {
        while self.edges.items[e as usize].l != NIL {
            let f = self.loops.items[self.edges.items[e as usize].l as usize].f;
            self.face_kill(f);
        }
        let [a, b] = self.edges.items[e as usize].v;
        self.disk_remove(e, a);
        self.disk_remove(e, b);
        self.edges.release(e);
    }

    pub fn vert_kill(&mut self, v: u32) {
        while self.verts.items[v as usize].e != NIL {
            self.edge_kill(self.verts.items[v as usize].e);
        }
        self.verts.release(v);
    }

    pub fn edge_other_vert(&self, e: u32, v: u32) -> u32 {
        let [a, b] = self.edges.items[e as usize].v;
        if a == v { b } else { a }
    }

    /// BM_EDGES_OF_VERT.
    pub fn edges_of_vert(&self, v: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let first = self.verts.items[v as usize].e;
        if first == NIL {
            return out;
        }
        let mut e = first;
        loop {
            out.push(e);
            e = self.disk_next(e, v);
            if e == first {
                return out;
            }
        }
    }

    /// BM_LOOPS_OF_EDGE and, through each loop's face, BM_FACES_OF_EDGE.
    pub fn loops_of_edge(&self, e: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let first = self.edges.items[e as usize].l;
        if first == NIL {
            return out;
        }
        let mut l = first;
        loop {
            out.push(l);
            l = self.loops.items[l as usize].radial_next;
            if l == first {
                return out;
            }
        }
    }

    /// BM_LOOPS_OF_VERT: the disk cycle from the first edge whose face loop
    /// starts at v, each edge's radial loops that start at v.
    pub fn loops_of_vert(&self, v: u32) -> Vec<u32> {
        let disk = self.edges_of_vert(v);
        let Some(&with_face) = disk
            .iter()
            .find(|&&e| self.edges.items[e as usize].l != NIL)
        else {
            return Vec::new();
        };
        // bmesh_disk_faceloop_find_first: the walk around the first edge
        // starts at this loop, around the others at their own first loop.
        let l = self.edges.items[with_face as usize].l;
        let l_first = if self.loops.items[l as usize].v == v {
            l
        } else {
            self.loops.items[l as usize].next
        };
        let first = self.loops.items[l_first as usize].e;
        let start = disk.iter().position(|&e| e == first).unwrap_or(0);
        let mut out = Vec::new();
        for i in 0..disk.len() {
            let e = disk[(start + i) % disk.len()];
            let begin = if i == 0 {
                l_first
            } else {
                self.edges.items[e as usize].l
            };
            let mut l = begin;
            while l != NIL {
                if self.loops.items[l as usize].v == v {
                    out.push(l);
                }
                l = self.loops.items[l as usize].radial_next;
                if l == begin {
                    break;
                }
            }
        }
        out
    }

    pub fn loops_of_face(&self, f: u32) -> Vec<u32> {
        let face = &self.faces.items[f as usize];
        let mut out = Vec::with_capacity(face.len as usize);
        let mut l = face.l_first;
        for _ in 0..face.len {
            out.push(l);
            l = self.loops.items[l as usize].next;
        }
        out
    }

    pub fn edge_face_count(&self, e: u32) -> usize {
        let first = self.edges.items[e as usize].l;
        let (mut l, mut count) = (first, 0);
        while l != NIL {
            count += 1;
            l = self.loops.items[l as usize].radial_next;
            if l == first {
                break;
            }
        }
        count
    }

    /// BM_face_vert_share_loop.
    pub fn face_vert_share_loop(&self, f: u32, v: u32) -> u32 {
        self.loops_of_face(f)
            .into_iter()
            .find(|&l| self.loops.items[l as usize].v == v)
            .unwrap_or(NIL)
    }

    /// BM_face_edge_share_loop.
    pub fn face_edge_share_loop(&self, f: u32, e: u32) -> u32 {
        let first = self.edges.items[e as usize].l;
        let mut l = first;
        while l != NIL {
            if self.loops.items[l as usize].f == f {
                return l;
            }
            l = self.loops.items[l as usize].radial_next;
            if l == first {
                break;
            }
        }
        NIL
    }
}

//! The neighbourhood of an edit as a mesh of its own.
//!
//! It holds every selected element, the faces around their vertices and around those
//! faces' vertices, and the edges there, each numbered in stored order. The kernels
//! run on it as they would on the whole mesh, because what they reach from the
//! selection is all present and keeps its relative order.

use super::*;
use crate::bmesh::{self, Corner, EditSelection, Face};
use crate::bmesh::attrs::{AttrElem, CornerDomainAttr, DomainAttr, EdgeDomainAttr, ROW_TRACE};

/// Corners of the marker triangle that follows the neighbourhood, so that what a
/// kernel appends is told apart from what it keeps or splits in place.
const MARKER: [Vec3; 3] = [Vec3::new(1.0e9, 0., 0.), Vec3::new(0., 1.0e9, 0.), Vec3::new(0., 0., 1.0e9)];

/// What the kernel started from, to write only what it changed.
pub(super) struct Before {
    pub flags: [Vec<i32>; 3],
    pub hidden: [Vec<i32>; 3],
    pub history: Vec<[usize; 2]>,
    pub active_face: Option<usize>,
    /// Stored endpoint rows of each edge and vertex rows of each face.
    pub edges: Vec<[u32; 2]>,
    pub faces: Vec<Vec<u32>>,
    pub weights: Option<Vec<Vec<(u32, f32)>>>,
}

pub struct MeshPatch {
    pub(super) object: Handle,
    pub(super) mesh: Handle,
    pub(super) columns: Columns,
    pub(super) live: LiveMesh,
    /// A kernel that replaces the whole selection may read a smaller set of seeds.
    pub(super) replace_selection: bool,
    /// Stored rows of the neighbourhood's vertices, edges and faces, ascending.
    pub(super) rows: [Vec<u32>; 3],
    pub(super) before: Before,
    input: Option<(bmesh::Mesh, EditSelection)>,
}

impl MeshPatch {
    /// Full edit-mode ratio basis and triangle count for a local weighted collapse.
    pub fn decimate_totals(&self) -> Option<[usize; 2]> {
        let [_, _, faces, corners] = self.columns.counts;
        if self.rows[2].len() == faces { return None; }
        let offsets = super::surface::dense::<u32>(&self.columns.offsets)?;
        let triangles = corners.checked_sub(faces.checked_mul(2)?)?;
        let basis = offsets.windows(2).map(|span| {
            let n = (span[1] - span[0]) as usize;
            if n > 4 { n - 2 } else { 1 }
        }).sum();
        Some([basis, triangles])
    }

    /// The neighbourhood and its selection, numbered in the order of the stored rows.
    pub fn take_input(&mut self) -> (bmesh::Mesh, EditSelection) {
        self.input.take().unwrap_or_default()
    }

    /// The number in the neighbourhood of a stored vertex, edge or face.
    pub fn local(&self, domain: usize, row: usize) -> Option<usize> {
        self.rows[domain].binary_search(&u32::try_from(row).ok()?).ok()
    }

    pub(super) fn preserve_active_face(&mut self, row: Option<usize>) {
        let active = row.and_then(|i| self.local(2, i));
        if let Some((_, state)) = &mut self.input { state.active_face = active; }
        self.before.active_face = active;
    }
}

fn ascending(rows: &mut Vec<u32>) {
    rows.sort_unstable();
    rows.dedup();
}

impl NativeEngine {
    /// Read the neighbourhood of the selection and of the `extra` vertices, edges and
    /// faces. `None` when the mesh needs the whole-mesh path: storage a row edit
    /// cannot carry, or a neighbourhood that is most of the mesh.
    pub fn mesh_patch(&mut self, h: Handle, extra: [&[usize]; 3]) -> Result<Option<MeshPatch>> {
        self.mesh_patch_with_seeds(h, extra, false)
    }

    /// Edit the neighbourhood of explicitly chosen rows, replacing selection
    /// beyond that neighbourhood rather than using it as geometry input.
    pub(super) fn mesh_patch_with_seeds(
        &mut self, h: Handle, extra: [&[usize]; 3], replace_selection: bool,
    ) -> Result<Option<MeshPatch>> {
        let mesh = self.mesh_target_write(h)?;
        let Some(columns) = Columns::load(self, mesh)? else { return Ok(None) };
        let mut live = self.take_live_mesh(mesh);
        let Some((rows, history, active_face)) =
            self.mesh_neighbourhood(mesh, &columns, &mut live, extra, replace_selection)? else {
            self.keep_live_mesh(mesh, live);
            return Ok(None);
        };
        let [verts, edges, faces] = &rows;
        let local = |row: usize| {
            verts.binary_search(&(row as u32))
                .map_err(|_| ShimError::invalid("mesh edge or corner outside its neighbourhood"))
        };
        let mut out = bmesh::Mesh::default();
        for &v in verts {
            out.positions.push(Vec3::from_array(columns.point(v as usize)?));
        }
        let mut stored_edges = Vec::with_capacity(edges.len());
        for &e in edges {
            let [a, b] = columns.edge(e as usize)?;
            stored_edges.push([a as u32, b as u32]);
            out.edges.push([local(a)?, local(b)?]);
        }
        let materials = columns.find("material_index", DOMAIN_FACE).filter(|layer| layer.kind == DT_INT32);
        let sharp = columns.find("sharp_face", DOMAIN_FACE).filter(|layer| layer.kind == DT_BOOL);
        let uv = columns.uv.map(|i| &columns.layers[i]);
        let mut stored_faces = Vec::with_capacity(faces.len());
        let mut spans = Vec::with_capacity(faces.len());
        for &f in faces {
            let span = columns.span(f as usize)?;
            let mut corners = Vec::with_capacity(span.len());
            for c in span.clone() {
                let uv = match uv {
                    Some(layer) => match layer.element(c)? {
                        AttrElem::Float2(uv) => Vec2::from_array(uv),
                        _ => Vec2::ZERO,
                    },
                    None => Vec2::ZERO,
                };
                corners.push(Corner { vertex: local(columns.corner_vertex(c)?)?, uv });
            }
            let material = materials.map_or(Ok(0), |layer| layer.int(f as usize))?;
            let Ok(material) = u32::try_from(material) else {
                self.keep_live_mesh(mesh, live);
                return Ok(None);
            };
            out.faces.push(Face { corners, material, smooth: !sharp.is_some_and(|layer| layer.is_set(f as usize)) });
            stored_faces.push(columns.face_vertices(f as usize)?);
            spans.push(span);
        }
        for (i, layer) in columns.layers.iter().enumerate() {
            let builtin = matches!((layer.name.as_str(), layer.domain, layer.kind),
                ("material_index", DOMAIN_FACE, DT_INT32) | ("sharp_face", DOMAIN_FACE, DT_BOOL));
            if layer.transient || builtin || Some(i) == columns.uv {
                continue;
            }
            let name = layer.name.clone();
            let data_type = layer.kind;
            let elements = |rows: &[u32]| rows.iter().map(|&row| layer.element(row as usize)).collect::<Result<Vec<_>>>();
            match layer.domain {
                DOMAIN_POINT => out.attrs.point_attrs.push(DomainAttr { name, data_type, values: elements(verts)? }),
                DOMAIN_EDGE => {
                    let values = out.edges.iter().zip(elements(edges)?)
                        .map(|(&[a, b], value)| ([a.min(b), a.max(b)], value)).collect();
                    out.attrs.edge_attrs.push(EdgeDomainAttr { name, data_type, default: layer.default_value(), values });
                }
                DOMAIN_FACE => out.attrs.face_attrs.push(DomainAttr { name, data_type, values: elements(faces)? }),
                _ => {
                    let values = spans.iter()
                        .map(|span| span.clone().map(|c| layer.element(c)).collect::<Result<Vec<_>>>())
                        .collect::<Result<Vec<_>>>()?;
                    out.attrs.corner_attrs.push(CornerDomainAttr { name, data_type, default: layer.default_value(), values });
                }
            }
        }
        let record = self.value(mesh)?;
        let weighted = record.ptr("dvert") != 0 || record.ptr("vdata.layers") != 0
            || record.ptr("vert_data.layers") != 0 || record.list("vertex_group_names").next().is_some();
        let weights = if weighted {
            out.attrs.vertex_group_names = record.list("vertex_group_names")
                .map(|group| group.string("name").to_owned()).collect();
            let ids: Vec<i32> = verts.iter().map(|&v| v as i32).collect();
            out.attrs.vertex_weights = self.mesh_weight_rows(mesh, &ids)?;
            Some(out.attrs.vertex_weights.clone())
        } else {
            None
        };
        let flags = |names: [&str; 3]| -> [Vec<i32>; 3] {
            std::array::from_fn(|domain| {
                let layer = columns.find(names[domain], domain as i8);
                rows[domain].iter()
                    .map(|&row| i32::from(layer.is_some_and(|layer| layer.is_set(row as usize))))
                    .collect()
            })
        };
        let number = |domain: usize, row: usize| rows[domain].binary_search(&(row as u32)).ok();
        let mut selection = EditSelection {
            flags: flags([".select_vert", ".select_edge", ".select_poly"]),
            hidden: flags([".hide_vert", ".hide_edge", ".hide_poly"]),
            history: history.iter().filter_map(|&[d, i]| Some([d, number(d, i)?])).collect(),
            active_face: active_face.and_then(|face| number(2, face)),
        };
        selection.validate_history();
        let before = Before {
            flags: selection.flags.clone(),
            hidden: selection.hidden.clone(),
            history: selection.history.clone(),
            active_face: selection.active_face,
            edges: stored_edges,
            faces: stored_faces,
            weights,
        };
        mark(&mut out, &mut selection);
        Ok(Some(MeshPatch {
            object: h,
            mesh,
            columns,
            live,
            replace_selection,
            rows,
            before,
            input: Some((out, selection)),
        }))
    }

    /// The faces a ring walk from `edge` can reach: those around it, and across every
    /// quad the ones around the opposite edge. `None` as for [`Self::mesh_patch`].
    pub fn mesh_ring_faces(&mut self, h: Handle, edge: usize) -> Result<Option<Vec<usize>>> {
        let mesh = self.mesh_target_write(h)?;
        let Some(columns) = Columns::load(self, mesh)? else { return Ok(None) };
        let [_, edge_count, _, _] = columns.counts;
        if edge >= edge_count {
            return Ok(None);
        }
        let mut live = self.take_live_mesh(mesh);
        if live.topology.is_none() {
            live.topology = Topology::build(&columns);
        }
        let Some(topology) = &live.topology else {
            self.keep_live_mesh(mesh, live);
            return Ok(None);
        };
        let mut faces = Vec::new();
        let mut seen_faces = rustc_hash::FxHashSet::default();
        let mut seen_edges = rustc_hash::FxHashSet::default();
        let mut queue = vec![edge];
        seen_edges.insert(edge);
        while let Some(edge) = queue.pop() {
            let [vertex, _] = columns.edge(edge)?;
            for &face in topology.faces.row(vertex as u32) {
                let span = columns.span(face as usize)?;
                let mut at = None;
                for c in span.clone() {
                    if columns.corner_edge(c)? == edge {
                        at = Some(c);
                        break;
                    }
                }
                let Some(at) = at else { continue };
                if seen_faces.insert(face) {
                    faces.push(face as usize);
                }
                if span.len() == 4 {
                    let across = columns.corner_edge(span.start + (at - span.start + 2) % 4)?;
                    if seen_edges.insert(across) {
                        queue.push(across);
                    }
                }
            }
        }
        self.keep_live_mesh(mesh, live);
        Ok(Some(faces))
    }


    /// Return the live mesh of a neighbourhood that was not edited.
    pub fn mesh_patch_release(&mut self, patch: MeshPatch) {
        self.keep_live_mesh(patch.mesh, patch.live);
    }

    /// The rows of the neighbourhood, with the selection history and active face.
    #[allow(clippy::type_complexity)]
    fn mesh_neighbourhood(
        &self, mesh: Handle, columns: &Columns, live: &mut LiveMesh, extra: [&[usize]; 3],
        replace_selection: bool,
    ) -> Result<Option<([Vec<u32>; 3], Vec<[usize; 2]>, Option<usize>)>> {
        let [vertex_count, edge_count, face_count, _] = columns.counts;
        let budget = (face_count.max(vertex_count) / 4).max(4096);
        let record = self.value(mesh)?;
        let history: Vec<[usize; 2]> = if replace_selection {
            Vec::new()
        } else {
            record.array("mselect").take(record.int("totselect").max(0) as usize)
                .filter_map(|m| Some([usize::try_from(m.int("type")).ok()?, usize::try_from(m.int("index")).ok()?]))
                .filter(|&[d, i]| d < 3 && i < [vertex_count, edge_count, face_count][d])
                .collect()
        };
        let active_face = if replace_selection { None } else {
            self.mesh_active_face(mesh)?.filter(|&face| face < face_count)
        };
        let empty = [vec![], vec![], vec![]];
        let flagged = if replace_selection { &empty } else { live.flagged(columns) };
        if flagged.iter().map(Vec::len).sum::<usize>() > budget * 4 {
            return Ok(None);
        }
        let mut seeds = flagged[0].clone();
        let mut edge_seeds: Vec<usize> = flagged[1].iter().map(|&e| e as usize).chain(extra[1].iter().copied()).collect();
        let mut face_seeds: Vec<usize> = flagged[2].iter().map(|&f| f as usize).chain(extra[2].iter().copied())
            .chain(active_face).collect();
        for &[d, i] in &history {
            match d {
                0 => seeds.push(i as u32),
                1 => edge_seeds.push(i),
                _ => face_seeds.push(i),
            }
        }
        for &v in extra[0] {
            if v >= vertex_count {
                return Ok(None);
            }
            seeds.push(v as u32);
        }
        for e in edge_seeds {
            if e >= edge_count {
                return Ok(None);
            }
            seeds.extend(columns.edge(e)?.map(|v| v as u32));
        }
        for f in face_seeds {
            if f >= face_count {
                return Ok(None);
            }
            seeds.extend(columns.face_vertices(f)?);
        }
        ascending(&mut seeds);
        if seeds.len() > budget {
            return Ok(None);
        }
        if live.topology.is_none() {
            live.topology = Topology::build(columns);
        }
        let Some(topology) = &live.topology else { return Ok(None) };
        let mut around: Vec<u32> = seeds.iter().flat_map(|&v| topology.faces.row(v)).copied().collect();
        ascending(&mut around);
        let mut verts = seeds;
        for &f in &around {
            verts.extend(columns.face_vertices(f as usize)?);
        }
        ascending(&mut verts);
        let mut faces: Vec<u32> = verts.iter().flat_map(|&v| topology.faces.row(v)).copied().collect();
        ascending(&mut faces);
        if faces.len() > budget {
            return Ok(None);
        }
        let mut edges: Vec<u32> = verts.iter().flat_map(|&v| topology.edges.row(v)).copied().collect();
        for &f in &faces {
            for c in columns.span(f as usize)? {
                edges.push(columns.corner_edge(c)? as u32);
            }
        }
        ascending(&mut edges);
        for &e in &edges {
            verts.extend(columns.edge(e as usize)?.map(|v| v as u32));
        }
        for &f in &faces {
            verts.extend(columns.face_vertices(f as usize)?);
        }
        ascending(&mut verts);
        Ok(Some(([verts, edges, faces], history, active_face)))
    }
}

/// Number every element in a layer the kernels carry and append the marker triangle.
fn mark(mesh: &mut bmesh::Mesh, selection: &mut EditSelection) {
    let [verts, edges, faces] = [mesh.positions.len(), mesh.edges.len(), mesh.faces.len()];
    let numbers = |count: usize| (0..count).map(|i| AttrElem::Int(i as i32)).collect::<Vec<_>>();
    mesh.attrs.point_attrs.push(DomainAttr { name: ROW_TRACE.into(), data_type: DT_INT32, values: numbers(verts) });
    mesh.attrs.face_attrs.push(DomainAttr { name: ROW_TRACE.into(), data_type: DT_INT32, values: numbers(faces) });
    mesh.attrs.edge_attrs.push(EdgeDomainAttr {
        name: ROW_TRACE.into(),
        data_type: DT_INT32,
        default: AttrElem::Int(-1),
        values: mesh.edges.iter().zip(numbers(edges))
            .map(|(&[a, b], number)| ([a.min(b), a.max(b)], number)).collect(),
    });
    for (k, corner) in MARKER.into_iter().enumerate() {
        mesh.positions.push(corner);
        mesh.attrs.push_vert_default();
        if let Some(number) = mesh.attrs.point_attrs.last_mut().and_then(|a| a.values.last_mut()) {
            *number = AttrElem::Int((verts + k) as i32);
        }
    }
    mesh.edges.extend([[verts, verts + 1], [verts + 1, verts + 2], [verts + 2, verts]]);
    let mut values = mesh.attrs.default_face();
    if let Some(number) = values.last_mut() {
        *number = AttrElem::Int(faces as i32);
    }
    let corners = vec![mesh.attrs.default_corner(); 3];
    mesh.attrs.push_face(&values, &corners);
    mesh.faces.push(Face::new([verts, verts + 1, verts + 2]));
    for domain in [&mut selection.flags, &mut selection.hidden] {
        domain[0].extend([0; 3]);
        domain[1].extend([0; 3]);
        domain[2].push(0);
    }
}

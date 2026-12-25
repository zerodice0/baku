//! Local polygon edits read a face-sized neighborhood and write flat columns.

use super::*;
use crate::bmesh::{Corner, EditSelection, Face, Mesh, LIMIT};

mod bevel;
mod delete;
mod layers;
mod separate;

use layers::Layers;

/// Give a test mesh every kind of layer a local edit must carry: two UV maps,
/// colors, edge and face data, two material slots and vertex groups.
#[cfg(test)]
pub(super) fn add_test_layers(engine: &mut NativeEngine, object: Handle) -> Result<()> {
    use crate::dom::{MeshAttributeDomain as Domain, MeshAttributeType as Ty, MeshAttributeValues as Values};
    let mesh = engine.mesh_target_write(object)?;
    let count = |engine: &NativeEngine, name| engine.mesh_collection_len(mesh, name);
    let [nv, ne, nf, nc] = [count(engine, "vertices")?, count(engine, "edges")?, count(engine, "polygons")?, count(engine, "loops")?];
    let ramp = |n: usize, step: f32| (0..n).map(|i| i as f32 * step).collect::<Vec<_>>();
    for (name, step) in [("UVMap", 0.03125), ("Second", 0.0625)] {
        engine.mesh_attribute_set(mesh, name, Domain::Corner, Ty::Float2, Values::Floats(&ramp(nc * 2, step)))?;
    }
    engine.mesh_attribute_set(mesh, "Paint", Domain::Corner, Ty::FloatColor, Values::Floats(&ramp(nc * 4, 0.015625)))?;
    engine.mesh_attribute_set(mesh, "Tint", Domain::Point, Ty::FloatColor, Values::Floats(&ramp(nv * 4, 0.0078125)))?;
    let ints: Vec<i32> = (0..ne.max(nf)).map(|i| i as i32 + 1).collect();
    engine.mesh_attribute_set(mesh, "edge_tag", Domain::Edge, Ty::Int, Values::Ints(&ints[..ne]))?;
    engine.mesh_attribute_set(mesh, "face_tag", Domain::Face, Ty::Int, Values::Ints(&ints[..nf]))?;
    for _ in 0..2 {
        engine.append_empty_material_slot(object)?;
    }
    let materials: Vec<i32> = (0..nf).map(|i| (i % 2) as i32 ^ 1).collect();
    engine.mesh_attribute_set(mesh, "material_index", Domain::Face, Ty::Int, Values::Ints(&materials))?;
    let ids: Vec<i32> = (0..nv as i32).collect();
    let weights: Vec<f32> = ids.iter().map(|&i| ((i + 1) as f32 * 0.0625).min(1.)).collect();
    engine.vertex_groups_assign_batch(object, &[
        ("All".into(), ids.clone(), weights.clone()),
        ("Even".into(), ids.iter().copied().step_by(2).collect(), weights.iter().copied().step_by(2).collect()),
    ])?;
    Ok(())
}

#[cfg(test)]
pub(super) fn column_bytes(engine: &NativeEngine, object: Handle) -> Result<Vec<(String, Vec<u8>)>> {
    let mesh = engine.mesh_target_read(object)?;
    let value = engine.value(mesh)?;
    let doc = engine.document();
    let schema = require_modern_mesh(doc, value)?;
    let payload = |old| doc.shared_local_payload(mesh.old(), old)
        .map(|p| p.chunks().flatten().copied().collect()).unwrap_or_default();
    let mut columns: Vec<_> = inspect_attrs(doc, value, &schema)?.attrs.into_iter()
        .map(|a| (a.name, payload(a.values_ptr))).collect();
    columns.push(("poly_offset_indices".into(), payload(value.ptr("poly_offset_indices"))));
    columns.push(("mselect".into(), payload(value.ptr("mselect"))));
    Ok(columns)
}

const COUNT_FIELDS: [[&str; 4]; 2] = [
    ["totvert", "totedge", "totpoly", "totloop"],
    ["verts_num", "edges_num", "faces_num", "corners_num"],
];

struct DenseColumns<'a> {
    doc: &'a Blend<'a>,
    mesh: Value<'a>,
    schema: AttrSchema,
    inspect: Inspect,
    counts: [usize; 4],
}

impl<'a> DenseColumns<'a> {
    fn open(engine: &'a NativeEngine, mesh: Handle) -> Result<Option<Self>> {
        let doc = engine.document();
        let mesh = engine.value(mesh)?;
        if cfg!(target_endian = "big") || mesh.header().endian != Endian::Little || mesh.ptr("key") != 0 {
            return Ok(None);
        }
        let Ok(schema) = require_modern_mesh(doc, mesh) else { return Ok(None); };
        let inspect = inspect_attrs(doc, mesh, &schema)?;
        if inspect.attrs.iter().any(|a| !a.known || !(DOMAIN_POINT..=DOMAIN_CORNER).contains(&a.domain)) {
            return Ok(None);
        }
        let counts = std::array::from_fn(|i| {
            mesh.int(COUNT_FIELDS[0][i]).max(mesh.int(COUNT_FIELDS[1][i])).max(0) as usize
        });
        if counts[0] > LIMIT || counts[1] > LIMIT * 3 || counts[2] > LIMIT || counts[3] > i32::MAX as usize {
            return Ok(None);
        }
        Ok(Some(Self { doc, mesh, schema, inspect, counts }))
    }

    fn has_weights(&self) -> bool {
        self.mesh.ptr("dvert") != 0
            || self.mesh.ptr("vdata.layers") != 0
            || self.mesh.ptr("vert_data.layers") != 0
            || self.mesh.list("vertex_group_names").next().is_some()
    }

    fn plain(&self) -> bool {
        let uv = &self.inspect.uv;
        !self.has_weights()
            && [uv.active, uv.default, uv.stencil, uv.clone].into_iter().all(|p| p == 0)
            && self.inspect.attrs.iter().all(|a| !a.is_single && (a.is_core()
                || is_transient_selection(a) || layers::face_builtin(a)))
    }

    /// `bounded_rows` is true when every appended position is in the range the
    /// renderer accepts without rechecking, and every appended value lowering
    /// checks (primary UVs, custom normals) is finite.
    #[allow(clippy::too_many_arguments)]
    fn plan_with_layers(
        self, engine: &NativeEngine, mut attrs: Vec<OutAttr>, extra: Vec<OutAttr>,
        counts: [usize; 4], poly_data: Option<ColumnBytes>, primary_uv: Option<OutAttr>, bounded_rows: bool,
    ) -> Result<RewritePlan> {
        if self.plain() {
            attrs.extend(extra);
            return self.plan(attrs, counts, poly_data, bounded_rows);
        }
        require_rewritable_mesh(self.mesh, counts, true)?;
        let uv_name = rewrite_uv_name(self.mesh, &self.inspect, primary_uv.is_some());
        if let Some(uv) = primary_uv { attrs.insert(4, uv); }
        let extra_start = attrs.len();
        attrs.extend(extra);
        let history = self.mesh.ptr("mselect");
        let mut plan = engine.finish_geometry_plan(self.mesh, self.schema, self.inspect, GeometryColumns {
            attrs, extra_start, counts, poly_data, uv_name, sharp_edge: false, bounded_positions: false,
        }, false)?;
        if history != 0 && !plan.delete_addrs.contains(&history) {
            plan.delete_addrs.push(history);
        }
        // Retained rows come from the validated revision; colors, weights and
        // other data layers cannot make the render mesh invalid.
        plan.topology_proof = Some(if bounded_rows && counts[3] - 2 * counts[2] <= i32::MAX as usize / 3 {
            super::super::MeshTopologyProof::Local
        } else {
            super::super::MeshTopologyProof::Inspect
        });
        Ok(plan)
    }

    fn attr(&self, name: &str, domain: i8, width: usize) -> Option<BlockPayload> {
        let count = self.counts[domain as usize];
        let attr = self.inspect.attrs.iter().find(|a| a.name == name && a.domain == domain)?;
        if attr.array_size != count as i64 { return None; }
        self.payload(attr.values_ptr, count * width)
    }

    fn optional_attr(&self, name: &str, domain: i8, width: usize) -> Option<Option<BlockPayload>> {
        if self.inspect.attrs.iter().any(|a| a.name == name && a.domain == domain) {
            Some(Some(self.attr(name, domain, width)?))
        } else {
            Some(None)
        }
    }

    fn payload(&self, address: u64, len: usize) -> Option<BlockPayload> {
        let block = self.mesh.local_block_meta(address)?;
        if block.sdna != 0 || block.count != 1 { return None; }
        let raw = self.doc.shared_local_payload(self.mesh.old(), address)?;
        (raw.len() == len.next_multiple_of(4)).then(|| raw.slice(0..len)).flatten()
    }

    fn single_face(&self) -> Option<usize> {
        let flags = self.attr(".select_poly", DOMAIN_FACE, 1)?;
        let mut first = None;
        let mut start = 0;
        for chunk in flags.chunks() {
            for (i, &flag) in chunk.iter().enumerate() {
                if flag != 0 && first.replace(start + i).is_some() { return None; }
            }
            start += chunk.len();
        }
        first
    }

    fn plan(self, attrs: Vec<OutAttr>, counts: [usize; 4], poly_data: Option<ColumnBytes>, bounded_rows: bool) -> Result<RewritePlan> {
        require_rewritable_mesh(self.mesh, counts, false)?;
        let mesh_sdna = self.doc.dna().find("Mesh").ok_or_else(|| ShimError::invalid("missing Mesh schema"))?;
        let fields = COUNT_FIELDS.into_iter().flatten().zip(counts.into_iter().cycle())
            .filter(|&(name, _)| self.doc.dna().field(mesh_sdna, name).is_some())
            .map(|(name, value)| (name, value as i64)).collect();
        let mut seen = HashSet::new();
        let delete_addrs = self.inspect.attrs.iter().flat_map(OldAttr::refs).chain([
            self.inspect.array_old, self.mesh.ptr("poly_offset_indices"), self.mesh.ptr("mselect"),
        ]).filter(|&old| old != 0 && self.mesh.has_local_block(old) && seen.insert(old)).collect();
        let proof = if bounded_rows && counts[3] - 2 * counts[2] <= i32::MAX as usize / 3
            && attrs.iter().all(is_proven_render_column)
        {
            super::super::MeshTopologyProof::Local
        } else {
            super::super::MeshTopologyProof::Inspect
        };
        Ok(RewritePlan {
            owner: self.mesh.old(), schema: self.schema, attrs, delete_addrs, counts: fields,
            poly_data, topology_proof: Some(proof), uv: UvPlan::Unchanged, uv_fields: [false; 4],
        })
    }
}

fn number_rows<const N: usize>(bytes: &[u8]) -> impl Iterator<Item = [i32; N]> + '_ {
    bytes.chunks_exact(N * 4).map(|r| std::array::from_fn(|i| {
        i32::from_le_bytes(r[i * 4..i * 4 + 4].try_into().unwrap())
    }))
}

fn compact(i: i32, removed: &[i32]) -> i32 {
    if removed.last().is_some_and(|&last| i > last) {
        return i - removed.len() as i32;
    }
    i - removed.partition_point(|&r| r < i) as i32
}

fn row<const N: usize>(payload: &BlockPayload, at: usize) -> Option<[u8; N]> {
    let mut out = [0; N];
    payload.read_at(at.checked_mul(N)?, &mut out)?;
    Some(out)
}

fn ints<const N: usize, const BYTES: usize>(payload: &BlockPayload, at: usize) -> Option<[i32; N]> {
    let raw = row::<BYTES>(payload, at)?;
    Some(std::array::from_fn(|i| i32::from_le_bytes(raw[4*i..4*i+4].try_into().unwrap())))
}

fn payload_copy(base: BlockPayload, changed: Option<(usize, &[u8])>, suffix: &[u8]) -> ColumnBytes {
    if suffix.is_empty() && changed.is_none() && base.len().is_multiple_of(4) {
        return ColumnBytes::Shared(base);
    }
    let mut out = Vec::with_capacity((base.len() + suffix.len()).next_multiple_of(4));
    for chunk in base.chunks() { out.extend_from_slice(chunk); }
    if let Some((at, data)) = changed { out[at..at + data.len()].copy_from_slice(data); }
    out.extend_from_slice(suffix);
    out.into()
}

fn attribute(name: &str, data_type: i16, domain: i8, count: usize, bytes: ColumnBytes) -> OutAttr {
    OutAttr { name: name.into(), data_type, domain, count, bytes, existing: None }
}

fn selected_column(name: &str, domain: i8, count: usize, indices: impl IntoIterator<Item=usize>) -> OutAttr {
    let mut bytes = BlockPayload::zeroed(count.next_multiple_of(4));
    for i in indices { bytes.write_at(i, &[1]).unwrap(); }
    attribute(name, DT_BOOL, domain, count, ColumnBytes::Shared(bytes))
}

struct FaceInput {
    position: BlockPayload,
    edges: BlockPayload,
    corners: BlockPayload,
    corner_edges: BlockPayload,
    offsets: BlockPayload,
    material: Option<BlockPayload>,
    sharp: Option<BlockPayload>,
}

impl FaceInput {
    fn load(source: &DenseColumns<'_>) -> Option<Self> {
        let offsets = source.payload(source.mesh.ptr("poly_offset_indices"), (source.counts[2] + 1) * 4)?;
        let material = source.optional_attr("material_index", DOMAIN_FACE, 4)?;
        let sharp = source.optional_attr("sharp_face", DOMAIN_FACE, 1)?;
        let last_material = source.mesh.int("totcol").saturating_sub(1).max(0);
        if material.as_ref().is_some_and(|p| p.chunks().flat_map(number_rows::<1>)
            .any(|[i]| !(0..=last_material).contains(&i64::from(i))))
            || sharp.as_ref().is_some_and(|p| p.chunks().flatten().any(|&flag| flag > 1))
        {
            return None;
        }
        Some(Self {
            position: source.attr("position", DOMAIN_POINT, 12)?,
            edges: source.attr(".edge_verts", DOMAIN_EDGE, 8)?,
            corners: source.attr(".corner_vert", DOMAIN_CORNER, 4)?,
            corner_edges: source.attr(".corner_edge", DOMAIN_CORNER, 4)?,
            offsets,
            material,
            sharp,
        })
    }

    fn face_at(&self, count: usize, corner: usize) -> Option<usize> {
        let mut lo = 0;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if i32::from_le_bytes(row(&self.offsets, mid + 1)?) as usize <= corner { lo = mid + 1; }
            else { hi = mid; }
        }
        (lo < count).then_some(lo)
    }

    fn signature(&self, face: usize, result: &mut Vec<[u32; 3]>) -> Option<()> {
        let start = usize::try_from(i32::from_le_bytes(row(&self.offsets, face)?)).ok()?;
        let end = usize::try_from(i32::from_le_bytes(row(&self.offsets, face + 1)?)).ok()?;
        if start > end || end > self.corners.len() / 4 { return None; }
        result.clear();
        for c in start..end {
            let v = i32::from_le_bytes(row(&self.corners, c)?) as usize;
            result.push(ints::<3, 12>(&self.position, v)?.map(|b| b as u32));
        }
        result.sort_unstable();
        Some(())
    }

    // Look only at faces containing a vertex with the first point of the
    // signature. A separate full-cage path handles fragmented position rows.
    fn find_signature_face(
        &self, count: usize, signature: &[[u32; 3]], ignored: impl Fn(usize) -> bool,
    ) -> Option<Option<usize>> {
        let mut vertices = Vec::new();
        let mut at = 0;
        for span in self.position.chunks() {
            if span.len() % 12 != 0 { return None; }
            for (i, p) in number_rows::<3>(span).enumerate() {
                if p.map(|b| b as u32) == signature[0] { vertices.push((at + i) as i32); }
            }
            at += span.len() / 12;
        }
        let expected_len = i32::try_from(signature.len()).ok()?;
        let mut tested = None;
        let mut candidate = Vec::with_capacity(signature.len());
        let mut at = 0;
        for span in self.corners.chunks() {
            for (i, [v]) in number_rows::<1>(span).enumerate() {
                if vertices.binary_search(&v).is_err() { continue; }
                let face = self.face_at(count, at + i)?;
                if tested == Some(face) { continue; }
                tested = Some(face);
                if ignored(face) { continue; }
                let start = i32::from_le_bytes(row(&self.offsets, face)?);
                let end = i32::from_le_bytes(row(&self.offsets, face + 1)?);
                if end.checked_sub(start) != Some(expected_len) { continue; }
                self.signature(face, &mut candidate)?;
                if candidate == signature { return Some(Some(face)); }
            }
            at += span.len() / 4;
        }
        Some(None)
    }
}

struct Region {
    local: Mesh,
    global_vertices: Vec<i32>,
    original_edges: FxHashMap<[i32; 2], i32>,
    uses: FxHashMap<[usize; 2], usize>,
    loop_start: usize,
}

fn pair<T: Copy + Ord>(a: T, b: T) -> [T; 2] { [a.min(b), a.max(b)] }

impl Region {
    fn read(input: &FaceInput, counts: [usize; 4], face: usize) -> Option<Self> {
        let start = usize::try_from(i32::from_le_bytes(row(&input.offsets, face)?)).ok()?;
        let end = usize::try_from(i32::from_le_bytes(row(&input.offsets, face + 1)?)).ok()?;
        if end < start + 3 || end > counts[3] { return None; }
        let mut ring = Vec::with_capacity(end - start);
        let mut boundary = Vec::with_capacity(end - start);
        for i in start..end {
            let v = i32::from_le_bytes(row(&input.corners, i)?);
            let e = i32::from_le_bytes(row(&input.corner_edges, i)?);
            if v as usize >= counts[0] || e as usize >= counts[1] { return None; }
            ring.push(v);
            boundary.push(e);
        }
        let mut global_vertices = ring.clone();
        global_vertices.sort_unstable();
        global_vertices.dedup();
        if global_vertices.len() != ring.len() { return None; }
        let mut original_edges = FxHashMap::default();
        let mut uses = FxHashMap::default();
        for i in 0..ring.len() {
            let a = ring[i];
            let b = ring[(i + 1) % ring.len()];
            let e = boundary[i];
            let [x, y] = ints::<2, 8>(&input.edges, e as usize)?;
            if pair(x, y) != pair(a, b) { return None; }
            original_edges.insert(pair(a, b), e);
        }
        let mut incidence = vec![0usize; boundary.len()];
        let lookup = (boundary.len() > 8).then(|| {
            boundary.iter().enumerate().map(|(i, &e)| (e, i)).collect::<FxHashMap<_, _>>()
        });
        for chunk in input.corner_edges.chunks() {
            let (rows, tail) = chunk.as_chunks::<4>();
            if !tail.is_empty() { return None; }
            for &raw in rows {
                let edge = i32::from_le_bytes(raw);
                let at = if let Some(lookup) = &lookup {
                    lookup.get(&edge).copied()
                } else {
                    boundary.iter().position(|&selected| selected == edge)
                };
                if let Some(i) = at {
                    incidence[i] += 1;
                }
            }
        }
        let positions: Vec<_> = global_vertices.iter().map(|&i| {
            ints::<3, 12>(&input.position, i as usize).map(|p| Vec3::from_array(p.map(|n| f32::from_bits(n as u32))))
        }).collect::<Option<_>>()?;
        if positions.iter().any(|p| !p.is_finite()) { return None; }
        let ring: Vec<_> = ring.iter().map(|v| global_vertices.binary_search(v).unwrap()).collect();
        let material = input.material.as_ref().map_or(Some(0), |p| row::<4>(p, face).map(i32::from_le_bytes))?;
        let smooth = input.sharp.as_ref().map_or(Some(true), |p| row::<1>(p, face).map(|e| e[0] == 0))?;
        let corners = ring.iter().map(|&vertex| Corner { vertex, uv: Vec2::ZERO }).collect();
        for (i, &a) in ring.iter().enumerate() {
            uses.insert(pair(a, ring[(i + 1) % ring.len()]), incidence[i]);
        }
        let local = Mesh {
            positions, faces: vec![Face { corners, material: u32::try_from(material).ok()?, smooth }],
            ..Default::default()
        };
        Some(Self { local, global_vertices, original_edges, uses, loop_start: start })
    }

    fn apply(
        mut self, engine: &NativeEngine, source: DenseColumns<'_>, input: FaceInput, layers: Layers, face: usize, op: &Json,
    ) -> Result<(RewritePlan, EditSelection, Vec<usize>)> {
        let [vertices, edges, faces, corners] = source.counts;
        let original = self.global_vertices.len();
        if vertices + original > LIMIT || faces + original + 1 > LIMIT {
            return Err(ShimError::invalid(format!("{} exceeds mesh budget", op["op"].as_str().unwrap_or("face edit"))));
        }
        if source.has_weights() {
            // Tag each row with its vertex to learn which one a new vertex copies.
            self.local.attrs.vertex_weights = (0..original).map(|i| vec![(i as u32, 0.)]).collect();
        }
        let mut top = Vec::new();
        self.local.offset_region(op, &[0], |key| self.uses[&key], Some(&mut top), None)
            .map_err(|e| ShimError::invalid(e.to_string()))?;
        if self.local.positions[original..].iter().any(|p| !p.is_finite()) {
            return Err(ShimError::invalid("nonfinite position or corner UV"));
        }
        let top = top[0];
        let vertex = |v: usize| self.global_vertices.get(v).copied().unwrap_or_else(|| (vertices + v - original) as i32);
        let polygon = |f| if f == 0 { face } else { faces + f - 1 };
        let mut add_edges = Vec::new();
        let mut corner_vertices = Vec::new();
        let mut corner_edges = Vec::new();
        let mut add_offsets = Vec::new();
        let mut end = corners;
        for (i, f) in self.local.faces.iter().enumerate() {
            for (a, b) in f.pairs() {
                let [a, b] = [vertex(a.vertex), vertex(b.vertex)];
                let edge = *self.original_edges.entry(pair(a,b)).or_insert_with(|| {
                    let index = (edges + add_edges.len()) as i32;
                    add_edges.push([a,b]);
                    index
                });
                corner_vertices.push(a);
                corner_edges.push(edge);
            }
            if i != 0 {
                end += f.corners.len();
                add_offsets.push(i32::try_from(end).map_err(|_| ShimError::range("too many mesh corners"))?);
            }
        }
        let counts = [vertices + self.local.positions.len() - original, edges + add_edges.len(), faces + self.local.faces.len() - 1, end];
        let data = |payload, values: &[i32]| payload_copy(payload, Some((self.loop_start * 4, bytemuck::cast_slice(&values[..original]))), bytemuck::cast_slice(&values[original..]));
        let added_positions: Vec<_> = self.local.positions[original..].iter()
            .flat_map(|p| p.to_array().into_iter().flat_map(f32::to_le_bytes)).collect();
        let mut attrs = vec![
            attribute("position", DT_FLOAT3, DOMAIN_POINT, counts[0], payload_copy(input.position, None, &added_positions)),
            attribute(".edge_verts", DT_INT32_2D, DOMAIN_EDGE, counts[1], payload_copy(input.edges, None, bytemuck::cast_slice(&add_edges))),
            attribute(".corner_vert", DT_INT32, DOMAIN_CORNER, counts[3], data(input.corners, &corner_vertices)),
            attribute(".corner_edge", DT_INT32, DOMAIN_CORNER, counts[3], data(input.corner_edges, &corner_edges)),
        ];
        if let Some(payload) = input.material {
            let added: Vec<_> = self.local.faces[1..].iter().map(|f| f.material as i32).collect();
            attrs.push(attribute("material_index", DT_INT32, DOMAIN_FACE, counts[2], payload_copy(payload, None, bytemuck::cast_slice(&added))));
        }
        if let Some(payload) = input.sharp {
            let added: Vec<_> = self.local.faces[1..].iter().map(|f| u8::from(!f.smooth)).collect();
            attrs.push(attribute("sharp_face", DT_BOOL, DOMAIN_FACE, counts[2], payload_copy(payload, None, &added)));
        }
        let f = &self.local.faces[top];
        let mut selected = vec![
            selected_column(".select_vert", DOMAIN_POINT, counts[0], f.corners.iter().map(|c| vertex(c.vertex) as usize)),
            selected_column(".select_edge", DOMAIN_EDGE, counts[1], f.pairs().map(|(a,b)| self.original_edges[&pair(vertex(a.vertex),vertex(b.vertex))] as usize)),
            selected_column(".select_poly", DOMAIN_FACE, counts[2], [polygon(top)]),
        ];
        let has_active = source.mesh.int("act_face");
        let mut active_face = (0..faces as i64).contains(&has_active).then_some(has_active as usize);
        if active_face == Some(face) {
            active_face = if op["op"] == "extrude" && op["individual"] == true { None } else { Some(polygon(top)) };
        }
        let mut history = Vec::new();
        if top == 0 && source.mesh.array("mselect").take(source.mesh.int("totselect").max(0) as usize)
            .any(|m| m.int("type") == 2 && m.int("index") == face as i64)
        {
            let mut original: Vec<_> = self.local.positions[..original].iter().map(|p| p.to_array().map(f32::to_bits)).collect();
            let mut result: Vec<_> = f.corners.iter().map(|c| self.local.positions[c.vertex].to_array().map(f32::to_bits)).collect();
            original.sort_unstable();
            result.sort_unstable();
            if original == result { history.push([2, face]); }
        }
        let poly_data = payload_copy(input.offsets, None, bytemuck::cast_slice(&add_offsets));
        let copies = self.local.attrs.vertex_weights.get(original..).unwrap_or_default().iter()
            .map(|tag| self.global_vertices[tag[0].0 as usize] as usize).collect();
        let bounded_rows = self.local.positions[original..].iter().all(|p| p.to_array()
            .into_iter().all(crate::blend_bridge::safe_local_position))
            && self.local.faces.iter().all(|f| f.corners.iter().all(|c| c.uv.is_finite()))
            && self.local.attrs.corner_attrs.iter().filter(|a| a.name == "custom_normal")
                .flat_map(|a| a.values.iter().flatten())
                .all(|v| !matches!(v, crate::bmesh::attrs::AttrElem::Float3(n) if !n.iter().all(|c| c.is_finite())));
        let (uv, mut extra) = layers.region_columns(&self, &add_edges, counts);
        extra.append(&mut selected);
        // The cage writes each domain's layers before its selection flags.
        extra.sort_by_key(|a| a.domain);
        let plan = source.plan_with_layers(engine, attrs, extra, counts, Some(poly_data), uv, bounded_rows)?;
        Ok((plan, EditSelection { active_face, history, ..Default::default() }, copies))
    }
}

impl NativeEngine {
    /// Try a face-local edit without making a full BMesh. The caller supplies
    /// the validated operator for the unique authored face selection.
    pub fn mesh_edit_face_region_flat(
        &mut self, h: Handle, kernel: impl FnOnce(&Self, usize) -> Result<Option<Json>>,
    ) -> Result<Option<bool>> {
        let target = self.mesh_target_write(h)?;
        let Some(source) = DenseColumns::open(self, target)? else { return Ok(None); };
        let Some(face) = source.single_face() else { return Ok(None); };
        let Some(input) = FaceInput::load(&source) else { return Ok(None); };
        let Some(layers) = Layers::load(&source) else { return Ok(None); };
        let Some(mut region) = Region::read(&input, source.counts, face) else { return Ok(None); };
        if layers.populate_region(&mut region, face).is_none() { return Ok(None); }
        let Some(op) = kernel(self, face)? else { return Ok(Some(false)); };
        if op["blender_side_uv"] == true { return Ok(None); }
        let (plan, state, copies) = region.apply(self, source, input, layers, face, &op)?;
        self.transaction(|e| {
            let basis = e.topology_rewrite_basis();
            let proof = plan.topology_proof;
            e.apply_plan(plan)?;
            if !copies.is_empty() { e.splice_mesh_weights(target, &[], &copies)?; }
            if state.active_face.is_some() || !state.history.is_empty() { e.mesh_write_history(target, &state)?; }
            if let Some(proof) = proof { e.finish_topology_rewrite(basis, target, proof); }
            Ok(Some(true))
        })
    }
}

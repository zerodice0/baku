//! Independent BMesh storage for array-backed cages. A BMesh owns shared
//! immutable slabs until an operation needs the mutable element representation.
use super::*;
use crate::bmesh::{Corner, Face, Mesh};
use rayon::prelude::*;

pub struct ColumnBMesh {
    counts: [usize; 4],
    positions: BlockPayload,
    edges: BlockPayload,
    offsets: BlockPayload,
    corners: BlockPayload,
    links: BlockPayload,
    uv: Option<(String, BlockPayload)>,
    sharp: Option<BlockPayload>,
    material: Option<BlockPayload>,
    has_flat: bool,
    has_nonzero_material: bool,
}

impl ColumnBMesh {
    pub fn lengths(&self) -> [usize; 3] {
        let [nv, ne, nf, _] = self.counts;
        [nv, ne, nf]
    }

    pub fn position_bytes(&self) -> Vec<u8> {
        self.positions.to_vec()
    }

    /// Detach into independently mutable elements, without reading the source ID.
    pub fn into_mesh(self) -> Mesh {
        let positions = || self.positions.as_chunks::<12>().0.par_iter().map(|row| {
            let xyz = row.as_chunks::<4>().0.first_chunk::<3>().unwrap().map(f32::from_le_bytes);
            Vec3::from_array(xyz)
        }).collect();
        let edges = || self.edges.as_chunks::<8>().0.par_iter().map(|row| {
            row.as_chunks::<4>().0.first_chunk::<2>().unwrap().map(|v| u32::from_le_bytes(v) as usize)
        }).collect();
        let rows = self.corners.as_chunks::<4>().0;
        let uv = self.uv.as_ref().map(|(_, uv)| uv.as_chunks::<8>().0);
        let material = self.material.as_ref().map(|m| m.as_chunks::<4>().0);
        let faces = || self.offsets.as_chunks::<4>().0.par_windows(2).enumerate().map(|(i, span)| {
            let start = u32::from_le_bytes(span[0]) as usize;
            let end = u32::from_le_bytes(span[1]) as usize;
            let corners = (start..end).map(|j| {
                let vertex = u32::from_le_bytes(rows[j]) as usize;
                let uv = uv.map_or(Vec2::ZERO, |uv| {
                    Vec2::from_array(uv[j].as_chunks::<4>().0.first_chunk::<2>().unwrap().map(f32::from_le_bytes))
                });
                Corner { vertex, uv }
            }).collect();
            Face { corners, material: material.map_or(0, |m| u32::from_le_bytes(m[i])),
                smooth: self.sharp.as_ref().is_none_or(|flags| flags[i] == 0) }
        }).collect();
        let (positions, (edges, faces)): (_, (_, Vec<Face>)) = rayon::join(positions, || rayon::join(edges, faces));
        let mut attrs = crate::bmesh::attrs::MeshAttrs::default();
        if let Some((name, _)) = self.uv {
            use crate::bmesh::attrs::{AttrElem, CornerDomainAttr};
            attrs.corner_attrs.push(CornerDomainAttr {
                name, data_type: DT_FLOAT2, default: AttrElem::Float2([0.; 2]),
                values: faces.par_iter().map(|f| f.corners.iter()
                    .map(|corner| AttrElem::Float2(corner.uv.to_array())).collect()).collect(),
            });
        }
        Mesh { positions, edges, faces, attrs }
    }
}

impl NativeEngine {
    /// Import an ordinary mesh without translating its geometry into per-face allocations.
    pub fn bmesh_read_columns(&self, h: Handle) -> Result<Option<ColumnBMesh>> {
        let h = self.mesh_target_read(h)?;
        let me = self.value(h)?;
        let doc = self.document();
        let Ok(schema) = require_modern_mesh(doc, me) else { return Ok(None); };
        let result = (|| {
            if schema.header.endian != Endian::Little || me.ptr("key") != 0 || me.ptr("dvert") != 0
                || me.ptr("vdata.layers") != 0 || me.ptr("vert_data.layers") != 0
                || me.list("vertex_group_names").next().is_some()
            { return None; }
            let counts = element_counts(me)?;
            require_rewritable_mesh(me, counts, false).ok()?;
            let [_, _, faces, corners] = counts;
            // Small meshes and empty corner domains need no alternate representation.
            if faces < 16_384 { return None; }
            let inspect = inspect_attrs(me, &schema).ok()?;
            let stored = StoredColumns { doc, me, owner: h.old(), attrs: &inspect.attrs };
            let mut uv = None;
            let mut sharp = None;
            let mut material = None;
            let mut has_flat = false;
            let mut has_nonzero_material = false;
            for attr in &inspect.attrs {
                if !attr.known { return None; }
                if attr.is_core() || is_transient_selection(attr) { continue; }
                match (attr.name.as_str(), attr.domain, attr.data_type) {
                    (name, DOMAIN_CORNER, DT_FLOAT2) if uv.is_none() => {
                        let (bytes, slab) = stored.rows(name, DOMAIN_CORNER, DT_FLOAT2, corners, 8)?;
                        if !finite_floats(bytes) { return None; }
                        uv = Some((name.to_owned(), slab));
                    }
                    ("sharp_face", DOMAIN_FACE, DT_BOOL) if sharp.is_none() => {
                        let (bytes, slab) = stored.rows("sharp_face", DOMAIN_FACE, DT_BOOL, faces, 1)?;
                        if bytes.iter().any(|&v| v > 1) { return None; }
                        has_flat = bytes.contains(&1);
                        sharp = Some(slab);
                    }
                    ("material_index", DOMAIN_FACE, DT_INT32) if material.is_none() => {
                        let (bytes, slab) = stored.rows("material_index", DOMAIN_FACE, DT_INT32, faces, 4)?;
                        if bytes.as_chunks::<4>().0.iter().any(|&v| i32::from_le_bytes(v) < 0) { return None; }
                        has_nonzero_material = bytes.iter().any(|&v| v != 0);
                        material = Some(slab);
                    }
                    _ => return None,
                }
            }
            let ((raw, positions), topology) = stored.cage(counts, true)?;
            if !raw.as_chunks::<4>().0.par_iter().all(|&word| {
                crate::blend_bridge::safe_local_position(f32::from_le_bytes(word))
            }) { return None; }
            let [(_, edges), (_, offsets), (_, corners), (_, links)] = topology.topology;
            Some(ColumnBMesh { counts, positions, edges, offsets, corners, links, uv, sharp,
                material, has_flat, has_nonzero_material })
        })();
        Ok(result)
    }

    /// Install a filtered geometry attribute table sharing the BMesh's slabs.
    pub fn bmesh_write_columns(&mut self, h: Handle, source: &ColumnBMesh) -> Result<bool> {
        let target = self.mesh_target_write(h)?;
        let me = self.value(target)?;
        let Ok(schema) = require_modern_mesh(self.document(), me) else { return Ok(false); };
        if schema.header.endian != Endian::Little { return Ok(false); }
        let counts = source.counts;
        let inspect = inspect_attrs(me, &schema)?;
        let summary = MeshSummary::from_attrs(&inspect.attrs);
        require_rewritable_mesh(me, counts, false)?;
        let [points, edges, faces, corners] = counts;
        let layer = |name: &str, domain, data_type, count, payload: BlockPayload| OutAttr {
            name: name.into(), domain, data_type, count, bytes: ColumnBytes::Shared(payload), existing: None,
        };
        let mut attrs = vec![
            layer("position", DOMAIN_POINT, DT_FLOAT3, points, source.positions.clone()),
            layer(".edge_verts", DOMAIN_EDGE, DT_INT32_2D, edges, source.edges.clone()),
            layer(".corner_vert", DOMAIN_CORNER, DT_INT32, corners, source.corners.clone()),
            layer(".corner_edge", DOMAIN_CORNER, DT_INT32, corners, source.links.clone()),
        ];
        let uv_name = if let Some((name, uv)) = &source.uv {
            attrs.push(layer(name, DOMAIN_CORNER, DT_FLOAT2, corners, uv.clone()));
            name.clone()
        } else { String::new() };
        if summary.has_sharp_face || source.has_flat {
            let sharp = source.sharp.clone().unwrap_or_else(|| BlockPayload::zeroed(faces.next_multiple_of(4)));
            attrs.push(layer("sharp_face", DOMAIN_FACE, DT_BOOL, faces, sharp));
        }
        if summary.has_material_index || source.has_nonzero_material {
            let material = source.material.clone().unwrap_or_else(|| BlockPayload::zeroed(faces * 4));
            attrs.push(layer("material_index", DOMAIN_FACE, DT_INT32, faces, material));
        }
        let plan = self.finish_geometry_plan(me, schema, inspect, GeometryColumns {
            extra_start: attrs.len(), attrs, counts, poly_data: Some(ColumnBytes::Shared(source.offsets.clone())),
            uv_name, sharp_edge: false, bounded_positions: true, remesh: None,
        }, false)?;
        self.apply_plan(plan)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bmesh_columns_keep_a_detached_snapshot_across_source_edits_and_write() -> Result<()> {
        const N: usize = 128;
        const STRIDE: usize = N + 1;
        let mut engine = NativeEngine::new()?;
        let positions: Vec<_> = (0..STRIDE * STRIDE)
            .flat_map(|i| [(i % STRIDE) as f32, (i / STRIDE) as f32, 0.]).collect();
        let corners: Vec<_> = (0..N * N).flat_map(|f| {
            let v = (f / N * STRIDE + f % N) as i32;
            [v, v + 1, v + 1 + STRIDE as i32, v + STRIDE as i32]
        }).collect();
        engine.mesh_upload("Grid", &positions, &corners, &vec![4; N * N], false)?;
        let object = engine.find(Kind::Object, "Grid")?;
        let original = engine.mesh_geometry(object)?;
        let snapshot = engine.bmesh_read_columns(object)?.expect("array-backed grid");
        let mut moved = engine.bmesh_read(object)?;
        moved.positions[0].z = 3.0;
        engine.bmesh_write(object, &moved)?;
        assert_eq!(engine.mesh_geometry(object)?.positions[0][2], 3.0);
        assert!(engine.bmesh_write_columns(object, &snapshot)?);
        let reopened = NativeEngine::from_bytes(engine.exact_save())?;
        let reopened = reopened.mesh_geometry(reopened.find(Kind::Object, "Grid")?)?;
        assert_eq!(reopened, original);
        assert_eq!(snapshot.into_mesh().positions[0], Vec3::ZERO);
        Ok(())
    }
}

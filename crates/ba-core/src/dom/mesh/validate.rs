use super::*;

impl NativeEngine {
    /// Validate the authored columns before constructing an editable or evaluated mesh.
    pub fn mesh_validate(&mut self, handle: Handle, verbose:bool, _clean_customdata:bool) -> Result<bool> {
        let target = self.mesh_target_write(handle)?;
        let me = self.value(target)?;
        let schema = require_modern_mesh(self.document(), me)?;
        let inspect = inspect_attrs(me, &schema)?;
        let counts = element_counts(me).ok_or_else(|| ShimError::invalid("negative mesh count"))?;
        let [points, edges, faces, corners] = counts;
        let endian = schema.header.endian;
        let int = |word: &[u8]| endian.u32(word.try_into().unwrap()) as i32;
        let position_addr=inspect.attrs.iter().find(|a|a.name=="position"&&a.is_core()).map(|a|a.values_ptr);
        let raw = |name: &str, count: usize, size: usize| -> Result<Option<(&[u8], bool)>> {
            let Some(attr) = inspect.attrs.iter().find(|a| a.name == name && a.is_core()) else {
                return Ok(None);
            };
            if !attr.known || (!attr.is_single && attr.array_size != count as i64) {
                return Err(ShimError::invalid(format!("invalid mesh column '{name}'")));
            }
            let rows = if attr.is_single { 1 } else { count };
            let data = if rows == 0 { &[] } else {
                me.local_payload(attr.values_ptr).and_then(|v| v.get(..rows.checked_mul(size)?))
                    .ok_or_else(|| ShimError::invalid(format!("truncated mesh column '{name}'")))?
            };
            Ok(Some((data, attr.is_single)))
        };
        let required = |name, count, size| -> Result<(&[u8], bool)> {
            match raw(name, count, size)? {
                Some(value) => Ok(value),
                None if count == 0 => Ok((&[], false)),
                None => Err(ShimError::invalid(format!("missing mesh column '{name}'"))),
            }
        };
        let (positions, single_pos) = required("position", points, 12)?;
        let (source_edges, single_edge) = required(".edge_verts", edges, 8)?;
        let (vertices, single_vert) = required(".corner_vert", corners, 4)?;
        let source_corner_edges = raw(".corner_edge", corners, 4)?;
        let offsets = me.local_payload(me.ptr("poly_offset_indices"))
            .or_else(|| me.local_payload(me.ptr("face_offset_indices")));
        let offsets: Vec<_> = if faces == 0 { Vec::new() } else {
            offsets.and_then(|v| v.get(..(faces + 1).checked_mul(4)?))
                .map_or_else(Vec::new, |v| v.chunks_exact(4).map(int).collect())
        };
        let valid_offsets = faces == 0 || offsets.first() == Some(&0)
            && offsets.last() == Some(&(corners as i32)) && offsets.is_sorted();
        let mut topology_changed = !valid_offsets || faces == 0 && corners != 0;
        let mut patches = Vec::<(u64,usize,Vec<u8>)>::new();
        let mut geometry = MeshGeometry {
            positions: Vec::with_capacity(points), edges: Vec::with_capacity(edges),
            ..MeshGeometry::default()
        };
        for index in 0..points {
            let i = if single_pos { 0 } else { index * 12 };
            let mut position = std::array::from_fn(|axis| f32::from_bits(int(&positions[i + axis * 4..i + axis * 4 + 4]) as u32));
            if position.iter().any(|x| !x.is_finite()) {
                position = [0.; 3];
                if !single_pos || index==0 {
                    patches.push((position_addr.unwrap(),i,vec![0;12]));
                }
            }
            geometry.positions.push(position);
        }
        let mut edge_indices = FxHashMap::with_capacity_and_hasher(edges, Default::default());
        let mut edge_rows = Vec::with_capacity(edges);
        let mut face_rows = Vec::with_capacity(faces);
        let mut corner_rows = Vec::with_capacity(corners);
        let mut corner_edges = Vec::with_capacity(corners);
        for index in 0..edges {
            let i = if single_edge { 0 } else { index * 8 };
            let (a,b) = (int(&source_edges[i..i+4]), int(&source_edges[i+4..i+8]));
            if a == b || a as usize >= points || b as usize >= points {
                topology_changed = true;
                continue;
            }
            let std::collections::hash_map::Entry::Vacant(entry) = edge_indices.entry(edge_key(a,b)) else {
                topology_changed = true;
                continue;
            };
            entry.insert(geometry.edges.len() as i32);
            geometry.edges.push([a,b]);
            edge_rows.push(Some(index));
        }
        let mut seen_faces = rustc_hash::FxHashSet::default();
        let mut seen_vertices = rustc_hash::FxHashSet::default();
        let mut ring = Vec::new();
        if valid_offsets {
            geometry.face_offsets.push(0);
            for (index, pair) in offsets.windows(2).enumerate() {
                let span = pair[0] as usize..pair[1] as usize;
                ring.clear();
                seen_vertices.clear();
                if span.len() < 3 || !span.clone().all(|corner| {
                    let i = if single_vert { 0 } else { corner * 4 };
                    let v = int(&vertices[i..i+4]);
                    ring.push(v);
                    (v as usize) < points && seen_vertices.insert(v)
                }) {
                    topology_changed = true;
                    continue;
                }
                let first = ring.iter().enumerate().min_by_key(|&(_,v)|v).unwrap().0;
                let n = ring.len();
                let direction = if ring[(first + 1) % n] < ring[(first + n - 1) % n] { 1 } else { n - 1 };
                if !seen_faces.insert((0..n).map(|i|ring[(first + i * direction) % n]).collect::<Vec<_>>()) {
                    topology_changed = true;
                    continue;
                }
                for (corner, (&a,&b)) in span.clone().zip(ring.iter().zip(ring.iter().cycle().skip(1))) {
                    let edge = *edge_indices.entry(edge_key(a,b)).or_insert_with(|| {
                        let index = geometry.edges.len() as i32;
                        geometry.edges.push([a,b]);
                        edge_rows.push(None);
                        topology_changed = true;
                        index
                    });
                    let original = source_corner_edges.map(|(data,single)| {
                        let start = if single { 0 } else { corner * 4 };
                        int(&data[start..start+4])
                    });
                    topology_changed |= original != Some(edge);
                    corner_edges.push(edge);
                }
                geometry.corner_verts.extend_from_slice(&ring);
                geometry.face_offsets.push(geometry.corner_verts.len() as i32);
                face_rows.push(Some(index));
                corner_rows.extend(span.map(Some));
            }
        }
        let new_counts=[points,geometry.edges.len(),face_rows.len(),corner_rows.len()];
        let owner=me.old();
        let history=me.ptr("mselect");
        let history_invalid=history!=0 && {
            let count=me.int("totselect");
            let mut rows=me.array("mselect").take(count.max(0) as usize);
            count<0 || rows.by_ref().any(|row|{
                let domain=row.int("type");
                domain<0 || domain>2 || row.int("index") as usize>=new_counts[domain as usize]
            }) || me.array("mselect").take(count.max(0) as usize).count()!=count as usize
        };
        let row_maps = [&[][..], edge_rows.as_slice(), face_rows.as_slice(), corner_rows.as_slice()];
        let mut attrs = Vec::new();
        for attr in &inspect.attrs {
            if attr.is_core() { continue; }
            let domain = attr.domain as usize;
            let Some(&count) = counts.get(domain) else {continue;};
            let rows = row_maps[domain];
            let new_count = if domain == 0 { count } else { rows.len() };
            let remap = domain != 0 && (rows.len() != count || rows.iter().enumerate().any(|(i,&old)|old != Some(i)));
            let floats = matches!(attr.data_type, DT_FLOAT | DT_FLOAT2 | DT_FLOAT3 | 8 | DT_COLOR_FLOAT | 11 | 13);
            let material = attr.domain == DOMAIN_FACE && attr.data_type == DT_INT32 && attr.name == "material_index";
            let always_rewrite = attr.name == "sharp_face" || is_transient_selection(attr)
                || attr.domain == DOMAIN_CORNER && attr.data_type == DT_FLOAT2 || material;
            if !remap && !floats && !material && attr.data_type!=DT_BOOL && !(topology_changed && always_rewrite) { continue; }
            let size = attr_elem_size(attr.data_type).ok_or_else(|| ShimError::unsupported(format!("cannot remap attribute '{}'",attr.name)))?;
            let old_count = if attr.is_single { 1 } else {count};
            let old = if old_count == 0 { &[] } else {
                me.local_payload(attr.values_ptr).and_then(|v| v.get(..old_count.checked_mul(size)?))
                    .ok_or_else(|| ShimError::invalid(format!("truncated attribute '{}'",attr.name)))?
            };
            let invalid = |value: &[u8]| {
                floats && value.chunks_exact(4).any(|word| !f32::from_bits(int(word) as u32).is_finite())
                    || material && !(0..i32::MAX).contains(&int(value))
                    || attr.data_type==DT_BOOL && value[0]>1
            };
            let mut default=[0u8;64];
            if attr.data_type==11 {super::super::bulk::put_i32(endian,&mut default,1f32.to_bits() as i32);}
            let replacement=if attr.data_type==DT_BOOL {&[1u8][..]}else{&default[..size]};
            if !topology_changed {
                for (i,value) in old.chunks_exact(size).enumerate() {
                    if invalid(value) {patches.push((attr.values_ptr,i*size,replacement.to_vec()));}
                }
                continue;
            }
            let invalid_data = old.chunks_exact(size).any(invalid);
            if !remap && !invalid_data && !always_rewrite { continue; }
            let mut bytes = Vec::with_capacity(new_count * size);
            for i in 0..new_count {
                let old_index = if domain == 0 { Some(i) } else { rows[i] };
                let value = old_index.map(|index| {
                    let start = if attr.is_single { 0 } else { index * size };
                    &old[start..start+size]
                });
                bytes.extend_from_slice(match value {
                    Some(value) if invalid(value)=>replacement,
                    Some(value)=>value,
                    None=>&default[..size],
                });
            }
            attrs.push(OutAttr {name: attr.name.clone(), data_type: attr.data_type, domain: attr.domain,
                count: new_count, bytes: bytes.into(), existing: None});
        }
        let repaired_weights=super::super::bulk::mesh_validation_weight_rows(me,points)?;
        let mut displacement_patches=Vec::new();
        let corner_data=if me.field("corner_data").is_some() {"corner_data"} else {"ldata"};
        for layer in me.array(&format!("{corner_data}.layers")).filter(|layer|layer.int("type")==19) {
            for row in layer.array("data").take(corners) {
                let addr=row.ptr("disps");
                if addr==0 {continue;}
                let need=usize::try_from(row.int("totdisp")).ok().and_then(|n|n.checked_mul(12))
                    .ok_or_else(||ShimError::invalid("invalid Multires grid size"))?;
                let data=me.local_payload(addr).and_then(|v|v.get(..need))
                    .ok_or_else(||ShimError::invalid("truncated Multires displacement grid"))?;
                for (i,value) in data.chunks_exact(4).enumerate() {
                    if !f32::from_bits(int(value) as u32).is_finite() {
                        displacement_patches.push((addr,i*4,vec![0;4]));
                    }
                }
            }
        }
        if !topology_changed && patches.is_empty() && displacement_patches.is_empty() && !history_invalid && repaired_weights.is_empty() {
            return Ok(false);
        }
        if verbose {
            eprintln!("Mesh validation: {} topology, {} invalid attribute values, {} invalid displacement components, {} invalid deform rows, {} selection history",
                if topology_changed {"repaired"} else {"unchanged"}, patches.len(), displacement_patches.len(),
                repaired_weights.len(), if history_invalid {"removed"}else{"retained"});
        }
        let may_delete_history=history_invalid && me.has_local_block(history);
        let patch=move |e:&mut Edit<'_>| {
            if history_invalid {
                let key=mesh_key(owner);
                e.ptr(key,"mselect",0)?;
                e.int(key,"totselect",0)?;
                if may_delete_history {e.delete(Key::data(owner,history))?;}
            }
            if topology_changed {patches.retain(|(addr,_,_)|Some(*addr)!=position_addr);}
            for (addr,offset,bytes) in patches.into_iter().chain(displacement_patches) {
                e.patch_data(Key::data(owner,addr),offset,&bytes)?;
                if Some(addr)==position_addr {
                    e.note_mesh_row(owner,super::super::MeshEditKind::Positions,offset/12..if single_pos{points}else{offset/12+1});
                }
            }
            super::super::bulk::apply_validated_mesh_weights(e,owner,&repaired_weights)
        };
        if !topology_changed {
            self.edit(patch)?;
            return Ok(true);
        }
        require_rewritable_mesh(me, new_counts, true)?;
        for (domain,cols) in ["edge_data","face_data","corner_data"].into_iter().zip(1..4) {
            if new_counts[cols]!=counts[cols] && me.field(domain).is_some_and(|v|v.int("totlayer")!=0) {
                return Err(ShimError::unsupported("topology repair cannot remap legacy mesh data layers"));
            }
        }
        let built = build_geometry(&geometry, me.int("totcol"), EdgeOrder::FaceLoops, Some(&corner_edges))?;
        let mut plan = self.build_column_plan(me, schema, inspect, built, attrs,
            GeometrySharing::MatchingColumns(&corner_edges), false)?;
        plan.delete_addrs.retain(|&addr|addr!=history);
        self.apply_plan_with(plan,false,patch)?;
        Ok(true)
    }
}

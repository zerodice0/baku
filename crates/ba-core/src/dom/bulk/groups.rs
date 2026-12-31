//! Removing vertex groups from a mesh.

use super::{
    DeformLayout, MeshEditKind, Placement, deform_payload, draw_i16, dvert_cleanup_and_layer,
    extracted_mesh, group_names, mesh_counts, put_i16, rebuild_weight_rows, rebuild_weights,
};
use crate::dom::edit::Key;
use crate::dom::{Handle, NativeEngine, Result, ShimError};

/// A group number after the groups `removed` (ascending) are gone: None for one of them.
fn renumbered(removed: &[usize], group: usize) -> Option<usize> {
    match removed.binary_search(&group) {
        Ok(_) => None,
        Err(before) => Some(group - before),
    }
}

/// A one-based group reference (the active group, a particle system's group) after the groups
/// `removed` are gone, one at a time from the last: a reference to a removed group steps to
/// the one before it, or to none.
fn stepped(removed: &[usize], reference: i64, to_none: bool) -> i64 {
    let mut reference = reference;
    for &group in removed.iter().rev() {
        let id = group as i64 + 1;
        if reference == id && to_none {
            reference = 0;
        } else if reference >= id && reference > 0 {
            reference -= 1;
        }
    }
    reference
}

impl NativeEngine {
    /// Replace the deform-vertex storage without renaming or renumbering groups.
    pub fn replace_object_weights(&mut self, object: Handle, weights: &[Vec<(u32, f32)>]) -> Result<()> {
        let (mesh, owner) = self.mesh_and_object(object)?;
        let mesh_old = mesh.old();
        let count = mesh_counts(mesh)?.verts;
        if !(weights.is_empty() || weights.len() == count) { return Err(ShimError::range("wrong mesh weight vertex count")); }
        let groups = group_names(mesh, owner).0.len();
        if weights.iter().flatten().any(|&(g, w)| g as usize >= groups || !w.is_finite() || !(0.0..=1.0).contains(&w)) {
            return Err(ShimError::value("invalid mesh deform weight"));
        }
        let mesh = self.handle(Key::id(mesh_old))?;
        self.writable(object)?;
        self.writable(mesh)?;
        self.replace_mesh_weights(mesh, weights)
    }

    /// Read the authored geometry separately from the deform weights a dab touches.
    pub fn object_weight_paint_geometry(&self, object: Handle) -> Result<ba_blend::mesh::Mesh> {
        let (mesh, _) = self.mesh_and_object(object)?;
        Ok(self.document().mesh_for_weight_paint(mesh.old())?)
    }

    pub fn object_paint_weight_rows(&self, object: Handle, rows: &[i32]) -> Result<Vec<Vec<(u32, f32)>>> {
        let (mesh, _) = self.mesh_and_object(object)?;
        self.mesh_weight_rows(self.handle(Key::id(mesh.old()))?, rows)
    }

    /// Replace the deform weights of the listed vertices without touching other rows.
    pub fn patch_object_weight_rows<'a>(
        &mut self, object: Handle, rows: impl IntoIterator<Item=(usize,&'a [(u32,f32)])>,
    ) -> Result<()> {
        let mut rows=rows.into_iter().peekable();
        if rows.peek().is_none(){return Ok(());}
        let (mesh,owner)=self.mesh_and_object(object)?;
        let old_mesh=mesh.old();
        let count=mesh_counts(mesh)?.verts;
        let groups=group_names(mesh,owner).0.len();
        let source=deform_payload(mesh)?;
        let (cleanup,layer)=if source.is_none(){dvert_cleanup_and_layer(mesh,count)?}else{(Vec::new(),None)};
        self.writable(object)?;
        self.writable(self.handle(Key::id(old_mesh))?)?;
        self.edit(|e|{
            let mut previous=None;
            let mut verify=|(vertex,entries):(usize,&[(u32,f32)])|->Result<()>{
                if vertex>=count||previous.is_some_and(|prev|vertex<=prev) {
                    return Err(ShimError::range("paint weight indices must be increasing and within the mesh"));
                }
                previous=Some(vertex);
                if entries.iter().any(|&(g,w)|g as usize>=groups || !(0.0..=1.0).contains(&w)){
                    return Err(ShimError::value("invalid mesh deform weight"));
                }
                Ok(())
            };
            let Some((layer,mut vertices))=source else {
                let mut used=Vec::new();
                for row in rows {verify(row)?;if !row.1.is_empty(){used.push(row);}}
                if used.is_empty(){return Ok(());}
                e.note_mesh_row(old_mesh,MeshEditKind::Weights,used[0].0..used.last().unwrap().0+1);
                return rebuild_weight_rows(e,old_mesh,count,used,&cleanup,layer,true);
            };
            let mesh=e.value(Key::id(old_mesh))?;
            let layout=DeformLayout::new(e.file)?;
            let mut record=vec![0;layout.vert_size];
            let mut first=None;
            let mut last=0;
            let mut pointers_changed=false;
            let mut recent=None;
            for (vertex,entries) in rows {
                verify((vertex,entries))?;
                let (old,n)=layout.vertex(&vertices,vertex,&mut record)?;
                let before=if n==0{&[][..]}else{layout.weights(mesh,old,n)?};
                if n==entries.len()&&before.chunks_exact(layout.weight_size)
                    .zip(entries).all(|(raw,&pair)|layout.weight(raw)==pair){continue;}
                first.get_or_insert(vertex);
                last=vertex;
                let payload=if let [(group,weight)]=entries{layout.one(&mut recent,*group,*weight)?}
                    else{layout.encode(entries)?};
                if n!=0&&n==entries.len(){
                    e.set_shared_data(Key::data(old_mesh,old),payload)?;
                }else{
                    let new=if entries.is_empty(){0}else{
                        e.add_shared_data(old_mesh,layout.weight_sdna,entries.len(),payload)?.old
                    };
                    if old!=0{e.delete(Key::data(old_mesh,old))?;}
                    layout.write_vertex(&mut record,new,entries.len())?;
                    vertices.write_at(vertex*layout.vert_size,&record)
                        .ok_or_else(||ShimError::range("paint weight row exceeds deform storage"))?;
                    pointers_changed=true;
                }
            }
            if let Some(first)=first{
                e.note_mesh_row(old_mesh,MeshEditKind::Weights,first..last+1);
            }
            if pointers_changed{e.set_shared_data(Key::data(old_mesh,layer.data_old),vertices)?;}
            Ok(())
        })
    }

    pub fn mirrored_vertex_groups(&self, object: Handle) -> Result<Vec<u32>> {
        let names = self.mesh_vertex_group_names(object)?;
        let map: std::collections::HashMap<_, _> = names.iter().enumerate()
            .map(|(i, name)| (name.as_str(), i as u32)).collect();
        Ok(names.iter().enumerate().map(|(i, name)| {
            map.get(crate::dom::apimesh::flip_side(name).as_str()).copied().unwrap_or(i as u32)
        }).collect())
    }

    /// Reorder the group list, preserving named weights and one-based group references.
    pub fn reorder_mesh_vertex_groups(&mut self, object: Handle, order: &[usize]) -> Result<()> {
        let (mesh, ob) = self.mesh_and_object(object)?;
        let mesh_key = Key::id(mesh.old());
        let (names, placement, _) = group_names(mesh, ob);
        let (owner, list) = match placement {
            Placement::MeshNames => (mesh_key, "vertex_group_names"),
            Placement::MeshDefbase => (mesh_key, "defbase"),
            Placement::ObjectDefbase => (object.key, "defbase"),
        };
        let mut remap = vec![usize::MAX; names.len()];
        if order.len() != remap.len() { return Err(ShimError::invalid("invalid vertex group order")); }
        for (i, &old) in order.iter().enumerate() {
            let Some(slot) = remap.get_mut(old) else { return Err(ShimError::invalid("invalid vertex group index")); };
            if *slot != usize::MAX { return Err(ShimError::invalid("duplicate vertex group index")); }
            *slot = i;
        }
        if order.iter().copied().eq(0..names.len()) { return Ok(()); }
        let active = self.vertex_group_active_index(object)?;
        let count = mesh_counts(mesh)?.verts;
        let (cleanup, layer) = dvert_cleanup_and_layer(mesh, count)?;
        let mut weights = extracted_mesh(mesh)?.weights.to_rows();
        for (group, _) in weights.iter_mut().flatten() {
            if let Some(&new) = remap.get(*group as usize) { *group = new as u32; }
        }
        self.writable(object)?;
        self.writable(self.handle(mesh_key)?)?;
        self.edit(|e| {
            let records: Vec<_> = e.value(owner)?.list(list).map(|v| Key::data(owner.owner, v.old())).collect();
            if records.len() != order.len() { return Err(ShimError::invalid("invalid vertex group list")); }
            for &item in &records { e.unlink(owner, list, item)?; }
            for &old in order { e.push(owner, list, records[old])?; }
            rebuild_weights(e, mesh_key.old, &weights, &cleanup, layer)?;
            let endian = e.file.header().endian;
            for old in e.file.get(object.old()).into_iter().flat_map(|v| v.list("particlesystem")) {
                if let Ok(fields) = e.field(Key::data(object.old(), old.old()), "vgroup") {
                    for slot in fields.as_chunks_mut::<2>().0 {
                        let index = draw_i16(endian, slot, 0);
                        if index > 0 && let Some(&new) = remap.get(index as usize - 1) {
                            put_i16(endian, slot, (new + 1) as i16);
                        }
                    }
                }
            }
            Ok(())
        })?;
        if active >= 0 { self.set_vertex_group_active_index(object, remap[active as usize] as i32)?; }
        Ok(())
    }

    /// Removes the vertex groups `names` from a mesh (a Mesh, or an Object using one), or
    /// every group when `all`. Their weights go with them, and the groups after them are
    /// renumbered as Blender renumbers them: in the weights, in the active group and in the
    /// object's particle systems. A name the mesh has no group of is an error, and nothing is
    /// removed. Returns the names removed, in group order.
    pub fn vertex_groups_remove(
        &mut self,
        h: Handle,
        names: &[String],
        all: bool,
    ) -> Result<Vec<String>> {
        let mesh_old;
        let owner;
        let list;
        let object_old;
        let removed: Vec<usize>;
        let removed_names: Vec<String>;
        let items: Vec<u64>;
        let remaining;
        let mut weights;
        let cleanup;
        let layer;
        let active;
        let systems: Vec<u64>;
        {
            let (mesh, object) = self.mesh_and_object(h)?;
            mesh_old = mesh.old();
            object_old = object.map(|object| object.old());
            let (existing, placement, placed) = group_names(mesh, object);
            let mut picked: Vec<usize> = if all {
                (0..existing.len()).collect()
            } else {
                names
                    .iter()
                    .map(|name| {
                        existing
                            .iter()
                            .position(|group| group == name)
                            .ok_or_else(|| ShimError::missing(format!("vertex group {name:?}")))
                    })
                    .collect::<Result<_>>()?
            };
            picked.sort_unstable();
            picked.dedup();
            if picked.is_empty() {
                return Ok(Vec::new());
            }
            (owner, list) = match placement {
                Placement::MeshNames => (mesh_old, "vertex_group_names"),
                Placement::MeshDefbase => (mesh_old, "defbase"),
                Placement::ObjectDefbase => (
                    placed.ok_or_else(|| {
                        ShimError::invalid("object vertex group list requires an object handle")
                    })?,
                    "defbase",
                ),
            };
            let listed: Vec<u64> = match placement {
                Placement::ObjectDefbase => object
                    .map(|object| object.list(list).map(|group| group.old()).collect())
                    .unwrap_or_default(),
                _ => mesh.list(list).map(|group| group.old()).collect(),
            };
            if listed.len() != existing.len() {
                return Err(ShimError::invalid("vertex group list changed while read"));
            }
            items = picked.iter().map(|&group| listed[group]).collect();
            removed_names = picked
                .iter()
                .map(|&group| existing[group].clone())
                .collect();
            remaining = existing.len() - picked.len();
            let verts = mesh_counts(mesh)?.verts;
            weights = extracted_mesh(mesh)?.weights.to_rows();
            weights.resize_with(verts, Vec::new);
            for entries in &mut weights {
                entries.retain_mut(|(group, _)| match renumbered(&picked, *group as usize) {
                    Some(group_now) => {
                        *group = group_now as u32;
                        true
                    }
                    None => false,
                });
            }
            (cleanup, layer) = dvert_cleanup_and_layer(mesh, verts)?;
            // The active group is one-based; it stays on a group while the mesh has one.
            active = match placement {
                Placement::ObjectDefbase => object
                    .filter(|object| object.field("actdef").is_some())
                    .map(|object| (owner, "actdef", object.int("actdef"))),
                _ => mesh.field("vertex_group_active_index").map(|_| {
                    (
                        mesh_old,
                        "vertex_group_active_index",
                        mesh.int("vertex_group_active_index"),
                    )
                }),
            }
            .map(|(owner, field, index)| {
                let stepped = stepped(&picked, index, false);
                let index = match remaining {
                    0 => 0,
                    _ => stepped.max(1),
                };
                (owner, field, index)
            });
            systems = object
                .filter(|object| object.field("particlesystem").is_some())
                .map(|object| {
                    object
                        .list("particlesystem")
                        .map(|system| system.old())
                        .collect()
                })
                .unwrap_or_default();
            removed = picked;
        }
        self.writable(h)?;
        let mesh_handle = self.handle(Key::id(mesh_old))?;
        self.writable(mesh_handle)?;
        self.edit(|e| {
            let parent = Key::id(owner);
            for &item in &items {
                let key = Key::data(owner, item);
                e.unlink(parent, list, key)?;
                e.delete(key)?;
            }
            // With no group left the mesh keeps no weight layer.
            let kept: &[Vec<(u32, f32)>] = if remaining == 0 { &[] } else { &weights };
            rebuild_weights(e, mesh_old, kept, &cleanup, layer)?;
            if let Some((owner, field, index)) = active {
                e.int(Key::id(owner), field, index)?;
            }
            let endian = e.file.header().endian;
            for &system in &systems {
                let Some(object) = object_old else { break };
                let Ok(groups) = e.field(Key::data(object, system), "vgroup") else {
                    continue;
                };
                for slot in groups.as_chunks_mut::<2>().0 {
                    let reference = i64::from(draw_i16(endian, slot, 0));
                    let now = stepped(&removed, reference, true);
                    put_i16(endian, slot, now as i16);
                }
            }
            Ok(())
        })?;
        Ok(removed_names)
    }
}

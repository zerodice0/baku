//! Geometry shared by scene lowering, polygon access, and export. A stack
//! can use this cache only when all of its inputs are represented in the key.
use super::{RenderMesh, modifier_visible};
use ba_blend::{Blend, mesh::{CustomNormals, Mesh}, scene::Object};
use ba_scene_graph::Id;
use std::{
    collections::HashMap,
    mem::{size_of, size_of_val},
    sync::{Arc, Mutex, MutexGuard},
};

fn local_kind(kind: &str) -> bool {
    matches!(kind, "SUBSURF" | "EDGE_SPLIT" | "SMOOTH" | "DECIMATE" | "SOLIDIFY" | "TRIANGULATE" | "WEIGHTED_NORMAL")
}

fn independent(file: &Blend<'_>, m: &ba_blend::scene::ModifierSummary) -> bool {
    local_kind(&m.kind) || file.get(m.old).is_some_and(|v| match m.kind.as_str() {
        "MIRROR" => v.ptr("mirror_ob") == 0,
        "ARRAY" => v.ptr("start_cap") == 0 && v.ptr("end_cap") == 0
            && (v.int("offset_type") & 4 == 0 || v.ptr("offset_ob") == 0)
            && matches!(v.int("fit_type"), 0 | 1),
        "BEVEL" => v.ptr("custom_profile") == 0,
        _ => false,
    })
}

pub(in crate::blend_bridge) fn object_local(file: &Blend<'_>, object: &Object) -> bool {
    object.modifiers.iter().filter(|m| modifier_visible(file, m)).all(|m| {
        local_kind(&m.kind) || (m.kind == "MIRROR" && file.get(m.old).is_some_and(|v| v.ptr("mirror_ob") == 0))
    })
}

pub(in crate::blend_bridge) fn hash_active_shape(file: &Blend<'_>, object: &Object, hash: &mut blake3::Hasher) {
    let locked = super::super::shapes::locked_key(file, object.old);
    hash.update(&locked.map_or(0, |index| index as u64 + 1).to_le_bytes());
}

pub(in crate::blend_bridge) fn hash_stack(file: &Blend<'_>, object: &Object, hash: &mut blake3::Hasher) -> bool {
    hash_stack_impl(file, object, hash, false)
}

fn hash_stack_impl(file: &Blend<'_>, object: &Object, hash: &mut blake3::Hasher, extended: bool) -> bool {
    hash.update(&(object.material_slots.len() as u64).to_le_bytes());
    for m in object.modifiers.iter().filter(|m| modifier_visible(file, m)) {
        if !(local_kind(&m.kind) || m.kind == "MIRROR" || extended && independent(file, m)) {
            // External cache modifiers cannot use a local stack key. Scene
            // reuse checks ExternalCacheInputs and explicit updates reread them.
            return false;
        }
        let Some(record) = file.get(m.old) else { return false };
        // Skip the embedded list links: insertion order/addresses are not
        // settings. The remaining record includes the merged RNA samples.
        let settings = &record.bytes()[2 * file.header().pointer_size..];
        hash.update(&(settings.len() as u64).to_le_bytes());
        hash.update(settings);
        if m.kind == "MIRROR" {
            let target = record.ptr("mirror_ob");
            if target != 0 {
                for old in [object.old, target] {
                    let Some(world) = file.object_world(old) else { return false };
                    for value in world.iter().flatten() {
                        hash.update(&value.to_bits().to_le_bytes());
                    }
                }
            }
        }
    }
    true
}

type Key = [u8; 32];

pub(in crate::blend_bridge) fn key(
    file: &Blend<'_>, mesh: Option<&Mesh>, object: &Object, slots: &[Id],
) -> Option<Key> {
    if object.hide_viewport && object.hide_render
        || mesh.is_some_and(|mesh| mesh.old != object.data)
        || !object.modifiers.iter().any(|m| modifier_visible(file, m))
    {
        return None;
    }
    let mesh_old = object.data;
    let raw = file.get(mesh_old).filter(|v| v.ty() == "Mesh" && v.ptr("id.lib") == 0)?;
    let mut hash = blake3::Hasher::new();
    // An owned mesh revision is stable across object edits, frame seeks and
    // block overrides for sampled modifier/driver channels.
    hash.update(&mesh_old.to_le_bytes());
    hash.update(&file.id_revision(mesh_old)?.to_le_bytes());
    hash.update(&[u8::from(file.evaluation() == ba_blend::scene::InstanceMode::Render)]);
    hash.update(&super::super::simplify_subdiv_cap(file).unwrap_or(u32::MAX).to_le_bytes());
    hash.update(&(slots.len() as u64).to_le_bytes());
    for slot in slots {
        hash.update(slot);
    }
    if raw.ptr("key") != 0 {
        // The key datablock revision covers static shape data. Actual sampled
        // positions distinguish animated/driven results but also allow a hit
        // when the sampled weights leave the cage unchanged.
        let mesh = mesh?;
        hash.update(&file.id_revision(raw.ptr("key"))?.to_le_bytes());
        hash_active_shape(file, object, &mut hash);
        hash.update(&(mesh.normals.len() as u64).to_le_bytes());
        hash.update(&[u8::from(mesh.custom_normals.is_some())]);
        for value in mesh.positions.iter().flatten() {
            hash.update(&value.to_bits().to_le_bytes());
        }
    }
    if object.modifiers.iter().any(|m| m.kind == "BEVEL" && modifier_visible(file, m)) {
        hash.update(&file.get(object.old)?.int("totcol").to_le_bytes());
    }
    hash_stack_impl(file, object, &mut hash, true).then(|| *hash.finalize().as_bytes())
}

/// Keys under different Blender IDs may still describe the same local stack.
/// Only opt in when there are no unresolved attributes or external pointers.
pub(super) fn content_key(file: &Blend<'_>, mesh: &Mesh, object: &Object, slots: &[Id]) -> Option<Key> {
    let mut hash = blake3::Hasher::new();
    hash.update(b"local mesh contents");
    hash.update(&[u8::from(file.evaluation() == ba_blend::scene::InstanceMode::Render)]);
    hash.update(&super::super::simplify_subdiv_cap(file).unwrap_or(u32::MAX).to_le_bytes());
    hash.update(&slots.len().to_le_bytes());
    for modifier in object.modifiers.iter().filter(|m| modifier_visible(file, m)) {
        if !independent(file, modifier)
            || super::stack_ops::lookup(&modifier.kind).is_some()
        {
            return None;
        }
        if modifier.kind == "BEVEL" {
            let record = file.get(modifier.old)?;
            // Weight limiting can look up arbitrary stored float attributes.
            if record.int("lim_flags") & 16 != 0 {
                return None;
            }
            hash.update(&file.get(object.old)?.int("totcol").to_le_bytes());
            let selected = file.selected_faces(mesh).ok()?;
            hash.update(&[u8::from(selected.is_some())]);
            if let Some(selected) = selected {
                slice(&mut hash, &selected);
            }
        }
    }
    if !hash_stack_impl(file, object, &mut hash, true) {
        return None;
    }
    hash_render_input(&mut hash, mesh);
    slice(&mut hash, &mesh.crease_edges);
    slice(&mut hash, &mesh.crease_vertices);
    for layers in [&mesh.uv_maps, &mesh.float2_attributes] {
        hash.update(&layers.len().to_le_bytes());
        for layer in layers {
            slice(&mut hash, layer.name.as_bytes());
            hash.update(&[layer.domain as u8, u8::from(Arc::ptr_eq(&mesh.uvs, &layer.values))]);
            slice(&mut hash, &layer.values);
        }
    }
    hash.update(&mesh.vertex_groups.len().to_le_bytes());
    for group in &mesh.vertex_groups {
        slice(&mut hash, group.as_bytes());
    }
    hash.update(&mesh.weights.len().to_le_bytes());
    for weights in &mesh.weights {
        hash.update(&weights.len().to_le_bytes());
        for &(group, weight) in weights {
            hash.update(&group.to_le_bytes());
            hash.update(&weight.to_bits().to_le_bytes());
        }
    }
    hash.update(&mesh.colors.len().to_le_bytes());
    for color in &mesh.colors {
        slice(&mut hash, color.name.as_bytes());
        hash.update(&[color.domain as u8]);
        slice(&mut hash, &color.values);
    }
    Some(*hash.finalize().as_bytes())
}

fn slice<T: bytemuck::NoUninit>(hash: &mut blake3::Hasher, values: &[T]) {
    hash.update(&values.len().to_le_bytes());
    hash.update(bytemuck::cast_slice(values));
}

fn hash_render_input(hash: &mut blake3::Hasher, mesh: &Mesh) {
    slice(hash, &mesh.positions);
    slice(hash, &mesh.edges);
    slice(hash, &mesh.corner_verts);
    slice(hash, &mesh.corner_edges);
    slice(hash, &mesh.face_offsets);
    slice(hash, mesh.uvs.as_ref());
    slice(hash, &mesh.material_indices);
    slice(hash, &mesh.sharp_face);
    slice(hash, &mesh.sharp_edge);
    slice(hash, &mesh.normals);
    match &mesh.custom_normals {
        None => { hash.update(&[0]); }
        Some(CustomNormals::Float(domain, values)) => {
            hash.update(&[1, *domain as u8]);
            slice(hash, values);
        }
        Some(CustomNormals::Encoded(domain, values)) => {
            hash.update(&[2, *domain as u8]);
            slice(hash, values);
        }
    }
}

pub(in crate::blend_bridge) fn authored_key(mesh: &Mesh, slot_count: usize) -> Key {
    let mut hash = blake3::Hasher::new();
    hash.update(&slot_count.to_le_bytes());
    hash_render_input(&mut hash, mesh);
    *hash.finalize().as_bytes()
}

struct Entry {
    cost: usize,
    bytes: usize,
    used: u64,
    render: Arc<RenderMesh>,
    cage: Arc<Mesh>,
}

#[derive(Default)]
struct Cache {
    entries: HashMap<Key, Entry>,
    aliases: HashMap<Key, Key>,
    bytes: usize,
    clock: u64,
}

impl Cache {
    fn make_room(&mut self, bytes: usize, max_bytes: usize) {
        if self.bytes <= max_bytes - bytes {
            return;
        }
        // Evict a batch only on pressure. Gets stay O(1) even when every
        // object has its own mesh and modifier stack.
        let mut ages: Vec<_> = self.entries.iter().map(|(&key, value)| (value.used, key)).collect();
        ages.sort_unstable();
        let limit = (max_bytes - bytes).min(max_bytes * 7 / 8);
        for (_, key) in ages {
            if self.bytes <= limit {
                break;
            }
            self.bytes -= self.entries.remove(&key).unwrap().bytes;
        }
    }
}

const MAX_BYTES: usize = 128 * 1024 * 1024;

// The document owns the budget. Rayon workers and its script thread share
// entries, but closing it releases all evaluated geometry.
#[derive(Default)]
pub(in crate::blend_bridge) struct GeometryCache {
    cache: Mutex<Cache>,
    // Only independent stacks take these locks; they cannot reenter through
    // another object's dependency. Unrelated meshes normally build in parallel.
    flights: [Mutex<()>; 32],
}

impl GeometryCache {
    pub(in crate::blend_bridge) fn get(
        &self, key: Key, remaining: &mut usize,
    ) -> Option<(Arc<RenderMesh>, Arc<Mesh>)> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let Cache { entries, aliases, clock, .. } = &mut *cache;
        let entry = entries.get_mut(aliases.get(&key).unwrap_or(&key))?;
        *remaining = remaining.checked_sub(entry.cost)?;
        *clock += 1;
        entry.used = *clock;
        Some((Arc::clone(&entry.render), Arc::clone(&entry.cage)))
    }

    /// Materialize the edge domain only when the polygon mesh is observed.
    pub(in crate::blend_bridge) fn polygon(&self, key: Key, remaining: Option<&mut usize>) -> Option<Arc<Mesh>> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let key = *cache.aliases.get(&key).unwrap_or(&key);
        let entry = cache.entries.get(&key)?;
        if let Some(remaining) = remaining {
            *remaining = remaining.checked_sub(entry.cost)?;
        }
        cache.clock += 1;
        let used = cache.clock;
        let entry = cache.entries.get_mut(&key).unwrap();
        entry.used = used;
        if entry.cage.corner_edges.len() != entry.cage.corner_verts.len()
            && entry.cage.corner_edges.is_empty()
        {
            let mesh = Arc::make_mut(&mut entry.cage);
            let before = allocation(&mesh.edges);
            let _ = super::stack_geometry::cage_edges(mesh);
            let added = allocation(&mesh.edges) - before + allocation(&mesh.corner_edges);
            entry.bytes += added;
            let cage = Arc::clone(&entry.cage);
            cache.bytes += added;
            cache.make_room(0, MAX_BYTES);
            return Some(cage);
        }
        Some(Arc::clone(&entry.cage))
    }

    pub(super) fn reserve(&self, key: Key) -> MutexGuard<'_, ()> {
        self.flights[key[0] as usize % self.flights.len()].lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn alias(&self, revision: Key, shared: Key) {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.aliases.len() >= 8192 {
            let Cache { aliases, entries, .. } = &mut *cache;
            aliases.retain(|_, key| entries.contains_key(key));
            if aliases.len() >= 8192 {
                aliases.clear();
            }
        }
        cache.aliases.insert(revision, shared);
    }

    pub(super) fn insert(&self, key: Key, render: &Arc<RenderMesh>, cage: &Arc<Mesh>, cost: usize) {
        let bytes = size_of::<(Key, Entry)>() + size_of::<RenderMesh>() + size_of::<Mesh>()
            + render_bytes(render) + cage_bytes(cage);
        if bytes > MAX_BYTES {
            return;
        }
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = cache.entries.remove(&key) {
            cache.bytes -= old.bytes;
        }
        cache.make_room(bytes, MAX_BYTES);
        cache.bytes += bytes;
        cache.clock += 1;
        let used = cache.clock;
        cache.entries.insert(key, Entry {
            cost,
            bytes,
            used,
            render: Arc::clone(render),
            cage: Arc::clone(cage),
        });
    }
}

fn allocation<T>(items: &Vec<T>) -> usize { items.capacity() * size_of::<T>() }

pub(in crate::blend_bridge) fn render_bytes(mesh: &RenderMesh) -> usize {
    mesh.positions.capacity() * size_of::<[f32; 3]>()
        + mesh.normals.capacity() * size_of::<[f32; 3]>()
        + mesh.indices.capacity() * size_of::<[u32; 3]>()
        + mesh.uv.capacity() * size_of::<[f32; 2]>()
        + mesh.tri_material.capacity() * size_of::<u32>()
        + mesh.tri_flags.capacity() * size_of::<u8>()
        + allocation(&mesh.attrs) + allocation(&mesh.slots)
}

fn cage_bytes(mesh: &Mesh) -> usize {
    let uv = |layers: &Vec<ba_blend::mesh::Float2Attribute>| {
        allocation(layers) + layers.iter().map(|layer| layer.name.capacity() + size_of_val(layer.values.as_ref())).sum::<usize>()
    };
    mesh.name.capacity() + allocation(&mesh.positions) + allocation(&mesh.edges)
        + allocation(&mesh.corner_verts) + allocation(&mesh.corner_edges) + allocation(&mesh.face_offsets)
        + size_of_val(mesh.uvs.as_ref()) + uv(&mesh.uv_maps) + uv(&mesh.float2_attributes)
        + allocation(&mesh.material_indices) + allocation(&mesh.sharp_face) + allocation(&mesh.sharp_edge)
        + allocation(&mesh.crease_edges) + allocation(&mesh.crease_vertices)
        + allocation(&mesh.vertex_groups) + mesh.vertex_groups.iter().map(String::capacity).sum::<usize>()
        + allocation(&mesh.weights) + mesh.weights.iter().map(allocation).sum::<usize>()
        + match &mesh.custom_normals {
            Some(CustomNormals::Encoded(_, data)) => allocation(data),
            Some(CustomNormals::Float(_, data)) => allocation(data),
            None => 0,
        }
        + allocation(&mesh.normals)
        + allocation(&mesh.colors) + mesh.colors.iter().map(|c| c.name.capacity() + allocation(&c.values)).sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{Kind, NativeEngine, ResetSpec};
    use std::collections::HashSet;

    #[test]
    fn shares_equal_subdivision_results_and_invalidates_changed_stacks() -> crate::dom::Result<()> {
        let bytes = ResetSpec { factory: true, ..Default::default() }.encode()?;
        let mut engine = NativeEngine::from_bytes(&bytes)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let source = engine.ptr(cube, "data")?.unwrap();
        engine.defer_edit_no_flush(|engine| {
            for i in 0..400 {
                let mesh = engine.copy_id(source)?;
                let object = engine.create_object(&format!("Subdivided {i}"), Some(mesh))?;
                let modifier = engine.create_modifier(object, "SUBSURF", "Subdivision")?;
                engine.set_json(modifier, "levels", serde_json::json!(1))?;
            }
            Ok(())
        })?;
        let file = engine.document();
        let objects: Vec<_> = file.objects().filter(|o| o.name.starts_with("Subdivided ")).collect();
        let skins = HashMap::new();
        let worlds = HashMap::new();
        let poses = HashMap::new();
        let cache = GeometryCache::default();
        let nodes = super::super::NodesContext::new(&objects, &skins, &worlds, &poses)
            .with_geometry_cache(Some(&cache));
        let slots = [[0; 16]];
        let mut keys = Vec::new();
        let mut remaining = 64_000_000;
        for object in &objects {
            let mut mesh = file.mesh(object.data).expect("independent authored mesh");
            let key = key(file, Some(&mesh), object, &slots).unwrap();
            let mut cage = None;
            let render = super::super::lower_in_with_cage_warnings(
                file, &mut mesh, object, &slots, None, &mut remaining, &nodes, Some(&mut cage), &mut Vec::new(),
            ).expect("subdivision succeeds");
            keys.push((key, render, cage.unwrap()));
        }
        assert_eq!(keys.iter().map(|(key, _, _)| *key).collect::<HashSet<_>>().len(), 400);
        let (_, first_render, first_cage) = &keys[0];
        for (key, render, cage) in &keys {
            assert!(Arc::ptr_eq(render, first_render));
            assert!(Arc::ptr_eq(cage, first_cage));
            let (cached_render, cached_cage) = cache.get(*key, &mut remaining).expect("unchanged object hits cache");
            assert!(Arc::ptr_eq(render, &cached_render));
            assert!(Arc::ptr_eq(cage, &cached_cage));
        }
        let object = objects.last().unwrap();
        let mut mesh = file.mesh(object.data)?;
        let mut cage = None;
        let changed_slots = [[2; 16]];
        let render = super::super::lower_in_with_cage_warnings(
            file, &mut mesh, object, &changed_slots, None, &mut remaining, &nodes,
            Some(&mut cage), &mut Vec::new(),
        )?;
        assert_eq!(render.slots, changed_slots);
        assert!(render.indices.is_shared_with(&first_render.indices));
        assert!(render.uv.is_shared_with(&first_render.uv));
        assert!(Arc::ptr_eq(&cage.unwrap(), first_cage));

        let modified = engine.find(Kind::Object, "Subdivided 399")?;
        let modifier = engine.modifiers(modified)?[0];
        engine.defer_edit_no_flush(|engine| engine.set_json(modifier, "levels", serde_json::json!(2)))?;
        let file = engine.document();
        let mut unchanged = 0;
        for object in file.objects().filter(|o| o.name.starts_with("Subdivided ")) {
            let key = key(file, None, &object, &slots).expect("local, unshaped geometry key");
            let cached = cache.get(key, &mut remaining);
            if object.old == modified.old() {
                assert!(cached.is_none(), "changed modifier must be evaluated");
            } else {
                assert!(cached.is_some(), "unrelated modifier edit emptied a cage");
                unchanged += 1;
            }
        }
        assert_eq!(unchanged, 399);
        Ok(())
    }
}

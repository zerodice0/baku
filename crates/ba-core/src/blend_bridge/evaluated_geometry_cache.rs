//! Geometry shared by scene lowering, polygon access, and export. A stack
//! can use this cache only when all of its inputs are represented in the key.
use super::{RenderMesh, modifier_visible};
use ba_blend::{Blend, mesh::{CustomNormals, Mesh}, scene::Object};
use ba_scene_graph::Id;
use std::{
    collections::HashMap,
    mem::{size_of, size_of_val},
    sync::{Arc, Mutex},
};

fn local_kind(kind: &str) -> bool {
    matches!(kind, "SUBSURF" | "EDGE_SPLIT" | "SMOOTH" | "DECIMATE" | "SOLIDIFY" | "TRIANGULATE" | "WEIGHTED_NORMAL")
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
    hash.update(&(object.material_slots.len() as u64).to_le_bytes());
    for m in object.modifiers.iter().filter(|m| modifier_visible(file, m)) {
        if !local_kind(&m.kind) && m.kind != "MIRROR" {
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
    hash_stack(file, object, &mut hash).then(|| *hash.finalize().as_bytes())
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

// The document owns the budget. Rayon workers and its script thread share
// entries, but a closed document does not pin cages until global eviction.
#[derive(Default)]
pub(in crate::blend_bridge) struct GeometryCache(Mutex<Cache>);

impl GeometryCache {
    pub(in crate::blend_bridge) fn get(
        &self, key: Key, remaining: &mut usize,
    ) -> Option<(Arc<RenderMesh>, Arc<Mesh>)> {
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Cache { entries, clock, .. } = &mut *cache;
        let entry = entries.get_mut(&key)?;
        *remaining = remaining.checked_sub(entry.cost)?;
        *clock += 1;
        entry.used = *clock;
        Some((Arc::clone(&entry.render), Arc::clone(&entry.cage)))
    }

    pub(super) fn insert(&self, key: Key, render: &Arc<RenderMesh>, cage: &Arc<Mesh>, cost: usize) {
        const MAX_BYTES: usize = 512 * 1024 * 1024;
        let bytes = size_of::<(Key, Entry)>() + size_of::<RenderMesh>() + size_of::<Mesh>()
            + render_bytes(render) + cage_bytes(cage);
        if bytes > MAX_BYTES {
            return;
        }
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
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

fn render_bytes(mesh: &RenderMesh) -> usize {
    allocation(&mesh.positions) + allocation(&mesh.normals) + allocation(&mesh.indices)
        + allocation(&mesh.uv) + allocation(&mesh.tri_material) + allocation(&mesh.tri_flags)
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
    fn retains_distinct_subdivision_results_for_400_meshes() -> crate::dom::Result<()> {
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
        assert_eq!(keys.iter().map(|(key, _, _)| *key).collect::<HashSet<_>>().len(),400);
        for (key, render, cage) in &keys {
            let (cached_render, cached_cage) = cache.get(*key, &mut remaining).expect("unchanged object hits cache");
            assert!(Arc::ptr_eq(render, &cached_render));
            assert!(Arc::ptr_eq(cage, &cached_cage));
        }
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

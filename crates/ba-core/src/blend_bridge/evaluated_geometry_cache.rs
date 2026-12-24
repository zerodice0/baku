//! Geometry shared by scene lowering, polygon access, and export. A stack
//! can use this cache only when all of its inputs are represented in the key.
use super::{RenderMesh, modifier_visible};
use ba_blend::{Blend, mesh::{CustomNormals, Mesh}, scene::Object};
use ba_scene_graph::Id;
use std::{cell::RefCell, collections::VecDeque, mem::{size_of, size_of_val}};

fn local_kind(kind: &str) -> bool {
    matches!(kind, "SUBSURF" | "EDGE_SPLIT" | "SMOOTH" | "DECIMATE" | "SOLIDIFY" | "TRIANGULATE" | "WEIGHTED_NORMAL")
}

pub(in crate::blend_bridge) fn object_local(file: &Blend<'_>, object: &Object) -> bool {
    object.modifiers.iter().filter(|m| modifier_visible(file, m)).all(|m| {
        local_kind(&m.kind) || (m.kind == "MIRROR" && file.get(m.old).is_some_and(|v| v.ptr("mirror_ob") == 0))
    })
}

pub(in crate::blend_bridge) fn hash_stack(file: &Blend<'_>, object: &Object, hash: &mut blake3::Hasher) -> bool {
    hash.update(&(object.material_slots.len() as u64).to_le_bytes());
    for m in object.modifiers.iter().filter(|m| modifier_visible(file, m)) {
        if !local_kind(&m.kind) && m.kind != "MIRROR" {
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

pub(super) fn key(file: &Blend<'_>, mesh: &Mesh, object: &Object, slots: &[Id]) -> Option<Key> {
    if object.hide_viewport && object.hide_render || mesh.old != object.data
        || !object.modifiers.iter().any(|m| modifier_visible(file, m))
    {
        return None;
    }
    let raw = file.get(mesh.old).filter(|v| v.ty() == "Mesh" && v.ptr("id.lib") == 0)?;
    let mut hash = blake3::Hasher::new();
    // An owned mesh revision is stable across object edits, frame seeks and
    // block overrides for sampled modifier/driver channels.
    hash.update(&mesh.old.to_le_bytes());
    hash.update(&file.id_revision(mesh.old)?.to_le_bytes());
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
        hash.update(&file.id_revision(raw.ptr("key"))?.to_le_bytes());
        hash.update(&(mesh.normals.len() as u64).to_le_bytes());
        hash.update(&[u8::from(mesh.custom_normals.is_some())]);
        for value in mesh.positions.iter().flatten() {
            hash.update(&value.to_bits().to_le_bytes());
        }
    }
    hash_stack(file, object, &mut hash).then(|| *hash.finalize().as_bytes())
}

struct Entry {
    key: Key,
    cost: usize,
    bytes: usize,
    render: RenderMesh,
    cage: Mesh,
}

#[derive(Default)]
struct Cache {
    entries: VecDeque<Entry>,
    bytes: usize,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

pub(super) fn get(key: Key, remaining: &mut usize) -> Option<(RenderMesh, Mesh)> {
    CACHE.with_borrow_mut(|cache| {
        let index = cache.entries.iter().position(|entry| entry.key == key && entry.cost <= *remaining)?;
        let entry = cache.entries.remove(index).unwrap();
        *remaining -= entry.cost;
        let result = (entry.render.clone(), entry.cage.clone());
        cache.entries.push_front(entry);
        Some(result)
    })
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

pub(super) fn insert(key: Key, render: &RenderMesh, cage: &Mesh, cost: usize) {
    const MAX_BYTES: usize = 64 * 1024 * 1024;
    const MAX_ENTRIES: usize = 128;
    let bytes = size_of::<Entry>() + render_bytes(render) + cage_bytes(cage);
    if bytes > MAX_BYTES {
        return;
    }
    CACHE.with_borrow_mut(|cache| {
        while cache.bytes + bytes > MAX_BYTES || cache.entries.len() >= MAX_ENTRIES {
            cache.bytes -= cache.entries.pop_back().unwrap().bytes;
        }
        cache.bytes += bytes;
        cache.entries.push_front(Entry { key, cost, bytes, render: render.clone(), cage: cage.clone() });
    });
}

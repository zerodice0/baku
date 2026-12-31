//! Geometry shared by scene lowering, polygon access, and export. A stack
//! can use this cache only when all of its inputs are represented in the key.
use super::{CageRender, RenderMesh, modifier_visible};
use ba_blend::{Blend, mesh::{CustomNormals, Mesh}, scene::Object};
use ba_scene_graph::{Id, MeshArray};
use glam::Mat4;
use std::{
    collections::HashMap,
    mem::{size_of, size_of_val},
    sync::{Arc, Mutex, MutexGuard},
};

fn local_kind(kind: &str) -> bool {
    matches!(kind, "SUBSURF" | "EDGE_SPLIT" | "SMOOTH" | "DECIMATE" | "SOLIDIFY" | "TRIANGULATE" | "WEIGHTED_NORMAL")
}

pub(in crate::blend_bridge) fn independent(file: &Blend<'_>, m: &ba_blend::scene::ModifierSummary) -> bool {
    let kind = m.kind.as_str();
    if local_kind(kind) {
        return true;
    }
    if !matches!(kind, "MIRROR" | "ARRAY" | "BEVEL" | "DISPLACE" | "SIMPLE_DEFORM" | "WELD") {
        return false;
    }
    m.value(file).is_some_and(|v| match kind {
        "MIRROR" => v.ptr("mirror_ob") == 0,
        "ARRAY" => v.ptr("start_cap") == 0 && v.ptr("end_cap") == 0
            && (v.int("offset_type") & 4 == 0 || v.ptr("offset_ob") == 0)
            && matches!(v.int("fit_type"), 0 | 1),
        "BEVEL" => v.ptr("custom_profile") == 0,
        "DISPLACE" => v.ptr("texture") == 0,
        "SIMPLE_DEFORM" => v.ptr("origin") == 0,
        "WELD" => true,
        _ => false,
    })
}

/// Changing only the object matrix leaves these modifier inputs unchanged.
pub(in crate::blend_bridge) fn transform_independent(file: &Blend<'_>, object: &Object) -> bool {
    object.modifiers.iter().filter(|m| modifier_visible(file, m)).all(|m| independent(file, m))
}

pub(in crate::blend_bridge) fn hash_active_shape(file: &Blend<'_>, object: &Object, hash: &mut blake3::Hasher) {
    let locked = super::super::shapes::locked_key(file, object.old);
    hash.update(&locked.map_or(0, |index| index as u64 + 1).to_le_bytes());
}

pub(in crate::blend_bridge) fn hash_stack(file: &Blend<'_>, object: &Object, hash: &mut blake3::Hasher) -> bool {
    hash_stack_impl(file, object, hash, false)
}

fn hash_stack_impl(file: &Blend<'_>, object: &Object, hash: &mut blake3::Hasher, extended: bool) -> bool {
    hash_stack_with_worlds(file, object, hash, extended, None)
}

type Worlds = HashMap<u64, Mat4>;

/// A direct local Boolean operand with no evaluated mesh dependencies. Other
/// operands can observe shape keys, external files, other stacks or a
/// collection's instance tree and cannot use this revision key.
fn boolean_input(
    file: &Blend<'_>, modifier: ba_blend::Value<'_>, owner: &Object,
    worlds: &Worlds, hash: &mut blake3::Hasher,
) -> Option<()> {
    if !matches!(modifier.int("solver"), 1 | 2) || modifier.int("flag") & 2 == 0 {
        return None;
    }
    let ptr = modifier.ptr("object");
    let raw = file.get(ptr).filter(|v| v.ty() == "Object" && v.ptr("id.lib") == 0)?;
    let operand = file.object(ptr)?;
    if operand.old == owner.old || operand.ty != super::super::ObjectType::Mesh
        || raw.ptr("modifiers.first") != 0
    {
        return None;
    }
    let data = file.get(operand.data)
        .filter(|v| v.ty() == "Mesh" && v.ptr("id.lib") == 0 && v.ptr("key") == 0)?;
    hash.update(&data.old().to_le_bytes());
    hash.update(&file.id_revision(data.old())?.to_le_bytes());
    hash.update(&file.get(owner.old)?.int("totcol").to_le_bytes());
    hash.update(&operand.material_slots.len().to_le_bytes());
    for slot in &operand.material_slots {
        hash.update(&slot.material.to_le_bytes());
    }
    // Use the same sampled matrices as operand decoding, including any
    // constraints, drivers and parents, rather than hashing Object fields.
    for old in [owner.old, operand.old] {
        for v in worlds.get(&old)?.to_cols_array() {
            hash.update(&v.to_bits().to_le_bytes());
        }
    }
    Some(())
}

fn hash_stack_with_worlds(
    file: &Blend<'_>, object: &Object, hash: &mut blake3::Hasher,
    extended: bool, worlds: Option<&Worlds>,
) -> bool {
    hash.update(&(object.material_slots.len() as u64).to_le_bytes());
    for m in object.modifiers.iter().filter(|m| modifier_visible(file, m)) {
        if !(local_kind(&m.kind) || m.kind == "MIRROR"
            || (extended || m.kind == "BEVEL") && independent(file, m)
            || m.kind == "BOOLEAN" && worlds.is_some())
        {
            // External cache modifiers cannot use a local stack key. Scene
            // reuse checks ExternalCacheInputs and explicit updates reread them.
            return false;
        }
        let Some(record) = m.value(file) else { return false };
        // Skip the embedded list links: insertion order/addresses are not
        // settings. The remaining record includes the merged RNA samples.
        let settings = &record.bytes()[2 * file.header().pointer_size..];
        hash.update(&(settings.len() as u64).to_le_bytes());
        hash.update(settings);
        if m.kind == "BOOLEAN"
            && worlds.and_then(|worlds| boolean_input(file, record, object, worlds, hash)).is_none()
        {
            return false;
        }
        if m.kind == "BEVEL" {
            let Some(owner) = file.get(object.old) else { return false; };
            hash.update(&owner.int("totcol").to_le_bytes());
        }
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

/// Only these stacks use the same inputs in both modes when enabled in both.
pub(in crate::blend_bridge) fn mode_independent(file: &Blend<'_>, object: &Object) -> bool {
    object.modifiers.iter().all(|m| row_modifier(file, m, false))
}

pub(in crate::blend_bridge) fn row_modifier(
    file: &Blend<'_>, m: &ba_blend::scene::ModifierSummary, allow_skin: bool,
) -> bool {
    m.show_viewport == m.show_render && (!m.show_render || match m.kind.as_str() {
        "ARMATURE" => allow_skin,
        "ARRAY" | "MIRROR" | "SOLIDIFY" | "WELD" | "DISPLACE" => independent(file, m),
        "SUBSURF" => m.levels == m.render_levels,
        _ => false,
    })
}

pub(super) type Key = [u8; 32];

/// Diagnostics may depend on the name and on how much budget reaches the
/// stack. A partial cage is not a successful result or a cross-owner alias.
pub(super) fn diagnostic_key(revision: Key, name: &str, budget: usize) -> Key {
    let mut hash = blake3::Hasher::new();
    hash.update(b"local stack diagnostics");
    hash.update(&revision);
    hash.update(&budget.to_le_bytes());
    hash.update(name.as_bytes());
    *hash.finalize().as_bytes()
}

pub(in crate::blend_bridge) fn diagnostic_content_key(content: Key, object: &Object, mesh: &Mesh, budget: usize) -> Key {
    let mut hash = blake3::Hasher::new();
    hash.update(b"local stack diagnostic contents");
    hash.update(&content);
    hash.update(&object.old.to_le_bytes());
    hash.update(&mesh.old.to_le_bytes());
    slice(&mut hash, mesh.name.as_bytes());
    hash.update(&budget.to_le_bytes());
    hash.update(object.name.as_bytes());
    *hash.finalize().as_bytes()
}

pub(in crate::blend_bridge) fn key(
    file: &Blend<'_>, mesh: Option<&Mesh>, object: &Object, slots: &[Id],
) -> Option<Key> {
    key_with_worlds(file, mesh, object, slots, None)
}

pub(in crate::blend_bridge) fn key_with_worlds(
    file: &Blend<'_>, mesh: Option<&Mesh>, object: &Object, slots: &[Id], worlds: Option<&Worlds>,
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
    hash.update(&object.old.to_le_bytes());
    hash.update(&mesh_old.to_le_bytes());
    hash.update(&file.id_revision(mesh_old)?.to_le_bytes());
    let mode_independent = object.modifiers.iter().all(|m| {
        row_modifier(file, m, false)
            || m.kind == "BOOLEAN" && m.value(file).is_some_and(|raw| {
                // The sampled viewport Object normalizes show_render.
                // The DNA mode bits still describe both visibility settings.
                let mode = raw.int("mode");
                (mode & 1 != 0) == (mode & 2 != 0)
            })
    });
    let mode = if mode_independent { 2 }
        else { u8::from(file.evaluation() == ba_blend::scene::InstanceMode::Render) };
    hash.update(&[mode,u8::from(super::paint_provenance(file,object))]);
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
    hash_stack_with_worlds(file, object, &mut hash, true, worlds).then(|| *hash.finalize().as_bytes())
}

/// Keys under different Blender IDs may still describe the same local stack.
/// Only opt in when there are no unresolved attributes or external pointers.
pub(in crate::blend_bridge) fn content_key(file: &Blend<'_>, mesh: &Mesh, object: &Object, slots: &[Id]) -> Option<Key> {
    let mut hash = blake3::Hasher::new();
    hash.update(b"local mesh contents");
    let mode = if mode_independent(file, object) { 2 }
        else { u8::from(file.evaluation() == ba_blend::scene::InstanceMode::Render) };
    hash.update(&[mode,u8::from(super::paint_provenance(file,object))]);
    hash.update(&super::super::simplify_subdiv_cap(file).unwrap_or(u32::MAX).to_le_bytes());
    hash.update(&slots.len().to_le_bytes());
    for modifier in object.modifiers.iter().filter(|m| modifier_visible(file, m)) {
        if !independent(file, modifier)
            || super::stack_ops::lookup(&modifier.kind).is_some()
        {
            return None;
        }
        if modifier.kind == "BEVEL" {
            let record = modifier.value(file)?;
            // Weight limiting can look up arbitrary stored float attributes.
            if record.int("lim_flags") & 16 != 0 {
                return None;
            }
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
            let active = Arc::ptr_eq(&mesh.uvs, &layer.values);
            hash.update(&[layer.domain as u8, u8::from(active)]);
            if !active {
                slice(&mut hash, &layer.values);
            }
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
    super::super::hash_bytes(hash, bytemuck::cast_slice(values));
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

pub(in crate::blend_bridge) fn preview_key(mesh: &Mesh) -> Key {
    let mut hash = blake3::Hasher::new();
    hash.update(&[u8::from(mesh.custom_normals.is_some())]);
    hash.update(&mesh.positions.len().to_le_bytes());
    slice(&mut hash, &mesh.face_offsets);
    slice(&mut hash, &mesh.corner_verts);
    slice(&mut hash, &mesh.sharp_face);
    slice(&mut hash, &mesh.material_indices);
    *hash.finalize().as_bytes()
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
    render: Option<Arc<RenderMesh>>,
    prepared_conversion: Option<CageRender>,
    cage: Arc<Mesh>,
    warnings: Box<[String]>,
}

struct Alias {
    entry: Key,
    owner: u64,
}

#[derive(Default)]
struct RenderStreams {
    indices: HashMap<Key, Key>,
    uv: HashMap<Key, Key>,
    materials: HashMap<Key, Key>,
    flags: HashMap<Key, Key>,
}

#[derive(Default)]
struct Cache {
    entries: HashMap<Key, Entry>,
    aliases: HashMap<Key, Alias>,
    streams: RenderStreams,
    stream_users: HashMap<usize, usize>,
    isolated_failures: HashMap<u64, (Key, Arc<[String]>)>,
    bytes: usize,
    clock: u64,
}

impl Cache {
    fn remove(&mut self, key: &Key) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes -= entry.bytes - entry.render.as_deref().map_or(0, |render| {
                release_streams(&mut self.stream_users, render)
            });
        }
    }

    fn make_room(&mut self, protected_bytes: usize) {
        if self.bytes <= MAX_BYTES {
            return;
        }
        // Evict a batch only on pressure. Gets stay O(1) even when every
        // object has its own mesh and modifier stack.
        let mut ages: Vec<_> = self.entries.iter().map(|(&key, value)| (value.used, key)).collect();
        ages.sort_unstable();
        let limit = protected_bytes.max(MAX_BYTES * 7 / 8);
        for (_, key) in ages {
            if self.bytes <= limit {
                break;
            }
            self.remove(&key);
        }
    }
}

pub(in crate::blend_bridge) const MAX_BYTES: usize = 128 * 1024 * 1024;

// The document owns the budget. Rayon workers and its script thread share
// entries, but closing it releases all evaluated geometry.
#[derive(Default)]
pub(in crate::blend_bridge) struct GeometryCache {
    cache: Mutex<Cache>,
    pub(in crate::blend_bridge) topology: super::super::geometry::TopologyCache,
    pub(super) exact_overlap: crate::bmesh::ExactOverlapCache,
    pub(super) manifold_input: super::boolean::manifold::ImportCache,
    replay_frames: Mutex<HashMap<u64,(String,i32)>>,
    // Only independent stacks take these locks; they cannot reenter through
    // another object's dependency. Unrelated meshes normally build in parallel.
    flights: [Mutex<()>; 32],
}

impl GeometryCache {
    pub(in crate::blend_bridge) fn fluid_replay_frame(&self,domain:ba_blend::Value<'_>)->Option<i32> {
        let frames=self.replay_frames.lock().unwrap_or_else(|e|e.into_inner());
        let (path,frame)=frames.get(&domain.old())?;
        (path==domain.string("cache_directory")).then_some(*frame)
    }
    pub(in crate::blend_bridge) fn remember_fluid_frame(&self,domain:ba_blend::Value<'_>,frame:i32) {
        let mut frames=self.replay_frames.lock().unwrap_or_else(|e|e.into_inner());
        let path=domain.string("cache_directory");
        if let Some((old,previous))=frames.get_mut(&domain.old()) && old==path {
            *previous=frame;
        } else {
            frames.insert(domain.old(),(path.into(),frame));
        }
    }
    pub(in crate::blend_bridge) fn reclaim(&self) {
        *self.cache.lock().unwrap_or_else(|e| e.into_inner()) = Cache::default();
        self.exact_overlap.clear();
        self.manifold_input.clear();
        self.topology.clear();
    }

    pub(in crate::blend_bridge) fn isolated_failure(&self, owner: u64, key: Key) -> Option<Arc<[String]>> {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let (input, warnings) = cache.isolated_failures.get(&owner)?;
        (*input == key).then(|| Arc::clone(warnings))
    }

    pub(in crate::blend_bridge) fn remember_isolated_failure(&self, owner: u64, key: Key, warnings: &[String]) {
        if warnings.len() > 64 || warnings.iter().map(String::len).sum::<usize>() > 4096 {
            return;
        }
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let failures = &mut cache.isolated_failures;
        if failures.len() >= 64 && !failures.contains_key(&owner) {
            failures.clear();
        }
        failures.insert(owner, (key, warnings.into()));
    }

    pub(in crate::blend_bridge) fn get(
        &self, key: Key, remaining: &mut usize, warnings: &mut Vec<String>,
    ) -> Option<(Arc<RenderMesh>, Arc<Mesh>)> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let Cache { entries, aliases, clock, .. } = &mut *cache;
        let entry = entries.get_mut(aliases.get(&key).map_or(&key, |alias| &alias.entry))?;
        let render = entry.render.as_ref()?;
        *remaining = remaining.checked_sub(entry.cost)?;
        *clock += 1;
        entry.used = *clock;
        warnings.extend_from_slice(&entry.warnings);
        Some((Arc::clone(render), Arc::clone(&entry.cage)))
    }

    pub(super) fn prepared_polygon(&self, key: Key) -> Option<(Arc<Mesh>, CageRender, usize)> {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let entry = cache.entries.get(cache.aliases.get(&key).map_or(&key, |alias| &alias.entry))?;
        Some((Arc::clone(&entry.cage), entry.prepared_conversion?, entry.cost))
    }

    pub(in crate::blend_bridge) fn diagnostic_polygon(
        &self, revision: Key, name: &str, remaining: &mut usize, warnings: &mut Vec<String>,
    ) -> Option<Arc<Mesh>> {
        let key = diagnostic_key(revision, name, *remaining);
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let Cache { entries, aliases, clock, .. } = &mut *cache;
        let entry = entries.get_mut(aliases.get(&key).map_or(&key, |alias| &alias.entry))?;
        *remaining = remaining.checked_sub(entry.cost)?;
        *clock += 1;
        entry.used = *clock;
        warnings.extend_from_slice(&entry.warnings);
        Some(Arc::clone(&entry.cage))
    }

    /// Borrow the generated columns without materializing missing edge indices.
    pub(in crate::blend_bridge) fn polygon(&self, key: Key, remaining: Option<&mut usize>) -> Option<Arc<Mesh>> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let key = cache.aliases.get(&key).map_or(key, |alias| alias.entry);
        let entry = cache.entries.get(&key)?;
        if let Some(remaining) = remaining {
            *remaining = remaining.checked_sub(entry.cost)?;
        }
        cache.clock += 1;
        let used = cache.clock;
        let entry = cache.entries.get_mut(&key).unwrap();
        entry.used = used;
        Some(Arc::clone(&entry.cage))
    }

    pub(super) fn reserve(&self, key: Key) -> MutexGuard<'_, ()> {
        self.flights[key[0] as usize % self.flights.len()].lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(in crate::blend_bridge) fn alias(&self, revision: Key, shared: Key, owner: u64) {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.aliases.len() >= 8192 {
            let Cache { aliases, entries, .. } = &mut *cache;
            aliases.retain(|_, alias| entries.contains_key(&alias.entry));
            if aliases.len() >= 8192 {
                aliases.clear();
                entries.clear();
                cache.stream_users.clear();
                cache.bytes = 0;
            }
        }
        if cache.entries.contains_key(&shared) {
            cache.aliases.insert(revision, Alias { entry: shared, owner });
        }
    }

    pub(in crate::blend_bridge) fn retain_owners(&self, contains: impl Fn(u64) -> bool) {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let before = cache.aliases.len();
        cache.aliases.retain(|_, alias| contains(alias.owner));
        if cache.aliases.len() == before {
            return;
        }
        let live: std::collections::HashSet<_> =
            cache.aliases.values().map(|alias| alias.entry).collect();
        let Cache { entries, stream_users, bytes, .. } = &mut *cache;
        entries.retain(|key, entry| {
            if live.contains(key) {
                return true;
            }
            *bytes -= entry.bytes - entry.render.as_deref().map_or(0, |render| {
                release_streams(stream_users, render)
            });
            false
        });
    }

    pub(super) fn insert(&self, key: Key, render: &mut Arc<RenderMesh>, cage: &Arc<Mesh>, cost: usize, warnings: &[String]) {
        let warning_bytes = size_of_val(warnings) + warnings.iter().map(String::len).sum::<usize>();
        let private_bytes = size_of::<(Key, Entry)>() + size_of::<RenderMesh>() + size_of::<Mesh>()
            + cage_bytes(cage) + warning_bytes;
        if private_bytes + render_bytes(render) > MAX_BYTES {
            return;
        }
        let [indices, uv, materials, flags] = [
            stream_key(&render.indices), stream_key(&render.uv),
            stream_key(&render.tri_material), stream_key(&render.tri_flags),
        ];
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.remove(&key);
        let Cache { streams, entries, .. } = &mut *cache;
        let mesh = Arc::make_mut(render);
        share_stream(&mut streams.indices, entries, &mut mesh.indices, indices, key, |source| &source.indices);
        share_stream(&mut streams.uv, entries, &mut mesh.uv, uv, key, |source| &source.uv);
        share_stream(&mut streams.materials, entries, &mut mesh.tri_material, materials, key, |source| &source.tri_material);
        share_stream(&mut streams.flags, entries, &mut mesh.tri_flags, flags, key, |source| &source.tri_flags);
        let mut already_accounted = 0;
        for (address, size) in render_streams(render) {
            let users = cache.stream_users.entry(address).or_default();
            if *users != 0 {
                already_accounted += size;
            }
            *users += 1;
        }
        let bytes = private_bytes + render_bytes(render);
        cache.bytes += bytes - already_accounted;
        cache.clock += 1;
        let used = cache.clock;
        cache.entries.insert(key, Entry {
            cost,
            bytes,
            used,
            render: Some(Arc::clone(render)),
            prepared_conversion: None,
            cage: Arc::clone(cage),
            warnings: warnings.into(),
        });
        cache.make_room(bytes.min(MAX_BYTES));
    }

    pub(in crate::blend_bridge) fn insert_polygon(
        &self, key: Key, cage: &Arc<Mesh>, cost: usize, prepared_conversion: Option<CageRender>,
    ) {
        let bytes = size_of::<(Key, Entry)>() + size_of::<Mesh>() + cage_bytes(cage);
        if bytes > MAX_BYTES {
            return;
        }
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.entries.contains_key(&key) {
            return;
        }
        cache.bytes += bytes;
        cache.clock += 1;
        let used = cache.clock;
        cache.entries.insert(key, Entry {
            cost,
            bytes,
            used,
            render: None,
            prepared_conversion,
            cage: Arc::clone(cage),
            warnings: Default::default(),
        });
        cache.make_room(bytes);
    }
}

fn render_streams(mesh: &RenderMesh) -> impl Iterator<Item = (usize, usize)> {
    fn allocation<T>(stream: &MeshArray<T>) -> (usize, usize) {
        (stream.as_slice().as_ptr() as usize, stream.capacity() * size_of::<T>())
    }
    [
        allocation(&mesh.indices), allocation(&mesh.uv),
        allocation(&mesh.tri_material), allocation(&mesh.tri_flags),
    ].into_iter().filter(|&(_, size)| size != 0)
}

// Account for a shared allocation until its last cache entry is removed,
// regardless of which entry first stored it.
fn release_streams(users: &mut HashMap<usize, usize>, mesh: &RenderMesh) -> usize {
    let mut still_accounted = 0;
    for (address, size) in render_streams(mesh) {
        let std::collections::hash_map::Entry::Occupied(mut users) = users.entry(address) else {
            unreachable!("a cached render stream must be accounted for");
        };
        if *users.get() == 1 {
            users.remove();
        } else {
            *users.get_mut() -= 1;
            still_accounted += size;
        }
    }
    still_accounted
}

fn stream_key<T: bytemuck::NoUninit>(stream: &MeshArray<T>) -> Option<Key> {
    let bytes = bytemuck::cast_slice(stream.as_slice());
    (bytes.len() >= 256).then(|| *blake3::hash(bytes).as_bytes())
}

fn share_stream<T: bytemuck::NoUninit>(
    lookup: &mut HashMap<Key, Key>,
    entries: &HashMap<Key, Entry>,
    stream: &mut MeshArray<T>,
    hash: Option<Key>,
    owner: Key,
    get: impl Fn(&RenderMesh) -> &MeshArray<T>,
) {
    let Some(hash) = hash else { return; };
    if let Some(source) = lookup.get(&hash).and_then(|key| entries.get(key))
        .and_then(|entry| entry.render.as_deref())
    {
        let existing = get(source);
        if bytemuck::cast_slice::<T, u8>(existing.as_slice())
            == bytemuck::cast_slice::<T, u8>(stream.as_slice())
        {
            *stream = existing.clone();
            return;
        }
    }
    if lookup.len() >= 4096 {
        lookup.retain(|_, key| entries.contains_key(key));
        if lookup.len() >= 4096 {
            lookup.clear();
        }
    }
    // Store only an entry key, never a second owner of an evicted stream.
    lookup.insert(hash, owner);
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

pub(in crate::blend_bridge) fn cage_bytes(mesh: &Mesh) -> usize {
    let uv = |layers: &Vec<ba_blend::mesh::Float2Attribute>| {
        allocation(layers) + layers.iter().map(|layer| layer.name.capacity() + size_of_val(layer.values.as_ref())).sum::<usize>()
    };
    fn column<T>(items: &ba_blend::mesh::MeshColumn<T>) -> usize { items.capacity() * size_of::<T>() }
    mesh.name.capacity() + column(&mesh.positions) + column(&mesh.edges)
        + column(&mesh.corner_verts) + column(&mesh.corner_edges) + column(&mesh.face_offsets)
        + size_of_val(mesh.uvs.as_ref()) + uv(&mesh.uv_maps) + uv(&mesh.float2_attributes)
        + column(&mesh.material_indices) + column(&mesh.sharp_face) + column(&mesh.sharp_edge)
        + column(&mesh.crease_edges) + column(&mesh.crease_vertices)
        + allocation(&mesh.vertex_groups) + mesh.vertex_groups.iter().map(String::capacity).sum::<usize>()
        + mesh.weights.allocated_bytes()
        + match &mesh.custom_normals {
            Some(CustomNormals::Encoded(_, data)) => allocation(data),
            Some(CustomNormals::Float(_, data)) => allocation(data),
            None => 0,
        }
        + column(&mesh.normals)
        + allocation(&mesh.colors) + mesh.colors.iter().map(|c| c.name.capacity() + allocation(&c.values)).sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{Kind, NativeEngine, ResetSpec};
    use std::collections::HashSet;

    #[test]
    fn distinct_positions_share_only_matching_render_streams() {
        let cache = GeometryCache::default();
        let cage = Arc::new(Mesh::default());
        let render = |z| Arc::new(RenderMesh {
            positions: vec![[0., 0., z], [1., 0., z], [0., 1., z]].into(),
            indices: vec![[0, 1, 2]; 256].into(),
            uv: vec![[0., 0.], [1., 0.], [0., 1.]].repeat(256).into(),
            tri_material: vec![0; 256].into(),
            tri_flags: vec![1; 256].into(),
            ..Default::default()
        });
        let mut a = render(1.);
        let mut b = render(2.);
        Arc::make_mut(&mut b).uv[1][0] = 0.5;
        cache.insert([1; 32], &mut a, &cage, 1, &[]);
        cache.insert([2; 32], &mut b, &cage, 1, &[]);
        assert!(a.indices.is_shared_with(&b.indices));
        assert!(a.tri_material.is_shared_with(&b.tri_material));
        assert!(a.tri_flags.is_shared_with(&b.tri_flags));
        assert!(!a.uv.is_shared_with(&b.uv));
        assert_ne!(a.positions, b.positions);
    }

    #[test]
    fn removing_an_owner_releases_only_its_unshared_evaluation() {
        let cache = GeometryCache::default();
        let mut render = Arc::new(RenderMesh::default());
        let cage = Arc::new(Mesh::default());
        cache.insert([1; 32], &mut render, &cage, 7, &[]);
        cache.alias([2; 32], [1; 32], 2);
        cache.alias([3; 32], [1; 32], 3);
        let mut other = Arc::new(RenderMesh::default());
        cache.insert([4; 32], &mut other, &cage, 8, &[]);
        cache.alias([5; 32], [4; 32], 5);

        cache.retain_owners(|owner| owner == 3);
        assert!(cache.polygon([3; 32], None).is_some());
        assert!(cache.polygon([2; 32], None).is_none());
        assert!(cache.polygon([5; 32], None).is_none());
        assert!(cache.polygon([4; 32], None).is_none());

        cache.retain_owners(|_| false);
        assert_eq!(Arc::strong_count(&render), 1);
        assert_eq!(Arc::strong_count(&cage), 1);
    }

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
            let (cached_render, cached_cage) = cache.get(*key, &mut remaining, &mut Vec::new()).expect("unchanged object hits cache");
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
            let cached = cache.get(key, &mut remaining, &mut Vec::new());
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

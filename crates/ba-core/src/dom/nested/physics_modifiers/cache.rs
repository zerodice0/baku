use super::{Edit, Handle, Key, NativeEngine, Result, ShimError, Value, delete_graph, point_cache};
use super::super::{
    particle_cache::{ptr_channel, remove_frames},
    point_cache_disk::{self, DiskOutput},
};
use crate::{blend_bridge::PhysicsHistory, dom::session_jobs::JobControl};
use std::path::Path;
use std::collections::{BTreeMap, HashMap};

const BAKED: i64 = 1;
const DISK_CACHE: i64 = 1 << 6;
const EXTERNAL: i64 = 1 << 9;
const OUTDATED: i64 = 1 << 1;
const VALID: i64 = 1 << 2;
const BAKING: i64 = 1 << 3;
const FRAMES_SKIPPED: i64 = 1 << 8;
const FINISH_BAKE: i64 = !(OUTDATED | BAKING | FRAMES_SKIPPED);

type ApplyBake = Box<dyn FnOnce(&mut NativeEngine) -> Result<()> + Send>;

fn deformable_slot<'a>(owner: Value<'a>, modifier: Value<'a>) -> Option<Value<'a>> {
    match modifier.ty() {
        "ClothModifierData" => modifier.follow("point_cache"),
        "SoftbodyModifierData" => {
            let soft = owner.follow("soft")?;
            soft.follow("shared").unwrap_or(soft).follow("pointcache")
        }
        _ => None,
    }
}

struct Slot<'a> {
    record: Value<'a>,
    field: &'static str,
    mirror: Option<Value<'a>>,
}

fn has_particle_cache(psys: Value<'_>) -> bool {
    psys.follow("part").is_some_and(|part| match part.int("type") {
        0 => !matches!(part.int("phystype"), 0 | 2),
        2 => psys.int("flag") & 4 != 0,
        _ => false,
    })
}

fn active_slot<'a>(owner: Value<'a>, cache: u64) -> Option<Slot<'a>> {
    let make = |record: Value<'a>, field, mirror| {
        (record.ptr(field) == cache).then_some(Slot { record, field, mirror })
    };
    if owner.ty() == "Scene" {
        let world = owner.follow("rigidbody_world")?;
        return match world.follow("shared") {
            Some(shared) => make(shared, "pointcache", Some(world)),
            None => make(world, "pointcache", None),
        };
    }
    if let Some(soft) = owner.follow("soft") {
        let slot = match soft.follow("shared") {
            Some(shared) => make(shared, "pointcache", Some(soft)),
            None => make(soft, "pointcache", None),
        };
        if slot.is_some() { return slot; }
    }
    for psys in owner.list("particlesystem") {
        if !has_particle_cache(psys) { continue; }
        if let Some(slot) = make(psys, "pointcache", psys.follow("clmd")) { return Some(slot); }
    }
    for modifier in owner.list("modifiers") {
        let slot = match modifier.ty() {
            "ClothModifierData" => make(modifier, "point_cache", None),
            "FluidModifierData" => modifier.follow("domain").and_then(|domain| make(domain, "point_cache", None)),
            "DynamicPaintModifierData" => modifier.follow("canvas").and_then(|canvas| {
                canvas.list("surfaces").find_map(|surface| make(surface, "pointcache", None))
            }),
            _ => None,
        };
        if slot.is_some() { return slot; }
    }
    None
}

fn raw_ptr(e: &mut Edit<'_>, key: Key, field: &str, index: usize, old: u64) -> Result<()> {
    let h = e.file.header();
    let offset = index * h.pointer_size;
    let bytes = e.field(key, field)?;
    crate::dom::edit::write_uint(h.endian, &mut bytes[offset..offset + h.pointer_size], old)
}

fn set_active(e: &mut Edit<'_>, slot: &Slot<'_>, owner: u64, active: u64, first: u64, last: u64) -> Result<()> {
    raw_ptr(e, Key::data(owner, slot.record.old()), slot.field, 0, active)?;
    if let Some(mirror) = slot.mirror {
        let key = Key::data(owner, mirror.old());
        let field = if mirror.ty() == "ClothModifierData" { "point_cache" } else { "pointcache" };
        if mirror.field(field).is_some() {
            e.ptr(key, field, active)?;
        }
        for (field, value) in [("ptcaches.first", first), ("ptcaches.last", last)] {
            if mirror.ty() != "ClothModifierData" && mirror.field(field).is_some() {
                e.ptr(key, field, value)?;
            }
        }
    }
    Ok(())
}

impl NativeEngine {
    pub fn point_cache_editable(&self, cache: Handle, edit_list: bool) -> bool {
        let Ok(data) = self.value(cache) else { return false; };
        if data.ty() != "PointCache" { return false; }
        let Ok(owner) = self.handle(Key::id(cache.owner())) else { return false; };
        let Ok(owner) = self.value(owner) else { return false; };
        (!edit_list && data.int("flag") & DISK_CACHE != 0)
            || (owner.ptr("id.lib") == 0 && owner.ptr("id.override_library") == 0)
    }

    pub fn point_cache_bake_from_cache(&mut self, cache: Handle) -> Result<()> {
        let flag = self.value(cache)?.int("flag");
        self.edit(|e| e.int(cache.key, "flag", flag | BAKED))
    }

    fn point_cache_bake_deformable(
        &mut self, scene: Handle, object: Handle, modifier: Handle, bake: bool,
        cancelled: impl FnMut() -> bool, write: &mut DiskOutput<'_>,
    ) -> Result<()> {
        let object_value = self.value(object)?;
        let modifier_value = self.value(modifier)?;
        let Some(cache) = deformable_slot(object_value, modifier_value) else { return Ok(()); };
        let flags = cache.int("flag");
        if flags & (BAKED | EXTERNAL) != 0 || object_value.ptr("id.lib") != 0 { return Ok(()); }
        let disk = if flags & DISK_CACHE != 0 {
            Some(self.disk_point_cache(self.handle(Key::data(object.old(), cache.old()))?)?)
        } else { None };
        let scene = self.value(scene)?;
        let cloth = modifier_value.ty()=="ClothModifierData";
        let key = Key::data(object.old(), cache.old());
        let start = cache.int("startframe") as i32;
        let end = (if bake { cache.int("endframe") } else { scene.int("r.cfra").min(cache.int("endframe")) }) as i32;
        let step = (cache.int("step") as i32).max(1);
        if end < start { return Ok(()); }
        let file = self.document();
        let ob = file.object(object.old()).ok_or_else(||ShimError::missing("deformable object"))?;
        let path = self.file_path();
        let dir = Path::new(&path).parent().unwrap_or_else(||Path::new("."));
        let endian = if disk.is_some() { ba_blend::Endian::Little } else { file.header().endian };
        let mut frames = Vec::new();
        let mut disk_error = None;
        let mut flushed = None;
        let mut bytes = Vec::new();
        let mask = if cloth {0b10110} else {0b110};
        PhysicsHistory::bake_deformable(file, dir, scene, &ob, modifier_value, [start,end,step], cancelled,
            |frame, positions, velocities, targets| {
                let encode = |atoms: &mut dyn Iterator<Item=[f32;3]>| {
                    let mut bytes = Vec::with_capacity(12*positions.len());
                    for point in atoms {for value in point {
                        bytes.extend_from_slice(&match endian {
                            ba_blend::Endian::Little => value.to_le_bytes(),
                            ba_blend::Endian::Big => value.to_be_bytes(),
                        });
                    }}
                    bytes
                };
                let channels = [
                    encode(&mut positions.iter().map(|v|v.to_array())),
                    encode(&mut velocities.iter().map(|v|v.to_array())),
                    if cloth {encode(&mut targets.iter().copied())} else {Vec::new()},
                ];
                if let Some(disk) = &disk {
                    if disk_error.is_none() {
                        point_cache_disk::frame(&mut bytes, if cloth {2} else {0}, positions.len(),
                            mask, channels.iter().filter(|c| !c.is_empty()).map(Vec::as_slice));
                        match write(&disk.path(i64::from(frame)), &bytes) {
                            Ok(()) => flushed = Some((frame, positions.len())),
                            Err(error) => disk_error = Some(error),
                        }
                    }
                } else {
                    frames.push((frame, positions.len(), channels));
                }
            }).map_err(ShimError::value)?;
        if let Some(error) = disk_error { return Err(error); }
        if let (Some(disk), Some((last,count))) = (disk, flushed) {
            return self.point_cache_stamp_disk(key, flags, bake, disk.index, last, count);
        }
        let Some(&(end, _, _)) = frames.last() else { return Ok(()); };
        self.edit(|e| {
            remove_frames(e, key)?;
            for (frame, count, channels) in frames {
                let mem = e.add(key.owner, "PTCacheMem", 1)?;
                e.int(mem, "frame", i64::from(frame))?;
                e.int(mem, "totpoint", count as i64)?;
                e.int(mem, "data_types", i64::from(mask))?;
                for (channel, bytes) in [1,2,4].into_iter().zip(channels) {
                    if bytes.is_empty() {continue;}
                    let value=e.add_owned_raw_data(key.owner,bytes)?;
                    ptr_channel(e,mem,channel,value.old)?;
                }
                e.push(key, "mem_cache", mem)?;
            }
            e.int(key, "flag", (flags & FINISH_BAKE) | VALID | if bake {BAKED} else {0})?;
            for field in ["simframe", "last_exact", "last_valid"] {
                e.int(key, field, i64::from(end))?;
            }
            Ok(())
        })
    }

    pub(in crate::dom::nested) fn point_cache_stamp_disk(&mut self, key: Key, flags: i64, bake: bool, index: i64, last: i32, count: usize) -> Result<()> {
        self.edit(|e| {
            remove_frames(e, key)?;
            for (field, value) in [
                ("flag", (flags & FINISH_BAKE & !BAKED) | DISK_CACHE | VALID | i64::from(bake)),
                ("index", index), ("simframe", i64::from(last)), ("last_exact", i64::from(last)),
                ("last_valid", i64::from(last)), ("totpoint", count as i64),
            ] { e.int(key, field, value)?; }
            Ok(())
        })
    }

    pub fn point_caches_to_bake(&self, scene: Handle) -> Result<Vec<Handle>> {
        let mut pending = self.collection_items(scene, "objects")?;
        let mut seen = std::collections::HashSet::new();
        let mut caches = Vec::new();
        let mut add = |owner, value: Option<Value<'_>>| -> Result<()> {
            if let Some(value) = value {
                let handle = self.handle(Key::data(owner, value.old()))?;
                if !caches.contains(&handle) { caches.push(handle); }
            }
            Ok(())
        };
        let mut objects = Vec::new();
        while let Some(object) = pending.pop() {
            if !seen.insert(object.old()) { continue; }
            let owner = self.value(object)?;
            if let Some(collection) = owner.follow("instance_collection") {
                pending.extend(crate::dom::deformable::collection_objects(collection).into_iter()
                    .filter_map(|id| self.handle(Key::id(id)).ok()));
            }
            objects.push(owner);
        }
        let scene_value = self.value(scene)?;
        if let Some(world) = scene_value.follow("rigidbody_world") {
            add(scene.old(), world.follow("shared").unwrap_or(world).follow("pointcache"))?;
        }
        for owner in objects.into_iter().rev() {
            for modifier in owner.list("modifiers") {
                match modifier.ty() {
                    "ClothModifierData" | "SoftbodyModifierData" => {
                        add(owner.old(), deformable_slot(owner, modifier))?;
                    }
                    "DynamicPaintModifierData" => {
                        if let Some(canvas) = modifier.follow("canvas") {
                            for surface in canvas.list("surfaces").filter(|s| s.int("format") == 1 && s.int("flags") & 1 != 0) {
                                add(owner.old(), surface.follow("pointcache"))?;
                            }
                        }
                    }
                    "ParticleSystemModifierData" => {
                        if let Some(ps) = modifier.follow("psys").filter(|ps| has_particle_cache(*ps)) {
                            add(owner.old(), ps.follow("pointcache"))?;
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(caches)
    }

    /// The editor job advances a private authored document. A stopped job still
    /// publishes its complete frames, but cannot overwrite edits made in Studio.
    pub fn point_cache_bake_job(
        &self, scene: Handle, caches: Vec<Handle>, bake: bool,
    ) -> Result<impl FnOnce(&JobControl, &mut DiskOutput<'_>) -> Result<ApplyBake> + Send + use<>> {
        let base = self.doc_generation();
        let doc = self.doc.authored_for_save()?.clone();
        let time = self.value(scene)?.int("r.cfra");
        let counts = caches.iter().map(|&cache| {
            let cache = self.value(cache)?;
            let start = cache.int("startframe");
            let end = cache.int("endframe");
            Ok((if bake { end } else { end.min(time) } - start + 1).max(0) as u64)
        }).collect::<Result<Vec<_>>>()?;
        let total = counts.iter().sum::<u64>().max(1);
        Ok(move |control: &JobControl, write: &mut DiskOutput<'_>| {
            let mut worker = Self::from_document(doc);
            let mut done = 0;
            for (cache, count) in caches.into_iter().zip(counts) {
                if control.cancelled() { break; }
                let mut visited = 0_u64;
                worker.point_cache_bake(scene, cache, bake, || {
                    let completed = visited.saturating_sub(1).min(count);
                    control.set_progress((done + completed) as f32 / total as f32);
                    visited += 1;
                    control.cancelled()
                }, write, &mut Vec::new())?;
                if control.cancelled() { break; }
                done += count;
                control.set_progress(done as f32 / total as f32);
            }
            let result = (worker.doc_generation() != base).then_some(worker.doc);
            Ok(Box::new(move |editor: &mut NativeEngine| {
                if editor.doc_generation() != base {
                    return Err(ShimError::value("Point cache bake inputs changed while the job was running"));
                }
                if let Some(doc) = result { editor.publish_evaluation(doc)?; }
                Ok(())
            }) as ApplyBake)
        })
    }

    pub fn point_cache_bake(
        &mut self, scene: Handle, cache: Handle, bake: bool, mut cancelled: impl FnMut() -> bool,
        write: &mut dyn FnMut(&Path, &[u8]) -> Result<()>, warnings: &mut Vec<String>,
    ) -> Result<()> {
        let pc = self.value(cache)?;
        let flags = pc.int("flag");
        if flags & (BAKED | EXTERNAL) != 0 || cancelled() { return Ok(()); }
        let owner = self.point_cache_owner(cache)?;
        let object = self.value(owner)?;
        let Some(slot) = active_slot(object, cache.old()) else { return Ok(()); };
        match slot.record.ty() {
            "RigidBodyWorld" | "RigidBodyWorld_Shared" => {
                let scene_value = self.value(scene)?;
                let start = pc.int("startframe") as i32;
                let end = if bake { pc.int("endframe") } else { scene_value.int("r.cfra").min(pc.int("endframe")) } as i32;
                if end < start { return Ok(()); }
                let order = self.rigid_cache_order_for(Some(scene_value));
                if order.iter().all(Option::is_none) { return Ok(()); }
                let mut frames: Vec<_> = (start..=end).collect();
                let samples = self.rigid_frames_for(Some(scene_value), &frames, false, warnings, cancelled);
                frames.truncate(samples.values().next().map_or(0, Vec::len));
                let Some(&last) = frames.last() else { return Ok(()); };
                if flags & DISK_CACHE != 0 {
                    let disk = self.disk_point_cache(cache)?;
                    for (i,&frame) in frames.iter().enumerate() {
                        let bytes = Self::rigid_disk_frame(&order, i, &samples)?;
                        write(&disk.path(i64::from(frame)), &bytes)?;
                    }
                    self.point_cache_stamp_disk(cache.key, flags, bake, disk.index, last, order.len())
                } else {
                    self.rigid_store_cache_for(cache, &order, &frames, &samples, bake, true)
                }
            }
            "ClothModifierData" | "SoftBody" | "SoftBody_Shared" => {
                let mod_id = if slot.record.ty() == "ClothModifierData" { slot.record.old() }
                    else if let Some(m) = object.list("modifiers").find(|m| m.ty() == "SoftbodyModifierData") {
                        m.old()
                    } else { return Ok(()); };
                let modifier = self.handle(Key::data(owner.old(), mod_id))?;
                self.point_cache_bake_deformable(scene, owner, modifier, bake, cancelled, write)
            }
            "ParticleSystem" => {
                let system = self.handle(Key::data(owner.old(), slot.record.old()))?;
                warnings.extend(self.write_particle_cache(system, None, bake, cancelled, Some(write))?.1);
                Ok(())
            }
            "DynamicPaintSurface" => {
                let surface = slot.record;
                let options = crate::dom::deformable::paint::Options::new(surface);
                if options.resolution.is_some() { return Ok(()); }
                let modifier = object.list("modifiers").find(|m| m.follow("canvas").is_some_and(
                    |canvas| canvas.list("surfaces").any(|s| s.old() == surface.old())))
                    .ok_or_else(|| ShimError::missing("Dynamic Paint modifier"))?;
                let scene_value = self.value(scene)?;
                let end = if bake { options.end } else { options.end.min(scene_value.int("r.cfra") as i32) };
                if end < options.start { return Ok(()); }
                let disk = self.disk_point_cache(cache)?;
                let path = self.file_path();
                let dir = Path::new(&path).parent().unwrap_or_else(|| Path::new("."));
                let mut paint = crate::dom::deformable::paint::Session::new(self.document(), dir, scene_value,
                    owner.old(), modifier.old(), surface).map_err(ShimError::value)?;
                let mut bytes = Vec::new();
                let mut written = None;
                for frame in options.start..=end {
                    if cancelled() { break; }
                    paint.step(frame).map_err(ShimError::value)?;
                    paint.canvas().disk_points(&mut bytes);
                    write(&disk.path(i64::from(frame)), &bytes)?;
                    written = Some(frame);
                }
                let Some(last) = written else { return Ok(()); };
                let count = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
                self.point_cache_stamp_disk(cache.key, flags, bake, disk.index, last, count)
            }
            _ => Ok(()),
        }
    }

    pub fn point_cache_free(&mut self, cache: Handle) -> Result<bool> {
        let value = self.value(cache)?;
        if value.ty() != "PointCache" {
            return Err(ShimError::invalid("expected point cache"));
        }
        let flag = value.int("flag");
        if flag & BAKED == 0 { return Ok(false); }
        self.edit(|e| e.int(cache.key, "flag", flag & !BAKED))?;
        Ok(true)
    }

    pub fn point_cache_owner(&self, cache: Handle) -> Result<Handle> {
        self.handle(Key::id(cache.owner()))
    }

    /// Blender unbakes the active cache slots without discarding stored frames.
    pub fn point_cache_free_all(&mut self, scene: Handle) -> Result<()> {
        const INSTANCE_DEPTH: u8 = 8;
        let scene_value = self.value(scene)?;
        let mut pending = self.collection_items(scene, "objects")?.into_iter()
            .map(|object| self.value(object).map(|value| (value, INSTANCE_DEPTH)))
            .collect::<Result<Vec<_>>>()?;
        let mut visited = HashMap::new();
        let mut edits = BTreeMap::new();
        let mut add = |owner: u64, cache: Option<Value<'_>>| {
            if let Some(cache) = cache.filter(|cache| cache.ty() == "PointCache" && cache.int("flag") & BAKED != 0) {
                edits.insert(Key::data(owner, cache.old()), cache.int("flag") & !BAKED);
            }
        };
        let mut has_rigidbody = false;
        while let Some((object, depth)) = pending.pop() {
            let old = object.old();
            if visited.get(&old).is_some_and(|&previous| previous >= depth) { continue; }
            visited.insert(old, depth);
            has_rigidbody |= object.ptr("rigidbody_object") != 0;
            add(old, object.follow("soft").and_then(|soft| soft.follow("shared").unwrap_or(soft).follow("pointcache")));
            for particle in object.list("particlesystem") {
                if has_particle_cache(particle) {
                    add(old, particle.follow("pointcache"));
                }
            }
            for modifier in object.list("modifiers") {
                match modifier.ty() {
                    "ClothModifierData" => add(old, modifier.follow("point_cache")),
                    "FluidModifierData" if modifier.int("type") & 1 != 0 => {
                        add(old, modifier.follow("domain").and_then(|domain| domain.follow("point_cache")));
                    }
                    "DynamicPaintModifierData" => {
                        if let Some(canvas) = modifier.follow("canvas") {
                            for surface in canvas.list("surfaces") {
                                add(old, surface.follow("pointcache"));
                            }
                        }
                    }
                    _ => {}
                }
            }
            if depth > 0 && let Some(collection) = object.follow("instance_collection") {
                pending.extend(crate::dom::deformable::collection_objects(collection).into_iter()
                    .filter(|&id| id != old)
                    .filter_map(|id| self.document().get(id).map(|value| (value, depth - 1))));
            }
        }
        if has_rigidbody && let Some(world) = scene_value.follow("rigidbody_world") {
            add(scene.old(), world.follow("shared").unwrap_or(world).follow("pointcache"));
        }
        if edits.is_empty() { return Ok(()); }
        self.edit(|e| {
            for (key, flag) in edits {
                e.int(key, "flag", flag)?;
            }
            Ok(())
        })
    }

    pub fn point_cache_edit_slot(&mut self, cache: Handle, add: bool) -> Result<()> {
        let current = self.value(cache)?;
        let next = current.ptr("next");
        let prev = current.ptr("prev");
        let mem = current.ptr("mem_cache.first");
        let owner = self.value(self.handle(Key::id(cache.owner()))?)?;
        let Some(slot) = active_slot(owner, cache.old()) else { return Ok(()); };
        let first = slot.record.ptr("ptcaches.first");
        let last = slot.record.ptr("ptcaches.last");
        if !add && first == last { return Ok(()); }
        // Keep only the metadata needed across the edit, without borrowing the document.
        let record = slot.record.old();
        let owner = owner.old();
        self.edit(|e| {
            let owner_value = e.value(Key::id(owner))?;
            let Some(slot) = active_slot(owner_value, cache.old()) else { return Ok(()); };
            let key = Key::data(owner, record);
            let fluid = slot.record.ty() == "FluidDomainSettings";
            if add {
                let new = point_cache(e, owner, 0)?;
                if fluid {
                    e.int(new, "step", 0)?;
                    e.ptr(new, "prev", last)?;
                    if last != 0 { e.ptr(Key::data(owner, last), "next", new.old)?; }
                    if first == 0 { raw_ptr(e, key, "ptcaches", 0, new.old)?; }
                    raw_ptr(e, key, "ptcaches", 1, new.old)?;
                } else {
                    e.push(key, "ptcaches", new)?;
                }
                set_active(e, &slot, owner, new.old, if first == 0 { new.old } else { first }, new.old)
            } else {
                let first = if prev == 0 { next } else { first };
                let last = if next == 0 { prev } else { last };
                if fluid {
                    if prev != 0 { e.ptr(Key::data(owner, prev), "next", next)?; }
                    if next != 0 { e.ptr(Key::data(owner, next), "prev", prev)?; }
                    raw_ptr(e, key, "ptcaches", 0, first)?;
                    raw_ptr(e, key, "ptcaches", 1, last)?;
                } else {
                    e.unlink(key, "ptcaches", cache.key)?;
                }
                set_active(e, &slot, owner, first, first, last)?;
                delete_graph(e, owner_value, [mem])?;
                e.delete(cache.key)
            }
        })
    }
}

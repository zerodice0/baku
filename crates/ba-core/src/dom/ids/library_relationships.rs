use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError, all_collection_keys,
    relationships::{local, replace_collection_objects, update_scene_bases}, unlink::{pointer_uses,rewrite_pointers}};
use crate::dom::{authoring::{read_uint_slice,write_uint_slice},library::{
    IDOVERRIDE_LIBRARY_OP_REPLACE, LIBOVERRIDE_OP_FLAG_IDPOINTER_MATCH_REFERENCE, LINKABLE,
    material_slot_property, scalar_override_ranges, stored_library_path,
}};
use ba_blend::{Blend,Value};
use std::collections::{HashMap,HashSet};

const SYSTEM_OVERRIDE: i64 = 1 << 1;

fn animation_refs(owner: Value<'_>, ids: &mut HashSet<u64>) {
    let Some(adt) = owner.follow("adt") else { return; };
    ids.extend([adt.ptr("action"),adt.ptr("tmpact")]);
    let mut seen = HashSet::new();
    let mut pending: Vec<_> = adt.list("nla_tracks").flat_map(|track| track.list("strips")).collect();
    while let Some(strip) = pending.pop() {
        if seen.insert(strip.old()) {
            ids.insert(strip.ptr("act"));
            pending.extend(strip.list("strips"));
        }
    }
}

fn material_refs(value: Value<'_>) -> impl Iterator<Item=u64> {
    let count = value.int("totcol").max(0) as usize;
    let h = value.header();
    value.data("mat").unwrap_or_default().chunks_exact(h.pointer_size).take(count).map(move |bytes| read_uint_slice(h.endian,bytes))
}

fn all_ids<'a>(file: &'a Blend<'_>) -> impl Iterator<Item=Value<'a>> + 'a {
    LINKABLE.iter().flat_map(|(code,_)| file.ids(code)).chain(file.ids("KE"))
}

fn remap_local(edit: &mut Edit<'_>, replacements: &HashMap<u64,u64>) -> Result<()> {
    let file = edit.file;
    let mut collections = HashSet::new();
    let objects: HashMap<_,_> = replacements.iter().filter(|(old,_)| file.get(**old).is_some_and(|v| v.ty() == "Object"))
        .map(|(&old,&new)| (old,new)).collect();
    if !objects.is_empty() {
        for key in all_collection_keys(edit)? {
            if local(edit,key.owner) && replace_collection_objects(edit,key,&objects)? { collections.insert(key); }
        }
        update_scene_bases(edit,&objects,&collections)?;
    }
    for (&old,&new) in replacements {
        rewrite_pointers(edit,old,new,|owner,_,ty| {
            file.get(owner).is_some_and(|id| id.ty() != "ID" && id.ptr("id.lib") == 0)
                && !(objects.contains_key(&old) && matches!(ty,"CollectionObject"|"Base"))
                && !ty.starts_with("IDOverrideLibrary")
        })?;
    }
    if replacements.keys().any(|&old| file.get(old).is_some_and(|v| v.ty() == "Material")) {
        let h = file.header();
        for code in ["OB","ME","CU","CV","VO","MB","GP"] {
            for id in file.ids(code).filter(|v| v.ptr("id.lib") == 0) {
                let address = id.ptr("mat");
                let changes: Vec<_> = material_refs(id).enumerate()
                    .filter_map(|(i,old)| replacements.get(&old).map(|&new| (i,new))).collect();
                if changes.is_empty() { continue; }
                let payload = edit.bytes_mut(Key::data(id.old(),address))?;
                for (i,new) in changes {
                    let at = i*h.pointer_size;
                    write_uint_slice(h.endian,&mut payload[at..at+h.pointer_size],new)?;
                }
            }
        }
    }
    Ok(())
}

impl NativeEngine {
    pub(in crate::dom) fn outliner_remap_duplicates(&mut self, ids: &HashMap<Handle, Handle>) -> Result<()> {
        let owners: HashSet<_> = ids.values().map(|h| h.old()).collect();
        let map: HashMap<_, _> = ids.iter().map(|(source, copy)| (source.old(), copy.old())).collect();
        self.edit(|edit| {
            let file = edit.file;
            let h = file.header();
            for (&old, &new) in &map {
                rewrite_pointers(edit, old, new, |owner, _, ty| {
                    owners.contains(&owner) && !ty.starts_with("IDOverrideLibrary")
                        && !matches!(ty, "CollectionChild" | "CollectionObject")
                })?;
            }
            for &id in &owners {
                let Some(v) = file.get(id) else { continue; };
                if v.ty() == "Collection" {
                    let collection = Key::id(id);
                    let flag = v.int("flag");
                    let flags_without_cache = flag & !((1 << 4) | (1 << 6));
                    if flag != flags_without_cache { edit.int(collection, "flag", flags_without_cache)?; }
                    for link in v.list("gobject") {
                        let old = link.ptr("ob");
                        let new = map.get(&old).copied().unwrap_or(old);
                        if new == 0 { continue; }
                        if new != old {
                            edit.ptr(Key::data(id, link.old()), "ob", new)?;
                            edit.note_collection_link_removed(collection, link.old(), old);
                        }
                        edit.note_collection_link_added(collection, link.old(), new);
                    }
                    for link in v.list("children") {
                        let old = link.ptr("collection");
                        let new = map.get(&old).copied().unwrap_or(old);
                        if new == 0 { continue; }
                        if new != old {
                            edit.ptr(Key::data(id, link.old()), "collection", new)?;
                            edit.note_collection_child_removed(collection, link.old(), old);
                        }
                        edit.note_collection_child_added(collection, link.old(), new);
                    }
                }
                let changes: Vec<_> = material_refs(v).enumerate().filter_map(|(index, material)| {
                    map.get(&material).map(|&new| (index, new))
                }).collect();
                if changes.is_empty() { continue; }
                let bytes = edit.bytes_mut(Key::data(id, v.ptr("mat")))?;
                for (index, new) in changes {
                    let at = index * h.pointer_size;
                    write_uint_slice(h.endian, &mut bytes[at..at + h.pointer_size], new)?;
                }
            }
            Ok(())
        })
    }

    pub(in crate::dom) fn outliner_duplicate_material_refs(&self, owner: Handle) -> Result<Vec<Handle>> {
        material_refs(self.value(owner)?).filter(|&old| old != 0).map(|old| self.handle(Key::id(old))).collect()
    }

    pub(in crate::dom) fn outliner_duplicate_actions(
        &mut self, owner: Handle, linked: bool, map: &mut HashMap<Handle, Handle>,
    ) -> Result<()> {
        let value = self.value(owner)?;
        let mut copies = Vec::new();
        for target in std::iter::once(value).chain(value.follow("nodetree")) {
            let Some(adt) = target.follow("adt") else { continue; };
            for field in ["action", "tmpact"] {
                if let Some(action) = adt.follow(field).filter(|action| linked || action.ptr("id.lib") == 0) {
                    let act = self.handle(Key::id(action.old()))?;
                    copies.push((Key::data(owner.old(), adt.old()), field, act));
                }
            }
        }
        for (adt, field, source) in copies {
            let clone = self.copy_id(source)?;
            self.edit(|e| e.ptr(adt, field, clone.old()))?;
            map.insert(source, clone);
        }
        Ok(())
    }

    pub fn make_object_local(&mut self, selected: &[Handle], collection: Handle, mode: &str) -> Result<()> {
        let all = mode == "ALL";
        let obdata = all || mode != "SELECT_OBJECT";
        let materials = all || mode == "SELECT_OBDATA_MATERIAL";
        let mut ids = HashSet::new();
        if all {
            if self.document().ids("ID").any(|value| value.ptr("lib") != 0) {
                return Err(ShimError::unsupported("type=ALL: a linked data-block is not loaded"));
            }
            ids.extend(all_ids(self.document()).filter(|id| id.ptr("id.lib") != 0).map(|id| id.old()));
        } else {
            let chosen: HashSet<_> = selected.iter().map(|object| object.old()).collect();
            let object_data: HashSet<_> = if mode == "SELECT_OBDATA" {
                selected.iter().filter_map(|&object| self.value(object).ok().map(|ob| ob.ptr("data"))).collect()
            } else { HashSet::new() };
            let edit = Edit::with_next(self.document(),None,0);
            for &object in selected {
                let value = self.value(object)?;
                if value.ty() == "ID" { return Err(ShimError::unsupported(format!("type={mode}: a selected linked object is not loaded"))); }
                let blocked = value.ptr("id.lib") != 0 && !pointer_uses(&edit,object.old(),|owner,_,ty| {
                    !ty.starts_with("IDOverrideLibrary") && edit.file.get(owner).is_some_and(|id| {
                        id.ptr("id.lib") != 0 && match id.ty() {
                            "Object" => !chosen.contains(&owner),
                            "Collection" | "Scene" => false,
                            _ => !object_data.contains(&owner),
                        }
                    })
                }).is_empty();
                if blocked { continue; }
                ids.insert(object.old());
                animation_refs(value,&mut ids);
                ids.extend(value.list("particlesystem").map(|ps| ps.ptr("part")));
                if obdata { ids.insert(value.ptr("data")); }
                let data = value.follow("data");
                if let Some(data) = data.filter(|_| obdata) { animation_refs(data,&mut ids); }
                if materials {
                    for address in material_refs(value).chain(data.into_iter().flat_map(material_refs)) {
                        ids.insert(address);
                        if let Some(mat) = self.document().get(address) { animation_refs(mat,&mut ids); }
                    }
                }
            }
        }
        ids.retain(|&old| self.document().get(old).is_some_and(|id| id.ptr(if id.ty() == "ID" { "lib" } else { "id.lib" }) != 0));
        let mut split = HashSet::new();
        let mut ordered: Vec<_> = ids.iter().copied().collect();
        ordered.sort_unstable();
        {
            let edit = Edit::with_next(self.document(),None,0);
            let mut dependency_users = HashMap::new();
            for &id in &ordered {
                if edit.file.get(id).is_some_and(|record| record.ty() == "ID") {
                    return Err(ShimError::unsupported(format!("type={mode}: a selected library dependency is not loaded")));
                }
                let uses = pointer_uses(&edit,id,|owner,_,ty| {
                    ty == "IDOverrideLibrary" || (!local(&edit,owner) && !ty.starts_with("IDOverrideLibrary"))
                });
                let mut owners = HashSet::new();
                for (key,_) in uses {
                    if local(&edit,key.owner) { split.insert(id); }
                    else { owners.insert(key.owner); }
                }
                dependency_users.insert(id,owners);
            }
            if ordered.iter().any(|&id| edit.file.get(id).is_some_and(|id| id.ty() == "Material")) {
                for code in ["OB","ME","CU","CV","VO","MB","GP"] {
                    for source in edit.file.ids(code).filter(|source| source.ptr("id.lib") != 0) {
                        for old in material_refs(source) {
                            if let Some(owners) = dependency_users.get_mut(&old) { owners.insert(source.old()); }
                        }
                    }
                }
            }
            loop {
                let mut changed = false;
                for (&id,owners) in &dependency_users {
                    if owners.iter().any(|owner| !ids.contains(owner) || split.contains(owner)) {
                        changed |= split.insert(id);
                    }
                }
                if !changed { break; }
            }
        }
        let active = self.active_object();
        let mut instances = Vec::new();
        if all {
            for &old in &ordered {
                let h = self.handle(Key::id(old))?;
                if self.kind(h)? == Kind::Object && self.doc.bulk_id_users(old) == 0 { instances.push(old); }
            }
        }
        let mut replacements = HashMap::new();
        for old in ordered {
            let h = self.handle(Key::id(old))?;
            if split.contains(&old) {
                let new = self.copy_id(h)?;
                self.localize_id_payload(h,new,false)?;
                replacements.insert(old,new.old());
            } else {
                self.localize_id_payload(h,h,true)?;
            }
        }
        if !replacements.is_empty() { self.edit(|edit| remap_local(edit,&replacements))?; }
        if all {
            let mut selected = Vec::with_capacity(instances.len());
            for old in instances {
                let object = self.handle(Key::id(*replacements.get(&old).unwrap_or(&old)))?;
                self.link_object(collection,object)?;
                selected.push(object);
            }
            let active = active.map(|handle| self.handle(Key::id(*replacements.get(&handle.old()).unwrap_or(&handle.old())))).transpose()?;
            self.select(&selected,active)?;
        }
        Ok(())
    }

    fn localize_id_payload(&mut self, source: Handle, target: Handle, in_place: bool) -> Result<()> {
        let record = self.value(source)?;
        let lib = record.ptr("id.lib");
        let src_path = self.document().libraries().find(|lib_data| lib_data.old == lib)
            .map(|library| stored_library_path(&self.file_path(),&library.path));
        let path = if let Some(base) = src_path {
            let field = if record.field("filepath").is_some() { "filepath" } else { "name" };
            let old = record.string(field);
            old.starts_with("//").then(|| (field,ba_blend::linked::resolve_library_path(Some(&base),old)))
        } else { None };
        let new_name = if in_place { super::super::unique_name(self.document(),self.kind(target)?,record.id_name())? } else { String::new() };
        let key = record.ptr("key");
        let embedded = [record.ptr("nodetree"),record.ptr("master_collection")];
        let code = self.kind(target)?.code();
        self.edit(|edit| {
            if in_place {
                edit.string(target.key,"id.name",&format!("{code}{new_name}"))?;
                edit.ptr(target.key,"id.lib",0)?;
                for address in embedded.into_iter().filter(|&address| address != 0) {
                    let key = Key::data(target.old(),address);
                    if edit.value(key).is_ok_and(|data| data.field("id.lib").is_some()) { edit.ptr(key,"id.lib",0)?; }
                }
                if key != 0 && edit.value(Key::id(key)).is_ok_and(|value| value.ptr("id.lib") != 0) {
                    edit.ptr(Key::id(key),"id.lib",0)?;
                }
            }
            if let Some((field,path)) = path { edit.string(target.key,field,&path)?; }
            Ok(())
        })
    }

    pub fn reset_object_library_override(&mut self, object: Handle, system: bool) -> Result<()> {
        let value = self.value(object)?;
        let Some(override_id) = value.follow("id.override_library").filter(|_| value.ptr("id.lib") == 0) else { return Ok(()); };
        let reference = self.handle(Key::id(override_id.ptr("reference")))?;
        if self.value(reference)?.ty() != value.ty() { return Err(ShimError::unsupported("the library override reference is unavailable")); }
        let over = self.handle(Key::data(object.old(),override_id.old()))?;
        let flag = override_id.int("flag");
        let mut keep = HashSet::from([override_id.old()]);
        let mut deleted = Vec::new();
        let mut rebind = Vec::new();
        for prop in override_id.list("properties") {
            let path = prop.string("rna_path");
            let retained = prop.int("rna_prop_type") == 5 && (|| -> Option<Handle> {
                let local = self.operator_path_pointer(object,path).ok()??;
                let target = self.operator_path_pointer(reference,path).ok()??;
                let replacement = self.value(local).ok()?.follow("id.override_library")?;
                (replacement.ptr("reference") == target.old()).then_some(local)
            })().is_some_and(|local| { rebind.push((path.to_owned(),local)); true });
            if retained {
                keep.extend([prop.old(),prop.ptr("rna_path")]);
                for op in prop.list("operations") {
                    keep.extend([op.old(),op.ptr("subitem_reference_name"),op.ptr("subitem_local_name"),op.ptr("label"),op.ptr("tooltip")]);
                }
            } else { deleted.push(self.handle(Key::data(object.old(),prop.old()))?); }
        }
        if !deleted.is_empty() {
            for prop in deleted { self.library_override_remove_property(over,prop)?; }
            self.copy_id_into(reference,Some((object,&keep)))?;
            for (path,target) in rebind { self.operator_path_rebind(object,&path,target)?; }
        }
        if system { self.edit(|edit| edit.int(over.key,"flag",flag | SYSTEM_OVERRIDE))?; }
        Ok(())
    }

    pub fn outliner_override_troubleshoot(
        &mut self, selected: &[Handle], delete: bool, enforce: bool, mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<()> {
        self.transaction(|engine| {
            if !delete { engine.repair_override_roots()?; }
            let roots: std::collections::BTreeSet<_> = selected.iter().filter_map(|&id| {
                let v = engine.value(id).ok()?;
                if v.ptr("id.lib") != 0 { return None; }
                let over = v.follow("id.override_library")?;
                if over.ptr("reference") == 0 { return None; }
                Some(match over.ptr("hierarchy_root") { 0 => id.old(), root => root })
            }).collect();
            for root in roots {
                let handle = engine.handle(Key::id(root))?;
                if delete {
                    engine.delete_override_hierarchy(handle)?;
                } else {
                    let reference = engine.value(handle)?.follow("id.override_library")
                        .and_then(|meta| meta.follow("reference"));
                    if let Some(reference) = reference.filter(|v| v.ty() == "ID") {
                        let library = engine.handle(Key::id(reference.ptr("lib")))?;
                        engine.library_reload(library, &mut read)?;
                    }
                    engine.resync_override_hierarchy(handle, enforce)?;
                }
            }
            Ok(())
        })
    }

    fn repair_override_roots(&mut self) -> Result<()> {
        let file = self.document();
        let overrides: HashMap<_, _> = all_ids(file).filter(|id| id.ptr("id.lib") == 0)
            .filter_map(|id| id.follow("id.override_library").filter(|over| over.ptr("reference") != 0)
                .map(|over| (id.old(), over))).collect();
        let reference_library = |over: Value<'_>| over.follow("reference").map(|v| {
            if v.ty() == "ID" { v.ptr("lib") } else { v.ptr("id.lib") }
        }).unwrap_or(0);
        let valid = |old: u64, over: Value<'_>| -> Option<u64> {
            let root = over.ptr("hierarchy_root");
            if over.int("flag") & 1 != 0 { return Some(old); }
            let root_over = overrides.get(&root)?;
            (root_over.ptr("hierarchy_root") == root && reference_library(*root_over) == reference_library(over)).then_some(root)
        };
        let referrers = file.id_referrers();
        let mut changes = Vec::new();
        for (&old, &over) in &overrides {
            if valid(old, over) == Some(over.ptr("hierarchy_root")) { continue; }
            let library = reference_library(over);
            let mut pending = std::collections::VecDeque::from([old]);
            let mut seen = HashSet::from([old]);
            let mut root = None;
            let mut candidate = old;
            while let Some(id) = pending.pop_front() {
                let meta = overrides[&id];
                if let Some(known) = valid(id, meta) {
                    if root.is_none_or(|r| known < r) { root = Some(known); }
                    continue;
                }
                // Use ownership links, not override metadata or dependency back-references.
                let parents = referrers.of(id).into_iter().filter(|hit| {
                    hit.owner != id && file.dna().structure(hit.meta.sdna)
                        .is_some_and(|s| matches!(s.name.as_str(), "CollectionObject" | "CollectionChild"))
                }).filter_map(|hit| {
                    let parent = overrides.get(&hit.owner)?;
                    (reference_library(*parent) == library && parent.int("flag") & 1 == 0).then_some(hit.owner)
                }).collect::<Vec<_>>();
                if parents.is_empty() && (candidate == old || id < candidate) { candidate = id; }
                pending.extend(parents.into_iter().filter(|&parent| seen.insert(parent)));
            }
            changes.push((Key::data(old, over.old()), root.unwrap_or(candidate)));
        }
        if changes.is_empty() { return Ok(()); }
        drop(overrides);
        drop(referrers);
        self.edit(|edit| {
            for (key, root) in changes { edit.ptr(key, "hierarchy_root", root)?; }
            Ok(())
        })
    }

    fn override_hierarchy(&self, root: Handle) -> Vec<(u64, u64, u64, i64)> {
        all_ids(self.document()).filter(|id| id.ptr("id.lib") == 0).filter_map(|id| {
            let over = id.follow("id.override_library")?;
            if id.old() != root.old() && over.ptr("hierarchy_root") != root.old() { return None; }
            let reference = over.ptr("reference");
            (reference != 0).then_some((id.old(), reference, over.old(), over.int("flag")))
        }).collect()
    }

    fn delete_override_hierarchy(&mut self, root: Handle) -> Result<()> {
        let ids = self.override_hierarchy(root);
        let replacements = ids.iter().filter_map(|&(id, reference, _, _)| self.document().get(reference)
            .map(|_| (id, reference))).collect::<HashMap<_, _>>();
        if ids.len() != replacements.len() {
            return Err(ShimError::missing("cannot delete an override hierarchy with an unavailable linked reference"));
        }
        self.edit(|edit| {
            remap_local(edit, &replacements)?;
            for (id, _, _, _) in ids {
                if edit.file.get(id).is_some_and(|v| v.ty() == "Object") { edit.note_object_deleted(id); }
                edit.delete(Key::id(id))?;
            }
            Ok(())
        })
    }

    /// Resynchronize every hierarchy that overrides data from these libraries.
    /// A reference missing from its library is still a placeholder; its
    /// overrides keep their current data.
    pub(in crate::dom) fn resync_library_overrides(&mut self, libraries: &HashSet<u64>) -> Result<()> {
        let roots: std::collections::BTreeSet<_> = all_ids(self.document()).filter_map(|id| {
            let over = id.follow("id.override_library")?;
            let reference = over.follow("reference")?;
            if reference.ty() == "ID" || !libraries.contains(&reference.ptr("id.lib")) { return None; }
            Some(match over.ptr("hierarchy_root") { 0 => id.old(), root => root })
        }).collect();
        for address in roots {
            self.resync_override_hierarchy(self.handle(Key::id(address))?, false)?;
        }
        Ok(())
    }

    fn resync_override_hierarchy(&mut self, root: Handle, enforce: bool) -> Result<()> {
        #[derive(Debug)]
        enum Replay {
            Value(String, serde_json::Value),
            Pointer(String, Option<Handle>),
            Members(String, Vec<Handle>),
            Material(usize, Option<Handle>),
            MaterialLink(usize, &'static str),
        }
        let originals = self.override_hierarchy(root);
        let over = self.value(root)?.follow("id.override_library")
            .ok_or_else(|| ShimError::missing("missing override hierarchy root"))?;
        let reference = over.ptr("reference");
        let standalone = over.int("flag") & 1 != 0;
        let file = self.document();
        let library = file.get(reference).map(|v| v.ptr("id.lib"))
            .filter(|&lib| lib != 0).ok_or_else(|| ShimError::missing("unavailable override hierarchy reference"))?;
        let path = self.library_path(self.handle(Key::id(library))?)?;
        let mut original_ids: HashMap<_, _> = originals.iter().map(|&(local, source, _, _)| (source, local)).collect();
        let mut keys = Vec::new();
        for &(local, source, _, _) in &originals {
            let Some((a, b)) = file.get(source).zip(file.get(local)) else { continue; };
            let (a, b) = (a.ptr("key"), b.ptr("key"));
            if a != 0 && b != 0 && file.get(b).is_some_and(|k| k.int("id.flag") & (1 << 12) != 0) {
                original_ids.insert(a, b);
                keys.push((a, b));
            }
        }
        let (fresh, replacement_ids) = ba_blend::linker::resident_override_hierarchy(
            file, reference, &path, &original_ids, standalone,
        )?;
        if let Some(file) = fresh { self.replace_blend(file, None)?; }
        let unchanged = ba_blend::linker::unchanged_override_members(self.document(), &replacement_ids, |value| {
            if enforce { Vec::new() } else { scalar_override_ranges(value) }
        })?;
        let mut mapped = HashMap::new();
        let mut replay = Vec::new();
        for (old, reference, over, flags) in originals {
            if !replacement_ids.contains_key(&reference) {
                // Preserve edited IDs that dropped out of the hierarchy, but do not retain
                // obsolete system-generated dependencies.
                if flags & SYSTEM_OVERRIDE == 0 {
                    self.edit(|edit| {
                        let key = Key::data(old, over);
                        edit.ptr(key, "hierarchy_root", old)?;
                        edit.int(key, "flag", flags | 1)
                    })?;
                } else {
                    mapped.insert(old, reference);
                }
                continue;
            }
            if unchanged.contains(&old) && !enforce { continue; }
            let target = self.handle(Key::id(old))?;
            let source = self.handle(Key::id(reference))?;
            let mut keep = HashSet::from([over]);
            let mut values = Vec::new();
            let mut discard = Vec::new();
            let record = self.value(target)?;
            keep.extend([record.ptr("id.asset_data"), record.ptr("id.library_weak_reference")]);
            for prop in record.follow("id.override_library").into_iter().flat_map(|o| o.list("properties")) {
                let path = prop.string("rna_path");
                let pointer = prop.int("rna_prop_type") == 5;
                if enforce && (pointer || record.ty() == "Collection" && matches!(path, "objects" | "children")) {
                    discard.push(prop.old());
                    continue;
                }
                // Reference-match operations describe automatic ID remapping, not an
                // edit to replay over the freshly remapped hierarchy.
                if prop.list("operations").any(|op| {
                    op.int("operation") != 0
                        && op.int("flag") & LIBOVERRIDE_OP_FLAG_IDPOINTER_MATCH_REFERENCE == 0
                }) {
                    if record.ty() == "Collection" && matches!(path, "objects" | "children") {
                        values.push(Replay::Members(path.to_owned(), self.collection_items(target, path)?));
                    } else if record.ty() == "Object" && let Some((index, field)) = material_slot_property(path) {
                        match field {
                            "link" => values.push(Replay::MaterialLink(index, self.material_slot_link(target, index)?)),
                            "material" => if let Some(&material) = self.material_slots(target)?.get(index) {
                                values.push(Replay::Material(index, material));
                            },
                            _ => return Err(ShimError::unsupported(format!("cannot resync the overridden property '{path}'"))),
                        }
                    } else if record.ty() == "Object" && path == "active_material" {
                        if let Ok(index) = usize::try_from(record.int("actcol") - 1)
                            && !values.iter().any(|value| matches!(value, Replay::Material(slot, _) if *slot == index))
                            && let Some(&material) = self.material_slots(target)?.get(index)
                        {
                            values.push(Replay::Material(index, material));
                        }
                    } else if path == "materials" && matches!(record.ty(), "Mesh" | "Curve" | "MetaBall") {
                        let local = self.material_slots(target)?;
                        let reference = self.material_slots(source)?;
                        for op in prop.list("operations").filter(|op| {
                            op.int("operation") != 0
                                && op.int("flag") & LIBOVERRIDE_OP_FLAG_IDPOINTER_MATCH_REFERENCE == 0
                        }) {
                            if op.int("operation") != IDOVERRIDE_LIBRARY_OP_REPLACE {
                                return Err(ShimError::unsupported("cannot resync the overridden material operation"));
                            }
                            let index = |role: &str, table: &[Option<Handle>]| {
                                let index = usize::try_from(op.int(&format!("subitem_{role}_index"))).ok();
                                let address = op.ptr(&format!("subitem_{role}_id"));
                                if address == 0 {
                                    return index.filter(|&index| index < table.len());
                                }
                                let matches = |slot: &Option<Handle>| slot.is_some_and(|id| id.old() == address);
                                index.filter(|&index| table.get(index).is_some_and(matches))
                                    .or_else(|| table.iter().position(matches)).or(index.filter(|&index| index < table.len()))
                            };
                            if let Some((from, to)) = index("local", &local).zip(index("reference", &reference)) {
                                values.push(Replay::Material(to, local[from]));
                            }
                        }
                    } else if pointer {
                        values.push(Replay::Pointer(path.to_owned(), self.operator_path_pointer(target, path)?));
                    } else if let Ok(value) = self.operator_path_get(target, path) {
                        values.push(Replay::Value(path.to_owned(), value));
                    } else {
                        return Err(ShimError::unsupported(format!("cannot resync the overridden property '{path}'")));
                    }
                } else if pointer && !enforce && prop.list("operations").any(|op| op.int("operation") != 0)
                    && let Ok(Some(local)) = self.operator_path_pointer(target, path)
                    && let Ok(Some(original)) = self.operator_path_pointer(source, path)
                    && !replacement_ids.contains_key(&original.old())
                    && self.value(local)?.follow("id.override_library")
                        .is_some_and(|over| over.ptr("reference") == original.old())
                {
                    // This pointer was remapped to a separately requested override.
                    // Its hierarchy is resynchronized separately, but the binding survives.
                    values.push(Replay::Pointer(path.to_owned(), Some(local)));
                }
                keep.extend([prop.old(), prop.ptr("rna_path")]);
                for op in prop.list("operations") {
                    keep.insert(op.old());
                    keep.extend(["subitem_reference_name", "subitem_local_name", "label", "tooltip"].map(|field| op.ptr(field)));
                }
            }
            if unchanged.contains(&old) && discard.is_empty() { continue; }
            let over = self.handle(Key::data(old, over))?;
            for prop in discard {
                self.library_override_remove_property(over, self.handle(Key::data(old, prop))?)?;
            }
            self.copy_override_reference(source, target, &keep, &replacement_ids)?;
            replay.push((target, values));
        }
        for (source, local) in keys {
            if replacement_ids.contains_key(&source) && !unchanged.contains(&local) {
                let source = self.handle(Key::id(source))?;
                let local = self.handle(Key::id(local))?;
                self.copy_override_reference(source, local, &HashSet::new(), &replacement_ids)?;
            }
        }
        if !mapped.is_empty() || replacement_ids.keys().any(|address| !original_ids.contains_key(address)) {
            self.edit(|edit| {
                for (&reference, &id) in &replacement_ids {
                    if original_ids.contains_key(&reference) { continue; }
                    let Some(over) = edit.file.get(id).and_then(|v| v.follow("id.override_library")) else { continue; };
                    edit.int(Key::data(id, over.old()), "flag", over.int("flag") | SYSTEM_OVERRIDE)?;
                }
                if !mapped.is_empty() {
                    remap_local(edit, &mapped)?;
                    for &obsolete in mapped.keys() {
                        if edit.file.get(obsolete).is_some_and(|v| v.ty() == "Object") { edit.note_object_deleted(obsolete); }
                        edit.delete(Key::id(obsolete))?;
                    }
                }
                Ok(())
            })?;
        }
        for (target, values) in replay {
            // Material pointers must write to the slot's final owner (object or data).
            // Open separately clears stale object assignments according to rule order.
            for value in &values {
                if let Replay::MaterialLink(index, link) = *value {
                    self.set_material_slot_link(target, index, link)?;
                }
            }
            let target_for = |engine: &NativeEngine, h: Handle| match mapped.get(&h.old()) {
                Some(&new) => engine.handle(Key::id(new)),
                None => Ok(h),
            };
            for value in values {
                match value {
                    Replay::Value(path, value) => { self.operator_path_set(target, &path, value)?; }
                    Replay::Pointer(path, pointer) => {
                        let pointer = pointer.map(|h| target_for(self, h)).transpose()?;
                        self.outliner_override_rebind(target, &path, pointer)?;
                    }
                    Replay::Material(index, material) => {
                        let material = material.map(|h| target_for(self, h)).transpose()?;
                        self.set_material_slot(target, index, material)?;
                    }
                    Replay::MaterialLink(_, _) => {}
                    Replay::Members(path, previous) => {
                        let mut current: HashSet<_> = self.collection_items(target, &path)?.into_iter().collect();
                        for member in previous {
                            let member = target_for(self, member)?;
                            if current.insert(member) {
                                if path == "objects" { self.link_object(target, member)?; }
                                else { self.link_child(target, member)?; }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn clear_object_library_override(&mut self, object: Handle) -> Result<()> {
        let value = self.value(object)?;
        let Some(override_id) = value.follow("id.override_library").filter(|_| value.ptr("id.lib") == 0) else { return Ok(()); };
        let reference = override_id.ptr("reference");
        let root = override_id.ptr("hierarchy_root");
        let edit = Edit::with_next(self.document(),None,0);
        let branch = all_ids(edit.file).filter_map(|id| {
            let over = id.follow("id.override_library")?;
            (id.old() != object.old() && over.ptr("hierarchy_root") == root).then_some(id.old())
        }).any(|old| !pointer_uses(&edit,old,|owner,_,ty| owner == object.old() && !ty.starts_with("IDOverrideLibrary")).is_empty());
        if branch { return self.reset_object_library_override(object,true); }
        if edit.file.get(reference).is_none_or(|record| record.ty() != value.ty()) {
            return Err(ShimError::unsupported("the library override reference is unavailable"));
        }
        let is_object = value.ty() == "Object";
        self.edit(|edit| {
            remap_local(edit,&HashMap::from([(object.old(),reference)]))?;
            if is_object { edit.note_object_deleted(object.old()); }
            edit.delete(object.key)
        })
    }
}

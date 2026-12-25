use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError, all_collection_keys,
    relationships::{local, replace_collection_objects, update_scene_bases}, unlink::{pointer_uses,rewrite_pointers}};
use crate::dom::{authoring::{read_uint_slice,write_uint_slice},library::{LINKABLE,stored_library_path}};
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
                if self.kind(h)? == Kind::Object && self.doc.id_users(old) == 0 { instances.push(old); }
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
        if self.value(reference)?.ty() != "Object" { return Err(ShimError::unsupported("the library override reference object is unavailable")); }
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
        if edit.file.get(reference).is_none_or(|record| record.ty() != "Object") {
            return Err(ShimError::unsupported("the library override reference object is unavailable"));
        }
        self.edit(|edit| {
            remap_local(edit,&HashMap::from([(object.old(),reference)]))?;
            edit.note_object_deleted(object.old());
            edit.delete(object.key)
        })
    }
}

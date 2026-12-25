use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError, scene_info, unlink::rewrite_pointers};
use std::collections::{HashMap, HashSet};

pub struct SingleUserOptions {
    pub objects: bool,
    pub data: bool,
    pub materials: bool,
    pub animation: bool,
    pub data_animation: bool,
}

pub(super) fn local(edit: &Edit<'_>, owner: u64) -> bool {
    edit.file.get(owner).is_some_and(|id| id.ty() != "ID" && id.ptr("id.lib") == 0)
}

fn scene_collections(edit: &Edit<'_>, master: Key) -> Result<Vec<Key>> {
    let mut ordered = Vec::new();
    let mut pending = vec![master];
    let mut seen = HashSet::new();
    while let Some(key) = pending.pop() {
        if seen.insert(key) {
            ordered.push(key);
            pending.extend(edit.collection_data(key)?.children.iter().rev()
                .map(|&(_, child)| child).filter(|&child| child != 0).map(Key::id));
        }
    }
    Ok(ordered)
}

pub(super) fn replace_collection_objects(edit: &mut Edit<'_>, collection: Key, replacements: &HashMap<u64, u64>) -> Result<bool> {
    let data = edit.collection_data(collection)?;
    let mut affected = false;
    for &(link, object) in &data.links {
        if let Some(&copy) = replacements.get(&object) {
            let key = Key::data(collection.owner, link);
            edit.note_collection_link_removed(collection, link, object);
            if data.object_links(copy).is_empty() {
                edit.ptr(key, "ob", copy)?;
                edit.note_collection_link_added(collection, link, copy);
            } else {
                edit.unlink(collection, "gobject", key)?;
                edit.delete(key)?;
            }
            affected = true;
        }
    }
    Ok(affected)
}

pub(super) fn update_scene_bases(
    edit: &mut Edit<'_>, replacements: &HashMap<u64, u64>, changed_collections: &HashSet<Key>,
) -> Result<()> {
    let file = edit.file;
    for scene in file.ids("SC").filter(|scene| scene.ptr("id.lib") == 0) {
        let info = scene_info(scene);
        let Some(master) = info.master else { continue };
        if !scene_collections(edit, master)?.iter().any(|key| changed_collections.contains(key)) {
            continue;
        }
        for layer in info.view_layers {
            let mut replaced = HashSet::new();
            let mut retained = HashSet::new();
            let mut collections = Vec::new();
            collections.extend(edit.value(layer)?.list("layer_collections"));
            while let Some(node) = collections.pop() {
                if node.int("flag") & (1 << 4) != 0 { continue; }
                let collection = node.ptr("collection");
                if collection != 0 {
                    let key = if collection == master.old { master } else { Key::id(collection) };
                    let objects = if changed_collections.contains(&key) { &mut replaced } else { &mut retained };
                    for &(_, object) in &edit.collection_data(key)?.links {
                        if replacements.contains_key(&object) { objects.insert(object); }
                    }
                }
                collections.extend(node.list("layer_collections"));
            }
            let value = edit.value(layer)?;
            let bases = edit.view_data(layer)?;
            for (&old, &new) in replacements {
                if !replaced.contains(&old) { continue; }
                if retained.contains(&old) || bases.contains_object(new) {
                    if !bases.contains_object(new) {
                        let was_selected = bases.bases_for(old).iter().any(|&base| {
                            edit.value(Key::data(layer.owner,base)).is_ok_and(|base| base.int("flag") & 1 != 0)
                        });
                        super::view_layers::add_bases_to_views(edit, layer.owner, &[layer], &HashSet::from([new]), was_selected)?;
                    } else if !retained.contains(&old) {
                        if let Some(&base) = bases.bases_for(new).first() {
                            for &previous in bases.bases_for(old) {
                                let key = Key::data(layer.owner, previous);
                                if value.ptr("basact") == previous { edit.ptr(layer, "basact", base)?; }
                                edit.unlink(layer, "object_bases", key)?;
                                edit.delete(key)?;
                                edit.note_view_base_removed(layer, previous, old);
                            }
                        }
                    }
                    continue;
                }
                for &base in bases.bases_for(old) {
                    let key = Key::data(layer.owner, base);
                    let selected = edit.value(key)?.int("flag") & 1 != 0;
                    edit.ptr(key, "object", new)?;
                    edit.note_view_base_removed(layer, base, old);
                    edit.note_view_base_added(layer, base, new, selected);
                }
            }
        }
    }
    Ok(())
}

impl NativeEngine {
    fn single_data_needs_copy(&self, id: Handle) -> Result<bool> {
        Ok(self.value(id)?.ptr("id.lib") != 0 || self.doc.id_users(id.old()) > 1)
    }

    fn single_user_copy_actions(&mut self, owner: Handle) -> Result<()> {
        let data = self.value(owner)?;
        if let Some(adt) = data.follow("adt") {
            let key = Key::data(owner.owner(), adt.old());
            let actions = [adt.ptr("action"), adt.ptr("tmpact")];
            for (action, field, slot) in [
                (actions[0], "action", "last_slot_identifier"),
                (actions[1], "tmpact", "tmp_last_slot_identifier"),
            ] {
                if action != 0 {
                    let source = self.handle(Key::id(action))?;
                    let copy = self.copy_id(source)?;
                    // A clone retains the slot handle, identifier and type exactly.
                    self.edit(|edit| edit.ptr(key, field, copy.old()))?;
                } else if self.value(self.handle(key)?)?.field(slot).is_some() {
                    self.edit(|edit| edit.string(key, slot, ""))?;
                }
            }
        }
        if let Some(tree) = self.value(owner)?.follow("nodetree").filter(|tree| tree.ty() == "bNodeTree") {
            let tree = self.handle(Key::data(owner.owner(), tree.old()))?;
            self.single_user_copy_actions(tree)?;
        }
        Ok(())
    }

    fn copy_objects_for_scene(&mut self, scene: Handle, objects: &[Handle]) -> Result<HashMap<u64, u64>> {
        let mut candidates = HashSet::new();
        for other in self.items(Kind::Scene).into_iter().filter(|&other| other != scene) {
            candidates.extend(self.paths_scene_objects(other)?.into_iter().map(Handle::old));
        }
        let mut replacements = HashMap::new();
        for &object in objects {
            if candidates.contains(&object.old()) && self.value(object)?.ptr("id.lib") == 0 {
                let copy = self.copy_id(object)?;
                self.single_user_copy_actions(copy)?;
                replacements.insert(object.old(), copy.old());
            }
        }
        if !replacements.is_empty() {
            self.edit(|edit| {
                let file = edit.file;
                let info = scene_info(edit.value(scene.key)?);
                let master = info.master.ok_or_else(|| ShimError::missing("scene has no master collection"))?;
                let collections = scene_collections(edit, master)?;
                let mut owners: HashSet<_> = collections.iter().map(|key| key.owner).collect();
                for &key in &collections {
                    owners.extend(edit.collection_data(key)?.links.iter().map(|&(_, old)| *replacements.get(&old).unwrap_or(&old)));
                }
                let mut changed = HashSet::new();
                for collection in collections {
                    if local(edit, collection.owner) && replace_collection_objects(edit, collection, &replacements)? {
                        changed.insert(collection);
                    }
                }
                update_scene_bases(edit, &replacements, &changed)?;
                for (&old, &new) in &replacements {
                    rewrite_pointers(edit, old, new, |owner, _, ty| {
                        owners.contains(&owner) && !matches!(ty, "Base" | "CollectionObject")
                            && !ty.starts_with("IDOverrideLibrary")
                            && file.get(owner).is_some_and(|id| id.ptr("id.lib") == 0)
                    })?;
                }
                Ok(())
            })?;
        }
        Ok(replacements)
    }

    pub fn make_single_user(&mut self, scene: Handle, selected: Option<&[Handle]>, args: SingleUserOptions) -> Result<()> {
        if !(args.objects || args.data || args.materials || args.animation || args.data_animation) {
            return Ok(());
        }
        let targets: HashSet<_> = selected.into_iter().flatten().copied().collect();
        let mut copied_owners = HashSet::new();
        let mut objects = self.paths_scene_objects(scene)?;
        if selected.is_some() { objects.retain(|object| targets.contains(object)); }
        if args.objects {
            let replacements = self.copy_objects_for_scene(scene, &objects)?;
            copied_owners.extend(replacements.values().copied());
            for object in &mut objects {
                if let Some(&new) = replacements.get(&object.old()) {
                    *object = self.handle(Key::id(new))?;
                }
            }
        }
        objects.retain(|&object| self.value(object).is_ok_and(|v| v.ptr("id.lib") == 0));
        if args.data {
            let mut mesh_replacements = HashMap::new();
            for &object in &objects {
                let address = self.value(object)?.ptr("data");
                if address == 0 { continue; }
                let data = self.handle(Key::id(address))?;
                if self.value(data)?.ty() == "ID" {
                    return Err(ShimError::unsupported("obdata: linked object data has not been loaded"));
                }
                if !self.single_data_needs_copy(data)? { continue; }
                let copy = self.copy_id(data)?;
                self.single_user_copy_actions(copy)?;
                self.set_ptr(object, "data", Some(copy))?;
                copied_owners.insert(copy.old());
                if self.kind(data)? == Kind::Mesh {
                    mesh_replacements.insert(data.old(), copy.old());
                }
                if self.kind(data)? == Kind::Armature {
                    self.edit(|edit| {
                        let binding = edit.value(object.key)?;
                        let orig = edit.value(data.key)?;
                        let cloned = edit.value(copy.key)?;
                        let mut bones = HashMap::new();
                        let mut pending: Vec<_> = cloned.list("bonebase").collect();
                        while let Some(bone) = pending.pop() {
                            bones.insert(bone.string("name"), bone.old());
                            pending.extend(bone.list("childbase"));
                        }
                        if let Some(pose) = binding.follow("pose") {
                            for channel in pose.list("chanbase") {
                                let Some(bone) = orig.get(channel.ptr("bone")) else { continue; };
                                if let Some(&new) = bones.get(bone.string("name")) {
                                    edit.ptr(Key::data(object.old(), channel.old()), "bone", new)?;
                                }
                            }
                        }
                        Ok(())
                    })?;
                }
            }
            if !mesh_replacements.is_empty() {
                self.edit(|edit| {
                    let file = edit.file;
                    for mesh in file.ids("ME").filter(|mesh| mesh.ptr("id.lib") == 0) {
                        if let Some(&new) = mesh_replacements.get(&mesh.ptr("texcomesh")) {
                            edit.ptr(Key::id(mesh.old()), "texcomesh", new)?;
                        }
                    }
                    Ok(())
                })?;
            }
        }
        if args.materials {
            for &object in &objects {
                let linked_data = self.ptr(object, "data")?.is_some_and(|data| self.value(data).is_ok_and(|id| id.ptr("id.lib") != 0));
                for (slot, material) in self.material_slots(object)?.into_iter().enumerate() {
                    let Some(material) = material else { continue; };
                    if linked_data && self.material_slot_link(object, slot)? == "DATA" { continue; }
                    if self.single_data_needs_copy(material)? {
                        let copy = self.copy_id(material)?;
                        self.single_user_copy_actions(copy)?;
                        self.set_material_slot(object, slot, Some(copy))?;
                    }
                }
            }
        }
        for data_animation in [false, true] {
            if (data_animation && !args.data_animation) || (!data_animation && !args.animation) { continue; }
            for &object in &objects {
                let owner = if data_animation {
                    let Some(data) = self.ptr(object, "data")? else { continue; };
                    if self.value(data)?.ptr("id.lib") != 0 {
                        if self.value(data)?.follow("adt").is_some_and(|adt| adt.ptr("action") != 0) {
                            return Err(ShimError::unsupported("obdata_animation requires local animated object data"));
                        }
                        continue;
                    }
                    data
                } else { object };
                if let Some(action) = self.value(owner)?.follow("adt").map(|adt| adt.ptr("action")).filter(|&old| old != 0) {
                    let action = self.handle(Key::id(action))?;
                    // Blender's copies made with LIB_ID_COPY_ACTIONS retain the new action's
                    // initial user in this call, in addition to the animation binding.
                    if copied_owners.contains(&owner.old()) || self.single_data_needs_copy(action)? {
                        self.single_user_copy_actions(owner)?;
                    }
                }
            }
        }
        Ok(())
    }
}

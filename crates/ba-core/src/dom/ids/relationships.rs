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
        Ok(self.value(id)?.ptr("id.lib") != 0 || self.doc.has_id_users(id.old(), 2))
    }

    /// Copy an ID and the actions bound to its own or its embedded node tree's animation.
    pub fn copy_id_with_actions(&mut self, source: Handle) -> Result<Handle> {
        let copy = self.copy_id(source)?;
        self.single_user_copy_actions(copy)?;
        Ok(copy)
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
        let mut replacements = HashMap::new();
        for &object in objects {
            if self.scene_base_users(object).any(|owner| owner != scene.old()) && self.value(object)?.ptr("id.lib") == 0 {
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

    pub fn vse_scene_copy(&mut self, source: Handle, full: bool) -> Result<Handle> {
        self.vse_scene_copy_ids(source, full).map(|(copy, _)| copy)
    }

    pub(in crate::dom) fn vse_scene_copy_ids(&mut self, source: Handle, full: bool) -> Result<(Handle, HashMap<u64,u64>)> {
        let scene = self.value(source)?;
        if scene.ty() != "Scene" {
            return Err(ShimError::value("expected a scene to duplicate"));
        }

        fn actions(value: ba_blend::Value<'_>, pending: &mut Vec<u64>) {
            if let Some(adt) = value.follow("adt") {
                pending.extend([adt.ptr("action"), adt.ptr("tmpact")]);
                let mut strips = adt.list("nla_tracks").flat_map(|track| track.list("strips")).collect::<Vec<_>>();
                while let Some(strip) = strips.pop() {
                    pending.push(strip.ptr("act"));
                    strips.extend(strip.list("strips"));
                }
            }
            if let Some(tree) = value.follow("nodetree").filter(|tree| tree.ty() == "bNodeTree") {
                if tree.old() != value.old() {
                    actions(tree, pending);
                }
            }
        }
        fn children(value: ba_blend::Value<'_>, pending: &mut Vec<u64>) {
            pending.extend(value.list("children").map(|link| link.ptr("collection")));
            pending.extend(value.list("gobject").map(|link| link.ptr("ob")));
        }

        let master = scene.ptr("master_collection");
        let mut pending = scene.list("compositor_effects").map(|effect| effect.ptr("node_group")).collect::<Vec<_>>();
        actions(scene, &mut pending);
        if full {
            pending.extend([scene.ptr("world"), scene.ptr("gpd")]);
            if let Some(world) = scene.follow("rigidbody_world") {
                pending.extend([world.ptr("group"), world.ptr("constraints")]);
            }
            if let Some(root) = scene.follow("master_collection") {
                children(root, &mut pending);
            }
            for layer in scene.list("view_layers") {
                pending.extend(layer.list("freestyle_config.linesets").map(|set| set.ptr("linestyle")));
            }
        }
        let mut duplicates = Vec::new();
        let mut seen = HashSet::from([0, master, source.old()]);
        while let Some(old) = pending.pop() {
            if !seen.insert(old) { continue; }
            let Some(value) = self.document().get(old) else { continue; };
            let kind = Kind::from_type(value.ty());
            if kind.code().is_empty() || value.ptr("id.lib") != 0 {
                continue;
            }
            duplicates.push(self.handle(Key::id(old))?);
            actions(value, &mut pending);
            match kind {
                Kind::Collection => children(value, &mut pending),
                Kind::Object => {
                    // Blender's default duplication preferences copy object data and
                    // animation, but share materials, textures and external media.
                    if let Some(data) = value.follow("data") && matches!(Kind::from_type(data.ty()),
                        Kind::Mesh | Kind::Curve | Kind::Curves | Kind::Lattice | Kind::MetaBall |
                        Kind::Light | Kind::Armature | Kind::Camera | Kind::Speaker |
                        Kind::LightProbe | Kind::GreasePencil | Kind::PointCloud)
                    {
                        pending.push(data.old());
                    }
                    pending.push(value.ptr("instance_collection"));
                    if let Some(linking) = value.follow("light_linking") {
                        pending.extend([linking.ptr("receiver_collection"), linking.ptr("blocker_collection")]);
                    }
                    pending.extend(value.list("particlesystem").map(|ps| ps.ptr("part")));
                }
                Kind::Mesh | Kind::Curve | Kind::Lattice => pending.push(value.ptr("key")),
                _ => {}
            }
        }
        let copy = self.copy_id(source)?;
        let new_master = self.value(copy)?.ptr("master_collection");
        let mut ids = HashMap::from([(source.old(), copy.old())]);
        for original in duplicates {
            ids.insert(original.old(), self.copy_id(original)?.old());
        }
        let copied = ids.values().copied().collect::<HashSet<_>>();
        self.edit(|edit| {
            for (&old, &new) in &ids {
                rewrite_pointers(edit, old, new, |owner, _, ty| {
                    copied.contains(&owner) && !ty.starts_with("IDOverrideLibrary")
                })?;
            }
            if full {
                for &old in ids.keys() {
                    let Some(collection) = edit.file.get(ids[&old]).filter(|v| v.ty() == "Collection") else { continue; };
                    for parent in collection.list("parents") {
                        let key = Key::data(collection.old(), parent.old());
                        let target = parent.ptr("collection");
                        if target == master {
                            edit.ptr(key, "collection", new_master)?;
                        } else if !ids.contains_key(&target) {
                            edit.unlink(Key::id(collection.old()), "parents", key)?;
                            edit.delete(key)?;
                        }
                    }
                }
            }
            Ok(())
        })?;
        Ok((copy, ids))
    }

    fn scene_base_users(&self, object: Handle) -> impl Iterator<Item = u64> + '_ {
        self.document().ids("SC").filter_map(move |scene| {
            let found = scene.list("view_layers").any(|layer| {
                let key = Key::data(scene.old(), layer.old());
                super::super::view_data(Some(&self.doc.cache), key, layer)
                    .contains_object(object.old())
            });
            found.then_some(scene.old())
        })
    }

    pub fn make_single_user(&mut self, scene: Handle, selected: Option<&[Handle]>, args: SingleUserOptions) -> Result<()> {
        if !(args.objects || args.data || args.materials || args.animation || args.data_animation) {
            return Ok(());
        }
        let mut copied_owners = HashSet::new();
        let mut objects = if let Some(selected) = selected {
            let mut unique = HashSet::with_capacity(selected.len());
            selected.iter().copied().filter(|&object|
                unique.insert(object) && self.scene_base_users(object).any(|owner| owner == scene.old())
            ).collect()
        } else {
            self.paths_scene_objects(scene)?
        };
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
            // Object.data is a real user. Count those links once; only IDs with
            // fewer than two known users need a full reference count.
            let mut object_users = HashMap::new();
            for &object in &objects {
                let address = self.value(object)?.ptr("data");
                if address != 0 {
                    object_users.insert(address, 0_i64);
                }
            }
            for object in self.document().ids("OB") {
                if let Some(count) = object_users.get_mut(&object.ptr("data")) {
                    *count += 1;
                }
            }
            for &object in &objects {
                let address = self.value(object)?.ptr("data");
                if address == 0 { continue; }
                let data = self.handle(Key::id(address))?;
                if self.value(data)?.ty() == "ID" {
                    return Err(ShimError::unsupported("obdata: linked object data has not been loaded"));
                }
                let object_count = object_users.get_mut(&address).unwrap();
                let cleared = self.doc.apidata_cleared_users.get(&address).copied().unwrap_or(0);
                if *object_count <= cleared.max(0).saturating_add(1)
                    && !self.single_data_needs_copy(data)?
                {
                    continue;
                }
                let copy = self.copy_id(data)?;
                self.single_user_copy_actions(copy)?;
                self.set_ptr(object, "data", Some(copy))?;
                *object_count -= 1;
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

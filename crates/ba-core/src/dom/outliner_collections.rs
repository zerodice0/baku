use super::{Handle, Kind, NativeEngine, Result, ShimError, edit::Key};
use std::collections::{HashMap, HashSet};

const MASTER: i64 = 1 << 5;
const EXCLUDE: i64 = 1 << 4;
const HIDE: i64 = 1 << 7;
const PREVIOUS_EXCLUDE: i64 = 1 << 8;
const BASE_HIDDEN: i64 = 1 << 8;

impl NativeEngine {
    pub fn outliner_active_collection(&self, scene: Handle) -> Result<Handle> {
        let root = || self.ptr(scene, "collection")?.ok_or_else(|| ShimError::missing("no scene collection"));
        let layer = self.view_layer()?;
        if layer.owner() != scene.old() { return root(); }
        let Some(active) = self.ptr(layer, "active_layer_collection")? else { return root(); };
        self.ptr(active, "collection")?.map_or_else(root, Ok)
    }

    pub fn outliner_edit_layer_collections(&mut self, collections: &[Handle], bit: i64, set: bool, recursive: bool, edit_objects: bool) -> Result<()> {
        let mut next = HashMap::new();
        let mut objects = HashSet::new();
        for &h in collections {
            let mut pending = vec![(h, true)];
            while let Some((h, root)) = pending.pop() {
                let v = self.value(h)?;
                let flag = next.get(&h).copied().unwrap_or_else(|| v.int("flag"));
                let updated = if bit == EXCLUDE {
                    if set {
                        let remember = if root { 0 } else if flag & EXCLUDE != 0 { PREVIOUS_EXCLUDE } else { 0 };
                        flag & !PREVIOUS_EXCLUDE | remember | EXCLUDE
                    } else if flag & PREVIOUS_EXCLUDE == 0 { flag & !EXCLUDE }
                    else { flag }
                } else if set { flag | bit } else { flag & !bit };
                next.insert(h, updated);
                if recursive { pending.extend(v.list("layer_collections").filter_map(|child| {
                    self.handle(Key::data(h.owner(), child.old())).ok().map(|child| (child, false))
                })); }
                if edit_objects && let Some(collection) = v.follow("collection") {
                    objects.extend(collection.list("gobject").map(|link| link.ptr("ob")));
                }
            }
        }
        self.edit(|edit| {
            let mut owners = HashSet::new();
            for (h, flag) in next {
                if edit.value(h.key)?.int("flag") != flag {
                    edit.int(h.key, "flag", flag)?;
                    owners.insert(h.owner());
                }
            }
            for owner in owners {
                for layer in layers_for_scene(edit, owner)? {
                    if edit_objects { hide_bases(edit, layer, Some(&objects), set)?; }
                    sync_layer_bases(edit, layer)?;
                }
            }
            Ok(())
        })
    }

    fn outliner_layer_roots(&self, layer: Handle) -> Result<Vec<Handle>> {
        self.value(layer)?.list("layer_collections").next().into_iter()
            .flat_map(|root| root.list("layer_collections"))
            .map(|child| self.handle(Key::data(layer.owner(), child.old()))).collect()
    }

    pub fn outliner_hide_objects(&mut self, objects: Option<&HashSet<u64>>, hide: bool) -> Result<()> {
        let layer = self.view_layer()?;
        self.edit(|e| {
            hide_bases(e, layer.key, objects, hide)?;
            sync_layer_bases(e, layer.key)
        })
    }

    pub fn outliner_unhide_all(&mut self) -> Result<()> {
        let layer = self.view_layer()?;
        let roots = self.outliner_layer_roots(layer)?;
        self.outliner_edit_layer_collections(&roots, HIDE, false, true, false)?;
        self.outliner_hide_objects(None, false)
    }

    pub fn outliner_select_collection_objects(&mut self, collections: &[Handle], select: bool) -> Result<()> {
        let layer = self.view_layer()?;
        let mut objects = HashSet::new();
        let mut visited = HashSet::new();
        let mut pending = collections.to_vec();
        while let Some(collection) = pending.pop() {
            if !visited.insert(collection) { continue; }
            let v = self.value(collection)?;
            if v.int("flag") & EXCLUDE != 0 { continue; }
            if let Some(collection) = v.follow("collection").filter(|c| c.int("flag") & 2 == 0) {
                objects.extend(collection.list("gobject").map(|object| object.ptr("ob")));
            }
            pending.extend(v.list("layer_collections").filter_map(|child| self.handle(Key::data(collection.owner(), child.old())).ok()));
        }
        let record = self.value(layer)?;
        let view = super::view_data(Some(&self.doc.cache), layer.key, record);
        let changes: Vec<_> = objects.into_iter().flat_map(|object| view.bases_for(object).iter().copied().filter_map(|base| {
            let flag = record.local_get(base)?.int("flag");
            ((flag & 1 != 0) != select && (!select || flag & 4 != 0)).then_some((base, select))
        })).collect();
        self.apply_view_selection(layer, &changes, None)
    }

    pub fn outliner_collection_isolate(&mut self, targets: &[Handle], extend: bool) -> Result<()> {
        let Some(&first) = targets.first() else { return Ok(()); };
        let layer = self.view_layer()?;
        let roots = self.outliner_layer_roots(layer)?;
        let target_set: HashSet<_> = targets.iter().copied().collect();
        let mut allowed = HashSet::new();
        let mut rows = Vec::new();
        let mut pending: Vec<_> = roots.into_iter().map(|h| (h, None, false)).collect();
        while let Some((h, parent, inherited)) = pending.pop() {
            let index = rows.len();
            let wanted = inherited || target_set.contains(&h);
            rows.push((h, parent));
            if wanted { allowed.insert(h); }
            pending.extend(self.value(h)?.list("layer_collections").filter_map(|child| {
                self.handle(Key::data(h.owner(), child.old())).ok().map(|child| (child, Some(index), wanted))
            }));
        }
        for &(h, parent) in rows.iter().rev() {
            if allowed.contains(&h) && let Some(i) = parent { allowed.insert(rows[i].0); }
        }
        let isolated = rows.iter().all(|&(h, _)| (self.value(h).is_ok_and(|v| v.int("flag") & HIDE == 0)) == allowed.contains(&h));
        let hide_target = self.value(first)?.int("flag") & HIDE == 0;
        self.edit(|edit| {
            for (h, _) in rows {
                let flag = edit.value(h.key)?.int("flag");
                let hidden = if extend {
                    if target_set.contains(&h) { hide_target } else if allowed.contains(&h) && !hide_target { false }
                    else { flag & HIDE != 0 }
                } else { !isolated && !allowed.contains(&h) };
                let next = if hidden { flag | HIDE } else { flag & !HIDE };
                if next != flag { edit.int(h.key, "flag", next)?; }
            }
            sync_layer_bases(edit, layer.key)
        })
    }

    pub fn outliner_set_collection_flag(&mut self, collections: &[Handle], bit: i64, set: bool) -> Result<()> {
        self.edit(|edit| {
            let mut changed = false;
            for &collection in collections {
                let value = edit.value(collection.key)?;
                let flag = value.int("flag");
                if flag & MASTER != 0 || value.ptr("id.lib") != 0 { continue; }
                let next = if set { flag | bit } else { flag & !bit };
                if next == flag { continue; }
                edit.int(collection.key, "flag", next)?;
                changed = true;
            }
            if changed {
                let file = edit.file;
                for scene in file.ids("SC").filter(|scene| scene.ptr("id.lib") == 0) {
                    for layer in layers_for_scene(edit, scene.old())? { sync_layer_bases(edit, layer)?; }
                }
            }
            Ok(())
        })
    }

    pub fn outliner_collection_instance(&mut self, scene: Handle, source: Handle, parent: Handle) -> Result<Handle> {
        let name = self.value(source)?.id_name().to_owned();
        let location = self.value(scene)?.floats::<3>("cursor.location");
        let object = self.create_unlinked_object(&name, None)?;
        self.edit(|edit| {
            edit.ptr(object.key, "instance_collection", source.old())?;
            edit.int(object.key, "transflag", 1 << 8)?;
            edit.floats(object.key, "loc", &location)?;
            edit.floats(object.key, "empty_drawsize", &[1.0])
        })?;
        self.link_object(parent, object)?;
        Ok(object)
    }

    pub fn outliner_delete_collection_keep_members(&mut self, collection: Handle) -> Result<()> {
        let value = self.value(collection)?;
        if value.int("flag") & MASTER != 0 || value.ptr("id.override_library") != 0 { return Ok(()); }
        let child_sdna = self.document().dna().find("CollectionChild");
        let mut seen = HashSet::new();
        let mut parents = Vec::new();
        for hit in self.document().pointer_blocks(collection.old()) {
            if Some(hit.meta.sdna) != child_sdna || !seen.insert(hit.owner) { continue; }
            let Some(owner) = self.document().get(hit.owner) else { continue; };
            let key = if owner.ty() == "Scene" { Key::data(hit.owner, owner.ptr("master_collection")) }
                else { Key::id(hit.owner) };
            if let Ok(parent) = self.handle(key) { parents.push(parent); }
        }
        let objects = self.collection_items(collection, "objects")?;
        let children = self.collection_items(collection, "children")?;
        for parent in parents {
            let v = self.value(parent)?;
            if v.ptr("id.lib") != 0 || v.ptr("id.override_library") != 0 { return Ok(()); }
            let members = self.collection_items(parent, "objects")?.into_iter().collect::<HashSet<_>>();
            let sub = self.collection_items(parent, "children")?.into_iter().collect::<HashSet<_>>();
            for &object in &objects {
                if !members.contains(&object) { self.link_object(parent, object)?; }
            }
            for &child in &children {
                if !sub.contains(&child) { self.link_child(parent, child)?; }
            }
        }
        self.outliner_delete_id(collection)
    }

    pub fn outliner_delete_collection_hierarchy(&mut self, roots: &[Handle]) -> Result<()> {
        let mut seen = HashSet::new();
        let mut ordered = Vec::new();
        let mut objects = HashSet::new();
        let mut pending = roots.to_vec();
        while let Some(h) = pending.pop() {
            if !seen.insert(h) { continue; }
            let v = self.value(h)?;
            if v.int("flag") & MASTER != 0 || v.ptr("id.lib") != 0 || v.ptr("id.override_library") != 0 { continue; }
            ordered.push(h);
            pending.extend(self.collection_items(h, "children")?);
            objects.extend(self.collection_items(h, "objects")?);
        }
        for h in ordered.into_iter().rev() { self.remove_unlinking(h)?; }
        for object in objects {
            if self.doc.id_users_computed(object.old()) == 0 && self.value(object).is_ok_and(|v| v.ptr("id.lib") == 0) {
                self.remove_object_unlinking(object)?;
            }
        }
        Ok(())
    }

    pub fn outliner_remove_unused_object(&mut self, object: Handle) -> Result<()> {
        if self.doc.id_users_computed(object.old()) == 0 { self.outliner_delete_id(object)?; }
        Ok(())
    }

    pub fn outliner_select_linked(&mut self, scene: Handle, id: Handle) -> Result<()> {
        let kind = self.kind(id)?;
        let mut linked = Vec::new();
        for object in self.collection_items(scene, "objects")? {
            let v = self.value(object)?;
            let yes = match kind {
                Kind::Object => v.ptr("parent") == id.old(),
                Kind::Collection => v.ptr("instance_collection") == id.old(),
                Kind::Material => self.material_slots(object)?.contains(&Some(id)),
                Kind::Action => v.follow("adt").is_some_and(|adt| adt.ptr("action") == id.old()),
                Kind::Image => v.int("type") == 0 && v.ptr("data") == id.old(),
                _ => v.ptr("data") == id.old(),
            };
            if yes { linked.push(object); }
        }
        for object in linked { self.set_object_selected(object, true)?; }
        Ok(())
    }

    pub fn outliner_select_object_in_scene(&mut self, scene: Handle, object: Handle) -> Result<()> {
        let layers = self.collection_items(scene, "view_layers")?;
        for layer in layers {
            let value = self.value(layer)?;
            let view = super::view_data(Some(&self.doc.cache), layer.key, value);
            if let Some(&base) = view.bases_for(object.old()).first()
                && value.local_get(base).is_some_and(|base| base.int("flag") & 4 != 0)
            {
                self.apply_view_selection(layer, &[(base, true)], None)?;
            }
        }
        Ok(())
    }

    pub fn outliner_drop_collection(
        &mut self, to: Handle, ids: &[(Handle, Option<Handle>)], descendants: bool,
        relative: Option<(Handle, bool)>, custom: bool, siblings: Option<&HashSet<Handle>>,
    ) -> Result<bool> {
        let value = self.value(to)?;
        let mut existing_objects: HashSet<_> = value.list("gobject").map(|v| v.ptr("ob")).collect();
        let mut existing_collections: HashSet<_> = value.list("children").map(|v| v.ptr("collection")).collect();
        let mut moved = Vec::new();
        let mut processed = HashSet::new();
        let mut sources = HashMap::<Handle, HashSet<Handle>>::new();
        let mut children = HashMap::<Handle, HashMap<Handle, Vec<Handle>>>::new();
        let mut changed = false;

        for &(id, from) in ids {
            let is_object = self.kind(id)? == Kind::Object;
            let from = from.filter(|&from| self.value(from).is_ok_and(|v| v.ptr("id.lib") == 0 && v.ptr("id.override_library") == 0));
            if id == to || from == Some(id) { continue; }
            if !is_object && self.value(id)?.int("flag") & MASTER != 0 { continue; }
            let mut pending = vec![id];
            if is_object && let Some(from) = from {
                let members = match sources.entry(from) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => entry.insert(self.collection_items(from, "objects")?.into_iter().collect()),
                };
                if descendants && from != to {
                    let index = match children.entry(from) {
                        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            let mut index = HashMap::<Handle, Vec<Handle>>::new();
                            for &child in members.iter() {
                                if let Some(parent) = self.ptr(child, "parent")? {
                                    index.entry(parent).or_default().push(child);
                                }
                            }
                            entry.insert(index)
                        }
                    };
                    let mut work = 0;
                    while work < pending.len() {
                        if let Some(children) = index.remove(&pending[work]) { pending.extend(children); }
                        work += 1;
                    }
                }
            }

            if !is_object && !existing_collections.contains(&id.old()) {
                let mut check = vec![id];
                let mut seen = HashSet::new();
                let mut cycle = false;
                while let Some(candidate) = check.pop() {
                    if candidate == to { cycle = true; break; }
                    if seen.insert(candidate) { check.extend(self.collection_items(candidate, "children")?); }
                }
                if cycle { continue; }
            }
            for item in pending {
                if !processed.insert((item, from)) { continue; }
                if is_object {
                    if existing_objects.insert(item.old()) { self.link_object(to, item)?; changed = true; }
                    if let Some(from) = from.filter(|from| *from != to)
                        && sources.get_mut(&from).is_some_and(|items| items.remove(&item))
                    {
                        self.unlink_object(from, item)?;
                        changed = true;
                    }
                } else {
                    if existing_collections.insert(item.old()) { self.link_child(to, item)?; changed = true; }
                    if let Some(from) = from.filter(|from| *from != to)
                        && self.collection_items(from, "children")?.contains(&item)
                    {
                        self.unlink_child(from, item)?;
                        changed = true;
                    }
                }
                moved.push(item.old());
            }
        }

        if custom && !moved.is_empty() {
            let value = self.value(to)?;
            let order: HashMap<_, _> = ids.iter().enumerate().map(|(index, (h, _))| (h.old(), index)).collect();
            let sibling_ids = siblings.map(|items| items.iter().map(|h| h.old()).collect::<HashSet<_>>());
            let (order_ref, sibling_ids) = (&order, sibling_ids.as_ref());
            let mut rows: Vec<_> = [("gobject", "ob", true), ("children", "collection", false)].into_iter()
                .flat_map(|(list, field, object)| value.list(list).filter_map(move |link| {
                    let id = link.follow(field)?;
                    let parented = object && siblings.is_some();
                    if let Some(sibling_ids) = sibling_ids
                        && (!object || !sibling_ids.contains(&id.old())) && !order_ref.contains_key(&id.old())
                    { return None; }
                    let sort = link.int(if parented { "parented_sort_index" } else { "sort_index" });
                    Some((id.old(), Key::data(to.owner(), link.old()), if sort < 0 { i64::MAX } else { sort }, object, id.id_name()))
                })).collect();
            if let Some(siblings) = siblings {
                for &object in siblings {
                    if existing_objects.contains(&object.old()) { continue; }
                    if let Some((key, link)) = self.doc.cache.object_collection_links(self.document(), object.old(), true)
                        .into_iter().find_map(|(collection, old)| {
                            let key = Key::data(collection.owner, old);
                            key.value(self.document()).ok().map(|link| (key, link))
                        }) {
                        let sort = link.int("parented_sort_index");
                        rows.push((object.old(), key,
                            if sort < 0 { i64::MAX } else { sort }, true, self.value(object)?.id_name()));
                    }
                }
            }
            rows.sort_by(|a, b| (a.2, a.3, a.4).cmp(&(b.2, b.3, b.4)));
            let source: HashMap<_, _> = if siblings.is_some() {
                moved.iter().filter_map(|id| order.get(id).map(|&i| (*id, i))).collect()
            } else { moved.iter().enumerate().map(|(i, &id)| (id, i)).collect() };
            let mut dragged = Vec::new();
            rows.retain(|row| {
                if let Some(&position) = source.get(&row.0) { dragged.push((position, *row)); false } else { true }
            });
            if !changed && relative.is_some_and(|(target, _)| source.contains_key(&target.old())) {
                return Ok(false);
            }
            let index = relative.and_then(|(target, after)| rows.iter().position(|row| row.0 == target.old())
                .map(|index| index + usize::from(after))).unwrap_or(rows.len());
            dragged.sort_by_key(|&(pos, _)| pos);
            rows.splice(index..index, dragged.into_iter().map(|(_, row)| row));
            let edits = rows.iter().enumerate().filter_map(|(index, row)| (row.2 != index as i64)
                .then_some((row.1, index as i64, if row.3 && siblings.is_some() { "parented_sort_index" } else { "sort_index" }))).collect::<Vec<_>>();
            if !edits.is_empty() {
                self.edit(|e| {
                    for (link, index, field) in edits { e.int(link, field, index)?; }
                    Ok(())
                })?;
                changed = true;
            }
        } else if let Some((target, after)) = relative {
            let value = self.value(to)?;
            let mut ordered: Vec<_> = value.list("children").map(|link| (link.ptr("collection"), link.old())).collect();
            let moved = moved.into_iter().collect::<HashSet<_>>();
            if !moved.contains(&target.old()) {
                let mut dragged = Vec::new();
                ordered.retain(|row| if moved.contains(&row.0) { dragged.push(*row); false } else { true });
                if let Some(i) = ordered.iter().position(|row| row.0 == target.old()) && !dragged.is_empty() {
                    ordered.splice(i + usize::from(after)..i + usize::from(after), dragged);
                    self.edit(|e| {
                        for (i, &(_, old)) in ordered.iter().enumerate() {
                            let key = Key::data(to.owner(), old);
                            let prev = i.checked_sub(1).map_or(0, |i| ordered[i].1);
                            let next = ordered.get(i + 1).map_or(0, |row| row.1);
                            if e.value(key)?.ptr("prev") != prev { e.ptr(key, "prev", prev)?; }
                            if e.value(key)?.ptr("next") != next { e.ptr(key, "next", next)?; }
                        }
                        e.ptr(to.key, "children.first", ordered.first().map_or(0, |row| row.1))?;
                        e.ptr(to.key, "children.last", ordered.last().map_or(0, |row| row.1))
                    })?;
                    changed = true;
                }
            }
        }
        Ok(changed)
    }

    pub fn outliner_duplicate_collection(&mut self, source: Handle, parent: Handle, linked: bool) -> Result<Handle> {
        let mut collections = HashMap::new();
        let mut objects = HashMap::new();
        const DEFAULT_DUP: i64 = 0xe_f63f;
        let flags = if linked { 0 } else {
            self.with_user_preferences(|user| Ok(user.int(user.root(), "dupflag").unwrap_or(DEFAULT_DUP)))?
        };
        // A linked root is explicitly being localized. Linked dependencies of a
        // local root stay shared unless the internal DUP_LINKED_ID flag is on.
        let copy_linked = self.value(source)?.ptr("id.lib") != 0 || flags & (1 << 30) != 0;
        let can_copy = |e: &NativeEngine, id| e.value(id).is_ok_and(|v| copy_linked || v.ptr("id.lib") == 0);
        let mut dependencies = HashMap::new();
        let mut tasks = vec![source];
        while let Some(collection) = tasks.pop() {
            if collections.contains_key(&collection) || !can_copy(self, collection) { continue; }
            let copy = self.copy_id(collection)?;
            collections.insert(collection, copy);
            for object in self.collection_items(collection, "objects")? {
                if objects.contains_key(&object) || !can_copy(self, object) { continue; }
                objects.insert(object, self.copy_id(object)?);
                if let Some(original) = self.ptr(object, "data")? {
                    let bit = match self.value(object)?.int("type") {
                        1 => 0, 2 => 1, 3 => 2, 4 => 3, 5 => 4, 10 => 5,
                        25 => 9, 13 => 12, 30 => 13, 27 => 14, 28 => 15, 29 => 16,
                        22 => 17, 11 => 18, 12 => 19, _ => 62,
                    };
                    if flags & (1 << bit) != 0 && can_copy(self, original) {
                        duplicate_dependency(self, original, &mut dependencies)?;
                    }
                }
                if flags & (1 << 11) != 0 {
                    let particles: Vec<_> = self.value(object)?.list("particlesystem")
                        .map(|system| system.ptr("part")).filter(|&address| address != 0).collect();
                    for address in particles {
                        let settings = self.handle(Key::id(address))?;
                        if can_copy(self, settings) { duplicate_dependency(self, settings, &mut dependencies)?; }
                    }
                }
            }
            tasks.extend(self.collection_items(collection, "children")?.into_iter().rev());
        }
        let root = collections[&source];
        objects.extend(collections);
        let mut pending: Vec<_> = objects.keys().chain(dependencies.keys()).copied().collect();
        pending.sort_unstable_by_key(|h| h.old());
        let mut visited = HashSet::new();
        while let Some(id) = pending.pop() {
            if !visited.insert(id) { continue; }
            let kind = self.kind(id)?;
            if flags & (1 << 7) != 0
                && matches!(kind, Kind::Object | Kind::Mesh | Kind::Curve | Kind::Curves | Kind::Volume | Kind::MetaBall | Kind::GreasePencil)
            {
                for material in self.outliner_duplicate_material_refs(id)? {
                    if can_copy(self, material) {
                        duplicate_dependency(self, material, &mut dependencies)?;
                        pending.push(material);
                    }
                }
            }
            if flags & (1 << 10) != 0 && let Some(&copy) = objects.get(&id).or_else(|| dependencies.get(&id)) {
                self.outliner_duplicate_actions(copy, copy_linked, &mut dependencies)?;
            }
            if let Some(copy) = dependencies.get(&id).copied()
                && let (Ok(Some(key)), Ok(Some(clone))) = (self.ptr(id, "shape_keys"), self.ptr(copy, "shape_keys"))
                && key != clone
            {
                dependencies.insert(key, clone);
                pending.push(key);
            }
        }
        objects.extend(dependencies);
        self.outliner_remap_duplicates(&objects)?;
        self.link_child(parent, root)?;
        let original_link = self.value(parent)?.list("children").find(|link| link.ptr("collection") == source.old());
        if let Some(original) = original_link {
            let bytes = original.field("light_linking").map(|v| v.bytes().to_vec());
            let copy = self.value(parent)?.list("children").find(|link| link.ptr("collection") == root.old());
            if let (Some(bytes), Some(copy)) = (bytes, copy) {
                let key = Key::data(parent.owner(), copy.old());
                self.edit(|edit| {
                    edit.field(key, "light_linking")?.copy_from_slice(&bytes);
                    Ok(())
                })?;
            }
            self.outliner_drop_collection(parent, &[(root, Some(parent))], false, Some((source, true)), false, None)?;
        }
        Ok(root)
    }
}

fn duplicate_dependency(e: &mut NativeEngine, id: Handle, map: &mut HashMap<Handle, Handle>) -> Result<()> {
    if let std::collections::hash_map::Entry::Vacant(entry) = map.entry(id) {
        entry.insert(e.copy_id(id)?);
    }
    Ok(())
}

fn hide_bases(edit: &mut super::edit::Edit<'_>, layer: Key, objects: Option<&HashSet<u64>>, hide: bool) -> Result<()> {
    let changes: Vec<_> = edit.value(layer)?.list("object_bases").filter_map(|base| {
        if objects.is_some_and(|set| !set.contains(&base.ptr("object"))) { return None; }
        let flag = base.int("flag");
        let updated = if hide { flag | BASE_HIDDEN } else { flag & !BASE_HIDDEN };
        (updated != flag).then_some((base.old(), updated))
    }).collect();
    for (base, flag) in changes { edit.int(Key::data(layer.owner, base), "flag", flag)?; }
    Ok(())
}

fn layers_for_scene(edit: &super::edit::Edit<'_>, owner: u64) -> Result<Vec<Key>> {
    Ok(edit.value(Key::id(owner))?.list("view_layers").map(|v| Key::data(owner, v.old())).collect())
}

fn sync_layer_bases(edit: &mut super::edit::Edit<'_>, layer: Key) -> Result<()> {
    const COLLECTION_FLAGS: i64 = 2 | 4 | 16 | 64 | 128 | (1 << 10) | (1 << 11);
    let layer_value = edit.value(layer)?;
    let master = edit.value(Key::id(layer.owner))?.ptr("master_collection");
    let mut pending: Vec<_> = layer_value.list("layer_collections").map(|v| (v.old(), 0, false)).collect();
    let mut object_flags = HashMap::<u64, i64>::new();
    while let Some((address, restriction, hide)) = pending.pop() {
        let node = edit.value(Key::data(layer.owner, address))?;
        let flags = node.int("flag");
        if flags & EXCLUDE != 0 { continue; }
        let collection = node.ptr("collection");
        let key = if collection == master { Key::data(layer.owner, collection) } else { Key::id(collection) };
        let restriction = restriction | edit.value(key)?.int("flag") & (1 | 2 | 8);
        let hide = hide || flags & HIDE != 0;
        let mut base = 0;
        if restriction & 1 == 0 {
            base |= 2 | 64;
            if !hide { base |= 16; }
            if restriction & 2 == 0 { base |= 4; }
        }
        if restriction & 8 == 0 { base |= 128; }
        if flags & 32 != 0 { base |= 1 << 10; }
        if flags & 64 != 0 { base |= 1 << 11; }
        for &(_, object) in &edit.collection_data(key)?.links {
            *object_flags.entry(object).or_default() |= base;
        }
        pending.extend(node.list("layer_collections").map(|v| (v.old(), restriction, hide)));
    }

    let mut existing: Vec<_> = layer_value.list("object_bases").map(|v| (v.old(), v.ptr("object"))).collect();
    let active = layer_value.ptr("basact");
    let bases = edit.view_data(layer)?;
    let mut missing: Vec<_> = object_flags.iter().filter(|&(object, _)| !bases.contains_object(*object))
        .map(|(&object, &bits)| (object, bits)).collect();
    missing.sort_unstable_by_key(|&(object, _)| object);
    for (object, bits) in missing {
        let base = super::ids::view_layers::add_base(edit, layer.owner, layer, object, bits)?;
        existing.push((base.old(), object));
    }
    for (base, object) in existing {
        let key = Key::data(layer.owner, base);
        let Some(&bits) = object_flags.get(&object) else {
            if base == active { edit.ptr(layer, "basact", 0)?; }
            edit.unlink(layer, "object_bases", key)?;
            edit.delete(key)?;
            edit.note_view_base_removed(layer, base, object);
            continue;
        };
        let original = edit.value(key)?.int("flag");
        let mut flag = original & !COLLECTION_FLAGS | bits;
        if let Ok(ob) = edit.value(Key::id(object)) {
            let restrict = if ob.field("visibility_flag").is_some() { ob.int("visibility_flag") } else { ob.int("restrictflag") };
            if restrict & 1 != 0 { flag &= !64; }
            if restrict & 2 != 0 { flag &= !4; }
            if restrict & 4 != 0 { flag &= !128; }
        }
        if flag & BASE_HIDDEN != 0 || flag & 64 == 0 { flag &= !(2 | 4 | 16); }
        if flag & 4 == 0 { flag &= !1; }
        if original != flag { edit.int(key, "flag", flag)?; }
        if edit.value(key)?.int("flag_from_collection") != bits { edit.int(key, "flag_from_collection", bits)?; }
    }
    Ok(())
}

//! Scene view-layer creation, collection trees, bases and removal.

use super::{
    CollInfo, Edit, Handle, Key, Kind, NativeEngine, Result, ShimError, collect_coll_info,
    delete_lc_node, int_if, lc_tree_from_list,
};
use std::{borrow::Cow, collections::HashSet};

pub(super) const BASE_FLAG: i64 = 726;
const BASE_SELECTED: i64 = 1;
const BASE_FLAG_FROM_COLLECTION: i64 = 214;
const MAX_NAME: usize = 63;

pub(super) fn create_lc_tree(
    e: &mut Edit<'_>,
    scene_owner: u64,
    parent: Key,
    info: &CollInfo,
) -> Result<Key> {
    create_lc_tree_with_excluded_children(e, scene_owner, parent, info, false)
}

fn create_lc_tree_with_excluded_children(
    e: &mut Edit<'_>,
    scene_owner: u64,
    parent: Key,
    info: &CollInfo,
    exclude_children: bool,
) -> Result<Key> {
    let lc = e.add(scene_owner, "LayerCollection", 1)?;
    e.ptr(lc, "collection", info.old)?;
    e.int(lc, "local_collections_bits", -1)?;
    e.push(parent, "layer_collections", lc)?;
    for child in &info.children {
        let child = create_lc_tree(e, scene_owner, lc, child)?;
        if exclude_children {
            e.int(child, "flag", 1 << 4)?;
        }
    }
    Ok(lc)
}

pub(super) fn add_bases_to_views(
    e: &mut Edit<'_>,
    scene_owner: u64,
    view_layers: &[Key],
    objects: &HashSet<u64>,
    select_new: bool,
) -> Result<()> {
    let flags = BASE_FLAG | if select_new { BASE_SELECTED } else { 0 };
    let mut ordered: Vec<_> = objects.iter().copied().collect();
    ordered.sort_unstable();
    for &view_layer in view_layers {
        let existing = e.view_data(view_layer)?;
        for &object in &ordered {
            if existing.contains_object(object) {
                continue;
            }
            add_base(e, scene_owner, view_layer, object, flags)?;
        }
    }
    Ok(())
}

pub(in crate::dom) fn add_base(
    e: &mut Edit<'_>,
    scene_owner: u64,
    view_layer: Key,
    object: u64,
    flags: i64,
) -> Result<Key> {
    let base = e.add(scene_owner, "Base", 1)?;
    e.ptr(base, "object", object)?;
    e.int(base, "flag", flags)?;
    e.int(base, "flag_from_collection", BASE_FLAG_FROM_COLLECTION)?;
    e.push(view_layer, "object_bases", base)?;
    e.note_view_base_added(view_layer, base.old(), object, flags & BASE_SELECTED != 0);
    Ok(base)
}

fn add_collection_bases(
    e: &mut Edit<'_>,
    layer: Key,
    info: &CollInfo,
    seen: &mut HashSet<u64>,
) -> Result<()> {
    for &object in &info.objects {
        if seen.insert(object) {
            let selected = e.value(Key::id(object))?.int("base_flag") & BASE_SELECTED;
            add_base(e, layer.owner, layer, object, BASE_FLAG | selected)?;
        }
    }
    for child in &info.children {
        add_collection_bases(e, layer, child, seen)?;
    }
    Ok(())
}

fn create_layer(e: &mut Edit<'_>, scene: Key, name: &str, master: &CollInfo, exclude_children: bool) -> Result<Key> {
    let owner = scene.owner;
    let view_layer = e.add(owner, "ViewLayer", 1)?;
    e.string(view_layer, "name", name)?;
    e.int(view_layer, "flag", 5)?;
    int_if(e, view_layer, "ViewLayer", "layflag", 32767)?;
    e.int(view_layer, "passflag", 1)?;
    e.floats(view_layer, "pass_alpha_threshold", &[0.5])?;
    e.int(view_layer, "cryptomatte_flag", 8)?;
    e.int(view_layer, "cryptomatte_levels", 6)?;
    crate::dom::nested::freestyle::init_config(e, view_layer)?;
    let root = create_lc_tree_with_excluded_children(e, owner, view_layer, master, exclude_children)?;
    e.ptr(view_layer, "active_collection", root.old())?;
    if exclude_children {
        for &object in &master.objects {
            add_base(e, owner, view_layer, object, BASE_FLAG)?;
        }
    } else {
        add_collection_bases(e, view_layer, master, &mut HashSet::new())?;
    }
    e.push(scene, "view_layers", view_layer)?;
    Ok(view_layer)
}

pub(super) fn init_empty(e: &mut Edit<'_>, scene: Key, master: Key) -> Result<()> {
    let master = CollInfo {
        old: master.old(),
        objects: Vec::new(),
        children: Vec::new(),
    };
    create_layer(e, scene, "ViewLayer", &master, false)?;
    Ok(())
}

pub(in crate::dom) fn unique_name<'a>(used: &HashSet<&str>, name: &'a str) -> Cow<'a, str> {
    if !used.contains(name) {
        return name.into();
    }
    let stem = name
        .rsplit_once('.')
        .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_digit()))
        .map_or(name, |(stem, _)| stem);
    for i in 1..=used.len() + 1 {
        let suffix = format!(".{i:03}");
        let end = stem.floor_char_boundary(MAX_NAME.saturating_sub(suffix.len()).min(stem.len()));
        let candidate = format!("{}{suffix}", &stem[..end]);
        if !used.contains(candidate.as_str()) {
            return candidate.into();
        }
    }
    unreachable!("there are more candidates than existing view layers")
}

impl NativeEngine {
    /// Add a new layer for the scene's collection tree without changing the active layer.
    pub fn new_view_layer(&mut self, scene: Handle, name: &str) -> Result<Handle> {
        self.create_view_layer(scene, name, false)
    }

    pub fn add_active_view_layer(&mut self, kind: &str) -> Result<Handle> {
        let scene = self.active_scene()?;
        let source = self.view_layer()?;
        let active = self.value(source)?;
        let name = active.string("name");
        let stem = name.rsplit_once('_')
            .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_digit()))
            .map_or(name, |(stem, _)| stem);
        let prefix = &stem[..stem.floor_char_boundary(stem.len().min(MAX_NAME - 4))];
        let used: HashSet<_> = self.value(scene)?.list("view_layers").map(|v| v.string("name")).collect();
        let name = (1..).map(|i| format!("{prefix}_{i:03}"))
            .find(|name| !used.contains(name.as_str())).unwrap();
        let selection = if kind == "NEW" { Some(self.selected_objects()?) } else { None };
        self.transaction(|e| {
            let layer = if kind == "COPY" {
                e.copy_view_layer(scene, source, &name)?
            } else {
                e.create_view_layer(scene, &name, kind == "EMPTY")?
            };
            if let Some(selection) = &selection {
                e.select_in_layer(layer, selection, None)?;
            }
            e.set_view_layer(layer)?;
            Ok(layer)
        })
    }

    fn create_view_layer(&mut self, scene: Handle, name: &str, empty: bool) -> Result<Handle> {
        self.writable(scene)?;
        if self.value(scene)?.ty() != "Scene" {
            return Err(ShimError::invalid("expected a Scene"));
        }
        if name.contains('\0') || name.len() > MAX_NAME {
            return Err(ShimError::value("invalid view layer name"));
        }
        let name = if name.is_empty() { "ViewLayer" } else { name };
        let key = self.edit(|e| {
            let v = e.value(scene.key)?;
            let master = v.ptr("master_collection");
            if master == 0 {
                return Err(ShimError::missing("scene has no master collection"));
            }
            let master = collect_coll_info(e, Key::data(scene.owner(), master), &mut Vec::new())?;
            let names = v
                .list("view_layers")
                .map(|layer| layer.string("name"))
                .collect();
            let name = unique_name(&names, name);
            create_layer(e, scene.key, &name, &master, empty)
        })?;
        self.handle(key)
    }

    /// Change the authoring scene and the active window's matching view layer.
    pub fn activate_scene(&mut self, scene: Handle) -> Result<()> {
        if self.kind(scene)? != Kind::Scene { return Err(ShimError::value("expected a Scene")); }
        let record = self.value(scene)?;
        let first = record.list("view_layers").next().ok_or_else(|| ShimError::missing("scene has no view layers"))?;
        let name = first.string("name").to_owned();
        let layer = first.old();
        let old = self.active_scene()?.old();
        let glob = self.document().ids("GLOB").next().ok_or_else(|| ShimError::missing("document has no FileGlobal"))?.old();
        self.edit(|e| {
            let global = Key::id(glob);
            e.ptr(global, "curscene", scene.old())?;
            e.ptr(global, "cur_view_layer", layer)?;
            for wm in e.file.ids("WM") {
                for window in wm.list("windows").filter(|w| w.ptr("scene") == old) {
                    let key = Key::data(wm.old(), window.old());
                    e.ptr(key, "scene", scene.old())?;
                    e.string(key, "view_layer_name", &name)?;
                }
            }
            Ok(())
        })
    }

    /// Select the view layer used by context lookups and render evaluation.
    pub fn set_view_layer(&mut self, layer: Handle) -> Result<()> {
        let scene = self.active_scene()?;
        let sc = self.value(scene)?;
        let view = self.value(layer)?;
        if view.ty() != "ViewLayer"
            || layer.owner() != scene.old()
            || !sc.list("view_layers").any(|v| v.old() == view.old())
        {
            return Err(ShimError::missing("view layer is not in the active scene"));
        }
        if self.view_layer()? == layer {
            return Ok(());
        }
        let name = view.string("name").to_owned();
        let glob = self
            .document()
            .ids("GLOB")
            .next()
            .ok_or_else(|| ShimError::missing("document has no FileGlobal"))?;
        let glob_key = Key::id(glob.old());
        self.edit(|e| {
            e.ptr(glob_key, "cur_view_layer", layer.old())?;
            for wm in e.file.ids("WM") {
                for window in wm.list("windows") {
                    if window.ptr("scene") == scene.old() {
                        e.string(Key::data(wm.old(), window.old()), "view_layer_name", &name)?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Add a Blender AOV, which defaults to a Color pass named AOV.
    pub fn add_view_layer_aov(&mut self, layer: Handle) -> Result<Handle> {
        self.add_view_layer_pass(layer, "aovs", "ViewLayerAOV", "AOV")
    }

    /// Add a named light group to the view layer.
    pub fn add_view_layer_lightgroup(&mut self, layer: Handle, name: &str) -> Result<Handle> {
        self.add_view_layer_pass(layer, "lightgroups", "ViewLayerLightgroup", name)
    }

    fn add_view_layer_pass(
        &mut self,
        layer: Handle,
        list: &str,
        ty: &str,
        name: &str,
    ) -> Result<Handle> {
        self.writable(layer)?;
        let view = self.value(layer)?;
        if view.ty() != "ViewLayer" {
            return Err(ShimError::invalid("expected a ViewLayer"));
        }
        if name.is_empty() || name.contains('\0') || name.len() > MAX_NAME {
            return Err(ShimError::value("invalid render pass name"));
        }
        let names: HashSet<_> = view.list(list).map(|p| p.string("name")).collect();
        let name = if names.contains(name) {
            (1..).map(|i| format!("{name}_{i:03}")).find(|name| !names.contains(name.as_str())).unwrap()
        } else { name.to_owned() };
        let key = self.edit(|e| {
            let item = e.add(layer.owner(), ty, 1)?;
            e.string(item, "name", &name)?;
            if ty == "ViewLayerAOV" {
                e.int(item, "type", 1)?;
            }
            e.push(layer.key, list, item)?;
            e.ptr(
                layer.key,
                if list == "aovs" {
                    "active_aov"
                } else {
                    "active_lightgroup"
                },
                item.old(),
            )?;
            Ok(item)
        })?;
        self.refresh_compositor_render_layers()?;
        self.handle(key)
    }

    pub fn remove_view_layer_pass(
        &mut self,
        layer: Handle,
        list: &str,
        item: Handle,
    ) -> Result<()> {
        self.writable(layer)?;
        let view = self.value(layer)?;
        let ty = match list {
            "aovs" => "ViewLayerAOV",
            "lightgroups" => "ViewLayerLightgroup",
            _ => return Err(ShimError::invalid("expected aovs or lightgroups")),
        };
        if view.ty() != "ViewLayer"
            || self.value(item)?.ty() != ty
            || layer.owner() != item.owner()
            || !view.list(list).any(|v| v.old() == item.old())
        {
            return Err(ShimError::missing("pass is not in this view layer"));
        }
        let active = if list == "aovs" {
            "active_aov"
        } else {
            "active_lightgroup"
        };
        let current = view.ptr(active) == item.old();
        let pass = self.value(item)?;
        let next = pass.ptr("next");
        let replacement = if next != 0 { next } else { pass.ptr("prev") };
        self.edit(|e| {
            if current {
                e.ptr(layer.key, active, replacement)?;
            }
            e.unlink(layer.key, list, item.key)?;
            e.delete(item.key)
        })?;
        self.refresh_compositor_render_layers()
    }

    /// Remove a layer and its owned records. A scene must retain at least one view layer.
    pub fn remove_view_layer(&mut self, scene: Handle, layer: Handle) -> Result<()> {
        self.writable(scene)?;
        let owner = self.value(scene)?;
        let view = self.value(layer)?;
        if owner.ty() != "Scene" || view.ty() != "ViewLayer" {
            return Err(ShimError::invalid("expected a Scene and a ViewLayer"));
        }
        if layer.owner() != scene.old()
            || !owner.list("view_layers").any(|v| v.old() == layer.old())
        {
            return Err(ShimError::missing("view layer is not in this scene"));
        }
        if !owner.list("view_layers").any(|v| v.old() != layer.old()) {
            return Err(ShimError::value("cannot remove the last view layer"));
        }
        // When custom properties are present, use their own recursive cleanup.
        let props = ["id_properties", "properties", "prop"]
            .into_iter()
            .find_map(|field| view.follow(field).filter(|p| p.ty() == "IDProperty"))
            .map(|p| Key::data(layer.owner(), p.old()));
        if let Some(props) = props {
            self.transaction(|engine| {
                for key in engine.idprop_keys(layer)? {
                    engine.idprop_remove(layer, &key)?;
                }
                engine.edit(|e| {
                    e.delete(props)?;
                    remove_layer(e, scene.key, layer.key)
                })
            })
        } else {
            self.edit(|e| remove_layer(e, scene.key, layer.key))
        }?;
        self.refresh_compositor_render_layers()
    }

    pub fn view_layer_active_object(&self, layer: Handle) -> Result<Option<Handle>> {
        let record = self.value(layer)?;
        if record.ty() != "ViewLayer" {
            return Err(ShimError::value("expected a ViewLayer"));
        }
        let Some(base) = record.follow("basact") else {
            return Ok(None);
        };
        let object = self.handle(Key::id(base.ptr("object")))?;
        let data = super::super::view_data(Some(&self.doc.cache), layer.key, record);
        Ok((data.contains_object(object.old()) && self.layer_includes_object(layer, record, object.old()))
            .then_some(object))
    }

    pub fn set_view_layer_active_object(
        &mut self,
        layer: Handle,
        object: Option<Handle>,
    ) -> Result<()> {
        self.materialize_pending_link()?;
        self.writable(layer)?;
        let record = self.value(layer)?;
        if record.ty() != "ViewLayer" {
            return Err(ShimError::value("expected a ViewLayer"));
        }
        let base = if let Some(object) = object {
            if self.kind(object)? != Kind::Object || !self.layer_includes_object(layer, record, object.old()) {
                return Err(ShimError::value("object outside view layer"));
            }
            let data = super::super::view_data(Some(&self.doc.cache), layer.key, record);
            *data.bases_for(object.old()).first()
                .ok_or_else(|| ShimError::value("object outside view layer"))?
        } else {
            0
        };
        if record.ptr("basact") == base {
            return Ok(());
        }
        self.edit_view_state(|e| e.ptr(layer.key, "basact", base))
    }

    /// A base can still be serialized for an object excluded by this layer.
    /// Test the one object's collection memberships rather than building the
    /// layer's complete included and excluded object lists.
    fn layer_includes_object(&self, layer: Handle, record: ba_blend::Value<'_>, object: u64) -> bool {
        let mut excluded = false;
        let mut seen = HashSet::new();
        let mut stack: Vec<_> = record.list("layer_collections").map(|value| (value, false)).collect();
        while let Some((lc, inherited)) = stack.pop() {
            let hidden = inherited || lc.int("flag") & (1 << 4) != 0;
            if !seen.insert((lc.old(), hidden)) {
                continue;
            }
            if let Some(collection) = lc.follow("collection") {
                let key = if lc.has_local_block(collection.old()) {
                    Key::data(layer.owner(), collection.old())
                } else {
                    Key::id(collection.old())
                };
                let data = self.doc.collection_data(key, collection);
                if !data.object_links(object).is_empty() {
                    if !hidden {
                        return true;
                    }
                    excluded = true;
                }
            }
            stack.extend(lc.list("layer_collections").map(|child| (child, hidden)));
        }
        !excluded
    }
}

fn remove_layer(e: &mut Edit<'_>, scene: Key, layer: Key) -> Result<()> {
    let view = e.value(layer)?;
    let removed_name = view.string("name");
    let owner = e.value(scene)?;
    let removed_index = owner
        .list("view_layers")
        .position(|v| v.old() == layer.old())
        .ok_or_else(|| ShimError::missing("view layer is not in this scene"))?
        as i64;
    let compositor = owner.ptr("compositing_node_group");
    let trees = e
        .file
        .ids("NT")
        .filter(|t| t.ptr("id.lib") == 0)
        .map(|t| (t.old(), t, t.old() == compositor))
        .chain(
            e.file
                .ids("SC")
                .filter(|s| s.ptr("id.lib") == 0)
                .filter_map(|s| {
                    s.follow("nodetree")
                        .map(|t| (s.old(), t, s.old() == scene.old()))
                }),
        );
    for (id, tree, own) in trees {
        for node in tree
            .list("nodes")
            .filter(|n| n.string("idname") == "CompositorNodeRLayers")
        {
            let target = node.ptr("id");
            if target == scene.old() || (target == 0 && own) {
                let index = node.int("custom1");
                if index >= removed_index {
                    let index = if index == removed_index { 0 } else { index - 1 };
                    e.int(Key::data(id, node.old()), "custom1", index)?;
                }
            }
        }
    }
    let remaining = owner
        .list("view_layers")
        .find(|v| v.old() != layer.old())
        .ok_or_else(|| ShimError::value("cannot remove the last view layer"))?;
    let name = remaining.string("name");
    if let Some(glob) = e.file.ids("GLOB").next()
        && glob.ptr("cur_view_layer") == layer.old()
        && (glob.ptr("curscene") == scene.old() || glob.ptr("curscene") == 0)
    {
        e.ptr(Key::id(glob.old()), "cur_view_layer", remaining.old())?;
    }
    for wm in e.file.ids("WM") {
        for window in wm.list("windows") {
            if window.ptr("scene") == scene.old()
                && window.string("view_layer_name") == removed_name
            {
                e.string(Key::data(wm.old(), window.old()), "view_layer_name", name)?;
            }
        }
    }
    let scene_base = e.value(scene)?.ptr("basact");
    for base in view.list("object_bases") {
        if base.old() == scene_base {
            e.ptr(scene, "basact", 0)?;
        }
        e.delete(Key::data(layer.owner, base.old()))?;
    }
    for root in lc_tree_from_list(e, layer, "layer_collections", &mut HashSet::new())? {
        delete_lc_node(e, &root)?;
    }
    for list in [
        "aovs",
        "lightgroups",
        "freestyle_config.linesets",
        "freestyle_config.modules",
    ] {
        for item in view.list(list) {
            e.delete(Key::data(layer.owner, item.old()))?;
        }
    }
    if let Some(root) = view
        .follow("system_properties")
        .filter(|v| v.ty() == "IDProperty")
    {
        crate::dom::custom::delete_property_tree(e, Key::data(layer.owner, root.old()))?;
    }
    e.unlink(scene, "view_layers", layer)?;
    e.delete(layer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::Kind;

    #[test]
    fn parity_render_excluded_collection_and_aov_roundtrip() -> Result<()> {
        let mut e = NativeEngine::new()?;
        let scene = e.active_scene()?;
        let primary = e.view_layer()?;
        let floor = e.create(Kind::Object, "Parity Floor")?;
        let coll = e.create(Kind::Collection, "Floor Only")?;
        e.link_child(scene, coll)?;
        e.link_object(coll, floor)?;
        let other = e.new_view_layer(scene, "Secondary")?;
        let root = e.value(other)?.list("layer_collections").next().unwrap();
        let child = root
            .list("layer_collections")
            .find(|r| r.ptr("collection") == coll.old())
            .unwrap();
        let child = e
            .handle(Key::data(scene.old(), child.old()))
            .expect("resolve layer's owned collection");
        e.set_bool(child, "exclude", true)
            .expect("exclude layer collection");
        e.set_bool(other, "use_pass_z", true)?;
        e.set_bool(other, "use_pass_object_index", true)?;
        e.set_bool(other, "use_pass_emit", true)?;
        e.set_bool(other, "cycles.use_pass_shadow_catcher", true)
            .expect("write layer system properties");
        let aov = e.add_view_layer_aov(other).expect("add AOV");
        e.set_str(aov, "name", "Scalar")?;
        e.set_str(aov, "type", "VALUE")?;
        assert!(e.collection_items(primary, "objects")?.contains(&floor));
        assert!(!e.collection_items(other, "objects")?.contains(&floor));
        e.set_view_layer(other)
            .expect("activate the authored view layer");
        let mut saved = NativeEngine::from_bytes(e.exact_save()).expect("open the saved document");
        let layer = saved
            .view_layer()
            .expect("resolve the saved active view layer");
        assert_eq!(saved.get_json(layer, "name")?, "Secondary");
        assert_eq!(
            saved.get_json(layer, "cycles.use_pass_shadow_catcher")?,
            true
        );
        assert_eq!(
            saved.value(layer)?.int("passflag"),
            1 | (1 << 1) | (1 << 11) | (1 << 16)
        );
        let aov = saved.collection_items(layer, "aovs")?[0];
        assert_eq!(saved.get_json(aov, "name")?, "Scalar");
        assert_eq!(saved.get_json(aov, "type")?, "VALUE");
        saved
            .remove_view_layer_pass(layer, "aovs", aov)
            .expect("remove the reopened AOV");
        assert!(saved.collection_items(layer, "aovs")?.is_empty());
        Ok(())
    }

    #[test]
    fn active_object_respects_alternate_collection_memberships() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let scene = engine.active_scene()?;
        let layer = engine.view_layer()?;
        let collection = engine.create(Kind::Collection, "Excluded")?;
        let object = engine.create(Kind::Object, "Member")?;
        engine.link_child(scene, collection)?;
        engine.link_object(collection, object)?;
        engine.set_view_layer_active_object(layer, Some(object))?;
        let root = engine.ptr(layer, "layer_collection")?.unwrap();
        let child = engine.collection_items(root, "children")?[0];
        engine.set_bool(child, "exclude", true)?;
        assert_eq!(engine.view_layer_active_object(layer)?, None);
        assert!(!engine.collection_items(layer, "objects")?.contains(&object));
        assert!(engine.set_view_layer_active_object(layer, Some(object)).is_err());
        engine.link_object(scene, object)?;
        engine.set_view_layer_active_object(layer, Some(object))?;
        assert_eq!(engine.view_layer_active_object(layer)?, Some(object));
        assert!(engine.collection_items(layer, "objects")?.contains(&object));
        Ok(())
    }

    #[test]
    fn selection_preserves_flushed_edit_and_checkpoint() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let scene = engine.active_scene()?;
        let layer = engine.view_layer()?;
        let first = engine.create(Kind::Object, "First")?;
        let second = engine.create(Kind::Object, "Second")?;
        engine.link_object(scene, first)?;
        engine.link_object(scene, second)?;
        engine.flush_deferred()?;
        engine.set_object_selected(first, true)?;
        let checkpoint = engine.checkpoint();

        engine.set_vec(second, "location", &[7.0, 0.0, 0.0])?;
        let snapshot = engine.doc.flush_document()?.graph.clone();
        engine.set_view_layer_active_object(layer, Some(second))?;
        engine.set_object_selected(second, true)?;
        assert_eq!(engine.selected_objects()?, vec![first, second]);
        assert_eq!(engine.active_object(), Some(second));
        assert!(std::sync::Arc::ptr_eq(&snapshot, &engine.doc.flush_document()?.graph));
        engine.flush_deferred()?;
        assert!(engine.object_selected(second)?);
        assert_eq!(engine.active_object(), Some(second));

        engine.restore(&checkpoint)?;
        assert_eq!(engine.selected_objects()?, vec![first]);
        assert!(!engine.object_selected(second)?);
        assert!(engine.object_selected(first)?);
        assert_ne!(engine.active_object(), Some(second));

        let third = engine.create(Kind::Object, "Third")?;
        engine.link_object(scene, third)?;
        engine.set_object_selected(third, true)?;
        engine.set_object_selected(second, true)?;
        assert_eq!(engine.selected_objects()?, vec![first, second, third]);
        engine.remove_object_unlinking(second)?;
        assert_eq!(engine.selected_objects()?, vec![first, third]);
        Ok(())
    }

    #[test]
    fn base_visibility_preserves_evaluation_and_is_local_to_the_view_layer() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let scene = engine.active_scene()?;
        let layer = engine.view_layer()?;
        let second_layer = engine.new_view_layer(scene, "Second")?;
        let object = engine.create(Kind::Object, "Member")?;
        engine.link_object(scene, object)?;
        engine.set_object_selected(object, true)?;
        assert!(engine.selected_objects()?.contains(&object));
        engine.flush_deferred()?;
        engine.set_vec(object, "location", &[7.0, 0.0, 0.0])?;
        let graph = engine.doc.flush_document()?.graph.clone();
        let checkpoint = engine.checkpoint();

        assert!(engine.object_hide_view(layer, None, false, false)?);
        assert!(engine.object_base_hidden(object, layer, None)?);
        assert!(!engine.object_base_visible(object, layer, None)?);
        assert!(engine.object_base_visible(object, second_layer, None)?);
        assert!(!engine.selected_objects()?.contains(&object));
        engine.validate_command_edits(&checkpoint)?;
        assert!(std::sync::Arc::ptr_eq(&graph, &engine.doc.flush_document()?.graph));

        assert!(engine.object_hide_view(layer, None, true, true)?);
        assert!(engine.object_base_visible(object, layer, None)?);
        assert!(engine.selected_objects()?.contains(&object));
        assert!(std::sync::Arc::ptr_eq(&graph, &engine.doc.flush_document()?.graph));
        engine.restore(&checkpoint)?;
        assert!(engine.object_base_visible(object, layer, None)?);
        Ok(())
    }

    #[test]
    fn local_delete_keeps_parent_evaluation_from_another_scene() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let scene = engine.active_scene()?;
        let other = engine.create(Kind::Scene, "Other")?;
        let parent = engine.create(Kind::Object, "Parent")?;
        let child = engine.create(Kind::Object, "Child")?;
        engine.link_object(scene, parent)?;
        engine.link_object(scene, child)?;
        engine.link_object(other, parent)?;
        engine.set_vec(parent, "location", &[2.0, 0.0, 0.0])?;
        engine.set_ptr(child, "parent", Some(parent))?;
        engine.set_vec(child, "location", &[3.0, 0.0, 0.0])?;

        engine.delete_objects_in_scene(&[parent], Some(scene), &mut Vec::new())?;
        assert!(!engine.collection_items(engine.view_layer()?, "objects")?.contains(&parent));
        assert_eq!(engine.ptr(child, "parent")?, Some(parent));
        assert_eq!(engine.object_world_origin(child)?, [5.0, 0.0, 0.0]);
        assert_eq!(engine.object_world_origin(parent)?, [2.0, 0.0, 0.0]);
        Ok(())
    }

    #[test]
    fn view_layers_build_distinct_owned_trees_and_bases() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let scene = engine.create(Kind::Scene, "View Layer Test")?;
        let default_layer = engine.collection_items(scene, "view_layers")?[0];
        let child = engine.create(Kind::Collection, "Collection")?;
        let object = engine.create(Kind::Object, "Member")?;
        engine.link_child(scene, child)?;
        engine.link_object(scene, object)?;
        engine.link_object(child, object)?;

        let layer = engine.new_view_layer(scene, "ViewLayer")?;
        let next = engine.new_view_layer(scene, "ViewLayer.001")?;
        let view = engine.value(layer)?;
        assert_eq!(view.string("name"), "ViewLayer.001");
        assert_eq!(engine.value(next)?.string("name"), "ViewLayer.002");
        let bases: Vec<_> = view.list("object_bases").collect();
        let base = bases[0];
        assert_eq!(base.ptr("object"), object.old());
        assert_eq!(base.int("flag") & 1, 0);
        assert_eq!(bases.len(), 1, "multiple memberships make only one base");
        let root = view
            .list("layer_collections")
            .next()
            .expect("scene collection root");
        assert_eq!(view.ptr("active_collection"), root.old());
        let child_node = root
            .list("layer_collections")
            .next()
            .expect("nested collection");
        assert_eq!(child_node.ptr("collection"), child.old());
        let keys = [base.old(), root.old(), child_node.old()];

        engine.set_object_selected_in_layer(object, layer, true)?;
        assert!(engine.object_selected_in_layer(object, layer)?);
        assert!(!engine.object_selected_in_layer(object, default_layer)?);
        assert!(!engine.object_selected_in_layer(object, next)?);
        engine.remove_view_layer(scene, layer)?;
        assert!(engine.value(layer).is_err());
        for old in keys {
            assert!(engine.handle(Key::data(scene.old(), old)).is_err());
        }
        assert_eq!(
            engine.collection_items(scene, "view_layers")?,
            vec![default_layer, next]
        );
        engine.remove_view_layer(scene, next)?;
        assert!(engine.remove_view_layer(scene, default_layer).is_err());
        Ok(())
    }
}

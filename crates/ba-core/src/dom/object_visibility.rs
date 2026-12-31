use super::{Handle, Key, NativeEngine, Result, ShimError, ViewData};
use ba_blend::{Value, scene::object_restrict_bits};
use std::collections::{HashMap, HashSet};

const SELECTED: i64 = 1;
const HIDDEN: i64 = 1 << 8;
const EXCLUDED: i64 = 1 << 4;
const LAYER_HIDDEN: i64 = 1 << 7;
const DEFAULT_VISIBLE: u8 = 1;
const SELECTABLE: u8 = 2;
const ENABLED: u8 = 4;
const DEFAULT_SELECTABLE: u8 = 8;

fn base_rows<'a>(view: Value<'a>, cached: Option<&'a ViewData>) -> impl Iterator<Item = Value<'a>> {
    cached.into_iter()
        .flat_map(|data| data.order.iter().copied().filter(|&old| old != 0))
        .filter_map(move |old| view.get(old))
        .chain(cached.is_none().then(|| view.list("object_bases")).into_iter().flatten())
}

#[derive(Clone, Copy)]
struct BaseWord<'a> {
    field: &'a str,
    layout: Option<(u16, usize, usize, u32)>,
}

impl<'a> BaseWord<'a> {
    fn new(view: Value<'_>, field: &'a str) -> Self {
        let dna = view.file().dna();
        let layout = dna.find("Base").and_then(|sdna| {
            let member = dna.field(sdna, field)?;
            let ty = dna.type_name(member.ty);
            if member.pointer || member.count != 1 || !matches!(member.size, 1 | 2 | 4 | 8) {
                return None;
            }
            let signed = !ty.starts_with('u') && !matches!(ty, "bool" | "char");
            let shift = if signed { (64 - 8 * member.size) as u32 } else { 0 };
            Some((sdna as u16, member.offset, member.size, shift))
        });
        Self { field, layout }
    }

    fn get(self, base: Value<'_>) -> i64 {
        match self.layout {
            Some((sdna, offset, size, shift)) if base.sdna() == sdna =>
                ((base.uint_at(offset, size) << shift) as i64) >> shift,
            _ => base.int(self.field),
        }
    }
}

struct Layer<'a> {
    record: Value<'a>,
    parent: Option<usize>,
    restriction: i64,
    flag: i64,
    local: i64,
}

// Blender assigns the collection indices to each sibling list before recursing.
fn layers<'a>(view: Value<'a>) -> Vec<Layer<'a>> {
    fn append<'a>(out: &mut Vec<Layer<'a>>, nodes: impl Iterator<Item = Value<'a>>, parent: Option<usize>) {
        let inherited = parent.map_or(0, |i| out[i].restriction);
        let start = out.len();
        out.extend(nodes.map(|record| Layer {
            record,
            parent,
            restriction: inherited | record.follow("collection").map_or(0, |c| c.int("flag")),
            flag: record.int("flag"),
            local: record.int("local_collections_bits"),
        }));
        for i in start..out.len() {
            let children = out[i].record.list("layer_collections");
            append(out, children, Some(i));
        }
    }
    let mut out = Vec::new();
    append(&mut out, view.list("layer_collections"), None);
    out
}

fn object_restrictions(nodes: &[Layer<'_>]) -> HashMap<u64, u8> {
    let mut inherited = Vec::with_capacity(nodes.len());
    let mut restrictions = HashMap::new();
    for node in nodes {
        let flags = node.flag | node.parent.map_or(0, |i| inherited[i]);
        inherited.push(flags);
        if flags & EXCLUDED != 0 || node.restriction & 1 != 0 {
            continue;
        }
        let mut bits = ENABLED;
        if flags & LAYER_HIDDEN == 0 {
            bits |= DEFAULT_VISIBLE;
        }
        if node.restriction & 2 == 0 {
            bits |= SELECTABLE;
            if flags & LAYER_HIDDEN == 0 { bits |= DEFAULT_SELECTABLE; }
        }
        if let Some(collection) = node.record.follow("collection") {
            let mut ob_offset = None;
            for link in collection.list("gobject") {
                let object = match *ob_offset.get_or_insert_with(|| link.path_offset("ob").map(|(offset, _)| offset)) {
                    Some(offset) => link.ptr_at(offset),
                    None => link.ptr("ob"),
                };
                *restrictions.entry(object).or_insert(0) |= bits;
            }
        }
    }
    restrictions
}

fn local_objects(nodes: &[Layer<'_>], mask: i64) -> HashSet<u64> {
    let mut inherited = Vec::with_capacity(nodes.len());
    let mut objects = HashSet::new();
    for node in nodes {
        let visible = node.local & mask != 0 && node.flag & EXCLUDED == 0
            && node.parent.is_none_or(|i| inherited[i]);
        inherited.push(visible);
        if visible && let Some(collection) = node.record.follow("collection") {
            let mut ob_offset = None;
            for link in collection.list("gobject") {
                objects.insert(match *ob_offset.get_or_insert_with(|| link.path_offset("ob").map(|(offset, _)| offset)) {
                    Some(offset) => link.ptr_at(offset),
                    None => link.ptr("ob"),
                });
            }
        }
    }
    objects
}

impl NativeEngine {
    fn cached_view_order(&self, layer: Handle) -> Option<std::sync::Arc<ViewData>> {
        self.doc.cache.inner.lock().unwrap_or_else(|e| e.into_inner()).views.get(&layer.key).cloned()
    }

    pub fn object_base_hidden(&mut self, object: Handle, layer: Handle, set: Option<bool>) -> Result<bool> {
        if set.is_some() { self.materialize_pending_link()?; }
        let view = self.value(layer)?;
        if view.ty() != "ViewLayer" { return Err(ShimError::value("expected a ViewLayer")); }
        let rows = super::view_data(Some(&self.doc.cache), layer.key, view);
        let Some(base) = rows.bases_for(object.old()).first()
            .and_then(|&old| view.local_get(old))
        else {
            if set == Some(true) {
                return Err(ShimError::value(format!("Object {} is not in View Layer {}", self.value(object)?.id_name(), view.string("name"))));
            }
            return Ok(false);
        };
        let flag = base.int("flag");
        let hidden = flag & HIDDEN != 0;
        let Some(next) = set else { return Ok(hidden); };
        if hidden != next {
            self.writable(layer)?;
            let next_flag = if next { flag | HIDDEN } else { flag & !HIDDEN };
            self.apply_view_flags(layer, &[(base.old(), next_flag)], &[], None)?;
        }
        Ok(next)
    }

    pub fn object_base_visible(&self, object: Handle, layer: Handle, space: Option<Handle>) -> Result<bool> {
        let view = self.value(layer)?;
        if view.ty() != "ViewLayer" { return Err(ShimError::value("expected a ViewLayer")); }
        let Some(base) = view.list("object_bases").find(|base| base.ptr("object") == object.old()) else {
            return Ok(false);
        };
        let flags = base.int("flag");
        let object = self.value(object)?;
        if flags & (2 | HIDDEN) != 2 || object_restrict_bits(object) & 1 != 0 {
            return Ok(false);
        }
        let space = space.map(|space| self.value(space)).transpose()?;
        if let Some(space) = space {
            if space.ty() != "View3D" { return Err(ShimError::value("expected a SpaceView3D")); }
            if space.ptr("localvd") != 0 && space.int("local_view_uid") & base.int("local_view_bits") == 0 {
                return Ok(false);
            }
            let type_bit = 1_i64.checked_shl(object.int("type") as u32).unwrap_or(0);
            if space.int("object_type_exclude_viewport") & type_bit != 0 { return Ok(false); }
            if space.int("flag") & 1 != 0 {
                return Ok(space.int("local_collections_uid") & base.int("local_collections_bits") != 0);
            }
        }
        Ok(flags & (1 << 4) != 0)
    }

    pub fn selectable_view_objects(&self, layer: Handle) -> Result<Vec<Handle>> {
        let view = self.value(layer)?;
        let restrictions = object_restrictions(&layers(view));
        let mut result = Vec::new();
        for base in view.list("object_bases") {
            let flag = base.int("flag");
            if flag & HIDDEN != 0 { continue; }
            let Some(object) = base.follow("object") else { continue; };
            let bits = restrictions.get(&object.old()).copied().unwrap_or(0);
            if bits & DEFAULT_SELECTABLE != 0 && object_restrict_bits(object) & 3 == 0 {
                result.push(self.handle(Key::id(object.old()))?);
            }
        }
        Ok(result)
    }

    pub fn select_objects_by_type(&mut self, layer: Handle, code: i64, extend: bool) -> Result<()> {
        self.materialize_pending_link()?;
        self.writable(layer)?;
        let view = self.value(layer)?;
        let cached = self.cached_view_order(layer);
        let flag = BaseWord::new(view, "flag");
        let restrictions = object_restrictions(&layers(view));
        let mut changes = Vec::new();
        for base in base_rows(view, cached.as_deref()) {
            let flag = flag.get(base);
            if flag & HIDDEN != 0 { continue; }
            let Some(object) = base.follow("object") else { continue; };
            let state = object_restrict_bits(object);
            let bits = restrictions.get(&object.old()).copied().unwrap_or(0);
            let selected = flag & SELECTED != 0;
            let next = (selected && (extend || bits & DEFAULT_VISIBLE == 0 || state & 1 != 0))
                || (bits & DEFAULT_SELECTABLE != 0 && state & 3 == 0 && object.int("type") == code);
            if next != selected { changes.push((base.old(), next)); }
        }
        drop(cached);
        self.apply_view_selection(layer, &changes, None)
    }

    /// Select-all acts on viewport-visible bases and does not touch the active base.
    pub fn object_select_all_view(&mut self, layer: Handle, space: Option<Handle>, action: &str) -> Result<Option<bool>> {
        self.materialize_pending_link()?;
        self.writable(layer)?;
        let record = self.value(layer)?;
        let space = space.map(|handle| self.value(handle)).transpose()?;
        let local_view = space.filter(|s| s.ptr("localvd") != 0).map(|s| s.int("local_view_uid"));
        let local_collections = space.filter(|s| s.int("flag") & 1 != 0).map(|s| s.int("local_collections_uid"));
        let excluded = space.map_or(0, |s| s.int("object_type_exclude_viewport") | s.int("object_type_exclude_select"));
        let cached = self.cached_view_order(layer);
        let flag = BaseWord::new(record, "flag");
        let view_bits = BaseWord::new(record, "local_view_bits");
        let collection_bits = BaseWord::new(record, "local_collections_bits");
        let visible = |base: Value<'_>, flags: i64| {
            if flags & (2 | HIDDEN) != 2
                || local_view.is_some_and(|uid| uid & view_bits.get(base) == 0)
                || !local_collections.map_or(flags & (1 << 4) != 0, |uid| uid & collection_bits.get(base) != 0)
            {
                return false;
            }
            let Some(object) = base.follow("object") else { return false; };
            object_restrict_bits(object) & 1 == 0
                && (excluded == 0 || excluded & 1_i64.checked_shl(object.int("type") as u32).unwrap_or(0) == 0)
        };
        let mut action = action;
        let mut any = false;
        let mut requested = false;
        let mut changes = Vec::new();
        for base in base_rows(record, cached.as_deref()) {
            let flags = flag.get(base);
            let selected = flags & SELECTED != 0;
            if any && (selected && action == "SELECT" || !selected && action == "DESELECT") {
                continue;
            }
            if !visible(base, flags) { continue; }
            any = true;
            if action == "TOGGLE" && selected {
                // A visible selection makes toggle a deselect. Before finding
                // it every visited Base was unselected.
                changes.clear();
                action = "DESELECT";
            }
            let next = match action { "SELECT" | "TOGGLE" => true, "DESELECT" => false, _ => !selected };
            if selected != next {
                requested = true;
                if !next || flags & 4 != 0 { changes.push((base.old(), next)); }
            }
        }
        drop(cached);
        self.apply_view_selection(layer, &changes, None)?;
        Ok(any.then_some(requested))
    }

    /// `Object.local_view_get` / `local_view_set`: the object's bit for a viewport in local view.
    pub fn object_local_view(&mut self, object: Handle, space: Handle, set: Option<bool>) -> Result<bool> {
        let view = self.value(space)?;
        if view.ty() != "View3D" || view.ptr("localvd") == 0 {
            return Err(ShimError::value("Viewport not in local view"));
        }
        let uid = view.int("local_view_uid") & 0xffff;
        let layer = self.view_layer()?;
        let Some(base) = self.value(layer)?.list("object_bases").find(|base| base.ptr("object") == object.old()) else {
            return Err(ShimError::value(format!("Object {} not in view layer", self.value(object)?.id_name())));
        };
        let (base, bits) = (base.old(), base.int("local_view_bits") & 0xffff);
        let Some(state) = set else { return Ok(bits & uid != 0) };
        let next = if state { bits | uid } else { bits & !uid };
        if next != bits {
            let key = Key::data(layer.owner(), base);
            self.edit(|e| e.int(key, "local_view_bits", i64::from(next as u16 as i16)))?;
        }
        Ok(state)
    }

    pub fn object_hide_view(&mut self, layer: Handle, space: Option<Handle>, reveal: bool, option: bool) -> Result<bool> {
        self.materialize_pending_link()?;
        self.writable(layer)?;
        let view = self.value(layer)?;
        let space = space.map(|h| self.value(h)).transpose()?;
        let local_view = space.filter(|s| s.ptr("localvd") != 0).map(|s| s.int("local_view_uid"));
        let local_collections = space.filter(|s| s.int("flag") & 1 != 0).map(|s| s.int("local_collections_uid"));
        let type_exclude = space.map_or(0, |s| s.int("object_type_exclude_viewport"));
        let cached = self.cached_view_order(layer);
        let flag = BaseWord::new(view, "flag");
        let view_bits = BaseWord::new(view, "local_view_bits");
        let collection_bits = BaseWord::new(view, "local_collections_bits");
        let restrictions = if !reveal { object_restrictions(&layers(view)) } else { HashMap::new() };
        let mut changes = Vec::new();
        let mut selections = Vec::new();
        for base in base_rows(view, cached.as_deref()) {
            if local_view.is_some_and(|uid| uid & view_bits.get(base) == 0) {
                continue;
            }
            let flag = flag.get(base);
            if reveal {
                if flag & HIDDEN != 0 {
                    let next = (flag & !HIDDEN) | if option { SELECTED } else { 0 };
                    let selected = flag & SELECTED != 0;
                    if selected != (next & SELECTED != 0) {
                        selections.push((base.old(), next & SELECTED != 0));
                    }
                    changes.push((base.old(), next));
                }
            } else if flag & HIDDEN == 0 && (flag & SELECTED != 0) != option
                && let Some(object) = base.follow("object")
            {
                let bits = restrictions.get(&object.old()).copied().unwrap_or(0);
                let type_visible = || {
                    type_exclude == 0 || u32::try_from(object.int("type")).ok()
                        .and_then(|ty| 1_i64.checked_shl(ty)).is_none_or(|bit| type_exclude & bit == 0)
                };
                if object_restrict_bits(object) & 1 == 0 && type_visible()
                    && local_collections.map_or(bits & DEFAULT_VISIBLE != 0, |uid| {
                        bits & ENABLED != 0 && uid & collection_bits.get(base) != 0
                    })
                {
                    if flag & SELECTED != 0 {
                        selections.push((base.old(), false));
                    }
                    changes.push((base.old(), (flag & !SELECTED) | HIDDEN));
                }
            }
        }
        if changes.is_empty() {
            return Ok(false);
        }
        drop(cached);
        // Base hide is per-view-layer state. Preserve the evaluated scene and
        // update the authored, sampled and cached view-layer records together.
        self.apply_view_flags(layer, &changes, &selections, None)?;
        Ok(true)
    }

    pub fn object_select_collection_members(&mut self, layer: Handle, space: Option<Handle>, objects: &[Handle], visible: Option<&HashSet<Handle>>) -> Result<()> {
        self.materialize_pending_link()?;
        self.writable(layer)?;
        let view = self.value(layer)?;
        let space = space.map(|h| self.value(h)).transpose()?;
        let local_view = space.filter(|s| s.ptr("localvd") != 0).map(|s| s.int("local_view_uid"));
        let local_collections = space.filter(|s| s.int("flag") & 1 != 0).map(|s| s.int("local_collections_uid"));
        let type_exclude = space.map_or(0, |s| s.int("object_type_exclude_viewport"));
        let members: HashSet<_> = objects.iter().filter(|&&h| visible.is_none_or(|v| v.contains(&h))).map(|h| h.old()).collect();
        let restrictions = object_restrictions(&layers(view));
        let mut edits = Vec::new();
        for base in view.list("object_bases") {
            let flags = base.int("flag");
            if flags & (SELECTED | HIDDEN) != 0 || !members.contains(&base.ptr("object"))
                || local_view.is_some_and(|uid| uid & base.int("local_view_bits") == 0)
            {
                continue;
            }
            let Some(object) = base.follow("object") else { continue; };
            let bits = restrictions.get(&object.old()).copied().unwrap_or(0);
            let ty_bit = u32::try_from(object.int("type")).ok().and_then(|ty| 1_i64.checked_shl(ty)).unwrap_or(0);
            if bits & SELECTABLE != 0 && object_restrict_bits(object) & 3 == 0 && ty_bit & type_exclude == 0
                && local_collections.map_or(bits & DEFAULT_VISIBLE != 0, |uid| {
                    bits & ENABLED != 0 && uid & base.int("local_collections_bits") != 0
                })
            {
                edits.push((base.old(), true));
            }
        }
        self.apply_view_selection(layer, &edits, None)
    }

    pub fn object_isolate_collection(&mut self, layer: Handle, space: Option<Handle>, index: usize, extend: bool, toggle: bool) -> Result<bool> {
        self.materialize_pending_link()?;
        self.writable(layer)?;
        let view = self.value(layer)?;
        let mut nodes = layers(view);
        let Some(target) = nodes.get(index) else { return Ok(false); };
        let local = space.map(|h| self.value(h)).transpose()?
            .filter(|s| s.int("flag") & 1 != 0).map(|s| s.int("local_collections_uid"));
        if local.is_some() && target.restriction & 1 != 0 {
            return Ok(false);
        }
        let mut ancestor = target.parent;
        let mut globally_visible = target.flag & (LAYER_HIDDEN | EXCLUDED) == 0 && target.restriction & 1 == 0;
        let mut parents = Vec::new();
        while let Some(i) = ancestor {
            globally_visible &= nodes[i].flag & (LAYER_HIDDEN | EXCLUDED) == 0;
            parents.push(i);
            ancestor = nodes[i].parent;
        }
        let hide = extend && local.map_or(globally_visible, |mask| target.local & mask != 0);
        let activate = local.is_none() && !hide && target.flag & EXCLUDED == 0;
        let set = |node: &mut Layer<'_>, hidden: bool| {
            if let Some(mask) = local {
                if hidden { node.local &= !mask; } else { node.local |= mask; }
            } else if hidden {
                node.flag |= LAYER_HIDDEN;
            } else {
                node.flag &= !LAYER_HIDDEN;
            }
        };
        if let Some(mask) = local.filter(|_| toggle) {
            nodes[index].local ^= mask;
        } else {
            if !extend {
                for node in nodes.iter_mut().filter(|n| n.parent.is_some()) {
                    set(node, true);
                }
            }
            if hide {
                set(&mut nodes[index], true);
            } else {
                for i in parents.into_iter().filter(|&i| i != 0) {
                    set(&mut nodes[i], false);
                }
                let mut in_target = Vec::with_capacity(nodes.len());
                for (i, node) in nodes.iter_mut().enumerate() {
                    let show = i == index || node.parent.is_some_and(|p| in_target[p]);
                    in_target.push(show);
                    if show { set(node, false); }
                }
            }
        }
        let field = if local.is_some() { "local_collections_bits" } else { "flag" };
        let changes = nodes.iter().filter_map(|node| {
            let next = if local.is_some() { node.local } else { node.flag };
            (node.record.int(field) != next).then_some((node.record.old(), next))
        }).collect::<Vec<_>>();
        let active = activate.then_some(nodes[index].record.old()).filter(|&old| view.ptr("active_collection") != old);
        let mut bases = Vec::new();
        if let Some(mask) = local {
            let objects = local_objects(&nodes, mask);
            for base in view.list("object_bases") {
                let old = base.int("local_collections_bits");
                let next = if objects.contains(&base.ptr("object")) { old | mask } else { old & !mask };
                if old != next { bases.push((base.old(), next)); }
            }
        }
        self.edit(|e| {
            for &(old, next) in &changes {
                e.int(Key::data(layer.owner(), old), field, next)?;
            }
            for &(old, next) in &bases {
                e.int(Key::data(layer.owner(), old), "local_collections_bits", next)?;
            }
            if let Some(old) = active { e.ptr(layer.key, "active_collection", old)?; }
            Ok(())
        })?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{Kind, ResetSpec};

    #[test]
    fn bulk_flags_preserve_hidden_base_and_active_object_through_reload() -> Result<()> {
        let original = ResetSpec { factory: true, ..Default::default() }.encode()?;
        let mut engine = NativeEngine::from_bytes(&original)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let camera = engine.find(Kind::Object, "Camera")?;
        let light = engine.find(Kind::Object, "Light")?;
        let layer = engine.view_layer()?;
        engine.select(&[cube], Some(cube))?;
        assert_eq!(engine.selected_objects()?, vec![cube]);
        engine.object_base_hidden(camera, layer, Some(true))?;

        assert_eq!(engine.object_select_all_view(layer, None, "TOGGLE")?, Some(true));
        assert!(engine.selected_objects()?.is_empty());
        assert_eq!(engine.object_select_all_view(layer, None, "SELECT")?, Some(true));
        assert!(engine.object_selected(cube)?);
        assert!(engine.object_selected(light)?);
        assert!(!engine.object_selected(camera)?);
        assert_eq!(engine.object_select_all_view(layer, None, "INVERT")?, Some(true));
        assert!(engine.selected_objects()?.is_empty());

        engine.select_objects_by_type(layer, 1, false)?;
        assert_eq!(engine.selected_objects()?, vec![cube]);
        assert!(engine.object_hide_view(layer, None, false, false)?);
        assert!(engine.object_base_hidden(cube, layer, None)?);
        assert!(engine.object_base_hidden(camera, layer, None)?);
        assert!(engine.selected_objects()?.is_empty());
        assert_eq!(engine.active_object(), Some(cube));
        engine.check_incremental_evaluation_for_test()?;

        let checkpoint = engine.checkpoint();
        assert!(engine.object_hide_view(layer, None, true, true)?);
        assert!(engine.object_selected(cube)?);
        assert!(engine.object_selected(camera)?);
        assert!(!engine.object_selected(light)?);
        engine.restore(&checkpoint)?;
        assert_eq!(engine.exact_save(), checkpoint.exact_save());
        engine.check_incremental_evaluation_for_test()?;

        let mut reloaded = NativeEngine::from_bytes(engine.exact_save())?;
        let layer = reloaded.view_layer()?;
        let cube = reloaded.find(Kind::Object, "Cube")?;
        let camera = reloaded.find(Kind::Object, "Camera")?;
        assert!(reloaded.object_base_hidden(cube, layer, None)?);
        assert!(reloaded.object_base_hidden(camera, layer, None)?);
        assert!(reloaded.selected_objects()?.is_empty());
        assert_eq!(reloaded.active_object(), Some(cube));
        Ok(())
    }
}

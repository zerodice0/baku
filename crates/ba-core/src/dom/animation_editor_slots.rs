use super::*;
use crate::dom::authoring::{read_uint_slice, walk_pointer_offsets};
use std::collections::HashMap;

struct BagCopy {
    source: u64,
    target: u64,
    blocks: HashMap<u64, (Key, Vec<(usize, u64)>)>,
    curves: HashSet<u64>,
    groups: HashSet<u64>,
}

impl BagCopy {
    fn copy(e: &mut Edit<'_>, bag: Value<'_>, source: u64, target: u64) -> Result<Key> {
        let mut copy = Self { source, target, blocks: HashMap::new(),
            curves: bag.pointers("fcurve_array").collect(), groups: bag.pointers("group_array").collect() };
        let root = copy.visit(e, bag.old(), false)?;
        let file = e.file;
        let width = file.header().pointer_size;
        let endian = file.header().endian;
        for (key, refs) in copy.blocks.values() {
            let bytes = e.bytes_mut(*key)?;
            for &(off, old) in refs {
                let new = copy.blocks.get(&old).map(|(key, _)| key.old)
                    .unwrap_or_else(|| if file.id_block_meta(old).is_some() { old } else { 0 });
                match endian {
                    ba_blend::Endian::Little => bytes[off..off+width].copy_from_slice(&new.to_le_bytes()[..width]),
                    ba_blend::Endian::Big => bytes[off..off+width].copy_from_slice(&new.to_be_bytes()[8-width..]),
                }
            }
        }
        Ok(root)
    }

    fn visit(&mut self, e: &mut Edit<'_>, old: u64, is_array: bool) -> Result<Key> {
        if let Some((key, _)) = self.blocks.get(&old) { return Ok(*key); }
        let file = e.file;
        let block = file.local_block_meta(self.source, old).ok_or_else(|| ShimError::missing("slot channel payload"))?;
        let bytes = file.local_payload(self.source, old).ok_or_else(|| ShimError::missing("slot channel payload"))?;
        let size = file.header().pointer_size;
        let mut refs = Vec::new();
        let mut scan = |at, array| {
            if let Some(chunk) = bytes.get(at..at+size) {
                let target = read_uint_slice(file.header().endian, chunk);
                if target != 0 { refs.push((at,target,array)); }
            }
        };
        let key = if block.sdna == 0 {
            if is_array { for at in (0..bytes.len()).step_by(size) { scan(at, false); } }
            e.raw(self.target, bytes)?
        } else {
            let ty = file.dna().structure(block.sdna).ok_or_else(|| ShimError::invalid("slot channel SDNA"))?;
            let key = e.add(self.target, &ty.name, block.count)?;
            e.bytes_mut(key)?.copy_from_slice(bytes);
            walk_pointer_offsets(file.dna(), block.sdna, block.count, size, scan);
            key
        };
        self.blocks.insert(old, (key, refs.iter().map(|&(a,b,_)| (a,b)).collect()));
        for (_, target, array) in refs {
            let Some(meta) = file.local_block_meta(self.source, target) else { continue; };
            let ty = file.dna().structure(meta.sdna).map_or("", |s| s.name.as_str());
            if ty == "FCurve" && !self.curves.contains(&target) || ty == "bActionGroup" && !self.groups.contains(&target) { continue; }
            self.visit(e, target, array)?;
        }
        Ok(key)
    }
}

struct SlotUse {
    binding: Key,
    slot: i64,
    action_field: &'static str,
    slot_field: &'static str,
    identifier_field: Option<&'static str>,
}

fn slot_users(file: &Blend<'_>, action: u64, editing: bool) -> Result<Vec<SlotUse>> {
    let mut uses = Vec::new();
    for block in file.blocks().iter().filter(|b| b.old != 0 && b.code[2..] == [0,0]) {
        let owner = block.old;
        let Some(id) = file.get(owner) else { continue; };
        for (meta, _) in file.owned_data(owner) {
            let ty = file.dna().structure(meta.sdna).map_or("", |s| s.name.as_str());
            if !matches!(ty, "AnimData" | "NlaStrip" | "bActionConstraint") { continue; }
            let Some(raw) = id.get(meta.old) else { continue; };
            let (action_field,slot_field) = animation_binding_fields(raw)?;
            if raw.ptr(action_field) == action {
                if editing && id.ptr("id.lib") != 0 { return Err(ShimError::unsupported(format!("moving a slot used by linked ID {:?}", id.id_name()))); }
                uses.push(SlotUse {binding: Key::data(owner, meta.old), slot: raw.int(slot_field), action_field, slot_field, identifier_field: slot_identifier_field(raw) });
            }
            if ty == "AnimData" && raw.ptr("tmpact") == action && raw.field("tmp_slot_handle").is_some() {
                uses.push(SlotUse { binding: Key::data(owner, meta.old), slot: raw.int("tmp_slot_handle"), action_field: "tmpact", slot_field: "tmp_slot_handle",
                    identifier_field: raw.field("tmp_last_slot_identifier").map(|_| "tmp_last_slot_identifier") });
            }
        }
    }
    Ok(uses)
}

impl NativeEngine {
    pub fn editor_action_slot_users(&self, action: Handle) -> Result<HashMap<i64, Vec<Handle>>> {
        let mut users = HashMap::<i64, Vec<Handle>>::new();
        let mut seen = HashSet::new();
        for usage in slot_users(self.document(), action.old(), false)? {
            let owner = usage.binding.owner;
            let id = self.handle(Key::id(owner))?;
            let raw = self.value(id)?;
            let user = if raw.ty() != "bNodeTree" && let Some(tree) = raw.follow("nodetree")
                && let Some(ad) = tree.follow("adt")
                && (ad.old() == usage.binding.old || ad.list("nla_tracks").any(|track| {
                    track.list("strips").any(|strip| strip.old() == usage.binding.old)
                }))
            {
                self.handle(Key::data(owner, tree.old()))?
            } else { id };
            if seen.insert((usage.slot, user)) { users.entry(usage.slot).or_default().push(user); }
        }
        Ok(users)
    }

    pub fn merge_action_slot(&mut self, source: Handle, old_slot: Handle, target: Handle) -> Result<()> {
        self.writable(source)?;
        self.writable(target)?;
        for action in [source, target] {
            let a = self.value(action)?;
            if a.int("layer_array_num") > 1 || a.int("strip_keyframe_data_array_num") > 1 {
                return Err(ShimError::unsupported("merging slots in a multi-layer action"));
            }
        }
        let raw = self.value(old_slot)?;
        let flag_field = if has_field(raw.file(), "ActionSlot", "slot_flags") { "slot_flags" } else { "flag" };
        let flags = raw.int(flag_field);
        let handle = raw.int("handle");
        let identifier = raw.string(slot_name_field(raw.file())).to_owned();
        let (code, name) = identifier.split_at_checked(2).ok_or_else(|| ShimError::invalid("invalid action slot identifier"))?;
        let kind = SLOT_TYPES.iter().find(|(_, key)| *key == code).map(|(kind, _)| *kind)
            .ok_or_else(|| ShimError::unsupported(format!("target type {code:?} for slot {identifier:?}")))?;
        let uses = slot_users(self.document(), source.old(), true)?;
        let owners: HashSet<_> = uses.iter().filter(|u| u.slot == handle).map(|u| u.binding.owner).collect();
        let from = self.collection_items(source, "channelbags")?.into_iter()
            .find(|&bag| self.value(bag).is_ok_and(|b| b.int("slot_handle") == handle));
        let slot = self.action_slot_new(target, kind, name)?;
        let raw = self.value(slot)?;
        let to = raw.int("handle");
        let identifier = raw.string(slot_name_field(raw.file())).to_owned();
        let target_data = if from.is_some() {
            let layer = match self.collection_items(target, "layers")?.first() {
                Some(&layer) => layer,
                None => self.action_layer_new(target, "Layer")?,
            };
            let strip = match self.collection_items(layer, "strips")?.first() {
                Some(&strip) => strip,
                None => self.action_strip_new(layer, "KEYFRAME")?,
            };
            let old = strip_data(self.value(strip)?, self.value(target)?)
                .ok_or_else(|| ShimError::missing("target Action keyframe data"))?;
            Some(Key::data(target.old(), old))
        } else { None };
        self.edit(|e| {
            e.int(slot.key, flag_field, flags)?;
            if let (Some(from), Some(data)) = (from, target_data) {
                let mut bags: Vec<_> = e.value(data)?.pointers("channelbag_array").collect();
                let bag = BagCopy::copy(e, e.value(from.key)?, source.old(), target.old())?;
                e.int(bag, "slot_handle", to)?;
                bags.push(bag.old);
                write_ptr_array(e, target.old(), data, "channelbag_array", "channelbag_array_num", &bags)?;
            }
            for user in uses.iter().filter(|u| owners.contains(&u.binding.owner)) {
                e.ptr(user.binding, user.action_field, target.old())?;
                e.int(user.binding, user.slot_field, to)?;
                if let Some(field) = user.identifier_field { e.string(user.binding, field, &identifier)?; }
                action_users(e, source.old(), -1)?;
                action_users(e, target.old(), 1)?;
            }
            Ok(())
        })?;
        self.action_slot_remove(source, old_slot)
    }

    pub fn separate_action_slots(&mut self, source: Handle) -> Result<()> {
        self.writable(source)?;
        let a = self.value(source)?;
        let layers = a.int("layer_array_num");
        let keyframes = a.int("strip_keyframe_data_array_num");
        if layers > 1 || keyframes > 1 { return Err(ShimError::unsupported("separating slots in a multi-layer action")); }
        let mut slots = self.collection_items(source, "slots")?;
        if slots.is_empty() { return Ok(()); }
        let uses = slot_users(self.document(), source.old(), true)?;
        let mut moved = HashSet::new();
        let flag_field = if has_field(a.file(), "ActionSlot", "slot_flags") { "slot_flags" } else { "flag" };
        for old_slot in slots.drain(..).rev() {
            let raw = self.value(old_slot)?;
            let flags = raw.int(flag_field);
            let handle = raw.int("handle");
            let identifier = raw.string(slot_name_field(raw.file())).to_owned();
            let (code,name) = identifier.split_at_checked(2).ok_or_else(|| ShimError::invalid("invalid action slot identifier"))?;
            let kind = SLOT_TYPES.iter().find(|(_, key)| *key == code).map(|(kind, _)| *kind)
                .ok_or_else(|| ShimError::unsupported(format!("target type {code:?} for slot {identifier:?}")))?;
            let target = self.create(Kind::Action, &format!("{name}Action"))?;
            let layer = self.action_layer_new(target, "Layer")?;
            let strip = self.action_strip_new(layer, "KEYFRAME")?;
            let slot = self.action_slot_new(target, kind, name)?;
            let to = self.value(slot)?.int("handle");
            let target_raw = self.value(target)?;
            let target_data = strip_data(self.value(strip)?, target_raw).ok_or_else(|| ShimError::missing("new Action keyframe data"))?;
            let source_raw = self.value(source)?;
            let from = source_raw.pointers("strip_keyframe_data_array").next()
                .and_then(|old| source_raw.get(old)).and_then(|data| {
                    data.pointers("channelbag_array").filter_map(|b| data.get(b)).find(|b| b.int("slot_handle") == handle)
                }).map(|b| b.old());
            let owners: HashSet<_> = uses.iter().filter(|u| u.slot == handle && !moved.contains(&u.binding.owner))
                .map(|u| u.binding.owner).collect();
            self.edit(|e| {
                e.int(slot.key, flag_field, flags)?;
                if let Some(from) = from {
                    let raw = e.value(Key::data(source.old(), from))?;
                    let bag = BagCopy::copy(e, raw, source.old(), target.old())?;
                    e.int(bag, "slot_handle", to)?;
                    write_ptr_array(e, target.old(), Key::data(target.old(), target_data), "channelbag_array", "channelbag_array_num", &[bag.old])?;
                }
                // Blender visits all bindings to this action on each ID using the slot,
                // including another slot on the same object's NLA or constraints.
                for user in uses.iter().filter(|u| owners.contains(&u.binding.owner)) {
                    e.ptr(user.binding, user.action_field, target.old())?;
                    e.int(user.binding, user.slot_field, to)?;
                    if let Some(field) = user.identifier_field { e.string(user.binding, field, &identifier)?; }
                    action_users(e, source.old(), -1)?;
                    action_users(e, target.old(), 1)?;
                }
                Ok(())
            })?;
            moved.extend(owners);
            self.action_slot_remove(source, old_slot)?;
        }
        Ok(())
    }
}

use super::{Blend, Error, Output, Plan, Pointer, Result, id_value, local_id_references, pointers, read_ptr};
use crate::codec::BlockMeta;
use std::collections::{HashMap, HashSet};

/// Discover the current linked hierarchy, keeping the addresses of existing
/// local overrides. Emit only members that did not belong to it before.
pub fn resident_override_hierarchy(
    file: &Blend<'_>, reference: u64, path: &str, previous: &HashMap<u64, u64>, standalone: bool,
) -> Result<(Option<Blend<'static>>, HashMap<u64, u64>)> {
    let library = file.get(reference).filter(|v| v.ty() != "ID").map(|v| v.ptr("id.lib"))
        .filter(|&library| library != 0).ok_or(Error::Invalid("override reference is unavailable"))?;
    let mut plan = Plan::new(file);
    let root = plan.id(reference)?;
    let same_library = |index: usize| id_value(file, &file.blocks()[index])
        .is_some_and(|id| id.ptr("lib") == library && file.blocks()[index].code != *b"ID\0\0");
    plan.source_path = path;
    let roots = if !standalone && file.blocks()[root].code == *b"OB\0\0" {
        super::object_hierarchy(file, [reference], |object| object.ptr("id.lib") == library)
            .into_iter().map(|address| plan.id(address)).collect::<Result<Vec<_>>>()?
    } else {
        vec![root]
    };
    plan.collect_from(&roots, library, |block| block.code != *b"LI\0\0")?;
    let owners: Vec<_> = plan.owners.keys().copied().filter(|&index| same_library(index)).collect();
    let mut selected = HashSet::from([root]);
    let mut dependents = HashMap::<usize, Vec<usize>>::new();
    if !standalone {
        for &owner in &owners {
            // Keep existing local overrides of dependencies still reachable in the hierarchy.
            // Not every editable dependency has a back-reference to an object or collection.
            let block = &file.blocks()[owner];
            if previous.contains_key(&block.old) || matches!(&block.code[..2], b"OB" | b"GR") {
                selected.insert(owner);
            }
            local_id_references(&mut plan, owner, |_, _, target| {
                if same_library(target) {
                    dependents.entry(target).or_default().push(owner);
                }
                Ok(())
            })?;
        }
        let mut queue: Vec<_> = selected.iter().copied().collect();
        while let Some(target) = queue.pop() {
            if let Some(dependents) = dependents.remove(&target) {
                queue.extend(dependents.into_iter().filter(|&owner| selected.insert(owner)));
            }
        }
    }
    for owner in selected.iter().copied().collect::<Vec<_>>() {
        if let Some(key) = file.get(file.blocks()[owner].old).map(|id| id.ptr("key")).filter(|&key| key != 0) {
            selected.insert(plan.id(key)?);
        }
    }
    let mut members = HashMap::with_capacity(selected.len());
    for &owner in &selected {
        let source = file.blocks()[owner].old;
        if let Some(&local) = previous.get(&source) {
            members.insert(source, local);
        }
    }
    if members.len() == selected.len() {
        return Ok((None, members));
    }
    let mut out = Output::new(file, None);
    let linked: HashMap<_, _> = plan.owners.keys().map(|&i| (i, file.blocks()[i].old)).collect();
    // A reference reached in a pointer field can be attached to a different
    // library; it stays linked rather than becoming part of this hierarchy.
    let mut local: HashMap<_, _> = plan.ids.iter().map(|(&address, &index)| (index, address)).collect();
    for &owner in &selected {
        let source = file.blocks()[owner].old;
        if let Some(&id) = members.get(&source) {
            local.insert(owner, id);
        } else {
            local.remove(&owner);
        }
    }
    let (map, copies) = plan.allocate(&mut out, 0, local)?;
    plan.emit(&mut out, 0, &map, &copies, Some((&linked, standalone)))?;
    for owner in selected {
        members.insert(file.blocks()[owner].old, map[&owner]);
    }
    Ok((Some(out.finish()?), members))
}

/// Compare payloads without copying them. DATA addresses are local to an ID;
/// normalized ID references point to the matching override in the hierarchy.
pub fn unchanged_override_members(
    file: &Blend<'_>, members: &HashMap<u64, u64>,
    local_scalar_ranges: impl Fn(crate::Value<'_>) -> Vec<std::ops::Range<usize>>,
) -> Result<HashSet<u64>> {
    let mut equal = HashSet::new();
    let mut layouts = HashMap::new();
    let mut addresses = HashMap::new();
    let mut raw_pointer_arrays = HashSet::new();
    let mut pairs = Vec::new();
    let mut private = HashSet::new();
    let header = file.header();
    for (&source, &local) in members {
        let Some((src, dst)) = file.get(source).zip(file.get(local)) else { continue; };
        let Some((sm, dm)) = file.id_block_meta(source).zip(file.id_block_meta(local)) else { continue; };
        if (sm.code, sm.sdna, sm.count, sm.len) != (dm.code, dm.sdna, dm.count, dm.len) { continue; }
        let Some(id) = file.dna().field(sm.sdna, "id").filter(|f| f.offset == 0) else { continue; };
        private.clear();
        if let Some(metadata) = dst.follow("id.override_library") {
            private.insert(metadata.old());
            for property in metadata.list("properties") {
                private.extend([property.old(), property.ptr("rna_path")]);
                for op in property.list("operations") {
                    private.insert(op.old());
                    private.extend(["subitem_reference_name", "subitem_local_name", "label", "tooltip"].map(|name| op.ptr(name)));
                }
            }
        }
        let mut dst_data = file.owned_data(local).filter(|(meta, _)| !private.contains(&meta.old));
        addresses.clear();
        raw_pointer_arrays.clear();
        pairs.clear();
        let mut compatible = true;
        for (a, original) in file.owned_data(source) {
            let Some((b, edited)) = dst_data.next() else { compatible = false; break; };
            if (a.sdna, a.count, a.len) != (b.sdna, b.count, b.len) { compatible = false; break; }
            addresses.insert(a.old, b.old);
            pairs.push((a, original, edited));
        }
        if !compatible || dst_data.next().is_some() { continue; }
        let map = |old: u64, global: bool| {
            let data = || addresses.get(&old);
            let member = || members.get(&old);
            if global { member().or_else(data) } else { data().or_else(member) }.copied().unwrap_or(old)
        };
        if ["id.properties", "id.system_properties"].into_iter().any(|path| map(src.ptr(path), false) != dst.ptr(path)) {
            continue;
        }
        let ranges = local_scalar_ranges(dst);
        let mut compare = |meta: BlockMeta, a: &[u8], b: &[u8], skip, masked: &[std::ops::Range<usize>]| -> Result<bool> {
            let width = meta.len / meta.count.max(1);
            if width == 0 { return Ok(a == b); }
            let fields = match layouts.entry(meta.sdna) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let mut fields: Vec<Pointer> = Vec::new();
                    pointers(file.dna(), meta.sdna, 0, &mut fields)?;
                    entry.insert(fields)
                }
            };
            for (a, b) in a.chunks_exact(width).zip(b.chunks_exact(width)) {
                let same = |start: usize, end: usize| {
                    if a[start..end] == b[start..end] { return true; }
                    let mut at = start;
                    for range in masked {
                        if range.start >= end { break; }
                        if range.end <= at { continue; }
                        if at < range.start && a[at..range.start] != b[at..range.start] {
                            return false;
                        }
                        at = range.end.min(end);
                    }
                    a[at..end] == b[at..end]
                };
                let mut last = skip;
                for p in fields.iter().filter(|p| p.offset >= skip) {
                    let end = p.offset + header.pointer_size;
                    if !same(last, p.offset) { return Ok(false); }
                    let from = read_ptr(&a[p.offset..end], header.pointer_size, header.endian);
                    let to = read_ptr(&b[p.offset..end], header.pointer_size, header.endian);
                    if !p.clear && map(from, p.global && !p.array) != to { return Ok(false); }
                    if p.array && addresses.contains_key(&from) {
                        raw_pointer_arrays.insert(from);
                    }
                    last = end;
                }
                if !same(last, width) { return Ok(false); }
            }
            Ok(true)
        };
        if !compare(sm, src.bytes(), dst.bytes(), id.size, &ranges)? { continue; }
        for &(meta, a, b) in pairs.iter().filter(|(meta, _, _)| meta.sdna != 0) {
            if !compare(meta, a, b, 0, &[])? { compatible = false; break; }
        }
        if !compatible { continue; }
        for &(meta, a, b) in pairs.iter().filter(|(meta, _, _)| meta.sdna == 0) {
            if raw_pointer_arrays.contains(&meta.old) {
                if a.chunks_exact(8).zip(b.chunks_exact(8)).any(|(a, b)| {
                    map(read_ptr(a, 8, header.endian), true) != read_ptr(b, 8, header.endian)
                }) { compatible = false; break; }
            } else if a != b { compatible = false; break; }
        }
        if compatible { equal.insert(local); }
    }
    Ok(equal)
}

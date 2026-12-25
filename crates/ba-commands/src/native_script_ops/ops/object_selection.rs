use super::{Op, Rna, Targets, choice, object_author::{flag, require_active, text}};
use ba_core::dom::{Handle, NativeEngine, ShimError};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

pub(super) const OPS: &[Op] = &[
    Op { id: "object.select_grouped", keys: &["extend", "type"], poll: active, run: |e, a, t, _| grouped(e, a, t) },
    Op { id: "object.select_linked", keys: &["extend", "type"], poll: active, run: |e, a, t, _| linked(e, a, t) },
    Op { id: "object.select_more", keys: &[], poll: object_mode, run: |e, _, _, _| hierarchy(e, true) },
    Op { id: "object.select_less", keys: &[], poll: object_mode, run: |e, _, _, _| hierarchy(e, false) },
    Op { id: "object.select_mirror", keys: &["extend"], poll: object_mode, run: |e, a, _, _| mirror(e, flag(a, "extend", false)?) },
    Op { id: "object.select_random", keys: &["ratio", "seed", "action"], poll: object_mode, run: |e, a, _, _| random(e, a) },
    Op { id: "object.select_same_collection", keys: &["collection"], poll: object_mode, run: |e, a, _, _| same_collection(e, a) },
];

fn object_mode(e: &NativeEngine, _: &Targets, mode: &str) -> bool { mode == "OBJECT" && e.view_layer().is_ok() }
fn active(e: &NativeEngine, t: &Targets, mode: &str) -> bool { object_mode(e, t, mode) && t.active(e).is_some() }

fn eligible(e: &mut NativeEngine) -> Rna<Vec<Handle>> {
    let layer = e.view_layer()?;
    let mut objects = e.collection_items(layer, "objects")?;
    let mut count = 0;
    for i in 0..objects.len() {
        if e.api_object_visibility(objects[i], Some(layer), "selectable", None)? {
            objects[count] = objects[i];
            count += 1;
        }
    }
    objects.truncate(count);
    Ok(objects)
}

fn run_select(e: &mut NativeEngine, candidates: &[Handle], extend: bool) -> Rna<()> {
    let mut selected = e.selected_objects()?;
    if !extend {
        let layer = e.view_layer()?;
        let mut keep = 0;
        for i in 0..selected.len() {
            if !e.api_object_visibility(selected[i], Some(layer), "visible", None)? {
                selected[keep] = selected[i];
                keep += 1;
            }
        }
        selected.truncate(keep);
    }
    selected.extend_from_slice(candidates);
    e.select(&selected, e.active_object())
}

fn grouped(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let kind = choice(a, "type", "CHILDREN_RECURSIVE", &["CHILDREN_RECURSIVE", "CHILDREN", "PARENT", "SIBLINGS", "TYPE", "COLLECTION", "HOOK", "PASS", "COLOR", "KEYINGSET", "LIGHT_TYPE"])?;
    let extend = flag(a, "extend", false)?;
    if matches!(kind, "KEYINGSET" | "COLLECTION") {
        return Err(ShimError::unsupported(format!("type={kind}: selecting by a keying set or collection menu is not supported")));
    }
    let source = require_active(e, t)?;
    let mut objects = eligible(e)?;
    let reference = e.value(source)?;
    let mut count = 0;
    for i in 0..objects.len() {
        let object = objects[i];
        let record = e.value(object)?;
        let match_object = match kind {
            "CHILDREN" => record.ptr("parent") == source.old(),
            "CHILDREN_RECURSIVE" => {
                let mut parent = record.follow("parent");
                let mut visited = HashSet::new();
                let mut found = false;
                while let Some(p) = parent {
                    if p.old() == source.old() { found = true; break; }
                    if !visited.insert(p.old()) { break; }
                    parent = p.follow("parent");
                }
                found
            }
            "PARENT" => reference.ptr("parent") == object.old(),
            "SIBLINGS" => reference.ptr("parent") == record.ptr("parent"),
            "TYPE" => reference.int("type") == record.int("type"),
            "PASS" => reference.int("index") == record.int("index"),
            "COLOR" => reference.floats::<4>("color").into_iter().zip(record.floats::<4>("color")).all(|(a, b)| (a - b).abs() <= 0.005),
            "HOOK" => reference.list("modifiers").any(|m| m.ty() == "HookModifierData" && m.ptr("object") == object.old()),
            "LIGHT_TYPE" => reference.int("type") == 10 && record.int("type") == 10
                && reference.follow("data").zip(record.follow("data")).is_some_and(|(first, last)| first.int("type") == last.int("type")),
            _ => false,
        };
        if match_object {
            objects[count] = object;
            count += 1;
        }
    }
    objects.truncate(count);
    run_select(e, &objects, extend)?;
    Ok("FINISHED")
}

fn linked(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let kind = choice(a, "type", "OBDATA", &["OBDATA", "MATERIAL", "DUPGROUP", "PARTICLE", "LIBRARY", "LIBRARY_OBDATA"])?;
    let extend = flag(a, "extend", false)?;
    let source = require_active(e, t)?;
    let mut objects = eligible(e)?;
    let object_type = e.value(source)?.int("type");
    let object_links = |h| -> Rna<HashSet<u64>> {
        let object = e.value(h)?;
        if kind == "MATERIAL" {
            Ok(e.material_slots(h)?.into_iter().flatten().map(Handle::old).collect())
        } else if kind == "PARTICLE" {
            Ok(object.list("particlesystem").map(|s| s.ptr("part")).filter(|&p| p != 0).collect())
        } else {
            let ptr = match kind {
                "OBDATA" => object.ptr("data"), "DUPGROUP" => object.ptr("instance_collection"),
                "LIBRARY" => object.ptr("id.lib"), "LIBRARY_OBDATA" => object.follow("data").map_or(0, |d| d.ptr("id.lib")),
                _ => unreachable!(),
            };
            Ok((ptr != 0).then_some(ptr).into_iter().collect())
        }
    };
    let source_links = object_links(source)?;
    if source_links.is_empty() { return Ok("CANCELLED"); }
    let mut count = 0;
    for i in 0..objects.len() {
        let ob = objects[i];
        if kind == "OBDATA" && e.value(ob)?.int("type") != object_type || kind == "MATERIAL" && ob == source { continue; }
        if !object_links(ob)?.is_disjoint(&source_links) {
            objects[count] = ob;
            count += 1;
        }
    }
    if kind == "MATERIAL" {
        if count == 0 { return Ok("CANCELLED"); }
        objects[count] = source;
        count += 1;
    }
    run_select(e, &objects[..count], extend)?;
    Ok("FINISHED")
}

fn random(e: &mut NativeEngine, a: &Map<String, Value>) -> Rna<&'static str> {
    use super::blender_random::{BlenderRandom, seed};
    let ratio = super::number(a, "ratio", 0.5, 0.0, 1.0)?;
    let seed = (seed(a)? as i32).max(0) as u32;
    let select = choice(a, "action", "SELECT", &["SELECT", "DESELECT"])? == "SELECT";
    let mut candidates = eligible(e)?;
    BlenderRandom::new(seed).shuffle(&mut candidates);
    candidates.truncate((candidates.len() as f32 * ratio) as usize);
    if select {
        run_select(e, &candidates, true)?;
    } else {
        let hits: HashSet<_> = candidates.into_iter().collect();
        let mut selected = e.selected_objects()?;
        selected.retain(|object| !hits.contains(object));
        e.select(&selected, e.active_object())?;
    }
    Ok("FINISHED")
}

fn same_collection(e: &mut NativeEngine, a: &Map<String, Value>) -> Rna<&'static str> {
    let name = text(a, "collection", "")?;
    let collection = if name.is_empty() {
        let Some(collection) = e.items(ba_core::dom::Kind::Collection).into_iter().next() else { return Ok("CANCELLED"); };
        collection
    } else { e.find(ba_core::dom::Kind::Collection, name)? };
    let layer = e.view_layer()?;
    let mut objects = e.collection_items(collection, "all_objects")?;
    let mut count = 0;
    for i in 0..objects.len() {
        if e.api_object_visibility(objects[i], Some(layer), "selectable", None)? {
            objects[count] = objects[i];
            count += 1;
        }
    }
    run_select(e, &objects[..count], true)?;
    Ok("FINISHED")
}

fn hierarchy(e: &mut NativeEngine, more: bool) -> Rna<&'static str> {
    let selected = e.selected_objects()?;
    let selected_ids: HashSet<_> = selected.iter().map(|&h| h.old()).collect();
    let objects = eligible(e)?;
    let known: HashMap<_, _> = objects.iter().map(|&h| (h.old(), h)).collect();
    let mut changes = HashSet::new();
    for ob in objects {
        let parent = e.value(ob)?.ptr("parent");
        if !known.contains_key(&parent) { continue; }
        let a = selected_ids.contains(&ob.old());
        let b = selected_ids.contains(&parent);
        if a != b {
            if a == more { changes.insert(parent); } else { changes.insert(ob.old()); }
        }
    }
    let next: Vec<_> = if more {
        selected.into_iter().chain(changes.into_iter().filter_map(|id| known.get(&id).copied())).collect()
    } else { selected.into_iter().filter(|h| !changes.contains(&h.old())).collect() };
    e.select(&next, e.active_object())?;
    Ok("FINISHED")
}

fn mirror(e: &mut NativeEngine, extend: bool) -> Rna<&'static str> {
    let objects = eligible(e)?;
    let names = objects.iter().map(|&ob| Ok((e.value(ob)?.id_name().to_owned(), ob))).collect::<Rna<HashMap<_, _>>>()?;
    let mut next = Vec::new();
    for ob in e.selected_objects()? {
        let name = e.value(ob)?.id_name();
        let flipped = ba_core::dom::apimesh::flip_side(name);
        if let Some(&mirror) = names.get(&flipped) { next.push(mirror); }
        else if names.contains_key(name) { next.push(ob); }
    }
    run_select(e, &next, extend)?;
    Ok("FINISHED")
}

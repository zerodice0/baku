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

fn eligible(e: &NativeEngine) -> Rna<Vec<Handle>> {
    e.selectable_view_objects(e.view_layer()?)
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
    let mut changed = !extend && deselect_visible(e)?;
    let source = require_active(e, t)?;
    let mut objects = eligible(e)?;
    // Collections of the data-base, not the scene's embedded master collection.
    let collection = if kind == "COLLECTION" {
        let mut found = Vec::new();
        for collection in e.items(ba_core::dom::Kind::Collection) {
            if e.collection_contains_object(collection, source)? { found.push(collection); }
        }
        if found.len() > 1 { return Err(ShimError::invalid("Active object is in multiple collections")); }
        found.pop()
    } else { None };
    let keyed: HashSet<u64> = if kind == "KEYINGSET" {
        let scene = e.value(e.active_scene()?)?;
        let index = scene.int("active_keyingset");
        if index <= 0 { return Err(ShimError::invalid("No active Keying Set to use")); }
        scene.list("keyingsets").nth(index as usize - 1)
            .map(|set| set.list("paths").map(|path| path.ptr("id")).collect()).unwrap_or_default()
    } else { HashSet::new() };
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
            "COLLECTION" => collection.map_or(Ok(false), |c| e.collection_contains_object(c, object))?,
            "KEYINGSET" => keyed.contains(&object.old()),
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
    changed |= select_new(e, &objects)?;
    Ok(if changed { "FINISHED" } else { "CANCELLED" })
}

/// `base_deselect_all`: whether any visible selected object was there to deselect.
fn deselect_visible(e: &mut NativeEngine) -> Rna<bool> {
    let before = e.selected_objects()?.len();
    run_select(e, &[], false)?;
    Ok(e.selected_objects()?.len() != before)
}

/// Add the candidates which are not yet selected; whether there were any.
fn select_new(e: &mut NativeEngine, candidates: &[Handle]) -> Rna<bool> {
    let selected: HashSet<_> = e.selected_objects()?.into_iter().collect();
    let new: Vec<_> = candidates.iter().copied().filter(|h| !selected.contains(h)).collect();
    if new.is_empty() { return Ok(false); }
    run_select(e, &new, true)?;
    Ok(true)
}

fn linked(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let kind = choice(a, "type", "OBDATA", &["OBDATA", "MATERIAL", "DUPGROUP", "PARTICLE", "LIBRARY", "LIBRARY_OBDATA"])?;
    if !flag(a, "extend", false)? { run_select(e, &[], false)?; }
    let source = require_active(e, t)?;
    let row = e.value(source)?;
    let instance = |row: ba_blend::Value<'_>| if row.int("transflag") & (1 << 8) != 0 { row.ptr("instance_collection") } else { 0 };
    let key = match kind {
        "OBDATA" => row.ptr("data"),
        "MATERIAL" => e.material_slots(source)?.get((row.int("actcol") - 1).max(0) as usize)
            .copied().flatten().map_or(0, Handle::old),
        "DUPGROUP" => row.ptr("instance_collection"),
        "PARTICLE" => e.active_particle_system(source)?.map_or(Ok(0), |system| e.value(system).map(|v| v.ptr("part")))?,
        "LIBRARY" => row.ptr("id.lib"),
        "LIBRARY_OBDATA" => row.follow("data").map_or(0, |d| d.ptr("id.lib")),
        _ => unreachable!(),
    };
    // A null library matches every local object; a missing data-block or slot matches nothing.
    let nothing = match kind {
        "LIBRARY" => false,
        "LIBRARY_OBDATA" => row.ptr("data") == 0,
        _ => key == 0,
    };
    if nothing { return Ok("CANCELLED"); }
    let instanced = if kind == "DUPGROUP" { instance(row) } else { 0 };
    let mut objects = eligible(e)?;
    let mut count = 0;
    for i in 0..objects.len() {
        let ob = objects[i];
        let other = e.value(ob)?;
        let matches = match kind {
            "OBDATA" => other.ptr("data") == key,
            "MATERIAL" => e.material_slots(ob)?.iter().any(|m| m.is_some_and(|m| m.old() == key)),
            "DUPGROUP" => instance(other) == instanced,
            "PARTICLE" => other.list("particlesystem").any(|s| s.ptr("part") == key),
            "LIBRARY" => other.ptr("id.lib") == key,
            _ => other.follow("data").is_some_and(|d| d.ptr("id.lib") == key),
        };
        if matches {
            objects[count] = ob;
            count += 1;
        }
    }
    objects.truncate(count);
    Ok(if select_new(e, &objects)? { "FINISHED" } else { "CANCELLED" })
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
    let Ok(collection) = e.find(ba_core::dom::Kind::Collection, name) else { return Ok("PASS_THROUGH"); };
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
        selected.into_iter().chain(changes.iter().filter_map(|id| known.get(id).copied())).collect()
    } else { selected.into_iter().filter(|h| !changes.contains(&h.old())).collect() };
    e.select(&next, e.active_object())?;
    Ok(if changes.is_empty() { "CANCELLED" } else { "FINISHED" })
}

/// Select each selected object's mirror-named counterpart; without `extend` the source is then
/// deselected, whether or not it had one.
fn mirror(e: &mut NativeEngine, extend: bool) -> Rna<&'static str> {
    let objects = eligible(e)?;
    let names = objects.iter().map(|&ob| Ok((e.value(ob)?.id_name().to_owned(), ob))).collect::<Rna<HashMap<_, _>>>()?;
    let sources = e.selected_objects()?;
    let mut next: Vec<Handle> = sources.clone();
    for ob in sources {
        let name = e.value(ob)?.id_name();
        let flipped = ba_core::dom::apimesh::flip_side(name);
        if flipped != name && let Some(&mirror) = names.get(&flipped) && !next.contains(&mirror) {
            next.push(mirror);
        }
        if !extend { next.retain(|&h| h != ob); }
    }
    e.select(&next, e.active_object())?;
    Ok("FINISHED")
}

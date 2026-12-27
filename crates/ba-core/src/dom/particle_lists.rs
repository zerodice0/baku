use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError, Value};

fn flag_field(value: Value<'_>) -> &'static str {
    if value.field("rule.flag").is_some() { "rule.flag" } else { "flag" }
}

fn set_current(e: &mut Edit<'_>, row: Key, current: bool) -> Result<()> {
    let value = e.value(row)?;
    let field = flag_field(value);
    let flags = value.int(field);
    let next = (flags & !1) | i64::from(current);
    if flags != next {
        e.int(row, field, next)?;
    }
    Ok(())
}

fn move_current(e: &mut Edit<'_>, parent: Key, list: &str, current: Key, direction: i64) -> Result<()> {
    let pointer = e.value(current)?.field(if direction < 0 { "prev" } else { "next" });
    let adjacent = if let Some(pointer) = pointer {
        pointer.ptr("")
    } else {
        e.value(current)?.ptr(if direction < 0 { "rule.prev" } else { "rule.next" })
    };
    if adjacent == 0 { return Ok(()); }
    let (left, right) = if direction < 0 {
        (Key::data(parent.owner, adjacent), current)
    } else {
        (current, Key::data(parent.owner, adjacent))
    };
    let path = |e: &Edit<'_>, key: Key, is_next| -> Result<&'static str> {
        let derived = e.value(key)?.field("rule.flag").is_some();
        Ok(match (derived, is_next) {
            (true, true) => "rule.next", (true, false) => "rule.prev",
            (false, true) => "next", (false, false) => "prev",
        })
    };
    let lp = path(e, left, false)?;
    let ln = path(e, left, true)?;
    let rp = path(e, right, false)?;
    let rn = path(e, right, true)?;
    let before = e.value(left)?.ptr(lp);
    let after = e.value(right)?.ptr(rn);
    if before == 0 {
        e.ptr(parent, &format!("{list}.first"), right.old)?;
    } else {
        let key = Key::data(parent.owner, before);
        e.ptr(key, path(e, key, true)?, right.old)?;
    }
    if after == 0 {
        e.ptr(parent, &format!("{list}.last"), left.old)?;
    } else {
        let key = Key::data(parent.owner, after);
        e.ptr(key, path(e, key, false)?, left.old)?;
    }
    e.ptr(right, rp, before)?;
    e.ptr(right, rn, left.old)?;
    e.ptr(left, lp, right.old)?;
    e.ptr(left, ln, after)
}

fn append_state(e: &mut Edit<'_>, boids: Key) -> Result<Key> {
    let id = e.value(boids)?.int("last_state_id");
    let state = e.add(boids.owner, "BoidState", 1)?;
    let name = if id == 0 { "State".to_owned() } else { format!("State {id}") };
    e.int(boids, "last_state_id", id + 1)?;
    e.int(state, "id", id)?;
    e.int(state, "flag", 1)?;
    e.int(state, "channels", -1)?;
    e.string(state, "name", &name)?;
    e.floats(state, "rule_fuzziness", &[0.5])?;
    e.floats(state, "volume", &[1.])?;
    e.push(boids, "states", state)?;
    Ok(state)
}

fn list_item(parent: Value<'_>, list: &str, last: bool) -> Option<u64> {
    let list = parent.field(list)?;
    Some(list.ptr(if last { "last" } else { "first" })).filter(|&p| p != 0)
}

fn current(parent: Value<'_>, list: &str) -> Option<u64> {
    parent.list(list).find(|v| v.int(flag_field(*v)) & 1 != 0).map(|v| v.old())
}

fn collection_members(value: Value<'_>, seen: &mut std::collections::HashSet<u64>, members: &mut Vec<u64>) {
    if !seen.insert(value.old()) { return; }
    for item in value.list("gobject") {
        let old = item.ptr("ob");
        if old != 0 && seen.insert(old) { members.push(old); }
    }
    for item in value.list("children") {
        if let Some(child) = item.follow("collection") { collection_members(child, seen, members); }
    }
}

impl NativeEngine {
    pub fn particle_boid_list_edit(&mut self, settings: Handle, states: bool, action: &str) -> Result<bool> {
        let value = self.value(settings)?;
        if value.ty() != "ParticleSettings" || value.int("phystype") != 3 { return Ok(false); }
        self.writable(settings)?;
        let boids = value.follow("boids").ok_or_else(|| ShimError::missing("boid settings"))?;
        let boids = Key::data(settings.old(), boids.old());
        self.edit(|e| {
            let active_state = current(e.value(boids)?, "states");
            let (parent, list) = if states {
                (boids, "states")
            } else {
                let Some(state) = active_state.or_else(|| list_item(e.value(boids).ok()?, "states", false)) else {
                    return Ok(false);
                };
                (Key::data(boids.owner, state), "rules")
            };
            let active = current(e.value(parent)?, list).map(|old| Key::data(parent.owner, old));
            match action {
                "ADD" if states => {
                    for row in e.value(boids)?.list("states").filter(|v| v.int("flag") & 1 != 0).map(|v| v.old()).collect::<Vec<_>>() {
                        set_current(e, Key::data(boids.owner, row), false)?;
                    }
                    append_state(e, boids)?;
                }
                "REMOVE" => {
                    let next_first = e.value(parent)?.list(list)
                        .find(|v| active.is_none_or(|row| row.old != v.old())).map(|v| v.old());
                    if let Some(active) = active {
                        if states {
                            for list in ["rules", "conditions", "actions"] {
                                let rows = e.value(active)?.list(list).map(|v| v.old()).collect::<Vec<_>>();
                                for old in rows { e.delete(Key::data(parent.owner, old))?; }
                            }
                        }
                        e.unlink(parent, list, active)?;
                        e.delete(active)?;
                    }
                    if let Some(first) = next_first {
                        set_current(e, Key::data(parent.owner, first), true)?;
                    } else if states {
                        append_state(e, boids)?;
                    }
                }
                "UP" | "DOWN" => {
                    if let Some(row) = active {
                        move_current(e, parent, list, row, if action == "UP" { -1 } else { 1 })?;
                    }
                }
                _ => return Err(ShimError::value("invalid boid list action")),
            }
            Ok(true)
        })
    }

    pub fn particle_target_list_edit(&mut self, system: Handle, action: &str) -> Result<()> {
        self.writable(system)?;
        self.edit(|e| edit_particle_list(e, system.key, "targets", action))
    }

    pub fn particle_instance_weight_edit(&mut self, system: Handle, action: &str) -> Result<()> {
        let settings = self.ptr(system, "settings")?.ok_or_else(|| ShimError::missing("particle settings"))?;
        self.writable(settings)?;
        let value = self.value(settings)?;
        let list = if value.field("dupliweights").is_some() { "dupliweights" } else { "instance_weights" };
        if action != "REFRESH" {
            return self.edit(|e| edit_particle_list(e, settings.key, list, action));
        }
        let mut members = Vec::new();
        if value.int("ren_as") == 8 {
            if let Some(collection) = self.ptr(settings, "instance_collection")? {
                collection_members(self.value(collection)?, &mut std::collections::HashSet::new(), &mut members);
            }
        }
        let indices: std::collections::HashMap<_, _> = members.iter().enumerate().map(|(i, &ob)| (ob, i)).collect();
        self.edit(|e| {
            let parent = settings.key;
            let rows = e.value(parent)?.list(list).map(|v| (v.old(), v.ptr("ob"), v.int("index"), v.int("flag"))).collect::<Vec<_>>();
            let mut added = vec![false; members.len()];
            let mut first = None;
            let mut has_current = false;
            for (old, object, index, flags) in rows {
                let key = Key::data(parent.owner, old);
                let object = if object == 0 { usize::try_from(index).ok().and_then(|i| members.get(i).copied()).unwrap_or(0) } else { object };
                if let Some(&index) = indices.get(&object) {
                    first.get_or_insert((key, flags));
                    has_current |= flags & 1 != 0;
                    e.ptr(key, "ob", object)?;
                    if !added[index] {
                        e.int(key, "index", i64::from(index as i16))?;
                        added[index] = true;
                    }
                } else {
                    e.unlink(parent, list, key)?;
                    e.delete(key)?;
                }
            }
            for (i, (&object, exists)) in members.iter().zip(added).enumerate() {
                if !exists {
                    let row = e.add(parent.owner, "ParticleDupliWeight", 1)?;
                    e.ptr(row, "ob", object)?;
                    e.int(row, "index", i64::from(i as i16))?;
                    e.int(row, "count", 1)?;
                    e.push(parent, list, row)?;
                    first.get_or_insert((row, 0));
                }
            }
            if !has_current {
                if let Some((first, flags)) = first {
                    e.int(first, "flag", flags | 1)?;
                }
            }
            Ok(())
        })
    }

    pub fn replace_particle_settings(&mut self, system: Handle) -> Result<()> {
        let previous = self.ptr(system, "settings")?;
        self.transaction(|engine| {
            let copy = match previous {
                Some(settings) => engine.copy_id(settings)?,
                None => engine.create(Kind::ParticleSettings, "ParticleSettings")?,
            };
            engine.set_ptr(system, "settings", Some(copy))
        })
    }

    pub fn remove_particle_systems(&mut self, object: Handle, other_physics: bool) -> Result<()> {
        self.transaction(|engine| {
            for modifier in engine.modifiers(object)? {
                let ty = engine.value(modifier)?.ty();
                if ty == "ParticleSystemModifierData" || other_physics && matches!(ty, "DynamicPaintModifierData" | "FluidModifierData") {
                    engine.remove_modifier(object, modifier)?;
                }
            }
            Ok(())
        })
    }
}

fn edit_particle_list(e: &mut Edit<'_>, parent: Key, list: &str, action: &str) -> Result<()> {
    let current = current(e.value(parent)?, list).map(|old| Key::data(parent.owner, old));
    match action {
        "UP" | "DOWN" => {
            if let Some(row) = current { move_current(e, parent, list, row, if action == "UP" { -1 } else { 1 })?; }
        }
        "REMOVE" => {
            let last = e.value(parent)?.list(list)
                .filter(|v| current.is_none_or(|row| row.old != v.old())).last().map(|v| v.old());
            if let Some(row) = current {
                e.unlink(parent, list, row)?;
                e.delete(row)?;
            }
            if let Some(last) = last {
                set_current(e, Key::data(parent.owner, last), true)?;
            }
        }
        "COPY" => {
            if let Some(row) = current {
                let value = e.value(row)?;
                let (object, count, index, flags) = (value.ptr("ob"), value.int("count"), value.int("index"), value.int("flag"));
                let copy = e.add(parent.owner, "ParticleDupliWeight", 1)?;
                e.ptr(copy, "ob", object)?;
                e.int(copy, "count", count)?;
                e.int(copy, "index", index)?;
                e.int(copy, "flag", flags)?;
                set_current(e, row, false)?;
                e.prepend(parent, list, copy)?;
            }
        }
        _ => return Err(ShimError::value("invalid particle list action")),
    }
    Ok(())
}

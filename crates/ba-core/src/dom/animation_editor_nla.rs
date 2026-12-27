use super::*;

impl NativeEngine {
    pub fn editor_nla_tweak_solo(&mut self, ad: Handle, isolate: bool) -> Result<()> {
        let raw = self.value(ad)?;
        let track = if isolate { raw.ptr("act_track") } else { 0 };
        if isolate && (track == 0 || raw.follow("act_track").is_some_and(|v| v.int("flag") & 8 != 0)) { return Ok(()); }
        if !isolate && raw.int("flag") & 1 == 0 { return Ok(()); }
        let updates: Vec<_> = raw.list("nla_tracks").filter_map(|v| {
            let flag = v.int("flag");
            let new = if v.old() == track { flag | 8 } else { flag & !8 };
            (flag != new).then_some((v.old(), new))
        }).collect();
        let flag = (raw.int("flag") & !1) | i64::from(isolate);
        self.writable(ad)?;
        self.edit(|e| {
            for (old, track_flag) in updates { e.int(Key::data(ad.owner(), old), "flag", track_flag)?; }
            e.int(ad.key, "flag", flag)
        })
    }
}

const ACTIVE: i64 = 1;
const SELECTED: i64 = 1 << 1;
const REVERSE: i64 = 1 << 11;
const SYNC_LENGTH: i64 = 1 << 9;
const CLIP: i64 = 0;
const META: i64 = 2;

#[derive(Clone, Copy)]
pub struct NlaEditTime {
    action_start: f32,
    scene_start: f32,
    scale: f32,
}

impl Default for NlaEditTime {
    fn default() -> Self { Self { action_start: 0., scene_start: 0., scale: 1. } }
}

impl NlaEditTime {
    pub fn scene(self, frame: f32) -> f32 { self.scene_start + self.scale * (frame - self.action_start) }
    pub fn action(self, frame: f32) -> f32 { self.action_start + (frame - self.scene_start) / self.scale }
    pub fn delta(self, frames: f32) -> f32 { frames / self.scale }
    pub fn reversed(self) -> bool { self.scale < 0. }
    pub fn action_range(self, span: [f32; 2]) -> [f32; 2] {
        let a = self.action(span[0]);
        let b = self.action(span[1]);
        [a.min(b), a.max(b)]
    }
}

impl NativeEngine {
    pub fn nla_edit_time(&self, ad: Handle) -> Result<Option<NlaEditTime>> {
        let ad = self.value(ad)?;
        if ad.int("flag") & 12 != 4 { return Ok(None); }
        let Some(strip) = ad.follow("actstrip").or_else(|| {
            ad.follow("act_track").or_else(|| ad.list("nla_tracks").find(|track| track.int("flag") & ACTIVE != 0))
                .and_then(|track| track.list("strips").find(|strip| strip.int("flag") & ACTIVE != 0))
        }) else { return Ok(None); };
        if strip.int("flag") & (1 << 6) != 0 { return Ok(None); }
        let reverse = strip.int("flag") & REVERSE != 0;
        let transition = matches!(strip.int("type"), 1 | META);
        let start = strip.float("start");
        let end = strip.float("end");
        let scale = if transition { end - start } else { strip.float("scale").abs() };
        let scale = if scale == 0. { 1. } else { scale };
        Ok(Some(NlaEditTime {
            action_start: if transition { 0. } else { strip.float("actstart") },
            scene_start: if reverse { end } else { start },
            scale: if reverse { -scale } else { scale },
        }))
    }
}

fn strip_name(adt: Value<'_>, name: &str) -> String {
    available_name(name, adt.list("nla_tracks").flat_map(|t| t.list("strips")).map(|s| s.string("name")))
}

fn copy_strip(e: &mut Edit<'_>, strip: Key, action: u64) -> Result<Key> {
    let raw = e.value(strip)?;
    let children = records(raw, "strips");
    if raw.ptr("fcurves.first") != 0 || raw.ptr("modifiers.first") != 0 {
        return Err(ShimError::unsupported(format!("strip {:?} has control curves or modifiers", raw.string("name"))));
    }
    let source = e.file.local_payload(strip.owner, strip.old)
        .ok_or_else(|| ShimError::missing("NLA strip record"))?;
    let copy = e.add(strip.owner, "NlaStrip", 1)?;
    e.bytes_mut(copy)?.copy_from_slice(&source);
    for pointer in ["prev", "next", "orig_strip", "runtime"] {
        if has_field(e.file, "NlaStrip", pointer) { e.ptr(copy, pointer, 0)?; }
    }
    e.ptr(copy, "act", action)?;
    action_users(e, action, 1)?;
    if !children.is_empty() {
        let mut cloned = Vec::with_capacity(children.len());
        for child in children {
            let child = Key::data(strip.owner, child);
            let child_action = e.value(child)?.ptr("act");
            cloned.push(copy_strip(e, child, child_action)?.old);
        }
        write_list(e, copy, "strips", &cloned)?;
    }
    Ok(copy)
}

fn translate_strip(e: &mut Edit<'_>, strip: Key, delta: f32) -> Result<()> {
    if delta == 0. { return Ok(()); }
    let raw = e.value(strip)?;
    let start = raw.float("start") + delta;
    let end = raw.float("end") + delta;
    for child in raw.list("strips") {
        translate_strip(e, Key::data(strip.owner, child.old()), delta)?;
    }
    e.floats(strip, "start", &[start])?;
    e.floats(strip, "end", &[end])
}

impl NativeEngine {
    pub fn nla_stash_active_action(&mut self, adt: Handle) -> Result<bool> {
        let Some(action) = self.action_binding_get(adt, false)? else { return Ok(false); };
        let slot = self.action_binding_get(adt, true)?.map(|s| self.value(s).map(|v| v.int("handle"))).transpose()?.unwrap_or(0);
        let tracks = self.collection_items(adt, "nla_tracks")?;
        let mut after = None;
        for &track in &tracks {
            let record = self.value(track)?;
            if !record.string("name").contains("[Action Stash]") { continue; }
            if record.list("strips").any(|s| s.ptr("act") == action.old() && s.int("action_slot_handle") == slot) {
                return Ok(false);
            }
            after = Some(track);
        }
        let name = available_name("[Action Stash]", self.value(adt)?.list("nla_tracks").map(|t| t.string("name")));
        let track = self.nla_track_new(adt, after)?;
        let strip = self.nla_clip_try_new(track, "", None, action)?
            .ok_or_else(|| ShimError::invalid("new stash track already has strips"))?;
        self.edit(|e| {
            if after.is_none() {
                e.unlink(adt.key, "nla_tracks", track.key)?;
                let mut order = records(e.value(adt.key)?, "nla_tracks");
                order.insert(0, track.old());
                write_list(e, adt.key, "nla_tracks", &order)?;
            }
            for other in tracks {
                let flag = e.value(other.key)?.int("flag");
                if flag & ACTIVE != 0 { e.int(other.key, "flag", flag & !ACTIVE)?; }
            }
            e.string(track.key, "name", &name)?;
            let flag = e.value(track.key)?.int("flag") | ACTIVE | (1 << 2) | (1 << 4);
            e.int(track.key, "flag", flag)?;
            let flag = (e.value(strip.key)?.int("flag") & !(ACTIVE | SELECTED)) | SYNC_LENGTH;
            e.int(strip.key, "flag", flag)
        })?;
        Ok(true)
    }

    pub fn editor_nla_add_sound_strip(&mut self, ad: Handle, track: Handle, start: f32, duration: f32) -> Result<()> {
        let stop = start + duration;
        let raw = self.value(track)?;
        let overlap = raw.list("strips").any(|s| start < s.float("end") && stop > s.float("start"));
        let override_id = raw.file().get(track.owner()).is_some_and(|v| v.ptr("id.override_library") != 0);
        let track = if overlap {
            let track = self.nla_track_new(ad, None)?;
            if override_id { self.editor_animation_set_bits(track, "flag", 1 << 16, true)?; }
            track
        } else { track };
        self.writable(track)?;
        let name = available_name("NLA Strip", self.value(ad)?.list("nla_tracks").flat_map(|t| t.list("strips")).map(|s| s.string("name")));
        let raw = self.value(track)?;
        let mut order = records(raw, "strips");
        let at = raw.list("strips").take_while(|s| s.float("start") < start).count();
        self.edit(|e| {
            let strip = e.add(track.owner(), "NlaStrip", 1)?;
            e.string(strip, "name", &name)?;
            e.int(strip, "flag", SELECTED)?;
            e.int(strip, "type", 3)?;
            e.int(strip, "extendmode", 2)?;
            for (field, value) in [("start", start), ("end", stop), ("scale", 1.), ("repeat", 1.)] {
                e.floats(strip, field, &[value])?;
            }
            order.insert(at, strip.old);
            write_list(e, track.key, "strips", &order)
        })
    }

    pub fn nla_strip_add_transitions(&mut self, adt: Handle, track: Handle) -> Result<usize> {
        let track_value = self.value(track)?;
        let originals: Vec<_> = track_value.list("strips").collect();
        let mut add = Vec::new();
        for (i, pair) in originals.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            if a.int("flag") & b.int("flag") & SELECTED == 0
                || matches!(a.int("type"), 1 | 3) || matches!(b.int("type"), 1 | 3)
                || (a.float("end") - b.float("start")).abs() <= f32::EPSILON { continue; }
            add.push((i, a.float("end"), b.float("start")));
        }
        if add.is_empty() { return Ok(0); }
        let mut order: Vec<_> = originals.iter().map(|s| s.old()).collect();
        let mut names: Vec<_> = self.value(adt)?.list("nla_tracks").flat_map(|t| t.list("strips"))
            .map(|s| s.string("name").to_owned()).collect();
        self.writable(track)?;
        self.edit(|e| {
            for (offset, (index, start, end)) in add.iter().copied().enumerate() {
                let name = available_name("Transition", names.iter().map(String::as_str));
                let strip = e.add(track.owner(), "NlaStrip", 1)?;
                e.string(strip, "name", &name)?;
                names.push(name);
                e.int(strip, "type", 1)?;
                e.int(strip, "flag", SELECTED | (1 << 10))?;
                for (field, value) in [("start", start), ("end", end), ("scale", 1.), ("repeat", 1.)] {
                    e.floats(strip, field, &[value])?;
                }
                order.insert(index + offset + 1, strip.old);
            }
            write_list(e, track.key, "strips", &order)
        })?;
        Ok(add.len())
    }

    pub fn nla_strip_ungroup_selected(&mut self, track: Handle) -> Result<()> {
        let mut remove = Vec::new();
        let mut order = Vec::new();
        for strip in self.value(track)?.list("strips") {
            if strip.int("type") == META && strip.int("flag") & SELECTED != 0 {
                remove.push(Key::data(track.owner(), strip.old()));
                order.extend(strip.list("strips").map(|s| s.old()));
            } else { order.push(strip.old()); }
        }
        if remove.is_empty() { return Ok(()); }
        self.writable(track)?;
        self.edit(|e| {
            for meta in remove {
                e.ptr(meta, "strips.first", 0)?;
                e.ptr(meta, "strips.last", 0)?;
                delete_strip(e, meta)?;
            }
            write_list(e, track.key, "strips", &order)
        })
    }

    pub fn nla_swap_selected(&mut self, track: Handle, reports: &mut Vec<String>) -> Result<()> {
        let raw = self.value(track)?;
        let name = raw.string("name");
        let strips: Vec<_> = raw.list("strips").map(|s| (s.old(), s.float("start"), s.float("end"), s.int("flag") & SELECTED != 0)).collect();
        let mut selected = strips.chunk_by(|a, b| a.3 == b.3).filter(|c| c[0].3);
        let Some(a) = selected.next() else { return Ok(()); };
        let (a, b) = if let Some(b) = selected.next() {
            if selected.next().is_some() {
                reports.push(format!("Too many clusters of strips selected in NLA Track ({name}): needs exactly 2 to be selected"));
                return Ok(());
            }
            (a, b)
        } else if strips.first().is_some_and(|s| s.3) && a.len() == 2 {
            a.split_at(1)
        } else {
            reports.push(format!("Too few clusters of strips selected in NLA Track ({name}): needs exactly 2 to be selected"));
            return Ok(());
        };
        let start_a = a[0].1;
        let start_b = b[0].1;
        let end_a = start_b + a.last().unwrap().2 - start_a;
        let end_b = start_a + b.last().unwrap().2 - start_b;
        if end_b > start_b {
            reports.push("Cannot swap selected strips because they will overlap each other in their new places".into());
            return Ok(());
        }
        if strips.iter().any(|&(_, start, end, selected)| !selected && ((start_b < end && end_a > start) || (start_a < end && end_b > start))) {
            reports.push("Cannot swap selected strips as they will not be able to fit in their new places".into());
            return Ok(());
        }
        self.writable(track)?;
        self.edit(|e| {
            let mut order = Vec::with_capacity(strips.len());
            for island in [a, b] {
                let delta = if island[0].0 == a[0].0 { start_b - start_a } else { start_a - start_b };
                for &(old, start, _, _) in island {
                    translate_strip(e, Key::data(track.owner(), old), delta)?;
                    order.push((start + delta, old));
                }
            }
            order.extend(strips.iter().filter_map(|&(old, start, _, select)| (!select).then_some((start, old))));
            order.sort_by(|a, b| a.0.total_cmp(&b.0));
            write_list(e, track.key, "strips", &order.into_iter().map(|(_, old)| old).collect::<Vec<_>>())
        })
    }

    pub fn nla_strip_sync_action_length(&mut self, strip: Handle) -> Result<()> {
        let raw = self.value(strip)?;
        if raw.int("type") != CLIP { return Ok(()); }
        let Some(action) = raw.follow("act") else { return Ok(()); };
        let slot = raw.int("action_slot_handle");
        let parsed = ba_blend::rig::action(action).ok_or_else(|| ShimError::invalid("invalid action"))?;
        let (first, last) = if action.int("flag") & (1 << 12) != 0 {
            (parsed.frame_start, parsed.frame_end)
        } else {
            parsed.layers.iter().flat_map(|l| &l.strips).flat_map(|s| &s.channelbags)
                .filter(|b| i64::from(b.slot_handle) == slot).flat_map(|b| &b.fcurves)
                .chain(parsed.fcurves.iter()).flat_map(|c| c.keyframes.iter().map(|k| k.frame))
                .fold(None::<(f32, f32)>, |range, f| Some(range.map_or((f, f), |(lo, hi)| (lo.min(f), hi.max(f)))))
                .unwrap_or((0., 0.))
        };
        let last = if last == first { first + 1. } else { last };
        let scale = raw.float("scale");
        let start = raw.float("start") + (first - raw.float("actstart")) * scale;
        let mapping = scale * raw.float("repeat");
        let end = if mapping.abs() <= f32::EPSILON { raw.float("end") } else { start + (last - first) * mapping };
        let neighbors = [raw.ptr("prev"), raw.ptr("next")];
        self.writable(strip)?;
        self.edit(|e| {
            for (field, value) in [("actstart", first), ("actend", last), ("start", start), ("end", end)] {
                e.floats(strip.key, field, &[value])?;
            }
            for (side, old) in neighbors.into_iter().enumerate() {
                if old == 0 { continue; }
                let mut neighbor = Key::data(strip.owner(), old);
                let n = e.value(neighbor)?;
                let low = n.float("start");
                let high = n.float("end");
                let limit = if side == 0 { start } else { end };
                let transition = n.int("type") == 1;
                let offset = if transition && side == 0 {
                    let value = if limit > low { limit } else { low + 1. };
                    e.floats(neighbor, "end", &[value])?;
                    (value - limit).max(0.).ceil()
                } else if transition {
                    let value = if limit < high { limit } else { high - 1. };
                    e.floats(neighbor, "start", &[value])?;
                    (limit - value).max(0.).ceil()
                } else if side == 0 { (high - limit).max(0.).ceil() }
                else { (limit - low).max(0.).ceil() };
                let offset = if side == 0 { -offset } else { offset };
                let field = if side == 0 { "prev" } else { "next" };
                while offset != 0. {
                    let n = e.value(neighbor)?;
                    let lo = n.float("start") + offset;
                    let hi = n.float("end") + offset;
                    let next = n.ptr(field);
                    e.floats(neighbor, "start", &[lo])?;
                    e.floats(neighbor, "end", &[hi])?;
                    if next == 0 { break; }
                    neighbor = Key::data(strip.owner(), next);
                }
            }
            Ok(())
        })
    }
}

impl NativeEngine {
    pub fn nla_strip_make_single_user(&mut self, strip: Handle, count_fake: bool) -> Result<()> {
        let raw = self.value(strip)?;
        if raw.int("type") != CLIP { return Ok(()); }
        let Some(action) = self.ptr(strip, "act")? else { return Ok(()); };
        let data = self.value(action)?;
        let users = self.get_json(action, "users")?.as_i64().ok_or_else(|| ShimError::invalid("Action user count"))?
            - i64::from(!count_fake && data.int("id.flag") & 512 != 0);
        if users <= 1 { return Ok(()); }
        self.writable(strip)?;
        let copy = self.copy_id(action)?;
        self.edit(|e| {
            action_users(e, action.old(), -1)?;
            action_users(e, copy.old(), 1)?;
            e.ptr(strip.key, "act", copy.old())
        })
    }

    pub fn nla_strip_apply_scale(&mut self, strip: Handle) -> Result<()> {
        let raw = self.value(strip)?;
        if raw.int("type") != CLIP { return Ok(()); }
        let Some(action) = self.ptr(strip, "act")? else { return Ok(()); };
        let action_data = self.value(action)?;
        if action_data.ptr("id.lib") != 0 || action_data.ptr("id.override_library") != 0 { return Ok(()); }
        let action_slot = raw.int("action_slot_handle");
        let start = raw.float("start");
        let end = raw.float("end");
        let scale = match raw.float("scale").abs() { 0. => 1., n => n };
        let reverse = raw.int("flag") & REVERSE != 0;
        let base = raw.float("actstart");
        let map_time = |time: f32| {
            let distance = scale * (time - base);
            if reverse { end - distance } else { start + distance }
        };
        let action_start = map_time(base);
        let action_end = map_time(raw.float("actend"));
        self.nla_strip_make_single_user(strip, true)?;
        let action = self.ptr(strip, "act")?.ok_or_else(|| ShimError::missing("NLA strip Action"))?;
        let bags = self.collection_items(action, "channelbags")?;
        let mut curves = Vec::new();
        if bags.is_empty() { curves = self.collection_items(action, "fcurves")?; }
        else {
            for bag in bags {
                if self.value(bag)?.int("slot_handle") == action_slot {
                    curves.extend(self.collection_items(bag, "fcurves")?);
                }
            }
        }
        for curve in curves {
            let raw = self.value(curve)?;
            if raw.ptr("bezt") == 0 { continue; }
            let decoded = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
            let mut rows: Vec<_> = decoded_keys(Some(raw), &decoded).enumerate().collect();
            for (_, key) in &mut rows {
                key.frame = map_time(key.frame);
                key.handle_left[0] = map_time(key.handle_left[0]);
                key.handle_right[0] = map_time(key.handle_right[0]);
                if reverse {
                    std::mem::swap(&mut key.handle_left, &mut key.handle_right);
                    std::mem::swap(&mut key.handle_left_type, &mut key.handle_right_type);
                    std::mem::swap(&mut key.f1, &mut key.f3);
                }
            }
            if reverse { rows.reverse(); }
            self.editor_write_keys(curve, &rows)?;
            self.editor_recalculate_handles(curve)?;
        }
        let data = self.value(action)?;
        let explicit_range = (data.int("flag") & (1 << 12) != 0).then(|| {
            [map_time(data.float("frame_start")), map_time(data.float("frame_end"))]
        });
        self.edit(|e| {
            e.floats(strip.key, "actstart", &[action_start])?;
            e.floats(strip.key, "actend", &[action_end])?;
            e.floats(strip.key, "scale", &[1.])?;
            if let Some([from,to]) = explicit_range {
                e.floats(action.key, "frame_start", &[from])?;
                e.floats(action.key, "frame_end", &[to])?;
            }
            Ok(())
        })
    }

    pub fn nla_strip_duplicate(&mut self, adt: Handle, from: Handle, strip: Handle, linked: bool) -> Result<()> {
        self.nla_strip_duplicate_at(adt, from, strip, linked).map(|_| ())
    }

    pub fn nla_strip_duplicate_at(&mut self, adt: Handle, from: Handle, strip: Handle, linked: bool) -> Result<(Handle, Handle)> {
        let source = self.value(strip)?;
        let flags = source.int("flag");
        if !linked && source.ptr("strips.first") != 0 {
            return Err(ShimError::unsupported(format!("linked=false for meta strip {:?}", source.string("name"))));
        }
        let name = strip_name(self.value(adt)?, source.string("name"));
        let start = source.float("start");
        let end = source.float("end");
        let next = self.ptr(from, "next")?;
        let track = match next.map(|h| self.value(h)).transpose()? {
            Some(raw) if raw.int("flag") & (1 << 4) != 0 => self.nla_track_new(adt, None)?,
            Some(raw) if !raw.list("strips").any(|s| start < s.float("end") && end > s.float("start")) => next.unwrap(),
            _ if next.is_none() => {
                let new = self.nla_track_new(adt, Some(from))?;
                let mut order = records(self.value(adt)?, "nla_tracks");
                order.rotate_right(1);
                self.edit(|e| write_list(e, adt.key, "nla_tracks", &order))?;
                new
            }
            _ => self.nla_track_new(adt, Some(from))?,
        };
        let action = self.ptr(strip, "act")?.map(|a| if linked { Ok(a) } else { self.copy_id(a) }).transpose()?;
        self.writable(track)?;
        let copy = self.edit(|e| {
            let copy = copy_strip(e, strip.key, action.map_or(0, Handle::old))?;
            e.string(copy, "name", &name)?;
            e.int(strip.key, "flag", flags & !(ACTIVE | SELECTED))?;
            let raw = e.value(track.key)?;
            let mut order = records(raw, "strips");
            let at = raw.list("strips").take_while(|s| s.float("start") <= start).count();
            order.insert(at, copy.old);
            write_list(e, track.key, "strips", &order)?;
            Ok(copy)
        })?;
        Ok((track, self.handle(copy)?))
    }

    pub fn nla_strip_move_frames(&mut self, track: Handle, strip: Handle, delta: f32) -> Result<()> {
        let original = self.value(strip)?;
        let start = original.float("start");
        let length = original.float("end") - start;
        let target = start + delta;
        let others: Vec<_> = self.value(track)?.list("strips").filter(|s| s.old() != strip.old())
            .map(|s| (s.old(), s.float("start"), s.float("end"))).collect();
        let fits = |x: f32| others.iter().all(|&(_, a, b)| x >= b || x + length <= a);
        let at = if fits(target) { target } else {
            others.iter().flat_map(|&(_, a, b)| [a - length,b]).filter(|&x| fits(x))
                .min_by(|a,b| (target-a).abs().total_cmp(&(target-b).abs())).unwrap_or(start)
        };
        let mut order: Vec<_> = others.iter().map(|&(old, _, _)| old).collect();
        order.insert(others.partition_point(|&(_, x, _)| x < at), strip.old());
        self.edit(|e| {
            translate_strip(e, strip.key, at - start)?;
            write_list(e, track.key, "strips", &order)
        })
    }

    pub fn nla_strip_split(&mut self, adt: Handle, track: Handle, strip: Handle, frame: f32) -> Result<()> {
        let raw = self.value(strip)?;
        let ty = raw.int("type");
        if ty == META {
            let children = records(raw, "strips");
            self.writable(track)?;
            return self.edit(|e| {
                let mut order = records(e.value(track.key)?, "strips");
                let at = order.iter().position(|&old| old == strip.old()).ok_or_else(|| ShimError::missing("meta strip on track"))?;
                order.splice(at..at + 1, children);
                write_list(e, track.key, "strips", &order)?;
                delete_strip_record(e, strip.key)
            });
        }
        if ty != CLIP { return Ok(()); }
        let start = raw.float("start");
        let end = raw.float("end");
        if start == end { return Ok(()); }
        let a = raw.float("actstart");
        let b = raw.float("actend");
        let flags = raw.int("flag");
        let scale = match raw.float("scale").abs() { 0. => 1., n => n };
        let (split, action_frame) = if frame > start && frame < end {
            (frame, if flags & REVERSE != 0 { (end + (a * scale - frame)) / scale } else { a + (frame - start) / scale })
        } else { (start + (end - start) / 2., a + (b - a) / 2.) };
        let action = raw.ptr("act");
        let name = strip_name(self.value(adt)?, raw.string("name"));
        self.writable(track)?;
        self.edit(|e| {
            let copy = copy_strip(e, strip.key, action)?;
            e.string(copy, "name", &name)?;
            e.floats(strip.key, "end", &[split])?;
            e.floats(copy, "start", &[split])?;
            if a < action_frame && action_frame < b {
                e.floats(strip.key, "actend", &[action_frame])?;
                e.floats(copy, "actstart", &[action_frame])?;
            }
            e.int(strip.key, "flag", flags & !SYNC_LENGTH)?;
            e.int(copy, "flag", flags & !(SYNC_LENGTH | ACTIVE))?;
            let mut order = records(e.value(track.key)?, "strips");
            let at = order.iter().position(|&old| old == strip.old()).ok_or_else(|| ShimError::missing("strip on track"))? + 1;
            order.insert(at, copy.old);
            write_list(e, track.key, "strips", &order)
        })
    }

    pub fn nla_snap_track(&mut self, adt: Handle, track: Handle, target: impl Fn(f32) -> f32) -> Result<()> {
        let originals: Vec<_> = self.value(track)?.list("strips").map(|s| {
            (s.old(), s.float("start"), s.float("end"), s.int("flag") & SELECTED != 0)
        }).collect();
        if originals.iter().all(|s| !s.3) { return Ok(()); }
        let mut remaining: Vec<_> = originals.iter().filter_map(|&(old,start,end,picked)| (!picked).then_some((old,start,end))).collect();
        let mut destinations = Vec::new();
        for island in originals.chunk_by(|a,b| a.3 == b.3).filter(|run| run[0].3) {
            let from = island[0].1;
            let to = target(from);
            let delta = to - from;
            let end = island.last().unwrap().2 + delta;
            let dest = if remaining.iter().any(|&(_,a,b)| to < b && end > a) {
                self.nla_track_new(adt, Some(track))?
            } else {
                remaining.extend(island.iter().map(|&(old,a,b,_)| (old,a + delta,b + delta)));
                track
            };
            destinations.push((island, dest, delta));
        }
        remaining.sort_by(|a,b| a.1.total_cmp(&b.1));
        let retained: Vec<_> = remaining.into_iter().map(|s| s.0).collect();
        self.writable(track)?;
        self.edit(|e| {
            for (island, dest, delta) in destinations {
                for &(old, _, _, _) in island {
                    translate_strip(e, Key::data(track.owner(), old), delta)?;
                }
                if dest != track {
                    let order: Vec<_> = island.iter().map(|s| s.0).collect();
                    write_list(e, dest.key, "strips", &order)?;
                }
            }
            write_list(e, track.key, "strips", &retained)
        })
    }

    pub fn nla_strip_group_selected(&mut self, adt: Handle, track: Handle) -> Result<()> {
        let raw = self.value(track)?;
        let originals: Vec<_> = raw.list("strips").map(|r| (r.old(), r.int("flag") & SELECTED != 0)).collect();
        if originals.iter().all(|item| !item.1) { return Ok(()); }
        let adt_raw = self.value(adt)?;
        let mut names: Vec<_> = adt_raw.list("nla_tracks").flat_map(|t| t.list("strips")).map(|s| s.string("name").to_owned()).collect();
        self.writable(track)?;
        self.edit(|e| {
            let mut next = Vec::with_capacity(originals.len());
            let mut iter = originals.chunk_by(|a,b| a.1 == b.1);
            for group in &mut iter {
                if !group[0].1 { next.extend(group.iter().map(|s| s.0)); continue; }
                let name = available_name("Meta", names.iter().map(String::as_str));
                let keys: Vec<_> = group.iter().map(|s| s.0).collect();
                let start = e.value(Key::data(track.owner(), keys[0]))?.float("start");
                let end = e.value(Key::data(track.owner(), *keys.last().unwrap()))?.float("end");
                let meta = e.add(track.owner(), "NlaStrip", 1)?;
                e.string(meta, "name", &name)?;
                names.push(name);
                e.int(meta, "type", META)?;
                e.int(meta, "flag", SELECTED)?;
                e.floats(meta, "start", &[start])?;
                e.floats(meta, "end", &[end])?;
                e.floats(meta, "repeat", &[1.])?;
                e.floats(meta, "scale", &[1.])?;
                write_list(e, meta, "strips", &keys)?;
                next.push(meta.old);
            }
            write_list(e, track.key, "strips", &next)
        })
    }
}

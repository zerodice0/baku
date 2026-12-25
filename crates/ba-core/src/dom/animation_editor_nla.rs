use super::*;

const ACTIVE: i64 = 1;
const SELECTED: i64 = 1 << 1;
const REVERSE: i64 = 1 << 11;
const SYNC_LENGTH: i64 = 1 << 9;
const CLIP: i64 = 0;
const META: i64 = 2;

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

    pub fn nla_strip_duplicate(&mut self, adt: Handle, from: Handle, strip: Handle, linked: bool) -> Result<()> {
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
            _ => self.nla_track_new(adt, Some(from))?,
        };
        let action = self.ptr(strip, "act")?.map(|a| if linked { Ok(a) } else { self.copy_id(a) }).transpose()?;
        self.writable(track)?;
        self.edit(|e| {
            let copy = copy_strip(e, strip.key, action.map_or(0, Handle::old))?;
            e.string(copy, "name", &name)?;
            e.int(strip.key, "flag", flags & !(ACTIVE | SELECTED))?;
            let raw = e.value(track.key)?;
            let mut order = records(raw, "strips");
            let at = raw.list("strips").take_while(|s| s.float("start") <= start).count();
            order.insert(at, copy.old);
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

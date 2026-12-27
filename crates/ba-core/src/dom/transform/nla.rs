use super::super::{Edit, Handle, Key, NativeEngine, Result};
use super::super::animation::author::{available_name, write_list};

const SELECTED: i64 = 2;
const PROTECTED: i64 = 16;
const LOCAL: i64 = 1 << 16;
const TRANSITION: i64 = 1;
const CLIP: i64 = 0;

#[derive(Clone, Copy)]
pub enum NlaTransform {
    Move { frames: f32, vertical: f32, track_step: f32, side: Option<(f32, bool)> },
    Scale { factor: f32, pivot: f32 },
    Unchanged,
}

struct Strip {
    key: Key,
    span: [f32; 2],
    kind: i64,
}

struct Track {
    key: Key,
    flag: i64,
    strips: Vec<Strip>,
}

struct Group {
    origin: usize,
    strips: std::ops::Range<usize>,
    track: usize,
    original: [f32; 2],
    mapped: [f32; 2],
}

fn overlaps(a: [f32; 2], b: [f32; 2]) -> bool {
    a[0] < b[1] - 1e-4 && b[0] < a[1] - 1e-4
}

fn translate(span: [f32; 2], delta: f32) -> [f32; 2] { span.map(|x| x + delta) }

fn time_offset(groups: &[Group], blockers: &[Vec<[f32; 2]>], left: bool) -> f32 {
    let mut total = 0.;
    loop {
        let mut step = 0_f32;
        for g in groups {
            let span = translate(g.mapped, total);
            for &[a, b] in &blockers[g.track] {
                if overlaps(span, [a, b]) {
                    step = if left { step.min(a - span[1]) } else { step.max(b - span[0]) };
                }
            }
        }
        if step.abs() <= 1e-4 || total + step == total { return total; }
        total += step;
    }
}

fn map_inside(x: f32, old: [f32; 2], next: [f32; 2]) -> f32 {
    if old[1] == old[0] { x + (next[0] - old[0]) }
    else { next[0] + (x - old[0]) / (old[1] - old[0]) * (next[1] - next[0]) }
}

fn write_span(e: &mut Edit<'_>, strip: Key, original: [f32; 2], mapped: [f32; 2]) -> Result<()> {
    if original == mapped { return Ok(()); }
    let raw = e.value(strip)?;
    let resized = ((original[1] - original[0]) - (mapped[1] - mapped[0])).abs() > f32::EPSILON;
    let duration = (raw.float("actend") - raw.float("actstart")) * raw.float("repeat");
    if resized && raw.int("type") == CLIP && duration > 0. {
        e.floats(strip, "scale", &[(mapped[1] - mapped[0]) / duration])?;
    }
    for child in raw.list("strips") {
        let span = [child.float("start"), child.float("end")];
        write_span(e, Key::data(strip.owner, child.old()), span, span.map(|x| map_inside(x, original, mapped)))?;
    }
    if original[0] != mapped[0] { e.floats(strip, "start", &[mapped[0]])?; }
    if original[1] != mapped[1] { e.floats(strip, "end", &[mapped[1]])?; }
    Ok(())
}

fn constrain(mut span: [f32; 2], original: [f32; 2], prev: Option<f32>, next: Option<f32>) -> [f32; 2] {
    for attempt in 0..=4 {
        let lo = prev.filter(|&x| span[0] < x);
        let hi = next.filter(|&x| span[1] > x);
        if lo.is_some() && hi.is_some() || attempt == 4 {
            span = prev.zip(next).map_or(original, |(a, b)| [a, b]);
            break;
        }
        span = match (lo, hi) {
            (Some(a), _) => translate(span, a - span[0]),
            (_, Some(b)) => translate(span, b - span[1]),
            _ => break,
        };
    }
    if span[0] < span[1] { span } else { original }
}

impl NativeEngine {
    pub fn transform_nla_tracks(&mut self, editable: &[(Handle, Handle)], change: NlaTransform) -> Result<bool> {
        let mut by_ad = Vec::<(Handle, Vec<Handle>)>::new();
        for &(ad, track) in editable {
            if let Some((_, tracks)) = by_ad.last_mut().filter(|(id, _)| *id == ad) { tracks.push(track); }
            else { by_ad.push((ad, vec![track])); }
        }
        self.transaction(|engine| {
            let mut affected = false;
            for (ad, tracks) in by_ad {
                affected |= engine.transform_nla_data(ad, &tracks, change)?;
            }
            Ok(affected)
        })
    }

    fn transform_nla_data(&mut self, ad: Handle, editable: &[Handle], change: NlaTransform) -> Result<bool> {
        let raw = self.value(ad)?;
        let owner = self.handle(Key::id(ad.owner()))?;
        let override_owner = self.value(owner)?.ptr("id.override_library") != 0;
        let mut tracks = Vec::new();
        let mut groups = Vec::new();
        let mut blockers = vec![Vec::new()];
        let side = match change { NlaTransform::Move { side, .. } => side, _ => None };
        let eligible = |x: f32| side.is_none_or(|(frame, right)| if right { x >= frame } else { x <= frame });
        for track in raw.list("nla_tracks") {
            let index = tracks.len() + 1;
            let active = editable.iter().any(|h| h.old() == track.old());
            let mut strips = Vec::new();
            let mut selected = Vec::new();
            for strip in track.list("strips") {
                strips.push(Strip { key: Key::data(ad.owner(), strip.old()), span: [strip.float("start"), strip.float("end")], kind: strip.int("type") });
                selected.push(active && strip.int("flag") & SELECTED != 0);
            }
            let mut fixed = Vec::new();
            let mut i = 0;
            while i < strips.len() {
                if !selected[i] {
                    if strips[i].kind != TRANSITION { fixed.push(strips[i].span); }
                    i += 1;
                    continue;
                }
                let first = i;
                i += 1;
                while i < strips.len() && selected[i] { i += 1; }
                let original = [strips[first].span[0], strips[i - 1].span[1]];
                if !original.into_iter().any(eligible) {
                    if strips[first..i].iter().any(|s| s.kind != TRANSITION) { fixed.push(original); }
                    continue;
                }
                let mut mapped = original.map(|x| if !eligible(x) { x } else {
                    match change {
                        NlaTransform::Move { frames, .. } => x + frames,
                        NlaTransform::Scale { factor, pivot } => pivot + (x - pivot) * factor,
                        NlaTransform::Unchanged => x,
                    }
                });
                if matches!(change, NlaTransform::Scale { .. }) || side.is_some() {
                    let prev = strips[..first].iter().rev().find(|s| s.kind != TRANSITION).map(|s| s.span[1]);
                    let next = strips[i..].iter().find(|s| s.kind != TRANSITION).map(|s| s.span[0]);
                    mapped = constrain(mapped, original, prev, next);
                }
                let target = match change {
                    NlaTransform::Move { vertical, track_step, .. } if vertical != 0. => {
                        let y = (index as f32 - 1.) * track_step;
                        let requested = ((y + vertical) as i32 / track_step as i32) as i64;
                        (index as i64 + (requested - (index as i64 - 1)).signum()) as usize
                    }
                    _ => index,
                };
                groups.push(Group { origin: index, strips: first..i, track: target, original, mapped });
            }
            tracks.push(Track { key: Key::data(ad.owner(), track.old()), flag: track.int("flag"), strips });
            blockers.push(fixed);
        }
        if groups.is_empty() { return Ok(false); }
        if matches!(change, NlaTransform::Unchanged) { return Ok(true); }
        blockers.push(Vec::new());
        let n = tracks.len();
        let first_local = tracks.iter().position(|t| t.flag & LOCAL != 0).map_or(n + 1, |i| i + 1);
        let can_place = |i: usize| {
            if i == 0 { !override_owner || first_local == 1 }
            else if i > n { true }
            else { tracks[i - 1].flag & PROTECTED == 0 && (!override_owner || i >= first_local) }
        };
        for g in &mut groups {
            if override_owner && g.track < first_local && first_local > 1 { g.track = g.origin; }
        }
        if matches!(change, NlaTransform::Move { side: None, .. }) {
            let low = usize::from(!groups.iter().any(|g| g.track == 0));
            let high = n + usize::from(groups.iter().any(|g| g.track == n + 1));
            let span = high.saturating_sub(low);
            let offset = (0..=span as isize).flat_map(|d| [d, -d]).find(|&d| groups.iter().all(|g| {
                let Some(i) = g.track.checked_add_signed(d) else { return false; };
                i >= low && i <= high && can_place(i) && !blockers[i].iter().any(|&b| overlaps(g.mapped, b))
            }));
            if let Some(offset) = offset {
                for g in &mut groups { g.track = g.track.checked_add_signed(offset).unwrap(); }
            } else {
                for g in &mut groups { if !can_place(g.track) { g.track = g.origin; } }
                let (left, right) = (time_offset(&groups, &blockers, true), time_offset(&groups, &blockers, false));
                let offset = if -left < right { left } else { right };
                for g in &mut groups { g.mapped = translate(g.mapped, offset); }
            }
        } else {
            for g in &mut groups { if !can_place(g.track) { g.track = g.origin; } }
        }
        if !groups.iter().any(|g| g.track != g.origin || g.mapped != g.original) { return Ok(true); }
        let active = groups.iter().rev().find(|g| g.track != g.origin).map(|g| g.track);
        let mut output = (0..n + 2).map(|_| Vec::new()).collect::<Vec<_>>();
        let mut sorted_groups = groups.iter().peekable();
        for (i, track) in tracks.iter().enumerate() {
            for (j, strip) in track.strips.iter().enumerate() {
                let g = sorted_groups.peek().filter(|g| g.origin == i + 1 && g.strips.contains(&j)).copied();
                let Some(g) = g else { output[i + 1].push((strip, strip.span)); continue; };
                output[g.track].push((strip, strip.span.map(|x| map_inside(x, g.original, g.mapped))));
                if j + 1 == g.strips.end { sorted_groups.next(); }
            }
        }
        for rows in &mut output {
            rows.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
            for i in 1..rows.len().saturating_sub(1) {
                if rows[i].0.kind == TRANSITION {
                    let span = [rows[i - 1].1[1], rows[i + 1].1[0]];
                    if span[1] > span[0] { rows[i].1 = span; }
                }
            }
        }
        let names = raw.list("nla_tracks").map(|t| t.string("name").to_owned()).collect::<Vec<_>>();
        self.writable(ad)?;
        self.edit(|e| {
            let mut order = Vec::new();
            let mut names = names;
            for (i, rows) in output.into_iter().enumerate() {
                let original = i.checked_sub(1).and_then(|i| tracks.get(i));
                let key = if let Some(track) = original { track.key }
                else if rows.is_empty() { continue; }
                else {
                    let track = e.add(ad.owner(), "NlaTrack", 1)?;
                    let name = available_name("NlaTrack", names.iter().map(String::as_str));
                    e.string(track, "name", &name)?;
                    names.push(name);
                    e.int(track, "flag", LOCAL | SELECTED)?;
                    track
                };
                order.push(key.old);
                if let Some(active) = active {
                    let flag = original.map_or(LOCAL | SELECTED, |track| track.flag);
                    let next = (flag & !1) | i64::from(i == active);
                    if next != flag { e.int(key, "flag", next)?; }
                }
                for (strip, span) in &rows { write_span(e, strip.key, strip.span, *span)?; }
                if original.is_none_or(|track| !track.strips.iter().map(|s| s.key).eq(rows.iter().map(|(s, _)| s.key))) {
                    let strips = rows.into_iter().map(|(s, _)| s.key.old).collect::<Vec<_>>();
                    write_list(e, key, "strips", &strips)?;
                }
            }
            if order.len() != tracks.len() { write_list(e, ad.key, "nla_tracks", &order)?; }
            Ok(())
        })?;
        Ok(true)
    }
}

use super::*;
use std::collections::BTreeMap;

pub(super) const TYPE: &str = "GreasePencilTimeModifierData";

#[derive(Clone, Copy)]
struct Range(i64, i64);
impl Range {
    fn duration(self) -> i64 {
        (self.1 + 1 - self.0).max(0)
    }
    fn keys(self, keys: &[gp::Frame]) -> &[gp::Frame] {
        let start = keys
            .partition_point(|f| i64::from(f.number) <= self.0)
            .saturating_sub(1);
        let end = keys.partition_point(|f| i64::from(f.number) <= self.1);
        &keys[start.min(end)..end]
    }
}
struct Mapping {
    offset: f32,
    scale: f32,
    current: i32,
    looped: bool,
}
impl Mapping {
    fn local(&self) -> f32 {
        self.current as f32 * self.scale + self.offset
    }
    fn scene(&self, local: i64) -> i32 {
        ((local as f32 - self.offset) / self.scale).ceil() as i32
    }
    fn repetitions(&self, start: i64, duration: i64) -> std::ops::Range<i64> {
        if !self.looped {
            return 0..1;
        }
        if duration == 0 {
            return 0..0;
        }
        let rep = |t: f32| ((t - start as f32) / duration as f32).floor() as i64;
        rep(self.local().floor())..rep(self.local().ceil()).saturating_add(1)
    }
}
#[derive(Clone, Copy)]
struct Part<'a> {
    range: Range,
    source: &'a [gp::Frame],
    reverse: bool,
    offset: i64,
    repeats: i64,
    stride: i64,
}
fn remap(keys: &[gp::Frame], md: Value<'_>, scene: Range, current: i32) -> Result<Vec<gp::Frame>> {
    let scale = md.float("frame_scale");
    if !scale.is_finite() || scale <= 0. {
        return Err(crate::dom::ShimError::invalid("invalid Time scale"));
    }
    let flags = md.int("flag");
    let mapping = Mapping {
        offset: md.int("offset") as f32,
        scale,
        current,
        looped: flags & 1 != 0,
    };
    let custom = if flags & 2 != 0 {
        Range(md.int("sfra"), md.int("efra"))
    } else {
        scene
    };
    let mode = md.int("mode");
    let start = match mode {
        2 => mapping.local().floor() as i64,
        4 => scene.0,
        _ => custom.0,
    };
    let mut duration = 0;
    let mut parts = Vec::new();
    let mut push = |range: Range, source, reverse, offset, repeats, stride| {
        let source: &[gp::Frame] = source;
        if !source.is_empty() && repeats > 0 {
            parts.push(Part {
                range,
                source,
                reverse,
                offset,
                repeats,
                stride,
            });
        }
    };
    match mode {
        0 | 1 => {
            duration = custom.duration();
            push(custom, custom.keys(keys), mode == 1, 0, 1, 0);
        }
        2 => {
            let fixed = Range(md.int("offset"), md.int("offset"));
            push(fixed, fixed.keys(keys), false, 0, 1, 0);
        }
        3 => {
            let turn = custom.duration().saturating_sub(1);
            duration = 2 * turn;
            let subset = custom.keys(keys);
            push(custom, subset, false, 0, 1, 0);
            push(custom, subset, true, turn, 1, 0);
        }
        4 => {
            for s in md
                .array("segments_array")
                .take(md.int("segments_num").clamp(0, gp::MAX_RECORDS as i64) as usize)
            {
                let a = s.int("segment_start");
                let b = s.int("segment_end");
                let r = Range(a.min(b), a.max(b));
                let n = s.int("segment_repeat").max(0);
                let len = r.duration();
                let turn = len - 1;
                let stride = match s.int("segment_mode") {
                    0 => {
                        push(r, keys, false, duration, n, len);
                        len
                    }
                    1 => {
                        push(r, keys, true, duration, n, len);
                        len
                    }
                    2 => {
                        push(Range(r.0, r.1 - 1), keys, false, duration, n, 2 * turn);
                        push(
                            Range(r.0 + 1, r.1),
                            keys,
                            true,
                            duration + turn,
                            n,
                            2 * turn,
                        );
                        2 * turn
                    }
                    _ => return Err(crate::dom::ShimError::invalid("invalid Time segment mode")),
                };
                duration = duration
                    .checked_add(
                        stride
                            .checked_mul(n)
                            .ok_or_else(|| crate::dom::ShimError::range("Time segment length"))?,
                    )
                    .ok_or_else(|| crate::dom::ShimError::range("Time chain length"))?;
            }
        }
        _ => return Err(crate::dom::ShimError::invalid("invalid Time mode")),
    }
    let reps = if mode == 2 {
        0..1
    } else {
        mapping.repetitions(start, duration)
    };
    let count = reps.end.saturating_sub(reps.start);
    let effort = parts.iter().fold(0i64, |sum, p| {
        sum.saturating_add(p.repeats.saturating_mul(p.source.len() as i64))
    });
    if count.saturating_mul(effort) > gp::MAX_POINTS as i64 {
        return Err(crate::dom::ShimError::range("Time generated key budget"));
    }
    let mut out = BTreeMap::<i32, ((i64, usize, i64, bool), gp::Frame)>::new();
    for cycle in reps {
        for (i, p) in parts.iter().enumerate() {
            // Chain ping and pong are inserted alternately, rather than once
            // for all repetitions; carry the actual insertion order on ties.
            let paired =
                mode == 4 && p.stride != p.range.duration() && p.stride == 2 * p.range.duration();
            let part_index = if paired && p.reverse && i > 0 {
                i - 1
            } else {
                i
            };
            for repeat in 0..p.repeats {
                let rank = (cycle, part_index, repeat, p.reverse);
                let local = start
                    .saturating_add(cycle.saturating_mul(duration))
                    .saturating_add(p.offset)
                    .saturating_add(repeat.saturating_mul(p.stride));
                let mut insert = |t, mut f: gp::Frame| {
                    f.number = mapping.scene(t);
                    if out
                        .get(&f.number)
                        .is_none_or(|(previous, _)| *previous <= rank)
                    {
                        out.insert(f.number, (rank, f));
                    }
                };
                if p.reverse {
                    for (j, f) in p.source.iter().copied().enumerate().rev() {
                        let end = p
                            .source
                            .get(j + 1)
                            .map_or(p.range.1 + 1, |f| i64::from(f.number).min(p.range.1 + 1));
                        if end < p.range.0 {
                            break;
                        }
                        insert(local.saturating_add(p.range.1 + 1 - end), f);
                    }
                } else {
                    for f in p.source.iter().copied() {
                        let key = i64::from(f.number).max(p.range.0);
                        if key > p.range.1 {
                            break;
                        }
                        insert(local.saturating_add(key - p.range.0), f);
                    }
                }
            }
        }
    }
    if out.len() > gp::MAX_RECORDS {
        return Err(crate::dom::ShimError::range("Time key count"));
    }
    Ok(out.into_values().map(|(_, f)| f).collect())
}

#[derive(Clone, Copy)]
pub(super) struct FrameContext {
    pub key: Option<gp::Frame>,
    pub next: Option<i32>,
    pub previous: Option<gp::Frame>,
}
impl FrameContext {
    fn at(keys: &[gp::Frame], frame: i32) -> Self {
        let end = keys.partition_point(|f| f.number <= frame);
        let key = end.checked_sub(1).map(|i| keys[i]).filter(|f| f.index >= 0);
        let previous = end.checked_sub(2).map(|i| keys[i]).filter(|f| f.index >= 0);
        Self {
            key,
            next: keys.get(end).map(|f| f.number),
            previous,
        }
    }
    fn raw(layer: Value<'_>, frame: i32) -> Self {
        let mut key = None;
        let mut previous = None;
        let mut next = None;
        for f in gp::frames(layer) {
            if f.number > frame {
                next = Some(f.number);
                break;
            }
            previous = key;
            key = (f.index >= 0).then_some(f);
        }
        Self {
            key,
            next,
            previous,
        }
    }
}
pub(super) struct Timeline {
    pub original: FrameContext,
    pub changes: Vec<(u64, FrameContext)>,
}
impl Timeline {
    pub fn finish(&self) -> FrameContext {
        self.changes.last().map_or(self.original, |(_, t)| *t)
    }
    pub fn unmodified(layer: Value<'_>, frame: i32) -> Self {
        Self {
            original: FrameContext::raw(layer, frame),
            changes: Vec::new(),
        }
    }
}
pub(super) fn frame_at(
    layer: Value<'_>,
    data: Value<'_>,
    index: usize,
    mods: &[Value<'_>],
    scene: Value<'_>,
    frame: i32,
    mut warn: impl FnMut(Value<'_>, &str),
) -> Timeline {
    let mut timeline = None;
    let mut result = Timeline::unmodified(layer, frame);
    for &md in mods
        .iter()
        .filter(|&&m| m.ty() == TYPE && modifiers::allow_layer(m, layer, data, index))
    {
        let keys = timeline.get_or_insert_with(|| gp::frames(layer).collect::<Vec<_>>());
        match remap(
            keys,
            md,
            Range(scene.int("r.sfra"), scene.int("r.efra")),
            frame,
        ) {
            Ok(remapped) => {
                result
                    .changes
                    .push((md.old(), FrameContext::at(&remapped, frame)));
                *keys = remapped;
            }
            Err(err) => warn(md, &format!("Time: {err}")),
        }
    }
    result
}

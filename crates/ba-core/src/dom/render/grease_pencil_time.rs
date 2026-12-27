use super::*;
use crate::dom::ShimError;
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
/// Track whether each prefix modifier operated on the drawing that survives the Time stack.
pub(crate) fn node_input_modifier_layers(
    file:&ba_blend::Blend<'_>,object:Value<'_>,mods:&[Value<'_>],frame:i32,
)->crate::dom::Result<std::collections::HashMap<u64,std::collections::HashSet<u64>>>{
    let data=object.follow("data").ok_or_else(||ShimError::missing("Grease Pencil time input"))?;
    let root=data.follow("root_group_ptr").ok_or_else(||ShimError::missing("Grease Pencil layer tree"))?;
    let scene=file.ids("GLOB").next().and_then(|v|v.follow("curscene")).or_else(||file.ids("SC").next())
        .ok_or_else(||ShimError::missing("Grease Pencil time scene"))?;
    let mut layers=mods.iter().filter(|m|m.ty()!=TYPE)
        .map(|m|(m.old(),std::collections::HashSet::new())).collect::<std::collections::HashMap<_,_>>();
    for (i,layer) in gp::nodes(root).into_iter().filter(|l|l.ty()==gp::LAYER).enumerate(){
        let mut failed=None;
        let timeline=frame_at(layer,data,i,mods,scene,frame,|_,detail|failed=Some(ShimError::unsupported(detail)));
        if let Some(error)=failed{return Err(error);}
        let last=timeline.finish().key.map(|f|f.index);
        if last.is_none(){continue;}
        let mut stage=timeline.original.key.map(|f|f.index);
        let mut changes=timeline.changes.iter().peekable();
        for &m in mods{
            if m.ty()==TYPE{
                if let Some((_,time))=changes.next_if(|&(id,_)|*id==m.old()){stage=time.key.map(|f|f.index);}
            }else if stage==last{
                layers.get_mut(&m.old()).unwrap().insert(layer.old());
            }
        }
    }
    Ok(layers)
}

pub(crate) fn evaluated_keys(file:&ba_blend::Blend<'_>,object:Value<'_>,layer:Value<'_>,
                             index:usize,frame:i32,node_input:bool)->Result<Vec<gp::Frame>>{
    let mut keys=gp::frames(layer).collect::<Vec<_>>();
    let mods=object.list("modifiers").filter(|m|m.int("modifier.mode")&1!=0)
        .take_while(|m|!node_input || m.ty()!="NodesModifierData" || m.ptr("node_group")==0)
        .filter(|m|m.ty()==TYPE);
    let data=object.follow("data").ok_or_else(||ShimError::missing("Grease Pencil time input"))?;
    let mut mods=mods.filter(|m|modifiers::allow_layer(*m,layer,data,index)).peekable();
    if mods.peek().is_none(){return Ok(keys);}
    let scene=file.ids("GLOB").next().and_then(|v|v.follow("curscene")).or_else(||file.ids("SC").next())
        .ok_or_else(||ShimError::missing("Grease Pencil time scene"))?;
    let range=Range(scene.int("r.sfra"),scene.int("r.efra"));
    for m in mods{keys=remap(&keys,m,range,frame)?;}
    Ok(keys)
}

/// Geometry Nodes reads the drawing from the input timeline at the evaluated frame.
pub(crate) fn node_input_frame(file:&ba_blend::Blend<'_>,object:Value<'_>,layer:Value<'_>,index:usize,frame:i32,mode:i64) -> crate::dom::Result<Option<gp::Frame>> {
    let mods=object.list("modifiers").filter(|m|m.int("modifier.mode")&mode!=0)
        .take_while(|m|m.ty()!="NodesModifierData" || m.ptr("node_group")==0)
        .filter(|m|m.ty()==TYPE).collect::<Vec<_>>();
    if mods.is_empty(){return Ok(gp::frame_at(layer,frame));}
    let data=object.follow("data").ok_or_else(||ShimError::missing("Grease Pencil time input"))?;
    let scene=file.ids("GLOB").next().and_then(|v|v.follow("curscene")).or_else(||file.ids("SC").next())
        .ok_or_else(||ShimError::missing("Grease Pencil time scene"))?;
    let mut failed=None;
    let time=frame_at(layer,data,index,&mods,scene,frame,|_,detail|failed=Some(ShimError::unsupported(detail)));
    if let Some(err)=failed{return Err(err);}
    Ok(time.finish().key)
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

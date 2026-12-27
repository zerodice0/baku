use super::*;
use crate::dom::apimesh::animation::{flip_side, pose_path};
use std::collections::{HashMap, HashSet};

pub enum KeyframeOffset { Start, End, Relative, None }
pub enum KeyframeValueOffset { Left, Right, Current, Cursor(f32), None }
pub enum KeyframeMerge { Mix, All, ChannelRange, GlobalRange }

pub struct KeyframePaste {
    pub frame: i32,
    pub subframe: f32,
    pub time: KeyframeOffset,
    pub value: KeyframeValueOffset,
    pub merge: KeyframeMerge,
    pub flip: bool,
    pub selected_channels: bool,
    pub respect_slots: bool,
}

pub(crate) struct KeyframeClipboard {
    channels: Vec<CopiedChannel>,
    range: [f32; 2],
    frame: i32,
}

struct CopiedChannel {
    channel: Channel,
    keys: Vec<KeyData>,
}

struct Channel {
    path: String,
    slot: Option<(String, bool)>,
    index: i64,
}

impl Channel {
    fn slot_name(&self) -> Option<&str> { self.slot.as_ref().map(|(name, _)| name.as_str()) }
}

fn describe(e: &NativeEngine, curves: &[Handle]) -> Result<Vec<Channel>> {
    let mut owners = HashSet::new();
    let mut memberships = HashMap::new();
    for &curve in curves {
        if !owners.insert(curve.owner()) { continue; }
        let action = e.handle(Key::id(curve.owner()))?;
        let raw = e.value(action)?;
        if raw.ty() != "bAction" { continue; }
        let field = slot_name_field(raw.file());
        let slots: HashMap<_, _> = raw.pointers("slot_array").filter_map(|p| raw.get(p))
            .map(|s| {
                let flag = if s.field("slot_flags").is_some() { "slot_flags" } else { "flag" };
                (s.int("handle"), (s.string(field), s.int(flag) & 2 != 0))
            }).collect();
        for bag in e.collection_items(action, "channelbags")? {
            let bag = e.value(bag)?;
            if let Some(&slot) = slots.get(&bag.int("slot_handle")) {
                for old in bag.pointers("fcurve_array") { memberships.insert((curve.owner(), old), slot); }
            }
        }
    }
    curves.iter().map(|&curve| {
        let v = e.value(curve)?;
        Ok(Channel {
            path: v.string(fcurve_path_field(v.file())?).into(),
            slot: memberships.get(&(curve.owner(), curve.old())).map(|&(name, selected)| (name.to_owned(), selected)),
            index: v.int("array_index"),
        })
    }).collect()
}

fn flipped_path(path: &str) -> Option<String> {
    let (bone, suffix) = pose_path(path)?;
    Some(format!("pose.bones[{}]{suffix}", serde_json::to_string(&flip_side(&bone)).ok()?))
}

fn mirror_value(channel: &Channel) -> bool {
    let Some((_, property)) = pose_path(&channel.path) else { return false; };
    matches!((property, channel.index), (".location", 0) | (".rotation_euler", 1 | 2) | (".rotation_quaternion" | ".rotation_axis_angle", 2 | 3))
}

fn leaf(path: &str) -> (&str, usize) {
    let mut quote = false;
    let mut escaped = false;
    let mut depth = 0;
    let mut start = 0;
    let mut components = 1;
    for (i, c) in path.char_indices() {
        if escaped { escaped = false; continue; }
        if quote && c == '\\' { escaped = true; continue; }
        if c == '"' { quote = !quote; continue; }
        if quote { continue; }
        match c {
            '[' => {
                if depth == 0 {
                    components += 1;
                    if path.as_bytes().get(i + 1) == Some(&b'"') { start = i; }
                }
                depth += 1;
            }
            ']' => depth -= 1,
            '.' if depth == 0 => { start = i+1; components += 1; }
            _ => {}
        }
    }
    (&path[start..], components)
}

fn channel_matches(a: &Channel, b: &Channel, same_index: bool, to_single: bool, flip: bool, pass: u8) -> bool {
    if same_index && a.index != b.index { return false; }
    match pass {
        0 if to_single => true,
        0 if flip && pose_path(&a.path).is_some() => flipped_path(&a.path).as_deref() == Some(b.path.as_str()),
        0 => !a.path.is_empty() && a.path == b.path,
        1 | 2 => {
            let (a, count_a) = leaf(&a.path);
            let (b, count_b) = leaf(&b.path);
            !a.is_empty() && a == b && (pass == 2 || count_a == count_b)
        }
        _ => true,
    }
}

fn remap_key(key: &mut KeyData, reversed: bool, remap: impl Fn(f32) -> f32) {
    key.frame = remap(key.frame);
    key.handle_left[0] = remap(key.handle_left[0]);
    key.handle_right[0] = remap(key.handle_right[0]);
    if reversed {
        std::mem::swap(&mut key.handle_left, &mut key.handle_right);
        std::mem::swap(&mut key.handle_left_type, &mut key.handle_right_type);
        std::mem::swap(&mut key.f1, &mut key.f3);
    }
}

impl NativeEngine {
    pub fn editor_copy_keyframes(&mut self, curves: &[Handle], frame: i32, times: impl Fn(Handle) -> NlaEditTime) -> Result<bool> {
        let channels = describe(self, curves)?;
        let mut range = [f32::INFINITY, f32::NEG_INFINITY];
        let mut copied = Vec::new();
        for (&curve, channel) in curves.iter().zip(channels) {
            let raw = self.value(curve)?;
            let Some(data) = ba_blend::rig::driver_curve(raw) else { continue; };
            let time = times(curve);
            let mut keys: Vec<_> = decoded_keys(Some(raw), &data).filter(|k| k.f2 & 1 != 0).map(|mut key| {
                remap_key(&mut key, time.reversed(), |x| time.scene(x));
                key
            }).collect();
            if time.reversed() { keys.reverse(); }
            if let (Some(first), Some(last)) = (keys.first(), keys.last()) {
                range[0] = range[0].min(first.frame);
                range[1] = range[1].max(last.frame);
                copied.push(CopiedChannel { channel, keys });
            }
        }
        let present = !copied.is_empty();
        self.editor_clipboard.keys = present.then(|| std::sync::Arc::new(KeyframeClipboard { channels: copied, range, frame }));
        Ok(present)
    }

    pub fn editor_paste_keyframes(&mut self, curves: &[Handle], options: KeyframePaste, times: impl Fn(Handle) -> NlaEditTime) -> Result<()> {
        let buffer = self.editor_clipboard.keys.clone().ok_or_else(|| ShimError::value("No data in the internal clipboard to paste"))?;
        if curves.is_empty() { return Err(ShimError::value("No selected F-Curves to paste into")); }
        let first = buffer.range[0];
        let last = buffer.range[1];
        let frame = options.frame as f32;
        let offset = match options.time {
            KeyframeOffset::Start => frame-first,
            KeyframeOffset::End => frame-last,
            KeyframeOffset::Relative => frame-buffer.frame as f32,
            KeyframeOffset::None => 0.,
        };
        let channels = describe(self, curves)?;
        let source_single = buffer.channels.len() == 1;
        let target_single = channels.len() == 1;
        let slot_selected = options.respect_slots && channels.iter().any(|c| c.slot.as_ref().is_some_and(|s| s.1));
        let slot_names = buffer.channels.iter().map(|c| c.channel.slot_name()).collect::<HashSet<_>>();
        if source_single && target_single {
            if self.value(curves[0])?.ptr("bezt") == 0 {
                return Err(ShimError::value("No selected F-Curves to paste into"));
            }
            return self.editor_apply_pasted_keys(curves[0], &buffer.channels[0], [first,last], offset, &options, false, times(curves[0]));
        }
        let by_name = if options.selected_channels { !target_single && slot_names.len() > 1 }
            else { !slot_selected || slot_names.len() > 1 };
        for pass in 0..4 {
            let mut matched = false;
            for (&curve, target) in curves.iter().zip(&channels) {
                if !options.selected_channels && slot_selected && !target.slot.as_ref().is_some_and(|s| s.1) { continue; }
                if self.value(curve)?.ptr("fpt") != 0 { continue; }
                let src = buffer.channels.iter().find(|src| {
                    (!by_name || src.channel.slot_name() == target.slot_name()) &&
                        channel_matches(&src.channel, target, !source_single, target_single, options.flip, pass)
                });
                if let Some(src) = src {
                    self.editor_apply_pasted_keys(curve, src, [first,last], offset, &options, options.flip, times(curve))?;
                    matched = true;
                }
            }
            if matched { break; }
        }
        Ok(())
    }

    fn editor_apply_pasted_keys(&mut self, curve: Handle, copied: &CopiedChannel, range: [f32; 2], dx: f32, options: &KeyframePaste, flip: bool, time: NlaEditTime) -> Result<()> {
        let raw = self.value(curve)?;
        let data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let current = time.action(options.frame as f32 + options.subframe);
        let first = copied.keys[0];
        let last = *copied.keys.last().expect("nonempty clipboard channel");
        let dy = match options.value {
            KeyframeValueOffset::None => 0.,
            KeyframeValueOffset::Cursor(y) => y-first.value,
            KeyframeValueOffset::Current => ba_anim::fcurve::evaluate(&data, current).map_err(|e| ShimError::value(e.to_string()))?-first.value,
            KeyframeValueOffset::Left | KeyframeValueOffset::Right => {
                if data.keyframes.is_empty() { return Err(ShimError::value("value_offset requires a destination keyframe")); }
                let at = data.keyframes.partition_point(|key| key.frame < current);
                match options.value {
                    KeyframeValueOffset::Left => data.keyframes[at.saturating_sub(1)].value-first.value,
                    _ => data.keyframes[at.min(data.keyframes.len()-1)].value-last.value,
                }
            }
        };
        let keep = |frame: f32| {
            let frame = time.scene(frame);
            match options.merge {
                KeyframeMerge::Mix => true,
                KeyframeMerge::All => false,
                KeyframeMerge::ChannelRange => frame <= first.frame+dx || frame >= last.frame+dx,
                KeyframeMerge::GlobalRange => frame <= range[0]+dx || frame >= range[1]+dx,
            }
        };
        let mut old = decoded_keys(Some(raw), &data).enumerate().filter(|(_, k)| keep(k.frame)).peekable();
        let mut rows = Vec::with_capacity(data.keyframes.len() + copied.keys.len());
        let mut active = -1;
        let sign = if flip && mirror_value(&copied.channel) { -1. } else { 1. };
        for i in 0..copied.keys.len() {
            let mut key = copied.keys[if time.reversed() { copied.keys.len() - 1 - i } else { i }];
            remap_key(&mut key, time.reversed(), |x| time.action(x + dx));
            key.value = key.value*sign+dy;
            key.handle_left[1] = key.handle_left[1]*sign+dy;
            key.handle_right[1] = key.handle_right[1]*sign+dy;
            key.f1 |= 1;
            key.f2 |= 1;
            key.f3 |= 1;
            while old.peek().is_some_and(|(_, old)| old.frame + 0.01 < key.frame) {
                let (i, mut old) = old.next().unwrap();
                old.f1 &= !1;
                old.f2 &= !1;
                old.f3 &= !1;
                rows.push((Some(i), old));
            }
            if old.peek().is_some_and(|(_, old)| (old.frame-key.frame).abs() < 0.01) { old.next(); }
            active = rows.len() as i64;
            rows.push((None,key));
        }
        rows.extend(old.map(|(i,mut k)| { k.f1 &= !1; k.f2 &= !1; k.f3 &= !1; (Some(i),k) }));
        self.editor_store_keys(curve, rows.into_iter(), active)?;
        self.editor_recalculate_handles(curve)
    }
}

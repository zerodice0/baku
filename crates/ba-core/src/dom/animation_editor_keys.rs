use super::*;

const KEY_TIME_EPSILON: f32 = 0.01;

#[derive(Clone, Copy)]
pub enum KeySegmentEdit {
    Breakdown { factor: f32 },
    Ease { factor: f32, sharpness: f32 },
    ScaleFromNeighbor { factor: f32, from_left: bool },
    BlendOffset { factor: f32 },
    BlendToDefault { factor: f32, value: f32 },
    BlendToEase { factor: f32 },
    BlendToNeighbor { factor: f32 },
    Shear { factor: f32, from_left: bool },
}

impl KeySegmentEdit {
    fn value(self, key: KeyData, left: KeyData, right: KeyData, first: f32, last: f32) -> f32 {
        let lerp = |a, b, t| a * (1. - t) + b * t;
        match self {
            Self::Breakdown { factor } => lerp(left.value, right.value, (factor + 1.) * 0.5),
            Self::ScaleFromNeighbor { factor, from_left } => {
                lerp(if from_left { left.value } else { right.value }, key.value, factor)
            }
            Self::BlendOffset { factor } => {
                key.value + (if factor > 0. { right.value-last } else { left.value-first }) * factor.abs()
            }
            Self::BlendToDefault { factor, value } => lerp(key.value,value,factor),
            Self::BlendToNeighbor { factor } => {
                lerp(key.value,if factor < 0. { left.value } else { right.value },factor.abs())
            }
            Self::BlendToEase { factor } => {
                let span = right.frame-left.frame;
                if span.abs() <= f32::EPSILON { return key.value; }
                let shift = if factor > 0. { -1. } else { 0. };
                let x = (key.frame-left.frame)/span-shift;
                let a = x*x*x;
                let t = 2.-x;
                let b = t*t*t;
                lerp(key.value,left.value+(right.value-left.value)*(2.*a/(a+b)+shift),factor.abs())
            }
            Self::Shear { factor, from_left } => {
                let span = right.frame-left.frame;
                if span.abs() <= f32::EPSILON { return key.value; }
                let x = if from_left { key.frame-left.frame } else { right.frame-key.frame };
                key.value + (right.value-left.value)*(x/span)*factor
            }
            Self::Ease { factor, sharpness } => {
                let span = right.frame - left.frame;
                if span.abs() <= f32::EPSILON { return key.value; }
                let sigmoid = |x: f32| {
                    let x = (x + factor) * sharpness;
                    (x / (1. + x * x).sqrt() + 1.) * 0.5
                };
                let start = sigmoid(-1.);
                let end = sigmoid(1.);
                let y = sigmoid((key.frame - left.frame) / span * 2. - 1.);
                left.value + (right.value - left.value) * (y - start) / (end - start)
            }
        }
    }
}

fn key_selected(raw: Value<'_>) -> bool {
    (raw.int("f1") | raw.int("f2") | raw.int("f3")) & 1 != 0
}

fn get_vec2(key: KeyData) -> [f32; 2] { [key.frame, key.value] }

fn subdivide(prev: &mut KeyData, key: &mut KeyData, next: &mut KeyData, smoothing: bool) {
    if prev.interpolation != 2 || key.interpolation != 2 { return; }
    let auto = |k: &KeyData| matches!(k.handle_left_type, 1 | 4) && matches!(k.handle_right_type, 1 | 4);
    let prev_auto = auto(prev) || prev.handle_right_type == 2;
    let next_auto = auto(next) || next.handle_left_type == 2;
    if prev_auto && next_auto { return; }
    let start = get_vec2(*prev);
    let end = get_vec2(*next);
    if !(start[0] < key.frame && key.frame < end[0]) { return; }
    let limit = |point: [f32; 2], handle: [f32; 2]| {
        let dx = (point[0] - handle[0]).abs();
        let span = end[0] - start[0];
        if dx > span { std::array::from_fn(|i| point[i] + (handle[i] - point[i]) * span / dx) } else { handle }
    };
    let a = limit(start, prev.handle_right);
    let b = limit(end, next.handle_left);
    let lerp = |a: [f32; 2], b: [f32; 2], t: f32| [a[0]+(b[0]-a[0])*t, a[1]+(b[1]-a[1])*t];
    let levels = |t| {
        let p = lerp(start, a, t);
        let q = lerp(a, b, t);
        let r = lerp(b, end, t);
        let left = lerp(p, q, t);
        let right = lerp(q, r, t);
        (p, left, lerp(left, right, t), right, r)
    };
    let mut lo = 0.;
    let mut hi = 1.;
    for _ in 0..24 {
        let mid = (lo + hi) * 0.5;
        if levels(mid).2[0] < key.frame { lo = mid; } else { hi = mid; }
    }
    let (p, left, c, right, r) = levels((lo + hi) * 0.5);
    prev.handle_right = p;
    next.handle_left = r;
    let delta = [key.frame - c[0], key.value - c[1]];
    key.handle_left = std::array::from_fn(|i| left[i]+delta[i]);
    key.handle_right = std::array::from_fn(|i| right[i]+delta[i]);
    if !((prev_auto || next_auto) && smoothing
        && (key.frame - key.handle_left[0] - (key.frame - start[0]) / 3.).abs() < 0.001)
    {
        key.handle_left_type = 3;
        key.handle_right_type = 3;
    }
}

#[derive(Clone, Copy)]
pub enum KeyValueEdit {
    Smooth,
    MatchSlope(f32),
    TimeOffset(f32),
    ScaleAverage(f32),
    PushPull(f32),
}

fn move_value(key: &mut KeyData, value: f32) {
    let delta = value - key.value;
    key.value = value;
    key.handle_left[1] += delta;
    key.handle_right[1] += delta;
}

fn evaluate_curve(data: &ba_blend::rig::FCurve, frame: f32) -> Result<f32> {
    ba_anim::fcurve::evaluate(data, frame).map_err(|error| ShimError::value(error.to_string()))
}

impl NativeEngine {
    pub fn editor_fcurve_any_sample(&self, curve: Handle, times: impl Iterator<Item = f32>, mut matched: impl FnMut(f32, f32) -> bool) -> Result<bool> {
        let data = ba_blend::rig::driver_curve(self.value(curve)?).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        for time in times {
            if matched(time, evaluate_curve(&data, time)?) { return Ok(true); }
        }
        Ok(false)
    }

    pub fn editor_fcurve_sample_span(&self, curve: Handle, start: i32, end: i32, mapping: NlaEditTime) -> Result<Vec<[f32; 2]>> {
        let raw = self.value(curve)?;
        let data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        (start..=end).map(|t| {
            let time = mapping.action(t as f32);
            Ok([time, evaluate_curve(&data, time)?])
        }).collect()
    }
}

impl NativeEngine {
    pub fn fcurve_change_selected_parts(&mut self, curve: Handle, actions: [Option<bool>; 3]) -> Result<()> {
        self.fcurve_change_selection(curve, |_, flags| flags.iter().any(|&flag| flag).then_some(actions))
    }

    pub fn fcurve_change_selection(
        &mut self, curve: Handle, mut change: impl FnMut(usize, [bool; 3]) -> Option<[Option<bool>; 3]>,
    ) -> Result<()> {
        let raw = self.value(curve)?;
        let mut edits = Vec::new();
        for (index, key) in raw.array("bezt").take(raw.int("totvert").max(0) as usize).enumerate() {
            let flags = ["f1", "f2", "f3"].map(|field| key.int(field) & 1 != 0);
            if let Some(actions) = change(index, flags) {
                let delta = std::array::from_fn::<_, 3, _>(|i| actions[i].filter(|&bit| bit != flags[i]));
                if delta.iter().any(Option::is_some) { edits.push((index, delta)); }
            }
        }
        if edits.is_empty() { return Ok(()); }
        self.writable(curve)?;
        let storage = Key::data(curve.owner(), raw.ptr("bezt"));
        self.edit(|e| {
            let l = bez_layout(e.file)?;
            let offsets = [l.f1, l.f2, l.f3];
            let bytes = e.bytes_mut(storage)?;
            for (index, delta) in edits {
                for (action, field) in delta.into_iter().zip(offsets) {
                    if let Some(bit) = action {
                        let field = field.ok_or_else(|| ShimError::missing("BezTriple selection field"))?;
                        let flag = &mut bytes[index * l.size + field.offset];
                        *flag = (*flag & !1) | u8::from(bit);
                    }
                }
            }
            Ok(())
        })
    }

    pub fn fcurve_edit_selected_values(&mut self, curve: Handle, edit: KeyValueEdit) -> Result<Option<bool>> {
        let raw = self.value(curve)?;
        if raw.ptr("bezt") == 0 { return Ok(None); }
        let mut data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let mut keys: Vec<_> = decoded_keys(Some(raw), &data).collect();
        let mut updates = Vec::new();
        let mut last_slope_valid = None;
        if matches!(edit, KeyValueEdit::Smooth) {
            let selected: Vec<_> = keys.iter().enumerate().filter_map(|(i, k)| ((k.f1 | k.f2 | k.f3) & 1 != 0).then_some(i)).collect();
            for i in 1..selected.len().saturating_sub(1) {
                let p1 = keys[selected[i - 1]].value;
                let p2 = if i > 2 { keys[selected[i - 2]].value } else { p1 };
                let c1 = keys[selected[i]].value;
                let n1 = keys[selected[i + 1]].value;
                let n2 = selected.get(i + 2).map_or(n1, |&next| keys[next].value);
                let before = (3. * p2 + 5. * p1 + 2. * c1 + n1 + n2) / 12.;
                let after = (p2 + p1 + 2. * c1 + 5. * n1 + 3. * n2) / 12.;
                let key = keys[selected[i]];
                updates.push((selected[i], [key.handle_left[1] * 0.7 + before * 0.3, (before + after) * 0.5, key.handle_right[1] * 0.7 + after * 0.3]));
            }
        } else {
            let selected = |k: &KeyData| k.f2 & 5 == 1;
            let mut start = 0;
            while let Some(next) = keys[start..].iter().position(selected) {
                start += next;
                let end = start + keys[start..].iter().take_while(|k| selected(k)).count();
                let left = keys[start.saturating_sub(1)];
                let right = keys[end.min(keys.len() - 1)];
                let span = right.frame - left.frame;
                let slope = if let KeyValueEdit::MatchSlope(factor) = edit {
                    let points = if factor < 0. {
                        start.checked_sub(2).map(|i| (left, keys[i]))
                    } else {
                        keys.get(end + 1).map(|&beyond| (right, beyond))
                    };
                    let slope = points.filter(|(a, b)| a.frame != b.frame);
                    last_slope_valid = Some(slope.is_some());
                    slope
                } else { None };
                let mean = if matches!(edit, KeyValueEdit::ScaleAverage(_)) {
                    keys[start..end].iter().map(|k| k.value).sum::<f32>() / (end - start) as f32
                } else { 0. };
                let first = keys[0];
                let last = keys[keys.len() - 1];
                let duration = last.frame - first.frame;
                let segment_start = updates.len();
                for (i, key) in keys.iter().enumerate().take(end).skip(start) {
                    let value = match edit {
                        KeyValueEdit::Smooth => unreachable!(),
                        KeyValueEdit::ScaleAverage(factor) => mean * (1. - factor) + key.value * factor,
                        KeyValueEdit::PushPull(factor) if span.abs() > f32::EPSILON => {
                            let linear = left.value + (right.value - left.value) * ((key.frame - left.frame) / span);
                            linear + (key.value - linear) * factor
                        }
                        KeyValueEdit::MatchSlope(factor) if let Some((a, b)) = slope => {
                            let y = (key.frame - a.frame) * (b.value - a.value) / (b.frame - a.frame);
                            key.value + (a.value + y - key.value) * factor.abs()
                        }
                        KeyValueEdit::TimeOffset(offset) if duration != 0. => {
                            let time = key.frame + offset - first.frame;
                            let modulo = time % duration;
                            let wrapped = (if modulo < 0. { modulo + duration } else { modulo }) + first.frame;
                            evaluate_curve(&data, wrapped)? + (last.value - first.value) * (time / duration).floor()
                        }
                        _ => continue,
                    };
                    if value == key.value { continue; }
                    let mut changed = *key;
                    move_value(&mut changed, value);
                    updates.push((i, [changed.handle_left[1], changed.value, changed.handle_right[1]]));
                }
                if matches!(edit, KeyValueEdit::TimeOffset(_)) {
                    for &(i, [left, value, right]) in &updates[segment_start..] {
                        keys[i].value = value;
                        let key = &mut data.keyframes[i];
                        key.handle_left[1] = left;
                        key.value = value;
                        key.handle_right[1] = right;
                    }
                }
                start = end;
            }
        }
        if !updates.is_empty() {
            self.writable(curve)?;
            let storage = Key::data(curve.owner(), raw.ptr("bezt"));
            self.edit(|e| {
                let l = bez_layout(e.file)?;
                let endian = e.file.header().endian;
                let bytes = e.bytes_mut(storage)?;
                for (i, values) in updates {
                    for (axis, value) in [1, 4, 7].into_iter().zip(values) {
                        put_f32(bytes, i * l.size + l.vec.offset + axis * 4, value, endian)?;
                    }
                }
                Ok(())
            })?;
            self.editor_recalculate_handles(curve)?;
        }
        Ok(last_slope_valid)
    }

    pub fn fcurve_editor_bake_selection(&mut self, curve: Handle) -> Result<()> {
        let raw = self.value(curve)?;
        if raw.ptr("bezt") == 0 { return Ok(()); }
        let data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let mut keys: Vec<_> = decoded_keys(Some(raw), &data).enumerate().map(|(i, key)| (Some(i), key)).collect();
        let selected = |key: &KeyData| (key.f1 | key.f2 | key.f3) & 1 != 0;
        let times: Vec<_> = keys.iter().map(|(_, key)| (key.frame, selected(key))).collect();
        let mut start = None::<f32>;
        let mut samples = Vec::new();
        let mut wrote = false;
        let mut evaluated = data;
        for (i, &(end, is_selected)) in times.iter().enumerate() {
            if !is_selected { continue; }
            let Some(first) = start else { start = Some(end); continue; };
            if times.get(i + 1).is_some_and(|p| p.1) { continue; }
            start = None;
            let interval = (end - first).ceil() as i64;
            if interval <= 1 { continue; }
            if wrote {
                let raw = self.value(curve)?;
                evaluated = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
                keys = decoded_keys(Some(raw), &evaluated).enumerate().map(|(i, key)| (Some(i), key)).collect();
            }
            for i in 1..interval {
                let time = (first.floor() as i64 + i) as f32;
                samples.push((time, evaluate_curve(&evaluated, time)?));
            }
            let smoothing = self.value(curve)?.int("auto_smoothing") != 0;
            let mut active = -1;
            for (time, value) in samples.drain(..) {
                let at = keys.partition_point(|(_, key)| key.frame < time);
                if let Some(i) = [at.checked_sub(1), Some(at)].into_iter().flatten()
                    .find(|&i| keys.get(i).is_some_and(|k| (k.1.frame - time).abs() <= KEY_TIME_EPSILON))
                {
                    let key = &mut keys[i].1;
                    move_value(key, value);
                    key.f1 |= 1;
                    key.f2 |= 1;
                    key.f3 |= 1;
                    active = i as i64;
                    continue;
                }
                let mut key = KeyData::new(time, value);
                key.key_type = 2;
                key.interpolation = if keys.len() >= 2 { keys[at.saturating_sub(1)].1.interpolation }
                    else if evaluated.flag & (1 << 12) != 0 { 0 } else if evaluated.flag & (1 << 11) != 0 { 1 } else { 2 };
                if let Some(before) = at.checked_sub(1).filter(|_| at < keys.len()) {
                    let (head, tail) = keys.split_at_mut(at);
                    subdivide(&mut head[before].1, &mut key, &mut tail[0].1, smoothing);
                }
                keys.insert(at, (None, key));
                active = at as i64;
            }
            self.editor_store_keys(curve, keys.drain(..), active)?;
            self.editor_recalculate_handles(curve)?;
            wrote = true;
        }
        Ok(())
    }

    pub fn fcurve_editor_bake_range(
        &mut self, curve: Handle, range: [i32; 2], step: f32, remove_outside: bool,
        interpolation: u8, bake_modifiers: bool,
    ) -> Result<()> {
        let raw = self.value(curve)?;
        if raw.ptr("bezt") == 0 { return Ok(()); }
        let mut data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        if !bake_modifiers {
            data.modifiers.clear();
            data.cycles = None;
        }
        let [start, end] = range.map(|frame| frame as f32);
        let last = data.keyframes.partition_point(|key| key.frame < end - KEY_TIME_EPSILON);
        let last_ipo = data.keyframes.get(last).or(data.keyframes.last()).map_or(interpolation, |key| key.interpolation);
        let count = ((end - start) / step).trunc();
        if !count.is_finite() || count >= i32::MAX as f32 {
            return Err(ShimError::range("too many F-Curve bake samples"));
        }
        let mut generated = Vec::with_capacity(count as usize + 1);
        for i in 0..=count as usize {
            let time = start + i as f32 * step;
            let value = evaluate_curve(&data, start + i as f32 / step.recip())?;
            let mut key = KeyData::new(time, value);
            key.interpolation = if data.flag & (1 << 12) != 0 { 0 }
                else if data.flag & (1 << 11) != 0 { 1 } else { 2 };
            generated.push((None, key));
        }
        let has_after = !remove_outside && data.keyframes.last().is_some_and(|key| key.frame > end + KEY_TIME_EPSILON);
        let mut existing = decoded_keys(Some(raw), &data).enumerate();
        let mut keys = Vec::new();
        if !remove_outside {
            let mut iter = existing.by_ref().peekable();
            while iter.peek().is_some_and(|(_, key)| key.frame < start - KEY_TIME_EPSILON) {
                let (i, key) = iter.next().unwrap();
                keys.push((Some(i), key));
            }
            if let Some((i, key)) = iter.find(|(_, key)| key.frame > end + KEY_TIME_EPSILON) {
                keys.append(&mut generated);
                keys.push((Some(i), key));
                keys.extend(iter.map(|(i, key)| (Some(i), key)));
            }
        }
        drop(existing);
        keys.append(&mut generated);
        self.editor_store_keys(curve, keys.iter().copied(), -1)?;
        self.editor_recalculate_handles(curve)?;
        if bake_modifiers {
            for modifier in self.collection_items(curve, "modifiers")? {
                self.fmodifier_remove(curve, modifier)?;
            }
        }
        let raw = self.value(curve)?;
        let storage = Key::data(curve.owner(), raw.ptr("bezt"));
        self.edit(|e| {
            let l = bez_layout(e.file)?;
            let endian = e.file.header().endian;
            let bytes = e.bytes_mut(storage)?;
            let last = keys.iter().rposition(|(_, key)| key.frame <= end);
            for (i, (_, key)) in keys.into_iter().enumerate() {
                if key.frame < start || key.frame > end { continue; }
                let mode = if has_after && last == Some(i) { last_ipo } else { interpolation };
                put_optional_uint(bytes, i * l.size, l.ipo, u64::from(mode), endian)?;
            }
            Ok(())
        })
    }

    pub fn fcurve_editor_duplicate_translate(
        &mut self, curve: Handle, offset: [f32; 2], move_handles: bool, cull_coincident: bool,
    ) -> Result<bool> {
        let raw = self.value(curve)?;
        if raw.ptr("bezt") == 0 { return Ok(false); }
        let count = raw.int("totvert").max(0) as usize;
        if !raw.array("bezt").take(count).any(|key| key.int("f2") & 1 != 0) { return Ok(false); }
        let data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let mut edits = Vec::with_capacity(count);
        for (i, mut key) in decoded_keys(Some(raw), &data).enumerate() {
            if key.f2 & 1 == 0 {
                let left = move_handles && key.f1 & 1 != 0;
                let right = move_handles && key.f3 & 1 != 0;
                if left || right {
                    for (handle_type, handle, selected) in [
                        (&mut key.handle_left_type, &mut key.handle_left, left),
                        (&mut key.handle_right_type, &mut key.handle_right, right),
                    ] {
                        if is_auto_handle(*handle_type) { *handle_type = 3; }
                        else if selected && *handle_type == 2 { *handle_type = 0; }
                        if selected {
                            handle[0] += offset[0];
                            handle[1] += offset[1];
                        }
                    }
                }
                edits.push((Some(i), key));
                continue;
            }
            let mut original = key;
            original.f1 &= !1;
            original.f2 &= !1;
            original.f3 &= !1;
            edits.push((Some(i), original));
            key.frame += offset[0];
            key.value += offset[1];
            key.handle_left = [key.handle_left[0] + offset[0], key.handle_left[1] + offset[1]];
            key.handle_right = [key.handle_right[0] + offset[0], key.handle_right[1] + offset[1]];
            key.f1 |= 1;
            key.f2 |= 1;
            key.f3 |= 1;
            edits.push((Some(i), key));
        }
        edits.sort_by(|a, b| a.1.frame.total_cmp(&b.1.frame));
        if cull_coincident {
            edits.dedup_by(|next, previous| {
                if (next.1.frame - previous.1.frame).abs() > KEY_TIME_EPSILON || next.1.f2 & 1 == 0 && previous.1.f2 & 1 == 0 {
                    return false;
                }
                if next.1.f2 & 1 != 0 { *previous = *next; }
                true
            });
        }
        self.editor_store_keys(curve, edits.into_iter(), raw.int("active_keyframe_index"))?;
        self.editor_recalculate_handles(curve)?;
        Ok(true)
    }

    pub fn fcurve_editor_samples_to_keys(&mut self, curve: Handle, start: i32, end: i32) -> Result<()> {
        let raw = self.value(curve)?;
        if raw.ptr("fpt") == 0 || end < start { return Ok(()); }
        let count = raw.int("totvert").max(0) as usize;
        let mut points = raw.array("fpt").take(count).map(|p| p.floats::<2>("vec"));
        let Some(mut sample) = points.next() else { return Ok(()); };
        let mut have_sample = true;
        while sample[0] < start as f32 {
            let Some(next) = points.next() else { have_sample = false; break; };
            sample = next;
        }
        let leading = have_sample && sample[0] > start as f32;
        let mut keys = Vec::with_capacity((i64::from(end) - i64::from(start)) as usize);
        for frame in start..end {
            let time = if have_sample && !leading { sample[0] } else { frame as f32 };
            let mut key = KeyData::new(time, sample[1]);
            key.interpolation = 1;
            key.back = 0.;
            key.amplitude = 0.;
            key.period = 0.;
            key.handle_left = [0.; 2];
            key.handle_right = [0.; 2];
            keys.push(key);
            if have_sample && !leading {
                if let Some(next) = points.next() { sample = next; } else { have_sample = false; }
            }
        }
        drop(points);
        self.writable(curve)?;
        self.edit(|e| replace_keys(e, curve.key, &keys))?;
        self.editor_recalculate_handles(curve)
    }
}

impl NativeEngine {
    /// Insert a key using the selected editor's time and value. Subdivide manual
    /// Bézier handles so inserting at a point on the curve preserves its shape.
    pub fn fcurve_editor_insert(&mut self, curve: Handle, time: f32, value: f32, key_type: u8) -> Result<()> {
        if !time.is_finite() || !value.is_finite() { return Err(ShimError::value("non-finite key coordinates")); }
        let raw = self.value(curve)?;
        let blocking_modifier = raw.list("modifiers").any(|m| m.int("flag") & 9 == 0 && !match m.int("type") {
            4 | 5 | 9 => true,
            1 | 2 => m.follow("data").is_some_and(|d| d.int("flag") & 1 != 0),
            _ => false,
        });
        if raw.ptr("fpt") != 0 || raw.int("flag") & 8 != 0
            || raw.follow("grp").is_some_and(|g| g.int("flag") & 4 != 0) || blocking_modifier
        {
            return Err(ShimError::unsupported("inserting keys in a sampled, locked or modified F-Curve"));
        }
        let smoothing = raw.int("auto_smoothing") != 0;
        let discrete = raw.int("flag") & (1<<12) != 0;
        let integer = raw.int("flag") & (1<<11) != 0;
        let data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let mut keys: Vec<_> = decoded_keys(Some(raw), &data).enumerate().map(|(i,k)| (Some(i), k)).collect();
        let at = keys.partition_point(|(_, k)| k.frame < time);
        let existing = [at.checked_sub(1), Some(at)].into_iter().flatten()
            .find(|&i| keys.get(i).is_some_and(|k| (k.1.frame-time).abs() <= KEY_TIME_EPSILON));
        let index = if let Some(i) = existing {
            let key = &mut keys[i].1;
            let dy = value - key.value;
            key.value = value;
            key.handle_left[1] += dy;
            key.handle_right[1] += dy;
            key.f1 |= 1; key.f2 |= 1; key.f3 |= 1;
            i
        } else {
            let mut key = KeyData::new(time, value);
            key.key_type = key_type;
            key.interpolation = if discrete { 0 } else if integer { 1 } else { 2 };
            if keys.len() >= 2 {
                key.interpolation = keys[at.saturating_sub(1)].1.interpolation;
            }
            if let Some(before) = at.checked_sub(1).filter(|_| at < keys.len()) {
                let (head, tail) = keys.split_at_mut(at);
                subdivide(&mut head[before].1, &mut key, &mut tail[0].1, smoothing);
            }
            keys.insert(at, (None, key));
            at
        };
        self.editor_store_keys(curve, keys.into_iter(), index as i64)?;
        self.editor_recalculate_handles(curve)
    }

    pub fn fcurve_editor_delete_key(&mut self, curve: Handle, index: usize) -> Result<()> {
        self.fcurve_remove_key(curve, index)?;
        self.editor_recalculate_handles(curve)
    }

    pub fn fcurve_mirror_selected(&mut self, curve: Handle, time: bool, center: f32) -> Result<()> {
        let raw = self.value(curve)?;
        if !raw.array("bezt").take(raw.int("totvert").max(0) as usize).any(|k| k.int("f2") & 1 != 0) {
            return Ok(());
        }
        let data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let mut points: Vec<_> = decoded_keys(Some(raw), &data).enumerate().collect();
        let across = |v: f32| center + (center - v);
        for (_, k) in &mut points {
            if k.f2 & 1 == 0 { continue; }
            if time {
                k.frame = across(k.frame);
                (k.handle_left, k.handle_right) = (k.handle_right, k.handle_left);
                k.handle_left[0] = across(k.handle_left[0]);
                k.handle_right[0] = across(k.handle_right[0]);
                std::mem::swap(&mut k.handle_left_type, &mut k.handle_right_type);
                std::mem::swap(&mut k.f1, &mut k.f3);
            } else {
                k.value = across(k.value);
                k.handle_left[1] = across(k.handle_left[1]);
                k.handle_right[1] = across(k.handle_right[1]);
            }
        }
        if time { points.sort_by(|a,b| a.1.frame.total_cmp(&b.1.frame)); }
        self.editor_write_keys(curve, &points)?;
        self.editor_recalculate_handles(curve)
    }

    pub fn fcurve_adjust_segments(&mut self, curve: Handle, adjustment: KeySegmentEdit) -> Result<()> {
        let raw = self.value(curve)?;
        if raw.ptr("bezt") == 0 { return Ok(()); }
        let data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let mut points: Vec<_> = decoded_keys(Some(raw), &data).enumerate().collect();
        let mut begin = 0;
        while begin < points.len() {
            let selected = |point: &(usize, KeyData)| point.1.f2 & 1 != 0;
            let Some(next) = points[begin..].iter().position(selected) else { break; };
            begin += next;
            let end = begin + points[begin..].iter().take_while(|p| selected(p)).count();
            let left = points[begin.saturating_sub(1)].1;
            let right = points[end.min(points.len() - 1)].1;
            let [first,last] = [points[begin].1.value,points[end-1].1.value];
            for (_, key) in &mut points[begin..end] {
                let y = adjustment.value(*key,left,right,first,last);
                if !y.is_finite() {
                    return Err(ShimError::invalid("graph adjustment produces a non-finite key value"));
                }
                let dy = y - key.value;
                key.value = y;
                key.handle_left[1] += dy;
                key.handle_right[1] += dy;
            }
            begin = end;
        }
        self.editor_write_keys(curve, &points)?;
        self.editor_recalculate_handles(curve)
    }

    pub fn fcurve_filter_euler(&mut self, curves: [Option<Handle>;3]) -> Result<bool> {
        let mut points: [Vec<(usize,KeyData)>;3] = std::array::from_fn(|_| Vec::new());
        for (axis,curve) in curves.iter().enumerate() {
            if let Some(curve) = curve {
                let raw = self.value(*curve)?;
                if raw.ptr("bezt") == 0 { continue; }
                let data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
                points[axis].extend(decoded_keys(Some(raw),&data).enumerate());
            }
        }
        let n = points[0].len();
        let full = n >= 2 && points.iter().all(|k| k.len() == n);
        let mut changed = [false;3];
        let move_key = |key: &mut KeyData, value: f32| {
            if value == key.value { return false; }
            let delta = value-key.value;
            key.value = value;
            key.handle_left[1] += delta;
            key.handle_right[1] += delta;
            true
        };
        if full {
            let mut previous = std::array::from_fn(|axis| points[axis][0].1.value);
            for i in 1..n {
                let [x,y,z] = std::array::from_fn(|axis| points[axis][i].1.frame);
                if (x-y).abs() > 1e-5 || (x-z).abs() > 1e-5 || (y-z).abs() > 1e-5 { continue; }
                previous = ba_anim::constraints::compatible_xyz_euler(
                    std::array::from_fn(|axis| points[axis][i].1.value),previous);
                for axis in 0..3 { changed[axis] |= move_key(&mut points[axis][i].1,previous[axis]); }
            }
        }
        for axis in 0..3 {
            let keys = &mut points[axis];
            if keys.len() > 2 {
                for i in 1..keys.len() {
                    let diff = keys[i-1].1.value-keys[i].1.value;
                    if diff.abs() >= std::f32::consts::PI {
                        let count = ((diff.abs()+std::f32::consts::PI)/std::f32::consts::TAU).floor();
                        let value = keys[i].1.value+diff.signum()*count*std::f32::consts::TAU;
                        changed[axis] |= move_key(&mut keys[i].1,value);
                    }
                }
            }
            if changed[axis] {
                let curve = curves[axis].unwrap();
                self.editor_write_keys(curve,keys)?;
                self.editor_recalculate_handles(curve)?;
            }
        }
        Ok(full || changed.into_iter().any(|b| b))
    }

    pub fn fcurve_equalize_handles(&mut self, curve: Handle, left: bool, right: bool, length: f32, flatten: bool) -> Result<()> {
        let raw = self.value(curve)?;
        if !raw.array("bezt").take(raw.int("totvert").max(0) as usize).any(|k| k.int("f2") & 1 != 0) {
            return Ok(());
        }
        let data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let mut points: Vec<_> = decoded_keys(Some(raw), &data).enumerate().collect();
        for (_, key) in &mut points {
            if key.f2 & 1 == 0 { continue; }
            let center = get_vec2(*key);
            let adjust = |point: &mut [f32; 2], side: f32| {
                if flatten {
                    *point = [center[0] + side * length, center[1]];
                } else {
                    let x = point[0] - center[0];
                    let y = point[1] - center[1];
                    let magnitude = (x*x + y*y).sqrt();
                    if magnitude > 1.0e-35 {
                        *point = [center[0] + x * (length/magnitude), center[1] + y * (length/magnitude)];
                    } else { *point = center; }
                }
            };
            if (left && matches!(key.handle_left_type, 1 | 2 | 4))
                || (right && matches!(key.handle_right_type, 1 | 2 | 4))
            {
                key.handle_left_type = 3;
                key.handle_right_type = 3;
            }
            if left { adjust(&mut key.handle_left, -1.); }
            if right { adjust(&mut key.handle_right, 1.); }
        }
        self.editor_write_keys(curve, &points)?;
        self.editor_recalculate_handles(curve)
    }

    fn fcurve_apply_selection(&mut self, curve: Handle, values: &[Option<bool>]) -> Result<()> {
        if values.iter().all(Option::is_none) { return Ok(()); }
        let key = Key::data(curve.owner(), self.value(curve)?.ptr("bezt"));
        self.writable(curve)?;
        self.edit(|e| {
            let l = bez_layout(e.file)?;
            let [Some(left), Some(center), Some(right)] = [l.f1, l.f2, l.f3].map(|f| f.map(|f|f.offset)) else {
                return Err(ShimError::missing("BezTriple selection fields"));
            };
            for (row, val) in e.bytes_mut(key)?.chunks_exact_mut(l.size).zip(values) {
                if let Some(select) = val {
                    for offset in [left,center,right] { row[offset] = (row[offset] & !1) | u8::from(*select); }
                }
            }
            Ok(())
        })
    }

    pub fn fcurve_select_neighbors(&mut self, curve: Handle, less: bool) -> Result<()> {
        let raw = self.value(curve)?;
        let flags: Vec<_> = raw.array("bezt").take(raw.int("totvert").max(0) as usize).map(key_selected).collect();
        let marks: Vec<_> = flags.iter().enumerate().map(|(i,&pick)| {
            let a = i > 0 && flags[i-1];
            let b = flags.get(i+1) == Some(&true);
            Some(if less { a && pick && b } else { a || pick || b })
        }).collect();
        self.fcurve_apply_selection(curve, &marks)
    }

    pub fn fcurve_select_key_parts(
        &mut self, curve: Handle, select: bool, individual: bool, selected_handles: bool,
        hit: impl Fn([f32; 2]) -> bool,
    ) -> Result<bool> {
        let raw = self.value(curve)?;
        let mut affected = false;
        let mut changed = Vec::new();
        for (index, key) in raw.array("bezt").take(raw.int("totvert").max(0) as usize).enumerate() {
            let coords = key.floats::<9>("vec");
            let mask = if individual && (!selected_handles || key_selected(key)) {
                [0, 3, 6].into_iter().enumerate().fold(0, |mask, (i, p)| {
                    mask | (u8::from(hit([coords[p], coords[p + 1]])) << i)
                })
            } else if hit([coords[3], coords[4]]) { 7 } else { 0 };
            affected |= mask != 0;
            let flags = ["f1", "f2", "f3"].into_iter().enumerate().fold(0, |flags, (i, f)| {
                flags | ((key.int(f) as u8 & 1) << i)
            });
            let delta = mask & if select { !flags } else { flags };
            if delta != 0 { changed.push((index, delta)); }
        }
        if changed.is_empty() { return Ok(affected); }
        self.writable(curve)?;
        let key = Key::data(curve.owner(), raw.ptr("bezt"));
        self.edit(|e| {
            let layout = bez_layout(e.file)?;
            let fields = [layout.f1, layout.f2, layout.f3];
            let points = e.bytes_mut(key)?;
            for (index, delta) in changed {
                for (i, field) in fields.into_iter().enumerate() {
                    if delta & (1 << i) == 0 { continue; }
                    let field = field.ok_or_else(|| ShimError::missing("BezTriple selection field"))?;
                    let entry = &mut points[index * layout.size + field.offset];
                    *entry = (*entry & !1) | u8::from(select);
                }
            }
            Ok(affected)
        })
    }

    pub fn fcurve_passes_value_range(&self, curve: Handle, x: [f32; 2], y: [f32; 2]) -> Result<bool> {
        let mut data = ba_blend::rig::driver_curve(self.value(curve)?)
            .ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        data.modifiers.clear();
        let zone = |frame| -> Result<i8> {
            let v = ba_anim::fcurve::evaluate(&data, frame).map_err(|error| ShimError::value(error.to_string()))?;
            Ok(if v < y[0] { -1 } else if v > y[1] { 1 } else { 0 })
        };
        let mut frame = x[0];
        let initial = zone(frame)?;
        if initial == 0 { return Ok(true); }
        let step = (x[1] - x[0]) / 30.;
        for _ in 0..30 {
            frame += step;
            if initial != zone(frame)? { return Ok(true); }
        }
        Ok(false)
    }

    pub fn fcurve_select_columns(&mut self, curve: Handle, matched: impl Fn(f32) -> bool) -> Result<()> {
        let raw = self.value(curve)?;
        let marks: Vec<_> = raw.array("bezt").take(raw.int("totvert").max(0) as usize).map(|k| {
            (matched(k.floats::<9>("vec")[3]) && (k.int("f1") & k.int("f2") & k.int("f3") & 1 == 0)).then_some(true)
        }).collect();
        self.fcurve_apply_selection(curve, &marks)
    }
}

use crate::dom::{Handle, Key, NativeEngine, Result, ShimError, animation::{put_f32, author::recalculate_editor_handles}, edit::write_uint};

#[derive(Clone, Copy)]
pub struct KeyTransform {
    pub coordinates: [[f32; 2]; 3],
    pub handle_types: [u8; 2],
}

impl NativeEngine {
    pub fn write_key_transform(&mut self, curve: Handle, updates: &[Option<KeyTransform>], cull: bool) -> Result<()> {
        self.writable(curve)?;
        let value = self.value(curve)?;
        let storage = Key::data(curve.owner(), value.ptr("bezt"));
        let count = value.int("totvert").max(0) as usize;
        let active = value.int("active_keyframe_index");
        if updates.len() != count { return Err(ShimError::invalid("key transform count")); }
        if count == 0 { return Ok(()); }
        let average = value.int("flag") & ((1 << 11) | (1 << 12)) == 0;
        self.transaction(|engine| {
        if cull || updates.iter().any(Option::is_some) { engine.edit(|edit| {
            let dna = edit.file.dna();
            let schema = dna.find("BezTriple").ok_or_else(|| ShimError::missing("BezTriple"))?;
            let stride = dna.structure(schema).ok_or_else(|| ShimError::missing("BezTriple"))?.size;
            let get = |field| dna.field(schema, field).ok_or_else(|| ShimError::missing(field));
            let vec = get("vec")?.offset;
            let handles = [get("h1")?, get("h2")?];
            let flags = [get("f1")?, get("f3")?];
            let select = [flags[0], get("f2")?, flags[1]];
            let endian = edit.file.header().endian;
            let data = edit.bytes_mut(storage)?;
            let read = |row: &[u8], offset: usize| -> f32 { f32::from_bits(endian.u32(row[offset..offset + 4].try_into().unwrap())) };
            for (row, update) in data.chunks_exact_mut(stride).zip(updates) {
                let Some(KeyTransform { coordinates, handle_types }) = *update else { continue; };
                for (i, xy) in coordinates.into_iter().enumerate() {
                    for (axis, value) in xy.into_iter().enumerate() { put_f32(row, vec + 12 * i + 4 * axis, value, endian)?; }
                }
                for (field, kind) in handles.iter().zip(handle_types) {
                    write_uint(endian, &mut row[field.offset..field.offset + field.size], kind.into())?;
                }
            }
            let frame = |data: &[u8], i: usize| read(data, i * stride + vec + 12);
            // No ordering or merge work is needed when even the closest
            // adjacent transformed keys remain beyond the overlap threshold.
            if (1..count).all(|i| frame(data, i) - frame(data, i - 1) > if cull { 0.01 } else { 0.0 }) {
                return Ok(());
            }
            let sorted = (1..count).all(|i| frame(data, i - 1) <= frame(data, i));
            // Blender re-sorts only curves whose keys passed each other, and only then swaps the
            // handles of keys that have both on the wrong side; otherwise they are clamped.
            if !sorted {
                for row in data.chunks_exact_mut(stride) {
                    let x = read(row, vec + 12);
                    if read(row, vec) > x && read(row, vec + 24) < x {
                        for i in 0..12 { row.swap(vec + i, vec + 24 + i); }
                        for [a, b] in [handles, flags] {
                            for i in 0..a.size { row.swap(a.offset + i, b.offset + i); }
                        }
                    }
                }
            }
            let frame = |i| frame(data, i);
            let mut order: Vec<_> = (0..count).collect();
            if !sorted { order.sort_by(|&a, &b| frame(a).total_cmp(&frame(b))); }
            let mut averages = Vec::new();
            if cull {
                let selected = |i: usize| select.iter().any(|f| data[i * stride + f.offset] & 1 != 0);
                let mut anchors = Vec::<(f32, usize, f32, usize)>::new();
                for &i in &order {
                    if !selected(i) { continue; }
                    let x = frame(i);
                    let y = read(data, i * stride + vec + 16);
                    if let Some(last) = anchors.last_mut().filter(|(at, ..)| x - *at <= 0.01) {
                        last.2 += y;
                        last.3 += 1;
                    } else {
                        anchors.push((x, i, y, 1));
                    }
                }
                let mut anchor = 0;
                order.retain(|&i| {
                    let x = frame(i);
                    while anchor < anchors.len() && x - anchors[anchor].0 > 0.01 { anchor += 1; }
                    let Some(&(at, first, value, size)) = anchors.get(anchor) else { return true; };
                    if (at - x).abs() > 0.01 { return true; }
                    if average && i == first && size > 1 { averages.push((i, value / size as f32)); }
                    i == first
                });
            }
            for (i, y) in averages { put_f32(data, i * stride + vec + 16, y, endian)?; }
            if count != order.len() || order.iter().copied().enumerate().any(|(i, old)| i != old) {
                let ordered: Vec<_> = order.iter().flat_map(|&i| data[i * stride..(i + 1) * stride].iter().copied()).collect();
                let replacement = edit.add(curve.owner(), "BezTriple", order.len())?;
                edit.bytes_mut(replacement)?.copy_from_slice(&ordered);
                edit.ptr(curve.key, "bezt", replacement.old)?;
                edit.int(curve.key, "totvert", order.len() as i64)?;
                let active = order.iter().position(|&i| i as i64 == active).map_or(-1, |i| i as i64);
                edit.int(curve.key, "active_keyframe_index", active)?;
                edit.delete(storage)?;
            }
            Ok(())
        })?; }
        engine.edit(|edit| recalculate_editor_handles(edit, curve.key))
        })
    }
}

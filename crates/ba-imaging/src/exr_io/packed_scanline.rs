use super::{Compression, EXR_MAGIC, MetaData, SampleType, f16};
use rayon::prelude::*;
use std::io::Cursor;

/// Fast path for a flat, uncompressed RGB(A) EXR stored in increasing scanline
/// order. Blender's packed image writer may leave the offset table zeroed.
/// Other layouts continue through the full EXR reader.
pub fn decode_rgb(bytes: &[u8], allocation_limit: usize) -> Option<([usize; 2], Vec<[f32; 4]>)> {
    if !bytes.starts_with(&EXR_MAGIC) { return None; }
    let mut cursor = Cursor::new(bytes);
    let meta = MetaData::read_from_buffered(&mut cursor, false).ok()?;
    let [header] = meta.headers.as_slice() else { return None; };
    if meta.requirements.is_multilayer() || header.deep || header.compression != Compression::Uncompressed
        || !matches!(header.blocks, exr::meta::BlockDescription::ScanLines)
        || header.data_window() != header.shared_attributes.display_window
    { return None; }
    let [w, h] = [header.layer_size.0, header.layer_size.1];
    let count = w.checked_mul(h)?;
    if count == 0 || count.checked_mul(16)? > allocation_limit || header.chunk_count != h { return None; }
    let channels = &header.channels.list;
    if !matches!(channels.len(), 3 | 4) { return None; }
    let sample_type = channels[0].sample_type;
    let size = match sample_type { SampleType::F16 => 2, SampleType::F32 => 4, _ => return None };
    let mut positions = [None; 4];
    for (ordinal, channel) in channels.iter().enumerate() {
        if channel.sample_type != sample_type || channel.sampling.0 != 1 || channel.sampling.1 != 1 { return None; }
        let i = match channel.name.as_slice() { b"R" => 0, b"G" => 1, b"B" => 2, b"A" => 3, _ => return None };
        if positions[i].replace(ordinal).is_some() { return None; }
    }
    let [Some(r), Some(g), Some(b), a] = positions else { return None; };
    let component_bytes = w.checked_mul(size)?;
    let row_bytes = component_bytes.checked_mul(channels.len())?;
    let chunk_bytes = row_bytes.checked_add(8)?;
    let table_start = usize::try_from(cursor.position()).ok()?;
    let data_start = table_start.checked_add(h.checked_mul(8)?)?;
    let end = data_start.checked_add(h.checked_mul(chunk_bytes)?)?;
    let table = bytes.get(table_start..data_start)?.as_chunks::<8>().0;
    let rows = bytes.get(data_start..end)?;
    let y0 = header.own_attributes.layer_position.1;
    // Reject non-sequential scans, incorrect offsets, and truncated chunks
    // before allocating the pixel plane. The generic reader handles them.
    for (y, (entry, chunk)) in table.iter().zip(rows.chunks_exact(chunk_bytes)).enumerate() {
        let offset = u64::from_le_bytes(*entry);
        let [line, length] = chunk[..8].as_chunks::<4>().0 else { unreachable!(); };
        if (offset != 0 && offset != (data_start + y * chunk_bytes) as u64)
            || Some(i32::from_le_bytes(*line)) != y0.checked_add(i32::try_from(y).ok()?)
            || usize::try_from(i32::from_le_bytes(*length)).ok() != Some(row_bytes)
        { return None; }
    }
    let mut pixels = Vec::<[f32; 4]>::with_capacity(count);
    let dst = &mut pixels.spare_capacity_mut()[..count];
    let fill = |(dst, row): (&mut [std::mem::MaybeUninit<[f32; 4]>], &[u8])| {
        let component = |c: usize| &row[8 + c * component_bytes..8 + (c + 1) * component_bytes];
        let alpha = a.map(component);
        if size == 4 {
            let [r, g, b] = [r, g, b].map(|c| component(c).as_chunks::<4>().0);
            let alpha = alpha.map(|x| x.as_chunks::<4>().0);
            for (x, dst) in dst.iter_mut().enumerate() {
                dst.write([f32::from_le_bytes(r[x]), f32::from_le_bytes(g[x]), f32::from_le_bytes(b[x]),
                    alpha.map_or(1., |a| f32::from_le_bytes(a[x]))]);
            }
        } else {
            let [r, g, b] = [r, g, b].map(|c| component(c).as_chunks::<2>().0);
            let alpha = alpha.map(|x| x.as_chunks::<2>().0);
            let read = |v| f16::from_bits(u16::from_le_bytes(v)).to_f32();
            for (x, dst) in dst.iter_mut().enumerate() {
                dst.write([read(r[x]), read(g[x]), read(b[x]), alpha.map_or(1., |a| read(a[x]))]);
            }
        }
    };
    if count >= 65_536 {
        dst.par_chunks_exact_mut(w).zip(rows.par_chunks_exact(chunk_bytes)).for_each(fill);
    } else {
        dst.chunks_exact_mut(w).zip(rows.chunks_exact(chunk_bytes)).for_each(fill);
    }
    // The chunk count and width match the initialized output exactly.
    unsafe { pixels.set_len(count); }
    Some(([w, h], pixels))
}

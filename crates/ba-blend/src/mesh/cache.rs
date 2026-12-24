//! Native readers for saved-frame simulation and mesh cache data.
//!
//! The readers never execute a simulation: they decode baked point caches
//! (`.bphys`), MDD/PC2 mesh caches and Alembic Ogawa polymesh samples as raw
//! position arrays.

use std::io::Read;
use std::path::Path;

const FRAME_SNAP_EPS: f32 = 0.0001;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshCacheFormat {
    Mdd,
    Pc2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointCacheKind {
    SoftBody = 0,
    Cloth = 2,
}

/// Read a regular cache file, validating sample spans in the decoder.
pub fn read_file_bounded(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut data = Vec::new();
    data.try_reserve_exact(usize::try_from(meta.len()).ok()?)
        .ok()?;
    file.read_to_end(&mut data).ok()?;
    Some(data)
}

#[derive(Clone, Copy)]
struct Range {
    index: [usize; 2],
    factor: f32,
}

fn calc_range(frame: f32, interp: i32, frame_tot: usize) -> Option<Range> {
    if frame_tot == 0 {
        return None;
    }
    if interp == 0 {
        let index = (frame.round() as i64).clamp(0, frame_tot as i64 - 1) as usize;
        return Some(Range {
            index: [index, index],
            factor: 1.0,
        });
    }
    let tframe = frame.floor();
    let frac = frame - tframe;
    let first = tframe as i64;
    if frac <= FRAME_SNAP_EPS {
        let index = first.clamp(0, frame_tot as i64 - 1) as usize;
        return Some(Range {
            index: [index, index],
            factor: 1.0,
        });
    }
    let second = first.checked_add(1)?;
    if first >= frame_tot as i64 || second >= frame_tot as i64 {
        let index = frame_tot - 1;
        return Some(Range {
            index: [index, index],
            factor: 1.0,
        });
    }
    if first < 0 || second < 0 {
        return Some(Range {
            index: [0, 0],
            factor: 1.0,
        });
    }
    Some(Range {
        index: [first as usize, second as usize],
        factor: frac,
    })
}

fn read_f32_at(data: &[u8], pos: usize, big: bool) -> Option<f32> {
    let bytes: [u8; 4] = data.get(pos..pos.checked_add(4)?)?.try_into().ok()?;
    Some(if big {
        f32::from_be_bytes(bytes)
    } else {
        f32::from_le_bytes(bytes)
    })
}

fn read_frame(
    data: &[u8],
    frame_offset: usize,
    verts: usize,
    bytes_per_vertex: usize,
    index: usize,
    big: bool,
) -> Option<Vec<[f32; 3]>> {
    let stride = verts.checked_mul(bytes_per_vertex)?;
    let start = frame_offset.checked_add(index.checked_mul(stride)?)?;
    let slice = data.get(start..start.checked_add(stride)?)?;
    let mut out = Vec::new();
    out.try_reserve_exact(verts).ok()?;
    for i in 0..verts {
        let p = i * 12;
        out.push([
            read_f32_at(slice, p, big)?,
            read_f32_at(slice, p + 4, big)?,
            read_f32_at(slice, p + 8, big)?,
        ]);
    }
    Some(out)
}

fn combine(first: Vec<[f32; 3]>, second: Option<Vec<[f32; 3]>>, factor: f32) -> Vec<[f32; 3]> {
    let Some(second) = second else {
        return first;
    };
    if factor >= 1.0 || second.len() != first.len() {
        return second;
    }
    let inv = 1.0 - factor;
    first
        .into_iter()
        .zip(second)
        .map(|(a, b)| {
            [
                a[0] * inv + b[0] * factor,
                a[1] * inv + b[1] * factor,
                a[2] * inv + b[2] * factor,
            ]
        })
        .collect()
}

/// Read an MDD mesh cache frame for `verts` vertices.
pub fn mesh_cache_type_positions(
    data: &[u8],
    format: MeshCacheFormat,
    verts: usize,
    interp: i32,
    time: f32,
    fps: f32,
    time_mode: i32,
) -> Option<Vec<[f32; 3]>> {
    if verts == 0 || !time.is_finite() {
        return None;
    }
    match format {
        MeshCacheFormat::Mdd => mdd_positions(data, verts, interp, time, time_mode),
        MeshCacheFormat::Pc2 => pc2_positions(data, verts, interp, time, fps, time_mode),
    }
}

/// Decode MDD (big endian header/timestamps/positions).
pub fn mdd_positions(
    data: &[u8],
    verts: usize,
    interp: i32,
    time: f32,
    time_mode: i32,
) -> Option<Vec<[f32; 3]>> {
    if data.len() < 8 {
        return None;
    }
    let frames = u32::from_be_bytes(data[0..4].try_into().ok()?) as usize;
    let file_verts = u32::from_be_bytes(data[4..8].try_into().ok()?) as usize;
    if file_verts != verts || frames == 0 {
        return None;
    }
    let times_len = frames.checked_mul(4)?;
    let data_offset = 8usize.checked_add(times_len)?;
    let frame_bytes = verts.checked_mul(12)?;
    let expected = data_offset.checked_add(frames.checked_mul(frame_bytes)?)?;
    if data.len() < expected {
        return None;
    }
    let frame = match time_mode {
        0 => time,
        1 => {
            let mut previous = f32::MAX;
            let mut frame = None;
            for i in 0..frames {
                let stamp = read_f32_at(data, 8 + i * 4, true)?;
                if stamp >= time {
                    frame = Some(if previous == f32::MAX {
                        0.0
                    } else {
                        let range = stamp - previous;
                        if range <= FRAME_SNAP_EPS {
                            i as f32
                        } else {
                            (i as f32 - 1.0) + (time - previous) / range
                        }
                    });
                    break;
                }
                previous = stamp;
            }
            frame.unwrap_or((frames - 1) as f32)
        }
        _ => time.clamp(0.0, 1.0) * frames as f32,
    };
    let range = calc_range(frame, interp, frames)?;
    let first = read_frame(data, data_offset, verts, 12, range.index[0], true)?;
    if range.index[0] == range.index[1] || range.factor >= 1.0 {
        return Some(first);
    }
    let second = read_frame(data, data_offset, verts, 12, range.index[1], true)?;
    Some(combine(first, Some(second), range.factor))
}

/// Decode PC2 (little endian header/positions).
pub fn pc2_positions(
    data: &[u8],
    verts: usize,
    interp: i32,
    time: f32,
    fps: f32,
    time_mode: i32,
) -> Option<Vec<[f32; 3]>> {
    if data.len() < 32 || &data[0..12] != b"POINTCACHE2\0" {
        return None;
    }
    let file_verts = i32::from_le_bytes(data[16..20].try_into().ok()?);
    let start = read_f32_at(data, 20, false)?;
    let sampling = read_f32_at(data, 24, false)?;
    let frames = i32::from_le_bytes(data[28..32].try_into().ok()?);
    if file_verts < 0 || file_verts as usize != verts || frames <= 0 {
        return None;
    }
    let frames = frames as usize;
    let frame_bytes = verts.checked_mul(12)?;
    let expected = 32usize.checked_add(frames.checked_mul(frame_bytes)?)?;
    if data.len() < expected {
        return None;
    }
    let frame = match time_mode {
        0 => time,
        1 => {
            if !sampling.is_finite() || sampling == 0.0 || !fps.is_finite() || fps == 0.0 {
                return None;
            }
            // MOD_meshcache_pc2.cc::meshcache_read_pc2_range_from_time
            // explicitly divides by fps, even for seconds-mode input.
            let mut f = (time / fps - start) / sampling;
            if f >= frames as f32 {
                f = frames as f32 - 1.0;
            } else if f < 0.0 {
                f = 0.0;
            }
            f
        }
        _ => time.clamp(0.0, 1.0) * frames as f32,
    };
    let range = calc_range(frame, interp, frames)?;
    let first = read_frame(data, 32, verts, 12, range.index[0], false)?;
    if range.index[0] == range.index[1] || range.factor >= 1.0 {
        return Some(first);
    }
    let second = read_frame(data, 32, verts, 12, range.index[1], false)?;
    Some(combine(first, Some(second), range.factor))
}

fn zstd_decode(input: &[u8], out_len: usize) -> Option<Vec<u8>> {
    if !input.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return None;
    }
    let out = crate::compression::read(input, out_len).ok()?;
    (out.len() == out_len).then_some(out)
}

fn unfilter_transpose_delta(src: &[u8], items: usize, item_size: usize) -> Option<Vec<u8>> {
    let len = items.checked_mul(item_size)?;
    if src.len() != len {
        return None;
    }
    let mut out = vec![0u8; len];
    for byte in 0..item_size {
        let mut prev = 0u8;
        let row = byte * items;
        for item in 0..items {
            let v = src[row + item].wrapping_add(prev);
            prev = v;
            out[item * item_size + byte] = v;
        }
    }
    Some(out)
}

fn bphys_sizes(data_type: usize) -> Option<usize> {
    Some(match data_type {
        0 => 4,
        1 | 2 | 4 | 6 => 12,
        3 => 16,
        5 => 4,
        _ => return None,
    })
}

fn read_bphys_field(
    data: &[u8],
    pos: &mut usize,
    items: usize,
    item_size: usize,
    compressed: bool,
) -> Option<Vec<u8>> {
    let out_len = items.checked_mul(item_size)?;
    if compressed {
        let tag = *data.get(*pos)?;
        *pos += 1;
        match tag {
            0 => {
                let end = (*pos).checked_add(out_len)?;
                let bytes = data.get(*pos..end)?.to_vec();
                *pos = end;
                Some(bytes)
            }
            3 | 4 | 8 => {
                let len = u32::from_le_bytes(data.get(*pos..*pos + 4)?.try_into().ok()?) as usize;
                *pos += 4;
                let end = (*pos).checked_add(len)?;
                let input = data.get(*pos..end)?;
                *pos = end;
                if len == 0 {
                    return (out_len == 0).then(Vec::new);
                }
                let decompressed = zstd_decode(input, out_len)?;
                if tag == 3 {
                    unfilter_transpose_delta(&decompressed, items, item_size)
                } else {
                    Some(decompressed)
                }
            }
            _ => None,
        }
    } else {
        let end = (*pos).checked_add(out_len)?;
        let bytes = data.get(*pos..end)?.to_vec();
        *pos = end;
        Some(bytes)
    }
}

/// Decode a baked saved-frame `.bphys` point cache file into positions.
pub fn parse_bphys(data: &[u8], kind: PointCacheKind) -> Option<Vec<[f32; 3]>> {
    if data.len() < 16 + 8 || &data[0..8] != b"BPHYSICS" {
        return None;
    }
    let typeflag = u32::from_le_bytes(data[8..12].try_into().ok()?);
    let file_type = typeflag & 0xffff;
    let flags = typeflag & 0xffff_0000;
    if file_type != kind as u32 {
        return None;
    }
    let compressed = flags & (1 << 16) != 0;
    let mut pos = 12usize;
    let totpoint =
        u32::from_le_bytes(data.get(pos..pos.checked_add(4)?)?.try_into().ok()?) as usize;
    pos += 4;
    let data_types = u32::from_le_bytes(data.get(pos..pos.checked_add(4)?)?.try_into().ok()?);
    pos += 4;
    if totpoint == 0 {
        return None;
    }
    let mut fields: [Option<Vec<u8>>; 8] = std::array::from_fn(|_| None);
    if compressed {
        for (j, slot) in fields.iter_mut().enumerate() {
            if data_types & (1 << j) == 0 {
                continue;
            }
            let size = bphys_sizes(j)?;
            *slot = Some(read_bphys_field(data, &mut pos, totpoint, size, true)?);
        }
    } else {
        for (j, slot) in fields.iter_mut().enumerate() {
            if data_types & (1 << j) != 0 {
                let size = bphys_sizes(j)?;
                let len = totpoint.checked_mul(size)?;
                data.get(pos..pos.checked_add(len)?)?;
                slot.replace(Vec::with_capacity(len));
            }
        }
        for _ in 0..totpoint {
            for (j, slot) in fields.iter_mut().enumerate() {
                if let Some(out) = slot {
                    let size = bphys_sizes(j)?;
                    let end = pos.checked_add(size)?;
                    out.extend_from_slice(data.get(pos..end)?);
                    pos = end;
                }
            }
        }
    }
    let location = fields[1].as_ref()?;
    if location.len() != totpoint.checked_mul(12)? {
        return None;
    }
    let mut positions = Vec::new();
    positions.try_reserve_exact(totpoint).ok()?;
    for i in 0..totpoint {
        let p = i * 12;
        positions.push([
            read_f32_at(location, p, false)?,
            read_f32_at(location, p + 4, false)?,
            read_f32_at(location, p + 8, false)?,
        ]);
    }
    Some(positions)
}

/// Decode a Blender rigid-body `.bphys` (position and WXYZ rotation channels).
pub fn parse_rigid_bphys(data: &[u8], expected: usize) -> Option<Vec<([f32; 3], [f32; 4])>> {
    if data.get(..8)? != b"BPHYSICS" || expected == 0 || expected > 4096 {
        return None;
    }
    let [kind, count, mask] = data.get(8..20)?.as_chunks::<4>().0 else {
        return None;
    };
    let (kind, count, mask) = (u32::from_le_bytes(*kind), u32::from_le_bytes(*count), u32::from_le_bytes(*mask));
    if kind & !(1 << 16) != 6 || count as usize != expected || mask != 10 {
        return None;
    }
    let unpack = |position: &[u8], rotation: &[u8]| {
        let p = std::array::from_fn(|i| f32::from_le_bytes(position.as_chunks::<4>().0[i]));
        let q = std::array::from_fn(|i| f32::from_le_bytes(rotation.as_chunks::<4>().0[i]));
        (p.iter().chain(&q).all(|x| x.is_finite())).then_some((p, q))
    };
    if kind & (1 << 16) != 0 {
        let mut offset = 20;
        let locations = read_bphys_field(data, &mut offset, expected, 12, true)?;
        let rotations = read_bphys_field(data, &mut offset, expected, 16, true)?;
        if offset != data.len() {
            return None;
        }
        locations.chunks_exact(12).zip(rotations.chunks_exact(16))
            .map(|(p, q)| unpack(p, q)).collect()
    } else {
        let bytes = data.get(20..)?;
        if bytes.len() != expected * 28 {
            return None;
        }
        bytes.chunks_exact(28).map(|chunk| unpack(&chunk[..12], &chunk[12..])).collect()
    }
}

/// Axis conversion matrix for MeshCache forward/up axes (source to Y/Z).
pub fn axis_conversion(forward: i64, up: i64) -> Option<[[f32; 3]; 3]> {
    let axis = |code: i64| -> Option<([f64; 3], bool)> {
        if !(0..6).contains(&code) {
            return None;
        }
        let sign = if code < 3 { 1.0 } else { -1.0 };
        let mut v = [0.0f64; 3];
        v[(code % 3) as usize] = sign;
        Some((v, code >= 3))
    };
    let (sf, _) = axis(forward)?;
    let (su, _) = axis(up)?;
    let (df, _) = axis(1)?;
    let (du, _) = axis(2)?;
    // Distinct unsigned axes are required.
    if (forward % 3) == (up % 3) {
        return None;
    }
    let cross = |a: [f64; 3], b: [f64; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let cs = cross(sf, su);
    let cd = cross(df, du);
    // Build M = D * S^T where S=[sf su cs], D=[df du cd] as columns.
    let src = [sf, su, cs];
    let dst = [df, du, cd];
    let mut m = [[0.0f32; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            let mut sum = 0.0f64;
            for k in 0..3 {
                sum += dst[k][r] * src[k][c];
            }
            m[r][c] = sum as f32;
        }
    }
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_f32_be(out: &mut Vec<u8>, v: f32) {
        out.extend_from_slice(&v.to_be_bytes());
    }
    fn put_f32_le(out: &mut Vec<u8>, v: f32) {
        out.extend_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn mdd_reads_big_endian_frame_and_interpolates() {
        let mut mdd = Vec::new();
        mdd.extend_from_slice(&2u32.to_be_bytes());
        mdd.extend_from_slice(&2u32.to_be_bytes());
        put_f32_be(&mut mdd, 0.0);
        put_f32_be(&mut mdd, 1.0);
        for v in [0., 0., 0., 1., 2., 3.] {
            put_f32_be(&mut mdd, v);
        }
        for v in [10., 0., 0., 11., 2., 3.] {
            put_f32_be(&mut mdd, v);
        }
        let exact = mdd_positions(&mdd, 2, 1, 0.0, 0).unwrap();
        assert_eq!(exact, vec![[0.0, 0.0, 0.0], [1.0, 2.0, 3.0]]);
        let mid = mdd_positions(&mdd, 2, 1, 0.5, 0).unwrap();
        assert!((mid[0][0] - 5.0).abs() < 1e-5);
        assert!((mid[1][0] - 6.0).abs() < 1e-5);
        assert!(mdd_positions(&mdd, 3, 1, 0.0, 0).is_none());
    }

    #[test]
    fn pc2_reads_little_endian_samples() {
        let mut pc2 = Vec::new();
        pc2.extend_from_slice(b"POINTCACHE2\0");
        pc2.extend_from_slice(&1i32.to_le_bytes());
        pc2.extend_from_slice(&1i32.to_le_bytes());
        put_f32_le(&mut pc2, 0.0);
        put_f32_le(&mut pc2, 1.0);
        pc2.extend_from_slice(&2i32.to_le_bytes());
        for v in [0., 1., 2., 3., 4., 5.] {
            put_f32_le(&mut pc2, v);
        }
        let p = pc2_positions(&pc2, 1, 0, 1.0, 24.0, 0).unwrap();
        assert_eq!(p, vec![[3.0, 4.0, 5.0]]);
        let f = pc2_positions(&pc2, 1, 1, 0.0, 24.0, 2).unwrap();
        assert_eq!(f, vec![[0.0, 1.0, 2.0]]);
    }

    #[test]
    fn transpose_delta_roundtrip_and_bphys_uncompressed() {
        let original: Vec<u8> = (0..24).collect();
        let mut filtered = vec![0u8; 24];
        for byte in 0..4 {
            let mut prev = 0u8;
            for item in 0..6 {
                let v = original[item * 4 + byte];
                filtered[byte * 6 + item] = v.wrapping_sub(prev);
                prev = v;
            }
        }
        assert_eq!(unfilter_transpose_delta(&filtered, 6, 4).unwrap(), original);
        let mut bphys = Vec::new();
        bphys.extend_from_slice(b"BPHYSICS");
        bphys.extend_from_slice(&(PointCacheKind::Cloth as u32).to_le_bytes());
        bphys.extend_from_slice(&2u32.to_le_bytes());
        bphys.extend_from_slice(&((1u32 << 1) | (1 << 2)).to_le_bytes());
        for i in 0..2 {
            let loc = [(i as f32), (i as f32) + 1.0, 2.0].map(f32::to_le_bytes);
            for chunk in &loc {
                bphys.extend_from_slice(chunk);
            }
            bphys.extend_from_slice(&[0u8; 12]);
        }
        let p = parse_bphys(&bphys, PointCacheKind::Cloth).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[1], [1.0, 2.0, 2.0]);
        assert!(parse_bphys(&bphys, PointCacheKind::SoftBody).is_none());
    }

    #[test]
    fn axis_conversion_maps_yup_to_zy_and_flips() {
        let m = axis_conversion(1, 2).unwrap();
        let apply = |m: [[f32; 3]; 3], v: [f32; 3]| {
            [
                m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
                m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
                m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
            ]
        };
        assert_eq!(apply(m, [1.0, 2.0, 3.0]), [1.0, 2.0, 3.0]);
        let m = axis_conversion(0, 2).unwrap();
        assert_eq!(apply(m, [1.0, 0.0, 0.0]), [0.0, 1.0, 0.0]);
        assert_eq!(apply(m, [0.0, 1.0, 0.0]), [-1.0, 0.0, 0.0]);
        assert!(axis_conversion(1, 4).is_none());
    }
}

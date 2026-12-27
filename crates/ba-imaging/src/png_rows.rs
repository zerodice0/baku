//! Encode independent row groups into a single, byte-aligned PNG zlib stream.

use std::{io::{self, Write}, sync::Arc};
use flate2::{Compression, write::ZlibEncoder};
use rayon::prelude::*;

pub struct Options {
    pub size: [u32; 2],
    pub color: png::ColorType,
    pub depth: png::BitDepth,
    pub resolution: Option<png::PixelDimensions>,
    pub level: u32,
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let da = i32::from(b) - i32::from(c);
    let db = i32::from(a) - i32::from(c);
    let [pa, pb, pc] = [da.abs(), db.abs(), (da + db).abs()];
    if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
}

#[cfg(target_arch = "x86_64")]
fn vector_costs(row: &[u8], prev: &[u8], prefix: usize, end: usize) -> [usize; 5] {
    use std::arch::x86_64::*;
    // SSE2 is baseline on x86-64. Each unaligned load is fully within its row.
    unsafe {
        let zero = _mm_setzero_si128();
        let one = _mm_set1_epi8(1);
        let mut sum = [zero; 5];
        let add = |sum, residual| {
            let magnitude = _mm_min_epu8(residual, _mm_sub_epi8(zero, residual));
            _mm_add_epi64(sum, _mm_sad_epu8(magnitude, zero))
        };
        let abs = |v| _mm_max_epi16(v, _mm_sub_epi16(zero, v));
        let paeth_half = |a, b, c| {
            let db = _mm_sub_epi16(a, c);
            let da = _mm_sub_epi16(b, c);
            let pa = abs(da);
            let pb = abs(db);
            let pc = abs(_mm_add_epi16(da, db));
            let lose_a = _mm_or_si128(_mm_cmpgt_epi16(pa, pb), _mm_cmpgt_epi16(pa, pc));
            let lose_b = _mm_cmpgt_epi16(pb, pc);
            let other = _mm_or_si128(_mm_andnot_si128(lose_b, b), _mm_and_si128(lose_b, c));
            _mm_or_si128(_mm_andnot_si128(lose_a, a), _mm_and_si128(lose_a, other))
        };
        let load = |s: &[u8], i| _mm_loadu_si128(s.as_ptr().add(i).cast());
        for i in (prefix..end).step_by(16) {
            let v = load(row, i);
            let a = load(row, i - prefix);
            let b = load(prev, i);
            let c = load(prev, i - prefix);
            let mean = _mm_sub_epi8(_mm_avg_epu8(a, b), _mm_and_si128(_mm_xor_si128(a, b), one));
            let p = _mm_packus_epi16(
                paeth_half(_mm_unpacklo_epi8(a, zero), _mm_unpacklo_epi8(b, zero), _mm_unpacklo_epi8(c, zero)),
                paeth_half(_mm_unpackhi_epi8(a, zero), _mm_unpackhi_epi8(b, zero), _mm_unpackhi_epi8(c, zero)),
            );
            for (sum, predictor) in sum.iter_mut().zip([zero, a, b, mean, p]) {
                *sum = add(*sum, _mm_sub_epi8(v, predictor));
            }
        }
        sum.map(|s| {
            let [lo, hi]: [u64; 2] = std::mem::transmute(s);
            (lo + hi) as usize
        })
    }
}

fn filter_costs(row: &[u8], previous: &[u8], bytes_per_pixel: usize) -> [usize; 5] {
    let prefix = bytes_per_pixel.min(row.len());
    #[cfg(target_arch = "x86_64")]
    let (start, mut costs) = {
        let start = prefix + (row.len() - prefix) / 16 * 16;
        (start, vector_costs(row, previous, prefix, start))
    };
    #[cfg(not(target_arch = "x86_64"))]
    let (start, mut costs) = (0, [0usize; 5]);
    let before = |slice: &[u8], i: usize| i.checked_sub(bytes_per_pixel).map_or(0, |j| slice[j]);
    let add = |costs: &mut [usize; 5], i| {
        let (v, above) = (row[i], previous[i]);
        let (a, c) = (before(row, i), before(previous, i));
        for (cost, predict) in costs.iter_mut().zip([0, a, above, u8::midpoint(a, above), paeth(a, above, c)]) {
            *cost += (v.wrapping_sub(predict) as i8).unsigned_abs() as usize;
        }
    };
    for i in (0..start.min(prefix)).chain(start..row.len()) { add(&mut costs, i); }
    costs
}

// libpng's adaptive filter picks the smallest sum of signed-byte magnitudes.
fn filter(row: &[u8], previous: &[u8], bytes_per_pixel: usize, dest: &mut [u8]) {
    if row == previous {
        dest[0] = if row.iter().any(|&b| b != 0) { 2 } else { 0 };
        dest[1..].fill(0);
        return;
    }
    let costs = filter_costs(row, previous, bytes_per_pixel);
    let before = |slice: &[u8], i: usize| i.checked_sub(bytes_per_pixel).map_or(0, |j| slice[j]);
    let method = (0..5).min_by_key(|&i| (costs[i], i)).unwrap();
    dest[0] = method as u8;
    let dest = &mut dest[1..];
    match method {
        0 => dest.copy_from_slice(row),
        1 => {
            dest[..bytes_per_pixel].copy_from_slice(&row[..bytes_per_pixel]);
            for (d, (&v, &left)) in dest[bytes_per_pixel..].iter_mut().zip(row[bytes_per_pixel..].iter().zip(row)) {
                *d = v.wrapping_sub(left);
            }
        }
        2 => for (d, (&v, &above)) in dest.iter_mut().zip(row.iter().zip(previous)) {
            *d = v.wrapping_sub(above);
        },
        _ => for (i, (d, (&v, &above))) in dest.iter_mut().zip(row.iter().zip(previous)).enumerate() {
            let left = before(row, i);
            *d = v.wrapping_sub(if method == 3 { u8::midpoint(left, above) } else { paeth(left, above, before(previous, i)) });
        },
    }
}

struct Part {
    data: Vec<u8>,
    checksum: u32,
    size: usize,
}

impl Part {
    fn encode(rows: &[u8], last: bool, level: u32) -> io::Result<Self> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(level));
        encoder.write_all(rows)?;
        let aligned_len = if last { None } else {
            // Sync flush ends on a byte boundary so the next raw deflate block
            // can follow without an intervening zlib header.
            encoder.flush()?;
            Some(encoder.get_ref().len())
        };
        let mut data = encoder.finish()?;
        let end = data.len() - 4;
        let checksum = u32::from_be_bytes(data[end..].try_into().unwrap());
        data.truncate(aligned_len.unwrap_or(end));
        Ok(Self { data, checksum, size: rows.len() })
    }
}

pub fn encode(opts: Options, read_row: impl Fn(usize, &mut [u8]) + Sync) -> Result<Vec<u8>, String> {
    let [w, h] = opts.size;
    let height = h as usize;
    let sample = if opts.depth == png::BitDepth::Sixteen { 2 } else { 1 };
    let pixel_bytes = opts.color.samples() * sample;
    let width = w as usize * pixel_bytes;
    let stride = width.checked_add(1).ok_or("PNG row too wide")?;
    if width == 0 || height == 0 { return Err("PNG dimensions must be nonzero".into()); }
    let strip_height = ((1 << 20) / stride).max(1);
    let strips = height.div_ceil(strip_height);
    let compress = |strip: usize| {
        let start = strip * strip_height;
        let end = height.min(start + strip_height);
        let mut previous = vec![0; width];
        let mut row = vec![0; width];
        let mut filtered = vec![0; (end - start) * stride];
        if start != 0 { read_row(start - 1, &mut previous); }
        for (y, output) in (start..end).zip(filtered.chunks_exact_mut(stride)) {
            read_row(y, &mut row);
            filter(&row, &previous, pixel_bytes, output);
            std::mem::swap(&mut previous, &mut row);
        }
        Part::encode(&filtered, strip + 1 == strips, opts.level)
    };
    let parts: Vec<_> = if strips > 1 {
        (0..strips).into_par_iter().map(compress).collect::<io::Result<_>>()
    } else {
        compress(0).map(|part| vec![part])
    }.map_err(|e| e.to_string())?;

    write_png(&opts, parts.iter())
}

fn write_png<'a>(opts: &Options, parts: impl Iterator<Item = &'a Part>) -> Result<Vec<u8>, String> {
    let [w, h] = opts.size;
    let mut output = Vec::new();
    let mut encoder = png::Encoder::new(&mut output, w, h);
    encoder.set_color(opts.color);
    encoder.set_depth(opts.depth);
    encoder.set_pixel_dims(opts.resolution);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    const MOD: u64 = 65521;
    let (mut a, mut b) = (1, 0);
    for (i, &Part { ref data, checksum, size }) in parts.enumerate() {
        let (next_a, next_b) = (u64::from(checksum & 0xffff), u64::from(checksum >> 16));
        b = (b + next_b + (size as u64 % MOD) * (a + MOD - 1)) % MOD;
        a = (a + next_a + MOD - 1) % MOD;
        writer.write_chunk(png::chunk::IDAT, &data[if i == 0 { 0 } else { 2 }..]).map_err(|e| e.to_string())?;
    }
    writer.write_chunk(png::chunk::IDAT, &((b << 16 | a) as u32).to_be_bytes()).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(output)
}

/// Reusable packed-canvas backing. A stroke replaces only bands that contain
/// modified texels (or read one as their first row's filter predictor).
pub struct PaintRows {
    size: [u32; 2],
    parts: Vec<Arc<Part>>,
}

impl PaintRows {
    pub fn update(
        size: [u32; 2], rgba: &[f32], dirty: &[bool], uniform: Option<[f32; 4]>,
        previous: Option<Self>,
    ) -> Result<(Self, Vec<u8>), String> {
        let opts = Options { size, color: png::ColorType::Rgba, depth: png::BitDepth::Eight,
            resolution: None, level: 1 };
        let width = size[0] as usize * 4;
        let height = size[1] as usize;
        let stride = width + 1;
        let strip_rows = ((1 << 18) / stride).clamp(1, 64);
        let strips = height.div_ceil(strip_rows);
        let byte = |s: f32| (f64::from(s.clamp(0., 1.)) * 255. + 0.5) as u8;
        let previous = previous.filter(|p| p.size == size);
        let constant = uniform.map(|color| color.map(byte));
        let compress = |strip: usize| -> io::Result<Arc<Part>> {
            let first = strip * strip_rows;
            let end = height.min(first + strip_rows);
            let changed = dirty[height - end .. height - first + usize::from(first != 0)]
                .iter().any(|&row| row);
            if !changed {
                if let Some(p) = &previous { return Ok(Arc::clone(&p.parts[strip])); }
            }
            let mut row = vec![0; width];
            let mut above = vec![0; width];
            let mut filtered = vec![0; (end - first) * stride];
            if !changed && let Some(color) = constant {
                for p in row.chunks_exact_mut(4) { p.copy_from_slice(&color); }
                let flag = if color == [0; 4] { 0 } else { 2 };
                for r in filtered.chunks_exact_mut(stride) { r[0] = flag; }
                if first == 0 { filter(&row, &above, 4, &mut filtered[..stride]); }
            } else {
                let read = |y, out: &mut [u8]| {
                    let start = (height - 1 - y) * width;
                    for (d, &s) in out.iter_mut().zip(&rgba[start..start + width]) { *d = byte(s); }
                };
                if first != 0 { read(first - 1, &mut above); }
                for (y, dest) in (first..end).zip(filtered.chunks_exact_mut(stride)) {
                    read(y, &mut row);
                    filter(&row, &above, 4, dest);
                    std::mem::swap(&mut row, &mut above);
                }
            }
            Part::encode(&filtered, strip + 1 == strips, opts.level).map(Arc::new)
        };
        // Uniform generated canvases share all unmodified interior bands.
        let parts = if constant.is_some() && previous.is_none() {
            let mut uniform_part = None;
            (0..strips).map(|i| {
                let first = i * strip_rows;
                if i != 0 && i + 1 != strips
                    && !dirty[height-first-strip_rows..=height-first].iter().any(|&row| row)
                {
                    if let Some(p) = &uniform_part { return Ok(Arc::clone(p)); }
                    let part = compress(i)?;
                    uniform_part = Some(Arc::clone(&part));
                    return Ok(part);
                }
                compress(i)
            }).collect::<io::Result<Vec<_>>>()
        } else if previous.is_none() && strips > 1 {
            (0..strips).into_par_iter().map(compress).collect()
        } else {
            (0..strips).map(compress).collect()
        }.map_err(|error| error.to_string())?;
        let bytes = write_png(&opts, parts.iter().map(Arc::as_ref))?;
        Ok((Self { size, parts }, bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_the_last_row_of_a_band_preserves_the_next_bands_pixels() {
        let size = [16, 129];
        let stride = size[0] as usize * 4;
        let mut dirty = vec![false; size[1] as usize];
        let mut pixels = vec![1.; dirty.len()*stride];
        let y = 65;
        dirty[y] = true;
        pixels[y*stride..y*stride+4].copy_from_slice(&[0.,1.,0.,1.]);
        let (cache, _) = PaintRows::update(size,&pixels,&dirty,Some([1.;4]),None).unwrap();

        pixels[y*stride+4..y*stride+8].copy_from_slice(&[1.,0.,0.,1.]);
        let (_, bytes) = PaintRows::update(size,&pixels,&dirty,None,Some(cache)).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().unwrap();
        let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut decoded).unwrap();
        let expected: Vec<_> = pixels.chunks_exact(stride).rev()
            .flatten().map(|x| (*x*255.) as u8).collect();
        assert_eq!(decoded, expected);
    }

    #[test]
    fn png_decodes_across_byte_aligned_strips_with_shared_filter_history() {
        let [w, h] = [513u32, 1025];
        let bytes: Vec<u8> = (0..w * h * 4).map(|i| ((i / 64) ^ (i / 131)) as u8).collect();
        let stride = w as usize * 4;
        let encoded = encode(Options {
            size: [w, h], color: png::ColorType::Rgba, depth: png::BitDepth::Eight, resolution: None, level: 1,
        }, |y, row| row.copy_from_slice(&bytes[y * stride..(y + 1) * stride])).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(encoded)).read_info().unwrap();
        let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut decoded).unwrap();
        assert!(decoded == bytes, "scanlines changed at an IDAT boundary");
    }
}

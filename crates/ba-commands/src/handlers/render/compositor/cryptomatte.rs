use ba_blend::Value as Record;

use super::pixels::{Data, frame_pixels, scalar};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Output {
    Image,
    Matte,
    Pick,
}

pub(super) fn apply<'a>(a: &[Data<'a>], targets: &[u32], output: Output) -> Result<Data<'a>, String> {
    let (image, ranks) = a.split_first().expect("Cryptomatte Image argument");
    let shape = ranks.first().and_then(Data::shape).ok_or("Cryptomatte rank has no image data")?;
    Ok(Data::owned(shape, frame_pixels(shape, |x, y| {
        if output == Output::Pick {
            let id = ranks[0].pixel(shape, x, y)[0];
            let bits = id.to_bits();
            let scale = (1u64 << 32) as f32;
            return [id, bits.wrapping_shl(8) as f32 / scale, bits.wrapping_shl(16) as f32 / scale, 1.];
        }
        let mut matte = 0.;
        for rank in ranks {
            let [id, coverage, id2, coverage2] = rank.pixel(shape, x, y);
            if id != 0. && targets.contains(&id.to_bits()) { matte += coverage; }
            if id2 != 0. && targets.contains(&id2.to_bits()) { matte += coverage2; }
        }
        if output == Output::Matte { scalar(matte) } else { image.pixel(shape, x, y).map(|v| v * matte) }
    })))
}

pub(super) fn selection(store: Record<'_>) -> Vec<u32> {
    let mut selected: Vec<_> = store.list("entries").filter_map(|entry| {
        let hash = entry.float("encoded_hash").to_bits();
        let name = entry.string("name");
        (hash != 0).then_some(hash).or_else(|| (!name.is_empty()).then(|| name_hash(name)))
    }).collect();
    if selected.is_empty() {
        selected.extend(store.string("matte_id").split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| {
            s.strip_prefix('<').and_then(|s| s.strip_suffix('>'))
                .and_then(|s| s.parse::<f32>().ok()).map(f32::to_bits)
                .unwrap_or_else(|| name_hash(s.trim_matches('"')))
        }));
    }
    selected
}

/// Cryptomatte uses the non-cryptographic MurmurHash3 x86-32 naming format.
fn name_hash(name: &str) -> u32 {
    let (words, tail) = name.as_bytes().as_chunks::<4>();
    let mix = |word: u32| word.wrapping_mul(0xcc9e2d51).rotate_left(15).wrapping_mul(0x1b873593);
    let mut hash = 0u32;
    for &word in words {
        hash ^= mix(u32::from_le_bytes(word));
        hash = hash.rotate_left(13).wrapping_mul(5).wrapping_add(0xe6546b64);
    }
    let rest = tail.iter().enumerate().fold(0, |word, (i, &b)| word | (u32::from(b) << (i * 8)));
    hash ^= mix(rest) ^ name.len() as u32;
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x85ebca6b);
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(0xc2b2ae35);
    hash ^= hash >> 16;
    // Avoid a subnormal, infinity or NaN while preserving the identity bits.
    let exponent = ((hash >> 23) & 0xff).clamp(1, 254);
    (hash & 0x807f_ffff) | (exponent << 23)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::render::compositor::pixels::Shape;

    #[test]
    fn accumulates_only_selected_names_across_rank_pairs() {
        let picked = f32::from_bits(name_hash("Cube"));
        let other = f32::from_bits(name_hash("Sphere"));
        assert_eq!(name_hash("hello"), 0x248b_fa47);
        let shape = Shape { w: 1, h: 1 };
        let ranks = [[picked, 0.25, other, 0.5], [other, 0.125, picked, 0.125]];
        let a = [Data::Constant([0.5, 0.25, 1., 1.]), Data::Borrowed(shape, &ranks[..1]), Data::Borrowed(shape, &ranks[1..])];
        let out = apply(&a, &[picked.to_bits()], Output::Image).unwrap();
        assert_eq!(out.pixel(shape, 0, 0), [0.1875, 0.09375, 0.375, 0.375]);
    }
}

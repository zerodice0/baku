use ba_blend::Value as Record;

use super::pixels::{Data, Shape, frame_pixels, scalar};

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

pub(super) fn image_ranks(bytes: &[u8], requested: &str, first: bool) -> Result<Vec<Data<'static>>, String> {
    use exr::prelude::FlatSamples;
    use std::collections::BTreeMap;

    let image = super::exr_passes::read_flat(bytes)?;
    let mut groups = BTreeMap::<String, BTreeMap<u32, (Shape, [Option<&FlatSamples>; 4])>>::new();
    for layer in &image.layer_data {
        let shape = Shape { w: layer.size.width(), h: layer.size.height() };
        let part = layer.attributes.layer_name.as_ref().map(ToString::to_string);
        for ch in &layer.channel_data.list {
            let name = ch.name.to_string();
            let (pass, channel) = if let Some((pass, channel)) = name.rsplit_once('.') {
                if let Some(part) = &part {
                    let name = if pass.starts_with(part) { pass.to_owned() } else { format!("{part}.{pass}") };
                    (name, channel)
                } else { (pass.to_owned(), channel) }
            } else if let Some(part) = &part {
                (part.clone(), name.as_str())
            } else { continue; };
            let rank_at = pass.trim_end_matches(|c: char| c.is_ascii_digit()).len();
            let (group, rank) = pass.split_at(rank_at);
            let Ok(rank) = rank.parse::<u32>() else { continue; };
            let short = group.rsplit('.').next().unwrap_or(group);
            if !short.starts_with("Crypto") || (!requested.is_empty() && group != requested) { continue; }
            let i = match channel { "R" | "r" => 0, "G" | "g" => 1, "B" | "b" => 2, "A" | "a" => 3, _ => continue };
            let (_, channels) = groups.entry(group.to_owned()).or_default().entry(rank).or_insert((shape, [None; 4]));
            channels[i] = Some(&ch.sample_data);
        }
    }
    let Some((_, ranks)) = groups.into_iter().next() else { return Ok(Vec::new()); };
    Ok(ranks.into_values().take(if first { 1 } else { usize::MAX }).filter_map(|(shape, channels)| {
        let [Some(r), Some(g), Some(b), Some(a)] = channels else { return None; };
        Some(Data::owned(shape, frame_pixels(shape, |x, y| {
            let i = y * shape.w + x;
            [r, g, b, a].map(|samples| super::exr_passes::sample(samples, i))
        })))
    }).collect())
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

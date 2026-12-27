use super::{Map, Rna, ShimError, Value};

/// Blender's 48-bit modeling RNG with both `seed` and `seed_random` initialization.
pub(super) struct BlenderRandom(u64);

impl BlenderRandom {
    pub(super) fn new(seed: u32) -> Self {
        Self((u64::from(seed) << 16) | 0x330e)
    }

    pub(super) fn hashed(seed: u32) -> Self {
        let init = |s: u32| {
            let byte = ba_anim::fmodifier::LEGACY_NOISE_HASH[(s & 255) as usize];
            Self::new(s.wrapping_add(u32::from(byte)))
        };
        let mut rng = init(seed);
        for _ in 0..2 {
            rng = init(rng.next());
        }
        rng
    }

    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(0x5DEECE66D).wrapping_add(11) & 0xffff_ffff_ffff;
        (self.0 >> 17) as u32
    }

    pub(super) fn index(&mut self, end:usize) -> usize {
        self.next() as usize % end
    }

    pub(super) fn probability(&mut self) -> f32 {
        self.next() as f32 / 2_147_483_648.
    }

    pub(super) fn shuffle<T>(&mut self, values: &mut [T]) {
        let len = values.len();
        // BLI_array_randomize samples the entire array on every iteration.
        for i in (0..len).rev() {
            values.swap(i, self.next() as usize % len);
        }
    }
}

pub(super) fn seed(kwargs: &Map<String, Value>) -> Rna<u32> {
    match kwargs.get("seed") {
        None => Ok(0),
        Some(value) => value.as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map(|n| n as u32)
            .ok_or_else(|| ShimError::value(format!("'seed' expects a 32-bit integer, got {value}"))),
    }
}

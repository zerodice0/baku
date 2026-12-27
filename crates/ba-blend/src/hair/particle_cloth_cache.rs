//! Embedded Blender cloth point-cache playback for strand vertices.
use super::math::{V3, add, mul};
use crate::{Endian, Value};

pub(super) fn storage(system: Value<'_>) -> Option<Value<'_>> {
    let cloth = system.follow("clmd").and_then(|modifier| modifier.follow("point_cache"));
    let particle = system.follow("pointcache");
    [cloth, particle].into_iter().flatten()
        .find(|cache| cache.ptr("mem_cache.first") != 0)
        .or(cloth).or(particle)
}

#[derive(Clone, Copy)]
pub struct HairFrame<'a> {
    pub frame: f32,
    pub world_to_local: [[f32; 4]; 4],
    /// Evaluated world positions, including one virtual root per parent.
    pub positions: Option<&'a [[f32; 3]]>,
}

impl HairFrame<'_> {
    pub(super) fn local(self, point: V3) -> V3 {
        std::array::from_fn(|i| {
            self.world_to_local[0][i] * point[0]
                + self.world_to_local[1][i] * point[1]
                + self.world_to_local[2][i] * point[2]
                + self.world_to_local[3][i]
        })
    }
}

struct Frame<'a> {
    positions: &'a [[u8; 12]],
    velocities: Option<&'a [[u8; 12]]>,
    endian: Endian,
}
impl<'a> Frame<'a> {
    fn read(entry: Value<'a>) -> Option<Self> {
        let n = usize::try_from(entry.int("totpoint")).ok()?;
        let mask = entry.int("data_types");
        if n == 0 || mask & (1 << 1) == 0 {
            return None;
        }
        let data = entry.field("data")?;
        let read = |i| data.at(i)?.data("")?.as_chunks::<12>().0.get(..n);
        Some(Self {
            positions: read(1)?,
            velocities: if mask & (1 << 2) != 0 { Some(read(2)?) } else { None },
            endian: entry.header().endian,
        })
    }
    fn vector(&self, data: &[[u8; 12]], i: usize) -> Option<V3> {
        let [x, y, z] = data.get(i)?.as_chunks::<4>().0 else {
            return None;
        };
        let value = [*x, *y, *z].map(|v| self.endian.f32(v));
        value.iter().all(|v| v.is_finite()).then_some(value)
    }
}

pub(super) struct ClothCache<'a> {
    lower: Frame<'a>,
    upper: Option<(Frame<'a>, f32, f32)>,
}
impl<'a> ClothCache<'a> {
    pub(super) fn read(cache: Value<'a>, frame: f32) -> Option<Self> {
        if !frame.is_finite() || cache.int("flag") & 3 == 2 {
            return None;
        }
        let mut lower = None;
        let mut upper = None;
        for entry in cache
            .list("mem_cache")
            .take(100_000)
            .filter(|v| v.ty() == "PTCacheMem" && v.int("frame") > 0)
        {
            let t = entry.int("frame") as f32;
            if t <= frame && lower.is_none_or(|(_, at)| at < t) {
                lower = Some((entry, t));
            }
            if t >= frame && upper.is_none_or(|(_, at)| at > t) {
                upper = Some((entry, t));
            }
        }
        let (entry, at) = lower.or(upper)?;
        let lower = Frame::read(entry)?;
        let upper = match upper {
            Some((entry, end)) if end > at => {
                let upper = Frame::read(entry)?;
                if upper.positions.len() != lower.positions.len() { return None; }
                Some((upper, (frame - at) / (end - at), end - at))
            }
            _ => None,
        };
        Some(Self { lower, upper })
    }
    pub(super) fn len(&self) -> usize {
        self.lower.positions.len()
    }
    pub(super) fn position(&self, i: usize) -> Option<V3> {
        let a = self.lower.vector(self.lower.positions, i)?;
        let Some((b, t, dt)) = &self.upper else {
            return Some(a);
        };
        let position = b.vector(b.positions, i)?;
        let (Some(va), Some(vb)) = (self.lower.velocities, b.velocities) else {
            return Some(add(mul(a, 1. - t), mul(position, *t)));
        };
        let va = self.lower.vector(va, i)?;
        let vb = b.vector(vb, i)?;
        let b = position;
        let t2 = t * t;
        let t3 = t2 * t;
        Some(add(
            add(mul(a, 2. * t3 - 3. * t2 + 1.), mul(b, -2. * t3 + 3. * t2)),
            add(mul(va, (t3 - 2. * t2 + t) * dt), mul(vb, (t3 - t2) * dt)),
        ))
    }
}
